// Behavior + property tests for the fresh ZK_BACK3 vault, against a MOCK proof
// verifier (M2): the proof is assumed valid, so these exercise the settlement
// logic — root transition, lock-ref binding, fee/deadline, value conservation,
// replay guard, reverts, reentrancy — exactly per 00 §7/§9 and 01.
const { expect } = require("chai");
const { ethers } = require("hardhat");

const abi = ethers.AbiCoder.defaultAbiCoder();
const VKEY = "0x" + "11".repeat(32);
const TOKEN_TYPE = "0x" + "aa".repeat(32);
const COIN_ID = "0x" + "bb".repeat(32);
const TRUST_BASE = ethers.id("trust-base-1");
const NEW_ROOT = ethers.id("spent-root-1");
const SRC_CHAIN = 728126428n;

// JS re-derivations of the keccak/ABI roots the vault recomputes (00 §7). Kept
// independent of the Solidity library so the two agree by construction.
function returnRoot(leaves) {
  let buf = "0x";
  for (const l of leaves) {
    buf = ethers.concat([
      buf,
      abi.encode(
        ["bytes32", "address", "uint256", "address", "uint256", "uint64"],
        [l[0], l[1], l[2], l[3], l[4], l[5]]
      ),
    ]);
  }
  return ethers.keccak256(buf);
}
function lockRefRoot(refs) {
  let buf = "0x";
  for (const r of refs) {
    buf = ethers.concat([buf, abi.encode(["uint256", "bytes32", "uint256"], [r[0], r[1], r[2]])]);
  }
  return ethers.keccak256(buf);
}
function encodePV(pv) {
  return abi.encode(
    ["tuple(bytes32,bytes32,bytes32,bytes32,bytes32,bytes32,bytes32,uint32,uint256)"],
    [
      [
        pv.domainTag,
        pv.configHash,
        pv.trustBaseHash,
        pv.spentRootOld,
        pv.spentRootNew,
        pv.returnRoot,
        pv.lockRefRoot,
        pv.batchSize,
        pv.totalAmount,
      ],
    ]
  );
}

async function deployVault({
  assetName = "MockTRC20",
  verifierName = "MockProofVerifier",
  pullPayments = false,
} = {}) {
  const [deployer, admin, alice, bob, feeRcpt] = await ethers.getSigners();

  const Asset = await ethers.getContractFactory(assetName);
  const asset = await Asset.connect(deployer).deploy();
  await asset.waitForDeployment();

  const Verifier = await ethers.getContractFactory(verifierName);
  const verifier = await Verifier.connect(deployer).deploy();
  await verifier.waitForDeployment();

  // Predict the vault address so config.vault binds the live deployment.
  const nonce = await ethers.provider.getTransactionCount(deployer.address);
  const predicted = ethers.getCreateAddress({ from: deployer.address, nonce });

  const cfg = {
    sourceChainId: SRC_CHAIN,
    vault: predicted,
    asset: await asset.getAddress(),
    tokenType: TOKEN_TYPE,
    coinId: COIN_ID,
    reasonTag: 39048n,
    lockDomain: "0x" + "cc".repeat(32),
    nullifierDomain: "0x" + "dd".repeat(32),
  };

  const Vault = await ethers.getContractFactory("UnicityBridgeVault");
  const vault = await Vault.connect(deployer).deploy(
    cfg,
    await verifier.getAddress(),
    VKEY,
    admin.address,
    pullPayments
  );
  await vault.waitForDeployment();
  expect(await vault.getAddress()).to.equal(predicted);

  await vault.connect(admin).setTrustBaseAllowed(TRUST_BASE, true);
  return { deployer, admin, alice, bob, feeRcpt, asset, verifier, vault };
}

// Lock `amount` so the vault both holds custody (for payouts) and stores a
// lockDigest we can reference in a batch. Returns the new nonce.
async function lockDeposit(vault, asset, user, amount, tokenId) {
  await asset.mint(user.address, amount);
  await asset.connect(user).approve(await vault.getAddress(), amount);
  const nonce = await vault.nextNonce();
  await vault.connect(user).lock(amount, tokenId, ethers.id("recip-commit:" + tokenId));
  return nonce;
}

// Assemble a self-consistent single-leaf batch (the MOCK verifier accepts any
// proof, so we just need PV to match the vault's stored config/root).
async function buildBatch(vault, { leaves, lockRefs, spentRootOld, spentRootNew = NEW_ROOT }) {
  const total = leaves.reduce((s, l) => s + l[2], 0n);
  const pv = {
    domainTag: await vault.DOMAIN_TAG(),
    configHash: await vault.CONFIG_HASH(),
    trustBaseHash: TRUST_BASE,
    spentRootOld: spentRootOld ?? (await vault.spentRoot()),
    spentRootNew,
    returnRoot: returnRoot(leaves),
    lockRefRoot: lockRefRoot(lockRefs),
    batchSize: leaves.length,
    totalAmount: total,
  };
  return { encoded: encodePV(pv), pv };
}

