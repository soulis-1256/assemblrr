mod pending;

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use assemblrr_protocol::{
    CancelRequestResponse, CreateRequestPayload, CreateRequestResponse, DeleteLibraryResponse,
    DownloadItem, DownloadsResponse, EpisodeRef, MediaType, RetrySearchPayload,
    RetrySearchResponse, TransferLimits, WsEvent,
};
use tokio::sync::Mutex;
use tracing::{info, warn};

use crate::error::{CoreError, CoreResult};
use crate::events::EventBus;
use crate::services::{
    find_corrupted_trackers, AddMovieRequest, ArrQueueRecord, JellyfinClient, QbitClient,
    QbitTorrentInfo, RadarrClient, SonarrClient, SonarrEpisode, TmdbClient,
};

const MAX_EPISODE_SEARCH_BATCH: usize = 25;
const DEFAULT_STALLED_GRAB_SECS: i64 = 120;
const PENDING_READY_TIMEOUT: Duration = Duration::from_secs(60);
const MOVIES_IMPORTED_CATEGORY: &str = "movies-imported";
const TV_IMPORTED_CATEGORY: &str = "tv-imported";

fn now_unix_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

fn stalled_grab_threshold_secs() -> i64 {
    std::env::var("ASSEMBLRR_STALLED_GRAB_SECS")
        .ok()
        .and_then(|v| v.trim().parse::<i64>().ok())
        .unwrap_or(DEFAULT_STALLED_GRAB_SECS)
}

/// Parses an ISO-8601 / RFC-3339 UTC timestamp (e.g. `"2026-12-26T01:00:00Z"`) into Unix seconds.
pub(crate) fn parse_rfc3339_unix_secs(raw: &str) -> Option<i64> {
    let s = raw.trim();
    if s.len() < 19 {
        return None;
    }
    let bytes = s.as_bytes();
    if bytes[4] != b'-' || bytes[7] != b'-' || (bytes[10] != b'T' && bytes[10] != b't' && bytes[10] != b' ') || bytes[13] != b':' || bytes[16] != b':' {
        return None;
    }
    let year: i64 = s[0..4].parse().ok()?;
    let month: u32 = s[5..7].parse().ok()?;
    let day: u32 = s[8..10].parse().ok()?;
    let hour: i64 = s[11..13].parse().ok()?;
    let minute: i64 = s[14..16].parse().ok()?;
    let second: i64 = s[17..19].parse().ok()?;
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) || hour > 23 || minute > 59 || second > 60 {
        return None;
    }

    // Parse optional fractional seconds and timezone offset (Z or ±HH:MM)
    let mut rest = &s[19..];
    if let Some(after_dot) = rest.strip_prefix('.') {
        let frac_len = after_dot.bytes().take_while(|b| b.is_ascii_digit()).count();
        rest = &after_dot[frac_len..];
    }
    let tz_offset_secs: i64 = if rest.is_empty() || rest.eq_ignore_ascii_case("Z") {
        0
    } else if rest.len() >= 6 && (rest.starts_with('+') || rest.starts_with('-')) {
        let sign: i64 = if rest.starts_with('+') { 1 } else { -1 };
        let tzh: i64 = rest[1..3].parse().ok()?;
        let tzm: i64 = rest[4..6].parse().ok()?;
        sign * (tzh * 3600 + tzm * 60)
    } else {
        return None;
    };

    // Howard Hinnant's civil-to-days algorithm (days since 1970-01-01)
    let y = year - if month <= 2 { 1 } else { 0 };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let m = month as i64;
    let doy = (153 * (m + if m > 2 { -3 } else { 9 }) + 2) / 5 + day as i64 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;

    Some(days * 86_400 + hour * 3600 + minute * 60 + second - tz_offset_secs)
}

pub(crate) fn episode_has_aired(ep: &SonarrEpisode, now_unix: i64) -> bool {
    ep.air_date_utc
        .as_deref()
        .and_then(parse_rfc3339_unix_secs)
        .is_some_and(|air| air <= now_unix)
}

pub fn is_stalled_zero_grab(t: &QbitTorrentInfo, now_unix: i64, threshold_secs: i64) -> bool {
    threshold_secs > 0
        && matches!(t.state.as_str(), "metaDL" | "forcedMetaDL" | "stalledDL")
        && t.progress <= 0.0
        && t.downloaded == 0
        && t.num_seeds == 0
        && t.dlspeed == 0
        && t.added_on > 0
        && (now_unix - t.added_on) >= threshold_secs
}

pub struct RequestEngine {
    tmdb: Arc<dyn TmdbClient>,
    jellyfin: Arc<dyn JellyfinClient>,
    radarr: Option<Arc<dyn RadarrClient>>,
    sonarr: Option<Arc<dyn SonarrClient>>,
    qbit: Option<Arc<dyn QbitClient>>,
    events: EventBus,
    tracker: Mutex<QueueTracker>,
}

#[derive(Default)]
struct QueueTracker {
    prev_bytes_left: HashMap<String, (u64, Instant)>,
    active_ids: HashMap<String, TrackedDownload>,
    pending_ready: Vec<PendingReady>,
    sanitized_hashes: HashSet<String>,
    failed_over_hashes: HashSet<String>,
    healed_blocked_keys: HashSet<String>,
    seerr_sync_needed: bool,
}

#[derive(Clone)]
struct TrackedDownload {
    media_type: MediaType,
    tmdb_id: Option<u64>,
    tvdb_id: Option<u64>,
    title: String,
    media_title: Option<String>,
    year: Option<u16>,
    poster_url: Option<String>,
    size_bytes: u64,
}

#[derive(Clone)]
struct PendingReady {
    media_type: MediaType,
    tmdb_id: Option<u64>,
    tvdb_id: Option<u64>,
    title: String,
    media_title: Option<String>,
    year: Option<u16>,
    poster_url: Option<String>,
    size_bytes: u64,
    completed_at: Instant,
    scan_start_before: Option<SystemTime>,
    already_in_jf: bool,
    jf_episode_count_before: Option<usize>,
    saw_scan_busy: bool,
    retried_refresh: bool,
}

impl PendingReady {
    fn same_title(&self, media_type: MediaType, tmdb_id: Option<u64>, tvdb_id: Option<u64>) -> bool {
        if self.media_type != media_type {
            return false;
        }
        (self.tmdb_id.is_some() && self.tmdb_id == tmdb_id)
            || (self.tvdb_id.is_some() && self.tvdb_id == tvdb_id)
    }

    fn to_download_item(&self) -> DownloadItem {
        let kind = match self.media_type {
            MediaType::Movie => "movie",
            MediaType::Tv => "tv",
        };
        let id = self.tmdb_id.or(self.tvdb_id).unwrap_or(0);
        let arr_service = match self.media_type {
            MediaType::Movie => "radarr",
            MediaType::Tv => "sonarr",
        };
        DownloadItem {
            request_id: format!("importing:{kind}:{id}"),
            arr_service: arr_service.to_string(),
            arr_queue_id: 0,
            media_type: self.media_type,
            tmdb_id: self.tmdb_id,
            tvdb_id: self.tvdb_id,
            title: self
                .media_title
                .clone()
                .unwrap_or_else(|| self.title.clone()),
            media_title: self.media_title.clone(),
            year: self.year,
            poster_url: self.poster_url.clone(),
            release_title: self.title.clone(),
            status: "importing".to_string(),
            percent: 100.0,
            size_bytes: self.size_bytes,
            size_left_bytes: 0,
            speed_bytes_per_sec: None,
            eta_seconds: None,
        }
    }
}

impl RequestEngine {
    pub fn new(
        tmdb: Arc<dyn TmdbClient>,
        jellyfin: Arc<dyn JellyfinClient>,
        radarr: Option<Arc<dyn RadarrClient>>,
        sonarr: Option<Arc<dyn SonarrClient>>,
        qbit: Option<Arc<dyn QbitClient>>,
        events: EventBus,
    ) -> Self {
        Self {
            tmdb,
            jellyfin,
            radarr,
            sonarr,
            qbit,
            events,
            tracker: Mutex::new(QueueTracker::default()),
        }
    }

    pub async fn create_request(
        &self,
        payload: &CreateRequestPayload,
    ) -> CoreResult<CreateRequestResponse> {
        match payload.media_type {
            MediaType::Movie => self.request_movie(payload.tmdb_id).await,
            MediaType::Tv => {
                self.request_tv(
                    payload.tmdb_id,
                    payload.seasons.as_deref(),
                    payload.episodes.as_deref(),
                )
                .await
            }
        }
    }

    pub async fn retry_search(
        &self,
        payload: &RetrySearchPayload,
    ) -> CoreResult<RetrySearchResponse> {
        match payload.media_type {
            MediaType::Movie => {
                let radarr = self.radarr.as_ref().ok_or_else(|| {
                    CoreError::NotConfigured("Radarr is not configured".to_string())
                })?;
                let movies = radarr.list_movies().await?;
                let movie = movies
                    .into_iter()
                    .find(|m| m.tmdb_id == payload.tmdb_id)
                    .ok_or_else(|| {
                        CoreError::NotFound(format!(
                            "Movie {} is not in Radarr yet",
                            payload.tmdb_id
                        ))
                    })?;
                radarr.trigger_movie_search(movie.id).await?;
                Ok(RetrySearchResponse {
                    triggered: true,
                    message: format!("Triggered Radarr indexer search for '{}'", movie.title),
                })
            }
            MediaType::Tv => {
                let sonarr = self.sonarr.as_ref().ok_or_else(|| {
                    CoreError::NotConfigured("Sonarr is not configured".to_string())
                })?;
                let tvdb_id = self
                    .tmdb
                    .tv_external_tvdb_id(payload.tmdb_id)
                    .await?
                    .ok_or_else(|| {
                        CoreError::NotFound(format!(
                            "Could not resolve TVDB ID for TMDB show {}",
                            payload.tmdb_id
                        ))
                    })?;
                let series_list = sonarr.list_series().await?;
                let series = series_list
                    .into_iter()
                    .find(|s| s.tvdb_id == tvdb_id)
                    .ok_or_else(|| {
                        CoreError::NotFound(format!(
                            "Show {} is not in Sonarr yet",
                            payload.tmdb_id
                        ))
                    })?;
                self.smart_search_series(sonarr, series.id, None).await?;
                Ok(RetrySearchResponse {
                    triggered: true,
                    message: format!("Triggered Sonarr indexer search for '{}'", series.title),
                })
            }
        }
    }

    /// Triggers searches for all currently pending Radarr movies and Sonarr series
    /// (e.g. immediately after new Prowlarr indexers are added and synced).
    pub async fn retry_all_pending(&self) {
        let pending = self.list_requests().await;
        for req in pending.requests {
            if req.diagnostics.state == "blocked" || req.diagnostics.state == "unreleased" {
                continue;
            }
            let _ = self.retry_pending(&req.request_id).await;
        }
    }

    async fn wait_for_sonarr_episodes(
        sonarr: &Arc<dyn SonarrClient>,
        series_id: u64,
    ) -> Vec<SonarrEpisode> {
        let mut latest_eps = Vec::new();
        for attempt in 0..24 {
            if let Ok(eps) = sonarr.list_episodes(series_id).await {
                if !eps.is_empty() {
                    latest_eps = eps;
                    let refresh_running = sonarr
                        .active_commands()
                        .await
                        .unwrap_or_default()
                        .iter()
                        .any(|c| {
                            c.name == "RefreshSeries" && c.target_ids.contains(&series_id)
                        });
                    if !refresh_running {
                        return latest_eps;
                    }
                }
            }
            if attempt < 23 {
                tokio::time::sleep(Duration::from_millis(250)).await;
            }
        }
        latest_eps
    }

    /// Smart TV search orchestration that avoids Sonarr's season-pack search blind spot
    /// on keyword-only indexers (like The Pirate Bay) for ongoing or pack-less seasons:
    /// - For ongoing/partially-aired seasons, single missing episodes, or episode-only
    ///   monitoring: dispatches `EpisodeSearch` directly so indexers receive `SxxEyy`.
    /// - For fully-aired monitored seasons with >= 2 missing episodes: tries `SeasonSearch`
    ///   first (preferring clean season packs) and spawns an automatic fallback that checks
    ///   when `SeasonSearch` finishes and dispatches `EpisodeSearch` if nothing was grabbed.
    pub(crate) async fn smart_search_series(
        &self,
        sonarr: &Arc<dyn SonarrClient>,
        series_id: u64,
        scope_seasons: Option<&[u32]>,
    ) -> CoreResult<()> {
        let (series_list, episodes, queue) = tokio::try_join!(
            sonarr.list_series(),
            sonarr.list_episodes(series_id),
            sonarr.get_queue(),
        )?;

        if episodes.is_empty() {
            return sonarr.trigger_series_search(series_id).await;
        }

        let series = series_list.into_iter().find(|s| s.id == series_id);
        let monitored_seasons: HashSet<u32> = series
            .as_ref()
            .map(|s| {
                s.seasons
                    .iter()
                    .filter(|sn| sn.monitored)
                    .map(|sn| sn.season_number)
                    .collect()
            })
            .unwrap_or_default();

        let queued_ep_ids: HashSet<u64> = queue
            .iter()
            .filter(|q| q.series_id == Some(series_id))
            .filter_map(|q| q.episode_id)
            .collect();
        let series_has_unscoped_queue = scope_seasons.is_none()
            && queue.iter().any(|q| {
                q.series_id == Some(series_id)
                    && q.episode_id.is_none()
                    && !q.status.eq_ignore_ascii_case("warning")
                    && !q.status.eq_ignore_ascii_case("failed")
            });

        if series_has_unscoped_queue {
            return Ok(());
        }

        let now = now_unix_secs();
        let mut by_season: BTreeMap<u32, Vec<&SonarrEpisode>> = BTreeMap::new();
        for ep in &episodes {
            if let Some(scope) = scope_seasons {
                if !scope.contains(&ep.season_number) {
                    continue;
                }
            } else if ep.season_number == 0 && !ep.monitored {
                continue;
            }
            by_season.entry(ep.season_number).or_default().push(ep);
        }

        let mut direct_episode_ids: Vec<u64> = Vec::new();
        let mut fallback_seasons: Vec<(u32, u64, i64, Vec<u64>)> = Vec::new();
        let mut triggered_any = false;

        for (season_num, season_eps) in by_season {
            let missing_aired_ids: Vec<u64> = season_eps
                .iter()
                .filter(|e| {
                    e.monitored
                        && !e.has_file
                        && !queued_ep_ids.contains(&e.id)
                        && episode_has_aired(e, now)
                })
                .map(|e| e.id)
                .collect();

            if missing_aired_ids.is_empty() {
                continue;
            }

            let whole_season_monitored = monitored_seasons.contains(&season_num);
            let all_season_episodes_aired =
                !season_eps.is_empty() && season_eps.iter().all(|e| episode_has_aired(e, now));

            if whole_season_monitored && all_season_episodes_aired && missing_aired_ids.len() >= 2 {
                let search_started = now_unix_secs();
                let cmd_id = sonarr.trigger_season_search(series_id, season_num).await?;
                triggered_any = true;
                if let Some(cid) = cmd_id {
                    fallback_seasons.push((season_num, cid, search_started, missing_aired_ids));
                }
            } else {
                direct_episode_ids.extend(missing_aired_ids);
            }
        }

        if !direct_episode_ids.is_empty() {
            direct_episode_ids.truncate(MAX_EPISODE_SEARCH_BATCH);
            let _ = sonarr.trigger_episode_search(&direct_episode_ids).await?;
            triggered_any = true;
        }

        if !fallback_seasons.is_empty() {
            let sonarr_bg = Arc::clone(sonarr);
            tokio::spawn(async move {
                for (season_num, cmd_id, search_started, candidate_ids) in fallback_seasons {
                    // Wait for Sonarr's SeasonSearch command to finish (up to 30s)
                    for _ in 0..30 {
                        tokio::time::sleep(Duration::from_secs(1)).await;
                        match sonarr_bg.command_status(cmd_id).await {
                            Ok(Some(st))
                                if matches!(
                                    st.to_ascii_lowercase().as_str(),
                                    "completed" | "failed" | "aborted" | "cancelled"
                                ) =>
                            {
                                break;
                            }
                            Ok(None) | Err(_) => break,
                            _ => {}
                        }
                    }
                    // Give Sonarr a brief moment to commit history / queue records
                    tokio::time::sleep(Duration::from_secs(2)).await;

                    // Sonarr records grabbed releases in history synchronously even before its
                    // 60s download-client poll populates /api/v3/queue. Check history first so we
                    // never fire redundant EpisodeSearch calls on top of a grabbed season pack.
                    if sonarr_bg
                        .has_recent_grab(series_id, season_num, search_started - 5)
                        .await
                        .unwrap_or(false)
                    {
                        continue;
                    }

                    let queue = sonarr_bg.get_queue().await.unwrap_or_default();
                    let season_in_queue = queue.iter().any(|q| {
                        q.series_id == Some(series_id)
                            && (q.episode_id.is_none()
                                || q.episode_id.is_some_and(|eid| candidate_ids.contains(&eid)))
                    });
                    if season_in_queue {
                        continue;
                    }

                    let fresh_eps = sonarr_bg.list_episodes(series_id).await.unwrap_or_default();
                    let still_missing: Vec<u64> = fresh_eps
                        .into_iter()
                        .filter(|e| {
                            e.season_number == season_num
                                && e.monitored
                                && !e.has_file
                                && candidate_ids.contains(&e.id)
                        })
                        .map(|e| e.id)
                        .take(MAX_EPISODE_SEARCH_BATCH)
                        .collect();

                    if !still_missing.is_empty() {
                        info!(
                            "SeasonSearch for series {series_id} S{season_num:02} grabbed 0 releases; falling back to EpisodeSearch for {} episode(s)",
                            still_missing.len()
                        );
                        let _ = sonarr_bg.trigger_episode_search(&still_missing).await;
                    }
                }
            });
        }

        if !triggered_any {
            // Nothing aired and missing right now (e.g. entirely upcoming season) — no-op cleanly.
            return Ok(());
        }

        Ok(())
    }

    async fn request_movie(&self, tmdb_id: u64) -> CoreResult<CreateRequestResponse> {
        let radarr = self
            .radarr
            .as_ref()
            .ok_or_else(|| CoreError::NotConfigured("Radarr is not configured".to_string()))?;

        let existing = radarr.list_movies().await?;
        if let Some(m) = existing.into_iter().find(|m| m.tmdb_id == tmdb_id) {
            return Ok(CreateRequestResponse {
                request_id: format!("movie:{tmdb_id}"),
                media_type: MediaType::Movie,
                tmdb_id,
                title: Some(m.title.clone()),
                status: if m.has_file { "available" } else { "requested" }.to_string(),
                message: format!("'{}' is already tracked in Radarr", m.title),
            });
        }

        let detail = self.tmdb.movie_detail(tmdb_id).await?;
        let roots = radarr.list_root_folders().await?;
        let root_folder = roots
            .first()
            .map(|r| r.path.clone())
            .unwrap_or_else(|| "/data/media/movies".to_string());
        let profiles = radarr.list_quality_profiles().await?;
        let profile_id = profiles.first().map(|p| p.id).unwrap_or(1);

        let added = radarr
            .add_movie(&AddMovieRequest {
                tmdb_id,
                title: detail.title.clone(),
                year: detail.year.unwrap_or(0),
                quality_profile_id: profile_id,
                root_folder_path: root_folder,
            })
            .await?;

        Ok(CreateRequestResponse {
            request_id: format!("movie:{}", added.tmdb_id),
            media_type: MediaType::Movie,
            tmdb_id: added.tmdb_id,
            title: Some(added.title.clone()),
            status: "requested".to_string(),
            message: format!("Requested '{}' in Radarr", added.title),
        })
    }

