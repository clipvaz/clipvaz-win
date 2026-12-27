//! Pure-Rust, zero-dependency ISO/IEC 18004 QR Code encoder (Byte Mode, ECC Level L, Versions 1–14).
//! Supports up to 458 UTF-8 bytes offline with zero network calls and zero external crates.

/// Maximum UTF-8 byte length encoded by the offline QR generator (Version 14-L capacity = 458 bytes).
pub const MAX_QR_INPUT_BYTES: usize = 458;

/// Maximum number of distinct URLs rendered simultaneously in the spaced multi-QR view.
pub const MAX_MULTI_QR_LINKS: usize = 6;

/// Extracts unique `http://` / `https://` URLs from `text` in first-seen order (bounded by `max_urls`).
/// Strips surrounding wrappers/punctuation so links inside markdown, prose, or lists scan cleanly.
pub fn extract_unique_urls(text: &str, max_urls: usize) -> Vec<String> {
    if max_urls == 0 {
        return Vec::new();
    }
    let mut urls = Vec::new();
    for raw_tok in text.split_whitespace() {
        let stripped = raw_tok.trim_matches(|c: char| {
            matches!(
                c,
                '(' | ')' | '[' | ']' | '{' | '}' | '<' | '>' | '"' | '\'' | ',' | ';'
            )
        });
        let cleaned = stripped.trim_end_matches(['.', '!', '?', ':']);
        if !(cleaned.starts_with("https://") || cleaned.starts_with("http://")) {
            continue;
        }
        let Some((_, rest)) = cleaned.split_once("://") else {
            continue;
        };
        let host = rest.split(['/', '?', '#']).next().unwrap_or("");
        if host.is_empty() || !host.contains('.') {
            continue;
        }
        if !urls.iter().any(|u: &String| u == cleaned) {
            urls.push(cleaned.to_owned());
            if urls.len() >= max_urls {
                break;
            }
        }
    }
    urls
}

/// Produces a compact UTF-8-safe display label (scheme & `www.` removed) for a QR card caption.
pub fn short_qr_url_label(url: &str, max_chars: usize) -> String {
    let no_scheme = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))
        .unwrap_or(url);
    let no_www = no_scheme.strip_prefix("www.").unwrap_or(no_scheme);
    let no_trail = no_www.trim_end_matches('/');
    let mut iter = no_trail.char_indices();
    if let Some((byte_idx, _)) = iter.nth(max_chars.saturating_sub(1)) {
        let mut out = no_trail[..byte_idx].to_owned();
        out.push('…');
        out
    } else {
        no_trail.to_owned()
    }
}

/// Rendered square QR matrix (`size × size` modules, `true` = dark module, `false` = light module).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QrMatrix {
    pub size: usize,
    pub modules: Vec<bool>,
}

impl QrMatrix {
    #[inline]
    pub fn get(&self, x: usize, y: usize) -> bool {
        self.modules[y * self.size + x]
    }

    #[inline]
    fn set(&mut self, x: usize, y: usize, val: bool) {
        self.modules[y * self.size + x] = val;
    }
}

/// Version table for ECC Level L (Versions 1..=14):
/// `(version, total_codewords, ec_per_block, num_blocks_g1, data_cw_g1, num_blocks_g2, data_cw_g2)`.
const VERSION_L_SPECS: [(usize, usize, usize, usize, usize, usize, usize); 14] = [
    (1, 26, 7, 1, 19, 0, 0),
    (2, 44, 10, 1, 34, 0, 0),
    (3, 70, 15, 1, 55, 0, 0),
    (4, 100, 20, 1, 80, 0, 0),
    (5, 134, 26, 1, 108, 0, 0),
    (6, 172, 18, 2, 68, 0, 0),
    (7, 196, 20, 2, 78, 0, 0),
    (8, 242, 24, 2, 97, 0, 0),
    (9, 292, 30, 2, 116, 0, 0),
    (10, 346, 18, 2, 68, 2, 69),
    (11, 404, 20, 4, 81, 0, 0),
    (12, 466, 24, 2, 92, 2, 93),
    (13, 532, 26, 4, 107, 0, 0),
    (14, 581, 30, 3, 115, 1, 116),
];

