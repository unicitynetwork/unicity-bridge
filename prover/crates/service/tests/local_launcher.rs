#![cfg(unix)]

use bridge_return_service::config::ProveMode;
use std::fs;
use std::os::unix::fs::{symlink, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

const LEGACY_JOURNAL: &[u8] = b"legacy pending return\n";

struct Sandbox {
    dir: tempfile::TempDir,
    launcher: PathBuf,
    binary: PathBuf,
    legacy: PathBuf,
    selected: PathBuf,
    manifest: PathBuf,
}

impl Sandbox {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let launcher = root.join("prover/run-return-service.sh");
        let binary = root.join("prover/target/release/bridge-return-service");
        let legacy = root.join("prover/target/bridge-return-service/state/journal.jsonl");
        let selected = root.join("fresh state");
        let manifest = root.join("deployment.json");
        fs::create_dir_all(binary.parent().unwrap()).unwrap();
        fs::create_dir_all(legacy.parent().unwrap()).unwrap();
        fs::write(&legacy, LEGACY_JOURNAL).unwrap();
        fs::write(&launcher, include_str!("../../../run-return-service.sh")).unwrap();
        Self {
            dir,
            launcher,
            binary,
            legacy,
            selected,
            manifest,
        }
    }

    fn run(&self, manifest: Option<&Path>, state: Option<&Path>) -> Output {
        let mut command = Command::new("bash");
        command
            .arg(&self.launcher)
            .env_remove("BRIDGE_DEPLOYMENT_CONFIG")
            .env_remove("BRIDGE_RETURN_STATE_DIR")
            .env_remove("BRIDGE_CONFIG_HASH");
        if let Some(path) = manifest {
            command.env("BRIDGE_DEPLOYMENT_CONFIG", path);
        }
        if let Some(path) = state {
            command.env("BRIDGE_RETURN_STATE_DIR", path);
        }
        command.output().unwrap()
    }
}

#[test]
fn launcher_requires_explicit_manifest_and_state_paths() {
    let sandbox = Sandbox::new();
    for (manifest, expected) in [
        (None, "BRIDGE_DEPLOYMENT_CONFIG"),
        (Some(sandbox.manifest.as_path()), "BRIDGE_RETURN_STATE_DIR"),
    ] {
        let result = sandbox.run(manifest, None);
        assert!(!result.status.success());
        assert!(String::from_utf8_lossy(&result.stderr).contains(expected));
    }
    assert_eq!(fs::read(&sandbox.legacy).unwrap(), LEGACY_JOURNAL);
}

#[test]
fn launcher_passes_selected_state_to_the_binary_without_touching_legacy_journal() {
    let sandbox = Sandbox::new();
    fs::write(&sandbox.binary, b"#!/bin/sh\nset -eu\nmkdir -p \"$BRIDGE_RETURN_STATE_DIR\"\nprintf '%s' \"$BRIDGE_DEPLOYMENT_CONFIG\" >> \"$BRIDGE_RETURN_STATE_DIR/journal.jsonl\"\n").unwrap();
    fs::set_permissions(&sandbox.binary, fs::Permissions::from_mode(0o700)).unwrap();
    fs::write(&sandbox.manifest, b"{}\n").unwrap();
    let result = sandbox.run(Some(&sandbox.manifest), Some(&sandbox.selected));
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    assert_eq!(
        fs::read_to_string(sandbox.selected.join("journal.jsonl")).unwrap(),
        sandbox.manifest.to_str().unwrap()
    );
    assert_eq!(fs::read(&sandbox.legacy).unwrap(), LEGACY_JOURNAL);
}

#[test]
fn service_rejects_legacy_manifest_before_opening_either_journal() {
    let sandbox = Sandbox::new();
    symlink(env!("CARGO_BIN_EXE_bridge-return-service"), &sandbox.binary).unwrap();
    fs::write(
        &sandbox.manifest,
        include_bytes!("../../../../deployments/sepolia/sepolia-usdc.json"),
    )
    .unwrap();
    fs::write(
        sandbox.dir.path().join("bft-trustbase.testnet2.json"),
        include_bytes!("../../../../bft-trustbase.testnet2.json"),
    )
    .unwrap();
    let result = sandbox.run(Some(&sandbox.manifest), Some(&sandbox.selected));
    assert!(!result.status.success());
    assert!(String::from_utf8_lossy(&result.stderr)
        .contains("deployment config_hash must match the grouped-settlement configuration"));
    assert!(!sandbox.selected.exists());
    assert_eq!(fs::read(&sandbox.legacy).unwrap(), LEGACY_JOURNAL);
}

