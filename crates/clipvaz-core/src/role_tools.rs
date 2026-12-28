//! Pure-Rust, zero-dependency productivity utilities for Developers, Designers, and Admins:
//! - Developer: Identifier Case Converter (`camelCase`/`snake_case`/`kebab-case`/`PascalCase`),
//!   Query String <-> JSON.
//! - Designer: Color HEX/RGB/HSL/OKLCH converter + 5-step shade/tint strip,
//!   SVG Optimizer (SVGO-lite) + SVG -> CSS Data URI.
//! - Admin/Ops: Auto Sum/Avg/Min/Max for number lists/Excel columns,
//!   Contact Extractor & WA Normalizer, Quick PII Redactor/Masker.

use crate::dev_tools::{url_decode_any, url_encode_any};

/// Target identifier naming convention.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CaseStyle {
    Camel,
    Snake,
    Kebab,
    Pascal,
}

/// Converts an identifier or multi-word phrase (line-by-line) to `camelCase`, `snake_case`,
/// `kebab-case`, or `PascalCase`.
pub fn convert_identifier_case(raw: &str, style: CaseStyle) -> String {
    raw.replace("\r\n", "\n")
        .lines()
        .map(|line| {
            let words = split_identifier_words(line.trim());
            if words.is_empty() {
                return String::new();
            }
            match style {
                CaseStyle::Snake => words.join("_"),
                CaseStyle::Kebab => words.join("-"),
                CaseStyle::Pascal => words.iter().map(|w| capitalize_word(w)).collect(),
                CaseStyle::Camel => {
                    let mut out = String::new();
                    for (idx, w) in words.iter().enumerate() {
                        if idx == 0 {
                            out.push_str(w);
                        } else {
                            out.push_str(&capitalize_word(w));
                        }
                    }
                    out
                }
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn split_identifier_words(input: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut cur = String::new();
    let chars: Vec<char> = input.chars().collect();
    for i in 0..chars.len() {
        let ch = chars[i];
        if !ch.is_alphanumeric() {
            if !cur.is_empty() {
                words.push(cur.to_ascii_lowercase());
                cur.clear();
            }
            continue;
        }
        let prev_lower = i > 0 && chars[i - 1].is_lowercase();
        let next_lower = i + 1 < chars.len() && chars[i + 1].is_lowercase();
        let prev_upper = i > 0 && chars[i - 1].is_uppercase();
        if ch.is_uppercase() && !cur.is_empty() && (prev_lower || (prev_upper && next_lower)) {
            words.push(cur.to_ascii_lowercase());
            cur.clear();
        }
        cur.push(ch);
    }
    if !cur.is_empty() {
        words.push(cur.to_ascii_lowercase());
    }
    words
}

fn capitalize_word(w: &str) -> String {
    let mut chars = w.chars();
    match chars.next() {
        Some(first) => format!("{}{}", first.to_ascii_uppercase(), chars.as_str()),
        None => String::new(),
    }
}

/// Converts a URL query string (`?a=1&b=hello%20world` or full URL) into pretty JSON.
pub fn query_string_to_json(raw: &str) -> Result<String, &'static str> {
    let trimmed = raw.trim();
    let query = if let Some((_, q)) = trimmed.split_once('?') {
        q.split('#').next().unwrap_or(q)
    } else {
        trimmed
            .trim_start_matches('?')
            .split('#')
            .next()
            .unwrap_or(trimmed)
    };
    let mut pairs: Vec<(String, String)> = Vec::new();
    for part in query.split('&') {
        if part.is_empty() {
            continue;
        }
        let (k_raw, v_raw) = part
            .split_once('=')
            .ok_or("Not a valid key=value query string")?;
        if k_raw.is_empty() {
            continue;
        }
        let k = url_decode_any(k_raw).unwrap_or_else(|_| k_raw.to_owned());
        let v = url_decode_any(v_raw).unwrap_or_else(|_| v_raw.to_owned());
        pairs.push((k, v));
    }
    if pairs.is_empty() {
        return Err("No query parameters found");
    }
    let mut out = String::from("{\n");
    for (idx, (k, v)) in pairs.iter().enumerate() {
        let ek = crate::dev_tools::json_string_escape(k);
        let ev = crate::dev_tools::json_string_escape(v);
        out.push_str(&format!("  {ek}: {ev}"));
        if idx + 1 < pairs.len() {
            out.push(',');
        }
        out.push('\n');
    }
    out.push('}');
    Ok(out)
}

/// Converts a flat JSON object (`{"a": "1", "b": 2}`) into a URL query string (`a=1&b=2`).
pub fn json_object_to_query_string(raw: &str) -> Result<String, &'static str> {
    let s = raw.trim();
    if !(s.starts_with('{') && s.ends_with('}')) {
        return Err("Input must be a JSON object { ... }");
    }
    let inner = s[1..s.len() - 1].trim();
    if inner.is_empty() {
        return Err("JSON object is empty");
    }
    let mut pairs = Vec::new();
    let bytes = inner.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        while i < bytes.len() && (bytes[i].is_ascii_whitespace() || bytes[i] == b',') {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        if bytes[i] != b'"' {
            return Err("Expected JSON string key");
        }
        let k_start = i;
        i += 1;
        while i < bytes.len() {
            if bytes[i] == b'\\' && i + 1 < bytes.len() {
                i += 2;
                continue;
            }
            if bytes[i] == b'"' {
                i += 1;
                break;
            }
            i += 1;
        }
        let key = crate::dev_tools::json_string_unescape(&inner[k_start..i])?;
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() || bytes[i] != b':' {
            return Err("Expected ':' after JSON key");
        }
        i += 1;
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() {
            return Err("Missing JSON value");
        }
        let val = if bytes[i] == b'"' {
            let v_start = i;
            i += 1;
            while i < bytes.len() {
                if bytes[i] == b'\\' && i + 1 < bytes.len() {
                    i += 2;
                    continue;
                }
                if bytes[i] == b'"' {
                    i += 1;
                    break;
                }
                i += 1;
            }
            crate::dev_tools::json_string_unescape(&inner[v_start..i])?
        } else if bytes[i] == b'{' || bytes[i] == b'[' {
            return Err("Nested JSON objects/arrays cannot be flattened to query string");
        } else {
            let v_start = i;
            while i < bytes.len() && bytes[i] != b',' {
                i += 1;
            }
            inner[v_start..i].trim().to_owned()
        };
        pairs.push(format!("{}={}", url_encode_any(&key), url_encode_any(&val)));
    }
    if pairs.is_empty() {
        return Err("No key/value pairs found in JSON object");
    }
    Ok(pairs.join("&"))
}

/// Converts `#RGB` / `#RRGGBB` to CSS `hsl(H, S%, L%)`.
pub fn hex_to_hsl_string(raw: &str) -> Result<String, &'static str> {
    let rgb = parse_hex_rgb(raw).ok_or("Not a valid #RGB or #RRGGBB color")?;
    let (h, s, l) = rgb_to_hsl_tuple(rgb);
    Ok(format!("hsl({h}, {s}%, {l}%)"))
}

/// Converts `#RGB` / `#RRGGBB` to CSS Color 4 `oklch(L% C H)`.
pub fn hex_to_oklch_string(raw: &str) -> Result<String, &'static str> {
    let rgb = parse_hex_rgb(raw).ok_or("Not a valid #RGB or #RRGGBB color")?;
    Ok(rgb_to_oklch_string(rgb))
}

