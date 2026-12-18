import { SEPOLIA_CHAIN_ID } from '../src/index.js';

/** Reads demo configuration from the environment, with testnet defaults. */
export interface DemoEnv {
  // EVM (Sepolia testnet)
  ethRpc: string;
  ethPrivateKey?: string;
  ethChainId: number;
  /** Confirmations an independent verifier/receiver requires for source finality. */
  confirmations: number;
  /** Confirmations the minter requires — it trusts its own lock, so 0 (in a block). */
  mintConfirmations: number;
  /** How long the receiver keeps retrying while awaiting source finality (ms). */
  verifyTimeoutMs: number;
  /** Delay between receiver finality retries (ms). */
  verifyRetryMs: number;
  // Bridge amount (USDC, 6 decimals)
  amount: bigint;
  // Unicity (testnet2)
  aggregatorUrl: string;
  aggregatorApiKey?: string;
  networkId: number;
  trustBaseUrl: string;
}

export function readEnv(): DemoEnv {
  return {
    ethRpc: process.env.ETH_RPC_URL ?? 'https://ethereum-sepolia-rpc.publicnode.com',
    ethPrivateKey: process.env.ETH_SK || undefined,
    ethChainId: Number(process.env.ETH_CHAIN_ID ?? SEPOLIA_CHAIN_ID),
    confirmations: Number(process.env.CONFIRMATIONS ?? 12),
    mintConfirmations: Number(process.env.MINT_CONFIRMATIONS ?? 0),
    verifyTimeoutMs: Number(process.env.VERIFY_TIMEOUT_MS ?? 300_000),
    verifyRetryMs: Number(process.env.VERIFY_RETRY_MS ?? 6_000),
    amount: BigInt(process.env.AMOUNT ?? '1000000'), // 1.000000 USDC
    aggregatorUrl: process.env.UNICITY_GATEWAY ?? process.env.UNICITY_AGGREGATOR ?? 'https://gateway.testnet2.unicity.network',
    aggregatorApiKey: process.env.UNICITY_API_KEY || undefined,
    networkId: Number(process.env.UNICITY_NETWORK_ID ?? '4'),
    trustBaseUrl:
      process.env.UNICITY_TRUSTBASE_URL ??
      'https://raw.githubusercontent.com/unicitynetwork/unicity-ids/refs/heads/main/bft-trustbase.testnet2.json',
  };
}

export function requireEthKey(env: DemoEnv): string {
  if (!env.ethPrivateKey) {
    throw new Error('ETH_SK is required for this step (a Sepolia account funded with test ETH).');
  }
  return env.ethPrivateKey;
}