/// Alignment pattern center coordinates for Versions 1..=14.
const ALIGNMENT_COORDS: [&[usize]; 14] = [
    &[],
    &[6, 18],
    &[6, 22],
    &[6, 26],
    &[6, 30],
    &[6, 34],
    &[6, 22, 38],
    &[6, 24, 42],
    &[6, 26, 46],
    &[6, 28, 50],
    &[6, 30, 54],
    &[6, 32, 58],
    &[6, 34, 62],
    &[6, 26, 46, 66],
];

/// Precomputed 15-bit BCH format info strings for ECC Level L (`01`), masks `0..=7`, XORed with `0x5412`.
const FORMAT_BITS_L: [u16; 8] = [
    0x77c4, 0x72f3, 0x7daa, 0x789d, 0x662f, 0x6318, 0x6c41, 0x6976,
];

/// Precomputed 18-bit BCH version info strings for Versions 7..=14.
const VERSION_BITS_7_14: [u32; 8] = [
    0x07c94, 0x085bc, 0x09a99, 0x0a4d3, 0x0bbf6, 0x0c762, 0x0d847, 0x0e60d,
];

/// Encodes UTF-8 text into a scannable QR Code matrix (Byte mode, ECC Level L).
/// Rejects empty or oversized (`> 458 bytes`) inputs cleanly without panicking.
pub fn encode_qr_text(text: &str) -> Result<QrMatrix, &'static str> {
    let data = text.as_bytes();
    if data.is_empty() {
        return Err("Cannot generate QR for empty text");
    }
    if data.len() > MAX_QR_INPUT_BYTES {
        return Err("Text exceeds 458-byte offline QR limit");
    }

    // Pick smallest version that fits Byte-mode header + payload.
    let spec = VERSION_L_SPECS
        .iter()
        .copied()
        .find(|&(ver, _, _, g1_b, g1_d, g2_b, g2_d)| {
            let cap_cw = g1_b * g1_d + g2_b * g2_d;
            let count_bits = if ver <= 9 { 8 } else { 16 };
            let needed_bits = 4 + count_bits + data.len() * 8;
            needed_bits <= cap_cw * 8
        })
        .ok_or("Text exceeds QR capacity")?;

    let (ver, _total_cw, ec_len, g1_blocks, g1_data, g2_blocks, g2_data) = spec;
    let total_data_cw = g1_blocks * g1_data + g2_blocks * g2_data;

    // 1. Build Byte-mode data bitstream + pad bytes (`0xEC`, `0x11`).
    let mut bits: Vec<u8> = Vec::with_capacity(total_data_cw * 8);
    push_bits(&mut bits, 0b0100, 4); // Byte mode indicator
    let count_bits = if ver <= 9 { 8 } else { 16 };
    push_bits(&mut bits, data.len() as u32, count_bits);
    for &b in data {
        push_bits(&mut bits, u32::from(b), 8);
    }
    // Terminator (up to 4 zero bits)
    let term = (total_data_cw * 8 - bits.len()).min(4);
    push_bits(&mut bits, 0, term);
    while !bits.len().is_multiple_of(8) {
        bits.push(0);
    }
    let mut data_cw: Vec<u8> = Vec::with_capacity(total_data_cw);
    for chunk in bits.as_chunks::<8>().0 {
        let mut byte = 0u8;
        for &bit in chunk {
            byte = (byte << 1) | bit;
        }
        data_cw.push(byte);
    }
    let mut pad_idx = 0usize;
    while data_cw.len() < total_data_cw {
        data_cw.push(if pad_idx.is_multiple_of(2) {
            0xEC
        } else {
            0x11
        });
        pad_idx += 1;
    }

    // 2. Split into RS blocks, compute Reed-Solomon EC over GF(256) poly 0x11D, and interleave.
    let gen_poly = rs_generator(ec_len);
    let mut blocks_data: Vec<&[u8]> = Vec::with_capacity(g1_blocks + g2_blocks);
    let mut blocks_ec: Vec<Vec<u8>> = Vec::with_capacity(g1_blocks + g2_blocks);
    let mut offset = 0usize;
    for _ in 0..g1_blocks {
        let blk = &data_cw[offset..offset + g1_data];
        blocks_data.push(blk);
        blocks_ec.push(rs_remainder(blk, &gen_poly));
        offset += g1_data;
    }
    for _ in 0..g2_blocks {
        let blk = &data_cw[offset..offset + g2_data];
        blocks_data.push(blk);
        blocks_ec.push(rs_remainder(blk, &gen_poly));
        offset += g2_data;
    }

    let max_data_len = g1_data.max(g2_data);
    let mut interleaved: Vec<u8> = Vec::with_capacity(total_data_cw + ec_len * blocks_data.len());
    for i in 0..max_data_len {
        for blk in &blocks_data {
            if let Some(&b) = blk.get(i) {
                interleaved.push(b);
            }
        }
    }
    for i in 0..ec_len {
        for ec in &blocks_ec {
            interleaved.push(ec[i]);
        }
    }

    // 3. Build function patterns & reserve mask.
    let size = ver * 4 + 17;
    let mut base = QrMatrix {
        size,
        modules: vec![false; size * size],
    };
    let mut is_func = vec![false; size * size];

    draw_finder(&mut base, &mut is_func, 0, 0);
    draw_finder(&mut base, &mut is_func, size - 7, 0);
    draw_finder(&mut base, &mut is_func, 0, size - 7);

    // Timing patterns
    for i in 8..size - 8 {
        let dark = i % 2 == 0;
        base.set(i, 6, dark);
        is_func[6 * size + i] = true;
        base.set(6, i, dark);
        is_func[i * size + 6] = true;
    }

    // Alignment patterns
    let coords = ALIGNMENT_COORDS[ver - 1];
    for &cy in coords {
        for &cx in coords {
            let in_tl = cx < 9 && cy < 9;
            let in_tr = cx > size - 9 && cy < 9;
            let in_bl = cx < 9 && cy > size - 9;
            if !in_tl && !in_tr && !in_bl {
                draw_alignment(&mut base, &mut is_func, cx, cy);
            }
        }
    }

    // Dark module + reserve format info areas
    base.set(8, size - 8, true);
    is_func[(size - 8) * size + 8] = true;
    reserve_format_areas(&mut is_func, size);

    // Version info bits (Versions >= 7)
    if ver >= 7 {
        let vbits = VERSION_BITS_7_14[ver - 7];
        for i in 0..18 {
            let dark = ((vbits >> i) & 1) != 0;
            let a = size - 11 + (i % 3);
            let b = i / 3;
            base.set(a, b, dark);
            is_func[b * size + a] = true;
            base.set(b, a, dark);
            is_func[a * size + b] = true;
        }
    }

    // 4. Place data bits in standard 2-column upward/downward zigzag.
    let mut bit_idx = 0usize;
    let total_bits = interleaved.len() * 8;
    let mut col = size as isize - 1;
    let mut upward = true;
    while col > 0 {
        if col == 6 {
            col -= 1; // skip vertical timing column
        }
        for step in 0..size {
            let y = if upward { size - 1 - step } else { step };
            for dx in 0..2isize {
                let x = (col - dx) as usize;
                if !is_func[y * size + x] {
                    let bit = if bit_idx < total_bits {
                        ((interleaved[bit_idx >> 3] >> (7 - (bit_idx & 7))) & 1) != 0
                    } else {
                        false
                    };
                    bit_idx += 1;
                    base.set(x, y, bit);
                }
            }
        }
        upward = !upward;
        col -= 2;
    }

    // 5. Evaluate masks 0..=7 and pick lowest penalty score.
    let mut best_mat = base.clone();
    let mut best_penalty = u32::MAX;
    for (mask, &fmt_bits) in FORMAT_BITS_L.iter().enumerate() {
        let mut cand = base.clone();
        for y in 0..size {
            for x in 0..size {
                if !is_func[y * size + x] && mask_bit(mask, x, y) {
                    let cur = cand.get(x, y);
                    cand.set(x, y, !cur);
                }
            }
        }
        draw_format_bits(&mut cand, fmt_bits);
        let pen = penalty_score(&cand);
        if pen < best_penalty {
            best_penalty = pen;
            best_mat = cand;
        }
    }

    Ok(best_mat)
}

