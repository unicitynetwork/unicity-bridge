# 06 — Wallet bridge integration: build status

Tron support was removed; the last state is tag `pre-tron-removal`.

Tracks the implementation of [`06-wallet-bridge-integration.md`](./06-wallet-bridge-integration.md).

## Done (tested / typechecked)

### W1 — Bridged-asset display ✅ (badge)
- `AssetRow` renders a `bridgedLabel` badge; `L3WalletView` passes
  `sphere.bridgeForCoin(coinId)?.label`.

## Remaining
- **W3 — Bridge-out:** needs an engine **burn** path (`createBridgeBackBurnTransfer`
  → certify, modeled on `bridgeMint`), a `useBridgeClaims` hook (poll `/returns/:id`
  + watch `Released{nullifier}`), burned-blob persistence (BridgeStore has the slot),
  and the Part-B return service (07) to settle. Modal has the bridge-out scaffold.
- **W4 —** WalletConnect + managed-key `SourceSigner`s; finality/unverified polish.
