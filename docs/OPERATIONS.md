# Operating the bridge

For whoever runs the return path in production. How it works is in
`docs/spec/ZK_BACK3.md` and the yellowpaper appendix; this is what to run,
what to decide, what to watch, and what to do when it breaks. The deployment
procedure covers protocol 5 on EVM. The Nile and earlier Sepolia observations
refer to their original deployments.

## 1. What runs where

| Piece | Runs | Holds | Trust |
|---|---|---|---|
| Vault (`UnicityBridgeVault`) | the EVM source chain | the locked asset, the lock digests, the nullifier accumulator root, the allow-listed validator sets | the contract code plus one admin key (§3) |
| Wallet (Sphere with the bridge module and the asset plugin) | the user's browser | the recovery records for deposits and burns, including the burned blobs (§6) | the user |
| Return service (`bridge-return-service`) | a container you operate | the journal of accepted burns, batches and proofs on the `return-data` volume | none: it can only sequence and prove |
| Unicity aggregator and validators | the Unicity network | certificates for every token transition | the validator set the vault allow-lists |

Outside dependencies at run time: an EVM RPC for locks, logs,
receipts and settlement; the Unicity gateway for certificates; Succinct's
public artifact bucket, once, for the Groth16 proving key (§5).

Nobody in this list can move locked funds except through a valid proof. The
prover is untrusted: anyone may run one, and a wrong proof fails on chain.

## 2. What to provision

- **Service host.** Proving is single-worker and its memory grows with the
  burn's execution length. The 921k-cycle fixture peaked at about 14 GB
  (`docs/dev-plan/04-deployment.md`); a live 10 USDT burn measured at
  3,393,715 cycles (`bridge-return-host sp1-execute`) exceeded 14.6 GB of RAM
  plus 4 GB of swap inside Docker on a 16 GB Mac and was killed every time,
  and a live Sepolia USDC burn peaks at about 26 GiB. Each proof runs in a
  child process (`BRIDGE_RETURN_PROVE_CMD`), so that memory goes back to the
  OS when the proof ends and the service itself stays small between proofs:
  size the memory limit for one proof's peak plus the service, not for two.
  Plan 32 GB or more for live tokens, and expect a proof to take longer than
  the fixture's hour. Precheck alone needs a fraction of that. 8 GB of disk
  for the artifacts and bundles.
- **Shared memory.** SP1's executor shares the guest's memory and its trace
  ring with the prover through `/dev/shm`: an 8-burn batch uses about
  188 MiB there, and Docker gives a container 64 MB unless told otherwise.
  `docker-compose.yml` sets `shm_size` to 8 GB (`BRIDGE_RETURN_SHM_SIZE`); give
  a container started some other way at least 2 GB. Its pages count against
  the container's memory, so it is a ceiling, not a reservation.
- **Network.** Outbound HTTPS to the EVM RPC, the Unicity gateway and the
  artifact bucket. Inbound HTTPS from wallets on the service port (8787 in the
  container). The service speaks plain HTTP; put TLS in front of it.
  Compose publishes host port 8787 on all interfaces by default. Bind the
  published port to `127.0.0.1:8787:8787` for local use, or put it behind a
  proxy with request rate limits when making it available externally.
- **Settlement account.** A source-chain account with enough native currency
  for gas. One settlement costs about 287,000 energy on Tron (verify plus
  transfer); price it with `docs/dev-plan/05-cost-analysis.md`.
- **The wallet.** Sphere posts each deployment's burns to the service named in
  its deployment config. Update the wallet to use the verified protocol 5 vault
  and its return service before opening bridge-in. For its Sepolia USDC setup:
  - Sphere's containers read `BRIDGE_RETURN_SERVICE_URL_SEPOLIA_USDC` from the
    task definition (unicity-sphere/sphere-infra, `aws/sphere-site/`);
  - Pages previews and local builds read
    `VITE_BRIDGE_RETURN_SERVICE_URL_SEPOLIA_USDC`;
  - the container adds the service's origin to its CSP `connect-src`.

  Set the service URL once the settlement account is funded.

## 3. Keys

| Key | Where | Can | Cannot |
|---|---|---|---|
| Vault admin | whoever deployed the vault (on Nile: the demo account) | allow-list or remove a validator-set hash; hand the role over | change the verifying key, the config, the asset; move funds |
| Settlement account (`TRON_SK`) | the service host | submit settlement transactions and pay their gas | anything else; settlement is permissionless, so this key holds no authority |
| Unicity gateway key (`UNICITY_API_KEY`) | the service host, optional | authenticate certificate fetches | anything else |
| Wallet aggregator key | the user's wallet | mint and transfer on the user's behalf | anything on the source chain |

**The admin key is the one to protect.** Allow-listing a validator set it
controls would let its holder forge burns. The yellowpaper requires this to be
time-locked; the deployed contract applies changes immediately. For real
value, hold it in a multi-signature or hardware setup and treat
`setTrustBaseAllowed` as a governance action, or add the time-lock to the
contract and redeploy.

Users' deposit keys are their own; the bridge never holds them.

## 4. Configuration

