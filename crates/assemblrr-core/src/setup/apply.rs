use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use assemblrr_protocol::{
    SetupAnswers, SetupSchemaResponse, VerifyStepResponse, WsEvent,
};

use crate::compose::{
    ensure_config_directories, ensure_media_directories, materialize_compose_files,
};
use crate::config::{
    set_dir_mode_0700, write_private_file, AccountConfig, Config, FeaturesConfig,
    MediaConfig, PathsConfig, VpnConfig,
};
use crate::docker::DockerRunner;
use crate::error::{CoreError, CoreResult};
use crate::events::EventBus;
use crate::services::{ReqwestJellyfinClient, ReqwestRadarrClient, ReqwestSonarrClient};
use crate::setup::validator::validate_answers;

pub async fn verify_step(
    step: &str,
    schema: &SetupSchemaResponse,
    answers: &SetupAnswers,
    docker: &dyn DockerRunner,
) -> VerifyStepResponse {
    let errs = validate_answers(schema, answers, Some(step));
    if !errs.is_empty() {
        return VerifyStepResponse {
            step: step.to_string(),
            ok: false,
            message: "Please fix highlighted fields before continuing.".to_string(),
            field_errors: errs,
        };
    }

    match step {
        "storage" => {
            if let Some(media) = answers.get_str("media_dir") {
                let p = Path::new(media);
                let check_dir = if p.exists() {
                    p.to_path_buf()
                } else {
                    p.parent().unwrap_or(Path::new("/")).to_path_buf()
                };
                if !check_dir.exists() {
                    return VerifyStepResponse {
                        step: step.to_string(),
                        ok: false,
                        message: format!(
                            "Parent path '{}' does not exist on host.",
                            check_dir.display()
                        ),
                        field_errors: vec![],
                    };
                }
            }
            VerifyStepResponse {
                step: step.to_string(),
                ok: true,
                message: "Storage paths look valid.".to_string(),
                field_errors: vec![],
            }
        }
        "vpn" => {
            if !answers.get_bool("vpn_enabled").unwrap_or(false) {
                return VerifyStepResponse {
                    step: step.to_string(),
                    ok: true,
                    message: "VPN disabled — direct access selected.".to_string(),
                    field_errors: vec![],
                };
            }
            if !docker.is_available().await {
                return VerifyStepResponse {
                    step: step.to_string(),
                    ok: false,
                    message: "Docker daemon is not running; cannot verify VPN tunnel.".to_string(),
                    field_errors: vec![],
                };
            }
            VerifyStepResponse {
                step: step.to_string(),
                ok: true,
                message: "VPN credentials validated; Gluetun will establish tunnel on apply."
                    .to_string(),
                field_errors: vec![],
            }
        }
        _ => VerifyStepResponse {
            step: step.to_string(),
            ok: true,
            message: format!("Step '{step}' verified."),
            field_errors: vec![],
        },
    }
}

