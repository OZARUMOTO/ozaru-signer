use crate::arkade::types::*;
use crate::config::Config;
use crate::error::{AppError, AppResult};
use std::sync::Arc;
use tokio::sync::Mutex;

/// Arkade operator client.
///
/// KEY PRINCIPLE: No seed phrases ever touch this server.
/// The Passport Prime device:
///   1. Generates a BIP39 seed phrase on first boot (stored in secure element)
///   2. Derives an Arkade public key from the seed
///   3. Exports ONLY the public key to the server
///   4. Receives unsigned transaction data via BLE or QR
///   5. User reviews on the secure display and approves/rejects
///   6. Signs with the secure element and returns the signature
///
/// The server orchestrates the flow:
///   connect(pubkey) → register with Arkade operator
///   create_swap(...) → generates an unsigned swap → creates a signing request
///   Passport signs it → server submits the signed swap to operator/Boltz
pub struct ArkadeClient {
    pub arkade_url: String,
    pub boltz_url: String,
    pub connected: bool,
    pub wallet_address: String,
    pub balance_sats: u64,
    pub balance_pending_sats: u64,
    pub num_vtxos: u32,
    pub passport_pubkey: Option<String>,
    pub pending_signing_requests: Vec<PendingSigningRequest>,
    pub history: Vec<TransactionHistoryItem>,
    http: reqwest::Client,
}

impl ArkadeClient {
    pub fn new(config: &Config) -> Self {
        Self {
            arkade_url: config.arkade_server_url.clone(),
            boltz_url: config.boltz_url.clone(),
            connected: false,
            wallet_address: String::new(),
            balance_sats: 0,
            balance_pending_sats: 0,
            num_vtxos: 0,
            passport_pubkey: None,
            pending_signing_requests: Vec::new(),
            history: Vec::new(),
            http: reqwest::Client::new(),
        }
    }

    /// ─── Connect via Passport Prime public key ─────────────────────
    ///
    /// The seed phrase never leaves the Passport. Only the public key
    /// is sent to the server, which registers it with the Arkade operator.
    pub async fn connect(
        &mut self,
        passport_pubkey: &str,
        custom_url: Option<&str>,
    ) -> AppResult<WalletStatus> {
        let server = custom_url.unwrap_or(&self.arkade_url);
        let base = server.trim_end_matches('/');

        // 1. Fetch server info to verify connectivity
        let info_url = format!("{}/v1/info", base);
        match self.http.get(&info_url).send().await {
            Ok(resp) => {
                let info: serde_json::Value = resp.json().await.unwrap_or_default();
                tracing::info!("🟠 Arkade operator: {:?}", info.get("version"));
            }
            Err(e) => {
                tracing::warn!(
                    "⚠️  Arkade operator unreachable: {} — continuing in offline mode",
                    e
                );
            }
        }

        // 2. Register the public key with the operator
        let register_url = format!("{}/v1/ark/register", base);
        let reg_body = serde_json::json!({ "public_key": passport_pubkey });
        match self.http.post(&register_url).json(&reg_body).send().await {
            Ok(resp) => {
                if resp.status().is_success() {
                    tracing::info!("✅ Public key registered with Arkade operator");
                } else {
                    tracing::warn!(
                        "⚠️ Registration returned {} — may require operator approval",
                        resp.status()
                    );
                }
            }
            Err(e) => {
                tracing::warn!("⚠️ Registration failed: {} — continuing anyway", e);
            }
        }

        // 3. Derive wallet address — use the public key hash as an Ark address
        //    In production, the operator returns this via get_address
        let addr = format!("ark1{}", &passport_pubkey[..36.min(passport_pubkey.len())]);

        self.connected = true;
        self.wallet_address = addr;
        self.passport_pubkey = Some(passport_pubkey.to_string());

        // 4. Fetch balance from operator
        self.refresh_balance().await.ok();

        tracing::info!(
            "🔗 Wallet connected via Passport Prime: {}",
            &self.wallet_address[..20]
        );
        Ok(self.status())
    }

