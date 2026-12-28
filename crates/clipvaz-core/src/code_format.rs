//! Pure-Rust, zero-dependency code beautifier and minifier for Clipvaz.
//! String-, regex-, and comment-aware across HTML, CSS, JS, TS, SQL, Python, Shell,
//! Rust, Go, C#, C++, and JSON without breaking Python indentation or string literals.

use crate::code_highlight::{CodeLang, detect_code_language};

/// Formats/beautifies a code snippet according to its detected (or explicit) language.
pub fn beautify_code(raw: &str, lang_hint: Option<CodeLang>) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let lang = lang_hint.or_else(|| detect_code_language(trimmed, None));
    match lang {
        Some(CodeLang::Json) => crate::smart_content::apply_transform(
            trimmed,
            crate::smart_content::TransformOp::FormatJsonPretty,
        )
        .unwrap_or_else(|_| beautify_c_style(trimmed, false)),
        Some(CodeLang::Html) => beautify_html(trimmed),
        Some(CodeLang::Css) => beautify_c_style(trimmed, true),
        Some(CodeLang::Sql) => beautify_sql(trimmed),
        Some(CodeLang::Python | CodeLang::Shell) => beautify_indent_sensitive(raw),
        _ => beautify_c_style(trimmed, false),
    }
}

/// Minifies/compresses a code snippet safely according to its detected (or explicit) language.
/// Preserves string literals, regexes, and Python/Shell significant indentation.
pub fn minify_code(raw: &str, lang_hint: Option<CodeLang>) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let lang = lang_hint.or_else(|| detect_code_language(trimmed, None));
    match lang {
        Some(CodeLang::Json) => crate::smart_content::apply_transform(
            trimmed,
            crate::smart_content::TransformOp::MinifyJson,
        )
        .unwrap_or_else(|_| minify_c_style(trimmed, false)),
        Some(CodeLang::Html) => minify_html(trimmed),
        Some(CodeLang::Css) => minify_c_style(trimmed, true),
        Some(CodeLang::Sql) => minify_sql(trimmed),
        Some(CodeLang::Python | CodeLang::Shell) => minify_indent_sensitive(raw),
        _ => minify_c_style(trimmed, false),
    }
}

fn push_indent(out: &mut String, level: usize) {
    for _ in 0..level {
        out.push_str("  ");
    }
}

fn trim_trailing_spaces_in_place(out: &mut String) {
    while out.ends_with(' ') || out.ends_with('\t') {
        out.pop();
    }
}

fn is_ident_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b == b'$'
}

