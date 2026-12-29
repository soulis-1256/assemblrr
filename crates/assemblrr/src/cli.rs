use std::net::{IpAddr, SocketAddr};
use std::path::Path;
use std::process::Stdio;
use std::time::Duration;

use assemblrr_core::config::read_trimmed_file;
use assemblrr_protocol::{
    ApiErrorResponse, HealthResponse, ServiceLogsResponse, StackActionResponse, StackStatusResponse,
};
use reqwest::Client;
use tokio::io::AsyncReadExt;
use tokio::net::TcpStream;

#[cfg(target_os = "linux")]
const SYSTEMD_SERVICE_TEMPLATE: &str = include_str!("../../../packaging/systemd/assemblrr.service");

fn read_daemon_token(state_dir: &Path) -> Result<String, String> {
    let token_path = state_dir.join("daemon.token");
    read_trimmed_file(&token_path).ok_or_else(|| {
        format!(
            "Could not read daemon token at {} — is `assemblrr daemon` running?",
            token_path.display()
        )
    })
}

pub async fn cmd_status(port: u16, state_dir: &Path) -> Result<(), String> {
    let token = read_daemon_token(state_dir)?;
    let url = format!("http://127.0.0.1:{port}/v1/stack/status");
    let resp = loopback_client(Duration::from_secs(30))?
        .get(url)
        .bearer_auth(token)
        .send()
        .await
        .map_err(|e| format!("Failed to reach assemblrr daemon: {e}"))?;
    let status: StackStatusResponse = checked(resp)
        .await?
        .json()
        .await
        .map_err(|e| e.to_string())?;
    println!(
        "assemblrr stack: {}/{} ready (docker: {})",
        status.ready_count,
        status.total_count,
        if status.docker_available {
            "ok"
        } else {
            "unavailable"
        }
    );
    for svc in status.services {
        let icon = if svc.ready { "✓" } else { "✗" };
        let url_str = svc.ui_url.unwrap_or_default();
        println!("  {icon} {:<16} {:<12} {url_str}", svc.name, svc.state);
    }
    Ok(())
}

pub async fn cmd_stack_action(port: u16, state_dir: &Path, action: &str) -> Result<(), String> {
    let token = read_daemon_token(state_dir)?;
    let url = format!("http://127.0.0.1:{port}/v1/stack/{action}");
    let resp = loopback_client(Duration::from_secs(300))?
        .post(url)
        .bearer_auth(token)
        .send()
        .await
        .map_err(|e| format!("Failed to reach assemblrr daemon: {e}"))?;
    let res: StackActionResponse = checked(resp)
        .await?
        .json()
        .await
        .map_err(|e| e.to_string())?;
    if !res.ok {
        return Err(res.message);
    }
    println!(
        "{} ({}/{} ready)",
        res.message, res.status.ready_count, res.status.total_count
    );
    Ok(())
}

fn loopback_client(timeout: Duration) -> Result<Client, String> {
    Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(2))
        .timeout(timeout)
        .build()
        .map_err(|e| e.to_string())
}

async fn checked(resp: reqwest::Response) -> Result<reqwest::Response, String> {
    let status = resp.status();
    if status.is_success() {
        return Ok(resp);
    }
    let message = resp
        .json::<ApiErrorResponse>()
        .await
        .map(|body| format!(" — {}", body.message))
        .unwrap_or_default();
    Err(format!("Daemon returned HTTP {status}{message}"))
}

async fn listening(port: u16) -> Result<bool, String> {
    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    match tokio::time::timeout(Duration::from_secs(1), TcpStream::connect(addr)).await {
        Ok(Ok(_)) => Ok(true),
        Ok(Err(e)) if e.kind() == std::io::ErrorKind::ConnectionRefused => Ok(false),
        Ok(Err(e)) => Err(format!("Cannot check {addr}: {e}")),
        Err(_) => Err(format!("Timed out checking {addr}")),
    }
}

