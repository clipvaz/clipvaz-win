//! Pure, zero-dependency Windows `HTML Format` (CF_HTML) parser/builder,
//! HTML -> Markdown converter, and TSV Table detector/converters (`FR-07`, `FR-18`).

/// Maximum UTF-8 bytes accepted for a captured `HTML Format`, `RTF`, or `SVG` payload (256 KiB).
pub const MAX_HTML_BYTES: usize = 256 * 1024;
/// Maximum raw bytes accepted for a companion `PNG` alpha payload (8 MiB).
pub const MAX_COMPANION_PNG_BYTES: usize = 8 * 1024 * 1024;

/// Returns true if `bytes` is a bounded, valid `Rich Text Format` (`{\rtf...`) payload.
pub fn is_valid_rtf(bytes: &[u8]) -> bool {
    !bytes.is_empty() && bytes.len() <= MAX_HTML_BYTES && bytes.starts_with(b"{\\rtf")
}

/// Returns true if `text` is a bounded, valid SVG XML document (`<svg ...>`).
pub fn is_valid_svg(text: &str) -> bool {
    let trimmed = text.trim();
    !trimmed.is_empty()
        && trimmed.len() <= MAX_HTML_BYTES
        && (trimmed.starts_with("<svg")
            || (trimmed.starts_with("<?xml") && trimmed.contains("<svg")))
}
/// Maximum UTF-8 bytes accepted for TSV table parsing (`tasks/plan.md` P3-02/05 bound).
pub const MAX_TABLE_INPUT_BYTES: usize = 256 * 1024;
/// Maximum rows parsed from a TSV table.
pub const MAX_TABLE_ROWS: usize = 4_096;
/// Maximum columns parsed from a TSV table.
pub const MAX_TABLE_COLS: usize = 256;
/// Maximum output bytes produced by any converter (1 MiB).
pub const MAX_CONVERT_OUTPUT_BYTES: usize = 1_048_576;

/// Parsed rectangular TSV table extracted from Excel / Google Sheets / tab-separated text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TableData {
    pub rows: Vec<Vec<String>>,
    pub cols: usize,
}

/// Extracts the HTML fragment from a Windows `HTML Format` (`CF_HTML`) clipboard payload.
/// Falls back to `<!--StartFragment-->` / `<!--EndFragment-->` markers or the raw trimmed input.
pub fn extract_cf_html_fragment(raw: &str) -> &str {
    if let (Some(start), Some(end)) = (
        parse_cf_html_offset(raw, "StartFragment:"),
        parse_cf_html_offset(raw, "EndFragment:"),
    ) && start < end
        && end <= raw.len()
        && raw.is_char_boundary(start)
        && raw.is_char_boundary(end)
    {
        return raw[start..end].trim();
    }
    if let Some(s) = raw.find("<!--StartFragment-->") {
        let after = &raw[s + "<!--StartFragment-->".len()..];
        if let Some(e) = after.find("<!--EndFragment-->") {
            return after[..e].trim();
        }
        return after.trim();
    }
    raw.trim()
}

/// Maximum UTF-8 byte length for a retained browser source URL (`P2-08` / `FR-29`).
pub const MAX_SOURCE_REF_BYTES: usize = 4096;

/// Strictly validates an absolute `http://` or `https://` source URL (`P2-08`).
/// Rejects embedded credentials (`user@host`), control characters, whitespace,
/// empty/invalid hosts, and non-HTTP(S) schemes (`file://`, `javascript:`, etc.).
pub fn validate_safe_source_ref(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_SOURCE_REF_BYTES {
        return None;
    }
    if trimmed.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return None;
    }
    let rest = trimmed
        .strip_prefix("https://")
        .or_else(|| trimmed.strip_prefix("http://"))?;
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    if authority.is_empty() || authority.contains('@') {
        return None;
    }
    let host = if authority.starts_with('[') {
        authority.split(']').next()?.trim_start_matches('[')
    } else {
        authority.split(':').next().unwrap_or("")
    };
    if host.is_empty()
        || !host
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b':'))
    {
        return None;
    }
    Some(trimmed.to_owned())
}

