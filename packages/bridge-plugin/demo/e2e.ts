#!/usr/bin/env node
/**
 * Real end-to-end bridge demo: Ethereum Sepolia testnet  ->  Unicity testnet2.
 *
 *   1. attach   — select a deployed EVM vault and its ERC20 asset
 *   2. lock     — approve + vault.lock() USDC (stores lockDigest -> bridge-back-ready),
 *                 committing to a Unicity tokenId+recipient
 *   3. wait     — wait for EVM source finality (K confirmations)
 *   4. mint     — mint the bridged Unicity token (verifies the lock vs. live Sepolia)
 *   5. transfer — transfer the token to a second Unicity owner
 *   6. verify   — receiver re-verifies the token (re-checks the EVM lock proof)
 *
 * Each step persists to demo/.demo-state.json so the flow can be driven one
 * command at a time from a shell. See ../DEMO.md.
 */
import { AggregatorClient } from '@unicitylabs/state-transition-sdk/lib/api/AggregatorClient.js';
import { RootTrustBase } from '@unicitylabs/state-transition-sdk/lib/api/bft/RootTrustBase.js';
import { CertificationData } from '@unicitylabs/state-transition-sdk/lib/api/CertificationData.js';
import { CertificationStatus } from '@unicitylabs/state-transition-sdk/lib/api/CertificationResponse.js';
import { NetworkId } from '@unicitylabs/state-transition-sdk/lib/api/NetworkId.js';
import { SigningService } from '@unicitylabs/state-transition-sdk/lib/crypto/secp256k1/SigningService.js';
import { SignaturePredicate } from '@unicitylabs/state-transition-sdk/lib/predicate/builtin/SignaturePredicate.js';
import { SignaturePredicateUnlockScript } from '@unicitylabs/state-transition-sdk/lib/predicate/builtin/SignaturePredicateUnlockScript.js';
import { EncodedPredicate } from '@unicitylabs/state-transition-sdk/lib/predicate/EncodedPredicate.js';
import { StateTransitionClient } from '@unicitylabs/state-transition-sdk/lib/StateTransitionClient.js';
import { MintTransaction } from '@unicitylabs/state-transition-sdk/lib/transaction/MintTransaction.js';
import { StateMask } from '@unicitylabs/state-transition-sdk/lib/transaction/StateMask.js';
import { Token } from '@unicitylabs/state-transition-sdk/lib/transaction/Token.js';
import { TokenId } from '@unicitylabs/state-transition-sdk/lib/transaction/TokenId.js';
import { TokenSalt } from '@unicitylabs/state-transition-sdk/lib/transaction/TokenSalt.js';
import { TokenType } from '@unicitylabs/state-transition-sdk/lib/transaction/TokenType.js';
import { TransferTransaction } from '@unicitylabs/state-transition-sdk/lib/transaction/TransferTransaction.js';
import { MintJustificationVerifierService } from '@unicitylabs/state-transition-sdk/lib/transaction/verification/MintJustificationVerifierService.js';
import { waitInclusionProof } from '@unicitylabs/state-transition-sdk/lib/util/InclusionProofUtils.js';
import { VerificationStatus } from '@unicitylabs/state-transition-sdk/lib/verification/VerificationStatus.js';

import { verificationStack } from './sdk3.js';

import {
  createBridgePlugin,
  decodeBridgePaymentData,
  encodeBridgePaymentData,
  fromHex,
  LOCK_EVENT_TOPIC0,
  recipientCommitment,
  toHex,
  BridgeLockJustification,
  type BridgeAssetConfig,
} from '../src/index.js';
import { readEnv, requireEthKey } from './env.js';
import { loadState, requireState, saveState, type DemoState } from './state.js';
import { Contract, JsonRpcProvider, NonceManager, Wallet } from 'ethers';
import { toEvmAddressHex } from '../src/index.js';
import { evmExplorerTxUrl } from '../src/evm/presentation.js';

const env = readEnv();

function log(msg = ''): void {
  process.stdout.write(msg + '\n');
}

function sourceTx(txid: string): string {
  return evmExplorerTxUrl(env.ethChainId, txid);
}

/**
 * Build the bridge plugin against the live Sepolia node. `confirmations` is the
 * finality threshold this party enforces: the minter passes 0 (it trusts its
 * own lock — being in a block is enough), an independent verifier passes K.
 */
