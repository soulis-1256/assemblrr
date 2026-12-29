use std::net::SocketAddr;
use std::sync::Arc;

use assemblrr_protocol::ApiErrorResponse;
use axum::extract::{ConnectInfo, Request, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use axum::Json;

use crate::daemon::state::{classify_client_name, is_tui_request, AppState};

/// Authenticated caller context injected into Cinema routes.
#[derive(Debug, Clone)]
pub struct CinemaAuth {
    /// True for local `daemon.token` callers OR Jellyfin administrators (`Policy.IsAdministrator`).
    pub is_admin: bool,
    /// True when the TCP peer is on loopback (`127.0.0.1` / `::1`).
    pub is_loopback: bool,
    /// Verified Jellyfin user ID (or local `X-Jellyfin-User-Id` header for local admin).
    pub user_id: Option<String>,
    /// Jellyfin session token (or local configured API key fallback for local admin).
    pub jf_token: Option<String>,
}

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

fn peer_is_loopback(req: &Request) -> bool {
    req.extensions()
        .get::<ConnectInfo<SocketAddr>>()
        .map(|ci| ci.0.ip().is_loopback())
        .unwrap_or(true)
}

fn extract_bearer(headers: &HeaderMap) -> Option<&str> {
    headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.strip_prefix("Bearer "))
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

/// Extracts a Jellyfin session token from `X-Jellyfin-Token`,
/// `Authorization: MediaBrowser ... Token="..."`, or `Authorization: Bearer <token>`.
pub fn extract_jellyfin_token(headers: &HeaderMap) -> Option<String> {
    if let Some(tok) = headers
        .get("x-jellyfin-token")
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return Some(tok.to_string());
    }
    if let Some(auth) = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
    {
        if let Some(tok) = parse_mediabrowser_token(auth) {
            return Some(tok);
        }
        if let Some(tok) = auth
            .strip_prefix("Bearer ")
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            return Some(tok.to_string());
        }
    }
    None
}

pub fn parse_mediabrowser_token(header_val: &str) -> Option<String> {
    let trimmed = header_val.trim();
    let lower = trimmed.to_ascii_lowercase();
    if !lower.starts_with("mediabrowser ") && !lower.starts_with("emby ") {
        return None;
    }
    for part in trimmed.split(',') {
        let kv = part.trim();
        let Some((k, v)) = kv.split_once('=') else {
            continue;
        };
        let key = k
            .trim()
            .rsplit_once(' ')
            .map(|(_, tail)| tail)
            .unwrap_or(k.trim());
        if key.eq_ignore_ascii_case("Token") {
            let unquoted = v.trim().trim_matches('"').trim();
            if !unquoted.is_empty() {
                return Some(unquoted.to_string());
            }
        }
    }
    None
}

