//! Canonical Base-Unit, Number & Action Conversion Engine (pure Rust, zero external crates).
//!
//! Design guarantees:
//! - Canonical pivot pipeline (`Linear`, `Affine` Kelvin, `Contextual` CSS/DPI) — zero N×N tables.
//! - Anti-Miss: casual plain-text normalizer (`36.5c`, `30 celcius`, `m2`, `½`, ranges `20-25c`,
//!   compound units `5' 11"`, `2h 30m`, `1 kg 500 g`, `1 1/2 cup`, locale ID/US numbers).
//! - Anti-False-Detection: Protected Zones masker (URL, email, path, `#hex`, `0x`, semver, dates,
//!   IP, UUID, SKU/identifiers), Two-Tier confidence gate (Standalone vs Long-Text), `5k` != Kelvin,
//!   `ons` (100 g ID) != `oz` (28.35 g US), case-sensitive `Mbps` != `MB/s`, and `is_sensitive` kill-switch.
//! - Safe UTF-8 multi-span replacement in reverse byte order with `is_char_boundary` checks.

use std::cmp::Reverse;

/// Maximum text prefix scanned by the long-text unit extractor (64 KiB).
pub const MAX_UNIT_SCAN_BYTES: usize = 64 * 1024;
/// Maximum bytes/chars allowed for Tier A standalone conversion.
pub const MAX_STANDALONE_LEN: usize = 64;

/// Contextual conversion parameters for CSS typography and print DPI conversions.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct UnitContext {
    pub root_px: f64,
    pub viewport_w: f64,
    pub viewport_h: f64,
    pub dpi: f64,
}

impl Default for UnitContext {
    fn default() -> Self {
        Self {
            root_px: 16.0,
            viewport_w: 1440.0,
            viewport_h: 900.0,
            dpi: 96.0,
        }
    }
}

/// Canonical unit/number dimension.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum UnitDimension {
    Number,
    Temperature,
    Mass,
    Length,
    Area,
    Volume,
    Dimension2D,
    Dimension3D,
    Css,
    DataSize,
    Bandwidth,
    Duration,
    FrameRate,
    Speed,
    Angle,
    Energy,
    Power,
    Pressure,
    Gps,
}

impl UnitDimension {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Number => "Number",
            Self::Temperature => "Temperature",
            Self::Mass => "Mass",
            Self::Length => "Length",
            Self::Area => "Area",
            Self::Volume => "Volume",
            Self::Dimension2D => "2D Size",
            Self::Dimension3D => "3D Size",
            Self::Css => "CSS / Print",
            Self::DataSize => "Storage",
            Self::Bandwidth => "Bandwidth",
            Self::Duration => "Duration",
            Self::FrameRate => "Frame Rate",
            Self::Speed => "Speed",
            Self::Angle => "Angle",
            Self::Energy => "Energy",
            Self::Power => "Power",
            Self::Pressure => "Pressure",
            Self::Gps => "GPS",
        }
    }
}

/// Measurement system tag used for batch `Imperial ↔ Metric` detection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnitSystem {
    Metric,
    Imperial,
    Neutral,
}

/// Single copyable conversion target cell.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConversionItem {
    pub key: String,
    pub label: String,
    pub display: String,
    pub raw_number: String,
    pub copy_value: String,
    pub system: UnitSystem,
}

/// Resolved standalone conversion bundle for subtext, preview card, context menu, and search `=`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConversionBundle {
    pub dimension: UnitDimension,
    pub badge: &'static str,
    pub input_normalized: String,
    pub inline_subtext: String,
    pub targets: Vec<ConversionItem>,
}

/// Extracted high-confidence unit occurrence in long text with exact original UTF-8 byte span.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnitSpan {
    pub start: usize,
    pub end: usize,
    pub original: String,
    pub dimension: UnitDimension,
    pub system: UnitSystem,
    pub primary_target: Option<ConversionItem>,
    pub targets: Vec<ConversionItem>,
}

/// Batch conversion direction when long text has `>= 2` convertible units.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BatchConvertDirection {
    ImperialToMetric,
    MetricToImperial,
}

impl BatchConvertDirection {
    pub const fn label(self) -> &'static str {
        match self {
            Self::ImperialToMetric => "Imperial → Metric",
            Self::MetricToImperial => "Metric → Imperial",
        }
    }
}

/// Result of batch-converting Imperial ↔ Metric units inside long text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BatchConvertResult {
    pub direction: BatchConvertDirection,
    pub count: usize,
    pub converted_text: String,
    pub summary: String,
}

// ── Public Entry Points ──────────────────────────────────────────────────────────────────────

/// Tier A: Standalone conversion (`<= 64 chars`, single line). Accepts casual forms (`36.5c`, `0.25`, `2^10`).
pub fn resolve_standalone_conversion(text: &str, ctx: UnitContext) -> Option<ConversionBundle> {
    let raw = text.trim();
    if raw.is_empty() || raw.len() > MAX_STANDALONE_LEN || raw.contains('\n') {
        return None;
    }
    // Reject obvious protected tokens standalone (`#30c`, `0x30c`, URLs, phones, dates, SKUs).
    if is_standalone_rejected(raw) {
        return None;
    }

    // 1. GPS Decimal <-> DMS
    if let Some(b) = try_convert_gps(raw) {
        return Some(b);
    }
    // 2. Multi-axis 2D / 3D dimensions (`210x297mm`, `40x30x20cm`, `1920x1080px`)
    if let Some(b) = try_convert_dimensions(raw, ctx) {
        return Some(b);
    }
    // 3. Explicit `"X unit to Y unit"` or `"X unit in Y unit"`
    if let Some(b) = try_convert_explicit_query(raw, ctx) {
        return Some(b);
    }
    // 4. Compound units (`5' 11"`, `5 ft 11 in`, `2h 30m`, `1 kg 500 g`, `1 1/2 cup`)
    if let Some(b) = try_convert_compound(raw, ctx) {
        return Some(b);
    }
    // 5. Numeric range (`20-25c`, `20–25°C`, `100-200 g`)
    if let Some(b) = try_convert_range(raw, ctx) {
        return Some(b);
    }
    // 6. Single value + unit (`36.5c`, `30 celcius`, `24px`, `2 ons`, `2 oz`, `150 Mbps`, `120 m2`, `300 K`)
    if let Some(b) = try_convert_single_unit(raw, ctx, true) {
        return Some(b);
    }
    // 7. Number / Proportion / Power / Root / Scientific / Base / Roman / Local Scale (`0.25`, `25%`, `2^10`, `√144`, `5k`, `2 lusin`, `XIV`, `0xff`)
    if let Some(b) = try_convert_number_expr(raw) {
        return Some(b);
    }
    None
}

/// Tier B: Extracts high-confidence unit spans from long text (`<= 64 KB`), skipping all
/// Protected Zones and enforcing strict token boundaries. Returns empty when `is_sensitive`.
pub fn extract_unit_spans(text: &str, ctx: UnitContext, is_sensitive: bool) -> Vec<UnitSpan> {
    if is_sensitive || text.is_empty() {
        return Vec::new();
    }
    let scan = bounded_utf8_prefix(text, MAX_UNIT_SCAN_BYTES);
    let protected = compute_protected_zones(scan);
    let is_protected = |s: usize, e: usize| protected.iter().any(|&(ps, pe)| s < pe && e > ps);

    let mut spans: Vec<UnitSpan> = Vec::new();
    let bytes = scan.as_bytes();
    let mut i = 0usize;

    while i < bytes.len() {
        // Advance to next candidate start (digit, Unicode minus, '-', or Unicode fraction).
        let Some(ch) = scan[i..].chars().next() else {
            break;
        };
        let is_start = ch.is_ascii_digit()
            || matches!(ch, '½' | '¼' | '¾' | '⅓' | '⅔' | '⅛' | '⅜' | '⅝' | '⅞')
            || ((ch == '-' || ch == '−')
                && scan[i + ch.len_utf8()..]
                    .chars()
                    .next()
                    .is_some_and(|n| n.is_ascii_digit()));
        if !is_start {
            i += ch.len_utf8();
            continue;
        }
        // Check left boundary: must not be glued to identifier char / `#` / `_` / letter.
        if i > 0
            && let Some(prev) = scan[..i].chars().next_back()
            && (prev.is_alphanumeric() || matches!(prev, '_' | '#' | '@' | '/'))
        {
            i += ch.len_utf8();
            continue;
        }
        // Skip if inside any protected zone.
        if let Some(&(_, pe)) = protected.iter().find(|&&(ps, pe)| i >= ps && i < pe) {
            i = pe;
            continue;
        }

        // Longest-match window from `i` (max 36 bytes for compounds/dimensions).
        let max_end = scan.floor_char_boundary((i + 36).min(scan.len()));
        let slice = &scan[i..max_end];

        if let Some((consumed, bundle, sys)) = match_high_confidence_prefix(slice, ctx) {
            let end = i + consumed;
            if !is_protected(i, end) && valid_right_boundary(scan, end) {
                let original = scan[i..end].to_owned();
                let primary_target = pick_primary_batch_target(&bundle, sys);
                spans.push(UnitSpan {
                    start: i,
                    end,
                    original,
                    dimension: bundle.dimension,
                    system: sys,
                    primary_target,
                    targets: bundle.targets,
                });
                i = end;
                continue;
            }
        }
        i += ch.len_utf8();
    }

    spans
}

/// Safely replaces a single UTF-8 byte span inside `text`. Returns `None` on invalid boundaries.
pub fn replace_span_in_text(
    text: &str,
    start: usize,
    end: usize,
    replacement: &str,
) -> Option<String> {
    if start > end || end > text.len() {
        return None;
    }
    if !text.is_char_boundary(start) || !text.is_char_boundary(end) {
        return None;
    }
    let mut out = String::with_capacity(text.len() - (end - start) + replacement.len());
    out.push_str(&text[..start]);
    out.push_str(replacement);
    out.push_str(&text[end..]);
    Some(out)
}

/// Batch-converts `>= 2` Imperial → Metric OR `>= 2` Metric → Imperial units in long text.
/// Applies replacements in reverse byte order (`start` descending) with char-boundary validation.
pub fn batch_convert_units_in_text(
    text: &str,
    ctx: UnitContext,
    is_sensitive: bool,
) -> Option<BatchConvertResult> {
    if is_sensitive {
        return None;
    }
    let spans = extract_unit_spans(text, ctx, false);
    let imperial_count = spans
        .iter()
        .filter(|s| s.system == UnitSystem::Imperial && s.primary_target.is_some())
        .count();
    let metric_count = spans
        .iter()
        .filter(|s| s.system == UnitSystem::Metric && s.primary_target.is_some())
        .count();

    let (direction, target_sys) = if imperial_count >= 2 && imperial_count >= metric_count {
        (
            BatchConvertDirection::ImperialToMetric,
            UnitSystem::Imperial,
        )
    } else if metric_count >= 2 {
        (BatchConvertDirection::MetricToImperial, UnitSystem::Metric)
    } else {
        return None;
    };

    let mut edits: Vec<(usize, usize, String)> = spans
        .into_iter()
        .filter(|s| s.system == target_sys)
        .filter_map(|s| {
            let tgt = s.primary_target?;
            Some((s.start, s.end, tgt.copy_value))
        })
        .collect();
    if edits.len() < 2 {
        return None;
    }
    // Reverse byte order guarantees earlier indices never shift and UTF-8 stays intact.
    edits.sort_by_key(|e| Reverse(e.0));
    let mut out = text.to_owned();
    let mut count = 0usize;
    let mut last_start = usize::MAX;
    for (start, end, repl) in edits {
        if end > last_start || !out.is_char_boundary(start) || !out.is_char_boundary(end) {
            continue;
        }
        out.replace_range(start..end, &repl);
        last_start = start;
        count += 1;
    }
    if count < 2 {
        return None;
    }
    Some(BatchConvertResult {
        direction,
        count,
        converted_text: out,
        summary: format!("Convert {count} {}", direction.label()),
    })
}

