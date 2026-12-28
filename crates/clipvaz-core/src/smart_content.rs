//! Pure, zero-dependency, bounded Smart Content detectors (`P3-01`, `FR-17`, `NEG-32`)
//! and offline text/format transformations (`P3-02`, `FR-18`, `AC-18.3`).
//! Strictly offline: zero network calls, zero dynamic regex, zero allocations beyond input bounds.

pub const MAX_DETECT_BYTES: usize = 16_384;
pub const MAX_TRANSFORM_BYTES: usize = 65_536;
const MAX_JSON_DEPTH: usize = 32;

/// Detected semantic content type for a clipboard text item (`FR-17`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SmartKind {
    HexColor(u32),
    Jwt,
    Json,
    Url,
    Email,
    Uuid,
    Base64,
}

impl SmartKind {
    /// Short quiet badge label for UI rows.
    pub const fn badge_label(self) -> &'static str {
        match self {
            Self::HexColor(_) => "HEX",
            Self::Jwt => "JWT",
            Self::Json => "JSON",
            Self::Url => "URL",
            Self::Email => "MAIL",
            Self::Uuid => "UUID",
            Self::Base64 => "B64",
        }
    }
}

/// Supported offline 1-click transformations (`P3-02`, `FR-18`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransformOp {
    FormatJsonPretty,
    MinifyJson,
    DecodeJwt,
    DecodeBase64,
    EncodeBase64,
    HexToRgb,
    StripUrlTracking,
    Uppercase,
    Lowercase,
    TitleCase,
    SentenceCase,
    TrimLines,
    CollapseSpaces,
    RemoveBlankLines,
    OneSentencePerLine,
    AddLineNumbers,
    SortLinesAsc,
    RemoveDuplicateLinesKeepOrder,
    ReverseText,
    SortUniqueLines,
    JoinLines,
    UnwrapPdfParagraphs,
    BeautifyCode,
    MinifyCode,
    UrlEncode,
    UrlDecode,
    JsonStringEscape,
    JsonStringUnescape,
    HashSha256,
    HashSha512,
    HashBlake3,
    HashMd5,
    CamelCase,
    SnakeCase,
    KebabCase,
    PascalCase,
    QueryToJson,
    JsonToQuery,
    HexToHsl,
    HexToOklch,
    OptimizeSvg,
    SvgToCssDataUri,
    ExtractEmails,
    ExtractPhonesWa,
    MaskPii,
    HtmlEntityEncode,
    HtmlEntityDecode,
    SlugifySafeFilename,
    StripEnvValues,
    ConfigToJson,
    ConfigToYaml,
    ConfigToToml,
    CurlExtractUrl,
    CurlStripHeaders,
    CurlToFetch,
    CurlToPythonRequests,
    IsoToUnix,
    UlidToIso,
    SwapPathSlashes,
    AspectRatioCopy,
    AspectRatioScale50,
    AspectRatioScale200,
    NormalizeChatLog,
    FinanceSwapUsId,
    FinanceRawNumber,
}

/// Detects the most specific `SmartKind` for `raw` within `MAX_DETECT_BYTES` (`NEG-32`).
pub fn detect_smart_kind(raw: &str) -> Option<SmartKind> {
    if raw.is_empty() || raw.len() > MAX_DETECT_BYTES {
        return None;
    }
    let s = raw.trim();
    if s.is_empty() {
        return None;
    }
    if let Some(rgb) = crate::color::parse_hex_rgb(s) {
        return Some(SmartKind::HexColor(rgb));
    }
    if is_valid_uuid(s) {
        return Some(SmartKind::Uuid);
    }
    if is_safe_http_url(s) {
        return Some(SmartKind::Url);
    }
    if is_valid_email(s) {
        return Some(SmartKind::Email);
    }
    if decode_jwt_parts(s).is_some() {
        return Some(SmartKind::Jwt);
    }
    if (s.starts_with('{') && s.ends_with('}') || s.starts_with('[') && s.ends_with(']'))
        && validate_json(s)
    {
        return Some(SmartKind::Json);
    }
    if decode_base64_utf8_strict(s).is_some() {
        return Some(SmartKind::Base64);
    }
    None
}

