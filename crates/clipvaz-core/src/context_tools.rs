//! Contextual Programmer, Designer, and Chat-Log tools (pure Rust, zero external crates):
//! - **Programmer:** JWT `exp` expiry subtext, cURL parser (`Extract URL`, `Strip Headers`,
//!   `fetch()`, Python `requests`), ISO-8601 ↔ Unix & ULID → UTC timestamp, File Path `Swap \ ↔ /`.
//! - **Designer:** CSS `linear-gradient` / `box-shadow` visual swatch parsing, Aspect Ratio helper
//!   (`1920x1080` → `16:9` + quick `50%` / `200%` scale).
//! - **Admin/CS:** Contextual WhatsApp / Chat log normalizer (`[12/12 10:01] Budi: ...`).

use crate::color::parse_hex_rgb;
use crate::dev_tools::format_timestamp_iso_utc;

/// Parsed aspect ratio & quick-scale metadata for resolution text like `1920x1080`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AspectRatioInfo {
    pub width: u32,
    pub height: u32,
    pub ratio_w: u32,
    pub ratio_h: u32,
}

impl AspectRatioInfo {
    pub fn ratio_label(&self) -> String {
        format!("{}:{}", self.ratio_w, self.ratio_h)
    }

    pub fn subtext(&self) -> String {
        format!(
            "{}:{} · 50%: {}×{} · 2×: {}×{}",
            self.ratio_w,
            self.ratio_h,
            (self.width / 2).max(1),
            (self.height / 2).max(1),
            self.width.saturating_mul(2),
            self.height.saturating_mul(2)
        )
    }

    pub fn scaled(&self, num: u32, den: u32) -> String {
        let w = (self.width.saturating_mul(num) / den.max(1)).max(1);
        let h = (self.height.saturating_mul(num) / den.max(1)).max(1);
        format!("{w}x{h}")
    }
}

// ── 1. Programmer: JWT `exp` Subtext ─────────────────────────────────────────

/// Extracts a concise expiry status subtext from a JWT's `"exp"` claim relative to `now_secs`.
/// Example outputs: `"Expired 2h ago"`, `"Valid 5d"`, `"Valid 30m"`, `"JWT · No exp"`.
pub fn jwt_expiry_subtext(raw: &str, now_secs: i64) -> Option<String> {
    let s = raw.trim();
    let mut parts = s.split('.');
    let header_b64 = parts.next()?;
    let payload_b64 = parts.next()?;
    let sig_b64 = parts.next()?;
    if parts.next().is_some()
        || !header_b64.starts_with("eyJ")
        || payload_b64.len() < 4
        || sig_b64.len() < 3
    {
        return None;
    }
    let payload_bytes = decode_base64url(payload_b64)?;
    let payload = std::str::from_utf8(&payload_bytes).ok()?;
    if !payload.trim_start().starts_with('{') {
        return None;
    }
    let Some(exp) = extract_json_int_field(payload, "exp") else {
        return Some("JWT · No exp".to_owned());
    };
    let delta = exp - now_secs;
    if delta <= 0 {
        Some(format!(
            "JWT · Expired {} ago",
            format_short_duration(-delta)
        ))
    } else {
        Some(format!("JWT · Valid {}", format_short_duration(delta)))
    }
}

fn format_short_duration(secs: i64) -> String {
    let s = secs.max(0);
    if s < 60 {
        format!("{s}s")
    } else if s < 3_600 {
        format!("{}m", s / 60)
    } else if s < 86_400 {
        format!("{}h", s / 3_600)
    } else {
        format!("{}d", s / 86_400)
    }
}

fn extract_json_int_field(json: &str, key: &str) -> Option<i64> {
    let needle = format!("\"{key}\"");
    let pos = json.find(&needle)?;
    let rest = &json[pos + needle.len()..];
    let after_colon = rest.trim_start().strip_prefix(':')?.trim_start();
    let num_end = after_colon
        .find(|c: char| !c.is_ascii_digit() && c != '-')
        .unwrap_or(after_colon.len());
    after_colon[..num_end].parse::<i64>().ok()
}