/// Formats a packed `0xRRGGBB` color as CSS `oklch(L% C H)` using Björn Ottosson's exact matrix.
pub fn rgb_to_oklch_string(rgb: u32) -> String {
    let lin = |c: u8| {
        let v = c as f64 / 255.0;
        if v <= 0.04045 {
            v / 12.92
        } else {
            ((v + 0.055) / 1.055).powf(2.4)
        }
    };
    let r = lin(((rgb >> 16) & 0xff) as u8);
    let g = lin(((rgb >> 8) & 0xff) as u8);
    let b = lin((rgb & 0xff) as u8);

    let l = (0.4122214708 * r + 0.5363325363 * g + 0.0514459929 * b).cbrt();
    let m = (0.2119034982 * r + 0.6806995451 * g + 0.1073969566 * b).cbrt();
    let s = (0.0883024619 * r + 0.2817188376 * g + 0.6299787005 * b).cbrt();

    let ok_l = 0.2104542553 * l + 0.7936177850 * m - 0.0040720468 * s;
    let ok_a = 1.9779984951 * l - 2.4285922050 * m + 0.4505937099 * s;
    let ok_b = 0.0259040371 * l + 0.7827717662 * m - 0.8086757660 * s;

    let c = (ok_a * ok_a + ok_b * ok_b).sqrt();
    let mut h = ok_b.atan2(ok_a).to_degrees();
    if h < 0.0 {
        h += 360.0;
    }
    if c < 0.0005 {
        format!("oklch({:.1}% 0 0)", ok_l * 100.0)
    } else {
        format!("oklch({:.1}% {:.3} {:.1})", ok_l * 100.0, c, h)
    }
}

/// Generates a 5-step tint/shade palette `[100, 300, 500, 700, 900]` from a base `0xRRGGBB`.
pub fn generate_color_shades(rgb: u32) -> [u32; 5] {
    let r = ((rgb >> 16) & 0xff) as f32;
    let g = ((rgb >> 8) & 0xff) as f32;
    let b = (rgb & 0xff) as f32;
    let mix = |tr: f32, tg: f32, tb: f32, t: f32| -> u32 {
        let nr = (r + (tr - r) * t).round().clamp(0.0, 255.0) as u32;
        let ng = (g + (tg - g) * t).round().clamp(0.0, 255.0) as u32;
        let nb = (b + (tb - b) * t).round().clamp(0.0, 255.0) as u32;
        (nr << 16) | (ng << 8) | nb
    };
    [
        mix(255.0, 255.0, 255.0, 0.78), // 100 tint
        mix(255.0, 255.0, 255.0, 0.40), // 300 tint
        rgb,                            // 500 base
        mix(0.0, 0.0, 0.0, 0.35),       // 700 shade
        mix(0.0, 0.0, 0.0, 0.65),       // 900 shade
    ]
}