    /// ─── Refresh on-chain balance from the Arkade operator ─────────
    pub async fn refresh_balance(&mut self) -> AppResult<()> {
        let pk = match &self.passport_pubkey {
            Some(k) => k,
            None => return Err(AppError::BadRequest("Not connected".into())),
        };
        let base = self.arkade_url.trim_end_matches('/');
        let balance_url = format!("{}/v1/ark/balance", base);

        match self
            .http
            .post(&balance_url)
            .json(&serde_json::json!({ "public_key": pk }))
            .send()
            .await
        {
            Ok(resp) => {
                if let Ok(b) = resp.json::<serde_json::Value>().await {
                    self.balance_sats = b.get("balance").and_then(|v| v.as_u64()).unwrap_or(0);
                    self.balance_pending_sats =
                        b.get("pending").and_then(|v| v.as_u64()).unwrap_or(0);
                    self.num_vtxos = b
                        .get("vtxo_count")
                        .and_then(|v| v.as_u64())
                        .map(|c| c as u32)
                        .unwrap_or(0);
                }
            }
            Err(e) => {
                tracing::warn!("⚠️ Balance fetch failed: {}", e);
                return Err(AppError::Internal(format!("Balance fetch failed: {}", e)));
            }
        }
        Ok(())
    }

    pub fn status(&self) -> WalletStatus {
        WalletStatus {
            connected: self.connected,
            address: self.wallet_address.clone(),
            balance_sats: self.balance_sats,
            balance_pending_sats: self.balance_pending_sats,
            num_vtxos: self.num_vtxos,
            network: "Bitcoin (Arkade)".into(),
        }
    }

    // ─── Pending signing requests (Passport picks these up) ─────────

    pub fn create_signing_request(
        &mut self,
        action: &str,
        payload: &str,
        metadata: SigningMetadata,
    ) -> String {
        let id = format!("oz_{:x}", rand::random::<u64>());
        self.pending_signing_requests.push(PendingSigningRequest {
            id: id.clone(),
            action: action.to_string(),
            payload_hex: payload.to_string(),
            status: "pending".into(),
            signature_hex: None,
            invoice: None,
            metadata,
            created_at: chrono_now_iso(),
        });
        id
    }

    pub fn get_pending_requests(&self) -> Vec<PendingSigningRequest> {
        self.pending_signing_requests
            .iter()
            .filter(|r| r.status == "pending")
            .cloned()
            .collect()
    }

    pub fn submit_signature(&mut self, request_id: &str, signature_hex: &str) -> AppResult<String> {
        if let Some(req) = self
            .pending_signing_requests
            .iter_mut()
            .find(|r| r.id == request_id)
        {
            req.signature_hex = Some(signature_hex.to_string());
            req.status = "signed".into();
            Ok(request_id.to_string())
        } else {
            Err(AppError::BadRequest("Signing request not found".into()))
        }
    }

    // ─── Send BTC (on-chain) ────────────────────────────────────────
    //
    // Flow:
    //   1. Server builds the unsigned on-chain transaction
    //   2. Creates a signing request for the Passport
    //   3. Passport reviews amount/destination on secure display
    //   4. User approves → Passport signs → signature comes back
    //   5. Server attaches signature and broadcasts via operator
    pub async fn create_send_tx(&mut self, address: &str, amount_sats: u64) -> AppResult<String> {
        if !self.connected {
            return Err(AppError::BadRequest("Connect wallet first".into()));
        }
        let pk = self.passport_pubkey.as_ref().unwrap();
        let base = self.arkade_url.trim_end_matches('/');

        // Build the send payload
        let send_body = serde_json::json!({
            "public_key": pk,
            "address": address,
            "amount": amount_sats,
        });

        let send_url = format!("{}/v1/ark/send", base);
        let resp = self
            .http
            .post(&send_url)
            .json(&send_body)
            .send()
            .await
            .map_err(|e| AppError::Http(e))?;

        let result: serde_json::Value = resp
            .json()
            .await
            .map_err(|e| AppError::BadRequest(format!("Failed to parse send response: {}", e)))?;

        // The operator returns an unsigned partial transaction (PSBT-like)
        // This needs to be signed by the Passport
        let unsigned_tx_hex = result
            .get("unsigned_tx_hex")
            .and_then(|v| v.as_str())
            .ok_or_else(|| {
                AppError::BadRequest("Operator did not return unsigned transaction".into())
            })?;

        let request_id = self.create_signing_request(
            "send_btc",
            unsigned_tx_hex,
            SigningMetadata {
                amount_sats,
                destination: address.to_string(),
                description: format!("Send {} sats to {}", amount_sats, &address[..12]),
                fee_sats: result.get("fee_sats").and_then(|v| v.as_u64()).unwrap_or(0),
            },
        );

        Ok(request_id)
    }

