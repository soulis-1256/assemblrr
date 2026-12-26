use std::fs;
use std::path::Path;
use std::time::Duration;

use reqwest::Client;
use serde_json::Value;

use crate::config::{read_trimmed_file, write_private_file};
use crate::error::{CoreError, CoreResult};

#[derive(Debug, Clone)]
pub struct UsenetServerParams<'a> {
    pub host: &'a str,
    pub port: u16,
    pub ssl: bool,
    pub username: &'a str,
    pub password: &'a str,
    pub connections: u16,
}

/// Extracts `api_key` from `sabnzbd.ini` (handles `api_key = xxx` or `api_key=xxx`).
pub fn extract_sabnzbd_api_key(ini_contents: &str) -> Option<String> {
    for line in ini_contents.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') || trimmed.starts_with(';') {
            continue;
        }
        let Some((key, val)) = trimmed.split_once('=') else {
            continue;
        };
        if key.trim().eq_ignore_ascii_case("api_key") {
            let cleaned = val.trim().trim_matches('"').trim_matches('\'').trim();
            if !cleaned.is_empty() {
                return Some(cleaned.to_string());
            }
        }
    }
    None
}

/// Reads the SABnzbd API key from `config/sabnzbd/sabnzbd.ini` (falling back to `secrets/sabnzbd_api_key.txt`).
pub fn read_sabnzbd_api_key(install_dir: &Path) -> Option<String> {
    let ini_path = install_dir.join("config/sabnzbd/sabnzbd.ini");
    if let Ok(raw) = fs::read_to_string(&ini_path) {
        if let Some(key) = extract_sabnzbd_api_key(&raw) {
            return Some(key);
        }
    }
    read_trimmed_file(&install_dir.join("secrets/sabnzbd_api_key.txt"))
}

/// Pre-seeds `config/sabnzbd/sabnzbd.ini` before first start with host whitelist,
/// login credentials, hardlink-friendly Usenet paths, and movies/tv categories.
/// Never overwrites an already-initialized `sabnzbd.ini`.
pub fn write_sabnzbd_preconf(install_dir: &Path, username: &str, password: &str) -> CoreResult<()> {
    let ini_dir = install_dir.join("config/sabnzbd");
    let ini_path = ini_dir.join("sabnzbd.ini");
    fs::create_dir_all(&ini_dir)?;
    if ini_path.exists() {
        return Ok(());
    }

    let content = format!(
        "__version__ = 19\n\
         [misc]\n\
         host = 0.0.0.0\n\
         port = 8080\n\
         host_whitelist = sabnzbd, localhost, 127.0.0.1\n\
         username = {username}\n\
         password = {password}\n\
         download_dir = /data/usenet/incomplete\n\
         complete_dir = /data/usenet/complete\n\
         permissions = 755\n\
         [categories]\n\
         [[*]]\n\
         name = *\n\
         order = 0\n\
         pp = 3\n\
         script = None\n\
         priority = 0\n\
         [[movies]]\n\
         name = movies\n\
         order = 1\n\
         dir = /data/usenet/complete/movies\n\
         pp = 3\n\
         script = Default\n\
         priority = -100\n\
         [[tv]]\n\
         name = tv\n\
         order = 2\n\
         dir = /data/usenet/complete/tv\n\
         pp = 3\n\
         script = Default\n\
         priority = -100\n"
    );
    write_private_file(&ini_path, &content)?;
    Ok(())
}

pub struct ReqwestSabnzbdClient {
    http: Client,
    base_url: String,
    api_key: String,
}

