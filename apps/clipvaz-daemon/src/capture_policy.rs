//! Pure clipboard capture privacy policy, self-copy guard, and payload-free counters.
//! Zero Win32 or storage dependencies so every rule is deterministically unit-testable.

use std::sync::atomic::{AtomicU64, Ordering};

/// Bounded enqueue queue depth separating `WM_CLIPBOARDUPDATE` from clipboard reads.
pub const CAPTURE_QUEUE_CAPACITY: usize = 64;

/// Default UTF-16 byte ceiling checked via `GlobalSize` before allocating heap memory.
pub const MAX_TEXT_BYTES: usize = 5 * 1_048_576; // 5 MiB

/// Maximum number of user-configured excluded apps (`P4-06`).
pub const MAX_CUSTOM_BLACKLIST_APPS: usize = 64;

/// Maximum number of user-configured content ignore patterns (Maccy-inspired).
pub const MAX_IGNORE_PATTERNS: usize = 32;

/// Maximum number of user-configured custom ignored clipboard format names.
pub const MAX_IGNORED_FORMATS: usize = 32;

/// Built-in third-party transient clipboard format names ignored before payload reads.
/// Includes both spaced and non-spaced variants used by 1Password / Windows password managers.
pub const DEFAULT_IGNORED_FORMATS: &[&str] = &["Clipboard Viewer Ignore", "ClipboardViewerIgnore"];

/// Maximum bytes of captured text inspected against ignore patterns.
const MAX_PATTERN_SCAN_BYTES: usize = 4096;

/// Built-in password manager, vault, and authenticator apps excluded from capture by default (`P4-01`, `P4-06`).
pub const DEFAULT_EXCLUDED_APPS: &[&str] = &[
    "1password.exe",
    "authy.exe",
    "bitwarden.exe",
    "credentialuibroker.exe",
    "dashlane.exe",
    "enpass.exe",
    "ente_auth.exe",
    "keepass.exe",
    "keepassxc.exe",
    "lastpass.exe",
    "nordpass.exe",
    "proton pass.exe",
    "protonpass.exe",
    "roboform.exe",
    "vaultwarden.exe",
    "winauth.exe",
];

/// Validates and normalizes an executable basename (e.g. `"KeePassXC.exe"` -> `"keepassxc.exe"`).
pub fn normalize_app_exe(raw: &str) -> Option<String> {
    let trimmed = raw.trim().to_ascii_lowercase();
    if trimmed.is_empty() || trimmed.len() > 128 || trimmed.contains(['\\', '/', '\0', '\r', '\n'])
    {
        return None;
    }
    Some(trimmed)
}

/// Validates and normalizes a user-defined ignore pattern (substring or `*` wildcard).
/// Rejects empty, control characters, overlong (>128 chars), or pure wildcard (`*`, `**`) patterns
/// so a user cannot accidentally drop all clipboard captures.
pub fn normalize_ignore_pattern(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.len() > 128
        || trimmed.contains(['\0', '\r', '\n'])
        || trimmed.chars().all(|c| c == '*')
    {
        return None;
    }
    Some(trimmed.to_owned())
}

/// Validates and normalizes a Windows registered clipboard format name to ignore before reading.
pub fn normalize_ignored_format(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 128 || trimmed.contains(['\0', '\r', '\n']) {
        return None;
    }
    Some(trimmed.to_owned())
}

/// Evaluates whether `text` matches a single bounded ignore `pattern` (case-insensitive).
/// - Patterns without `*` match as substring.
/// - Patterns with `*` require all non-empty `*`-separated segments to appear in order (O(N), zero ReDoS).
pub fn matches_ignore_pattern(text: &str, pattern: &str) -> bool {
    let Some(norm_pat) = normalize_ignore_pattern(pattern) else {
        return false;
    };
    let mut scan_end = text.len().min(MAX_PATTERN_SCAN_BYTES);
    while scan_end > 0 && !text.is_char_boundary(scan_end) {
        scan_end -= 1;
    }
    let hay = text[..scan_end].to_lowercase();
    let pat = norm_pat.to_lowercase();

    if !pat.contains('*') {
        return hay.contains(&pat);
    }

    let mut remaining = hay.as_str();
    let mut matched_any = false;
    for part in pat.split('*').filter(|p| !p.is_empty()) {
        matched_any = true;
        let Some(pos) = remaining.find(part) else {
            return false;
        };
        remaining = &remaining[pos + part.len()..];
    }
    matched_any
}

