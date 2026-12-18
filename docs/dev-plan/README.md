# Bridge development plan

Tron support was removed; the last state is tag `pre-tron-removal`.

**Reference spec:** [`../spec/ZK_BACK3.md`](../spec/ZK_BACK3.md) is the engineering source of
truth for the *return* path; [`unicity-yellowpaper-tex/appendix-bridging.tex`](../../../unicity-yellowpaper-tex/appendix-bridging.tex)
is its formal counterpart (kept ~in sync). Where the two diverge, **ZK_BACK3.md
wins for development** and the divergence is tracked in
[`../../protocol/interop.md`](../../protocol/interop.md).

This README is the map. The detail lives in four sibling documents:

| Doc | Owns | Stack |
|---|---|---|
| [`../../protocol/interop.md`](../../protocol/interop.md) | The frozen byte-level contract every component must obey, + the conformance-vector mechanism | spec + fixtures |
| [`02-ts-sdk-and-wallet.md`](./02-ts-sdk-and-wallet.md) | Bridge-in justification verifier (plugin), bridge-back burn construction, wallet/sphere integration | TypeScript |
| [`03-prover-service.md`](./03-prover-service.md) | The zk relation (guest circuit) and the off-chain prover pipeline | Rust + SP1 (zkVM) |
| [`integration.md`](./integration.md) | Design: wallet bridge UX (Sphere) + the return sequencing/proving service; the resolved cross-cutting decisions | design |
| [`07-return-service.md`](./07-return-service.md) | Dev plan: the off-chain S1–S4 pipeline as one all-Rust, self-hosted, disposable service | Rust + SP1 |

## What the bridge does

**Bridge-in (lock → mint).** A holder locks an external asset in the source-chain
vault; the vault commits to the exact Unicity `tokenId` and recipient. A bridged
token is minted on Unicity whose genesis *backing reason* points at that lock. A
wallet receiving the token re-verifies the lock over a source-chain RPC before
counting it as spendable. **Status: built** (`UnicityLock.sol`,
`packages/bridge-plugin/`); this plan hardens and freezes it.

**Bridge-back / return (burn → release).** A holder burns the Unicity token to a
`BurnPredicate(H(reasonBytes))` whose reason bytes — a canonical `BridgeBackReason`
carried in the burn's auxiliary data — fix the release destination. A
*trustless prover* turns the burned token + Unicity certificates into one
succinct proof; the source-chain vault verifies the proof, checks one replay
accumulator root, and releases the locked asset. No committee, no operator, no
light client, no challenge window. **Status: greenfield**; this is the bulk of
the work.

## Component map and the single hard rule

```
            BRIDGE-IN (built)                         BRIDGE-BACK (to build)
  ┌───────────────┐   lock event   ┌────────────┐   burn blob   ┌──────────────┐
  │ Source vault  │ ─────────────► │  TS SDK /  │ ────────────► │   Prover     │
  │ (UnicityLock) │                │   wallet   │               │  (Rust/SP1)  │
  └───────┬───────┘                └─────┬──────┘               └──────┬───────┘
          │ custody                       │ mint w/ backing reason     │ Groth16 proof
          │                               ▼                            │ + public values
          │                        ┌────────────┐                      │
          │   release ◄────────────│ Source vault│◄─────────────────────┘
          └───────────────────────►│(ReturnVault)│   fulfillBatch(publicValues, proof, …)
                                    └────────────┘
```

The three boxes are built by three teams on three stacks. **The one hard rule is
that all three must produce/consume byte-identical encodings and hashes.** A
`configHash` the circuit commits must equal the one the vault stores; a
`nullifier` the circuit puts in a leaf must equal the one the off-chain
accumulator inserts and the one the vault emits; a `BridgeBackReason` the wallet
CBOR-encodes must decode field-for-field in the circuit. That contract is
[`../../protocol/interop.md`](../../protocol/interop.md), and it is frozen **before**
the component teams diverge.

## How three independent tracks stay in sync

Independence is bought with one shared artifact and one gate:

