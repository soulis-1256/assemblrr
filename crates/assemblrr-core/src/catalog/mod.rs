use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use assemblrr_protocol::{
    AvailabilityState, CastMember, CatalogHomeResponse, CatalogItem, CatalogRow,
    CatalogSearchResponse, DownloadProgress, EpisodeInfo, MediaType, MovieDetailResponse,
    RequestDiagnostics, SeasonInfo, TvDetailResponse,
};

use crate::error::{CoreError, CoreResult};
use crate::requests::{
    compute_percent, episode_has_aired, map_qbit_state, parse_eta_seconds,
    queue_record_is_import_blocked, queue_record_is_importing,
};
use crate::services::tmdb::{
    tmdb_backdrop_url, tmdb_poster_url, tmdb_profile_url, tmdb_still_url,
};
use crate::services::{
    ArrQueueRecord, JellyfinClient, JellyfinLibraryItem, QbitClient, QbitTorrentInfo, RadarrClient,
    RadarrMovie, SonarrClient, SonarrEpisode, SonarrSeries, TmdbClient, TmdbSummary,
};

pub struct CatalogEngine {
    tmdb: Arc<dyn TmdbClient>,
    jellyfin: Arc<dyn JellyfinClient>,
    radarr: Option<Arc<dyn RadarrClient>>,
    sonarr: Option<Arc<dyn SonarrClient>>,
    qbit: Option<Arc<dyn QbitClient>>,
    media_base_url: Option<String>,
    /// Session cache of Seerr/TMDB fallback backdrop URLs for Jellyfin library
    /// items that do not have a local backdrop image stored.
    backdrop_cache: tokio::sync::RwLock<HashMap<(MediaType, u64), Option<String>>>,
}

struct LibrarySnapshot {
    jf_movies: Vec<JellyfinLibraryItem>,
    jf_movies_by_tmdb: HashMap<u64, JellyfinLibraryItem>,
    jf_series_by_id: HashMap<String, JellyfinLibraryItem>,
    jf_series_by_tmdb: HashMap<u64, JellyfinLibraryItem>,
    jf_series_by_tvdb: HashMap<u64, JellyfinLibraryItem>,
    radarr_movies_by_tmdb: HashMap<u64, RadarrMovie>,
    radarr_queue_by_tmdb: HashMap<u64, ArrQueueRecord>,
    sonarr_series_by_tvdb: HashMap<u64, SonarrSeries>,
    sonarr_queue_by_tvdb: HashMap<u64, Vec<ArrQueueRecord>>,
    qbit_by_hash: HashMap<String, QbitTorrentInfo>,
}

impl CatalogEngine {
    pub fn new(
        tmdb: Arc<dyn TmdbClient>,
        jellyfin: Arc<dyn JellyfinClient>,
        radarr: Option<Arc<dyn RadarrClient>>,
        sonarr: Option<Arc<dyn SonarrClient>>,
        qbit: Option<Arc<dyn QbitClient>>,
    ) -> Self {
        Self {
            tmdb,
            jellyfin,
            radarr,
            sonarr,
            qbit,
            media_base_url: None,
            backdrop_cache: tokio::sync::RwLock::new(HashMap::new()),
        }
    }

    /// Overrides the Jellyfin base URL embedded in returned artwork URLs (e.g.
    /// the daemon's single-port media proxy origin for remote clients).
    pub fn with_media_base_url(mut self, base_url: impl Into<String>) -> Self {
        let trimmed = base_url.into().trim_end_matches('/').to_string();
        if !trimmed.is_empty() {
            self.media_base_url = Some(trimmed);
        }
        self
    }

    fn media_base_url(&self) -> &str {
        self.media_base_url
            .as_deref()
            .unwrap_or_else(|| self.jellyfin.base_url())
    }

    /// Resolves TMDB/Seerr fallback backdrops for Jellyfin items that lack a
    /// local backdrop image, reusing discovery rows first and caching any
    /// detail lookups for the lifetime of the daemon process.
    async fn populate_missing_backdrops(&self, rows: &mut [CatalogRow]) {
        const DISCOVERY_IDS: &[&str] = &[
            "trending_movies",
            "trending_tv",
            "popular_movies",
            "popular_tv",
        ];
        const JELLYFIN_IDS: &[&str] = &["continue_watching", "next_up", "in_library"];
        const MAX_FETCH_PER_HOME: usize = 16;

        let mut known: HashMap<(MediaType, u64), String> = HashMap::new();
        for row in rows.iter().filter(|r| DISCOVERY_IDS.contains(&r.id.as_str())) {
            for item in &row.items {
                if item.tmdb_id > 0 {
                    if let Some(url) = item.backdrop_url.as_ref().filter(|u| !u.is_empty()) {
                        known
                            .entry((item.media_type, item.tmdb_id))
                            .or_insert_with(|| url.clone());
                    }
                }
            }
        }

        if !known.is_empty() {
            let mut cache = self.backdrop_cache.write().await;
            for (key, url) in &known {
                cache.insert(*key, Some(url.clone()));
            }
        }

        let mut missing: Vec<(MediaType, u64)> = Vec::new();
        let mut seen: HashSet<(MediaType, u64)> = HashSet::new();
        {
            let cache = self.backdrop_cache.read().await;
            for row in rows.iter().filter(|r| JELLYFIN_IDS.contains(&r.id.as_str())) {
                for item in &row.items {
                    if item.backdrop_url.is_some() || item.tmdb_id == 0 {
                        continue;
                    }
                    let key = (item.media_type, item.tmdb_id);
                    if known.contains_key(&key) || cache.contains_key(&key) {
                        continue;
                    }
                    if seen.insert(key) && missing.len() < MAX_FETCH_PER_HOME {
                        missing.push(key);
                    }
                }
            }
        }

        if !missing.is_empty() {
            let mut join_set = tokio::task::JoinSet::new();
            for (media_type, tmdb_id) in missing {
                let tmdb = Arc::clone(&self.tmdb);
                join_set.spawn(async move {
                    let result = match media_type {
                        MediaType::Movie => tmdb
                            .movie_detail(tmdb_id)
                            .await
                            .map(|d| tmdb_backdrop_url(d.backdrop_path.as_deref())),
                        MediaType::Tv => tmdb
                            .tv_detail(tmdb_id)
                            .await
                            .map(|d| tmdb_backdrop_url(d.backdrop_path.as_deref())),
                    };
                    ((media_type, tmdb_id), result)
                });
            }

            let mut fetched: Vec<((MediaType, u64), Option<String>)> = Vec::new();
            while let Some(joined) = join_set.join_next().await {
                if let Ok((key, Ok(backdrop))) = joined {
                    fetched.push((key, backdrop));
                }
            }
            if !fetched.is_empty() {
                let mut cache = self.backdrop_cache.write().await;
                for (key, backdrop) in fetched {
                    cache.insert(key, backdrop);
                }
            }
        }

        let cache = self.backdrop_cache.read().await;
        for row in rows
            .iter_mut()
            .filter(|r| JELLYFIN_IDS.contains(&r.id.as_str()))
        {
            for item in &mut row.items {
                if item.backdrop_url.is_none() && item.tmdb_id > 0 {
                    let key = (item.media_type, item.tmdb_id);
                    if let Some(url) = known.get(&key) {
                        item.backdrop_url = Some(url.clone());
                    } else if let Some(Some(url)) = cache.get(&key) {
                        item.backdrop_url = Some(url.clone());
                    }
                }
            }
        }
    }

    async fn snapshot(&self, jf_token: Option<&str>) -> CoreResult<LibrarySnapshot> {
        let mut snap = LibrarySnapshot {
            jf_movies: Vec::new(),
            jf_movies_by_tmdb: HashMap::new(),
            jf_series_by_id: HashMap::new(),
            jf_series_by_tmdb: HashMap::new(),
            jf_series_by_tvdb: HashMap::new(),
            radarr_movies_by_tmdb: HashMap::new(),
            radarr_queue_by_tmdb: HashMap::new(),
            sonarr_series_by_tvdb: HashMap::new(),
            sonarr_queue_by_tvdb: HashMap::new(),
            qbit_by_hash: HashMap::new(),
        };

        if let Some(tok) = jf_token {
            let (movies, series) = tokio::join!(
                self.jellyfin.list_movies(tok),
                self.jellyfin.list_series(tok),
            );
            match movies {
                Ok(list) => {
                    for m in list {
                        if let Some(tmdb) = m.tmdb_id {
                            snap.jf_movies_by_tmdb.insert(tmdb, m.clone());
                        }
                        snap.jf_movies.push(m);
                    }
                }
                Err(err @ CoreError::Unauthorized(_)) => return Err(err),
                Err(_) => {}
            }
            match series {
                Ok(list) => {
                    for s in list {
                        snap.jf_series_by_id.insert(s.id.clone(), s.clone());
                        if let Some(tmdb) = s.tmdb_id {
                            snap.jf_series_by_tmdb.insert(tmdb, s.clone());
                        }
                        if let Some(tvdb) = s.tvdb_id {
                            snap.jf_series_by_tvdb.insert(tvdb, s);
                        }
                    }
                }
                Err(err @ CoreError::Unauthorized(_)) => return Err(err),
                Err(_) => {}
            }
        }

        if let Some(radarr) = &self.radarr {
            let (movies, queue) = tokio::join!(radarr.list_movies(), radarr.get_queue());
            if let Ok(list) = movies {
                for m in list {
                    snap.radarr_movies_by_tmdb.insert(m.tmdb_id, m);
                }
            }
            if let Ok(q) = queue {
                for rec in q {
                    let tmdb = rec.tmdb_id.or_else(|| {
                        rec.movie_id.and_then(|mid| {
                            snap.radarr_movies_by_tmdb
                                .values()
                                .find(|m| m.id == mid)
                                .map(|m| m.tmdb_id)
                        })
                    });
                    if let Some(id) = tmdb {
                        snap.radarr_queue_by_tmdb.insert(id, rec);
                    }
                }
            }
        }

        if let Some(sonarr) = &self.sonarr {
            let (series, queue) = tokio::join!(sonarr.list_series(), sonarr.get_queue());
            if let Ok(list) = series {
                for s in list {
                    // Backfill TMDB index for Jellyfin series that only carry a TVDB ProviderId.
                    if let Some(tmdb) = s.tmdb_id {
                        if !snap.jf_series_by_tmdb.contains_key(&tmdb) {
                            if let Some(jf_s) = snap.jf_series_by_tvdb.get(&s.tvdb_id).cloned() {
                                snap.jf_series_by_tmdb.insert(tmdb, jf_s);
                            }
                        }
                    }
                    snap.sonarr_series_by_tvdb.insert(s.tvdb_id, s);
                }
            }
            if let Ok(q) = queue {
                for rec in q {
                    let tvdb = rec.tvdb_id.or_else(|| {
                        rec.series_id.and_then(|sid| {
                            snap.sonarr_series_by_tvdb
                                .values()
                                .find(|s| s.id == sid)
                                .map(|s| s.tvdb_id)
                        })
                    });
                    if let Some(id) = tvdb {
                        snap.sonarr_queue_by_tvdb.entry(id).or_default().push(rec);
                    }
                }
            }
        }

        if let Some(qbit) = &self.qbit {
            if let Ok(list) = qbit.list_torrents().await {
                for t in list {
                    snap.qbit_by_hash.insert(t.hash.to_ascii_lowercase(), t);
                }
            }
        }

        Ok(snap)
    }

