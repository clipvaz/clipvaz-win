//! Pure-Rust Multi-Select Merge Paste & Live Footer Stats (Sum/Avg + WCAG 2.1 Contrast).

/// Computed live footer summary for a multi-item selection.
#[derive(Debug, Clone, PartialEq)]
pub enum SelectionStats {
    Numbers {
        count: usize,
        sum: f64,
        avg: f64,
        currency_rp: bool,
    },
    WcagContrast {
        ratio: f64,
        grade: &'static str,
        hex_a: String,
        hex_b: String,
    },
}

/// Computes live footer statistics for 2+ selected clip texts.
/// - Exactly 2 valid colors (`#HEX` / `rgb()` / `hsl()`) → WCAG 2.1 contrast ratio & grade.
/// - 2+ numeric / currency values → Count, Sum, and Average.
pub fn compute_selection_stats(items: &[&str]) -> Option<SelectionStats> {
    if items.len() < 2 {
        return None;
    }

    if items.len() == 2
        && let (Some(a), Some(b)) = (parse_color_rgb(items[0]), parse_color_rgb(items[1]))
    {
        let ratio = wcag_contrast_ratio(a, b);
        let grade = if ratio >= 7.0 {
            "AAA"
        } else if ratio >= 4.5 {
            "AA"
        } else if ratio >= 3.0 {
            "AA Large"
        } else {
            "Fail"
        };
        return Some(SelectionStats::WcagContrast {
            ratio,
            grade,
            hex_a: format!("#{:02X}{:02X}{:02X}", a.0, a.1, a.2),
            hex_b: format!("#{:02X}{:02X}{:02X}", b.0, b.1, b.2),
        });
    }

    let mut sum = 0.0_f64;
    let mut currency_rp = false;
    for raw in items {
        let trimmed = raw.trim();
        if trimmed.to_ascii_lowercase().starts_with("rp") {
            currency_rp = true;
        }
        let val = parse_numeric_item(trimmed)?;
        sum += val;
    }
    let count = items.len();
    Some(SelectionStats::Numbers {
        count,
        sum,
        avg: sum / count as f64,
        currency_rp,
    })
}

/// Formats `SelectionStats` into a compact single-line footer label.
pub fn format_selection_stats(stats: &SelectionStats) -> String {
    match stats {
        SelectionStats::Numbers {
            count,
            sum,
            avg,
            currency_rp,
        } => {
            if *currency_rp {
                format!(
                    "{count} selected · Sum Rp {:.0} · Avg Rp {:.0}",
                    sum.round(),
                    avg.round()
                )
            } else if (sum.fract()).abs() < 1e-6 && (avg.fract()).abs() < 1e-6 {
                format!("{count} selected · Sum {:.0} · Avg {:.0}", sum, avg)
            } else {
                format!("{count} selected · Sum {:.2} · Avg {:.2}", sum, avg)
            }
        }
        SelectionStats::WcagContrast {
            ratio,
            grade,
            hex_a,
            hex_b,
        } => format!("Contrast {hex_a} / {hex_b} · {ratio:.2}:1 ({grade})"),
    }
}

/// Merges selected text clips in order using `sep`.
pub fn merge_selected_texts(items: &[&str], sep: &str) -> String {
    items
        .iter()
        .map(|s| s.trim_end_matches(['\r', '\n']))
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join(sep)
}

/// Computes WCAG 2.1 contrast ratio between two sRGB triples (`1.0..=21.0`).
pub fn wcag_contrast_ratio(a: (u8, u8, u8), b: (u8, u8, u8)) -> f64 {
    let la = crate::color::relative_luminance(a.0, a.1, a.2);
    let lb = crate::color::relative_luminance(b.0, b.1, b.2);
    let (hi, lo) = if la >= lb { (la, lb) } else { (lb, la) };
    (hi + 0.05) / (lo + 0.05)
}

