// S4 relayer — observe the vault, verify accumulator sync, and settle batches.
// ZK_BACK3 §13 ("anyone can self-settle after the deadline"): this is a
// permissionless tool. It delegates accumulator math to the Rust host
// (`s2-rebuild`) and proving to the host (`sp1-groth16`); it owns event decoding,
// state verification, and tx submission.
//
//   node scripts/relayer.js scan                       # rebuild from events, verify vs on-chain spentRoot
//   node scripts/relayer.js settle <bundle> <settle>   # submit fulfillBatch for a prepared batch
//   node scripts/relayer.js simulate --stdin           # which leaves' transfers would revert (constant calls)
//   node scripts/relayer.js confirm --stdin            # confirm releases on a second node (TRON_CONFIRM_RPC_URL)
//   node scripts/relayer.js receipt --stdin            # what became of settlement transactions
//
// The full self-settle loop:
//   1. scan      — confirm the local view matches the chain (this tool)
//   2. host s2   — next_batch witnesses on top of the rebuilt accumulator
//   3. host sp1-groth16  — prove the batch
//   4. settle    — submit fulfillBatch (this tool)

"use strict";
const fs = require("fs");
const path = require("path");
const { execFileSync } = require("child_process");
const ethers = require("ethers");
const TronWebLib = require("tronweb");
const TronWeb = TronWebLib.TronWeb || TronWebLib.default || TronWebLib;
const {
  normalizeEvent,
  groupBatches,
  hex32,
  releaseLogged,
  beforeDeadline,
  exitWith,
  commandDeadline,
  UNCONFIRMED_EXIT,
} = require("./relayer-lib.js");

const RELEASED_TOPIC = ethers.id("Released(bytes32,address,uint256,address,uint256,uint64)");
const RECEIPT_POLL_MS = 3000;

function loadEnv() {
  const env = {};
  const p = path.join(__dirname, "..", "..", "..", ".env");
  for (const line of fs.readFileSync(p, "utf8").split("\n")) {
    const m = line.match(/^\s*([A-Za-z0-9_]+)\s*=\s*(.*)\s*$/);
    if (m && !line.trim().startsWith("#")) env[m[1]] = m[2];
  }
  return env;
}

// Surface the *actual* revert reason. Tron reports a generic
// `resMessage = "REVERT opcode executed"`, but the Solidity `require(...)` string
// lives in `contractResult[0]` as an ABI-encoded `Error(string)`
// (`0x08c379a0` selector + `abi.encode(string)`). Decoding it turns an opaque
// REVERT into e.g. `vault: stale root` / `vault: lock digest mismatch`.
function revertReason(info) {
  try {
    let raw = Array.isArray(info?.contractResult) ? info.contractResult[0] : info?.contractResult;
    if (typeof raw === "string") {
      if (raw.startsWith("0x")) raw = raw.slice(2);
      if (raw.length >= 8 && raw.slice(0, 8).toLowerCase() === "08c379a0") {
        const [msg] = ethers.AbiCoder.defaultAbiCoder().decode(["string"], "0x" + raw.slice(8));
        if (msg) return msg;
      }
    }
  } catch (_) {
    /* fall through to the generic message */
  }
  return info?.resMessage ? Buffer.from(info.resMessage, "hex").toString() : "unknown revert";
}

const HOST_BIN =
  process.env.BRIDGE_HOST_BIN ||
  path.join(__dirname, "..", "..", "..", "prover", "target", "debug", "bridge-return-host");
const EVENTS_OUT = process.env.RELAYER_EVENTS_OUT || "/tmp/relayer-events.json";

// Fetch all events of a given name from TronGrid, following pagination.
async function fetchEvents(base, vaultBase58, eventName) {
  const out = [];
  let url =
    `${base}/v1/contracts/${vaultBase58}/events` +
    `?event_name=${eventName}&only_confirmed=true&order_by=block_timestamp,asc&limit=200`;
  for (let page = 0; page < 100 && url; page++) {
    const res = await fetch(url);
    const json = await res.json();
    for (const ev of json.data || []) out.push(ev);
    url = json.meta && json.meta.links && json.meta.links.next;
  }
  return out;
}