    pub async fn home(
        &self,
        user_id: Option<&str>,
        jf_token: Option<&str>,
    ) -> CoreResult<CatalogHomeResponse> {
        let (snap, trending_movies, trending_tv, popular_movies, popular_tv) = tokio::join!(
            self.snapshot(jf_token),
            self.tmdb.trending_movies(),
            self.tmdb.trending_tv(),
            self.tmdb.popular_movies(),
            self.tmdb.popular_tv(),
        );
        let snap = snap?;

        let mut rows = Vec::new();

        // 1. Continue Watching & Next Up from Jellyfin (when logged in)
        if let (Some(uid), Some(tok)) = (user_id, jf_token) {
            let (resume, next_up) = tokio::join!(
                self.jellyfin.resume_items(uid, tok),
                self.jellyfin.next_up_items(uid, tok),
            );
            match resume {
                Ok(items) if !items.is_empty() => {
                    rows.push(CatalogRow {
                        id: "continue_watching".to_string(),
                        title: "Continue Watching".to_string(),
                        items: items
                            .into_iter()
                            .map(|item| {
                                jellyfin_item_to_catalog_item(
                                    &item,
                                    self.media_base_url(),
                                    Some(&snap),
                                )
                            })
                            .collect(),
                    });
                }
                Ok(_) => {}
                Err(err @ CoreError::Unauthorized(_)) => return Err(err),
                Err(_) => {}
            }
            match next_up {
                Ok(items) if !items.is_empty() => {
                    rows.push(CatalogRow {
                        id: "next_up".to_string(),
                        title: "Next Up".to_string(),
                        items: items
                            .into_iter()
                            .map(|item| {
                                jellyfin_item_to_catalog_item(
                                    &item,
                                    self.media_base_url(),
                                    Some(&snap),
                                )
                            })
                            .collect(),
                    });
                }
                Ok(_) => {}
                Err(err @ CoreError::Unauthorized(_)) => return Err(err),
                Err(_) => {}
            }
        }

        // 2. Local Library row (surfaces immediately playable Jellyfin items even before searching)
        let mut library_items: Vec<CatalogItem> = Vec::new();
        for m in &snap.jf_movies {
            library_items.push(jellyfin_item_to_catalog_item(
                m,
                self.media_base_url(),
                Some(&snap),
            ));
        }
        for s in snap.jf_series_by_id.values() {
            library_items.push(jellyfin_item_to_catalog_item(
                s,
                self.media_base_url(),
                Some(&snap),
            ));
        }
        if !library_items.is_empty() {
            library_items.sort_by(|a, b| a.title.cmp(&b.title));
            rows.push(CatalogRow {
                id: "in_library".to_string(),
                title: "In Your Library".to_string(),
                items: library_items,
            });
        }

        let first_discovery_err = [&trending_movies, &trending_tv, &popular_movies, &popular_tv]
            .iter()
            .find_map(|res| res.as_ref().err().map(ToString::to_string));

        let tm_items: Vec<CatalogItem> = trending_movies
            .unwrap_or_default()
            .into_iter()
            .map(|s| merge_summary(&s, &snap, None))
            .collect();
        if !tm_items.is_empty() {
            rows.push(CatalogRow {
                id: "trending_movies".to_string(),
                title: "Trending Movies".to_string(),
                items: tm_items,
            });
        }

        let tv_items: Vec<CatalogItem> = trending_tv
            .unwrap_or_default()
            .into_iter()
            .map(|s| merge_summary(&s, &snap, None))
            .collect();
        if !tv_items.is_empty() {
            rows.push(CatalogRow {
                id: "trending_tv".to_string(),
                title: "Trending Shows".to_string(),
                items: tv_items,
            });
        }

        let pm_items: Vec<CatalogItem> = popular_movies
            .unwrap_or_default()
            .into_iter()
            .map(|s| merge_summary(&s, &snap, None))
            .collect();
        if !pm_items.is_empty() {
            rows.push(CatalogRow {
                id: "popular_movies".to_string(),
                title: "Popular Movies".to_string(),
                items: pm_items,
            });
        }

        let ptv_items: Vec<CatalogItem> = popular_tv
            .unwrap_or_default()
            .into_iter()
            .map(|s| merge_summary(&s, &snap, None))
            .collect();
        if !ptv_items.is_empty() {
            rows.push(CatalogRow {
                id: "popular_tv".to_string(),
                title: "Popular Shows".to_string(),
                items: ptv_items,
            });
        }

        if rows.is_empty() {
            if let Some(msg) = first_discovery_err {
                return Err(crate::error::CoreError::Upstream {
                    service: "discovery".to_string(),
                    message: msg,
                });
            }
        }

        self.populate_missing_backdrops(&mut rows).await;

        let hero = rows
            .iter()
            .find(|r| r.id == "trending_movies" || r.id == "trending_tv" || r.id == "in_library")
            .and_then(|r| r.items.first().cloned());

        Ok(CatalogHomeResponse { hero, rows })
    }

    pub async fn search(
        &self,
        query: &str,
        jf_token: Option<&str>,
    ) -> CoreResult<CatalogSearchResponse> {
        let trimmed = query.trim();
        if trimmed.is_empty() {
            return Ok(CatalogSearchResponse {
                query: String::new(),
                results: Vec::new(),
            });
        }
        let (snap, tmdb_results) =
            tokio::join!(self.snapshot(jf_token), self.tmdb.search_multi(trimmed));
        let snap = snap?;
        let tmdb_results = tmdb_results?;

        let mut results = Vec::with_capacity(tmdb_results.len());
        for summary in &tmdb_results {
            // For TV search results not directly matched in Jellyfin by tmdbId, resolve tvdbId
            // for top items when Sonarr has active series/queue entries.
            let tvdb_id = if summary.media_type == MediaType::Tv
                && (!snap.sonarr_series_by_tvdb.is_empty() || !snap.sonarr_queue_by_tvdb.is_empty())
            {
                self.tmdb
                    .tv_external_tvdb_id(summary.tmdb_id)
                    .await
                    .ok()
                    .flatten()
            } else {
                None
            };
            results.push(merge_summary(summary, &snap, tvdb_id));
        }

        Ok(CatalogSearchResponse {
            query: trimmed.to_string(),
            results,
        })
    }

    pub async fn movie_detail(
        &self,
        tmdb_id: u64,
        jf_token: Option<&str>,
    ) -> CoreResult<MovieDetailResponse> {
        let (detail, snap) = tokio::join!(self.tmdb.movie_detail(tmdb_id), self.snapshot(jf_token));
        let snap = snap?;
        let detail = detail?;

        let (availability, jellyfin_id, resume_ticks, runtime_ticks, download) =
            resolve_movie_state(tmdb_id, &snap);

        let diagnostics = self
            .compute_movie_diagnostics(availability, snap.radarr_movies_by_tmdb.get(&tmdb_id))
            .await;

        Ok(MovieDetailResponse {
            tmdb_id: detail.tmdb_id,
            title: detail.title,
            tagline: detail.tagline,
            overview: detail.overview,
            year: detail.year,
            runtime_minutes: detail.runtime_minutes,
            rating: detail.rating,
            genres: detail.genres,
            poster_url: tmdb_poster_url(detail.poster_path.as_deref()),
            backdrop_url: tmdb_backdrop_url(detail.backdrop_path.as_deref()),
            cast: detail
                .cast
                .into_iter()
                .map(|c| CastMember {
                    name: c.name,
                    character: c.character,
                    profile_url: tmdb_profile_url(c.profile_path.as_deref()),
                })
                .collect(),
            availability,
            jellyfin_id,
            resume_position_ticks: resume_ticks,
            runtime_ticks,
            download,
            diagnostics,
        })
    }

