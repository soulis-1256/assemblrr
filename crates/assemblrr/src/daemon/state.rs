use std::path::PathBuf;
use std::sync::Arc;

use assemblrr_core::catalog::CatalogEngine;
use assemblrr_core::compose::compose_file_paths;
use assemblrr_core::config::{read_trimmed_file, Config, EndpointsConfig};
use assemblrr_core::docker::{expected_services, ContainerPsRow, DockerRunner};
use assemblrr_core::events::EventBus;
use assemblrr_core::playback::PlaybackEngine;
use assemblrr_core::requests::RequestEngine;
use assemblrr_core::services::{
    read_bazarr_api_key, JellyfinClient, QbitClient, RadarrClient, ReqwestBazarrClient,
    ReqwestJellyfinClient, ReqwestProwlarrClient, ReqwestQbitClient, ReqwestRadarrClient,
    ReqwestSeerrMetadataClient, ReqwestSonarrClient, ReqwestTmdbClient, SonarrClient, TmdbClient,
};
use assemblrr_protocol::{ServiceStatus, StackHealthIssue};
use tokio::sync::{Notify, OwnedSemaphorePermit, RwLock, Semaphore};

pub struct RuntimeClients {
    pub tmdb: Arc<dyn TmdbClient>,
    pub jellyfin: Arc<ReqwestJellyfinClient>,
    pub radarr: Option<Arc<dyn RadarrClient>>,
    pub sonarr: Option<Arc<dyn SonarrClient>>,
    pub qbit: Option<Arc<dyn QbitClient>>,
    pub request_engine: Arc<RequestEngine>,
}

pub struct AppState {
    pub port: u16,
    pub daemon_token: String,
    pub config_path: PathBuf,
    pub config: RwLock<Option<Config>>,
    pub docker: Arc<dyn DockerRunner>,
    pub events: EventBus,
    // Only an active apply produces setup.* events. Other stack mutations
    // also need exclusive access but must never look like an apply to clients.
    pub setup_lock: Arc<RwLock<()>>,
    stack_lock: Arc<Semaphore>,
    pub shutdown: Arc<Notify>,
    pub clients: RwLock<RuntimeClients>,
}

impl AppState {
    pub fn new(
        port: u16,
        daemon_token: String,
        config_path: PathBuf,
        initial_cfg: Option<Config>,
        docker: Arc<dyn DockerRunner>,
        events: EventBus,
    ) -> Self {
        let runtime = build_runtime_clients(initial_cfg.as_ref(), &config_path, events.clone());
        Self {
            port,
            daemon_token,
            config_path,
            config: RwLock::new(initial_cfg),
            docker,
            events,
            setup_lock: Arc::new(RwLock::new(())),
            stack_lock: Arc::new(Semaphore::new(1)),
            shutdown: Arc::new(Notify::new()),
            clients: RwLock::new(runtime),
        }
    }

    pub fn request_shutdown(&self) -> assemblrr_core::CoreResult<()> {
        // Reject shutdown during an apply, then prevent new writes while HTTP drains.
        let _guard = self.try_stack_write()?;
        self.stack_lock.close();
        self.shutdown.notify_one();
        Ok(())
    }

    /// Hold from the first config read through the runtime reload to prevent
    /// concurrent writes from replacing each other's changes.
    pub fn try_stack_write(&self) -> assemblrr_core::CoreResult<OwnedSemaphorePermit> {
        self.stack_lock.clone().try_acquire_owned().map_err(|_| {
            assemblrr_core::CoreError::Conflict(
                "Another stack operation is in progress. Try again when it finishes.".into(),
            )
        })
    }

    pub async fn current_config(&self) -> Option<Config> {
        self.config.read().await.clone()
    }

    pub async fn reload_config(&self, cfg: Config) {
        let runtime = build_runtime_clients(Some(&cfg), &self.config_path, self.events.clone());
        *self.config.write().await = Some(cfg);
        *self.clients.write().await = runtime;
    }

