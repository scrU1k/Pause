# Terms of Service — Pause (Windows Session Snapshot)

**Effective Date:** December 4, 2026  
**Project:** Pause — Windows Session Snapshot  
**Copyright Holder:** U1krSh `<dev@scrU1k.com>`  
**License:** GNU General Public License v3.0 only (`GPL-3.0-only`)

---

## 1. Acceptance & Open-Source License Grant

Pause is free, open-source software licensed strictly under the **GNU General Public License, version 3 only (`GPL-3.0-only`)**. By downloading, compiling, running, modifying, or redistributing Pause, you agree to the terms of [LICENSE](LICENSE) and these Terms of Service.

- Where any conflict exists between this summary and the GNU GPLv3 text in [LICENSE](LICENSE), **the GNU General Public License v3.0 governs**.
- Third-party libraries and bundled font assets retain their own compatible open-source licenses as documented in [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md) and [assets/fonts/OFL.txt](assets/fonts/OFL.txt).

---

## 2. Intended Use & Local Responsibility

Pause is a personal productivity tool designed to snapshot and restore desktop application windows, layouts, virtual desktop placements, and browser tab sessions locally on Windows.

You are solely responsible for:
- **Protecting local snapshot files:** Although Pause redacts common secret parameters and CLI flags when `redact_secrets` is enabled, local JSON snapshots may still contain sensitive window titles, local file paths, or URLs. Treat `%APPDATA%\Pause\sessions\` with the same care as your local browser profile or document history.
- **Saving unsaved work:** Pause restores launched applications, window geometry, and supported file/URI targets from disk — **it does not save or back up unsaved in-memory document edits** (e.g., unsaved text buffers, CAD edits, Photoshop layers, or active form inputs) inside running programs. Always save important work before shutting down or restarting.
- **Browser & elevated-app behavior:** Restoring sessions triggers real local process launches via Windows APIs. Ensure restored applications or URLs come from snapshots you trust on your own system.

---

## 3. Known Limitations & Possible Failure Modes

Because Pause operates within standard Windows user-mode security boundaries and third-party application APIs, certain failures or partial restorations are expected by architecture:

1. **No Elevation / UIPI Bypass:** Running as a standard user (`asInvoker`), Pause cannot always inspect command lines or reposition windows owned by elevated (*Run as Administrator*) processes due to Windows User Interface Privilege Isolation (UIPI).
2. **Non-CDP Browser Fallback Timing:** When browsers run without `--remote-debugging-port`, Pause relies on read-only local session files flushed periodically by the browser (including standard and MSIX/Store Firefox profile paths). Un-flushed tabs or disabled startup session persistence may result in empty or delayed tab lists.
3. **Chromium Split Tabs & Tab Groups:** Re-launching windows via `--new-window` restores window boundaries and tab order accurately, but internal browser split-tab panes, tab groups, and live YouTube timestamps without CDP cannot be reproduced via CLI flags.
4. **Windows Shutdown Timing (`WM_QUERYENDSESSION`):** Windows grants applications a strictly limited time window during shutdown/restart; forced or abrupt power loss can interrupt capture, in which case only your most recent dirty-checked auto-checkpoint is preserved.
5. **Virtual Desktops & UWP/Complex Apps:** Windows' public COM `IVirtualDesktopManager` only moves windows onto **existing** virtual desktops and cannot recreate virtual desktops deleted after a snapshot (windows from deleted desktops stay on the active desktop). Heavily asynchronous apps, splash-screen launchers, or multi-instance UWP wrappers may finish opening after Pause's placement window timeout.

---

## 4. Disclaimer of Warranty (`AS IS`)

IN ACCORDANCE WITH SECTIONS 15 AND 16 OF THE GNU GENERAL PUBLIC LICENSE VERSION 3:

PAUSE IS PROVIDED **"AS IS"**, WITHOUT WARRANTY OF ANY KIND, EITHER EXPRESSED OR IMPLIED, INCLUDING, BUT NOT LIMITED TO, THE IMPLIED WARRANTIES OF MERCHANTABILITY, FITNESS FOR A PARTICULAR PURPOSE, DATA RECOVERY GUARANTEE, OR NON-INFRINGEMENT. THE ENTIRE RISK AS TO THE QUALITY, ACCURACY, AND PERFORMANCE OF PAUSE RESTORES IS WITH YOU.

---

## 5. Limitation of Liability

TO THE MAXIMUM EXTENT PERMITTED BY APPLICABLE LAW, IN NO EVENT UNLESS REQUIRED BY APPLICABLE LAW OR AGREED TO IN WRITING WILL THE COPYRIGHT HOLDER (`U1krSh <dev@scrU1k.com>`) OR ANY CONTRIBUTOR BE LIABLE FOR ANY DAMAGES — INCLUDING ANY GENERAL, SPECIAL, INCIDENTAL, CONSEQUENTIAL, OR PUNITIVE DAMAGES ARISING OUT OF THE USE OR INABILITY TO USE PAUSE (INCLUDING BUT NOT LIMITED TO LOSS OF DATA, MISSED SHUTDOWN SNAPSHOTS, UNSAVED APPLICATION STATE, OR DATA RENDERED INACCURATE), EVEN IF ADVISED OF THE POSSIBILITY OF SUCH DAMAGES.

---

## 6. No Third-Party Affiliation

Windows, Microsoft Edge, Google Chrome, Brave, Mozilla Firefox, and VS Code are trademarks of their respective owners. Pause is an independent open-source utility and is not affiliated with, endorsed by, or sponsored by any of those vendors.
