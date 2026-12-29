use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, UdpSocket};
use std::path::PathBuf;
use std::sync::{Arc, RwLock as StdRwLock};
use std::time::{Duration, Instant};

use assemblrr_core::catalog::CatalogEngine;
use assemblrr_core::compose::compose_file_paths;
use assemblrr_core::config::{read_trimmed_file, Config, EndpointsConfig};
use assemblrr_core::docker::{expected_services, ContainerPsRow, DockerRunner};
use assemblrr_core::events::EventBus;
use assemblrr_core::playback::PlaybackEngine;
use assemblrr_core::profile::ProfileStore;
use assemblrr_core::requests::RequestEngine;
use assemblrr_core::services::{
    read_bazarr_api_key, JellyfinClient, JellyfinUserInfo, QbitClient, RadarrClient,
    ReqwestBazarrClient, ReqwestJellyfinClient, ReqwestProwlarrClient, ReqwestQbitClient,
    ReqwestRadarrClient, ReqwestSeerrMetadataClient, ReqwestSonarrClient, SonarrClient,
    TmdbClient,
};
use assemblrr_core::{CoreError, CoreResult};
use assemblrr_protocol::{ConnectedClient, ServiceStatus, StackHealthIssue, WsEvent};
use axum::http::{header, HeaderMap};
use tokio::sync::{Notify, OwnedSemaphorePermit, RwLock, Semaphore};

const JELLYFIN_TOKEN_CACHE_TTL: Duration = Duration::from_secs(60);
const RECENT_HTTP_CLIENT_TTL: Duration = Duration::from_secs(120);

struct CachedJellyfinUser {
    user: JellyfinUserInfo,
    expires_at: Instant,
}

#[derive(Debug, Clone)]
struct ActiveWsClient {
    id: u64,
    user: String,
    role: String,
    client: String,
    peer_ip: String,
    is_local: bool,
    connected_at: Instant,
}

#[derive(Debug, Clone)]
struct RecentHttpClient {
    id: u64,
    user: String,
    role: String,
    client: String,
    peer_ip: String,
    is_local: bool,
    first_seen: Instant,
    last_seen: Instant,
    transport: String,
}

#[derive(Debug, Default)]
struct ClientRegistry {
    next_id: u64,
    ws: Vec<ActiveWsClient>,
    recent_http: Vec<RecentHttpClient>,
}

impl ClientRegistry {
    fn alloc_id(&mut self) -> u64 {
        self.next_id = self.next_id.saturating_add(1).max(1);
        self.next_id
    }

    fn prune_http(&mut self, now: Instant) {
        self.recent_http
            .retain(|c| now.saturating_duration_since(c.last_seen) <= RECENT_HTTP_CLIENT_TTL);
    }

    fn snapshot(&mut self, now: Instant) -> Vec<ConnectedClient> {
        self.prune_http(now);
        let mut out = Vec::with_capacity(self.ws.len() + self.recent_http.len());
        for ws in &self.ws {
            let is_streaming = self.recent_http.iter().any(|h| {
                h.transport == "stream"
                    && h.peer_ip == ws.peer_ip
                    && h.user.eq_ignore_ascii_case(&ws.user)
            });
            out.push(ConnectedClient {
                id: ws.id,
                user: ws.user.clone(),
                role: ws.role.clone(),
                client: ws.client.clone(),
                peer_ip: ws.peer_ip.clone(),
                is_local: ws.is_local,
                connected_secs: now.saturating_duration_since(ws.connected_at).as_secs(),
                transport: if is_streaming {
                    "stream".to_string()
                } else {
                    "ws".to_string()
                },
            });
        }
        for http in &self.recent_http {
            let shadowed = self.ws.iter().any(|ws| {
                ws.peer_ip == http.peer_ip && ws.user.eq_ignore_ascii_case(&http.user)
            });
            if shadowed {
                continue;
            }
            out.push(ConnectedClient {
                id: http.id,
                user: http.user.clone(),
                role: http.role.clone(),
                client: http.client.clone(),
                peer_ip: http.peer_ip.clone(),
                is_local: http.is_local,
                connected_secs: now.saturating_duration_since(http.first_seen).as_secs(),
                transport: http.transport.clone(),
            });
        }
        out
    }
}

