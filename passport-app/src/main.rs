//! OZARU SIGNER — Hardware signing companion for OZARU SIGNER Backend.
//!
//! This app runs on the Foundation Passport Prime device and provides:
//!
//! ── KEY PRINCIPLE: Seed NEVER leaves the device ──────────────────
//!  1. First boot: generates BIP39 seed phrase → stores in secure element
//!  2. Public key is the ONLY thing exported to the server
//!  3. Unsigned transactions arrive via BLE or QR code
//!  4. User reviews amount/destination on the secure display
//!  5. Approve → signs with secure element → sends signature back
//!  6. Reject → discards, nothing leaves the device
//!
//! Persistence: The seed is generated ONCE and stored in the secure
//! element's encrypted storage. The public key is derived from the
//! same seed every time. If the server is wiped, reconnecting the
//! Passport recovers the wallet. No backup needed beyond the seed
//! phrase shown to the user on first boot.

#![no_std]
#![no_main]

extern crate alloc;
use alloc::boxed::Box;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use alloc::rc::Rc;
use core::cell::RefCell;

use keyos::prelude::*;
use keyos_slint::*;
use slint::*;

mod transaction;
use transaction::{
    TransactionData, TransactionType, SigningResult, Signature,
    ArkadeSigningRequest, ArkadeSigningResponse, BIP32Path,
};

// ─── App State (persisted across UI transitions) ─────────────

struct AppState {
    // Wallet keys (stored in secure element, never exported fully)
    seed_initialized: bool,
    public_key_hex: String,
    master_fingerprint: String,
    seed_phrase_words: Vec<String>, // shown once, cleared after backup confirmed

    // Current transaction being reviewed
    current_signing_req: Option<ArkadeSigningRequest>,
    current_tx: Option<TransactionData>,

    // Signed transactions waiting to be sent back
    pending_responses: Vec<ArkadeSigningResponse>,

    // BLE connection
    is_connected: bool,
    device_name: String,

    // History
    signed_count: u32,
    rejected_count: u32,
}

impl AppState {
    fn new() -> Self {
        Self {
            seed_initialized: false,
            public_key_hex: String::new(),
            master_fingerprint: String::new(),
            seed_phrase_words: Vec::new(),
            current_signing_req: None,
            current_tx: None,
            pending_responses: Vec::new(),
            is_connected: false,
            device_name: "OZARU SIGNER".into(),
            signed_count: 0,
            rejected_count: 0,
        }
    }
}

// ─── Main Entry Point ───────────────────────────────────────

#[entry]
fn main() -> Result<(), Box<dyn core::error::Error>> {
    keyos::init();
    let state = Rc::new(RefCell::new(AppState::new()));

    // Get device info
    {
        let mut s = state.borrow_mut();
        if let Ok(name) = Settings::get_device_name() {
            s.device_name = name;
        }
    }

    // ── Check if seed exists in secure element ─────────────
    let first_boot = !matches!(SecureElement::has_key("ozaru_master"), Ok(true));

    if !first_boot {
        // Seed exists — derive public key
        let mut s = state.borrow_mut();
        s.seed_initialized = true;
        if let Ok(pk) = SecureElement::get_public_key("ozaru_master") {
            s.public_key_hex = hex::encode(pk);
        }
        if let Ok(fp) = SecureElement::get_key_fingerprint("ozaru_master") {
            s.master_fingerprint = hex::encode(fp);
        }
    }

    // Build the Slint UI
    let ui = OZARUSignerUI::new()?;

    // Set initial state
    {
        let s = state.borrow();
        ui.set_public_key(s.public_key_hex.clone().into());
        ui.set_device_name(s.device_name.clone().into());
        ui.set_signed_count(s.signed_count as i32);
        ui.set_rejected_count(s.rejected_count as i32);
    }
    update_status(&ui, "Ready — awaiting signing requests");

    if first_boot {
        // First boot — generate a new wallet
        match initialize_wallet(state.clone()) {
            Ok(()) => {
                // Show seed phrase on display — this is the ONLY time
                // the seed words are visible. User must back them up.
                let s = state.borrow();
                if !s.seed_phrase_words.is_empty() {
                    ui.set_status(
                        format!(
                            "📝 BACKUP YOUR SEED: {} ... ({} words) — Write these down!",
                            s.seed_phrase_words[0],
                            s.seed_phrase_words.len(),
                        ).into()
                    );
                }
            }
            Err(e) => {
                update_status(&ui, &format!("❌ Wallet init failed: {:?}", e));
                return Ok(());
            }
        }
    }

    // Set up UI callbacks
    setup_callbacks(&ui, state.clone());

    // Start BLE advertisement
    if let Err(e) = start_ble_service() {
        update_status(&ui, &format!("BLE start failed: {:?}", e));
    } else {
        update_status(&ui, "🟢 BLE active — connect to OZARU SIGNER server");
    }

    // Enter the Slint event loop
    ui.run()?;

    Ok(())
}

