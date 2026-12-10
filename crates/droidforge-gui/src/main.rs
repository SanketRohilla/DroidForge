#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use droidforge_core::device::{scan_devices, ConnectedDevice};
use droidforge_core::inspector::{inspect_image, ImageKind, ImageReport};
use droidforge_core::manifest::FlashManifest;
use droidforge_core::planner::{build_flash_plan, CheckSeverity, FlashPlan};
use droidforge_core::rescue::export_rescue_bundle;
use droidforge_core::runner::execute_plan;
use eframe::egui::{self, Color32, RichText, Vec2};
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver};
use std::thread;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Tab {
    Flasher,
    Inspector,
    Rescue,
}

enum BgEvent {
    Devices(Vec<ConnectedDevice>),
    Log(String),
    FlashDone(Result<usize, String>),
    RescueDone(Result<String, String>),
}

struct DroidForgeApp {
    tab: Tab,
    devices: Vec<ConnectedDevice>,
    selected_idx: usize,
    manifest_path: String,
    manifest: Option<FlashManifest>,
    manifest_err: Option<String>,
    plan: Option<FlashPlan>,
    inspect_path: String,
    inspect_report: Option<Result<ImageReport, String>>,
    rescue_out_dir: String,
    logs: Vec<String>,
    busy: bool,
    rx: Option<Receiver<BgEvent>>,
}

impl Default for DroidForgeApp {
    fn default() -> Self {
        let mut app = Self {
            tab: Tab::Flasher,
            devices: Vec::new(),
            selected_idx: 0,
            manifest_path: String::new(),
            manifest: None,
            manifest_err: None,
            plan: None,
            inspect_path: String::new(),
            inspect_report: None,
            rescue_out_dir: ".".into(),
            logs: vec!["DroidForge ready. Drop a flash.toml or .img/.zip file onto this window.".into()],
            busy: false,
            rx: None,
        };
        app.refresh_devices();
        app
    }
}

impl DroidForgeApp {
    fn selected_device(&self) -> Option<&ConnectedDevice> {
        self.devices.get(self.selected_idx)
    }

    fn refresh_devices(&mut self) {
        if self.busy {
            return;
        }
        let (tx, rx) = mpsc::channel();
        self.rx = Some(rx);
        self.busy = true;
        self.logs.push("Scanning ADB and Fastboot devices...".into());
        thread::spawn(move || {
            let devs = scan_devices();
            let _ = tx.send(BgEvent::Devices(devs));
        });
    }

    fn load_manifest(&mut self) {
        let p = PathBuf::from(self.manifest_path.trim());
        match FlashManifest::from_file(&p) {
            Ok(m) => {
                let dir = p.parent().unwrap_or_else(|| std::path::Path::new("."));
                let plan = build_flash_plan(&m, dir, self.selected_device());
                self.manifest = Some(m);
                self.manifest_err = None;
                self.plan = Some(plan);
            }
            Err(e) => {
                self.manifest = None;
                self.plan = None;
                self.manifest_err = Some(e.to_string());
            }
        }
    }

    fn run_flash(&mut self, dry_run: bool) {
        let Some(plan) = self.plan.clone() else { return };
        let (tx, rx) = mpsc::channel();
        self.rx = Some(rx);
        self.busy = true;
        self.logs.push(if dry_run {
            "Starting DRY RUN simulation...".into()
        } else {
            "Starting LIVE flash...".into()
        });
        thread::spawn(move || {
            let res = execute_plan(&plan, dry_run, |line| {
                let _ = tx.send(BgEvent::Log(line.to_string()));
            })
            .map(|r| r.steps_executed);
            let _ = tx.send(BgEvent::FlashDone(res));
        });
    }

    fn run_inspect(&mut self) {
        let p = PathBuf::from(self.inspect_path.trim());
        self.inspect_report = Some(inspect_image(&p).map_err(|e| e.to_string()));
    }

    fn run_rescue(&mut self) {
        let Some(dev) = self.selected_device().cloned() else {
            self.logs.push("No device selected for rescue pull.".into());
            return;
        };
        let out_dir = PathBuf::from(self.rescue_out_dir.trim());
        let (tx, rx) = mpsc::channel();
        self.rx = Some(rx);
        self.busy = true;
        self.logs.push(format!("Pulling pstore/dmesg/recovery logs from {}...", dev.serial));
        thread::spawn(move || {
            let res = export_rescue_bundle(&dev.serial, &out_dir)
                .map(|s| format!("Saved {} ({} files)", s.bundle_zip.display(), s.files_captured.len()));
            let _ = tx.send(BgEvent::RescueDone(res));
        });
    }

