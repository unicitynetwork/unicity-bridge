use std::net::SocketAddr;

use bridge_return_service::{
    clock::Clock,
    config::{ProveMode, ServiceConfig},
    domain::policy::BatchPolicy,
    load_intake, load_submitter,
    orchestrator::Orchestrator,
    prover::{GuestCheck, Prover},
    router,
    sequencer::ChainEvents,
    shutdown::{self, Drain, Stopped},
    store::ReturnStore,
    AppState,
};
use tower_http::trace::{DefaultMakeSpan, DefaultOnFailure, DefaultOnResponse, TraceLayer};
use tracing::Level;

#[tokio::main]
async fn main() {
    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::from_default_env())
        .init();

    let config = ServiceConfig::from_env().unwrap_or_else(|err| {
        eprintln!("{err}");
        std::process::exit(2);
    });
    let bind: SocketAddr = config.bind;
    let intake = load_intake(&config).unwrap_or_else(|err| {
        eprintln!("refusing to start: {err}");
        std::process::exit(2);
    });
    tracing::info!("envelope intake enabled (deployment config + trust base loaded)");
    // Checked before the journal is opened, so a deployment that cannot run them touches
    // nothing.
    let mut chain_events = ChainEvents::from_env()
        .with_timeout(config.command_timeout)
        .with_deployment_config(intake.config_hash());
    if config.prove_mode == ProveMode::Sp1Groth16 && !chain_events.is_live() {
        eprintln!("refusing to start: BRIDGE_RETURN_EVENTS_CMD must read the vault root and settlement logs");
        std::process::exit(2);
    }
    if let Err(err) = chain_events.check_commands().await {
        eprintln!("refusing to start: {err}");
        std::process::exit(2);
    }
    let prover = Prover::new(config.clone());
    match prover.check_guest().await {
        Ok(GuestCheck::NotProving) => {}
        Ok(GuestCheck::Admitted { vkey } | GuestCheck::Unpinned { vkey }) => {
            chain_events = chain_events.with_program_vkey(&vkey).unwrap_or_else(|err| {
                eprintln!("refusing to start: {err}");
                std::process::exit(2);
            });
            if let Err(err) = chain_events.check_vault().await {
                eprintln!("refusing to start: vault identity check failed: {err}");
                std::process::exit(2);
            }
            tracing::info!(%vkey, "the guest ELF matches the live vault's program key");
        }
        Err(err) => {
            eprintln!("refusing to start: {err}");
            std::process::exit(2);
        }
    }
    let proving = prover.clone();
    let clock = Clock::default();
    let store = match &config.state_dir {
        Some(dir) => ReturnStore::open_for_deployment(
            dir,
            intake.config_hash(),
            config.prove_mode,
            config.retry,
            clock.now_ms(),
        )
        .unwrap_or_else(|err| {
            eprintln!("cannot open state directory {}: {err}", dir.display());
            std::process::exit(2);
        }),
        None => {
            tracing::warn!(
                "BRIDGE_RETURN_STATE_DIR unset — returns are kept in memory and lost on restart"
            );
            ReturnStore::memory(config.retry)
        }
    };
    let submitter = load_submitter(&config).unwrap_or_else(|err| {
        eprintln!("refusing to start: {err}");
        std::process::exit(2);
    });
    tracing::info!("S4 submitter: {}", submitter.label());
    let submits = submitter.submits();
    tracing::info!("accumulator chain-sync: {}", chain_events.label());
    tracing::info!("release confirmation: {}", chain_events.confirm_label());
    tracing::info!("settlement lookup: {}", chain_events.receipt_label());
    if !chain_events.is_live() {
        tracing::warn!(
            "no chain watcher (BRIDGE_RETURN_EVENTS_CMD unset) — the vault is assumed pristine \
             (spentRoot=0); settlement will revert with `vault: stale root` once it has settled \
             any prior batch",
        );
    }
    tracing::info!(
        prove_mode = ?config.prove_mode,
        max_batch_size = config.max_batch_size,
        idle_wait_secs = config.idle_wait.as_secs(),
        state_dir = ?config.state_dir,
        vault = config.vault.as_deref().unwrap_or("(none)"),
        fee = %config.fee,
        "service configuration",
    );
    let mut signals = shutdown::stop_signals();
    let drain = Drain::default();
    let mut orchestrator = tokio::spawn(
        Orchestrator::new(
            store.clone(),
            prover,
            submitter,
            chain_events.clone(),
            BatchPolicy::from(&config),
            config.retry,
            clock.clone(),
        )
        .run(drain.clone()),
    );
    let stopping = {
        let (drain, store, clock) = (drain.clone(), store.clone(), clock.clone());
        let timeout = config.drain_timeout;
        async move {
            match shutdown::stop(
                &mut signals,
                &drain,
                &mut orchestrator,
                timeout,
                &store,
                &clock,
            )
            .await
            {
                Stopped::Drained => tracing::info!("drained; shutting down"),
                Stopped::Abandoned => {
                    proving.abandon();
                    tracing::info!("shutting down");
                }
            }
        }
    };
    let app = router(AppState {
        config,
        store,
        clock,
        intake: Some(intake),
        chain_events,
        drain,
        submits,
    })
    .layer(
        TraceLayer::new_for_http()
            // Default TraceLayer spans/logs at DEBUG, which RUST_LOG=info silently
            // drops — every request went completely unlogged. Bump to INFO so
            // `method path status latency` is visible without knowing to also set
            // tower_http=debug.
            .make_span_with(DefaultMakeSpan::new().level(Level::INFO))
            .on_response(DefaultOnResponse::new().level(Level::INFO))
            .on_failure(DefaultOnFailure::new().level(Level::ERROR)),
    );

    let listener = tokio::net::TcpListener::bind(bind)
        .await
        .expect("bind bridge-return-service");
    tracing::info!("bridge-return-service listening on {bind}");
    axum::serve(listener, app)
        .with_graceful_shutdown(stopping)
        .await
        .expect("serve bridge-return-service");
    std::process::exit(0);
}