fn decode_base64url(input: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(input.len() * 3 / 4);
    let mut buf = 0u32;
    let mut bits = 0u8;
    for b in input.bytes() {
        let val = match b {
            b'A'..=b'Z' => b - b'A',
            b'a'..=b'z' => b - b'a' + 26,
            b'0'..=b'9' => b - b'0' + 52,
            b'-' | b'+' => 62,
            b'_' | b'/' => 63,
            b'=' => break,
            _ => return None,
        };
        buf = (buf << 6) | u32::from(val);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((buf >> bits) as u8);
        }
    }
    Some(out)
}

// ── 2. Programmer: cURL Parser & Converters ──────────────────────────────────

#[derive(Debug, Clone)]
struct ParsedCurl {
    method: String,
    url: String,
    headers: Vec<(String, String)>,
    body: Option<String>,
}

/// Returns `true` if `raw` is a recognizable `curl ...` HTTP command.
pub fn is_curl_command(raw: &str) -> bool {
    parse_curl(raw).is_some()
}

fn tokenize_shell(raw: &str) -> Vec<String> {
    let cleaned = raw.replace("\\\r\n", " ").replace("\\\n", " ");
    let mut tokens = Vec::new();
    let mut cur = String::new();
    let mut quote: Option<char> = None;
    let mut chars = cleaned.chars().peekable();
    while let Some(c) = chars.next() {
        if let Some(q) = quote {
            if c == '\\' && q == '"' {
                if let Some(next) = chars.next() {
                    cur.push(next);
                }
            } else if c == q {
                quote = None;
            } else {
                cur.push(c);
            }
        } else if c == '\'' || c == '"' {
            quote = Some(c);
        } else if c.is_whitespace() {
            if !cur.is_empty() {
                tokens.push(std::mem::take(&mut cur));
            }
        } else {
            cur.push(c);
        }
    }
    if !cur.is_empty() {
        tokens.push(cur);
    }
    tokens
}

fn parse_curl(raw: &str) -> Option<ParsedCurl> {
    let trimmed = raw.trim();
    if trimmed.len() > 32_768 {
        return None;
    }
    let tokens = tokenize_shell(trimmed);
    let first = tokens.first()?.to_ascii_lowercase();
    if first != "curl" && first != "curl.exe" {
        return None;
    }
    let mut method: Option<String> = None;
    let mut url: Option<String> = None;
    let mut headers: Vec<(String, String)> = Vec::new();
    let mut body: Option<String> = None;
    let mut i = 1usize;
    while i < tokens.len() {
        let tok = tokens[i].as_str();
        match tok {
            "-X" | "--request" if i + 1 < tokens.len() => {
                method = Some(tokens[i + 1].to_ascii_uppercase());
                i += 2;
            }
            "-H" | "--header" if i + 1 < tokens.len() => {
                if let Some((k, v)) = tokens[i + 1].split_once(':') {
                    headers.push((k.trim().to_owned(), v.trim().to_owned()));
                }
                i += 2;
            }
            "-d" | "--data" | "--data-raw" | "--data-binary" | "--json" if i + 1 < tokens.len() => {
                body = Some(tokens[i + 1].clone());
                if tok == "--json" {
                    headers.push(("Content-Type".to_owned(), "application/json".to_owned()));
                }
                i += 2;
            }
            "--url" if i + 1 < tokens.len() => {
                url = Some(tokens[i + 1].clone());
                i += 2;
            }
            t if t.starts_with("http://") || t.starts_with("https://") => {
                if url.is_none() {
                    url = Some(t.to_owned());
                }
                i += 1;
            }
            _ => {
                i += 1;
            }
        }
    }
    let url = url?;
    let method = method.unwrap_or_else(|| {
        if body.is_some() {
            "POST".to_owned()
        } else {
            "GET".to_owned()
        }
    });
    Some(ParsedCurl {
        method,
        url,
        headers,
        body,
    })
}

