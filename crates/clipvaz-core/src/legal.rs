//! Authoritative, code-audited English Privacy Policy & Terms & Conditions for Clipvaz.
//! Pure static data (zero I/O, zero dependencies, single source of truth for in-app viewer & copy).

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LegalDocKind {
    PrivacyPolicy,
    Terms,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LegalSection {
    pub heading: &'static str,
    pub paragraphs: &'static [&'static str],
}

pub const LEGAL_EFFECTIVE_DATE: &str = "December 28, 2026";
pub const LEGAL_APP_VERSION: &str = env!("CARGO_PKG_VERSION");
pub const LEGAL_PUBLISHER: &str = "Clipvaz Project";

pub const PRIVACY_SECTIONS: &[LegalSection] = &[
    LegalSection {
        heading: "1. Overview & Local-First Principle",
        paragraphs: &[
            "Clipvaz is a local-first Windows clipboard manager developed by Clipvaz Project. Clipboard capture starts Disabled by default and only begins after you explicitly opt in.",
            "Clipvaz has no cloud account, no cloud sync, no advertising SDK, no analytics, no telemetry, and no third-party crash reporting.",
        ],
    },
    LegalSection {
        heading: "2. Data Stored Locally on Your Device",
        paragraphs: &[
            "When capture is enabled, Clipvaz stores history under %LOCALAPPDATA%\\Clipvaz\\ in a local SQLite database (WAL mode, synchronous=FULL, PRAGMA secure_delete=ON). Stored records may include text, rich HTML, source app name, optional source URL from CF_HTML metadata, optional window title, pinned items, sessions, templates, workspaces, and optional OCR text indexed for search.",
            "Image and media blobs are encrypted at rest using Windows BCrypt AES-256-GCM with a 32-byte key protected by Windows DPAPI (key.dpapi). Temporary drag-out and conversion files live in %LOCALAPPDATA%\\Clipvaz\\tmp_drop\\ with a 15-minute TTL and shutdown cleanup.",
            "Optional downloadable add-ons are stored under %LOCALAPPDATA%\\Clipvaz\\addons\\ocr\\ and %LOCALAPPDATA%\\Clipvaz\\addons\\translate\\. Cached link threat feeds are stored in threat_feeds_cache.txt.",
            "Optional Windows Registry settings are written only under HKCU (no admin required): Run\\Clipvaz for auto-start and Explorer\\Advanced\\DisabledHotkeys (letter V only) for opt-in Win+V replacement.",
        ],
    },
    LegalSection {
        heading: "3. Automatic Privacy Protections",
        paragraphs: &[
            "By default, Clipvaz skips 16 password manager and authenticator apps (including 1password.exe, bitwarden.exe, keepass.exe, keepassxc.exe, lastpass.exe, dashlane.exe, protonpass.exe, authy.exe, and vaultwarden.exe), respects Windows history-exclusion flags and Clipboard Viewer Ignore formats, and fails closed when source eligibility cannot be verified.",
            "You can add up to 64 custom excluded apps, 32 ignore patterns, and 32 ignored clipboard formats. Local daemon-to-UI communication uses a current-user SDDL Windows Named Pipe that rejects remote clients.",
            "Detected secrets are held in RAM-only storage with a 60-second TTL and are never written to SQLite, FTS5 search, media blobs, sessions, Smart Grab Chips, or OCR search indexes. Running FTS repair also runs bounded sensitive-history reclassification first to mask and remove newly detected legacy secrets.",
        ],
    },
    LegalSection {
        heading: "4. Optional On-Demand Network Features",
        paragraphs: &[
            "Core clipboard capture, search, templates, sessions, unit conversion, and local file conversion operate offline. Outbound requests run through a bounded WinHTTP client only when you invoke or enable optional features:",
            "- Link Previews: fetches OpenGraph metadata/images from copied http:// or https:// URLs when previewing a link.",
            "- Link Safety Feeds: downloads bounded (128 KiB) feeds from openphish.com and urlhaus.abuse.ch when synced.",
            "- Exchange Rates: fetches currency JSON from Frankfurter with a 12-hour TTL cache.",
            "- Optional AI Assistant (disabled by default): sends selected non-sensitive text only when enabled to your configured provider (OpenAI, Gemini, Groq, OpenRouter, or local Ollama). Sensitive items are blocked.",
            "- Optional Model Packs (user-initiated): downloads OCR (~15.6 MB) or translation models from huggingface.co.",
            "- Software Updates (opt-in or user-initiated): checks api.github.com/repos/clipvaz/clipvaz-win/releases/latest and downloads SHA-256-verified release artifacts from github.com when enabled or triggered in Settings > Updates.",
            "- LAN QR Share (user-initiated): runs an ephemeral local http:// server on your LAN IP with a 128-bit random token and 180-second TTL.",
        ],
    },
    LegalSection {
        heading: "5. Diagnostic Logs",
        paragraphs: &[
            "Diagnostic logs store only timestamps, static event codes, and numeric error codes (rotated at 2 MB with one .old backup). Clipboard payloads, OCR text, passwords, tokens, and full user paths are never logged.",
        ],
    },
    LegalSection {
        heading: "6. Backups & Exports",
        paragraphs: &[
            "Portable .clipvaz backups are encrypted using Windows BCrypt PBKDF2-HMAC-SHA256 (200,000 iterations) and AES-256-GCM. Your passphrase is never stored or logged. If you lose the passphrase, the backup cannot be recovered.",
        ],
    },
    LegalSection {
        heading: "7. Retention, Deletion & Honest Limitations",
        paragraphs: &[
            "Clear History deletes regular clips while keeping Favorites (pinned items) unless removed individually. Deleting a clip removes its database row and orphan media references.",
            "Important limitations: PRAGMA secure_delete=ON overwrites freed SQLite pages, but does not guarantee physical erasure on SSDs, flash wear-leveling storage, shadow copies, or external backups. SQLite text and metadata rely on Windows user-account ACLs rather than full-database encryption.",
        ],
    },
    LegalSection {
        heading: "8. Your Controls & Uninstall",
        paragraphs: &[
            "At any time you may pause or disable capture, enable Privacy Blur, edit exclusions, clean temporary cache, clear history, export/import settings, or uninstall Clipvaz. Uninstalling preserves %LOCALAPPDATA%\\Clipvaz\\ by default unless you explicitly choose to delete user data.",
        ],
    },
    LegalSection {
        heading: "9. Updates & Contact",
        paragraphs: &[
            "This policy applies to Clipvaz v0.1.5 (effective December 29, 2026). Future versions with new network or sync capabilities will update this notice prior to activation. For questions or privacy reports, contact Clipvaz Project via its official distribution page or repository.",
        ],
    },
];

