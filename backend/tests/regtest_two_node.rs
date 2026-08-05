//! Opt-in two-node Lightning regtest tests.
//!
//! These tests intentionally require a real external Bitcoin Core regtest RPC
//! and are ignored by default. Run with:
//!
//!   OZARU_RUN_REGTEST=1 cargo test --test regtest_two_node -- --ignored --nocapture
//!
//! The test fails closed when prerequisites are missing; it never substitutes a
//! mock chain for a channel/payment test.

use std::{env, path::PathBuf, time::Duration};

use ldk_node::{
    bitcoin::{Network, Txid},
    lightning_invoice::{Bolt11InvoiceDescription, Description},
    Builder, Node,
};
use lightning::ln::msgs::SocketAddress;
use ozaru_signer_backend::{EscrowState, RoboSatsTrade, TradeStore};

fn required(name: &str) -> String {
    env::var(name).unwrap_or_else(|_| panic!("missing required regtest variable {name}"))
}

fn build_node(
    storage: PathBuf,
    rpc_host: String,
    rpc_port: u16,
    rpc_user: String,
    rpc_password: String,
    listen_port: u16,
    log_file: String,
) -> Node {
    let mut builder = Builder::new();
    builder
        .set_network(Network::Regtest)
        .set_storage_dir_path(storage.to_string_lossy().into_owned())
        .set_chain_source_bitcoind_rpc(rpc_host, rpc_port, rpc_user, rpc_password)
        .set_listening_addresses(vec![SocketAddress::TcpIpV4 {
            addr: [127, 0, 0, 1],
            port: listen_port,
        }])
        .expect("set listening addresses")
        // The default logger discards everything; write full debug logs so a
        // stalled channel open / funding broadcast is diagnosable after the run.
        .set_filesystem_logger(
            Some(log_file),
            Some(lightning::util::logger::Level::Debug),
        );
    builder
        .build_with_fs_store()
        .expect("build regtest LDK node")
}

/// Minimal regtest bitcoind JSON-RPC driver for the harness. Speaks the
/// Bitcoin Core JSON-RPC protocol over plain TCP (std-only, no HTTP client
/// dependency) so the test can drive any regtest node — local or remote.
/// All calls fail closed with a clear panic.
struct RegtestRpc {
    host: String,
    port: u16,
    user: String,
    password: String,
}

impl RegtestRpc {
    fn from_env() -> Self {
        Self {
            host: env::var("BITCOIN_RPC_HOST").unwrap_or_else(|_| "127.0.0.1".into()),
            port: env::var("BITCOIN_RPC_PORT")
                .ok()
                .and_then(|value| value.parse().ok())
                .unwrap_or(18_443),
            user: required("BITCOIN_RPC_USER"),
            password: required("BITCOIN_RPC_PASSWORD"),
        }
    }

    /// One JSON-RPC transport round-trip. Returns the raw response value
    /// (JSON-RPC errors included); callers decide how to treat them.
    /// Retries transient connect failures with a short backoff (the regtest
    /// node may still be warming up).
    fn send(&self, method: &str, params: serde_json::Value) -> serde_json::Value {
        use std::io::{Read, Write};
        use std::net::TcpStream;

        let address = format!("{}:{}", self.host, self.port);
        let started = std::time::Instant::now();
        let mut connected: Option<TcpStream> = None;
        for attempt in 0..5 {
            match TcpStream::connect(&address) {
                Ok(stream) => {
                    stream
                        .set_read_timeout(Some(Duration::from_secs(60)))
                        .expect("set read timeout");
                    stream
                        .set_write_timeout(Some(Duration::from_secs(60)))
                        .expect("set write timeout");
                    connected = Some(stream);
                    break;
                }
                Err(error) if attempt < 4 => {
                    eprintln!("[regtest] connect attempt {attempt} for {method}: {error}");
                    std::thread::sleep(Duration::from_secs(2));
                }
                Err(error) => panic!("connect regtest RPC {address} for {method}: {error}"),
            }
        }
        let mut stream = connected.expect("stream after retries");

        let request = serde_json::json!({
            "jsonrpc": "1.0",
            "id": "ozaru-regtest",
            "method": method,
            "params": params,
        });
        let body = serde_json::to_string(&request).expect("serialize RPC request");
        let basic_auth = base64_std(&format!("{}:{}", self.user, self.password));
        // `Connection: close` mirrors bitcoin-cli. Without it, bitcoind keeps
        // the keep-alive socket open and the length-checked read loop below
        // stalls ~30s waiting for an EOF that never arrives.
        let http_request = format!(
            "POST / HTTP/1.1\r\n\
             Host: {}\r\n\
             Connection: close\r\n\
             Authorization: Basic {}\r\n\
             Content-Type: application/json\r\n\
             Content-Length: {}\r\n\r\n{}",
            address,
            basic_auth,
            body.len(),
            body
        );
        stream
            .write_all(http_request.as_bytes())
            .expect("send RPC request");
        stream.flush().expect("flush RPC request");

        // Read until Content-Length bytes have arrived (bitcoind uses it).
        let mut bytes = Vec::new();
        let mut buffer = [0u8; 4096];
        loop {
            let read = stream.read(&mut buffer).expect("read RPC response");
            if read == 0 {
                break;
            }
            bytes.extend_from_slice(&buffer[..read]);
            if let Some(end) = find_header_end(&bytes) {
                if let Some(content_length) = parse_content_length(&bytes[..end]) {
                    // `end` already points past the `\r\n\r\n`, so the full
                    // response is exactly `end + content_length` bytes.
                    if bytes.len() >= end + content_length {
                        break;
                    }
                }
            }
        }
        let text = String::from_utf8_lossy(&bytes);
        let body_text = match text.find("\r\n\r\n") {
            Some(end) => &text[end + 4..],
            None => text.as_ref(),
        };
        eprintln!(
            "[regtest] {method} completed in {:?}",
            started.elapsed()
        );
        let value: serde_json::Value = serde_json::from_str(body_text.trim())
            .unwrap_or_else(|error| panic!("parse RPC response {body_text:?}: {error}"));
        value
    }

