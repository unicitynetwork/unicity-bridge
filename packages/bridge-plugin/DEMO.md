# EVM to Unicity end-to-end demo

The live demo attaches to a deployed EVM vault, locks an ERC20 asset, mints a
backed Unicity token, transfers it, and independently verifies its backing.
Use a testnet account with test ETH and the vault's test asset. See the
[deployment procedure](../../docs/OPERATIONS.md#9-procedures) to deploy an EVM
vault with the correct program key.

From the repository root, install and build the workspaces. In
`packages/bridge-plugin`, set the deployment and account environment:

```bash
export ETH_RPC_URL=https://ethereum-sepolia-rpc.publicnode.com
export ETH_CHAIN_ID=11155111
export ETH_VAULT=<deployed-vault-address>
export ETH_ASSET=<erc20-address>
export ETH_SK=<test-account-private-key>
export UNICITY_GATEWAY=https://gateway.testnet2.unicity.network
export CONFIRMATIONS=12
npm run e2e attach
npm run e2e lock
npm run e2e mint
npm run e2e transfer
npm run e2e verify
```

The account key stays in the environment. The demo saves its intermediate state
in `demo/.demo-state.json`; `npm run e2e status` reads it. `npm run e2e wait`
observes source finality. The minter accepts its own lock once included in a
block by default; the independent verifier waits for the configured depth.
`demo/run-demo.sh` runs the same steps consecutively.

## Return witness demo

`npm run e2e:back` uses the Unicity testnet gateway and an in-process mock EVM
lock to produce a real certified burn and return witness. It writes
`demo/.bridge-back-state.json`. The fixture is for checking the host's witness
and encoding path. It cannot settle against a live vault. Run `cross_check_live`
and `emit_certified_live_wire` in `prover/crates/host/examples` against this file.

```bash
npm run cli demo
```

The offline CLI exercises valid and invalid lock verification without an RPC.