/// Returns `true` if `title` indicates a browser private/incognito window.
/// Uses suffix/delimiter matching to avoid false positives on regular files like `private_notes.md`.
pub fn is_incognito_window_title(title: &str) -> bool {
    let clean = title
        .replace(['\u{200b}', '\u{feff}'], "")
        .trim()
        .to_ascii_lowercase();
    if clean.is_empty() {
        return false;
    }
    const MARKERS: &[&str] = &[
        " - inprivate",
        " — inprivate",
        "[inprivate]",
        "(inprivate)",
        " - incognito",
        " — incognito",
        "(incognito)",
        "[incognito]",
        " — private browsing",
        " - private browsing",
        " - mozilla firefox private browsing",
        " — mozilla firefox private browsing",
        " - tor browser",
        " — tor browser",
        " - mode penyamaran",
        " - penelusuran pribadi",
    ];
    MARKERS
        .iter()
        .any(|m| clean.ends_with(m) || clean.contains(m))
        || matches!(
            clean.as_str(),
            "inprivate"
                | "incognito"
                | "private browsing"
                | "new incognito tab"
                | "new inprivate tab"
        )
}

/// Sanitizes a captured source window title for display and search (`<= 80` chars, control chars stripped,
/// common browser/editor app suffixes removed because the app icon is already rendered).
pub fn sanitize_source_title(raw: &str, _app_exe_lower: Option<&str>) -> Option<String> {
    let no_zw: String = raw
        .chars()
        .filter(|&c| !c.is_control() && c != '\u{200b}' && c != '\u{feff}')
        .collect();
    let collapsed = no_zw.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.is_empty() {
        return None;
    }
    const SUFFIXES: &[&str] = &[
        " - Google Chrome",
        " - Microsoft Edge",
        " — Mozilla Firefox",
        " - Mozilla Firefox",
        " - Brave",
        " - Vivaldi",
        " - Opera",
        " - Arc",
        " - Visual Studio Code",
        " - Cursor",
        " - Notepad",
        " - Windows Terminal",
    ];
    let mut trimmed = collapsed.as_str();
    for sfx in SUFFIXES {
        if let Some(stripped) = trimmed.strip_suffix(sfx) {
            let s = stripped.trim();
            if !s.is_empty() {
                trimmed = s;
                break;
            }
        }
    }
    let out: String = trimmed.chars().take(80).collect();
    let out = out.trim().to_owned();
    (!out.is_empty()).then_some(out)
}

/// Returns `true` if `formats` contains the built-in logical `"Image"` skip sentinel.
pub fn should_skip_image_formats(formats: &[String]) -> bool {
    formats.iter().any(|f| f.eq_ignore_ascii_case("image"))
}

/// Returns `true` if `text` matches any configured ignore pattern.
pub fn should_ignore_text_content(text: &str, patterns: &[String]) -> bool {
    patterns.iter().any(|p| matches_ignore_pattern(text, p))
}

const SELF_COPY_RING_LEN: usize = 8;

/// Privacy exclusion verdict for a single clipboard sequence (`AC-03.9`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExclusionDecision {
    Allow,
    DenyExcluded,
    DenyIndeterminate,
}

/// Source facts gathered for a single clipboard sequence.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceFacts {
    /// True only if sequence stayed unchanged across ownership + flag reads and
    /// registered privacy format lookup succeeded.
    pub owner_verified_same_seq: bool,
    /// True if `ExcludeClipboardContentFromMonitorProcessing` is present.
    pub exclude_from_monitor_present: bool,
    /// `None` = format absent; `Some(Ok(v))` = parsed DWORD; `Some(Err(()))` = present but unreadable.
    pub can_include_in_history: Option<Result<u32, ()>>,
    /// Lowercased executable basename if resolved; `None` is allowed when exclusion is verified.
    pub app_exe_lower: Option<String>,
}

/// Evaluates exclusion fail-closed: indeterminate/conflicting facts discard the payload.
pub fn evaluate_exclusion(facts: &SourceFacts, blacklist_lower: &[&str]) -> ExclusionDecision {
    if !facts.owner_verified_same_seq {
        return ExclusionDecision::DenyIndeterminate;
    }
    if facts.exclude_from_monitor_present {
        return ExclusionDecision::DenyExcluded;
    }
    match facts.can_include_in_history {
        Some(Err(())) => return ExclusionDecision::DenyIndeterminate,
        Some(Ok(0)) => return ExclusionDecision::DenyExcluded,
        Some(Ok(_)) | None => {}
    }
    if let Some(app) = facts.app_exe_lower.as_deref()
        && blacklist_lower.contains(&app)
    {
        return ExclusionDecision::DenyExcluded;
    }
    ExclusionDecision::Allow
}

