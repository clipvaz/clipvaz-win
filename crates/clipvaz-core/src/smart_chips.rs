//! Pure, bounded Smart Chips engine (zero external crates, zero UI/Win32 dependencies):
//! 1. **Smart Grab Chips**: Extracts unique URLs, currency amounts, emails, phones (`08xx`/`+62`),
//!    structured pattern codes (`INV-2026-0042`), and validated custom patterns from text (capped at 64 KiB).
//! 2. **Contextual Insight & Action Chips**: Hidden chars (`NBSP`/`ZWSP`/`BOM`/CRLF), terminal
//!    multi-line `Safe 1-Line`, QR on images, TSV/CSV `Table`, and live value previews (math/color/timestamp).
//! 3. **Target-Aware Recommended Chips**: Time-decayed frecency (`count × decay`) per target app
//!    (max 3 chips, 0 when none qualify, never reorders main `1..=9` chronological list).

use crate::context_menu::url_has_tracking_params;
use crate::rich_preview::{csv_dimensions, evaluate_math_preview};
use crate::rich_table::detect_tsv_table;
use crate::role_tools::nearest_tailwind_color;
use crate::smart_content::{SmartKind, detect_smart_kind};

/// Maximum UTF-8 byte window scanned by entity extractors (prevents CPU stutter on multi-MB logs).
pub const MAX_SMART_SCAN_BYTES: usize = 64 * 1024;
/// Minimum text length (chars) before Smart Grab entity extraction activates.
pub const MIN_SMART_GRAB_CHARS: usize = 40;
/// Maximum Smart Grab chips shown inline on a selected/hovered row (remaining shown in Expand Drawer).
pub const MAX_INLINE_GRAB_CHIPS: usize = 5;
/// Maximum Smart Grab chips stored per clip for the Expand Drawer.
pub const MAX_DRAWER_GRAB_CHIPS: usize = 16;
/// Maximum Target-Aware Recommended chips shown in the thin top strip.
pub const MAX_RECOMMENDED_CHIPS: usize = 3;

/// Visual & semantic kind of an extracted Smart Grab entity.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GrabChipKind {
    Url,
    Currency,
    Email,
    Phone,
    Unit,
    CodePattern,
    CustomPattern,
}

impl GrabChipKind {
    pub const fn icon(self) -> &'static str {
        match self {
            Self::Url => "\u{E71B}",
            Self::Currency => "\u{E8C7}",
            Self::Email => "\u{E715}",
            Self::Phone => "\u{E717}",
            Self::Unit => "\u{E8EF}",
            Self::CodePattern => "\u{E8EC}",
            Self::CustomPattern => "\u{E943}",
        }
    }
}

/// Secondary action supported on right-click or `Shift+Click` of a Smart Chip.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChipSecondaryAction {
    CopyOnly,
    OpenUrl,
    OpenWhatsApp,
}

/// A single extracted Smart Grab entity chip.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SmartGrabChip {
    pub kind: GrabChipKind,
    /// Compact display label (truncated cleanly for chip rendering).
    pub label: String,
    /// Full exact value pasted/copied on click.
    pub value: String,
    /// True if URL contains tracking parameters (`utm_*`, `fbclid`, etc.).
    pub has_tracking: bool,
    pub secondary: ChipSecondaryAction,
}

impl SmartGrabChip {
    /// Returns the Segoe Fluent Icons glyph for this chip's entity type.
    pub const fn icon(&self) -> &'static str {
        self.kind.icon()
    }
}

/// Action triggered when clicking a Contextual Insight & Action Chip.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ContextualChipAction {
    StripHiddenChars,
    SafePasteOneLine,
    ScanQr,
    TableToMarkdown,
    PasteValue(String),
}

/// A contextual 1-click insight or action chip for a clip.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContextualChip {
    pub icon: &'static str,
    pub label: String,
    pub action: ContextualChipAction,
    pub is_warning: bool,
}

/// Minimal clip kind needed by the pure core resolver.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SmartClipKind {
    Text,
    RichText,
    Table,
    Image,
    FileList,
}

/// Complete resolved Smart Chips bundle for a single clip (suitable for caching per `clip_id`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ClipSmartChips {
    pub grab: Vec<SmartGrabChip>,
    pub contextual: Vec<ContextualChip>,
    pub hidden_chars_count: usize,
}

impl ClipSmartChips {
    pub fn total_count(&self) -> usize {
        self.grab.len() + self.contextual.len()
    }
}

/// Safe, linear-time custom pattern rule validated before use (never panics or ReDoS).
/// Supports simple literal or bounded wildcard/character-class prefix patterns:
/// - `[A-Z]`, `[0-9]`, `\d`, literal chars, `{n}` or `{n,m}` counts (max 64 pattern chars).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CustomChipRule {
    pub name: String,
    pub pattern: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Atom {
    Literal(char),
    Digit,
    Upper,
    AlphaNum,
    AnyWord,
}

