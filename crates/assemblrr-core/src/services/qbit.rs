use std::fs;
use std::path::Path;
use std::time::Duration;

use async_trait::async_trait;
use base64::Engine as _;
use hmac::Hmac;
use pbkdf2::pbkdf2;
use rand::Rng;
use reqwest::Client;
use serde::Deserialize;
use serde_json::json;
use sha2::Sha512;

use assemblrr_protocol::TransferLimits;
use crate::config::write_private_file;
use crate::docker::DockerRunner;
use crate::error::{CoreError, CoreResult};
use crate::services::traits::{QbitClient, QbitTorrentInfo};

/// Generates a qBittorrent 4.2+/5.x PBKDF2-SHA512 WebUI password hash (`@ByteArray(salt:hash)`).
pub fn generate_qbit_pbkdf2(password: &str) -> String {
    let mut salt = [0u8; 16];
    rand::rng().fill(&mut salt);
    let mut dk = [0u8; 64];
    let _ = pbkdf2::<Hmac<Sha512>>(password.as_bytes(), &salt, 100_000, &mut dk);
    let b64 = base64::engine::general_purpose::STANDARD;
    format!("@ByteArray({}:{})", b64.encode(salt), b64.encode(dk))
}

/// Pre-writes `config/qbittorrent/qBittorrent/qBittorrent.conf` before first start so credentials
/// and `tun0` VPN kill-switch binding are active immediately on boot.
pub fn write_qbit_preconf(
    install_dir: &Path,
    username: &str,
    password: &str,
    vpn_enabled: bool,
) -> CoreResult<()> {
    let conf_dir = install_dir.join("config/qbittorrent/qBittorrent");
    fs::create_dir_all(&conf_dir)?;
    let conf_path = conf_dir.join("qBittorrent.conf");
    // Do not clobber an already-initialized config file on re-apply (use WebAPI setPreferences instead)
    if conf_path.exists() {
        return Ok(());
    }

    let mut content = String::new();
    if vpn_enabled {
        content.push_str("[BitTorrent]\n");
        content.push_str("Session\\Interface=tun0\n");
        content.push_str("Session\\InterfaceName=tun0\n\n");
    }
    content.push_str("[Preferences]\n");
    content.push_str(&format!("WebUI\\Username={username}\n"));
    if !password.is_empty() {
        let hash = generate_qbit_pbkdf2(password);
        content.push_str(&format!("WebUI\\Password_PBKDF2={hash}\n"));
    }
    content.push_str("WebUI\\Port=8081\n");
    content.push_str("WebUI\\SessionTimeout=2592000\n");
    content.push_str("WebUI\\SessionsCountLimit=1000\n");
    content.push_str("WebUI\\AlternativeUIEnabled=false\n");
    content.push_str("WebUI\\LocalHostAuth=true\n");
    content.push_str("WebUI\\AuthSubnetWhitelistEnabled=true\n");
    content.push_str("WebUI\\AuthSubnetWhitelist=172.28.0.0/24\n");

    write_private_file(&conf_path, &content)
}

pub struct ReqwestQbitClient {
    http: Client,
    base_url: String,
    credentials: Option<(String, String)>,
}

impl ReqwestQbitClient {
    pub fn new(base_url: impl Into<String>) -> Self {
        let http = Client::builder()
            .cookie_store(true)
            .timeout(Duration::from_secs(15))
            .build()
            .unwrap_or_else(|_| Client::new());
        Self {
            http,
            base_url: base_url.into().trim_end_matches('/').to_string(),
            credentials: None,
        }
    }

    pub fn with_credentials(
        base_url: impl Into<String>,
        username: impl Into<String>,
        password: impl Into<String>,
    ) -> Self {
        let mut client = Self::new(base_url);
        client.credentials = Some((username.into(), password.into()));
        client
    }

