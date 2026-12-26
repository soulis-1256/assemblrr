use std::net::SocketAddr;
use std::path::Path;
use std::time::Duration;

use assemblrr_core::config::read_trimmed_file;
use assemblrr_protocol::{HealthResponse, StackActionResponse, StackStatusResponse};
use reqwest::Client;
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
    let resp = Client::new()
        .get(url)
        .bearer_auth(token)
        .send()
        .await
        .map_err(|e| format!("Failed to reach assemblrr daemon: {e}"))?;
    if !resp.status().is_success() {
        return Err(format!("Daemon returned HTTP {}", resp.status()));
    }
    let status: StackStatusResponse = resp.json().await.map_err(|e| e.to_string())?;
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
    let resp = Client::new()
        .post(url)
        .bearer_auth(token)
        .send()
        .await
        .map_err(|e| format!("Failed to reach assemblrr daemon: {e}"))?;
    if !resp.status().is_success() {
        let body = resp.text().await.unwrap_or_default();
        return Err(format!("Stack {action} failed: {body}"));
    }
    let res: StackActionResponse = resp.json().await.map_err(|e| e.to_string())?;
    println!(
        "{} ({}/{} ready)",
        res.message, res.status.ready_count, res.status.total_count
    );
    Ok(())
}

pub async fn cmd_daemon_status(port: u16, state_dir: &Path) -> Result<(), String> {
    let client = Client::builder()
        .timeout(Duration::from_secs(3))
        .build()
        .map_err(|e| e.to_string())?;

    let health_url = format!("http://127.0.0.1:{port}/v1/health?quick=true");
    let health_resp = match client.get(&health_url).send().await {
        Ok(r) if r.status().is_success() => r,
        Ok(r) => {
            return Err(format!(
                "Daemon at 127.0.0.1:{port} returned HTTP {}",
                r.status()
            ));
        }
        Err(_) => {
            return Err(format!(
                "assemblrr daemon is not running on 127.0.0.1:{port}"
            ));
        }
    };

    let health: HealthResponse = health_resp.json().await.map_err(|e| e.to_string())?;
    let token_path = state_dir.join("daemon.token");
    let auth_state = match read_trimmed_file(&token_path) {
        None => format!("token missing ({})", token_path.display()),
        Some(tok) => {
            let ping_url = format!("http://127.0.0.1:{port}/v1/daemon/ping");
            match client.get(&ping_url).bearer_auth(tok).send().await {
                Ok(r) if r.status().is_success() => "ok".to_string(),
                Ok(r) => format!("rejected (HTTP {})", r.status()),
                Err(e) => format!("error ({e})"),
            }
        }
    };

    println!(
        "assemblrr daemon v{} running on http://127.0.0.1:{port} (installed: {}, auth: {auth_state})",
        health.version, health.installed
    );
    if auth_state != "ok" {
        return Err(format!("daemon token check failed: {auth_state}"));
    }
    Ok(())
}

pub async fn cmd_daemon_stop(port: u16, state_dir: &Path) -> Result<(), String> {
    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    if TcpStream::connect(addr).await.is_err() {
        println!("assemblrr daemon is not running on 127.0.0.1:{port}");
        return Ok(());
    }

    let token = read_daemon_token(state_dir)?;
    let client = Client::builder()
        .timeout(Duration::from_secs(3))
        .build()
        .map_err(|e| e.to_string())?;

    let url = format!("http://127.0.0.1:{port}/v1/daemon/shutdown");
    let resp = client
        .post(&url)
        .bearer_auth(token)
        .send()
        .await
        .map_err(|e| format!("Failed to reach assemblrr daemon: {e}"))?;

    if !resp.status().is_success() {
        return Err(format!("Daemon shutdown returned HTTP {}", resp.status()));
    }

    // Wait briefly for the loopback listener to close cleanly
    for _ in 0..30 {
        tokio::time::sleep(Duration::from_millis(100)).await;
        if TcpStream::connect(addr).await.is_err() {
            println!("assemblrr daemon stopped");
            return Ok(());
        }
    }

    println!("Shutdown requested; daemon is still exiting on 127.0.0.1:{port}");
    Ok(())
}

pub async fn cmd_daemon_install() -> Result<(), String> {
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
        let unit_body = SYSTEMD_SERVICE_TEMPLATE
            .replace("ExecStart=%h/.local/bin/assemblrr daemon", &format!("ExecStart={exe} daemon"));
        let unit_path = unit_dir.join("assemblrr.service");
        std::fs::write(&unit_path, unit_body)
            .map_err(|e| format!("Failed to write {}: {e}", unit_path.display()))?;

        run_cmd("systemctl", &["--user", "daemon-reload"]).await?;
        let _ = run_cmd("systemctl", &["--user", "stop", "assemblrr.service"]).await;
        run_cmd("systemctl", &["--user", "enable", "--now", "assemblrr.service"]).await?;
        println!(
            "Installed and started user service at {}",
            unit_path.display()
        );
        return Ok(());
    }

    #[cfg(windows)]
    {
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
        println!("Installed Windows logon task 'AssemblrrDaemon' ({})", exe.display());
        return Ok(());
    }

    #[cfg(not(any(target_os = "linux", windows)))]
    {
        Err("Service installation is currently supported on Linux (systemd --user) and Windows".to_string())
    }
}

pub async fn cmd_daemon_uninstall(port: u16, state_dir: &Path) -> Result<(), String> {
    #[cfg(target_os = "linux")]
    {
        let _ = run_cmd("systemctl", &["--user", "disable", "--now", "assemblrr.service"]).await;
        if let Some(config_dir) = dirs::config_dir() {
            let unit_path = config_dir
                .join("systemd")
                .join("user")
                .join("assemblrr.service");
            if unit_path.exists() {
                let _ = std::fs::remove_file(&unit_path);
            }
        }
        let _ = run_cmd("systemctl", &["--user", "daemon-reload"]).await;
        let _ = cmd_daemon_stop(port, state_dir).await;
        println!("Removed assemblrr user service");
        return Ok(());
    }

    #[cfg(windows)]
    {
        let _ = run_cmd("schtasks", &["/Delete", "/F", "/TN", "AssemblrrDaemon"]).await;
        let _ = cmd_daemon_stop(port, state_dir).await;
        println!("Removed Windows logon task 'AssemblrrDaemon'");
        return Ok(());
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