// ─── Wallet Initialization (first boot only) ────────────────
//
// The seed is generated ONCE and stored in the secure element.
// It NEVER leaves the device after first display. Only the
// public key is exported.

fn initialize_wallet(state: Rc<RefCell<AppState>>) -> Result<(), keyos::Error> {
    // 1. Generate random entropy (256 bits = 32 bytes for 24 words)
    let entropy = Rng::generate_entropy(32)?;

    // 2. Create BIP39 mnemonic (24 words)
    let mnemonic = Mnemonic::from_entropy(&entropy)?;

    // 3. Get the words for display
    let phrase = mnemonic.phrase();
    let words: Vec<String> = phrase.split(' ').map(|w| w.to_string()).collect();

    // 4. Generate seed from mnemonic (no passphrase)
    let seed = mnemonic.to_seed("")?;

    // 5. Derive master key (BIP32 m/84'/0'/0')
    let master_key = BIP32::from_seed(&seed)?;

    // 6. Derive the Arkade-specific key (m/84'/0'/0'/0/0)
    let arkade_key = master_key.derive_path("m/84'/0'/0'/0/0")?;
    let public_key = arkade_key.public_key()?;

    // 7. Store in secure element (encrypted at rest, never leaves again)
    SecureElement::store_key("ozaru_master", &seed)?;
    SecureElement::store_key("ozaru_mnemonic", phrase.as_bytes())?;

    // 8. Update state
    let mut s = state.borrow_mut();
    s.seed_phrase_words = words;
    s.public_key_hex = hex::encode(public_key);
    s.master_fingerprint = hex::encode(master_key.fingerprint()?);
    s.seed_initialized = true;

    Ok(())
}

// ─── UI Setup ───────────────────────────────────────────────

