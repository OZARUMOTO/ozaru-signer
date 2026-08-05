use chacha20poly1305::{
    aead::{Aead, KeyInit},
    ChaCha20Poly1305, Key, Nonce,
};
use ldk_node::{
    bitcoin::hashes::{sha256, Hash},
    lightning_types::payment::{PaymentHash, PaymentPreimage},
    Event, Node,
};
use rand::{rngs::OsRng, RngCore};
use serde::{Deserialize, Serialize};
use sha2::Digest;
use std::{
    collections::BTreeMap,
    fs::{self, OpenOptions},
    io::{self, Write},
    path::PathBuf,
    sync::Arc,
};
use thiserror::Error;
use tokio::sync::{mpsc, oneshot, Mutex};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum LiveHoldStatus {
    InvoiceCreated,
    Claimable,
    Settled,
    Failed,
    Expired,
    RecoveryRequired,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum HoldOperation {
    Settle,
    Fail,
    Expire,
}

#[derive(Debug, Clone, Serialize)]
pub struct LiveHoldInvoice {
    pub payment_hash: String,
    pub amount_msat: u64,
    pub claim_deadline: Option<u32>,
    pub status: LiveHoldStatus,
    pub invoice: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct StoredHoldInvoice {
    payment_hash: String,
    amount_msat: u64,
    claim_deadline: Option<u32>,
    status: LiveHoldStatus,
    invoice: String,
    encrypted_preimage: String,
    pending_operation: Option<HoldOperation>,
}

impl StoredHoldInvoice {
    fn public(&self) -> LiveHoldInvoice {
        LiveHoldInvoice {
            payment_hash: self.payment_hash.clone(),
            amount_msat: self.amount_msat,
            claim_deadline: self.claim_deadline,
            status: self.status,
            invoice: self.invoice.clone(),
        }
    }
}

#[derive(Debug, Error)]
pub enum LiveHoldError {
    #[error("hold invoice runtime is disabled")]
    Disabled,
    #[error("hold invoice persistence key is missing")]
    MissingKey,
    #[error("hold invoice not found")]
    NotFound,
    #[error("hold invoice is already finalized")]
    Finalized,
    #[error("hold invoice requires crash recovery")]
    RecoveryRequired,
    #[error("invalid amount")]
    InvalidAmount,
    #[error("invalid payment hash")]
    InvalidHash,
    #[error("LDK error: {0}")]
    Ldk(String),
    #[error("persistence error: {0}")]
    Persistence(String),
}

#[derive(Debug, Serialize, Deserialize)]
struct StoredHolds {
    version: u32,
    holds: Vec<StoredHoldInvoice>,
}

#[derive(Debug)]
pub struct LiveHoldRuntime {
    path: PathBuf,
    encryption_key: String,
    holds: BTreeMap<String, StoredHoldInvoice>,
    enabled: bool,
}

pub type LiveHoldState = Arc<Mutex<LiveHoldRuntime>>;

#[derive(Debug, Clone, Copy)]
pub enum PaymentEventKind {
    Successful,
    Failed,
    Claimable,
}

#[derive(Debug)]
pub struct PaymentReconciliationRequest {
    pub payment_hash: [u8; 32],
    pub kind: PaymentEventKind,
    pub acknowledged: oneshot::Sender<Result<(), String>>,
}

pub type PaymentReconciliationSender = mpsc::Sender<PaymentReconciliationRequest>;

impl LiveHoldRuntime {
    pub fn open(
        path: impl Into<PathBuf>,
        encryption_key: Option<&str>,
        enabled: bool,
    ) -> Result<Self, LiveHoldError> {
        let path = path.into();
        let key = encryption_key
            .filter(|value| !value.is_empty())
            .ok_or(LiveHoldError::MissingKey)?
            .to_owned();
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(io_string)?;
        }
        let holds = if path.exists() {
            let stored: StoredHolds = serde_json::from_slice(&fs::read(&path).map_err(io_string)?)
                .map_err(|error| LiveHoldError::Persistence(error.to_string()))?;
            if stored.version != 1 {
                return Err(LiveHoldError::Persistence(
                    "unsupported hold store version".into(),
                ));
            }
            stored
                .holds
                .into_iter()
                .map(|hold| (hold.payment_hash.clone(), hold))
                .collect()
        } else {
            BTreeMap::new()
        };
        let runtime = Self {
            path,
            encryption_key: key,
            holds,
            enabled,
        };
        runtime.validate_recovery()?;
        runtime.save()?;
        Ok(runtime)
    }

    pub fn is_enabled(&self) -> bool {
        self.enabled
    }

    pub fn list(&self) -> Vec<LiveHoldInvoice> {
        self.holds.values().map(StoredHoldInvoice::public).collect()
    }

    pub fn get(&self, payment_hash: &str) -> Option<LiveHoldInvoice> {
        self.holds.get(payment_hash).map(StoredHoldInvoice::public)
    }

    pub fn add(
        &mut self,
        preimage: PaymentPreimage,
        amount_msat: u64,
        claim_deadline: Option<u32>,
        invoice: String,
    ) -> Result<LiveHoldInvoice, LiveHoldError> {
        if !self.enabled {
            return Err(LiveHoldError::Disabled);
        }
        if amount_msat == 0 {
            return Err(LiveHoldError::InvalidAmount);
        }
        let hash = PaymentHash(sha256::Hash::hash(&preimage.0).to_byte_array());
        let payment_hash = hex::encode(hash.0);
        if self.holds.contains_key(&payment_hash) {
            return Err(LiveHoldError::InvalidHash);
        }
        let hold = StoredHoldInvoice {
            payment_hash: payment_hash.clone(),
            amount_msat,
            claim_deadline,
            status: LiveHoldStatus::InvoiceCreated,
            invoice,
            encrypted_preimage: encrypt(&preimage.0, &self.encryption_key)?,
            pending_operation: None,
        };
        let public = hold.public();
        self.holds.insert(payment_hash.clone(), hold);
        if let Err(error) = self.save() {
            self.holds.remove(&payment_hash);
            return Err(error);
        }
        Ok(public)
    }

    pub fn mark_claimable(
        &mut self,
        payment_hash: &PaymentHash,
        amount_msat: u64,
        claim_deadline: Option<u32>,
    ) -> Result<(), LiveHoldError> {
        let key = hex::encode(payment_hash.0);
        let previous = self
            .holds
            .get(&key)
            .cloned()
            .ok_or(LiveHoldError::NotFound)?;
        if previous.pending_operation.is_some()
            || matches!(
                previous.status,
                LiveHoldStatus::RecoveryRequired
                    | LiveHoldStatus::Settled
                    | LiveHoldStatus::Failed
                    | LiveHoldStatus::Expired
            )
        {
            return Err(if previous.status == LiveHoldStatus::RecoveryRequired {
                LiveHoldError::RecoveryRequired
            } else {
                LiveHoldError::Finalized
            });
        }
        let hold = self.holds.get_mut(&key).ok_or(LiveHoldError::NotFound)?;
        hold.amount_msat = amount_msat;
        hold.claim_deadline = claim_deadline.or(hold.claim_deadline);
        hold.status = LiveHoldStatus::Claimable;
        if let Err(error) = self.save() {
            self.holds.insert(key, previous);
            return Err(error);
        }
        Ok(())
    }

    pub fn preimage(&self, payment_hash: &PaymentHash) -> Result<PaymentPreimage, LiveHoldError> {
        let hold = self
            .holds
            .get(&hex::encode(payment_hash.0))
            .ok_or(LiveHoldError::NotFound)?;
        let bytes = decrypt(&hold.encrypted_preimage, &self.encryption_key)?;
        Ok(PaymentPreimage(
            bytes.try_into().map_err(|_| LiveHoldError::InvalidHash)?,
        ))
    }

    pub(crate) fn begin_operation(
        &mut self,
        payment_hash: &PaymentHash,
        operation: HoldOperation,
    ) -> Result<(), LiveHoldError> {
        let key = hex::encode(payment_hash.0);
        let previous = self
            .holds
            .get(&key)
            .cloned()
            .ok_or(LiveHoldError::NotFound)?;
        if previous.pending_operation.is_some()
            || matches!(
                previous.status,
                LiveHoldStatus::Settled | LiveHoldStatus::Failed | LiveHoldStatus::Expired
            )
        {
            return Err(LiveHoldError::Finalized);
        }
        let hold = self.holds.get_mut(&key).ok_or(LiveHoldError::NotFound)?;
        hold.pending_operation = Some(operation);
        hold.status = LiveHoldStatus::RecoveryRequired;
        if let Err(error) = self.save() {
            self.holds.insert(key, previous);
            return Err(error);
        }
        Ok(())
    }

    pub fn complete_operation(
        &mut self,
        payment_hash: &PaymentHash,
        status: LiveHoldStatus,
    ) -> Result<(), LiveHoldError> {
        let key = hex::encode(payment_hash.0);
        let previous = self
            .holds
            .get(&key)
            .cloned()
            .ok_or(LiveHoldError::NotFound)?;
        let hold = self.holds.get_mut(&key).ok_or(LiveHoldError::NotFound)?;
        hold.pending_operation = None;
        hold.status = status;
        if let Err(error) = self.save() {
            self.holds.insert(key, previous);
            return Err(error);
        }
        Ok(())
    }

    pub(crate) fn pending(&self) -> Vec<(PaymentHash, HoldOperation)> {
        self.holds
            .values()
            .filter_map(|hold| {
                let operation = hold.pending_operation?;
                let bytes: [u8; 32] = hex::decode(&hold.payment_hash).ok()?.try_into().ok()?;
                Some((PaymentHash(bytes), operation))
            })
            .collect()
    }

    pub fn expired(&self, current_height: u32) -> Vec<PaymentHash> {
        self.holds
            .values()
            .filter(|hold| {
                matches!(
                    hold.status,
                    LiveHoldStatus::Claimable | LiveHoldStatus::InvoiceCreated
                ) && hold
                    .claim_deadline
                    .is_some_and(|deadline| current_height >= deadline)
            })
            .filter_map(|hold| hex::decode(&hold.payment_hash).ok())
            .filter_map(|bytes| bytes.try_into().ok())
            .map(PaymentHash)
            .collect()
    }

    /// Return operations that survived a crash and still need retrying.
    pub fn pending_operations(&self) -> usize {
        self.holds
            .values()
            .filter(|hold| hold.pending_operation.is_some())
            .count()
    }

    fn validate_recovery(&self) -> Result<(), LiveHoldError> {
        for hold in self.holds.values() {
            let bytes = decrypt(&hold.encrypted_preimage, &self.encryption_key)?;
            let preimage: [u8; 32] = bytes
                .try_into()
                .map_err(|_| LiveHoldError::Persistence("preimage length is invalid".into()))?;
            if hex::encode(sha256::Hash::hash(&preimage).to_byte_array()) != hold.payment_hash {
                return Err(LiveHoldError::Persistence(
                    "persisted preimage does not match payment hash".into(),
                ));
            }
        }
        Ok(())
    }

    fn save(&self) -> Result<(), LiveHoldError> {
        let bytes = serde_json::to_vec_pretty(&StoredHolds {
            version: 1,
            holds: self.holds.values().cloned().collect(),
        })
        .map_err(|error| LiveHoldError::Persistence(error.to_string()))?;
        let parent = self
            .path
            .parent()
            .ok_or_else(|| LiveHoldError::Persistence("hold path has no parent".into()))?;
        let file_name = self
            .path
            .file_name()
            .and_then(|name| name.to_str())
            .ok_or_else(|| LiveHoldError::Persistence("hold path has no filename".into()))?;
        let temp = parent.join(format!(
            ".{file_name}.{}.{}.tmp",
            std::process::id(),
            rand::random::<u64>()
        ));
        let mut file = OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&temp)
            .map_err(io_string)?;
        file.write_all(&bytes).map_err(io_string)?;
        file.sync_all().map_err(io_string)?;
        fs::rename(&temp, &self.path).map_err(io_string)?;
        #[cfg(unix)]
        fs::File::open(parent)
            .and_then(|directory| directory.sync_all())
            .map_err(io_string)?;
        Ok(())
    }
}