async function vaultSpentRoot(tw, vaultHex) {
  const abi = JSON.parse(
    fs.readFileSync(
      path.join(__dirname, "..", "artifacts/contracts/UnicityBridgeVault.sol/UnicityBridgeVault.json"),
      "utf8"
    )
  ).abi;
  const v = tw.contract(abi, vaultHex);
  return hex32(await v.spentRoot().call());
}

async function scan() {
  const env = loadEnv();
  const base = (env.TRON_RPC_URL || "https://nile.trongrid.io").replace(/\/$/, "");
  const tw = new TronWeb({ fullHost: base, privateKey: env.TRON_SK });
  const vaultBase58 = env.TRON_VAULT;
  const vaultHex = tw.address.toHex(vaultBase58);
  console.log(`relayer scan: vault ${vaultBase58} on ${base}`);

  const raw = [
    ...(await fetchEvents(base, vaultBase58, "BatchFulfilled")),
    ...(await fetchEvents(base, vaultBase58, "Released")),
  ];
  const events = raw.map(normalizeEvent);
  const grouped = groupBatches(events);
  fs.writeFileSync(EVENTS_OUT, JSON.stringify(grouped, null, 2));
  console.log(
    `  decoded ${events.length} events -> ${grouped.batches.length} settled batch(es) -> ${EVENTS_OUT}`
  );

  // S2 rebuild + verify each transition against the chain. A non-zero exit means
  // the accumulator can't be reproduced from the log (incomplete/tampered, or a
  // root from a different accumulator version) — refuse to settle.
  let rebuilt;
  try {
    rebuilt = JSON.parse(
      execFileSync(HOST_BIN, ["s2-rebuild", EVENTS_OUT], {
        encoding: "utf8",
        stdio: ["ignore", "pipe", "pipe"],
      })
    );
  } catch (e) {
    const msg = (e.stderr || e.stdout || e.message || "").toString().trim();
    console.log(`  ❌ S2 could not reproduce the chain accumulator:\n     ${msg.split("\n")[0]}`);
    console.log("  Refusing to settle. (A vault settled by a different accumulator version will not match.)");
    process.exit(1);
  }
  const onchain = await vaultSpentRoot(tw, vaultHex);
  const synced = rebuilt.spent_root.toLowerCase() === onchain.toLowerCase();
  console.log(`  rebuilt spent_root: ${rebuilt.spent_root}`);
  console.log(`  on-chain spentRoot: ${onchain}`);
  console.log(`  spent nullifiers:   ${rebuilt.spent_count}`);
  console.log(
    synced
      ? "  ✅ SYNCED — local accumulator matches the chain; safe to build the next batch"
      : "  ❌ DIVERGED — event log incomplete/tampered; do NOT settle"
  );
  if (!synced) process.exit(1);
}

// `events` — emit the vault's settlement log as the JSON the bridge-return-service
// consumes for accumulator sync (BRIDGE_RETURN_EVENTS_CMD). Shape:
//   { "batches": [{ nullifiers, spent_root_old, spent_root_new }],
//     "spent_root": <live vault spentRoot> }
// ONLY this JSON goes to stdout (progress to stderr) so the service can parse it.
async function events() {
  const env = loadEnv();
  const base = (env.TRON_RPC_URL || "https://nile.trongrid.io").replace(/\/$/, "");
  const tw = new TronWeb({ fullHost: base, privateKey: env.TRON_SK });
  const vaultBase58 = env.TRON_VAULT;
  const vaultHex = tw.address.toHex(vaultBase58);
  const raw = [
    ...(await fetchEvents(base, vaultBase58, "BatchFulfilled")),
    ...(await fetchEvents(base, vaultBase58, "Released")),
  ];
  const grouped = groupBatches(raw.map(normalizeEvent));
  const spentRoot = await vaultSpentRoot(tw, vaultHex);
  console.error(
    `relayer events: vault ${vaultBase58} -> ${grouped.batches.length} settled batch(es), spentRoot ${spentRoot}`
  );
  process.stdout.write(JSON.stringify({ batches: grouped.batches, spent_root: spentRoot }));
}

