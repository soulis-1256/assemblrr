use std::collections::HashMap;
use std::time::Duration;

use assemblrr_protocol::{MediaSegment, PlaybackEventState};
use async_trait::async_trait;
use reqwest::Client;
use serde::Deserialize;
use serde_json::json;

use crate::error::{CoreError, CoreResult};
use crate::services::traits::{
    parse_provider_u64, JellyfinAuthSession, JellyfinChapter, JellyfinClient, JellyfinItemDetail,
    JellyfinLibraryItem, JellyfinMediaStream, JellyfinPlaybackReport, JellyfinTrickplayMeta,
};

/// Builds the Jellyfin 12.4+ compliant `Authorization: MediaBrowser ...` header.
///
/// Legacy `X-Emby-Token` headers are never used.
pub fn build_mediabrowser_header(token: Option<&str>) -> String {
    match token.map(str::trim).filter(|t| !t.is_empty()) {
        Some(tok) => format!(
            "MediaBrowser Client=\"assemblrr\", Device=\"assemblrr-daemon\", DeviceId=\"assemblrr-v2\", Version=\"2.0\", Token=\"{tok}\""
        ),
        None => "MediaBrowser Client=\"assemblrr\", Device=\"assemblrr-daemon\", DeviceId=\"assemblrr-v2\", Version=\"2.0\"".to_string(),
    }
}

pub struct ReqwestJellyfinClient {
    http: Client,
    base_url: String,
}

impl ReqwestJellyfinClient {
    pub fn new(base_url: impl Into<String>) -> Self {
        let http = Client::builder()
            .timeout(Duration::from_secs(15))
            .build()
            .unwrap_or_else(|_| Client::new());
        Self {
            http,
            base_url: base_url.into().trim_end_matches('/').to_string(),
        }
    }

    async fn get_json<T: for<'de> Deserialize<'de>>(
        &self,
        path: &str,
        token: Option<&str>,
    ) -> CoreResult<T> {
        let url = format!("{}{}", self.base_url, path);
        let resp = self
            .http
            .get(&url)
            .header("Authorization", build_mediabrowser_header(token))
            .send()
            .await
            .map_err(|e| CoreError::Upstream {
                service: "jellyfin".to_string(),
                message: e.to_string(),
            })?;
        if resp.status().as_u16() == 401 {
            return Err(CoreError::Unauthorized("Jellyfin token rejected".to_string()));
        }
        if resp.status().as_u16() == 404 {
            return Err(CoreError::NotFound(format!("Jellyfin item not found: {path}")));
        }
        if !resp.status().is_success() {
            let status = resp.status();
            let body = resp.text().await.unwrap_or_default();
            return Err(CoreError::Upstream {
                service: "jellyfin".to_string(),
                message: format!("HTTP {status}: {}", body.chars().take(200).collect::<String>()),
            });
        }
        resp.json::<T>().await.map_err(|e| CoreError::Upstream {
            service: "jellyfin".to_string(),
            message: format!("invalid JSON: {e}"),
        })
    }