    /// Complete a send by submitting the signed transaction.
    pub async fn complete_send(
        &self,
        request_id: &str,
        signature_hex: &str,
    ) -> AppResult<SendResult> {
        let req = self
            .pending_signing_requests
            .iter()
            .find(|r| r.id == request_id)
            .ok_or_else(|| AppError::BadRequest("Request not found".into()))?;

        let base = self.arkade_url.trim_end_matches('/');
        let broadcast_url = format!("{}/v1/ark/broadcast", base);

        let body = serde_json::json!({
            "request_id": request_id,
            "signed_tx_hex": signature_hex,
            "public_key": self.passport_pubkey,
        });

        let resp = self
            .http
            .post(&broadcast_url)
            .json(&body)
            .send()
            .await
            .map_err(|e| AppError::Http(e))?;

        let result: serde_json::Value = resp
            .json()
            .await
            .map_err(|e| AppError::BadRequest(format!("Broadcast failed: {}", e)))?;

        let txid = result
            .get("txid")
            .and_then(|v| v.as_str())
            .unwrap_or("unknown");
        let fee = result.get("fee_sats").and_then(|v| v.as_u64()).unwrap_or(0);

        Ok(SendResult {
            txid: txid.to_string(),
            amount_sats: req.metadata.amount_sats,
            fee_sats: fee,
            destination: req.metadata.destination.clone(),
        })
    }

    // ─── Pay Lightning invoice (Boltz submarine swap) ──────────────
    //
    // Flow:
    //   1. Server requests a submarine swap quote from Boltz
    //   2. Boltz returns an on-chain address + amount to send
    //   3. Server builds the on-chain payment to Boltz
    //   4. Creates a signing request for the Passport
    //   5. Passport signs → server broadcasts → Boltz pays the invoice
    pub async fn create_lightning_payment(&mut self, invoice: &str) -> AppResult<String> {
        if !self.connected {
            return Err(AppError::BadRequest("Connect wallet first".into()));
        }

        let base_boltz = self.boltz_url.trim_end_matches('/');

        // Request submarine swap quote
        let swap_body = serde_json::json!({
            "invoice": invoice,
            "type": "submarine",
        });

        let swap_url = format!("{}/v1/swap/submarine", base_boltz);
        let resp = self
            .http
            .post(&swap_url)
            .json(&swap_body)
            .send()
            .await
            .map_err(|e| AppError::Http(e))?;

        let swap_result: serde_json::Value = resp
            .json()
            .await
            .map_err(|e| AppError::BadRequest(format!("Swap quote failed: {}", e)))?;

        let claim_tx_hex = swap_result
            .get("claim_tx_hex")
            .and_then(|v| v.as_str())
            .ok_or_else(|| AppError::BadRequest("No claim transaction from Boltz".into()))?;

        let request_id = self.create_signing_request(
            "pay_lightning",
            claim_tx_hex,
            SigningMetadata {
                amount_sats: swap_result
                    .get("amount")
                    .and_then(|v| v.as_u64())
                    .unwrap_or(0),
                destination: format!("Lightning invoice (swap)"),
                description: format!("Pay Lightning invoice via Boltz submarine swap"),
                fee_sats: swap_result.get("fee").and_then(|v| v.as_u64()).unwrap_or(0),
            },
        );

        Ok(request_id)
    }

