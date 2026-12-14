use std::collections::HashSet;
use std::time::Duration;

use assemblrr_protocol::{IndexerEntry, IndexersResponse, UpdateIndexersResponse};
use reqwest::Client;
use serde::Deserialize;
use serde_json::{json, Value};

use crate::error::{CoreError, CoreResult};

const GLUETUN_PROXY_NAME: &str = "assemblrr Gluetun";
const BYPARR_PROXY_NAME: &str = "assemblrr Byparr";
const BYPARR_TAG: &str = "byparr";

pub struct ReqwestProwlarrClient {
    http: Client,
    base_url: String,
    api_key: String,
}

impl ReqwestProwlarrClient {
    pub fn new(base_url: impl Into<String>, api_key: impl Into<String>) -> Self {
        let http = Client::builder()
            .timeout(Duration::from_secs(90))
            .build()
            .unwrap_or_else(|_| Client::new());
        Self {
            http,
            base_url: base_url.into().trim_end_matches('/').to_string(),
            api_key: api_key.into(),
        }
    }

    async fn get_json<T: for<'de> Deserialize<'de>>(&self, path: &str) -> CoreResult<T> {
        let resp = self
            .http
            .get(format!("{}{}", self.base_url, path))
            .header("X-Api-Key", &self.api_key)
            .send()
            .await
            .map_err(|e| CoreError::Upstream {
                service: "prowlarr".to_string(),
                message: e.to_string(),
            })?;
        if !resp.status().is_success() {
            let st = resp.status();
            let body = resp.text().await.unwrap_or_default();
            return Err(CoreError::Upstream {
                service: "prowlarr".to_string(),
                message: format!("HTTP {st}: {}", body.chars().take(200).collect::<String>()),
            });
        }
        resp.json::<T>().await.map_err(|e| CoreError::Upstream {
            service: "prowlarr".to_string(),
            message: format!("invalid JSON: {e}"),
        })
    }

    async fn post_json(&self, path: &str, body: &Value, force: bool) -> CoreResult<Value> {
        let sep = if path.contains('?') { '&' } else { '?' };
        let url = if force {
            format!("{}{path}{sep}forceSave=true", self.base_url)
        } else {
            format!("{}{path}", self.base_url)
        };
        let resp = self
            .http
            .post(url)
            .header("X-Api-Key", &self.api_key)
            .json(body)
            .send()
            .await
            .map_err(|e| CoreError::Upstream {
                service: "prowlarr".to_string(),
                message: e.to_string(),
            })?;
        let status = resp.status();
        let text = resp.text().await.unwrap_or_default();
        if !status.is_success() {
            return Err(CoreError::Upstream {
                service: "prowlarr".to_string(),
                message: format!("POST {path} HTTP {status}: {}", text.chars().take(240).collect::<String>()),
            });
        }
        serde_json::from_str(&text).or(Ok(Value::Null))
    }

    async fn put_json(&self, path: &str, body: &Value, force: bool) -> CoreResult<Value> {
        let sep = if path.contains('?') { '&' } else { '?' };
        let url = if force {
            format!("{}{path}{sep}forceSave=true", self.base_url)
        } else {
            format!("{}{path}", self.base_url)
        };
        let resp = self
            .http
            .put(url)
            .header("X-Api-Key", &self.api_key)
            .json(body)
            .send()
            .await
            .map_err(|e| CoreError::Upstream {
                service: "prowlarr".to_string(),
                message: e.to_string(),
            })?;
        let status = resp.status();
        let text = resp.text().await.unwrap_or_default();
        if !status.is_success() {
            return Err(CoreError::Upstream {
                service: "prowlarr".to_string(),
                message: format!("PUT {path} HTTP {status}: {}", text.chars().take(240).collect::<String>()),
            });
        }
        serde_json::from_str(&text).or(Ok(Value::Null))
    }