    fn poll_events(&mut self) {
        let mut finished = false;
        if let Some(rx) = &self.rx {
            while let Ok(ev) = rx.try_recv() {
                match ev {
                    BgEvent::Devices(devs) => {
                        self.logs.push(format!("Found {} device(s).", devs.len()));
                        self.devices = devs;
                        self.selected_idx = 0;
                        if let Some(m) = &self.manifest {
                            let p = PathBuf::from(self.manifest_path.trim());
                            let dir = p.parent().unwrap_or_else(|| std::path::Path::new("."));
                            self.plan = Some(build_flash_plan(m, dir, self.devices.first()));
                        }
                        finished = true;
                    }
                    BgEvent::Log(line) => self.logs.push(line),
                    BgEvent::FlashDone(Ok(n)) => {
                        self.logs.push(format!("Flash sequence completed ({n} step(s))."));
                        finished = true;
                    }
                    BgEvent::FlashDone(Err(e)) => {
                        self.logs.push(format!("ERROR: {e}"));
                        finished = true;
                    }
                    BgEvent::RescueDone(Ok(msg)) => {
                        self.logs.push(msg);
                        finished = true;
                    }
                    BgEvent::RescueDone(Err(e)) => {
                        self.logs.push(format!("RESCUE ERROR: {e}"));
                        finished = true;
                    }
                }
            }
        }
        if finished {
            self.busy = false;
            self.rx = None;
        }
    }
}

