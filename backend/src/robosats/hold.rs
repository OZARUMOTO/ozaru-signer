use crate::robosats::state::EscrowState;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use thiserror::Error;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum HoldAction {
    Hold,
    Settle,
    Cancel,
    Expire,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HoldEvent {
    pub payment_hash: String,
    pub amount_msat: u64,
    pub claim_deadline: Option<u32>,
    pub action: HoldAction,
}

#[derive(Debug, Error)]
pub enum HoldInvoiceEngineError {
    #[error("hold invoice engine is disabled until raw LDK event handling is connected")]
    Disabled,
    #[error("payment hash is not held")]
    NotHeld,
    #[error("hold invoice already finalized")]
    Finalized,
    #[error("invalid payment hash")]
    InvalidHash,
}

/// A deliberately narrow adapter boundary for raw LDK.
///
/// The future raw-LDK EventHandler will convert `Event::PaymentClaimable` into
/// `accept_claimable`, leave the HTLC unclaimed, and later invoke `settle` or
/// `cancel` which call ChannelManager::claim_funds or fail_htlc_backwards.
/// This type is currently disabled: it cannot move funds by itself.
#[derive(Debug, Default)]
pub struct HoldInvoiceEngine {
    enabled: bool,
    held: BTreeMap<String, HoldEvent>,
}

impl HoldInvoiceEngine {
    pub fn disabled() -> Self {
        Self::default()
    }

    pub fn enabled_for_regtest() -> Self {
        Self {
            enabled: true,
            held: BTreeMap::new(),
        }
    }

    pub fn is_enabled(&self) -> bool {
        self.enabled
    }

    pub fn accept_claimable(
        &mut self,
        payment_hash: impl Into<String>,
        amount_msat: u64,
        claim_deadline: Option<u32>,
    ) -> Result<HoldEvent, HoldInvoiceEngineError> {
        if !self.enabled {
            return Err(HoldInvoiceEngineError::Disabled);
        }
        let payment_hash = payment_hash.into();
        if payment_hash.len() != 64 || !payment_hash.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return Err(HoldInvoiceEngineError::InvalidHash);
        }
        let event = HoldEvent {
            payment_hash: payment_hash.clone(),
            amount_msat,
            claim_deadline,
            action: HoldAction::Hold,
        };
        self.held.insert(payment_hash, event.clone());
        Ok(event)
    }

    pub fn settle(&mut self, payment_hash: &str) -> Result<HoldEvent, HoldInvoiceEngineError> {
        self.finalize(payment_hash, HoldAction::Settle)
    }

    pub fn cancel(&mut self, payment_hash: &str) -> Result<HoldEvent, HoldInvoiceEngineError> {
        self.finalize(payment_hash, HoldAction::Cancel)
    }

    pub fn expire(&mut self, payment_hash: &str) -> Result<HoldEvent, HoldInvoiceEngineError> {
        self.finalize(payment_hash, HoldAction::Expire)
    }

    pub fn escrow_state(action: HoldAction) -> EscrowState {
        match action {
            HoldAction::Hold => EscrowState::HoldInvoiceAccepted,
            HoldAction::Settle => EscrowState::Settled,
            HoldAction::Cancel => EscrowState::Canceled,
            HoldAction::Expire => EscrowState::Expired,
        }
    }

    fn finalize(
        &mut self,
        payment_hash: &str,
        action: HoldAction,
    ) -> Result<HoldEvent, HoldInvoiceEngineError> {
        let mut event = self
            .held
            .remove(payment_hash)
            .ok_or(HoldInvoiceEngineError::NotHeld)?;
        event.action = action;
        Ok(event)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const HASH: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

    #[test]
    fn disabled_engine_never_accepts_money() {
        let mut engine = HoldInvoiceEngine::disabled();
        assert_eq!(
            engine
                .accept_claimable(HASH, 1000, None)
                .unwrap_err()
                .to_string(),
            "hold invoice engine is disabled until raw LDK event handling is connected"
        );
    }

    #[test]
    fn regtest_hold_can_settle_once() {
        let mut engine = HoldInvoiceEngine::enabled_for_regtest();
        engine.accept_claimable(HASH, 1000, Some(10)).unwrap();
        assert_eq!(engine.settle(HASH).unwrap().action, HoldAction::Settle);
        assert!(matches!(
            engine.settle(HASH),
            Err(HoldInvoiceEngineError::NotHeld)
        ));
    }

    #[test]
    fn malformed_hash_is_rejected() {
        let mut engine = HoldInvoiceEngine::enabled_for_regtest();
        assert!(matches!(
            engine.accept_claimable("bad", 1, None),
            Err(HoldInvoiceEngineError::InvalidHash)
        ));
    }
}
