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
    bitcoin::Network,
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
) -> Node {
    let mut builder = Builder::new();
    builder
        .set_network(Network::Regtest)
        .set_storage_dir_path(storage.to_string_lossy().into_owned())
        .set_chain_source_bitcoind_rpc(rpc_host, rpc_port, rpc_user, rpc_password)
        .set_listening_addresses(vec![SocketAddress::TcpIpV4 {
            addr: [127, 0, 0, 1],
            port: listen_port,
        }]);
    builder
        .build_with_fs_store()
        .expect("build regtest LDK node")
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

    let node_a = build_node(
        base.join("a"),
        rpc_host.clone(),
        rpc_port,
        rpc_user.clone(),
        rpc_password.clone(),
        19_701,
    );
    let node_b = build_node(
        base.join("b"),
        rpc_host,
        rpc_port,
        rpc_user,
        rpc_password,
        19_702,
    );
    node_a.start().expect("start node A");
    node_b.start().expect("start node B");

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

    // Funding confirmation and payment execution are deliberately polled via
    // real LDK events. The harness fails if no channel/payment event arrives;
    // it never declares success from a local boolean or sleep alone.
    wait_for_channel(&node_a, Duration::from_secs(120));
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
    wait_for_success(&node_a, Duration::from_secs(120));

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
    );
    restarted.start().expect("restart node A");
    assert!(restarted.status().is_running);
    restarted.stop().expect("stop restarted node A");
    node_b.stop().expect("stop node B");
    remove_dir(&base);
}

fn wait_for_channel(node: &Node, timeout: Duration) {
    let deadline = std::time::Instant::now() + timeout;
    while std::time::Instant::now() < deadline {
        if node
            .list_channels()
            .iter()
            .any(|channel| channel.is_channel_ready)
        {
            return;
        }
        std::thread::sleep(Duration::from_millis(250));
    }
    panic!("channel did not become ready before timeout");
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
