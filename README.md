# Clipvaz

**Fast, local-first clipboard manager for Windows 11 — simple on the surface, packed with smart previews, mini tools, offline translation, converters, and lightweight media editing.**

[![Platform](https://img.shields.io/badge/platform-Windows%2011%20x64-0078D4?style=flat-square)](#requirements)
[![Rust](https://img.shields.io/badge/rust-2024%20edition-orange?style=flat-square)](#developer-quick-start)
[![Version](https://img.shields.io/badge/version-0.1.0--rc-10B981?style=flat-square)](#status--roadmap)
[![Telemetry](https://img.shields.io/badge/telemetry-none-success?style=flat-square)](#security--privacy)
[![License](https://img.shields.io/badge/license-AGPL%20v3-blue?style=flat-square)](LICENSE)

![Clipvaz — Local-first clipboard manager for Windows 11](.github/assets/social-preview.png)

Pure Rust + native Win32 Fluent 2 smoked-Acrylic UI — **zero WebView2, zero Electron, zero cloud accounts, zero telemetry.**

- **Tiny footprint:** `clipvaz-daemon.exe` **6.20 MB**, `clipvaz-ui.exe` **4.54 MB**, portable ZIP **4.90 MB** (`clipvaz-ml` spawns only on demand and drops back to 0 MB idle).
- **Instant search:** SQLite `WAL` + `FTS5` trigram + fuzzy matching, `@app:`, `@today`, `#img`, `#fav`, negation filters, and image OCR search.
- **Smart & quiet by default:** Shows contextual actions only when relevant — simple list first, full power one click (`Space` / `Ctrl+\`) away.
- **Privacy-first:** Capture starts **Disabled** until you opt in. 16 password managers/authenticators excluded by default; sensitive items stay RAM-only and off disk.

---

## Feature Powerhouse (at a Glance)

### 1. Smart Context & Rich Preview Panel (`Space` / `Ctrl+\`)
Zero-flash dual-pane inspector with native **`RichEdit`** inline editing and contextual cards that adapt to what you copied:

| Content Type | What Clipvaz Renders & Unlocks |
|---|---|
| **Rich Markdown & Docs** | Rendered Markdown blocks, plain/WhatsApp export, HTML/Rich Text cleanup, Jupyter `.ipynb` cells |
| **Code & Diff** | Syntax highlighting, inline diff viewer + clean new-code extractor, stack trace path chips, Git HTTPS ↔ SSH |
| **Audio, Video & Animated** | On-demand inline **Audio & Video player** (play/pause, scrub, zero idle cost), animated **GIF/WebP** playback *(blocked on sensitive/UNC paths)* |
| **Images, SVG & CSS** | Zoomable preview, dominant color palette, inline **SVG** render/optimize/Data URI, CSS visual & gradient cards |
| **Color** | `HEX` / `RGB` / `HSL` / `OKLCH` / nearest Tailwind class, editable harmonies, shades, and WCAG contrast |
| **Tables & Databases** | Interactive **CSV/TSV/Markdown/JSON** mini-grid (sort numbers, sort by column, pivot), **SQLite** schema + top rows preview |
| **Web, API & Dev Data** | **URL** query param toggle & tracker cleaner, **YouTube** thumbnail/link tools, **Maps** `@lat,lng` extractor, **JWT** decoder & expiry, **Cron** humanizer, **DSN** inspector (password redacted), **Regex** live tester |
| **3D & Fonts** | Lightweight metadata preview for **3D meshes** (`.stl`, `.obj`, `.glb`) and **Fonts** (`.ttf`, `.otf`) |
| **Long Text** | **Smart Grab Chips** (URLs, emails, phones, units, currencies, up to 64 KB; disabled on sensitive items) |

### 2. Mini Tools & Instant Command Bar (`/` or `=`)
Run utilities right from the search box without leaving your keyboard:

- **Screen & Capture:** `/pick` *(eyedropper w/ zoom loupe → HEX, OKLCH, Tailwind)*, `/snip` *(region screenshot → clipboard)*, `/ocr` *(snip-to-text OCR)*, `/note` *(quick scratchpad)*, `/receive` *(phone → PC QR transfer)*
- **Instant Math & Eval (`=`):** `= 36.5 c`, `= 175 cm`, `= 2^10`, `= 24px`, live unit/currency/tax math → `Enter` to paste
- **Generators:** `/uuid` (`v4`), `/uuid7`, `/ulid`, `/nanoid`, `/pass 20` *(RAM-only secret)*, `/lorem 3p`, `/dummy json`
- **Dev & Text Utilities:** `/chmod 755`, `/ip` *(CIDR subnet)*, `/http` *(status lookup)*, `/epoch`, `/slug`, `/unicode`, `/b64` *(encode/`-d`)*, `/url` *(encode/`-d`)*, `/srt` *(strip timestamps)*
- **One-Click Cleaners & Codegen:**
  - Markdown → **WhatsApp** or Plain Text, **PII & Secret Anonymizer** (`[EMAIL_1]`, `[PHONE_1]`, `[REDACTED_KEY]`)
  - Terminal **ANSI escape**, line-number & diff-marker stripper, curly-quote → ASCII fixer, email extractor (`,` ↔ `;`), number chunking
  - **JSON →** TypeScript interface, Rust `serde` struct, Go struct, Python dataclass, JSON Schema
  - **cURL →** `fetch` / `axios` / `reqwest` / `requests`, SQL formatter & data-to-`INSERT`, multi-hash (`SHA-256` / `MD5` / `BLAKE3`)

### 3. Mini Image & Screenshot Edit
Fast, canvas-free edits directly inside the popup — no heavy editor required:

- **In-screen capture:** Region screenshot (`/snip`), snip-to-text (`/ocr`), zoom-loupe eyedropper (`/pick`)
- **Quick edits:** **Auto-Trim** solid/transparent margins, **Pixelate / Redact** sensitive regions, **Stitch** 2+ images vertically or horizontally
- **Resize & optimize:** 1-click presets (`50%`, `1080px`, custom max dimension), lossless **WebP** compression, **PNG / JPG / WebP / ICO** export, **Combine → PDF**
- **Smart extras:** Dominant color palette extraction, multi-link **QR code** grid generator, bounded **QR decoder**, and opt-in **OCR** indexed into FTS5

### 4. Smart Unit, Number & Finance Conversion
Pure-Rust canonical base-unit engine with anti-miss parsing and protected-zone masking (skips URLs, hex literals, versions, SKUs, and sensitive items):

- **Units:** Temperature (`°C`/`°F`/`K`), Length & 2D/3D (`mm`/`cm`/`m`/`km`/`in`/`ft`/`yd`/`mi`, `A4`/`FHD`/`4K`), Mass (`mg`/`g`/`ons` 100 g/`kg`/`kuintal`/`ton`/`oz`/`lb`/`st`), Area, Volume (`ml`/`cc`/`L`/`m³`/`tsp`/`tbsp`/`cup`/`fl oz`/`gal`), Speed, Angle, Energy/Power, Pressure, GPS (`Decimal` ↔ `DMS`)
- **CSS & Tech:** `px` ↔ `pt` ↔ `em` ↔ `rem` ↔ `vw`/`vh` (editable root/DPI), Storage (`KB`/`MB`/`GB` vs `KiB`/`MiB`/`GiB`), Bandwidth (`Mbps` vs `MB/s`, case-sensitive), Duration & FPS
- **Numbers & Finance:** Dec ↔ `%` ↔ Fraction ↔ `bps`, Hex/Bin/Oct/Roman, exponents & roots, US/ID locale separators, tax/discount/scale helpers (`rb`, `jt`, `lusin`, `kodi`, `gross`, `rim`), and cached currency conversion
- **Batch Convert:** One-click **`Convert All Units in Text`** (Imperial ↔ Metric) with safe UTF-8 reverse-span replacement

### 5. Compress & 3-Tier File Converter
Call-by-need conversion with clipboard-first output (`CF_HDROP`), cancelable progress, automatic `.part` cleanup, and **OneDrive Cloud-Only / UNC** safety guards:

| Category | Built-In Actions |
|---|---|
| **PDF** *(Pure Rust)* | **Compress** (*Balanced* / *WA Small*), Keep / Delete Pages, **Merge**, Rotate 90° CW/CCW, Strip Metadata, Extract Text |
| **Audio** | **WAV** Trim & Split (`MM:SS` / `HH:MM:SS.ms`), **→ MP3 / M4A**, Strip ID3 *(via optional `ffmpeg` where needed)* |
| **Video** *(Lazy `ffmpeg`)* | Auto-hidden unless `ffmpeg` is on `PATH`: **Remux → MP4**, Mute Audio, **720p Web**, Extract Audio, **→ GIF** *(≤ 15 s)* |
| **Docs, Data & Subtitles** | **CSV ↔ TSV → JSON / Markdown**, **JSON ↔ YAML ↔ TOML**, **`.env` → `.env.example`**, **SRT ↔ VTT**, Strip Timestamps |
| **SVG & Archive** | Optimize SVG, SVG → CSS Data URI, **Create ZIP**, inspect ZIP contents |

### 6. Translate (Offline & AI — Opt-In)
- **11 curated languages:** English, Indonesian, Japanese, Chinese (Simplified), Korean, Spanish, French, German, Arabic, Javanese, Sundanese — with **smart auto-flip** direction detection.
- **3 engine presets:**
  - **Offline Fast** — Opus-MT INT8 (`~100 MB`/pair, 100% local)
  - **Offline High Quality** — NLLB-200 distilled INT8 (`~900 MB`, 100% local)
  - **AI Connector** — OpenAI-compatible endpoint or local Ollama/LM Studio (`0 MB` download)
- **Zero idle cost:** `clipvaz-ml.exe` runs at below-normal priority, chunks up to **256 KB**, caches repeat results in bounded RAM LRU (`< 1 ms`), and shuts down automatically after **20 s** idle. Sensitive clips are strictly blocked.

### 7. Daily Workflows
- **Sessions & Resume:** Save named clip snapshots (`AUTOINCREMENT` IDs) and resume your last-viewed clip across restarts.
- **Form-Fill Paste Queue:** Queue up to 20 items (`Q` / `Ctrl+Enter`) with explicit amber confirmation (`Y` Mark Pasted / `K` Skip) when paste acceptance is unclear.
- **Local Templates:** `{{date}}`, `{{time}}`, `{{clip}}`, `{{var}}`, defaults, choices, per-app scoping, and ad-hoc inline placeholder filling.
- **Workspaces & Clean Mode:** Up to 5 profiles in one SQLite DB (invisible when only 1 exists) plus share-screen **Clean Mode** to hide history & sensitive clips without deleting anything.
- **Safe Paste & Drag-Out:** Terminal 1-line confirmation, elevated (UIPI) detection, copy-only OLE drag-out (`15 min` TTL), Always-on-Top **Mini Mode** (`M`), Privacy Blur (`B`), and ephemeral local **LAN QR Share** (`180 s` token).

---

## Keyboard Shortcuts

| Shortcut | Action |
|---|---|
| `Ctrl+Shift+V` *(configurable)* | Open / close Clipvaz popup |
| `Enter` / Click | Paste selected clip |
| `Shift+Enter` | Safe 1-Line paste (terminals) / Plain Text paste |
| `Space` / `Ctrl+\` | Toggle Smart Preview / persistent Dual-Pane Preview |
| `/` or `=` or type directly | Command Bar, Instant Math/Unit Eval, or Search (`@app:`, `@today`, `#img`, `#fav`) |
| `?` | Open search & command guide |
| `P` | Pin / unpin (Favorite) |
| `Q` / `Ctrl+Enter` | Add to Paste Queue / Paste next (`Y` confirm, `K` skip when unclear) |
| `M` | Toggle Always-on-Top Mini Mode |
| `B` | Toggle Privacy Blur |
| `Esc` | Dismiss overlay → close sub-view → clear filter → hide popup |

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

| Crate | Responsibility |
|---|---|
| `apps/clipvaz-daemon` | Clipboard listener, privacy policy, storage writer, file converter, and IPC server |
| `apps/clipvaz-ui` | Native Win32 Acrylic popup, Smart Preview inspector, media player, screen tools, Settings, legal reader |
| `apps/clipvaz-ml` | Optional zero-idle worker for local OCR / translation model packs |
| `crates/clipvaz-core` | Pure domain rules (no Win32, UI, SQLite, or networking deps) |
| `crates/clipvaz-protocol` | Versioned IPC DTOs, framing, and wire limits |

---

## Requirements

- **OS:** Windows 11 x64 (`PerMonitorV2` DPI aware)
- **Disk:** ~15 MB for binaries (plus local history & optional model packs under `%LOCALAPPDATA%\Clipvaz\`)
- **Optional:** `ffmpeg.exe` on `PATH` to unlock Tier 3 video/audio conversions
- **Build tools (developers only):** Rust `1.100+` (edition 2024), PowerShell 7+ (`pwsh`)

---

## User Quick Start (Windows 11 x64)

1. Download **`clipvaz-0.1.0-windows-x64.msi`** (per-user, no admin required) or **`clipvaz-0.1.0-windows-x64-portable.zip`**, plus **`SHA256SUMS.txt`**, from [GitHub Releases](https://github.com/clipvaz/clipvaz-win/releases).
2. Verify checksum:
   ```powershell
   Get-FileHash -Algorithm SHA256 .\clipvaz-0.1.0-windows-x64.msi
   ```
3. Run the installer (or extract the ZIP and start `clipvaz-daemon.exe`, then `clipvaz-ui.exe`).
4. Clipboard capture starts **Disabled** — enable it when ready in the popup or **Settings**.
5. Build the MSI locally (requires WiX v5: `dotnet tool install --global wix --version 5.0.2`):
   ```powershell
   .\scripts\build-msi.ps1
   ```
6. Uninstall and restore Windows registry entries (`Run\Clipvaz` and opt-in `Win+V` override):
   ```powershell
   .\scripts\uninstall-restore.ps1                   # dry-run preview
   .\scripts\uninstall-restore.ps1 -Apply            # restore registry (keeps data)
   .\scripts\uninstall-restore.ps1 -Apply -RemoveData # also delete local history & settings
   ```

---

## Developer Quick Start

Use `scripts/dev.ps1` so running executables are shadow-copied into `target/dev-run/` and never lock `target/debug/`:

```powershell
.\scripts\dev.ps1 -Watch                                       # hot-swap on file changes
.\scripts\dev.ps1 -Watch -Instance dev -DbPath .\target\dev-run\dev.db  # isolated DB
.\scripts\dev.ps1 -Release -Watch                              # test release build
```

Build, package, and run quality gates:

```powershell
cargo build --release --locked -p clipvaz-daemon -p clipvaz-ui
.\scripts\package-portable.ps1
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

---

## Security & Privacy

- **Zero telemetry / zero cloud accounts** — read the full English **Privacy Policy** and **Terms & Conditions** inside the app under **Settings → Legal & About**.
- **Vulnerability reporting & known limitations:** see [SECURITY.md](SECURITY.md).
- Honest disclosures:
  - `PRAGMA secure_delete = ON` overwrites freed SQLite pages but cannot guarantee physical erasure on SSDs/flash or external backups.
  - Media blobs are encrypted at rest (`AES-256-GCM` + `DPAPI`); SQLite text/metadata relies on Windows user-account ACLs.
  - LAN QR Share uses ephemeral plain local `http://` with a 128-bit token (`180 s` TTL) — avoid untrusted public Wi-Fi.
  - Release Candidate MSI and portable ZIP builds are currently **unsigned**.

---

## Status & Roadmap

- **Current release:** `v0.1.0` Release Candidate — live on [GitHub Releases](https://github.com/clipvaz/clipvaz-win/releases/tag/v0.1.0) with unsigned **WiX v5 MSI**, **Portable ZIP**, and `SHA256SUMS.txt`.
- **Completed:** Core clipboard vertical slice, Windows reliability & UX (multi-DPI, OLE drag-out, sessions, form-fill queue, `schema v12`), Smart & Media (PDF/audio/video/doc converters, inline media player, mini image edit, OCR FTS5 search), Offline Translation framework (`clipvaz-ml`), Workspaces & Clean Mode, Local Security/Templates/i18n, and automated CI + Release workflows.
- **Pending for General Availability:** Authenticode code signing, clean-VM install/upgrade/uninstall matrix, and interactive Narrator/usability walkthroughs.

---

## License

Licensed under the **GNU Affero General Public License v3.0 (`AGPL-3.0-only`)** — see [LICENSE](LICENSE) for the full text.