fn push_bits(out: &mut Vec<u8>, val: u32, count: usize) {
    for i in (0..count).rev() {
        out.push(((val >> i) & 1) as u8);
    }
}

fn gf_mul(mut x: u8, mut y: u8) -> u8 {
    let mut z = 0u8;
    for _ in 0..8 {
        if (y & 1) != 0 {
            z ^= x;
        }
        let hi = (x & 0x80) != 0;
        x <<= 1;
        if hi {
            x ^= 0x1D; // GF(256) primitive polynomial 0x11D
        }
        y >>= 1;
    }
    z
}

fn rs_generator(degree: usize) -> Vec<u8> {
    let mut g = vec![0u8; degree];
    g[degree - 1] = 1;
    let mut root = 1u8;
    for _ in 0..degree {
        for j in 0..degree {
            g[j] = gf_mul(g[j], root);
            if j + 1 < degree {
                g[j] ^= g[j + 1];
            }
        }
        root = gf_mul(root, 2);
    }
    g
}

fn rs_remainder(data: &[u8], gen_poly: &[u8]) -> Vec<u8> {
    let mut rem = vec![0u8; gen_poly.len()];
    for &b in data {
        let factor = b ^ rem[0];
        rem.rotate_left(1);
        rem[gen_poly.len() - 1] = 0;
        for (r, &g) in rem.iter_mut().zip(gen_poly.iter()) {
            *r ^= gf_mul(g, factor);
        }
    }
    rem
}

