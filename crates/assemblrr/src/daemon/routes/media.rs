use std::net::SocketAddr;
use std::sync::Arc;

use assemblrr_core::services::build_mediabrowser_header;
use assemblrr_protocol::ApiErrorResponse;
use axum::body::Body;
use axum::extract::{ConnectInfo, Extension, Path, RawQuery, State};
use axum::http::{header, HeaderMap, HeaderValue, Method, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;

use crate::daemon::auth::{constant_time_eq, extract_jellyfin_token};
use crate::daemon::state::{classify_client_name, AppState};

const MAX_PLAYLIST_BYTES: usize = 2 * 1024 * 1024;

/// Allowlisted read-only Jellyfin media paths safe to expose via the single-port
/// daemon proxy (`GET` / `HEAD` only).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MediaPathKind {
    /// `/Items/{id}/Images/...` — artwork (posters, backdrops, stills).
    Image,
    /// `/Videos/...` or `/Audio/...` — streams, HLS playlists, subtitles, Trickplay.
    Stream,
}

fn classify_media_path(raw_path: &str) -> Option<MediaPathKind> {
    let path = raw_path.trim_start_matches('/');
    if path.is_empty()
        || path.contains('\\')
        || path.bytes().any(|b| b.is_ascii_control())
    {
        return None;
    }
    let segments: Vec<&str> = path.split('/').collect();
    if segments.iter().any(|s| s.is_empty() || *s == "." || *s == "..") {
        return None;
    }
    let first = segments[0];
    if first.eq_ignore_ascii_case("Videos") || first.eq_ignore_ascii_case("Audio") {
        return Some(MediaPathKind::Stream);
    }
    if first.eq_ignore_ascii_case("Items")
        && segments.len() >= 4
        && segments[2].eq_ignore_ascii_case("Images")
    {
        return Some(MediaPathKind::Image);
    }
    None
}

fn extract_query_api_key(raw_query: Option<&str>) -> (Option<String>, String) {
    let Some(q) = raw_query.filter(|s| !s.is_empty()) else {
        return (None, String::new());
    };
    let mut api_key: Option<String> = None;
    let mut kept: Vec<&str> = Vec::new();
    for pair in q.split('&') {
        if let Some((k, v)) = pair.split_once('=') {
            if k.eq_ignore_ascii_case("api_key") {
                if let Ok(decoded) = urlencoding::decode(v) {
                    let trimmed = decoded.trim();
                    if !trimmed.is_empty() {
                        api_key = Some(trimmed.to_string());
                    }
                }
                continue;
            }
        }
        if !pair.is_empty() {
            kept.push(pair);
        }
    }
    (api_key, kept.join("&"))
}

fn rewrite_hls_playlist(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 64);
    for line in text.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("/Videos/") {
            out.push_str("/v1/media/jellyfin/Videos/");
            out.push_str(rest);
        } else if let Some(rest) = trimmed.strip_prefix("/Audio/") {
            out.push_str("/v1/media/jellyfin/Audio/");
            out.push_str(rest);
        } else if let Some(rest) = trimmed.strip_prefix("/Items/") {
            out.push_str("/v1/media/jellyfin/Items/");
            out.push_str(rest);
        } else {
            // Also rewrite URI="/Videos/..." attributes inside #EXT-X-MEDIA / #EXT-X-KEY tags.
            let rewritten = line
                .replace("URI=\"/Videos/", "URI=\"/v1/media/jellyfin/Videos/")
                .replace("URI=\"/Audio/", "URI=\"/v1/media/jellyfin/Audio/")
                .replace("URI=\"/Items/", "URI=\"/v1/media/jellyfin/Items/");
            out.push_str(&rewritten);
        }
        out.push('\n');
    }
    out
}

