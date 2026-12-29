use std::collections::HashMap;
use std::time::Duration;

use assemblrr_protocol::{MediaSegment, PlaybackEventState};
use async_trait::async_trait;
use reqwest::Client;
use serde::Deserialize;
use serde_json::{json, Value};

use crate::docker::DockerRunner;
use crate::error::{CoreError, CoreResult};
use crate::services::traits::{
    parse_provider_u64, JellyfinAuthSession, JellyfinChapter, JellyfinClient, JellyfinItemDetail,
    JellyfinLibraryItem, JellyfinMediaStream, JellyfinPlaybackReport, JellyfinTrickplayMeta,
    JellyfinUserInfo,
};
pub use crate::services::traits::LibraryScanStatus;

fn sanitize_mediabrowser_attr(raw: &str, fallback: &str) -> String {
    let cleaned: String = raw
        .trim()
        .chars()
        .filter(|c| !c.is_control() && *c != '"' && *c != ',' && *c != '\\')
        .take(80)
        .collect();
    if cleaned.is_empty() {
        fallback.to_string()
    } else {
        cleaned
    }
}

/// Builds a Jellyfin 12.4+ compliant `Authorization: MediaBrowser ...` header
/// for a specific device identity so concurrent clients do not overwrite each
/// other's Jellyfin session tokens.
pub fn build_mediabrowser_header_for_device(
    device_id: &str,
    device_name: &str,
    token: Option<&str>,
) -> String {
    let dev_id = sanitize_mediabrowser_attr(device_id, "assemblrr-v2");
    let dev_name = sanitize_mediabrowser_attr(device_name, "assemblrr-daemon");
    match token.map(str::trim).filter(|t| !t.is_empty()) {
        Some(tok) => format!(
            "MediaBrowser Client=\"assemblrr\", Device=\"{dev_name}\", DeviceId=\"{dev_id}\", Version=\"2.0\", Token=\"{tok}\""
        ),
        None => format!(
            "MediaBrowser Client=\"assemblrr\", Device=\"{dev_name}\", DeviceId=\"{dev_id}\", Version=\"2.0\""
        ),
    }
}

/// Builds the Jellyfin 12.4+ compliant `Authorization: MediaBrowser ...` header.
///
/// Legacy `X-Emby-Token` headers are never used.
pub fn build_mediabrowser_header(token: Option<&str>) -> String {
    build_mediabrowser_header_for_device("assemblrr-v2", "assemblrr-daemon", token)
}

pub struct ReqwestJellyfinClient {
    http: Client,
    base_url: String,
}

impl ReqwestJellyfinClient {
    pub fn new(base_url: impl Into<String>) -> Self {
        let http = Client::builder()
            .timeout(Duration::from_secs(15))
            .build()
            .unwrap_or_else(|_| Client::new());
        Self {
            http,
            base_url: base_url.into().trim_end_matches('/').to_string(),
        }
    }

    async fn get_json<T: for<'de> Deserialize<'de>>(
        &self,
        path: &str,
        token: Option<&str>,
    ) -> CoreResult<T> {
        let url = format!("{}{}", self.base_url, path);
        let resp = self
            .http
            .get(&url)
            .header("Authorization", build_mediabrowser_header(token))
            .send()
            .await
            .map_err(|e| CoreError::Upstream {
                service: "jellyfin".to_string(),
                message: e.to_string(),
            })?;
        if resp.status().as_u16() == 401 {
            return Err(CoreError::Unauthorized("Jellyfin token rejected".to_string()));
        }
        if resp.status().as_u16() == 404 {
            return Err(CoreError::NotFound(format!("Jellyfin item not found: {path}")));
        }
        if !resp.status().is_success() {
            let status = resp.status();
            let body = resp.text().await.unwrap_or_default();
            return Err(CoreError::Upstream {
                service: "jellyfin".to_string(),
                message: format!("HTTP {status}: {}", body.chars().take(200).collect::<String>()),
            });
        }
        resp.json::<T>().await.map_err(|e| CoreError::Upstream {
            service: "jellyfin".to_string(),
            message: format!("invalid JSON: {e}"),
        })
    }

    /// A scan covers changes made before its start. Changes during a scan
    /// may need a second pass even if the task finished successfully.
    pub async fn library_scan_status(&self, token: &str) -> CoreResult<LibraryScanStatus> {
        let tasks: Vec<RawScheduledTask> = self.get_json("/ScheduledTasks", Some(token)).await?;
        let task = tasks
            .into_iter()
            .find(|t| t.key.as_deref() == Some("RefreshLibrary"))
            .ok_or_else(|| CoreError::NotFound("Jellyfin RefreshLibrary task".into()))?;
        task.scan_status()
    }

