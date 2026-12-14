use std::fs;
use std::path::Path;

use crate::config::write_private_file;
use crate::docker::DockerRunner;
use crate::error::CoreResult;

const RECYCLARR_YML: &str = include_str!("../../../../templates/recyclarr/recyclarr.yml");
const INCLUDES: &[(&str, &str)] = &[
    (
        "radarr-1080p-bluray.yml",
        include_str!("../../../../templates/recyclarr/includes/radarr-1080p-bluray.yml"),
    ),
    (
        "radarr-1080p-web.yml",
        include_str!("../../../../templates/recyclarr/includes/radarr-1080p-web.yml"),
    ),
    (
        "radarr-4k-bluray.yml",
        include_str!("../../../../templates/recyclarr/includes/radarr-4k-bluray.yml"),
    ),
    (
        "radarr-4k-web.yml",
        include_str!("../../../../templates/recyclarr/includes/radarr-4k-web.yml"),
    ),
    (
        "radarr-soft-cfs.yml",
        include_str!("../../../../templates/recyclarr/includes/radarr-soft-cfs.yml"),
    ),
    (
        "sonarr-1080p-web.yml",
        include_str!("../../../../templates/recyclarr/includes/sonarr-1080p-web.yml"),
    ),
    (
        "sonarr-4k-web.yml",
        include_str!("../../../../templates/recyclarr/includes/sonarr-4k-web.yml"),
    ),
    (
        "sonarr-soft-cfs.yml",
        include_str!("../../../../templates/recyclarr/includes/sonarr-soft-cfs.yml"),
    ),
];

/// Returns `(preferred_recyclarr_name, stock_fallback_name)` matching `lib/quality.sh`.
pub fn quality_profile_target(kind: &str, tier: &str, source: &str) -> (&'static str, &'static str) {
    match tier.to_ascii_lowercase().as_str() {
        "4k" | "uhd" => {
            if kind == "sonarr" || source.eq_ignore_ascii_case("web") {
                ("assemblrr 4K WEB", "Ultra-HD")
            } else {
                ("assemblrr 4K Bluray + WEB", "Ultra-HD")
            }
        }
        "1080p" | "hd" => {
            if kind == "sonarr" || source.eq_ignore_ascii_case("web") {
                ("assemblrr 1080p WEB", "HD-1080p")
            } else {
                ("assemblrr 1080p Bluray + WEB", "HD-1080p")
            }
        }
        _ => ("Any", "Any"),
    }
}

/// Writes Recyclarr YAML templates (`0600` for `recyclarr.yml`) and runs `recyclarr sync`.
pub async fn sync_recyclarr(
    install_dir: &Path,
    radarr_key: &str,
    sonarr_key: &str,
    docker: &dyn DockerRunner,
) -> CoreResult<()> {
    let rec_dir = install_dir.join("config/recyclarr");
    let inc_dir = rec_dir.join("includes");
    fs::create_dir_all(&inc_dir)?;

    let rendered = RECYCLARR_YML
        .replace("${RADARR_API_KEY}", radarr_key)
        .replace("${SONARR_API_KEY}", sonarr_key);
    write_private_file(&rec_dir.join("recyclarr.yml"), &rendered)?;

    for (name, content) in INCLUDES {
        fs::write(inc_dir.join(name), content)?;
    }

    docker
        .exec_in_container("recyclarr", &["recyclarr", "sync"])
        .await?;
    Ok(())
}