    async fn try_login(&self, username: &str, password: &str) -> bool {
        let resp = self
            .http
            .post(format!("{}/api/v2/auth/login", self.base_url))
            .header("Referer", &self.base_url)
            .header("Origin", &self.base_url)
            .form(&[("username", username), ("password", password)])
            .send()
            .await;
        match resp {
            // qBittorrent 5.3+ returns 204 No Content with QBT_SID cookie on successful login.
            Ok(r) if r.status().as_u16() == 204 => true,
            Ok(r) if r.status().is_success() => {
                let has_cookie = r.headers().contains_key(reqwest::header::SET_COOKIE);
                let body = r.text().await.unwrap_or_default();
                let trimmed = body.trim();
                trimmed.eq_ignore_ascii_case("ok.") || (trimmed.is_empty() && has_cookie)
            }
            _ => false,
        }
    }

    async fn apply_core_preferences(&self, vpn_enabled: bool) -> CoreResult<()> {
        let prefs = json!({
            "save_path": "/data/torrents",
            "temp_path": "/data/torrents/incomplete",
            "temp_path_enabled": true,
            "auto_tmm_enabled": true,
            "current_network_interface": if vpn_enabled { "tun0" } else { "" },
            "web_ui_session_timeout": 2592000,
            "web_ui_sessions_count_limit": 1000,
            "bypass_local_auth": false,
            "bypass_auth_subnet_whitelist_enabled": true,
            "bypass_auth_subnet_whitelist": "172.28.0.0/24",
        });

        let resp = self
            .http
            .post(format!("{}/api/v2/app/setPreferences", self.base_url))
            .header("Referer", &self.base_url)
            .header("Origin", &self.base_url)
            .form(&[("json", prefs.to_string())])
            .send()
            .await
            .map_err(|e| CoreError::Upstream {
                service: "qbittorrent".to_string(),
                message: format!("setPreferences failed: {e}"),
            })?;
        if !resp.status().is_success() {
            let st = resp.status();
            let body = resp.text().await.unwrap_or_default();
            return Err(CoreError::Upstream {
                service: "qbittorrent".to_string(),
                message: format!("setPreferences HTTP {st}: {body}"),
            });
        }
        Ok(())
    }

    async fn try_set_webui_credentials_api(&self, username: &str, password: &str) -> bool {
        let prefs = json!({
            "web_ui_username": username,
            "web_ui_password": password,
        });
        let resp = self
            .http
            .post(format!("{}/api/v2/app/setPreferences", self.base_url))
            .header("Referer", &self.base_url)
            .header("Origin", &self.base_url)
            .form(&[("json", prefs.to_string())])
            .send()
            .await;
        matches!(resp, Ok(r) if r.status().is_success())
    }

    async fn ensure_category(&self, category: &str, save_path: &str) -> CoreResult<()> {
        let r1 = self
            .http
            .post(format!("{}/api/v2/torrents/createCategory", self.base_url))
            .header("Referer", &self.base_url)
            .header("Origin", &self.base_url)
            .form(&[("category", category), ("savePath", save_path)])
            .send()
            .await;
        let r2 = self
            .http
            .post(format!("{}/api/v2/torrents/editCategory", self.base_url))
            .header("Referer", &self.base_url)
            .header("Origin", &self.base_url)
            .form(&[("category", category), ("savePath", save_path)])
            .send()
            .await;

        let ok = matches!(r1, Ok(r) if r.status().is_success())
            || matches!(r2, Ok(r) if r.status().is_success());
        if !ok {
            return Err(CoreError::Upstream {
                service: "qbittorrent".to_string(),
                message: format!("failed to configure '{category}' category"),
            });
        }
        Ok(())
    }