#[derive(Debug, Clone, Copy)]
struct CompiledToken {
    atom: Atom,
    min: usize,
    max: usize,
}

/// Validates a custom Smart Chip pattern safely. Returns `Err` on invalid syntax without panicking.
pub fn validate_custom_pattern(pattern: &str) -> Result<(), &'static str> {
    compile_simple_pattern(pattern).map(|_| ())
}

fn compile_simple_pattern(pattern: &str) -> Result<Vec<CompiledToken>, &'static str> {
    let trimmed = pattern.trim();
    if trimmed.is_empty() || trimmed.len() > 64 {
        return Err("Custom pattern must be 1–64 characters");
    }
    let chars: Vec<char> = trimmed.chars().collect();
    let mut i = 0;
    let mut tokens = Vec::new();
    while i < chars.len() {
        let atom = match chars[i] {
            '\\' => {
                i += 1;
                if i >= chars.len() {
                    return Err("Trailing backslash in custom pattern");
                }
                match chars[i] {
                    'd' => Atom::Digit,
                    'w' => Atom::AnyWord,
                    c => Atom::Literal(c),
                }
            }
            '[' => {
                let start = i + 1;
                let mut end = start;
                while end < chars.len() && chars[end] != ']' {
                    end += 1;
                }
                if end >= chars.len() {
                    return Err("Unclosed '[' in custom pattern");
                }
                let class: String = chars[start..end].iter().collect();
                i = end;
                match class.as_str() {
                    "0-9" => Atom::Digit,
                    "A-Z" => Atom::Upper,
                    "A-Z0-9" | "0-9A-Z" => Atom::AlphaNum,
                    _ => return Err("Supported classes: [0-9], [A-Z], [A-Z0-9]"),
                }
            }
            ']' | '{' | '}' | '*' | '+' | '?' => {
                return Err("Unexpected quantifier or bracket in custom pattern");
            }
            c => Atom::Literal(c),
        };
        i += 1;
        let (min, max) = if i < chars.len() && chars[i] == '{' {
            let start = i + 1;
            let mut end = start;
            while end < chars.len() && chars[end] != '}' {
                end += 1;
            }
            if end >= chars.len() {
                return Err("Unclosed '{' quantifier in custom pattern");
            }
            let spec: String = chars[start..end].iter().collect();
            i = end + 1;
            if let Some((a, b)) = spec.split_once(',') {
                let lo: usize = a.parse().map_err(|_| "Invalid quantifier min")?;
                let hi: usize = b.parse().map_err(|_| "Invalid quantifier max")?;
                if lo == 0 || hi < lo || hi > 24 {
                    return Err("Quantifier range must be 1..=24");
                }
                (lo, hi)
            } else {
                let n: usize = spec.parse().map_err(|_| "Invalid quantifier count")?;
                if n == 0 || n > 24 {
                    return Err("Quantifier count must be 1..=24");
                }
                (n, n)
            }
        } else if i < chars.len() && chars[i] == '+' {
            i += 1;
            (1, 16)
        } else {
            (1, 1)
        };
        tokens.push(CompiledToken { atom, min, max });
    }
    if tokens.is_empty() {
        return Err("Empty custom pattern");
    }
    Ok(tokens)
}

fn atom_matches(atom: Atom, c: char) -> bool {
    match atom {
        Atom::Literal(lit) => c == lit,
        Atom::Digit => c.is_ascii_digit(),
        Atom::Upper => c.is_ascii_uppercase(),
        Atom::AlphaNum => c.is_ascii_uppercase() || c.is_ascii_digit(),
        Atom::AnyWord => c.is_ascii_alphanumeric() || c == '_' || c == '-',
    }
}

fn match_compiled_at(tokens: &[CompiledToken], chars: &[char], start: usize) -> Option<usize> {
    fn step(tokens: &[CompiledToken], chars: &[char], ti: usize, ci: usize) -> Option<usize> {
        if ti == tokens.len() {
            return Some(ci);
        }
        let tok = tokens[ti];
        let mut count = 0usize;
        while count < tok.max
            && ci + count < chars.len()
            && atom_matches(tok.atom, chars[ci + count])
        {
            count += 1;
        }
        // Greedy with bounded backtrack (max width <= 24, guaranteed linear-time).
        for take in (tok.min..=count).rev() {
            if let Some(end) = step(tokens, chars, ti + 1, ci + take) {
                return Some(end);
            }
        }
        None
    }
    step(tokens, chars, 0, start)
}

/// Counts invisible/problematic characters in a single fast `char` pass:
/// Counts genuinely invisible/problematic characters (`NBSP`, `NNBSP`, `ZWSP`, `ZWNJ`, `BOM`,
/// `Soft Hyphen`, and Bidi controls `U+202A..=202E`, `U+2066..=2069`).
/// Normal spaces, tabs, Windows CRLF (`\r\n`), smart quotes, and emoji ZWJ are NOT flagged.
pub fn count_hidden_chars(text: &str) -> usize {
    let slice = bounded_utf8_prefix(text, MAX_SMART_SCAN_BYTES);
    slice
        .chars()
        .filter(|&c| {
            matches!(
                c,
                '\u{00A0}'
                    | '\u{202F}'
                    | '\u{200B}'
                    | '\u{200C}'
                    | '\u{FEFF}'
                    | '\u{00AD}'
                    | '\u{202A}'..='\u{202E}'
                    | '\u{2066}'..='\u{2069}'
            )
        })
        .count()
}