    /// Completes first-boot Jellyfin 12.4+ startup wizard using the exact proven
    /// `GET /Startup/FirstUser` -> `POST /Startup/Configuration` -> `POST /Startup/User` ->
    /// `POST /Startup/Complete` flow, then ensures Movies + TV Shows libraries and API key exist.
    pub async fn wire_initial_setup(
        &self,
        username: &str,
        password: &str,
    ) -> CoreResult<String> {
        let pub_info: RawPublicInfo = self.get_json("/System/Info/Public", None).await?;
        if !pub_info.startup_wizard_completed.unwrap_or(false) {
            // CRITICAL (Jellyfin 12.4+): GET /Startup/FirstUser must succeed with a non-empty
            // Name BEFORE POST /Startup/User, because FirstUser initializes the seed admin row.
            let mut first_user_ready = false;
            for _ in 0..20 {
                if let Ok(fu) = self.get_json::<RawFirstUser>("/Startup/FirstUser", None).await {
                    if fu.name.as_deref().map(|s| !s.trim().is_empty()).unwrap_or(false) {
                        first_user_ready = true;
                        break;
                    }
                }
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
            if !first_user_ready {
                return Err(CoreError::Upstream {
                    service: "jellyfin".to_string(),
                    message: "Jellyfin /Startup/FirstUser did not initialize in time".to_string(),
                });
            }

            let cfg_resp = self
                .http
                .post(format!("{}/Startup/Configuration", self.base_url))
                .json(&json!({
                    "UICulture": "en-US",
                    "MetadataCountryCode": "US",
                    "PreferredMetadataLanguage": "en",
                }))
                .send()
                .await
                .map_err(|e| CoreError::Upstream {
                    service: "jellyfin".to_string(),
                    message: format!("POST /Startup/Configuration failed: {e}"),
                })?;
            if !cfg_resp.status().is_success() {
                return Err(CoreError::Upstream {
                    service: "jellyfin".to_string(),
                    message: format!("POST /Startup/Configuration HTTP {}", cfg_resp.status()),
                });
            }

            let user_resp = self
                .http
                .post(format!("{}/Startup/User", self.base_url))
                .json(&json!({
                    "Name": username,
                    "Password": password,
                    "EnableAutoLogin": false,
                }))
                .send()
                .await
                .map_err(|e| CoreError::Upstream {
                    service: "jellyfin".to_string(),
                    message: format!("POST /Startup/User failed: {e}"),
                })?;
            if !user_resp.status().is_success() {
                let st = user_resp.status();
                let body = user_resp.text().await.unwrap_or_default();
                return Err(CoreError::Upstream {
                    service: "jellyfin".to_string(),
                    message: format!("POST /Startup/User HTTP {st}: {body}"),
                });
            }

            let done_resp = self
                .http
                .post(format!("{}/Startup/Complete", self.base_url))
                .header("Content-Type", "application/json")
                .send()
                .await
                .map_err(|e| CoreError::Upstream {
                    service: "jellyfin".to_string(),
                    message: format!("POST /Startup/Complete failed: {e}"),
                })?;
            if !done_resp.status().is_success() {
                return Err(CoreError::Upstream {
                    service: "jellyfin".to_string(),
                    message: format!("POST /Startup/Complete HTTP {}", done_resp.status()),
                });
            }

            tokio::time::sleep(Duration::from_secs(2)).await;
        }

        let session = self.authenticate_by_name(username, password).await?;
        let auth = build_mediabrowser_header(Some(&session.access_token));

        let existing: Vec<RawVirtualFolder> = self
            .get_json("/Library/VirtualFolders", Some(&session.access_token))
            .await
            .unwrap_or_default();

        for (name, ctype, path) in [
            ("Movies", "movies", "/data/media/movies"),
            ("TV Shows", "tvshows", "/data/media/tv"),
        ] {
            let already = existing.iter().any(|f| {
                f.name.as_deref() == Some(name)
                    && f.locations
                        .as_ref()
                        .map(|locs| locs.iter().any(|l| l == path))
                        .unwrap_or(false)
            });
            if !already {
                let enc_name = urlencoding::encode(name);
                let url = format!(
                    "{}/Library/VirtualFolders?name={enc_name}&collectionType={ctype}&paths={path}&refreshProgress=0",
                    self.base_url
                );
                let resp = self
                    .http
                    .post(url)
                    .header("Authorization", &auth)
                    .header("Content-Type", "application/json")
                    .send()
                    .await
                    .map_err(|e| CoreError::Upstream {
                        service: "jellyfin".to_string(),
                        message: format!("add library {name} failed: {e}"),
                    })?;
                if !resp.status().is_success() {
                    return Err(CoreError::Upstream {
                        service: "jellyfin".to_string(),
                        message: format!("add library {name} HTTP {}", resp.status()),
                    });
                }
            }
        }

        // Reuse or create "assemblrr" API key
        let keys: RawAuthKeys = self
            .get_json("/Auth/Keys", Some(&session.access_token))
            .await
            .unwrap_or_default();
        if let Some(existing_key) = keys
            .items
            .iter()
            .find(|k| k.app_name.as_deref() == Some("assemblrr"))
            .and_then(|k| k.access_token.clone())
        {
            return Ok(existing_key);
        }

        let key_resp = self
            .http
            .post(format!("{}/Auth/Keys?app=assemblrr", self.base_url))
            .header("Authorization", &auth)
            .send()
            .await
            .map_err(|e| CoreError::Upstream {
                service: "jellyfin".to_string(),
                message: format!("create API key failed: {e}"),
            })?;
        if !key_resp.status().is_success() {
            return Err(CoreError::Upstream {
                service: "jellyfin".to_string(),
                message: format!("create API key HTTP {}", key_resp.status()),
            });
        }

        let keys_after: RawAuthKeys = self
            .get_json("/Auth/Keys", Some(&session.access_token))
            .await
            .unwrap_or_default();
        let api_key = keys_after
            .items
            .into_iter()
            .find(|k| k.app_name.as_deref() == Some("assemblrr"))
            .and_then(|k| k.access_token)
            .unwrap_or(session.access_token);
        Ok(api_key)
    }
}

#[async_trait]
impl JellyfinClient for ReqwestJellyfinClient {
    fn base_url(&self) -> &str {
        &self.base_url
    }

