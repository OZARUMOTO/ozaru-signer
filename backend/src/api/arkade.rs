use crate::arkade::{types::*, ArkadeClient};
use axum::{
    extract::{Request, State},
    http::{header::AUTHORIZATION, StatusCode},
    middleware::{from_fn_with_state, Next},
    response::{IntoResponse, Response},
    routing::{get, post},
    Json, Router,
};
use std::sync::Arc;
use tokio::sync::Mutex;

pub type ArkadeState = Arc<Mutex<ArkadeClient>>;

pub fn routes(arkade: ArkadeState, api_token: Option<String>) -> Router {
    Router::new()
        .route("/api/arkade/status", get(wallet_status))
        .route("/api/arkade/connect", post(connect_wallet))
        .route("/api/arkade/send", post(send_btc))
        .route("/api/arkade/pay-invoice", post(pay_invoice))
        .route("/api/arkade/create-invoice", post(create_invoice))
        .route("/api/arkade/withdraw", post(withdraw))
        .route("/api/arkade/pending-requests", get(pending_requests))
        .route("/api/arkade/submit-signature", post(submit_signature))
        .route("/api/arkade/transaction-history", get(transaction_history))
        .layer(from_fn_with_state(api_token, require_api_token))
        .with_state(arkade)
}

async fn require_api_token(
    State(expected): State<Option<String>>,
    request: Request,
    next: Next,
) -> Response {
    let Some(expected) = expected else {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(serde_json::json!({
                "error": "legacy Arkade/Boltz routes are locked; set OZARU_API_TOKEN"
            })),
        )
            .into_response();
    };
    let authorized = crate::api::native_lightning::bearer_token_matches(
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

fn ok(v: serde_json::Value) -> Response {
    (StatusCode::OK, Json(v)).into_response()
}

fn err(msg: &str) -> Response {
    (
        StatusCode::BAD_REQUEST,
        Json(serde_json::json!({"error": msg})),
    )
        .into_response()
}

// ─── Wallet Status ──────────────────────────────────────────────

async fn wallet_status(State(a): State<ArkadeState>) -> Response {
    let c = a.lock().await;
    let s = c.status();
    let _history: Vec<TransactionHistoryItem> = c.history.clone();
    let pending_count = c
        .pending_signing_requests
        .iter()
        .filter(|r| r.status == "pending")
        .count();
    ok(serde_json::json!({
        "connected": s.connected,
        "address": s.address,
        "balance_sats": s.balance_sats,
        "balance_pending_sats": s.balance_pending_sats,
        "balance_btc": s.balance_sats as f64 / 100_000_000.0,
        "num_vtxos": s.num_vtxos,
        "network": s.network,
        "passport_pubkey": c.passport_pubkey,
        "pending_signing_requests": pending_count,
    }))
}

// ─── Connect via Passport Prime public key ──────────────────────

async fn connect_wallet(
    State(a): State<ArkadeState>,
    Json(body): Json<ConnectRequest>,
) -> Response {
    let mut c = a.lock().await;
    match c
        .connect(&body.passport_pubkey, body.arkade_url.as_deref())
        .await
    {
        Ok(s) => ok(serde_json::json!({
            "connected": true,
            "address": s.address,
            "balance_sats": s.balance_sats,
            "network": s.network,
            "message": "Wallet connected via Passport Prime. Keys never leave your device."
        })),
        Err(e) => err(&e.to_string()),
    }
}

// ─── Send BTC (creates signing request for Passport) ────────────

async fn send_btc(State(a): State<ArkadeState>, Json(body): Json<SendRequest>) -> Response {
    let mut c = a.lock().await;
    match c.create_send_tx(&body.address, body.amount_sats).await {
        Ok(request_id) => {
            let pending = c.get_pending_requests();
            let req = pending.iter().find(|r| r.id == request_id);
            let signing_info = req.map(|r| {
                serde_json::json!({
                    "request_id": r.id,
                    "action": r.action,
                    "amount_sats": r.metadata.amount_sats,
                    "destination": r.metadata.destination,
                    "description": r.metadata.description,
                    "fee_sats": r.metadata.fee_sats,
                })
            });
            ok(serde_json::json!({
                "request_id": request_id,
                "status": "awaiting_passport_signature",
                "message": "Check your Passport Prime to review and sign this transaction",
                "signing_request": signing_info,
            }))
        }
        Err(e) => err(&e.to_string()),
    }
}

// ─── Pay Lightning invoice (creates signing request) ────────────

async fn pay_invoice(
    State(a): State<ArkadeState>,
    Json(body): Json<PayInvoiceRequest>,
) -> Response {
    let mut c = a.lock().await;
    match c.create_lightning_payment(&body.invoice).await {
        Ok(request_id) => {
            let pending = c.get_pending_requests();
            let req = pending.iter().find(|r| r.id == request_id);
            let signing_info = req.map(|r| {
                serde_json::json!({
                    "request_id": r.id,
                    "action": r.action,
                    "amount_sats": r.metadata.amount_sats,
                    "description": r.metadata.description,
                    "fee_sats": r.metadata.fee_sats,
                })
            });
            ok(serde_json::json!({
                "request_id": request_id,
                "status": "awaiting_passport_signature",
                "message": "Check your Passport Prime to approve this Lightning payment",
                "signing_request": signing_info,
            }))
        }
        Err(e) => err(&e.to_string()),
    }
}

// ─── Receive Lightning invoice (creates signing request) ────────

async fn create_invoice(
    State(a): State<ArkadeState>,
    Json(body): Json<CreateInvoiceRequest>,
) -> Response {
    let mut c = a.lock().await;
    match c
        .create_lightning_invoice(body.amount_sats, body.description.as_deref())
        .await
    {
        Ok(request_id) => {
            let pending = c.get_pending_requests();
            let req = pending.iter().find(|r| r.id == request_id);
            let signing_info = req.map(|r| {
                serde_json::json!({
                    "request_id": r.id,
                    "action": r.action,
                    "amount_sats": r.metadata.amount_sats,
                    "description": r.metadata.description,
                })
            });
            ok(serde_json::json!({
                "request_id": request_id,
                "status": "awaiting_passport_signature",
                "message": "Check your Passport Prime to approve this receive request",
                "signing_request": signing_info,
            }))
        }
        Err(e) => err(&e.to_string()),
    }
}

// ─── Withdraw to on-chain (creates signing request) ─────────────

async fn withdraw(State(a): State<ArkadeState>, Json(body): Json<WithdrawRequest>) -> Response {
    let mut c = a.lock().await;
    match c.create_withdrawal(&body.address, body.amount_sats).await {
        Ok(request_id) => {
            let pending = c.get_pending_requests();
            let req = pending.iter().find(|r| r.id == request_id);
            let signing_info = req.map(|r| {
                serde_json::json!({
                    "request_id": r.id,
                    "action": r.action,
                    "amount_sats": r.metadata.amount_sats,
                    "destination": r.metadata.destination,
                    "description": r.metadata.description,
                    "fee_sats": r.metadata.fee_sats,
                })
            });
            ok(serde_json::json!({
                "request_id": request_id,
                "status": "awaiting_passport_signature",
                "message": "Check your Passport Prime to approve this withdrawal",
                "signing_request": signing_info,
            }))
        }
        Err(e) => err(&e.to_string()),
    }
}

// ─── Get pending signing requests (polled by frontend) ──────────

async fn pending_requests(State(a): State<ArkadeState>) -> Response {
    let c = a.lock().await;
    let requests: Vec<PendingSigningRequest> = c.get_pending_requests();
    ok(serde_json::json!({ "requests": requests, "count": requests.len() }))
}

// ─── Submit signature from Passport Prime ───────────────────────

async fn submit_signature(
    State(a): State<ArkadeState>,
    Json(body): Json<SubmitSignatureRequest>,
) -> Response {
    let mut c = a.lock().await;
    match c.submit_signature(&body.request_id, &body.signature_hex) {
        Ok(id) => {
            // Find the request to determine what to do next
            let request = c
                .pending_signing_requests
                .iter()
                .find(|r| r.id == id)
                .cloned();
            drop(c); // release lock for async completion

            // Complete the operation based on action type
            match &request {
                Some(r) if r.action == "send_btc" => {
                    let c2 = a.lock().await;
                    match c2.complete_send(&id, &body.signature_hex).await {
                        Ok(result) => ok(serde_json::json!({
                            "status": "completed",
                            "txid": result.txid,
                            "amount_sats": result.amount_sats,
                            "fee_sats": result.fee_sats,
                            "message": "Transaction broadcast to Bitcoin network"
                        })),
                        Err(e) => ok(serde_json::json!({
                            "status": "signature_received",
                            "message": format!("Signature received but broadcast failed: {}. Retry manually.", e),
                            "request_id": id,
                        })),
                    }
                }
                Some(r) if r.action == "pay_lightning" => {
                    let c2 = a.lock().await;
                    match c2
                        .complete_lightning_payment(&id, &body.signature_hex)
                        .await
                    {
                        Ok(result) => ok(serde_json::json!({
                            "status": "paid",
                            "swap_id": result.swap_id,
                            "preimage": result.preimage,
                            "amount_sats": result.amount_sats,
                            "fee_sats": result.fee_sats,
                            "message": "Lightning invoice paid successfully"
                        })),
                        Err(e) => ok(serde_json::json!({
                            "status": "signature_received",
                            "message": format!("Signature received but swap completion failed: {}", e),
                            "request_id": id,
                        })),
                    }
                }
                Some(r) if r.action == "receive_lightning" => {
                    let c2 = a.lock().await;
                    match c2
                        .complete_lightning_receive(&id, &body.signature_hex)
                        .await
                    {
                        Ok(result) => ok(serde_json::json!({
                            "status": "active",
                            "invoice": result.invoice,
                            "swap_id": result.swap_id,
                            "amount_sats": result.amount_sats,
                            "message": "Lightning invoice created. Funds will arrive after payment."
                        })),
                        Err(e) => ok(serde_json::json!({
                            "status": "signature_received",
                            "message": format!("Signature received but reverse swap failed: {}", e),
                            "request_id": id,
                        })),
                    }
                }
                Some(r) if r.action == "withdraw" => {
                    let c2 = a.lock().await;
                    match c2.complete_withdrawal(&id, &body.signature_hex).await {
                        Ok(result) => ok(serde_json::json!({
                            "status": "completed",
                            "txid": result.txid,
                            "amount_sats": result.amount_sats,
                            "fee_sats": result.fee_sats,
                            "message": "Withdrawal broadcast to Bitcoin network"
                        })),
                        Err(e) => ok(serde_json::json!({
                            "status": "signature_received",
                            "message": format!("Signature received but withdrawal broadcast failed: {}", e),
                            "request_id": id,
                        })),
                    }
                }
                _ => ok(serde_json::json!({
                    "request_id": id,
                    "status": "signed",
                    "message": "Signature received from Passport Prime"
                })),
            }
        }
        Err(e) => err(&e.to_string()),
    }
}

// ─── Transaction history ────────────────────────────────────────

async fn transaction_history(State(a): State<ArkadeState>) -> Response {
    let c = a.lock().await;
    let history: Vec<TransactionHistoryItem> = c.history.clone();
    ok(serde_json::json!({ "history": history }))
}