    pub async fn tv_detail(
        &self,
        tmdb_id: u64,
        user_id: Option<&str>,
        jf_token: Option<&str>,
    ) -> CoreResult<TvDetailResponse> {
        let (detail, snap) = tokio::join!(self.tmdb.tv_detail(tmdb_id), self.snapshot(jf_token));
        let snap = snap?;
        let detail = detail?;

        let tvdb_id = match detail.tvdb_id {
            Some(id) => Some(id),
            None => self.tmdb.tv_external_tvdb_id(tmdb_id).await.ok().flatten(),
        };

        let jf_series = snap
            .jf_series_by_tmdb
            .get(&tmdb_id)
            .or_else(|| tvdb_id.and_then(|tvdb| snap.jf_series_by_tvdb.get(&tvdb)));

        let jf_episodes: Vec<JellyfinLibraryItem> = match (jf_series, jf_token) {
            (Some(series), Some(tok)) => {
                match self
                    .jellyfin
                    .list_series_episodes(&series.id, user_id, tok)
                    .await
                {
                    Ok(eps) => eps,
                    Err(err @ CoreError::Unauthorized(_)) => return Err(err),
                    Err(_) => Vec::new(),
                }
            }
            _ => Vec::new(),
        };

        let mut ep_by_se: HashMap<(u32, u32), &JellyfinLibraryItem> = HashMap::new();
        for ep in &jf_episodes {
            if let (Some(s), Some(e)) = (ep.season_number, ep.episode_number) {
                ep_by_se.insert((s, e), ep);
            }
        }

        let sonarr_series = tvdb_id.and_then(|id| snap.sonarr_series_by_tvdb.get(&id));
        let sonarr_episodes: Vec<SonarrEpisode> = match (&self.sonarr, sonarr_series) {
            (Some(sonarr), Some(series)) => sonarr.list_episodes(series.id).await.unwrap_or_default(),
            _ => Vec::new(),
        };
        let sonarr_ep_by_se: HashMap<(u32, u32), &SonarrEpisode> = sonarr_episodes
            .iter()
            .map(|e| ((e.season_number, e.episode_number), e))
            .collect();

        let sonarr_queue_items: &[ArrQueueRecord] = tvdb_id
            .and_then(|id| snap.sonarr_queue_by_tvdb.get(&id))
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        let sonarr_queue = sonarr_queue_items.first();
        let download = sonarr_queue.map(|q| queue_to_progress("sonarr", q, &snap.qbit_by_hash));

        let queue_by_ep_id: HashMap<u64, &ArrQueueRecord> = sonarr_queue_items
            .iter()
            .filter_map(|q| q.episode_id.map(|eid| (eid, q)))
            .collect();
        let unscoped_series_queue = sonarr_queue_items.iter().find(|q| q.episode_id.is_none());

        // Fetch TMDB episode lists for up to first 6 seasons (keeps detail response snappy)
        let mut seasons = Vec::with_capacity(detail.seasons.len());
        let mut any_available = false;
        let mut all_available = !detail.seasons.is_empty();
        let mut first_playable_episode_id: Option<String> = None;

        for (idx, s) in detail.seasons.iter().enumerate() {
            let tmdb_eps = if idx < 6 {
                self.tmdb
                    .tv_season_episodes(tmdb_id, s.season_number)
                    .await
                    .unwrap_or_default()
            } else {
                Vec::new()
            };

            let sonarr_season = sonarr_series
                .and_then(|ss| ss.seasons.iter().find(|ss_s| ss_s.season_number == s.season_number));
            let season_monitored = sonarr_season.map(|ss| ss.monitored).unwrap_or(false);

            let mut episodes = Vec::new();
            let mut available_count = 0u32;
            let mut any_ep_requested = false;
            let mut season_queue: Option<&ArrQueueRecord> = None;

            if !tmdb_eps.is_empty() {
                for ep in tmdb_eps {
                    let jf_ep = ep_by_se.get(&(ep.season_number, ep.episode_number)).copied();
                    let sonarr_ep = sonarr_ep_by_se
                        .get(&(ep.season_number, ep.episode_number))
                        .copied();
                    let ep_monitored = match sonarr_ep {
                        Some(se) => se.monitored,
                        None => season_monitored,
                    };
                    let ep_queue = sonarr_ep
                        .and_then(|se| queue_by_ep_id.get(&se.id).copied())
                        .or(if ep_monitored {
                            unscoped_series_queue
                        } else {
                            None
                        });
                    if season_queue.is_none() && ep_queue.is_some() {
                        season_queue = ep_queue;
                    }
                    let ep_download =
                        ep_queue.map(|q| queue_to_progress("sonarr", q, &snap.qbit_by_hash));

                    let ep_avail = if jf_ep.is_some() {
                        available_count += 1;
                        if first_playable_episode_id.is_none() {
                            first_playable_episode_id = jf_ep.map(|j| j.id.clone());
                        }
                        AvailabilityState::Available
                    } else if let Some(dl) = &ep_download {
                        if dl.status.eq_ignore_ascii_case("importing") {
                            AvailabilityState::Importing
                        } else {
                            AvailabilityState::Downloading
                        }
                    } else if ep_monitored {
                        any_ep_requested = true;
                        AvailabilityState::Requested
                    } else {
                        AvailabilityState::NotInLibrary
                    };

                    let air_date = ep.air_date.or_else(|| {
                        sonarr_ep
                            .and_then(|se| se.air_date_utc.as_deref())
                            .and_then(|s| s.get(..10))
                            .map(ToOwned::to_owned)
                    });

                    episodes.push(EpisodeInfo {
                        season_number: ep.season_number,
                        episode_number: ep.episode_number,
                        title: ep.name,
                        overview: ep.overview,
                        still_url: tmdb_still_url(ep.still_path.as_deref()),
                        air_date,
                        availability: ep_avail,
                        jellyfin_id: jf_ep.map(|j| j.id.clone()),
                        resume_position_ticks: jf_ep.map(|j| j.position_ticks),
                        runtime_ticks: jf_ep.map(|j| j.runtime_ticks),
                        download: ep_download,
                    });
                }
            } else {
                // Count directly from Jellyfin if season episodes weren't fetched from TMDB
                available_count = jf_episodes
                    .iter()
                    .filter(|ep| ep.season_number == Some(s.season_number))
                    .count() as u32;
                if first_playable_episode_id.is_none() {
                    first_playable_episode_id = jf_episodes
                        .iter()
                        .find(|ep| ep.season_number == Some(s.season_number))
                        .map(|ep| ep.id.clone());
                }
                any_ep_requested = sonarr_episodes.iter().any(|e| {
                    e.season_number == s.season_number && e.monitored && !e.has_file
                });
                season_queue = sonarr_episodes
                    .iter()
                    .filter(|e| e.season_number == s.season_number)
                    .find_map(|e| queue_by_ep_id.get(&e.id).copied())
                    .or(if season_monitored || any_ep_requested {
                        unscoped_series_queue
                    } else {
                        None
                    });
            }

            let total_ep_count = s.episode_count.max(episodes.len() as u32);
            let season_state = compute_season_availability(
                available_count,
                total_ep_count,
                season_monitored || any_ep_requested,
                season_queue,
            );
            if available_count > 0 {
                any_available = true;
            }
            if season_state != AvailabilityState::Available {
                all_available = false;
            }

            seasons.push(SeasonInfo {
                season_number: s.season_number,
                name: s.name.clone(),
                episode_count: total_ep_count,
                available_count,
                monitored: season_monitored,
                availability: season_state,
                poster_url: tmdb_poster_url(s.poster_path.as_deref()),
                episodes,
            });
        }

        // Prefer an in-progress episode as primary play target, otherwise first playable episode
        let play_jellyfin_id = jf_episodes
            .iter()
            .find(|e| e.position_ticks > 0)
            .map(|e| e.id.clone())
            .or(first_playable_episode_id);

        let any_season_requested = seasons
            .iter()
            .any(|s| s.availability == AvailabilityState::Requested);
        let any_monitored_episode = sonarr_episodes.iter().any(|e| e.monitored && !e.has_file);

        let overall_availability = if all_available && any_available {
            AvailabilityState::Available
        } else if any_available {
            AvailabilityState::PartiallyAvailable
        } else if let Some(q) = sonarr_queue {
            if queue_record_is_importing(q) {
                AvailabilityState::Importing
            } else {
                AvailabilityState::Downloading
            }
        } else if any_season_requested
            || any_monitored_episode
            || sonarr_series.map(|s| s.monitored).unwrap_or(false)
        {
            AvailabilityState::Requested
        } else {
            AvailabilityState::NotInLibrary
        };

        let diagnostics = self
            .compute_tv_diagnostics(
                overall_availability,
                any_season_requested || any_monitored_episode,
                sonarr_series.map(|s| s.id),
                &sonarr_episodes,
            )
            .await;

        Ok(TvDetailResponse {
            tmdb_id: detail.tmdb_id,
            tvdb_id,
            title: detail.title,
            tagline: detail.tagline,
            overview: detail.overview,
            year: detail.year,
            rating: detail.rating,
            genres: detail.genres,
            poster_url: tmdb_poster_url(detail.poster_path.as_deref()),
            backdrop_url: tmdb_backdrop_url(detail.backdrop_path.as_deref()),
            cast: detail
                .cast
                .into_iter()
                .map(|c| CastMember {
                    name: c.name,
                    character: c.character,
                    profile_url: tmdb_profile_url(c.profile_path.as_deref()),
                })
                .collect(),
            availability: overall_availability,
            jellyfin_series_id: jf_series.map(|s| s.id.clone()),
            play_jellyfin_id,
            download,
            diagnostics,
            seasons,
        })
    }

