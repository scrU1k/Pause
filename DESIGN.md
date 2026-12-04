# ⏸️ Pause — Windows Session Snapshot App
### Tech Stack: Rust + `windows-rs` + `egui` (tray)

> [!IMPORTANT]
> **Goal**: Single `.exe`, zero runtime deps, system tray icon. Right-click → Save State / Restore State. State stored as a JSON snapshot. Works across restarts. App name: **Pause**.
>
> **v1 restore semantics (resolved)**: Restore is *user-invoked* — tray menu → "Restore Last Session" (the most recent snapshot; a submenu lists older sessions for selection) or CLI `pause restore [--session=ID]`. No auto-restore on login in v1; see *Phase 1 — Restore semantics* and *Phase 6*.

---

## Architecture Overview

```mermaid
flowchart TD
    A["Pause.exe (Tray App)"]
    A --> B["Snapshot Engine"]
    A --> C["Restore Engine"]
    A --> D["Tray UI (tray-icon / egui)"]
    A --> E["Trigger Listener"]
    A --> F["Failsafe Guard"]
    A --> G["Session Store\n(rotation + retention)"]

    B --> B1["EnumWindows\n(all visible windows)"]
    B --> B2["IVirtualDesktopManager\n(COM — desktop assignments)"]
    B --> B3["CDP Client\n(browser tabs via WebSocket — localhost only)"]
    B --> B4["Process Info\n(exe path + cmdline args)"]
    B --> B5["Serialize → session.json"]

    C --> C1["Launch Processes\n(CreateProcess)"]
    C --> C2["Restore Window Layout\n(SetWindowPos / ShowWindow)"]
    C --> C3["Restore Virtual Desktops\n(MoveWindowToDesktop COM)"]
    C --> C4["Open Browser Tabs\n(CDP or launch with URLs)"]
    C --> C5["Failsafe: verify windows appeared\n→ mark restore complete"]

    E --> E1["WM_QUERYENDSESSION\n(shutdown / restart)"]
    E --> E2["WM_POWERBROADCAST / PBT_APMSUSPEND\n(sleep / hibernate — opt-in)"]

    G --> G1["Rotate oldest when limit hit\n(default: 10, range: 3–20)"]
```

---

## Project Structure

```
pause/
├── Cargo.toml
├── src/
│   ├── main.rs              # Tray app entry point
│   ├── snapshot/
│   │   ├── mod.rs
│   │   ├── windows.rs       # EnumWindows, GetWindowRect, process info
│   │   ├── desktops.rs      # IVirtualDesktopManager COM
│   │   ├── browsers.rs      # CDP WebSocket client (localhost only)
│   │   └── apps.rs          # Special handling: VSCode, Terminal, etc.
│   ├── restore/
│   │   ├── mod.rs
│   │   ├── launcher.rs      # CreateProcess, wait for windows
│   │   ├── layout.rs        # SetWindowPos, ShowWindow
│   │   └── desktops.rs      # MoveWindowToDesktop
│   ├── triggers.rs          # Shutdown / sleep / hibernate listeners
│   ├── failsafe.rs          # Restore verification + crash recovery
│   ├── store.rs             # Session rotation + retention (3–20)
│   ├── model.rs             # Snapshot data structures (serde)
│   └── tray.rs              # tray-icon UI + settings panel
├── sessions/                # Saved snapshot JSONs (in AppData)
└── README.md
```

---

## Data Model (`model.rs`)