/// Check the public, Docker-free health endpoint before using the local token.
async fn probe(client: &Client, port: u16, state_dir: &Path) -> Result<HealthResponse, String> {
    let base = format!("http://127.0.0.1:{port}/v1");
    let health = client
        .get(format!("{base}/health?quick=true"))
        .send()
        .await
        .map_err(|e| {
            if e.is_connect() {
                format!("assemblrr daemon is not running on 127.0.0.1:{port}")
            } else {
                format!("Daemon health check failed: {e}")
            }
        })?;
    let health = checked(health)
        .await?
        .json::<HealthResponse>()
        .await
        .map_err(|_| format!("Port {port} did not return assemblrr health information"))?;
    if health.daemon_port != port {
        return Err(format!("Unexpected daemon port {}", health.daemon_port));
    }
    let token = read_daemon_token(state_dir)?;
    let ping = client
        .get(format!("{base}/daemon/ping"))
        .bearer_auth(token)
        .send()
        .await
        .map_err(|e| format!("Daemon token check failed: {e}"))?;
    let ping = checked(ping)
        .await?
        .json::<serde_json::Value>()
        .await
        .map_err(|e| format!("Invalid daemon ping: {e}"))?;
    if ping["ok"] != true || ping["daemon_port"] != port {
        return Err("Daemon did not confirm the authenticated ping".into());
    }
    Ok(health)
}

pub async fn cmd_daemon_status(port: u16, state_dir: &Path) -> Result<(), String> {
    let client = loopback_client(Duration::from_secs(3))?;
    let health = probe(&client, port, state_dir).await?;
    println!(
        "assemblrr daemon v{} running on http://127.0.0.1:{port} (installed: {}, auth: ok)",
        health.version, health.installed
    );
    Ok(())
}

pub async fn cmd_logs(
    port: u16,
    state_dir: &Path,
    service: &str,
    tail: u32,
) -> Result<(), String> {
    let token = read_daemon_token(state_dir)?;
    let url = format!("http://127.0.0.1:{port}/v1/stack/logs/{service}?tail={tail}");
    let resp = loopback_client(Duration::from_secs(30))?
        .get(url)
        .bearer_auth(token)
        .send()
        .await
        .map_err(|e| format!("Failed to reach assemblrr daemon: {e}"))?;
    let logs: ServiceLogsResponse = checked(resp)
        .await?
        .json()
        .await
        .map_err(|e| e.to_string())?;
    println!("{}", logs.logs);
    Ok(())
}

/// Ensures a reachable, authenticated daemon is running on `127.0.0.1:<port>`,
/// starting one quietly in the background if needed. Returns `(health, token)`.
pub async fn ensure_daemon_for_tui(
    port: u16,
    config: &Path,
    state_dir: &Path,
) -> Result<(HealthResponse, String), String> {
    let client = loopback_client(Duration::from_secs(3))?;
    if listening(port).await? {
        let health = probe(&client, port, state_dir).await?;
        let token = read_daemon_token(state_dir)?;
        return Ok((health, token));
    }

    let exe = std::env::current_exe().map_err(|e| format!("Cannot locate assemblrr: {e}"))?;
    let mut command = tokio::process::Command::new(exe);
    command
        .args(["daemon", "run", "--port"])
        .arg(port.to_string())
        .arg("--config")
        .arg(config)
        .arg("--state-dir")
        .arg(state_dir)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    #[cfg(unix)]
    command.process_group(0);
    #[cfg(windows)]
    command.creation_flags(0x0800_0000);

    let mut child = command
        .spawn()
        .map_err(|e| format!("Cannot start daemon: {e}"))?;
    let ready = tokio::time::timeout(Duration::from_secs(8), async {
        loop {
            if let Some(status) = child.try_wait().map_err(|e| e.to_string())? {
                let mut reason = String::new();
                if let Some(mut stderr) = child.stderr.take() {
                    let _ = stderr.read_to_string(&mut reason).await;
                }
                return Err(format!("Daemon exited ({status}): {}", reason.trim()));
            }
            if let Ok(health) = probe(&client, port, state_dir).await {
                let token = read_daemon_token(state_dir)?;
                return Ok((health, token));
            }
            tokio::time::sleep(Duration::from_millis(75)).await;
        }
    })
    .await;
    match ready {
        Ok(Ok(pair)) => Ok(pair),
        Ok(Err(err)) => Err(err),
        Err(_) => {
            let _ = child.kill().await;
            Err(format!(
                "Daemon on port {port} did not become ready. Use 'assemblrr daemon run' to inspect startup."
            ))
        }
    }
}