    /// Logs into qBittorrent (using configured credentials or falling back to container temp password),
    /// applies save paths + `tun0` VPN binding + Docker subnet whitelist, creates `movies` & `tv`
    /// categories, and ensures WebUI credentials are set (falling back to PBKDF2 in `qBittorrent.conf`
    /// when qBittorrent's WebAPI rejects passwords < 6 characters).
    pub async fn wire_qbit(
        &self,
        install_dir: &Path,
        username: &str,
        password: &str,
        prev_creds: Option<(&str, &str)>,
        vpn_enabled: bool,
        docker: &dyn DockerRunner,
    ) -> CoreResult<()> {
        let mut logged_in = false;
        let mut need_cred_update = false;

        for _ in 0..15 {
            if self.try_login(username, password).await {
                logged_in = true;
                break;
            }
            if let Some((old_u, old_p)) = prev_creds {
                if !old_u.is_empty()
                    && (old_u != username || old_p != password)
                    && self.try_login(old_u, old_p).await
                {
                    logged_in = true;
                    need_cred_update = true;
                    break;
                }
            }
            if let Ok(logs) = docker.container_logs("qbittorrent", 80).await {
                if let Some(temp_pw) = extract_qbit_temp_password(&logs) {
                    if self.try_login("admin", &temp_pw).await {
                        logged_in = true;
                        need_cred_update = true;
                        break;
                    }
                }
            }
            tokio::time::sleep(Duration::from_secs(2)).await;
        }

        if !logged_in {
            return Err(CoreError::Upstream {
                service: "qbittorrent".to_string(),
                message: "Could not log in to qBittorrent WebUI with configured or temporary password".to_string(),
            });
        }

        // 1. Always apply core paths, tun0 VPN kill-switch binding, and Docker subnet whitelist first
        self.apply_core_preferences(vpn_enabled).await?;
        self.ensure_category("movies", "/data/torrents/movies").await?;
        self.ensure_category("movies-imported", "/data/torrents/movies")
            .await?;
        self.ensure_category("tv", "/data/torrents/tv").await?;
        self.ensure_category("tv-imported", "/data/torrents/tv")
            .await?;

        // 2. Apply WebUI username/password (WebAPI first, falling back to PBKDF2 conf injection for <6 char passwords)
        if need_cred_update && !password.is_empty() {
            let api_ok = self.try_set_webui_credentials_api(username, password).await;
            if api_ok {
                if !self.try_login(username, password).await {
                    return Err(CoreError::Upstream {
                        service: "qbittorrent".into(),
                        message: "Could not verify the new WebUI login".into(),
                    });
                }
            } else {
                // Stop container so qBittorrent flushes preferences cleanly and does not overwrite our PBKDF2 hash
                docker.stop_container("qbittorrent").await?;
                patch_qbit_conf_credentials(install_dir, username, password)?;
                docker.start_container("qbittorrent").await?;
                for _ in 0..15 {
                    if self.try_login(username, password).await {
                        return Ok(());
                    }
                    tokio::time::sleep(Duration::from_secs(1)).await;
                }
                return Err(CoreError::Upstream {
                    service: "qbittorrent".to_string(),
                    message: "qBittorrent restarted after PBKDF2 update but login verification timed out".to_string(),
                });
            }
        }
        Ok(())
    }
}

pub fn patch_qbit_conf_credentials(
    install_dir: &Path,
    username: &str,
    password: &str,
) -> CoreResult<()> {
    let conf_path = install_dir.join("config/qbittorrent/qBittorrent/qBittorrent.conf");
    let existing = fs::read_to_string(&conf_path).unwrap_or_default();
    let hash = generate_qbit_pbkdf2(password);

    let mut lines: Vec<String> = Vec::new();
    let mut inserted = false;
    let mut in_preferences = false;

    for raw in existing.lines() {
        let trimmed = raw.trim();
        if trimmed.starts_with('[') && trimmed.ends_with(']') {
            if in_preferences && !inserted {
                lines.push(format!("WebUI\\Username={username}"));
                lines.push(format!("WebUI\\Password_PBKDF2={hash}"));
                inserted = true;
            }
            in_preferences = trimmed.eq_ignore_ascii_case("[Preferences]");
            lines.push(raw.to_string());
            continue;
        }
        if trimmed.starts_with("WebUI\\Username=") || trimmed.starts_with("WebUI\\Password_PBKDF2=") {
            continue;
        }
        lines.push(raw.to_string());
    }

    if !inserted {
        if !in_preferences {
            if !lines.is_empty() && !lines.last().unwrap().is_empty() {
                lines.push(String::new());
            }
            lines.push("[Preferences]".to_string());
        }
        lines.push(format!("WebUI\\Username={username}"));
        lines.push(format!("WebUI\\Password_PBKDF2={hash}"));
    }

    let mut out = lines.join("\n");
    out.push('\n');
    write_private_file(&conf_path, &out)
}