    async fn delete(&self, path: &str) -> CoreResult<()> {
        let resp = self
            .http
            .delete(format!("{}{path}", self.base_url))
            .header("X-Api-Key", &self.api_key)
            .send()
            .await
            .map_err(|e| CoreError::Upstream {
                service: "prowlarr".to_string(),
                message: e.to_string(),
            })?;
        if !resp.status().is_success() && resp.status().as_u16() != 404 {
            return Err(CoreError::Upstream {
                service: "prowlarr".to_string(),
                message: format!("DELETE {path} HTTP {}", resp.status()),
            });
        }
        Ok(())
    }

    pub async fn wait_ready(&self) -> CoreResult<()> {
        for _ in 0..20 {
            if self.get_json::<Value>("/api/v1/system/status").await.is_ok() {
                return Ok(());
            }
            tokio::time::sleep(Duration::from_secs(2)).await;
        }
        Err(CoreError::Upstream {
            service: "prowlarr".to_string(),
            message: "Prowlarr API did not become ready in time".to_string(),
        })
    }

    pub async fn set_forms_auth(&self, username: &str, password: &str) -> CoreResult<()> {
        let mut cfg: Value = self.get_json("/api/v1/config/host").await?;
        if let Some(obj) = cfg.as_object_mut() {
            obj.insert("authenticationMethod".into(), json!("forms"));
            obj.insert("authenticationRequired".into(), json!("enabled"));
            obj.insert("username".into(), json!(username));
            obj.insert("password".into(), json!(password));
            obj.insert("passwordConfirmation".into(), json!(password));
        }
        self.put_json("/api/v1/config/host", &cfg, false).await?;
        Ok(())
    }

    pub async fn set_app_profile_min_seeders(&self, min_seeders: u32) -> CoreResult<()> {
        let profiles: Vec<Value> = self.get_json("/api/v1/appprofile").await.unwrap_or_default();
        for mut p in profiles {
            let Some(id) = p.get("id").and_then(|v| v.as_u64()) else {
                continue;
            };
            if let Some(obj) = p.as_object_mut() {
                obj.insert("minimumSeeders".into(), json!(min_seeders));
            }
            let _ = self.put_json(&format!("/api/v1/appprofile/{id}"), &p, false).await;
        }
        Ok(())
    }