impl eframe::App for DroidForgeApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.poll_events();

        // Handle drag-and-drop for .toml manifests or .img files
        let dropped = ctx.input(|i| i.raw.dropped_files.clone());
        for file in dropped {
            if let Some(path) = file.path {
                let s = path.to_string_lossy().into_owned();
                if s.ends_with(".toml") {
                    self.manifest_path = s;
                    self.tab = Tab::Flasher;
                    self.load_manifest();
                } else {
                    self.inspect_path = s;
                    self.tab = Tab::Inspector;
                    self.run_inspect();
                }
            }
        }

        egui::TopBottomPanel::top("header").show(ctx, |ui| {
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                ui.heading(RichText::new("DroidForge").strong().size(20.0));
                ui.label(RichText::new("Smart Android Flasher & Rescue Studio").color(Color32::GRAY));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.add_enabled(!self.busy, egui::Button::new("Scan Devices")).clicked() {
                        self.refresh_devices();
                    }
                });
            });
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                ui.selectable_value(&mut self.tab, Tab::Flasher, "Manifest Flasher");
                ui.selectable_value(&mut self.tab, Tab::Inspector, "Image Inspector");
                ui.selectable_value(&mut self.tab, Tab::Rescue, "Bootloop Rescue");
                ui.separator();
                if let Some(dev) = self.selected_device() {
                    let badge = format!(
                        "{} · {} · {} · slot _{} · kernel {}",
                        dev.serial,
                        dev.mode,
                        dev.codename.as_deref().unwrap_or("?"),
                        dev.active_slot.as_deref().unwrap_or("?"),
                        dev.kernel_release.as_deref().unwrap_or("?")
                    );
                    ui.colored_label(Color32::from_rgb(52, 211, 153), badge);
                } else {
                    ui.colored_label(Color32::from_rgb(251, 191, 36), "No device attached (offline plan preview enabled)");
                }
            });
            ui.add_space(4.0);
        });

        egui::TopBottomPanel::bottom("logs").resizable(true).min_height(130.0).show(ctx, |ui| {
            ui.label(RichText::new("Execution & Diagnostic Log").strong());
            egui::ScrollArea::vertical().stick_to_bottom(true).show(ui, |ui| {
                for line in &self.logs {
                    ui.monospace(line);
                }
            });
        });

        egui::CentralPanel::default().show(ctx, |ui| match self.tab {
            Tab::Flasher => {
                ui.horizontal(|ui| {
                    ui.label("flash.toml:");
                    ui.text_edit_singleline(&mut self.manifest_path);
                    if ui.button("Load Plan").clicked() {
                        self.load_manifest();
                    }
                });
                if let Some(err) = &self.manifest_err {
                    ui.colored_label(Color32::from_rgb(248, 113, 113), err);
                }
                if let Some(plan) = &self.plan {
                    ui.separator();
                    ui.label(RichText::new("Preflight Safety Checks").strong());
                    for chk in &plan.checks {
                        let (tag, col) = match chk.severity {
                            CheckSeverity::Pass => ("[PASS]", Color32::from_rgb(52, 211, 153)),
                            CheckSeverity::Warn => ("[WARN]", Color32::from_rgb(251, 191, 36)),
                            CheckSeverity::Block => ("[BLOCK]", Color32::from_rgb(248, 113, 113)),
                        };
                        ui.horizontal_wrapped(|ui| {
                            ui.colored_label(col, tag);
                            ui.label(RichText::new(&chk.title).strong());
                            ui.label(&chk.detail);
                        });
                    }
                    ui.separator();
                    ui.label(RichText::new("Steps").strong());
                    for (i, cmd) in plan.commands.iter().enumerate() {
                        ui.monospace(format!("{}. [{}] {} {}", i + 1, cmd.label, cmd.program, cmd.args.join(" ")));
                    }
                    ui.add_space(8.0);
                    let blocked = plan.has_blockers() || self.busy;
                    ui.horizontal(|ui| {
                        if ui.add_enabled(!blocked, egui::Button::new("Dry Run")).clicked() {
                            self.run_flash(true);
                        }
                        if ui
                            .add_enabled(!blocked && self.selected_device().is_some(), egui::Button::new("Flash Device"))
                            .clicked()
                        {
                            self.run_flash(false);
                        }
                    });
                }
            }
            Tab::Inspector => {
                ui.horizontal(|ui| {
                    ui.label("Image (.img):");
                    ui.text_edit_singleline(&mut self.inspect_path);
                    if ui.button("Inspect").clicked() {
                        self.run_inspect();
                    }
                });
                ui.separator();
                match &self.inspect_report {
                    Some(Ok(rep)) => {
                        ui.monospace(format!("Size   : {} bytes", rep.file_size));
                        ui.monospace(format!("SHA256 : {}", rep.sha256));
                        match &rep.kind {
                            ImageKind::AndroidBoot {
                                header_version,
                                kernel_size,
                                ramdisk_size,
                                page_size,
                                has_kernel,
                                ..
                            } => {
                                ui.monospace(format!("Format : ANDROID! v{header_version}"));
                                ui.monospace(format!("Kernel : {kernel_size} B (embedded={has_kernel})"));
                                ui.monospace(format!("Ramdisk: {ramdisk_size} B | Page: {page_size} B"));
                            }
                            ImageKind::AvbVbmeta {
                                avb_version_major,
                                avb_version_minor,
                                flags,
                                verity_disabled,
                                verification_disabled,
                                release_string,
                            } => {
                                ui.monospace(format!("Format : AVB0 v{avb_version_major}.{avb_version_minor}"));
                                ui.monospace(format!(
                                    "Flags  : 0x{flags:02x} (verity_disabled={verity_disabled}, verification_disabled={verification_disabled})"
                                ));
                                ui.monospace(format!("Release: {release_string}"));
                            }
                        }
                    }
                    Some(Err(e)) => {
                        ui.colored_label(Color32::from_rgb(248, 113, 113), e);
                    }
                    None => {
                        ui.label("Drop boot.img, recovery.img, or vbmeta.img here to inspect headers and AVB flags.");
                    }
                }
            }
            Tab::Rescue => {
                ui.label("1-Click Bootloop & Crash Puller");
                ui.label("Extracts /sys/fs/pstore/* (console-ramoops, pmsg-ramoops), recovery.log, dmesg, crash logcat, getprop & lpdump into a single .zip.");
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    ui.label("Output Folder:");
                    ui.text_edit_singleline(&mut self.rescue_out_dir);
                    if ui
                        .add_enabled(!self.busy && self.selected_device().is_some(), egui::Button::new("Pull Rescue Zip"))
                        .clicked()
                    {
                        self.run_rescue();
                    }
                });
            }
        });
    }
}

fn main() -> eframe::Result {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size(Vec2::new(920.0, 620.0))
            .with_drag_and_drop(true),
        ..Default::default()
    };
    eframe::run_native(
        "DroidForge",
        options,
        Box::new(|cc| {
            cc.egui_ctx.set_visuals(egui::Visuals::dark());
            Ok(Box::new(DroidForgeApp::default()))
        }),
    )
}