pub const TERMS_SECTIONS: &[LegalSection] = &[
    LegalSection {
        heading: "1. Acceptance of Terms",
        paragraphs: &[
            "By installing, opening, or using Clipvaz, you agree to these Terms & Conditions. If you do not agree, do not enable capture and uninstall the application.",
        ],
    },
    LegalSection {
        heading: "2. License & Permitted Use",
        paragraphs: &[
            "Clipvaz is licensed under the GNU Affero General Public License v3.0 (AGPL-3.0-only). You may run, study, share, and modify the software under the terms of the AGPL v3 license accompanying this distribution.",
            "In addition to the license terms, you agree to use Clipvaz in compliance with applicable laws and your organization's security policies.",
        ],
    },
    LegalSection {
        heading: "3. User Responsibility & Sensitive Data",
        paragraphs: &[
            "You are responsible for managing excluded apps, reviewing sensitive-item warnings, and verifying the target application before pasting—especially in terminals, elevated windows, or shared screens.",
            "Do not use optional AI features or external links to transmit confidential data unless you are authorized to share that content with the destination service.",
        ],
    },
    LegalSection {
        heading: "4. Optional Third-Party Services & Content",
        paragraphs: &[
            "Optional AI endpoints, Hugging Face model downloads, OpenPhish/URLhaus feeds, Frankfurter exchange rates, and external websites opened via Open Link or Open Source are operated by independent third parties under their own terms and privacy policies. Clipvaz Project is not responsible for third-party availability, accuracy, or data practices.",
        ],
    },
    LegalSection {
        heading: "5. LAN Share & Local Network Notice",
        paragraphs: &[
            "LAN QR Share uses unencrypted local http:// traffic protected by a short-lived 128-bit token (180-second TTL). Use it only on trusted private networks and avoid sharing sensitive items over public Wi-Fi.",
        ],
    },
    LegalSection {
        heading: "6. File Conversions & Pre-Release Features",
        paragraphs: &[
            "PDF compression, OCR, media conversion, and smart transformations generate separate output files or clipboard previews. Always verify output accuracy and fidelity before deleting or replacing original files.",
        ],
    },
    LegalSection {
        heading: "7. Disclaimer of Warranties & Limitation of Liability",
        paragraphs: &[
            "CLIPVAZ IS PROVIDED \"AS IS\" AND \"AS AVAILABLE\" WITHOUT WARRANTIES OF ANY KIND, EXPRESS OR IMPLIED, INCLUDING MERCHANTABILITY, FITNESS FOR A PARTICULAR PURPOSE, OR NON-INFRINGEMENT.",
            "Clipvaz Project does not guarantee uninterrupted clipboard capture, zero false positives/negatives in sensitive detection, or physical flash/SSD erasure. To the maximum extent permitted by law, Clipvaz Project is not liable for indirect, incidental, special, or consequential damages arising from use of the software.",
        ],
    },
    LegalSection {
        heading: "8. Changes & Termination",
        paragraphs: &[
            "These terms may be updated in future releases; updated terms appear inside Settings > Legal & About. You may stop using Clipvaz and remove its registry entries and local files at any time.",
        ],
    },
];

