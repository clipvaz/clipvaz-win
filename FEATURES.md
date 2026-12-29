# Clipvaz — Complete Feature Catalog

All **146 verified user-facing features** implemented in Clipvaz for Windows 11 x64, organized by category.

> **Notes on optional features:**
> - **Tier 3 Video / Audio actions** appear automatically only when `ffmpeg.exe` is available on `PATH`.
> - **Offline Translation** (`clipvaz-ml`), **Accurate OCR Add-On**, and the **AI Connector** are opt-in and disabled by default (zero idle cost when unused).
> - **Clipboard capture** starts **Disabled** until you explicitly opt in.

---

## 1. Window, UI & Ergonomics

| No | Feature | Benefit |
|---:|---|---|
| 1 | **Fluent 2 Smoked Acrylic Native Win32 UI** | Fast, modern native Windows 11 look without Electron or WebView2 bloat. |
| 2 | **Zero-Flash Reveal (`DWMWA_CLOAK` + `DwmFlush`)** | Popup appears cleanly without a white-flash flicker. |
| 3 | **Windows DWM Accent Color Sync** | Highlights automatically match your system accent color. |
| 4 | **Solid High-Contrast Fallback** | Remains sharp and readable when transparency is unavailable or disabled. |
| 5 | **Per-Monitor DPI Awareness (`PerMonitorV2`)** | Crisp rendering across mixed 100%/125%/150% displays and monitor hot-plugging. |
| 6 | **Adaptive Popup Positioning Near Caret / Cursor** | Opens near your active workspace instead of jumping to a fixed spot. |
| 7 | **Custom UI Scale (`90%–150%`)** | Adjust interface density (`90`, `100`, `110`, `125`, `140`, `150%`) to fit your screen. |
| 8 | **Resizable Preview Panel Width (`280–1200 DIP`)** | Drag the inspector to your preferred width; persisted automatically. |
| 9 | **Always-on-Top Mini Mode (`M`)** | Keep Clipvaz floating above other apps for rapid repetitive pasting. |
| 10 | **Dual-Pane Persistent Preview (`Ctrl+\`) & Toggle (`Space`)** | Inspect full clip contents beside the list without opening extra windows. |
| 11 | **Tear-Off Floating Sticker & Editable Note** | Detach any clip or quick note into a standalone floating sticky window. |
| 12 | **Quick Scratchpad (`/note`)** | Draft or combine temporary snippets before pasting. |
| 13 | **Source App Icons & Windows Shell Thumbnails** | Recognize copied items instantly by source app icon and native file thumbnail. |
| 14 | **Interactive Onboarding + 3 Sample Clips** | Try color, unit, and URL smart features immediately; samples clear cleanly afterward. |
| 15 | **English Default UI + Indonesian Language Switcher** | Ships in English regardless of Windows locale, with explicit language selection. |

---

## 2. Search, Organization & History

| No | Feature | Benefit |
|---:|---|---|
| 16 | **Instant Search (`SQLite WAL` + `FTS5` Trigram + Fuzzy)** | Find substrings across large histories quickly with typo tolerance. |
| 17 | **Quick Filters (`@app:`, `@today`, `@3d`, `@7d`, `#img`, `#file`, `#url`, `#code`, `#fav`)** | Slice history by source app, time window, or clip type in a keystroke. |
| 18 | **Negation Filters (`-term` / `-@app:`)** | Exclude noisy words or apps to narrow results fast. |
| 19 | **Ghost-Text Autocomplete & Search Guide (`?`)** | Discover triggers and syntax inline without memorizing commands. |
| 20 | **Image Text Search (OCR → FTS5)** | Search text inside captured screenshots like regular clipboard text (non-sensitive only). |
| 21 | **Hide Empty Type Filters** | Type filter chips with zero items stay hidden to reduce visual clutter. |
| 22 | **Smart Deduplication (*Bump to Top* `×N`)** | Prevents duplicate spam by promoting repeated copies with a count badge. |
| 23 | **Sort History by Most Used** | Optionally rank frequently pasted clips ahead of merely recent ones. |
| 24 | **Favorites / Pin (`P`)** | Keep essential text, links, and images anchored at the top. |
| 25 | **Custom Card Title / Note (`Add Title`)** | Label important clips with readable titles right on the card. |
| 26 | **Pin Sessions & Templates to Top** | Keep go-to sessions and templates permanently accessible at the top. |
| 27 | **Resume Last Viewed Clip** | Pick up right where you left off even after an app restart. |

---

## 3. Privacy, Security & Paste Safety

| No | Feature | Benefit |
|---:|---|---|
| 28 | **Capture Starts Disabled (Opt-In)** | Nothing is recorded until you explicitly turn capture on. |
| 29 | **16 Default Excluded Password Managers & Authenticators** | Passwords and 2FA codes stay out of clipboard history by default. |
| 30 | **Auto-Skip Incognito / Private Browsing Windows** | Skips captures originating from private browser windows based on title detection. |
| 31 | **Custom Ignore Text Patterns & Ignored Clipboard Formats** | Block specific sensitive patterns or binary formats from ever being stored. |
| 32 | **One-Click Exclude Source App from Context Menu** | Blacklist a noisy or private app directly from right-click without opening Settings. |
| 33 | **Optional Source Window Title Capture Toggle** | Disable sanitized source window title logging for stricter privacy. |
| 34 | **Sensitive Item RAM-Only Lifecycle & History Reclassification** | Sensitive secrets stay off disk; existing history can also be reclassified. |
| 35 | **Encrypted Media Blobs (`AES-256-GCM` + `DPAPI`)** | Stored images/media are encrypted and bound to your Windows user account. |
| 36 | **`PRAGMA secure_delete = ON`** | Overwrites freed SQLite pages when clips are deleted. |
| 37 | **Privacy Blur Toggle (`B`)** | Immediately masks clip contents, color swatches, semantic icons, and custom labels when someone looks at your screen. |
| 38 | **Auto-Blur During Active Meeting Apps** | Automatically obscures history while Zoom, Teams, Meet, or similar apps run. |
| 39 | **Hide Popup from Screen Capture (`SetWindowDisplayAffinity`)** | Prevents the Clipvaz window from appearing in screen shares or recordings. |
| 40 | **Zero Telemetry & Zero Cloud Accounts** | All history stays local with no analytics, ads, or mandatory sign-in. |
| 41 | **In-App Privacy Policy & Terms & Conditions** | Read and copy full legal disclosures directly from **Settings → Legal & About**. |
| 42 | **Safe Terminal 1-Line Paste (`Shift+Enter`)** | Warns and flattens multi-line commands before pasting into terminals. |
| 43 | **Elevated Target (UIPI) & Target-Changed Warnings** | Alerts you when the paste destination changed or runs with higher privileges. |
| 44 | **Per-App `Shift+Insert` Paste Mode Toggle** | Ensures reliable pasting into legacy apps or terminals that prefer `Shift+Insert`. |

---

## 4. Smart Preview Panel & Rich Media

| No | Feature | Benefit |
|---:|---|---|
| 45 | **Rich Markdown Preview & Export** | Read rendered Markdown blocks; export to **WhatsApp** or **Plain Text** in one click. |
| 46 | **Native `RichEdit` Inline Editing** | Edit clip text directly inside the Preview Panel without external tools. |
| 47 | **Find & Replace In-Window** | Search and replace substrings inside a clip without leaving Clipvaz. |
| 48 | **Syntax Highlighting Code & Jupyter `.ipynb` Preview** | Inspect source snippets and notebook cells with color-coded readability. |
| 49 | **Diff Viewer & Clean New-Code Extractor** | Compare changed lines side-by-side and copy clean code without `+`/`-` prefixes. |
| 50 | **Inline Audio & Video Player (Zero-Idle MCI)** | Play and scrub local audio/video inside the preview with no idle background process *(blocked for sensitive/UNC paths)*. |
| 51 | **Animated GIF & WebP Preview** | Watch animated images inline without launching an external viewer. |
| 52 | **Inline SVG Preview, Optimizer & CSS Data URI** | Render sanitized SVGs visually, strip editor attrs (`inkscape:*`, `sodipodi:*`, `data-name`) & redundant decimal zeros safely, and export CSS Data URIs. |
| 53 | **Color Preview (`HEX`/`RGB`/`HSL`/`OKLCH`), Tailwind & Harmonies** | Inspect swatches, nearest Tailwind color, editable harmonies, shades, and WCAG contrast. |
| 54 | **CSS Visual Cards (Gradient & Box-Shadow)** | Recognizes CSS gradients and shadows automatically for instant visual context. |
| 55 | **Aspect Ratio Detector & Quick Scale (`50%` / `200%`)** | Detects ratios like `16:9` from `W×H` values with 1-click half/double scaling. |
| 56 | **Interactive Table Mini-Grid (CSV / TSV / Markdown / JSON)** | View tabular data, sort by column or number, and transpose/pivot rows ↔ columns. |
| 57 | **SQLite Database Preview (Schema + Top Rows)** | Peek into `.db` schemas and initial rows without opening a DB client. |
| 58 | **Live OpenGraph Link Preview Card (Anti-SSRF)** | Displays link title, description, and thumbnail fetched through public-URL safety guards. |
| 59 | **Link Safety & Cached Threat Feed Check** | Flags suspicious URLs locally using cached threat feed metadata. |
| 60 | **URL Query Param Toggle & Tracker Cleaner** | Toggle individual query parameters and strip tracking tags (`utm_*`, `fbclid`, etc.). |
| 61 | **YouTube & Google Maps Smart Link Tools** | Normalize YT links + generate `maxresdefault.jpg` thumbnails; extract `@lat,lng` from Maps. |
| 62 | **JWT Decoder & Expiry Countdown** | Inspect token headers/payloads and remaining validity time completely offline. |
| 63 | **Cron Humanizer** | Translates terse cron expressions into plain English schedules. |
| 64 | **Connection String / DSN Inspector & Password Redaction** | Splits Host/Port/DB/Params with masked passwords and 1-click *Copy Sanitized DSN*. |
| 65 | **Regex Live Tester** | Test regular expressions against sample input directly inside the inspector. |
| 66 | **Timestamp, Countdown, DOY & Working-Day Calculator** | Converts Epoch/ULID/ISO dates with weekday, relative offset, DOY (`1–366`), ISO week, quarter, leap-year status, and O(1) business-day counts. |
| 67 | **Interactive Software-Rendered 3D Mesh Preview (`.stl`, `.obj`, `.glb`)** | Renders multi-primitive `.glb`, `.stl`, and `.obj` previews with drag-to-orbit, scroll zoom, mesh counts, and theme accent lighting (0 MB idle RAM). |
| 68 | **Font Metadata Preview (`.ttf`, `.otf`)** | Inspects font family names and metadata without installing or opening font tools. |
| 69 | **Wi-Fi QR Payload Inspector (`WIFI:T:WPA;...`)** | Displays SSID, encryption type, and connection details before joining. |
| 70 | **X.509 Public Certificate Inspector (`.cer`, `.crt`, `.der`, PEM)** | Parses Subject/Issuer CN, validity dates, serial, SHA-256 thumbprint, and SANs offline while strictly refusing `PRIVATE KEY` blocks. |
| 71 | **vCard & iCalendar Inspector (`.vcf` / `.ics`)** | Summarizes contact cards and calendar events inline. |
| 72 | **Smart Grab Chips (Long Text, 64 KB Cap)** | Extracts URLs, emails, phones, units, and currencies from long text *(off on sensitive items)*. |
| 73 | **Custom Regex Smart Chip Rules** | Define your own regex patterns to surface domain-specific IDs or ticket codes as chips. |
| 74 | **Target-App Frecency Smart Chip Ranking** | Surfaces the most useful chips first based on your habits per target app. |
| 75 | **Floating Selection Action Bar** | Highlight any text inside Preview to get instant inline conversion or copy actions. |

---

## 5. Screenshot, Image Editing, OCR & QR

| No | Feature | Benefit |
|---:|---|---|
| 76 | **Global Screen Eyedropper (`/pick`)** | Pick any screen pixel with a zoom loupe → `#HEX`, `oklch`, and nearest Tailwind class. |
| 77 | **In-Screen Region Screenshot (`/snip`)** | Drag any screen area to capture an image straight to the clipboard. |
| 78 | **Direct Snip-to-Text OCR (`/ocr`)** | Drag a region containing text to extract it directly onto the clipboard. |
| 79 | **OCR Word-Level Drag Selection & Image Preprocessing** | Select specific recognized words by position with contrast preprocessing for better accuracy. |
| 80 | **Accurate OCR Add-On Installer + Auto-Fallback** | Optionally install a higher-accuracy OCR pack with automatic fallback and disk cleanup. |
| 81 | **Auto-Trim Solid / Transparent Image Margins** | Crop blank borders around screenshots and logos in one click. |
| 82 | **Pixelate / Redact Image Region** | Blur sensitive areas on screenshots before sharing. |
| 83 | **Stitch 2+ Images (Vertical / Horizontal)** | Combine multiple screenshots into one clean strip without an image editor. |
| 84 | **Resize Presets, Lossless WebP & Format Convert** | Shrink images (`50%`, `1080px`, custom max dim), compress WebP, or convert `PNG`/`JPG`/`WebP`/`ICO`. |
| 85 | **Dominant Color Palette Extraction** | Pull the dominant color palette straight from copied images or screenshots. |
| 86 | **Multi-Link QR Generator & QR Decoder (`rqrr`)** | Render spaced QR grids when multiple links exist, and decode QR codes from images. |
| 87 | **Combine Multi-Image → PDF** | Merge selected images into a single shareable PDF. |
| 88 | **Image ↔ Base64 Conversion** | Encode images as Base64 strings or decode Base64 text back into image files. |

---

## 6. Mini Tools, Command Bar & Generators

| No | Feature | Benefit |
|---:|---|---|
| 89 | **Command Bar Mode (`/`) & Instant Eval Mode (`=`)** | Run tools, math, and unit conversions right from the search input (`Enter` to paste). |
| 90 | **Offline ID & Secret Generators** | Generate `/uuid` (`v4`), `/uuid7`, `/ulid`, `/nanoid`, and RAM-only `/pass 20` secrets locally. |
| 91 | **Sample Data Generators** | Insert `/lorem 3p` placeholder text or offline `/dummy json` payloads instantly. |
| 92 | **Quick Dev Commands** | Run `/chmod 755`, `/ip` (CIDR), `/http` (status lookup), `/epoch`, `/slug`, and `/unicode` inline. |
| 93 | **Inline Encoding & Subtitle Commands** | Use `/b64` (encode/`-d`), `/url` (encode/`-d`), and `/srt` (strip timestamps) on the fly. |
| 94 | **Date Calculator, Difference & Day-of-Year Commands (`/date`, `/datediff`, `/doy`)** | Compute mixed-sign `Y`/`M`/`W`/`D` offsets with month-end/leap clamping, order-independent spans (Y/M/D, weeks, hours, minutes, O(1) workdays, weekday counts, milestones, leap years), and DOY/ISO week/quarter offline. |

---

## 7. Text Cleaners, Dev Codegen & Data Utilities

| No | Feature | Benefit |
|---:|---|---|
| 95 | **JSON → Code / Type Generator** | Convert valid JSON to **TypeScript Interface**, **Rust `serde` Struct**, **Go Struct**, **Python Dataclass**, or **JSON Schema**. |
| 96 | **cURL → Code Snippet Converter** | Turn DevTools `curl` into `fetch`, `axios`, `reqwest` (Rust), or `requests` (Python), or strip headers / extract URL. |
| 97 | **SQL Formatter & TSV/JSON → SQL `INSERT`** | Pretty-print single-line SQL queries and generate `INSERT INTO` statements from data. |
| 98 | **SQL `IN (...)` Clause Generator** | Convert tabular columns or line lists straight into `IN ('a', 'b', 'c')`. |
| 99 | **Git URL Switcher & Stack Trace Path Chips** | Toggle repo URLs `HTTPS ↔ SSH` and jump directly on `src/main.rs:142`-style error paths. |
| 100 | **Multi-Hash (`SHA-256`, `SHA-512`, `MD5`, `BLAKE3`) & Hash Verify** | Compute text/file checksums (pure-Rust FIPS 180-4 SHA-512) and match against 32/64/128-hex candidates. |
| 101 | **PII & Secret Anonymizer** | Replace emails, phones, IPs, JWTs, and API keys with `[EMAIL_1]` / `[REDACTED_KEY]` before sharing. |
| 102 | **Hidden / Invisible Character Detector & Stripper** | Spot and remove zero-width spaces, BOMs, and stray control characters safely. |
| 103 | **Terminal, Code & Chat Noise Cleaner** | Strip ANSI escape codes, line numbers, diff markers, curly quotes, and messy chat log prefixes. |
| 104 | **PDF Paragraph Unwrap** | Fix hard line breaks copied from PDFs into clean, flowing paragraphs. |
| 105 | **Text Case, Cleanup & List Utilities** | Switch `camel`/`snake`/`kebab`/`Pascal`/`UPPER`/`lower`/`Title`/`Sentence case`, collapse extra spaces, remove blank lines, one sentence/line, add line numbers, sort ascending, deduplicate keeping original order, sort & unique, reverse Unicode text, join lines, and chunk long digits. |
| 106 | **Email Extractor (`,` ↔ `;`) & Phone → WhatsApp (`wa.me`)** | Clean CC recipient lists for Gmail/Outlook and turn phone numbers into direct WhatsApp links. |
| 107 | **Path Slash Swap (`\` ↔ `/`) & Open in File Explorer** | Convert Windows ↔ POSIX paths or jump straight to the referenced path in Explorer. |
| 108 | **HTML → Markdown + `CF_HTML` Source URL Preservation** | Paste rich web HTML as clean Markdown while retaining the original source URL *(HTML beautify/minify also preserves `<pre>`, `<textarea>`, `<script>`, and `<style>` blocks verbatim)*. |

---

## 8. Smart Unit, Number & Finance Engine

| No | Feature | Benefit |
|---:|---|---|
| 109 | **Canonical Base-Unit Engine (19 Dimensions)** | Converts `Number`, `Temperature`, `Mass` (`ons` 100 g vs `oz`), `Length`, `Area`, `Volume`, `Dimension2D`, `Dimension3D` (`A4`/`4K`), `Css` (`px`/`rem`/`pt`/DPI), `DataSize`, `Bandwidth` (`Mbps` ≠ `MB/s`), `Duration`, `FrameRate`, `Speed`, `Angle`, `Energy`, `Power`, `Pressure`, and `Gps` — with *Protected Zones* to avoid false hits on URLs, hex, or SKUs. |
| 110 | **Batch `Convert All Units in Text` (Imperial ↔ Metric)** | Converts multiple units in paragraphs or recipes at once while keeping URLs and UTF-8 emoji intact. |
| 111 | **Finance, Tax (PPN), *Terbilang*, Dirty Price Sum & Stats** | Add/split tax, sum messy price lists, spell out IDR amounts, and compute sum/avg/min/max on copied numbers. |
| 112 | **US ↔ ID Separator Swap, Raw Number & Local Scales** | Flip `1.250,50` ↔ `1,250.50`, extract raw numbers, and understand `rb`/`jt`/`lusin`/`kodi`/`gross`/`rim`. |
| 113 | **Cached FX Currency Conversion** | Fast offline-cached exchange rate lookups directly from search or preview. |

---

## 9. File Converter, Compression & Translation

| No | Feature | Benefit |
|---:|---|---|
| 114 | **PDF Toolkit (Pure Rust)** | **Compress** (*Balanced* / *WA Small*), Keep/Delete Pages, **Merge**, Rotate 90° CW/CCW, Strip Metadata, and Extract Text. |
| 115 | **Audio Tools** | **WAV** trim & split (`MM:SS` / `HH:MM:SS.ms`), convert to **MP3 / M4A**, and **Strip ID3** tags. |
| 116 | **Video Goal Presets *(Lazy `ffmpeg`)*** | Hidden until `ffmpeg` is found on `PATH`: **Remux → MP4**, Mute Audio, **720p Web**, Extract Audio, and **→ GIF** *(≤ 15 s)*. |
| 117 | **Docs, Config & Subtitle Converter** | `CSV ↔ TSV` → JSON / Markdown / `;`-CSV, `JSON ↔ YAML ↔ TOML`, `.env` → `.env.example`, and `SRT ↔ VTT`. |
| 118 | **SVG File Optimize & ZIP Create / Inspect** | Optimize `.svg` files, create ZIP archives, and inspect ZIP contents safely. |
| 119 | **Lossless Image Metadata & AI Label Remover (`PNG` / `JPG` / `WebP`)** | Strip **AI labels only** (C2PA, IPTC `DigitalSourceType`, Extended XMP, generator prompts/tool tags) or **all metadata** (GPS, EXIF, IPTC, XMP, comments) without re-encoding pixels — preserves ICC profiles and JPEG orientation *(metadata only; invisible pixel watermarks untouched)*. |
| 120 | **Save Next to Original & Media Tools Defaults** | Save outputs beside the source file without overwriting; persist default image size, format, and PDF mode. |
| 121 | **Async Progress, Cancel & Cloud/UNC Safety Guards** | Non-blocking progress with `.part` cleanup on cancel, plus explicit prompts before reading OneDrive Cloud-Only or UNC paths. |
| 122 | **Offline & AI Translation (`FR-34`, 11 Languages)** | EN, ID, JA, ZH, KO, ES, FR, DE, AR, JV, and SU with smart auto-flip; choose **Opus-MT INT8** (~100 MB), **NLLB-200 INT8** (~900 MB), or **AI Connector** (0 MB/Ollama). Worker `clipvaz-ml` exits after 20 s idle; sensitive clips blocked. |
| 123 | **Clear Translation Model Packs** | Remove downloaded offline model packs anytime to reclaim disk space. |

---

## 10. Workflows, Sharing, Reliability & Maintenance

| No | Feature | Benefit |
|---:|---|---|
| 124 | **Clipboard Sessions (`AUTOINCREMENT` IDs)** | Save named snapshots of clips and browse them separately from live history. |
| 125 | **Form-Fill Paste Queue (Max 20)** | Queue ordered items (`Q` / `Ctrl+Enter`) with explicit `Y` (*Mark Pasted*) / `K` (*Skip*) confirmation when paste outcome is unclear. |
| 126 | **Local Templates** | Reusable snippets with `{{date}}`, `{{time}}`, `{{clip}}`, `{{var}}`, defaults, choices, and per-app scoping. |
| 127 | **Template `@mention` Autocomplete & Cursor Hint** | Type `@` inside the template editor to insert variables and control final caret placement after paste. |
| 128 | **Ad-Hoc Inline Placeholder Filler** | Fill `{{name}}` / `[PLACEHOLDER]` prompts straight from the Preview Panel without saving a template first. |
| 129 | **Lightweight Workspaces (Max 5) & Global Item Toggle** | Separate *Personal*, *Work*, and *Client* in one SQLite DB (invisible when only 1 exists), with a *Global* toggle for shared Pins/Templates. |
| 130 | **Presentation / Clean Mode** | Hide older history and sensitive clips instantly during screen sharing without deleting data. |
| 131 | **Multi-Select Merge Text & Selection Stats** | Select multiple clips to merge them together or view combined counts/stats. |
| 132 | **Multi-Select 2-Color WCAG Contrast Ratio** | Pick two color clips together to compute their WCAG contrast ratio immediately. |
| 133 | **Paste Specific Clipboard Format** | Inspect all formats inside a clip (`HTML`, `RTF`, `Plain`, `PNG`/`DIB`) and paste only the one you want. |
| 134 | **Paste as File & Copy-Only OLE Drag-Out (`15 min` TTL)** | Materialize clips as files for Explorer/chat paste or drag directly out of Clipvaz safely. |
| 135 | **Self-Copy Guard Ring** | Prevents Clipvaz's own paste and conversion outputs from triggering duplicate captures. |
| 136 | **LAN QR Share (Send & Receive)** | Share over local Wi-Fi via ephemeral QR link (`180 s` TTL, extendable) with HTTP Range streaming for larger files. |
| 137 | **Optional BYOK AI Adapter** | Opt-in Rewrite & Summary via OpenAI-compatible endpoints or local Ollama/LM Studio (`allow_private_ips` toggle); blocks sensitive items. |
| 138 | **Daemon-Owned Bounded Egress** | All link previews, threat feeds, and AI requests enforce size/timeout limits with no open redirects. |
| 139 | **Hotkey Preset Switcher & Default Reversible `Win+V` Hook** | Opens with `Win+V` by default via a reversible runtime `WH_KEYBOARD_LL` hook (no silent registry edits); cleanly unhooks on exit or preset switch. |
| 140 | **Launch at Windows Startup Toggle (Default On)** | Enabled once on fresh first run (`HKCU\...\Run`, skipped in `--no-tray`/headless modes) and toggleable anytime in Onboarding or Settings. |
| 141 | **Retention Policy, Storage Quota & Unlimited Text Option** | Configure text/media retention days (including **Unlimited** `0` days), max items, and MB quota with on-demand pruning. |
| 142 | **Health Report, SQLite `VACUUM`, Repair FTS5 & Clear Cache** | Diagnose DB health, shrink database size, rebuild search indexes (`--repair-fts`), and clear temp files. |
| 143 | **Encrypted Portable Backup & Config Pack Export/Import** | Move passphrase-encrypted history backups and settings cleanly between PCs. |
| 144 | **Idle Memory Trim, Sleep/Wake Re-Verify, Headless CLI & MSI/Portable Packaging** | Frees SQLite caches on hide (`PRAGMA shrink_memory`), restores clipboard listening after sleep, supports scripted `--status`/`--list`/`--search`/`--instance`/`--db` modes, and ships as per-user WiX v5 MSI or portable ZIP with `SHA256SUMS.txt`. |
| 145 | **Opt-In GitHub Releases Auto-Updater** | Check for updates manually or daily inside **Settings → Updates**, with bounded downloads, SHA-256 & PE integrity verification, cancel support, and safe staged replacement. |
| 146 | **Complete Indonesian (`id`) UI Localization & Contextual Footer Hints** | Localizes tabs, search placeholders, relative ages, `Paste`/`Tempel` actions, and Settings header/General/Preferences/footer, with dynamic footer hints (`↵ Run`, `↵ Select`, `↵ Open`, `↵ Insert`). |
