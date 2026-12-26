use std::collections::BTreeMap;

use assemblrr_protocol::{
    FieldType, FieldVisibility, PreflightReport, SelectOption, SetupField, SetupSchemaResponse,
    SetupStep,
};
use serde_json::json;

use crate::config::{read_trimmed_file, Config};

/// Canonical single-source-of-truth setup schema (ADR 0005).
///
/// Covers Account, Storage, Quality & Hardware, Subtitle Languages, Privacy/VPN,
/// and Optional Services. Indexers and subtitle providers are never hardcoded or
/// pre-selected here — users search and add them dynamically after stack boot.
pub fn build_setup_schema(
    preflight: PreflightReport,
    existing: Option<&Config>,
    cli_mode: bool,
) -> SetupSchemaResponse {
    build_setup_schema_for_os(preflight, existing, cli_mode, cfg!(windows))
}

pub fn build_setup_schema_for_os(
    preflight: PreflightReport,
    existing: Option<&Config>,
    cli_mode: bool,
    is_windows: bool,
) -> SetupSchemaResponse {
    let installed = existing.map(|c| c.installed).unwrap_or(false);
    // Compose creates empty files for the inactive VPN protocol. Only a
    // nonempty saved credential can be omitted from a later settings edit.
    let has_secret = |name: &str| {
        existing
            .and_then(|c| read_trimmed_file(&c.secrets_dir().join(name)))
            .is_some()
    };
    let has_saved_password = has_secret("auth_password.txt");
    let has_saved_wg_key = has_secret("wireguard_private_key.txt");
    let has_saved_ovpn_user = has_secret("openvpn_user.txt");
    let has_saved_ovpn_pass = has_secret("openvpn_password.txt");
    let has_saved_usenet_user = has_secret("usenet_user.txt");
    let has_saved_usenet_pass = has_secret("usenet_password.txt");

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
    let default_source = existing
        .map(|c| c.media.quality_source.clone())
        .unwrap_or_else(|| "bluray".to_string());
    let mut default_gpu = existing
        .map(|c| c.media.gpu_transcoding.clone())
        .unwrap_or_else(|| preflight.detected_gpu.clone());
    if is_windows && matches!(default_gpu.as_str(), "amd" | "intel") {
        default_gpu = "none".to_string();
    }
    let default_tz = existing
        .map(|c| c.account.timezone.clone())
        .unwrap_or_else(|| preflight.timezone.clone());
    let default_sub_langs = existing
        .map(|c| c.media.subtitle_languages.clone())
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| vec!["en".to_string()]);
    let default_vpn_enabled = existing.map(|c| c.vpn.enabled).unwrap_or(true);
    let default_vpn_provider = existing
        .map(|c| c.vpn.provider.clone())
        .unwrap_or_else(|| "protonvpn".to_string());
    let default_vpn_type = existing
        .map(|c| c.vpn.vpn_type.clone())
        .unwrap_or_else(|| "wireguard".to_string());
    let default_vpn_pf = existing.map(|c| c.vpn.port_forwarding).unwrap_or(false);
    let default_wg_addr = existing
        .map(|c| c.vpn.wireguard_addresses.clone())
        .unwrap_or_default();
    let default_byparr = existing.map(|c| c.features.byparr_enabled).unwrap_or(true);
    let default_usenet = existing.map(|c| c.features.usenet_enabled).unwrap_or(false);
    let default_usenet_host = existing
        .map(|c| c.usenet.host.clone())
        .unwrap_or_default();
    let default_usenet_port = existing
        .map(|c| c.usenet.port.to_string())
        .unwrap_or_else(|| "563".to_string());
    let default_usenet_ssl = existing.map(|c| c.usenet.ssl).unwrap_or(true);
    let default_usenet_conn = existing
        .map(|c| c.usenet.connections.to_string())
        .unwrap_or_else(|| "8".to_string());
    let default_seerr = existing
        .map(|c| c.features.seerr_enabled)
        .unwrap_or(cli_mode);

    let mut usenet_on = BTreeMap::new();
    usenet_on.insert("usenet_enabled".to_string(), json!(true));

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
            description: if cli_mode {
                "Use one login for Jellyfin, Seerr, and your local services.".to_string()
            } else {
                "Use one login for naelu and your local services.".to_string()
            },
            presentation: None,
            verify_endpoint: Some("/v1/setup/verify/account".to_string()),
            fields: vec![
                SetupField {
                    id: "auth_username".to_string(),
                    label: "Username".to_string(),
                    description: Some(if cli_mode {
                        "Used across Jellyfin, Seerr, and every service WebUI.".to_string()
                    } else {
                        "Used across naelu and every service WebUI.".to_string()
                    }),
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
                    description: Some(if has_saved_password {
                        "Leave blank to keep your current password.".to_string()
                    } else {
                        "Choose a password for your local services.".to_string()
                    }),
                    field_type: FieldType::Password,
                    required: !has_saved_password,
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
                "Choose where your movie/TV media library and stack config live on disk."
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
            title: "Quality & Hardware".to_string(),
            description:
                "Choose the releases you prefer and how Jellyfin converts video for your devices."
                    .to_string(),
            presentation: Some("quality_cards".to_string()),
            verify_endpoint: None,
            fields: vec![
                SetupField {
                    id: "quality_tier".to_string(),
                    label: "Preferred Quality Profile".to_string(),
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
                            description: Some("Highest detail and larger files.".to_string()),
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
                    id: "quality_source".to_string(),
                    label: "Movie Source Preference".to_string(),
                    description: Some("Include Blu-ray releases or limit downloads to WEB-DL.".to_string()),
                    field_type: FieldType::Select,
                    required: true,
                    secret: false,
                    visibility: FieldVisibility::Express,
                    default_value: Some(json!(default_source)),
                    options: vec![
                        SelectOption {
                            value: "bluray".to_string(),
                            label: "Bluray + WEB".to_string(),
                            description: Some("Highest bitrate and audio fidelity.".to_string()),
                        },
                        SelectOption {
                            value: "web".to_string(),
                            label: "WEB-DL Only".to_string(),
                            description: Some("Faster downloads and smaller files.".to_string()),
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
                    options: if is_windows {
                        vec![
                            SelectOption {
                                value: "nvidia".to_string(),
                                label: "NVIDIA (NVENC)".to_string(),
                                description: Some("Docker Desktop GPU support".to_string()),
                            },
                            SelectOption {
                                value: "none".to_string(),
                                label: "CPU Only".to_string(),
                                description: Some("Software transcoding (no GPU passthrough)".to_string()),
                            },
                        ]
                    } else {
                        vec![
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
                        ]
                    },
                    when: BTreeMap::new(),
                    placeholder: None,
                },
            ],
        },
        SetupStep {
            id: "subtitles".to_string(),
            title: "Subtitles (Bazarr)".to_string(),
            description: "Choose subtitle languages for Bazarr and Jellyfin. Search and enable subtitle providers anytime in Settings → Subtitles once running."
                .to_string(),
            presentation: None,
            verify_endpoint: None,
            fields: vec![
                SetupField {
                    id: "subtitle_languages".to_string(),
                    label: "Subtitle Languages".to_string(),
                    description: Some("First selected language becomes Jellyfin's default.".to_string()),
                    field_type: FieldType::MultiSelect,
                    required: true,
                    secret: false,
                    visibility: FieldVisibility::Express,
                    default_value: Some(json!(default_sub_langs)),
                    options: vec![
                        SelectOption { value: "en".into(), label: "English".into(), description: None },
                        SelectOption { value: "el".into(), label: "Greek".into(), description: None },
                        SelectOption { value: "es".into(), label: "Spanish".into(), description: None },
                        SelectOption { value: "fr".into(), label: "French".into(), description: None },
                        SelectOption { value: "de".into(), label: "German".into(), description: None },
                        SelectOption { value: "it".into(), label: "Italian".into(), description: None },
                        SelectOption { value: "pt".into(), label: "Portuguese".into(), description: None },
                        SelectOption { value: "ja".into(), label: "Japanese".into(), description: None },
                        SelectOption { value: "ko".into(), label: "Korean".into(), description: None },
                        SelectOption { value: "nl".into(), label: "Dutch".into(), description: None },
                        SelectOption { value: "pl".into(), label: "Polish".into(), description: None },
                        SelectOption { value: "tr".into(), label: "Turkish".into(), description: None },
                        SelectOption { value: "ar".into(), label: "Arabic".into(), description: None },
                        SelectOption { value: "ru".into(), label: "Russian".into(), description: None },
                        SelectOption { value: "zh".into(), label: "Chinese".into(), description: None },
                    ],
                    when: BTreeMap::new(),
                    placeholder: None,
                },
            ],
        },
        SetupStep {
            id: "vpn".to_string(),
            title: "Privacy Tunnel (VPN)".to_string(),
            description: "Route qBittorrent (bound to tun0) and Prowlarr searches through Gluetun with kill-switch protection."
                .to_string(),
            presentation: Some("tunnel_check".to_string()),
            verify_endpoint: Some("/v1/setup/verify/vpn".to_string()),
            fields: vec![
                SetupField {
                    id: "vpn_enabled".to_string(),
                    label: "Enable VPN Tunnel (Recommended)".to_string(),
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
                        SelectOption { value: "protonvpn".into(), label: "Proton VPN".into(), description: None },
                        SelectOption { value: "surfshark".into(), label: "Surfshark".into(), description: None },
                        SelectOption { value: "mullvad".into(), label: "Mullvad".into(), description: None },
                        SelectOption { value: "nordvpn".into(), label: "NordVPN".into(), description: None },
                        SelectOption { value: "pia".into(), label: "Private Internet Access".into(), description: None },
                        SelectOption { value: "airvpn".into(), label: "AirVPN".into(), description: None },
                        SelectOption { value: "windscribe".into(), label: "Windscribe".into(), description: None },
                        SelectOption { value: "ivpn".into(), label: "IVPN".into(), description: None },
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
                        SelectOption { value: "wireguard".into(), label: "WireGuard (Recommended)".into(), description: None },
                        SelectOption { value: "openvpn".into(), label: "OpenVPN".into(), description: None },
                    ],
                    when: vpn_on.clone(),
                    placeholder: None,
                },
                SetupField {
                    id: "vpn_port_forwarding".to_string(),
                    label: "Enable VPN Port Forwarding".to_string(),
                    description: Some("Only enable if your provider supports Gluetun port forwarding.".to_string()),
                    field_type: FieldType::Toggle,
                    required: false,
                    secret: false,
                    visibility: FieldVisibility::Advanced,
                    default_value: Some(json!(default_vpn_pf)),
                    options: vec![],
                    when: vpn_on,
                    placeholder: None,
                },
                SetupField {
                    id: "wireguard_private_key".to_string(),
                    label: "WireGuard Private Key".to_string(),
                    description: has_saved_wg_key.then(|| "Leave blank to keep your saved key.".to_string()),
                    field_type: FieldType::Password,
                    required: !has_saved_wg_key,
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
                    placeholder: Some("10.14.0.2/32".to_string()),
                },
                SetupField {
                    id: "openvpn_user".to_string(),
                    label: "OpenVPN Username".to_string(),
                    description: has_saved_ovpn_user.then(|| "Leave blank to keep your saved username.".to_string()),
                    field_type: FieldType::Text,
                    required: !has_saved_ovpn_user,
                    secret: true,
                    visibility: FieldVisibility::Express,
                    default_value: None,
                    options: vec![],
                    when: vpn_ovpn.clone(),
                    placeholder: None,
                },
                SetupField {
                    id: "openvpn_password".to_string(),
                    label: "OpenVPN Password".to_string(),
                    description: has_saved_ovpn_pass.then(|| "Leave blank to keep your saved password.".to_string()),
                    field_type: FieldType::Password,
                    required: !has_saved_ovpn_pass,
                    secret: true,
                    visibility: FieldVisibility::Express,
                    default_value: None,
                    options: vec![],
                    when: vpn_ovpn,
                    placeholder: None,
                },
            ],
        },
        SetupStep {
            id: "sources".to_string(),
            title: "Optional Services".to_string(),
            description: "Choose extra services to start with your stack. After setup, add sources in Settings → Indexers."
                .to_string(),
            presentation: None,
            verify_endpoint: None,
            fields: {
                let mut fields = vec![
                    SetupField {
                        id: "byparr_enabled".to_string(),
                        label: "Enable Byparr (Cloudflare Solver)".to_string(),
                        description: Some("Optional solver proxy helping Prowlarr reach Cloudflare-protected endpoints.".to_string()),
                        field_type: FieldType::Toggle,
                        required: false,
                        secret: false,
                        visibility: FieldVisibility::Express,
                        default_value: Some(json!(default_byparr)),
                        options: vec![],
                        when: BTreeMap::new(),
                        placeholder: None,
                    },
                    SetupField {
                        id: "usenet_enabled".to_string(),
                        label: "Enable SABnzbd (Usenet)".to_string(),
                        description: Some("Optional Usenet downloader overlay (:8085), wired automatically into Radarr & Sonarr.".to_string()),
                        field_type: FieldType::Toggle,
                        required: false,
                        secret: false,
                        visibility: FieldVisibility::Advanced,
                        default_value: Some(json!(default_usenet)),
                        options: vec![],
                        when: BTreeMap::new(),
                        placeholder: None,
                    },
                    SetupField {
                        id: "usenet_host".to_string(),
                        label: "Usenet NNTP Server Host (Optional)".to_string(),
                        description: Some("Leave blank to configure your Usenet provider later in SABnzbd (:8085).".to_string()),
                        field_type: FieldType::Text,
                        required: false,
                        secret: false,
                        visibility: FieldVisibility::Advanced,
                        default_value: Some(json!(default_usenet_host)),
                        options: vec![],
                        when: usenet_on.clone(),
                        placeholder: Some("news.example.com".to_string()),
                    },
                    SetupField {
                        id: "usenet_port".to_string(),
                        label: "Usenet NNTP Port".to_string(),
                        description: None,
                        field_type: FieldType::Text,
                        required: false,
                        secret: false,
                        visibility: FieldVisibility::Advanced,
                        default_value: Some(json!(default_usenet_port)),
                        options: vec![],
                        when: usenet_on.clone(),
                        placeholder: Some("563".to_string()),
                    },
                    SetupField {
                        id: "usenet_ssl".to_string(),
                        label: "Usenet NNTP SSL/TLS".to_string(),
                        description: None,
                        field_type: FieldType::Toggle,
                        required: false,
                        secret: false,
                        visibility: FieldVisibility::Advanced,
                        default_value: Some(json!(default_usenet_ssl)),
                        options: vec![],
                        when: usenet_on.clone(),
                        placeholder: None,
                    },
                    SetupField {
                        id: "usenet_user".to_string(),
                        label: "Usenet Username".to_string(),
                        description: has_saved_usenet_user.then(|| "Leave blank to keep your saved username.".to_string()),
                        field_type: FieldType::Text,
                        required: false,
                        secret: true,
                        visibility: FieldVisibility::Advanced,
                        default_value: None,
                        options: vec![],
                        when: usenet_on.clone(),
                        placeholder: None,
                    },
                    SetupField {
                        id: "usenet_password".to_string(),
                        label: "Usenet Password".to_string(),
                        description: has_saved_usenet_pass.then(|| "Leave blank to keep your saved password.".to_string()),
                        field_type: FieldType::Password,
                        required: false,
                        secret: true,
                        visibility: FieldVisibility::Advanced,
                        default_value: None,
                        options: vec![],
                        when: usenet_on.clone(),
                        placeholder: Some("••••••••".to_string()),
                    },
                    SetupField {
                        id: "usenet_connections".to_string(),
                        label: "Usenet Connections".to_string(),
                        description: None,
                        field_type: FieldType::Text,
                        required: false,
                        secret: false,
                        visibility: FieldVisibility::Advanced,
                        default_value: Some(json!(default_usenet_conn)),
                        options: vec![],
                        when: usenet_on,
                        placeholder: Some("8".to_string()),
                    },
                ];
                if cli_mode {
                    fields.push(SetupField {
                        id: "seerr_enabled".to_string(),
                        label: "Enable Seerr Request Portal".to_string(),
                        description: Some("Browser UI for discovering and requesting movies/TV (:5055).".to_string()),
                        field_type: FieldType::Toggle,
                        required: false,
                        secret: false,
                        visibility: FieldVisibility::Express,
                        default_value: Some(json!(default_seerr)),
                        options: vec![],
                        when: BTreeMap::new(),
                        placeholder: None,
                    });
                }
                fields
            },
        },
    ];

    SetupSchemaResponse {
        schema_version: 2,
        installed,
        preflight,
        steps,
    }
}
