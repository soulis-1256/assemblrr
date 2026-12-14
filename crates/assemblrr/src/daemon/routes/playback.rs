use std::sync::Arc;

use assemblrr_core::CoreError;
use assemblrr_protocol::{
    PlaybackInfoResponse, PlaybackProgressRequest, PlaybackProgressResponse,
};
use axum::extract::{Path, State};
use axum::http::HeaderMap;
use axum::Json;

use crate::daemon::error::DaemonApiError;
use crate::daemon::state::AppState;

async fn require_jellyfin_token(
    state: &AppState,
    headers: &HeaderMap,
) -> Result<(Option<String>, String), CoreError> {
    let user_id = headers
        .get("x-jellyfin-user-id")
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned);

    let header_token = headers
        .get("x-jellyfin-token")
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned);

    let token = match header_token {
        Some(t) => t,
        None => state
            .current_config()
            .await
            .and_then(|c| c.read_jellyfin_api_key())
            .ok_or_else(|| {
                CoreError::Unauthorized(
                    "Jellyfin session token required (log in via /v1/auth/login)".to_string(),
                )
            })?,
    };

    Ok((user_id, token))
}

pub async fn get_playback_info(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(jellyfin_id): Path<String>,
) -> Result<Json<PlaybackInfoResponse>, DaemonApiError> {
    let (user_id, token) = require_jellyfin_token(&state, &headers).await?;
    let engine = state.playback_engine().await;
    let info = engine
        .get_playback_info(&jellyfin_id, user_id.as_deref(), &token)
        .await?;
    Ok(Json(info))
}

pub async fn report_progress(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(jellyfin_id): Path<String>,
    Json(req): Json<PlaybackProgressRequest>,
) -> Result<Json<PlaybackProgressResponse>, DaemonApiError> {
    let (_, token) = require_jellyfin_token(&state, &headers).await?;
    let engine = state.playback_engine().await;
    let res = engine.report_progress(&jellyfin_id, &token, &req).await?;
    Ok(Json(res))
}
