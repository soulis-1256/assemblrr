#[cfg(unix)]
use std::fs;
#[cfg(unix)]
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

#[cfg(windows)]
fn hidden_std_command(program: &str) -> std::process::Command {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let mut cmd = std::process::Command::new(program);
    cmd.creation_flags(CREATE_NO_WINDOW);
    cmd
}

#[cfg(windows)]
fn hidden_tokio_command(program: &str) -> Command {
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let mut cmd = Command::new(program);
    cmd.creation_flags(CREATE_NO_WINDOW);
    cmd
}

pub fn detect_gpu() -> String {
    #[cfg(unix)]
    {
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

    #[cfg(windows)]
    {
        if let Ok(out) = hidden_std_command("nvidia-smi").arg("-L").output() {
            if out.status.success() {
                let text = String::from_utf8_lossy(&out.stdout);
                if text.contains("GPU ") {
                    return "nvidia".to_string();
                }
            }
        }
        "none".to_string()
    }

    #[cfg(not(any(unix, windows)))]
    {
        "none".to_string()
    }
}

pub fn detect_timezone() -> String {
    if let Ok(tz) = std::env::var("TZ") {
        let t = tz.trim();
        if !t.is_empty() {
            return t.to_string();
        }
    }

    #[cfg(unix)]
    {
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
    }

    #[cfg(windows)]
    {
        if let Ok(out) = hidden_std_command("tzutil").arg("/g").output() {
            if out.status.success() {
                let raw = String::from_utf8_lossy(&out.stdout);
                if let Some(iana) = windows_tz_to_iana(raw.trim()) {
                    return iana.to_string();
                }
            }
        }
    }

    "UTC".to_string()
}

/// Maps standard Windows timezone identifiers (`tzutil /g`) to IANA zone names
/// accepted by Linux containers (`TZ=...`).
pub fn windows_tz_to_iana(win_id: &str) -> Option<&'static str> {
    let cleaned = win_id.trim().trim_end_matches("_dstoff");
    let iana = match cleaned {
        "UTC" | "Coordinated Universal Time" => "UTC",
        "GMT Standard Time" => "Europe/London",
        "Greenwich Standard Time" => "Atlantic/Reykjavik",
        "W. Europe Standard Time" => "Europe/Berlin",
        "Romance Standard Time" => "Europe/Paris",
        "Central European Standard Time" => "Europe/Warsaw",
        "Central Europe Standard Time" => "Europe/Budapest",
        "GTB Standard Time" => "Europe/Athens",
        "E. Europe Standard Time" => "Europe/Chisinau",
        "FLE Standard Time" => "Europe/Helsinki",
        "Turkey Standard Time" => "Europe/Istanbul",
        "Russian Standard Time" => "Europe/Moscow",
        "Israel Standard Time" => "Asia/Jerusalem",
        "Arabian Standard Time" => "Asia/Dubai",
        "India Standard Time" => "Asia/Kolkata",
        "SE Asia Standard Time" => "Asia/Bangkok",
        "Singapore Standard Time" => "Asia/Singapore",
        "China Standard Time" => "Asia/Shanghai",
        "Taipei Standard Time" => "Asia/Taipei",
        "Korea Standard Time" => "Asia/Seoul",
        "Tokyo Standard Time" => "Asia/Tokyo",
        "AUS Eastern Standard Time" => "Australia/Sydney",
        "New Zealand Standard Time" => "Pacific/Auckland",
        "Eastern Standard Time" => "America/New_York",
        "Central Standard Time" => "America/Chicago",
        "Mountain Standard Time" => "America/Denver",
        "US Mountain Standard Time" => "America/Phoenix",
        "Pacific Standard Time" => "America/Los_Angeles",
        "Alaskan Standard Time" => "America/Anchorage",
        "Hawaiian Standard Time" => "Pacific/Honolulu",
        "Atlantic Standard Time" => "America/Halifax",
        "E. South America Standard Time" => "America/Sao_Paulo",
        "Argentina Standard Time" => "America/Argentina/Buenos_Aires",
        "Central Standard Time (Mexico)" => "America/Mexico_City",
        "South Africa Standard Time" => "Africa/Johannesburg",
        _ => return None,
    };
    Some(iana)
}

