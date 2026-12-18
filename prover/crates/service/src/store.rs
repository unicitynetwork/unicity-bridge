use std::{
    fs::{self, File, OpenOptions},
    io,
    path::Path,
    sync::{Arc, Mutex},
};

use bridge_return_core::{PublicValues, ReturnLeaf, SourceLockRef};
use nix::{
    errno::Errno,
    fcntl::{Flock, FlockArg},
};
use serde::{Deserialize, Serialize};
use tokio::sync::Notify;

use crate::{
    config::ProveMode,
    domain::{
        batch::Batch,
        burn::Burn,
        event::Event,
        ledger::{Health, Ledger},
        policy::{BatchPolicy, Decision},
        retry::RetryPolicy,
    },
    journal::Journal,
    prover::ProofBundle,
};

#[derive(Clone)]
pub struct ReturnStore {
    inner: Arc<Mutex<Inner>>,
    changed: Arc<Notify>,
}

struct Inner {
    ledger: Ledger,
    journal: Journal,
    retry: RetryPolicy,
    // Dropped after the journal when the last store handle goes away.
    _state_lock: Option<Flock<File>>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Taken {
    Batch(Batch),
    WaitUntil(u128),
    Idle,
}

/// A proven batch's published on-chain bundle (§B4 `/batches/:id`) — anyone can
/// submit `publicValues`+`proofBytes`+`leaves`+`lockRefs` to the vault's
/// `fulfillBatch`. `settle_txid` fills once S4 lands it.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BatchBundle {
    pub batch_id: String,
    pub mode: String,
    pub vkey: Option<String>,
    pub public_values: String,
    pub proof_bytes: String,
    pub settle_txid: Option<String>,
    /// The `fulfillBatch` leaf calldata (nullifier/recipient/amount/fee/deadline) —
    /// plaintext witnesses for the amounts the proof's `return_root` commits to.
    #[serde(default)]
    pub leaves: Vec<LeafHex>,
    /// The `fulfillBatch` lock-ref calldata — plaintext witnesses for `lock_ref_root`.
    #[serde(default)]
    pub lock_refs: Vec<LockRefHex>,
}

/// Hex-encoded `ReturnLeaf` (07 §B4 self-settle calldata / S4 submit payload).
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LeafHex {
    pub nullifier: String,
    pub recipient: String,
    pub amount: String,
    pub fee_recipient: String,
    pub fee_amount: String,
    pub deadline: String,
}

/// Hex-encoded `SourceLockRef`.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LockRefHex {
    pub nonce: String,
    pub digest: String,
    pub gross_amount: String,
}

impl From<ReturnLeaf> for LeafHex {
    fn from(l: ReturnLeaf) -> Self {
        Self {
            nullifier: hex32(&l.nullifier),
            recipient: format!("0x{}", hex::encode(l.recipient)),
            amount: hex32(&l.amount),
            fee_recipient: format!("0x{}", hex::encode(l.fee_recipient)),
            fee_amount: hex32(&l.fee_amount),
            deadline: format!("0x{:x}", l.deadline),
        }
    }
}

