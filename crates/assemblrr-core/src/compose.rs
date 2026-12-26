use std::fs;
use std::path::{Path, PathBuf};

use crate::config::{write_private_file, Config};
use crate::error::CoreResult;

pub const BASE_YAML: &str = include_str!("../../../compose/base.yaml");
pub const DIRECT_ACCESS_YAML: &str = include_str!("../../../compose/direct-access.yaml");
pub const VPN_YAML: &str = include_str!("../../../compose/vpn.yaml");
pub const SEERR_YAML: &str = include_str!("../../../compose/seerr.yaml");
pub const BYPARR_YAML: &str = include_str!("../../../compose/byparr.yaml");
pub const USENET_YAML: &str = include_str!("../../../compose/usenet.yaml");
pub const GPU_AMD_YAML: &str = include_str!("../../../compose/gpu-amd.yaml");
pub const GPU_INTEL_YAML: &str = include_str!("../../../compose/gpu-intel.yaml");
pub const GPU_NVIDIA_YAML: &str = include_str!("../../../compose/gpu-nvidia.yaml");

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EmbeddedOverlay {
    pub filename: &'static str,
    pub contents: &'static str,
}

pub fn selected_overlays(cfg: &Config) -> Vec<EmbeddedOverlay> {
    selected_overlays_for_os(cfg, cfg!(windows))
}

pub fn selected_overlays_for_os(cfg: &Config, is_windows: bool) -> Vec<EmbeddedOverlay> {
    let mut overlays = vec![EmbeddedOverlay {
        filename: "base.yaml",
        contents: BASE_YAML,
    }];

    if cfg.vpn.enabled {
        overlays.push(EmbeddedOverlay {
            filename: "vpn.yaml",
            contents: VPN_YAML,
        });
    } else {
        overlays.push(EmbeddedOverlay {
            filename: "direct-access.yaml",
            contents: DIRECT_ACCESS_YAML,
        });
    }

    match cfg.media.gpu_transcoding.to_ascii_lowercase().as_str() {
        "amd" | "vaapi" if !is_windows => overlays.push(EmbeddedOverlay {
            filename: "gpu-amd.yaml",
            contents: GPU_AMD_YAML,
        }),
        "intel" | "qsv" if !is_windows => overlays.push(EmbeddedOverlay {
            filename: "gpu-intel.yaml",
            contents: GPU_INTEL_YAML,
        }),
        "nvidia" | "nvenc" => overlays.push(EmbeddedOverlay {
            filename: "gpu-nvidia.yaml",
            contents: GPU_NVIDIA_YAML,
        }),
        _ => {}
    }

    if cfg.features.seerr_enabled {
        overlays.push(EmbeddedOverlay {
            filename: "seerr.yaml",
            contents: SEERR_YAML,
        });
    }

    if cfg.features.byparr_enabled {
        overlays.push(EmbeddedOverlay {
            filename: "byparr.yaml",
            contents: BYPARR_YAML,
        });
    }

    if cfg.features.usenet_enabled {
        overlays.push(EmbeddedOverlay {
            filename: "usenet.yaml",
            contents: USENET_YAML,
        });
    }

    overlays
}

/// Writes embedded Compose overlays and write-only `.env` into `install_dir`,
/// returning the ordered list of `-f` compose file paths.
pub fn materialize_compose_files(cfg: &Config) -> CoreResult<Vec<PathBuf>> {
    let compose_dir = cfg.paths.install_dir.join("compose");
    fs::create_dir_all(&compose_dir)?;

    let overlays = selected_overlays(cfg);
    let mut paths = Vec::with_capacity(overlays.len() + 1);
    for ov in overlays {
        let p = compose_dir.join(ov.filename);
        fs::write(&p, ov.contents)?;
        paths.push(p);
    }

    let custom = compose_dir.join("custom.yaml");
    if custom.exists() {
        paths.push(custom);
    }

    let env_path = cfg.paths.install_dir.join(".env");
    write_private_file(&env_path, &cfg.render_compose_env())?;

    Ok(paths)
}