/// Strips genuinely invisible/problematic characters in a single pass:
/// `NBSP`/`NNBSP` -> `' '`, removes `ZWSP`/`ZWNJ`/`BOM`/`Soft Hyphen`/Bidi controls.
/// Preserves normal spaces, tabs, line endings, quotes, and emoji sequences.
pub fn strip_hidden_chars(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '\u{00A0}' | '\u{202F}' => out.push(' '),
            '\u{200B}'
            | '\u{200C}'
            | '\u{FEFF}'
            | '\u{00AD}'
            | '\u{202A}'..='\u{202E}'
            | '\u{2066}'..='\u{2069}' => {}
            other => out.push(other),
        }
    }
    out
}

pub use crate::bounded_utf8_prefix;

/// Resolves BOTH Smart Grab Chips and Contextual Insight & Action Chips for a clip.
/// Enforces the **Sensitive Data Guard** (`is_sensitive == true` => zero Smart Grab Chips)
/// and the **64 KiB scan limit**.
pub fn resolve_clip_smart_chips(
    kind: SmartClipKind,
    text: &str,
    is_sensitive: bool,
    target_is_terminal: bool,
    custom_rules: &[CustomChipRule],
    qr_detected: Option<&str>,
) -> ClipSmartChips {
    if is_sensitive {
        return ClipSmartChips::default();
    }

    let scan = bounded_utf8_prefix(text, MAX_SMART_SCAN_BYTES);
    let hidden_chars_count = count_hidden_chars(scan);
    let mut contextual = Vec::new();

    // 1. Contextual Insight & Action Chips
    if target_is_terminal
        && matches!(
            kind,
            SmartClipKind::Text | SmartClipKind::RichText | SmartClipKind::Table
        )
        && scan.contains('\n')
    {
        contextual.push(ContextualChip {
            icon: "\u{E756}",
            label: "Safe 1-Line".to_owned(),
            action: ContextualChipAction::SafePasteOneLine,
            is_warning: true,
        });
    }

    if hidden_chars_count > 0
        && matches!(
            kind,
            SmartClipKind::Text | SmartClipKind::RichText | SmartClipKind::Table
        )
    {
        contextual.push(ContextualChip {
            icon: "\u{E7BA}",
            label: if hidden_chars_count == 1 {
                "Clean 1 invisible char".to_owned()
            } else {
                format!("Clean {hidden_chars_count} invisible chars")
            },
            action: ContextualChipAction::StripHiddenChars,
            is_warning: true,
        });
    }

    if kind == SmartClipKind::Image
        && let Some(qr_val) = qr_detected
        && !qr_val.trim().is_empty()
    {
        let preview = truncate_chip_label(qr_val.trim(), 18);
        contextual.push(ContextualChip {
            icon: "\u{ED14}",
            label: format!("QR · {preview}"),
            action: ContextualChipAction::PasteValue(qr_val.to_owned()),
            is_warning: false,
        });
    }

    if matches!(
        kind,
        SmartClipKind::Text | SmartClipKind::RichText | SmartClipKind::Table
    ) {
        if kind == SmartClipKind::Table
            || detect_tsv_table(scan).is_some()
            || csv_dimensions(scan).is_some()
        {
            contextual.push(ContextualChip {
                icon: "\u{E80A}",
                label: "Table → MD".to_owned(),
                action: ContextualChipAction::TableToMarkdown,
                is_warning: false,
            });
        } else if let Some(ans) = evaluate_math_preview(scan) {
            let clean = ans.trim_start_matches("= ").replace(',', "");
            contextual.push(ContextualChip {
                icon: "\u{E8EF}",
                label: ans,
                action: ContextualChipAction::PasteValue(clean),
                is_warning: false,
            });
        } else if let Some(SmartKind::HexColor(rgb)) = detect_smart_kind(scan) {
            let tw = nearest_tailwind_color(rgb);
            contextual.push(ContextualChip {
                icon: "\u{E790}",
                label: tw.to_owned(),
                action: ContextualChipAction::PasteValue(tw.to_owned()),
                is_warning: false,
            });
        } else if let Some(ts_str) = detect_unix_timestamp_chip(scan) {
            contextual.push(ContextualChip {
                icon: "\u{E823}",
                label: ts_str.clone(),
                action: ContextualChipAction::PasteValue(ts_str),
                is_warning: false,
            });
        }
    }

    // 2. Smart Grab Chips (Entity Extraction for longer text clips > 40 chars)
    let grab = if matches!(
        kind,
        SmartClipKind::Text | SmartClipKind::RichText | SmartClipKind::Table
    ) && scan.chars().count() >= MIN_SMART_GRAB_CHARS
    {
        extract_smart_grab_chips(scan, custom_rules)
    } else {
        Vec::new()
    };

    ClipSmartChips {
        grab,
        contextual,
        hidden_chars_count,
    }
}