    pub async fn jellyfin_client(&self) -> Arc<dyn JellyfinClient> {
        self.clients.read().await.jellyfin.clone()
    }

    pub async fn catalog_engine(&self) -> CatalogEngine {
        let guard = self.clients.read().await;
        CatalogEngine::new(
            guard.tmdb.clone(),
            guard.jellyfin.clone(),
            guard.radarr.clone(),
            guard.sonarr.clone(),
            guard.qbit.clone(),
        )
    }

    pub async fn playback_engine(&self) -> PlaybackEngine {
        let jf = self.jellyfin_client().await;
        PlaybackEngine::new(jf)
    }

    pub async fn request_engine_and_jf_key(&self) -> (Arc<RequestEngine>, Option<String>) {
        let engine = self.clients.read().await.request_engine.clone();
        let jf_key = self
            .config
            .read()
            .await
            .as_ref()
            .and_then(|c| c.read_jellyfin_api_key());
        (engine, jf_key)
    }

    pub async fn prowlarr_client(&self) -> Option<ReqwestProwlarrClient> {
        let cfg = self.current_config().await?;
        let key = cfg.read_arr_api_key("prowlarr")?;
        Some(ReqwestProwlarrClient::new(&cfg.endpoints.prowlarr_url, key))
    }

    pub async fn bazarr_client(&self) -> Option<ReqwestBazarrClient> {
        let cfg = self.current_config().await?;
        let key = read_bazarr_api_key(&cfg.paths.install_dir)?;
        Some(ReqwestBazarrClient::new(&cfg.endpoints.bazarr_url, key))
    }

    pub async fn radarr_direct_client(&self) -> Option<ReqwestRadarrClient> {
        let cfg = self.current_config().await?;
        let key = cfg.read_arr_api_key("radarr")?;
        Some(ReqwestRadarrClient::new(&cfg.endpoints.radarr_url, Some(key)))
    }

    pub async fn sonarr_direct_client(&self) -> Option<ReqwestSonarrClient> {
        let cfg = self.current_config().await?;
        let key = cfg.read_arr_api_key("sonarr")?;
        Some(ReqwestSonarrClient::new(&cfg.endpoints.sonarr_url, Some(key)))
    }

    pub async fn refresh_arr_health(&self) {
        let (radarr, sonarr) = {
            let guard = self.clients.read().await;
            (guard.radarr.clone(), guard.sonarr.clone())
        };
        tokio::join!(
            async {
                if let Some(r) = radarr {
                    let _ = r.check_health().await;
                }
            },
            async {
                if let Some(s) = sonarr {
                    let _ = s.check_health().await;
                }
            },
        );
    }

    pub async fn collect_arr_health_issues(&self) -> Vec<StackHealthIssue> {
        let (radarr, sonarr) = {
            let guard = self.clients.read().await;
            (guard.radarr.clone(), guard.sonarr.clone())
        };
        let mut issues = Vec::new();
        let (r_res, s_res) = tokio::join!(
            async {
                match radarr {
                    Some(r) => r.get_health().await.unwrap_or_default(),
                    None => vec![],
                }
            },
            async {
                match sonarr {
                    Some(s) => s.get_health().await.unwrap_or_default(),
                    None => vec![],
                }
            },
        );
        for h in r_res {
            issues.push(StackHealthIssue {
                service: "radarr".to_string(),
                severity: h.severity,
                message: h.message,
            });
        }
        for h in s_res {
            issues.push(StackHealthIssue {
                service: "sonarr".to_string(),
                severity: h.severity,
                message: h.message,
            });
        }
        issues
    }