/// Computes protected byte spans (URLs, emails, paths, hex colors, hex literals, versions,
/// ISO dates, times, IPv4, UUIDs, SKU/invoice/model codes) skipped by long-text scanning.
pub fn compute_protected_zones(text: &str) -> Vec<(usize, usize)> {
    let mut zones: Vec<(usize, usize)> = Vec::new();
    let bytes = text.as_bytes();
    let len = bytes.len();
    let mut i = 0;

    while i < len {
        // 1. URLs (`https://`, `http://`, `ftp://`, `mailto:`, `www.`)
        let rest = &text[i..];
        if rest.starts_with("https://")
            || rest.starts_with("http://")
            || rest.starts_with("ftp://")
            || rest.starts_with("mailto:")
            || (rest.starts_with("www.") && is_left_delim(text, i))
        {
            let mut end = i;
            while end < len && !bytes[end].is_ascii_whitespace() {
                end += 1;
            }
            while end > i
                && matches!(
                    bytes[end - 1],
                    b'.' | b',' | b';' | b')' | b']' | b'"' | b'\''
                )
            {
                end -= 1;
            }
            zones.push((i, end));
            i = end;
            continue;
        }

        // 2. Windows drive path (`C:\...`) or UNC (`\\server\...`)
        if i + 2 < len
            && bytes[i].is_ascii_alphabetic()
            && bytes[i + 1] == b':'
            && (bytes[i + 2] == b'\\' || bytes[i + 2] == b'/')
            && is_left_delim(text, i)
        {
            let mut end = i;
            while end < len && !bytes[end].is_ascii_whitespace() {
                end += 1;
            }
            zones.push((i, end));
            i = end;
            continue;
        }

        // 3. Hex color (`#30c`, `#ff00aa`, `#10b981ff`)
        if bytes[i] == b'#' {
            let mut end = i + 1;
            while end < len && bytes[end].is_ascii_hexdigit() {
                end += 1;
            }
            let hlen = end - (i + 1);
            if matches!(hlen, 3 | 4 | 6 | 8) {
                zones.push((i, end));
                i = end;
                continue;
            }
        }

        // 4. Prefixed numeric literals (`0x...`, `0b...`, `0o...`)
        if i + 2 < len
            && bytes[i] == b'0'
            && matches!(bytes[i + 1], b'x' | b'X' | b'b' | b'B' | b'o' | b'O')
            && is_left_delim(text, i)
        {
            let mut end = i + 2;
            while end < len && (bytes[end].is_ascii_alphanumeric() || bytes[end] == b'_') {
                end += 1;
            }
            if end > i + 2 {
                zones.push((i, end));
                i = end;
                continue;
            }
        }

        // 5. Token-level checks: email, UUID, version (`v2.1.0`), SKU (`INV-30C`, `RTX-4090`),
        //    ISO date (`2026-12-27`), IPv4 (`192.168.1.1`), identifier (`var_10m`).
        if !bytes[i].is_ascii_whitespace() && is_token_start(bytes, i) && is_token_body(bytes[i]) {
            let mut end = i;
            while end < len && is_token_body(bytes[end]) {
                end += 1;
            }
            let tok = &text[i..end];
            let trimmed = tok.trim_end_matches(['.', ',', ';', ':', ')', ']', '"', '\'']);
            let t_end = i + trimmed.len();
            if is_protected_token(trimmed) {
                zones.push((i, t_end));
            }
            i = end.max(i + 1);
            continue;
        }

        let step = text[i..].chars().next().map_or(1, char::len_utf8);
        i += step;
    }

    zones.sort_unstable();
    zones
}

fn is_protected_token(tok: &str) -> bool {
    if tok.is_empty() {
        return false;
    }
    // Email
    if tok.contains('@') && tok.contains('.') {
        return true;
    }
    // Unix path with >= 2 segments (`/usr/local/bin`)
    if tok.starts_with('/') && tok.matches('/').count() >= 2 {
        return true;
    }
    // UUID (`8-4-4-4-12`)
    if tok.len() == 36
        && tok.as_bytes()[8] == b'-'
        && tok.as_bytes()[13] == b'-'
        && tok.as_bytes()[18] == b'-'
        && tok.as_bytes()[23] == b'-'
    {
        return true;
    }
    // Version (`v2.1.0`, `v1.2`)
    if let Some(rest) = tok.strip_prefix('v').or_else(|| tok.strip_prefix('V'))
        && rest.bytes().next().is_some_and(|b| b.is_ascii_digit())
        && rest.contains('.')
        && rest.bytes().all(|b| b.is_ascii_digit() || b == b'.')
    {
        return true;
    }
    // ISO date (`2026-12-27`)
    if tok.len() == 10
        && tok.as_bytes()[4] == b'-'
        && tok.as_bytes()[7] == b'-'
        && tok
            .bytes()
            .enumerate()
            .all(|(idx, b)| idx == 4 || idx == 7 || b.is_ascii_digit())
    {
        return true;
    }
    // IPv4 (`192.168.1.1`)
    if tok.matches('.').count() == 3 && tok.split('.').all(|o| o.parse::<u8>().is_ok()) {
        return true;
    }
    // Identifier with underscore (`var_10m`, `col_2px`)
    if tok.contains('_') && tok.bytes().any(|b| b.is_ascii_digit()) {
        return true;
    }
    // SKU / model code (`INV-30C`, `RTX-4090`, `A30C`, `utf8`, `mp4`, `h264`, `B12`)
    // Exclude scientific notation like `1.5e-3` or `2E+4`.
    if let Some((left, right)) = tok.split_once('-')
        && !left.is_empty()
        && !right.is_empty()
        && left.bytes().any(|b| b.is_ascii_alphabetic())
        && right.bytes().any(|b| b.is_ascii_digit())
    {
        let is_sci = (left.ends_with('e') || left.ends_with('E'))
            && left[..left.len() - 1].parse::<f64>().is_ok()
            && right.bytes().all(|b| b.is_ascii_digit());
        if !is_sci {
            return true;
        }
    }
    tok.bytes().next().is_some_and(|b| b.is_ascii_alphabetic())
        && tok.bytes().any(|b| b.is_ascii_digit())
        && tok.bytes().all(|b| b.is_ascii_alphanumeric())
}

fn is_standalone_rejected(s: &str) -> bool {
    if s.starts_with('#')
        || s.starts_with("http://")
        || s.starts_with("https://")
        || s.contains("://")
        || s.contains('@')
    {
        return true;
    }
    if is_protected_token(s)
        && !(s.starts_with("0x")
            || s.starts_with("0X")
            || s.starts_with("0b")
            || s.starts_with("0o"))
    {
        return true;
    }
    // Reject phone numbers and dates using shared core guard (never block unit/fraction text).
    if !s.contains('/') && !s.bytes().any(|b| b.is_ascii_alphabetic()) {
        return crate::rich_preview::looks_like_phone_or_date_code(s);
    }
    false
}

fn is_left_delim(text: &str, idx: usize) -> bool {
    if idx == 0 {
        return true;
    }
    text[..idx]
        .chars()
        .next_back()
        .is_some_and(|c| !c.is_alphanumeric() && c != '_')
}

fn is_token_start(bytes: &[u8], i: usize) -> bool {
    i == 0
        || bytes[i - 1].is_ascii_whitespace()
        || matches!(bytes[i - 1], b'(' | b'[' | b'"' | b'\'')
}

fn is_token_body(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'/' | b'@' | b':')
}

fn valid_right_boundary(text: &str, end: usize) -> bool {
    if end >= text.len() {
        return true;
    }
    let Some(next) = text[end..].chars().next() else {
        return true;
    };
    !next.is_alphanumeric() && next != '_'
}

use crate::bounded_utf8_prefix;

// ── Locale Number & Formatting Helpers ───────────────────────────────────────────────────────

/// Parses a locale-aware number (`1.500.000`, `1.250,50`, `1,250.50`, `36,5`, `1.5e-3`, `−10`).
pub fn parse_locale_number(raw: &str) -> Option<f64> {
    let cleaned = raw.trim().replace('−', "-").replace(['\u{00A0}', ' '], "");
    if cleaned.is_empty() {
        return None;
    }
    // Check Unicode fraction standalone
    if let Some(f) = unicode_fraction_value(&cleaned) {
        return Some(f);
    }
    // Simple fraction `a/b`
    if let Some((n_s, d_s)) = cleaned.split_once('/')
        && !d_s.contains('/')
        && let (Ok(n), Ok(d)) = (n_s.trim().parse::<f64>(), d_s.trim().parse::<f64>())
        && d.abs() > f64::EPSILON
    {
        return Some(n / d);
    }
    // Scientific notation (`1.5e-3`, `2E4`)
    if (cleaned.contains('e') || cleaned.contains('E'))
        && !cleaned.contains(',')
        && let Ok(v) = cleaned.parse::<f64>()
        && v.is_finite()
    {
        return Some(v);
    }

    let (neg, body) = if let Some(r) = cleaned.strip_prefix('-') {
        (true, r)
    } else if let Some(r) = cleaned.strip_prefix('+') {
        (false, r)
    } else {
        (false, cleaned.as_str())
    };
    if body.is_empty() {
        return None;
    }
    let normalized = match (body.rfind('.'), body.rfind(',')) {
        (Some(pd), Some(pc)) => {
            if pc > pd {
                // ID style: `1.250,50` -> `1250.50`
                body.replace('.', "").replace(',', ".")
            } else {
                // US style: `1,250.50` -> `1250.50`
                body.replace(',', "")
            }
        }
        (Some(_), None) => {
            // Multiple dots or single dot with exact 3-digit grouping (`1.500.000`).
            let parts: Vec<&str> = body.split('.').collect();
            if parts.len() >= 3
                && parts[1..]
                    .iter()
                    .all(|p| p.len() == 3 && p.bytes().all(|b| b.is_ascii_digit()))
            {
                body.replace('.', "")
            } else {
                body.to_owned()
            }
        }
        (None, Some(_)) => {
            let parts: Vec<&str> = body.split(',').collect();
            if parts.len() >= 3
                && parts[1..]
                    .iter()
                    .all(|p| p.len() == 3 && p.bytes().all(|b| b.is_ascii_digit()))
            {
                body.replace(',', "")
            } else {
                body.replace(',', ".")
            }
        }
        (None, None) => body.to_owned(),
    };
    let mut v = normalized.parse::<f64>().ok()?;
    if !v.is_finite() {
        return None;
    }
    if neg {
        v = -v;
    }
    Some(v)
}

fn unicode_fraction_value(s: &str) -> Option<f64> {
    match s {
        "½" => Some(0.5),
        "¼" => Some(0.25),
        "¾" => Some(0.75),
        "⅓" => Some(1.0 / 3.0),
        "⅔" => Some(2.0 / 3.0),
        "⅛" => Some(0.125),
        "⅜" => Some(0.375),
        "⅝" => Some(0.625),
        "⅞" => Some(0.875),
        _ => None,
    }
}

/// Formats `f64` cleanly without IEEE artifacts (`0.30000000000000004` -> `0.3`) or `-0`.
pub fn format_clean_number(v: f64) -> String {
    if !v.is_finite() {
        return "0".to_owned();
    }
    let rounded = if v.abs() < 1e-12 { 0.0 } else { v };
    if (rounded - rounded.round()).abs() < 1e-7 && rounded.abs() < 1e15 {
        return format!("{:.0}", rounded.round());
    }
    let s = if rounded.abs() >= 1000.0 {
        format!("{rounded:.2}")
    } else if rounded.abs() >= 1.0 {
        format!("{rounded:.4}")
    } else if rounded.abs() >= 0.001 {
        format!("{rounded:.6}")
    } else {
        format!("{rounded:.8}")
    };
    s.trim_end_matches('0').trim_end_matches('.').to_owned()
}

fn format_compact_number(v: f64) -> Option<String> {
    let abs = v.abs();
    if abs >= 1_000_000_000.0 {
        Some(format!("{}B", format_clean_number(v / 1_000_000_000.0)))
    } else if abs >= 1_000_000.0 {
        Some(format!("{}M", format_clean_number(v / 1_000_000.0)))
    } else if abs >= 1_000.0 {
        Some(format!("{}K", format_clean_number(v / 1_000.0)))
    } else {
        None
    }
}

/// Continued-fraction approximation with max denominator `max_den` (e.g. `64`).
/// Returns `(numerator, denominator, is_approx)`.
pub fn decimal_to_fraction(value: f64, max_den: u64) -> Option<(i64, u64, bool)> {
    if !value.is_finite() || value.abs() > 1_000.0 || value.abs() < 1e-6 {
        return None;
    }
    let neg = value < 0.0;
    let x = value.abs();
    let whole = x.floor();
    let frac = x - whole;
    if frac < 1e-6 {
        return None;
    }
    let mut best_n = 0u64;
    let mut best_d = 1u64;
    let mut best_err = frac;
    let mut h1 = 1u64;
    let mut h0 = 0u64;
    let mut k1 = 0u64;
    let mut k0 = 1u64;
    let mut b = frac;
    for _ in 0..24 {
        let a = b.floor() as u64;
        let h2 = a.saturating_mul(h1).saturating_add(h0);
        let k2 = a.saturating_mul(k1).saturating_add(k0);
        if k2 > max_den || k2 == 0 {
            break;
        }
        let err = (frac - h2 as f64 / k2 as f64).abs();
        if err < best_err {
            best_err = err;
            best_n = h2;
            best_d = k2;
        }
        if err < 1e-6 {
            break;
        }
        h0 = h1;
        h1 = h2;
        k0 = k1;
        k1 = k2;
        let rem = b - a as f64;
        if rem < 1e-12 {
            break;
        }
        b = 1.0 / rem;
    }
    if best_n == 0 || best_d == 1 {
        return None;
    }
    let num_abs = (whole as i64) * (best_d as i64) + (best_n as i64);
    let num = if neg { -num_abs } else { num_abs };
    Some((num, best_d, best_err >= 1e-4))
}

/// Converts integer `1..=3999` to Roman numeral string.
pub fn to_roman(mut n: u32) -> Option<String> {
    if n == 0 || n > 3999 {
        return None;
    }
    const TABLE: [(u32, &str); 13] = [
        (1000, "M"),
        (900, "CM"),
        (500, "D"),
        (400, "CD"),
        (100, "C"),
        (90, "XC"),
        (50, "L"),
        (40, "XL"),
        (10, "X"),
        (9, "IX"),
        (5, "V"),
        (4, "IV"),
        (1, "I"),
    ];
    let mut out = String::new();
    for (val, sym) in TABLE {
        while n >= val {
            out.push_str(sym);
            n -= val;
        }
    }
    Some(out)
}

