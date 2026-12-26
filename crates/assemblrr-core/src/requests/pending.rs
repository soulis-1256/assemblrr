use std::collections::HashSet;

use super::{episode_has_aired, now_unix_secs, RequestEngine};
use crate::error::{CoreError, CoreResult};
use crate::services::{
    ArrCommand, ArrHealthCheck, RadarrClient, RadarrMovie, SonarrClient, SonarrEpisode,
    SonarrSeries,
};
use assemblrr_protocol::{
    EpisodeRef, MediaType, PendingEpisode, PendingRequest, PendingRequestsResponse,
    RequestDiagnostics, RetrySearchResponse,
};

struct PendingSeriesInfo {
    series: SonarrSeries,
    seasons: Vec<u32>,
    episodes: Vec<SonarrEpisode>,
    all_episodes: Vec<SonarrEpisode>,
    queued_ep_ids: HashSet<u64>,
    has_active_transfers: bool,
}

async fn missing_movies(client: &dyn RadarrClient) -> CoreResult<Vec<RadarrMovie>> {
    let (mut movies, queue) = tokio::try_join!(client.list_movies(), client.get_queue())?;
    movies.retain(|m| {
        m.monitored
            && !m.has_file
            && !queue
                .iter()
                .any(|q| q.movie_id == Some(m.id) || q.tmdb_id == Some(m.tmdb_id))
    });
    Ok(movies)
}

async fn missing_series(client: &dyn SonarrClient) -> CoreResult<Vec<PendingSeriesInfo>> {
    let (series, queue) = tokio::try_join!(client.list_series(), client.get_queue())?;
    let mut out = Vec::new();
    for s in series.into_iter().filter(|s| s.monitored) {
        let series_queue: Vec<&crate::services::ArrQueueRecord> = queue
            .iter()
            .filter(|q| q.series_id == Some(s.id) || q.tvdb_id == Some(s.tvdb_id))
            .collect();
        // If an unscoped/season-pack transfer is active for this series, don't duplicate it as pending.
        if series_queue.iter().any(|q| q.episode_id.is_none()) {
            continue;
        }
        let queued_ep_ids: HashSet<u64> = series_queue
            .iter()
            .filter_map(|q| q.episode_id)
            .collect();
        let has_active_transfers = !queued_ep_ids.is_empty();
        let all_episodes = client.list_episodes(s.id).await.unwrap_or_default();
        if let Some((seasons, episodes)) = pending_selection(&s, &all_episodes, &queued_ep_ids) {
            out.push(PendingSeriesInfo {
                series: s,
                seasons,
                episodes,
                all_episodes,
                queued_ep_ids,
                has_active_transfers,
            });
        }
    }
    Ok(out)
}

// Sonarr can monitor a series without monitoring any season, e.g. when
// the catalog uses sequential seasons and Sonarr uses broadcast years.
// It can also monitor individual episodes while leaving their parent season unmonitored.
fn pending_selection(
    series: &SonarrSeries,
    all_episodes: &[SonarrEpisode],
    queued_ep_ids: &HashSet<u64>,
) -> Option<(Vec<u32>, Vec<SonarrEpisode>)> {
    let seasons: Vec<u32> = series
        .seasons
        .iter()
        .filter(|s| {
            if s.season_number == 0 || !s.monitored {
                return false;
            }
            let has_rows = all_episodes
                .iter()
                .any(|e| e.season_number == s.season_number);
            if has_rows {
                all_episodes.iter().any(|e| {
                    e.season_number == s.season_number
                        && e.monitored
                        && !e.has_file
                        && !queued_ep_ids.contains(&e.id)
                })
            } else {
                (s.episode_file_count == 0 || s.episode_file_count < s.episode_count)
                    && queued_ep_ids.is_empty()
            }
        })
        .map(|s| s.season_number)
        .collect();

    let whole_monitored_seasons: HashSet<u32> = series
        .seasons
        .iter()
        .filter(|s| s.season_number > 0 && s.monitored)
        .map(|s| s.season_number)
        .collect();

    let mut episodes: Vec<SonarrEpisode> = all_episodes
        .iter()
        .filter(|e| {
            e.season_number > 0
                && e.monitored
                && !e.has_file
                && !whole_monitored_seasons.contains(&e.season_number)
                && !queued_ep_ids.contains(&e.id)
        })
        .cloned()
        .collect();
    episodes.sort_by_key(|e| (e.season_number, e.episode_number));

    let no_selection = queued_ep_ids.is_empty()
        && series
            .seasons
            .iter()
            .all(|s| !s.monitored && s.episode_file_count == 0)
        && all_episodes.iter().all(|e| !e.monitored && !e.has_file);

    (!seasons.is_empty() || !episodes.is_empty() || no_selection).then_some((seasons, episodes))
}