    /// Completes first-boot Jellyfin 12.4+ startup wizard using the exact proven
    /// `GET /Startup/FirstUser` -> `POST /Startup/Configuration` -> `POST /Startup/User` ->
    /// `POST /Startup/Complete` flow, then ensures Movies + TV Shows libraries, subtitle
    /// preference, API key, and GPU hardware transcoding are configured.
    ///
    /// On reconfigure (when the wizard is already complete), if the new credentials return 401,
    /// seamlessly authenticates via `prev_creds` or an existing valid admin `prev_api_key` to
    /// update the Jellyfin user's credentials in place instead of failing.
    #[allow(clippy::too_many_arguments)]
    pub async fn wire_initial_setup(
        &self,
        username: &str,
        password: &str,
        prev_creds: Option<(&str, &str)>,
        prev_api_key: Option<&str>,
        subtitle_lang: &str,
        gpu_transcoding: &str,
        docker: &dyn DockerRunner,
    ) -> CoreResult<(String, Vec<String>)> {
        let pub_info: RawPublicInfo = self.get_json("/System/Info/Public", None).await?;
        if !pub_info.startup_wizard_completed.unwrap_or(false) {
            // CRITICAL (Jellyfin 12.4+): GET /Startup/FirstUser must succeed with a non-empty
            // Name BEFORE POST /Startup/User, because FirstUser initializes the seed admin row.
            let mut first_user_ready = false;
            for _ in 0..20 {
                if let Ok(fu) = self.get_json::<RawFirstUser>("/Startup/FirstUser", None).await {
                    if fu.name.as_deref().map(|s| !s.trim().is_empty()).unwrap_or(false) {
                        first_user_ready = true;
                        break;
                    }
                }
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
            if !first_user_ready {
                return Err(CoreError::Upstream {
                    service: "jellyfin".to_string(),
                    message: "Jellyfin /Startup/FirstUser did not initialize in time".to_string(),
                });
            }

            let cfg_resp = self
                .http
                .post(format!("{}/Startup/Configuration", self.base_url))
                .json(&json!({
                    "UICulture": "en-US",
                    "MetadataCountryCode": "US",
                    "PreferredMetadataLanguage": "en",
                }))
                .send()
                .await
                .map_err(|e| CoreError::Upstream {
                    service: "jellyfin".to_string(),
                    message: format!("POST /Startup/Configuration failed: {e}"),
                })?;
            if !cfg_resp.status().is_success() {
                return Err(CoreError::Upstream {
                    service: "jellyfin".to_string(),
                    message: format!("POST /Startup/Configuration HTTP {}", cfg_resp.status()),
                });
            }

            let user_resp = self
                .http
                .post(format!("{}/Startup/User", self.base_url))
                .json(&json!({
                    "Name": username,
                    "Password": password,
                    "EnableAutoLogin": false,
                }))
                .send()
                .await
                .map_err(|e| CoreError::Upstream {
                    service: "jellyfin".to_string(),
                    message: format!("POST /Startup/User failed: {e}"),
                })?;
            if !user_resp.status().is_success() {
                let st = user_resp.status();
                return Err(CoreError::Upstream {
                    service: "jellyfin".to_string(),
                    message: format!("POST /Startup/User HTTP {st}"),
                });
            }

            let done_resp = self
                .http
                .post(format!("{}/Startup/Complete", self.base_url))
                .header("Content-Type", "application/json")
                .send()
                .await
                .map_err(|e| CoreError::Upstream {
                    service: "jellyfin".to_string(),
                    message: format!("POST /Startup/Complete failed: {e}"),
                })?;
            if !done_resp.status().is_success() {
                return Err(CoreError::Upstream {
                    service: "jellyfin".to_string(),
                    message: format!("POST /Startup/Complete HTTP {}", done_resp.status()),
                });
            }

            tokio::time::sleep(Duration::from_secs(2)).await;
        }

        let session = self
            .authenticate_or_sync_credentials(username, password, prev_creds, prev_api_key)
            .await?;
        let auth = build_mediabrowser_header(Some(&session.access_token));

        let existing: Vec<RawVirtualFolder> = self
            .get_json("/Library/VirtualFolders", Some(&session.access_token))
            .await?;

        for (name, ctype, path) in [
            ("Movies", "movies", "/data/media/movies"),
            ("TV Shows", "tvshows", "/data/media/tv"),
        ] {
            let already = existing.iter().any(|f| {
                f.name.as_deref() == Some(name)
                    && f.locations
                        .as_ref()
                        .map(|locs| locs.iter().any(|l| l == path))
                        .unwrap_or(false)
            });
            if !already {
                let enc_name = urlencoding::encode(name);
                let url = format!(
                    "{}/Library/VirtualFolders?name={enc_name}&collectionType={ctype}&paths={path}&refreshProgress=0",
                    self.base_url
                );
                let resp = self
                    .http
                    .post(url)
                    .header("Authorization", &auth)
                    .header("Content-Type", "application/json")
                    .send()
                    .await
                    .map_err(|e| CoreError::Upstream {
                        service: "jellyfin".to_string(),
                        message: format!("add library {name} failed: {e}"),
                    })?;
                if !resp.status().is_success() {
                    return Err(CoreError::Upstream {
                        service: "jellyfin".to_string(),
                        message: format!("add library {name} HTTP {}", resp.status()),
                    });
                }
            }
        }

        // Configure user subtitle preference (Always + ISO 639-2/T language)
        let mut warnings = Vec::new();
        if let Err(e) = self
            .configure_subtitle_preference(&session.user_id, &session.access_token, subtitle_lang)
            .await
        {
            warnings.push(format!("Jellyfin subtitle preferences: {e}"));
        }

        // Reuse or create "assemblrr" API key
        let keys: RawAuthKeys = self
            .get_json("/Auth/Keys", Some(&session.access_token))
            .await?;
        let api_key = if let Some(existing_key) = keys
            .items
            .iter()
            .find(|k| k.app_name.as_deref() == Some("assemblrr"))
            .and_then(|k| k.access_token.clone())
        {
            existing_key
        } else {
            let key_resp = self
                .http
                .post(format!("{}/Auth/Keys?app=assemblrr", self.base_url))
                .header("Authorization", &auth)
                .send()
                .await
                .map_err(|e| CoreError::Upstream {
                    service: "jellyfin".to_string(),
                    message: format!("create API key failed: {e}"),
                })?;
            if !key_resp.status().is_success() {
                return Err(CoreError::Upstream {
                    service: "jellyfin".to_string(),
                    message: format!("create API key HTTP {}", key_resp.status()),
                });
            }

            let keys_after: RawAuthKeys = self
                .get_json("/Auth/Keys", Some(&session.access_token))
                .await
                .unwrap_or_default();
            keys_after
                .items
                .into_iter()
                .find(|k| k.app_name.as_deref() == Some("assemblrr"))
                .and_then(|k| k.access_token)
                .unwrap_or(session.access_token.clone())
        };

        // Configure GPU hardware transcoding for TV/mobile clients
        if let Err(e) = self
            .configure_gpu_transcoding(&session.access_token, gpu_transcoding, docker)
            .await
        {
            warnings.push(format!("Jellyfin transcoding settings: {e}"));
        }

        Ok((api_key, warnings))
    }

    async fn authenticate_or_sync_credentials(
        &self,
        username: &str,
        password: &str,
        prev_creds: Option<(&str, &str)>,
        prev_api_key: Option<&str>,
    ) -> CoreResult<JellyfinAuthSession> {
        match self.authenticate_by_name(username, password).await {
            Ok(session) => return Ok(session),
            Err(CoreError::Unauthorized(_)) => {}
            Err(other) => return Err(other),
        }

        // Fallback 1: sign in with previous credentials and update password/username in place
        if let Some((old_u, old_p)) = prev_creds {
            if !old_u.is_empty() && (old_u != username || old_p != password) {
                // A restart can fall between the password change and rename.
                // In that case the old username already uses the new password.
                let login = match self.authenticate_by_name(old_u, old_p).await {
                    Ok(session) => Some((session, old_p != password)),
                    Err(CoreError::Unauthorized(_)) if old_u != username && old_p != password => {
                        match self.authenticate_by_name(old_u, password).await {
                            Ok(session) => Some((session, false)),
                            Err(CoreError::Unauthorized(_)) => None,
                            Err(err) => return Err(err),
                        }
                    }
                    Err(CoreError::Unauthorized(_)) => None,
                    Err(err) => return Err(err),
                };
                if let Some((old_session, change_password)) = login {
                    if change_password {
                        self.update_user_password(
                            &old_session.user_id,
                            &old_session.access_token,
                            Some(old_p),
                            password,
                        )
                        .await?;
                    }
                    if old_u != username {
                        self.rename_user(&old_session.user_id, &old_session.access_token, username)
                            .await?;
                    }
                    return self.authenticate_by_name(username, password).await;
                }
            }
        }

        // Fallback 2: use previously issued admin API key to reset & set the desired password
        if let Some(api_key) = prev_api_key.map(str::trim).filter(|k| !k.is_empty()) {
            if let Ok(users) = self.get_json::<Vec<Value>>("/Users", Some(api_key)).await {
                let target_user = users
                    .iter()
                    .find(|u| {
                        u.get("Name")
                            .and_then(|v| v.as_str())
                            .map(|n| n.eq_ignore_ascii_case(username))
                            .unwrap_or(false)
                    })
                    .or_else(|| {
                        prev_creds.and_then(|(old_u, _)| {
                            users.iter().find(|u| {
                                u.get("Name")
                                    .and_then(|v| v.as_str())
                                    .map(|n| n.eq_ignore_ascii_case(old_u))
                                    .unwrap_or(false)
                            })
                        })
                    })
                    .or_else(|| {
                        users.iter().find(|u| {
                            u.get("Policy")
                                .and_then(|p| p.get("IsAdministrator"))
                                .and_then(|v| v.as_bool())
                                .unwrap_or(false)
                        })
                    });

                if let Some(uid) = target_user.and_then(|u| u.get("Id")).and_then(|v| v.as_str()) {
                    let current_name = target_user
                        .and_then(|u| u.get("Name"))
                        .and_then(|v| v.as_str())
                        .unwrap_or(username);
                    // Reset password via admin API key, then set the configured password
                    let _ = self
                        .http
                        .post(format!("{}/Users/{uid}/Password", self.base_url))
                        .header("Authorization", build_mediabrowser_header(Some(api_key)))
                        .json(&json!({ "ResetPassword": true }))
                        .send()
                        .await;
                    let _ = self
                        .update_user_password(uid, api_key, Some(""), password)
                        .await;
                    if !current_name.eq_ignore_ascii_case(username) {
                        let _ = self.rename_user(uid, api_key, username).await;
                    }
                    if let Ok(updated) = self.authenticate_by_name(username, password).await {
                        return Ok(updated);
                    }
                }
            }
        }

        Err(CoreError::Unauthorized(
            "Invalid Jellyfin username or password".to_string(),
        ))
    }

    async fn update_user_password(
        &self,
        user_id: &str,
        token: &str,
        current_pw: Option<&str>,
        new_pw: &str,
    ) -> CoreResult<()> {
        let body = json!({
            "CurrentPw": current_pw.unwrap_or(""),
            "NewPw": new_pw,
        });
        let resp = self
            .http
            .post(format!("{}/Users/{user_id}/Password", self.base_url))
            .header("Authorization", build_mediabrowser_header(Some(token)))
            .json(&body)
            .send()
            .await
            .map_err(|e| CoreError::Upstream {
                service: "jellyfin".to_string(),
                message: format!("password update failed: {e}"),
            })?;
        if !resp.status().is_success() {
            return Err(CoreError::Upstream {
                service: "jellyfin".to_string(),
                message: format!("password update HTTP {}", resp.status()),
            });
        }
        Ok(())
    }

    async fn rename_user(&self, user_id: &str, token: &str, new_name: &str) -> CoreResult<()> {
        let auth = build_mediabrowser_header(Some(token));
        let enc = urlencoding::encode(new_name);
        let r1 = self
            .http
            .post(format!("{}/Users/{user_id}/Name?name={enc}", self.base_url))
            .header("Authorization", &auth)
            .send()
            .await;
        if matches!(r1, Ok(r) if r.status().is_success()) {
            return Ok(());
        }
        let mut user: Value = self.get_json(&format!("/Users/{user_id}"), Some(token)).await?;
        if let Some(obj) = user.as_object_mut() {
            obj.insert("Name".into(), json!(new_name));
        }
        self
            .http
            .post(format!("{}/Users/{user_id}", self.base_url))
            .header("Authorization", &auth)
            .json(&user)
            .send()
            .await
            .and_then(reqwest::Response::error_for_status)
            .map_err(|err| CoreError::Upstream {
                service: "jellyfin".into(),
                message: format!("Account rename failed: {err}"),
            })?;
        Ok(())
    }

    pub async fn configure_subtitle_preference(
        &self,
        user_id: &str,
        token: &str,
        primary_lang: &str,
    ) -> CoreResult<()> {
        let user: Value = self.get_json(&format!("/Users/{user_id}"), Some(token)).await?;
        let Some(mut cfg) = user.get("Configuration").cloned() else {
            return Ok(());
        };
        let code3 = iso639_to_code3(primary_lang);
        if let Some(obj) = cfg.as_object_mut() {
            obj.insert("SubtitleMode".into(), json!("Always"));
            obj.insert("SubtitleLanguagePreference".into(), json!(code3));
        }
        let resp = self
            .http
            .post(format!("{}/Users/{user_id}/Configuration", self.base_url))
            .header("Authorization", build_mediabrowser_header(Some(token)))
            .json(&cfg)
            .send()
            .await
            .map_err(|e| CoreError::Upstream {
                service: "jellyfin".to_string(),
                message: format!("subtitle preference failed: {e}"),
            })?;
        if !resp.status().is_success() {
            return Err(CoreError::Upstream {
                service: "jellyfin".to_string(),
                message: format!("subtitle preference HTTP {}", resp.status()),
            });
        }
        Ok(())
    }

    pub async fn configure_gpu_transcoding(
        &self,
        token: &str,
        gpu_mode: &str,
        docker: &dyn DockerRunner,
    ) -> CoreResult<()> {
        let mode = gpu_mode.trim().to_ascii_lowercase();
        let mut current: Value = self
            .get_json("/System/Configuration/encoding", Some(token))
            .await?;

        let render_dev = detect_render_device();
        let vainfo_caps = if matches!(mode.as_str(), "amd" | "vaapi" | "intel" | "qsv") {
            docker
                .exec_in_container(
                    "jellyfin",
                    &[
                        "/usr/lib/jellyfin-ffmpeg/vainfo",
                        "--display",
                        "drm",
                        "--device",
                        &render_dev,
                    ],
                )
                .await
                .ok()
                .and_then(|out| parse_vainfo_caps(&out))
        } else {
            None
        };

        if let Some(obj) = current.as_object_mut() {
            match mode.as_str() {
                "amd" | "vaapi" => {
                    obj.insert("HardwareAccelerationType".into(), json!("vaapi"));
                    obj.insert("VaapiDevice".into(), json!(render_dev));
                    obj.insert("EnableHardwareEncoding".into(), json!(true));
                    apply_caps(obj, vainfo_caps.as_ref());
                }
                "intel" | "qsv" => {
                    obj.insert("HardwareAccelerationType".into(), json!("qsv"));
                    obj.insert("QsvDevice".into(), json!(render_dev));
                    obj.insert("VaapiDevice".into(), json!(render_dev));
                    obj.insert("EnableHardwareEncoding".into(), json!(true));
                    apply_caps(obj, vainfo_caps.as_ref());
                }
                "nvidia" | "nvenc" => {
                    obj.insert("HardwareAccelerationType".into(), json!("nvenc"));
                    obj.insert("EnableHardwareEncoding".into(), json!(true));
                    apply_caps(obj, None);
                }
                _ => {
                    obj.insert("HardwareAccelerationType".into(), json!("none"));
                    obj.insert("EnableHardwareEncoding".into(), json!(false));
                }
            }
        }

        let resp = self
            .http
            .post(format!("{}/System/Configuration/encoding", self.base_url))
            .header("Authorization", build_mediabrowser_header(Some(token)))
            .json(&current)
            .send()
            .await
            .map_err(|e| CoreError::Upstream {
                service: "jellyfin".to_string(),
                message: format!("GPU encoding update failed: {e}"),
            })?;
        if !resp.status().is_success() {
            return Err(CoreError::Upstream {
                service: "jellyfin".to_string(),
                message: format!("GPU encoding HTTP {}", resp.status()),
            });
        }
        Ok(())
    }
}

struct VainfoCaps {
    decode: Vec<String>,
    hevc10: bool,
    vp9_10: bool,
    hevc_enc: bool,
    av1_enc: bool,
}

fn apply_caps(obj: &mut serde_json::Map<String, Value>, caps: Option<&VainfoCaps>) {
    if let Some(c) = caps {
        obj.insert("HardwareDecodingCodecs".into(), json!(c.decode));
        obj.insert("EnableDecodingColorDepth10Hevc".into(), json!(c.hevc10));
        obj.insert("EnableDecodingColorDepth10Vp9".into(), json!(c.vp9_10));
        obj.insert("AllowHevcEncoding".into(), json!(c.hevc_enc));
        obj.insert("AllowAv1Encoding".into(), json!(c.av1_enc));
    } else {
        obj.insert(
            "HardwareDecodingCodecs".into(),
            json!(["h264", "hevc", "vp9", "av1"]),
        );
        obj.insert("EnableDecodingColorDepth10Hevc".into(), json!(true));
        obj.insert("EnableDecodingColorDepth10Vp9".into(), json!(true));
        obj.insert("AllowHevcEncoding".into(), json!(true));
        obj.insert("AllowAv1Encoding".into(), json!(false));
    }
}

fn detect_render_device() -> String {
    let default = "/dev/dri/renderD128";
    if std::path::Path::new(default).exists() {
        return default.to_string();
    }
    if let Ok(rd) = std::fs::read_dir("/dev/dri") {
        let mut cands: Vec<String> = rd
            .flatten()
            .filter_map(|e| e.file_name().into_string().ok())
            .filter(|n| n.starts_with("renderD"))
            .map(|n| format!("/dev/dri/{n}"))
            .collect();
        cands.sort();
        if let Some(first) = cands.into_iter().next() {
            return first;
        }
    }
    default.to_string()
}

fn parse_vainfo_caps(text: &str) -> Option<VainfoCaps> {
    let mut dec_flags = [false; 7];
    let order = ["h264", "hevc", "mpeg2video", "vc1", "vp8", "vp9", "av1"];
    let mut hevc10 = false;
    let mut vp9_10 = false;
    let mut hevc_enc = false;
    let mut av1_enc = false;

    for line in text.lines() {
        let Some((lhs, rhs)) = line.split_once(':') else {
            continue;
        };
        let p = lhs.trim();
        let e = rhs.trim();
        if e == "VAEntrypointVLD" {
            if p.starts_with("VAProfileH264") {
                dec_flags[0] = true;
            } else if p == "VAProfileHEVCMain" {
                dec_flags[1] = true;
            } else if p == "VAProfileHEVCMain10" {
                dec_flags[1] = true;
                hevc10 = true;
            } else if p.starts_with("VAProfileMPEG2") {
                dec_flags[2] = true;
            } else if p.starts_with("VAProfileVC1") {
                dec_flags[3] = true;
            } else if p.starts_with("VAProfileVP8") {
                dec_flags[4] = true;
            } else if p == "VAProfileVP9Profile0" {
                dec_flags[5] = true;
            } else if p == "VAProfileVP9Profile2" {
                dec_flags[5] = true;
                vp9_10 = true;
            } else if p == "VAProfileAV1Profile0" {
                dec_flags[6] = true;
            }
        } else if e.starts_with("VAEntrypointEnc") {
            if p == "VAProfileHEVCMain" || p == "VAProfileHEVCMain10" {
                hevc_enc = true;
            } else if p == "VAProfileAV1Profile0" {
                av1_enc = true;
            }
        }
    }

    let decode: Vec<String> = order
        .iter()
        .enumerate()
        .filter(|(i, _)| dec_flags[*i])
        .map(|(_, c)| (*c).to_string())
        .collect();
    if decode.is_empty() {
        None
    } else {
        Some(VainfoCaps {
            decode,
            hevc10,
            vp9_10,
            hevc_enc,
            av1_enc,
        })
    }
}

pub fn iso639_to_code3(code: &str) -> &'static str {
    match code.trim().to_ascii_lowercase().as_str() {
        "en" | "eng" => "eng",
        "el" | "ell" | "gre" => "ell",
        "es" | "spa" => "spa",
        "fr" | "fra" | "fre" => "fra",
        "de" | "deu" | "ger" => "deu",
        "it" | "ita" => "ita",
        "pt" | "por" => "por",
        "ja" | "jpn" => "jpn",
        "ko" | "kor" => "kor",
        "nl" | "nld" | "dut" => "nld",
        "pl" | "pol" => "pol",
        "tr" | "tur" => "tur",
        "ar" | "ara" => "ara",
        "ru" | "rus" => "rus",
        "zh" | "zho" | "chi" => "zho",
        _ => "eng",
    }
}