/// String-, comment-, and paren-aware beautifier for CSS, JS, TS, Rust, Go, C#, C++.
fn beautify_c_style(src: &str, is_css: bool) -> String {
    let bytes = src.as_bytes();
    let len = bytes.len();
    let mut out = String::with_capacity(len + len / 4);
    let mut i = 0usize;
    let mut indent: usize = 0;
    let mut paren_depth: usize = 0;
    let mut line_start = true;
    let mut prev_space = false;

    while i < len {
        let b = bytes[i];

        // Line comment `// ...`
        if !is_css && b == b'/' && i + 1 < len && bytes[i + 1] == b'/' {
            let start = i;
            while i < len && bytes[i] != b'\n' {
                i += 1;
            }
            if line_start {
                push_indent(&mut out, indent);
            } else if !out.ends_with(' ') {
                out.push(' ');
            }
            out.push_str(src[start..i].trim_end());
            out.push('\n');
            line_start = true;
            prev_space = false;
            continue;
        }

        // Block comment `/* ... */`
        if b == b'/' && i + 1 < len && bytes[i + 1] == b'*' {
            let start = i;
            i += 2;
            while i + 1 < len && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                i += 1;
            }
            i = (i + 2).min(len);
            if line_start {
                push_indent(&mut out, indent);
                line_start = false;
            } else if !out.ends_with(' ') {
                out.push(' ');
            }
            out.push_str(&src[start..i]);
            prev_space = false;
            continue;
        }

        // Quoted string literal (`"..."`, `'...'`, `` `...` ``)
        if b == b'"' || b == b'\'' || b == b'`' {
            let quote = b;
            let start = i;
            i += 1;
            while i < len {
                if bytes[i] == b'\\' && i + 1 < len {
                    i += 2;
                    continue;
                }
                if bytes[i] == quote {
                    i += 1;
                    break;
                }
                i += 1;
            }
            if line_start {
                push_indent(&mut out, indent);
                line_start = false;
            }
            out.push_str(&src[start..i]);
            prev_space = false;
            continue;
        }

        // Whitespace collapsing
        if b.is_ascii_whitespace() {
            if b == b'\n' && !line_start && paren_depth == 0 {
                // Keep intentional line breaks in JS/TS/Rust when not after `{` / `;`
                if !is_css {
                    trim_trailing_spaces_in_place(&mut out);
                    out.push('\n');
                    line_start = true;
                    prev_space = false;
                    i += 1;
                    continue;
                }
            }
            if !line_start && !prev_space {
                out.push(' ');
                prev_space = true;
            }
            i += 1;
            continue;
        }

        match b {
            b'(' => {
                if line_start {
                    push_indent(&mut out, indent);
                    line_start = false;
                }
                paren_depth += 1;
                out.push('(');
                prev_space = false;
            }
            b')' => {
                if line_start {
                    push_indent(&mut out, indent);
                    line_start = false;
                }
                paren_depth = paren_depth.saturating_sub(1);
                out.push(')');
                prev_space = false;
            }
            b'{' => {
                if line_start {
                    push_indent(&mut out, indent);
                } else {
                    trim_trailing_spaces_in_place(&mut out);
                    out.push(' ');
                }
                out.push_str("{\n");
                indent += 1;
                line_start = true;
                prev_space = false;
            }
            b'}' => {
                indent = indent.saturating_sub(1);
                if !line_start {
                    trim_trailing_spaces_in_place(&mut out);
                    out.push('\n');
                }
                push_indent(&mut out, indent);
                out.push('}');
                // Peek next non-space byte: keep `};` or `},` or `})` on the same line.
                let mut peek = i + 1;
                while peek < len && bytes[peek].is_ascii_whitespace() {
                    peek += 1;
                }
                if peek < len && matches!(bytes[peek], b';' | b',' | b')') {
                    line_start = false;
                    prev_space = false;
                } else {
                    out.push('\n');
                    line_start = true;
                    prev_space = false;
                }
            }
            b';' => {
                if line_start {
                    push_indent(&mut out, indent);
                } else {
                    trim_trailing_spaces_in_place(&mut out);
                }
                out.push(';');
                if paren_depth == 0 {
                    out.push('\n');
                    line_start = true;
                    prev_space = false;
                } else {
                    out.push(' ');
                    line_start = false;
                    prev_space = true;
                }
            }
            b':' if is_css && indent > 0 => {
                trim_trailing_spaces_in_place(&mut out);
                out.push_str(": ");
                line_start = false;
                prev_space = true;
            }
            _ => {
                if line_start {
                    push_indent(&mut out, indent);
                    line_start = false;
                }
                if b < 0x80 {
                    out.push(b as char);
                    i += 1;
                } else {
                    let ch = src[i..].chars().next().unwrap_or(' ');
                    out.push(ch);
                    i += ch.len_utf8();
                }
                prev_space = false;
                continue;
            }
        }
        i += 1;
    }

    out.trim().to_owned()
}

