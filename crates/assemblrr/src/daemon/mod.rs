pub mod auth;
pub mod error;
mod library;
pub mod routes;
pub mod state;

use std::fs;
use std::io::ErrorKind;
use std::net::{IpAddr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use assemblrr_core::config::{read_trimmed_file, set_dir_mode_0700, write_private_file, Config};
use assemblrr_core::docker::{build_stack_status, CliDockerRunner, DockerRunner};
use assemblrr_core::events::EventBus;
use assemblrr_protocol::{HealthResponse, WsEvent};
use axum::middleware;
use axum::routing::{delete, get, patch, post};
use axum::Router;
use rand::Rng;
use tokio::net::TcpListener;
use tokio::sync::Notify;
use tower_http::trace::TraceLayer;
use tracing::{info, warn};

use crate::daemon::auth::{
    cors_denial_middleware, require_cinema_admin, require_cinema_auth, require_local_admin,
};
use crate::daemon::state::{core_services_settling, AppState};

pub fn generate_daemon_token() -> String {
    let mut bytes = [0u8; 32];
    rand::rng().fill(&mut bytes);
    hex::encode(bytes)
}

pub fn build_router(state: Arc<AppState>) -> Router {
    // Tier 1: Local Admin — strictly loopback (127.0.0.1) + local daemon.token.
    let local_admin = Router::new()
        .route("/v1/daemon/ping", get(routes::health::daemon_ping))
        .route("/v1/daemon/info", get(routes::health::daemon_info))
        .route("/v1/daemon/shutdown", post(routes::health::daemon_shutdown))
        .route("/v1/setup/schema", get(routes::setup::get_schema))
        .route("/v1/setup/verify/{step}", post(routes::setup::verify_step))
        .route("/v1/setup/apply", post(routes::setup::apply_setup))
        .route("/v1/setup/status", get(routes::setup::status))
        .route("/v1/setup/resume", post(routes::setup::resume))
        .route("/v1/stack/status", get(routes::stack::status))
        .route("/v1/stack/start", post(routes::stack::start))
        .route("/v1/stack/stop", post(routes::stack::stop))
        .route("/v1/stack/restart", post(routes::stack::restart))
        .route("/v1/stack/logs/{service}", get(routes::stack::service_logs))
        .route(
            "/v1/stack/indexers",
            get(routes::stack::list_indexers).put(routes::stack::update_indexers),
        )
        .route(
            "/v1/stack/subtitle-providers",
            get(routes::stack::list_subtitle_providers)
                .put(routes::stack::update_subtitle_providers),
        )
        .layer(middleware::from_fn_with_state(
            state.clone(),
            require_local_admin,
        ));

    // Tier 2a: Cinema Admin — requires local daemon.token OR Jellyfin Policy.IsAdministrator.
    let cinema_admin = Router::new()
        .route(
            "/v1/library/{media_type}/{tmdb_id}",
            delete(routes::requests::delete_library_item),
        )
        .route(
            "/v1/downloads/limits",
            get(routes::requests::get_transfer_limits)
                .put(routes::requests::set_transfer_limits),
        )
        .layer(middleware::from_fn(require_cinema_admin));

    // Tier 2: Cinema Client — accepts loopback daemon.token OR verified Jellyfin session token.
    let cinema = Router::new()
        .route("/v1/catalog/home", get(routes::catalog::home))
        .route("/v1/catalog/search", get(routes::catalog::search))
        .route("/v1/catalog/movie/{tmdb_id}", get(routes::catalog::movie_detail))
        .route("/v1/catalog/tv/{tmdb_id}", get(routes::catalog::tv_detail))
        .route(
            "/v1/requests",
            get(routes::requests::list_requests).post(routes::requests::create_request),
        )
        .route("/v1/requests/{id}/search", post(routes::requests::retry_pending))
        .route("/v1/requests/search", post(routes::requests::retry_search))
        .route("/v1/requests/{id}", delete(routes::requests::cancel_request))
        .route("/v1/downloads", get(routes::requests::list_downloads))
        .route(
            "/v1/playback/{jellyfin_id}",
            get(routes::playback::get_playback_info),
        )
        .route(
            "/v1/playback/{jellyfin_id}/progress",
            post(routes::playback::report_progress),
        )
        .route(
            "/v1/profile/saved",
            get(routes::profile::list_saved).put(routes::profile::upsert_saved),
        )
        .route(
            "/v1/profile/saved/{key}",
            delete(routes::profile::remove_saved),
        )
        .route(
            "/v1/profile/history",
            get(routes::profile::list_history)
                .post(routes::profile::record_history)
                .delete(routes::profile::clear_history),
        )
        .route(
            "/v1/profile/history/status",
            patch(routes::profile::update_history_status),
        )
        .merge(cinema_admin)
        .layer(middleware::from_fn_with_state(
            state.clone(),
            require_cinema_auth,
        ));

    Router::new()
        .route("/v1/health", get(routes::health::health))
        .route("/v1/auth/login", post(routes::auth::login))
        .route("/v1/events", get(routes::ws::ws_events))
        .route(
            "/v1/media/jellyfin/{*path}",
            get(routes::media::proxy_jellyfin_media).head(routes::media::proxy_jellyfin_media),
        )
        .merge(local_admin)
        .merge(cinema)
        .layer(middleware::from_fn(cors_denial_middleware))
        .layer(TraceLayer::new_for_http())
        .with_state(state)
}

pub async fn run_daemon(
    bind_ip: IpAddr,
    port: u16,
    config_path: PathBuf,
    state_dir: PathBuf,
) -> Result<(), String> {
    // Bind port BEFORE touching daemon.token or spawning background
    // watchers so a duplicate invocation can never clobber a live daemon's token.
    let addr = SocketAddr::new(bind_ip, port);
    let listener = match TcpListener::bind(addr).await {
        Ok(l) => l,
        Err(e) if e.kind() == ErrorKind::AddrInUse => {
            return Err(describe_addr_in_use(port, addr, &e).await);
        }
        Err(e) => return Err(format!("failed to bind {addr}: {e}")),
    };

    let initial_cfg = Config::load(&config_path).map_err(|e| e.to_string())?;

    fs::create_dir_all(&state_dir).map_err(|e| format!("create state dir failed: {e}"))?;
    set_dir_mode_0700(&state_dir);

    // A second port still shares daemon.token unless it has its own state
    // directory. Lock a stable file because token writes use atomic replacement.
    let state_lock = fs::File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .open(state_dir.join("daemon.lock"))
        .map_err(|e| format!("cannot open daemon lock in {}: {e}", state_dir.display()))?;
    state_lock.try_lock().map_err(|e| {
        format!(
            "cannot lock {} ({e}). Use a separate --state-dir for each daemon.",
            state_dir.display()
        )
    })?;

    let token = generate_daemon_token();
    let token_path = state_dir.join("daemon.token");
    write_private_file(&token_path, &token).map_err(|e| format!("write daemon.token failed: {e}"))?;

    let docker: Arc<dyn DockerRunner> = Arc::new(CliDockerRunner);
    let events = EventBus::new(256);

    let state = Arc::new(
        AppState::new(
            port,
            token.clone(),
            config_path.clone(),
            state_dir.clone(),
            initial_cfg,
            docker,
            events,
        )
        .with_bind_ip(bind_ip),
    );

    spawn_background_watchers(state.clone());

    let shutdown_notify = state.shutdown.clone();
    let app = build_router(state);

    info!(
        "assemblrr daemon v{} listening on http://{} (token: {}, config: {})",
        env!("CARGO_PKG_VERSION"),
        addr,
        token_path.display(),
        config_path.display(),
    );

    let serve_result = axum::serve(
        listener,
        app.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown(shutdown_signal(shutdown_notify))
    .await
    .map_err(|e| format!("daemon server error: {e}"));

    remove_owned_token_file(&token_path, &token);
    serve_result
}

async fn describe_addr_in_use(port: u16, addr: SocketAddr, err: &std::io::Error) -> String {
    let url = format!("http://127.0.0.1:{port}/v1/health?quick=true");
    if let Ok(client) = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(1))
        .build()
    {
        if let Ok(resp) = client.get(&url).send().await {
            if resp.status().is_success() {
                if let Ok(health) = resp.json::<HealthResponse>().await {
                    return format!(
                        "assemblrr daemon v{} is already running on http://{addr}",
                        health.version
                    );
                }
            }
        }
    }
    format!("failed to bind {addr}: {err}")
}

fn remove_owned_token_file(token_path: &Path, expected_token: &str) {
    if read_trimmed_file(token_path).as_deref() == Some(expected_token) {
        let _ = fs::remove_file(token_path);
    }
}

async fn shutdown_signal(notify: Arc<Notify>) {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };

    #[cfg(unix)]
    let terminate = async {
        if let Ok(mut sig) =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        {
            sig.recv().await;
        } else {
            std::future::pending::<()>().await;
        }
    };

    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        () = ctrl_c => {}
        () = terminate => {}
        () = notify.notified() => {}
    }
}

