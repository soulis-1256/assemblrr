use std::sync::Arc;

use assemblrr_protocol::HealthResponse;
use axum::extract::State;
use axum::Json;

use crate::daemon::state::AppState;

pub async fn health(State(state): State<Arc<AppState>>) -> Json<HealthResponse> {
    let cfg = state.current_config().await;
    let docker_available = state.docker.is_available().await;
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