#[cfg(test)]
fn pending_seasons(series: &SonarrSeries) -> Option<Vec<u32>> {
    pending_selection(series, &[], &HashSet::new()).map(|(seasons, _)| seasons)
}

// Fetch diagnostics once per service, never once per title. A search on another
// movie or series must not disable Retry for this one.
struct Checks {
    indexers: usize,
    clients: usize,
    health: Vec<ArrHealthCheck>,
    commands: Vec<ArrCommand>,
}

impl Checks {
    fn diagnostics(
        &self,
        media: MediaType,
        id: u64,
        episode_ids: &HashSet<u64>,
        unreleased: bool,
    ) -> RequestDiagnostics {
        let searching = self.commands.iter().any(|c| {
            let is_search_or_refresh = c.name.ends_with("Search")
                || matches!(c.name.as_str(), "RefreshMovie" | "RefreshSeries");
            if !is_search_or_refresh {
                return false;
            }
            c.target_ids.contains(&id)
                || (!episode_ids.is_empty()
                    && c.episode_ids.iter().any(|eid| episode_ids.contains(eid)))
        });
        let (state, summary) = if self.indexers == 0 {
            (
                "blocked",
                match media {
                    MediaType::Tv => {
                        "Sonarr has no indexers. Choose a Prowlarr source that supports TV."
                    }
                    MediaType::Movie => {
                        "Radarr has no indexers. Choose a Prowlarr source that supports movies."
                    }
                },
            )
        } else if self.clients == 0 {
            (
                "blocked",
                "No download client configured. Check the stack setup.",
            )
        } else if searching {
            ("searching", "Searching for a matching release.")
        } else if unreleased {
            ("unreleased", "Waiting for release.")
        } else {
            (
                "no_releases",
                "Monitored. No matching release has been picked up yet.",
            )
        };
        RequestDiagnostics {
            state: state.into(),
            summary: summary.into(),
            warnings: self.health.iter().map(|h| h.message.clone()).collect(),
            indexer_count: self.indexers,
            download_client_count: self.clients,
            searching,
            can_retry_search: state != "blocked" && state != "unreleased" && !searching,
        }
    }

    fn episode_searching(&self, series_id: u64, ep: &SonarrEpisode, aired: bool) -> bool {
        self.commands.iter().any(|c| {
            if c.name == "EpisodeSearch" {
                return c.episode_ids.contains(&ep.id);
            }
            if !c.target_ids.contains(&series_id) {
                return false;
            }
            match c.name.as_str() {
                "SeasonSearch" => {
                    aired
                        && (c.season_number.is_none()
                            || c.season_number == Some(ep.season_number))
                }
                "SeriesSearch" | "MissingEpisodeSearch" | "RefreshSeries" => aired,
                name if name.ends_with("Search") => aired,
                _ => false,
            }
        })
    }

