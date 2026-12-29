//! Pure RGB/HEX/HSL color parsing and conversion helpers shared across core and UI.

/// Strictly parses `#RGB` or `#RRGGBB` into `0xRRGGBB`, rejecting sign prefixes like `#+12345`.
pub fn parse_hex_rgb(raw: &str) -> Option<u32> {
    let hex = raw.trim().strip_prefix('#')?;
    if !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    match hex.len() {
        3 => {
            let r = u32::from_str_radix(&hex[0..1], 16).ok()?;
            let g = u32::from_str_radix(&hex[1..2], 16).ok()?;
            let b = u32::from_str_radix(&hex[2..3], 16).ok()?;
            Some(((r * 17) << 16) | ((g * 17) << 8) | (b * 17))
        }
        6 => u32::from_str_radix(hex, 16).ok(),
        _ => None,
    }
}

/// Converts `0xRRGGBB` to unrounded HSL `(h_deg: 0..360, s: 0..1, l: 0..1)` in `f64`.
pub fn rgb_to_hsl_f64(rgb: u32) -> (f64, f64, f64) {
    let r = ((rgb >> 16) & 0xFF) as f64 / 255.0;
    let g = ((rgb >> 8) & 0xFF) as f64 / 255.0;
    let b = (rgb & 0xFF) as f64 / 255.0;
    let max = r.max(g).max(b);
    let min = r.min(g).min(b);
    let l = (max + min) * 0.5;
    let d = max - min;
    if d.abs() < 1e-6 {
        return (0.0, 0.0, l);
    }
    let s = if l > 0.5 {
        d / (2.0 - max - min)
    } else {
        d / (max + min)
    };
    let h = if (max - r).abs() < 1e-6 {
        ((g - b) / d + if g < b { 6.0 } else { 0.0 }) * 60.0
    } else if (max - g).abs() < 1e-6 {
        ((b - r) / d + 2.0) * 60.0
    } else {
        ((r - g) / d + 4.0) * 60.0
    };
    (h, s, l)
}

/// Converts `0xRRGGBB` to rounded integer HSL `(hue_deg: 0..360, sat_pct: 0..=100, lit_pct: 0..=100)`.
pub fn rgb_to_hsl_tuple(rgb: u32) -> (u16, u8, u8) {
    let (h, s, l) = rgb_to_hsl_f64(rgb);
    (
        h.round().rem_euclid(360.0) as u16,
        (s * 100.0).round() as u8,
        (l * 100.0).round() as u8,
    )
}

/// Converts HSL (`h_deg: 0..360`, `s: 0..1`, `l: 0..1`) into `(r, g, b)` bytes.
pub fn hsl_to_rgb_bytes(h_deg: f64, s: f64, l: f64) -> (u8, u8, u8) {
    let h = ((h_deg % 360.0) + 360.0) % 360.0;
    let s = s.clamp(0.0, 1.0);
    let l = l.clamp(0.0, 1.0);
    let c = (1.0 - (2.0 * l - 1.0).abs()) * s;
    let x = c * (1.0 - ((h / 60.0) % 2.0 - 1.0).abs());
    let m = l - c / 2.0;
    let (r1, g1, b1) = if h < 60.0 {
        (c, x, 0.0)
    } else if h < 120.0 {
        (x, c, 0.0)
    } else if h < 180.0 {
        (0.0, c, x)
    } else if h < 240.0 {
        (0.0, x, c)
    } else if h < 300.0 {
        (x, 0.0, c)
    } else {
        (c, 0.0, x)
    };
    (
        ((r1 + m).clamp(0.0, 1.0) * 255.0).round() as u8,
        ((g1 + m).clamp(0.0, 1.0) * 255.0).round() as u8,
        ((b1 + m).clamp(0.0, 1.0) * 255.0).round() as u8,
    )
}

/// Converts HSL (`h_deg: 0..360`, `s: 0..1`, `l: 0..1`) into `0xRRGGBB`.
pub fn hsl_to_rgb_u32(h_deg: f64, s: f64, l: f64) -> u32 {
    let (r, g, b) = hsl_to_rgb_bytes(h_deg, s, l);
    (u32::from(r) << 16) | (u32::from(g) << 8) | u32::from(b)
}

/// Computes WCAG 2.1 relative luminance (`0.0..=1.0`) for an sRGB `(r, g, b)` triple.
pub fn relative_luminance(r: u8, g: u8, b: u8) -> f64 {
    fn channel(v: u8) -> f64 {
        let s = f64::from(v) / 255.0;
        if s <= 0.04045 {
            s / 12.92
        } else {
            ((s + 0.055) / 1.055).powf(2.4)
        }
    }
    0.2126 * channel(r) + 0.7152 * channel(g) + 0.0722 * channel(b)
}

/// Returns the canonical WCAG 2.1 contrast grade label (`AAA`, `AA`, `AA Large`, `Fail`).
pub const fn wcag_grade(ratio: f64) -> &'static str {
    if ratio >= 7.0 {
        "AAA"
    } else if ratio >= 4.5 {
        "AA"
    } else if ratio >= 3.0 {
        "AA Large"
    } else {
        "Fail"
    }
}