    async fn authenticate_by_name(
        &self,
        username: &str,
        password: &str,
    ) -> CoreResult<JellyfinAuthSession> {
        let resp = self
            .http
            .post(format!("{}/Users/AuthenticateByName", self.base_url))
            .header("Authorization", build_mediabrowser_header(None))
            .json(&json!({
                "Username": username,
                "Pw": password,
            }))
            .send()
            .await
            .map_err(|e| CoreError::Upstream {
                service: "jellyfin".to_string(),
                message: e.to_string(),
            })?;

        if resp.status().as_u16() == 401 {
            return Err(CoreError::Unauthorized(
                "Invalid Jellyfin username or password".to_string(),
            ));
        }
        if !resp.status().is_success() {
            let status = resp.status();
            let body = resp.text().await.unwrap_or_default();
            return Err(CoreError::Upstream {
                service: "jellyfin".to_string(),
                message: format!("auth failed HTTP {status}: {}", body.chars().take(200).collect::<String>()),
            });
        }
        let parsed: RawAuthResponse = resp.json().await.map_err(|e| CoreError::Upstream {
            service: "jellyfin".to_string(),
            message: format!("invalid auth JSON: {e}"),
        })?;
        Ok(JellyfinAuthSession {
            access_token: parsed.access_token,
            user_id: parsed.user.id,
            username: parsed.user.name,
            server_id: parsed.server_id.unwrap_or_default(),
        })
    }

    async fn resume_items(
        &self,
        user_id: &str,
        token: &str,
    ) -> CoreResult<Vec<JellyfinLibraryItem>> {
        let raw: RawItemsResponse = self
            .get_json(
                &format!(
                    "/Users/{user_id}/Items/Resume?Recursive=true&Limit=20&Fields=ProviderIds,Overview,RunTimeTicks,UserData&MediaTypes=Video"
                ),
                Some(token),
            )
            .await?;
        Ok(raw.items.into_iter().map(Into::into).collect())
    }

    async fn next_up_items(
        &self,
        user_id: &str,
        token: &str,
    ) -> CoreResult<Vec<JellyfinLibraryItem>> {
        let raw: RawItemsResponse = self
            .get_json(
                &format!(
                    "/Shows/NextUp?UserId={user_id}&Limit=20&Fields=ProviderIds,Overview,RunTimeTicks,UserData"
                ),
                Some(token),
            )
            .await?;
        Ok(raw.items.into_iter().map(Into::into).collect())
    }

    async fn list_movies(&self, token: &str) -> CoreResult<Vec<JellyfinLibraryItem>> {
        let raw: RawItemsResponse = self
            .get_json(
                "/Items?Recursive=true&IncludeItemTypes=Movie&Fields=ProviderIds,Overview,RunTimeTicks,UserData",
                Some(token),
            )
            .await?;
        Ok(raw.items.into_iter().map(Into::into).collect())
    }

    async fn list_series(&self, token: &str) -> CoreResult<Vec<JellyfinLibraryItem>> {
        let raw: RawItemsResponse = self
            .get_json(
                "/Items?Recursive=true&IncludeItemTypes=Series&Fields=ProviderIds,Overview,UserData",
                Some(token),
            )
            .await?;
        Ok(raw.items.into_iter().map(Into::into).collect())
    }