/// Parses a valid Roman numeral (`1..=3999`) strictly (verifies canonical round-trip).
pub fn from_roman(s: &str) -> Option<u32> {
    let up = s.trim().to_ascii_uppercase();
    if up.is_empty() || up.len() > 15 {
        return None;
    }
    let val = |b: u8| match b {
        b'I' => Some(1),
        b'V' => Some(5),
        b'X' => Some(10),
        b'L' => Some(50),
        b'C' => Some(100),
        b'D' => Some(500),
        b'M' => Some(1000),
        _ => None,
    };
    let bytes = up.as_bytes();
    let mut total = 0i32;
    for i in 0..bytes.len() {
        let cur = val(bytes[i])?;
        let next = if i + 1 < bytes.len() {
            val(bytes[i + 1])?
        } else {
            0
        };
        if cur < next {
            total -= cur;
        } else {
            total += cur;
        }
    }
    if !(1..=3999).contains(&total) {
        return None;
    }
    let n = total as u32;
    (to_roman(n).as_deref() == Some(up.as_str())).then_some(n)
}

fn make_item(
    key: &str,
    label: &str,
    raw_num: &str,
    unit_suffix: &str,
    system: UnitSystem,
) -> ConversionItem {
    let display = if unit_suffix.is_empty() {
        raw_num.to_owned()
    } else if matches!(
        unit_suffix,
        "°C" | "°F"
            | "%"
            | "°"
            | "px"
            | "rem"
            | "em"
            | "pt"
            | "vw"
            | "vh"
            | "m²"
            | "cm²"
            | "mm²"
            | "km²"
            | "ft²"
            | "m³"
            | "cm³"
    ) {
        format!("{raw_num}{unit_suffix}")
    } else {
        format!("{raw_num} {unit_suffix}")
    };
    ConversionItem {
        key: key.to_owned(),
        label: label.to_owned(),
        copy_value: display.clone(),
        display,
        raw_number: raw_num.to_owned(),
        system,
    }
}

fn make_bundle(
    dimension: UnitDimension,
    input_normalized: String,
    targets: Vec<ConversionItem>,
) -> ConversionBundle {
    let inline_subtext = targets
        .iter()
        .take(2)
        .map(|t| t.display.as_str())
        .collect::<Vec<_>>()
        .join(" • ");
    ConversionBundle {
        dimension,
        badge: dimension.label(),
        input_normalized,
        inline_subtext: format!("= {inline_subtext}"),
        targets,
    }
}

fn pick_primary_batch_target(
    bundle: &ConversionBundle,
    from_sys: UnitSystem,
) -> Option<ConversionItem> {
    match from_sys {
        UnitSystem::Imperial => bundle
            .targets
            .iter()
            .find(|t| t.system == UnitSystem::Metric)
            .cloned(),
        UnitSystem::Metric => bundle
            .targets
            .iter()
            .find(|t| t.system == UnitSystem::Imperial)
            .cloned(),
        UnitSystem::Neutral => None,
    }
}

// ── Unit Definitions (Canonical Base-Unit Pipeline) ──────────────────────────────────────────

#[derive(Debug, Clone, Copy)]
enum UnitDef {
    TempC,
    TempF,
    TempK,
    Mass {
        factor_g: f64,
        sys: UnitSystem,
        is_ons_id: bool,
    },
    Length {
        factor_m: f64,
        sys: UnitSystem,
    },
    Area {
        factor_m2: f64,
        sys: UnitSystem,
    },
    Volume {
        factor_ml: f64,
        sys: UnitSystem,
    },
    Css {
        kind: CssKind,
    },
    Data {
        factor_bits: f64,
    },
    Bandwidth {
        factor_bps: f64,
    },
    Duration {
        factor_s: f64,
    },
    FrameRate,
    Speed {
        factor_mps: f64,
        sys: UnitSystem,
    },
    Angle {
        factor_deg: f64,
    },
    Energy {
        factor_j: f64,
    },
    Power {
        factor_w: f64,
    },
    Pressure {
        factor_kpa: f64,
        sys: UnitSystem,
    },
}

#[derive(Debug, Clone, Copy)]
enum CssKind {
    Px,
    Pt,
    Rem,
    Em,
    Vw,
    Vh,
}

fn mass_def(factor_g: f64, sys: UnitSystem, is_ons_id: bool) -> UnitDef {
    UnitDef::Mass {
        factor_g,
        sys,
        is_ons_id,
    }
}

fn len_def(factor_m: f64, sys: UnitSystem) -> UnitDef {
    UnitDef::Length { factor_m, sys }
}

fn area_def(factor_m2: f64, sys: UnitSystem) -> UnitDef {
    UnitDef::Area { factor_m2, sys }
}

fn vol_def(factor_ml: f64, sys: UnitSystem) -> UnitDef {
    UnitDef::Volume { factor_ml, sys }
}

fn lookup_unit(raw_unit: &str, standalone: bool) -> Option<(UnitDef, &'static str)> {
    let trimmed = raw_unit.trim();
    if trimmed.is_empty() {
        return None;
    }

    // 1. Case-sensitive checks first (Kelvin `K` vs thousands `k`, Data `B` vs `b`, Bandwidth `Mbps` vs `MB/s`).
    match trimmed {
        "K" | "°K" => return Some((UnitDef::TempK, "K")),
        "k" => return None, // Lowercase `k` is ALWAYS thousands (`5k` = 5,000), never Kelvin!
        "MB/s" | "mB/s" => return Some((UnitDef::Bandwidth { factor_bps: 8e6 }, "MB/s")),
        "KB/s" | "kB/s" => return Some((UnitDef::Bandwidth { factor_bps: 8e3 }, "KB/s")),
        "GB/s" | "gB/s" => return Some((UnitDef::Bandwidth { factor_bps: 8e9 }, "GB/s")),
        "Mbps" => return Some((UnitDef::Bandwidth { factor_bps: 1e6 }, "Mbps")),
        "Gbps" => return Some((UnitDef::Bandwidth { factor_bps: 1e9 }, "Gbps")),
        "kbps" | "Kbps" => return Some((UnitDef::Bandwidth { factor_bps: 1e3 }, "kbps")),
        "B" if standalone => return Some((UnitDef::Data { factor_bits: 8.0 }, "B")),
        "b" if standalone => return Some((UnitDef::Data { factor_bits: 1.0 }, "bit")),
        "Mb" if standalone => return Some((UnitDef::Data { factor_bits: 1e6 }, "Mb")),
        "Gb" if standalone => return Some((UnitDef::Data { factor_bits: 1e9 }, "Gb")),
        "Kb" if standalone => return Some((UnitDef::Data { factor_bits: 1e3 }, "Kb")),
        "KB" => return Some((UnitDef::Data { factor_bits: 8e3 }, "KB")),
        "MB" => return Some((UnitDef::Data { factor_bits: 8e6 }, "MB")),
        "GB" => return Some((UnitDef::Data { factor_bits: 8e9 }, "GB")),
        "TB" => return Some((UnitDef::Data { factor_bits: 8e12 }, "TB")),
        _ => {}
    }

    let low = trimmed
        .to_ascii_lowercase()
        .replace("derajat ", "")
        .replace("fl. oz.", "fl oz")
        .replace("fl.oz.", "fl oz")
        .replace("m^2", "m²")
        .replace("cm^2", "cm²")
        .replace("mm^2", "mm²")
        .replace("km^2", "km²")
        .replace("ft^2", "ft²")
        .replace("cm^3", "cm³")
        .replace("m^3", "m³")
        .replace("ft^3", "ft³")
        .replace("yd^3", "yd³");

    // 2. High-confidence units (allowed in BOTH Tier A standalone and Tier B long-text).
    let hc: Option<(UnitDef, &'static str)> = match low.as_str() {
        // Temperature
        "°c" | "℃" | "celcius" | "celsius" => Some((UnitDef::TempC, "°C")),
        "°f" | "℉" | "fahrenheit" => Some((UnitDef::TempF, "°F")),
        "kelvin" => Some((UnitDef::TempK, "K")),
        // Mass (ID `ons` = 100g vs US `oz` = 28.3495g)
        "mg" => Some((mass_def(0.001, UnitSystem::Metric, false), "mg")),
        "gr" | "gram" | "grams" => Some((mass_def(1.0, UnitSystem::Metric, false), "g")),
        "ons" => Some((mass_def(100.0, UnitSystem::Metric, true), "ons")),
        "kg" | "kilo" | "kilogram" | "kilograms" => {
            Some((mass_def(1000.0, UnitSystem::Metric, false), "kg"))
        }
        "kuintal" | "kwintal" => Some((mass_def(100_000.0, UnitSystem::Metric, false), "kuintal")),
        "ton" | "tonne" | "tons" => Some((mass_def(1_000_000.0, UnitSystem::Metric, false), "ton")),
        "st" | "stone" | "stones" => {
            Some((mass_def(6_350.293_18, UnitSystem::Imperial, false), "st"))
        }
        "oz" | "ounce" | "ounces" => {
            Some((mass_def(28.349_523_125, UnitSystem::Imperial, false), "oz"))
        }
        "lb" | "lbs" | "pound" | "pounds" => {
            Some((mass_def(453.592_37, UnitSystem::Imperial, false), "lb"))
        }
        // Length
        "mm" => Some((len_def(0.001, UnitSystem::Metric), "mm")),
        "cm" => Some((len_def(0.01, UnitSystem::Metric), "cm")),
        "mtr" | "meter" | "meters" | "metre" => Some((len_def(1.0, UnitSystem::Metric), "m")),
        "km" => Some((len_def(1000.0, UnitSystem::Metric), "km")),
        "inch" | "inches" | "inci" => Some((len_def(0.0254, UnitSystem::Imperial), "in")),
        "ft" | "feet" | "foot" => Some((len_def(0.3048, UnitSystem::Imperial), "ft")),
        "yd" | "yard" | "yards" => Some((len_def(0.9144, UnitSystem::Imperial), "yd")),
        "mi" | "mile" | "miles" => Some((len_def(1609.344, UnitSystem::Imperial), "mi")),
        // Area
        "mm²" | "mm2" => Some((area_def(1e-6, UnitSystem::Metric), "mm²")),
        "cm²" | "cm2" => Some((area_def(1e-4, UnitSystem::Metric), "cm²")),
        "m²" | "m2" | "sqm" => Some((area_def(1.0, UnitSystem::Metric), "m²")),
        "ha" | "hektar" | "hectare" => Some((area_def(10_000.0, UnitSystem::Metric), "ha")),
        "km²" | "km2" => Some((area_def(1_000_000.0, UnitSystem::Metric), "km²")),
        "ft²" | "ft2" | "sqft" => Some((area_def(0.092_903_04, UnitSystem::Imperial), "ft²")),
        "acre" | "acres" => Some((area_def(4_046.856_422_4, UnitSystem::Imperial), "acre")),
        // Volume
        "ml" | "cc" | "cm³" | "cm3" => Some((vol_def(1.0, UnitSystem::Metric), "ml")),
        "ltr" | "liter" | "liters" | "litre" => Some((vol_def(1000.0, UnitSystem::Metric), "L")),
        "m³" | "m3" => Some((vol_def(1_000_000.0, UnitSystem::Metric), "m³")),
        "ft³" | "ft3" | "cu ft" | "cuft" => {
            Some((vol_def(28_316.846_592, UnitSystem::Imperial), "ft³"))
        }
        "yd³" | "yd3" | "cu yd" | "cuyd" => {
            Some((vol_def(764_554.857_984, UnitSystem::Imperial), "yd³"))
        }
        "tsp" => Some((vol_def(4.928_921_593_75, UnitSystem::Imperial), "tsp")),
        "tbsp" => Some((vol_def(14.786_764_781_25, UnitSystem::Imperial), "tbsp")),
        "cup" | "cups" => Some((vol_def(236.588_236_5, UnitSystem::Imperial), "cup")),
        "fl oz" | "floz" => Some((vol_def(29.573_529_562_5, UnitSystem::Imperial), "fl oz")),
        "gal" | "gallon" | "gallons" => Some((vol_def(3_785.411_784, UnitSystem::Imperial), "gal")),
        // CSS
        "px" => Some((UnitDef::Css { kind: CssKind::Px }, "px")),
        "rem" => Some((UnitDef::Css { kind: CssKind::Rem }, "rem")),
        "em" => Some((UnitDef::Css { kind: CssKind::Em }, "em")),
        "pt" => Some((UnitDef::Css { kind: CssKind::Pt }, "pt")),
        "vw" => Some((UnitDef::Css { kind: CssKind::Vw }, "vw")),
        "vh" => Some((UnitDef::Css { kind: CssKind::Vh }, "vh")),
        // Storage (IEC + case-insensitive fallback for explicit query/long text)
        "kib" => Some((
            UnitDef::Data {
                factor_bits: 8.0 * 1024.0,
            },
            "KiB",
        )),
        "mib" => Some((
            UnitDef::Data {
                factor_bits: 8.0 * 1024.0 * 1024.0,
            },
            "MiB",
        )),
        "gib" => Some((
            UnitDef::Data {
                factor_bits: 8.0 * 1024.0 * 1024.0 * 1024.0,
            },
            "GiB",
        )),
        "tib" => Some((
            UnitDef::Data {
                factor_bits: 8.0 * 1024.0 * 1024.0 * 1024.0 * 1024.0,
            },
            "TiB",
        )),
        "kb" => Some((UnitDef::Data { factor_bits: 8e3 }, "KB")),
        "mb" => Some((UnitDef::Data { factor_bits: 8e6 }, "MB")),
        "gb" => Some((UnitDef::Data { factor_bits: 8e9 }, "GB")),
        "tb" => Some((UnitDef::Data { factor_bits: 8e12 }, "TB")),
        "byte" | "bytes" => Some((UnitDef::Data { factor_bits: 8.0 }, "B")),
        // Duration / FPS
        "ms" => Some((UnitDef::Duration { factor_s: 0.001 }, "ms")),
        "sec" | "secs" | "dtk" | "detik" => Some((UnitDef::Duration { factor_s: 1.0 }, "s")),
        "min" | "mins" | "mnt" | "menit" => Some((UnitDef::Duration { factor_s: 60.0 }, "min")),
        "hr" | "hrs" | "jam" => Some((UnitDef::Duration { factor_s: 3600.0 }, "h")),
        "day" | "days" | "hari" => Some((UnitDef::Duration { factor_s: 86_400.0 }, "d")),
        "fps" => Some((UnitDef::FrameRate, "fps")),
        // Speed
        "km/h" | "kmh" | "kph" => Some((
            UnitDef::Speed {
                factor_mps: 1.0 / 3.6,
                sys: UnitSystem::Metric,
            },
            "km/h",
        )),
        "m/s" => Some((
            UnitDef::Speed {
                factor_mps: 1.0,
                sys: UnitSystem::Metric,
            },
            "m/s",
        )),
        "mph" => Some((
            UnitDef::Speed {
                factor_mps: 0.447_04,
                sys: UnitSystem::Imperial,
            },
            "mph",
        )),
        "knot" | "knots" | "kt" => Some((
            UnitDef::Speed {
                factor_mps: 0.514_444,
                sys: UnitSystem::Neutral,
            },
            "knot",
        )),
        // Angle
        "deg" | "°" | "derajat" => Some((UnitDef::Angle { factor_deg: 1.0 }, "°")),
        "rad" => Some((
            UnitDef::Angle {
                factor_deg: 180.0 / std::f64::consts::PI,
            },
            "rad",
        )),
        "grad" => Some((UnitDef::Angle { factor_deg: 0.9 }, "grad")),
        "turn" => Some((UnitDef::Angle { factor_deg: 360.0 }, "turn")),
        // Energy & Power
        "kj" => Some((UnitDef::Energy { factor_j: 1000.0 }, "kJ")),
        "cal" => Some((UnitDef::Energy { factor_j: 4.184 }, "cal")),
        "kcal" => Some((UnitDef::Energy { factor_j: 4184.0 }, "kcal")),
        "wh" => Some((UnitDef::Energy { factor_j: 3600.0 }, "Wh")),
        "kwh" => Some((
            UnitDef::Energy {
                factor_j: 3_600_000.0,
            },
            "kWh",
        )),
        "kw" => Some((UnitDef::Power { factor_w: 1000.0 }, "kW")),
        "hp" | "pk" => Some((
            UnitDef::Power {
                factor_w: 745.699_872,
            },
            "HP",
        )),
        // Pressure
        "psi" => Some((
            UnitDef::Pressure {
                factor_kpa: 6.894_757_293_168,
                sys: UnitSystem::Imperial,
            },
            "psi",
        )),
        "bar" => Some((
            UnitDef::Pressure {
                factor_kpa: 100.0,
                sys: UnitSystem::Metric,
            },
            "bar",
        )),
        "kpa" => Some((
            UnitDef::Pressure {
                factor_kpa: 1.0,
                sys: UnitSystem::Metric,
            },
            "kPa",
        )),
        "atm" => Some((
            UnitDef::Pressure {
                factor_kpa: 101.325,
                sys: UnitSystem::Neutral,
            },
            "atm",
        )),
        _ => None,
    };
    if hc.is_some() {
        return hc;
    }

    // 3. Standalone-only casual short units (blocked inside Tier B prose to prevent false positives).
    if !standalone {
        return None;
    }
    match low.as_str() {
        "c" => Some((UnitDef::TempC, "°C")),
        "f" => Some((UnitDef::TempF, "°F")),
        "g" => Some((mass_def(1.0, UnitSystem::Metric, false), "g")),
        "m" => Some((len_def(1.0, UnitSystem::Metric), "m")),
        "in" | "\"" | "″" => Some((len_def(0.0254, UnitSystem::Imperial), "in")),
        "'" | "′" => Some((len_def(0.3048, UnitSystem::Imperial), "ft")),
        "l" => Some((vol_def(1000.0, UnitSystem::Metric), "L")),
        "s" => Some((UnitDef::Duration { factor_s: 1.0 }, "s")),
        "h" => Some((UnitDef::Duration { factor_s: 3600.0 }, "h")),
        "d" => Some((UnitDef::Duration { factor_s: 86_400.0 }, "d")),
        "w" => Some((UnitDef::Power { factor_w: 1.0 }, "W")),
        "j" => Some((UnitDef::Energy { factor_j: 1.0 }, "J")),
        _ => None,
    }
}

