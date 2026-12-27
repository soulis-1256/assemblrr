use assemblrr_core::setup::apply::config_from_answers;
use assemblrr_protocol::{SetupAnswers, SetupSchemaResponse, SetupStatus};
use axum::{http::StatusCode, response::IntoResponse, Json, Router};
use reqwest::Client;
use serde_json::json;
use std::{fs, path::Path, sync::Arc, time::Duration};
use tempfile::tempdir;
use tokio::{
    net::TcpListener,
    process::{Child, Command},
    time::sleep,
};

struct Daemon {
    child: Child,
    client: Client,
    url: String,
    token: String,
}

impl Daemon {
    async fn launch(dir: &Path) -> Self {
        let port = TcpListener::bind("127.0.0.1:0")
            .await
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let state = dir.join("state");
        let mut child = Command::new(env!("CARGO_BIN_EXE_assemblrr"))
            .args(["daemon", "run"])
            .current_dir(dir)
            .env("ASSEMBLRR_PORT", port.to_string())
            .env("ASSEMBLRR_CONFIG", dir.join("config.toml"))
            .env("ASSEMBLRR_STATE_DIR", &state)
            .env("NO_PROXY", "*")
            // No access to host Docker. All service URLs use the test listener.
            .env("PATH", dir)
            .env("DOCKER_HOST", "tcp://127.0.0.1:1")
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let url = format!("http://127.0.0.1:{port}/v1");
        let client = Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(3))
            .build()
            .unwrap();
        for _ in 0..100 {
            assert!(child.try_wait().unwrap().is_none());
            if let Ok(token) = fs::read_to_string(state.join("daemon.token")) {
                if client
                    .get(format!("{url}/daemon/ping"))
                    .bearer_auth(&token)
                    .send()
                    .await
                    .is_ok_and(|r| r.status().is_success())
                {
                    return Self {
                        child,
                        client,
                        url,
                        token,
                    };
                }
            }
            sleep(Duration::from_millis(30)).await;
        }
        panic!("test daemon did not start");
    }

    async fn post(&self, route: &str, data: serde_json::Value) -> StatusCode {
        self.client
            .post(format!("{}/{}", self.url, route))
            .bearer_auth(&self.token)
            .json(&data)
            .send()
            .await
            .unwrap()
            .status()
    }

    async fn status(&self) -> SetupStatus {
        let data = self
            .client
            .get(format!("{}/setup/status", self.url))
            .bearer_auth(&self.token)
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap();
        assert!(!data.contains("login"));
        serde_json::from_str(&data).unwrap()
    }

    async fn idle(&self) -> SetupStatus {
        for _ in 0..200 {
            let status = self.status().await;
            if !status.running {
                return status;
            }
            sleep(Duration::from_millis(50)).await;
        }
        panic!("apply still running");
    }
}
#[tokio::test]
async fn password_change_resumes_after_restart_without_replaying_completed_services() {
    exercise_recovery(false).await;
}

#[tokio::test]
async fn restart_between_jellyfin_password_change_and_rename() {
    exercise_recovery(true).await;
}

