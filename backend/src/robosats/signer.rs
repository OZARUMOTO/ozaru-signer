use ldk_node::bitcoin::secp256k1::{ecdsa::Signature, Message, PublicKey, Secp256k1};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use thiserror::Error;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SigningRequest {
    pub request_id: String,
    pub operation: String,
    pub payload_sha256: String,
    pub display_amount_sats: Option<u64>,
    pub display_destination: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PassportApproval {
    pub request_id: String,
    pub signature: Vec<u8>,
    /// SEC1-encoded secp256k1 public key returned by Passport.
    pub passport_pubkey: String,
}

#[derive(Debug, Error)]
pub enum PassportSignerError {
    #[error("Passport signer is not connected")]
    NotConnected,
    #[error("Passport approval is required; server cannot sign channel or escrow transactions")]
    ApprovalRequired,
    #[error("approval request does not match")]
    Mismatch,
}

/// Adapter boundary for the future Quantum-Link transport.
///
/// The companion/Passport side must display the request, obtain user approval,
/// and return a verified signature. This backend intentionally has no software
/// fallback and therefore cannot accidentally spend or sign channel state.
#[derive(Debug, Clone, Default)]
pub struct PassportSigner {
    connected: bool,
    passport_pubkey: Option<String>,
}

impl PassportSigner {
    pub fn disconnected() -> Self {
        Self::default()
    }

    pub fn connected(passport_pubkey: impl Into<String>) -> Self {
        Self {
            connected: true,
            passport_pubkey: Some(passport_pubkey.into()),
        }
    }

    pub fn is_connected(&self) -> bool {
        self.connected
    }

    pub fn passport_pubkey(&self) -> Option<&str> {
        self.passport_pubkey.as_deref()
    }

    /// Drop the connection and any pinned identity. Used when the transport
    /// disconnects or the operator revokes the pairing.
    pub fn disconnect(&mut self) {
        self.connected = false;
        self.passport_pubkey = None;
    }

    pub fn request_approval(&self, _request: &SigningRequest) -> Result<(), PassportSignerError> {
        if !self.connected {
            return Err(PassportSignerError::NotConnected);
        }
        Err(PassportSignerError::ApprovalRequired)
    }

    pub fn verify_approval(
        &self,
        request: &SigningRequest,
        approval: &PassportApproval,
    ) -> Result<(), PassportSignerError> {
        if !self.connected {
            return Err(PassportSignerError::NotConnected);
        }
        if approval.request_id != request.request_id
            || self.passport_pubkey.as_deref() != Some(approval.passport_pubkey.as_str())
        {
            return Err(PassportSignerError::Mismatch);
        }
        let public_key = PublicKey::from_slice(
            &hex::decode(&approval.passport_pubkey).map_err(|_| PassportSignerError::Mismatch)?,
        )
        .map_err(|_| PassportSignerError::Mismatch)?;
        let mut signature = Signature::from_compact(&approval.signature)
            .map_err(|_| PassportSignerError::Mismatch)?;
        // High-S and low-S forms of the same ECDSA signature are both valid;
        // normalize so verification accepts either encoding.
        signature.normalize_s();
        let digest = Sha256::digest(request_canonical_bytes(request));
        Secp256k1::verification_only()
            .verify_ecdsa(
                &Message::from_digest(digest.into()),
                &signature,
                &public_key,
            )
            .map_err(|_| PassportSignerError::Mismatch)
    }
}

fn request_canonical_bytes(request: &SigningRequest) -> Vec<u8> {
    serde_json::to_vec(request).expect("SigningRequest is serializable")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request() -> SigningRequest {
        SigningRequest {
            request_id: "request-1".into(),
            operation: "robosats-hold-settle".into(),
            payload_sha256: "a".repeat(64),
            display_amount_sats: Some(10_000),
            display_destination: Some("lnbc1...".into()),
        }
    }

    fn approval_for(request: &SigningRequest) -> PassportApproval {
        let secret = ldk_node::bitcoin::secp256k1::SecretKey::from_slice(&[7u8; 32]).unwrap();
        let secp = Secp256k1::new();
        let public_key = PublicKey::from_secret_key(&secp, &secret);
        let digest = Sha256::digest(request_canonical_bytes(request));
        let signature = secp
            .sign_ecdsa(&Message::from_digest(digest.into()), &secret)
            .serialize_compact()
            .to_vec();
        PassportApproval {
            request_id: request.request_id.clone(),
            signature,
            passport_pubkey: hex::encode(public_key.serialize()),
        }
    }

    #[test]
    fn passport_approval_requires_a_valid_signature() {
        let request = request();
        let approval = approval_for(&request);
        let signer = PassportSigner::connected(approval.passport_pubkey.clone());
        assert!(signer.verify_approval(&request, &approval).is_ok());

        let mut tampered = approval.clone();
        tampered.signature[0] ^= 1;
        assert!(matches!(
            signer.verify_approval(&request, &tampered),
            Err(PassportSignerError::Mismatch)
        ));
    }
}
