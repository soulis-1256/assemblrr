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
        let output = Command::new("docker")
            .args(args)
            .output()
            .await
            .map_err(|e| CoreError::Docker(format!("failed to spawn docker: {e}")))?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
            let stdout = String::from_utf8_lossy(&output.stdout).trim().to_string();
            let detail = if !stderr.is_empty() { stderr } else { stdout };
            return Err(CoreError::Docker(format!(
                "docker {} failed: {}",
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
        Command::new("docker")
            .arg("info")
            .output()
            .await
            .map(|o| o.status.success())
            .unwrap_or(false)
    }

    async fn compose_available(&self) -> bool {
        Command::new("docker")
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
        let output = Command::new("docker")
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
        let output = Command::new("docker")
            .args(["logs", "--tail", &tail.to_string(), container_name])
            .output()
            .await
            .map_err(|e| CoreError::Docker(format!("docker logs failed: {e}")))?;
        let mut combined = String::from_utf8_lossy(&output.stdout).to_string();
        combined.push_str(&String::from_utf8_lossy(&output.stderr));
        Ok(combined)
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

struct ServiceCatalogDef {
    id: &'static str,
    name: &'static str,
    ui_url: Option<&'static str>,
}

pub fn expected_services(cfg: Option<&Config>) -> Vec<(&'static str, &'static str, Option<&'static str>)> {
    let mut svcs = vec![
        ("jellyfin", "Jellyfin", Some("http://127.0.0.1:8096")),
        ("radarr", "Radarr", Some("http://127.0.0.1:7878")),
        ("sonarr", "Sonarr", Some("http://127.0.0.1:8989")),
        ("prowlarr", "Prowlarr", Some("http://127.0.0.1:9696")),
        ("bazarr", "Bazarr", Some("http://127.0.0.1:6767")),
        ("qbittorrent", "qBittorrent", Some("http://127.0.0.1:8081")),
        ("recyclarr", "Recyclarr", None),
    ];

    if let Some(c) = cfg {
        if c.vpn.enabled {
            svcs.push(("gluetun", "Gluetun (VPN)", None));
            svcs.push(("deunhealth", "Deunhealth", None));
        }
        if c.features.seerr_enabled {
            svcs.push(("seerr", "Seerr", Some("http://127.0.0.1:5055")));
        }
        if c.features.byparr_enabled {
            svcs.push(("byparr", "Byparr", None));
        }
        if c.features.usenet_enabled {
            svcs.push(("sabnzbd", "SABnzbd", Some("http://127.0.0.1:8085")));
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
                    Some("healthcheck pending".to_string())
                } else {
                    Some(format!("container {}", r.state))
                };
                (normalized_state, r.health.clone(), is_ready, detail)
            }
            None => (
                "stopped".to_string(),
                None,
                false,
                Some("not created".to_string()),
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
            ui_url: def.ui_url.map(ToOwned::to_owned),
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
