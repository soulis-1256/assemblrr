use std::time::Duration;

use async_trait::async_trait;
use reqwest::Client;
use serde::Deserialize;
use serde_json::{json, Value};

use crate::error::{CoreError, CoreResult};
use crate::services::traits::{
    extract_arr_poster_url, AddMovieRequest, ArrCommand, ArrHealthCheck, ArrImage,
    ArrQualityProfile, ArrQueueRecord, ArrRootFolder, RadarrClient, RadarrMovie,
};

pub struct ReqwestRadarrClient {
    http: Client,
    base_url: String,
    api_key: Option<String>,
}

impl ReqwestRadarrClient {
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

    async fn put_json(&self, path: &str, body: &Value) -> CoreResult<Value> {
        let resp = self
            .http
            .put(format!("{}{path}", self.base_url))
            .header("X-Api-Key", self.key()?)
            .json(body)
            .send()
            .await
            .map_err(|e| CoreError::Upstream {
                service: "radarr".to_string(),
                message: e.to_string(),
            })?;
        let st = resp.status();
        let text = resp.text().await.unwrap_or_default();
        if !st.is_success() {
            return Err(CoreError::Upstream {
                service: "radarr".to_string(),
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
                service: "radarr".to_string(),
                message: e.to_string(),
            })?;
        let st = resp.status();
        let text = resp.text().await.unwrap_or_default();
        if !st.is_success() {
            return Err(CoreError::Upstream {
                service: "radarr".to_string(),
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
            service: "radarr".to_string(),
            message: "Radarr API did not become ready in time".to_string(),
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
                        {"name": "movieCategory", "value": "movies"},
                        {"name": "movieImportedCategory", "value": "movies-imported"},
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
                        "movieCategory" => f["value"] = json!("movies"),
                        "movieImportedCategory" => f["value"] = json!("movies-imported"),
                        "recentMoviePriority" | "olderMoviePriority" | "initialState" | "contentLayout" => {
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
                        {"name": "movieCategory", "value": "movies"},
                        {"name": "movieImportedCategory", "value": "movies-imported"},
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
                        "movieCategory" => f["value"] = json!("movies"),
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
        self.ensure_root_folder("/data/media/movies").await?;
        self.wire_qbit_client(qbit_host, username, password).await?;

        // Enable hardlinks & disable recycle bin
        if let Ok(mut mgmt) = self.get_json::<Value>("/api/v3/config/mediamanagement").await {
            if let Some(obj) = mgmt.as_object_mut() {
                obj.insert("copyUsingHardlinks".into(), json!(true));
                obj.insert("enableMediaManagement".into(), json!(true));
                obj.insert("autoUnmonitorPreviouslyDownloadedMovies".into(), json!(true));
                obj.insert("recycleBin".into(), json!(""));
                obj.insert("recycleBinCleanupDays".into(), json!(0));
            }
            let _ = self.put_json("/api/v3/config/mediamanagement", &mgmt).await;
        }

        // Naming convention
        if let Ok(mut naming) = self.get_json::<Value>("/api/v3/config/naming").await {
            if let Some(obj) = naming.as_object_mut() {
                obj.insert("renameMovies".into(), json!(true));
                obj.insert(
                    "standardMovieFormat".into(),
                    json!("{Movie CleanTitle} ({Release Year}) {Quality Full}"),
                );
                obj.insert(
                    "movieFolderFormat".into(),
                    json!("{Movie CleanTitle} ({Release Year})"),
                );
            }
            let _ = self.put_json("/api/v3/config/naming", &naming).await;
        }

        // Relax quality minSize=0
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

        // Forms auth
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
            service: "radarr".into(),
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
impl RadarrClient for ReqwestRadarrClient {
    async fn list_movies(&self) -> CoreResult<Vec<RadarrMovie>> {
        let raw: Vec<RawMovie> = self.get_json("/api/v3/movie").await?;
        Ok(raw
            .into_iter()
            .map(|m| RadarrMovie {
                id: m.id,
                tmdb_id: m.tmdb_id,
                title: m.title,
                year: m.year.filter(|&y| y > 0),
                poster_url: extract_arr_poster_url(&m.images),
                monitored: m.monitored,
                has_file: m.has_file,
                status: m.status.unwrap_or_else(|| "released".to_string()),
                is_available: m.is_available.unwrap_or(true),
            })
            .collect())
    }

    async fn get_queue(&self) -> CoreResult<Vec<ArrQueueRecord>> {
        let mut records = Vec::new();
        for page in 1.. {
            let raw: RawQueuePage = self
                .get_json(&format!(
                    "/api/v3/queue?page={page}&pageSize=100&includeMovie=true"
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
                movie_id: r.movie_id,
                series_id: None,
                episode_id: None,
                tmdb_id: r.movie.as_ref().map(|m| m.tmdb_id),
                tvdb_id: None,
                title: r.title.unwrap_or_else(|| "Movie download".to_string()),
                media_title: r
                    .movie
                    .as_ref()
                    .and_then(|m| m.title.clone())
                    .filter(|t| !t.trim().is_empty()),
                year: r.movie.as_ref().and_then(|m| m.year).filter(|&y| y > 0),
                poster_url: r
                    .movie
                    .as_ref()
                    .and_then(|m| extract_arr_poster_url(&m.images)),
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
            year: m.year.filter(|&y| y > 0),
            poster_url: extract_arr_poster_url(&m.images),
            monitored: m.monitored,
            has_file: m.has_file,
            status: m.status.unwrap_or_else(|| "released".to_string()),
            is_available: m.is_available.unwrap_or(true),
        })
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
                service: "radarr".to_string(),
                message: e.to_string(),
            })?;
        if !resp.status().is_success() && resp.status().as_u16() != 404 {
            let status = resp.status();
            let text = resp.text().await.unwrap_or_default();
            return Err(CoreError::Upstream {
                service: "radarr".to_string(),
                message: format!("bulk delete queue HTTP {status}: {text}"),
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
            .filter(|c| {
                matches!(
                    c.status.as_deref().unwrap_or(""),
                    "queued" | "started"
                )
            })
            .map(|c| {
                let mut target_ids: Vec<u64> = c.body["movieIds"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_u64)
                    .collect();
                if let Some(id) = c.body["movieId"].as_u64() {
                    if !target_ids.contains(&id) {
                        target_ids.push(id);
                    }
                }
                ArrCommand {
                    id: c.id.unwrap_or(0),
                    target_ids,
                    episode_ids: vec![],
                    season_number: None,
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
                service: "radarr".to_string(),
                message: e.to_string(),
            })?;
        if !resp.status().is_success() && !matches!(resp.status().as_u16(), 400 | 404) {
            let status = resp.status();
            let text = resp.text().await.unwrap_or_default();
            return Err(CoreError::Upstream {
                service: "radarr".to_string(),
                message: format!("cancel command HTTP {status}: {text}"),
            });
        }
        Ok(())
    }

    async fn trigger_movie_search(&self, movie_id: u64) -> CoreResult<()> {
        self.post_json(
            "/api/v3/command",
            &json!({
                "name": "MoviesSearch",
                "movieIds": [movie_id],
            }),
        )
        .await?;
        Ok(())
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
struct RawMovie {
    id: u64,
    tmdb_id: u64,
    title: String,
    year: Option<u16>,
    #[serde(default)]
    images: Vec<ArrImage>,
    #[serde(default)]
    monitored: bool,
    #[serde(default)]
    has_file: bool,
    status: Option<String>,
    is_available: Option<bool>,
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
struct RawQueueMovie {
    tmdb_id: u64,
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
    movie_id: Option<u64>,
    movie: Option<RawQueueMovie>,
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
