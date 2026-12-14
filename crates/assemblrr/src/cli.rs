use std::path::Path;

use assemblrr_core::config::read_trimmed_file;
use assemblrr_protocol::{StackActionResponse, StackStatusResponse};
use reqwest::Client;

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
        if status.docker_available { "ok" } else { "unavailable" }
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