/// Returns the expected list of compose files already on disk for an installed config.
pub fn compose_file_paths(cfg: &Config) -> Vec<PathBuf> {
    let compose_dir = cfg.paths.install_dir.join("compose");
    let mut paths: Vec<PathBuf> = selected_overlays(cfg)
        .into_iter()
        .map(|ov| compose_dir.join(ov.filename))
        .collect();
    let custom = compose_dir.join("custom.yaml");
    if custom.exists() {
        paths.push(custom);
    }
    paths
}

pub fn ensure_media_directories(media_dir: &Path) -> CoreResult<()> {
    for sub in [
        "torrents/movies",
        "torrents/tv",
        "torrents/incomplete",
        "usenet/incomplete",
        "usenet/complete/movies",
        "usenet/complete/tv",
        "media/movies",
        "media/tv",
    ] {
        fs::create_dir_all(media_dir.join(sub))?;
    }
    Ok(())
}

/// Pre-creates container bind-mount config directories as the current desktop user
/// so Docker does not create them owned by root on first `compose up`.
pub fn ensure_config_directories(install_dir: &Path) -> CoreResult<()> {
    let config_root = install_dir.join("config");
    for svc in [
        "jellyfin",
        "qbittorrent",
        "sonarr",
        "radarr",
        "prowlarr",
        "recyclarr",
        "bazarr",
        "gluetun",
        "seerr",
        "sabnzbd",
    ] {
        fs::create_dir_all(config_root.join(svc))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{
        AccountConfig, EndpointsConfig, FeaturesConfig, MediaConfig, PathsConfig, TmdbConfig,
        UsenetConfig, VpnConfig,
    };

    fn sample_cfg() -> Config {
        Config {
            schema_version: 2,
            installed: true,
            paths: PathsConfig {
                install_dir: PathBuf::from("/tmp/assemblrr-test"),
                media_dir: PathBuf::from("/tmp/assemblrr-media"),
            },
            account: AccountConfig {
                username: "user".to_string(),
                puid: 1000,
                pgid: 1000,
                timezone: "UTC".to_string(),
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
            vpn: VpnConfig::default(),
            features: FeaturesConfig::default(),
            usenet: UsenetConfig::default(),
            endpoints: EndpointsConfig::default(),
            tmdb: TmdbConfig::default(),
        }
    }

    #[test]
    fn default_naelu_overlays_exclude_seerr() {
        let cfg = sample_cfg();
        let names: Vec<&str> = selected_overlays(&cfg)
            .into_iter()
            .map(|o| o.filename)
            .collect();
        assert_eq!(names, vec!["base.yaml", "direct-access.yaml", "gpu-amd.yaml"]);
        assert!(!names.contains(&"seerr.yaml"));
        assert!(!BASE_YAML.contains("seerr:"));
    }

    #[test]
    fn vpn_and_optional_overlays_select_cleanly() {
        let mut cfg = sample_cfg();
        cfg.vpn.enabled = true;
        cfg.media.gpu_transcoding = "nvidia".to_string();
        cfg.features.seerr_enabled = true;
        cfg.features.byparr_enabled = true;
        cfg.features.usenet_enabled = true;
        let names: Vec<&str> = selected_overlays(&cfg)
            .into_iter()
            .map(|o| o.filename)
            .collect();
        assert_eq!(
            names,
            vec![
                "base.yaml",
                "vpn.yaml",
                "gpu-nvidia.yaml",
                "seerr.yaml",
                "byparr.yaml",
                "usenet.yaml",
            ]
        );
    }

    #[test]
    fn windows_omits_linux_dev_dri_gpu_overlays() {
        let mut cfg = sample_cfg();
        cfg.media.gpu_transcoding = "amd".to_string();
        let names: Vec<&str> = selected_overlays_for_os(&cfg, true)
            .into_iter()
            .map(|o| o.filename)
            .collect();
        assert_eq!(names, vec!["base.yaml", "direct-access.yaml"]);

        cfg.media.gpu_transcoding = "nvidia".to_string();
        let nv_names: Vec<&str> = selected_overlays_for_os(&cfg, true)
            .into_iter()
            .map(|o| o.filename)
            .collect();
        assert_eq!(
            nv_names,
            vec!["base.yaml", "direct-access.yaml", "gpu-nvidia.yaml"]
        );
    }
}