/// Finds the closest Tailwind CSS v4 color token (e.g. `emerald-500`, `blue-500`, `slate-900`)
/// using perceptual weighted RGB distance (`2*dr^2 + 4*dg^2 + 3*db^2`).
pub fn nearest_tailwind_color(rgb: u32) -> &'static str {
    const PALETTE: &[(&str, u32)] = &[
        ("white", 0xffffff),
        ("black", 0x000000),
        ("slate-100", 0xf1f5f9),
        ("slate-300", 0xcbd5e1),
        ("slate-500", 0x64748b),
        ("slate-700", 0x334155),
        ("slate-900", 0x0f172a),
        ("gray-200", 0xe5e7eb),
        ("gray-400", 0x9ca3af),
        ("gray-600", 0x4b5563),
        ("gray-800", 0x1f2937),
        ("zinc-100", 0xf4f4f5),
        ("zinc-400", 0xa1a1aa),
        ("zinc-700", 0x3f3f46),
        ("zinc-900", 0x18181b),
        ("red-300", 0xfca5a5),
        ("red-500", 0xef4444),
        ("red-600", 0xdc2626),
        ("red-800", 0x991b1b),
        ("orange-300", 0xfdba74),
        ("orange-500", 0xf97316),
        ("orange-600", 0xea580c),
        ("amber-300", 0xfcd34d),
        ("amber-500", 0xf59e0b),
        ("amber-600", 0xd97706),
        ("yellow-300", 0xfde047),
        ("yellow-400", 0xfacc15),
        ("yellow-500", 0xeab308),
        ("lime-400", 0xa3e635),
        ("lime-500", 0x84cc16),
        ("green-400", 0x4ade80),
        ("green-500", 0x22c55e),
        ("green-600", 0x16a34a),
        ("emerald-400", 0x34d399),
        ("emerald-500", 0x10b981),
        ("emerald-600", 0x059669),
        ("teal-400", 0x2dd4bf),
        ("teal-500", 0x14b8a6),
        ("teal-600", 0x0d9488),
        ("cyan-400", 0x22d3ee),
        ("cyan-500", 0x06b6d4),
        ("cyan-600", 0x0891b2),
        ("sky-400", 0x38bdf8),
        ("sky-500", 0x0ea5e9),
        ("sky-600", 0x0284c7),
        ("blue-400", 0x60a5fa),
        ("blue-500", 0x3b82f6),
        ("blue-600", 0x2563eb),
        ("blue-800", 0x1e40af),
        ("indigo-400", 0x818cf8),
        ("indigo-500", 0x6366f1),
        ("indigo-600", 0x4f46e5),
        ("violet-400", 0xa78bfa),
        ("violet-500", 0x8b5cf6),
        ("violet-600", 0x7c3aed),
        ("purple-400", 0xc084fc),
        ("purple-500", 0xa855f7),
        ("purple-600", 0x9333ea),
        ("fuchsia-500", 0xd946ef),
        ("pink-400", 0xf472b6),
        ("pink-500", 0xec4899),
        ("pink-600", 0xdb2777),
        ("rose-400", 0xfb7185),
        ("rose-500", 0xf43f5e),
        ("rose-600", 0xe11d48),
    ];
    let r = ((rgb >> 16) & 0xff) as i32;
    let g = ((rgb >> 8) & 0xff) as i32;
    let b = (rgb & 0xff) as i32;
    let mut best_name = "slate-500";
    let mut best_dist = i64::MAX;
    for &(name, c) in PALETTE {
        let cr = ((c >> 16) & 0xff) as i32;
        let cg = ((c >> 8) & 0xff) as i32;
        let cb = (c & 0xff) as i32;
        let dr = (r - cr) as i64;
        let dg = (g - cg) as i64;
        let db = (b - cb) as i64;
        let dist = 2 * dr * dr + 4 * dg * dg + 3 * db * db;
        if dist < best_dist {
            best_dist = dist;
            best_name = name;
        }
    }
    best_name
}

use crate::color::{hsl_to_rgb_bytes, parse_hex_rgb, rgb_to_hsl_tuple};

fn is_editor_svg_attr(attr_name: &str) -> bool {
    let lower = attr_name.to_ascii_lowercase();
    lower == "xmlns:inkscape"
        || lower == "xmlns:sodipodi"
        || lower.starts_with("inkscape:")
        || lower.starts_with("sodipodi:")
        || lower == "data-name"
}

fn trim_decimal_zeros_in_value(val: &str) -> String {
    let bytes = val.as_bytes();
    let mut out = String::with_capacity(val.len());
    let mut i = 0usize;
    while i < bytes.len() {
        let ch = bytes[i];
        if ch.is_ascii_digit() || ch == b'.' {
            let start = i;
            let mut has_dot = false;
            while i < bytes.len() && (bytes[i].is_ascii_digit() || (bytes[i] == b'.' && !has_dot)) {
                if bytes[i] == b'.' {
                    has_dot = true;
                }
                i += 1;
            }
            let tok = &val[start..i];
            if has_dot && tok.len() > 1 {
                let mut trimmed = tok.trim_end_matches('0');
                if trimmed.ends_with('.') {
                    // Never strip `.0` when the next byte starts a new decimal number (e.g. `1.0.5`),
                    // otherwise two coordinates merge into `1.5`.
                    if bytes.get(i) == Some(&b'.') {
                        out.push_str(trimmed);
                        out.push('0');
                    } else {
                        trimmed = trimmed.trim_end_matches('.');
                        if trimmed.is_empty() {
                            out.push('0');
                        } else {
                            out.push_str(trimmed);
                        }
                    }
                } else {
                    out.push_str(trimmed);
                }
            } else {
                out.push_str(tok);
            }
        } else {
            let c = val[i..].chars().next().unwrap_or(' ');
            out.push(c);
            i += c.len_utf8();
        }
    }
    out
}

