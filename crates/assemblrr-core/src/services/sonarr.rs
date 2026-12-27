use std::time::Duration;

use async_trait::async_trait;
use reqwest::Client;
use serde::Deserialize;
use serde_json::{json, Value};

use crate::error::{CoreError, CoreResult};
use crate::services::traits::{
    extract_arr_poster_url, ArrCommand, ArrHealthCheck, ArrImage, ArrQualityProfile,
    ArrQueueRecord, ArrRootFolder, SonarrClient, SonarrEpisode, SonarrSeason, SonarrSeries,
};

fn validate_seasons(series: &Value, requested: &[u32]) -> CoreResult<()> {
    let rows = series["seasons"].as_array().ok_or_else(|| CoreError::Upstream {
        service: "sonarr".into(),
        message: "Series has no season data".into(),
    })?;
    for &number in requested {
        if !rows.iter().any(|row| row["seasonNumber"].as_u64() == Some(u64::from(number))) {
            return Err(CoreError::Validation(format!(
                "Sonarr has no season {number} for this series. Check its season numbering."
            )));
        }
    }
    Ok(())
}

pub struct ReqwestSonarrClient {
    http: Client,
    base_url: String,
    api_key: Option<String>,
}

impl ReqwestSonarrClient {
    pub fn new(base_url: impl Into<String>, api_key: Option<String>) -> Self {
        let http = Client::builder()
            .timeout(Duration::from_secs(20))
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

    async fn put_json(&self, path: &str, body: &Value) -> CoreResult<Value> {
        let resp = self
            .http
            .put(format!("{}{path}", self.base_url))
            .header("X-Api-Key", self.key()?)
            .json(body)
            .send()
            .await
            .map_err(|e| CoreError::Upstream {
                service: "sonarr".to_string(),
                message: e.to_string(),
            })?;
        let st = resp.status();
        let text = resp.text().await.unwrap_or_default();
        if !st.is_success() {
            return Err(CoreError::Upstream {
                service: "sonarr".to_string(),
                message: format!("PUT {path} HTTP {st}"),
            });
        }
        serde_json::from_str(&text).or(Ok(Value::Null))
    }

    async fn post_json(&self, path: &str, body: &Value) -> CoreResult<Value> {
        let resp = self
            .http
            .post(format!("{}{path}", self.base_url))
            .header("X-Api-Key", self.key()?)
            .json(body)
            .send()
            .await
            .map_err(|e| CoreError::Upstream {
                service: "sonarr".to_string(),
                message: e.to_string(),
            })?;
        let st = resp.status();
        let text = resp.text().await.unwrap_or_default();
        if !st.is_success() {
            return Err(CoreError::Upstream {
                service: "sonarr".to_string(),
                message: format!("POST {path} HTTP {st}"),
            });
        }
        serde_json::from_str(&text).or(Ok(Value::Null))
    }

    pub async fn wait_ready(&self) -> CoreResult<()> {
        for _ in 0..20 {
            if self.get_json::<Value>("/api/v3/system/status").await.is_ok() {
                return Ok(());
            }
            tokio::time::sleep(Duration::from_secs(2)).await;
        }
        Err(CoreError::Upstream {
            service: "sonarr".to_string(),
            message: "Sonarr API did not become ready in time".to_string(),
        })
    }

    pub async fn ensure_root_folder(&self, path: &str) -> CoreResult<()> {
        let existing = self.list_root_folders().await?;
        if !existing.iter().any(|f| f.path == path) {
            self.post_json("/api/v3/rootfolder", &json!({ "path": path }))
                .await?;
        }
        Ok(())
    }

    pub async fn wire_qbit_client(
        &self,
        qbit_host: &str,
        username: &str,
        password: &str,
    ) -> CoreResult<()> {
        let existing: Vec<Value> = self.get_json("/api/v3/downloadclient").await?;
        let existing_id = existing
            .iter()
            .find(|c| {
                c.get("implementation").and_then(|v| v.as_str()) == Some("QBittorrent")
                    || c.get("implementationName").and_then(|v| v.as_str()) == Some("qBittorrent")
            })
            .and_then(|c| c.get("id").and_then(|v| v.as_u64()));

        let schemas: Vec<Value> = self
            .get_json("/api/v3/downloadclient/schema")
            .await
            .unwrap_or_default();
        let mut payload = schemas
            .into_iter()
            .find(|s| s.get("implementation").and_then(|v| v.as_str()) == Some("QBittorrent"))
            .unwrap_or_else(|| {
                json!({
                    "name": "qBittorrent",
                    "implementation": "QBittorrent",
                    "implementationName": "qBittorrent",
                    "configContract": "QBittorrentSettings",
                    "fields": [
                        {"name": "host", "value": qbit_host},
                        {"name": "port", "value": 8081},
                        {"name": "useSsl", "value": false},
                        {"name": "urlBase", "value": ""},
                        {"name": "username", "value": username},
                        {"name": "password", "value": password},
                        {"name": "tvCategory", "value": "tv"},
                        {"name": "tvImportedCategory", "value": "tv-imported"},
                    ]
                })
            });

        if let Some(obj) = payload.as_object_mut() {
            obj.insert("enable".into(), json!(true));
            obj.insert("removeCompletedDownloads".into(), json!(true));
            obj.insert("removeFailedDownloads".into(), json!(true));
            obj.insert("name".into(), json!("qBittorrent"));
            obj.insert("priority".into(), json!(1));
            obj.insert("tags".into(), json!([]));
            if let Some(fields) = obj.get_mut("fields").and_then(|v| v.as_array_mut()) {
                for f in fields.iter_mut() {
                    match f.get("name").and_then(|v| v.as_str()).unwrap_or("") {
                        "host" => f["value"] = json!(qbit_host),
                        "port" => f["value"] = json!(8081),
                        "useSsl" => f["value"] = json!(false),
                        "urlBase" => f["value"] = json!(""),
                        "username" => f["value"] = json!(username),
                        "password" => f["value"] = json!(password),
                        "tvCategory" => f["value"] = json!("tv"),
                        "tvImportedCategory" => f["value"] = json!("tv-imported"),
                        "recentTvPriority" | "olderTvPriority" | "initialState" | "contentLayout" => {
                            f["value"] = json!(0)
                        }
                        "sequentialOrder" | "firstAndLast" => f["value"] = json!(false),
                        _ => {}
                    }
                }
            }
            if let Some(id) = existing_id {
                obj.insert("id".into(), json!(id));
            }
        }

        if let Some(id) = existing_id {
            self.put_json(&format!("/api/v3/downloadclient/{id}"), &payload)
                .await?;
        } else {
            self.post_json("/api/v3/downloadclient", &payload).await?;
        }
        Ok(())
    }

    pub async fn wire_sabnzbd_client(&self, sab_api_key: &str) -> CoreResult<()> {
        let existing: Vec<Value> = self.get_json("/api/v3/downloadclient").await?;
        let existing_id = existing
            .iter()
            .find(|c| {
                c.get("implementation").and_then(|v| v.as_str()) == Some("Sabnzbd")
                    || c.get("implementationName").and_then(|v| v.as_str()) == Some("SABnzbd")
            })
            .and_then(|c| c.get("id").and_then(|v| v.as_u64()));

        let schemas: Vec<Value> = self
            .get_json("/api/v3/downloadclient/schema")
            .await
            .unwrap_or_default();
        let mut payload = schemas
            .into_iter()
            .find(|s| s.get("implementation").and_then(|v| v.as_str()) == Some("Sabnzbd"))
            .unwrap_or_else(|| {
                json!({
                    "name": "SABnzbd",
                    "implementation": "Sabnzbd",
                    "implementationName": "SABnzbd",
                    "configContract": "SabnzbdSettings",
                    "fields": [
                        {"name": "host", "value": "sabnzbd"},
                        {"name": "port", "value": 8080},
                        {"name": "useSsl", "value": false},
                        {"name": "urlBase", "value": ""},
                        {"name": "apiKey", "value": sab_api_key},
                        {"name": "tvCategory", "value": "tv"},
                        {"name": "tvImportedCategory", "value": "tv-imported"},
                    ]
                })
            });

        if let Some(obj) = payload.as_object_mut() {
            obj.insert("enable".into(), json!(true));
            obj.insert("removeCompletedDownloads".into(), json!(true));
            obj.insert("removeFailedDownloads".into(), json!(true));
            obj.insert("name".into(), json!("SABnzbd"));
            obj.insert("priority".into(), json!(1));
            obj.insert("tags".into(), json!([]));
            if let Some(fields) = obj.get_mut("fields").and_then(|v| v.as_array_mut()) {
                for f in fields.iter_mut() {
                    match f.get("name").and_then(|v| v.as_str()).unwrap_or("") {
                        "host" => f["value"] = json!("sabnzbd"),
                        "port" => f["value"] = json!(8080),
                        "useSsl" => f["value"] = json!(false),
                        "urlBase" => f["value"] = json!(""),
                        "apiKey" => f["value"] = json!(sab_api_key),
                        "tvCategory" => f["value"] = json!("tv"),
                        _ => {}
                    }
                }
            }
            if let Some(id) = existing_id {
                obj.insert("id".into(), json!(id));
            }
        }

        if let Some(id) = existing_id {
            if self
                .put_json(&format!("/api/v3/downloadclient/{id}"), &payload)
                .await
                .is_err()
            {
                self.put_json(
                    &format!("/api/v3/downloadclient/{id}?forceSave=true"),
                    &payload,
                )
                .await?;
            }
        } else if self
            .post_json("/api/v3/downloadclient", &payload)
            .await
            .is_err()
        {
            self.post_json("/api/v3/downloadclient?forceSave=true", &payload)
                .await?;
        }
        Ok(())
    }

    pub async fn remove_sabnzbd_client(&self) -> CoreResult<()> {
        let existing: Vec<Value> = self.get_json("/api/v3/downloadclient").await?;
        for client in existing {
            let is_sab = client.get("implementation").and_then(|v| v.as_str()) == Some("Sabnzbd")
                || client.get("implementationName").and_then(|v| v.as_str()) == Some("SABnzbd");
            if is_sab {
                if let Some(id) = client.get("id").and_then(|v| v.as_u64()) {
                    let _ = self
                        .http
                        .delete(format!("{}/api/v3/downloadclient/{id}", self.base_url))
                        .header("X-Api-Key", self.key()?)
                        .send()
                        .await;
                }
            }
        }
        Ok(())
    }

    pub async fn wire_full_service(
        &self,
        qbit_host: &str,
        username: &str,
        password: &str,
    ) -> CoreResult<()> {
        self.ensure_root_folder("/data/media/tv").await?;
        self.wire_qbit_client(qbit_host, username, password).await?;

        if let Ok(mut mgmt) = self.get_json::<Value>("/api/v3/config/mediamanagement").await {
            if let Some(obj) = mgmt.as_object_mut() {
                obj.insert("copyUsingHardlinks".into(), json!(true));
                obj.insert("enableMediaManagement".into(), json!(true));
                obj.insert("autoUnmonitorPreviouslyDownloadedEpisodes".into(), json!(true));
                obj.insert("recycleBin".into(), json!(""));
                obj.insert("recycleBinCleanupDays".into(), json!(0));
            }
            let _ = self.put_json("/api/v3/config/mediamanagement", &mgmt).await;
        }

        if let Ok(mut naming) = self.get_json::<Value>("/api/v3/config/naming").await {
            if let Some(obj) = naming.as_object_mut() {
                obj.insert("renameEpisodes".into(), json!(true));
                obj.insert("replaceIllegalCharacters".into(), json!(true));
                obj.insert(
                    "standardEpisodeFormat".into(),
                    json!("{Series Title} - S{season:00}E{episode:00} - {Episode Title} {Quality Full}"),
                );
                obj.insert("seriesFolderFormat".into(), json!("{Series Title}"));
                obj.insert("seasonFolderFormat".into(), json!("Season {season}"));
                obj.insert("multiEpisodeStyle".into(), json!(5));
                obj.insert("colonReplacementFormat".into(), json!(4));
            }
            let _ = self.put_json("/api/v3/config/naming", &naming).await;
        }

        if let Ok(mut defs) = self.get_json::<Vec<Value>>("/api/v3/qualitydefinition").await {
            for d in defs.iter_mut() {
                if let Some(obj) = d.as_object_mut() {
                    obj.insert("minSize".into(), json!(0));
                }
            }
            let _ = self
                .put_json("/api/v3/qualitydefinition/update", &Value::Array(defs))
                .await;
        }

        {
            let mut host_cfg = self.get_json::<Value>("/api/v3/config/host").await?;
            if let Some(obj) = host_cfg.as_object_mut() {
                obj.insert("authenticationMethod".into(), json!("forms"));
                obj.insert("authenticationRequired".into(), json!("enabled"));
                obj.insert("username".into(), json!(username));
                obj.insert("password".into(), json!(password));
                obj.insert("passwordConfirmation".into(), json!(password));
            }
            self.put_json("/api/v3/config/host", &host_cfg).await?;
        }

        Ok(())
    }

    pub async fn set_indexer_min_seeders(&self, min_seeders: u32) -> CoreResult<()> {
        let indexers: Vec<Value> = self.get_json("/api/v3/indexer").await.unwrap_or_default();
        for mut idx in indexers {
            let Some(id) = idx.get("id").and_then(|v| v.as_u64()) else {
                continue;
            };
            if let Some(fields) = idx.get_mut("fields").and_then(|v| v.as_array_mut()) {
                for f in fields.iter_mut() {
                    if f.get("name").and_then(|v| v.as_str()) == Some("minimumSeeders") {
                        f["value"] = json!(min_seeders);
                    }
                }
            }
            let _ = self.put_json(&format!("/api/v3/indexer/{id}"), &idx).await;
        }
        Ok(())
    }

    pub async fn promote_quality_profile(&self, preferred: &str, fallback: &str) -> CoreResult<()> {
        let profiles = self.list_quality_profiles().await?;
        let matched = profiles
            .iter()
            .find(|p| p.name.eq_ignore_ascii_case(preferred))
            .or_else(|| profiles.iter().find(|p| p.name.eq_ignore_ascii_case(fallback)));
        let target = matched.ok_or_else(|| CoreError::Upstream {
            service: "sonarr".into(),
            message: format!("Missing quality profile {preferred} or {fallback}"),
        })?;
        if target.id == 1 {
            return Ok(());
        }
        let src = self
            .get_json::<Value>(&format!("/api/v3/qualityprofile/{}", target.id))
            .await?;
        let mut tmp = src.clone();
        if let Some(obj) = tmp.as_object_mut() {
            obj.insert("name".into(), json!(format!("{}.__assemblrr_tmp", target.name)));
        }
        self.put_json(&format!("/api/v3/qualityprofile/{}", target.id), &tmp)
            .await?;
        let mut dest = src.clone();
        if let Some(obj) = dest.as_object_mut() {
            obj.insert("id".into(), json!(1));
            obj.insert("name".into(), json!(target.name));
        }
        if let Err(err) = self.put_json("/api/v3/qualityprofile/1", &dest).await {
            let _ = self.put_json(&format!("/api/v3/qualityprofile/{}", target.id), &src).await;
            return Err(err);
        }
        {
            let _ = self
                .http
                .delete(format!(
                    "{}/api/v3/qualityprofile/{}",
                    self.base_url, target.id
                ))
                .header("X-Api-Key", self.key()?)
                .send()
                .await;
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

    async fn lookup_by_tvdb(&self, tvdb_id: u64) -> CoreResult<Option<Value>> {
        let items: Vec<Value> = self
            .get_json(&format!("/api/v3/series/lookup?term=tvdb:{tvdb_id}"))
            .await?;
        Ok(items.into_iter().next())
    }

    async fn get_queue(&self) -> CoreResult<Vec<ArrQueueRecord>> {
        let mut records = Vec::new();
        for page in 1.. {
            let raw: RawQueuePage = self
                .get_json(&format!(
                    "/api/v3/queue?page={page}&pageSize=100&includeSeries=true"
                ))
                .await?;
            if raw.records.is_empty() {
                break;
            }
            records.extend(raw.records);
            if records.len() >= raw.total_records {
                break;
            }
        }
        Ok(records
            .into_iter()
            .map(|r| ArrQueueRecord {
                id: r.id,
                download_id: r.download_id,
                movie_id: None,
                series_id: r.series_id,
                episode_id: r.episode_id,
                tmdb_id: r.series.as_ref().and_then(|s| s.tmdb_id).filter(|id| *id != 0),
                tvdb_id: r.series.as_ref().map(|s| s.tvdb_id),
                title: r.title.unwrap_or_else(|| "TV download".to_string()),
                media_title: r
                    .series
                    .as_ref()
                    .and_then(|s| s.title.clone())
                    .filter(|t| !t.trim().is_empty()),
                year: r.series.as_ref().and_then(|s| s.year).filter(|&y| y > 0),
                poster_url: r
                    .series
                    .as_ref()
                    .and_then(|s| extract_arr_poster_url(&s.images)),
                status: r.status.unwrap_or_else(|| "queued".to_string()),
                tracked_download_state: r.tracked_download_state,
                tracked_download_status: r.tracked_download_status,
                status_messages: flatten_status_messages(r.status_messages),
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
        mut lookup_json: Value,
        seasons: Option<&[u32]>,
        quality_profile_id: u64,
        root_folder_path: &str,
    ) -> CoreResult<SonarrSeries> {
        if let Some(requested) = seasons {
            validate_seasons(&lookup_json, requested)?;
        }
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
                    "searchForMissingEpisodes": false,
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

    async fn monitor_seasons(&self, series_id: u64, seasons: &[u32]) -> CoreResult<()> {
        let mut raw: Value = self
            .get_json(&format!("/api/v3/series/{series_id}"))
            .await?;
        validate_seasons(&raw, seasons)?;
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
        self.put_json(&format!("/api/v3/series/{series_id}"), &raw)
            .await?;

        // In Sonarr v4, flipping season.monitored=true via PUT /series/{id} does not
        // re-monitor individual episodes that were previously unmonitored. Ensure all
        // episodes in the requested seasons are monitored too.
        if let Ok(eps) = self.list_episodes(series_id).await {
            let ep_ids: Vec<u64> = eps
                .into_iter()
                .filter(|e| seasons.contains(&e.season_number) && !e.monitored)
                .map(|e| e.id)
                .collect();
            if !ep_ids.is_empty() {
                self.set_episodes_monitored(&ep_ids, true).await?;
            }
        }
        Ok(())
    }

    async fn monitor_seasons_and_search(
        &self,
        series_id: u64,
        seasons: &[u32],
    ) -> CoreResult<()> {
        self.monitor_seasons(series_id, seasons).await?;

        for &season in seasons {
            let _ = self.trigger_season_search(series_id, season).await?;
        }
        Ok(())
    }

    async fn set_series_monitored(&self, series_id: u64, monitored: bool) -> CoreResult<()> {
        let path = format!("/api/v3/series/{series_id}");
        let mut raw: Value = self.get_json(&path).await?;
        if raw.get("monitored").and_then(Value::as_bool) == Some(monitored) {
            return Ok(());
        }
        if let Some(obj) = raw.as_object_mut() {
            obj.insert("monitored".to_string(), json!(monitored));
        }
        self.put_json(&path, &raw).await?;
        Ok(())
    }

    async fn list_episodes(&self, series_id: u64) -> CoreResult<Vec<SonarrEpisode>> {
        let raw: Vec<RawEpisode> = self
            .get_json(&format!("/api/v3/episode?seriesId={series_id}"))
            .await?;
        Ok(raw
            .into_iter()
            .map(|e| {
                let title = e.title.and_then(|t| {
                    let trimmed = t.trim();
                    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("tba") {
                        None
                    } else {
                        Some(trimmed.to_string())
                    }
                });
                SonarrEpisode {
                    id: e.id,
                    series_id: e.series_id,
                    season_number: e.season_number,
                    episode_number: e.episode_number,
                    title,
                    monitored: e.monitored,
                    has_file: e.has_file,
                    air_date_utc: e.air_date_utc,
                }
            })
            .collect())
    }

    async fn set_episodes_monitored(&self, episode_ids: &[u64], monitored: bool) -> CoreResult<()> {
        if episode_ids.is_empty() {
            return Ok(());
        }
        self.put_json(
            "/api/v3/episode/monitor",
            &json!({
                "episodeIds": episode_ids,
                "monitored": monitored,
            }),
        )
        .await?;
        Ok(())
    }

    async fn delete_queue_item(&self, queue_id: u64, remove_from_client: bool) -> CoreResult<()> {
        self.delete_queue_item_with_options(queue_id, remove_from_client, false)
            .await
    }

    async fn delete_queue_item_with_options(
        &self,
        queue_id: u64,
        remove_from_client: bool,
        blocklist: bool,
    ) -> CoreResult<()> {
        let resp = self
            .http
            .delete(format!(
                "{}/api/v3/queue/{queue_id}?removeFromClient={remove_from_client}&blocklist={blocklist}",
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

    async fn delete_queue_items_bulk(
        &self,
        queue_ids: &[u64],
        remove_from_client: bool,
        blocklist: bool,
    ) -> CoreResult<()> {
        if queue_ids.is_empty() {
            return Ok(());
        }
        let resp = self
            .http
            .delete(format!(
                "{}/api/v3/queue/bulk?removeFromClient={remove_from_client}&blocklist={blocklist}",
                self.base_url
            ))
            .header("X-Api-Key", self.key()?)
            .json(&json!({ "ids": queue_ids }))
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
                message: format!("bulk delete queue HTTP {status}: {text}"),
            });
        }
        Ok(())
    }

    async fn unmonitor_seasons(&self, series_id: u64, seasons: &[u32]) -> CoreResult<()> {
        let path = format!("/api/v3/series/{series_id}");
        let mut raw: Value = self.get_json(&path).await?;
        let rows = raw["seasons"].as_array_mut().ok_or_else(|| CoreError::Upstream {
            service: "sonarr".into(),
            message: "Series has no season data".into(),
        })?;
        if seasons.is_empty() && rows.iter().any(|row| row["monitored"] == true) {
            return Err(CoreError::Conflict("Season selection changed. Refresh Requests.".into()));
        }
        for number in seasons {
            let row = rows.iter_mut()
                .find(|row| row["seasonNumber"].as_u64() == Some(u64::from(*number)))
                .ok_or_else(|| CoreError::Conflict("Season list changed. Refresh requests.".into()))?;
            row["monitored"] = json!(false);
        }
        if !rows.iter().any(|row| {
            row["seasonNumber"].as_u64().is_some_and(|n| n > 0) && row["monitored"] == true
        }) {
            raw["monitored"] = json!(false);
        }
        self.put_json(&path, &raw).await?;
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
            .post_json("/api/v3/command", &json!({ "name": "CheckHealth" }))
            .await;
        Ok(())
    }

    async fn get_health(&self) -> CoreResult<Vec<ArrHealthCheck>> {
        let raw: Vec<RawHealth> = self.get_json("/api/v3/health").await?;
        Ok(raw
            .into_iter()
            .map(|h| ArrHealthCheck {
                severity: h.check_type.unwrap_or_else(|| "warning".to_string()),
                message: h.message.unwrap_or_default(),
            })
            .collect())
    }

    async fn indexer_count(&self) -> CoreResult<usize> {
        let list: Vec<Value> = self.get_json("/api/v3/indexer").await?;
        Ok(list
            .iter()
            .filter(|i| i.get("enable").and_then(|v| v.as_bool()).unwrap_or(true))
            .count())
    }

    async fn download_client_count(&self) -> CoreResult<usize> {
        let list: Vec<Value> = self
            .get_json("/api/v3/downloadclient")
            .await?;
        Ok(list
            .iter()
            .filter(|c| c.get("enable").and_then(|v| v.as_bool()).unwrap_or(true))
            .count())
    }

    async fn active_commands(&self) -> CoreResult<Vec<ArrCommand>> {
        let list: Vec<RawCommand> = self.get_json("/api/v3/command").await?;
        Ok(list
            .into_iter()
            .filter(|c| matches!(c.status.as_deref().unwrap_or(""), "queued" | "started"))
            .map(|c| {
                let mut target_ids: Vec<u64> = c.body["seriesId"].as_u64().into_iter().collect();
                if let Some(arr) = c.body["seriesIds"].as_array() {
                    for id in arr.iter().filter_map(Value::as_u64) {
                        if !target_ids.contains(&id) {
                            target_ids.push(id);
                        }
                    }
                }
                let episode_ids: Vec<u64> = c.body["episodeIds"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_u64)
                    .collect();
                let season_number = c.body["seasonNumber"].as_u64().map(|n| n as u32);
                ArrCommand {
                    id: c.id.unwrap_or(0),
                    target_ids,
                    episode_ids,
                    season_number,
                    name: c.name.unwrap_or_default(),
                    status: c.status.unwrap_or_default(),
                }
            })
            .collect())
    }

    async fn cancel_command(&self, command_id: u64) -> CoreResult<()> {
        if command_id == 0 {
            return Ok(());
        }
        let resp = self
            .http
            .delete(format!("{}/api/v3/command/{command_id}", self.base_url))
            .header("X-Api-Key", self.key()?)
            .send()
            .await
            .map_err(|e| CoreError::Upstream {
                service: "sonarr".to_string(),
                message: e.to_string(),
            })?;
        if !resp.status().is_success() && !matches!(resp.status().as_u16(), 400 | 404) {
            let status = resp.status();
            let text = resp.text().await.unwrap_or_default();
            return Err(CoreError::Upstream {
                service: "sonarr".to_string(),
                message: format!("cancel command HTTP {status}: {text}"),
            });
        }
        Ok(())
    }

    async fn trigger_series_search(&self, series_id: u64) -> CoreResult<()> {
        self.post_json(
            "/api/v3/command",
            &json!({
                "name": "SeriesSearch",
                "seriesId": series_id,
            }),
        )
        .await?;
        Ok(())
    }

    async fn trigger_season_search(
        &self,
        series_id: u64,
        season_number: u32,
    ) -> CoreResult<Option<u64>> {
        let res = self
            .post_json(
                "/api/v3/command",
                &json!({
                    "name": "SeasonSearch",
                    "seriesId": series_id,
                    "seasonNumber": season_number,
                }),
            )
            .await?;
        Ok(res.get("id").and_then(Value::as_u64))
    }

    async fn trigger_episode_search(&self, episode_ids: &[u64]) -> CoreResult<Option<u64>> {
        if episode_ids.is_empty() {
            return Ok(None);
        }
        let res = self
            .post_json(
                "/api/v3/command",
                &json!({
                    "name": "EpisodeSearch",
                    "episodeIds": episode_ids,
                }),
            )
            .await?;
        Ok(res.get("id").and_then(Value::as_u64))
    }

    async fn command_status(&self, command_id: u64) -> CoreResult<Option<String>> {
        let raw: RawCommand = self.get_json(&format!("/api/v3/command/{command_id}")).await?;
        Ok(raw.status)
    }

    async fn has_recent_grab(
        &self,
        series_id: u64,
        season_number: u32,
        since_unix: i64,
    ) -> CoreResult<bool> {
        let rows: Vec<RawHistoryRecord> = self
            .get_json(&format!(
                "/api/v3/history/series?seriesId={series_id}&seasonNumber={season_number}&eventType=1"
            ))
            .await?;
        Ok(rows.iter().any(|r| {
            r.event_type
                .as_deref()
                .is_some_and(|et| et.eq_ignore_ascii_case("grabbed"))
                && r.date
                    .as_deref()
                    .and_then(crate::requests::parse_rfc3339_unix_secs)
                    .is_some_and(|ts| ts >= since_unix)
        }))
    }

    async fn recent_grab_download_ids(
        &self,
        series_id: u64,
        season_number: Option<u32>,
        since_unix: i64,
    ) -> CoreResult<Vec<String>> {
        let path = match season_number {
            Some(sn) => format!(
                "/api/v3/history/series?seriesId={series_id}&seasonNumber={sn}&eventType=1"
            ),
            None => format!("/api/v3/history/series?seriesId={series_id}&eventType=1"),
        };
        let rows: Vec<RawHistoryRecord> = self.get_json(&path).await?;
        let mut out = Vec::new();
        for r in rows {
            if !r
                .event_type
                .as_deref()
                .is_some_and(|et| et.eq_ignore_ascii_case("grabbed"))
            {
                continue;
            }
            if !r
                .date
                .as_deref()
                .and_then(crate::requests::parse_rfc3339_unix_secs)
                .is_some_and(|ts| ts >= since_unix)
            {
                continue;
            }
            if let Some(dl_id) = r.download_id.as_deref().map(str::trim) {
                if !dl_id.is_empty() {
                    let lower = dl_id.to_ascii_lowercase();
                    if !out.contains(&lower) {
                        out.push(lower);
                    }
                }
            }
        }
        Ok(out)
    }

    async fn refresh_monitored_downloads(&self) -> CoreResult<()> {
        self.post_json(
            "/api/v3/command",
            &json!({ "name": "RefreshMonitoredDownloads" }),
        )
        .await?;
        Ok(())
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawHistoryRecord {
    date: Option<String>,
    event_type: Option<String>,
    download_id: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawEpisode {
    id: u64,
    series_id: u64,
    season_number: u32,
    episode_number: u32,
    title: Option<String>,
    #[serde(default)]
    monitored: bool,
    #[serde(default)]
    has_file: bool,
    air_date_utc: Option<String>,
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
    tmdb_id: Option<u64>,
    id: u64,
    tvdb_id: u64,
    title: String,
    year: Option<u16>,
    #[serde(default)]
    images: Vec<ArrImage>,
    #[serde(default)]
    monitored: bool,
    #[serde(default)]
    seasons: Vec<RawSeason>,
}

impl From<RawSeries> for SonarrSeries {
    fn from(raw: RawSeries) -> Self {
        Self {
            id: raw.id,
            tmdb_id: raw.tmdb_id.filter(|id| *id != 0),
            tvdb_id: raw.tvdb_id,
            title: raw.title,
            year: raw.year.filter(|&y| y > 0),
            poster_url: extract_arr_poster_url(&raw.images),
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
    #[serde(default, rename = "totalRecords")]
    total_records: usize,
    #[serde(default)]
    records: Vec<RawQueueRecord>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawQueueSeries {
    tmdb_id: Option<u64>,
    tvdb_id: u64,
    title: Option<String>,
    year: Option<u16>,
    #[serde(default)]
    images: Vec<ArrImage>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawStatusMessage {
    title: Option<String>,
    #[serde(default)]
    messages: Vec<String>,
}

fn flatten_status_messages(items: Vec<RawStatusMessage>) -> Vec<String> {
    let mut out = Vec::new();
    for item in items {
        if let Some(t) = item.title.map(|s| s.trim().to_string()).filter(|s| !s.is_empty()) {
            out.push(t);
        }
        for msg in item.messages {
            let trimmed = msg.trim();
            if !trimmed.is_empty() {
                out.push(trimmed.to_string());
            }
        }
    }
    out
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawQueueRecord {
    id: u64,
    download_id: Option<String>,
    series_id: Option<u64>,
    episode_id: Option<u64>,
    series: Option<RawQueueSeries>,
    title: Option<String>,
    status: Option<String>,
    tracked_download_state: Option<String>,
    tracked_download_status: Option<String>,
    #[serde(default)]
    status_messages: Vec<RawStatusMessage>,
    size: Option<f64>,
    sizeleft: Option<f64>,
    timeleft: Option<String>,
}

#[derive(Deserialize)]
struct RawHealth {
    #[serde(rename = "type")]
    check_type: Option<String>,
    message: Option<String>,
}

#[derive(Deserialize)]
struct RawCommand {
    id: Option<u64>,
    #[serde(default)]
    body: Value,
    name: Option<String>,
    status: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reject_unmatched_seasons_before_sending_a_request() {
        let series = json!({"seasons": [{"seasonNumber": 2025}, {"seasonNumber": 2026}]});
        assert!(validate_seasons(&series, &[2025, 2026]).is_ok());
        assert!(matches!(validate_seasons(&series, &[2025, 1]), Err(CoreError::Validation(_))));
    }
}