describe("UnicityBridgeVault — constructor & lock (bridge-in)", () => {
  it("derives CONFIG_HASH/DOMAIN_TAG/ASSET and inits spentRoot to EMPTY_TREE_ROOT", async () => {
    const { vault, asset } = await deployVault();
    expect(await vault.ASSET()).to.equal(await asset.getAddress());
    expect(await vault.spentRoot()).to.equal(await vault.EMPTY_TREE_ROOT());
    expect(await vault.DOMAIN_TAG()).to.equal(
      ethers.keccak256(ethers.toUtf8Bytes("unicity-bridge-return:v1"))
    );
    expect(await vault.CONFIG_HASH()).to.not.equal(ethers.ZeroHash);
  });

  it("stamps address(this) into CONFIG_HASH, ignoring the passed cfg.vault", async () => {
    // The constructor overwrites cfg.vault with address(this) (Tron-compatible:
    // the deploy address can't be predicted). So a "wrong" cfg.vault is accepted
    // and CONFIG_HASH binds the real address, not the passed value.
    const [deployer, admin] = await ethers.getSigners();
    const Asset = await ethers.getContractFactory("MockTRC20");
    const asset = await Asset.deploy();
    await asset.waitForDeployment();
    const Verifier = await ethers.getContractFactory("MockProofVerifier");
    const verifier = await Verifier.deploy();
    await verifier.waitForDeployment();
    const Vault = await ethers.getContractFactory("UnicityBridgeVault");

    const cfgBase = {
      sourceChainId: SRC_CHAIN,
      asset: await asset.getAddress(),
      tokenType: TOKEN_TYPE,
      coinId: COIN_ID,
      reasonTag: 39048n,
      lockDomain: "0x" + "cc".repeat(32),
      nullifierDomain: "0x" + "dd".repeat(32),
    };

    // Deploy with a deliberately wrong cfg.vault — must NOT revert.
    const vault = await Vault.connect(deployer).deploy(
      { ...cfgBase, vault: deployer.address },
      await verifier.getAddress(),
      VKEY,
      admin.address,
      false
    );
    await vault.waitForDeployment();

    // CONFIG_HASH must equal the hash computed with vault = the deployed address,
    // and differ from one computed with the (wrong) passed value.
    const enc = await ethers.getContractFactory("EncodingHarness");
    const harness = await enc.deploy();
    await harness.waitForDeployment();
    const addr = await vault.getAddress();
    const expected = await harness.configHash({ ...cfgBase, vault: addr });
    const wrong = await harness.configHash({ ...cfgBase, vault: deployer.address });
    expect(await vault.CONFIG_HASH()).to.equal(expected);
    expect(await vault.CONFIG_HASH()).to.not.equal(wrong);
  });

  it("lock() stores lockDigest, escrows the asset, guards tokenId, increments nonce", async () => {
    const { vault, asset, alice } = await deployVault();
    const amount = 1_000_000n;
    const tokenId = ethers.id("token-1");
    await asset.mint(alice.address, amount);
    await asset.connect(alice).approve(await vault.getAddress(), amount);
    const commit = ethers.id("commit-1");

    await expect(vault.connect(alice).lock(amount, tokenId, commit))
      .to.emit(vault, "Lock")
      .withArgs(0n, alice.address, amount, tokenId, commit);

    expect(await asset.balanceOf(await vault.getAddress())).to.equal(amount);
    expect(await vault.nextNonce()).to.equal(1n);
    expect(await vault.tokenIdUsed(tokenId)).to.equal(true);

    // lockDigest equals the library derivation (00 §3)
    const Harness = await ethers.getContractFactory("EncodingHarness");
    const h = await Harness.deploy();
    const expected = await h.lockDigest(
      SRC_CHAIN,
      await vault.getAddress(),
      0n,
      await asset.getAddress(),
      TOKEN_TYPE,
      COIN_ID,
      amount,
      tokenId,
      commit
    );
    expect(await vault.lockDigest(0n)).to.equal(expected);

    await expect(vault.connect(alice).lock(amount, tokenId, commit)).to.be.revertedWith(
      "vault: tokenId already locked"
    );
  });

  it("lock() rejects zero amount / tokenId / recipient", async () => {
    const { vault, asset, alice } = await deployVault();
    await asset.mint(alice.address, 10n);
    await asset.connect(alice).approve(await vault.getAddress(), 10n);
    await expect(vault.connect(alice).lock(0, ethers.id("t"), ethers.id("c"))).to.be.revertedWith(
      "vault: zero amount"
    );
    await expect(vault.connect(alice).lock(1, ethers.ZeroHash, ethers.id("c"))).to.be.revertedWith(
      "vault: zero tokenId"
    );
    await expect(vault.connect(alice).lock(1, ethers.id("t"), ethers.ZeroHash)).to.be.revertedWith(
      "vault: zero recipient"
    );
  });
});

