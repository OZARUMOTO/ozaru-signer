use crate::native_lightning::{NativeLightningState, NativeLightningStatus};
use axum::{extract::State, routing::get, Json, Router};
use serde::Serialize;

#[derive(Serialize)]
pub struct HealthResponse {
    pub status: String,
    pub version: String,
    pub legacy_arkade_routes: bool,
}

#[derive(Serialize)]
struct LightningHealthResponse {
    status: String,
    version: String,
    native_lightning: LightningHealthStatus,
}

#[derive(Serialize)]
struct LightningHealthStatus {
    backend: String,
    network: String,
    data_dir: String,
    enabled: bool,
    operational: bool,
    reason: String,
    hold_invoices: usize,
    persistence_healthy: bool,
    runtime_ready: bool,
    standard_bolt11: bool,
    hold_invoices_supported: bool,
    passport_channel_signer: bool,
    robosats_ready: bool,
}

impl From<NativeLightningStatus> for LightningHealthStatus {
    fn from(status: NativeLightningStatus) -> Self {
        Self {
            backend: status.backend,
            network: status.network,
            data_dir: status.data_dir,
            enabled: status.enabled,
            operational: status.operational,
            reason: status.reason,
            hold_invoices: status.hold_invoices,
            persistence_healthy: status.persistence_healthy,
            runtime_ready: status.runtime_ready,
            standard_bolt11: status.standard_bolt11,
            hold_invoices_supported: status.hold_invoices_supported,
            passport_channel_signer: status.passport_channel_signer,
            robosats_ready: status.robosats_ready,
        }
    }
}

pub fn routes(native_lightning: NativeLightningState, legacy_routes_enabled: bool) -> Router {
    Router::new()
        .route("/health", get(health_check))
        .route("/health/lightning", get(lightning_health_check))
        .with_state((native_lightning, legacy_routes_enabled))
}

async fn health_check(
    State((_native_lightning, legacy_routes_enabled)): State<(NativeLightningState, bool)>,
) -> Json<HealthResponse> {
    Json(HealthResponse {
        status: "ok".into(),
        version: env!("CARGO_PKG_VERSION").into(),
        legacy_arkade_routes: legacy_routes_enabled,
    })
}

async fn lightning_health_check(
    State((native_lightning, _legacy_routes_enabled)): State<(NativeLightningState, bool)>,
) -> Json<LightningHealthResponse> {
    let status = native_lightning.lock().await.status();
    Json(LightningHealthResponse {
        status: if status.operational {
            "ok"
        } else {
            "not_ready"
        }
        .into(),
        version: env!("CARGO_PKG_VERSION").into(),
        native_lightning: status.into(),
    })
}
