#!/bin/bash
set -euo pipefail
export BRIDGE_RETURN_BIND=127.0.0.1:8787
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
: "${BRIDGE_DEPLOYMENT_CONFIG:?set a deployment manifest for the grouped-settlement vault}"
: "${BRIDGE_RETURN_STATE_DIR:?set a state directory for this grouped-settlement deployment}"
export BRIDGE_DEPLOYMENT_CONFIG BRIDGE_RETURN_STATE_DIR
RELAYER="${BRIDGE_RELAYER:-relayer-eth.js}"
export TRUST_BASE_PATH="$ROOT/bft-trustbase.testnet2.json"
export BRIDGE_RETURN_PROVE_MODE=sp1_groth16
export SP1_GUEST_ELF="${SP1_GUEST_ELF:-$ROOT/prover/guest-elf/bridge-return-sp1-guest}"
export SP1_PROVER=cpu
export SP1_CIRCUIT_MODE=release
export BRIDGE_RETURN_SUBMIT_CMD="PATH=\"$HOME/relayer-node/bin:\$PATH\" node $ROOT/contracts/tron/scripts/$RELAYER settle --stdin"
# S2/S3 chain sync: emit the vault's settlement log so proofs chain onto the
# vault's current spentRoot (else fulfillBatch reverts with "vault: stale root").
export BRIDGE_RETURN_EVENTS_CMD="PATH=\"$HOME/relayer-node/bin:\$PATH\" node $ROOT/contracts/tron/scripts/$RELAYER events"
# Check the deployment and guest key before replaying the service journal.
: "${BRIDGE_RETURN_VAULT_CMD:=PATH=\"$HOME/relayer-node/bin:\$PATH\" node $ROOT/contracts/tron/scripts/$RELAYER identity}"
export BRIDGE_RETURN_VAULT_CMD
# Lock refs (and push payouts) are checked against the vault before proving;
# the service refuses to start without this.
export BRIDGE_RETURN_SIMULATE_CMD="PATH=\"$HOME/relayer-node/bin:\$PATH\" node $ROOT/contracts/tron/scripts/$RELAYER simulate --stdin"
# A release the service holds no receipt for settles a return only once this confirms it
# through ETH_CONFIRM_RPC_URL / TRON_CONFIRM_RPC_URL (in .env), a second RPC.
export BRIDGE_RETURN_CONFIRM_CMD="PATH=\"$HOME/relayer-node/bin:\$PATH\" node $ROOT/contracts/tron/scripts/$RELAYER confirm --stdin"
# A settlement the relayer broadcast without seeing it settle is looked up through this, and
# the batch fails only once its transaction is known not to land.
export BRIDGE_RETURN_RECEIPT_CMD="PATH=\"$HOME/relayer-node/bin:\$PATH\" node $ROOT/contracts/tron/scripts/$RELAYER receipt --stdin"
export BRIDGE_RETURN_IDLE_WAIT_SECS=0
export BRIDGE_RETURN_MAX_BATCH_SIZE=8
export RUST_LOG=bridge_return_service=info,tower_http=info
exec "$ROOT/prover/target/release/bridge-return-service"
