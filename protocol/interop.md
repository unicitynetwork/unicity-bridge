# 00 — Interop contract (normative)

This is the single source of truth for every byte that crosses a component
boundary. The contracts, the TS SDK, and the prover each implement a *subset* of
it, but no component may define an encoding, domain separator, or hash that is
not fixed here. It refines [`../ZK_BACK3.md`](../ZK_BACK3.md) §2, §5, §14 and the
yellowpaper `appendix-bridging.tex` "Shared Parameters" table into a frozen,
testable form.

**Version:** `BRIDGE_PROTO_VERSION = 5` — decisions below are fixed; vectors are
published at M0. Every repo pins this constant; the conformance vectors are tagged
with it.

---

## 1. Hash policy (FIXED)

Two hash functions are in play; the split below is chosen for **on-chain
efficiency** and is normative. Each value is assigned one function for its whole
life.

| Function | Used for | Why this is the efficient choice |
|---|---|---|
| **keccak256 over `abi.encode`** (`K`) | Everything the **vault recomputes on-chain**: `configHash`, `lockDigest`, `returnRoot`, `lockRefRoot`, `domainTag`, and the `PublicValues` ABI layout. | `KECCAK256` is a native opcode (≈30+6/word gas) — strictly cheaper on-chain than the SHA-256 precompile `0x02` (≈60+12/word), and it is native on TVM too. SP1 has an accelerated keccak syscall, so the in-circuit cost is comparable to SHA-256; the on-chain saving is the deciding factor. |
| **SHA-256 over deterministic CBOR** (`H`) | Everything that must match the **Unicity SDK / aggregator**: `StateId`, transaction hashes, `trustBaseHash`, the nullifier and its `burnTransitionId`, and the replay accumulator (RSMT). | Forced: these already exist as SHA-256/CBOR in the protocol and both SDKs and must match the Service bit-for-bit. The vault never recomputes them — it stores the accumulator *root* opaquely and emits leaves — so they cost nothing on-chain. The accumulator hashes the raw byte encodings in §6. |

This is exactly ZK_BACK3's split (`CONFIG_HASH`, `lockDigest`, `return_root`,
`lock_ref_root` are `keccak256(abi.encode(...))`; `nullifier`/accumulator are
SHA-256). The yellowpaper `appendix-bridging.tex` currently writes all hashes as
`H`; **it must be updated** to use keccak for the five vault-recomputed values
(its existing "EVM deployments MAY use keccak-256" note becomes normative).

Implementation consequence: the **circuit links keccak256** (e.g. `tiny-keccak`)
alongside RustCrypto `sha2`; only the five vault-recomputed values use `K`, and
`configHash` (keccak) is then fed into the nullifier (SHA-256), so the guest links
both. TS has both via `@noble/hashes`; Solidity/TVM have `keccak256` natively and
SHA-256 at precompile `0x02`.

---

## 2. Configuration and `configHash`

A deployment is the tuple (ZK_BACK3 §2.3):

```
config = (
  sourceChainId : uint64,
  vault         : address(20),
  asset         : address(20),
  tokenType     : bytes32,        // Unicity bridged-asset token type
  coinId        : bytes32,        // value id in token payment data
  reasonTag     : uint64,         // CBOR tag of BridgeBackReason
  lockDomain    : bytes32,        // domain separator for lockDigest
  nullifierDomain : bytes32       // domain separator for the nullifier
)

configHash = K(abi.encode(
  "unicity-bridge-return-config:v2",
  sourceChainId, vault, asset, tokenType, coinId,
  reasonTag, lockDomain, nullifierDomain))
```

- The **vault** derives `CONFIG_HASH` *and* its payout `ASSET` from one
  `BridgeConfig` struct in its constructor, so they cannot diverge (ZK_BACK3 §2.3,
  §9). `ASSET = asset`.
- The **circuit** receives `config` as a witness/constant, recomputes
  `configHash`, checks every reason/lock field against `config`, and commits
  `configHash` publicly.
