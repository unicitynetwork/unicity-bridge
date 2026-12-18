#!/bin/sh
set -eu
: "${BRIDGE_RETURN_BIND:=0.0.0.0:8787}"
: "${BRIDGE_DEPLOYMENT_CONFIG:?set a deployment manifest for the grouped-settlement vault}"
: "${TRUST_BASE_PATH:=/app/bft-trustbase.testnet2.json}"
: "${BRIDGE_RETURN_PROVE_MODE:=precheck_only}"
: "${SP1_GUEST_ELF:=/app/sp1/bridge-return-sp1-guest}"
: "${SP1_PROVER:=cpu}"
: "${SP1_CIRCUIT_MODE:=release}"
: "${BRIDGE_RETURN_PROOF_DIR:=/data/proofs}"
: "${BRIDGE_RETURN_STATE_DIR:?set a state directory for this grouped-settlement deployment}"
: "${BRIDGE_RETURN_IDLE_WAIT_SECS:=0}"
: "${BRIDGE_RETURN_MAX_BATCH_SIZE:=8}"
: "${BRIDGE_RETURN_MAX_BATCH_BYTES:=8388608}"
: "${BRIDGE_RETURN_RETRY_BASE_SECS:=60}"
: "${BRIDGE_RETURN_MAX_ATTEMPTS:=5}"
: "${BRIDGE_RETURN_MAX_REBASES:=3}"
: "${SP1_WORKER_NUM_CORE_WORKERS:=1}"
: "${SP1_WORKER_NUM_SETUP_WORKERS:=1}"
: "${SP1_WORKER_NUM_SPLICING_WORKERS:=1}"
: "${SP1_WORKER_NUM_PREPARE_REDUCE_WORKERS:=1}"
: "${SP1_WORKER_NUM_RECURSION_EXECUTOR_WORKERS:=1}"
: "${SP1_WORKER_NUM_RECURSION_PROVER_WORKERS:=1}"
: "${SP1_WORKER_NUM_DEFERRED_WORKERS:=1}"
: "${RUST_LOG:=bridge_return_service=info,tower_http=info,sp1_prover=info,sp1_sdk=info}"
export BRIDGE_RETURN_BIND BRIDGE_DEPLOYMENT_CONFIG TRUST_BASE_PATH BRIDGE_RETURN_PROVE_MODE \
  SP1_GUEST_ELF SP1_PROVER SP1_CIRCUIT_MODE BRIDGE_RETURN_PROOF_DIR BRIDGE_RETURN_STATE_DIR \
  BRIDGE_RETURN_IDLE_WAIT_SECS BRIDGE_RETURN_MAX_BATCH_SIZE BRIDGE_RETURN_MAX_BATCH_BYTES \
  BRIDGE_RETURN_RETRY_BASE_SECS BRIDGE_RETURN_MAX_ATTEMPTS BRIDGE_RETURN_MAX_REBASES \
  SP1_WORKER_NUM_CORE_WORKERS SP1_WORKER_NUM_SETUP_WORKERS SP1_WORKER_NUM_SPLICING_WORKERS \
  SP1_WORKER_NUM_PREPARE_REDUCE_WORKERS SP1_WORKER_NUM_RECURSION_EXECUTOR_WORKERS \
  SP1_WORKER_NUM_RECURSION_PROVER_WORKERS SP1_WORKER_NUM_DEFERRED_WORKERS RUST_LOG
{
  echo "ETH_SK=${ETH_SK:-}"
  echo "ETH_VAULT=${ETH_VAULT:-}"
  echo "ETH_VAULT_DEPLOY_BLOCK=${ETH_VAULT_DEPLOY_BLOCK:-0}"
  echo "ETH_SETTLE_CONFIRMATIONS=${ETH_SETTLE_CONFIRMATIONS:-12}"
  echo "ETH_RPC_URL=${ETH_RPC_URL:-https://ethereum-sepolia-rpc.publicnode.com}"
  echo "ETH_CONFIRM_RPC_URL=${ETH_CONFIRM_RPC_URL:-}"
  echo "ETH_CHAIN_ID=${ETH_CHAIN_ID:-11155111}"
  echo "TRON_SK=${TRON_SK:-}"
  echo "TRON_VAULT=${TRON_VAULT:-}"
  echo "TRON_RPC_URL=${TRON_RPC_URL:-https://nile.trongrid.io}"
  echo "TRON_CONFIRM_RPC_URL=${TRON_CONFIRM_RPC_URL:-}"
} > /app/.env
export BRIDGE_HOST_BIN=/app/bin/bridge-return-host
# Each proof runs in a child process, so its memory goes back to the OS when it exits.
export BRIDGE_RETURN_PROVE_CMD="${BRIDGE_RETURN_PROVE_CMD:-$BRIDGE_HOST_BIN sp1-groth16-files}"
export BRIDGE_RETURN_VKEY_CMD="${BRIDGE_RETURN_VKEY_CMD:-$BRIDGE_HOST_BIN sp1-vkey}"
: "${BRIDGE_RELAYER:=relayer-eth.js}"
: "${BRIDGE_RETURN_SUBMIT_CMD:=node /app/contracts/tron/scripts/${BRIDGE_RELAYER} settle --stdin}"
: "${BRIDGE_RETURN_EVENTS_CMD:=node /app/contracts/tron/scripts/${BRIDGE_RELAYER} events}"
: "${BRIDGE_RETURN_VAULT_CMD:=node /app/contracts/tron/scripts/${BRIDGE_RELAYER} identity}"
# The lock-ref check before proving: the service refuses to start without it.
: "${BRIDGE_RETURN_SIMULATE_CMD:=node /app/contracts/tron/scripts/${BRIDGE_RELAYER} simulate --stdin}"
# Confirms, through ETH_CONFIRM_RPC_URL / TRON_CONFIRM_RPC_URL, a release the service holds
# no receipt for; until one confirms it, such a return is not settled. The service refuses to
# start when it cannot run (no second RPC set); set it empty to run without one.
: "${BRIDGE_RETURN_CONFIRM_CMD=node /app/contracts/tron/scripts/${BRIDGE_RELAYER} confirm --stdin}"
# Looks up a settlement the relayer signed without seeing it settle, so the service waits on
# that transaction and fails the batch only once it is known not to land.
: "${BRIDGE_RETURN_RECEIPT_CMD=node /app/contracts/tron/scripts/${BRIDGE_RELAYER} receipt --stdin}"
export BRIDGE_RETURN_SUBMIT_CMD BRIDGE_RETURN_EVENTS_CMD BRIDGE_RETURN_VAULT_CMD BRIDGE_RETURN_SIMULATE_CMD BRIDGE_RETURN_CONFIRM_CMD BRIDGE_RETURN_RECEIPT_CMD
mkdir -p "$BRIDGE_RETURN_PROOF_DIR" "$BRIDGE_RETURN_STATE_DIR"
echo "bridge-return-service: mode=$BRIDGE_RETURN_PROVE_MODE elf=$SP1_GUEST_ELF vkey=$(cat /app/sp1/vkey.txt 2>/dev/null || echo unknown)"
exec /app/bin/bridge-return-service "$@"
