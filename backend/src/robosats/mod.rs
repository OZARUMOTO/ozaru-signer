//! RoboSats protocol and escrow boundaries.
//!
//! The coordinator client and local state are usable without moving funds.
//! Live mutations remain gated on operational regtest holds and a verified
//! Passport Quantum-Link channel signer.

mod auth;
mod client;
mod hold;
mod identity;
mod signer;
mod state;

use crate::config::Config;
use crate::native_lightning::{
    LiveHoldInvoice, LiveHoldState, LiveHoldStatus, NativeLightningState, PaymentEventKind,
    PaymentReconciliationRequest, PaymentReconciliationSender,
};
use std::path::Path;
use std::sync::Arc;
use tokio::sync::mpsc;
use tokio::sync::Mutex;

pub use auth::{RobotAuth, RobotAuthError};
pub use client::{
    AddressActionRequest, InvoiceActionRequest, MakeOrderRequest, OrderAction, RoboSatsClient,
    RoboSatsClientError, RoboSatsMutationResult, RoboSatsOrderbook, TakeOrderRequest,
};
pub use hold::{HoldAction, HoldEvent, HoldInvoiceEngine, HoldInvoiceEngineError};
pub use identity::{PgpIdentity, PgpIdentityError};
pub use signer::{PassportApproval, PassportSigner, PassportSignerError, SigningRequest};
pub use state::{EscrowState, RoboSatsTrade, TradeStore, TradeStoreError};

pub type RoboSatsState = Arc<Mutex<RoboSatsRuntime>>;

/// A federated coordinator peer: a display name, its base URL, and a client
/// bound to it. The primary coordinator is kept as `client` on the runtime for
/// mutations; extra peers are used for orderbook reads only.
#[derive(Clone)]
pub struct CoordinatorPeer {
    pub name: String,
    pub url: String,
    pub client: RoboSatsClient,
}

pub struct RoboSatsRuntime {
    pub enabled: bool,
    pub coordinator_url: String,
    pub client: Option<RoboSatsClient>,
    /// Additional federated coordinator peers (read-only orderbook merges).
    pub extra_coordinators: Vec<CoordinatorPeer>,
    pub identity: Option<PgpIdentity>,
    pub trades: TradeStore,
    pub hold_engine: HoldInvoiceEngine,
    pub passport_signer: PassportSigner,
    pub persistence_healthy: bool,
    pub startup_reason: Option<String>,
    pub api_token: Option<String>,
    pub live_holds: Option<LiveHoldState>,
    pub mutations_enabled: bool,
    pub passport_quantum_link_enabled: bool,
    pub native_lightning: Option<NativeLightningState>,
    pub payment_reconciliation: Option<PaymentReconciliationSender>,
}

impl RoboSatsRuntime {
    pub fn from_config(config: &Config) -> Self {
        let identity_path = Path::new(&config.lightning_data_dir).join("robosats-identity.json");
        let token_path = Path::new(&config.lightning_data_dir).join("robosats-token.enc");
        let trade_path = Path::new(&config.lightning_data_dir).join("robosats-trades.json");

        let identity = match PgpIdentity::open_or_generate(
            &identity_path,
            "OZARU RoboSats robot",
            config.robosats_identity_key.as_deref(),
        ) {
            Ok(identity) => Some(identity),
            Err(error) => {
                tracing::warn!("RoboSats PGP identity unavailable: {error}");
                None
            }
        };
        let (trades, trade_error) = match TradeStore::open(&trade_path) {
            Ok(store) => (store, None),
            Err(error) => {
                tracing::warn!("RoboSats trade store unavailable: {error}");
                // An in-memory store is safe for read-only startup, but it is
                // never reported as persistence healthy or mutation-ready.
                let fallback =
                    TradeStore::open(std::env::temp_dir().join("ozaru-robo-fallback.json"))
                        .expect("temporary RoboSats fallback store must be creatable");
                (fallback, Some(error.to_string()))
            }
        };
        let auth = RobotAuth::open_or_generate(&token_path, config.robosats_identity_key.as_deref())
            .ok();
        let client = auth.as_ref().and_then(|auth| {
            RoboSatsClient::new(
                &config.robosats_coordinator_url,
                auth.clone(),
                config.robosats_mutations_enabled,
            )
            .ok()
        });
        // Build one read-only peer per extra coordinator. A `name=url` entry
        // sets the display name; a bare URL derives one from the host.
        let extra_coordinators = auth
            .as_ref()
            .map(|auth| {
                config
                    .robosats_coordinators
                    .iter()
                    .filter_map(|entry| {
                        let (name, url) = match entry.split_once('=') {
                            Some((name, url)) => (name.trim().to_string(), url.trim().to_string()),
                            None => (String::new(), entry.trim().to_string()),
                        };
                        if url.is_empty() {
                            return None;
                        }
                        let client = RoboSatsClient::new(&url, auth.clone(), false).ok()?;
                        let name = if name.is_empty() {
                            url.split("://")
                                .nth(1)
                                .unwrap_or(&url)
                                .split('/')
                                .next()
                                .unwrap_or(&url)
                                .to_string()
                        } else {
                            name
                        };
                        Some(CoordinatorPeer { name, url, client })
                    })
                    .collect()
            })
            .unwrap_or_default();
        let startup_reason = trade_error.or_else(|| {
            if client.is_none() {
                Some("RoboSats token authentication is unavailable".into())
            } else {
                None
            }
        });

        Self {
            enabled: config.robosats_enabled,
            coordinator_url: config.robosats_coordinator_url.clone(),
            client,
            extra_coordinators,
            identity,
            trades,
            hold_engine: HoldInvoiceEngine::disabled(),
            passport_signer: PassportSigner::disconnected(),
            persistence_healthy: startup_reason.is_none(),
            startup_reason,
            api_token: config.api_token.clone(),
            live_holds: None,
            mutations_enabled: config.robosats_mutations_enabled,
            passport_quantum_link_enabled: config.passport_quantum_link_enabled,
            native_lightning: None,
            payment_reconciliation: None,
        }
    }