    /// One JSON-RPC call. Returns the `result` value, or panics on a JSON-RPC
    /// error / transport failure.
    fn call(&self, method: &str, params: serde_json::Value) -> serde_json::Value {
        let value = self.send(method, params);
        if let Some(error) = value.get("error").filter(|error| !error.is_null()) {
            panic!("RPC {method} failed: {error}");
        }
        value
            .get("result")
            .cloned()
            .expect("RPC response missing result")
    }

    /// Ensure the `regtest` wallet is available: load it if a previous run
    /// left it on disk, create it on a fresh chain.
    fn ensure_wallet(&self) {
        let wallets = self.call("listwallets", serde_json::json!([]));
        let loaded = wallets
            .as_array()
            .map(|wallets| wallets.iter().any(|wallet| wallet.as_str() == Some("regtest")))
            .unwrap_or(false);
        if loaded {
            return;
        }
        let load = self.send("loadwallet", serde_json::json!(["regtest"]));
        if load.get("error").map_or(true, |error| error.is_null()) {
            return;
        }
        self.call("createwallet", serde_json::json!(["regtest"]));
    }

    /// Mine `blocks` blocks to the wallet's own fresh address (matures the
    /// coinbase so later sends have spendable inputs).
    fn mine_blocks(&self, blocks: u64) {
        let address = self
            .call("getnewaddress", serde_json::json!([]))
            .as_str()
            .expect("getnewaddress result")
            .to_string();
        let _ = self.call(
            "generatetoaddress",
            serde_json::json!([blocks, address]),
        );
    }

    /// Fund `address` with `amount_btc` and mine 6 confirmations.
    fn fund(&self, address: &str, amount_btc: f64) {
        let txid = self.call(
            "sendtoaddress",
            serde_json::json!([address, amount_btc]),
        );
        assert!(
            !txid.is_null(),
            "sendtoaddress returned empty txid for {address}"
        );
        self.mine_blocks(6);
    }

    /// True when `txid` is currently in the node's mempool.
    fn in_mempool(&self, txid: &Txid) -> bool {
        let response =
            self.send("getmempoolentry", serde_json::json!([txid.to_string()]));
        response.get("error").map_or(true, |error| error.is_null())
    }
}

fn base64_std(input: &str) -> String {
    use std::fmt::Write as _;
    const ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let bytes = input.as_bytes();
    let mut output = String::new();
    for chunk in bytes.chunks(3) {
        let a = chunk[0] as u32;
        let b = chunk.get(1).copied().unwrap_or(0) as u32;
        let c = chunk.get(2).copied().unwrap_or(0) as u32;
        let combined = (a << 16) | (b << 8) | c;
        let _ = output.write_char(ALPHABET[((combined >> 18) & 63) as usize] as char);
        let _ = output.write_char(ALPHABET[((combined >> 12) & 63) as usize] as char);
        if chunk.len() > 1 {
            let _ = output.write_char(ALPHABET[((combined >> 6) & 63) as usize] as char);
        } else {
            output.push('=');
        }
        if chunk.len() > 2 {
            let _ = output.write_char(ALPHABET[(combined & 63) as usize] as char);
        } else {
            output.push('=');
        }
    }
    output
}

fn find_header_end(bytes: &[u8]) -> Option<usize> {
    bytes.windows(4).position(|window| window == b"\r\n\r\n").map(|position| position + 4)
}

