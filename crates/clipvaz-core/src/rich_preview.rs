//! Pure, zero-dependency structured preview parser for Clipvaz Wave 1.5 (`Raw | Rendered`).
//! Transforms Markdown, HTML (safe zero-JS), JSON, Tables, Colors, JWTs, Git Diffs,
//! URLs, Unix Timestamps, and Code into bounded renderable blocks for `clipvaz-ui`.

use crate::code_highlight::{CodeLang, detect_code_language, lang_from_filename};
use crate::rich_table::{detect_tsv_table, html_to_markdown};
use crate::smart_content::{SmartKind, TransformOp, apply_transform, detect_smart_kind};

/// Maximum rendered blocks returned for a single hover preview (keeps paint < 2 ms).
pub const MAX_PREVIEW_BLOCKS: usize = 64;
/// Maximum input characters inspected for rich preview parsing.
const MAX_PARSE_CHARS: usize = 32_768;

/// Semantic kind of rich rendered preview detected.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RichPreviewKind {
    Color,
    Math,
    NumberStats,
    Cron,
    Jwt,
    Json,
    Table,
    Csv,
    Notebook,
    Html,
    RichText,
    Markdown,
    Diff,
    Url,
    Timestamp,
    Code(Option<CodeLang>),
}

impl RichPreviewKind {
    pub const fn badge(self) -> &'static str {
        match self {
            Self::Color => "Color",
            Self::Math => "Calculator",
            Self::NumberStats => "Number Stats",
            Self::Cron => "Cron",
            Self::Jwt => "JWT",
            Self::Json => "JSON",
            Self::Table => "Table",
            Self::Csv => "CSV Table",
            Self::Notebook => "Notebook",
            Self::Html => "HTML Text",
            Self::RichText => "Rich Text",
            Self::Markdown => "Markdown Text",
            Self::Diff => "Diff",
            Self::Url => "URL",
            Self::Timestamp => "Timestamp",
            Self::Code(Some(lang)) => lang.display_name(),
            Self::Code(None) => "Code",
        }
    }

    /// Returns the syntax-highlighting language for code/JSON/notebook previews.
    pub const fn code_lang(self) -> Option<CodeLang> {
        match self {
            Self::Code(lang) => lang,
            Self::Json | Self::Jwt => Some(CodeLang::Json),
            Self::Notebook => Some(CodeLang::Python),
            _ => None,
        }
    }
}

/// Evaluates a safe pure-Rust arithmetic expression (e.g. `145000 * 1.11` -> `Some("= 160,950")`).
/// Requires at least one operator so plain numbers are never misclassified as math.
pub fn evaluate_math_preview(text: &str) -> Option<String> {
    let val = eval_math_expr(text.trim())?;
    Some(format!("= {}", format_math_number(val)))
}

/// Detects CSV text and returns `(cols, rows)` for compact main-card subline display.
pub fn csv_dimensions(text: &str) -> Option<(usize, usize)> {
    let rows = parse_csv_rows(text, 64)?;
    Some((rows[0].len(), rows.len()))
}

/// Formats the first row of CSV text cleanly for the main popup card title (`Col1 · Col2 · Col3`).
pub fn format_csv_card_header(text: &str) -> Option<String> {
    let rows = parse_csv_rows(text, 4)?;
    let header = rows.first()?;
    let joined: Vec<&str> = header
        .iter()
        .take(5)
        .map(|c| c.trim())
        .filter(|c| !c.is_empty())
        .collect();
    if joined.is_empty() {
        None
    } else if header.len() > 5 {
        Some(format!("{} · +{}", joined.join(" · "), header.len() - 5))
    } else {
        Some(joined.join(" · "))
    }
}

/// Returns a clear, specific category badge for text/rich-text/table clipboard items:
/// `Plain Text`, `Markdown Text`, `HTML Text`, `Rich Text`, `CSV`, `Math`, `Cron`, `JSON`, `Code`, etc.
pub fn classify_text_badge(text: &str, is_rich_text: bool, is_table: bool) -> &'static str {
    let trimmed = text.trim();
    if is_table || detect_tsv_table(trimmed).is_some() {
        return "Table";
    }
    if evaluate_math_preview(trimmed).is_some() {
        return "Math";
    }
    if crate::role_tools::compute_number_list_stats(trimmed).is_some() {
        return "Numbers";
    }
    if explain_cron_expr(trimmed).is_some() {
        return "Cron";
    }
    if let Some(smart) = detect_smart_kind(trimmed) {
        return match smart {
            SmartKind::HexColor(_) => "Color",
            SmartKind::Jwt => "JWT",
            SmartKind::Json => "JSON",
            SmartKind::Url => "URL",
            SmartKind::Base64 => "Base64",
            SmartKind::Email => "Email",
            SmartKind::Uuid => "UUID",
        };
    }
    if try_build_timestamp_doc(trimmed).is_some() {
        return "Timestamp";
    }
    if parse_csv_rows(trimmed, 8).is_some() {
        return "CSV";
    }
    if looks_like_diff(trimmed) {
        return "Diff";
    }
    if looks_like_html(trimmed) {
        return "HTML Text";
    }
    if looks_like_markdown(trimmed) {
        return "Markdown Text";
    }
    if let Some(lang) = detect_code_language(trimmed, None) {
        return lang.display_name();
    }
    if looks_like_code(trimmed) {
        return "Code";
    }
    if is_rich_text {
        "Rich Text"
    } else {
        "Plain Text"
    }
}