// Accept emit-settlement (single leaf/lock_ref) or emit-settlement-b2 (arrays).
function readBatch(settle) {
  const leaves = settle.leaves || (settle.leaf ? [settle.leaf] : []);
  const refs = settle.lock_refs || (settle.lock_ref ? [settle.lock_ref] : []);
  return {
    leaves: leaves.map((l) => [
      l.nullifier,
      l.recipient,
      BigInt(l.amount),
      l.fee_recipient,
      BigInt(l.fee_amount),
      BigInt(l.deadline),
    ]),
    lockRefs: refs.map((r) => [BigInt(r.nonce), r.digest, BigInt(r.gross_amount)]),
  };
}

async function settle(bundlePath, settlePath) {
  const env = loadEnv();
  const base = (env.TRON_RPC_URL || "https://nile.trongrid.io").replace(/\/$/, "");
  const tw = new TronWeb({ fullHost: base, privateKey: env.TRON_SK });
  const meHex = tw.address.toHex(tw.defaultAddress.base58);
  const vaultHex = tw.address.toHex(env.TRON_VAULT);
  const bundle = JSON.parse(fs.readFileSync(bundlePath, "utf8"));
  const { leaves, lockRefs } = readBatch(JSON.parse(fs.readFileSync(settlePath, "utf8")));
  console.log(`relayer settle: ${leaves.length} leaf(s) on vault ${env.TRON_VAULT}`);

  const coder = ethers.AbiCoder.defaultAbiCoder();
  const funcSig =
    "fulfillBatch(bytes,bytes,(bytes32,address,uint256,address,uint256,uint64)[],(uint256,bytes32,uint256)[])";
  const rawParameter = coder
    .encode(
      [
        "bytes",
        "bytes",
        "tuple(bytes32,address,uint256,address,uint256,uint64)[]",
        "tuple(uint256,bytes32,uint256)[]",
      ],
      [bundle.public_values, bundle.proof_bytes, leaves, lockRefs]
    )
    .slice(2);
  const built = await tw.transactionBuilder.triggerSmartContract(
    vaultHex,
    funcSig,
    { feeLimit: 1_000_000_000, rawParameter },
    [],
    meHex
  );
  const res = await tw.trx.sendRawTransaction(await tw.trx.sign(built.transaction));
  const id = res.txid || built.transaction.txID;
  let info;
  for (let i = 0; i < 20 && !(info && info.receipt); i++) {
    await new Promise((r) => setTimeout(r, 3000));
    info = await tw.trx.getTransactionInfo(id);
  }
  const ok = info && info.receipt && info.receipt.result === "SUCCESS";
  console.log(
    `  fulfillBatch tx ${id} -> ${info?.receipt?.result} (energy ${info?.receipt?.energy_usage_total})`
  );
  if (!ok) {
    console.log(`  ❌ fulfillBatch reverted: ${revertReason(info)}`);
    process.exit(1);
  }
  console.log(`  🎉 settled. https://nile.tronscan.org/#/transaction/${id}`);
}

// bridge-return-service S4 submit seam (07 §B7): the service pipes its
// published bundle JSON — `{batchId, mode, vkey, publicValues, proofBytes,
// leaves, lockRefs}`, camelCase, hex-string fields, same shape as
// `GET /batches/:id` — on stdin and reads the settle txid back on stdout.
// Progress/errors go to stderr; stdout carries ONLY the bare txid (the
// service treats trimmed stdout as the whole txid).
function readStdin() {
  return new Promise((resolve, reject) => {
    let data = "";
    process.stdin.setEncoding("utf8");
    process.stdin.on("data", (chunk) => (data += chunk));
    process.stdin.on("end", () => resolve(data));
    process.stdin.on("error", reject);
  });
}

