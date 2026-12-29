use assemblrr_protocol::{MediaSegment, MediaType, PlaybackEventState, TransferLimits};
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

use crate::error::CoreResult;

// ---------------------------------------------------------------------------
// TMDB domain types & trait
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
pub struct TmdbSummary {
    pub genres: Vec<String>,
    pub media_type: MediaType,
    pub tmdb_id: u64,
    pub title: String,
    pub overview: String,
    pub year: Option<u16>,
    pub rating: Option<f64>,
    pub poster_path: Option<String>,
    pub backdrop_path: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TmdbCast {
    pub name: String,
    pub character: Option<String>,
    pub profile_path: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct TmdbMovieDetail {
    pub tmdb_id: u64,
    pub title: String,
    pub tagline: Option<String>,
    pub overview: String,
    pub year: Option<u16>,
    pub runtime_minutes: Option<u32>,
    pub rating: Option<f64>,
    pub genres: Vec<String>,
    pub poster_path: Option<String>,
    pub backdrop_path: Option<String>,
    pub cast: Vec<TmdbCast>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct TmdbSeasonSummary {
    pub season_number: u32,
    pub name: String,
    pub episode_count: u32,
    pub poster_path: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct TmdbEpisode {
    pub season_number: u32,
    pub episode_number: u32,
    pub name: String,
    pub overview: Option<String>,
    pub still_path: Option<String>,
    pub air_date: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct TmdbTvDetail {
    pub tmdb_id: u64,
    pub tvdb_id: Option<u64>,
    pub title: String,
    pub tagline: Option<String>,
    pub overview: String,
    pub year: Option<u16>,
    pub rating: Option<f64>,
    pub genres: Vec<String>,
    pub poster_path: Option<String>,
    pub backdrop_path: Option<String>,
    pub cast: Vec<TmdbCast>,
    pub seasons: Vec<TmdbSeasonSummary>,
}

#[async_trait]
pub trait TmdbClient: Send + Sync {
    async fn trending_movies(&self) -> CoreResult<Vec<TmdbSummary>>;
    async fn trending_tv(&self) -> CoreResult<Vec<TmdbSummary>>;
    async fn popular_movies(&self) -> CoreResult<Vec<TmdbSummary>>;
    async fn popular_tv(&self) -> CoreResult<Vec<TmdbSummary>>;
    async fn search_multi(&self, query: &str) -> CoreResult<Vec<TmdbSummary>>;
    async fn movie_detail(&self, tmdb_id: u64) -> CoreResult<TmdbMovieDetail>;
    async fn tv_detail(&self, tmdb_id: u64) -> CoreResult<TmdbTvDetail>;
    async fn tv_season_episodes(
        &self,
        tmdb_id: u64,
        season_number: u32,
    ) -> CoreResult<Vec<TmdbEpisode>>;
    async fn tv_external_tvdb_id(&self, tmdb_id: u64) -> CoreResult<Option<u64>>;
}

// ---------------------------------------------------------------------------
// Jellyfin domain types & trait
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JellyfinAuthSession {
    pub access_token: String,
    pub user_id: String,
    pub username: String,
    pub server_id: String,
    pub is_admin: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JellyfinUserInfo {
    pub user_id: String,
    pub username: String,
    pub is_admin: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JellyfinLibraryItem {
    pub genres: Vec<String>,
    pub id: String,
    pub item_type: String,
    pub name: String,
    pub series_name: Option<String>,
    pub series_id: Option<String>,
    pub season_number: Option<u32>,
    pub episode_number: Option<u32>,
    pub overview: Option<String>,
    pub year: Option<u16>,
    pub tmdb_id: Option<u64>,
    pub tvdb_id: Option<u64>,
    pub position_ticks: u64,
    pub runtime_ticks: u64,
    pub has_backdrop: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JellyfinMediaStream {
    pub index: i32,
    pub stream_type: String,
    pub codec: Option<String>,
    pub language: Option<String>,
    pub display_title: String,
    pub is_default: bool,
    pub is_forced: bool,
    pub is_external: bool,
    pub channels: Option<i32>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JellyfinChapter {
    pub name: String,
    pub start_ticks: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JellyfinTrickplayMeta {
    pub width: u32,
    pub height: u32,
    pub tile_width: u32,
    pub tile_height: u32,
    pub thumbnail_count: u32,
    pub interval_ms: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JellyfinItemDetail {
    pub id: String,
    pub media_source_id: String,
    pub name: String,
    pub series_name: Option<String>,
    pub series_id: Option<String>,
    pub season_number: Option<u32>,
    pub episode_number: Option<u32>,
    pub position_ticks: u64,
    pub runtime_ticks: u64,
    pub streams: Vec<JellyfinMediaStream>,
    pub chapters: Vec<JellyfinChapter>,
    pub trickplay: Option<JellyfinTrickplayMeta>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JellyfinPlaybackReport {
    pub item_id: String,
    pub state: PlaybackEventState,
    pub position_ticks: u64,
    pub is_paused: bool,
    pub media_source_id: Option<String>,
    pub play_session_id: Option<String>,
    pub audio_stream_index: Option<i32>,
    pub subtitle_stream_index: Option<i32>,
    pub play_method: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LibraryScanStatus {
    pub busy: bool,
    pub completed_start: Option<std::time::SystemTime>,
}

#[async_trait]
pub trait JellyfinClient: Send + Sync {
    fn base_url(&self) -> &str;
    async fn authenticate_by_name(
        &self,
        username: &str,
        password: &str,
    ) -> CoreResult<JellyfinAuthSession>;
    async fn authenticate_by_name_with_device(
        &self,
        username: &str,
        password: &str,
        device_id: Option<&str>,
        device_name: Option<&str>,
    ) -> CoreResult<JellyfinAuthSession> {
        let _ = (device_id, device_name);
        self.authenticate_by_name(username, password).await
    }
    async fn get_current_user(&self, _token: &str) -> CoreResult<JellyfinUserInfo> {
        Err(crate::error::CoreError::Unauthorized(
            "Jellyfin token verification is unavailable".into(),
        ))
    }
    async fn resume_items(
        &self,
        user_id: &str,
        token: &str,
    ) -> CoreResult<Vec<JellyfinLibraryItem>>;
    async fn next_up_items(
        &self,
        user_id: &str,
        token: &str,
    ) -> CoreResult<Vec<JellyfinLibraryItem>>;
    async fn list_movies(&self, token: &str) -> CoreResult<Vec<JellyfinLibraryItem>>;
    async fn list_series(&self, token: &str) -> CoreResult<Vec<JellyfinLibraryItem>>;
    async fn list_series_episodes(
        &self,
        series_id: &str,
        user_id: Option<&str>,
        token: &str,
    ) -> CoreResult<Vec<JellyfinLibraryItem>>;
    async fn get_item_detail(
        &self,
        item_id: &str,
        user_id: Option<&str>,
        token: &str,
    ) -> CoreResult<JellyfinItemDetail>;
    async fn get_media_segments(
        &self,
        item_id: &str,
        token: &str,
    ) -> CoreResult<Vec<MediaSegment>>;
    async fn report_playback(&self, token: &str, report: &JellyfinPlaybackReport)
        -> CoreResult<()>;
    async fn trigger_library_refresh_safe(&self, token: &str) -> CoreResult<bool>;
    async fn library_scan_status(&self, _token: &str) -> CoreResult<Option<LibraryScanStatus>> {
        Ok(None)
    }
    async fn delete_item(&self, _item_id: &str, _token: &str) -> CoreResult<()> {
        Err(crate::error::CoreError::NotConfigured("Jellyfin deletion is unavailable".into()))
    }
}

// ---------------------------------------------------------------------------
// Radarr & Sonarr domain types & traits
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ArrRootFolder {
    pub id: u64,
    pub path: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ArrQualityProfile {
    pub id: u64,
    pub name: String,
}

#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ArrImage {
    pub cover_type: Option<String>,
    pub remote_url: Option<String>,
}

pub fn extract_arr_poster_url(images: &[ArrImage]) -> Option<String> {
    images.iter().find_map(|img| {
        let cover = img.cover_type.as_deref()?;
        if !cover.eq_ignore_ascii_case("poster") {
            return None;
        }
        let url = img.remote_url.as_deref()?.trim();
        if url.is_empty() {
            return None;
        }
        if let Some(rest) = url.strip_prefix("https://image.tmdb.org/t/p/original/") {
            Some(format!("https://image.tmdb.org/t/p/w500/{rest}"))
        } else {
            Some(url.to_string())
        }
    })
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RadarrMovie {
    pub id: u64,
    pub tmdb_id: u64,
    pub title: String,
    pub year: Option<u16>,
    pub poster_url: Option<String>,
    pub monitored: bool,
    pub has_file: bool,
    pub status: String,
    pub is_available: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArrHealthCheck {
    pub severity: String,
    pub message: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArrCommand {
    pub id: u64,
    /// Local movie or series IDs explicitly targeted by the command.
    pub target_ids: Vec<u64>,
    /// Local Sonarr episode IDs explicitly targeted by an `EpisodeSearch` command.
    pub episode_ids: Vec<u64>,
    /// Season number explicitly targeted by a `SeasonSearch` command.
    pub season_number: Option<u32>,
    pub name: String,
    pub status: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ArrQueueRecord {
    pub id: u64,
    pub download_id: Option<String>,
    pub movie_id: Option<u64>,
    pub series_id: Option<u64>,
    pub episode_id: Option<u64>,
    pub tmdb_id: Option<u64>,
    pub tvdb_id: Option<u64>,
    pub title: String,
    pub media_title: Option<String>,
    pub year: Option<u16>,
    pub poster_url: Option<String>,
    pub status: String,
    pub tracked_download_state: Option<String>,
    pub tracked_download_status: Option<String>,
    pub status_messages: Vec<String>,
    pub size: f64,
    pub sizeleft: f64,
    pub timeleft: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct QbitTorrentInfo {
    pub hash: String,
    pub name: String,
    pub state: String,
    pub progress: f64,
    pub size: u64,
    pub amount_left: u64,
    pub dlspeed: u64,
    pub eta: Option<u64>,
    pub downloaded: u64,
    pub num_seeds: u64,
    pub added_on: i64,
}

#[async_trait]
pub trait QbitClient: Send + Sync {
    async fn list_torrents(&self) -> CoreResult<Vec<QbitTorrentInfo>>;
    async fn list_trackers(&self, _hash: &str) -> CoreResult<Vec<String>> {
        Ok(vec![])
    }
    async fn add_trackers_and_reannounce(&self, _hash: &str, _urls: &[String]) -> CoreResult<()> {
        Ok(())
    }
    async fn delete_torrents(&self, _hashes: &[String], _delete_files: bool) -> CoreResult<()> {
        Ok(())
    }
    async fn ensure_category(&self, _category: &str, _save_path: &str) -> CoreResult<()> {
        Ok(())
    }
    async fn set_category(&self, _hashes: &[String], _category: &str) -> CoreResult<()> {
        Ok(())
    }
    async fn get_transfer_limits(&self) -> CoreResult<TransferLimits> {
        Ok(TransferLimits::default())
    }
    async fn set_transfer_limits(&self, _limits: TransferLimits) -> CoreResult<()> {
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SonarrEpisode {
    pub id: u64,
    pub series_id: u64,
    pub season_number: u32,
    pub episode_number: u32,
    pub title: Option<String>,
    pub monitored: bool,
    pub has_file: bool,
    pub air_date_utc: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SonarrSeason {
    pub season_number: u32,
    pub monitored: bool,
    pub episode_file_count: u32,
    pub episode_count: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SonarrSeries {
    pub tmdb_id: Option<u64>,
    pub id: u64,
    pub tvdb_id: u64,
    pub title: String,
    pub year: Option<u16>,
    pub poster_url: Option<String>,
    pub monitored: bool,
    pub seasons: Vec<SonarrSeason>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AddMovieRequest {
    pub tmdb_id: u64,
    pub title: String,
    pub year: u16,
    pub quality_profile_id: u64,
    pub root_folder_path: String,
}

#[async_trait]
pub trait RadarrClient: Send + Sync {
    async fn list_movies(&self) -> CoreResult<Vec<RadarrMovie>>;
    async fn get_queue(&self) -> CoreResult<Vec<ArrQueueRecord>>;
    async fn list_root_folders(&self) -> CoreResult<Vec<ArrRootFolder>>;
    async fn list_quality_profiles(&self) -> CoreResult<Vec<ArrQualityProfile>>;
    async fn add_movie(&self, req: &AddMovieRequest) -> CoreResult<RadarrMovie>;
    async fn delete_queue_item(&self, queue_id: u64, remove_from_client: bool) -> CoreResult<()>;
    async fn delete_queue_item_with_options(
        &self,
        queue_id: u64,
        remove_from_client: bool,
        _blocklist: bool,
    ) -> CoreResult<()> {
        self.delete_queue_item(queue_id, remove_from_client).await
    }
    async fn delete_queue_items_bulk(
        &self,
        queue_ids: &[u64],
        remove_from_client: bool,
        blocklist: bool,
    ) -> CoreResult<()> {
        for &id in queue_ids {
            self.delete_queue_item_with_options(id, remove_from_client, blocklist)
                .await?;
        }
        Ok(())
    }
    async fn delete_movie(&self, movie_id: u64, delete_files: bool) -> CoreResult<()>;
    async fn check_health(&self) -> CoreResult<()>;
    async fn get_health(&self) -> CoreResult<Vec<ArrHealthCheck>> {
        Ok(vec![])
    }
    async fn indexer_count(&self) -> CoreResult<usize> {
        Ok(0)
    }
    async fn download_client_count(&self) -> CoreResult<usize> {
        Ok(0)
    }
    async fn active_commands(&self) -> CoreResult<Vec<ArrCommand>> {
        Ok(vec![])
    }
    async fn cancel_command(&self, _command_id: u64) -> CoreResult<()> {
        Ok(())
    }
    async fn trigger_movie_search(&self, _movie_id: u64) -> CoreResult<()> {
        Ok(())
    }
    async fn refresh_monitored_downloads(&self) -> CoreResult<()> {
        Ok(())
    }
}

#[async_trait]
pub trait SonarrClient: Send + Sync {
    async fn list_series(&self) -> CoreResult<Vec<SonarrSeries>>;
    async fn lookup_by_tvdb(&self, tvdb_id: u64) -> CoreResult<Option<serde_json::Value>>;
    async fn get_queue(&self) -> CoreResult<Vec<ArrQueueRecord>>;
    async fn list_root_folders(&self) -> CoreResult<Vec<ArrRootFolder>>;
    async fn list_quality_profiles(&self) -> CoreResult<Vec<ArrQualityProfile>>;
    async fn add_series(
        &self,
        lookup_json: serde_json::Value,
        seasons: Option<&[u32]>,
        quality_profile_id: u64,
        root_folder_path: &str,
    ) -> CoreResult<SonarrSeries>;
    async fn monitor_seasons_and_search(
        &self,
        series_id: u64,
        seasons: &[u32],
    ) -> CoreResult<()>;
    async fn monitor_seasons(&self, series_id: u64, seasons: &[u32]) -> CoreResult<()> {
        self.monitor_seasons_and_search(series_id, seasons).await
    }
    async fn set_series_monitored(&self, _series_id: u64, _monitored: bool) -> CoreResult<()> {
        Ok(())
    }
    async fn list_episodes(&self, _series_id: u64) -> CoreResult<Vec<SonarrEpisode>> {
        Ok(vec![])
    }
    async fn set_episodes_monitored(
        &self,
        _episode_ids: &[u64],
        _monitored: bool,
    ) -> CoreResult<()> {
        Ok(())
    }
    async fn delete_queue_item(&self, queue_id: u64, remove_from_client: bool) -> CoreResult<()>;
    async fn delete_queue_item_with_options(
        &self,
        queue_id: u64,
        remove_from_client: bool,
        _blocklist: bool,
    ) -> CoreResult<()> {
        self.delete_queue_item(queue_id, remove_from_client).await
    }
    async fn delete_queue_items_bulk(
        &self,
        queue_ids: &[u64],
        remove_from_client: bool,
        blocklist: bool,
    ) -> CoreResult<()> {
        for &id in queue_ids {
            self.delete_queue_item_with_options(id, remove_from_client, blocklist)
                .await?;
        }
        Ok(())
    }
    async fn unmonitor_seasons(&self, series_id: u64, seasons: &[u32]) -> CoreResult<()>;
    async fn delete_series(&self, series_id: u64, delete_files: bool) -> CoreResult<()>;
    async fn check_health(&self) -> CoreResult<()>;
    async fn get_health(&self) -> CoreResult<Vec<ArrHealthCheck>> {
        Ok(vec![])
    }
    async fn indexer_count(&self) -> CoreResult<usize> {
        Ok(0)
    }
    async fn download_client_count(&self) -> CoreResult<usize> {
        Ok(0)
    }
    async fn active_commands(&self) -> CoreResult<Vec<ArrCommand>> {
        Ok(vec![])
    }
    async fn cancel_command(&self, _command_id: u64) -> CoreResult<()> {
        Ok(())
    }
    async fn trigger_series_search(&self, _series_id: u64) -> CoreResult<()> {
        Ok(())
    }
    async fn trigger_season_search(
        &self,
        _series_id: u64,
        _season_number: u32,
    ) -> CoreResult<Option<u64>> {
        Ok(None)
    }
    async fn trigger_episode_search(&self, _episode_ids: &[u64]) -> CoreResult<Option<u64>> {
        Ok(None)
    }
    async fn command_status(&self, _command_id: u64) -> CoreResult<Option<String>> {
        Ok(None)
    }
    async fn has_recent_grab(
        &self,
        _series_id: u64,
        _season_number: u32,
        _since_unix: i64,
    ) -> CoreResult<bool> {
        Ok(false)
    }
    async fn recent_grab_download_ids(
        &self,
        _series_id: u64,
        _season_number: Option<u32>,
        _since_unix: i64,
    ) -> CoreResult<Vec<String>> {
        Ok(vec![])
    }
    async fn refresh_monitored_downloads(&self) -> CoreResult<()> {
        Ok(())
    }
}

pub fn parse_provider_u64(map: &Option<HashMap<String, String>>, key: &str) -> Option<u64> {
    let m = map.as_ref()?;
    m.get(key)
        .or_else(|| {
            m.iter()
                .find(|(k, _)| k.eq_ignore_ascii_case(key))
                .map(|(_, v)| v)
        })
        .and_then(|v| v.trim().parse::<u64>().ok())
}