- The **TS SDK** derives the same `configHash` to label tokens and to build the
  manifest. Note `tokenType`/`coinId` are themselves derived today by
  `packages/bridge-plugin/src/identifiers.ts`:
  `tokenType = SHA256("unicity-bridge:<family>:<chainId>:<assetEvmHex>")`,
  `coinId = SHA256("unicity-bridge-coin:<family>:<chainId>:<assetEvmHex>")`,
  where `<family>` is the source chain's CAIP-2 namespace (`tron`, `eip155`;
  since 2026-09-23, Tron values unchanged). Those derivations are frozen here
  too (they feed `config`).

### 2.1 The bridged token's value payload (CHANGED 2026-09-18; `BRIDGE_PROTO_VERSION = 2` since 2026-09-21)

The bridge defines no value format of its own. A bridged token's genesis `data`
is the **wallet's value payload**, the format the network's wallets and their
servers read natively, so a bridged token is an ordinary valued token to them
from the moment it is minted. Today that is sphere-sdk's `SpherePaymentData`:

```
data = tag(39050) [ version = 1, PaymentAssetCollection, memo: bstr | null ]
```

with the collection inline (not wrapped in a byte string) and the memo `null`
for bridge mints. The amount the bridge checks (mint-time value == locked
amount; return-time burned value == locked amount) is the collection's entry for
`config.coinId`.

- **TS plugin:** `packages/bridge-plugin/src/value.ts` encodes and
  decodes it (pinned byte-for-byte against sphere-sdk's encoder in
  `test/value.test.ts`). Bare `PaymentAssetCollection` bytes, the v1 dialect,
  now decode as "no value".
- **Circuit / prover:** `decode_bridged_payment_data`
  (`prover/crates/sdk-ext/src/bridge.rs`) accepts this envelope and rejects the
  bare collection, since 2026-09-21 (Rust SDK v3.0.1 port). `BRIDGE_PROTO_VERSION`
  is 2 and the `token/` vectors are regenerated. The deployed v1 vault's verifying
  key predates this guest; the v2 vault is deployed with the new key.
- **Why:** wallet-api decides a token's assets server-side from the blob, and
  sphere-sdk classifies a bare collection as an unreadable dialect; a client-side
  decoder alone cannot make a v1 bridged token spendable. Adopting the wallet's
  format needs nothing from the wallet or server teams. If the network later
  fixes one canonical value payload, the bridge follows it: one function per
  implementation plus a version bump.

---

## 3. Bridge-in: lock event, `LockRecord`, `lockDigest`

`UnicityLock` today stores a per-field `LockRecord{from,amount,unicityTokenId,
recipientCommitment,withdrawn}` and emits
`Lock(nonce, from, amount, unicityTokenId, recipientCommitment)`. ZK_BACK3 stores
only a digest. The reconciliation (see `01-source-chain-contracts.md`):

```
LockRecord = (
  asset               : address(20),   // = config.asset (deployment constant)
  tokenType           : bytes32,       // = config.tokenType
  coinId              : bytes32,       // = config.coinId
  amount              : uint256,       // ≤ 2^64−1: lock() refuses more, the mint justification is uint64
  unicityTokenId      : bytes32,
  recipientCommitment : bytes32        // = SHA256(recipient predicate CBOR)
)

lockDigest[nonce] = K(abi.encode(
  "unicity-bridge-lock:v1",
  sourceChainId, vault, nonce,
  asset, tokenType, coinId, amount, unicityTokenId, recipientCommitment))
```

- **Vault** stores `lockDigest[nonce]` and initializes `lockRemaining[nonce]`
  to the deposit amount. The public `Lock` event carries the full lock fields.
- **Circuit** reconstructs the lock from the certified genesis and config.
  For each burn it verifies the source digest and the burn's gross amount.
  It groups by nonce, requires equal digests and authenticated lock amounts
  within each group, and checks that the checked gross sum fits the lock.
- The mint justification encodes the nonce as a CBOR unsigned integer through
  `2^64−1`, then as tag 2 with a shortest unsigned big-endian byte string
  of 9 to 32 bytes. The locked amount stays within the vault's uint64 limit.
- **`recipientCommitment`** is `SHA256(recipientCbor)` — already implemented in
  `packages/bridge-plugin/src/identifiers.ts::recipientCommitment`. The circuit
  and vault use the same definition.

---

## 4. Bridge-back: `BridgeBackReason` (CBOR)

