use crate::device::{ConnectedDevice, DeviceMode};
use crate::inspector::{compute_sha256, inspect_image, ImageKind};
use crate::manifest::{FlashManifest, FlashStepSpec, RebootTarget};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CheckSeverity {
    Pass,
    Warn,
    Block,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreflightCheck {
    pub severity: CheckSeverity,
    pub title: String,
    pub detail: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlannedCommand {
    pub label: String,
    pub program: String,
    pub args: Vec<String>,
    pub requires_mode: Option<DeviceMode>,
}

#[derive(Debug, Clone)]
pub struct FlashPlan {
    pub checks: Vec<PreflightCheck>,
    pub commands: Vec<PlannedCommand>,
}

impl FlashPlan {
    pub fn has_blockers(&self) -> bool {
        self.checks.iter().any(|c| c.severity == CheckSeverity::Block)
    }
}

fn compare_major_minor(a: &str, b: &str) -> Option<std::cmp::Ordering> {
    let parse_pair = |s: &str| -> Option<(u32, u32)> {
        let mut it = s.split('.');
        let maj = it.next()?.parse().ok()?;
        let min = it.next()?.parse().ok()?;
        Some((maj, min))
    };
    Some(parse_pair(a)?.cmp(&parse_pair(b)?))
}

fn target_partition(base: &str, slot_aware: bool, active_slot: Option<&str>) -> String {
    if !slot_aware {
        return base.to_string();
    }
    match active_slot {
        Some(s) if !base.ends_with(&format!("_{s}")) => format!("{base}_{s}"),
        _ => base.to_string(),
    }
}

/// Validates payloads, evaluates kernel/recovery safety guards, and produces an execution plan.
pub fn build_flash_plan(
    manifest: &FlashManifest,
    manifest_dir: &Path,
    device: Option<&ConnectedDevice>,
) -> FlashPlan {
    let mut checks = Vec::new();
    let mut commands = Vec::new();

    // 1. Device & codename check
    let active_slot = device.and_then(|d| d.active_slot.as_deref());
    match device {
        Some(dev) => {
            if !manifest.package.devices.is_empty() {
                if let Some(code) = dev.codename.as_deref() {
                    let ok = manifest.package.devices.iter().any(|d| d.eq_ignore_ascii_case(code));
                    checks.push(PreflightCheck {
                        severity: if ok { CheckSeverity::Pass } else { CheckSeverity::Block },
                        title: "Device Codename Check".into(),
                        detail: if ok {
                            format!("Connected device '{code}' is supported ({:?})", manifest.package.devices)
                        } else {
                            format!("Device '{code}' is NOT in manifest devices {:?}", manifest.package.devices)
                        },
                    });
                } else {
                    checks.push(PreflightCheck {
                        severity: CheckSeverity::Warn,
                        title: "Device Codename Unknown".into(),
                        detail: "Could not read codename in current mode; verify target device manually.".into(),
                    });
                }
            }
            if manifest.package.ab_slots {
                checks.push(PreflightCheck {
                    severity: if active_slot.is_some() { CheckSeverity::Pass } else { CheckSeverity::Warn },
                    title: "A/B Slot Detection".into(),
                    detail: match active_slot {
                        Some(s) => format!("Active slot detected: _{s}"),
                        None => "Active slot unknown; fastboot will target active slot or require explicit slot.".into(),
                    },
                });
            }
        }
        None => {
            checks.push(PreflightCheck {
                severity: CheckSeverity::Warn,
                title: "No Device Connected".into(),
                detail: "Planning in offline preview mode; connect a device in ADB/Recovery/Fastboot before flashing.".into(),
            });
        }
    }

    // 2. Kernel/Recovery mismatch guard (prevents 5.15 vs 6.18 no-touch recovery traps)
    let mut boot_kernel_upgraded_in_plan: Option<String> = None;
    let mut recovery_flashed_without_kernel_update = false;
    let mut vbmeta_handled_in_plan = false;

    for step in &manifest.steps {
        match step {
            FlashStepSpec::AdbSideload { file, provides_kernel_series, .. }
            | FlashStepSpec::AdbRecoveryInstall { file, provides_kernel_series, .. } => {
                if provides_kernel_series.is_some() {
                    boot_kernel_upgraded_in_plan = provides_kernel_series.clone();
                } else if file.to_ascii_lowercase().contains("orangefox") {
                    recovery_flashed_without_kernel_update = boot_kernel_upgraded_in_plan.is_none();
                }
            }
            FlashStepSpec::FastbootFlash {
                partition,
                provides_kernel_series,
                ..
            } => {
                if partition.starts_with("boot") && provides_kernel_series.is_some() {
                    boot_kernel_upgraded_in_plan = provides_kernel_series.clone();
                }
                if partition.starts_with("recovery") && boot_kernel_upgraded_in_plan.is_none() {
                    recovery_flashed_without_kernel_update = true;
                }
            }
            FlashStepSpec::DisableVbmeta { .. } => {
                vbmeta_handled_in_plan = true;
            }
            FlashStepSpec::Reboot { .. } => {}
        }
    }

    if let (Some(min_k), Some(dev)) = (manifest.compatibility.min_kernel_series.as_deref(), device) {
        if let Some(cur_k) = dev.kernel_series.as_deref() {
            if compare_major_minor(cur_k, min_k) == Some(std::cmp::Ordering::Less)
                && boot_kernel_upgraded_in_plan.is_none()
            {
                checks.push(PreflightCheck {
                    severity: CheckSeverity::Block,
                    title: "Kernel / Recovery Mismatch Guard".into(),
                    detail: format!(
                        "Device is running kernel {cur_k}, below required {min_k}, and this plan does NOT update boot kernel. Flashing only a {min_k} recovery breaks touch until {min_k} is flashed."
                    ),
                });
            }
        }
    }

    if manifest.compatibility.recovery_shares_boot_kernel && recovery_flashed_without_kernel_update {
        checks.push(PreflightCheck {
            severity: CheckSeverity::Warn,
            title: "Shared Boot/Recovery Kernel Notice".into(),
            detail: "Recovery step runs before/without a boot kernel update in this plan. Ensure matching boot/vendor_boot kernel is flashed before rebooting into recovery.".into(),
        });
    } else if boot_kernel_upgraded_in_plan.is_some() {
        checks.push(PreflightCheck {
            severity: CheckSeverity::Pass,
            title: "Kernel / Recovery Guard".into(),
            detail: format!(
                "Plan includes matching kernel series ({}) so boot and recovery stay synchronized.",
                boot_kernel_upgraded_in_plan.as_deref().unwrap_or("matched")
            ),
        });
    }

    if manifest.compatibility.requires_vbmeta_disabled && !vbmeta_handled_in_plan {
        checks.push(PreflightCheck {
            severity: CheckSeverity::Warn,
            title: "AVB vbmeta Check".into(),
            detail: "Manifest marks requires_vbmeta_disabled = true without a disable_vbmeta step (ensure AnyKernel3 or vbmeta --disable-verity --disable-verification handles flags=0x03).".into(),
        });
    }

    // 3. Verify files, SHA-256 hashes, image headers, and emit concrete commands
    let serial_prefix = device.map(|d| vec!["-s".to_string(), d.serial.clone()]).unwrap_or_default();

    for step in &manifest.steps {
        if let Some((rel_file, expected_sha)) = step.file_and_hash() {
            let full_path: PathBuf = manifest_dir.join(rel_file);
            if !full_path.is_file() {
                checks.push(PreflightCheck {
                    severity: CheckSeverity::Block,
                    title: format!("Missing File: {rel_file}"),
                    detail: format!("Expected payload at {}", full_path.display()),
                });
            } else {
                match compute_sha256(&full_path) {
                    Ok(actual) => {
                        if let Some(exp) = expected_sha {
                            if !actual.eq_ignore_ascii_case(exp) {
                                checks.push(PreflightCheck {
                                    severity: CheckSeverity::Block,
                                    title: format!("SHA-256 Mismatch: {rel_file}"),
                                    detail: format!("expected {exp}, got {actual}"),
                                });
                            } else {
                                checks.push(PreflightCheck {
                                    severity: CheckSeverity::Pass,
                                    title: format!("Verified {rel_file}"),
                                    detail: format!("sha256: {actual}"),
                                });
                            }
                        } else {
                            checks.push(PreflightCheck {
                                severity: CheckSeverity::Pass,
                                title: format!("Located {rel_file}"),
                                detail: format!("sha256: {actual}"),
                            });
                        }
                    }
                    Err(e) => {
                        checks.push(PreflightCheck {
                            severity: CheckSeverity::Block,
                            title: format!("Unreadable File: {rel_file}"),
                            detail: e.to_string(),
                        });
                    }
                }

                if rel_file.ends_with(".img") {
                    if let Ok(rep) = inspect_image(&full_path) {
                        if let ImageKind::AvbVbmeta { flags, .. } = rep.kind {
                            if matches!(step, FlashStepSpec::FastbootFlash { partition, .. } if partition.starts_with("vbmeta"))
                                && flags != 0x03
                            {
                                checks.push(PreflightCheck {
                                    severity: CheckSeverity::Warn,
                                    title: format!("vbmeta flags = 0x{flags:02x}"),
                                    detail: "Image does not have flags=0x03 hardcoded; use disable_vbmeta action to pass --disable-verity --disable-verification.".into(),
                                });
                            }
                        }
                    }
                }
            }
        }

        let resolved_file = |f: &str| manifest_dir.join(f).to_string_lossy().into_owned();

        match step {
            FlashStepSpec::AdbSideload { label, file, .. } => {
                let mut args = serial_prefix.clone();
                args.push("sideload".into());
                args.push(resolved_file(file));
                commands.push(PlannedCommand {
                    label: label.clone(),
                    program: "adb".into(),
                    args,
                    requires_mode: Some(DeviceMode::Sideload),
                });
            }
            FlashStepSpec::AdbRecoveryInstall { label, file, .. } => {
                let remote = format!(
                    "/tmp/{}",
                    Path::new(file)
                        .file_name()
                        .and_then(|s| s.to_str())
                        .unwrap_or("payload.zip")
                );
                let mut push_args = serial_prefix.clone();
                push_args.extend(["push".into(), resolved_file(file), remote.clone()]);
                commands.push(PlannedCommand {
                    label: format!("{label} (push)"),
                    program: "adb".into(),
                    args: push_args,
                    requires_mode: Some(DeviceMode::Recovery),
                });

                let mut inst_args = serial_prefix.clone();
                inst_args.extend(["shell".into(), "twrp".into(), "install".into(), remote]);
                commands.push(PlannedCommand {
                    label: format!("{label} (twrp install)"),
                    program: "adb".into(),
                    args: inst_args,
                    requires_mode: Some(DeviceMode::Recovery),
                });
            }
            FlashStepSpec::FastbootFlash {
                label,
                partition,
                file,
                slot_aware,
                requires_fastbootd,
                ..
            } => {
                let part = target_partition(partition, *slot_aware, active_slot);
                let mut args = serial_prefix.clone();
                args.extend(["flash".into(), part, resolved_file(file)]);
                commands.push(PlannedCommand {
                    label: label.clone(),
                    program: "fastboot".into(),
                    args,
                    requires_mode: Some(if *requires_fastbootd {
                        DeviceMode::Fastbootd
                    } else {
                        DeviceMode::FastbootBootloader
                    }),
                });
            }
            FlashStepSpec::DisableVbmeta {
                label,
                partition,
                file,
                slot_aware,
                ..
            } => {
                let part = target_partition(partition, *slot_aware, active_slot);
                let mut args = serial_prefix.clone();
                args.extend([
                    "--disable-verity".into(),
                    "--disable-verification".into(),
                    "flash".into(),
                    part,
                    resolved_file(file),
                ]);
                commands.push(PlannedCommand {
                    label: label.clone(),
                    program: "fastboot".into(),
                    args,
                    requires_mode: Some(DeviceMode::FastbootBootloader),
                });
            }
            FlashStepSpec::Reboot { label, target } => {
                let mut args = serial_prefix.clone();
                let program = match device.map(|d| d.mode) {
                    Some(DeviceMode::FastbootBootloader | DeviceMode::Fastbootd) => "fastboot",
                    _ => "adb",
                };
                match (program, target) {
                    ("adb", RebootTarget::System) => args.push("reboot".into()),
                    ("adb", RebootTarget::Recovery) => args.extend(["reboot".into(), "recovery".into()]),
                    ("adb", RebootTarget::Bootloader) => args.extend(["reboot".into(), "bootloader".into()]),
                    ("adb", RebootTarget::Fastbootd) => args.extend(["reboot".into(), "fastboot".into()]),
                    ("fastboot", RebootTarget::System) => args.push("reboot".into()),
                    ("fastboot", RebootTarget::Recovery) => args.extend(["reboot".into(), "recovery".into()]),
                    ("fastboot", RebootTarget::Bootloader) => args.extend(["reboot".into(), "bootloader".into()]),
                    ("fastboot", RebootTarget::Fastbootd) => args.extend(["reboot".into(), "fastboot".into()]),
                    _ => args.push("reboot".into()),
                }
                commands.push(PlannedCommand {
                    label: label.clone(),
                    program: program.into(),
                    args,
                    requires_mode: None,
                });
            }
        }
    }

    FlashPlan { checks, commands }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::manifest::{CompatibilitySpec, PackageMeta};

    #[test]
    fn blocks_515_recovery_mismatch_without_kernel_step() {
        let manifest = FlashManifest {
            package: PackageMeta {
                name: "OrangeFox 14.1".into(),
                version: "1.0".into(),
                maintainer: "Sanket".into(),
                devices: vec!["tapas".into()],
                ab_slots: true,
                description: String::new(),
            },
            compatibility: CompatibilitySpec {
                kernel_series: Some("6.18".into()),
                min_kernel_series: Some("6.18".into()),
                recovery_shares_boot_kernel: true,
                requires_vbmeta_disabled: false,
            },
            steps: vec![FlashStepSpec::FastbootFlash {
                label: "Flash OrangeFox".into(),
                partition: "recovery".into(),
                file: "nonexistent.img".into(),
                slot_aware: true,
                requires_fastbootd: false,
                sha256: None,
                provides_kernel_series: None,
            }],
        };

        let dev = ConnectedDevice {
            serial: "2b0b8b93".into(),
            mode: DeviceMode::Recovery,
            codename: Some("tapas".into()),
            active_slot: Some("b".into()),
            kernel_release: Some("5.15.152".into()),
            kernel_series: Some("5.15".into()),
        };

        let plan = build_flash_plan(&manifest, Path::new("/tmp"), Some(&dev));
        assert!(plan.has_blockers());
        assert!(plan
            .checks
            .iter()
            .any(|c| c.severity == CheckSeverity::Block && c.title.contains("Mismatch Guard")));
    }
}