pub async fn run_event_loop(
    node: Arc<Node>,
    holds: Option<LiveHoldState>,
    reconciler: PaymentReconciliationSender,
) {
    loop {
        let event = node.next_event_async().await;
        let result = match event {
            Event::PaymentClaimable {
                payment_hash,
                claimable_amount_msat,
                claim_deadline,
                ..
            } => {
                let persisted = match holds.as_ref() {
                    Some(holds) => {
                        let mut runtime = holds.lock().await;
                        runtime.mark_claimable(
                            &payment_hash,
                            claimable_amount_msat,
                            claim_deadline,
                        )
                    }
                    None => Err(LiveHoldError::NotFound),
                };
                match persisted {
                    Ok(()) => {
                        // The HTLC is held and the hold state is durably
                        // persisted. Reflect it on any matching RoboSats trade
                        // (bond posted / escrow accepted) before acknowledging.
                        acknowledge_payment_event(
                            &reconciler,
                            payment_hash.0,
                            PaymentEventKind::Claimable,
                        )
                        .await
                    }
                    Err(LiveHoldError::NotFound) => {
                        // NotFound means this node does not own the hold;
                        // fail it back and acknowledge the event.
                        if let Err(error) = node.bolt11_payment().fail_for_hash(payment_hash) {
                            tracing::error!(
                                "could not fail unknown claimable {payment_hash:?}: {error:?}"
                            );
                            Err(format!("could not fail unknown claimable: {error:?}"))
                        } else {
                            Ok(())
                        }
                    }
                    Err(error) => {
                        tracing::error!(
                            "could not persist claimable hold {payment_hash:?}: {error}"
                        );
                        let fail_result = node.bolt11_payment().fail_for_hash(payment_hash);
                        if let Err(fail_error) = fail_result {
                            tracing::error!(
                                "could not fail unpersisted claimable {payment_hash:?}: {fail_error:?}"
                            );
                            Err(format!("could not fail claimable: {fail_error:?}"))
                        } else {
                            // A store/filesystem error is different: stop
                            // before acknowledging so LDK can redeliver it.
                            Err(error.to_string())
                        }
                    }
                }
            }
            Event::PaymentSuccessful { payment_hash, .. } => {
                acknowledge_payment_event(&reconciler, payment_hash.0, PaymentEventKind::Successful)
                    .await
            }
            Event::PaymentFailed {
                payment_hash: Some(payment_hash),
                ..
            } => {
                acknowledge_payment_event(&reconciler, payment_hash.0, PaymentEventKind::Failed)
                    .await
            }
            _ => Ok(()),
        };
        if let Err(error) = result {
            tracing::error!("LDK event was not durably reconciled: {error}");
            // Stop consuming events. On process restart LDK will redeliver the
            // unacknowledged event, avoiding an acknowledged-but-unpersisted
            // trade transition.
            return;
        }
        if let Err(error) = node.event_handled() {
            tracing::error!("LDK event acknowledgement failed: {error:?}");
            return;
        }
    }
}