/// Builds a rich preview specifically for a local text/markup/data file (`.html`, `.md`, `.csv`, `.ipynb`).
pub fn build_rich_preview_for_file(path: &str, content: &str) -> Option<RichPreviewDoc> {
    let lower = path.trim().to_ascii_lowercase();
    let bounded: String = content.trim().chars().take(MAX_PARSE_CHARS).collect();
    if bounded.is_empty() {
        return None;
    }
    if lower.ends_with(".csv")
        && let Some(rows) = parse_csv_rows(&bounded, MAX_PREVIEW_BLOCKS)
    {
        return Some(build_table_doc(RichPreviewKind::Csv, rows));
    }
    if lower.ends_with(".ipynb")
        && let Some(doc) = parse_ipynb_doc(&bounded)
    {
        return Some(doc);
    }
    if lower.ends_with(".html") || lower.ends_with(".htm") {
        let md = html_to_markdown(&bounded)?;
        if !md.trim().is_empty() {
            return Some(build_markdown_doc(RichPreviewKind::Html, &md));
        }
    }
    if lower.ends_with(".md")
        || lower.ends_with(".markdown")
        || lower.ends_with(".db")
        || lower.ends_with(".sqlite")
        || lower.ends_with(".sqlite3")
    {
        return Some(build_markdown_doc(RichPreviewKind::Markdown, &bounded));
    }
    if let Some(lang) = lang_from_filename(&lower)
        && !matches!(lang, CodeLang::Html | CodeLang::Json)
    {
        return Some(build_code_doc(&bounded, Some(lang)));
    }
    build_rich_preview(&bounded, None, false)
}

/// Visual tone for code / diff lines.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LineTone {
    Normal,
    Comment,
    Keyword,
    DiffAdd,
    DiffDel,
    DiffHunk,
}

/// Single layout block rendered by `clipvaz-ui` in `Rendered` preview mode.
#[derive(Debug, Clone, PartialEq)]
pub enum PreviewBlock {
    Heading {
        level: u8,
        text: String,
    },
    Paragraph {
        text: String,
    },
    Bullet {
        text: String,
    },
    Quote {
        text: String,
    },
    CodeLine {
        text: String,
        tone: LineTone,
    },
    TableRow {
        cells: Vec<String>,
        is_header: bool,
    },
    KeyValue {
        key: String,
        value: String,
        accent: bool,
    },
    ColorSwatch {
        rgb: u32,
        hex: String,
        rgb_str: String,
        hsl_str: String,
        contrast_white: f32,
        contrast_black: f32,
    },
    ShadeStrip {
        shades: [u32; 5],
    },
    Divider,
}

/// Complete bounded rich preview document ready for Canvas rendering.
#[derive(Debug, Clone, PartialEq)]
pub struct RichPreviewDoc {
    pub kind: RichPreviewKind,
    pub blocks: Vec<PreviewBlock>,
}