    pub async fn query_stack_rows(&self, cfg: Option<&Config>) -> Vec<ContainerPsRow> {
        if let Some(c) = cfg {
            let files = compose_file_paths(c);
            if !files.is_empty() && files.iter().all(|f| f.exists()) {
                if let Ok(rows) = self.docker.compose_ps(&c.paths.install_dir, &files).await {
                    if !rows.is_empty() {
                        return rows;
                    }
                }
            }
        }
        let known_names: Vec<String> = expected_services(cfg)
            .into_iter()
            .map(|(id, _, _)| id.to_string())
            .collect();
        self.docker
            .list_known_containers(&known_names)
            .await
            .unwrap_or_default()
    }
}

/// Returns true while core download/arr services are still booting, so
/// transient inter-service startup alerts (e.g. Sonarr <-> qBittorrent) are
/// suppressed until containers finish starting.
pub fn core_services_settling(services: &[ServiceStatus]) -> bool {
    const CORE_IDS: &[&str] = &[
        "gluetun",
        "qbittorrent",
        "radarr",
        "sonarr",
        "prowlarr",
        "sabnzbd",
    ];
    let any_active = services
        .iter()
        .any(|s| s.ready || s.state == "starting" || s.state == "running");
    if !any_active {
        return false;
    }
    services
        .iter()
        .any(|s| CORE_IDS.contains(&s.id.as_str()) && s.state == "starting")
}

fn build_runtime_clients(
    cfg: Option<&Config>,
    _config_path: &std::path::Path,
    events: EventBus,
) -> RuntimeClients {
    let endpoints: EndpointsConfig = cfg
        .map(|c| c.endpoints.clone())
        .unwrap_or_default();

    // Default to local Seerr for TMDB discovery so no personal TMDB key needs to
    // be bundled in public builds; power users can still override via config/env.
    let explicit_tmdb = cfg
        .and_then(Config::resolve_explicit_tmdb_token)
        .or_else(|| {
            std::env::var("ASSEMBLRR_TMDB_TOKEN")
                .ok()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
        });

    let tmdb: Arc<dyn TmdbClient> = if let Some(tok) = explicit_tmdb {
        Arc::new(ReqwestTmdbClient::new(Some(tok)))
    } else if let Some(c) = cfg {
        Arc::new(ReqwestSeerrMetadataClient::new(
            &endpoints.seerr_url,
            c.paths.install_dir.clone(),
        ))
    } else {
        Arc::new(ReqwestTmdbClient::new(None))
    };
    let jellyfin = Arc::new(ReqwestJellyfinClient::new(&endpoints.jellyfin_url));

    let radarr_key = cfg.and_then(|c| c.read_arr_api_key("radarr"));
    let radarr: Option<Arc<dyn RadarrClient>> = radarr_key
        .map(|k| Arc::new(ReqwestRadarrClient::new(&endpoints.radarr_url, Some(k))) as Arc<dyn RadarrClient>);

    let sonarr_key = cfg.and_then(|c| c.read_arr_api_key("sonarr"));
    let sonarr: Option<Arc<dyn SonarrClient>> = sonarr_key
        .map(|k| Arc::new(ReqwestSonarrClient::new(&endpoints.sonarr_url, Some(k))) as Arc<dyn SonarrClient>);

    let qbit: Option<Arc<dyn QbitClient>> = cfg.map(|c| {
        let sec = c.secrets_dir();
        let u = read_trimmed_file(&sec.join("auth_username.txt"))
            .unwrap_or_else(|| c.account.username.clone());
        let p = read_trimmed_file(&sec.join("auth_password.txt")).unwrap_or_default();
        Arc::new(ReqwestQbitClient::with_credentials(&endpoints.qbit_url, u, p))
            as Arc<dyn QbitClient>
    });

    let request_engine = Arc::new(RequestEngine::new(
        tmdb.clone(),
        jellyfin.clone(),
        radarr.clone(),
        sonarr.clone(),
        qbit.clone(),
        events,
    ));

    RuntimeClients {
        tmdb,
        jellyfin,
        radarr,
        sonarr,
        qbit,
        request_engine,
    }
}