struct TargetSpec {
    key: &'static str,
    label: &'static str,
    unit: &'static str,
    divisor: f64,
    sys: UnitSystem,
}

fn build_target_items(base: f64, specs: &[TargetSpec]) -> Vec<ConversionItem> {
    specs
        .iter()
        .map(|s| {
            make_item(
                s.key,
                s.label,
                &format_clean_number(base / s.divisor),
                s.unit,
                s.sys,
            )
        })
        .collect()
}

const fn target(
    key: &'static str,
    label: &'static str,
    unit: &'static str,
    divisor: f64,
    sys: UnitSystem,
) -> TargetSpec {
    TargetSpec {
        key,
        label,
        unit,
        divisor,
        sys,
    }
}

const MASS_G: TargetSpec = target("m_g", "Gram", "g", 1.0, UnitSystem::Metric);
const MASS_KG: TargetSpec = target("m_kg", "Kilogram", "kg", 1000.0, UnitSystem::Metric);
const MASS_ONS: TargetSpec = target("m_ons", "Ons (ID)", "ons", 100.0, UnitSystem::Metric);
const MASS_OZ: TargetSpec = target(
    "m_oz",
    "Ounce (US)",
    "oz",
    28.349_523_125,
    UnitSystem::Imperial,
);
const MASS_LB: TargetSpec = target("m_lb", "Pound", "lb", 453.592_37, UnitSystem::Imperial);
const MASS_ST: TargetSpec = target("m_st", "Stone", "st", 6_350.293_18, UnitSystem::Imperial);

const AREA_M2: TargetSpec = target("a_m2", "Square Meter", "m²", 1.0, UnitSystem::Metric);
const AREA_HA: TargetSpec = target("a_ha", "Hectare", "ha", 10_000.0, UnitSystem::Metric);
const AREA_FT2: TargetSpec = target(
    "a_ft2",
    "Square Feet",
    "ft²",
    0.092_903_04,
    UnitSystem::Imperial,
);
const AREA_ACRE: TargetSpec = target(
    "a_acre",
    "Acre",
    "acre",
    4_046.856_422_4,
    UnitSystem::Imperial,
);

const VOL_ML: TargetSpec = target("v_ml", "Milliliter", "ml", 1.0, UnitSystem::Metric);
const VOL_L: TargetSpec = target("v_l", "Liter", "L", 1000.0, UnitSystem::Metric);
const VOL_M3: TargetSpec = target("v_m3", "Cubic Meter", "m³", 1_000_000.0, UnitSystem::Metric);
const VOL_FT3: TargetSpec = target(
    "v_ft3",
    "Cubic Feet",
    "ft³",
    28_316.846_592,
    UnitSystem::Imperial,
);
const VOL_YD3: TargetSpec = target(
    "v_yd3",
    "Cubic Yard",
    "yd³",
    764_554.857_984,
    UnitSystem::Imperial,
);
const VOL_TBSP: TargetSpec = target(
    "v_tbsp",
    "Tablespoon",
    "tbsp",
    14.786_764_781_25,
    UnitSystem::Imperial,
);
const VOL_FLOZ: TargetSpec = target(
    "v_floz",
    "Fluid Oz",
    "fl oz",
    29.573_529_562_5,
    UnitSystem::Imperial,
);
const VOL_CUP: TargetSpec = target(
    "v_cup",
    "Cup (US)",
    "cup",
    236.588_236_5,
    UnitSystem::Imperial,
);
const VOL_GAL: TargetSpec = target(
    "v_gal",
    "Gallon (US)",
    "gal",
    3_785.411_784,
    UnitSystem::Imperial,
);

const BW_SPECS: &[TargetSpec] = &[
    target("bw_mbs", "MB/s", "MB/s", 8_000_000.0, UnitSystem::Neutral),
    target("bw_mbps", "Mbps", "Mbps", 1_000_000.0, UnitSystem::Neutral),
    target("bw_kbs", "KB/s", "KB/s", 8_000.0, UnitSystem::Neutral),
    target(
        "bw_gbps",
        "Gbps",
        "Gbps",
        1_000_000_000.0,
        UnitSystem::Neutral,
    ),
];

const SPEED_SPECS: &[TargetSpec] = &[
    target("sp_kmh", "km/h", "km/h", 1.0 / 3.6, UnitSystem::Metric),
    target("sp_mph", "mph", "mph", 0.447_04, UnitSystem::Imperial),
    target("sp_mps", "m/s", "m/s", 1.0, UnitSystem::Metric),
    target("sp_kt", "Knot", "knot", 0.514_444, UnitSystem::Neutral),
];

const ANGLE_SPECS: &[TargetSpec] = &[
    target("ang_deg", "Degrees", "°", 1.0, UnitSystem::Neutral),
    target(
        "ang_rad",
        "Radians",
        "rad",
        180.0 / std::f64::consts::PI,
        UnitSystem::Neutral,
    ),
    target("ang_grad", "Gradians", "grad", 0.9, UnitSystem::Neutral),
    target("ang_turn", "Turns", "turn", 360.0, UnitSystem::Neutral),
];

const ENERGY_SPECS: &[TargetSpec] = &[
    target("en_kj", "Kilojoule", "kJ", 1000.0, UnitSystem::Neutral),
    target("en_kcal", "kcal", "kcal", 4184.0, UnitSystem::Neutral),
    target("en_kwh", "kWh", "kWh", 3_600_000.0, UnitSystem::Neutral),
    target("en_j", "Joule", "J", 1.0, UnitSystem::Neutral),
];

const POWER_SPECS: &[TargetSpec] = &[
    target("pw_kw", "Kilowatt", "kW", 1000.0, UnitSystem::Neutral),
    target(
        "pw_hp",
        "Horsepower / PK",
        "HP",
        745.699_872,
        UnitSystem::Neutral,
    ),
    target("pw_w", "Watt", "W", 1.0, UnitSystem::Neutral),
];

const PRESSURE_SPECS: &[TargetSpec] = &[
    target("pr_bar", "Bar", "bar", 100.0, UnitSystem::Metric),
    target(
        "pr_psi",
        "PSI",
        "psi",
        6.894_757_293_168,
        UnitSystem::Imperial,
    ),
    target("pr_kpa", "kPa", "kPa", 1.0, UnitSystem::Metric),
    target("pr_atm", "atm", "atm", 101.325, UnitSystem::Neutral),
];

