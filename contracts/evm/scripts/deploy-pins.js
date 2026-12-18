const fs = require("fs");
const path = require("path");
const ethers = require("ethers");

const GROUPED_VKEY_PATH = path.join(__dirname, "../../../prover/guest-elf/bridge-return-sp1-guest.vkey");

function requireGroupedVkey(vkey, usage) {
  if (!vkey) throw new Error(usage);
  const expected = fs.readFileSync(GROUPED_VKEY_PATH, "utf8").trim();
  if (!ethers.isHexString(expected, 32) || expected === ethers.ZeroHash) {
    throw new Error("invalid verifying key pin for the grouped guest ELF");
  }
  if (!ethers.isHexString(vkey, 32) || vkey.toLowerCase() !== expected.toLowerCase()) {
    throw new Error("vkey must match the pinned grouped guest ELF");
  }
  return expected;
}

function groupedConfigHash(cfg, vaultAddress) {
  const { sourceChainId, asset, tokenType, coinId, reasonTag, lockDomain, nullifierDomain } = cfg;
  return ethers.keccak256(ethers.AbiCoder.defaultAbiCoder().encode(
    ["string", "uint64", "address", "address", "bytes32", "bytes32", "uint64", "bytes32", "bytes32"],
    ["unicity-bridge-return-config:v2", sourceChainId, vaultAddress, asset, tokenType, coinId, reasonTag, lockDomain, nullifierDomain],
  ));
}

async function verifyVaultPins(readVkey, readConfigHash, expectedVkey, expectedConfigHash) {
  let actual;
  for (let attempt = 0; attempt < 12; attempt++) {
    try {
      actual = await Promise.all([readVkey(), readConfigHash()]);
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

module.exports = { requireGroupedVkey, groupedConfigHash, verifyVaultPins };