#[async_trait]
impl JellyfinClient for ReqwestJellyfinClient {
    fn base_url(&self) -> &str {
        &self.base_url
    }

    async fn authenticate_by_name(
        &self,
        username: &str,
        password: &str,
    ) -> CoreResult<JellyfinAuthSession> {
        self.authenticate_by_name_with_device(username, password, None, None)
            .await
    }

    async fn authenticate_by_name_with_device(
        &self,
        username: &str,
        password: &str,
        device_id: Option<&str>,
        device_name: Option<&str>,
    ) -> CoreResult<JellyfinAuthSession> {
        let auth_header = build_mediabrowser_header_for_device(
            device_id.unwrap_or("assemblrr-v2"),
            device_name.unwrap_or("assemblrr-daemon"),
            None,
        );
        let resp = self
            .http
            .post(format!("{}/Users/AuthenticateByName", self.base_url))
            .header("Authorization", auth_header)
            .json(&json!({
                "Username": username,
                "Pw": password,
            }))
            .send()
            .await
            .map_err(|e| CoreError::Upstream {
                service: "jellyfin".to_string(),
                message: e.to_string(),
            })?;

        if resp.status().as_u16() == 401 {
            return Err(CoreError::Unauthorized(
                "Invalid Jellyfin username or password".to_string(),
            ));
        }
        if !resp.status().is_success() {
            let status = resp.status();
            return Err(CoreError::Upstream {
                service: "jellyfin".to_string(),
                message: format!("auth failed HTTP {status}"),
            });
        }
        let parsed: RawAuthResponse = resp.json().await.map_err(|e| CoreError::Upstream {
            service: "jellyfin".to_string(),
            message: format!("invalid auth JSON: {e}"),
        })?;
        Ok(JellyfinAuthSession {
            access_token: parsed.access_token,
            user_id: parsed.user.id,
            username: parsed.user.name,
            server_id: parsed.server_id.unwrap_or_default(),
            is_admin: parsed.user.policy.is_administrator,
        })
    }

