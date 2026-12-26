use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use assemblrr_protocol::{SetupAnswers, SetupSchemaResponse, VerifyStepResponse, WsEvent};

use super::PendingApply;
use crate::compose::{
    ensure_config_directories, ensure_media_directories, materialize_compose_files,
};
use crate::config::{
    read_trimmed_file, set_dir_mode_0700, write_private_file, AccountConfig, Config,
    FeaturesConfig, MediaConfig, PathsConfig, UsenetConfig, VpnConfig,
};
use crate::docker::DockerRunner;
use crate::error::{CoreError, CoreResult};
use crate::events::EventBus;
use crate::services::{
    quality_profile_target, read_bazarr_api_key, read_sabnzbd_api_key, resolve_seerr_profile,
    sync_recyclarr, write_qbit_preconf, write_sabnzbd_preconf, RadarrClient, ReqwestBazarrClient,
    ReqwestJellyfinClient, ReqwestProwlarrClient, ReqwestQbitClient, ReqwestRadarrClient,
    ReqwestSabnzbdClient, ReqwestSeerrClient, ReqwestSonarrClient, SonarrClient,
    UsenetServerParams,
};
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

    let quality_source = answers
        .get_str("quality_source")
        .filter(|s| !s.trim().is_empty())
        .map(ToOwned::to_owned)
        .or_else(|| existing.map(|c| c.media.quality_source.clone()))
        .unwrap_or_else(|| "bluray".to_string());

    let gpu_transcoding = answers
        .get_str("gpu_transcoding")
        .filter(|s| !s.trim().is_empty())
        .map(ToOwned::to_owned)
        .or_else(|| existing.map(|c| c.media.gpu_transcoding.clone()))
        .unwrap_or_else(|| "none".to_string());

    let subtitle_languages = answers
        .get_str_list("subtitle_languages")
        .filter(|v| !v.is_empty())
        .or_else(|| {
            existing
                .map(|c| c.media.subtitle_languages.clone())
                .filter(|v| !v.is_empty())
        })
        .unwrap_or_else(|| vec!["en".to_string()]);
    let subtitle_language = subtitle_languages
        .first()
        .cloned()
        .unwrap_or_else(|| "en".to_string());

    let subtitle_providers = answers
        .get_str_list("subtitle_providers")
        .or_else(|| existing.map(|c| c.media.subtitle_providers.clone()))
        .unwrap_or_default();

    let selected_indexers = answers
        .get_str_list("selected_indexers")
        .or_else(|| existing.map(|c| c.media.selected_indexers.clone()))
        .unwrap_or_default();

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

    let vpn_port_forwarding = answers
        .get_bool("vpn_port_forwarding")
        .or_else(|| existing.map(|c| c.vpn.port_forwarding))
        .unwrap_or(false);

    let byparr_enabled = answers
        .get_bool("byparr_enabled")
        .or_else(|| existing.map(|c| c.features.byparr_enabled))
        .unwrap_or(true);

    let usenet_enabled = answers
        .get_bool("usenet_enabled")
        .or_else(|| existing.map(|c| c.features.usenet_enabled))
        .unwrap_or(false);

    let seerr_enabled = answers
        .get_bool("seerr_enabled")
        .or_else(|| existing.map(|c| c.features.seerr_enabled))
        .unwrap_or(false);

    let usenet_host = answers
        .get_str("usenet_host")
        .map(|s| s.trim().to_string())
        .or_else(|| existing.map(|c| c.usenet.host.clone()))
        .unwrap_or_default();
    let usenet_port = answers
        .get_str("usenet_port")
        .and_then(|s| s.trim().parse::<u16>().ok())
        .filter(|&p| p > 0)
        .or_else(|| existing.map(|c| c.usenet.port))
        .unwrap_or(563);
    let usenet_ssl = answers
        .get_bool("usenet_ssl")
        .or_else(|| existing.map(|c| c.usenet.ssl))
        .unwrap_or(true);
    let usenet_connections = answers
        .get_str("usenet_connections")
        .and_then(|s| s.trim().parse::<u16>().ok())
        .filter(|&c| c > 0)
        .or_else(|| existing.map(|c| c.usenet.connections))
        .unwrap_or(8);

    Ok(Config {
        schema_version: 2,
        installed: true,
        paths: PathsConfig {
            install_dir,
            media_dir,
        },
        account: AccountConfig {
            username,
            puid: existing.map(|c| c.account.puid).unwrap_or_else(current_uid),
            pgid: existing.map(|c| c.account.pgid).unwrap_or_else(current_gid),
            timezone,
        },
        media: MediaConfig {
            quality_tier,
            quality_source,
            gpu_transcoding,
            subtitle_language,
            subtitle_languages,
            subtitle_providers,
            selected_indexers,
        },
        vpn: VpnConfig {
            enabled: vpn_enabled,
            provider: vpn_provider,
            vpn_type,
            wireguard_addresses,
            port_forwarding: vpn_port_forwarding,
        },
        features: FeaturesConfig {
            seerr_enabled,
            byparr_enabled,
            usenet_enabled,
        },
        usenet: UsenetConfig {
            host: usenet_host,
            port: usenet_port,
            ssl: usenet_ssl,
            connections: usenet_connections,
        },
        endpoints: existing.map(|c| c.endpoints.clone()).unwrap_or_default(),
        tmdb: existing.map(|c| c.tmdb.clone()).unwrap_or_default(),
    })
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SecretChanges {
    pub password_changed: bool,
    pub vpn_secret_changed: bool,
    pub usenet_secret_changed: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ApplyPlan {
    pub full_bootstrap: bool,
    pub vpn_changed: bool,
    pub run_vpn_gate: bool,
    pub compose_up_all: bool,
    pub recreate_services: Vec<String>,
    pub wire_qbit: bool,
    pub wire_radarr: bool,
    pub wire_sonarr: bool,
    pub wire_prowlarr: bool,
    pub wire_jellyfin: bool,
    pub wire_bazarr: bool,
    pub sync_recyclarr: bool,
    #[serde(default)]
    pub wire_sabnzbd: bool,
    #[serde(default)]
    pub unwire_sabnzbd: bool,
    #[serde(default)]
    pub wire_seerr: bool,
}

impl ApplyPlan {
    pub fn needs_radarr_client(&self) -> bool {
        self.wire_radarr
            || self.wire_prowlarr
            || self.wire_bazarr
            || self.sync_recyclarr
            || self.wire_sabnzbd
            || self.unwire_sabnzbd
            || self.wire_seerr
    }

    pub fn needs_sonarr_client(&self) -> bool {
        self.wire_sonarr
            || self.wire_prowlarr
            || self.wire_bazarr
            || self.sync_recyclarr
            || self.wire_sabnzbd
            || self.unwire_sabnzbd
            || self.wire_seerr
    }
}

/// Computes the minimal set of setup phases required to converge from `existing`
/// to `next`. First-time installs (`existing` absent or `!installed`) always run
/// the full bootstrap pipeline; Day-1+ settings edits only touch affected services.
pub fn compute_apply_plan(
    existing: Option<&Config>,
    next: &Config,
    secrets: &SecretChanges,
) -> ApplyPlan {
    let Some(prev) = existing.filter(|c| c.installed) else {
        return ApplyPlan {
            full_bootstrap: true,
            vpn_changed: next.vpn.enabled,
            run_vpn_gate: next.vpn.enabled,
            compose_up_all: true,
            recreate_services: Vec::new(),
            wire_qbit: true,
            wire_radarr: true,
            wire_sonarr: true,
            wire_prowlarr: true,
            wire_jellyfin: true,
            wire_bazarr: true,
            sync_recyclarr: true,
            wire_sabnzbd: next.features.usenet_enabled,
            unwire_sabnzbd: false,
            wire_seerr: next.features.seerr_enabled,
        };
    };

    let paths_changed = prev.paths != next.paths;
    let timezone_changed = prev.account.timezone != next.account.timezone;
    let account_changed =
        prev.account.username != next.account.username || secrets.password_changed;
    let vpn_changed = prev.vpn != next.vpn || secrets.vpn_secret_changed;
    let gpu_changed = prev.media.gpu_transcoding != next.media.gpu_transcoding;
    let quality_changed = prev.media.quality_tier != next.media.quality_tier
        || prev.media.quality_source != next.media.quality_source;
    let subtitles_changed = prev.media.subtitle_languages != next.media.subtitle_languages
        || prev.media.subtitle_language != next.media.subtitle_language
        || prev.media.subtitle_providers != next.media.subtitle_providers;
    let indexers_changed = prev.media.selected_indexers != next.media.selected_indexers;
    let features_changed = prev.features != next.features;
    let usenet_toggled = prev.features.usenet_enabled != next.features.usenet_enabled;
    let usenet_changed = usenet_toggled || prev.usenet != next.usenet || secrets.usenet_secret_changed;
    let seerr_toggled = prev.features.seerr_enabled != next.features.seerr_enabled;
    let bazarr_port_changed = prev.endpoints.bazarr_url != next.endpoints.bazarr_url;

    let compose_up_all =
        paths_changed || timezone_changed || vpn_changed || features_changed || bazarr_port_changed;

    let recreate_services = if !compose_up_all && gpu_changed {
        vec!["jellyfin".to_string()]
    } else {
        Vec::new()
    };

    ApplyPlan {
        full_bootstrap: false,
        vpn_changed,
        run_vpn_gate: next.vpn.enabled && (vpn_changed || compose_up_all),
        compose_up_all,
        recreate_services,
        wire_qbit: account_changed || vpn_changed || paths_changed,
        wire_radarr: account_changed || vpn_changed || paths_changed,
        wire_sonarr: account_changed || vpn_changed || paths_changed,
        wire_prowlarr: account_changed || vpn_changed || features_changed || indexers_changed,
        wire_jellyfin: account_changed || gpu_changed || subtitles_changed || paths_changed,
        wire_bazarr: account_changed || subtitles_changed || paths_changed || bazarr_port_changed,
        sync_recyclarr: quality_changed || paths_changed,
        wire_sabnzbd: next.features.usenet_enabled
            && (account_changed || paths_changed || usenet_changed),
        unwire_sabnzbd: prev.features.usenet_enabled && !next.features.usenet_enabled,
        wire_seerr: next.features.seerr_enabled
            && (account_changed || quality_changed || paths_changed || seerr_toggled),
    }
}

fn secret_value_changed(incoming: Option<&str>, previous: Option<&str>) -> bool {
    match incoming.map(str::trim).filter(|s| !s.is_empty()) {
        Some(val) => previous != Some(val),
        None => false,
    }
}

fn write_secret_preserving_existing(path: &Path, incoming: Option<&str>) -> CoreResult<()> {
    match incoming.map(str::trim).filter(|s| !s.is_empty()) {
        Some(val) => write_private_file(path, val),
        None => {
            if !path.exists() {
                write_private_file(path, "")?;
            }
            Ok(())
        }
    }
}

async fn wait_arr_api_key(cfg: &Config, service: &str) -> Option<String> {
    for _ in 0..20 {
        if let Some(k) = cfg.read_arr_api_key(service) {
            return Some(k);
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
    None
}

async fn wait_bazarr_api_key(install_dir: &Path) -> Option<String> {
    for _ in 0..20 {
        if let Some(k) = read_bazarr_api_key(install_dir) {
            return Some(k);
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
    None
}

async fn wait_sabnzbd_api_key(install_dir: &Path) -> Option<String> {
    for _ in 0..30 {
        if let Some(k) = read_sabnzbd_api_key(install_dir) {
            return Some(k);
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
    None
}

/// Keep local Compose inputs retryable when startup or the VPN gate fails.
/// Once service wiring begins, external services may already use new credentials.
#[derive(Default)]
struct PendingInputs(Vec<(PathBuf, Option<String>)>);

impl PendingInputs {
    fn capture(&mut self, path: PathBuf) -> CoreResult<()> {
        let previous = match fs::read_to_string(&path) {
            Ok(value) => Some(value),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => None,
            Err(err) => return Err(err.into()),
        };
        self.0.push((path, previous));
        Ok(())
    }

    fn commit(&mut self) {
        self.0.clear();
    }
}

impl Drop for PendingInputs {
    fn drop(&mut self) {
        for (path, previous) in &self.0 {
            let result = match previous {
                Some(value) if fs::read_to_string(path).as_ref().ok() == Some(value) => continue,
                Some(value) => write_private_file(path, value),
                None if path.exists() => fs::remove_file(path).map_err(CoreError::from),
                None => continue,
            };
            if let Err(err) = result {
                tracing::error!(?path, %err, "Failed to restore setup input");
            }
        }
    }
}

pub async fn apply_setup(
    config_path: &Path,
    schema: &SetupSchemaResponse,
    answers: &SetupAnswers,
    existing: Option<&Config>,
    start_stack: bool,
    docker: &dyn DockerRunner,
    events: &EventBus,
) -> CoreResult<(Config, Vec<String>)> {
    let job = begin_setup(config_path, schema, answers, existing, start_stack, None)?;
    run_setup(config_path, job, start_stack, docker, events).await
}

/// Validate and durably record the target before the daemon acknowledges an apply.
pub fn begin_setup(
    config_path: &Path,
    schema: &SetupSchemaResponse,
    answers: &SetupAnswers,
    existing: Option<&Config>,
    start_stack: bool,
    replace_id: Option<&str>,
) -> CoreResult<PendingApply> {
    let previous = PendingApply::load(config_path)?;
    if previous.as_ref().map(PendingApply::id) != replace_id || (!start_stack && previous.is_some())
    {
        return Err(CoreError::Conflict(
            "Review pending changes before replacing them.".into(),
        ));
    }
    let field_errors = validate_answers(schema, answers, None);
    if !field_errors.is_empty() {
        return Err(CoreError::FieldValidation(field_errors));
    }

    let mut cfg = config_from_answers(answers, existing)?;
    // Preserve previous installed status during reconfigure so a failed mid-flight apply
    // never downgrades an already-installed stack back to uninstalled.
    cfg.installed = existing.map(|c| c.installed).unwrap_or(false);
    fs::create_dir_all(&cfg.paths.install_dir)?;
    let secrets_dir = cfg.secrets_dir();
    fs::create_dir_all(&secrets_dir)?;
    set_dir_mode_0700(&secrets_dir);

    // Compute the plan before changing any credential files.
    let prev_username = read_trimmed_file(&secrets_dir.join("auth_username.txt")).or_else(|| {
        existing
            .filter(|c| c.paths.install_dir == cfg.paths.install_dir)
            .map(|c| c.account.username.clone())
    });
    let prev_password = read_trimmed_file(&secrets_dir.join("auth_password.txt"));
    let prev_wg_key = read_trimmed_file(&secrets_dir.join("wireguard_private_key.txt"));
    let prev_ovpn_user = read_trimmed_file(&secrets_dir.join("openvpn_user.txt"));
    let prev_ovpn_pass = read_trimmed_file(&secrets_dir.join("openvpn_password.txt"));
    let prev_usenet_user = read_trimmed_file(&secrets_dir.join("usenet_user.txt"));
    let prev_usenet_pass = read_trimmed_file(&secrets_dir.join("usenet_password.txt"));
    let secret_changes = SecretChanges {
        password_changed: secret_value_changed(
            answers.get_str("auth_password"),
            prev_password.as_deref(),
        ),
        vpn_secret_changed: cfg.vpn.enabled
            && (secret_value_changed(
                answers.get_str("wireguard_private_key"),
                prev_wg_key.as_deref(),
            ) || secret_value_changed(
                answers.get_str("openvpn_user"),
                prev_ovpn_user.as_deref(),
            ) || secret_value_changed(
                answers.get_str("openvpn_password"),
                prev_ovpn_pass.as_deref(),
            )),
        usenet_secret_changed: cfg.features.usenet_enabled
            && (secret_value_changed(answers.get_str("usenet_user"), prev_usenet_user.as_deref())
                || secret_value_changed(
                    answers.get_str("usenet_password"),
                    prev_usenet_pass.as_deref(),
                )),
    };

    let prior = if secret_changes.password_changed
        || prev_username
            .as_ref()
            .is_some_and(|u| u != &cfg.account.username)
    {
        prev_username.zip(prev_password)
    } else {
        None
    };
    // A first install can have live, configured services before it is marked
    // installed. Diff an edited target against that checkpoint too.
    let baseline = previous
        .as_ref()
        .and_then(PendingApply::prepared_target)
        .cloned()
        .map(|mut c| {
            c.installed = true;
            c
        });
    let plan = compute_apply_plan(baseline.as_ref().or(existing), &cfg, &secret_changes);
    let job = PendingApply::new(cfg, plan, answers, prior, previous);
    if start_stack {
        // Persist intent before the first secret or Compose input changes.
        job.save(config_path)?;
    }
    Ok(job)
}

async fn prepare_stack(
    config_path: &Path,
    job: &mut PendingApply,
    start_stack: bool,
    docker: &dyn DockerRunner,
    events: &EventBus,
) -> CoreResult<()> {
    let mut cfg = job.target.clone();
    let mut plan = job.plan.clone();
    let answers = &job.inputs;
    let secrets_dir = cfg.secrets_dir();
    let mut pending = PendingInputs::default();
    if cfg.installed {
        pending.capture(cfg.paths.install_dir.join(".env"))?;
        pending.capture(secrets_dir.join("auth_username.txt"))?;
        pending.capture(secrets_dir.join("auth_password.txt"))?;
        if cfg.vpn.enabled {
            for name in [
                "wireguard_private_key.txt",
                "openvpn_user.txt",
                "openvpn_password.txt",
            ] {
                pending.capture(secrets_dir.join(name))?;
            }
        }
        if cfg.features.usenet_enabled {
            for name in ["usenet_user.txt", "usenet_password.txt"] {
                pending.capture(secrets_dir.join(name))?;
            }
        }
    }

    write_private_file(
        &secrets_dir.join("auth_username.txt"),
        &cfg.account.username,
    )?;
    write_secret_preserving_existing(
        &secrets_dir.join("auth_password.txt"),
        answers.get_str("auth_password"),
    )?;

    if cfg.vpn.enabled {
        write_secret_preserving_existing(
            &secrets_dir.join("wireguard_private_key.txt"),
            answers.get_str("wireguard_private_key"),
        )?;
        write_secret_preserving_existing(
            &secrets_dir.join("openvpn_user.txt"),
            answers.get_str("openvpn_user"),
        )?;
        write_secret_preserving_existing(
            &secrets_dir.join("openvpn_password.txt"),
            answers.get_str("openvpn_password"),
        )?;
    }
    if cfg.features.usenet_enabled {
        write_secret_preserving_existing(
            &secrets_dir.join("usenet_user.txt"),
            answers.get_str("usenet_user"),
        )?;
        write_secret_preserving_existing(
            &secrets_dir.join("usenet_password.txt"),
            answers.get_str("usenet_password"),
        )?;
    }

    let effective_password = read_trimmed_file(&secrets_dir.join("auth_password.txt"))
        .ok_or_else(|| CoreError::Validation("Missing account password".into()))?;

    ensure_config_directories(&cfg.paths.install_dir)?;
    ensure_media_directories(&cfg.paths.media_dir)?;

    // If Bazarr's configured host port (default 6767) is already bound by a non-Bazarr
    // host process (e.g., Paseo on :6767), automatically pick a free fallback port so
    // `docker compose up` does not fail on host port collision.
    if start_stack && plan.compose_up_all {
        let current_port = cfg.bazarr_host_port();
        let bazarr_running = docker
            .inspect_health("bazarr")
            .await
            .is_some_and(|s| s == "healthy" || s == "starting" || s == "running");
        if !bazarr_running && std::net::TcpListener::bind(("0.0.0.0", current_port)).is_err() {
            if let Some(free_port) = (current_port.saturating_add(1)
                ..=current_port.saturating_add(20))
                .find(|&p| std::net::TcpListener::bind(("0.0.0.0", p)).is_ok())
            {
                cfg.endpoints.bazarr_url = format!("http://127.0.0.1:{free_port}");
                plan.wire_bazarr = true;
                events.publish(WsEvent::SetupService {
                    service: "bazarr".to_string(),
                    state: "warning".to_string(),
                    detail: Some(format!(
                        "Host port {current_port} already in use — binding Bazarr on :{free_port}"
                    )),
                });
            }
        }
    }

    if start_stack {
        job.target = cfg.clone();
        job.plan = plan.clone();
        job.save(config_path)?;
    }
    if plan.full_bootstrap || plan.wire_qbit {
        write_qbit_preconf(
            &cfg.paths.install_dir,
            &cfg.account.username,
            &effective_password,
            cfg.vpn.enabled,
        )?;
    }
    if cfg.features.usenet_enabled && (plan.full_bootstrap || plan.wire_sabnzbd) {
        write_sabnzbd_preconf(
            &cfg.paths.install_dir,
            &cfg.account.username,
            &effective_password,
        )?;
    }

    let compose_files = materialize_compose_files(&cfg)?;
    // First installs can resume from a partial config. Settings edits must
    // keep the last successful config as the baseline for retries.
    if plan.full_bootstrap {
        cfg.save(config_path)?;
    }

    if start_stack {
        // Early VPN gate (parity with assemblrr v1): when VPN is enabled and either
        // bootstrapping or VPN settings changed (or Gluetun isn't already healthy),
        // start ONLY Gluetun first and verify handshake before starting other services.
        let need_vpn_gate = if plan.run_vpn_gate && cfg.vpn.enabled {
            if plan.full_bootstrap || plan.vpn_changed {
                true
            } else {
                docker.inspect_health("gluetun").await.as_deref() != Some("healthy")
            }
        } else {
            false
        };

        if need_vpn_gate {
            events.publish(WsEvent::SetupPhase {
                phase: "vpn_gate".to_string(),
                message: "Starting Gluetun VPN tunnel and verifying handshake…".to_string(),
                progress_percent: 15,
            });
            events.publish(WsEvent::SetupService {
                service: "gluetun".to_string(),
                state: "starting".to_string(),
                detail: Some("verifying VPN tunnel before starting stack".to_string()),
            });

            docker
                .compose_up(
                    &cfg.paths.install_dir,
                    &compose_files,
                    &["gluetun".to_string()],
                )
                .await?;

            let mut gluetun_healthy = false;
            for attempt in 1..=60 {
                match docker.inspect_health("gluetun").await.as_deref() {
                    Some("healthy") => {
                        gluetun_healthy = true;
                        break;
                    }
                    Some("exited") | Some("dead") => {
                        let logs = docker
                            .container_logs("gluetun", 40)
                            .await
                            .unwrap_or_default();
                        return Err(CoreError::Docker(format!(
                            "Gluetun VPN container exited before becoming healthy — aborting setup.\n{logs}"
                        )));
                    }
                    other => {
                        events.publish(WsEvent::SetupPhase {
                            phase: "vpn_gate".to_string(),
                            message: format!(
                                "Waiting for Gluetun VPN tunnel ({attempt}s, state: {})…",
                                other.unwrap_or("starting")
                            ),
                            progress_percent: (15 + (attempt.min(10) as u8 / 2)),
                        });
                    }
                }
                tokio::time::sleep(Duration::from_secs(1)).await;
            }

            if !gluetun_healthy {
                let logs = docker
                    .container_logs("gluetun", 40)
                    .await
                    .unwrap_or_default();
                return Err(CoreError::Docker(format!(
                    "Gluetun VPN failed to become healthy within 60s — aborting setup so no services start without VPN.\n{logs}"
                )));
            }

            events.publish(WsEvent::SetupService {
                service: "gluetun".to_string(),
                state: "healthy".to_string(),
                detail: Some("VPN tunnel verified".to_string()),
            });
        }

        if plan.compose_up_all {
            events.publish(WsEvent::SetupPhase {
                phase: "containers".to_string(),
                message: "Starting Docker Compose stack (pulling/creating containers)…".to_string(),
                progress_percent: 22,
            });

            for (id, _, _) in crate::docker::expected_services(Some(&cfg)) {
                events.publish(WsEvent::SetupService {
                    service: id.to_string(),
                    state: "starting".to_string(),
                    detail: Some("creating container".to_string()),
                });
            }

            // Start Docker Compose while streaming live per-container status every second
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
                            let pct = 18 + ((st.ready_count * 32) / st.total_count.max(1)) as u8;
                            events.publish(WsEvent::SetupPhase {
                                phase: "containers".to_string(),
                                message: format!(
                                    "Starting containers ({}/{} ready)…",
                                    st.ready_count, st.total_count
                                ),
                                progress_percent: pct.min(50),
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

            // Wait briefly for core containers to boot
            for attempt in 1..=20 {
                if let Ok(rows) = docker
                    .compose_ps(&cfg.paths.install_dir, &compose_files)
                    .await
                {
                    let st = crate::docker::build_stack_status(Some(&cfg), true, &rows);
                    for svc in &st.services {
                        events.publish(WsEvent::SetupService {
                            service: svc.id.clone(),
                            state: svc.state.clone(),
                            detail: svc.detail.clone(),
                        });
                    }
                    let core_up = ["jellyfin", "radarr", "sonarr", "prowlarr", "qbittorrent"]
                        .iter()
                        .all(|id| st.services.iter().any(|s| s.id == *id && s.ready));
                    let pct = 50 + ((st.ready_count * 10) / st.total_count.max(1)) as u8;
                    events.publish(WsEvent::SetupPhase {
                        phase: "containers".to_string(),
                        message: format!(
                            "Waiting for containers ({}/{} ready)…",
                            st.ready_count, st.total_count
                        ),
                        progress_percent: pct.min(60),
                    });
                    if core_up && attempt >= 2 {
                        break;
                    }
                }
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
        } else if !plan.recreate_services.is_empty() {
            events.publish(WsEvent::SetupPhase {
                phase: "containers".to_string(),
                message: format!(
                    "Recreating updated container(s): {}…",
                    plan.recreate_services.join(", ")
                ),
                progress_percent: 35,
            });
            for svc in &plan.recreate_services {
                events.publish(WsEvent::SetupService {
                    service: svc.clone(),
                    state: "starting".to_string(),
                    detail: Some("applying updated container config".to_string()),
                });
            }
            docker
                .compose_up(
                    &cfg.paths.install_dir,
                    &compose_files,
                    &plan.recreate_services,
                )
                .await?;
            for _ in 0..15 {
                let mut all_ready = true;
                for svc in &plan.recreate_services {
                    let h = docker.inspect_health(svc).await;
                    if !matches!(h.as_deref(), Some("healthy") | Some("running")) {
                        all_ready = false;
                    }
                }
                if all_ready {
                    break;
                }
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
        }

        job.startup_done(config_path)?;
    } else {
        cfg.installed = true;
        cfg.save(config_path)?;
    }
    pending.commit();
    Ok(())
}

pub async fn run_setup(
    config_path: &Path,
    mut job: PendingApply,
    start_stack: bool,
    docker: &dyn DockerRunner,
    events: &EventBus,
) -> CoreResult<(Config, Vec<String>)> {
    events.publish(WsEvent::SetupPhase {
        phase: if job.prepared { "resume" } else { "config" }.into(),
        message: if job.prepared {
            "Resuming unfinished changes…"
        } else {
            "Preparing configuration and services…"
        }
        .into(),
        progress_percent: 10,
    });
    for service in job.status().completed {
        events.publish(WsEvent::SetupService {
            service,
            state: "ready".into(),
            detail: Some("Already applied".into()),
        });
    }
    if !job.prepared {
        prepare_stack(config_path, &mut job, start_stack, docker, events).await?;
    }
    let mut cfg = job.target.clone();
    let plan = job.plan.clone();
    let mut warnings: Vec<String> = Vec::new();
    if start_stack {
        let secrets_dir = cfg.secrets_dir();
        let effective_password = read_trimmed_file(&secrets_dir.join("auth_password.txt"))
            .ok_or_else(|| CoreError::Validation("Missing account password".into()))?;
        let prev_jf_api_key = read_trimmed_file(&secrets_dir.join("jellyfin_api_key.txt"));
        let qbit_host = if cfg.vpn.enabled {
            "gluetun"
        } else {
            "qbittorrent"
        };

        // -----------------------------------------------------------------
        // 1. qBittorrent (auth, tun0 kill-switch bind, movies/tv categories)
        // -----------------------------------------------------------------
        if plan.wire_qbit {
            events.publish(WsEvent::SetupPhase {
                phase: "wiring".to_string(),
                message: "Configuring qBittorrent (VPN interface, save paths, categories)…"
                    .to_string(),
                progress_percent: 63,
            });
            events.publish(WsEvent::SetupService {
                service: "qbittorrent".to_string(),
                state: "configuring".to_string(),
                detail: Some("setting auth, tun0 binding & categories".to_string()),
            });
            let qbit = ReqwestQbitClient::new(&cfg.endpoints.qbit_url);
            match qbit
                .wire_qbit(
                    &cfg.paths.install_dir,
                    &cfg.account.username,
                    &effective_password,
                    job.qbit_login
                        .as_ref()
                        .map(|(u, p)| (u.as_str(), p.as_str())),
                    cfg.vpn.enabled,
                    docker,
                )
                .await
            {
                Ok(()) => {
                    job.done(config_path, "qbittorrent")?;
                    events.publish(WsEvent::SetupService {
                        service: "qbittorrent".to_string(),
                        state: "ready".to_string(),
                        detail: Some(if cfg.vpn.enabled {
                            "bound to tun0, categories ready".to_string()
                        } else {
                            "save paths & categories ready".to_string()
                        }),
                    });
                }
                Err(e) => {
                    warnings.push(format!("qBittorrent wiring warning: {e}"));
                    events.publish(WsEvent::SetupService {
                        service: "qbittorrent".to_string(),
                        state: "warning".to_string(),
                        detail: Some(e.to_string()),
                    });
                }
            }
        }

        // -----------------------------------------------------------------
        // 2. Radarr (root folder, qBit client, hardlinks, naming, auth)
        // -----------------------------------------------------------------
        let radarr_key = if plan.needs_radarr_client() {
            wait_arr_api_key(&cfg, "radarr").await
        } else {
            None
        };
        let radarr_client = radarr_key
            .as_ref()
            .map(|k| ReqwestRadarrClient::new(&cfg.endpoints.radarr_url, Some(k.clone())));
        if plan.wire_radarr {
            events.publish(WsEvent::SetupPhase {
                phase: "wiring".to_string(),
                message: "Wiring Radarr (movies library, qBittorrent, hardlinks, naming)…"
                    .to_string(),
                progress_percent: 69,
            });
            if let Some(radarr) = &radarr_client {
                events.publish(WsEvent::SetupService {
                    service: "radarr".to_string(),
                    state: "configuring".to_string(),
                    detail: Some("wiring qBittorrent, root folder & naming".to_string()),
                });
                let wire_res = match radarr.wait_ready().await {
                    Ok(()) => {
                        radarr
                            .wire_full_service(
                                qbit_host,
                                &cfg.account.username,
                                &effective_password,
                            )
                            .await
                    }
                    Err(e) => Err(e),
                };
                match wire_res {
                    Ok(()) => {
                        job.done(config_path, "radarr")?;
                        events.publish(WsEvent::SetupService {
                            service: "radarr".to_string(),
                            state: "ready".to_string(),
                            detail: Some("qBittorrent, hardlinks & naming configured".to_string()),
                        });
                    }
                    Err(e) => {
                        warnings.push(format!("Radarr wiring warning: {e}"));
                        events.publish(WsEvent::SetupService {
                            service: "radarr".to_string(),
                            state: "warning".to_string(),
                            detail: Some(e.to_string()),
                        });
                    }
                }
            } else {
                warnings.push("Radarr config.xml API key not found yet".to_string());
            }
        }

        // -----------------------------------------------------------------
        // 3. Sonarr (root folder, qBit client, hardlinks, naming, auth)
        // -----------------------------------------------------------------
        let sonarr_key = if plan.needs_sonarr_client() {
            wait_arr_api_key(&cfg, "sonarr").await
        } else {
            None
        };
        let sonarr_client = sonarr_key
            .as_ref()
            .map(|k| ReqwestSonarrClient::new(&cfg.endpoints.sonarr_url, Some(k.clone())));
        if plan.wire_sonarr {
            events.publish(WsEvent::SetupPhase {
                phase: "wiring".to_string(),
                message: "Wiring Sonarr (TV library, qBittorrent, hardlinks, naming)…".to_string(),
                progress_percent: 74,
            });
            if let Some(sonarr) = &sonarr_client {
                events.publish(WsEvent::SetupService {
                    service: "sonarr".to_string(),
                    state: "configuring".to_string(),
                    detail: Some("wiring qBittorrent, root folder & naming".to_string()),
                });
                let wire_res = match sonarr.wait_ready().await {
                    Ok(()) => {
                        sonarr
                            .wire_full_service(
                                qbit_host,
                                &cfg.account.username,
                                &effective_password,
                            )
                            .await
                    }
                    Err(e) => Err(e),
                };
                match wire_res {
                    Ok(()) => {
                        job.done(config_path, "sonarr")?;
                        events.publish(WsEvent::SetupService {
                            service: "sonarr".to_string(),
                            state: "ready".to_string(),
                            detail: Some("qBittorrent, hardlinks & naming configured".to_string()),
                        });
                    }
                    Err(e) => {
                        warnings.push(format!("Sonarr wiring warning: {e}"));
                        events.publish(WsEvent::SetupService {
                            service: "sonarr".to_string(),
                            state: "warning".to_string(),
                            detail: Some(e.to_string()),
                        });
                    }
                }
            } else {
                warnings.push("Sonarr config.xml API key not found yet".to_string());
            }
        }

        // -----------------------------------------------------------------
        // 4. Prowlarr (Radarr/Sonarr apps, Gluetun + Byparr proxies, indexers)
        // -----------------------------------------------------------------
        if plan.wire_prowlarr {
            events.publish(WsEvent::SetupPhase {
                phase: "wiring".to_string(),
                message: "Wiring Prowlarr (Radarr/Sonarr sync, VPN/Byparr proxies & indexers)…"
                    .to_string(),
                progress_percent: 80,
            });
            if let Some(prowlarr_key) = wait_arr_api_key(&cfg, "prowlarr").await {
                events.publish(WsEvent::SetupService {
                    service: "prowlarr".to_string(),
                    state: "configuring".to_string(),
                    detail: Some("syncing Radarr/Sonarr apps & indexers".to_string()),
                });
                let prowlarr =
                    ReqwestProwlarrClient::new(&cfg.endpoints.prowlarr_url, prowlarr_key);
                let mut prowlarr_ok = true;
                if let Err(e) = prowlarr.wait_ready().await {
                    warnings.push(format!("Prowlarr not ready: {e}"));
                    prowlarr_ok = false;
                } else {
                    if radarr_key.is_none() || sonarr_key.is_none() {
                        prowlarr_ok = false;
                        warnings.push("Prowlarr needs Radarr and Sonarr API keys".into());
                    }
                    let _ = prowlarr.set_app_profile_min_seeders(0).await;
                    if let Err(e) = prowlarr
                        .wire_arr_applications(radarr_key.as_deref(), sonarr_key.as_deref())
                        .await
                    {
                        warnings.push(format!("Prowlarr app sync warning: {e}"));
                        prowlarr_ok = false;
                    }
                    if let Err(e) = prowlarr.sync_gluetun_proxy(cfg.vpn.enabled).await {
                        prowlarr_ok = false;
                        warnings.push(format!("Prowlarr Gluetun proxy warning: {e}"));
                    }
                    if let Err(e) = prowlarr
                        .sync_byparr_proxy(cfg.features.byparr_enabled)
                        .await
                    {
                        prowlarr_ok = false;
                        warnings.push(format!("Prowlarr Byparr proxy warning: {e}"));
                    }
                    let mut enabled_idx_count = 0usize;
                    match prowlarr
                        .sync_selected_indexers(
                            &cfg.media.selected_indexers,
                            cfg.features.byparr_enabled,
                            false,
                        )
                        .await
                    {
                        Ok(res) => {
                            enabled_idx_count = res.enabled_count;
                            prowlarr_ok &= res.warnings.is_empty();
                            warnings.extend(res.warnings);
                        }
                        Err(e) => {
                            warnings.push(format!("Prowlarr indexer setup warning: {e}"));
                            prowlarr_ok = false;
                        }
                    }
                    if let Err(e) = prowlarr
                        .set_forms_auth(&cfg.account.username, &effective_password)
                        .await
                    {
                        warnings.push(format!("Prowlarr account update failed: {e}"));
                        prowlarr_ok = false;
                    }

                    // Allow Prowlarr's ApplicationIndexerSync to push indexers into Radarr/Sonarr
                    tokio::time::sleep(Duration::from_secs(2)).await;
                    if let Some(radarr) = &radarr_client {
                        let _ = radarr.set_indexer_min_seeders(0).await;
                    }
                    if let Some(sonarr) = &sonarr_client {
                        let _ = sonarr.set_indexer_min_seeders(0).await;
                    }

                    events.publish(WsEvent::SetupService {
                        service: "prowlarr".to_string(),
                        state: if prowlarr_ok { "ready" } else { "warning" }.to_string(),
                        detail: Some(format!(
                            "{enabled_idx_count} indexer(s) active & synced to Radarr/Sonarr"
                        )),
                    });
                }
                if prowlarr_ok {
                    job.done(config_path, "prowlarr")?;
                } else {
                    events.publish(WsEvent::SetupService {
                        service: "prowlarr".to_string(),
                        state: "warning".to_string(),
                        detail: Some(
                            "partial Prowlarr sync — check Settings → Indexers".to_string(),
                        ),
                    });
                }
            } else {
                warnings.push("Prowlarr config.xml API key not found yet".to_string());
            }
        }

        // -----------------------------------------------------------------
        // 5. Jellyfin (wizard, libraries, subtitle pref, API key, GPU transcoding)
        // -----------------------------------------------------------------
        let mut jellyfin_api_key: Option<String> = prev_jf_api_key.clone();
        if plan.wire_jellyfin {
            events.publish(WsEvent::SetupPhase {
                phase: "wiring".to_string(),
                message: "Configuring Jellyfin (account, libraries, subtitles, GPU transcoding)…"
                    .to_string(),
                progress_percent: 86,
            });
            events.publish(WsEvent::SetupService {
                service: "jellyfin".to_string(),
                state: "configuring".to_string(),
                detail: Some("completing setup, libraries & GPU hardware acceleration".to_string()),
            });

            if !effective_password.is_empty() {
                let jf = ReqwestJellyfinClient::new(&cfg.endpoints.jellyfin_url);
                let mut last_err: Option<CoreError> = None;
                let mut wired = false;

                for attempt in 1..=15 {
                    match jf
                        .wire_initial_setup(
                            &cfg.account.username,
                            &effective_password,
                            job.jellyfin_login
                                .as_ref()
                                .map(|(u, p)| (u.as_str(), p.as_str())),
                            prev_jf_api_key.as_deref(),
                            &cfg.media.subtitle_language,
                            &cfg.media.gpu_transcoding,
                            docker,
                        )
                        .await
                    {
                        Ok((api_key, preferences)) => {
                            write_private_file(
                                &secrets_dir.join("jellyfin_api_key.txt"),
                                &api_key,
                            )?;
                            jellyfin_api_key = Some(api_key);
                            // The login is verified even when a preference needs another attempt.
                            job.jellyfin_login = None;
                            let ready = preferences.is_empty();
                            if ready {
                                job.done(config_path, "jellyfin")?;
                            } else {
                                job.save(config_path)?;
                                warnings.extend(preferences);
                            }
                            events.publish(WsEvent::SetupService {
                                service: "jellyfin".to_string(),
                                state: if ready { "ready" } else { "warning" }.into(),
                                detail: Some(if ready {
                                    format!(
                                        "Account, libraries, API key & {} GPU ready",
                                        cfg.media.gpu_transcoding
                                    )
                                } else {
                                    "Account ready. Preferences need another attempt.".into()
                                }),
                            });
                            wired = true;
                            break;
                        }
                        Err(CoreError::Unauthorized(msg)) => {
                            events.publish(WsEvent::SetupService {
                                service: "jellyfin".to_string(),
                                state: "error".to_string(),
                                detail: Some(msg.clone()),
                            });
                            return Err(CoreError::Unauthorized(format!(
                                "Jellyfin rejected the account update ({msg}). Review the account credentials or retry when Jellyfin is ready."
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
        }

        // -----------------------------------------------------------------
        // 6. Bazarr (Sonarr/Radarr/Jellyfin links, languages, providers, auth)
        // -----------------------------------------------------------------
        if plan.wire_bazarr {
            events.publish(WsEvent::SetupPhase {
                phase: "wiring".to_string(),
                message: "Wiring Bazarr (subtitle languages, providers & Jellyfin sync)…"
                    .to_string(),
                progress_percent: 91,
            });
            if let Some(bazarr_key) = wait_bazarr_api_key(&cfg.paths.install_dir).await {
                events.publish(WsEvent::SetupService {
                    service: "bazarr".to_string(),
                    state: "configuring".to_string(),
                    detail: Some(
                        "linking Sonarr, Radarr, Jellyfin & subtitle providers".to_string(),
                    ),
                });
                let bazarr = ReqwestBazarrClient::new(&cfg.endpoints.bazarr_url, bazarr_key);
                let res = match bazarr.wait_ready().await {
                    Ok(())
                        if radarr_key.is_none()
                            || sonarr_key.is_none()
                            || jellyfin_api_key.is_none() =>
                    {
                        Err(CoreError::Validation(
                            "Bazarr needs Radarr, Sonarr and Jellyfin API keys".into(),
                        ))
                    }
                    Ok(()) => {
                        bazarr
                            .wire_bazarr(
                                &cfg.paths.install_dir,
                                radarr_key.as_deref(),
                                sonarr_key.as_deref(),
                                jellyfin_api_key.as_deref(),
                                &cfg.media.subtitle_languages,
                                &cfg.media.subtitle_providers,
                                &cfg.account.username,
                                &effective_password,
                            )
                            .await
                    }
                    Err(e) => Err(e),
                };
                match res {
                    Ok(()) => {
                        job.done(config_path, "bazarr")?;
                        events.publish(WsEvent::SetupService {
                            service: "bazarr".to_string(),
                            state: "ready".to_string(),
                            detail: Some(format!(
                                "languages ({}) & providers configured",
                                cfg.media.subtitle_languages.join(", ")
                            )),
                        });
                    }
                    Err(e) => {
                        warnings.push(format!("Bazarr wiring warning: {e}"));
                        events.publish(WsEvent::SetupService {
                            service: "bazarr".to_string(),
                            state: "warning".to_string(),
                            detail: Some(e.to_string()),
                        });
                    }
                }
            } else {
                warnings.push("Bazarr config.yaml API key not generated yet".to_string());
            }
        }

        // -----------------------------------------------------------------
        // 7. Recyclarr TRaSH Guides sync & quality profile promotion
        // -----------------------------------------------------------------
        if plan.sync_recyclarr {
            events.publish(WsEvent::SetupPhase {
                phase: "wiring".to_string(),
                message: "Syncing Recyclarr TRaSH quality profiles to Radarr & Sonarr…".to_string(),
                progress_percent: 95,
            });
            if let (Some(rk), Some(sk)) = (radarr_key.as_deref(), sonarr_key.as_deref()) {
                events.publish(WsEvent::SetupService {
                    service: "recyclarr".to_string(),
                    state: "configuring".to_string(),
                    detail: Some("running TRaSH Guides recyclarr sync".to_string()),
                });
                let mut synced = true;
                if let Err(e) = sync_recyclarr(&cfg.paths.install_dir, rk, sk, docker).await {
                    synced = false;
                    warnings.push(format!("Recyclarr sync warning: {e}"));
                }

                let (r_pref, r_fb) = quality_profile_target(
                    "radarr",
                    &cfg.media.quality_tier,
                    &cfg.media.quality_source,
                );
                let (s_pref, s_fb) = quality_profile_target(
                    "sonarr",
                    &cfg.media.quality_tier,
                    &cfg.media.quality_source,
                );
                if let Some(radarr) = &radarr_client {
                    if let Err(err) = radarr.promote_quality_profile(r_pref, r_fb).await {
                        warnings.push(format!("Quality profile update failed: {err}"));
                        synced = false;
                    }
                }
                if let Some(sonarr) = &sonarr_client {
                    if let Err(err) = sonarr.promote_quality_profile(s_pref, s_fb).await {
                        warnings.push(format!("Quality profile update failed: {err}"));
                        synced = false;
                    }
                }
                if synced {
                    job.done(config_path, "recyclarr")?;
                }
                events.publish(WsEvent::SetupService {
                    service: "recyclarr".into(),
                    state: if synced { "ready" } else { "warning" }.into(),
                    detail: Some(
                        if synced {
                            "Quality profiles synced"
                        } else {
                            "Quality profiles need another attempt"
                        }
                        .into(),
                    ),
                });
            } else {
                warnings.push("Recyclarr needs Radarr and Sonarr API keys".into());
            }
        }

        // -----------------------------------------------------------------
        // 8. SABnzbd Usenet downloader & Radarr/Sonarr client wiring
        // -----------------------------------------------------------------
        if plan.wire_sabnzbd {
            events.publish(WsEvent::SetupPhase {
                phase: "wiring".to_string(),
                message: "Configuring SABnzbd (Usenet folders, categories & *arr clients)…"
                    .to_string(),
                progress_percent: 96,
            });
            events.publish(WsEvent::SetupService {
                service: "sabnzbd".to_string(),
                state: "configuring".to_string(),
                detail: Some("waiting for sabnzbd.ini API key & wiring Radarr/Sonarr".to_string()),
            });
            if let Some(sab_key) = wait_sabnzbd_api_key(&cfg.paths.install_dir).await {
                let _ = write_private_file(&secrets_dir.join("sabnzbd_api_key.txt"), &sab_key);
                let sab = ReqwestSabnzbdClient::new(&cfg.endpoints.sabnzbd_url, sab_key.clone());
                let usenet_user =
                    read_trimmed_file(&secrets_dir.join("usenet_user.txt")).unwrap_or_default();
                let usenet_pass =
                    read_trimmed_file(&secrets_dir.join("usenet_password.txt")).unwrap_or_default();
                let nntp = (!cfg.usenet.host.trim().is_empty()).then(|| UsenetServerParams {
                    host: cfg.usenet.host.trim(),
                    port: cfg.usenet.port,
                    ssl: cfg.usenet.ssl,
                    username: &usenet_user,
                    password: &usenet_pass,
                    connections: cfg.usenet.connections,
                });

                let mut sab_ok = true;
                if let Err(e) = sab
                    .wire_sabnzbd(&cfg.account.username, &effective_password, nntp)
                    .await
                {
                    sab_ok = false;
                    warnings.push(format!("SABnzbd wiring warning: {e}"));
                }
                if let Some(radarr) = &radarr_client {
                    if let Err(e) = radarr.wire_sabnzbd_client(&sab_key).await {
                        sab_ok = false;
                        warnings.push(format!("Radarr SABnzbd client warning: {e}"));
                    }
                } else {
                    sab_ok = false;
                    warnings.push("SABnzbd wiring needs Radarr API key".to_string());
                }
                if let Some(sonarr) = &sonarr_client {
                    if let Err(e) = sonarr.wire_sabnzbd_client(&sab_key).await {
                        sab_ok = false;
                        warnings.push(format!("Sonarr SABnzbd client warning: {e}"));
                    }
                } else {
                    sab_ok = false;
                    warnings.push("SABnzbd wiring needs Sonarr API key".to_string());
                }

                if sab_ok {
                    job.done(config_path, "sabnzbd")?;
                }
                events.publish(WsEvent::SetupService {
                    service: "sabnzbd".to_string(),
                    state: if sab_ok { "ready" } else { "warning" }.to_string(),
                    detail: Some(if sab_ok {
                        "Usenet categories & Radarr/Sonarr clients ready".to_string()
                    } else {
                        "partial SABnzbd wiring — check logs or retry".to_string()
                    }),
                });
            } else {
                warnings.push("SABnzbd sabnzbd.ini api_key not generated yet".to_string());
                events.publish(WsEvent::SetupService {
                    service: "sabnzbd".to_string(),
                    state: "warning".to_string(),
                    detail: Some("sabnzbd.ini api_key missing".to_string()),
                });
            }
        } else if plan.unwire_sabnzbd {
            if let Some(radarr) = &radarr_client {
                let _ = radarr.remove_sabnzbd_client().await;
            }
            if let Some(sonarr) = &sonarr_client {
                let _ = sonarr.remove_sabnzbd_client().await;
            }
            job.done(config_path, "unwire_sabnzbd")?;
        }

        // -----------------------------------------------------------------
        // 9. Seerr request portal (Jellyfin auth + Radarr/Sonarr profiles)
        // -----------------------------------------------------------------
        if plan.wire_seerr {
            events.publish(WsEvent::SetupPhase {
                phase: "wiring".to_string(),
                message: "Configuring Seerr (Jellyfin auth, Radarr & Sonarr links)…".to_string(),
                progress_percent: 97,
            });
            events.publish(WsEvent::SetupService {
                service: "seerr".to_string(),
                state: "configuring".to_string(),
                detail: Some("connecting Jellyfin, Radarr & Sonarr".to_string()),
            });

            let (r_pref, r_fb) = quality_profile_target(
                "radarr",
                &cfg.media.quality_tier,
                &cfg.media.quality_source,
            );
            let (s_pref, s_fb) = quality_profile_target(
                "sonarr",
                &cfg.media.quality_tier,
                &cfg.media.quality_source,
            );
            let radarr_profile = match (&radarr_client, radarr_key.as_deref()) {
                (Some(client), Some(key)) => client
                    .list_quality_profiles()
                    .await
                    .ok()
                    .and_then(|profiles| resolve_seerr_profile(&profiles, r_pref, r_fb))
                    .map(|profile| (key, profile)),
                _ => None,
            };
            let sonarr_profile = match (&sonarr_client, sonarr_key.as_deref()) {
                (Some(client), Some(key)) => client
                    .list_quality_profiles()
                    .await
                    .ok()
                    .and_then(|profiles| resolve_seerr_profile(&profiles, s_pref, s_fb))
                    .map(|profile| (key, profile)),
                _ => None,
            };

            let seerr = ReqwestSeerrClient::new(&cfg.endpoints.seerr_url);
            match seerr
                .wire_seerr(
                    &cfg.account.username,
                    &effective_password,
                    radarr_profile.as_ref().map(|(k, p)| (*k, p)),
                    sonarr_profile.as_ref().map(|(k, p)| (*k, p)),
                )
                .await
            {
                Ok(()) => {
                    job.done(config_path, "seerr")?;
                    events.publish(WsEvent::SetupService {
                        service: "seerr".to_string(),
                        state: "ready".to_string(),
                        detail: Some("Jellyfin, Radarr & Sonarr linked".to_string()),
                    });
                }
                Err(e) => {
                    warnings.push(format!("Seerr wiring warning: {e}"));
                    events.publish(WsEvent::SetupService {
                        service: "seerr".to_string(),
                        state: "warning".to_string(),
                        detail: Some(e.to_string()),
                    });
                }
            }
        }

        // -----------------------------------------------------------------
        // 10. Final CheckHealth on Radarr & Sonarr to clear boot warnings
        // -----------------------------------------------------------------
        if plan.wire_radarr
            || plan.wire_sonarr
            || plan.wire_prowlarr
            || plan.sync_recyclarr
            || plan.wire_sabnzbd
            || plan.unwire_sabnzbd
        {
            events.publish(WsEvent::SetupPhase {
                phase: "wiring".to_string(),
                message: "Running final Radarr/Sonarr health checks…".to_string(),
                progress_percent: 98,
            });
            if let Some(radarr) = &radarr_client {
                let _ = radarr.check_health().await;
            }
            if let Some(sonarr) = &sonarr_client {
                let _ = sonarr.check_health().await;
            }
        }
    }

    cfg.installed = true;
    if start_stack {
        cfg.save(config_path)?;
        job.finish(config_path)?;
    }

    events.publish(WsEvent::SetupPhase {
        phase: "complete".to_string(),
        message: if warnings.is_empty() {
            "All services wired & ready".to_string()
        } else {
            format!("Setup complete with {} warning(s)", warnings.len())
        },
        progress_percent: 100,
    });
    // The daemon emits setup.done after installing the new runtime clients.
    Ok((cfg, warnings))
}

fn current_uid() -> u32 {
    #[cfg(unix)]
    {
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{EndpointsConfig, TmdbConfig};

    fn installed_cfg() -> Config {
        Config {
            schema_version: 2,
            installed: true,
            paths: PathsConfig {
                install_dir: PathBuf::from("/home/user/naelu"),
                media_dir: PathBuf::from("/home/user/naelu-media"),
            },
            account: AccountConfig {
                username: "soulis".to_string(),
                puid: 1000,
                pgid: 1000,
                timezone: "Europe/Athens".to_string(),
            },
            media: MediaConfig {
                quality_tier: "4k".to_string(),
                quality_source: "bluray".to_string(),
                gpu_transcoding: "amd".to_string(),
                subtitle_language: "en".to_string(),
                subtitle_languages: vec!["en".to_string()],
                subtitle_providers: vec![],
                selected_indexers: vec!["YTS".to_string()],
            },
            vpn: VpnConfig {
                enabled: true,
                provider: "surfshark".to_string(),
                vpn_type: "wireguard".to_string(),
                wireguard_addresses: "10.14.0.2/16".to_string(),
                port_forwarding: false,
            },
            features: FeaturesConfig {
                seerr_enabled: false,
                byparr_enabled: true,
                usenet_enabled: false,
            },
            usenet: UsenetConfig::default(),
            endpoints: EndpointsConfig::default(),
            tmdb: TmdbConfig::default(),
        }
    }

    #[test]
    fn first_install_runs_full_bootstrap() {
        let cfg = installed_cfg();
        let plan = compute_apply_plan(None, &cfg, &SecretChanges::default());
        assert!(plan.full_bootstrap);
        assert!(plan.compose_up_all);
        assert!(plan.run_vpn_gate);
        assert!(plan.wire_qbit && plan.wire_radarr && plan.wire_sonarr);
        assert!(plan.wire_prowlarr && plan.wire_jellyfin && plan.wire_bazarr);
        assert!(plan.sync_recyclarr);
    }

    #[test]
    fn quality_only_change_only_syncs_recyclarr() {
        let prev = installed_cfg();
        let mut next = prev.clone();
        next.media.quality_tier = "1080p".to_string();

        let plan = compute_apply_plan(Some(&prev), &next, &SecretChanges::default());
        assert!(!plan.full_bootstrap);
        assert!(!plan.compose_up_all);
        assert!(!plan.run_vpn_gate);
        assert!(plan.recreate_services.is_empty());
        assert!(!plan.wire_qbit && !plan.wire_radarr && !plan.wire_sonarr);
        assert!(!plan.wire_prowlarr && !plan.wire_jellyfin && !plan.wire_bazarr);
        assert!(plan.sync_recyclarr);
        assert!(plan.needs_radarr_client() && plan.needs_sonarr_client());
    }

    #[test]
    fn subtitles_only_change_skips_containers_and_recyclarr() {
        let prev = installed_cfg();
        let mut next = prev.clone();
        next.media.subtitle_languages = vec!["en".to_string(), "el".to_string()];

        let plan = compute_apply_plan(Some(&prev), &next, &SecretChanges::default());
        assert!(!plan.compose_up_all);
        assert!(!plan.run_vpn_gate);
        assert!(plan.recreate_services.is_empty());
        assert!(plan.wire_bazarr);
        assert!(plan.wire_jellyfin);
        assert!(!plan.sync_recyclarr && !plan.wire_qbit && !plan.wire_prowlarr);
    }

    #[test]
    fn gpu_only_change_recreates_only_jellyfin() {
        let prev = installed_cfg();
        let mut next = prev.clone();
        next.media.gpu_transcoding = "none".to_string();

        let plan = compute_apply_plan(Some(&prev), &next, &SecretChanges::default());
        assert!(!plan.compose_up_all);
        assert!(!plan.run_vpn_gate);
        assert_eq!(plan.recreate_services, vec!["jellyfin".to_string()]);
        assert!(plan.wire_jellyfin);
        assert!(!plan.wire_qbit && !plan.wire_radarr && !plan.wire_sonarr && !plan.sync_recyclarr);
    }

    #[test]
    fn vpn_secret_change_triggers_vpn_gate_and_compose() {
        let prev = installed_cfg();
        let next = prev.clone();
        let plan = compute_apply_plan(
            Some(&prev),
            &next,
            &SecretChanges {
                password_changed: false,
                vpn_secret_changed: true,
                usenet_secret_changed: false,
            },
        );
        assert!(plan.vpn_changed);
        assert!(plan.run_vpn_gate);
        assert!(plan.compose_up_all);
        assert!(plan.wire_qbit && plan.wire_prowlarr && plan.wire_radarr && plan.wire_sonarr);
        assert!(!plan.wire_jellyfin && !plan.sync_recyclarr);
    }

    #[test]
    fn enabling_seerr_and_usenet_wires_only_relevant_services() {
        let prev = installed_cfg();
        let mut next = prev.clone();
        next.features.seerr_enabled = true;
        next.features.usenet_enabled = true;

        let plan = compute_apply_plan(Some(&prev), &next, &SecretChanges::default());
        assert!(plan.compose_up_all);
        assert!(plan.wire_seerr);
        assert!(plan.wire_sabnzbd);
        assert!(!plan.unwire_sabnzbd);
        assert!(plan.needs_radarr_client() && plan.needs_sonarr_client());

        // Disabling usenet triggers unwire_sabnzbd
        let mut off = next.clone();
        off.features.usenet_enabled = false;
        let off_plan = compute_apply_plan(Some(&next), &off, &SecretChanges::default());
        assert!(!off_plan.wire_sabnzbd);
        assert!(off_plan.unwire_sabnzbd);

        // Changing quality when Seerr is enabled updates Seerr too
        let mut q = next.clone();
        q.media.quality_tier = "1080p".to_string();
        let q_plan = compute_apply_plan(Some(&next), &q, &SecretChanges::default());
        assert!(q_plan.sync_recyclarr);
        assert!(q_plan.wire_seerr);
        assert!(!q_plan.wire_sabnzbd);
    }

    #[test]
    fn noop_reconfigure_skips_all_heavy_phases() {
        let prev = installed_cfg();
        let plan = compute_apply_plan(Some(&prev), &prev, &SecretChanges::default());
        assert!(!plan.compose_up_all);
        assert!(!plan.run_vpn_gate);
        assert!(plan.recreate_services.is_empty());
        assert!(!plan.wire_qbit && !plan.wire_radarr && !plan.wire_sonarr);
        assert!(!plan.wire_prowlarr && !plan.wire_jellyfin && !plan.wire_bazarr);
        assert!(!plan.sync_recyclarr);
    }
}
