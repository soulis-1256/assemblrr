use std::sync::Arc;

use assemblrr_core::setup::{
    apply_setup as core_apply_setup, build_setup_schema, run_preflight,
    verify_step as core_verify_step,
};
use assemblrr_protocol::{
    ApplySetupRequest, ApplySetupResponse, SetupSchemaResponse, VerifyStepRequest,
    VerifyStepResponse, WsEvent,
};
use axum::extract::{Path, Query, State};
use axum::Json;
use serde::Deserialize;

use crate::daemon::error::DaemonApiError;
use crate::daemon::state::AppState;

#[derive(Deserialize, Default)]
pub struct SchemaQuery {
    #[serde(default)]
    pub mode: Option<String>,
}

pub async fn get_schema(
    State(state): State<Arc<AppState>>,
    Query(q): Query<SchemaQuery>,
) -> Json<SetupSchemaResponse> {
    let preflight = run_preflight(state.docker.as_ref()).await;
    let existing = state.current_config().await;
    let cli_mode = q.mode.as_deref() == Some("cli");
    Json(build_setup_schema(preflight, existing.as_ref(), cli_mode))
}

pub async fn verify_step(
    State(state): State<Arc<AppState>>,
    Path(step): Path<String>,
    Json(req): Json<VerifyStepRequest>,
) -> Json<VerifyStepResponse> {
    let preflight = run_preflight(state.docker.as_ref()).await;
    let existing = state.current_config().await;
    let schema = build_setup_schema(preflight, existing.as_ref(), false);
    Json(core_verify_step(&step, &schema, &req.answers, state.docker.as_ref()).await)
}

pub async fn apply_setup(
    State(state): State<Arc<AppState>>,
    Json(req): Json<ApplySetupRequest>,
) -> Result<Json<ApplySetupResponse>, DaemonApiError> {
    let Ok(guard) = state.setup_lock.clone().try_lock_owned() else {
        return Ok(Json(ApplySetupResponse {
            accepted: true,
            already_running: true,
            message: "Setup is already in progress; follow /v1/events for live status".to_string(),
        }));
    };

    let preflight = run_preflight(state.docker.as_ref()).await;
    let existing = state.current_config().await;
    let schema = build_setup_schema(preflight, existing.as_ref(), false);

    // Validate synchronously so clients get instant 422 feedback on invalid answers
    let errs = assemblrr_core::setup::validate_answers(&schema, &req.answers, None);
    if !errs.is_empty() {
        return Err(assemblrr_core::CoreError::FieldValidation(errs).into());
    }

    let start_stack = req.start_stack.unwrap_or(true);
    let state_clone = state.clone();
    tokio::spawn(async move {
        let _lock = guard;
        match core_apply_setup(
            &state_clone.config_path,
            &schema,
            &req.answers,
            existing.as_ref(),
            start_stack,
            state_clone.docker.as_ref(),
            &state_clone.events,
        )
        .await
        {
            Ok(new_cfg) => {
                state_clone.reload_config(new_cfg).await;
            }
            Err(err) => {
                state_clone.events.publish(WsEvent::SetupError {
                    message: err.to_string(),
                });
            }
        }
    });

    Ok(Json(ApplySetupResponse {
        accepted: true,
        already_running: false,
        message: "Setup apply started; follow /v1/events for live progress".to_string(),
    }))
}
