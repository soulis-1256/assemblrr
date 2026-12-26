use std::time::Duration;

use reqwest::Client;
use serde_json::{json, Value};

use crate::error::{CoreError, CoreResult};
use crate::services::traits::ArrQualityProfile;

pub struct ReqwestSeerrClient {
    http: Client,
    base_url: String,
}

impl ReqwestSeerrClient {
    pub fn new(base_url: impl Into<String>) -> Self {
        let http = Client::builder()
            .cookie_store(true)
            .timeout(Duration::from_secs(20))
            .build()
            .unwrap_or_else(|_| Client::new());
        Self {
            http,
            base_url: base_url.into().trim_end_matches('/').to_string(),
        }
    }

    pub async fn wait_ready(&self) -> CoreResult<Value> {
        let url = format!("{}/api/v1/settings/public", self.base_url);
        for _ in 0..40 {
            if let Ok(resp) = self.http.get(&url).send().await {
                if resp.status().is_success() {
                    if let Ok(body) = resp.json::<Value>().await {
                        return Ok(body);
                    }
                }
            }
            tokio::time::sleep(Duration::from_secs(2)).await;
        }
        Err(CoreError::Upstream {
            service: "seerr".to_string(),
            message: "Seerr API did not become ready in time".to_string(),
        })
    }

    async fn auth_jellyfin(
        &self,
        username: &str,
        password: &str,
        include_server: bool,
    ) -> CoreResult<Value> {
        let payload = if include_server {
            json!({
                "username": username,
                "password": password,
                "hostname": "jellyfin",
                "port": 8096,
                "useSsl": false,
                "urlBase": "",
                "email": "",
                "serverType": 2,
            })
        } else {
            json!({
                "username": username,
                "password": password,
            })
        };

        let resp = self
            .http
            .post(format!("{}/api/v1/auth/jellyfin", self.base_url))
            .json(&payload)
            .send()
            .await
            .map_err(|e| CoreError::Upstream {
                service: "seerr".to_string(),
                message: e.to_string(),
            })?;
        let status = resp.status();
        let text = resp.text().await.unwrap_or_default();
        let body: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
        if !status.is_success() {
            let msg = body
                .get("message")
                .or_else(|| body.get("error"))
                .and_then(Value::as_str)
                .unwrap_or(&text);
            return Err(CoreError::Upstream {
                service: "seerr".to_string(),
                message: format!("Jellyfin auth HTTP {status}: {}", msg.chars().take(200).collect::<String>()),
            });
        }
        if let Some(err) = body.get("error").and_then(Value::as_str) {
            if !err.to_ascii_lowercase().contains("already configured") {
                return Err(CoreError::Upstream {
                    service: "seerr".to_string(),
                    message: format!("Jellyfin auth error: {err}"),
                });
            }
        }
        Ok(body)
    }

    async fn existing_service_id(&self, service_type: &str) -> CoreResult<Option<u64>> {
        let resp = self
            .http
            .get(format!("{}/api/v1/settings/{service_type}", self.base_url))
            .send()
            .await
            .map_err(|e| CoreError::Upstream {
                service: "seerr".to_string(),
                message: e.to_string(),
            })?;
        if !resp.status().is_success() {
            return Ok(None);
        }
        let items: Vec<Value> = resp.json().await.unwrap_or_default();
        Ok(items
            .first()
            .and_then(|item| item.get("id"))
            .and_then(Value::as_u64))
    }

    async fn connect_arr_service(
        &self,
        service_type: &str,
        port: u16,
        api_key: &str,
        profile: &ArrQualityProfile,
        active_directory: &str,
    ) -> CoreResult<()> {
        let existing_id = self.existing_service_id(service_type).await?;
        let payload = build_seerr_arr_payload(
            service_type,
            port,
            api_key,
            profile.id,
            &profile.name,
            active_directory,
        );

        let resp = if let Some(id) = existing_id {
            self.http
                .put(format!(
                    "{}/api/v1/settings/{service_type}/{id}",
                    self.base_url
                ))
                .json(&payload)
                .send()
                .await
        } else {
            self.http
                .post(format!("{}/api/v1/settings/{service_type}", self.base_url))
                .json(&payload)
                .send()
                .await
        }
        .map_err(|e| CoreError::Upstream {
            service: "seerr".to_string(),
            message: e.to_string(),
        })?;

        if !resp.status().is_success() {
            let status = resp.status();
            let text = resp.text().await.unwrap_or_default();
            return Err(CoreError::Upstream {
                service: "seerr".to_string(),
                message: format!(
                    "failed to configure {service_type} (HTTP {status}): {}",
                    text.chars().take(200).collect::<String>()
                ),
            });
        }
        Ok(())
    }