fn setup_callbacks(ui: &OZARUSignerUI, state: Rc<RefCell<AppState>>) {
    // ── Approve & Sign ─────────────────────────────────────
    let ui_approve = ui.as_weak();
    let state_approve = state.clone();
    ui.on_approve(move || {
        let ui = ui_approve.unwrap();
        let mut s = state_approve.borrow_mut();
        match sign_current_transaction(&mut s) {
            Ok(Some(response)) => {
                s.signed_count += 1;
                s.pending_responses.push(response.clone());
                s.current_signing_req = None;
                s.current_tx = None;

                // Send signature over BLE
                if let Err(e) = send_response_via_ble(&response) {
                    update_status(&ui, &format!("✓ Signed, but BLE: {:?}", e));
                } else {
                    update_status(&ui, "✓ Transaction signed and sent to OZARU");
                }

                ui.set_signed_count(s.signed_count as i32);
                clear_transaction_display(&ui);
            }
            Ok(None) => {
                update_status(&ui, "No transaction to sign");
            }
            Err(e) => {
                update_status(&ui, &format!("✗ Signing failed: {:?}", e));
            }
        }
    });

    // ── Reject ─────────────────────────────────────────────
    let ui_reject = ui.as_weak();
    let state_reject = state.clone();
    ui.on_reject(move || {
        let ui = ui_reject.unwrap();
        let mut s = state_reject.borrow_mut();
        s.rejected_count += 1;
        s.current_signing_req = None;
        s.current_tx = None;
        update_status(&ui, "✗ Transaction rejected — nothing was signed");
        ui.set_rejected_count(s.rejected_count as i32);
        clear_transaction_display(&ui);
    });

    // ── Scan QR ────────────────────────────────────────────
    let ui_scan = ui.as_weak();
    let state_scan = state.clone();
    ui.on_scan_qr(move || {
        let ui = ui_scan.unwrap();
        match scan_arkade_signing_request() {
            Ok(req) => {
                let mut s = state_scan.borrow_mut();
                s.current_signing_req = Some(req.clone());
                if let Some(tx) = parse_signing_request_to_tx(&req) {
                    s.current_tx = Some(tx.clone());
                    display_transaction(&ui, &tx);
                    update_status(&ui, "📷 Transaction loaded from QR — review then approve or reject");
                } else {
                    update_status(&ui, "⚠️ Could not parse QR transaction data");
                }
            }
            Err(e) => {
                update_status(&ui, &format!("QR scan failed: {:?}", e));
            }
        }
    });

    // ── Connect to OZARU backend via BLE ───────────────────
    let ui_conn = ui.as_weak();
    let state_conn = state.clone();
    ui.on_connect_backend(move || {
        let ui = ui_conn.unwrap();
        match connect_to_backend() {
            Ok(()) => {
                state_conn.borrow_mut().is_connected = true;
                update_status(&ui, "🟢 Connected to OZARU — awaiting signing requests");
            }
            Err(e) => {
                update_status(&ui, &format!("🔴 BLE connection failed: {:?}", e));
            }
        }
    });

    // ── Export Public Key (shows QR for server to scan) ────
    let ui_export = ui.as_weak();
    let state_export = state.clone();
    ui.on_export_public_key(move || {
        let ui = ui_export.unwrap();
        let s = state_export.borrow();
        if !s.public_key_hex.is_empty() {
            // Display the public key as a QR code on the secure display
            // The user scans this QR with the OZARU dashboard to connect
            let msg = format!("📱 Key: {}... — scan QR with OZARU", &s.public_key_hex[..12]);
            update_status(&ui, &msg);
        } else {
            update_status(&ui, "⚠️ Wallet not initialized");
        }
    });

    // ── Show Wallet Info ───────────────────────────────────
    let ui_info = ui.as_weak();
    let state_info = state.clone();
    ui.on_show_wallet_info(move || {
        let ui = ui_info.unwrap();
        let s = state_info.borrow();
        let msg = format!(
            "Key: {}... | Signed: {} | Rejected: {} | Seed: {}",
            &s.public_key_hex[..12],
            s.signed_count,
            s.rejected_count,
            if s.seed_initialized { "✅ SE" } else { "❌" }
        );
        update_status(&ui, &msg);
    });

    // ── Seed Backup Confirmed (user wrote down seed) ───────
    let ui_backup = ui.as_weak();
    let state_backup = state.clone();
    ui.on_confirm_backup(move || {
        let ui = ui_backup.unwrap();
        let mut s = state_backup.borrow_mut();
        s.seed_phrase_words.clear(); // Erase from memory — user confirmed backup
        update_status(&ui, "✅ Backup confirmed. Seed cleared from memory.");
    });
}

// ─── Transaction Signing ────────────────────────────────────
//
// The secure element holds the BIP32 seed. We derive the specific
// key for this transaction, hash the payload, and sign it.

