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
    LiveHoldState, NativeLightningState, PaymentEventKind, PaymentReconciliationRequest,
    PaymentReconciliationSender,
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

pub struct RoboSatsRuntime {
    pub enabled: bool,
    pub coordinator_url: String,
    pub client: Option<RoboSatsClient>,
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
        let client =
            RobotAuth::open_or_generate(&token_path, config.robosats_identity_key.as_deref())
                .ok()
                .and_then(|auth| {
                    RoboSatsClient::new(
                        &config.robosats_coordinator_url,
                        auth,
                        config.robosats_mutations_enabled,
                    )
                    .ok()
                });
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
        Ok(())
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
