use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use assemblrr_protocol::MediaType;
use async_trait::async_trait;
use reqwest::Client;
use serde::de::DeserializeOwned;
use serde::Deserialize;
use serde_json::{json, Value};
use tokio::sync::RwLock;

use crate::config::read_seerr_api_key;
use crate::error::{CoreError, CoreResult};
use crate::services::tmdb::{genre_name, parse_year};
use crate::services::traits::{
    ArrQualityProfile, TmdbCast, TmdbClient, TmdbEpisode, TmdbMovieDetail, TmdbSeasonSummary,
    TmdbSummary, TmdbTvDetail,
};

pub struct ReqwestSeerrClient {
    http: Client,
    base_url: String,
}

impl ReqwestSeerrClient {
    pub fn new(base_url: impl Into<String>) -> Self {
        let http = Client::builder()
            .cookie_store(true)
            .timeout(Duration::from_secs(20))
            .build()
            .unwrap_or_else(|_| Client::new());
        Self {
            http,
            base_url: base_url.into().trim_end_matches('/').to_string(),
        }
    }

    pub async fn wait_ready(&self) -> CoreResult<Value> {
        let url = format!("{}/api/v1/settings/public", self.base_url);
        for _ in 0..40 {
            if let Ok(resp) = self.http.get(&url).send().await {
                if resp.status().is_success() {
                    if let Ok(body) = resp.json::<Value>().await {
                        return Ok(body);
                    }
                }
            }
            tokio::time::sleep(Duration::from_secs(2)).await;
        }
        Err(CoreError::Upstream {
            service: "seerr".to_string(),
            message: "Seerr API did not become ready in time".to_string(),
        })
    }

    async fn auth_jellyfin(
        &self,
        username: &str,
        password: &str,
        include_server: bool,
    ) -> CoreResult<Value> {
        let payload = if include_server {
            json!({
                "username": username,
                "password": password,
                "hostname": "jellyfin",
                "port": 8096,
                "useSsl": false,
                "urlBase": "",
                "email": "",
                "serverType": 2,
            })
        } else {
            json!({
                "username": username,
                "password": password,
            })
        };

        let resp = self
            .http
            .post(format!("{}/api/v1/auth/jellyfin", self.base_url))
            .json(&payload)
            .send()
            .await
            .map_err(|e| CoreError::Upstream {
                service: "seerr".to_string(),
                message: e.to_string(),
            })?;
        let status = resp.status();
        let text = resp.text().await.unwrap_or_default();
        let body: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
        if !status.is_success() {
            let msg = body
                .get("message")
                .or_else(|| body.get("error"))
                .and_then(Value::as_str)
                .unwrap_or(&text);
            return Err(CoreError::Upstream {
                service: "seerr".to_string(),
                message: format!("Jellyfin auth HTTP {status}: {}", msg.chars().take(200).collect::<String>()),
            });
        }
        if let Some(err) = body.get("error").and_then(Value::as_str) {
            if !err.to_ascii_lowercase().contains("already configured") {
                return Err(CoreError::Upstream {
                    service: "seerr".to_string(),
                    message: format!("Jellyfin auth error: {err}"),
                });
            }
        }
        Ok(body)
    }

    async fn existing_service_id(&self, service_type: &str) -> CoreResult<Option<u64>> {
        let resp = self
            .http
            .get(format!("{}/api/v1/settings/{service_type}", self.base_url))
            .send()
            .await
            .map_err(|e| CoreError::Upstream {
                service: "seerr".to_string(),
                message: e.to_string(),
            })?;
        if !resp.status().is_success() {
            return Ok(None);
        }
        let items: Vec<Value> = resp.json().await.unwrap_or_default();
        Ok(items
            .first()
            .and_then(|item| item.get("id"))
            .and_then(Value::as_u64))
    }

