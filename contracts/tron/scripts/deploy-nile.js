// Deploy bridge contracts to Tron Nile (04-deployment.md). Reads the repo-root
// .env for TRON_RPC_URL / TRON_SK / TRON_ACCOUNT and the bridged asset/config.
//
// Usage (from contracts/tron, after `npm run build` to produce artifacts/):
//   node scripts/deploy-nile.js mock-verifier        # deploy MockProofVerifier
//   node scripts/deploy-nile.js verifier             # deploy SP1Verifier (v6.1.0)
//   node scripts/deploy-nile.js real-vault <asset> <grouped-vkey>
//   node scripts/deploy-nile.js balance              # print deployer balance
//
// The vault stamps its own address into CONFIG_HASH. Tron derives the address
// from the deployment transaction, so the hash is checked after deployment.

const fs = require("fs");
const path = require("path");
const crypto = require("crypto");

const TronWebLib = require("tronweb");
const TronWeb = TronWebLib.TronWeb || TronWebLib.default || TronWebLib;
const ethers = require("ethers");

// Canonical bridge config derivations (must match Rust bridge-return-core and the
// TS plugin): token_type / coin_id are SHA-256 over a domain-tagged string of the
// decimal chain id and the lowercase 20-byte EVM-form asset hex (00 §1/§2).
function sha256Hex(s) {
  return "0x" + crypto.createHash("sha256").update(Buffer.from(s, "utf8")).digest("hex");
}
function deriveTokenType(chainIdStr, assetEvmHex) {
  return sha256Hex(`unicity-bridge:tron:${chainIdStr}:${assetEvmHex}`);
}
function deriveCoinId(chainIdStr, assetEvmHex) {
  return sha256Hex(`unicity-bridge-coin:tron:${chainIdStr}:${assetEvmHex}`);
}

// Canonical domain separators (interop §1; same values as protocol/vectors/config-00).
const LOCK_DOMAIN = "0x158b847f78b3910a5f5f42820de61abba1bf5ae1fbb29dabfba09118f393f932";
const NULLIFIER_DOMAIN = "0xd4530e4ea58fc8e38f84506e62b421476c3eeec70f4cbebefc32688a510e2d5d";
const REASON_TAG = 39048;
const VKEY_PLACEHOLDER = "0x" + "00".repeat(32); // M2 mock: vkey unused by the mock verifier
const GROUPED_VKEY_PATH = path.join(__dirname, "../../../prover/guest-elf/bridge-return-sp1-guest.vkey");

function requireGroupedVkey(vkey, usage) {
  if (!vkey) throw new Error(usage);
  const expected = fs.readFileSync(GROUPED_VKEY_PATH, "utf8").trim();
  if (!ethers.isHexString(expected, 32) || expected === VKEY_PLACEHOLDER) {
    throw new Error("invalid verifying key pin for the grouped guest ELF");
  }
  if (!ethers.isHexString(vkey, 32) || vkey.toLowerCase() !== expected.toLowerCase()) {
    throw new Error("vkey must match the pinned grouped guest ELF");
  }
  return expected;
}

function groupedConfigHash(cfg, vaultAddress) {
  const [chainId, , asset, tokenType, coinId, reasonTag, lockDomain, nullifierDomain] = cfg;
  return ethers.keccak256(ethers.AbiCoder.defaultAbiCoder().encode(
    ["string", "uint64", "address", "address", "bytes32", "bytes32", "uint64", "bytes32", "bytes32"],
    ["unicity-bridge-return-config:v2", chainId, vaultAddress, asset, tokenType, coinId, reasonTag, lockDomain, nullifierDomain],
  ));
}

async function verifyVaultPins(vault, expectedVkey, expectedConfigHash) {
  let actual;
  for (let attempt = 0; attempt < 12; attempt++) {
    try {
      actual = await Promise.all([vault.VKEY().call(), vault.CONFIG_HASH().call()]);
      break;
    } catch (error) {
      if (attempt === 11) throw new Error("could not read deployed VKEY and CONFIG_HASH", { cause: error });
      await new Promise((resolve) => setTimeout(resolve, 3000));
    }
  }
  const [vkey, configHash] = actual;
  for (const [field, observed, expected] of [
    ["VKEY", vkey, expectedVkey],
    ["CONFIG_HASH", configHash, expectedConfigHash],
  ]) {
    const normalized = typeof observed === "string" ? `0x${observed.replace(/^0x/i, "").toLowerCase()}` : "";
    if (normalized !== expected.toLowerCase()) {
      throw new Error(`deployed ${field} mismatch: expected ${expected}, got ${observed}`);
    }
  }
}

