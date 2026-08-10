use axum::{
    extract::{Path, Request, State},
    http::{header::AUTHORIZATION, StatusCode},
    middleware::{from_fn_with_state, Next},
    response::{IntoResponse, Response},
    routing::{get, post},
    Json, Router,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::api::native_lightning::bearer_token_matches;
use crate::robosats::{
    EscrowState, MakeOrderRequest, OrderAction, RoboSatsState, RoboSatsTrade, TradeStoreError,
};

#[derive(Debug, Serialize)]
struct RoboSatsCapabilities {
    coordinator_client: bool,
    pgp_identity: bool,
    orderbook_read: bool,
    order_create_take: bool,
    lightning_bonds: bool,
    hold_invoice_escrow: bool,
    persistence_healthy: bool,
    runtime_ready: bool,
    passport_signer_connected: bool,
    passport_quantum_link_enabled: bool,
    onchain_payout: bool,
    ready: bool,
    reason: String,
}

#[derive(Debug, Deserialize)]
pub struct CreateTradeRequest {
    pub trade_id: String,
    pub order_id: Option<String>,
    pub amount_sats: u64,
}

#[derive(Debug, Deserialize)]
struct OrderMutationRequest {
    pub trade_id: String,
    pub order_id: Option<u64>,
    pub action: String,
    #[serde(default)]
    pub order: Option<MakeOrderRequest>,
    #[serde(flatten)]
    pub fields: Value,
}

#[derive(Debug, Deserialize)]
struct InvoicePaymentRequest {
    pub trade_id: String,
    pub invoice: String,
    pub kind: String,
}

#[derive(Debug, Deserialize)]
struct HoldIssueRequest {
    pub trade_id: String,
    pub amount_sats: u64,
    pub kind: String,
}

#[derive(Debug, Deserialize)]
struct HoldActionRequest {
    pub trade_id: String,
}

#[derive(Debug, Serialize)]
struct IdentityResponse<'a> {
    fingerprint: &'a str,
    public_key: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    coordinator_base_url: Option<&'a str>,
}

pub fn routes(robosats: RoboSatsState) -> Router {
    let protected = Router::new()
        .route("/api/robosats/trades", post(create_trade))
        .route("/api/robosats/orders", post(order_mutation))
        .route("/api/robosats/bonds", post(pay_invoice))
        .route("/api/robosats/escrow", post(pay_invoice))
        .route("/api/robosats/holds", post(issue_hold))
        .route("/api/robosats/holds/settle", post(settle_hold))
        .route("/api/robosats/holds/cancel", post(cancel_hold))
        .layer(from_fn_with_state(robosats.clone(), require_trade_token));

    Router::new()
        .route("/api/robosats/capabilities", get(capabilities))
        .route("/api/robosats/identity", get(identity))
        .route("/api/robosats/orderbook", get(orderbook))
        .route("/api/robosats/trades/{trade_id}", get(get_trade))
        .merge(protected)
        .with_state(robosats)
}

async fn require_trade_token(
    State(state): State<RoboSatsState>,
    request: Request,
    next: Next,
) -> Response {
    let authorized = {
        let runtime = state.lock().await;
        runtime.api_token.as_deref().is_some_and(|expected| {
            bearer_token_matches(
                request
                    .headers()
                    .get(AUTHORIZATION)
                    .and_then(|value| value.to_str().ok()),
                expected,
            )
        })
    };
    if !authorized {
        return (
            StatusCode::UNAUTHORIZED,
            Json(serde_json::json!({ "error": "missing or invalid API token" })),
        )
            .into_response();
    }
    next.run(request).await
}

async fn capabilities(State(state): State<RoboSatsState>) -> Response {
    let runtime = state.lock().await;
    let client_ready = runtime.client.is_some();
    let escrow_ready = runtime.escrow_capable().await;
    let runtime_ready = runtime.enabled && runtime.persistence_healthy && client_ready;
    let reason = if let Some(reason) = runtime.startup_reason.clone() {
        reason
    } else if !escrow_ready {
        "coordinator read access is ready; live order, bond, and escrow mutations remain fail-closed until a verified Passport Quantum-Link channel signer is connected".into()
    } else {
        "RoboSats coordinator and escrow runtime are ready".into()
    };
    (
        StatusCode::OK,
        Json(RoboSatsCapabilities {
            coordinator_client: client_ready,
            pgp_identity: runtime.identity.is_some(),
            orderbook_read: client_ready,
            order_create_take: escrow_ready
                && runtime
                    .client
                    .as_ref()
                    .is_some_and(|c| c.mutations_enabled()),
            lightning_bonds: escrow_ready,
            hold_invoice_escrow: escrow_ready,
            persistence_healthy: runtime.persistence_healthy,
            runtime_ready,
            passport_signer_connected: runtime.passport_signer.is_connected(),
            passport_quantum_link_enabled: runtime.passport_quantum_link_enabled,
            onchain_payout: false,
            ready: escrow_ready,
            reason,
        }),
    )
        .into_response()
}

