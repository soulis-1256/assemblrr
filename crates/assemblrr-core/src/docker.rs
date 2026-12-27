use std::collections::HashMap;
use std::path::{Path, PathBuf};

use assemblrr_protocol::{ServiceStatus, StackStatusResponse};
use async_trait::async_trait;
use tokio::process::Command;

use crate::config::Config;
use crate::error::{CoreError, CoreResult};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContainerPsRow {
    pub service: String,
    pub state: String,
    pub health: Option<String>,
}

#[async_trait]
pub trait DockerRunner: Send + Sync {
    async fn is_available(&self) -> bool;
    async fn compose_available(&self) -> bool;
    async fn compose_up(
        &self,
        project_dir: &Path,
        compose_files: &[PathBuf],
        services: &[String],
    ) -> CoreResult<()>;
    async fn compose_stop(&self, project_dir: &Path, compose_files: &[PathBuf]) -> CoreResult<()>;
    async fn compose_restart(
        &self,
        project_dir: &Path,
        compose_files: &[PathBuf],
    ) -> CoreResult<()>;
    async fn compose_ps(
        &self,
        project_dir: &Path,
        compose_files: &[PathBuf],
    ) -> CoreResult<Vec<ContainerPsRow>>;
    async fn list_known_containers(&self, names: &[String]) -> CoreResult<Vec<ContainerPsRow>>;
    async fn inspect_health(&self, container_name: &str) -> Option<String>;
    async fn exec_in_container(&self, container_name: &str, cmd: &[&str]) -> CoreResult<String>;
    async fn container_logs(&self, container_name: &str, tail: u32) -> CoreResult<String>;
    async fn stop_container(&self, container_name: &str) -> CoreResult<()> {
        let _ = container_name;
        Ok(())
    }
    async fn start_container(&self, container_name: &str) -> CoreResult<()> {
        let _ = container_name;
        Ok(())
    }
}

fn docker_command() -> Command {
    #[allow(unused_mut)]
    let mut cmd = Command::new("docker");
    #[cfg(windows)]
    {
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd
}

#[derive(Debug, Default, Clone)]
pub struct CliDockerRunner;

impl CliDockerRunner {
    fn build_compose_args(project_dir: &Path, compose_files: &[PathBuf]) -> Vec<String> {
        let mut args = vec![
            "compose".to_string(),
            "--project-name".to_string(),
            "assemblrr".to_string(),
            "--project-directory".to_string(),
            project_dir.display().to_string(),
        ];
        for f in compose_files {
            args.push("-f".to_string());
            args.push(f.display().to_string());
        }
        args
    }

    async fn run_docker(&self, args: &[String]) -> CoreResult<String> {
        let output = docker_command()
            .args(args)
            .output()
            .await
            .map_err(|e| CoreError::Docker(format!("failed to spawn docker: {e}")))?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
            let stdout = String::from_utf8_lossy(&output.stdout).trim().to_string();
            let raw = if !stderr.is_empty() { stderr } else { stdout };
            let detail = summarize_docker_error(&raw);
            return Err(CoreError::Docker(format!(
                "docker {} failed:\n{}",
                args.first().map(String::as_str).unwrap_or(""),
                detail
            )));
        }
        Ok(String::from_utf8_lossy(&output.stdout).to_string())
    }
}

#[async_trait]
impl DockerRunner for CliDockerRunner {
    async fn is_available(&self) -> bool {
        docker_command()
            .arg("info")
            .output()
            .await
            .map(|o| o.status.success())
            .unwrap_or(false)
    }

    async fn compose_available(&self) -> bool {
        docker_command()
            .args(["compose", "version"])
            .output()
            .await
            .map(|o| o.status.success())
            .unwrap_or(false)
    }

    async fn compose_up(
        &self,
        project_dir: &Path,
        compose_files: &[PathBuf],
        services: &[String],
    ) -> CoreResult<()> {
        let mut args = Self::build_compose_args(project_dir, compose_files);
        args.push("up".to_string());
        args.push("-d".to_string());
        args.push("--quiet-pull".to_string());
        if services.is_empty() {
            args.push("--remove-orphans".to_string());
        } else {
            args.push("--force-recreate".to_string());
            args.extend(services.iter().cloned());
        }
        self.run_docker(&args).await?;
        Ok(())
    }