async fn acknowledge_payment_event(
    reconciler: &PaymentReconciliationSender,
    payment_hash: [u8; 32],
    kind: PaymentEventKind,
) -> Result<(), String> {
    let (acknowledged, result) = oneshot::channel();
    reconciler
        .send(PaymentReconciliationRequest {
            payment_hash,
            kind,
            acknowledged,
        })
        .await
        .map_err(|_| "payment reconciler stopped".to_string())?;
    result
        .await
        .map_err(|_| "payment reconciler dropped acknowledgement".to_string())?
}

pub async fn run_expiry_loop(node: Arc<Node>, holds: LiveHoldState) {
    loop {
        tokio::time::sleep(std::time::Duration::from_secs(15)).await;
        let height = node.status().current_best_block.height;
        let expired = holds.lock().await.expired(height);
        for payment_hash in expired {
            let intent = holds
                .lock()
                .await
                .begin_operation(&payment_hash, HoldOperation::Expire);
            if let Err(error) = intent {
                tracing::debug!("hold expiry already being handled {payment_hash:?}: {error}");
                continue;
            }
            if let Err(error) = node.bolt11_payment().fail_for_hash(payment_hash) {
                tracing::warn!("hold expiry failure for {payment_hash:?}: {error:?}");
                // Leave RecoveryRequired + pending_operation intact so the
                // startup recovery pass can retry instead of losing the hold.
            } else if let Err(error) = holds
                .lock()
                .await
                .complete_operation(&payment_hash, LiveHoldStatus::Expired)
            {
                tracing::error!("could not persist hold expiry {payment_hash:?}: {error}");
            }
        }
    }
}
pub async fn recover_pending(node: Arc<Node>, holds: LiveHoldState) {
    let pending = holds.lock().await.pending();
    for (payment_hash, operation) in pending {
        let result = match operation {
            HoldOperation::Settle => {
                let runtime = holds.lock().await;
                let amount = runtime
                    .holds
                    .get(&hex::encode(payment_hash.0))
                    .map(|hold| hold.amount_msat);
                if let (Some(amount), Ok(preimage)) = (amount, runtime.preimage(&payment_hash)) {
                    match node
                        .bolt11_payment()
                        .claim_for_hash(payment_hash, amount, preimage)
                    {
                        Ok(()) => Ok(LiveHoldStatus::Settled),
                        Err(error) => {
                            tracing::error!("pending hold settlement failed: {error:?}");
                            continue;
                        }
                    }
                } else {
                    tracing::error!("pending hold settlement has no recoverable preimage");
                    continue;
                }
            }
            HoldOperation::Fail | HoldOperation::Expire => {
                node.bolt11_payment().fail_for_hash(payment_hash).map(|_| {
                    if matches!(operation, HoldOperation::Expire) {
                        LiveHoldStatus::Expired
                    } else {
                        LiveHoldStatus::Failed
                    }
                })
            }
        };
        if let Ok(status) = result {
            let _ = holds.lock().await.complete_operation(&payment_hash, status);
        }
    }
}