/// Local Admin tier: strictly requires BOTH a loopback peer (`127.0.0.1` / `::1`)
/// and a valid `Authorization: Bearer <daemon_token>`.
/// Protects `/v1/daemon/*`, `/v1/setup/*`, and `/v1/stack/*`.
pub async fn require_local_admin(
    State(state): State<Arc<AppState>>,
    req: Request,
    next: Next,
) -> Response {
    if !peer_is_loopback(&req) {
        return (
            StatusCode::FORBIDDEN,
            Json(ApiErrorResponse::new(
                "local_only",
                "Host stack administration endpoints are restricted to loopback (127.0.0.1)",
            )),
        )
            .into_response();
    }

    match extract_bearer(req.headers()) {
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

fn peer_ip_string(req: &Request) -> String {
    req.extensions()
        .get::<ConnectInfo<SocketAddr>>()
        .map(|ci| ci.0.ip().to_string())
        .unwrap_or_else(|| "127.0.0.1".to_string())
}

/// Cinema Client tier: accepts EITHER:
/// 1. Loopback peer + valid `Authorization: Bearer <daemon_token>` (local Desktop Naelu / TUI)
/// 2. Any reachable client with a verified Jellyfin session token (remote Android / Desktop)
///
/// Injects [`CinemaAuth`] into request extensions.
pub async fn require_cinema_auth(
    State(state): State<Arc<AppState>>,
    mut req: Request,
    next: Next,
) -> Response {
    let is_loopback = peer_is_loopback(&req);
    let peer_ip = peer_ip_string(&req);
    let client_name = classify_client_name(req.headers(), is_loopback);
    let is_tui = is_tui_request(req.headers());

    // 1. Local loopback daemon token path (zero breakage for Desktop Naelu)
    if is_loopback {
        if let Some(bearer) = extract_bearer(req.headers()) {
            if constant_time_eq(bearer.as_bytes(), state.daemon_token.as_bytes()) {
                let header_user_id = req
                    .headers()
                    .get("x-jellyfin-user-id")
                    .and_then(|v| v.to_str().ok())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToOwned::to_owned);
                let header_jf_token = req
                    .headers()
                    .get("x-jellyfin-token")
                    .and_then(|v| v.to_str().ok())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToOwned::to_owned);
                let jf_token = match header_jf_token {
                    Some(t) => Some(t),
                    None => state
                        .current_config()
                        .await
                        .and_then(|c| c.read_jellyfin_api_key()),
                };
                if !is_tui {
                    state.record_http_client(
                        "Local Admin".to_string(),
                        "local_admin".to_string(),
                        client_name,
                        peer_ip,
                        true,
                        "http",
                    );
                }
                req.extensions_mut().insert(CinemaAuth {
                    is_admin: true,
                    is_loopback: true,
                    user_id: header_user_id,
                    jf_token,
                });
                return next.run(req).await;
            }
        }
    }

    // 2. Remote / Jellyfin-token path — verify token against Jellyfin /Users/Me
    // and derive the authoritative user_id + is_admin strictly from Jellyfin.
    if let Some(jf_tok) = extract_jellyfin_token(req.headers()) {
        if !constant_time_eq(jf_tok.as_bytes(), state.daemon_token.as_bytes()) {
            if let Ok(user) = state.verify_jellyfin_token(&jf_tok).await {
                if !is_tui {
                    state.record_http_client(
                        user.username.clone(),
                        if user.is_admin { "admin" } else { "user" }.to_string(),
                        client_name,
                        peer_ip,
                        is_loopback,
                        "http",
                    );
                }
                req.extensions_mut().insert(CinemaAuth {
                    is_admin: user.is_admin,
                    is_loopback,
                    user_id: Some(user.user_id),
                    jf_token: Some(jf_tok),
                });
                return next.run(req).await;
            }
        }
    }

    (
        StatusCode::UNAUTHORIZED,
        Json(ApiErrorResponse::new(
            "unauthorized",
            "Valid Jellyfin session token or local daemon token required",
        )),
    )
        .into_response()
}

/// Cinema Admin guard (runs inside [`require_cinema_auth`]): requires either
/// local `daemon.token` or a Jellyfin user with `Policy.IsAdministrator == true`.
/// Protects destructive / global cinema endpoints (`DELETE /v1/library/...`,
/// `GET/PUT /v1/downloads/limits`).
pub async fn require_cinema_admin(req: Request, next: Next) -> Response {
    let allowed = req
        .extensions()
        .get::<CinemaAuth>()
        .is_some_and(|a| a.is_admin);
    if allowed {
        return next.run(req).await;
    }
    (
        StatusCode::FORBIDDEN,
        Json(ApiErrorResponse::new(
            "admin_required",
            "Jellyfin administrator privileges are required for this action",
        )),
    )
        .into_response()
}

fn is_loopback_host(host: &str) -> bool {
    let h = host.trim().to_ascii_lowercase();
    if h.is_empty() {
        return true;
    }
    let without_port = if let Some(rest) = h.strip_prefix('[') {
        rest.split(']').next().unwrap_or("")
    } else {
        h.split(':').next().unwrap_or("")
    };
    matches!(without_port, "127.0.0.1" | "localhost" | "::1")
}

/// Resolves the Jellyfin media base URL reachable by the current caller:
/// - Direct `http://127.0.0.1:8096` (or configured Jellyfin URL) for local loopback callers
///   (zero proxy hop for Desktop Naelu).
/// - `{scheme}://{host}/v1/media/jellyfin` for remote LAN/Tailscale/reverse-proxy callers
///   so clients only ever talk to a single port.
pub async fn resolve_media_base_url(
    state: &AppState,
    headers: &HeaderMap,
    is_loopback: bool,
) -> Option<String> {
    let forwarded_host = headers
        .get("x-forwarded-host")
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.split(',').next())
        .map(str::trim)
        .filter(|s| !s.is_empty());

    let host_header = headers
        .get(header::HOST)
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty());

    if is_loopback && forwarded_host.is_none() && host_header.is_none_or(is_loopback_host) {
        return None;
    }

    let scheme = headers
        .get("x-forwarded-proto")
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.split(',').next())
        .map(str::trim)
        .filter(|s| *s == "http" || *s == "https")
        .unwrap_or("http");

    let host = forwarded_host
        .or(host_header)
        .map(ToOwned::to_owned)
        .unwrap_or_else(|| format!("127.0.0.1:{}", state.port));

    Some(format!("{scheme}://{host}/v1/media/jellyfin"))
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