#[derive(Deserialize)]
struct RawQbitTorrent {
    hash: String,
    #[serde(default)]
    name: String,
    #[serde(default)]
    state: String,
    #[serde(default)]
    progress: f64,
    #[serde(default)]
    size: i64,
    #[serde(default)]
    amount_left: i64,
    #[serde(default)]
    dlspeed: i64,
    #[serde(default)]
    eta: i64,
    #[serde(default)]
    downloaded: i64,
    #[serde(default)]
    num_seeds: i64,
    #[serde(default)]
    added_on: i64,
}

#[derive(Deserialize)]
struct RawQbitTracker {
    #[serde(default)]
    url: String,
}

#[derive(Deserialize)]
struct RawQbitPreferences {
    #[serde(default)]
    dl_limit: i64,
    #[serde(default)]
    up_limit: i64,
}

/// Finds tracker URLs corrupted by invisible zero-width Unicode chars
/// (e.g. `\u{200b}` injected into tracker announce URLs) whose cleaned
/// counterpart is not already present on the torrent.
pub fn find_corrupted_trackers(urls: &[String]) -> Vec<String> {
    let existing: std::collections::HashSet<&str> = urls.iter().map(String::as_str).collect();
    let mut cleaned = Vec::new();
    for raw in urls {
        let stripped: String = raw
            .chars()
            .filter(|c| !matches!(c, '\u{200b}' | '\u{200c}' | '\u{200d}' | '\u{feff}'))
            .collect();
        if !stripped.is_empty()
            && stripped != *raw
            && !existing.contains(stripped.as_str())
            && !cleaned.contains(&stripped)
        {
            cleaned.push(stripped);
        }
    }
    cleaned
}

#[async_trait]
impl QbitClient for ReqwestQbitClient {
    async fn list_torrents(&self) -> CoreResult<Vec<QbitTorrentInfo>> {
        let url = format!("{}/api/v2/torrents/info", self.base_url);
        let mut resp = self
            .http
            .get(&url)
            .header("Referer", &self.base_url)
            .send()
            .await
            .map_err(|e| CoreError::Upstream {
                service: "qbittorrent".to_string(),
                message: e.to_string(),
            })?;

        if matches!(resp.status().as_u16(), 401 | 403) {
            if let Some((u, p)) = &self.credentials {
                if self.try_login(u, p).await {
                    resp = self
                        .http
                        .get(&url)
                        .header("Referer", &self.base_url)
                        .send()
                        .await
                        .map_err(|e| CoreError::Upstream {
                            service: "qbittorrent".to_string(),
                            message: e.to_string(),
                        })?;
                }
            }
        }

        if !resp.status().is_success() {
            return Err(CoreError::Upstream {
                service: "qbittorrent".to_string(),
                message: format!("torrents/info HTTP {}", resp.status()),
            });
        }

        let raw: Vec<RawQbitTorrent> = resp.json().await.map_err(|e| CoreError::Upstream {
            service: "qbittorrent".to_string(),
            message: format!("invalid torrents/info JSON: {e}"),
        })?;

        Ok(raw
            .into_iter()
            .map(|t| {
                // qBittorrent uses 8640000 (100 days) as sentinel for infinite/unknown ETA
                let eta = if t.eta >= 0 && t.eta < 8_640_000 {
                    Some(t.eta as u64)
                } else {
                    None
                };
                QbitTorrentInfo {
                    hash: t.hash.to_ascii_lowercase(),
                    name: t.name,
                    state: t.state,
                    progress: t.progress.clamp(0.0, 1.0),
                    size: t.size.max(0) as u64,
                    amount_left: t.amount_left.max(0) as u64,
                    dlspeed: t.dlspeed.max(0) as u64,
                    eta,
                    downloaded: t.downloaded.max(0) as u64,
                    num_seeds: t.num_seeds.max(0) as u64,
                    added_on: t.added_on,
                }
            })
            .collect())
    }