Built by the **TS wallet** at burn time, decoded by the **circuit**. CBOR array
under tag `reasonTag`, field order is normative (ZK_BACK3 §4, appendix Return
Reason):

| # | Field | Type | Note |
|---|---|---|---|
| 0 | `version` | uint = 1 | |
| 1 | `sourceChainId` | uint64 | must equal `config` |
| 2 | `vault` | bytes(20) | must equal `config` |
| 3 | `asset` | bytes(20) | must equal `config` |
| 4 | `tokenType` | bytes32 | must equal `config` |
| 5 | `coinId` | bytes32 | must equal `config` |
| 6 | `recipient` | bytes(20) | external release recipient |
| 7 | `amount` | uint256 | gross; equals burned token value for `coinId` |
| 8 | `feeRecipient` | bytes(20) | zero address ⇒ no fee |
| 9 | `feeAmount` | uint256 | `≤ amount` |
| 10 | `deadline` | uint64 | gates the **fee only**, never the principal |

The burn reason is **self-contained** (ZK_BACK3 §2.2, §4). The terminal burn
transfer carries the canonical `BridgeBackReason` bytes (`reasonBytes`) **in its
auxiliary data**, and its recipient predicate is `BurnPredicate(reasonHash)` with
`reasonHash = H(reasonBytes)` — *not* `BurnPredicate(reasonBytes)` directly. So
the reason is not an out-of-band witness: the circuit reads `reasonBytes` from the
certified aux data, recomputes `reasonHash`, requires the terminal recipient
predicate to equal `BurnPredicate(reasonHash)`, and only then decodes the fields.
A burned token blob therefore contains all release-authorizing data; if it is lost
before settlement the vault has nothing self-contained to release against.

`reasonHash = H(reasonBytes)` is SHA-256 over the raw canonical reason bytes
(PROVISIONAL — confirm at M0 against the SDK's `BurnPredicate` reason convention;
note `appendix-bridging.tex` writes `H(REASON_TAG, R)`, a two-field CBOR-array
hash, which must be reconciled to the same preimage). Deterministic-CBOR rules
(canonical, complete consumption, reject trailing/non-canonical) follow the rest
of the SDK.

---

## 5. Identifiers, the nullifier, and `burnTransitionId`

Per ZK_BACK3 §2.2. `StateId` is the SDK's existing
`StateId::derive(lock_script, source_state_hash) = H(lock_script, source_state_hash)`.

```
burnTransitionId = H("unicity-burn-transition:v1",
                     certifiedBurnStateId, certifiedBurnTransactionHash)

nullifier = H("unicity-bridge-return-nullifier:v1", configHash, burnTransitionId)
```

- `certifiedBurnStateId` = `StateId` of the state the burn transfer spends.
- `certifiedBurnTransactionHash` = the certified transaction hash of the burn
  transfer (already produced by the SDK).
- **DIVERGENCE FROM TEX (FIXED):** `appendix-bridging.tex` flattens this to
  `η = H(NUL_DOMAIN, h_cfg, sid_b, txhash_b)` with no intermediate
  `burnTransitionId`. **The nested ZK_BACK3 form is normative**; the tex must
  adopt it.
- The nullifier is **public**: emitted in the release leaf and in the on-chain
  `Released` event so any party can rebuild the accumulator.
- **Shared by:** circuit (computes + inserts), off-chain accumulator builder
  (recomputes to build witnesses), vault (emits verbatim from the leaf).

---

## 6. Replay accumulator

Version 5 uses the region-committing radix tree from the yellowpaper. Read the
32-byte nullifier MSB-first. The empty root is 32 zero bytes. A leaf is
`SHA256(00 || key[32] || 01)`. A junction is
`SHA256(01 || depth[u8] || prefix[32] || left[32] || right[32])`. The depth is
the absolute first bit where keys fork. The prefix contains exactly the bits
before that depth and zero padding. Children have greater absolute depth and
are ordered by the branch bit. No unary nodes are encoded.

A single-key absence certificate is empty for the empty root. Otherwise it is a
32-byte MSB-first depth bitmap, one sibling hash per set bit in increasing depth
order, then the 32-byte terminal key. Follow the query bits at the actual
junctions even when the query diverges inside a compressed edge. Reconstruct
each junction's prefix from the terminal key and require both keys' branch bits
to agree at each disclosed depth. Absence also requires different keys.
Membership uses the queried key as terminal and omits its bytes from the proof.

