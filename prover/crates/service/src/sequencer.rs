//! S2/S3 chain-sync seam — reconstruct the vault's replay accumulator from its
//! on-chain settlement events so the prover builds each batch on top of the
//! vault's **current** `spentRoot` (not a stale/empty one).
//!
//! Without this, intake assembles every batch against an empty accumulator
//! (`spent_root_old = 0`), and `fulfillBatch` reverts with `vault: stale root`
//! the moment the vault has settled even one prior batch. The accumulator math
//! lives in `bridge_return_host::s2`; this module only owns the seam that feeds
//! it the on-chain event log.
//!
//! Pluggable (like the S4 {Submitter}) so a JS relayer, or a future in-process
//! EVM client, drops in without touching the queue:
//!  - `none` (default): no watcher — treats the vault as pristine
//!    (`spent_root = 0`). Correct only for a fresh vault / fixtures / tests.
//!  - `command`: runs `BRIDGE_RETURN_EVENTS_CMD`, which must print the settlement
//!    log JSON on stdout: `{ "batches": [{ nullifiers, spent_root_old,
//!    spent_root_new, txid }], "spent_root": <live vault spentRoot> }` — exactly what
//!    `relayer-eth.js events` emits.
//!
//! `BRIDGE_RETURN_VAULT_CMD` reads only the confirmed vault's config hash and
//! program key at startup, so a historical log outage does not block recovery.
//!
//! A second command, `BRIDGE_RETURN_CONFIRM_CMD`, confirms releases the service holds no
//! receipt for against a source other than the one the log came from (see
//! [`ChainEvents::confirm_releases`]). A third, `BRIDGE_RETURN_RECEIPT_CMD`, reads a
//! settlement transaction the relayer broadcast without seeing it settle (see
//! [`ChainEvents::settlement`]).

use bridge_return_host::s2::{
    parse_settled_log, rebuild_verified, RebuiltAccumulator, SettledBatch, SettledLog,
};
use nix::{
    errno::Errno,
    sys::signal::{killpg, Signal},
    unistd::Pid,
};
use serde::{Deserialize, Serialize};
use std::time::Duration;

use crate::submitter::run_with_stdin;

/// Chain-sync backend for the accumulator.
#[derive(Clone)]
pub struct ChainEvents {
    backend: Backend,
    vault: Option<String>,
    confirm: Option<String>,
    receipt: Option<String>,
    timeout: Duration,
    expected_config_hash: Option<[u8; 32]>,
    expected_vkey: Option<[u8; 32]>,
    /// Always `rebuild_verified`, except in tests that hold a rebuild in flight.
    rebuild: Rebuild,
}

type Rebuild = fn(&SettledLog) -> bridge_return_host::Result<RebuiltAccumulator>;

/// What the receipt command read of a settlement transaction, through the RPC the log comes
/// from.
#[derive(Clone, Debug, Eq, PartialEq, Deserialize)]
pub struct Settlement {
    pub txid: String,
    pub state: SettlementState,
    /// How deep the transaction is mined; 0 when it is not.
    #[serde(default)]
    pub confirmations: u64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SettlementState {
    /// Mined, succeeded, and as deep as the settlement confirmations ask.
    Confirmed,
    /// Known to the node but not mined yet, or mined but not yet that deep.
    Pending,
    /// Mined and failed, as deep as the settlement confirmations ask.
    Reverted,
    /// Neither mined nor known to the node.
    Unknown,
}

#[derive(Deserialize)]
struct Settlements {
    settlements: Vec<Settlement>,
}

/// A release the vault's log shows: a spent nullifier and the transaction it names.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct Release {
    pub nullifier: String,
    pub txid: String,
}

/// What the confirmation command found: the releases it confirmed, and why it did not
/// confirm the rest.
#[derive(Clone, Debug, Default, Eq, PartialEq, Deserialize)]
pub struct Confirmations {
    #[serde(default)]
    pub confirmed: Vec<Release>,
    #[serde(default)]
    pub unconfirmed: Vec<Unconfirmed>,
}

#[derive(Clone, Debug, Eq, PartialEq, Deserialize)]
pub struct Unconfirmed {
    pub nullifier: String,
    pub txid: String,
    #[serde(default)]
    pub reason: String,
}

impl Release {
    fn is(&self, nullifier: &str, txid: &str) -> bool {
        self.nullifier.eq_ignore_ascii_case(nullifier) && self.txid.eq_ignore_ascii_case(txid)
    }
}

impl Confirmations {
    /// `Ok` only for a release confirmed exactly as asked: the same nullifier in the same
    /// transaction. Otherwise the reason the source gave, or that it gave none.
    pub fn verdict(&self, release: &Release) -> Result<(), String> {
        if self
            .confirmed
            .iter()
            .any(|c| c.is(&release.nullifier, &release.txid))
        {
            return Ok(());
        }
        Err(self
            .unconfirmed
            .iter()
            .find(|u| {
                u.nullifier.eq_ignore_ascii_case(&release.nullifier)
                    && u.txid.eq_ignore_ascii_case(&release.txid)
            })
            .map(|u| u.reason.clone())
            .filter(|reason| !reason.is_empty())
            .unwrap_or_else(|| "the confirmation source did not confirm it".to_string()))
    }
}

