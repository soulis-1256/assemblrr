use std::path::PathBuf;
use std::time::Duration;

use assemblrr_core::config::read_trimmed_file;
use assemblrr_protocol::{
    ApiErrorResponse, ApplySetupRequest, ApplySetupResponse, CancelRequestResponse,
    DaemonInfoResponse, DownloadsResponse, HealthResponse, IndexersResponse,
    PendingRequestsResponse, ResumeSetupRequest, RetrySearchResponse, ServiceLogsResponse,
    SetupAnswers, SetupSchemaResponse, SetupStatus, StackActionResponse, StackStatusResponse,
    SubtitleProvidersResponse, TransferLimits, UpdateIndexersRequest, UpdateIndexersResponse,
    UpdateSubtitleProvidersRequest, UpdateSubtitleProvidersResponse, VerifyStepRequest,
    VerifyStepResponse, WsEvent,
};
use futures_util::StreamExt;
use reqwest::Client;
use serde::de::DeserializeOwned;
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::header::{HeaderName, HeaderValue, AUTHORIZATION, USER_AGENT};
use tokio_tungstenite::tungstenite::Message;

const TUI_USER_AGENT: &str = concat!("assemblrr-tui/", env!("CARGO_PKG_VERSION"));

/// Thin HTTP client for communicating with `assemblrr daemon` on `127.0.0.1:<port>`.
#[derive(Clone)]
pub struct DaemonClient {
    http: Client,
    long_http: Client,
    base_url: String,
    port: u16,
    state_dir: PathBuf,
    fallback_token: String,
}