/// Retry crash-pending operations while the node is running. A failed RPC or
/// transient channel state must not leave a hold permanently stuck until the
/// next process restart.
pub async fn run_recovery_loop(node: Arc<Node>, holds: LiveHoldState) {
    loop {
        recover_pending(node.clone(), holds.clone()).await;
        tokio::time::sleep(std::time::Duration::from_secs(15)).await;
    }
}

pub async fn settle(
    node: &Node,
    holds: &LiveHoldState,
    payment_hash: PaymentHash,
) -> Result<(), LiveHoldError> {
    let (amount, preimage) = {
        let mut runtime = holds.lock().await;
        let key = hex::encode(payment_hash.0);
        let hold = runtime.holds.get(&key).ok_or(LiveHoldError::NotFound)?;
        if hold.status == LiveHoldStatus::RecoveryRequired {
            return Err(LiveHoldError::RecoveryRequired);
        }
        let amount = hold.amount_msat;
        let preimage = runtime.preimage(&payment_hash)?;
        runtime.begin_operation(&payment_hash, HoldOperation::Settle)?;
        (amount, preimage)
    };
    match node
        .bolt11_payment()
        .claim_for_hash(payment_hash, amount, preimage)
    {
        Ok(()) => holds
            .lock()
            .await
            .complete_operation(&payment_hash, LiveHoldStatus::Settled),
        Err(error) => Err(LiveHoldError::Ldk(format!("{error:?}"))),
    }
}

