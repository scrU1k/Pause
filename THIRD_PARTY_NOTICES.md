# Third-Party Notices — Pause

Pause itself is licensed under **GNU General Public License v3.0 only (`GPL-3.0-only`)** (`Copyright (C) 2026 U1krSh <dev@scrU1k.com>`).  
Pause bundles the following open-source font assets and Rust crate dependencies under their respective licenses:

---

## Bundled Fonts

- **Fredoka** (`assets/fonts/Fredoka-Regular.ttf`, `assets/fonts/Fredoka-Medium.ttf`)
  - Copyright 2016 The Fredoka Project Authors (`https://github.com/hafontia/Fredoka-One`)
  - License: **SIL Open Font License, Version 1.1 (`OFL-1.1`)**
  - Full font license text: [assets/fonts/OFL.txt](assets/fonts/OFL.txt)

---

## Rust Crate Dependencies

Pause compiles statically against crates from crates.io under permissive / weak-copyleft GPLv3-compatible licenses (verified against target `x86_64-pc-windows-msvc`):

- `MIT OR Apache-2.0` / `MIT` / `Apache-2.0` (`windows`, `serde`, `serde_json`, `tokio`, `tokio-tungstenite`, `futures-util`, `anyhow`, `dirs`, `tray-icon`, `chrono`, `tracing`, `tracing-subscriber`, `tracing-appender`, `toml`, `eframe`, `egui`, `winres`, etc.)
- `Zlib` (`foldhash`, `zlib-rs`)
- `ISC` (`libloading`)
- `MPL-2.0` (`option-ext`)
- `Apache-2.0 OR GPL-2.0-only` (`self_cell`, used under `Apache-2.0`)