#[test]
fn store_refuses_unmarked_or_foreign_state_without_touching_its_journal() {
    use bridge_return_service::store::ReturnStore;
    let old = tempfile::tempdir().unwrap();
    let legacy = old.path().join("journal.jsonl");
    fs::write(&legacy, LEGACY_JOURNAL).unwrap();
    let err = ReturnStore::open_for_deployment(
        old.path(),
        [1; 32],
        ProveMode::PrecheckOnly,
        Default::default(),
        0,
    )
    .err()
    .unwrap();
    assert!(err
        .to_string()
        .contains("nonempty state directory has no bridge state marker"));
    assert_eq!(fs::read(&legacy).unwrap(), LEGACY_JOURNAL);
    assert!(!old.path().join("bridge-state-version").exists());

    let fresh = tempfile::tempdir().unwrap();
    drop(
        ReturnStore::open_for_deployment(
            fresh.path(),
            [1; 32],
            ProveMode::PrecheckOnly,
            Default::default(),
            0,
        )
        .unwrap(),
    );
    drop(
        ReturnStore::open_for_deployment(
            fresh.path(),
            [1; 32],
            ProveMode::PrecheckOnly,
            Default::default(),
            0,
        )
        .unwrap(),
    );
    let journal = fresh.path().join("journal.jsonl");
    let before = fs::read(&journal).unwrap();
    let err = ReturnStore::open_for_deployment(
        fresh.path(),
        [2; 32],
        ProveMode::PrecheckOnly,
        Default::default(),
        0,
    )
    .err()
    .unwrap();
    assert!(err
        .to_string()
        .contains("bridge state version, deployment or proving mode mismatch"));
    assert_eq!(fs::read(&journal).unwrap(), before);
}

#[test]
fn state_recovers_from_an_interrupted_first_marker_write() {
    use bridge_return_service::store::ReturnStore;

    let dir = tempfile::tempdir().unwrap();
    let staged = dir.path().join(".bridge-state-version.pending-9Az21c");
    fs::write(&staged, b"partial write").unwrap();

    drop(
        ReturnStore::open_for_deployment(
            dir.path(),
            [2; 32],
            ProveMode::PrecheckOnly,
            Default::default(),
            0,
        )
        .unwrap(),
    );
    assert!(!staged.exists());
    assert_eq!(
        fs::read_to_string(dir.path().join("bridge-state-version")).unwrap(),
        format!(
            "{} 0x{} precheck_only\n",
            bridge_return_core::BRIDGE_PROTO_VERSION,
            "02".repeat(32)
        ),
    );
    assert!(ReturnStore::open_for_deployment(
        dir.path(),
        [2; 32],
        ProveMode::PrecheckOnly,
        Default::default(),
        0
    )
    .is_ok());
}

#[test]
fn state_refuses_a_proving_mode_switch_before_replay() {
    use bridge_return_service::store::ReturnStore;
    for (original, other) in [
        (ProveMode::PrecheckOnly, ProveMode::Sp1Groth16),
        (ProveMode::Sp1Groth16, ProveMode::PrecheckOnly),
    ] {
        let dir = tempfile::tempdir().unwrap();
        drop(
            ReturnStore::open_for_deployment(dir.path(), [1; 32], original, Default::default(), 0)
                .unwrap(),
        );
        let journal = dir.path().join("journal.jsonl");
        let marker = dir.path().join("bridge-state-version");
        let before = fs::read(&journal).unwrap();
        let pin = fs::read(&marker).unwrap();
        let err =
            ReturnStore::open_for_deployment(dir.path(), [1; 32], other, Default::default(), 0)
                .err()
                .unwrap();
        assert!(err.to_string().contains("proving mode mismatch"));
        assert_eq!(fs::read(&journal).unwrap(), before);
        assert_eq!(fs::read(&marker).unwrap(), pin);
        assert!(ReturnStore::open_for_deployment(
            dir.path(),
            [1; 32],
            original,
            Default::default(),
            0
        )
        .is_ok());
    }
}

#[test]
fn state_directory_has_one_owner_until_the_last_handle_drops() {
    use bridge_return_service::store::ReturnStore;
    let dir = tempfile::tempdir().unwrap();
    let open = || {
        ReturnStore::open_for_deployment(
            dir.path(),
            [1; 32],
            ProveMode::PrecheckOnly,
            Default::default(),
            0,
        )
    };
    let owner = open().unwrap();
    let clone = owner.clone();
    drop(owner);
    let journal = dir.path().join("journal.jsonl");
    let marker = dir.path().join("bridge-state-version");
    let before = fs::read(&journal).unwrap();
    let pin = fs::read(&marker).unwrap();
    let err = open().err().unwrap();
    assert_eq!(err.kind(), std::io::ErrorKind::WouldBlock);
    assert!(err
        .to_string()
        .contains("state directory is already in use"));
    assert_eq!(fs::read(&journal).unwrap(), before);
    assert_eq!(fs::read(&marker).unwrap(), pin);
    drop(clone);
    assert!(open().is_ok());
}