/// Extracts deduplicated Smart Grab entity chips (URL, Currency, Email, Phone, Code, Custom)
/// from up to 64 KiB of text. Never panics on invalid custom patterns.
pub fn extract_smart_grab_chips(text: &str, custom_rules: &[CustomChipRule]) -> Vec<SmartGrabChip> {
    let scan = bounded_utf8_prefix(text, MAX_SMART_SCAN_BYTES);
    let mut out: Vec<SmartGrabChip> = Vec::new();

    let push_unique = |out: &mut Vec<SmartGrabChip>, chip: SmartGrabChip| {
        if out.len() >= MAX_DRAWER_GRAB_CHIPS {
            return;
        }
        if !out
            .iter()
            .any(|c| c.value.eq_ignore_ascii_case(&chip.value))
        {
            out.push(chip);
        }
    };

    // Pass 1: Token scan for URLs, Emails, Phones, and Pattern Codes (`INV-2026-0042`).
    for raw_tok in scan.split_whitespace() {
        if out.len() >= MAX_DRAWER_GRAB_CHIPS {
            break;
        }
        let tok = raw_tok.trim_matches(|c: char| {
            matches!(
                c,
                '(' | ')' | '[' | ']' | '{' | '}' | '<' | '>' | '"' | '\'' | ',' | ';'
            )
        });
        let tok_clean = tok.trim_end_matches(['.', '!', '?', ':']);
        if tok_clean.is_empty() {
            continue;
        }

        // URL
        if tok_clean.starts_with("https://") || tok_clean.starts_with("http://") {
            if tok_clean.len() > 10 {
                let tracking = url_has_tracking_params(tok_clean);
                let host_preview = compact_url_label(tok_clean);
                push_unique(
                    &mut out,
                    SmartGrabChip {
                        kind: GrabChipKind::Url,
                        label: if tracking {
                            format!("{host_preview} · clean")
                        } else {
                            host_preview
                        },
                        value: tok_clean.to_owned(),
                        has_tracking: tracking,
                        secondary: ChipSecondaryAction::OpenUrl,
                    },
                );
            }
            continue;
        }

        // Email
        if let Some((local, domain)) = tok_clean.split_once('@')
            && !local.is_empty()
            && !domain.is_empty()
            && domain.contains('.')
            && !domain.starts_with('.')
            && !domain.ends_with('.')
            && local
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '+' | '-'))
            && domain
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-'))
        {
            push_unique(
                &mut out,
                SmartGrabChip {
                    kind: GrabChipKind::Email,
                    label: truncate_chip_label(tok_clean, 24),
                    value: tok_clean.to_owned(),
                    has_tracking: false,
                    secondary: ChipSecondaryAction::CopyOnly,
                },
            );
            continue;
        }

        // Local/International Phone (`08xx...`, `+62...`, `628...`)
        if let Some(phone) = extract_phone_token(tok_clean) {
            push_unique(
                &mut out,
                SmartGrabChip {
                    kind: GrabChipKind::Phone,
                    label: phone.clone(),
                    value: phone,
                    has_tracking: false,
                    secondary: ChipSecondaryAction::OpenWhatsApp,
                },
            );
            continue;
        }

        // Structured Code Patterns (`INV-2026-0042`, `ORD-9912`, `TKT-202604`, `AWB-881234`)
        if is_structured_code_token(tok_clean) {
            push_unique(
                &mut out,
                SmartGrabChip {
                    kind: GrabChipKind::CodePattern,
                    label: truncate_chip_label(tok_clean, 22),
                    value: tok_clean.to_owned(),
                    has_tracking: false,
                    secondary: ChipSecondaryAction::CopyOnly,
                },
            );
        }
    }

    // Pass 2: Currency / Nominal extraction (`Rp 150.000`, `Rp1.250.000`, `$1,250.00`, `IDR 500.000`).
    for amount in extract_currency_amounts(scan) {
        push_unique(
            &mut out,
            SmartGrabChip {
                kind: GrabChipKind::Currency,
                label: truncate_chip_label(&amount, 20),
                value: amount,
                has_tracking: false,
                secondary: ChipSecondaryAction::CopyOnly,
            },
        );
    }

    // Pass 2b: High-confidence unit spans (`2.5kg`, `40x30x20cm`, `28 celcius`) skipping Protected Zones.
    if out.len() < MAX_DRAWER_GRAB_CHIPS {
        for span in crate::unit_engine::extract_unit_spans(
            scan,
            crate::unit_engine::UnitContext::default(),
            false,
        ) {
            if out.len() >= MAX_DRAWER_GRAB_CHIPS {
                break;
            }
            push_unique(
                &mut out,
                SmartGrabChip {
                    kind: GrabChipKind::Unit,
                    label: truncate_chip_label(&span.original, 22),
                    value: span.original,
                    has_tracking: false,
                    secondary: ChipSecondaryAction::CopyOnly,
                },
            );
        }
    }

    // Pass 3: User-configured custom patterns (safely compiled; invalid rules skipped without panic).
    if !custom_rules.is_empty() && out.len() < MAX_DRAWER_GRAB_CHIPS {
        let chars: Vec<char> = scan.chars().collect();
        for rule in custom_rules {
            let Ok(compiled) = compile_simple_pattern(&rule.pattern) else {
                continue;
            };
            let mut idx = 0;
            while idx < chars.len() && out.len() < MAX_DRAWER_GRAB_CHIPS {
                let prev_word = idx > 0 && chars[idx - 1].is_ascii_alphanumeric();
                if !prev_word
                    && let Some(end) = match_compiled_at(&compiled, &chars, idx)
                    && end > idx
                {
                    let next_word = end < chars.len() && chars[end].is_ascii_alphanumeric();
                    if !next_word {
                        let val: String = chars[idx..end].iter().collect();
                        push_unique(
                            &mut out,
                            SmartGrabChip {
                                kind: GrabChipKind::CustomPattern,
                                label: truncate_chip_label(&val, 22),
                                value: val,
                                has_tracking: false,
                                secondary: ChipSecondaryAction::CopyOnly,
                            },
                        );
                        idx = end;
                        continue;
                    }
                }
                idx += 1;
            }
        }
    }

    out
}

