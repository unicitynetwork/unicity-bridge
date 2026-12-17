# Bridge return prover

Rust workspace for the trustless bridge-back prover track.

- `crates/core` is the `no_std` byte-level contract used by the SP1 guest
  and the host precheck.
- `crates/guest` checks the certified burn and accumulator relation. Native
  tests and the SP1 entry point both exercise the wire decoder and relation.
- `crates/host` is the std host entry point and vector-check harness.
- `crates/service` accepts certified burns, journals batches and runs the
  prover and relayer commands.

Run the current checks:

```sh
cargo test
cargo run -p bridge-return-host -- check-vectors ../protocol/vectors
cargo check -p bridge-return-guest --features sp1 --bin bridge-return-sp1-guest
```

The core crate implements the protocol 5 derivations from
[`protocol/interop.md`](../protocol/interop.md). The reference generator supplies
independent conformance fixtures.

## SP1 verifier boundary

The vault passes its immutable program key, the public values and the Groth16
proof bytes to the configured SP1 verifier. The Dockerfile pins the SP1 build
toolchain and the repository carries the v6.1.0 Groth16 verifier contract.

The SP1 guest binary is feature-gated so normal workspace tests do not require
the SP1 toolchain:

```sh
cargo check -p bridge-return-guest --features sp1 --bin bridge-return-sp1-guest
cargo prove build -p bridge-return-guest --binaries bridge-return-sp1-guest --features sp1 --output-directory target/sp1 --elf-name bridge-return-sp1-guest
```

It reads the byte-oriented `GuestInput` wire format, calls `execute_wire`, then
commits `public_values_abi` followed by `public_values_digest`. The host can emit
fixture wire payloads for execute/prove plumbing:

```sh
cargo run -p bridge-return-host -- emit-b1-wire-input
cargo run -p bridge-return-host -- emit-split-wire-input
```

The host-side SP1 SDK plumbing is also feature-gated:

```sh
cargo check -p bridge-return-host --features sp1
cargo run -p bridge-return-host --features sp1 -- sp1-execute <guest.elf> <wire_hex>
cargo run -p bridge-return-host --features sp1 -- sp1-mock-groth16 <guest.elf> <wire_hex> <proof.bin>
cargo run -p bridge-return-host --features sp1 -- sp1-proof-info <proof.bin>
```

`sp1-execute` and `sp1-mock-groth16` precheck the same wire input through
`execute_wire` and reject if the SP1 public-values stream differs from the
expected ABI bytes plus digest.

Use the native `check-vectors` command for routine conformance checks.

## Docker

`prover/Dockerfile` builds everything from the repository root (its build
context; `/.dockerignore` keeps the sibling checkouts and build output out):

```sh
# from the repository root
docker build -f prover/Dockerfile -t bridge-return-service .
docker build -f prover/Dockerfile --target vkey -o prover/target/docker .   # ELF + vkey only
docker build -f prover/Dockerfile --target guest-check .                          # the source still builds the pinned ELF
docker build -f prover/Dockerfile --target guest-from-source -o prover/guest-elf .   # a new guest, for a new vault
```

The `Bridge-out service image` workflow builds on qualifying pushes to `main`
or a `v*` tag and can be dispatched manually. It publishes from `main` as
`ghcr.io/unicitynetwork/bridge-out-service:<7-char commit sha>`, plus `latest`;
a `v*` tag publishes `:<version>` only. The sha tag is written once and never
replaced (a re-run of a published commit builds but pushes nothing), so a
deployment pins it; a manual run on any other ref only builds.

The image proves with the guest ELF committed in `prover/guest-elf/`.
A fresh vault must pin the verifying key for that exact ELF. Building the
same source with a different toolchain can produce a different ELF and key.

Stages: `host` builds the host and service binaries with the SP1 host SDK
(needs `protoc` and Go 1.24 for the native Groth16 library), checks the pinned
ELF against its committed SHA-256, derives its key with `sp1-vkey`, compares it
with `guest-elf/bridge-return-sp1-guest.vkey` and runs `check-vectors`.
The manifest key comparison runs only with a nonempty `GUEST_DEPLOYMENT` build
argument. The image workflow omits that argument. Run the
[deployment-specific release check](../docs/OPERATIONS.md#validate-the-deployment-manifest-for-release)
for the selected manifest.

The `contracts` stage compiles the vault artifact used by the Node relayer.
The `runtime` image carries the committed ELF, its derived key in
`/app/sp1/vkey.txt`, the service, the relayer and the deployment files.
The `vkey` target exports the ELF and its derived key.
`guest-from-source` compiles the guest inside Succinct's image for the pinned
SP1 release and outputs the ELF with its `sha256` file; committing that output
to `prover/guest-elf/` changes the key and needs a new vault.

The guest-side crates (`crates/guest`, `crates/core`, `crates/sdk-ext`),
`Cargo.toml` and `Cargo.lock` are the source of the pinned ELF, and every line
of them is part of the program: panic locations carry line numbers, so removing
a comment above one changes the binary and its key. The `guest-check` target
rebuilds the guest from source and fails unless the result equals the pinned ELF
byte for byte. The `Guest ELF` workflow runs it for pull requests and pushes to
`main` that touch those inputs.
The SP1 image and `cargo-prove` are pinned by digest and `cargo prove build`
runs `--locked`, which is what makes the rebuild deterministic.

Protocol 5 changes the replay accumulator to RSMT and uses one proof per batch.
Deploy a fresh EVM vault with the rebuilt guest key, a fresh configuration record
for its address, and empty accumulator and lock state. Keep old deployments and
journals with their original releases. The v5 service rejects an unmarked,
nonempty state directory or a marker for a different protocol or deployment.
Supply the new manifest as `BRIDGE_DEPLOYMENT_CONFIG`. The local launcher
`run-return-service.sh` also requires an explicit `BRIDGE_RETURN_STATE_DIR`.

The container defaults to `precheck_only`. For Groth16, startup checks the key
derived from `SP1_GUEST_ELF` against `deployment.vkey` when present. It checks
`VKEY` and `CONFIG_HASH` on the live vault at the confirmed cutoff before
opening the journal. Both `BRIDGE_RETURN_VAULT_CMD` and
`BRIDGE_RETURN_EVENTS_CMD` are required for live proving. Every proving
snapshot checks the vault identity and reconstructed root at its own log
cutoff. The standard EVM relayer is `contracts/tron/scripts/relayer-eth.js`.
See the [service setup and watcher contract](crates/service/README.md) and
[operating procedure](../docs/OPERATIONS.md) for the mode-specific settings.