/// Quote-aware SVG tag sanitizer: strips editor attributes (`inkscape:*`, `sodipodi:*`, `data-name`)
/// and trims redundant trailing decimal zeros in `d`, `points`, and `viewBox` attributes.
fn strip_editor_svg_attrs(svg: &str) -> String {
    let bytes = svg.as_bytes();
    let len = bytes.len();
    let mut out = String::with_capacity(len);
    let mut i = 0usize;
    while i < len {
        if bytes[i] == b'<' && !svg[i..].starts_with("</") && !svg[i..].starts_with("<!") {
            let start = i;
            let mut in_quote = 0u8;
            i += 1;
            while i < len {
                let c = bytes[i];
                if in_quote != 0 {
                    if c == in_quote {
                        in_quote = 0;
                    }
                } else if c == b'"' || c == b'\'' {
                    in_quote = c;
                } else if c == b'>' {
                    i += 1;
                    break;
                }
                i += 1;
            }
            let tag = &svg[start..i];
            let self_close = tag.ends_with("/>");
            let inner = tag
                .trim_start_matches('<')
                .trim_end_matches('>')
                .trim_end_matches('/')
                .trim();
            let tb = inner.as_bytes();
            let mut p = 0usize;
            while p < tb.len() && !tb[p].is_ascii_whitespace() {
                p += 1;
            }
            let tag_name = &inner[..p];
            out.push('<');
            out.push_str(tag_name);
            while p < tb.len() {
                while p < tb.len() && tb[p].is_ascii_whitespace() {
                    p += 1;
                }
                if p >= tb.len() {
                    break;
                }
                let name_start = p;
                while p < tb.len() && tb[p] != b'=' && !tb[p].is_ascii_whitespace() {
                    p += 1;
                }
                let attr_name = &inner[name_start..p];
                while p < tb.len() && tb[p].is_ascii_whitespace() {
                    p += 1;
                }
                if p < tb.len() && tb[p] == b'=' {
                    p += 1;
                    while p < tb.len() && tb[p].is_ascii_whitespace() {
                        p += 1;
                    }
                    let val_start = p;
                    if p < tb.len() && (tb[p] == b'"' || tb[p] == b'\'') {
                        let q = tb[p];
                        p += 1;
                        while p < tb.len() && tb[p] != q {
                            p += 1;
                        }
                        if p < tb.len() {
                            p += 1;
                        }
                        let val_end = if p > val_start + 1 && tb[p - 1] == q {
                            p - 1
                        } else {
                            p
                        };
                        let raw_val = &inner[val_start + 1..val_end];
                        if !is_editor_svg_attr(attr_name) {
                            out.push(' ');
                            out.push_str(attr_name);
                            out.push('=');
                            out.push(q as char);
                            if matches!(
                                attr_name.to_ascii_lowercase().as_str(),
                                "d" | "points" | "viewbox"
                            ) {
                                out.push_str(&trim_decimal_zeros_in_value(raw_val));
                            } else {
                                out.push_str(raw_val);
                            }
                            out.push(q as char);
                        }
                    } else {
                        while p < tb.len() && !tb[p].is_ascii_whitespace() {
                            p += 1;
                        }
                        if !is_editor_svg_attr(attr_name) {
                            out.push(' ');
                            out.push_str(attr_name);
                            out.push('=');
                            out.push_str(&inner[val_start..p]);
                        }
                    }
                } else if !is_editor_svg_attr(attr_name) {
                    out.push(' ');
                    out.push_str(attr_name);
                }
            }
            if self_close {
                out.push_str("/>");
            } else {
                out.push('>');
            }
        } else {
            let c = svg[i..].chars().next().unwrap_or(' ');
            out.push(c);
            i += c.len_utf8();
        }
    }
    out
}

/// Lightweight SVGO-style optimizer: removes XML decl, comments, `<metadata>`, `<title>`, `<desc>`,
/// strips editor attributes (`inkscape:*`, `sodipodi:*`, `data-name`), trims trailing decimal zeros
/// in geometry attributes, and collapses inter-tag whitespace cleanly.
pub fn optimize_svg(raw: &str) -> Result<String, &'static str> {
    let trimmed = raw.trim();
    if !trimmed.to_ascii_lowercase().contains("<svg") {
        return Err("Input does not contain an <svg> element");
    }
    let mut s = trimmed.to_owned();
    // Strip `<?xml ... ?>` and `<!DOCTYPE ...>`
    for (open, close) in [("<?", "?>"), ("<!--", "-->")] {
        while let Some(a) = s.find(open) {
            if let Some(rel) = s[a + open.len()..].find(close) {
                s.replace_range(a..a + open.len() + rel + close.len(), "");
            } else {
                break;
            }
        }
    }
    // Strip non-visual metadata tags
    for tag in ["metadata", "title", "desc"] {
        let open = format!("<{tag}");
        let close = format!("</{tag}>");
        loop {
            let lower = s.to_ascii_lowercase();
            let Some(a) = lower.find(&open) else {
                break;
            };
            let Some(rel) = lower[a..].find(&close) else {
                break;
            };
            s.replace_range(a..a + rel + close.len(), "");
        }
    }
    // Strip editor-only attributes and redundant numeric trailing zeros.
    let s = strip_editor_svg_attrs(&s);
    // Collapse whitespace between tags and trim runs
    let mut out = String::with_capacity(s.len());
    let mut prev_ws = false;
    for ch in s.chars() {
        if ch.is_whitespace() {
            if !prev_ws && !out.ends_with('>') {
                out.push(' ');
                prev_ws = true;
            }
        } else {
            if ch == '<' && out.ends_with(' ') {
                out.pop();
            }
            out.push(ch);
            prev_ws = false;
        }
    }
    Ok(out.trim().to_owned())
}