/// Applies a bounded offline transformation (`P3-02`, `FR-18`) without mutating source data.
pub fn apply_transform(raw: &str, op: TransformOp) -> Result<String, &'static str> {
    if raw.len() > MAX_TRANSFORM_BYTES {
        return Err("Input exceeds 64 KiB transform limit");
    }
    let trimmed = raw.trim();
    match op {
        TransformOp::FormatJsonPretty => format_json(trimmed, true),
        TransformOp::MinifyJson => format_json(trimmed, false),
        TransformOp::DecodeJwt => decode_jwt_pretty(trimmed),
        TransformOp::DecodeBase64 => {
            decode_base64_utf8_strict(trimmed).ok_or("Not valid UTF-8 Base64")
        }
        TransformOp::EncodeBase64 => Ok(encode_base64(raw.as_bytes())),
        TransformOp::HexToRgb => {
            let rgb = crate::color::parse_hex_rgb(trimmed)
                .ok_or("Not a valid #RGB or #RRGGBB hex color")?;
            let r = (rgb >> 16) & 0xff;
            let g = (rgb >> 8) & 0xff;
            let b = rgb & 0xff;
            Ok(format!("rgb({r}, {g}, {b})"))
        }
        TransformOp::StripUrlTracking => strip_url_tracking(trimmed),
        TransformOp::Uppercase => Ok(raw.to_uppercase()),
        TransformOp::Lowercase => Ok(raw.to_lowercase()),
        TransformOp::TitleCase => Ok(to_title_case(raw)),
        TransformOp::SentenceCase => Ok(to_sentence_case(raw)),
        TransformOp::TrimLines => Ok(trim_lines(raw)),
        TransformOp::CollapseSpaces => Ok(collapse_extra_spaces(raw)),
        TransformOp::RemoveBlankLines => Ok(remove_blank_lines(raw)),
        TransformOp::OneSentencePerLine => Ok(one_sentence_per_line(raw)),
        TransformOp::AddLineNumbers => Ok(add_line_numbers(raw)),
        TransformOp::SortLinesAsc => Ok(sort_lines_asc(raw)),
        TransformOp::RemoveDuplicateLinesKeepOrder => Ok(remove_duplicate_lines_keep_order(raw)),
        TransformOp::ReverseText => Ok(reverse_text_chars(raw)),
        TransformOp::SortUniqueLines => Ok(sort_unique_lines(raw)),
        TransformOp::JoinLines => Ok(join_lines(raw)),
        TransformOp::UnwrapPdfParagraphs => Ok(unwrap_pdf_paragraphs(raw)),
        TransformOp::BeautifyCode => Ok(crate::code_format::beautify_code(raw, None)),
        TransformOp::MinifyCode => Ok(crate::code_format::minify_code(raw, None)),
        TransformOp::UrlEncode => Ok(crate::dev_tools::url_encode_any(raw)),
        TransformOp::UrlDecode => crate::dev_tools::url_decode_any(raw),
        TransformOp::JsonStringEscape => Ok(crate::dev_tools::json_string_escape(raw)),
        TransformOp::JsonStringUnescape => crate::dev_tools::json_string_unescape(raw),
        TransformOp::HashSha256 => Ok(crate::dev_tools::sha256_hex(raw.as_bytes())),
        TransformOp::HashSha512 => Ok(crate::dev_tools::sha512_hex(raw.as_bytes())),
        TransformOp::HashBlake3 => Ok(crate::dev_tools::blake3_hex(raw.as_bytes())),
        TransformOp::HashMd5 => Ok(crate::dev_tools::md5_hex(raw.as_bytes())),
        TransformOp::CamelCase => Ok(crate::role_tools::convert_identifier_case(
            raw,
            crate::role_tools::CaseStyle::Camel,
        )),
        TransformOp::SnakeCase => Ok(crate::role_tools::convert_identifier_case(
            raw,
            crate::role_tools::CaseStyle::Snake,
        )),
        TransformOp::KebabCase => Ok(crate::role_tools::convert_identifier_case(
            raw,
            crate::role_tools::CaseStyle::Kebab,
        )),
        TransformOp::PascalCase => Ok(crate::role_tools::convert_identifier_case(
            raw,
            crate::role_tools::CaseStyle::Pascal,
        )),
        TransformOp::QueryToJson => crate::role_tools::query_string_to_json(trimmed),
        TransformOp::JsonToQuery => crate::role_tools::json_object_to_query_string(trimmed),
        TransformOp::HexToHsl => crate::role_tools::hex_to_hsl_string(trimmed),
        TransformOp::HexToOklch => crate::role_tools::hex_to_oklch_string(trimmed),
        TransformOp::OptimizeSvg => crate::role_tools::optimize_svg(trimmed),
        TransformOp::SvgToCssDataUri => crate::role_tools::svg_to_css_data_uri(trimmed),
        TransformOp::ExtractEmails => crate::role_tools::extract_emails(raw),
        TransformOp::ExtractPhonesWa => crate::role_tools::extract_and_normalize_phones_wa(raw),
        TransformOp::MaskPii => Ok(crate::role_tools::mask_pii_text(raw)),
        TransformOp::HtmlEntityEncode => Ok(crate::mini_tools::html_entity_encode(raw)),
        TransformOp::HtmlEntityDecode => Ok(crate::mini_tools::html_entity_decode(raw)),
        TransformOp::SlugifySafeFilename => Ok(crate::mini_tools::slugify_safe_filename(raw)),
        TransformOp::StripEnvValues => crate::mini_tools::strip_env_values(raw),
        TransformOp::ConfigToJson => {
            crate::mini_tools::convert_config_format(raw, crate::mini_tools::ConfigFormat::Json)
        }
        TransformOp::ConfigToYaml => {
            crate::mini_tools::convert_config_format(raw, crate::mini_tools::ConfigFormat::Yaml)
        }
        TransformOp::ConfigToToml => {
            crate::mini_tools::convert_config_format(raw, crate::mini_tools::ConfigFormat::Toml)
        }
        TransformOp::CurlExtractUrl => crate::context_tools::curl_extract_url(trimmed),
        TransformOp::CurlStripHeaders => crate::context_tools::curl_strip_headers(trimmed),
        TransformOp::CurlToFetch => crate::context_tools::curl_to_fetch(trimmed),
        TransformOp::CurlToPythonRequests => crate::context_tools::curl_to_python_requests(trimmed),
        TransformOp::IsoToUnix => crate::context_tools::iso_to_unix_secs(trimmed)
            .map(|s| s.to_string())
            .ok_or("Not a valid ISO-8601 UTC timestamp"),
        TransformOp::UlidToIso => {
            crate::context_tools::ulid_to_iso_utc(trimmed).ok_or("Not a valid 26-char ULID")
        }
        TransformOp::SwapPathSlashes => crate::context_tools::swap_path_slashes(trimmed),
        TransformOp::AspectRatioCopy => crate::context_tools::detect_aspect_ratio(trimmed)
            .map(|ar| ar.ratio_label())
            .ok_or("Not a valid WxH resolution"),
        TransformOp::AspectRatioScale50 => crate::context_tools::detect_aspect_ratio(trimmed)
            .map(|ar| ar.scaled(1, 2))
            .ok_or("Not a valid WxH resolution"),
        TransformOp::AspectRatioScale200 => crate::context_tools::detect_aspect_ratio(trimmed)
            .map(|ar| ar.scaled(2, 1))
            .ok_or("Not a valid WxH resolution"),
        TransformOp::NormalizeChatLog => crate::context_tools::normalize_chat_log(raw),
        TransformOp::FinanceSwapUsId => crate::finance_tools::swap_us_id_number(trimmed),
        TransformOp::FinanceRawNumber => crate::finance_tools::extract_raw_number(trimmed),
    }
}