function bridgePlugin(state: DemoState, confirmations: number): ReturnType<typeof createBridgePlugin> {
  const evm = requireState(state, 'evm', 'attach');
  const config: BridgeAssetConfig = {
    family: 'eip155',
    chainId: evm.chainId,
    lockContract: evm.lockEvmHex,
    assetContract: evm.assetEvmHex,
    confirmations,
    decimals: 6,
    rpcUrl: evm.rpcUrl,
  };
  // Real EVM JSON-RPC (no mock); value read from the token's bridge data.
  return createBridgePlugin(config);
}

/** Depth-first search for a verification sub-result whose message matches. */
function findResult(
  result: { message: string; results: readonly unknown[] },
  match: (message: string) => boolean,
): { message: string } | null {
  if (result.message && match(result.message)) {
    return result;
  }
  for (const child of result.results) {
    const found = findResult(child as typeof result, match);
    if (found) {
      return found;
    }
  }
  return null;
}

async function trustBase(): Promise<RootTrustBase> {
  const res = await fetch(env.trustBaseUrl);
  if (!res.ok) {
    throw new Error(`Failed to fetch trust base: HTTP ${res.status} ${env.trustBaseUrl}`);
  }
  return RootTrustBase.fromJSON(await res.json());
}

function unicityClient(): StateTransitionClient {
  return new StateTransitionClient(new AggregatorClient(env.aggregatorUrl, env.aggregatorApiKey ?? null));
}

// ---------------------------------------------------------------------------
// 1. attach to a deployed EVM vault
// ---------------------------------------------------------------------------
async function sourceSigner() {
  const provider = new JsonRpcProvider(env.ethRpc);
  if ((await provider.getNetwork()).chainId !== BigInt(env.ethChainId)) {
    throw new Error('RPC chain id differs from ETH_CHAIN_ID');
  }
  return new NonceManager(new Wallet(requireEthKey(env), provider));
}

async function attach(state: DemoState): Promise<void> {
  const vault = process.env.ETH_VAULT;
  const asset = process.env.ETH_ASSET;
  if (!vault || !asset) throw new Error('attach needs ETH_VAULT and ETH_ASSET');
  const signer = await sourceSigner();
  const lockEvmHex = toEvmAddressHex(vault);
  const assetEvmHex = toEvmAddressHex(asset);
  const contract = new Contract('0x' + lockEvmHex, ['function ASSET() view returns (address)'], signer);
  if (toEvmAddressHex(await contract.ASSET()) !== assetEvmHex) {
    throw new Error('ETH_ASSET does not match the vault asset');
  }
  delete state.intent;
  delete state.lock;
  delete state.mint;
  delete state.transfer;
  state.evm = { chainId: env.ethChainId, rpcUrl: env.ethRpc, depositor: await signer.getAddress(), assetEvmHex, lockEvmHex };
  saveState(state);
  const plugin = bridgePlugin(state, env.confirmations);
  log(`Attached to vault 0x${lockEvmHex}; TokenType ${plugin.tokenTypeHex}; coinId ${plugin.coinIdHex}`);
}