    async fn connect_arr_service(
        &self,
        service_type: &str,
        port: u16,
        api_key: &str,
        profile: &ArrQualityProfile,
        active_directory: &str,
    ) -> CoreResult<()> {
        let existing_id = self.existing_service_id(service_type).await?;
        let payload = build_seerr_arr_payload(
            service_type,
            port,
            api_key,
            profile.id,
            &profile.name,
            active_directory,
        );

        let resp = if let Some(id) = existing_id {
            self.http
                .put(format!(
                    "{}/api/v1/settings/{service_type}/{id}",
                    self.base_url
                ))
                .json(&payload)
                .send()
                .await
        } else {
            self.http
                .post(format!("{}/api/v1/settings/{service_type}", self.base_url))
                .json(&payload)
                .send()
                .await
        }
        .map_err(|e| CoreError::Upstream {
            service: "seerr".to_string(),
            message: e.to_string(),
        })?;

        if !resp.status().is_success() {
            let status = resp.status();
            let text = resp.text().await.unwrap_or_default();
            return Err(CoreError::Upstream {
                service: "seerr".to_string(),
                message: format!(
                    "failed to configure {service_type} (HTTP {status}): {}",
                    text.chars().take(200).collect::<String>()
                ),
            });
        }
        Ok(())
    }

    async fn send_sync(request: reqwest::RequestBuilder) -> CoreResult<reqwest::Response> {
        request
            .send()
            .await
            .and_then(reqwest::Response::error_for_status)
            .map_err(|e| CoreError::Upstream {
                service: "seerr".into(),
                message: format!("Library sync failed: {e}"),
            })
    }

    async fn sync_and_enable_jellyfin_libraries(&self) -> CoreResult<()> {
        let base = format!("{}/api/v1/settings/jellyfin", self.base_url);
        let libs: Vec<Value> = Self::send_sync(
            self.http
                .post(format!("{base}/library/sync"))
                .json(&json!({})),
        )
        .await?
        .json()
        .await
        .map_err(|e| CoreError::Upstream {
            service: "seerr".into(),
            message: format!("Invalid library list: {e}"),
        })?;
        for lib in libs {
            if !matches!(lib["type"].as_str(), Some("movie" | "show")) || lib["enabled"] == true {
                continue;
            }
            if let Some(id) = lib["id"].as_str().filter(|id| !id.is_empty()) {
                Self::send_sync(
                    self.http
                        .put(format!("{base}/library/{}", urlencoding::encode(id)))
                        .json(&json!({ "enabled": true })),
                )
                .await?;
            }
        }
        Self::send_sync(
            self.http
                .post(format!("{base}/sync"))
                .json(&json!({ "start": true })),
        )
        .await?;
        Ok(())
    }

    /// Triggers Seerr's `download-sync` job so cleared or healed Radarr/Sonarr
    /// queue entries disappear immediately from Seerr's processing status.
    pub async fn trigger_download_sync(&self, api_key: &str) -> CoreResult<()> {
        let req = self
            .http
            .post(format!(
                "{}/api/v1/settings/jobs/download-sync/run",
                self.base_url
            ))
            .header("X-API-Key", api_key);
        Self::send_sync(req).await?;
        Ok(())
    }

    /// The Jellyfin scanner discovers additions. Only the availability job
    /// checks previously available items for removals in both Jellyfin and *arr.
    pub async fn reconcile_library(&self, api_key: &str) -> CoreResult<()> {
        let settings = format!("{}/api/v1/settings", self.base_url);
        let discover = self
            .http
            .post(format!("{settings}/jellyfin/sync"))
            .header("X-API-Key", api_key)
            .json(&json!({ "start": true }));
        let availability = self
            .http
            .post(format!("{settings}/jobs/availability-sync/run"))
            .header("X-API-Key", api_key);
        let downloads = self
            .http
            .post(format!("{settings}/jobs/download-sync/run"))
            .header("X-API-Key", api_key);
        let (added, removed, _) = tokio::join!(
            Self::send_sync(discover),
            Self::send_sync(availability),
            Self::send_sync(downloads),
        );
        added?;
        removed?;
        Ok(())
    }

