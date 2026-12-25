use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ServiceStatus {
    pub id: String,
    pub name: String,
    pub state: String,
    pub health: Option<String>,
    pub ready: bool,
    pub ui_url: Option<String>,
    pub detail: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct StackHealthIssue {
    pub service: String,
    pub severity: String,
    pub message: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct StackStatusResponse {
    pub installed: bool,
    pub docker_available: bool,
    pub ready_count: usize,
    pub total_count: usize,
    pub services: Vec<ServiceStatus>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub health_issues: Vec<StackHealthIssue>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct StackActionResponse {
    pub action: String,
    pub ok: bool,
    pub message: String,
    pub status: StackStatusResponse,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct IndexerEntry {
    pub name: String,
    pub privacy: String,
    pub protocol: String,
    pub enabled: bool,
    pub configured: bool,
    pub id: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct IndexersResponse {
    pub prowlarr_ready: bool,
    pub enabled_count: usize,
    pub indexers: Vec<IndexerEntry>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct UpdateIndexersRequest {
    pub selected: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct UpdateIndexersResponse {
    pub added: Vec<String>,
    pub removed: Vec<String>,
    pub warnings: Vec<String>,
    pub enabled_count: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SubtitleProviderEntry {
    pub name: String,
    pub enabled: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SubtitleProvidersResponse {
    pub bazarr_ready: bool,
    pub enabled_count: usize,
    pub providers: Vec<SubtitleProviderEntry>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct UpdateSubtitleProvidersRequest {
    pub selected: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct UpdateSubtitleProvidersResponse {
    pub enabled_count: usize,
    pub selected: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ServiceLogsResponse {
    pub service: String,
    pub tail: u32,
    pub logs: String,
}

