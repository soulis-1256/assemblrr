use std::net::SocketAddr;
use std::sync::Arc;

use assemblrr_core::CoreError;
use assemblrr_protocol::{LoginRequest, LoginResponse};
use axum::extract::{ConnectInfo, Extension, State};
use axum::http::HeaderMap;
use axum::Json;
use rand::Rng;

use crate::daemon::auth::resolve_media_base_url;
use crate::daemon::error::DaemonApiError;
use crate::daemon::state::{classify_client_name, AppState};

fn generate_session_device_id() -> String {
    let mut bytes = [0u8; 8];
    rand::rng().fill(&mut bytes);
    format!("naelu-{}", hex::encode(bytes))
}

pub async fn login(
    State(state): State<Arc<AppState>>,
    connect_info: Option<Extension<ConnectInfo<SocketAddr>>>,
    headers: HeaderMap,
    Json(req): Json<LoginRequest>,
) -> Result<Json<LoginResponse>, DaemonApiError> {
    if req.username.trim().is_empty() || req.password.is_empty() {
        return Err(CoreError::Validation("Username and password are required".to_string()).into());
    }
    let is_loopback = connect_info
        .map(|Extension(ConnectInfo(addr))| addr.ip().is_loopback())
        .unwrap_or(true);
    let device_id = req
        .device_id
        .as_deref()
        .or_else(|| {
            headers
                .get("x-assemblrr-device-id")
                .and_then(|v| v.to_str().ok())
        })
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
        .unwrap_or_else(generate_session_device_id);
    let device_name = req
        .device_name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
        .unwrap_or_else(|| classify_client_name(&headers, is_loopback));

    let jf = state.jellyfin_client().await;
    let session = jf
        .authenticate_by_name_with_device(
            req.username.trim(),
            &req.password,
            Some(&device_id),
            Some(&device_name),
        )
        .await?;
    let jellyfin_url = resolve_media_base_url(&state, &headers, is_loopback)
        .await
        .unwrap_or_else(|| jf.base_url().to_string());
    Ok(Json(LoginResponse {
        access_token: session.access_token,
        user_id: session.user_id,
        username: session.username,
        server_id: session.server_id,
        jellyfin_url,
        is_admin: session.is_admin,
    }))
}