    fn pending_episode(
        &self,
        tvdb_id: u64,
        series_id: u64,
        ep: &SonarrEpisode,
        now: i64,
    ) -> PendingEpisode {
        let aired = episode_has_aired(ep, now);
        let searching = self.episode_searching(series_id, ep, aired);
        let (state, summary) = if self.indexers == 0 {
            ("blocked", "No TV indexers configured.")
        } else if self.clients == 0 {
            ("blocked", "No download client configured.")
        } else if searching {
            ("searching", "Searching for a matching release...")
        } else if !aired {
            ("unreleased", "Waiting for release.")
        } else {
            ("no_releases", "No matching release yet.")
        };
        let air_date = ep
            .air_date_utc
            .as_deref()
            .and_then(|d| d.get(..10))
            .map(ToOwned::to_owned);
        PendingEpisode {
            request_id: format!("pending-tv-ep:{tvdb_id}:{}", ep.id),
            episode_id: ep.id,
            season_number: ep.season_number,
            episode_number: ep.episode_number,
            title: ep.title.clone(),
            air_date,
            state: state.into(),
            summary: summary.into(),
            searching,
            can_retry_search: state == "no_releases",
        }
    }
}

impl RequestEngine {
    async fn pending_movies(&self) -> CoreResult<Vec<PendingRequest>> {
        let Some(client) = &self.radarr else {
            return Ok(vec![]);
        };
        let movies = missing_movies(client.as_ref()).await?;
        if movies.is_empty() {
            return Ok(vec![]);
        }
        let (indexers, clients, health, commands) = tokio::try_join!(
            client.indexer_count(),
            client.download_client_count(),
            client.get_health(),
            client.active_commands()
        )?;
        let checks = Checks {
            indexers,
            clients,
            health,
            commands,
        };
        let empty_eps = HashSet::new();
        Ok(movies
            .into_iter()
            .map(|m| PendingRequest {
                request_id: format!("pending-movie:{}", m.tmdb_id),
                media_type: MediaType::Movie,
                tmdb_id: Some(m.tmdb_id),
                tvdb_id: None,
                title: m.title,
                seasons: vec![],
                episodes: vec![],
                episode_statuses: vec![],
                diagnostics: checks.diagnostics(
                    MediaType::Movie,
                    m.id,
                    &empty_eps,
                    !m.is_available
                        || matches!(
                            m.status.to_ascii_lowercase().as_str(),
                            "announced" | "incinemas" | "tba"
                        ),
                ),
            })
            .collect())
    }