    async fn list_trackers(&self, hash: &str) -> CoreResult<Vec<String>> {
        let url = format!("{}/api/v2/torrents/trackers?hash={hash}", self.base_url);
        let mut resp = self
            .http
            .get(&url)
            .header("Referer", &self.base_url)
            .send()
            .await
            .map_err(|e| CoreError::Upstream {
                service: "qbittorrent".to_string(),
                message: e.to_string(),
            })?;
        if matches!(resp.status().as_u16(), 401 | 403) {
            if let Some((u, p)) = &self.credentials {
                if self.try_login(u, p).await {
                    resp = self
                        .http
                        .get(&url)
                        .header("Referer", &self.base_url)
                        .send()
                        .await
                        .map_err(|e| CoreError::Upstream {
                            service: "qbittorrent".to_string(),
                            message: e.to_string(),
                        })?;
                }
            }
        }
        if !resp.status().is_success() {
            return Ok(vec![]);
        }
        let raw: Vec<RawQbitTracker> = resp.json().await.unwrap_or_default();
        Ok(raw.into_iter().map(|t| t.url).collect())
    }

    async fn add_trackers_and_reannounce(&self, hash: &str, urls: &[String]) -> CoreResult<()> {
        if urls.is_empty() {
            return Ok(());
        }
        let joined = urls.join("\n");
        let _ = self
            .http
            .post(format!("{}/api/v2/torrents/addTrackers", self.base_url))
            .header("Referer", &self.base_url)
            .header("Origin", &self.base_url)
            .form(&[("hash", hash), ("urls", joined.as_str())])
            .send()
            .await;
        let _ = self
            .http
            .post(format!("{}/api/v2/torrents/reannounce", self.base_url))
            .header("Referer", &self.base_url)
            .header("Origin", &self.base_url)
            .form(&[("hashes", hash)])
            .send()
            .await;
        Ok(())
    }

    async fn delete_torrents(&self, hashes: &[String], delete_files: bool) -> CoreResult<()> {
        if hashes.is_empty() {
            return Ok(());
        }
        let joined = hashes.join("|");
        let delete_flag = if delete_files { "true" } else { "false" };
        let url = format!("{}/api/v2/torrents/delete", self.base_url);
        let mut resp = self
            .http
            .post(&url)
            .header("Referer", &self.base_url)
            .header("Origin", &self.base_url)
            .form(&[("hashes", joined.as_str()), ("deleteFiles", delete_flag)])
            .send()
            .await
            .map_err(|e| CoreError::Upstream {
                service: "qbittorrent".to_string(),
                message: e.to_string(),
            })?;
        if matches!(resp.status().as_u16(), 401 | 403) {
            if let Some((u, p)) = &self.credentials {
                if self.try_login(u, p).await {
                    resp = self
                        .http
                        .post(&url)
                        .header("Referer", &self.base_url)
                        .header("Origin", &self.base_url)
                        .form(&[("hashes", joined.as_str()), ("deleteFiles", delete_flag)])
                        .send()
                        .await
                        .map_err(|e| CoreError::Upstream {
                            service: "qbittorrent".to_string(),
                            message: e.to_string(),
                        })?;
                }
            }
        }
        if !resp.status().is_success() {
            let st = resp.status();
            let text = resp.text().await.unwrap_or_default();
            return Err(CoreError::Upstream {
                service: "qbittorrent".to_string(),
                message: format!("torrents/delete HTTP {st}: {text}"),
            });
        }
        Ok(())
    }

