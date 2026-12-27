//! Unambiguous structured field & table column extraction (`P3-05` / `FR-30`).
//! Supports:
//! 1. Labeled `Key: Value` text (split on first `:`, trimmed labels, preserves repeated labels).
//! 2. Rectangular TSV / CSV (`,` or `;`) tables with RFC 4180 quoted fields & quoted newlines.
//!
//! Strictly bounded (`<= 256 KiB` input, `<= 4096` parts, `<= 256` columns) and rejects ambiguous,
//! ragged, or unclosed-quote inputs without partial output.

pub const MAX_EXTRACT_INPUT_BYTES: usize = 256 * 1024;
pub const MAX_EXTRACT_PARTS: usize = 4096;
pub const MAX_EXTRACT_COLUMNS: usize = 256;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExtractedPart {
    pub label: String,
    pub value: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StructuredExtraction {
    LabeledFields(Vec<ExtractedPart>),
    TableColumns {
        headers: Vec<String>,
        /// Each column holds its data values joined by `\n` (excluding header row).
        columns: Vec<String>,
    },
}

/// Attempts unambiguous structured extraction from `raw`.
/// Returns `None` if input exceeds bounds, is malformed/ragged, or matches neither grammar cleanly.
pub fn extract_structured_parts(raw: &str) -> Option<StructuredExtraction> {
    if raw.is_empty() || raw.len() > MAX_EXTRACT_INPUT_BYTES {
        return None;
    }

    let table_opt = parse_unambiguous_table(raw);
    let labeled_opt = parse_labeled_fields(raw);

    // Reject mixed ambiguous interpretations (`tasks/plan.md` P3-05 contract).
    match (table_opt, labeled_opt) {
        (Some(tbl), None) => Some(tbl),
        (None, Some(fields)) => Some(fields),
        _ => None,
    }
}

fn parse_labeled_fields(raw: &str) -> Option<StructuredExtraction> {
    let mut parts: Vec<ExtractedPart> = Vec::new();
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let (raw_key, raw_val) = trimmed.split_once(':')?;
        let key = raw_key.trim();
        let val = raw_val.trim();
        // Reject empty keys/values or URL schemes (`http://`, `https://`, `mailto:`).
        if key.is_empty()
            || val.is_empty()
            || val.starts_with("//")
            || key.eq_ignore_ascii_case("http")
            || key.eq_ignore_ascii_case("https")
            || key.eq_ignore_ascii_case("mailto")
            || key.len() > 64
        {
            return None;
        }
        parts.push(ExtractedPart {
            label: key.to_owned(),
            value: val.to_owned(),
        });
        if parts.len() > MAX_EXTRACT_PARTS {
            return None;
        }
    }
    if parts.len() < 2 {
        return None;
    }
    Some(StructuredExtraction::LabeledFields(parts))
}

fn parse_delimited_rows(raw: &str, delim: u8) -> Option<Vec<Vec<String>>> {
    let bytes = raw.as_bytes();
    let mut rows: Vec<Vec<String>> = Vec::new();
    let mut row: Vec<String> = Vec::new();
    let mut field = String::new();
    let mut in_quotes = false;
    let mut field_started = false;
    let mut i = 0usize;
    let mut total_cells = 0usize;

    while i < bytes.len() {
        let b = bytes[i];
        if in_quotes {
            if b == b'"' {
                if i + 1 < bytes.len() && bytes[i + 1] == b'"' {
                    field.push('"');
                    i += 2;
                } else {
                    in_quotes = false;
                    i += 1;
                }
            } else {
                let ch = raw[i..].chars().next()?;
                field.push(ch);
                i += ch.len_utf8();
            }
            continue;
        }

        if b == b'"' && !field_started {
            in_quotes = true;
            field_started = true;
            i += 1;
        } else if b == delim {
            row.push(std::mem::take(&mut field));
            if row.len() >= MAX_EXTRACT_COLUMNS {
                return None;
            }
            total_cells += 1;
            if total_cells > MAX_EXTRACT_PARTS {
                return None;
            }
            field_started = false;
            i += 1;
        } else if b == b'\r' || b == b'\n' {
            if b == b'\r' && i + 1 < bytes.len() && bytes[i + 1] == b'\n' {
                i += 2;
            } else {
                i += 1;
            }
            if !row.is_empty() || !field.is_empty() || field_started {
                row.push(std::mem::take(&mut field));
                total_cells += 1;
                if total_cells > MAX_EXTRACT_PARTS {
                    return None;
                }
                rows.push(std::mem::take(&mut row));
                field_started = false;
            }
        } else {
            let ch = raw[i..].chars().next()?;
            field.push(ch);
            field_started = true;
            i += ch.len_utf8();
        }
    }

    if in_quotes {
        return None; // Incomplete quote rejected.
    }
    if !row.is_empty() || !field.is_empty() || field_started {
        row.push(field);
        total_cells += 1;
        if total_cells > MAX_EXTRACT_PARTS {
            return None;
        }
        rows.push(row);
    }

    if rows.len() < 2 {
        return None;
    }
    let width = rows[0].len();
    if !(2..=MAX_EXTRACT_COLUMNS).contains(&width) {
        return None;
    }
    if rows.iter().any(|r| r.len() != width) {
        return None; // Ragged rows rejected.
    }
    Some(rows)
}