```rust
#[derive(Serialize, Deserialize)]
pub struct SessionSnapshot {
    pub captured_at: String,       // ISO 8601
    pub trigger: SnapshotTrigger,  // how it was captured
    pub restore_status: RestoreStatus, // for failsafe tracking
    pub virtual_desktops: Vec<VirtualDesktop>,
    pub windows: Vec<WindowEntry>,
}

#[derive(Serialize, Deserialize)]
pub enum SnapshotTrigger {
    Manual,          // user clicked "Save State Now"
    Shutdown,        // auto-captured on shutdown/restart (default ON)
    Sleep,           // auto-captured on sleep (opt-in, default OFF)
    Hibernate,       // auto-captured on hibernate (opt-in, default OFF)
}

#[derive(Serialize, Deserialize)]
pub enum RestoreStatus {
    NotRestored,                             // never used for restore yet
    RestoreInProgress,                       // crash sentinel — set at restore start
    RestoreComplete,                         // all windows confirmed back up
    RestorePartial { failed: Vec<String> },  // some windows didn't appear
}

#[derive(Serialize, Deserialize)]
pub struct VirtualDesktop {
    pub id: String,                // GUID from Windows COM
    pub name: Option<String>,
    pub index: usize,
}

#[derive(Serialize, Deserialize)]
pub struct WindowEntry {
    pub title: String,
    pub exe_path: String,
    pub cmdline_args: Vec<String>,
    pub working_dir: Option<String>,
    pub desktop_id: String,        // Which virtual desktop
    pub rect: WindowRect,
    pub placement: WindowPlacement, // Normal / Minimized / Maximized
    pub app_kind: AppKind,
    pub browser_tabs: Option<Vec<BrowserTab>>,
}

#[derive(Serialize, Deserialize)]
pub struct BrowserTab {
    pub url: String,
    pub title: String,
    pub window_id: u32,
    pub youtube_timestamp_secs: Option<f64>,  // via CDP JS injection
}

#[derive(Serialize, Deserialize)]
pub enum AppKind {
    Browser { cdp_port: Option<u16> },   // Some → --remote-debugging-port=N on launch
    VSCode,
    WindowsTerminal,
    Generic,
}
```

---

## Implementation Phases

### Phase 1 — Core Snapshot + Restore (CLI)
**Goal**: `pause snapshot` and `pause restore [--session=latest|ID]` work from terminal.

- [ ] `EnumWindows` → collect all visible top-level windows
- [ ] `QueryFullProcessImageName` → get exe path per window
- [ ] `NtQueryInformationProcess` / WMI → get cmdline args
- [ ] `GetWindowPlacement` → position, size, min/max state
- [ ] `IVirtualDesktopManager::GetWindowDesktopId` → desktop GUID
- [ ] Serialize all to `session.json`
- [ ] Restore: `CreateProcess` → wait → `SetWindowPos` → `MoveWindowToDesktop`

> **Restore semantics (resolved)**: Restore is user-invoked — tray → "Restore Last Session" or CLI `pause restore`. No auto-restore at login in v1 (the stored `RestoreStatus` field remains for the failsafe sentinel regardless of who started the restore).

---

### Phase 2 — Browser Tab Capture (CDP)

Chrome, Brave, and Edge all support the **Chrome DevTools Protocol**.

**Setup (one-time by user, or handled by app):**
```
brave.exe --remote-debugging-port=9222 --remote-debugging-address=127.0.0.1
```

**Discovery — finding the port when Pause didn't launch the browser** (Phase 2 addition):
- While capturing, read `DevToolsActivePort` from the browser's user-data dir (first line = port, second line = WS path like `/devtools/browser/<uuid>`):
  - Chrome: `%LOCALAPPDATA%\Google\Chrome\User Data\DevToolsActivePort` (also Chrome SxS)
  - Edge: `%LOCALAPPDATA%\Microsoft\Edge\User Data\DevToolsActivePort`
  - Brave: `%LOCALAPPDATA%\BraveSoftware\Brave-Browser\User Data\DevToolsActivePort`
- If found: store `cdp_port` (and connect via `ws://127.0.0.1:<port><path>`) so restore can attach tabs to the already-running browser.
- If not found (browser not running, or no file): store `cdp_port: None` and offer, on restore, to relaunch the browser with the flag — gracefully, with user confirmation. On settings, allow a per-browser fixed port instead of auto-discovery.

**Capture flow:**
```
GET http://localhost:9222/json  →  list of all open tabs (URL, title, id)

For YouTube tabs:
  CDP Runtime.evaluate → document.querySelector('video').currentTime
  → saves timestamp, restores as ?t=<seconds>s in URL
```

**Restoration:**
- Browser already running: open new tabs via CDP `Target.createTarget`
- Browser not running: launch with `--remote-debugging-port=<port>` when known, else launch with all URLs as args: `brave.exe url1 url2 ...`