/// Extracts and validates the `SourceURL:` metadata header from Windows `CF_HTML` (`FR-29`).
/// Never infers a URL from copied body content.
pub fn extract_cf_html_source_url(raw_cf_html: &str) -> Option<String> {
    let header_end = raw_cf_html.find('<').unwrap_or(raw_cf_html.len()).min(2048);
    for line in raw_cf_html[..header_end].lines() {
        let trimmed = line.trim_end_matches('\r');
        if let Some(val) = trimmed.strip_prefix("SourceURL:") {
            return validate_safe_source_ref(val);
        }
    }
    None
}

/// Wraps an HTML fragment in a spec-compliant Windows `HTML Format` (`Version:0.9`) envelope.
pub fn build_cf_html(fragment: &str) -> String {
    let prefix = "<html>\r\n<body>\r\n<!--StartFragment-->";
    let suffix = "<!--EndFragment-->\r\n</body>\r\n</html>";
    // Header template has fixed 105-byte length when using 10-digit zero-padded offsets.
    let header_len = format!(
        "Version:0.9\r\nStartHTML:{:010}\r\nEndHTML:{:010}\r\nStartFragment:{:010}\r\nEndFragment:{:010}\r\n",
        0, 0, 0, 0
    )
    .len();
    let start_html = header_len;
    let start_fragment = start_html + prefix.len();
    let end_fragment = start_fragment + fragment.len();
    let end_html = end_fragment + suffix.len();
    format!(
        "Version:0.9\r\nStartHTML:{start_html:010}\r\nEndHTML:{end_html:010}\r\nStartFragment:{start_fragment:010}\r\nEndFragment:{end_fragment:010}\r\n{prefix}{fragment}{suffix}"
    )
}