pub fn curl_extract_url(raw: &str) -> Result<String, &'static str> {
    parse_curl(raw)
        .map(|c| c.url)
        .ok_or("Not a valid cURL command")
}

pub fn curl_strip_headers(raw: &str) -> Result<String, &'static str> {
    let c = parse_curl(raw).ok_or("Not a valid cURL command")?;
    let mut out = format!("curl -X {} '{}'", c.method, c.url);
    if let Some(body) = c.body {
        let escaped = body.replace('\'', "'\\''");
        out.push_str(&format!(" -d '{escaped}'"));
    }
    Ok(out)
}

pub fn curl_to_fetch(raw: &str) -> Result<String, &'static str> {
    let c = parse_curl(raw).ok_or("Not a valid cURL command")?;
    if c.method == "GET" && c.headers.is_empty() && c.body.is_none() {
        return Ok(format!(
            "const res = await fetch(\"{}\");",
            escape_js(&c.url)
        ));
    }
    let mut lines = vec![format!(
        "const res = await fetch(\"{}\", {{",
        escape_js(&c.url)
    )];
    lines.push(format!("  method: \"{}\",", c.method));
    if !c.headers.is_empty() {
        lines.push("  headers: {".to_owned());
        for (k, v) in &c.headers {
            lines.push(format!("    \"{}\": \"{}\",", escape_js(k), escape_js(v)));
        }
        lines.push("  },".to_owned());
    }
    if let Some(body) = &c.body {
        lines.push(format!("  body: \"{}\",", escape_js(body)));
    }
    lines.push("});".to_owned());
    Ok(lines.join("\n"))
}

pub fn curl_to_python_requests(raw: &str) -> Result<String, &'static str> {
    let c = parse_curl(raw).ok_or("Not a valid cURL command")?;
    let fn_name = c.method.to_ascii_lowercase();
    let mut args = vec![format!("\"{}\"", escape_js(&c.url))];
    if !c.headers.is_empty() {
        let hdrs: Vec<String> = c
            .headers
            .iter()
            .map(|(k, v)| format!("\"{}\": \"{}\"", escape_js(k), escape_js(v)))
            .collect();
        args.push(format!("headers={{{}}}", hdrs.join(", ")));
    }
    if let Some(body) = &c.body {
        args.push(format!("data=\"{}\"", escape_js(body)));
    }
    Ok(format!(
        "import requests\nres = requests.{fn_name}({})",
        args.join(", ")
    ))
}

fn escape_js(s: &str) -> String {
    s.replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('\n', "\\n")
        .replace('\r', "")
}

// ── 3. Programmer: ISO-8601 ↔ Unix, ULID → Timestamp, File Paths ─────────────

/// Parses an ISO-8601 UTC timestamp (`YYYY-MM-DDTHH:MM:SSZ` or `YYYY-MM-DD HH:MM:SS`) into Unix seconds.
pub fn iso_to_unix_secs(raw: &str) -> Option<i64> {
    let s = raw.trim();
    if s.len() < 19 || s.len() > 35 {
        return None;
    }
    let b = s.as_bytes();
    if b[4] != b'-' || b[7] != b'-' || (b[10] != b'T' && b[10] != b't' && b[10] != b' ') {
        return None;
    }
    if b[13] != b':' || b[16] != b':' {
        return None;
    }
    let year: i64 = s[0..4].parse().ok()?;
    let month: u32 = s[5..7].parse().ok()?;
    let day: u32 = s[8..10].parse().ok()?;
    let hour: i64 = s[11..13].parse().ok()?;
    let min: i64 = s[14..16].parse().ok()?;
    let sec: i64 = s[17..19].parse().ok()?;
    if !(1970..=2100).contains(&year)
        || !(1..=12).contains(&month)
        || !(1..=31).contains(&day)
        || hour > 23
        || min > 59
        || sec > 59
    {
        return None;
    }
    let days = days_from_civil(year, month, day);
    Some(days * 86_400 + hour * 3_600 + min * 60 + sec)
}