fn compact_url_label(url: &str) -> String {
    let without_scheme = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))
        .unwrap_or(url);
    let without_www = without_scheme
        .strip_prefix("www.")
        .unwrap_or(without_scheme);
    truncate_chip_label(without_www, 22)
}

fn truncate_chip_label(s: &str, max_chars: usize) -> String {
    let count = s.chars().count();
    if count <= max_chars {
        s.to_owned()
    } else {
        let mut out: String = s.chars().take(max_chars.saturating_sub(1)).collect();
        out.push('…');
        out
    }
}

fn extract_phone_token(tok: &str) -> Option<String> {
    if !tok
        .chars()
        .all(|c| c.is_ascii_digit() || matches!(c, '+' | '-' | ' '))
    {
        return None;
    }
    let digits: String = tok.chars().filter(char::is_ascii_digit).collect();
    if !(10..=14).contains(&digits.len()) {
        return None;
    }
    if tok.starts_with("+62") || digits.starts_with("08") || digits.starts_with("628") {
        Some(tok.to_owned())
    } else {
        None
    }
}

fn is_structured_code_token(tok: &str) -> bool {
    if tok.len() < 6 || tok.len() > 28 {
        return false;
    }
    let Some((prefix, rest)) = tok.split_once('-') else {
        return false;
    };
    if !(2..=6).contains(&prefix.len()) || !prefix.chars().all(|c| c.is_ascii_uppercase()) {
        return false;
    }
    let digit_count = rest.chars().filter(char::is_ascii_digit).count();
    digit_count >= 3
        && rest
            .chars()
            .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '-')
}

fn extract_currency_amounts(scan: &str) -> Vec<String> {
    let mut results = Vec::new();
    let bytes = scan.as_bytes();
    let mut i = 0;
    while i < bytes.len() && results.len() < 8 {
        let rem = &scan[i..];
        let prefix_len = if rem.starts_with("Rp.") {
            3
        } else if rem.starts_with("Rp") || rem.starts_with("RP") {
            2
        } else if rem.starts_with("IDR") || rem.starts_with("USD") || rem.starts_with("EUR") {
            3
        } else if rem.starts_with('$') || rem.starts_with('€') || rem.starts_with('£') {
            rem.chars().next().map_or(1, char::len_utf8)
        } else {
            i += rem.chars().next().map_or(1, char::len_utf8);
            continue;
        };
        // Ensure currency symbol is not inside an alphanumeric identifier (e.g. `myRp100`).
        if i > 0 && bytes[i - 1].is_ascii_alphanumeric() {
            i += prefix_len;
            continue;
        }
        let mut j = i + prefix_len;
        while j < bytes.len() && bytes[j] == b' ' {
            j += 1;
        }
        let num_start = j;
        let mut digit_count = 0usize;
        while j < bytes.len() && (bytes[j].is_ascii_digit() || bytes[j] == b'.' || bytes[j] == b',')
        {
            if bytes[j].is_ascii_digit() {
                digit_count += 1;
            }
            j += 1;
        }
        if digit_count >= 2 {
            let candidate = scan[i..j].trim_end_matches(['.', ',']);
            if !candidate.is_empty() && num_start < j {
                results.push(candidate.to_owned());
            }
            i = j;
        } else {
            i += prefix_len;
        }
    }
    results
}

