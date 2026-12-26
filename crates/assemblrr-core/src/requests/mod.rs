mod pending;

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use assemblrr_protocol::{
    CancelRequestResponse, CreateRequestPayload, CreateRequestResponse, DeleteLibraryResponse,
    DownloadItem, DownloadsResponse, EpisodeRef, MediaType, RetrySearchPayload,
    RetrySearchResponse, WsEvent,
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
    sanitized_hashes: HashSet<String>,
    failed_over_hashes: HashSet<String>,
}

#[derive(Clone)]
struct TrackedDownload {
    media_type: MediaType,
    tmdb_id: Option<u64>,
    tvdb_id: Option<u64>,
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
        for attempt in 0..20 {
            if let Ok(eps) = sonarr.list_episodes(series_id).await {
                if !eps.is_empty() {
                    return eps;
                }
            }
            if attempt < 19 {
                tokio::time::sleep(Duration::from_millis(250)).await;
            }
        }
        vec![]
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
        let series_has_unscoped_queue = queue
            .iter()
            .any(|q| q.series_id == Some(series_id) && q.episode_id.is_none());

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
        let mut fallback_seasons: Vec<(u32, u64, Vec<u64>)> = Vec::new();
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
                let cmd_id = sonarr.trigger_season_search(series_id, season_num).await?;
                triggered_any = true;
                if let Some(cid) = cmd_id {
                    fallback_seasons.push((season_num, cid, missing_aired_ids));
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
                for (season_num, cmd_id, candidate_ids) in fallback_seasons {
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
                    // Give Sonarr a brief moment to push any grabbed release into the queue
                    tokio::time::sleep(Duration::from_secs(2)).await;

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

        // Wait briefly for Sonarr's post-add episode refresh, then run smart search
        let _ = Self::wait_for_sonarr_episodes(sonarr, added.id).await;
        self.smart_search_series(sonarr, added.id, seasons).await?;

        Ok(CreateRequestResponse {
            request_id: format!("tv:{tmdb_id}"),
            media_type: MediaType::Tv,
            tmdb_id,
            status: "requested".to_string(),
            message: format!("Requested '{}' in Sonarr", added.title),
        })
    }

    /// Cancels an active download or pending request cleanly:
    /// - `radarr:<queue_id>` -> `DELETE /api/v3/queue/{id}?removeFromClient=true`
    /// - `sonarr:<queue_id>` -> `DELETE /api/v3/queue/{id}?removeFromClient=true`
    /// - `movie:<tmdb_id>` -> drains matching Radarr queue items & removes movie if no file exists yet
    /// - `tv:<tmdb_id>` -> drains matching Sonarr queue items & removes series if no episode files exist yet
    pub async fn cancel_request(&self, request_id: &str) -> CoreResult<CancelRequestResponse> {
        if request_id.starts_with("pending-") {
            self.cancel_pending(request_id).await?;
            return Ok(CancelRequestResponse {
                request_id: request_id.into(),
                cancelled: true,
                message: "Request cancelled".into(),
            });
        }
        let (kind, raw_id) = request_id.split_once(':').ok_or_else(|| {
            CoreError::Validation(format!(
                "Invalid request id '{request_id}' (expected radarr:<id>, sonarr:<id>, movie:<tmdb_id>, or tv:<tmdb_id>)"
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
                let queue = radarr.get_queue().await.unwrap_or_default();
                let maybe_movie_id = queue
                    .iter()
                    .find(|q| q.id == numeric_id)
                    .and_then(|q| q.movie_id);

                radarr.delete_queue_item(numeric_id, true).await?;

                // If movie has no file on disk yet, remove empty Radarr shell so card flips back to Request
                if let Some(mid) = maybe_movie_id {
                    if let Ok(movies) = radarr.list_movies().await {
                        if let Some(m) = movies.into_iter().find(|m| m.id == mid) {
                            if !m.has_file {
                                let _ = radarr.delete_movie(mid, false).await;
                            }
                        }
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
                sonarr.delete_queue_item(numeric_id, true).await?;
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
                let queue = radarr.get_queue().await.unwrap_or_default();
                for q in queue.iter().filter(|q| q.tmdb_id == Some(numeric_id)) {
                    let _ = radarr.delete_queue_item(q.id, true).await;
                }
                if let Ok(movies) = radarr.list_movies().await {
                    if let Some(m) = movies.into_iter().find(|m| m.tmdb_id == numeric_id) {
                        if !m.has_file {
                            let _ = radarr.delete_movie(m.id, false).await;
                        }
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
                let tvdb = self.tmdb.tv_external_tvdb_id(numeric_id).await.ok().flatten();
                if let Some(tvdb_id) = tvdb {
                    let queue = sonarr.get_queue().await.unwrap_or_default();
                    for q in queue.iter().filter(|q| q.tvdb_id == Some(tvdb_id)) {
                        let _ = sonarr.delete_queue_item(q.id, true).await;
                    }
                    if let Ok(series_list) = sonarr.list_series().await {
                        if let Some(s) = series_list.into_iter().find(|s| s.tvdb_id == tvdb_id) {
                            let has_files = s.seasons.iter().any(|ss| ss.episode_file_count > 0);
                            if !has_files {
                                let _ = sonarr.delete_series(s.id, false).await;
                            } else {
                                // Keep existing files on disk, but unmonitor all pending seasons/episodes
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
                                    let _ = sonarr.unmonitor_seasons(s.id, &pending_seasons).await;
                                }
                                if let Ok(eps) = sonarr.list_episodes(s.id).await {
                                    let pending_ep_ids: Vec<u64> = eps
                                        .into_iter()
                                        .filter(|e| e.monitored && !e.has_file)
                                        .map(|e| e.id)
                                        .collect();
                                    if !pending_ep_ids.is_empty() {
                                        let _ = sonarr
                                            .set_episodes_monitored(&pending_ep_ids, false)
                                            .await;
                                    }
                                }
                            }
                        }
                    }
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

    /// Permanently deletes a downloaded movie or series from disk (via Radarr/Sonarr),
    /// removes its Jellyfin entry, and triggers a safe library refresh.
    pub async fn delete_library_item(
        &self,
        media_type: MediaType,
        tmdb_id: u64,
        jf_token: Option<&str>,
    ) -> CoreResult<DeleteLibraryResponse> {
        let mut removed_any = false;
        let mut label: Option<String> = None;

        match media_type {
            MediaType::Movie => {
                if let Some(radarr) = &self.radarr {
                    let queue = radarr.get_queue().await.unwrap_or_default();
                    for q in queue.iter().filter(|q| q.tmdb_id == Some(tmdb_id)) {
                        let _ = radarr.delete_queue_item(q.id, true).await;
                        removed_any = true;
                    }
                    if let Ok(movies) = radarr.list_movies().await {
                        if let Some(m) = movies.into_iter().find(|m| m.tmdb_id == tmdb_id) {
                            label = Some(m.title.clone());
                            radarr.delete_movie(m.id, true).await?;
                            removed_any = true;
                        }
                    }
                }
                if let Some(tok) = jf_token {
                    if let Ok(jf_movies) = self.jellyfin.list_movies(tok).await {
                        if let Some(found) = jf_movies.into_iter().find(|m| m.tmdb_id == Some(tmdb_id)) {
                            label.get_or_insert(found.name);
                            let _ = self.jellyfin.delete_item(&found.id, tok).await;
                            removed_any = true;
                        }
                    }
                    let _ = self.jellyfin.trigger_library_refresh_safe(tok).await;
                }
            }
            MediaType::Tv => {
                let tvdb = self.tmdb.tv_external_tvdb_id(tmdb_id).await.ok().flatten();
                if let (Some(sonarr), Some(tvdb_id)) = (&self.sonarr, tvdb) {
                    let queue = sonarr.get_queue().await.unwrap_or_default();
                    for q in queue.iter().filter(|q| q.tvdb_id == Some(tvdb_id)) {
                        let _ = sonarr.delete_queue_item(q.id, true).await;
                        removed_any = true;
                    }
                    if let Ok(series_list) = sonarr.list_series().await {
                        if let Some(s) = series_list.into_iter().find(|s| s.tvdb_id == tvdb_id) {
                            label = Some(s.title.clone());
                            sonarr.delete_series(s.id, true).await?;
                            removed_any = true;
                        }
                    }
                }
                if let Some(tok) = jf_token {
                    if let Ok(jf_series) = self.jellyfin.list_series(tok).await {
                        if let Some(found) = jf_series.into_iter().find(|s| {
                            s.tmdb_id == Some(tmdb_id) || (tvdb.is_some() && s.tvdb_id == tvdb)
                        }) {
                            label.get_or_insert(found.name);
                            let _ = self.jellyfin.delete_item(&found.id, tok).await;
                            removed_any = true;
                        }
                    }
                    let _ = self.jellyfin.trigger_library_refresh_safe(tok).await;
                }
            }
        }

        if !removed_any {
            return Err(CoreError::NotFound(format!(
                "Title {tmdb_id} was not found in the library"
            )));
        }

        let message = match label {
            Some(title) => format!("Deleted '{title}' from library"),
            None => "Deleted from library".to_string(),
        };

        Ok(DeleteLibraryResponse {
            media_type,
            tmdb_id,
            deleted: true,
            message,
        })
    }

    pub async fn list_downloads(&self) -> CoreResult<DownloadsResponse> {
        let mut items = Vec::new();
        let now = Instant::now();

        let (radarr_q, sonarr_q, qbit_torrents) = tokio::join!(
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
            async {
                match &self.qbit {
                    Some(q) => q.list_torrents().await.unwrap_or_default(),
                    None => Vec::new(),
                }
            },
        );

        let qbit_by_hash: HashMap<String, QbitTorrentInfo> = qbit_torrents
            .into_iter()
            .map(|t| (t.hash.to_ascii_lowercase(), t))
            .collect();

        let mut tracker = self.tracker.lock().await;
        for rec in &radarr_q {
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

        for rec in &sonarr_q {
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

        Ok(DownloadsResponse { downloads: items })
    }

    /// Polls active downloads once, heals zero-width tracker URLs and stalled 0% grabs,
    /// publishes `download.progress`, and when a previously active download finishes importing,
    /// triggers a safe Jellyfin library scan and emits `media.ready`.
    pub async fn poll_and_broadcast(&self, jf_api_key: Option<&str>) -> CoreResult<Vec<DownloadItem>> {
        self.heal_active_torrents().await;
        let resp = self.list_downloads().await?;
        let current_ids: HashSet<String> =
            resp.downloads.iter().map(|d| d.request_id.clone()).collect();

        let completed: Vec<TrackedDownload> = {
            let mut tracker = self.tracker.lock().await;
            let mut finished = Vec::new();
            tracker.active_ids.retain(|id, info| {
                if current_ids.contains(id) {
                    true
                } else {
                    finished.push(info.clone());
                    false
                }
            });
            for d in &resp.downloads {
                tracker.active_ids.insert(
                    d.request_id.clone(),
                    TrackedDownload {
                        media_type: d.media_type,
                        tmdb_id: d.tmdb_id,
                        tvdb_id: d.tvdb_id,
                    },
                );
            }
            finished
        };

        self.events.publish(WsEvent::DownloadProgress {
            downloads: resp.downloads.clone(),
        });

        if !completed.is_empty() {
            if let Some(tok) = jf_api_key {
                let _ = self.jellyfin.trigger_library_refresh_safe(tok).await;

                // Match newly imported items against Jellyfin library
                let jf_movies = self.jellyfin.list_movies(tok).await.unwrap_or_default();
                let jf_series = self.jellyfin.list_series(tok).await.unwrap_or_default();

                for item in completed {
                    match item.media_type {
                        MediaType::Movie => {
                            if let Some(tmdb) = item.tmdb_id {
                                if let Some(found) =
                                    jf_movies.iter().find(|m| m.tmdb_id == Some(tmdb))
                                {
                                    self.events.publish(WsEvent::MediaReady {
                                        media_type: MediaType::Movie,
                                        tmdb_id: tmdb,
                                        jellyfin_id: found.id.clone(),
                                        title: found.name.clone(),
                                    });
                                }
                            }
                        }
                        MediaType::Tv => {
                            if let Some(found) = jf_series.iter().find(|s| {
                                (item.tvdb_id.is_some() && s.tvdb_id == item.tvdb_id)
                                    || (item.tmdb_id.is_some() && s.tmdb_id == item.tmdb_id)
                            }) {
                                self.events.publish(WsEvent::MediaReady {
                                    media_type: MediaType::Tv,
                                    tmdb_id: found.tmdb_id.or(item.tmdb_id).unwrap_or(0),
                                    jellyfin_id: found.id.clone(),
                                    title: found.name.clone(),
                                });
                            }
                        }
                    }
                }
            }
        }

        Ok(resp.downloads)
    }

    async fn heal_active_torrents(&self) {
        let Some(qbit) = &self.qbit else {
            return;
        };
        let Ok(torrents) = qbit.list_torrents().await else {
            return;
        };
        if torrents.is_empty() {
            return;
        }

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

        let now_unix = now_unix_secs();
        let threshold = stalled_grab_threshold_secs();

        // 1. Repair zero-width obfuscated tracker URLs once per active torrent hash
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

        // 2. Auto-failover 0%-progress / 0-seed stalled grabs: blocklist + trigger replacement search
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
                let should_act = self.tracker.lock().await.failed_over_hashes.insert(hash);
                if !should_act {
                    continue;
                }
                warn!(
                    "Auto-failing over stalled 0% Sonarr grab '{}' (queue id {}, {}s at 0 seeds); blocklisting and re-searching",
                    rec.title,
                    rec.id,
                    now_unix - t.added_on
                );
                if sonarr
                    .delete_queue_item_with_options(rec.id, true, true)
                    .await
                    .is_ok()
                {
                    if let Some(ep_id) = rec.episode_id {
                        let _ = sonarr.trigger_episode_search(&[ep_id]).await;
                    } else if let Some(series_id) = rec.series_id {
                        let _ = self.smart_search_series(sonarr, series_id, None).await;
                    }
                }
            }
        }
    }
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
    let arr_importing = queue_record_is_importing(rec);

    if let (Some(t), false) = (live_qbit, arr_importing) {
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

    let status = if arr_importing {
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

pub fn queue_record_is_importing(rec: &ArrQueueRecord) -> bool {
    let state = rec
        .tracked_download_state
        .as_deref()
        .unwrap_or("")
        .to_ascii_lowercase();
    let status = rec.status.to_ascii_lowercase();
    matches!(
        state.as_str(),
        "importpending" | "importing" | "importblocked"
    ) || (status == "completed" && rec.sizeleft <= 0.0)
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
        async fn trigger_library_refresh_safe(&self, _: &str) -> CoreResult<bool> {
            self.refresh_called.store(true, Ordering::SeqCst);
            Ok(true)
        }
    }

    struct MockRadarr {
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
                monitored: true,
                has_file: false,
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
    }

    #[async_trait]
    impl QbitClient for MockQbit {
        async fn list_torrents(&self) -> CoreResult<Vec<QbitTorrentInfo>> {
            Ok(self.torrents.clone())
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
            queue: Mutex::new(vec![ArrQueueRecord {
                id: 99,
                download_id: Some("E9369A1989ACA7CEC91E19AC66C24D340019384C".into()),
                movie_id: Some(9),
                series_id: None,
                episode_id: None,
                tmdb_id: Some(438631),
                tvdb_id: None,
                title: "Dune.2021.2160p".into(),
                status: "queued".into(),
                tracked_download_state: Some("downloading".into()),
                size: 0.0,
                sizeleft: 0.0,
                timeleft: None,
            }]),
            deleted_queue_ids: Mutex::new(vec![]),
            deleted_movie_ids: Mutex::new(vec![]),
        });
        let qbit = Arc::new(MockQbit {
            torrents: vec![QbitTorrentInfo {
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
            }],
        });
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
    async fn cancels_radarr_queue_item_and_removes_empty_movie_shell() {
        let radarr = Arc::new(MockRadarr {
            queue: Mutex::new(vec![ArrQueueRecord {
                id: 77,
                download_id: None,
                movie_id: Some(9),
                series_id: None,
                episode_id: None,
                tmdb_id: Some(438631),
                tvdb_id: None,
                title: "Dune.2021.2160p".into(),
                status: "downloading".into(),
                tracked_download_state: Some("downloading".into()),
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

        let res = engine.cancel_request("radarr:77").await.unwrap();
        assert!(res.cancelled);
        assert_eq!(*radarr.deleted_queue_ids.lock().await, vec![(77, true)]);
        assert_eq!(*radarr.deleted_movie_ids.lock().await, vec![9]);
    }

    #[tokio::test]
    async fn poll_detects_import_completion_triggers_jellyfin_scan_and_emits_media_ready() {
        let radarr = Arc::new(MockRadarr {
            queue: Mutex::new(vec![ArrQueueRecord {
                id: 88,
                download_id: None,
                movie_id: Some(9),
                series_id: None,
                episode_id: None,
                tmdb_id: Some(438631),
                tvdb_id: None,
                title: "Dune".into(),
                status: "downloading".into(),
                tracked_download_state: Some("downloading".into()),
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

    struct MockSonarrTv {
        series: Mutex<Vec<SonarrSeries>>,
        episodes: Mutex<Vec<SonarrEpisode>>,
        queue: Mutex<Vec<ArrQueueRecord>>,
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
            let season1_monitored = seasons.map(|s| s.contains(&1)).unwrap_or(true);
            let added = SonarrSeries {
                id: 7,
                tmdb_id: Some(1234),
                tvdb_id: 11234,
                title: "Harry Potter".into(),
                // Mirror Sonarr v4 behavior: adding with 0 monitored seasons leaves series.monitored=false
                monitored: season1_monitored,
                seasons: vec![SonarrSeason {
                    season_number: 1,
                    monitored: season1_monitored,
                    episode_file_count: 0,
                    episode_count: 2,
                }],
            };
            self.series.lock().await.push(added.clone());
            // Mirror Sonarr behavior: episodes inherit season monitored flag on add
            let mut eps = self.episodes.lock().await;
            for e in eps.iter_mut() {
                e.monitored = season1_monitored;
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
        async fn delete_series(&self, _: u64, _: bool) -> CoreResult<()> {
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
            status: "downloading".into(),
            tracked_download_state: Some("downloading".into()),
            size: 3_000_000_000.0,
            sizeleft: 3_000_000_000.0,
            timeleft: None,
        });
        let qbit = Arc::new(MockQbit {
            torrents: vec![QbitTorrentInfo {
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
            }],
        });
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
}