impl DaemonClient {
    pub fn new(port: u16, state_dir: PathBuf, initial_token: String) -> Result<Self, String> {
        let http = Client::builder()
            .no_proxy()
            .user_agent(TUI_USER_AGENT)
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_secs(3))
            .timeout(Duration::from_secs(30))
            .build()
            .map_err(|e| e.to_string())?;
        let long_http = Client::builder()
            .no_proxy()
            .user_agent(TUI_USER_AGENT)
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_secs(3))
            .timeout(Duration::from_secs(300))
            .build()
            .map_err(|e| e.to_string())?;
        Ok(Self {
            http,
            long_http,
            base_url: format!("http://127.0.0.1:{port}"),
            port,
            state_dir,
            fallback_token: initial_token,
        })
    }

    pub fn port(&self) -> u16 {
        self.port
    }

    pub fn state_dir(&self) -> &PathBuf {
        &self.state_dir
    }

    /// Reads the latest token from disk so a daemon restart does not strand the TUI.
    pub fn current_token(&self) -> String {
        read_trimmed_file(&self.state_dir.join("daemon.token"))
            .unwrap_or_else(|| self.fallback_token.clone())
    }

    async fn decode<T: DeserializeOwned>(resp: reqwest::Response) -> Result<T, String> {
        let status = resp.status();
        if status.is_success() {
            return resp
                .json::<T>()
                .await
                .map_err(|e| format!("Invalid daemon response: {e}"));
        }
        let body = resp.text().await.unwrap_or_default();
        if let Ok(api_err) = serde_json::from_str::<ApiErrorResponse>(&body) {
            return Err(api_err.message);
        }
        if body.trim().is_empty() {
            Err(format!("Daemon returned HTTP {status}"))
        } else {
            Err(format!(
                "Daemon returned HTTP {status}: {}",
                body.trim().chars().take(180).collect::<String>()
            ))
        }
    }

    async fn get<T: DeserializeOwned>(&self, path: &str) -> Result<T, String> {
        let resp = self
            .http
            .get(format!("{}{path}", self.base_url))
            .bearer_auth(self.current_token())
            .send()
            .await
            .map_err(|e| format!("Daemon unreachable: {e}"))?;
        Self::decode(resp).await
    }

    pub async fn health(&self, quick: bool) -> Result<HealthResponse, String> {
        let q = if quick { "?quick=true" } else { "" };
        let resp = self
            .http
            .get(format!("{}/v1/health{q}", self.base_url))
            .send()
            .await
            .map_err(|e| format!("Daemon unreachable: {e}"))?;
        Self::decode(resp).await
    }

    pub async fn daemon_info(&self) -> Result<DaemonInfoResponse, String> {
        self.get("/v1/daemon/info").await
    }

    pub async fn setup_schema(&self) -> Result<SetupSchemaResponse, String> {
        self.get("/v1/setup/schema").await
    }

    pub async fn setup_status(&self) -> Result<SetupStatus, String> {
        self.get("/v1/setup/status").await
    }

    pub async fn verify_step(
        &self,
        step_id: &str,
        answers: SetupAnswers,
    ) -> Result<VerifyStepResponse, String> {
        let resp = self
            .http
            .post(format!("{}/v1/setup/verify/{step_id}", self.base_url))
            .bearer_auth(self.current_token())
            .json(&VerifyStepRequest { answers })
            .send()
            .await
            .map_err(|e| format!("Verify request failed: {e}"))?;
        Self::decode(resp).await
    }

    pub async fn apply_setup(
        &self,
        answers: SetupAnswers,
        replace_id: Option<String>,
    ) -> Result<ApplySetupResponse, String> {
        let resp = self
            .http
            .post(format!("{}/v1/setup/apply", self.base_url))
            .bearer_auth(self.current_token())
            .json(&ApplySetupRequest {
                answers,
                start_stack: Some(true),
                replace_id,
            })
            .send()
            .await
            .map_err(|e| format!("Setup apply failed: {e}"))?;
        Self::decode(resp).await
    }

    pub async fn resume_setup(&self, id: String) -> Result<ApplySetupResponse, String> {
        let resp = self
            .http
            .post(format!("{}/v1/setup/resume", self.base_url))
            .bearer_auth(self.current_token())
            .json(&ResumeSetupRequest { id })
            .send()
            .await
            .map_err(|e| format!("Resume failed: {e}"))?;
        Self::decode(resp).await
    }

    pub async fn stack_status(&self) -> Result<StackStatusResponse, String> {
        self.get("/v1/stack/status").await
    }

    pub async fn stack_action(&self, action: &str) -> Result<StackActionResponse, String> {
        let resp = self
            .long_http
            .post(format!("{}/v1/stack/{action}", self.base_url))
            .bearer_auth(self.current_token())
            .send()
            .await
            .map_err(|e| format!("Stack {action} failed: {e}"))?;
        Self::decode(resp).await
    }

    pub async fn service_logs(
        &self,
        service: &str,
        tail: u32,
    ) -> Result<ServiceLogsResponse, String> {
        self.get(&format!("/v1/stack/logs/{service}?tail={tail}"))
            .await
    }

    pub async fn list_indexers(&self, query: Option<&str>) -> Result<IndexersResponse, String> {
        let path = match query.map(str::trim).filter(|s| !s.is_empty()) {
            Some(q) => format!("/v1/stack/indexers?q={}", urlencoding::encode(q)),
            None => "/v1/stack/indexers".to_string(),
        };
        self.get(&path).await
    }

    pub async fn update_indexers(
        &self,
        selected: Vec<String>,
    ) -> Result<UpdateIndexersResponse, String> {
        let resp = self
            .long_http
            .put(format!("{}/v1/stack/indexers", self.base_url))
            .bearer_auth(self.current_token())
            .json(&UpdateIndexersRequest { selected })
            .send()
            .await
            .map_err(|e| format!("Update indexers failed: {e}"))?;
        Self::decode(resp).await
    }

    pub async fn list_subtitle_providers(
        &self,
        query: Option<&str>,
    ) -> Result<SubtitleProvidersResponse, String> {
        let path = match query.map(str::trim).filter(|s| !s.is_empty()) {
            Some(q) => format!(
                "/v1/stack/subtitle-providers?q={}",
                urlencoding::encode(q)
            ),
            None => "/v1/stack/subtitle-providers".to_string(),
        };
        self.get(&path).await
    }

    pub async fn update_subtitle_providers(
        &self,
        selected: Vec<String>,
    ) -> Result<UpdateSubtitleProvidersResponse, String> {
        let resp = self
            .http
            .put(format!("{}/v1/stack/subtitle-providers", self.base_url))
            .bearer_auth(self.current_token())
            .json(&UpdateSubtitleProvidersRequest { selected })
            .send()
            .await
            .map_err(|e| format!("Update subtitle providers failed: {e}"))?;
        Self::decode(resp).await
    }

    pub async fn list_downloads(&self) -> Result<DownloadsResponse, String> {
        self.get("/v1/downloads").await
    }

    pub async fn get_transfer_limits(&self) -> Result<TransferLimits, String> {
        self.get("/v1/downloads/limits").await
    }

    pub async fn set_transfer_limits(&self, limits: TransferLimits) -> Result<TransferLimits, String> {
        let resp = self
            .http
            .put(format!("{}/v1/downloads/limits", self.base_url))
            .bearer_auth(self.current_token())
            .json(&limits)
            .send()
            .await
            .map_err(|e| format!("Save transfer limits failed: {e}"))?;
        Self::decode(resp).await
    }

    pub async fn list_requests(&self) -> Result<PendingRequestsResponse, String> {
        self.get("/v1/requests").await
    }

    pub async fn retry_pending(&self, id: &str) -> Result<RetrySearchResponse, String> {
        let resp = self
            .http
            .post(format!(
                "{}/v1/requests/{}/search",
                self.base_url,
                urlencoding::encode(id)
            ))
            .bearer_auth(self.current_token())
            .send()
            .await
            .map_err(|e| format!("Retry search failed: {e}"))?;
        Self::decode(resp).await
    }

    pub async fn cancel_request(&self, id: &str) -> Result<CancelRequestResponse, String> {
        let resp = self
            .http
            .delete(format!(
                "{}/v1/requests/{}",
                self.base_url,
                urlencoding::encode(id)
            ))
            .bearer_auth(self.current_token())
            .send()
            .await
            .map_err(|e| format!("Cancel failed: {e}"))?;
        Self::decode(resp).await
    }
}

