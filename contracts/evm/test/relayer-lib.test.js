const { expect } = require("chai");
const { hex32, groupBatches, releaseLogged, commandDeadline, TIMEOUT_MARGIN_MS } = require("../scripts/relayer-lib.js");

const R = (n) => "0x" + n.toString(16).padStart(64, "0");

describe("S4 relayer — event grouping (relayer-lib)", () => {
  it("hex32 normalizes hex/decimal/number/bigint and strips prefixes", () => {
    expect(hex32("0x" + "ab".repeat(32))).to.equal("0x" + "ab".repeat(32));
    expect(hex32("ab".repeat(32))).to.equal("0x" + "ab".repeat(32));
    expect(hex32(255n)).to.equal(R(255));
    expect(hex32("255")).to.equal(R(255));
    expect(hex32("0x1")).to.equal(R(1));
  });

  it("groups BatchFulfilled + following Released into the S2 events shape", () => {
    // Contract emits BatchFulfilled then `batchSize` Released, per tx.
    const events = [
      { kind: "BatchFulfilled", blockNumber: 100, eventIndex: 0, spentRootOld: R(0), spentRootNew: R(11), batchSize: 2 },
      { kind: "Released", blockNumber: 100, eventIndex: 1, nullifier: R(0xa1) },
      { kind: "Released", blockNumber: 100, eventIndex: 2, nullifier: R(0xa2) },
      { kind: "BatchFulfilled", blockNumber: 200, eventIndex: 0, spentRootOld: R(11), spentRootNew: R(22), batchSize: 1 },
      { kind: "Released", blockNumber: 200, eventIndex: 1, nullifier: R(0xb1) },
    ];
    const { batches } = groupBatches(events);
    expect(batches).to.deep.equal([
      { nullifiers: [R(0xa1), R(0xa2)], spent_root_old: R(0), spent_root_new: R(11) },
      { nullifiers: [R(0xb1)], spent_root_old: R(11), spent_root_new: R(22) },
    ]);
  });

  it("sorts out-of-order events before grouping", () => {
    const events = [
      { kind: "Released", blockNumber: 100, eventIndex: 2, nullifier: R(0xa2) },
      { kind: "BatchFulfilled", blockNumber: 100, eventIndex: 0, spentRootOld: R(0), spentRootNew: R(11), batchSize: 2 },
      { kind: "Released", blockNumber: 100, eventIndex: 1, nullifier: R(0xa1) },
    ];
    const { batches } = groupBatches(events);
    expect(batches[0].nullifiers).to.deep.equal([R(0xa1), R(0xa2)]);
  });

  it("names the transaction each batch was settled in, and refuses a Released from another", () => {
    const events = [
      { kind: "BatchFulfilled", blockNumber: 100, eventIndex: 0, txId: "aa", spentRootOld: R(0), spentRootNew: R(11), batchSize: 1 },
      { kind: "Released", blockNumber: 100, eventIndex: 1, txId: "aa", nullifier: R(0xa1) },
    ];
    expect(groupBatches(events).batches).to.deep.equal([
      { nullifiers: [R(0xa1)], spent_root_old: R(0), spent_root_new: R(11), txid: "aa" },
    ]);
    const crossed = [events[0], { ...events[1], txId: "bb" }];
    expect(() => groupBatches(crossed)).to.throw(/from transaction bb, not the batch's aa/);
  });

  it("throws when a batch's Released events are missing (truncated log)", () => {
    const events = [
      { kind: "BatchFulfilled", blockNumber: 100, eventIndex: 0, spentRootOld: R(0), spentRootNew: R(11), batchSize: 3 },
      { kind: "Released", blockNumber: 100, eventIndex: 1, nullifier: R(0xa1) },
    ];
    expect(() => groupBatches(events)).to.throw(/expected 3 Released, found 1/);
  });
});

describe("S4 relayer — release log matching", () => {
  it("matches the vault address and both topics in the receipt", () => {
    const vault = "0x" + "a6".repeat(20);
    const topic = R(1);
    const nullifier = R(2);
    const logs = [{ address: "0x" + "A6".repeat(20), topics: [topic, nullifier] }];
    const release = { vault, topic, nullifier };
    expect(releaseLogged(logs, release)).to.equal(true);
    expect(releaseLogged(logs, { ...release, nullifier: R(3) })).to.equal(false);
    expect(releaseLogged(logs, { ...release, vault: "0x" + "b7".repeat(20) })).to.equal(false);
    expect(releaseLogged(undefined, release)).to.equal(false);
  });
});

describe("S4 relayer — the deadline the EVM relayer reports by", () => {
  it("ends the margin before the service's command timeout, from the service's environment", () => {
    expect(commandDeadline({}, 1_000)).to.equal(1_000 + 600_000 - TIMEOUT_MARGIN_MS);
    expect(commandDeadline({ BRIDGE_RETURN_COMMAND_TIMEOUT_SECS: "120" }, 1_000)).to.equal(1_000 + 120_000 - TIMEOUT_MARGIN_MS);
  });
});