    async fn request_tv(
        &self,
        tmdb_id: u64,
        seasons: Option<&[u32]>,
        episodes: Option<&[EpisodeRef]>,
    ) -> CoreResult<CreateRequestResponse> {
        let sonarr = self
            .sonarr
            .as_ref()
            .ok_or_else(|| CoreError::NotConfigured("Sonarr is not configured".to_string()))?;

        let tvdb_id = self
            .tmdb
            .tv_external_tvdb_id(tmdb_id)
            .await?
            .ok_or_else(|| {
                CoreError::NotFound(format!(
                    "Could not resolve TVDB ID for TMDB TV show {tmdb_id}"
                ))
            })?;

        let existing = sonarr.list_series().await?;
        let existing_series = existing.into_iter().find(|s| s.tvdb_id == tvdb_id);

        // Episode-specific request: monitor ONLY the requested episode(s) without monitoring the whole season.
        if let Some(req_episodes) = episodes.filter(|e| !e.is_empty()) {
            let (series_id, series_title) = if let Some(series) = existing_series {
                (series.id, series.title)
            } else {
                let lookup = sonarr.lookup_by_tvdb(tvdb_id).await?.ok_or_else(|| {
                    CoreError::NotFound(format!(
                        "Sonarr lookup returned no match for tvdb:{tvdb_id}"
                    ))
                })?;
                // Validate that every requested episode's season exists in Sonarr before adding
                let needed_seasons: Vec<u32> = req_episodes
                    .iter()
                    .map(|e| e.season_number)
                    .collect::<HashSet<_>>()
                    .into_iter()
                    .collect();
                if let Some(rows) = lookup.get("seasons").and_then(|v| v.as_array()) {
                    for sn in &needed_seasons {
                        if !rows
                            .iter()
                            .any(|r| r["seasonNumber"].as_u64() == Some(u64::from(*sn)))
                        {
                            return Err(CoreError::Validation(format!(
                                "Sonarr has no season {sn} for this series. Check its season numbering."
                            )));
                        }
                    }
                }
                let roots = sonarr.list_root_folders().await?;
                let root_folder = roots
                    .first()
                    .map(|r| r.path.clone())
                    .unwrap_or_else(|| "/data/media/tv".to_string());
                let profiles = sonarr.list_quality_profiles().await?;
                let profile_id = profiles.first().map(|p| p.id).unwrap_or(1);

                // Add with NO seasons monitored (empty slice) so only our chosen episode(s) get monitored
                let added = sonarr
                    .add_series(lookup, Some(&[]), profile_id, &root_folder)
                    .await?;
                (added.id, added.title)
            };

            let all_eps = Self::wait_for_sonarr_episodes(sonarr, series_id).await;
            let requested_set: HashSet<(u32, u32)> = req_episodes
                .iter()
                .map(|e| (e.season_number, e.episode_number))
                .collect();
            let matched: Vec<&SonarrEpisode> = all_eps
                .iter()
                .filter(|e| requested_set.contains(&(e.season_number, e.episode_number)))
                .collect();
            if matched.is_empty() {
                return Err(CoreError::Validation(
                    "Requested episode was not found in Sonarr.".to_string(),
                ));
            }

            let matched_ids: Vec<u64> = matched.iter().map(|e| e.id).collect();
            // Sonarr v4 sets series.monitored=false when adding with monitor="none" and 0 monitored
            // seasons, so explicitly enable series monitoring so RSS sync and pending tracking work.
            sonarr.set_series_monitored(series_id, true).await?;
            sonarr.set_episodes_monitored(&matched_ids, true).await?;

            let now = now_unix_secs();
            let searchable_ids: Vec<u64> = matched
                .iter()
                .filter(|e| !e.has_file && (e.air_date_utc.is_none() || episode_has_aired(e, now)))
                .map(|e| e.id)
                .collect();
            if !searchable_ids.is_empty() {
                let _ = sonarr.trigger_episode_search(&searchable_ids).await?;
            }

            let label = if req_episodes.len() == 1 {
                let e = req_episodes[0];
                format!("S{}E{}", e.season_number, e.episode_number)
            } else {
                format!("{} episode(s)", req_episodes.len())
            };
            return Ok(CreateRequestResponse {
                request_id: format!("tv:{tmdb_id}"),
                media_type: MediaType::Tv,
                tmdb_id,
                title: Some(series_title.clone()),
                status: "requested".to_string(),
                message: format!("Requested {label} of '{series_title}' in Sonarr"),
            });
        }

        // Season-level or whole-series request
        if let Some(series) = existing_series {
            let target_seasons: Vec<u32> = match seasons {
                Some(list) if !list.is_empty() => list.to_vec(),
                _ => series
                    .seasons
                    .iter()
                    .filter(|s| s.season_number > 0)
                    .map(|s| s.season_number)
                    .collect(),
            };
            sonarr.monitor_seasons(series.id, &target_seasons).await?;
            self.smart_search_series(sonarr, series.id, Some(&target_seasons))
                .await?;
            return Ok(CreateRequestResponse {
                request_id: format!("tv:{tmdb_id}"),
                media_type: MediaType::Tv,
                tmdb_id,
                title: Some(series.title.clone()),
                status: "requested".to_string(),
                message: format!(
                    "Monitoring {} season(s) of '{}' in Sonarr",
                    target_seasons.len(),
                    series.title
                ),
            });
        }

        let lookup = sonarr.lookup_by_tvdb(tvdb_id).await?.ok_or_else(|| {
            CoreError::NotFound(format!(
                "Sonarr lookup returned no match for tvdb:{tvdb_id}"
            ))
        })?;
        let roots = sonarr.list_root_folders().await?;
        let root_folder = roots
            .first()
            .map(|r| r.path.clone())
            .unwrap_or_else(|| "/data/media/tv".to_string());
        let profiles = sonarr.list_quality_profiles().await?;
        let profile_id = profiles.first().map(|p| p.id).unwrap_or(1);

        let added = sonarr
            .add_series(lookup, seasons, profile_id, &root_folder)
            .await?;

        // Wait for Sonarr's post-add RefreshSeries to finish populating episodes.
        // In Sonarr v4, addOptions.monitor="none" (used for scoped season requests so
        // unwanted seasons aren't auto-monitored) resets series/season/episode monitored
        // flags to false during RefreshSeries, so explicitly apply the requested season
        // monitoring once refresh completes.
        let _ = Self::wait_for_sonarr_episodes(sonarr, added.id).await;
        if let Some(req_seasons) = seasons.filter(|s| !s.is_empty()) {
            sonarr.monitor_seasons(added.id, req_seasons).await?;
        }
        self.smart_search_series(sonarr, added.id, seasons).await?;

        Ok(CreateRequestResponse {
            request_id: format!("tv:{tmdb_id}"),
            media_type: MediaType::Tv,
            tmdb_id,
            title: Some(added.title.clone()),
            status: "requested".to_string(),
            message: format!("Requested '{}' in Sonarr", added.title),
        })
    }

    /// Cancels an active download or pending request cleanly:
    /// - `radarr:<queue_id>` -> `DELETE /api/v3/queue/{id}?removeFromClient=true`
    /// - `sonarr:<queue_id>` -> `DELETE /api/v3/queue/{id}?removeFromClient=true`
    /// - `movie:<tmdb_id>` -> drains matching Radarr queue items & removes movie if no file exists yet
    /// - `tv:<tmdb_id>` -> drains matching Sonarr queue items & removes series if no episode files exist yet
    /// - `tv-season:<tmdb_id>:<season_number>` -> cancels search, queue items & monitoring for one season only
    pub async fn cancel_request(&self, request_id: &str) -> CoreResult<CancelRequestResponse> {
        if request_id.starts_with("pending-") {
            self.cancel_pending(request_id).await?;
            return Ok(CancelRequestResponse {
                request_id: request_id.into(),
                cancelled: true,
                message: "Request cancelled".into(),
            });
        }
        if let Some(rest) = request_id.strip_prefix("tv-season:") {
            return self.cancel_tv_season(request_id, rest).await;
        }
        let (kind, raw_id) = request_id.split_once(':').ok_or_else(|| {
            CoreError::Validation(format!(
                "Invalid request id '{request_id}' (expected radarr:<id>, sonarr:<id>, movie:<tmdb_id>, tv:<tmdb_id>, or tv-season:<tmdb_id>:<season>)"
            ))
        })?;
        let numeric_id: u64 = raw_id
            .parse()
            .map_err(|_| CoreError::Validation(format!("Non-numeric request id '{raw_id}'")))?;

        match kind {
            "radarr" => {
                let radarr = self.radarr.as_ref().ok_or_else(|| {
                    CoreError::NotConfigured("Radarr is not configured".to_string())
                })?;
                let queue = radarr.get_queue().await?;
                let maybe_movie_id = queue
                    .iter()
                    .find(|q| q.id == numeric_id)
                    .ok_or_else(|| CoreError::NotFound("Download is no longer in Radarr".into()))?
                    .movie_id;

                radarr.delete_queue_item(numeric_id, true).await?;
                // A cancelled replacement disappears from the queue while the
                // original is still playable. It must not emit media.ready.
                self.tracker.lock().await.active_ids.remove(request_id);

                // If movie has no file on disk yet, remove empty Radarr shell so card flips back to Request
                if let Some(mid) = maybe_movie_id {
                    if radarr
                        .list_movies()
                        .await?
                        .iter()
                        .any(|m| m.id == mid && !m.has_file)
                    {
                        radarr.delete_movie(mid, false).await?;
                    }
                }
                Ok(CancelRequestResponse {
                    request_id: request_id.to_string(),
                    cancelled: true,
                    message: "Cancelled Radarr download and removed from client".to_string(),
                })
            }
            "sonarr" => {
                let sonarr = self.sonarr.as_ref().ok_or_else(|| {
                    CoreError::NotConfigured("Sonarr is not configured".to_string())
                })?;
                let queue = sonarr.get_queue().await?;
                let target_dl = queue
                    .iter()
                    .find(|q| q.id == numeric_id)
                    .ok_or_else(|| CoreError::NotFound("Download is no longer in Sonarr".into()))?
                    .download_id
                    .as_deref()
                    .map(str::to_ascii_lowercase);
                let ids: Vec<u64> = if let Some(dl_hash) = target_dl {
                    let matched: Vec<u64> = queue
                        .iter()
                        .filter(|q| {
                            q.download_id
                                .as_deref()
                                .is_some_and(|d| d.eq_ignore_ascii_case(&dl_hash))
                        })
                        .map(|q| q.id)
                        .collect();
                    if matched.is_empty() {
                        vec![numeric_id]
                    } else {
                        matched
                    }
                } else {
                    vec![numeric_id]
                };
                sonarr.delete_queue_items_bulk(&ids, true, false).await?;
                self.forget_transfers("sonarr", &ids).await;
                Ok(CancelRequestResponse {
                    request_id: request_id.to_string(),
                    cancelled: true,
                    message: "Cancelled Sonarr download and removed from client".to_string(),
                })
            }
            "movie" => {
                let radarr = self.radarr.as_ref().ok_or_else(|| {
                    CoreError::NotConfigured("Radarr is not configured".to_string())
                })?;
                let movies = radarr.list_movies().await?;
                let matched_movie = movies.into_iter().find(|m| m.tmdb_id == numeric_id);
                if let Some(m) = &matched_movie {
                    let cmds = radarr.active_commands().await.unwrap_or_default();
                    for cmd in cmds {
                        if cmd.name.ends_with("Search") && cmd.target_ids.contains(&m.id) {
                            let _ = radarr.cancel_command(cmd.id).await;
                        }
                    }
                }
                let queue = radarr.get_queue().await?;
                let matching_ids: Vec<u64> = queue
                    .iter()
                    .filter(|q| q.tmdb_id == Some(numeric_id))
                    .map(|q| q.id)
                    .collect();
                if !matching_ids.is_empty() {
                    radarr
                        .delete_queue_items_bulk(&matching_ids, true, false)
                        .await?;
                    self.forget_transfers("radarr", &matching_ids).await;
                }
                if let Some(m) = matched_movie {
                    if !m.has_file {
                        radarr.delete_movie(m.id, false).await?;
                    }
                }
                Ok(CancelRequestResponse {
                    request_id: request_id.to_string(),
                    cancelled: true,
                    message: "Cancelled movie request".to_string(),
                })
            }
            "tv" => {
                let sonarr = self.sonarr.as_ref().ok_or_else(|| {
                    CoreError::NotConfigured("Sonarr is not configured".to_string())
                })?;
                let tvdb = self
                    .tmdb
                    .tv_external_tvdb_id(numeric_id)
                    .await
                    .ok()
                    .flatten();
                let series_list = sonarr.list_series().await?;
                let matched_series = series_list.into_iter().find(|s| {
                    s.tmdb_id == Some(numeric_id) || tvdb.is_some_and(|tid| s.tvdb_id == tid)
                });
                let resolved_tvdb = tvdb.or_else(|| matched_series.as_ref().map(|s| s.tvdb_id));
                let series_id = matched_series.as_ref().map(|s| s.id);
                let series_title = matched_series.as_ref().map(|s| s.title.clone());

                let qbit_hashes_before: HashSet<String> = match &self.qbit {
                    Some(qbit) => qbit
                        .list_torrents()
                        .await
                        .unwrap_or_default()
                        .into_iter()
                        .map(|t| t.hash.to_ascii_lowercase())
                        .collect(),
                    None => HashSet::new(),
                };

                // 1. Cancel any queued/running Sonarr search commands for this series first so
                // an in-flight EpisodeSearch/SeasonSearch doesn't grab more episodes mid-cancel.
                let mut started_search_cmd_ids: Vec<u64> = Vec::new();
                let mut known_hashes: HashSet<String> = HashSet::new();
                if let Some(s) = &matched_series {
                    let ep_ids: HashSet<u64> = sonarr
                        .list_episodes(s.id)
                        .await
                        .unwrap_or_default()
                        .into_iter()
                        .map(|e| e.id)
                        .collect();
                    let cmds = sonarr.active_commands().await.unwrap_or_default();
                    for cmd in cmds {
                        if !cmd.name.ends_with("Search") {
                            continue;
                        }
                        let targets = cmd.target_ids.contains(&s.id)
                            || cmd.episode_ids.iter().any(|eid| ep_ids.contains(eid));
                        if targets {
                            if cmd.status.eq_ignore_ascii_case("started") && cmd.id > 0 {
                                started_search_cmd_ids.push(cmd.id);
                            }
                            let _ = sonarr.cancel_command(cmd.id).await;
                        }
                    }

                    // Sonarr records grabbed downloadIds in history synchronously, even before
                    // its 60s download-client poll adds them to /api/v3/queue.
                    for h in sonarr
                        .recent_grab_download_ids(s.id, None, now_unix_secs() - 1800)
                        .await
                        .unwrap_or_default()
                    {
                        known_hashes.insert(h);
                    }
                }

                // 2. Bulk-delete all matching queue entries in Sonarr + download client.
                let queue = sonarr.get_queue().await?;
                let mut matching_ids: Vec<u64> = Vec::new();
                for q in &queue {
                    let matches = (resolved_tvdb.is_some() && q.tvdb_id == resolved_tvdb)
                        || (series_id.is_some() && q.series_id == series_id)
                        || q.tmdb_id == Some(numeric_id);
                    if matches {
                        matching_ids.push(q.id);
                        if let Some(dl_id) = q.download_id.as_deref() {
                            if !dl_id.trim().is_empty() {
                                known_hashes.insert(dl_id.trim().to_ascii_lowercase());
                            }
                        }
                    }
                }
                if !matching_ids.is_empty() {
                    sonarr
                        .delete_queue_items_bulk(&matching_ids, true, false)
                        .await?;
                    self.forget_transfers("sonarr", &matching_ids).await;
                }

                // 3. Delete empty series (which also aborts any in-flight EpisodeSearch loop)
                // or unmonitor pending seasons/episodes while keeping downloaded files.
                if let Some(s) = matched_series {
                    let has_files = s.seasons.iter().any(|ss| ss.episode_file_count > 0);
                    if !has_files {
                        sonarr.delete_series(s.id, false).await?;
                    } else {
                        let pending_seasons: Vec<u32> = s
                            .seasons
                            .iter()
                            .filter(|ss| {
                                ss.season_number > 0
                                    && ss.monitored
                                    && (ss.episode_file_count == 0
                                        || ss.episode_file_count < ss.episode_count)
                            })
                            .map(|ss| ss.season_number)
                            .collect();
                        if !pending_seasons.is_empty() {
                            sonarr.unmonitor_seasons(s.id, &pending_seasons).await?;
                        }
                        {
                            let eps = sonarr.list_episodes(s.id).await?;
                            let pending_ep_ids: Vec<u64> = eps
                                .into_iter()
                                .filter(|e| e.monitored && !e.has_file)
                                .map(|e| e.id)
                                .collect();
                            if !pending_ep_ids.is_empty() {
                                sonarr
                                    .set_episodes_monitored(&pending_ep_ids, false)
                                    .await?;
                            }
                        }
                        sonarr.set_series_monitored(s.id, false).await?;
                    }
                }

                // 4. Purge any incomplete qBittorrent torrents already grabbed for this series
                // (including grabs recorded in Sonarr history before /api/v3/queue updated).
                // Never touches completed/seeding torrents (progress >= 1.0).
                if let Some(qbit) = &self.qbit {
                    if let Ok(torrents) = qbit.list_torrents().await {
                        let stale_hashes: Vec<String> = torrents
                            .into_iter()
                            .filter(|t| {
                                t.progress < 1.0
                                    && known_hashes.contains(&t.hash.to_ascii_lowercase())
                            })
                            .map(|t| t.hash)
                            .collect();
                        if !stale_hashes.is_empty() {
                            let _ = qbit.delete_torrents(&stale_hashes, true).await;
                        }
                    }
                }

                // 5. Sonarr's DELETE /api/v3/command/{id} only cancels queued commands; an
                // already-started EpisodeSearch/SeasonSearch finishes its current Prowlarr
                // roundtrip (often 5-15s) before unwinding and may push one last torrent to
                // qBittorrent after cancel_request returns. Spawn a background reaper that
                // watches those commands until they finish and purges any stray late grab
                // without ever touching a newly re-requested season's grabs or seeding files.
                if !started_search_cmd_ids.is_empty() {
                    let sonarr_bg = Arc::clone(sonarr);
                    let qbit_bg = self.qbit.clone();
                    let cancel_started = now_unix_secs();
                    let old_series_id = series_id;
                    let title_bg = series_title;
                    let known_bg = known_hashes;
                    let before_bg = qbit_hashes_before;
                    tokio::spawn(async move {
                        Self::reap_late_tv_search_grabs(
                            sonarr_bg,
                            qbit_bg,
                            started_search_cmd_ids,
                            old_series_id,
                            resolved_tvdb,
                            numeric_id,
                            title_bg,
                            known_bg,
                            before_bg,
                            cancel_started,
                            Duration::from_millis(500),
                            120,
                        )
                        .await;
                    });
                }

                Ok(CancelRequestResponse {
                    request_id: request_id.to_string(),
                    cancelled: true,
                    message: "Cancelled TV request".to_string(),
                })
            }
            _ => Err(CoreError::Validation(format!(
                "Unsupported request prefix '{kind}'"
            ))),
        }
    }

