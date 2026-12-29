use std::sync::Arc;

use assemblrr_core::playback::PlaybackOptions;
use assemblrr_core::CoreError;
use assemblrr_protocol::{
    PlaybackInfoResponse, PlaybackProgressRequest, PlaybackProgressResponse,
};
use axum::extract::{Extension, Path, Query, State};
use axum::http::HeaderMap;
use axum::Json;
use serde::Deserialize;

use crate::daemon::auth::{resolve_media_base_url, CinemaAuth};
use crate::daemon::error::DaemonApiError;
use crate::daemon::state::AppState;

#[derive(Debug, Default, Deserialize)]
pub struct PlaybackQuery {
    pub max_bitrate: Option<u64>,
    pub audio_stream_index: Option<i32>,
    pub subtitle_stream_index: Option<i32>,
}

fn require_jf_token(auth: &CinemaAuth) -> Result<(Option<&str>, &str), CoreError> {
    let token = auth
        .jf_token
        .as_deref()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            CoreError::Unauthorized(
                "Jellyfin session token required (log in via /v1/auth/login)".to_string(),
            )
        })?;
    Ok((auth.user_id.as_deref(), token))
}

pub async fn get_playback_info(
    State(state): State<Arc<AppState>>,
    Extension(auth): Extension<CinemaAuth>,
    headers: HeaderMap,
    Path(jellyfin_id): Path<String>,
    Query(query): Query<PlaybackQuery>,
) -> Result<Json<PlaybackInfoResponse>, DaemonApiError> {
    let (user_id, token) = require_jf_token(&auth)?;
    let media_base = resolve_media_base_url(&state, &headers, auth.is_loopback).await;
    let engine = state.playback_engine(media_base).await;
    let options = PlaybackOptions {
        max_bitrate: query.max_bitrate,
        audio_stream_index: query.audio_stream_index,
        subtitle_stream_index: query.subtitle_stream_index,
    };
    let info = engine
        .get_playback_info_with_options(&jellyfin_id, user_id, token, &options)
        .await?;
    Ok(Json(info))
}

pub async fn report_progress(
    State(state): State<Arc<AppState>>,
    Extension(auth): Extension<CinemaAuth>,
    Path(jellyfin_id): Path<String>,
    Json(req): Json<PlaybackProgressRequest>,
) -> Result<Json<PlaybackProgressResponse>, DaemonApiError> {
    let (_, token) = require_jf_token(&auth)?;
    let engine = state.playback_engine(None).await;
    let res = engine.report_progress(&jellyfin_id, token, &req).await?;
    Ok(Json(res))
}
