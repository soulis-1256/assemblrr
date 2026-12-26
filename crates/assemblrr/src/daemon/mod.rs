pub mod auth;
pub mod error;
pub mod routes;
pub mod state;

use std::fs;
use std::io::ErrorKind;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use assemblrr_core::config::{read_trimmed_file, set_dir_mode_0700, write_private_file, Config};
use assemblrr_core::docker::{build_stack_status, CliDockerRunner, DockerRunner};
use assemblrr_core::events::EventBus;
use assemblrr_protocol::{HealthResponse, WsEvent};
use axum::middleware;
use axum::routing::{delete, get, post};
use axum::Router;
use rand::Rng;
use tokio::net::TcpListener;
use tokio::sync::Notify;
use tower_http::trace::TraceLayer;
use tracing::{info, warn};

use crate::daemon::auth::{cors_denial_middleware, require_bearer_auth};
use crate::daemon::state::AppState;

pub fn generate_daemon_token() -> String {
    let mut bytes = [0u8; 32];
    rand::rng().fill(&mut bytes);
    hex::encode(bytes)
}

pub fn build_router(state: Arc<AppState>) -> Router {
    let protected = Router::new()
        .route("/v1/daemon/ping", get(routes::health::daemon_ping))
        .route("/v1/daemon/shutdown", post(routes::health::daemon_shutdown))
        .route("/v1/auth/login", post(routes::auth::login))
        .route("/v1/setup/schema", get(routes::setup::get_schema))
        .route("/v1/setup/verify/{step}", post(routes::setup::verify_step))
        .route("/v1/setup/apply", post(routes::setup::apply_setup))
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
        .route(
            "/v1/library/{media_type}/{tmdb_id}",
            delete(routes::requests::delete_library_item),
        )
        .route("/v1/downloads", get(routes::requests::list_downloads))
        .route(
            "/v1/downloads/limits",
            get(routes::requests::get_transfer_limits)
                .put(routes::requests::set_transfer_limits),
        )
        .route(
            "/v1/playback/{jellyfin_id}",
            get(routes::playback::get_playback_info),
        )
        .route(
            "/v1/playback/{jellyfin_id}/progress",
            post(routes::playback::report_progress),
        )
        .layer(middleware::from_fn_with_state(
            state.clone(),
            require_bearer_auth,
        ));

    Router::new()
        .route("/v1/health", get(routes::health::health))
        .route("/v1/events", get(routes::ws::ws_events))
        .merge(protected)
        .layer(middleware::from_fn(cors_denial_middleware))
        .layer(TraceLayer::new_for_http())
        .with_state(state)
}

pub async fn run_daemon(port: u16, config_path: PathBuf, state_dir: PathBuf) -> Result<(), String> {
    // Bind loopback port BEFORE touching daemon.token or spawning background
    // watchers so a duplicate invocation can never clobber a live daemon's token.
    let addr = SocketAddr::from(([127, 0, 0, 1], port));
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

    let token = generate_daemon_token();
    let token_path = state_dir.join("daemon.token");
    write_private_file(&token_path, &token).map_err(|e| format!("write daemon.token failed: {e}"))?;

    let docker: Arc<dyn DockerRunner> = Arc::new(CliDockerRunner);
    let events = EventBus::new(256);

    let state = Arc::new(AppState::new(
        port,
        token.clone(),
        config_path.clone(),
        initial_cfg,
        docker,
        events,
    ));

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

    let serve_result = axum::serve(listener, app)
        .with_graceful_shutdown(shutdown_signal(shutdown_notify))
        .await
        .map_err(|e| format!("daemon server error: {e}"));

    remove_owned_token_file(&token_path, &token);
    serve_result
}

async fn describe_addr_in_use(port: u16, addr: SocketAddr, err: &std::io::Error) -> String {
    let url = format!("http://127.0.0.1:{port}/v1/health?quick=true");
    if let Ok(client) = reqwest::Client::builder()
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
        let mut last_count = 0usize;
        loop {
            let sleep_secs = if last_count > 0 { 2 } else { 8 };
            tokio::time::sleep(Duration::from_secs(sleep_secs)).await;

            let (req_engine, jf_key) = dl_state.request_engine_and_jf_key().await;
            match req_engine.poll_and_broadcast(jf_key.as_deref()).await {
                Ok(items) => {
                    last_count = items.len();
                }
                Err(e) => {
                    warn!("background download poll error: {e}");
                    last_count = 0;
                }
            }
        }
    });

    // Stack container health watcher — only query Docker when at least one
    // WebSocket client is connected so socket-activated docker.service stays
    // idle while naelu is closed.
    let stack_state = state;
    tokio::spawn(async move {
        let mut prev_services = Vec::new();
        loop {
            tokio::time::sleep(Duration::from_secs(10)).await;
            if !stack_state.events.has_subscribers() {
                prev_services.clear();
                continue;
            }
            let cfg = stack_state.current_config().await;
            let docker_ok = stack_state.docker.is_available().await;
            let rows = if docker_ok {
                stack_state.query_stack_rows(cfg.as_ref()).await
            } else {
                Vec::new()
            };
            let status = build_stack_status(cfg.as_ref(), docker_ok, &rows);
            if status.services != prev_services {
                prev_services = status.services.clone();
                stack_state
                    .events
                    .publish(WsEvent::StackHealth {
                        services: status.services,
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

    fn test_app() -> Router {
        let dir = tempdir().unwrap();
        let cfg_path = dir.path().join("config.toml");
        std::mem::forget(dir);
        let state = Arc::new(AppState::new(
            47821,
            "test-secret-token".to_string(),
            cfg_path,
            None,
            Arc::new(FakeDocker),
            EventBus::new(32),
        ));
        build_router(state)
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
    async fn protected_routes_enforce_bearer_auth_and_seerr_defaults_false() {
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
            .find(|f| f.id == "seerr_enabled")
            .unwrap();
        assert_eq!(seerr_field.default_value, Some(serde_json::json!(false)));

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
        let cli_seerr = cli_schema
            .steps
            .iter()
            .flat_map(|s| &s.fields)
            .find(|f| f.id == "seerr_enabled")
            .unwrap();
        assert_eq!(cli_seerr.default_value, Some(serde_json::json!(true)));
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

        let err = run_daemon(port, cfg_path, state_dir)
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
            None,
            Arc::new(CountingDocker(docker_calls.clone())),
            EventBus::new(16),
        ));
        let shutdown_rx = state.shutdown.clone();
        let app = build_router(state);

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
        tokio::time::timeout(Duration::from_secs(1), notified)
            .await
            .expect("shutdown notify should fire");
    }
}