async function settleFromStdin() {
  const payload = JSON.parse(await readStdin());
  const env = loadEnv();
  const base = (env.TRON_RPC_URL || "https://nile.trongrid.io").replace(/\/$/, "");
  const tw = new TronWeb({ fullHost: base, privateKey: env.TRON_SK });
  const meHex = tw.address.toHex(tw.defaultAddress.base58);
  const vaultHex = tw.address.toHex(env.TRON_VAULT);

  const leaves = (payload.leaves || []).map((l) => [
    l.nullifier,
    l.recipient,
    BigInt(l.amount),
    l.feeRecipient,
    BigInt(l.feeAmount),
    BigInt(l.deadline),
  ]);
  const lockRefs = (payload.lockRefs || []).map((r) => [BigInt(r.nonce), r.digest, BigInt(r.grossAmount)]);
  console.error(
    `relayer settle --stdin: batch ${payload.batchId}, ${leaves.length} leaf(ves) on vault ${env.TRON_VAULT}`
  );

  const coder = ethers.AbiCoder.defaultAbiCoder();
  const funcSig =
    "fulfillBatch(bytes,bytes,(bytes32,address,uint256,address,uint256,uint64)[],(uint256,bytes32,uint256)[])";
  const rawParameter = coder
    .encode(
      [
        "bytes",
        "bytes",
        "tuple(bytes32,address,uint256,address,uint256,uint64)[]",
        "tuple(uint256,bytes32,uint256)[]",
      ],
      [payload.publicValues, payload.proofBytes, leaves, lockRefs]
    )
    .slice(2);
  const built = await tw.transactionBuilder.triggerSmartContract(
    vaultHex,
    funcSig,
    { feeLimit: 1_000_000_000, rawParameter },
    [],
    meHex
  );
  // The transaction is signed here, so its id is known before it is sent. A send that throws
  // without the node's answer may still have gone out, and is looked for by that id; only a
  // node refusing it (other than as a duplicate of one it holds) fails the settlement.
  const signed = await tw.trx.sign(built.transaction);
  const id = built.transaction.txID;
  // The id goes to stdout before the transaction is sent; the service journals it then.
  await new Promise((resolve) => process.stdout.write(`${id}\n`, resolve));
  let sent;
  try {
    sent = await tw.trx.sendRawTransaction(signed);
  } catch (e) {
    console.error(`relayer: no answer sending ${id} (${e.message || e}); its receipt decides whether it went out`);
  }
  if (sent && !sent.result && sent.code !== "DUP_TRANSACTION_ERROR") {
    console.error(`fulfillBatch not broadcast: ${sent.code || "refused"} ${nodeMessage(sent.message)}`);
    process.exit(1);
  }
  // A read that fails is read again, and a receipt never seen leaves the settlement
  // unconfirmed rather than failed. Reads stop, a pending one included, before the service's
  // command timeout would kill the relayer; a solidity node takes about a minute to report one.
  const until = commandDeadline();
  let info;
  while (!(info && info.receipt) && Date.now() < until) {
    await new Promise((r) => setTimeout(r, Math.max(Math.min(RECEIPT_POLL_MS, until - Date.now()), 0)));
    try {
      info = await beforeDeadline(tw.trx.getTransactionInfo(id), until);
    } catch (e) {
      console.error(`relayer: receipt of ${id} unread (${e.message || e}); reading it again`);
    }
  }
  if (!(info && info.receipt)) {
    console.error(`broadcast ${id}, but saw no receipt for it; the service waits on it`);
    exitWith("", UNCONFIRMED_EXIT);
    return;
  }
  const ok = info.receipt.result === "SUCCESS";
  if (!ok) {
    // stderr is surfaced verbatim by the service's S4 submit failure log, so the
    // decoded require() string ("vault: stale root", …) reaches the operator.
    console.error(
      `fulfillBatch tx ${id} -> ${info?.receipt?.result || "unknown"}: ${revertReason(info)}`
    );
    process.exit(1);
  }
  console.error(`settled: https://nile.tronscan.org/#/transaction/${id}`);
}

// TronWeb reports a node's refusal as hex-encoded text.
function nodeMessage(message) {
  if (typeof message !== "string") return "";
  return /^([0-9a-f]{2})+$/i.test(message) ? Buffer.from(message, "hex").toString() : message;
}

