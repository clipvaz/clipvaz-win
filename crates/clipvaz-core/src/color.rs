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
}