    async fn get_current_user(&self, token: &str) -> CoreResult<JellyfinUserInfo> {
        let user: RawUser = self.get_json("/Users/Me", Some(token)).await?;
        Ok(JellyfinUserInfo {
            user_id: user.id,
            username: user.name,
            is_admin: user.policy.is_administrator,
        })
    }

    async fn resume_items(
        &self,
        user_id: &str,
        token: &str,
    ) -> CoreResult<Vec<JellyfinLibraryItem>> {
        let raw: RawItemsResponse = self
            .get_json(
                &format!(
                    "/Users/{user_id}/Items/Resume?Recursive=true&Limit=20&Fields=ProviderIds,Overview,RunTimeTicks,UserData&MediaTypes=Video"
                ),
                Some(token),
            )
            .await?;
        Ok(raw.items.into_iter().map(Into::into).collect())
    }

    async fn next_up_items(
        &self,
        user_id: &str,
        token: &str,
    ) -> CoreResult<Vec<JellyfinLibraryItem>> {
        let raw: RawItemsResponse = self
            .get_json(
                &format!(
                    "/Shows/NextUp?UserId={user_id}&Limit=20&Fields=ProviderIds,Overview,RunTimeTicks,UserData"
                ),
                Some(token),
            )
            .await?;
        Ok(raw.items.into_iter().map(Into::into).collect())
    }