    async fn cancel_tv_season(
        &self,
        request_id: &str,
        rest: &str,
    ) -> CoreResult<CancelRequestResponse> {
        let (tmdb_str, season_str) = rest.split_once(':').ok_or_else(|| {
            CoreError::Validation(format!(
                "Invalid season request id '{request_id}' (expected tv-season:<tmdb_id>:<season>)"
            ))
        })?;
        let tmdb_id: u64 = tmdb_str.parse().map_err(|_| {
            CoreError::Validation(format!("Non-numeric TMDB id '{tmdb_str}'"))
        })?;
        let season_number: u32 = season_str.parse().map_err(|_| {
            CoreError::Validation(format!("Non-numeric season number '{season_str}'"))
        })?;
        let sonarr = self.sonarr.as_ref().ok_or_else(|| {
            CoreError::NotConfigured("Sonarr is not configured".to_string())
        })?;
        let tvdb = self.tmdb.tv_external_tvdb_id(tmdb_id).await.ok().flatten();
        let matched_series = sonarr.list_series().await?.into_iter().find(|s| {
            s.tmdb_id == Some(tmdb_id) || tvdb.is_some_and(|tid| s.tvdb_id == tid)
        });
        let Some(series) = matched_series else {
            return Ok(CancelRequestResponse {
                request_id: request_id.to_string(),
                cancelled: true,
                message: format!("Cancelled Season {season_number} request"),
            });
        };

        let resolved_tvdb = tvdb.or(Some(series.tvdb_id));
        let all_episodes = sonarr.list_episodes(series.id).await.unwrap_or_default();
        let season_all_ep_ids: HashSet<u64> = all_episodes
            .iter()
            .filter(|e| e.season_number == season_number)
            .map(|e| e.id)
            .collect();

        // 1. Cancel queued/running Sonarr searches scoped to this season.
        let mut started_search_cmd_ids: Vec<u64> = Vec::new();
        for cmd in sonarr.active_commands().await.unwrap_or_default() {
            if !cmd.name.ends_with("Search") {
                continue;
            }
            let targets_season = (cmd.target_ids.contains(&series.id)
                && cmd.season_number == Some(season_number))
                || cmd
                    .episode_ids
                    .iter()
                    .any(|eid| season_all_ep_ids.contains(eid));
            if targets_season {
                if cmd.status.eq_ignore_ascii_case("started") && cmd.id > 0 {
                    started_search_cmd_ids.push(cmd.id);
                }
                let _ = sonarr.cancel_command(cmd.id).await;
            }
        }

        // 2. Delete queue entries for episodes in this season without touching other seasons.
        let queue = sonarr.get_queue().await.unwrap_or_default();
        let mut season_queue_ids: Vec<u64> = Vec::new();
        let mut known_hashes: HashSet<String> = HashSet::new();
        let mut other_queue_hashes: HashSet<String> = HashSet::new();
        for q in &queue {
            let same_series = (resolved_tvdb.is_some() && q.tvdb_id == resolved_tvdb)
                || q.series_id == Some(series.id)
                || q.tmdb_id == Some(tmdb_id);
            if !same_series {
                continue;
            }
            let in_season = q
                .episode_id
                .is_some_and(|eid| season_all_ep_ids.contains(&eid));
            let dl_hash = q
                .download_id
                .as_deref()
                .map(|s| s.trim().to_ascii_lowercase())
                .filter(|s| !s.is_empty());
            if in_season {
                season_queue_ids.push(q.id);
                if let Some(h) = dl_hash {
                    known_hashes.insert(h);
                }
            } else if let Some(h) = dl_hash {
                other_queue_hashes.insert(h);
            }
        }
        for h in sonarr
            .recent_grab_download_ids(series.id, Some(season_number), now_unix_secs() - 1800)
            .await
            .unwrap_or_default()
        {
            known_hashes.insert(h);
        }
        known_hashes.retain(|h| !other_queue_hashes.contains(h));

        if !season_queue_ids.is_empty() {
            sonarr
                .delete_queue_items_bulk(&season_queue_ids, true, false)
                .await?;
            self.forget_transfers("sonarr", &season_queue_ids).await;
        }

        // 3. Unmonitor missing episodes and the season itself, then keep/unmonitor/delete series.
        let season_pending_ep_ids: Vec<u64> = all_episodes
            .iter()
            .filter(|e| e.season_number == season_number && e.monitored && !e.has_file)
            .map(|e| e.id)
            .collect();
        if !season_pending_ep_ids.is_empty() {
            sonarr
                .set_episodes_monitored(&season_pending_ep_ids, false)
                .await?;
        }
        if series
            .seasons
            .iter()
            .any(|ss| ss.season_number == season_number && ss.monitored)
        {
            sonarr.unmonitor_seasons(series.id, &[season_number]).await?;
        }

        let other_monitored_season = series.seasons.iter().any(|ss| {
            ss.season_number > 0
                && ss.season_number != season_number
                && ss.monitored
                && (ss.episode_file_count == 0 || ss.episode_file_count < ss.episode_count)
        });
        let other_monitored_episode = all_episodes
            .iter()
            .any(|e| e.season_number != season_number && e.monitored && !e.has_file);
        let other_queued = queue.iter().any(|q| {
            let same_series = (resolved_tvdb.is_some() && q.tvdb_id == resolved_tvdb)
                || q.series_id == Some(series.id)
                || q.tmdb_id == Some(tmdb_id);
            same_series && !season_queue_ids.contains(&q.id)
        });
        let has_files = series.seasons.iter().any(|ss| ss.episode_file_count > 0)
            || all_episodes.iter().any(|e| e.has_file);

        if other_monitored_season || other_monitored_episode || other_queued {
            sonarr.set_series_monitored(series.id, true).await?;
        } else if !has_files {
            sonarr.delete_series(series.id, false).await?;
        } else {
            sonarr.set_series_monitored(series.id, false).await?;
        }

        // 4. Purge any incomplete qBittorrent torrents grabbed strictly for this season.
        if let Some(qbit) = &self.qbit {
            if !known_hashes.is_empty() {
                if let Ok(torrents) = qbit.list_torrents().await {
                    let stale_hashes: Vec<String> = torrents
                        .into_iter()
                        .filter(|t| {
                            t.progress < 1.0
                                && known_hashes.contains(&t.hash.to_ascii_lowercase())
                        })
                        .map(|t| t.hash)
                        .collect();
                    if !stale_hashes.is_empty() {
                        let _ = qbit.delete_torrents(&stale_hashes, true).await;
                    }
                }
            }
        }

        // 5. Reap any late grab pushed by an already-started search for this season only.
        if !started_search_cmd_ids.is_empty() {
            let sonarr_bg = Arc::clone(sonarr);
            let qbit_bg = self.qbit.clone();
            let cancel_started = now_unix_secs();
            let series_id = series.id;
            tokio::spawn(async move {
                Self::reap_late_tv_season_search_grabs(
                    sonarr_bg,
                    qbit_bg,
                    started_search_cmd_ids,
                    series_id,
                    season_number,
                    season_all_ep_ids,
                    cancel_started,
                    Duration::from_millis(500),
                    120,
                )
                .await;
            });
        }

        Ok(CancelRequestResponse {
            request_id: request_id.to_string(),
            cancelled: true,
            message: format!("Cancelled Season {season_number} request"),
        })
    }

