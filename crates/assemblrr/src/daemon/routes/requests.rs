use std::sync::Arc;
use std::time::Duration;

use assemblrr_protocol::{
    CancelRequestResponse, CreateRequestPayload, CreateRequestResponse, DownloadsResponse,
    PendingRequestsResponse, RetrySearchPayload, RetrySearchResponse,
};
use axum::extract::{Path, State};
use axum::Json;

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
    Json(payload): Json<CreateRequestPayload>,
) -> Result<Json<CreateRequestResponse>, DaemonApiError> {
    let (engine, jf_key) = state.request_engine_and_jf_key().await;
    let res = engine.create_request(&payload).await?;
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
