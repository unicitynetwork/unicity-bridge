# 09 — Ethereum Sepolia deployment

Tron support was removed; the last state is tag `pre-tron-removal`.

This records the earlier Sepolia USDC deployment. Follow the
[EVM deployment and release checks](../OPERATIONS.md#9-procedures) for protocol 5.

## The asset: USDC

Tether issues no Sepolia token; the "USDT" contracts on Sepolia explorers are
third-party deployments. Circle issues USDC on Sepolia at
`0x1c7D4B196Cb0C7B01d743Fbc6116a902379C7238` (name and symbol `USDC`, 6
decimals, FiatToken version 2 with the blocklist, read on chain 2026-09-23),
and its faucet at faucet.circle.com pays 20 USDC per address every two hours.
Because the blocklist can make a recipient's transfer revert, the vault is
deployed in pull-payment mode (`ETH_PULL_PAYMENTS=1`); recipients claim
with `withdraw()`. The mainnet asset is a separate decision: Ethereum has both
Tether's USDT and Circle's USDC natively, and the vault takes either.

## Why Ethereum

The EVM bounds execution by gas only. The vault is plain Solidity, compiled and
unit-tested under Hardhat's EVM since the start, and Succinct deploys the same
SP1 v6.1.0 Groth16 verifier behind a gateway on Ethereum, Sepolia, Arbitrum One,
Base, Optimism and BNB Chain. So the vault deploys unchanged, with the gateway
as its `IProofVerifier`.

## Check 1 — the published proof verifies on Sepolia (2026-09-23)

`node scripts/verify-onchain-eth.js` (from `contracts/evm`) calls
`verifyProof(vkey, publicValues, proofBytes)` with
`protocol/vectors/proof/b1-groth16.json` as a free `eth_call`:

| Target on Sepolia | Result | Gas | Round trip |
|---|---|---:|---:|
| SP1 gateway `0x397A5f7f3dBd538f23DE225B51f532c34448dA9B` | verified | 267,443 | 104 ms |
| v6.1.0 verifier `0xb69f2584CBcFf99a58C4e7002E8b89Af54a6f4e2` | verified | 256,710 | 69 ms |

A flipped proof byte and a flipped public-values byte are both rejected on both
targets. The round trip includes the network; Sepolia's block gas limit is 60M
and there is no separate CPU time bound.

Addresses come from `sp1-contracts/contracts/deployments/11155111.json`. The
gateway routes on the first four bytes of the proof (`0x4388a21c` for v6.1.0),
so a proof from the v6.3.1 prover takes the same route.

## Check 2 — full procedure rehearsed on a local Hardhat node (2026-09-23)

`scripts/deploy-eth.js` was run against `npx hardhat node` with the
vendored verifier standing in for the gateway (chain 31337, Hardhat account 0):

| Step | Gas | Note |
|---|---:|---|
| `verifier` (vendored SP1Verifier, rehearsal only) | 1,543,132 | Sepolia uses the gateway instead |
| `mock-asset` (MockERC20, 6 decimals, open mint) | 479,716 | rehearsal only; Sepolia uses Circle's USDC |
| `vault <asset> <vkey>` | 1,470,460 |  |
| `allow-trust-base <vault> <hash>` | 47,825 | testnet2 hash `0x72a67260…` |
| `lock-smoke`: approve | 44,123 | |
| `lock-smoke`: lock | 126,692 |  |

`freeze <vault>` printed the deployment record and
`bridge-return-host emit-config` reproduced its `config_hash`, `token_type` and
`coin_id` byte for byte.

`fulfill-probe` calls `fulfillBatch` with the published bundle as a free call.
Against a vault whose `VKEY` is the current guest key it reverts inside the
verifier, because the bundle was proven for another key. Against a rehearsal
vault deployed with the bundle's own key it reverts with `vault: bad config`:
the proof verified inside `fulfillBatch` and the next check, the config hash,
stopped it, as it must for a bundle proven for another vault.

## Procedure

From `contracts/evm`, after `npm run build`. The repo-root `.env` holds the
`ETH_*` variables listed in `.env.example`; `process.env` overrides it.

1. `node scripts/verify-onchain-eth.js` must print two `VERIFIED` lines.
2. Request 20 USDC for the deployer at faucet.circle.com (`ETH_ASSET` is
   Circle's contract).
3. `node scripts/deploy-eth.js vault $ETH_ASSET <vkey>` with the vkey
   from `sp1-vkey.json` (the key of the guest the service proves with). Put the address in `ETH_VAULT`.
4. `node scripts/deploy-eth.js allow-trust-base <vault> $(bridge-return-host emit-trust-base-hash bft-trustbase.testnet2.json)`.
5. `node scripts/deploy-eth.js lock-smoke <vault> $ETH_ASSET` for one
   Lock event and a stored `lockDigest`; it approves and locks 1 USDC the
   deployer already holds.
6. `node scripts/deploy-eth.js freeze <vault> > deployments/sepolia/sepolia-usdc.json`,
   then feed its `config` fields to `bridge-return-host emit-config` and check
   `config_hash` matches the on-chain `CONFIG_HASH`.

The deployer key was generated on 2026-09-23 into the gitignored `.env`
(`ETH_SK`); its address is `0x2B00d708fc777F174A248B9bE01c8E8379d69Caf`.
It was the vault admin until 2026-10-01 and remains the relayer's gas account.
The steps above need roughly 1.8M gas, so 0.05 Sepolia ETH covers them with
room for a settlement.

## What is unchanged and what is not

Unchanged: `UnicityBridgeVault.sol`, `BridgeEncoding.sol`, the guest program
and its key, the trust base, the protocol vectors. The token transfer helpers
already require only no-revert, which covers Ethereum USDT's void return; the
explicit gas stipend on the transfer call is harmless on the EVM.

## The return service on an Ethereum-family chain

`test/relayer-eth.test.js` runs the relayer against the vault bytecode on the
in-process network: a mocked-proof batch settles, the log reproduces it, a
second batch on the consumed root is refused with `vault: stale root`, and the
simulation names a leaf whose payout exceeds the balance. Against the live
vault on 2026-09-23, `events` reported no batches and root zero, `scan`
reported synced, and `simulate` rejected an oversize leaf with USDC's
`ERC20: transfer amount exceeds balance`.

## First real settlement on Ethereum (2026-09-23)

A token bridged in from the wallet with MetaMask (lock nonce 2) was burned in
the wallet, proven on the 32 GB PC and settled on Sepolia by the Ethereum
relayer, all from the service's normal loop. The first proof attempt died at
the Groth16 wrap: the kernel inside the PC's Docker machine killed the service
at 23 GB resident in a 24 GB machine (the return reads "Proof interrupted by
a service restart"; `docker events` shows `die:137`; the machine's `dmesg` the
`oom-kill`). With `GOMEMLIMIT=14GiB` and `GOGC=50` for the in-process Go
prover the third attempt proved in about ten minutes.

| Item | Value |
|---|---|
| return | `0x20b73cba…`, nullifier `0xd1659f62…`, 1 USDC |
| batch | one burn, root `0x0` to `0xb3303c16…` |
| proof | attempt 3, started 13:50:56 UTC, proven 14:01:13 UTC |
| settlement | `0xc5a9665b2079393df56dd18360a956f3323e060997ae6b154f532873c542f7ba`, block 11765333, 324,439 gas |
| payout | credited to the destination (pull mode); `withdraw` collected it, `deploy-eth.js withdraw` |

Since then the wallet collects such a credit itself: a settled return on a
pull-payment vault shows "Collect n USDC" with what the vault owes the
destination (`owedTo` in the plugin), and MetaMask signs the `withdraw`
(`withdrawCall`) from the destination's account; the row then links the
collecting transaction.

The whole return took 25 minutes from burn to settlement, 12 of them lost to
the killed first attempt.

## The wallet meanwhile

A bridged token is only as good as its lock's finality: any receiver
re-verifies the lock and rejects a token short of the manifest's
confirmations, and a rejected delivery is never retried. The first Sepolia
bridge-in was sent on to another wallet minutes after the lock and hit this.
Two changes: the Sepolia manifest asks for 12 confirmations (about two and a
half minutes) instead of two epochs, since nothing of value rides on the
testnet; and the wallet holds a settling token back. The plugin reports the
lock's finality (`lockFinality`, from the family's block time), the wallet
module places a hold with the minutes left, the token row shows "Settling" in
place of Send, and an amount send of a coin with a held token is refused.
A source chain that cannot be read holds the token as well.

## Live deployment (2026-09-23, v2)

| Item | Sepolia |
|---|---|
| `UnicityBridgeVault` | `0x9C2BF4Ed5b85130fFD14BE8FA65c60F299Fc9a2E` |
| deploy tx, block | `0x32567ca425a698218de02907096f8f699ac39ad9ed36a4e882bcc238b93a12f2`, 11764672 |
| deploy gas | 1,470,460 |
| verifier | SP1 gateway `0x397A5f7f3dBd538f23DE225B51f532c34448dA9B` (v6.1.0 behind it: `0xb69f2584CBcFf99a58C4e7002E8b89Af54a6f4e2`) |
| asset | Circle USDC `0x1c7D4B196Cb0C7B01d743Fbc6116a902379C7238`, pull payments |
| vkey | `0x0039a5424014e57caf45d3451053e6c014547837ae09c9eb724aa569389b90d5` |
| `CONFIG_HASH` | `0x4058e87dff330d9c6925af755e0732dbc80be85643fdce46c8315eae51c9f7e8` |
| token type | `0x2ccbf3157add2b9a2dcc10e772abf5cf328e2723f9f290a9d2b6c4a42a132d6c` |
| coin id | `0xeae954053183b9d1836d6b5c892867014bcc1571fcc6813f5b56b16a78d0497f` |
| trust base allowed | `0x72a67260…` in tx `0x533f90406fb1015764d3edaddfafe91e2956455f3d0e344f929f3fffc27f794c`, 47,825 gas |
| admin | `0xa67ec71Aac7E51c693b42Ee26e97d070c321e85b` since 2026-10-01, tx `0x63955a7a828c7db5feafdbe5bf5cccff321972ab118dff9220e6d9564265b28c`, block 11821797, 28,448 gas; the deployer before that |

`bridge-return-host emit-config` reproduces the on-chain `CONFIG_HASH`, token
type, coin id and domain tag from the frozen fields.

The free `fulfill-probe` against the live vault reverts with `ProofInvalid()`:
the call went from the vault through the gateway to the v6.1.0 verifier, which
rejected the published bundle because it was proven for another key. That is
the expected outcome and shows the settlement path reaches the verifier with no
time limit in the way.

Lock smoke with 1 USDC from the Circle faucet:

| Step | Tx | Gas |
|---|---|---:|
| approve | `0xb0a9b66cc225ab9a1868f10e500b96e2c1f44aace40c3e3f4c8eee698ae8893a` | 55,437 |
| lock, nonce 0 | `0x9dd8fd6344b15ecc0161279923dcbc57933f1ea549eef995d7bbd08b5504982c` | 139,668 |

`lockDigest[0]` is `0xfcce28c867c8ff4ba609c8c858fbf4115c4d1384cc1ffb8d6cd00bc377afe1ad`
and the vault holds 1 USDC. USDC's `transferFrom` costs more than the mock's,
hence the higher lock gas than in the rehearsal. The deployer keeps about
0.046 Sepolia ETH and 18 USDC.
