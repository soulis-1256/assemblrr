use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use assemblrr_protocol::MediaType;
use async_trait::async_trait;
use reqwest::Client;
use serde::Deserialize;
use tokio::sync::RwLock;

use crate::error::{CoreError, CoreResult};
use crate::services::traits::{
    TmdbCast, TmdbClient, TmdbEpisode, TmdbMovieDetail, TmdbSeasonSummary, TmdbSummary,
    TmdbTvDetail,
};

pub const TMDB_IMAGE_BASE: &str = "https://image.tmdb.org/t/p";

pub fn tmdb_poster_url(path: Option<&str>) -> Option<String> {
    path.filter(|p| !p.is_empty())
        .map(|p| format!("{TMDB_IMAGE_BASE}/w500{p}"))
}

pub fn tmdb_backdrop_url(path: Option<&str>) -> Option<String> {
    path.filter(|p| !p.is_empty())
        .map(|p| format!("{TMDB_IMAGE_BASE}/w1280{p}"))
}

pub fn tmdb_still_url(path: Option<&str>) -> Option<String> {
    path.filter(|p| !p.is_empty())
        .map(|p| format!("{TMDB_IMAGE_BASE}/w500{p}"))
}

pub fn tmdb_profile_url(path: Option<&str>) -> Option<String> {
    path.filter(|p| !p.is_empty())
        .map(|p| format!("{TMDB_IMAGE_BASE}/w185{p}"))
}

struct CachedValue<T> {
    value: T,
    expires_at: Instant,
}

pub struct ReqwestTmdbClient {
    http: Client,
    base_url: String,
    token: Option<String>,
    list_cache: Arc<RwLock<HashMap<String, CachedValue<Vec<TmdbSummary>>>>>,
    tvdb_cache: Arc<RwLock<HashMap<u64, CachedValue<Option<u64>>>>>,
}

impl ReqwestTmdbClient {
    pub fn new(token: Option<String>) -> Self {
        Self::with_base_url("https://api.themoviedb.org/3", token)
    }

    pub fn with_base_url(base_url: impl Into<String>, token: Option<String>) -> Self {
        let http = Client::builder()
            .timeout(Duration::from_secs(15))
            .build()
            .unwrap_or_else(|_| Client::new());
        Self {
            http,
            base_url: base_url.into().trim_end_matches('/').to_string(),
            token,
            list_cache: Arc::new(RwLock::new(HashMap::new())),
            tvdb_cache: Arc::new(RwLock::new(HashMap::new())),
        }
    }

    async fn get_json<T: for<'de> Deserialize<'de>>(&self, path: &str) -> CoreResult<T> {
        let token = self.token.as_deref().ok_or_else(|| {
            CoreError::NotConfigured(
                "TMDB Read Access Token is not configured (set tmdb.read_access_token or ~/.config/assemblrr/tmdb.token)"
                    .to_string(),
            )
        })?;
        let url = format!("{}{}", self.base_url, path);
        let resp = self
            .http
            .get(&url)
            .bearer_auth(token)
            .header("Accept", "application/json")
            .send()
            .await
            .map_err(|e| CoreError::Upstream {
                service: "tmdb".to_string(),
                message: e.to_string(),
            })?;
        if !resp.status().is_success() {
            let status = resp.status();
            let body = resp.text().await.unwrap_or_default();
            return Err(CoreError::Upstream {
                service: "tmdb".to_string(),
                message: format!("HTTP {status}: {}", body.chars().take(200).collect::<String>()),
            });
        }
        resp.json::<T>().await.map_err(|e| CoreError::Upstream {
            service: "tmdb".to_string(),
            message: format!("invalid JSON: {e}"),
        })
    }