/// Fixed-size ring suppressing recent internal clipboard writes (`NEG-24`).
/// Stores sequences only (never payload content) so an identical external copy
/// arriving with a new sequence is still captured.
#[derive(Debug, Default)]
pub struct SelfCopyRing {
    seqs: [u32; SELF_COPY_RING_LEN],
    cursor: usize,
}

impl SelfCopyRing {
    pub fn record(&mut self, sequence: u32) {
        if sequence == 0 {
            return;
        }
        self.seqs[self.cursor] = sequence;
        self.cursor = (self.cursor + 1) % SELF_COPY_RING_LEN;
    }

    pub fn contains(&self, sequence: u32) -> bool {
        sequence != 0 && self.seqs.contains(&sequence)
    }
}

/// Payload-free diagnostic counters (`NFR-07`). Never store clipboard text or paths.
#[derive(Debug, Default)]
pub struct CaptureCounters {
    pub enqueued: AtomicU64,
    pub dropped_disabled: AtomicU64,
    pub dropped_queue_full: AtomicU64,
    pub dropped_duplicate_seq: AtomicU64,
    pub dropped_self_copy: AtomicU64,
    pub dropped_excluded: AtomicU64,
    pub dropped_ignored_format: AtomicU64,
    pub dropped_ignored_pattern: AtomicU64,
    pub dropped_ignored_once: AtomicU64,
    pub dropped_indeterminate: AtomicU64,
    pub dropped_oversized: AtomicU64,
    pub dropped_race_seq_changed: AtomicU64,
    pub committed: AtomicU64,
    pub deduplicated: AtomicU64,
}

impl CaptureCounters {
    pub fn inc(counter: &AtomicU64) {
        counter.fetch_add(1, Ordering::Relaxed);
    }

