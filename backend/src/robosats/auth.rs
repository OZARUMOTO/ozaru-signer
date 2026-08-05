use chacha20poly1305::{
    aead::{Aead, KeyInit},
    ChaCha20Poly1305, Key, Nonce,
};
use rand::{rngs::OsRng, RngCore};
use sha2::{Digest, Sha256};
use std::{fs, io, path::PathBuf};
use thiserror::Error;

const ALPHABET: &[u8; 91] =
    b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789!#$%&()*+,./:;<=>?@[]^_`{|}~\"";

#[derive(Debug, Error)]
pub enum RobotAuthError {
    #[error("robot token storage error: {0}")]
    Io(#[from] io::Error),
    #[error("robot token encryption failed")]
    Crypto,
    #[error("robot token is unavailable")]
    Missing,
}

#[derive(Debug, Clone)]
pub struct RobotAuth {
    token: String,
    path: PathBuf,
    encryption_key: String,
}

impl RobotAuth {
    pub fn open_or_generate(
        path: impl Into<PathBuf>,
        encryption_key: Option<&str>,
    ) -> Result<Self, RobotAuthError> {
        let encryption_key = encryption_key
            .filter(|value| !value.is_empty())
            .ok_or(RobotAuthError::Missing)?
            .to_owned();
        let path = path.into();
        let token = if path.exists() {
            decrypt(&fs::read_to_string(&path)?, &encryption_key)?
        } else {
            let mut bytes = [0u8; 32];
            OsRng.fill_bytes(&mut bytes);
            let token = hex::encode(bytes);
            let auth = Self {
                token: token.clone(),
                path: path.clone(),
                encryption_key: encryption_key.clone(),
            };
            auth.save()?;
            token
        };
        Ok(Self {
            token,
            path,
            encryption_key,
        })
    }

    pub fn token_sha256_base91(&self) -> String {
        let digest = Sha256::digest(self.token.as_bytes());
        base91_encode(&digest)
    }

    pub fn authorization_header(&self) -> String {
        format!("Token {}", self.token_sha256_base91())
    }

    pub fn token_fingerprint(&self) -> String {
        hex::encode(Sha256::digest(self.token.as_bytes()))
    }

    fn save(&self) -> Result<(), RobotAuthError> {
        if let Some(parent) = self.path.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::write(&self.path, encrypt(&self.token, &self.encryption_key)?)?;
        Ok(())
    }
}

fn key(secret: &str) -> Key {
    *Key::from_slice(&Sha256::digest(secret.as_bytes()))
}

fn encrypt(value: &str, secret: &str) -> Result<String, RobotAuthError> {
    let cipher = ChaCha20Poly1305::new(&key(secret));
    let mut nonce = [0u8; 12];
    OsRng.fill_bytes(&mut nonce);
    let mut bytes = nonce.to_vec();
    bytes.extend(
        cipher
            .encrypt(Nonce::from_slice(&nonce), value.as_bytes())
            .map_err(|_| RobotAuthError::Crypto)?,
    );
    Ok(hex::encode(bytes))
}

fn decrypt(value: &str, secret: &str) -> Result<String, RobotAuthError> {
    let bytes = hex::decode(value).map_err(|_| RobotAuthError::Crypto)?;
    if bytes.len() < 12 {
        return Err(RobotAuthError::Crypto);
    }
    let plaintext = ChaCha20Poly1305::new(&key(secret))
        .decrypt(Nonce::from_slice(&bytes[..12]), &bytes[12..])
        .map_err(|_| RobotAuthError::Crypto)?;
    String::from_utf8(plaintext).map_err(|_| RobotAuthError::Crypto)
}

fn base91_encode(bytes: &[u8]) -> String {
    let mut output = String::new();
    let mut accumulator = 0u32;
    let mut bits = 0u32;
    for byte in bytes {
        accumulator |= (*byte as u32) << bits;
        bits += 8;
        if bits > 13 {
            let mut value = accumulator & 8191;
            if value > 88 {
                accumulator >>= 13;
                bits -= 13;
            } else {
                value = accumulator & 16383;
                accumulator >>= 14;
                bits -= 14;
            }
            output.push(ALPHABET[(value % 91) as usize] as char);
            output.push(ALPHABET[(value / 91) as usize] as char);
        }
    }
    if bits > 0 {
        output.push(ALPHABET[(accumulator % 91) as usize] as char);
        if bits > 7 || accumulator > 90 {
            output.push(ALPHABET[(accumulator / 91) as usize] as char);
        }
    }
    output
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn auth_round_trips_and_is_base91() {
        let path = std::env::temp_dir().join(format!("ozaru-robot-auth-{}", std::process::id()));
        let auth = RobotAuth::open_or_generate(&path, Some("secret")).unwrap();
        let header = auth.authorization_header();
        assert!(header.starts_with("Token "));
        assert!(header[6..].bytes().all(|byte| ALPHABET.contains(&byte)));
        let reopened = RobotAuth::open_or_generate(&path, Some("secret")).unwrap();
        assert_eq!(auth.token_fingerprint(), reopened.token_fingerprint());
        assert!(matches!(
            RobotAuth::open_or_generate(&path, Some("wrong")),
            Err(RobotAuthError::Crypto)
        ));
        let _ = fs::remove_file(path);
    }
}