    #[allow(clippy::too_many_arguments)]
    async fn reap_late_tv_season_search_grabs(
        sonarr: Arc<dyn SonarrClient>,
        qbit: Option<Arc<dyn QbitClient>>,
        started_cmd_ids: Vec<u64>,
        series_id: u64,
        season_number: u32,
        season_ep_ids: HashSet<u64>,
        cancel_started: i64,
        poll_interval: Duration,
        max_polls: usize,
    ) {
        for _ in 0..max_polls {
            tokio::time::sleep(poll_interval).await;
            let mut any_running = false;
            for &cid in &started_cmd_ids {
                if let Ok(Some(st)) = sonarr.command_status(cid).await {
                    if matches!(st.to_ascii_lowercase().as_str(), "queued" | "started") {
                        any_running = true;
                    }
                }
            }
            if !any_running {
                break;
            }
        }

        for settle in [poll_interval, poll_interval.saturating_mul(2)] {
            tokio::time::sleep(settle).await;

            // Abort cleanup if the user already re-requested this season.
            if let Ok(series_list) = sonarr.list_series().await {
                if let Some(cur) = series_list.into_iter().find(|s| s.id == series_id) {
                    if cur
                        .seasons
                        .iter()
                        .any(|ss| ss.season_number == season_number && ss.monitored)
                    {
                        return;
                    }
                }
            }

            let mut stale_hashes: HashSet<String> = sonarr
                .recent_grab_download_ids(series_id, Some(season_number), cancel_started - 5)
                .await
                .unwrap_or_default()
                .into_iter()
                .collect();

            let late_queue = sonarr.get_queue().await.unwrap_or_default();
            let mut late_queue_ids: Vec<u64> = Vec::new();
            let mut other_hashes: HashSet<String> = HashSet::new();
            for q in &late_queue {
                let dl_hash = q
                    .download_id
                    .as_deref()
                    .map(|s| s.trim().to_ascii_lowercase())
                    .filter(|s| !s.is_empty());
                if q.series_id == Some(series_id)
                    && q.episode_id
                        .is_some_and(|eid| season_ep_ids.contains(&eid))
                {
                    late_queue_ids.push(q.id);
                    if let Some(h) = dl_hash {
                        stale_hashes.insert(h);
                    }
                } else if let Some(h) = dl_hash {
                    other_hashes.insert(h);
                }
            }
            stale_hashes.retain(|h| !other_hashes.contains(h));

            if !late_queue_ids.is_empty() {
                let _ = sonarr
                    .delete_queue_items_bulk(&late_queue_ids, true, false)
                    .await;
            }
            if !stale_hashes.is_empty() {
                if let Some(qbit_client) = &qbit {
                    if let Ok(torrents) = qbit_client.list_torrents().await {
                        let to_delete: Vec<String> = torrents
                            .into_iter()
                            .filter(|t| {
                                t.progress < 1.0
                                    && stale_hashes.contains(&t.hash.to_ascii_lowercase())
                            })
                            .map(|t| t.hash)
                            .collect();
                        if !to_delete.is_empty() {
                            let _ = qbit_client.delete_torrents(&to_delete, true).await;
                        }
                    }
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    async fn reap_late_tv_search_grabs(
        sonarr: Arc<dyn SonarrClient>,
        qbit: Option<Arc<dyn QbitClient>>,
        started_cmd_ids: Vec<u64>,
        old_series_id: Option<u64>,
        resolved_tvdb: Option<u64>,
        tmdb_id: u64,
        series_title: Option<String>,
        mut known_hashes: HashSet<String>,
        qbit_hashes_before: HashSet<String>,
        cancel_started: i64,
        poll_interval: Duration,
        max_polls: usize,
    ) {
        // Wait for every started search command to exit "started"/"queued".
        for _ in 0..max_polls {
            tokio::time::sleep(poll_interval).await;
            let mut any_running = false;
            for &cid in &started_cmd_ids {
                if let Ok(Some(st)) = sonarr.command_status(cid).await {
                    if matches!(st.to_ascii_lowercase().as_str(), "queued" | "started") {
                        any_running = true;
                    }
                }
            }
            if !any_running {
                break;
            }
        }

        // Run two short cleanup passes so qBittorrent has time to register any final magnet/torrent.
        for settle in [poll_interval, poll_interval.saturating_mul(2)] {
            tokio::time::sleep(settle).await;

            // Preserve anything legitimately grabbed by a *new* request the user may have
            // already started for this show while the old search was still unwinding.
            let mut keep_hashes: HashSet<String> = HashSet::new();
            let current_series = sonarr.list_series().await.unwrap_or_default();
            if let Some(cur) = current_series.into_iter().find(|s| {
                s.tmdb_id == Some(tmdb_id) || resolved_tvdb.is_some_and(|tid| s.tvdb_id == tid)
            }) {
                let grabs = sonarr
                    .recent_grab_download_ids(cur.id, None, cancel_started - 5)
                    .await
                    .unwrap_or_default();
                if Some(cur.id) != old_series_id {
                    keep_hashes.extend(grabs);
                } else if !cur.monitored {
                    // Old series was kept (it had existing files) and unmonitored: any late grab
                    // recorded on it after cancel started is stale and must be purged.
                    known_hashes.extend(grabs);
                }
            }

            let mut stale_hashes: HashSet<String> = HashSet::new();
            if let Some(qbit_client) = &qbit {
                if let Ok(torrents) = qbit_client.list_torrents().await {
                    for t in torrents {
                        if t.progress >= 1.0 {
                            continue;
                        }
                        let hash = t.hash.to_ascii_lowercase();
                        if keep_hashes.contains(&hash) {
                            continue;
                        }
                        let matched_known = known_hashes.contains(&hash);
                        let matched_late_new = !qbit_hashes_before.contains(&hash)
                            && series_title
                                .as_deref()
                                .is_some_and(|title| torrent_name_matches_title(&t.name, title));
                        if matched_known || matched_late_new {
                            stale_hashes.insert(hash);
                        }
                    }
                }
            }

            // Also remove matching queue rows in Sonarr so the queue stays clean immediately.
            let late_queue = sonarr.get_queue().await.unwrap_or_default();
            let mut late_queue_ids: Vec<u64> = Vec::new();
            for q in &late_queue {
                let dl_hash = q
                    .download_id
                    .as_deref()
                    .map(|s| s.trim().to_ascii_lowercase())
                    .filter(|s| !s.is_empty());
                if let Some(ref h) = dl_hash {
                    if keep_hashes.contains(h) {
                        continue;
                    }
                }
                let matches = dl_hash
                    .as_ref()
                    .is_some_and(|h| stale_hashes.contains(h) || known_hashes.contains(h))
                    || (old_series_id.is_some() && q.series_id == old_series_id);
                if matches {
                    late_queue_ids.push(q.id);
                    if let Some(h) = dl_hash {
                        stale_hashes.insert(h);
                    }
                }
            }

            if !late_queue_ids.is_empty() {
                let _ = sonarr
                    .delete_queue_items_bulk(&late_queue_ids, true, false)
                    .await;
            }
            if !stale_hashes.is_empty() {
                if let Some(qbit_client) = &qbit {
                    let list: Vec<String> = stale_hashes.iter().cloned().collect();
                    info!(
                        "Reaped {} late torrent(s) from cancelled Sonarr search for '{}'",
                        list.len(),
                        series_title.as_deref().unwrap_or("unknown")
                    );
                    let _ = qbit_client.delete_torrents(&list, true).await;
                }
            }
        }
    }

    /// Look up the library entry before touching transfers. A queue item alone
    /// is never proof that a title was deleted.
    pub async fn delete_library_item(
        &self,
        media_type: MediaType,
        tmdb_id: u64,
        jf_token: Option<&str>,
    ) -> CoreResult<DeleteLibraryResponse> {
        if tmdb_id == 0 {
            return Err(CoreError::Validation("A valid TMDB ID is required".into()));
        }
        let jf_items = match (jf_token, media_type) {
            (Some(token), MediaType::Movie) => self.jellyfin.list_movies(token).await?,
            (Some(token), MediaType::Tv) => self.jellyfin.list_series(token).await?,
            (None, _) => Vec::new(),
        };
        let mut item = jf_items.iter().find(|i| i.tmdb_id == Some(tmdb_id));
        let mut label = None;
        let missing =
            || CoreError::NotFound(format!("Title {tmdb_id} was not found in the library"));

        match media_type {
            MediaType::Movie => {
                if let Some(radarr) = &self.radarr {
                    let movies = radarr.list_movies().await?;
                    let movie = movies.iter().find(|m| m.tmdb_id == tmdb_id);
                    if item.is_none() && !movie.is_some_and(|m| m.has_file) {
                        return Err(missing());
                    }
                    let queue = radarr.get_queue().await?;
                    let ids: Vec<_> = queue
                        .iter()
                        .filter(|q| {
                            q.tmdb_id == Some(tmdb_id)
                                || (q.tmdb_id.is_none()
                                    && movie.is_some_and(|m| q.movie_id == Some(m.id)))
                        })
                        .map(|q| q.id)
                        .collect();
                    if !ids.is_empty() {
                        radarr.delete_queue_items_bulk(&ids, true, false).await?;
                        self.forget_transfers("radarr", &ids).await;
                    }
                    if let Some(m) = movie {
                        radarr.delete_movie(m.id, true).await?;
                        label = Some(m.title.clone());
                    }
                }
            }
            MediaType::Tv => {
                let series = match &self.sonarr {
                    Some(sonarr) => sonarr.list_series().await?,
                    None => Vec::new(),
                };
                // Prefer local identifiers so a metadata outage cannot turn
                // a managed deletion into a Jellyfin-only deletion.
                let direct = series.iter().find(|s| s.tmdb_id == Some(tmdb_id));
                let local_id = direct
                    .map(|s| s.tvdb_id)
                    .or_else(|| item.and_then(|i| i.tvdb_id))
                    .filter(|&id| id > 0);
                let tvdb = if local_id.is_some() || (item.is_some() && self.sonarr.is_none()) {
                    local_id
                } else {
                    self.tmdb
                        .tv_external_tvdb_id(tmdb_id)
                        .await?
                        .filter(|&id| id > 0)
                };
                if item.is_none() {
                    item = jf_items
                        .iter()
                        .find(|i| i.tmdb_id.is_none() && tvdb.is_some() && i.tvdb_id == tvdb);
                }
                if let Some(sonarr) = &self.sonarr {
                    let managed = direct.or_else(|| {
                        series
                            .iter()
                            .find(|s| s.tmdb_id.is_none() && Some(s.tvdb_id) == tvdb)
                    });
                    if managed.is_none()
                        && tvdb.is_none()
                        && series.iter().any(|s| s.tmdb_id.is_none())
                    {
                        return Err(CoreError::Conflict(
                            "Could not identify the series in Sonarr. No files were removed."
                                .into(),
                        ));
                    }
                    if item.is_none()
                        && !managed.is_some_and(|s| {
                            s.seasons.iter().any(|season| season.episode_file_count > 0)
                        })
                    {
                        return Err(missing());
                    }
                    let queue = sonarr.get_queue().await?;
                    let ids: Vec<_> = queue
                        .iter()
                        .filter(|q| {
                            q.tmdb_id == Some(tmdb_id)
                                || (q.tmdb_id.is_none()
                                    && ((tvdb.is_some() && q.tvdb_id == tvdb)
                                        || managed.is_some_and(|s| q.series_id == Some(s.id))))
                        })
                        .map(|q| q.id)
                        .collect();
                    if !ids.is_empty() {
                        sonarr.delete_queue_items_bulk(&ids, true, false).await?;
                        self.forget_transfers("sonarr", &ids).await;
                    }
                    if let Some(s) = managed {
                        sonarr.delete_series(s.id, true).await?;
                        label = Some(s.title.clone());
                    }
                }
            }
        }

        if let Some(token) = jf_token {
            if let Some(found) = item {
                if let Err(error) = self.jellyfin.delete_item(&found.id, token).await {
                    if label.is_some() {
                        // The manager already removed the files. Still try to clear stale playback links.
                        let _ = self.jellyfin.trigger_library_refresh_safe(token).await;
                        warn!("Could not confirm Jellyfin deletion: {error}");
                        let manager = match media_type {
                            MediaType::Movie => "Radarr",
                            MediaType::Tv => "Sonarr",
                        };
                        return Err(CoreError::Upstream {
                            service: "library_update".into(),
                            message: format!("{manager} removed this title, but Jellyfin couldn't confirm removal. Check the library after the next scan."),
                        });
                    }
                    return Err(error);
                }
                label.get_or_insert_with(|| found.name.clone());
            }
            if label.is_some() {
                self.jellyfin.trigger_library_refresh_safe(token).await.map_err(|error| {
                    warn!("Could not refresh Jellyfin after deletion: {error}");
                    CoreError::Upstream {
                        service: "library_update".into(),
                        message: "Deletion was accepted, but Jellyfin couldn't refresh. The title may still appear until the next scan.".into(),
                    }
                })?;
            }
        }
        let title = label.ok_or_else(missing)?;
        self.tracker
            .lock()
            .await
            .pending_ready
            .retain(|p| !(p.media_type == media_type && p.tmdb_id == Some(tmdb_id)));
        Ok(DeleteLibraryResponse {
            media_type,
            tmdb_id,
            deleted: true,
            message: format!("Deleted '{title}' from library"),
        })
    }

    async fn forget_transfers(&self, service: &str, ids: &[u64]) {
        let mut tracker = self.tracker.lock().await;
        for id in ids {
            tracker.active_ids.remove(&format!("{service}:{id}"));
        }
    }

    pub async fn has_pending_ready(&self) -> bool {
        !self.tracker.lock().await.pending_ready.is_empty()
    }

    pub async fn take_seerr_sync_needed(&self) -> bool {
        let mut tracker = self.tracker.lock().await;
        std::mem::take(&mut tracker.seerr_sync_needed)
    }

    pub async fn list_downloads(&self) -> CoreResult<DownloadsResponse> {
        let (mut resp, _, _) = self.download_snapshot().await;
        let tracker = self.tracker.lock().await;
        append_pending_ready_items(&mut resp.downloads, &tracker.pending_ready);
        Ok(resp)
    }

    // A failed queue read is not evidence that a transfer finished.
    async fn download_snapshot(&self) -> (DownloadsResponse, bool, bool) {
        let mut items = Vec::new();
        let now = Instant::now();

        let (radarr_q, sonarr_q, qbit_torrents) = tokio::join!(
            async {
                match &self.radarr {
                    Some(r) => r.get_queue().await,
                    None => Ok(Vec::new()),
                }
            },
            async {
                match &self.sonarr {
                    Some(s) => s.get_queue().await,
                    None => Ok(Vec::new()),
                }
            },
            async {
                match &self.qbit {
                    Some(q) => q.list_torrents().await.unwrap_or_default(),
                    None => Vec::new(),
                }
            },
        );

        let radarr_ok = radarr_q.is_ok();
        let sonarr_ok = sonarr_q.is_ok();
        let radarr_q = radarr_q.unwrap_or_default();
        let sonarr_q = sonarr_q.unwrap_or_default();
        let qbit_by_hash: HashMap<String, QbitTorrentInfo> = qbit_torrents
            .into_iter()
            .map(|t| (t.hash.to_ascii_lowercase(), t))
            .collect();

        let mut tracker = self.tracker.lock().await;
        for rec in dedup_queue_by_download_id(&radarr_q) {
            let live_t = rec
                .download_id
                .as_deref()
                .and_then(|id| qbit_by_hash.get(&id.to_ascii_lowercase()));
            items.push(record_to_download_item(
                "radarr",
                MediaType::Movie,
                rec,
                live_t,
                &mut tracker.prev_bytes_left,
                now,
            ));
        }

        for rec in dedup_queue_by_download_id(&sonarr_q) {
            let live_t = rec
                .download_id
                .as_deref()
                .and_then(|id| qbit_by_hash.get(&id.to_ascii_lowercase()));
            items.push(record_to_download_item(
                "sonarr",
                MediaType::Tv,
                rec,
                live_t,
                &mut tracker.prev_bytes_left,
                now,
            ));
        }

        (DownloadsResponse { downloads: items }, radarr_ok, sonarr_ok)
    }

    pub async fn get_transfer_limits(&self) -> CoreResult<TransferLimits> {
        let qbit = self.qbit.as_ref().ok_or_else(|| {
            CoreError::NotConfigured("qBittorrent is not configured".to_string())
        })?;
        qbit.get_transfer_limits().await
    }

    pub async fn set_transfer_limits(&self, limits: TransferLimits) -> CoreResult<TransferLimits> {
        const MAX_LIMIT_BYTES_PER_SEC: u64 = i32::MAX as u64;
        if limits.download_bytes_per_sec > MAX_LIMIT_BYTES_PER_SEC
            || limits.upload_bytes_per_sec > MAX_LIMIT_BYTES_PER_SEC
        {
            return Err(CoreError::Validation(
                "Speed limit exceeds maximum supported value (17,179 Mbps)".to_string(),
            ));
        }
        let qbit = self.qbit.as_ref().ok_or_else(|| {
            CoreError::NotConfigured("qBittorrent is not configured".to_string())
        })?;
        qbit.set_transfer_limits(limits).await?;
        Ok(limits)
    }

    /// Polls active downloads once, heals zero-width tracker URLs, stalled 0% grabs,
    /// and redundant already-imported `importBlocked` queue items, publishes
    /// `download.progress`, and waits for Jellyfin's library scan to index newly
    /// imported titles before emitting `media.ready`.
    pub async fn poll_and_broadcast(&self, jf_api_key: Option<&str>) -> CoreResult<Vec<DownloadItem>> {
        let healed = self.heal_active_torrents().await;
        let (mut resp, radarr_ok, sonarr_ok) = self.download_snapshot().await;
        let current_ids: HashSet<String> =
            resp.downloads.iter().map(|d| d.request_id.clone()).collect();

        let completed: Vec<TrackedDownload> = {
            let mut tracker = self.tracker.lock().await;
            if healed {
                tracker.seerr_sync_needed = true;
            }
            let mut finished = Vec::new();
            tracker.active_ids.retain(|id, info| {
                let queue_read = match info.media_type {
                    MediaType::Movie => radarr_ok,
                    MediaType::Tv => sonarr_ok,
                };
                if !queue_read || current_ids.contains(id) {
                    true
                } else {
                    finished.push(info.clone());
                    false
                }
            });
            for d in &resp.downloads {
                if d.status.eq_ignore_ascii_case("import_blocked") {
                    tracker.active_ids.remove(&d.request_id);
                    continue;
                }
                tracker.active_ids.insert(
                    d.request_id.clone(),
                    TrackedDownload {
                        media_type: d.media_type,
                        tmdb_id: d.tmdb_id,
                        tvdb_id: d.tvdb_id,
                        title: d.title.clone(),
                        media_title: d.media_title.clone(),
                        year: d.year,
                        poster_url: d.poster_url.clone(),
                        size_bytes: d.size_bytes,
                    },
                );
            }
            finished
        };

        let mut ready_events: Vec<WsEvent> = Vec::new();

        if let Some(tok) = jf_api_key {
            if !completed.is_empty() {
                let has_movie = completed.iter().any(|c| c.media_type == MediaType::Movie);
                let has_tv = completed.iter().any(|c| c.media_type == MediaType::Tv);
                let (radarr_movies, sonarr_series, scan_before, jf_movies, jf_series) = tokio::join!(
                    async {
                        if has_movie {
                            match &self.radarr {
                                Some(r) => r.list_movies().await.unwrap_or_default(),
                                None => Vec::new(),
                            }
                        } else {
                            Vec::new()
                        }
                    },
                    async {
                        if has_tv {
                            match &self.sonarr {
                                Some(s) => s.list_series().await.unwrap_or_default(),
                                None => Vec::new(),
                            }
                        } else {
                            Vec::new()
                        }
                    },
                    async {
                        self.jellyfin
                            .library_scan_status(tok)
                            .await
                            .ok()
                            .flatten()
                    },
                    async {
                        if has_movie {
                            self.jellyfin.list_movies(tok).await.unwrap_or_default()
                        } else {
                            Vec::new()
                        }
                    },
                    async {
                        if has_tv {
                            self.jellyfin.list_series(tok).await.unwrap_or_default()
                        } else {
                            Vec::new()
                        }
                    },
                );

                let scan_start_before = scan_before.as_ref().and_then(|s| s.completed_start);
                let saw_busy_now = scan_before.as_ref().is_some_and(|s| s.busy);
                let mut added_any = false;

                for item in completed {
                    let (confirmed, already_in_jf, jf_episode_count_before) = match item.media_type
                    {
                        MediaType::Movie => {
                            let jf_found = item.tmdb_id.and_then(|tmdb| {
                                jf_movies.iter().find(|m| m.tmdb_id == Some(tmdb))
                            });
                            let arr_has_file = item.tmdb_id.is_some_and(|tmdb| {
                                radarr_movies
                                    .iter()
                                    .any(|m| m.tmdb_id == tmdb && m.has_file)
                            });
                            (arr_has_file || jf_found.is_some(), jf_found.is_some(), None)
                        }
                        MediaType::Tv => {
                            let jf_found = jf_series.iter().find(|s| {
                                (item.tvdb_id.is_some() && s.tvdb_id == item.tvdb_id)
                                    || (item.tmdb_id.is_some() && s.tmdb_id == item.tmdb_id)
                            });
                            let arr_has_file = sonarr_series.iter().any(|s| {
                                ((item.tvdb_id.is_some() && Some(s.tvdb_id) == item.tvdb_id)
                                    || (item.tmdb_id.is_some() && s.tmdb_id == item.tmdb_id))
                                    && s.seasons.iter().any(|ss| ss.episode_file_count > 0)
                            });
                            let ep_count = if let Some(series) = jf_found {
                                self.jellyfin
                                    .list_series_episodes(&series.id, None, tok)
                                    .await
                                    .ok()
                                    .map(|eps| eps.len())
                            } else {
                                None
                            };
                            (
                                arr_has_file || jf_found.is_some(),
                                jf_found.is_some(),
                                ep_count,
                            )
                        }
                    };

                    if !confirmed {
                        continue;
                    }

                    let mut tracker = self.tracker.lock().await;
                    tracker
                        .pending_ready
                        .retain(|p| !p.same_title(item.media_type, item.tmdb_id, item.tvdb_id));
                    tracker.pending_ready.push(PendingReady {
                        media_type: item.media_type,
                        tmdb_id: item.tmdb_id,
                        tvdb_id: item.tvdb_id,
                        title: item.title,
                        media_title: item.media_title,
                        year: item.year,
                        poster_url: item.poster_url,
                        size_bytes: item.size_bytes,
                        completed_at: Instant::now(),
                        scan_start_before,
                        already_in_jf,
                        jf_episode_count_before,
                        saw_scan_busy: saw_busy_now,
                        retried_refresh: false,
                    });
                    added_any = true;
                }

                if added_any {
                    let _ = self.jellyfin.trigger_library_refresh_safe(tok).await;
                }
            }

            let pending_snapshot: Vec<PendingReady> = {
                let mut tracker = self.tracker.lock().await;
                tracker
                    .pending_ready
                    .retain(|p| p.completed_at.elapsed() < PENDING_READY_TIMEOUT);
                tracker.pending_ready.clone()
            };

            if !pending_snapshot.is_empty() {
                let scan_status = self
                    .jellyfin
                    .library_scan_status(tok)
                    .await
                    .ok()
                    .flatten();

                if scan_status.as_ref().is_some_and(|s| s.busy) {
                    let mut tracker = self.tracker.lock().await;
                    for p in &mut tracker.pending_ready {
                        p.saw_scan_busy = true;
                    }
                } else {
                    let need_movies = pending_snapshot
                        .iter()
                        .any(|p| p.media_type == MediaType::Movie);
                    let need_tv = pending_snapshot
                        .iter()
                        .any(|p| p.media_type == MediaType::Tv);
                    let (jf_movies, jf_series) = tokio::join!(
                        async {
                            if need_movies {
                                self.jellyfin.list_movies(tok).await.unwrap_or_default()
                            } else {
                                Vec::new()
                            }
                        },
                        async {
                            if need_tv {
                                self.jellyfin.list_series(tok).await.unwrap_or_default()
                            } else {
                                Vec::new()
                            }
                        },
                    );

                    let current_scan_start = scan_status.as_ref().and_then(|s| s.completed_start);
                    let mut resolved_indices: Vec<usize> = Vec::new();
                    let mut retry_indices: Vec<usize> = Vec::new();

                    for (idx, entry) in pending_snapshot.iter().enumerate() {
                        let scan_done = scan_status.is_none()
                            || entry.saw_scan_busy
                            || match (current_scan_start, entry.scan_start_before) {
                                (Some(now_s), Some(prev_s)) => now_s > prev_s,
                                (Some(_), None) => true,
                                _ => false,
                            };

                        match entry.media_type {
                            MediaType::Movie => {
                                if let Some(tmdb) = entry.tmdb_id {
                                    if let Some(found) =
                                        jf_movies.iter().find(|m| m.tmdb_id == Some(tmdb))
                                    {
                                        if !entry.already_in_jf || scan_done {
                                            ready_events.push(WsEvent::MediaReady {
                                                media_type: MediaType::Movie,
                                                tmdb_id: tmdb,
                                                jellyfin_id: found.id.clone(),
                                                title: found.name.clone(),
                                            });
                                            resolved_indices.push(idx);
                                            continue;
                                        }
                                    }
                                }
                            }
                            MediaType::Tv => {
                                if let Some(found) = jf_series.iter().find(|s| {
                                    (entry.tvdb_id.is_some() && s.tvdb_id == entry.tvdb_id)
                                        || (entry.tmdb_id.is_some() && s.tmdb_id == entry.tmdb_id)
                                }) {
                                    let ready = if !entry.already_in_jf || scan_done {
                                        true
                                    } else if let Some(before) = entry.jf_episode_count_before {
                                        self.jellyfin
                                            .list_series_episodes(&found.id, None, tok)
                                            .await
                                            .ok()
                                            .is_some_and(|eps| eps.len() > before)
                                    } else {
                                        false
                                    };
                                    if ready {
                                        ready_events.push(WsEvent::MediaReady {
                                            media_type: MediaType::Tv,
                                            tmdb_id: found.tmdb_id.or(entry.tmdb_id).unwrap_or(0),
                                            jellyfin_id: found.id.clone(),
                                            title: found.name.clone(),
                                        });
                                        resolved_indices.push(idx);
                                        continue;
                                    }
                                }
                            }
                        }

                        if scan_done
                            && !entry.retried_refresh
                            && entry.completed_at.elapsed() >= Duration::from_secs(3)
                        {
                            retry_indices.push(idx);
                        }
                    }

                    if !retry_indices.is_empty() {
                        let _ = self.jellyfin.trigger_library_refresh_safe(tok).await;
                    }

                    let mut tracker = self.tracker.lock().await;
                    if !ready_events.is_empty() {
                        tracker.seerr_sync_needed = true;
                    }
                    for &idx in &retry_indices {
                        if let Some(target) = pending_snapshot.get(idx) {
                            if let Some(p) = tracker.pending_ready.iter_mut().find(|p| {
                                p.same_title(target.media_type, target.tmdb_id, target.tvdb_id)
                            }) {
                                p.retried_refresh = true;
                                p.saw_scan_busy = false;
                                p.scan_start_before = current_scan_start;
                            }
                        }
                    }
                    for &idx in &resolved_indices {
                        if let Some(target) = pending_snapshot.get(idx) {
                            tracker.pending_ready.retain(|p| {
                                !p.same_title(target.media_type, target.tmdb_id, target.tvdb_id)
                            });
                        }
                    }
                }
            }
        }

        {
            let tracker = self.tracker.lock().await;
            append_pending_ready_items(&mut resp.downloads, &tracker.pending_ready);
        }

        self.events.publish(WsEvent::DownloadProgress {
            downloads: resp.downloads.clone(),
        });

        for ev in ready_events {
            self.events.publish(ev);
        }

        Ok(resp.downloads)
    }

    async fn heal_active_torrents(&self) -> bool {
        let mut healed_any = false;

        let (radarr_q, sonarr_q) = tokio::join!(
            async {
                match &self.radarr {
                    Some(r) => r.get_queue().await.unwrap_or_default(),
                    None => Vec::new(),
                }
            },
            async {
                match &self.sonarr {
                    Some(s) => s.get_queue().await.unwrap_or_default(),
                    None => Vec::new(),
                }
            },
        );

        // 0. Clear live healed_blocked_keys for queue entries that are already gone
        {
            let live_keys: HashSet<String> = radarr_q
                .iter()
                .map(|r| format!("radarr:{}", r.id))
                .chain(sonarr_q.iter().map(|r| format!("sonarr:{}", r.id)))
                .collect();
            self.tracker
                .lock()
                .await
                .healed_blocked_keys
                .retain(|k| live_keys.contains(k));
        }

        // 1. Heal redundant already-imported `importBlocked` queue items (e.g. an older or
        //    already-imported torrent re-discovered in the active qBittorrent category after a
        //    stack restart, leaving Seerr stuck in "Processing" and Naelu stuck in "Importing"
        //    even though the movie/episode already has an equal or better file on disk).
        if let Some(radarr) = &self.radarr {
            let blocked: Vec<&ArrQueueRecord> = radarr_q
                .iter()
                .filter(|r| {
                    queue_record_is_import_blocked(r)
                        && r.status.eq_ignore_ascii_case("completed")
                        && r.sizeleft <= 0.0
                        && is_redundant_already_imported_rejection(&r.status_messages)
                })
                .collect();
            if !blocked.is_empty() {
                if let Ok(movies) = radarr.list_movies().await {
                    let mut refreshed = false;
                    for rec in blocked {
                        let has_file = movies.iter().any(|m| {
                            m.has_file
                                && (rec.movie_id == Some(m.id)
                                    || rec.tmdb_id == Some(m.tmdb_id))
                        });
                        if !has_file {
                            continue;
                        }
                        let key = format!("radarr:{}", rec.id);
                        if !self
                            .tracker
                            .lock()
                            .await
                            .healed_blocked_keys
                            .insert(key.clone())
                        {
                            continue;
                        }
                        warn!(
                            "Clearing redundant importBlocked Radarr queue item '{}' (queue id {}); movie already has an equal or better file on disk",
                            rec.title, rec.id
                        );
                        if let (Some(qbit), Some(dl_id)) = (&self.qbit, rec.download_id.as_deref())
                        {
                            let hash = dl_id.trim().to_ascii_lowercase();
                            if !hash.is_empty() {
                                let _ = qbit
                                    .ensure_category(
                                        MOVIES_IMPORTED_CATEGORY,
                                        "/data/torrents/movies",
                                    )
                                    .await;
                                let _ = qbit
                                    .set_category(&[hash], MOVIES_IMPORTED_CATEGORY)
                                    .await;
                            }
                        }
                        let _ = radarr
                            .delete_queue_item_with_options(rec.id, false, false)
                            .await;
                        self.tracker.lock().await.active_ids.remove(&key);
                        refreshed = true;
                        healed_any = true;
                    }
                    if refreshed {
                        let _ = radarr.refresh_monitored_downloads().await;
                    }
                }
            }
        }

        if let Some(sonarr) = &self.sonarr {
            let blocked: Vec<&ArrQueueRecord> = sonarr_q
                .iter()
                .filter(|r| {
                    queue_record_is_import_blocked(r)
                        && r.status.eq_ignore_ascii_case("completed")
                        && r.sizeleft <= 0.0
                        && is_redundant_already_imported_rejection(&r.status_messages)
                })
                .collect();
            if !blocked.is_empty() {
                let mut episodes_by_series: HashMap<u64, Vec<SonarrEpisode>> = HashMap::new();
                let mut series_cache: Option<Vec<crate::services::SonarrSeries>> = None;
                let mut processed_hashes: HashSet<String> = HashSet::new();
                let mut refreshed = false;

                for rec in blocked {
                    let Some(series_id) = rec.series_id else {
                        continue;
                    };
                    let dl_hash = rec
                        .download_id
                        .as_deref()
                        .map(|s| s.trim().to_ascii_lowercase())
                        .filter(|s| !s.is_empty());
                    if let Some(ref h) = dl_hash {
                        if !processed_hashes.insert(h.clone()) {
                            continue;
                        }
                    }

                    let group: Vec<&ArrQueueRecord> = if let Some(ref h) = dl_hash {
                        sonarr_q
                            .iter()
                            .filter(|q| {
                                q.download_id
                                    .as_deref()
                                    .is_some_and(|d| d.trim().eq_ignore_ascii_case(h))
                            })
                            .collect()
                    } else {
                        vec![rec]
                    };

                    if !group.iter().all(|q| {
                        queue_record_is_import_blocked(q)
                            && q.status.eq_ignore_ascii_case("completed")
                            && q.sizeleft <= 0.0
                            && is_redundant_already_imported_rejection(&q.status_messages)
                    }) {
                        continue;
                    }

                    let eps = if let Some(cached) = episodes_by_series.get(&series_id) {
                        cached
                    } else {
                        let fetched = sonarr.list_episodes(series_id).await.unwrap_or_default();
                        episodes_by_series.insert(series_id, fetched);
                        episodes_by_series.get(&series_id).unwrap()
                    };

                    let all_have_files = if group.iter().any(|q| q.episode_id.is_some()) {
                        group.iter().all(|q| {
                            q.episode_id
                                .is_some_and(|eid| eps.iter().any(|e| e.id == eid && e.has_file))
                        })
                    } else {
                        if series_cache.is_none() {
                            series_cache = Some(sonarr.list_series().await.unwrap_or_default());
                        }
                        series_cache.as_ref().is_some_and(|list| {
                            list.iter().any(|s| {
                                s.id == series_id
                                    && s.seasons.iter().any(|ss| ss.episode_file_count > 0)
                            })
                        })
                    };
                    if !all_have_files {
                        continue;
                    }

                    let ids: Vec<u64> = group.iter().map(|q| q.id).collect();
                    let any_new = {
                        let mut tracker = self.tracker.lock().await;
                        ids.iter()
                            .any(|id| tracker.healed_blocked_keys.insert(format!("sonarr:{id}")))
                    };
                    if !any_new {
                        continue;
                    }
                    warn!(
                        "Clearing redundant importBlocked Sonarr queue item(s) {:?} for '{}'; episode(s) already have an equal or better file on disk",
                        ids, rec.title
                    );
                    if let (Some(qbit), Some(h)) = (&self.qbit, dl_hash) {
                        let _ = qbit
                            .ensure_category(TV_IMPORTED_CATEGORY, "/data/torrents/tv")
                            .await;
                        let _ = qbit.set_category(&[h], TV_IMPORTED_CATEGORY).await;
                    }
                    let _ = sonarr.delete_queue_items_bulk(&ids, false, false).await;
                    self.forget_transfers("sonarr", &ids).await;
                    refreshed = true;
                    healed_any = true;
                }
                if refreshed {
                    let _ = sonarr.refresh_monitored_downloads().await;
                }
            }
        }

        let Some(qbit) = &self.qbit else {
            return healed_any;
        };
        let Ok(torrents) = qbit.list_torrents().await else {
            return healed_any;
        };
        if torrents.is_empty() {
            return healed_any;
        }

        let now_unix = now_unix_secs();
        let threshold = stalled_grab_threshold_secs();

        // 2. Repair zero-width obfuscated tracker URLs once per active torrent hash
        let hashes_to_check: Vec<String> = {
            let mut tracker = self.tracker.lock().await;
            let live_hashes: HashSet<String> =
                torrents.iter().map(|t| t.hash.to_ascii_lowercase()).collect();
            tracker.sanitized_hashes.retain(|h| live_hashes.contains(h));
            tracker.failed_over_hashes.retain(|h| live_hashes.contains(h));

            torrents
                .iter()
                .filter(|t| t.progress < 1.0)
                .map(|t| t.hash.to_ascii_lowercase())
                .filter(|h| tracker.sanitized_hashes.insert(h.clone()))
                .collect()
        };

        for hash in hashes_to_check {
            if let Ok(urls) = qbit.list_trackers(&hash).await {
                let cleaned = find_corrupted_trackers(&urls);
                if !cleaned.is_empty() {
                    info!(
                        "Sanitizing {} obfuscated tracker URL(s) on torrent {}",
                        cleaned.len(),
                        hash
                    );
                    let _ = qbit.add_trackers_and_reannounce(&hash, &cleaned).await;
                }
            }
        }

        // 3. Auto-failover 0%-progress / 0-seed stalled grabs: blocklist + trigger replacement search
        let qbit_by_hash: HashMap<String, &QbitTorrentInfo> = torrents
            .iter()
            .map(|t| (t.hash.to_ascii_lowercase(), t))
            .collect();

        if let Some(radarr) = &self.radarr {
            for rec in &radarr_q {
                let Some(dl_id) = rec.download_id.as_deref() else {
                    continue;
                };
                let hash = dl_id.to_ascii_lowercase();
                let Some(&t) = qbit_by_hash.get(&hash) else {
                    continue;
                };
                if !is_stalled_zero_grab(t, now_unix, threshold) {
                    continue;
                }
                let should_act = self.tracker.lock().await.failed_over_hashes.insert(hash);
                if !should_act {
                    continue;
                }
                warn!(
                    "Auto-failing over stalled 0% Radarr grab '{}' (queue id {}, {}s at 0 seeds); blocklisting and re-searching",
                    rec.title,
                    rec.id,
                    now_unix - t.added_on
                );
                if radarr
                    .delete_queue_item_with_options(rec.id, true, true)
                    .await
                    .is_ok()
                {
                    if let Some(movie_id) = rec.movie_id {
                        let _ = radarr.trigger_movie_search(movie_id).await;
                    }
                }
            }
        }

        if let Some(sonarr) = &self.sonarr {
            for rec in &sonarr_q {
                let Some(dl_id) = rec.download_id.as_deref() else {
                    continue;
                };
                let hash = dl_id.to_ascii_lowercase();
                let Some(&t) = qbit_by_hash.get(&hash) else {
                    continue;
                };
                if !is_stalled_zero_grab(t, now_unix, threshold) {
                    continue;
                }
                let should_act = self
                    .tracker
                    .lock()
                    .await
                    .failed_over_hashes
                    .insert(hash.clone());
                if !should_act {
                    continue;
                }
                let matching_q_ids: Vec<u64> = sonarr_q
                    .iter()
                    .filter(|q| {
                        q.download_id
                            .as_deref()
                            .is_some_and(|d| d.eq_ignore_ascii_case(&hash))
                    })
                    .map(|q| q.id)
                    .collect();
                let is_pack = matching_q_ids.len() > 1;
                warn!(
                    "Auto-failing over stalled 0% Sonarr grab '{}' (queue id {}, {}s at 0 seeds); blocklisting and re-searching",
                    rec.title,
                    rec.id,
                    now_unix - t.added_on
                );
                let ids = if matching_q_ids.is_empty() {
                    vec![rec.id]
                } else {
                    matching_q_ids
                };
                if sonarr
                    .delete_queue_items_bulk(&ids, true, true)
                    .await
                    .is_ok()
                {
                    if !is_pack {
                        if let Some(ep_id) = rec.episode_id {
                            let _ = sonarr.trigger_episode_search(&[ep_id]).await;
                            continue;
                        }
                    }
                    if let Some(series_id) = rec.series_id {
                        let _ = self.smart_search_series(sonarr, series_id, None).await;
                    }
                }
            }
        }

        healed_any
    }
}

fn append_pending_ready_items(downloads: &mut Vec<DownloadItem>, pending: &[PendingReady]) {
    for entry in pending {
        let overlaps_active = downloads.iter().any(|d| {
            d.media_type == entry.media_type
                && ((entry.tmdb_id.is_some() && d.tmdb_id == entry.tmdb_id)
                    || (entry.tvdb_id.is_some() && d.tvdb_id == entry.tvdb_id))
        });
        if !overlaps_active {
            downloads.push(entry.to_download_item());
        }
    }
}

/// Collapses multi-episode / season-pack queue rows that share the same
/// torrent `download_id` into one deterministic representative (lowest queue id)
/// so a single 10-episode season pack torrent is shown once in Active transfers.
fn dedup_queue_by_download_id(records: &[ArrQueueRecord]) -> Vec<&ArrQueueRecord> {
    let mut best_idx_by_hash: HashMap<String, usize> = HashMap::new();
    let mut result_indices: Vec<usize> = Vec::with_capacity(records.len());

    for (idx, rec) in records.iter().enumerate() {
        let Some(hash) = rec
            .download_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_ascii_lowercase)
        else {
            result_indices.push(idx);
            continue;
        };

        if let Some(&slot) = best_idx_by_hash.get(&hash) {
            let current_idx = result_indices[slot];
            if rec.id < records[current_idx].id {
                result_indices[slot] = idx;
            }
        } else {
            best_idx_by_hash.insert(hash, result_indices.len());
            result_indices.push(idx);
        }
    }

    result_indices.into_iter().map(|i| &records[i]).collect()
}

fn normalize_title_tokens(raw: &str) -> Vec<String> {
    raw.to_ascii_lowercase()
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|tok| !tok.is_empty())
        .map(ToOwned::to_owned)
        .collect()
}

fn torrent_name_matches_title(torrent_name: &str, title: &str) -> bool {
    let title_tokens = normalize_title_tokens(title);
    if title_tokens.is_empty() {
        return false;
    }
    let name_tokens = normalize_title_tokens(torrent_name);
    name_tokens.len() >= title_tokens.len()
        && name_tokens[..title_tokens.len()] == title_tokens[..]
}

pub fn map_qbit_state(state: &str) -> &'static str {
    match state {
        "downloading" | "forcedDL" | "allocating" => "downloading",
        "metaDL" | "forcedMetaDL" => "fetching metadata",
        "stalledDL" => "stalled",
        "pausedDL" | "stoppedDL" => "paused",
        "queuedDL" => "queued",
        "checkingDL" | "checkingUP" | "checkingResumeData" | "moving" => "checking",
        "uploading" | "stalledUP" | "forcedUP" | "pausedUP" | "stoppedUP" | "queuedUP" => {
            "importing"
        }
        _ => "downloading",
    }
}

fn record_to_download_item(
    service: &str,
    media_type: MediaType,
    rec: &ArrQueueRecord,
    live_qbit: Option<&QbitTorrentInfo>,
    prev_map: &mut HashMap<String, (u64, Instant)>,
    now: Instant,
) -> DownloadItem {
    let request_id = format!("{service}:{}", rec.id);
    let arr_blocked = queue_record_is_import_blocked(rec);
    let arr_importing = queue_record_is_importing(rec);

    if let (Some(t), false, false) = (live_qbit, arr_importing, arr_blocked) {
        let percent = ((t.progress.clamp(0.0, 1.0)) * 1000.0).round() / 10.0;
        let status = map_qbit_state(&t.state).to_string();
        let speed_bytes_per_sec = if t.dlspeed > 0 { Some(t.dlspeed) } else { None };
        prev_map.insert(request_id.clone(), (t.amount_left, now));

        return DownloadItem {
            request_id,
            arr_service: service.to_string(),
            arr_queue_id: rec.id,
            media_type,
            tmdb_id: rec.tmdb_id,
            tvdb_id: rec.tvdb_id,
            title: rec.title.clone(),
            media_title: rec.media_title.clone(),
            year: rec.year,
            poster_url: rec.poster_url.clone(),
            release_title: rec.title.clone(),
            status,
            percent,
            size_bytes: t.size,
            size_left_bytes: t.amount_left,
            speed_bytes_per_sec,
            eta_seconds: t.eta,
        };
    }

    let size_bytes = rec.size.max(0.0) as u64;
    let size_left_bytes = rec.sizeleft.max(0.0) as u64;

    let speed_bytes_per_sec = prev_map.get(&request_id).and_then(|&(prev_left, prev_t)| {
        let dt = now.duration_since(prev_t).as_secs_f64();
        if dt > 0.5 && prev_left > size_left_bytes {
            Some(((prev_left - size_left_bytes) as f64 / dt) as u64)
        } else {
            None
        }
    });
    prev_map.insert(request_id.clone(), (size_left_bytes, now));

    let status = if arr_blocked {
        "import_blocked".to_string()
    } else if arr_importing {
        "importing".to_string()
    } else if rec.tracked_download_state.as_deref() == Some("downloading")
        && rec.status.eq_ignore_ascii_case("queued")
    {
        "downloading".to_string()
    } else {
        rec.status.to_ascii_lowercase()
    };

    DownloadItem {
        request_id,
        arr_service: service.to_string(),
        arr_queue_id: rec.id,
        media_type,
        tmdb_id: rec.tmdb_id,
        tvdb_id: rec.tvdb_id,
        title: rec.title.clone(),
        media_title: rec.media_title.clone(),
        year: rec.year,
        poster_url: rec.poster_url.clone(),
        release_title: rec.title.clone(),
        status,
        percent: compute_percent(rec.size, rec.sizeleft),
        size_bytes,
        size_left_bytes,
        speed_bytes_per_sec,
        eta_seconds: rec.timeleft.as_deref().and_then(parse_eta_seconds),
    }
}

pub fn compute_percent(size: f64, sizeleft: f64) -> f64 {
    if size <= 0.0 {
        return 0.0;
    }
    let done = (size - sizeleft).clamp(0.0, size);
    ((done / size) * 1000.0).round() / 10.0
}

pub fn queue_record_is_import_blocked(rec: &ArrQueueRecord) -> bool {
    let state = rec
        .tracked_download_state
        .as_deref()
        .unwrap_or("")
        .to_ascii_lowercase();
    matches!(state.as_str(), "importblocked" | "importfailed")
}

pub fn is_redundant_already_imported_rejection(messages: &[String]) -> bool {
    messages.iter().any(|raw| {
        let m = raw.to_ascii_lowercase();
        m.contains("not a custom format upgrade")
            || m.contains("not an upgrade for existing")
            || m.contains("do not improve on existing")
            || m.contains("not a higher quality")
            || m.contains("same filesize as existing")
            || m.contains("already been imported")
            || m.contains("file already exists")
    })
}

pub fn queue_record_is_importing(rec: &ArrQueueRecord) -> bool {
    if queue_record_is_import_blocked(rec) {
        return false;
    }
    let state = rec
        .tracked_download_state
        .as_deref()
        .unwrap_or("")
        .to_ascii_lowercase();
    let status = rec.status.to_ascii_lowercase();
    matches!(state.as_str(), "importpending" | "importing")
        || (status == "completed" && rec.sizeleft <= 0.0)
}

/// Parses *arr `timeleft` strings like `"00:12:34"` or `"1.02:03:04"` into seconds.
pub fn parse_eta_seconds(raw: &str) -> Option<u64> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let (days, rest) = match trimmed.split_once('.') {
        Some((d, r)) if !d.contains(':') => (d.parse::<u64>().ok()?, r),
        _ => (0, trimmed),
    };
    let hms = rest.split('.').next()?;
    let parts: Vec<&str> = hms.split(':').collect();
    if parts.len() != 3 {
        return None;
    }
    let h: u64 = parts[0].parse().ok()?;
    let m: u64 = parts[1].parse().ok()?;
    let s: u64 = parts[2].parse().ok()?;
    Some(days * 86400 + h * 3600 + m * 60 + s)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::services::traits::*;
    use assemblrr_protocol::MediaSegment;
    use async_trait::async_trait;
    use std::sync::atomic::{AtomicBool, Ordering};