    pub fn attach_live_holds(&mut self, holds: LiveHoldState) {
        self.live_holds = Some(holds);
    }

    pub fn attach_native_lightning(&mut self, native: NativeLightningState) {
        self.native_lightning = Some(native);
    }

    pub fn start_payment_reconciliation(&mut self) -> mpsc::Receiver<PaymentReconciliationRequest> {
        let (sender, receiver) = mpsc::channel(32);
        self.payment_reconciliation = Some(sender);
        receiver
    }

    pub fn reconcile_payment_event(
        &mut self,
        event: &PaymentReconciliationRequest,
    ) -> Result<(), String> {
        let status = match event.kind {
            PaymentEventKind::Successful => "succeeded",
            PaymentEventKind::Failed => "failed",
            // A held HTLC is the durable signal that a bond was posted or
            // that the escrow was accepted into hold.
            PaymentEventKind::Claimable => "held",
        };
        self.trades
            .reconcile_payment(&event.payment_hash, status)
            .map_err(|error| error.to_string())?;
        Ok(())
    }

    pub fn pending_payment_hashes(&self) -> Vec<[u8; 32]> {
        self.trades
            .all()
            .flat_map(|trade| {
                [
                    trade.bond_payment_hash.as_deref(),
                    trade.escrow_payment_hash.as_deref(),
                    trade.payment_hash.as_deref(),
                ]
                .into_iter()
                .filter_map(|value| value.and_then(|hex_value| hex::decode(hex_value).ok()))
                .filter_map(|bytes| bytes.try_into().ok())
            })
            .collect()
    }

    pub async fn reconcile_startup(&mut self, native: &NativeLightningState) -> Result<(), String> {
        let hashes = self.pending_payment_hashes();
        for hash in hashes {
            let status = native.lock().await.payment_status_for_hash(hash)?;
            if let Some(status) = status {
                let event = PaymentReconciliationRequest {
                    payment_hash: hash,
                    kind: match status {
                        "succeeded" | "pending" | "failed" => {
                            // The persisted trade's payment_kind is retained by
                            // the store; the event kind is only used for status.
                            PaymentEventKind::Successful
                        }
                        _ => continue,
                    },
                    acknowledged: tokio::sync::oneshot::channel().0,
                };
                let status = status.to_owned();
                self.trades
                    .reconcile_payment(&event.payment_hash, &status)
                    .map_err(|error| error.to_string())?;
            }
        }
        // The live hold store is the durable source of truth for inbound
        // escrow holds. Bring every persisted hold back onto its trade so a
        // restart mid-trade resumes exactly where the HTLC was left.
        if let Some(holds) = &self.live_holds {
            let pairs = {
                let runtime = holds.lock().await;
                runtime
                    .list()
                    .into_iter()
                    .filter_map(|hold| {
                        let status = match hold.status {
                            LiveHoldStatus::Claimable => "held",
                            LiveHoldStatus::Settled => "succeeded",
                            LiveHoldStatus::Failed | LiveHoldStatus::Expired => "failed",
                            // InvoiceCreated holds were never funded and
                            // RecoveryRequired holds are retried by the
                            // recovery loop; neither is a durable outcome yet.
                            LiveHoldStatus::InvoiceCreated | LiveHoldStatus::RecoveryRequired => {
                                return None
                            }
                        };
                        let hash: [u8; 32] = hex::decode(&hold.payment_hash).ok()?.try_into().ok()?;
                        Some((hash, status))
                    })
                    .collect::<Vec<_>>()
            };
            for (hash, status) in pairs {
                self.trades
                    .reconcile_payment(&hash, status)
                    .map_err(|error| error.to_string())?;
            }
        }
        Ok(())
    }