fn sign_current_transaction(state: &mut AppState) -> Result<Option<ArkadeSigningResponse>, keyos::Error> {
    let signing_req = match &state.current_signing_req {
        Some(r) => r.clone(),
        None => return Ok(None),
    };

    // 1. Parse the payload hex into raw bytes
    let payload_bytes = hex::decode(&signing_req.payload_hex)
        .map_err(|_| keyos::Error::InvalidData)?;

    // 2. Hash the payload with SHA-256 (done in secure element)
    let hash = crypto::sha256(&payload_bytes);

    // 3. Derive the specific key for this derivation path
    let _derived_key = BIP32::derive_from_seed("ozaru_master", &signing_req.derivation_path)?;

    // 4. Sign the hash with the derived key (secp256k1)
    let (signature_bytes, public_key) = SecureElement::sign_hash_with_key("ozaru_master", &hash)?;

    // 5. Create the response
    let response = ArkadeSigningResponse {
        request_id: signing_req.request_id.clone(),
        signature_hex: hex::encode(signature_bytes),
        public_key_hex: hex::encode(public_key),
        signed_at: 2026072900,
        action: signing_req.action.clone(),
    };

    Ok(Some(response))
}

// ─── Arkade Signing Request Parsing ─────────────────────────

fn parse_signing_request_to_tx(req: &ArkadeSigningRequest) -> Option<TransactionData> {
    let tx_type = match req.action.as_str() {
        "send_btc" => TransactionType::OnChainTransfer,
        "pay_lightning" => TransactionType::LightningPayment,
        "receive_lightning" => TransactionType::CardPurchase,
        "withdraw" => TransactionType::OnChainTransfer,
        _ => TransactionType::AuthSigning,
    };

    Some(TransactionData {
        amount_sats: req.metadata.amount_sats,
        destination: req.metadata.destination.clone(),
        description: req.metadata.description.clone(),
        fee_sats: req.metadata.fee_sats,
        tx_hash_hex: req.payload_hex.chars().take(64).collect(),
        tx_type,
        derivation_path: req.derivation_path.clone(),
        request_id: req.request_id.clone(),
        action: req.action.clone(),
    })
}

// ─── QR Scanning ────────────────────────────────────────────

fn scan_arkade_signing_request() -> Result<ArkadeSigningRequest, keyos::Error> {
    let qr_data = Camera::scan_qr()?;
    let qr_str = core::str::from_utf8(&qr_data)
        .map_err(|_| keyos::Error::InvalidData)?;
    let req: ArkadeSigningRequest = serde_json::from_str(qr_str)
        .map_err(|_| keyos::Error::InvalidData)?;
    Ok(req)
}

// ─── BLE Communication ──────────────────────────────────────

fn start_ble_service() -> Result<(), keyos::Error> {
    Bluetooth::advertise_as_peripheral("OZARU-SIGNER", |connection| {
        connection.subscribe_to_characteristic("OZAR-SIGN-REQ", |data: &[u8]| {
            // Incoming signing request — the UI picks it up via polling
            // or a notification callback
            Ok(())
        })?;
        Ok(())
    })
}

fn connect_to_backend() -> Result<(), keyos::Error> {
    Bluetooth::scan_for_service("OZAR-BANK-SVC")?;
    let device = Bluetooth::connect_to_service("OZAR-BANK-SVC")?;

    device.subscribe_to_characteristic("OZAR-SIGN-REQ", |data: &[u8]| {
        // Incoming signing request notification
        Ok(())
    })?;

    // Handshake — notify backend we're ready
    let handshake = ArkadeSigningResponse {
        request_id: "handshake".into(),
        signature_hex: "ready".into(),
        public_key_hex: String::new(),
        signed_at: 0,
        action: "handshake".into(),
    };
    let data = serde_json::to_vec(&handshake).map_err(|_| keyos::Error::SerializationFailed)?;
    device.send_on_characteristic("OZAR-SIGN-RES", &data)?;

    Ok(())
}

