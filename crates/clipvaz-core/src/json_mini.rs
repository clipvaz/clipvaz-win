//! Pure-Rust minimal string-aware JSON cursor & UTF-16 surrogate unescaping helpers
//! shared across `clipvaz-core` (zero external dependencies).

/// Finds the byte index of the matching closing delimiter (`]` or `}`) for `open_idx`,
/// correctly skipping characters inside JSON string literals and backslash escapes.
pub(crate) fn find_matching_delim(s: &str, open_idx: usize, open: u8, close: u8) -> Option<usize> {
    let bytes = s.as_bytes();
    if bytes.get(open_idx) != Some(&open) {
        return None;
    }
    let mut depth: usize = 0;
    let mut in_str = false;
    let mut escaped = false;
    for (offset, &b) in bytes[open_idx..].iter().enumerate() {
        if in_str {
            if escaped {
                escaped = false;
            } else if b == b'\\' {
                escaped = true;
            } else if b == b'"' {
                in_str = false;
            }
            continue;
        }
        if b == b'"' {
            in_str = true;
        } else if b == open {
            depth += 1;
        } else if b == close {
            depth = depth.saturating_sub(1);
            if depth == 0 {
                return Some(open_idx + offset);
            }
        }
    }
    None
}

/// Decodes a JSON string literal starting at `quote_idx` (must point to `'"'`),
/// including UTF-16 high/low surrogate pairs (`\uD83D\uDE00` → `😀`).
/// Returns `(decoded_string, byte_index_after_closing_quote)`.
pub(crate) fn parse_json_string_at(s: &str, quote_idx: usize) -> Option<(String, usize)> {
    let tail = s.get(quote_idx..)?;
    if !tail.starts_with('"') {
        return None;
    }
    let mut out = String::new();
    let mut chars = tail[1..].char_indices();
    while let Some((idx, c)) = chars.next() {
        match c {
            '"' => return Some((out, quote_idx + 1 + idx + 1)),
            '\\' => match chars.next() {
                Some((_, '"')) => out.push('"'),
                Some((_, '\\')) => out.push('\\'),
                Some((_, '/')) => out.push('/'),
                Some((_, 'b')) => out.push('\x08'),
                Some((_, 'f')) => out.push('\x0c'),
                Some((_, 'n')) => out.push('\n'),
                Some((_, 'r')) => out.push('\r'),
                Some((_, 't')) => out.push('\t'),
                Some((_, 'u')) => {
                    let code = take_hex4(&mut chars)?;
                    if (0xD800..=0xDBFF).contains(&code) {
                        // Look for paired low surrogate `\uDC00..\uDFFF`.
                        let mut clone = chars.clone();
                        if let (Some((_, '\\')), Some((_, 'u'))) = (clone.next(), clone.next())
                            && let Some(low) = take_hex4(&mut clone)
                            && (0xDC00..=0xDFFF).contains(&low)
                        {
                            chars = clone;
                            let combined = 0x10000 + (((code - 0xD800) << 10) | (low - 0xDC00));
                            if let Some(ch) = char::from_u32(combined) {
                                out.push(ch);
                            }
                        }
                    } else if !(0xDC00..=0xDFFF).contains(&code)
                        && let Some(ch) = char::from_u32(code)
                    {
                        out.push(ch);
                    }
                }
                Some((_, other)) => out.push(other),
                None => return None,
            },
            other => out.push(other),
        }
    }
    None
}

fn take_hex4(chars: &mut std::str::CharIndices<'_>) -> Option<u32> {
    let mut val = 0u32;
    for _ in 0..4 {
        let (_, ch) = chars.next()?;
        let digit = ch.to_digit(16)?;
        val = (val << 4) | digit;
    }
    Some(val)
}

/// Finds a direct top-level field named `key` inside the JSON object slice `obj`
/// (which starts with `'{'`) and returns the byte slice of its raw JSON value.
pub(crate) fn find_object_field_value<'a>(obj: &'a str, key: &str) -> Option<&'a str> {
    let trimmed = obj.trim_start();
    if !trimmed.starts_with('{') {
        return None;
    }
    let close = find_matching_delim(trimmed, 0, b'{', b'}')?;
    let mut pos = 1usize;
    while pos < close {
        pos += trimmed[pos..close]
            .find(|c: char| !c.is_ascii_whitespace() && c != ',')
            .unwrap_or(close - pos);
        if pos >= close || trimmed.as_bytes()[pos] != b'"' {
            break;
        }
        let (field_name, after_key) = parse_json_string_at(trimmed, pos)?;
        let colon_rel = trimmed[after_key..close].find(':')?;
        let val_start = after_key + colon_rel + 1;
        let ws = trimmed[val_start..close]
            .find(|c: char| !c.is_ascii_whitespace())
            .unwrap_or(close - val_start);
        let vs = val_start + ws;
        if vs >= close {
            break;
        }
        let ve = match trimmed.as_bytes()[vs] {
            b'"' => parse_json_string_at(trimmed, vs)?.1,
            b'{' => find_matching_delim(trimmed, vs, b'{', b'}')? + 1,
            b'[' => find_matching_delim(trimmed, vs, b'[', b']')? + 1,
            _ => {
                let rel = trimmed[vs..close].find([',', '}']).unwrap_or(close - vs);
                vs + rel
            }
        };
        if field_name == key {
            return Some(trimmed[vs..ve].trim());
        }
        pos = ve;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn find_matching_delim_ignores_brackets_inside_strings() {
        let s = r#"["x = [1, 2, 3]\n", "y = ]"]"#;
        assert_eq!(find_matching_delim(s, 0, b'[', b']'), Some(s.len() - 1));
    }

    #[test]
    fn parse_json_string_decodes_utf16_surrogate_pair() {
        let (decoded, end) = parse_json_string_at(r#""Hi \uD83D\uDE00!""#, 0).unwrap();
        assert_eq!(decoded, "Hi 😀!");
        assert_eq!(end, r#""Hi \uD83D\uDE00!""#.len());
    }

    #[test]
    fn find_object_field_skips_nested_decoy_keys() {
        let raw = r#"{"meta":{"content":"decoy"},"choices":[{"message":{"content":"real \uD83D\uDE00"}}]}"#;
        let choices = find_object_field_value(raw, "choices").unwrap();
        let first_end = find_matching_delim(choices, 1, b'{', b'}').unwrap();
        let msg = find_object_field_value(&choices[1..=first_end], "message").unwrap();
        let content_raw = find_object_field_value(msg, "content").unwrap();
        let (text, _) = parse_json_string_at(content_raw, 0).unwrap();
        assert_eq!(text, "real 😀");
    }
}