    async fn compose_stop(&self, project_dir: &Path, compose_files: &[PathBuf]) -> CoreResult<()> {
        let mut args = Self::build_compose_args(project_dir, compose_files);
        args.push("stop".to_string());
        self.run_docker(&args).await?;
        Ok(())
    }

    async fn compose_restart(
        &self,
        project_dir: &Path,
        compose_files: &[PathBuf],
    ) -> CoreResult<()> {
        let mut args = Self::build_compose_args(project_dir, compose_files);
        args.push("restart".to_string());
        self.run_docker(&args).await?;
        Ok(())
    }

    async fn compose_ps(
        &self,
        project_dir: &Path,
        compose_files: &[PathBuf],
    ) -> CoreResult<Vec<ContainerPsRow>> {
        let mut args = Self::build_compose_args(project_dir, compose_files);
        args.extend([
            "ps".to_string(),
            "-a".to_string(),
            "--format".to_string(),
            "{{.Service}}\t{{.State}}\t{{.Health}}".to_string(),
        ]);
        let stdout = self.run_docker(&args).await?;
        Ok(parse_ps_rows(&stdout))
    }

    async fn list_known_containers(&self, names: &[String]) -> CoreResult<Vec<ContainerPsRow>> {
        let args = vec![
            "ps".to_string(),
            "-a".to_string(),
            "--format".to_string(),
            "{{.Names}}\t{{.State}}\t{{.Status}}".to_string(),
        ];
        let stdout = self.run_docker(&args).await?;
        let mut rows = Vec::new();
        for line in stdout.lines() {
            let parts: Vec<&str> = line.split('\t').collect();
            if parts.len() < 2 {
                continue;
            }
            let name = parts[0].trim();
            if !names.iter().any(|n| n == name) {
                continue;
            }
            let state = parts[1].trim().to_ascii_lowercase();
            let status_str = parts.get(2).copied().unwrap_or("").to_ascii_lowercase();
            let health = if status_str.contains("(healthy)") {
                Some("healthy".to_string())
            } else if status_str.contains("(unhealthy)") {
                Some("unhealthy".to_string())
            } else if status_str.contains("(health: starting)") {
                Some("starting".to_string())
            } else {
                None
            };
            rows.push(ContainerPsRow {
                service: name.to_string(),
                state,
                health,
            });
        }
        Ok(rows)
    }

    async fn inspect_health(&self, container_name: &str) -> Option<String> {
        let output = docker_command()
            .args([
                "inspect",
                "--format={{if .State.Health}}{{.State.Health.Status}}{{else}}{{.State.Status}}{{end}}",
                container_name,
            ])
            .output()
            .await
            .ok()?;
        if !output.status.success() {
            return None;
        }
        let s = String::from_utf8_lossy(&output.stdout).trim().to_string();
        if s.is_empty() { None } else { Some(s) }
    }

    async fn exec_in_container(&self, container_name: &str, cmd: &[&str]) -> CoreResult<String> {
        let mut args = vec!["exec".to_string(), container_name.to_string()];
        args.extend(cmd.iter().map(|s| (*s).to_string()));
        self.run_docker(&args).await
    }

