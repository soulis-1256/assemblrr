use std::sync::Arc;

use assemblrr_core::compose::{compose_file_paths, materialize_compose_files};
use assemblrr_core::docker::build_stack_status;
use assemblrr_core::CoreError;
use assemblrr_protocol::{StackActionResponse, StackStatusResponse, WsEvent};
use axum::extract::State;
use axum::Json;

use crate::daemon::error::DaemonApiError;
use crate::daemon::state::AppState;

pub async fn status(State(state): State<Arc<AppState>>) -> Json<StackStatusResponse> {
    let cfg = state.current_config().await;
    let docker_available = state.docker.is_available().await;
    let rows = if docker_available {
        state.query_stack_rows(cfg.as_ref()).await
    } else {
        Vec::new()
    };
    Json(build_stack_status(cfg.as_ref(), docker_available, &rows))
}

pub async fn start(
    State(state): State<Arc<AppState>>,
) -> Result<Json<StackActionResponse>, DaemonApiError> {
    stack_action(state, "start").await
}

pub async fn stop(
    State(state): State<Arc<AppState>>,
) -> Result<Json<StackActionResponse>, DaemonApiError> {
    stack_action(state, "stop").await
}

pub async fn restart(
    State(state): State<Arc<AppState>>,
) -> Result<Json<StackActionResponse>, DaemonApiError> {
    stack_action(state, "restart").await
}

async fn stack_action(
    state: Arc<AppState>,
    action: &str,
) -> Result<Json<StackActionResponse>, DaemonApiError> {
    let _guard = state.setup_lock.lock().await;
    let cfg = state.current_config().await.ok_or_else(|| {
        CoreError::NotConfigured("Stack is not configured yet (complete setup first)".to_string())
    })?;

    let mut files = compose_file_paths(&cfg);
    if !files.iter().all(|f| f.exists()) {
        files = materialize_compose_files(&cfg)?;
    }

    match action {
        "start" => {
            state
                .docker
                .compose_up(&cfg.paths.install_dir, &files, &[])
                .await?;
            // Refresh Radarr/Sonarr health checks after start so transient boot alerts clear
            let clients = state.clients.read().await;
            if let Some(radarr) = &clients.radarr {
                let _ = radarr.check_health().await;
            }
            if let Some(sonarr) = &clients.sonarr {
                let _ = sonarr.check_health().await;
            }
        }
        "stop" => {
            state
                .docker
                .compose_stop(&cfg.paths.install_dir, &files)
                .await?;
        }
        "restart" => {
            state
                .docker
                .compose_restart(&cfg.paths.install_dir, &files)
                .await?;
            let clients = state.clients.read().await;
            if let Some(radarr) = &clients.radarr {
                let _ = radarr.check_health().await;
            }
            if let Some(sonarr) = &clients.sonarr {
                let _ = sonarr.check_health().await;
            }
        }
        _ => return Err(CoreError::Validation(format!("Unknown stack action '{action}'")).into()),
    }

    let docker_ok = state.docker.is_available().await;
    let rows = state.query_stack_rows(Some(&cfg)).await;
    let status = build_stack_status(Some(&cfg), docker_ok, &rows);
    state.events.publish(WsEvent::StackHealth {
        services: status.services.clone(),
    });

    Ok(Json(StackActionResponse {
        action: action.to_string(),
        ok: true,
        message: format!("Stack {action} completed"),
        status,
    }))
}
