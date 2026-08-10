# OZARU SIGNER backend — launch & operations

The backend is the box-side LDK Lightning node behind the **SATSBANK** device
app (Passport Prime / hosted sim). The device never talks to it directly —
the surf-relay gateway proxies `satsbank` envelopes to this API on port 3010.

## Current running state (2026-08-10)

- Managed by **systemd**: `ozaru-backend.service` (unit file checked in next
  to this doc: `backend/ozaru-backend.service`), enabled at boot.
- Listens on **http://127.0.0.1:3010** (`OZARU_PORT=3010`).
- Native LDK: `network=bitcoin`, `enabled=true`, data dir
  `backend/.ldk-data` (first-run mainnet sync already complete — it replays
  the whole chain once and takes ~1h on this box, then persists).
- Bitcoin Core RPC via **cookie auth** (user `__cookie__`, password = the
  current `~/.bitcoin/.cookie` value — **rotate when bitcoind regenerates it**).
- API token: `OZARU_API_TOKEN=satsbank-box-2026` (the relay's
  `--satsbank-token` must match).

## Required environment variables

| Var | Value on the box | Purpose |
|---|---|---|
| `OZARU_HOST` | `127.0.0.1` | Bind host |
| `OZARU_PORT` | `3010` | API port (default is 3000 — held by the `gssm` docker container, now stopped; keep 3010 to match the relay) |
| `OZARU_LIGHTNING_ENABLED` | `true` | MUST be set or LDK never starts |
| `OZARU_LIGHTNING_NETWORK` | `bitcoin` | Mainnet |
| `OZARU_LIGHTNING_MAINNET_ALLOWED` | `true` | Required for mainnet |
| `OZARU_LIGHTNING_DATA_DIR` | `…/backend/.ldk-data` | Persisted LDK state |
| `OZARU_ROBOSATS_IDENTITY_KEY` | (hex, see unit) | RoboSats robot PGP identity key |
| `OZARU_API_TOKEN` | `satsbank-box-2026` | Bearer auth for /api/lightning/* |
| `BITCOIN_RPC_HOST` | `127.0.0.1` | bitcoind RPC |
| `BITCOIN_RPC_PORT` | `8332` | bitcoind RPC |
| `BITCOIN_RPC_USER` | `__cookie__` | cookie user |
| `BITCOIN_RPC_PASSWORD` | (from `.bitcoin/.cookie`) | cookie password |

## Useful commands

```bash
sudo systemctl status ozaru-backend.service     # is it up?
sudo systemctl restart ozaru-backend.service    # bounce it
sudo journalctl -u ozaru-backend -f             # live logs

curl -s http://127.0.0.1:3010/health            # health
curl -s -H "Authorization: Bearer satsbank-box-2026" \
     http://127.0.0.1:3010/api/lightning/balance
```

## Gotchas learned the hard way

1. **Startup deadlock (fixed in commit 0da1c9f):** `main()` did
   `if let Some(node) = native_lightning.lock().await.event_node()` and then
   took the *same* tokio Mutex again inside the block. Rust keeps `if let`
   scrutinee temporaries alive for the whole construct, so the first guard
   was still held → non-reentrant tokio Mutex waited forever → the process
   spun on tokio workers at ~85% CPU and never bound the port. Fix: bind the
   guard to a local first, release, then match.
2. **After editing Rust, the rebuild must actually finish:** the binary is
   ~500 MB and linking takes several minutes. A `cargo build | tail` piped
   through ssh can look "done" (exit 0 from tail) while cargo was killed by a
   timeout mid-link — always check `stat -c %y target/debug/ozaru-signer-backend`
   after a rebuild.
3. **Port 3000** is the backend *default* but is (was) held by the `gssm`
   docker container. The relay points at 3010, so the unit pins 3010.
4. **`OZARU_LIGHTNING_ENABLED`** is separate from `MAINNET_ALLOWED`; without
   it LDK reports `enabled=false` and the API serves 503s.
5. **bitcoind cookie rotates** — if balance calls start 401ing, copy the new
   `~/.bitcoin/.cookie` password into the systemd unit and `daemon-reload`.

## Rebuilding the backend on the box

cargo is not on the default PATH — use the nix-store toolchain:

```bash
export PATH=/nix/store/nhzjlz4533ancqnkb8jcn6abl1q9n7s4-cargo-1.89.0/bin:\
/nix/store/421772lja50b6h80r0bdjsdncwxxn7vz-rustc-wrapper-1.89.0/bin:$PATH
export RUSTC=/nix/store/6rn84nnl2qkf0ssvb3zfz6833z62cx3y-rustc-1.89.0/bin/rustc
cd ~/ozaru-signer/backend && cargo build
sudo systemctl restart ozaru-backend.service
```