    async fn pending_series(&self) -> CoreResult<Vec<PendingRequest>> {
        let Some(client) = &self.sonarr else {
            return Ok(vec![]);
        };
        let series = missing_series(client.as_ref()).await?;
        if series.is_empty() {
            return Ok(vec![]);
        }
        let (indexers, clients, health, commands) = tokio::try_join!(
            client.indexer_count(),
            client.download_client_count(),
            client.get_health(),
            client.active_commands()
        )?;
        let checks = Checks {
            indexers,
            clients,
            health,
            commands,
        };
        let now = now_unix_secs();
        Ok(series
            .into_iter()
            .map(|info| {
                let s = info.series;
                let seasons = info.seasons;
                let episodes = info.episodes;
                let all_episodes = info.all_episodes;
                let queued_ep_ids = info.queued_ep_ids;

                let ep_refs: Vec<EpisodeRef> = episodes
                    .iter()
                    .map(|e| EpisodeRef {
                        season_number: e.season_number,
                        episode_number: e.episode_number,
                    })
                    .collect();

                let selected_ep_ids: HashSet<u64> = episodes.iter().map(|e| e.id).collect();
                let mut tracked_missing: Vec<&SonarrEpisode> = all_episodes
                    .iter()
                    .filter(|e| {
                        e.season_number > 0
                            && e.monitored
                            && !e.has_file
                            && !queued_ep_ids.contains(&e.id)
                            && (seasons.contains(&e.season_number)
                                || selected_ep_ids.contains(&e.id))
                    })
                    .collect();
                tracked_missing.sort_by_key(|e| (e.season_number, e.episode_number));

                let episode_statuses: Vec<PendingEpisode> = tracked_missing
                    .iter()
                    .map(|ep| checks.pending_episode(s.tvdb_id, s.id, ep, now))
                    .collect();

                let tracked_ep_ids: HashSet<u64> = tracked_missing.iter().map(|e| e.id).collect();
                let upcoming = if !tracked_missing.is_empty() {
                    tracked_missing.iter().all(|e| !episode_has_aired(e, now))
                } else {
                    !seasons.is_empty()
                        && s.seasons
                            .iter()
                            .filter(|season| seasons.contains(&season.season_number))
                            .all(|season| season.episode_count == 0)
                };

                let mut diagnostics =
                    checks.diagnostics(MediaType::Tv, s.id, &tracked_ep_ids, upcoming);
                if seasons.is_empty() && ep_refs.is_empty() {
                    diagnostics.state = "blocked".into();
                    diagnostics.can_retry_search = false;
                    diagnostics.summary = "Sonarr is tracking this series without any seasons. Check the season numbering in Sonarr.".into();
                } else if diagnostics.state != "blocked" && !episode_statuses.is_empty() {
                    let searching_count = episode_statuses
                        .iter()
                        .filter(|e| e.state == "searching")
                        .count();
                    let no_releases_count = episode_statuses
                        .iter()
                        .filter(|e| e.state == "no_releases")
                        .count();
                    let unreleased_count = episode_statuses
                        .iter()
                        .filter(|e| e.state == "unreleased")
                        .count();

                    if searching_count > 0 {
                        diagnostics.state = "searching".into();
                        diagnostics.searching = true;
                        diagnostics.can_retry_search = false;
                        if no_releases_count > 0 || unreleased_count > 0 {
                            let mut parts = vec![format!("Searching {searching_count}")];
                            if no_releases_count > 0 {
                                parts.push(format!("{no_releases_count} no match yet"));
                            }
                            if unreleased_count > 0 {
                                parts.push(format!("{unreleased_count} waiting for release"));
                            }
                            diagnostics.summary = parts.join(" · ");
                        } else {
                            diagnostics.summary = "Searching for a matching release.".into();
                        }
                    } else if no_releases_count > 0 && unreleased_count > 0 {
                        diagnostics.state = "no_releases".into();
                        diagnostics.searching = false;
                        diagnostics.can_retry_search = true;
                        diagnostics.summary = format!(
                            "{no_releases_count} no match yet · {unreleased_count} waiting for release"
                        );
                    } else if unreleased_count > 0 {
                        diagnostics.state = "unreleased".into();
                        diagnostics.searching = false;
                        diagnostics.can_retry_search = false;
                        diagnostics.summary = if unreleased_count == 1 {
                            "Waiting for release.".into()
                        } else {
                            format!("{unreleased_count} episodes waiting for release.")
                        };
                    } else {
                        diagnostics.state = "no_releases".into();
                        diagnostics.searching = false;
                        diagnostics.can_retry_search = true;
                        diagnostics.summary =
                            "Monitored. No matching release has been picked up yet.".into();
                    }
                }
                PendingRequest {
                    request_id: format!("pending-tv:{}", s.tvdb_id),
                    media_type: MediaType::Tv,
                    tmdb_id: s.tmdb_id,
                    tvdb_id: Some(s.tvdb_id),
                    title: s.title,
                    seasons,
                    episodes: ep_refs,
                    episode_statuses,
                    diagnostics,
                }
            })
            .collect())
    }