/// Optimizes an SVG and converts it into a compact CSS `url("data:image/svg+xml,...")`.
pub fn svg_to_css_data_uri(raw: &str) -> Result<String, &'static str> {
    let opt = optimize_svg(raw)?;
    let mut encoded = String::with_capacity(opt.len() + 32);
    for ch in opt.chars() {
        match ch {
            '"' => encoded.push('\''),
            '%' => encoded.push_str("%25"),
            '#' => encoded.push_str("%23"),
            '<' => encoded.push_str("%3C"),
            '>' => encoded.push_str("%3E"),
            '{' => encoded.push_str("%7B"),
            '}' => encoded.push_str("%7D"),
            c => encoded.push(c),
        }
    }
    Ok(format!("url(\"data:image/svg+xml,{encoded}\")"))
}

/// Summary statistics for a copied list or Excel column of numbers.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct NumberListStats {
    pub count: usize,
    pub sum: f64,
    pub avg: f64,
    pub min: f64,
    pub max: f64,
}

/// Detects a list/column of `>= 2` numbers (supports `Rp 50.000`, `$1,250.50`, plain numbers)
/// and returns `(count, sum, avg, min, max)`. Rejects mixed prose or dates/phones.
pub fn compute_number_list_stats(raw: &str) -> Option<NumberListStats> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 16_384 {
        return None;
    }
    let lines: Vec<&str> = trimmed
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    if lines.len() < 2 || lines.len() > 500 {
        return None;
    }
    let mut nums = Vec::with_capacity(lines.len());
    for line in &lines {
        let val = parse_financial_or_plain_number(line)?;
        nums.push(val);
    }
    let count = nums.len();
    let sum: f64 = nums.iter().sum();
    let avg = sum / count as f64;
    let min = nums.iter().copied().fold(f64::INFINITY, f64::min);
    let max = nums.iter().copied().fold(f64::NEG_INFINITY, f64::max);
    if !sum.is_finite() || !avg.is_finite() {
        return None;
    }
    Some(NumberListStats {
        count,
        sum,
        avg,
        min,
        max,
    })
}

fn parse_financial_or_plain_number(s: &str) -> Option<f64> {
    let mut t = s.trim();
    // Strip optional currency prefixes (`Rp`, `IDR`, `$`, `€`, `£`)
    for prefix in ["Rp.", "Rp", "IDR", "USD", "$", "€", "£"] {
        if let Some(rest) = t.strip_prefix(prefix) {
            t = rest.trim();
            break;
        }
    }
    if t.is_empty() || t.len() > 24 {
        return None;
    }
    // Reject dates (`2026-12-27`), phone-like (`081234567890` starting with `0` and >= 9 digits), or non-numeric words.
    if t.starts_with('0') && t.len() >= 8 && !t.starts_with("0.") && !t.starts_with("0,") {
        return None;
    }
    if t.bytes()
        .any(|b| !matches!(b, b'0'..=b'9' | b'.' | b',' | b'-' | b'+'))
    {
        return None;
    }
    // Disambiguate Indonesian thousands (`50.000`) vs US thousands (`50,000.25`)
    let dots = t.matches('.').count();
    let commas = t.matches(',').count();
    let normalized = if dots >= 1 && commas == 0 {
        let after_last_dot = t.rsplit('.').next().unwrap_or("");
        if (dots > 1 || after_last_dot.len() == 3) && t.len() >= 5 {
            t.replace('.', "")
        } else {
            t.to_owned()
        }
    } else if commas >= 1 && dots == 0 {
        let after_last_comma = t.rsplit(',').next().unwrap_or("");
        if commas > 1 || after_last_comma.len() == 3 {
            t.replace(',', "")
        } else {
            t.replace(',', ".")
        }
    } else if dots >= 1 && commas >= 1 {
        let last_dot = t.rfind('.').unwrap_or(0);
        let last_comma = t.rfind(',').unwrap_or(0);
        if last_dot > last_comma {
            t.replace(',', "")
        } else {
            t.replace('.', "").replace(',', ".")
        }
    } else {
        t.to_owned()
    };
    normalized.parse::<f64>().ok().filter(|v| v.is_finite())
}

/// Formats a floating-point statistic with clean thousands separators (e.g., `160,950` or `12.5`).
pub fn format_stat_number(v: f64) -> String {
    let neg = v < 0.0;
    let abs = v.abs();
    let s = if (abs - abs.round()).abs() < 1e-6 {
        format!("{:.0}", abs.round())
    } else {
        format!("{abs:.2}")
            .trim_end_matches('0')
            .trim_end_matches('.')
            .to_owned()
    };
    let (int_part, frac_part) = match s.split_once('.') {
        Some((i, f)) => (i, Some(f)),
        None => (s.as_str(), None),
    };
    let mut grouped = String::with_capacity(int_part.len() + int_part.len() / 3 + 2);
    if neg {
        grouped.push('-');
    }
    for (idx, ch) in int_part.chars().enumerate() {
        if idx > 0 && (int_part.len() - idx).is_multiple_of(3) {
            grouped.push(',');
        }
        grouped.push(ch);
    }
    if let Some(f) = frac_part {
        grouped.push('.');
        grouped.push_str(f);
    }
    grouped
}