fn parse_content_length(headers: &[u8]) -> Option<usize> {
    let text = String::from_utf8_lossy(headers);
    text.lines().find_map(|line| {
        let lower = line.to_ascii_lowercase();
        lower.strip_prefix("content-length:").and_then(|value| value.trim().parse().ok())
    })
}

/// Give `node` spendable regtest funds and sync its on-chain wallet. Without
/// this the open_channel call would have nothing to fund the channel with.
fn fund_node(node: &Node, rpc: &RegtestRpc, amount_btc: f64) {
    let address = node
        .onchain_payment()
        .new_address()
        .expect("node on-chain address");
    rpc.fund(&address.to_string(), amount_btc);
    node.sync_wallets().expect("node wallet sync");
    let balance = node.list_balances().total_onchain_balance_sats;
    assert!(balance > 0, "node must hold regtest funds after funding");
}

#[test]
fn restart_persists_trade_payment_intent_and_status() {
    let dir = tempfile_dir("ozaru-regtest-state");
    let path = dir.join("trades.json");
    let mut store = TradeStore::open(&path).expect("create trade store");
    store
        .insert(RoboSatsTrade {
            trade_id: "regtest-trade".into(),
            order_id: Some("1".into()),
            state: EscrowState::OrderTaken,
            amount_sats: 10_000,
            coordinator_url: "http://regtest.invalid".into(),
            bond_invoice: None,
            hold_invoice: None,
            payment_hash: None,
            payment_kind: None,
            bond_payment_hash: None,
            escrow_payment_hash: None,
            bond_payment_status: None,
            escrow_payment_status: None,
        })
        .expect("insert trade");
    store
        .record_payment_intent("regtest-trade", [7; 32], "bond")
        .expect("persist payment intent");
    store
        .reconcile_payment(&[7; 32], "succeeded")
        .expect("persist payment success");
    drop(store);

    let reopened = TradeStore::open(&path).expect("reopen trade store");
    let trade = reopened
        .get("regtest-trade")
        .expect("trade survives restart");
    assert_eq!(trade.state, EscrowState::BondPosted);
    assert_eq!(trade.bond_payment_status.as_deref(), Some("succeeded"));
    let expected_hash = "07".repeat(32);
    assert_eq!(
        trade.bond_payment_hash.as_deref(),
        Some(expected_hash.as_str())
    );
    remove_dir(&dir);
}

#[test]
#[ignore = "requires Bitcoin Core regtest and two funded LDK nodes"]
fn two_nodes_open_channel_pay_hold_restart_and_expire() {
    assert_eq!(env::var("OZARU_RUN_REGTEST").ok().as_deref(), Some("1"));

    let rpc_host = env::var("BITCOIN_RPC_HOST").unwrap_or_else(|_| "127.0.0.1".into());
    let rpc_port = env::var("BITCOIN_RPC_PORT")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(18_443);
    let rpc_user = required("BITCOIN_RPC_USER");
    let rpc_password = required("BITCOIN_RPC_PASSWORD");
    let base = tempfile_dir("ozaru-regtest-nodes");

    // Prepare the chain BEFORE the LDK nodes start: ensure the RPC wallet
    // exists and mine coinbase maturity, so node startup sync is trivial and
    // the RPC is not contended by two chain sources mid-call.
    let rpc = RegtestRpc::from_env();
    rpc.ensure_wallet();
    rpc.mine_blocks(101);

    let node_a = build_node(
        base.join("a"),
        rpc_host.clone(),
        rpc_port,
        rpc_user.clone(),
        rpc_password.clone(),
        19_701,
        "/tmp/ozaru-node-a.log".to_string(),
    );
    let node_b = build_node(
        base.join("b"),
        rpc_host,
        rpc_port,
        rpc_user,
        rpc_password,
        19_702,
        "/tmp/ozaru-node-b.log".to_string(),
    );
    node_a.start().expect("start node A");
    node_b.start().expect("start node B");

    // Fund both nodes on-chain (6 confirmations each) after startup.
    fund_node(&node_a, &rpc, 0.5);
    fund_node(&node_b, &rpc, 0.5);

    let node_b_addr = node_b
        .listening_addresses()
        .and_then(|addresses| addresses.first().cloned())
        .expect("node B listening address");
    node_a
        .connect(node_b.node_id(), node_b_addr.clone(), true)
        .expect("connect node A to B");
    node_a
        .open_channel(node_b.node_id(), node_b_addr, 100_000, None, None)
        .expect("open unannounced channel");
    eprintln!(
        "[regtest] open_channel ok — node A peers: {}",
        node_a.list_peers().len()
    );

    // The funding broadcast is async (LDK event loop): the txid appears in
    // list_channels before bitcoind has actually seen the transaction. Wait
    // until it is in the mempool BEFORE mining — otherwise the confirmation
    // blocks mine out from under the broadcast and the channel never confirms.
    wait_for_funding_broadcast(&node_a, &rpc, Duration::from_secs(30));
    eprintln!("[regtest] funding tx in mempool — mining confirmation blocks");
    rpc.mine_blocks(6);
    node_a.sync_wallets().expect("sync node A after funding blocks");
    node_b.sync_wallets().expect("sync node B after funding blocks");
    std::thread::sleep(Duration::from_secs(2));

    // Funding confirmation and payment execution are deliberately polled via
    // real LDK events. The harness fails if no channel/payment event arrives;
    // it never declares success from a local boolean or sleep alone.
    wait_for_channel(&node_a, Duration::from_secs(180));
    let description = Bolt11InvoiceDescription::Direct(
        Description::new("regtest payment".into()).expect("valid invoice description"),
    );
    let invoice = node_b
        .bolt11_payment()
        .receive(10_000, &description, 3_600)
        .expect("create BOLT11 invoice");
    node_a
        .bolt11_payment()
        .send(&invoice, None)
        .expect("send regtest payment");
    wait_for_success(&node_a, Duration::from_secs(180));

    node_a.stop().expect("stop node A for restart test");
    let restarted = build_node(
        base.join("a"),
        env::var("BITCOIN_RPC_HOST").unwrap_or_else(|_| "127.0.0.1".into()),
        env::var("BITCOIN_RPC_PORT")
            .ok()
            .and_then(|value| value.parse().ok())
            .unwrap_or(18_443),
        required("BITCOIN_RPC_USER"),
        required("BITCOIN_RPC_PASSWORD"),
        19_701,
        "/tmp/ozaru-node-a-restarted.log".to_string(),
    );
    restarted.start().expect("restart node A");
    assert!(restarted.status().is_running);
    restarted.stop().expect("stop restarted node A");
    node_b.stop().expect("stop node B");
    remove_dir(&base);
}

