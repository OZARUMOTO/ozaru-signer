mod api;
mod arkade;
mod config;
mod error;
mod native_lightning;
mod quantum_link;
mod robosats;

use axum::Router;
use tower_http::cors::CorsLayer;
use tower_http::trace::TraceLayer;
use tracing_subscriber::EnvFilter;

#[tokio::main]
async fn main() {
    // Load .env file if present
    dotenvy::dotenv().ok();

    // Initialize tracing
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .init();

    // Load configuration
    let config = config::Config::from_env();
    tracing::info!("🚀 OZARU SIGNER v{} starting...", env!("CARGO_PKG_VERSION"));
    tracing::info!("   Arkade server (legacy): {}", config.arkade_server_url);
    tracing::info!("   Boltz API (legacy): {}", config.boltz_url);
    tracing::info!(
        "   Native LDK: network={}, enabled={}, data_dir={}",
        config.lightning_network,
        config.lightning_enabled,
        config.lightning_data_dir
    );

    // Native LDK is deliberately isolated and remains non-operational until
    // ChannelManager, ChainMonitor, PeerManager, persistence, chain source,
    // broadcaster, fee estimator, and secure signer are initialized.
    let native_lightning = native_lightning::NativeLightning::from_config(&config);
    if config.lightning_enabled {
        if let Err(error) = native_lightning.start() {
            tracing::warn!("   Native LDK node not started: {error}");
        }
    }
    let native_status = native_lightning.status();
    let native_lightning = std::sync::Arc::new(tokio::sync::Mutex::new(native_lightning));
    let mut robosats_runtime = robosats::RoboSatsRuntime::from_config(&config);
    if let Some(holds) = native_lightning.lock().await.live_holds() {
        robosats_runtime.attach_live_holds(holds);
    }
    robosats_runtime.attach_native_lightning(native_lightning.clone());
    if let Err(error) = robosats_runtime.reconcile_startup(&native_lightning).await {
        tracing::warn!("RoboSats startup reconciliation incomplete: {error}");
        robosats_runtime.persistence_healthy = false;
    }
    let payment_receiver = robosats_runtime.start_payment_reconciliation();
    let payment_sender = robosats_runtime
        .payment_reconciliation
        .clone()
        .expect("payment reconciler sender is initialized");
    let robosats = std::sync::Arc::new(tokio::sync::Mutex::new(robosats_runtime));

    // Bind the guard result first: in `if let PAT = expr`, temporaries in
    // `expr` (here the MutexGuard) live for the whole `if let` block, so a
    // second `.lock().await` inside the body would deadlock the non-reentrant
    // tokio Mutex. This drove startup into a permanent futex wait after LDK
    // came up; the API never bound.
    let event_node = native_lightning.lock().await.event_node();
    if let Some(node) = event_node {
        let holds = native_lightning.lock().await.live_holds();
        let robosats_for_events = robosats.clone();
        tokio::spawn(async move {
            let mut receiver = payment_receiver;
            while let Some(event) = receiver.recv().await {
                let result = robosats_for_events
                    .lock()
                    .await
                    .reconcile_payment_event(&event);
                let _ = event.acknowledged.send(result);
            }
        });
        tokio::spawn(native_lightning::hold::run_event_loop(
            node.clone(),
            holds.clone(),
            payment_sender,
        ));
        if let Some(holds) = holds {
            tokio::spawn(native_lightning::hold::run_recovery_loop(
                node.clone(),
                holds.clone(),
            ));
            tokio::spawn(native_lightning::hold::run_expiry_loop(node, holds));
        }
    }
    let shutdown_lightning = native_lightning.clone();
    tracing::info!(
        "   Native LDK status: operational={}, reason={}",
        native_status.operational,
        native_status.reason
    );

    // Build router. Legacy Arkade/Boltz routes are opt-in during migration;
    // native LDK is the only Lightning path enabled by default.
    let mut app = Router::new()
        .merge(api::dashboard::routes())
        .merge(api::health::routes(
            native_lightning.clone(),
            config.legacy_routes_enabled,
        ))
        .merge(api::native_lightning::routes(
            native_lightning.clone(),
            config.api_token.clone(),
        ))
        .merge(api::robosats::routes(robosats.clone()))
        .merge(api::passport::routes(robosats));
    if config.legacy_routes_enabled {
        let arkade_client = arkade::ArkadeClient::new(&config).arc();
        app = app.merge(api::arkade::routes(arkade_client, config.api_token.clone()));
    }
    let app = app
        .layer(
            CorsLayer::new()
                .allow_methods([axum::http::Method::GET, axum::http::Method::POST])
                .allow_headers([
                    axum::http::header::AUTHORIZATION,
                    axum::http::header::CONTENT_TYPE,
                ]),
        )
        .layer(TraceLayer::new_for_http());

    // Bind and serve
    let addr = format!("{}:{}", config.host, config.port);
    tracing::info!("📡 OZARU SIGNER listening on http://{}", addr);

    let listener = tokio::net::TcpListener::bind(&addr)
        .await
        .expect("Failed to bind address");

    axum::serve(listener, app)
        .with_graceful_shutdown(async move {
            let _ = tokio::signal::ctrl_c().await;
            let native_lightning = shutdown_lightning.lock().await;
            if let Err(error) = native_lightning.stop() {
                tracing::warn!("   Native LDK shutdown: {error}");
            }
        })
        .await
        .expect("Server failed");
}
