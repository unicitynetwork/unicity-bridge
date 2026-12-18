# Integration design — wallet + return-path service

Tron support was removed; the last state is tag `pre-tron-removal`.

Two designs, with their detailed development plans in sibling docs:

2. **Return sequencing + proving service** — the off-chain S1–S4 pipeline as one
   self-hosted, trustless, disposable **Rust** server (no Docker, no GPU, no
   proving network). Dev plan: [`07-return-service.md`](./07-return-service.md).

This is the *design* layer over the frozen interop contract
([`00-interop-contract.md`](./00-interop-contract.md)) and the two component
plans it integrates — wallet/TS ([`02-ts-sdk-and-wallet.md`](./02-ts-sdk-and-wallet.md))
and prover ([`03-prover-service.md`](./03-prover-service.md)).

**Status of the open questions:** all resolved at review — see
[§Decisions](#decisions-resolved-at-review). This revision folds them in.

---

## 0. What already exists (the ground we build on)

| Layer | Built artifact | State |
|---|---|---|
| Bridge-back construction | `bridge-plugin/src/bridge-back/` — `createBridgeBackBurnTransfer`, `previewReturn`, `buildWitnessRequest`, all keccak/SHA-256 derivations | Built; live burn e2e (`demo/bridge-back-e2e.ts`) |
| Host services (lib) | `prover/crates/host` — `s1` (witness/precheck + live aggregator fetch + certified verify), `s2` (accumulator rebuild/next-batch), `sp1` (execute/groth16/export) | Built; multi-batch continuity settled live |
| Relayer (S4) | `contracts/evm/scripts/relayer.{js,-lib.js}` — `scan`, `settle` | Built (Node); **superseded by an all-Rust submitter**, §B7 |

**The honest gaps** (both designs respect these):

- **Anchored-mode batching of *live* tokens is limited by the aggregator API**
  (`get_inclusion_proof.v2` serves only the current root, no target-root snapshot).
  Addressed by **best-effort inclusion replacement + verification-result caching**
  (§B6): live tokens prove in certified mode, but the dominant per-transition BFT
  quorum verifications are *deduplicated by seal*, recovering most of the
  anchored-mode saving without the missing endpoint.
- **Multi-burn *certified* witness assembly is B=1 today**
  (`s1::build_certified_guest_input`). Live batching needs a multi-burn certified
  `GuestInput` builder (S1 extension, §B6/§B-plan).

---

# Part B — Return sequencing + proving service (all Rust)

## B1. Service shape (S1–S4 in one Rust process)

Each stage is an existing host function, not a reimplementation:

- **Intake (S1 precheck).** `s1::WitnessPackage::precheck` / `precheck_wire` — decode
  the burned blob, run the exact guest entry points off-chain, confirm committed ==
  computed public values, round-trip the wire encoding. Build a **certified**
  `GuestInput` (`s1::build_certified_guest_input`; the **multi-burn certified
  assembly is the S1 extension** to write). Inclusion proofs via `s1::aggregator`
  (`http` feature, verified live).
- **Prover (S3).** `sp1::real_groth16` then `sp1::export`. The proven no-Docker /
  no-GPU / no-network `native-gnark` path (§B3).
- **Submitter (S4).** Pre-simulate `fulfillBatch` (`triggerconstantcontract` dry-run),
  drop reverting recipients (push) so one bad transfer can't fail a batch; submit;
  rebase on `"stale root"`. **All Rust** (§B7).

## B2. Trust model & disposability

- **Can't forge** — only a valid Groth16 proof advances `spentRoot`; nullifier
  non-membership + `spentRootOld == spentRoot` block replay on-chain.
- **Local state is a cache over public data**, rebuilt + verified vs chain on every
  start (`s2::rebuild`, the SYNCED gate — proven live). The only must-not-lose
  artifact is the **burned blob**, which the wallet owns (§A2.5) and anyone can
  resubmit. ⇒ **disposable box: no backup, no migration, no snapshot.**

## B3. CPU-only proving + the sequential queue (decision #5)

Reuse the exact proven path (`03-status.md`): `SP1_PROVER=cpu`,
`SP1_CIRCUIT_MODE=release`, `sp1-sdk` `native-gnark` (gnark via local Go — no
Docker), cached v6.1.0 circuit + 5.86 GB `groth16_pk.bin` on disk. No GPU, no
network key.

- **Strictly sequential proving — one batch at a time.** A single proof saturates
  the machine and parallel proving would thrash/OOM, so the queue is **single-flight
  by design** (decision #5: "avoid parallel proving; have a queue to make it
  sequential"). High RAM is spent *vertically* (lift `SP1_WORKER_NUM_*` above the
  16 GB single-worker floor to parallelize STARK shards *within* one proof and cut
  the ~50–60 min wall-clock), never on concurrent proofs.
- **Configurable max-wait batch window** (decision #5): close a batch when **B
  reaches a target** *or* **`max_wait` elapses**, whichever first. **Demo default
  `max_wait = 60 s`**; production larger (more amortization of the fixed wrap +
  ~218k on-chain verify, `1/N` — §05). A lone burn still settles after `max_wait`.
- **Cost shape `1/N`:** one proof per batch (B=1 ≈ 2.40M cycles, B=2 ≈ 4.76M,
  linear). Horizontal scale later = more boxes pulling the same queue (still one
  proof per box) or §11.4 recursion — no protocol change.

## B4. API surface

| Method | Path | Purpose |
|---|---|---|
| `POST` | `/returns` | submit `{tokenCbor, configHash, reasonBytes}`; returns `{return_id, nullifier, status, progress, message, next_poll_ms}`; idempotent on `nullifier`; S1 precheck synchronously rejects bad burns |
| `GET` | `/returns/:id` | wallet polling contract: current status/progress/message, terminal success/failure, ordered stage events, batch id, public values, and eventually `fulfillBatch` txid + `Released` |
| `GET` | `/returns?nullifier=` | lookup by nullifier (wallet idempotency) |
| `GET` | `/batches/:id` | the published on-chain bundle (`vkey`, `publicValues`, `proofBytes`) — anyone can submit it |
| `GET` | `/accumulator` | rebuilt `spentRoot` + on-chain `spentRoot` + SYNCED flag |
| `GET` | `/health` | prover busy/idle, queue depth, last batch, gas balance |

```json
{
  "return_id": "0x...",
  "nullifier": "0x...",
  "status": "queued",
  "terminal": false,
  "success": null,
  "progress": 20,
  "message": "Return is waiting for batch formation",
  "next_poll_ms": 5000,
  "batch_id": null,
  "failure": null,
  "events": [
    {"at_ms": 1760000000000, "status": "queued", "code": "prechecked", "message": "Burn passed S1 precheck"},
    {"at_ms": 1760000000000, "status": "queued", "code": "queued", "message": "Return is waiting for batch formation"}
  ],
  "public_values_digest": "0x...",
  "public_values": {"config_hash": "0x...", "spent_root_old": "0x...", "spent_root_new": "0x...", "...": "..."}
}
```

Status progression is monotonic except for rebase/retry events, which append a new
event and move the record back to the earliest still-valid stage:

| Status | Progress | Meaning | Wallet action |
|---|---:|---|---|
| `queued` | 20 | S1 precheck passed; waiting for `batch_target` or `max_wait` | show pending, poll `next_poll_ms` |
| `proving` | 45 | single-flight batch is in SP1/native proving | show long-running proof; poll slowly |
| `proven` | 70 | proof bundle exists; waiting for submitter/dry-run | show "proof ready" |
| `settled` | 100 | terminal success; vault emitted `Released{nullifier}` | mark bridge-out complete |
| `failed` | 100 | terminal failure for this service attempt | show `failure.message`; let user resubmit burned blob if `recoverable` |

Synchronous `POST /returns` errors are returned as soon as possible with
`{"error": {"code", "message", "recoverable"}}`. Important codes:
`invalid_hex`, `invalid_wire_input`, `precheck_rejected`,
`config_hash_mismatch`, `raw_witness_refused`, `unsupported_batch_shape`, and `queue_full`
(HTTP 503, recoverable: the service holds `BRIDGE_RETURN_MAX_PENDING` unfinished returns). Async failures are stored in
`GET /returns/:id.failure` with a `kind` such as `proving_failed`,
`submission_failed`, `chain_rejected`, or `service_unavailable`. A failed service
attempt does **not** imply funds are lost; the burned blob remains the recovery
material unless the burn itself was malformed and rejected by S1.

Unauthenticated is fine (nothing can move funds): enqueue only after a passing S1
precheck, dedupe by nullifier, rate-limit.

## B5. Sequencing policy

Batch on the current verified `spentRoot`; return-leaf order; witnesses against the
running intermediate root (E2 order-coupling, `s2::next_batch`); duplicate/spent
nullifiers rejected pre-prove; reverting recipients dropped in pre-simulation (or
pull mode); `"stale root"` ⇒ rebase; deadline gates only the fee. Batch window per
§B3 (configurable `max_wait`, default 60 s demo).

## B6. Verification-result caching + best-effort inclusion replacement (new)

The expensive in-circuit work is **BFT-quorum (secp256k1) verification** of each
`UnicityCertificate`'s **unicity seal** (the validator-signature set over a root).
Today the guest dedups only **byte-identical anchor `UC*`** (§11). Generalize:

- **Seal-keyed quorum cache.** Key the quorum-verification result by the **seal**
  (the signature set / its content hash), not the whole UC. Two certificates that
  carry the **same seal verify the signatures exactly once**. This catches
  certified-mode duplicates *and* **aggregator sharding**, where distinct UC objects
  can wrap the **same seal** (the user's case: "same unicity seal, different UC").
- **Inclusion-path cache.** Cache inclusion verification by `(root, leaf-key,
  path)` — "same UCs on top of inclusion proofs → verified once."
- **Best-effort inclusion replacement (S1).** When the aggregator *can* serve a
  transition's proof against a shared later root, the witness builder **replaces**
  the per-transition certificate with an anchored inclusion proof against that
  shared root (fewer distinct seals); where it can't, it keeps the certified cert.
  Best-effort = anchor as much as the aggregator allows, then the seal cache dedups
  whatever remains. This recovers most of the anchored-mode quorum saving **without**
  the missing target-root endpoint, and degrades cleanly.

Net effect: a batch (or a single multi-transition lineage, or a sharded set) pays
**one quorum check per distinct seal** instead of one per transition — the §11
saving, generalized, and the path that makes live certified-mode batching cheap.

Implementation surface: a content-addressed cache in `sdk-ext` consulted by the
quorum + inclusion verifiers (host **and** guest); S1 grows the best-effort
replacement + the multi-burn certified `GuestInput` builder; measure the
cycle/quorum-count saving like the existing §11 dedup.

## B8. Fees & incentives (flat fee in place; schedule deferred)

The mechanism is in-protocol: `BridgeBackReason.{feeRecipient, feeAmount}`, the
vault enforces `feeAmount ≤ amount` and pays the fee only if the deadline holds.
The service charges a flat fee in the bridged asset, off by default:
`BRIDGE_RETURN_FEE_AMOUNT` and `BRIDGE_RETURN_FEE_RECIPIENT` set it, `GET /fees`
quotes it with a deadline, and intake refuses a burn that pays less than
`BRIDGE_RETURN_FEE_FLOOR` (`docs/OPERATIONS.md` §5 and §11). Unset, the service
is subsidized: `feeAmount = 0` and the operator funds the gas. Later, fees can cover the per-return share of settlement gas and proving cost.

---

## Decisions (resolved at review)

| # | Question | Decision |
|---|---|---|
| Bridge-in finality | wait K before mint? | **No.** Minter trusts its own lock; mints on lock-tx acceptance (`confirmations: 0`). K is enforced by the first independent receiver at transfer-out (§A1.1). |
| 5 | Batch window / proving | **Configurable `max_wait`, demo 60 s, larger in prod; strictly sequential single-flight proving queue (no parallel proving)** (§B3, §B5). |
| — | bridge-back proving efficiency | Add **best-effort inclusion replacement + verification-result caching** (seal-keyed quorum dedup, inclusion-path cache; also handles aggregator sharding) (§B6). |

Development plans: [`06-wallet-bridge-integration.md`](./06-wallet-bridge-integration.md)
· [`07-return-service.md`](./07-return-service.md).