    /// Initializes Seerr against Jellyfin (if uninitialized), opens an authenticated
    /// session, enables Jellyfin libraries + scan, and connects or updates Radarr
    /// and Sonarr with the active TRaSH profiles.
    pub async fn wire_seerr(
        &self,
        username: &str,
        password: &str,
        radarr: Option<(&str, &ArrQualityProfile)>,
        sonarr: Option<(&str, &ArrQualityProfile)>,
    ) -> CoreResult<()> {
        let public = self.wait_ready().await?;
        let initialized = public
            .get("initialized")
            .and_then(Value::as_bool)
            .unwrap_or(false);

        if initialized {
            if self.auth_jellyfin(username, password, false).await.is_err() {
                self.auth_jellyfin(username, password, true).await?;
            }
        } else {
            if let Err(first_err) = self.auth_jellyfin(username, password, true).await {
                // If Seerr already bound Jellyfin on an earlier partial attempt, retry plain login.
                if self.auth_jellyfin(username, password, false).await.is_err() {
                    return Err(first_err);
                }
            }
            let init_resp = self
                .http
                .post(format!("{}/api/v1/settings/initialize", self.base_url))
                .json(&json!({}))
                .send()
                .await
                .map_err(|e| CoreError::Upstream {
                    service: "seerr".to_string(),
                    message: e.to_string(),
                })?;
            if !init_resp.status().is_success() {
                let status = init_resp.status();
                let text = init_resp.text().await.unwrap_or_default();
                return Err(CoreError::Upstream {
                    service: "seerr".to_string(),
                    message: format!(
                        "failed to finalize Seerr setup (HTTP {status}): {}",
                        text.chars().take(200).collect::<String>()
                    ),
                });
            }
        }

        if let Some((api_key, profile)) = radarr {
            self.connect_arr_service("radarr", 7878, api_key, profile, "/data/media/movies")
                .await?;
        }
        if let Some((api_key, profile)) = sonarr {
            self.connect_arr_service("sonarr", 8989, api_key, profile, "/data/media/tv")
                .await?;
        }

        // Enable Movies & TV libraries in Seerr and kick off a Jellyfin scan so
        // titles already in Jellyfin immediately show as Available instead of Request.
        self.sync_and_enable_jellyfin_libraries().await
    }
}

/// Builds a single-instance Radarr or Sonarr server payload for Seerr.
///
/// Single-instance setup uses `is4k = false`: Seerr treats `is4k = true` as a
/// secondary 4K-only server and rejects default requests when no non-4K server
/// exists; actual 4K quality is governed by `activeProfileName`.
pub fn build_seerr_arr_payload(
    service_type: &str,
    port: u16,
    api_key: &str,
    profile_id: u64,
    profile_name: &str,
    active_directory: &str,
) -> Value {
    let display_name = match service_type {
        "radarr" => "Radarr",
        "sonarr" => "Sonarr",
        other => other,
    };
    let mut payload = json!({
        "name": display_name,
        "hostname": service_type,
        "port": port,
        "apiKey": api_key,
        "useSsl": false,
        "baseUrl": "",
        "isDefault": true,
        "is4k": false,
        "minimumAvailability": "released",
        "syncEnabled": true,
        "activeProfileId": profile_id,
        "activeProfileName": profile_name,
        "activeDirectory": active_directory,
        "tags": [],
    });
    if service_type == "sonarr" {
        if let Some(obj) = payload.as_object_mut() {
            obj.insert("enableSeasonFolders".into(), json!(true));
        }
    }
    payload
}

/// Picks the target quality profile for Seerr, matching Recyclarr's promoted profile first.
pub fn resolve_seerr_profile(
    profiles: &[ArrQualityProfile],
    preferred: &str,
    fallback: &str,
) -> Option<ArrQualityProfile> {
    profiles
        .iter()
        .find(|p| p.name.eq_ignore_ascii_case(preferred))
        .or_else(|| {
            profiles
                .iter()
                .find(|p| p.name.eq_ignore_ascii_case(fallback))
        })
        .or_else(|| profiles.iter().find(|p| p.id == 1))
        .or_else(|| profiles.first())
        .cloned()
}

// ---------------------------------------------------------------------------
// Local Seerr-backed TMDB metadata & discovery client
// ---------------------------------------------------------------------------

struct CachedValue<T> {
    value: T,
    expires_at: Instant,
}

/// Implements `TmdbClient` via the local Seerr container (`http://127.0.0.1:5055`),
/// eliminating the need to bundle a personal TMDB API key in public releases.
pub struct ReqwestSeerrMetadataClient {
    http: Client,
    base_url: String,
    install_dir: Option<PathBuf>,
    api_key_override: Option<String>,
    list_cache: Arc<RwLock<HashMap<String, CachedValue<Vec<TmdbSummary>>>>>,
    tvdb_cache: Arc<RwLock<HashMap<u64, CachedValue<Option<u64>>>>>,
}