/// Attempts to build a structured `RichPreviewDoc` from clipboard text and optional HTML.
/// Returns `None` for plain everyday prose where raw editable view is already optimal.
pub fn build_rich_preview(
    text: &str,
    html_body: Option<&str>,
    is_table_clip: bool,
) -> Option<RichPreviewDoc> {
    let trimmed = text.trim();
    if trimmed.is_empty() && html_body.is_none() {
        return None;
    }
    let bounded: String = trimmed.chars().take(MAX_PARSE_CHARS).collect();

    // 1. Live Color Card (`#HEX`, `rgb()`, `rgba()`, `hsl()`, `hsla()`, `oklch()`)
    if let Some(rgb) = crate::role_tools::parse_any_color_rgb(&bounded) {
        return Some(build_color_doc(rgb));
    }

    // 1b. Offline Calculator / Math Expression (`145000 * 1.11`)
    if let Some(val) = eval_math_expr(&bounded) {
        let formatted = format_math_number(val);
        return Some(RichPreviewDoc {
            kind: RichPreviewKind::Math,
            blocks: vec![
                PreviewBlock::Heading {
                    level: 1,
                    text: format!("= {formatted}"),
                },
                PreviewBlock::KeyValue {
                    key: "Expression".to_owned(),
                    value: bounded,
                    accent: false,
                },
                PreviewBlock::KeyValue {
                    key: "Exact".to_owned(),
                    value: format!("{val}"),
                    accent: true,
                },
            ],
        });
    }

    // 1c. Number List / Excel Column Auto-Stats (`Sum`, `Avg`, `Min`, `Max`, `Count`)
    if let Some(stats) = crate::role_tools::compute_number_list_stats(&bounded) {
        return Some(RichPreviewDoc {
            kind: RichPreviewKind::NumberStats,
            blocks: vec![
                PreviewBlock::Heading {
                    level: 1,
                    text: format!("Sum: {}", crate::role_tools::format_stat_number(stats.sum)),
                },
                PreviewBlock::KeyValue {
                    key: "Count".to_owned(),
                    value: format!("{} numbers", stats.count),
                    accent: false,
                },
                PreviewBlock::KeyValue {
                    key: "Average".to_owned(),
                    value: crate::role_tools::format_stat_number(stats.avg),
                    accent: true,
                },
                PreviewBlock::KeyValue {
                    key: "Min".to_owned(),
                    value: crate::role_tools::format_stat_number(stats.min),
                    accent: false,
                },
                PreviewBlock::KeyValue {
                    key: "Max".to_owned(),
                    value: crate::role_tools::format_stat_number(stats.max),
                    accent: false,
                },
            ],
        });
    }

    // 1c. 5-Field Cron Expression (`*/5 * * * *`)
    if let Some(desc) = explain_cron_expr(&bounded) {
        let parts: Vec<&str> = bounded.split_whitespace().collect();
        return Some(RichPreviewDoc {
            kind: RichPreviewKind::Cron,
            blocks: vec![
                PreviewBlock::Heading {
                    level: 2,
                    text: desc,
                },
                PreviewBlock::KeyValue {
                    key: "Schedule".to_owned(),
                    value: bounded.clone(),
                    accent: true,
                },
                PreviewBlock::KeyValue {
                    key: "Fields".to_owned(),
                    value: format!(
                        "min={}  hr={}  dom={}  mon={}  dow={}",
                        parts[0], parts[1], parts[2], parts[3], parts[4]
                    ),
                    accent: false,
                },
            ],
        });
    }

    // 2. Unix Timestamp (10-digit seconds or 13-digit milliseconds, 2000..=2100)
    if let Some(doc) = try_build_timestamp_doc(&bounded) {
        return Some(doc);
    }

    // 3. JWT Decoded Card
    if let Some(SmartKind::Jwt) = detect_smart_kind(&bounded)
        && let Ok(decoded) = apply_transform(&bounded, TransformOp::DecodeJwt)
    {
        return Some(build_json_like_doc(RichPreviewKind::Jwt, &decoded));
    }

    // 4. Pretty JSON
    if let Some(SmartKind::Json) = detect_smart_kind(&bounded) {
        let pretty = apply_transform(&bounded, TransformOp::FormatJsonPretty).unwrap_or(bounded);
        return Some(build_json_like_doc(RichPreviewKind::Json, &pretty));
    }

    // 5. URL Breakdown
    if let Some(SmartKind::Url) = detect_smart_kind(&bounded) {
        return Some(build_url_doc(&bounded));
    }

    // 6. Tabular Data (TSV/Table clip or CSV text)
    if (is_table_clip || detect_tsv_table(&bounded).is_some())
        && let Some(tbl) = detect_tsv_table(&bounded)
        && !tbl.rows.is_empty()
    {
        return Some(build_table_doc(RichPreviewKind::Table, tbl.rows));
    }
    if let Some(csv_rows) = parse_csv_rows(&bounded, MAX_PREVIEW_BLOCKS) {
        return Some(build_table_doc(RichPreviewKind::Csv, csv_rows));
    }

    // 7. Git Diff / Patch
    if looks_like_diff(&bounded) {
        return Some(build_diff_doc(&bounded));
    }

    // 8. Raw HTML source text -> HTML Text; formatted CF_HTML with real structure -> Rich Text.
    if looks_like_html(&bounded)
        && let Some(md) = html_to_markdown(&bounded)
        && !md.trim().is_empty()
    {
        return Some(build_markdown_doc(RichPreviewKind::Html, &md));
    }
    if let Some(html) = html_body
        && has_meaningful_html_structure(html)
        && let Some(md) = html_to_markdown(html)
        && !md.trim().is_empty()
    {
        return Some(build_markdown_doc(RichPreviewKind::RichText, &md));
    }

    // 9. Markdown
    if looks_like_markdown(&bounded) {
        return Some(build_markdown_doc(RichPreviewKind::Markdown, &bounded));
    }

    // 10. Source Code (auto-detected language or generic multi-line code)
    if let Some(lang) = detect_code_language(&bounded, None) {
        return Some(build_code_doc(&bounded, Some(lang)));
    }
    if looks_like_code(&bounded) {
        return Some(build_code_doc(&bounded, None));
    }

    None
}

fn build_table_doc(kind: RichPreviewKind, rows: Vec<Vec<String>>) -> RichPreviewDoc {
    let mut blocks = Vec::new();
    for (idx, row) in rows.into_iter().take(MAX_PREVIEW_BLOCKS).enumerate() {
        blocks.push(PreviewBlock::TableRow {
            cells: row,
            is_header: idx == 0,
        });
    }
    RichPreviewDoc { kind, blocks }
}

use crate::rich_table::parse_csv_rows;

/// Minimal pure-Rust Jupyter Notebook (`.ipynb`) Markdown + Code cell extractor.
fn parse_ipynb_doc(json: &str) -> Option<RichPreviewDoc> {
    if !json.contains("\"cells\"") || !json.contains("\"cell_type\"") {
        return None;
    }
    let mut blocks = Vec::new();
    let mut cursor = 0usize;
    let mut cell_num = 0usize;
    while blocks.len() < MAX_PREVIEW_BLOCKS {
        let Some(rel) = json[cursor..].find("\"cell_type\"") else {
            break;
        };
        let pos = cursor + rel;
        let after = &json[pos + 11..];
        let is_md = after.trim_start().starts_with(": \"markdown\"")
            || after.trim_start().starts_with(":\"markdown\"");
        let is_code = after.trim_start().starts_with(": \"code\"")
            || after.trim_start().starts_with(":\"code\"");
        let Some(src_rel) = after.find("\"source\"") else {
            break;
        };
        let src_after = &after[src_rel + 8..];
        let Some(arr_open) = src_after.find('[') else {
            break;
        };
        let Some(arr_close) =
            crate::json_mini::find_matching_delim(src_after, arr_open, b'[', b']')
        else {
            break;
        };
        let arr_body = &src_after[arr_open + 1..arr_close];
        cell_num += 1;
        if is_code {
            blocks.push(PreviewBlock::Heading {
                level: 3,
                text: format!("In [{cell_num}]:"),
            });
        }
        for line in extract_json_string_items(arr_body) {
            if blocks.len() >= MAX_PREVIEW_BLOCKS {
                break;
            }
            let clean = line.trim_end_matches(['\r', '\n']);
            if clean.is_empty() {
                continue;
            }
            if is_md {
                if let Some(h) = clean.strip_prefix("# ") {
                    blocks.push(PreviewBlock::Heading {
                        level: 1,
                        text: h.to_owned(),
                    });
                } else if let Some(h) = clean.strip_prefix("## ") {
                    blocks.push(PreviewBlock::Heading {
                        level: 2,
                        text: h.to_owned(),
                    });
                } else {
                    blocks.push(PreviewBlock::Paragraph {
                        text: strip_md_inline(clean),
                    });
                }
            } else {
                blocks.push(PreviewBlock::CodeLine {
                    text: clean.to_owned(),
                    tone: LineTone::Normal,
                });
            }
        }
        cursor = pos + 11 + src_rel + 8 + arr_open + arr_close + 1;
    }
    if blocks.is_empty() {
        None
    } else {
        Some(RichPreviewDoc {
            kind: RichPreviewKind::Notebook,
            blocks,
        })
    }
}

