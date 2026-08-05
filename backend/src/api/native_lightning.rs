use axum::{
    extract::{Path, Request, State},
    http::{header::AUTHORIZATION, StatusCode},
    middleware::{from_fn_with_state, Next},
    response::{IntoResponse, Response},
    Json, Router,
};
use serde::{Deserialize, Serialize};

use crate::native_lightning::{
    hold::{cancel, settle},
    LiveHoldError, LiveHoldInvoice, NativeLightningState,
};
use ldk_node::lightning_types::payment::PaymentHash;

#[derive(Debug, Deserialize)]
pub struct CreateInvoiceRequest {
    pub amount_sats: u64,
    pub description: String,
    pub expiry_secs: Option<u32>,
}

#[derive(Debug, Deserialize)]
pub struct PayInvoiceRequest {
    pub invoice: String,
}

#[derive(Debug, Deserialize)]
pub struct CreateHoldRequest {
    pub amount_sats: u64,
    pub description: String,
    pub expiry_secs: Option<u32>,
}

#[derive(Debug, Serialize)]
pub struct CreateInvoiceResponse {
    pub invoice: String,
    pub hold_invoice: bool,
}

#[derive(Clone)]
pub struct NativeApiState {
    pub native_lightning: NativeLightningState,
    pub api_token: Option<String>,
}

pub fn bearer_token_matches(header: Option<&str>, expected: &str) -> bool {
    let Some(value) = header.and_then(|value| value.strip_prefix("Bearer ")) else {
        return false;
    };
    let value = value.as_bytes();
    let expected = expected.as_bytes();
    let mut diff = value.len() ^ expected.len();
    for index in 0..value.len().max(expected.len()) {
        diff |= (value.get(index).copied().unwrap_or_default()
            ^ expected.get(index).copied().unwrap_or_default()) as usize;
    }
    diff == 0
}

pub fn routes(native_lightning: NativeLightningState, api_token: Option<String>) -> Router {
    let state = NativeApiState {
        native_lightning,
        api_token,
    };
    Router::new()
        .route(
            "/api/lightning/invoice",
            axum::routing::post(create_invoice),
        )
        .route("/api/lightning/pay", axum::routing::post(pay_invoice))
        .route("/api/lightning/payments", axum::routing::get(list_payments))
        .route("/api/lightning/hold", axum::routing::post(create_hold))
        .route("/api/lightning/holds", axum::routing::get(list_holds))
        .route(
            "/api/lightning/hold/{payment_hash}/settle",
            axum::routing::post(settle_hold),
        )
        .route(
            "/api/lightning/hold/{payment_hash}/cancel",
            axum::routing::post(cancel_hold),
        )
        .layer(from_fn_with_state(state.clone(), require_api_token))
        .with_state(state)
}

async fn require_api_token(
    State(state): State<NativeApiState>,
    request: Request,
    next: Next,
) -> Response {
    let Some(expected) = state.api_token else {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(serde_json::json!({
                "error": "native Lightning API is locked; set OZARU_API_TOKEN"
            })),
        )
            .into_response();
    };

    let authorized = bearer_token_matches(
        request
            .headers()
            .get(AUTHORIZATION)
            .and_then(|value| value.to_str().ok()),
        &expected,
    );
    if !authorized {
        return (
            StatusCode::UNAUTHORIZED,
            Json(serde_json::json!({ "error": "missing or invalid API token" })),
        )
            .into_response();
    }
    next.run(request).await
}

async fn create_invoice(
    State(state): State<NativeApiState>,
    Json(request): Json<CreateInvoiceRequest>,
) -> Response {
    let native_lightning = state.native_lightning.lock().await;
    match native_lightning.create_invoice(
        request.amount_sats,
        &request.description,
        request.expiry_secs.unwrap_or(3_600),
    ) {
        Ok(invoice) => (
            StatusCode::OK,
            Json(CreateInvoiceResponse {
                invoice,
                hold_invoice: false,
            }),
        )
            .into_response(),
        Err(error) => unavailable(error),
    }
}

async fn create_hold(
    State(state): State<NativeApiState>,
    Json(request): Json<CreateHoldRequest>,
) -> Response {
    let native_lightning = state.native_lightning.lock().await;
    match native_lightning.create_hold_invoice(
        request.amount_sats,
        &request.description,
        request.expiry_secs.unwrap_or(3_600),
    ) {
        Ok(hold) => (StatusCode::CREATED, Json(hold)).into_response(),
        Err(error) => hold_error(LiveHoldError::Ldk(error)),
    }
}

