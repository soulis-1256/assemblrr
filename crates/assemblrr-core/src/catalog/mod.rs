use std::collections::HashMap;
use std::sync::Arc;

use assemblrr_protocol::{
    AvailabilityState, CastMember, CatalogHomeResponse, CatalogItem, CatalogRow,
    CatalogSearchResponse, DownloadProgress, EpisodeInfo, MediaType, MovieDetailResponse,
    SeasonInfo, TvDetailResponse,
};

use crate::error::CoreResult;
use crate::requests::{compute_percent, parse_eta_seconds, queue_record_is_importing};
use crate::services::tmdb::{
    tmdb_backdrop_url, tmdb_poster_url, tmdb_profile_url, tmdb_still_url,
};
use crate::services::{
    ArrQueueRecord, JellyfinClient, JellyfinLibraryItem, RadarrClient, RadarrMovie, SonarrClient,
    SonarrSeries, TmdbClient, TmdbSummary,
};

pub struct CatalogEngine {
    tmdb: Arc<dyn TmdbClient>,
    jellyfin: Arc<dyn JellyfinClient>,
    radarr: Option<Arc<dyn RadarrClient>>,
    sonarr: Option<Arc<dyn SonarrClient>>,
}

struct LibrarySnapshot {
    jf_movies_by_tmdb: HashMap<u64, JellyfinLibraryItem>,
    jf_series_by_tmdb: HashMap<u64, JellyfinLibraryItem>,
    jf_series_by_tvdb: HashMap<u64, JellyfinLibraryItem>,
    radarr_movies_by_tmdb: HashMap<u64, RadarrMovie>,
    radarr_queue_by_tmdb: HashMap<u64, ArrQueueRecord>,
    sonarr_series_by_tvdb: HashMap<u64, SonarrSeries>,
    sonarr_queue_by_tvdb: HashMap<u64, ArrQueueRecord>,
}

impl CatalogEngine {
    pub fn new(
        tmdb: Arc<dyn TmdbClient>,
        jellyfin: Arc<dyn JellyfinClient>,
        radarr: Option<Arc<dyn RadarrClient>>,
        sonarr: Option<Arc<dyn SonarrClient>>,
    ) -> Self {
        Self {
            tmdb,
            jellyfin,
            radarr,
            sonarr,
        }
    }

