use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::error::{CoreError, CoreResult};

pub const DEFAULT_DAEMON_PORT: u16 = 47821;

/// Clean-slate `assemblrr` v2 typed configuration (`config.toml`).
///
/// `.env` is strictly a write-only generated artifact for Docker Compose;
/// no v1 Bash `.env` parsing logic exists in `assemblrr-core`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Config {
    #[serde(default = "default_schema_version")]
    pub schema_version: u32,
    #[serde(default)]
    pub installed: bool,
    pub paths: PathsConfig,
    pub account: AccountConfig,
    pub media: MediaConfig,
    #[serde(default)]
    pub vpn: VpnConfig,
    #[serde(default)]
    pub features: FeaturesConfig,
    #[serde(default)]
    pub usenet: UsenetConfig,
    #[serde(default)]
    pub endpoints: EndpointsConfig,
    #[serde(default)]
    pub tmdb: TmdbConfig,
}

fn default_schema_version() -> u32 {
    2
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PathsConfig {
    pub install_dir: PathBuf,
    pub media_dir: PathBuf,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AccountConfig {
    pub username: String,
    #[serde(default = "default_puid")]
    pub puid: u32,
    #[serde(default = "default_pgid")]
    pub pgid: u32,
    #[serde(default = "default_timezone")]
    pub timezone: String,
}

fn default_puid() -> u32 {
    1000
}

fn default_pgid() -> u32 {
    1000
}

fn default_timezone() -> String {
    "UTC".to_string()
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct MediaConfig {
    /// Quality tier: "4k", "1080p", or "any"
    #[serde(default = "default_quality_tier")]
    pub quality_tier: String,
    /// Movie source preference: "bluray" (Bluray + WEB) or "web" (WEB-DL only)
    #[serde(default = "default_quality_source")]
    pub quality_source: String,
    /// GPU transcoding backend for Jellyfin TV/mobile clients: "none", "amd", "intel", "nvidia"
    #[serde(default = "default_gpu")]
    pub gpu_transcoding: String,
    /// Preferred primary subtitle ISO 639-1 code (e.g. "en")
    #[serde(default = "default_sub_lang")]
    pub subtitle_language: String,
    /// All enabled subtitle languages (preferred first)
    #[serde(default = "default_sub_langs")]
    pub subtitle_languages: Vec<String>,
    /// Enabled Bazarr subtitle providers (empty by default; user-selected via search)
    #[serde(default)]
    pub subtitle_providers: Vec<String>,
    /// Selected Prowlarr indexers (empty by default; user-selected via search)
    #[serde(default)]
    pub selected_indexers: Vec<String>,
}

fn default_quality_tier() -> String {
    "4k".to_string()
}

fn default_quality_source() -> String {
    "bluray".to_string()
}

fn default_gpu() -> String {
    "none".to_string()
}

fn default_sub_lang() -> String {
    "en".to_string()
}

fn default_sub_langs() -> Vec<String> {
    vec!["en".to_string()]
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct VpnConfig {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default = "default_vpn_provider")]
    pub provider: String,
    /// "wireguard" or "openvpn"
    #[serde(default = "default_vpn_type")]
    pub vpn_type: String,
    #[serde(default)]
    pub wireguard_addresses: String,
    #[serde(default)]
    pub port_forwarding: bool,
}

fn default_vpn_provider() -> String {
    "protonvpn".to_string()
}

fn default_vpn_type() -> String {
    "wireguard".to_string()
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct FeaturesConfig {
    /// Seerr request portal & local discovery service — always enabled in the standard stack.
    #[serde(default = "default_seerr_enabled")]
    pub seerr_enabled: bool,
    #[serde(default)]
    pub byparr_enabled: bool,
    #[serde(default)]
    pub usenet_enabled: bool,
}

fn default_seerr_enabled() -> bool {
    true
}

impl Default for FeaturesConfig {
    fn default() -> Self {
        Self {
            seerr_enabled: true,
            byparr_enabled: false,
            usenet_enabled: false,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct UsenetConfig {
    #[serde(default)]
    pub host: String,
    #[serde(default = "default_usenet_port")]
    pub port: u16,
    #[serde(default = "default_usenet_ssl")]
    pub ssl: bool,
    #[serde(default = "default_usenet_connections")]
    pub connections: u16,
}

fn default_usenet_port() -> u16 {
    563
}

fn default_usenet_ssl() -> bool {
    true
}

fn default_usenet_connections() -> u16 {
    8
}

impl Default for UsenetConfig {
    fn default() -> Self {
        Self {
            host: String::new(),
            port: default_usenet_port(),
            ssl: default_usenet_ssl(),
            connections: default_usenet_connections(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct EndpointsConfig {
    #[serde(default = "default_jellyfin_url")]
    pub jellyfin_url: String,
    #[serde(default = "default_radarr_url")]
    pub radarr_url: String,
    #[serde(default = "default_sonarr_url")]
    pub sonarr_url: String,
    #[serde(default = "default_prowlarr_url")]
    pub prowlarr_url: String,
    #[serde(default = "default_bazarr_url")]
    pub bazarr_url: String,
    #[serde(default = "default_qbit_url")]
    pub qbit_url: String,
    #[serde(default = "default_seerr_url")]
    pub seerr_url: String,
    #[serde(default = "default_sabnzbd_url")]
    pub sabnzbd_url: String,
}

fn default_jellyfin_url() -> String {
    "http://127.0.0.1:8096".to_string()
}
fn default_radarr_url() -> String {
    "http://127.0.0.1:7878".to_string()
}
fn default_sonarr_url() -> String {
    "http://127.0.0.1:8989".to_string()
}
fn default_prowlarr_url() -> String {
    "http://127.0.0.1:9696".to_string()
}
fn default_bazarr_url() -> String {
    "http://127.0.0.1:6767".to_string()
}
fn default_qbit_url() -> String {
    "http://127.0.0.1:8081".to_string()
}
fn default_seerr_url() -> String {
    "http://127.0.0.1:5055".to_string()
}
fn default_sabnzbd_url() -> String {
    "http://127.0.0.1:8085".to_string()
}

impl Default for EndpointsConfig {
    fn default() -> Self {
        Self {
            jellyfin_url: default_jellyfin_url(),
            radarr_url: default_radarr_url(),
            sonarr_url: default_sonarr_url(),
            prowlarr_url: default_prowlarr_url(),
            bazarr_url: default_bazarr_url(),
            qbit_url: default_qbit_url(),
            seerr_url: default_seerr_url(),
            sabnzbd_url: default_sabnzbd_url(),
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct TmdbConfig {
    /// Optional user override for the TMDB v4 Read Access Token.
    #[serde(default)]
    pub read_access_token: Option<String>,
}

impl Config {
    pub fn default_config_path() -> PathBuf {
        let base = dirs::config_dir().unwrap_or_else(|| PathBuf::from(".config"));
        base.join("assemblrr").join("config.toml")
    }

    pub fn default_state_dir() -> PathBuf {
        dirs::state_dir()
            .or_else(dirs::data_local_dir)
            .unwrap_or_else(|| PathBuf::from(".local/state"))
            .join("assemblrr")
    }

    pub fn default_install_dir() -> PathBuf {
        dirs::home_dir()
            .unwrap_or_else(|| PathBuf::from("."))
            .join("assemblrr")
    }

    pub fn default_media_dir() -> PathBuf {
        dirs::home_dir()
            .unwrap_or_else(|| PathBuf::from("."))
            .join("assemblrr-media")
    }

    pub fn load(path: &Path) -> CoreResult<Option<Self>> {
        if !path.exists() {
            return Ok(None);
        }
        let raw = fs::read_to_string(path)?;
        let parsed: Self = toml::from_str(&raw)
            .map_err(|e| CoreError::ConfigFormat(format!("invalid {}: {e}", path.display())))?;
        Ok(Some(parsed))
    }

    pub fn save(&self, path: &Path) -> CoreResult<()> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
            set_dir_mode_0700(parent);
        }
        let rendered = toml::to_string_pretty(self)
            .map_err(|e| CoreError::ConfigFormat(format!("failed to render config.toml: {e}")))?;
        write_private_file(path, &rendered)?;
        Ok(())
    }

    pub fn secrets_dir(&self) -> PathBuf {
        self.paths.install_dir.join("secrets")
    }

    /// Extracts host port from `endpoints.bazarr_url`, defaulting to 6767.
    pub fn bazarr_host_port(&self) -> u16 {
        self.endpoints
            .bazarr_url
            .rsplit(':')
            .next()
            .and_then(|s| s.split('/').next())
            .and_then(|p| p.parse::<u16>().ok())
            .unwrap_or(6767)
    }

    /// Generates the write-only `.env` file strictly for Docker Compose variable substitution.
    pub fn render_compose_env(&self) -> String {
        let pf = if self.vpn.port_forwarding { "on" } else { "off" };
        let bazarr_port = self.bazarr_host_port();
        let install_dir = format_compose_path(&self.paths.install_dir);
        let media_dir = format_compose_path(&self.paths.media_dir);
        format!(
            "# Auto-generated by assemblrr v2 (write-only for Docker Compose).\n\
             # Edit config.toml or use `naelu` / `assemblrr` instead.\n\
             PUID={puid}\n\
             PGID={pgid}\n\
             TZ={tz}\n\
             INSTALL_DIRECTORY={install_dir}\n\
             MEDIA_DIRECTORY={media_dir}\n\
             BAZARR_PORT={bazarr_port}\n\
             VPN_SERVICE={vpn_provider}\n\
             VPN_TYPE={vpn_type}\n\
             WIREGUARD_ADDRESSES={wg_addrs}\n\
             PORT_FORWARD_ONLY={pf}\n\
             VPN_PORT_FORWARDING={pf}\n",
            puid = self.account.puid,
            pgid = self.account.pgid,
            tz = self.account.timezone,
            install_dir = install_dir,
            media_dir = media_dir,
            bazarr_port = bazarr_port,
            vpn_provider = self.vpn.provider,
            vpn_type = self.vpn.vpn_type,
            wg_addrs = self.vpn.wireguard_addresses,
            pf = pf,
        )
    }

    /// Resolves an explicit power-user TMDB Read Access Token override.
    ///
    /// By default, discovery uses the local Seerr container so no TMDB key
    /// ever needs to be bundled. Users can still opt into direct TMDB via
    /// `tmdb.read_access_token` in `config.toml` or `ASSEMBLRR_TMDB_TOKEN`.
    pub fn resolve_explicit_tmdb_token(&self) -> Option<String> {
        if let Some(tok) = self.tmdb.read_access_token.as_deref() {
            let trimmed = tok.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_string());
            }
        }
        if let Ok(val) = std::env::var("ASSEMBLRR_TMDB_TOKEN") {
            let trimmed = val.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_string());
            }
        }
        None
    }

    /// Reads the local Seerr API key from `<install_dir>/config/seerr/settings.json`.
    pub fn read_seerr_api_key(&self) -> Option<String> {
        read_seerr_api_key(&self.paths.install_dir)
    }

    /// Resolves the TMDB Read Access Token using clean precedence:
    /// 1. Explicit override in `config.toml`
    /// 2. `ASSEMBLRR_TMDB_TOKEN` environment variable
    /// 3. User-only file `secrets/tmdb_token.txt` or `$XDG_CONFIG_HOME/assemblrr/tmdb.token`
    /// 4. Compile-time bundled read-only default token (`ASSEMBLRR_DEFAULT_TMDB_TOKEN`)
    pub fn resolve_tmdb_token(&self, config_path: &Path) -> Option<String> {
        if let Some(tok) = self.tmdb.read_access_token.as_deref() {
            let trimmed = tok.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_string());
            }
        }
        resolve_tmdb_token_global(Some(&self.secrets_dir()), config_path.parent())
    }

    /// Reads an *arr service API key from its container-generated `config.xml`.
    pub fn read_arr_api_key(&self, service: &str) -> Option<String> {
        let xml_path = self
            .paths
            .install_dir
            .join("config")
            .join(service)
            .join("config.xml");
        let content = fs::read_to_string(xml_path).ok()?;
        extract_xml_tag(&content, "ApiKey")
    }

    /// Reads the Jellyfin API key from `secrets/jellyfin_api_key.txt`.
    pub fn read_jellyfin_api_key(&self) -> Option<String> {
        read_trimmed_file(&self.secrets_dir().join("jellyfin_api_key.txt"))
    }
}

pub fn resolve_tmdb_token_global(
    secrets_dir: Option<&Path>,
    config_dir: Option<&Path>,
) -> Option<String> {
    if let Ok(val) = std::env::var("ASSEMBLRR_TMDB_TOKEN") {
        let trimmed = val.trim();
        if !trimmed.is_empty() {
            return Some(trimmed.to_string());
        }
    }
    if let Some(sec) = secrets_dir {
        if let Some(tok) = read_trimmed_file(&sec.join("tmdb_token.txt")) {
            return Some(tok);
        }
    }
    if let Some(cfg) = config_dir {
        if let Some(tok) = read_trimmed_file(&cfg.join("tmdb.token")) {
            return Some(tok);
        }
    }
    if let Some(cfg_base) = dirs::config_dir() {
        if let Some(tok) = read_trimmed_file(&cfg_base.join("assemblrr").join("tmdb.token")) {
            return Some(tok);
        }
    }
    if let Some(home) = dirs::home_dir() {
        if let Some(tok) =
            read_trimmed_file(&home.join(".config").join("assemblrr").join("tmdb.token"))
        {
            return Some(tok);
        }
    }
    option_env!("ASSEMBLRR_DEFAULT_TMDB_TOKEN")
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
}

pub fn read_seerr_api_key(install_dir: &Path) -> Option<String> {
    let path = install_dir
        .join("config")
        .join("seerr")
        .join("settings.json");
    let raw = fs::read_to_string(path).ok()?;
    let json: serde_json::Value = serde_json::from_str(&raw).ok()?;
    json.get("main")
        .and_then(|m| m.get("apiKey"))
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
}

pub fn read_trimmed_file(path: &Path) -> Option<String> {
    let raw = fs::read_to_string(path).ok()?;
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

pub fn extract_xml_tag(xml: &str, tag: &str) -> Option<String> {
    let open = format!("<{tag}>");
    let close = format!("</{tag}>");
    let start = xml.find(&open)? + open.len();
    let end = xml[start..].find(&close)?;
    let val = xml[start..start + end].trim();
    if val.is_empty() {
        None
    } else {
        Some(val.to_string())
    }
}

pub fn write_private_file(path: &Path, content: &str) -> CoreResult<()> {
    use std::io::Write;
    use std::sync::atomic::{AtomicU64, Ordering};

    static TMP_COUNTER: AtomicU64 = AtomicU64::new(0);

    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent)?;

    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("private");
    let pid = std::process::id();
    let seq = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let tmp_path = parent.join(format!(".{file_name}.tmp.{pid}.{seq}"));

    let write_res = (|| -> std::io::Result<()> {
        let mut opts = fs::OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let mut file = opts.open(&tmp_path)?;
        file.write_all(content.as_bytes())?;
        file.sync_all()?;
        Ok(())
    })();

    if let Err(err) = write_res {
        let _ = fs::remove_file(&tmp_path);
        return Err(err.into());
    }

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(&tmp_path, fs::Permissions::from_mode(0o600));
    }

    if let Err(err) = fs::rename(&tmp_path, path) {
        #[cfg(windows)]
        {
            let _ = fs::remove_file(path);
            if fs::rename(&tmp_path, path).is_ok() {
                return Ok(());
            }
        }
        let _ = fs::remove_file(&tmp_path);
        return Err(err.into());
    }
    Ok(())
}

pub fn format_compose_path(path: &Path) -> String {
    normalize_compose_path_str(&path.display().to_string())
}

pub fn normalize_compose_path_str(raw: &str) -> String {
    raw.replace('\\', "/")
}

pub fn set_dir_mode_0700(path: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o700));
    }
    #[cfg(not(unix))]
    {
        let _ = path;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn config_round_trip_and_write_only_env() {
        let dir = tempdir().unwrap();
        let cfg_path = dir.path().join("config.toml");
        let cfg = Config {
            schema_version: 2,
            installed: true,
            paths: PathsConfig {
                install_dir: dir.path().join("stack"),
                media_dir: dir.path().join("media"),
            },
            account: AccountConfig {
                username: "alex".to_string(),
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
                selected_indexers: vec![],
            },
            vpn: VpnConfig {
                enabled: true,
                provider: "protonvpn".to_string(),
                vpn_type: "wireguard".to_string(),
                wireguard_addresses: "10.2.0.2/32".to_string(),
                port_forwarding: false,
            },
            features: FeaturesConfig::default(),
            usenet: UsenetConfig::default(),
            endpoints: EndpointsConfig::default(),
            tmdb: TmdbConfig::default(),
        };

        assert!(cfg.features.seerr_enabled);
        cfg.save(&cfg_path).unwrap();
        let loaded = Config::load(&cfg_path).unwrap().unwrap();
        assert_eq!(loaded, cfg);

        let env_text = cfg.render_compose_env();
        assert!(env_text.contains("PUID=1000"));
        assert!(env_text.contains("TZ=Europe/Athens"));
        assert!(env_text.contains("VPN_SERVICE=protonvpn"));
        assert!(env_text.contains("WIREGUARD_ADDRESSES=10.2.0.2/32"));
    }

    #[test]
    fn extracts_xml_api_key() {
        let xml = "<Config>\n  <ApiKey>abc123def456</ApiKey>\n</Config>";
        assert_eq!(
            extract_xml_tag(xml, "ApiKey").as_deref(),
            Some("abc123def456")
        );
        assert_eq!(extract_xml_tag(xml, "Missing"), None);
    }

    #[test]
    fn normalizes_windows_paths_for_compose_env() {
        assert_eq!(
            normalize_compose_path_str(r"C:\Users\alex\assemblrr-media"),
            "C:/Users/alex/assemblrr-media"
        );
        assert_eq!(
            normalize_compose_path_str("/home/alex/assemblrr-media"),
            "/home/alex/assemblrr-media"
        );
    }
}
