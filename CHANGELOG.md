# Changelog

All notable changes to Clipvaz are documented in this file.
Format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/) and [Semantic Versioning](https://semver.org/).

## [0.1.7] - 2026-12-30

### Fixed
- **In-App Auto-Updater Download ("Blocked unsafe update URL"):** GitHub Releases redirects downloads (`SHA256SUMS.txt`, MSI, and Portable ZIP) to presigned `release-assets.githubusercontent.com` URLs containing `sig=`/`jwt=`. Added `EgressPolicy::allow_signed_query` (enabled only for `download_pack`, keeping strict query-secret blocking for Rich Link Previews and full SSRF host/DNS/IPv4/IPv6 checks everywhere).
  - **Upgrade note for existing users (v0.1.4–v0.1.6):** Please install `v0.1.7` once manually via **Settings → Updates → Open GitHub**. All local history and settings in `%LOCALAPPDATA%\Clipvaz\` are preserved, and future in-app updates work automatically.

## [0.1.6] - 2026-12-29

### Fixed
- **System Tray Context Menu Positioning at High DPI:** Enabled `PerMonitorV2` DPI awareness (`SetProcessDpiAwarenessContext`) at the start of `clipvaz-daemon` so `GetCursorPos` and `NOTIFYICON_VERSION_4` tray anchors report real physical pixels instead of 96-DPI virtualized coordinates (fixes the menu opening far to the left on 125%/150%+ displays across warm, cold, and fallback paths).

## [0.1.5] - 2026-12-29

### Added
- **Guided MSI Installer Wizard (`WixUI_Minimal`):** Shows clear **Welcome → License → Install → Finish** screens (and **Repair / Remove** when re-run) instead of closing silently in under a second.
- **Auto-Launch Checkbox & Brand Icon:** Default-checked **Launch Clipvaz** option on the Finish screen (`WixShellExec`), brand icon (`ARPPRODUCTICON`) in Installed Apps and Start Menu shortcut, and concise AGPL-3.0 `license.rtf`.
- **Safe Process Shutdown on Upgrade:** Gracefully closes running `clipvaz-ui.exe` and `clipvaz-daemon.exe` via `util:CloseApplication` during MSI upgrade/uninstall.
- **One-Time Ready / Updated Notice:** Tracks `last_seen_version` in `ui_prefs.ini` so existing users upgrading with history see `"Clipvaz v0.1.5 ready — press Win+V anytime"` once, while fresh installs still auto-open 3-step Quick Setup onboarding.

## [0.1.4] - 2026-12-29

### Added
- **Opt-in GitHub Releases Auto-Updater:** Check for updates manually or automatically in **Settings → Updates** (`update_check`, `update_ui`), with bounded downloads, `BCrypt` SHA-256 & PE integrity verification, cancellation, and staged replacement.
- **Shared Windows Artifact Helpers (`os_artifacts`):** Centralizes `System32` binary resolution, streaming SHA-256, PE validation, bounded `tar.exe` extraction, traversal guards, recursive sizing, and disk-space preflight.
- **X.509 Public Certificate Inspector (`cert_inspect`):** Pure-Rust bounded inspector for `.cer`/`.crt`/`.der` and PEM public certificates (`Subject CN`, `Issuer CN`, validity dates, serial, SHA-256 thumbprint, SANs); strictly refuses `PRIVATE KEY` blocks.
- **Zero-Dependency DIB Parser (`image_dib`):** Extracted bounded `CF_DIB`/`CF_DIBV5` validation and downscaling module (`MAX_IMAGE_DIM`, `MAX_IMAGE_PIXELS`).
- **Default Reversible `Win+V` Hook:** Opens with `Win+V` by default via a `< 1 ms` runtime `WH_KEYBOARD_LL` hook (inactive in `--no-tray`/headless modes, unhooks cleanly on exit or shortcut switch, zero silent `DisabledHotkeys` registry writes).
- **Deepened Tray & Auto-Reconnect Architecture:** Canonical `HotkeyPreset` enum in `clipvaz-protocol`, pure `TrayController` state machine, shared `execute_tray_action` dispatch, `Connecting`/`ProtocolMismatch`/`Disconnected` UI states with automatic reconnect, `Start with Windows` default on (fresh first run), and quick retention pills (`30d · 90d · 180d · Unlimited`).
- **Modular Smart Preview Panel:** Split into cohesive modules (`preview_dock`, `preview_inspectors`, `preview_model`, `preview_shell`, `preview_toolbar`) with deterministic card precedence.

### Changed
- **Smart Preview Polish (10 Categories):** Fixed file preview to pass full clip path from daemon (unlocking PDF actions, `● Exists`, `Open Folder`, `Check Hash`, and `Open With…`); capped image upscale at `2.0×`; clamped `file_list` preview width to `360..=560 DIP`; expanded `TableConvert` snippet to 4 lines (`144 DIP`); removed duplicate Link Card title and duplicate Color Harmony strip; suppressed `Collapse Spaces` on detected code; merged international 2-token phone numbers in PII anonymizer.
- **Menus & Contextual Footer Hints:** Cleaned Workspace menu (`Add Workspace` without duplicate `+`, hidden `Manage in Settings…` inside Settings, privacy mask icon for Clean Mode); added icons to Backup & Restore dropdowns; updated `Sessions` icon to collection glyph (`\u{E8F1}`); made footer hints contextual (`↵ Run`, `↵ Select`, `↵ Open`, `↵ Insert`) with measured label widths to prevent clipping; shortened `Quick Edit` notice for 420px width.
- **Indonesian (`id`) Localization:** Completed translations across Main List (`Tempel >`, `baru saja`, `m/j/h lalu`) and Settings header, `Umum`, `Preferensi`, and footer.
- **Legal Version Sync:** Bound `LEGAL_APP_VERSION` to `env!("CARGO_PKG_VERSION")` to prevent future version drift.

### Fixed
- **Empty Templates Counter:** Showed `templates.len()` instead of falling through to History `items.len()`.
- **Stale Footer Notice:** Automatically clears transient notices on tab switch, search query change, and onboarding exit.
- **Silent `Clear History` Failure:** Replaced `.ok()` swallowing with explicit error notices when `get_clear_impact()` fails or the background service is unavailable.
- **Settings Refresh Order:** Moved `reconnect_and_refresh()` before `apply_launch_mode()` on `WM_APP_OPEN_SETTINGS` so `db_bytes` and `daemon_ram_bytes` populate reliably.
- **Semantic Row Icons:** Restored link (`\u{E71B}`), thermometer (`\u{E9CA}`), and image-file picture (`\u{e91b}`) row icons.
- **Privacy Blur Label Masking:** Hides user `Label: ...` sublines while `privacy_blur` is active so only `••••••••••••` and `Plain Text · N chars` display.

## [0.1.3] - 2026-12-28
- Native `windows-sys` system tray icon and Fluent 2 flyout menu (`add-native-system-tray`).
- Zero-console-flash GUI launch (`windows_subsystem = "windows"` + `CREATE_NO_WINDOW`) and seamless auto-connect.
- Generated brand application & tray icon (`packaging/windows/clipvaz.ico`).
- Released unsigned WiX v5 MSI, Portable ZIP, and `SHA256SUMS.txt`.

## [0.1.2] - 2026-12-28
- Smart Preview upgrades, HiDPI PDF previews, and optimized GitHub Pages landing site.

## [0.1.1] - 2026-12-27
- Inline Find & Replace, responsive Mini Mode, preview improvements, and add-on updates.

## [0.1.0] - 2026-12-26
- Initial public release of Clipvaz for Windows 11 x64 with per-user MSI and portable ZIP packaging.