    pub async fn wire_arr_applications(
        &self,
        radarr_key: Option<&str>,
        sonarr_key: Option<&str>,
    ) -> CoreResult<()> {
        let existing: Vec<Value> = self.get_json("/api/v1/applications").await.unwrap_or_default();
        let schemas: Vec<Value> = self.get_json("/api/v1/applications/schema").await?;

        if let Some(rkey) = radarr_key {
            self.upsert_application(
                &existing,
                &schemas,
                "Radarr",
                "http://prowlarr:9696",
                "http://radarr:7878",
                rkey,
                json!([2000]),
                None,
            )
            .await?;
        }
        if let Some(skey) = sonarr_key {
            self.upsert_application(
                &existing,
                &schemas,
                "Sonarr",
                "http://prowlarr:9696",
                "http://sonarr:8989",
                skey,
                json!([5000, 5010, 5020, 5030, 5040, 5045, 5050, 5090]),
                Some(json!([5070])),
            )
            .await?;
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    async fn upsert_application(
        &self,
        existing: &[Value],
        schemas: &[Value],
        impl_name: &str,
        prowlarr_url: &str,
        base_url: &str,
        api_key: &str,
        sync_categories: Value,
        anime_categories: Option<Value>,
    ) -> CoreResult<()> {
        let existing_id = existing
            .iter()
            .find(|a| a.get("implementationName").and_then(|v| v.as_str()) == Some(impl_name))
            .and_then(|a| a.get("id").and_then(|v| v.as_u64()));

        let mut payload = schemas
            .iter()
            .find(|s| s.get("implementationName").and_then(|v| v.as_str()) == Some(impl_name))
            .cloned()
            .ok_or_else(|| CoreError::Upstream {
                service: "prowlarr".to_string(),
                message: format!("{impl_name} application schema not found"),
            })?;

        if let Some(obj) = payload.as_object_mut() {
            obj.insert("name".into(), json!(impl_name));
            obj.insert("enable".into(), json!(true));
            obj.insert("syncLevel".into(), json!("fullSync"));
            obj.insert("tags".into(), json!([]));
            if let Some(fields) = obj.get_mut("fields").and_then(|v| v.as_array_mut()) {
                for f in fields.iter_mut() {
                    let fname = f.get("name").and_then(|v| v.as_str()).unwrap_or("");
                    match fname {
                        "prowlarrUrl" => f["value"] = json!(prowlarr_url),
                        "baseUrl" => f["value"] = json!(base_url),
                        "apiKey" => f["value"] = json!(api_key),
                        "syncCategories" => f["value"] = sync_categories.clone(),
                        "animeSyncCategories" => {
                            if let Some(ac) = &anime_categories {
                                f["value"] = ac.clone();
                            }
                        }
                        "syncRejectBlocklistedTorrentHashesWhileGrabbing" => {
                            f["value"] = json!(false);
                        }
                        _ => {}
                    }
                }
            }
            if let Some(id) = existing_id {
                obj.insert("id".into(), json!(id));
            }
        }

        if let Some(id) = existing_id {
            self.put_json(&format!("/api/v1/applications/{id}"), &payload, true)
                .await?;
        } else {
            self.post_json("/api/v1/applications", &payload, true).await?;
        }
        Ok(())
    }

    pub async fn ensure_tag(&self, label: &str) -> CoreResult<u64> {
        let tags: Vec<Value> = self.get_json("/api/v1/tag").await.unwrap_or_default();
        if let Some(id) = tags
            .iter()
            .find(|t| {
                t.get("label")
                    .and_then(|v| v.as_str())
                    .map(|s| s.eq_ignore_ascii_case(label))
                    .unwrap_or(false)
            })
            .and_then(|t| t.get("id").and_then(|v| v.as_u64()))
        {
            return Ok(id);
        }
        let created = self
            .post_json("/api/v1/tag", &json!({ "label": label }), false)
            .await?;
        created
            .get("id")
            .and_then(|v| v.as_u64())
            .ok_or_else(|| CoreError::Upstream {
                service: "prowlarr".to_string(),
                message: format!("failed to create tag '{label}'"),
            })
    }

    pub async fn sync_gluetun_proxy(&self, vpn_enabled: bool) -> CoreResult<()> {
        let proxies: Vec<Value> = self.get_json("/api/v1/indexerProxy").await.unwrap_or_default();
        let existing_id = proxies
            .iter()
            .find(|p| p.get("name").and_then(|v| v.as_str()) == Some(GLUETUN_PROXY_NAME))
            .and_then(|p| p.get("id").and_then(|v| v.as_u64()));

        if !vpn_enabled {
            if let Some(id) = existing_id {
                let _ = self.delete(&format!("/api/v1/indexerProxy/{id}")).await;
            }
            return Ok(());
        }

        let schemas: Vec<Value> = self.get_json("/api/v1/indexerProxy/schema").await?;
        let mut payload = schemas
            .into_iter()
            .find(|s| s.get("implementation").and_then(|v| v.as_str()) == Some("Http"))
            .ok_or_else(|| CoreError::Upstream {
                service: "prowlarr".to_string(),
                message: "Http indexerProxy schema not found".to_string(),
            })?;

        if let Some(obj) = payload.as_object_mut() {
            obj.insert("name".into(), json!(GLUETUN_PROXY_NAME));
            obj.insert("tags".into(), json!([]));
            if let Some(fields) = obj.get_mut("fields").and_then(|v| v.as_array_mut()) {
                for f in fields.iter_mut() {
                    match f.get("name").and_then(|v| v.as_str()).unwrap_or("") {
                        "host" => f["value"] = json!("gluetun"),
                        "port" => f["value"] = json!(8888),
                        "username" => f["value"] = json!(""),
                        "password" => f["value"] = json!(""),
                        _ => {}
                    }
                }
            }
            if let Some(id) = existing_id {
                obj.insert("id".into(), json!(id));
            }
        }

        if let Some(id) = existing_id {
            self.put_json(&format!("/api/v1/indexerProxy/{id}"), &payload, true)
                .await?;
        } else {
            self.post_json("/api/v1/indexerProxy", &payload, true).await?;
        }
        Ok(())
    }

    pub async fn sync_byparr_proxy(&self, byparr_enabled: bool) -> CoreResult<Option<u64>> {
        let proxies: Vec<Value> = self.get_json("/api/v1/indexerProxy").await.unwrap_or_default();
        let existing_id = proxies
            .iter()
            .find(|p| {
                p.get("name").and_then(|v| v.as_str()) == Some(BYPARR_PROXY_NAME)
                    || p.get("implementation").and_then(|v| v.as_str()) == Some("FlareSolverr")
            })
            .and_then(|p| p.get("id").and_then(|v| v.as_u64()));

        if !byparr_enabled {
            if let Some(id) = existing_id {
                if proxies
                    .iter()
                    .any(|p| p.get("id").and_then(|v| v.as_u64()) == Some(id) && p.get("name").and_then(|v| v.as_str()) == Some(BYPARR_PROXY_NAME))
                {
                    let _ = self.delete(&format!("/api/v1/indexerProxy/{id}")).await;
                }
            }
            return Ok(None);
        }

        let tag_id = self.ensure_tag(BYPARR_TAG).await?;
        let schemas: Vec<Value> = self.get_json("/api/v1/indexerProxy/schema").await?;
        let mut payload = schemas
            .into_iter()
            .find(|s| s.get("implementation").and_then(|v| v.as_str()) == Some("FlareSolverr"))
            .ok_or_else(|| CoreError::Upstream {
                service: "prowlarr".to_string(),
                message: "FlareSolverr indexerProxy schema not found".to_string(),
            })?;

        if let Some(obj) = payload.as_object_mut() {
            obj.insert("name".into(), json!(BYPARR_PROXY_NAME));
            obj.insert("tags".into(), json!([tag_id]));
            if let Some(fields) = obj.get_mut("fields").and_then(|v| v.as_array_mut()) {
                for f in fields.iter_mut() {
                    match f.get("name").and_then(|v| v.as_str()).unwrap_or("") {
                        "host" => f["value"] = json!("http://byparr:8191/"),
                        "requestTimeout" => f["value"] = json!(60),
                        _ => {}
                    }
                }
            }
            if let Some(id) = existing_id {
                obj.insert("id".into(), json!(id));
            }
        }

        if let Some(id) = existing_id {
            self.put_json(&format!("/api/v1/indexerProxy/{id}"), &payload, true)
                .await?;
        } else {
            self.post_json("/api/v1/indexerProxy", &payload, true).await?;
        }
        Ok(Some(tag_id))
    }

    /// Lists configured Prowlarr indexers, and ONLY when a non-empty `query` is provided,
    /// searches Prowlarr's runtime schema catalog for matching unconfigured entries.
    pub async fn list_indexer_catalog(&self, query: Option<&str>) -> CoreResult<IndexersResponse> {
        let existing: Vec<Value> = self.get_json("/api/v1/indexer").await.unwrap_or_default();
        let needle = query.unwrap_or("").trim().to_ascii_lowercase();

        let mut configured_by_name = std::collections::HashMap::new();
        let mut enabled_count = 0usize;
        let mut entries = Vec::new();
        let mut seen = HashSet::new();

        for idx in &existing {
            if let Some(name) = idx.get("name").and_then(|v| v.as_str()) {
                let enabled = idx.get("enable").and_then(|v| v.as_bool()).unwrap_or(false);
                if enabled {
                    enabled_count += 1;
                }
                let lower = name.to_ascii_lowercase();
                let privacy = idx
                    .get("privacy")
                    .and_then(|v| v.as_str())
                    .unwrap_or("public")
                    .to_ascii_lowercase();
                let protocol = idx
                    .get("protocol")
                    .and_then(|v| v.as_str())
                    .unwrap_or("torrent")
                    .to_ascii_lowercase();
                let id = idx.get("id").and_then(|v| v.as_u64());
                configured_by_name.insert(lower.clone(), (id, enabled));
                if (needle.is_empty() || lower.contains(&needle)) && seen.insert(lower) {
                    entries.push(IndexerEntry {
                        name: name.to_string(),
                        privacy,
                        protocol,
                        configured: true,
                        enabled,
                        id,
                    });
                }
            }
        }

        // Never pre-list unconfigured indexers when no search query was entered
        if !needle.is_empty() {
            let schemas: Vec<Value> = self.get_json("/api/v1/indexer/schema").await?;
            for s in &schemas {
                let Some(name) = s.get("name").and_then(|v| v.as_str()) else {
                    continue;
                };
                let lower = name.to_ascii_lowercase();
                if !lower.contains(&needle) || configured_by_name.contains_key(&lower) {
                    continue;
                }
                let privacy = s
                    .get("privacy")
                    .and_then(|v| v.as_str())
                    .unwrap_or("public")
                    .to_ascii_lowercase();
                let protocol = s
                    .get("protocol")
                    .and_then(|v| v.as_str())
                    .unwrap_or("torrent")
                    .to_ascii_lowercase();
                if !seen.insert(lower) {
                    continue;
                }
                entries.push(IndexerEntry {
                    name: name.to_string(),
                    privacy,
                    protocol,
                    configured: false,
                    enabled: false,
                    id: None,
                });
            }
        }

        // Configured first, then alphabetical
        entries.sort_by(|a, b| {
            b.configured
                .cmp(&a.configured)
                .then_with(|| a.name.to_ascii_lowercase().cmp(&b.name.to_ascii_lowercase()))
        });

        Ok(IndexersResponse {
            prowlarr_ready: true,
            enabled_count,
            indexers: entries,
        })
    }

    /// Synchronizes Prowlarr's configured indexers with `selected`, auto-tagging with `byparr`
    /// when Cloudflare blocks direct adds, then triggers `ApplicationIndexerSync` to Radarr & Sonarr.
    pub async fn sync_selected_indexers(
        &self,
        selected: &[String],
        byparr_enabled: bool,
        remove_unselected: bool,
    ) -> CoreResult<UpdateIndexersResponse> {
        let schemas: Vec<Value> = self.get_json("/api/v1/indexer/schema").await?;
        let existing: Vec<Value> = self.get_json("/api/v1/indexer").await.unwrap_or_default();

        let byparr_tag_id = if byparr_enabled {
            self.ensure_tag(BYPARR_TAG).await.ok()
        } else {
            None
        };

        let existing_names: HashSet<String> = existing
            .iter()
            .filter_map(|i| i.get("name").and_then(|v| v.as_str()))
            .map(|s| s.to_ascii_lowercase())
            .collect();

        let selected_lower: HashSet<String> = selected
            .iter()
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty())
            .collect();

        let mut added = Vec::new();
        let mut removed = Vec::new();
        let mut warnings = Vec::new();

        for name in selected {
            let trimmed = name.trim();
            if trimmed.is_empty() || existing_names.contains(&trimmed.to_ascii_lowercase()) {
                continue;
            }
            let Some(mut payload) = find_indexer_schema(&schemas, trimmed) else {
                warnings.push(format!("Prowlarr schema not found for '{trimmed}'"));
                continue;
            };
            prepare_indexer_payload(&mut payload, None);

            // Attempt 1: live connectivity test (force=false) so Cloudflare blocks are detected
            if self.post_json("/api/v1/indexer", &payload, false).await.is_ok() {
                added.push(trimmed.to_string());
                continue;
            }
            // Attempt 2: attach Byparr Cloudflare solver tag and test live through Byparr
            if let Some(tid) = byparr_tag_id {
                prepare_indexer_payload(&mut payload, Some(tid));
                if self.post_json("/api/v1/indexer", &payload, false).await.is_ok() {
                    added.push(format!("{trimmed} (Byparr)"));
                    continue;
                }
                // Attempt 3: force-save with Byparr tag if live test timed out transiently
                if self.post_json("/api/v1/indexer", &payload, true).await.is_ok() {
                    added.push(format!("{trimmed} (Byparr)"));
                    continue;
                }
            }
            warnings.push(format!(
                "Could not add '{trimmed}' (indexer unreachable or blocked)"
            ));
        }

        if remove_unselected {
            for idx in &existing {
                let Some(id) = idx.get("id").and_then(|v| v.as_u64()) else {
                    continue;
                };
                let Some(name) = idx.get("name").and_then(|v| v.as_str()) else {
                    continue;
                };
                if !selected_lower.contains(&name.to_ascii_lowercase())
                    && self.delete(&format!("/api/v1/indexer/{id}")).await.is_ok()
                {
                    removed.push(name.to_string());
                }
            }
        }

        // Push synced indexers into Radarr & Sonarr immediately
        let _ = self
            .post_json(
                "/api/v1/command",
                &json!({ "name": "ApplicationIndexerSync" }),
                false,
            )
            .await;

        let after: Vec<Value> = self.get_json("/api/v1/indexer").await.unwrap_or_default();
        let enabled_count = after
            .iter()
            .filter(|i| i.get("enable").and_then(|v| v.as_bool()).unwrap_or(false))
            .count();

        Ok(UpdateIndexersResponse {
            added,
            removed,
            warnings,
            enabled_count,
        })
    }
}

fn find_indexer_schema(schemas: &[Value], name: &str) -> Option<Value> {
    let lower = name.to_ascii_lowercase();
    schemas
        .iter()
        .find(|s| {
            s.get("name")
                .and_then(|v| v.as_str())
                .map(|n| n.to_ascii_lowercase() == lower)
                .unwrap_or(false)
        })
        .or_else(|| {
            schemas.iter().find(|s| {
                s.get("name")
                    .and_then(|v| v.as_str())
                    .map(|n| n.to_ascii_lowercase().starts_with(&lower))
                    .unwrap_or(false)
            })
        })
        .cloned()
}

fn prepare_indexer_payload(payload: &mut Value, byparr_tag: Option<u64>) {
    if let Some(obj) = payload.as_object_mut() {
        obj.insert("enable".into(), json!(true));
        obj.insert("enableAutoSearch".into(), json!(true));
        obj.insert("appProfileId".into(), json!(1));
        if obj.get("priority").is_none() {
            obj.insert("priority".into(), json!(25));
        }
        if let Some(tid) = byparr_tag {
            obj.insert("tags".into(), json!([tid]));
        }
        if let Some(fields) = obj.get("fields").and_then(|v| v.as_array()) {
            let cleaned: Vec<Value> = fields
                .iter()
                .filter(|f| {
                    f.get("value")
                        .and_then(|v| v.as_str())
                        .map(|s| !s.is_empty())
                        .unwrap_or(true)
                })
                .map(|f| {
                    json!({
                        "name": f.get("name").cloned().unwrap_or(Value::Null),
                        "value": f.get("value").cloned().unwrap_or(Value::Null),
                    })
                })
                .collect();
            obj.insert("fields".into(), Value::Array(cleaned));
        }
    }
}