fn convert_unit_value(
    val: f64,
    from: UnitDef,
    ctx: UnitContext,
) -> (UnitDimension, UnitSystem, Vec<ConversionItem>) {
    match from {
        UnitDef::TempC => {
            let f = val * 9.0 / 5.0 + 32.0;
            let k = val + 273.15;
            (
                UnitDimension::Temperature,
                UnitSystem::Metric,
                vec![
                    make_item(
                        "t_f",
                        "Fahrenheit",
                        &format_clean_number(f),
                        "°F",
                        UnitSystem::Imperial,
                    ),
                    make_item(
                        "t_k",
                        "Kelvin",
                        &format_clean_number(k),
                        "K",
                        UnitSystem::Neutral,
                    ),
                ],
            )
        }
        UnitDef::TempF => {
            let c = (val - 32.0) * 5.0 / 9.0;
            let k = c + 273.15;
            (
                UnitDimension::Temperature,
                UnitSystem::Imperial,
                vec![
                    make_item(
                        "t_c",
                        "Celsius",
                        &format_clean_number(c),
                        "°C",
                        UnitSystem::Metric,
                    ),
                    make_item(
                        "t_k",
                        "Kelvin",
                        &format_clean_number(k),
                        "K",
                        UnitSystem::Neutral,
                    ),
                ],
            )
        }
        UnitDef::TempK => {
            let c = val - 273.15;
            let f = c * 9.0 / 5.0 + 32.0;
            (
                UnitDimension::Temperature,
                UnitSystem::Neutral,
                vec![
                    make_item(
                        "t_c",
                        "Celsius",
                        &format_clean_number(c),
                        "°C",
                        UnitSystem::Metric,
                    ),
                    make_item(
                        "t_f",
                        "Fahrenheit",
                        &format_clean_number(f),
                        "°F",
                        UnitSystem::Imperial,
                    ),
                ],
            )
        }
        UnitDef::Mass {
            factor_g,
            sys,
            is_ons_id,
        } => {
            let g = val * factor_g;
            let specs: &[TargetSpec] = if is_ons_id {
                &[MASS_G, MASS_KG, MASS_OZ]
            } else if sys == UnitSystem::Imperial {
                &[MASS_G, MASS_KG, MASS_ONS]
            } else if g >= 1000.0 {
                &[MASS_LB, MASS_ST, MASS_OZ, MASS_G, MASS_ONS]
            } else {
                &[MASS_OZ, MASS_KG, MASS_ONS, MASS_LB]
            };
            (UnitDimension::Mass, sys, build_target_items(g, specs))
        }
        UnitDef::Length { factor_m, sys } => {
            let m = val * factor_m;
            let cm = m * 100.0;
            let total_in = m / 0.0254;
            let ft_whole = (total_in / 12.0).floor();
            let in_rem = total_in - ft_whole * 12.0;
            let ft_in = format!(
                "{}' {}\"",
                ft_whole as i64,
                format_clean_number((in_rem * 10.0).round() / 10.0)
            );
            let mut items = Vec::new();
            if sys == UnitSystem::Imperial {
                if m >= 1000.0 {
                    items.push(make_item(
                        "l_km",
                        "Kilometer",
                        &format_clean_number(m / 1000.0),
                        "km",
                        UnitSystem::Metric,
                    ));
                }
                items.extend(build_target_items(
                    m,
                    &[
                        target("l_cm", "Centimeter", "cm", 0.01, UnitSystem::Metric),
                        target("l_m", "Meter", "m", 1.0, UnitSystem::Metric),
                        target("l_mm", "Millimeter", "mm", 0.001, UnitSystem::Metric),
                    ],
                ));
            } else if m >= 1000.0 {
                items = build_target_items(
                    m,
                    &[
                        target("l_mi", "Mile", "mi", 1609.344, UnitSystem::Imperial),
                        target("l_m", "Meter", "m", 1.0, UnitSystem::Metric),
                        target("l_yd", "Yard", "yd", 0.9144, UnitSystem::Imperial),
                        target("l_ft", "Feet", "ft", 0.3048, UnitSystem::Imperial),
                    ],
                );
            } else {
                items.push(make_item(
                    "l_in",
                    "Inch",
                    &format_clean_number(total_in),
                    "in",
                    UnitSystem::Imperial,
                ));
                if m >= 0.3048 {
                    items.push(ConversionItem {
                        key: "l_ftin".to_owned(),
                        label: "Feet + Inch".to_owned(),
                        display: ft_in.clone(),
                        raw_number: format_clean_number(m / 0.3048),
                        copy_value: ft_in,
                        system: UnitSystem::Imperial,
                    });
                }
                items.push(make_item(
                    "l_cm",
                    "Centimeter",
                    &format_clean_number(cm),
                    "cm",
                    UnitSystem::Metric,
                ));
                items.push(make_item(
                    "l_mm",
                    "Millimeter",
                    &format_clean_number(m * 1000.0),
                    "mm",
                    UnitSystem::Metric,
                ));
            }
            (UnitDimension::Length, sys, items)
        }
        UnitDef::Area { factor_m2, sys } => {
            let m2 = val * factor_m2;
            let specs: &[TargetSpec] = if sys == UnitSystem::Imperial {
                &[AREA_M2, AREA_HA, AREA_FT2]
            } else {
                &[AREA_FT2, AREA_HA, AREA_ACRE, AREA_M2]
            };
            (UnitDimension::Area, sys, build_target_items(m2, specs))
        }
        UnitDef::Volume { factor_ml, sys } => {
            let ml = val * factor_ml;
            let specs: &[TargetSpec] = if ml >= 20_000.0 {
                &[VOL_M3, VOL_FT3, VOL_YD3, VOL_L]
            } else if sys == UnitSystem::Imperial {
                &[VOL_ML, VOL_L, VOL_TBSP]
            } else {
                &[VOL_FLOZ, VOL_CUP, VOL_L, VOL_GAL]
            };
            (UnitDimension::Volume, sys, build_target_items(ml, specs))
        }
        UnitDef::Css { kind } => {
            let root = ctx.root_px.max(1.0);
            let dpi = ctx.dpi.max(1.0);
            let px = match kind {
                CssKind::Px => val,
                CssKind::Rem | CssKind::Em => val * root,
                CssKind::Pt => val * 96.0 / 72.0,
                CssKind::Vw => val / 100.0 * ctx.viewport_w.max(1.0),
                CssKind::Vh => val / 100.0 * ctx.viewport_h.max(1.0),
            };
            let items = build_target_items(
                px,
                &[
                    target("c_rem", "REM", "rem", root, UnitSystem::Neutral),
                    target("c_pt", "Point", "pt", 96.0 / 72.0, UnitSystem::Neutral),
                    target("c_px", "Pixel", "px", 1.0, UnitSystem::Neutral),
                    target("c_mm", "Print mm", "mm", dpi / 25.4, UnitSystem::Metric),
                    target("c_in", "Print in", "in", dpi, UnitSystem::Imperial),
                ],
            );
            (UnitDimension::Css, UnitSystem::Neutral, items)
        }
        UnitDef::Data { factor_bits } => {
            let bits = val * factor_bits;
            let bytes = bits / 8.0;
            let items = build_target_items(
                bytes,
                &[
                    target("d_mb", "SI MB", "MB", 1e6, UnitSystem::Neutral),
                    target(
                        "d_mib",
                        "IEC MiB",
                        "MiB",
                        1024.0 * 1024.0,
                        UnitSystem::Neutral,
                    ),
                    target("d_gb", "SI GB", "GB", 1e9, UnitSystem::Neutral),
                    target(
                        "d_gib",
                        "IEC GiB",
                        "GiB",
                        1024.0 * 1024.0 * 1024.0,
                        UnitSystem::Neutral,
                    ),
                    target("d_bits", "Bits", "bits", 0.125, UnitSystem::Neutral),
                ],
            );
            (UnitDimension::DataSize, UnitSystem::Neutral, items)
        }
        UnitDef::Bandwidth { factor_bps } => (
            UnitDimension::Bandwidth,
            UnitSystem::Neutral,
            build_target_items(val * factor_bps, BW_SPECS),
        ),
        UnitDef::Duration { factor_s } => {
            let s = val * factor_s;
            let hms = format_hms(s);
            let mut items = build_target_items(
                s,
                &[
                    target("dur_ms", "Milliseconds", "ms", 0.001, UnitSystem::Neutral),
                    target("dur_s", "Seconds", "s", 1.0, UnitSystem::Neutral),
                    target("dur_m", "Minutes", "min", 60.0, UnitSystem::Neutral),
                    target("dur_h", "Hours", "h", 3600.0, UnitSystem::Neutral),
                ],
            );
            items.push(ConversionItem {
                key: "dur_hms".to_owned(),
                label: "HH:MM:SS".to_owned(),
                display: hms.clone(),
                raw_number: hms.clone(),
                copy_value: hms,
                system: UnitSystem::Neutral,
            });
            (UnitDimension::Duration, UnitSystem::Neutral, items)
        }
        UnitDef::FrameRate => {
            let ms = if val.abs() > 1e-6 { 1000.0 / val } else { 0.0 };
            (
                UnitDimension::FrameRate,
                UnitSystem::Neutral,
                vec![make_item(
                    "fps_ms",
                    "Frame Time",
                    &format_clean_number(ms),
                    "ms/frame",
                    UnitSystem::Neutral,
                )],
            )
        }
        UnitDef::Speed { factor_mps, sys } => (
            UnitDimension::Speed,
            sys,
            build_target_items(val * factor_mps, SPEED_SPECS),
        ),
        UnitDef::Angle { factor_deg } => (
            UnitDimension::Angle,
            UnitSystem::Neutral,
            build_target_items(val * factor_deg, ANGLE_SPECS),
        ),
        UnitDef::Energy { factor_j } => (
            UnitDimension::Energy,
            UnitSystem::Neutral,
            build_target_items(val * factor_j, ENERGY_SPECS),
        ),
        UnitDef::Power { factor_w } => (
            UnitDimension::Power,
            UnitSystem::Neutral,
            build_target_items(val * factor_w, POWER_SPECS),
        ),
        UnitDef::Pressure { factor_kpa, sys } => (
            UnitDimension::Pressure,
            sys,
            build_target_items(val * factor_kpa, PRESSURE_SPECS),
        ),
    }
}

fn format_hms(secs: f64) -> String {
    let total = secs.round().max(0.0) as u64;
    let h = total / 3600;
    let m = (total % 3600) / 60;
    let s = total % 60;
    format!("{h:02}:{m:02}:{s:02}")
}

// ── Specialized Parsers ──────────────────────────────────────────────────────────────────────

fn try_convert_explicit_query(raw: &str, ctx: UnitContext) -> Option<ConversionBundle> {
    let (lhs, to_raw) = raw
        .split_once(" to ")
        .or_else(|| raw.split_once(" TO "))
        .or_else(|| raw.split_once(" in "))?;
    let (val, from_str) = split_leading_number_and_unit(lhs.trim())?;
    let fl = from_str.trim().to_ascii_lowercase();
    let tl = to_raw.trim().to_ascii_lowercase();
    // Explicit density bridge: `mg <-> ml` (water 1 g/mL)
    if matches!(
        (fl.as_str(), tl.as_str()),
        ("mg", "ml" | "milliliter" | "milliliters")
    ) {
        let ml = val / 1000.0;
        let t = make_item(
            "mg_ml",
            "mL (water 1 g/mL)",
            &format_clean_number(ml),
            "ml",
            UnitSystem::Metric,
        );
        return Some(make_bundle(
            UnitDimension::Volume,
            format!("{} mg", format_clean_number(val)),
            vec![t],
        ));
    }
    if matches!(
        (fl.as_str(), tl.as_str()),
        ("ml" | "milliliter" | "milliliters", "mg")
    ) {
        let mg = val * 1000.0;
        let t = make_item(
            "ml_mg",
            "mg (water 1 g/mL)",
            &format_clean_number(mg),
            "mg",
            UnitSystem::Metric,
        );
        return Some(make_bundle(
            UnitDimension::Mass,
            format!("{} ml", format_clean_number(val)),
            vec![t],
        ));
    }
    // Explicit liquid fluid-ounce bridge: `oz <-> ml`
    if matches!(
        (fl.as_str(), tl.as_str()),
        ("oz", "ml" | "milliliter" | "milliliters")
    ) {
        let ml = val * 29.573_529_562_5;
        let t = make_item(
            "oz_ml",
            "mL (fl oz liquid)",
            &format_clean_number(ml),
            "ml",
            UnitSystem::Metric,
        );
        return Some(make_bundle(
            UnitDimension::Volume,
            format!("{} fl oz", format_clean_number(val)),
            vec![t],
        ));
    }
    if matches!(
        (fl.as_str(), tl.as_str()),
        ("ml" | "milliliter" | "milliliters", "oz")
    ) {
        let floz = val / 29.573_529_562_5;
        let t = make_item(
            "ml_oz",
            "fl oz (liquid)",
            &format_clean_number(floz),
            "fl oz",
            UnitSystem::Imperial,
        );
        return Some(make_bundle(
            UnitDimension::Volume,
            format!("{} ml", format_clean_number(val)),
            vec![t],
        ));
    }
    let (from_def, from_lbl) = lookup_unit(from_str, true)?;
    let (to_def, to_lbl) = lookup_unit(to_raw.trim(), true)?;
    let (_, _, all_items) = convert_unit_value(val, from_def, ctx);
    let _ = to_def;
    let mut targets = all_items;
    targets.sort_by_key(|t| if t.display.ends_with(to_lbl) { 0 } else { 1 });
    let has_match = targets.iter().any(|t| t.display.ends_with(to_lbl));
    if !has_match {
        return None;
    }
    let (dim, _, _) = convert_unit_value(val, from_def, ctx);
    Some(make_bundle(
        dim,
        format!("{} {from_lbl}", format_clean_number(val)),
        targets,
    ))
}

fn try_convert_single_unit(
    raw: &str,
    ctx: UnitContext,
    standalone: bool,
) -> Option<ConversionBundle> {
    let (val, unit_str) = split_leading_number_and_unit(raw)?;
    let (def, norm_lbl) = lookup_unit(unit_str, standalone)?;
    let (dim, _, mut targets) = convert_unit_value(val, def, ctx);
    // Avoid duplicating exact input unit when another target exists.
    if targets.len() > 1 {
        targets.retain(|t| {
            !t.display.ends_with(&format!(" {norm_lbl}")) && !t.display.ends_with(norm_lbl)
        });
    }
    if targets.is_empty() {
        return None;
    }
    Some(make_bundle(
        dim,
        format!("{} {norm_lbl}", format_clean_number(val)),
        targets,
    ))
}

fn split_leading_number_and_unit(s: &str) -> Option<(f64, &str)> {
    let trimmed = s.trim();
    if trimmed.is_empty() {
        return None;
    }
    // Check mixed fraction prefix (`1 1/2 cup`, `1 ½ cup`).
    if let Some((consumed, val)) = parse_leading_fraction_or_number(trimmed) {
        let rest = trimmed[consumed..].trim();
        if !rest.is_empty() {
            return Some((val, rest));
        }
    }
    None
}

