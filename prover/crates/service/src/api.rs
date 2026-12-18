use std::{sync::Arc, time::Duration};

use axum::{
    extract::{Path, State},
    http::{
        header::{HeaderValue, RETRY_AFTER},
        StatusCode,
    },
    response::{IntoResponse, Response},
    routing::{get, post},
    Extension, Json, Router,
};
use bridge_return_guest::wire;
use bridge_return_host::s1;
use serde::{Deserialize, Serialize};
use sha2::Digest;
use tokio::{
    sync::{Mutex, Semaphore},
    time::Instant,
};
use tower_http::cors::CorsLayer;

use crate::{
    domain::{
        batch::BatchStatus,
        burn::Burn,
        fee::{FeeQuote, FeeRefusal},
    },
    store::{hex32, BatchBundle, ReturnRecord, ReturnStatus},
    AppState,
};

pub fn router(state: Arc<AppState>) -> Router {
    Router::new()
        .route("/health", get(health))
        .route(
            "/accumulator",
            get(accumulator).layer(Extension(Arc::new(AccumulatorReadState {
                cache: Arc::new(Mutex::new(None)),
                admission: Semaphore::new(ACCUMULATOR_MAX_REQUESTS),
            }))),
        )
        .route("/returns", post(create_return).get(get_return_by_nullifier))
        .route("/returns/:id", get(get_return))
        .route("/batches/:id", get(get_batch))
        .route("/fees", get(fees))
        .layer(CorsLayer::permissive())
        .with_state(state)
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HealthResponse {
    pub status: &'static str,
    pub draining: bool,
    pub queue_depth: usize,
    pub active_batch: Option<String>,
    pub active_batch_size: usize,
    pub proving_since_ms: Option<u128>,
    pub last_proof_ms: Option<u128>,
    pub average_proof_ms: Option<u128>,
    /// Returns the vault's log shows released that no second source has confirmed yet.
    pub unconfirmed_releases: usize,
    /// Batches whose settlement was broadcast and has been seen neither to settle nor to fail.
    pub unconfirmed_settlements: usize,
    pub max_batch_size: usize,
    pub idle_wait_ms: u128,
    pub prove_mode: String,
    pub chain_sync: String,
}

async fn health(State(state): State<Arc<AppState>>) -> Json<HealthResponse> {
    let health = state.store.health();
    Json(HealthResponse {
        status: "ok",
        draining: state.drain.is_draining(),
        queue_depth: health.queue_depth,
        active_batch: health.active_batch,
        active_batch_size: health.active_batch_size,
        proving_since_ms: health.proving_since_ms,
        last_proof_ms: health.last_proof_ms,
        average_proof_ms: health.average_proof_ms,
        unconfirmed_releases: health.unconfirmed_releases,
        unconfirmed_settlements: health.unconfirmed_settlements,
        max_batch_size: state.config.max_batch_size,
        idle_wait_ms: state.config.idle_wait.as_millis(),
        prove_mode: format!("{:?}", state.config.prove_mode),
        chain_sync: state.chain_events.label().to_string(),
    })
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AccumulatorResponse {
    pub synced: bool,
    pub spent_root: String,
    pub spent_count: usize,
}

// Only the read endpoint uses this cache. Batch assembly always synchronizes
// directly with the watcher before proving.
const ACCUMULATOR_CACHE_TTL: Duration = Duration::from_secs(3);
const ACCUMULATOR_MAX_REQUESTS: usize = 64;
type AccumulatorSnapshot = (Instant, Result<AccumulatorResponse, String>);
struct AccumulatorReadState {
    cache: Arc<Mutex<Option<AccumulatorSnapshot>>>,
    admission: Semaphore,
}

async fn accumulator(
    State(state): State<Arc<AppState>>,
    Extension(reads): Extension<Arc<AccumulatorReadState>>,
) -> Result<Json<AccumulatorResponse>, ApiError> {
    // Refuse excess readers before waiting on a potentially slow watcher.
    let _permit = reads
        .admission
        .try_acquire()
        .map_err(|_| ApiError::AccumulatorBusy)?;
    let mut cached = reads.cache.clone().lock_owned().await;
    if let Some((at, result)) = cached.as_ref() {
        if at.elapsed() < ACCUMULATOR_CACHE_TTL {
            return result.clone().map(Json).map_err(ApiError::ChainUnsynced);
        }
    }

    // Keep ownership of the lock and finish publishing the result even if the
    // initiating HTTP request disconnects. Other callers share the completed
    // result, including errors, for the short TTL.
    let result = tokio::spawn(async move {
        let result = read_accumulator(&state).await;
        *cached = Some((Instant::now(), result.clone()));
        result
    })
    .await
    .map_err(|e| ApiError::ChainUnsynced(format!("accumulator refresh failed: {e}")))?;
    result.map(Json).map_err(ApiError::ChainUnsynced)
}

async fn read_accumulator(state: &AppState) -> Result<AccumulatorResponse, String> {
    // Reconstruct the vault's accumulator from its on-chain settlement events
    // (via the configured watcher), verified against the live `spentRoot`. With
    // no watcher this rebuilds the empty log (`spent_root = 0`, pristine vault).
    let acc = state
        .chain_events
        .synced_accumulator(state.store.read(|ledger| ledger.settled_batches()))
        .await
        .map_err(|e| e.to_string())?;
    Ok(AccumulatorResponse {
        synced: state.chain_events.is_live(),
        spent_root: format!("0x{}", hex::encode(acc.spent_root)),
        spent_count: acc.spent_count,
    })
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateReturnRequest {
    /// The wallet witness envelope (02 §2c) — preferred. Built into the guest wire
    /// input in-service (requires the deployment config + trust base, §intake).
    #[serde(default)]
    pub token_cbor: Option<String>,
    #[serde(default)]
    pub reason_bytes: Option<String>,
    #[serde(default)]
    pub config_hash: Option<String>,
    #[serde(default)]
    pub anchor_hint: Option<String>,
    /// Alternative for in-process fixtures: a pre-assembled guest wire input. Refused
    /// once a deployment config is loaded, since nothing pins its trust base.
    #[serde(default)]
    pub wire_input: Option<String>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateReturnResponse {
    pub return_id: String,
    pub nullifier: String,
    pub status: ReturnStatus,
    pub terminal: bool,
    pub success: Option<bool>,
    pub progress: u8,
    pub message: String,
    pub next_poll_ms: u64,
    pub duplicate: bool,
}

async fn create_return(
    State(state): State<Arc<AppState>>,
    Json(req): Json<CreateReturnRequest>,
) -> Result<Json<CreateReturnResponse>, ApiError> {
    let wire_input = build_wire_input(&state, &req)?;
    let report = s1::precheck_wire(&wire_input)
        .map_err(|err| ApiError::PrecheckRejected(err.to_string()))?;
    let input = wire::decode_guest_input(&wire_input).map_err(|err| {
        ApiError::BadRequest("invalid_wire_input", format!("wire decode failed: {err:?}"))
    })?;
    if input.return_leaves.len() != 1 {
        return Err(ApiError::BadRequest(
            "unsupported_batch_shape",
            "service intake currently expects one return leaf per submitted wire input".to_string(),
        ));
    }
    if let Some(expected) = state.config.config_hash {
        if report.public_values.config_hash != expected {
            return Err(ApiError::BadRequest(
                "config_hash_mismatch",
                format!(
                    "configHash mismatch: got 0x{}, expected 0x{}",
                    hex::encode(report.public_values.config_hash),
                    hex::encode(expected),
                ),
            ));
        }
    }
    let leaf = &input.return_leaves[0];
    let nullifier = leaf.nullifier;
    let return_id = return_id(&report.public_values_digest, &nullifier);
    let now_secs = state.clock.now_secs();
    let held = state.store.get_by_nullifier(&hex32(&nullifier)).is_some();
    if !held {
        match state.config.fee.refusal(leaf, now_secs) {
            Some(FeeRefusal::Unpaid(why)) => return Err(ApiError::FeeRefused("fee_not_paid", why)),
            Some(FeeRefusal::Late(why)) => {
                return Err(ApiError::FeeRefused("fee_deadline_passed", why))
            }
            None => {}
        }
    }
    let burn = Burn::from_input(return_id.clone(), &input, wire_input);
    let record = ReturnRecord::queued(
        return_id,
        nullifier,
        report.public_values_digest,
        report.public_values,
        state.clock.now_ms(),
    );
    let (record, inserted) = state
        .store
        .accept_within(burn, record, state.clock.now_ms(), state.config.max_pending)
        .ok_or(ApiError::QueueFull(state.config.max_pending))?;
    if inserted {
        tracing::info!(
            return_id = %record.return_id,
            nullifier = %record.nullifier,
            "return accepted and queued",
        );
    } else {
        tracing::info!(
            return_id = %record.return_id,
            nullifier = %record.nullifier,
            "return already known (idempotent re-submit)",
        );
    }
    Ok(Json(CreateReturnResponse {
        return_id: record.return_id,
        nullifier: record.nullifier,
        status: record.status,
        terminal: record.terminal,
        success: record.success,
        progress: record.progress,
        message: record.message,
        next_poll_ms: record.next_poll_ms,
        duplicate: !inserted,
    }))
}

async fn get_return(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> Result<Json<ReturnRecord>, ApiError> {
    state.store.get(&id).map(Json).ok_or(ApiError::NotFound(id))
}

/// `GET /batches/:id` — the bundle (vkey, publicValues, proofBytes) of a proven batch,
/// which anyone can submit to the vault (self-settle, §B4). A service that submits its own
/// settlements serves it once the batch has settled or every burn in it is past its
/// deadline, when the spec leaves settling to anyone; before that a third party submitting
/// it first would only race the service's own transaction. A service without a submitter
/// serves it at once, since its returns settle only that way.
async fn get_batch(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> Result<Json<BatchBundle>, ApiError> {
    let (bundle, settled) = state
        .store
        .read(|ledger| {
            let batch = ledger.batch(&id)?;
            Some((batch.bundle.clone()?, batch.status == BatchStatus::Settled))
        })
        .ok_or_else(|| ApiError::NotFound(id.clone()))?;
    let open_at = bundle.self_settle_from_secs();
    if state.submits && !settled && open_at.map_or(true, |at| state.clock.now_secs() <= at) {
        return Err(ApiError::NotPublished(id, open_at));
    }
    Ok(Json(bundle))
}

async fn fees(State(state): State<Arc<AppState>>) -> Json<FeeQuote> {
    Json(state.config.fee.quote(state.clock.now_secs()))
}

#[derive(Debug, thiserror::Error)]
pub enum ApiError {
    #[error("{1}")]
    BadRequest(&'static str, String),
    /// Refused by the fee policy of the moment, which an operator can change: recoverable.
    #[error("{1}")]
    FeeRefused(&'static str, String),
    #[error("{0}")]
    PrecheckRejected(String),
    #[error("{0}")]
    Host(#[from] bridge_return_host::HostError),
    #[error("accumulator not synced to chain: {0}")]
    ChainUnsynced(String),
    #[error("too many concurrent accumulator requests; retry shortly")]
    AccumulatorBusy,
    #[error("envelope intake is not configured (set BRIDGE_DEPLOYMENT_CONFIG + TRUST_BASE_PATH)")]
    IntakeUnconfigured,
    #[error("the service already holds {0} unfinished returns; resubmit once some settle")]
    QueueFull(usize),
    #[error("not found: {0}")]
    NotFound(String),
    #[error("batch {0} is published once it settles or every burn in it is past its deadline{}", .1.map(|at| format!(" (unix time {at})")).unwrap_or_default())]
    NotPublished(String, Option<u64>),
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let status = match self {
            ApiError::BadRequest(_, _)
            | ApiError::FeeRefused(_, _)
            | ApiError::PrecheckRejected(_)
            | ApiError::Host(_) => StatusCode::BAD_REQUEST,
            ApiError::ChainUnsynced(_)
            | ApiError::AccumulatorBusy
            | ApiError::IntakeUnconfigured
            | ApiError::QueueFull(_) => StatusCode::SERVICE_UNAVAILABLE,
            ApiError::NotFound(_) | ApiError::NotPublished(_, _) => StatusCode::NOT_FOUND,
        };
        let code = match &self {
            ApiError::BadRequest(code, _) | ApiError::FeeRefused(code, _) => *code,
            ApiError::PrecheckRejected(_) => "precheck_rejected",
            ApiError::Host(_) => "host_error",
            ApiError::ChainUnsynced(_) => "chain_unsynced",
            ApiError::AccumulatorBusy => "accumulator_busy",
            ApiError::IntakeUnconfigured => "intake_unconfigured",
            ApiError::QueueFull(_) => "queue_full",
            ApiError::NotFound(_) => "not_found",
            ApiError::NotPublished(_, _) => "not_published",
        };
        let recoverable = matches!(
            &self,
            ApiError::FeeRefused(_, _)
                | ApiError::Host(_)
                | ApiError::ChainUnsynced(_)
                | ApiError::AccumulatorBusy
                | ApiError::IntakeUnconfigured
                | ApiError::QueueFull(_)
                | ApiError::NotPublished(_, _)
        );
        // Centralized so every rejection path (current and future) is audit-able
        // from the log alone — this is what "why did that submit fail" resolves
        // to when the caller only reports a code, not the full message.
        if status == StatusCode::NOT_FOUND {
            tracing::debug!(code, message = %self, "not found");
        } else {
            tracing::warn!(code, recoverable, message = %self, "request rejected");
        }
        let body = Json(serde_json::json!({
            "error": {
                "code": code,
                "message": self.to_string(),
                "recoverable": recoverable
            }
        }));
        let mut response = (status, body).into_response();
        if matches!(self, ApiError::AccumulatorBusy) {
            response.headers_mut().insert(
                RETRY_AFTER,
                HeaderValue::from(ACCUMULATOR_CACHE_TTL.as_secs()),
            );
        }
        response
    }
}

/// Resolve the request into the guest wire input: prefer the wallet envelope
/// (`tokenCbor` + `reasonBytes`, built in-service), else a pre-assembled `wireInput`.
fn build_wire_input(state: &AppState, req: &CreateReturnRequest) -> Result<Vec<u8>, ApiError> {
    match (&req.token_cbor, &req.reason_bytes) {
        (Some(token_cbor), Some(reason_bytes)) => {
            let intake = state.intake.as_ref().ok_or(ApiError::IntakeUnconfigured)?;
            if let Some(declared) = &req.config_hash {
                let declared = decode_hex(declared)?;
                if declared != intake.config_hash() {
                    return Err(ApiError::BadRequest(
                        "config_hash_mismatch",
                        format!(
                            "configHash mismatch: got 0x{}, service uses 0x{}",
                            hex::encode(&declared),
                            hex::encode(intake.config_hash()),
                        ),
                    ));
                }
            }
            intake
                .build_wire_input(&decode_hex(token_cbor)?, &decode_hex(reason_bytes)?)
                .map_err(|err| ApiError::PrecheckRejected(err.to_string()))
        }
        (None, None) => {
            let wire = req.wire_input.as_ref().ok_or_else(|| {
                ApiError::BadRequest(
                    "missing_payload",
                    "provide {tokenCbor, reasonBytes} (wallet envelope) or wireInput".to_string(),
                )
            })?;
            if state.intake.is_some() {
                return Err(ApiError::BadRequest(
                    "raw_witness_refused",
                    "this service admits burns through the wallet envelope {tokenCbor, reasonBytes}; \
                     a pre-assembled wireInput is taken only by a service run without a deployment config"
                        .to_string(),
                ));
            }
            decode_hex(wire)
        }
        _ => Err(ApiError::BadRequest(
            "incomplete_envelope",
            "tokenCbor and reasonBytes must be provided together".to_string(),
        )),
    }
}

#[derive(Debug, Deserialize)]
pub struct NullifierQuery {
    pub nullifier: String,
}

/// `GET /returns?nullifier=` — wallet idempotency / recovery lookup (§B4).
async fn get_return_by_nullifier(
    State(state): State<Arc<AppState>>,
    axum::extract::Query(q): axum::extract::Query<NullifierQuery>,
) -> Json<Option<ReturnRecord>> {
    Json(state.store.get_by_nullifier(&q.nullifier))
}

fn decode_hex(input: &str) -> Result<Vec<u8>, ApiError> {
    hex::decode(input.strip_prefix("0x").unwrap_or(input))
        .map_err(|err| ApiError::BadRequest("invalid_hex", format!("invalid hex: {err}")))
}

fn return_id(public_values_digest: &[u8; 32], nullifier: &[u8; 32]) -> String {
    let mut hasher = sha2::Sha256::new();
    hasher.update(b"bridge-return-service:return-id:v1");
    hasher.update(public_values_digest);
    hasher.update(nullifier);
    format!("0x{}", hex::encode(hasher.finalize()))
}
