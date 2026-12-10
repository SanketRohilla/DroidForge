use serde::{Deserialize, Serialize};
use std::process::Command;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum DeviceMode {
    System,
    Recovery,
    Sideload,
    FastbootBootloader,
    Fastbootd,
    Unauthorized,
    Unknown,
}

impl std::fmt::Display for DeviceMode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let s = match self {
            Self::System => "Android (ADB)",
            Self::Recovery => "Recovery (ADB)",
            Self::Sideload => "ADB Sideload",
            Self::FastbootBootloader => "Fastboot (Bootloader)",
            Self::Fastbootd => "Fastbootd (Userspace)",
            Self::Unauthorized => "Unauthorized ADB",
            Self::Unknown => "Unknown",
        };
        f.write_str(s)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConnectedDevice {
    pub serial: String,
    pub mode: DeviceMode,
    pub codename: Option<String>,
    pub active_slot: Option<String>,
    pub kernel_release: Option<String>,
    pub kernel_series: Option<String>,
}

/// Extracts `major.minor` (e.g., `"6.18"`) from a Linux `uname -r` string.
pub fn parse_kernel_series(uname_r: &str) -> Option<String> {
    let trimmed = uname_r.trim();
    if trimmed.is_empty() {
        return None;
    }
    let mut parts = trimmed.split('.');
    let major = parts.next()?.trim_start_matches(|c: char| !c.is_ascii_digit());
    let minor_raw = parts.next()?;
    let minor: String = minor_raw.chars().take_while(|c| c.is_ascii_digit()).collect();
    if major.is_empty() || minor.is_empty() {
        return None;
    }
    Some(format!("{major}.{minor}"))
}

/// Normalizes slot strings (`"_a"`, `"a"` -> `"a"`, `"_b"`, `"b"` -> `"b"`).
pub fn normalize_slot(slot: &str) -> Option<String> {
    let s = slot.trim().trim_start_matches('_').to_ascii_lowercase();
    match s.as_str() {
        "a" | "b" => Some(s),
        _ => None,
    }
}

fn run_capture(bin: &str, args: &[&str]) -> Option<String> {
    let out = Command::new(bin).args(args).output().ok()?;
    let mut combined = String::from_utf8_lossy(&out.stdout).into_owned();
    if combined.trim().is_empty() {
        combined = String::from_utf8_lossy(&out.stderr).into_owned();
    }
    Some(combined)
}

/// Parses `adb devices -l` lines into `(serial, raw_state, product_hint)` tuples.
pub fn parse_adb_devices_output(raw: &str) -> Vec<(String, String, Option<String>)> {
    let mut res = Vec::new();
    for line in raw.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with("List of devices") || line.starts_with('*') {
            continue;
        }
        let mut cols = line.split_whitespace();
        let Some(serial) = cols.next() else { continue };
        let Some(state) = cols.next() else { continue };
        let mut device_prop = None;
        for token in cols {
            if let Some(val) = token.strip_prefix("device:") {
                device_prop = Some(val.to_string());
            }
        }
        res.push((serial.to_string(), state.to_string(), device_prop));
    }
    res
}

