//! Pure-Rust daily productivity, developer code-gen, and admin helper tools (zero external crates).
//! Covers:
//! 1. Markdown <-> WhatsApp / Plain Text converter
//! 2. PII & Secret Anonymizer (`[EMAIL_1]`, `[PHONE_1]`, `[IP_1]`, `[REDACTED_KEY]`)
//! 3. Terminal & Code Noise Cleaner (ANSI escape, line numbers/diff markers, curly quotes -> ASCII)
//! 4. Email List Extractor & Delimiter Switcher (`,` <-> `;`)
//! 5. JSON -> TypeScript interface / Rust serde struct / Go struct / Python dataclass / JSON Schema
//! 6. cURL -> axios / reqwest (Rust) snippets (extends existing `context_tools::curl_to_fetch` & `python`)
//! 7. Connection String / DSN Inspector (`postgres://`, `mysql://`, `redis://`, `mongodb+srv://`) + sanitize
//! 8. SQL Formatter, table extractor & JSON/TSV -> `INSERT INTO`
//! 9. Git URL & Repo Switcher (`HTTPS <-> SSH`, `git clone`, `owner/repo`)
//! 10. Stack Trace Path Chips (`src/main.rs:142`, `app.ts:88:12`)
//! 11. Smart Date Countdown, Working Days & `+7d` / `+30d` shifter
//! 12. YouTube & Media Link Tools (standardize `shorts/` & `youtu.be/`, strip/add `&t=`, thumbnail URL)
//! 13. Google Maps Link -> `@lat,lng` coordinates
//! 14. Readable Number Chunking (`1234 5678 9012` <-> `123456789012`)
//! 15. Ad-Hoc Placeholder Detector & Filler (`{{nama}}`, `[NAMA]`, `<HOST>`)

use crate::context_tools::is_curl_command;
use crate::role_tools::extract_emails;

// ── 1. Markdown <-> WhatsApp / Plain Text ────────────────────────────────────────────────────

/// Returns `true` when text contains meaningful Markdown syntax (`**bold**`, `### `, `[t](u)`, `~~`, `> `).
pub fn looks_like_markdown_rich(text: &str) -> bool {
    text.contains("**")
        || text.contains("~~")
        || text.contains("](")
        || text.lines().any(|l| {
            let t = l.trim_start();
            t.starts_with('#') && t.trim_start_matches('#').starts_with(' ')
                || t.starts_with("> ")
                || t.starts_with("```")
        })
}

/// Converts Markdown into WhatsApp/Telegram-friendly formatting (`**x**` -> `*x*`, `~~x~~` -> `~x~`).
pub fn markdown_to_whatsapp(input: &str) -> String {
    let mut out = Vec::new();
    let mut in_fence = false;
    for line in input.lines() {
        let t = line.trim();
        if t.starts_with("```") {
            in_fence = !in_fence;
            out.push("```".to_owned());
            continue;
        }
        if in_fence {
            out.push(line.to_owned());
            continue;
        }
        // Headings -> *Heading*
        let trimmed = line.trim_start();
        if trimmed.starts_with('#') && trimmed.trim_start_matches('#').starts_with(' ') {
            let heading = trimmed.trim_start_matches('#').trim();
            out.push(format!("*{heading}*"));
            continue;
        }
        // Unordered list markers `- ` / `* ` -> `• `
        let mut s = if let Some(r) = trimmed
            .strip_prefix("- ")
            .or_else(|| trimmed.strip_prefix("* "))
        {
            format!("• {r}")
        } else {
            line.to_owned()
        };
        s = convert_md_links(&s, true);
        s = s
            .replace("**", "\x01")
            .replace("~~", "~")
            .replace('\x01', "*");
        out.push(s);
    }
    out.join("\n")
}

/// Strips Markdown symbols into clean plain text suitable for Word / Email.
pub fn strip_markdown_plain(input: &str) -> String {
    let mut out = Vec::new();
    for line in input.lines() {
        let t = line.trim();
        if t.starts_with("```") {
            continue;
        }
        let mut s = if t.starts_with('#') && t.trim_start_matches('#').starts_with(' ') {
            t.trim_start_matches('#').trim().to_owned()
        } else if let Some(r) = t.strip_prefix("> ") {
            r.to_owned()
        } else if let Some(r) = t.strip_prefix("- ").or_else(|| t.strip_prefix("* ")) {
            r.to_owned()
        } else {
            line.to_owned()
        };
        s = convert_md_links(&s, false);
        s = s.replace("**", "").replace("~~", "").replace('`', "");
        out.push(s);
    }
    out.join("\n")
}

fn convert_md_links(line: &str, keep_url: bool) -> String {
    let mut out = String::with_capacity(line.len());
    let mut rest = line;
    while let Some(open) = rest.find('[') {
        out.push_str(&rest[..open]);
        let after_open = &rest[open + 1..];
        if let Some(mid) = after_open.find("](") {
            let label = &after_open[..mid];
            let after_mid = &after_open[mid + 2..];
            if let Some(close) = after_mid.find(')') {
                let url = &after_mid[..close];
                if keep_url && !url.is_empty() {
                    out.push_str(&format!("{label} ({url})"));
                } else {
                    out.push_str(label);
                }
                rest = &after_mid[close + 1..];
                continue;
            }
        }
        out.push('[');
        rest = after_open;
    }
    out.push_str(rest);
    out
}

// ── 2. PII & Secret Anonymizer ───────────────────────────────────────────────────────────────

/// Anonymizes emails, phones, IPv4, JWTs, and API keys into deterministic safe tokens
/// (`[EMAIL_1]`, `[PHONE_1]`, `[IP_1]`, `[REDACTED_KEY]`). Returns `(anonymized, count)`.
pub fn anonymize_pii_and_secrets(input: &str) -> (String, usize) {
    let mut email_map: Vec<String> = Vec::new();
    let mut phone_map: Vec<String> = Vec::new();
    let mut ip_map: Vec<String> = Vec::new();
    let mut count = 0usize;

    let mut out_lines = Vec::new();
    for line in input.lines() {
        let tokens: Vec<&str> = line.split(' ').collect();
        let mut out_tokens = Vec::new();
        let mut i = 0usize;
        while i < tokens.len() {
            let raw_tok = tokens[i];
            // Join two-part international phone numbers like `+62 812-3456-7890` before matching.
            if i + 1 < tokens.len() {
                let (lead1, core1, _) = split_punct(raw_tok);
                let (_, core2, trail2) = split_punct(tokens[i + 1]);
                let pair = format!("{core1} {core2}");
                if core1.starts_with('+') && core1.len() <= 5 && is_single_phone_number(&pair) {
                    let idx = intern(&mut phone_map, &pair);
                    count += 1;
                    out_tokens.push(format!("{lead1}[PHONE_{idx}]{trail2}"));
                    i += 2;
                    continue;
                }
            }
            let (lead, core, trail) = split_punct(raw_tok);
            let repl = if is_secret_token(core) {
                count += 1;
                Some("[REDACTED_KEY]".to_owned())
            } else if is_jwt_like(core) {
                count += 1;
                Some("[REDACTED_JWT]".to_owned())
            } else if core.contains('@') && core.contains('.') && core.len() >= 5 {
                let idx = intern(&mut email_map, core);
                count += 1;
                Some(format!("[EMAIL_{idx}]"))
            } else if crate::type_registry::is_valid_ipv4(core) {
                let idx = intern(&mut ip_map, core);
                count += 1;
                Some(format!("[IP_{idx}]"))
            } else if is_phone_exact(core) {
                let idx = intern(&mut phone_map, core);
                count += 1;
                Some(format!("[PHONE_{idx}]"))
            } else {
                None
            };
            if let Some(r) = repl {
                out_tokens.push(format!("{lead}{r}{trail}"));
            } else {
                out_tokens.push(raw_tok.to_owned());
            }
            i += 1;
        }
        out_lines.push(out_tokens.join(" "));
    }
    (out_lines.join("\n"), count)
}

