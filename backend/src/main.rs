mod api;
mod arkade;
mod config;
mod error;

use axum::Router;
use tower_http::cors::{CorsLayer, Any};
use tower_http::trace::TraceLayer;
use tracing_subscriber::EnvFilter;

#[tokio::main]
async fn main() {
    // Load .env file if present
    dotenvy::dotenv().ok();

    // Initialize tracing
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .init();

    // Load configuration
    let config = config::Config::from_env();
    tracing::info!("🚀 OZARU SIGNER v{} starting...", env!("CARGO_PKG_VERSION"));
    tracing::info!("   Arkade server: {}", config.arkade_server_url);
    tracing::info!("   Boltz API: {}", config.boltz_url);

    // Create Arkade client (shared state across requests)
    let arkade_client = arkade::ArkadeClient::new(&config).arc();

    // Build router — note: no state needed for dashboard/health routes
    let app = Router::new()
        .merge(api::dashboard::routes())
        .merge(api::health::routes())
        .merge(api::arkade::routes(arkade_client))
        .layer(
            CorsLayer::new()
                .allow_origin(Any)
                .allow_methods(Any)
                .allow_headers(Any),
        )
        .layer(TraceLayer::new_for_http());

    // Bind and serve
    let addr = format!("{}:{}", config.host, config.port);
    tracing::info!("📡 OZARU SIGNER listening on http://{}", addr);

    let listener = tokio::net::TcpListener::bind(&addr)
        .await
        .expect("Failed to bind address");

    axum::serve(listener, app)
        .await
        .expect("Server failed");
}