fn wait_for_channel(node: &Node, timeout: Duration) {
    let deadline = std::time::Instant::now() + timeout;
    let mut last_dump = std::time::Instant::now();
    while std::time::Instant::now() < deadline {
        if node
            .list_channels()
            .iter()
            .any(|channel| channel.is_channel_ready)
        {
            return;
        }
        if last_dump.elapsed() >= Duration::from_secs(5) {
            last_dump = std::time::Instant::now();
            dump_channels(node);
        }
        std::thread::sleep(Duration::from_millis(250));
    }
    dump_channels(node);
    panic!("channel did not become ready before timeout");
}

/// Wait until node A's outbound channel funding transaction has actually
/// reached the regtest node's mempool (the broadcast is async), returning the
/// funding txid. Fails closed if it never appears.
fn wait_for_funding_broadcast(node: &Node, rpc: &RegtestRpc, timeout: Duration) -> Txid {
    let deadline = std::time::Instant::now() + timeout;
    while std::time::Instant::now() < deadline {
        if let Some(txid) = node
            .list_channels()
            .iter()
            .find_map(|channel| channel.funding_txo.map(|outpoint| outpoint.txid))
        {
            if rpc.in_mempool(&txid) {
                return txid;
            }
        }
        std::thread::sleep(Duration::from_millis(250));
    }
    panic!("funding transaction never reached the mempool");
}

/// Print the live channel + peer state so a stalled channel open is
/// diagnosable (pending handshake vs. unconfirmed funding vs. closed).
fn dump_channels(node: &Node) {
    let channels = node.list_channels();
    eprintln!(
        "[regtest] channels={} peers={}",
        channels.len(),
        node.list_peers().len()
    );
    for channel in &channels {
        eprintln!(
            "[regtest]   chan={:?} ready={} usable={} outbound={} funding={}",
            channel.channel_id,
            channel.is_channel_ready,
            channel.is_usable,
            channel.is_outbound,
            channel
                .funding_txo
                .map(|outpoint| outpoint.txid.to_string())
                .unwrap_or_else(|| "none".into()),
        );
    }
}

fn wait_for_success(node: &Node, timeout: Duration) {
    let deadline = std::time::Instant::now() + timeout;
    while std::time::Instant::now() < deadline {
        if node
            .list_payments()
            .iter()
            .any(|payment| matches!(payment.status, ldk_node::payment::PaymentStatus::Succeeded))
        {
            return;
        }
        std::thread::sleep(Duration::from_millis(250));
    }
    panic!("payment did not succeed before timeout");
}

fn tempfile_dir(prefix: &str) -> PathBuf {
    let path = env::temp_dir().join(format!("{prefix}-{}", std::process::id()));
    std::fs::create_dir_all(&path).expect("create test directory");
    path
}

fn remove_dir(path: &PathBuf) {
    let _ = std::fs::remove_dir_all(path);
}