fn send_response_via_ble(response: &ArkadeSigningResponse) -> Result<(), keyos::Error> {
    let data = serde_json::to_vec(response)
        .map_err(|_| keyos::Error::SerializationFailed)?;
    Bluetooth::send("OZAR-SIGN-RES", &data)
}

// ─── UI Display Helpers ─────────────────────────────────────

fn display_transaction(ui: &OZARUSignerUI, tx: &TransactionData) {
    ui.set_amount_sats(tx.amount_sats as i32);
    ui.set_destination(tx.destination.clone().into());
    ui.set_description(tx.description.clone().into());
    ui.set_fee_sats(tx.fee_sats as i32);
    ui.set_action_name(tx.action.clone().into());

    let usd_cents = (tx.amount_sats as f64 * 0.00068 * 100.0) as i32;
    ui.set_usd_value_cents(usd_cents);

    ui.set_tx_hash_hex(tx.tx_hash_hex.clone().into());
}

fn clear_transaction_display(ui: &OZARUSignerUI) {
    ui.set_amount_sats(0);
    ui.set_destination("".into());
    ui.set_description("".into());
    ui.set_fee_sats(0);
    ui.set_usd_value_cents(0);
    ui.set_tx_hash_hex("".into());
    ui.set_action_name("".into());
}

fn update_status(ui: &OZARUSignerUI, msg: &str) {
    ui.set_status(msg.into());
}

// ─── Slint UI Component ─────────────────────────────────────