async fn identity(State(state): State<RoboSatsState>) -> Response {
    let runtime = state.lock().await;
    match runtime.identity.as_ref() {
        Some(identity) => (
            StatusCode::OK,
            Json(IdentityResponse {
                fingerprint: &identity.fingerprint,
                public_key: identity.public_key(),
                coordinator_base_url: Some(runtime.coordinator_url.as_str()),
            }),
        )
            .into_response(),
        None => disabled("RoboSats PGP identity is unavailable"),
    }
}

async fn orderbook(State(state): State<RoboSatsState>) -> Response {
    let (client, peers) = {
        let runtime = state.lock().await;
        (
            runtime.client.clone(),
            runtime.extra_coordinators.clone(),
        )
    };
    let Some(client) = client else {
        return disabled("RoboSats coordinator client is unavailable");
    };

    // Normalize one coordinator's book into a Vec<Value> of order records.
    // Clearnet coordinators return {asks,bids} objects; federated coordinators
    // return a plain array. Tag every order with its coordinator name.
    fn normalize_book(raw: Value, name: &str) -> Vec<Value> {
        let orders: Vec<Value> = if let Some(orders) = raw.as_array() {
            orders.clone()
        } else {
            let mut merged = Vec::new();
            // Stamp the side so the merged re-split below survives even when
            // side orders lack their own `type` field.
            let mut stamp = |side: &str, list: &Vec<Value>| {
                for order in list {
                    let mut order = order.clone();
                    let typ = match side {
                        "asks" => 0,
                        "bids" => 1,
                        _ => 0,
                    };
                    if order.get("type").and_then(Value::as_u64).is_none() {
                        order["type"] = Value::from(typ);
                    }
                    merged.push(order);
                }
            };
            if let Some(asks) = raw.get("asks").and_then(Value::as_array) {
                stamp("asks", asks);
            }
            if let Some(bids) = raw.get("bids").and_then(Value::as_array) {
                stamp("bids", bids);
            }
            merged
        };
        orders
            .into_iter()
            .map(|mut order| {
                order["_coordinator"] = Value::String(name.to_string());
                order
            })
            .collect()
    }

    let primary_name = "primary";
    let primary = match client.orderbook().await {
        Ok(book) => normalize_book(book.raw, primary_name),
        Err(error) => {
            return (
                StatusCode::BAD_GATEWAY,
                Json(serde_json::json!({
                    "error": error.to_string(),
                    "coordinators": [
                        serde_json::json!({"name": primary_name, "url": client.base_url()})
                    ]
                })),
            )
                .into_response()
        }
    };

    let mut coordinators = vec![serde_json::json!({
        "name": primary_name,
        "url": client.base_url()
    })];
    let mut all_orders = primary;
    for peer in &peers {
        match peer.client.orderbook().await {
            Ok(book) => {
                coordinators.push(serde_json::json!({
                    "name": peer.name,
                    "url": peer.url
                }));
                all_orders.extend(normalize_book(book.raw, &peer.name));
            }
            Err(error) => {
                tracing::warn!(
                    "RoboSats coordinator {} ({}) unavailable: {}",
                    peer.name,
                    peer.url,
                    error
                );
                coordinators.push(serde_json::json!({
                    "name": peer.name,
                    "url": peer.url,
                    "error": error.to_string()
                }));
            }
        }
    }

    // Re-split merged orders into asks (type 0 = sell BTC) / bids (type 1 =
    // buy BTC), preserving the legacy shape the dashboard already understands.
    let asks: Vec<Value> = all_orders
        .iter()
        .filter(|order| order.get("type").and_then(Value::as_u64) == Some(0))
        .cloned()
        .collect();
    let bids: Vec<Value> = all_orders
        .iter()
        .filter(|order| order.get("type").and_then(Value::as_u64) == Some(1))
        .cloned()
        .collect();
    (
        StatusCode::OK,
        Json(serde_json::json!({
            "asks": asks,
            "bids": bids,
            "coordinators": coordinators
        })),
    )
        .into_response()
}

