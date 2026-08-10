use std::env;

/// Application configuration loaded from environment variables.
#[derive(Clone, Debug)]
pub struct Config {
    /// Server bind address (default: 127.0.0.1:3000; use OZARU_HOST explicitly for LAN access).
    pub host: String,
    /// Server port (default: 3000)
    pub port: u16,

    /// Arkade operator URL (default: Arkade public mainnet)
    pub arkade_server_url: String,
    /// Boltz swap API URL retained only by the legacy adapter.
    pub boltz_url: String,
    /// Native LDK network. Regtest is the only safe default.
    pub lightning_network: String,
    /// Persistent directory reserved for LDK state and backups.
    pub lightning_data_dir: String,
    /// Explicit opt-in for initializing the native Lightning runtime.
    pub lightning_enabled: bool,
    /// Separate opt-in required before mainnet can ever be selected.
    pub lightning_mainnet_allowed: bool,
    /// Bitcoin Core RPC host used by ldk-node.
    pub bitcoin_rpc_host: String,
    /// Bitcoin Core RPC port used by ldk-node.
    pub bitcoin_rpc_port: u16,
    /// Bitcoin Core RPC username; absent means native startup stays disabled.
    pub bitcoin_rpc_user: Option<String>,
    /// Bitcoin Core RPC password; absent means native startup stays disabled.
    pub bitcoin_rpc_password: Option<String>,
    /// Shared secret required for native Lightning mutation endpoints.
    pub api_token: Option<String>,
    /// Legacy Arkade/Boltz routes are disabled by default during migration.
    pub legacy_routes_enabled: bool,
    /// Enable RoboSats read-only integration and durable local trade state.
    pub robosats_enabled: bool,
    /// RoboSats coordinator base URL (primary).
    pub robosats_coordinator_url: String,
    /// Additional federated RoboSats coordinators. Each entry is either a bare
    /// base URL or a `name=url` pair, e.g.
    /// `ROBOSATS_COORDINATORS="temple=http://…onion,lake=http://…onion"`.
    pub robosats_coordinators: Vec<String>,
    /// Dedicated secret used to encrypt the local RoboSats PGP key at rest.
    pub robosats_identity_key: Option<String>,
    /// Enable real custom-hash hold invoices; regtest-only until reviewed.
    pub lightning_hold_enabled: bool,
    /// Secret used to encrypt hold-invoice preimages at rest.
    pub lightning_hold_key: Option<String>,
    /// Explicit opt-in for coordinator order mutations. Capability gates still apply.
    pub robosats_mutations_enabled: bool,
    /// Enable the Quantum-Link transport adapter. It remains fail-closed until a verified Passport is connected.
    pub passport_quantum_link_enabled: bool,
}

impl Config {
    /// Load configuration from environment variables.
    pub fn from_env() -> Self {
        Self {
            host: env::var("OZARU_HOST").unwrap_or_else(|_| "127.0.0.1".into()),
            port: env::var("OZARU_PORT")
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(3000),

            arkade_server_url: env::var("ARKADE_SERVER_URL")
                .unwrap_or_else(|_| "https://ark.arkade.com".into()),
            boltz_url: env::var("BOLTZ_URL").unwrap_or_else(|_| "https://boltz.arkade.com".into()),
            lightning_network: env::var("OZARU_LIGHTNING_NETWORK")
                .unwrap_or_else(|_| "regtest".into()),
            lightning_data_dir: env::var("OZARU_LIGHTNING_DATA_DIR")
                .unwrap_or_else(|_| ".ldk-data".into()),
            lightning_enabled: env::var("OZARU_LIGHTNING_ENABLED")
                .map(|v| matches!(v.to_ascii_lowercase().as_str(), "1" | "true" | "yes"))
                .unwrap_or(false),
            lightning_mainnet_allowed: env::var("OZARU_LIGHTNING_MAINNET_ALLOWED")
                .map(|v| matches!(v.to_ascii_lowercase().as_str(), "1" | "true" | "yes"))
                .unwrap_or(false),
            bitcoin_rpc_host: env::var("BITCOIN_RPC_HOST").unwrap_or_else(|_| "127.0.0.1".into()),
            bitcoin_rpc_port: env::var("BITCOIN_RPC_PORT")
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(18_443),
            bitcoin_rpc_user: env::var("BITCOIN_RPC_USER").ok(),
            bitcoin_rpc_password: env::var("BITCOIN_RPC_PASSWORD").ok(),
            api_token: env::var("OZARU_API_TOKEN").ok().filter(|v| !v.is_empty()),
            legacy_routes_enabled: env::var("OZARU_LEGACY_ROUTES_ENABLED")
                .map(|v| matches!(v.to_ascii_lowercase().as_str(), "1" | "true" | "yes"))
                .unwrap_or(false),
            robosats_enabled: env::var("OZARU_ROBOSATS_ENABLED")
                .map(|v| matches!(v.to_ascii_lowercase().as_str(), "1" | "true" | "yes"))
                .unwrap_or(true),
            robosats_coordinator_url: env::var("ROBOSATS_COORDINATOR_URL")
                .unwrap_or_else(|_| "https://api.robosats.com".into()),
            robosats_coordinators: env::var("ROBOSATS_COORDINATORS")
                .ok()
                .map(|value| {
                    value
                        .split(',')
                        .map(|entry| entry.trim().to_string())
                        .filter(|entry| !entry.is_empty())
                        .collect()
                })
                .unwrap_or_default(),
            robosats_identity_key: env::var("OZARU_ROBOSATS_IDENTITY_KEY")
                .ok()
                .filter(|value| !value.is_empty()),
            lightning_hold_enabled: env::var("OZARU_LIGHTNING_HOLD_ENABLED")
                .map(|v| matches!(v.to_ascii_lowercase().as_str(), "1" | "true" | "yes"))
                .unwrap_or(false),
            lightning_hold_key: env::var("OZARU_LIGHTNING_HOLD_KEY")
                .ok()
                .filter(|value| !value.is_empty()),
            robosats_mutations_enabled: env::var("OZARU_ROBOSATS_MUTATIONS_ENABLED")
                .map(|v| matches!(v.to_ascii_lowercase().as_str(), "1" | "true" | "yes"))
                .unwrap_or(false),
            passport_quantum_link_enabled: env::var("OZARU_PASSPORT_QUANTUM_LINK_ENABLED")
                .map(|v| matches!(v.to_ascii_lowercase().as_str(), "1" | "true" | "yes"))
                .unwrap_or(false),
        }
    }
}
