# Changelog

All notable changes to **Pause** are documented in this file.

## [0.1.0] — 2026-12-04

### Added
- Standalone native Windows GUI (`eframe`/`egui`) and background system tray utility (`pause.exe`) with custom Fredoka typography and embedded application/tray icons.
- Windows 11 virtual desktop enumeration (`IVirtualDesktopManager` COM) and placement restoration (`MoveWindowToDesktop`) for existing desktops.
- Process inspection via read-only Win32 PEB reads (`NtQueryInformationProcess`) supporting VS Code workspaces/remote URIs and common file-based editors.
- Multi-monitor topology capture (`monitors`) with proportional work-area coordinate scaling across monitor/DPI changes.
- Dual-mode non-private browser capture:
  - Live Chrome DevTools Protocol (`127.0.0.1` / `[::1]`) tab lists, order, pinned/active states, and YouTube playback timestamps (`t`).
  - Read-only local session recovery fallback for Chromium SNSS (`Sessions/Session_*`) and Firefox (`recovery.jsonlz4` / `recovery.baklz4`, including both standard `%APPDATA%` and MSIX `%LOCALAPPDATA%\Packages` paths).
- Selective window & individual browser tab restore, snapshot naming/pinning, and conflict resolution (`Ask`, `Skip Running`, `Focus Existing`, `Launch Duplicates`).
- Dirty-checked periodic auto-checkpointing, `WM_QUERYENDSESSION` shutdown capture hook, optional sleep/hibernate hook, global capture hotkey (`Ctrl+Alt+Shift+P` default), and live Named Pipe config reload.
- Local crash sentinel (`runtime_state.json`), panic log capture, and `RestoreInProgress` failsafe guard.
- Secret/CLI redaction (`redact_secrets`), executable exclusions (`excluded_exes`), and zero-outbound-network manifest isolation.
- CLI interface (`snapshot`, `list`, `restore`, `tray`, `help`, `--version`).
- Full `GPL-3.0-only` license, `PRIVACY.md`, `TERMS.md`, `THIRD_PARTY_NOTICES.md`, Inno Setup installer script (`installer/pause.iss`), and GitHub Actions CI/release workflows.