describe("UnicityBridgeVault — fulfillBatch (bridge-back, mock proof)", () => {
  it("settles a single leaf: pays principal + fee within deadline, advances root, emits", async () => {
    const { vault, asset, alice, bob, feeRcpt } = await deployVault();
    const locked = 1_000_000n;
    const nonce = await lockDeposit(vault, asset, alice, locked, ethers.id("dep-1"));
    const digest = await vault.lockDigest(nonce);

    const amount = 400_000n;
    const fee = 1_000n;
    const future = 1_900_000_000n; // > block.timestamp
    const leaf = [ethers.id("nul-1"), bob.address, amount, feeRcpt.address, fee, future];
    const { encoded } = await buildBatch(vault, { leaves: [leaf], lockRefs: [[nonce, digest, leaf[2]]] });

    await expect(vault.fulfillBatch(encoded, "0x", [leaf], [[nonce, digest, leaf[2]]]))
      .to.emit(vault, "Released")
      .withArgs(ethers.id("nul-1"), bob.address, amount, feeRcpt.address, fee, future)
      .and.to.emit(vault, "BatchFulfilled")
      .withArgs(ethers.ZeroHash, NEW_ROOT, 1, amount);

    expect(await asset.balanceOf(bob.address)).to.equal(amount - fee);
    expect(await asset.balanceOf(feeRcpt.address)).to.equal(fee);
    expect(await asset.balanceOf(await vault.getAddress())).to.equal(locked - amount);
    expect(await vault.spentRoot()).to.equal(NEW_ROOT);
  });

  it("deadline gates the fee only: past deadline pays full principal, no fee", async () => {
    const { vault, asset, alice, bob, feeRcpt } = await deployVault();
    const nonce = await lockDeposit(vault, asset, alice, 1_000_000n, ethers.id("dep-1"));
    const digest = await vault.lockDigest(nonce);

    const amount = 400_000n;
    const leaf = [ethers.id("nul-1"), bob.address, amount, feeRcpt.address, 1_000n, 1n]; // deadline in the past
    const { encoded } = await buildBatch(vault, { leaves: [leaf], lockRefs: [[nonce, digest, leaf[2]]] });

    await expect(vault.fulfillBatch(encoded, "0x", [leaf], [[nonce, digest, leaf[2]]]))
      .to.emit(vault, "Released")
      .withArgs(ethers.id("nul-1"), bob.address, amount, feeRcpt.address, 0n, 1n);
    expect(await asset.balanceOf(bob.address)).to.equal(amount); // full principal
    expect(await asset.balanceOf(feeRcpt.address)).to.equal(0n);
  });

  it("replay guard: re-submitting the settled batch reverts on stale root", async () => {
    const { vault, asset, alice, bob } = await deployVault();
    const nonce = await lockDeposit(vault, asset, alice, 1_000_000n, ethers.id("dep-1"));
    const digest = await vault.lockDigest(nonce);
    const leaf = [ethers.id("nul-1"), bob.address, 400_000n, ethers.ZeroAddress, 0n, 0n];
    const { encoded } = await buildBatch(vault, { leaves: [leaf], lockRefs: [[nonce, digest, leaf[2]]] });

    await vault.fulfillBatch(encoded, "0x", [leaf], [[nonce, digest, leaf[2]]]);
    await expect(vault.fulfillBatch(encoded, "0x", [leaf], [[nonce, digest, leaf[2]]])).to.be.revertedWith(
      "vault: stale root"
    );
  });

  it("works with a no-return TRC20 (void transfer)", async () => {
    const { vault, asset, alice, bob } = await deployVault({ assetName: "MockNoReturnTRC20" });
    const nonce = await lockDeposit(vault, asset, alice, 1_000_000n, ethers.id("dep-1"));
    const digest = await vault.lockDigest(nonce);
    const leaf = [ethers.id("nul-1"), bob.address, 400_000n, ethers.ZeroAddress, 0n, 0n];
    const { encoded } = await buildBatch(vault, { leaves: [leaf], lockRefs: [[nonce, digest, leaf[2]]] });
    await vault.fulfillBatch(encoded, "0x", [leaf], [[nonce, digest, leaf[2]]]);
    expect(await asset.balanceOf(bob.address)).to.equal(400_000n);
  });

  it("works with a false-returning TRC20 (Tether USDT bug on Tron)", async () => {
    // Real Nile faucet USDT (TXYZopYRdj2D9XRtbG411XZZ3kM5VkAeBf) returns false
    // from transfer even on success. Vault must not revert on false return.
    const { vault, asset, alice, bob } = await deployVault({ assetName: "MockFalseReturnTRC20" });
    const nonce = await lockDeposit(vault, asset, alice, 1_000_000n, ethers.id("dep-1"));
    const digest = await vault.lockDigest(nonce);
    const leaf = [ethers.id("nul-1"), bob.address, 400_000n, ethers.ZeroAddress, 0n, 0n];
    const { encoded } = await buildBatch(vault, { leaves: [leaf], lockRefs: [[nonce, digest, leaf[2]]] });
    await vault.fulfillBatch(encoded, "0x", [leaf], [[nonce, digest, leaf[2]]]);
    expect(await asset.balanceOf(bob.address)).to.equal(400_000n);
  });

  it("reentrancy guard trips when the asset reenters a guarded function", async () => {
    const { vault, asset, alice, bob } = await deployVault({ assetName: "MockReentrantTRC20" });
    await asset.setVault(await vault.getAddress());
    const nonce = await lockDeposit(vault, asset, alice, 1_000_000n, ethers.id("dep-1"));
    const digest = await vault.lockDigest(nonce);
    const leaf = [ethers.id("nul-1"), bob.address, 400_000n, ethers.ZeroAddress, 0n, 0n];
    const { encoded } = await buildBatch(vault, { leaves: [leaf], lockRefs: [[nonce, digest, leaf[2]]] });

    await vault.fulfillBatch(encoded, "0x", [leaf], [[nonce, digest, leaf[2]]]);
    expect(await asset.reentryBlocked()).to.equal(true);
  });
});

