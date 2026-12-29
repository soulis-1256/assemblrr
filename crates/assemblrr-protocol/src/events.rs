use serde::{Deserialize, Serialize};

use crate::{ConnectedClient, DownloadItem, MediaType, ServiceStatus, StackHealthIssue};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "type", content = "payload")]
pub enum WsEvent {
    #[serde(rename = "setup.phase")]
    SetupPhase {
        phase: String,
        message: String,
        progress_percent: u8,
    },
    #[serde(rename = "setup.service")]
    SetupService {
        service: String,
        state: String,
        detail: Option<String>,
    },
    #[serde(rename = "setup.done")]
    SetupDone {
        installed: bool,
        warnings: Vec<String>,
    },
    #[serde(rename = "setup.error")]
    SetupError { message: String },
    #[serde(rename = "stack.health")]
    StackHealth {
        services: Vec<ServiceStatus>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        health_issues: Vec<StackHealthIssue>,
    },
    #[serde(rename = "daemon.clients")]
    ClientsChanged {
        #[serde(default)]
        clients: Vec<ConnectedClient>,
    },
    #[serde(rename = "download.progress")]
    DownloadProgress { downloads: Vec<DownloadItem> },
    #[serde(rename = "library.changed")]
    LibraryChanged {},
    #[serde(rename = "media.ready")]
    MediaReady {
        media_type: MediaType,
        tmdb_id: u64,
        jellyfin_id: String,
        title: String,
    },
    #[serde(rename = "profile.changed")]
    ProfileChanged { user_id: String, scope: String },
}

impl WsEvent {
    /// True for host-infrastructure events that must only be delivered to local
    /// admin sockets (authenticated with `daemon.token` on loopback).
    pub fn is_admin_only(&self) -> bool {
        matches!(
            self,
            WsEvent::SetupPhase { .. }
                | WsEvent::SetupService { .. }
                | WsEvent::SetupDone { .. }
                | WsEvent::SetupError { .. }
                | WsEvent::StackHealth { .. }
                | WsEvent::ClientsChanged { .. }
        )
    }
}