fn draw_finder(m: &mut QrMatrix, is_func: &mut [bool], ox: usize, oy: usize) {
    let sz = m.size as isize;
    for dy in -1..=7isize {
        for dx in -1..=7isize {
            let x = ox as isize + dx;
            let y = oy as isize + dy;
            if x >= 0 && y >= 0 && x < sz && y < sz {
                let dark = (0..=6).contains(&dx)
                    && (0..=6).contains(&dy)
                    && (dx == 0
                        || dx == 6
                        || dy == 0
                        || dy == 6
                        || ((2..=4).contains(&dx) && (2..=4).contains(&dy)));
                let (ux, uy) = (x as usize, y as usize);
                m.set(ux, uy, dark);
                is_func[uy * m.size + ux] = true;
            }
        }
    }
}

fn draw_alignment(m: &mut QrMatrix, is_func: &mut [bool], cx: usize, cy: usize) {
    for dy in -2..=2isize {
        for dx in -2..=2isize {
            let ux = (cx as isize + dx) as usize;
            let uy = (cy as isize + dy) as usize;
            let dist = dx.abs().max(dy.abs());
            m.set(ux, uy, dist != 1);
            is_func[uy * m.size + ux] = true;
        }
    }
}

fn reserve_format_areas(is_func: &mut [bool], size: usize) {
    for i in 0..=8 {
        if i != 6 {
            is_func[8 * size + i] = true;
            is_func[i * size + 8] = true;
        }
    }
    for i in 0..8 {
        is_func[8 * size + (size - 1 - i)] = true;
    }
    for i in 0..7 {
        is_func[(size - 1 - i) * size + 8] = true;
    }
}