    async fn snapshot(&self, jf_token: Option<&str>) -> LibrarySnapshot {
        let mut snap = LibrarySnapshot {
            jf_movies_by_tmdb: HashMap::new(),
            jf_series_by_tmdb: HashMap::new(),
            jf_series_by_tvdb: HashMap::new(),
            radarr_movies_by_tmdb: HashMap::new(),
            radarr_queue_by_tmdb: HashMap::new(),
            sonarr_series_by_tvdb: HashMap::new(),
            sonarr_queue_by_tvdb: HashMap::new(),
        };

        if let Some(tok) = jf_token {
            let (movies, series) = tokio::join!(
                self.jellyfin.list_movies(tok),
                self.jellyfin.list_series(tok),
            );
            if let Ok(list) = movies {
                for m in list {
                    if let Some(tmdb) = m.tmdb_id {
                        snap.jf_movies_by_tmdb.insert(tmdb, m);
                    }
                }
            }
            if let Ok(list) = series {
                for s in list {
                    if let Some(tmdb) = s.tmdb_id {
                        snap.jf_series_by_tmdb.insert(tmdb, s.clone());
                    }
                    if let Some(tvdb) = s.tvdb_id {
                        snap.jf_series_by_tvdb.insert(tvdb, s);
                    }
                }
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
                        snap.sonarr_queue_by_tvdb.insert(id, rec);
                    }
                }
            }
        }

        snap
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

        let mut rows = Vec::new();

        // 1. Continue Watching & Next Up from Jellyfin (when logged in)
        if let (Some(uid), Some(tok)) = (user_id, jf_token) {
            let (resume, next_up) = tokio::join!(
                self.jellyfin.resume_items(uid, tok),
                self.jellyfin.next_up_items(uid, tok),
            );
            if let Ok(items) = resume {
                if !items.is_empty() {
                    rows.push(CatalogRow {
                        id: "continue_watching".to_string(),
                        title: "Continue Watching".to_string(),
                        items: items
                            .into_iter()
                            .map(|item| jellyfin_item_to_catalog_item(&item, self.jellyfin.base_url()))
                            .collect(),
                    });
                }
            }
            if let Ok(items) = next_up {
                if !items.is_empty() {
                    rows.push(CatalogRow {
                        id: "next_up".to_string(),
                        title: "Next Up".to_string(),
                        items: items
                            .into_iter()
                            .map(|item| jellyfin_item_to_catalog_item(&item, self.jellyfin.base_url()))
                            .collect(),
                    });
                }
            }
        }

        // 2. Local Library row (surfaces immediately playable Jellyfin items even before searching)
        let mut library_items: Vec<CatalogItem> = Vec::new();
        for m in snap.jf_movies_by_tmdb.values() {
            library_items.push(jellyfin_item_to_catalog_item(m, self.jellyfin.base_url()));
        }
        for s in snap.jf_series_by_tmdb.values() {
            library_items.push(jellyfin_item_to_catalog_item(s, self.jellyfin.base_url()));
        }
        if !library_items.is_empty() {
            library_items.sort_by(|a, b| a.title.cmp(&b.title));
            rows.push(CatalogRow {
                id: "in_library".to_string(),
                title: "In Your Library".to_string(),
                items: library_items,
            });
        }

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
        let detail = detail?;

        let (availability, jellyfin_id, resume_ticks, runtime_ticks, download) =
            resolve_movie_state(tmdb_id, &snap);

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
        })
    }

    pub async fn tv_detail(
        &self,
        tmdb_id: u64,
        user_id: Option<&str>,
        jf_token: Option<&str>,
    ) -> CoreResult<TvDetailResponse> {
        let (detail, snap) = tokio::join!(self.tmdb.tv_detail(tmdb_id), self.snapshot(jf_token));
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
            (Some(series), Some(tok)) => self
                .jellyfin
                .list_series_episodes(&series.id, user_id, tok)
                .await
                .unwrap_or_default(),
            _ => Vec::new(),
        };

        let mut ep_by_se: HashMap<(u32, u32), &JellyfinLibraryItem> = HashMap::new();
        for ep in &jf_episodes {
            if let (Some(s), Some(e)) = (ep.season_number, ep.episode_number) {
                ep_by_se.insert((s, e), ep);
            }
        }

        let sonarr_series = tvdb_id.and_then(|id| snap.sonarr_series_by_tvdb.get(&id));
        let sonarr_queue = tvdb_id.and_then(|id| snap.sonarr_queue_by_tvdb.get(&id));
        let download = sonarr_queue.map(|q| queue_to_progress("sonarr", q));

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
            let monitored = sonarr_season.map(|ss| ss.monitored).unwrap_or(false);

            let mut episodes = Vec::new();
            let mut available_count = 0u32;

            if !tmdb_eps.is_empty() {
                for ep in tmdb_eps {
                    let jf_ep = ep_by_se.get(&(ep.season_number, ep.episode_number)).copied();
                    let ep_avail = if jf_ep.is_some() {
                        available_count += 1;
                        if first_playable_episode_id.is_none() {
                            first_playable_episode_id = jf_ep.map(|j| j.id.clone());
                        }
                        AvailabilityState::Available
                    } else if let Some(dl) = &download {
                        if dl.status.eq_ignore_ascii_case("importing") {
                            AvailabilityState::Importing
                        } else {
                            AvailabilityState::Downloading
                        }
                    } else if monitored {
                        AvailabilityState::Requested
                    } else {
                        AvailabilityState::NotInLibrary
                    };

                    episodes.push(EpisodeInfo {
                        season_number: ep.season_number,
                        episode_number: ep.episode_number,
                        title: ep.name,
                        overview: ep.overview,
                        still_url: tmdb_still_url(ep.still_path.as_deref()),
                        availability: ep_avail,
                        jellyfin_id: jf_ep.map(|j| j.id.clone()),
                        resume_position_ticks: jf_ep.map(|j| j.position_ticks),
                        runtime_ticks: jf_ep.map(|j| j.runtime_ticks),
                        download: None,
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
            }

            let total_ep_count = s.episode_count.max(episodes.len() as u32);
            let season_state = compute_season_availability(
                available_count,
                total_ep_count,
                monitored,
                sonarr_queue,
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
                monitored,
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
        } else if sonarr_series.map(|s| s.monitored).unwrap_or(false) {
            AvailabilityState::Requested
        } else {
            AvailabilityState::NotInLibrary
        };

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
            seasons,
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
        let state = if queue_record_is_importing(q) {
            AvailabilityState::Importing
        } else {
            AvailabilityState::Downloading
        };
        return (state, None, None, None, Some(queue_to_progress("radarr", q)));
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
                let sonarr_q = tvdb.and_then(|id| snap.sonarr_queue_by_tvdb.get(&id));
                let sonarr_s = tvdb.and_then(|id| snap.sonarr_series_by_tvdb.get(&id));

                if let Some(j) = jf {
                    let dl = sonarr_q.map(|q| queue_to_progress("sonarr", q));
                    (
                        AvailabilityState::Available,
                        Some(j.id.clone()),
                        None,
                        None,
                        dl,
                    )
                } else if let Some(q) = sonarr_q {
                    let st = if queue_record_is_importing(q) {
                        AvailabilityState::Importing
                    } else {
                        AvailabilityState::Downloading
                    };
                    (st, None, None, None, Some(queue_to_progress("sonarr", q)))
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

pub fn queue_to_progress(service: &str, rec: &ArrQueueRecord) -> DownloadProgress {
    let pct = compute_percent(rec.size, rec.sizeleft);
    let status = if queue_record_is_importing(rec) {
        "importing".to_string()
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

fn jellyfin_item_to_catalog_item(item: &JellyfinLibraryItem, jellyfin_base: &str) -> CatalogItem {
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
    let img_id = item.series_id.as_deref().unwrap_or(&item.id);
    CatalogItem {
        media_type,
        tmdb_id: item.tmdb_id.unwrap_or(0),
        title,
        subtitle,
        overview: item.overview.clone(),
        year: item.year,
        rating: None,
        poster_url: Some(format!("{jellyfin_base}/Items/{img_id}/Images/Primary?maxWidth=480")),
        backdrop_url: Some(format!("{jellyfin_base}/Items/{img_id}/Images/Backdrop?maxWidth=1280")),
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
                },
                TmdbEpisode {
                    season_number: season,
                    episode_number: 2,
                    name: format!("S{season}E2"),
                    overview: None,
                    still_path: None,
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
            }])
        }
        async fn list_series(&self, _: &str) -> CoreResult<Vec<JellyfinLibraryItem>> {
            Ok(vec![JellyfinLibraryItem {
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
                },
                JellyfinLibraryItem {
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

    struct FakeRadarr;
    #[async_trait]
    impl RadarrClient for FakeRadarr {
        async fn list_movies(&self) -> CoreResult<Vec<RadarrMovie>> {
            Ok(vec![RadarrMovie {
                id: 7,
                tmdb_id: 200,
                title: "Downloading Movie".into(),
                monitored: true,
                has_file: false,
            }])
        }
        async fn get_queue(&self) -> CoreResult<Vec<ArrQueueRecord>> {
            Ok(vec![ArrQueueRecord {
                id: 42,
                movie_id: Some(7),
                series_id: None,
                episode_id: None,
                tmdb_id: Some(200),
                tvdb_id: None,
                title: "Downloading.Movie.2025.2160p".into(),
                status: "downloading".into(),
                tracked_download_state: Some("downloading".into()),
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
    }

    struct FakeSonarr;
    #[async_trait]
    impl SonarrClient for FakeSonarr {
        async fn list_series(&self) -> CoreResult<Vec<SonarrSeries>> {
            Ok(vec![SonarrSeries {
                id: 11,
                tvdb_id: 9001,
                title: "Partial Show".into(),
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
        async fn delete_series(&self, _: u64, _: bool) -> CoreResult<()> {
            Ok(())
        }
        async fn check_health(&self) -> CoreResult<()> {
            Ok(())
        }
    }

    #[tokio::test]
    async fn unified_movie_join_computes_available_downloading_and_not_in_library() {
        let engine = CatalogEngine::new(
            Arc::new(FakeTmdb),
            Arc::new(FakeJellyfin),
            Some(Arc::new(FakeRadarr)),
            Some(Arc::new(FakeSonarr)),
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
            Some(Arc::new(FakeRadarr)),
            Some(Arc::new(FakeSonarr)),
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
}
