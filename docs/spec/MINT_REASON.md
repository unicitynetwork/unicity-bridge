# Bridge mint-reason: EVM lock proof

**Status:** normative spec for bridge-in of ERC20 assets on EVM → Unicity.
**Audience:** anyone implementing a minter or an independent verifier.

## Background

A Unicity token carries an optional **mint-reason** in the genesis mint
transaction. In the state-transition SDK this is the
`MintTransaction.justification` field — opaque, CBOR-tagged bytes that travel
with the token forever and are re-verified by every recipient. Verification is
dispatched by the justification's **CBOR tag** through
`MintJustificationVerifierService` →
[`IMintJustificationVerifier`](../../state-transition-sdk-js/src/transaction/verification/IMintJustificationVerifier.ts).

For a bridged asset the mint-reason is a **self-contained proof that the source
asset was locked on the source chain**, bound to the exact Unicity token it
funds. There is no trusted bridge operator: every verifier re-checks the proof
against a EVM RPC node at verify time.

## Binding the locked source token with minted token

Minting in the SDK is **permissionless**:
[`MintSigningService`](../../state-transition-sdk-js/src/crypto/MintSigningService.ts)
derives a *universal* minter key from the `tokenId`, so anyone can produce a
validly-signed genesis for any `tokenId`. Security therefore comes entirely from
the justification check, which is made non-replayable and theft-proof by having
the **EVM lock contract commit to the specific `tokenId` and recipient
predicate**:

- `tokenId` is globally unique, and the Unicity aggregator enforces exactly one
  genesis per `tokenId`. A lock that commits to `tokenId = X` can therefore fund
  **exactly one** token. → no replay, no double-mint.
- The lock also commits to `recipientCommitment = H(recipient predicate)`. The
  minted token is only accepted if it is locked to that exact recipient. → even
  though anyone may *build* the mint, only the recipient the locker designated
  on-chain can own it. → no theft / front-running.

"Authorized party" = the recipient the locker named on EVM. No privileged
minter key is needed.

## Canonical identifiers (deterministic)

Given the canonical config `{ chainId, assetContract }`:

```
BRIDGED_TOKEN_TYPE  = SHA256(utf8("unicity-bridge:eip155:" + chainId + ":" + assetContractHex))   // 32 bytes → TokenType
bridgedCoinId   = SHA256(utf8("unicity-bridge-coin:eip155:" + chainId + ":" + assetContractHex)) // 32 bytes → coinId
decimals        = 6                                                                          // USDC example
recipientCommitment = SHA256(recipient.toCBOR())   // recipient is the EncodedPredicate the token is minted to
```

`assetContractHex` is the lowercase 20-byte EVM address without the `0x`
prefix. `chainId` is the EIP-155 chain identifier (Ethereum mainnet is 1;
Sepolia is 11155111).

## Justification structure

CBOR, wrapped in the shared tag `BRIDGE_LOCK_JUSTIFICATION_TAG = 1330002` (a registered verifier dispatches by chain id and vault):

```
#tag(1330002) [
  version:        uint,    // = 1
  chainId:        uint,    // EIP-155 chain id (see above)
  lockContract:   bstr,    // 20-byte EVM-form address of the canonical UnicityBridgeVault
  assetContract:  bstr,    // 20-byte EVM-form address of the ERC20 token
  txid:           bstr,    // 32-byte EVM tx hash of the lock() call
  logIndex:       uint,    // index of the Lock event within that tx's logs
  amount:         uint,    // locked amount in token decimals; 1 ≤ amount ≤ 2^64−1 (the vault's lock() refuses more; at 18 decimals that is 18.446744073709551615 tokens)
  nonce:          uint256  // lock nonce assigned by the contract (from the event)
]
```

Nonce values through the uint64 maximum use a CBOR unsigned integer. Larger
values use CBOR tag 2 over a minimal big-endian byte string of 9 to 32 bytes.

The justification carries only a **reference** to the on-chain lock plus the
trust anchors. The values that matter for security — `tokenId`, `recipient`,
`tokenType`, and the token's declared value — are read from the
`CertifiedMintTransaction` itself and checked against the on-chain event; they
are never trusted from the justification body.

## Verification rule

Executed by every recipient (in `IMintJustificationVerifier.verify`). All checks
must pass; a definitive failure ⇒ `VerificationStatus.FAIL` with a specific
message. A check that cannot be decided yet throws instead: the lock transaction
is not on the node yet, it is short of its confirmations, or the node is
unreachable. A recipient treats a throw as "retry later", never as a rejection.

1. **Decode & trust anchors.** Decode the justification. Reject unless
   `chainId`, `lockContract`, `assetContract` equal the verifier's configured
   canonical values. (These pin *which* EVM contract/asset/network is
   authoritative — the root of trust, shipped in plugin config.)
2. **Token type.** Assert `transaction.tokenType.bytes == BRIDGED_TOKEN_TYPE`.
3. **Tx success.** EVM JSON-RPC `eth_getTransactionReceipt(txid)`; require the
   receipt status to be `0x1`.
4. **Finality.** `eth_blockNumber` tip; require
   `tip.blockNumber − tx.blockNumber ≥ confirmations` (default `K = 64`, or a deployment-specific threshold). Below that ⇒ throw ("awaiting source finality").
5. **Locate event.** Take `log[logIndex]`; require it was emitted by
   `lockContract` and is the `Lock` event (topic0 == keccak256 of the event
   signature). Decode `{ nonce, from, amount, unicityTokenId, recipientCommitment }`.
6. **Amount.** Assert `event.amount == justification.amount`. If a value
   extractor is configured, also assert the token's declared bridged-coin value
   (`bridgedCoinId`) equals `event.amount`.
7. **Binding (core).** Assert
   `event.unicityTokenId == transaction.tokenId.bytes` **and**
   `event.recipientCommitment == SHA256(transaction.recipient.toCBOR())` **and**
   `event.nonce == justification.nonce`.
8. OK.

## Minter flow (and latency)

1. Recipient/locker picks a `salt`; computes
   `tokenId = TokenId.fromSalt(networkId, salt)` and
   `recipientCommitment = SHA256(recipient.toCBOR())` for the intended
   `SignaturePredicate(recipientPubkey)`.
2. On EVM: `asset.approve(lock, amount)` then
   `lock.lock(amount, tokenId, recipientCommitment)`. Wait for `K`
   confirmations (~60 s) so step 4 will pass for verifiers.
3. Build `MintTransaction.create(networkId, recipient, valueData,
   BRIDGED_TOKEN_TYPE, salt, justification)` and certify the genesis on Unicity.
4. Hand the token to the recipient. Because the minter waited for finality, the
   token verifies immediately for everyone. A wallet *may* accept a token before
   finality and display "awaiting source finality" until step 4 passes.

## Security summary

| Attack | Prevented by |
|---|---|
| Mint without locking | RPC check (steps 3–6): no matching on-chain Lock |
| Replay a lock for a 2nd token | Binding (step 7) + aggregator one-genesis-per-tokenId |
| Inflate value vs. locked amount | Amount check (step 6) |
| Steal someone's lock / front-run | recipientCommitment binding (step 7) |
| Point at a rogue lock contract | Trust-anchor check (step 1) |
| Use a reorged/unconfirmed lock | Finality check (step 4) |