/// Converts an HTML fragment (or full CF_HTML payload) into clean, readable Markdown (`FR-18`).
pub fn html_to_markdown(raw_html: &str) -> Option<String> {
    if raw_html.len() > MAX_HTML_BYTES {
        return None;
    }
    let frag = extract_cf_html_fragment(raw_html);
    if frag.is_empty() {
        return None;
    }

    let mut out = String::with_capacity(frag.len().min(MAX_CONVERT_OUTPUT_BYTES));
    let mut link_href: Option<String> = None;
    let mut link_text = String::new();
    let mut in_pre = false;
    let mut skip_depth = 0usize; // <script>, <style>, <head>

    let bytes = frag.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        if out.len() > MAX_CONVERT_OUTPUT_BYTES {
            return None;
        }
        if bytes[i] == b'<' {
            let Some(rel_end) = frag[i..].find('>') else {
                break;
            };
            let tag_raw = frag[i + 1..i + rel_end].trim();
            i += rel_end + 1;

            if tag_raw.starts_with('!') || tag_raw.starts_with('?') {
                continue;
            }
            let closing = tag_raw.starts_with('/');
            let inner = tag_raw.trim_start_matches('/').trim_end_matches('/').trim();
            let name = inner
                .split(|c: char| c.is_ascii_whitespace() || c == '/')
                .next()
                .unwrap_or("")
                .to_ascii_lowercase();

            if matches!(name.as_str(), "script" | "style" | "head") {
                if closing {
                    skip_depth = skip_depth.saturating_sub(1);
                } else {
                    skip_depth += 1;
                }
                continue;
            }
            if skip_depth > 0 {
                continue;
            }

            match (name.as_str(), closing) {
                ("h1", false) => push_newline_prefix(&mut out, "# "),
                ("h2", false) => push_newline_prefix(&mut out, "## "),
                ("h3", false) => push_newline_prefix(&mut out, "### "),
                ("h4", false) => push_newline_prefix(&mut out, "#### "),
                ("h5", false) => push_newline_prefix(&mut out, "##### "),
                ("h6", false) => push_newline_prefix(&mut out, "###### "),
                ("h1" | "h2" | "h3" | "h4" | "h5" | "h6" | "p" | "div" | "tr", true) => {
                    push_paragraph_break(&mut out);
                }
                ("br", _) => out.push('\n'),
                ("li", false) => push_newline_prefix(&mut out, "- "),
                ("li", true) => {
                    if !out.ends_with('\n') {
                        out.push('\n');
                    }
                }
                ("blockquote", false) => push_newline_prefix(&mut out, "> "),
                ("blockquote", true) => push_paragraph_break(&mut out),
                ("strong" | "b", _) => {
                    push_target(&mut out, &mut link_text, link_href.is_some(), "**")
                }
                ("em" | "i", _) => push_target(&mut out, &mut link_text, link_href.is_some(), "*"),
                ("code", _) if !in_pre => {
                    push_target(&mut out, &mut link_text, link_href.is_some(), "`");
                }
                ("pre", false) => {
                    in_pre = true;
                    push_newline_prefix(&mut out, "```\n");
                }
                ("pre", true) => {
                    in_pre = false;
                    if !out.ends_with('\n') {
                        out.push('\n');
                    }
                    out.push_str("```\n");
                }
                ("a", false) => {
                    if let Some(href) = extract_attr(inner, "href") {
                        link_href = Some(decode_entities(href));
                        link_text.clear();
                    }
                }
                ("a", true) => {
                    if let Some(href) = link_href.take() {
                        let label = link_text.trim();
                        if label.is_empty() {
                            out.push_str(&href);
                        } else {
                            out.push('[');
                            out.push_str(label);
                            out.push_str("](");
                            out.push_str(&href);
                            out.push(')');
                        }
                        link_text.clear();
                    }
                }
                ("td" | "th", true) => out.push('\t'),
                _ => {}
            }
        } else {
            let next_tag = frag[i..]
                .find('<')
                .map(|rel| i + rel)
                .unwrap_or(bytes.len());
            let chunk = &frag[i..next_tag];
            i = next_tag;
            if skip_depth > 0 {
                continue;
            }
            let decoded = decode_entities(chunk);
            if in_pre {
                push_target(&mut out, &mut link_text, link_href.is_some(), &decoded);
            } else {
                let collapsed = collapse_inline_whitespace(&decoded);
                if !collapsed.is_empty() {
                    push_target(&mut out, &mut link_text, link_href.is_some(), &collapsed);
                }
            }
        }
    }

    let cleaned = normalize_markdown_newlines(&out);
    if cleaned.is_empty() {
        None
    } else {
        Some(cleaned)
    }
}

/// Detects rectangular tab-separated table data (Excel / Google Sheets TSV).
/// Requires at least 2 rows and 2 columns with consistent column count.
pub fn detect_tsv_table(text: &str) -> Option<TableData> {
    if text.len() > MAX_TABLE_INPUT_BYTES || !text.contains('\t') {
        return None;
    }
    let mut rows: Vec<Vec<String>> = Vec::new();
    let mut expected_cols: Option<usize> = None;

    for raw_line in text.lines() {
        let line = raw_line.trim_end_matches('\r');
        if line.trim().is_empty() {
            continue;
        }
        if rows.len() >= MAX_TABLE_ROWS {
            return None;
        }
        let cells: Vec<String> = line.split('\t').map(|c| c.trim().to_owned()).collect();
        if cells.len() < 2 || cells.len() > MAX_TABLE_COLS {
            return None;
        }
        match expected_cols {
            None => expected_cols = Some(cells.len()),
            Some(cols) if cols != cells.len() => return None,
            Some(_) => {}
        }
        rows.push(cells);
    }

    let cols = expected_cols?;
    if rows.len() < 2 {
        return None;
    }
    Some(TableData { rows, cols })
}

