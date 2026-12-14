use std::sync::Arc;

use assemblrr_protocol::{
    CancelRequestResponse, CreateRequestPayload, CreateRequestResponse, DownloadsResponse,
};
use axum::extract::{Path, State};
use axum::Json;

use crate::daemon::error::DaemonApiError;
use crate::daemon::state::AppState;

pub async fn create_request(
    State(state): State<Arc<AppState>>,
    Json(payload): Json<CreateRequestPayload>,
) -> Result<Json<CreateRequestResponse>, DaemonApiError> {
    let (engine, jf_key) = state.request_engine_and_jf_key().await;
    let res = engine.create_request(&payload).await?;
    // Immediately refresh queue broadcasts so clients see active state without waiting
    let _ = engine.poll_and_broadcast(jf_key.as_deref()).await;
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