// ---------------------------------------------------------------------------
// 2. lock
// ---------------------------------------------------------------------------
async function lock(state: DemoState): Promise<void> {
  const evm = requireState(state, 'evm', 'attach');
  if (env.ethChainId !== evm.chainId || env.ethRpc !== evm.rpcUrl) throw new Error('EVM configuration changed; attach again');
  const signer = await sourceSigner();
  if (await signer.getAddress() !== evm.depositor) throw new Error('Signer changed; attach again');

  // Pick the Unicity token this deposit will fund, and its recipient.
  const recipientPriv = SigningService.generatePrivateKey();
  const recipientSigning = new SigningService(recipientPriv);
  const recipientPredicate = SignaturePredicate.fromSigningService(recipientSigning);
  const recipientCommitmentBytes = recipientCommitment(EncodedPredicate.fromPredicate(recipientPredicate).toCBOR());

  const saltBytes = crypto.getRandomValues(new Uint8Array(32));
  const salt = TokenSalt.fromBytes(saltBytes);
  const networkId = NetworkId.fromId(env.networkId);
  const tokenId = await TokenId.fromSalt(networkId, salt);

  log('Bridge intent:');
  log(`  Unicity tokenId        = ${toHex(tokenId.bytes)}`);
  log(`  recipientCommitment    = ${toHex(recipientCommitmentBytes)}`);
  log(`  amount                 = ${env.amount} (6 decimals)\n`);

  const asset = new Contract('0x' + evm.assetEvmHex, ['function approve(address spender, uint256 amount) returns (bool)'], signer);
  const vault = new Contract('0x' + evm.lockEvmHex, ['function lock(uint256 amount, bytes32 tokenId, bytes32 recipientCommitment)'], signer);
  const approved = await asset.approve(await vault.getAddress(), env.amount);
  if ((await approved.wait())?.status !== 1) throw new Error('Approve failed');
  log(`  approve tx = ${sourceTx(approved.hash)}`);
  const tx = await vault.lock(env.amount, '0x' + toHex(tokenId.bytes), '0x' + toHex(recipientCommitmentBytes));
  const receipt = await tx.wait();
  if (!receipt || receipt.status !== 1) throw new Error('Lock failed');
  const lockTxid = tx.hash;
  log(`  lock tx = ${sourceTx(lockTxid)}`);
  const logIndex = receipt.logs.findIndex((l: { address: string; topics: readonly string[] }) =>
    toEvmAddressHex(l.address) === evm.lockEvmHex && l.topics[0]?.toLowerCase() === '0x' + LOCK_EVENT_TOPIC0,
  );
  if (logIndex < 0) throw new Error('Lock event not found in transaction logs');
  const nonce = BigInt(receipt.logs[logIndex].topics[1]);
  log(`  block = ${receipt.blockNumber}, logIndex = ${logIndex}, nonce = ${nonce}`);

  state.intent = {
    tokenIdHex: toHex(tokenId.bytes),
    saltHex: toHex(saltBytes),
    recipientCommitmentHex: toHex(recipientCommitmentBytes),
    recipientPrivKeyHex: toHex(recipientPriv),
    amount: env.amount.toString(),
  };
  state.lock = { txid: lockTxid, blockNumber: receipt.blockNumber, logIndex, nonce: nonce.toString() };
  saveState(state);
  log('\n✔ lock complete. The USDC is locked and bound to this exact token + recipient.');
}

// ---------------------------------------------------------------------------
// wait (OPTIONAL): watch source finality accrue. Not on the critical path —
// the minter does not wait, and `verify` already retries until finality. This
// is a read-only observation helper (no EVM key needed).
// ---------------------------------------------------------------------------
async function wait(state: DemoState): Promise<void> {
  const lk = requireState(state, 'lock', 'lock');
  const evm = requireState(state, 'evm', 'attach');
  const provider = new JsonRpcProvider(evm.rpcUrl);
  log(`Watching confirmations on EVM (lock in block ${lk.blockNumber}; target ${env.confirmations})...`);
  for (;;) {
    const tip = await provider.getBlockNumber();
    const confs = tip - lk.blockNumber;
    log(`  tip ${tip}  (${confs}/${env.confirmations} confirmations)`);
    if (confs >= env.confirmations) {
      break;
    }
    await new Promise((r) => setTimeout(r, 6000));
  }
  log('\n✔ source final. Independent verifiers will now accept the token.');
}