fn parse_leading_fraction_or_number(s: &str) -> Option<(usize, f64)> {
    // 1. Standalone Unicode fraction (`½ cup`).
    if let Some(ch) = s.chars().next() {
        let mut buf = [0u8; 4];
        let cs = ch.encode_utf8(&mut buf);
        if let Some(v) = unicode_fraction_value(cs) {
            return Some((ch.len_utf8(), v));
        }
    }
    // 2. Scan numeric prefix (digits, `,`, `.`, leading `-`/`−`, scientific `e±N`).
    let bytes = s.as_bytes();
    let mut i = 0usize;
    if s.starts_with('−') {
        i = '−'.len_utf8();
    } else if bytes.first().is_some_and(|b| matches!(b, b'-' | b'+')) {
        i = 1;
    }
    let num_start = i;
    while i < bytes.len() && (bytes[i].is_ascii_digit() || matches!(bytes[i], b'.' | b',')) {
        i += 1;
    }
    if i == num_start {
        return None;
    }
    // Scientific exponent (`1.5e-3`)
    if i < bytes.len() && matches!(bytes[i], b'e' | b'E') {
        let save = i;
        i += 1;
        if i < bytes.len() && matches!(bytes[i], b'-' | b'+') {
            i += 1;
        }
        let exp_start = i;
        while i < bytes.len() && bytes[i].is_ascii_digit() {
            i += 1;
        }
        if i == exp_start {
            i = save;
        }
    }
    let base_str = &s[..i];
    // Trim trailing dot/comma if followed by unit/space
    let clean_end = base_str.trim_end_matches(['.', ',']).len();
    let base_val = parse_locale_number(&s[..clean_end])?;
    let mut end = clean_end;

    // 3. Check simple fraction (`3/4 inch`)
    if end < bytes.len() && bytes[end] == b'/' {
        let mut j = end + 1;
        while j < bytes.len() && bytes[j].is_ascii_digit() {
            j += 1;
        }
        if j > end + 1
            && let Ok(den) = s[end + 1..j].parse::<f64>()
            && den.abs() > f64::EPSILON
        {
            return Some((j, base_val / den));
        }
    }

    // 4. Check mixed fraction (`1 1/2 cup` or `1 ½ cup`)
    let after_ws = s[end..].trim_start();
    let ws_len = s[end..].len() - after_ws.len();
    if ws_len > 0 && !after_ws.is_empty() {
        if let Some(ch) = after_ws.chars().next() {
            let mut buf = [0u8; 4];
            if let Some(fv) = unicode_fraction_value(ch.encode_utf8(&mut buf)) {
                let sign = if base_val < 0.0 { -1.0 } else { 1.0 };
                return Some((end + ws_len + ch.len_utf8(), base_val + sign * fv));
            }
        }
        let ab = after_ws.as_bytes();
        let mut j = 0;
        while j < ab.len() && ab[j].is_ascii_digit() {
            j += 1;
        }
        if j > 0 && j < ab.len() && ab[j] == b'/' {
            let mut k = j + 1;
            while k < ab.len() && ab[k].is_ascii_digit() {
                k += 1;
            }
            if k > j + 1
                && let (Ok(num), Ok(den)) = (
                    after_ws[..j].parse::<f64>(),
                    after_ws[j + 1..k].parse::<f64>(),
                )
                && den.abs() > f64::EPSILON
            {
                let sign = if base_val < 0.0 { -1.0 } else { 1.0 };
                return Some((end + ws_len + k, base_val + sign * (num / den)));
            }
        }
    }

    let _ = &mut end;
    Some((end, base_val))
}

fn try_convert_range(raw: &str, ctx: UnitContext) -> Option<ConversionBundle> {
    let norm = raw.replace(['–', '—'], "-");
    // Find dash separator AFTER the first numeric digit (so `-10--5c` or `-5-5c` don't break).
    let bytes = norm.as_bytes();
    let mut sep_idx = None;
    let mut saw_digit = false;
    for (i, &b) in bytes.iter().enumerate() {
        if b.is_ascii_digit() {
            saw_digit = true;
        } else if b == b'-' && saw_digit {
            sep_idx = Some(i);
            break;
        }
    }
    let sep = sep_idx?;
    let a = parse_locale_number(norm[..sep].trim())?;
    let (b, unit_str) = split_leading_number_and_unit(norm[sep + 1..].trim())?;
    let (def, norm_lbl) = lookup_unit(unit_str, true)?;
    let (dim, sys, ta) = convert_unit_value(a, def, ctx);
    let (_, _, tb) = convert_unit_value(b, def, ctx);
    let mut targets = Vec::new();
    for (ia, ib) in ta.into_iter().zip(tb) {
        let suffix = ia
            .display
            .strip_prefix(&ia.raw_number)
            .unwrap_or("")
            .to_owned();
        let range_disp = format!("{}–{}{}", ia.raw_number, ib.raw_number, suffix);
        targets.push(ConversionItem {
            key: format!("rng_{}", ia.key),
            label: ia.label,
            copy_value: range_disp.clone(),
            display: range_disp,
            raw_number: format!("{}-{}", ia.raw_number, ib.raw_number),
            system: ia.system,
        });
    }
    if targets.is_empty() {
        return None;
    }
    let _ = sys;
    Some(make_bundle(
        dim,
        format!(
            "{}–{} {norm_lbl}",
            format_clean_number(a),
            format_clean_number(b)
        ),
        targets,
    ))
}

fn try_convert_compound(raw: &str, _ctx: UnitContext) -> Option<ConversionBundle> {
    let norm = raw.replace(['′', '’'], "'").replace(['″', '”'], "\"");
    // 1. Feet + Inches: `5' 11"`, `5'11"`, `5 ft 11 in`
    if let Some((ft_s, rest)) = norm.split_once('\'').or_else(|| {
        let low = norm.to_ascii_lowercase();
        if let Some(pos) = low.find("ft") {
            Some((&norm[..pos], &norm[pos + 2..]))
        } else {
            None
        }
    }) && let Ok(ft) = ft_s.trim().parse::<f64>()
    {
        let in_clean = rest
            .trim()
            .trim_end_matches('"')
            .trim_end_matches("inches")
            .trim_end_matches("inch")
            .trim_end_matches("in")
            .trim();
        if !in_clean.is_empty()
            && let Some(inches) = parse_locale_number(in_clean)
            && (0.0..12.0).contains(&inches)
        {
            let total_cm = (ft * 12.0 + inches) * 2.54;
            let total_m = total_cm / 100.0;
            return Some(make_bundle(
                UnitDimension::Length,
                format!(
                    "{}' {}\"",
                    format_clean_number(ft),
                    format_clean_number(inches)
                ),
                vec![
                    make_item(
                        "cmp_cm",
                        "Centimeter",
                        &format_clean_number(total_cm),
                        "cm",
                        UnitSystem::Metric,
                    ),
                    make_item(
                        "cmp_m",
                        "Meter",
                        &format_clean_number(total_m),
                        "m",
                        UnitSystem::Metric,
                    ),
                    make_item(
                        "cmp_in",
                        "Total Inches",
                        &format_clean_number(ft * 12.0 + inches),
                        "in",
                        UnitSystem::Imperial,
                    ),
                ],
            ));
        }
    }

    // 2. Duration compound: `2h 30m`, `1h 15m 20s`
    let tokens: Vec<&str> = raw.split_whitespace().collect();
    if tokens.len() >= 2 && tokens.len() <= 3 {
        let mut total_s = 0.0;
        let mut all_dur = true;
        let mut saw_explicit_dur = false;
        for t in &tokens {
            let Some((v, u)) = split_leading_number_and_unit(t) else {
                all_dur = false;
                break;
            };
            let dur_s = match u.to_ascii_lowercase().as_str() {
                "m" => Some(60.0),
                _ => match lookup_unit(u, true) {
                    Some((UnitDef::Duration { factor_s }, _)) => {
                        saw_explicit_dur = true;
                        Some(factor_s)
                    }
                    _ => None,
                },
            };
            match dur_s {
                Some(factor_s) => total_s += v * factor_s,
                None => {
                    all_dur = false;
                    break;
                }
            }
        }
        if all_dur && saw_explicit_dur && total_s > 0.0 {
            let hms = format_hms(total_s);
            return Some(make_bundle(
                UnitDimension::Duration,
                raw.to_owned(),
                vec![
                    make_item(
                        "cd_min",
                        "Minutes",
                        &format_clean_number(total_s / 60.0),
                        "min",
                        UnitSystem::Neutral,
                    ),
                    make_item(
                        "cd_s",
                        "Seconds",
                        &format_clean_number(total_s),
                        "s",
                        UnitSystem::Neutral,
                    ),
                    make_item(
                        "cd_h",
                        "Hours",
                        &format_clean_number(total_s / 3600.0),
                        "h",
                        UnitSystem::Neutral,
                    ),
                    ConversionItem {
                        key: "cd_hms".to_owned(),
                        label: "HH:MM:SS".to_owned(),
                        display: hms.clone(),
                        raw_number: hms.clone(),
                        copy_value: hms,
                        system: UnitSystem::Neutral,
                    },
                ],
            ));
        }

        // 3. Mass compound: `1 kg 500 g` (pairs of value+unit)
        if tokens.len() == 4
            && let (Some((v1, _)), Some((v2, _))) = (
                parse_leading_fraction_or_number(tokens[0]),
                parse_leading_fraction_or_number(tokens[2]),
            )
        {
            let _ = (v1, v2);
        }
    }
    if tokens.len() == 4
        && let (
            Ok(v1),
            Some((UnitDef::Mass { factor_g: f1, .. }, _)),
            Ok(v2),
            Some((UnitDef::Mass { factor_g: f2, .. }, _)),
        ) = (
            tokens[0].parse::<f64>(),
            lookup_unit(tokens[1], true),
            tokens[2].parse::<f64>(),
            lookup_unit(tokens[3], true),
        )
    {
        let total_g = v1 * f1 + v2 * f2;
        return Some(make_bundle(
            UnitDimension::Mass,
            raw.to_owned(),
            vec![
                make_item(
                    "cm_g",
                    "Gram",
                    &format_clean_number(total_g),
                    "g",
                    UnitSystem::Metric,
                ),
                make_item(
                    "cm_kg",
                    "Kilogram",
                    &format_clean_number(total_g / 1000.0),
                    "kg",
                    UnitSystem::Metric,
                ),
                make_item(
                    "cm_lb",
                    "Pound",
                    &format_clean_number(total_g / 453.592_37),
                    "lb",
                    UnitSystem::Imperial,
                ),
                make_item(
                    "cm_oz",
                    "Ounce (US)",
                    &format_clean_number(total_g / 28.349_523_125),
                    "oz",
                    UnitSystem::Imperial,
                ),
            ],
        ));
    }

    None
}

fn try_convert_dimensions(raw: &str, ctx: UnitContext) -> Option<ConversionBundle> {
    let norm = raw.to_ascii_lowercase().replace(['×', '*'], "x");
    let parts: Vec<&str> = norm.split('x').collect();
    if parts.len() != 2 && parts.len() != 3 {
        return None;
    }
    let last = parts.last()?.trim();
    let (last_val, unit_str) = split_leading_number_and_unit(last)?;
    let (unit_def, norm_lbl) = lookup_unit(unit_str, true)?;

    let mut vals = Vec::with_capacity(parts.len());
    for p in &parts[..parts.len() - 1] {
        let v = parse_locale_number(p.trim())?;
        if v <= 0.0 {
            return None;
        }
        vals.push(v);
    }
    if last_val <= 0.0 {
        return None;
    }
    vals.push(last_val);

    match unit_def {
        UnitDef::Length { factor_m, sys } => {
            let mm_vals: Vec<f64> = vals.iter().map(|v| v * factor_m * 1000.0).collect();
            let in_vals: Vec<f64> = mm_vals.iter().map(|v| v / 25.4).collect();
            let cm_vals: Vec<f64> = mm_vals.iter().map(|v| v / 10.0).collect();
            let mut targets = Vec::new();
            if sys == UnitSystem::Metric {
                let in_str = in_vals
                    .iter()
                    .map(|v| format_clean_number(*v))
                    .collect::<Vec<_>>()
                    .join(" × ");
                targets.push(make_item(
                    "d_in",
                    "Inches",
                    &in_str,
                    "in",
                    UnitSystem::Imperial,
                ));
            } else {
                let cm_str = cm_vals
                    .iter()
                    .map(|v| format_clean_number(*v))
                    .collect::<Vec<_>>()
                    .join(" × ");
                targets.push(make_item(
                    "d_cm",
                    "Centimeters",
                    &cm_str,
                    "cm",
                    UnitSystem::Metric,
                ));
            }
            if vals.len() == 2 {
                let area_m2 = (mm_vals[0] / 1000.0) * (mm_vals[1] / 1000.0);
                let area_cm2 = cm_vals[0] * cm_vals[1];
                let lbl = if area_m2 >= 0.05 { "m²" } else { "cm²" };
                let av = if area_m2 >= 0.05 { area_m2 } else { area_cm2 };
                targets.push(make_item(
                    "d_area",
                    "Area",
                    &format_clean_number(av),
                    lbl,
                    UnitSystem::Metric,
                ));
                if let Some(std_name) = match_paper_standard_mm(mm_vals[0], mm_vals[1]) {
                    targets.push(ConversionItem {
                        key: "d_std".to_owned(),
                        label: "Standard".to_owned(),
                        display: std_name.to_owned(),
                        raw_number: std_name.to_owned(),
                        copy_value: std_name.to_owned(),
                        system: UnitSystem::Neutral,
                    });
                }
                return Some(make_bundle(
                    UnitDimension::Dimension2D,
                    format!(
                        "{} × {} {norm_lbl}",
                        format_clean_number(vals[0]),
                        format_clean_number(vals[1])
                    ),
                    targets,
                ));
            }
            let vol_l = (cm_vals[0] * cm_vals[1] * cm_vals[2]) / 1000.0;
            targets.push(make_item(
                "d_vol",
                "Volume",
                &format_clean_number(vol_l),
                "L",
                UnitSystem::Metric,
            ));
            Some(make_bundle(
                UnitDimension::Dimension3D,
                format!(
                    "{} × {} × {} {norm_lbl}",
                    format_clean_number(vals[0]),
                    format_clean_number(vals[1]),
                    format_clean_number(vals[2])
                ),
                targets,
            ))
        }
        UnitDef::Css { kind: CssKind::Px } if vals.len() == 2 => {
            let dpi = ctx.dpi.max(1.0);
            let mm_w = vals[0] * 25.4 / dpi;
            let mm_h = vals[1] * 25.4 / dpi;
            let mut targets = vec![make_item(
                "d_mm",
                "Print mm",
                &format!(
                    "{} × {}",
                    format_clean_number(mm_w),
                    format_clean_number(mm_h)
                ),
                "mm",
                UnitSystem::Metric,
            )];
            if (vals[0] - 1920.0).abs() <= 20.0 && (vals[1] - 1080.0).abs() <= 20.0 {
                targets.push(ConversionItem {
                    key: "d_std".to_owned(),
                    label: "Standard".to_owned(),
                    display: "FHD (1080p)".to_owned(),
                    raw_number: "FHD".to_owned(),
                    copy_value: "1920×1080 (FHD)".to_owned(),
                    system: UnitSystem::Neutral,
                });
            } else if (vals[0] - 3840.0).abs() <= 40.0 && (vals[1] - 2160.0).abs() <= 22.0 {
                targets.push(ConversionItem {
                    key: "d_std".to_owned(),
                    label: "Standard".to_owned(),
                    display: "4K UHD".to_owned(),
                    raw_number: "4K".to_owned(),
                    copy_value: "3840×2160 (4K)".to_owned(),
                    system: UnitSystem::Neutral,
                });
            }
            Some(make_bundle(
                UnitDimension::Dimension2D,
                format!(
                    "{} × {} px",
                    format_clean_number(vals[0]),
                    format_clean_number(vals[1])
                ),
                targets,
            ))
        }
        _ => None,
    }
}

