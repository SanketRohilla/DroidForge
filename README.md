# DroidForge

**Cross-platform Smart Android Flasher, Image Inspector & Bootloop Rescue Studio** for **Windows, Linux, and macOS**.

DroidForge replaces fragile `.bat` / `.sh` scripts with a **manifest-driven (`flash.toml`) safety planner** built in Rust (`eframe` native desktop GUI + `droidforge` CLI).

## Why DroidForge

- **Kernel / Recovery Mismatch Guard:** Detects active `uname -r` and blocks accidental recovery-only flashes (such as flashing a `6.18` recovery onto a `5.15` boot kernel where recovery shares `boot`/`vendor_boot`) before breaking touch.
- **Pre-Flight SHA-256 & Image Header Inspection:** Built-in pure-Rust parser for `ANDROID!` (`v0–v4` `boot.img` / `recovery.img`) and `AVB0` (`vbmeta.img` flags byte `123` verification), verifying every payload before touching partitions.
- **Slot-Aware Planning:** Auto-detects `ADB`, `Recovery`, `Sideload`, `Fastboot`, `Fastbootd`, active A/B slot (`_a`/`_b`), and device codename.
- **1-Click Bootloop & Crash Rescue:** Extracts `/sys/fs/pstore/*` (`console-ramoops`, `pmsg-ramoops`), `recovery.log`, `dmesg`, `logcat -b crash`, `getprop`, and `lpdump` into one timestamped `.zip` + `RESCUE_REPORT.md`.

## Quick Start

### Desktop GUI (`DroidForge`)
1. Download the binary for your OS from [Releases](https://github.com/SanketRohilla/DroidForge/releases) (or run `cargo run --release -p droidforge-gui`).
2. Drag-and-drop any `flash.toml` (to plan/flash), or any `boot.img` / `recovery.img` / `vbmeta.img` (to inspect headers & AVB flags).
3. Review `[PASS]` / `[WARN]` / `[BLOCK]` preflight checks, run a **Dry Run**, or flash live.

### CLI (`droidforge`)
```bash
droidforge scan
droidforge inspect recovery-ofox-6.18.67-tapas.img
droidforge plan examples/tapas-6.18.67-flash.toml
droidforge flash examples/tapas-6.18.67-flash.toml --dry-run
droidforge rescue --out ./rescue_dumps
```

## Example `flash.toml`

See [`examples/tapas-6.18.67-flash.toml`](./examples/tapas-6.18.67-flash.toml).