async fn create_trade(
    State(state): State<RoboSatsState>,
    Json(request): Json<CreateTradeRequest>,
) -> Response {
    let mut runtime = state.lock().await;
    if !runtime.persistence_healthy {
        return disabled("RoboSats trade persistence is unhealthy");
    }
    if request.trade_id.trim().is_empty() || request.amount_sats == 0 {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": "trade_id and positive amount_sats are required" })),
        )
            .into_response();
    }
    let trade = RoboSatsTrade {
        trade_id: request.trade_id,
        order_id: request.order_id,
        state: EscrowState::Draft,
        amount_sats: request.amount_sats,
        coordinator_url: runtime.coordinator_url.clone(),
        bond_invoice: None,
        hold_invoice: None,
        payment_hash: None,
        payment_kind: None,
        bond_payment_hash: None,
        escrow_payment_hash: None,
        bond_payment_status: None,
        escrow_payment_status: None,
    };
    match runtime.trades.insert(trade.clone()) {
        Ok(()) => (StatusCode::CREATED, Json(trade)).into_response(),
        Err(error) => trade_error(error),
    }
}

async fn order_mutation(
    State(state): State<RoboSatsState>,
    Json(request): Json<OrderMutationRequest>,
) -> Response {
    let (client, can_mutate) = {
        let runtime = state.lock().await;
        (
            runtime.client.clone(),
            runtime.escrow_capable().await
                && runtime
                    .client
                    .as_ref()
                    .is_some_and(|client| client.mutations_enabled()),
        )
    };
    if !can_mutate {
        return disabled("RoboSats order mutations require a verified Passport Quantum-Link channel signer and live hold runtime");
    }
    let Some(client) = client else {
        return disabled("RoboSats coordinator client is unavailable");
    };

    let action = request.action.to_ascii_lowercase();
    let result = if action == "make" {
        let Some(order) = request.order.as_ref() else {
            return bad_request("action=make requires an order object");
        };
        client.make_order(order).await
    } else {
        let Some(order_id) = request.order_id else {
            return bad_request("order_id is required for order actions");
        };
        client
            .order_action(
                order_id,
                &OrderAction {
                    action: request.action.clone(),
                    fields: request.fields.clone(),
                },
            )
            .await
    };
    let result = match result {
        Ok(result) => result,
        Err(error) => {
            return (
                StatusCode::BAD_GATEWAY,
                Json(serde_json::json!({ "error": error.to_string() })),
            )
                .into_response()
        }
    };
    if matches!(action.as_str(), "make" | "take") && result.bond_invoice.is_none() {
        return unavailable("coordinator response did not include bond_invoice");
    }
    if matches!(action.as_str(), "take" | "update_invoice") && result.escrow_invoice.is_none() {
        return unavailable("coordinator response did not include escrow_invoice");
    }

    let mut runtime = state.lock().await;
    if let Some(trade) = runtime.trades.get(&request.trade_id).cloned() {
        let transition = match action.as_str() {
            "make" if trade.state == EscrowState::Draft => Some(EscrowState::OrderCreated),
            "take" if trade.state == EscrowState::OrderCreated => Some(EscrowState::OrderTaken),
            _ => None,
        };
        if let Some(next) = transition {
            if let Err(error) = runtime.trades.transition(&request.trade_id, next) {
                return trade_error(error);
            }
        }
        if let Err(error) = runtime.trades.update(&request.trade_id, |trade| {
            if let Some(invoice) = result.bond_invoice.clone() {
                trade.bond_invoice = Some(invoice);
            }
            if let Some(invoice) = result.escrow_invoice.clone() {
                trade.hold_invoice = Some(invoice);
            }
        }) {
            return trade_error(error);
        }
    }
    (StatusCode::OK, Json(result)).into_response()
}