    async fn list_movies(&self, token: &str) -> CoreResult<Vec<JellyfinLibraryItem>> {
        let raw: RawItemsResponse = self
            .get_json(
                "/Items?Recursive=true&IncludeItemTypes=Movie&Fields=ProviderIds,Genres,Overview,RunTimeTicks,UserData",
                Some(token),
            )
            .await?;
        Ok(raw.items.into_iter().map(Into::into).collect())
    }

    async fn list_series(&self, token: &str) -> CoreResult<Vec<JellyfinLibraryItem>> {
        let raw: RawItemsResponse = self
            .get_json(
                "/Items?Recursive=true&IncludeItemTypes=Series&Fields=ProviderIds,Genres,Overview,UserData",
                Some(token),
            )
            .await?;
        Ok(raw.items.into_iter().map(Into::into).collect())
    }

    async fn list_series_episodes(
        &self,
        series_id: &str,
        user_id: Option<&str>,
        token: &str,
    ) -> CoreResult<Vec<JellyfinLibraryItem>> {
        let user_param = user_id
            .map(|u| format!("UserId={u}&"))
            .unwrap_or_default();
        let raw: RawItemsResponse = self
            .get_json(
                &format!(
                    "/Shows/{series_id}/Episodes?{user_param}Fields=ProviderIds,Overview,RunTimeTicks,UserData"
                ),
                Some(token),
            )
            .await?;
        Ok(raw.items.into_iter().map(Into::into).collect())
    }

