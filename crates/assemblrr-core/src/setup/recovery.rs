//! An apply is a sequence of independently acknowledged service updates.
//! A crash between an upstream response and its checkpoint can replay that
//! single step. Service operations must converge when repeated.
use std::fs;
use std::path::{Path, PathBuf};

use assemblrr_protocol::{SetupAnswers, SetupRecovery};
use serde::{Deserialize, Serialize};

use super::apply::ApplyPlan;
use crate::config::{write_private_file, Config};
use crate::{CoreError, CoreResult};

#[derive(Serialize, Deserialize)]
pub struct PendingApply {
    version: u8,
    id: String,
    pub(super) target: Config,
    pub(super) plan: ApplyPlan,
    pub(super) prepared: bool,
    // These are private, never projected into SetupRecovery. Drop the new
    // inputs after startup and each old login as soon as its service succeeds.
    pub(super) inputs: SetupAnswers,
    pub(super) qbit_login: Option<(String, String)>,
    pub(super) jellyfin_login: Option<(String, String)>,
    completed: Vec<String>,
}

fn path_for(config: &Path) -> PathBuf {
    let mut path = config.as_os_str().to_owned();
    path.push(".pending.json");
    path.into()
}

impl PendingApply {
    pub fn load(config: &Path) -> CoreResult<Option<Self>> {
        let data = match fs::read(path_for(config)) {
            Ok(data) => data,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e.into()),
        };
        // Parsing errors can contain private values. Only report the file name.
        let invalid = || {
            CoreError::ConfigFormat(format!(
                "Cannot read pending configuration at {}. Its format is invalid or unsupported.",
                path_for(config).display()
            ))
        };
        let job: Self = serde_json::from_slice(&data).map_err(|_| invalid())?;
        if job.version != 1 {
            return Err(invalid());
        }
        Ok(Some(job))
    }

    pub fn id(&self) -> &str {
        &self.id
    }

    pub fn prepared_target(&self) -> Option<&Config> {
        self.prepared.then_some(&self.target)
    }

    fn remaining(&self) -> Vec<String> {
        let p = &self.plan;
        let mut remaining = Vec::new();
        for (needed, name) in [
            (!self.prepared && p.run_vpn_gate, "gluetun"),
            (
                !self.prepared && (p.compose_up_all || !p.recreate_services.is_empty()),
                "compose",
            ),
            (p.wire_qbit, "qbittorrent"),
            (p.wire_radarr, "radarr"),
            (p.wire_sonarr, "sonarr"),
            (p.wire_prowlarr, "prowlarr"),
            (p.wire_jellyfin, "jellyfin"),
            (p.wire_bazarr, "bazarr"),
            (p.sync_recyclarr, "recyclarr"),
            (p.wire_sabnzbd, "sabnzbd"),
            (p.unwire_sabnzbd, "unwire_sabnzbd"),
            (p.wire_seerr, "seerr"),
        ] {
            if needed {
                remaining.push(name.to_string());
            }
        }
        remaining
    }

    pub fn status(&self) -> SetupRecovery {
        let mut remaining = self.remaining();
        if remaining.is_empty() {
            remaining.push("configuration".into());
        }
        SetupRecovery {
            id: self.id.clone(),
            completed: self.completed.clone(),
            remaining,
        }
    }

    pub(super) fn new(
        target: Config,
        plan: ApplyPlan,
        answers: &SetupAnswers,
        prior: Option<(String, String)>,
        previous: Option<Self>,
    ) -> Self {
        let mut inputs = SetupAnswers::default();
        for key in [
            "auth_password",
            "wireguard_private_key",
            "openvpn_user",
            "openvpn_password",
            "usenet_user",
            "usenet_password",
        ] {
            if matches!(
                key,
                "wireguard_private_key" | "openvpn_user" | "openvpn_password"
            ) && !target.vpn.enabled
            {
                continue;
            }
            if matches!(key, "usenet_user" | "usenet_password") && !target.features.usenet_enabled {
                continue;
            }
            if let Some(value) = answers.get_str(key).filter(|s| !s.trim().is_empty()) {
                inputs.values.insert(key.to_string(), value.into());
            }
        }
        let mut job = Self {
            version: 1,
            id: format!("{:032x}", rand::random::<u128>()),
            target,
            plan,
            prepared: false,
            inputs,
            qbit_login: prior.clone(),
            jellyfin_login: prior,
            completed: Vec::new(),
        };
        // An explicitly edited request supersedes the old target but must
        // still run any unfinished services, including secret-only changes.
        if let Some(old) = previous {
            let p = &mut job.plan;
            p.wire_qbit |= old.plan.wire_qbit;
            p.wire_radarr |= old.plan.wire_radarr;
            p.wire_sonarr |= old.plan.wire_sonarr;
            p.wire_prowlarr |= old.plan.wire_prowlarr;
            p.wire_jellyfin |= old.plan.wire_jellyfin;
            p.wire_bazarr |= old.plan.wire_bazarr;
            p.sync_recyclarr |= old.plan.sync_recyclarr;
            p.wire_sabnzbd |= old.plan.wire_sabnzbd && job.target.features.usenet_enabled;
            p.unwire_sabnzbd |= old.plan.unwire_sabnzbd && !job.target.features.usenet_enabled;
            p.wire_seerr |= old.plan.wire_seerr && job.target.features.seerr_enabled;
            if old.plan.compose_up_all {
                p.compose_up_all = true;
                p.run_vpn_gate = job.target.vpn.enabled;
                p.vpn_changed = job.target.vpn.enabled;
            } else if !p.compose_up_all && p.recreate_services.is_empty() {
                p.recreate_services = old.plan.recreate_services;
            }
            if old.target.paths.install_dir == job.target.paths.install_dir {
                job.qbit_login = old.qbit_login.or(job.qbit_login);
                job.jellyfin_login = old.jellyfin_login.or(job.jellyfin_login);
                let remaining = job.remaining();
                job.completed = old
                    .completed
                    .into_iter()
                    .filter(|name| {
                        !remaining.contains(name) && (name != "gluetun" || job.target.vpn.enabled)
                    })
                    .collect();
            }
        }
        job
    }

    pub(super) fn save(&self, config: &Path) -> CoreResult<()> {
        let json = serde_json::to_string(self)
            .map_err(|_| CoreError::ConfigFormat("Cannot encode pending configuration".into()))?;
        write_private_file(&path_for(config), &json)
    }

    pub(super) fn startup_done(&mut self, config: &Path) -> CoreResult<()> {
        self.prepared = true;
        self.inputs.values.clear();
        if self.plan.run_vpn_gate {
            self.completed.push("gluetun".into());
        }
        if self.plan.compose_up_all || !self.plan.recreate_services.is_empty() {
            self.completed.push("compose".into());
        }
        self.plan.run_vpn_gate = false;
        self.plan.compose_up_all = false;
        self.plan.recreate_services.clear();
        self.plan.full_bootstrap = false;
        self.save(config)
    }

    pub(super) fn done(&mut self, config: &Path, service: &str) -> CoreResult<()> {
        match service {
            "qbittorrent" => {
                self.plan.wire_qbit = false;
                self.qbit_login = None;
            }
            "radarr" => self.plan.wire_radarr = false,
            "sonarr" => self.plan.wire_sonarr = false,
            "prowlarr" => self.plan.wire_prowlarr = false,
            "jellyfin" => {
                self.plan.wire_jellyfin = false;
                self.jellyfin_login = None;
            }
            "bazarr" => self.plan.wire_bazarr = false,
            "recyclarr" => self.plan.sync_recyclarr = false,
            "sabnzbd" => self.plan.wire_sabnzbd = false,
            "unwire_sabnzbd" => self.plan.unwire_sabnzbd = false,
            "seerr" => self.plan.wire_seerr = false,
            _ => unreachable!("unknown apply step"),
        }
        self.completed.push(service.into());
        self.save(config)
    }

    pub(super) fn finish(&mut self, config: &Path) -> CoreResult<()> {
        if self.remaining().is_empty() {
            fs::remove_file(path_for(config))?;
        } else {
            // Nonfatal warnings allow sign-in. Keep failed services retryable.
            self.target.installed = true;
            self.save(config)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::setup::{
        apply::config_from_answers, begin_setup, build_setup_schema, compute_apply_plan,
        SecretChanges,
    };
    use assemblrr_protocol::PreflightReport;
    use serde_json::json;

    #[test]
    fn correcting_a_partial_first_install_keeps_unaffected_checkpoints() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        let mut cfg = config_from_answers(&SetupAnswers::default(), None).unwrap();
        cfg.installed = false;
        cfg.paths.install_dir = dir.path().join("stack");
        cfg.paths.media_dir = dir.path().join("media");
        fs::create_dir_all(cfg.secrets_dir()).unwrap();
        fs::write(cfg.secrets_dir().join("auth_password.txt"), "new-login").unwrap();
        let mut old = PendingApply::new(
            cfg.clone(),
            compute_apply_plan(None, &cfg, &SecretChanges::default()),
            &SetupAnswers::default(),
            Some(("admin".into(), "prior-login".into())),
            None,
        );
        old.startup_done(&path).unwrap();
        for service in ["qbittorrent", "radarr", "sonarr", "prowlarr"] {
            old.done(&path, service).unwrap();
        }
        let schema = build_setup_schema(
            PreflightReport {
                docker_available: true,
                docker_compose_available: true,
                detected_gpu: "none".into(),
                disks: vec![],
                timezone: "UTC".into(),
                default_install_dir: String::new(),
                default_media_dir: String::new(),
            },
            Some(&cfg),
            false,
        );
        let mut answers = SetupAnswers::default();
        for field in schema.steps.iter().flat_map(|s| &s.fields) {
            if let Some(value) = &field.default_value {
                answers.values.insert(field.id.clone(), value.clone());
            }
        }
        let replace = |id, answers: &SetupAnswers| {
            begin_setup(&path, &schema, answers, Some(&cfg), true, Some(id))
        };
        assert!(matches!(
            replace("wrong", &answers),
            Err(CoreError::Conflict(_))
        ));
        assert!(matches!(
            replace(old.id(), &SetupAnswers::default()),
            Err(CoreError::FieldValidation(_))
        ));
        assert_eq!(
            PendingApply::load(&path).unwrap().unwrap().status(),
            old.status()
        );

        answers.values.insert("quality_tier".into(), json!("1080p"));
        let edited = replace(old.id(), &answers).unwrap();
        assert_ne!(edited.id(), old.id());
        assert_eq!(edited.status().completed, old.status().completed);
        assert_eq!(
            edited.status().remaining,
            ["jellyfin", "bazarr", "recyclarr"]
        );
        assert_eq!(edited.jellyfin_login, old.jellyfin_login);
        assert!(edited.qbit_login.is_none());
        assert!(matches!(
            replace(old.id(), &answers),
            Err(CoreError::Conflict(_))
        ));
        assert_eq!(
            PendingApply::load(&path).unwrap().unwrap().status(),
            edited.status()
        );
    }

    #[test]
    fn invalid_journal_does_not_expose_values_or_get_overwritten() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("different.toml");
        let invalid = r#"{"version":"private-input"}"#;
        fs::write(path_for(&path), invalid).unwrap();
        let Err(err) = PendingApply::load(&path) else {
            panic!("invalid journal accepted")
        };
        assert!(!err.to_string().contains("private-input"));
        assert_eq!(fs::read_to_string(path_for(&path)).unwrap(), invalid);
    }
}