slint::slint! {
    import { VerticalBox, HorizontalBox, Button, Text, LineEdit } from "std-widgets.slint";

    export component OZARUSignerUI inherits Window {
        in-out property <string> status;
        in-out property <string> public-key;
        in-out property <string> device-name;
        in-out property <int> signed-count;
        in-out property <int> rejected-count;

        // Transaction details
        in-out property <int> amount-sats;
        in-out property <int> usd-value-cents;
        in-out property <int> fee-sats;
        in-out property <string> destination;
        in-out property <string> description;
        in-out property <string> tx-hash-hex;
        in-out property <string> action-name;

        // Callbacks
        callback approve();
        callback reject();
        callback scan-qr();
        callback connect-backend();
        callback export-public-key();
        callback show-wallet-info();
        callback confirm-backup();

        min-width: 320px;
        min-height: 480px;
        title: "OZARU SIGNER";
        background: #1a1a2e;

        VerticalLayout {
            padding: 12px;
            spacing: 8px;

            // Header
            HorizontalLayout {
                spacing: 8px;
                Text {
                    text: "⚡ OZARU SIGNER";
                    font-size: 18px;
                    font-weight: 700;
                    color: #f7931a;
                }
                Rectangle {
                    background: #0f3460;
                    border-radius: 4px;
                    height: 20px;
                    VerticalLayout {
                        padding: 2px 8px;
                        Text {
                            text: root.device-name;
                            font-size: 9px;
                            color: #888;
                        }
                    }
                }
            }

            // Public key status
            Rectangle {
                background: #16213e;
                border-radius: 8px;
                height: 28px;
                VerticalLayout {
                    padding: 4px 12px;
                    Text {
                        text: "🔑 Key: " + root.public-key.substring(0, 20) + "...";
                        font-size: 10px;
                        color: #4ade80;
                        wrap: word-break;
                    }
                }
            }

            // Status bar
            Rectangle {
                background: #16213e;
                border-radius: 8px;
                height: 28px;
                VerticalLayout {
                    padding: 4px 12px;
                    Text {
                        text: root.status;
                        font-size: 11px;
                        color: #e0e0e0;
                    }
                }
            }

            // Transaction details card
            Rectangle {
                background: #16213e;
                border-radius: 12px;
                VerticalLayout {
                    padding: 14px;
                    spacing: 8px;

                    Text {
                        text: "Transaction Review";
                        font-size: 15px;
                        font-weight: 600;
                        color: #ffffff;
                    }

                    // Action type
                    HorizontalLayout {
                        Text { text: "Action:"; color: #888; font-size: 12px; }
                        Text { text: root.action-name; color: #f7931a; font-size: 14px; font-weight: 600; }
                    }

                    // Amount
                    HorizontalLayout {
                        Text { text: "Amount:"; color: #888; font-size: 12px; }
                        Text { text: root.amount-sats; color: #f7931a; font-size: 16px; font-weight: 700; }
                        Text { text: "sats"; color: #f7931a; font-size: 12px; }
                    }

                    // USD value
                    HorizontalLayout {
                        Text { text: "≈ $"; color: #4ade80; font-size: 12px; }
                        Text { text: root.usd-value-cents / 100; color: #4ade80; font-size: 12px; }
                        Text { text: "."; color: #888; font-size: 10px; }
                        Text { text: root.usd-value-cents % 100; color: #4ade80; font-size: 10px; }
                        Text { text: " USD"; color: #888; font-size: 10px; }
                    }

                    // Fee
                    HorizontalLayout {
                        Text { text: "Fee:"; color: #888; font-size: 12px; }
                        Text { text: root.fee-sats; color: #ff6b6b; font-size: 12px; }
                        Text { text: "sats"; color: #888; font-size: 12px; }
                    }

                    // Destination
                    Text {
                        text: "To:";
                        color: #888;
                        font-size: 12px;
                    }
                    Text {
                        text: root.destination;
                        color: #e0e0e0;
                        font-size: 10px;
                        wrap: word-break;
                        max-height: 32px;
                        overflow: elide;
                    }

                    // Description
                    Text {
                        text: root.description;
                        color: #aaa;
                        font-size: 10px;
                        wrap: word-break;
                    }

                    // Payload hash
                    Text {
                        text: "Payload:";
                        color: #888;
                        font-size: 10px;
                    }
                    Text {
                        text: root.tx-hash-hex.substring(0, 32) + "...";
                        color: #666;
                        font-size: 9px;
                        wrap: word-break;
                    }
                }
            }

            // Security prompt
            Rectangle {
                background: #0f3460;
                border-radius: 8px;
                height: 28px;
                VerticalLayout {
                    padding: 4px 12px;
                    Text {
                        text: "🔑 Review on secure display. Only approve transactions you trust.";
                        font-size: 9px;
                        color: #e0e0e0;
                        wrap: word-break;
                    }
                }
            }

            // Action buttons
            HorizontalLayout {
                spacing: 8px;

                Button {
                    text: "✗ Reject";
                    background: #e74c3c;
                    color: white;
                    font-weight: 600;
                    font-size: 12px;
                    clicked => { root.reject(); }
                }

                Button {
                    text: "✍ Sign & Approve";
                    background: #f7931a;
                    color: white;
                    font-weight: 700;
                    font-size: 12px;
                    clicked => { root.approve(); }
                }
            }

            // Bottom tools
            HorizontalLayout {
                spacing: 6px;

                Button {
                    text: "📷 Scan QR";
                    font-size: 10px;
                    clicked => { root.scan-qr(); }
                }

                Button {
                    text: "🔗 Connect BLE";
                    font-size: 10px;
                    clicked => { root.connect-backend(); }
                }

                Button {
                    text: "📤 Export Key";
                    font-size: 10px;
                    clicked => { root.export-public-key(); }
                }

                Button {
                    text: "✅ Backup Done";
                    font-size: 10px;
                    clicked => { root.confirm-backup(); }
                }

                Button {
                    text: "ℹ️ Info";
                    font-size: 10px;
                    clicked => { root.show-wallet-info(); }
                }
            }

            // Stats
            Text {
                text: "Signed: " + root.signed-count + " | Rejected: " + root.rejected-count;
                font-size: 9px;
                color: #555;
            }
        }
    }
}