/// Extracts all unique email addresses from arbitrary text, one per line.
pub fn extract_emails(raw: &str) -> Result<String, &'static str> {
    let mut found = Vec::new();
    for token in raw.split(|c: char| {
        c.is_whitespace() || matches!(c, ',' | ';' | '<' | '>' | '(' | ')' | '"' | '\'')
    }) {
        let clean = token.trim_matches(|c: char| matches!(c, '.' | ':' | '!' | '?'));
        if is_email_like(clean) && !found.iter().any(|e: &String| e.eq_ignore_ascii_case(clean)) {
            found.push(clean.to_owned());
        }
    }
    if found.is_empty() {
        Err("No email addresses found")
    } else {
        Ok(found.join("\n"))
    }
}

/// Extracts & normalizes Indonesian (`08...`) and international phone numbers to `+62...` + `https://wa.me/...`.
pub fn extract_and_normalize_phones_wa(raw: &str) -> Result<String, &'static str> {
    let mut found = Vec::new();
    let bytes = raw.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'+' || bytes[i].is_ascii_digit() {
            let start = i;
            i += 1;
            while i < bytes.len()
                && (bytes[i].is_ascii_digit() || matches!(bytes[i], b'-' | b' ' | b'(' | b')'))
            {
                i += 1;
            }
            let slice = raw[start..i].trim();
            let digits: String = slice.chars().filter(|c| c.is_ascii_digit()).collect();
            if (9..=15).contains(&digits.len()) {
                let normalized = if let Some(rest) = digits.strip_prefix("08") {
                    format!("628{rest}")
                } else if slice.starts_with('+') || digits.starts_with("62") {
                    digits
                } else {
                    continue;
                };
                if !found.contains(&normalized) {
                    found.push(normalized);
                }
            }
        } else {
            i += 1;
        }
    }
    if found.is_empty() {
        return Err("No phone/WhatsApp numbers found");
    }
    let lines: Vec<String> = found
        .into_iter()
        .map(|num| format!("+{num} · https://wa.me/{num}"))
        .collect();
    Ok(lines.join("\n"))
}

/// Masks PII (emails, Indonesian/intl phone numbers, 16-digit card/NIK numbers, and API/Bearer tokens).
pub fn mask_pii_text(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut chars = raw.char_indices().peekable();
    let mut last_copied = 0usize;

    while let Some(&(idx, ch)) = chars.peek() {
        if ch.is_whitespace() {
            chars.next();
            continue;
        }
        let start = idx;
        while let Some(&(_, c)) = chars.peek() {
            if c.is_whitespace() {
                break;
            }
            chars.next();
        }
        let end = chars.peek().map_or(raw.len(), |&(next_i, _)| next_i);
        out.push_str(&raw[last_copied..start]);
        let token = &raw[start..end];
        let masked = mask_single_token(token);
        out.push_str(&masked);
        last_copied = end;
    }
    out.push_str(&raw[last_copied..]);
    out
}

fn mask_single_token(token: &str) -> String {
    let trimmed = token
        .trim_matches(|c: char| matches!(c, ',' | ';' | '.' | '(' | ')' | '<' | '>' | '"' | '\''));
    // 1. Email masking: `budi@mail.com` -> `b***@mail.com`
    if is_email_like(trimmed)
        && let Some((local, domain)) = trimmed.split_once('@')
    {
        let first = local.chars().next().unwrap_or('*');
        let masked = format!("{first}***@{domain}");
        return token.replacen(trimmed, &masked, 1);
    }
    // 2. API key / secret token prefixes (`sk-...`, `ghp_...`, `AIza...`)
    if (trimmed.starts_with("sk-")
        || trimmed.starts_with("ghp_")
        || trimmed.starts_with("AIza")
        || trimmed.starts_with("xoxb-"))
        && trimmed.len() >= 12
    {
        let head: String = trimmed.chars().take(4).collect();
        let masked = format!("{head}********");
        return token.replacen(trimmed, &masked, 1);
    }
    // 3. Phone / NIK / Card numbers (10..=16 digits)
    let digits: String = trimmed.chars().filter(|c| c.is_ascii_digit()).collect();
    if (10..=16).contains(&digits.len())
        && trimmed
            .chars()
            .all(|c| c.is_ascii_digit() || matches!(c, '+' | '-' | ' '))
    {
        let head = &digits[..4];
        let tail = &digits[digits.len() - 4..];
        let masked = format!("{head}****{tail}");
        return token.replacen(trimmed, &masked, 1);
    }
    token.to_owned()
}

fn is_email_like(s: &str) -> bool {
    let Some((local, domain)) = s.split_once('@') else {
        return false;
    };
    !local.is_empty()
        && !domain.is_empty()
        && domain.contains('.')
        && !domain.starts_with('.')
        && !domain.ends_with('.')
        && !s.contains(' ')
}

pub use crate::color::hsl_to_rgb_u32;

