# Clipvaz

**A fast, private clipboard manager for Windows 11 — simple to use every day, with smart previews, quick tools, conversions, and offline translation built right in.**

[![Platform](https://img.shields.io/badge/platform-Windows%2011%20x64-0078D4?style=flat-square)](#download--install)
[![Website](https://img.shields.io/badge/website-clipvaz.github.io-10B981?style=flat-square)](https://clipvaz.github.io/clipvaz-win/)
[![Version](https://img.shields.io/badge/version-0.1.4-10B981?style=flat-square)](#status--roadmap)
[![Telemetry](https://img.shields.io/badge/telemetry-none-success?style=flat-square)](#privacy--security)
[![Rust](https://img.shields.io/badge/built%20with-Rust-orange?style=flat-square)](#for-developers)
[![License](https://img.shields.io/badge/license-AGPL%20v3-blue?style=flat-square)](LICENSE)

![Clipvaz — Local-first clipboard manager for Windows 11](.github/assets/social-preview.png)

Clipvaz keeps your clipboard history safely on your PC. It opens instantly with a native Windows 11 look, adapts to whatever you copied, and stays quiet when you just want to paste.

> Looking for every single capability? Browse the full categorized list of **[146 verified features](FEATURES.md)**.

---

## Why Clipvaz

- **Light & fast:** Native Windows app (~11 MB total for both executables). No Electron, no WebView2, no browser engine running in the background.
- **Private by default:** History recording starts **off** until you turn it on. No accounts, no ads, no analytics, and 16 password managers/authenticators are skipped automatically.
- **Simple first, powerful when needed:** A clean list for quick pasting, plus a smart preview panel (`Space` or `Ctrl+\`) packed with helpful tools tailored to what you copied.
- **Zero idle bloat:** Optional heavy features like offline translation, accurate OCR, and video conversion only run when you click them — then free their memory right away.

---

## What You Can Do

### 1. Find & Paste Anything Instantly
- Search across text, code, links, files, and even **text inside screenshots** (OCR).
- Filter quickly by app (`@app:`), date (`@today`, `@7d`), or type (`#img`, `#file`, `#url`, `#code`, `#fav`). Exclude words with `-`.
- Hit `Enter` to paste, `Shift+Enter` for safe one-line terminal pasting, or `Space` to preview before pasting.
- Pin favorites (`P`), add custom titles to important clips, or float any clip as a sticky note on your screen.

### 2. Smart Preview & Rich Media Panel
Open the preview panel to inspect, edit, or act on what you copied — without switching apps:

- **Rich Markdown, Code & Notes:** Read formatted Markdown, edit text inline, run Find & Replace, view highlighted code/diffs/notebooks, or export Markdown straight to **WhatsApp** or plain text.
- **Audio, Video & Animations:** Play and scrub local audio/video clips and watch animated **GIF/WebP** files right inside the preview. *(Automatically disabled for sensitive items and network paths.)*
- **Images, SVG & Colors:** Zoom screenshots, extract dominant color palettes, preview sanitized SVGs, and inspect colors (`HEX`/`RGB`/`HSL`/`OKLCH`), Tailwind matches, harmonies, and WCAG contrast.
- **Tables & Files:** Browse CSV/TSV/Markdown/JSON tables (sort columns, transpose rows ↔ columns), peek into **SQLite** databases, **ZIP** archives, **Fonts** (`.ttf`/`.otf`), and **3D models** (`.stl`/`.obj`/`.glb`).
- **Links, Dev & Everyday Info:** See OpenGraph link cards with safety checks, strip tracking tags (`utm_*`), grab YouTube thumbnails or Google Maps coordinates, decode JWTs, read cron schedules, inspect DSNs (passwords hidden), test regexes, inspect Wi-Fi QR codes/vCards/calendar invites, and view countdowns with working days.

### 3. Mini Tools & Instant Commands
Type `/` or `=` directly in the search box to run built-in tools without opening another app:

- **Screen Tools:** `/pick` color eyedropper with zoom loupe, `/snip` region screenshot, `/ocr` snip-to-text, `/note` quick scratchpad, `/receive` phone-to-PC QR transfer.
- **Instant Math & Conversions (`=`):** Type `= 36.5 c`, `= 175 cm`, `= 2^10`, or `= 24px` and press `Enter` to paste the answer.
- **Generators & Dev Helpers:** `/uuid`, `/uuid7`, `/ulid`, `/nanoid`, `/pass 20` (RAM-only password), `/lorem`, `/dummy`, `/chmod`, `/ip`, `/http`, `/epoch`, `/slug`, `/unicode`, `/b64`, `/url`, `/srt`.
- **One-Click Cleaners & Codegen:** Anonymize emails/phones/keys before sharing, remove invisible characters, strip terminal colors/line numbers/curly quotes, convert Markdown ↔ WhatsApp, extract emails or WhatsApp links, generate **TypeScript / Rust / Go / Python / JSON Schema** from JSON, and turn `curl` commands into **fetch / axios / reqwest / requests**.

### 4. Mini Image & Screenshot Editing
Handle quick screenshot fixes right inside Clipvaz:

- **Capture:** Snip any screen region (`/snip`), extract text from screen (`/ocr`), or pick colors (`/pick`).
- **Edit:** **Auto-trim** blank margins, **pixelate/redact** sensitive areas, **stitch** 2+ screenshots vertically or horizontally, and resize (`50%`, `1080px`, custom).
- **Export:** Compress to lossless **WebP**, convert between `PNG`/`JPG`/`WebP`/`ICO`, turn images into **PDF** or Base64, generate **multi-link QR grids**, and decode QR codes.

### 5. Smart Unit, Number & Finance Conversions
- Converts **19 categories** — temperature, length, 2D/3D sizes (`A4`/`4K`), mass (`ons` vs `oz`), area, volume, CSS (`px`/`rem`/`pt`/DPI), storage vs bandwidth (`Mbps` ≠ `MB/s`), speed, duration/FPS, energy, power, pressure, angle, and GPS.
- Avoids false matches on URLs, hex codes, versions, and SKUs, and offers **Convert All Units in Text** (Imperial ↔ Metric) without breaking links or emoji.
- Handles tax (PPN), discounts, messy price-list totals, IDR *terbilang*, US ↔ ID number separators, local scales (`rb`, `jt`, `lusin`, `kodi`, `gross`, `rim`), and cached currency rates.

### 6. File Conversion, Compression & Offline Translation
- **PDF Toolkit:** Compress (*Balanced* / *WA Small*), keep or delete pages, merge, rotate 90°, strip metadata, and extract text.
- **Audio & Video:** Trim/split **WAV**, convert to **MP3/M4A**, and strip ID3 tags. If `ffmpeg` is installed on your PC, extra video presets appear automatically (**Remux to MP4**, Mute, **720p Web**, Extract Audio, and **GIF** for clips ≤ 15 s).
- **Docs, Data & Archives:** Convert `CSV ↔ TSV` → JSON / Markdown / Excel `;`-CSV, `JSON ↔ YAML ↔ TOML`, `.env` → `.env.example`, `SRT ↔ VTT`, optimize SVGs, and create/inspect **ZIP** files.
- **Offline & AI Translation *(Opt-In)*:** Translate between **11 languages** (English, Indonesian, Japanese, Chinese, Korean, Spanish, French, German, Arabic, Javanese, Sundanese) using local offline packs (**Opus-MT ~100 MB** or **NLLB-200 ~900 MB**) or your own AI/Ollama endpoint. Sensitive clips are never sent.

### 7. Organized Workflows
- **Sessions & Resume:** Save named groups of clips and resume where you left off after restarting.
- **Paste Queue:** Queue up to 20 items (`Q` / `Ctrl+Enter`) to fill forms step by step, with clear confirmation (`Y` Mark Pasted / `K` Skip) whenever Windows paste status is uncertain.
- **Templates & Fill-In Prompts:** Save reusable snippets with `{{date}}`, `{{time}}`, `{{clip}}`, `{{var}}`, `@` autocomplete, and per-app scoping — or fill placeholders on the fly inside Preview.
- **Workspaces & Clean Mode:** Keep up to 5 separate contexts (*Personal*, *Work*, *Client*) — hidden automatically if you only use one — plus **Clean Mode** to hide old history and secrets while sharing your screen.
- **Phone Transfer:** Share or receive text and files over local Wi-Fi using a temporary QR code (180 s, extendable).

---

## Download & Install

**Requirements:** Windows 11 x64 *(optional: `ffmpeg.exe` on `PATH` for extra video/audio presets)*.

1. Go to [GitHub Releases](https://github.com/clipvaz/clipvaz-win/releases) (or the [Clipvaz Landing Page](https://clipvaz.github.io/clipvaz-win/)) and download:
   - **`clipvaz-0.1.4-windows-x64.msi`** *(recommended — per-user installer, no admin needed)*, or
   - **`clipvaz-0.1.4-windows-x64-portable.zip`** *(extract and run)*
   - Plus **`SHA256SUMS.txt`** to verify your download.
2. Optional checksum verification in PowerShell:
   ```powershell
   Get-FileHash -Algorithm SHA256 .\clipvaz-0.1.4-windows-x64.msi
   ```
3. Run the installer (or extract the ZIP and open `clipvaz-daemon.exe`, then `clipvaz-ui.exe`).
4. Turn clipboard capture **On** inside Clipvaz or **Settings** when you are ready.

> **Uninstall & restore Windows shortcuts:**
> ```powershell
> .\scripts\uninstall-restore.ps1                    # preview changes safely (dry-run)
> .\scripts\uninstall-restore.ps1 -Apply             # remove startup & restore Win+V (keeps history)
> .\scripts\uninstall-restore.ps1 -Apply -RemoveData # also delete local history & settings
> ```

---

## Quick Keyboard Guide

| Shortcut | What It Does |
|---|---|
| `Ctrl+Shift+V` *(customizable)* | Open or hide Clipvaz |
| `Enter` / Click | Paste the selected clip |
| `Shift+Enter` | Paste safely on one line (terminals) or as plain text |
| `Space` / `Ctrl+\` | Toggle Preview Panel / pin Dual-Pane side by side |
| `/` or `=` or type | Run commands, math/unit conversions, or search |
| `?` | Open the search & command guide |
| `P` | Pin or unpin (Favorite) |
| `Q` / `Ctrl+Enter` | Add to Paste Queue / paste next (`Y` pasted, `K` skip when asked) |
| `M` | Toggle Always-on-Top Mini Mode |
| `B` | Blur clipboard history instantly |
| `Esc` | Close overlay → go back → clear search → hide popup |

---

## Privacy & Security

- **Local-first & zero telemetry:** Your history never leaves your PC unless you explicitly use an opt-in feature (link preview, QR Wi-Fi transfer, or your own AI endpoint).
- **Screen-share safe:** Blur manually (`B`), auto-blur during active meeting apps, hide the popup from screen capture, or switch on **Clean Mode**.
- **Built-in legal docs:** Read the full English **Privacy Policy** and **Terms & Conditions** inside the app under **Settings → Legal & About**.
- **Honest limitations** (details in [SECURITY.md](SECURITY.md)):
  - Freed SQLite pages are overwritten (`secure_delete = ON`), though SSD wear-leveling and external backups cannot guarantee physical erasure.
  - Media files are encrypted at rest (`AES-256-GCM` + Windows `DPAPI`); text metadata relies on your Windows user-account permissions.
  - Local Wi-Fi QR transfer uses temporary plain `http://` with a random 128-bit token (`180 s` TTL) — avoid untrusted public Wi-Fi.
  - Current `v0.1.4` binaries are **unsigned**.

---

## Status & Roadmap

- **Current release:** `v0.1.4` — live on [GitHub Releases](https://github.com/clipvaz/clipvaz-win/releases/tag/v0.1.4) with unsigned **WiX v5 MSI**, **Portable ZIP**, and `SHA256SUMS.txt`. See [CHANGELOG.md](CHANGELOG.md) for release history.
- **Done:** Core clipboard engine, Fluent 2 Win32 UI, reliability & multi-DPI, sessions & form-fill queue, smart previews & inline media player, mini image editing, 19-category unit engine, file converters, offline translation framework, workspaces & clean mode, local privacy/templates/legal docs, and automated CI + Release workflows.
- **Next for General Availability:** Authenticode code signing, clean-VM install/upgrade/uninstall checks, and interactive Narrator/usability testing.

---

## For Developers

### Architecture

```mermaid
flowchart LR
    UI["clipvaz-ui.exe\n(Win32 Fluent 2 Acrylic UI)"]
    PIPE["Local Named Pipe\n(Current-User SDDL, Versioned IPC)"]
    DAEMON["clipvaz-daemon.exe\n(Capture, Policy, Converter, IPC Server)"]
    DB["SQLite WAL + FULL\n(FTS5 Trigram, secure_delete=ON)"]
    MEDIA["Encrypted Media Blobs\n(AES-256-GCM + DPAPI)"]
    ML["clipvaz-ml.exe (Optional)\n(Zero-Idle OCR / Translation Worker)"]

    UI <--> PIPE <--> DAEMON
    DAEMON --> DB
    DAEMON --> MEDIA
    DAEMON -. on demand .-> ML
```

| Crate | Responsibility |
|---|---|
| `apps/clipvaz-daemon` | Clipboard listener, privacy rules, SQLite writer, file converter, bounded egress, and IPC server |
| `apps/clipvaz-ui` | Native Win32 Acrylic popup, Smart Preview, inline media player, screen tools, Settings, legal viewer |
| `apps/clipvaz-ml` | Optional zero-idle worker for local OCR and translation model packs |
| `crates/clipvaz-core` | Pure domain logic (no Win32, UI, SQLite, or networking dependencies) |
| `crates/clipvaz-protocol` | Versioned IPC DTOs, framing, and wire limits |

### Build, Run & Verify

Requires **Rust 1.100+** (edition 2024) and **PowerShell 7+** (`pwsh`).

```powershell
# Hot-reload dev runner (shadow-copies binaries so target/debug stays unlocked)
.\scripts\dev.ps1 -Watch

# Isolated dev instance with its own database
.\scripts\dev.ps1 -Watch -Instance dev -DbPath .\target\dev-run\dev.db

# Locked release build + portable ZIP + checksums
cargo build --release --locked -p clipvaz-daemon -p clipvaz-ui
.\scripts\package-portable.ps1

# Build per-user MSI locally (requires WiX v5: dotnet tool install --global wix --version 5.0.2)
.\scripts\build-msi.ps1

# Quality gates
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

---

## License

Licensed under the **GNU Affero General Public License v3.0 (`AGPL-3.0-only`)** — see [LICENSE](LICENSE) for details.
