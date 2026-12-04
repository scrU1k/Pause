# Pause — Windows Session Snapshot & Workspace Restore

Pause is a lightweight, 100% offline Windows desktop session snapshot and restore utility built in Rust. It captures your running applications, window positions, multi-monitor layouts, Windows 11 virtual desktop assignments, open workspace/file targets, and non-private browser tabs—allowing you to reboot or shut down without losing your working layout.

---

## Purpose

Windows reboots, updates, and long uptimes force you to rebuild complex multi-desktop workflows from scratch: reopening VS Code repositories, editors, terminals, and browser windows spread across multiple Windows 11 Task View desktops.

Pause solves this without heavy runtimes, background cloud sync, or brittle VM hibernation:
- Take a lightweight JSON snapshot (typically 3–40 KB on disk) manually, via global hotkey, from the system tray, or automatically right before Windows shuts down or restarts.
- Restore your exact workspace in one click—relaunching applications, restoring minimized/maximized/normal placements (scaled proportionally if monitor layouts change), reopening browser tabs, and placing windows back onto their respective virtual desktops.

---

## Key Capabilities

- **Standalone Native GUI & Tray Daemon**: Built with `eframe`/`egui` (`pause.exe`), running natively without spawning a background terminal window and minimizing cleanly to the Windows system tray.
- **Windows 11 Virtual Desktop Awareness**: Queries `IVirtualDesktopManager` COM to map each window to its Task View virtual desktop and moves restored windows back via `MoveWindowToDesktop`.
- **Smart Window Filtering**: Automatically skips Windows OS background hosts and suspended UWP shells (`TextInputHost`, `ApplicationFrameHost` when unassigned, `CoreWindow`, desktop/taskbar shells) so snapshots stay focused on real user applications.
- **App & Document Context**: Inspects process command lines and working directories via Win32 PEB reads to reopen VS Code workspaces/remote URIs and supported file-based editors (Notepad, Word/Office, Blender, Photoshop, Affinity, etc.).
- **Dual-Mode Browser Tab Capture (Non-Private Only)**:
  - **CDP Mode**: When Chrome, Brave, or Microsoft Edge runs with `--remote-debugging-port`, Pause queries `127.0.0.1` / `[::1]` to capture exact open windows, tab URLs, order, pinned/active state, and YouTube playback timestamps (`t` parameter).
  - **Local Session-File Fallback**: Without CDP, Pause performs a read-only pass over the browser's most recent on-disk session recovery file (Chromium SNSS `Sessions/Session_*` or Firefox `recovery.jsonlz4` / `recovery.baklz4`).
- **Selective Restore & Conflict Handling**: Pick specific windows or individual browser tabs to restore, rename or pin favorite workspaces, and choose how to handle already-running applications (`Ask`, `Skip Running`, `Focus Existing`, or `Launch Duplicates`).
- **Shutdown Hook, Hotkey & Crash Recovery**:
  - Auto-captures on Windows shutdown/restart (`WM_QUERYENDSESSION`).
  - Optional opt-in capture on sleep/hibernate (disabled by default to keep sleep instant).
  - Periodic dirty-checked auto-checkpoints and a local crash sentinel (`runtime_state.json`) + restore guard (`RestoreInProgress`) to detect interrupted restarts or restores.
- **Configurable Retention & Rotation**: Keeps `3–20` unpinned snapshots (`10` by default) while preserving pinned snapshots indefinitely.

---

## How It Works

1. **Enumeration & Filtering**: Pause enumerates interactive top-level windows via `EnumDesktopWindows`, reads placement (`Normal`, `Minimized`, `Maximized`) and monitor topology, filters out OS shell/background surfaces and user-excluded executables (`excluded_exes`), and resolves virtual desktop GUIDs via `IVirtualDesktopManager`.
2. **Process & Browser Enrichment**: Using read-only `NtQueryInformationProcess` PEB inspection, Pause extracts launch arguments and working directories for standard-user processes. Browsers are enriched via loopback DevTools HTTP/WebSocket or read-only local session recovery files.
3. **Redaction & Atomic Persistence**: Sensitive query tokens/passwords and sensitive CLI flags are masked with `[REDACTED]` (when `redact_secrets` is enabled), then written atomically via temp-file + `sync_all` + rename into `%APPDATA%\Pause\sessions\`.
4. **Verified Restore**: On restore, Pause launches selected apps and `--new-window` browser sessions, polls for window handles, scales coordinates across monitor DPI/bounds if needed, and moves windows back onto their existing Windows 11 virtual desktops via `MoveWindowToDesktop`.

---

## Quick Start

### Install (Prebuilt Releases)

Download either the per-user installer (`Pause-v*-windows-x64-Setup.exe`, installs into `%LOCALAPPDATA%\Programs\Pause\`) or the portable archive (`Pause-v*-windows-x64-portable.zip`) from [GitHub Releases](https://github.com/scrU1k/Pause/releases).

> **Note on Windows Defender SmartScreen (Unsigned Open-Source Binary):**  
> Prebuilt releases are compiled directly from source via GitHub Actions with verifiable **Build Provenance Attestations** and `SHA256SUMS.txt`, but are **not Authenticode code-signed** with a commercial certificate. Windows SmartScreen may show *"Windows protected your PC"* until the binary builds reputation. You can verify the downloaded file hash with:
> ```powershell
> Get-FileHash .\Pause-*.zip -Algorithm SHA256
> ```
> Or build locally from source below.

### Build from Source

Requires the Rust toolchain (`x86_64-pc-windows-msvc`):

```powershell
cargo build --release
```

The standalone binary is built at `target\release\pause.exe`.

### GUI Dashboard (Default)

Launch `target\release\pause.exe` directly from File Explorer or a terminal:
- **Snapshots**: Click any snapshot card to inspect its windows and tabs, rename/pin it, or restore all/selected items.
- **Live Desktops**: View currently open windows grouped by Windows 11 virtual desktop in real time.
- **Settings**: Configure retention (`3–20`), auto-checkpoint interval, shutdown/sleep triggers, startup launch, global hotkey (`Ctrl+Alt+Shift+P` default), conflict policy, secret redaction, app exclusions, and optional fixed CDP ports.
- **Privacy & Legal**: Built-in viewer for Pause's offline architecture, Privacy Policy, Terms of Service, Known Limitations, and GPLv3 / font licenses.

### CLI Commands

```powershell
# Launch the interactive GUI dashboard (default)
.\pause.exe

