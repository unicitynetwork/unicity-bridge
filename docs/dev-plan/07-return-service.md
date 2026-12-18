# 07 — Return sequencing & proving service development plan

Tron support was removed; the last state is tag `pre-tron-removal`.

**Owns:** the off-chain S1–S4 pipeline as one **self-hosted, trustless, disposable**
process for a **high-RAM server (no Docker, no GPU, no proving network)**, with
**strictly sequential proving** (decision #5) and **all-Rust** submission
(decision #3).

**Reuses (already built):** `s1::{precheck,precheck_wire,WitnessPackage,build_certified_guest_input,verify_certified_burn,aggregator}`,
`s2::{rebuild,next_batch,SettledBatch}`, `sp1::{real_groth16,export_onchain,program_vkey}`,
the depth-256 SMT accumulator, the certified-mode guest relation, `relayer-lib.js`
(reference oracle for the Rust event-scan tests).

---

## New crate layout (`prover/crates/`)

---

## Phases

### R0 — Service skeleton

- `GET /health`, `GET /accumulator` (calls the scan+rebuild path), `POST /returns`
  (precheck-stub → enqueue), `GET /returns/:id`.
- Wallet progress contract: `POST /returns` returns the polling identity and first
  progress fields; `GET /returns/:id` returns `status`, `terminal`, `success`,
  `progress`, `message`, `next_poll_ms`, `failure`, and an ordered `events[]` log.
  Synchronous intake failures return machine-readable `error.code` values, so the
  wallet can surface malformed/unbacked/stale burns immediately instead of waiting
  for the queue.

**Exit:** the binary boots, serves `/health`, accepts a `/returns` POST whose burned
blob passes `s1::precheck`, and reports `queued`.

### R1 — Intake + S1 precheck + multi-burn certified assembly

- `POST /returns`: decode the burned blob, run `s1::WitnessPackage::precheck` /
  `precheck_wire`, **reject** malformed/unbacked/stale-predicate burns
  synchronously; idempotent on `nullifier`; persist status.
- Progress semantics are stable for wallet integration:
  `queued(20) → proving(45) → proven(70) → submitted(85) → settled(100)`, or
  `failed(100)` with `{kind,message,recoverable}`. Rebase/retry appends an event
  and moves the record back to the earliest still-valid stage; the wallet should
  follow `nextPollMs` and independently watch `Released{nullifier}`.
- **S1 extension:** several burns in one `GuestInput`. Built as
  `service/src/domain/assembler.rs`, which merges the stored single-burn inputs
  (verification kept, roots recomputed, one accumulator transition) and refuses
  two burns that trace to the same deposit, because the guest requires the
  concatenated lock obligations to equal the batch's sorted refs. The host's
  `build_certified_guest_input_batch` stays for token-level assembly.
- Fetch inclusion proofs via `s1::aggregator` (`http` feature, already verified live).

**Tests:** accept B=1/split/B=2 certified inputs; reject tampered public-values /
truncated wire / unknown config / replayed nullifier.
**Exit:** a real `e2e:back`-style burned blob is accepted, prechecked, and a
multi-burn certified `GuestInput` assembles + prechecks.

### R2 — Sequencer (S2) + the sequential queue (decision #5)

- `s2::rebuild` → **verify rebuilt root == on-chain `spentRoot`** (SYNCED gate;
  refuse to build on divergence). `s2::next_batch` → order-coupled witnesses +
  `spent_root_old/new`.
- **Orchestrator (`orchestrator.rs`):** one task over a journal-backed ledger
  (`domain/ledger.rs`). **Single-flight**: when the prover is free the policy
  (`domain/policy.rs`) forms the next batch from everything pending, oldest
  first, one trust base, disjoint lock nonces, up to `max_batch_size`; an
  optional idle window replaces the count-or-timeout close. `"stale root"`
  re-proves the same batch, bounded by `max_rebases`; batch-wide failures retry
  with backoff and park after `max_attempts`; a restart replays the journal.

**Tests:** multi-batch rebuild matches chain (≥2-element trees); next-batch
witnesses fold to `spent_root_new`; tampered/out-of-order/double-spend logs
rejected (mirror `s2_rebuild.rs`); policy, ledger and orchestrator under paused
time with a scripted prover, settler and chain log, including the restart rows;
rebase after an external `spentRoot` advance.
**Exit:** from queued burns, the service forms a batch on the live vault's current
root and produces a prove-ready `GuestInput`; `/accumulator` reports SYNCED.

### R3 — Prover (S3), sequential, CPU/native-gnark

- `prover.rs` wraps `sp1::real_groth16` then `sp1::export_onchain` to the on-chain
  bundle (`vkey`, `publicValues`, `proofBytes`); status `proving → proven`.
- The proven no-Docker/no-GPU/no-network env (high-RAM tuning lifts the 16 GB
  single-worker floor *within* one proof; never concurrent proofs):

  ```bash
  cargo build --release -p bridge-return-host --features sp1  # proves in a child process
  SP1_PROVER=cpu SP1_CIRCUIT_MODE=release \
  SP1_WORKER_NUM_CORE_WORKERS=<cores> ... \
  cargo run --release -p bridge-return-service
  ```

- Cache the v6.1.0 circuit + 5.86 GB `groth16_pk.bin` on disk (verify the SHA-256
  from `03-status.md`).

**Exit:** a queued B=1 batch produces a real Groth16 bundle end-to-end inside the
service (matches a hand-run `sp1-groth16` for the same wire).

### R4 — All-Rust submitter (S4) + retire relayer-eth.js

- Rebase on `"stale root"` (re-scan → rebuild → re-prove).
- Remove the Node `relayer-eth.js` from the live path (keep `relayer-lib.js` only as a
  grouping oracle in tests).

### R5 — Verification-result caching + best-effort inclusion replacement

(The one new protocol feature — `integration.md` §B6.)

- **`sdk-ext`:** a content-addressed verification cache consulted by the quorum +
  inclusion verifiers (host **and** guest):
  - **seal-keyed quorum cache** — verify each distinct **unicity seal** (signature
    set) once, even across distinct UC objects / **aggregator shards** ("same seal,
    different UC");
  - **inclusion-path cache** — `(root, leaf-key, path)` verified once.
- **S1 best-effort anchor replacement:** where the aggregator can serve a shared
  later root, replace per-transition certs with anchored inclusion against it
  (fewer distinct seals); else keep certified. Degrades cleanly.
- Generalizes the §11 byte-identical-`UC*` dedup to **one quorum per distinct seal**.

**Tests:** adversarial like `b2_guest.rs` — sharded/duplicate seals verify once;
distinct seals each verify; a tampered seal still rejects. **Measure** cycle /
quorum-count saving in `sp1-execute` (as the §11 dedup was measured).
**Exit:** a multi-transition certified batch (and a simulated 2-shard set) pays one
quorum per distinct seal; in-circuit public values unchanged; saving reported.

### R6 — Ops, asset, fees

- **Disposable recovery:** restart → scan → rebuild → verify-vs-chain → resume; no
  backup needed. Document the runbook.
- **Monitoring:** SYNCED flag, queue depth, last-proof duration, last `fulfillBatch`
  txid + gas used, gas balance (`/health`).
- **Fees:** a flat fee in the bridged asset, off by default (`BRIDGE_RETURN_FEE_*`,
  quoted at `GET /fees`, enforced at intake); a gas-derived schedule later (§B8).

---

## Testing & CI

- **Differential:** SP1 `execute` public values == S1 host precheck before any
  proof (existing invariant), now also through the service path.

## Risks

| Risk | Mitigation |
|---|---|
| Parallel proving OOM/thrash | strictly single-flight queue (decision #5); RAM spent vertically within one proof |
| Local Groth16 OOM (16 GB baseline) | high-RAM box lifts worker caps; retry on rare OOM |
| Aggregator can't serve anchored inclusion | certified mode + **seal-keyed cache** (§R5) recovers the quorum saving without the missing endpoint |
| Multi-burn certified assembly is B=1 today | explicit R1 deliverable |
| Accumulator divergence / out-of-order events | SYNCED gate refuses to build (proven live) |
| Stale root mid-flight | rebase (re-scan/rebuild/re-prove) |
| Disposable box loses pending burns | the burned blob is the wallet's recovery material and resubmittable by anyone (ZK_BACK3 §13) |
