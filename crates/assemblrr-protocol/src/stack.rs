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
pub struct StackStatusResponse {
    pub installed: bool,
    pub docker_available: bool,
    pub ready_count: usize,
    pub total_count: usize,
    pub services: Vec<ServiceStatus>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct StackActionResponse {
    pub action: String,
    pub ok: bool,
    pub message: String,
    pub status: StackStatusResponse,
}