#[derive(Clone)]
enum Backend {
    None,
    Command(String),
}

impl ChainEvents {
    /// Build from `BRIDGE_RETURN_EVENTS_CMD` (a shell command; empty/unset = `none`),
    /// `BRIDGE_RETURN_VAULT_CMD`, `BRIDGE_RETURN_CONFIRM_CMD` and `BRIDGE_RETURN_RECEIPT_CMD`.
    pub fn from_env() -> Self {
        let command = |key: &str| std::env::var(key).ok().filter(|cmd| !cmd.trim().is_empty());
        let backend = match command("BRIDGE_RETURN_EVENTS_CMD") {
            Some(cmd) => Backend::Command(cmd),
            None => Backend::None,
        };
        Self {
            backend,
            vault: command("BRIDGE_RETURN_VAULT_CMD"),
            confirm: command("BRIDGE_RETURN_CONFIRM_CMD"),
            receipt: command("BRIDGE_RETURN_RECEIPT_CMD"),
            timeout: Duration::from_secs(600),
            expected_config_hash: None,
            expected_vkey: None,
            rebuild: rebuild_verified,
        }
    }

    pub fn none() -> Self {
        Self {
            backend: Backend::None,
            vault: None,
            confirm: None,
            receipt: None,
            timeout: Duration::from_secs(600),
            expected_config_hash: None,
            expected_vkey: None,
            rebuild: rebuild_verified,
        }
    }

    pub fn with_timeout(self, timeout: Duration) -> Self {
        Self { timeout, ..self }
    }

    pub fn with_deployment_config(mut self, config_hash: [u8; 32]) -> Self {
        self.expected_config_hash = Some(config_hash);
        self
    }

    pub fn with_program_vkey(mut self, vkey: &str) -> Result<Self, ChainSyncError> {
        self.expected_vkey = Some(crate::store::parse_hex32(vkey).ok_or_else(|| {
            ChainSyncError::Decode("the guest key command did not return a 32-byte key".into())
        })?);
        Ok(self)
    }

    /// Check the live vault's deployment and program identity before startup.
    pub async fn check_vault(&self) -> Result<(), ChainSyncError> {
        let cmd = self.vault.as_deref().ok_or(ChainSyncError::NoVaultSource)?;
        let metadata = read_command_json(cmd, self.timeout).await?;
        self.check_identity(
            metadata["config_hash"].as_str().and_then(crate::store::parse_hex32),
            metadata["vkey"].as_str().and_then(crate::store::parse_hex32),
        )
    }

    /// Whether a live watcher is configured — `false` means the vault is assumed
    /// pristine, which is only safe for a fresh deployment.
    pub fn is_live(&self) -> bool {
        matches!(self.backend, Backend::Command(_))
    }