fn probe_adb_details(serial: &str, state: &str, device_hint: Option<String>) -> ConnectedDevice {
    let mode = match state {
        "device" => {
            let boot_mode = run_capture("adb", &["-s", serial, "shell", "getprop", "ro.bootmode"])
                .unwrap_or_default();
            let twrp = run_capture("adb", &["-s", serial, "shell", "getprop", "ro.twrp.boot"])
                .unwrap_or_default();
            if boot_mode.trim() == "recovery" || twrp.trim() == "1" {
                DeviceMode::Recovery
            } else {
                DeviceMode::System
            }
        }
        "recovery" => DeviceMode::Recovery,
        "sideload" => DeviceMode::Sideload,
        "unauthorized" => DeviceMode::Unauthorized,
        _ => DeviceMode::Unknown,
    };

    if matches!(mode, DeviceMode::System | DeviceMode::Recovery) {
        let props = run_capture(
            "adb",
            &[
                "-s",
                serial,
                "shell",
                "echo K=$(uname -r); echo S=$(getprop ro.boot.slot_suffix); echo D=$(getprop ro.product.device)",
            ],
        )
        .unwrap_or_default();

        let mut kernel_release = None;
        let mut active_slot = None;
        let mut codename = device_hint;

        for line in props.lines() {
            if let Some(v) = line.strip_prefix("K=") {
                let t = v.trim();
                if !t.is_empty() {
                    kernel_release = Some(t.to_string());
                }
            } else if let Some(v) = line.strip_prefix("S=") {
                active_slot = normalize_slot(v);
            } else if let Some(v) = line.strip_prefix("D=") {
                let t = v.trim();
                if !t.is_empty() {
                    codename = Some(t.to_string());
                }
            }
        }
        let kernel_series = kernel_release.as_deref().and_then(parse_kernel_series);
        ConnectedDevice {
            serial: serial.to_string(),
            mode,
            codename,
            active_slot,
            kernel_release,
            kernel_series,
        }
    } else {
        ConnectedDevice {
            serial: serial.to_string(),
            mode,
            codename: device_hint,
            active_slot: None,
            kernel_release: None,
            kernel_series: None,
        }
    }
}

fn parse_fastboot_var(raw: &str, key: &str) -> Option<String> {
    for line in raw.lines() {
        let line = line.trim();
        if let Some(rest) = line.strip_prefix(key) {
            if let Some(val) = rest.strip_prefix(':') {
                let v = val.trim();
                if !v.is_empty() {
                    return Some(v.to_string());
                }
            }
        }
    }
    None
}

fn probe_fastboot_details(serial: &str) -> ConnectedDevice {
    let userspace = run_capture("fastboot", &["-s", serial, "getvar", "is-userspace"]).unwrap_or_default();
    let mode = if parse_fastboot_var(&userspace, "is-userspace").as_deref() == Some("yes") {
        DeviceMode::Fastbootd
    } else {
        DeviceMode::FastbootBootloader
    };
    let slot_raw = run_capture("fastboot", &["-s", serial, "getvar", "current-slot"]).unwrap_or_default();
    let prod_raw = run_capture("fastboot", &["-s", serial, "getvar", "product"]).unwrap_or_default();

    ConnectedDevice {
        serial: serial.to_string(),
        mode,
        codename: parse_fastboot_var(&prod_raw, "product"),
        active_slot: parse_fastboot_var(&slot_raw, "current-slot").and_then(|s| normalize_slot(&s)),
        kernel_release: None,
        kernel_series: None,
    }
}

/// Discovers all connected devices over `adb` and `fastboot`.
pub fn scan_devices() -> Vec<ConnectedDevice> {
    let mut devices = Vec::new();
    if let Some(adb_out) = run_capture("adb", &["devices", "-l"]) {
        for (serial, state, hint) in parse_adb_devices_output(&adb_out) {
            devices.push(probe_adb_details(&serial, &state, hint));
        }
    }
    if let Some(fb_out) = run_capture("fastboot", &["devices"]) {
        for line in fb_out.lines() {
            let mut cols = line.split_whitespace();
            let Some(serial) = cols.next() else { continue };
            let Some(state) = cols.next() else { continue };
            if state == "fastboot" {
                devices.push(probe_fastboot_details(serial));
            }
        }
    }
    devices
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_kernel_series_strings() {
        assert_eq!(parse_kernel_series("6.18.67-cronoxremix-v1.0"), Some("6.18".into()));
        assert_eq!(parse_kernel_series("5.15.152-CatKernel_v2.0"), Some("5.15".into()));
        assert_eq!(parse_kernel_series(""), None);
    }

    #[test]
    fn parses_adb_device_lines() {
        let sample = "\
List of devices attached
2b0b8b93               recovery usb:1-1 product:tapas model:23021RAAEG device:tapas transport_id:32
";
        let parsed = parse_adb_devices_output(sample);
        assert_eq!(parsed.len(), 1);
        assert_eq!(parsed[0].0, "2b0b8b93");
        assert_eq!(parsed[0].1, "recovery");
        assert_eq!(parsed[0].2.as_deref(), Some("tapas"));
    }
}