fn detect_unix_timestamp_chip(s: &str) -> Option<String> {
    let t = s.trim();
    if !(t.len() == 10 || t.len() == 13) || !t.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    let raw: u64 = t.parse().ok()?;
    let secs = if t.len() == 13 { raw / 1000 } else { raw };
    // Reasonable range: 2001-09-09 .. 2100-01-01
    if !(1_000_000_000..=4_102_444_800).contains(&secs) {
        return None;
    }
    Some(crate::dev_tools::format_timestamp_iso_utc(secs))
}

/// Normalizes an Indonesian phone token (`08xx` / `+62...`) into a `https://wa.me/...` URL.
pub fn phone_to_whatsapp_url(phone: &str) -> Option<String> {
    let digits: String = phone.chars().filter(char::is_ascii_digit).collect();
    if digits.len() < 10 {
        return None;
    }
    let normalized = if let Some(rest) = digits.strip_prefix('0') {
        format!("62{rest}")
    } else {
        digits
    };
    Some(format!("https://wa.me/{normalized}"))
}

// ── Target-Aware Recommended Chips (Frecency per Target App) ─────────────────

/// Single frecency entry tracking how often and how recently `clip_id` was pasted into `target_app`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TargetFrecencyEntry {
    pub target_app: String,
    pub clip_id: u64,
    pub use_count: u32,
    pub last_used_ms: i64,
}

/// Lightweight clip summary input for Target-Aware Recommended Chips resolution.
pub struct RecommendedCandidate<'a> {
    pub id: u64,
    pub label: &'a str,
    pub is_sensitive: bool,
}

/// Resolved Target-Aware Recommended chip ready for the top strip.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecommendedChip {
    pub clip_id: u64,
    pub label: String,
}

/// Records a paste of `clip_id` into `target_app` (case-insensitive, bounded to 256 entries).
pub fn record_target_frecency(
    entries: &mut Vec<TargetFrecencyEntry>,
    target_app: &str,
    clip_id: u64,
    now_ms: i64,
) {
    let app = target_app.trim().to_ascii_lowercase();
    if app.is_empty() || clip_id == 0 {
        return;
    }
    if let Some(existing) = entries
        .iter_mut()
        .find(|e| e.target_app == app && e.clip_id == clip_id)
    {
        existing.use_count = existing.use_count.saturating_add(1);
        existing.last_used_ms = now_ms;
    } else {
        entries.push(TargetFrecencyEntry {
            target_app: app,
            clip_id,
            use_count: 1,
            last_used_ms: now_ms,
        });
    }
    if entries.len() > 256 {
        entries.sort_by_key(|e| std::cmp::Reverse(e.last_used_ms));
        entries.truncate(256);
    }
}

