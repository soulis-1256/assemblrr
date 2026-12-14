use std::time::Duration;

use async_trait::async_trait;
use reqwest::Client;
use serde::Deserialize;
use serde_json::json;

use crate::error::{CoreError, CoreResult};
use crate::services::traits::{
    AddMovieRequest, ArrQualityProfile, ArrQueueRecord, ArrRootFolder, RadarrClient, RadarrMovie,
};

pub struct ReqwestRadarrClient {
    http: Client,
    base_url: String,
    api_key: Option<String>,
}

impl ReqwestRadarrClient {
    pub fn new(base_url: impl Into<String>, api_key: Option<String>) -> Self {
        let http = Client::builder()
            .timeout(Duration::from_secs(15))
            .build()
            .unwrap_or_else(|_| Client::new());
        Self {
            http,
            base_url: base_url.into().trim_end_matches('/').to_string(),
            api_key,
        }
    }

    fn key(&self) -> CoreResult<&str> {
        self.api_key
            .as_deref()
            .filter(|k| !k.is_empty())
            .ok_or_else(|| CoreError::NotConfigured("Radarr API key is not available".to_string()))
    }

    async fn get_json<T: for<'de> Deserialize<'de>>(&self, path: &str) -> CoreResult<T> {
        let resp = self
            .http
            .get(format!("{}{}", self.base_url, path))
            .header("X-Api-Key", self.key()?)
            .send()
            .await
            .map_err(|e| CoreError::Upstream {
                service: "radarr".to_string(),
                message: e.to_string(),
            })?;
        if !resp.status().is_success() {
            let status = resp.status();
            let text = resp.text().await.unwrap_or_default();
            return Err(CoreError::Upstream {
                service: "radarr".to_string(),
                message: format!("HTTP {status}: {}", text.chars().take(200).collect::<String>()),
            });
        }
        resp.json::<T>().await.map_err(|e| CoreError::Upstream {
            service: "radarr".to_string(),
            message: format!("invalid JSON: {e}"),
        })
    }

    pub async fn ensure_root_folder(&self, path: &str) -> CoreResult<()> {
        let existing = self.list_root_folders().await?;
        if existing.iter().any(|f| f.path == path) {
            return Ok(());
        }
        let resp = self
            .http
            .post(format!("{}/api/v3/rootfolder", self.base_url))
            .header("X-Api-Key", self.key()?)
            .json(&json!({ "path": path }))
            .send()
            .await
            .map_err(|e| CoreError::Upstream {
                service: "radarr".to_string(),
                message: e.to_string(),
            })?;
        if !resp.status().is_success() {
            return Err(CoreError::Upstream {
                service: "radarr".to_string(),
                message: format!("add rootfolder HTTP {}", resp.status()),
            });
        }
        Ok(())
    }
}

#[async_trait]
impl RadarrClient for ReqwestRadarrClient {
    async fn list_movies(&self) -> CoreResult<Vec<RadarrMovie>> {
        let raw: Vec<RawMovie> = self.get_json("/api/v3/movie").await?;
        Ok(raw
            .into_iter()
            .map(|m| RadarrMovie {
                id: m.id,
                tmdb_id: m.tmdb_id,
                title: m.title,
                monitored: m.monitored,
                has_file: m.has_file,
            })
            .collect())
    }

    async fn get_queue(&self) -> CoreResult<Vec<ArrQueueRecord>> {
        let raw: RawQueuePage = self
            .get_json("/api/v3/queue?page=1&pageSize=100&includeMovie=true")
            .await?;
        Ok(raw
            .records
            .into_iter()
            .map(|r| ArrQueueRecord {
                id: r.id,
                movie_id: r.movie_id,
                series_id: None,
                episode_id: None,
                tmdb_id: r.movie.as_ref().map(|m| m.tmdb_id),
                tvdb_id: None,
                title: r.title.unwrap_or_else(|| "Movie download".to_string()),
                status: r.status.unwrap_or_else(|| "queued".to_string()),
                tracked_download_state: r.tracked_download_state,
                size: r.size.unwrap_or(0.0),
                sizeleft: r.sizeleft.unwrap_or(0.0),
                timeleft: r.timeleft,
            })
            .collect())
    }