// ---------------------------------------------------------------------------
// 4. mint (Unicity)
// ---------------------------------------------------------------------------
async function mint(state: DemoState): Promise<void> {
  const evm = requireState(state, 'evm', 'attach');
  const intent = requireState(state, 'intent', 'lock');
  const lk = requireState(state, 'lock', 'lock');

  // The minter trusts its own lock: it requires only that the lock tx is in a
  // block (MINT_CONFIRMATIONS, default 0), not full source finality. Independent
  // receivers enforce the real K threshold later (see `verify`).
  const plugin = bridgePlugin(state, env.mintConfirmations);
  const mintJustificationVerifier = new MintJustificationVerifierService();
  mintJustificationVerifier.register(plugin.verifier); // dispatched by CBOR tag 1330002

  const networkId = NetworkId.fromId(env.networkId);
  const salt = TokenSalt.fromBytes(fromHex(intent.saltHex));
  const recipientSigning = new SigningService(fromHex(intent.recipientPrivKeyHex));
  const recipientPredicate = SignaturePredicate.fromSigningService(recipientSigning);
  const amount = BigInt(intent.amount);

  // Bridge token value data (the value the verifier cross-checks against the lock):
  // the wallet's value format (SpherePaymentData, tag 39050); see src/value.ts.
  const valueData = encodeBridgePaymentData(plugin.resolvedConfig.coinId, amount);
  const tokenType = new TokenType(plugin.resolvedConfig.tokenType);

  // Mint reason = self-contained reference to the real Sepolia lock.
  const justification = new BridgeLockJustification({
    chainId: evm.chainId,
    lockContract: fromHex(evm.lockEvmHex),
    assetContract: fromHex(evm.assetEvmHex),
    txid: fromHex(lk.txid),
    logIndex: lk.logIndex,
    amount,
    nonce: BigInt(lk.nonce),
  }).toCBOR();

  const mintTransaction = await MintTransaction.create(networkId, recipientPredicate, {
    data: valueData,
    tokenType,
    salt,
    justification,
  });

  log(`Submitting mint commitment to ${env.aggregatorUrl} ...`);
  const client = unicityClient();
  const certificationData = await CertificationData.fromMintTransaction(mintTransaction);
  await client.submitCertificationRequest(certificationData);

  const tb = await trustBase();
  const v = verificationStack(tb, mintJustificationVerifier);
  log('Waiting for inclusion proof + checking the lock is in a block on Sepolia...');
  const certified = await mintTransaction.toCertifiedTransaction(
    tb,
    v.predicateVerifier,
    v.unicityCertificateVerifier,
    await waitInclusionProof(client, tb, v.predicateVerifier, v.unicityCertificateVerifier, mintTransaction),
  );
  // Token.mint runs token.verify(...) which invokes the bridge plugin. At
  // MINT_CONFIRMATIONS=0 it confirms the lock exists, succeeded, and binds this
  // exact token+recipient — without waiting for finality (the minter self-trusts).
  const token = await Token.mint(certified, v.context);

  state.mint = {
    networkId: env.networkId,
    aggregatorUrl: env.aggregatorUrl,
    tokenTypeHex: plugin.tokenTypeHex,
    coinIdHex: plugin.coinIdHex,
    ownerPrivKeyHex: intent.recipientPrivKeyHex,
    tokenCborHex: toHex(token.toCBOR()),
  };
  saveState(state);

  log('\n✔ mint complete. A real Unicity token now encapsulates the bridged USDC.');
  log(`  tokenId  = ${intent.tokenIdHex}`);
  log(`  value    = ${decodeBridgePaymentData(valueData, plugin.resolvedConfig.coinId)} (coinId ${plugin.coinIdHex})`);
  log(`  token    = ${toHex(token.toCBOR()).slice(0, 64)}... (${toHex(token.toCBOR()).length / 2} bytes)`);
}

// ---------------------------------------------------------------------------
// 5. transfer (Unicity, owner -> new owner)
// ---------------------------------------------------------------------------
async function transfer(state: DemoState): Promise<void> {
  const m = requireState(state, 'mint', 'mint');
  // token.transfer only checks the transfer proof — it does not re-run the mint
  // justification — so the self-trusting owner needs no EVM finality here.
  const tb = await trustBase();
  const v = verificationStack(tb);
  const client = unicityClient();

  const token = await Token.fromCBOR(fromHex(m.tokenCborHex));
  const ownerSigning = new SigningService(fromHex(m.ownerPrivKeyHex));

  // New recipient.
  const newPriv = SigningService.generatePrivateKey();
  const newPredicate = SignaturePredicate.fromSigningService(new SigningService(newPriv));
  const recipient = EncodedPredicate.fromPredicate(newPredicate);

  log('Building transfer to a new Unicity owner...');
  const transferTransaction = await TransferTransaction.create(token, recipient, StateMask.generate());
  const certificationData = await CertificationData.fromTransaction(
    transferTransaction,
    await SignaturePredicateUnlockScript.create(transferTransaction, ownerSigning),
  );
  const response = await client.submitCertificationRequest(certificationData);
  if (response.status !== String(CertificationStatus.SUCCESS)) {
    throw new Error(`Transfer certification failed: ${response.status}`);
  }

  log('Waiting for inclusion proof...');
  const transferred = await token.transfer(
    await transferTransaction.toCertifiedTransaction(
      tb,
      v.predicateVerifier,
      v.unicityCertificateVerifier,
      await waitInclusionProof(client, tb, v.predicateVerifier, v.unicityCertificateVerifier, transferTransaction),
    ),
    v.context,
  );

  state.transfer = { recipientPrivKeyHex: toHex(newPriv), tokenCborHex: toHex(transferred.toCBOR()) };
  saveState(state);
  log('\n✔ transfer complete. Token handed to a new owner over the aggregator.');
  log(`  new token = ${toHex(transferred.toCBOR()).slice(0, 64)}... (${toHex(transferred.toCBOR()).length / 2} bytes)`);
}