Record each protocol 5 EVM deployment in its own manifest under
`deployments/` and use the same vault and config across the wallet, service
and chain. Follow the [deployment and release checks](#9-procedures) before
enabling bridge-in. The checked-in Nile and earlier Sepolia manifests
describe their historical vaults.

| Value | Wallet | Service | Vault |
|---|---|---|---|
| config hash | manifest, checked at load | derived from the manifest and checked against the live vault in Groth16 mode | `CONFIG_HASH`, immutable |
| verifying key | manifest | derived from `SP1_GUEST_ELF` and checked against the live vault and any manifest key in Groth16 mode | `VKEY`, immutable |
| validator-set hash | from the SDK's trust base | `TRUST_BASE_PATH`, hashed at start | `trustBaseAllowed[hash]`, admin-set |
| vault address | manifest | deployment file, `ETH_VAULT` for the EVM relayer | itself |

Service environment (defaults from `prover/docker/entrypoint.sh`):

| Variable | Default | Meaning |
|---|---|---|
| `BRIDGE_RETURN_PROVE_MODE` | `precheck_only` | `sp1_groth16` for real proofs |
| `BRIDGE_DEPLOYMENT_CONFIG` | required by the entrypoint | the protocol 5 manifest. Compose sets it under `/app/deployments/` from required `BRIDGE_DEPLOYMENT`, which must name your fresh deployment. |
| `TRUST_BASE_PATH` | `/app/bft-trustbase.testnet2.json` | validator set the burns must verify under |
| `UNICITY_GATEWAY`, `UNICITY_API_KEY` | testnet2 gateway, none | certificate source |
| `BRIDGE_JUSTIFICATION_TAG` | `1330002` | the mint-reason tag of the bridged asset |
| `BRIDGE_RETURN_STATE_DIR` | required | a dedicated journal directory for this deployment on the `return-data` volume, e.g. `/data/sepolia-usdc-proto5` |
| `BRIDGE_RETURN_MAX_BATCH_SIZE`, `BRIDGE_RETURN_MAX_BATCH_BYTES` | `8`, `8388608` | most burns, and most summed input bytes, in one proof |
| `BRIDGE_RETURN_IDLE_WAIT_SECS` | `0` | collection window before the first proof when the service is idle |
| `BRIDGE_RETURN_COMMAND_TIMEOUT_SECS` | `600` | service timeout for the relayer commands. An identity timeout fails Groth16 startup. An events timeout is retried during batch sync. The EVM relayer's `settle` stops waiting for the receipt 30 s before the timeout and reports the transaction as unconfirmed (§5). |
| `BRIDGE_RETURN_VKEY_CMD` | `bridge-return-host sp1-vkey` (the image sets its full path) | the command that prints the guest's verifying key at start, in a child process like the proofs, so the service itself loads no SP1 code |
| `BRIDGE_RETURN_PROVE_CMD`, `BRIDGE_RETURN_PROVE_TIMEOUT_SECS` | `bridge-return-host sp1-groth16-files` (the image sets its full path), `7200` | the command that proves one batch in a child process, given the ELF, wire, proof and info paths; a proof that runs longer is killed and counts as a failed attempt, so set the limit well above the slowest proof the host makes (a full batch on a slow host can pass two hours), or `0` for no limit. The child leads its own process group: a timeout, a failed attempt and an abandoned proof (§5, Stopping) kill all of it, so a restart never proves next to an orphan. Before each proof, and after a failed one, the service removes the SP1 files in `/dev/shm` that no process has open or mapped, which a killed prover leaves behind; when it cannot inspect a live process that could hold one (a process of its own user that is not dumpable, such as an `sshd` session on a shared host, never inside the container), it removes nothing and logs why. `bridge-return-host` exits with status 70 when SP1 fails a task the proof needs, instead of waiting for the timeout: SP1 logs the failure but never reports it to the caller |
| `BRIDGE_RETURN_DRAIN_TIMEOUT_SECS` | `0` (`2640` in `docker-compose.yml`) | the most a drain waits for the batch in flight before it abandons the proof (§5, Stopping); `0` waits however long the batch takes. Keep it below the container's stop grace period, so the service abandons the proof itself, which costs no attempt, before Docker kills it, which costs one |
| `BRIDGE_RETURN_RETRY_BASE_SECS`, `BRIDGE_RETURN_MAX_ATTEMPTS`, `BRIDGE_RETURN_MAX_REBASES` | `60`, `5`, `3` | retry backoff, attempts before a return is parked, rebases before a batch fails |
| `BRIDGE_RETURN_FEE_AMOUNT`, `BRIDGE_RETURN_FEE_FLOOR`, `BRIDGE_RETURN_FEE_RECIPIENT`, `BRIDGE_RETURN_FEE_WINDOW_SECS` | `0`, the amount, none, `86400` | the fee quoted to wallets, in the asset's smallest unit; the least a burn must pay to be accepted; the source-chain account that receives it; the time the service wants between accepting a burn and the burn's fee deadline |
| `SP1_GUEST_ELF` | `/app/sp1/bridge-return-sp1-guest` | the program whose derived key is checked at Groth16 startup |
| `BRIDGE_RETURN_PROOF_DIR` | `/data/proofs` | proof bundles |
| `ETH_SK`, `ETH_VAULT`, `ETH_RPC_URL` | none, none, Sepolia public RPC | settlement signer, deployed vault address and primary RPC |
| `ETH_VAULT_DEPLOY_BLOCK`, `ETH_SETTLE_CONFIRMATIONS` | `0`, `12` | set the first to the actual deployment block. The second determines the confirmation cutoff. |
| `ETH_CONFIRM_RPC_URL` | none | independent second RPC for releases the service did not see settle. The standard image configures `BRIDGE_RETURN_CONFIRM_CMD`, which needs this endpoint at startup. |
| `BRIDGE_RETURN_VAULT_CMD`, `BRIDGE_RETURN_EVENTS_CMD` | `relayer-eth.js identity`, `relayer-eth.js events` for standard EVM launches | required for Groth16. See the [watcher contract](../prover/crates/service/README.md#evm-watcher-contract). |
| `BRIDGE_RETURN_SUBMIT_CMD`, `BRIDGE_RETURN_SIMULATE_CMD`, `BRIDGE_RETURN_CONFIRM_CMD`, `BRIDGE_RETURN_RECEIPT_CMD` | the Node relayer | settlement, pre-simulation, release confirmation and receipt lookup. Simulation is required in both modes. Startup probes configured confirmation and receipt commands with empty requests. |
| `BRIDGE_RETURN_MAX_PENDING` | `1000` | most returns held unfinished; beyond it a new burn is refused with `queue_full` (HTTP 503, recoverable) |
| `BRIDGE_RETURN_BIND` | `0.0.0.0:8787` | listen address |
| `SP1_WORKER_NUM_*` | `1` | worker counts configured by the standard image. Size the host for the workload's measured peak. |

## 5. Running the service

From the repository root, configure the EVM vault and RPC settings in `.env`
and set `BRIDGE_DEPLOYMENT` to the protocol 5 manifest path relative to
`deployments/` and `BRIDGE_RETURN_STATE_DIR` to a new directory under `/data`
named for that deployment. Both settings are required. The service records its
protocol version, config hash and proving mode in `bridge-state-version` before
opening the journal. An unmarked directory containing state or a marker for
another version, deployment or proving mode is refused. Use a fresh directory
for a mode switch or an older marker. The service holds an exclusive lock on
`bridge-state.lock` while using the directory. Keep the lock file in place and the
old directory for the old service.
Set `BRIDGE_RETURN_PROVE_MODE` to the intended mode.

```sh
docker compose up -d return-service
docker logs -f bridge-return-service
curl localhost:8787/health
```

Use `precheck_only` to verify and batch test burns without generating Groth16
proofs. Use a separate state directory or volume when switching to
`sp1_groth16`, since precheck batches can reach `proven` with an empty proof.
The [service setup](../prover/crates/service/README.md#install--prerequisites)
lists the settings for both modes. The first Groth16 proof
downloads the Groth16 circuit and proving key, about 5.9 GB, into the
`sp1-artifacts` volume; keep the volume across restarts or every restart pays
the download. Never set `SP1_CIRCUIT_MODE=dev`: it selects a private artifact
bucket and a key the vault does not accept.

**Stopping.** The image runs the service under Tini, which reaps orphaned
children and forwards stop signals to the service. SIGTERM drains the service;
`docker stop`, `docker compose down` and the recreate in `docker compose up -d`
all send it. The batch in
flight runs to its end, settled or failed. No other batch starts, and the process
exits 0 once nothing is in flight, at once when nothing was. Until then it keeps
answering: `/health` shows `draining: true`, and `POST /returns` keeps accepting
burns for the next start. A second SIGTERM, a SIGINT (Ctrl-C) or
`BRIDGE_RETURN_DRAIN_TIMEOUT_SECS` abandons the proof instead. Its batch goes
back to the head of the queue and is proven again at the next start, at no
attempt to its members; only a crash, an OOM kill or a SIGKILL costs one. Docker
sends SIGKILL ten seconds after SIGTERM unless told otherwise, so
`docker-compose.yml` gives the service a 45-minute `stop_grace_period` and a
44-minute drain timeout. Change the two together, and size them for the
slowest proof plus its settlement. To stop at once while a stop is waiting on
a drain, `docker kill -s TERM bridge-return-service` abandons the proof.

Proofs run one at a time. When the prover is free, the next batch is
everything pending, oldest first, up to `BRIDGE_RETURN_MAX_BATCH_SIZE` burns
that share one validator set and trace to distinct deposits. Burns that arrive
during a proof form the next batch, so a return waits at most two proof times.
`BRIDGE_RETURN_IDLE_WAIT_SECS` adds a collection window before the first proof
when the service is idle; the default is none. Raise the batch size only after
measuring the energy of the largest batch on the target chain
(`docs/dev-plan/05-cost-analysis.md`).

Before proving, the service checks the event snapshot's vault identity and
rebuilds the accumulator through that snapshot's confirmed cutoff. The rebuilt
root must match the vault's root at the same block for `/accumulator` to report
`synced: true` in a live deployment. A proof built on a stale root is rejected
by the vault with `vault: stale root`, so the service rebases and proves again (§8).
Concurrent `/accumulator` reads share one refresh and reuse its result for
three seconds. At most 64 outstanding accumulator requests are admitted;
additional requests receive HTTP 503 with `Retry-After: 3`. Batch
synchronization always reads the watcher independently. Watcher commands run
in their own process groups; on timeout the service kills the group and bounds
cleanup before publishing the failure.

The standard EVM launcher uses `contracts/tron/scripts/relayer-eth.js`.
It reads vault identity at startup via `BRIDGE_RETURN_VAULT_CMD` and full
snapshots via `BRIDGE_RETURN_EVENTS_CMD`. Settlement goes through
`BRIDGE_RETURN_SUBMIT_CMD`, with the bundle on stdin. The relayer uses
`ETH_RPC_URL`, `ETH_VAULT` and `ETH_VAULT_DEPLOY_BLOCK` for the scan and
`ETH_SK` to sign settlements.

The chain log comes from one RPC, so a release in it that the service did not
submit itself (someone else submitted the public bundle first, or the relayer
lost track of its own transaction) does not settle a return on its own say.
`BRIDGE_RETURN_CONFIRM_CMD` checks the transaction the log names through
`ETH_CONFIRM_RPC_URL`. It must have succeeded, reached
`ETH_SETTLE_CONFIRMATIONS` and carried the vault's
`Released` event for the nullifier. Only then is the return `settled`, with that
transaction as its `settleTxid`. Until then it reads `submitted`, the service asks
the second RPC again every 5 minutes at no attempt's cost, reading the log again
only when that RPC answers without confirming, and a return whose release the log
no longer shows is proven again. Point the second RPC at a different provider from
the first: the same provider behind another URL confirms nothing it did not
already say.

The relayer prints a settlement's txid as soon as it has signed it, before sending
it, and the service journals it as `batch_submitted` then. If the relayer does not
report the settlement settled (it exits 75 because the RPC rate-limited its receipt
reads, fails, or outlasts its timeout), or the service restarts meanwhile, the
service waits on that transaction rather than sending another:
`BRIDGE_RETURN_RECEIPT_CMD` looks it up through `ETH_RPC_URL` every 30 s for 15
minutes, with no other batch started meanwhile, then every 5 minutes while other
batches run. The batch settles once the transaction is final; it fails as
`submission_failed`, charging its members an attempt, only once the transaction
reverted, or the chain has not known it at any lookup for 10 minutes, and the vault
log shows the batch neither released by another transaction nor overtaken (overtaken,
it is re-proven at no attempt's cost). Reads that fail cost nothing, and a drain
does not wait for the lookups.

The service settles for free unless `BRIDGE_RETURN_FEE_AMOUNT` is set. The fee
is a flat amount of the bridged asset per burn. The owner's burn names it, the
vault takes it out of the owner's payout and pays it to
`BRIDGE_RETURN_FEE_RECIPIENT` when the batch settles on or before the burn's
deadline; a return that settles later pays the owner in full and the service
nothing. The fee does not replace gas: the settlement account still pays in the
chain's native currency.

Wallets read the terms from `GET /fees`: the recipient, the amount, and a
deadline dated by the service clock, `BRIDGE_RETURN_FEE_WINDOW_SECS` plus seven
days ahead. The floor is what the service enforces, and it is `0` unless set:
quoting a fee and enforcing it are two separate steps, because a burn refused
at intake is already burned. With a floor, a burn is accepted when it names
the recipient, pays at least the floor and still has the window left before its
deadline, so a wallet has seven days to submit a burn it built from a quote.
A burn that pays less or names another account is refused with `fee_not_paid`;
one submitted so late that its deadline no longer leaves the window, because
the service was down or the wallet was away, is refused with
`fee_deadline_passed`. Both refusals are recoverable: the wallet keeps the
burned token and resubmits it on its own, and the burn is taken once the floor
is lowered, at `0` for a late one. The vault still pays a late burn's owner in
full and the service nothing, so taking one is the operator's call, and the
service does not take it unasked: a wallet could otherwise skip the fee by
dating its deadline in the past. A return the service already holds is not
checked again. Set the window above the longest a return may wait in the queue,
since a burn may carry a deadline only that far ahead.

Use the floor to change the terms without stranding burns already made. Quotes
live seven days, so a change the floor does not cover needs the floor at `0`
for seven days first:

- First start: deploy the service, then a wallet that reads `/fees`, then set
  the amount. Wallets pay the fee and burns from older wallets are still taken.
  Set the floor to the amount once the older wallets are gone.
- Raising: raise the amount and keep the floor at the old amount for a week,
  then raise the floor.
- Lowering: lower both at once.
- A new recipient, or a longer window: set it together with the floor at `0`,
  and raise the floor a week later. Burns from the old quotes are taken
  meanwhile and pay the account they name.

The recipient must be an account that can send a transaction to the vault: on a
pull-payment vault the fee accrues in `owed` and only the recipient can collect
it, with `withdraw`. The settlement account is the natural choice; do not use
the vault admin, whose key should stay out of routine use. A burn whose fee
lapsed shows as a `Released` event with a zero fee.

A settlement counts as settled only once it is final, because the service
records it in its journal and rebuilds the accumulator from that record when
the RPC no longer serves the log. `relayer-eth.js` waits for
`ETH_SETTLE_CONFIRMATIONS` confirmations (default 12, the Sepolia lock finality;
raise `BRIDGE_RETURN_COMMAND_TIMEOUT_SECS` with it on a slower chain) and reads
the settled log and the vault's root only up to the height those confirmations
make final, so a restart during the wait cannot record the settlement early.
`relayer.js` waits for the solidity node, which answers only for solidified
blocks, and reads only confirmed events.

The Ethereum RPC must serve logs and receipts back to the vault's deploy
block: the wallet reads old lock transactions to verify tokens, and a fresh
service rebuilds the spent-nullifier accumulator from every settlement since
the deployment. publicnode keeps only about the last 10,000 blocks (some 33
hours) and answers with empty results beyond that, which stalled the Sepolia
service on 2026-09-25 once the first settlement aged out. A running service
fills gaps in the log from the batches it settled itself, so it survives a
short-history RPC as long as every settlement went through it; a fresh service
on an older vault needs a provider with full history. Tenderly's public gateway
(`https://sepolia.gateway.tenderly.co`) has the history and is what the wallet
manifest reads from, but it throttles bursts with HTTP 429, which left a
settlement broadcast retrying for half an hour, so it is not the service's
default. Commands the service runs against the chain are cut off after
`BRIDGE_RETURN_COMMAND_TIMEOUT_SECS` (default 600) and count as a failed attempt.

`BRIDGE_RETURN_SIMULATE_CMD` (`relayer-eth.js simulate --stdin` by default)
checks each leaf's lock refs against the vault's `lockDigest`, read at the block
`ETH_SETTLE_CONFIRMATIONS` makes final, before proving the batch. A lock ref the
vault does not hold fails that return for good; a lock not yet that deep is
retried. In push-payment mode it also drops a leaf whose transfer would revert;
the reason is the token's own revert string (USDC: `ERC20: transfer amount
exceeds balance`), and the return is retried. Against a pull-payment vault, such
as the Sepolia one, only the lock refs are checked, since settlement only
credits what the vault owes. The Tron relayer's reading of the constant-call response was
never checked against Nile (§8).

## 6. Where the money-critical state lives

- **The burned blob is the claim.** Once a token is burned, the only thing
  that can release the funds is a proof over that blob. The wallet writes the
  blob to its own records before it releases the wallet SDK's copy, and only
  then sends it to the service. Anyone holding the blob can resubmit it; the
  service is idempotent on the burn's nullifier.
- **Those records are in the user's browser**, keyed by wallet identity, in
  local storage. Deleting the wallet deletes them. The service journals every
  accepted burn with its input to `BRIDGE_RETURN_STATE_DIR`, so it is a second
  copy of unsettled burns for as long as the `return-data` volume lives; back
  the volume up if that copy matters.
- **Proof bundles** land in `BRIDGE_RETURN_PROOF_DIR`. A bundle is public data;
  anyone may submit it. `/batches/:id` serves it once the batch has settled or
  every burn in it is past its deadline, when the spec leaves settling to anyone;
  before that a third party submitting it first would only make the relayer's own
  transaction fail. A service without a submitter serves it at once.
- **The accumulator** is reconstructable from the vault's `Released` and
  `BatchFulfilled` events alone. Nothing off chain needs a backup for it.
- **The lock digests** are per-vault state on chain. Value locked in a vault
  can only ever leave through that vault (§9).

## 7. Monitoring

`GET /health` returns `status`, `draining`, `queueDepth`, `activeBatch`, `activeBatchSize`,
`provingSinceMs`, `lastProofMs`, `averageProofMs`, `unconfirmedReleases`, `unconfirmedSettlements`, `maxBatchSize`,
`idleWaitMs`, `proveMode`, `chainSync`. `GET /accumulator` returns `synced`, `spentRoot`, `spentCount`.
Logs are structured (`RUST_LOG`, default info). The journal itself is readable:
`jq -c 'keys[0]' "$BRIDGE_RETURN_STATE_DIR/journal.jsonl"` lists the event types.

Worth alerting on:

- `/health` unreachable, or `proveMode` not what you configured.
- `/accumulator` `synced: false` for more than a few minutes: the event scan
  or the Tron node is failing, and nothing will settle.
- `queueDepth` growing with `activeBatch` unchanged for longer than a proof
  takes: proving is stuck or out of memory.
- A batch proving for more than two proof times (`provingSinceMs` says when it
  started), or a return whose `failure.message` says it is parked.
- `unconfirmedReleases` above zero for more than a few checks (5 minutes each):
  the chain log shows a payout the second RPC does not confirm, or no second RPC
  is configured. Each such return's `message` names the transaction.
- `unconfirmedSettlements` above zero for more than about 20 minutes (it is 1
  while any settlement is in flight): a settlement transaction is stuck unmined
  (gas price, a nonce gap) or `ETH_RPC_URL` cannot be read. Its members'
  `message` names the transaction.
- Settlement account balance below a few settlements' worth of gas.
- On chain: every `BatchFulfilled` should match a bundle the service wrote.

## 8. Failure modes

| Symptom | Cause | What to do |
|---|---|---|
| Wallet shows a return as `burned` that never becomes `queued` | service unreachable | fix the service; the wallet resubmits on its own |
| Service refuses a burn with a config-hash mismatch | the token was minted against another vault (a v1 token after the v2 redeploy) | nothing to do here; only that vault's program can release it. The wallet does not offer such tokens for a burn; a blob that reaches the service anyway is refused as final |
| Return `failed` with a non-recoverable message | the burn will never be accepted (wrong config, malformed reason) | the funds stay on Unicity as a burned token; investigate before telling the user |
| Return `failed` with `fee_not_paid` or `fee_deadline_passed` | the burn pays less than the floor, names another account, or came in too late for its deadline | lower the floor (to `0` for a late burn), and the wallet's own resubmit is accepted; raise it again afterwards |
| Groth16 startup exits with `vault identity check failed` | the identity command failed or returned a key or config hash that differs from the release settings | check the command, configured vault and confirmed cutoff. Confirm that the release's ELF and manifest match the vault |
| Return `failed` with `service_unavailable` and `accumulator not synced to chain` | the events command failed on the initial read and after 15, 30 and 60 second retry delays. `relayer-eth.js events` also retries transient RPC errors within each invocation | inspect the error from `ETH_RPC_URL`. A later batch retry can reuse a finished proof while the vault root still matches |
| Return `failed` with a recoverable message (`submission_failed`, `proving_failed`, `chain_rejected`) | settlement or proving hit a transient fault | the service retries on its own at `notBeforeMs` (doubling backoff; a settlement retry reuses the proof) and parks the return as final after `BRIDGE_RETURN_MAX_ATTEMPTS`; a resubmit from the wallet re-queues it without shortening the schedule; fix the cause (gas, memory, node) meanwhile |
| Return `failed` with a message saying it is parked | the same fault repeated `BRIDGE_RETURN_MAX_ATTEMPTS` times | fix the cause, then see §9, Un-parking returns |
| Service restarted | the journal is replayed | nothing to do: queued burns stay queued, a proof the service abandoned to stop (§5, Stopping) re-runs at once without an attempt, one a crash cut off re-runs after the retry backoff, a proven batch is settled or resubmitted after a chain check. A 404 on the wallet's `returnId` means the state directory was lost; the wallet resubmits the blob |
| Return `failed` with `proving_failed` saying the proving command `was killed by signal 9` (the Docker VM's `dmesg` shows an `oom-kill` of `bridge-return-h`) | the proof outgrew the memory limit: a live Sepolia USDC burn peaks at about 26 GiB, 23 GB killed it in a 24 GB WSL VM on 2026-09-23 | the service keeps running and retries with backoff; each kill counts as an attempt, so the return parks after `BRIDGE_RETURN_MAX_ATTEMPTS`. Size the limit for one proof's peak plus the service; keep the single-worker `SP1_WORKER_NUM_*=1` settings and the `GOMEMLIMIT`/`GOGC` defaults from `docker-compose.yml` (a soft heap limit the Go collector honours) |
| Return `failed` with `proving_failed` saying the proving command `exited with status 70`, and the log above it shows `CoreExecute: task failed: … Child native executor crashed, details: CrashDetails { signal: 7, … }` | SP1's executor died of SIGBUS: `/dev/shm` is too small for the batch (Docker's default 64 MB fits batches of one or two burns), or full of files killed provers left | give the container more shared memory (§2) and restart it. The host exits on the failure at once and the service retries after the backoff; each failure counts as an attempt, so returns may park meanwhile (§9, Un-parking returns). Files a killed prover left in `/dev/shm` are removed before the next proof; `removed SP1 shared-memory files no process holds` in the log says how many |
| Service restarts while proving; the return says `Proof interrupted by a service restart` | the service process died while proving: a crash, an OOM kill of the service itself, or a SIGKILL (Docker's included, once the stop grace period runs out) | each such interruption counts as an attempt, so the return parks after `BRIDGE_RETURN_MAX_ATTEMPTS` instead of looping forever; a proof is never interrupted by the memory it took itself, since it runs in a child |
| Return `submitted`, its message saying the vault log shows it released in a transaction a second source has not confirmed | the service did not submit that release itself (someone submitted the public bundle first, or the relayer lost track of its own transaction), and `BRIDGE_RETURN_CONFIRM_CMD` could not confirm it: the second RPC is unset, the same endpoint as the first, down, behind, or disagrees | look the transaction up on an explorer. Paid: fix `ETH_CONFIRM_RPC_URL`, and the next check settles the return with that transaction. Not paid: the first RPC is wrong; replace `ETH_RPC_URL`, and once the log no longer shows the release the return is proven again |
| Return `proven`, its message saying `Settlement 0x… broadcast; waiting to see it settle`, and `unconfirmedSettlements` above zero for long | the relayer signed and sent the settlement but did not see it settle, and the transaction is still pending, or the receipt command cannot read it | nothing is charged while it waits. Look the transaction up on an explorer: pending, it settles the batch once mined (if it is stuck, replace it at the same nonce; the vault accepts only one settlement of the batch); mined, check `ETH_RPC_URL` and `BRIDGE_RETURN_RECEIPT_CMD` |
| Return `failed` with `submission_failed` saying a settlement `reverted on chain` or `was dropped` | the relayer signed the settlement, which then reverted, or which the chain did not know at any lookup for 10 minutes (never sent, refused, or dropped from the mempool), and the vault log shows the batch neither released nor overtaken | the retry resubmits the same proof; a dropped transaction that lands later anyway makes the retry find the batch released, and it settles from the log |
| Settlement reverts with `vault: stale root` | another batch settled first, or the event scan lagged | the service re-proves the same batch on the new root, up to `BRIDGE_RETURN_MAX_REBASES` times, then fails it recoverably |
| Settlement fails with `OUT_OF_TIME: CPU timeout` and is charged the whole fee limit | the network's per-transaction CPU limit (`getMaxCpuTimeOfOneTx`) is below what the Groth16 verification needs. Nile lowered it from 160 ms to 80 ms by proposal 20699 on 2026-09-08; the July settlement ran under 160 ms, and since the change even the repository's published bundle times out in a free `verifyProof` call | nothing on the service side; stop the service so retries do not each pay the fee limit, keep `feeLimit` in `relayer.js` just above a real settlement's cost so a timeout is cheap, and check the free `verifyProof` call before starting again; a retry reuses the proof |
| Settlement reverts with `vault: trust base not allowed` | the validator set changed and the new hash is not allow-listed | admin allow-lists it (§9); proofs under the old set still settle if that hash remains allowed |
| A recipient's transfer would revert and take the batch with it | push payments, a hostile or blocked recipient | the simulate command excludes the leaf before proving and the service fails that return recoverably; a deployment expecting this uses pull payments (`PULL_PAYMENTS`, immutable, chosen at deploy) |
| Return `failed` for good with `lock refs are not the vault's` | the burn draws on a lock the vault never stored (a fabricated or foreign burn) | nothing; the return never re-enters a batch |
| `POST /returns` answers `queue_full` (HTTP 503) | `BRIDGE_RETURN_MAX_PENDING` returns are unfinished | wait for batches to settle (the wallet's resubmit is accepted then), or raise the limit |
| First proof fails with a truncated proving key | interrupted download | delete the artifact volume and let it download again; verify the size against `docs/dev-plan/03-status.md` |
| Proof out of memory | under one proof's peak available (about 26 GiB for a live burn on the current guest) | more memory; there is no smaller mode |

## 9. Procedures

**Validator set change.** Compute the hash of the new trust base
(`bridge-return-host emit-trust-base-hash <file>`). The admin calls
`setTrustBaseAllowed(hash, true)`; keep the old hash allowed until every burn
made under it has settled, then remove it. Point `TRUST_BASE_PATH` at the new
file and restart the service. The wallet takes the trust base from the SDK's
network table and needs a release.

### Program and deployment checks

The program key is immutable in the vault. A different program key requires a
fresh vault. For protocol 5, use the committed protocol 5 guest and a fresh
EVM deployment.

| Phase | Check |
|---|---|
| Guest source check | The `guest-check` target rebuilds the guest from the pinned toolchain and compares it byte for byte with the committed ELF. The `Guest ELF` workflow runs this target for changes to its inputs. |
| Image build | The host stage always checks the committed ELF's SHA-256, derives its key with `sp1-vkey`, compares it with `prover/guest-elf/bridge-return-sp1-guest.vkey` and runs `check-vectors`. The stage looks for the derived key in the selected manifest only when `GUEST_DEPLOYMENT` is nonempty. The standard image workflow leaves that argument unset. |
| Deployment | Deploy with the verified program key. Read the new vault's `VKEY` and `CONFIG_HASH` and compare them with the program key and the config derived for that vault address. Check that `spentRoot` is zero before opening bridge-in. |
| Release validation | Run the [manifest-specific build check](#validate-the-deployment-manifest-for-release) for the frozen deployment the image will serve. |
| Groth16 startup | The service derives the key of `SP1_GUEST_ELF` and compares it with `deployment.vkey` when present. Before opening the journal, it checks `VKEY` and `CONFIG_HASH` against the derived program key and manifest config hash using `BRIDGE_RETURN_VAULT_CMD` at the confirmed cutoff. |
| Proving snapshot | The events hook supplies history, `VKEY`, `CONFIG_HASH` and `spentRoot` at the same confirmed log cutoff. The service checks the identity again and compares the rebuilt accumulator root with `spentRoot`. See the [watcher contract](../prover/crates/service/README.md#evm-watcher-contract). |

1. Build the program with the `guest-from-source` target of `prover/Dockerfile`.
   Reproduce the committed ELF and its SHA-256. Derive the verifying key with
   `bridge-return-host sp1-vkey <elf>` and compare it with
   `prover/guest-elf/bridge-return-sp1-guest.vkey`.
2. Deploy a fresh vault with the EVM asset and SP1 Groth16 verifier using
   `node contracts/tron/scripts/deploy-eth.js vault <asset> <vkey>`. Use the freshly
   verified program key and the intended verifier in `ETH_SP1_GATEWAY`. The
   deployer requires the pinned key and checks the deployed `VKEY` and
   `CONFIG_HASH` before reporting the vault configuration. Record
   the vault's deployment block for the watcher. The JSON from
   `deploy-eth.js freeze <vault>` includes the on-chain key and config hash.
   Compare the key with the release key and the hash with
   `bridge-return-host emit-config` using `chain_family: "eip155"`, the new vault
   address and the same chain, asset, reason tag and domain settings. Verify the
   empty root and store the verified manifest under a new path in `deployments/`.
3. [Validate the deployment manifest for release](#validate-the-deployment-manifest-for-release).
   Allow-list the current validator set. Set the EVM watcher to the new vault and
   deployment block, and start the Groth16 service with the new manifest and
   a fresh state directory. Wait for the identity check and the first synced
   accumulator snapshot before enabling bridge-in.
4. Stop bridge-in against the old vault. **Return every outstanding token
   through the old vault under the old program first**: the new vault knows
   nothing about the old locks. Value left in the old vault when it is
   abandoned is gone. On the testnet this was written off; in production it is
   a migration window with the old service kept running.

### Validate the deployment manifest for release

On the source revision of the release image, set `BRIDGE_DEPLOYMENT` to the
new manifest's path relative to `deployments/`. Run this from the repository
root before using the release for that deployment.

```sh
: "${BRIDGE_DEPLOYMENT:?set the protocol 5 manifest path relative to deployments/}"
docker build --platform linux/amd64 -f prover/Dockerfile --target vkey \
  --build-arg "GUEST_DEPLOYMENT=$BRIDGE_DEPLOYMENT" .
```

The `vkey` target runs the same host checks as the service image. With this
argument, the build also requires a `"vkey": "…"` entry for the derived key in
the selected file. The deployment and startup checks above cover the live
vault and the config hash.

### Other deployment changes

**Asset or configuration change.** The config hash is immutable, so this is
the same procedure as a program change.

**Admin hand-over.** `transferAdmin(newAdmin)`, once, from the current admin.

**Service upgrade.** Validate the target manifest against the release. The
image carries the committed ELF and reports its key in `/app/sp1/vkey.txt`.
Replacing the container sends SIGTERM, so the deploy waits for the batch in
flight to finish (§5, Stopping). With the standard confirmation command
configured, set `ETH_CONFIRM_RPC_URL` to an independent endpoint before
restarting. Groth16 startup checks the live identity without scanning the log,
so a historical log outage can still allow confirmed receipt reconciliation
after a restart. A never-confirmed release found only through the events hook
needs its transaction hash and a second RPC before it can settle.

Rolling back to an older image has limits, and getting them wrong can lose the
ledger. An image from before release confirmation reads an unconfirmed release as
settled, without the second-source check, and treats a `submitted` return in the
journal's snapshot as neither pending nor done, so it never moves again. An image
from before `batch_submitted` cannot read that event or a `submitted` batch, and
skips a last journal line it cannot read as if a write had been cut off: a trailing
`batch_submitted` line is dropped, so the batch is sent again, and a journal
compacted to one snapshot line holding a `submitted` batch is dropped whole, so the
older image starts with an empty ledger and compacts that. Roll back only while
`/health` shows `unconfirmedReleases` and `unconfirmedSettlements` at 0, and only
after a restart of the current image has compacted the journal in that state; copy
`journal.jsonl` aside first. Images from this one on refuse a complete line they
cannot read instead of skipping it.

**Un-parking returns.** A return parks when a failure brings its attempts to
`BRIDGE_RETURN_MAX_ATTEMPTS`. Parking is not recorded as such: the journal records
the failure, the limit decides it each time the journal is replayed, and every
start then compacts the journal into a snapshot that keeps the outcome. So the
first start after the cause is fixed can un-park the returns that parked while the
service last ran:

1. Fix the cause (shared memory, memory, gas, the node).
2. Copy `journal.jsonl` aside.
3. Start the service with `BRIDGE_RETURN_MAX_ATTEMPTS` above the parked returns'
   attempts, for example 10 instead of 5. Their failures replay under the new
   limit, so they come back as recoverable failures and are retried once their
   backoff, counted from the failure, has passed (usually at once), with the
   attempts the new limit leaves them.
4. Keep the higher limit until they settle: a later failure parks a return
   against the limit then in force.

Any start compacts the journal, so a start with the old limit, even a routine
restart before the fix, keeps them parked for good. A return that parked before
an earlier start, or at a start (a restart interrupting its proof for the last
allowed time), is parked in the snapshot already, and a higher limit does not
change it. For such a return: stop the service, remove the return from the
journal's snapshot line, start it, and the wallet's next resubmit is accepted as a
new return.

## 10. Known gaps before real value

- The admin key has no time-lock (§3).
- The SP1 Groth16 verification does not finish within Tron's 80 ms
  per-transaction CPU limit. Mainnet and Shasta run 80 ms, and Nile matched
  them on 2026-09-08 (it was 160 ms when the July settlement succeeded).
  Until the verification is made faster or the limit raised, no batch settles
  on Tron; every attempt is charged the fee limit.
  Tron has no shipped fix (java-tron PR 5507 closed unmerged, issue 6374 open).
  The same verification runs on Ethereum Sepolia through Succinct's SP1 gateway
  at about 267k gas with no time bound, checked on 2026-09-23; the vault
  deploys there unchanged (`docs/dev-plan/09-ethereum-sepolia.md`).
- The journal is one file on one volume, with no backup and no pruning: done
  returns keep their inputs in it until a pruning step exists.
- Transfer pre-simulation is checked for `relayer-eth.js` against the vault
  bytecode and Sepolia; the Tron relayer's was never checked against Nile. Off
  by default.
- The API is open: CORS is permissive and there is no rate limiting. Every
  route is permissionless by design, and a submitted burn costs the submitter
  their own token, but precheck is CPU that anyone can spend.
- Settlement runs through a Node relayer per chain family, not the planned Rust submitter.
- Milestone 2 ran on Ethereum Sepolia on 2026-09-23 (a wallet burn proven
  with the current program and settled on the Sepolia v2 vault,
  `docs/dev-plan/09-ethereum-sepolia.md`); it never ran on the Tron v2 vault.
  The three prover tests that use a live sample are still ignored.
- The wallet's service URL is a build-time setting.
- The three wallet packages are linked by path, not published (see
  `sphere/docs/WALLET-MODULES.md`).
- The repository's `.env` holds throwaway testnet keys for the scripts
  (`TRON_SK`, `ETH_SK`); they must not reach a production host. The wallet
  signs only through browser wallets.

## 11. Cost analysis

The cost model is `docs/dev-plan/05-cost-analysis.md`: gas per settlement, how
batching divides it, and proving. It was measured on Tron; the first Sepolia
settlement used 324,439 gas (`docs/dev-plan/09-ethereum-sepolia.md`).

**The operator fronts the gas.** The settlement account pays for every
`fulfillBatch` in the chain's native currency, and proving runs on the
operator's hardware. Nothing on chain refunds either.

**The token owner can be charged a fee in the bridged asset.** The service
quotes a flat fee per burn at `GET /fees` and refuses a burn that pays less
than its floor (§5). Sphere shows the fee before the burn and writes it into
the burn; the vault takes it out of the owner's payout and pays the operator's
account when the batch settles on or before the burn's deadline
(`docs/spec/ZK_BACK3.md` §4). The fee is off until `BRIDGE_RETURN_FEE_AMOUNT`
is set, and until then the operator pays everything and charges nothing. Only
the service can enforce a minimum: the vault and the proof program check only
that the fee does not exceed the amount.

The fee arrives in the bridged asset (USDC on Sepolia), so it reimburses the
operator but does not replace gas: the settlement account still needs native
currency. It is a flat amount, so set it against the gas price and the batch
sizes actually seen. On a pull-payment vault the operator collects it with
`withdraw`.

**Letting the user pay the gas** is possible and needs larger changes.
`fulfillBatch` accepts any sender and the service publishes each proof at
`GET /batches/:id` (at once when it runs without a submitter), so the token
owner can submit the settlement from their own wallet. The docs describe this only as the self-settle fallback that keeps
funds from being stuck (`docs/spec/ZK_BACK3.md` §4 and §13,
`prover/crates/service/README.md` under "S4 submitter"). Making it the normal
path needs a wallet step that submits the proof and a service started without
its relayer, which the container entrypoint and `run-return-service.sh` always
set. Whoever submits a batch pays for every burn in it.