    async fn container_logs(&self, container_name: &str, tail: u32) -> CoreResult<String> {
        let inspect = docker_command()
            .args([
                "inspect",
                "--format=Status={{.State.Status}} ExitCode={{.State.ExitCode}}{{if .State.Error}} Error={{.State.Error}}{{end}}",
                container_name,
            ])
            .output()
            .await
            .ok();
        let mut combined = String::new();
        if let Some(out) = inspect {
            if out.status.success() {
                let header = String::from_utf8_lossy(&out.stdout).trim().to_string();
                if !header.is_empty() {
                    combined.push_str(&header);
                    combined.push('\n');
                }
            }
        }
        let output = docker_command()
            .args(["logs", "--tail", &tail.to_string(), container_name])
            .output()
            .await
            .map_err(|e| CoreError::Docker(format!("docker logs failed: {e}")))?;
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        if !stdout.trim().is_empty() || !stderr.trim().is_empty() {
            if !combined.is_empty() {
                combined.push_str("--- container logs ---\n");
            }
            combined.push_str(&stdout);
            combined.push_str(&stderr);
        } else if !output.status.success() && combined.is_empty() {
            return Err(CoreError::Docker(format!(
                "Could not read logs for '{container_name}'"
            )));
        }
        Ok(combined.trim().to_string())
    }

    async fn stop_container(&self, container_name: &str) -> CoreResult<()> {
        self.run_docker(&["stop".to_string(), container_name.to_string()])
            .await?;
        Ok(())
    }

    async fn start_container(&self, container_name: &str) -> CoreResult<()> {
        self.run_docker(&["start".to_string(), container_name.to_string()])
            .await?;
        Ok(())
    }
}

pub fn parse_ps_rows(raw: &str) -> Vec<ContainerPsRow> {
    let mut rows = Vec::new();
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let mut parts = trimmed.split('\t');
        let service = match parts.next() {
            Some(s) if !s.trim().is_empty() => s.trim().to_string(),
            _ => continue,
        };
        let state = parts
            .next()
            .unwrap_or("unknown")
            .trim()
            .to_ascii_lowercase();
        let health = parts
            .next()
            .map(str::trim)
            .filter(|h| !h.is_empty())
            .map(|h| h.to_ascii_lowercase());
        rows.push(ContainerPsRow {
            service,
            state,
            health,
        });
    }
    rows
}

/// Strips noisy `docker compose pull` layer progress lines so actual errors
/// (like port conflicts or bad mount paths) appear cleanly at the top.
pub fn summarize_docker_error(raw: &str) -> String {
    let mut kept: Vec<&str> = Vec::new();
    for line in raw.lines() {
        let t = line.trim();
        if t.is_empty() {
            continue;
        }
        let is_pull_noise = t.contains("Pulling fs layer")
            || t.contains("Verifying Checksum")
            || t.contains("Download complete")
            || t.contains("Pull complete")
            || t.contains("Already exists")
            || t.ends_with(" Waiting")
            || t.ends_with(" Pulling")
            || t.contains(" Downloading [")
            || t.contains(" Extracting [");
        if !is_pull_noise {
            kept.push(t);
        }
    }
    if kept.is_empty() {
        let fallback: Vec<&str> = raw
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .rev()
            .take(20)
            .collect();
        return fallback.into_iter().rev().collect::<Vec<_>>().join("\n");
    }
    if kept.len() > 40 {
        let tail = &kept[kept.len() - 40..];
        return tail.join("\n");
    }
    kept.join("\n")
}

struct ServiceCatalogDef {
    id: &'static str,
    name: &'static str,
    ui_url: Option<String>,
}