    struct MockTmdb;
    #[async_trait]
    impl TmdbClient for MockTmdb {
        async fn trending_movies(&self) -> CoreResult<Vec<TmdbSummary>> {
            Ok(vec![])
        }
        async fn trending_tv(&self) -> CoreResult<Vec<TmdbSummary>> {
            Ok(vec![])
        }
        async fn popular_movies(&self) -> CoreResult<Vec<TmdbSummary>> {
            Ok(vec![])
        }
        async fn popular_tv(&self) -> CoreResult<Vec<TmdbSummary>> {
            Ok(vec![])
        }
        async fn search_multi(&self, _: &str) -> CoreResult<Vec<TmdbSummary>> {
            Ok(vec![])
        }
        async fn movie_detail(&self, id: u64) -> CoreResult<TmdbMovieDetail> {
            Ok(TmdbMovieDetail {
                tmdb_id: id,
                title: "Dune".into(),
                tagline: None,
                overview: String::new(),
                year: Some(2021),
                runtime_minutes: Some(155),
                rating: Some(8.0),
                genres: vec![],
                poster_path: None,
                backdrop_path: None,
                cast: vec![],
            })
        }
        async fn tv_detail(&self, _: u64) -> CoreResult<TmdbTvDetail> {
            unreachable!()
        }
        async fn tv_season_episodes(&self, _: u64, _: u32) -> CoreResult<Vec<TmdbEpisode>> {
            Ok(vec![])
        }
        async fn tv_external_tvdb_id(&self, tmdb_id: u64) -> CoreResult<Option<u64>> {
            Ok(Some(tmdb_id + 10_000))
        }
    }

    struct MockJellyfin {
        refresh_called: AtomicBool,
    }
    #[async_trait]
    impl JellyfinClient for MockJellyfin {
        fn base_url(&self) -> &str {
            "http://127.0.0.1:8096"
        }
        async fn authenticate_by_name(&self, _: &str, _: &str) -> CoreResult<JellyfinAuthSession> {
            unreachable!()
        }
        async fn resume_items(&self, _: &str, _: &str) -> CoreResult<Vec<JellyfinLibraryItem>> {
            Ok(vec![])
        }
        async fn next_up_items(&self, _: &str, _: &str) -> CoreResult<Vec<JellyfinLibraryItem>> {
            Ok(vec![])
        }
        async fn list_movies(&self, _: &str) -> CoreResult<Vec<JellyfinLibraryItem>> {
            Ok(vec![JellyfinLibraryItem {
                genres: vec![],
                id: "jf-dune".into(),
                item_type: "Movie".into(),
                name: "Dune".into(),
                series_name: None,
                series_id: None,
                season_number: None,
                episode_number: None,
                overview: None,
                year: Some(2021),
                tmdb_id: Some(438631),
                tvdb_id: None,
                position_ticks: 0,
                runtime_ticks: 93_000_000_000,
                has_backdrop: true,
            }])
        }
        async fn list_series(&self, _: &str) -> CoreResult<Vec<JellyfinLibraryItem>> {
            Ok(vec![])
        }
        async fn list_series_episodes(
            &self,
            _: &str,
            _: Option<&str>,
            _: &str,
        ) -> CoreResult<Vec<JellyfinLibraryItem>> {
            Ok(vec![])
        }
        async fn get_item_detail(
            &self,
            _: &str,
            _: Option<&str>,
            _: &str,
        ) -> CoreResult<JellyfinItemDetail> {
            unreachable!()
        }
        async fn get_media_segments(&self, _: &str, _: &str) -> CoreResult<Vec<MediaSegment>> {
            Ok(vec![])
        }
        async fn report_playback(&self, _: &str, _: &JellyfinPlaybackReport) -> CoreResult<()> {
            Ok(())
        }
        async fn delete_item(&self, _: &str, token: &str) -> CoreResult<()> {
            if token == "deny" {
                return Err(CoreError::Unauthorized("Jellyfin refused deletion".into()));
            }
            Ok(())
        }
        async fn trigger_library_refresh_safe(&self, token: &str) -> CoreResult<bool> {
            if token == "fail-refresh" {
                return Err(CoreError::Conflict("Refresh failed".into()));
            }
            self.refresh_called.store(true, Ordering::SeqCst);
            Ok(true)
        }
    }

    #[derive(Default)]
    struct MockRadarr {
        has_file: bool,
        queue: Mutex<Vec<ArrQueueRecord>>,
        deleted_queue_ids: Mutex<Vec<(u64, bool)>>,
        deleted_movie_ids: Mutex<Vec<u64>>,
    }

    #[async_trait]
    impl RadarrClient for MockRadarr {
        async fn list_movies(&self) -> CoreResult<Vec<RadarrMovie>> {
            Ok(vec![RadarrMovie {
                id: 9,
                tmdb_id: 438631,
                title: "Dune".into(),
                year: Some(2021),
                poster_url: Some("https://image.tmdb.org/t/p/w500/dune.jpg".into()),
                monitored: true,
                has_file: self.has_file,
                status: "released".into(),
                is_available: true,
            }])
        }
        async fn get_queue(&self) -> CoreResult<Vec<ArrQueueRecord>> {
            Ok(self.queue.lock().await.clone())
        }
        async fn list_root_folders(&self) -> CoreResult<Vec<ArrRootFolder>> {
            Ok(vec![ArrRootFolder {
                id: 1,
                path: "/data/media/movies".into(),
            }])
        }
        async fn list_quality_profiles(&self) -> CoreResult<Vec<ArrQualityProfile>> {
            Ok(vec![ArrQualityProfile {
                id: 1,
                name: "4K".into(),
            }])
        }
        async fn add_movie(&self, req: &AddMovieRequest) -> CoreResult<RadarrMovie> {
            Ok(RadarrMovie {
                id: 9,
                tmdb_id: req.tmdb_id,
                title: req.title.clone(),
                year: Some(req.year).filter(|&y| y > 0),
                poster_url: None,
                monitored: true,
                has_file: false,
                status: "released".into(),
                is_available: true,
            })
        }
        async fn delete_queue_item(&self, queue_id: u64, remove_from_client: bool) -> CoreResult<()> {
            self.deleted_queue_ids
                .lock()
                .await
                .push((queue_id, remove_from_client));
            self.queue.lock().await.retain(|q| q.id != queue_id);
            Ok(())
        }
        async fn delete_movie(&self, movie_id: u64, _: bool) -> CoreResult<()> {
            self.deleted_movie_ids.lock().await.push(movie_id);
            Ok(())
        }
        async fn check_health(&self) -> CoreResult<()> {
            Ok(())
        }
        async fn get_health(&self) -> CoreResult<Vec<ArrHealthCheck>> {
            Ok(vec![])
        }
        async fn indexer_count(&self) -> CoreResult<usize> {
            Ok(2)
        }
        async fn download_client_count(&self) -> CoreResult<usize> {
            Ok(1)
        }
        async fn active_commands(&self) -> CoreResult<Vec<ArrCommand>> {
            Ok(vec![])
        }
        async fn trigger_movie_search(&self, _: u64) -> CoreResult<()> {
            Ok(())
        }
    }

    struct MockQbit {
        torrents: Vec<QbitTorrentInfo>,
        deleted_hashes: Mutex<Vec<String>>,
        limits: Mutex<TransferLimits>,
    }

    impl MockQbit {
        fn new(torrents: Vec<QbitTorrentInfo>) -> Self {
            Self {
                torrents,
                deleted_hashes: Mutex::new(vec![]),
                limits: Mutex::new(TransferLimits::default()),
            }
        }
    }

    #[async_trait]
    impl QbitClient for MockQbit {
        async fn list_torrents(&self) -> CoreResult<Vec<QbitTorrentInfo>> {
            Ok(self.torrents.clone())
        }
        async fn delete_torrents(&self, hashes: &[String], _: bool) -> CoreResult<()> {
            self.deleted_hashes
                .lock()
                .await
                .extend(hashes.iter().cloned());
            Ok(())
        }
        async fn get_transfer_limits(&self) -> CoreResult<TransferLimits> {
            Ok(*self.limits.lock().await)
        }
        async fn set_transfer_limits(&self, limits: TransferLimits) -> CoreResult<()> {
            *self.limits.lock().await = limits;
            Ok(())
        }
    }

    #[test]
    fn parses_arr_eta_and_percent() {
        assert_eq!(parse_eta_seconds("00:05:30"), Some(330));
        assert_eq!(parse_eta_seconds("1.02:00:10"), Some(86400 + 7200 + 10));
        assert!((compute_percent(2000.0, 500.0) - 75.0).abs() < 0.01);
    }