    async fn list_series_episodes(
        &self,
        series_id: &str,
        user_id: Option<&str>,
        token: &str,
    ) -> CoreResult<Vec<JellyfinLibraryItem>> {
        let user_param = user_id
            .map(|u| format!("UserId={u}&"))
            .unwrap_or_default();
        let raw: RawItemsResponse = self
            .get_json(
                &format!(
                    "/Shows/{series_id}/Episodes?{user_param}Fields=ProviderIds,Overview,RunTimeTicks,UserData"
                ),
                Some(token),
            )
            .await?;
        Ok(raw.items.into_iter().map(Into::into).collect())
    }

    async fn get_item_detail(
        &self,
        item_id: &str,
        user_id: Option<&str>,
        token: &str,
    ) -> CoreResult<JellyfinItemDetail> {
        let path = match user_id {
            Some(uid) if !uid.is_empty() => format!("/Users/{uid}/Items/{item_id}"),
            _ => format!("/Items?Ids={item_id}&Fields=MediaSources,MediaStreams,Chapters,Trickplay,UserData"),
        };

        let raw: RawDetailedItem = if user_id.map(|u| !u.is_empty()).unwrap_or(false) {
            self.get_json(&path, Some(token)).await?
        } else {
            let list: RawDetailedItemsResponse = self.get_json(&path, Some(token)).await?;
            list.items
                .into_iter()
                .next()
                .ok_or_else(|| CoreError::NotFound(format!("Jellyfin item {item_id} not found")))?
        };

        let media_source_id = raw
            .media_sources
            .as_ref()
            .and_then(|ms| ms.first())
            .and_then(|s| s.id.clone())
            .unwrap_or_else(|| raw.id.clone());

        let streams_source = raw
            .media_sources
            .as_ref()
            .and_then(|ms| ms.first())
            .and_then(|s| s.media_streams.as_ref())
            .or(raw.media_streams.as_ref());

        let streams = streams_source
            .map(|list| {
                list.iter()
                    .map(|s| JellyfinMediaStream {
                        index: s.index,
                        stream_type: s.stream_type.clone().unwrap_or_default(),
                        codec: s.codec.clone(),
                        language: s.language.clone(),
                        display_title: s
                            .display_title
                            .clone()
                            .or_else(|| s.title.clone())
                            .or_else(|| s.language.clone())
                            .unwrap_or_else(|| format!("Track {}", s.index)),
                        is_default: s.is_default.unwrap_or(false),
                        is_forced: s.is_forced.unwrap_or(false),
                        is_external: s.is_external.unwrap_or(false),
                        channels: s.channels,
                    })
                    .collect()
            })
            .unwrap_or_default();

        let chapters = raw
            .chapters
            .unwrap_or_default()
            .into_iter()
            .map(|c| JellyfinChapter {
                name: c.name.unwrap_or_else(|| "Chapter".to_string()),
                start_ticks: c.start_position_ticks.unwrap_or(0),
            })
            .collect();

        // Extract best Trickplay resolution metadata if Jellyfin generated Trickplay tiles
        let trickplay = raw.trickplay.as_ref().and_then(|by_source| {
            let by_width = by_source
                .get(&media_source_id)
                .or_else(|| by_source.values().next())?;
            by_width
                .values()
                .max_by_key(|meta| meta.width)
                .map(|m| JellyfinTrickplayMeta {
                    width: m.width,
                    height: m.height,
                    tile_width: m.tile_width,
                    tile_height: m.tile_height,
                    thumbnail_count: m.thumbnail_count,
                    interval_ms: m.interval,
                })
        });

        Ok(JellyfinItemDetail {
            id: raw.id,
            media_source_id,
            name: raw.name.unwrap_or_else(|| "Untitled".to_string()),
            series_name: raw.series_name,
            series_id: raw.series_id,
            season_number: raw.parent_index_number,
            episode_number: raw.index_number,
            position_ticks: raw
                .user_data
                .as_ref()
                .and_then(|u| u.playback_position_ticks)
                .unwrap_or(0),
            runtime_ticks: raw.run_time_ticks.unwrap_or(0),
            streams,
            chapters,
            trickplay,
        })
    }