function loadEnv() {
  const envPath = path.join(__dirname, "..", "..", "..", ".env");
  const env = {};
  for (const line of fs.readFileSync(envPath, "utf8").split("\n")) {
    const m = line.match(/^\s*([A-Za-z0-9_]+)\s*=\s*(.*)\s*$/);
    if (m && !line.trim().startsWith("#")) env[m[1]] = m[2];
  }
  return env;
}

function artifact(name, file) {
  const p = path.join(__dirname, "..", "artifacts", "contracts", file);
  const j = JSON.parse(fs.readFileSync(p, "utf8"));
  return { abi: j.abi, bytecode: j.bytecode };
}

// Tron base58 / 41-hex address -> EVM 0x-20-byte form (for ABI encoding).
function toEvm(tronWeb, addr) {
  return "0x" + tronWeb.address.toHex(addr).slice(2);
}

// Deploy a contract with constructor args. TronWeb's contract().new mis-encodes
// struct (tuple) params, so we ABI-encode the constructor with ethers and pass
// `rawParameter` to createSmartContract.
async function deployWithCtor(tronWeb, ownerHex, name, art, ctorValues) {
  console.log(`Deploying ${name} ...`);
  const iface = new ethers.Interface(art.abi);
  const rawParameter = iface.encodeDeploy(ctorValues).slice(2);
  const tx = await tronWeb.transactionBuilder.createSmartContract(
    {
      abi: art.abi,
      bytecode: art.bytecode.replace(/^0x/, ""),
      rawParameter,
      feeLimit: 1_900_000_000, // <= account balance; the actual energy is what's charged
      callValue: 0,
      name: name.slice(0, 32), // Tron limit: contract name <= 32 chars
    },
    ownerHex,
  );
  const signed = await tronWeb.trx.sign(tx);
  const res = await tronWeb.trx.sendRawTransaction(signed);
  if (!res.result) throw new Error(`broadcast rejected: ${JSON.stringify(res)}`);
  const hexAddr = tx.contract_address;
  const base58 = tronWeb.address.fromHex(hexAddr);
  console.log(`  ${name} deployment submitted for ${base58}  (tx ${res.txid || res.transaction?.txID})`);
  return { base58, hexAddr };
}

// Deploy the Tron-compatible vault against a given verifier (base58).
async function deployVault(tronWeb, env, addr, verifierBase58, { assetBase58 = env.TRON_USDT, vkey }) {
  const chainId = Number(env.TRON_CHAIN_ID || 3448148188);
  // Pull-payment mode: settle by crediting owed[] (recipients withdraw), so a
  // blocklisted/reverting recipient can't brick the batch (§9). Opt in per deploy
  // via TRON_PULL_PAYMENTS=1 (recommended for USDT).
  const pullPayments = env.TRON_PULL_PAYMENTS === "1";
  const assetEvmHex = tronWeb.address.toHex(assetBase58).slice(2).toLowerCase(); // drop 41 prefix
  const ownerHex = tronWeb.address.toHex(addr);
  const cfg = [
    chainId, // sourceChainId
    toEvm(tronWeb, addr), // vault: IGNORED (stamped to address(this)); any valid addr
    toEvm(tronWeb, assetBase58), // asset
    deriveTokenType(String(chainId), assetEvmHex), // tokenType
    deriveCoinId(String(chainId), assetEvmHex), // coinId
    REASON_TAG,
    LOCK_DOMAIN,
    NULLIFIER_DOMAIN,
  ];
  const vaultArt = artifact("UnicityBridgeVault", "UnicityBridgeVault.sol/UnicityBridgeVault.json");
  console.log(
    `(cfg.vault stamped to address(this); asset ${assetBase58}, vkey ${vkey.slice(0, 12)}…, ` +
      `${pullPayments ? "PULL" : "push"}-payment)`,
  );
  const { base58: vaultBase58, hexAddr } = await deployWithCtor(
    tronWeb,
    ownerHex,
    "UnicityBridgeVault",
    vaultArt,
    [cfg, toEvm(tronWeb, verifierBase58), vkey, toEvm(tronWeb, addr), pullPayments],
  );

  // Only print the configuration to use after both immutable pins match.
  const vaultContract = tronWeb.contract(vaultArt.abi, hexAddr);
  const configHash = groupedConfigHash(cfg, toEvm(tronWeb, hexAddr));
  await verifyVaultPins(vaultContract, vkey, configHash);
  console.log(`  verified VKEY:        ${vkey}`);
  console.log(`  verified CONFIG_HASH: ${configHash}`);
  console.log(`  tokenType:   ${cfg[3]}`);
  console.log(`  coinId:      ${cfg[4]}`);
  console.log("\nSet in .env:");
  console.log(`  TRON_VERIFIER=${verifierBase58}`);
  console.log(`  TRON_VAULT=${vaultBase58}`);
  return vaultBase58;
}