pub(crate) fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let y = if month <= 2 { year - 1 } else { year };
    let era = y.div_euclid(400);
    let yoe = (y - era * 400) as u32;
    let m = if month > 2 { month - 3 } else { month + 9 };
    let doy = (153 * m + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + i64::from(doe) - 719_468
}

/// Howard Hinnant's civil-from-days algorithm (days since 1970-01-01 -> `(year, month, day)`).
pub fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = y + i64::from(m <= 2);
    (year, m as u32, d as u32)
}

/// Validates a Gregorian calendar date `(year, month 1..=12, day 1..=days_in_month)`.
pub fn is_valid_calendar_date(year: i32, month: u32, day: u32) -> bool {
    let leap = (year % 4 == 0 && year % 100 != 0) || (year % 400 == 0);
    let max_day = match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if leap => 29,
        2 => 28,
        _ => return false,
    };
    (1..=max_day).contains(&day)
}

/// Decodes a 26-character Crockford Base32 ULID's 48-bit millisecond timestamp into ISO-8601 UTC.
pub fn ulid_to_iso_utc(raw: &str) -> Option<String> {
    let s = raw.trim();
    if s.len() != 26 {
        return None;
    }
    let mut ts_ms: u64 = 0;
    for (idx, b) in s.bytes().enumerate() {
        let val = crockford_val(b)?;
        if idx == 0 && val > 7 {
            return None; // 48-bit overflow guard
        }
        if idx < 10 {
            ts_ms = (ts_ms << 5) | u64::from(val);
        }
    }
    let secs = ts_ms / 1_000;
    // Reasonable ULID epoch sanity window (2015..=2100) to avoid false positives on random 26-char IDs.
    if !(1_420_070_400..=4_102_444_800).contains(&secs) {
        return None;
    }
    Some(format_timestamp_iso_utc(secs))
}

fn crockford_val(b: u8) -> Option<u8> {
    match b.to_ascii_uppercase() {
        b'0'..=b'9' => Some(b - b'0'),
        b'A'..=b'H' => Some(b.to_ascii_uppercase() - b'A' + 10),
        b'J' | b'K' => Some(b.to_ascii_uppercase() - b'A' + 9),
        b'M' | b'N' => Some(b.to_ascii_uppercase() - b'A' + 8),
        b'P'..=b'T' => Some(b.to_ascii_uppercase() - b'A' + 7),
        b'V'..=b'Z' => Some(b.to_ascii_uppercase() - b'A' + 6),
        _ => None,
    }
}

/// Detects whether single-line text is a Windows (`C:\...`, `\\srv\...`) or Unix (`/usr/...`, `~/...`) path.
pub fn is_text_file_path(raw: &str) -> bool {
    let s = raw.trim().trim_matches('"');
    if s.len() < 4 || s.len() > 512 || s.contains('\n') || s.contains('\r') {
        return false;
    }
    if s.starts_with("http://") || s.starts_with("https://") {
        return false;
    }
    let b = s.as_bytes();
    let is_win_drive = b.len() >= 3
        && b[0].is_ascii_alphabetic()
        && b[1] == b':'
        && (b[2] == b'\\' || b[2] == b'/');
    let is_unc = s.starts_with("\\\\") && s[2..].contains('\\');
    let is_unix = (s.starts_with('/') || s.starts_with("~/"))
        && s.matches('/').count() >= 2
        && !s.contains(' ')
        && !s.ends_with('/');
    is_win_drive || is_unc || is_unix
}

/// Swaps path separators (`\` ↔ `/`) based on the dominant separator in the path.
pub fn swap_path_slashes(raw: &str) -> Result<String, &'static str> {
    let s = raw.trim();
    if !is_text_file_path(s) {
        return Err("Not a recognized file path");
    }
    let backslashes = s.matches('\\').count();
    let slashes = s.matches('/').count();
    if backslashes >= slashes {
        Ok(s.replace('\\', "/"))
    } else {
        Ok(s.replace('/', "\\"))
    }
}