1. **One normative spec** — `protocol/interop.md`. No component invents an
   encoding, domain separator, or hash; it cites a clause here. Changes to it are
   versioned (`BRIDGE_PROTO_VERSION`) and ripple to all three via the vectors.

2. **Cross-stack conformance vectors** — a versioned `protocol/vectors/` fixture set
   (input → expected bytes/hash/root) generated once by a designated reference
   implementation and consumed as a test input by the Solidity suite, the TS
   suite, and the Rust suite. This is the same pattern the repo already uses for
   Rust↔JS SDK parity (`state-transition-sdk-rust` "Regenerating cross-SDK
   fixtures"). A component is "in sync" iff its CI passes the current vectors.
   See `protocol/interop.md` §"Conformance vectors".

3. **CI gate** — each repo fails the build on a vector mismatch or a
   `BRIDGE_PROTO_VERSION` skew. The end-to-end devnet test (M2+) is the integration
   backstop, but the vectors catch divergence per-commit without a full proving run.

## Milestone roadmap (synchronization points)

Milestones are cross-cutting: each is a state in which all three tracks
interoperate. Per-component phases (in each plan) are tagged with the milestone
they serve.

| # | Goal | Contracts | TS | Prover | Exit criterion |
|---|---|---|---|---|---|
| **M2** | Return path, B=1, *mocked* proof | `ReturnVault` with a mock verifier + accumulator root + settlement | burn construction + nullifier/leaf derivation lib | circuit relation for one burn, run in SP1 *execute* (no proof) | one burn settles end-to-end on a local devnet using a mock proof; all vectors green |
| **M4** | Batching B>1 | unchanged vault interface | sequencer client helpers | ordered accumulator insertions; sequencer + accumulator-builder services | a batch of N burns settles in one tx on testnet |
| **M5** | Production | timelock/governance, audit, mainnet cfg | unknown-asset discovery UX | recursion/aggregation; optional settlement aggregation | audited; mainnet `configHash` + `vkey` + trust-base allow-list published |

## Current state (grounded in the repo)

- **`state-transition-sdk-rust/`** — `no_std`/zkVM-ready. Has `Token::verify`,
  per-transition inclusion-proof verification, `BurnPredicate`, RSMST split
  (value conservation), `MintJustificationRegistry`. **Lacks**: anchored-mode
  inclusion (one shared certificate for many transitions), a nullifier
  accumulator with non-membership, and the structural backing verifier. These
  are the prover track's SDK extensions.
- **`state-transition-sdk-js/`** — mirror SDK; source of the plugin extension
  point and `BurnPredicate`.
- **`docs/spec/`** —  `ZK_BACK3.md`, `MINT_REASON.md`,
  `PLUGIN_ARCHITECTURE.md`, `TRUST_MODELS.md`.

## Decisions (fixed)

Resolved in `protocol/interop.md`; recorded here so they are not lost:

1. **On-chain hash policy** — **keccak256/ABI** for vault-recomputed commitments
   (`configHash`, `lockDigest`, `returnRoot`, `lockRefRoot`, `domainTag`);
   **SHA-256/CBOR** for Unicity-internal values (`nullifier`, accumulator,
   `trustBaseHash`). This is the efficient split: native `keccak256` is cheaper
   on-chain than the SHA-256 precompile, and the SDK-matching values are forced to
   SHA-256 but never recomputed on-chain (`00` §1).
2. **Nullifier shape** — **nested `burnTransitionId`** (ZK_BACK3); the tex adopts
   it.
3. **Vault topology** — **one greenfield vault per ZK_BACK3** (lock-in +
   accumulator return in a single contract). No backwards compatibility with the
   old `UnicityLock` return model.
4. **lockDigest provenance** — **store the digest at lock time**.
6. **v1 return scope** — anchored verification is **time-independent predicates
   only** (signature/burn/split); time-dependent predicates (timelocks/HTLCs) are
   out of scope until the relation carries authenticated original validation time
   or per-transition certs. The burn reason is **self-contained**: `reasonBytes`
   (canonical `BridgeBackReason`) live in the terminal burn's auxiliary data, bound
   by `BurnPredicate(H(reasonBytes))` (`00` §4, §8).
