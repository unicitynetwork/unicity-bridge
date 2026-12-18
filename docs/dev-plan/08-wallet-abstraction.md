# 08 — Wallet abstraction, bridge-in friction, and multi-chain readiness

Tron support was removed; the last state is tag `pre-tron-removal`.

**Motivation (review findings, all confirmed against code):**

3. `getChainId()` returned the manifest's expected id, not the wallet's real
   network, and was never called — the wrong-network guard was fictitious.
4. Approve and lock were broadcast back-to-back; `sendCall` resolves on
   **broadcast**, not inclusion.
5. The token salt is random and persisted only to `localStorage`, whose write
   swallows failures; the `Lock` event carries the derived `tokenId`, not the
   salt, so chain history alone cannot recover a stranded mint.
6. `_safeTransferFrom` ignores all return data (incl. explicit `false`).
7. No WalletConnect / adapter dependency exists yet.

## Architecture direction — three boundaries

Sphere must execute **opaque, adapter-produced steps**. It must *not* contain an
ostensibly generic `if allowance then approve` flow — that hardcodes the ERC-20
approve/lock authorization model and will not fit EIP-3009/EIP-2612 or a
single-signature deposit. Split the boundary three ways:

- **`ChainWallet`** — connect, account/network, sign/send, wallet events. No reads.
- **`ChainClient`** — node reads: constant calls, receipts, logs, tip. No signing.
- **`BridgeSourceAdapter`** — turns "deposit `amount` for `recipientCommitment`"
  into an ordered list of opaque `Step`s (each a "sign this" or "wait for this"),
  decodes the lock event, validates addresses, and builds explorer links.

`Step` is the unit Sphere runs blindly: `{ kind: 'sign', build(): tx } |
{ kind: 'await-receipt', txid } | …`. An ERC-20 asset yields
`[approve?, awaitApprove?, lock]`; an EIP-3009 asset yields a single
`[transferWithAuthorization]`; Sphere's loop is identical for both.

The interface is defined with the *real* capabilities the correct flow needs
(real `getNetwork`, `getReceipt`, `readCall`, wallet events) so swapping in the
official adapter (Phase 3) and adding EVM (Phase 5) touch only the adapter, never
Sphere.

---

## Phase 0 — Neutral wallet interface (enabling)

## Phase 2 — Tests (the absent §W2 tests)

`runBridgeIn` against a fake `ChainWallet`/`ChainClient`: allowance-covers ⇒ no
approve; allowance-short ⇒ approve+wait+lock; approve revert ⇒ lock never sent;
lock revert ⇒ fails fast + record removed; account/network drift before lock ⇒
abort; persist failure ⇒ refuses to lock; **crash recovery must be proven from
chain history** — the test drives the **scanner** against a fake log source and
reconstructs the mint from discovered `Lock` events, *not* from an event handed
to it directly (that only proves decoding). Plus adapter allowance/receipt/
network-mismatch and contract false-return/balance-delta tests (incl. the
“false without transfer” case).

## Phase 5 — EVM enablement (future, unblocked by Phase 4)

An `evm` adapter (`eth_call` allowance, EIP-1559 approve/lock, receipts,
WalletConnect + injected providers) and an EVM vault deploy. Trust Wallet becomes
first-class here. The 1.6 balance-delta hardening is exactly the portability the
EVM path needs.

---

## Protocol versioning & the coordinated cut

Two changes alter the **byte-level interop contract** and must not ship
piecemeal:

- **Salt in `lock` calldata + a new `Lock` event** (1.5).
- **One generic justification tag** replacing the per-asset tag (Phase 4).

Both require a single coordinated cut:

- **Bump `BRIDGE_PROTO_VERSION`.**
- Update [`00-interop-contract.md`](./00-interop-contract.md),
  [`MINT_REASON.md`](../MINT_REASON.md), the `bridge-vectors`, and every pin
  (configHash, vkey, ELF) **together**.
- Land **contract + TS + Rust guest/host + return service** in one cut; regenerate
  vectors; redeploy the vault (new `configHash`).
- The generic justification payload carries the full **`configHash`**, not merely
  chain/asset identifiers — this identifies vault rotations *and* the complete
  trusted configuration in one field.

## Redeploy / migration discipline (not "stale")

A redeploy changes the vault address and therefore `configHash`, but **assets
remain locked in the old vault and existing bridged tokens retain claims against
it** — old vaults/proofs do **not** simply become "stale". Discipline:

- **Any production-like deployment:** keep the **old manifest, verifier, and
  return service operational** until old-vault liabilities reach zero, or execute
  a proven migration. New deposits use the new vault; **old bridge-backs continue
  to settle against the old vault**.

## Sequencing / risk

- 1.1–1.4 (+ fail-closed persist) ship today with no redeploy — the biggest UX
  win (3→1 prompts) and the network/terminal-failure holes close first.
- The salt-on-chain half of 1.5 and all of 1.6 ride the single coordinated cut
  above (proto bump + vectors + redeploy), under the migration discipline — never
  a silent "old stuff is stale".
- The neutral interface pre-dates the vendors, so Phases 3/5 touch only the
  adapter, never Sphere; Phase 4 isn't "done" until a fake second chain proves it.
