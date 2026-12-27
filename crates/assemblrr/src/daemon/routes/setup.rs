use std::sync::Arc;

use assemblrr_core::setup::{
    begin_setup, build_setup_schema, run_preflight, run_setup, verify_step as core_verify_step,
    PendingApply,
};
use assemblrr_core::{config::Config, CoreError};
use assemblrr_protocol::{
    ApplySetupRequest, ApplySetupResponse, ResumeSetupRequest, SetupSchemaResponse, SetupStatus,
    VerifyStepRequest, VerifyStepResponse, WsEvent,
};
use axum::extract::{Path, Query, State};
use axum::Json;
use serde::Deserialize;

use crate::daemon::error::DaemonApiError;
use crate::daemon::state::AppState;

#[derive(Deserialize, Default)]
pub struct SchemaQuery {
    #[serde(default)]
    #[allow(dead_code)]
    pub mode: Option<String>,
}

pub async fn status(
    State(state): State<Arc<AppState>>,
) -> Result<Json<SetupStatus>, DaemonApiError> {
    // Keep an idle snapshot consistent with the journal and runtime clients.
    let guard = state.setup_lock.try_read();
    let running = guard.is_err();
    let installed = state.current_config().await.is_some_and(|c| c.installed);
    let pending = PendingApply::load(&state.config_path)?.map(|job| job.status());
    Ok(Json(SetupStatus {
        running,
        installed,
        pending,
    }))
}

// After service work begins, edits should build on the intended configuration.
// Before startup succeeds, the previous settings and secrets are still in use.
async fn editing_config(state: &AppState) -> Result<Option<Config>, DaemonApiError> {
    if let Some(target) =
        PendingApply::load(&state.config_path)?.and_then(|p| p.prepared_target().cloned())
    {
        return Ok(Some(target));
    }
    Ok(state.current_config().await)
}

pub async fn get_schema(
    State(state): State<Arc<AppState>>,
    Query(_q): Query<SchemaQuery>,
) -> Result<Json<SetupSchemaResponse>, DaemonApiError> {
    let preflight = run_preflight(state.docker.as_ref()).await;
    let existing = editing_config(&state).await?;
    Ok(Json(build_setup_schema(preflight, existing.as_ref(), false)))
}

pub async fn verify_step(
    State(state): State<Arc<AppState>>,
    Path(step): Path<String>,
    Json(req): Json<VerifyStepRequest>,
) -> Result<Json<VerifyStepResponse>, DaemonApiError> {
    // Avoid spawning docker/df preflight subprocesses on every wizard step;
    // `core_verify_step` only inspects Docker when verifying an enabled VPN.
    let preflight = assemblrr_protocol::PreflightReport {
        docker_available: false,
        docker_compose_available: false,
        detected_gpu: "none".to_string(),
        disks: Vec::new(),
        timezone: "UTC".to_string(),
        default_install_dir: Config::default_install_dir().display().to_string(),
        default_media_dir: Config::default_media_dir().display().to_string(),
    };
    let existing = editing_config(&state).await?;
    let schema = build_setup_schema(preflight, existing.as_ref(), false);
    Ok(Json(
        core_verify_step(&step, &schema, &req.answers, state.docker.as_ref()).await,
    ))
}

pub async fn apply_setup(
    State(state): State<Arc<AppState>>,
    Json(req): Json<ApplySetupRequest>,
) -> Result<Json<ApplySetupResponse>, DaemonApiError> {
    start(state, Request::Apply(req)).await
}

pub async fn resume(
    State(state): State<Arc<AppState>>,
    Json(req): Json<ResumeSetupRequest>,
) -> Result<Json<ApplySetupResponse>, DaemonApiError> {
    start(state, Request::Resume(req)).await
}

enum Request {
    Apply(ApplySetupRequest),
    Resume(ResumeSetupRequest),
}

async fn start(
    state: Arc<AppState>,
    request: Request,
) -> Result<Json<ApplySetupResponse>, DaemonApiError> {
    let stack_guard = match state.try_stack_write() {
        Ok(guard) => guard,
        Err(_) if state.setup_lock.try_read().is_err() => {
            return Ok(Json(ApplySetupResponse {
                accepted: true,
                already_running: true,
                message: "Setup is already in progress; follow /v1/events for live status"
                    .to_string(),
            }));
        }
        Err(err) => return Err(err.into()),
    };

    let (job, start_stack, apply_guard) = match request {
        Request::Resume(req) => {
            let job = PendingApply::load(&state.config_path)?
                .filter(|p| p.id() == req.id)
                .ok_or_else(|| {
                    CoreError::Conflict(
                        "The pending configuration has changed. Refresh settings and try again."
                            .into(),
                    )
                })?;
            (job, true, state.setup_lock.clone().write_owned().await)
        }
        Request::Apply(req) => {
            let preflight = run_preflight(state.docker.as_ref()).await;
            let existing = editing_config(&state).await?;
            let schema = build_setup_schema(preflight, existing.as_ref(), false);
            let start_stack = req.start_stack.unwrap_or(true);
            let guard = state.setup_lock.clone().write_owned().await;
            let job = begin_setup(
                &state.config_path,
                &schema,
                &req.answers,
                existing.as_ref(),
                start_stack,
                req.replace_id.as_deref(),
            )?;
            (job, start_stack, guard)
        }
    };
    tokio::spawn(async move {
        let result = run_setup(
            &state.config_path,
            job,
            start_stack,
            state.docker.as_ref(),
            &state.events,
        )
        .await;
        let event = match result {
            Ok((new_cfg, warnings)) => {
                state.reload_config(new_cfg).await;
                WsEvent::SetupDone {
                    installed: true,
                    warnings,
                }
            }
            Err(err) => WsEvent::SetupError {
                message: err.to_string(),
            },
        };
        // A client can immediately reload the schema or save another change.
        drop(apply_guard);
        state.events.publish(event);
        drop(stack_guard);
    });

    Ok(Json(ApplySetupResponse {
        accepted: true,
        already_running: false,
        message: "Setup apply started; follow /v1/events for live progress".to_string(),
    }))
}