/// Parses any common CSS/design color format (`#RGB`, `#RRGGBB`, `#RRGGBBAA`,
/// `rgb()`, `rgba()`, `hsl()`, `hsla()`, `oklch()`, or CSS declarations like `color: #2563EB;`)
/// into `0xRRGGBB`.
pub fn parse_any_color_rgb(raw: &str) -> Option<u32> {
    let mut s = raw.trim().trim_end_matches(';').trim();
    if s.is_empty() || s.len() > 120 || s.contains('\n') {
        return None;
    }
    // Support CSS property declarations like `color: #2563EB` or `--accent: rgb(37, 99, 235)`
    if let Some((prop, val)) = s.split_once(':')
        && !prop.contains(' ')
        && !prop.starts_with("http")
        && !val.trim().is_empty()
    {
        s = val.trim().trim_end_matches(';').trim();
    }
    // Support `#HEX` followed by a short label like `#2563EB Primary Accent`
    if s.starts_with('#')
        && let Some((first, _)) = s.split_once(char::is_whitespace)
    {
        s = first;
    }
    if s.len() > 64 {
        return None;
    }
    if let Some(hex) = s.strip_prefix('#') {
        if !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        return match hex.len() {
            3 => {
                let r = u32::from_str_radix(&hex[0..1], 16).ok()? * 17;
                let g = u32::from_str_radix(&hex[1..2], 16).ok()? * 17;
                let b = u32::from_str_radix(&hex[2..3], 16).ok()? * 17;
                Some((r << 16) | (g << 8) | b)
            }
            6 | 8 => {
                let r = u32::from_str_radix(&hex[0..2], 16).ok()?;
                let g = u32::from_str_radix(&hex[2..4], 16).ok()?;
                let b = u32::from_str_radix(&hex[4..6], 16).ok()?;
                Some((r << 16) | (g << 8) | b)
            }
            _ => None,
        };
    }

    let lower = s.to_ascii_lowercase();
    if let Some(inner) = lower
        .strip_prefix("rgb(")
        .or_else(|| lower.strip_prefix("rgba("))
        .and_then(|x| x.strip_suffix(')'))
    {
        let main = inner.split('/').next().unwrap_or(inner);
        let parts: Vec<&str> = main
            .split([',', ' ', '\t'])
            .filter(|p| !p.is_empty())
            .collect();
        if parts.len() >= 3 {
            let parse_ch = |p: &str| -> Option<u8> {
                if let Some(pct) = p.strip_suffix('%') {
                    let v: f64 = pct.parse().ok()?;
                    Some((v.clamp(0.0, 100.0) * 2.55).round() as u8)
                } else {
                    let v: f64 = p.parse().ok()?;
                    Some(v.clamp(0.0, 255.0).round() as u8)
                }
            };
            let r = parse_ch(parts[0])?;
            let g = parse_ch(parts[1])?;
            let b = parse_ch(parts[2])?;
            return Some((u32::from(r) << 16) | (u32::from(g) << 8) | u32::from(b));
        }
    }

    if let Some(inner) = lower
        .strip_prefix("hsl(")
        .or_else(|| lower.strip_prefix("hsla("))
        .and_then(|x| x.strip_suffix(')'))
    {
        let main = inner.split('/').next().unwrap_or(inner);
        let parts: Vec<&str> = main
            .split([',', ' ', '\t'])
            .filter(|p| !p.is_empty())
            .collect();
        if parts.len() >= 3 {
            let h_raw = parts[0].trim_end_matches("deg").trim_end_matches('°');
            let h: f64 = h_raw.parse().ok()?;
            let sat: f64 = parts[1].strip_suffix('%')?.parse().ok()?;
            let lit: f64 = parts[2].strip_suffix('%')?.parse().ok()?;
            let (r, g, b) = hsl_to_rgb_bytes(h, sat / 100.0, lit / 100.0);
            return Some((u32::from(r) << 16) | (u32::from(g) << 8) | u32::from(b));
        }
    }

    if let Some(inner) = lower
        .strip_prefix("oklch(")
        .and_then(|x| x.strip_suffix(')'))
    {
        let main = inner.split('/').next().unwrap_or(inner);
        let parts: Vec<&str> = main
            .split([',', ' ', '\t'])
            .filter(|p| !p.is_empty())
            .collect();
        if parts.len() >= 3 {
            let l_val: f64 = if let Some(pct) = parts[0].strip_suffix('%') {
                pct.parse::<f64>().ok()? / 100.0
            } else {
                parts[0].parse().ok()?
            };
            let c_val: f64 = parts[1].parse().ok()?;
            let h_deg: f64 = parts[2]
                .trim_end_matches("deg")
                .trim_end_matches('°')
                .parse()
                .ok()?;
            let (r, g, b) = oklch_to_rgb_bytes(l_val, c_val, h_deg);
            return Some((u32::from(r) << 16) | (u32::from(g) << 8) | u32::from(b));
        }
    }

    None
}