fn extract_json_string_items(arr: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut chars = arr.chars();
    while let Some(c) = chars.next() {
        if c == '"' {
            let mut s = String::new();
            while let Some(ch) = chars.next() {
                match ch {
                    '\\' => {
                        if let Some(esc) = chars.next() {
                            match esc {
                                'n' => s.push('\n'),
                                't' => s.push('\t'),
                                '"' => s.push('"'),
                                '\\' => s.push('\\'),
                                _ => s.push(esc),
                            }
                        }
                    }
                    '"' => break,
                    _ => s.push(ch),
                }
            }
            out.push(s);
        }
    }
    out
}

/// Returns `true` when `input` looks like a phone number (`+62 896-5505-7778`, `0812-3456-7890`,
/// `(021) 555-1234`), date (`2026-12-27`, `27/12/2026`), or whitespace-separated digit groups
/// (`0812 3456 7890`) so arithmetic evaluators never produce false-positive calculations.
pub fn looks_like_phone_or_date_code(input: &str) -> bool {
    let s = input.trim();
    if s.is_empty() {
        return false;
    }
    let bytes = s.as_bytes();
    // 1. Two digit groups separated solely by whitespace (e.g. `+62 896`, `0812 3456`) are never valid math.
    let mut prev_digit = false;
    let mut saw_space_after_digit = false;
    for &b in bytes {
        if b.is_ascii_digit() {
            if saw_space_after_digit {
                return true;
            }
            prev_digit = true;
            saw_space_after_digit = false;
        } else if b.is_ascii_whitespace() {
            if prev_digit {
                saw_space_after_digit = true;
            }
        } else {
            prev_digit = false;
            saw_space_after_digit = false;
        }
    }
    let has_non_dash_op = s
        .chars()
        .any(|c| matches!(c, '*' | '/' | '^' | '%' | '×' | '÷'));
    // 2. Leading `+` international phone prefix (`+62-812-...`, `+62(812)...`, `+62812...`).
    if s.starts_with('+') && !has_non_dash_op {
        let rest = &s[1..];
        let digits: usize = rest.bytes().filter(u8::is_ascii_digit).count();
        if digits >= 7 {
            return true;
        }
    }
    // 3. Multiple tight dashes (`d-d`) without `*`/`/`/`^`/`%` (phones like `0896-5505-7778` or dates `2026-12-27`).
    if !has_non_dash_op {
        let mut tight_dashes = 0usize;
        for i in 1..bytes.len().saturating_sub(1) {
            if bytes[i] == b'-' && bytes[i - 1].is_ascii_digit() && bytes[i + 1].is_ascii_digit() {
                tight_dashes += 1;
            }
        }
        if tight_dashes >= 2 {
            return true;
        }
    }
    // 4. Multiple tight slashes (`27/12/2026`) without `+`/`-`/`*`/`^`/`%`.
    let has_non_slash_op = s
        .chars()
        .any(|c| matches!(c, '+' | '-' | '*' | '^' | '%' | '×' | '÷'));
    if !has_non_slash_op {
        let mut tight_slashes = 0usize;
        for i in 1..bytes.len().saturating_sub(1) {
            if bytes[i] == b'/' && bytes[i - 1].is_ascii_digit() && bytes[i + 1].is_ascii_digit() {
                tight_slashes += 1;
            }
        }
        if tight_slashes >= 2 {
            return true;
        }
    }
    // 5. Area-code parentheses followed by space/dash (`(021) 555-1234`).
    s.starts_with('(') && !has_non_dash_op && s.contains(") ")
}

/// Safe pure-Rust arithmetic evaluator (`+`, `-`, `*`, `/`, `%`, `^`, parentheses).
fn eval_math_expr(input: &str) -> Option<f64> {
    if input.is_empty()
        || input.len() > 96
        || input.contains('\n')
        || looks_like_phone_or_date_code(input)
    {
        return None;
    }
    let has_op = input
        .bytes()
        .any(|b| matches!(b, b'+' | b'-' | b'*' | b'/' | b'%' | b'^'));
    if !has_op {
        return None;
    }
    if !input.bytes().all(|b| {
        b.is_ascii_digit()
            || matches!(
                b,
                b'.' | b' ' | b'+' | b'-' | b'*' | b'/' | b'%' | b'^' | b'(' | b')'
            )
    }) {
        return None;
    }
    let tokens: Vec<u8> = input.bytes().filter(|b| !b.is_ascii_whitespace()).collect();
    let mut pos = 0usize;
    let val = parse_add_sub(&tokens, &mut pos)?;
    if pos != tokens.len() || !val.is_finite() {
        return None;
    }
    Some(val)
}

