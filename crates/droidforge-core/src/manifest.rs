use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use thiserror::Error;

#[derive(Debug, Error)]
pub enum ManifestError {
    #[error("Failed to read manifest {path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("Invalid flash.toml syntax: {0}")]
    Toml(#[from] toml::de::Error),
    #[error("Manifest validation error: {0}")]
    Validation(String),
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct FlashManifest {
    pub package: PackageMeta,
    #[serde(default)]
    pub compatibility: CompatibilitySpec,
    #[serde(default)]
    pub steps: Vec<FlashStepSpec>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PackageMeta {
    pub name: String,
    pub version: String,
    #[serde(default)]
    pub maintainer: String,
    #[serde(default)]
    pub devices: Vec<String>,
    #[serde(default)]
    pub ab_slots: bool,
    #[serde(default)]
    pub description: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
pub struct CompatibilitySpec {
    /// Expected kernel major.minor string (e.g. "6.18").
    #[serde(default)]
    pub kernel_series: Option<String>,
    /// Minimum kernel version enforced for matching recovery modules.
    #[serde(default)]
    pub min_kernel_series: Option<String>,
    /// True if recovery image excludes kernel and shares boot/vendor_boot modules.
    #[serde(default)]
    pub recovery_shares_boot_kernel: bool,
    /// True if vbmeta verification must be disabled (flags=0x03).
    #[serde(default)]
    pub requires_vbmeta_disabled: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum FlashStepSpec {
    AdbSideload {
        label: String,
        file: String,
        #[serde(default)]
        sha256: Option<String>,
        #[serde(default)]
        provides_kernel_series: Option<String>,
    },
    AdbRecoveryInstall {
        label: String,
        file: String,
        #[serde(default)]
        sha256: Option<String>,
        #[serde(default)]
        provides_kernel_series: Option<String>,
    },
    FastbootFlash {
        label: String,
        partition: String,
        file: String,
        #[serde(default)]
        slot_aware: bool,
        #[serde(default)]
        requires_fastbootd: bool,
        #[serde(default)]
        sha256: Option<String>,
        #[serde(default)]
        provides_kernel_series: Option<String>,
    },
    DisableVbmeta {
        label: String,
        partition: String,
        file: String,
        #[serde(default)]
        slot_aware: bool,
        #[serde(default)]
        sha256: Option<String>,
    },
    Reboot {
        label: String,
        target: RebootTarget,
    },
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum RebootTarget {
    System,
    Recovery,
    Bootloader,
    Fastbootd,
}

impl FlashStepSpec {
    pub fn label(&self) -> &str {
        match self {
            Self::AdbSideload { label, .. }
            | Self::AdbRecoveryInstall { label, .. }
            | Self::FastbootFlash { label, .. }
            | Self::DisableVbmeta { label, .. }
            | Self::Reboot { label, .. } => label,
        }
    }

    pub fn file_and_hash(&self) -> Option<(&str, Option<&str>)> {
        match self {
            Self::AdbSideload { file, sha256, .. }
            | Self::AdbRecoveryInstall { file, sha256, .. }
            | Self::FastbootFlash { file, sha256, .. }
            | Self::DisableVbmeta { file, sha256, .. } => Some((file.as_str(), sha256.as_deref())),
            Self::Reboot { .. } => None,
        }
    }
}

impl FlashManifest {
    pub fn from_file(path: &Path) -> Result<Self, ManifestError> {
        let raw = std::fs::read_to_string(path).map_err(|source| ManifestError::Io {
            path: path.to_path_buf(),
            source,
        })?;
        let parsed: Self = toml::from_str(&raw)?;
        parsed.validate()?;
        Ok(parsed)
    }

    pub fn validate(&self) -> Result<(), ManifestError> {
        if self.package.name.trim().is_empty() {
            return Err(ManifestError::Validation("package.name must not be empty".into()));
        }
        if self.steps.is_empty() {
            return Err(ManifestError::Validation("manifest must define at least one [[steps]] entry".into()));
        }
        for (idx, step) in self.steps.iter().enumerate() {
            if step.label().trim().is_empty() {
                return Err(ManifestError::Validation(format!("step #{idx} has empty label")));
            }
            if let Some((file, hash)) = step.file_and_hash() {
                if file.trim().is_empty() {
                    return Err(ManifestError::Validation(format!("step '{}' has empty file path", step.label())));
                }
                if let Some(h) = hash {
                    let valid_hex = h.len() == 64 && h.chars().all(|c| c.is_ascii_hexdigit());
                    if !valid_hex {
                        return Err(ManifestError::Validation(format!(
                            "step '{}' sha256 must be 64 hex characters",
                            step.label()
                        )));
                    }
                }
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_tapas_manifest() {
        let raw = r#"
[package]
name = "SM6225 6.18.67 + OrangeFox 14.1"
version = "1.0.0"
maintainer = "Sanket Rohilla"
devices = ["tapas", "topaz"]
ab_slots = true

[compatibility]
kernel_series = "6.18"
min_kernel_series = "6.18"
recovery_shares_boot_kernel = true
requires_vbmeta_disabled = true

[[steps]]
action = "adb_recovery_install"
label = "Flash AnyKernel3 6.18.67"
file = "AnyKernel3-6.18.67.zip"
provides_kernel_series = "6.18"

[[steps]]
action = "fastboot_flash"
label = "Flash OrangeFox Recovery"
partition = "recovery"
file = "recovery-ofox-6.18.67-tapas.img"
slot_aware = true
"#;
        let m: FlashManifest = toml::from_str(raw).unwrap();
        m.validate().unwrap();
        assert_eq!(m.package.devices, vec!["tapas", "topaz"]);
        assert_eq!(m.steps.len(), 2);
    }
}
