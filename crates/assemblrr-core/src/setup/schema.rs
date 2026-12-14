use std::collections::BTreeMap;

use assemblrr_protocol::{
    FieldType, FieldVisibility, PreflightReport, SelectOption, SetupField, SetupSchemaResponse,
    SetupStep,
};
use serde_json::json;

use crate::config::Config;

/// Canonical single-source-of-truth setup schema (ADR 0005).
///
/// Consumed identically by `naelu`'s onboarding wizard and future `assemblrr` CLI/TUI.
/// `seerr_enabled` defaults to `false` for `naelu` (`cli_mode = false`).
pub fn build_setup_schema(
    preflight: PreflightReport,
    existing: Option<&Config>,
    cli_mode: bool,
) -> SetupSchemaResponse {
    let installed = existing.map(|c| c.installed).unwrap_or(false);

    let default_user = existing
        .map(|c| c.account.username.clone())
        .unwrap_or_else(|| {
            std::env::var("USER")
                .or_else(|_| std::env::var("USERNAME"))
                .unwrap_or_else(|_| "admin".to_string())
        });
    let default_install = existing
        .map(|c| c.paths.install_dir.display().to_string())
        .unwrap_or_else(|| preflight.default_install_dir.clone());
    let default_media = existing
        .map(|c| c.paths.media_dir.display().to_string())
        .unwrap_or_else(|| preflight.default_media_dir.clone());
    let default_quality = existing
        .map(|c| c.media.quality_tier.clone())
        .unwrap_or_else(|| "4k".to_string());
    let default_gpu = existing
        .map(|c| c.media.gpu_transcoding.clone())
        .unwrap_or_else(|| preflight.detected_gpu.clone());
    let default_tz = existing
        .map(|c| c.account.timezone.clone())
        .unwrap_or_else(|| preflight.timezone.clone());
    let default_vpn_enabled = existing.map(|c| c.vpn.enabled).unwrap_or(false);
    let default_vpn_provider = existing
        .map(|c| c.vpn.provider.clone())
        .unwrap_or_else(|| "protonvpn".to_string());
    let default_vpn_type = existing
        .map(|c| c.vpn.vpn_type.clone())
        .unwrap_or_else(|| "wireguard".to_string());
    let default_wg_addr = existing
        .map(|c| c.vpn.wireguard_addresses.clone())
        .unwrap_or_default();
    let default_seerr = existing
        .map(|c| c.features.seerr_enabled)
        .unwrap_or(cli_mode);

    let mut vpn_on = BTreeMap::new();
    vpn_on.insert("vpn_enabled".to_string(), json!(true));

    let mut vpn_wg = vpn_on.clone();
    vpn_wg.insert("vpn_type".to_string(), json!("wireguard"));

    let mut vpn_ovpn = vpn_on.clone();
    vpn_ovpn.insert("vpn_type".to_string(), json!("openvpn"));

    let steps = vec![
        SetupStep {
            id: "account".to_string(),
            title: "Cinema Account".to_string(),
            description: "Single username and password used across naelu and your local stack."
                .to_string(),
            presentation: None,
            verify_endpoint: Some("/v1/setup/verify/account".to_string()),
            fields: vec![
                SetupField {
                    id: "auth_username".to_string(),
                    label: "Username".to_string(),
                    description: Some("Used to sign in to naelu and Jellyfin.".to_string()),
                    field_type: FieldType::Text,
                    required: true,
                    secret: false,
                    visibility: FieldVisibility::Express,
                    default_value: Some(json!(default_user)),
                    options: vec![],
                    when: BTreeMap::new(),
                    placeholder: Some("admin".to_string()),
                },
                SetupField {
                    id: "auth_password".to_string(),
                    label: "Password".to_string(),
                    description: Some(
                        "Stored user-only (0600) under secrets/. Leave empty when updating if unchanged."
                            .to_string(),
                    ),
                    field_type: FieldType::Password,
                    required: !installed,
                    secret: true,
                    visibility: FieldVisibility::Express,
                    default_value: None,
                    options: vec![],
                    when: BTreeMap::new(),
                    placeholder: Some("••••••••".to_string()),
                },
                SetupField {
                    id: "timezone".to_string(),
                    label: "Timezone".to_string(),
                    description: Some("IANA timezone for container schedules and logs.".to_string()),
                    field_type: FieldType::Text,
                    required: true,
                    secret: false,
                    visibility: FieldVisibility::Advanced,
                    default_value: Some(json!(default_tz)),
                    options: vec![],
                    when: BTreeMap::new(),
                    placeholder: Some("Europe/Athens".to_string()),
                },
            ],
        },
        SetupStep {
            id: "storage".to_string(),
            title: "Library Storage".to_string(),
            description:
                "Choose where container configs and your movie/TV media library live on disk."
                    .to_string(),
            presentation: Some("disk_picker".to_string()),
            verify_endpoint: Some("/v1/setup/verify/storage".to_string()),
            fields: vec![
                SetupField {
                    id: "media_dir".to_string(),
                    label: "Media Library Path".to_string(),
                    description: Some(
                        "Existing movies/TV folders plug directly in untouched.".to_string(),
                    ),
                    field_type: FieldType::Path,
                    required: true,
                    secret: false,
                    visibility: FieldVisibility::Express,
                    default_value: Some(json!(default_media)),
                    options: vec![],
                    when: BTreeMap::new(),
                    placeholder: Some(preflight.default_media_dir.clone()),
                },
                SetupField {
                    id: "install_dir".to_string(),
                    label: "Stack Config Directory".to_string(),
                    description: Some(
                        "Holds container configs, secrets/, and generated Docker Compose files."
                            .to_string(),
                    ),
                    field_type: FieldType::Path,
                    required: true,
                    secret: false,
                    visibility: FieldVisibility::Advanced,
                    default_value: Some(json!(default_install)),
                    options: vec![],
                    when: BTreeMap::new(),
                    placeholder: Some(preflight.default_install_dir.clone()),
                },
            ],
        },
        SetupStep {
            id: "quality".to_string(),
            title: "Video Quality & Hardware".to_string(),
            description:
                "Desktop naelu direct-plays untouched 4K HDR via libmpv; GPU transcoding serves TVs/phones."
                    .to_string(),
            presentation: Some("quality_cards".to_string()),
            verify_endpoint: None,
            fields: vec![
                SetupField {
                    id: "quality_tier".to_string(),
                    label: "Preferred Quality".to_string(),
                    description: None,
                    field_type: FieldType::Select,
                    required: true,
                    secret: false,
                    visibility: FieldVisibility::Express,
                    default_value: Some(json!(default_quality)),
                    options: vec![
                        SelectOption {
                            value: "4k".to_string(),
                            label: "4K HDR (2160p)".to_string(),
                            description: Some("Best visual fidelity, larger storage footprint.".to_string()),
                        },
                        SelectOption {
                            value: "1080p".to_string(),
                            label: "Full HD (1080p)".to_string(),
                            description: Some("Balanced quality and compact disk usage.".to_string()),
                        },
                        SelectOption {
                            value: "any".to_string(),
                            label: "Any Available".to_string(),
                            description: Some("Fastest grabs regardless of resolution.".to_string()),
                        },
                    ],
                    when: BTreeMap::new(),
                    placeholder: None,
                },
                SetupField {
                    id: "gpu_transcoding".to_string(),
                    label: "Jellyfin GPU Hardware Acceleration".to_string(),
                    description: Some(format!("Detected host GPU: {}", preflight.detected_gpu)),
                    field_type: FieldType::Select,
                    required: true,
                    secret: false,
                    visibility: FieldVisibility::Express,
                    default_value: Some(json!(default_gpu)),
                    options: vec![
                        SelectOption {
                            value: "amd".to_string(),
                            label: "AMD (VA-API)".to_string(),
                            description: Some("/dev/dri passthrough".to_string()),
                        },
                        SelectOption {
                            value: "intel".to_string(),
                            label: "Intel (Quick Sync / VA-API)".to_string(),
                            description: Some("/dev/dri passthrough".to_string()),
                        },
                        SelectOption {
                            value: "nvidia".to_string(),
                            label: "NVIDIA (NVENC)".to_string(),
                            description: Some("NVIDIA Container Toolkit".to_string()),
                        },
                        SelectOption {
                            value: "none".to_string(),
                            label: "CPU Only".to_string(),
                            description: Some("No GPU passthrough".to_string()),
                        },
                    ],
                    when: BTreeMap::new(),
                    placeholder: None,
                },
                SetupField {
                    id: "seerr_enabled".to_string(),
                    label: "Enable Optional Seerr Web UI".to_string(),
                    description: Some(
                        "Off by default for naelu (naelu has built-in discovery & requests)."
                            .to_string(),
                    ),
                    field_type: FieldType::Toggle,
                    required: false,
                    secret: false,
                    visibility: FieldVisibility::Advanced,
                    default_value: Some(json!(default_seerr)),
                    options: vec![],
                    when: BTreeMap::new(),
                    placeholder: None,
                },
            ],
        },
        SetupStep {
            id: "vpn".to_string(),
            title: "Privacy Tunnel (Optional VPN)".to_string(),
            description: "Route torrent downloads through Gluetun with kill-switch protection."
                .to_string(),
            presentation: Some("tunnel_check".to_string()),
            verify_endpoint: Some("/v1/setup/verify/vpn".to_string()),
            fields: vec![
                SetupField {
                    id: "vpn_enabled".to_string(),
                    label: "Enable VPN Tunnel".to_string(),
                    description: None,
                    field_type: FieldType::Toggle,
                    required: false,
                    secret: false,
                    visibility: FieldVisibility::Express,
                    default_value: Some(json!(default_vpn_enabled)),
                    options: vec![],
                    when: BTreeMap::new(),
                    placeholder: None,
                },
                SetupField {
                    id: "vpn_provider".to_string(),
                    label: "VPN Provider".to_string(),
                    description: None,
                    field_type: FieldType::Select,
                    required: true,
                    secret: false,
                    visibility: FieldVisibility::Express,
                    default_value: Some(json!(default_vpn_provider)),
                    options: vec![
                        SelectOption { value: "protonvpn".to_string(), label: "Proton VPN".to_string(), description: None },
                        SelectOption { value: "mullvad".to_string(), label: "Mullvad".to_string(), description: None },
                        SelectOption { value: "surfshark".to_string(), label: "Surfshark".to_string(), description: None },
                        SelectOption { value: "nordvpn".to_string(), label: "NordVPN".to_string(), description: None },
                        SelectOption { value: "pia".to_string(), label: "Private Internet Access".to_string(), description: None },
                        SelectOption { value: "airvpn".to_string(), label: "AirVPN".to_string(), description: None },
                    ],
                    when: vpn_on.clone(),
                    placeholder: None,
                },
                SetupField {
                    id: "vpn_type".to_string(),
                    label: "Protocol".to_string(),
                    description: None,
                    field_type: FieldType::Select,
                    required: true,
                    secret: false,
                    visibility: FieldVisibility::Express,
                    default_value: Some(json!(default_vpn_type)),
                    options: vec![
                        SelectOption { value: "wireguard".to_string(), label: "WireGuard (Recommended)".to_string(), description: None },
                        SelectOption { value: "openvpn".to_string(), label: "OpenVPN".to_string(), description: None },
                    ],
                    when: vpn_on,
                    placeholder: None,
                },
                SetupField {
                    id: "wireguard_private_key".to_string(),
                    label: "WireGuard Private Key".to_string(),
                    description: None,
                    field_type: FieldType::Password,
                    required: true,
                    secret: true,
                    visibility: FieldVisibility::Express,
                    default_value: None,
                    options: vec![],
                    when: vpn_wg.clone(),
                    placeholder: Some("Base64 WireGuard private key".to_string()),
                },
                SetupField {
                    id: "wireguard_addresses".to_string(),
                    label: "WireGuard Address".to_string(),
                    description: None,
                    field_type: FieldType::Text,
                    required: true,
                    secret: false,
                    visibility: FieldVisibility::Express,
                    default_value: Some(json!(default_wg_addr)),
                    options: vec![],
                    when: vpn_wg,
                    placeholder: Some("10.2.0.2/32".to_string()),
                },
                SetupField {
                    id: "openvpn_user".to_string(),
                    label: "OpenVPN Username".to_string(),
                    description: None,
                    field_type: FieldType::Text,
                    required: true,
                    secret: false,
                    visibility: FieldVisibility::Express,
                    default_value: None,
                    options: vec![],
                    when: vpn_ovpn.clone(),
                    placeholder: None,
                },
                SetupField {
                    id: "openvpn_password".to_string(),
                    label: "OpenVPN Password".to_string(),
                    description: None,
                    field_type: FieldType::Password,
                    required: true,
                    secret: true,
                    visibility: FieldVisibility::Express,
                    default_value: None,
                    options: vec![],
                    when: vpn_ovpn,
                    placeholder: None,
                },
            ],
        },
    ];

    SetupSchemaResponse {
        schema_version: 2,
        installed,
        preflight,
        steps,
    }
}