    #[tokio::test]
    async fn enriches_stale_queued_arr_record_with_live_qbit_progress() {
        let radarr = Arc::new(MockRadarr {
            has_file: false,
            queue: Mutex::new(vec![ArrQueueRecord {
                id: 99,
                download_id: Some("E9369A1989ACA7CEC91E19AC66C24D340019384C".into()),
                movie_id: Some(9),
                series_id: None,
                episode_id: None,
                tmdb_id: Some(438631),
                tvdb_id: None,
                title: "Dune.2021.2160p".into(),
                media_title: Some("Dune".into()),
                year: Some(2021),
                poster_url: Some("https://image.tmdb.org/t/p/w500/dune.jpg".into()),
                status: "queued".into(),
                tracked_download_state: Some("downloading".into()),
                tracked_download_status: None,
                status_messages: vec![],
                size: 0.0,
                sizeleft: 0.0,
                timeleft: None,
            }]),
            deleted_queue_ids: Mutex::new(vec![]),
            deleted_movie_ids: Mutex::new(vec![]),
        });
        let qbit = Arc::new(MockQbit::new(vec![QbitTorrentInfo {
            hash: "e9369a1989aca7cec91e19ac66c24d340019384c".into(),
                name: "Dune.2021.2160p".into(),
                state: "downloading".into(),
                progress: 0.125,
                size: 20_000_000_000,
                amount_left: 17_500_000_000,
                dlspeed: 12_500_000,
                eta: Some(1400),
                downloaded: 2_500_000_000,
                num_seeds: 12,
            added_on: 1_700_000_000,
        }]));
        let engine = RequestEngine::new(
            Arc::new(MockTmdb),
            Arc::new(MockJellyfin {
                refresh_called: AtomicBool::new(false),
            }),
            Some(radarr),
            None,
            Some(qbit),
            EventBus::default(),
        );
        let dls = engine.list_downloads().await.unwrap().downloads;
        assert_eq!(dls.len(), 1);
        assert_eq!(dls[0].status, "downloading");
        assert!((dls[0].percent - 12.5).abs() < 0.01);
        assert_eq!(dls[0].speed_bytes_per_sec, Some(12_500_000));
        assert_eq!(dls[0].eta_seconds, Some(1400));
        assert_eq!(dls[0].size_bytes, 20_000_000_000);
    }

    #[tokio::test]
    async fn cancels_radarr_queue_item_and_removes_only_empty_movie_shells() {
        for has_file in [true, false] {
            let radarr = Arc::new(MockRadarr {
                has_file,
                queue: Mutex::new(vec![ArrQueueRecord {
                    id: 77,
                    download_id: None,
                    movie_id: Some(9),
                    series_id: None,
                    episode_id: None,
                    tmdb_id: Some(438631),
                    tvdb_id: None,
                    title: "Dune.2021.2160p".into(),
                    media_title: Some("Dune".into()),
                    year: Some(2021),
                    poster_url: None,
                    status: "downloading".into(),
                    tracked_download_state: Some("downloading".into()),
                    tracked_download_status: None,
                    status_messages: vec![],
                    size: 1000.0,
                    sizeleft: 400.0,
                    timeleft: Some("00:03:00".into()),
                }]),
                deleted_queue_ids: Mutex::new(vec![]),
                deleted_movie_ids: Mutex::new(vec![]),
            });
            let jf = Arc::new(MockJellyfin {
                refresh_called: AtomicBool::new(false),
            });
            let engine = RequestEngine::new(
                Arc::new(MockTmdb),
                jf,
                Some(radarr.clone()),
                None,
                None,
                EventBus::default(),
            );

            let mut events = engine.events.subscribe();
            engine.poll_and_broadcast(Some("jf-tok")).await.unwrap();
            if !has_file {
                assert!(matches!(
                    engine
                        .delete_library_item(MediaType::Movie, 438631, None)
                        .await,
                    Err(CoreError::NotFound(_))
                ));
                assert!(radarr.deleted_queue_ids.lock().await.is_empty());
                assert!(radarr.deleted_movie_ids.lock().await.is_empty());
            }
            let res = engine.cancel_request("radarr:77").await.unwrap();
            assert!(res.cancelled);
            assert_eq!(*radarr.deleted_queue_ids.lock().await, vec![(77, true)]);
            let expected = if has_file { vec![] } else { vec![9] };
            assert_eq!(*radarr.deleted_movie_ids.lock().await, expected);
            engine.poll_and_broadcast(Some("jf-tok")).await.unwrap();
            while let Ok(event) = events.try_recv() {
                assert!(!matches!(event, WsEvent::MediaReady { .. }));
            }
        }
    }

    #[tokio::test]
    async fn poll_detects_import_completion_triggers_jellyfin_scan_and_emits_media_ready() {
        let radarr = Arc::new(MockRadarr {
            has_file: false,
            queue: Mutex::new(vec![ArrQueueRecord {
                id: 88,
                download_id: None,
                movie_id: Some(9),
                series_id: None,
                episode_id: None,
                tmdb_id: Some(438631),
                tvdb_id: None,
                title: "Dune".into(),
                media_title: Some("Dune".into()),
                year: Some(2021),
                poster_url: None,
                status: "downloading".into(),
                tracked_download_state: Some("downloading".into()),
                tracked_download_status: None,
                status_messages: vec![],
                size: 1000.0,
                sizeleft: 100.0,
                timeleft: Some("00:00:10".into()),
            }]),
            deleted_queue_ids: Mutex::new(vec![]),
            deleted_movie_ids: Mutex::new(vec![]),
        });
        let jf = Arc::new(MockJellyfin {
            refresh_called: AtomicBool::new(false),
        });
        let bus = EventBus::new(32);
        let mut rx = bus.subscribe();

        let engine = RequestEngine::new(
            Arc::new(MockTmdb),
            jf.clone(),
            Some(radarr.clone()),
            None,
            None,
            bus,
        );

        // Poll 1: download active
        let list1 = engine.poll_and_broadcast(Some("jf-tok")).await.unwrap();
        assert_eq!(list1.len(), 1);
        assert!(!jf.refresh_called.load(Ordering::SeqCst));

        // Download finishes and disappears from Radarr queue
        radarr.queue.lock().await.clear();

        // Poll 2: triggers Jellyfin refresh and emits MediaReady
        let list2 = engine.poll_and_broadcast(Some("jf-tok")).await.unwrap();
        assert!(list2.is_empty());
        assert!(jf.refresh_called.load(Ordering::SeqCst));

        let mut saw_media_ready = false;
        while let Ok(ev) = rx.try_recv() {
            if let WsEvent::MediaReady {
                tmdb_id,
                jellyfin_id,
                ..
            } = ev
            {
                assert_eq!(tmdb_id, 438631);
                assert_eq!(jellyfin_id, "jf-dune");
                saw_media_ready = true;
            }
        }
        assert!(saw_media_ready);
    }

    #[tokio::test]
    async fn delete_library_item_removes_movie_and_refreshes_jellyfin() {
        let radarr = Arc::new(MockRadarr {
            has_file: false,
            queue: Mutex::new(vec![]),
            deleted_queue_ids: Mutex::new(vec![]),
            deleted_movie_ids: Mutex::new(vec![]),
        });
        let jf = Arc::new(MockJellyfin {
            refresh_called: AtomicBool::new(false),
        });
        let engine = RequestEngine::new(
            Arc::new(MockTmdb),
            jf.clone(),
            Some(radarr.clone()),
            None,
            None,
            EventBus::default(),
        );

        let res = engine
            .delete_library_item(MediaType::Movie, 438631, Some("jf-tok"))
            .await
            .unwrap();
        assert!(res.deleted);
        assert_eq!(*radarr.deleted_movie_ids.lock().await, vec![9]);
        assert!(jf.refresh_called.load(Ordering::SeqCst));
    }

    #[tokio::test]
    async fn deletion_fails_if_jellyfin_denies_removal_or_cannot_refresh() {
        for token in ["deny", "fail-refresh"] {
            let radarr = Arc::new(MockRadarr::default());
            let engine = RequestEngine::new(
                Arc::new(MockTmdb),
                Arc::new(MockJellyfin {
                    refresh_called: AtomicBool::new(false),
                }),
                Some(radarr.clone()),
                None,
                None,
                EventBus::default(),
            );
            let err = engine
                .delete_library_item(MediaType::Movie, 438631, Some(token))
                .await
                .unwrap_err();
            assert!(
                matches!(err, CoreError::Upstream{ service, .. } if service == "library_update")
            );
            assert_eq!(*radarr.deleted_movie_ids.lock().await, vec![9]);
        }
    }

    #[tokio::test]
    async fn jellyfin_only_refusal_is_not_reported_as_deletion() {
        let engine = RequestEngine::new(
            Arc::new(MockTmdb),
            Arc::new(MockJellyfin {
                refresh_called: AtomicBool::new(false),
            }),
            None,
            None,
            None,
            EventBus::default(),
        );
        assert!(matches!(
            engine
                .delete_library_item(MediaType::Movie, 438631, Some("deny"))
                .await,
            Err(CoreError::Unauthorized(_))
        ));
    }

    struct MockSonarrTv {
        series: Mutex<Vec<SonarrSeries>>,
        episodes: Mutex<Vec<SonarrEpisode>>,
        queue: Mutex<Vec<ArrQueueRecord>>,
        commands: Mutex<Vec<ArrCommand>>,
        cancelled_command_ids: Mutex<Vec<u64>>,
        recent_grab_hashes: Mutex<Vec<String>>,
        added_seasons_arg: Mutex<Option<Option<Vec<u32>>>>,
        episode_searches: Mutex<Vec<Vec<u64>>>,
        season_searches: Mutex<Vec<(u64, u32)>>,
        blocklisted_queue_ids: Mutex<Vec<(u64, bool, bool)>>,
    }

    impl MockSonarrTv {
        fn new(series: Vec<SonarrSeries>, episodes: Vec<SonarrEpisode>) -> Self {
            Self {
                series: Mutex::new(series),
                episodes: Mutex::new(episodes),
                queue: Mutex::new(vec![]),
                commands: Mutex::new(vec![]),
                cancelled_command_ids: Mutex::new(vec![]),
                recent_grab_hashes: Mutex::new(vec![]),
                added_seasons_arg: Mutex::new(None),
                episode_searches: Mutex::new(vec![]),
                season_searches: Mutex::new(vec![]),
                blocklisted_queue_ids: Mutex::new(vec![]),
            }
        }
    }

    #[async_trait]
    impl SonarrClient for MockSonarrTv {
        async fn list_series(&self) -> CoreResult<Vec<SonarrSeries>> {
            Ok(self.series.lock().await.clone())
        }
        async fn lookup_by_tvdb(&self, tvdb_id: u64) -> CoreResult<Option<serde_json::Value>> {
            Ok(Some(serde_json::json!({
                "title": "Harry Potter",
                "tvdbId": tvdb_id,
                "seasons": [
                    {"seasonNumber": 0, "monitored": false},
                    {"seasonNumber": 1, "monitored": true}
                ]
            })))
        }
        async fn get_queue(&self) -> CoreResult<Vec<ArrQueueRecord>> {
            Ok(self.queue.lock().await.clone())
        }
        async fn list_root_folders(&self) -> CoreResult<Vec<ArrRootFolder>> {
            Ok(vec![ArrRootFolder {
                id: 1,
                path: "/data/media/tv".into(),
            }])
        }
        async fn list_quality_profiles(&self) -> CoreResult<Vec<ArrQualityProfile>> {
            Ok(vec![ArrQualityProfile {
                id: 1,
                name: "assemblrr 4K WEB".into(),
            }])
        }
        async fn add_series(
            &self,
            _: serde_json::Value,
            seasons: Option<&[u32]>,
            _: u64,
            _: &str,
        ) -> CoreResult<SonarrSeries> {
            *self.added_seasons_arg.lock().await = Some(seasons.map(|s| s.to_vec()));
            // Mirror real Sonarr v4 behavior: addOptions.monitor="none" (used when seasons is Some)
            // leaves series, all seasons, and all episodes unmonitored until monitor_seasons runs.
            let initial_monitored = seasons.is_none();
            let added = SonarrSeries {
                id: 7,
                tmdb_id: Some(1234),
                tvdb_id: 11234,
                title: "Harry Potter".into(),
                year: Some(2026),
                poster_url: Some("https://artworks.thetvdb.com/banners/hp.jpg".into()),
                monitored: initial_monitored,
                seasons: vec![SonarrSeason {
                    season_number: 1,
                    monitored: initial_monitored,
                    episode_file_count: 0,
                    episode_count: 2,
                }],
            };
            self.series.lock().await.push(added.clone());
            let mut eps = self.episodes.lock().await;
            for e in eps.iter_mut() {
                e.monitored = initial_monitored;
            }
            Ok(added)
        }
        async fn monitor_seasons(&self, series_id: u64, seasons: &[u32]) -> CoreResult<()> {
            for s in self.series.lock().await.iter_mut().filter(|s| s.id == series_id) {
                s.monitored = true;
                for sn in &mut s.seasons {
                    if seasons.contains(&sn.season_number) {
                        sn.monitored = true;
                    }
                }
            }
            for e in self.episodes.lock().await.iter_mut() {
                if e.series_id == series_id && seasons.contains(&e.season_number) {
                    e.monitored = true;
                }
            }
            Ok(())
        }
        async fn monitor_seasons_and_search(&self, series_id: u64, seasons: &[u32]) -> CoreResult<()> {
            self.monitor_seasons(series_id, seasons).await
        }
        async fn set_series_monitored(&self, series_id: u64, monitored: bool) -> CoreResult<()> {
            for s in self.series.lock().await.iter_mut().filter(|s| s.id == series_id) {
                s.monitored = monitored;
            }
            Ok(())
        }
        async fn list_episodes(&self, series_id: u64) -> CoreResult<Vec<SonarrEpisode>> {
            Ok(self
                .episodes
                .lock()
                .await
                .iter()
                .filter(|e| e.series_id == series_id)
                .cloned()
                .collect())
        }
        async fn set_episodes_monitored(&self, episode_ids: &[u64], monitored: bool) -> CoreResult<()> {
            for e in self.episodes.lock().await.iter_mut() {
                if episode_ids.contains(&e.id) {
                    e.monitored = monitored;
                }
            }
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
            self.blocklisted_queue_ids
                .lock()
                .await
                .push((queue_id, remove_from_client, blocklist));
            self.queue.lock().await.retain(|q| q.id != queue_id);
            Ok(())
        }
        async fn unmonitor_seasons(&self, series_id: u64, seasons: &[u32]) -> CoreResult<()> {
            for s in self.series.lock().await.iter_mut().filter(|s| s.id == series_id) {
                for sn in &mut s.seasons {
                    if seasons.contains(&sn.season_number) {
                        sn.monitored = false;
                    }
                }
                if s.seasons.iter().all(|sn| !sn.monitored) {
                    s.monitored = false;
                }
            }
            Ok(())
        }
        async fn delete_series(&self, series_id: u64, _: bool) -> CoreResult<()> {
            self.series.lock().await.retain(|s| s.id != series_id);
            Ok(())
        }
        async fn check_health(&self) -> CoreResult<()> {
            Ok(())
        }
        async fn indexer_count(&self) -> CoreResult<usize> {
            Ok(1)
        }
        async fn download_client_count(&self) -> CoreResult<usize> {
            Ok(1)
        }
        async fn active_commands(&self) -> CoreResult<Vec<ArrCommand>> {
            Ok(self.commands.lock().await.clone())
        }
        async fn cancel_command(&self, command_id: u64) -> CoreResult<()> {
            self.cancelled_command_ids.lock().await.push(command_id);
            self.commands.lock().await.retain(|c| c.id != command_id);
            Ok(())
        }
        async fn recent_grab_download_ids(
            &self,
            _: u64,
            _: Option<u32>,
            _: i64,
        ) -> CoreResult<Vec<String>> {
            Ok(self.recent_grab_hashes.lock().await.clone())
        }
        async fn trigger_season_search(
            &self,
            series_id: u64,
            season_number: u32,
        ) -> CoreResult<Option<u64>> {
            self.season_searches
                .lock()
                .await
                .push((series_id, season_number));
            Ok(None)
        }
        async fn trigger_episode_search(&self, episode_ids: &[u64]) -> CoreResult<Option<u64>> {
            self.episode_searches
                .lock()
                .await
                .push(episode_ids.to_vec());
            Ok(Some(500))
        }
    }

    #[test]
    fn parses_rfc3339_utc_timestamps() {
        let ep1 = parse_rfc3339_unix_secs("2026-12-26T01:00:00Z").unwrap();
        let ep3 = parse_rfc3339_unix_secs("2027-01-04T01:00:00Z").unwrap();
        assert!(ep3 > ep1);
        assert_eq!(ep3 - ep1, 9 * 86_400);
        assert_eq!(parse_rfc3339_unix_secs("1970-01-01T00:00:00Z"), Some(0));
    }

    #[tokio::test]
    async fn single_episode_request_monitors_only_that_episode_and_reports_episode_pending() {
        let sonarr = Arc::new(MockSonarrTv::new(
            vec![],
            vec![
                SonarrEpisode {
                    id: 2125,
                    series_id: 7,
                    season_number: 1,
                    episode_number: 1,
                    title: Some("The Boy Who Lived".into()),
                    monitored: false,
                    has_file: false,
                    air_date_utc: Some("2020-01-01T01:00:00Z".into()),
                },
                SonarrEpisode {
                    id: 2126,
                    series_id: 7,
                    season_number: 1,
                    episode_number: 2,
                    title: Some("The Sorting Hat".into()),
                    monitored: false,
                    has_file: false,
                    air_date_utc: Some("2020-01-02T01:00:00Z".into()),
                },
                SonarrEpisode {
                    id: 2127,
                    series_id: 7,
                    season_number: 1,
                    episode_number: 3,
                    title: None,
                    monitored: false,
                    has_file: false,
                    air_date_utc: Some("2099-01-04T01:00:00Z".into()),
                },
            ],
        ));
        let engine = RequestEngine::new(
            Arc::new(MockTmdb),
            Arc::new(MockJellyfin {
                refresh_called: AtomicBool::new(false),
            }),
            None,
            Some(sonarr.clone()),
            None,
            EventBus::default(),
        );

        let res = engine
            .create_request(&CreateRequestPayload {
                media_type: MediaType::Tv,
                tmdb_id: 1234,
                seasons: None,
                episodes: Some(vec![EpisodeRef {
                    season_number: 1,
                    episode_number: 1,
                }]),
            })
            .await
            .unwrap();
        assert!(res.message.contains("S1E1"));

        // Added with NO whole seasons monitored, yet series.monitored is enabled so RSS/pending work
        assert_eq!(*sonarr.added_seasons_arg.lock().await, Some(Some(vec![])));
        assert!(sonarr.series.lock().await[0].monitored);
        assert!(!sonarr.series.lock().await[0].seasons[0].monitored);
        // Only S01E01 is monitored
        let eps = sonarr.episodes.lock().await.clone();
        assert!(eps[0].monitored);
        assert!(!eps[1].monitored);
        assert!(!eps[2].monitored);
        // Triggered EpisodeSearch specifically for S01E01, never SeasonSearch
        assert_eq!(*sonarr.episode_searches.lock().await, vec![vec![2125]]);
        assert!(sonarr.season_searches.lock().await.is_empty());

        // Pending requests reports S1E1 (NOT whole season S1)
        let pending = engine.list_requests().await;
        assert_eq!(pending.requests.len(), 1);
        assert!(pending.requests[0].seasons.is_empty());
        assert_eq!(
            pending.requests[0].episodes,
            vec![EpisodeRef {
                season_number: 1,
                episode_number: 1,
            }]
        );
        assert_eq!(pending.requests[0].diagnostics.state, "no_releases");
        assert!(pending.requests[0].diagnostics.can_retry_search);

        // Cancelling unmonitors episode and series
        engine
            .cancel_request(&pending.requests[0].request_id)
            .await
            .unwrap();
        assert!(!sonarr.episodes.lock().await[0].monitored);
        assert!(!sonarr.series.lock().await[0].monitored);
    }