/// Parses tab-separated `<root>\t<fstype>\t<total_bytes>\t<avail_bytes>` rows
/// emitted by Windows `Get-PSDrive -PSProvider FileSystem`.
pub fn parse_windows_drives_output(raw: &str) -> Vec<DiskInfo> {
    let mut disks = Vec::new();
    for line in raw.lines() {
        let parts: Vec<&str> = line.trim().split('\t').collect();
        if parts.len() < 4 {
            continue;
        }
        let mount = parts[0].trim();
        let fstype = parts[1].trim();
        let total = parts[2].trim().parse::<u64>().unwrap_or(0);
        let avail = parts[3].trim().parse::<u64>().unwrap_or(0);
        if mount.is_empty() || total < 1_000_000_000 {
            continue;
        }
        disks.push(DiskInfo {
            mount_point: mount.to_string(),
            filesystem: if fstype.is_empty() {
                "NTFS".to_string()
            } else {
                fstype.to_string()
            },
            total_bytes: total,
            available_bytes: avail,
        });
    }
    disks.sort_by_key(|a| std::cmp::Reverse(a.available_bytes));
    disks
}

#[cfg(unix)]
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
            Some(existing)
                if disk_mount_priority(&existing.mount_point)
                    >= disk_mount_priority(&candidate.mount_point) => {}
            _ => {
                by_source.insert(source.to_string(), candidate);
            }
        }
    }

    let mut disks: Vec<DiskInfo> = by_source.into_values().collect();
    disks.sort_by_key(|a| std::cmp::Reverse(a.available_bytes));
    disks
}

#[cfg(windows)]
async fn detect_disks() -> Vec<DiskInfo> {
    let script = "Get-PSDrive -PSProvider FileSystem | Where-Object { $_.Used -ne $null -and $_.Free -ne $null } | ForEach-Object { \"$($_.Root)`tNTFS`t$([int64]$_.Used + [int64]$_.Free)`t$([int64]$_.Free)\" }";
    let Ok(out) = hidden_tokio_command("powershell")
        .args(["-NoProfile", "-NonInteractive", "-Command", script])
        .output()
        .await
    else {
        return Vec::new();
    };
    if !out.status.success() {
        return Vec::new();
    }
    parse_windows_drives_output(&String::from_utf8_lossy(&out.stdout))
}

#[cfg(not(any(unix, windows)))]
async fn detect_disks() -> Vec<DiskInfo> {
    Vec::new()
}

#[cfg(unix)]
fn disk_mount_priority(mount: &str) -> u8 {
    if mount.starts_with("/mnt/")
        || mount.starts_with("/media/")
        || mount.starts_with("/run/media/")
    {
        4
    } else if mount == "/home" {
        3
    } else if mount == "/" {
        2
    } else {
        1
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_windows_timezones_to_iana() {
        assert_eq!(windows_tz_to_iana("GTB Standard Time"), Some("Europe/Athens"));
        assert_eq!(
            windows_tz_to_iana("Eastern Standard Time_dstoff"),
            Some("America/New_York")
        );
        assert_eq!(windows_tz_to_iana("UTC"), Some("UTC"));
        assert_eq!(windows_tz_to_iana("Unknown Zone"), None);
    }

    #[test]
    fn parses_windows_psdrive_rows_sorted_by_free_space() {
        let raw = "C:\\\tNTFS\t500000000000\t120000000000\n\
                   D:\\\tNTFS\t2000000000000\t1500000000000\n\
                   E:\\\tFAT32\t500000000\t100000000\n";
        let disks = parse_windows_drives_output(raw);
        assert_eq!(disks.len(), 2);
        assert_eq!(disks[0].mount_point, "D:\\");
        assert_eq!(disks[0].available_bytes, 1_500_000_000_000);
        assert_eq!(disks[1].mount_point, "C:\\");
    }
}