impl ReqwestSabnzbdClient {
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
        for _ in 0..30 {
            let resp = self
                .http
                .get(format!("{}/api", self.base_url))
                .query(&[
                    ("mode", "version"),
                    ("output", "json"),
                    ("apikey", self.api_key.as_str()),
                ])
                .send()
                .await;
            if let Ok(r) = resp {
                if r.status().is_success() {
                    if let Ok(v) = r.json::<Value>().await {
                        if v.get("version")
                            .and_then(Value::as_str)
                            .is_some_and(|s| !s.trim().is_empty())
                        {
                            return Ok(());
                        }
                    }
                }
            }
            tokio::time::sleep(Duration::from_secs(2)).await;
        }
        Err(CoreError::Upstream {
            service: "sabnzbd".to_string(),
            message: "SABnzbd API did not become ready in time".to_string(),
        })
    }

    async fn call_api(&self, params: &[(&str, &str)]) -> CoreResult<Value> {
        let mut query = Vec::with_capacity(params.len() + 2);
        query.extend_from_slice(params);
        query.push(("output", "json"));
        query.push(("apikey", self.api_key.as_str()));

        let resp = self
            .http
            .get(format!("{}/api", self.base_url))
            .query(&query)
            .send()
            .await
            .map_err(|e| CoreError::Upstream {
                service: "sabnzbd".to_string(),
                message: e.to_string(),
            })?;
        let status = resp.status();
        let text = resp.text().await.unwrap_or_default();
        if !status.is_success() {
            return Err(CoreError::Upstream {
                service: "sabnzbd".to_string(),
                message: format!("HTTP {status}: {}", text.chars().take(200).collect::<String>()),
            });
        }
        let body: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
        if body.get("status").and_then(Value::as_bool) == Some(false) {
            let msg = body
                .get("error")
                .and_then(Value::as_str)
                .unwrap_or("API rejected request");
            return Err(CoreError::Upstream {
                service: "sabnzbd".to_string(),
                message: msg.to_string(),
            });
        }
        Ok(body)
    }

    pub async fn set_misc(&self, keyword: &str, value: &str) -> CoreResult<()> {
        self.call_api(&[
            ("mode", "set_config"),
            ("section", "misc"),
            ("keyword", keyword),
            ("value", value),
        ])
        .await?;
        Ok(())
    }

    pub async fn set_category(&self, name: &str, dir: &str) -> CoreResult<()> {
        self.call_api(&[
            ("mode", "set_config"),
            ("section", "categories"),
            ("name", name),
            ("dir", dir),
            ("pp", "3"),
        ])
        .await?;
        Ok(())
    }

    pub async fn set_nntp_server(&self, nntp: &UsenetServerParams<'_>) -> CoreResult<()> {
        let port = nntp.port.to_string();
        let ssl = if nntp.ssl { "1" } else { "0" };
        let conn = nntp.connections.max(1).to_string();
        self.call_api(&[
            ("mode", "set_config"),
            ("section", "servers"),
            ("name", nntp.host),
            ("host", nntp.host),
            ("port", &port),
            ("ssl", ssl),
            ("username", nntp.username),
            ("password", nntp.password),
            ("connections", &conn),
            ("enable", "1"),
        ])
        .await?;
        Ok(())
    }

    /// Configures SABnzbd folders, whitelist, auth credentials, movies/tv categories,
    /// and optional NNTP server settings.
    pub async fn wire_sabnzbd(
        &self,
        username: &str,
        password: &str,
        nntp: Option<UsenetServerParams<'_>>,
    ) -> CoreResult<()> {
        self.wait_ready().await?;
        self.set_misc("host_whitelist", "sabnzbd, localhost, 127.0.0.1")
            .await?;
        self.set_misc("download_dir", "/data/usenet/incomplete")
            .await?;
        self.set_misc("complete_dir", "/data/usenet/complete")
            .await?;
        if !username.trim().is_empty() && !password.is_empty() {
            self.set_misc("username", username).await?;
            self.set_misc("password", password).await?;
        }
        self.set_category("movies", "/data/usenet/complete/movies")
            .await?;
        self.set_category("tv", "/data/usenet/complete/tv").await?;

        if let Some(server) = nntp {
            if !server.host.trim().is_empty() {
                self.set_nntp_server(&server).await?;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn extracts_sabnzbd_api_key_from_ini() {
        let ini = "\
[misc]
# api_key = commented_out
host = 0.0.0.0
api_key = abc123def456\r
nzb_key = ignored
";
        assert_eq!(
            extract_sabnzbd_api_key(ini).as_deref(),
            Some("abc123def456")
        );
        assert_eq!(extract_sabnzbd_api_key("api_key =   \n"), None);
    }

    #[test]
    fn preconf_writes_once_and_preserves_existing_ini() {
        let dir = tempdir().unwrap();
        write_sabnzbd_preconf(dir.path(), "alex", "s3cr3t").unwrap();
        let ini_path = dir.path().join("config/sabnzbd/sabnzbd.ini");
        let first = fs::read_to_string(&ini_path).unwrap();
        assert!(first.contains("username = alex"));
        assert!(first.contains("complete_dir = /data/usenet/complete"));
        assert!(first.contains("[[movies]]"));
        assert!(first.contains("[[tv]]"));

        fs::write(&ini_path, "custom = preserved\napi_key = keepme\n").unwrap();
        write_sabnzbd_preconf(dir.path(), "other", "changed").unwrap();
        let after = fs::read_to_string(&ini_path).unwrap();
        assert_eq!(after, "custom = preserved\napi_key = keepme\n");
        assert_eq!(
            read_sabnzbd_api_key(dir.path()).as_deref(),
            Some("keepme")
        );
    }
}