The guest verifies the certified burns, sorts a copy of their derived nullifiers,
and rejects duplicates. One batch consistency proof authenticates the old root
and the exact union with those keys. Release leaves retain submission order and
lock groups retain nonce order. The v5 witness is a `u32be` byte length followed
by a left-first postorder stream. The opcodes are `00 || hash[32]` (opaque
preserved subtree), `01` (consume the next sorted new key), `02 || depth[u8]`
(touched junction), `03 || depth[u8] || prefix[32] || left[32] || right[32]`
(opened preserved junction), and `04 || key[32]` (opened preserved leaf).

At each junction require at least one new descendant. The children with
available regions must extend the junction prefix, agree on its bits, and match
their respective sides. A preserved child is opaque when both children have
old projections. Otherwise open every preserved child. Hash both child results
for the new root. For the old projection, hash the two old children when both
exist, pass through the sole old child, or project to the empty root. Reject
noncanonical prefix padding, zero nonempty hashes, malformed opcodes, a stack
above 257 entries, and any unconsumed keys or bytes. The wire bounds count-driven
allocations by the remaining bytes and the element size. It also checks the
public, release, burn and lock group counts before using them to verify a proof.

The vault stores one `spentRoot` and updates it once per successful batch.
Replay starts at the empty root, follows indexed batch transitions, rejects
repeated nullifiers and checks each new root. To use a rebuilt snapshot for
proving, compare its final root with the pinned vault's root at the log cutoff.

---

## 7. Public statement (`PublicValues`) — vault-decoded ABI

Committed by the circuit, decoded by the vault. Fixed-width `abi.encode`
(ZK_BACK3 §5.1):

```
PublicValues = (
  domainTag      : bytes32,   // K("unicity-bridge-return:v1")
  configHash     : bytes32,
  trustBaseHash  : bytes32,   // H(RootTrustBase) — see §8
  spentRootOld   : bytes32,
  spentRootNew   : bytes32,
  returnRoot     : bytes32,
  lockRefRoot    : bytes32,
  batchSize      : uint32,
  totalAmount    : uint256
)
```

Calldata committed by `returnRoot` / `lockRefRoot`:

```
ReturnLeaf    = (nullifier:bytes32, recipient:address, amount:uint256,
                 feeRecipient:address, feeAmount:uint256, deadline:uint64)
returnRoot    = K( fixed-width abi.encode of ReturnLeaf[] in submission order )

SourceLockRef = (nonce:uint256, digest:bytes32, grossAmount:uint256)
lockRefRoot   = K( fixed-width abi.encode of SourceLockRef[] sorted by nonce, dups rejected )
```

The vault recomputes `returnRoot`/`lockRefRoot` from calldata and checks
equality. For each sorted, unique group it checks the stored lock digest and
debits `grossAmount` from `lockRemaining[nonce]`, rejecting a zero amount or
a debit above the remaining balance. The group gross amounts must sum to
the settlement total. Groups account for the whole leaf amount, including any
fee. Debits and the nullifier-root update roll back if settlement reverts.

> **Note on `domainTag` (FIXED):** ZK_BACK3 carries an explicit `domainTag`; the
> tex folds it into `configHash`. Normative: keep the explicit `domainTag` (matches
> the vault sketch); the tex must adopt it.

---

## 8. Trust base hash and anchor

- `trustBaseHash = H(RootTrustBase)` over the SDK's canonical encoding of the
  trust base. The exact preimage is **frozen at M0** by pinning a Rust helper
  `RootTrustBase::canonical_hash()` and mirroring it in TS; the vault only ever
  compares against an allow-listed set, so it does not compute it, but the
  circuit and any tooling must agree.
- **Anchor:** one recent `UnicityCertificate` `UC*` with root `h* = UC*.IR.hash`.
  The circuit verifies `UC*` once (the single BFT-quorum check) and every
  transition by an SMT inclusion path against `h*` (anchored mode). The vault is
  oblivious to `h*`; it trusts the allow-listed `trustBaseHash` the proof commits.