/// Computes top `MAX_RECOMMENDED_CHIPS` (max 3) recommended chips for `target_app` using
/// time-decayed frecency (`use_count * 0.5^(age_hours / 72)`).
/// Returns empty `Vec` when no non-sensitive candidate matches (so the UI hides the strip at 0px).
/// Never mutates or reorders the caller's main chronological `1..=9` list.
pub fn resolve_recommended_chips(
    entries: &[TargetFrecencyEntry],
    target_app: &str,
    candidates: &[RecommendedCandidate<'_>],
    now_ms: i64,
) -> Vec<RecommendedChip> {
    let app = target_app.trim().to_ascii_lowercase();
    if app.is_empty() || entries.is_empty() || candidates.is_empty() {
        return Vec::new();
    }
    let mut scored: Vec<(f64, i64, u64, String)> = Vec::new();
    for entry in entries
        .iter()
        .filter(|e| e.target_app == app && e.use_count > 0)
    {
        let Some(cand) = candidates
            .iter()
            .find(|c| c.id == entry.clip_id && !c.is_sensitive)
        else {
            continue;
        };
        let age_ms = (now_ms - entry.last_used_ms).max(0) as f64;
        let age_hours = age_ms / 3_600_000.0;
        let decay = 0.5_f64.powf(age_hours / 72.0);
        let score = f64::from(entry.use_count) * decay;
        if score >= 0.25 {
            let first_line = cand.label.lines().next().unwrap_or("").trim();
            if !first_line.is_empty() {
                scored.push((
                    score,
                    entry.last_used_ms,
                    cand.id,
                    truncate_chip_label(first_line, 24),
                ));
            }
        }
    }
    scored.sort_by(|a, b| {
        b.0.total_cmp(&a.0)
            .then_with(|| b.1.cmp(&a.1))
            .then_with(|| a.2.cmp(&b.2))
    });
    scored
        .into_iter()
        .take(MAX_RECOMMENDED_CHIPS)
        .map(|(_, _, clip_id, label)| RecommendedChip { clip_id, label })
        .collect()
}

/// Serializes frecency entries to a compact TSV string for local persistence.
pub fn serialize_frecency_tsv(entries: &[TargetFrecencyEntry]) -> String {
    let mut out = String::new();
    for e in entries.iter().take(256) {
        let safe_app = e.target_app.replace(['\t', '\r', '\n'], "");
        out.push_str(&format!(
            "{safe_app}\t{}\t{}\t{}\n",
            e.clip_id, e.use_count, e.last_used_ms
        ));
    }
    out
}

/// Parses frecency entries from compact TSV, ignoring malformed lines safely.
pub fn parse_frecency_tsv(raw: &str) -> Vec<TargetFrecencyEntry> {
    let mut out = Vec::new();
    for line in raw.lines().take(256) {
        let mut parts = line.split('\t');
        let Some(app) = parts.next() else {
            continue;
        };
        let Ok(clip_id) = parts.next().unwrap_or("").parse::<u64>() else {
            continue;
        };
        let Ok(use_count) = parts.next().unwrap_or("").parse::<u32>() else {
            continue;
        };
        let Ok(last_used_ms) = parts.next().unwrap_or("").parse::<i64>() else {
            continue;
        };
        if !app.is_empty() && clip_id > 0 && use_count > 0 {
            out.push(TargetFrecencyEntry {
                target_app: app.to_ascii_lowercase(),
                clip_id,
                use_count,
                last_used_ms,
            });
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_and_deduplicates_urls_currency_emails_phones_codes_and_custom_rules() {
        let text = "Halo tim finance, mohon proses invoice INV-2026-0042 dan INV-2026-0042 \
                    sebesar Rp 1.450.000 (atau $95.00). Konfirmasi ke finance@clipvaz.dev atau \
                    WA 081234567890 / +6281234567890. Detail: https://app.clipvaz.dev/pay?utm_source=wa \
                    dan kode tiket PRJ-99812.";
        let rules = vec![CustomChipRule {
            name: "Project".to_owned(),
            pattern: r"PRJ-\d{5}".to_owned(),
        }];
        let chips = resolve_clip_smart_chips(SmartClipKind::Text, text, false, false, &rules, None);

        assert!(
            chips
                .grab
                .iter()
                .any(|c| c.kind == GrabChipKind::Url && c.has_tracking)
        );
        assert!(
            chips
                .grab
                .iter()
                .any(|c| c.kind == GrabChipKind::Currency && c.value == "Rp 1.450.000")
        );
        assert!(
            chips
                .grab
                .iter()
                .any(|c| c.kind == GrabChipKind::Currency && c.value == "$95.00")
        );
        assert!(
            chips
                .grab
                .iter()
                .any(|c| c.kind == GrabChipKind::Email && c.value == "finance@clipvaz.dev")
        );
        assert!(
            chips
                .grab
                .iter()
                .any(|c| c.kind == GrabChipKind::Phone && c.value == "081234567890")
        );
        assert!(
            chips
                .grab
                .iter()
                .any(|c| c.kind == GrabChipKind::CodePattern && c.value == "INV-2026-0042")
        );
        // Deduplication check: INV-2026-0042 appears twice in text, must appear once in chips.
        let inv_count = chips
            .grab
            .iter()
            .filter(|c| c.value == "INV-2026-0042")
            .count();
        assert_eq!(inv_count, 1);

        // Every extracted chip carries its Segoe Fluent icon glyph.
        for chip in &chips.grab {
            assert!(!chip.icon().is_empty());
        }
        assert_eq!(GrabChipKind::Url.icon(), "\u{E71B}");
        assert_eq!(GrabChipKind::Currency.icon(), "\u{E8C7}");
        assert_eq!(GrabChipKind::Email.icon(), "\u{E715}");
        assert_eq!(GrabChipKind::Phone.icon(), "\u{E717}");
        assert_eq!(GrabChipKind::CodePattern.icon(), "\u{E8EC}");
        assert_eq!(GrabChipKind::CustomPattern.icon(), "\u{E943}");
    }

    #[test]
    fn giant_payload_over_64kb_is_bounded_and_fast() {
        let mut giant = String::from("Contact ops@clipvaz.dev for INV-2026-9999 ");
        giant.push_str(&"x".repeat(200_000));
        giant.push_str(" hidden-after-limit@example.com");
        let chips = extract_smart_grab_chips(&giant, &[]);
        assert!(chips.iter().any(|c| c.value == "ops@clipvaz.dev"));
        assert!(
            !chips
                .iter()
                .any(|c| c.value == "hidden-after-limit@example.com"),
            "Scanner must stop at 64 KiB boundary"
        );
    }

    #[test]
    fn sensitive_items_never_expose_smart_grab_chips() {
        let secret = "https://secret.internal/token?a=1 contact admin@corp.dev 081234567890 Rp 500.000 INV-2026-0001";
        let chips = resolve_clip_smart_chips(SmartClipKind::Text, secret, true, true, &[], None);
        assert!(chips.grab.is_empty());
        assert!(chips.contextual.is_empty());
    }

    #[test]
    fn invalid_custom_regex_returns_error_and_never_panics() {
        assert!(validate_custom_pattern("[UNCLOSED").is_err());
        assert!(validate_custom_pattern("ABC{99}").is_err());
        assert!(validate_custom_pattern(r"INV-\d{4}").is_ok());

        let bad_rules = vec![CustomChipRule {
            name: "Broken".to_owned(),
            pattern: "[UNCLOSED{bad".to_owned(),
        }];
        let chips = extract_smart_grab_chips(
            "Long enough text for extraction with email test@clipvaz.dev and broken custom rule",
            &bad_rules,
        );
        assert!(chips.iter().any(|c| c.value == "test@clipvaz.dev"));
    }

    #[test]
    fn contextual_chips_detect_hidden_chars_and_terminal_safety() {
        let text = "echo\u{00A0}hello\nrm -rf /tmp/test";
        let chips = resolve_clip_smart_chips(SmartClipKind::Text, text, false, true, &[], None);
        assert_eq!(chips.hidden_chars_count, 1);
        // Normal Windows CRLF, spaces, tabs, smart quotes & emoji ZWJ must NOT false-trigger.
        assert_eq!(count_hidden_chars("Line 1\r\nLine 2\t“Quoted” 👨‍👩‍👧‍👦"), 0);
        assert_eq!(count_hidden_chars("a\u{200B}b\u{00A0}c"), 2);
        assert_eq!(strip_hidden_chars("a\u{200B}b\u{00A0}c"), "ab c");
        assert!(
            chips
                .contextual
                .iter()
                .any(|c| c.action == ContextualChipAction::SafePasteOneLine)
        );
        assert!(
            chips
                .contextual
                .iter()
                .any(|c| c.action == ContextualChipAction::StripHiddenChars)
        );
        assert_eq!(
            strip_hidden_chars("a\u{200B}\u{00A0}b\u{202F}\u{00AD}\u{202E}\u{201C}hi\u{201D}\r\nc"),
            "a b \u{201C}hi\u{201D}\r\nc"
        );
        assert_eq!(
            count_hidden_chars("a\u{202F}\u{00AD}\u{202E}\u{2066}\u{201C}"),
            4
        );

        // Smart QR chip hides completely on images without QR, and appears only when detected!
        let img_no_qr = resolve_clip_smart_chips(SmartClipKind::Image, "", false, false, &[], None);
        assert!(img_no_qr.contextual.is_empty());
        let img_with_qr = resolve_clip_smart_chips(
            SmartClipKind::Image,
            "",
            false,
            false,
            &[],
            Some("https://clipvaz.dev"),
        );
        assert_eq!(img_with_qr.contextual.len(), 1);
        assert!(img_with_qr.contextual[0].label.starts_with("QR ·"));
    }

    #[test]
    fn target_aware_frecency_ranks_top_3_without_reordering_main_list() {
        let now = 1_700_000_000_000i64;
        let mut entries = Vec::new();
        // Clip 10 used 5 times recently in Code.exe
        for _ in 0..5 {
            record_target_frecency(&mut entries, "Code.exe", 10, now - 60_000);
        }
        // Clip 20 used 3 times recently in Code.exe
        for _ in 0..3 {
            record_target_frecency(&mut entries, "Code.exe", 20, now - 120_000);
        }
        // Clip 30 used 1 time recently in Code.exe
        record_target_frecency(&mut entries, "Code.exe", 30, now - 30_000);
        // Clip 40 used 1 time 10 days ago (lower score)
        record_target_frecency(&mut entries, "Code.exe", 40, now - 10 * 86_400_000);
        // Clip 50 is sensitive (must NEVER be recommended)
        record_target_frecency(&mut entries, "Code.exe", 50, now);

        let main_list = vec![
            RecommendedCandidate {
                id: 40,
                label: "fourth",
                is_sensitive: false,
            },
            RecommendedCandidate {
                id: 30,
                label: "third",
                is_sensitive: false,
            },
            RecommendedCandidate {
                id: 20,
                label: "second",
                is_sensitive: false,
            },
            RecommendedCandidate {
                id: 10,
                label: "first",
                is_sensitive: false,
            },
            RecommendedCandidate {
                id: 50,
                label: "sk-secret",
                is_sensitive: true,
            },
        ];
        let recs = resolve_recommended_chips(&entries, "code.exe", &main_list, now);
        assert_eq!(recs.len(), 3);
        assert_eq!(recs[0].clip_id, 10);
        assert_eq!(recs[1].clip_id, 20);
        assert_eq!(recs[2].clip_id, 30);
        // Main chronological order untouched!
        assert_eq!(main_list[0].id, 40);
        // Unrelated app returns empty -> UI hides strip at 0px height!
        assert!(resolve_recommended_chips(&entries, "notepad.exe", &main_list, now).is_empty());

        // Roundtrip TSV serialization.
        let tsv = serialize_frecency_tsv(&entries);
        let parsed = parse_frecency_tsv(&tsv);
        assert_eq!(parsed.len(), entries.len());
    }
}