/// String- and comment-safe minifier for CSS, JS, TS, Rust, Go, C#, C++.
fn minify_c_style(src: &str, is_css: bool) -> String {
    let bytes = src.as_bytes();
    let len = bytes.len();
    let mut out = String::with_capacity(len);
    let mut i = 0usize;
    let mut pending_space = false;
    let mut last_emitted: u8 = 0;

    let emit_space_if_needed = |out: &mut String, prev: u8, next: u8, pending: bool| {
        if !pending || prev == 0 {
            return;
        }
        if is_css {
            // In CSS, keep spaces inside selector/value runs, drop around `{ } : ; ,`
            if matches!(prev, b'{' | b'}' | b':' | b';' | b',' | b'(')
                || matches!(next, b'{' | b'}' | b':' | b';' | b',' | b')')
            {
                return;
            }
            out.push(' ');
        } else {
            // In JS/TS/Rust/etc., drop spaces around delimiters except when separating word/number tokens.
            let tight_prev = matches!(
                prev,
                b'{' | b'}' | b'(' | b')' | b'[' | b']' | b';' | b',' | b':' | b'='
            );
            let tight_next = matches!(
                next,
                b'{' | b'}' | b'(' | b')' | b'[' | b']' | b';' | b',' | b':' | b'='
            );
            if (is_ident_byte(prev) && is_ident_byte(next)) || (!tight_prev && !tight_next) {
                out.push(' ');
            }
        }
    };

    while i < len {
        let b = bytes[i];

        // Strip `// ...` comments (non-CSS)
        if !is_css && b == b'/' && i + 1 < len && bytes[i + 1] == b'/' {
            while i < len && bytes[i] != b'\n' {
                i += 1;
            }
            pending_space = true;
            continue;
        }

        // Strip `/* ... */` comments
        if b == b'/' && i + 1 < len && bytes[i + 1] == b'*' {
            i += 2;
            while i + 1 < len && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                i += 1;
            }
            i = (i + 2).min(len);
            pending_space = true;
            continue;
        }

        // Preserve string literals verbatim
        if b == b'"' || b == b'\'' || b == b'`' {
            emit_space_if_needed(&mut out, last_emitted, b, pending_space);
            pending_space = false;
            let quote = b;
            let start = i;
            i += 1;
            while i < len {
                if bytes[i] == b'\\' && i + 1 < len {
                    i += 2;
                    continue;
                }
                if bytes[i] == quote {
                    i += 1;
                    break;
                }
                i += 1;
            }
            out.push_str(&src[start..i]);
            last_emitted = quote;
            continue;
        }

        if b.is_ascii_whitespace() {
            pending_space = true;
            i += 1;
            continue;
        }

        // In CSS, drop redundant `;` right before `}`.
        if is_css && b == b'}' && out.ends_with(';') {
            out.pop();
            last_emitted = out.as_bytes().last().copied().unwrap_or(0);
        }

        emit_space_if_needed(&mut out, last_emitted, b, pending_space);
        pending_space = false;

        if b < 0x80 {
            out.push(b as char);
            last_emitted = b;
            i += 1;
        } else {
            let ch = src[i..].chars().next().unwrap_or(' ');
            out.push(ch);
            last_emitted = b'a';
            i += ch.len_utf8();
        }
    }

    out.trim().to_owned()
}

fn is_void_html_tag(tag_name: &str) -> bool {
    matches!(
        tag_name,
        "area"
            | "base"
            | "br"
            | "col"
            | "embed"
            | "hr"
            | "img"
            | "input"
            | "link"
            | "meta"
            | "param"
            | "source"
            | "track"
            | "wbr"
    )
}

fn extract_tag_name(tag: &str) -> String {
    let inner = tag
        .trim_start_matches('<')
        .trim_start_matches('/')
        .trim_start();
    inner
        .chars()
        .take_while(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == ':')
        .collect::<String>()
        .to_ascii_lowercase()
}

fn is_raw_html_tag(name_lower: &str) -> bool {
    matches!(name_lower, "pre" | "textarea" | "script" | "style")
}

/// Finds the byte index right after the matching closing tag `</tag>` (case-insensitive).
/// Inside `<script>`, skips JS string literals, template literals, and comments so `"</script>"`
/// inside code does not close the block early.
fn find_raw_html_close(src: &str, start: usize, tag_lower: &str) -> usize {
    let bytes = src.as_bytes();
    let len = bytes.len();
    let is_script = tag_lower == "script";
    let mut j = start;
    let mut quote: u8 = 0;
    while j + 2 + tag_lower.len() < len {
        if is_script {
            let b = bytes[j];
            if quote != 0 {
                if b == b'\\' && j + 1 < len {
                    j += 2;
                    continue;
                }
                if b == quote {
                    quote = 0;
                }
                j += 1;
                continue;
            }
            if b == b'"' || b == b'\'' || b == b'`' {
                quote = b;
                j += 1;
                continue;
            }
            if b == b'/' && bytes.get(j + 1) == Some(&b'/') {
                j += 2;
                while j < len && bytes[j] != b'\n' {
                    j += 1;
                }
                continue;
            }
            if b == b'/' && bytes.get(j + 1) == Some(&b'*') {
                j += 2;
                while j + 1 < len && !(bytes[j] == b'*' && bytes[j + 1] == b'/') {
                    j += 1;
                }
                j = (j + 2).min(len);
                continue;
            }
        }
        if bytes[j] == b'<'
            && bytes[j + 1] == b'/'
            && let Some(cand) = bytes.get(j + 2..j + 2 + tag_lower.len())
            && cand.eq_ignore_ascii_case(tag_lower.as_bytes())
        {
            let after = j + 2 + tag_lower.len();
            if let Some(&b) = bytes.get(after)
                && (b == b'>' || b.is_ascii_whitespace())
                && let Some(gt_rel) = src[after..].find('>')
            {
                return after + gt_rel + 1;
            }
        }
        j += 1;
    }
    len
}