fn match_paper_standard_mm(a: f64, b: f64) -> Option<&'static str> {
    let (s, l) = if a <= b { (a, b) } else { (b, a) };
    let near = |x: f64, y: f64| ((x - y).abs() / y) <= 0.01;
    if near(s, 297.0) && near(l, 420.0) {
        Some("A3 Paper")
    } else if near(s, 210.0) && near(l, 297.0) {
        Some("A4 Paper")
    } else if near(s, 148.0) && near(l, 210.0) {
        Some("A5 Paper")
    } else if near(s, 215.9) && near(l, 279.4) {
        Some("US Letter")
    } else {
        None
    }
}

fn try_convert_gps(raw: &str) -> Option<ConversionBundle> {
    let (a, b) = raw.split_once(',')?;
    let lat: f64 = a.trim().parse().ok()?;
    let lon: f64 = b.trim().parse().ok()?;
    if !(-90.0..=90.0).contains(&lat) || !(-180.0..=180.0).contains(&lon) {
        return None;
    }
    if !a.contains('.') && !b.contains('.') {
        return None;
    }
    let to_dms = |v: f64, pos: char, neg: char| -> String {
        let dir = if v >= 0.0 { pos } else { neg };
        let abs = v.abs();
        let d = abs.floor() as u32;
        let m_full = (abs - d as f64) * 60.0;
        let m = m_full.floor() as u32;
        let s = (m_full - m as f64) * 60.0;
        format!("{d}°{m}'{s:.1}\"{dir}")
    };
    let dms = format!("{}, {}", to_dms(lat, 'N', 'S'), to_dms(lon, 'E', 'W'));
    let maps = format!("https://maps.google.com/?q={lat},{lon}");
    Some(make_bundle(
        UnitDimension::Gps,
        raw.to_owned(),
        vec![
            ConversionItem {
                key: "gps_dms".to_owned(),
                label: "DMS".to_owned(),
                display: dms.clone(),
                raw_number: dms.clone(),
                copy_value: dms,
                system: UnitSystem::Neutral,
            },
            ConversionItem {
                key: "gps_map".to_owned(),
                label: "Maps Link".to_owned(),
                display: "Google Maps".to_owned(),
                raw_number: maps.clone(),
                copy_value: maps,
                system: UnitSystem::Neutral,
            },
        ],
    ))
}

fn try_convert_number_expr(raw: &str) -> Option<ConversionBundle> {
    let low = raw.to_ascii_lowercase();

    // 1. Hex / Bin / Oct prefixed integer literal
    if let Some(hex) = raw.strip_prefix("0x").or_else(|| raw.strip_prefix("0X"))
        && let Ok(n) = u64::from_str_radix(hex.trim(), 16)
    {
        return Some(integer_base_bundle(n, raw));
    }
    if let Some(bin) = raw.strip_prefix("0b").or_else(|| raw.strip_prefix("0B"))
        && let Ok(n) = u64::from_str_radix(bin.trim(), 2)
    {
        return Some(integer_base_bundle(n, raw));
    }
    if let Some(oct) = raw.strip_prefix("0o").or_else(|| raw.strip_prefix("0O"))
        && let Ok(n) = u64::from_str_radix(oct.trim(), 8)
    {
        return Some(integer_base_bundle(n, raw));
    }

    // 2. Roman numeral (only uppercase 2+ chars or unambiguous single V/X/L/C/D/M)
    if raw.len() >= 2
        && raw
            .bytes()
            .all(|b| matches!(b, b'I' | b'V' | b'X' | b'L' | b'C' | b'D' | b'M'))
        && let Some(n) = from_roman(raw)
    {
        return Some(integer_base_bundle(u64::from(n), raw));
    }

    // 3. Percentage (`25%`, `12,5%`)
    if let Some(pct_s) = raw.strip_suffix('%')
        && let Some(pct) = parse_locale_number(pct_s)
    {
        let dec = pct / 100.0;
        let bps = pct * 100.0;
        let mut targets = vec![
            make_item(
                "n_dec",
                "Decimal",
                &format_clean_number(dec),
                "",
                UnitSystem::Neutral,
            ),
            make_item(
                "n_bps",
                "Basis Points",
                &format_clean_number(bps),
                "bps",
                UnitSystem::Neutral,
            ),
        ];
        if let Some((num, den, approx)) = decimal_to_fraction(dec, 64) {
            let prefix = if approx { "≈ " } else { "" };
            targets.push(ConversionItem {
                key: "n_frac".to_owned(),
                label: "Fraction".to_owned(),
                display: format!("{prefix}{num}/{den}"),
                raw_number: format!("{num}/{den}"),
                copy_value: format!("{num}/{den}"),
                system: UnitSystem::Neutral,
            });
        }
        return Some(make_bundle(
            UnitDimension::Number,
            format!("{}%", format_clean_number(pct)),
            targets,
        ));
    }

    // 4. Local scale words (`5k`, `250k`, `2.5 jt`, `3 rb`, `2 lusin`, `1 kodi`, `1 gross`, `2 rim`)
    if let Some((val, suffix)) = split_leading_number_and_unit(raw) {
        let sl = suffix.to_ascii_lowercase();
        let mult = match sl.as_str() {
            "k" if suffix == "k" => Some((1_000.0, "Thousands")),
            "rb" | "ribu" => Some((1_000.0, "Ribu")),
            "jt" | "juta" => Some((1_000_000.0, "Juta")),
            "miliar" => Some((1_000_000_000.0, "Miliar")),
            "lusin" => Some((12.0, "pcs (Lusin)")),
            "kodi" => Some((20.0, "pcs (Kodi)")),
            "gross" => Some((144.0, "pcs (Gross)")),
            "rim" => Some((500.0, "lembar (Rim)")),
            _ => None,
        };
        if let Some((m, lbl)) = mult {
            let full = val * m;
            let mut targets = vec![make_item(
                "sc_full",
                lbl,
                &format_clean_number(full),
                "",
                UnitSystem::Neutral,
            )];
            if full >= 1000.0 {
                let grouped = crate::finance_tools::format_grouped_number(full, true);
                targets.push(ConversionItem {
                    key: "sc_grp".to_owned(),
                    label: "Formatted".to_owned(),
                    display: grouped.clone(),
                    raw_number: format_clean_number(full),
                    copy_value: grouped,
                    system: UnitSystem::Neutral,
                });
            }
            return Some(make_bundle(UnitDimension::Number, raw.to_owned(), targets));
        }
    }

    // 5. Power (`2^10`, `2**10`, `10^-3`)
    if let Some((base_s, exp_s)) = raw.split_once("**").or_else(|| raw.split_once('^'))
        && let (Some(base), Some(exp)) = (parse_locale_number(base_s), parse_locale_number(exp_s))
    {
        if exp.abs() > 300.0 || base.abs() > 1e100 {
            return None;
        }
        let res = base.powf(exp);
        if !res.is_finite() {
            return None;
        }
        return Some(number_result_bundle(res, raw));
    }

    // 6. Square root (`sqrt(144)`, `√144`)
    let sqrt_inner = raw
        .strip_prefix('√')
        .or_else(|| low.strip_prefix("sqrt(").and_then(|s| s.strip_suffix(')')));
    if let Some(inner) = sqrt_inner
        && let Some(v) = parse_locale_number(inner)
        && v >= 0.0
    {
        let res = v.sqrt();
        if res.is_finite() {
            return Some(number_result_bundle(res, raw));
        }
    }

    // 7. Scientific notation (`1.5e-3`)
    if (low.contains('e') && !low.contains(' '))
        && let Some(v) = parse_locale_number(raw)
    {
        return Some(number_result_bundle(v, raw));
    }

    // 8. Simple fraction (`3/8`, `1/4`)
    if let Some((n_s, d_s)) = raw.split_once('/')
        && !d_s.contains('/')
        && let (Ok(n), Ok(d)) = (n_s.trim().parse::<f64>(), d_s.trim().parse::<f64>())
        && d.abs() > f64::EPSILON
    {
        let dec = n / d;
        if dec.is_finite() {
            return Some(make_bundle(
                UnitDimension::Number,
                raw.to_owned(),
                vec![
                    make_item(
                        "f_dec",
                        "Decimal",
                        &format_clean_number(dec),
                        "",
                        UnitSystem::Neutral,
                    ),
                    make_item(
                        "f_pct",
                        "Percent",
                        &format_clean_number(dec * 100.0),
                        "%",
                        UnitSystem::Neutral,
                    ),
                ],
            ));
        }
    }

    // 9. Plain decimal (`0.25`, `1.500,25`, `255`)
    if let Some(v) = parse_locale_number(raw) {
        if (0.001..=10.0).contains(&v.abs()) && raw.contains(['.', ',']) {
            let mut targets = vec![make_item(
                "n_pct",
                "Percent",
                &format_clean_number(v * 100.0),
                "%",
                UnitSystem::Neutral,
            )];
            if let Some((num, den, approx)) = decimal_to_fraction(v, 64) {
                let prefix = if approx { "≈ " } else { "" };
                targets.push(ConversionItem {
                    key: "n_frac".to_owned(),
                    label: "Fraction".to_owned(),
                    display: format!("{prefix}{num}/{den}"),
                    raw_number: format!("{num}/{den}"),
                    copy_value: format!("{num}/{den}"),
                    system: UnitSystem::Neutral,
                });
            }
            targets.push(make_item(
                "n_bps",
                "Basis Points",
                &format_clean_number(v * 10_000.0),
                "bps",
                UnitSystem::Neutral,
            ));
            return Some(make_bundle(UnitDimension::Number, raw.to_owned(), targets));
        }
        if (v - v.round()).abs() < 1e-9
            && (1.0..=65535.0).contains(&v)
            && raw.bytes().all(|b| b.is_ascii_digit())
        {
            return Some(integer_base_bundle(v.round() as u64, raw));
        }
    }

    None
}

fn number_result_bundle(res: f64, raw: &str) -> ConversionBundle {
    let mut targets = vec![make_item(
        "nr_dec",
        "Decimal",
        &format_clean_number(res),
        "",
        UnitSystem::Neutral,
    )];
    if let Some(compact) = format_compact_number(res) {
        targets.push(ConversionItem {
            key: "nr_cmp".to_owned(),
            label: "Compact".to_owned(),
            display: compact.clone(),
            raw_number: format_clean_number(res),
            copy_value: compact,
            system: UnitSystem::Neutral,
        });
    }
    if res.abs() > 0.0 && res.abs() <= 1.0 {
        targets.push(make_item(
            "nr_pct",
            "Percent",
            &format_clean_number(res * 100.0),
            "%",
            UnitSystem::Neutral,
        ));
    }
    make_bundle(UnitDimension::Number, raw.to_owned(), targets)
}

fn integer_base_bundle(n: u64, raw: &str) -> ConversionBundle {
    let mut targets = vec![
        ConversionItem {
            key: "b_dec".to_owned(),
            label: "Decimal".to_owned(),
            display: n.to_string(),
            raw_number: n.to_string(),
            copy_value: n.to_string(),
            system: UnitSystem::Neutral,
        },
        ConversionItem {
            key: "b_hex".to_owned(),
            label: "Hex".to_owned(),
            display: format!("0x{n:X}"),
            raw_number: format!("{n:X}"),
            copy_value: format!("0x{n:X}"),
            system: UnitSystem::Neutral,
        },
        ConversionItem {
            key: "b_bin".to_owned(),
            label: "Binary".to_owned(),
            display: format!("0b{n:b}"),
            raw_number: format!("{n:b}"),
            copy_value: format!("0b{n:b}"),
            system: UnitSystem::Neutral,
        },
        ConversionItem {
            key: "b_oct".to_owned(),
            label: "Octal".to_owned(),
            display: format!("0o{n:o}"),
            raw_number: format!("{n:o}"),
            copy_value: format!("0o{n:o}"),
            system: UnitSystem::Neutral,
        },
    ];
    if n <= 3999
        && let Some(r) = to_roman(n as u32)
    {
        targets.push(ConversionItem {
            key: "b_rom".to_owned(),
            label: "Roman".to_owned(),
            display: r.clone(),
            raw_number: r.clone(),
            copy_value: r,
            system: UnitSystem::Neutral,
        });
    }
    make_bundle(UnitDimension::Number, raw.to_owned(), targets)
}