async fn list_holds(State(state): State<NativeApiState>) -> Response {
    let native_lightning = state.native_lightning.lock().await;
    let Some(holds) = native_lightning.live_holds() else {
        return hold_error(LiveHoldError::Disabled);
    };
    let holds: Vec<LiveHoldInvoice> = holds.lock().await.list();
    (StatusCode::OK, Json(holds)).into_response()
}

async fn settle_hold(
    State(state): State<NativeApiState>,
    Path(payment_hash): Path<String>,
) -> Response {
    let (node, holds) = {
        let native_lightning = state.native_lightning.lock().await;
        (native_lightning.event_node(), native_lightning.live_holds())
    };
    let (Some(node), Some(holds), Ok(bytes)) = (node, holds, hex::decode(&payment_hash)) else {
        return hold_error(LiveHoldError::NotFound);
    };
    let Ok(bytes) = <[u8; 32]>::try_from(bytes) else {
        return hold_error(LiveHoldError::InvalidHash);
    };
    match settle(&node, &holds, PaymentHash(bytes)).await {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(error) => hold_error(error),
    }
}

async fn cancel_hold(
    State(state): State<NativeApiState>,
    Path(payment_hash): Path<String>,
) -> Response {
    let (node, holds) = {
        let native_lightning = state.native_lightning.lock().await;
        (native_lightning.event_node(), native_lightning.live_holds())
    };
    let (Some(node), Some(holds), Ok(bytes)) = (node, holds, hex::decode(&payment_hash)) else {
        return hold_error(LiveHoldError::NotFound);
    };
    let Ok(bytes) = <[u8; 32]>::try_from(bytes) else {
        return hold_error(LiveHoldError::InvalidHash);
    };
    match cancel(&node, &holds, PaymentHash(bytes)).await {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(error) => hold_error(error),
    }
}

async fn pay_invoice(
    State(state): State<NativeApiState>,
    Json(request): Json<PayInvoiceRequest>,
) -> Response {
    let native_lightning = state.native_lightning.lock().await;
    match native_lightning.pay_invoice(&request.invoice) {
        Ok(payment_id) => (
            StatusCode::ACCEPTED,
            Json(serde_json::json!({ "payment_id": payment_id, "status": "accepted" })),
        )
            .into_response(),
        Err(error) => unavailable(error),
    }
}

async fn list_payments(State(state): State<NativeApiState>) -> Response {
    let native_lightning = state.native_lightning.lock().await;
    match native_lightning.payment_status() {
        Ok(payments) => (StatusCode::OK, Json(payments)).into_response(),
        Err(error) => unavailable(error),
    }
}

#[cfg(test)]
mod tests {
    use super::bearer_token_matches;

    #[test]
    fn bearer_token_requires_exact_bearer_value() {
        assert!(bearer_token_matches(Some("Bearer secret"), "secret"));
        assert!(!bearer_token_matches(Some("secret"), "secret"));
        assert!(!bearer_token_matches(Some("Bearer Secret"), "secret"));
        assert!(!bearer_token_matches(None, "secret"));
    }
}

fn unavailable(error: String) -> Response {
    (
        StatusCode::SERVICE_UNAVAILABLE,
        Json(serde_json::json!({
            "error": error,
            "hold_invoices": "not available until lower-level LDK HTLC handling is implemented"
        })),
    )
        .into_response()
}

fn hold_error(error: LiveHoldError) -> Response {
    let status = match error {
        LiveHoldError::Disabled | LiveHoldError::MissingKey => StatusCode::NOT_IMPLEMENTED,
        LiveHoldError::NotFound | LiveHoldError::InvalidHash => StatusCode::NOT_FOUND,
        LiveHoldError::Finalized | LiveHoldError::RecoveryRequired => StatusCode::CONFLICT,
        LiveHoldError::InvalidAmount => StatusCode::BAD_REQUEST,
        LiveHoldError::Ldk(_) | LiveHoldError::Persistence(_) => StatusCode::SERVICE_UNAVAILABLE,
    };
    (
        status,
        Json(serde_json::json!({ "error": error.to_string() })),
    )
        .into_response()
}