// Each release (a nullifier and the transaction the settlement log names for it) is
// confirmed only if `transactionInfo` — a solidity node's, which reports only solidified,
// final transactions — shows that transaction succeeded with the vault's Released event for
// the nullifier.
async function confirmReleases(transactionInfo, vaultHex, releases) {
  const confirmed = [];
  const unconfirmed = [];
  for (const { nullifier, txid } of releases) {
    const info = await transactionInfo(String(txid).replace(/^0x/i, ""));
    const reason = !info || !info.id
      ? "the confirmation node has no solidified transaction by that id"
      : info.receipt?.result !== "SUCCESS"
        ? `the transaction did not succeed (${info.receipt?.result || info.result || "no result"})`
        : !releaseLogged(info.log, { vault: vaultHex, topic: RELEASED_TOPIC, nullifier })
          ? "the transaction emitted no Released event for the nullifier from the vault"
          : null;
    if (reason) unconfirmed.push({ nullifier, txid, reason });
    else confirmed.push({ nullifier, txid });
  }
  return { confirmed, unconfirmed };
}

// What became of each settlement transaction, as `relayer-eth.js receipt` reports it: a
// solidity node reports only solidified, final transactions, so one it holds is "confirmed"
// or "reverted"; one only the full node knows is "pending", and one neither knows "unknown".
async function settlementStates(transactionInfo, transaction, txids) {
  const settlements = [];
  for (const txid of txids) {
    const id = String(txid).replace(/^0x/i, "");
    const info = await transactionInfo(id);
    if (info && info.id) {
      const state = info.receipt?.result === "SUCCESS" ? "confirmed" : "reverted";
      settlements.push({ txid, state, confirmations: 1 });
      continue;
    }
    let known;
    try {
      known = await transaction(id);
    } catch (e) {
      if (!/not found/i.test(String(e?.message || e))) throw e;
    }
    settlements.push({ txid, state: known && known.txID ? "pending" : "unknown", confirmations: 0 });
  }
  return { settlements };
}

async function receiptFromStdin() {
  const { txids = [] } = JSON.parse(await readStdin());
  const env = loadEnv();
  const base = (env.TRON_RPC_URL || "https://nile.trongrid.io").replace(/\/$/, "");
  const tw = new TronWeb({ fullHost: base });
  const out = await settlementStates(
    (id) => tw.trx.getTransactionInfo(id),
    (id) => tw.trx.getTransaction(id),
    txids
  );
  console.error(`relayer receipt --stdin: ${out.settlements.map((s) => `${s.txid} ${s.state}`).join(", ") || "nothing asked"}`);
  process.stdout.write(JSON.stringify(out));
}

async function confirmFromStdin() {
  const { releases = [] } = JSON.parse(await readStdin());
  const env = loadEnv();
  const endpoint = (url) => String(url || "").trim().replace(/\/+$/, "");
  const base = endpoint(env.TRON_CONFIRM_RPC_URL);
  if (!base) throw new Error("TRON_CONFIRM_RPC_URL not set: no second node to confirm a release through");
  if (base.toLowerCase() === endpoint(env.TRON_RPC_URL || "https://nile.trongrid.io").toLowerCase()) {
    throw new Error("TRON_CONFIRM_RPC_URL is TRON_RPC_URL: a release must be confirmed through a second, independent node");
  }
  const tw = new TronWeb({ fullHost: base });
  const out = await confirmReleases((txid) => tw.trx.getTransactionInfo(txid), tw.address.toHex(env.TRON_VAULT), releases);
  console.error(`relayer confirm --stdin: ${out.confirmed.length} of ${releases.length} release(s) confirmed on ${base}`);
  process.stdout.write(JSON.stringify(out));
}

function toTronHex(tw, address) {
  const text = String(address);
  if (/^T[1-9A-HJ-NP-Za-km-z]{33}$/.test(text)) return tw.address.toHex(text);
  const hex = text.replace(/^0x/i, "");
  return hex.length === 40 ? "41" + hex : hex;
}

// Lock digests are read at the head: TronWeb constant calls take no block tag. The
// rejection names its kind, "lock" (final for the burn) or "recipient" (retried).
async function unknownLock(vault, lockRefs) {
  for (const ref of lockRefs) {
    const nonce = BigInt(ref.nonce);
    const stored = String(await vault.lockDigest(nonce.toString()).call());
    if (stored.toLowerCase().replace(/^0x/, "") !== ref.digest.toLowerCase().replace(/^0x/, "")) {
      return `lock ${nonce} digest ${ref.digest} is not the vault's ${stored}`;
    }
  }
  return null;
}