- **v1 predicate-time scope (FIXED).** Anchored mode drops each transition's
  original request-validation time (`UC.IR.t`) from the in-circuit predicate call,
  so **v1 accepts only predicate families whose validity is independent of Unicity
  system time** — signature ownership, burn, and split/value, i.e. the current
  bridge-token path. The relation MUST reject any predicate whose result depends on
  `UC.IR.t`. A later version needing timelocks/HTLCs must either carry
  authenticated original validation time per transition or fall back to
  per-transition certificates for those spends (ZK_BACK3 §2.1, §7.2).

---

## 9. Settlement semantics (must match in vault + circuit + tex)

- **Deadline gates the fee only.** `now ≤ deadline` ⇒ pay `recipient`
  `amount-feeAmount` and `feeRecipient` `feeAmount`; else pay `recipient` the full
  `amount`, no fee. The principal is **always** released (ZK_BACK3 §4, §9).
- **Replay guard** is exactly `spentRootOld == spentRoot` on-chain; success sets
  `spentRoot = spentRootNew` once per batch.
- **Batch atomicity** is a liveness property: a reverting recipient reverts the
  batch, leaving the lock balances and `spentRoot` unchanged.

The grouped settlement protocol uses the `unicity-bridge-return-config:v2`
configuration domain and guest wire version 5. The vault ABI carries the third
word on each lock reference. It requires a freshly deployed vault with the
rebuilt guest's verifying key and an empty accumulator and lock state. Start the
return service with a fresh state directory. It records protocol 5 and the
deployment config hash before first journal use.

---

## 10. Conformance vectors (the sync mechanism)

A versioned fixture package `protocol/vectors/` is the
machine-checkable form of this document. **One** designated reference
implementation generates it; **all three** components consume it as test input.
A component is "in sync" iff its CI passes the current vectors for its subset.

### Layout

```
protocol/vectors/
  VERSION                       # = BRIDGE_PROTO_VERSION
  config/      *.json           # config → configHash, derived tokenType/coinId
  lock/        *.json           # LockRecord → lockDigest; Lock event bytes
  reason/      *.json           # BridgeBackReason fields → canonical CBOR bytes
  nullifier/   *.json           # (stateId, txHash, configHash) → burnTransitionId, nullifier
  accumulator/ *.json           # nullifier stream → radix roots and terminal-leaf certificates
  public/      *.json           # PublicValues struct → abi bytes; ReturnLeaf[]/lockRef[] → roots
  token/       *.cbor + *.json  # full burned-token blobs → relation outputs (M2+)
```

Each JSON pairs explicit inputs with expected outputs (hex). Generators are
deterministic and committed.

### Who generates what

| Vector group | Reference generator | Rationale |
|---|---|---|
| `config`, `lock`, `reason`, `nullifier`, `public` | **Rust** (`protocol/vectors/gen`) | the circuit is the strictest consumer; generate where the relation lives |
| `accumulator` | **Rust** (SMT builder) | same SMT code the circuit links |
| `token` (end-to-end burned blobs) | **TS/Rust mint+burn flow** | reuses live mint/burn; both SDKs already share fixtures |

### Who consumes what

| Component | Must pass |
|---|---|
| Contracts (Solidity tests) | `config`, `lock`, `public` (keccak/ABI recomputation), settlement vectors |
| TS SDK | `config`, `reason`, `nullifier`, `lock` (recipientCommitment), `public` |
| Prover (Rust) | all groups |

### CI gate

- Each consumer pins `protocol/vectors` by `BRIDGE_PROTO_VERSION` and fails on mismatch.
- A repo bumping `BRIDGE_PROTO_VERSION` must regenerate and the others must
  re-pin — the version skew is itself a CI failure.
- The M2+ devnet end-to-end test is the integration backstop; vectors are the
  fast per-commit guard that needs no proving.

---

## 11. Change control

- This document + `protocol/vectors` move together; a change to either bumps
  `BRIDGE_PROTO_VERSION`.
- Anything in ZK_BACK3 §14 "Parameters To Freeze" must be reflected here before a
  component depends on it.
- Divergences from `appendix-bridging.tex` are listed inline (§1, §5, §7) and must
  be reconciled or explicitly accepted at M0.