// ── 4. Designer: CSS Gradient, Box-Shadow & Aspect Ratio Helper ──────────────

/// Parses a CSS `linear-gradient(...)` / `radial-gradient(...)` / `conic-gradient(...)` and returns
/// its `(start_rgb, end_rgb)` stops for rendering a live mini gradient swatch on the card.
pub fn parse_css_gradient_stops(raw: &str) -> Option<(u32, u32)> {
    let lower = raw.trim().to_ascii_lowercase();
    if !(lower.contains("linear-gradient(")
        || lower.contains("radial-gradient(")
        || lower.contains("conic-gradient("))
    {
        return None;
    }
    let colors = extract_css_colors(raw);
    if colors.len() >= 2 {
        Some((colors[0], *colors.last()?))
    } else {
        None
    }
}

/// Detects a CSS `box-shadow: ...` declaration and returns its shadow RGB color (default `0x000000`).
pub fn detect_css_box_shadow(raw: &str) -> Option<u32> {
    let lower = raw.trim().to_ascii_lowercase();
    if !lower.contains("box-shadow") || !lower.contains("px") {
        return None;
    }
    let colors = extract_css_colors(raw);
    Some(colors.first().copied().unwrap_or(0x000000))
}

fn extract_css_colors(raw: &str) -> Vec<u32> {
    let mut out = Vec::new();
    let bytes = raw.as_bytes();
    let mut i = 0;
    while i < bytes.len() && out.len() < 8 {
        if bytes[i] == b'#' {
            let start = i;
            i += 1;
            while i < bytes.len() && bytes[i].is_ascii_hexdigit() && i - start <= 9 {
                i += 1;
            }
            if let Some(rgb) = parse_hex_rgb(&raw[start..i]) {
                out.push(rgb);
            }
            continue;
        }
        if raw[i..].len() >= 4
            && (raw[i..].to_ascii_lowercase().starts_with("rgb(")
                || raw[i..].to_ascii_lowercase().starts_with("rgba("))
            && let Some(close) = raw[i..].find(')')
        {
            let inner_start = raw[i..].find('(').unwrap_or(3) + 1;
            let inner = &raw[i + inner_start..i + close];
            let nums: Vec<u8> = inner
                .split([',', '/', ' '])
                .filter(|p| !p.is_empty())
                .take(3)
                .filter_map(|p| p.trim().parse::<u8>().ok())
                .collect();
            if nums.len() == 3 {
                out.push(
                    (u32::from(nums[0]) << 16) | (u32::from(nums[1]) << 8) | u32::from(nums[2]),
                );
            }
            i += close + 1;
            continue;
        }
        i += 1;
    }
    out
}

/// Detects resolution text like `1920x1080`, `1920 x 1080`, or `3840×2160` and computes its GCD aspect ratio.
pub fn detect_aspect_ratio(raw: &str) -> Option<AspectRatioInfo> {
    let s = raw.trim();
    if s.len() < 3 || s.len() > 24 || s.contains('\n') {
        return None;
    }
    let sep_pos = s.find(['x', 'X', '×'])?;
    let sep_len = s[sep_pos..].chars().next()?.len_utf8();
    let left = s[..sep_pos].trim().trim_end_matches("px").trim();
    let right = s[sep_pos + sep_len..].trim().trim_end_matches("px").trim();
    let w: u32 = left.parse().ok()?;
    let h: u32 = right.parse().ok()?;
    if !(16..=32_768).contains(&w) || !(16..=32_768).contains(&h) {
        return None;
    }
    let g = gcd_u32(w, h).max(1);
    Some(AspectRatioInfo {
        width: w,
        height: h,
        ratio_w: w / g,
        ratio_h: h / g,
    })
}