describe("UnicityBridgeVault — per-lock gross settlement", () => {
  for (const pullPayments of [false, true]) {
    it(`debits one group for two payouts and their fees (pullPayments=${pullPayments})`, async () => {
      const { vault, asset, alice, bob, feeRcpt } = await deployVault({ pullPayments });
      const nonce = await lockDeposit(vault, asset, alice, 100n, ethers.id("shared"));
      const independent = await lockDeposit(vault, asset, alice, 20n, ethers.id("independent"));
      const leaves = [
        [ethers.id("left"), bob.address, 60n, feeRcpt.address, 5n, 2n ** 40n],
        [ethers.id("right"), bob.address, 40n, feeRcpt.address, 3n, 2n ** 40n],
      ];
      const refs = [[nonce, await vault.lockDigest(nonce), 100n]];
      const { encoded } = await buildBatch(vault, { leaves, lockRefs: refs });
      await expect(vault.fulfillBatch(encoded, "0x", leaves, refs))
        .to.emit(vault, "BatchFulfilled").withArgs(ethers.ZeroHash, NEW_ROOT, 2, 100n);
      expect(await vault.lockRemaining(nonce)).to.equal(0n);
      expect(await vault.lockRemaining(independent)).to.equal(20n);
      if (pullPayments) {
        expect(await vault.owed(bob.address)).to.equal(92n);
        expect(await vault.owed(feeRcpt.address)).to.equal(8n);
      } else {
        expect(await asset.balanceOf(bob.address)).to.equal(92n);
        expect(await asset.balanceOf(feeRcpt.address)).to.equal(8n);
      }
    });
  }

  it("allows partial batches up to the lock amount and protects independent deposits", async () => {
    const { vault, asset, alice, bob } = await deployVault();
    const nonce = await lockDeposit(vault, asset, alice, 100n, ethers.id("shared"));
    const independent = await lockDeposit(vault, asset, alice, 100n, ethers.id("other"));
    const digest = await vault.lockDigest(nonce);
    async function batch(label, amount, gross = amount) {
      const leaves = [[ethers.id(label), bob.address, amount, ethers.ZeroAddress, 0n, 0n]];
      const lockRefs = [[nonce, digest, gross]];
      const { encoded } = await buildBatch(vault, { leaves, lockRefs, spentRootNew: ethers.id(label + "-root") });
      return vault.fulfillBatch(encoded, "0x", leaves, lockRefs);
    }

    await batch("first", 60n);
    expect(await vault.lockRemaining(nonce)).to.equal(40n);
    const firstRoot = await vault.spentRoot();
    await expect(batch("wrong-gross", 40n, 39n)).to.be.revertedWith("vault: lock gross amount mismatch");
    expect(await vault.spentRoot()).to.equal(firstRoot);
    expect(await vault.lockRemaining(nonce)).to.equal(40n);

    await batch("second", 40n);
    const finalRoot = await vault.spentRoot();
    await expect(batch("excess", 1n)).to.be.revertedWith("vault: lock capacity exceeded");
    expect(await vault.spentRoot()).to.equal(finalRoot);
    expect(await vault.lockRemaining(nonce)).to.equal(0n);
    expect(await vault.lockRemaining(independent)).to.equal(100n);
    expect(await asset.balanceOf(bob.address)).to.equal(100n);
  });
});