    async fn compute_movie_diagnostics(
        &self,
        availability: AvailabilityState,
        radarr_movie: Option<&RadarrMovie>,
    ) -> Option<RequestDiagnostics> {
        if !matches!(
            availability,
            AvailabilityState::Requested | AvailabilityState::NotInLibrary
        ) {
            return None;
        }
        let Some(radarr) = &self.radarr else {
            return Some(RequestDiagnostics {
                state: "blocked".to_string(),
                summary: "Radarr is not configured yet — complete Stack Setup first.".to_string(),
                warnings: vec!["Radarr API key missing".to_string()],
                indexer_count: 0,
                download_client_count: 0,
                searching: false,
                can_retry_search: false,
            });
        };

        let (idx_res, dl_res, health_res, cmd_res) = tokio::join!(
            radarr.indexer_count(),
            radarr.download_client_count(),
            radarr.get_health(),
            radarr.active_commands(),
        );
        let indexer_count = idx_res.unwrap_or(0);
        let download_client_count = dl_res.unwrap_or(0);
        let health = health_res.unwrap_or_default();
        let cmds = cmd_res.unwrap_or_default();

        let mut warnings = Vec::new();
        if indexer_count == 0 {
            warnings.push(
                "No indexers synced to Radarr — open Settings → Indexers to add sources."
                    .to_string(),
            );
        }
        if download_client_count == 0 {
            warnings.push(
                "No download client wired in Radarr — re-run Stack Setup to wire qBittorrent."
                    .to_string(),
            );
        }
        for h in health {
            if !warnings.iter().any(|w| w == &h.message) {
                warnings.push(h.message);
            }
        }

        if indexer_count == 0 || download_client_count == 0 {
            let summary = match (indexer_count == 0, download_client_count == 0) {
                (true, true) => {
                    "Radarr has no indexers and no download client configured.".to_string()
                }
                (true, false) => {
                    "No indexers configured — open Settings → Indexers so Radarr can find releases."
                        .to_string()
                }
                (false, true) => {
                    "No download client configured in Radarr — run Stack Setup to wire qBittorrent."
                        .to_string()
                }
                (false, false) => unreachable!(),
            };
            return Some(RequestDiagnostics {
                state: "blocked".to_string(),
                summary,
                warnings,
                indexer_count,
                download_client_count,
                searching: false,
                can_retry_search: false,
            });
        }

        // For NotInLibrary titles, only show diagnostics when the stack is actually blocked
        if availability == AvailabilityState::NotInLibrary {
            return None;
        }

        let movie_id = radarr_movie.map(|m| m.id);
        let searching = cmds.iter().any(|c| {
            let active = matches!(
                c.status.to_ascii_lowercase().as_str(),
                "queued" | "started"
            );
            if !active {
                return false;
            }
            let targets_movie = movie_id.is_some_and(|id| c.target_ids.contains(&id));
            match c.name.as_str() {
                "MoviesSearch" => c.target_ids.is_empty() || targets_movie,
                "RefreshMovie" => targets_movie,
                "MissingMoviesSearch" | "CutoffUnmetMoviesSearch" => true,
                _ => false,
            }
        });
        if searching {
            return Some(RequestDiagnostics {
                state: "searching".to_string(),
                summary: format!(
                    "Searching {indexer_count} indexer(s) via Radarr for a matching release…"
                ),
                warnings,
                indexer_count,
                download_client_count,
                searching: true,
                can_retry_search: false,
            });
        }

        let unreleased = radarr_movie.is_some_and(|m| {
            !m.is_available
                || matches!(
                    m.status.to_ascii_lowercase().as_str(),
                    "announced" | "incinemas" | "tba"
                )
        });
        if unreleased {
            return Some(RequestDiagnostics {
                state: "unreleased".to_string(),
                summary: "Monitored — awaiting digital/Blu-ray release. Radarr will grab it automatically once available."
                    .to_string(),
                warnings,
                indexer_count,
                download_client_count,
                searching: false,
                can_retry_search: true,
            });
        }

        Some(RequestDiagnostics {
            state: "no_releases".to_string(),
            summary: format!(
                "Monitored across {indexer_count} indexer(s) — no matching release grabbed yet."
            ),
            warnings,
            indexer_count,
            download_client_count,
            searching: false,
            can_retry_search: true,
        })
    }

    async fn compute_tv_diagnostics(
        &self,
        overall: AvailabilityState,
        any_season_requested: bool,
        series_id: Option<u64>,
        sonarr_episodes: &[SonarrEpisode],
    ) -> Option<RequestDiagnostics> {
        let should_check = matches!(
            overall,
            AvailabilityState::Requested | AvailabilityState::NotInLibrary
        ) || any_season_requested;
        if !should_check {
            return None;
        }
        let Some(sonarr) = &self.sonarr else {
            return Some(RequestDiagnostics {
                state: "blocked".to_string(),
                summary: "Sonarr is not configured yet — complete Stack Setup first.".to_string(),
                warnings: vec!["Sonarr API key missing".to_string()],
                indexer_count: 0,
                download_client_count: 0,
                searching: false,
                can_retry_search: false,
            });
        };

        let (idx_res, dl_res, health_res, cmd_res) = tokio::join!(
            sonarr.indexer_count(),
            sonarr.download_client_count(),
            sonarr.get_health(),
            sonarr.active_commands(),
        );
        let indexer_count = idx_res.unwrap_or(0);
        let download_client_count = dl_res.unwrap_or(0);
        let health = health_res.unwrap_or_default();
        let cmds = cmd_res.unwrap_or_default();

        let mut warnings = Vec::new();
        if indexer_count == 0 {
            warnings.push(
                "No indexers synced to Sonarr — open Settings → Indexers to add sources."
                    .to_string(),
            );
        }
        if download_client_count == 0 {
            warnings.push(
                "No download client wired in Sonarr — re-run Stack Setup to wire qBittorrent."
                    .to_string(),
            );
        }
        for h in health {
            if !warnings.iter().any(|w| w == &h.message) {
                warnings.push(h.message);
            }
        }

        if indexer_count == 0 || download_client_count == 0 {
            let summary = match (indexer_count == 0, download_client_count == 0) {
                (true, true) => {
                    "Sonarr has no indexers and no download client configured.".to_string()
                }
                (true, false) => {
                    "No indexers configured — open Settings → Indexers so Sonarr can find episodes."
                        .to_string()
                }
                (false, true) => {
                    "No download client configured in Sonarr — run Stack Setup to wire qBittorrent."
                        .to_string()
                }
                (false, false) => unreachable!(),
            };
            return Some(RequestDiagnostics {
                state: "blocked".to_string(),
                summary,
                warnings,
                indexer_count,
                download_client_count,
                searching: false,
                can_retry_search: false,
            });
        }

        if overall == AvailabilityState::NotInLibrary && !any_season_requested {
            return None;
        }

        let series_ep_ids: HashSet<u64> = sonarr_episodes.iter().map(|e| e.id).collect();
        let searching = cmds.iter().any(|c| {
            let active = matches!(
                c.status.to_ascii_lowercase().as_str(),
                "queued" | "started"
            );
            if !active {
                return false;
            }
            let targets_series = series_id.is_some_and(|id| c.target_ids.contains(&id));
            let targets_episode = !series_ep_ids.is_empty()
                && c.episode_ids.iter().any(|eid| series_ep_ids.contains(eid));
            match c.name.as_str() {
                "SeriesSearch" | "SeasonSearch" => c.target_ids.is_empty() || targets_series,
                "EpisodeSearch" => targets_episode || targets_series,
                "RefreshSeries" => targets_series,
                "MissingEpisodeSearch" => true,
                _ => false,
            }
        });
        if searching {
            return Some(RequestDiagnostics {
                state: "searching".to_string(),
                summary: format!(
                    "Searching {indexer_count} indexer(s) via Sonarr for monitored episodes…"
                ),
                warnings,
                indexer_count,
                download_client_count,
                searching: true,
                can_retry_search: false,
            });
        }

        let monitored_missing: Vec<&SonarrEpisode> = sonarr_episodes
            .iter()
            .filter(|e| e.monitored && !e.has_file)
            .collect();
        if !monitored_missing.is_empty() {
            let now_unix = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_secs() as i64)
                .unwrap_or(0);
            if monitored_missing
                .iter()
                .all(|e| !episode_has_aired(e, now_unix))
            {
                return Some(RequestDiagnostics {
                    state: "unreleased".to_string(),
                    summary: "Monitored — awaiting episode air date. Sonarr will grab it automatically once aired."
                        .to_string(),
                    warnings,
                    indexer_count,
                    download_client_count,
                    searching: false,
                    can_retry_search: true,
                });
            }
        }

        Some(RequestDiagnostics {
            state: "no_releases".to_string(),
            summary: format!(
                "Monitored across {indexer_count} indexer(s) — no matching episode release grabbed yet."
            ),
            warnings,
            indexer_count,
            download_client_count,
            searching: false,
            can_retry_search: true,
        })
    }
}

fn compute_season_availability(
    available_count: u32,
    episode_count: u32,
    monitored: bool,
    sonarr_queue: Option<&ArrQueueRecord>,
) -> AvailabilityState {
    if episode_count > 0 && available_count >= episode_count {
        AvailabilityState::Available
    } else if available_count > 0 {
        AvailabilityState::PartiallyAvailable
    } else if let Some(q) = sonarr_queue {
        if queue_record_is_importing(q) {
            AvailabilityState::Importing
        } else {
            AvailabilityState::Downloading
        }
    } else if monitored {
        AvailabilityState::Requested
    } else {
        AvailabilityState::NotInLibrary
    }
}

fn resolve_movie_state(
    tmdb_id: u64,
    snap: &LibrarySnapshot,
) -> (
    AvailabilityState,
    Option<String>,
    Option<u64>,
    Option<u64>,
    Option<DownloadProgress>,
) {
    if let Some(jf) = snap.jf_movies_by_tmdb.get(&tmdb_id) {
        return (
            AvailabilityState::Available,
            Some(jf.id.clone()),
            Some(jf.position_ticks),
            Some(jf.runtime_ticks),
            None,
        );
    }
    if let Some(q) = snap.radarr_queue_by_tmdb.get(&tmdb_id) {
        let dl = queue_to_progress("radarr", q, &snap.qbit_by_hash);
        let state = if dl.status.eq_ignore_ascii_case("importing") {
            AvailabilityState::Importing
        } else {
            AvailabilityState::Downloading
        };
        return (state, None, None, None, Some(dl));
    }
    if let Some(rm) = snap.radarr_movies_by_tmdb.get(&tmdb_id) {
        if rm.has_file {
            return (AvailabilityState::Importing, None, None, None, None);
        }
        if rm.monitored {
            return (AvailabilityState::Requested, None, None, None, None);
        }
    }
    (AvailabilityState::NotInLibrary, None, None, None, None)
}

