use std::sync::Arc;

use assemblrr_core::CoreError;
use assemblrr_protocol::{LoginRequest, LoginResponse};
use axum::extract::State;
use axum::Json;

use crate::daemon::error::DaemonApiError;
use crate::daemon::state::AppState;

pub async fn login(
    State(state): State<Arc<AppState>>,
    Json(req): Json<LoginRequest>,
) -> Result<Json<LoginResponse>, DaemonApiError> {
    if req.username.trim().is_empty() || req.password.is_empty() {
        return Err(CoreError::Validation("Username and password are required".to_string()).into());
    }
    let jf = state.jellyfin_client().await;
    let session = jf
        .authenticate_by_name(req.username.trim(), &req.password)
        .await?;
    Ok(Json(LoginResponse {
        access_token: session.access_token,
        user_id: session.user_id,
        username: session.username,
        server_id: session.server_id,
        jellyfin_url: jf.base_url().to_string(),
    }))
}
