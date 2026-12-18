# 06 — Wallet bridge integration (Sphere) development plan

Tron support was removed; the last state is tag `pre-tron-removal`.

**Stack:** TypeScript — `bridge-plugin/` (owns *all* bridge logic),
`sphere-sdk/` (provider passthrough), `sphere/` (UI + wiring). React 19 +
TanStack Query + Vitest.

**Owns:** surfacing the built bridge in/out flows in the real Sphere UI. Design:
[`integration.md`](./integration.md) Part A. Conforms to
[`00-interop-contract.md`](./00-interop-contract.md) §2–5, §7 and reuses
[`02-ts-sdk-and-wallet.md`](./02-ts-sdk-and-wallet.md) (the plugin + bridge-back
module are already built).

---

## Architecture recap (what's built vs new)

- **Built:** `createBridgePlugin`, the `IMintJustificationVerifier`,
  `bridge-back/{derivations,burn,cbor,abi}` (`createBridgeBackBurnTransfer`,
  `previewReturn`, `buildWitnessRequest`), the engine hook
  `config.bridgeJustificationVerifiers` (`token-engine/factory.ts`).
- **New (sphere-sdk):** a `bridges?: BridgeManifest[]` passthrough in the browser
  provider factory (no core engine change).
- **New (sphere):** `BridgeModal`, the "Bridge" action button, three hooks, a
  `BridgeStore`.

---

## Phases

Phases are tagged to the cross-cutting milestones in
[`README.md`](./README.md); these are post-M4 integration work.

### W0 — Plugin façade + manifest + provider passthrough (foundation)

**sphere-sdk browser build:**
- Extend the provider/engine config with `bridges?: BridgeManifest[]`; build plugins
  via the façade and forward `bridgeJustificationVerifiers` into
  `createSphereTokenEngine`. **No core engine change** (the factory already loops).

### W1 — Bridged-asset display (read-only, no signing)

**Deliverables:** badge + unverified handling + returnability in `L3WalletView` /
`AssetRow`.
**Exit:** a manually-bridged token shows correctly (spendable when verified,
"confirming"/"unverified" otherwise) with no signing path yet.

### W3 — Bridge-back + return-service handoff — M-integration

**Plugin:** `wallet/return-client.ts` — `ReturnServiceClient`
(`postReturn(witnessRequest) → {returnId,nullifier}`, `getReturn(id)`,
`getByNullifier(η)`), typed to the §B4 API.

### W4 — UX iteration (mobile + polish)

- Polish: returnability/finality explainers, "final for others in N blocks", batch
  ETA from `/health`, backup-flow inclusion of recovery material, error/empty/
  unverified states.

**Exit:** the same round trip works via WalletConnect (TokenPocket mobile); managed
key works with no extension.

---

## Testing & CI

- Vitest, existing `test/` patterns (`verifier.test.ts`, `bridge-back.test.ts`,
  `MockEvmRpc`); a mock `SourceSigner` + a stub `ReturnServiceClient`.
- **Conformance** (`bridge-vectors`, `00` §10): façade plan outputs must match
  `config`/`lock`/`reason`/`nullifier`/`public`; CI fails on mismatch or
  `BRIDGE_PROTO_VERSION` skew.
- **Round-trip**: build `BridgeBackReason` → encode → byte-equality with the
  Rust-generated `reason` fixtures.
- `npx tsc --noEmit`, `npm run lint`, `npm run build` in `sphere`.

## Risks

| Risk | Mitigation |
|---|---|
| Chain-agnostic logic leaking into Sphere | enforced by the façade boundary (decision #2); Sphere imports only the façade + manifest |
| User loses burned blob | `BridgeStore` persistence + export + backup inclusion; UX warning (ZK_BACK3 §13) |
| Lock succeeds, mint never runs | pending-lock recovery (resume mint); the lock is on-chain so funds aren't lost |
| Returning a time-dependent-predicate token | returnability flag hides "Bridge out" for such tokens (`00` §8) |
| Manifest trust-anchor misconfig | integrity-pinned manifest (`PLUGIN_ARCHITECTURE.md`); `configHash` cross-checked vs the deployed vault |
