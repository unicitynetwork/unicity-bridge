import { readFileSync } from 'node:fs';
import assert from 'node:assert/strict';
import { test } from 'node:test';

import {
  BridgeLockJustification,
  BRIDGE_LOCK_JUSTIFICATION_TAG,
  MAX_LOCK_AMOUNT,
} from '../src/index.js';
import { hexToBytes } from './helpers.js';

test('justification round-trips through CBOR', () => {
  const original = new BridgeLockJustification({
    chainId: 3448148188,
    lockContract: hexToBytes('00'.repeat(19) + 'ab'),
    assetContract: hexToBytes('00'.repeat(19) + 'cd'),
    txid: hexToBytes('11'.repeat(32)),
    logIndex: 2,
    amount: 1_234_567n,
    nonce: 42n,
  });

  const decoded = BridgeLockJustification.fromCBOR(original.toCBOR());
  assert.equal(decoded.data.chainId, 3448148188);
  assert.equal(decoded.data.logIndex, 2);
  assert.equal(decoded.data.amount, 1_234_567n);
  assert.equal(decoded.data.nonce, 42n);
  assert.deepEqual(decoded.data.txid, original.data.txid);
  assert.deepEqual(decoded.data.lockContract, original.data.lockContract);
});

test('decoding rejects a foreign CBOR tag', () => {
  // Canonical CBOR tag(6) wrapping an empty array — a valid but foreign tag.
  const bogus = new Uint8Array([0xc6, 0x80]);
  assert.throws(() => BridgeLockJustification.fromCBOR(bogus), /Invalid CBOR tag/);
});

test('the tag is the allocated bridge tag', () => {
  assert.equal(BridgeLockJustification.CBOR_TAG, BRIDGE_LOCK_JUSTIFICATION_TAG);
  assert.equal(BRIDGE_LOCK_JUSTIFICATION_TAG, 1330002n);
});

test('the amount respects the vault’s uint64 admission limit', () => {
  const make = (amount: bigint) =>
    new BridgeLockJustification({
      chainId: 1,
      lockContract: new Uint8Array(20),
      assetContract: new Uint8Array(20),
      txid: new Uint8Array(32),
      logIndex: 0,
      amount,
      nonce: 0n,
    });
  assert.equal(MAX_LOCK_AMOUNT, (1n << 64n) - 1n);
  assert.equal(BridgeLockJustification.fromCBOR(make(MAX_LOCK_AMOUNT).toCBOR()).data.amount, MAX_LOCK_AMOUNT);
  assert.throws(() => make(MAX_LOCK_AMOUNT + 1n), /uint64/);
});

for (const name of ['lock-01', 'lock-02', 'lock-03']) {
  test(`${name} decodes and re-encodes the source lock justification`, () => {
    const vector = JSON.parse(readFileSync(new URL(`../../../protocol/vectors/lock/${name}.json`, import.meta.url), 'utf8'));
    const bytes = Uint8Array.from(Buffer.from(vector.out.justification_cbor.slice(2), 'hex'));
    const decoded = BridgeLockJustification.fromCBOR(bytes);
    assert.equal(decoded.data.amount, BigInt(vector.in.amount));
    assert.equal(decoded.data.nonce, BigInt(vector.in.nonce));
    assert.deepEqual(decoded.toCBOR(), bytes);
    assert.throws(() => new BridgeLockJustification({ ...decoded.data, nonce: 1n << 256n }), /uint256/);
  });
}