    async fn fetch_cached_list(
        &self,
        cache_key: &str,
        path: &str,
        forced_type: Option<MediaType>,
    ) -> CoreResult<Vec<TmdbSummary>> {
        {
            let guard = self.list_cache.read().await;
            if let Some(entry) = guard.get(cache_key) {
                if entry.expires_at > Instant::now() {
                    return Ok(entry.value.clone());
                }
            }
        }

        let raw: TmdbPagedResults = self.get_json(path).await?;
        let items: Vec<TmdbSummary> = raw
            .results
            .into_iter()
            .filter_map(|r| r.into_summary(forced_type))
            .collect();

        {
            let mut guard = self.list_cache.write().await;
            guard.insert(
                cache_key.to_string(),
                CachedValue {
                    value: items.clone(),
                    expires_at: Instant::now() + Duration::from_secs(300),
                },
            );
        }

        Ok(items)
    }
}

#[async_trait]
impl TmdbClient for ReqwestTmdbClient {
    async fn trending_movies(&self) -> CoreResult<Vec<TmdbSummary>> {
        self.fetch_cached_list(
            "trending_movies",
            "/trending/movie/week?language=en-US",
            Some(MediaType::Movie),
        )
        .await
    }

    async fn trending_tv(&self) -> CoreResult<Vec<TmdbSummary>> {
        self.fetch_cached_list(
            "trending_tv",
            "/trending/tv/week?language=en-US",
            Some(MediaType::Tv),
        )
        .await
    }

    async fn popular_movies(&self) -> CoreResult<Vec<TmdbSummary>> {
        self.fetch_cached_list(
            "popular_movies",
            "/movie/popular?language=en-US&page=1",
            Some(MediaType::Movie),
        )
        .await
    }

    async fn popular_tv(&self) -> CoreResult<Vec<TmdbSummary>> {
        self.fetch_cached_list(
            "popular_tv",
            "/tv/popular?language=en-US&page=1",
            Some(MediaType::Tv),
        )
        .await
    }

    async fn search_multi(&self, query: &str) -> CoreResult<Vec<TmdbSummary>> {
        let encoded = urlencoding::encode(query.trim());
        let raw: TmdbPagedResults = self
            .get_json(&format!(
                "/search/multi?query={encoded}&include_adult=false&language=en-US&page=1"
            ))
            .await?;
        Ok(raw
            .results
            .into_iter()
            .filter_map(|r| r.into_summary(None))
            .collect())
    }

    async fn movie_detail(&self, tmdb_id: u64) -> CoreResult<TmdbMovieDetail> {
        let raw: RawMovieDetail = self
            .get_json(&format!(
                "/movie/{tmdb_id}?append_to_response=credits&language=en-US"
            ))
            .await?;
        Ok(TmdbMovieDetail {
            tmdb_id: raw.id,
            title: raw.title,
            tagline: raw.tagline.filter(|s| !s.trim().is_empty()),
            overview: raw.overview.unwrap_or_default(),
            year: parse_year(raw.release_date.as_deref()),
            runtime_minutes: raw.runtime.filter(|r| *r > 0),
            rating: raw.vote_average,
            genres: raw.genres.into_iter().map(|g| g.name).collect(),
            poster_path: raw.poster_path,
            backdrop_path: raw.backdrop_path,
            cast: raw
                .credits
                .map(|c| {
                    c.cast
                        .into_iter()
                        .take(12)
                        .map(|m| TmdbCast {
                            name: m.name,
                            character: m.character,
                            profile_path: m.profile_path,
                        })
                        .collect()
                })
                .unwrap_or_default(),
        })
    }