fn parse_add_sub(t: &[u8], pos: &mut usize) -> Option<f64> {
    let mut lhs = parse_mul_div(t, pos)?;
    while *pos < t.len() {
        match t[*pos] {
            b'+' => {
                *pos += 1;
                lhs += parse_mul_div(t, pos)?;
            }
            b'-' => {
                *pos += 1;
                lhs -= parse_mul_div(t, pos)?;
            }
            _ => break,
        }
    }
    Some(lhs)
}

fn parse_mul_div(t: &[u8], pos: &mut usize) -> Option<f64> {
    let mut lhs = parse_pow(t, pos)?;
    while *pos < t.len() {
        match t[*pos] {
            b'*' => {
                *pos += 1;
                lhs *= parse_pow(t, pos)?;
            }
            b'/' => {
                *pos += 1;
                let rhs = parse_pow(t, pos)?;
                if rhs.abs() < f64::EPSILON {
                    return None;
                }
                lhs /= rhs;
            }
            b'%' => {
                *pos += 1;
                let rhs = parse_pow(t, pos)?;
                if rhs.abs() < f64::EPSILON {
                    return None;
                }
                lhs %= rhs;
            }
            _ => break,
        }
    }
    Some(lhs)
}

fn parse_pow(t: &[u8], pos: &mut usize) -> Option<f64> {
    let base = parse_unary(t, pos)?;
    if *pos < t.len() && t[*pos] == b'^' {
        *pos += 1;
        let exp = parse_unary(t, pos)?;
        Some(base.powf(exp))
    } else {
        Some(base)
    }
}

fn parse_unary(t: &[u8], pos: &mut usize) -> Option<f64> {
    if *pos < t.len() && t[*pos] == b'-' {
        *pos += 1;
        return Some(-parse_unary(t, pos)?);
    }
    if *pos < t.len() && t[*pos] == b'+' {
        *pos += 1;
        return parse_unary(t, pos);
    }
    if *pos < t.len() && t[*pos] == b'(' {
        *pos += 1;
        let v = parse_add_sub(t, pos)?;
        if *pos >= t.len() || t[*pos] != b')' {
            return None;
        }
        *pos += 1;
        return Some(v);
    }
    let start = *pos;
    let mut seen_dot = false;
    while *pos < t.len() {
        let b = t[*pos];
        if b.is_ascii_digit() {
            *pos += 1;
        } else if b == b'.' && !seen_dot {
            seen_dot = true;
            *pos += 1;
        } else {
            break;
        }
    }
    if *pos == start {
        return None;
    }
    std::str::from_utf8(&t[start..*pos])
        .ok()?
        .parse::<f64>()
        .ok()
}

fn format_math_number(val: f64) -> String {
    let rounded = (val * 10_000.0).round() / 10_000.0;
    let neg = rounded < 0.0;
    let abs = rounded.abs();
    let s = if (abs - abs.trunc()).abs() < 1e-6 {
        format!("{:.0}", abs)
    } else {
        format!("{abs:.4}")
            .trim_end_matches('0')
            .trim_end_matches('.')
            .to_owned()
    };
    let (int_part, frac_part) = match s.split_once('.') {
        Some((i, f)) => (i, Some(f)),
        None => (s.as_str(), None),
    };
    let mut with_sep = String::new();
    for (idx, ch) in int_part.chars().rev().enumerate() {
        if idx > 0 && idx % 3 == 0 {
            with_sep.push(',');
        }
        with_sep.push(ch);
    }
    let int_fmt: String = with_sep.chars().rev().collect();
    let sign = if neg { "-" } else { "" };
    match frac_part {
        Some(f) => format!("{sign}{int_fmt}.{f}"),
        None => format!("{sign}{int_fmt}"),
    }
}

/// Pure-Rust human-readable explainer for standard 5-field Cron expressions.
pub fn explain_cron_expr(input: &str) -> Option<String> {
    if input.contains('\n') || input.len() > 64 {
        return None;
    }
    let parts: Vec<&str> = input.split_whitespace().collect();
    if parts.len() != 5 {
        return None;
    }
    for p in &parts {
        if !p
            .bytes()
            .all(|b| b.is_ascii_digit() || matches!(b, b'*' | b'/' | b'-' | b','))
        {
            return None;
        }
    }
    let (min, hr, dom, mon, dow) = (parts[0], parts[1], parts[2], parts[3], parts[4]);
    let desc = match (min, hr, dom, mon, dow) {
        ("*", "*", "*", "*", "*") => "Every minute".to_owned(),
        (m, "*", "*", "*", "*") if m.starts_with("*/") => {
            format!("Every {} minutes", &m[2..])
        }
        ("0", h, "*", "*", "*") if h.starts_with("*/") => {
            format!("Every {} hours", &h[2..])
        }
        ("0", "*", "*", "*", "*") => "Every hour on the hour".to_owned(),
        (m, h, "*", "*", "*")
            if m.bytes().all(|b| b.is_ascii_digit()) && h.bytes().all(|b| b.is_ascii_digit()) =>
        {
            format!(
                "Daily at {:02}:{:02}",
                h.parse::<u32>().ok()?,
                m.parse::<u32>().ok()?
            )
        }
        (m, h, "*", "*", "1-5")
            if m.bytes().all(|b| b.is_ascii_digit()) && h.bytes().all(|b| b.is_ascii_digit()) =>
        {
            format!(
                "Weekdays (Mon–Fri) at {:02}:{:02}",
                h.parse::<u32>().ok()?,
                m.parse::<u32>().ok()?
            )
        }
        _ => format!("Cron: min {min}, hr {hr}, day {dom}, mon {mon}, dow {dow}"),
    };
    Some(desc)
}