pub const fn legal_doc_title(kind: LegalDocKind) -> &'static str {
    match kind {
        LegalDocKind::PrivacyPolicy => "Privacy Policy",
        LegalDocKind::Terms => "Terms & Conditions",
    }
}

pub const fn legal_doc_sections(kind: LegalDocKind) -> &'static [LegalSection] {
    match kind {
        LegalDocKind::PrivacyPolicy => PRIVACY_SECTIONS,
        LegalDocKind::Terms => TERMS_SECTIONS,
    }
}

/// Renders the complete legal document as clean plain English text for copying or export.
pub fn render_legal_plain_text(kind: LegalDocKind) -> String {
    let mut out = format!(
        "Clipvaz — {}\nVersion: {} | Effective: {} | Publisher: {}\n",
        legal_doc_title(kind),
        LEGAL_APP_VERSION,
        LEGAL_EFFECTIVE_DATE,
        LEGAL_PUBLISHER
    );
    for section in legal_doc_sections(kind) {
        out.push('\n');
        out.push_str(section.heading);
        out.push('\n');
        for p in section.paragraphs {
            out.push_str(p);
            out.push('\n');
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legal_docs_contain_factual_disclosures_and_no_false_claims() {
        for kind in [LegalDocKind::PrivacyPolicy, LegalDocKind::Terms] {
            let text = render_legal_plain_text(kind);
            assert!(text.contains(legal_doc_title(kind)));
            assert!(text.contains(LEGAL_EFFECTIVE_DATE));
            assert!(text.contains(LEGAL_APP_VERSION));
            for sec in legal_doc_sections(kind) {
                assert!(!sec.heading.is_empty());
                assert!(!sec.paragraphs.is_empty());
            }
            assert!(!text.contains("Google Analytics"));
            assert!(!text.contains("Credential Manager"));
            assert!(!text.contains("military-grade"));
        }

        let privacy = render_legal_plain_text(LegalDocKind::PrivacyPolicy);
        for required in [
            "%LOCALAPPDATA%\\Clipvaz\\",
            "AES-256-GCM",
            "DPAPI",
            "secure_delete=ON",
            "RAM-only",
            "180-second TTL",
            "http://",
        ] {
            assert!(privacy.contains(required), "missing disclosure: {required}");
        }

        let terms = render_legal_plain_text(LegalDocKind::Terms);
        assert!(terms.contains("\"AS IS\""));
        assert!(terms.contains("http://"));
    }
}
