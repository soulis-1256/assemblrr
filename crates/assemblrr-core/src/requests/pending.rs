use super::RequestEngine;
use crate::error::{CoreError, CoreResult};
use crate::services::{
    ArrCommand, ArrHealthCheck, RadarrClient, RadarrMovie, SonarrClient, SonarrSeries,
};
use assemblrr_protocol::{
    MediaType, PendingRequest, PendingRequestsResponse, RequestDiagnostics, RetrySearchResponse,
};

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

async fn missing_series(client: &dyn SonarrClient) -> CoreResult<Vec<(SonarrSeries, Vec<u32>)>> {
    let (series, queue) = tokio::try_join!(client.list_series(), client.get_queue())?;
    Ok(series
        .into_iter()
        .filter(|s| {
            s.monitored
                && !queue
                    .iter()
                    .any(|q| q.series_id == Some(s.id) || q.tvdb_id == Some(s.tvdb_id))
        })
        .filter_map(|s| pending_seasons(&s).map(|seasons| (s, seasons)))
        .collect())
}

// Sonarr can monitor a series without monitoring any season, e.g. when
// the catalog uses sequential seasons and Sonarr uses broadcast years.
fn pending_seasons(series: &SonarrSeries) -> Option<Vec<u32>> {
    let seasons: Vec<_> = series
        .seasons
        .iter()
        .filter(|s| {
            s.season_number > 0
                && s.monitored
                && (s.episode_file_count == 0 || s.episode_file_count < s.episode_count)
        })
        .map(|s| s.season_number)
        .collect();
    let no_selection = series
        .seasons
        .iter()
        .all(|s| !s.monitored && s.episode_file_count == 0);
    (!seasons.is_empty() || no_selection).then_some(seasons)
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
    fn diagnostics(&self, media: MediaType, id: u64, unreleased: bool) -> RequestDiagnostics {
        let searching = self.commands.iter().any(|c| {
            (c.name.ends_with("Search")
                || matches!(c.name.as_str(), "RefreshMovie" | "RefreshSeries"))
                && c.target_ids.contains(&id)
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
            can_retry_search: state != "blocked" && !searching,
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
        Ok(movies
            .into_iter()
            .map(|m| PendingRequest {
                request_id: format!("pending-movie:{}", m.tmdb_id),
                media_type: MediaType::Movie,
                tmdb_id: Some(m.tmdb_id),
                tvdb_id: None,
                title: m.title,
                seasons: vec![],
                diagnostics: checks.diagnostics(
                    MediaType::Movie,
                    m.id,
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
        Ok(series
            .into_iter()
            .map(|(s, seasons)| {
                let upcoming = s
                    .seasons
                    .iter()
                    .filter(|season| seasons.contains(&season.season_number))
                    .all(|season| season.episode_count == 0);
                let mut diagnostics = checks.diagnostics(MediaType::Tv, s.id, upcoming);
                if seasons.is_empty() {
                    diagnostics.state = "blocked".into();
                    diagnostics.can_retry_search = false;
                    diagnostics.summary = "Sonarr is tracking this series without any seasons. Check the season numbering in Sonarr.".into();
                }
                PendingRequest {
                    request_id: format!("pending-tv:{}", s.tvdb_id),
                    media_type: MediaType::Tv,
                    tmdb_id: s.tmdb_id,
                    tvdb_id: Some(s.tvdb_id),
                    title: s.title,
                    seasons,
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
        let (kind, id) = request_id.split_once(':').ok_or_else(stale)?;
        let id = id.parse::<u64>().map_err(|_| stale())?;
        match kind {
            "pending-movie" => {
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
                let client = self.sonarr.as_ref().ok_or_else(stale)?;
                let (series, seasons) = missing_series(client.as_ref())
                    .await?
                    .into_iter()
                    .find(|(s, _)| s.tvdb_id == id)
                    .ok_or_else(stale)?;
                match action {
                    Action::Retry if seasons.is_empty() => Err(CoreError::Conflict(
                        "Select a season in Sonarr before searching.".into(),
                    )),
                    Action::Retry => client.trigger_series_search(series.id).await,
                    Action::Cancel => client.unmonitor_seasons(series.id, &seasons).await,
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
    fn search_is_scoped_to_the_requested_title() {
        let mut checks = Checks {
            indexers: 2,
            clients: 1,
            health: vec![],
            commands: vec![ArrCommand {
                name: "MoviesSearch".into(),
                status: "started".into(),
                target_ids: vec![7],
            }],
        };
        let searching = checks.diagnostics(MediaType::Movie, 7, false);
        assert!(searching.searching);
        assert!(!searching.can_retry_search);
        checks.commands = vec![ArrCommand {
            name: "RefreshMovie".into(),
            status: "started".into(),
            target_ids: vec![7],
        }];
        assert!(checks.diagnostics(MediaType::Movie, 7, false).searching);
        assert_eq!(
            checks.diagnostics(MediaType::Movie, 8, false).state,
            "no_releases"
        );
        assert_eq!(
            checks.diagnostics(MediaType::Movie, 8, true).state,
            "unreleased"
        );
        checks.indexers = 0;
        let blocked = checks.diagnostics(MediaType::Tv, 8, false);
        assert_eq!(blocked.state, "blocked");
        assert!(!blocked.can_retry_search);
        assert!(blocked.summary.contains("TV"));
    }
}