    async fn list_root_folders(&self) -> CoreResult<Vec<ArrRootFolder>> {
        self.get_json("/api/v3/rootfolder").await
    }

    async fn list_quality_profiles(&self) -> CoreResult<Vec<ArrQualityProfile>> {
        self.get_json("/api/v3/qualityprofile").await
    }

    async fn add_movie(&self, req: &AddMovieRequest) -> CoreResult<RadarrMovie> {
        let payload = json!({
            "title": req.title,
            "tmdbId": req.tmdb_id,
            "year": req.year,
            "qualityProfileId": req.quality_profile_id,
            "monitored": true,
            "minimumAvailability": "announced",
            "rootFolderPath": req.root_folder_path,
            "addOptions": {
                "searchForMovie": true,
            }
        });
        let resp = self
            .http
            .post(format!("{}/api/v3/movie", self.base_url))
            .header("X-Api-Key", self.key()?)
            .json(&payload)
            .send()
            .await
            .map_err(|e| CoreError::Upstream {
                service: "radarr".to_string(),
                message: e.to_string(),
            })?;
        if !resp.status().is_success() {
            let status = resp.status();
            let text = resp.text().await.unwrap_or_default();
            return Err(CoreError::Upstream {
                service: "radarr".to_string(),
                message: format!("add movie HTTP {status}: {}", text.chars().take(240).collect::<String>()),
            });
        }
        let m: RawMovie = resp.json().await.map_err(|e| CoreError::Upstream {
            service: "radarr".to_string(),
            message: format!("invalid movie response: {e}"),
        })?;
        Ok(RadarrMovie {
            id: m.id,
            tmdb_id: m.tmdb_id,
            title: m.title,
            monitored: m.monitored,
            has_file: m.has_file,
        })
    }

    async fn delete_queue_item(&self, queue_id: u64, remove_from_client: bool) -> CoreResult<()> {
        let resp = self
            .http
            .delete(format!(
                "{}/api/v3/queue/{queue_id}?removeFromClient={remove_from_client}&blocklist=false",
                self.base_url
            ))
            .header("X-Api-Key", self.key()?)
            .send()
            .await
            .map_err(|e| CoreError::Upstream {
                service: "radarr".to_string(),
                message: e.to_string(),
            })?;
        if !resp.status().is_success() && resp.status().as_u16() != 404 {
            let status = resp.status();
            let text = resp.text().await.unwrap_or_default();
            return Err(CoreError::Upstream {
                service: "radarr".to_string(),
                message: format!("delete queue HTTP {status}: {text}"),
            });
        }
        Ok(())
    }

    async fn delete_movie(&self, movie_id: u64, delete_files: bool) -> CoreResult<()> {
        let resp = self
            .http
            .delete(format!(
                "{}/api/v3/movie/{movie_id}?deleteFiles={delete_files}&addImportExclusion=false",
                self.base_url
            ))
            .header("X-Api-Key", self.key()?)
            .send()
            .await
            .map_err(|e| CoreError::Upstream {
                service: "radarr".to_string(),
                message: e.to_string(),
            })?;
        if !resp.status().is_success() && resp.status().as_u16() != 404 {
            let status = resp.status();
            return Err(CoreError::Upstream {
                service: "radarr".to_string(),
                message: format!("delete movie HTTP {status}"),
            });
        }
        Ok(())
    }

    async fn check_health(&self) -> CoreResult<()> {
        let _ = self
            .http
            .post(format!("{}/api/v3/command", self.base_url))
            .header("X-Api-Key", self.key()?)
            .json(&json!({ "name": "CheckHealth" }))
            .send()
            .await;
        Ok(())
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawMovie {
    id: u64,
    tmdb_id: u64,
    title: String,
    #[serde(default)]
    monitored: bool,
    #[serde(default)]
    has_file: bool,
}

#[derive(Deserialize)]
struct RawQueuePage {
    #[serde(default)]
    records: Vec<RawQueueRecord>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawQueueMovie {
    tmdb_id: u64,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawQueueRecord {
    id: u64,
    movie_id: Option<u64>,
    movie: Option<RawQueueMovie>,
    title: Option<String>,
    status: Option<String>,
    tracked_download_state: Option<String>,
    size: Option<f64>,
    sizeleft: Option<f64>,
    timeleft: Option<String>,
}
