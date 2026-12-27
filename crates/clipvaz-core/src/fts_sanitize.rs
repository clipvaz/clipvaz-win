//! Deterministic FTS5 query sanitizer and UTF-8 safe layout text clamping.
//!
//! Keeps `clips_fts` (`tokenize='trigram'`) crash-free against arbitrary user input
//! containing operators, punctuation, quotes, SQLite syntax characters, and emoji.

/// Default max UTF-8 byte budget sent to Win32 text shaping in preview/list views.
pub const DEFAULT_LAYOUT_MAX_BYTES: usize = 12 * 1024;
/// Default max single-line byte length before inserting a visual break / truncation marker.
pub const DEFAULT_LAYOUT_MAX_LINE_BYTES: usize = 1024;

/// Sanitizes raw user search text into a safe FTS5 `MATCH` phrase expression for `trigram`.
///
/// Returns `None` when the input contains fewer than 3 Unicode scalar values (caller should
/// fall back to literal `instr()` matching), or when stripping control characters leaves it empty.
pub fn sanitize_fts_query(raw: &str) -> Option<String> {
    let cleaned: String = raw
        .chars()
        .filter(|&c| !c.is_control() || c == ' ')
        .collect();
    let trimmed = cleaned.trim();
    if trimmed.is_empty() || trimmed.chars().count() < 3 {
        return None;
    }
    let escaped = trimmed.replace('"', "\"\"");
    Some(format!("\"{escaped}\""))
}

/// Sanitizes a multi-word query into AND-joined FTS5 quoted literal phrases when every
/// whitespace-delimited term has at least 3 chars; otherwise falls back to quoting the whole
/// trimmed string so substring matching works across punctuation like `C++`, `foo-bar`, `a:b`.
pub fn sanitize_fts_query_terms(raw: &str) -> Option<String> {
    let cleaned: String = raw
        .chars()
        .filter(|&c| !c.is_control() || c == ' ')
        .collect();
    let trimmed = cleaned.trim();
    if trimmed.is_empty() || trimmed.chars().count() < 3 {
        return None;
    }
    let terms: Vec<&str> = trimmed.split_whitespace().collect();
    if terms.len() <= 1 || terms.iter().any(|t| t.chars().count() < 3) {
        let escaped = trimmed.replace('"', "\"\"");
        return Some(format!("\"{escaped}\""));
    }
    let quoted: Vec<String> = terms
        .into_iter()
        .map(|t| format!("\"{}\"", t.replace('"', "\"\"")))
        .collect();
    Some(quoted.join(" "))
}

/// Returns the longest UTF-8 prefix of `s` with at most `max_chars` Unicode scalar values.
pub fn truncate_utf8_chars(s: &str, max_chars: usize) -> &str {
    match s.char_indices().nth(max_chars) {
        Some((idx, _)) => &s[..idx],
        None => s,
    }
}

/// Returns the longest valid UTF-8 prefix of `s` with byte length `<= max_bytes`.
pub fn truncate_utf8_bytes(s: &str, max_bytes: usize) -> &str {
    if s.len() <= max_bytes {
        return s;
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

/// Clamps extreme or minified single-line text before passing it to Win32 text shaping.
///
/// Returns `(clamped_text, was_truncated)`. Never splits a UTF-8 code point or ZWJ sequence boundary.
pub fn clamp_for_layout(input: &str, max_bytes: usize, max_line_bytes: usize) -> (String, bool) {
    if input.is_empty() || max_bytes == 0 {
        return (String::new(), !input.is_empty());
    }
    let line_cap = max_line_bytes.max(16);
    let mut out = String::with_capacity(input.len().min(max_bytes));
    let mut truncated = false;

    for (line_idx, line) in input.split('\n').enumerate() {
        if line_idx > 0 {
            if out.len() >= max_bytes {
                truncated = true;
                break;
            }
            out.push('\n');
        }
        let remaining = max_bytes.saturating_sub(out.len());
        if remaining == 0 {
            truncated = true;
            break;
        }
        let budget = remaining.min(line_cap);
        if line.len() > budget {
            let prefix = truncate_utf8_bytes(line, budget);
            out.push_str(prefix);
            truncated = true;
            if line.len() > line_cap && out.len() < max_bytes {
                out.push('\u{2026}');
            }
            if out.len() >= max_bytes {
                break;
            }
        } else {
            out.push_str(line);
        }
    }

    if !truncated && input.len() > out.len() {
        truncated = true;
    }
    (out, truncated)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitizes_extreme_fts_inputs_without_unbalanced_quotes() {
        let cases = [
            "C++",
            "foo-bar",
            "\"unclosed",
            "a:b",
            "http://example.com?a=1&b=2",
            "AND OR NOT NEAR",
            "hello*world^2(test)",
            "👨‍👩‍👧‍👦 family",
        ];
        for raw in cases {
            let out = sanitize_fts_query(raw).expect("non-empty >=3 chars");
            assert!(out.starts_with('"') && out.ends_with('"'));
            let inner = &out[1..out.len() - 1];
            assert_eq!(
                inner.matches('"').count() % 2,
                0,
                "unbalanced quote in {out}"
            );
        }
    }

    #[test]
    fn rejects_empty_control_and_short_queries() {
        assert_eq!(sanitize_fts_query(""), None);
        assert_eq!(sanitize_fts_query("   \n\t "), None);
        assert_eq!(sanitize_fts_query("a"), None);
        assert_eq!(sanitize_fts_query("é"), None);
        assert_eq!(sanitize_fts_query("ab"), None);
    }

    #[test]
    fn multi_term_query_keeps_phrase_fallback_for_short_tokens() {
        assert_eq!(
            sanitize_fts_query_terms("invoice alpha"),
            Some("\"invoice\" \"alpha\"".to_owned())
        );
        assert_eq!(
            sanitize_fts_query_terms("go lang"),
            Some("\"go lang\"".to_owned())
        );
    }

    #[test]
    fn truncates_on_utf8_boundaries_and_clamps_minified_5mb_line() {
        let emoji = "a\u{1F468}\u{200D}\u{1F469}\u{200D}\u{1F467}z";
        for cap in 0..=emoji.len() + 2 {
            let cut = truncate_utf8_bytes(emoji, cap);
            assert!(cut.len() <= cap);
            assert!(std::str::from_utf8(cut.as_bytes()).is_ok());
        }

        let big = "x".repeat(5 * 1024 * 1024);
        let (clamped, truncated) = clamp_for_layout(
            &big,
            DEFAULT_LAYOUT_MAX_BYTES,
            DEFAULT_LAYOUT_MAX_LINE_BYTES,
        );
        assert!(truncated);
        assert!(clamped.len() <= DEFAULT_LAYOUT_MAX_BYTES + 4);
    }
}
