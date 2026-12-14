use std::time::Duration;

use async_trait::async_trait;
use reqwest::Client;
use serde::Deserialize;
use serde_json::json;

use crate::error::{CoreError, CoreResult};
use crate::services::traits::{
    ArrQualityProfile, ArrQueueRecord, ArrRootFolder, SonarrClient, SonarrSeason, SonarrSeries,
};

pub struct ReqwestSonarrClient {
    http: Client,
    base_url: String,
    api_key: Option<String>,
}

impl ReqwestSonarrClient {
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
            .ok_or_else(|| CoreError::NotConfigured("Sonarr API key is not available".to_string()))
    }

    async fn get_json<T: for<'de> Deserialize<'de>>(&self, path: &str) -> CoreResult<T> {
        let resp = self
            .http
            .get(format!("{}{}", self.base_url, path))
            .header("X-Api-Key", self.key()?)
            .send()
            .await
            .map_err(|e| CoreError::Upstream {
                service: "sonarr".to_string(),
                message: e.to_string(),
            })?;
        if !resp.status().is_success() {
            let status = resp.status();
            let text = resp.text().await.unwrap_or_default();
            return Err(CoreError::Upstream {
                service: "sonarr".to_string(),
                message: format!("HTTP {status}: {}", text.chars().take(200).collect::<String>()),
            });
        }
        resp.json::<T>().await.map_err(|e| CoreError::Upstream {
            service: "sonarr".to_string(),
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
                service: "sonarr".to_string(),
                message: e.to_string(),
            })?;
        if !resp.status().is_success() {
            return Err(CoreError::Upstream {
                service: "sonarr".to_string(),
                message: format!("add rootfolder HTTP {}", resp.status()),
            });
        }
        Ok(())
    }
}

#[async_trait]
impl SonarrClient for ReqwestSonarrClient {
    async fn list_series(&self) -> CoreResult<Vec<SonarrSeries>> {
        let raw: Vec<RawSeries> = self.get_json("/api/v3/series").await?;
        Ok(raw.into_iter().map(Into::into).collect())
    }

    async fn lookup_by_tvdb(&self, tvdb_id: u64) -> CoreResult<Option<serde_json::Value>> {
        let items: Vec<serde_json::Value> = self
            .get_json(&format!("/api/v3/series/lookup?term=tvdb:{tvdb_id}"))
            .await?;
        Ok(items.into_iter().next())
    }