fn build_color_doc(rgb: u32) -> RichPreviewDoc {
    let r = (rgb >> 16) & 0xff;
    let g = (rgb >> 8) & 0xff;
    let b = rgb & 0xff;
    let (h, s, l) = crate::color::rgb_to_hsl_tuple((r << 16) | (g << 8) | b);
    let lum = crate::color::relative_luminance(r as u8, g as u8, b as u8) as f32;
    let contrast_white = (1.05) / (lum + 0.05);
    let contrast_black = (lum + 0.05) / 0.05;
    let hex = format!("#{r:02X}{g:02X}{b:02X}");
    let rgb_str = format!("rgb({r}, {g}, {b})");
    let hsl_str = format!("hsl({h}°, {s}%, {l}%)");
    RichPreviewDoc {
        kind: RichPreviewKind::Color,
        blocks: vec![
            PreviewBlock::ColorSwatch {
                rgb,
                hex: hex.clone(),
                rgb_str: rgb_str.clone(),
                hsl_str: hsl_str.clone(),
                contrast_white,
                contrast_black,
            },
            PreviewBlock::ShadeStrip {
                shades: crate::role_tools::generate_color_shades(rgb),
            },
            PreviewBlock::KeyValue {
                key: "HEX".to_owned(),
                value: hex,
                accent: false,
            },
            PreviewBlock::KeyValue {
                key: "RGB".to_owned(),
                value: rgb_str,
                accent: false,
            },
            PreviewBlock::KeyValue {
                key: "OKLCH".to_owned(),
                value: crate::role_tools::rgb_to_oklch_string(rgb),
                accent: true,
            },
            PreviewBlock::KeyValue {
                key: "Tailwind".to_owned(),
                value: crate::role_tools::nearest_tailwind_color(rgb).to_owned(),
                accent: false,
            },
            PreviewBlock::KeyValue {
                key: "HSL".to_owned(),
                value: hsl_str,
                accent: false,
            },
            PreviewBlock::KeyValue {
                key: "WCAG".to_owned(),
                value: format!("White {contrast_white:.1}:1 · Black {contrast_black:.1}:1"),
                accent: contrast_white >= 4.5 || contrast_black >= 4.5,
            },
        ],
    }
}

fn try_build_timestamp_doc(s: &str) -> Option<RichPreviewDoc> {
    if !s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let val: i64 = s.parse().ok()?;
    let (secs, unit) = if s.len() == 10 && (946_684_800..=4_102_444_800).contains(&val) {
        (val, "Seconds (Unix)")
    } else if s.len() == 13 && (946_684_800_000..=4_102_444_800_000).contains(&val) {
        (val / 1000, "Milliseconds (Unix)")
    } else {
        return None;
    };
    let (year, month, day, hour, min, sec) = civil_from_unix_secs(secs);
    let iso = format!("{year:04}-{month:02}-{day:02} {hour:02}:{min:02}:{sec:02} UTC");
    Some(RichPreviewDoc {
        kind: RichPreviewKind::Timestamp,
        blocks: vec![
            PreviewBlock::Heading {
                level: 2,
                text: iso,
            },
            PreviewBlock::KeyValue {
                key: "Unit".to_owned(),
                value: unit.to_owned(),
                accent: false,
            },
            PreviewBlock::KeyValue {
                key: "Seconds".to_owned(),
                value: secs.to_string(),
                accent: false,
            },
            PreviewBlock::KeyValue {
                key: "Millis".to_owned(),
                value: (secs * 1000).to_string(),
                accent: false,
            },
        ],
    })
}

fn civil_from_unix_secs(secs: i64) -> (i64, u32, u32, u32, u32, u32) {
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400) as u32;
    let (year, month, day) = crate::context_tools::civil_from_days(days);
    (year, month, day, rem / 3600, (rem % 3600) / 60, rem % 60)
}

fn build_url_doc(url: &str) -> RichPreviewDoc {
    let mut blocks = Vec::new();
    let without_scheme = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))
        .unwrap_or(url);
    let (host_and_path, query_opt) = match without_scheme.split_once('?') {
        Some((hp, q)) => (hp, Some(q.split('#').next().unwrap_or(q))),
        None => (
            without_scheme.split('#').next().unwrap_or(without_scheme),
            None,
        ),
    };
    let (host, path) = match host_and_path.split_once('/') {
        Some((h, p)) => (h, format!("/{p}")),
        None => (host_and_path, "/".to_owned()),
    };
    blocks.push(PreviewBlock::KeyValue {
        key: "Host".to_owned(),
        value: host.to_owned(),
        accent: true,
    });
    blocks.push(PreviewBlock::KeyValue {
        key: "Path".to_owned(),
        value: path,
        accent: false,
    });
    if let Some(q) = query_opt {
        blocks.push(PreviewBlock::Divider);
        for pair in q.split('&').take(MAX_PREVIEW_BLOCKS - 4) {
            if pair.is_empty() {
                continue;
            }
            let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
            let is_tracker = crate::smart_content::is_url_tracking_param(k);
            blocks.push(PreviewBlock::KeyValue {
                key: k.to_owned(),
                value: v.to_owned(),
                accent: is_tracker,
            });
        }
    }
    RichPreviewDoc {
        kind: RichPreviewKind::Url,
        blocks,
    }
}

fn build_json_like_doc(kind: RichPreviewKind, pretty: &str) -> RichPreviewDoc {
    let mut blocks = Vec::new();
    for line in pretty.lines().take(MAX_PREVIEW_BLOCKS) {
        let t = line.trim_start();
        let tone = if t.starts_with('"') && t.contains("\":") {
            LineTone::Keyword
        } else {
            LineTone::Normal
        };
        blocks.push(PreviewBlock::CodeLine {
            text: line.to_owned(),
            tone,
        });
    }
    RichPreviewDoc { kind, blocks }
}