    /// Issue a hold invoice on our node for a RoboSats trade. The durable
    /// encrypted preimage and the invoice are registered with the live hold
    /// runtime before the trade intent is recorded, so a crash at any point
    /// leaves either nothing or a fully recoverable hold.
    pub async fn issue_hold_invoice(
        &mut self,
        trade_id: &str,
        amount_sats: u64,
        kind: &str,
    ) -> Result<LiveHoldInvoice, String> {
        if !matches!(kind, "bond" | "escrow") {
            return Err("hold kind must be bond or escrow".into());
        }
        let native = self
            .native_lightning
            .clone()
            .ok_or_else(|| "native Lightning runtime is unavailable".to_string())?;
        let hold = {
            let lightning = native.lock().await;
            lightning.create_hold_invoice(
                amount_sats,
                &format!("OZARU {kind} hold for trade {trade_id}"),
                3600,
            )?
        };
        let hash: [u8; 32] = hex::decode(&hold.payment_hash)
            .map_err(|_| "hold payment hash is malformed".to_string())?
            .try_into()
            .map_err(|_| "hold payment hash has an invalid length".to_string())?;
        if let Err(error) = self.trades.record_payment_intent(trade_id, hash, kind) {
            // The invoice is already registered with LDK and durably persisted
            // in the hold store. Without a trade intent it would be orphaned,
            // so fail it back immediately before reporting the error.
            let _ = {
                let lightning = native.lock().await;
                lightning.cancel_hold(hash).await
            };
            return Err(error.to_string());
        }
        self.trades
            .update(trade_id, |trade| trade.hold_invoice = Some(hold.invoice.clone()))
            .map_err(|error| error.to_string())?;
        Ok(hold)
    }

    /// Claim the held escrow payment with our preimage. The resulting
    /// `PaymentSuccessful` event settles the trade through the event loop.
    pub async fn settle_trade_payment(&self, trade_id: &str) -> Result<(), String> {
        let hash = self.hold_payment_hash_for_trade(trade_id)?;
        let native = self
            .native_lightning
            .clone()
            .ok_or_else(|| "native Lightning runtime is unavailable".to_string())?;
        let lightning = native.lock().await;
        lightning.settle_hold(hash).await
    }

    /// Fail the held escrow payment back to the payer. The resulting
    /// `PaymentFailed` event cancels the trade through the event loop.
    pub async fn cancel_trade_payment(&self, trade_id: &str) -> Result<(), String> {
        let hash = self.hold_payment_hash_for_trade(trade_id)?;
        let native = self
            .native_lightning
            .clone()
            .ok_or_else(|| "native Lightning runtime is unavailable".to_string())?;
        let lightning = native.lock().await;
        lightning.cancel_hold(hash).await
    }

    fn hold_payment_hash_for_trade(&self, trade_id: &str) -> Result<[u8; 32], String> {
        let trade = self
            .trades
            .get(trade_id)
            .ok_or_else(|| "trade not found".to_string())?;
        let hash_hex = trade
            .escrow_payment_hash
            .as_deref()
            .or(trade.bond_payment_hash.as_deref())
            .ok_or_else(|| "trade has no hold invoice payment in flight".to_string())?;
        hex::decode(hash_hex)
            .ok()
            .and_then(|bytes| bytes.try_into().ok())
            .ok_or_else(|| "trade hold payment hash is malformed".to_string())
    }