    pub async fn list_requests(&self) -> PendingRequestsResponse {
        let (movies, series) = tokio::join!(self.pending_movies(), self.pending_series());
        let mut result = PendingRequestsResponse::default();
        for (service, items) in [("Radarr", movies), ("Sonarr", series)] {
            match items {
                Ok(items) => result.requests.extend(items),
                Err(_) => result.warnings.push(format!(
                    "Could not load {service} requests. Check the service and refresh."
                )),
            }
        }
        result
            .requests
            .sort_by_cached_key(|r| r.title.to_lowercase());
        result
    }

    // Re-check the live inventory before acting on a potentially stale screen.
    // Never drain a transfer that started since the user opened Requests.
    async fn act_on_pending(&self, request_id: &str, action: Action) -> CoreResult<()> {
        let stale =
            || CoreError::Conflict("Request is no longer pending. Refresh Requests.".into());
        let (kind, rest) = request_id.split_once(':').ok_or_else(stale)?;
        match kind {
            "pending-movie" => {
                let id = rest.parse::<u64>().map_err(|_| stale())?;
                let client = self.radarr.as_ref().ok_or_else(stale)?;
                let movie = missing_movies(client.as_ref())
                    .await?
                    .into_iter()
                    .find(|m| m.tmdb_id == id)
                    .ok_or_else(stale)?;
                match action {
                    Action::Retry => client.trigger_movie_search(movie.id).await,
                    Action::Cancel => client.delete_movie(movie.id, false).await,
                }
            }
            "pending-tv" => {
                let id = rest.parse::<u64>().map_err(|_| stale())?;
                let client = self.sonarr.as_ref().ok_or_else(stale)?;
                let info = missing_series(client.as_ref())
                    .await?
                    .into_iter()
                    .find(|i| i.series.tvdb_id == id)
                    .ok_or_else(stale)?;
                match action {
                    Action::Retry if info.seasons.is_empty() && info.episodes.is_empty() => {
                        Err(CoreError::Conflict(
                            "Select a season in Sonarr before searching.".into(),
                        ))
                    }
                    Action::Retry => self.smart_search_series(client, info.series.id, None).await,
                    Action::Cancel => {
                        if !info.seasons.is_empty() || info.episodes.is_empty() {
                            client
                                .unmonitor_seasons(info.series.id, &info.seasons)
                                .await?;
                        }
                        let mut ep_ids_to_unmonitor: Vec<u64> =
                            info.episodes.iter().map(|e| e.id).collect();
                        for ep in &info.all_episodes {
                            if ep.monitored
                                && !ep.has_file
                                && !info.queued_ep_ids.contains(&ep.id)
                                && info.seasons.contains(&ep.season_number)
                                && !ep_ids_to_unmonitor.contains(&ep.id)
                            {
                                ep_ids_to_unmonitor.push(ep.id);
                            }
                        }
                        if !ep_ids_to_unmonitor.is_empty() {
                            client
                                .set_episodes_monitored(&ep_ids_to_unmonitor, false)
                                .await?;
                        }
                        if info.seasons.is_empty()
                            && !info.episodes.is_empty()
                            && !info.has_active_transfers
                        {
                            let any_season_monitored = info
                                .series
                                .seasons
                                .iter()
                                .any(|s| s.season_number > 0 && s.monitored);
                            if !any_season_monitored {
                                client.set_series_monitored(info.series.id, false).await?;
                            }
                        }
                        Ok(())
                    }
                }
            }
            "pending-tv-ep" => {
                let (tvdb_str, ep_str) = rest.split_once(':').ok_or_else(stale)?;
                let tvdb_id = tvdb_str.parse::<u64>().map_err(|_| stale())?;
                let episode_id = ep_str.parse::<u64>().map_err(|_| stale())?;
                let client = self.sonarr.as_ref().ok_or_else(stale)?;
                let info = missing_series(client.as_ref())
                    .await?
                    .into_iter()
                    .find(|i| i.series.tvdb_id == tvdb_id)
                    .ok_or_else(stale)?;
                let ep = info
                    .all_episodes
                    .iter()
                    .find(|e| {
                        e.id == episode_id
                            && e.monitored
                            && !e.has_file
                            && !info.queued_ep_ids.contains(&e.id)
                    })
                    .ok_or_else(stale)?;
                match action {
                    Action::Retry => {
                        client.trigger_episode_search(&[ep.id]).await?;
                        Ok(())
                    }
                    Action::Cancel => {
                        client.set_episodes_monitored(&[ep.id], false).await?;
                        let other_monitored_missing = info.all_episodes.iter().any(|e| {
                            e.id != ep.id
                                && e.season_number > 0
                                && e.monitored
                                && !e.has_file
                                && !info.queued_ep_ids.contains(&e.id)
                        });
                        if !other_monitored_missing && !info.has_active_transfers {
                            if !info.seasons.is_empty() {
                                client
                                    .unmonitor_seasons(info.series.id, &info.seasons)
                                    .await?;
                            }
                            client.set_series_monitored(info.series.id, false).await?;
                        }
                        Ok(())
                    }
                }
            }
            _ => Err(CoreError::Validation("Invalid pending request ID".into())),
        }
    }

