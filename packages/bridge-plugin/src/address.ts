import { fromHex, toHex } from './hex.js';

/** Normalize an EVM address to lowercase 20-byte hex without the prefix. */
export function toEvmAddressHex(address: string): string {
  const bytes = fromHex(address);
  if (bytes.length !== 20) throw new Error(`Unrecognized address form: ${address}`);
  return toHex(bytes);
}
