use chacha20poly1305::{
    aead::{Aead, KeyInit},
    ChaCha20Poly1305, Key, Nonce,
};
use pgp::composed::{
    ArmorOptions, Deserializable, KeyType, SecretKeyParamsBuilder, SignedPublicKey, SignedSecretKey,
};
use pgp::crypto::hash::HashAlgorithm;
use pgp::types::{KeyDetails, Password};
use rand::{rngs::OsRng, RngCore};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::PathBuf;
use thiserror::Error;

#[derive(Debug)]
pub struct PgpIdentity {
    pub fingerprint: String,
    pub public_key_armored: String,
    secret_key_armored: String,
    path: Option<PathBuf>,
    encryption_key: String,
}

#[derive(Debug, Error)]
pub enum PgpIdentityError {
    #[error("identity storage error: {0}")]
    Io(#[from] io::Error),
    #[error("identity serialization error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("PGP error: {0}")]
    Pgp(String),
    #[error("identity file does not contain a secret key")]
    MissingSecret,
    #[error("OZARU_ROBOSATS_IDENTITY_KEY is required to protect the PGP secret")]
    MissingEncryptionKey,
    #[error("encrypted PGP secret cannot be decrypted")]
    Decryption,
}

#[derive(Debug, Serialize, Deserialize)]
struct StoredIdentity {
    fingerprint: String,
    public_key_armored: String,
    /// Hex-encoded 12-byte nonce followed by ciphertext.
    encrypted_secret_key: String,
}

impl PgpIdentity {
    pub fn open_or_generate(
        path: impl Into<PathBuf>,
        user_id: &str,
        encryption_key: Option<&str>,
    ) -> Result<Self, PgpIdentityError> {
        let encryption_key = encryption_key
            .filter(|key| !key.is_empty())
            .ok_or(PgpIdentityError::MissingEncryptionKey)?;
        let path = path.into();
        if path.exists() {
            let stored: StoredIdentity = serde_json::from_slice(&fs::read(&path)?)?;
            let secret_key_armored = decrypt_secret(&stored.encrypted_secret_key, encryption_key)?;
            return Ok(Self {
                fingerprint: stored.fingerprint,
                public_key_armored: stored.public_key_armored,
                secret_key_armored,
                path: Some(path),
                encryption_key: encryption_key.to_owned(),
            });
        }

        let params = SecretKeyParamsBuilder::default()
            .key_type(KeyType::Ed25519)
            .primary_user_id(user_id.to_owned())
            .can_sign(true)
            .build()
            .map_err(|error| PgpIdentityError::Pgp(error.to_string()))?;
        let secret = params
            .generate(OsRng)
            .map_err(|error| PgpIdentityError::Pgp(error.to_string()))?;
        let public: SignedPublicKey = secret.clone().into();
        let secret_armored = secret
            .to_armored_string(ArmorOptions::default())
            .map_err(|error| PgpIdentityError::Pgp(error.to_string()))?;
        let public_armored = public
            .to_armored_string(ArmorOptions::default())
            .map_err(|error| PgpIdentityError::Pgp(error.to_string()))?;
        let fingerprint = public.fingerprint().to_string();
        let identity = Self {
            fingerprint,
            public_key_armored: public_armored,
            secret_key_armored: secret_armored,
            path: Some(path),
            encryption_key: encryption_key.to_owned(),
        };
        identity.save()?;
        Ok(identity)
    }

    pub fn sign_detached(&self, payload: &[u8]) -> Result<String, PgpIdentityError> {
        let (secret, _) = SignedSecretKey::from_armor_single(std::io::Cursor::new(
            self.secret_key_armored.as_bytes(),
        ))
        .map_err(|error| PgpIdentityError::Pgp(error.to_string()))?;
        let signature = pgp::composed::DetachedSignature::sign_binary_data(
            OsRng,
            &secret.primary_key,
            &Password::empty(),
            HashAlgorithm::Sha256,
            payload,
        )
        .map_err(|error| PgpIdentityError::Pgp(error.to_string()))?;
        signature
            .to_armored_string(ArmorOptions::default())
            .map_err(|error| PgpIdentityError::Pgp(error.to_string()))
    }

    pub fn public_key(&self) -> &str {
        &self.public_key_armored
    }

    pub fn save(&self) -> Result<(), PgpIdentityError> {
        let path = self
            .path
            .as_ref()
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "identity path missing"))?;
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let stored = StoredIdentity {
            fingerprint: self.fingerprint.clone(),
            public_key_armored: self.public_key_armored.clone(),
            encrypted_secret_key: encrypt_secret(&self.secret_key_armored, &self.encryption_key)?,
        };
        let bytes = serde_json::to_vec_pretty(&stored)?;
        let temp = path.with_extension("tmp");
        let mut file = OpenOptions::new()
            .create(true)
            .truncate(true)
            .write(true)
            .open(&temp)?;
        file.write_all(&bytes)?;
        file.sync_all()?;
        fs::rename(temp, path)?;
        #[cfg(unix)]
        if let Some(parent) = path.parent() {
            std::fs::File::open(parent)?.sync_all()?;
        }
        Ok(())
    }
}

fn derived_key(secret: &str) -> Key {
    let digest = Sha256::digest(secret.as_bytes());
    *Key::from_slice(&digest)
}

fn encrypt_secret(secret: &str, encryption_key: &str) -> Result<String, PgpIdentityError> {
    let cipher = ChaCha20Poly1305::new(&derived_key(encryption_key));
    let mut nonce_bytes = [0u8; 12];
    OsRng.fill_bytes(&mut nonce_bytes);
    let nonce = Nonce::from_slice(&nonce_bytes);
    let ciphertext = cipher
        .encrypt(nonce, secret.as_bytes())
        .map_err(|_| PgpIdentityError::Decryption)?;
    let mut encoded = nonce_bytes.to_vec();
    encoded.extend(ciphertext);
    Ok(hex::encode(encoded))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    #[test]
    fn identity_round_trips_with_encrypted_secret() {
        let dir = std::env::temp_dir().join(format!(
            "ozaru-pgp-{}",
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let path = dir.join("identity.json");
        let identity =
            PgpIdentity::open_or_generate(&path, "OZARU test", Some("test-key")).unwrap();
        let signature = identity.sign_detached(b"challenge").unwrap();
        let contents = fs::read_to_string(&path).unwrap();
        assert!(!contents.contains("BEGIN PGP PRIVATE KEY"));
        assert!(!signature.is_empty());
        let reopened =
            PgpIdentity::open_or_generate(&path, "OZARU test", Some("test-key")).unwrap();
        assert_eq!(identity.fingerprint, reopened.fingerprint);
        assert!(reopened.sign_detached(b"challenge").is_ok());
        assert!(matches!(
            PgpIdentity::open_or_generate(&path, "OZARU test", Some("wrong-key")),
            Err(PgpIdentityError::Decryption)
        ));
        let _ = fs::remove_dir_all(dir);
    }
}

fn decrypt_secret(encoded: &str, encryption_key: &str) -> Result<String, PgpIdentityError> {
    let bytes = hex::decode(encoded).map_err(|_| PgpIdentityError::Decryption)?;
    if bytes.len() < 12 {
        return Err(PgpIdentityError::Decryption);
    }
    let cipher = ChaCha20Poly1305::new(&derived_key(encryption_key));
    let plaintext = cipher
        .decrypt(Nonce::from_slice(&bytes[..12]), &bytes[12..])
        .map_err(|_| PgpIdentityError::Decryption)?;
    String::from_utf8(plaintext).map_err(|_| PgpIdentityError::Decryption)
}