    async fn get_item_detail(
        &self,
        item_id: &str,
        user_id: Option<&str>,
        token: &str,
    ) -> CoreResult<JellyfinItemDetail> {
        let path = match user_id {
            Some(uid) if !uid.is_empty() => format!("/Users/{uid}/Items/{item_id}"),
            _ => format!("/Items?Ids={item_id}&Fields=MediaSources,MediaStreams,Chapters,Trickplay,UserData"),
        };

        let raw: RawDetailedItem = if user_id.map(|u| !u.is_empty()).unwrap_or(false) {
            self.get_json(&path, Some(token)).await?
        } else {
            let list: RawDetailedItemsResponse = self.get_json(&path, Some(token)).await?;
            list.items
                .into_iter()
                .next()
                .ok_or_else(|| CoreError::NotFound(format!("Jellyfin item {item_id} not found")))?
        };

        let media_source_id = raw
            .media_sources
            .as_ref()
            .and_then(|ms| ms.first())
            .and_then(|s| s.id.clone())
            .unwrap_or_else(|| raw.id.clone());

        let streams_source = raw
            .media_sources
            .as_ref()
            .and_then(|ms| ms.first())
            .and_then(|s| s.media_streams.as_ref())
            .or(raw.media_streams.as_ref());

        let streams = streams_source
            .map(|list| {
                list.iter()
                    .map(|s| JellyfinMediaStream {
                        index: s.index,
                        stream_type: s.stream_type.clone().unwrap_or_default(),
                        codec: s.codec.clone(),
                        language: s.language.clone(),
                        display_title: s
                            .display_title
                            .clone()
                            .or_else(|| s.title.clone())
                            .or_else(|| s.language.clone())
                            .unwrap_or_else(|| format!("Track {}", s.index)),
                        is_default: s.is_default.unwrap_or(false),
                        is_forced: s.is_forced.unwrap_or(false),
                        is_external: s.is_external.unwrap_or(false),
                        channels: s.channels,
                    })
                    .collect()
            })
            .unwrap_or_default();

        let chapters = raw
            .chapters
            .unwrap_or_default()
            .into_iter()
            .map(|c| JellyfinChapter {
                name: c.name.unwrap_or_else(|| "Chapter".to_string()),
                start_ticks: c.start_position_ticks.unwrap_or(0),
            })
            .collect();

        // Extract best Trickplay resolution metadata if Jellyfin generated Trickplay tiles
        let trickplay = raw.trickplay.as_ref().and_then(|by_source| {
            let by_width = by_source
                .get(&media_source_id)
                .or_else(|| by_source.values().next())?;
            by_width
                .values()
                .max_by_key(|meta| meta.width)
                .map(|m| JellyfinTrickplayMeta {
                    width: m.width,
                    height: m.height,
                    tile_width: m.tile_width,
                    tile_height: m.tile_height,
                    thumbnail_count: m.thumbnail_count,
                    interval_ms: m.interval,
                })
        });

        Ok(JellyfinItemDetail {
            id: raw.id,
            media_source_id,
            name: raw.name.unwrap_or_else(|| "Untitled".to_string()),
            series_name: raw.series_name,
            series_id: raw.series_id,
            season_number: raw.parent_index_number,
            episode_number: raw.index_number,
            position_ticks: raw
                .user_data
                .as_ref()
                .and_then(|u| u.playback_position_ticks)
                .unwrap_or(0),
            runtime_ticks: raw.run_time_ticks.unwrap_or(0),
            streams,
            chapters,
            trickplay,
        })
    }

