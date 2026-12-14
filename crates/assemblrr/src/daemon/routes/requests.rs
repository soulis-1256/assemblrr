use std::sync::Arc;
use std::time::Duration;

use assemblrr_protocol::{
    CancelRequestResponse, CreateRequestPayload, CreateRequestResponse, DownloadsResponse,
    RetrySearchPayload, RetrySearchResponse,
};
use axum::extract::{Path, State};
use axum::Json;

use crate::daemon::error::DaemonApiError;
use crate::daemon::state::AppState;

fn spawn_followup_queue_polls(state: Arc<AppState>) {
    tokio::spawn(async move {
        for delay in [3u64, 5u64] {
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