impl ReqwestSeerrMetadataClient {
    pub fn new(base_url: impl Into<String>, install_dir: PathBuf) -> Self {
        let http = Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(15))
            .build()
            .unwrap_or_else(|_| Client::new());
        Self {
            http,
            base_url: base_url.into().trim_end_matches('/').to_string(),
            install_dir: Some(install_dir),
            api_key_override: None,
            list_cache: Arc::new(RwLock::new(HashMap::new())),
            tvdb_cache: Arc::new(RwLock::new(HashMap::new())),
        }
    }

    pub fn with_api_key(base_url: impl Into<String>, api_key: String) -> Self {
        let http = Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(15))
            .build()
            .unwrap_or_else(|_| Client::new());
        Self {
            http,
            base_url: base_url.into().trim_end_matches('/').to_string(),
            install_dir: None,
            api_key_override: Some(api_key),
            list_cache: Arc::new(RwLock::new(HashMap::new())),
            tvdb_cache: Arc::new(RwLock::new(HashMap::new())),
        }
    }

    pub fn unconfigured() -> Self {
        Self {
            http: Client::new(),
            base_url: String::new(),
            install_dir: None,
            api_key_override: None,
            list_cache: Arc::new(RwLock::new(HashMap::new())),
            tvdb_cache: Arc::new(RwLock::new(HashMap::new())),
        }
    }

    fn resolve_api_key(&self) -> CoreResult<String> {
        if let Some(k) = &self.api_key_override {
            if !k.trim().is_empty() {
                return Ok(k.clone());
            }
        }
        if let Some(dir) = &self.install_dir {
            if let Some(k) = read_seerr_api_key(dir) {
                return Ok(k);
            }
            return Err(CoreError::Upstream {
                service: "seerr".to_string(),
                message: "Discovery service (Seerr) is starting up — try again in a few seconds."
                    .to_string(),
            });
        }
        Err(CoreError::NotConfigured(
            "Discovery service (Seerr) is not installed yet — complete setup first.".to_string(),
        ))
    }

    async fn get_json<T: DeserializeOwned>(&self, path: &str) -> CoreResult<T> {
        let key = self.resolve_api_key()?;
        let url = format!("{}{}", self.base_url, path);
        let resp = self
            .http
            .get(&url)
            .header("X-API-Key", &key)
            .header("Accept", "application/json")
            .send()
            .await
            .map_err(|e| {
                let msg = if e.is_connect() || e.is_timeout() {
                    "Discovery service (Seerr) is starting up or offline — try again in a moment."
                        .to_string()
                } else {
                    e.to_string()
                };
                CoreError::Upstream {
                    service: "seerr".to_string(),
                    message: msg,
                }
            })?;

        if !resp.status().is_success() {
            let status = resp.status();
            let body = resp.text().await.unwrap_or_default();
            let msg = if status.as_u16() == 403 || status.as_u16() == 401 {
                "Discovery service (Seerr) is still finishing initialization — try again in a few seconds."
                    .to_string()
            } else {
                format!("HTTP {status}: {}", body.chars().take(200).collect::<String>())
            };
            return Err(CoreError::Upstream {
                service: "seerr".to_string(),
                message: msg,
            });
        }

        resp.json::<T>().await.map_err(|e| CoreError::Upstream {
            service: "seerr".to_string(),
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

        let raw: SeerrPagedResults = self.get_json(path).await?;
        let items: Vec<TmdbSummary> = raw
            .results
            .into_iter()
            .filter_map(|r| r.into_summary(forced_type))
            .collect();

        if !items.is_empty() {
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
impl TmdbClient for ReqwestSeerrMetadataClient {
    async fn trending_movies(&self) -> CoreResult<Vec<TmdbSummary>> {
        self.fetch_cached_list(
            "trending_movies",
            "/api/v1/discover/trending?mediaType=movie&timeWindow=week&language=en&page=1",
            Some(MediaType::Movie),
        )
        .await
    }

    async fn trending_tv(&self) -> CoreResult<Vec<TmdbSummary>> {
        self.fetch_cached_list(
            "trending_tv",
            "/api/v1/discover/trending?mediaType=tv&timeWindow=week&language=en&page=1",
            Some(MediaType::Tv),
        )
        .await
    }

    async fn popular_movies(&self) -> CoreResult<Vec<TmdbSummary>> {
        self.fetch_cached_list(
            "popular_movies",
            "/api/v1/discover/movies?page=1&language=en",
            Some(MediaType::Movie),
        )
        .await
    }

    async fn popular_tv(&self) -> CoreResult<Vec<TmdbSummary>> {
        self.fetch_cached_list(
            "popular_tv",
            "/api/v1/discover/tv?page=1&language=en",
            Some(MediaType::Tv),
        )
        .await
    }

    async fn search_multi(&self, query: &str) -> CoreResult<Vec<TmdbSummary>> {
        let encoded = urlencoding::encode(query.trim());
        let raw: SeerrPagedResults = self
            .get_json(&format!("/api/v1/search?query={encoded}&page=1&language=en"))
            .await?;
        Ok(raw
            .results
            .into_iter()
            .filter_map(|r| r.into_summary(None))
            .collect())
    }

    async fn movie_detail(&self, tmdb_id: u64) -> CoreResult<TmdbMovieDetail> {
        let raw: SeerrMovieDetail = self
            .get_json(&format!("/api/v1/movie/{tmdb_id}?language=en"))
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
        let raw: SeerrTvDetail = self
            .get_json(&format!("/api/v1/tv/{tmdb_id}?language=en"))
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
                    name: s
                        .name
                        .filter(|n| !n.trim().is_empty())
                        .unwrap_or_else(|| format!("Season {}", s.season_number)),
                    episode_count: s.episode_count.unwrap_or(0),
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
        let raw: SeerrSeasonDetail = self
            .get_json(&format!(
                "/api/v1/tv/{tmdb_id}/season/{season_number}?language=en"
            ))
            .await?;
        Ok(raw
            .episodes
            .into_iter()
            .map(|e| TmdbEpisode {
                season_number: e.season_number.unwrap_or(season_number),
                episode_number: e.episode_number,
                name: e
                    .name
                    .filter(|n| !n.trim().is_empty())
                    .unwrap_or_else(|| format!("Episode {}", e.episode_number)),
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
        let raw: SeerrTvExternalLookup = self
            .get_json(&format!("/api/v1/tv/{tmdb_id}?language=en"))
            .await?;
        let tvdb_id = raw.external_ids.and_then(|e| e.tvdb_id);
        {
            let mut guard = self.tvdb_cache.write().await;
            guard.insert(
                tmdb_id,
                CachedValue {
                    value: tvdb_id,
                    expires_at: Instant::now() + Duration::from_secs(3600),
                },
            );
        }
        Ok(tvdb_id)
    }
}

#[derive(Deserialize)]
struct SeerrPagedResults {
    #[serde(default)]
    results: Vec<SeerrSearchItem>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SeerrSearchItem {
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

impl SeerrSearchItem {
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
            genres: self
                .genre_ids
                .into_iter()
                .filter_map(genre_name)
                .map(str::to_owned)
                .collect(),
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

#[derive(Deserialize)]
struct SeerrGenre {
    name: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SeerrCastMember {
    name: String,
    character: Option<String>,
    profile_path: Option<String>,
}

#[derive(Deserialize)]
struct SeerrCredits {
    #[serde(default)]
    cast: Vec<SeerrCastMember>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SeerrExternalIds {
    tvdb_id: Option<u64>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SeerrMovieDetail {
    id: u64,
    title: String,
    tagline: Option<String>,
    overview: Option<String>,
    release_date: Option<String>,
    runtime: Option<u32>,
    vote_average: Option<f64>,
    #[serde(default)]
    genres: Vec<SeerrGenre>,
    poster_path: Option<String>,
    backdrop_path: Option<String>,
    credits: Option<SeerrCredits>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SeerrSeasonSummary {
    season_number: u32,
    name: Option<String>,
    episode_count: Option<u32>,
    poster_path: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SeerrTvDetail {
    id: u64,
    name: String,
    tagline: Option<String>,
    overview: Option<String>,
    first_air_date: Option<String>,
    vote_average: Option<f64>,
    #[serde(default)]
    genres: Vec<SeerrGenre>,
    poster_path: Option<String>,
    backdrop_path: Option<String>,
    credits: Option<SeerrCredits>,
    external_ids: Option<SeerrExternalIds>,
    #[serde(default)]
    seasons: Vec<SeerrSeasonSummary>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SeerrTvExternalLookup {
    external_ids: Option<SeerrExternalIds>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SeerrEpisode {
    season_number: Option<u32>,
    episode_number: u32,
    name: Option<String>,
    overview: Option<String>,
    still_path: Option<String>,
    air_date: Option<String>,
}

#[derive(Deserialize)]
struct SeerrSeasonDetail {
    #[serde(default)]
    episodes: Vec<SeerrEpisode>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_radarr_and_sonarr_payloads_with_single_instance_flags() {
        let radarr = build_seerr_arr_payload(
            "radarr",
            7878,
            "r-key",
            1,
            "assemblrr 4K Bluray + WEB",
            "/data/media/movies",
        );
        assert_eq!(radarr["name"], "Radarr");
        assert_eq!(radarr["isDefault"], true);
        assert_eq!(radarr["is4k"], false);
        assert_eq!(radarr["activeDirectory"], "/data/media/movies");
        assert!(radarr.get("enableSeasonFolders").is_none());

        let sonarr = build_seerr_arr_payload(
            "sonarr",
            8989,
            "s-key",
            1,
            "assemblrr 4K WEB",
            "/data/media/tv",
        );
        assert_eq!(sonarr["name"], "Sonarr");
        assert_eq!(sonarr["enableSeasonFolders"], true);
        assert_eq!(sonarr["activeDirectory"], "/data/media/tv");
    }

    #[test]
    fn resolves_seerr_profile_by_preference_then_fallback_then_id_one() {
        let profiles = vec![
            ArrQualityProfile {
                id: 1,
                name: "assemblrr 4K Bluray + WEB".into(),
            },
            ArrQualityProfile {
                id: 4,
                name: "HD-1080p".into(),
            },
        ];
        assert_eq!(
            resolve_seerr_profile(&profiles, "assemblrr 4K Bluray + WEB", "Ultra-HD")
                .unwrap()
                .id,
            1
        );
        assert_eq!(
            resolve_seerr_profile(&profiles, "Missing", "HD-1080p")
                .unwrap()
                .id,
            4
        );
        assert_eq!(
            resolve_seerr_profile(&profiles, "Missing", "Also Missing")
                .unwrap()
                .id,
            1
        );
    }

    #[tokio::test]
    async fn seerr_metadata_client_parses_all_discovery_and_detail_endpoints() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        let api_key = "seerr-test-api-key";
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else {
                    break;
                };
                tokio::spawn(async move {
                    let mut buf = vec![0u8; 4096];
                    let n = sock.read(&mut buf).await.unwrap_or(0);
                    let req = String::from_utf8_lossy(&buf[..n]);
                    assert!(
                        req.to_ascii_lowercase()
                            .contains("x-api-key: seerr-test-api-key"),
                        "missing X-API-Key header: {req}"
                    );
                    let path = req
                        .lines()
                        .next()
                        .and_then(|l| l.split_whitespace().nth(1))
                        .unwrap_or("/");
                    let body = if path.starts_with("/api/v1/discover/trending") {
                        json!({
                            "page": 1,
                            "results": [{
                                "id": 27205,
                                "mediaType": "movie",
                                "title": "Inception",
                                "overview": "Dream heist",
                                "releaseDate": "2010-07-16",
                                "voteAverage": 8.4,
                                "genreIds": [28, 878],
                                "posterPath": "/poster.jpg",
                                "backdropPath": "/backdrop.jpg"
                            }]
                        })
                    } else if path.starts_with("/api/v1/discover/movies") {
                        json!({
                            "page": 1,
                            "results": [{
                                "id": 157336,
                                "mediaType": "movie",
                                "title": "Interstellar",
                                "overview": "Space",
                                "releaseDate": "2014-11-07",
                                "voteAverage": 8.5,
                                "genreIds": [12, 18, 878],
                                "posterPath": "/inter.jpg",
                                "backdropPath": "/inter_bg.jpg"
                            }]
                        })
                    } else if path.starts_with("/api/v1/discover/tv") {
                        json!({
                            "page": 1,
                            "results": [{
                                "id": 1396,
                                "mediaType": "tv",
                                "name": "Breaking Bad",
                                "overview": "Chemistry",
                                "firstAirDate": "2008-01-20",
                                "voteAverage": 8.9,
                                "genreIds": [18, 80],
                                "posterPath": "/bb.jpg",
                                "backdropPath": "/bb_bg.jpg"
                            }]
                        })
                    } else if path.starts_with("/api/v1/search") {
                        json!({
                            "page": 1,
                            "results": [
                                {"id": 1, "mediaType": "person", "name": "Ignored Person"},
                                {
                                    "id": 1396,
                                    "mediaType": "tv",
                                    "name": "Breaking Bad",
                                    "firstAirDate": "2008-01-20",
                                    "genreIds": [18]
                                }
                            ]
                        })
                    } else if path.starts_with("/api/v1/movie/27205") {
                        json!({
                            "id": 27205,
                            "title": "Inception",
                            "tagline": "Your mind is the scene of the crime.",
                            "overview": "Dream heist",
                            "releaseDate": "2010-07-16",
                            "runtime": 148,
                            "voteAverage": 8.4,
                            "genres": [{"id": 28, "name": "Action"}],
                            "posterPath": "/poster.jpg",
                            "backdropPath": "/backdrop.jpg",
                            "credits": {
                                "cast": [{"name": "Leonardo DiCaprio", "character": "Cobb", "profilePath": "/leo.jpg"}]
                            }
                        })
                    } else if path.starts_with("/api/v1/tv/1396/season/1") {
                        json!({
                            "seasonNumber": 1,
                            "episodes": [{
                                "seasonNumber": 1,
                                "episodeNumber": 1,
                                "name": "Pilot",
                                "overview": "First episode",
                                "stillPath": "/ep1.jpg",
                                "airDate": "2008-01-20"
                            }]
                        })
                    } else if path.starts_with("/api/v1/tv/1396") {
                        json!({
                            "id": 1396,
                            "name": "Breaking Bad",
                            "tagline": "All Hail the King",
                            "overview": "Chemistry",
                            "firstAirDate": "2008-01-20",
                            "voteAverage": 8.9,
                            "genres": [{"id": 18, "name": "Drama"}],
                            "posterPath": "/bb.jpg",
                            "backdropPath": "/bb_bg.jpg",
                            "externalIds": {"tvdbId": 81189},
                            "credits": {
                                "cast": [{"name": "Bryan Cranston", "character": "Walter White", "profilePath": "/bryan.jpg"}]
                            },
                            "seasons": [
                                {"seasonNumber": 0, "name": "Specials", "episodeCount": 5},
                                {"seasonNumber": 1, "name": "Season 1", "episodeCount": 7, "posterPath": "/s1.jpg"}
                            ]
                        })
                    } else {
                        json!({})
                    };
                    let body_str = body.to_string();
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        body_str.len(),
                        body_str
                    );
                    let _ = sock.write_all(resp.as_bytes()).await;
                });
            }
        });

        let client = ReqwestSeerrMetadataClient::with_api_key(
            format!("http://{addr}"),
            api_key.to_string(),
        );

        let trending = client.trending_movies().await.unwrap();
        assert_eq!(trending.len(), 1);
        assert_eq!(trending[0].title, "Inception");
        assert_eq!(trending[0].year, Some(2010));
        assert_eq!(trending[0].genres, vec!["Action", "Science Fiction"]);

        let pop_movies = client.popular_movies().await.unwrap();
        assert_eq!(pop_movies[0].title, "Interstellar");

        let pop_tv = client.popular_tv().await.unwrap();
        assert_eq!(pop_tv[0].title, "Breaking Bad");

        let search = client.search_multi("Breaking Bad").await.unwrap();
        assert_eq!(search.len(), 1);
        assert_eq!(search[0].media_type, MediaType::Tv);

        let movie = client.movie_detail(27205).await.unwrap();
        assert_eq!(movie.runtime_minutes, Some(148));
        assert_eq!(movie.cast[0].name, "Leonardo DiCaprio");

        let tv = client.tv_detail(1396).await.unwrap();
        assert_eq!(tv.tvdb_id, Some(81189));
        assert_eq!(tv.seasons.len(), 1);
        assert_eq!(tv.seasons[0].season_number, 1);

        let eps = client.tv_season_episodes(1396, 1).await.unwrap();
        assert_eq!(eps.len(), 1);
        assert_eq!(eps[0].name, "Pilot");
        assert_eq!(eps[0].air_date.as_deref(), Some("2008-01-20"));

        // Cached from tv_detail
        assert_eq!(client.tv_external_tvdb_id(1396).await.unwrap(), Some(81189));

        server.abort();
    }
}