pub async fn cancel(
    node: &Node,
    holds: &LiveHoldState,
    payment_hash: PaymentHash,
) -> Result<(), LiveHoldError> {
    {
        let mut runtime = holds.lock().await;
        if runtime.get(&hex::encode(payment_hash.0)).is_none() {
            return Err(LiveHoldError::NotFound);
        }
        runtime.begin_operation(&payment_hash, HoldOperation::Fail)?;
    }
    match node.bolt11_payment().fail_for_hash(payment_hash) {
        Ok(()) => holds
            .lock()
            .await
            .complete_operation(&payment_hash, LiveHoldStatus::Failed),
        Err(error) => Err(LiveHoldError::Ldk(format!("{error:?}"))),
    }
}

fn key_from_secret(secret: &str) -> Key {
    *Key::from_slice(&sha2::Sha256::digest(secret.as_bytes()))
}
fn encrypt(bytes: &[u8; 32], secret: &str) -> Result<String, LiveHoldError> {
    let cipher = ChaCha20Poly1305::new(&key_from_secret(secret));
    let mut nonce_bytes = [0u8; 12];
    OsRng.fill_bytes(&mut nonce_bytes);
    let ciphertext = cipher
        .encrypt(Nonce::from_slice(&nonce_bytes), bytes.as_ref())
        .map_err(|_| LiveHoldError::Persistence("preimage encryption failed".into()))?;
    let mut output = nonce_bytes.to_vec();
    output.extend(ciphertext);
    Ok(hex::encode(output))
}
fn decrypt(encoded: &str, secret: &str) -> Result<Vec<u8>, LiveHoldError> {
    let bytes = hex::decode(encoded)
        .map_err(|_| LiveHoldError::Persistence("invalid encrypted preimage".into()))?;
    if bytes.len() < 12 {
        return Err(LiveHoldError::Persistence(
            "encrypted preimage is truncated".into(),
        ));
    }
    ChaCha20Poly1305::new(&key_from_secret(secret))
        .decrypt(Nonce::from_slice(&bytes[..12]), &bytes[12..])
        .map_err(|_| LiveHoldError::Persistence("preimage decryption failed".into()))
}
fn io_string(error: io::Error) -> LiveHoldError {
    LiveHoldError::Persistence(error.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn path(name: &str) -> PathBuf {
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        std::env::temp_dir().join(format!(
            "ozaru-live-hold-{name}-{}-{nonce}",
            std::process::id()
        ))
    }

    #[test]
    fn encrypted_hold_survives_restart_and_exposes_pending_count() {
        let path = path("restart");
        let preimage = PaymentPreimage([9; 32]);
        let hash = PaymentHash(sha256::Hash::hash(&preimage.0).to_byte_array());
        let mut runtime = LiveHoldRuntime::open(&path, Some("secret"), true).unwrap();
        runtime
            .add(preimage, 2_000, Some(100), "invoice".into())
            .unwrap();
        runtime.mark_claimable(&hash, 2_000, Some(100)).unwrap();
        runtime
            .begin_operation(&hash, HoldOperation::Settle)
            .unwrap();
        assert_eq!(runtime.pending_operations(), 1);
        drop(runtime);

        let reopened = LiveHoldRuntime::open(&path, Some("secret"), true).unwrap();
        assert_eq!(reopened.pending_operations(), 1);
        assert_eq!(reopened.preimage(&hash).unwrap(), preimage);
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn expiry_is_inclusive_at_the_claim_deadline() {
        let path = path("expiry");
        let preimage = PaymentPreimage([8; 32]);
        let hash = PaymentHash(sha256::Hash::hash(&preimage.0).to_byte_array());
        let mut runtime = LiveHoldRuntime::open(&path, Some("secret"), true).unwrap();
        runtime
            .add(preimage, 1_000, Some(42), "invoice".into())
            .unwrap();
        runtime.mark_claimable(&hash, 1_000, Some(42)).unwrap();
        assert!(runtime.expired(41).is_empty());
        assert_eq!(runtime.expired(42), vec![hash]);
        let _ = std::fs::remove_file(path);
    }
}
