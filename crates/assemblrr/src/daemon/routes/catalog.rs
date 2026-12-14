use std::sync::Arc;

use assemblrr_protocol::{
    CatalogHomeResponse, CatalogSearchResponse, MovieDetailResponse, TvDetailResponse,
};
use axum::extract::{Path, Query, State};
use axum::http::HeaderMap;
use axum::Json;
use serde::Deserialize;

use crate::daemon::error::DaemonApiError;
use crate::daemon::state::AppState;

#[derive(Deserialize)]
pub struct SearchQuery {
    #[serde(default)]
    pub q: String,
}

async fn resolve_jellyfin_context(
    state: &AppState,
    headers: &HeaderMap,
) -> (Option<String>, Option<String>) {
    let user_id = headers
        .get("x-jellyfin-user-id")
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned);

    let token = headers
        .get("x-jellyfin-token")
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned);

    let token = match token {
        Some(t) => Some(t),
        None => state
            .current_config()
            .await
            .and_then(|c| c.read_jellyfin_api_key()),
    };

    (user_id, token)
}

pub async fn home(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Result<Json<CatalogHomeResponse>, DaemonApiError> {
    let (user_id, jf_token) = resolve_jellyfin_context(&state, &headers).await;
    let engine = state.catalog_engine().await;
    let res = engine
        .home(user_id.as_deref(), jf_token.as_deref())
        .await?;
    Ok(Json(res))
}

pub async fn search(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Query(query): Query<SearchQuery>,
) -> Result<Json<CatalogSearchResponse>, DaemonApiError> {
    let (_, jf_token) = resolve_jellyfin_context(&state, &headers).await;
    let engine = state.catalog_engine().await;
    let res = engine.search(&query.q, jf_token.as_deref()).await?;
    Ok(Json(res))
}

pub async fn movie_detail(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(tmdb_id): Path<u64>,
) -> Result<Json<MovieDetailResponse>, DaemonApiError> {
    let (_, jf_token) = resolve_jellyfin_context(&state, &headers).await;
    let engine = state.catalog_engine().await;
    let res = engine.movie_detail(tmdb_id, jf_token.as_deref()).await?;
    Ok(Json(res))
}

pub async fn tv_detail(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(tmdb_id): Path<u64>,
) -> Result<Json<TvDetailResponse>, DaemonApiError> {
    let (user_id, jf_token) = resolve_jellyfin_context(&state, &headers).await;
    let engine = state.catalog_engine().await;
    let res = engine
        .tv_detail(tmdb_id, user_id.as_deref(), jf_token.as_deref())
        .await?;
    Ok(Json(res))
}