async fn pay_invoice(
    State(state): State<RoboSatsState>,
    Json(request): Json<InvoicePaymentRequest>,
) -> Response {
    if request.invoice.trim().is_empty() || !matches!(request.kind.as_str(), "bond" | "escrow") {
        return bad_request("kind must be bond or escrow and invoice is required");
    }
    let native = {
        let runtime = state.lock().await;
        if !runtime.escrow_capable().await {
            return disabled(
                "Lightning bond/escrow payment requires the verified Passport channel signer",
            );
        }
        runtime.native_lightning.clone()
    };
    let Some(native) = native else {
        return disabled("native Lightning runtime is unavailable");
    };
    let (payment_id, payment_hash) = {
        let lightning = native.lock().await;
        match lightning.pay_invoice_with_hash(&request.invoice) {
            Ok(payment) => payment,
            Err(error) => return unavailable(&error),
        }
    };
    {
        let mut runtime = state.lock().await;
        if let Err(error) =
            runtime
                .trades
                .record_payment_intent(&request.trade_id, payment_hash, &request.kind)
        {
            return trade_error(error);
        }
    }
    // An accepted payment only means that LDK accepted it for routing. It is
    // not proof that a bond/escrow hold completed. The event loop must observe
    // the actual payment state before advancing the durable escrow state.
    (
        StatusCode::ACCEPTED,
        Json(serde_json::json!({
            "payment_id": payment_id,
            "payment_hash": hex::encode(payment_hash),
            "status": "pending"
        })),
    )
        .into_response()
}

async fn issue_hold(
    State(state): State<RoboSatsState>,
    Json(request): Json<HoldIssueRequest>,
) -> Response {
    let mut runtime = state.lock().await;
    if !runtime.escrow_capable().await {
        return disabled(
            "RoboSats hold invoice issuance requires the verified Passport channel signer and live hold runtime",
        );
    }
    match runtime
        .issue_hold_invoice(&request.trade_id, request.amount_sats, &request.kind)
        .await
    {
        Ok(hold) => (StatusCode::CREATED, Json(hold)).into_response(),
        Err(error) => unavailable(&error),
    }
}

async fn settle_hold(
    State(state): State<RoboSatsState>,
    Json(request): Json<HoldActionRequest>,
) -> Response {
    let runtime = state.lock().await;
    if !runtime.escrow_capable().await {
        return disabled(
            "RoboSats hold settlement requires the verified Passport channel signer and live hold runtime",
        );
    }
    match runtime.settle_trade_payment(&request.trade_id).await {
        Ok(()) => (
            StatusCode::OK,
            Json(serde_json::json!({ "status": "settling", "trade_id": request.trade_id })),
        )
            .into_response(),
        Err(error) => unavailable(&error),
    }
}

async fn cancel_hold(
    State(state): State<RoboSatsState>,
    Json(request): Json<HoldActionRequest>,
) -> Response {
    let runtime = state.lock().await;
    if !runtime.escrow_capable().await {
        return disabled(
            "RoboSats hold cancellation requires the verified Passport channel signer and live hold runtime",
        );
    }
    match runtime.cancel_trade_payment(&request.trade_id).await {
        Ok(()) => (
            StatusCode::OK,
            Json(serde_json::json!({ "status": "canceling", "trade_id": request.trade_id })),
        )
            .into_response(),
        Err(error) => unavailable(&error),
    }
}

async fn get_trade(State(state): State<RoboSatsState>, Path(trade_id): Path<String>) -> Response {
    let runtime = state.lock().await;
    match runtime.trades.get(&trade_id) {
        Some(trade) => (StatusCode::OK, Json(trade)).into_response(),
        None => (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({ "error": "trade not found" })),
        )
            .into_response(),
    }
}

fn bad_request(message: &str) -> Response {
    (
        StatusCode::BAD_REQUEST,
        Json(serde_json::json!({ "error": message })),
    )
        .into_response()
}

fn unavailable(message: &str) -> Response {
    (
        StatusCode::SERVICE_UNAVAILABLE,
        Json(serde_json::json!({ "error": message })),
    )
        .into_response()
}

fn disabled(message: &str) -> Response {
    (
        StatusCode::NOT_IMPLEMENTED,
        Json(serde_json::json!({ "error": message, "ready": false })),
    )
        .into_response()
}

fn trade_error(error: TradeStoreError) -> Response {
    let status = match error {
        TradeStoreError::NotFound => StatusCode::NOT_FOUND,
        TradeStoreError::AlreadyExists | TradeStoreError::InvalidTransition { .. } => {
            StatusCode::CONFLICT
        }
        TradeStoreError::Io(_) | TradeStoreError::Json(_) => StatusCode::INTERNAL_SERVER_ERROR,
    };
    (
        status,
        Json(serde_json::json!({ "error": error.to_string() })),
    )
        .into_response()
}
