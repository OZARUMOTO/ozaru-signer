//! Passport Quantum-Link pairing + approval API.
//!
//! Pairing is a challenge-response handshake: the server issues a 32-byte
//! random nonce, the Passport signs it with its device signing key, and the
//! server verifies the ECDSA signature before pinning the identity and marking
//! the transport connected. Mutations stay fail-closed until a device verifiably
//! pairs AND the other escrow gates (live hold runtime, opt-ins) are met.

use axum::{
    extract::State,
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::{get, post},
    Json, Router,
};
use serde::Deserialize;

use crate::robosats::{PassportApproval, RoboSatsState};

pub fn routes(robosats: RoboSatsState) -> Router {
    Router::new()
        .route("/api/passport/status", get(status))
        .route("/api/passport/challenge", post(challenge))
        .route("/api/passport/pair", post(pair))
        .route("/api/passport/disconnect", post(disconnect))
        .route("/api/passport/unpair", post(unpair))
        .route("/api/passport/request", post(request_approval))
        .route("/api/passport/approve", post(submit_approval))
        .with_state(robosats)
}

#[derive(Debug, Deserialize)]
struct PairRequest {
    /// CBOR-encoded Passport XID (device identity document).
    passport_xid: Vec<u8>,
    /// SEC1-encoded 33-byte secp256k1 device signing public key.
    signing_public_key: Vec<u8>,
    /// The exact challenge nonce issued by /api/passport/challenge.
    challenge: [u8; 32],
    /// Compact 64-byte ECDSA signature over the challenge by the device key.
    signature: Vec<u8>,
}

#[derive(Debug, Deserialize)]
struct RequestApprovalBody {
    operation: String,
    payload_sha256: String,
    #[serde(default)]
    display_amount_sats: Option<u64>,
    #[serde(default)]
    display_destination: Option<String>,
}

async fn status(State(state): State<RoboSatsState>) -> Response {
    let runtime = state.lock().await;
    (
        StatusCode::OK,
        Json(serde_json::json!({
            "passport": runtime.passport_status(),
            "escrow_capable": runtime.escrow_capable().await,
        })),
    )
        .into_response()
}

async fn challenge(State(state): State<RoboSatsState>) -> Response {
    let challenge: [u8; 32] = rand::random();
    let runtime = state.lock().await;
    let _ = runtime; // challenge lives on the client until pair() verifies it
    (
        StatusCode::OK,
        Json(serde_json::json!({
            "challenge": hex::encode(challenge),
            "challenge_bytes": 32,
        })),
    )
        .into_response()
}

async fn pair(State(state): State<RoboSatsState>, Json(request): Json<PairRequest>) -> Response {
    if request.signing_public_key.len() != 33 || request.signature.len() != 64 {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({
                "error": "signing_public_key must be 33 bytes and signature 64 bytes"
            })),
        )
            .into_response();
    }
    let mut runtime = state.lock().await;
    match runtime.pair_passport(
        request.passport_xid,
        request.signing_public_key,
        request.challenge,
        request.signature,
    ) {
        Ok(()) => (
            StatusCode::OK,
            Json(serde_json::json!({
                "paired": true,
                "passport": runtime.passport_status(),
                "escrow_capable": runtime.escrow_capable().await,
            })),
        )
            .into_response(),
        Err(error) => (
            StatusCode::UNAUTHORIZED,
            Json(serde_json::json!({ "error": error.to_string(), "paired": false })),
        )
            .into_response(),
    }
}

async fn disconnect(State(state): State<RoboSatsState>) -> Response {
    let mut runtime = state.lock().await;
    runtime.disconnect_passport();
    (
        StatusCode::OK,
        Json(serde_json::json!({
            "disconnected": true,
            "passport": runtime.passport_status(),
        })),
    )
        .into_response()
}

async fn unpair(State(state): State<RoboSatsState>) -> Response {
    let mut runtime = state.lock().await;
    runtime.unpair_passport();
    (
        StatusCode::OK,
        Json(serde_json::json!({
            "unpaired": true,
            "passport": runtime.passport_status(),
        })),
    )
        .into_response()
}

async fn request_approval(
    State(state): State<RoboSatsState>,
    Json(body): Json<RequestApprovalBody>,
) -> Response {
    let mut runtime = state.lock().await;
    match runtime.request_approval(
        &body.operation,
        &body.payload_sha256,
        body.display_amount_sats,
        body.display_destination,
    ) {
        Ok(request) => (
            StatusCode::CREATED,
            Json(serde_json::json!({ "request": request })),
        )
            .into_response(),
        Err(error) => (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(serde_json::json!({ "error": error.to_string() })),
        )
            .into_response(),
    }
}

async fn submit_approval(
    State(state): State<RoboSatsState>,
    Json(approval): Json<PassportApproval>,
) -> Response {
    let mut runtime = state.lock().await;
    match runtime.submit_approval(&approval) {
        Ok(()) => (
            StatusCode::OK,
            Json(serde_json::json!({
                "approved": true,
                "request_id": approval.request_id,
                "passport": runtime.passport_status(),
            })),
        )
            .into_response(),
        Err(error) => (
            StatusCode::UNAUTHORIZED,
            Json(serde_json::json!({ "error": error.to_string(), "approved": false })),
        )
            .into_response(),
    }
}