fn is_valid_uuid(s: &str) -> bool {
    let b = s.as_bytes();
    if b.len() != 36 {
        return false;
    }
    for (i, &ch) in b.iter().enumerate() {
        let is_dash = matches!(i, 8 | 13 | 18 | 23);
        if is_dash {
            if ch != b'-' {
                return false;
            }
        } else if !ch.is_ascii_hexdigit() {
            return false;
        }
    }
    true
}

fn is_safe_http_url(s: &str) -> bool {
    if s.contains(char::is_whitespace) {
        return false;
    }
    let rest = s
        .strip_prefix("https://")
        .or_else(|| s.strip_prefix("http://"));
    let Some(host_and_path) = rest else {
        return false;
    };
    let host = host_and_path.split(['/', '?', '#']).next().unwrap_or("");
    let host_no_port = host.split(':').next().unwrap_or("");
    !host_no_port.is_empty()
        && (host_no_port.contains('.') || host_no_port.eq_ignore_ascii_case("localhost"))
}

fn is_valid_email(s: &str) -> bool {
    if s.len() > 254 || s.contains(char::is_whitespace) {
        return false;
    }
    let mut parts = s.split('@');
    let (Some(local), Some(domain), None) = (parts.next(), parts.next(), parts.next()) else {
        return false;
    };
    if local.is_empty() || domain.len() < 3 || !domain.contains('.') {
        return false;
    }
    if domain.starts_with('.') || domain.ends_with('.') || domain.contains("..") {
        return false;
    }
    local
        .bytes()
        .all(|c| c.is_ascii_alphanumeric() || b"._%+-".contains(&c))
        && domain
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || c == b'.' || c == b'-')
}

/// Canonical predicate for known URL tracking query parameters (`utm_*`, `fbclid`, `gclid`, etc.).
pub fn is_url_tracking_param(key: &str) -> bool {
    let k = key.to_ascii_lowercase();
    k.starts_with("utm_")
        || matches!(
            k.as_str(),
            "fbclid"
                | "gclid"
                | "dclid"
                | "msclkid"
                | "yclid"
                | "mc_cid"
                | "mc_eid"
                | "igshid"
                | "si"
                | "spm"
                | "ref_src"
                | "ref_url"
        )
}

fn strip_url_tracking(s: &str) -> Result<String, &'static str> {
    if !is_safe_http_url(s) {
        return Err("Not a valid HTTP(S) URL");
    }
    let (without_frag, frag) = match s.split_once('#') {
        Some((before, f)) => (before, Some(f)),
        None => (s, None),
    };
    let Some((base, query)) = without_frag.split_once('?') else {
        return Ok(s.to_owned());
    };
    let kept: Vec<&str> = query
        .split('&')
        .filter(|pair| !pair.is_empty())
        .filter(|pair| !is_url_tracking_param(pair.split('=').next().unwrap_or("")))
        .collect();
    let mut out = String::from(base);
    if !kept.is_empty() {
        out.push('?');
        out.push_str(&kept.join("&"));
    }
    if let Some(f) = frag {
        out.push('#');
        out.push_str(f);
    }
    Ok(out)
}

fn to_title_case(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut at_word_start = true;
    for ch in raw.chars() {
        if ch.is_alphanumeric() {
            if at_word_start {
                for up in ch.to_uppercase() {
                    out.push(up);
                }
                at_word_start = false;
            } else {
                for lo in ch.to_lowercase() {
                    out.push(lo);
                }
            }
        } else {
            out.push(ch);
            at_word_start = true;
        }
    }
    out
}

fn to_sentence_case(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut at_sentence_start = true;
    for ch in raw.chars() {
        if ch.is_alphanumeric() {
            if at_sentence_start {
                for up in ch.to_uppercase() {
                    out.push(up);
                }
                at_sentence_start = false;
            } else {
                for lo in ch.to_lowercase() {
                    out.push(lo);
                }
            }
        } else {
            out.push(ch);
            if matches!(ch, '.' | '!' | '?' | '\n') {
                at_sentence_start = true;
            }
        }
    }
    out
}

