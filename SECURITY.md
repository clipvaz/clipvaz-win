# Security Policy

## Supported Versions

| Version | Platform | Status |
|---|---|---|
| `0.1.x` | Windows 11 x64 | Active Release Candidate (unsigned portable build) |

## Reporting a Vulnerability

Please **do not** open a public issue for security vulnerabilities. Use **GitHub Private Vulnerability Reporting** on the repository's **Security** tab (or contact the maintainer privately via the repository profile).

Include:
- Affected version / commit hash
- Reproduction steps using **synthetic** data only (never send real clipboard contents, API keys, or passwords)
- Expected vs observed security impact

## Security Architecture Summary

- **Local-first by default:** Clipboard capture starts `Disabled` until explicit user opt-in. Zero telemetry, zero analytics, zero cloud accounts, and zero third-party crash reporting.
- **Process isolation:** `clipvaz-daemon` owns capture, SQLite persistence, and Windows Named Pipe IPC (`current-user SDDL` + `PIPE_REJECT_REMOTE_CLIENTS`). `clipvaz-ui` owns presentation only and never touches the database directly.
- **Secrets & exclusions:** 16 default excluded password manager/authenticator executables (plus up to 64 custom apps, 32 ignore patterns, and 32 ignored formats), Windows history-exclusion checks, and fail-closed handling on indeterminate source apps. Detected secrets stay in **RAM-only storage (`60 s` TTL)** and are excluded from SQLite, FTS5 search, sessions, Smart Grab Chips, and OCR indexing.
- **Encryption at rest:** Media blobs under `%LOCALAPPDATA%\Clipvaz\` are encrypted with Windows `BCrypt` `AES-256-GCM` using a DPAPI-protected 32-byte key. Portable `.clipvaz` backups use `PBKDF2-HMAC-SHA256` (`200,000` iterations) + `AES-256-GCM`.
- **Zero-PII logs:** Rotating diagnostic logs (`2 MB`, 1 `.old` backup) store only timestamps, static event codes, and numeric error codes.
- **Bounded egress:** Optional outbound HTTP(S) features (link previews, threat feeds, exchange rates, opt-in AI, model packs) run only through `apps/clipvaz-daemon/src/egress.rs` with strict size/timeout caps.

## Known Limitations

- `PRAGMA secure_delete = ON` overwrites freed SQLite pages but does **not** guarantee physical erasure on SSDs, wear-leveling flash, or Windows backups/restore points.
- SQLite text and metadata rely on Windows user-account ACLs rather than full-database encryption.
- **LAN QR Share** serves ephemeral local `http://` traffic protected by a 128-bit random token (`180 s` TTL); avoid using it on untrusted public Wi-Fi.
- Portable Release Candidate builds are currently **unsigned** (WiX MSI + Authenticode code signing pending).

## Dependency Audit Triage (`cargo audit`)

Last checked: `2026-12-27` against `Cargo.lock` (`211` crate dependencies).
- **Vulnerabilities:** `0`
- **Allowed warnings (tracked for next review on `2027-01-27`):**
  - `lru 0.12.5` (`RUSTSEC-2026-0002`, `RUSTSEC-2026-0253` — `unsound`, transitive via `rqrr 0.9.3` QR decoder): bounded QR decoding only; monitor upstream `rqrr` release before upgrading.
  - `ttf-parser 0.25.1` (`RUSTSEC-2026-0192` — `unmaintained`, transitive via `lopdf 0.42.0`): monitor upstream `lopdf` migration.
  - `paste` (`RUSTSEC-2024-0436` — `unmaintained`): proc-macro only, zero runtime exposure.