# Capture a manual snapshot immediately
.\pause.exe snapshot

# List all saved snapshot profiles
.\pause.exe list

# Restore the latest snapshot (with optional conflict policy: skip | focus | relaunch)
.\pause.exe restore latest
.\pause.exe restore latest --conflict=skip

# Restore a specific snapshot JSON file
.\pause.exe restore "C:\Users\<User>\AppData\Roaming\Pause\sessions\2026-12-04_15-30-00_manual.json"

# Run in the background system tray only
.\pause.exe tray

# Show version or CLI usage
.\pause.exe --version
.\pause.exe help
```

### Optional Browser Setup for Live CDP Tab Capture

For exact live tab capture and YouTube timestamps, launch your Chromium browser with loopback remote debugging enabled:

```cmd
brave.exe --remote-debugging-port=9222 --remote-debugging-address=127.0.0.1
```

Or append `--remote-debugging-port=9222` to your browser shortcut target. Without this flag, Pause automatically falls back to read-only local browser session files.

---

## Local Storage Locations

All application data is stored locally under `%APPDATA%\Pause\`:

- **Configuration**: `%APPDATA%\Pause\config.toml`
- **Session Snapshots**: `%APPDATA%\Pause\sessions\YYYY-MM-DD_HH-MM-SS_<trigger>.json`
- **Logs & Crash Sentinel**: `%APPDATA%\Pause\logs\pause.log.<date>` and `%APPDATA%\Pause\runtime_state.json`

---

## Known Limitations & Possible Failure Modes

Pause operates strictly within standard Windows user-mode boundaries (`asInvoker`, 100% offline):

- **Non-CDP Browser Fallback Timing**: Without `--remote-debugging-port`, Pause reads only the single newest on-disk browser session recovery file (`Sessions/Session_*` or Firefox `recovery.jsonlz4` across standard and Microsoft Store/MSIX profile paths). Tabs not yet flushed to disk or profiles without *"Continue where you left off"* may still yield incomplete or empty tab lists.
- **Deleted Virtual Desktops (`IVirtualDesktopManager`)**: Windows' public `IVirtualDesktopManager` COM interface only allows moving windows onto **existing** virtual desktops; it cannot recreate deleted Windows 11 Task View desktops. If a snapshot's desktop GUID no longer exists on restore, Windows places the restored window on the currently active desktop.
- **Chromium Split Tabs & Tab Groups**: Restoring browsers via `--new-window` preserves separate windows and tab order, whereas internal browser split-tab panes, tab groups, and non-CDP playback timestamps cannot be reproduced through launch flags.
- **Elevated (Administrator) Apps & UIPI**: Because Pause runs un-elevated (`asInvoker`), Windows User Interface Privilege Isolation (UIPI) blocks inspecting command lines or moving/repositioning windows owned by Run-as-Administrator processes.
- **Shutdown Grace Window (`WM_QUERYENDSESSION`)**: Windows grants applications a short grace period during shutdown or restart. Forced restarts or sudden power loss can interrupt capture, in which case Pause falls back to the latest auto-checkpoint.
- **Unsaved Buffers, UWP Apps & Complex State**: Pause restores launched programs, placements, virtual desktops, and supported file/URI targets—it does **not** save or restore unsaved in-memory edits (such as unsaved documents, CAD/image layers, or form inputs) or complex internal UWP panes. Always save open work before restarting.
- **Incognito / Private Windows**: Excluded strictly by design and cannot be captured.

---

## Privacy & Security

Pause is designed from the ground up as an **offline-only local utility**:
- **Zero external network access**: No telemetry, analytics, update checks, cloud sync, or outbound sockets.
- **Windows manifest isolation**: `build.rs` embeds an application manifest declaring zero `internetClient` or `internetClientServer` capabilities.
- **Loopback-only browser queries**: Optional browser CDP calls strictly validate and target `127.0.0.1` / `[::1]`.
- **Automatic secret redaction & exclusions**: Common sensitive URL parameters (`token`, `auth`, `key`, `secret`, `password`, `jwt`, etc.) and sensitive CLI flags are redacted as `[REDACTED]` before disk writes (`redact_secrets`), and sensitive apps can be skipped via `excluded_exes`.

Read the full policy in [PRIVACY.md](PRIVACY.md).

---

## Terms of Service & License

- **License**: GNU General Public License v3.0 only ([`GPL-3.0-only`](LICENSE)) — Copyright (c) 2026 U1krSh `<dev@scrU1k.com>`.
- **Warranty Disclaimer (`AS IS`)**: In accordance with Sections 15 and 16 of GPLv3, Pause is provided **"AS IS"** without warranty of any kind, including data recovery guarantees. Read the full terms in [TERMS.md](TERMS.md).
- **Third-Party & Font Notices**: Bundled Fredoka fonts (`OFL-1.1`) and statically linked Rust crates are documented in [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md) and [assets/fonts/OFL.txt](assets/fonts/OFL.txt).
