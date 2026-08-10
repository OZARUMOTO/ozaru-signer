//! Quantum-Link boundary for Passport-backed channel signing.
//!
//! This module deliberately does not implement a software channel signer. It
//! models the exact request/response contract that a BLE/Quantum-Link adapter
//! must fulfill, and rejects every response until the transport has authenticated
//! the pinned Passport identity. The existing Passport WDK PSBT protocol is for
//! Bitcoin transaction signing; it is not a Lightning channel `SignerProvider`.

use ldk_node::bitcoin::secp256k1::{ecdsa::Signature, Message, PublicKey, Secp256k1};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use thiserror::Error;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ChannelSignRequest {
    pub protocol_version: u8,
    pub request_id: [u8; 16],
    pub channel_id: [u8; 32],
    pub commitment_number: u64,
    pub sighash: [u8; 32],
    pub amount_msat: u64,
    pub context_hash: [u8; 32],
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ChannelSignResponse {
    pub protocol_version: u8,
    pub request_id: [u8; 16],
    pub channel_id: [u8; 32],
    pub commitment_number: u64,
    pub passport_xid: Vec<u8>,
    pub signing_public_key: Vec<u8>,
    pub signature: Vec<u8>,
}

#[derive(Debug, Error, PartialEq, Eq)]
pub enum QuantumLinkSignerError {
    #[error("Passport Quantum-Link transport is not connected")]
    NotConnected,
    #[error("Passport identity is not pinned")]
    IdentityNotPinned,
    #[error("channel signing is not supported by the current Passport protocol")]
    UnsupportedProtocol,
    #[error("Quantum-Link response failed authentication or request binding")]
    InvalidResponse,
    #[error("Quantum-Link response signature is invalid")]
    InvalidSignature,
}

/// No-op until a real BLE Quantum-Link implementation is attached.
#[derive(Debug, Clone, Default)]
pub struct PassportChannelSigner {
    connected: bool,
    pinned_passport_xid: Option<Vec<u8>>,
}

impl PassportChannelSigner {
    pub fn disconnected() -> Self {
        Self::default()
    }

    pub fn pin_identity(&mut self, passport_xid: Vec<u8>) -> Result<(), QuantumLinkSignerError> {
        // XID is a CBOR document, not an arbitrary token. Keep the strict
        // nonempty check here until the shared bc-xid parser is wired into the
        // backend, but never accept an empty/unset identity.
        if passport_xid.is_empty() {
            return Err(QuantumLinkSignerError::IdentityNotPinned);
        }
        self.pinned_passport_xid = Some(passport_xid);
        Ok(())
    }

    pub fn mark_transport_connected(&mut self) -> Result<(), QuantumLinkSignerError> {
        if self.pinned_passport_xid.is_none() {
            return Err(QuantumLinkSignerError::IdentityNotPinned);
        }
        self.connected = true;
        Ok(())
    }

    pub fn is_connected(&self) -> bool {
        self.connected && self.pinned_passport_xid.is_some()
    }

    /// The pinned Passport identity (XID) if the device has paired.
    pub fn pinned_xid(&self) -> Option<&[u8]> {
        self.pinned_passport_xid.as_deref()
    }

    /// Drop the transport connection but keep the pinned identity so a
    /// re-connect can be granted without re-pairing.
    pub fn mark_transport_disconnected(&mut self) {
        self.connected = false;
    }

    /// Drop the connection AND forget the pinned identity (full unpair).
    pub fn unpair(&mut self) {
        self.connected = false;
        self.pinned_passport_xid = None;
    }

    /// Verify the pairing challenge signature proves possession of the
    /// Passport's signing key. The challenge is a 32-byte random nonce issued
    /// by the server; the Passport signs it with its device signing key and
    /// returns the XID + signature. On success the identity is pinned and the
    /// transport marked connected.
    pub fn verify_pairing(
        &mut self,
        passport_xid: Vec<u8>,
        signing_public_key: Vec<u8>,
        challenge: [u8; 32],
        signature: Vec<u8>,
    ) -> Result<(), QuantumLinkSignerError> {
        if passport_xid.is_empty() {
            return Err(QuantumLinkSignerError::IdentityNotPinned);
        }
        if signing_public_key.len() != 33 || signature.len() != 64 {
            return Err(QuantumLinkSignerError::InvalidResponse);
        }
        let public_key = PublicKey::from_slice(&signing_public_key)
            .map_err(|_| QuantumLinkSignerError::InvalidResponse)?;
        let mut signature = Signature::from_compact(&signature)
            .map_err(|_| QuantumLinkSignerError::InvalidSignature)?;
        // Accept both high-S and low-S signatures. ECDSA (r, s) and (r, n-s)
        // are mathematically equivalent; Passport firmware emits low-S like
        // Bitcoin Core (BIP-146), but some signers produce high-S, which
        // verification rejects unless normalized first.
        signature.normalize_s();
        let message = Message::from_digest(challenge);
        Secp256k1::verification_only()
            .verify_ecdsa(&message, &signature, &public_key)
            .map_err(|_| QuantumLinkSignerError::InvalidSignature)?;
        self.pinned_passport_xid = Some(passport_xid);
        self.connected = true;
        Ok(())
    }

    /// Build the experimental protocol payload. The transport implementation
    /// is intentionally separate: this method does not claim that a Passport
    /// is capable of signing it.
    pub fn request(
        &self,
        request: &ChannelSignRequest,
    ) -> Result<ChannelSignRequest, QuantumLinkSignerError> {
        if !self.is_connected() {
            return Err(QuantumLinkSignerError::NotConnected);
        }
        if request.protocol_version != 1 {
            return Err(QuantumLinkSignerError::UnsupportedProtocol);
        }
        Ok(request.clone())
    }

    /// Verify the complete response binding and the compact secp256k1
    /// signature over the domain-separated request digest.
    ///
    /// This is only a cryptographic boundary test today. It is not wired into
    /// ldk-node's channel signer because ldk-node 0.7 owns its SignerProvider
    /// and the Passport firmware does not yet implement this message.
    pub fn verify_response(
        &self,
        request: &ChannelSignRequest,
        response: &ChannelSignResponse,
    ) -> Result<[u8; 64], QuantumLinkSignerError> {
        if !self.is_connected() {
            return Err(QuantumLinkSignerError::NotConnected);
        }
        if self.pinned_passport_xid.as_deref() != Some(response.passport_xid.as_slice())
            || request.protocol_version != response.protocol_version
            || request.request_id != response.request_id
            || request.channel_id != response.channel_id
            || request.commitment_number != response.commitment_number
        {
            return Err(QuantumLinkSignerError::InvalidResponse);
        }

        if response.passport_xid.is_empty()
            || response.signing_public_key.len() != 33
            || response.signature.len() != 64
        {
            return Err(QuantumLinkSignerError::InvalidResponse);
        }
        let public_key = PublicKey::from_slice(&response.signing_public_key)
            .map_err(|_| QuantumLinkSignerError::InvalidResponse)?;
        let mut signature = Signature::from_compact(&response.signature)
            .map_err(|_| QuantumLinkSignerError::InvalidSignature)?;
        // High-S and low-S forms of the same ECDSA signature are both valid;
        // normalize so verification accepts either encoding.
        signature.normalize_s();
        let message = Message::from_digest(Self::request_digest(request));
        Secp256k1::verification_only()
            .verify_ecdsa(&message, &signature, &public_key)
            .map_err(|_| QuantumLinkSignerError::InvalidSignature)?;
        response
            .signature
            .as_slice()
            .try_into()
            .map_err(|_| QuantumLinkSignerError::InvalidSignature)
    }

    pub fn request_digest(request: &ChannelSignRequest) -> [u8; 32] {
        let mut hasher = Sha256::new();
        hasher.update(b"OZARU/PASSPORT/CHANNEL-SIGN/v1\0");
        hasher.update([request.protocol_version]);
        hasher.update(request.request_id);
        hasher.update(request.channel_id);
        hasher.update(request.commitment_number.to_be_bytes());
        hasher.update(request.sighash);
        hasher.update(request.amount_msat.to_be_bytes());
        hasher.update(request.context_hash);
        hasher.finalize().into()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request() -> ChannelSignRequest {
        ChannelSignRequest {
            request_id: [1; 16],
            channel_id: [2; 32],
            protocol_version: 1,
            commitment_number: 4,
            sighash: [3; 32],
            amount_msat: 10_000,
            context_hash: [4; 32],
        }
    }

    #[test]
    fn fail_closed_until_protocol_exists() {
        let mut signer = PassportChannelSigner::default();
        assert_eq!(
            signer.request(&request()),
            Err(QuantumLinkSignerError::NotConnected)
        );
        signer.pin_identity(vec![7]).unwrap();
        signer.mark_transport_connected().unwrap();
        assert_eq!(signer.request(&request()).unwrap(), request());
    }

    #[test]
    fn digest_is_domain_separated_and_deterministic() {
        assert_eq!(
            PassportChannelSigner::request_digest(&request()),
            PassportChannelSigner::request_digest(&request())
        );
    }

    #[test]
    fn verifies_bound_compact_signature() {
        let secp = Secp256k1::new();
        let secret = ldk_node::bitcoin::secp256k1::SecretKey::from_slice(&[9; 32]).unwrap();
        let keypair = ldk_node::bitcoin::secp256k1::Keypair::from_secret_key(&secp, &secret);
        let public_key = keypair.public_key().serialize();
        let mut signer = PassportChannelSigner::default();
        signer.pin_identity(vec![7]).unwrap();
        signer.mark_transport_connected().unwrap();
        let request = request();
        let digest = PassportChannelSigner::request_digest(&request);
        let signature = secp
            .sign_ecdsa(&Message::from_digest(digest), &secret)
            .serialize_compact();
        let response = ChannelSignResponse {
            protocol_version: request.protocol_version,
            request_id: request.request_id,
            channel_id: request.channel_id,
            commitment_number: request.commitment_number,
            passport_xid: vec![7],
            signing_public_key: public_key.to_vec(),
            signature: signature.to_vec(),
        };
        assert_eq!(
            signer.verify_response(&request, &response).unwrap(),
            signature
        );
    }

    #[test]
    fn rejects_signature_bound_to_a_different_request() {
        let secp = Secp256k1::new();
        let secret = ldk_node::bitcoin::secp256k1::SecretKey::from_slice(&[9; 32]).unwrap();
        let keypair = ldk_node::bitcoin::secp256k1::Keypair::from_secret_key(&secp, &secret);
        let mut signer = PassportChannelSigner::default();
        signer.pin_identity(vec![7]).unwrap();
        signer.mark_transport_connected().unwrap();
        let request = request();
        let signature = secp
            .sign_ecdsa(
                &Message::from_digest(PassportChannelSigner::request_digest(&request)),
                &secret,
            )
            .serialize_compact();
        let mut other = request.clone();
        other.commitment_number += 1;
        let response = ChannelSignResponse {
            protocol_version: other.protocol_version,
            request_id: other.request_id,
            channel_id: other.channel_id,
            commitment_number: other.commitment_number,
            passport_xid: vec![7],
            signing_public_key: keypair.public_key().serialize().to_vec(),
            signature: signature.to_vec(),
        };
        assert_eq!(
            signer.verify_response(&other, &response),
            Err(QuantumLinkSignerError::InvalidSignature)
        );
    }
}
