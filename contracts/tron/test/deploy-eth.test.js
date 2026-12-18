const { spawnSync } = require("node:child_process");
const fs = require("node:fs");
const path = require("node:path");
const { expect } = require("chai");
const { ethers } = require("hardhat");
const { deployVault } = require("../scripts/deploy-eth.js");
const { verifyVaultPins } = require("../scripts/deploy-pins.js");

const KEY = fs.readFileSync(path.resolve(__dirname, "../../../prover/guest-elf/bridge-return-sp1-guest.vkey"), "utf8").trim();
const HISTORICAL = require("../../../deployments/sepolia/sepolia-usdc.json").deployment.vkey;

describe("Sepolia grouped vault deployment", () => {
  it("rejects a missing, malformed or historical key before connecting to the RPC", () => {
    const script = path.join(__dirname, "../scripts/deploy-eth.js");
    for (const [args, error] of [
      [[], "usage: vault <asset> <vkey>"],
      [["0x12"], "vkey must match the pinned grouped guest ELF"],
      [[HISTORICAL], "vkey must match the pinned grouped guest ELF"],
    ]) {
      const result = spawnSync(process.execPath, [script, "vault", ethers.ZeroAddress, ...args], { encoding: "utf8", timeout: 5000 });
      expect(result.error).to.equal(undefined);
      expect(result.status).to.equal(1);
      expect(result.stderr).to.include(error);
      expect(result.stdout).to.equal("");
    }
  });

  it("deploys a vault with the pinned key and verifies its stamped config hash", async () => {
    const [signer] = await ethers.getSigners();
    const asset = await ethers.deployContract("MockTRC20");
    const verifier = await ethers.deployContract("MockProofVerifier");
    const address = await deployVault({
      env: { ETH_SP1_GATEWAY: await verifier.getAddress() },
      chainId: 11155111, signer, address: signer.address,
    }, await asset.getAddress(), KEY);
    const vault = await ethers.getContractAt("UnicityBridgeVault", address);
    expect(await vault.VKEY()).to.equal(KEY);
    const configHash = await vault.CONFIG_HASH();
    const readVkey = () => vault.VKEY();
    const readConfigHash = () => vault.CONFIG_HASH();
    await expect(verifyVaultPins(readVkey, readConfigHash, HISTORICAL, configHash))
      .to.be.rejectedWith("deployed VKEY mismatch");
    await expect(verifyVaultPins(readVkey, readConfigHash, KEY, ethers.ZeroHash))
      .to.be.rejectedWith("deployed CONFIG_HASH mismatch");
  });
});