    async fn get_queue(&self) -> CoreResult<Vec<ArrQueueRecord>> {
        let raw: RawQueuePage = self
            .get_json("/api/v3/queue?page=1&pageSize=100&includeSeries=true")
            .await?;
        Ok(raw
            .records
            .into_iter()
            .map(|r| ArrQueueRecord {
                id: r.id,
                movie_id: None,
                series_id: r.series_id,
                episode_id: r.episode_id,
                tmdb_id: None,
                tvdb_id: r.series.as_ref().map(|s| s.tvdb_id),
                title: r.title.unwrap_or_else(|| "TV download".to_string()),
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

    async fn add_series(
        &self,
        mut lookup_json: serde_json::Value,
        seasons: Option<&[u32]>,
        quality_profile_id: u64,
        root_folder_path: &str,
    ) -> CoreResult<SonarrSeries> {
        if let Some(obj) = lookup_json.as_object_mut() {
            obj.remove("id");
            obj.remove("statistics");
            obj.insert("qualityProfileId".to_string(), json!(quality_profile_id));
            obj.insert("rootFolderPath".to_string(), json!(root_folder_path));
            obj.insert("monitored".to_string(), json!(true));
            obj.insert("seasonFolder".to_string(), json!(true));

            if let Some(requested_seasons) = seasons {
                if let Some(arr) = obj.get_mut("seasons").and_then(|v| v.as_array_mut()) {
                    for s in arr.iter_mut() {
                        if let Some(sn) = s.get("seasonNumber").and_then(|v| v.as_u64()) {
                            let mon = requested_seasons.contains(&(sn as u32));
                            if let Some(so) = s.as_object_mut() {
                                so.insert("monitored".to_string(), json!(mon));
                            }
                        }
                    }
                }
            }

            obj.insert(
                "addOptions".to_string(),
                json!({
                    "searchForMissingEpisodes": true,
                    "searchForCutoffUnmetEpisodes": false,
                    "monitor": if seasons.is_some() { "none" } else { "all" },
                }),
            );
        }

        let resp = self
            .http
            .post(format!("{}/api/v3/series", self.base_url))
            .header("X-Api-Key", self.key()?)
            .json(&lookup_json)
            .send()
            .await
            .map_err(|e| CoreError::Upstream {
                service: "sonarr".to_string(),
                message: e.to_string(),
            })?;
        if !resp.status().is_success() {
            let status = resp.status();
            let text = resp.text().await.unwrap_or_default();
            return Err(CoreError::Upstream {
                service: "sonarr".to_string(),
                message: format!("add series HTTP {status}: {}", text.chars().take(240).collect::<String>()),
            });
        }
        let s: RawSeries = resp.json().await.map_err(|e| CoreError::Upstream {
            service: "sonarr".to_string(),
            message: format!("invalid series response: {e}"),
        })?;
        Ok(s.into())
    }

    async fn monitor_seasons_and_search(
        &self,
        series_id: u64,
        seasons: &[u32],
    ) -> CoreResult<()> {
        let mut raw: serde_json::Value = self
            .get_json(&format!("/api/v3/series/{series_id}"))
            .await?;
        if let Some(obj) = raw.as_object_mut() {
            obj.insert("monitored".to_string(), json!(true));
            if let Some(arr) = obj.get_mut("seasons").and_then(|v| v.as_array_mut()) {
                for s in arr.iter_mut() {
                    if let Some(sn) = s.get("seasonNumber").and_then(|v| v.as_u64()) {
                        if seasons.contains(&(sn as u32)) {
                            if let Some(so) = s.as_object_mut() {
                                so.insert("monitored".to_string(), json!(true));
                            }
                        }
                    }
                }
            }
        }
        let _ = self
            .http
            .put(format!("{}/api/v3/series/{series_id}", self.base_url))
            .header("X-Api-Key", self.key()?)
            .json(&raw)
            .send()
            .await;

        for &season in seasons {
            let _ = self
                .http
                .post(format!("{}/api/v3/command", self.base_url))
                .header("X-Api-Key", self.key()?)
                .json(&json!({
                    "name": "SeasonSearch",
                    "seriesId": series_id,
                    "seasonNumber": season,
                }))
                .send()
                .await;
        }
        Ok(())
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
                service: "sonarr".to_string(),
                message: e.to_string(),
            })?;
        if !resp.status().is_success() && resp.status().as_u16() != 404 {
            let status = resp.status();
            let text = resp.text().await.unwrap_or_default();
            return Err(CoreError::Upstream {
                service: "sonarr".to_string(),
                message: format!("delete queue HTTP {status}: {text}"),
            });
        }
        Ok(())
    }

    async fn delete_series(&self, series_id: u64, delete_files: bool) -> CoreResult<()> {
        let resp = self
            .http
            .delete(format!(
                "{}/api/v3/series/{series_id}?deleteFiles={delete_files}&addImportListExclusion=false",
                self.base_url
            ))
            .header("X-Api-Key", self.key()?)
            .send()
            .await
            .map_err(|e| CoreError::Upstream {
                service: "sonarr".to_string(),
                message: e.to_string(),
            })?;
        if !resp.status().is_success() && resp.status().as_u16() != 404 {
            let status = resp.status();
            return Err(CoreError::Upstream {
                service: "sonarr".to_string(),
                message: format!("delete series HTTP {status}"),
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
struct RawSeasonStats {
    #[serde(default)]
    episode_file_count: u32,
    #[serde(default)]
    episode_count: u32,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawSeason {
    season_number: u32,
    #[serde(default)]
    monitored: bool,
    statistics: Option<RawSeasonStats>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawSeries {
    id: u64,
    tvdb_id: u64,
    title: String,
    #[serde(default)]
    monitored: bool,
    #[serde(default)]
    seasons: Vec<RawSeason>,
}

impl From<RawSeries> for SonarrSeries {
    fn from(raw: RawSeries) -> Self {
        Self {
            id: raw.id,
            tvdb_id: raw.tvdb_id,
            title: raw.title,
            monitored: raw.monitored,
            seasons: raw
                .seasons
                .into_iter()
                .map(|s| SonarrSeason {
                    season_number: s.season_number,
                    monitored: s.monitored,
                    episode_file_count: s
                        .statistics
                        .as_ref()
                        .map(|st| st.episode_file_count)
                        .unwrap_or(0),
                    episode_count: s
                        .statistics
                        .as_ref()
                        .map(|st| st.episode_count)
                        .unwrap_or(0),
                })
                .collect(),
        }
    }
}

#[derive(Deserialize)]
struct RawQueuePage {
    #[serde(default)]
    records: Vec<RawQueueRecord>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawQueueSeries {
    tvdb_id: u64,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawQueueRecord {
    id: u64,
    series_id: Option<u64>,
    episode_id: Option<u64>,
    series: Option<RawQueueSeries>,
    title: Option<String>,
    status: Option<String>,
    tracked_download_state: Option<String>,
    size: Option<f64>,
    sizeleft: Option<f64>,
    timeleft: Option<String>,
}
