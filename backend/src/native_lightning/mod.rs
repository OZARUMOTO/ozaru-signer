//! Native Lightning runtime for OZARU SIGNER.
//!
//! `ldk-node` owns the ChannelManager, ChainMonitor, PeerManager, persistence,
//! chain synchronization, gossip, routing, and standard BOLT11 operations.
//! The custom-hash hold path is available only on explicitly enabled regtest.
//! Passport-backed channel signing remains a separate fail-closed capability.

pub mod hold;
mod state;

pub use hold::{
    LiveHoldError, LiveHoldInvoice, LiveHoldRuntime, LiveHoldState, LiveHoldStatus,
    PaymentEventKind, PaymentReconciliationRequest, PaymentReconciliationSender,
};

use crate::config::Config;
use ldk_node::{
    bitcoin::{hashes::Hash, Network},
    lightning_invoice::{Bolt11Invoice, Bolt11InvoiceDescription, Description},
    lightning_types::payment::{PaymentHash, PaymentPreimage},
    payment::{PaymentKind, PaymentStatus},
    Builder, Node,
};
use std::path::Path;
use std::sync::Arc;
use tokio::sync::Mutex;

pub use state::{HoldInvoiceBook, NativeLightningStatus};

pub type NativeLightningState = Arc<Mutex<NativeLightning>>;

pub struct NativeLightning {
    network: String,
    data_dir: String,
    enabled: bool,
    persistence_healthy: bool,
    disable_reason: Option<String>,
    node: Option<Arc<Node>>,
    hold_invoices: HoldInvoiceBook,
    live_holds: Option<LiveHoldState>,
}

impl NativeLightning {
    /// Build a configured, persisted LDK-node instance. This does not start
    /// network activity; callers must call `start` explicitly.
    pub fn from_config(config: &Config) -> Self {
        let requested_network = config.lightning_network.to_ascii_lowercase();
        let (network_name, network, network_reason) = match requested_network.as_str() {
            "regtest" => ("regtest", Network::Regtest, None),
            "signet" => ("signet", Network::Signet, None),
            "testnet" => ("testnet", Network::Testnet, None),
            "bitcoin" | "mainnet" if config.lightning_mainnet_allowed => {
                ("bitcoin", Network::Bitcoin, None)
            }
            "bitcoin" | "mainnet" => (
                "bitcoin",
                Network::Bitcoin,
                Some("mainnet requires OZARU_LIGHTNING_MAINNET_ALLOWED=true".into()),
            ),
            _ => (
                requested_network.as_str(),
                Network::Regtest,
                Some(
                    "unsupported Lightning network; use regtest, signet, testnet, or bitcoin"
                        .into(),
                ),
            ),
        };

        let credentials_ready =
            config.bitcoin_rpc_user.is_some() && config.bitcoin_rpc_password.is_some();
        let enabled = config.lightning_enabled && network_reason.is_none() && credentials_ready;
        let disable_reason = network_reason.or_else(|| {
            if credentials_ready {
                None
            } else {
                Some("BITCOIN_RPC_USER and BITCOIN_RPC_PASSWORD are required".into())
            }
        });

        let node = if enabled {
            let path = Path::new(&config.lightning_data_dir);
            let mut builder = Builder::new();
            builder
                .set_network(network)
                .set_storage_dir_path(path.to_string_lossy().into_owned())
                .set_chain_source_bitcoind_rpc(
                    config.bitcoin_rpc_host.clone(),
                    config.bitcoin_rpc_port,
                    config.bitcoin_rpc_user.clone().unwrap_or_default(),
                    config.bitcoin_rpc_password.clone().unwrap_or_default(),
                )
                .set_gossip_source_p2p();
            match builder.build_with_fs_store() {
                Ok(node) => Some(Arc::new(node)),
                Err(error) => {
                    tracing::error!("native LDK node build failed: {error:?}");
                    None
                }
            }
        } else {
            None
        };

        let metadata_path = Path::new(&config.lightning_data_dir).join("hold-invoices.json");
        let (hold_invoices, persistence_reason) = match HoldInvoiceBook::open(metadata_path) {
            Ok(book) => (book, None),
            Err(error) => (
                HoldInvoiceBook::default(),
                Some(format!("hold-invoice metadata unavailable: {error}")),
            ),
        };
        let persistence_healthy = persistence_reason.is_none();
        let disable_reason = disable_reason.or(persistence_reason).or_else(|| {
            if node.is_some() {
                None
            } else if enabled {
                Some("LDK node could not be built; inspect startup logs".into())
            } else {
                None
            }
        });

        let live_holds =
            if enabled && requested_network == "regtest" && config.lightning_hold_enabled {
                match LiveHoldRuntime::open(
                    Path::new(&config.lightning_data_dir).join("live-holds.json"),
                    config.lightning_hold_key.as_deref(),
                    true,
                ) {
                    Ok(runtime) => Some(Arc::new(Mutex::new(runtime))),
                    Err(error) => {
                        tracing::error!("live hold runtime disabled: {error}");
                        None
                    }
                }
            } else {
                None
            };

        Self {
            network: network_name.into(),
            data_dir: config.lightning_data_dir.clone(),
            enabled: enabled && node.is_some() && disable_reason.is_none(),
            persistence_healthy,
            disable_reason,
            node,
            hold_invoices,
            live_holds,
        }
    }