    async fn get_media_segments(
        &self,
        item_id: &str,
        token: &str,
    ) -> CoreResult<Vec<MediaSegment>> {
        let resp = self
            .http
            .get(format!("{}/MediaSegments/{item_id}", self.base_url))
            .header("Authorization", build_mediabrowser_header(Some(token)))
            .send()
            .await;
        let Ok(resp) = resp else {
            return Ok(Vec::new());
        };
        if !resp.status().is_success() {
            return Ok(Vec::new());
        }
        let parsed: RawSegmentsResponse = resp.json().await.unwrap_or_default();
        Ok(parsed
            .items
            .into_iter()
            .map(|s| MediaSegment {
                segment_type: s.segment_type.unwrap_or_else(|| "Unknown".to_string()),
                start_ticks: s.start_ticks.unwrap_or(0),
                end_ticks: s.end_ticks.unwrap_or(0),
            })
            .collect())
    }

    async fn report_playback(
        &self,
        token: &str,
        report: &JellyfinPlaybackReport,
    ) -> CoreResult<()> {
        let endpoint = match report.state {
            PlaybackEventState::Start => "/Sessions/Playing",
            PlaybackEventState::Progress | PlaybackEventState::Pause => "/Sessions/Playing/Progress",
            PlaybackEventState::Stop => "/Sessions/Playing/Stopped",
        };
        let play_method = report.play_method.as_deref().unwrap_or("DirectPlay");
        let mut body = json!({
            "ItemId": report.item_id,
            "PositionTicks": report.position_ticks,
            "IsPaused": report.is_paused,
            "CanSeek": true,
            "PlayMethod": play_method,
        });
        if let Some(ms) = &report.media_source_id {
            body["MediaSourceId"] = json!(ms);
        }
        if let Some(ps) = &report.play_session_id {
            body["PlaySessionId"] = json!(ps);
        }
        if let Some(ai) = report.audio_stream_index {
            body["AudioStreamIndex"] = json!(ai);
        }
        if let Some(si) = report.subtitle_stream_index {
            body["SubtitleStreamIndex"] = json!(si);
        }

        let resp = self
            .http
            .post(format!("{}{}", self.base_url, endpoint))
            .header("Authorization", build_mediabrowser_header(Some(token)))
            .json(&body)
            .send()
            .await
            .map_err(|e| CoreError::Upstream {
                service: "jellyfin".to_string(),
                message: e.to_string(),
            })?;
        if !resp.status().is_success() {
            let status = resp.status();
            let text = resp.text().await.unwrap_or_default();
            return Err(CoreError::Upstream {
                service: "jellyfin".to_string(),
                message: format!("progress relay HTTP {status}: {}", text.chars().take(150).collect::<String>()),
            });
        }
        Ok(())
    }

    /// Safely triggers a Jellyfin library scan without cancelling an already-running scan
    /// (preserving the proven `RefreshLibrary` check from `scripts/jellyfin-refresh.sh`).
    async fn trigger_library_refresh_safe(&self, token: &str) -> CoreResult<bool> {
        if self.library_scan_status(token).await?.busy {
            return Ok(false);
        }

        let resp = self
            .http
            .post(format!("{}/Library/Refresh", self.base_url))
            .header("Authorization", build_mediabrowser_header(Some(token)))
            .send()
            .await
            .map_err(|e| CoreError::Upstream {
                service: "jellyfin".to_string(),
                message: e.to_string(),
            })?;
        if !resp.status().is_success() {
            return Err(CoreError::Upstream {
                service: "jellyfin".into(),
                message: format!("Library refresh returned HTTP {}", resp.status()),
            });
        }
        Ok(true)
    }

    async fn library_scan_status(&self, token: &str) -> CoreResult<Option<LibraryScanStatus>> {
        Ok(Some(
            ReqwestJellyfinClient::library_scan_status(self, token).await?,
        ))
    }

