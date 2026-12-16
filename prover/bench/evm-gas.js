// Run on Hardhat's local EVM from contracts/tron:
//   npx hardhat run ../../prover/bench/evm-gas.js
const fs = require("node:fs");
const path = require("node:path");
const { createRequire } = require("node:module");
const { ethers, network } = createRequire(path.join(process.cwd(), "hardhat.config.js"))("hardhat");

const abi = ethers.AbiCoder.defaultAbiCoder();
const trust = ethers.id("benchmark trust base");
const bundle = JSON.parse(fs.readFileSync(
  process.env.BRIDGE_BENCH_VERIFIER_BUNDLE ?? path.join(__dirname, "../../protocol/vectors/proof/b1-groth16.json"),
  "utf8",
));
const proof = bundle.proof_bytes;
const leafTypes = ["bytes32", "address", "uint256", "address", "uint256", "uint64"];
const refTypes = ["uint256", "bytes32", "uint256"];

function root(types, entries) {
  return ethers.keccak256(ethers.concat(entries.map(entry => abi.encode(types, entry))));
}

async function metrics(tx) {
  const receipt = await tx.wait();
  const data = ethers.getBytes(tx.data);
  const intrinsic = data.reduce((gas, byte) => gas + (byte === 0 ? 4 : 16), 21000);
  const totalGas = Number(receipt.gasUsed);
  return { bytes: data.length, totalGas, gasAboveIntrinsic: totalGas - intrinsic };
}

async function settle(admin, recipient, verifier, batch, groups) {
  const asset = await ethers.deployContract("MockTRC20");
  const cfg = [
    11155111, ethers.ZeroAddress, await asset.getAddress(),
    ethers.id("token"), ethers.id("coin"), 39048, ethers.id("lock"), ethers.id("nullifier"),
  ];
  const vault = await ethers.deployContract("UnicityBridgeVault", [
    cfg, await verifier.getAddress(), bundle.vkey, admin.address, false,
  ]);
  await (await vault.setTrustBaseAllowed(trust, true)).wait();
  const leaves = Array.from({ length: batch }, (_, index) => [
    ethers.id(`burn-${index}`), recipient.address, 100n, ethers.ZeroAddress, 0n, 0,
  ]);
  const gross = BigInt(100 * batch / groups);
  const locked = gross + 1n; // Leave each lock nonzero to keep the storage refund comparable.
  await (await asset.mint(admin.address, locked * BigInt(groups))).wait();
  await (await asset.approve(await vault.getAddress(), ethers.MaxUint256)).wait();
  const refs = [];
  const deposits = [];
  for (let nonce = 0; nonce < groups; nonce++) {
    const tx = await vault.lock(locked, ethers.id(`lock-${nonce}`), ethers.id(`recipient-${nonce}`));
    deposits.push((await metrics(tx)).totalGas);
    refs.push([nonce, await vault.lockDigest(nonce), gross]);
  }
  const publicValues = abi.encode(
    ["bytes32", "bytes32", "bytes32", "bytes32", "bytes32", "bytes32", "bytes32", "uint32", "uint256"],
    [await vault.DOMAIN_TAG(), await vault.CONFIG_HASH(), trust, ethers.ZeroHash, ethers.id("new root"),
      root(leafTypes, leaves), root(refTypes, refs), batch, 100 * batch],
  );
  const tx = await vault.fulfillBatch(publicValues, proof, leaves, refs);
  console.log(JSON.stringify({
    operation: "mockSettlement", batch, groups, firstDepositGas: deposits[0],
    lastDepositGas: deposits.at(-1), ...await metrics(tx),
  }));
}

async function main() {
  if (network.name !== "hardhat") throw new Error("run this benchmark on the in-process Hardhat EVM");
  // This fixture measures the real verifier separately from the vault's storage and payouts.
  const [admin, recipient] = await ethers.getSigners();
  const verifier = await ethers.deployContract("SP1Verifier");
  const verify = await verifier["verifyProof(bytes32,bytes,bytes)"].send(bundle.vkey, bundle.public_values, proof);
  console.log(JSON.stringify({ operation: "realVerifier", proofBytes: ethers.getBytes(proof).length, ...await metrics(verify) }));
  const mock = await ethers.deployContract("MockProofVerifier");
  for (const batch of [1, 2, 8, 32, 64]) {
    for (const groups of new Set([1, batch])) {
      await settle(admin, recipient, mock, batch, groups);
    }
  }
}

main().catch(error => {
  console.error(error);
  process.exitCode = 1;
});