    async fn ensure_category(&self, category: &str, save_path: &str) -> CoreResult<()> {
        let create_url = format!("{}/api/v2/torrents/createCategory", self.base_url);
        let edit_url = format!("{}/api/v2/torrents/editCategory", self.base_url);
        let mut r1 = self
            .http
            .post(&create_url)
            .header("Referer", &self.base_url)
            .header("Origin", &self.base_url)
            .form(&[("category", category), ("savePath", save_path)])
            .send()
            .await;
        if matches!(&r1, Ok(r) if matches!(r.status().as_u16(), 401 | 403)) {
            if let Some((u, p)) = &self.credentials {
                if self.try_login(u, p).await {
                    r1 = self
                        .http
                        .post(&create_url)
                        .header("Referer", &self.base_url)
                        .header("Origin", &self.base_url)
                        .form(&[("category", category), ("savePath", save_path)])
                        .send()
                        .await;
                }
            }
        }
        if matches!(&r1, Ok(r) if r.status().is_success()) {
            return Ok(());
        }
        let r2 = self
            .http
            .post(&edit_url)
            .header("Referer", &self.base_url)
            .header("Origin", &self.base_url)
            .form(&[("category", category), ("savePath", save_path)])
            .send()
            .await;
        if matches!(&r2, Ok(r) if r.status().is_success()) {
            return Ok(());
        }
        Err(CoreError::Upstream {
            service: "qbittorrent".to_string(),
            message: format!("failed to configure '{category}' category"),
        })
    }

    async fn set_category(&self, hashes: &[String], category: &str) -> CoreResult<()> {
        if hashes.is_empty() {
            return Ok(());
        }
        let joined = hashes.join("|");
        let url = format!("{}/api/v2/torrents/setCategory", self.base_url);
        let mut resp = self
            .http
            .post(&url)
            .header("Referer", &self.base_url)
            .header("Origin", &self.base_url)
            .form(&[("hashes", joined.as_str()), ("category", category)])
            .send()
            .await
            .map_err(|e| CoreError::Upstream {
                service: "qbittorrent".to_string(),
                message: e.to_string(),
            })?;
        if matches!(resp.status().as_u16(), 401 | 403) {
            if let Some((u, p)) = &self.credentials {
                if self.try_login(u, p).await {
                    resp = self
                        .http
                        .post(&url)
                        .header("Referer", &self.base_url)
                        .header("Origin", &self.base_url)
                        .form(&[("hashes", joined.as_str()), ("category", category)])
                        .send()
                        .await
                        .map_err(|e| CoreError::Upstream {
                            service: "qbittorrent".to_string(),
                            message: e.to_string(),
                        })?;
                }
            }
        }
        if !resp.status().is_success() {
            let st = resp.status();
            let text = resp.text().await.unwrap_or_default();
            return Err(CoreError::Upstream {
                service: "qbittorrent".to_string(),
                message: format!("torrents/setCategory HTTP {st}: {text}"),
            });
        }
        Ok(())
    }