/// RAII guard that removes a WebSocket client from [`AppState`] on disconnect
/// and notifies admin subscribers immediately.
pub struct WsClientGuard {
    state: Arc<AppState>,
    id: u64,
}

impl Drop for WsClientGuard {
    fn drop(&mut self) {
        let snapshot = {
            let Ok(mut reg) = self.state.client_registry.write() else {
                return;
            };
            let before = reg.ws.len();
            reg.ws.retain(|c| c.id != self.id);
            if reg.ws.len() == before {
                return;
            }
            reg.snapshot(Instant::now())
        };
        self.state
            .events
            .publish(WsEvent::ClientsChanged { clients: snapshot });
    }
}

pub struct RuntimeClients {
    pub tmdb: Arc<dyn TmdbClient>,
    pub jellyfin: Arc<dyn JellyfinClient>,
    pub radarr: Option<Arc<dyn RadarrClient>>,
    pub sonarr: Option<Arc<dyn SonarrClient>>,
    pub qbit: Option<Arc<dyn QbitClient>>,
    pub request_engine: Arc<RequestEngine>,
}

pub struct AppState {
    pub bind_ip: IpAddr,
    pub port: u16,
    pub started_at: Instant,
    pub daemon_token: String,
    pub config_path: PathBuf,
    pub config: RwLock<Option<Config>>,
    pub docker: Arc<dyn DockerRunner>,
    pub events: EventBus,
    pub profiles: Arc<ProfileStore>,
    /// Streaming HTTP client (connect timeout only, no body timeout) for the
    /// single-port Jellyfin media proxy.
    pub media_http: reqwest::Client,
    jf_user_cache: RwLock<HashMap<String, CachedJellyfinUser>>,
    client_registry: StdRwLock<ClientRegistry>,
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
        state_dir: PathBuf,
        initial_cfg: Option<Config>,
        docker: Arc<dyn DockerRunner>,
        events: EventBus,
    ) -> Self {
        let runtime = build_runtime_clients(initial_cfg.as_ref(), &config_path, events.clone());
        let media_http = reqwest::Client::builder()
            .no_proxy()
            .connect_timeout(Duration::from_secs(10))
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());
        Self {
            bind_ip: IpAddr::V4(Ipv4Addr::LOCALHOST),
            port,
            started_at: Instant::now(),
            daemon_token,
            config_path,
            config: RwLock::new(initial_cfg),
            docker,
            events,
            profiles: Arc::new(ProfileStore::new(&state_dir)),
            media_http,
            jf_user_cache: RwLock::new(HashMap::new()),
            client_registry: StdRwLock::new(ClientRegistry::default()),
            setup_lock: Arc::new(RwLock::new(())),
            stack_lock: Arc::new(Semaphore::new(1)),
            shutdown: Arc::new(Notify::new()),
            clients: RwLock::new(runtime),
        }
    }

    pub fn with_bind_ip(mut self, bind_ip: IpAddr) -> Self {
        self.bind_ip = bind_ip;
        self
    }

    pub fn uptime_secs(&self) -> u64 {
        self.started_at.elapsed().as_secs()
    }

    pub fn lan_addresses(&self) -> Vec<String> {
        detect_lan_addresses(self.bind_ip)
    }

    pub fn register_ws_client(
        self: &Arc<Self>,
        user: String,
        role: String,
        client: String,
        peer_ip: String,
        is_local: bool,
    ) -> WsClientGuard {
        let (id, snapshot) = {
            let mut reg = self
                .client_registry
                .write()
                .expect("client registry lock poisoned");
            let id = reg.alloc_id();
            let now = Instant::now();
            reg.ws.push(ActiveWsClient {
                id,
                user,
                role,
                client,
                peer_ip,
                is_local,
                connected_at: now,
            });
            let snap = reg.snapshot(now);
            (id, snap)
        };
        self.events
            .publish(WsEvent::ClientsChanged { clients: snapshot });
        WsClientGuard {
            state: Arc::clone(self),
            id,
        }
    }

    pub fn record_http_client(
        &self,
        user: String,
        role: String,
        client: String,
        peer_ip: String,
        is_local: bool,
        transport: &str,
    ) {
        let maybe_snapshot = {
            let Ok(mut reg) = self.client_registry.write() else {
                return;
            };
            let now = Instant::now();
            reg.prune_http(now);
            let mut changed = false;
            if let Some(existing) = reg.recent_http.iter_mut().find(|c| {
                c.peer_ip == peer_ip && c.user.eq_ignore_ascii_case(&user)
            }) {
                existing.last_seen = now;
                if transport == "stream" && existing.transport != "stream" {
                    existing.transport = "stream".to_string();
                    changed = true;
                }
                if (existing.client == "Local Client" || existing.client == "Remote Client")
                    && client != existing.client
                {
                    existing.client = client;
                    changed = true;
                }
            } else {
                let id = reg.alloc_id();
                let shadowed = reg.ws.iter().any(|ws| {
                    ws.peer_ip == peer_ip && ws.user.eq_ignore_ascii_case(&user)
                });
                reg.recent_http.push(RecentHttpClient {
                    id,
                    user,
                    role,
                    client,
                    peer_ip,
                    is_local,
                    first_seen: now,
                    last_seen: now,
                    transport: transport.to_string(),
                });
                if !shadowed || transport == "stream" {
                    changed = true;
                }
            }
            if changed {
                Some(reg.snapshot(now))
            } else {
                None
            }
        };
        if let Some(clients) = maybe_snapshot {
            self.events.publish(WsEvent::ClientsChanged { clients });
        }
    }

    pub fn connected_clients_snapshot(&self) -> Vec<ConnectedClient> {
        let Ok(mut reg) = self.client_registry.write() else {
            return Vec::new();
        };
        reg.snapshot(Instant::now())
    }

    pub fn request_shutdown(&self) -> CoreResult<()> {
        // Reject shutdown during an apply, then prevent new writes while HTTP drains.
        let _guard = self.try_stack_write()?;
        self.stack_lock.close();
        self.shutdown.notify_one();
        Ok(())
    }

    /// Hold from the first config read through the runtime reload to prevent
    /// concurrent writes from replacing each other's changes.
    pub fn try_stack_write(&self) -> CoreResult<OwnedSemaphorePermit> {
        self.stack_lock.clone().try_acquire_owned().map_err(|_| {
            CoreError::Conflict(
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
        self.jf_user_cache.write().await.clear();
    }

    pub async fn jellyfin_client(&self) -> Arc<dyn JellyfinClient> {
        self.clients.read().await.jellyfin.clone()
    }

    pub async fn jellyfin_base_url(&self) -> String {
        self.clients.read().await.jellyfin.base_url().to_string()
    }

    /// Verifies a Jellyfin user session token via `GET /Users/Me` with a short
    /// in-memory TTL cache so remote Cinema clients do not re-verify on every request.
    pub async fn verify_jellyfin_token(&self, token: &str) -> CoreResult<JellyfinUserInfo> {
        let trimmed = token.trim();
        if trimmed.is_empty() {
            return Err(CoreError::Unauthorized(
                "Jellyfin session token required".to_string(),
            ));
        }
        let now = Instant::now();
        {
            let cache = self.jf_user_cache.read().await;
            if let Some(entry) = cache.get(trimmed) {
                if entry.expires_at > now {
                    return Ok(entry.user.clone());
                }
            }
        }

        let jf = self.jellyfin_client().await;
        let user = jf.get_current_user(trimmed).await?;
        {
            let mut cache = self.jf_user_cache.write().await;
            // Prune expired tokens opportunistically to keep the cache bounded.
            cache.retain(|_, v| v.expires_at > now);
            cache.insert(
                trimmed.to_string(),
                CachedJellyfinUser {
                    user: user.clone(),
                    expires_at: now + JELLYFIN_TOKEN_CACHE_TTL,
                },
            );
        }
        Ok(user)
    }

    pub async fn catalog_engine(&self, media_base_url: Option<String>) -> CatalogEngine {
        let guard = self.clients.read().await;
        let engine = CatalogEngine::new(
            guard.tmdb.clone(),
            guard.jellyfin.clone(),
            guard.radarr.clone(),
            guard.sonarr.clone(),
            guard.qbit.clone(),
        );
        match media_base_url {
            Some(base) => engine.with_media_base_url(base),
            None => engine,
        }
    }

    pub async fn playback_engine(&self, media_base_url: Option<String>) -> PlaybackEngine {
        let jf = self.jellyfin_client().await;
        let engine = PlaybackEngine::new(jf);
        match media_base_url {
            Some(base) => engine.with_media_base_url(base),
            None => engine,
        }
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

    // Discovery & metadata always run through the local Seerr container (ADR 0006),
    // avoiding personal TMDB API keys and duplicate discovery clients.
    let tmdb: Arc<dyn TmdbClient> = if let Some(c) = cfg {
        Arc::new(ReqwestSeerrMetadataClient::new(
            &endpoints.seerr_url,
            c.paths.install_dir.clone(),
        ))
    } else {
        Arc::new(ReqwestSeerrMetadataClient::unconfigured())
    };
    let jellyfin: Arc<dyn JellyfinClient> = Arc::new(ReqwestJellyfinClient::new(&endpoints.jellyfin_url));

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

pub fn is_tui_request(headers: &HeaderMap) -> bool {
    headers
        .get("x-assemblrr-client")
        .or_else(|| headers.get(header::USER_AGENT))
        .and_then(|v| v.to_str().ok())
        .is_some_and(|s| s.to_ascii_lowercase().contains("assemblrr-tui"))
}

pub fn classify_client_name(headers: &HeaderMap, is_loopback: bool) -> String {
    if let Some(custom) = headers
        .get("x-assemblrr-client")
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        if custom.eq_ignore_ascii_case("assemblrr-tui") {
            return "TUI".to_string();
        }
        let cleaned: String = custom
            .chars()
            .filter(|c| !c.is_control())
            .take(24)
            .collect();
        if !cleaned.is_empty() {
            return cleaned;
        }
    }
    if let Some(ua) = headers
        .get(header::USER_AGENT)
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let lower = ua.to_ascii_lowercase();
        if lower.contains("assemblrr-tui") {
            return "TUI".to_string();
        }
        if lower.contains("naelu-android") || (lower.contains("naelu") && lower.contains("android"))
        {
            return "Naelu Android".to_string();
        }
        if lower.contains("naelu") {
            return "Naelu".to_string();
        }
        if lower.contains("okhttp") || lower.contains("ktor") || lower.contains("android") {
            return "Android".to_string();
        }
        if lower.contains("dart") || lower.contains("flutter") {
            return "Naelu".to_string();
        }
        if lower.contains("curl/") {
            return "curl".to_string();
        }
        if lower.contains("mozilla/") || lower.contains("chrome/") || lower.contains("firefox/") {
            return "Browser".to_string();
        }
        let product = ua.split(['/', ' ']).next().unwrap_or("").trim();
        let cleaned: String = product
            .chars()
            .filter(|c| !c.is_control())
            .take(20)
            .collect();
        if !cleaned.is_empty() {
            return cleaned;
        }
    }
    if is_loopback {
        "Local Client".to_string()
    } else {
        "Remote Client".to_string()
    }
}

fn probe_udp_local_ip(target: &str) -> Option<Ipv4Addr> {
    let sock = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).ok()?;
    sock.connect(target).ok()?;
    match sock.local_addr().ok()?.ip() {
        IpAddr::V4(ip) if !ip.is_loopback() && !ip.is_unspecified() => Some(ip),
        _ => None,
    }
}

fn is_cgnat_tailscale(ip: Ipv4Addr) -> bool {
    let [a, b, _, _] = ip.octets();
    a == 100 && (64..=127).contains(&b)
}

pub fn detect_lan_addresses(bind_ip: IpAddr) -> Vec<String> {
    if bind_ip.is_loopback() {
        return Vec::new();
    }
    if !bind_ip.is_unspecified() {
        return vec![bind_ip.to_string()];
    }
    let mut out = Vec::new();
    if let Some(lan) = probe_udp_local_ip("1.1.1.1:80")
        .or_else(|| probe_udp_local_ip("192.0.2.1:80"))
    {
        out.push(lan.to_string());
    }
    if let Some(ts) = probe_udp_local_ip("100.64.0.1:80") {
        if is_cgnat_tailscale(ts) {
            let s = ts.to_string();
            if !out.contains(&s) {
                out.push(s);
            }
        }
    }
    out
}
