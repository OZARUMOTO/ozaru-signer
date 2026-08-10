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

use crate::quantum_link::{PassportChannelSigner, QuantumLinkSignerError};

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
    /// Quantum-Link channel signer boundary (transport pairing + channel
    /// commitment signing). Fail-closed until a device verifiably pairs.
    pub channel_signer: PassportChannelSigner,
    /// The approval request currently awaiting a Passport signature.
    pub pending_request: Option<SigningRequest>,
    /// The most recently verified Passport approval.
    pub last_approval: Option<PassportApproval>,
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
            channel_signer: PassportChannelSigner::disconnected(),
            pending_request: None,
            last_approval: None,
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

    /// Verify a pairing challenge response: the Passport proves possession of
    /// its device signing key by signing the server-issued 32-byte nonce.
    /// On success the Quantum-Link identity is pinned, the transport marked
    /// connected, and the approval signer bound to the device public key.
    pub fn pair_passport(
        &mut self,
        passport_xid: Vec<u8>,
        signing_public_key: Vec<u8>,
        challenge: [u8; 32],
        signature: Vec<u8>,
    ) -> Result<(), QuantumLinkSignerError> {
        if !self.passport_quantum_link_enabled {
            return Err(QuantumLinkSignerError::NotConnected);
        }
        self.channel_signer
            .verify_pairing(passport_xid, signing_public_key.clone(), challenge, signature)?;
        let pubkey_hex = hex::encode(&signing_public_key);
        self.passport_signer = PassportSigner::connected(pubkey_hex);
        Ok(())
    }

    /// Drop the transport connection (keep the pinned identity).
    pub fn disconnect_passport(&mut self) {
        self.channel_signer.mark_transport_disconnected();
        self.passport_signer.disconnect();
    }

    /// Fully unpair: drop the connection and forget the pinned identity.
    pub fn unpair_passport(&mut self) {
        self.channel_signer.unpair();
        self.passport_signer.disconnect();
        self.pending_request = None;
        self.last_approval = None;
    }

    /// Create an approval request for the Passport to review on its secure
    /// display. Fail-closed if no device is connected.
    pub fn request_approval(
        &mut self,
        operation: &str,
        payload_sha256: &str,
        display_amount_sats: Option<u64>,
        display_destination: Option<String>,
    ) -> Result<SigningRequest, PassportSignerError> {
        if !self.passport_signer.is_connected() {
            return Err(PassportSignerError::NotConnected);
        }
        let request = SigningRequest {
            request_id: format!(
                "req-{}",
                hex::encode(rand::random::<[u8; 8]>())
            ),
            operation: operation.to_string(),
            payload_sha256: payload_sha256.to_string(),
            display_amount_sats,
            display_destination,
        };
        self.pending_request = Some(request.clone());
        Ok(request)
    }

    /// Verify a Passport approval against the pending request and bind it to
    /// the pinned device key.
    pub fn submit_approval(
        &mut self,
        approval: &PassportApproval,
    ) -> Result<(), PassportSignerError> {
        let request = self
            .pending_request
            .as_ref()
            .ok_or(PassportSignerError::Mismatch)?;
        self.passport_signer.verify_approval(request, approval)?;
        self.last_approval = Some(approval.clone());
        self.pending_request = None;
        Ok(())
    }

    pub fn passport_status(&self) -> PassportStatus {
        PassportStatus {
            connected: self.passport_signer.is_connected(),
            quantum_link_enabled: self.passport_quantum_link_enabled,
            pinned_xid: self
                .channel_signer
                .pinned_xid()
                .map(hex::encode),
            passport_pubkey: self.passport_signer.passport_pubkey().map(str::to_string),
            pending_request: self.pending_request.clone(),
            last_approval: self.last_approval.clone(),
        }
    }

    pub async fn escrow_capable(&self) -> bool {
        let lightning_ready = match &self.native_lightning {
            Some(native) => native.lock().await.escrow_ready(),
            None => false,
        };
        lightning_ready
            && self.passport_signer.is_connected()
            && self.channel_signer.is_connected()
            && self.passport_quantum_link_enabled
            && self.mutations_enabled
            && self.persistence_healthy
    }
}

/// Snapshot of the Passport pairing + approval state, exposed to the API.
#[derive(Debug, Clone, serde::Serialize)]
pub struct PassportStatus {
    pub connected: bool,
    pub quantum_link_enabled: bool,
    pub pinned_xid: Option<String>,
    pub passport_pubkey: Option<String>,
    pub pending_request: Option<SigningRequest>,
    pub last_approval: Option<PassportApproval>,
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
    fn pairing_requires_a_valid_challenge_signature() {
        use ldk_node::bitcoin::secp256k1::{Message, PublicKey, SecretKey, Secp256k1};

        let mut runtime = runtime();
        runtime.passport_quantum_link_enabled = true;

        let secp = Secp256k1::new();
        let secret = SecretKey::from_slice(&[11u8; 32]).unwrap();
        let public_key = PublicKey::from_secret_key(&secp, &secret)
            .serialize()
            .to_vec();
        let challenge: [u8; 32] = [0x5a; 32];
        let signature = secp
            .sign_ecdsa(&Message::from_digest(challenge), &secret)
            .serialize_compact()
            .to_vec();

        // Wrong challenge -> rejected, nothing pinned.
        assert!(runtime
            .pair_passport(vec![1, 2, 3], public_key.clone(), [0; 32], signature.clone())
            .is_err());
        assert!(!runtime.passport_signer.is_connected());
        assert!(!runtime.channel_signer.is_connected());

        // Correct challenge -> paired, identity pinned, both boundaries connected.
        runtime
            .pair_passport(vec![1, 2, 3], public_key.clone(), challenge, signature)
            .unwrap();
        assert!(runtime.passport_signer.is_connected());
        assert!(runtime.channel_signer.is_connected());
        assert_eq!(runtime.channel_signer.pinned_xid(), Some(&[1u8, 2, 3][..]));
        assert_eq!(
            runtime.passport_signer.passport_pubkey(),
            Some(hex::encode(&public_key).as_str())
        );

        // disconnect keeps identity; unpair forgets it.
        runtime.disconnect_passport();
        assert!(!runtime.passport_signer.is_connected());
        assert_eq!(runtime.channel_signer.pinned_xid(), Some(&[1u8, 2, 3][..]));
        runtime.unpair_passport();
        assert_eq!(runtime.channel_signer.pinned_xid(), None);
    }

