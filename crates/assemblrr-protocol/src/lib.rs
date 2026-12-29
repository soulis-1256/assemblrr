pub mod catalog;
pub mod events;
pub mod playback;
pub mod profile;
pub mod setup;
pub mod stack;

pub use catalog::*;
pub use events::*;
pub use playback::*;
pub use profile::*;
pub use setup::*;
pub use stack::*;

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct HealthResponse {
    pub version: String,
    pub installed: bool,
    pub docker_available: bool,
    pub daemon_port: u16,
    pub install_dir: Option<String>,
    pub media_dir: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ConnectedClient {
    pub id: u64,
    /// Display user/identity: Jellyfin username (e.g. "soulis") or "Local Admin".
    pub user: String,
    /// Role: "local_admin", "admin", or "user".
    pub role: String,
    /// Short client label derived from headers (e.g. "TUI", "Naelu", "Naelu Android").
    pub client: String,
    /// Peer IP address (e.g. "127.0.0.1", "192.168.1.42", "100.x.y.z").
    pub peer_ip: String,
    /// True when connected from loopback.
    pub is_local: bool,
    /// Seconds since the client connected or first became active.
    pub connected_secs: u64,
    /// Activity/transport type: "ws", "stream", or "http".
    #[serde(default)]
    pub transport: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DaemonInfoResponse {
    pub version: String,
    pub bind_addr: String,
    pub daemon_port: u16,
    #[serde(default)]
    pub lan_addresses: Vec<String>,
    #[serde(default)]
    pub uptime_secs: u64,
    #[serde(default)]
    pub clients: Vec<ConnectedClient>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct LoginRequest {
    pub username: String,
    pub password: String,
    /// Optional stable per-client device ID so multiple devices signing into
    /// the same Jellyfin user each keep their own independent session token.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device_id: Option<String>,
    /// Optional human-readable device name shown in Jellyfin Devices.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device_name: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct LoginResponse {
    pub access_token: String,
    pub user_id: String,
    pub username: String,
    pub server_id: String,
    pub jellyfin_url: String,
    #[serde(default)]
    pub is_admin: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ApiErrorResponse {
    pub code: String,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub details: Option<serde_json::Value>,
}

impl ApiErrorResponse {
    pub fn new(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            code: code.into(),
            message: message.into(),
            details: None,
        }
    }

    pub fn with_details(mut self, details: serde_json::Value) -> Self {
        self.details = Some(details);
        self
    }
}
