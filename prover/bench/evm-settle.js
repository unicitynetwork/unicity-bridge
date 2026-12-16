// Run from contracts/tron on Hardhat's in-process EVM. First prepare the two
// wires with BRIDGE_BENCH_MODE=prepare, prove them using sp1-groth16-files,
// then rerun in settle mode with both proof JSON files in the evidence directory.
// Each invocation deploys at the same local addresses.
const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");
const { execFileSync } = require("node:child_process");
const { createRequire } = require("node:module");
const hardhatRequire = createRequire(path.join(process.cwd(), "hardhat.config.js"));
const { ethers, network } = hardhatRequire("hardhat");
const { settledLog } = hardhatRequire("./scripts/relayer-eth.js");
const { CHAIN_FAMILY, bridgeConfig } = hardhatRequire("./scripts/deploy-eth.js");

const repo = path.join(__dirname, "../..");
const out = process.env.BRIDGE_BENCH_EVIDENCE;
const host = process.env.BRIDGE_BENCH_HOST;
const read = file => JSON.parse(fs.readFileSync(file, "utf8"));
const file = name => path.join(out, name);
const json = (name, value) => fs.writeFileSync(file(name), JSON.stringify(value, null, 2) + "\n");
const hostJson = (...args) => JSON.parse(execFileSync(host, args, { encoding: "utf8" }));

async function main() {
  assert.equal(network.name, "hardhat");
  assert(out && host, "set BRIDGE_BENCH_EVIDENCE and BRIDGE_BENCH_HOST");
  const mode = process.env.BRIDGE_BENCH_MODE ?? "settle";
  assert(["prepare", "settle"].includes(mode), "BRIDGE_BENCH_MODE must be prepare or settle");
  const proofs = mode === "settle" ? [1, 2].map(index => {
    const proof = read(file(`batch-${index}.proof.json`));
    assert.equal(proof.proof_mode, "groth16", `batch ${index} must have a Groth16 proof`);
    assert(ethers.getBytes(proof.proof_bytes).length > 0, `batch ${index} has an empty proof`);
    return proof;
  }) : [];
  fs.mkdirSync(out, { recursive: true });
  const [admin, recipient] = await ethers.getSigners();
  const asset = await ethers.deployContract("MockTRC20");
  const verifier = await ethers.deployContract("SP1Verifier");
  const predicted = ethers.getCreateAddress({ from: admin.address, nonce: await ethers.provider.getTransactionCount(admin.address) });
  const chainId = Number((await ethers.provider.getNetwork()).chainId);
  const deploymentConfig = bridgeConfig(chainId, await asset.getAddress(), predicted);
  json("config-input.json", {
    source_chain_id: chainId,
    chain_family: CHAIN_FAMILY, asset: deploymentConfig.asset, vault: predicted,
    reason_tag: deploymentConfig.reasonTag, lock_domain: deploymentConfig.lockDomain,
    nullifier_domain: deploymentConfig.nullifierDomain,
  });
  const cfg = hostJson("emit-config", file("config-input.json"));
  assert.equal(cfg.chain_family, "eip155");
  assert.equal(cfg.token_type, deploymentConfig.tokenType);
  assert.equal(cfg.coin_id, deploymentConfig.coinId);
  const key = fs.readFileSync(path.join(repo, "prover/guest-elf/bridge-return-sp1-guest.vkey"), "utf8").trim();
  const vault = await ethers.deployContract("UnicityBridgeVault", [deploymentConfig, await verifier.getAddress(), key, admin.address, false]);
  assert.equal(await vault.CONFIG_HASH(), cfg.config_hash);
  assert.equal(await vault.VKEY(), key);
  assert.equal(await vault.spentRoot(), ethers.ZeroHash);
  const deployment = await vault.deploymentTransaction().wait();

  const first = hostJson("emit-settlement", file("config-input.json"), recipient.address, "1000000");
  json("second-input.json", {
    ...cfg, recipient: recipient.address, amount: 800000, nonce: 1, salt: 67,
    prior_nullifiers: [first.leaf.nullifier],
  });
  const second = hostJson("emit-settlement-continued", file("second-input.json"));
  const batches = [first, second];
  assert.equal(second.public_values.spent_root_old, first.public_values.spent_root_new);
  for (const [index, batch] of batches.entries()) {
    json(`batch-${index + 1}.fixture.json`, batch);
    fs.writeFileSync(file(`batch-${index + 1}.wire`), ethers.getBytes(batch.guest_wire_input));
  }
  if (mode === "prepare") return;

  await (await vault.setTrustBaseAllowed(first.public_values.trust_base_hash, true)).wait();
  const results = [];
  const calls = [];
  for (const [index, batch] of batches.entries()) {
    const proof = proofs[index];
    assert.equal(proof.vkey, key);
    const seed = batch.lock_seed;
    await (await asset.mint(admin.address, seed.amount)).wait();
    await (await asset.approve(await vault.getAddress(), seed.amount)).wait();
    const lock = await (await vault.lock(seed.amount, seed.unicity_token_id, seed.recipient_commitment)).wait();
    assert.equal(await vault.lockDigest(seed.nonce), batch.lock_ref.digest);
    assert.equal(await vault.spentRoot(), batch.public_values.spent_root_old);
    const leaf = batch.leaf;
    const args = [proof.public_values, proof.proof_bytes, [[
      leaf.nullifier, leaf.recipient, leaf.amount, leaf.fee_recipient, leaf.fee_amount, leaf.deadline,
    ]], [[batch.lock_ref.nonce, batch.lock_ref.digest, batch.lock_ref.gross_amount]]];
    calls.push(args);
    const tx = await vault.fulfillBatch(...args);
    const receipt = await tx.wait();
    assert.equal(await vault.spentRoot(), batch.public_values.spent_root_new);
    assert.equal(await vault.lockRemaining(seed.nonce), 0n);
    results.push({ txid: receipt.hash, gas: Number(receipt.gasUsed), depositGas: Number(lock.gasUsed), calldataBytes: ethers.getBytes(tx.data).length });
  }
  assert.equal(await asset.balanceOf(recipient.address), 1800000n);
  await assert.rejects(vault.fulfillBatch.staticCall(...calls[0]), /vault: stale root/);
  json("events.json", await settledLog(vault, deployment.blockNumber));
  const replay = hostJson("s2-rebuild", file("events.json"));
  assert.equal(replay.spent_count, 2);
  assert.equal(replay.verified_against_chain, true);
  assert.equal(replay.spent_root, await vault.spentRoot());
  json("settlement-result.json", { results, replay });
  console.log(JSON.stringify({ results, replay }));
}

main().catch(error => {
  console.error(error);
  process.exitCode = 1;
});