    #[test]
    fn pairing_accepts_high_s_and_low_s_signatures() {
        use ldk_node::bitcoin::secp256k1::{Message, PublicKey, SecretKey, Secp256k1};

        // Both (r, s) and (r, n-s) are valid ECDSA signatures of the same
        // message. Some signers emit high-S; verification must accept both
        // forms, exactly like Bitcoin Core (BIP-146 standardness) accepts
        // either encoding from the device.
        let secp = Secp256k1::new();
        let secret = SecretKey::from_slice(&[11u8; 32]).unwrap();
        let public_key = PublicKey::from_secret_key(&secp, &secret)
            .serialize()
            .to_vec();
        let challenge: [u8; 32] = [0x5b; 32];
        // Curve order n = FFFF...FFEBAAEDCE6AF48A03BBFD25E8CD0364141.
        let n_limbs: [u64; 4] = [0xbfd25e8cd0364141, 0xbaaedce6af48a03b, 0xfffffffffffffffe, 0xffffffffffffffff];
        // Compute s' = n - s over big-endian bytes via 64-bit little-endian limbs.
        let flip = |s_bytes: &[u8]| -> [u8; 32] {
            // s_bytes is big-endian; convert to little-endian 64-bit limbs.
            let chunks: Vec<&[u8]> = s_bytes.chunks(8).collect();
            let mut limbs: [u64; 4] = [0; 4];
            for i in 0..4 {
                limbs[i] = u64::from_be_bytes(chunks[3 - i].try_into().unwrap());
            }
            let mut borrow = 0u64;
            let mut out = [0u8; 32];
            for i in 0..4 {
                let (diff, b) = n_limbs[i].overflowing_sub(limbs[i].wrapping_add(borrow));
                out[(3 - i) * 8..(4 - i) * 8].copy_from_slice(&diff.to_be_bytes());
                borrow = b as u64;
            }
            out
        };

        let sig = secp.sign_ecdsa(&Message::from_digest(challenge), &secret);
        let compact = sig.serialize_compact().to_vec();
        let flipped = flip(&compact[32..]);
        // Exactly one of s and n-s is high-S; both must pair successfully.
        let mut high_s_ok = false;
        for candidate in [compact.clone(), {
            let mut c = compact.clone();
            c[32..].copy_from_slice(&flipped);
            c
        }] {
            let mut runtime = runtime();
            runtime.passport_quantum_link_enabled = true;
            runtime
                .pair_passport(vec![1, 2, 3], public_key.clone(), challenge, candidate)
                .unwrap();
            assert!(runtime.channel_signer.is_connected());
            high_s_ok = true;
        }
        assert!(high_s_ok, "both S encodings must pair successfully");
    }

    #[test]
    fn approval_relay_binds_request_to_signed_response() {
        use ldk_node::bitcoin::secp256k1::{Message, PublicKey, SecretKey, Secp256k1};
        use sha2::{Digest, Sha256};

        let mut runtime = runtime();
        runtime.passport_quantum_link_enabled = true;
        let secp = Secp256k1::new();
        let secret = SecretKey::from_slice(&[13u8; 32]).unwrap();
        let public_key = PublicKey::from_secret_key(&secp, &secret)
            .serialize()
            .to_vec();
        let challenge: [u8; 32] = [0x2c; 32];
        let pair_sig = secp
            .sign_ecdsa(&Message::from_digest(challenge), &secret)
            .serialize_compact()
            .to_vec();
        runtime
            .pair_passport(vec![9], public_key.clone(), challenge, pair_sig)
            .unwrap();

        // Without a pending request, approval is rejected.
        let approval = PassportApproval {
            request_id: "req-x".into(),
            signature: vec![0; 64],
            passport_pubkey: hex::encode(&public_key),
        };
        assert!(runtime.submit_approval(&approval).is_err());

        let request = runtime
            .request_approval("robosats-hold-settle", &"a".repeat(64), Some(10_000), None)
            .unwrap();
        let canonical = serde_json::to_vec(&request).unwrap();
        let digest = Sha256::digest(&canonical);
        let signature = secp
            .sign_ecdsa(&Message::from_digest(digest.into()), &secret)
            .serialize_compact()
            .to_vec();
        let approval = PassportApproval {
            request_id: request.request_id.clone(),
            signature,
            passport_pubkey: hex::encode(&public_key),
        };
        runtime.submit_approval(&approval).unwrap();
        assert!(runtime.last_approval.is_some());
        assert!(runtime.pending_request.is_none());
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