fn looks_like_diff(s: &str) -> bool {
    let mut has_header = false;
    let mut adds = 0usize;
    let mut dels = 0usize;
    for line in s.lines().take(40) {
        if line.starts_with("diff --git") || line.starts_with("@@ ") {
            has_header = true;
        } else if line.starts_with('+') && !line.starts_with("+++") {
            adds += 1;
        } else if line.starts_with('-') && !line.starts_with("---") {
            dels += 1;
        }
    }
    has_header || (adds >= 2 && dels >= 1)
}

fn build_diff_doc(s: &str) -> RichPreviewDoc {
    let mut blocks = Vec::new();
    for line in s.lines().take(MAX_PREVIEW_BLOCKS) {
        let tone = if line.starts_with("@@ ") || line.starts_with("diff --git") {
            LineTone::DiffHunk
        } else if line.starts_with('+') && !line.starts_with("+++") {
            LineTone::DiffAdd
        } else if line.starts_with('-') && !line.starts_with("---") {
            LineTone::DiffDel
        } else {
            LineTone::Normal
        };
        blocks.push(PreviewBlock::CodeLine {
            text: line.to_owned(),
            tone,
        });
    }
    RichPreviewDoc {
        kind: RichPreviewKind::Diff,
        blocks,
    }
}

fn has_meaningful_html_structure(html: &str) -> bool {
    let low = html.to_ascii_lowercase();
    low.contains("<h1")
        || low.contains("<h2")
        || low.contains("<h3")
        || low.contains("<ul")
        || low.contains("<ol")
        || low.contains("<li")
        || low.contains("<table")
        || low.contains("<blockquote")
        || low.contains("<pre")
        || low.contains("<code")
        || low.contains("<a href")
        || low.matches("<p").count() >= 2
}

fn looks_like_html(s: &str) -> bool {
    let low = s.to_ascii_lowercase();
    low.contains("<div")
        || low.contains("<p>")
        || low.contains("<h1")
        || low.contains("<h2")
        || low.contains("<ul")
        || low.contains("<table")
        || low.contains("<a href")
        || low.contains("<!doctype html")
        || low.contains("<html")
        || low.contains("<body")
}

fn looks_like_markdown(s: &str) -> bool {
    let mut signals = 0usize;
    for line in s.lines().take(30) {
        let t = line.trim_start();
        if t.starts_with("# ") || t.starts_with("## ") || t.starts_with("### ") {
            signals += 2;
        } else if t.starts_with("- ") || t.starts_with("* ") || t.starts_with("> ") {
            signals += 1;
        } else if t.starts_with("```") {
            signals += 2;
        } else if t.contains("**") || t.contains("](") {
            signals += 1;
        }
    }
    signals >= 2
}

fn build_markdown_doc(kind: RichPreviewKind, md: &str) -> RichPreviewDoc {
    let mut blocks = Vec::new();
    let mut in_fence = false;
    for raw in md.lines() {
        if blocks.len() >= MAX_PREVIEW_BLOCKS {
            break;
        }
        let line = raw.trim_end();
        let trimmed = line.trim_start();
        if trimmed.starts_with("```") {
            in_fence = !in_fence;
            continue;
        }
        if in_fence {
            blocks.push(PreviewBlock::CodeLine {
                text: line.to_owned(),
                tone: LineTone::Normal,
            });
            continue;
        }
        if trimmed.is_empty() {
            continue;
        }
        if trimmed == "---" || trimmed == "***" {
            blocks.push(PreviewBlock::Divider);
        } else if let Some(rest) = trimmed.strip_prefix("### ") {
            blocks.push(PreviewBlock::Heading {
                level: 3,
                text: strip_md_inline(rest),
            });
        } else if let Some(rest) = trimmed.strip_prefix("## ") {
            blocks.push(PreviewBlock::Heading {
                level: 2,
                text: strip_md_inline(rest),
            });
        } else if let Some(rest) = trimmed.strip_prefix("# ") {
            blocks.push(PreviewBlock::Heading {
                level: 1,
                text: strip_md_inline(rest),
            });
        } else if let Some(rest) = trimmed
            .strip_prefix("- ")
            .or_else(|| trimmed.strip_prefix("* "))
        {
            blocks.push(PreviewBlock::Bullet {
                text: strip_md_inline(rest),
            });
        } else if let Some(rest) = trimmed.strip_prefix("> ") {
            blocks.push(PreviewBlock::Quote {
                text: strip_md_inline(rest),
            });
        } else if trimmed.starts_with('|') && trimmed.ends_with('|') {
            let inner = trimmed.trim_matches('|');
            if inner.chars().all(|c| matches!(c, '-' | ':' | '|' | ' ')) {
                continue;
            }
            let cells: Vec<String> = inner
                .split('|')
                .map(|c| strip_md_inline(c.trim()))
                .collect();
            let is_header = !matches!(blocks.last(), Some(PreviewBlock::TableRow { .. }));
            blocks.push(PreviewBlock::TableRow { cells, is_header });
        } else {
            blocks.push(PreviewBlock::Paragraph {
                text: strip_md_inline(trimmed),
            });
        }
    }
    RichPreviewDoc { kind, blocks }
}

fn strip_md_inline(s: &str) -> String {
    s.replace("**", "").replace("__", "").replace('`', "")
}