fn intern(list: &mut Vec<String>, val: &str) -> usize {
    if let Some(pos) = list.iter().position(|x| x.eq_ignore_ascii_case(val)) {
        pos + 1
    } else {
        list.push(val.to_owned());
        list.len()
    }
}

fn split_punct(tok: &str) -> (&str, &str, &str) {
    let lead_len = tok
        .bytes()
        .take_while(|b| matches!(b, b'(' | b'[' | b'"' | b'\'' | b'<'))
        .count();
    let tail_len = tok[lead_len..]
        .bytes()
        .rev()
        .take_while(|b| {
            matches!(
                b,
                b')' | b']' | b'"' | b'\'' | b',' | b';' | b'.' | b'>' | b':'
            )
        })
        .count();
    let end = tok.len().saturating_sub(tail_len).max(lead_len);
    (&tok[..lead_len], &tok[lead_len..end], &tok[end..])
}

fn is_secret_token(s: &str) -> bool {
    let prefixes = [
        "sk-", "pk_live_", "sk_live_", "ghp_", "gho_", "xoxb-", "AKIA", "AIza",
    ];
    prefixes.iter().any(|p| s.starts_with(p) && s.len() >= 16)
}

fn is_jwt_like(s: &str) -> bool {
    s.starts_with("eyJ") && s.matches('.').count() == 2 && s.len() >= 24
}

/// Returns `true` when `raw` is a single phone number (international or local, 10–15 digits).
/// Rejects negative numbers, unbalanced parentheses, trailing separators, and bare Unix timestamps.
pub fn is_single_phone_number(raw: &str) -> bool {
    let s = raw.trim();
    if s.is_empty() || s.len() > 24 || s.contains('\n') {
        return false;
    }
    if s.starts_with('-') || s.ends_with('-') || s.ends_with('(') {
        return false;
    }
    if !s
        .bytes()
        .all(|b| b.is_ascii_digit() || matches!(b, b'+' | b'-' | b' ' | b'(' | b')'))
    {
        return false;
    }
    if s.bytes().skip(1).any(|b| b == b'+') {
        return false;
    }
    let mut depth = 0i32;
    for b in s.bytes() {
        if b == b'(' {
            depth += 1;
        } else if b == b')' {
            depth -= 1;
            if depth < 0 {
                return false;
            }
        }
    }
    if depth != 0 {
        return false;
    }
    let digits = s.bytes().filter(u8::is_ascii_digit).count();
    if !(10..=15).contains(&digits) {
        return false;
    }
    // Plain unformatted 10- or 13-digit integers in the Unix epoch range (2001..2100) are timestamps.
    if s.bytes().all(|b| b.is_ascii_digit())
        && matches!(digits, 10 | 13)
        && let Ok(val) = s.parse::<i64>()
    {
        let secs = if digits == 13 { val / 1_000 } else { val };
        if (1_000_000_000..=4_102_444_800).contains(&secs) {
            return false;
        }
    }
    true
}

/// Returns `true` when `raw` matches an Indonesian mobile number eligible for WhatsApp quick links.
pub fn is_wa_eligible_phone(raw: &str) -> bool {
    let s = raw.trim();
    if !is_single_phone_number(s) {
        return false;
    }
    let digits: String = s.chars().filter(char::is_ascii_digit).collect();
    (10..=14).contains(&digits.len())
        && (s.starts_with("+62") || digits.starts_with("08") || digits.starts_with("628"))
}

fn is_phone_exact(s: &str) -> bool {
    !s.contains(' ')
        && is_single_phone_number(s)
        && (s.starts_with("+62") || s.starts_with("08") || s.starts_with('+'))
}

// ── 3. Terminal & Code Noise Cleaner ─────────────────────────────────────────────────────────

pub fn has_ansi_codes(text: &str) -> bool {
    text.contains("\x1b[")
}

/// Removes ANSI CSI escape sequences (`\x1b[31m`, `\x1b[0m`, etc.).
pub fn strip_ansi_codes(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\x1b' && chars.peek() == Some(&'[') {
            chars.next();
            for nc in chars.by_ref() {
                if nc.is_ascii_alphabetic() {
                    break;
                }
            }
            continue;
        }
        out.push(c);
    }
    out
}

pub fn has_line_numbers_or_diff(text: &str) -> bool {
    let mut hits = 0usize;
    for l in text.lines().take(12) {
        if strip_single_line_prefix(l).is_some() {
            hits += 1;
        }
    }
    hits >= 2
}

/// Strips tutorial line numbers (`1 | `, `02: `) or diff markers (`+`/`-`) from lines.
pub fn strip_line_numbers_and_diff(text: &str) -> String {
    text.lines()
        .map(|l| strip_single_line_prefix(l).unwrap_or(l))
        .collect::<Vec<_>>()
        .join("\n")
}

fn strip_single_line_prefix(line: &str) -> Option<&str> {
    let trimmed = line.trim_start();
    // Diff marker `+code` or `-code` (ignore `+++`/`---`)
    if (trimmed.starts_with('+') && !trimmed.starts_with("+++"))
        || (trimmed.starts_with('-') && !trimmed.starts_with("---"))
    {
        return Some(&trimmed[1..]);
    }
    // Line number prefix: `1 | `, `02: `, `12. `
    let digits = trimmed.bytes().take_while(u8::is_ascii_digit).count();
    if (1..=6).contains(&digits) {
        let rest = &trimmed[digits..];
        let rtrim = rest.trim_start();
        if let Some(after) = rtrim.strip_prefix('|').or_else(|| rtrim.strip_prefix(':')) {
            return Some(after.strip_prefix(' ').unwrap_or(after));
        }
    }
    None
}

pub fn has_curly_quotes(text: &str) -> bool {
    text.chars()
        .any(|c| matches!(c, '“' | '”' | '‘' | '’' | '—' | '–'))
}

/// Converts curly quotes and em/en-dashes (`“ ” ‘ ’ — –`) into straight ASCII (`" ' -`).
pub fn normalize_curly_quotes(text: &str) -> String {
    text.chars()
        .map(|c| match c {
            '“' | '”' => '"',
            '‘' | '’' => '\'',
            '—' | '–' => '-',
            other => other,
        })
        .collect()
}

// ── 4. Email List Extractor & Delimiter Switcher ─────────────────────────────────────────────

/// Extracts unique emails joined with `delimiter` (`,` for Gmail, `;` for Outlook).
pub fn extract_emails_with_delimiter(raw: &str, delimiter: &str) -> Result<String, &'static str> {
    let list = extract_emails(raw)?;
    Ok(list
        .split([',', ';', '\n'])
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join(delimiter))
}

// ── 5. JSON -> Type / Struct Generator (Zero-AI) ─────────────────────────────────────────────

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JsonCodeTarget {
    TypeScript,
    RustSerde,
    GoStruct,
    PythonDataclass,
    JsonSchema,
}

impl JsonCodeTarget {
    pub const ALL: [Self; 5] = [
        Self::TypeScript,
        Self::RustSerde,
        Self::GoStruct,
        Self::PythonDataclass,
        Self::JsonSchema,
    ];

