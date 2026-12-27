# Clipvaz

**Fast, local-first clipboard manager for Windows 11 — built in Rust with a native Win32 Fluent 2 Acrylic UI.**

[![Platform](https://img.shields.io/badge/platform-Windows%2011%20x64-0078D4?style=flat-square)](#requirements)
[![Rust](https://img.shields.io/badge/rust-2024%20edition-orange?style=flat-square)](#developer-quick-start)
[![Version](https://img.shields.io/badge/version-0.1.0--rc-10B981?style=flat-square)](#status--roadmap)
[![Telemetry](https://img.shields.io/badge/telemetry-none-success?style=flat-square)](#security--privacy)
[![License](https://img.shields.io/badge/license-AGPL%20v3-blue?style=flat-square)](LICENSE)

![Clipvaz — Local-first clipboard manager for Windows 11](.github/assets/social-preview.png)

Clipvaz captures your clipboard locally, indexes it for instant search, enriches clips with smart previews and 1-click conversions, and keeps sensitive data out of disk history—without WebView2, Electron, or cloud accounts.

---

## Highlights

- **Native & lightweight:** Pure Rust + Win32 Hybrid Native Fluent 2 smoked-Acrylic popup (`clipvaz-daemon.exe` **6.20 MB**, `clipvaz-ui.exe` **4.54 MB**, portable ZIP **4.90 MB**).
- **Local-first & private:** Capture starts **Disabled** until you opt in. Zero telemetry, zero analytics, zero ads, and 16 password managers/authenticators excluded by default.
- **Instant search:** SQLite `WAL` + `FTS5` trigram search with fuzzy matching, `@app:` / `@today` / `#img` / `#fav` / negation filters, and short-query fallback.
- **Smart previews & converters:** Live color swatches & harmonies, URL tracker cleaning, TSV/CSV/JSON/SQL/Markdown table tools, unit/math/tax/currency conversions, and PDF/image/audio utilities—all computed locally on demand.
- **Built for real workflows:** Clipboard Sessions, Form-Fill Paste Queue (with explicit `Mark Pasted` / `Skip` confirmation for unclear outcomes), Local Templates with interactive placeholders, Workspaces & Clean Mode, and safe terminal 1-line paste.

---

## Features

### Core Clipboard & Presentation
- Fluent 2 dark smoked-Acrylic popup with zero-flash `DWMWA_CLOAK` reveal, DWM accent color sync, and solid high-contrast fallback.
- **Always-on-Top Mini Mode** (`M`), **Dual-Pane Preview** (`Ctrl+\`), and native **`RichEdit`** syntax-highlighted inline editing.
- **Smart Paste Safety:** Detects target window changes, elevated (UIPI) targets, and terminals (`wt.exe`, `pwsh.exe`, `powershell.exe`, `cmd.exe`) with 1-line safe paste confirmation.
- **Copy-only OLE drag-out** (`CF_UNICODETEXT` / `CF_HDROP`) staged in `%LOCALAPPDATA%\Clipvaz\tmp_drop\` with 15-minute TTL and shutdown cleanup.

### Smart Context, Converters & File Toolkit
- **Smart Grab Chips:** Extracts URLs, emails, phone numbers, currency values, and custom regex patterns from long text (bounded to the first 64 KB; disabled on sensitive items).
- **Preview Smart Cards:** Color (`HEX`/`RGB`/`HSL`/`OKLCH`/Tailwind + harmonies + WCAG contrast), URL query breakdown & tracker removal, JWT expiry & payload, JSON prettify/minify/types, cURL snippets, cron humanizer, DSN inspector, inline SVG preview, and tabular mini-grid.
- **Unit, Math & Finance Engine:** Temperature, length, mass (`ons` vs `oz`), area/volume, CSS (`px`/`rem`/`pt`/DPI), storage vs bandwidth, duration, speed, pressure, GPS, tax/discount helpers, US/ID separator swap, and cached exchange rates.
- **Lean 3-Tier File Converter:** PDF compress/merge/split/rotate/strip-metadata/extract-text (`lopdf`), raster & WebP/ICO conversion (`image-webp`), SRT/VTT/config conversions, ZIP inspection/creation, and optional lazy `ffmpeg` video presets.
- **OCR & QR:** Multi-link QR grid generation, bounded QR decoding (`rqrr`), and opt-in OCR with **FTS5 image-text search** (sensitive & deleted clips strictly rejected).

### Organization & Optional Add-ons
- **Sessions & Resume:** Save named clip snapshots (`AUTOINCREMENT` IDs), browse independently of active history, and resume your last-viewed clip across restarts.
- **Form-Fill Paste Queue:** Ordered queue (max 20) with `version` guard and explicit amber resolution strip (`Mark Pasted (Y)` / `Skip (K)` / `Copy` / `Clear`) when paste acceptance is unclear.
- **Local Templates:** `{{date}}`, `{{time}}`, `{{clip}}`, `{{var}}`, defaults, choices, per-app scoping, and strict bounded placeholder evaluation.
- **Workspaces & Clean Mode:** Up to 5 lightweight profiles in a single database (invisible when only 1 exists) plus share-screen Clean Mode.
- **Optional On-Demand Integrations:** AI assistant (disabled by default; sensitive clips blocked), LAN QR Share (ephemeral 180 s token), and optional zero-idle `clipvaz-ml` worker for Accurate OCR / Offline Translation packs.

---

## Architecture

```mermaid
flowchart LR
    UI["clipvaz-ui.exe\n(Win32 Hybrid Native Fluent 2)"]
    PIPE["Local Named Pipe\n(Current-User SDDL, Versioned Postcard IPC)"]
    DAEMON["clipvaz-daemon.exe\n(Capture, Policy, Workers, Composition Root)"]
    DB["SQLite WAL + FULL\n(FTS5 Trigram, secure_delete=ON)"]
    MEDIA["Encrypted Media Blobs\n(BCrypt AES-256-GCM + DPAPI)"]
    ML["clipvaz-ml.exe (Optional)\n(Zero-Idle On-Demand Worker)"]

    UI <--> PIPE <--> DAEMON
    DAEMON --> DB
    DAEMON --> MEDIA
    DAEMON -. on demand .-> ML
```

Workspace crates:
- `apps/clipvaz-daemon` — Background clipboard listener, privacy policy, storage writer, and IPC server.
- `apps/clipvaz-ui` — Native Win32 Acrylic popup, Smart Preview inspector, Settings, and in-app legal reader.
- `apps/clipvaz-ml` — Optional on-demand worker binary for local OCR / translation add-on packs.
- `crates/clipvaz-core` — Pure domain rules (no Win32, UI, SQLite, or networking dependencies).
- `crates/clipvaz-protocol` — Versioned IPC DTOs, framing, and wire limits.

---

## Requirements

- **OS:** Windows 11 x64 (`PerMonitorV2` DPI aware)
- **Disk:** ~15 MB for portable binaries (plus local history & optional model packs under `%LOCALAPPDATA%\Clipvaz\`)
- **Build tools (developers only):** Rust `1.100+` (edition 2024), PowerShell 7+ (`pwsh`)

---

## User Quick Start (Windows 11 x64)

1. Download either the **MSI installer** (`clipvaz-0.1.0-windows-x64.msi`, per-user — no admin required) or the **Portable ZIP** (`clipvaz-0.1.0-windows-x64-portable.zip`), plus `SHA256SUMS.txt` from GitHub Releases.
2. Verify the checksum:
   ```powershell
   Get-FileHash -Algorithm SHA256 .\clipvaz-0.1.0-windows-x64.msi
   ```
3. Run the installer (or extract the ZIP and start `clipvaz-daemon.exe`, then `clipvaz-ui.exe`).
4. Clipboard capture starts **Disabled** — enable it explicitly when ready from the popup or **Settings**.
5. To build the MSI installer locally (requires WiX Toolset v5: `dotnet tool install --global wix --version 5.0.2`):
   ```powershell
   .\scripts\build-msi.ps1
   ```
6. To uninstall and restore Windows registry entries (`Run\Clipvaz` and opt-in `Win+V` override):
   ```powershell
   # Preview changes first (dry-run)
   .\scripts\uninstall-restore.ps1

   # Apply registry restore (keeps your history in %LOCALAPPDATA%\Clipvaz\)
   .\scripts\uninstall-restore.ps1 -Apply

   # Also delete local history & settings
   .\scripts\uninstall-restore.ps1 -Apply -RemoveData
   ```

---

## Keyboard Shortcuts

| Shortcut | Action |
|---|---|
| `Ctrl+Shift+V` *(configurable)* | Open / close Clipvaz popup |
| `Enter` / Click | Paste selected clip |
| `Shift+Enter` | Safe 1-Line paste (in terminals) / Plain Text paste |
| `Space` | Toggle Smart Preview Panel |
| `Ctrl+\` | Toggle persistent Dual-Pane Preview |
| `/` or type directly | Search history, `@app:`, `@today`, `#img`, `#fav` |
| `?` | Open search & command guide |
| `P` | Pin / unpin (Favorite) |
| `Q` / `Ctrl+Enter` | Add to Paste Queue / Paste next queued item (`Y` confirm, `K` skip when unclear) |
| `M` | Toggle Always-on-Top Mini Mode |
| `B` | Toggle Privacy Blur |
| `Esc` | Dismiss overlay → close sub-view → clear filter → hide popup |

---

## Developer Quick Start

Use `scripts/dev.ps1` so running `.exe` files are shadow-copied into `target/dev-run/` and never lock `target/debug/` during rebuilds:

```powershell
# Auto-rebuild and hot-swap on file changes
.\scripts\dev.ps1 -Watch

# Isolate dev testing from your live clipboard database
.\scripts\dev.ps1 -Watch -Instance dev -DbPath .\target\dev-run\dev.db

# Test release build with auto-reload
.\scripts\dev.ps1 -Release -Watch
```

### Build, Package & Verify

```powershell
# Locked release build (x64)
cargo build --release --locked -p clipvaz-daemon -p clipvaz-ui

# Build portable ZIP + SHA256SUMS.txt into dist/
.\scripts\package-portable.ps1

# Quality gates
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

---

## Security & Privacy

- **Zero telemetry / zero cloud accounts** — read the full English **Privacy Policy** and **Terms & Conditions** inside the app under **Settings → Legal & About**.
- **Vulnerability reporting & known limitations:** see [SECURITY.md](SECURITY.md).
- Key honest disclosures:
  - `PRAGMA secure_delete = ON` overwrites freed SQLite pages but does not guarantee physical erasure on SSDs/flash or external backups.
  - Media blobs are encrypted at rest (`AES-256-GCM` + `DPAPI`); SQLite text/metadata relies on Windows user-account ACLs.
  - LAN QR Share uses ephemeral plain local `http://` with a 128-bit token (`180 s` TTL) — avoid untrusted public Wi-Fi.
  - Portable Release Candidate builds are currently **unsigned**.

---

## Status & Roadmap

- **Current release:** `v0.1.0` Release Candidate (unsigned portable ZIP, Windows 11 x64).
- **Completed milestones:** Core vertical slice, Windows reliability & UX (multi-DPI, OLE drag-out, sessions, form-fill queue, `schema v12`), Smart & Media (PDF/image converters, OCR FTS5 search, structured extraction), Local Security/Templates/i18n (`AC-23.9` reclassification, `F01–F14` placeholder suite), and locked release build.
- **Pending for General Availability:** WiX MSI installer, Authenticode code signing, clean-VM install/upgrade/uninstall matrix, and interactive Narrator/usability walkthroughs.

---

## License

Licensed under the **GNU Affero General Public License v3.0 (`AGPL-3.0-only`)** — see [LICENSE](LICENSE) for the full text.