fn merge_summary(
    summary: &TmdbSummary,
    snap: &LibrarySnapshot,
    resolved_tvdb_id: Option<u64>,
) -> CatalogItem {
    let (availability, jellyfin_id, resume_ticks, runtime_ticks, download) =
        match summary.media_type {
            MediaType::Movie => resolve_movie_state(summary.tmdb_id, snap),
            MediaType::Tv => {
                let jf = snap
                    .jf_series_by_tmdb
                    .get(&summary.tmdb_id)
                    .or_else(|| resolved_tvdb_id.and_then(|id| snap.jf_series_by_tvdb.get(&id)));
                let tvdb = resolved_tvdb_id.or_else(|| jf.and_then(|j| j.tvdb_id));
                let sonarr_q = tvdb
                    .and_then(|id| snap.sonarr_queue_by_tvdb.get(&id))
                    .and_then(|list| list.first());
                let sonarr_s = tvdb.and_then(|id| snap.sonarr_series_by_tvdb.get(&id));

                if let Some(j) = jf {
                    let dl = sonarr_q.map(|q| queue_to_progress("sonarr", q, &snap.qbit_by_hash));
                    (
                        AvailabilityState::Available,
                        Some(j.id.clone()),
                        None,
                        None,
                        dl,
                    )
                } else if let Some(q) = sonarr_q {
                    let dl = queue_to_progress("sonarr", q, &snap.qbit_by_hash);
                    let st = if dl.status.eq_ignore_ascii_case("importing") {
                        AvailabilityState::Importing
                    } else {
                        AvailabilityState::Downloading
                    };
                    (st, None, None, None, Some(dl))
                } else if let Some(s) = sonarr_s {
                    let total_files: u32 = s.seasons.iter().map(|ss| ss.episode_file_count).sum();
                    let st = if total_files > 0 {
                        AvailabilityState::Importing
                    } else if s.monitored {
                        AvailabilityState::Requested
                    } else {
                        AvailabilityState::NotInLibrary
                    };
                    (st, None, None, None, None)
                } else {
                    (AvailabilityState::NotInLibrary, None, None, None, None)
                }
            }
        };

    CatalogItem {
        media_type: summary.media_type,
        tmdb_id: summary.tmdb_id,
        title: summary.title.clone(),
        genres: summary.genres.clone(),
        subtitle: None,
        overview: Some(summary.overview.clone()),
        year: summary.year,
        rating: summary.rating,
        poster_url: tmdb_poster_url(summary.poster_path.as_deref()),
        backdrop_url: tmdb_backdrop_url(summary.backdrop_path.as_deref()),
        availability,
        jellyfin_id,
        resume_position_ticks: resume_ticks,
        runtime_ticks,
        download,
    }
}

pub fn queue_to_progress(
    service: &str,
    rec: &ArrQueueRecord,
    qbit_by_hash: &HashMap<String, QbitTorrentInfo>,
) -> DownloadProgress {
    let arr_blocked = queue_record_is_import_blocked(rec);
    let arr_importing = queue_record_is_importing(rec);
    let live_t = rec
        .download_id
        .as_deref()
        .and_then(|id| qbit_by_hash.get(&id.to_ascii_lowercase()));

    if let (Some(t), false, false) = (live_t, arr_importing, arr_blocked) {
        return DownloadProgress {
            request_id: format!("{service}:{}", rec.id),
            percent: ((t.progress.clamp(0.0, 1.0)) * 1000.0).round() / 10.0,
            speed_bytes_per_sec: if t.dlspeed > 0 { Some(t.dlspeed) } else { None },
            eta_seconds: t.eta,
            status: map_qbit_state(&t.state).to_string(),
            title: rec.title.clone(),
            arr_queue_id: rec.id,
            arr_service: service.to_string(),
        };
    }

    let pct = compute_percent(rec.size, rec.sizeleft);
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
    DownloadProgress {
        request_id: format!("{service}:{}", rec.id),
        percent: pct,
        speed_bytes_per_sec: None,
        eta_seconds: rec.timeleft.as_deref().and_then(parse_eta_seconds),
        status,
        title: rec.title.clone(),
        arr_queue_id: rec.id,
        arr_service: service.to_string(),
    }
}

fn resolve_series_tmdb_id(item: &JellyfinLibraryItem, snap: &LibrarySnapshot) -> u64 {
    let parent = item
        .series_id
        .as_deref()
        .and_then(|sid| snap.jf_series_by_id.get(sid))
        .or_else(|| {
            item.series_name.as_deref().and_then(|name| {
                snap.jf_series_by_id
                    .values()
                    .find(|s| s.name.eq_ignore_ascii_case(name))
            })
        });
    if let Some(series) = parent {
        if let Some(tmdb) = series.tmdb_id {
            return tmdb;
        }
        if let Some(tvdb) = series.tvdb_id {
            if let Some(tmdb) = snap
                .sonarr_series_by_tvdb
                .get(&tvdb)
                .and_then(|ss| ss.tmdb_id)
            {
                return tmdb;
            }
        }
    }
    0
}