pub fn daemon_service_installed() -> bool {
    #[cfg(target_os = "linux")]
    {
        dirs::config_dir()
            .map(|d| d.join("systemd/user/assemblrr.service").exists())
            .unwrap_or(false)
    }
    #[cfg(not(target_os = "linux"))]
    {
        false
    }
}

pub async fn cmd_daemon_start(
    bind: IpAddr,
    port: u16,
    config: &Path,
    state_dir: &Path,
) -> Result<(), String> {
    let client = loopback_client(Duration::from_secs(3))?;
    if listening(port).await? {
        probe(&client, port, state_dir).await?;
        println!("assemblrr daemon is already running on {bind}:{port}");
        return Ok(());
    }

    let exe = std::env::current_exe().map_err(|e| format!("Cannot locate assemblrr: {e}"))?;
    let mut command = tokio::process::Command::new(exe);
    command
        .args(["daemon", "run", "--bind"])
        .arg(bind.to_string())
        .arg("--port")
        .arg(port.to_string())
        .arg("--config")
        .arg(config)
        .arg("--state-dir")
        .arg(state_dir)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    #[cfg(unix)]
    command.process_group(0);
    #[cfg(windows)]
    command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW

    let mut child = command
        .spawn()
        .map_err(|e| format!("Cannot start daemon: {e}"))?;
    let ready = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if let Some(status) = child.try_wait().map_err(|e| e.to_string())? {
                let mut reason = String::new();
                if let Some(mut stderr) = child.stderr.take() {
                    let _ = stderr.read_to_string(&mut reason).await;
                }
                return Err(format!("Daemon exited ({status}): {}", reason.trim()));
            }
            if probe(&client, port, state_dir).await.is_ok() {
                return Ok(());
            }
            tokio::time::sleep(Duration::from_millis(75)).await;
        }
    })
    .await;
    match ready {
        Ok(Ok(())) => {
            println!("assemblrr daemon started on http://{bind}:{port}");
            Ok(())
        }
        Ok(Err(err)) => Err(err),
        Err(_) => {
            let _ = child.kill().await;
            Err(format!("Daemon on port {port} did not become ready. Use 'assemblrr daemon run' to inspect startup."))
        }
    }
}

pub async fn cmd_daemon_stop(port: u16, state_dir: &Path) -> Result<(), String> {
    if !listening(port).await? {
        println!("assemblrr daemon is not running on 127.0.0.1:{port}");
        return Ok(());
    }
    let client = loopback_client(Duration::from_secs(3))?;
    probe(&client, port, state_dir).await?;
    let token = read_daemon_token(state_dir)?;
    let resp = client
        .post(format!("http://127.0.0.1:{port}/v1/daemon/shutdown"))
        .bearer_auth(&token)
        .send()
        .await
        .map_err(|e| format!("Failed to reach assemblrr daemon: {e}"))?;
    checked(resp).await?;
    // Wait for this daemon's listener and state to be released so a subsequent
    // start can safely claim both.
    for _ in 0..30 {
        tokio::time::sleep(Duration::from_millis(100)).await;
        if !listening(port).await?
            && read_trimmed_file(&state_dir.join("daemon.token")).as_ref() != Some(&token)
        {
            println!("assemblrr daemon stopped");
            return Ok(());
        }
    }
    Err(format!(
        "Shutdown requested but daemon on 127.0.0.1:{port} did not finish stopping"
    ))
}