    pub async fn retry_pending(&self, id: &str) -> CoreResult<RetrySearchResponse> {
        self.act_on_pending(id, Action::Retry).await?;
        Ok(RetrySearchResponse {
            triggered: true,
            message: "Search started".into(),
        })
    }

    pub(super) async fn cancel_pending(&self, id: &str) -> CoreResult<()> {
        self.act_on_pending(id, Action::Cancel).await
    }
}

enum Action {
    Retry,
    Cancel,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_season_selection_stays_visible_until_resolved() {
        let mut series = SonarrSeries {
            tmdb_id: None,
            id: 1,
            tvdb_id: 2,
            title: "News".into(),
            monitored: true,
            seasons: vec![crate::services::SonarrSeason {
                season_number: 2026,
                monitored: false,
                episode_file_count: 0,
                episode_count: 3,
            }],
        };
        assert_eq!(pending_seasons(&series), Some(vec![]));
        series.seasons[0].monitored = true;
        assert_eq!(pending_seasons(&series), Some(vec![2026]));
        series.seasons[0].episode_file_count = 3;
        assert_eq!(pending_seasons(&series), None);
        series.seasons[0].monitored = false;
        assert_eq!(pending_seasons(&series), None);
    }

    #[test]
    fn pending_episodes_remain_visible_while_sibling_episode_downloads() {
        let series = SonarrSeries {
            tmdb_id: Some(224377),
            id: 9,
            tvdb_id: 433637,
            title: "Harry Potter".into(),
            monitored: true,
            seasons: vec![crate::services::SonarrSeason {
                season_number: 1,
                monitored: false,
                episode_file_count: 0,
                episode_count: 2,
            }],
        };
        let eps = vec![
            SonarrEpisode {
                id: 102,
                series_id: 9,
                season_number: 1,
                episode_number: 2,
                title: Some("The Sorting Hat".into()),
                monitored: true,
                has_file: false,
                air_date_utc: Some("2026-12-26T02:00:00Z".into()),
            },
            SonarrEpisode {
                id: 103,
                series_id: 9,
                season_number: 1,
                episode_number: 3,
                title: Some("Episode 3".into()),
                monitored: true,
                has_file: false,
                air_date_utc: Some("2099-01-04T01:00:00Z".into()),
            },
        ];
        // When only E02 is downloading and E03 is also monitored, E03 remains pending while E02 is excluded.
        let queued: HashSet<u64> = [102].into_iter().collect();
        let (seasons, pending_eps) = pending_selection(&series, &eps, &queued).unwrap();
        assert!(seasons.is_empty());
        assert_eq!(pending_eps.len(), 1);
        assert_eq!(pending_eps[0].episode_number, 3);

        // When ALL monitored episodes are downloading, nothing is duplicated in pending.
        let all_queued: HashSet<u64> = [102, 103].into_iter().collect();
        assert!(pending_selection(&series, &eps, &all_queued).is_none());
    }

