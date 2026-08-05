use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};
use thiserror::Error;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum EscrowState {
    Draft,
    OrderCreated,
    OrderTaken,
    BondPending,
    BondPosted,
    HoldInvoicePending,
    HoldInvoiceAccepted,
    PaymentPending,
    Settled,
    Canceled,
    Expired,
}

impl EscrowState {
    fn can_transition_to(self, next: Self) -> bool {
        matches!(
            (self, next),
            (Self::Draft, Self::OrderCreated)
                | (Self::OrderCreated, Self::OrderTaken)
                | (Self::OrderTaken, Self::BondPending)
                | (Self::BondPending, Self::BondPosted)
                | (Self::BondPosted, Self::HoldInvoicePending)
                | (Self::HoldInvoicePending, Self::HoldInvoiceAccepted)
                | (Self::HoldInvoiceAccepted, Self::PaymentPending)
                | (Self::PaymentPending, Self::Settled)
                | (Self::OrderCreated, Self::Canceled)
                | (Self::OrderTaken, Self::Canceled)
                | (Self::BondPending, Self::Canceled)
                | (Self::BondPosted, Self::Canceled)
                | (Self::HoldInvoicePending, Self::Canceled)
                | (Self::HoldInvoiceAccepted, Self::Canceled)
                | (Self::PaymentPending, Self::Canceled)
                | (Self::OrderCreated, Self::Expired)
                | (Self::OrderTaken, Self::Expired)
                | (Self::BondPending, Self::Expired)
                | (Self::BondPosted, Self::Expired)
                | (Self::HoldInvoicePending, Self::Expired)
                | (Self::HoldInvoiceAccepted, Self::Expired)
                | (Self::PaymentPending, Self::Expired)
        )
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RoboSatsTrade {
    pub trade_id: String,
    pub order_id: Option<String>,
    pub state: EscrowState,
    pub amount_sats: u64,
    pub coordinator_url: String,
    pub bond_invoice: Option<String>,
    pub hold_invoice: Option<String>,
    #[serde(default)]
    pub payment_hash: Option<String>,
    #[serde(default)]
    pub payment_kind: Option<String>,
    #[serde(default)]
    pub bond_payment_hash: Option<String>,
    #[serde(default)]
    pub escrow_payment_hash: Option<String>,
    pub bond_payment_status: Option<String>,
    pub escrow_payment_status: Option<String>,
}

#[derive(Debug, Error)]
pub enum TradeStoreError {
    #[error("trade storage error: {0}")]
    Io(#[from] io::Error),
    #[error("trade serialization error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("invalid trade transition from {from:?} to {to:?}")]
    InvalidTransition { from: EscrowState, to: EscrowState },
    #[error("trade not found")]
    NotFound,
    #[error("trade already exists")]
    AlreadyExists,
}

#[derive(Debug, Clone)]
pub struct TradeStore {
    path: PathBuf,
    trades: BTreeMap<String, RoboSatsTrade>,
}

#[derive(Debug, Serialize, Deserialize)]
struct StoredTrades {
    version: u32,
    trades: Vec<RoboSatsTrade>,
}

impl TradeStore {
    pub fn open(path: impl Into<PathBuf>) -> Result<Self, TradeStoreError> {
        let path = path.into();
        if !path.exists() {
            let store = Self {
                path,
                trades: BTreeMap::new(),
            };
            store.save()?;
            return Ok(store);
        }
        let stored: StoredTrades = serde_json::from_slice(&fs::read(&path)?)?;
        if stored.version != 1 {
            return Err(TradeStoreError::Json(serde_json::Error::io(
                io::Error::new(
                    io::ErrorKind::InvalidData,
                    "unsupported trade store version",
                ),
            )));
        }
        Ok(Self {
            path,
            trades: stored
                .trades
                .into_iter()
                .map(|trade| (trade.trade_id.clone(), trade))
                .collect(),
        })
    }

    pub fn insert(&mut self, trade: RoboSatsTrade) -> Result<(), TradeStoreError> {
        if self.trades.contains_key(&trade.trade_id) {
            return Err(TradeStoreError::AlreadyExists);
        }
        let previous = self.trades.clone();
        self.trades.insert(trade.trade_id.clone(), trade);
        if let Err(error) = self.save() {
            self.trades = previous;
            return Err(error);
        }
        Ok(())
    }

    pub fn get(&self, trade_id: &str) -> Option<&RoboSatsTrade> {
        self.trades.get(trade_id)
    }

    pub fn transition(&mut self, trade_id: &str, next: EscrowState) -> Result<(), TradeStoreError> {
        let trade = self
            .trades
            .get_mut(trade_id)
            .ok_or(TradeStoreError::NotFound)?;
        if !trade.state.can_transition_to(next) {
            return Err(TradeStoreError::InvalidTransition {
                from: trade.state,
                to: next,
            });
        }
        let previous = trade.state;
        trade.state = next;
        if let Err(error) = self.save() {
            if let Some(trade) = self.trades.get_mut(trade_id) {
                trade.state = previous;
            }
            return Err(error);
        }
        Ok(())
    }

    pub fn update<F>(&mut self, trade_id: &str, update: F) -> Result<(), TradeStoreError>
    where
        F: FnOnce(&mut RoboSatsTrade),
    {
        let trade = self
            .trades
            .get_mut(trade_id)
            .ok_or(TradeStoreError::NotFound)?;
        let previous = trade.clone();
        update(trade);
        if let Err(error) = self.save() {
            self.trades.insert(trade_id.to_owned(), previous);
            return Err(error);
        }
        Ok(())
    }

    pub fn transition_if(
        &mut self,
        trade_id: &str,
        expected: EscrowState,
        next: EscrowState,
    ) -> Result<(), TradeStoreError> {
        let current = self
            .trades
            .get(trade_id)
            .ok_or(TradeStoreError::NotFound)?
            .state;
        if current != expected {
            return Err(TradeStoreError::InvalidTransition {
                from: current,
                to: next,
            });
        }
        self.transition(trade_id, next)
    }

    pub fn all(&self) -> impl Iterator<Item = &RoboSatsTrade> {
        self.trades.values()
    }

    pub fn record_payment_intent(
        &mut self,
        trade_id: &str,
        payment_hash: [u8; 32],
        kind: &str,
    ) -> Result<(), TradeStoreError> {
        let payment_hash = hex::encode(payment_hash);
        self.update(trade_id, |trade| {
            trade.payment_hash = Some(payment_hash.clone());
            trade.payment_kind = Some(kind.to_owned());
            if kind == "bond" {
                trade.bond_payment_hash = Some(payment_hash.clone());
            } else if kind == "escrow" {
                trade.escrow_payment_hash = Some(payment_hash.clone());
            }
            if kind == "bond" && trade.state == EscrowState::OrderTaken {
                trade.state = EscrowState::BondPending;
            }
            if kind == "escrow" && trade.state == EscrowState::BondPosted {
                trade.state = EscrowState::HoldInvoicePending;
            }
        })
    }

    pub fn reconcile_payment(
        &mut self,
        payment_hash: &[u8; 32],
        status: &str,
    ) -> Result<bool, TradeStoreError> {
        let payment_hash_hex = hex::encode(payment_hash);
        let trade_id = self.trades.values().find_map(|trade| {
            (trade.bond_payment_hash.as_deref() == Some(payment_hash_hex.as_str())
                || trade.escrow_payment_hash.as_deref() == Some(payment_hash_hex.as_str())
                || trade.payment_hash.as_deref() == Some(payment_hash_hex.as_str()))
            .then_some(trade.trade_id.clone())
        });
        let Some(trade_id) = trade_id else {
            return Ok(false);
        };
        self.apply_payment_status(&trade_id, status)?;
        Ok(true)
    }

    pub fn apply_payment_status(
        &mut self,
        trade_id: &str,
        status: &str,
    ) -> Result<(), TradeStoreError> {
        self.update(trade_id, |trade| {
            match trade.payment_kind.as_deref() {
                Some("bond") => {
                    trade.bond_payment_status = Some(status.to_owned());
                    if status == "succeeded" {
                        trade.state = EscrowState::BondPosted;
                    }
                }
                Some("escrow") => {
                    trade.escrow_payment_status = Some(status.to_owned());
                    if status == "succeeded" {
                        trade.state = EscrowState::HoldInvoiceAccepted;
                    }
                }
                _ => {}
            }
            if status == "failed" {
                trade.state = EscrowState::Canceled;
            }
        })
    }

    fn save(&self) -> Result<(), TradeStoreError> {
        if let Some(parent) = self.path.parent() {
            fs::create_dir_all(parent)?;
        }
        let bytes = serde_json::to_vec_pretty(&StoredTrades {
            version: 1,
            trades: self.trades.values().cloned().collect(),
        })?;
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let temp = self
            .path
            .parent()
            .unwrap_or_else(|| std::path::Path::new("."))
            .join(format!(".trades.{nonce}.tmp"));
        let mut file = OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&temp)?;
        file.write_all(&bytes)?;
        file.sync_all()?;
        fs::rename(temp, &self.path)?;
        #[cfg(unix)]
        if let Some(parent) = self.path.parent() {
            std::fs::File::open(parent)?.sync_all()?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn trade() -> RoboSatsTrade {
        RoboSatsTrade {
            trade_id: "trade-1".into(),
            order_id: Some("order-1".into()),
            state: EscrowState::Draft,
            amount_sats: 100_000,
            coordinator_url: "https://example.invalid".into(),
            bond_invoice: None,
            hold_invoice: None,
            payment_hash: None,
            payment_kind: None,
            bond_payment_hash: None,
            escrow_payment_hash: None,
            bond_payment_status: None,
            escrow_payment_status: None,
        }
    }

    #[test]
    fn trade_state_machine_rejects_skips() {
        let dir = std::env::temp_dir().join(format!("ozaru-trades-{}", std::process::id()));
        let path = dir.join("trades.json");
        let mut store = TradeStore::open(&path).unwrap();
        store.insert(trade()).unwrap();
        assert!(matches!(
            store.transition("trade-1", EscrowState::HoldInvoiceAccepted),
            Err(TradeStoreError::InvalidTransition { .. })
        ));
        store
            .transition("trade-1", EscrowState::OrderCreated)
            .unwrap();
        drop(store);
        let reopened = TradeStore::open(&path).unwrap();
        assert_eq!(
            reopened.get("trade-1").unwrap().state,
            EscrowState::OrderCreated
        );
        let _ = fs::remove_dir_all(dir);
    }
}