#[derive(Debug, Clone)]
pub enum WsConnectionEvent {
    Connected,
    Disconnected,
    Event(WsEvent),
}

/// Maintains a background WebSocket connection to `/v1/events` with automatic reconnect.
pub fn spawn_ws_listener(
    client: DaemonClient,
    tx: mpsc::UnboundedSender<WsConnectionEvent>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut backoff_ms = 500u64;
        loop {
            let ws_url = format!("ws://127.0.0.1:{}/v1/events", client.port());
            let token = client.current_token();
            let mut connected_once = false;
            if let Ok(mut req) = ws_url.into_client_request() {
                if let Ok(val) = HeaderValue::from_str(&format!("Bearer {token}")) {
                    req.headers_mut().insert(AUTHORIZATION, val);
                }
                if let Ok(val) = HeaderValue::from_str(TUI_USER_AGENT) {
                    req.headers_mut().insert(USER_AGENT, val);
                }
                req.headers_mut().insert(
                    HeaderName::from_static("x-assemblrr-client"),
                    HeaderValue::from_static("assemblrr-tui"),
                );
                if let Ok((ws_stream, _)) = tokio_tungstenite::connect_async(req).await {
                    connected_once = true;
                    backoff_ms = 500;
                    if tx.send(WsConnectionEvent::Connected).is_err() {
                        break;
                    }
                    let (_, mut read) = ws_stream.split();
                    while let Some(msg) = read.next().await {
                        match msg {
                            Ok(Message::Text(text)) => {
                                if let Ok(ev) = serde_json::from_str::<WsEvent>(&text) {
                                    if tx.send(WsConnectionEvent::Event(ev)).is_err() {
                                        return;
                                    }
                                }
                            }
                            Ok(Message::Close(_)) | Err(_) => break,
                            _ => {}
                        }
                    }
                }
            }
            if connected_once && tx.send(WsConnectionEvent::Disconnected).is_err() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(backoff_ms)).await;
            backoff_ms = (backoff_ms * 2).min(4000);
        }
    })
}