    async fn get_media_segments(
        &self,
        item_id: &str,
        token: &str,
    ) -> CoreResult<Vec<MediaSegment>> {
        let resp = self
            .http
            .get(format!("{}/MediaSegments/{item_id}", self.base_url))
            .header("Authorization", build_mediabrowser_header(Some(token)))
            .send()
            .await;
        let Ok(resp) = resp else {
            return Ok(Vec::new());
        };
        if !resp.status().is_success() {
            return Ok(Vec::new());
        }
        let parsed: RawSegmentsResponse = resp.json().await.unwrap_or_default();
        Ok(parsed
            .items
            .into_iter()
            .map(|s| MediaSegment {
                segment_type: s.segment_type.unwrap_or_else(|| "Unknown".to_string()),
                start_ticks: s.start_ticks.unwrap_or(0),
                end_ticks: s.end_ticks.unwrap_or(0),
            })
            .collect())
    }

    async fn report_playback(
        &self,
        token: &str,
        report: &JellyfinPlaybackReport,
    ) -> CoreResult<()> {
        let endpoint = match report.state {
            PlaybackEventState::Start => "/Sessions/Playing",
            PlaybackEventState::Progress | PlaybackEventState::Pause => "/Sessions/Playing/Progress",
            PlaybackEventState::Stop => "/Sessions/Playing/Stopped",
        };
        let mut body = json!({
            "ItemId": report.item_id,
            "PositionTicks": report.position_ticks,
            "IsPaused": report.is_paused,
            "CanSeek": true,
            "PlayMethod": "DirectPlay",
        });
        if let Some(ms) = &report.media_source_id {
            body["MediaSourceId"] = json!(ms);
        }
        if let Some(ps) = &report.play_session_id {
            body["PlaySessionId"] = json!(ps);
        }
        if let Some(ai) = report.audio_stream_index {
            body["AudioStreamIndex"] = json!(ai);
        }
        if let Some(si) = report.subtitle_stream_index {
            body["SubtitleStreamIndex"] = json!(si);
        }

        let resp = self
            .http
            .post(format!("{}{}", self.base_url, endpoint))
            .header("Authorization", build_mediabrowser_header(Some(token)))
            .json(&body)
            .send()
            .await
            .map_err(|e| CoreError::Upstream {
                service: "jellyfin".to_string(),
                message: e.to_string(),
            })?;
        if !resp.status().is_success() {
            let status = resp.status();
            let text = resp.text().await.unwrap_or_default();
            return Err(CoreError::Upstream {
                service: "jellyfin".to_string(),
                message: format!("progress relay HTTP {status}: {}", text.chars().take(150).collect::<String>()),
            });
        }
        Ok(())
    }

