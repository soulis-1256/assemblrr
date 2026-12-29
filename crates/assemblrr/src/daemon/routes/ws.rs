use std::net::SocketAddr;
use std::sync::Arc;

use assemblrr_protocol::ApiErrorResponse;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{ConnectInfo, Extension, Query, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use futures_util::{SinkExt, StreamExt};
use serde::Deserialize;

use crate::daemon::auth::{constant_time_eq, extract_jellyfin_token};
use crate::daemon::state::{classify_client_name, AppState};

#[derive(Deserialize, Default)]
pub struct WsAuthQuery {
    pub token: Option<String>,
}

struct WsClientMeta {
    user: String,
    role: String,
    client: String,
    peer_ip: String,
    is_local: bool,
}

pub async fn ws_events(
    State(state): State<Arc<AppState>>,
    connect_info: Option<Extension<ConnectInfo<SocketAddr>>>,
    headers: HeaderMap,
    Query(query): Query<WsAuthQuery>,
    ws: WebSocketUpgrade,
) -> Response {
    let (is_loopback, peer_ip) = match connect_info {
        Some(Extension(ConnectInfo(addr))) => (addr.ip().is_loopback(), addr.ip().to_string()),
        None => (true, "127.0.0.1".to_string()),
    };
    let client_name = classify_client_name(&headers, is_loopback);

    let header_bearer = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.strip_prefix("Bearer "))
        .map(str::trim)
        .filter(|s| !s.is_empty());

    let query_tok = query
        .token
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());

    // 1. Local loopback daemon.token -> full admin + cinema event stream.
    if is_loopback {
        if let Some(tok) = header_bearer.or(query_tok) {
            if constant_time_eq(tok.as_bytes(), state.daemon_token.as_bytes()) {
                let meta = WsClientMeta {
                    user: "Local Admin".to_string(),
                    role: "local_admin".to_string(),
                    client: client_name,
                    peer_ip,
                    is_local: true,
                };
                return ws
                    .on_upgrade(move |socket| handle_socket(socket, state, true, None, meta));
            }
        }
    }

    // 2. Remote / Jellyfin session token -> cinema-only event stream.
    let jf_candidate = extract_jellyfin_token(&headers).or_else(|| query_tok.map(ToOwned::to_owned));
    if let Some(jf_tok) = jf_candidate {
        if !constant_time_eq(jf_tok.as_bytes(), state.daemon_token.as_bytes()) {
            if let Ok(user) = state.verify_jellyfin_token(&jf_tok).await {
                let meta = WsClientMeta {
                    user: user.username,
                    role: if user.is_admin { "admin" } else { "user" }.to_string(),
                    client: client_name,
                    peer_ip,
                    is_local: is_loopback,
                };
                return ws.on_upgrade(move |socket| {
                    handle_socket(socket, state, false, Some(user.user_id), meta)
                });
            }
        }
    }

    (
        StatusCode::UNAUTHORIZED,
        Json(ApiErrorResponse::new(
            "unauthorized",
            "Valid Jellyfin session token or local daemon token required for WebSocket stream",
        )),
    )
        .into_response()
}

async fn handle_socket(
    socket: WebSocket,
    state: Arc<AppState>,
    is_admin_socket: bool,
    scoped_user_id: Option<String>,
    meta: WsClientMeta,
) {
    let (mut sender, mut receiver) = socket.split();
    let mut rx = state.events.subscribe();
    let _client_guard = state.register_ws_client(
        meta.user,
        meta.role,
        meta.client,
        meta.peer_ip,
        meta.is_local,
    );

    let send_task = tokio::spawn(async move {
        loop {
            let event = match rx.recv().await {
                Ok(event) => event,
                // A slow client may have missed setup.done or setup.error.
                // Close so it reconnects and reads the durable status.
                Err(_) => {
                    let _ = sender.close().await;
                    break;
                }
            };
            if !is_admin_socket && event.is_admin_only() {
                continue;
            }
            if let (
                Some(uid),
                assemblrr_protocol::WsEvent::ProfileChanged { user_id, .. },
            ) = (scoped_user_id.as_deref(), &event)
            {
                if user_id != uid {
                    continue;
                }
            }
            let Ok(text) = serde_json::to_string(&event) else {
                continue;
            };
            if sender.send(Message::Text(text.into())).await.is_err() {
                break;
            }
        }
    });

    while let Some(Ok(msg)) = receiver.next().await {
        if matches!(msg, Message::Close(_)) {
            break;
        }
    }

    send_task.abort();
}