    pub fn start(&self) -> Result<(), String> {
        if self.disable_reason.is_some() || !self.enabled {
            return Err(self.status().reason);
        }
        let node = self.node.as_ref().ok_or_else(|| self.status().reason)?;
        node.start()
            .map_err(|error| format!("LDK node start failed: {error:?}"))
    }
    pub fn stop(&self) -> Result<(), String> {
        let node = self
            .node
            .as_ref()
            .ok_or_else(|| self.status().reason.clone())?;
        node.stop()
            .map_err(|error| format!("LDK node stop failed: {error:?}"))
    }

    /// Create a standard BOLT11 invoice through the running LDK node.
    /// Hold-invoice escrow is intentionally not exposed by this method.
    pub fn create_invoice(
        &self,
        amount_sats: u64,
        description: &str,
        expiry_secs: u32,
    ) -> Result<String, String> {
        let amount_msat = amount_sats
            .checked_mul(1_000)
            .ok_or_else(|| "invoice amount is too large".to_string())?;
        let node = self
            .node
            .as_ref()
            .ok_or_else(|| self.status().reason.clone())?;
        let description = Description::new(description.to_string())
            .map_err(|_| "invoice description is invalid".to_string())?;
        let invoice = node
            .bolt11_payment()
            .receive(
                amount_msat,
                &Bolt11InvoiceDescription::Direct(description),
                expiry_secs,
            )
            .map_err(|error| format!("invoice creation failed: {error:?}"))?;
        Ok(invoice.to_string())
    }

    pub fn pay_invoice(&self, invoice: &str) -> Result<String, String> {
        self.pay_invoice_with_hash(invoice)
            .map(|(payment_id, _)| payment_id)
    }

    pub fn pay_invoice_with_hash(&self, invoice: &str) -> Result<(String, [u8; 32]), String> {
        let node = self
            .node
            .as_ref()
            .ok_or_else(|| self.status().reason.clone())?;
        if !node.status().is_running {
            return Err("LDK node is not running".into());
        }
        let invoice: Bolt11Invoice = invoice
            .parse()
            .map_err(|_| "invalid BOLT11 invoice".to_string())?;
        let payment_hash = invoice.payment_hash().to_byte_array();
        let payment_id = node
            .bolt11_payment()
            .send(&invoice, None)
            .map_err(|error| format!("invoice payment failed: {error:?}"))?;
        Ok((format!("{payment_id:?}"), payment_hash))
    }