    async fn tv_detail(&self, tmdb_id: u64) -> CoreResult<TmdbTvDetail> {
        let raw: RawTvDetail = self
            .get_json(&format!(
                "/tv/{tmdb_id}?append_to_response=credits,external_ids&language=en-US"
            ))
            .await?;
        let tvdb_id = raw.external_ids.as_ref().and_then(|e| e.tvdb_id);
        if let Some(id) = tvdb_id {
            let mut guard = self.tvdb_cache.write().await;
            guard.insert(
                tmdb_id,
                CachedValue {
                    value: Some(id),
                    expires_at: Instant::now() + Duration::from_secs(3600),
                },
            );
        }
        Ok(TmdbTvDetail {
            tmdb_id: raw.id,
            tvdb_id,
            title: raw.name,
            tagline: raw.tagline.filter(|s| !s.trim().is_empty()),
            overview: raw.overview.unwrap_or_default(),
            year: parse_year(raw.first_air_date.as_deref()),
            rating: raw.vote_average,
            genres: raw.genres.into_iter().map(|g| g.name).collect(),
            poster_path: raw.poster_path,
            backdrop_path: raw.backdrop_path,
            cast: raw
                .credits
                .map(|c| {
                    c.cast
                        .into_iter()
                        .take(12)
                        .map(|m| TmdbCast {
                            name: m.name,
                            character: m.character,
                            profile_path: m.profile_path,
                        })
                        .collect()
                })
                .unwrap_or_default(),
            seasons: raw
                .seasons
                .into_iter()
                .filter(|s| s.season_number > 0)
                .map(|s| TmdbSeasonSummary {
                    season_number: s.season_number,
                    name: s.name,
                    episode_count: s.episode_count,
                    poster_path: s.poster_path,
                })
                .collect(),
        })
    }

    async fn tv_season_episodes(
        &self,
        tmdb_id: u64,
        season_number: u32,
    ) -> CoreResult<Vec<TmdbEpisode>> {
        let raw: RawSeasonDetail = self
            .get_json(&format!(
                "/tv/{tmdb_id}/season/{season_number}?language=en-US"
            ))
            .await?;
        Ok(raw
            .episodes
            .into_iter()
            .map(|e| TmdbEpisode {
                season_number: e.season_number.unwrap_or(season_number),
                episode_number: e.episode_number,
                name: e.name,
                overview: e.overview.filter(|s| !s.trim().is_empty()),
                still_path: e.still_path,
                air_date: e.air_date.filter(|s| !s.trim().is_empty()),
            })
            .collect())
    }

    async fn tv_external_tvdb_id(&self, tmdb_id: u64) -> CoreResult<Option<u64>> {
        {
            let guard = self.tvdb_cache.read().await;
            if let Some(entry) = guard.get(&tmdb_id) {
                if entry.expires_at > Instant::now() {
                    return Ok(entry.value);
                }
            }
        }
        let raw: RawExternalIds = self
            .get_json(&format!("/tv/{tmdb_id}/external_ids"))
            .await?;
        {
            let mut guard = self.tvdb_cache.write().await;
            guard.insert(
                tmdb_id,
                CachedValue {
                    value: raw.tvdb_id,
                    expires_at: Instant::now() + Duration::from_secs(3600),
                },
            );
        }
        Ok(raw.tvdb_id)
    }
}

pub(crate) fn parse_year(date_str: Option<&str>) -> Option<u16> {
    let s = date_str?;
    if s.len() >= 4 {
        s[..4].parse::<u16>().ok()
    } else {
        None
    }
}

#[derive(Deserialize)]
struct TmdbPagedResults {
    #[serde(default)]
    results: Vec<RawSearchItem>,
}

#[derive(Deserialize)]
struct RawSearchItem {
    #[serde(default)]
    genre_ids: Vec<u64>,
    id: u64,
    media_type: Option<String>,
    title: Option<String>,
    name: Option<String>,
    overview: Option<String>,
    release_date: Option<String>,
    first_air_date: Option<String>,
    vote_average: Option<f64>,
    poster_path: Option<String>,
    backdrop_path: Option<String>,
}

impl RawSearchItem {
    fn into_summary(self, forced_type: Option<MediaType>) -> Option<TmdbSummary> {
        let media_type = match forced_type {
            Some(mt) => mt,
            None => match self.media_type.as_deref() {
                Some("movie") => MediaType::Movie,
                Some("tv") => MediaType::Tv,
                _ => return None,
            },
        };
        let title = match media_type {
            MediaType::Movie => self.title.or(self.name)?,
            MediaType::Tv => self.name.or(self.title)?,
        };
        let year = match media_type {
            MediaType::Movie => parse_year(self.release_date.as_deref()),
            MediaType::Tv => parse_year(self.first_air_date.as_deref()),
        };
        Some(TmdbSummary {
            genres: self.genre_ids.into_iter().filter_map(genre_name).map(str::to_owned).collect(),
            media_type,
            tmdb_id: self.id,
            title,
            overview: self.overview.unwrap_or_default(),
            year,
            rating: self.vote_average,
            poster_path: self.poster_path,
            backdrop_path: self.backdrop_path,
        })
    }
}

