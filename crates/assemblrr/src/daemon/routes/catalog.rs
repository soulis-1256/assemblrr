use std::sync::Arc;

use assemblrr_protocol::{
    CatalogHomeResponse, CatalogSearchResponse, MovieDetailResponse, TvDetailResponse,
};
use axum::extract::{Extension, Path, Query, State};
use axum::http::HeaderMap;
use axum::Json;
use serde::Deserialize;

use crate::daemon::auth::{resolve_media_base_url, CinemaAuth};
use crate::daemon::error::DaemonApiError;
use crate::daemon::state::AppState;

#[derive(Deserialize)]
pub struct SearchQuery {
    #[serde(default)]
    pub q: String,
}

pub async fn home(
    State(state): State<Arc<AppState>>,
    Extension(auth): Extension<CinemaAuth>,
    headers: HeaderMap,
) -> Result<Json<CatalogHomeResponse>, DaemonApiError> {
    let media_base = resolve_media_base_url(&state, &headers, auth.is_loopback).await;
    let engine = state.catalog_engine(media_base).await;
    let res = engine
        .home(auth.user_id.as_deref(), auth.jf_token.as_deref())
        .await?;
    Ok(Json(res))
}

pub async fn search(
    State(state): State<Arc<AppState>>,
    Extension(auth): Extension<CinemaAuth>,
    headers: HeaderMap,
    Query(query): Query<SearchQuery>,
) -> Result<Json<CatalogSearchResponse>, DaemonApiError> {
    let media_base = resolve_media_base_url(&state, &headers, auth.is_loopback).await;
    let engine = state.catalog_engine(media_base).await;
    let res = engine.search(&query.q, auth.jf_token.as_deref()).await?;
    Ok(Json(res))
}

pub async fn movie_detail(
    State(state): State<Arc<AppState>>,
    Extension(auth): Extension<CinemaAuth>,
    headers: HeaderMap,
    Path(tmdb_id): Path<u64>,
) -> Result<Json<MovieDetailResponse>, DaemonApiError> {
    let media_base = resolve_media_base_url(&state, &headers, auth.is_loopback).await;
    let engine = state.catalog_engine(media_base).await;
    let res = engine
        .movie_detail(tmdb_id, auth.jf_token.as_deref())
        .await?;
    Ok(Json(res))
}

pub async fn tv_detail(
    State(state): State<Arc<AppState>>,
    Extension(auth): Extension<CinemaAuth>,
    headers: HeaderMap,
    Path(tmdb_id): Path<u64>,
) -> Result<Json<TvDetailResponse>, DaemonApiError> {
    let media_base = resolve_media_base_url(&state, &headers, auth.is_loopback).await;
    let engine = state.catalog_engine(media_base).await;
    let res = engine
        .tv_detail(tmdb_id, auth.user_id.as_deref(), auth.jf_token.as_deref())
        .await?;
    Ok(Json(res))
}