fn collapse_extra_spaces(raw: &str) -> String {
    raw.split('\n')
        .map(|line| {
            let line = line.strip_suffix('\r').unwrap_or(line);
            let mut out = String::with_capacity(line.len());
            let mut prev_ws = false;
            for ch in line.chars() {
                if ch == ' ' || ch == '\t' {
                    if !prev_ws {
                        out.push(' ');
                        prev_ws = true;
                    }
                } else {
                    out.push(ch);
                    prev_ws = false;
                }
            }
            out
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn remove_blank_lines(raw: &str) -> String {
    raw.lines()
        .filter(|l| !l.trim().is_empty())
        .collect::<Vec<_>>()
        .join("\n")
}

fn is_common_abbrev(word_lower: &str) -> bool {
    matches!(
        word_lower,
        "mr" | "mrs"
            | "ms"
            | "dr"
            | "prof"
            | "sr"
            | "jr"
            | "st"
            | "vs"
            | "etc"
            | "e.g"
            | "i.e"
            | "no"
            | "vol"
            | "fig"
            | "al"
            | "pt"
            | "tbk"
            | "jl"
    )
}

fn one_sentence_per_line(raw: &str) -> String {
    let normalized = raw
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    let chars: Vec<char> = normalized.chars().collect();
    let mut sentences: Vec<String> = Vec::new();
    let mut cur = String::new();
    let mut i = 0usize;
    while i < chars.len() {
        let ch = chars[i];
        cur.push(ch);
        let is_term = matches!(ch, '.' | '!' | '?');
        if is_term {
            let mut look = i + 1;
            while look < chars.len() && matches!(chars[look], '"' | '\'' | ')' | ']') {
                cur.push(chars[look]);
                look += 1;
            }
            let next_is_ws = look < chars.len() && chars[look].is_whitespace();
            let prev_is_digit = i > 0 && chars[i - 1].is_ascii_digit();
            let next_after_ws_digit = look + 1 < chars.len() && chars[look + 1].is_ascii_digit();
            let last_word = cur
                .trim_end_matches(['.', '!', '?', '"', '\'', ')', ']'])
                .rsplit(|c: char| c.is_whitespace())
                .next()
                .unwrap_or("")
                .to_ascii_lowercase();
            let skip_split = ch == '.'
                && (is_common_abbrev(&last_word)
                    || (last_word.len() == 1
                        && last_word.chars().all(|c| c.is_ascii_alphabetic()))
                    || (prev_is_digit && next_after_ws_digit)
                    || (look < chars.len() && chars[look].is_ascii_digit()));
            if next_is_ws && !skip_split {
                let s = cur.trim();
                if !s.is_empty() {
                    sentences.push(s.to_owned());
                }
                cur.clear();
                while look < chars.len() && chars[look].is_whitespace() {
                    look += 1;
                }
                i = look;
                continue;
            }
            i = look;
            continue;
        }
        i += 1;
    }
    let tail = cur.trim();
    if !tail.is_empty() {
        sentences.push(tail.to_owned());
    }
    sentences.join("\n")
}

fn add_line_numbers(raw: &str) -> String {
    raw.lines()
        .enumerate()
        .map(|(idx, line)| format!("{}. {line}", idx + 1))
        .collect::<Vec<_>>()
        .join("\n")
}

fn sort_lines_asc(raw: &str) -> String {
    let mut lines: Vec<&str> = raw.lines().collect();
    lines.sort_by(|a, b| {
        a.to_lowercase()
            .cmp(&b.to_lowercase())
            .then_with(|| a.cmp(b))
    });
    lines.join("\n")
}

fn remove_duplicate_lines_keep_order(raw: &str) -> String {
    let mut seen = std::collections::HashSet::new();
    let mut out = Vec::new();
    for line in raw.lines() {
        if seen.insert(line) {
            out.push(line);
        }
    }
    out.join("\n")
}

fn reverse_text_chars(raw: &str) -> String {
    raw.chars().rev().collect()
}

fn trim_lines(raw: &str) -> String {
    let mut lines: Vec<&str> = raw.lines().map(str::trim).collect();
    while lines.first().is_some_and(|l| l.is_empty()) {
        lines.remove(0);
    }
    while lines.last().is_some_and(|l| l.is_empty()) {
        lines.pop();
    }
    lines.join("\n")
}

fn sort_unique_lines(raw: &str) -> String {
    let mut unique: Vec<&str> = Vec::new();
    for line in raw.lines().map(str::trim).filter(|l| !l.is_empty()) {
        if !unique.iter().any(|u| u.eq_ignore_ascii_case(line)) {
            unique.push(line);
        }
    }
    unique.sort_by_key(|a| a.to_ascii_lowercase());
    unique.join("\n")
}

fn join_lines(raw: &str) -> String {
    raw.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

/// Unwraps hard-wrapped PDF paragraphs (`FR-18`):
/// - Rejoins hyphenated word breaks (`algo-\nrithm` -> `algorithm`).
/// - Joins soft single newlines into spaces.
/// - Preserves blank-line paragraph breaks and list items (`- `, `* `, `1. `).
fn unwrap_pdf_paragraphs(raw: &str) -> String {
    let mut paragraphs: Vec<String> = Vec::new();
    let mut current = String::new();

    for raw_line in raw.lines() {
        let line = raw_line.trim();
        if line.is_empty() {
            if !current.is_empty() {
                paragraphs.push(std::mem::take(&mut current));
            }
            continue;
        }
        let is_bullet = line.starts_with("- ")
            || line.starts_with("* ")
            || line.starts_with("• ")
            || line
                .split_once(". ")
                .is_some_and(|(num, _)| !num.is_empty() && num.bytes().all(|b| b.is_ascii_digit()));
        if is_bullet && !current.is_empty() {
            paragraphs.push(std::mem::take(&mut current));
        }
        if current.is_empty() {
            current.push_str(line);
        } else if current.ends_with('-')
            && !current.ends_with("--")
            && line.chars().next().is_some_and(|c| c.is_lowercase())
        {
            current.pop();
            current.push_str(line);
        } else {
            current.push(' ');
            current.push_str(line);
        }
    }
    if !current.is_empty() {
        paragraphs.push(current);
    }
    paragraphs.join("\n\n")
}

fn decode_jwt_parts(s: &str) -> Option<(String, String)> {
    if s.contains(char::is_whitespace) {
        return None;
    }
    let mut segs = s.split('.');
    let (Some(h), Some(p), Some(sig), None) = (segs.next(), segs.next(), segs.next(), segs.next())
    else {
        return None;
    };
    if h.len() < 4 || p.len() < 4 || sig.is_empty() {
        return None;
    }
    let h_json = String::from_utf8(decode_base64_bytes(h, true)?).ok()?;
    let p_json = String::from_utf8(decode_base64_bytes(p, true)?).ok()?;
    if !(h_json.trim().starts_with('{') && validate_json(h_json.trim())) {
        return None;
    }
    if !(p_json.trim().starts_with('{') && validate_json(p_json.trim())) {
        return None;
    }
    Some((h_json, p_json))
}

fn decode_jwt_pretty(s: &str) -> Result<String, &'static str> {
    let (header, payload) = decode_jwt_parts(s).ok_or("Not a valid JWT")?;
    let h_fmt = format_json(header.trim(), true)?;
    let p_fmt = format_json(payload.trim(), true)?;
    Ok(format!("// Header\n{h_fmt}\n\n// Payload\n{p_fmt}"))
}

fn decode_base64_utf8_strict(s: &str) -> Option<String> {
    if s.len() < 16 || !s.len().is_multiple_of(4) || s.contains(char::is_whitespace) {
        return None;
    }
    // Avoid false positives on plain hex strings or single words without Base64 structure.
    let bytes = decode_base64_bytes(s, false)?;
    let text = String::from_utf8(bytes).ok()?;
    if text.is_empty() {
        return None;
    }
    let printable = text
        .chars()
        .all(|c| !c.is_control() || matches!(c, '\n' | '\r' | '\t'));
    printable.then_some(text)
}

fn decode_base64_bytes(s: &str, url_safe: bool) -> Option<Vec<u8>> {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity((bytes.len() * 3) / 4);
    let mut buf = 0u32;
    let mut bits = 0u8;
    let mut seen_pad = false;
    for &b in bytes {
        if b == b'=' {
            seen_pad = true;
            continue;
        }
        if seen_pad {
            return None;
        }
        let val = match b {
            b'A'..=b'Z' => b - b'A',
            b'a'..=b'z' => b - b'a' + 26,
            b'0'..=b'9' => b - b'0' + 52,
            b'+' if !url_safe => 62,
            b'/' if !url_safe => 63,
            b'-' if url_safe => 62,
            b'_' if url_safe => 63,
            _ => return None,
        };
        buf = (buf << 6) | u32::from(val);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push(((buf >> bits) & 0xff) as u8);
        }
    }
    Some(out)
}

pub fn encode_base64(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = u32::from(chunk[0]);
        let b1 = if chunk.len() > 1 {
            u32::from(chunk[1])
        } else {
            0
        };
        let b2 = if chunk.len() > 2 {
            u32::from(chunk[2])
        } else {
            0
        };
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((n >> 18) & 0x3f) as usize] as char);
        out.push(TABLE[((n >> 12) & 0x3f) as usize] as char);
        out.push(if chunk.len() > 1 {
            TABLE[((n >> 6) & 0x3f) as usize] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            TABLE[(n & 0x3f) as usize] as char
        } else {
            '='
        });
    }
    out
}