fn jellyfin_item_to_catalog_item(
    item: &JellyfinLibraryItem,
    jellyfin_base: &str,
    snap: Option<&LibrarySnapshot>,
) -> CatalogItem {
    let is_episode = item.item_type.eq_ignore_ascii_case("Episode");
    let is_series = item.item_type.eq_ignore_ascii_case("Series");
    let media_type = if is_episode || is_series {
        MediaType::Tv
    } else {
        MediaType::Movie
    };
    let (title, subtitle) = if is_episode {
        let s = item.season_number.unwrap_or(0);
        let e = item.episode_number.unwrap_or(0);
        (
            item.series_name.clone().unwrap_or_else(|| item.name.clone()),
            Some(format!("S{s:02}E{e:02} · {}", item.name)),
        )
    } else {
        (item.name.clone(), None)
    };
    // Jellyfin's ProviderIds.Tmdb on an Episode is the episode's own TMDB ID,
    // never the parent TV show's TMDB ID. Resolve the parent series TMDB ID so
    // opening details from Continue Watching / Next Up hits `/tv/{series_tmdb_id}`.
    let tmdb_id = if is_episode {
        snap.map(|s| resolve_series_tmdb_id(item, s)).unwrap_or(0)
    } else if is_series {
        item.tmdb_id
            .or_else(|| {
                snap.and_then(|s| {
                    item.tvdb_id
                        .and_then(|tvdb| s.sonarr_series_by_tvdb.get(&tvdb))
                        .and_then(|ss| ss.tmdb_id)
                })
            })
            .unwrap_or(0)
    } else {
        item.tmdb_id.unwrap_or(0)
    };
    let img_id = item.series_id.as_deref().unwrap_or(&item.id);
    let has_backdrop = item.has_backdrop
        || item
            .series_id
            .as_deref()
            .and_then(|sid| snap.and_then(|s| s.jf_series_by_id.get(sid)))
            .is_some_and(|series| series.has_backdrop);
    CatalogItem {
        media_type,
        tmdb_id,
        title,
        subtitle,
        overview: item.overview.clone(),
        genres: item.genres.clone(),
        year: item.year,
        rating: None,
        poster_url: Some(format!("{jellyfin_base}/Items/{img_id}/Images/Primary?maxWidth=480")),
        backdrop_url: has_backdrop
            .then(|| format!("{jellyfin_base}/Items/{img_id}/Images/Backdrop?maxWidth=1280")),
        availability: AvailabilityState::Available,
        jellyfin_id: Some(item.id.clone()),
        resume_position_ticks: Some(item.position_ticks),
        runtime_ticks: Some(item.runtime_ticks),
        download: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::services::traits::*;
    use assemblrr_protocol::MediaSegment;
    use async_trait::async_trait;

    struct FakeTmdb;
    #[async_trait]
    impl TmdbClient for FakeTmdb {
        async fn trending_movies(&self) -> CoreResult<Vec<TmdbSummary>> {
            Ok(vec![
                TmdbSummary {
                    genres: vec![],
                    media_type: MediaType::Movie,
                    tmdb_id: 100,
                    title: "Available Movie".into(),
                    overview: "In Jellyfin".into(),
                    year: Some(2024),
                    rating: Some(8.2),
                    poster_path: Some("/a.jpg".into()),
                    backdrop_path: Some("/ab.jpg".into()),
                },
                TmdbSummary {
                    genres: vec![],
                    media_type: MediaType::Movie,
                    tmdb_id: 200,
                    title: "Downloading Movie".into(),
                    overview: "In Radarr queue".into(),
                    year: Some(2025),
                    rating: Some(7.5),
                    poster_path: None,
                    backdrop_path: None,
                },
                TmdbSummary {
                    genres: vec![],
                    media_type: MediaType::Movie,
                    tmdb_id: 300,
                    title: "Unrequested Movie".into(),
                    overview: "TMDB only".into(),
                    year: Some(2026),
                    rating: Some(7.0),
                    poster_path: None,
                    backdrop_path: None,
                },
            ])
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
            self.trending_movies().await
        }
        async fn movie_detail(&self, id: u64) -> CoreResult<TmdbMovieDetail> {
            Ok(TmdbMovieDetail {
                tmdb_id: id,
                title: "Test Movie".into(),
                tagline: None,
                overview: "Overview".into(),
                year: Some(2025),
                runtime_minutes: Some(120),
                rating: Some(8.0),
                genres: vec!["Sci-Fi".into()],
                poster_path: None,
                backdrop_path: None,
                cast: vec![],
            })
        }
        async fn tv_detail(&self, id: u64) -> CoreResult<TmdbTvDetail> {
            Ok(TmdbTvDetail {
                tmdb_id: id,
                tvdb_id: Some(9001),
                title: "Partial Show".into(),
                tagline: None,
                overview: "TV overview".into(),
                year: Some(2025),
                rating: Some(8.4),
                genres: vec!["Drama".into()],
                poster_path: None,
                backdrop_path: None,
                cast: vec![],
                seasons: vec![
                    TmdbSeasonSummary {
                        season_number: 1,
                        name: "Season 1".into(),
                        episode_count: 2,
                        poster_path: None,
                    },
                    TmdbSeasonSummary {
                        season_number: 2,
                        name: "Season 2".into(),
                        episode_count: 2,
                        poster_path: None,
                    },
                ],
            })
        }
        async fn tv_season_episodes(&self, _: u64, season: u32) -> CoreResult<Vec<TmdbEpisode>> {
            Ok(vec![
                TmdbEpisode {
                    season_number: season,
                    episode_number: 1,
                    name: format!("S{season}E1"),
                    overview: None,
                    still_path: None,
                    air_date: Some("2025-01-01".into()),
                },
                TmdbEpisode {
                    season_number: season,
                    episode_number: 2,
                    name: format!("S{season}E2"),
                    overview: None,
                    still_path: None,
                    air_date: Some("2025-01-08".into()),
                },
            ])
        }
        async fn tv_external_tvdb_id(&self, _: u64) -> CoreResult<Option<u64>> {
            Ok(Some(9001))
        }
    }

    struct FakeJellyfin;
    #[async_trait]
    impl JellyfinClient for FakeJellyfin {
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
                id: "jf-m-100".into(),
                item_type: "Movie".into(),
                name: "Available Movie".into(),
                series_name: None,
                series_id: None,
                season_number: None,
                episode_number: None,
                overview: None,
                year: Some(2024),
                tmdb_id: Some(100),
                tvdb_id: None,
                position_ticks: 120_000_000,
                runtime_ticks: 7_200_000_000,
                has_backdrop: true,
            }])
        }
        async fn list_series(&self, _: &str) -> CoreResult<Vec<JellyfinLibraryItem>> {
            Ok(vec![JellyfinLibraryItem {
                genres: vec![],
                id: "jf-s-50".into(),
                item_type: "Series".into(),
                name: "Partial Show".into(),
                series_name: None,
                series_id: None,
                season_number: None,
                episode_number: None,
                overview: None,
                year: Some(2025),
                tmdb_id: Some(50),
                tvdb_id: Some(9001),
                position_ticks: 0,
                runtime_ticks: 0,
                has_backdrop: true,
            }])
        }
        async fn list_series_episodes(
            &self,
            _: &str,
            _: Option<&str>,
            _: &str,
        ) -> CoreResult<Vec<JellyfinLibraryItem>> {
            Ok(vec![
                JellyfinLibraryItem {
                    genres: vec![],
                    id: "ep-1-1".into(),
                    item_type: "Episode".into(),
                    name: "S1E1".into(),
                    series_name: Some("Partial Show".into()),
                    series_id: Some("jf-s-50".into()),
                    season_number: Some(1),
                    episode_number: Some(1),
                    overview: None,
                    year: Some(2025),
                    tmdb_id: None,
                    tvdb_id: None,
                    position_ticks: 0,
                    runtime_ticks: 30_000_000_000,
                    has_backdrop: true,
                },
                JellyfinLibraryItem {
                    genres: vec![],
                    id: "ep-1-2".into(),
                    item_type: "Episode".into(),
                    name: "S1E2".into(),
                    series_name: Some("Partial Show".into()),
                    series_id: Some("jf-s-50".into()),
                    season_number: Some(1),
                    episode_number: Some(2),
                    overview: None,
                    year: Some(2025),
                    tmdb_id: None,
                    tvdb_id: None,
                    position_ticks: 5_000_000_000,
                    runtime_ticks: 30_000_000_000,
                    has_backdrop: true,
                },
            ])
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
            Ok(true)
        }
    }

    struct FakeRadarr {
        movies: Vec<RadarrMovie>,
        indexers: usize,
        download_clients: usize,
        commands: Vec<ArrCommand>,
    }
    impl Default for FakeRadarr {
        fn default() -> Self {
            Self {
                movies: vec![RadarrMovie {
                    id: 7,
                    tmdb_id: 200,
                    title: "Downloading Movie".into(),
                    year: Some(2025),
                    poster_url: None,
                    monitored: true,
                    has_file: false,
                    status: "released".into(),
                    is_available: true,
                }],
                indexers: 3,
                download_clients: 1,
                commands: vec![],
            }
        }
    }
    #[async_trait]
    impl RadarrClient for FakeRadarr {
        async fn list_movies(&self) -> CoreResult<Vec<RadarrMovie>> {
            Ok(self.movies.clone())
        }
        async fn get_queue(&self) -> CoreResult<Vec<ArrQueueRecord>> {
            Ok(vec![ArrQueueRecord {
                id: 42,
                download_id: None,
                movie_id: Some(7),
                series_id: None,
                episode_id: None,
                tmdb_id: Some(200),
                tvdb_id: None,
                title: "Downloading.Movie.2025.2160p".into(),
                media_title: Some("Downloading Movie".into()),
                year: Some(2025),
                poster_url: None,
                status: "downloading".into(),
                tracked_download_state: Some("downloading".into()),
                tracked_download_status: None,
                status_messages: vec![],
                size: 1000.0,
                sizeleft: 570.0,
                timeleft: Some("00:02:00".into()),
            }])
        }
        async fn list_root_folders(&self) -> CoreResult<Vec<ArrRootFolder>> {
            Ok(vec![])
        }
        async fn list_quality_profiles(&self) -> CoreResult<Vec<ArrQualityProfile>> {
            Ok(vec![])
        }
        async fn add_movie(&self, _: &AddMovieRequest) -> CoreResult<RadarrMovie> {
            unreachable!()
        }
        async fn delete_queue_item(&self, _: u64, _: bool) -> CoreResult<()> {
            Ok(())
        }
        async fn delete_movie(&self, _: u64, _: bool) -> CoreResult<()> {
            Ok(())
        }
        async fn check_health(&self) -> CoreResult<()> {
            Ok(())
        }
        async fn get_health(&self) -> CoreResult<Vec<ArrHealthCheck>> {
            Ok(vec![])
        }
        async fn indexer_count(&self) -> CoreResult<usize> {
            Ok(self.indexers)
        }
        async fn download_client_count(&self) -> CoreResult<usize> {
            Ok(self.download_clients)
        }
        async fn active_commands(&self) -> CoreResult<Vec<ArrCommand>> {
            Ok(self.commands.clone())
        }
        async fn trigger_movie_search(&self, _: u64) -> CoreResult<()> {
            Ok(())
        }
    }

    struct FakeSonarr;
    #[async_trait]
    impl SonarrClient for FakeSonarr {
        async fn list_series(&self) -> CoreResult<Vec<SonarrSeries>> {
            Ok(vec![SonarrSeries {
                tmdb_id: Some(901),
                id: 11,
                tvdb_id: 9001,
                title: "Partial Show".into(),
                year: None,
                poster_url: None,
                monitored: true,
                seasons: vec![
                    SonarrSeason {
                        season_number: 1,
                        monitored: true,
                        episode_file_count: 2,
                        episode_count: 2,
                    },
                    SonarrSeason {
                        season_number: 2,
                        monitored: true,
                        episode_file_count: 0,
                        episode_count: 2,
                    },
                ],
            }])
        }
        async fn lookup_by_tvdb(&self, _: u64) -> CoreResult<Option<serde_json::Value>> {
            Ok(None)
        }
        async fn get_queue(&self) -> CoreResult<Vec<ArrQueueRecord>> {
            Ok(vec![])
        }
        async fn list_root_folders(&self) -> CoreResult<Vec<ArrRootFolder>> {
            Ok(vec![])
        }
        async fn list_quality_profiles(&self) -> CoreResult<Vec<ArrQualityProfile>> {
            Ok(vec![])
        }
        async fn add_series(
            &self,
            _: serde_json::Value,
            _: Option<&[u32]>,
            _: u64,
            _: &str,
        ) -> CoreResult<SonarrSeries> {
            unreachable!()
        }
        async fn monitor_seasons_and_search(&self, _: u64, _: &[u32]) -> CoreResult<()> {
            Ok(())
        }
        async fn delete_queue_item(&self, _: u64, _: bool) -> CoreResult<()> {
            Ok(())
        }
        async fn unmonitor_seasons(&self, series_id: u64, seasons: &[u32]) -> CoreResult<()> {
            assert_eq!(series_id, 11);
            assert_eq!(seasons, [2]);
            Ok(())
        }
        async fn delete_series(&self, _: u64, _: bool) -> CoreResult<()> {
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
        async fn trigger_series_search(&self, _: u64) -> CoreResult<()> {
            Ok(())
        }
    }

    #[tokio::test]
    async fn pending_requests_exclude_transfers_and_completed_seasons() {
        let engine = crate::requests::RequestEngine::new(
            Arc::new(FakeTmdb),
            Arc::new(FakeJellyfin),
            Some(Arc::new(FakeRadarr::default())),
            Some(Arc::new(FakeSonarr)),
            None,
            crate::events::EventBus::default(),
        );
        let result = engine.list_requests().await;
        assert!(result.warnings.is_empty());
        assert_eq!(result.requests.len(), 1);
        let pending = &result.requests[0];
        assert_eq!(pending.request_id, "pending-tv:9001");
        assert_eq!(pending.tmdb_id, Some(901));
        assert_eq!(pending.seasons, [2]);
        assert!(pending.diagnostics.can_retry_search);
        assert!(engine.retry_pending(&pending.request_id).await.unwrap().triggered);
        assert!(engine.cancel_request(&pending.request_id).await.unwrap().cancelled);
        assert!(engine.cancel_request("pending-movie:200").await.is_err());
    }

    #[tokio::test]
    async fn unified_movie_join_computes_available_downloading_and_not_in_library() {
        let engine = CatalogEngine::new(
            Arc::new(FakeTmdb),
            Arc::new(FakeJellyfin),
            Some(Arc::new(FakeRadarr::default())),
            Some(Arc::new(FakeSonarr)),
            None,
        );
        let search = engine.search("movie", Some("tok")).await.unwrap();
        assert_eq!(search.results.len(), 3);

        assert_eq!(search.results[0].availability, AvailabilityState::Available);
        assert_eq!(search.results[0].jellyfin_id.as_deref(), Some("jf-m-100"));
        assert_eq!(search.results[0].resume_position_ticks, Some(120_000_000));

        assert_eq!(
            search.results[1].availability,
            AvailabilityState::Downloading
        );
        let dl = search.results[1].download.as_ref().unwrap();
        assert!((dl.percent - 43.0).abs() < 0.01);
        assert_eq!(dl.eta_seconds, Some(120));
        assert_eq!(dl.request_id, "radarr:42");

        assert_eq!(
            search.results[2].availability,
            AvailabilityState::NotInLibrary
        );
    }

    #[tokio::test]
    async fn tv_detail_merges_per_season_availability_and_resume_episode() {
        let engine = CatalogEngine::new(
            Arc::new(FakeTmdb),
            Arc::new(FakeJellyfin),
            Some(Arc::new(FakeRadarr::default())),
            Some(Arc::new(FakeSonarr)),
            None,
        );
        let tv = engine
            .tv_detail(50, Some("user1"), Some("tok"))
            .await
            .unwrap();
        assert_eq!(tv.tvdb_id, Some(9001));
        assert_eq!(tv.availability, AvailabilityState::PartiallyAvailable);
        assert_eq!(tv.play_jellyfin_id.as_deref(), Some("ep-1-2")); // in-progress episode preferred
        assert_eq!(tv.seasons.len(), 2);
        assert_eq!(tv.seasons[0].availability, AvailabilityState::Available);
        assert_eq!(tv.seasons[0].available_count, 2);
        assert_eq!(tv.seasons[1].availability, AvailabilityState::Requested);
        assert_eq!(tv.seasons[1].available_count, 0);
    }

    #[tokio::test]
    async fn movie_diagnostics_report_blocked_unreleased_searching_and_no_releases() {
        // 1. Blocked when 0 indexers configured
        let blocked_engine = CatalogEngine::new(
            Arc::new(FakeTmdb),
            Arc::new(FakeJellyfin),
            Some(Arc::new(FakeRadarr {
                movies: vec![RadarrMovie {
                    id: 1,
                    tmdb_id: 555,
                    title: "Blocked Movie".into(),
                    year: None,
                    poster_url: None,
                    monitored: true,
                    has_file: false,
                    status: "released".into(),
                    is_available: true,
                }],
                indexers: 0,
                download_clients: 0,
                commands: vec![],
            })),
            None,
            None,
        );
        let d1 = blocked_engine.movie_detail(555, None).await.unwrap();
        let diag1 = d1.diagnostics.unwrap();
        assert_eq!(diag1.state, "blocked");
        assert!(!diag1.searching);
        assert!(!diag1.can_retry_search);
        assert_eq!(diag1.indexer_count, 0);

        // 2. Unreleased movie
        let unreleased_engine = CatalogEngine::new(
            Arc::new(FakeTmdb),
            Arc::new(FakeJellyfin),
            Some(Arc::new(FakeRadarr {
                movies: vec![RadarrMovie {
                    id: 2,
                    tmdb_id: 556,
                    title: "Upcoming".into(),
                    year: None,
                    poster_url: None,
                    monitored: true,
                    has_file: false,
                    status: "inCinemas".into(),
                    is_available: false,
                }],
                indexers: 4,
                download_clients: 1,
                commands: vec![],
            })),
            None,
            None,
        );
        let d2 = unreleased_engine.movie_detail(556, None).await.unwrap();
        let diag2 = d2.diagnostics.unwrap();
        assert_eq!(diag2.state, "unreleased");
        assert!(!diag2.searching);

        // 3. Actively searching
        let searching_engine = CatalogEngine::new(
            Arc::new(FakeTmdb),
            Arc::new(FakeJellyfin),
            Some(Arc::new(FakeRadarr {
                movies: vec![RadarrMovie {
                    id: 3,
                    tmdb_id: 557,
                    title: "Searching".into(),
                    year: None,
                    poster_url: None,
                    monitored: true,
                    has_file: false,
                    status: "released".into(),
                    is_available: true,
                }],
                indexers: 4,
                download_clients: 1,
                commands: vec![ArrCommand {
                    id: 1,
                    target_ids: vec![3],
                    episode_ids: vec![],
                    season_number: None,
                    name: "MoviesSearch".into(),
                    status: "started".into(),
                }],
            })),
            None,
            None,
        );
        let d3 = searching_engine.movie_detail(557, None).await.unwrap();
        let diag3 = d3.diagnostics.unwrap();
        assert_eq!(diag3.state, "searching");
        assert!(diag3.searching);

        // 3b. Newly added movie running RefreshMovie before MoviesSearch queues
        let refreshing_engine = CatalogEngine::new(
            Arc::new(FakeTmdb),
            Arc::new(FakeJellyfin),
            Some(Arc::new(FakeRadarr {
                movies: vec![RadarrMovie {
                    id: 30,
                    tmdb_id: 559,
                    title: "Onboarding".into(),
                    year: None,
                    poster_url: None,
                    monitored: true,
                    has_file: false,
                    status: "released".into(),
                    is_available: true,
                }],
                indexers: 4,
                download_clients: 1,
                commands: vec![ArrCommand {
                    id: 2,
                    target_ids: vec![30],
                    episode_ids: vec![],
                    season_number: None,
                    name: "RefreshMovie".into(),
                    status: "started".into(),
                }],
            })),
            None,
            None,
        );
        let d3b = refreshing_engine.movie_detail(559, None).await.unwrap();
        let diag3b = d3b.diagnostics.unwrap();
        assert_eq!(diag3b.state, "searching");
        assert!(diag3b.searching);

        // 4. Finished searching, no releases grabbed (search on another movie does not leak)
        let empty_engine = CatalogEngine::new(
            Arc::new(FakeTmdb),
            Arc::new(FakeJellyfin),
            Some(Arc::new(FakeRadarr {
                movies: vec![RadarrMovie {
                    id: 4,
                    tmdb_id: 558,
                    title: "Rare Movie".into(),
                    year: None,
                    poster_url: None,
                    monitored: true,
                    has_file: false,
                    status: "released".into(),
                    is_available: true,
                }],
                indexers: 4,
                download_clients: 1,
                commands: vec![ArrCommand {
                    id: 3,
                    target_ids: vec![999],
                    episode_ids: vec![],
                    season_number: None,
                    name: "MoviesSearch".into(),
                    status: "started".into(),
                }],
            })),
            None,
            None,
        );
        let d4 = empty_engine.movie_detail(558, None).await.unwrap();
        let diag4 = d4.diagnostics.unwrap();
        assert_eq!(diag4.state, "no_releases");
        assert!(diag4.can_retry_search);
    }

    #[tokio::test]
    async fn tv_detail_reflects_single_episode_monitoring_without_marking_whole_season() {
        struct SingleEpSonarr;
        #[async_trait]
        impl SonarrClient for SingleEpSonarr {
            async fn list_series(&self) -> CoreResult<Vec<SonarrSeries>> {
                Ok(vec![SonarrSeries {
                    tmdb_id: Some(50),
                    id: 11,
                    tvdb_id: 9001,
                    title: "Partial Show".into(),
                    year: None,
                    poster_url: None,
                    monitored: true,
                    seasons: vec![SonarrSeason {
                        season_number: 2,
                        monitored: false,
                        episode_file_count: 0,
                        episode_count: 2,
                    }],
                }])
            }
            async fn list_episodes(&self, _: u64) -> CoreResult<Vec<SonarrEpisode>> {
                Ok(vec![
                    SonarrEpisode {
                        id: 201,
                        series_id: 11,
                        season_number: 2,
                        episode_number: 1,
                        title: None,
                        monitored: true,
                        has_file: false,
                        air_date_utc: Some("2020-01-01T00:00:00Z".into()),
                    },
                    SonarrEpisode {
                        id: 202,
                        series_id: 11,
                        season_number: 2,
                        episode_number: 2,
                        title: None,
                        monitored: false,
                        has_file: false,
                        air_date_utc: Some("2020-01-08T00:00:00Z".into()),
                    },
                ])
            }
            async fn lookup_by_tvdb(&self, _: u64) -> CoreResult<Option<serde_json::Value>> {
                Ok(None)
            }
            async fn get_queue(&self) -> CoreResult<Vec<ArrQueueRecord>> {
                Ok(vec![])
            }
            async fn list_root_folders(&self) -> CoreResult<Vec<ArrRootFolder>> {
                Ok(vec![])
            }
            async fn list_quality_profiles(&self) -> CoreResult<Vec<ArrQualityProfile>> {
                Ok(vec![])
            }
            async fn add_series(
                &self,
                _: serde_json::Value,
                _: Option<&[u32]>,
                _: u64,
                _: &str,
            ) -> CoreResult<SonarrSeries> {
                unreachable!()
            }
            async fn monitor_seasons_and_search(&self, _: u64, _: &[u32]) -> CoreResult<()> {
                Ok(())
            }
            async fn delete_queue_item(&self, _: u64, _: bool) -> CoreResult<()> {
                Ok(())
            }
            async fn unmonitor_seasons(&self, _: u64, _: &[u32]) -> CoreResult<()> {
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
        }

        let engine = CatalogEngine::new(
            Arc::new(FakeTmdb),
            Arc::new(FakeJellyfin),
            None,
            Some(Arc::new(SingleEpSonarr)),
            None,
        );
        let tv = engine
            .tv_detail(50, Some("user1"), Some("tok"))
            .await
            .unwrap();
        let s2 = &tv.seasons[1];
        assert!(!s2.monitored);
        assert_eq!(s2.episodes[0].availability, AvailabilityState::Requested);
        assert_eq!(s2.episodes[1].availability, AvailabilityState::NotInLibrary);
    }

    #[tokio::test]
    async fn continue_watching_episode_uses_parent_series_tmdb_id_not_episode_tmdb_id() {
        struct ResumeEpisodeJellyfin;
        #[async_trait]
        impl JellyfinClient for ResumeEpisodeJellyfin {
            fn base_url(&self) -> &str {
                "http://127.0.0.1:8096"
            }
            async fn authenticate_by_name(&self, _: &str, _: &str) -> CoreResult<JellyfinAuthSession> {
                unreachable!()
            }
            async fn resume_items(&self, _: &str, _: &str) -> CoreResult<Vec<JellyfinLibraryItem>> {
                Ok(vec![JellyfinLibraryItem {
                    genres: vec![],
                    id: "ep-s1e2".into(),
                    item_type: "Episode".into(),
                    name: "The Sorting Hat".into(),
                    series_name: Some("Harry Potter".into()),
                    series_id: Some("series-hp".into()),
                    season_number: Some(1),
                    episode_number: Some(2),
                    overview: None,
                    year: Some(2026),
                    // Episode's own TMDB ID, which 404s on /3/tv/{id}
                    tmdb_id: Some(8206300),
                    tvdb_id: None,
                    position_ticks: 1_000_000_000,
                    runtime_ticks: 36_000_000_000,
                    has_backdrop: true,
                }])
            }
            async fn next_up_items(&self, _: &str, _: &str) -> CoreResult<Vec<JellyfinLibraryItem>> {
                self.resume_items("", "").await
            }
            async fn list_movies(&self, _: &str) -> CoreResult<Vec<JellyfinLibraryItem>> {
                Ok(vec![])
            }
            async fn list_series(&self, _: &str) -> CoreResult<Vec<JellyfinLibraryItem>> {
                Ok(vec![JellyfinLibraryItem {
                    genres: vec![],
                    id: "series-hp".into(),
                    item_type: "Series".into(),
                    name: "Harry Potter".into(),
                    series_name: None,
                    series_id: None,
                    season_number: None,
                    episode_number: None,
                    overview: None,
                    year: Some(2026),
                    tmdb_id: Some(224377),
                    tvdb_id: Some(433637),
                    position_ticks: 0,
                    runtime_ticks: 0,
                    has_backdrop: true,
                }])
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
                Ok(true)
            }
        }

        let engine = CatalogEngine::new(
            Arc::new(FakeTmdb),
            Arc::new(ResumeEpisodeJellyfin),
            None,
            None,
            None,
        );
        let home = engine.home(Some("user1"), Some("tok")).await.unwrap();
        let cw = home
            .rows
            .iter()
            .find(|r| r.id == "continue_watching")
            .unwrap();
        assert_eq!(cw.items[0].media_type, MediaType::Tv);
        assert_eq!(cw.items[0].tmdb_id, 224377);
        assert_eq!(cw.items[0].jellyfin_id.as_deref(), Some("ep-s1e2"));
        let next_up = home.rows.iter().find(|r| r.id == "next_up").unwrap();
        assert_eq!(next_up.items[0].tmdb_id, 224377);
    }

    #[tokio::test]
    async fn home_falls_back_to_seerr_backdrop_when_jellyfin_lacks_one_and_caches_it() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        struct CountingTmdb {
            movie_detail_calls: AtomicUsize,
        }

        #[async_trait]
        impl TmdbClient for CountingTmdb {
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
                self.movie_detail_calls.fetch_add(1, Ordering::SeqCst);
                Ok(TmdbMovieDetail {
                    tmdb_id: id,
                    title: "Classic Film".into(),
                    tagline: None,
                    overview: String::new(),
                    year: Some(1999),
                    runtime_minutes: Some(120),
                    rating: Some(8.5),
                    genres: vec![],
                    poster_path: None,
                    backdrop_path: Some("/classic-backdrop.jpg".into()),
                    cast: vec![],
                })
            }
            async fn tv_detail(&self, _: u64) -> CoreResult<TmdbTvDetail> {
                unreachable!()
            }
            async fn tv_season_episodes(&self, _: u64, _: u32) -> CoreResult<Vec<TmdbEpisode>> {
                Ok(vec![])
            }
            async fn tv_external_tvdb_id(&self, _: u64) -> CoreResult<Option<u64>> {
                Ok(None)
            }
        }

        struct NoBackdropJellyfin;

        #[async_trait]
        impl JellyfinClient for NoBackdropJellyfin {
            fn base_url(&self) -> &str {
                "http://127.0.0.1:8096"
            }
            async fn authenticate_by_name(&self, _: &str, _: &str) -> CoreResult<JellyfinAuthSession> {
                unreachable!()
            }
            async fn resume_items(&self, _: &str, _: &str) -> CoreResult<Vec<JellyfinLibraryItem>> {
                Ok(vec![JellyfinLibraryItem {
                    genres: vec![],
                    id: "jf-classic".into(),
                    item_type: "Movie".into(),
                    name: "Classic Film".into(),
                    series_name: None,
                    series_id: None,
                    season_number: None,
                    episode_number: None,
                    overview: None,
                    year: Some(1999),
                    tmdb_id: Some(603),
                    tvdb_id: None,
                    position_ticks: 100_000_000,
                    runtime_ticks: 7_200_000_000,
                    has_backdrop: false,
                }])
            }
            async fn next_up_items(&self, _: &str, _: &str) -> CoreResult<Vec<JellyfinLibraryItem>> {
                Ok(vec![])
            }
            async fn list_movies(&self, _: &str) -> CoreResult<Vec<JellyfinLibraryItem>> {
                self.resume_items("", "").await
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
                Ok(true)
            }
        }

        let tmdb = Arc::new(CountingTmdb {
            movie_detail_calls: AtomicUsize::new(0),
        });
        let engine = CatalogEngine::new(
            Arc::clone(&tmdb) as Arc<dyn TmdbClient>,
            Arc::new(NoBackdropJellyfin),
            None,
            None,
            None,
        );

        let home1 = engine.home(Some("u1"), Some("tok")).await.unwrap();
        let cw1 = home1
            .rows
            .iter()
            .find(|r| r.id == "continue_watching")
            .unwrap();
        assert_eq!(
            cw1.items[0].backdrop_url.as_deref(),
            Some("https://image.tmdb.org/t/p/w1280/classic-backdrop.jpg")
        );
        assert_eq!(tmdb.movie_detail_calls.load(Ordering::SeqCst), 1);

        // Second home load hits the in-memory backdrop cache with zero extra Seerr calls.
        let home2 = engine.home(Some("u1"), Some("tok")).await.unwrap();
        let cw2 = home2
            .rows
            .iter()
            .find(|r| r.id == "continue_watching")
            .unwrap();
        assert_eq!(
            cw2.items[0].backdrop_url.as_deref(),
            Some("https://image.tmdb.org/t/p/w1280/classic-backdrop.jpg")
        );
        assert_eq!(tmdb.movie_detail_calls.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn revoked_jellyfin_token_returns_unauthorized_instead_of_fake_importing() {
        struct RevokedJf;
        #[async_trait]
        impl JellyfinClient for RevokedJf {
            fn base_url(&self) -> &str {
                "http://127.0.0.1:8096"
            }
            async fn authenticate_by_name(&self, _: &str, _: &str) -> CoreResult<JellyfinAuthSession> {
                unreachable!()
            }
            async fn resume_items(&self, _: &str, _: &str) -> CoreResult<Vec<JellyfinLibraryItem>> {
                Err(CoreError::Unauthorized("Jellyfin token rejected".into()))
            }
            async fn next_up_items(&self, _: &str, _: &str) -> CoreResult<Vec<JellyfinLibraryItem>> {
                Err(CoreError::Unauthorized("Jellyfin token rejected".into()))
            }
            async fn list_movies(&self, _: &str) -> CoreResult<Vec<JellyfinLibraryItem>> {
                Err(CoreError::Unauthorized("Jellyfin token rejected".into()))
            }
            async fn list_series(&self, _: &str) -> CoreResult<Vec<JellyfinLibraryItem>> {
                Err(CoreError::Unauthorized("Jellyfin token rejected".into()))
            }
            async fn list_series_episodes(
                &self,
                _: &str,
                _: Option<&str>,
                _: &str,
            ) -> CoreResult<Vec<JellyfinLibraryItem>> {
                Err(CoreError::Unauthorized("Jellyfin token rejected".into()))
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
                Ok(true)
            }
        }

        let radarr = Arc::new(FakeRadarr {
            movies: vec![RadarrMovie {
                id: 1,
                tmdb_id: 969681,
                title: "Spider-Man: Brand New Day".into(),
                year: Some(2026),
                poster_url: None,
                has_file: true,
                monitored: true,
                is_available: true,
                status: "released".into(),
            }],
            ..Default::default()
        });
        let engine = CatalogEngine::new(
            Arc::new(FakeTmdb),
            Arc::new(RevokedJf),
            Some(radarr),
            None,
            None,
        );

        assert!(matches!(
            engine.movie_detail(969681, Some("dead-tok")).await,
            Err(CoreError::Unauthorized(_))
        ));
        assert!(matches!(
            engine.home(Some("u1"), Some("dead-tok")).await,
            Err(CoreError::Unauthorized(_))
        ));
    }
}
