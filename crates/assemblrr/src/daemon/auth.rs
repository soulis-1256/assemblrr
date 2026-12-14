use std::sync::Arc;

use assemblrr_protocol::ApiErrorResponse;
use axum::extract::{Request, State};
use axum::http::{header, StatusCode};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use axum::Json;

use crate::daemon::state::AppState;

/// Strict CORS denial: any cross-origin browser tab sending an `Origin` header is rejected.
pub async fn cors_denial_middleware(req: Request, next: Next) -> Response {
    if req.headers().contains_key(header::ORIGIN) {
        return (
            StatusCode::FORBIDDEN,
            Json(ApiErrorResponse::new(
                "cors_denied",
                "Cross-origin browser requests to assemblrr daemon are forbidden",
            )),
        )
            .into_response();
    }
    next.run(req).await
}

/// Validates `Authorization: Bearer <daemon_token>` against the user-only 0600 local token.
pub async fn require_bearer_auth(
    State(state): State<Arc<AppState>>,
    req: Request,
    next: Next,
) -> Response {
    let provided = req
        .headers()
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.strip_prefix("Bearer "))
        .map(str::trim);

    match provided {
        Some(tok) if constant_time_eq(tok.as_bytes(), state.daemon_token.as_bytes()) => {
            next.run(req).await
        }
        _ => (
            StatusCode::UNAUTHORIZED,
            Json(ApiErrorResponse::new(
                "unauthorized",
                "Valid local daemon bearer token required",
            )),
        )
            .into_response(),
    }
}

pub fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}
