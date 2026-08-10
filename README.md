# ⚡ OZARU SIGNER

**Self-custodial Bitcoin control plane. Keys stay on your Passport Prime. The server relays signed envelopes — never your seed.**

[![Rust](https://img.shields.io/badge/Rust-1.70%2B-orange)](https://rustup.rs)
[![License](https://img.shields.io/badge/license-MIT-blue)](LICENSE)

---

## What This Is

OZARU SIGNER is a **backend control plane** for your Bitcoin hardware wallet. It gives you a single dashboard that shows, in real time, the health of your signing stack and the **live RoboSats peer-to-peer market** — fetched over Tor directly from the coordinator.

```
Passport Prime (keys, signing)   →   OZARU SIGNER backend   →   Tor (SOCKS5h)   →   RoboSats coordinator
                                              │  ── Live orderbook (real offers, every 30s)
                                              │  ── PGP robot identity + capabilities
                                              └──  Native LDK node (hold-invoice escrow)
```

The server never holds your seed. It holds a public PGP robot identity, relays signed envelopes, and keeps a durable local trade store.

---

## Dashboard

![OZARU SIGNER live dashboard](media/dashboard-live.png)

The dashboard is a modern, self-updating control plane (auto-refresh every 30s):

- **Backend** — `ONLINE`/`OFFLINE`, version, legacy-route status
- **Orderbook** — live seller/buyer offers straight from the coordinator over Tor, with per-order amount, rate (in the order's own currency), premium, and payment method
- **Lightning (LDK)** — native node status, network, persistence health
- **Trade Ready** — fail-closed capability summary with the exact reason if not ready
- **RoboSats Identity** — PGP fingerprint of the local robot identity, coordinator URL, and a capability matrix (`coordinator_client`, `pgp_identity`, `orderbook_read`, `order_create_take`, `lightning_bonds`, `hold_invoice_escrow`, `onchain_payout`, `persistence_healthy`, `runtime_ready`)
- **System Detail** — LDK backend, hold-invoice support, channel signer, robosats readiness

![Live orderbook detail](media/orderbook-detail.png)

![Multi-coordinator orderbook](media/dashboard-multicoord.png)

*Merged orderbook across federated coordinators — each offer tagged with its coordinator; unreachable/empty coordinators degrade to error chips.*

---

## Features ✨

### 🌐 Live RoboSats integration over Tor
- **Multi-coordinator orderbook**: `ROBOSATS_COORDINATORS` accepts comma-separated `name=url` pairs for every federated coordinator you want merged into one book. Each order is tagged with its coordinator and rendered in a dedicated column + legend; a dead/empty coordinator degrades gracefully to an error chip instead of killing the book.
- Real **orderbook reads** from any RoboSats coordinator via a Tor SOCKS proxy — the onion is resolved *by Tor* (`socks5h`), never by your DNS.
- **PGP robot identity** generated locally, encrypted at rest, exposed only as a fingerprint.
- **Capability gates** are fail-closed: read access works out of the box; live order/bond/escrow *mutations* stay locked until a verified Passport Quantum-Link channel signer is connected and `OZARU_ROBOSATS_MUTATIONS_ENABLED=1` is set.
- Durable local **trade store** (`robosats-trades.json`, encrypted token `robosats-token.enc`) that survives restarts.

### ⚡ Native Lightning + Hold-Invoice Escrow (regtest-proven)
The backend runs a **real LDK node** (via `ldk-node`) against your own bitcoind — no mocks. A two-node regtest integration test proves the full stack end-to-end on real Lightning events:

- Two live LDK nodes funded on-chain, anchor channel opened & confirmed
- Standard BOLT11 invoice → real HTLC routing → `PaymentSuccessful`
- **Hold-invoice escrow** (`receive_for_hash`): the counterparty pays a hold invoice, the HTLC is held, a `PaymentClaimable` event durably marks it `Claimable`, then we claim it with the stored preimage
- **Crash recovery**: a node is killed and restarted from disk, pending hold operations are retried, and the trade store resumes where it left off
- Fails closed — the test panics if any channel, payment, or hold step does not complete on real events

### 🔐 Fail-closed security
- Mutations are gated by `OZARU_API_TOKEN` (Bearer) on every protected route
- PGP identity and hold preimages encrypted at rest with dedicated keys
- Legacy Arkade/Boltz routes **disabled by default** (`OZARU_LEGACY_ROUTES_ENABLED=0`) during migration
- Native Lightning stays `operational=false` until `BITCOIN_RPC_USER`/`BITCOIN_RPC_PASSWORD` are provided
- Mainnet Lightning requires an **explicit** second opt-in

---

## Getting Started 🚀

### Prerequisites
- **Rust 1.70+**
- **Tor** running locally on `127.0.0.1:9050` (for coordinator reads)

### 1. Run the backend

```bash
cd backend

# RoboSats over Tor (default primary: https://api.robosats.com)
export ROBOSATS_SOCKS_PROXY="socks5h://127.0.0.1:9050"          # onion resolved by Tor

# Primary coordinator + extra federated coordinators merged into one book
# (names are the federation short aliases)
export ROBOSATS_COORDINATOR_URL="http://ngdk7ocdzmz5kzsysa3om6du7ycj2evxp2f2olfkyq37htx3gllwp2yd.onion"  # Temple of Sats
export ROBOSATS_COORDINATORS="lake=http://4t4jxmivv6uqej6xzx2jx3fxh75gtt65v3szjoqmc4ugdlhipzdat6yd.onion,moon=http://otmoonrndnrddqdlhu6b36heunmbyw3cgvadqo2oqeau3656wfv7fwad.onion"

# PGP robot identity — generated on first boot if unset
export OZARU_ROBOSATS_IDENTITY_KEY="$(openssl rand -hex 32)"

cargo run
```

The server starts at **`http://127.0.0.1:3000`** (`OZARU_HOST`/`OZARU_PORT` to override).

### 2. Open the dashboard

Navigate to **http://localhost:3000** — you'll see the live control plane above.

### 3. Optional: enable trade mutations

Mutations (take order, bond, hold escrow, payout) are **locked by default**:

```bash
export OZARU_API_TOKEN="$(openssl rand -hex 32)"     # Bearer token for protected routes
export OZARU_ROBOSATS_MUTATIONS_ENABLED="1"          # explicit opt-in
# ...and connect a verified Passport Quantum-Link channel signer
```

### 4. Optional: native Lightning

```bash
export BITCOIN_RPC_HOST=127.0.0.1
export BITCOIN_RPC_PORT=18443
export BITCOIN_RPC_USER=<user>
export BITCOIN_RPC_PASSWORD=<pass>
export OZARU_LIGHTNING_ENABLED=1
export OZARU_LIGHTNING_HOLD_ENABLED=1                # custom-hash hold invoices
export OZARU_LIGHTNING_HOLD_KEY="$(openssl rand -hex 32)"
```

### Run the two-node regtest proof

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

## Configuration Reference

| Env var | Default | Purpose |
|---|---|---|
| `OZARU_HOST` | `127.0.0.1` | Bind address (use `0.0.0.0` for LAN) |
| `OZARU_PORT` | `3000` | Bind port |
| `ROBOSATS_COORDINATOR_URL` | `https://api.robosats.com` | Primary coordinator base URL |
| `ROBOSATS_COORDINATORS` | — | Extra federated coordinators: `name=url,name=url` (merged into one orderbook) |
| `ROBOSATS_SOCKS_PROXY` | — | Tor SOCKS proxy, e.g. `socks5h://127.0.0.1:9050` (remote DNS) |
| `OZARU_ROBOSATS_ENABLED` | `true` | RoboSats read integration |
| `OZARU_ROBOSATS_IDENTITY_KEY` | — | Encrypts the local PGP robot key at rest |
| `OZARU_ROBOSATS_MUTATIONS_ENABLED` | `false` | Opt-in for coordinator order mutations |
| `OZARU_API_TOKEN` | — | Bearer token for protected mutation routes |
| `OZARU_LIGHTNING_ENABLED` | `false` | Start the native LDK runtime |
| `OZARU_LIGHTNING_NETWORK` | `regtest` | `regtest` is the only safe default |
| `OZARU_LIGHTNING_MAINNET_ALLOWED` | `false` | Second opt-in before mainnet can be selected |
| `OZARU_LIGHTNING_HOLD_ENABLED` | `false` | Real custom-hash hold invoices (regtest-only until reviewed) |
| `OZARU_LIGHTNING_HOLD_KEY` | — | Encrypts hold-invoice preimages at rest |
| `OZARU_LIGHTNING_DATA_DIR` | `.ldk-data` | LDK state + encrypted keys + trade store |
| `BITCOIN_RPC_HOST` / `_PORT` | `127.0.0.1` / `18443` | Bitcoin Core RPC for ldk-node |
| `BITCOIN_RPC_USER` / `_PASSWORD` | — | Absent → native Lightning stays disabled |
| `OZARU_LEGACY_ROUTES_ENABLED` | `false` | Re-enable legacy Arkade/Boltz routes |
| `OZARU_PASSPORT_QUANTUM_LINK_ENABLED` | `false` | Quantum-Link transport adapter (fail-closed until verified Passport) |

---

## API Reference

| Method | Endpoint | Auth | Description |
|---|---|---|---|
| GET | `/` | — | Dashboard HTML |
| GET | `/health` | — | Health + version + legacy-route flag |
| GET | `/health/lightning` | — | Native LDK status detail |
| GET | `/api/providers` | — | Provider note (list lives in the frontend) |
| GET | `/api/robosats/capabilities` | — | Fail-closed capability matrix + reason |
| GET | `/api/robosats/identity` | — | PGP fingerprint + public key + coordinator URL |
| GET | `/api/robosats/orderbook` | — | Live coordinator orderbook (asks/bids or federation array) |
| GET | `/api/robosats/trades/{trade_id}` | — | Trade detail |
| POST | `/api/robosats/trades` | Bearer | Create trade |
| POST | `/api/robosats/orders` | Bearer | Order mutation (take/cancel) |
| POST | `/api/robosats/bonds` | Bearer | Pay bond |
| POST | `/api/robosats/escrow` | Bearer | Pay escrow |
| POST | `/api/robosats/holds` | Bearer | Issue hold invoice |
| POST | `/api/robosats/holds/settle` | Bearer | Settle hold |
| POST | `/api/robosats/holds/cancel` | Bearer | Cancel hold |
| POST | `/api/lightning/hold` | Bearer | Native hold invoice |
| GET | `/api/lightning/holds` | Bearer | Native hold state |
| POST | `/api/lightning/pay` | Bearer | Pay invoice |
| GET | `/api/lightning/payments` | Bearer | Payment history |

*Legacy Arkade routes (`/api/arkade/*`) exist behind `OZARU_LEGACY_ROUTES_ENABLED=1` during migration.*

---

## Security Model

| Concern | How We Handle It |
|---|---|
| Key theft | Seed lives only in the Passport secure element; server has no key material |
| Identity | Local PGP robot key encrypted at rest with `OZARU_ROBOSATS_IDENTITY_KEY` |
| Server compromise | Protected mutation routes require `OZARU_API_TOKEN`; read-only by default |
| Network privacy | Coordinator traffic goes over Tor with **remote** DNS (`socks5h`) — your resolver never sees `.onion` |
| Transaction integrity | Every signed envelope originates on the device's secure display |
| Mutations | Fail-closed until a verified Passport channel signer is connected |
| Malleability | Legacy Arkade/Boltz routes disabled by default during migration |

---

## Tech Stack

- **Backend**: Rust + Axum + tokio
- **Frontend**: Vanilla HTML/CSS/JS (dark control-plane theme, no build step)
- **Lightning**: `ldk-node` hold-invoice escrow (regtest-proven)
- **P2P**: RoboSats coordinator protocol over Tor (SOCKS5h)
- **Hardware**: Foundation Passport Prime (Quantum-Link channel signer)
- **Storage**: Encrypted-at-rest keys + durable trade store in `OZARU_LIGHTNING_DATA_DIR`

---

## Roadmap

- [x] Live control-plane dashboard (auto-refresh)
- [x] RoboSats orderbook reads over Tor
- [x] PGP robot identity, encrypted at rest
- [x] Capability matrix with fail-closed gating
- [x] Native LDK hold-invoice escrow (regtest-proven, crash recovery)
- [x] Tor SOCKS5h support for `.onion` coordinator access
- [ ] Passport Quantum-Link channel signer integration
- [ ] Coordinator order mutations (take/bond/escrow) behind verified signer
- [ ] On-chain payout settlement

---

## License

MIT