async function lockRejections(vault, leaves) {
  const rejected = [];
  for (const leaf of leaves) {
    const reason = await unknownLock(vault, leaf.lockRefs || []);
    if (reason) rejected.push({ nullifier: leaf.nullifier, reason, kind: "lock" });
  }
  return rejected;
}

async function simulateFromStdin() {
  const payload = JSON.parse(await readStdin());
  const env = loadEnv();
  const base = (env.TRON_RPC_URL || "https://nile.trongrid.io").replace(/\/$/, "");
  const tw = new TronWeb({ fullHost: base, privateKey: env.TRON_SK });
  const vaultHex = tw.address.toHex(env.TRON_VAULT);
  const abi = JSON.parse(
    fs.readFileSync(
      path.join(__dirname, "..", "artifacts/contracts/UnicityBridgeVault.sol/UnicityBridgeVault.json"),
      "utf8"
    )
  ).abi;
  const vault = tw.contract(abi, vaultHex);
  const rejected = await lockRejections(vault, payload.leaves || []);
  if (await vault.PULL_PAYMENTS().call()) {
    process.stdout.write(JSON.stringify({ rejected }));
    return;
  }
  const assetHex = toTronHex(tw, await vault.ASSET().call());
  const coder = ethers.AbiCoder.defaultAbiCoder();
  const now = BigInt(Math.floor(Date.now() / 1000));

  async function transferReverts(to, amount) {
    if (toTronHex(tw, to).toLowerCase() === vaultHex.toLowerCase()) return null;
    const parameter = coder.encode(["address", "uint256"], [to, amount]).slice(2);
    const r = await fetch(base + "/wallet/triggerconstantcontract", {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({
        owner_address: vaultHex,
        contract_address: assetHex,
        function_selector: "transfer(address,uint256)",
        parameter,
        visible: false,
      }),
    });
    const j = await r.json();
    if (j.Error) throw new Error(`triggerconstantcontract: ${j.Error}`);
    if (j.result && j.result.result === true && !j.result.message) return null;
    return revertReason({ contractResult: j.constant_result, resMessage: j.result && j.result.message });
  }

  const refused = new Set(rejected.map((r) => r.nullifier));
  for (const leaf of payload.leaves || []) {
    if (refused.has(leaf.nullifier)) continue;
    const fee =
      BigInt(leaf.feeRecipient) !== 0n && now <= BigInt(leaf.deadline) ? BigInt(leaf.feeAmount) : 0n;
    const principal = BigInt(leaf.amount) - fee;
    let reason = principal > 0n ? await transferReverts(leaf.recipient, principal) : null;
    if (!reason && fee > 0n) reason = await transferReverts(leaf.feeRecipient, fee);
    if (reason) rejected.push({ nullifier: leaf.nullifier, reason, kind: "recipient" });
  }
  console.error(
    `relayer simulate --stdin: ${(payload.leaves || []).length} leaf(ves), ${rejected.length} rejected`
  );
  process.stdout.write(JSON.stringify({ rejected }));
}

async function main() {
  const cmd = process.argv[2];
  if (cmd === "scan") return scan();
  if (cmd === "events") return events();
  if (cmd === "simulate" && process.argv[3] === "--stdin") return simulateFromStdin();
  if (cmd === "confirm" && process.argv[3] === "--stdin") return confirmFromStdin();
  if (cmd === "receipt" && process.argv[3] === "--stdin") return receiptFromStdin();
  if (cmd === "settle") {
    if (process.argv[3] === "--stdin") return settleFromStdin();
    const [, , , bundle, settlePath] = process.argv;
    if (!bundle || !settlePath) throw new Error("usage: relayer.js settle <bundle.json> <settle.json>");
    return settle(bundle, settlePath);
  }
  console.log(
    "usage: relayer.js scan | events | settle <bundle.json> <settle.json> | settle --stdin | simulate --stdin | confirm --stdin | receipt --stdin"
  );
}

module.exports = { lockRejections, confirmReleases, settlementStates };

if (require.main === module) {
  main().catch((e) => {
    console.error(e.message || e);
    process.exit(1);
  });
}