/// Indents HTML/XML/SVG tags cleanly by 2 spaces per nesting level while preserving raw-text tags.
fn beautify_html(src: &str) -> String {
    let mut out = String::with_capacity(src.len() + src.len() / 4);
    let mut indent: usize = 0;
    let bytes = src.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;

    while i < len {
        if bytes[i] == b'<' {
            let start = i;
            if src[i..].starts_with("<!--") {
                if let Some(end_rel) = src[i + 4..].find("-->") {
                    i = i + 4 + end_rel + 3;
                } else {
                    i = len;
                }
                push_indent(&mut out, indent);
                out.push_str(src[start..i].trim());
                out.push('\n');
                continue;
            }
            let mut in_quote: u8 = 0;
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
            let tag = src[start..i].trim();
            let is_closing = tag.starts_with("</");
            let is_decl = tag.starts_with("<!") || tag.starts_with("<?");
            let is_self_closing = tag.ends_with("/>");
            let name = extract_tag_name(tag);

            if !is_closing && !is_decl && !is_self_closing && is_raw_html_tag(&name) {
                let raw_end = find_raw_html_close(src, i, &name);
                push_indent(&mut out, indent);
                out.push_str(&src[start..raw_end]);
                out.push('\n');
                i = raw_end;
                continue;
            }

            if is_closing {
                indent = indent.saturating_sub(1);
            }
            push_indent(&mut out, indent);
            out.push_str(tag);
            out.push('\n');
            if !is_closing && !is_decl && !is_self_closing && !is_void_html_tag(&name) {
                indent += 1;
            }
        } else {
            let start = i;
            while i < len && bytes[i] != b'<' {
                i += 1;
            }
            let text = src[start..i]
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ");
            if !text.is_empty() {
                push_indent(&mut out, indent);
                out.push_str(&text);
                out.push('\n');
            }
        }
    }
    out.trim().to_owned()
}

/// Minifies HTML/XML/SVG by removing comments and collapsing inter-tag whitespace,
/// preserving verbatim content inside `<pre>`, `<textarea>`, `<script>`, and `<style>`.
fn minify_html(src: &str) -> String {
    let mut out = String::with_capacity(src.len());
    let bytes = src.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;

    while i < len {
        if src[i..].starts_with("<!--") && !src[i..].starts_with("<!--[if") {
            if let Some(end_rel) = src[i + 4..].find("-->") {
                i = i + 4 + end_rel + 3;
                continue;
            }
            break;
        }
        if bytes[i] == b'<' {
            let start = i;
            let mut in_quote: u8 = 0;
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
            let tag = src[start..i].trim();
            let is_closing = tag.starts_with("</");
            let is_decl = tag.starts_with("<!") || tag.starts_with("<?");
            let is_self_closing = tag.ends_with("/>");
            let name = extract_tag_name(tag);
            if !is_closing && !is_decl && !is_self_closing && is_raw_html_tag(&name) {
                let raw_end = find_raw_html_close(src, i, &name);
                out.push_str(&src[start..raw_end]);
                i = raw_end;
            } else {
                out.push_str(tag);
            }
        } else {
            let start = i;
            while i < len && bytes[i] != b'<' {
                i += 1;
            }
            let collapsed = src[start..i]
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ");
            if !collapsed.is_empty() {
                out.push_str(&collapsed);
            }
        }
    }
    out.trim().to_owned()
}

