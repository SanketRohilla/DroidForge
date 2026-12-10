use chrono::Utc;
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use zip::write::SimpleFileOptions;
use zip::ZipWriter;

#[derive(Debug, Clone)]
pub struct RescueSummary {
    pub bundle_zip: PathBuf,
    pub files_captured: Vec<String>,
    pub warnings: Vec<String>,
}

fn adb_shell_bytes(serial: &str, cmd: &str) -> Result<Vec<u8>, String> {
    let out = Command::new("adb")
        .args(["-s", serial, "shell", cmd])
        .output()
        .map_err(|e| format!("Failed invoking adb: {e}"))?;
    if !out.status.success() && out.stdout.is_empty() {
        return Err(String::from_utf8_lossy(&out.stderr).trim().to_string());
    }
    Ok(out.stdout)
}

/// Captures pstore ramoops, recovery.log, dmesg, crash logcat, getprop, and lpdump into a `.zip`.
pub fn export_rescue_bundle(serial: &str, out_dir: &Path) -> Result<RescueSummary, String> {
    fs::create_dir_all(out_dir).map_err(|e| format!("Failed creating output dir: {e}"))?;
    let stamp = Utc::now().format("%Y%m%d_%H%M%S");
    let bundle_zip = out_dir.join(format!("droidforge_rescue_{serial}_{stamp}.zip"));
    let staging = out_dir.join(format!(".rescue_tmp_{serial}_{stamp}"));
    fs::create_dir_all(staging.join("pstore")).map_err(|e| e.to_string())?;

    let mut files_captured = Vec::new();
    let mut warnings = Vec::new();

    // 1. Pull /sys/fs/pstore/* via adb pull (handles binary/text ramoops cleanly)
    let pstore_pull = Command::new("adb")
        .args(["-s", serial, "pull", "/sys/fs/pstore/.", staging.join("pstore").to_string_lossy().as_ref()])
        .output();
    if let Ok(out) = pstore_pull {
        if out.status.success() {
            if let Ok(entries) = fs::read_dir(staging.join("pstore")) {
                for entry in entries.flatten() {
                    if entry.path().is_file() {
                        if let Some(name) = entry.file_name().to_str() {
                            files_captured.push(format!("pstore/{name}"));
                        }
                    }
                }
            }
        } else {
            warnings.push(format!(
                "pstore pull returned non-zero: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            ));
        }
    }

    // 2. Pull /tmp/recovery.log if in recovery
    let rec_pull = Command::new("adb")
        .args(["-s", serial, "pull", "/tmp/recovery.log", staging.join("recovery.log").to_string_lossy().as_ref()])
        .output();
    if let Ok(out) = rec_pull {
        if out.status.success() && staging.join("recovery.log").is_file() {
            files_captured.push("recovery.log".into());
        }
    }

    // 3. Text diagnostic snapshots
    let text_probes = [
        ("getprop.txt", "getprop"),
        ("uname_mounts.txt", "uname -a; echo '---'; getenforce 2>/dev/null || true; echo '---'; cat /proc/mounts"),
        ("lpdump.txt", "lpdump 2>&1 || true"),
        ("dmesg.txt", "dmesg 2>&1 || su -c dmesg 2>&1 || true"),
        ("logcat_crash.txt", "logcat -b crash -d 2>&1 | tail -n 500"),
    ];

    for (filename, shell_cmd) in text_probes {
        match adb_shell_bytes(serial, shell_cmd) {
            Ok(bytes) if !bytes.is_empty() => {
                let p = staging.join(filename);
                if fs::write(&p, &bytes).is_ok() {
                    files_captured.push(filename.into());
                }
            }
            Ok(_) => {}
            Err(err) => warnings.push(format!("{filename}: {err}")),
        }
    }

    // 4. Write RESCUE_REPORT.md summary
    let report = format!(
        "# DroidForge Rescue Bundle\n\n\
         - **Device Serial:** `{serial}`\n\
         - **Captured At (UTC):** `{}`\n\
         - **Artifacts:**\n{}\n\
         - **Notes:**\n{}\n",
        Utc::now().to_rfc3339(),
        files_captured
            .iter()
            .map(|f| format!("  - `{f}`"))
            .collect::<Vec<_>>()
            .join("\n"),
        if warnings.is_empty() {
            "  - None".to_string()
        } else {
            warnings
                .iter()
                .map(|w| format!("  - {w}"))
                .collect::<Vec<_>>()
                .join("\n")
        }
    );
    let _ = fs::write(staging.join("RESCUE_REPORT.md"), report);
    files_captured.push("RESCUE_REPORT.md".into());

    // 5. Package staging into clean .zip archive
    let zip_file = File::create(&bundle_zip).map_err(|e| format!("Failed creating zip: {e}"))?;
    let mut zip = ZipWriter::new(zip_file);
    let opts = SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);

    for rel in &files_captured {
        let src = staging.join(rel);
        if !src.is_file() {
            continue;
        }
        zip.start_file(rel, opts).map_err(|e| e.to_string())?;
        let mut f = File::open(&src).map_err(|e| e.to_string())?;
        let mut buf = Vec::new();
        f.read_to_end(&mut buf).map_err(|e| e.to_string())?;
        zip.write_all(&buf).map_err(|e| e.to_string())?;
    }
    zip.finish().map_err(|e| e.to_string())?;
    let _ = fs::remove_dir_all(&staging);

    Ok(RescueSummary {
        bundle_zip,
        files_captured,
        warnings,
    })
}