// ---------------------------------------------------------------------------
// 6. verify (receiver re-checks everything, incl. the EVM lock)
// ---------------------------------------------------------------------------
async function verify(state: DemoState): Promise<number> {
  const tr = requireState(state, 'transfer', 'transfer');
  // An independent receiver enforces the real finality threshold (K = CONFIRMATIONS).
  const plugin = bridgePlugin(state, env.confirmations);
  const mintJustificationVerifier = new MintJustificationVerifierService();
  mintJustificationVerifier.register(plugin.verifier);
  const tb = await trustBase();
  const v = verificationStack(tb, mintJustificationVerifier);
  const token = await Token.fromCBOR(fromHex(tr.tokenCborHex));

  log(`Receiver verifies from scratch (requires ${env.confirmations} confirmations on EVM)...`);
  const deadline = Date.now() + env.verifyTimeoutMs;
  for (let attempt = 1; ; attempt++) {
    // Re-running token.verify re-queries the live Sepolia node, so confirmations
    // grow between attempts until source finality is reached.
    const result = await token.verify(v.context);
    if (result.status === VerificationStatus.OK) {
      const value = decodeBridgePaymentData(token.genesis?.data ?? null, plugin.resolvedConfig.coinId);
      log('\n  ownership + history (Unicity)   : OK');
      log('  mint reason (re-checked vs Sepolia): OK');
      log('\n✔ RECEIVED TOKEN VERIFIED.');
      log(`  The token is genuinely backed by ${value} locked USDC on Ethereum Sepolia,`);
      log('  bound to this token id, and now owned by the receiver — no trusted bridge operator.');
      return 0;
    }

    // Distinguish "not final yet" (transient — retry) from a real rejection (fatal).
    const pending = findResult(result, (m) => /awaiting source finality|insufficient confirmations/i.test(m));
    if (!pending) {
      log(`\n✘ verification FAILED: ${result.status}`);
      const reason = findResult(result, (m) => m.length > 0);
      if (reason) {
        log(`  reason: ${reason.message}`);
      }
      log('\n  This is a genuine rejection (not a finality delay) — the token does');
      log('  not back its claimed lock. Full trace:\n');
      log(result.toString());
      return 1;
    }

    if (Date.now() >= deadline) {
      log(`\n✘ Timed out after ${Math.round(env.verifyTimeoutMs / 1000)}s still awaiting source finality.`);
      log(`  ${pending.message}`);
      log('  The lock is valid but not yet final. Re-run `npm run e2e verify` later,');
      log('  or lower the threshold with CONFIRMATIONS=<n> (a receiver-side trust choice).');
      return 2;
    }
    log(`  [attempt ${attempt}] ${pending.message}`);
    log(`            not final yet — retrying in ${Math.round(env.verifyRetryMs / 1000)}s ...`);
    await new Promise((r) => setTimeout(r, env.verifyRetryMs));
  }
}

// ---------------------------------------------------------------------------
// dispatch
// ---------------------------------------------------------------------------
function summary(state: DemoState): void {
  log('Demo state:');
  log(`  vault attached : ${state.evm ? 'yes (0x' + state.evm.lockEvmHex + ')' : 'no'}`);
  log(`  locked        : ${state.lock ? 'yes (' + state.lock.txid + ')' : 'no'}`);
  log(`  minted        : ${state.mint ? 'yes' : 'no'}`);
  log(`  transferred   : ${state.transfer ? 'yes' : 'no'}`);
}

async function main(): Promise<void> {
  const cmd = process.argv[2] ?? 'status';
  const state = loadState();
  let code = 0;
  switch (cmd) {
    case 'attach':
      await attach(state);
      break;
    case 'lock':
      await lock(state);
      break;
    case 'wait':
      await wait(state);
      break;
    case 'mint':
      await mint(state);
      break;
    case 'transfer':
      await transfer(state);
      break;
    case 'verify':
      code = await verify(state);
      break;
    case 'status':
      summary(state);
      break;
    default:
      log(`Unknown command: ${cmd}`);
      log('Commands: attach | lock | mint | transfer | verify | status   (wait = optional finality watcher)');
      log('  attach = set ETH_VAULT and ETH_ASSET');
      code = 2;
  }
  process.exit(code);
}

void main().catch((e) => {
  console.error('\n✘ Error:', e instanceof Error ? e.message : e);
  process.exit(1);
});