/// Parses RFC-4180-style delimited rows (must have `>= 2` rows and uniform `>= 2` columns).
pub fn parse_delimited_rows_rfc4180(
    input: &str,
    delim: char,
    max_rows: usize,
) -> Option<Vec<Vec<String>>> {
    let mut rows: Vec<Vec<String>> = Vec::new();
    for raw_line in input.lines().take(max_rows) {
        let line = raw_line.trim();
        if line.is_empty() {
            continue;
        }
        if !line.contains(delim) {
            return None;
        }
        let mut cells = Vec::new();
        let mut cur = String::new();
        let mut in_quotes = false;
        let mut chars = line.chars().peekable();
        while let Some(ch) = chars.next() {
            match ch {
                '"' => {
                    if in_quotes && chars.peek() == Some(&'"') {
                        cur.push('"');
                        chars.next();
                    } else {
                        in_quotes = !in_quotes;
                    }
                }
                c if c == delim && !in_quotes => {
                    cells.push(cur.trim().to_owned());
                    cur.clear();
                }
                _ => cur.push(ch),
            }
        }
        if in_quotes {
            return None;
        }
        cells.push(cur.trim().to_owned());
        if cells.len() < 2 || cells.len() > MAX_TABLE_COLS {
            return None;
        }
        if let Some(first) = rows.first()
            && first.len() != cells.len()
        {
            return None;
        }
        rows.push(cells);
    }
    if rows.len() >= 2 { Some(rows) } else { None }
}

/// Parses RFC-4180-style CSV rows (comma-separated).
pub fn parse_csv_rows(input: &str, max_rows: usize) -> Option<Vec<Vec<String>>> {
    parse_delimited_rows_rfc4180(input, ',', max_rows)
}

/// Parses semicolon-separated CSV rows (common Excel ID/EU locale exports).
pub fn parse_semicolon_csv_rows(input: &str, max_rows: usize) -> Option<Vec<Vec<String>>> {
    parse_delimited_rows_rfc4180(input, ';', max_rows)
}

/// Parses pipe-separated value (`.psv`) rows.
pub fn parse_psv_rows(input: &str, max_rows: usize) -> Option<Vec<Vec<String>>> {
    parse_delimited_rows_rfc4180(input, '|', max_rows)
}

/// Detects rectangular comma-separated CSV table data within bounded limits.
pub fn detect_csv_table(text: &str) -> Option<TableData> {
    if text.len() > MAX_TABLE_INPUT_BYTES || !text.contains(',') {
        return None;
    }
    let rows = parse_csv_rows(text, MAX_TABLE_ROWS)?;
    let cols = rows.first()?.len();
    Some(TableData { rows, cols })
}

/// Detects either TSV or RFC-4180 CSV rectangular table data (TSV first, then CSV).
pub fn detect_table_auto(text: &str) -> Option<TableData> {
    detect_tsv_table(text).or_else(|| detect_csv_table(text))
}

/// Formats a compact, scannable preview label for a `Table` clip row.
pub fn format_table_preview(table: &TableData) -> String {
    let head = table
        .rows
        .first()
        .map(|r| {
            r.iter()
                .take(4)
                .map(|c| if c.is_empty() { "—" } else { c.as_str() })
                .collect::<Vec<_>>()
                .join(" | ")
        })
        .unwrap_or_default();
    format!("Table {}×{} · {head}", table.rows.len(), table.cols)
}

/// Converts a parsed table into a GitHub-Flavored Markdown table (`FR-18`).
pub fn table_to_markdown(table: &TableData) -> Option<String> {
    let mut out = String::new();
    for (idx, row) in table.rows.iter().enumerate() {
        out.push('|');
        for cell in row {
            out.push(' ');
            out.push_str(&cell.replace('|', "\\|"));
            out.push_str(" |");
        }
        out.push('\n');
        if idx == 0 {
            out.push('|');
            for _ in 0..table.cols {
                out.push_str(" --- |");
            }
            out.push('\n');
        }
        if out.len() > MAX_CONVERT_OUTPUT_BYTES {
            return None;
        }
    }
    Some(out.trim_end_matches('\n').to_owned())
}

/// Converts a parsed table into RFC 4180 CSV with comma `,` delimiter (`FR-18`).
pub fn table_to_csv(table: &TableData) -> Option<String> {
    table_to_delimited(table, ',')
}