    pub fn payment_status_for_hash(
        &self,
        payment_hash: [u8; 32],
    ) -> Result<Option<&'static str>, String> {
        let node = self
            .node
            .as_ref()
            .ok_or_else(|| self.status().reason.clone())?;
        let result = node.list_payments().into_iter().find_map(|payment| {
            let hash = match payment.kind {
                PaymentKind::Bolt11 { hash, .. } | PaymentKind::Bolt11Jit { hash, .. } => hash,
                PaymentKind::Onchain { .. }
                | PaymentKind::Bolt12Offer { .. }
                | PaymentKind::Bolt12Refund { .. }
                | PaymentKind::Spontaneous { .. } => return None,
            };
            (hash.0 == payment_hash).then_some(match payment.status {
                PaymentStatus::Pending => "pending",
                PaymentStatus::Succeeded => "succeeded",
                PaymentStatus::Failed => "failed",
            })
        });
        Ok(result)
    }

    pub fn payment_status(&self) -> Result<serde_json::Value, String> {
        let node = self
            .node
            .as_ref()
            .ok_or_else(|| self.status().reason.clone())?;
        if !node.status().is_running {
            return Err("LDK node is not running".into());
        }
        let payments = node
            .list_payments()
            .into_iter()
            .map(|payment| serde_json::json!({ "payment": format!("{payment:?}") }))
            .collect::<Vec<_>>();
        Ok(serde_json::json!({ "payments": payments }))
    }

    pub fn status(&self) -> NativeLightningStatus {
        let is_running = self
            .node
            .as_ref()
            .map(|node| node.status().is_running)
            .unwrap_or(false);
        NativeLightningStatus {
            backend: "ldk-node".into(),
            network: self.network.clone(),
            data_dir: self.data_dir.clone(),
            enabled: self.enabled,
            operational: is_running,
            reason: if let Some(reason) = &self.disable_reason {
                reason.clone()
            } else if is_running {
                "native LDK node is running".into()
            } else {
                "LDK node is built but not started".into()
            },
            hold_invoices: self.hold_invoices.len(),
            persistence_healthy: self.persistence_healthy,
            runtime_ready: self.enabled && is_running,
            standard_bolt11: self.enabled && is_running,
            hold_invoices_supported: self.live_holds.is_some() && self.enabled && is_running,
            passport_channel_signer: false,
            robosats_ready: false,
        }
    }

    pub fn hold_invoices(&self) -> &HoldInvoiceBook {
        &self.hold_invoices
    }

    pub fn hold_invoices_mut(&mut self) -> &mut HoldInvoiceBook {
        &mut self.hold_invoices
    }

    pub fn live_holds(&self) -> Option<LiveHoldState> {
        self.live_holds.clone()
    }

    pub fn escrow_ready(&self) -> bool {
        let is_running = self
            .node
            .as_ref()
            .map(|node| node.status().is_running)
            .unwrap_or(false);
        self.enabled && is_running && self.live_holds.is_some()
    }

    pub fn event_node(&self) -> Option<Arc<Node>> {
        self.node.clone()
    }

    pub fn create_hold_invoice(
        &self,
        amount_sats: u64,
        description: &str,
        expiry_secs: u32,
    ) -> Result<LiveHoldInvoice, String> {
        if self.network != "regtest" {
            return Err("live hold invoices are regtest-only".into());
        }
        let holds = self
            .live_holds
            .as_ref()
            .ok_or_else(|| "live hold runtime is disabled".to_string())?;
        let preimage = PaymentPreimage(rand::random::<[u8; 32]>());
        let hash =
            PaymentHash(ldk_node::bitcoin::hashes::sha256::Hash::hash(&preimage.0).to_byte_array());

        let description = Description::new(description.to_string())
            .map_err(|_| "invoice description is invalid".to_string())?;
        let node = self
            .node
            .as_ref()
            .ok_or_else(|| self.status().reason.clone())?;
        let amount_msat = amount_sats
            .checked_mul(1_000)
            .ok_or_else(|| "invoice amount too large".to_string())?;
        let invoice = node
            .bolt11_payment()
            .receive_for_hash(
                amount_msat,
                &Bolt11InvoiceDescription::Direct(description),
                expiry_secs,
                hash,
            )
            .map_err(|error| format!("hold invoice creation failed: {error:?}"))?;
        let mut runtime = holds
            .try_lock()
            .map_err(|_| "live hold runtime is busy".to_string())?;
        match runtime.add(preimage, amount_msat, None, invoice.to_string()) {
            Ok(hold) => Ok(hold),
            Err(error) => {
                // The custom payment hash is now registered with LDK. If the
                // durable encrypted record cannot be committed, fail it back
                // immediately so no orphaned HTLC can later arrive without a
                // recoverable preimage.
                let _ = node.bolt11_payment().fail_for_hash(hash);
                Err(error.to_string())
            }
        }
    }

    /// Claim a held payment with its stored preimage, releasing the escrow
    /// funds to us. The resulting `PaymentSuccessful` event is reconciled onto
    /// the matching RoboSats trade by the event loop.
    pub async fn settle_hold(&self, payment_hash: [u8; 32]) -> Result<(), String> {
        let node = self
            .node
            .as_ref()
            .ok_or_else(|| self.status().reason.clone())?;
        let holds = self
            .live_holds
            .as_ref()
            .ok_or_else(|| "live hold runtime is disabled".to_string())?;
        hold::settle(node, holds, PaymentHash(payment_hash))
            .await
            .map_err(|error| error.to_string())
    }

    /// Fail a held payment back to the payer, releasing the escrow hold. The
    /// resulting `PaymentFailed` event is reconciled onto the matching
    /// RoboSats trade by the event loop.
    pub async fn cancel_hold(&self, payment_hash: [u8; 32]) -> Result<(), String> {
        let node = self
            .node
            .as_ref()
            .ok_or_else(|| self.status().reason.clone())?;
        let holds = self
            .live_holds
            .as_ref()
            .ok_or_else(|| "live hold runtime is disabled".to_string())?;
        hold::cancel(node, holds, PaymentHash(payment_hash))
            .await
            .map_err(|error| error.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config(network: &str, enabled: bool) -> Config {
        Config {
            host: "127.0.0.1".into(),
            port: 3000,
            arkade_server_url: String::new(),
            boltz_url: String::new(),
            lightning_network: network.into(),
            lightning_data_dir: "/tmp/ozaru-ldk-test".into(),
            lightning_enabled: enabled,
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

    #[test]
    fn native_backend_requires_rpc_credentials() {
        let backend = NativeLightning::from_config(&config("regtest", true));
        let status = backend.status();
        assert!(!status.enabled);
        assert!(!status.operational);
        assert!(status.reason.contains("BITCOIN_RPC_USER"));
    }

    #[test]
    fn mainnet_requires_explicit_opt_in() {
        let backend = NativeLightning::from_config(&config("mainnet", true));
        assert!(backend.status().reason.contains("MAINNET_ALLOWED"));
    }
}
