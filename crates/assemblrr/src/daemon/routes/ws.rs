use std::sync::Arc;

use assemblrr_protocol::ApiErrorResponse;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Query, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use futures_util::{SinkExt, StreamExt};
use serde::Deserialize;

use crate::daemon::auth::constant_time_eq;
use crate::daemon::state::AppState;

#[derive(Deserialize, Default)]
pub struct WsAuthQuery {
    pub token: Option<String>,
}

pub async fn ws_events(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Query(query): Query<WsAuthQuery>,
    ws: WebSocketUpgrade,
) -> Response {
    let header_token = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.strip_prefix("Bearer "))
        .map(str::trim);

    let provided = header_token.or(query.token.as_deref().map(str::trim));
    match provided {
        Some(tok) if constant_time_eq(tok.as_bytes(), state.daemon_token.as_bytes()) => {
            ws.on_upgrade(move |socket| handle_socket(socket, state))
        }
        _ => (
            StatusCode::UNAUTHORIZED,
            Json(ApiErrorResponse::new(
                "unauthorized",
                "Valid local daemon bearer token required for WebSocket stream",
            )),
        )
            .into_response(),
    }
}

async fn handle_socket(socket: WebSocket, state: Arc<AppState>) {
    let (mut sender, mut receiver) = socket.split();
    let mut rx = state.events.subscribe();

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