/// Zero-dependency bounded recursive-descent JSON validator & pretty/minify formatter.
fn validate_json(s: &str) -> bool {
    let mut p = JsonParser {
        bytes: s.as_bytes(),
        pos: 0,
    };
    p.skip_ws();
    p.parse_value(0, None, false).is_ok() && {
        p.skip_ws();
        p.pos == p.bytes.len()
    }
}

fn format_json(s: &str, pretty: bool) -> Result<String, &'static str> {
    let mut p = JsonParser {
        bytes: s.as_bytes(),
        pos: 0,
    };
    let mut out = String::with_capacity(s.len() + if pretty { s.len() / 2 } else { 0 });
    p.skip_ws();
    p.parse_value(0, Some(&mut out), pretty)?;
    p.skip_ws();
    if p.pos != p.bytes.len() {
        return Err("Trailing characters after JSON value");
    }
    Ok(out)
}

struct JsonParser<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> JsonParser<'a> {
    fn skip_ws(&mut self) {
        while self.pos < self.bytes.len()
            && matches!(self.bytes[self.pos], b' ' | b'\t' | b'\r' | b'\n')
        {
            self.pos += 1;
        }
    }

    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn parse_value(
        &mut self,
        depth: usize,
        mut out: Option<&mut String>,
        pretty: bool,
    ) -> Result<(), &'static str> {
        if depth > MAX_JSON_DEPTH {
            return Err("JSON nesting depth exceeded");
        }
        self.skip_ws();
        match self.peek() {
            Some(b'{') => self.parse_object(depth, out, pretty),
            Some(b'[') => self.parse_array(depth, out, pretty),
            Some(b'"') => self.parse_string(out),
            Some(b't') => self.parse_literal(b"true", out),
            Some(b'f') => self.parse_literal(b"false", out),
            Some(b'n') => self.parse_literal(b"null", out),
            Some(b'-' | b'0'..=b'9') => self.parse_number(&mut out),
            _ => Err("Invalid JSON value"),
        }
    }

    fn parse_literal(&mut self, lit: &[u8], out: Option<&mut String>) -> Result<(), &'static str> {
        if self.bytes[self.pos..].starts_with(lit) {
            self.pos += lit.len();
            if let Some(buf) = out {
                buf.push_str(std::str::from_utf8(lit).unwrap_or(""));
            }
            Ok(())
        } else {
            Err("Invalid JSON literal")
        }
    }

    fn parse_string(&mut self, out: Option<&mut String>) -> Result<(), &'static str> {
        let start = self.pos;
        if self.peek() != Some(b'"') {
            return Err("Expected '\"'");
        }
        self.pos += 1;
        while self.pos < self.bytes.len() {
            match self.bytes[self.pos] {
                b'"' => {
                    self.pos += 1;
                    if let Some(buf) = out {
                        let slice = std::str::from_utf8(&self.bytes[start..self.pos])
                            .map_err(|_| "Invalid UTF-8")?;
                        buf.push_str(slice);
                    }
                    return Ok(());
                }
                b'\\' => {
                    self.pos += 1;
                    let Some(esc) = self.peek() else {
                        return Err("Unterminated escape");
                    };
                    if esc == b'u' {
                        if self.pos + 5 > self.bytes.len()
                            || !self.bytes[self.pos + 1..self.pos + 5]
                                .iter()
                                .all(u8::is_ascii_hexdigit)
                        {
                            return Err("Invalid \\u escape");
                        }
                        self.pos += 5;
                    } else if matches!(esc, b'"' | b'\\' | b'/' | b'b' | b'f' | b'n' | b'r' | b't')
                    {
                        self.pos += 1;
                    } else {
                        return Err("Invalid JSON escape");
                    }
                }
                0x00..=0x1f => return Err("Unescaped control char in JSON string"),
                _ => self.pos += 1,
            }
        }
        Err("Unterminated JSON string")
    }

    fn parse_number(&mut self, out: &mut Option<&mut String>) -> Result<(), &'static str> {
        let start = self.pos;
        if self.peek() == Some(b'-') {
            self.pos += 1;
        }
        match self.peek() {
            Some(b'0') => self.pos += 1,
            Some(b'1'..=b'9') => {
                while self.peek().is_some_and(|c| c.is_ascii_digit()) {
                    self.pos += 1;
                }
            }
            _ => return Err("Invalid JSON number"),
        }
        if self.peek() == Some(b'.') {
            self.pos += 1;
            if !self.peek().is_some_and(|c| c.is_ascii_digit()) {
                return Err("Invalid fraction in JSON number");
            }
            while self.peek().is_some_and(|c| c.is_ascii_digit()) {
                self.pos += 1;
            }
        }
        if matches!(self.peek(), Some(b'e' | b'E')) {
            self.pos += 1;
            if matches!(self.peek(), Some(b'+' | b'-')) {
                self.pos += 1;
            }
            if !self.peek().is_some_and(|c| c.is_ascii_digit()) {
                return Err("Invalid exponent in JSON number");
            }
            while self.peek().is_some_and(|c| c.is_ascii_digit()) {
                self.pos += 1;
            }
        }
        if let Some(buf) = out.as_deref_mut() {
            let slice =
                std::str::from_utf8(&self.bytes[start..self.pos]).map_err(|_| "Invalid UTF-8")?;
            buf.push_str(slice);
        }
        Ok(())
    }

    fn parse_object(
        &mut self,
        depth: usize,
        mut out: Option<&mut String>,
        pretty: bool,
    ) -> Result<(), &'static str> {
        self.pos += 1; // '{'
        self.skip_ws();
        if self.peek() == Some(b'}') {
            self.pos += 1;
            if let Some(buf) = out.as_deref_mut() {
                buf.push_str("{}");
            }
            return Ok(());
        }
        if let Some(buf) = out.as_deref_mut() {
            buf.push('{');
        }
        let mut first = true;
        loop {
            self.skip_ws();
            if let Some(buf) = out.as_deref_mut() {
                if !first {
                    buf.push(',');
                }
                if pretty {
                    buf.push('\n');
                    push_indent(buf, depth + 1);
                }
            }
            first = false;
            self.parse_string(out.as_deref_mut())?;
            self.skip_ws();
            if self.peek() != Some(b':') {
                return Err("Expected ':' in JSON object");
            }
            self.pos += 1;
            if let Some(buf) = out.as_deref_mut() {
                buf.push_str(if pretty { ": " } else { ":" });
            }
            self.parse_value(depth + 1, out.as_deref_mut(), pretty)?;
            self.skip_ws();
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b'}') => {
                    self.pos += 1;
                    if let Some(buf) = out.as_deref_mut() {
                        if pretty {
                            buf.push('\n');
                            push_indent(buf, depth);
                        }
                        buf.push('}');
                    }
                    return Ok(());
                }
                _ => return Err("Expected ',' or '}' in JSON object"),
            }
        }
    }

    fn parse_array(
        &mut self,
        depth: usize,
        mut out: Option<&mut String>,
        pretty: bool,
    ) -> Result<(), &'static str> {
        self.pos += 1; // '['
        self.skip_ws();
        if self.peek() == Some(b']') {
            self.pos += 1;
            if let Some(buf) = out.as_deref_mut() {
                buf.push_str("[]");
            }
            return Ok(());
        }
        if let Some(buf) = out.as_deref_mut() {
            buf.push('[');
        }
        let mut first = true;
        loop {
            self.skip_ws();
            if let Some(buf) = out.as_deref_mut() {
                if !first {
                    buf.push(',');
                }
                if pretty {
                    buf.push('\n');
                    push_indent(buf, depth + 1);
                }
            }
            first = false;
            self.parse_value(depth + 1, out.as_deref_mut(), pretty)?;
            self.skip_ws();
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b']') => {
                    self.pos += 1;
                    if let Some(buf) = out.as_deref_mut() {
                        if pretty {
                            buf.push('\n');
                            push_indent(buf, depth);
                        }
                        buf.push(']');
                    }
                    return Ok(());
                }
                _ => return Err("Expected ',' or ']' in JSON array"),
            }
        }
    }
}

