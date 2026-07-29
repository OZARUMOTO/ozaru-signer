//! Transaction data types for the OZARU Passport Prime signing app.
//!
//! These types mirror the backend's Arkade signing request types so
//! that the Passport can parse signing requests received via BLE or QR,
//! display them on the secure screen, and return signed responses.

use serde::{Deserialize, Serialize};

// ─── Types received from the backend (signing requests) ─────

/// A signing request from the OZARU backend.
/// The seed NEVER leaves the Passport — only this request data
/// is sent to the device for user review and signing.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ArkadeSigningRequest {
    /// Unique request ID (assigned by the backend)
    pub request_id: String,
    /// Action type: send_btc, pay_lightning, receive_lightning, withdraw
    pub action: String,
    /// Hex-encoded unsigned transaction payload
    pub payload_hex: String,
    /// Human-readable metadata for the secure display
    pub metadata: SigningRequestMetadata,
    /// BIP32 derivation path for the key to use
    #[serde(default = "default_derivation_path")]
    pub derivation_path: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SigningRequestMetadata {
    pub amount_sats: u64,
    pub destination: String,
    pub description: String,
    pub fee_sats: u64,
}

fn default_derivation_path() -> String {
    "m/84'/0'/0'/0/0".into()
}

// ─── Types sent back to the backend (signing responses) ─────

/// The signed response sent back to the OZARU backend.
/// Contains the secp256k1 signature produced by the secure element.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ArkadeSigningResponse {
    /// Matches the request_id from the signing request
    pub request_id: String,
    /// Hex-encoded secp256k1 signature
    pub signature_hex: String,
    /// Hex-encoded public key (for verification)
    pub public_key_hex: String,
    /// Unix timestamp when the signature was made
    pub signed_at: u64,
    /// Which action was signed
    pub action: String,
}

// ─── Transaction display types ──────────────────────────────

/// A transaction that needs hardware signing approval.
/// Displayed on the Passport's secure screen for user review.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TransactionData {
    /// Amount in satoshis
    pub amount_sats: u64,
    /// Destination (Lightning invoice, on-chain address, or merchant)
    pub destination: String,
    /// Human-readable description
    pub description: String,
    /// Network fee in satoshis
    pub fee_sats: u64,
    /// Transaction hash (for reference)
    pub tx_hash_hex: String,
    /// Type of transaction
    pub tx_type: TransactionType,
    /// Derivation path for the key to use
    pub derivation_path: String,
    /// Backend request ID
    pub request_id: String,
    /// Action type
    pub action: String,
}

/// Types of transactions this signer can handle.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum TransactionType {
    LightningPayment,
    CardPurchase,
    OnChainTransfer,
    AuthSigning,
}

/// Result of a successful signing operation.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SigningResult {
    pub signature: Signature,
    pub transaction: TransactionData,
    pub signed_at: u64,
}

/// A secp256k1 signature returned by the secure element.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Signature {
    pub signature_hex: String,
    pub public_key_hex: String,
    pub r: String,
    pub s: String,
}

/// BIP32 path derivation helper.
#[derive(Debug, Clone)]
pub struct BIP32Path {
    pub path: String,
    pub depth: u8,
}