    /// What this seam does, for `/health` and startup logs.
    pub fn label(&self) -> &'static str {
        match self.backend {
            Backend::None => "none (vault assumed pristine)",
            Backend::Command(_) => "command",
        }
    }

    /// How releases the service did not see settle are confirmed, for startup logs.
    pub fn confirm_label(&self) -> &'static str {
        match self.confirm {
            None => "none (a release the service holds no receipt for never settles a return)",
            Some(_) => "command",
        }
    }

    /// How a settlement broadcast without a receipt is looked up, for startup logs.
    pub fn receipt_label(&self) -> &'static str {
        match self.receipt {
            None => {
                "none (a settlement broadcast without a receipt settles only from the vault log, \
                 and one that never lands is never failed)"
            }
            Some(_) => "command",
        }
    }

    /// Whether a second source is configured to confirm releases through.
    pub fn confirms(&self) -> bool {
        self.confirm.is_some()
    }

    /// Run the confirmation and receipt commands, where configured, on nothing to check: a
    /// command that cannot run (a missing or repeated RPC URL, a script that does not start)
    /// fails here, at startup, instead of on every release it is asked about.
    pub async fn check_commands(&self) -> Result<(), String> {
        if let Some(cmd) = &self.confirm {
            let output = self
                .run_json(cmd, serde_json::json!({ "releases": [] }))
                .await
                .map_err(|e| format!("BRIDGE_RETURN_CONFIRM_CMD cannot run: {e}"))?;
            serde_json::from_str::<Confirmations>(output.trim()).map_err(|e| {
                format!(
                    "BRIDGE_RETURN_CONFIRM_CMD answered no releases with something else ({e}): {}",
                    snippet(output.trim())
                )
            })?;
        }
        if let Some(cmd) = &self.receipt {
            let output = self
                .run_json(cmd, serde_json::json!({ "txids": [] }))
                .await
                .map_err(|e| format!("BRIDGE_RETURN_RECEIPT_CMD cannot run: {e}"))?;
            serde_json::from_str::<Settlements>(output.trim()).map_err(|e| {
                format!("BRIDGE_RETURN_RECEIPT_CMD answered no transactions with something else ({e}): {}", snippet(output.trim()))
            })?;
        }
        Ok(())
    }

    /// Read the settlement transaction `txid` through the RPC the log comes from:
    /// `{"txids": [txid]}` on stdin, `{"settlements": [{txid, state, confirmations}]}` on
    /// stdout.
    pub async fn settlement(&self, txid: &str) -> Result<Settlement, ChainSyncError> {
        let Some(cmd) = &self.receipt else {
            return Err(ChainSyncError::NoReceiptSource);
        };
        let stdout = self
            .run_json(cmd, serde_json::json!({ "txids": [txid] }))
            .await?;
        let answer: Settlements = serde_json::from_str(stdout.trim()).map_err(|e| {
            ChainSyncError::Decode(format!(
                "receipt command stdout is not the expected JSON ({e}); got: {}",
                snippet(stdout.trim()),
            ))
        })?;
        answer
            .settlements
            .into_iter()
            .find(|s| s.txid.eq_ignore_ascii_case(txid))
            .ok_or_else(|| {
                ChainSyncError::Decode(format!("receipt command said nothing about {txid}"))
            })
    }

    async fn run_json(
        &self,
        cmd: &str,
        input: serde_json::Value,
    ) -> Result<String, ChainSyncError> {
        let output = run_with_stdin(cmd, input.to_string().as_bytes(), self.timeout)
            .await
            .map_err(ChainSyncError::Spawn)?;
        if !output.status.success() {
            return Err(ChainSyncError::CommandFailed {
                status: output.status.to_string(),
                stderr: String::from_utf8_lossy(&output.stderr).trim().to_string(),
            });
        }
        Ok(String::from_utf8_lossy(&output.stdout).into_owned())
    }

    /// Ask the confirmation command, which reads a source other than the events
    /// command's, whether each release happened: `{"releases": [{nullifier, txid}]}` on
    /// stdin, `{"confirmed": [{nullifier, txid}], "unconfirmed": [{nullifier, txid,
    /// reason}]}` on stdout. Only an exact match in `confirmed` confirms a release.
    pub async fn confirm_releases(
        &self,
        releases: &[Release],
    ) -> Result<Confirmations, ChainSyncError> {
        let Some(cmd) = &self.confirm else {
            return Err(ChainSyncError::NoConfirmationSource);
        };
        let stdout = self
            .run_json(cmd, serde_json::json!({ "releases": releases }))
            .await?;
        serde_json::from_str(stdout.trim()).map_err(|e| {
            ChainSyncError::Decode(format!(
                "confirm command stdout is not the expected JSON ({e}); got: {}",
                snippet(stdout.trim()),
            ))
        })
    }

    /// Fetch the current settlement log and rebuild the accumulator, verifying the
    /// reconstructed root against the vault's `spentRoot` at the watcher's log cutoff.
    /// The returned accumulator's `spent_root` equals the value the
    /// vault will check `spent_root_old` against in `fulfillBatch`.
    ///
    /// The rebuild hashes every spent nullifier's path, so it runs on the blocking pool:
    /// on a runtime worker it holds that worker for as long as it takes, and when the
    /// worker is the one that last drove the I/O driver nothing accepts a connection or
    /// reads a socket meanwhile.
    pub async fn synced_accumulator(
        &self,
        known: Vec<SettledBatch>,
    ) -> Result<RebuiltAccumulator, ChainSyncError> {
        let mut log = self.fetch_log().await?;
        log.batches.extend(known);
        let rebuild = self.rebuild;
        tokio::task::spawn_blocking(move || rebuild(&log))
            .await
            .map_err(|e| {
                ChainSyncError::Rebuild(format!("accumulator rebuild did not finish: {e}"))
            })?
            .map_err(|e| ChainSyncError::Rebuild(e.to_string()))
    }

    async fn fetch_log(&self) -> Result<SettledLog, ChainSyncError> {
        match &self.backend {
            // No watcher: pristine vault. `rebuild_verified` over an empty log
            // yields `spent_root = 0` with no on-chain assertion.
            Backend::None => Ok(SettledLog::default()),
            Backend::Command(cmd) => {
                let json = read_command_json(cmd, self.timeout).await?;
                let log = parse_settled_log(&json).map_err(|e| ChainSyncError::Decode(e.to_string()))?;
                if log.on_chain_spent_root.is_none() {
                    return Err(ChainSyncError::Decode("events command must report spent_root at the log cutoff".into()));
                }
                self.check_identity(log.config_hash, log.vkey)?;
                Ok(log)
            }
        }
    }

    fn check_identity(
        &self,
        config_hash: Option<[u8; 32]>,
        vkey: Option<[u8; 32]>,
    ) -> Result<(), ChainSyncError> {
        if self.expected_config_hash.is_some() && self.expected_config_hash != config_hash {
            return Err(ChainSyncError::Decode("config_hash does not match the pinned vault".into()));
        }
        if self.expected_vkey.is_some() && self.expected_vkey != vkey {
            return Err(ChainSyncError::Decode("VKEY does not match the running guest".into()));
        }
        Ok(())
    }
}

/// Rebuild the accumulator directly from an explicit batch list (fixtures/tests).
pub fn rebuild_accumulator(
    batches: &[bridge_return_host::s2::SettledBatch],
) -> bridge_return_host::Result<RebuiltAccumulator> {
    bridge_return_host::s2::rebuild(batches)
}

/// Keep the group armed while a watcher is running, including if its future is cancelled.
struct WatcherProcessGroup(Option<Pid>);