fn parse_color_rgb(raw: &str) -> Option<(u8, u8, u8)> {
    let s = raw.trim();
    if let Some(rgb) = crate::color::parse_hex_rgb(s) {
        return Some((
            ((rgb >> 16) & 0xFF) as u8,
            ((rgb >> 8) & 0xFF) as u8,
            (rgb & 0xFF) as u8,
        ));
    }
    let lower = s.to_ascii_lowercase();
    if let Some(inner) = lower.strip_prefix("rgb(").and_then(|x| x.strip_suffix(')')) {
        let parts: Vec<u8> = inner
            .split([',', ' '])
            .filter(|p| !p.is_empty())
            .filter_map(|p| p.parse::<u8>().ok())
            .collect();
        if parts.len() == 3 {
            return Some((parts[0], parts[1], parts[2]));
        }
    }
    None
}

fn parse_numeric_item(raw: &str) -> Option<f64> {
    let mut s = raw.trim();
    if s.is_empty() || s.len() > 32 {
        return None;
    }
    for prefix in ["Rp.", "Rp", "rp.", "rp", "IDR", "idr", "$", "€", "£"] {
        if let Some(rest) = s.strip_prefix(prefix) {
            s = rest.trim();
            break;
        }
    }
    if s.is_empty() {
        return None;
    }
    // Distinguish Indonesian thousands (`150.000`) from decimals (`12.5`).
    let normalized = if s.contains('.') && !s.contains(',') {
        let parts: Vec<&str> = s.split('.').collect();
        if parts.len() >= 2 && parts[1..].iter().all(|p| p.len() == 3) {
            s.replace('.', "")
        } else {
            s.to_owned()
        }
    } else if s.contains(',') && !s.contains('.') {
        let parts: Vec<&str> = s.split(',').collect();
        if parts.len() >= 2 && parts[1..].iter().all(|p| p.len() == 3) {
            s.replace(',', "")
        } else {
            s.replace(',', ".")
        }
    } else if s.contains('.') && s.contains(',') {
        let last_dot = s.rfind('.').unwrap_or(0);
        let last_comma = s.rfind(',').unwrap_or(0);
        if last_comma > last_dot {
            s.replace('.', "").replace(',', ".")
        } else {
            s.replace(',', "")
        }
    } else {
        s.to_owned()
    };
    let val = normalized.parse::<f64>().ok()?;
    if val.is_finite() { Some(val) } else { None }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wcag_contrast_matches_reference_values() {
        let bw = compute_selection_stats(&["#000000", "#FFFFFF"]).expect("bw");
        match bw {
            SelectionStats::WcagContrast { ratio, grade, .. } => {
                assert!((ratio - 21.0).abs() < 0.01);
                assert_eq!(grade, "AAA");
            }
            _ => panic!("expected WCAG contrast"),
        }

        let fail = compute_selection_stats(&["#777777", "#888888"]).expect("fail");
        match fail {
            SelectionStats::WcagContrast { grade, .. } => assert_eq!(grade, "Fail"),
            _ => panic!("expected WCAG contrast"),
        }
    }

    #[test]
    fn numeric_stats_compute_sum_and_avg_with_rp_and_merge() {
        let stats =
            compute_selection_stats(&["Rp 150.000", "Rp 200.000", "Rp 100.000"]).expect("numbers");
        match &stats {
            SelectionStats::Numbers {
                count,
                sum,
                avg,
                currency_rp,
            } => {
                assert_eq!(*count, 3);
                assert!((*sum - 450_000.0).abs() < 0.01);
                assert!((*avg - 150_000.0).abs() < 0.01);
                assert!(*currency_rp);
            }
            _ => panic!("expected numeric stats"),
        }
        let label = format_selection_stats(&stats);
        assert!(label.contains("Sum Rp 450000"));
        assert_eq!(merge_selected_texts(&["a\n", "b", ""], ", "), "a, b");
    }
}