pub async fn cmd_daemon_install(port: u16, state_dir: &Path) -> Result<(), String> {
    #[cfg(target_os = "linux")]
    {
        let config_dir = dirs::config_dir()
            .ok_or_else(|| "Could not determine XDG config directory".to_string())?;
        let unit_dir = config_dir.join("systemd").join("user");
        std::fs::create_dir_all(&unit_dir)
            .map_err(|e| format!("Failed to create {}: {e}", unit_dir.display()))?;

        let exe = std::env::current_exe()
            .map(|p| p.display().to_string())
            .unwrap_or_else(|_| "%h/.local/bin/assemblrr".to_string());
        let unit_body = SYSTEMD_SERVICE_TEMPLATE.replace(
            "ExecStart=%h/.local/bin/assemblrr daemon",
            &format!("ExecStart={exe} daemon"),
        );
        let unit_path = unit_dir.join("assemblrr.service");
        std::fs::write(&unit_path, unit_body)
            .map_err(|e| format!("Failed to write {}: {e}", unit_path.display()))?;

        run_cmd("systemctl", &["--user", "daemon-reload"]).await?;
        let _ = run_cmd("systemctl", &["--user", "stop", "assemblrr.service"]).await;
        // If an unmanaged daemon (e.g. auto-started by the TUI) is holding the port,
        // stop it cleanly so systemd can claim the port without an address collision.
        if listening(port).await.unwrap_or(false) {
            let _ = cmd_daemon_stop(port, state_dir).await;
        }
        run_cmd(
            "systemctl",
            &["--user", "enable", "--now", "assemblrr.service"],
        )
        .await?;
        println!(
            "Installed and started user service at {}",
            unit_path.display()
        );
        Ok(())
    }

    #[cfg(windows)]
    {
        let _ = (port, state_dir);
        let exe = std::env::current_exe()
            .map_err(|e| format!("Failed to resolve current executable: {e}"))?;
        let task_cmd = format!("\"{}\" daemon", exe.display());
        run_cmd(
            "schtasks",
            &[
                "/Create",
                "/F",
                "/SC",
                "ONLOGON",
                "/RL",
                "LIMITED",
                "/TN",
                "AssemblrrDaemon",
                "/TR",
                &task_cmd,
            ],
        )
        .await?;
        println!(
            "Installed Windows logon task 'AssemblrrDaemon' ({})",
            exe.display()
        );
        Ok(())
    }

    #[cfg(not(any(target_os = "linux", windows)))]
    {
        let _ = (port, state_dir);
        Err(
            "Service installation is currently supported on Linux (systemd --user) and Windows"
                .to_string(),
        )
    }
}

/// Removes the user auto-start service while keeping a live background daemon
/// running so an open TUI session does not lose its connection.
pub async fn cmd_daemon_uninstall_keep_running(
    port: u16,
    config: &Path,
    state_dir: &Path,
) -> Result<(), String> {
    cmd_daemon_uninstall(port, state_dir).await?;
    ensure_daemon_for_tui(port, config, state_dir).await?;
    Ok(())
}

pub async fn cmd_daemon_uninstall(port: u16, state_dir: &Path) -> Result<(), String> {
    #[cfg(target_os = "linux")]
    {
        let unit_path = dirs::config_dir()
            .ok_or_else(|| "Could not determine XDG config directory".to_string())?
            .join("systemd/user/assemblrr.service");
        if unit_path.try_exists().map_err(|e| e.to_string())? {
            run_cmd(
                "systemctl",
                &["--user", "disable", "--now", "assemblrr.service"],
            )
            .await?;
            std::fs::remove_file(&unit_path)
                .map_err(|e| format!("Failed to remove {}: {e}", unit_path.display()))?;
            run_cmd("systemctl", &["--user", "daemon-reload"]).await?;
        }
        cmd_daemon_stop(port, state_dir).await?;
        println!("Removed assemblrr user service");
        Ok(())
    }

    #[cfg(windows)]
    {
        run_cmd("schtasks", &["/Delete", "/F", "/TN", "AssemblrrDaemon"]).await?;
        cmd_daemon_stop(port, state_dir).await?;
        println!("Removed Windows logon task 'AssemblrrDaemon'");
        Ok(())
    }

    #[cfg(not(any(target_os = "linux", windows)))]
    {
        let _ = (port, state_dir);
        Err("Service uninstallation is currently supported on Linux and Windows".to_string())
    }
}

#[cfg(any(target_os = "linux", windows))]
async fn run_cmd(program: &str, args: &[&str]) -> Result<(), String> {
    let mut cmd = tokio::process::Command::new(program);
    cmd.args(args);
    #[cfg(windows)]
    {
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    let out = cmd
        .output()
        .await
        .map_err(|e| format!("Failed to run {program}: {e}"))?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
        return Err(format!("{program} {} failed: {stderr}", args.join(" ")));
    }
    Ok(())
}