pub fn config_from_answers(
    answers: &SetupAnswers,
    existing: Option<&Config>,
) -> CoreResult<Config> {
    let install_dir = answers
        .get_str("install_dir")
        .filter(|s| !s.trim().is_empty())
        .map(PathBuf::from)
        .or_else(|| existing.map(|c| c.paths.install_dir.clone()))
        .unwrap_or_else(Config::default_install_dir);

    let media_dir = answers
        .get_str("media_dir")
        .filter(|s| !s.trim().is_empty())
        .map(PathBuf::from)
        .or_else(|| existing.map(|c| c.paths.media_dir.clone()))
        .unwrap_or_else(Config::default_media_dir);

    let username = answers
        .get_str("auth_username")
        .filter(|s| !s.trim().is_empty())
        .map(ToOwned::to_owned)
        .or_else(|| existing.map(|c| c.account.username.clone()))
        .unwrap_or_else(|| "admin".to_string());

    let timezone = answers
        .get_str("timezone")
        .filter(|s| !s.trim().is_empty())
        .map(ToOwned::to_owned)
        .or_else(|| existing.map(|c| c.account.timezone.clone()))
        .unwrap_or_else(|| "UTC".to_string());

    let quality_tier = answers
        .get_str("quality_tier")
        .filter(|s| !s.trim().is_empty())
        .map(ToOwned::to_owned)
        .or_else(|| existing.map(|c| c.media.quality_tier.clone()))
        .unwrap_or_else(|| "4k".to_string());

    let gpu_transcoding = answers
        .get_str("gpu_transcoding")
        .filter(|s| !s.trim().is_empty())
        .map(ToOwned::to_owned)
        .or_else(|| existing.map(|c| c.media.gpu_transcoding.clone()))
        .unwrap_or_else(|| "none".to_string());

    let vpn_enabled = answers
        .get_bool("vpn_enabled")
        .or_else(|| existing.map(|c| c.vpn.enabled))
        .unwrap_or(false);

    let vpn_provider = answers
        .get_str("vpn_provider")
        .filter(|s| !s.trim().is_empty())
        .map(ToOwned::to_owned)
        .or_else(|| existing.map(|c| c.vpn.provider.clone()))
        .unwrap_or_else(|| "protonvpn".to_string());

    let vpn_type = answers
        .get_str("vpn_type")
        .filter(|s| !s.trim().is_empty())
        .map(ToOwned::to_owned)
        .or_else(|| existing.map(|c| c.vpn.vpn_type.clone()))
        .unwrap_or_else(|| "wireguard".to_string());

    let wireguard_addresses = answers
        .get_str("wireguard_addresses")
        .map(ToOwned::to_owned)
        .or_else(|| existing.map(|c| c.vpn.wireguard_addresses.clone()))
        .unwrap_or_default();

    let seerr_enabled = answers
        .get_bool("seerr_enabled")
        .or_else(|| existing.map(|c| c.features.seerr_enabled))
        .unwrap_or(false);

    Ok(Config {
        schema_version: 2,
        installed: true,
        paths: PathsConfig {
            install_dir,
            media_dir,
        },
        account: AccountConfig {
            username,
            puid: current_uid(),
            pgid: current_gid(),
            timezone,
        },
        media: MediaConfig {
            quality_tier,
            gpu_transcoding,
            subtitle_language: existing
                .map(|c| c.media.subtitle_language.clone())
                .unwrap_or_else(|| "en".to_string()),
        },
        vpn: VpnConfig {
            enabled: vpn_enabled,
            provider: vpn_provider,
            vpn_type,
            wireguard_addresses,
            port_forwarding: existing.map(|c| c.vpn.port_forwarding).unwrap_or(false),
        },
        features: FeaturesConfig {
            seerr_enabled,
            byparr_enabled: existing.map(|c| c.features.byparr_enabled).unwrap_or(false),
            usenet_enabled: existing.map(|c| c.features.usenet_enabled).unwrap_or(false),
        },
        endpoints: existing.map(|c| c.endpoints.clone()).unwrap_or_default(),
        tmdb: existing.map(|c| c.tmdb.clone()).unwrap_or_default(),
    })
}