fn gcd_u32(mut a: u32, mut b: u32) -> u32 {
    while b != 0 {
        let t = b;
        b = a % b;
        a = t;
    }
    a
}

// ── 5. Admin & CS: Contextual WhatsApp / Chat Log Normalizer ─────────────────

/// Returns `true` ONLY when `raw` genuinely looks like a copied WhatsApp/chat export log
/// (`>= 2` timestamped sender lines such as `[12/12 10:01] Budi: ...` or `12/12/2026, 10:01 - Budi: ...`).
pub fn is_chat_log(raw: &str) -> bool {
    let mut matched = 0usize;
    for line in raw.lines().take(60) {
        if strip_chat_line_prefix(line).is_some() {
            matched += 1;
            if matched >= 2 {
                return true;
            }
        }
    }
    false
}

/// Strips WhatsApp/Telegram/Slack timestamp & sender prefixes while keeping multi-line messages intact.
pub fn normalize_chat_log(raw: &str) -> Result<String, &'static str> {
    if !is_chat_log(raw) {
        return Err("Text is not a recognized WhatsApp/chat log");
    }
    let mut out = Vec::new();
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Some(msg) = strip_chat_line_prefix(trimmed) {
            if !msg.is_empty() {
                out.push(msg.to_owned());
            }
        } else {
            out.push(trimmed.to_owned());
        }
    }
    if out.is_empty() {
        return Err("No message content remaining after normalization");
    }
    Ok(out.join("\n"))
}