fn parse_unambiguous_table(raw: &str) -> Option<StructuredExtraction> {
    let mut matches: Vec<Vec<Vec<String>>> = Vec::new();
    for delim in *b"\t,;" {
        if let Some(rows) = parse_delimited_rows(raw, delim) {
            matches.push(rows);
        }
    }
    // Require exactly one unambiguous delimiter match.
    if matches.len() != 1 {
        return None;
    }
    let rows = matches.pop()?;
    let width = rows[0].len();
    let headers: Vec<String> = rows[0]
        .iter()
        .enumerate()
        .map(|(idx, h)| {
            let t = h.trim();
            if t.is_empty() {
                format!("Column {}", idx + 1)
            } else {
                t.to_owned()
            }
        })
        .collect();
    let mut columns = Vec::with_capacity(width);
    for col in 0..width {
        let joined = rows[1..]
            .iter()
            .map(|r| r[col].trim())
            .collect::<Vec<_>>()
            .join("\n");
        columns.push(joined);
    }
    Some(StructuredExtraction::TableColumns { headers, columns })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_indonesian_labeled_fields_with_blank_lines_and_duplicate_labels() {
        let input = "Nama: Budi Santoso\n\nNo. HP: 0812-3456-7890\nNama: Siti Aminah\nAlamat: Jl. Sudirman No. 10\n";
        let Some(StructuredExtraction::LabeledFields(fields)) = extract_structured_parts(input)
        else {
            panic!("expected LabeledFields");
        };
        assert_eq!(fields.len(), 4);
        assert_eq!(fields[0].label, "Nama");
        assert_eq!(fields[0].value, "Budi Santoso");
        assert_eq!(fields[2].label, "Nama");
        assert_eq!(fields[2].value, "Siti Aminah");
    }

    #[test]
    fn extracts_csv_table_preserving_quoted_commas_and_newlines() {
        let csv = "Nama,Alamat,Kota\r\n\"Budi, S.Kom\",\"Jl. Merdeka\nBlok A\",Jakarta\r\nSiti,\"Jl. \"\"Diponegoro\"\"\",Bandung";
        let Some(StructuredExtraction::TableColumns { headers, columns }) =
            extract_structured_parts(csv)
        else {
            panic!("expected TableColumns");
        };
        assert_eq!(headers, vec!["Nama", "Alamat", "Kota"]);
        assert_eq!(columns[0], "Budi, S.Kom\nSiti");
        assert_eq!(columns[1], "Jl. Merdeka\nBlok A\nJl. \"Diponegoro\"");
        assert_eq!(columns[2], "Jakarta\nBandung");
    }

    #[test]
    fn rejects_ragged_tables_incomplete_quotes_and_urls() {
        assert_eq!(extract_structured_parts("a,b\nc,d,e"), None);
        assert_eq!(extract_structured_parts("a,b\n\"unclosed,d"), None);
        assert_eq!(
            extract_structured_parts("https://example.com\nhttps://rust-lang.org"),
            None
        );
        assert_eq!(extract_structured_parts("Single: Line"), None);
    }

    #[test]
    fn ac30_5_corpus_handles_unicode_bounds_ambiguity_and_semicolon_tables() {
        // Unicode/emoji labels and values stay intact.
        let uni = "Nama: Budi 🚀\nCatatan: 東京 / Jakarta\nTotal: Rp 150.000\n";
        let Some(StructuredExtraction::LabeledFields(fields)) = extract_structured_parts(uni)
        else {
            panic!("expected LabeledFields for unicode");
        };
        assert_eq!(fields[0].value, "Budi 🚀");
        assert_eq!(fields[1].value, "東京 / Jakarta");

        // Semicolon CSV with empty header gets safe fallback label.
        let semi = ";Kota;Total\n1;Bandung;50000\n2;Surabaya;75000";
        let Some(StructuredExtraction::TableColumns { headers, columns }) =
            extract_structured_parts(semi)
        else {
            panic!("expected TableColumns for semicolon CSV");
        };
        assert_eq!(headers, vec!["Column 1", "Kota", "Total"]);
        assert_eq!(columns[1], "Bandung\nSurabaya");

        // Ambiguous mixed delimiter (both comma and semicolon match rectangularly) falls back to None.
        assert_eq!(extract_structured_parts("a,b;c,d\n1,2;3,4"), None);

        // Over-limit input rejected without allocation/panic.
        let huge = "a: b\n".repeat((MAX_EXTRACT_INPUT_BYTES / 5) + 10);
        assert_eq!(extract_structured_parts(&huge), None);

        // Ambiguous prose with colons / single URL scheme falls back to None.
        assert_eq!(
            extract_structured_parts("mailto:a@b.com\nmailto:c@d.com"),
            None
        );
    }
}
