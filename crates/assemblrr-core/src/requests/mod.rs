mod pending;

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Instant;

use assemblrr_protocol::{
    CancelRequestResponse, CreateRequestPayload, CreateRequestResponse, DeleteLibraryResponse,
    DownloadItem, DownloadsResponse, MediaType, RetrySearchPayload, RetrySearchResponse, WsEvent,
};
use tokio::sync::Mutex;

use crate::error::{CoreError, CoreResult};
use crate::events::EventBus;
use crate::services::{
    AddMovieRequest, ArrQueueRecord, JellyfinClient, QbitClient, QbitTorrentInfo, RadarrClient,
    SonarrClient, TmdbClient,
};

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
            MediaType::Tv => self.request_tv(payload.tmdb_id, payload.seasons.as_deref()).await,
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
                sonarr.trigger_series_search(series.id).await?;
                Ok(RetrySearchResponse {
                    triggered: true,
                    message: format!("Triggered Sonarr indexer search for '{}'", series.title),
                })
            }
        }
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
        if let Some(series) = existing.into_iter().find(|s| s.tvdb_id == tvdb_id) {
            let target_seasons: Vec<u32> = match seasons {
                Some(list) if !list.is_empty() => list.to_vec(),
                _ => series
                    .seasons
                    .iter()
                    .filter(|s| s.season_number > 0)
                    .map(|s| s.season_number)
                    .collect(),
            };
            sonarr
                .monitor_seasons_and_search(series.id, &target_seasons)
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

    /// Polls active downloads once, publishes `download.progress`, and when a previously active
    /// download finishes importing, triggers a safe Jellyfin library scan and emits `media.ready`.
    pub async fn poll_and_broadcast(&self, jf_api_key: Option<&str>) -> CoreResult<Vec<DownloadItem>> {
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
}