/// Converts a parsed table into RFC 4180 CSV with semicolon `;` delimiter (Excel ID/EU regional).
pub fn table_to_csv_semicolon(table: &TableData) -> Option<String> {
    table_to_delimited(table, ';')
}

fn table_to_delimited(table: &TableData, delim: char) -> Option<String> {
    let mut out = String::new();
    for (r_idx, row) in table.rows.iter().enumerate() {
        if r_idx > 0 {
            out.push('\n');
        }
        for (c_idx, cell) in row.iter().enumerate() {
            if c_idx > 0 {
                out.push(delim);
            }
            if cell.contains([delim, '"', '\n', '\r']) {
                out.push('"');
                out.push_str(&cell.replace('"', "\"\""));
                out.push('"');
            } else {
                out.push_str(cell);
            }
        }
        if out.len() > MAX_CONVERT_OUTPUT_BYTES {
            return None;
        }
    }
    Some(out)
}

/// Converts a parsed table into a JSON array of objects using row 0 as headers (`FR-18`).
pub fn table_to_json(table: &TableData) -> Option<String> {
    let headers = table.rows.first()?;
    let mut out = String::from("[\n");
    for (r_idx, row) in table.rows.iter().skip(1).enumerate() {
        if r_idx > 0 {
            out.push_str(",\n");
        }
        out.push_str("  {");
        for (c_idx, cell) in row.iter().enumerate() {
            if c_idx > 0 {
                out.push_str(", ");
            }
            let key = headers
                .get(c_idx)
                .filter(|k| !k.is_empty())
                .cloned()
                .unwrap_or_else(|| format!("col_{}", c_idx + 1));
            out.push('"');
            push_json_escaped(&mut out, &key);
            out.push_str("\": \"");
            push_json_escaped(&mut out, cell);
            out.push('"');
        }
        out.push('}');
        if out.len() > MAX_CONVERT_OUTPUT_BYTES {
            return None;
        }
    }
    out.push_str("\n]");
    Some(out)
}

/// Converts the first column (unique values, skipping header when >= 2 rows) into a SQL `IN (...)` list (`FR-18`).
/// Pure numeric literals emit unquoted (`IN (101, 102)`); text values escape single quotes (`'` -> `''`).
pub fn table_to_sql_in(table: &TableData) -> Option<String> {
    let mut values: Vec<&str> = Vec::new();
    let source_rows = if table.rows.len() >= 2 {
        &table.rows[1..]
    } else {
        &table.rows[..]
    };
    for r in source_rows {
        if let Some(s) = r.first().map(String::as_str).filter(|s| !s.is_empty())
            && !values.contains(&s)
        {
            values.push(s);
        }
    }
    if values.is_empty() {
        for r in &table.rows {
            if let Some(s) = r.first().map(String::as_str).filter(|s| !s.is_empty())
                && !values.contains(&s)
            {
                values.push(s);
            }
        }
    }
    if values.is_empty() {
        return None;
    }
    let all_numeric = values.iter().all(|v| is_sql_numeric(v));
    let mut out = String::from("IN (");
    for (i, val) in values.iter().enumerate() {
        if i > 0 {
            out.push_str(", ");
        }
        if all_numeric {
            out.push_str(val.trim());
        } else {
            out.push('\'');
            out.push_str(&val.replace('\'', "''"));
            out.push('\'');
        }
        if out.len() > MAX_CONVERT_OUTPUT_BYTES {
            return None;
        }
    }
    out.push(')');
    Some(out)
}

/// Serializes a `TableData` back to clean tab-separated text (TSV).
pub fn table_to_tsv(table: &TableData) -> String {
    table
        .rows
        .iter()
        .map(|r| r.join("\t"))
        .collect::<Vec<_>>()
        .join("\n")
}

