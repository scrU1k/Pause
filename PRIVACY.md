# Privacy Policy — Pause (Windows Session Snapshot)

**Effective Date:** December 4, 2026  
**Project:** Pause — Windows Session Snapshot  
**Maintainer / Author:** U1krSh `<dev@scrU1k.com>`  
**License:** GNU General Public License v3.0 only (`GPL-3.0-only`)

---

## 1. Core Commitment: 100% Offline, Zero Telemetry

Pause is engineered from the ground up as an **entirely offline desktop utility**.

- **Zero external network access:** Pause contains no analytics, telemetry, crash reporting servers, update checkers, ad SDKs, or external HTTP clients.
- **OS-level capability isolation:** Pause's embedded Windows application manifest (`build.rs`) declares **no** `internetClient` or `internetClientServer` capabilities.
- **Local loopback only (optional browser inspection):** When querying a Chromium-based browser (Chrome, Brave, Edge) with remote debugging enabled, Pause communicates exclusively with local loopback addresses (`127.0.0.1` / `[::1]`) and strictly rejects non-loopback WebSocket endpoints.
- **No cloud sync:** Pause never uploads, syncs, mirrors, or shares any data off your device.

---

## 2. Information Pause Captures Locally

When you trigger a snapshot manually, via hotkey, via tray, or automatically (auto-checkpoint, shutdown, sleep/hibernate), Pause reads the following desktop state locally and saves it to disk on your computer:

1. **Window & Application Metadata:**
   - Top-level visible window titles, window geometry/placement (minimized, maximized, normal coordinates), and DPI/monitor topology (`monitors`).
   - Windows virtual desktop identifiers and names (`IVirtualDesktopManager` COM).
   - Executable path, working directory, and process command-line arguments (including extracted file paths / VS Code remote workspace URIs when supported).
2. **Browser Tabs & Playback Context (Non-Private Windows Only):**
   - For Chromium browsers launched with `--remote-debugging-port`: open non-incognito window/tab URLs, titles, tab order, pinned/active state, and active video playback timestamps (such as YouTube `t` parameters via local page evaluation).
   - For browsers without remote debugging enabled: read-only inspection of the browser's own single most recent on-disk session recovery file (`Sessions/Session_*` SNSS for Chromium or `recovery.jsonlz4` / `recovery.baklz4` for Firefox), matched strictly against currently open non-private window titles.
3. **Configuration, Crash Sentinel & Logs:**
   - User preferences (`config.toml`), diagnostic file logs (`logs/`), and runtime clean-exit/crash sentinel state used solely for local crash recovery.

---

## 3. What Pause Intentionally Excludes & Redacts

- **Incognito / Private Windows:** Browser tabs marked as incognito/off-the-record are strictly skipped during capture.
- **Secret & Token Redaction (`redact_secrets`, enabled by default):** Sensitive URL query parameters (e.g., `token`, `auth`, `key`, `secret`, `password`, `code`, `session`, `sig`, `jwt`, `bearer`, credentials in URL authority) and sensitive command-line flag values (e.g., `--password=`, `--token=`, `--api-key=`) are automatically replaced with `[REDACTED]` before writing snapshots to disk. *(Review [Settings -> Privacy Redaction](README.md) or verify saved JSON snapshots before sharing them externally.)*
- **User App Exclusions (`excluded_exes`):** Any executable listed in your exclusion list (e.g., `keepass.exe`, password managers, chat apps) is skipped completely during capture.

---

## 4. Where Your Data Lives & Retention Control

All data stays on your local Windows user profile under `%APPDATA%\Pause\`:

- **Settings:** `%APPDATA%\Pause\config.toml`
- **Snapshots:** `%APPDATA%\Pause\sessions\YYYY-MM-DD_HH-MM-SS_<trigger>.json`
- **Logs & Crash Recovery:** `%APPDATA%\Pause\logs\` and `%APPDATA%\Pause\runtime_state.json`

**Your controls:**
- Snapshot JSON files are plain, human-readable text you can inspect, edit, or delete at any time.
- Pause automatically rotates unpinned manual and auto-checkpoint snapshots according to your configured retention limit (`max_sessions`, default `10`, range `3–20`). Pinned snapshots are preserved until you unpin or delete them.
- Deleting `%APPDATA%\Pause\` completely removes all saved snapshots, settings, sentinels, and logs from your system.

---

## 5. Third-Party Browsers & Operating System Boundaries

Pause reads local state exposed by Microsoft Windows APIs and third-party browsers (Chrome, Brave, Edge, Firefox) on your machine. When Pause launches or restores those applications, their respective privacy policies apply to how those applications handle your browsing data or account sync.

---

## 6. Changes & Contact

Because Pause sends no data off your machine, this Privacy Policy reflects local software behavior bundled with your version of Pause. Questions, bug reports, or privacy concerns can be directed to **U1krSh `<dev@scrU1k.com>`** or the project repository.
