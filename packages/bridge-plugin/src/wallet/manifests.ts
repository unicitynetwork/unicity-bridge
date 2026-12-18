/**
 * Built-in {BridgeManifest}s for known deployments. Frozen from
 * `deployments/sepolia/sepolia-usdc.json` (the cross-stack config freeze —
 * `configHash` equals the deployed vault's on-chain `CONFIG_HASH`). A wallet can
 * import one of these directly instead of shipping its own manifest file.
 */
import type { BridgeManifest, EvmBridgeManifest } from './manifest.js';

export const SEPOLIA_USDC_BRIDGE: EvmBridgeManifest = {
  family: 'eip155',
  settlementVersion: 1,
  label: 'USDC (bridged · Ethereum)',
  symbol: 'USDC',
  chainRef: 'eip155:11155111',
  chainId: 11155111,
  vault: '0x9C2BF4Ed5b85130fFD14BE8FA65c60F299Fc9a2E',
  deployBlock: 11_764_672,
  asset: '0x1c7D4B196Cb0C7B01d743Fbc6116a902379C7238',
  confirmations: 12,
  decimals: 6,
  rpcUrl: 'https://sepolia.gateway.tenderly.co',
  returnServiceUrl: 'http://localhost:8787',
  reasonTag: 39048,
  lockDomain: '158b847f78b3910a5f5f42820de61abba1bf5ae1fbb29dabfba09118f393f932',
  nullifierDomain: 'd4530e4ea58fc8e38f84506e62b421476c3eeec70f4cbebefc32688a510e2d5d',
  vkey: '0x0039a5424014e57caf45d3451053e6c014547837ae09c9eb724aa569389b90d5',
  configHash: '4058e87dff330d9c6925af755e0732dbc80be85643fdce46c8315eae51c9f7e8',
  tokenTypeHex: '2ccbf3157add2b9a2dcc10e772abf5cf328e2723f9f290a9d2b6c4a42a132d6c',
  coinIdHex: 'eae954053183b9d1836d6b5c892867014bcc1571fcc6813f5b56b16a78d0497f',
} as const;

/** Override the return-service URL on a manifest (env-specific, keeps the freeze intact). */
export function withReturnServiceUrl<M extends BridgeManifest>(m: M, returnServiceUrl: string): M {
  return { ...m, returnServiceUrl };
}
