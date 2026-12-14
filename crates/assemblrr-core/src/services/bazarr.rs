use std::collections::HashSet;
use std::fs;
use std::path::Path;
use std::time::Duration;

use assemblrr_protocol::{
    SubtitleProviderEntry, SubtitleProvidersResponse, UpdateSubtitleProvidersResponse,
};
use reqwest::multipart::Form;
use reqwest::Client;
use serde_json::{json, Value};

use crate::config::write_private_file;
use crate::docker::DockerRunner;
use crate::error::{CoreError, CoreResult};

pub fn read_bazarr_api_key(install_dir: &Path) -> Option<String> {
    let candidates = [
        install_dir.join("config/bazarr/config/config.yaml"),
        install_dir.join("config/bazarr/config/config.ini"),
        install_dir.join("config/bazarr/config.yaml"),
        install_dir.join("config/bazarr/config.ini"),
    ];
    for path in candidates {
        let Ok(content) = fs::read_to_string(&path) else {
            continue;
        };
        if let Some(key) = extract_bazarr_key(&content) {
            return Some(key);
        }
    }
    None
}

fn extract_bazarr_key(content: &str) -> Option<String> {
    let mut in_auth = false;
    for line in content.lines() {
        let trimmed = line.trim();
        if trimmed == "auth:" {
            in_auth = true;
            continue;
        }
        if in_auth && !line.starts_with(' ') && !line.starts_with('\t') && !trimmed.is_empty() {
            in_auth = false;
        }
        if in_auth {
            if let Some(rest) = trimmed.strip_prefix("apikey:") {
                let val = rest.trim().trim_matches(|c| c == '\'' || c == '"');
                if !val.is_empty() && val != "null" {
                    return Some(val.to_string());
                }
            }
        }
        if let Some(rest) = trimmed.strip_prefix("apikey =") {
            let val = rest.trim();
            if !val.is_empty() {
                return Some(val.to_string());
            }
        }
    }
    None
}

pub struct ReqwestBazarrClient {
    http: Client,
    base_url: String,
    api_key: String,
}

impl ReqwestBazarrClient {
    pub fn new(base_url: impl Into<String>, api_key: impl Into<String>) -> Self {
        let http = Client::builder()
            .timeout(Duration::from_secs(20))
            .build()
            .unwrap_or_else(|_| Client::new());
        Self {
            http,
            base_url: base_url.into().trim_end_matches('/').to_string(),
            api_key: api_key.into(),
        }
    }

    pub async fn wait_ready(&self) -> CoreResult<()> {
        for _ in 0..20 {
            let resp = self
                .http
                .get(format!("{}/api/system/status", self.base_url))
                .header("X-API-KEY", &self.api_key)
                .send()
                .await;
            if matches!(resp, Ok(r) if r.status().is_success()) {
                return Ok(());
            }
            tokio::time::sleep(Duration::from_secs(2)).await;
        }
        Err(CoreError::Upstream {
            service: "bazarr".to_string(),
            message: "Bazarr API did not become ready in time".to_string(),
        })
    }

    async fn get_settings(&self) -> CoreResult<Value> {
        let resp = self
            .http
            .get(format!("{}/api/system/settings", self.base_url))
            .header("X-API-KEY", &self.api_key)
            .send()
            .await
            .map_err(|e| CoreError::Upstream {
                service: "bazarr".to_string(),
                message: e.to_string(),
            })?;
        if !resp.status().is_success() {
            return Err(CoreError::Upstream {
                service: "bazarr".to_string(),
                message: format!("GET /api/system/settings HTTP {}", resp.status()),
            });
        }
        resp.json::<Value>().await.map_err(|e| CoreError::Upstream {
            service: "bazarr".to_string(),
            message: format!("invalid JSON: {e}"),
        })
    }