/// Returns the compact WCAG 2.1 badge grade for tight UI pills (`AAA`, `AA+`, `AA L`, `Low`).
pub const fn wcag_grade_short(ratio: f64) -> &'static str {
    if ratio >= 7.0 {
        "AAA"
    } else if ratio >= 4.5 {
        "AA+"
    } else if ratio >= 3.0 {
        "AA L"
    } else {
        "Low"
    }
}

/// Parses any common CSS/design color format (`#RGB`, `#RRGGBB`, `#RRGGBBAA`,
/// `rgb()`, `rgba()`, `hsl()`, `hsla()`, `oklch()`, or CSS declarations like `color: #2563EB;`)
/// into `0xRRGGBB`.
pub fn parse_any_color_rgb(raw: &str) -> Option<u32> {
    let mut s = raw.trim().trim_end_matches(';').trim();
    if s.is_empty() || s.len() > 120 || s.contains('\n') {
        return None;
    }
    // Support CSS color property declarations like `color: #2563EB` or `--accent: rgb(37, 99, 235)`
    if let Some((prop, val)) = s.split_once(':')
        && !prop.contains(' ')
        && !prop.starts_with("http")
        && !val.trim().is_empty()
    {
        let pl = prop.trim().to_ascii_lowercase();
        let is_css_prop = pl.starts_with("--")
            || matches!(
                pl.as_str(),
                "color"
                    | "background"
                    | "background-color"
                    | "border-color"
                    | "outline-color"
                    | "fill"
                    | "stroke"
                    | "accent-color"
                    | "caret-color"
                    | "text-decoration-color"
                    | "stop-color"
            );
        if !is_css_prop {
            return None;
        }
        s = val.trim().trim_end_matches(';').trim();
    }
    // Support `#RRGGBB` followed by a short label like `#2563EB Primary Accent`
    // (skip 3-digit `#RGB` with trailing prose to avoid `#123 Main Street` / `#bed time`).
    if s.starts_with('#')
        && let Some((first, _)) = s.split_once(char::is_whitespace)
    {
        if first.len() != 7 && first.len() != 9 {
            return None;
        }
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
            3 => parse_hex_rgb(s),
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
                    if !v.is_finite() {
                        return None;
                    }
                    Some((v.clamp(0.0, 100.0) * 2.55).round() as u8)
                } else {
                    let v: f64 = p.parse().ok()?;
                    if !v.is_finite() {
                        return None;
                    }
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
            if !h.is_finite() || !sat.is_finite() || !lit.is_finite() {
                return None;
            }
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
            if !l_val.is_finite() || !c_val.is_finite() || !h_deg.is_finite() {
                return None;
            }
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
    fn parse_hex_rgb_rejects_sign_prefixes_and_accepts_short_and_long() {
        assert_eq!(parse_hex_rgb("#+12345"), None);
        assert_eq!(parse_hex_rgb("#-12345"), None);
        assert_eq!(parse_hex_rgb("#+ab"), None);
        assert_eq!(parse_hex_rgb("2563eb"), None);
        assert_eq!(parse_hex_rgb("#0fA"), Some(0x00FFAA));
        assert_eq!(parse_hex_rgb(" #2563EB "), Some(0x2563EB));
    }

    #[test]
    fn hsl_roundtrips_primary_and_gray() {
        assert_eq!(rgb_to_hsl_tuple(0xFF0000), (0, 100, 50));
        assert_eq!(rgb_to_hsl_tuple(0x00FF00), (120, 100, 50));
        assert_eq!(rgb_to_hsl_tuple(0x0000FF), (240, 100, 50));
        assert_eq!(rgb_to_hsl_tuple(0x808080), (0, 0, 50));
        assert_eq!(hsl_to_rgb_u32(0.0, 1.0, 0.5), 0xFF0000);
        assert_eq!(hsl_to_rgb_u32(240.0, 1.0, 0.5), 0x0000FF);
    }

    #[test]
    fn relative_luminance_matches_wcag_endpoints() {
        assert!((relative_luminance(0, 0, 0) - 0.0).abs() < 1e-6);
        assert!((relative_luminance(255, 255, 255) - 1.0).abs() < 1e-6);
        assert!(relative_luminance(0, 255, 0) > relative_luminance(255, 0, 0));
    }

    #[test]
    fn parse_any_color_rgb_supports_css_formats_and_declarations() {
        assert_eq!(parse_any_color_rgb("#2563EB"), Some(0x2563EB));
        assert_eq!(parse_any_color_rgb("#0fA"), Some(0x00FFAA));
        assert_eq!(parse_any_color_rgb("#2563EB80"), Some(0x2563EB));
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
        // Reject prose/issue labels and non-finite float values.
        assert_eq!(parse_any_color_rgb("#123 Main Street"), None);
        assert_eq!(parse_any_color_rgb("#bed time story"), None);
        assert_eq!(parse_any_color_rgb("issue: #404"), None);
        assert_eq!(parse_any_color_rgb("PR: #abc"), None);
        assert_eq!(parse_any_color_rgb("rgb(NaN, 0, 0)"), None);
        assert_eq!(parse_any_color_rgb("rgb(inf, 0, 0)"), None);
        assert_eq!(parse_any_color_rgb("hsl(NaN, 50%, 50%)"), None);
        assert_eq!(parse_any_color_rgb("hsl(inf, 50%, 50%)"), None);
        assert_eq!(parse_any_color_rgb("oklch(NaN 0.2 120)"), None);
    }
}
