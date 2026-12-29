use std::sync::Arc;

use assemblrr_core::CoreError;
use assemblrr_protocol::{
    RecordHistoryRequest, RequestHistoryResponse, SavedTitle, SavedTitlesResponse,
    UpdateHistoryStatusRequest, WsEvent,
};
use axum::extract::{Extension, Path, State};
use axum::Json;

use crate::daemon::auth::CinemaAuth;
use crate::daemon::error::DaemonApiError;
use crate::daemon::state::AppState;

fn require_user_id(auth: &CinemaAuth) -> Result<String, CoreError> {
    auth.user_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
        .ok_or_else(|| {
            CoreError::Unauthorized(
                "Jellyfin user session required for profile endpoints".to_string(),
            )
        })
}

pub async fn list_saved(
    State(state): State<Arc<AppState>>,
    Extension(auth): Extension<CinemaAuth>,
) -> Result<Json<SavedTitlesResponse>, DaemonApiError> {
    let user_id = require_user_id(&auth)?;
    let items = state.profiles.list_saved(&user_id).await?;
    Ok(Json(SavedTitlesResponse { items }))
}

pub async fn upsert_saved(
    State(state): State<Arc<AppState>>,
    Extension(auth): Extension<CinemaAuth>,
    Json(item): Json<SavedTitle>,
) -> Result<Json<SavedTitlesResponse>, DaemonApiError> {
    let user_id = require_user_id(&auth)?;
    let items = state.profiles.upsert_saved(&user_id, item).await?;
    state.events.publish(WsEvent::ProfileChanged {
        user_id,
        scope: "saved".to_string(),
    });
    Ok(Json(SavedTitlesResponse { items }))
}

pub async fn remove_saved(
    State(state): State<Arc<AppState>>,
    Extension(auth): Extension<CinemaAuth>,
    Path(raw_key): Path<String>,
) -> Result<Json<SavedTitlesResponse>, DaemonApiError> {
    let user_id = require_user_id(&auth)?;
    let key = urlencoding::decode(&raw_key)
        .map(|s| s.into_owned())
        .unwrap_or(raw_key);
    let (removed, items) = state.profiles.remove_saved(&user_id, &key).await?;
    if removed {
        state.events.publish(WsEvent::ProfileChanged {
            user_id,
            scope: "saved".to_string(),
        });
    }
    Ok(Json(SavedTitlesResponse { items }))
}

pub async fn list_history(
    State(state): State<Arc<AppState>>,
    Extension(auth): Extension<CinemaAuth>,
) -> Result<Json<RequestHistoryResponse>, DaemonApiError> {
    let user_id = require_user_id(&auth)?;
    let entries = state.profiles.list_history(&user_id).await?;
    Ok(Json(RequestHistoryResponse { entries }))
}

pub async fn record_history(
    State(state): State<Arc<AppState>>,
    Extension(auth): Extension<CinemaAuth>,
    Json(req): Json<RecordHistoryRequest>,
) -> Result<Json<RequestHistoryResponse>, DaemonApiError> {
    let user_id = require_user_id(&auth)?;
    let entries = state.profiles.record_history(&user_id, req).await?;
    state.events.publish(WsEvent::ProfileChanged {
        user_id,
        scope: "history".to_string(),
    });
    Ok(Json(RequestHistoryResponse { entries }))
}

pub async fn update_history_status(
    State(state): State<Arc<AppState>>,
    Extension(auth): Extension<CinemaAuth>,
    Json(req): Json<UpdateHistoryStatusRequest>,
) -> Result<Json<RequestHistoryResponse>, DaemonApiError> {
    let user_id = require_user_id(&auth)?;
    let (updated, entries) = state
        .profiles
        .mark_history_status(&user_id, req.media_type, req.tmdb_id, req.status)
        .await?;
    if updated {
        state.events.publish(WsEvent::ProfileChanged {
            user_id,
            scope: "history".to_string(),
        });
    }
    Ok(Json(RequestHistoryResponse { entries }))
}

pub async fn clear_history(
    State(state): State<Arc<AppState>>,
    Extension(auth): Extension<CinemaAuth>,
) -> Result<Json<RequestHistoryResponse>, DaemonApiError> {
    let user_id = require_user_id(&auth)?;
    state.profiles.clear_history(&user_id).await?;
    state.events.publish(WsEvent::ProfileChanged {
        user_id,
        scope: "history".to_string(),
    });
    Ok(Json(RequestHistoryResponse { entries: vec![] }))
}