    /// Initializes Seerr against Jellyfin (if uninitialized), opens an authenticated
    /// session, and connects or updates Radarr and Sonarr with the active TRaSH profiles.
    pub async fn wire_seerr(
        &self,
        username: &str,
        password: &str,
        radarr: Option<(&str, &ArrQualityProfile)>,
        sonarr: Option<(&str, &ArrQualityProfile)>,
    ) -> CoreResult<()> {
        let public = self.wait_ready().await?;
        let initialized = public
            .get("initialized")
            .and_then(Value::as_bool)
            .unwrap_or(false);

        if initialized {
            if self.auth_jellyfin(username, password, false).await.is_err() {
                self.auth_jellyfin(username, password, true).await?;
            }
        } else {
            if let Err(first_err) = self.auth_jellyfin(username, password, true).await {
                // If Seerr already bound Jellyfin on an earlier partial attempt, retry plain login.
                if self.auth_jellyfin(username, password, false).await.is_err() {
                    return Err(first_err);
                }
            }
            let init_resp = self
                .http
                .post(format!("{}/api/v1/settings/initialize", self.base_url))
                .json(&json!({}))
                .send()
                .await
                .map_err(|e| CoreError::Upstream {
                    service: "seerr".to_string(),
                    message: e.to_string(),
                })?;
            if !init_resp.status().is_success() {
                let status = init_resp.status();
                let text = init_resp.text().await.unwrap_or_default();
                return Err(CoreError::Upstream {
                    service: "seerr".to_string(),
                    message: format!(
                        "failed to finalize Seerr setup (HTTP {status}): {}",
                        text.chars().take(200).collect::<String>()
                    ),
                });
            }
        }

        if let Some((api_key, profile)) = radarr {
            self.connect_arr_service("radarr", 7878, api_key, profile, "/data/media/movies")
                .await?;
        }
        if let Some((api_key, profile)) = sonarr {
            self.connect_arr_service("sonarr", 8989, api_key, profile, "/data/media/tv")
                .await?;
        }

        Ok(())
    }
}

/// Builds a single-instance Radarr or Sonarr server payload for Seerr.
///
/// Single-instance setup uses `is4k = false`: Seerr treats `is4k = true` as a
/// secondary 4K-only server and rejects default requests when no non-4K server
/// exists; actual 4K quality is governed by `activeProfileName`.
pub fn build_seerr_arr_payload(
    service_type: &str,
    port: u16,
    api_key: &str,
    profile_id: u64,
    profile_name: &str,
    active_directory: &str,
) -> Value {
    let display_name = match service_type {
        "radarr" => "Radarr",
        "sonarr" => "Sonarr",
        other => other,
    };
    let mut payload = json!({
        "name": display_name,
        "hostname": service_type,
        "port": port,
        "apiKey": api_key,
        "useSsl": false,
        "baseUrl": "",
        "isDefault": true,
        "is4k": false,
        "minimumAvailability": "released",
        "syncEnabled": true,
        "activeProfileId": profile_id,
        "activeProfileName": profile_name,
        "activeDirectory": active_directory,
        "tags": [],
    });
    if service_type == "sonarr" {
        if let Some(obj) = payload.as_object_mut() {
            obj.insert("enableSeasonFolders".into(), json!(true));
        }
    }
    payload
}

/// Picks the target quality profile for Seerr, matching Recyclarr's promoted profile first.
pub fn resolve_seerr_profile(
    profiles: &[ArrQualityProfile],
    preferred: &str,
    fallback: &str,
) -> Option<ArrQualityProfile> {
    profiles
        .iter()
        .find(|p| p.name.eq_ignore_ascii_case(preferred))
        .or_else(|| {
            profiles
                .iter()
                .find(|p| p.name.eq_ignore_ascii_case(fallback))
        })
        .or_else(|| profiles.iter().find(|p| p.id == 1))
        .or_else(|| profiles.first())
        .cloned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_radarr_and_sonarr_payloads_with_single_instance_flags() {
        let radarr = build_seerr_arr_payload(
            "radarr",
            7878,
            "r-key",
            1,
            "assemblrr 4K Bluray + WEB",
            "/data/media/movies",
        );
        assert_eq!(radarr["name"], "Radarr");
        assert_eq!(radarr["isDefault"], true);
        assert_eq!(radarr["is4k"], false);
        assert_eq!(radarr["activeDirectory"], "/data/media/movies");
        assert!(radarr.get("enableSeasonFolders").is_none());

        let sonarr = build_seerr_arr_payload(
            "sonarr",
            8989,
            "s-key",
            1,
            "assemblrr 4K WEB",
            "/data/media/tv",
        );
        assert_eq!(sonarr["name"], "Sonarr");
        assert_eq!(sonarr["enableSeasonFolders"], true);
        assert_eq!(sonarr["activeDirectory"], "/data/media/tv");
    }

    #[test]
    fn resolves_seerr_profile_by_preference_then_fallback_then_id_one() {
        let profiles = vec![
            ArrQualityProfile {
                id: 1,
                name: "assemblrr 4K Bluray + WEB".into(),
            },
            ArrQualityProfile {
                id: 4,
                name: "HD-1080p".into(),
            },
        ];
        assert_eq!(
            resolve_seerr_profile(&profiles, "assemblrr 4K Bluray + WEB", "Ultra-HD")
                .unwrap()
                .id,
            1
        );
        assert_eq!(
            resolve_seerr_profile(&profiles, "Missing", "HD-1080p")
                .unwrap()
                .id,
            4
        );
        assert_eq!(
            resolve_seerr_profile(&profiles, "Missing", "Also Missing")
                .unwrap()
                .id,
            1
        );
    }
}