describe("UnicityBridgeVault — fulfillBatch reverts", () => {
  let ctx;
  let nonce, digest, leaf, lockRefs;

  beforeEach(async () => {
    ctx = await deployVault();
    nonce = await lockDeposit(ctx.vault, ctx.asset, ctx.alice, 1_000_000n, ethers.id("dep-1"));
    digest = await ctx.vault.lockDigest(nonce);
    leaf = [ethers.id("nul-1"), ctx.bob.address, 400_000n, ctx.feeRcpt.address, 1_000n, 1_900_000_000n];
    lockRefs = [[nonce, digest, leaf[2]]];
  });

  async function fulfillWith(pvMutator, leavesArg = [leaf], refsArg = lockRefs) {
    const base = await buildBatch(ctx.vault, { leaves: [leaf], lockRefs });
    // start from a consistent PV, then optionally corrupt one field
    const pv = pvMutator ? pvMutator({ ...basePV(base) }) : basePV(base);
    return ctx.vault.fulfillBatch(encodePV(pv), "0x", leavesArg, refsArg);
  }
  function basePV(base) {
    return base.pv;
  }

  it("rejects an invalid proof (verifier reverts)", async () => {
    const bad = await deployVault({ verifierName: "RevertingProofVerifier" });
    const n = await lockDeposit(bad.vault, bad.asset, bad.alice, 1_000_000n, ethers.id("d"));
    const d = await bad.vault.lockDigest(n);
    const lf = [ethers.id("n"), bad.bob.address, 1n, ethers.ZeroAddress, 0n, 0n];
    const { encoded } = await buildBatch(bad.vault, { leaves: [lf], lockRefs: [[n, d, lf[2]]] });
    await expect(bad.vault.fulfillBatch(encoded, "0x", [lf], [[n, d, lf[2]]])).to.be.revertedWith(
      "mock: proof rejected"
    );
  });

  it("rejects a wrong domainTag", async () => {
    await expect(fulfillWith((pv) => ((pv.domainTag = ethers.id("x")), pv))).to.be.revertedWith(
      "vault: bad domain"
    );
  });

  it("rejects a wrong configHash", async () => {
    await expect(fulfillWith((pv) => ((pv.configHash = ethers.id("x")), pv))).to.be.revertedWith(
      "vault: bad config"
    );
  });

  it("rejects a non-allow-listed trust base", async () => {
    await expect(fulfillWith((pv) => ((pv.trustBaseHash = ethers.id("x")), pv))).to.be.revertedWith(
      "vault: trust base not allowed"
    );
  });

  it("rejects a stale spentRootOld", async () => {
    await expect(fulfillWith((pv) => ((pv.spentRootOld = ethers.id("x")), pv))).to.be.revertedWith(
      "vault: stale root"
    );
  });

  it("rejects a batchSize that disagrees with leaves.length", async () => {
    await expect(fulfillWith((pv) => ((pv.batchSize = 2), pv))).to.be.revertedWith(
      "vault: batch size mismatch"
    );
  });

  it("rejects a returnRoot that doesn't match the leaves", async () => {
    await expect(fulfillWith((pv) => ((pv.returnRoot = ethers.id("x")), pv))).to.be.revertedWith(
      "vault: return root mismatch"
    );
  });

  it("rejects a lockRefRoot that doesn't match the refs", async () => {
    await expect(fulfillWith((pv) => ((pv.lockRefRoot = ethers.id("x")), pv))).to.be.revertedWith(
      "vault: lock ref root mismatch"
    );
  });

  it("rejects a total that disagrees with the leaf sum", async () => {
    await expect(fulfillWith((pv) => ((pv.totalAmount = 1n), pv))).to.be.revertedWith(
      "vault: total amount mismatch"
    );
  });

  it("rejects a lock ref whose digest isn't the stored one", async () => {
    const refs = [[nonce, ethers.id("wrong-digest"), leaf[2]]];
    const { encoded } = await buildBatch(ctx.vault, { leaves: [leaf], lockRefs: refs });
    await expect(ctx.vault.fulfillBatch(encoded, "0x", [leaf], refs)).to.be.revertedWith(
      "vault: lock digest mismatch"
    );
  });

  it("rejects unsorted / duplicate lock refs", async () => {
    const n2 = await lockDeposit(ctx.vault, ctx.asset, ctx.alice, 1_000n, ethers.id("dep-2"));
    const d2 = await ctx.vault.lockDigest(n2);
    const unsorted = [
      [n2, d2, 1_000n],
      [nonce, digest, leaf[2]],
    ]; // n2 (1) before nonce (0) => not strictly increasing
    const { encoded } = await buildBatch(ctx.vault, { leaves: [leaf], lockRefs: unsorted });
    await expect(ctx.vault.fulfillBatch(encoded, "0x", [leaf], unsorted)).to.be.revertedWith(
      "vault: lock refs unsorted"
    );

    const dup = [
      [nonce, digest, leaf[2]],
      [nonce, digest, leaf[2]],
    ];
    const b2 = await buildBatch(ctx.vault, { leaves: [leaf], lockRefs: dup });
    await expect(ctx.vault.fulfillBatch(b2.encoded, "0x", [leaf], dup)).to.be.revertedWith(
      "vault: lock refs unsorted"
    );
  });

  it("rejects a leaf whose fee exceeds its amount", async () => {
    const badLeaf = [ethers.id("nul-1"), ctx.bob.address, 100n, ctx.feeRcpt.address, 101n, 1_900_000_000n];
    const { encoded } = await buildBatch(ctx.vault, { leaves: [badLeaf], lockRefs });
    await expect(ctx.vault.fulfillBatch(encoded, "0x", [badLeaf], lockRefs)).to.be.revertedWith(
      "vault: fee exceeds amount"
    );
  });

  it("rejects an empty batch", async () => {
    const pv = {
      domainTag: await ctx.vault.DOMAIN_TAG(),
      configHash: await ctx.vault.CONFIG_HASH(),
      trustBaseHash: TRUST_BASE,
      spentRootOld: await ctx.vault.spentRoot(),
      spentRootNew: NEW_ROOT,
      returnRoot: returnRoot([]),
      lockRefRoot: lockRefRoot(lockRefs),
      batchSize: 0,
      totalAmount: 0n,
    };
    await expect(ctx.vault.fulfillBatch(encodePV(pv), "0x", [], lockRefs)).to.be.revertedWith(
      "vault: empty batch"
    );
  });
});

