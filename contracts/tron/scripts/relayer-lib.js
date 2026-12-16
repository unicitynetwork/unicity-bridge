// S4 relayer — pure helpers (no network), unit-tested in test/relayer.test.js.
//
// The relayer reconstructs the vault's settlement history from its events so it
// can (a) confirm it is in sync with the chain and (b) build the next batch. The
// accumulator math itself is delegated to the Rust host (`s2-rebuild`), so these
// helpers only turn the event log into the `events.json` that S2 consumes.
//
// fulfillBatch emits, in one tx and in this order: BatchFulfilled{spentRootOld,
// spentRootNew, batchSize, totalAmount} then `batchSize` × Released{nullifier,…}.
// Grouping therefore walks events in (blockNumber, eventIndex) order and, for
// each BatchFulfilled, claims the next `batchSize` Released as its leaves.

"use strict";

/// The status `settle --stdin` exits with when it broadcast the settlement but did not see
/// it settle (EX_TEMPFAIL): stdout still carries the txid, and the service waits on that
/// transaction instead of failing the batch.
const UNCONFIRMED_EXIT = 75;
/// The service kills a command BRIDGE_RETURN_COMMAND_TIMEOUT_SECS (600 unless set) after
/// starting it, a value the relayer inherits from the service's environment. A relayer's
/// reads end this long before that, so what it has to report still reaches the service.
const TIMEOUT_MARGIN_MS = 30_000;
const STARTED_MS = Date.now();

/// When a relayer started at `startedMs` must have reported, in ms since the epoch.
function commandDeadline(env = process.env, startedMs = STARTED_MS) {
  return startedMs + Number(env.BRIDGE_RETURN_COMMAND_TIMEOUT_SECS || 600) * 1000 - TIMEOUT_MARGIN_MS;
}

/// Normalize anything (hex with/without 0x, decimal string, number, bigint) to a
/// 0x-prefixed 32-byte hex string.
function hex32(x) {
  if (typeof x === "bigint" || typeof x === "number") {
    return "0x" + BigInt(x).toString(16).padStart(64, "0");
  }
  let s = String(x).trim();
  if (s.startsWith("0x") || s.startsWith("0X")) s = s.slice(2);
  if (/^[0-9]+$/.test(s) && s.length < 64) s = BigInt(s).toString(16);
  if (s.length > 64 && s.length % 2 === 0) s = s.slice(-64); // tolerate 41-prefixed etc.
  return "0x" + s.toLowerCase().padStart(64, "0");
}

/// Map a TronGrid decoded event (`{ event_name, result, block_number,
/// event_index }`) to the relayer's clean shape. Field access is tolerant of
/// TronGrid returning either named keys or positional ("0","1",…) results.
function normalizeEvent(raw) {
  const r = raw.result || {};
  const pick = (name, idx) => (r[name] !== undefined ? r[name] : r[String(idx)]);
  const base = {
    blockNumber: Number(raw.block_number ?? raw.blockNumber ?? 0),
    eventIndex: Number(raw.event_index ?? raw.eventIndex ?? 0),
    txId: raw.transaction_id || raw.txId,
  };
  if (raw.event_name === "BatchFulfilled") {
    return {
      ...base,
      kind: "BatchFulfilled",
      spentRootOld: hex32(pick("spentRootOld", 0)),
      spentRootNew: hex32(pick("spentRootNew", 1)),
      batchSize: Number(pick("batchSize", 2)),
    };
  }
  if (raw.event_name === "Released") {
    return { ...base, kind: "Released", nullifier: hex32(pick("nullifier", 0)) };
  }
  return { ...base, kind: raw.event_name };
}

/// Group ordered events into the S2 `events.json` shape:
/// `{ batches: [{ nullifiers, spent_root_old, spent_root_new, txid? }] }`. `txid` is the
/// transaction that emitted the batch, when the events name it; a Released claimed from
/// another transaction means the log is out of order or incomplete.
function groupBatches(events, { strict = false } = {}) {
  const sorted = [...events].sort(
    (a, b) => a.blockNumber - b.blockNumber || a.eventIndex - b.eventIndex
  );
  const batches = [];
  let header;
  let nullifiers = [];
  const finish = () => {
    if (!header) return;
    if (nullifiers.length !== header.batchSize) {
      throw new Error(
        `batch at block ${header.blockNumber}: expected ${header.batchSize} Released, found ${nullifiers.length}`
      );
    }
    batches.push({
      nullifiers,
      spent_root_old: header.spentRootOld,
      spent_root_new: header.spentRootNew,
      ...(header.txId ? { txid: header.txId } : {}),
    });
  };
  for (const event of sorted) {
    if (event.kind === "BatchFulfilled") {
      finish();
      if (strict && (!event.txId || !Number.isSafeInteger(event.batchSize) || event.batchSize <= 0)) {
        throw new Error(`invalid BatchFulfilled header at block ${event.blockNumber}`);
      }
      header = event;
      nullifiers = [];
      continue;
    }
    if (event.kind !== "Released") continue;
    if (!header) {
      if (strict) throw new Error(`orphan Released at block ${event.blockNumber}`);
      continue;
    }
    if (!strict && nullifiers.length === header.batchSize) continue;
    if ((strict && (!event.txId || event.blockNumber !== header.blockNumber)) ||
        (header.txId && event.txId && event.txId !== header.txId)) {
      throw new Error(
        `batch at block ${header.blockNumber}: Released ${event.nullifier} is from transaction ${event.txId}, not the batch's ${header.txId}`
      );
    }
    nullifiers.push(event.nullifier);
    if (strict && nullifiers.length > header.batchSize) {
      throw new Error(
        `batch at block ${header.blockNumber}: expected ${header.batchSize} Released, found ${nullifiers.length}`
      );
    }
  }
  finish();
  return { batches };
}

/// Whether `logs` — an EVM receipt's, or the `log` of a Tron transaction info — hold the
/// vault's event `topic` with `nullifier` as its first indexed argument. Addresses compare
/// on their last 20 bytes, so a Tron `41`-prefixed or bare hex address matches too.
function releaseLogged(logs, { vault, topic, nullifier }) {
  const address = (a) => String(a).toLowerCase().replace(/^0x/, "").slice(-40);
  return (logs || []).some((log) => {
    const topics = log.topics || [];
    return (
      address(log.address) === address(vault) &&
      topics.length > 1 &&
      hex32(topics[0]) === hex32(topic) &&
      hex32(topics[1]) === hex32(nullifier)
    );
  });
}

/// `request`'s outcome, or a TIMEOUT rejection once `until` (ms since the epoch) passes, so
/// a stalled request cannot hold a relayer past its deadline. The abandoned request's
/// eventual outcome is ignored.
function beforeDeadline(request, until) {
  if (!Number.isFinite(until)) return request;
  request.catch(() => {});
  let timer;
  const deadline = new Promise((_, reject) => {
    timer = setTimeout(
      () => reject(Object.assign(new Error("request outlasted the deadline"), { code: "TIMEOUT" })),
      Math.max(until - Date.now(), 0)
    );
  });
  return Promise.race([request, deadline]).finally(() => clearTimeout(timer));
}

/// Write `text` to stdout and exit with `status` once it is flushed: a request abandoned at
/// its deadline would otherwise keep the process alive past the caller's timeout.
function exitWith(text, status) {
  process.stdout.write(text, () => process.exit(status));
}

module.exports = {
  hex32,
  normalizeEvent,
  groupBatches,
  releaseLogged,
  beforeDeadline,
  exitWith,
  commandDeadline,
  UNCONFIRMED_EXIT,
  TIMEOUT_MARGIN_MS,
};