fn strip_chat_line_prefix(line: &str) -> Option<&str> {
    let t = line.trim_start();
    // Pattern A: `[12/12 10:01] Budi: Halo` or `[12/12/2026, 10:01:22] Budi: Halo`
    if let Some(rest) = t.strip_prefix('[')
        && let Some(close) = rest.find(']')
    {
        let ts = &rest[..close];
        if ts.len() >= 5
            && ts.len() <= 32
            && ts.contains(':')
            && ts.bytes().any(|b| b.is_ascii_digit())
        {
            let after_bracket = rest[close + 1..].trim_start();
            if let Some((sender, msg)) = after_bracket.split_once(':')
                && !sender.trim().is_empty()
                && sender.len() <= 48
            {
                return Some(msg.trim());
            }
        }
    }
    // Pattern B: `12/12/2026, 10:01 - Budi: Halo` or `12/12/26, 10:01 AM - Budi: Halo`
    if let Some((ts, after_dash)) = t.split_once(" - ")
        && ts.len() >= 8
        && ts.len() <= 32
        && ts.contains(':')
        && (ts.contains('/') || ts.contains('-'))
        && ts.bytes().next().is_some_and(|b| b.is_ascii_digit())
        && let Some((sender, msg)) = after_dash.split_once(':')
        && !sender.trim().is_empty()
        && sender.len() <= 48
    {
        return Some(msg.trim());
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn jwt_expiry_reports_expired_valid_and_no_exp() {
        // Payload: {"sub":"1","exp":1700000000} -> eyJzdWIiOiIxIiwiZXhwIjoxNzAwMDAwMDAwfQ
        let jwt = "eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxIiwiZXhwIjoxNzAwMDAwMDAwfQ.sig123";
        assert_eq!(
            jwt_expiry_subtext(jwt, 1_700_007_200).as_deref(),
            Some("JWT · Expired 2h ago")
        );
        assert_eq!(
            jwt_expiry_subtext(jwt, 1_699_568_000).as_deref(),
            Some("JWT · Valid 5d")
        );
        // Payload without exp: {"name":"Clipvaz"}
        let no_exp = "eyJhbGciOiJIUzI1NiJ9.eyJuYW1lIjoiQ2xpcHZheiJ9.sig123";
        assert_eq!(
            jwt_expiry_subtext(no_exp, 1_700_000_000).as_deref(),
            Some("JWT · No exp")
        );
    }

    #[test]
    fn curl_converts_to_url_stripped_fetch_and_python_requests() {
        let cmd = r#"curl -X POST 'https://api.clipvaz.dev/v1/items' -H 'Authorization: Bearer tok' -d '{"a":1}'"#;
        assert!(is_curl_command(cmd));
        assert_eq!(
            curl_extract_url(cmd).unwrap(),
            "https://api.clipvaz.dev/v1/items"
        );
        let stripped = curl_strip_headers(cmd).unwrap();
        assert!(!stripped.contains("Authorization"));
        assert!(stripped.contains("https://api.clipvaz.dev/v1/items"));
        let js = curl_to_fetch(cmd).unwrap();
        assert!(js.contains("fetch(\"https://api.clipvaz.dev/v1/items\""));
        assert!(js.contains("method: \"POST\""));
        let py = curl_to_python_requests(cmd).unwrap();
        assert!(py.contains("requests.post("));
        assert!(py.contains("Authorization"));
    }

    #[test]
    fn iso_ulid_and_file_path_helpers_work_and_reject_noise() {
        assert_eq!(
            iso_to_unix_secs("2026-12-27T00:00:00Z"),
            Some(1_798_329_600)
        );
        assert_eq!(iso_to_unix_secs("not-a-date"), None);

        // Valid ULID starting with 01H... (2023)
        let ulid = "01H8MECHZX3TBDSZ7XRADM79XE";
        let iso = ulid_to_iso_utc(ulid).expect("valid ulid");
        assert!(iso.starts_with("2023-"));
        assert!(ulid_to_iso_utc("not-a-ulid").is_none());

        assert!(is_text_file_path(r"C:\Users\demo\docs\report.pdf"));
        assert_eq!(
            swap_path_slashes(r"C:\Users\demo\docs\report.pdf").unwrap(),
            "C:/Users/demo/docs/report.pdf"
        );
        assert_eq!(
            swap_path_slashes("/usr/local/bin/clipvaz").unwrap(),
            r"\usr\local\bin\clipvaz"
        );
        assert!(!is_text_file_path("https://example.com/a/b"));
    }

    #[test]
    fn designer_gradient_box_shadow_and_aspect_ratio_helpers_work() {
        assert_eq!(
            parse_css_gradient_stops("linear-gradient(135deg, #10B981 0%, #3B82F6 100%)"),
            Some((0x10B981, 0x3B82F6))
        );
        assert_eq!(
            detect_css_box_shadow("box-shadow: 0 10px 25px rgba(16, 185, 129, 0.35);"),
            Some(0x10B981)
        );
        let ar = detect_aspect_ratio("1920x1080").expect("1920x1080");
        assert_eq!(ar.ratio_label(), "16:9");
        assert_eq!(ar.scaled(1, 2), "960x540");
        assert_eq!(ar.scaled(2, 1), "3840x2160");
        assert!(detect_aspect_ratio("2x3").is_none());
    }

    #[test]
    fn chat_log_normalizer_is_strictly_contextual() {
        let wa = "[12/12 10:01] Budi: Halo kak, pesanan #42 sudah dikirim\n[12/12 10:02] CS: Siap kak, terima kasih!";
        assert!(is_chat_log(wa));
        let clean = normalize_chat_log(wa).unwrap();
        assert_eq!(
            clean,
            "Halo kak, pesanan #42 sudah dikirim\nSiap kak, terima kasih!"
        );

        let wa_dash = "12/12/2026, 10:01 - Andi: Bisa kirim invoice?\n12/12/2026, 10:03 - Finance: Segera dikirim.";
        assert!(is_chat_log(wa_dash));
        assert_eq!(
            normalize_chat_log(wa_dash).unwrap(),
            "Bisa kirim invoice?\nSegera dikirim."
        );

        // Plain prose must NOT trigger chat-log normalization.
        assert!(!is_chat_log("Halo kak, ini pesan biasa tanpa timestamp."));
        assert!(normalize_chat_log("Normal text").is_err());
    }
}