async fn exercise_recovery(rename: bool) {
    use std::sync::atomic::{AtomicUsize, Ordering};

    // Stop the process in the middle of a Jellyfin call, then test a failed
    // retry before allowing a login with the old password.
    let entered = Arc::new(tokio::sync::Notify::new());
    let phase = Arc::new(AtomicUsize::new(0));
    let writes = Arc::new(AtomicUsize::new(0));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let stub =
        Router::new().fallback({
            let entered = entered.clone();
            let phase = phase.clone();
            let writes = writes.clone();
            move |uri: axum::http::Uri, method: axum::http::Method, body: axum::body::Bytes| {
                let entered = entered.clone();
                let phase = phase.clone();
                let writes = writes.clone();
                async move {
                    let path = uri.path();
                    if path.starts_with("/api/v")
                        && !path.starts_with("/api/v1/auth/jellyfin")
                        && !path.starts_with("/api/v1/settings/")
                        && method != axum::http::Method::GET
                    {
                        writes.fetch_add(1, Ordering::SeqCst);
                    }
                    Json(match path {
                    "/api/system/settings" if phase.load(Ordering::SeqCst) == 2 => {
                        return StatusCode::SERVICE_UNAVAILABLE.into_response()
                    }
                    "/api/v2/auth/login" => return StatusCode::NO_CONTENT.into_response(),
                    "/api/v1/applications/schema" => {
                        json!([{"implementationName":"Radarr"},{"implementationName":"Sonarr"}])
                    }
                    "/api/v3/rootfolder"
                    | "/api/v3/downloadclient"
                    | "/api/v3/qualityprofile"
                    | "/api/v1/applications"
                    | "/api/v1/indexer"
                    | "/api/v1/indexer/schema"
                    | "/api/v1/indexerProxy"
                    | "/api/v1/settings/radarr"
                    | "/api/v1/settings/sonarr"
                    | "/api/v1/settings/jellyfin/library/sync"
                    | "/Library/VirtualFolders" => json!([]),
                    "/api/v1/settings/public" => json!({"initialized": true}),
                    "/api/v1/settings/jellyfin/sync" => json!({"running": true}),
                    "/api/v1/auth/jellyfin" => json!({"id": 1}),
                    "/System/Info/Public" => {
                        if phase.load(Ordering::SeqCst) == 0 {
                            entered.notify_one();
                            std::future::pending::<()>().await;
                        }
                        json!({"StartupWizardCompleted":true})
                    }
                    "/Users/AuthenticateByName" => {
                        let data: serde_json::Value = serde_json::from_slice(&body).unwrap();
                        let allowed = match phase.load(Ordering::SeqCst) {
                            1 => data["Username"] == "admin" && data["Pw"] == "old-login",
                            5 => data["Username"] == "admin" && data["Pw"] == "new-login",
                            2 => data["Username"] == if rename { "renamed" } else { "admin" }
                                && data["Pw"] == "new-login",
                            _ => false,
                        };
                        if !allowed {
                            return StatusCode::UNAUTHORIZED.into_response();
                        }
                        json!({"User":{"Id":"123","Name":data["Username"]},"AccessToken":"token"})
                    }
                    "/Users/123/Password" => {
                        assert_eq!(phase.load(Ordering::SeqCst), 1);
                        let data: serde_json::Value = serde_json::from_slice(&body).unwrap();
                        assert_eq!(data["CurrentPw"], "old-login");
                        assert_eq!(data["NewPw"], "new-login");
                        if rename {
                            phase.store(5, Ordering::SeqCst);
                            entered.notify_one();
                            std::future::pending::<()>().await;
                        }
                        phase.store(2, Ordering::SeqCst);
                        json!({})
                    }
                    "/Users/123/Name" => {
                        assert_eq!(phase.load(Ordering::SeqCst), 5);
                        assert_eq!(uri.query(), Some("name=renamed"));
                        phase.store(2, Ordering::SeqCst);
                        json!({})
                    }
                    "/Auth/Keys" => json!({"Items":[{"AppName":"assemblrr","AccessToken":"key"}]}),
                    _ => json!({}),
                })
                .into_response()
                }
            }
        });
    let server = tokio::spawn(async move { axum::serve(listener, stub).await.unwrap() });

    let dir = tempdir().unwrap();
    let path = dir.path().join("config.toml");
    let mut cfg = config_from_answers(&SetupAnswers::default(), None).unwrap();
    cfg.paths.install_dir = dir.path().join("stack");
    cfg.paths.media_dir = dir.path().join("media");
    cfg.features.byparr_enabled = false;
    cfg.vpn.enabled = false;
    let endpoints = &mut cfg.endpoints;
    endpoints.qbit_url = base.clone();
    endpoints.radarr_url = base.clone();
    endpoints.sonarr_url = base.clone();
    endpoints.prowlarr_url = base.clone();
    endpoints.jellyfin_url = base.clone();
    endpoints.bazarr_url = base.clone();
    endpoints.seerr_url = base;
    cfg.save(&path).unwrap();
    fs::create_dir_all(cfg.secrets_dir()).unwrap();
    fs::write(cfg.secrets_dir().join("auth_password.txt"), "old-login").unwrap();
    fs::write(
        cfg.secrets_dir().join("auth_username.txt"),
        &cfg.account.username,
    )
    .unwrap();
    for service in ["radarr", "sonarr", "prowlarr", "bazarr"] {
        let folder = cfg.paths.install_dir.join("config").join(service);
        fs::create_dir_all(&folder).unwrap();
        fs::write(folder.join("config.xml"), "<ApiKey>mock-key</ApiKey>").unwrap();
        fs::write(folder.join("config.ini"), "apikey = mock-key").unwrap();
    }
    let mut daemon = Daemon::launch(dir.path()).await;
    let schema: SetupSchemaResponse = daemon
        .client
        .get(format!("{}/setup/schema", daemon.url))
        .bearer_auth(&daemon.token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let mut answers = SetupAnswers::default();
    for field in schema.steps.iter().flat_map(|s| &s.fields) {
        if let Some(value) = &field.default_value {
            answers.values.insert(field.id.clone(), value.clone());
        }
    }
    answers
        .values
        .insert("auth_password".into(), json!("new-login"));
    if rename {
        answers
            .values
            .insert("auth_username".into(), json!("renamed"));
    }
    let data = json!({"answers": answers});
    assert_eq!(
        daemon.post("setup/apply", data.clone()).await,
        StatusCode::OK
    );
    tokio::time::timeout(Duration::from_secs(12), entered.notified())
        .await
        .unwrap();
    let status = daemon.status().await;
    assert!(status.running);
    let pending = status.pending.unwrap();
    assert_eq!(
        pending.completed,
        ["qbittorrent", "radarr", "sonarr", "prowlarr"]
    );
    assert_eq!(pending.remaining, ["jellyfin", "bazarr", "seerr"]);
    daemon.child.kill().await.unwrap();
    let before = writes.load(Ordering::SeqCst);
    assert!(before > 0);
    let journal = dir.path().join("config.toml.pending.json");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            fs::metadata(&journal).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }
    assert!(!fs::read_to_string(&journal).unwrap().contains("new-login"));

    let mut daemon = Daemon::launch(dir.path()).await;
    assert_eq!(daemon.status().await.pending, Some(pending.clone()));
    assert_eq!(
        daemon
            .client
            .get(format!("{}/setup/status", daemon.url))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        daemon.post("setup/resume", json!({"id":"stale"})).await,
        StatusCode::CONFLICT
    );
    assert_eq!(daemon.post("setup/apply", data).await, StatusCode::CONFLICT);
    let resume = json!({"id":pending.id});
    phase.store(4, Ordering::SeqCst);
    assert_eq!(
        daemon.post("setup/resume", resume.clone()).await,
        StatusCode::OK
    );
    assert_eq!(daemon.idle().await.pending, Some(pending.clone()));
    phase.store(1, Ordering::SeqCst);
    assert_eq!(
        daemon.post("setup/resume", resume.clone()).await,
        StatusCode::OK
    );
    if rename {
        tokio::time::timeout(Duration::from_secs(8), entered.notified())
            .await
            .unwrap();
        daemon.child.kill().await.unwrap();
        daemon = Daemon::launch(dir.path()).await;
        assert_eq!(daemon.status().await.pending, Some(pending.clone()));
        assert_eq!(
            daemon.post("setup/resume", resume.clone()).await,
            StatusCode::OK
        );
    }
    let retry = daemon.idle().await.pending.unwrap();
    assert_eq!(phase.load(Ordering::SeqCst), 2);
    // Even a nonfatal warning must survive a restart and be retried on its own.
    assert_eq!(retry.remaining, ["bazarr"]);
    assert!(retry.completed.contains(&"jellyfin".to_string()));
    assert!(!fs::read_to_string(&journal).unwrap().contains("old-login"));
    daemon.child.kill().await.unwrap();

    let mut daemon = Daemon::launch(dir.path()).await;
    phase.store(3, Ordering::SeqCst);
    assert_eq!(
        daemon.post("setup/resume", resume.clone()).await,
        StatusCode::OK
    );
    assert!(daemon.idle().await.pending.is_none());
    assert_eq!(writes.load(Ordering::SeqCst), before);
    assert!(!journal.exists());
    assert_eq!(
        daemon.post("setup/resume", resume).await,
        StatusCode::CONFLICT
    );
    daemon.child.kill().await.unwrap();
    server.abort();
}