// TMDB list responses use numeric IDs. The movie and TV lists share a
// namespace, so summaries can expose the same names as detail responses.
pub(crate) fn genre_name(id: u64) -> Option<&'static str> {
    Some(match id {
        12 => "Adventure",
        14 => "Fantasy",
        16 => "Animation",
        18 => "Drama",
        27 => "Horror",
        28 => "Action",
        35 => "Comedy",
        36 => "History",
        37 => "Western",
        53 => "Thriller",
        80 => "Crime",
        99 => "Documentary",
        878 => "Science Fiction",
        9648 => "Mystery",
        10402 => "Music",
        10749 => "Romance",
        10751 => "Family",
        10752 => "War",
        10759 => "Action & Adventure",
        10762 => "Kids",
        10763 => "News",
        10764 => "Reality",
        10765 => "Sci-Fi & Fantasy",
        10766 => "Soap",
        10767 => "Talk",
        10768 => "War & Politics",
        10770 => "TV Movie",
        _ => return None,
    })
}

#[test]
fn summary_genres_accept_movie_tv_missing_and_unknown_ids() {
    for (json, kind, expected) in [
        (r#"{"id":1,"title":"Film","genre_ids":[28,35,99999]}"#, MediaType::Movie, vec!["Action", "Comedy"]),
        (r#"{"id":2,"name":"Show","genre_ids":[10765]}"#, MediaType::Tv, vec!["Sci-Fi & Fantasy"]),
        (r#"{"id":3,"name":"Show"}"#, MediaType::Tv, vec![]),
    ] {
        let raw: RawSearchItem = serde_json::from_str(json).unwrap();
        assert_eq!(raw.into_summary(Some(kind)).unwrap().genres, expected);
    }
}

#[derive(Deserialize)]
struct RawGenre {
    name: String,
}

#[derive(Deserialize)]
struct RawCredits {
    #[serde(default)]
    cast: Vec<RawCastMember>,
}

#[derive(Deserialize)]
struct RawCastMember {
    name: String,
    character: Option<String>,
    profile_path: Option<String>,
}

#[derive(Deserialize)]
struct RawExternalIds {
    tvdb_id: Option<u64>,
}

#[derive(Deserialize)]
struct RawMovieDetail {
    id: u64,
    title: String,
    tagline: Option<String>,
    overview: Option<String>,
    release_date: Option<String>,
    runtime: Option<u32>,
    vote_average: Option<f64>,
    #[serde(default)]
    genres: Vec<RawGenre>,
    poster_path: Option<String>,
    backdrop_path: Option<String>,
    credits: Option<RawCredits>,
}

#[derive(Deserialize)]
struct RawSeasonSummary {
    season_number: u32,
    name: String,
    #[serde(default)]
    episode_count: u32,
    poster_path: Option<String>,
}

#[derive(Deserialize)]
struct RawTvDetail {
    id: u64,
    name: String,
    tagline: Option<String>,
    overview: Option<String>,
    first_air_date: Option<String>,
    vote_average: Option<f64>,
    #[serde(default)]
    genres: Vec<RawGenre>,
    poster_path: Option<String>,
    backdrop_path: Option<String>,
    credits: Option<RawCredits>,
    external_ids: Option<RawExternalIds>,
    #[serde(default)]
    seasons: Vec<RawSeasonSummary>,
}

#[derive(Deserialize)]
struct RawSeasonDetail {
    #[serde(default)]
    episodes: Vec<RawEpisode>,
}

#[derive(Deserialize)]
struct RawEpisode {
    season_number: Option<u32>,
    episode_number: u32,
    name: String,
    overview: Option<String>,
    still_path: Option<String>,
    air_date: Option<String>,
}