    #[test]
    fn search_is_scoped_to_the_requested_title() {
        let empty = HashSet::new();
        let mut checks = Checks {
            indexers: 2,
            clients: 1,
            health: vec![],
            commands: vec![ArrCommand {
                name: "MoviesSearch".into(),
                status: "started".into(),
                target_ids: vec![7],
                episode_ids: vec![],
                season_number: None,
            }],
        };
        let searching = checks.diagnostics(MediaType::Movie, 7, &empty, false);
        assert!(searching.searching);
        assert!(!searching.can_retry_search);
        checks.commands = vec![ArrCommand {
            name: "RefreshMovie".into(),
            status: "started".into(),
            target_ids: vec![7],
            episode_ids: vec![],
            season_number: None,
        }];
        assert!(checks.diagnostics(MediaType::Movie, 7, &empty, false).searching);
        assert_eq!(
            checks.diagnostics(MediaType::Movie, 8, &empty, false).state,
            "no_releases"
        );
        let unreleased = checks.diagnostics(MediaType::Movie, 8, &empty, true);
        assert_eq!(unreleased.state, "unreleased");
        assert!(!unreleased.can_retry_search);
        checks.indexers = 0;
        let blocked = checks.diagnostics(MediaType::Tv, 8, &empty, false);
        assert_eq!(blocked.state, "blocked");
        assert!(!blocked.can_retry_search);
        assert!(blocked.summary.contains("TV"));

        // EpisodeSearch matches via episode_ids without leaking to unrelated series
        checks.indexers = 1;
        checks.commands = vec![ArrCommand {
            name: "EpisodeSearch".into(),
            status: "started".into(),
            target_ids: vec![],
            episode_ids: vec![2125],
            season_number: None,
        }];
        let ep_set: HashSet<u64> = [2125, 2126].into_iter().collect();
        assert!(checks.diagnostics(MediaType::Tv, 7, &ep_set, false).searching);
        assert!(!checks.diagnostics(MediaType::Tv, 99, &empty, false).searching);

        // Per-episode status isolates EpisodeSearch to the targeted episode and marks unaired episodes unreleased
        let aired_ep = SonarrEpisode {
            id: 2125,
            series_id: 7,
            season_number: 1,
            episode_number: 1,
            title: Some("Pilot".into()),
            monitored: true,
            has_file: false,
            air_date_utc: Some("2020-01-01T00:00:00Z".into()),
        };
        let idle_ep = SonarrEpisode {
            id: 2126,
            series_id: 7,
            season_number: 1,
            episode_number: 2,
            title: None,
            monitored: true,
            has_file: false,
            air_date_utc: Some("2020-01-08T00:00:00Z".into()),
        };
        let future_ep = SonarrEpisode {
            id: 2127,
            series_id: 7,
            season_number: 1,
            episode_number: 3,
            title: Some("The Future".into()),
            monitored: true,
            has_file: false,
            air_date_utc: Some("2099-01-04T01:00:00Z".into()),
        };
        let now = now_unix_secs();
        let st1 = checks.pending_episode(433637, 7, &aired_ep, now);
        assert_eq!(st1.request_id, "pending-tv-ep:433637:2125");
        assert_eq!(st1.state, "searching");
        assert!(st1.searching);
        assert!(!st1.can_retry_search);

        let st2 = checks.pending_episode(433637, 7, &idle_ep, now);
        assert_eq!(st2.state, "no_releases");
        assert!(!st2.searching);
        assert!(st2.can_retry_search);

        let st3 = checks.pending_episode(433637, 7, &future_ep, now);
        assert_eq!(st3.state, "unreleased");
        assert_eq!(st3.air_date.as_deref(), Some("2099-01-04"));
        assert!(!st3.searching);
        assert!(!st3.can_retry_search);
    }
}