    /// Lists currently enabled Bazarr subtitle providers, and ONLY when a non-empty `query`
    /// is provided, queries Bazarr's runtime provider registry dynamically for matching entries.
    pub async fn list_provider_catalog(
        &self,
        docker: &dyn DockerRunner,
        query: Option<&str>,
    ) -> CoreResult<SubtitleProvidersResponse> {
        let settings = self.get_settings().await?;
        let needle = query.unwrap_or("").trim().to_ascii_lowercase();

        let enabled_list: Vec<String> = settings
            .get("general")
            .and_then(|g| g.get("enabled_providers"))
            .and_then(|v| v.as_array())
            .map(|arr| {
                arr.iter()
                    .filter_map(|v| v.as_str().map(str::trim))
                    .filter(|s| !s.is_empty())
                    .map(ToOwned::to_owned)
                    .collect()
            })
            .unwrap_or_default();

        let enabled_set: HashSet<String> = enabled_list
            .iter()
            .map(|s| s.to_ascii_lowercase())
            .collect();

        let mut entries = Vec::new();
        let mut seen = HashSet::new();

        for name in &enabled_list {
            let lower = name.to_ascii_lowercase();
            if (needle.is_empty() || lower.contains(&needle)) && seen.insert(lower) {
                entries.push(SubtitleProviderEntry {
                    name: name.clone(),
                    enabled: true,
                });
            }
        }

        // Never pre-list unconfigured providers when no search query was entered
        if !needle.is_empty() {
            let runtime_names = discover_bazarr_runtime_providers(docker, &settings).await;
            for name in runtime_names {
                let lower = name.to_ascii_lowercase();
                if !lower.contains(&needle) || enabled_set.contains(&lower) {
                    continue;
                }
                if seen.insert(lower) {
                    entries.push(SubtitleProviderEntry {
                        name,
                        enabled: false,
                    });
                }
            }
        }

        entries.sort_by(|a, b| {
            b.enabled
                .cmp(&a.enabled)
                .then_with(|| a.name.to_ascii_lowercase().cmp(&b.name.to_ascii_lowercase()))
        });

        Ok(SubtitleProvidersResponse {
            bazarr_ready: true,
            enabled_count: enabled_list.len(),
            providers: entries,
        })
    }

