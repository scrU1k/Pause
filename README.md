# ⏸️ Pause — Windows Session Snapshot & State Restore

A lightweight, zero-dependency Windows desktop state snapshot and restore utility built in Rust with a clean, minimal GUI dashboard.

Pause captures your running applications, window positions, states (maximized, normal, minimized), multi-monitor layouts, and **Windows 11 virtual desktop assignments** (`IVirtualDesktopManager` COM), saving them into timestamped session snapshots before restart, shutdown, or on demand.

---

## ⚡ Key Highlights

- **Modern Minimal GUI Dashboard**: Built with `egui`/`eframe`, opening instantly with tabs for Snapshots, Live Desktop inspection, Settings, and Privacy disclosures.
- **Ultra-low footprint**: Standalone single executable, zero external runtimes or framework bloat.
- **100% Offline & Private**: Zero external internet access or telemetry. All communications are strictly local.
- **Virtual Desktops**: Captures which windows belong to which Windows 11 Task View virtual desktop and restores their assignments.
- **Auto-Capture on Shutdown / Restart**: Listens for `WM_QUERYENDSESSION` to automatically take a snapshot right before Windows shuts down.
- **Failsafe Restore Guard**: Tracks `RestoreStatus` (including `RestoreInProgress` crash sentinels) and verifies restored windows.
- **Configurable Retention**: Stores 10 snapshots by default (configurable from 3 to 20), automatically rotating out older sessions.
- **Browser Tab Support (CDP)**: Chromium-based browsers (Brave, Chrome, Edge) can capture full tab lists and YouTube video timestamps via loopback Chrome DevTools Protocol (`127.0.0.1`).

---

## 🚀 Quick Start

### 1. Run the GUI Dashboard (Default)

Simply run:
```powershell
.\target\release\pause.exe
```
Or double-click `pause.exe` from File Explorer. This launches the interactive dashboard:
- **📸 Snapshots Tab**: View snapshot history cards, delete old profiles, inspect window geometry & virtual desktop mapping, and restore with one click.
- **🪟 Live Desktops Tab**: Inspect currently active windows and their virtual desktop IDs in real-time.
- **⚙️ Settings Tab**: Adjust snapshot retention (3–20), toggle shutdown/restart auto-capture, or enable sleep/hibernate capture.
- **🛡️ Privacy Tab**: Verified offline and privacy assurances.

### 2. CLI Commands

Pause also maintains a full-featured CLI interface:
```powershell
# Take a manual snapshot of your current desktop state:
.\pause.exe snapshot

# List all saved snapshot profiles:
.\pause.exe list

# Restore the most recent snapshot:
.\pause.exe restore latest

# Restore a specific session snapshot:
.\pause.exe restore "C:\Users\<User>\AppData\Roaming\Pause\sessions\2026-11-24_20-10-12_manual.json"

# Run in background system tray mode only:
.\pause.exe tray

# View CLI options:
.\pause.exe help
```

---

## 🌐 Browser Tab Capture (Optional Setup)

For browser tabs and YouTube playback timestamps to be captured via CDP:
1. Launch your browser with the debugging flag:
   ```cmd
   brave.exe --remote-debugging-port=9222 --remote-debugging-address=127.0.0.1
   ```
2. Or modify your desktop/taskbar shortcut target to append `--remote-debugging-port=9222`.

*Note: Incognito tabs cannot be captured by design for privacy and Chromium security boundaries.*

---

## 📁 Storage Locations

- **Config**: `%APPDATA%\Pause\config.toml`
- **Session Snapshots**: `%APPDATA%\Pause\sessions\YYYY-MM-DD_HH-MM-SS_<trigger>.json`
- **Logs**: `%APPDATA%\Pause\logs\pause.log.<date>`
