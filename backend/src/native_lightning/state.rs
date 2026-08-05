use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

/// Lifecycle of a RoboSats-compatible hold invoice.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum HoldInvoiceStatus {
    Accepted,
    Settled,
    Canceled,
}

/// Metadata tracked for a hold invoice.
///
/// The preimage is intentionally absent. The real preimage/HTLC secret must
/// remain in the LDK payment machinery, not in this application metadata file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HoldInvoice {
    pub payment_hash: [u8; 32],
    pub amount_msat: u64,
    pub status: HoldInvoiceStatus,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct PersistedHoldInvoices {
    version: u32,
    invoices: Vec<HoldInvoice>,
}

/// Crash-safe metadata store for hold-invoice lifecycle state.
///
/// Writes go to a same-directory temporary file, call `sync_all`, atomically
/// rename into place, and fsync the parent directory on Unix. This protects
/// the metadata from partial JSON writes during a power loss. It does not by
/// itself make HTLC settlement safe; LDK event persistence remains required.
#[derive(Debug, Clone)]
pub struct HoldInvoiceBook {
    invoices: BTreeMap<[u8; 32], HoldInvoice>,
    path: Option<PathBuf>,
}

impl Default for HoldInvoiceBook {
    fn default() -> Self {
        Self {
            invoices: BTreeMap::new(),
            path: None,
        }
    }
}

impl HoldInvoiceBook {
    pub fn open(path: impl Into<PathBuf>) -> io::Result<Self> {
        let path = path.into();
        let parent = path.parent().ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "hold-invoice path has no parent",
            )
        })?;
        fs::create_dir_all(parent)?;

        if !path.exists() {
            let book = Self {
                invoices: BTreeMap::new(),
                path: Some(path),
            };
            book.save()?;
            return Ok(book);
        }

        let bytes = fs::read(&path)?;
        let persisted: PersistedHoldInvoices = serde_json::from_slice(&bytes).map_err(|error| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!("invalid hold-invoice metadata: {error}"),
            )
        })?;
        if persisted.version != 1 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!(
                    "unsupported hold-invoice metadata version {}",
                    persisted.version
                ),
            ));
        }

        let invoices = persisted
            .invoices
            .into_iter()
            .map(|invoice| (invoice.payment_hash, invoice))
            .collect();
        Ok(Self {
            invoices,
            path: Some(path),
        })
    }

    pub fn len(&self) -> usize {
        self.invoices.len()
    }

    pub fn is_empty(&self) -> bool {
        self.invoices.is_empty()
    }

    pub fn get(&self, payment_hash: &[u8; 32]) -> Option<&HoldInvoice> {
        self.invoices.get(payment_hash)
    }

    pub fn accept(
        &mut self,
        payment_hash: [u8; 32],
        amount_msat: u64,
    ) -> Result<(), HoldInvoiceError> {
        if amount_msat == 0 {
            return Err(HoldInvoiceError::ZeroAmount);
        }
        if self.invoices.contains_key(&payment_hash) {
            return Err(HoldInvoiceError::AlreadyExists);
        }
        let invoice = HoldInvoice {
            payment_hash,
            amount_msat,
            status: HoldInvoiceStatus::Accepted,
        };
        self.invoices.insert(payment_hash, invoice);
        if let Err(error) = self.save() {
            self.reload_after_failed_commit();
            return Err(HoldInvoiceError::Persistence(error.to_string()));
        }
        Ok(())
    }

    pub fn settle(&mut self, payment_hash: &[u8; 32]) -> Result<(), HoldInvoiceError> {
        let previous = self
            .invoices
            .get(payment_hash)
            .ok_or(HoldInvoiceError::NotFound)?
            .status;
        if previous != HoldInvoiceStatus::Accepted {
            return Err(HoldInvoiceError::AlreadyFinalized);
        }
        self.invoices
            .get_mut(payment_hash)
            .expect("invoice checked above")
            .status = HoldInvoiceStatus::Settled;
        if let Err(error) = self.save() {
            self.reload_after_failed_commit();
            return Err(HoldInvoiceError::Persistence(error.to_string()));
        }
        Ok(())
    }

    pub fn cancel(&mut self, payment_hash: &[u8; 32]) -> Result<(), HoldInvoiceError> {
        let previous = self
            .invoices
            .get(payment_hash)
            .ok_or(HoldInvoiceError::NotFound)?
            .status;
        if previous != HoldInvoiceStatus::Accepted {
            return Err(HoldInvoiceError::AlreadyFinalized);
        }
        self.invoices
            .get_mut(payment_hash)
            .expect("invoice checked above")
            .status = HoldInvoiceStatus::Canceled;
        if let Err(error) = self.save() {
            self.reload_after_failed_commit();
            return Err(HoldInvoiceError::Persistence(error.to_string()));
        }
        Ok(())
    }

    fn reload_after_failed_commit(&mut self) {
        let Some(path) = &self.path else {
            return;
        };
        let Ok(bytes) = fs::read(path) else {
            return;
        };
        let Ok(persisted) = serde_json::from_slice::<PersistedHoldInvoices>(&bytes) else {
            return;
        };
        if persisted.version != 1 {
            return;
        }
        self.invoices = persisted
            .invoices
            .into_iter()
            .map(|invoice| (invoice.payment_hash, invoice))
            .collect();
    }

    fn save(&self) -> io::Result<()> {
        let Some(path) = &self.path else {
            return Ok(());
        };
        let parent = path.parent().ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "hold-invoice path has no parent",
            )
        })?;
        fs::create_dir_all(parent)?;

        let persisted = PersistedHoldInvoices {
            version: 1,
            invoices: self.invoices.values().cloned().collect(),
        };
        let bytes = serde_json::to_vec_pretty(&persisted).map_err(|error| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!("serialize hold-invoice metadata: {error}"),
            )
        })?;

        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let temp_path = parent.join(format!(".hold-invoices.{nonce}.tmp"));
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temp_path)?;
        let result = (|| {
            file.write_all(&bytes)?;
            file.sync_all()?;
            fs::rename(&temp_path, path)?;
            sync_directory(parent)
        })();
        if result.is_err() {
            let _ = fs::remove_file(&temp_path);
        }
        result
    }
}