fn looks_like_code(s: &str) -> bool {
    if !s.contains('\n') {
        return false;
    }
    let mut hits = 0usize;
    for line in s.lines().take(25) {
        let t = line.trim();
        if t.starts_with("fn ")
            || t.starts_with("pub ")
            || t.starts_with("let ")
            || t.starts_with("const ")
            || t.starts_with("import ")
            || t.starts_with("export ")
            || t.starts_with("function ")
            || t.starts_with("def ")
            || t.starts_with("class ")
            || t.starts_with("SELECT ")
            || t.starts_with("//")
            || t.ends_with('{')
            || t.ends_with(';')
        {
            hits += 1;
        }
    }
    hits >= 2
}

fn build_code_doc(s: &str, lang: Option<CodeLang>) -> RichPreviewDoc {
    let mut blocks = Vec::new();
    for line in s.lines().take(MAX_PREVIEW_BLOCKS) {
        let t = line.trim_start();
        let tone = if t.starts_with("//") || t.starts_with('#') || t.starts_with("--") {
            LineTone::Comment
        } else if t.starts_with("pub ")
            || t.starts_with("fn ")
            || t.starts_with("let ")
            || t.starts_with("const ")
            || t.starts_with("import ")
            || t.starts_with("export ")
            || t.starts_with("def ")
            || t.starts_with("class ")
            || t.starts_with("return ")
            || t.starts_with("SELECT ")
        {
            LineTone::Keyword
        } else {
            LineTone::Normal
        };
        blocks.push(PreviewBlock::CodeLine {
            text: line.to_owned(),
            tone,
        });
    }
    RichPreviewDoc {
        kind: RichPreviewKind::Code(lang),
        blocks,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_rich_docs_for_markdown_html_color_diff_url_and_timestamp() {
        let md = build_rich_preview(
            "# Title\n- Item A\n> Note\n```\nlet x = 1;\n```",
            None,
            false,
        )
        .expect("markdown doc");
        assert_eq!(md.kind, RichPreviewKind::Markdown);
        assert!(matches!(
            md.blocks[0],
            PreviewBlock::Heading { level: 1, .. }
        ));

        let rich = build_rich_preview("plain", Some("<h2>Hello</h2><p>World</p>"), false)
            .expect("rich text doc");
        assert_eq!(rich.kind, RichPreviewKind::RichText);

        // Plain span-wrapped text copied from a browser must NOT be misclassified as HTML.
        assert!(
            build_rich_preview("Hello world", Some("<span>Hello world</span>"), false).is_none()
        );
        assert_eq!(
            classify_text_badge("Hello world", false, false),
            "Plain Text"
        );
        assert_eq!(classify_text_badge("Hello world", true, false), "Rich Text");
        assert_eq!(
            classify_text_badge("<div><h1>Hi</h1></div>", false, false),
            "HTML Text"
        );
        assert_eq!(
            classify_text_badge("# Title\n- item", false, false),
            "Markdown Text"
        );
        assert!(build_rich_preview_for_file("page.html", "<h1>Hi</h1><p>Body</p>").is_some());
        assert!(build_rich_preview_for_file("notes.md", "Simple paragraph").is_some());
        assert_eq!(
            evaluate_math_preview("145000 * 1.11").as_deref(),
            Some("= 160,950")
        );
        assert!(evaluate_math_preview("145000").is_none());
        let cron = build_rich_preview("*/5 * * * *", None, false).expect("cron doc");
        assert_eq!(cron.kind, RichPreviewKind::Cron);
        let csv =
            build_rich_preview_for_file("sales.csv", "Name,Qty\nApple,10\nPear,5").expect("csv");
        assert_eq!(csv.kind, RichPreviewKind::Csv);
        assert_eq!(csv_dimensions("Name,Qty\nApple,10\nPear,5"), Some((2, 3)));
        let nb = build_rich_preview_for_file(
            "demo.ipynb",
            r##"{"cells":[{"cell_type":"markdown","source":["# Intro\n"]},{"cell_type":"code","source":["print(1)\n"]}]}"##,
        )
        .expect("ipynb");
        assert_eq!(nb.kind, RichPreviewKind::Notebook);

        let col = build_rich_preview("#10B981", None, false).expect("color doc");
        assert_eq!(col.kind, RichPreviewKind::Color);
        assert!(matches!(
            col.blocks[0],
            PreviewBlock::ColorSwatch { rgb: 0x10B981, .. }
        ));

        let diff = build_rich_preview("diff --git a/a b/a\n@@ -1 +1 @@\n-old\n+new", None, false)
            .expect("diff doc");
        assert_eq!(diff.kind, RichPreviewKind::Diff);

        let url = build_rich_preview("https://example.com/docs?utm_source=x&q=rust", None, false)
            .expect("url doc");
        assert_eq!(url.kind, RichPreviewKind::Url);

        let ts = build_rich_preview("1735261200", None, false).expect("timestamp doc");
        assert_eq!(ts.kind, RichPreviewKind::Timestamp);

        // Plain everyday prose returns None so editable Raw mode is used directly.
        assert!(build_rich_preview("Besok meeting jam 10 di kantor ya", None, false).is_none());
    }

    #[test]
    fn ipynb_parser_preserves_brackets_inside_strings() {
        let nb = build_rich_preview_for_file(
            "brackets.ipynb",
            r##"{"cells":[{"cell_type":"code","source":["x = [1, 2, 3]\n","print(x[0])\n"]}]}"##,
        )
        .expect("ipynb");
        let joined = nb
            .blocks
            .iter()
            .filter_map(|b| match b {
                PreviewBlock::CodeLine { text, .. } | PreviewBlock::Paragraph { text } => {
                    Some(text.as_str())
                }
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("\n");
        assert!(joined.contains("x = [1, 2, 3]"), "got: {joined}");
        assert!(joined.contains("print(x[0])"), "got: {joined}");
    }
}