async function deployNoArg(tronWeb, label, art) {
  console.log(`Deploying ${label} ...`);
  const instance = await tronWeb.contract().new({
    abi: art.abi,
    bytecode: art.bytecode.replace(/^0x/, ""),
    feeLimit: 5_000_000_000, // 5000 TRX cap
    callValue: 0,
    parameters: [],
  });
  const base58 = tronWeb.address.fromHex(instance.address);
  console.log(`  ${label} deployed at: ${base58}  (hex ${instance.address})`);
  return base58;
}

async function main() {
  const [cmd = "balance", target, suppliedVkey] = process.argv.slice(2);
  const realVault = cmd === "real-vault";
  const vaultOnly = cmd === "vault-only";
  const usage = realVault
    ? "usage: real-vault <asset base58> <grouped-vkey> (needs TRON_VERIFIER_SP1 in .env)"
    : "usage: vault-only <verifier base58> <grouped-vkey> (uses TRON_USDT in .env)";
  if ((realVault || vaultOnly) && !target) throw new Error(usage);
  const vkey = realVault || vaultOnly ? requireGroupedVkey(suppliedVkey, usage) : undefined;

  const env = loadEnv();
  if ((realVault && !env.TRON_VERIFIER_SP1) || (vaultOnly && !env.TRON_USDT)) throw new Error(usage);
  const base = (env.TRON_RPC_URL || "https://nile.trongrid.io").replace(/\/$/, "");
  const tronWeb = new TronWeb({
    fullHost: base,
    privateKey: env.TRON_SK,
    headers: env.TRON_API_KEY ? { "TRON-PRO-API-KEY": env.TRON_API_KEY } : {},
  });

  // The deployer is the account the private key controls (TronWeb sets
  // defaultAddress from TRON_SK) — not necessarily env.TRON_ACCOUNT.
  const addr = tronWeb.defaultAddress.base58;
  if (env.TRON_ACCOUNT && env.TRON_ACCOUNT !== addr) {
    console.log(`note: TRON_SK controls ${addr}, but TRON_ACCOUNT=${env.TRON_ACCOUNT} (using the key's address)`);
  }
  const bal = await tronWeb.trx.getBalance(addr);
  console.log(`Deployer ${addr}: ${bal / 1e6} TRX on ${base}`);

  if (cmd === "balance") return;

  if (cmd === "mock-verifier") {
    await deployNoArg(
      tronWeb,
      "MockProofVerifier",
      artifact("MockProofVerifier", "test/MockProofVerifier.sol/MockProofVerifier.json"),
    );
  } else if (cmd === "verifier") {
    await deployNoArg(
      tronWeb,
      "SP1Verifier",
      artifact("SP1Verifier", "verifier/v6.1.0/SP1VerifierGroth16.sol/SP1Verifier.json"),
    );
  } else if (cmd === "stage-b") {
    // Mock-verifier Stage B: deploy MockProofVerifier + the Tron-compatible vault.
    const verifierAddr = await deployNoArg(
      tronWeb,
      "MockProofVerifier",
      artifact("MockProofVerifier", "test/MockProofVerifier.sol/MockProofVerifier.json"),
    );
    await deployVault(tronWeb, env, addr, verifierAddr, { vkey: VKEY_PLACEHOLDER });
  } else if (vaultOnly) {
    await deployVault(tronWeb, env, addr, target, { vkey });
  } else if (realVault) {
    await deployVault(tronWeb, env, addr, env.TRON_VERIFIER_SP1, { assetBase58: target, vkey });
  } else {
    console.error(`unknown command: ${cmd}`);
    process.exit(1);
  }
}

if (require.main === module) {
  main().catch((e) => {
    console.error(e.message || e);
    process.exit(1);
  });
}

module.exports = { groupedConfigHash, verifyVaultPins };