// ── High-Confidence Prefix Matcher for Tier B Long-Text Extraction ───────────────────────────

fn match_high_confidence_prefix(
    slice: &str,
    ctx: UnitContext,
) -> Option<(usize, ConversionBundle, UnitSystem)> {
    // Try longest structural matches first:
    // 1. Compound feet+inch (`5' 11"`)
    if let Some(pos) = slice.find('"')
        && (3..=10).contains(&pos)
        && let Some(bundle) = try_convert_compound(&slice[..=pos], ctx)
    {
        return Some((pos + 1, bundle, UnitSystem::Imperial));
    }

    // 2. 3D/2D dimensions (`40x30x20cm`, `210x297mm`)
    let end_dim = scan_unit_token_end(slice, true);
    if end_dim >= 4 {
        let cand = &slice[..end_dim];
        if (cand.contains('x') || cand.contains('×'))
            && let Some(bundle) = try_convert_dimensions(cand, ctx)
        {
            let sys = if cand.to_ascii_lowercase().ends_with("in") {
                UnitSystem::Imperial
            } else {
                UnitSystem::Metric
            };
            return Some((end_dim, bundle, sys));
        }
    }

    // 3. Mixed fraction / leading number + high-confidence unit (`1 1/2 cup`, `2.5kg`, `28 celcius`, `3/4 inch`)
    let (num_end, val) = parse_leading_fraction_or_number(slice)?;
    let after_num = &slice[num_end..];
    let after_trim = after_num.trim_start();
    let ws = after_num.len() - after_trim.len();
    if ws > 2 {
        return None;
    }

    // Scan unit word(s) — allow 1 word or `fl oz` / `derajat c`.
    let unit_len = scan_unit_word_len(after_trim);
    if unit_len == 0 {
        return None;
    }
    let unit_slice = &after_trim[..unit_len];
    let (def, norm_lbl) = lookup_unit(unit_slice, false)?;
    let (dim, sys, mut targets) = convert_unit_value(val, def, ctx);
    if targets.len() > 1 {
        targets.retain(|t| {
            !t.display.ends_with(&format!(" {norm_lbl}")) && !t.display.ends_with(norm_lbl)
        });
    }
    if targets.is_empty() {
        return None;
    }
    let consumed = num_end + ws + unit_len;
    let bundle = make_bundle(
        dim,
        format!("{} {norm_lbl}", format_clean_number(val)),
        targets,
    );
    Some((consumed, bundle, sys))
}

fn scan_unit_token_end(s: &str, allow_x: bool) -> usize {
    let mut end = 0usize;
    for (idx, ch) in s.char_indices() {
        let ok = ch.is_ascii_alphanumeric()
            || matches!(ch, '.' | ',' | '²' | '³' | '°' | '℃' | '℉' | '/')
            || (allow_x && matches!(ch, 'x' | '×'));
        if !ok {
            break;
        }
        end = idx + ch.len_utf8();
    }
    end
}

fn scan_unit_word_len(s: &str) -> usize {
    // Check two-word units first (`fl oz`, `fl. oz.`).
    let low = s.to_ascii_lowercase();
    for two in ["fl. oz.", "fl oz", "cu ft", "cu yd"] {
        if low.starts_with(two) {
            return two.len();
        }
    }
    let mut end = 0usize;
    for (idx, ch) in s.char_indices() {
        let ok = ch.is_alphanumeric() || matches!(ch, '°' | '℃' | '℉' | '²' | '³' | '/' | '^');
        if !ok {
            break;
        }
        end = idx + ch.len_utf8();
    }
    end
}

// ── Tests ────────────────────────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn anti_miss_casual_temperatures_and_ranges() {
        let ctx = UnitContext::default();
        for inp in [
            "36.5c",
            "36,5 c",
            "36.5C",
            "36.5 celcius",
            "36.5 celsius",
            "36.5°C",
        ] {
            let b = resolve_standalone_conversion(inp, ctx).expect(inp);
            assert_eq!(b.dimension, UnitDimension::Temperature);
            assert!(
                b.inline_subtext.contains("97.7°F"),
                "{inp}: {}",
                b.inline_subtext
            );
        }
        let f = resolve_standalone_conversion("98f", ctx).expect("98f");
        assert!(f.inline_subtext.contains("36.6667°C"));
        let k1 = resolve_standalone_conversion("300 kelvin", ctx).expect("300 kelvin");
        let k2 = resolve_standalone_conversion("300 K", ctx).expect("300 K");
        assert!(k1.inline_subtext.contains("26.85°C"));
        assert!(k2.inline_subtext.contains("26.85°C"));
        let neg = resolve_standalone_conversion("-10c", ctx).expect("-10c");
        assert!(neg.inline_subtext.contains("14°F"));
        let rng = resolve_standalone_conversion("20-25c", ctx).expect("20-25c");
        assert!(
            rng.inline_subtext.contains("68–77°F"),
            "got {}",
            rng.inline_subtext
        );
    }

    #[test]
    fn anti_miss_numbers_powers_fractions_and_locale() {
        let ctx = UnitContext::default();
        let dec = resolve_standalone_conversion("0.25", ctx).expect("0.25");
        assert!(dec.inline_subtext.contains("25%"));
        assert!(dec.inline_subtext.contains("1/4"));
        let pct = resolve_standalone_conversion("12,5%", ctx).expect("12,5%");
        assert!(pct.inline_subtext.contains("0.125"));
        let pow = resolve_standalone_conversion("2^10", ctx).expect("2^10");
        assert!(pow.inline_subtext.contains("1024"));
        let sci = resolve_standalone_conversion("1.5e-3", ctx).expect("1.5e-3");
        assert!(sci.inline_subtext.contains("0.0015"));
        let sq = resolve_standalone_conversion("√144", ctx).expect("√144");
        assert!(sq.inline_subtext.contains("12"));
        let frac = resolve_standalone_conversion("3/8", ctx).expect("3/8");
        assert!(frac.inline_subtext.contains("0.375"));
        assert_eq!(parse_locale_number("1.500,25"), Some(1500.25));
        assert_eq!(parse_locale_number("1,500.25"), Some(1500.25));
        assert_eq!(parse_locale_number("1.500.000"), Some(1_500_000.0));
        assert_eq!(from_roman("XIV"), Some(14));
        assert_eq!(to_roman(2026).as_deref(), Some("MMXXVI"));
    }

    #[test]
    fn anti_miss_dimensions_compounds_css_and_ons_vs_oz() {
        let ctx = UnitContext::default();
        let a4 = resolve_standalone_conversion("210x297mm", ctx).expect("A4");
        assert!(a4.targets.iter().any(|t| t.display == "A4 Paper"));
        let area = resolve_standalone_conversion("120 m2", ctx).expect("120 m2");
        assert_eq!(area.dimension, UnitDimension::Area);
        let ht = resolve_standalone_conversion("5' 11\"", ctx).expect("height");
        assert!(
            ht.inline_subtext.contains("180.34 cm"),
            "got {}",
            ht.inline_subtext
        );
        let cup = resolve_standalone_conversion("1 1/2 cup", ctx).expect("1 1/2 cup");
        assert!(
            cup.inline_subtext.contains("354.8824 ml"),
            "got {}",
            cup.inline_subtext
        );
        let dur = resolve_standalone_conversion("2h 30m", ctx).expect("2h 30m");
        assert!(dur.inline_subtext.contains("150 min"));
        let px = resolve_standalone_conversion("24px", ctx).expect("24px");
        assert!(px.inline_subtext.contains("1.5rem"));
        assert!(px.inline_subtext.contains("18pt"));
        let ons = resolve_standalone_conversion("2 ons", ctx).expect("2 ons");
        assert!(ons.inline_subtext.contains("200 g"));
        let oz = resolve_standalone_conversion("2 oz", ctx).expect("2 oz");
        assert!(oz.inline_subtext.contains("56.699 g"));

        // Additional requested conversions: mg<->ml (water), m3<->ft3<->yd3, kg<->stone, oz<->ml.
        let mgml = resolve_standalone_conversion("500 mg to ml", ctx).expect("mg->ml");
        assert!(mgml.inline_subtext.contains("0.5 ml"));
        let m3ft3 = resolve_standalone_conversion("2 m3 to ft3", ctx).expect("m3->ft3");
        assert!(m3ft3.inline_subtext.contains("70.6293 ft³"));
        let ft3yd3 = resolve_standalone_conversion("27 ft3 to yd3", ctx).expect("ft3->yd3");
        assert!(ft3yd3.inline_subtext.contains("1 yd³"));
        let kgst = resolve_standalone_conversion("70 kg to stone", ctx).expect("kg->st");
        assert!(kgst.inline_subtext.contains("11.0231 st"));
        let stkg = resolve_standalone_conversion("10 stone to kg", ctx).expect("st->kg");
        assert!(stkg.inline_subtext.contains("63.5029 kg"));
        let ozml = resolve_standalone_conversion("8 oz to ml", ctx).expect("oz->ml");
        assert!(ozml.inline_subtext.contains("236.5882 ml"));
    }

    #[test]
    fn anti_miss_punctuation_adjacency_in_long_text() {
        let ctx = UnitContext::default();
        let text = "paket (2.5kg), ukuran 40x30x20cm; suhu 28 celcius.";
        let spans = extract_unit_spans(text, ctx, false);
        assert!(
            spans.iter().any(|s| s.original == "2.5kg"),
            "spans: {spans:?}"
        );
        assert!(
            spans.iter().any(|s| s.original == "40x30x20cm"),
            "spans: {spans:?}"
        );
        assert!(
            spans.iter().any(|s| s.original == "28 celcius"),
            "spans: {spans:?}"
        );
    }

    #[test]
    fn anti_false_detection_and_math_safety() {
        let ctx = UnitContext::default();
        // `5k` is thousands, NOT Kelvin!
        let five_k = resolve_standalone_conversion("5k", ctx).expect("5k");
        assert_eq!(five_k.dimension, UnitDimension::Number);
        assert!(five_k.inline_subtext.contains("5000"));
        assert!(!five_k.inline_subtext.contains("°C"));

        // Protected standalone tokens must reject (never become temperature/unit).
        for bad in [
            "#30c",
            "INV-30C",
            "RTX-4090",
            "https://site.com/item-5kg",
            "v2.1.0",
        ] {
            assert!(
                resolve_standalone_conversion(bad, ctx).is_none(),
                "should reject {bad}"
            );
        }
        // `0x30c` is a Hex integer literal (780), NOT Celsius temperature!
        let hex_lit = resolve_standalone_conversion("0x30c", ctx).expect("hex literal");
        assert_eq!(hex_lit.dimension, UnitDimension::Number);
        assert!(!hex_lit.inline_subtext.contains("°C"));
        assert!(!hex_lit.inline_subtext.contains("°F"));

        // Long-text prose false positives must produce zero unit spans.
        let prose = "Beli paket 3 in 1, login in 5s, var_10m, #30c, INV-30C, https://site.com/item-5kg v2.1.0";
        assert!(extract_unit_spans(prose, ctx, false).is_empty());

        // Case-sensitive Mbps vs MB/s.
        let mbps = resolve_standalone_conversion("150 Mbps", ctx).expect("Mbps");
        assert!(mbps.inline_subtext.contains("18.75 MB/s"));
        let mbs = resolve_standalone_conversion("150 MB/s", ctx).expect("MB/s");
        assert!(mbs.inline_subtext.contains("1200 Mbps"));

        // Overflow / div-zero / IEEE artifact safety.
        assert!(resolve_standalone_conversion("99^999", ctx).is_none());
        assert!(resolve_standalone_conversion("5/0", ctx).is_none());
        assert_eq!(format_clean_number(0.1 + 0.2), "0.3");

        // Sensitive item returns 0 chips and 0 batch convert.
        assert!(extract_unit_spans("5 kg and 10 lb", ctx, true).is_empty());
        assert!(batch_convert_units_in_text("5 lb and 10 oz", ctx, true).is_none());
    }

    #[test]
    fn batch_convert_and_span_replace_preserve_utf8_emoji_and_urls() {
        let ctx = UnitContext::default();
        let recipe = "🔥 Bake at 350°F with 2 lb flour & https://example.com/item-5kg?a=1 🧁";
        let res = batch_convert_units_in_text(recipe, ctx, false).expect("batch convert");
        assert_eq!(res.direction, BatchConvertDirection::ImperialToMetric);
        assert_eq!(res.count, 2);
        assert!(res.converted_text.contains("🔥"));
        assert!(res.converted_text.contains("🧁"));
        assert!(
            res.converted_text
                .contains("https://example.com/item-5kg?a=1")
        );
        assert!(res.converted_text.contains("°C"));
        assert!(res.converted_text.contains("kg"));

        let spans = extract_unit_spans(recipe, ctx, false);
        let first = &spans[0];
        let replaced =
            replace_span_in_text(recipe, first.start, first.end, "176.67°C").expect("replace");
        assert!(replaced.contains("176.67°C"));
        assert!(replaced.contains("https://example.com/item-5kg?a=1"));
        assert!(replaced.contains("🔥"));
    }
}
