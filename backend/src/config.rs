use std::env;

/// Application configuration loaded from environment variables.
#[derive(Clone, Debug)]
pub struct Config {
    /// Server bind address (default: 0.0.0.0:3000)
    pub host: String,
    /// Server port (default: 3000)
    pub port: u16,

    /// Arkade operator URL (default: Arkade public mainnet)
    pub arkade_server_url: String,
    /// Boltz swap API URL (default: Boltz mainnet)
    pub boltz_url: String,
}

impl Config {
    /// Load configuration from environment variables.
    pub fn from_env() -> Self {
        Self {
            host: env::var("OZARU_HOST").unwrap_or_else(|_| "0.0.0.0".into()),
            port: env::var("OZARU_PORT")
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(3000),

            arkade_server_url: env::var("ARKADE_SERVER_URL")
                .unwrap_or_else(|_| "https://ark.arkade.com".into()),
            boltz_url: env::var("BOLTZ_URL")
                .unwrap_or_else(|_| "https://boltz.arkade.com".into()),
        }
    }
}