describe("UnicityBridgeVault — admin", () => {
  it("only admin manages the trust-base allow-list", async () => {
    const { vault, admin, alice } = await deployVault();
    await expect(vault.connect(alice).setTrustBaseAllowed(ethers.id("x"), true)).to.be.revertedWith(
      "vault: not admin"
    );
    await expect(vault.connect(admin).setTrustBaseAllowed(ethers.id("x"), true))
      .to.emit(vault, "TrustBaseAllowedUpdated")
      .withArgs(ethers.id("x"), true);
    expect(await vault.trustBaseAllowed(ethers.id("x"))).to.equal(true);
  });

  it("transfers admin", async () => {
    const { vault, admin, alice } = await deployVault();
    await expect(vault.connect(admin).transferAdmin(alice.address))
      .to.emit(vault, "AdminTransferred")
      .withArgs(admin.address, alice.address);
    expect(await vault.admin()).to.equal(alice.address);
  });
});

describe("UnicityBridgeVault — pull-payment mode (§9 batch atomicity)", () => {
  it("credits owed instead of transferring; recipient claims via withdraw()", async () => {
    const { vault, asset, alice, bob, feeRcpt } = await deployVault({ pullPayments: true });
    expect(await vault.PULL_PAYMENTS()).to.equal(true);
    const nonce = await lockDeposit(vault, asset, alice, 1_000_000n, ethers.id("dep-1"));
    const digest = await vault.lockDigest(nonce);

    const amount = 400_000n;
    const fee = 1_000n;
    const future = 1_900_000_000n;
    const leaf = [ethers.id("nul-1"), bob.address, amount, feeRcpt.address, fee, future];
    const { encoded } = await buildBatch(vault, { leaves: [leaf], lockRefs: [[nonce, digest, leaf[2]]] });

    // Settlement records the release and advances the root, but pays nothing yet.
    await expect(vault.fulfillBatch(encoded, "0x", [leaf], [[nonce, digest, leaf[2]]]))
      .to.emit(vault, "Released")
      .withArgs(ethers.id("nul-1"), bob.address, amount, feeRcpt.address, fee, future);
    expect(await asset.balanceOf(bob.address)).to.equal(0n);
    expect(await vault.owed(bob.address)).to.equal(amount - fee);
    expect(await vault.owed(feeRcpt.address)).to.equal(fee);
    expect(await vault.spentRoot()).to.equal(NEW_ROOT);

    // Each party pulls independently.
    await expect(vault.connect(bob).withdraw())
      .to.emit(vault, "Withdrawn")
      .withArgs(bob.address, amount - fee);
    expect(await asset.balanceOf(bob.address)).to.equal(amount - fee);
    expect(await vault.owed(bob.address)).to.equal(0n);

    await vault.connect(feeRcpt).withdraw();
    expect(await asset.balanceOf(feeRcpt.address)).to.equal(fee);
  });

  it("withdraw() reverts when nothing is owed", async () => {
    const { vault, bob } = await deployVault({ pullPayments: true });
    await expect(vault.connect(bob).withdraw()).to.be.revertedWith("vault: nothing owed");
  });

  it("a blocklisted recipient does NOT brick the batch; only its own withdraw fails", async () => {
    const { vault, asset, alice, bob } = await deployVault({
      assetName: "MockBlocklistTRC20",
      pullPayments: true,
    });
    const carol = (await ethers.getSigners())[5];

    const n0 = await lockDeposit(vault, asset, alice, 1_000_000n, ethers.id("dep-1"));
    const d0 = await vault.lockDigest(n0);
    const n1 = await lockDeposit(vault, asset, alice, 1_000_000n, ethers.id("dep-2"));
    const d1 = await vault.lockDigest(n1);
    await asset.setBlocked(carol.address, true);

    const zero = ethers.ZeroAddress;
    const good = [ethers.id("nul-good"), bob.address, 400_000n, zero, 0n, 0n];
    const bad = [ethers.id("nul-bad"), carol.address, 300_000n, zero, 0n, 0n];
    const leaves = [good, bad];
    const lockRefs = [[n0, d0, good[2]], [n1, d1, bad[2]]];
    const { encoded } = await buildBatch(vault, { leaves, lockRefs });

    // The whole batch settles even though carol can't receive the asset.
    await vault.fulfillBatch(encoded, "0x", leaves, lockRefs);
    expect(await vault.spentRoot()).to.equal(NEW_ROOT);
    expect(await vault.owed(bob.address)).to.equal(400_000n);
    expect(await vault.owed(carol.address)).to.equal(300_000n);

    // The good recipient is paid; the blocklisted one only blocks itself
    // (the vault wraps the asset's revert as "vault: transfer failed").
    await vault.connect(bob).withdraw();
    expect(await asset.balanceOf(bob.address)).to.equal(400_000n);
    await expect(vault.connect(carol).withdraw()).to.be.revertedWith("vault: transfer failed");
    expect(await vault.owed(carol.address)).to.equal(300_000n); // preserved; claimable if unblocked
  });

  it("PUSH mode (the bug this fixes): one blocklisted recipient bricks the whole batch", async () => {
    const { vault, asset, alice, bob } = await deployVault({
      assetName: "MockBlocklistTRC20",
      pullPayments: false,
    });
    const carol = (await ethers.getSigners())[5];

    const n0 = await lockDeposit(vault, asset, alice, 1_000_000n, ethers.id("dep-1"));
    const d0 = await vault.lockDigest(n0);
    const n1 = await lockDeposit(vault, asset, alice, 1_000_000n, ethers.id("dep-2"));
    const d1 = await vault.lockDigest(n1);
    await asset.setBlocked(carol.address, true);

    const zero = ethers.ZeroAddress;
    const good = [ethers.id("nul-good"), bob.address, 400_000n, zero, 0n, 0n];
    const bad = [ethers.id("nul-bad"), carol.address, 300_000n, zero, 0n, 0n];
    const leaves = [good, bad];
    const lockRefs = [[n0, d0, good[2]], [n1, d1, bad[2]]];
    const { encoded } = await buildBatch(vault, { leaves, lockRefs });

    // carol's transfer reverts -> the entire batch reverts -> bob is NOT paid and
    // the root does NOT advance (the burns are stuck). This is the griefing vector
    // pull mode removes.
    await expect(vault.fulfillBatch(encoded, "0x", leaves, lockRefs)).to.be.revertedWith(
      "vault: transfer failed"
    );
    expect(await asset.balanceOf(bob.address)).to.equal(0n);
    expect(await vault.spentRoot()).to.equal(ethers.ZeroHash);
    expect(await vault.lockRemaining(n0)).to.equal(1_000_000n);
    expect(await vault.lockRemaining(n1)).to.equal(1_000_000n);
  });
});