impl WatcherProcessGroup {
    fn terminate(&mut self) {
        if let Some(group) = self.0.take() {
            match killpg(group, Signal::SIGKILL) {
                Ok(()) | Err(Errno::ESRCH) => {}
                Err(err) => tracing::warn!(%group, %err, "could not kill watcher process group"),
            }
        }
    }
}

impl Drop for WatcherProcessGroup {
    fn drop(&mut self) {
        self.terminate();
    }
}

async fn read_command_json(
    cmd: &str,
    timeout: Duration,
) -> Result<serde_json::Value, ChainSyncError> {
    use std::process::Stdio;
    use tokio::io::AsyncReadExt;

    let mut child = tokio::process::Command::new("sh")
        .arg("-c")
        .arg(cmd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0)
        .kill_on_drop(true)
        .spawn()
        .map_err(|e| ChainSyncError::Spawn(e.to_string()))?;
    let mut group = WatcherProcessGroup(child.id().map(|pid| Pid::from_raw(pid as i32)));
    let mut stdout = child.stdout.take().expect("watcher stdout is piped");
    let mut stderr = child.stderr.take().expect("watcher stderr is piped");
    let mut output = Vec::new();
    let mut errors = Vec::new();
    let status = {
        // Drain both pipes concurrently. Reap the shell only after EOF so its PID
        // still identifies the group if a descendant holds a pipe open after it exits.
        let collect = async {
            tokio::try_join!(
                stdout.read_to_end(&mut output),
                stderr.read_to_end(&mut errors)
            )?;
            child.wait().await
        };
        tokio::pin!(collect);
        match tokio::time::timeout(timeout, &mut collect).await {
            Ok(result) => {
                let status = result.map_err(|e| ChainSyncError::Spawn(e.to_string()))?;
                group.0 = None;
                status
            }
            Err(_) => {
                group.terminate();
                // Give killed processes time to close inherited pipes and reap the
                // shell before publishing the error; never let cleanup hang the cache.
                if !matches!(
                    tokio::time::timeout(Duration::from_secs(1), &mut collect).await,
                    Ok(Ok(_))
                ) {
                    tracing::warn!("watcher process group cleanup did not finish");
                }
                return Err(ChainSyncError::Spawn(format!(
                    "chain command timed out after {}s",
                    timeout.as_secs()
                )));
            }
        }
    };

    if !status.success() {
        return Err(ChainSyncError::CommandFailed {
            status: status.to_string(),
            stderr: String::from_utf8_lossy(&errors).trim().to_string(),
        });
    }

    let stdout = String::from_utf8_lossy(&output);
    serde_json::from_str(stdout.trim()).map_err(|e| {
        ChainSyncError::Decode(format!(
            "chain command stdout is not valid JSON ({e}); got: {}",
            snippet(stdout.trim()),
        ))
    })
}

fn snippet(s: &str) -> String {
    if s.len() <= 200 {
        s.to_string()
    } else {
        format!("{}…", &s[..200])
    }
}

#[derive(Debug, thiserror::Error)]
pub enum ChainSyncError {
    #[error("spawn chain command failed: {0}")]
    Spawn(String),
    #[error("chain command exited {status}: {stderr}")]
    CommandFailed { status: String, stderr: String },
    #[error("chain response decode failed: {0}")]
    Decode(String),
    #[error("{0}")]
    Rebuild(String),
    #[error("no vault identity source is configured (BRIDGE_RETURN_VAULT_CMD)")]
    NoVaultSource,
    #[error("no confirmation source is configured (BRIDGE_RETURN_CONFIRM_CMD)")]
    NoConfirmationSource,
    #[error("no receipt command is configured (BRIDGE_RETURN_RECEIPT_CMD)")]
    NoReceiptSource,
}

