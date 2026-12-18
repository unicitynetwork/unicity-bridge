mod support;

use std::time::Duration;

use axum::{
    body::Body,
    http::{Request, StatusCode},
};
use std::sync::Arc;

use bridge_return_host::{
    fixture::{build_b1_direct_bridge_fixture, build_settlement_fixture},
    s1::EnvelopeIntake,
};
use bridge_return_service::{
    clock::Clock,
    config::ServiceConfig,
    domain::{event::Event, fee::FeePolicy, policy::BatchPolicy, retry::RetryPolicy},
    orchestrator::Orchestrator,
    prover::Prover,
    router,
    sequencer::ChainEvents,
    shutdown::Drain,
    store::{ErrorKind, ReturnStore},
    AppState,
};
use serde_json::Value;
use support::{member, ScriptedSettler};
use tower::ServiceExt;

fn app(idle_wait: Duration, max_batch_size: usize) -> axum::Router {
    app_with(
        idle_wait,
        max_batch_size,
        ScriptedSettler::skipping(),
        RetryPolicy::default(),
    )
    .0
}

/// A service with a relayer, which keeps proofs to itself until they settle.
fn app_with(
    idle_wait: Duration,
    max_batch_size: usize,
    settler: ScriptedSettler,
    retry: RetryPolicy,
) -> (axum::Router, ReturnStore) {
    serving(idle_wait, max_batch_size, settler, retry, true)
}

fn serving(
    idle_wait: Duration,
    max_batch_size: usize,
    settler: ScriptedSettler,
    retry: RetryPolicy,
    submits: bool,
) -> (axum::Router, ReturnStore) {
    let config = ServiceConfig {
        idle_wait,
        max_batch_size,
        retry,
        ..ServiceConfig::default()
    };
    let store = ReturnStore::memory(retry);
    let clock = Clock::default();
    tokio::spawn(
        Orchestrator::new(
            store.clone(),
            Prover::new(config.clone()),
            settler,
            ChainEvents::none(),
            BatchPolicy::from(&config),
            retry,
            clock.clone(),
        )
        .run(Drain::default()),
    );
    let app = router(AppState {
        config,
        store: store.clone(),
        clock,
        intake: None,
        chain_events: ChainEvents::none(),
        drain: Drain::default(),
        submits,
    });
    (app, store)
}

fn charging(fee: FeePolicy, store: ReturnStore) -> axum::Router {
    router(AppState {
        config: ServiceConfig {
            fee,
            ..ServiceConfig::default()
        },
        store,
        clock: Clock::default(),
        intake: None,
        chain_events: ChainEvents::none(),
        drain: Drain::default(),
        submits: false,
    })
}

fn fixture_fee() -> FeePolicy {
    FeePolicy {
        recipient: [0xC3; 20],
        amount: 1_000,
        floor: 1_000,
        settle_window: Duration::from_secs(3600),
    }
}

fn unix_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs()
}

fn memory_store() -> ReturnStore {
    ReturnStore::memory(RetryPolicy::default())
}

#[tokio::test]
async fn fees_quotes_the_policy_the_service_charges() {
    let quote = get_json(&charging(fixture_fee(), memory_store()), "/fees").await;
    assert_eq!(quote["feeRecipient"], format!("0x{}", "c3".repeat(20)));
    assert_eq!(quote["feeAmount"], "1000");
    let lifetime = quote["deadline"].as_u64().unwrap() - unix_now();
    let quoted = 3600 + 7 * 24 * 3600;
    assert!((quoted - 60..=quoted).contains(&lifetime), "{lifetime}");
}