describe("UnicityBridgeVault — lock amount width", () => {
  it("lock() caps the amount at uint64, the width the mint justification carries", async () => {
    const { vault, asset, alice } = await deployVault();
    const max = (1n << 64n) - 1n;
    await asset.mint(alice.address, max + 1n);
    await asset.connect(alice).approve(await vault.getAddress(), max + 1n);
    await expect(
      vault.connect(alice).lock(max + 1n, ethers.id("t"), ethers.id("c"))
    ).to.be.revertedWith("vault: amount exceeds uint64");
    await vault.connect(alice).lock(max, ethers.id("t"), ethers.id("c"));
    expect(await vault.nextNonce()).to.equal(1n);
  });
});    
    
describe("UnicityBridgeVault — custody moves exactly the recorded amount", () => {
  const FAR_DEADLINE = 2n ** 40n;

  async function settledLeaf(vault, asset, alice, bob) {
    const nonce = await lockDeposit(vault, asset, alice, 1_000_000n, ethers.id("dep-1"));
    const digest = await vault.lockDigest(nonce);
    const leaf = [ethers.id("nul-1"), bob.address, 400_000n, ethers.ZeroAddress, 0n, 0n];
    const lockRefs = [[nonce, digest, leaf[2]]];
    const { encoded } = await buildBatch(vault, { leaves: [leaf], lockRefs });
    return { encoded, leaf, lockRefs };
  }

  it("lock() records nothing when transferFrom returns false and moves nothing", async () => {
    const { vault, asset, alice } = await deployVault({ assetName: "MockFalseNoopTRC20" });
    await asset.mint(alice.address, 100n);
    await asset.connect(alice).approve(await vault.getAddress(), 100n);
    await asset.setBroken(true);
    await expect(vault.connect(alice).lock(100n, ethers.id("t"), ethers.id("c"))).to.be.revertedWith(
      "vault: amount not received"
    );
    expect(await vault.nextNonce()).to.equal(0n);
    expect(await vault.tokenIdUsed(ethers.id("t"))).to.equal(false);
    expect(await asset.balanceOf(alice.address)).to.equal(100n);
  });

  it("lock() records nothing when the vault receives less than the amount (fee-on-transfer)", async () => {
    const { vault, asset, alice } = await deployVault({ assetName: "MockFeeOnTransferTRC20" });
    await asset.mint(alice.address, 100n);
    await asset.connect(alice).approve(await vault.getAddress(), 100n);
    await expect(vault.connect(alice).lock(100n, ethers.id("t"), ethers.id("c"))).to.be.revertedWith(
      "vault: amount not received"
    );
    expect(await vault.nextNonce()).to.equal(0n);
  });

  it("push settlement keeps the root when transfer returns false and pays nothing", async () => {
    const { vault, asset, alice, bob } = await deployVault({ assetName: "MockFalseNoopTRC20" });
    const { encoded, leaf, lockRefs } = await settledLeaf(vault, asset, alice, bob);
    await asset.setBroken(true);
    await expect(vault.fulfillBatch(encoded, "0x", [leaf], lockRefs)).to.be.revertedWith(
      "vault: amount not sent"
    );
    expect(await vault.spentRoot()).to.equal(ethers.ZeroHash);
    expect(await asset.balanceOf(await vault.getAddress())).to.equal(1_000_000n);
  });

  it("push settlement keeps the root when the fee transfer returns false and pays nothing", async () => {
    const { vault, asset, alice, bob, feeRcpt } = await deployVault({ assetName: "MockFalseNoopTRC20" });
    const nonce = await lockDeposit(vault, asset, alice, 1_000_000n, ethers.id("dep-1"));
    const lockRefs = [[nonce, await vault.lockDigest(nonce), 400_000n]];
    const leaf = [ethers.id("nul-1"), bob.address, 400_000n, feeRcpt.address, 1_000n, FAR_DEADLINE];
    const { encoded } = await buildBatch(vault, { leaves: [leaf], lockRefs });
    await asset.setBrokenFor(feeRcpt.address);
    await expect(vault.fulfillBatch(encoded, "0x", [leaf], lockRefs)).to.be.revertedWith(
      "vault: amount not sent"
    );
    expect(await vault.spentRoot()).to.equal(ethers.ZeroHash);
    expect(await asset.balanceOf(bob.address)).to.equal(0n);
  });

  it("push settlement treats a payout to the vault itself as a no-op instead of reverting the batch", async () => {
    const { vault, asset, alice, bob } = await deployVault({ assetName: "MockFalseNoopTRC20" });
    const vaultAddr = await vault.getAddress();
    const nonce = await lockDeposit(vault, asset, alice, 1_000_000n, ethers.id("dep-1"));
    const lockRefs = [[nonce, await vault.lockDigest(nonce), 500_000n]];
    const toVault = [ethers.id("nul-1"), vaultAddr, 300_000n, bob.address, 1_000n, FAR_DEADLINE];
    const feeToVault = [ethers.id("nul-2"), bob.address, 200_000n, vaultAddr, 2_000n, FAR_DEADLINE];
    const leaves = [toVault, feeToVault];
    const { encoded } = await buildBatch(vault, { leaves, lockRefs });
    await vault.fulfillBatch(encoded, "0x", leaves, lockRefs);
    expect(await vault.spentRoot()).to.not.equal(ethers.ZeroHash);
    expect(await asset.balanceOf(bob.address)).to.equal(1_000n + 198_000n);
    expect(await asset.balanceOf(vaultAddr)).to.equal(1_000_000n - 1_000n - 198_000n);
  });

  it("withdraw() keeps the credit when transfer returns false and pays nothing", async () => {
    const { vault, asset, alice, bob } = await deployVault({
      assetName: "MockFalseNoopTRC20",
      pullPayments: true,
    });
    const { encoded, leaf, lockRefs } = await settledLeaf(vault, asset, alice, bob);
    await vault.fulfillBatch(encoded, "0x", [leaf], lockRefs);
    await asset.setBroken(true);
    await expect(vault.connect(bob).withdraw()).to.be.revertedWith("vault: amount not sent");
    expect(await vault.owed(bob.address)).to.equal(400_000n);
    expect(await asset.balanceOf(bob.address)).to.equal(0n);
  });
});
