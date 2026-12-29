use std::sync::Arc;
use std::time::Duration;

use assemblrr_protocol::{
    CancelRequestResponse, CreateRequestPayload, CreateRequestResponse, DeleteLibraryResponse,
    DownloadsResponse, MediaType, PendingRequestsResponse, RecordHistoryRequest,
    RequestHistoryStatus, RetrySearchPayload, RetrySearchResponse, TransferLimits, WsEvent,
};
use axum::extract::{Extension, Path, State};
use axum::Json;

use crate::daemon::auth::CinemaAuth;
use crate::daemon::error::DaemonApiError;
use crate::daemon::state::AppState;

fn spawn_followup_queue_polls(state: Arc<AppState>) {
    tokio::spawn(async move {
        // Cover the 1–12s handoff window while Radarr/Sonarr searches indexers,
        // sends a grab to qBittorrent, and syncs it into /api/v3/queue.
        for delay in [1u64, 2, 2, 3, 4] {
            tokio::time::sleep(Duration::from_secs(delay)).await;
            let (engine, jf_key) = state.request_engine_and_jf_key().await;
            let _ = engine.poll_and_broadcast(jf_key.as_deref()).await;
        }
    });
}

pub async fn create_request(
    State(state): State<Arc<AppState>>,
    Extension(auth): Extension<CinemaAuth>,
    Json(payload): Json<CreateRequestPayload>,
) -> Result<Json<CreateRequestResponse>, DaemonApiError> {
    let (engine, jf_key) = state.request_engine_and_jf_key().await;
    let res = engine.create_request(&payload).await?;

    if let (Some(uid), Some(title)) = (
        auth.user_id.as_deref().filter(|s| !s.is_empty()),
        res.title.as_deref().filter(|s| !s.is_empty()),
    ) {
        let status = if res.status == "available" {
            Some(RequestHistoryStatus::Completed)
        } else {
            Some(RequestHistoryStatus::Requested)
        };
        if state
            .profiles
            .record_history(
                uid,
                RecordHistoryRequest {
                    title: title.to_string(),
                    media_type: payload.media_type,
                    tmdb_id: payload.tmdb_id,
                    seasons: payload.seasons.clone().unwrap_or_default(),
                    episodes: payload.episodes.clone().unwrap_or_default(),
                    status,
                    date: None,
                },
            )
            .await
            .is_ok()
        {
            state.events.publish(WsEvent::ProfileChanged {
                user_id: uid.to_string(),
                scope: "history".to_string(),
            });
        }
    }

    let _ = engine.poll_and_broadcast(jf_key.as_deref()).await;
    spawn_followup_queue_polls(state);
    Ok(Json(res))
}

pub async fn retry_search(
    State(state): State<Arc<AppState>>,
    Json(payload): Json<RetrySearchPayload>,
) -> Result<Json<RetrySearchResponse>, DaemonApiError> {
    let (engine, jf_key) = state.request_engine_and_jf_key().await;
    let res = engine.retry_search(&payload).await?;
    let _ = engine.poll_and_broadcast(jf_key.as_deref()).await;
    spawn_followup_queue_polls(state);
    Ok(Json(res))
}

pub async fn cancel_request(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> Result<Json<CancelRequestResponse>, DaemonApiError> {
    let (engine, jf_key) = state.request_engine_and_jf_key().await;
    let res = engine.cancel_request(&id).await?;
    let _ = engine.poll_and_broadcast(jf_key.as_deref()).await;
    Ok(Json(res))
}

pub async fn list_downloads(
    State(state): State<Arc<AppState>>,
) -> Result<Json<DownloadsResponse>, DaemonApiError> {
    let (engine, _) = state.request_engine_and_jf_key().await;
    let res = engine.list_downloads().await?;
    Ok(Json(res))
}

pub async fn get_transfer_limits(
    State(state): State<Arc<AppState>>,
) -> Result<Json<TransferLimits>, DaemonApiError> {
    let (engine, _) = state.request_engine_and_jf_key().await;
    let res = engine.get_transfer_limits().await?;
    Ok(Json(res))
}

pub async fn set_transfer_limits(
    State(state): State<Arc<AppState>>,
    Json(payload): Json<TransferLimits>,
) -> Result<Json<TransferLimits>, DaemonApiError> {
    let (engine, _) = state.request_engine_and_jf_key().await;
    let res = engine.set_transfer_limits(payload).await?;
    Ok(Json(res))
}

pub async fn list_requests(State(state): State<Arc<AppState>>) -> Json<PendingRequestsResponse> {
    let (engine, _) = state.request_engine_and_jf_key().await;
    Json(engine.list_requests().await)
}

pub async fn retry_pending(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> Result<Json<RetrySearchResponse>, DaemonApiError> {
    let (engine, _) = state.request_engine_and_jf_key().await;
    let response = engine.retry_pending(&id).await?;
    spawn_followup_queue_polls(state);
    Ok(Json(response))
}

pub async fn delete_library_item(
    State(state): State<Arc<AppState>>,
    Extension(auth): Extension<CinemaAuth>,
    Path((media_type, tmdb_id)): Path<(String, u64)>,
) -> Result<Json<DeleteLibraryResponse>, DaemonApiError> {
    let parsed_type = match media_type.as_str() {
        "movie" => MediaType::Movie,
        "tv" => MediaType::Tv,
        _ => {
            return Err(assemblrr_core::CoreError::Validation(format!(
                "Invalid media type '{media_type}' (expected 'movie' or 'tv')"
            ))
            .into());
        }
    };
    let (engine, cfg_jf_key) = state.request_engine_and_jf_key().await;
    let jf_token = cfg_jf_key.or(auth.jf_token);
    let res = engine
        .delete_library_item(parsed_type, tmdb_id, jf_token.as_deref())
        .await?;
    if res.deleted {
        if let Some(uid) = auth.user_id.as_deref().filter(|s| !s.is_empty()) {
            if let Ok((true, _)) = state
                .profiles
                .mark_history_status(uid, parsed_type, tmdb_id, RequestHistoryStatus::Removed)
                .await
            {
                state.events.publish(WsEvent::ProfileChanged {
                    user_id: uid.to_string(),
                    scope: "history".to_string(),
                });
            }
        }
    }
    let _ = engine.poll_and_broadcast(jf_token.as_deref()).await;
    // The scan watcher will notify clients and reconcile Seerr after Jellyfin finishes.
    Ok(Json(res))
}