**Restore conflicts — apps already running** (resolved):
If a non-browser restored app is already running (match by exe path), show **one confirmation** listing the running apps:
- **[R] Restore anyway** (default) — duplicates open alongside
- **[S] Skip running apps** — restore only apps not currently open
- **[C] Close the running instances first** — normal close path; each close shows its own confirmation/prompts

CLI `pause restore`: prints the conflict list; default = Restore anyway.

**Crates**: `windows`, `serde`, `serde_json`, `chrono` (+ raw TCP/HTTP or `reqwest` scoped to loopback for `/json` discovery — loopback HTTP is exempt from the internetClientServer capability)

---

### Phase 3 — System Tray UI

**Tray menu** (right-click on icon in taskbar):
```
⏸ Pause

💾 Save State Now
📂 Restore Last Session
  └─ [Session: 22 Nov 19:54] ▶
  └─ [Session: 20 Nov 09:12] ▶
⚙  Settings
  ├─ Auto-capture before shutdown
  ├─ Browser CDP ports
  └─ Launch at startup
━━━━━━━━━━━━━━━━━━━━
✕ Exit
```

**Crate options** (in order of simplicity):
- [`tray-icon`](https://crates.io/crates/tray-icon) — lightweight, no egui needed for a pure menu
- [`egui` + `eframe`](https://crates.io/crates/egui) — if a settings window is needed

> [!TIP]
> `tray-icon` with a native Windows context menu is the lowest-footprint approach. egui only needed for the settings panel.

---

### Phase 4 — Auto-capture Triggers (Shutdown + Sleep/Hibernate)

#### 4a — Shutdown / Restart (Default ON)

Windows sends a **`WM_QUERYENDSESSION`** message to all top-level windows before shutting down. Pause registers a hidden message-only window (`HWND_MESSAGE`) to receive it, fires the snapshot, then returns `TRUE` to let the shutdown proceed.

```rust
WM_QUERYENDSESSION => {
    // Windows gives us a few seconds before forcing shutdown
    snapshot::capture_all(SnapshotTrigger::Shutdown).await;
    return TRUE; // allow shutdown to continue
}
WM_ENDSESSION => {
    // Final confirmation — flush and exit cleanly
}
```

> [!NOTE]
> Windows gives apps ~5 seconds in `WM_QUERYENDSESSION` before killing them. Pause will capture as much as possible in that window; a partial snapshot is still better than none. The snapshot is tagged `trigger: Shutdown` so the user can see it was auto-captured.

#### 4b — Sleep / Hibernate (Opt-in, Default OFF)

```rust
// WM_POWERBROADCAST with PBT_APMSUSPEND fires just before sleep/hibernate
WM_POWERBROADCAST => {
    if wparam == PBT_APMSUSPEND && settings.capture_on_sleep {
        snapshot::capture_all(SnapshotTrigger::Sleep).await;
    }
}
```

**Settings UI toggle:**
```
[ ] Capture snapshot on sleep / hibernate
    ⚠ Not recommended — sleep is meant to be instant.
       This adds a brief delay before your device sleeps.
```

> [!WARNING]
> Sleep/hibernate capture is **not recommended by default** because: (a) sleep should be instant, (b) apps are rarely in a state worth saving mid-session, (c) repeated sleep snapshots can fill the rotation quickly. Users who explicitly want it can opt in.

---

### Phase 5 — Failsafe Restore Guard (`failsafe.rs`)

**Part 1 — Crash Sentinel (Restore-in-Progress Flag)**

Before restore starts, Pause writes `RestoreStatus::RestoreInProgress` into the snapshot JSON. On next launch, if Pause sees `RestoreInProgress` in the most recent snapshot, it knows the previous restore didn't complete cleanly:

```
⚠ Last restore didn't complete
  Pause crashed or was interrupted while restoring your session from 22 Nov 19:54.
  [Try Again]  [Dismiss]
```

**Part 2 — Window Verification (Post-launch Check)**

After launching each process, Pause polls for the expected window to appear for up to 10 seconds — match by exe path (`WindowEntry.exe_path`), then by title containing the stored title (case-insensitive). If it doesn't:

- Marks that entry as `failed` in `RestorePartial`
- Shows a summary notification:

```
✅ Pause restored 11 of 13 items
⚠ 2 apps didn't reopen: Blender, Windows Terminal
  [Retry failed]  [View details]
```

This catches:
- Apps that crashed on launch
- Apps that need manual interaction (e.g. a login screen)
- Processes blocked by UAC that the user dismissed

---

### Phase 6 — Session Store + Rotation (`store.rs`)

**Default**: Store **10** snapshots. When the 11th is saved, the oldest is deleted.  
**Configurable**: 3 to 20 snapshots (slider in settings).

```
%APPDATA%\Pause\sessions\
├── 2026-11-22_19-54-30_manual.json
├── 2026-11-22_09-12-15_shutdown.json
├── 2026-11-20_22-30-05_manual.json
└── ...
```

Filename format: `YYYY-MM-DD_HH-MM-SS_<trigger>.json` (resolved: add seconds — two saves in the same minute would otherwise collide).

**Tray menu** (updated):
```
⏸ Pause

💾 Save State Now
📂 Restore Session
  ├─ 📌 22 Nov 19:54:30 — Manual     ▶
  ├─ 🔄 22 Nov 09:12:15 — Shutdown   ▶
  ├─ 📌 20 Nov 22:30:05 — Manual     ▶
  └─ ... (up to configured max)
⚙  Settings
  ├─ Max saved sessions: [10] (3–20)
  ├─ Auto-capture on shutdown: [✅ ON]
  ├─ Auto-capture on sleep:    [⬜ OFF] ⚠ not recommended
  ├─ Browser debugging ports   (auto-discover per browser, or set a fixed port)
  └─ Launch at startup
━━━━━━━━━━━━━━━━━━━━
🔒 100% offline — no internet access
✕ Exit
```

> Note: the failsafe conflict list (Phase 2) is also worth surfacing in the restore summary.

---

### Phase 7 — Privacy & No-Internet Guarantee

> [!IMPORTANT]
> **Pause never touches the internet.** This is a hard design constraint, not just a setting.

**How it's enforced:**

| Layer | Implementation |
|-------|---------------|
| **Code** | Zero outbound network calls. CDP calls go to `127.0.0.1` (localhost) only — your own browser, never an external server. |
| **No network crates** | `reqwest` scoped to `127.0.0.1` for the `/json` discovery endpoint; no DNS lookups, no TLS to external hosts. (Loopback HTTP is exempt from the `internetClientServer` manifest capability.) |
| **Windows manifest** | App manifest declares no network capabilities (`internetClient`, `internetClientServer` — left out entirely). |
| **Firewall rule (optional)** | On first run, Pause can offer to add a Windows Firewall outbound block rule for itself — belt-and-suspenders. |
| **In-app disclosure** | Persistent footer in settings + tray menu item: `🔒 100% offline — no internet access`. |
| **Snapshot files** | Stored locally in `%APPDATA%\Pause\sessions\` — never uploaded, never synced. |

**In-app privacy notice** (shown on first launch and in settings):
```
🔒 Privacy Notice
Pause operates entirely offline. It does not connect to the internet,
collect telemetry, or transmit any data. All session snapshots are
stored locally on your device at:
  %APPDATA%\Pause\sessions\

Snapshots may contain window titles, file paths, and browser URLs.
They are never shared outside your device.

A full Privacy Policy, Terms of Service, and License are available in:
- `LICENSE` (`GPL-3.0-only`)
- `PRIVACY.md`
- `TERMS.md`
- `THIRD_PARTY_NOTICES.md`
```

---

## Key Crate Dependencies

```toml
[dependencies]
windows = { version = "0.58", features = [
    "Win32_UI_WindowsAndMessaging",
    "Win32_System_Threading",
    "Win32_System_ProcessStatus",
    "Win32_System_Power",          # WM_POWERBROADCAST / sleep detection
    "Win32_UI_Shell",
    "Win32_System_Com",
] }
serde = { version = "1", features = ["derive"] }
serde_json = "1"
tokio = { version = "1", features = ["full"] }
tokio-tungstenite = "0.21"        # CDP WebSocket — localhost only
tray-icon = "0.14"
chrono = { version = "0.4", features = ["serde"] }
# reqwest optional — localhost HTTP GET for /json discovery; raw TCP also works
```

---

## What It Won't Do (Honest Limitations)

| Limitation | Handling |
|-----------|----------|
| **Incognito tabs** | CDP is blocked from seeing them by design. Pause will show a banner in the UI: *"Incognito tabs are never captured — save anything important before restarting."* |
| **Virtual desktop names** | ✅ Yes — same page. These are Windows 11 Task View desktops (Desktop 1/2/3). We capture which window lives on which desktop GUID and restore the assignment. Names themselves (if you've renamed them) can't be re-set via COM, but the layout (which app is on which desktop) is fully restored. |
| **App internal state** | Pause informs users in the UI: *"Save your work before capturing — Pause restores windows and files, not unsaved edits."* See the **Open File Restore** section below for what is possible. |
| **UAC-elevated apps** | See explanation below ↓ |
| **Restoring while the same apps are still running** | Not silent — one confirmation listing the running apps: *Restore anyway* (default) / *Skip running apps* / *Close running instances first* (Phase 2). Browsers are exempt (new tabs open alongside). |

### Elevation Detail

- **Most apps** (browser, VSCode, Terminal, editors) → no elevation, restores silently ✅
- **Elevated apps** (admin cmd, some system tools) → Pause relaunches them, Windows shows the UAC shield prompt for each one, user clicks Yes → they come back elevated ⚠️
- Pause will warn in the UI which apps needed elevation so you're not surprised
- Limitation: the original command line of an *elevated* process cannot be captured without elevation (`NtQueryInformationProcess` + `ReadProcessMemory` fails for non-elevated callers). Elevated entries still restore by exe path and layout, but `cmdline_args` may be empty/default. |

### Open File Restore (Editors, Creative Apps)

This is better than "not possible" — here's what Pause can do per app:

| App | Method | Result |
|-----|--------|--------|
| **VSCode** | VSCode auto-restores its own workspace. Pause relaunches with the same `--folder-uri` / workspace path as CLI arg | ✅ Reopens same folder + files |
| **Word / Excel / PowerPoint** | COM automation (`IRunningObjectTable`) or window title parse (`"filename.docx - Word"`) → relaunch `winword.exe "path\file.docx"` | ✅ Reopens same file |
| **Blender** | Window title = `"filename.blend - Blender"` → relaunch `blender.exe "path\file.blend"` | ✅ Reopens same file |
| **Photoshop** | Window title parse → relaunch `photoshop.exe "path\file.psd"` | ✅ Reopens same file (last-saved state) |
| **Affinity (Photo/Designer/Publisher)** | Same: window title → relaunch with file path arg | ✅ Reopens same file |
| **Paint** | Window title parse → relaunch with file | ✅ |
| **Generic editors** | Enumerate open file handles via `NtQueryInformationProcess` as fallback | ⚠️ Best-effort |

> [!NOTE]
> **Unsaved edits are still lost** — Pause can reopen the *file*, not the *unsaved changes*. The app will make this clear. For VSCode specifically, it also auto-saves scratch state so unsaved buffers may survive too.

### DevToolsActivePort format

When discovered, it is:
```
9222
/devtools/browser/01234567-89ab-cdef-0123-456789abcdef
```
(Line 1 = port; line 2 = browser WebSocket path.)

---

## Build & Distribution

- Single `cargo build --release` → one `.exe` (~5–8MB stripped)
- No installer needed: drop in `%APPDATA%\Pause\` and add to startup
- Sessions saved to `%APPDATA%\Pause\sessions\YYYY-MM-DD_HH-MM-SS.<trigger>.json`

---

## Development Order

```mermaid
flowchart LR
    P1["Phase 1\nCore Snapshot CLI\n~1–2 days"] --> P2["Phase 2\nBrowser CDP\n~1 day"]
    P2 --> P3["Phase 3\nTray UI\n~1 day"]
    P3 --> P4["Phase 4\nAuto-capture Triggers\n~1 day"]
    P4 --> P5["Phase 5\nFailsafe Guard\n~half day"]
    P5 --> P6["Phase 6\nSession Rotation\n~half day"]
    P6 --> P7["Phase 7\nPrivacy + No-Internet\n~half day"]
```
