# Unicity Bridge

Bridge-owned monorepo for the Unicity external-asset bridge.

```text
protocol/                 normative byte contract + conformance vectors
contracts/tron/            the vault (Solidity, one source for Tron and Ethereum), tests,
                           deploy and relayer scripts per chain family
packages/bridge-core/      chain-neutral TypeScript bridge interfaces
packages/bridge-plugin/    lock verifier, wallet adapter and CLI/demo; tron and eip155 families
prover/                    Rust/SP1 return prover workspace
bft-trustbase.testnet2.json Unicity testnet2 trust base
deployments/               frozen deployment metadata
docs/spec/                 engineering specs
docs/dev-plan/             historical plans and status notes
```

Copy `.env.example` to `.env` for local deploy, relayer, demo, and return-service
commands. The example keeps deployment-specific public constants aligned with the
Nile USDT deployment and uses placeholders for signer/API secrets. For the
return service, deploy a fresh grouped-settlement vault and select its manifest
and a dedicated state directory explicitly. See [Operations](docs/OPERATIONS.md#5-running-the-service).

The compatibility boundary is `protocol/interop.md` plus
`protocol/vectors/`. Contracts, TypeScript, and prover code must reproduce those
vectors exactly.

Front-end is provided by specific branches of
- [github.com/unicity-sphere/sphere](https://github.com/unicity-sphere/sphere/tree/feat/unicity-bridge)
- [github.com/unicity-sphere/sphere-sdk](https://github.com/unicity-sphere/sphere-sdk/tree/feat/unicity-bridge)

Useful commands:

```bash
npm install
npm run build
npm test
npm run vectors

cd prover && cargo test
```