    pub const fn label(self) -> &'static str {
        match self {
            Self::TypeScript => "TS Interface",
            Self::RustSerde => "Rust Struct",
            Self::GoStruct => "Go Struct",
            Self::PythonDataclass => "Py Dataclass",
            Self::JsonSchema => "JSON Schema",
        }
    }
}

/// Generates typed code / schema from a flat JSON object (`{"id": 1, "name": "A", "ok": true}`).
pub fn json_to_typed_code(json: &str, target: JsonCodeTarget) -> Result<String, &'static str> {
    let fields = parse_top_level_json_fields(json)?;
    if fields.is_empty() {
        return Err("No JSON object fields found");
    }
    match target {
        JsonCodeTarget::TypeScript => {
            let mut out = String::from("export interface Root {\n");
            for (k, t) in &fields {
                let ts_t = match t {
                    JType::String => "string",
                    JType::Int | JType::Float => "number",
                    JType::Bool => "boolean",
                    JType::Array => "unknown[]",
                    JType::Object => "Record<string, unknown>",
                    JType::Null => "null",
                };
                out.push_str(&format!("  {k}: {ts_t};\n"));
            }
            out.push('}');
            Ok(out)
        }
        JsonCodeTarget::RustSerde => {
            let mut out = String::from(
                "#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]\npub struct Root {\n",
            );
            for (k, t) in &fields {
                let rs_t = match t {
                    JType::String => "String",
                    JType::Int => "i64",
                    JType::Float => "f64",
                    JType::Bool => "bool",
                    JType::Array => "Vec<serde_json::Value>",
                    JType::Object => "serde_json::Value",
                    JType::Null => "Option<serde_json::Value>",
                };
                let field_name = to_snake_safe(k);
                if field_name != *k {
                    out.push_str(&format!("    #[serde(rename = \"{k}\")]\n"));
                }
                out.push_str(&format!("    pub {field_name}: {rs_t},\n"));
            }
            out.push('}');
            Ok(out)
        }
        JsonCodeTarget::GoStruct => {
            let mut out = String::from("type Root struct {\n");
            for (k, t) in &fields {
                let go_t = match t {
                    JType::String => "string",
                    JType::Int => "int64",
                    JType::Float => "float64",
                    JType::Bool => "bool",
                    JType::Array => "[]any",
                    JType::Object => "map[string]any",
                    JType::Null => "any",
                };
                out.push_str(&format!("\t{} {go_t} `json:\"{k}\"`\n", to_pascal_safe(k)));
            }
            out.push('}');
            Ok(out)
        }
        JsonCodeTarget::PythonDataclass => {
            let mut out = String::from(
                "from dataclasses import dataclass\nfrom typing import Any\n\n@dataclass\nclass Root:\n",
            );
            for (k, t) in &fields {
                let py_t = match t {
                    JType::String => "str",
                    JType::Int => "int",
                    JType::Float => "float",
                    JType::Bool => "bool",
                    JType::Array => "list[Any]",
                    JType::Object => "dict[str, Any]",
                    JType::Null => "Any | None",
                };
                out.push_str(&format!("    {}: {py_t}\n", to_snake_safe(k)));
            }
            Ok(out)
        }
        JsonCodeTarget::JsonSchema => {
            let mut out = String::from(
                "{\n  \"$schema\": \"https://json-schema.org/draft/2020-12/schema\",\n  \"type\": \"object\",\n  \"properties\": {\n",
            );
            for (idx, (k, t)) in fields.iter().enumerate() {
                let st = match t {
                    JType::String => "string",
                    JType::Int => "integer",
                    JType::Float => "number",
                    JType::Bool => "boolean",
                    JType::Array => "array",
                    JType::Object => "object",
                    JType::Null => "null",
                };
                let comma = if idx + 1 < fields.len() { "," } else { "" };
                out.push_str(&format!("    \"{k}\": {{ \"type\": \"{st}\" }}{comma}\n"));
            }
            out.push_str("  }\n}");
            Ok(out)
        }
    }
}

#[derive(Debug, Clone, Copy)]
enum JType {
    String,
    Int,
    Float,
    Bool,
    Array,
    Object,
    Null,
}

fn parse_top_level_json_fields(raw: &str) -> Result<Vec<(String, JType)>, &'static str> {
    let s = raw.trim();
    if !(s.starts_with('{') && s.ends_with('}')) {
        return Err("Expected JSON object");
    }
    let body = &s[1..s.len() - 1];
    let bytes = body.as_bytes();
    let mut i = 0usize;
    let mut fields = Vec::new();
    while i < bytes.len() && fields.len() < 40 {
        while i < bytes.len() && matches!(bytes[i], b' ' | b'\t' | b'\r' | b'\n' | b',') {
            i += 1;
        }
        if i >= bytes.len() || bytes[i] != b'"' {
            break;
        }
        let key_start = i + 1;
        i = key_start;
        while i < bytes.len() && bytes[i] != b'"' {
            if bytes[i] == b'\\' {
                i += 1;
            }
            i += 1;
        }
        let key = body.get(key_start..i).ok_or("Invalid JSON key")?.to_owned();
        i = (i + 1).min(bytes.len());
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() || bytes[i] != b':' {
            return Err("Expected ':' in JSON object");
        }
        i += 1;
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        let (jtype, next_i) = scan_json_value(body, i);
        fields.push((key, jtype));
        i = next_i;
    }
    Ok(fields)
}

fn scan_json_value(s: &str, start: usize) -> (JType, usize) {
    let b = s.as_bytes();
    if start >= b.len() {
        return (JType::Null, start);
    }
    match b[start] {
        b'"' => {
            let mut i = start + 1;
            while i < b.len() {
                if b[i] == b'\\' {
                    i += 2;
                    continue;
                }
                if b[i] == b'"' {
                    return (JType::String, i + 1);
                }
                i += 1;
            }
            (JType::String, b.len())
        }
        b'{' | b'[' => {
            let open = b[start];
            let close = if open == b'{' { b'}' } else { b']' };
            let mut depth = 0i32;
            let mut in_str = false;
            let mut i = start;
            while i < b.len() {
                if b[i] == b'\\' && in_str {
                    i += 2;
                    continue;
                }
                if b[i] == b'"' {
                    in_str = !in_str;
                } else if !in_str {
                    if b[i] == open {
                        depth += 1;
                    } else if b[i] == close {
                        depth -= 1;
                        if depth == 0 {
                            let kind = if open == b'{' {
                                JType::Object
                            } else {
                                JType::Array
                            };
                            return (kind, i + 1);
                        }
                    }
                }
                i += 1;
            }
            (
                if open == b'{' {
                    JType::Object
                } else {
                    JType::Array
                },
                b.len(),
            )
        }
        _ => {
            let mut i = start;
            while i < b.len() && !matches!(b[i], b',' | b'}' | b'\n' | b'\r') {
                i += 1;
            }
            let tok = s[start..i].trim();
            let jt = if tok == "true" || tok == "false" {
                JType::Bool
            } else if tok == "null" {
                JType::Null
            } else if tok.contains('.') {
                JType::Float
            } else if tok.parse::<i64>().is_ok() {
                JType::Int
            } else {
                JType::String
            };
            (jt, i)
        }
    }
}

fn to_snake_safe(k: &str) -> String {
    let mut out = String::with_capacity(k.len() + 4);
    for (i, ch) in k.chars().enumerate() {
        if ch.is_ascii_uppercase() {
            if i > 0 {
                out.push('_');
            }
            out.push(ch.to_ascii_lowercase());
        } else if ch == '-' || ch == ' ' {
            out.push('_');
        } else {
            out.push(ch);
        }
    }
    out
}