    pub fn snapshot_summary(&self) -> String {
        format!(
            "committed={} deduplicated={} enqueued={} dropped_full={} dropped_excluded={} dropped_ignored_format={} dropped_ignored_pattern={} dropped_ignored_once={} dropped_indeterminate={} dropped_oversized={} dropped_race={}",
            self.committed.load(Ordering::Relaxed),
            self.deduplicated.load(Ordering::Relaxed),
            self.enqueued.load(Ordering::Relaxed),
            self.dropped_queue_full.load(Ordering::Relaxed),
            self.dropped_excluded.load(Ordering::Relaxed),
            self.dropped_ignored_format.load(Ordering::Relaxed),
            self.dropped_ignored_pattern.load(Ordering::Relaxed),
            self.dropped_ignored_once.load(Ordering::Relaxed),
            self.dropped_indeterminate.load(Ordering::Relaxed),
            self.dropped_oversized.load(Ordering::Relaxed),
            self.dropped_race_seq_changed.load(Ordering::Relaxed),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn clean_facts(app: Option<&str>) -> SourceFacts {
        SourceFacts {
            owner_verified_same_seq: true,
            exclude_from_monitor_present: false,
            can_include_in_history: None,
            app_exe_lower: app.map(str::to_owned),
        }
    }

    #[test]
    fn exclude_flags_and_blacklist_deny_without_affecting_later_allow() {
        let mut monitor = clean_facts(Some("notepad.exe"));
        monitor.exclude_from_monitor_present = true;
        assert_eq!(
            evaluate_exclusion(&monitor, &[]),
            ExclusionDecision::DenyExcluded
        );

        let mut opt_out = clean_facts(Some("notepad.exe"));
        opt_out.can_include_in_history = Some(Ok(0));
        assert_eq!(
            evaluate_exclusion(&opt_out, &[]),
            ExclusionDecision::DenyExcluded
        );

        let blacklisted = clean_facts(Some("keepass.exe"));
        assert_eq!(
            evaluate_exclusion(&blacklisted, &["keepass.exe"]),
            ExclusionDecision::DenyExcluded
        );

        // Next clean update continues normally.
        let ok = clean_facts(Some("notepad.exe"));
        assert_eq!(
            evaluate_exclusion(&ok, &["keepass.exe"]),
            ExclusionDecision::Allow
        );
    }

    #[test]
    fn indeterminate_metadata_fails_closed_while_missing_app_name_allows_when_verified() {
        let mut raced = clean_facts(Some("notepad.exe"));
        raced.owner_verified_same_seq = false;
        assert_eq!(
            evaluate_exclusion(&raced, &[]),
            ExclusionDecision::DenyIndeterminate
        );

        let mut corrupt_flag = clean_facts(Some("notepad.exe"));
        corrupt_flag.can_include_in_history = Some(Err(()));
        assert_eq!(
            evaluate_exclusion(&corrupt_flag, &[]),
            ExclusionDecision::DenyIndeterminate
        );

        // App name unavailable, yet exclusion was independently established for same sequence.
        let unknown_app = clean_facts(None);
        assert_eq!(
            evaluate_exclusion(&unknown_app, &["keepass.exe"]),
            ExclusionDecision::Allow
        );
    }

    #[test]
    fn self_copy_ring_suppresses_two_internal_writes_and_allows_external_copy() {
        let mut ring = SelfCopyRing::default();
        ring.record(101);
        ring.record(102);
        assert!(ring.contains(101));
        assert!(ring.contains(102));
        // Subsequent external copy arrives with a new sequence number and must NOT be suppressed.
        assert!(!ring.contains(103));
        assert!(!ring.contains(0));
    }

    #[test]
    fn ignore_patterns_and_formats_validate_bounds_and_match_safely() {
        assert!(normalize_ignore_pattern("").is_none());
        assert!(normalize_ignore_pattern("***").is_none());
        assert!(normalize_ignore_pattern("line1\nline2").is_none());
        assert_eq!(
            normalize_ignore_pattern("  SECRET_*_KEY  ").as_deref(),
            Some("SECRET_*_KEY")
        );

        assert!(normalize_ignored_format("").is_none());
        assert!(normalize_ignored_format("bad\0fmt").is_none());
        assert_eq!(
            normalize_ignored_format("  Clipboard Viewer Ignore ").as_deref(),
            Some("Clipboard Viewer Ignore")
        );

        let patterns = vec!["SECRET_*_KEY".to_owned(), "internal-token:".to_owned()];
        assert!(should_ignore_text_content(
            "prefix secret_999_key suffix",
            &patterns
        ));
        assert!(should_ignore_text_content(
            "INTERNAL-TOKEN: abc123",
            &patterns
        ));
        assert!(!should_ignore_text_content(
            "normal clipboard text",
            &patterns
        ));
    }

    #[test]
    fn privacy_filter_wildcard_presets_match_secrets_not_prose() {
        let token_pats: Vec<String> = [
            "sk-proj-*",
            "sk-ant-*",
            "sk_live_*",
            "api_key*",
            "api-key*",
            "bearer *",
        ]
        .into_iter()
        .map(str::to_owned)
        .collect();
        let pw_pats: Vec<String> = ["password=*", "password:*"]
            .into_iter()
            .map(str::to_owned)
            .collect();

        assert!(should_ignore_text_content(
            "sk-proj-1234567890",
            &token_pats
        ));
        assert!(should_ignore_text_content(
            "sk-ant-api03-abcdef",
            &token_pats
        ));
        assert!(should_ignore_text_content("sk_live_abc123", &token_pats));
        assert!(should_ignore_text_content("API_KEY=xyz", &token_pats));
        assert!(should_ignore_text_content("api-key: xyz", &token_pats));
        assert!(should_ignore_text_content("Bearer eyJhbGciOi", &token_pats));
        assert!(!should_ignore_text_content(
            "buy a desk-lamp and task-list today",
            &token_pats
        ));

        assert!(should_ignore_text_content("password=hunter2", &pw_pats));
        assert!(should_ignore_text_content("Password: mysecret", &pw_pats));
        assert!(!should_ignore_text_content(
            "Forgot your password?",
            &pw_pats
        ));

        assert!(should_skip_image_formats(&["Image".to_owned()]));
        assert!(should_skip_image_formats(&["image".to_owned()]));
        assert!(!should_skip_image_formats(&[
            "ClipboardViewerIgnore".to_owned()
        ]));
    }

    #[test]
    fn incognito_and_source_title_sanitization() {
        assert!(is_incognito_window_title(
            "Search - Google Chrome - Incognito"
        ));
        assert!(is_incognito_window_title(
            "Portal — Mozilla Firefox Private Browsing"
        ));
        assert!(is_incognito_window_title("Bank\u{200b} - InPrivate"));
        assert!(is_incognito_window_title("New Incognito Tab"));
        assert!(!is_incognito_window_title(
            "private_notes.md - Visual Studio Code"
        ));
        assert!(!is_incognito_window_title(
            "Public Invoice #402 - Google Chrome"
        ));

        assert_eq!(
            sanitize_source_title("Invoice #402 - Google Chrome", Some("chrome.exe")).as_deref(),
            Some("Invoice #402")
        );
        assert_eq!(
            sanitize_source_title(
                "Docs\u{200b}  \n  Page - Microsoft\u{200b} Edge",
                Some("msedge.exe")
            )
            .as_deref(),
            Some("Docs Page")
        );
        assert_eq!(sanitize_source_title("   \n\t  ", None), None);
        let long = "A".repeat(120);
        assert_eq!(
            sanitize_source_title(&long, None).unwrap().chars().count(),
            80
        );
    }
}