    #[tokio::test]
    async fn ongoing_season_request_searches_aired_episodes_directly_instead_of_season_pack() {
        let sonarr = Arc::new(MockSonarrTv::new(
            vec![],
            vec![
                SonarrEpisode {
                    id: 2125,
                    series_id: 7,
                    season_number: 1,
                    episode_number: 1,
                    title: Some("The Boy Who Lived".into()),
                    monitored: false,
                    has_file: false,
                    air_date_utc: Some("2020-01-01T01:00:00Z".into()),
                },
                SonarrEpisode {
                    id: 2126,
                    series_id: 7,
                    season_number: 1,
                    episode_number: 2,
                    title: Some("The Sorting Hat".into()),
                    monitored: false,
                    has_file: false,
                    air_date_utc: Some("2020-01-02T01:00:00Z".into()),
                },
                SonarrEpisode {
                    id: 2127,
                    series_id: 7,
                    season_number: 1,
                    episode_number: 3,
                    title: None,
                    monitored: false,
                    has_file: false,
                    air_date_utc: Some("2099-01-04T01:00:00Z".into()),
                },
            ],
        ));
        let engine = RequestEngine::new(
            Arc::new(MockTmdb),
            Arc::new(MockJellyfin {
                refresh_called: AtomicBool::new(false),
            }),
            None,
            Some(sonarr.clone()),
            None,
            EventBus::default(),
        );

        engine
            .create_request(&CreateRequestPayload {
                media_type: MediaType::Tv,
                tmdb_id: 1234,
                seasons: Some(vec![1]),
                episodes: None,
            })
            .await
            .unwrap();

        // Because S1E3 has not aired yet, must NOT rely on SeasonSearch — searches S1E1 & S1E2 directly
        assert!(sonarr.season_searches.lock().await.is_empty());
        assert_eq!(*sonarr.episode_searches.lock().await, vec![vec![2125, 2126]]);
    }

    #[tokio::test]
    async fn completed_season_request_tries_season_search_first() {
        let sonarr = Arc::new(MockSonarrTv::new(
            vec![],
            vec![
                SonarrEpisode {
                    id: 3001,
                    series_id: 7,
                    season_number: 1,
                    episode_number: 1,
                    title: None,
                    monitored: false,
                    has_file: false,
                    air_date_utc: Some("2020-01-01T01:00:00Z".into()),
                },
                SonarrEpisode {
                    id: 3002,
                    series_id: 7,
                    season_number: 1,
                    episode_number: 2,
                    title: None,
                    monitored: false,
                    has_file: false,
                    air_date_utc: Some("2020-01-08T01:00:00Z".into()),
                },
            ],
        ));
        let engine = RequestEngine::new(
            Arc::new(MockTmdb),
            Arc::new(MockJellyfin {
                refresh_called: AtomicBool::new(false),
            }),
            None,
            Some(sonarr.clone()),
            None,
            EventBus::default(),
        );

        engine
            .create_request(&CreateRequestPayload {
                media_type: MediaType::Tv,
                tmdb_id: 1234,
                seasons: Some(vec![1]),
                episodes: None,
            })
            .await
            .unwrap();

        assert_eq!(*sonarr.season_searches.lock().await, vec![(7, 1)]);
        assert!(sonarr.episode_searches.lock().await.is_empty());
    }

    #[tokio::test]
    async fn poll_auto_fails_over_stalled_zero_seed_sonarr_grab() {
        let sonarr = Arc::new(MockSonarrTv::new(vec![], vec![]));
        sonarr.queue.lock().await.push(ArrQueueRecord {
            id: 501,
            download_id: Some("5B241C67440271F85D9EEC6071D43B3D66F0B485".into()),
            movie_id: None,
            series_id: Some(7),
            episode_id: Some(2125),
            tmdb_id: Some(1234),
            tvdb_id: Some(11234),
            title: "Harry.Potter.S01E01.2160p.DEAD-TBK".into(),
            media_title: Some("Harry Potter".into()),
            year: Some(2026),
            poster_url: None,
            status: "downloading".into(),
            tracked_download_state: Some("downloading".into()),
            tracked_download_status: None,
            status_messages: vec![],
            size: 3_000_000_000.0,
            sizeleft: 3_000_000_000.0,
            timeleft: None,
        });
        let qbit = Arc::new(MockQbit::new(vec![QbitTorrentInfo {
            hash: "5b241c67440271f85d9eec6071d43b3d66f0b485".into(),
                name: "Harry.Potter.S01E01.2160p.DEAD-TBK".into(),
                state: "stalledDL".into(),
                progress: 0.0,
                size: 3_000_000_000,
                amount_left: 3_000_000_000,
                dlspeed: 0,
                eta: None,
                downloaded: 0,
                num_seeds: 0,
            added_on: now_unix_secs() - 300,
        }]));
        let engine = RequestEngine::new(
            Arc::new(MockTmdb),
            Arc::new(MockJellyfin {
                refresh_called: AtomicBool::new(false),
            }),
            None,
            Some(sonarr.clone()),
            Some(qbit),
            EventBus::default(),
        );

        let _ = engine.poll_and_broadcast(None).await.unwrap();
        assert_eq!(
            *sonarr.blocklisted_queue_ids.lock().await,
            vec![(501, true, true)]
        );
        assert_eq!(*sonarr.episode_searches.lock().await, vec![vec![2125]]);
    }

    #[tokio::test]
    async fn pending_tv_reports_per_episode_statuses_and_supports_episode_retry_and_cancel() {
        let sonarr = Arc::new(MockSonarrTv::new(
            vec![SonarrSeries {
                id: 7,
                tmdb_id: Some(1234),
                tvdb_id: 11234,
                title: "Harry Potter".into(),
                year: Some(2026),
                poster_url: Some("https://artworks.thetvdb.com/banners/hp.jpg".into()),
                monitored: true,
                seasons: vec![SonarrSeason {
                    season_number: 1,
                    monitored: false,
                    episode_file_count: 0,
                    episode_count: 3,
                }],
            }],
            vec![
                SonarrEpisode {
                    id: 2125,
                    series_id: 7,
                    season_number: 1,
                    episode_number: 1,
                    title: Some("The Boy Who Lived".into()),
                    monitored: true,
                    has_file: false,
                    air_date_utc: Some("2020-01-01T01:00:00Z".into()),
                },
                SonarrEpisode {
                    id: 2127,
                    series_id: 7,
                    season_number: 1,
                    episode_number: 3,
                    title: None,
                    monitored: true,
                    has_file: false,
                    air_date_utc: Some("2099-01-04T01:00:00Z".into()),
                },
            ],
        ));
        let engine = RequestEngine::new(
            Arc::new(MockTmdb),
            Arc::new(MockJellyfin {
                refresh_called: AtomicBool::new(false),
            }),
            None,
            Some(sonarr.clone()),
            None,
            EventBus::default(),
        );

        let pending = engine.list_requests().await;
        assert_eq!(pending.requests.len(), 1);
        let req = &pending.requests[0];
        assert_eq!(req.diagnostics.state, "no_releases");
        assert!(req.diagnostics.can_retry_search);
        assert_eq!(
            req.diagnostics.summary,
            "1 no match yet · 1 waiting for release"
        );
        assert_eq!(req.episode_statuses.len(), 2);
        assert_eq!(req.episode_statuses[0].request_id, "pending-tv-ep:11234:2125");
        assert_eq!(req.episode_statuses[0].title.as_deref(), Some("The Boy Who Lived"));
        assert_eq!(req.episode_statuses[0].state, "no_releases");
        assert!(req.episode_statuses[0].can_retry_search);
        assert_eq!(req.episode_statuses[1].request_id, "pending-tv-ep:11234:2127");
        assert_eq!(req.episode_statuses[1].state, "unreleased");
        assert_eq!(req.episode_statuses[1].air_date.as_deref(), Some("2099-01-04"));
        assert!(!req.episode_statuses[1].can_retry_search);

        // Retry a single episode
        engine
            .retry_pending("pending-tv-ep:11234:2125")
            .await
            .unwrap();
        assert_eq!(*sonarr.episode_searches.lock().await, vec![vec![2125]]);

        // Cancel only S1E1 -> S1E3 stays monitored and series remains monitored
        engine
            .cancel_request("pending-tv-ep:11234:2125")
            .await
            .unwrap();
        let after_first_cancel = engine.list_requests().await;
        assert_eq!(after_first_cancel.requests.len(), 1);
        assert_eq!(after_first_cancel.requests[0].episode_statuses.len(), 1);
        assert_eq!(after_first_cancel.requests[0].episode_statuses[0].episode_number, 3);
        assert_eq!(after_first_cancel.requests[0].diagnostics.state, "unreleased");
        assert!(!after_first_cancel.requests[0].diagnostics.can_retry_search);
        assert!(sonarr.series.lock().await[0].monitored);

        // Cancel the last remaining episode -> series is unmonitored too
        engine
            .cancel_request("pending-tv-ep:11234:2127")
            .await
            .unwrap();
        assert!(!sonarr.series.lock().await[0].monitored);
        assert!(engine.list_requests().await.requests.is_empty());
    }

    #[tokio::test]
    async fn pending_tv_season_retry_and_cancel_only_affect_target_season() {
        let sonarr = Arc::new(MockSonarrTv::new(
            vec![SonarrSeries {
                id: 7,
                tmdb_id: Some(1234),
                tvdb_id: 11234,
                title: "Dexter: Resurrection".into(),
                year: Some(2025),
                poster_url: None,
                monitored: true,
                seasons: vec![
                    SonarrSeason {
                        season_number: 1,
                        monitored: true,
                        episode_file_count: 0,
                        episode_count: 2,
                    },
                    SonarrSeason {
                        season_number: 2,
                        monitored: true,
                        episode_file_count: 0,
                        episode_count: 2,
                    },
                ],
            }],
            vec![
                SonarrEpisode {
                    id: 101,
                    series_id: 7,
                    season_number: 1,
                    episode_number: 1,
                    title: Some("S1 Ep1".into()),
                    monitored: true,
                    has_file: false,
                    air_date_utc: Some("2025-07-14T00:00:00Z".into()),
                },
                SonarrEpisode {
                    id: 102,
                    series_id: 7,
                    season_number: 1,
                    episode_number: 2,
                    title: Some("S1 Ep2".into()),
                    monitored: true,
                    has_file: false,
                    air_date_utc: Some("2025-07-21T00:00:00Z".into()),
                },
                SonarrEpisode {
                    id: 201,
                    series_id: 7,
                    season_number: 2,
                    episode_number: 1,
                    title: Some("S2 Ep1".into()),
                    monitored: true,
                    has_file: false,
                    air_date_utc: Some("2026-12-01T00:00:00Z".into()),
                },
                SonarrEpisode {
                    id: 202,
                    series_id: 7,
                    season_number: 2,
                    episode_number: 2,
                    title: Some("S2 Ep2".into()),
                    monitored: true,
                    has_file: false,
                    air_date_utc: Some("2099-01-04T00:00:00Z".into()),
                },
            ],
        ));
        let engine = RequestEngine::new(
            Arc::new(MockTmdb),
            Arc::new(MockJellyfin {
                refresh_called: AtomicBool::new(false),
            }),
            None,
            Some(sonarr.clone()),
            None,
            EventBus::default(),
        );

        // Retry only Season 2 (ongoing: E1 aired, E2 unaired) -> direct EpisodeSearch([201]) only
        engine
            .retry_pending("pending-tv-season:11234:2")
            .await
            .unwrap();
        assert_eq!(*sonarr.episode_searches.lock().await, vec![vec![201]]);
        assert!(sonarr.season_searches.lock().await.is_empty());

        // Cancel only Season 1 -> Season 2 stays monitored and series stays monitored
        engine
            .cancel_request("pending-tv-season:11234:1")
            .await
            .unwrap();
        assert!(sonarr.series.lock().await[0].monitored);
        let pending = engine.list_requests().await;
        assert_eq!(pending.requests.len(), 1);
        assert_eq!(pending.requests[0].seasons, vec![2]);
        assert_eq!(pending.requests[0].episode_statuses.len(), 2);
        assert!(pending.requests[0]
            .episode_statuses
            .iter()
            .all(|e| e.season_number == 2));
    }

    #[tokio::test]
    async fn list_downloads_deduplicates_season_pack_queue_rows_by_download_id() {
        let sonarr = Arc::new(MockSonarrTv::new(vec![], vec![]));
        {
            let mut q = sonarr.queue.lock().await;
            for (qid, epid) in [(1180, 2190), (390, 2189), (2077, 2191)] {
                q.push(ArrQueueRecord {
                    id: qid,
                    download_id: Some("C68825A9AEB2B0CE59225328D5DEE394A44869B7".into()),
                    movie_id: None,
                    series_id: Some(2),
                    episode_id: Some(epid),
                    tmdb_id: Some(259909),
                    tvdb_id: Some(452595),
                    title: "Dexter.Resurrection.S01.2160p-FLUX".into(),
                    media_title: Some("Dexter: Resurrection".into()),
                    year: Some(2025),
                    poster_url: Some("https://artworks.thetvdb.com/banners/dexter.jpg".into()),
                    status: "downloading".into(),
                    tracked_download_state: Some("downloading".into()),
                    tracked_download_status: None,
                    status_messages: vec![],
                    size: 89_800_000_000.0,
                    sizeleft: 89_000_000_000.0,
                    timeleft: None,
                });
            }
            q.push(ArrQueueRecord {
                id: 500,
                download_id: Some("D268B4703C3F586F7A5D04242C150AEFA36F08E3".into()),
                movie_id: None,
                series_id: Some(2),
                episode_id: Some(2202),
                tmdb_id: Some(259909),
                tvdb_id: Some(452595),
                title: "Dexter.Resurrection.S02E04.2160p-BTM".into(),
                media_title: Some("Dexter: Resurrection".into()),
                year: Some(2025),
                poster_url: Some("https://artworks.thetvdb.com/banners/dexter.jpg".into()),
                status: "downloading".into(),
                tracked_download_state: Some("downloading".into()),
                tracked_download_status: None,
                status_messages: vec![],
                size: 10_600_000_000.0,
                sizeleft: 10_500_000_000.0,
                timeleft: None,
            });
        }

        let engine = RequestEngine::new(
            Arc::new(MockTmdb),
            Arc::new(MockJellyfin {
                refresh_called: AtomicBool::new(false),
            }),
            None,
            Some(sonarr),
            None,
            EventBus::default(),
        );

        let res = engine.list_downloads().await.unwrap();
        assert_eq!(res.downloads.len(), 2);
        // Picks deterministic lowest queue ID (390) for the season pack
        assert_eq!(res.downloads[0].request_id, "sonarr:390");
        assert_eq!(res.downloads[0].media_title.as_deref(), Some("Dexter: Resurrection"));
        assert_eq!(res.downloads[0].year, Some(2025));
        assert_eq!(
            res.downloads[0].poster_url.as_deref(),
            Some("https://artworks.thetvdb.com/banners/dexter.jpg")
        );
        assert_eq!(res.downloads[1].request_id, "sonarr:500");
    }

    #[test]
    fn extracts_and_optimizes_arr_poster_url() {
        let radarr_imgs = vec![
            ArrImage {
                cover_type: Some("fanart".into()),
                remote_url: Some("https://image.tmdb.org/t/p/original/fanart.jpg".into()),
            },
            ArrImage {
                cover_type: Some("poster".into()),
                remote_url: Some("https://image.tmdb.org/t/p/original/abc123.jpg".into()),
            },
        ];
        assert_eq!(
            extract_arr_poster_url(&radarr_imgs).as_deref(),
            Some("https://image.tmdb.org/t/p/w500/abc123.jpg")
        );
        let sonarr_imgs = vec![ArrImage {
            cover_type: Some("poster".into()),
            remote_url: Some("https://artworks.thetvdb.com/banners/poster.jpg".into()),
        }];
        assert_eq!(
            extract_arr_poster_url(&sonarr_imgs).as_deref(),
            Some("https://artworks.thetvdb.com/banners/poster.jpg")
        );
    }

    #[tokio::test]
    async fn cancel_tv_stops_active_search_and_purges_unpolled_qbit_grab_but_keeps_seeding() {
        let sonarr = Arc::new(MockSonarrTv::new(
            vec![SonarrSeries {
                id: 15,
                tmdb_id: Some(259909),
                tvdb_id: 452595,
                title: "Dexter: Resurrection".into(),
                year: Some(2025),
                poster_url: None,
                monitored: true,
                seasons: vec![SonarrSeason {
                    season_number: 2,
                    monitored: true,
                    episode_file_count: 0,
                    episode_count: 10,
                }],
            }],
            vec![SonarrEpisode {
                id: 4272,
                series_id: 15,
                season_number: 2,
                episode_number: 4,
                title: Some("Call Me Red".into()),
                monitored: true,
                has_file: false,
                air_date_utc: Some("2026-12-01T00:00:00Z".into()),
            }],
        ));
        sonarr.commands.lock().await.push(ArrCommand {
            id: 1152,
            target_ids: vec![],
            episode_ids: vec![4272],
            season_number: None,
            name: "EpisodeSearch".into(),
            status: "queued".into(),
        });
        sonarr
            .recent_grab_hashes
            .lock()
            .await
            .push("d268b4703c3f586f7a5d04242c150aefa36f08e3".into());

        // S02E04 is already in qBittorrent (downloading at 5%) before Sonarr's 60s queue poll saw it;
        // Harry Potter is at 100% seeding and must NOT be touched.
        let qbit = Arc::new(MockQbit::new(vec![
            QbitTorrentInfo {
                hash: "d268b4703c3f586f7a5d04242c150aefa36f08e3".into(),
                name: "Dexter.Resurrection.S02E04.2160p.WEB-DL-BTM".into(),
                state: "downloading".into(),
                progress: 0.05,
                size: 10_000_000_000,
                amount_left: 9_500_000_000,
                dlspeed: 5_000_000,
                eta: Some(1900),
                downloaded: 500_000_000,
                num_seeds: 5,
                added_on: now_unix_secs() - 10,
            },
            QbitTorrentInfo {
                hash: "fa30e7333a5cb74fef1c86a72fcf3a71ba968265".into(),
                name: "Harry.Potter.S01E02.2160p-TBK".into(),
                state: "stalledUP".into(),
                progress: 1.0,
                size: 3_700_000_000,
                amount_left: 0,
                dlspeed: 0,
                eta: None,
                downloaded: 3_700_000_000,
                num_seeds: 20,
                added_on: now_unix_secs() - 300,
            },
        ]));

        let engine = RequestEngine::new(
            Arc::new(MockTmdb),
            Arc::new(MockJellyfin {
                refresh_called: AtomicBool::new(false),
            }),
            None,
            Some(sonarr.clone()),
            Some(qbit.clone()),
            EventBus::default(),
        );

        engine.cancel_request("tv:259909").await.unwrap();

        assert_eq!(*sonarr.cancelled_command_ids.lock().await, vec![1152]);
        assert_eq!(
            *qbit.deleted_hashes.lock().await,
            vec!["d268b4703c3f586f7a5d04242c150aefa36f08e3".to_string()]
        );
    }