    async fn get_transfer_limits(&self) -> CoreResult<TransferLimits> {
        let url = format!("{}/api/v2/app/preferences", self.base_url);
        let mut resp = self
            .http
            .get(&url)
            .header("Referer", &self.base_url)
            .send()
            .await
            .map_err(|e| CoreError::Upstream {
                service: "qbittorrent".to_string(),
                message: e.to_string(),
            })?;
        if matches!(resp.status().as_u16(), 401 | 403) {
            if let Some((u, p)) = &self.credentials {
                if self.try_login(u, p).await {
                    resp = self
                        .http
                        .get(&url)
                        .header("Referer", &self.base_url)
                        .send()
                        .await
                        .map_err(|e| CoreError::Upstream {
                            service: "qbittorrent".to_string(),
                            message: e.to_string(),
                        })?;
                }
            }
        }
        if !resp.status().is_success() {
            return Err(CoreError::Upstream {
                service: "qbittorrent".to_string(),
                message: format!("app/preferences HTTP {}", resp.status()),
            });
        }
        let prefs: RawQbitPreferences = resp.json().await.map_err(|e| CoreError::Upstream {
            service: "qbittorrent".to_string(),
            message: format!("invalid app/preferences JSON: {e}"),
        })?;
        Ok(TransferLimits {
            download_bytes_per_sec: prefs.dl_limit.max(0) as u64,
            upload_bytes_per_sec: prefs.up_limit.max(0) as u64,
        })
    }

    async fn set_transfer_limits(&self, limits: TransferLimits) -> CoreResult<()> {
        let payload = json!({
            "dl_limit": limits.download_bytes_per_sec,
            "up_limit": limits.upload_bytes_per_sec,
        });
        let encoded = payload.to_string();
        let url = format!("{}/api/v2/app/setPreferences", self.base_url);
        let mut resp = self
            .http
            .post(&url)
            .header("Referer", &self.base_url)
            .header("Origin", &self.base_url)
            .form(&[("json", encoded.as_str())])
            .send()
            .await
            .map_err(|e| CoreError::Upstream {
                service: "qbittorrent".to_string(),
                message: e.to_string(),
            })?;
        if matches!(resp.status().as_u16(), 401 | 403) {
            if let Some((u, p)) = &self.credentials {
                if self.try_login(u, p).await {
                    resp = self
                        .http
                        .post(&url)
                        .header("Referer", &self.base_url)
                        .header("Origin", &self.base_url)
                        .form(&[("json", encoded.as_str())])
                        .send()
                        .await
                        .map_err(|e| CoreError::Upstream {
                            service: "qbittorrent".to_string(),
                            message: e.to_string(),
                        })?;
                }
            }
        }
        if !resp.status().is_success() {
            let st = resp.status();
            let text = resp.text().await.unwrap_or_default();
            return Err(CoreError::Upstream {
                service: "qbittorrent".to_string(),
                message: format!("setPreferences HTTP {st}: {text}"),
            });
        }
        Ok(())
    }
}

pub fn extract_qbit_temp_password(logs: &str) -> Option<String> {
    let mut latest = None;
    for line in logs.lines() {
        if let Some((_, rhs)) = line.split_once("temporary password is provided for this session:") {
            let pw = rhs.trim();
            if !pw.is_empty() {
                latest = Some(pw.to_string());
            }
        }
    }
    latest
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generates_valid_qbit_pbkdf2_format() {
        let h = generate_qbit_pbkdf2("testpass");
        assert!(h.starts_with("@ByteArray("));
        assert!(h.ends_with(')'));
        assert!(h.contains(':'));
    }

    #[test]
    fn extracts_latest_qbit_temp_password() {
        let logs = "A temporary password is provided for this session: abc123XYZ\n\
                    A temporary password is provided for this session: final999\n";
        assert_eq!(extract_qbit_temp_password(logs).as_deref(), Some("final999"));
    }

    #[test]
    fn detects_zero_width_corrupted_tracker_urls() {
        let urls = vec![
            "udp://tracker.example:6969/announ\u{200b}ce".to_string(),
            "udp://healthy.example:6969/announce".to_string(),
            "udp://already.fixed:6969/announ\u{200c}ce".to_string(),
            "udp://already.fixed:6969/announce".to_string(),
        ];
        assert_eq!(
            find_corrupted_trackers(&urls),
            vec!["udp://tracker.example:6969/announce".to_string()]
        );
    }
}