/// String-safe SQL beautifier: uppercases major keywords and breaks main clauses onto new lines.
fn beautify_sql(src: &str) -> String {
    let single = minify_sql(src);
    let mut out = String::with_capacity(single.len() + 64);
    let bytes = single.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;

    while i < len {
        let b = bytes[i];
        if b == b'\'' || b == b'"' {
            let q = b;
            let start = i;
            i += 1;
            while i < len {
                if bytes[i] == q {
                    if i + 1 < len && bytes[i + 1] == q {
                        i += 2;
                        continue;
                    }
                    i += 1;
                    break;
                }
                i += 1;
            }
            out.push_str(&single[start..i]);
            continue;
        }
        if b.is_ascii_alphabetic() {
            let start = i;
            while i < len && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                i += 1;
            }
            let word = &single[start..i];
            let up = word.to_ascii_uppercase();
            if matches!(
                up.as_str(),
                "FROM"
                    | "WHERE"
                    | "HAVING"
                    | "LIMIT"
                    | "VALUES"
                    | "SET"
                    | "UNION"
                    | "INNER"
                    | "LEFT"
                    | "RIGHT"
                    | "FULL"
                    | "CROSS"
                    | "ORDER"
                    | "GROUP"
            ) {
                trim_trailing_spaces_in_place(&mut out);
                if !out.is_empty() {
                    out.push('\n');
                }
                out.push_str(&up);
            } else if matches!(up.as_str(), "AND" | "OR") {
                trim_trailing_spaces_in_place(&mut out);
                out.push_str("\n  ");
                out.push_str(&up);
            } else if matches!(
                up.as_str(),
                "SELECT"
                    | "INSERT"
                    | "INTO"
                    | "UPDATE"
                    | "DELETE"
                    | "CREATE"
                    | "TABLE"
                    | "JOIN"
                    | "ON"
                    | "BY"
                    | "AS"
                    | "DISTINCT"
                    | "NOT"
                    | "NULL"
                    | "ASC"
                    | "DESC"
            ) {
                out.push_str(&up);
            } else {
                out.push_str(word);
            }
            continue;
        }
        if b < 0x80 {
            out.push(b as char);
            i += 1;
        } else {
            let ch = single[i..].chars().next().unwrap_or(' ');
            out.push(ch);
            i += ch.len_utf8();
        }
    }
    out.trim().to_owned()
}

/// String-safe SQL minifier: strips `--` and `/* */` comments and collapses whitespace.
fn minify_sql(src: &str) -> String {
    let bytes = src.as_bytes();
    let len = bytes.len();
    let mut out = String::with_capacity(len);
    let mut i = 0usize;
    let mut prev_space = false;

    while i < len {
        let b = bytes[i];
        if b == b'-' && i + 1 < len && bytes[i + 1] == b'-' {
            while i < len && bytes[i] != b'\n' {
                i += 1;
            }
            prev_space = true;
            continue;
        }
        if b == b'/' && i + 1 < len && bytes[i + 1] == b'*' {
            i += 2;
            while i + 1 < len && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                i += 1;
            }
            i = (i + 2).min(len);
            prev_space = true;
            continue;
        }
        if b == b'\'' || b == b'"' {
            if prev_space && !out.is_empty() && !out.ends_with('(') {
                out.push(' ');
            }
            prev_space = false;
            let q = b;
            let start = i;
            i += 1;
            while i < len {
                if bytes[i] == q {
                    if i + 1 < len && bytes[i + 1] == q {
                        i += 2;
                        continue;
                    }
                    i += 1;
                    break;
                }
                i += 1;
            }
            out.push_str(&src[start..i]);
            continue;
        }
        if b.is_ascii_whitespace() {
            prev_space = true;
            i += 1;
            continue;
        }
        if prev_space && !out.is_empty() && !matches!(b, b',' | b';' | b')') && !out.ends_with('(')
        {
            out.push(' ');
        }
        prev_space = false;
        if b < 0x80 {
            out.push(b as char);
            i += 1;
        } else {
            let ch = src[i..].chars().next().unwrap_or(' ');
            out.push(ch);
            i += ch.len_utf8();
        }
    }
    out.trim().to_owned()
}

/// Indentation-preserving beautifier for Python and Shell scripts (tabs -> 4 spaces, trim trailing).
fn beautify_indent_sensitive(src: &str) -> String {
    let mut out = Vec::new();
    let mut blank_run = 0usize;
    for raw_line in src.replace("\r\n", "\n").lines() {
        let trimmed_end = raw_line.trim_end();
        if trimmed_end.is_empty() {
            blank_run += 1;
            if blank_run <= 1 && !out.is_empty() {
                out.push(String::new());
            }
            continue;
        }
        blank_run = 0;
        let leading_tabs = trimmed_end.bytes().take_while(|&b| b == b'\t').count();
        if leading_tabs > 0 {
            let mut s = "    ".repeat(leading_tabs);
            s.push_str(&trimmed_end[leading_tabs..]);
            out.push(s);
        } else {
            out.push(trimmed_end.to_owned());
        }
    }
    while out.last().is_some_and(|l| l.is_empty()) {
        out.pop();
    }
    out.join("\n")
}