fn oklch_to_rgb_bytes(l: f64, c: f64, h_deg: f64) -> (u8, u8, u8) {
    let h_rad = h_deg.to_radians();
    let a = c * h_rad.cos();
    let b = c * h_rad.sin();
    let l_ = l + 0.396_337_777_4 * a + 0.215_803_757_3 * b;
    let m_ = l - 0.105_561_345_8 * a - 0.063_854_172_8 * b;
    let s_ = l - 0.089_484_177_5 * a - 1.291_485_548_0 * b;
    let l3 = l_ * l_ * l_;
    let m3 = m_ * m_ * m_;
    let s3 = s_ * s_ * s_;
    let lr = 4.076_741_662_1 * l3 - 3.307_711_591_3 * m3 + 0.230_969_929_2 * s3;
    let lg = -1.268_438_004_6 * l3 + 2.609_757_401_1 * m3 - 0.341_319_396_5 * s3;
    let lb = -0.004_196_086_3 * l3 - 0.703_418_614_7 * m3 + 1.707_614_701_0 * s3;
    let to_srgb = |u: f64| -> u8 {
        let clamped = u.clamp(0.0, 1.0);
        let s = if clamped <= 0.003_130_8 {
            12.92 * clamped
        } else {
            1.055 * clamped.powf(1.0 / 2.4) - 0.055
        };
        (s.clamp(0.0, 1.0) * 255.0).round() as u8
    };
    (to_srgb(lr), to_srgb(lg), to_srgb(lb))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn converts_identifier_cases_and_query_json_roundtrip() {
        assert_eq!(
            convert_identifier_case("userID_first-name", CaseStyle::Camel),
            "userIdFirstName"
        );
        assert_eq!(
            convert_identifier_case("userID_first-name", CaseStyle::Snake),
            "user_id_first_name"
        );
        assert_eq!(
            convert_identifier_case("userID_first-name", CaseStyle::Kebab),
            "user-id-first-name"
        );
        assert_eq!(
            convert_identifier_case("userID_first-name", CaseStyle::Pascal),
            "UserIdFirstName"
        );

        let json = query_string_to_json("https://api.test/v1?page=2&q=hello%20world").unwrap();
        assert!(json.contains("\"page\": \"2\""));
        assert!(json.contains("\"q\": \"hello world\""));
        assert_eq!(
            json_object_to_query_string(&json).unwrap(),
            "page=2&q=hello%20world"
        );
    }

    #[test]
    fn designer_color_oklch_shades_and_svg_optimizer_work() {
        let hsl = hex_to_hsl_string("#10B981").unwrap();
        assert!(hsl.starts_with("hsl(160,"));
        let oklch = hex_to_oklch_string("#10B981").unwrap();
        assert!(oklch.starts_with("oklch("));
        let shades = generate_color_shades(0x10B981);
        assert_eq!(shades[2], 0x10B981);
        assert_ne!(shades[0], shades[4]);
        assert_eq!(nearest_tailwind_color(0x10B981), "emerald-500");
        assert_eq!(nearest_tailwind_color(0x3B82F6), "blue-500");
        assert_eq!(parse_any_color_rgb("#2563EB"), Some(0x2563EB));
        assert_eq!(parse_any_color_rgb("rgb(37, 99, 235)"), Some(0x2563EB));
        assert!(parse_any_color_rgb("hsl(221, 83%, 53%)").is_some());
        assert!(parse_any_color_rgb("oklch(0.55 0.22 263)").is_some());
        assert_eq!(parse_any_color_rgb("color: #2563EB;"), Some(0x2563EB));
        assert_eq!(
            parse_any_color_rgb("--primary: rgb(37, 99, 235);"),
            Some(0x2563EB)
        );
        assert_eq!(parse_any_color_rgb("#2563EB Primary"), Some(0x2563EB));
        assert_eq!(parse_any_color_rgb("not a color"), None);

        let svg = r##"<?xml version="1.0"?><!-- figma --><svg xmlns:inkscape="http://www.inkscape.org" viewBox="0.00 0.00 24.500 24.0"><title>Icon</title><path inkscape:label="layer1" data-name="bg" d="M0.00 0.00h24.50v24.00H0z" fill="#fff"/></svg>"##;
        let opt = optimize_svg(svg).unwrap();
        assert!(!opt.contains("<title>"));
        assert!(!opt.contains("<!--"));
        assert!(!opt.contains("inkscape:"));
        assert!(!opt.contains("data-name"));
        assert!(opt.contains(r#"viewBox="0 0 24.5 24""#));
        assert!(opt.contains(r#"d="M0 0h24.5v24H0z""#));
        // Compact SVG numbers (`1.0.5`, `10.00.25`) must never merge into a single float.
        let compact =
            r##"<svg viewBox="0 0 10 10"><path d="M1.0.5 L10.00.25 24.500 0.00"/></svg>"##;
        let opt_compact = optimize_svg(compact).unwrap();
        assert!(opt_compact.contains(r#"d="M1.0.5 L10.0.25 24.5 0""#));
        assert!(optimize_svg("plain text").is_err());
        let uri = svg_to_css_data_uri(svg).unwrap();
        assert!(uri.starts_with("url(\"data:image/svg+xml,%3Csvg"));
        assert!(uri.contains("%23fff"));
    }

    #[test]
    fn admin_number_stats_contact_extraction_and_pii_masking_work() {
        let stats = compute_number_list_stats("Rp 50.000\nRp 75.000\nRp 25.000").unwrap();
        assert_eq!(stats.count, 3);
        assert_eq!(format_stat_number(stats.sum), "150,000");
        assert_eq!(format_stat_number(stats.avg), "50,000");
        assert!(compute_number_list_stats("hello\nworld").is_none());

        let contacts = "Hubungi budi@clipvaz.dev atau WA 0812-3456-7890 ya";
        assert_eq!(extract_emails(contacts).unwrap(), "budi@clipvaz.dev");
        let wa = extract_and_normalize_phones_wa(contacts).unwrap();
        assert!(wa.contains("+6281234567890"));
        assert!(wa.contains("https://wa.me/6281234567890"));

        let masked =
            mask_pii_text("Email budi@clipvaz.dev HP 081234567890 key sk-1234567890abcdef");
        assert!(masked.contains("b***@clipvaz.dev"));
        assert!(masked.contains("0812****7890"));
        assert!(masked.contains("sk-1********"));
    }
}