fn to_pascal_safe(k: &str) -> String {
    k.split(['_', '-', ' '])
        .filter(|p| !p.is_empty())
        .map(|p| {
            let mut cs = p.chars();
            match cs.next() {
                Some(f) => format!("{}{}", f.to_ascii_uppercase(), cs.as_str()),
                None => String::new(),
            }
        })
        .collect()
}

// ── 6. cURL -> Axios & Rust Reqwest ──────────────────────────────────────────────────────────

pub fn curl_to_axios(raw: &str) -> Result<String, &'static str> {
    if !is_curl_command(raw) {
        return Err("Not a cURL command");
    }
    let url = crate::context_tools::curl_extract_url(raw)?;
    let method = if raw.contains(" -X POST") || raw.contains("--data") || raw.contains(" -d ") {
        "post"
    } else if raw.contains(" -X PUT") {
        "put"
    } else if raw.contains(" -X DELETE") {
        "delete"
    } else {
        "get"
    };
    Ok(format!(
        "import axios from 'axios';\n\nconst res = await axios.{method}('{url}');"
    ))
}

pub fn curl_to_reqwest(raw: &str) -> Result<String, &'static str> {
    if !is_curl_command(raw) {
        return Err("Not a cURL command");
    }
    let url = crate::context_tools::curl_extract_url(raw)?;
    let method = if raw.contains(" -X POST") || raw.contains("--data") || raw.contains(" -d ") {
        "post"
    } else if raw.contains(" -X PUT") {
        "put"
    } else if raw.contains(" -X DELETE") {
        "delete"
    } else {
        "get"
    };
    Ok(format!(
        "let res = reqwest::Client::new()\n    .{method}(\"{url}\")\n    .send()\n    .await?;"
    ))
}

// ── 7. Connection String / DSN Inspector ─────────────────────────────────────────────────────

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DsnInfo {
    pub scheme: String,
    pub host: String,
    pub port: String,
    pub database: String,
    pub params: String,
    pub sanitized: String,
}

/// Parses `postgres://`, `mysql://`, `redis://`, `mongodb://`, `mongodb+srv://` DSNs and redacts password.
pub fn parse_dsn(raw: &str) -> Option<DsnInfo> {
    let s = raw.trim();
    let (scheme, rest) = s.split_once("://")?;
    if !matches!(
        scheme.to_ascii_lowercase().as_str(),
        "postgres" | "postgresql" | "mysql" | "redis" | "rediss" | "mongodb" | "mongodb+srv"
    ) {
        return None;
    }
    let (auth_host, path_q) = match rest.find('/') {
        Some(idx) => (&rest[..idx], &rest[idx + 1..]),
        None => (rest, ""),
    };
    let (host_port, sanitized_auth) = match auth_host.rsplit_once('@') {
        Some((creds, hp)) => {
            let user = creds.split(':').next().unwrap_or("");
            if user.is_empty() {
                (hp, String::new())
            } else {
                (hp, format!("{user}@"))
            }
        }
        None => (auth_host, String::new()),
    };
    let (host, port) = match host_port.rsplit_once(':') {
        Some((h, p)) if p.bytes().all(|b| b.is_ascii_digit()) => (h.to_owned(), p.to_owned()),
        _ => (host_port.to_owned(), String::new()),
    };
    if host.is_empty() {
        return None;
    }
    let (database, params) = match path_q.split_once('?') {
        Some((db, q)) => (db.to_owned(), q.to_owned()),
        None => (path_q.to_owned(), String::new()),
    };
    let path_part = if database.is_empty() {
        String::new()
    } else {
        format!("/{database}")
    };
    let q_part = if params.is_empty() {
        String::new()
    } else {
        format!("?{params}")
    };
    let sanitized = format!("{scheme}://{sanitized_auth}{host_port}{path_part}{q_part}");
    Some(DsnInfo {
        scheme: scheme.to_owned(),
        host,
        port,
        database,
        params,
        sanitized,
    })
}

// ── 8. SQL Formatter, Tables & INSERT Generator ──────────────────────────────────────────────

/// Formats a single-line SQL query into readable indented clauses.
pub fn format_sql_readable(raw: &str) -> String {
    let mut s = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    for kw in [
        " SELECT ",
        " FROM ",
        " WHERE ",
        " INNER JOIN ",
        " LEFT JOIN ",
        " RIGHT JOIN ",
        " JOIN ",
        " GROUP BY ",
        " ORDER BY ",
        " HAVING ",
        " LIMIT ",
        " VALUES ",
        " SET ",
        " AND ",
        " OR ",
    ] {
        let padded = format!(" {s} ");
        let low = padded.to_ascii_uppercase();
        let kw_u = kw.trim();
        let mut rebuilt = String::new();
        let mut pos = 0usize;
        while let Some(rel) = low[pos..].find(kw) {
            let abs = pos + rel;
            rebuilt.push_str(&padded[pos..abs]);
            let prefix = if kw_u == "AND" || kw_u == "OR" {
                "\n  "
            } else {
                "\n"
            };
            rebuilt.push_str(prefix);
            rebuilt.push_str(kw_u);
            rebuilt.push(' ');
            pos = abs + kw.len();
        }
        rebuilt.push_str(&padded[pos..]);
        s = rebuilt.trim().to_owned();
    }
    s
}

/// Converts a TSV table (header row + data rows) into SQL `INSERT INTO` statements.
pub fn tsv_to_sql_insert(raw: &str, table_name: &str) -> Result<String, &'static str> {
    let mut lines = raw.lines().filter(|l| !l.trim().is_empty());
    let header_line = lines.next().ok_or("Empty table")?;
    let cols: Vec<&str> = header_line.split('\t').map(str::trim).collect();
    if cols.len() < 2 {
        return Err("Need at least 2 TSV columns");
    }
    let col_list = cols.join(", ");
    let mut stmts = Vec::new();
    for line in lines.take(200) {
        let vals: Vec<String> = line
            .split('\t')
            .take(cols.len())
            .map(|c| {
                let t = c.trim();
                if t.is_empty() || t.eq_ignore_ascii_case("null") {
                    "NULL".to_owned()
                } else if t.parse::<f64>().is_ok() {
                    t.to_owned()
                } else {
                    format!("'{}'", t.replace('\'', "''"))
                }
            })
            .collect();
        stmts.push(format!(
            "INSERT INTO {table_name} ({col_list}) VALUES ({});",
            vals.join(", ")
        ));
    }
    if stmts.is_empty() {
        return Err("No data rows");
    }
    Ok(stmts.join("\n"))
}

// ── 9. Git URL & Repo Switcher ───────────────────────────────────────────────────────────────

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitRepoInfo {
    pub host: String,
    pub slug: String,
    pub https_url: String,
    pub ssh_url: String,
    pub clone_cmd: String,
}

/// Parses GitHub/GitLab/Bitbucket HTTPS or SSH URLs and provides `HTTPS <-> SSH` & `git clone`.
pub fn parse_git_repo_url(raw: &str) -> Option<GitRepoInfo> {
    let s = raw.trim().trim_end_matches('/');
    let (host, path) = if let Some(rest) = s.strip_prefix("git@") {
        rest.split_once(':')?
    } else {
        let rest = s
            .strip_prefix("https://")
            .or_else(|| s.strip_prefix("http://"))?;
        rest.split_once('/')?
    };
    let host_l = host.to_ascii_lowercase();
    if !matches!(
        host_l.as_str(),
        "github.com" | "gitlab.com" | "bitbucket.org"
    ) {
        return None;
    }
    let clean_path = path.trim_end_matches(".git").trim_end_matches('/');
    let mut segs = clean_path.split('/');
    let owner = segs.next()?;
    let repo = segs.next()?;
    if owner.is_empty() || repo.is_empty() {
        return None;
    }
    let slug = format!("{owner}/{repo}");
    let https_url = format!("https://{host_l}/{slug}.git");
    let ssh_url = format!("git@{host_l}:{slug}.git");
    let clone_cmd = format!("git clone {https_url}");
    Some(GitRepoInfo {
        host: host_l,
        slug,
        https_url,
        ssh_url,
        clone_cmd,
    })
}