impl From<SourceLockRef> for LockRefHex {
    fn from(r: SourceLockRef) -> Self {
        Self {
            nonce: {
                let digits = hex::encode(r.nonce);
                let minimal = digits.trim_start_matches('0');
                format!("0x{}", if minimal.is_empty() { "0" } else { minimal })
            },
            digest: hex32(&r.digest),
            gross_amount: hex32(&r.gross_amount),
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReturnStatus {
    Queued,
    Proving,
    Proven,
    Submitted,
    Settled,
    Failed,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorKind {
    PrecheckRejected,
    ProvingFailed,
    SubmissionFailed,
    ChainRejected,
    ServiceUnavailable,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct ReturnFailure {
    pub kind: ErrorKind,
    pub message: String,
    pub recoverable: bool,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReturnEvent {
    pub at_ms: u128,
    pub status: ReturnStatus,
    pub code: String,
    pub message: String,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReturnRecord {
    pub return_id: String,
    pub nullifier: String,
    pub status: ReturnStatus,
    pub terminal: bool,
    pub success: Option<bool>,
    pub progress: u8,
    pub message: String,
    pub next_poll_ms: u64,
    pub batch_id: Option<String>,
    /// `fulfillBatch` txid once S4 settles (denormalized from the batch for the wallet).
    pub settle_txid: Option<String>,
    pub failure: Option<ReturnFailure>,
    pub events: Vec<ReturnEvent>,
    pub batch_size: u32,
    pub total_amount: String,
    pub public_values_digest: String,
    pub public_values: PublicValuesHex,
    #[serde(default)]
    pub attempts: u32,
    #[serde(default)]
    pub not_before_ms: Option<u128>,
    #[serde(default)]
    pub queue_position: Option<usize>,
    pub created_at_ms: u128,
    pub updated_at_ms: u128,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PublicValuesHex {
    pub domain_tag: String,
    pub config_hash: String,
    pub trust_base_hash: String,
    pub spent_root_old: String,
    pub spent_root_new: String,
    pub return_root: String,
    pub lock_ref_root: String,
    pub batch_size: u32,
    pub total_amount: String,
}

const STATE_LOCK_FILE: &str = "bridge-state.lock";

fn lock_state_directory(dir: &Path) -> io::Result<Flock<File>> {
    fs::create_dir_all(dir)?;
    // Leave the lock file in place: unlinking it would let another process lock a
    // different inode while a service is still using the state directory.
    let file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(dir.join(STATE_LOCK_FILE))?;
    Flock::lock(file, FlockArg::LockExclusiveNonblock).map_err(|(_, err)| {
        if err == Errno::EWOULDBLOCK {
            io::Error::new(
                io::ErrorKind::WouldBlock,
                "state directory is already in use by another service",
            )
        } else {
            io::Error::other(format!("cannot lock state directory: {err}"))
        }
    })
}

impl Default for ReturnStore {
    fn default() -> Self {
        Self::memory(RetryPolicy::default())
    }
}

impl ReturnStore {
    pub fn memory(retry: RetryPolicy) -> Self {
        Self::new(Ledger::default(), Journal::Memory, retry, None)
    }

    /// Admit only fresh or already marked state for this protocol, vault and proving mode.
    pub fn open_for_deployment(
        dir: &Path,
        config_hash: [u8; 32],
        mode: ProveMode,
        retry: RetryPolicy,
        now_ms: u128,
    ) -> io::Result<Self> {
        use std::io::Write;

        const STAGING_PREFIX: &str = ".bridge-state-version.pending-";
        const STAGING_SUFFIX_LEN: usize = 6;
        let state_lock = lock_state_directory(dir)?;
        let marker = dir.join("bridge-state-version");
        let mode = match mode {
            ProveMode::PrecheckOnly => "precheck_only",
            ProveMode::Sp1Groth16 => "sp1_groth16",
        };
        let expected = format!(
            "{} {} {}\n",
            bridge_return_core::BRIDGE_PROTO_VERSION,
            hex32(&config_hash),
            mode
        );
        match fs::read_to_string(&marker) {
            Ok(actual) if actual == expected => {}
            Ok(_) => return Err(io::Error::new(io::ErrorKind::InvalidData, "bridge state version, deployment or proving mode mismatch; select a fresh BRIDGE_RETURN_STATE_DIR")),
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                let mut interrupted = Vec::new();
                for entry in fs::read_dir(dir)? {
                    let entry = entry?;
                    if entry.file_name() == STATE_LOCK_FILE {
                        continue;
                    }
                    let recognized = entry.file_name().to_str()
                        .and_then(|name| name.strip_prefix(STAGING_PREFIX))
                        .is_some_and(|suffix| {
                            suffix.len() == STAGING_SUFFIX_LEN
                                && suffix.bytes().all(|byte| byte.is_ascii_alphanumeric())
                        });
                    if !recognized || !entry.file_type()?.is_file() {
                        return Err(io::Error::new(io::ErrorKind::InvalidData, "nonempty state directory has no bridge state marker; select a fresh BRIDGE_RETURN_STATE_DIR"));
                    }
                    interrupted.push(entry.path());
                }
                let mut temp = tempfile::Builder::new()
                    .prefix(STAGING_PREFIX)
                    .rand_bytes(STAGING_SUFFIX_LEN)
                    .tempfile_in(dir)?;
                temp.write_all(expected.as_bytes())?;
                temp.as_file().sync_all()?;
                temp.persist_noclobber(marker).map_err(|err| err.error)?;
                fs::File::open(dir)?.sync_all()?;
                for path in interrupted {
                    if let Err(err) = fs::remove_file(&path) {
                        if err.kind() != io::ErrorKind::NotFound {
                            tracing::warn!(?path, %err, "could not remove interrupted state marker staging file");
                        }
                    }
                }
            }
            Err(err) => return Err(err),
        }
        Self::replay(dir, retry, now_ms, state_lock)
    }

    pub fn open(dir: &Path, retry: RetryPolicy, now_ms: u128) -> io::Result<Self> {
        let state_lock = lock_state_directory(dir)?;
        Self::replay(dir, retry, now_ms, state_lock)
    }

    fn replay(
        dir: &Path,
        retry: RetryPolicy,
        now_ms: u128,
        state_lock: Flock<File>,
    ) -> io::Result<Self> {
        let (mut journal, events) = Journal::open(dir)?;
        let mut ledger = Ledger::default();
        for event in events {
            ledger.apply(event, &retry);
        }
        for event in ledger.recover(now_ms) {
            journal.append(&event)?;
            ledger.apply(event, &retry);
        }
        journal.compact(&ledger)?;
        Ok(Self::new(ledger, journal, retry, Some(state_lock)))
    }

    fn new(
        ledger: Ledger,
        journal: Journal,
        retry: RetryPolicy,
        state_lock: Option<Flock<File>>,
    ) -> Self {
        Self {
            inner: Arc::new(Mutex::new(Inner {
                ledger,
                journal,
                retry,
                _state_lock: state_lock,
            })),
            changed: Arc::new(Notify::new()),
        }
    }

    pub fn accept(&self, burn: Burn, record: ReturnRecord, now_ms: u128) -> (ReturnRecord, bool) {
        self.accept_within(burn, record, now_ms, usize::MAX)
            .expect("no limit on unfinished returns")
    }

    /// Accept like [`Self::accept`], but refuse (`None`, nothing persisted) a burn the
    /// store does not hold yet once `max_unfinished` returns are still unfinished.
    pub fn accept_within(
        &self,
        burn: Burn,
        record: ReturnRecord,
        now_ms: u128,
        max_unfinished: usize,
    ) -> Option<(ReturnRecord, bool)> {
        let mut inner = self.inner.lock().expect("store poisoned");
        let known = inner
            .ledger
            .by_nullifier(&record.nullifier)
            .map(|r| (r.burn.id.clone(), r.record.failed_recoverably()));
        if known.is_none() && inner.ledger.unfinished() >= max_unfinished {
            return None;
        }
        let id = match known {
            Some((id, false)) => return Some((inner.ledger.record(&id).expect("known"), false)),
            Some((id, true)) => {
                inner.commit(Event::Requeued {
                    id: id.clone(),
                    at_ms: now_ms,
                });
                id
            }
            None => {
                let id = burn.id.clone();
                inner.commit(Event::Accepted { burn, record });
                id
            }
        };
        self.changed.notify_one();
        Some((inner.ledger.record(&id).expect("just committed"), true))
    }

    pub fn apply(&self, event: Event) {
        self.inner.lock().expect("store poisoned").commit(event);
    }

    pub fn take_next(&self, policy: &BatchPolicy, now_ms: u128, collect: bool) -> Taken {
        let mut inner = self.inner.lock().expect("store poisoned");
        match policy.next(&inner.ledger.pending(), now_ms, collect) {
            Decision::Batch(members) => {
                inner.commit(Event::BatchFormed {
                    members,
                    at_ms: now_ms,
                });
                Taken::Batch(inner.ledger.active_batch().cloned().expect("just formed"))
            }
            Decision::WaitUntil(at_ms) => Taken::WaitUntil(at_ms),
            Decision::Idle => Taken::Idle,
        }
    }

    /// Put the batch whose proof the service abandoned to stop back in the queue, without
    /// charging its members an attempt, and name it. Called only once nothing else proves
    /// or settles.
    pub fn stop_proving(&self, now_ms: u128) -> Vec<String> {
        let mut inner = self.inner.lock().expect("store poisoned");
        let mut stopped = Vec::new();
        for event in inner.ledger.stop(now_ms) {
            if let Event::BatchInterrupted { id, .. } = &event {
                stopped.push(id.clone());
            }
            inner.commit(event);
        }
        stopped
    }

    /// Check the batch's broadcast settlement again at `at_ms`. Kept in memory only: a start
    /// checks every broadcast settlement at once.
    pub fn reschedule_settlement(&self, batch_id: &str, at_ms: u128) {
        self.inner
            .lock()
            .expect("store poisoned")
            .ledger
            .reschedule_settlement(batch_id, at_ms);
    }

    pub fn read<T>(&self, f: impl FnOnce(&Ledger) -> T) -> T {
        f(&self.inner.lock().expect("store poisoned").ledger)
    }

    pub fn get(&self, id: &str) -> Option<ReturnRecord> {
        self.read(|ledger| ledger.record(id))
    }

    pub fn get_by_nullifier(&self, nullifier: &str) -> Option<ReturnRecord> {
        self.read(|ledger| {
            let id = ledger.by_nullifier(nullifier)?.burn.id.clone();
            ledger.record(&id)
        })
    }

    pub fn get_batch(&self, batch_id: &str) -> Option<BatchBundle> {
        self.read(|ledger| ledger.batch(batch_id)?.bundle.clone())
    }

    pub fn health(&self) -> Health {
        self.read(Ledger::health)
    }

    pub async fn changed(&self) {
        self.changed.notified().await
    }
}

impl Inner {
    fn commit(&mut self, event: Event) {
        if self.ledger.journals(&event) {
            if let Err(e) = self.journal.append(&event) {
                tracing::error!(error = %e, "journal append failed; the state directory is unusable");
                std::process::exit(70);
            }
        }
        self.ledger.apply(event, &self.retry);
    }
}

impl BatchBundle {
    pub fn has_proof(&self) -> bool {
        self.proof_bytes != "0x"
    }

    /// The latest deadline among the leaves, after which the vault pays no fee and the spec
    /// leaves settling the batch to anyone; `None` when a leaf's deadline does not parse.
    pub fn self_settle_from_secs(&self) -> Option<u64> {
        self.leaves.iter().try_fold(0u64, |latest, leaf| {
            let deadline = leaf.deadline.strip_prefix("0x").unwrap_or(&leaf.deadline);
            u64::from_str_radix(deadline, 16)
                .ok()
                .map(|d| latest.max(d))
        })
    }

    pub fn proven(
        batch_id: String,
        proof: &ProofBundle,
        leaves: &[ReturnLeaf],
        lock_refs: &[SourceLockRef],
    ) -> Self {
        Self {
            batch_id,
            mode: proof.mode.clone(),
            vkey: proof.vkey_hash.clone(),
            public_values: format!("0x{}", hex::encode(&proof.public_values)),
            proof_bytes: format!("0x{}", hex::encode(&proof.proof_bytes)),
            settle_txid: None,
            leaves: leaves.iter().copied().map(LeafHex::from).collect(),
            lock_refs: lock_refs.iter().copied().map(LockRefHex::from).collect(),
        }
    }
}

impl ReturnRecord {
    pub fn queued(
        return_id: String,
        nullifier: [u8; 32],
        public_values_digest: [u8; 32],
        public_values: PublicValues,
        now: u128,
    ) -> Self {
        Self {
            return_id,
            nullifier: hex32(&nullifier),
            status: ReturnStatus::Queued,
            terminal: false,
            success: None,
            progress: 20,
            message: "Burn prechecked and queued for the next proving batch".to_string(),
            next_poll_ms: 5_000,
            batch_id: None,
            settle_txid: None,
            failure: None,
            events: vec![
                ReturnEvent {
                    at_ms: now,
                    status: ReturnStatus::Queued,
                    code: "prechecked".to_string(),
                    message: "Burn passed S1 precheck".to_string(),
                },
                ReturnEvent {
                    at_ms: now,
                    status: ReturnStatus::Queued,
                    code: "queued".to_string(),
                    message: "Return is waiting for batch formation".to_string(),
                },
            ],
            batch_size: public_values.batch_size,
            total_amount: hex32(&public_values.total_amount),
            public_values_digest: hex32(&public_values_digest),
            public_values: PublicValuesHex::from(public_values),
            attempts: 0,
            not_before_ms: None,
            queue_position: None,
            created_at_ms: now,
            updated_at_ms: now,
        }
    }
}

impl ReturnRecord {
    pub(crate) fn transition(&mut self, status: ReturnStatus, at_ms: u128) {
        self.status = status;
        apply_status_defaults(self);
        self.updated_at_ms = at_ms;
        self.events.push(ReturnEvent {
            at_ms,
            status: self.status.clone(),
            code: event_code(&self.status).to_string(),
            message: self.message.clone(),
        });
    }

    pub(crate) fn transition_with(&mut self, status: ReturnStatus, at_ms: u128, message: &str) {
        self.transition(status, at_ms);
        self.message = message.to_string();
        if let Some(event) = self.events.last_mut() {
            event.message = message.to_string();
        }
    }

    pub fn failed_recoverably(&self) -> bool {
        self.status == ReturnStatus::Failed
            && self
                .failure
                .as_ref()
                .is_some_and(|failure| failure.recoverable)
    }
}

impl ReturnFailure {
    pub fn recoverable(kind: ErrorKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
            recoverable: true,
        }
    }

    pub fn terminal(kind: ErrorKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
            recoverable: false,
        }
    }
}

impl From<PublicValues> for PublicValuesHex {
    fn from(value: PublicValues) -> Self {
        Self {
            domain_tag: hex32(&value.domain_tag),
            config_hash: hex32(&value.config_hash),
            trust_base_hash: hex32(&value.trust_base_hash),
            spent_root_old: hex32(&value.spent_root_old),
            spent_root_new: hex32(&value.spent_root_new),
            return_root: hex32(&value.return_root),
            lock_ref_root: hex32(&value.lock_ref_root),
            batch_size: value.batch_size,
            total_amount: hex32(&value.total_amount),
        }
    }
}

pub(crate) fn hex32(value: &[u8; 32]) -> String {
    format!("0x{}", hex::encode(value))
}

pub(crate) fn hex_bytes(input: &str) -> Option<Vec<u8>> {
    hex::decode(input.strip_prefix("0x").unwrap_or(input)).ok()
}

pub(crate) fn parse_hex32(input: &str) -> Option<[u8; 32]> {
    let raw = input.strip_prefix("0x").unwrap_or(input);
    hex::decode(raw).ok()?.try_into().ok()
}

fn apply_status_defaults(record: &mut ReturnRecord) {
    match record.status {
        ReturnStatus::Queued => {
            record.terminal = false;
            record.success = None;
            record.progress = 20;
            record.message = "Return is waiting for batch formation".to_string();
            record.next_poll_ms = 5_000;
        }
        ReturnStatus::Proving => {
            record.terminal = false;
            record.success = None;
            record.progress = 45;
            record.message = "Batch is being proven".to_string();
            record.next_poll_ms = 15_000;
        }
        ReturnStatus::Proven => {
            record.terminal = false;
            record.success = None;
            record.progress = 70;
            record.message = "Proof is ready and waiting for chain submission".to_string();
            record.next_poll_ms = 10_000;
        }
        ReturnStatus::Submitted => {
            record.terminal = false;
            record.success = None;
            record.progress = 85;
            record.message =
                "fulfillBatch transaction submitted; waiting for chain finality".to_string();
            record.next_poll_ms = 10_000;
        }
        ReturnStatus::Settled => {
            record.terminal = true;
            record.success = Some(true);
            record.progress = 100;
            record.message = "Return settled on the source chain".to_string();
            record.next_poll_ms = 0;
        }
        ReturnStatus::Failed => {
            let retrying = record.failed_recoverably();
            record.terminal = !retrying;
            record.success = if retrying { None } else { Some(false) };
            record.progress = 100;
            if let Some(failure) = &record.failure {
                record.message = failure.message.clone();
            } else {
                record.message = "Return failed".to_string();
            }
            record.next_poll_ms = if retrying { 15_000 } else { 0 };
        }
    }
}

fn event_code(status: &ReturnStatus) -> &'static str {
    match status {
        ReturnStatus::Queued => "queued",
        ReturnStatus::Proving => "proving_started",
        ReturnStatus::Proven => "proof_ready",
        ReturnStatus::Submitted => "tx_submitted",
        ReturnStatus::Settled => "settled",
        ReturnStatus::Failed => "failed",
    }
}