impl ChainSyncError {
    /// The log could not be read at all: the command did not start, timed out or exited
    /// non-zero, which is what one failed RPC request makes it do. A log that was read but
    /// does not decode or does not reproduce the vault's root is not this.
    pub fn is_unavailable(&self) -> bool {
        matches!(self, Self::Spawn(_) | Self::CommandFailed { .. })
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::Instant;

    use super::*;

    fn events(cmd: &str) -> ChainEvents {
        ChainEvents {
            backend: Backend::Command(cmd.to_string()),
            ..ChainEvents::none().with_timeout(Duration::from_secs(5))
        }
    }

    fn accumulator_router(chain_events: ChainEvents) -> axum::Router {
        crate::router(crate::AppState {
            config: crate::config::ServiceConfig::default(),
            store: crate::store::ReturnStore::memory(Default::default()),
            clock: crate::clock::Clock::default(),
            intake: None,
            chain_events,
            drain: crate::shutdown::Drain::default(),
            submits: false,
        })
    }

    async fn accumulator_request(app: axum::Router) -> axum::response::Response {
        use tower::ServiceExt;
        app.oneshot(
            axum::http::Request::get("/accumulator")
                .body(axum::body::Body::empty())
                .unwrap(),
        )
        .await
        .unwrap()
    }

    async fn accumulator_response(app: axum::Router) -> axum::http::StatusCode {
        accumulator_request(app).await.status()
    }

    #[tokio::test]
    async fn concurrent_accumulator_requests_share_one_events_invocation() {
        let dir = tempfile::tempdir().unwrap();
        let calls = dir.path().join("calls");
        let command = format!(
            "echo call >> '{}'; sleep 0.1; echo '{{\"batches\":[],\"spent_root\":\"{}\"}}'",
            calls.display(),
            "00".repeat(32)
        );
        let app = accumulator_router(events(&command));
        let requests: Vec<_> = (0..32)
            .map(|_| tokio::spawn(accumulator_response(app.clone())))
            .collect();
        for request in requests {
            assert_eq!(request.await.unwrap(), axum::http::StatusCode::OK);
        }
        assert_eq!(
            accumulator_response(app.clone()).await,
            axum::http::StatusCode::OK
        );
        assert_eq!(std::fs::read_to_string(&calls).unwrap().lines().count(), 1);

        tokio::time::sleep(Duration::from_secs(3)).await;
        assert_eq!(accumulator_response(app).await, axum::http::StatusCode::OK);
        assert_eq!(std::fs::read_to_string(&calls).unwrap().lines().count(), 2);
    }

    #[tokio::test]
    async fn excess_accumulator_requests_are_refused_without_waiting() {
        use std::{
            future::{poll_fn, Future},
            task::Poll,
        };

        let dir = tempfile::tempdir().unwrap();
        let calls = dir.path().join("calls");
        let release = dir.path().join("release");
        let command = format!(
            "echo call >> '{}'; while [ ! -e '{}' ]; do sleep 0.02; done; echo '{{\"batches\":[],\"spent_root\":\"{}\"}}'",
            calls.display(), release.display(), "00".repeat(32)
        );
        let app = accumulator_router(events(&command));
        let mut requests = Vec::new();
        // Poll each request to its first suspension so all 64 have taken a permit.
        for _ in 0..64 {
            let mut request = Box::pin(accumulator_response(app.clone()));
            assert!(poll_fn(|cx| Poll::Ready(request.as_mut().poll(cx)))
                .await
                .is_pending());
            requests.push(request);
        }
        let response =
            tokio::time::timeout(Duration::from_millis(200), accumulator_request(app.clone()))
                .await
                .expect("overload waited for the watcher");
        assert_eq!(
            response.status(),
            axum::http::StatusCode::SERVICE_UNAVAILABLE
        );
        assert_eq!(response.headers()[axum::http::header::RETRY_AFTER], "3");
        let body = axum::body::to_bytes(response.into_body(), 4096)
            .await
            .unwrap();
        let error: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(error["error"]["code"], "accumulator_busy");
        std::fs::write(&release, "").unwrap();
        for request in requests {
            assert_eq!(request.await, axum::http::StatusCode::OK);
        }
        assert_eq!(accumulator_response(app).await, axum::http::StatusCode::OK);
        assert_eq!(std::fs::read_to_string(&calls).unwrap().lines().count(), 1);
    }

    #[tokio::test]
    async fn cancelling_the_initiating_accumulator_request_does_not_cancel_refresh() {
        let dir = tempfile::tempdir().unwrap();
        let calls = dir.path().join("calls");
        let release = dir.path().join("release");
        let command = format!(
            "echo call >> '{}'; while [ ! -e '{}' ]; do sleep 0.02; done; echo '{{\"batches\":[],\"spent_root\":\"{}\"}}'",
            calls.display(), release.display(), "00".repeat(32)
        );
        let app = accumulator_router(events(&command));
        let first = tokio::spawn(accumulator_response(app.clone()));
        tokio::time::timeout(Duration::from_secs(2), async {
            while !calls.exists() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        first.abort();
        assert!(first.await.unwrap_err().is_cancelled());
        let second = tokio::spawn(accumulator_response(app.clone()));
        std::fs::write(&release, "").unwrap();
        assert_eq!(second.await.unwrap(), axum::http::StatusCode::OK);
        assert_eq!(accumulator_response(app).await, axum::http::StatusCode::OK);
        assert_eq!(std::fs::read_to_string(&calls).unwrap().lines().count(), 1);
    }

    #[tokio::test]
    async fn failed_accumulator_refresh_is_shared_and_does_not_block_batch_sync() {
        let dir = tempfile::tempdir().unwrap();
        let marker = dir.path().join("started");
        let command = format!(
            "if mkdir '{}' 2>/dev/null; then sleep 3; exit 1; fi; echo '{{\"batches\":[],\"spent_root\":\"{}\"}}'",
            marker.display(), "00".repeat(32)
        );
        let chain = events(&command);
        let app = accumulator_router(chain.clone());
        let first = tokio::spawn(accumulator_response(app.clone()));
        tokio::time::timeout(Duration::from_secs(2), async {
            while !marker.exists() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        let second = tokio::spawn(accumulator_response(app.clone()));
        let current =
            tokio::time::timeout(Duration::from_secs(2), chain.synced_accumulator(Vec::new()))
                .await
                .expect("batch sync was blocked by the HTTP refresh")
                .unwrap();
        assert_eq!(current.spent_root, [0; 32]);
        for request in [first, second] {
            assert_eq!(
                request.await.unwrap(),
                axum::http::StatusCode::SERVICE_UNAVAILABLE
            );
        }
        assert_eq!(
            accumulator_response(app.clone()).await,
            axum::http::StatusCode::SERVICE_UNAVAILABLE
        );
        tokio::time::sleep(Duration::from_secs(3)).await;
        assert_eq!(accumulator_response(app).await, axum::http::StatusCode::OK);
    }

    fn reading(cmd: &str) -> ChainEvents {
        ChainEvents {
            receipt: Some(cmd.to_string()),
            ..ChainEvents::none().with_timeout(Duration::from_secs(5))
        }
    }

    #[tokio::test]
    async fn live_snapshot_rejects_a_different_vault_with_the_same_root() {
        let root = "00".repeat(32);
        let other_vault = "01".repeat(32);
        let command = format!(r#"echo '{{"batches":[],"spent_root":"{root}","config_hash":"{other_vault}"}}'"#);
        let err = events(&command).with_deployment_config([2; 32]).synced_accumulator(Vec::new()).await.unwrap_err();
        assert!(err.to_string().contains("does not match the pinned vault"));
        assert!(events(&command).with_deployment_config([1; 32]).synced_accumulator(Vec::new()).await.is_ok());
    }

    #[tokio::test]
    async fn empty_vault_with_the_previous_guest_key_is_refused_before_proving() {
        let v5 = include_str!("../../../guest-elf/bridge-return-sp1-guest.vkey").trim();
        let grouped_v4 = "0x00cd216b3826016ad56cb35032fdf4e4e4e104f8c293992974f5e6382426a293";
        let chain = |vkey: Option<&str>| {
            let metadata = serde_json::json!({
                "config_hash": "01".repeat(32), "vkey": vkey,
            });
            let mut log = metadata.clone();
            log["batches"] = serde_json::json!([]);
            log["spent_root"] = serde_json::json!("00".repeat(32));
            let mut chain = events(&format!("echo '{log}'"));
            chain.vault = Some(format!("echo '{metadata}'"));
            chain.with_deployment_config([1; 32]).with_program_vkey(v5).unwrap()
        };
        for vkey in [Some(grouped_v4), None] {
            let chain = chain(vkey);
            let start = chain.check_vault().await.unwrap_err();
            assert!(start.to_string().contains("VKEY does not match the running guest"));
            assert!(chain.synced_accumulator(Vec::new()).await.is_err());
        }
        let current = chain(Some(v5));
        assert!(current.check_vault().await.is_ok());
        assert_eq!(current.synced_accumulator(Vec::new()).await.unwrap().spent_root, [0; 32]);
        let err = current.with_deployment_config([2; 32]).check_vault().await.unwrap_err();
        assert!(err.to_string().contains("config_hash does not match the pinned vault"));
    }

    #[tokio::test]
    async fn live_snapshot_requires_a_vault_root_at_the_log_cutoff() {
        let err = events(r#"echo '{"batches":[]}'"#).synced_accumulator(Vec::new()).await.unwrap_err();
        assert!(err.to_string().contains("must report spent_root"));
    }

    #[tokio::test]
    async fn a_settlement_is_read_as_the_receipt_command_reports_it() {
        let settlement = reading(
            r#"grep -qF '{"txids":["0xaa"]}' && echo '{"settlements":[{"txid":"0xbb","state":"confirmed","confirmations":12},{"txid":"0xAA","state":"pending","confirmations":3}]}'"#,
        )
        .settlement("0xaa")
        .await
        .unwrap();
        assert_eq!(settlement.state, SettlementState::Pending);
        assert_eq!(settlement.confirmations, 3);

        let err = reading(r#"cat >/dev/null; echo '{"settlements":[]}'"#)
            .settlement("0xaa")
            .await
            .unwrap_err();
        assert!(matches!(err, ChainSyncError::Decode(_)), "{err}");
        let err = reading("cat >/dev/null; echo 'rate limited' >&2; exit 1")
            .settlement("0xaa")
            .await
            .unwrap_err();
        assert!(err.is_unavailable(), "{err}");
        let err = ChainEvents::none().settlement("0xaa").await.unwrap_err();
        assert!(matches!(err, ChainSyncError::NoReceiptSource), "{err}");
    }

    #[tokio::test]
    async fn a_confirmation_or_receipt_command_that_cannot_run_is_found_at_startup() {
        assert_eq!(ChainEvents::none().check_commands().await, Ok(()));
        let working = ChainEvents {
            confirm: Some(
                r#"grep -qF '{"releases":[]}' && echo '{"confirmed":[],"unconfirmed":[]}'"#
                    .to_string(),
            ),
            receipt: Some(r#"grep -qF '{"txids":[]}' && echo '{"settlements":[]}'"#.to_string()),
            ..ChainEvents::none().with_timeout(Duration::from_secs(5))
        };
        assert_eq!(working.check_commands().await, Ok(()));

        let err = confirming(
            "cat >/dev/null; echo 'ETH_CONFIRM_RPC_URL not set: no second RPC' >&2; exit 1",
        )
        .check_commands()
        .await
        .unwrap_err();
        assert!(err.contains("BRIDGE_RETURN_CONFIRM_CMD"), "{err}");
        assert!(err.contains("ETH_CONFIRM_RPC_URL not set"), "{err}");
        let err = reading("cat >/dev/null; echo usage")
            .check_commands()
            .await
            .unwrap_err();
        assert!(err.contains("BRIDGE_RETURN_RECEIPT_CMD"), "{err}");
    }

    fn confirming(cmd: &str) -> ChainEvents {
        ChainEvents {
            confirm: Some(cmd.to_string()),
            ..ChainEvents::none().with_timeout(Duration::from_secs(5))
        }
    }

    fn release(nullifier: &str, txid: &str) -> Release {
        Release {
            nullifier: nullifier.to_string(),
            txid: txid.to_string(),
        }
    }

    #[tokio::test]
    async fn only_a_release_confirmed_in_the_same_transaction_is_confirmed() {
        let confirmations = confirming(
            r#"grep -qF '"txid":"0xaa"' && echo '{"confirmed":[{"nullifier":"0x01","txid":"0xAA"},{"nullifier":"0x02","txid":"0xcc"}],"unconfirmed":[{"nullifier":"0x03","txid":"0xbb","reason":"no such transaction"}]}'"#,
        )
        .confirm_releases(&[release("0x01", "0xaa"), release("0x02", "0xbb")])
        .await
        .unwrap();
        assert_eq!(confirmations.verdict(&release("0x01", "0xaa")), Ok(()));
        assert!(confirmations.verdict(&release("0x02", "0xbb")).is_err());
        assert_eq!(
            confirmations.verdict(&release("0x03", "0xbb")),
            Err("no such transaction".to_string())
        );
    }

    #[tokio::test]
    async fn without_a_confirmation_command_nothing_is_confirmed() {
        let err = ChainEvents::none()
            .confirm_releases(&[release("0x01", "0xaa")])
            .await
            .unwrap_err();
        assert!(matches!(err, ChainSyncError::NoConfirmationSource), "{err}");
        let err = confirming("cat >/dev/null; echo 'ETH_CONFIRM_RPC_URL not set' >&2; exit 1")
            .confirm_releases(&[release("0x01", "0xaa")])
            .await
            .unwrap_err();
        assert!(err.to_string().contains("ETH_CONFIRM_RPC_URL"), "{err}");
        let err = confirming("cat >/dev/null; echo nope")
            .confirm_releases(&[release("0x01", "0xaa")])
            .await
            .unwrap_err();
        assert!(matches!(err, ChainSyncError::Decode(_)), "{err}");
    }

    #[tokio::test]
    async fn a_command_that_cannot_reach_the_chain_leaves_the_log_unavailable() {
        let err = events("echo 'request timeout' >&2; exit 1")
            .synced_accumulator(Vec::new())
            .await
            .unwrap_err();
        assert!(err.is_unavailable(), "{err}");
        let err = events("sleep 5")
            .with_timeout(Duration::from_millis(200))
            .synced_accumulator(Vec::new())
            .await
            .unwrap_err();
        assert!(err.is_unavailable(), "{err}");
    }

    fn recorded_pid(path: &std::path::Path) -> Pid {
        Pid::from_raw(
            std::fs::read_to_string(path)
                .unwrap()
                .trim()
                .parse()
                .unwrap(),
        )
    }

    async fn assert_watcher_processes_gone(pids: &[Pid]) {
        use nix::sys::signal::kill;

        tokio::time::timeout(Duration::from_secs(2), async {
            while pids.iter().any(|&pid| kill(pid, None) != Err(Errno::ESRCH)) {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("watcher process group survived cleanup");
    }

    #[tokio::test]
    async fn watcher_timeout_kills_the_direct_child() {
        let dir = tempfile::tempdir().unwrap();
        let pid_file = dir.path().join("pid");
        let command = format!("echo $$ > '{}'; exec sleep 30", pid_file.display());
        let err = events(&command)
            .with_timeout(Duration::from_secs(1))
            .synced_accumulator(Vec::new())
            .await
            .unwrap_err();
        assert!(err.to_string().contains("timed out"));
        assert_watcher_processes_gone(&[recorded_pid(&pid_file)]).await;
    }

    #[tokio::test]
    async fn timed_out_watcher_grandchild_is_gone_before_next_refresh() {
        let dir = tempfile::tempdir().unwrap();
        let shell_pid = dir.path().join("shell");
        let child_pid = dir.path().join("child");
        // The shell exits while sleep still holds its output pipes open. The next
        // invocation refuses to supply a snapshot if that child is still alive.
        let command = format!(
            "if [ ! -e '{child}' ]; then sleep 30 & echo $! > '{child}'; echo $$ > '{shell}'; exit 0; fi; \
             if kill -0 \"$(cat '{child}')\" 2>/dev/null; then exit 9; fi; \
             echo '{{\"batches\":[],\"spent_root\":\"{root}\"}}'",
            child = child_pid.display(), shell = shell_pid.display(), root = "00".repeat(32)
        );
        let app = accumulator_router(events(&command).with_timeout(Duration::from_secs(1)));
        let response =
            tokio::time::timeout(Duration::from_secs(3), accumulator_request(app.clone()))
                .await
                .expect("timed-out watcher held the cache");
        assert_eq!(
            response.status(),
            axum::http::StatusCode::SERVICE_UNAVAILABLE
        );
        let body = axum::body::to_bytes(response.into_body(), 4096)
            .await
            .unwrap();
        assert!(String::from_utf8_lossy(&body).contains("timed out"));
        assert_watcher_processes_gone(&[recorded_pid(&shell_pid), recorded_pid(&child_pid)]).await;
        tokio::time::sleep(Duration::from_secs(3)).await;
        assert_eq!(
            tokio::time::timeout(Duration::from_secs(3), accumulator_response(app))
                .await
                .expect("next accumulator refresh was blocked"),
            axum::http::StatusCode::OK
        );
    }

    #[tokio::test]
    async fn dropping_watcher_future_kills_its_process_group() {
        let dir = tempfile::tempdir().unwrap();
        let shell_pid = dir.path().join("shell");
        let child_pid = dir.path().join("child");
        let command = format!(
            "echo $$ > '{}'; sleep 30 & echo $! > '{}'; wait",
            shell_pid.display(),
            child_pid.display()
        );
        let watcher =
            tokio::spawn(async move { events(&command).synced_accumulator(Vec::new()).await });
        tokio::time::timeout(Duration::from_secs(2), async {
            while std::fs::read_to_string(&child_pid)
                .ok()
                .and_then(|pid| pid.trim().parse::<i32>().ok())
                .is_none()
            {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        watcher.abort();
        assert!(watcher.await.unwrap_err().is_cancelled());
        assert_watcher_processes_gone(&[recorded_pid(&shell_pid), recorded_pid(&child_pid)]).await;
    }

    #[tokio::test]
    async fn a_log_that_was_read_but_is_unusable_is_not_unavailable() {
        let err = events("echo nope")
            .synced_accumulator(Vec::new())
            .await
            .unwrap_err();
        assert!(matches!(err, ChainSyncError::Decode(_)), "{err}");
        assert!(!err.is_unavailable());
        let root = format!("0x{}", "01".repeat(32));
        let err = events(&format!(r#"echo '{{"batches":[],"spent_root":"{root}"}}'"#))
            .synced_accumulator(Vec::new())
            .await
            .unwrap_err();
        assert!(matches!(err, ChainSyncError::Rebuild(_)), "{err}");
        assert!(!err.is_unavailable());
    }

    static REBUILDING: AtomicBool = AtomicBool::new(false);
    static HEALTH_ANSWERED: AtomicBool = AtomicBool::new(false);

    /// A rebuild that does not finish until `/health` has answered, or five seconds pass.
    fn rebuild_until_health_answers(
        log: &SettledLog,
    ) -> bridge_return_host::Result<RebuiltAccumulator> {
        REBUILDING.store(true, Ordering::SeqCst);
        let deadline = Instant::now() + Duration::from_secs(5);
        while !HEALTH_ANSWERED.load(Ordering::SeqCst) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        REBUILDING.store(false, Ordering::SeqCst);
        rebuild_verified(log)
    }

    fn get(addr: std::net::SocketAddr, path: &str) -> String {
        use std::io::{Read, Write};
        let mut stream = std::net::TcpStream::connect(addr).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(20)))
            .unwrap();
        write!(
            stream,
            "GET {path} HTTP/1.1\r\nHost: test\r\nConnection: close\r\n\r\n"
        )
        .unwrap();
        let mut response = String::new();
        stream.read_to_string(&mut response).unwrap();
        response
    }

    /// The accumulator is rebuilt after the events command's output arrives, as for every
    /// `/accumulator` request and every rescan. The server runs as the binary runs it, on
    /// the runtime's main thread, and is asked over TCP from threads of its own.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn the_api_answers_while_the_accumulator_is_rebuilt() {
        let state = crate::AppState {
            config: crate::config::ServiceConfig::default(),
            store: crate::store::ReturnStore::memory(Default::default()),
            clock: crate::clock::Clock::default(),
            intake: None,
            chain_events: ChainEvents {
                rebuild: rebuild_until_health_answers,
                ..events(r#"echo '{"batches":[],"spent_root":"0000000000000000000000000000000000000000000000000000000000000000"}'"#)
            },
            drain: crate::shutdown::Drain::default(),
            submits: false,
        };
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let probe = std::thread::spawn(move || {
            let accumulator = std::thread::spawn(move || get(addr, "/accumulator"));
            let deadline = Instant::now() + Duration::from_secs(10);
            while !REBUILDING.load(Ordering::SeqCst) {
                assert!(Instant::now() < deadline, "the rebuild never started");
                std::thread::sleep(Duration::from_millis(10));
            }
            let health = get(addr, "/health");
            let during = REBUILDING.load(Ordering::SeqCst);
            HEALTH_ANSWERED.store(true, Ordering::SeqCst);
            (health, during, accumulator.join().unwrap())
        });
        let (health, during, accumulator) = tokio::select! {
            served = axum::serve(listener, crate::router(state)) => panic!("server stopped: {served:?}"),
            probed = tokio::task::spawn_blocking(move || probe.join().unwrap()) => probed.unwrap(),
        };
        assert!(health.starts_with("HTTP/1.1 200"), "{health}");
        assert!(
            during,
            "/health answered only once the rebuild had finished"
        );
        assert!(accumulator.starts_with("HTTP/1.1 200"), "{accumulator}");
        assert!(
            accumulator.contains(&format!("0x{}", "00".repeat(32))),
            "{accumulator}"
        );
    }
}
