use crate::robosats::auth::{RobotAuth, RobotAuthError};
use reqwest::{Client, Proxy, StatusCode};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use thiserror::Error;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RoboSatsOrderbook {
    pub raw: Value,
}

impl RoboSatsOrderbook {
    /// Return the coordinator's buy-side offers without assuming the exact
    /// shape of individual order records. RoboSats has added fields over time;
    /// callers can inspect each JSON object while this boundary remains stable.
    pub fn asks(&self) -> Vec<&Value> {
        self.raw
            .get("asks")
            .and_then(Value::as_array)
            .map(|orders| orders.iter().collect())
            .unwrap_or_default()
    }

    /// Return the coordinator's sell-side offers.
    pub fn bids(&self) -> Vec<&Value> {
        self.raw
            .get("bids")
            .and_then(Value::as_array)
            .map(|orders| orders.iter().collect())
            .unwrap_or_default()
    }

    /// Return both sides in coordinator response order.
    pub fn orders(&self) -> Vec<&Value> {
        self.asks().into_iter().chain(self.bids()).collect()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MakeOrderRequest {
    #[serde(rename = "type")]
    pub order_type: u8,
    pub currency: u16,
    pub amount: Option<u64>,
    pub has_range: bool,
    pub min_amount: Option<u64>,
    pub max_amount: Option<u64>,
    pub premium: i64,
    pub payment_method: String,
    pub payment_details: String,
    pub password: String,
    pub public_duration: u32,
    pub bond_size: String,
    pub address: Option<String>,
    pub mining_fee_rate: Option<u64>,
    pub invoice: Option<String>,
    pub routing_budget_ppm: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TakeOrderRequest {
    pub action: String,
    pub password: Option<String>,
    pub amount: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InvoiceActionRequest {
    pub action: String,
    pub invoice: String,
    pub routing_budget_ppm: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AddressActionRequest {
    pub action: String,
    pub address: String,
    pub mining_fee_rate: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RoboSatsMutationResult {
    pub raw: Value,
    pub bond_invoice: Option<String>,
    pub escrow_invoice: Option<String>,
    pub status: Option<u16>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OrderAction {
    pub action: String,
    #[serde(flatten)]
    pub fields: Value,
}

#[derive(Debug, Error)]
pub enum RoboSatsClientError {
    #[error("HTTP error: {0}")]
    Http(#[from] reqwest::Error),
    #[error("coordinator returned HTTP {status}: {body}")]
    Coordinator { status: StatusCode, body: String },
    #[error("invalid coordinator URL")]
    InvalidUrl,
    #[error("robot authentication error: {0}")]
    Auth(#[from] RobotAuthError),
    #[error("JSON error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("trade mutations are disabled until hold-invoice escrow is operational")]
    MutationsDisabled,
    #[error("coordinator response did not include the expected field: {0}")]
    MissingField(&'static str),
}

#[derive(Clone)]
pub struct RoboSatsClient {
    base_url: String,
    http: Client,
    auth: RobotAuth,
    allow_mutations: bool,
}

impl RoboSatsClient {
    pub fn new(
        base_url: impl Into<String>,
        auth: RobotAuth,
        allow_mutations: bool,
    ) -> Result<Self, RoboSatsClientError> {
        let base_url = base_url.into().trim_end_matches('/').to_string();
        if !(base_url.starts_with("https://") || base_url.starts_with("http://")) {
            return Err(RoboSatsClientError::InvalidUrl);
        }
        let mut builder = Client::builder();
        if let Ok(proxy) = std::env::var("ROBOSATS_SOCKS_PROXY") {
            if !proxy.is_empty() {
                builder = builder.proxy(
                    Proxy::all(&proxy).map_err(|_| RoboSatsClientError::InvalidUrl)?,
                );
            }
        }
        let http = builder
            .build()
            .map_err(|e| RoboSatsClientError::Http(e))?;
        Ok(Self {
            http,
            base_url,
            auth,
            allow_mutations,
        })
    }

    pub fn base_url(&self) -> &str {
        &self.base_url
    }
    pub fn mutations_enabled(&self) -> bool {
        self.allow_mutations
    }
    pub fn auth_token_fingerprint(&self) -> String {
        self.auth.token_fingerprint()
    }

    pub async fn orderbook(&self) -> Result<RoboSatsOrderbook, RoboSatsClientError> {
        let response = self
            .http
            .get(format!("{}/api/book/", self.base_url))
            .send()
            .await?;
        Ok(RoboSatsOrderbook {
            raw: self.json_or_error(response).await?,
        })
    }

    pub async fn robot_info(&self) -> Result<Value, RoboSatsClientError> {
        let response = self
            .http
            .get(format!("{}/api/robot/", self.base_url))
            .header("Authorization", self.auth.authorization_header())
            .send()
            .await?;
        self.json_or_error(response).await
    }

    pub async fn make_order(
        &self,
        request: &MakeOrderRequest,
    ) -> Result<RoboSatsMutationResult, RoboSatsClientError> {
        self.require_mutations()?;
        let response = self
            .http
            .post(format!("{}/api/make/", self.base_url))
            .header("Authorization", self.auth.authorization_header())
            .json(request)
            .send()
            .await?;
        self.mutation_or_error(response).await
    }

    pub async fn order_action(
        &self,
        order_id: u64,
        action: &OrderAction,
    ) -> Result<RoboSatsMutationResult, RoboSatsClientError> {
        self.require_mutations()?;
        let response = self
            .http
            .post(format!("{}/api/order/?order_id={order_id}", self.base_url))
            .header("Authorization", self.auth.authorization_header())
            .json(action)
            .send()
            .await?;
        self.mutation_or_error(response).await
    }

    pub async fn order(&self, order_id: u64) -> Result<Value, RoboSatsClientError> {
        let response = self
            .http
            .get(format!("{}/api/order/?order_id={order_id}", self.base_url))
            .header("Authorization", self.auth.authorization_header())
            .send()
            .await?;
        self.json_or_error(response).await
    }

    pub fn require_mutations(&self) -> Result<(), RoboSatsClientError> {
        if self.allow_mutations {
            Ok(())
        } else {
            Err(RoboSatsClientError::MutationsDisabled)
        }
    }

    async fn mutation_or_error(
        &self,
        response: reqwest::Response,
    ) -> Result<RoboSatsMutationResult, RoboSatsClientError> {
        let raw = self.json_or_error(response).await?;
        Ok(RoboSatsMutationResult {
            bond_invoice: raw
                .get("bond_invoice")
                .and_then(Value::as_str)
                .map(str::to_owned),
            escrow_invoice: raw
                .get("escrow_invoice")
                .and_then(Value::as_str)
                .map(str::to_owned),
            status: raw
                .get("status")
                .and_then(Value::as_u64)
                .and_then(|value| u16::try_from(value).ok()),
            raw,
        })
    }

    async fn json_or_error(
        &self,
        response: reqwest::Response,
    ) -> Result<Value, RoboSatsClientError> {
        let status = response.status();
        let body = response.text().await?;
        if !status.is_success() {
            return Err(RoboSatsClientError::Coordinator { status, body });
        }
        Ok(serde_json::from_str(&body)?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn orderbook_accessors_tolerate_missing_sides() {
        let book = RoboSatsOrderbook {
            raw: serde_json::json!({
                "asks": [{"id": 1}],
                "bids": [{"id": 2}],
            }),
        };
        assert_eq!(book.asks().len(), 1);
        assert_eq!(book.bids().len(), 1);
        assert_eq!(book.orders().len(), 2);
        assert!(RoboSatsOrderbook {
            raw: serde_json::json!({})
        }
        .orders()
        .is_empty());
    }

    #[tokio::test]
    async fn orderbook_fixture_uses_expected_endpoint() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut request = vec![0_u8; 2048];
            let size = socket.read(&mut request).await.unwrap();
            let request = String::from_utf8_lossy(&request[..size]);
            assert!(request.starts_with("GET /api/book/ HTTP/1.1"));
            let body = r#"{"asks":[{"id":1}],"bids":[{"id":2}]}"#;
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(), body
            );
            socket.write_all(response.as_bytes()).await.unwrap();
        });
        let path = std::env::temp_dir().join(format!("ozaru-client-book-{}", std::process::id()));
        let auth = RobotAuth::open_or_generate(&path, Some("secret")).unwrap();
        let client = RoboSatsClient::new(format!("http://{address}"), auth, false).unwrap();
        let book = client.orderbook().await.unwrap();
        assert_eq!(book.orders().len(), 2);
        server.await.unwrap();
        let _ = std::fs::remove_file(path);
    }

    #[tokio::test]
    async fn robot_info_fixture_sends_token_authorization() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let path = std::env::temp_dir().join(format!("ozaru-client-robot-{}", std::process::id()));
        let auth = RobotAuth::open_or_generate(&path, Some("secret")).unwrap();
        let expected = auth.authorization_header();
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut request = vec![0_u8; 2048];
            let size = socket.read(&mut request).await.unwrap();
            let request = String::from_utf8_lossy(&request[..size]);
            assert!(request.contains("GET /api/robot/ HTTP/1.1"));
            assert!(request
                .lines()
                .any(|line| line.eq_ignore_ascii_case(&format!("authorization: {expected}"))));
            let body = r#"{"id":7}"#;
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(), body
            );
            socket.write_all(response.as_bytes()).await.unwrap();
        });
        let client = RoboSatsClient::new(format!("http://{address}"), auth, false).unwrap();
        assert_eq!(client.robot_info().await.unwrap()["id"], 7);
        server.await.unwrap();
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn mutation_gate_is_explicit() {
        let path = std::env::temp_dir().join(format!("ozaru-client-auth-{}", std::process::id()));
        let auth = RobotAuth::open_or_generate(&path, Some("secret")).unwrap();
        let client = RoboSatsClient::new("http://127.0.0.1:1", auth, false).unwrap();
        assert!(matches!(
            client.require_mutations(),
            Err(RoboSatsClientError::MutationsDisabled)
        ));
        let _ = std::fs::remove_file(path);
    }
}