fn spawn_background_watchers(state: Arc<AppState>) {
    // Download queue & import-to-Jellyfin watcher
    let dl_state = state.clone();
    tokio::spawn(async move {
        let mut last_active = false;
        loop {
            let sleep_secs = if last_active { 2 } else { 8 };
            tokio::time::sleep(Duration::from_secs(sleep_secs)).await;

            let (req_engine, jf_key) = dl_state.request_engine_and_jf_key().await;
            match req_engine.poll_and_broadcast(jf_key.as_deref()).await {
                Ok(items) => {
                    last_active = !items.is_empty() || req_engine.has_pending_ready().await;
                    if req_engine.take_seerr_sync_needed().await {
                        if let Some(cfg) = dl_state.current_config().await.filter(|c| c.installed) {
                            if let Some(key) = cfg.read_seerr_api_key() {
                                let seerr_url = cfg.endpoints.seerr_url.clone();
                                tokio::spawn(async move {
                                    let seerr =
                                        assemblrr_core::services::ReqwestSeerrClient::new(&seerr_url);
                                    if let Err(e) = seerr.reconcile_library(&key).await {
                                        warn!("Could not reconcile Seerr after download update: {e}");
                                    }
                                });
                            }
                        }
                    }
                }
                Err(e) => {
                    warn!("background download poll error: {e}");
                    last_active = false;
                }
            }
        }
    });

    tokio::spawn(library::watch(state.clone()));

    // Keep synced request history updated on media.ready even when all clients are closed.
    let profile_state = state.clone();
    tokio::spawn(async move {
        let mut rx = profile_state.events.subscribe();
        loop {
            match rx.recv().await {
                Ok(WsEvent::MediaReady {
                    media_type,
                    tmdb_id,
                    title,
                    ..
                }) => {
                    if let Ok(updated_users) = profile_state
                        .profiles
                        .record_completion_across_profiles(&title, media_type, tmdb_id)
                        .await
                    {
                        for user_id in updated_users {
                            profile_state.events.publish(WsEvent::ProfileChanged {
                                user_id,
                                scope: "history".to_string(),
                            });
                        }
                    }
                }
                Ok(_) => {}
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
            }
        }
    });

    // Stack container health watcher — only query Docker when at least one
    // WebSocket client is connected so socket-activated docker.service stays
    // idle while clients are closed. Polls faster while containers are starting.
    let stack_state = state;
    tokio::spawn(async move {
        let mut prev_services = Vec::new();
        let mut prev_issues = Vec::new();
        let mut was_settling = false;
        let mut poll_secs = 10u64;
        loop {
            tokio::time::sleep(Duration::from_secs(poll_secs)).await;
            if !stack_state.events.has_subscribers() {
                prev_services.clear();
                prev_issues.clear();
                was_settling = false;
                poll_secs = 10;
                continue;
            }
            let cfg = stack_state.current_config().await;
            let docker_ok = stack_state.docker.is_available().await;
            let rows = if docker_ok {
                stack_state.query_stack_rows(cfg.as_ref()).await
            } else {
                Vec::new()
            };
            let mut status = build_stack_status(cfg.as_ref(), docker_ok, &rows);
            let any_starting = status.services.iter().any(|s| s.state == "starting");
            let settling = core_services_settling(&status.services);
            poll_secs = if any_starting { 3 } else { 10 };

            if docker_ok
                && cfg.as_ref().is_some_and(|c| c.installed)
                && status.ready_count > 0
                && !settling
            {
                if was_settling {
                    stack_state.refresh_arr_health().await;
                    tokio::time::sleep(Duration::from_secs(2)).await;
                }
                status.health_issues = stack_state.collect_arr_health_issues().await;
            }
            was_settling = settling;

            if status.services != prev_services || status.health_issues != prev_issues {
                prev_services = status.services.clone();
                prev_issues = status.health_issues.clone();
                stack_state.events.publish(WsEvent::StackHealth {
                    services: status.services,
                    health_issues: status.health_issues,
                });
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use assemblrr_core::docker::ContainerPsRow;
    use assemblrr_core::CoreResult;
    use assemblrr_protocol::{HealthResponse, SetupSchemaResponse};
    use async_trait::async_trait;
    use axum::body::Body;
    use axum::http::{header, Request, StatusCode};
    use std::path::Path;
    use tempfile::tempdir;
    use tower::ServiceExt;

    struct FakeDocker;
    #[async_trait]
    impl DockerRunner for FakeDocker {
        async fn is_available(&self) -> bool {
            true
        }
        async fn compose_available(&self) -> bool {
            true
        }
        async fn compose_up(&self, _: &Path, _: &[PathBuf], _: &[String]) -> CoreResult<()> {
            Err(assemblrr_core::CoreError::Docker(
                "simulated failure".into(),
            ))
        }
        async fn compose_stop(&self, _: &Path, _: &[PathBuf]) -> CoreResult<()> {
            Ok(())
        }
        async fn compose_restart(&self, _: &Path, _: &[PathBuf]) -> CoreResult<()> {
            Ok(())
        }
        async fn compose_ps(&self, _: &Path, _: &[PathBuf]) -> CoreResult<Vec<ContainerPsRow>> {
            Ok(vec![])
        }
        async fn list_known_containers(&self, _: &[String]) -> CoreResult<Vec<ContainerPsRow>> {
            Ok(vec![])
        }
        async fn inspect_health(&self, _: &str) -> Option<String> {
            None
        }
        async fn exec_in_container(&self, _: &str, _: &[&str]) -> CoreResult<String> {
            Ok(String::new())
        }
        async fn container_logs(&self, _: &str, _: u32) -> CoreResult<String> {
            Ok(String::new())
        }
    }

    fn test_app() -> Router {
        let dir = tempdir().unwrap();
        let cfg_path = dir.path().join("config.toml");
        let state_dir = dir.path().join("state");
        std::mem::forget(dir);
        let state = Arc::new(AppState::new(
            47821,
            "test-secret-token".to_string(),
            cfg_path,
            state_dir,
            None,
            Arc::new(FakeDocker),
            EventBus::new(32),
        ));
        build_router(state)
    }

    #[tokio::test]
    async fn settings_apply_serializes_catalog_writes_and_completes_after_reload() {
        use assemblrr_core::setup::apply::config_from_answers;
        use assemblrr_protocol::{ApplySetupResponse, SetupAnswers};
        use serde_json::json;

        let dir = tempdir().unwrap();
        let mut cfg = config_from_answers(&SetupAnswers::default(), None).unwrap();
        cfg.paths.install_dir = dir.path().join("stack");
        cfg.paths.media_dir = dir.path().join("media");
        cfg.account.puid = 12345;
        cfg.account.pgid = 23456;
        cfg.vpn.enabled = true;
        cfg.vpn.vpn_type = "openvpn".into();
        fs::create_dir_all(cfg.secrets_dir()).unwrap();
        for name in ["auth_password", "openvpn_user", "openvpn_password"] {
            fs::write(cfg.secrets_dir().join(format!("{name}.txt")), "saved").unwrap();
        }
        let state = Arc::new(AppState::new(
            47821,
            "test-token".into(),
            dir.path().join("config.toml"),
            dir.path().join("state"),
            Some(cfg.clone()),
            Arc::new(FakeDocker),
            EventBus::default(),
        ));
        let app = build_router(state.clone());
        let schema = assemblrr_core::setup::build_setup_schema(
            assemblrr_core::setup::run_preflight(&FakeDocker).await,
            Some(&cfg),
            false,
        );
        let mut answers = SetupAnswers::default();
        for field in schema.steps.into_iter().flat_map(|step| step.fields) {
            if field.secret {
                assert!(field.default_value.is_none());
            }
            if let Some(value) = field.default_value {
                answers.values.insert(field.id, value);
            }
        }
        answers.values.insert("quality_tier".into(), json!("1080p"));
        let apply = || {
            app.clone().oneshot(
                Request::post("/v1/setup/apply")
                    .header(header::AUTHORIZATION, "Bearer test-token")
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(
                        json!({"answers": answers, "start_stack": false}).to_string(),
                    ))
                    .unwrap(),
            )
        };

        // A non-setup operation will never send setup.done.
        let busy = state.try_stack_write().unwrap();
        assert_eq!(apply().await.unwrap().status(), StatusCode::CONFLICT);
        drop(busy);

        // Hold the runtime reload open so the assertions do not depend on timing.
        let clients = state.clients.read().await;
        let mut events = state.events.subscribe();
        assert_eq!(apply().await.unwrap().status(), StatusCode::OK);
        let duplicate = apply().await.unwrap();
        let bytes = axum::body::to_bytes(duplicate.into_body(), 4096)
            .await
            .unwrap();
        assert!(
            serde_json::from_slice::<ApplySetupResponse>(&bytes)
                .unwrap()
                .already_running
        );
        for route in ["/v1/stack/indexers", "/v1/stack/subtitle-providers"] {
            let response = app
                .clone()
                .oneshot(
                    Request::put(route)
                        .header(header::AUTHORIZATION, "Bearer test-token")
                        .header(header::CONTENT_TYPE, "application/json")
                        .body(Body::from(r#"{"selected":[]}"#))
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::CONFLICT);
        }

        tokio::time::timeout(Duration::from_secs(5), async {
            while let WsEvent::SetupPhase { phase, .. } = events.recv().await.unwrap() {
                if phase == "complete" {
                    break;
                }
            }
            assert!(matches!(
                events.try_recv(),
                Err(tokio::sync::broadcast::error::TryRecvError::Empty)
            ));
            drop(clients);
            assert!(matches!(
                events.recv().await.unwrap(),
                WsEvent::SetupDone { .. }
            ));
        })
        .await
        .unwrap();
        cfg.media.quality_tier = "1080p".into();
        assert_eq!(state.current_config().await.as_ref(), Some(&cfg));
        assert_eq!(Config::load(&state.config_path).unwrap(), Some(cfg));
    }

    #[tokio::test]
    async fn compose_failure_keeps_the_last_applied_settings_for_retry() {
        use assemblrr_core::setup::{
            apply::config_from_answers, apply_setup, build_setup_schema, run_preflight,
        };
        use assemblrr_protocol::SetupAnswers;
        use serde_json::json;

        let dir = tempdir().unwrap();
        let path = dir.path().join("config.toml");
        let mut cfg = config_from_answers(&SetupAnswers::default(), None).unwrap();
        cfg.paths.install_dir = dir.path().join("stack");
        cfg.paths.media_dir = dir.path().join("media");
        cfg.vpn.enabled = true;
        cfg.vpn.vpn_type = "openvpn".into();
        cfg.save(&path).unwrap();
        fs::create_dir_all(cfg.secrets_dir()).unwrap();
        let env_path = cfg.paths.install_dir.join(".env");
        fs::write(&env_path, "original env").unwrap();
        let secrets = ["auth_password", "openvpn_user", "openvpn_password"];
        for name in secrets {
            fs::write(cfg.secrets_dir().join(format!("{name}.txt")), "saved").unwrap();
        }
        let schema = build_setup_schema(run_preflight(&FakeDocker).await, Some(&cfg), false);
        let mut answers = SetupAnswers::default();
        for field in schema.steps.iter().flat_map(|s| &s.fields) {
            if let Some(value) = &field.default_value {
                answers.values.insert(field.id.clone(), value.clone());
            }
        }
        for name in secrets {
            answers.values.insert(name.into(), json!("updated"));
        }
        answers
            .values
            .insert("timezone".into(), json!("Europe/Paris"));
        let err = apply_setup(
            &path,
            &schema,
            &answers,
            Some(&cfg),
            true,
            &FakeDocker,
            &EventBus::default(),
        )
        .await
        .unwrap_err();
        assert!(err.to_string().contains("simulated failure"), "{err}");
        assert_eq!(Config::load(&path).unwrap().as_ref(), Some(&cfg));
        assert_eq!(fs::read_to_string(env_path).unwrap(), "original env");
        assert!(!cfg.secrets_dir().join("wireguard_private_key.txt").exists());
        use assemblrr_core::setup::{run_setup, PendingApply};
        let job = PendingApply::load(&path).unwrap().unwrap();
        let status = job.status();
        assert!(job.prepared_target().is_none());
        assert!(status.remaining.starts_with(&["gluetun".into(), "compose".into()]));
        assert!(!serde_json::to_string(&status).unwrap().contains("updated"));
        // Simulate retry from disk without the original answers or a live Docker daemon.
        let err = run_setup(&path, job, true, &FakeDocker, &EventBus::default()).await.unwrap_err();
        assert!(err.to_string().contains("simulated failure"), "{err}");
        assert_eq!(PendingApply::load(&path).unwrap().unwrap().status(), status);
        for name in secrets {
            assert_eq!(
                fs::read_to_string(cfg.secrets_dir().join(format!("{name}.txt"))).unwrap(),
                "saved"
            );
        }
    }

    #[tokio::test]
    async fn health_endpoint_is_unauthenticated_and_cors_denies_origin() {
        let app = test_app();

        let resp = app
            .clone()
            .oneshot(Request::get("/v1/health").body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let bytes = axum::body::to_bytes(resp.into_body(), 1024 * 64)
            .await
            .unwrap();
        let health: HealthResponse = serde_json::from_slice(&bytes).unwrap();
        assert!(!health.installed);
        assert!(health.docker_available);

        // Browser origin header must be strictly rejected
        let cors_resp = app
            .oneshot(
                Request::get("/v1/health")
                    .header(header::ORIGIN, "http://evil.example")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(cors_resp.status(), StatusCode::FORBIDDEN);
    }

    #[tokio::test]
    async fn protected_routes_enforce_bearer_auth_and_schema_is_unified() {
        let app = test_app();

        let unauth = app
            .clone()
            .oneshot(Request::get("/v1/setup/schema").body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(unauth.status(), StatusCode::UNAUTHORIZED);

        let authed = app
            .clone()
            .oneshot(
                Request::get("/v1/setup/schema")
                    .header(header::AUTHORIZATION, "Bearer test-secret-token")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(authed.status(), StatusCode::OK);
        let bytes = axum::body::to_bytes(authed.into_body(), 1024 * 256)
            .await
            .unwrap();
        let schema: SetupSchemaResponse = serde_json::from_slice(&bytes).unwrap();
        let seerr_field = schema
            .steps
            .iter()
            .flat_map(|s| &s.fields)
            .find(|f| f.id == "seerr_enabled");
        assert!(
            seerr_field.is_none(),
            "seerr is always enabled in the standard stack and should not appear as a toggle"
        );

        let cli_authed = app
            .oneshot(
                Request::get("/v1/setup/schema?mode=cli")
                    .header(header::AUTHORIZATION, "Bearer test-secret-token")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        let bytes = axum::body::to_bytes(cli_authed.into_body(), 1024 * 256)
            .await
            .unwrap();
        let cli_schema: SetupSchemaResponse = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(schema.steps.len(), cli_schema.steps.len());
    }

    #[tokio::test]
    async fn duplicate_run_daemon_does_not_clobber_existing_token() {
        let dir = tempdir().unwrap();
        let state_dir = dir.path().join("state");
        let cfg_path = dir.path().join("config.toml");
        fs::create_dir_all(&state_dir).unwrap();
        let token_path = state_dir.join("daemon.token");
        write_private_file(&token_path, "live-daemon-token-value").unwrap();

        // Occupy a loopback port with a mock assemblrr health server
        let occupied = TcpListener::bind(SocketAddr::from(([127, 0, 0, 1], 0)))
            .await
            .unwrap();
        let port = occupied.local_addr().unwrap().port();
        let app = test_app();
        let server = tokio::spawn(async move {
            let _ = axum::serve(occupied, app).await;
        });

        let err = run_daemon(
            IpAddr::V4(std::net::Ipv4Addr::LOCALHOST),
            port,
            cfg_path,
            state_dir,
        )
        .await
        .expect_err("second daemon on occupied port must fail");
        assert!(
            err.contains("already running"),
            "expected friendly already-running message, got: {err}"
        );
        assert_eq!(
            read_trimmed_file(&token_path).as_deref(),
            Some("live-daemon-token-value"),
            "existing daemon.token must not be overwritten when bind fails"
        );

        server.abort();
    }

    #[test]
    fn remove_owned_token_file_only_removes_matching_token() {
        let dir = tempdir().unwrap();
        let token_path = dir.path().join("daemon.token");
        write_private_file(&token_path, "token-b").unwrap();

        remove_owned_token_file(&token_path, "token-a");
        assert!(token_path.exists());

        remove_owned_token_file(&token_path, "token-b");
        assert!(!token_path.exists());
    }

    #[tokio::test]
    async fn quick_health_skips_docker_and_shutdown_requires_bearer_auth() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        struct CountingDocker(Arc<AtomicUsize>);
        #[async_trait]
        impl DockerRunner for CountingDocker {
            async fn is_available(&self) -> bool {
                self.0.fetch_add(1, Ordering::SeqCst);
                true
            }
            async fn compose_available(&self) -> bool {
                true
            }
            async fn compose_up(&self, _: &Path, _: &[PathBuf], _: &[String]) -> CoreResult<()> {
                Ok(())
            }
            async fn compose_stop(&self, _: &Path, _: &[PathBuf]) -> CoreResult<()> {
                Ok(())
            }
            async fn compose_restart(&self, _: &Path, _: &[PathBuf]) -> CoreResult<()> {
                Ok(())
            }
            async fn compose_ps(&self, _: &Path, _: &[PathBuf]) -> CoreResult<Vec<ContainerPsRow>> {
                Ok(vec![])
            }
            async fn list_known_containers(&self, _: &[String]) -> CoreResult<Vec<ContainerPsRow>> {
                Ok(vec![])
            }
            async fn inspect_health(&self, _: &str) -> Option<String> {
                None
            }
            async fn exec_in_container(&self, _: &str, _: &[&str]) -> CoreResult<String> {
                Ok(String::new())
            }
            async fn container_logs(&self, _: &str, _: u32) -> CoreResult<String> {
                Ok(String::new())
            }
        }

        let dir = tempdir().unwrap();
        let cfg_path = dir.path().join("config.toml");
        let docker_calls = Arc::new(AtomicUsize::new(0));
        let state = Arc::new(AppState::new(
            47821,
            "secret-token".to_string(),
            cfg_path,
            dir.path().join("state"),
            None,
            Arc::new(CountingDocker(docker_calls.clone())),
            EventBus::new(16),
        ));
        let shutdown_rx = state.shutdown.clone();
        let app = build_router(state.clone());

        // ?quick=true must not invoke docker info
        let quick = app
            .clone()
            .oneshot(
                Request::get("/v1/health?quick=true")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(quick.status(), StatusCode::OK);
        assert_eq!(docker_calls.load(Ordering::SeqCst), 0);

        // /v1/daemon/ping requires bearer auth and never touches docker
        let ping_unauth = app
            .clone()
            .oneshot(Request::get("/v1/daemon/ping").body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(ping_unauth.status(), StatusCode::UNAUTHORIZED);

        let ping_ok = app
            .clone()
            .oneshot(
                Request::get("/v1/daemon/ping")
                    .header(header::AUTHORIZATION, "Bearer secret-token")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(ping_ok.status(), StatusCode::OK);
        assert_eq!(docker_calls.load(Ordering::SeqCst), 0);

        // /v1/daemon/shutdown requires bearer auth and triggers shutdown notify
        let stop_unauth = app
            .clone()
            .oneshot(
                Request::post("/v1/daemon/shutdown")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(stop_unauth.status(), StatusCode::UNAUTHORIZED);

        let guard = state.try_stack_write().unwrap();
        let busy = app
            .clone()
            .oneshot(
                Request::post("/v1/daemon/shutdown")
                    .header(header::AUTHORIZATION, "Bearer secret-token")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(busy.status(), StatusCode::CONFLICT);
        drop(guard);

        let notified = shutdown_rx.notified();
        tokio::pin!(notified);
        let stop_ok = app
            .oneshot(
                Request::post("/v1/daemon/shutdown")
                    .header(header::AUTHORIZATION, "Bearer secret-token")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(stop_ok.status(), StatusCode::OK);
        assert!(state.try_stack_write().is_err());
        tokio::time::timeout(Duration::from_secs(1), notified)
            .await
            .expect("shutdown notify should fire");
    }

    #[tokio::test]
    async fn remote_cinema_auth_enforces_tiers_admin_gating_proxy_urls_and_profile_sync() {
        use assemblrr_core::services::{
            JellyfinAuthSession, JellyfinClient, JellyfinItemDetail, JellyfinLibraryItem,
            JellyfinMediaStream, JellyfinPlaybackReport, JellyfinUserInfo,
        };
        use assemblrr_protocol::{
            LoginResponse, MediaSegment, PlaybackInfoResponse, RequestHistoryResponse,
            SavedTitlesResponse,
        };
        use axum::extract::ConnectInfo;
        use serde_json::json;

        struct MockRemoteJf;

        #[async_trait]
        impl JellyfinClient for MockRemoteJf {
            fn base_url(&self) -> &str {
                "http://127.0.0.1:8096"
            }
            async fn authenticate_by_name(
                &self,
                username: &str,
                password: &str,
            ) -> CoreResult<JellyfinAuthSession> {
                match (username, password) {
                    ("admin", "pw") => Ok(JellyfinAuthSession {
                        access_token: "jf-admin-tok".into(),
                        user_id: "uid-admin".into(),
                        username: "admin".into(),
                        server_id: "srv-1".into(),
                        is_admin: true,
                    }),
                    ("guest", "pw") => Ok(JellyfinAuthSession {
                        access_token: "jf-guest-tok".into(),
                        user_id: "uid-guest".into(),
                        username: "guest".into(),
                        server_id: "srv-1".into(),
                        is_admin: false,
                    }),
                    _ => Err(assemblrr_core::CoreError::Unauthorized("bad creds".into())),
                }
            }
            async fn get_current_user(&self, token: &str) -> CoreResult<JellyfinUserInfo> {
                match token {
                    "jf-admin-tok" => Ok(JellyfinUserInfo {
                        user_id: "uid-admin".into(),
                        username: "admin".into(),
                        is_admin: true,
                    }),
                    "jf-guest-tok" => Ok(JellyfinUserInfo {
                        user_id: "uid-guest".into(),
                        username: "guest".into(),
                        is_admin: false,
                    }),
                    _ => Err(assemblrr_core::CoreError::Unauthorized("invalid".into())),
                }
            }
            async fn resume_items(&self, _: &str, _: &str) -> CoreResult<Vec<JellyfinLibraryItem>> {
                Ok(vec![])
            }
            async fn next_up_items(&self, _: &str, _: &str) -> CoreResult<Vec<JellyfinLibraryItem>> {
                Ok(vec![])
            }
            async fn list_movies(&self, _: &str) -> CoreResult<Vec<JellyfinLibraryItem>> {
                Ok(vec![])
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
                item_id: &str,
                _: Option<&str>,
                _: &str,
            ) -> CoreResult<JellyfinItemDetail> {
                Ok(JellyfinItemDetail {
                    id: item_id.into(),
                    media_source_id: "src-99".into(),
                    name: "Dune".into(),
                    series_name: None,
                    series_id: None,
                    season_number: None,
                    episode_number: None,
                    position_ticks: 0,
                    runtime_ticks: 90_000_000_000,
                    streams: vec![JellyfinMediaStream {
                        index: 1,
                        stream_type: "Audio".into(),
                        codec: Some("eac3".into()),
                        language: Some("eng".into()),
                        display_title: "English 5.1".into(),
                        is_default: true,
                        is_forced: false,
                        is_external: false,
                        channels: Some(6),
                    }],
                    chapters: vec![],
                    trickplay: None,
                })
            }
            async fn get_media_segments(
                &self,
                _: &str,
                _: &str,
            ) -> CoreResult<Vec<MediaSegment>> {
                Ok(vec![])
            }
            async fn report_playback(&self, _: &str, _: &JellyfinPlaybackReport) -> CoreResult<()> {
                Ok(())
            }
            async fn trigger_library_refresh_safe(&self, _: &str) -> CoreResult<bool> {
                Ok(true)
            }
        }

        let dir = tempdir().unwrap();
        let state = Arc::new(AppState::new(
            47821,
            "local-secret-token".into(),
            dir.path().join("config.toml"),
            dir.path().join("state"),
            None,
            Arc::new(FakeDocker),
            EventBus::new(32),
        ));
        state.clients.write().await.jellyfin = Arc::new(MockRemoteJf);
        let app = build_router(state.clone());
        let lan_peer: SocketAddr = "192.168.1.50:55555".parse().unwrap();

        // 1. Local admin routes reject non-loopback peers even with the valid daemon token.
        let mut req = Request::get("/v1/setup/schema")
            .header(header::AUTHORIZATION, "Bearer local-secret-token")
            .body(Body::empty())
            .unwrap();
        req.extensions_mut().insert(ConnectInfo(lan_peer));
        assert_eq!(app.clone().oneshot(req).await.unwrap().status(), StatusCode::FORBIDDEN);

        // 2. Remote peer can log in via /v1/auth/login without daemon.token and receives proxied jellyfin_url.
        let mut login_req = Request::post("/v1/auth/login")
            .header(header::HOST, "192.168.1.10:47821")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(r#"{"username":"guest","password":"pw"}"#))
            .unwrap();
        login_req.extensions_mut().insert(ConnectInfo(lan_peer));
        let login_resp = app.clone().oneshot(login_req).await.unwrap();
        assert_eq!(login_resp.status(), StatusCode::OK);
        let login_body: LoginResponse = serde_json::from_slice(
            &axum::body::to_bytes(login_resp.into_body(), 8192).await.unwrap(),
        )
        .unwrap();
        assert!(!login_body.is_admin);
        assert_eq!(
            login_body.jellyfin_url,
            "http://192.168.1.10:47821/v1/media/jellyfin"
        );

        // 3. Remote guest can fetch playback info with rewritten proxy URLs + HLS bitrate cap.
        let mut pb_req = Request::get("/v1/playback/jf-movie-1?max_bitrate=8000000")
            .header(header::HOST, "192.168.1.10:47821")
            .header(header::AUTHORIZATION, "Bearer jf-guest-tok")
            .body(Body::empty())
            .unwrap();
        pb_req.extensions_mut().insert(ConnectInfo(lan_peer));
        let pb_resp = app.clone().oneshot(pb_req).await.unwrap();
        assert_eq!(pb_resp.status(), StatusCode::OK);
        let pb: PlaybackInfoResponse = serde_json::from_slice(
            &axum::body::to_bytes(pb_resp.into_body(), 16384).await.unwrap(),
        )
        .unwrap();
        assert_eq!(
            pb.stream_url,
            "http://192.168.1.10:47821/v1/media/jellyfin/Videos/jf-movie-1/stream?static=true"
        );
        let hls = pb.hls_stream_url.as_deref().unwrap();
        assert!(hls.starts_with("http://192.168.1.10:47821/v1/media/jellyfin/Videos/jf-movie-1/master.m3u8?"));
        assert!(hls.contains("maxStreamingBitrate=8000000"));

        // 4. Non-admin guest is blocked from admin cinema endpoints; admin succeeds.
        let mut guest_del = Request::delete("/v1/library/movie/603")
            .header(header::AUTHORIZATION, "Bearer jf-guest-tok")
            .body(Body::empty())
            .unwrap();
        guest_del.extensions_mut().insert(ConnectInfo(lan_peer));
        assert_eq!(
            app.clone().oneshot(guest_del).await.unwrap().status(),
            StatusCode::FORBIDDEN
        );

        let mut guest_limits = Request::get("/v1/downloads/limits")
            .header(header::AUTHORIZATION, "Bearer jf-guest-tok")
            .body(Body::empty())
            .unwrap();
        guest_limits.extensions_mut().insert(ConnectInfo(lan_peer));
        assert_eq!(
            app.clone().oneshot(guest_limits).await.unwrap().status(),
            StatusCode::FORBIDDEN
        );

        // Admin passes Cinema Admin auth and reaches the handler (428 because qBit is unconfigured in mock).
        let mut admin_limits = Request::get("/v1/downloads/limits")
            .header(header::AUTHORIZATION, "Bearer jf-admin-tok")
            .body(Body::empty())
            .unwrap();
        admin_limits.extensions_mut().insert(ConnectInfo(lan_peer));
        assert_eq!(
            app.clone().oneshot(admin_limits).await.unwrap().status(),
            StatusCode::PRECONDITION_REQUIRED
        );

        // 5. Profile sync endpoints isolate per verified Jellyfin user_id (ignoring spoofed headers).
        let mut save_req = Request::put("/v1/profile/saved")
            .header(header::AUTHORIZATION, "Bearer jf-guest-tok")
            .header("x-jellyfin-user-id", "uid-admin")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(
                json!({
                    "media_type": "movie",
                    "tmdb_id": 438631,
                    "title": "Dune",
                    "year": 2021
                })
                .to_string(),
            ))
            .unwrap();
        save_req.extensions_mut().insert(ConnectInfo(lan_peer));
        let save_resp = app.clone().oneshot(save_req).await.unwrap();
        assert_eq!(save_resp.status(), StatusCode::OK);
        let saved: SavedTitlesResponse = serde_json::from_slice(
            &axum::body::to_bytes(save_resp.into_body(), 8192).await.unwrap(),
        )
        .unwrap();
        assert_eq!(saved.items.len(), 1);
        assert!(state.profiles.list_saved("uid-admin").await.unwrap().is_empty());
        assert_eq!(state.profiles.list_saved("uid-guest").await.unwrap().len(), 1);

        let mut hist_req = Request::post("/v1/profile/history")
            .header(header::AUTHORIZATION, "Bearer jf-guest-tok")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(
                json!({
                    "title": "Dune",
                    "media_type": "movie",
                    "tmdb_id": 438631,
                    "status": "requested"
                })
                .to_string(),
            ))
            .unwrap();
        hist_req.extensions_mut().insert(ConnectInfo(lan_peer));
        let hist_resp = app.clone().oneshot(hist_req).await.unwrap();
        assert_eq!(hist_resp.status(), StatusCode::OK);
        let hist: RequestHistoryResponse = serde_json::from_slice(
            &axum::body::to_bytes(hist_resp.into_body(), 8192).await.unwrap(),
        )
        .unwrap();
        assert_eq!(hist.entries.len(), 1);
        assert_eq!(hist.entries[0].tmdb_id, 438631);

        // 6. Media proxy blocks unauthenticated streams and invalid paths.
        assert_eq!(
            app.clone()
                .oneshot(
                    Request::get("/v1/media/jellyfin/Videos/jf-movie-1/stream")
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap()
                .status(),
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(
            app.oneshot(
                Request::get("/v1/media/jellyfin/System/Info")
                    .header(header::AUTHORIZATION, "Bearer jf-admin-tok")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap()
            .status(),
            StatusCode::NOT_FOUND
        );
    }

    #[tokio::test]
    async fn daemon_info_tracks_connected_clients_and_stays_local_admin_only() {
        use assemblrr_protocol::DaemonInfoResponse;
        use axum::extract::ConnectInfo;

        let dir = tempdir().unwrap();
        let state = Arc::new(
            AppState::new(
                47821,
                "local-secret-token".into(),
                dir.path().join("config.toml"),
                dir.path().join("state"),
                None,
                Arc::new(FakeDocker),
                EventBus::new(32),
            )
            .with_bind_ip(IpAddr::V4(std::net::Ipv4Addr::UNSPECIFIED)),
        );
        let app = build_router(state.clone());

        // Remote peer must be rejected with 403 even with valid token
        let mut remote_req = Request::get("/v1/daemon/info")
            .header(header::AUTHORIZATION, "Bearer local-secret-token")
            .body(Body::empty())
            .unwrap();
        remote_req
            .extensions_mut()
            .insert(ConnectInfo("192.168.1.99:50000".parse::<SocketAddr>().unwrap()));
        assert_eq!(
            app.clone().oneshot(remote_req).await.unwrap().status(),
            StatusCode::FORBIDDEN
        );

        let mut events = state.events.subscribe();

        // Register a live WS client + a remote streaming HTTP client
        let ws_guard = state.register_ws_client(
            "Local Admin".into(),
            "local_admin".into(),
            "TUI".into(),
            "127.0.0.1".into(),
            true,
        );
        let ev = events.recv().await.unwrap();
        assert!(ev.is_admin_only());
        match ev {
            WsEvent::ClientsChanged { clients } => {
                assert_eq!(clients.len(), 1);
                assert_eq!(clients[0].client, "TUI");
            }
            other => panic!("unexpected event: {other:?}"),
        }

        state.record_http_client(
            "soulis".into(),
            "user".into(),
            "Naelu Android".into(),
            "192.168.1.42".into(),
            false,
            "stream",
        );

        let resp = app
            .clone()
            .oneshot(
                Request::get("/v1/daemon/info")
                    .header(header::AUTHORIZATION, "Bearer local-secret-token")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let info: DaemonInfoResponse = serde_json::from_slice(
            &axum::body::to_bytes(resp.into_body(), 16384).await.unwrap(),
        )
        .unwrap();
        assert_eq!(info.bind_addr, "0.0.0.0");
        assert_eq!(info.daemon_port, 47821);
        assert_eq!(info.clients.len(), 2);
        assert!(info.clients.iter().any(|c| c.user == "Local Admin" && c.client == "TUI"));
        assert!(info
            .clients
            .iter()
            .any(|c| c.user == "soulis" && c.client == "Naelu Android" && c.transport == "stream"));

        // Dropping the WS guard removes the WS client and broadcasts ClientsChanged
        drop(ws_guard);
        let remaining = state.connected_clients_snapshot();
        assert_eq!(remaining.len(), 1);
        assert_eq!(remaining[0].user, "soulis");
    }

    #[tokio::test]
    async fn login_assigns_distinct_device_ids_per_session_and_honors_explicit_device_id() {
        use assemblrr_core::services::{
            JellyfinAuthSession, JellyfinClient, JellyfinItemDetail, JellyfinLibraryItem,
            JellyfinPlaybackReport,
        };
        use assemblrr_protocol::MediaSegment;
        use std::sync::Mutex;

        struct RecordingJf {
            devices: Mutex<Vec<(Option<String>, Option<String>)>>,
        }

        #[async_trait]
        impl JellyfinClient for RecordingJf {
            fn base_url(&self) -> &str {
                "http://127.0.0.1:8096"
            }
            async fn authenticate_by_name(
                &self,
                username: &str,
                _: &str,
            ) -> CoreResult<JellyfinAuthSession> {
                Ok(JellyfinAuthSession {
                    access_token: "tok".into(),
                    user_id: "uid".into(),
                    username: username.into(),
                    server_id: "srv".into(),
                    is_admin: true,
                })
            }
            async fn authenticate_by_name_with_device(
                &self,
                username: &str,
                _: &str,
                device_id: Option<&str>,
                device_name: Option<&str>,
            ) -> CoreResult<JellyfinAuthSession> {
                self.devices.lock().unwrap().push((
                    device_id.map(ToOwned::to_owned),
                    device_name.map(ToOwned::to_owned),
                ));
                Ok(JellyfinAuthSession {
                    access_token: format!("tok-{}", device_id.unwrap_or("default")),
                    user_id: "uid".into(),
                    username: username.into(),
                    server_id: "srv".into(),
                    is_admin: true,
                })
            }
            async fn resume_items(&self, _: &str, _: &str) -> CoreResult<Vec<JellyfinLibraryItem>> {
                Ok(vec![])
            }
            async fn next_up_items(&self, _: &str, _: &str) -> CoreResult<Vec<JellyfinLibraryItem>> {
                Ok(vec![])
            }
            async fn list_movies(&self, _: &str) -> CoreResult<Vec<JellyfinLibraryItem>> {
                Ok(vec![])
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

        let dir = tempdir().unwrap();
        let jf = Arc::new(RecordingJf {
            devices: Mutex::new(Vec::new()),
        });
        let state = Arc::new(AppState::new(
            47821,
            "local-secret-token".into(),
            dir.path().join("config.toml"),
            dir.path().join("state"),
            None,
            Arc::new(FakeDocker),
            EventBus::new(16),
        ));
        state.clients.write().await.jellyfin = jf.clone();
        let app = build_router(state);

        // Two logins without device_id get distinct generated DeviceIds
        for _ in 0..2 {
            let resp = app
                .clone()
                .oneshot(
                    Request::post("/v1/auth/login")
                        .header(header::CONTENT_TYPE, "application/json")
                        .body(Body::from(r#"{"username":"soulis","password":"pw"}"#))
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(resp.status(), StatusCode::OK);
        }

        // Explicit device_id and device_name are preserved
        let resp = app
            .oneshot(
                Request::post("/v1/auth/login")
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(
                        r#"{"username":"soulis","password":"pw","device_id":"naelu-desktop-1","device_name":"Naelu Desktop"}"#,
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);

        let recorded = jf.devices.lock().unwrap().clone();
        assert_eq!(recorded.len(), 3);
        assert!(recorded[0].0.is_some() && recorded[1].0.is_some());
        assert_ne!(recorded[0].0, recorded[1].0);
        assert_eq!(recorded[2].0.as_deref(), Some("naelu-desktop-1"));
        assert_eq!(recorded[2].1.as_deref(), Some("Naelu Desktop"));
    }
}
