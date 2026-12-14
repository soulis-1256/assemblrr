use std::fs;
use std::path::Path;

use assemblrr_protocol::{DiskInfo, PreflightReport};
use tokio::process::Command;

use crate::config::Config;
use crate::docker::DockerRunner;

pub async fn run_preflight(docker: &dyn DockerRunner) -> PreflightReport {
    let (docker_available, docker_compose_available, disks) = tokio::join!(
        docker.is_available(),
        docker.compose_available(),
        detect_disks()
    );
    PreflightReport {
        docker_available,
        docker_compose_available,
        detected_gpu: detect_gpu(),
        disks,
        timezone: detect_timezone(),
        default_install_dir: Config::default_install_dir().display().to_string(),
        default_media_dir: Config::default_media_dir().display().to_string(),
    }
}

pub fn detect_gpu() -> String {
    // Check Linux DRM sysfs PCI vendor IDs
    if let Ok(entries) = fs::read_dir("/sys/class/drm") {
        let mut found_amd = false;
        let mut found_intel = false;
        let mut found_nvidia = false;
        for entry in entries.flatten() {
            let vendor_path = entry.path().join("device/vendor");
            if let Ok(raw) = fs::read_to_string(vendor_path) {
                match raw.trim().to_ascii_lowercase().as_str() {
                    "0x1002" => found_amd = true,
                    "0x8086" => found_intel = true,
                    "0x10de" => found_nvidia = true,
                    _ => {}
                }
            }
        }
        if found_nvidia {
            return "nvidia".to_string();
        }
        if found_amd {
            return "amd".to_string();
        }
        if found_intel {
            return "intel".to_string();
        }
    }
    if Path::new("/dev/nvidia0").exists() {
        return "nvidia".to_string();
    }
    "none".to_string()
}

pub fn detect_timezone() -> String {
    if let Ok(tz) = std::env::var("TZ") {
        let t = tz.trim();
        if !t.is_empty() {
            return t.to_string();
        }
    }
    if let Ok(tz) = fs::read_to_string("/etc/timezone") {
        let t = tz.trim();
        if !t.is_empty() {
            return t.to_string();
        }
    }
    if let Ok(target) = fs::read_link("/etc/localtime") {
        let s = target.to_string_lossy();
        if let Some(pos) = s.find("zoneinfo/") {
            let zone = &s[pos + "zoneinfo/".len()..];
            if !zone.is_empty() {
                return zone.to_string();
            }
        }
    }
    "UTC".to_string()
}

async fn detect_disks() -> Vec<DiskInfo> {
    let Ok(out) = Command::new("df")
        .args(["-B1", "--output=source,fstype,size,avail,target"])
        .output()
        .await
    else {
        return Vec::new();
    };
    if !out.status.success() {
        return Vec::new();
    }
    let text = String::from_utf8_lossy(&out.stdout);
    // Deduplicate Btrfs/LVM subvolumes sharing the same underlying block device,
    // preferring `/home` (or user mounts) over system mounts like `/srv` or `/root`.
    let mut by_source: std::collections::BTreeMap<String, DiskInfo> =
        std::collections::BTreeMap::new();

    for line in text.lines().skip(1) {
        let parts: Vec<&str> = line.split_whitespace().collect();
        if parts.len() < 5 {
            continue;
        }
        let source = parts[0];
        let fstype = parts[1];
        if matches!(
            fstype,
            "tmpfs" | "devtmpfs" | "squashfs" | "overlay" | "proc" | "sysfs" | "efivarfs"
        ) {
            continue;
        }
        let total = parts[2].parse::<u64>().unwrap_or(0);
        let avail = parts[3].parse::<u64>().unwrap_or(0);
        let target = parts[4..].join(" ");
        if total < 1_000_000_000 {
            continue;
        }
        if matches!(
            target.as_str(),
            "/boot" | "/boot/efi" | "/root" | "/srv" | "/var/log" | "/var/cache" | "/var/tmp"
        ) {
            continue;
        }
        let candidate = DiskInfo {
            mount_point: target,
            filesystem: fstype.to_string(),
            total_bytes: total,
            available_bytes: avail,
        };
        match by_source.get(source) {
            Some(existing) if disk_mount_priority(&existing.mount_point) >= disk_mount_priority(&candidate.mount_point) => {}
            _ => {
                by_source.insert(source.to_string(), candidate);
            }
        }
    }

    let mut disks: Vec<DiskInfo> = by_source.into_values().collect();
    disks.sort_by_key(|a| std::cmp::Reverse(a.available_bytes));
    disks
}

fn disk_mount_priority(mount: &str) -> u8 {
    if mount.starts_with("/mnt/") || mount.starts_with("/media/") || mount.starts_with("/run/media/") {
        4
    } else if mount == "/home" {
        3
    } else if mount == "/" {
        2
    } else {
        1
    }
}