/// Pivots / transposes a table between horizontal rows and vertical columns.
pub fn transpose_table(table: &TableData) -> TableData {
    if table.rows.is_empty() || table.cols == 0 {
        return table.clone();
    }
    let new_rows_count = table.cols;
    let new_cols_count = table.rows.len();
    let mut rows = Vec::with_capacity(new_rows_count);
    for c in 0..new_rows_count {
        let mut nr = Vec::with_capacity(new_cols_count);
        for r in &table.rows {
            nr.push(r.get(c).cloned().unwrap_or_default());
        }
        rows.push(nr);
    }
    TableData {
        rows,
        cols: new_cols_count,
    }
}

/// Sorts table data rows by column `col_idx` (keeps header row 0 pinned on top).
/// Uses numeric comparison when all non-empty cells in that column parse as numbers, else case-insensitive text.
pub fn sort_table_by_column(table: &TableData, col_idx: usize, ascending: bool) -> TableData {
    if table.rows.len() <= 2 || col_idx >= table.cols {
        return table.clone();
    }
    let header = table.rows[0].clone();
    let mut body = table.rows[1..].to_vec();
    let numeric = body.iter().all(|r| {
        let cell = r.get(col_idx).map(String::as_str).unwrap_or("").trim();
        cell.is_empty() || crate::unit_engine::parse_locale_number(cell).is_some()
    });
    body.sort_by(|a, b| {
        let sa = a.get(col_idx).map(String::as_str).unwrap_or("").trim();
        let sb = b.get(col_idx).map(String::as_str).unwrap_or("").trim();
        let ord = if numeric {
            let va = crate::unit_engine::parse_locale_number(sa).unwrap_or(f64::NAN);
            let vb = crate::unit_engine::parse_locale_number(sb).unwrap_or(f64::NAN);
            va.total_cmp(&vb)
        } else {
            sa.to_lowercase().cmp(&sb.to_lowercase())
        };
        if ascending { ord } else { ord.reverse() }
    });
    let mut rows = Vec::with_capacity(table.rows.len());
    rows.push(header);
    rows.extend(body);
    TableData {
        rows,
        cols: table.cols,
    }
}

fn is_sql_numeric(s: &str) -> bool {
    let t = s.trim();
    if t.is_empty() || (t.starts_with('0') && t.len() > 1 && !t.starts_with("0.")) {
        return false;
    }
    t.parse::<f64>().is_ok_and(|v| v.is_finite())
}

fn parse_cf_html_offset(raw: &str, key: &str) -> Option<usize> {
    let pos = raw.find(key)?;
    let rest = &raw[pos + key.len()..];
    let digits: String = rest
        .chars()
        .skip_while(|c| *c == ' ')
        .take_while(|c| c.is_ascii_digit())
        .collect();
    digits.parse::<usize>().ok()
}

fn extract_attr<'a>(tag_inner: &'a str, attr: &str) -> Option<&'a str> {
    let lower = tag_inner.to_ascii_lowercase();
    let needle = format!("{attr}=");
    let pos = lower.find(&needle)?;
    let rest = &tag_inner[pos + needle.len()..];
    if let Some(stripped) = rest.strip_prefix('"') {
        stripped.split('"').next()
    } else if let Some(stripped) = rest.strip_prefix('\'') {
        stripped.split('\'').next()
    } else {
        rest.split_whitespace().next()
    }
}

fn decode_entities(input: &str) -> String {
    input
        .replace("&nbsp;", " ")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&apos;", "'")
        .replace("&amp;", "&")
}

