use anyhow::{bail, Context, Result};
use clap::{Parser, Subcommand};
use droidforge_core::device::scan_devices;
use droidforge_core::inspector::{inspect_image, ImageKind};
use droidforge_core::manifest::FlashManifest;
use droidforge_core::planner::{build_flash_plan, CheckSeverity};
use droidforge_core::rescue::export_rescue_bundle;
use droidforge_core::runner::execute_plan;
use std::path::{Path, PathBuf};

#[derive(Parser)]
#[command(
    name = "droidforge",
    version,
    about = "Cross-platform Smart Android Flasher, Image Inspector & Bootloop Rescue CLI"
)]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
enum Commands {
    /// Scan connected ADB, Recovery, Fastboot, and Fastbootd devices
    Scan,
    /// Inspect boot.img, recovery.img (ANDROID! v0-v4) or vbmeta.img (AVB0)
    Inspect { file: PathBuf },
    /// Validate a flash.toml manifest and preview preflight checks + exact commands
    Plan {
        manifest: PathBuf,
        #[arg(long)]
        serial: Option<String>,
    },
    /// Execute a flash.toml manifest (supports --dry-run)
    Flash {
        manifest: PathBuf,
        #[arg(long)]
        serial: Option<String>,
        #[arg(long)]
        dry_run: bool,
    },
    /// Pull pstore ramoops, recovery.log, dmesg, crash logcat, and lpdump into a zip
    Rescue {
        #[arg(long)]
        serial: Option<String>,
        #[arg(long, default_value = ".")]
        out: PathBuf,
    },
    /// Write a starter tapas/SM6225 flash.toml template
    InitManifest {
        #[arg(default_value = "flash.toml")]
        out: PathBuf,
    },
}

fn pick_device(serial: Option<&str>) -> Option<droidforge_core::device::ConnectedDevice> {
    let devs = scan_devices();
    if let Some(target) = serial {
        devs.into_iter().find(|d| d.serial == target)
    } else {
        devs.into_iter().next()
    }
}

fn print_plan(plan: &droidforge_core::planner::FlashPlan) {
    println!("=== Preflight Checks ===");
    for c in &plan.checks {
        let tag = match c.severity {
            CheckSeverity::Pass => "PASS",
            CheckSeverity::Warn => "WARN",
            CheckSeverity::Block => "BLOCK",
        };
        println!("[{tag}] {}: {}", c.title, c.detail);
    }
    println!("\n=== Execution Steps ({}) ===", plan.commands.len());
    for (idx, cmd) in plan.commands.iter().enumerate() {
        let mode_str = cmd
            .requires_mode
            .map(|m| format!(" [{m}]"))
            .unwrap_or_default();
        println!(
            "  {}. {}{}: {} {}",
            idx + 1,
            cmd.label,
            mode_str,
            cmd.program,
            cmd.args.join(" ")
        );
    }
}

fn main() -> Result<()> {
    let cli = Cli::parse();

    match cli.command {
        Commands::Scan => {
            let devs = scan_devices();
            if devs.is_empty() {
                println!("No ADB or Fastboot devices detected.");
            } else {
                for d in devs {
                    println!(
                        "{} | mode={} | device={} | slot={} | kernel={}",
                        d.serial,
                        d.mode,
                        d.codename.as_deref().unwrap_or("-"),
                        d.active_slot.as_deref().unwrap_or("-"),
                        d.kernel_release.as_deref().unwrap_or("-"),
                    );
                }
            }
        }
        Commands::Inspect { file } => {
            let rep = inspect_image(&file).with_context(|| format!("Failed inspecting {}", file.display()))?;
            println!("File   : {}", file.display());
            println!("Size   : {} bytes", rep.file_size);
            println!("SHA256 : {}", rep.sha256);
            match rep.kind {
                ImageKind::AndroidBoot {
                    header_version,
                    kernel_size,
                    ramdisk_size,
                    page_size,
                    os_version_raw,
                    has_kernel,
                } => {
                    println!("Format : ANDROID! boot/recovery header v{header_version}");
                    println!("Kernel : {kernel_size} bytes (embedded={has_kernel})");
                    println!("Ramdisk: {ramdisk_size} bytes");
                    println!("PageSz : {page_size} bytes | OS raw=0x{os_version_raw:08x}");
                }
                ImageKind::AvbVbmeta {
                    avb_version_major,
                    avb_version_minor,
                    flags,
                    verity_disabled,
                    verification_disabled,
                    release_string,
                } => {
                    println!("Format : AVB0 vbmeta v{avb_version_major}.{avb_version_minor}");
                    println!(
                        "Flags  : 0x{flags:02x} (verity_disabled={verity_disabled}, verification_disabled={verification_disabled})"
                    );
                    println!("Release: {release_string}");
                }
            }
        }
        Commands::Plan { manifest, serial } => {
            let m = FlashManifest::from_file(&manifest)?;
            let dev = pick_device(serial.as_deref());
            let dir = manifest.parent().unwrap_or_else(|| Path::new("."));
            let plan = build_flash_plan(&m, dir, dev.as_ref());
            print_plan(&plan);
            if plan.has_blockers() {
                bail!("Plan has preflight blockers.");
            }
        }
        Commands::Flash {
            manifest,
            serial,
            dry_run,
        } => {
            let m = FlashManifest::from_file(&manifest)?;
            let dev = pick_device(serial.as_deref());
            if dev.is_none() && !dry_run {
                bail!("No target device connected. Connect via ADB/Fastboot or use --dry-run.");
            }
            let dir = manifest.parent().unwrap_or_else(|| Path::new("."));
            let plan = build_flash_plan(&m, dir, dev.as_ref());
            print_plan(&plan);
            if plan.has_blockers() {
                bail!("Aborted due to preflight blockers.");
            }
            println!("\n=== Running ({}) ===", if dry_run { "DRY RUN" } else { "LIVE" });
            let res = execute_plan(&plan, dry_run, |line| println!("{line}"))
                .map_err(|e| anyhow::anyhow!(e))?;
            println!("Completed {} step(s).", res.steps_executed);
        }
        Commands::Rescue { serial, out } => {
            let dev = pick_device(serial.as_deref())
                .context("No ADB/Recovery device found for rescue pull")?;
            let summary = export_rescue_bundle(&dev.serial, &out)
                .map_err(|e| anyhow::anyhow!(e))?;
            println!("Saved rescue bundle: {}", summary.bundle_zip.display());
            println!("Captured {} file(s): {:?}", summary.files_captured.len(), summary.files_captured);
            if !summary.warnings.is_empty() {
                println!("Warnings: {:?}", summary.warnings);
            }
        }
        Commands::InitManifest { out } => {
            let tpl = include_str!("../../../examples/tapas-6.18.67-flash.toml");
            std::fs::write(&out, tpl)?;
            println!("Wrote starter manifest to {}", out.display());
        }
    }
    Ok(())
}