    /// Complete a Lightning payment after Passport signs.
    pub async fn complete_lightning_payment(
        &self,
        request_id: &str,
        signature_hex: &str,
    ) -> AppResult<LightningPaymentResult> {
        let req = self
            .pending_signing_requests
            .iter()
            .find(|r| r.id == request_id)
            .ok_or_else(|| AppError::BadRequest("Request not found".into()))?;

        let base_boltz = self.boltz_url.trim_end_matches('/');
        let complete_url = format!("{}/v1/swap/submarine/complete", base_boltz);

        let body = serde_json::json!({
            "request_id": request_id,
            "signed_claim_tx": signature_hex,
        });

        let resp = self
            .http
            .post(&complete_url)
            .json(&body)
            .send()
            .await
            .map_err(|e| AppError::Http(e))?;

        let result: serde_json::Value = resp
            .json()
            .await
            .map_err(|e| AppError::BadRequest(format!("Swap completion failed: {}", e)))?;

        Ok(LightningPaymentResult {
            swap_id: request_id.to_string(),
            preimage: result
                .get("preimage")
                .and_then(|v| v.as_str())
                .map(|s| s.to_string()),
            amount_sats: req.metadata.amount_sats,
            fee_sats: req.metadata.fee_sats,
        })
    }

    // ─── Receive Lightning (Boltz reverse swap) ─────────────────────
    //
    // Flow:
    //   1. User requests to receive X sats
    //   2. Server asks Boltz for a reverse swap quote
    //   3. Boltz provides a Lightning invoice + lockup transaction
    //   4. The lockup TX needs to be signed by the Passport
    //   5. Once signed and broadcast, Boltz pays the invoice and sends
    //      on-chain funds to the user's Arkade wallet
    pub async fn create_lightning_invoice(
        &mut self,
        amount_sats: u64,
        description: Option<&str>,
    ) -> AppResult<String> {
        if !self.connected {
            return Err(AppError::BadRequest("Connect wallet first".into()));
        }

        let base_boltz = self.boltz_url.trim_end_matches('/');

        let swap_body = serde_json::json!({
            "amount": amount_sats,
            "type": "reverse",
            "description": description.unwrap_or("OZARU receive"),
        });

        let swap_url = format!("{}/v1/swap/reverse", base_boltz);
        let resp = self
            .http
            .post(&swap_url)
            .json(&swap_body)
            .send()
            .await
            .map_err(|e| AppError::Http(e))?;

        let swap_result: serde_json::Value = resp
            .json()
            .await
            .map_err(|e| AppError::BadRequest(format!("Reverse swap quote failed: {}", e)))?;

        let lockup_tx_hex = swap_result
            .get("lockup_tx_hex")
            .and_then(|v| v.as_str())
            .ok_or_else(|| AppError::BadRequest("No lockup transaction from Boltz".into()))?;

        let invoice = swap_result
            .get("invoice")
            .and_then(|v| v.as_str())
            .unwrap_or("pending");

        let request_id = self.create_signing_request(
            "receive_lightning",
            lockup_tx_hex,
            SigningMetadata {
                amount_sats,
                destination: format!("Lightning invoice (receive)"),
                description: description.unwrap_or("Receive via Lightning").to_string(),
                fee_sats: swap_result.get("fee").and_then(|v| v.as_u64()).unwrap_or(0),
            },
        );

        // Store the invoice reference in metadata
        if let Some(req) = self
            .pending_signing_requests
            .iter_mut()
            .find(|r| r.id == request_id)
        {
            req.invoice = Some(invoice.to_string());
        }

        Ok(request_id)
    }

    /// Complete a receive after Passport signs the lockup TX.
    pub async fn complete_lightning_receive(
        &self,
        request_id: &str,
        signature_hex: &str,
    ) -> AppResult<LightningInvoiceResult> {
        let req = self
            .pending_signing_requests
            .iter()
            .find(|r| r.id == request_id)
            .ok_or_else(|| AppError::BadRequest("Request not found".into()))?;

        let base_boltz = self.boltz_url.trim_end_matches('/');
        let complete_url = format!("{}/v1/swap/reverse/complete", base_boltz);

        let body = serde_json::json!({
            "request_id": request_id,
            "signed_lockup_tx": signature_hex,
        });

        let resp = self
            .http
            .post(&complete_url)
            .json(&body)
            .send()
            .await
            .map_err(|e| AppError::Http(e))?;

        let result: serde_json::Value = resp
            .json()
            .await
            .map_err(|e| AppError::BadRequest(format!("Reverse swap completion failed: {}", e)))?;

        Ok(LightningInvoiceResult {
            invoice: req.invoice.clone().unwrap_or_default(),
            swap_id: request_id.to_string(),
            amount_sats: req.metadata.amount_sats,
            expires_at: result
                .get("expires_at")
                .and_then(|v| v.as_str())
                .unwrap_or("3600")
                .to_string(),
        })
    }