    pub async fn update_providers(
        &self,
        selected: &[String],
    ) -> CoreResult<UpdateSubtitleProvidersResponse> {
        let clean: Vec<String> = selected
            .iter()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();

        let mut form = Form::new();
        if clean.is_empty() {
            form = form.text("settings-general-enabled_providers", "");
        } else {
            for p in &clean {
                form = form.text("settings-general-enabled_providers", p.clone());
            }
        }

        let resp = self
            .http
            .post(format!("{}/api/system/settings", self.base_url))
            .header("X-API-KEY", &self.api_key)
            .multipart(form)
            .send()
            .await
            .map_err(|e| CoreError::Upstream {
                service: "bazarr".to_string(),
                message: format!("provider update failed: {e}"),
            })?;
        if !resp.status().is_success() {
            let st = resp.status();
            let text = resp.text().await.unwrap_or_default();
            return Err(CoreError::Upstream {
                service: "bazarr".to_string(),
                message: format!(
                    "provider update HTTP {st}: {}",
                    text.chars().take(200).collect::<String>()
                ),
            });
        }

        Ok(UpdateSubtitleProvidersResponse {
            enabled_count: clean.len(),
            selected: clean,
        })
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn wire_bazarr(
        &self,
        install_dir: &Path,
        radarr_key: Option<&str>,
        sonarr_key: Option<&str>,
        jellyfin_key: Option<&str>,
        languages: &[String],
        providers: &[String],
        auth_user: &str,
        auth_pass: &str,
    ) -> CoreResult<()> {
        let has_radarr = radarr_key.is_some();
        let has_sonarr = sonarr_key.is_some();
        if !has_radarr && !has_sonarr {
            return Ok(());
        }

        let langs: Vec<String> = if languages.is_empty() {
            vec!["en".to_string()]
        } else {
            languages.to_vec()
        };
        let has_non_english = langs.iter().any(|l| l != "en");
        let min_series = if has_non_english { "70" } else { "90" };
        let min_movie = if has_non_english { "50" } else { "80" };

        let mut form = Form::new()
            .text(
                "settings-general-use_sonarr",
                if has_sonarr { "true" } else { "false" },
            )
            .text(
                "settings-general-use_radarr",
                if has_radarr { "true" } else { "false" },
            )
            .text("settings-general-minimum_score", min_series)
            .text("settings-general-minimum_score_movie", min_movie)
            .text("settings-general-subfolder", "current")
            .text("settings-general-upgrade_subs", "true")
            .text("settings-general-days_to_upgrade_subs", "7")
            .text("settings-general-use_embedded_subs", "true")
            .text("settings-general-serie_default_enabled", "true")
            .text("settings-general-serie_default_profile", "1")
            .text("settings-general-movie_default_enabled", "true")
            .text("settings-general-movie_default_profile", "1")
            .text("settings-subsync-use_subsync", "true")
            .text("settings-subsync-use_subsync_threshold", "true")
            .text("settings-subsync-subsync_threshold", "96")
            .text("settings-subsync-use_subsync_movie_threshold", "true")
            .text("settings-subsync-subsync_movie_threshold", "86");

        // Only push explicitly user-selected providers; never pre-select defaults
        for p in providers {
            let trimmed = p.trim();
            if !trimmed.is_empty() {
                form = form.text("settings-general-enabled_providers", trimmed.to_string());
            }
        }

        if let Some(skey) = sonarr_key {
            form = form
                .text("settings-sonarr-ip", "sonarr")
                .text("settings-sonarr-port", "8989")
                .text("settings-sonarr-base_url", "/")
                .text("settings-sonarr-ssl", "false")
                .text("settings-sonarr-apikey", skey.to_string())
                .text("settings-sonarr-only_monitored", "true");
        }
        if let Some(rkey) = radarr_key {
            form = form
                .text("settings-radarr-ip", "radarr")
                .text("settings-radarr-port", "7878")
                .text("settings-radarr-base_url", "/")
                .text("settings-radarr-ssl", "false")
                .text("settings-radarr-apikey", rkey.to_string())
                .text("settings-radarr-only_monitored", "true");
        }
        if let Some(jf_key) = jellyfin_key {
            form = form
                .text("settings-general-use_jellyfin", "true")
                .text("settings-jellyfin-url", "http://jellyfin:8096")
                .text("settings-jellyfin-apikey", jf_key.to_string())
                .text("settings-jellyfin-update_movie_library", "true")
                .text("settings-jellyfin-update_series_library", "true")
                .text("settings-jellyfin-refresh_method", "immediate");
        }
        if !auth_user.is_empty() && !auth_pass.is_empty() {
            form = form
                .text("settings-auth-type", "form")
                .text("settings-auth-username", auth_user.to_string())
                .text("settings-auth-password", auth_pass.to_string());
        }

        for lang in &langs {
            form = form.text("languages-enabled", lang.clone());
        }
        if langs.len() > 1 {
            form = form.text("settings-general-single_language", "false");
        }

        let items: Vec<Value> = langs
            .iter()
            .enumerate()
            .map(|(idx, lang)| {
                json!({
                    "id": idx + 1,
                    "language": lang,
                    "audio_exclude": "False",
                    "audio_only_include": "False",
                    "hi": "False",
                    "forced": "False",
                })
            })
            .collect();
        let profiles = json!([{
            "profileId": 1,
            "name": "Default",
            "cutoff": Value::Null,
            "items": items,
            "mustContain": [],
            "mustNotContain": [],
            "originalFormat": false,
            "tag": Value::Null,
        }]);
        form = form.text("languages-profiles", profiles.to_string());

        let resp = self
            .http
            .post(format!("{}/api/system/settings", self.base_url))
            .header("X-API-KEY", &self.api_key)
            .multipart(form)
            .send()
            .await
            .map_err(|e| CoreError::Upstream {
                service: "bazarr".to_string(),
                message: format!("settings POST failed: {e}"),
            })?;
        if !resp.status().is_success() {
            let st = resp.status();
            let text = resp.text().await.unwrap_or_default();
            return Err(CoreError::Upstream {
                service: "bazarr".to_string(),
                message: format!(
                    "settings POST HTTP {st}: {}",
                    text.chars().take(200).collect::<String>()
                ),
            });
        }

        let _ = write_private_file(&install_dir.join("secrets/bazarr_api_key.txt"), &self.api_key);

        for task in ["update_movies", "update_series"] {
            let _ = self
                .http
                .post(format!("{}/api/system/tasks", self.base_url))
                .header("X-API-KEY", &self.api_key)
                .multipart(Form::new().text("taskid", task))
                .send()
                .await;
        }
        Ok(())
    }
}

/// Discovers supported subtitle providers dynamically from the running Bazarr container
/// without hardcoding any provider names in `assemblrr`.
async fn discover_bazarr_runtime_providers(
    docker: &dyn DockerRunner,
    settings: &Value,
) -> Vec<String> {
    let py = "import sys; sys.path.extend(['/app/bazarr/bin','/app/bazarr/bin/libs','/app/bazarr/bin/custom_libs']); from subliminal_patch.extensions import provider_registry; print('\\n'.join(sorted(provider_registry.names())))";
    if let Ok(out) = docker
        .exec_in_container("bazarr", &["python3", "-c", py])
        .await
    {
        let names: Vec<String> = out
            .lines()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned)
            .collect();
        if !names.is_empty() {
            return names;
        }
    }

    // Fallback: inspect Bazarr's runtime settings sections (excluding core non-provider sections)
    const NON_PROVIDER_SECTIONS: &[&str] = &[
        "analytics",
        "anticaptcha",
        "auth",
        "backup",
        "captchaai",
        "cors",
        "deathbycaptcha",
        "general",
        "jellyfin",
        "log",
        "notifications",
        "plex",
        "postgresql",
        "proxy",
        "radarr",
        "sonarr",
        "subsync",
        "translator",
    ];
    settings
        .as_object()
        .map(|obj| {
            obj.keys()
                .filter(|k| !NON_PROVIDER_SECTIONS.contains(&k.as_str()))
                .cloned()
                .collect()
        })
        .unwrap_or_default()
}