// ── 10. Stack Trace Path Chips ───────────────────────────────────────────────────────────────

/// Extracts unique `path/file.ext:line[:col]` tokens from error logs / panics.
pub fn extract_stack_paths(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    for raw in text.split_whitespace() {
        let tok = raw.trim_matches(|c: char| {
            matches!(c, '(' | ')' | '[' | ']' | ',' | ';' | '"' | '\'' | '`')
        });
        if let Some((path, line_part)) = tok.split_once(':')
            && path.contains('.')
            && (path.contains('/') || path.contains('\\'))
            && line_part
                .split(':')
                .next()
                .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
            && !path.starts_with("http")
            && !out.iter().any(|x| x == tok)
        {
            out.push(tok.to_owned());
            if out.len() >= 8 {
                break;
            }
        }
    }
    out
}

// ── 11. Smart Date Countdown & Working Days ──────────────────────────────────────────────────

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DateContextInfo {
    pub weekday: &'static str,
    pub relative: String,
    pub working_days: i64,
    pub plus_7d: String,
    pub plus_30d: String,
    pub meta: DateMeta,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DateMeta {
    pub day_of_year: u32,
    pub iso_week_year: i32,
    pub iso_week: u32,
    pub quarter: u32,
    pub days_in_month: u32,
    pub is_leap_year: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DateCalcStep {
    pub label: String,
    pub resulting_date: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DateCalcResult {
    pub start_date: String,
    pub result_date: String,
    pub weekday: &'static str,
    pub total_days: i64,
    pub business_days: i64,
    pub weekend_days: i64,
    pub meta: DateMeta,
    pub steps: Vec<DateCalcStep>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DateDiffResult {
    pub start_date: String,
    pub end_date: String,
    pub years: i32,
    pub months: u32,
    pub days: u32,
    pub total_days: i64,
    pub total_weeks: i64,
    pub rem_days: i64,
    pub total_hours: i64,
    pub total_minutes: i64,
    pub business_days: i64,
    pub weekend_days: i64,
    /// Counts for `[Mon, Tue, Wed, Thu, Fri, Sat, Sun]`.
    pub weekday_counts: [i64; 7],
    pub leap_years_in_range: u32,
    pub milestones: Vec<String>,
}

const WEEKDAY_NAMES: [&str; 7] = [
    "Monday",
    "Tuesday",
    "Wednesday",
    "Thursday",
    "Friday",
    "Saturday",
    "Sunday",
];

pub fn is_leap_year(year: i32) -> bool {
    (year % 4 == 0 && year % 100 != 0) || year % 400 == 0
}

pub fn days_in_month(year: i32, month: u32) -> u32 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            if is_leap_year(year) {
                29
            } else {
                28
            }
        }
        _ => 0,
    }
}

pub fn parse_strict_iso_ymd(raw: &str) -> Option<(i32, u32, u32)> {
    let s = raw.trim();
    let s = s.get(..10).unwrap_or(s);
    if s.len() != 10 || s.as_bytes()[4] != b'-' || s.as_bytes()[7] != b'-' {
        return None;
    }
    let y: i32 = s[..4].parse().ok()?;
    let m: u32 = s[5..7].parse().ok()?;
    let d: u32 = s[8..10].parse().ok()?;
    if !(1..=12).contains(&m) || d == 0 || d > days_in_month(y, m) {
        return None;
    }
    Some((y, m, d))
}

fn weekday_idx(days: i64) -> usize {
    (days + 3).rem_euclid(7) as usize
}

/// Computes DOY, ISO 8601 week/year, quarter, days-in-month, and leap status.
pub fn date_meta(y: i32, m: u32, d: u32) -> Option<DateMeta> {
    let dim = days_in_month(y, m);
    if dim == 0 || d == 0 || d > dim {
        return None;
    }
    let days = crate::context_tools::days_from_civil(i64::from(y), m, d);
    let jan1 = crate::context_tools::days_from_civil(i64::from(y), 1, 1);
    let day_of_year = (days - jan1 + 1) as u32;
    let wd = weekday_idx(days) as i64;
    let thursday = days + (3 - wd);
    let (iso_y64, _, _) = crate::context_tools::civil_from_days(thursday);
    let iso_jan1 = crate::context_tools::days_from_civil(iso_y64, 1, 1);
    let iso_week = ((thursday - iso_jan1) / 7 + 1) as u32;
    let quarter = (m - 1) / 3 + 1;
    Some(DateMeta {
        day_of_year,
        iso_week_year: iso_y64 as i32,
        iso_week,
        quarter,
        days_in_month: dim,
        is_leap_year: is_leap_year(y),
    })
}

/// Computes weekday counts `[Mon..=Sun]` over `(lo, hi]` in O(1) time.
fn weekday_counts_span(lo: i64, hi: i64) -> [i64; 7] {
    let span = (hi - lo).max(0);
    let full_weeks = span / 7;
    let rem = span % 7;
    let mut counts = [full_weeks; 7];
    for k in 1..=rem {
        counts[weekday_idx(lo + k)] += 1;
    }
    counts
}

fn shift_years_clamped(y: i32, m: u32, d: u32, delta_y: i32) -> Option<(i32, u32, u32)> {
    let ny = y.checked_add(delta_y)?;
    if !(-9999..=9999).contains(&ny) {
        return None;
    }
    let nd = d.min(days_in_month(ny, m));
    Some((ny, m, nd))
}

fn shift_months_clamped(y: i32, m: u32, d: u32, delta_m: i32) -> Option<(i32, u32, u32)> {
    let total_m = i64::from(y) * 12 + i64::from(m - 1) + i64::from(delta_m);
    let ny = total_m.div_euclid(12);
    let nm = (total_m.rem_euclid(12) + 1) as u32;
    if !(-9999..=9999).contains(&ny) {
        return None;
    }
    let ny = ny as i32;
    let nd = d.min(days_in_month(ny, nm));
    Some((ny, nm, nd))
}

/// Adds or subtracts signed `(years, months, weeks, days)` strictly in order `Y -> M -> W -> D`
/// with month-end and leap-year clamping (supports mixed signs like `+1m -2d`).
pub fn add_date_deltas(
    start: (i32, u32, u32),
    years: i32,
    months: i32,
    weeks: i32,
    days: i32,
) -> Option<DateCalcResult> {
    let (sy, sm, sd) = start;
    if !(1..=12).contains(&sm) || sd == 0 || sd > days_in_month(sy, sm) {
        return None;
    }
    let mut cur = start;
    let mut steps = Vec::new();
    let fmt_signed = |n: i32, unit: char| {
        if n > 0 {
            format!("+{n}{unit}")
        } else {
            format!("{n}{unit}")
        }
    };

    if years != 0 {
        cur = shift_years_clamped(cur.0, cur.1, cur.2, years)?;
        steps.push(DateCalcStep {
            label: fmt_signed(years, 'y'),
            resulting_date: format!("{:04}-{:02}-{:02}", cur.0, cur.1, cur.2),
        });
    }
    if months != 0 {
        cur = shift_months_clamped(cur.0, cur.1, cur.2, months)?;
        steps.push(DateCalcStep {
            label: fmt_signed(months, 'm'),
            resulting_date: format!("{:04}-{:02}-{:02}", cur.0, cur.1, cur.2),
        });
    }
    let mut cur_days = crate::context_tools::days_from_civil(i64::from(cur.0), cur.1, cur.2);
    if weeks != 0 {
        let dw = i64::from(weeks) * 7;
        cur_days = cur_days.checked_add(dw)?;
        let (wy, wm, wd) = crate::context_tools::civil_from_days(cur_days);
        cur = (wy as i32, wm, wd);
        steps.push(DateCalcStep {
            label: fmt_signed(weeks, 'w'),
            resulting_date: format!("{:04}-{:02}-{:02}", cur.0, cur.1, cur.2),
        });
    }
    if days != 0 {
        let dd = i64::from(days);
        cur_days = cur_days.checked_add(dd)?;
        let (dy, dm, dd_day) = crate::context_tools::civil_from_days(cur_days);
        cur = (dy as i32, dm, dd_day);
        steps.push(DateCalcStep {
            label: fmt_signed(days, 'd'),
            resulting_date: format!("{:04}-{:02}-{:02}", cur.0, cur.1, cur.2),
        });
    }
    let start_days = crate::context_tools::days_from_civil(i64::from(sy), sm, sd);
    let (lo, hi) = if start_days <= cur_days {
        (start_days, cur_days)
    } else {
        (cur_days, start_days)
    };
    let wc = weekday_counts_span(lo, hi);
    let business_days = wc[..5].iter().sum();
    let weekend_days = wc[5..].iter().sum();
    let meta = date_meta(cur.0, cur.1, cur.2)?;
    Some(DateCalcResult {
        start_date: format!("{sy:04}-{sm:02}-{sd:02}"),
        result_date: format!("{:04}-{:02}-{:02}", cur.0, cur.1, cur.2),
        weekday: WEEKDAY_NAMES[weekday_idx(cur_days)],
        total_days: cur_days - start_days,
        business_days,
        weekend_days,
        meta,
        steps,
    })
}

/// Adds or subtracts `(years, months, weeks, days)` strictly in order `Y -> M -> W -> D`
/// with month-end and leap-year clamping.
pub fn add_date_units(
    start: (i32, u32, u32),
    subtract: bool,
    years: i32,
    months: i32,
    weeks: i32,
    days: i32,
) -> Option<DateCalcResult> {
    let sign = if subtract { -1 } else { 1 };
    add_date_deltas(
        start,
        years.checked_mul(sign)?,
        months.checked_mul(sign)?,
        weeks.checked_mul(sign)?,
        days.checked_mul(sign)?,
    )
}

/// Computes order-independent calendar difference, O(1) business/weekday counts,
/// leap years touched, and upcoming milestones between two valid Gregorian dates.
pub fn diff_dates(a: (i32, u32, u32), b: (i32, u32, u32)) -> Option<DateDiffResult> {
    if !(1..=12).contains(&a.1)
        || a.2 == 0
        || a.2 > days_in_month(a.0, a.1)
        || !(1..=12).contains(&b.1)
        || b.2 == 0
        || b.2 > days_in_month(b.0, b.1)
    {
        return None;
    }
    let da = crate::context_tools::days_from_civil(i64::from(a.0), a.1, a.2);
    let db = crate::context_tools::days_from_civil(i64::from(b.0), b.1, b.2);
    let ((early, lo), (late, hi)) = if da <= db {
        ((a, da), (b, db))
    } else {
        ((b, db), (a, da))
    };

    // Exact calendar Y/M/D breakdown advancing from `early` without overshooting `late`.
    let mut years = (late.0 - early.0).max(0);
    let mut anchor = shift_years_clamped(early.0, early.1, early.2, years)?;
    if crate::context_tools::days_from_civil(i64::from(anchor.0), anchor.1, anchor.2) > hi {
        years = years.saturating_sub(1);
        anchor = shift_years_clamped(early.0, early.1, early.2, years)?;
    }
    let mut months = 0u32;
    for _ in 0..12 {
        let next = shift_months_clamped(anchor.0, anchor.1, anchor.2, (months + 1) as i32)?;
        if crate::context_tools::days_from_civil(i64::from(next.0), next.1, next.2) <= hi {
            months += 1;
        } else {
            break;
        }
    }
    let after_ym = shift_months_clamped(anchor.0, anchor.1, anchor.2, months as i32)?;
    let after_ym_days =
        crate::context_tools::days_from_civil(i64::from(after_ym.0), after_ym.1, after_ym.2);
    let days = (hi - after_ym_days).max(0) as u32;

    let total_days = hi - lo;
    let wc = weekday_counts_span(lo, hi);
    let business_days = wc[..5].iter().sum();
    let weekend_days = wc[5..].iter().sum();

    let mut leap_years_in_range = 0u32;
    for yr in early.0..=late.0 {
        if is_leap_year(yr) {
            let feb29 = crate::context_tools::days_from_civil(i64::from(yr), 2, 29);
            if feb29 > lo && feb29 <= hi {
                leap_years_in_range += 1;
            }
        }
    }

    let next_1000 = ((total_days / 1000) + 1) * 1000;
    let ms_1000_date = format_civil(lo + next_1000);
    let next_anniv = shift_years_clamped(early.0, early.1, early.2, years + 1)
        .map(|(y, m, d)| format!("{y:04}-{m:02}-{d:02}"))
        .unwrap_or_default();
    let mut milestones = vec![format!("Day {next_1000}: {ms_1000_date}")];
    if !next_anniv.is_empty() {
        milestones.push(format!("{}y anniversary: {next_anniv}", years + 1));
    }

    Some(DateDiffResult {
        start_date: format!("{:04}-{:02}-{:02}", early.0, early.1, early.2),
        end_date: format!("{:04}-{:02}-{:02}", late.0, late.1, late.2),
        years,
        months,
        days,
        total_days,
        total_weeks: total_days / 7,
        rem_days: total_days % 7,
        total_hours: total_days.saturating_mul(24),
        total_minutes: total_days.saturating_mul(1440),
        business_days,
        weekend_days,
        weekday_counts: wc,
        leap_years_in_range,
        milestones,
    })
}

/// Computes weekday, relative day diff, O(1) working days (Mon–Fri), `+7d`/`+30d`, and DOY/ISO metadata for `YYYY-MM-DD`.
pub fn inspect_iso_date(raw: &str, today_ymd: (i32, u32, u32)) -> Option<DateContextInfo> {
    let (y, m, d) = parse_strict_iso_ymd(raw)?;
    let target_days = crate::context_tools::days_from_civil(i64::from(y), m, d);
    let today_days =
        crate::context_tools::days_from_civil(i64::from(today_ymd.0), today_ymd.1, today_ymd.2);
    let diff = target_days - today_days;
    let weekday = WEEKDAY_NAMES[weekday_idx(target_days)];
    let relative = match diff {
        0 => "Today".to_owned(),
        1 => "Tomorrow".to_owned(),
        -1 => "Yesterday".to_owned(),
        n if n > 0 => format!("in {n} days"),
        n => format!("{} days ago", -n),
    };
    let working_days = count_working_days(today_days, target_days);
    let plus_7d = format_civil(target_days + 7);
    let plus_30d = format_civil(target_days + 30);
    let meta = date_meta(y, m, d)?;
    Some(DateContextInfo {
        weekday,
        relative,
        working_days,
        plus_7d,
        plus_30d,
        meta,
    })
}

fn count_working_days(a: i64, b: i64) -> i64 {
    let (lo, hi) = if a <= b { (a, b) } else { (b, a) };
    let wd: i64 = weekday_counts_span(lo, hi)[..5].iter().sum();
    if a <= b { wd } else { -wd }
}

fn format_civil(z: i64) -> String {
    let (y, m, d) = crate::context_tools::civil_from_days(z);
    format!("{y:04}-{m:02}-{d:02}")
}

// ── 12. YouTube & Media Link Tools ───────────────────────────────────────────────────────────

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct YouTubeInfo {
    pub video_id: String,
    pub standard_url: String,
    pub thumbnail_url: String,
}

/// Parses YouTube `watch?v=`, `youtu.be/`, and `shorts/` URLs with zero network requests.
pub fn parse_youtube_url(raw: &str) -> Option<YouTubeInfo> {
    let s = raw.trim();
    let id = if let Some(rest) = s
        .split_once("youtu.be/")
        .map(|(_, r)| r)
        .or_else(|| s.split_once("youtube.com/shorts/").map(|(_, r)| r))
        .or_else(|| s.split_once("youtube.com/embed/").map(|(_, r)| r))
    {
        rest.split(['?', '&', '/', '#']).next()?
    } else if s.contains("youtube.com/watch") {
        let (_, q) = s.split_once('?')?;
        q.split('&').find_map(|p| p.strip_prefix("v="))?
    } else {
        return None;
    };
    if id.len() != 11
        || !id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
    {
        return None;
    }
    Some(YouTubeInfo {
        video_id: id.to_owned(),
        standard_url: format!("https://www.youtube.com/watch?v={id}"),
        thumbnail_url: format!("https://img.youtube.com/vi/{id}/maxresdefault.jpg"),
    })
}

// ── 13. Google Maps Link -> Coordinates ──────────────────────────────────────────────────────

/// Extracts `@lat,lng` or `?q=lat,lng` coordinates from a Google Maps URL.
pub fn extract_gmaps_coords(raw: &str) -> Option<(f64, f64, String)> {
    let s = raw.trim();
    if !(s.contains("google.com/maps") || s.contains("maps.google.")) {
        return None;
    }
    let coord_part = if let Some((_, r)) = s.split_once("/@") {
        r
    } else if let Some((_, r)) = s.split_once("?q=") {
        r
    } else {
        return None;
    };
    let mut nums = coord_part.split([',', '/', '&', '?']);
    let lat: f64 = nums.next()?.parse().ok()?;
    let lng: f64 = nums.next()?.parse().ok()?;
    if !(-90.0..=90.0).contains(&lat) || !(-180.0..=180.0).contains(&lng) {
        return None;
    }
    Some((lat, lng, format!("{lat:.6}, {lng:.6}")))
}

// ── 14. Readable Number Chunking (Rekening / Resi / Kode Panjang) ────────────────────────────

/// Detects 10–20 digit account/tracking numbers (optionally spaced/dashed).
pub fn chunk_long_digits(raw: &str) -> Option<(String, String)> {
    let s = raw.trim();
    if s.is_empty()
        || !s
            .bytes()
            .all(|b| b.is_ascii_digit() || matches!(b, b' ' | b'-'))
    {
        return None;
    }
    let digits: String = s.chars().filter(char::is_ascii_digit).collect();
    if !(10..=20).contains(&digits.len()) || digits.starts_with("08") {
        return None;
    }
    let chunked = digits
        .as_bytes()
        .chunks(4)
        .map(|c| std::str::from_utf8(c).unwrap_or(""))
        .collect::<Vec<_>>()
        .join(" ");
    Some((chunked, digits))
}

// ── 15. Ad-Hoc Placeholder Detector & Filler ─────────────────────────────────────────────────

/// Extracts unique ad-hoc placeholders (`{{nama}}`, `[NAMA]`, `<HOST>`) from text without saving a Template.
pub fn detect_adhoc_placeholders(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let pairs = [("{{", "}}"), ("[", "]"), ("<", ">")];
    for (open, close) in pairs {
        let mut rest = text;
        while let Some(pos) = rest.find(open) {
            let after = &rest[pos + open.len()..];
            let Some(end) = after.find(close) else { break };
            let inner = after[..end].trim();
            let valid = !inner.is_empty()
                && inner.len() <= 24
                && !inner.contains('\n')
                && inner
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b' '))
                // For `[X]` / `<X>` require uppercase-ish placeholder tokens so markdown/HTML tags don't trigger.
                && (open == "{{"
                    || (inner.len() >= 2
                        && inner
                            .bytes()
                            .filter(|b| b.is_ascii_alphabetic())
                            .all(|b| b.is_ascii_uppercase())
                        && inner.bytes().any(|b| b.is_ascii_alphabetic())));
            if valid {
                let token = format!("{open}{inner}{close}");
                if !out.iter().any(|x| x == &token) {
                    out.push(token);
                    if out.len() >= 8 {
                        return out;
                    }
                }
            }
            rest = &after[end + close.len()..];
        }
    }
    out
}

