#!/usr/bin/env bash
#
# EVM to Unicity testnet2 demo using a deployed vault. See ../DEMO.md.
set -euo pipefail

cd "$(dirname "$0")/.."

if [[ -z "${ETH_SK:-}" ]]; then
  echo "ETH_SK is required (funded EVM account)." >&2
  exit 1
fi

run() {
  echo
  echo "=================================================================="
  echo "  \$ npm run e2e $1"
  echo "=================================================================="
  npm run --silent e2e "$1"
}

run attach     # 1. use ETH_VAULT and ETH_ASSET
run lock       # 2. approve + lock USDC, bound to a Unicity tokenId + recipient
run mint       # 3. mint immediately — minter trusts its own lock (in a block)
run transfer   # 4. transfer the token to a second Unicity owner
run verify     # 5. receiver re-verifies, enforcing K confirmations (retries to finality)

echo
echo "✔ End-to-end demo complete. See demo/.demo-state.json for all artifacts."