pub async fn apply_setup(
    config_path: &Path,
    schema: &SetupSchemaResponse,
    answers: &SetupAnswers,
    existing: Option<&Config>,
    start_stack: bool,
    docker: &dyn DockerRunner,
    events: &EventBus,
) -> CoreResult<Config> {
    let field_errors = validate_answers(schema, answers, None);
    if !field_errors.is_empty() {
        return Err(CoreError::FieldValidation(field_errors));
    }

    events.publish(WsEvent::SetupPhase {
        phase: "config".to_string(),
        message: "Writing typed config.toml and user-only secrets".to_string(),
        progress_percent: 15,
    });

    let mut cfg = config_from_answers(answers, existing)?;
    cfg.installed = false;
    fs::create_dir_all(&cfg.paths.install_dir)?;
    let secrets_dir = cfg.secrets_dir();
    fs::create_dir_all(&secrets_dir)?;
    set_dir_mode_0700(&secrets_dir);

    write_private_file(&secrets_dir.join("auth_username.txt"), &cfg.account.username)?;
    if let Some(pw) = answers.get_str("auth_password").filter(|p| !p.is_empty()) {
        write_private_file(&secrets_dir.join("auth_password.txt"), pw)?;
    }

    if cfg.vpn.enabled {
        let wg_key = answers.get_str("wireguard_private_key").unwrap_or("");
        let ovpn_u = answers.get_str("openvpn_user").unwrap_or("");
        let ovpn_p = answers.get_str("openvpn_password").unwrap_or("");
        write_private_file(&secrets_dir.join("wireguard_private_key.txt"), wg_key)?;
        write_private_file(&secrets_dir.join("openvpn_user.txt"), ovpn_u)?;
        write_private_file(&secrets_dir.join("openvpn_password.txt"), ovpn_p)?;
    }

    ensure_config_directories(&cfg.paths.install_dir)?;
    ensure_media_directories(&cfg.paths.media_dir)?;
    let compose_files = materialize_compose_files(&cfg)?;
    cfg.save(config_path)?;

    let warnings = Vec::new();

    if start_stack {
        events.publish(WsEvent::SetupPhase {
            phase: "containers".to_string(),
            message: "Starting Docker Compose stack (pulling/creating containers)…".to_string(),
            progress_percent: 25,
        });

        for (id, _, _) in crate::docker::expected_services(Some(&cfg)) {
            events.publish(WsEvent::SetupService {
                service: id.to_string(),
                state: "starting".to_string(),
                detail: Some("creating container".to_string()),
            });
        }

        // Start Docker Compose while streaming live per-container health every second
        let up_fut = docker.compose_up(&cfg.paths.install_dir, &compose_files, &[]);
        tokio::pin!(up_fut);
        let mut ticker = tokio::time::interval(Duration::from_secs(1));
        let mut up_done = false;
        let mut up_result: CoreResult<()> = Ok(());

        while !up_done {
            tokio::select! {
                res = &mut up_fut => {
                    up_result = res;
                    up_done = true;
                }
                _ = ticker.tick() => {
                    if let Ok(rows) = docker.compose_ps(&cfg.paths.install_dir, &compose_files).await {
                        let st = crate::docker::build_stack_status(Some(&cfg), true, &rows);
                        let pct = 25 + ((st.ready_count * 35) / st.total_count.max(1)) as u8;
                        events.publish(WsEvent::SetupPhase {
                            phase: "containers".to_string(),
                            message: format!(
                                "Starting containers ({}/{} ready)…",
                                st.ready_count, st.total_count
                            ),
                            progress_percent: pct.min(60),
                        });
                        for svc in &st.services {
                            events.publish(WsEvent::SetupService {
                                service: svc.id.clone(),
                                state: svc.state.clone(),
                                detail: svc.detail.clone(),
                            });
                        }
                    }
                }
            }
        }
        up_result?;

        // Wait briefly for core container healthchecks while reporting live status
        for attempt in 1..=20 {
            if let Ok(rows) = docker.compose_ps(&cfg.paths.install_dir, &compose_files).await {
                let st = crate::docker::build_stack_status(Some(&cfg), true, &rows);
                for svc in &st.services {
                    events.publish(WsEvent::SetupService {
                        service: svc.id.clone(),
                        state: svc.state.clone(),
                        detail: svc.detail.clone(),
                    });
                }
                let jf_ready = st.services.iter().any(|s| s.id == "jellyfin" && s.ready);
                let pct = 55 + ((st.ready_count * 15) / st.total_count.max(1)) as u8;
                events.publish(WsEvent::SetupPhase {
                    phase: "containers".to_string(),
                    message: format!(
                        "Containers booting ({}/{} ready)…",
                        st.ready_count, st.total_count
                    ),
                    progress_percent: pct.min(72),
                });
                if jf_ready && attempt >= 2 {
                    break;
                }
            }
            tokio::time::sleep(Duration::from_secs(1)).await;
        }

        events.publish(WsEvent::SetupPhase {
            phase: "wiring".to_string(),
            message: "Configuring Jellyfin admin account, libraries, and API key…".to_string(),
            progress_percent: 78,
        });
        events.publish(WsEvent::SetupService {
            service: "jellyfin".to_string(),
            state: "configuring".to_string(),
            detail: Some("completing startup wizard & libraries".to_string()),
        });

        if let Some(pw) = answers
            .get_str("auth_password")
            .filter(|p| !p.is_empty())
            .map(ToOwned::to_owned)
            .or_else(|| crate::config::read_trimmed_file(&secrets_dir.join("auth_password.txt")))
        {
            let jf = ReqwestJellyfinClient::new(&cfg.endpoints.jellyfin_url);
            let mut last_err: Option<CoreError> = None;
            let mut wired = false;

            for attempt in 1..=15 {
                match jf.wire_initial_setup(&cfg.account.username, &pw).await {
                    Ok(api_key) => {
                        write_private_file(&secrets_dir.join("jellyfin_api_key.txt"), &api_key)?;
                        events.publish(WsEvent::SetupService {
                            service: "jellyfin".to_string(),
                            state: "ready".to_string(),
                            detail: Some("Account, Movies/TV libraries & API key ready".to_string()),
                        });
                        events.publish(WsEvent::SetupPhase {
                            phase: "wiring".to_string(),
                            message: "Jellyfin configured cleanly".to_string(),
                            progress_percent: 92,
                        });
                        wired = true;
                        break;
                    }
                    Err(CoreError::Unauthorized(msg)) => {
                        // Fail fast on wrong password against an already-initialized Jellyfin DB
                        events.publish(WsEvent::SetupService {
                            service: "jellyfin".to_string(),
                            state: "error".to_string(),
                            detail: Some(msg.clone()),
                        });
                        return Err(CoreError::Unauthorized(format!(
                            "Jellyfin already completed setup with different credentials ({msg}). Enter your existing Jellyfin password or reset {}/config/jellyfin.",
                            cfg.paths.install_dir.display()
                        )));
                    }
                    Err(err) => {
                        let detail = format!("waiting for Jellyfin ({attempt}/15): {err}");
                        events.publish(WsEvent::SetupService {
                            service: "jellyfin".to_string(),
                            state: "starting".to_string(),
                            detail: Some(detail),
                        });
                        last_err = Some(err);
                        tokio::time::sleep(Duration::from_secs(2)).await;
                    }
                }
            }
            if !wired {
                let err_msg = last_err
                    .map(|e| e.to_string())
                    .unwrap_or_else(|| "timed out".to_string());
                events.publish(WsEvent::SetupService {
                    service: "jellyfin".to_string(),
                    state: "error".to_string(),
                    detail: Some(err_msg.clone()),
                });
                return Err(CoreError::Upstream {
                    service: "jellyfin".to_string(),
                    message: format!("Jellyfin setup failed: {err_msg}"),
                });
            }
        }

        // Wire Radarr & Sonarr root folders so Requests work immediately on a fresh install
        if let Some(radarr_key) = cfg.read_arr_api_key("radarr") {
            events.publish(WsEvent::SetupService {
                service: "radarr".to_string(),
                state: "configuring".to_string(),
                detail: Some("adding /data/media/movies root folder".to_string()),
            });
            let radarr = ReqwestRadarrClient::new(&cfg.endpoints.radarr_url, Some(radarr_key));
            if radarr.ensure_root_folder("/data/media/movies").await.is_ok() {
                events.publish(WsEvent::SetupService {
                    service: "radarr".to_string(),
                    state: "ready".to_string(),
                    detail: Some("/data/media/movies configured".to_string()),
                });
            }
        }

        if let Some(sonarr_key) = cfg.read_arr_api_key("sonarr") {
            events.publish(WsEvent::SetupService {
                service: "sonarr".to_string(),
                state: "configuring".to_string(),
                detail: Some("adding /data/media/tv root folder".to_string()),
            });
            let sonarr = ReqwestSonarrClient::new(&cfg.endpoints.sonarr_url, Some(sonarr_key));
            if sonarr.ensure_root_folder("/data/media/tv").await.is_ok() {
                events.publish(WsEvent::SetupService {
                    service: "sonarr".to_string(),
                    state: "ready".to_string(),
                    detail: Some("/data/media/tv configured".to_string()),
                });
            }
        }
    }

    cfg.installed = true;
    cfg.save(config_path)?;

    events.publish(WsEvent::SetupPhase {
        phase: "complete".to_string(),
        message: "Setup complete".to_string(),
        progress_percent: 100,
    });
    events.publish(WsEvent::SetupDone {
        installed: true,
        warnings,
    });

    Ok(cfg)
}

fn current_uid() -> u32 {
    #[cfg(unix)]
    {
        // Avoid libc dependency by reading /proc/self/status when available
        if let Ok(status) = fs::read_to_string("/proc/self/status") {
            for line in status.lines() {
                if let Some(rest) = line.strip_prefix("Uid:") {
                    if let Some(uid) = rest.split_whitespace().next().and_then(|s| s.parse().ok()) {
                        return uid;
                    }
                }
            }
        }
    }
    1000
}

fn current_gid() -> u32 {
    #[cfg(unix)]
    {
        if let Ok(status) = fs::read_to_string("/proc/self/status") {
            for line in status.lines() {
                if let Some(rest) = line.strip_prefix("Gid:") {
                    if let Some(gid) = rest.split_whitespace().next().and_then(|s| s.parse().ok()) {
                        return gid;
                    }
                }
            }
        }
    }
    1000
}
