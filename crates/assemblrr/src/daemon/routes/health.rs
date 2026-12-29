use std::sync::Arc;

use assemblrr_protocol::{DaemonInfoResponse, HealthResponse};
use axum::extract::{Query, State};
use axum::Json;
use serde::Deserialize;
use serde_json::{json, Value};

use crate::daemon::error::DaemonApiError;
use crate::daemon::state::AppState;

#[derive(Deserialize, Default)]
pub struct HealthQuery {
    /// When true, skip probing `docker info` so lightweight CLI checks never
    /// wake socket-activated `docker.socket`.
    #[serde(default)]
    pub quick: bool,
}

pub async fn health(
    State(state): State<Arc<AppState>>,
    Query(query): Query<HealthQuery>,
) -> Json<HealthResponse> {
    let cfg = state.current_config().await;
    let docker_available = if query.quick {
        false
    } else {
        state.docker.is_available().await
    };
    Json(HealthResponse {
        version: env!("CARGO_PKG_VERSION").to_string(),
        installed: cfg.as_ref().map(|c| c.installed).unwrap_or(false),
        docker_available,
        daemon_port: state.port,
        install_dir: cfg
            .as_ref()
            .map(|c| c.paths.install_dir.display().to_string()),
        media_dir: cfg
            .as_ref()
            .map(|c| c.paths.media_dir.display().to_string()),
    })
}

/// Authenticated lightweight ping verifying `daemon.token` without touching Docker.
pub async fn daemon_ping(State(state): State<Arc<AppState>>) -> Json<Value> {
    let cfg = state.current_config().await;
    Json(json!({
        "ok": true,
        "version": env!("CARGO_PKG_VERSION"),
        "daemon_port": state.port,
        "installed": cfg.as_ref().map(|c| c.installed).unwrap_or(false),
    }))
}

/// Authenticated local-admin daemon runtime overview (bind address, reachable LAN
/// addresses, uptime, and currently connected/active clients).
pub async fn daemon_info(State(state): State<Arc<AppState>>) -> Json<DaemonInfoResponse> {
    Json(DaemonInfoResponse {
        version: env!("CARGO_PKG_VERSION").to_string(),
        bind_addr: state.bind_ip.to_string(),
        daemon_port: state.port,
        lan_addresses: state.lan_addresses(),
        uptime_secs: state.uptime_secs(),
        clients: state.connected_clients_snapshot(),
    })
}

/// Authenticated graceful shutdown trigger used by `assemblrr daemon stop`.
pub async fn daemon_shutdown(
    State(state): State<Arc<AppState>>,
) -> Result<Json<Value>, DaemonApiError> {
    // Setup runs outside the HTTP request. Graceful HTTP shutdown alone
    // would drop its task halfway through updating the stack.
    state.request_shutdown()?;
    Ok(Json(json!({
        "ok": true,
        "message": "assemblrr daemon shutting down",
    })))
}