pub fn expected_services(cfg: Option<&Config>) -> Vec<(&'static str, &'static str, Option<String>)> {
    let jellyfin_url = cfg
        .map(|c| c.endpoints.jellyfin_url.clone())
        .unwrap_or_else(|| "http://127.0.0.1:8096".to_string());
    let radarr_url = cfg
        .map(|c| c.endpoints.radarr_url.clone())
        .unwrap_or_else(|| "http://127.0.0.1:7878".to_string());
    let sonarr_url = cfg
        .map(|c| c.endpoints.sonarr_url.clone())
        .unwrap_or_else(|| "http://127.0.0.1:8989".to_string());
    let prowlarr_url = cfg
        .map(|c| c.endpoints.prowlarr_url.clone())
        .unwrap_or_else(|| "http://127.0.0.1:9696".to_string());
    let bazarr_url = cfg
        .map(|c| c.endpoints.bazarr_url.clone())
        .unwrap_or_else(|| "http://127.0.0.1:6767".to_string());
    let qbit_url = cfg
        .map(|c| c.endpoints.qbit_url.clone())
        .unwrap_or_else(|| "http://127.0.0.1:8081".to_string());
    let seerr_url = cfg
        .map(|c| c.endpoints.seerr_url.clone())
        .unwrap_or_else(|| "http://127.0.0.1:5055".to_string());

    let mut svcs = vec![
        ("jellyfin", "Jellyfin", Some(jellyfin_url)),
        ("seerr", "Seerr", Some(seerr_url)),
        ("radarr", "Radarr", Some(radarr_url)),
        ("sonarr", "Sonarr", Some(sonarr_url)),
        ("prowlarr", "Prowlarr", Some(prowlarr_url)),
        ("bazarr", "Bazarr", Some(bazarr_url)),
        ("qbittorrent", "qBittorrent", Some(qbit_url)),
        ("recyclarr", "Recyclarr", None),
    ];

    if let Some(c) = cfg {
        if c.vpn.enabled {
            svcs.push(("gluetun", "Gluetun (VPN)", None));
            svcs.push(("deunhealth", "Deunhealth", None));
        }
        if c.features.byparr_enabled {
            svcs.push(("byparr", "Byparr", None));
        }
        if c.features.usenet_enabled {
            svcs.push(("sabnzbd", "SABnzbd", Some(c.endpoints.sabnzbd_url.clone())));
        }
    }

    svcs
}

pub fn build_stack_status(
    cfg: Option<&Config>,
    docker_available: bool,
    rows: &[ContainerPsRow],
) -> StackStatusResponse {
    let defs: Vec<ServiceCatalogDef> = expected_services(cfg)
        .into_iter()
        .map(|(id, name, ui_url)| ServiceCatalogDef { id, name, ui_url })
        .collect();

    let by_service: HashMap<&str, &ContainerPsRow> =
        rows.iter().map(|r| (r.service.as_str(), r)).collect();

    let mut services = Vec::with_capacity(defs.len());
    let mut ready_count = 0usize;

    for def in defs {
        let row = by_service.get(def.id).copied();
        let (state, health, ready, detail) = match row {
            Some(r) => {
                let is_ready = match r.health.as_deref() {
                    Some("healthy") => true,
                    Some("unhealthy") | Some("starting") => false,
                    _ => r.state == "running",
                };
                let normalized_state = match r.health.as_deref() {
                    Some("healthy") => "healthy".to_string(),
                    Some("unhealthy") => "unhealthy".to_string(),
                    Some("starting") => "starting".to_string(),
                    _ => r.state.clone(),
                };
                let detail = if is_ready {
                    None
                } else if normalized_state == "starting" {
                    Some("Starting up…".to_string())
                } else if r.state == "exited" || r.state == "created" {
                    Some("Stopped".to_string())
                } else {
                    Some(format!("Status: {}", r.state))
                };
                (normalized_state, r.health.clone(), is_ready, detail)
            }
            None => (
                "stopped".to_string(),
                None,
                false,
                Some("Not started".to_string()),
            ),
        };
        if ready {
            ready_count += 1;
        }
        services.push(ServiceStatus {
            id: def.id.to_string(),
            name: def.name.to_string(),
            state,
            health,
            ready,
            ui_url: def.ui_url,
            detail,
        });
    }

    let total_count = services.len();
    StackStatusResponse {
        installed: cfg.map(|c| c.installed).unwrap_or(false),
        docker_available,
        ready_count,
        total_count,
        services,
        health_issues: Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_compose_ps_and_computes_readiness() {
        let raw = "jellyfin\trunning\thealthy\nradarr\trunning\tstarting\nrecyclarr\trunning\t\n";
        let rows = parse_ps_rows(raw);
        assert_eq!(rows.len(), 3);
        let status = build_stack_status(None, true, &rows);
        assert_eq!(status.ready_count, 2); // jellyfin healthy + recyclarr running (no healthcheck)
        let radarr = status.services.iter().find(|s| s.id == "radarr").unwrap();
        assert!(!radarr.ready);
        assert_eq!(radarr.state, "starting");
    }
}