fn push_indent(buf: &mut String, depth: usize) {
    for _ in 0..depth {
        buf.push_str("  ");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn golden_detectors_and_false_positives() {
        assert_eq!(
            detect_smart_kind("#3b82f6"),
            Some(SmartKind::HexColor(0x3b82f6))
        );
        assert_eq!(
            detect_smart_kind("#fff"),
            Some(SmartKind::HexColor(0xffffff))
        );
        assert_eq!(detect_smart_kind("#12345"), None);

        assert_eq!(
            detect_smart_kind("550e8400-e29b-41d4-a716-446655440000"),
            Some(SmartKind::Uuid)
        );
        assert_eq!(
            detect_smart_kind("https://example.com/docs?utm_source=x&id=42"),
            Some(SmartKind::Url)
        );
        assert_eq!(detect_smart_kind("javascript:alert(1)"), None);
        assert_eq!(detect_smart_kind("dev@clipvaz.app"), Some(SmartKind::Email));
        assert_eq!(detect_smart_kind("not an email@foo.com"), None);

        let jwt = "eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9.eyJzdWIiOiIxMjM0NTY3ODkwIiwibmFtZSI6IkNsaXB2YXoifQ.SflKxwRJSMeKKF2QT4fwpMeJf36POk6yJV_adQssw5c";
        assert_eq!(detect_smart_kind(jwt), Some(SmartKind::Jwt));
        assert_eq!(detect_smart_kind("a.b.c"), None);

        assert_eq!(
            detect_smart_kind(r#"{"a":1,"b":[true,null]}"#),
            Some(SmartKind::Json)
        );
        assert_eq!(detect_smart_kind(r#"{"broken": }"#), None);

        let b64 = encode_base64(b"hello clipvaz offline");
        assert_eq!(detect_smart_kind(&b64), Some(SmartKind::Base64));
        assert_eq!(detect_smart_kind("normal plain sentence"), None);
    }

    #[test]
    fn offline_transforms_preserve_accuracy_and_enforce_bounds() {
        let pretty = apply_transform(r#"{"a":1,"b":[2,3]}"#, TransformOp::FormatJsonPretty)
            .expect("pretty json");
        assert!(pretty.contains("\n  \"a\": 1,"));
        let min = apply_transform(&pretty, TransformOp::MinifyJson).expect("minify json");
        assert_eq!(min, r#"{"a":1,"b":[2,3]}"#);

        let jwt = "eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9.eyJzdWIiOiIxMjM0NTY3ODkwIiwibmFtZSI6IkNsaXB2YXoifQ.sig";
        let decoded_jwt = apply_transform(jwt, TransformOp::DecodeJwt).expect("decode jwt");
        assert!(decoded_jwt.contains("\"name\": \"Clipvaz\""));

        let b64 = apply_transform("hello world!", TransformOp::EncodeBase64).expect("enc");
        assert_eq!(
            apply_transform(&b64, TransformOp::DecodeBase64).expect("dec"),
            "hello world!"
        );

        assert_eq!(
            apply_transform("#3b82f6", TransformOp::HexToRgb).expect("rgb"),
            "rgb(59, 130, 246)"
        );
        assert_eq!(
            apply_transform(
                "https://site.dev/page?utm_source=x&id=7&fbclid=99#top",
                TransformOp::StripUrlTracking
            )
            .expect("strip"),
            "https://site.dev/page?id=7#top"
        );
        assert_eq!(
            apply_transform("hello world", TransformOp::TitleCase).expect("title"),
            "Hello World"
        );

        // NEG-32 bounds: oversized inputs fail cleanly without panicking.
        let huge = "a".repeat(MAX_TRANSFORM_BYTES + 1);
        assert!(apply_transform(&huge, TransformOp::Uppercase).is_err());
        assert_eq!(detect_smart_kind(&huge), None);

        // Deeply nested JSON is rejected cleanly.
        let deep = format!(
            "{}{}",
            "[".repeat(MAX_JSON_DEPTH + 4),
            "]".repeat(MAX_JSON_DEPTH + 4)
        );
        assert!(apply_transform(&deep, TransformOp::FormatJsonPretty).is_err());
    }

    #[test]
    fn multiline_cleanup_transforms_handle_trim_sort_join_and_pdf_unwrap() {
        assert_eq!(
            apply_transform("  \n  alpha  \n\tbeta\t\n  ", TransformOp::TrimLines).expect("trim"),
            "alpha\nbeta"
        );
        assert_eq!(
            apply_transform(
                "banana\nApple\nbanana\ncherry",
                TransformOp::SortUniqueLines
            )
            .expect("sort"),
            "Apple\nbanana\ncherry"
        );
        assert_eq!(
            apply_transform("line one\n\nline two\nline three", TransformOp::JoinLines)
                .expect("join"),
            "line one line two line three"
        );
        let pdf =
            "This is a hard-wrapped para-\ngraph from a PDF file.\n\n- First item\n- Second item";
        assert_eq!(
            apply_transform(pdf, TransformOp::UnwrapPdfParagraphs).expect("unwrap"),
            "This is a hard-wrapped paragraph from a PDF file.\n\n- First item\n\n- Second item"
        );
    }

    #[test]
    fn every_transform_op_succeeds_on_valid_input_and_rejects_invalid_without_panic() {
        let jwt = "eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9.eyJzdWIiOiIxMjMifQ.sig";
        let b64 = encode_base64(b"hello clipvaz test");
        let cases: Vec<(TransformOp, &str)> = vec![
            (TransformOp::FormatJsonPretty, r#"{"a":1}"#),
            (TransformOp::MinifyJson, "{\n  \"a\": 1\n}"),
            (TransformOp::DecodeJwt, jwt),
            (TransformOp::DecodeBase64, &b64),
            (TransformOp::EncodeBase64, "hello"),
            (TransformOp::HexToRgb, "#3b82f6"),
            (
                TransformOp::StripUrlTracking,
                "https://example.com/?a=1&utm_source=x",
            ),
            (TransformOp::Uppercase, "abc"),
            (TransformOp::Lowercase, "ABC"),
            (TransformOp::TitleCase, "hello world"),
            (TransformOp::SentenceCase, "hELLO WORLD. tHIS IS rust!"),
            (TransformOp::TrimLines, "  a  \n  b  "),
            (TransformOp::CollapseSpaces, "a   \t  b\n\nc  d"),
            (TransformOp::RemoveBlankLines, "a\n\n  \nb"),
            (TransformOp::OneSentencePerLine, "First. Second! Third?"),
            (TransformOp::AddLineNumbers, "alpha\nbeta"),
            (TransformOp::SortLinesAsc, "c\na\nb\na"),
            (
                TransformOp::RemoveDuplicateLinesKeepOrder,
                "beta\nalpha\nbeta\ngamma",
            ),
            (TransformOp::ReverseText, "aé😀"),
            (TransformOp::SortUniqueLines, "b\na\nb"),
            (TransformOp::JoinLines, "a\nb"),
            (TransformOp::UnwrapPdfParagraphs, "para-\ngraph"),
            (TransformOp::BeautifyCode, "fn main(){let x=1;}"),
            (TransformOp::MinifyCode, "fn main() {\n    let x = 1;\n}"),
            (TransformOp::UrlEncode, "a b&c"),
            (TransformOp::UrlDecode, "a%20b%26c"),
            (TransformOp::JsonStringEscape, "a\"b"),
            (TransformOp::JsonStringUnescape, "\"a\\\"b\""),
            (TransformOp::HashSha256, "clipvaz"),
            (TransformOp::HashSha512, "clipvaz"),
            (TransformOp::HashBlake3, "clipvaz"),
            (TransformOp::HashMd5, "clipvaz"),
            (TransformOp::CamelCase, "hello_world"),
            (TransformOp::SnakeCase, "helloWorld"),
            (TransformOp::KebabCase, "helloWorld"),
            (TransformOp::PascalCase, "hello_world"),
            (TransformOp::QueryToJson, "a=1&b=two"),
            (TransformOp::JsonToQuery, r#"{"a":"1","b":"two"}"#),
            (TransformOp::HexToHsl, "#3b82f6"),
            (TransformOp::HexToOklch, "#3b82f6"),
            (TransformOp::OptimizeSvg, "<svg><!-- c -->  <path/></svg>"),
            (TransformOp::SvgToCssDataUri, "<svg></svg>"),
            (TransformOp::ExtractEmails, "contact dev@clipvaz.app today"),
            (TransformOp::ExtractPhonesWa, "WA 0812-3456-7890"),
            (TransformOp::MaskPii, "email dev@clipvaz.app"),
            (TransformOp::HtmlEntityEncode, "<a>&b"),
            (TransformOp::HtmlEntityDecode, "&lt;a&gt;&amp;b"),
            (TransformOp::SlugifySafeFilename, "Report: Q1/2026!"),
            (TransformOp::StripEnvValues, "API_KEY=secret\nPORT=8080"),
            (TransformOp::ConfigToJson, "host: localhost\nport: 8080"),
            (
                TransformOp::ConfigToYaml,
                r#"{"host":"localhost","port":8080}"#,
            ),
            (
                TransformOp::ConfigToToml,
                r#"{"host":"localhost","port":8080}"#,
            ),
            (
                TransformOp::CurlExtractUrl,
                "curl -H \"Auth: x\" https://example.com/api",
            ),
            (
                TransformOp::CurlStripHeaders,
                "curl -H \"Auth: x\" https://example.com/api",
            ),
            (
                TransformOp::CurlToFetch,
                "curl -X POST https://example.com/api",
            ),
            (
                TransformOp::CurlToPythonRequests,
                "curl -X POST https://example.com/api",
            ),
            (TransformOp::IsoToUnix, "2026-01-01T00:00:00Z"),
            (TransformOp::UlidToIso, "01ARZ3NDEKTSV4RRFFQ69G5FAV"),
            (TransformOp::SwapPathSlashes, r"C:\Users\demo\file.txt"),
            (TransformOp::AspectRatioCopy, "1920x1080"),
            (TransformOp::AspectRatioScale50, "1920x1080"),
            (TransformOp::AspectRatioScale200, "1920x1080"),
            (
                TransformOp::NormalizeChatLog,
                "[12:00] Alice: hi\n[12:01] Bob: hello",
            ),
            (TransformOp::FinanceSwapUsId, "1,250.50"),
            (TransformOp::FinanceRawNumber, "Rp 1.450.000,50"),
        ];
        for (op, sample) in cases {
            assert!(
                apply_transform(sample, op).is_ok(),
                "{op:?} failed on valid sample {sample:?}"
            );
            // Invalid/empty inputs must never panic.
            let _ = apply_transform("", op);
            let _ = apply_transform("not-valid-input-🚀", op);
        }
        // Specific behavioral assertions for basic cleanup transforms.
        assert_eq!(
            apply_transform(
                "beta\nalpha\nbeta\ngamma\nalpha",
                TransformOp::RemoveDuplicateLinesKeepOrder
            )
            .unwrap(),
            "beta\nalpha\ngamma"
        );
        assert_eq!(
            apply_transform("c\na\nb\na", TransformOp::SortLinesAsc).unwrap(),
            "a\na\nb\nc"
        );
        assert_eq!(
            apply_transform("foo   \t  bar\n\nbaz  qux", TransformOp::CollapseSpaces).unwrap(),
            "foo bar\n\nbaz qux"
        );
        assert_eq!(
            apply_transform("foo\n\n  \nbaz", TransformOp::RemoveBlankLines).unwrap(),
            "foo\nbaz"
        );
        assert_eq!(
            apply_transform("hELLO WORLD. tHIS IS rust! ok?", TransformOp::SentenceCase).unwrap(),
            "Hello world. This is rust! Ok?"
        );
        assert_eq!(
            apply_transform(
                "First sentence. Second sentence! Third?",
                TransformOp::OneSentencePerLine
            )
            .unwrap(),
            "First sentence.\nSecond sentence!\nThird?"
        );
        assert_eq!(
            apply_transform(
                "Dr. Smith arrived. Next day!",
                TransformOp::OneSentencePerLine
            )
            .unwrap(),
            "Dr. Smith arrived.\nNext day!"
        );
        assert_eq!(
            apply_transform("alpha\nbeta", TransformOp::AddLineNumbers).unwrap(),
            "1. alpha\n2. beta"
        );
        assert_eq!(
            apply_transform("aé😀", TransformOp::ReverseText).unwrap(),
            "😀éa"
        );
        let oversized = "a".repeat(MAX_TRANSFORM_BYTES + 1);
        assert!(apply_transform(&oversized, TransformOp::ReverseText).is_err());
        assert_eq!(
            apply_transform("abc", TransformOp::HashSha512)
                .unwrap()
                .len(),
            128
        );
    }
}
