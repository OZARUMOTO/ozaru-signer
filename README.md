# ⚡ OZARU SIGNER

**Self-custodial Bitcoin spending. Your Passport Prime holds the keys. Arkade handles the transactions.**

[![Rust](https://img.shields.io/badge/Rust-1.70%2B-orange)](https://rustup.rs)
[![License](https://img.shields.io/badge/license-MIT-blue)](LICENSE)

---

## The Problem

Bitcoin is great until you want to **spend** it.

- Custodial services can freeze your funds
- Running your own Lightning node is complex
- Visa debit cards require an LLC and KYC
- You have to trust someone with your keys

## The Solution: OZARU SIGNER

A **full-stack self-custodial Bitcoin spending app** where:

| Component | What It Does | Trust Model |
|-----------|-------------|-------------|
| **Passport Prime** | Stores your seed in the secure element. Signs transactions. Your keys never leave. | ✅ Zero trust |
| **OZARU Backend** | Creates unsigned transactions, relays them to your Passport for approval, submits signed transactions to the Arkade operator | ✅ No keys stored |
| **Arkade Operator** | Bitcoin L2 — instant settlement, no channel management | ✅ Self-custodial unilateral exit |
| **Boltz Swaps** | Bridge between Arkade and Lightning Network | ✅ Non-custodial swaps |

```
                    ┌──────────────┐
                    │  PASSPORT    │
                    │  PRIME       │  ← SEED HERE (never leaves)
                    │  (Secure El) │
                    └──────┬───────┘
                           │ BLE / QR
                    ┌──────┴───────┐
                    │  OZARU       │  ← Public key only
                    │  SIGNER      │  → Creates unsigned TXs
                    │  BACKEND     │  ← Receives signatures
                    └──────┬───────┘
                           │ REST API
                    ┌──────┴───────┐
                    │  ARKADE      │  → Bitcoin L1
                    │  OPERATOR    │  → Lightning (via Boltz)
                    └──────────────┘
```

---

## Features ✨

### 🖥️ Arcade Dashboard
![Dashboard](screenshots/dashboard.png)

Black arcade aesthetic with Press Start 2P pixel font. CRT scan line overlay. White text on black background. All wallet actions disabled until your Passport is connected.

### 🔗 Connect Your Passport Prime
![Connect Passport](screenshots/connect-passport.png)

Enter your Passport Prime public key. The seed never leaves the device — only the public key is shared with the server and registered with the Arkade operator.

### → Send / Pay / Receive / Withdraw
![Send BTC](screenshots/send-btc.png)

Every transaction is reviewed on the Passport Prime's secure display. Amount, destination, and fee are shown. You approve or reject on-device. The signature is relayed back to the server and the transaction is broadcast.

### 💳 Get a Card — Spend Bitcoin Everywhere
| Provider | What It Is | Lightning? |
|----------|-----------|------------|
| [2Fiat](https://2fiat.com) | Virtual Mastercard — BTC/Lightning, no KYC | ✅ |
| [Stealths](https://stealths.net) | Prepaid Visa/Mastercard privacy market | ✅ |
| [Bitrefill](https://bitrefill.com) | Gift cards for 1000+ brands | ✅ |
| [Coinsbee](https://coinsbee.com) | Gift cards for 1000+ brands | ✅ |

---

## ⚡ Native Lightning + Hold-Invoice Escrow (Regtest-Proven)

The backend now runs a **real LDK node** (via `ldk-node`) against your own
bitcoind — no mocks, no companion. It ships a two-node regtest integration
test that proves the full stack end-to-end on real Lightning events:

- Two live LDK nodes funded on-chain, an anchor channel opened & confirmed
- Standard BOLT11 invoice → real HTLC routing → `PaymentSuccessful`
- **Hold-invoice escrow** (`receive_for_hash`): the counterparty pays a hold
  invoice, the HTLC is held, a `PaymentClaimable` event durably marks it
  `Claimable`, then we claim it with the stored preimage
- **Crash recovery**: a node is killed and restarted from disk, pending hold
  operations are retried, and the trade store resumes exactly where it left off
- Fails closed — the test panics if any channel, payment, or hold step does not
  complete on real events within its timeout

### Run the two-node proof

```bash
cd backend
cargo build --test regtest_two_node

BITCOIN_RPC_HOST=127.0.0.1 BITCOIN_RPC_PORT=18443 \
BITCOIN_RPC_USER=<user> BITCOIN_RPC_PASSWORD=<pass> \
OZARU_RUN_REGTEST=1 cargo test --test regtest_two_node -- --ignored --nocapture
```

`test result: ok` means the channel opened, the funding tx confirmed, the
invoice was paid, and the node restarted from disk — all against a live regtest
bitcoind. Build gotchas solved along the way: `openssl-sys` is built vendored
(no system OpenSSL hunt), every RPC call mirrors `bitcoin-cli` (`Connection:
close`, exact content-length framing), and confirmation blocks are only mined
after the funding tx actually lands in the mempool (LDK broadcasts
asynchronously through its event loop).

---

## Getting Started 🚀

### Prerequisites

- **Rust 1.70+** — `curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh`
- **Passport Prime** (hardware) — for on-device signing
- **Arkade Operator** — defaults to public Arkade mainnet

### 1. Run the Backend

```bash
cd ozaru-signer-backend/backend

# Optional: configure custom Arkade operator
export ARKADE_SERVER_URL="https://ark.arkade.com"
export BOLTZ_URL="https://boltz.arkade.com"

cargo run
```

The server starts at **`http://0.0.0.0:3000`**.

### 2. Open the Dashboard

Navigate to **http://localhost:3000** in your browser. You'll see the OZARU SIGNER dashboard.

### 3. Connect Your Passport Prime

1. On your Passport Prime, open the **OZARU SIGNER** app
2. Go to **Settings → Export Public Key**
3. Scan the QR or copy the public key
4. Paste it into the dashboard and click **Connect**

### 4. Send, Receive, Spend

With your Passport connected:
- **Send BTC** — Enter address + amount → sign on Passport
- **Pay Invoice** — Paste Lightning invoice → sign on Passport
- **Receive** — Enter amount → sign lockup TX on Passport
- **Withdraw** — Enter BTC address → sign exit TX on Passport

Every transaction is reviewed on your device's secure display before signing.

---

## Building the Passport App 📱

The Passport Prime app is in `passport-app/`. It's a KeyOS Rust application.

```bash
cd passport-app

# Requires Foundation SDK
foundation develop
foundation build
foundation sim        # Run in software simulator
foundation sideload   # Deploy to hardware
```

### First Boot Flow

1. Generates a **BIP39 24-word seed** in the secure element
2. Derives the Arkade public key from the seed
3. Shows the seed phrase **once** on the secure display
4. User confirms backup → seed cleared from memory
5. **Public key** is the only thing exported (for server registration)
6. Unsigned transactions arrive via BLE or QR
7. User reviews on secure display → Approve or Reject
8. Signed transaction is relayed back to the server

---

## API Reference

| Method | Endpoint | Description |
|--------|----------|-------------|
| GET | `/` | Dashboard HTML |
| GET | `/health` | Server health check |
| GET | `/api/providers` | Spending provider list |
| GET | `/api/arkade/status` | Wallet status + balance |
| POST | `/api/arkade/connect` | Connect Passport Prime |
| POST | `/api/arkade/send` | Create unsigned send TX |
| POST | `/api/arkade/pay-invoice` | Create Lightning swap |
| POST | `/api/arkade/create-invoice` | Create receive invoice |
| POST | `/api/arkade/withdraw` | Create unsigned withdrawal |
| GET | `/api/arkade/pending-requests` | Pending Passport signatures |
| POST | `/api/arkade/submit-signature` | Submit Passport signature |
| GET | `/api/arkade/transaction-history` | Transaction history |

---

## Architecture Deep Dive

### How It Works

1. **Passport Prime** generates a BIP39 seed on first boot and stores it in the secure element. The seed **never** leaves the device.
2. The **public key** is exported to the OZARU backend, which registers it with the Arkade operator.
3. When you want to send Bitcoin, the backend builds an **unsigned transaction** and creates a signing request.
4. The Passport Prime **polls** (or receives via BLE) the pending requests.
5. The user **reviews** the transaction details on the Passport's secure display — amount, destination, fee.
6. The user **approves** → the secure element signs → the signature is sent back.
7. The backend **broadcasts** the signed transaction to the Arkade operator.
8. The operator settles on Bitcoin L1 or routes through Lightning via Boltz.

### Wallet Persistence

Your wallet is your **Passport Prime**. If the server is wiped:
1. The seed is safe in your Passport's secure element
2. Re-connect your Passport to any OZARU server
3. The same public key is derived → your wallet is recovered
4. No seed backup needed (beyond the 24 words shown on first boot)

### Security Model

| Concern | How We Handle It |
|---------|-----------------|
| Key theft | Seed stored in Passport's secure element (hardware isolation) |
| Server compromise | Server has public key only — can't steal funds |
| Transaction integrity | Every TX reviewed on secure display before signing |
| Censorship | Unilateral exit from Arkade to L1 at any time |
| Freezes | No custodian — only you can move your funds |

---

## Tech Stack

- **Backend**: Rust + Axum + tokio
- **Frontend**: Vanilla HTML/CSS/JS (e-ink style, black & white)
- **Hardware**: Foundation Passport Prime (KeyOS SDK + Slint UI)
- **L2**: ArkadeOS (Ark protocol)
- **Swaps**: Boltz (submarine & reverse)
- **Communication**: BLE + QR (air-gapped mode)

---

## Roadmap

- [x] Passport Prime key generation & storage
- [x] Arkade L2 integration (send, receive, swap)
- [x] Lightning send via Boltz submarine swaps
- [x] Lightning receive via Boltz reverse swaps
- [x] Air-gapped QR signing mode
- [x] BLE real-time signing requests
- [ ] Visa debit card (via Lightspark — requires LLC)
- [ ] Mobile app (React Native)
- [ ] Hardware Passport bundle

---

## License

MIT