// ── 16. Space Remover & Numeric List Sorter ──────────────────────────────────────────────────

/// Removes all spaces and tabs from each line while preserving newlines.
pub fn remove_all_spaces(text: &str) -> String {
    text.lines()
        .map(|l| {
            l.chars()
                .filter(|c| !matches!(c, ' ' | '\t' | '\u{00A0}'))
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Collapses consecutive spaces/tabs on each line into a single space and trims ends.
pub fn collapse_spaces(text: &str) -> String {
    text.lines()
        .map(|l| l.split_whitespace().collect::<Vec<_>>().join(" "))
        .collect::<Vec<_>>()
        .join("\n")
}

/// Returns `true` when `text` has `>= 2` non-empty lines/items that all parse as numbers.
pub fn looks_like_number_list(text: &str) -> bool {
    let tokens = split_number_list_tokens(text);
    tokens.len() >= 2
        && tokens
            .iter()
            .all(|t| crate::unit_engine::parse_locale_number(t).is_some())
}

/// Sorts a newline- or comma-separated list of numbers numerically (`2 < 10`, supports negatives/decimals).
pub fn sort_numbers(text: &str, ascending: bool) -> Result<String, &'static str> {
    let tokens = split_number_list_tokens(text);
    if tokens.len() < 2 {
        return Err("Need at least 2 numbers to sort");
    }
    let mut pairs: Vec<(f64, &str)> = Vec::with_capacity(tokens.len());
    for tok in tokens {
        let v = crate::unit_engine::parse_locale_number(tok).ok_or("Not all items are numbers")?;
        pairs.push((v, tok));
    }
    pairs.sort_by(|a, b| {
        let ord = a.0.total_cmp(&b.0);
        if ascending { ord } else { ord.reverse() }
    });
    let sep = if text.contains('\n') { "\n" } else { ", " };
    Ok(pairs
        .into_iter()
        .map(|(_, s)| s)
        .collect::<Vec<_>>()
        .join(sep))
}

fn split_number_list_tokens(text: &str) -> Vec<&str> {
    if text.contains('\n') {
        text.lines()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .collect()
    } else {
        text.split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn markdown_noise_and_email_tools_work() {
        let md = "### Title\n- **Bold** ~~old~~ [Docs](https://x.dev)";
        assert!(looks_like_markdown_rich(md));
        let wa = markdown_to_whatsapp(md);
        assert!(wa.contains("*Title*"));
        assert!(wa.contains("*Bold*"));
        assert!(wa.contains("~old~"));
        assert!(wa.contains("Docs (https://x.dev)"));
        let plain = strip_markdown_plain(md);
        assert!(!plain.contains("**") && plain.contains("Bold"));

        let dirty = "\x1b[31mError\x1b[0m\n1 | “hello” — ‘world’\n2 | ok";
        assert!(has_ansi_codes(dirty));
        let clean_ansi = strip_ansi_codes(dirty);
        assert!(!clean_ansi.contains("\x1b["));
        assert!(has_line_numbers_or_diff(&clean_ansi));
        let no_nums = strip_line_numbers_and_diff(&clean_ansi);
        assert!(no_nums.contains("“hello”"));
        assert_eq!(normalize_curly_quotes("“hi” ‘yo’ —"), "\"hi\" 'yo' -");

        let emails =
            extract_emails_with_delimiter("\"Budi\" <budi@a.com>; ani@b.com", "; ").unwrap();
        assert_eq!(emails, "budi@a.com; ani@b.com");
    }

    #[test]
    fn pii_anonymizer_redacts_emails_phones_ips_jwt_and_keys() {
        let raw = "user a@b.com phone 081234567890 ip 10.0.0.5 key sk-1234567890abcdef1234";
        let (out, n) = anonymize_pii_and_secrets(raw);
        assert_eq!(n, 4);
        assert!(out.contains("[EMAIL_1]"));
        assert!(out.contains("[PHONE_1]"));
        assert!(out.contains("[IP_1]"));
        assert!(out.contains("[REDACTED_KEY]"));
        assert!(!out.contains("a@b.com"));
        assert!(!out.contains("sk-123456"));
    }

    #[test]
    fn dev_generators_dsn_sql_git_and_stack_paths_work() {
        let json = r#"{"userId": 1, "name": "Budi", "active": true}"#;
        assert!(
            json_to_typed_code(json, JsonCodeTarget::TypeScript)
                .unwrap()
                .contains("userId: number;")
        );
        assert!(
            json_to_typed_code(json, JsonCodeTarget::RustSerde)
                .unwrap()
                .contains("pub user_id: i64,")
        );
        assert!(
            json_to_typed_code(json, JsonCodeTarget::GoStruct)
                .unwrap()
                .contains("UserId int64")
        );
        assert!(
            json_to_typed_code(json, JsonCodeTarget::PythonDataclass)
                .unwrap()
                .contains("user_id: int")
        );
        assert!(
            json_to_typed_code(json, JsonCodeTarget::JsonSchema)
                .unwrap()
                .contains("\"integer\"")
        );

        let dsn =
            parse_dsn("postgres://admin:secret@db.internal:5432/prod?sslmode=require").unwrap();
        assert_eq!(dsn.host, "db.internal");
        assert_eq!(dsn.port, "5432");
        assert!(!dsn.sanitized.contains("secret"));

        let sql = format_sql_readable("SELECT id, name FROM users WHERE active = 1 LIMIT 10");
        assert!(sql.contains("\nFROM users\nWHERE active = 1\nLIMIT 10"));
        let ins = tsv_to_sql_insert("name\tage\nBudi\t30", "users").unwrap();
        assert_eq!(ins, "INSERT INTO users (name, age) VALUES ('Budi', 30);");

        let repo = parse_git_repo_url("https://github.com/clipvaz/app").unwrap();
        assert_eq!(repo.ssh_url, "git@github.com:clipvaz/app.git");
        assert_eq!(repo.slug, "clipvaz/app");

        let st = extract_stack_paths("panic at src/main.rs:142 and app/ui.ts:88:12");
        assert_eq!(st, vec!["src/main.rs:142", "app/ui.ts:88:12"]);
    }

    #[test]
    fn date_youtube_gmaps_chunking_and_placeholders_work() {
        let d = inspect_iso_date("2027-01-15", (2026, 12, 27)).unwrap();
        assert_eq!(d.weekday, "Friday");
        assert_eq!(d.relative, "in 19 days");
        assert_eq!(d.plus_7d, "2027-01-22");

        let yt = parse_youtube_url("https://youtube.com/shorts/dQw4w9WgXcQ?t=12").unwrap();
        assert_eq!(
            yt.standard_url,
            "https://www.youtube.com/watch?v=dQw4w9WgXcQ"
        );
        assert!(yt.thumbnail_url.ends_with("/dQw4w9WgXcQ/maxresdefault.jpg"));

        let (_, _, coords) =
            extract_gmaps_coords("https://www.google.com/maps/@-6.2088,106.8456,15z").unwrap();
        assert_eq!(coords, "-6.208800, 106.845600");

        let (chunked, stripped) = chunk_long_digits("123456789012").unwrap();
        assert_eq!(chunked, "1234 5678 9012");
        assert_eq!(stripped, "123456789012");
        assert!(chunk_long_digits("081234567890").is_none());

        let ph = detect_adhoc_placeholders("Halo {{nama}}, server <HOST> kode [OTP]");
        assert_eq!(ph, vec!["{{nama}}", "[OTP]", "<HOST>"]);

        assert_eq!(remove_all_spaces("a b  c\td e"), "abcde");
        assert_eq!(collapse_spaces("  hello   world\t!  "), "hello world !");
        assert!(looks_like_number_list("10\n2\n-5\n3.5"));
        assert_eq!(
            sort_numbers("10\n2\n-5\n3.5", true).unwrap(),
            "-5\n2\n3.5\n10"
        );
        assert_eq!(sort_numbers("10, 2, 100", false).unwrap(), "100, 10, 2");
    }

    #[test]
    fn date_engine_clamping_meta_and_o1_diff_work() {
        assert!(parse_strict_iso_ymd("2025-02-30").is_none());
        assert!(parse_strict_iso_ymd("2025-13-01").is_none());

        let m_leap = date_meta(2024, 12, 31).unwrap();
        assert_eq!(m_leap.day_of_year, 366);
        assert!(m_leap.is_leap_year);
        assert_eq!(m_leap.quarter, 4);
        assert_eq!(m_leap.days_in_month, 31);
        assert_eq!((m_leap.iso_week_year, m_leap.iso_week), (2025, 1));

        assert_eq!(
            add_date_units((2025, 1, 31), false, 0, 1, 0, 0)
                .unwrap()
                .result_date,
            "2025-02-28"
        );
        assert_eq!(
            add_date_units((2024, 1, 31), false, 0, 1, 0, 0)
                .unwrap()
                .result_date,
            "2024-02-29"
        );
        assert_eq!(
            add_date_units((2024, 2, 29), false, 1, 0, 0, 0)
                .unwrap()
                .result_date,
            "2025-02-28"
        );
        let chained = add_date_units((2024, 1, 31), false, 1, 1, 1, 2).unwrap();
        assert_eq!(chained.steps.len(), 4);
        assert_eq!(chained.steps[0].label, "+1y");
        assert_eq!(chained.steps[1].label, "+1m");
        assert_eq!(chained.steps[2].label, "+1w");
        assert_eq!(chained.steps[3].label, "+2d");

        // Order-independent diff.
        let fwd = diff_dates((2024, 2, 1), (2026, 5, 10)).unwrap();
        let rev = diff_dates((2026, 5, 10), (2024, 2, 1)).unwrap();
        assert_eq!(fwd, rev);
        assert_eq!((fwd.years, fwd.months, fwd.days), (2, 3, 9));
        assert_eq!(fwd.business_days + fwd.weekend_days, fwd.total_days);
        assert_eq!(fwd.weekday_counts.iter().sum::<i64>(), fwd.total_days);
        assert_eq!(fwd.leap_years_in_range, 1);

        // 50-year O(1) span without 3660-day cap truncation.
        let span50 = diff_dates((2000, 1, 1), (2050, 1, 1)).unwrap();
        assert_eq!(span50.years, 50);
        assert_eq!(
            span50.business_days + span50.weekend_days,
            span50.total_days
        );
        assert!(span50.total_days > 18_260);
    }
}