#[tokio::test]
async fn a_quoted_fee_with_a_zero_floor_still_takes_a_burn_without_a_fee() {
    let rollout = FeePolicy {
        floor: 0,
        ..fixture_fee()
    };
    let app = charging(rollout, memory_store());
    assert_eq!(get_json(&app, "/fees").await["feeAmount"], "1000");
    let (status, created) = submit(&app, member(11, 0x61)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(created["status"], "queued");
}

#[tokio::test]
async fn a_free_service_quotes_a_zero_fee() {
    let quote = get_json(&app(Duration::from_secs(60), 1), "/fees").await;
    assert_eq!(quote["feeRecipient"], format!("0x{}", "00".repeat(20)));
    assert_eq!(quote["feeAmount"], "0");
}

#[tokio::test]
async fn a_burn_that_pays_the_fee_is_queued() {
    let app = charging(fixture_fee(), memory_store());
    let (status, created) = submit(&app, build_b1_direct_bridge_fixture().input).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(created["status"], "queued");
}

#[tokio::test]
async fn a_burn_that_does_not_pay_the_fee_is_refused() {
    let app = charging(fixture_fee(), memory_store());
    let (status, error) = submit(&app, member(11, 0x61)).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(error["error"]["code"], "fee_not_paid");
    assert_eq!(error["error"]["recoverable"], true);
    assert!(error["error"]["message"].as_str().unwrap().contains("1000"));
}

#[tokio::test]
async fn a_burn_submitted_too_late_for_its_deadline_is_refused_as_late_and_recoverable() {
    let slow = FeePolicy {
        settle_window: Duration::from_secs(1_900_000_000 - unix_now() + 1),
        ..fixture_fee()
    };
    let (status, error) = submit(
        &charging(slow, memory_store()),
        build_b1_direct_bridge_fixture().input,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(error["error"]["code"], "fee_deadline_passed");
    assert_eq!(error["error"]["recoverable"], true);
    assert!(error["error"]["message"]
        .as_str()
        .unwrap()
        .contains("lowering the floor"));
}

#[tokio::test]
async fn a_return_the_service_already_holds_is_not_charged() {
    let store = memory_store();
    let free = charging(FeePolicy::default(), store.clone());
    let (_, accepted) = submit(&free, member(11, 0x61)).await;

    let (status, again) = submit(&charging(fixture_fee(), store), member(11, 0x61)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(again["returnId"], accepted["returnId"]);
    assert_eq!(again["duplicate"], true);
}

#[tokio::test]
async fn a_full_queue_refuses_a_new_burn_before_holding_it() {
    let store = memory_store();
    let app = router(AppState {
        config: ServiceConfig {
            max_pending: 1,
            ..ServiceConfig::default()
        },
        store: store.clone(),
        clock: Clock::default(),
        intake: None,
        chain_events: ChainEvents::none(),
        drain: Drain::default(),
        submits: false,
    });
    let held = post_return(&app, member(11, 0x61)).await;
    let (status, error) = submit(&app, member(12, 0x62)).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(error["error"]["code"], "queue_full");
    assert_eq!(error["error"]["recoverable"], true);
    assert_eq!(store.health().queue_depth, 1);
    assert!(store
        .get_by_nullifier(&format!(
            "0x{}",
            hex::encode(support::nullifier_of(&member(12, 0x62)))
        ))
        .is_none());

    let again = post_return(&app, member(11, 0x61)).await;
    assert_eq!(again["returnId"], held["returnId"]);
    assert_eq!(again["duplicate"], true);
}

#[tokio::test]
async fn health_and_accumulator_are_served() {
    let app = app(Duration::from_secs(60), 1);
    let response = app
        .clone()
        .oneshot(Request::get("/health").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);

    let response = app
        .oneshot(Request::get("/accumulator").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
}

#[tokio::test]
async fn a_draining_service_says_so_on_health_and_keeps_accepting_burns() {
    let store = memory_store();
    let drain = Drain::default();
    let app = router(AppState {
        config: ServiceConfig::default(),
        store: store.clone(),
        clock: Clock::default(),
        intake: None,
        chain_events: ChainEvents::none(),
        drain: drain.clone(),
        submits: false,
    });
    assert_eq!(get_json(&app, "/health").await["draining"], false);
    let health = get_json(&app, "/health").await;
    assert_eq!(health["unconfirmedReleases"], 0);
    assert_eq!(health["unconfirmedSettlements"], 0);
    drain.start();
    assert_eq!(get_json(&app, "/health").await["draining"], true);
    let accepted = post_return(&app, member(11, 0x61)).await;
    assert_eq!(accepted["status"], "queued");
    assert_eq!(store.health().queue_depth, 1);
}

#[tokio::test]
async fn post_return_prechecks_enqueues_and_is_idempotent() {
    let app = app(Duration::from_millis(20), 1);
    let wire =
        bridge_return_guest::wire::encode_guest_input(&build_b1_direct_bridge_fixture().input);
    let body = serde_json::json!({ "wireInput": format!("0x{}", hex::encode(wire)) }).to_string();

    let response = app
        .clone()
        .oneshot(
            Request::post("/returns")
                .header("content-type", "application/json")
                .body(Body::from(body.clone()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    let created: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(created["duplicate"], false);
    assert_eq!(created["terminal"], false);
    assert_eq!(created["success"], Value::Null);
    assert_eq!(created["progress"], 20);
    assert_eq!(created["nextPollMs"], 5000);
    let id = created["returnId"].as_str().unwrap();

    let response = app
        .clone()
        .oneshot(
            Request::post("/returns")
                .header("content-type", "application/json")
                .body(Body::from(body))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    let duplicate: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(duplicate["duplicate"], true);
    assert_eq!(duplicate["returnId"].as_str().unwrap(), id);

    tokio::time::sleep(Duration::from_millis(60)).await;
    wait_status(&app, id, "proven").await;
}

#[tokio::test]
async fn rejects_truncated_wire() {
    let app = app(Duration::from_secs(60), 1);
    let response = app
        .oneshot(
            Request::post("/returns")
                .header("content-type", "application/json")
                .body(Body::from(r#"{"wireInput":"0x0001"}"#))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    let error: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(error["error"]["code"], "precheck_rejected");
    assert_eq!(error["error"]["recoverable"], false);
}

#[tokio::test]
async fn an_envelope_without_configured_intake_is_refused_recoverably() {
    let app = app(Duration::from_secs(60), 1);
    let response = app
        .oneshot(
            Request::post("/returns")
                .header("content-type", "application/json")
                .body(Body::from(r#"{"tokenCbor":"0x00","reasonBytes":"0x00"}"#))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    let error: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(error["error"]["code"], "intake_unconfigured");
    assert_eq!(error["error"]["recoverable"], true);
}

#[tokio::test]
async fn resubmitting_a_recoverably_failed_return_requeues_it() {
    let immediate = RetryPolicy {
        base: Duration::ZERO,
        ..RetryPolicy::default()
    };
    let (app, store) = app_with(
        Duration::from_millis(20),
        1,
        ScriptedSettler::skipping(),
        immediate,
    );
    let input = build_b1_direct_bridge_fixture().input;
    let id = post_wire(&app, input.clone()).await;
    wait_status(&app, &id, "proven").await;
    let batch_id = store.get(&id).unwrap().batch_id.unwrap();
    store.apply(Event::BatchFailed {
        id: batch_id,
        kind: ErrorKind::SubmissionFailed,
        message: "out of gas".to_string(),
        at_ms: 0,
    });
    let failed = get_record(&app, &id).await;
    assert_eq!(failed["status"], "failed");
    assert_eq!(failed["failure"]["recoverable"], true);
    assert_eq!(failed["attempts"], 1);

    let again = post_return(&app, input).await;
    assert_eq!(again["returnId"].as_str().unwrap(), id);
    assert_eq!(again["duplicate"], false);
    assert_eq!(again["status"], "queued");
    wait_status(&app, &id, "proven").await;
}

#[tokio::test]
async fn certified_split_siblings_share_one_settlement_group() {
    let (app, _) = app_with(
        Duration::from_secs(2),
        2,
        ScriptedSettler::settling("0xfeed"),
        RetryPolicy::default(),
    );
    let [left, right] = bridge_return_host::fixture::build_split_siblings_fixture();
    let first = post_wire(&app, left).await;
    let second = post_wire(&app, right).await;
    assert_ne!(first, second);
    wait_status(&app, &first, "settled").await;
    wait_status(&app, &second, "settled").await;
    let first_record = get_record(&app, &first).await;
    let second_record = get_record(&app, &second).await;
    let batch_id = first_record["batchId"].as_str().unwrap();
    assert_eq!(second_record["batchId"], batch_id);

    let response = app
        .oneshot(
            Request::get(format!("/batches/{batch_id}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    let bundle: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(bundle["leaves"].as_array().unwrap().len(), 2);
    let groups = bundle["lockRefs"].as_array().unwrap();
    assert_eq!(groups.len(), 1);
    assert_eq!(groups[0]["nonce"], "0x10000000000000000");
    assert_eq!(groups[0]["grossAmount"], format!("0x{:064x}", 1_000_000));
}

#[tokio::test]
async fn two_posts_become_one_batch_and_settle() {
    let (app, _) = app_with(
        Duration::from_millis(100),
        8,
        ScriptedSettler::settling("0xfeed"),
        RetryPolicy::default(),
    );
    let first = post_wire(&app, member(11, 0x61)).await;
    let second = post_wire(&app, member(12, 0x62)).await;

    wait_status(&app, &first, "settled").await;
    wait_status(&app, &second, "settled").await;
    let first_record = get_record(&app, &first).await;
    let second_record = get_record(&app, &second).await;
    let batch_id = first_record["batchId"].as_str().unwrap().to_string();
    assert_eq!(second_record["batchId"], batch_id);
    assert_eq!(first_record["settleTxid"], "0xfeed");
    assert_eq!(second_record["settleTxid"], "0xfeed");
    assert_eq!(first_record["success"], true);

    let response = app
        .clone()
        .oneshot(
            Request::get(format!("/batches/{batch_id}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    let bundle: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(bundle["leaves"].as_array().unwrap().len(), 2);
    assert_eq!(bundle["lockRefs"].as_array().unwrap().len(), 2);
    assert_eq!(bundle["settleTxid"], "0xfeed");
}

#[tokio::test]
async fn nullifier_lookup_and_unknown_batch_404() {
    let app = app(Duration::from_secs(60), 1);
    let wire =
        bridge_return_guest::wire::encode_guest_input(&build_b1_direct_bridge_fixture().input);
    let body = serde_json::json!({ "wireInput": format!("0x{}", hex::encode(wire)) }).to_string();
    let response = app
        .clone()
        .oneshot(
            Request::post("/returns")
                .header("content-type", "application/json")
                .body(Body::from(body))
                .unwrap(),
        )
        .await
        .unwrap();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    let created: Value = serde_json::from_slice(&bytes).unwrap();
    let id = created["returnId"].as_str().unwrap().to_string();
    let nullifier = created["nullifier"].as_str().unwrap().to_string();

    // GET /returns?nullifier= resolves to the same record (wallet idempotency).
    let response = app
        .clone()
        .oneshot(
            Request::get(format!("/returns?nullifier={nullifier}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    let found: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(found["returnId"].as_str().unwrap(), id);

    // An unknown batch is a clean 404.
    let response = app
        .oneshot(
            Request::get("/batches/0xdeadbeef")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn a_service_with_a_relayer_keeps_a_proof_to_itself_until_the_burn_deadline_passes() {
    let (app, _) = app_with(
        Duration::ZERO,
        1,
        ScriptedSettler::skipping(),
        RetryPolicy::default(),
    );
    // The fixture's burn pays the relayer a fee until 2030; until then its proof is the
    // relayer's to submit.
    let held = post_wire(&app, build_b1_direct_bridge_fixture().input).await;
    // A burn without a deadline is anyone's to settle at once.
    let open = post_wire(&app, member(11, 0x61)).await;
    wait_status(&app, &held, "proven").await;
    wait_status(&app, &open, "proven").await;

    let held_batch = get_record(&app, &held).await["batchId"]
        .as_str()
        .unwrap()
        .to_string();
    let (status, body) = get(&app, &format!("/batches/{held_batch}")).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(body["error"]["code"], "not_published");
    assert_eq!(body["error"]["recoverable"], true);
    assert!(body["error"]["message"]
        .as_str()
        .unwrap()
        .contains("1900000000"));
    assert!(body.get("proofBytes").is_none());

    let open_batch = get_record(&app, &open).await["batchId"]
        .as_str()
        .unwrap()
        .to_string();
    let bundle = get_json(&app, &format!("/batches/{open_batch}")).await;
    assert!(bundle["proofBytes"].is_string());

    let (without_relayer, _) = serving(
        Duration::ZERO,
        1,
        ScriptedSettler::skipping(),
        RetryPolicy::default(),
        false,
    );
    let held = post_wire(&without_relayer, build_b1_direct_bridge_fixture().input).await;
    wait_status(&without_relayer, &held, "proven").await;
    let batch = get_record(&without_relayer, &held).await["batchId"]
        .as_str()
        .unwrap()
        .to_string();
    let bundle = get_json(&without_relayer, &format!("/batches/{batch}")).await;
    assert!(bundle["proofBytes"].is_string());
}

async fn get(app: &axum::Router, path: &str) -> (StatusCode, Value) {
    let response = app
        .clone()
        .oneshot(Request::get(path).body(Body::empty()).unwrap())
        .await
        .unwrap();
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    (status, serde_json::from_slice(&bytes).unwrap())
}

async fn post_wire(app: &axum::Router, input: bridge_return_guest::GuestInput) -> String {
    post_return(app, input).await["returnId"]
        .as_str()
        .unwrap()
        .to_string()
}

async fn post_return(app: &axum::Router, input: bridge_return_guest::GuestInput) -> Value {
    let (status, body) = submit(app, input).await;
    assert_eq!(status, StatusCode::OK);
    body
}

async fn submit(app: &axum::Router, input: bridge_return_guest::GuestInput) -> (StatusCode, Value) {
    let wire = bridge_return_guest::wire::encode_guest_input(&input);
    let body = serde_json::json!({ "wireInput": format!("0x{}", hex::encode(wire)) }).to_string();
    let response = app
        .clone()
        .oneshot(
            Request::post("/returns")
                .header("content-type", "application/json")
                .body(Body::from(body))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    (status, serde_json::from_slice(&bytes).unwrap())
}

async fn get_json(app: &axum::Router, path: &str) -> Value {
    let response = app
        .clone()
        .oneshot(Request::get(path).body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    serde_json::from_slice(&bytes).unwrap()
}

async fn get_record(app: &axum::Router, id: &str) -> Value {
    let response = app
        .clone()
        .oneshot(
            Request::get(format!("/returns/{id}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    serde_json::from_slice(&bytes).unwrap()
}

async fn wait_status(app: &axum::Router, id: &str, status: &str) {
    let mut record = Value::Null;
    for _ in 0..120 {
        record = get_record(app, id).await;
        if record["status"] == status {
            assert!(record["events"].as_array().unwrap().len() >= 3);
            return;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    panic!("return {id} never reached {status}: {record}");
}

fn configured_for_sepolia() -> (axum::Router, ReturnStore, Arc<EnvelopeIntake>) {
    let deployment = include_str!("../../../../deployments/sepolia/sepolia-usdc.json");
    let trust_base = include_str!("../../../../bft-trustbase.testnet2.json");
    let intake = Arc::new(EnvelopeIntake::from_json(deployment, trust_base, 1_330_002).unwrap());
    let store = memory_store();
    let app = router(AppState {
        config: ServiceConfig {
            config_hash: Some(intake.config_hash()),
            ..ServiceConfig::default()
        },
        store: store.clone(),
        clock: Clock::default(),
        intake: Some(intake.clone()),
        chain_events: ChainEvents::none(),
        drain: Drain::default(),
        submits: false,
    });
    (app, store, intake)
}

#[tokio::test]
async fn a_configured_service_refuses_a_raw_witness_even_one_built_for_its_deployment() {
    let (app, store, intake) = configured_for_sepolia();
    let self_certified =
        build_settlement_fixture(intake.config(), [0x42; 20], 1_000_000, 999_999).input;
    assert_eq!(
        self_certified.public_values.config_hash,
        intake.config_hash()
    );
    assert_ne!(
        self_certified.public_values.trust_base_hash,
        intake.trust_base_hash()
    );
    let (status, error) = submit(&app, self_certified).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(error["error"]["code"], "raw_witness_refused");
    assert_eq!(error["error"]["recoverable"], false);
    assert_eq!(store.health().queue_depth, 0);
}

#[test]
fn the_intake_refuses_non_evm_deployment_identifiers() {
    let deployment = include_str!("../../../../deployments/sepolia/sepolia-usdc.json");
    let trust_base = include_str!("../../../../bft-trustbase.testnet2.json");
    let mut invalid: Value = serde_json::from_str(deployment).unwrap();
    invalid["chain_family"] = serde_json::json!("unsupported");
    assert!(matches!(
        EnvelopeIntake::from_json(&invalid.to_string(), trust_base, 1_330_002),
        Err(err) if err.to_string().contains("unsupported source chain family")
    ));

    invalid.as_object_mut().unwrap().remove("chain_family");
    invalid["config"]["token_type"] = serde_json::json!(format!("0x{}", "00".repeat(32)));
    assert!(matches!(
        EnvelopeIntake::from_json(&invalid.to_string(), trust_base, 1_330_002),
        Err(err) if err.to_string().contains("identifiers must use eip155")
    ));
}

#[test]
fn the_intake_refuses_a_trust_base_the_deployment_does_not_pin() {
    let deployment = include_str!("../../../../deployments/sepolia/sepolia-usdc.json");
    let trust_base = include_str!("../../../../bft-trustbase.testnet2.json");
    let pinned = "0x72a67260a9ce50ccbd88c889334042bda509115f85ec352a5e50d8bf90c358c0";
    assert!(deployment.contains(pinned));
    let other = deployment.replace(pinned, &format!("0x{}", "00".repeat(32)));
    let Err(err) = EnvelopeIntake::from_json(&other, trust_base, 1_330_002) else {
        panic!("accepted a trust base the deployment does not pin");
    };
    assert!(err.to_string().contains("pins"), "{err}");
}

#[test]
fn runtime_requires_a_pinned_grouped_settlement_deployment() {
    use bridge_return_service::load_intake;
    let legacy = include_str!("../../../../deployments/sepolia/sepolia-usdc.json");
    let trust_base = include_str!("../../../../bft-trustbase.testnet2.json");
    let intake = EnvelopeIntake::from_json(legacy, trust_base, 1_330_002).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let deployment = dir.path().join("deployment.json");
    let trust = dir.path().join("trust-base.json");
    std::fs::write(&deployment, legacy).unwrap();
    std::fs::write(&trust, trust_base).unwrap();
    let config = ServiceConfig {
        deployment_config_path: Some(deployment.clone()),
        trust_base_path: Some(trust),
        ..ServiceConfig::default()
    };
    assert!(matches!(load_intake(&config), Err(message) if message.contains("config_hash")));

    let mut fresh: serde_json::Value = serde_json::from_str(legacy).unwrap();
    fresh["config"]["config_hash"] =
        serde_json::json!(format!("0x{}", hex::encode(intake.config_hash())));
    std::fs::write(&deployment, serde_json::to_string(&fresh).unwrap()).unwrap();
    assert!(load_intake(&config).is_ok());
}
