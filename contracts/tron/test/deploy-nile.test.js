const { spawnSync } = require("node:child_process");
const fs = require("node:fs");
const os = require("node:os");
const path = require("node:path");
const { expect } = require("chai");
const { ethers } = require("hardhat");
const { groupedConfigHash, verifyVaultPins } = require("../scripts/deploy-pins.js");

const KEY_FILE = "prover/guest-elf/bridge-return-sp1-guest.vkey";
const KEY = fs.readFileSync(path.resolve(__dirname, "../../..", KEY_FILE), "utf8").trim();
const HISTORICAL = require("../../../deployments/nile/nile-usdt.json").deployment.vkey;

describe("Nile grouped vault deployment", () => {
  it("rejects a missing, malformed or historical key before loading deployer settings", () => {
    const root = fs.mkdtempSync(path.join(os.tmpdir(), "bridge-deploy-cli-"));
    try {
      const script = path.join(root, "contracts/tron/scripts/deploy-nile.js");
      const keyFile = path.join(root, KEY_FILE);
      fs.mkdirSync(path.dirname(script), { recursive: true });
      fs.mkdirSync(path.dirname(keyFile), { recursive: true });
      fs.copyFileSync(path.join(__dirname, "../scripts/deploy-nile.js"), script);
      fs.copyFileSync(path.join(__dirname, "../scripts/deploy-pins.js"), path.join(path.dirname(script), "deploy-pins.js"));
      fs.writeFileSync(keyFile, KEY + "\n");
      const env = { NODE_PATH: require.resolve.paths("tronweb").join(path.delimiter) };

      for (const command of ["real-vault", "vault-only"]) {
        for (const [args, error] of [
          [[], `usage: ${command}`],
          [["0x12"], "vkey must match the pinned grouped guest ELF"],
          [[HISTORICAL], "vkey must match the pinned grouped guest ELF"],
        ]) {
          const result = spawnSync(process.execPath, [script, command, "fixture", ...args], { env, encoding: "utf8", timeout: 5000 });
          expect(result.error).to.equal(undefined);
          expect(result.status).to.equal(1);
          expect(result.stderr).to.include(error);
          expect(result.stderr).not.to.include("ENOENT");
          expect(result.stdout).to.equal("");
        }
      }
    } finally {
      fs.rmSync(root, { force: true, recursive: true });
    }
  });

  it("checks VKEY and the stamped v2 CONFIG_HASH on a deployed vault", async () => {
    const [deployer] = await ethers.getSigners();
    const asset = await ethers.deployContract("MockTRC20");
    const verifier = await ethers.deployContract("MockProofVerifier");
    const cfg = {
      sourceChainId: 3448148188n, vault: deployer.address, asset: await asset.getAddress(),
      tokenType: ethers.id("type"), coinId: ethers.id("coin"), reasonTag: 39048n,
      lockDomain: ethers.id("lock"), nullifierDomain: ethers.id("nullifier"),
    };
    const vault = await ethers.deployContract("UnicityBridgeVault", [
      cfg, await verifier.getAddress(), KEY, deployer.address, false,
    ]);
    const expected = groupedConfigHash(cfg, await vault.getAddress());
    // Supply the two read calls from a contract deployed by Hardhat.
    const readVkey = () => vault.VKEY();
    const readConfigHash = () => vault.CONFIG_HASH();
    await verifyVaultPins(readVkey, readConfigHash, KEY, expected);
    await expect(verifyVaultPins(readVkey, readConfigHash, HISTORICAL, expected)).to.be.rejectedWith("deployed VKEY mismatch");
    await expect(verifyVaultPins(readVkey, readConfigHash, KEY, groupedConfigHash(cfg, deployer.address)))
      .to.be.rejectedWith("deployed CONFIG_HASH mismatch");
  });
});