/// Single-port streaming proxy for Jellyfin media assets (`GET`/`HEAD /v1/media/jellyfin/{*path}`).
///
/// Streams video/audio/subtitles/Trickplay/artwork directly from local Jellyfin with
/// `Range` pass-through so remote mobile and desktop clients only ever need access
/// to one `assemblrr` port.
pub async fn proxy_jellyfin_media(
    State(state): State<Arc<AppState>>,
    connect_info: Option<Extension<ConnectInfo<SocketAddr>>>,
    method: Method,
    headers: HeaderMap,
    Path(path): Path<String>,
    RawQuery(raw_query): RawQuery,
) -> Response {
    if method != Method::GET && method != Method::HEAD {
        return (
            StatusCode::METHOD_NOT_ALLOWED,
            Json(ApiErrorResponse::new(
                "method_not_allowed",
                "Only GET and HEAD are supported on the media proxy",
            )),
        )
            .into_response();
    }

    let Some(kind) = classify_media_path(&path) else {
        return (
            StatusCode::NOT_FOUND,
            Json(ApiErrorResponse::new(
                "not_found",
                "Unsupported Jellyfin media proxy path",
            )),
        )
            .into_response();
    };

    let (query_token, cleaned_query) = extract_query_api_key(raw_query.as_deref());
    let provided_token = extract_jellyfin_token(&headers).or(query_token);

    let upstream_token: Option<String> = match kind {
        MediaPathKind::Stream => {
            let Some(tok) = provided_token else {
                return (
                    StatusCode::UNAUTHORIZED,
                    Json(ApiErrorResponse::new(
                        "unauthorized",
                        "Valid Jellyfin session token required to stream media",
                    )),
                )
                    .into_response();
            };
            let cfg_jf_key = state
                .current_config()
                .await
                .and_then(|c| c.read_jellyfin_api_key());
            let matches_cfg_key = cfg_jf_key
                .as_deref()
                .is_some_and(|k| constant_time_eq(k.as_bytes(), tok.as_bytes()));
            let (is_loopback, peer_ip) = match connect_info {
                Some(Extension(ConnectInfo(addr))) => {
                    (addr.ip().is_loopback(), addr.ip().to_string())
                }
                None => (true, "127.0.0.1".to_string()),
            };
            if matches_cfg_key {
                state.record_http_client(
                    "Local Admin".to_string(),
                    "local_admin".to_string(),
                    classify_client_name(&headers, is_loopback),
                    peer_ip,
                    is_loopback,
                    "stream",
                );
            } else {
                match state.verify_jellyfin_token(&tok).await {
                    Ok(user) => {
                        state.record_http_client(
                            user.username,
                            if user.is_admin { "admin" } else { "user" }.to_string(),
                            classify_client_name(&headers, is_loopback),
                            peer_ip,
                            is_loopback,
                            "stream",
                        );
                    }
                    Err(_) => {
                        return (
                            StatusCode::UNAUTHORIZED,
                            Json(ApiErrorResponse::new(
                                "unauthorized",
                                "Invalid or expired Jellyfin session token",
                            )),
                        )
                            .into_response();
                    }
                }
            }
            Some(tok)
        }
        MediaPathKind::Image => provided_token,
    };

    let jf_base = state.jellyfin_base_url().await;
    let trimmed_path = path.trim_start_matches('/');
    let upstream_url = if cleaned_query.is_empty() {
        format!("{}/{trimmed_path}", jf_base.trim_end_matches('/'))
    } else {
        format!(
            "{}/{trimmed_path}?{cleaned_query}",
            jf_base.trim_end_matches('/')
        )
    };

    let req_method = if method == Method::HEAD {
        reqwest::Method::HEAD
    } else {
        reqwest::Method::GET
    };
    let mut req = state.media_http.request(req_method, &upstream_url);
    if let Some(tok) = upstream_token.as_deref() {
        req = req.header("Authorization", build_mediabrowser_header(Some(tok)));
    }
    for name in [
        header::RANGE,
        header::IF_RANGE,
        header::IF_NONE_MATCH,
        header::IF_MODIFIED_SINCE,
    ] {
        if let Some(val) = headers.get(&name).and_then(|v| v.to_str().ok()) {
            req = req.header(name.as_str(), val);
        }
    }

    let upstream = match req.send().await {
        Ok(r) => r,
        Err(e) => {
            return (
                StatusCode::BAD_GATEWAY,
                Json(ApiErrorResponse::new(
                    "jellyfin_error",
                    format!("Failed to reach Jellyfin media stream: {e}"),
                )),
            )
                .into_response();
        }
    };

    let status = StatusCode::from_u16(upstream.status().as_u16())
        .unwrap_or(StatusCode::BAD_GATEWAY);
    let content_type = upstream
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();

    let is_hls_playlist = method == Method::GET
        && status.is_success()
        && (trimmed_path.to_ascii_lowercase().ends_with(".m3u8")
            || content_type.to_ascii_lowercase().contains("mpegurl"));

    let mut response_headers = HeaderMap::new();
    for name in [
        header::CONTENT_TYPE,
        header::CONTENT_RANGE,
        header::ACCEPT_RANGES,
        header::ETAG,
        header::CACHE_CONTROL,
        header::LAST_MODIFIED,
    ] {
        if let Some(val) = upstream.headers().get(name.as_str()) {
            if let Ok(hv) = HeaderValue::from_bytes(val.as_bytes()) {
                response_headers.insert(name, hv);
            }
        }
    }

    if is_hls_playlist {
        let bytes = match upstream.bytes().await {
            Ok(b) if b.len() <= MAX_PLAYLIST_BYTES => b,
            Ok(_) => {
                return (
                    StatusCode::BAD_GATEWAY,
                    Json(ApiErrorResponse::new(
                        "jellyfin_error",
                        "HLS playlist exceeded maximum size",
                    )),
                )
                    .into_response();
            }
            Err(e) => {
                return (
                    StatusCode::BAD_GATEWAY,
                    Json(ApiErrorResponse::new(
                        "jellyfin_error",
                        format!("Failed reading HLS playlist: {e}"),
                    )),
                )
                    .into_response();
            }
        };
        let rewritten = rewrite_hls_playlist(&String::from_utf8_lossy(&bytes));
        if let Ok(len) = HeaderValue::from_str(&rewritten.len().to_string()) {
            response_headers.insert(header::CONTENT_LENGTH, len);
        }
        return (status, response_headers, Body::from(rewritten)).into_response();
    }

    if let Some(len) = upstream.headers().get(reqwest::header::CONTENT_LENGTH) {
        if let Ok(hv) = HeaderValue::from_bytes(len.as_bytes()) {
            response_headers.insert(header::CONTENT_LENGTH, hv);
        }
    }

    let body = if method == Method::HEAD {
        Body::empty()
    } else {
        Body::from_stream(upstream.bytes_stream())
    };
    (status, response_headers, body).into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn allowlist_permits_media_and_blocks_traversal_and_admin_paths() {
        assert_eq!(
            classify_media_path("Videos/abc/stream"),
            Some(MediaPathKind::Stream)
        );
        assert_eq!(
            classify_media_path("Videos/abc/master.m3u8"),
            Some(MediaPathKind::Stream)
        );
        assert_eq!(
            classify_media_path("Videos/abc/Trickplay/320/0.jpg"),
            Some(MediaPathKind::Stream)
        );
        assert_eq!(
            classify_media_path("Items/item123/Images/Primary"),
            Some(MediaPathKind::Image)
        );
        assert_eq!(classify_media_path("Users/Me"), None);
        assert_eq!(classify_media_path("System/Configuration"), None);
        assert_eq!(classify_media_path("Items/item123"), None);
        assert_eq!(classify_media_path("Videos/../System/Info"), None);
        assert_eq!(classify_media_path("Videos/abc/..\\System"), None);
    }

    #[test]
    fn rewrites_root_relative_hls_lines_and_preserves_relative_segments() {
        let playlist = "\
#EXTM3U
#EXT-X-MEDIA:TYPE=AUDIO,URI=\"/Videos/123/audio.m3u8\"
main.m3u8?mediaSourceId=abc
/Videos/123/hls1/main/0.ts
";
        let out = rewrite_hls_playlist(playlist);
        assert!(out.contains("URI=\"/v1/media/jellyfin/Videos/123/audio.m3u8\""));
        assert!(out.contains("\nmain.m3u8?mediaSourceId=abc\n"));
        assert!(out.contains("\n/v1/media/jellyfin/Videos/123/hls1/main/0.ts\n"));
    }
}