    #[tokio::test]
    async fn cancel_tv_season_unmonitors_only_that_season_and_cancels_its_queue_items() {
        let sonarr = Arc::new(MockSonarrTv::new(
            vec![SonarrSeries {
                id: 7,
                tmdb_id: Some(1396),
                tvdb_id: 81189,
                title: "Breaking Bad".into(),
                year: Some(2008),
                poster_url: None,
                monitored: true,
                seasons: vec![
                    SonarrSeason {
                        season_number: 1,
                        monitored: true,
                        episode_file_count: 0,
                        episode_count: 2,
                    },
                    SonarrSeason {
                        season_number: 2,
                        monitored: true,
                        episode_file_count: 0,
                        episode_count: 2,
                    },
                ],
            }],
            vec![
                SonarrEpisode {
                    id: 101,
                    series_id: 7,
                    season_number: 1,
                    episode_number: 1,
                    title: Some("Pilot".into()),
                    monitored: true,
                    has_file: false,
                    air_date_utc: Some("2008-01-20T00:00:00Z".into()),
                },
                SonarrEpisode {
                    id: 102,
                    series_id: 7,
                    season_number: 1,
                    episode_number: 2,
                    title: Some("Cat's in the Bag...".into()),
                    monitored: true,
                    has_file: false,
                    air_date_utc: Some("2008-01-27T00:00:00Z".into()),
                },
                SonarrEpisode {
                    id: 201,
                    series_id: 7,
                    season_number: 2,
                    episode_number: 1,
                    title: Some("Seven Thirty-Seven".into()),
                    monitored: true,
                    has_file: false,
                    air_date_utc: Some("2009-03-08T00:00:00Z".into()),
                },
                SonarrEpisode {
                    id: 202,
                    series_id: 7,
                    season_number: 2,
                    episode_number: 2,
                    title: Some("Grilled".into()),
                    monitored: true,
                    has_file: false,
                    air_date_utc: Some("2009-03-15T00:00:00Z".into()),
                },
            ],
        ));
        sonarr.queue.lock().await.extend([
            ArrQueueRecord {
                id: 501,
                download_id: Some("aaaa1111".into()),
                movie_id: None,
                series_id: Some(7),
                episode_id: Some(101),
                tmdb_id: Some(1396),
                tvdb_id: Some(81189),
                title: "Breaking.Bad.S01.1080p".into(),
                media_title: Some("Breaking Bad".into()),
                year: Some(2008),
                poster_url: None,
                status: "downloading".into(),
                tracked_download_state: Some("downloading".into()),
                tracked_download_status: None,
                status_messages: vec![],
                size: 10_000.0,
                sizeleft: 5_000.0,
                timeleft: None,
            },
            ArrQueueRecord {
                id: 502,
                download_id: Some("bbbb2222".into()),
                movie_id: None,
                series_id: Some(7),
                episode_id: Some(201),
                tmdb_id: Some(1396),
                tvdb_id: Some(81189),
                title: "Breaking.Bad.S02.1080p".into(),
                media_title: Some("Breaking Bad".into()),
                year: Some(2008),
                poster_url: None,
                status: "downloading".into(),
                tracked_download_state: Some("downloading".into()),
                tracked_download_status: None,
                status_messages: vec![],
                size: 10_000.0,
                sizeleft: 7_000.0,
                timeleft: None,
            },
        ]);
        sonarr.commands.lock().await.extend([
            ArrCommand {
                id: 901,
                target_ids: vec![7],
                episode_ids: vec![],
                season_number: Some(1),
                name: "SeasonSearch".into(),
                status: "queued".into(),
            },
            ArrCommand {
                id: 902,
                target_ids: vec![7],
                episode_ids: vec![],
                season_number: Some(2),
                name: "SeasonSearch".into(),
                status: "queued".into(),
            },
        ]);
        let qbit = Arc::new(MockQbit::new(vec![
            QbitTorrentInfo {
                hash: "aaaa1111".into(),
                name: "Breaking.Bad.S01.1080p".into(),
                state: "downloading".into(),
                progress: 0.4,
                size: 10_000,
                amount_left: 6_000,
                dlspeed: 1_000,
                eta: Some(6),
                downloaded: 4_000,
                num_seeds: 5,
                added_on: now_unix_secs() - 10,
            },
            QbitTorrentInfo {
                hash: "bbbb2222".into(),
                name: "Breaking.Bad.S02.1080p".into(),
                state: "downloading".into(),
                progress: 0.3,
                size: 10_000,
                amount_left: 7_000,
                dlspeed: 1_000,
                eta: Some(7),
                downloaded: 3_000,
                num_seeds: 5,
                added_on: now_unix_secs() - 10,
            },
        ]));

        let engine = RequestEngine::new(
            Arc::new(MockTmdb),
            Arc::new(MockJellyfin {
                refresh_called: AtomicBool::new(false),
            }),
            None,
            Some(sonarr.clone()),
            Some(qbit.clone()),
            EventBus::default(),
        );

        let res = engine.cancel_request("tv-season:1396:1").await.unwrap();
        assert!(res.cancelled);
        assert_eq!(res.request_id, "tv-season:1396:1");

        // Only Season 1's command, queue item, torrent, and monitoring were cancelled.
        assert_eq!(*sonarr.cancelled_command_ids.lock().await, vec![901]);
        assert_eq!(
            sonarr.queue.lock().await.iter().map(|q| q.id).collect::<Vec<_>>(),
            vec![502]
        );
        assert_eq!(*qbit.deleted_hashes.lock().await, vec!["aaaa1111".to_string()]);

        let series_list = sonarr.series.lock().await;
        assert_eq!(series_list.len(), 1);
        assert!(series_list[0].monitored);
        assert!(!series_list[0].seasons[0].monitored);
        assert!(series_list[0].seasons[1].monitored);
        drop(series_list);

        let eps = sonarr.episodes.lock().await;
        assert!(eps.iter().filter(|e| e.season_number == 1).all(|e| !e.monitored));
        assert!(eps.iter().filter(|e| e.season_number == 2).all(|e| e.monitored));
    }

    #[tokio::test]
    async fn cancel_tv_season_deletes_empty_series_when_no_other_seasons_active() {
        let sonarr = Arc::new(MockSonarrTv::new(
            vec![SonarrSeries {
                id: 7,
                tmdb_id: Some(1396),
                tvdb_id: 81189,
                title: "Breaking Bad".into(),
                year: Some(2008),
                poster_url: None,
                monitored: true,
                seasons: vec![SonarrSeason {
                    season_number: 1,
                    monitored: true,
                    episode_file_count: 0,
                    episode_count: 2,
                }],
            }],
            vec![SonarrEpisode {
                id: 101,
                series_id: 7,
                season_number: 1,
                episode_number: 1,
                title: Some("Pilot".into()),
                monitored: true,
                has_file: false,
                air_date_utc: Some("2008-01-20T00:00:00Z".into()),
            }],
        ));
        let engine = RequestEngine::new(
            Arc::new(MockTmdb),
            Arc::new(MockJellyfin {
                refresh_called: AtomicBool::new(false),
            }),
            None,
            Some(sonarr.clone()),
            None,
            EventBus::default(),
        );

        engine.cancel_request("tv-season:1396:1").await.unwrap();
        assert!(sonarr.series.lock().await.is_empty());
    }

    #[tokio::test]
    async fn transfer_limits_round_trip_and_validate_bounds() {
        let qbit = Arc::new(MockQbit::new(vec![]));
        let engine = RequestEngine::new(
            Arc::new(MockTmdb),
            Arc::new(MockJellyfin {
                refresh_called: AtomicBool::new(false),
            }),
            None,
            None,
            Some(qbit),
            EventBus::default(),
        );

        assert_eq!(
            engine.get_transfer_limits().await.unwrap(),
            TransferLimits::default()
        );

        let updated = TransferLimits {
            download_bytes_per_sec: 6_250_000, // 50 Mbps
            upload_bytes_per_sec: 1_250_000,   // 10 Mbps
        };
        assert_eq!(engine.set_transfer_limits(updated).await.unwrap(), updated);
        assert_eq!(engine.get_transfer_limits().await.unwrap(), updated);

        // Overflowing 32-bit signed qBit cap is rejected cleanly.
        assert!(matches!(
            engine
                .set_transfer_limits(TransferLimits {
                    download_bytes_per_sec: (i32::MAX as u64) + 1,
                    upload_bytes_per_sec: 0,
                })
                .await,
            Err(CoreError::Validation(_))
        ));
    }

    #[tokio::test]
    async fn late_tv_reaper_purges_orphan_grab_without_touching_new_rerequest() {
        // User cancelled Series 20 while EpisodeSearch 1248 was still running, then re-requested
        // Season 1 (Series 21) which grabbed S01 pack. Meanwhile dying command 1248 pushed S02E04.
        let sonarr = Arc::new(MockSonarrTv::new(
            vec![SonarrSeries {
                id: 21,
                tmdb_id: Some(259909),
                tvdb_id: 452595,
                title: "Dexter: Resurrection".into(),
                year: Some(2025),
                poster_url: None,
                monitored: true,
                seasons: vec![SonarrSeason {
                    season_number: 1,
                    monitored: true,
                    episode_file_count: 0,
                    episode_count: 10,
                }],
            }],
            vec![],
        ));
        // Series 21's grab history contains ONLY the legitimately re-requested S01 pack hash.
        sonarr
            .recent_grab_hashes
            .lock()
            .await
            .push("1111111111111111111111111111111111111111".into());

        let qbit = Arc::new(MockQbit::new(vec![
            // Legitimate new Season 1 pack -> MUST BE KEPT
            QbitTorrentInfo {
                hash: "1111111111111111111111111111111111111111".into(),
                name: "Dexter.Resurrection.S01.2160p-FLUX".into(),
                state: "downloading".into(),
                progress: 0.02,
                size: 89_800_000_000,
                amount_left: 88_000_000_000,
                dlspeed: 10_000_000,
                eta: Some(8800),
                downloaded: 1_800_000_000,
                num_seeds: 15,
                added_on: now_unix_secs(),
            },
            // Stray late S02E04 pushed by dying EpisodeSearch 1248 -> MUST BE REAPED
            QbitTorrentInfo {
                hash: "2222222222222222222222222222222222222222".into(),
                name: "Dexter.Resurrection.S02E04.2160p-BTM".into(),
                state: "downloading".into(),
                progress: 0.01,
                size: 11_000_000_000,
                amount_left: 10_900_000_000,
                dlspeed: 6_000_000,
                eta: Some(1800),
                downloaded: 100_000_000,
                num_seeds: 5,
                added_on: now_unix_secs(),
            },
        ]));

        RequestEngine::reap_late_tv_search_grabs(
            sonarr,
            Some(qbit.clone()),
            vec![1248],
            Some(20),
            Some(452595),
            259909,
            Some("Dexter: Resurrection".into()),
            HashSet::new(),
            HashSet::new(),
            now_unix_secs(),
            Duration::from_millis(5),
            3,
        )
        .await;

        let deleted = qbit.deleted_hashes.lock().await.clone();
        assert!(deleted.contains(&"2222222222222222222222222222222222222222".to_string()));
        assert!(!deleted.contains(&"1111111111111111111111111111111111111111".to_string()));
    }

    #[tokio::test]
    async fn poll_waits_for_async_jellyfin_scan_before_emitting_media_ready() {
        struct AsyncScanJellyfin {
            scan_busy: AtomicBool,
            scan_completed_start: Mutex<Option<SystemTime>>,
            movies: Mutex<Vec<JellyfinLibraryItem>>,
            refresh_count: std::sync::atomic::AtomicUsize,
        }

        #[async_trait]
        impl JellyfinClient for AsyncScanJellyfin {
            fn base_url(&self) -> &str {
                "http://127.0.0.1:8096"
            }
            async fn authenticate_by_name(&self, _: &str, _: &str) -> CoreResult<JellyfinAuthSession> {
                unreachable!()
            }
            async fn resume_items(&self, _: &str, _: &str) -> CoreResult<Vec<JellyfinLibraryItem>> {
                Ok(vec![])
            }
            async fn next_up_items(&self, _: &str, _: &str) -> CoreResult<Vec<JellyfinLibraryItem>> {
                Ok(vec![])
            }
            async fn list_movies(&self, _: &str) -> CoreResult<Vec<JellyfinLibraryItem>> {
                Ok(self.movies.lock().await.clone())
            }
            async fn list_series(&self, _: &str) -> CoreResult<Vec<JellyfinLibraryItem>> {
                Ok(vec![])
            }
            async fn list_series_episodes(
                &self,
                _: &str,
                _: Option<&str>,
                _: &str,
            ) -> CoreResult<Vec<JellyfinLibraryItem>> {
                Ok(vec![])
            }
            async fn get_item_detail(
                &self,
                _: &str,
                _: Option<&str>,
                _: &str,
            ) -> CoreResult<JellyfinItemDetail> {
                unreachable!()
            }
            async fn get_media_segments(&self, _: &str, _: &str) -> CoreResult<Vec<MediaSegment>> {
                Ok(vec![])
            }
            async fn report_playback(&self, _: &str, _: &JellyfinPlaybackReport) -> CoreResult<()> {
                Ok(())
            }
            async fn trigger_library_refresh_safe(&self, _: &str) -> CoreResult<bool> {
                self.refresh_count.fetch_add(1, Ordering::SeqCst);
                self.scan_busy.store(true, Ordering::SeqCst);
                Ok(true)
            }
            async fn library_scan_status(
                &self,
                _: &str,
            ) -> CoreResult<Option<LibraryScanStatus>> {
                Ok(Some(LibraryScanStatus {
                    busy: self.scan_busy.load(Ordering::SeqCst),
                    completed_start: *self.scan_completed_start.lock().await,
                }))
            }
        }

        let radarr = Arc::new(MockRadarr {
            has_file: true,
            queue: Mutex::new(vec![ArrQueueRecord {
                id: 101,
                download_id: Some("AABBCCDD".into()),
                movie_id: Some(9),
                series_id: None,
                episode_id: None,
                tmdb_id: Some(438631),
                tvdb_id: None,
                title: "Dune.2021.2160p".into(),
                media_title: Some("Dune".into()),
                year: Some(2021),
                poster_url: None,
                status: "downloading".into(),
                tracked_download_state: Some("downloading".into()),
                tracked_download_status: Some("ok".into()),
                status_messages: vec![],
                size: 1000.0,
                sizeleft: 50.0,
                timeleft: Some("00:00:05".into()),
            }]),
            deleted_queue_ids: Mutex::new(vec![]),
            deleted_movie_ids: Mutex::new(vec![]),
        });
        let jf = Arc::new(AsyncScanJellyfin {
            scan_busy: AtomicBool::new(false),
            scan_completed_start: Mutex::new(Some(SystemTime::UNIX_EPOCH + Duration::from_secs(10))),
            movies: Mutex::new(vec![]),
            refresh_count: std::sync::atomic::AtomicUsize::new(0),
        });
        let bus = EventBus::new(32);
        let mut rx = bus.subscribe();
        let engine = RequestEngine::new(
            Arc::new(MockTmdb),
            jf.clone(),
            Some(radarr.clone()),
            None,
            None,
            bus,
        );

        // Poll 1: actively downloading
        let dls1 = engine.poll_and_broadcast(Some("jf-tok")).await.unwrap();
        assert_eq!(dls1.len(), 1);
        assert_eq!(dls1[0].request_id, "radarr:101");

        // Radarr imports the file and clears its queue, but Jellyfin hasn't finished scanning yet.
        radarr.queue.lock().await.clear();

        // Poll 2: triggers Jellyfin scan, keeps synthetic importing item, does NOT emit MediaReady yet
        let dls2 = engine.poll_and_broadcast(Some("jf-tok")).await.unwrap();
        assert_eq!(jf.refresh_count.load(Ordering::SeqCst), 1);
        assert!(engine.has_pending_ready().await);
        assert_eq!(dls2.len(), 1);
        assert_eq!(dls2[0].request_id, "importing:movie:438631");
        assert_eq!(dls2[0].status, "importing");
        while let Ok(ev) = rx.try_recv() {
            assert!(!matches!(ev, WsEvent::MediaReady { .. }));
        }

        // Jellyfin finishes scanning and indexes Dune
        jf.movies.lock().await.push(JellyfinLibraryItem {
            genres: vec![],
            id: "jf-dune".into(),
            item_type: "Movie".into(),
            name: "Dune".into(),
            series_name: None,
            series_id: None,
            season_number: None,
            episode_number: None,
            overview: None,
            year: Some(2021),
            tmdb_id: Some(438631),
            tvdb_id: None,
            position_ticks: 0,
            runtime_ticks: 93_000_000_000,
            has_backdrop: true,
        });
        *jf.scan_completed_start.lock().await =
            Some(SystemTime::UNIX_EPOCH + Duration::from_secs(20));
        jf.scan_busy.store(false, Ordering::SeqCst);

        // Poll 3: clears synthetic importing item and emits MediaReady
        let dls3 = engine.poll_and_broadcast(Some("jf-tok")).await.unwrap();
        assert!(dls3.is_empty());
        assert!(!engine.has_pending_ready().await);
        assert!(engine.take_seerr_sync_needed().await);
        let mut saw_ready = false;
        while let Ok(ev) = rx.try_recv() {
            if let WsEvent::MediaReady {
                media_type,
                tmdb_id,
                jellyfin_id,
                title,
            } = ev
            {
                assert_eq!(media_type, MediaType::Movie);
                assert_eq!(tmdb_id, 438631);
                assert_eq!(jellyfin_id, "jf-dune");
                assert_eq!(title, "Dune");
                saw_ready = true;
            }
        }
        assert!(saw_ready);
    }

    #[tokio::test]
    async fn heals_redundant_import_blocked_radarr_queue_item_without_deleting_files() {
        struct RecordingQbit {
            ensured: Mutex<Vec<(String, String)>>,
            recategorized: Mutex<Vec<(Vec<String>, String)>>,
            deleted: Mutex<Vec<String>>,
        }
        #[async_trait]
        impl QbitClient for RecordingQbit {
            async fn list_torrents(&self) -> CoreResult<Vec<QbitTorrentInfo>> {
                Ok(vec![])
            }
            async fn delete_torrents(&self, hashes: &[String], _: bool) -> CoreResult<()> {
                self.deleted.lock().await.extend(hashes.iter().cloned());
                Ok(())
            }
            async fn ensure_category(&self, category: &str, save_path: &str) -> CoreResult<()> {
                self.ensured
                    .lock()
                    .await
                    .push((category.to_string(), save_path.to_string()));
                Ok(())
            }
            async fn set_category(&self, hashes: &[String], category: &str) -> CoreResult<()> {
                self.recategorized
                    .lock()
                    .await
                    .push((hashes.to_vec(), category.to_string()));
                Ok(())
            }
        }

        let radarr = Arc::new(MockRadarr {
            has_file: true,
            queue: Mutex::new(vec![ArrQueueRecord {
                id: 844498984,
                download_id: Some("E504C0E31A1854F83758E5564575E219FE115E13".into()),
                movie_id: Some(9),
                series_id: None,
                episode_id: None,
                tmdb_id: Some(438631),
                tvdb_id: None,
                title: "Dune (2021) [2160p] [YTS]".into(),
                media_title: Some("Dune".into()),
                year: Some(2021),
                poster_url: None,
                status: "completed".into(),
                tracked_download_state: Some("importBlocked".into()),
                tracked_download_status: Some("warning".into()),
                status_messages: vec![
                    "Not a Custom Format upgrade for existing movie file(s). New: [LQ] (0) do not improve on Existing: [DD+, HDR] (3950)".into(),
                ],
                size: 8_394_217_618.0,
                sizeleft: 0.0,
                timeleft: Some("00:00:00".into()),
            }]),
            deleted_queue_ids: Mutex::new(vec![]),
            deleted_movie_ids: Mutex::new(vec![]),
        });
        let qbit = Arc::new(RecordingQbit {
            ensured: Mutex::new(vec![]),
            recategorized: Mutex::new(vec![]),
            deleted: Mutex::new(vec![]),
        });
        let bus = EventBus::new(16);
        let mut rx = bus.subscribe();
        let engine = RequestEngine::new(
            Arc::new(MockTmdb),
            Arc::new(MockJellyfin {
                refresh_called: AtomicBool::new(false),
            }),
            Some(radarr.clone()),
            None,
            Some(qbit.clone()),
            bus,
        );

        let dls = engine.poll_and_broadcast(Some("jf-tok")).await.unwrap();
        assert!(dls.is_empty());
        assert!(engine.take_seerr_sync_needed().await);
        // Queue entry removed with removeFromClient=false, torrent moved to movies-imported, files untouched
        assert_eq!(
            *radarr.deleted_queue_ids.lock().await,
            vec![(844498984, false)]
        );
        assert!(qbit.deleted.lock().await.is_empty());
        assert_eq!(
            *qbit.ensured.lock().await,
            vec![("movies-imported".into(), "/data/torrents/movies".into())]
        );
        assert_eq!(
            *qbit.recategorized.lock().await,
            vec![(
                vec!["e504c0e31a1854f83758e5564575e219fe115e13".into()],
                "movies-imported".into()
            )]
        );
        while let Ok(ev) = rx.try_recv() {
            assert!(!matches!(ev, WsEvent::MediaReady { .. }));
        }
    }

    #[tokio::test]
    async fn genuine_import_blocked_without_existing_file_is_not_mislabeled_as_importing() {
        let radarr = Arc::new(MockRadarr {
            has_file: false,
            queue: Mutex::new(vec![ArrQueueRecord {
                id: 900,
                download_id: Some("DEAD1234".into()),
                movie_id: Some(9),
                series_id: None,
                episode_id: None,
                tmdb_id: Some(438631),
                tvdb_id: None,
                title: "Dune.Bad.Sample".into(),
                media_title: Some("Dune".into()),
                year: Some(2021),
                poster_url: None,
                status: "completed".into(),
                tracked_download_state: Some("importBlocked".into()),
                tracked_download_status: Some("warning".into()),
                status_messages: vec!["No files found are eligible for import".into()],
                size: 1000.0,
                sizeleft: 0.0,
                timeleft: Some("00:00:00".into()),
            }]),
            deleted_queue_ids: Mutex::new(vec![]),
            deleted_movie_ids: Mutex::new(vec![]),
        });
        let engine = RequestEngine::new(
            Arc::new(MockTmdb),
            Arc::new(MockJellyfin {
                refresh_called: AtomicBool::new(false),
            }),
            Some(radarr.clone()),
            None,
            None,
            EventBus::default(),
        );

        let dls = engine.poll_and_broadcast(Some("jf-tok")).await.unwrap();
        assert_eq!(dls.len(), 1);
        assert_eq!(dls[0].status, "import_blocked");
        assert!(radarr.deleted_queue_ids.lock().await.is_empty());
    }
}