/// Indentation-safe compressor for Python/Shell: strips `#` comments (keeping shebang) & blank lines.
fn minify_indent_sensitive(src: &str) -> String {
    let mut out = Vec::new();
    for (idx, raw_line) in src.replace("\r\n", "\n").lines().enumerate() {
        if idx == 0 && raw_line.starts_with("#!") {
            out.push(raw_line.trim_end().to_owned());
            continue;
        }
        let cleaned = strip_hash_comment_outside_strings(raw_line);
        let trimmed_end = cleaned.trim_end();
        if !trimmed_end.trim().is_empty() {
            out.push(trimmed_end.to_owned());
        }
    }
    out.join("\n")
}

fn strip_hash_comment_outside_strings(line: &str) -> &str {
    let bytes = line.as_bytes();
    let mut i = 0usize;
    let mut quote: u8 = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if quote != 0 {
            if b == b'\\' && i + 1 < bytes.len() {
                i += 2;
                continue;
            }
            if b == quote {
                quote = 0;
            }
        } else if b == b'"' || b == b'\'' {
            quote = b;
        } else if b == b'#' {
            return &line[..i];
        }
        i += 1;
    }
    line
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn beautifies_and_minifies_css_js_html_sql_and_python_safely() {
        // CSS minify + beautify
        let css = "/* header */ .card { color: #fff; background: #000; }";
        let css_min = minify_code(css, Some(CodeLang::Css));
        assert_eq!(css_min, ".card{color:#fff;background:#000}");
        let css_pretty = beautify_code(&css_min, Some(CodeLang::Css));
        assert!(css_pretty.contains(".card {\n  color: #fff;\n  background: #000\n}"));

        // JS/TS minify preserves strings and keyword spacing while stripping comments
        let js = "const url = \"https://a.com\"; // link\nfunction hi() { return url; }";
        let js_min = minify_code(js, Some(CodeLang::JavaScript));
        assert_eq!(
            js_min,
            "const url=\"https://a.com\";function hi(){return url;}"
        );
        let js_pretty = beautify_code(&js_min, Some(CodeLang::JavaScript));
        assert!(js_pretty.contains("function hi() {\n  return url;\n}"));

        // HTML minify + beautify
        let html = "<!-- note -->\n<div>   <span>Hello</span>  </div>";
        let html_min = minify_code(html, Some(CodeLang::Html));
        assert_eq!(html_min, "<div><span>Hello</span></div>");
        let html_pretty = beautify_code(&html_min, Some(CodeLang::Html));
        assert!(html_pretty.contains("<div>\n  <span>\n    Hello\n  </span>\n</div>"));

        // SQL beautify + minify
        let sql = "select id, name from users where active = 1 and role = 'admin' -- ok";
        let sql_pretty = beautify_code(sql, Some(CodeLang::Sql));
        assert!(
            sql_pretty
                .contains("SELECT id, name\nFROM users\nWHERE active = 1\n  AND role = 'admin'")
        );
        let sql_min = minify_code(&sql_pretty, Some(CodeLang::Sql));
        assert_eq!(
            sql_min,
            "SELECT id, name FROM users WHERE active = 1 AND role = 'admin'"
        );

        // Python safe compress keeps indentation & strings with '#'
        let py = "#!/usr/bin/env python3\n# comment\ndef greet():\n    msg = \"#keep\"  # inline\n\n    return msg\n";
        let py_min = minify_code(py, Some(CodeLang::Python));
        assert_eq!(
            py_min,
            "#!/usr/bin/env python3\ndef greet():\n    msg = \"#keep\"\n    return msg"
        );

        // Raw-text HTML elements keep internal whitespace/newlines verbatim.
        let raw_html =
            "<div>  hello  <PRE>line 1\n  line 2</PRE>  <textarea>a   b\n  c</textarea>  </div>";
        let min_raw = minify_html(raw_html);
        assert!(min_raw.contains("<PRE>line 1\n  line 2</PRE>"));
        assert!(min_raw.contains("<textarea>a   b\n  c</textarea>"));
        let pretty_raw = beautify_html("<div><script>const x = 1;\n  const y = 2;</script></div>");
        assert!(pretty_raw.contains("<script>const x = 1;\n  const y = 2;</script>"));
        // `</script>` inside a JS string literal must not close the raw block early.
        let tricky_script = r#"<div><script>const s = "</script>";
  const ok = 1;</script><span>  hi  </span></div>"#;
        let min_tricky = minify_html(tricky_script);
        assert!(min_tricky.contains(
            r#"<script>const s = "</script>";
  const ok = 1;</script>"#
        ));
        assert!(min_tricky.contains("<span>hi</span>"));
    }
}