    /// Safely triggers a Jellyfin library scan without cancelling an already-running scan
    /// (preserving the proven `RefreshLibrary` check from `scripts/jellyfin-refresh.sh`).
    async fn trigger_library_refresh_safe(&self, token: &str) -> CoreResult<bool> {
        let tasks: Vec<RawScheduledTask> = self
            .get_json("/ScheduledTasks", Some(token))
            .await
            .unwrap_or_default();
        let busy = tasks
            .iter()
            .find(|t| t.key.as_deref() == Some("RefreshLibrary"))
            .and_then(|t| t.state.as_deref())
            .map(|s| matches!(s, "Running" | "Cancelling"))
            .unwrap_or(false);
        if busy {
            return Ok(false);
        }

        let resp = self
            .http
            .post(format!("{}/Library/Refresh", self.base_url))
            .header("Authorization", build_mediabrowser_header(Some(token)))
            .send()
            .await
            .map_err(|e| CoreError::Upstream {
                service: "jellyfin".to_string(),
                message: e.to_string(),
            })?;
        Ok(resp.status().is_success())
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct RawPublicInfo {
    startup_wizard_completed: Option<bool>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct RawFirstUser {
    name: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct RawVirtualFolder {
    name: Option<String>,
    locations: Option<Vec<String>>,
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "PascalCase")]
struct RawAuthKeys {
    #[serde(default)]
    items: Vec<RawAuthKey>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct RawAuthKey {
    app_name: Option<String>,
    access_token: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct RawAuthResponse {
    access_token: String,
    server_id: Option<String>,
    user: RawUser,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct RawUser {
    id: String,
    name: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct RawUserData {
    playback_position_ticks: Option<u64>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct RawItem {
    id: String,
    #[serde(rename = "Type")]
    item_type: Option<String>,
    name: Option<String>,
    series_name: Option<String>,
    series_id: Option<String>,
    parent_index_number: Option<u32>,
    index_number: Option<u32>,
    overview: Option<String>,
    production_year: Option<u16>,
    provider_ids: Option<HashMap<String, String>>,
    run_time_ticks: Option<u64>,
    user_data: Option<RawUserData>,
}

impl From<RawItem> for JellyfinLibraryItem {
    fn from(raw: RawItem) -> Self {
        let tmdb_id = parse_provider_u64(&raw.provider_ids, "Tmdb");
        let tvdb_id = parse_provider_u64(&raw.provider_ids, "Tvdb");
        Self {
            id: raw.id,
            item_type: raw.item_type.unwrap_or_default(),
            name: raw.name.unwrap_or_default(),
            series_name: raw.series_name,
            series_id: raw.series_id,
            season_number: raw.parent_index_number,
            episode_number: raw.index_number,
            overview: raw.overview,
            year: raw.production_year,
            tmdb_id,
            tvdb_id,
            position_ticks: raw
                .user_data
                .as_ref()
                .and_then(|u| u.playback_position_ticks)
                .unwrap_or(0),
            runtime_ticks: raw.run_time_ticks.unwrap_or(0),
        }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct RawItemsResponse {
    #[serde(default)]
    items: Vec<RawItem>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct RawDetailedItemsResponse {
    #[serde(default)]
    items: Vec<RawDetailedItem>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct RawMediaSource {
    id: Option<String>,
    media_streams: Option<Vec<RawMediaStream>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct RawMediaStream {
    #[serde(default)]
    index: i32,
    #[serde(rename = "Type")]
    stream_type: Option<String>,
    codec: Option<String>,
    language: Option<String>,
    display_title: Option<String>,
    title: Option<String>,
    is_default: Option<bool>,
    is_forced: Option<bool>,
    is_external: Option<bool>,
    channels: Option<i32>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct RawChapter {
    name: Option<String>,
    start_position_ticks: Option<u64>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct RawTrickplayInfo {
    width: u32,
    height: u32,
    tile_width: u32,
    tile_height: u32,
    thumbnail_count: u32,
    interval: u32,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct RawDetailedItem {
    id: String,
    name: Option<String>,
    series_name: Option<String>,
    series_id: Option<String>,
    parent_index_number: Option<u32>,
    index_number: Option<u32>,
    run_time_ticks: Option<u64>,
    user_data: Option<RawUserData>,
    media_sources: Option<Vec<RawMediaSource>>,
    media_streams: Option<Vec<RawMediaStream>>,
    chapters: Option<Vec<RawChapter>>,
    trickplay: Option<HashMap<String, HashMap<String, RawTrickplayInfo>>>,
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "PascalCase")]
struct RawSegmentsResponse {
    #[serde(default)]
    items: Vec<RawMediaSegment>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct RawMediaSegment {
    #[serde(rename = "Type")]
    segment_type: Option<String>,
    start_ticks: Option<u64>,
    end_ticks: Option<u64>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct RawScheduledTask {
    key: Option<String>,
    state: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mediabrowser_header_uses_modern_format_never_emby() {
        let anon = build_mediabrowser_header(None);
        assert!(anon.starts_with("MediaBrowser "));
        assert!(!anon.contains("Token="));
        assert!(!anon.contains("Emby"));

        let authed = build_mediabrowser_header(Some("tok123"));
        assert!(authed.contains("Token=\"tok123\""));
        assert!(authed.starts_with("MediaBrowser "));
    }
}