    async fn delete_item(&self, item_id: &str, token: &str) -> CoreResult<()> {
        let resp = self
            .http
            .delete(format!("{}/Items/{item_id}", self.base_url))
            .header("Authorization", build_mediabrowser_header(Some(token)))
            .send()
            .await
            .map_err(|e| CoreError::Upstream {
                service: "jellyfin".to_string(),
                message: e.to_string(),
            })?;
        if !resp.status().is_success() && resp.status().as_u16() != 404 {
            let status = resp.status();
            let text = resp.text().await.unwrap_or_default();
            return Err(CoreError::Upstream {
                service: "jellyfin".to_string(),
                message: format!("delete item HTTP {status}: {}", text.chars().take(200).collect::<String>()),
            });
        }
        // A 404 can also mean the DELETE route failed. Verify the known
        // item is gone before reporting success, including after a 2xx.
        let remaining: RawItemsResponse = self
            .get_json(&format!("/Items?Ids={item_id}"), Some(token))
            .await?;
        if !remaining.items.is_empty() {
            return Err(CoreError::Conflict(
                "Jellyfin still lists this item after deletion".into(),
            ));
        }
        Ok(())
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct RawPublicInfo {
    startup_wizard_completed: Option<bool>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct RawFirstUser {
    name: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct RawVirtualFolder {
    name: Option<String>,
    locations: Option<Vec<String>>,
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "PascalCase")]
struct RawAuthKeys {
    #[serde(default)]
    items: Vec<RawAuthKey>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct RawAuthKey {
    app_name: Option<String>,
    access_token: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct RawAuthResponse {
    access_token: String,
    server_id: Option<String>,
    user: RawUser,
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "PascalCase")]
struct RawUserPolicy {
    #[serde(default)]
    is_administrator: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct RawUser {
    id: String,
    name: String,
    #[serde(default)]
    policy: RawUserPolicy,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct RawUserData {
    playback_position_ticks: Option<u64>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct RawItem {
    genres: Option<Vec<String>>,
    id: String,
    #[serde(rename = "Type")]
    item_type: Option<String>,
    name: Option<String>,
    series_name: Option<String>,
    series_id: Option<String>,
    parent_index_number: Option<u32>,
    index_number: Option<u32>,
    overview: Option<String>,
    production_year: Option<u16>,
    provider_ids: Option<HashMap<String, String>>,
    run_time_ticks: Option<u64>,
    user_data: Option<RawUserData>,
    backdrop_image_tags: Option<Vec<String>>,
    parent_backdrop_image_tags: Option<Vec<String>>,
}

impl From<RawItem> for JellyfinLibraryItem {
    fn from(raw: RawItem) -> Self {
        let tmdb_id = parse_provider_u64(&raw.provider_ids, "Tmdb");
        let tvdb_id = parse_provider_u64(&raw.provider_ids, "Tvdb");
        let has_backdrop = raw
            .backdrop_image_tags
            .as_deref()
            .is_some_and(|tags| !tags.is_empty())
            || raw
                .parent_backdrop_image_tags
                .as_deref()
                .is_some_and(|tags| !tags.is_empty());
        Self {
            id: raw.id,
            genres: raw.genres.unwrap_or_default(),
            item_type: raw.item_type.unwrap_or_default(),
            name: raw.name.unwrap_or_default(),
            series_name: raw.series_name,
            series_id: raw.series_id,
            season_number: raw.parent_index_number,
            episode_number: raw.index_number,
            overview: raw.overview,
            year: raw.production_year,
            tmdb_id,
            tvdb_id,
            position_ticks: raw
                .user_data
                .as_ref()
                .and_then(|u| u.playback_position_ticks)
                .unwrap_or(0),
            runtime_ticks: raw.run_time_ticks.unwrap_or(0),
            has_backdrop,
        }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct RawItemsResponse {
    #[serde(default)]
    items: Vec<RawItem>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct RawDetailedItemsResponse {
    #[serde(default)]
    items: Vec<RawDetailedItem>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct RawMediaSource {
    id: Option<String>,
    media_streams: Option<Vec<RawMediaStream>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct RawMediaStream {
    #[serde(default)]
    index: i32,
    #[serde(rename = "Type")]
    stream_type: Option<String>,
    codec: Option<String>,
    language: Option<String>,
    display_title: Option<String>,
    title: Option<String>,
    is_default: Option<bool>,
    is_forced: Option<bool>,
    is_external: Option<bool>,
    channels: Option<i32>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct RawChapter {
    name: Option<String>,
    start_position_ticks: Option<u64>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct RawTrickplayInfo {
    width: u32,
    height: u32,
    tile_width: u32,
    tile_height: u32,
    thumbnail_count: u32,
    interval: u32,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct RawDetailedItem {
    id: String,
    name: Option<String>,
    series_name: Option<String>,
    series_id: Option<String>,
    parent_index_number: Option<u32>,
    index_number: Option<u32>,
    run_time_ticks: Option<u64>,
    user_data: Option<RawUserData>,
    media_sources: Option<Vec<RawMediaSource>>,
    media_streams: Option<Vec<RawMediaStream>>,
    chapters: Option<Vec<RawChapter>>,
    trickplay: Option<HashMap<String, HashMap<String, RawTrickplayInfo>>>,
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "PascalCase")]
struct RawSegmentsResponse {
    #[serde(default)]
    items: Vec<RawMediaSegment>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct RawMediaSegment {
    #[serde(rename = "Type")]
    segment_type: Option<String>,
    start_ticks: Option<u64>,
    end_ticks: Option<u64>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct RawScheduledTask {
    key: Option<String>,
    state: Option<String>,
    last_execution_result: Option<ScanResult>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct ScanResult {
    status: String,
    start_time_utc: String,
}

impl RawScheduledTask {
    fn scan_status(self) -> CoreResult<LibraryScanStatus> {
        let completed_start = self
            .last_execution_result
            .filter(|result| result.status == "Completed")
            .map(|result| {
                time::OffsetDateTime::parse(
                    &result.start_time_utc,
                    &time::format_description::well_known::Rfc3339,
                )
                .map(std::time::SystemTime::from)
                .map_err(|_| CoreError::Upstream {
                    service: "jellyfin".into(),
                    message: "Invalid library scan timestamp".into(),
                })
            })
            .transpose()?;
        Ok(LibraryScanStatus {
            busy: self.state.as_deref() != Some("Idle"),
            completed_start,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_successful_scan_has_a_coverage_time() {
        for status in ["Completed", "Cancelled", "Failed"] {
            let task: RawScheduledTask = serde_json::from_value(json!({
                "Key": "RefreshLibrary", "State": "Idle",
                "LastExecutionResult": { "StartTimeUtc": "2026-12-27T14:47:44.4974822Z", "Status": status }
            })).unwrap();
            let scan = task.scan_status().unwrap();
            assert!(!scan.busy);
            assert_eq!(scan.completed_start.is_some(), status == "Completed");
        }
    }

    #[test]
    fn mediabrowser_header_uses_modern_format_never_emby() {
        let anon = build_mediabrowser_header(None);
        assert!(anon.starts_with("MediaBrowser "));
        assert!(!anon.contains("Token="));
        assert!(!anon.contains("Emby"));

        let authed = build_mediabrowser_header(Some("tok123"));
        assert!(authed.contains("Token=\"tok123\""));
        assert!(authed.starts_with("MediaBrowser "));
    }
}