    pub async fn escrow_capable(&self) -> bool {
        let lightning_ready = match &self.native_lightning {
            Some(native) => native.lock().await.escrow_ready(),
            None => false,
        };
        lightning_ready
            && self.passport_signer.is_connected()
            && self.passport_quantum_link_enabled
            && self.mutations_enabled
            && self.persistence_healthy
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;

    fn config() -> Config {
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        Config {
            host: "127.0.0.1".into(),
            port: 3000,
            arkade_server_url: String::new(),
            boltz_url: String::new(),
            lightning_network: "regtest".into(),
            lightning_data_dir: std::env::temp_dir()
                .join(format!("ozaru-robo-{}-{nonce}", std::process::id()))
                .to_string_lossy()
                .into_owned(),
            lightning_enabled: false,
            lightning_mainnet_allowed: false,
            bitcoin_rpc_host: "127.0.0.1".into(),
            bitcoin_rpc_port: 18443,
            bitcoin_rpc_user: None,
            bitcoin_rpc_password: None,
            api_token: None,
            legacy_routes_enabled: false,
            robosats_enabled: true,
            robosats_coordinator_url: "https://api.robosats.com".into(),
            robosats_coordinators: Vec::new(),
            robosats_identity_key: None,
            lightning_hold_enabled: false,
            lightning_hold_key: None,
            robosats_mutations_enabled: false,
            passport_quantum_link_enabled: false,
        }
    }

    fn trade() -> RoboSatsTrade {
        RoboSatsTrade {
            trade_id: "trade-1".into(),
            order_id: Some("order-1".into()),
            state: EscrowState::Draft,
            amount_sats: 100_000,
            coordinator_url: "https://example.invalid".into(),
            bond_invoice: None,
            hold_invoice: None,
            payment_hash: None,
            payment_kind: None,
            bond_payment_hash: None,
            escrow_payment_hash: None,
            bond_payment_status: None,
            escrow_payment_status: None,
        }
    }

    fn runtime() -> RoboSatsRuntime {
        RoboSatsRuntime::from_config(&config())
    }

    fn block_on<F: std::future::Future>(future: F) -> F::Output {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("test tokio runtime")
            .block_on(future)
    }

    #[test]
    fn claimable_event_holds_escrow_onto_trade() {
        let mut runtime = runtime();
        runtime.trades.insert(trade()).unwrap();
        runtime
            .trades
            .transition("trade-1", EscrowState::OrderCreated)
            .unwrap();
        runtime
            .trades
            .transition("trade-1", EscrowState::OrderTaken)
            .unwrap();
        // The bond is posted before the escrow hold invoice is issued.
        runtime
            .trades
            .transition("trade-1", EscrowState::BondPending)
            .unwrap();
        runtime
            .trades
            .transition("trade-1", EscrowState::BondPosted)
            .unwrap();
        runtime
            .trades
            .record_payment_intent("trade-1", [2; 32], "escrow")
            .unwrap();
        assert_eq!(
            runtime.trades.get("trade-1").unwrap().state,
            EscrowState::HoldInvoicePending
        );

        let (acknowledged, _) = tokio::sync::oneshot::channel();
        runtime
            .reconcile_payment_event(&PaymentReconciliationRequest {
                payment_hash: [2; 32],
                kind: PaymentEventKind::Claimable,
                acknowledged,
            })
            .unwrap();
        assert_eq!(
            runtime.trades.get("trade-1").unwrap().state,
            EscrowState::HoldInvoiceAccepted
        );
        assert_eq!(
            runtime
                .trades
                .get("trade-1")
                .unwrap()
                .escrow_payment_status
                .as_deref(),
            Some("held")
        );
    }

    #[test]
    fn hold_issuance_fails_closed_without_native_lightning() {
        let mut runtime = runtime();
        let error = block_on(runtime.issue_hold_invoice("trade-1", 100_000, "escrow"))
            .unwrap_err();
        assert!(error.contains("native Lightning runtime is unavailable"));
        assert!(block_on(runtime.issue_hold_invoice("trade-1", 100_000, "nonsense")).is_err());
    }

    #[test]
    fn settle_and_cancel_require_a_hold_in_flight() {
        let mut runtime = runtime();
        assert!(block_on(runtime.settle_trade_payment("missing"))
            .unwrap_err()
            .contains("trade not found"));
        runtime.trades.insert(trade()).unwrap();
        assert!(block_on(runtime.settle_trade_payment("trade-1"))
            .unwrap_err()
            .contains("no hold invoice payment"));
        assert!(block_on(runtime.cancel_trade_payment("trade-1")).is_err());
    }
}