fn sync_directory(path: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        File::open(path)?.sync_all()?;
    }
    Ok(())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HoldInvoiceError {
    ZeroAmount,
    AlreadyExists,
    NotFound,
    AlreadyFinalized,
    Persistence(String),
}

/// Public status returned by the API and dashboard.
#[derive(Debug, Clone, Serialize)]
pub struct NativeLightningStatus {
    pub backend: String,
    pub network: String,
    pub data_dir: String,
    pub enabled: bool,
    pub operational: bool,
    pub reason: String,
    pub hold_invoices: usize,
    pub persistence_healthy: bool,
    pub runtime_ready: bool,
    pub standard_bolt11: bool,
    pub hold_invoices_supported: bool,
    pub passport_channel_signer: bool,
    pub robosats_ready: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hash(value: u8) -> [u8; 32] {
        [value; 32]
    }

    #[test]
    fn hold_invoice_can_only_finalize_once() {
        let mut book = HoldInvoiceBook::default();
        book.accept(hash(1), 21_000).unwrap();
        assert_eq!(
            book.get(&hash(1)).unwrap().status,
            HoldInvoiceStatus::Accepted
        );
        book.settle(&hash(1)).unwrap();
        assert_eq!(
            book.get(&hash(1)).unwrap().status,
            HoldInvoiceStatus::Settled
        );
        assert_eq!(
            book.cancel(&hash(1)),
            Err(HoldInvoiceError::AlreadyFinalized)
        );
    }

    #[test]
    fn duplicate_and_zero_amount_invoices_are_rejected() {
        let mut book = HoldInvoiceBook::default();
        assert_eq!(book.accept(hash(2), 0), Err(HoldInvoiceError::ZeroAmount));
        book.accept(hash(2), 1).unwrap();
        assert_eq!(
            book.accept(hash(2), 1),
            Err(HoldInvoiceError::AlreadyExists)
        );
    }

    #[test]
    fn cancellation_is_terminal() {
        let mut book = HoldInvoiceBook::default();
        book.accept(hash(3), 100).unwrap();
        book.cancel(&hash(3)).unwrap();
        assert_eq!(
            book.get(&hash(3)).unwrap().status,
            HoldInvoiceStatus::Canceled
        );
        assert_eq!(
            book.settle(&hash(3)),
            Err(HoldInvoiceError::AlreadyFinalized)
        );
    }

    #[test]
    fn metadata_recovers_after_reopen_without_a_preimage() {
        let directory = std::env::temp_dir().join(format!(
            "ozaru-hold-test-{}",
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let path = directory.join("hold-invoices.json");
        let mut book = HoldInvoiceBook::open(&path).unwrap();
        book.accept(hash(4), 42_000).unwrap();
        drop(book);

        let reopened = HoldInvoiceBook::open(&path).unwrap();
        assert_eq!(reopened.get(&hash(4)).unwrap().amount_msat, 42_000);
        assert_eq!(
            reopened.get(&hash(4)).unwrap().status,
            HoldInvoiceStatus::Accepted
        );
        let contents = fs::read_to_string(&path).unwrap();
        assert!(!contents.contains("preimage"));
        let _ = fs::remove_dir_all(directory);
    }

    #[test]
    fn corrupt_metadata_is_rejected() {
        let directory = std::env::temp_dir().join(format!(
            "ozaru-hold-corrupt-{}",
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&directory).unwrap();
        let path = directory.join("hold-invoices.json");
        fs::write(&path, b"not-json").unwrap();
        let error = HoldInvoiceBook::open(&path).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
        let _ = fs::remove_dir_all(directory);
    }
}
