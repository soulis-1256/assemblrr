use std::sync::Arc;
use std::time::Duration;

use assemblrr_core::compose::{compose_file_paths, materialize_compose_files};
use assemblrr_core::docker::build_stack_status;
use assemblrr_core::services::{RadarrClient, SonarrClient};
use assemblrr_core::CoreError;
use assemblrr_protocol::{
    IndexersResponse, ServiceLogsResponse, StackActionResponse, StackStatusResponse,
    SubtitleProvidersResponse, UpdateIndexersRequest, UpdateIndexersResponse,
    UpdateSubtitleProvidersRequest, UpdateSubtitleProvidersResponse, WsEvent,
};
use axum::extract::{Path, Query, State};
use axum::Json;
use serde::Deserialize;

use crate::daemon::error::DaemonApiError;
use crate::daemon::state::{core_services_settling, AppState};

#[derive(Debug, Default, Deserialize)]
pub struct SearchQuery {
    #[serde(default)]
    pub q: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
pub struct LogsQuery {
    #[serde(default)]
    pub tail: Option<u32>,
}

pub async fn service_logs(
    State(state): State<Arc<AppState>>,
    Path(service): Path<String>,
    Query(query): Query<LogsQuery>,
) -> Result<Json<ServiceLogsResponse>, DaemonApiError> {
    let clean = service.trim();
    if clean.is_empty()
        || !clean
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_')
    {
        return Err(CoreError::Validation(format!("Invalid service name '{service}'")).into());
    }
    let tail = query.tail.unwrap_or(200).clamp(10, 2000);
    let logs = state.docker.container_logs(clean, tail).await?;
    Ok(Json(ServiceLogsResponse {
        service: clean.to_string(),
        tail,
        logs,
    }))
}

pub async fn status(State(state): State<Arc<AppState>>) -> Json<StackStatusResponse> {
    let cfg = state.current_config().await;
    let docker_available = state.docker.is_available().await;
    let rows = if docker_available {
        state.query_stack_rows(cfg.as_ref()).await
    } else {
        Vec::new()
    };
    let mut out = build_stack_status(cfg.as_ref(), docker_available, &rows);
    if docker_available
        && cfg.as_ref().is_some_and(|c| c.installed)
        && out.ready_count > 0
        && !core_services_settling(&out.services)
    {
        out.health_issues = state.collect_arr_health_issues().await;
    }
    Json(out)
}

pub async fn list_indexers(
    State(state): State<Arc<AppState>>,
    Query(query): Query<SearchQuery>,
) -> Result<Json<IndexersResponse>, DaemonApiError> {
    let Some(prowlarr) = state.prowlarr_client().await else {
        return Ok(Json(IndexersResponse {
            prowlarr_ready: false,
            enabled_count: 0,
            indexers: vec![],
        }));
    };
    match prowlarr.list_indexer_catalog(query.q.as_deref()).await {
        Ok(catalog) => Ok(Json(catalog)),
        Err(_) => Ok(Json(IndexersResponse {
            prowlarr_ready: false,
            enabled_count: 0,
            indexers: vec![],
        })),
    }
}

// These routes save a complete config. Resuming a prior snapshot would
// silently discard those writes.
fn ensure_no_pending_changes(state: &AppState) -> Result<(), DaemonApiError> {
    if assemblrr_core::setup::PendingApply::load(&state.config_path)?.is_some() {
        return Err(CoreError::Conflict("Finish pending settings changes first.".into()).into());
    }
    Ok(())
}

pub async fn update_indexers(
    State(state): State<Arc<AppState>>,
    Json(req): Json<UpdateIndexersRequest>,
) -> Result<Json<UpdateIndexersResponse>, DaemonApiError> {
    let guard = state.try_stack_write()?;
    ensure_no_pending_changes(&state)?;
    let mut cfg = state.current_config().await.ok_or_else(|| {
        CoreError::NotConfigured("Stack is not configured yet (complete setup first)".to_string())
    })?;
    let prowlarr = state.prowlarr_client().await.ok_or_else(|| {
        CoreError::NotConfigured("Prowlarr API key not found (start stack first)".to_string())
    })?;

    let result = prowlarr
        .sync_selected_indexers(&req.selected, cfg.features.byparr_enabled, true)
        .await?;

    cfg.media.selected_indexers = req.selected;
    cfg.save(&state.config_path)?;
    state.reload_config(cfg).await;
    drop(guard);

    // Give Prowlarr a moment to push indexers to Radarr & Sonarr, then align minSeeders & health
    tokio::time::sleep(Duration::from_secs(2)).await;
    if let Some(radarr) = state.radarr_direct_client().await {
        let _ = radarr.set_indexer_min_seeders(0).await;
        let _ = radarr.check_health().await;
    }
    if let Some(sonarr) = state.sonarr_direct_client().await {
        let _ = sonarr.set_indexer_min_seeders(0).await;
        let _ = sonarr.check_health().await;
    }

    // Automatically trigger searches for already-pending movies/series when new indexers are added
    if !result.added.is_empty() {
        let state_bg = state.clone();
        tokio::spawn(async move {
            let (engine, jf_key) = state_bg.request_engine_and_jf_key().await;
            engine.retry_all_pending().await;
            for delay in [2u64, 3, 4] {
                tokio::time::sleep(Duration::from_secs(delay)).await;
                let _ = engine.poll_and_broadcast(jf_key.as_deref()).await;
            }
        });
    }

    Ok(Json(result))
}

pub async fn list_subtitle_providers(
    State(state): State<Arc<AppState>>,
    Query(query): Query<SearchQuery>,
) -> Result<Json<SubtitleProvidersResponse>, DaemonApiError> {
    let Some(bazarr) = state.bazarr_client().await else {
        return Ok(Json(SubtitleProvidersResponse {
            bazarr_ready: false,
            enabled_count: 0,
            providers: vec![],
        }));
    };
    match bazarr
        .list_provider_catalog(&*state.docker, query.q.as_deref())
        .await
    {
        Ok(catalog) => Ok(Json(catalog)),
        Err(_) => Ok(Json(SubtitleProvidersResponse {
            bazarr_ready: false,
            enabled_count: 0,
            providers: vec![],
        })),
    }
}

pub async fn update_subtitle_providers(
    State(state): State<Arc<AppState>>,
    Json(req): Json<UpdateSubtitleProvidersRequest>,
) -> Result<Json<UpdateSubtitleProvidersResponse>, DaemonApiError> {
    let guard = state.try_stack_write()?;
    ensure_no_pending_changes(&state)?;
    let mut cfg = state.current_config().await.ok_or_else(|| {
        CoreError::NotConfigured("Stack is not configured yet (complete setup first)".to_string())
    })?;
    let bazarr = state.bazarr_client().await.ok_or_else(|| {
        CoreError::NotConfigured("Bazarr API key not found (start stack first)".to_string())
    })?;

    let result = bazarr.update_providers(&req.selected).await?;
    cfg.media.subtitle_providers = result.selected.clone();
    cfg.save(&state.config_path)?;
    state.reload_config(cfg).await;
    drop(guard);

    Ok(Json(result))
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
    let _guard = state.try_stack_write()?;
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
        }
        _ => return Err(CoreError::Validation(format!("Unknown stack action '{action}'")).into()),
    }

    let docker_ok = state.docker.is_available().await;
    let rows = state.query_stack_rows(Some(&cfg)).await;
    let mut status = build_stack_status(Some(&cfg), docker_ok, &rows);
    let settling = core_services_settling(&status.services);

    if docker_ok && matches!(action, "start" | "restart") {
        if !settling && status.ready_count > 0 {
            state.refresh_arr_health().await;
            tokio::time::sleep(Duration::from_secs(1)).await;
            status.health_issues = state.collect_arr_health_issues().await;
        } else {
            // Let containers finish booting before asking Radarr/Sonarr for health
            // alerts so transient startup connectivity errors never flash as warnings.
            let state_bg = state.clone();
            tokio::spawn(async move {
                for _ in 0..30 {
                    tokio::time::sleep(Duration::from_secs(2)).await;
                    let cfg_now = state_bg.current_config().await;
                    let ok = state_bg.docker.is_available().await;
                    if !ok {
                        return;
                    }
                    let rows_now = state_bg.query_stack_rows(cfg_now.as_ref()).await;
                    let mut st = build_stack_status(cfg_now.as_ref(), ok, &rows_now);
                    if !core_services_settling(&st.services) {
                        if st.ready_count > 0 {
                            state_bg.refresh_arr_health().await;
                            tokio::time::sleep(Duration::from_secs(2)).await;
                            st.health_issues = state_bg.collect_arr_health_issues().await;
                        }
                        state_bg.events.publish(WsEvent::StackHealth {
                            services: st.services,
                            health_issues: st.health_issues,
                        });
                        return;
                    }
                    state_bg.events.publish(WsEvent::StackHealth {
                        services: st.services,
                        health_issues: Vec::new(),
                    });
                }
            });
        }
    }

    state.events.publish(WsEvent::StackHealth {
        services: status.services.clone(),
        health_issues: status.health_issues.clone(),
    });

    let human_msg = match action {
        "start" => "Services started".to_string(),
        "stop" => "Services stopped".to_string(),
        "restart" => "Services restarted".to_string(),
        other => format!("Stack {other} completed"),
    };

    Ok(Json(StackActionResponse {
        action: action.to_string(),
        ok: true,
        message: human_msg,
        status,
    }))
}