fn collapse_inline_whitespace(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut prev_ws = false;
    for ch in input.chars() {
        if ch.is_whitespace() {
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
}

fn push_target(out: &mut String, link_text: &mut String, in_link: bool, text: &str) {
    if in_link {
        link_text.push_str(text);
    } else {
        out.push_str(text);
    }
}

fn push_newline_prefix(out: &mut String, prefix: &str) {
    if !out.is_empty() && !out.ends_with('\n') {
        out.push('\n');
    }
    out.push_str(prefix);
}

fn push_paragraph_break(out: &mut String) {
    if !out.is_empty() && !out.ends_with("\n\n") {
        if !out.ends_with('\n') {
            out.push('\n');
        }
        out.push('\n');
    }
}

fn normalize_markdown_newlines(raw: &str) -> String {
    let mut lines: Vec<&str> = Vec::new();
    let mut blank_run = 0usize;
    for line in raw.lines() {
        let trimmed = line.trim_end();
        if trimmed.is_empty() {
            blank_run += 1;
            if blank_run <= 1 && !lines.is_empty() {
                lines.push("");
            }
        } else {
            blank_run = 0;
            lines.push(trimmed.trim_start_matches(' '));
        }
    }
    while lines.last() == Some(&"") {
        lines.pop();
    }
    lines.join("\n")
}

fn push_json_escaped(out: &mut String, s: &str) {
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c => out.push(c),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cf_html_roundtrips_and_converts_to_markdown() {
        let frag = "<h2>Release Notes</h2><p>Hello <strong>Clipvaz</strong> &amp; <a href=\"https://clipvaz.dev\">Docs</a></p><ul><li>Fast</li><li>Local</li></ul>";
        let cf = build_cf_html(frag);
        assert_eq!(extract_cf_html_fragment(&cf), frag);

        let md = html_to_markdown(&cf).expect("markdown");
        assert!(md.contains("## Release Notes"));
        assert!(md.contains("Hello **Clipvaz** & [Docs](https://clipvaz.dev)"));
        assert!(md.contains("- Fast"));
        assert!(md.contains("- Local"));
    }

    #[test]
    fn tsv_table_detects_and_converts_markdown_csv_json_sql() {
        let tsv = "id\tname\trole\n101\tAlice\tAdmin\n102\tBob, Jr.\tUser";
        let table = detect_tsv_table(tsv).expect("detect table");
        assert_eq!(table.rows.len(), 3);
        assert_eq!(table.cols, 3);
        assert_eq!(format_table_preview(&table), "Table 3×3 · id | name | role");

        let md = table_to_markdown(&table).expect("md");
        assert!(md.contains("| id | name | role |"));
        assert!(md.contains("| --- | --- | --- |"));

        let csv = table_to_csv(&table).expect("csv");
        assert!(csv.contains("\"Bob, Jr.\""));

        let csv_semi = table_to_csv_semicolon(&table).expect("csv;");
        assert!(csv_semi.contains("id;name;role"));
        assert!(csv_semi.contains("102;Bob, Jr.;User"));

        let json = table_to_json(&table).expect("json");
        assert!(json.contains("\"name\": \"Alice\""));
        assert!(json.contains("\"role\": \"User\""));

        // Numeric column emits unquoted `IN (101, 102)`; string column escapes single quotes.
        let sql = table_to_sql_in(&table).expect("sql");
        assert_eq!(sql, "IN (101, 102)");
        let str_tbl = detect_tsv_table("name\tval\nO'Brien\t1\nAlice\t2\nAlice\t3").unwrap();
        assert_eq!(
            table_to_sql_in(&str_tbl).unwrap(),
            "IN ('O''Brien', 'Alice')"
        );

        // Non-rectangular or single-line text is rejected.
        assert!(detect_tsv_table("only\tone\tline").is_none());
        assert!(detect_tsv_table("a\tb\nc\td\te").is_none());
    }

    #[test]
    fn rtf_and_svg_validators_accept_valid_and_reject_invalid() {
        assert!(is_valid_rtf(b"{\\rtf1\\ansi Hello}"));
        assert!(!is_valid_rtf(b"plain text"));
        assert!(is_valid_svg(
            "<svg xmlns=\"http://www.w3.org/2000/svg\"></svg>"
        ));
        assert!(is_valid_svg("<?xml version=\"1.0\"?><svg></svg>"));
        assert!(!is_valid_svg("<div>not svg</div>"));
    }

    #[test]
    fn source_ref_validator_accepts_safe_http_and_rejects_credentials_or_unsafe_schemes() {
        assert_eq!(
            validate_safe_source_ref("https://docs.rs/lopdf/latest"),
            Some("https://docs.rs/lopdf/latest".to_owned())
        );
        assert_eq!(
            validate_safe_source_ref("http://localhost:3000/items"),
            Some("http://localhost:3000/items".to_owned())
        );
        assert_eq!(
            validate_safe_source_ref("https://user:pass@example.com/a"),
            None
        );
        assert_eq!(validate_safe_source_ref("file:///C:/Windows/win.ini"), None);
        assert_eq!(validate_safe_source_ref("javascript:alert(1)"), None);
        assert_eq!(
            validate_safe_source_ref("data:text/html,<script>alert(1)</script>"),
            None
        );
        assert_eq!(validate_safe_source_ref("vbscript:msgbox(1)"), None);
        assert_eq!(validate_safe_source_ref("https://bad host.com"), None);
        assert_eq!(validate_safe_source_ref("https://example.com/\r\nX"), None);
        let over_limit = format!("https://example.com/{}", "a".repeat(MAX_SOURCE_REF_BYTES));
        assert_eq!(validate_safe_source_ref(&over_limit), None);

        let cf_html = "Version:0.9\r\nStartHTML:0000000105\r\nSourceURL:https://example.com/page?q=1\r\n<html><body>hi</body></html>";
        assert_eq!(
            extract_cf_html_source_url(cf_html),
            Some("https://example.com/page?q=1".to_owned())
        );
        let cf_html_missing = "Version:0.9\r\nStartHTML:0000000060\r\n<html><body>hi</body></html>";
        assert_eq!(extract_cf_html_source_url(cf_html_missing), None);
        let cf_html_unsafe = "Version:0.9\r\nSourceURL:javascript:alert(1)\r\n<html></html>";
        assert_eq!(extract_cf_html_source_url(cf_html_unsafe), None);
    }

    #[test]
    fn transpose_and_sort_table_by_column_work() {
        let tsv = "name\tage\nCharlie\t10\nAlpha\t2\nBravo\t30";
        let tbl = detect_tsv_table(tsv).expect("valid tsv");

        let by_age_asc = sort_table_by_column(&tbl, 1, true);
        assert_eq!(by_age_asc.rows[0], vec!["name", "age"]);
        assert_eq!(by_age_asc.rows[1], vec!["Alpha", "2"]);
        assert_eq!(by_age_asc.rows[2], vec!["Charlie", "10"]);
        assert_eq!(by_age_asc.rows[3], vec!["Bravo", "30"]);

        let by_name_desc = sort_table_by_column(&tbl, 0, false);
        assert_eq!(by_name_desc.rows[1][0], "Charlie");
        assert_eq!(by_name_desc.rows[3][0], "Alpha");

        let pivoted = transpose_table(&tbl);
        assert_eq!(pivoted.rows.len(), 2);
        assert_eq!(pivoted.cols, 4);
        assert_eq!(pivoted.rows[0], vec!["name", "Charlie", "Alpha", "Bravo"]);
        assert_eq!(pivoted.rows[1], vec!["age", "10", "2", "30"]);
        assert!(table_to_tsv(&pivoted).starts_with("name\tCharlie\tAlpha\tBravo"));
    }

    #[test]
    fn detect_csv_and_auto_handle_quoted_commas_and_reject_ragged_rows() {
        let csv = "name,city,note\nAlice,\"Jakarta, ID\",\"hi\"\nBob,Bandung,\"ok, yes\"";
        let tbl = detect_csv_table(csv).expect("valid csv");
        assert_eq!(tbl.cols, 3);
        assert_eq!(tbl.rows.len(), 3);
        assert_eq!(tbl.rows[1][1], "Jakarta, ID");
        assert!(table_to_tsv(&tbl).contains("Alice\tJakarta, ID\thi"));
        assert!(table_to_json(&tbl).is_some());
        assert!(table_to_markdown(&tbl).is_some());
        assert!(detect_table_auto(csv).is_some());
        assert!(detect_table_auto("a\tb\n1\t2").is_some());
        assert!(detect_csv_table("a,b\n1").is_none());
        assert!(detect_csv_table("a,\"unclosed\n1,2").is_none());
    }
}