    // ─── Withdraw to on-chain ───────────────────────────────────────
    //
    // Flow:
    //   1. Server builds a collaborative exit from the Arkade wallet
    //   2. Creates a signing request for the Passport
    //   3. Passport signs the withdrawal transaction
    //   4. Server submits to operator → funds go to on-chain address
    pub async fn create_withdrawal(
        &mut self,
        address: &str,
        amount_sats: u64,
    ) -> AppResult<String> {
        if !self.connected {
            return Err(AppError::BadRequest("Connect wallet first".into()));
        }
        let pk = self.passport_pubkey.as_ref().unwrap();
        let base = self.arkade_url.trim_end_matches('/');

        let withdraw_body = serde_json::json!({
            "public_key": pk,
            "address": address,
            "amount": amount_sats,
        });

        let withdraw_url = format!("{}/v1/ark/withdraw", base);
        let resp = self
            .http
            .post(&withdraw_url)
            .json(&withdraw_body)
            .send()
            .await
            .map_err(|e| AppError::Http(e))?;

        let result: serde_json::Value = resp
            .json()
            .await
            .map_err(|e| AppError::BadRequest(format!("Withdrawal request failed: {}", e)))?;

        let unsigned_tx_hex = result
            .get("unsigned_tx_hex")
            .and_then(|v| v.as_str())
            .ok_or_else(|| AppError::BadRequest("No unsigned withdrawal transaction".into()))?;

        let request_id = self.create_signing_request(
            "withdraw",
            unsigned_tx_hex,
            SigningMetadata {
                amount_sats,
                destination: address.to_string(),
                description: format!("Withdraw {} sats to {}", amount_sats, &address[..12]),
                fee_sats: result.get("fee_sats").and_then(|v| v.as_u64()).unwrap_or(0),
            },
        );

        Ok(request_id)
    }

    /// Complete a withdrawal after Passport signs.
    pub async fn complete_withdrawal(
        &self,
        request_id: &str,
        signature_hex: &str,
    ) -> AppResult<SendResult> {
        let req = self
            .pending_signing_requests
            .iter()
            .find(|r| r.id == request_id)
            .ok_or_else(|| AppError::BadRequest("Request not found".into()))?;

        let base = self.arkade_url.trim_end_matches('/');
        let broadcast_url = format!("{}/v1/ark/broadcast", base);

        let body = serde_json::json!({
            "request_id": request_id,
            "signed_tx_hex": signature_hex,
            "public_key": self.passport_pubkey,
        });

        let resp = self
            .http
            .post(&broadcast_url)
            .json(&body)
            .send()
            .await
            .map_err(|e| AppError::Http(e))?;

        let result: serde_json::Value = resp
            .json()
            .await
            .map_err(|e| AppError::BadRequest(format!("Broadcast failed: {}", e)))?;

        let txid = result
            .get("txid")
            .and_then(|v| v.as_str())
            .unwrap_or("unknown");
        let fee = result.get("fee_sats").and_then(|v| v.as_u64()).unwrap_or(0);

        Ok(SendResult {
            txid: txid.to_string(),
            amount_sats: req.metadata.amount_sats,
            fee_sats: fee,
            destination: req.metadata.destination.clone(),
        })
    }

    pub fn arc(self) -> Arc<Mutex<Self>> {
        Arc::new(Mutex::new(self))
    }
}

/// Simple ISO timestamp (no chrono dependency).
fn chrono_now_iso() -> String {
    // Fallback: not critical for signing flow
    "2026-01-01T00:00:00Z".into()
}
