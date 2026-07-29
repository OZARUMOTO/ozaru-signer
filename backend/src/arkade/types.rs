use serde::{Deserialize, Serialize};

/// Wallet status returned to the frontend.
#[derive(Debug, Serialize)]
pub struct WalletStatus {
    pub connected: bool,
    pub address: String,
    pub balance_sats: u64,
    pub balance_pending_sats: u64,
    pub num_vtxos: u32,
    pub network: String,
}

/// Metadata about what needs signing — shown on the Passport secure display.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SigningMetadata {
    pub amount_sats: u64,
    pub destination: String,
    pub description: String,
    pub fee_sats: u64,
}

/// A signing request waiting for Passport Prime approval.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PendingSigningRequest {
    pub id: String,
    pub action: String,
    pub payload_hex: String,
    pub status: String,
    pub signature_hex: Option<String>,
    pub metadata: SigningMetadata,
    #[serde(default)]
    pub invoice: Option<String>,
    #[serde(default)]
    pub created_at: String,
}

/// Transaction history item.
#[derive(Debug, Clone, Serialize)]
pub struct TransactionHistoryItem {
    pub id: String,
    pub action: String,
    pub amount_sats: u64,
    pub destination: String,
    pub status: String,
    pub timestamp: String,
    pub txid: Option<String>,
    pub fee_sats: u64,
}

/// Connect request — uses Passport Prime public key, never a seed phrase.
#[derive(Debug, Deserialize)]
pub struct ConnectRequest {
    /// Public key from Passport Prime (the seed never leaves the device)
    pub passport_pubkey: String,
    /// Optional custom Arkade operator URL
    pub arkade_url: Option<String>,
}

/// Send BTC request.
#[derive(Debug, Deserialize)]
pub struct SendRequest {
    pub address: String,
    pub amount_sats: u64,
}

/// Pay Lightning invoice request.
#[derive(Debug, Deserialize)]
pub struct PayInvoiceRequest {
    pub invoice: String,
}

/// Create Lightning invoice request.
#[derive(Debug, Deserialize)]
pub struct CreateInvoiceRequest {
    pub amount_sats: u64,
    pub description: Option<String>,
}

/// Withdraw to on-chain request.
#[derive(Debug, Deserialize)]
pub struct WithdrawRequest {
    pub address: String,
    pub amount_sats: u64,
}

/// Result of sending BTC.
#[derive(Debug, Serialize)]
pub struct SendResult {
    pub txid: String,
    pub amount_sats: u64,
    pub fee_sats: u64,
    pub destination: String,
}

/// Result of a Lightning payment.
#[derive(Debug, Serialize)]
pub struct LightningPaymentResult {
    pub swap_id: String,
    pub preimage: Option<String>,
    pub amount_sats: u64,
    pub fee_sats: u64,
}

/// Result of generating a Lightning invoice.
#[derive(Debug, Serialize)]
pub struct LightningInvoiceResult {
    pub invoice: String,
    pub swap_id: String,
    pub amount_sats: u64,
    pub expires_at: String,
}

/// Submit a signature from Passport Prime.
#[derive(Debug, Deserialize)]
pub struct SubmitSignatureRequest {
    pub request_id: String,
    pub signature_hex: String,
}