fn draw_format_bits(m: &mut QrMatrix, bits: u16) {
    let sz = m.size;
    // Copy 1 (around top-left finder)
    for i in 0..=5 {
        m.set(8, i, ((bits >> i) & 1) != 0);
    }
    m.set(8, 7, ((bits >> 6) & 1) != 0);
    m.set(8, 8, ((bits >> 7) & 1) != 0);
    m.set(7, 8, ((bits >> 8) & 1) != 0);
    for i in 9..15 {
        m.set(14 - i, 8, ((bits >> i) & 1) != 0);
    }
    // Copy 2 (top-right and bottom-left)
    for i in 0..8 {
        m.set(sz - 1 - i, 8, ((bits >> i) & 1) != 0);
    }
    for i in 8..15 {
        m.set(8, sz - 15 + i, ((bits >> i) & 1) != 0);
    }
}

fn mask_bit(mask: usize, x: usize, y: usize) -> bool {
    match mask {
        0 => (x + y).is_multiple_of(2),
        1 => y.is_multiple_of(2),
        2 => x.is_multiple_of(3),
        3 => (x + y).is_multiple_of(3),
        4 => ((y / 2) + (x / 3)).is_multiple_of(2),
        5 => ((x * y) % 2 + (x * y) % 3) == 0,
        6 => ((x * y) % 2 + (x * y) % 3).is_multiple_of(2),
        _ => ((x + y) % 2 + (x * y) % 3).is_multiple_of(2),
    }
}

fn penalty_score(m: &QrMatrix) -> u32 {
    let sz = m.size;
    let mut score = 0u32;
    // Rule 1: runs of >= 5 same-color modules
    for y in 0..sz {
        let mut run = 1u32;
        for x in 1..sz {
            if m.get(x, y) == m.get(x - 1, y) {
                run += 1;
                if run == 5 {
                    score += 3;
                } else if run > 5 {
                    score += 1;
                }
            } else {
                run = 1;
            }
        }
    }
    for x in 0..sz {
        let mut run = 1u32;
        for y in 1..sz {
            if m.get(x, y) == m.get(x, y - 1) {
                run += 1;
                if run == 5 {
                    score += 3;
                } else if run > 5 {
                    score += 1;
                }
            } else {
                run = 1;
            }
        }
    }
    // Rule 2: 2×2 same-color blocks
    for y in 0..sz - 1 {
        for x in 0..sz - 1 {
            let c = m.get(x, y);
            if m.get(x + 1, y) == c && m.get(x, y + 1) == c && m.get(x + 1, y + 1) == c {
                score += 3;
            }
        }
    }
    score
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_short_and_long_urls_and_rejects_empty_or_oversized() {
        assert!(encode_qr_text("").is_err());
        assert!(encode_qr_text(&"a".repeat(MAX_QR_INPUT_BYTES + 1)).is_err());

        let m1 = encode_qr_text("https://clipvaz.dev").expect("v2 QR");
        assert!(m1.size >= 21 && m1.modules.len() == m1.size * m1.size);
        // Top-left finder corner must be dark.
        assert!(m1.get(0, 0));
        assert!(m1.get(6, 6));
        assert!(!m1.get(1, 1));

        let long_text = "https://clipvaz.dev/share?".to_owned() + &"k=1234567890&".repeat(20);
        let m2 = encode_qr_text(&long_text).expect("multi-block v10+ QR");
        assert!(m2.size >= 45);
    }

    #[test]
    fn extracts_unique_urls_strips_punctuation_and_bounds_count() {
        let text = "Docs: (https://github.com/clipvaz/app), duplicate https://github.com/clipvaz/app. \
                    API: https://api.example.com/v1?x=1; site: http://www.clipvaz.dev/! \
                    Ignore: not-a-url ftp://files.example.com/a";
        let urls = extract_unique_urls(text, MAX_MULTI_QR_LINKS);
        assert_eq!(
            urls,
            vec![
                "https://github.com/clipvaz/app",
                "https://api.example.com/v1?x=1",
                "http://www.clipvaz.dev/",
            ]
        );
        assert_eq!(short_qr_url_label(urls[2].as_str(), 20), "clipvaz.dev");
        assert_eq!(extract_unique_urls(text, 2).len(), 2);
        assert!(extract_unique_urls("plain text without links", 6).is_empty());
    }
}
