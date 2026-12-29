//! Pure-Rust, zero-dependency developer transforms, hashes, generators, and budget-bounded
//! Image <-> Base64 Data URI helpers for Clipvaz.

/// Maximum raw image size allowed for Image <-> Base64 Data URI conversion (256 KiB)
/// so clipboard & SQLite stay instant without memory bloat.
pub const MAX_IMAGE_BASE64_RAW_BYTES: usize = 256 * 1024;
/// Maximum Base64 text length accepted when decoding a Base64 image (~384 KiB).
pub const MAX_IMAGE_BASE64_TEXT_BYTES: usize = 384 * 1024;

/// Percent-encodes ANY UTF-8 text per RFC 3986 (keeps `A-Z a-z 0-9 - _ . ~` literal).
pub fn url_encode_any(input: &str) -> String {
    let mut out = String::with_capacity(input.len() + input.len() / 4);
    for &b in input.as_bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push('%');
            out.push(hex_upper(b >> 4));
            out.push(hex_upper(b & 0x0f));
        }
    }
    out
}

/// Percent-decodes ANY text (`+` -> space, `%XX` -> UTF-8 bytes).
pub fn url_decode_any(input: &str) -> Result<String, &'static str> {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0usize;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b'%' if i + 2 < bytes.len() => {
                let hi = from_hex_digit(bytes[i + 1]).ok_or("Invalid %XX escape sequence")?;
                let lo = from_hex_digit(bytes[i + 2]).ok_or("Invalid %XX escape sequence")?;
                out.push((hi << 4) | lo);
                i += 3;
            }
            b'%' => return Err("Truncated %XX escape sequence"),
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8(out).map_err(|_| "Decoded bytes are not valid UTF-8")
}

/// Escapes any raw text into a valid JSON string literal (`"..."`).
pub fn json_string_escape(input: &str) -> String {
    let mut out = String::with_capacity(input.len() + 8);
    out.push('"');
    for ch in input.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\x08' => out.push_str("\\b"),
            '\x0c' => out.push_str("\\f"),
            c if (c as u32) < 0x20 => {
                let v = c as u32;
                out.push_str(&format!("\\u{v:04x}"));
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// Unescapes a JSON string (with or without outer `"..."` quotes).
pub fn json_string_unescape(input: &str) -> Result<String, &'static str> {
    let trimmed = input.trim();
    let inner = if trimmed.len() >= 2 && trimmed.starts_with('"') && trimmed.ends_with('"') {
        &trimmed[1..trimmed.len() - 1]
    } else {
        trimmed
    };
    let mut out = String::with_capacity(inner.len());
    let mut chars = inner.chars();
    while let Some(ch) = chars.next() {
        if ch != '\\' {
            out.push(ch);
            continue;
        }
        match chars.next().ok_or("Dangling backslash in JSON string")? {
            '"' => out.push('"'),
            '\\' => out.push('\\'),
            '/' => out.push('/'),
            'n' => out.push('\n'),
            'r' => out.push('\r'),
            't' => out.push('\t'),
            'b' => out.push('\x08'),
            'f' => out.push('\x0c'),
            'u' => {
                let mut hex = String::with_capacity(4);
                for _ in 0..4 {
                    hex.push(chars.next().ok_or("Truncated \\uXXXX escape")?);
                }
                let code = u32::from_str_radix(&hex, 16).map_err(|_| "Invalid \\uXXXX escape")?;
                let c = char::from_u32(code).ok_or("Invalid Unicode scalar in \\uXXXX")?;
                out.push(c);
            }
            _ => return Err("Unsupported escape sequence in JSON string"),
        }
    }
    Ok(out)
}

/// Pure-Rust FIPS 180-4 SHA-256 streaming hasher (64-byte block buffer, zero allocations).
pub struct Sha256Hasher {
    h: [u32; 8],
    buf: [u8; 64],
    buf_len: usize,
    total_len: u64,
}

impl Sha256Hasher {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
        0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
        0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
        0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
        0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
        0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
        0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
        0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];

    pub const fn new() -> Self {
        Self {
            h: [
                0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
                0x5be0cd19,
            ],
            buf: [0u8; 64],
            buf_len: 0,
            total_len: 0,
        }
    }

    fn compress_block(h: &mut [u32; 8], block: &[u8; 64]) {
        let mut w = [0u32; 64];
        let (words, _) = block.as_chunks::<4>();
        for (i, word) in words.iter().enumerate() {
            w[i] = u32::from_be_bytes(*word);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = *h;
        for (&k_i, &w_i) in Self::K.iter().zip(w.iter()) {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let t1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(k_i)
                .wrapping_add(w_i);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let t2 = s0.wrapping_add(maj);
            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(t1);
            d = c;
            c = b;
            b = a;
            a = t1.wrapping_add(t2);
        }
        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
        h[5] = h[5].wrapping_add(f);
        h[6] = h[6].wrapping_add(g);
        h[7] = h[7].wrapping_add(hh);
    }

    pub fn update(&mut self, mut data: &[u8]) {
        self.total_len = self.total_len.wrapping_add(data.len() as u64);
        if self.buf_len > 0 {
            let need = 64 - self.buf_len;
            let take = need.min(data.len());
            self.buf[self.buf_len..self.buf_len + take].copy_from_slice(&data[..take]);
            self.buf_len += take;
            data = &data[take..];
            if self.buf_len == 64 {
                let blk = self.buf;
                Self::compress_block(&mut self.h, &blk);
                self.buf_len = 0;
            }
        }
        let (blocks, rem) = data.as_chunks::<64>();
        for blk in blocks {
            Self::compress_block(&mut self.h, blk);
        }
        if !rem.is_empty() {
            self.buf[..rem.len()].copy_from_slice(rem);
            self.buf_len = rem.len();
        }
    }

    pub fn finalize_hex(mut self) -> String {
        let bit_len = self.total_len.wrapping_mul(8);
        self.buf[self.buf_len] = 0x80;
        self.buf_len += 1;
        if self.buf_len > 56 {
            self.buf[self.buf_len..64].fill(0);
            let blk = self.buf;
            Self::compress_block(&mut self.h, &blk);
            self.buf_len = 0;
        }
        self.buf[self.buf_len..56].fill(0);
        self.buf[56..64].copy_from_slice(&bit_len.to_be_bytes());
        let blk = self.buf;
        Self::compress_block(&mut self.h, &blk);
        let mut out = String::with_capacity(64);
        for word in self.h {
            out.push_str(&format!("{word:08x}"));
        }
        out
    }
}

impl Default for Sha256Hasher {
    fn default() -> Self {
        Self::new()
    }
}

/// Pure-Rust FIPS 180-4 SHA-256 lowercase hex digest (zero external crates).
pub fn sha256_hex(data: &[u8]) -> String {
    let mut h = Sha256Hasher::new();
    h.update(data);
    h.finalize_hex()
}

/// Pure-Rust RFC 1321 MD5 streaming hasher (checksum verification only — not for passwords).
pub struct Md5Hasher {
    s: [u32; 4],
    buf: [u8; 64],
    buf_len: usize,
    total_len: u64,
}

impl Md5Hasher {
    const SHIFT: [u32; 64] = [
        7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 5, 9, 14, 20, 5, 9, 14, 20, 5,
        9, 14, 20, 5, 9, 14, 20, 4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23, 6, 10,
        15, 21, 6, 10, 15, 21, 6, 10, 15, 21, 6, 10, 15, 21,
    ];
    const K: [u32; 64] = [
        0xd76aa478, 0xe8c7b756, 0x242070db, 0xc1bdceee, 0xf57c0faf, 0x4787c62a, 0xa8304613,
        0xfd469501, 0x698098d8, 0x8b44f7af, 0xffff5bb1, 0x895cd7be, 0x6b901122, 0xfd987193,
        0xa679438e, 0x49b40821, 0xf61e2562, 0xc040b340, 0x265e5a51, 0xe9b6c7aa, 0xd62f105d,
        0x02441453, 0xd8a1e681, 0xe7d3fbc8, 0x21e1cde6, 0xc33707d6, 0xf4d50d87, 0x455a14ed,
        0xa9e3e905, 0xfcefa3f8, 0x676f02d9, 0x8d2a4c8a, 0xfffa3942, 0x8771f681, 0x6d9d6122,
        0xfde5380c, 0xa4beea44, 0x4bdecfa9, 0xf6bb4b60, 0xbebfbc70, 0x289b7ec6, 0xeaa127fa,
        0xd4ef3085, 0x04881d05, 0xd9d4d039, 0xe6db99e5, 0x1fa27cf8, 0xc4ac5665, 0xf4292244,
        0x432aff97, 0xab9423a7, 0xfc93a039, 0x655b59c3, 0x8f0ccc92, 0xffeff47d, 0x85845dd1,
        0x6fa87e4f, 0xfe2ce6e0, 0xa3014314, 0x4e0811a1, 0xf7537e82, 0xbd3af235, 0x2ad7d2bb,
        0xeb86d391,
    ];

    pub const fn new() -> Self {
        Self {
            s: [0x67452301, 0xefcdab89, 0x98badcfe, 0x10325476],
            buf: [0u8; 64],
            buf_len: 0,
            total_len: 0,
        }
    }

    fn compress_block(s: &mut [u32; 4], block: &[u8; 64]) {
        let mut m = [0u32; 16];
        let (words, _) = block.as_chunks::<4>();
        for (i, w) in words.iter().enumerate() {
            m[i] = u32::from_le_bytes(*w);
        }
        let [mut a, mut b, mut c, mut d] = *s;
        for i in 0..64 {
            let (f, g) = match i {
                0..=15 => ((b & c) | ((!b) & d), i),
                16..=31 => ((d & b) | ((!d) & c), (5 * i + 1) % 16),
                32..=47 => (b ^ c ^ d, (3 * i + 5) % 16),
                _ => (c ^ (b | (!d)), (7 * i) % 16),
            };
            let tmp = d;
            d = c;
            c = b;
            let sum = a
                .wrapping_add(f)
                .wrapping_add(Self::K[i])
                .wrapping_add(m[g]);
            b = b.wrapping_add(sum.rotate_left(Self::SHIFT[i]));
            a = tmp;
        }
        s[0] = s[0].wrapping_add(a);
        s[1] = s[1].wrapping_add(b);
        s[2] = s[2].wrapping_add(c);
        s[3] = s[3].wrapping_add(d);
    }

    pub fn update(&mut self, mut data: &[u8]) {
        self.total_len = self.total_len.wrapping_add(data.len() as u64);
        if self.buf_len > 0 {
            let take = (64 - self.buf_len).min(data.len());
            self.buf[self.buf_len..self.buf_len + take].copy_from_slice(&data[..take]);
            self.buf_len += take;
            data = &data[take..];
            if self.buf_len == 64 {
                let blk = self.buf;
                Self::compress_block(&mut self.s, &blk);
                self.buf_len = 0;
            }
        }
        let (blocks, rem) = data.as_chunks::<64>();
        for blk in blocks {
            Self::compress_block(&mut self.s, blk);
        }
        if !rem.is_empty() {
            self.buf[..rem.len()].copy_from_slice(rem);
            self.buf_len = rem.len();
        }
    }

    pub fn finalize_hex(mut self) -> String {
        let bit_len = self.total_len.wrapping_mul(8);
        self.buf[self.buf_len] = 0x80;
        self.buf_len += 1;
        if self.buf_len > 56 {
            self.buf[self.buf_len..64].fill(0);
            let blk = self.buf;
            Self::compress_block(&mut self.s, &blk);
            self.buf_len = 0;
        }
        self.buf[self.buf_len..56].fill(0);
        self.buf[56..64].copy_from_slice(&bit_len.to_le_bytes());
        let blk = self.buf;
        Self::compress_block(&mut self.s, &blk);
        let mut out = String::with_capacity(32);
        for w in self.s {
            for b in w.to_le_bytes() {
                out.push_str(&format!("{b:02x}"));
            }
        }
        out
    }
}

impl Default for Md5Hasher {
    fn default() -> Self {
        Self::new()
    }
}

/// Pure-Rust MD5 lowercase hex digest (for download checksum verification).
pub fn md5_hex(data: &[u8]) -> String {
    let mut h = Md5Hasher::new();
    h.update(data);
    h.finalize_hex()
}

/// Pure-Rust FIPS 180-4 SHA-512 streaming hasher (zero external crates).
pub struct Sha512Hasher {
    state: [u64; 8],
    buf: [u8; 128],
    buf_len: usize,
    total_len: u128,
}

impl Sha512Hasher {
    const H0: [u64; 8] = [
        0x6a09e667f3bcc908,
        0xbb67ae8584caa73b,
        0x3c6ef372fe94f82b,
        0xa54ff53a5f1d36f1,
        0x510e527fade682d1,
        0x9b05688c2b3e6c1f,
        0x1f83d9abfb41bd6b,
        0x5be0cd19137e2179,
    ];

    const K: [u64; 80] = [
        0x428a2f98d728ae22,
        0x7137449123ef65cd,
        0xb5c0fbcfec4d3b2f,
        0xe9b5dba58189dbbc,
        0x3956c25bf348b538,
        0x59f111f1b605d019,
        0x923f82a4af194f9b,
        0xab1c5ed5da6d8118,
        0xd807aa98a3030242,
        0x12835b0145706fbe,
        0x243185be4ee4b28c,
        0x550c7dc3d5ffb4e2,
        0x72be5d74f27b896f,
        0x80deb1fe3b1696b1,
        0x9bdc06a725c71235,
        0xc19bf174cf692694,
        0xe49b69c19ef14ad2,
        0xefbe4786384f25e3,
        0x0fc19dc68b8cd5b5,
        0x240ca1cc77ac9c65,
        0x2de92c6f592b0275,
        0x4a7484aa6ea6e483,
        0x5cb0a9dcbd41fbd4,
        0x76f988da831153b5,
        0x983e5152ee66dfab,
        0xa831c66d2db43210,
        0xb00327c898fb213f,
        0xbf597fc7beef0ee4,
        0xc6e00bf33da88fc2,
        0xd5a79147930aa725,
        0x06ca6351e003826f,
        0x142929670a0e6e70,
        0x27b70a8546d22ffc,
        0x2e1b21385c26c926,
        0x4d2c6dfc5ac42aed,
        0x53380d139d95b3df,
        0x650a73548baf63de,
        0x766a0abb3c77b2a8,
        0x81c2c92e47edaee6,
        0x92722c851482353b,
        0xa2bfe8a14cf10364,
        0xa81a664bbc423001,
        0xc24b8b70d0f89791,
        0xc76c51a30654be30,
        0xd192e819d6ef5218,
        0xd69906245565a910,
        0xf40e35855771202a,
        0x106aa07032bbd1b8,
        0x19a4c116b8d2d0c8,
        0x1e376c085141ab53,
        0x2748774cdf8eeb99,
        0x34b0bcb5e19b48a8,
        0x391c0cb3c5c95a63,
        0x4ed8aa4ae3418acb,
        0x5b9cca4f7763e373,
        0x682e6ff3d6b2b8a3,
        0x748f82ee5defb2fc,
        0x78a5636f43172f60,
        0x84c87814a1f0ab72,
        0x8cc702081a6439ec,
        0x90befffa23631e28,
        0xa4506cebde82bde9,
        0xbef9a3f7b2c67915,
        0xc67178f2e372532b,
        0xca273eceea26619c,
        0xd186b8c721c0c207,
        0xeada7dd6cde0eb1e,
        0xf57d4f7fee6ed178,
        0x06f067aa72176fba,
        0x0a637dc5a2c898a6,
        0x113f9804bef90dae,
        0x1b710b35131c471b,
        0x28db77f523047d84,
        0x32caab7b40c72493,
        0x3c9ebe0a15c9bebc,
        0x431d67c49c100d4c,
        0x4cc5d4becb3e42b6,
        0x597f299cfc657e2a,
        0x5fcb6fab3ad6faec,
        0x6c44198c4a475817,
    ];

    pub fn new() -> Self {
        Self {
            state: Self::H0,
            buf: [0u8; 128],
            buf_len: 0,
            total_len: 0,
        }
    }

    pub fn update(&mut self, mut data: &[u8]) {
        self.total_len = self.total_len.wrapping_add(data.len() as u128);
        if self.buf_len > 0 {
            let take = (128 - self.buf_len).min(data.len());
            self.buf[self.buf_len..self.buf_len + take].copy_from_slice(&data[..take]);
            self.buf_len += take;
            data = &data[take..];
            if self.buf_len == 128 {
                let block = self.buf;
                Self::compress(&mut self.state, &block);
                self.buf_len = 0;
            }
        }
        while data.len() >= 128 {
            let block: [u8; 128] = data[..128].try_into().unwrap_or([0u8; 128]);
            Self::compress(&mut self.state, &block);
            data = &data[128..];
        }
        if !data.is_empty() {
            self.buf[..data.len()].copy_from_slice(data);
            self.buf_len = data.len();
        }
    }

    pub fn finalize_hex(mut self) -> String {
        let bit_len = self.total_len.wrapping_mul(8);
        self.buf[self.buf_len] = 0x80;
        self.buf_len += 1;
        if self.buf_len > 112 {
            self.buf[self.buf_len..].fill(0);
            let block = self.buf;
            Self::compress(&mut self.state, &block);
            self.buf_len = 0;
        }
        self.buf[self.buf_len..112].fill(0);
        self.buf[112..128].copy_from_slice(&bit_len.to_be_bytes());
        let block = self.buf;
        Self::compress(&mut self.state, &block);

        let mut hex = String::with_capacity(128);
        for word in self.state {
            for b in word.to_be_bytes() {
                use std::fmt::Write;
                let _ = write!(hex, "{b:02x}");
            }
        }
        hex
    }

    fn compress(state: &mut [u64; 8], block: &[u8; 128]) {
        let mut w = [0u64; 80];
        for (i, slot) in w.iter_mut().enumerate().take(16) {
            let j = i * 8;
            *slot = u64::from_be_bytes([
                block[j],
                block[j + 1],
                block[j + 2],
                block[j + 3],
                block[j + 4],
                block[j + 5],
                block[j + 6],
                block[j + 7],
            ]);
        }
        for i in 16..80 {
            let s0 = w[i - 15].rotate_right(1) ^ w[i - 15].rotate_right(8) ^ (w[i - 15] >> 7);
            let s1 = w[i - 2].rotate_right(19) ^ w[i - 2].rotate_right(61) ^ (w[i - 2] >> 6);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = *state;
        for (&k_i, &w_i) in Self::K.iter().zip(w.iter()) {
            let big_s1 = e.rotate_right(14) ^ e.rotate_right(18) ^ e.rotate_right(41);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = h
                .wrapping_add(big_s1)
                .wrapping_add(ch)
                .wrapping_add(k_i)
                .wrapping_add(w_i);
            let big_s0 = a.rotate_right(28) ^ a.rotate_right(34) ^ a.rotate_right(39);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = big_s0.wrapping_add(maj);

            h = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }
        state[0] = state[0].wrapping_add(a);
        state[1] = state[1].wrapping_add(b);
        state[2] = state[2].wrapping_add(c);
        state[3] = state[3].wrapping_add(d);
        state[4] = state[4].wrapping_add(e);
        state[5] = state[5].wrapping_add(f);
        state[6] = state[6].wrapping_add(g);
        state[7] = state[7].wrapping_add(h);
    }
}

impl Default for Sha512Hasher {
    fn default() -> Self {
        Self::new()
    }
}

/// Computes lowercase SHA-512 hex digest using pure Rust (zero external crates).
pub fn sha512_hex(data: &[u8]) -> String {
    let mut h = Sha512Hasher::new();
    h.update(data);
    h.finalize_hex()
}

/// Combined checksums computed in a single streaming pass over a local file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MultiHash {
    pub md5: String,
    pub sha256: String,
    pub sha512: String,
    pub blake3: String,
}

/// Maximum local file size allowed for streaming checksum verification (128 MiB).
pub const MAX_FILE_HASH_BYTES: u64 = 128 * 1024 * 1024;

/// Computes MD5, SHA-256, SHA-512, and BLAKE3 in a single bounded streaming pass (64 KiB buffer).
pub fn compute_reader_hashes_bounded<R: std::io::Read>(
    reader: &mut R,
    max_bytes: u64,
) -> Result<(u64, MultiHash), &'static str> {
    let mut md5 = Md5Hasher::new();
    let mut sha = Sha256Hasher::new();
    let mut sha512 = Sha512Hasher::new();
    let mut blake_buf = Vec::new();
    let mut buf = [0u8; 64 * 1024];
    let mut total: u64 = 0;
    let mut blake_overflow = false;
    loop {
        let n = reader
            .read(&mut buf)
            .map_err(|_| "Failed reading file for checksum")?;
        if n == 0 {
            break;
        }
        total = total.saturating_add(n as u64);
        if total > max_bytes {
            return Err("File exceeds 128 MB checksum budget");
        }
        let chunk = &buf[..n];
        md5.update(chunk);
        sha.update(chunk);
        sha512.update(chunk);
        // Pure-Rust BLAKE3 runs in-memory up to 8 MiB to keep peak RAM strictly bounded.
        if total <= 8 * 1024 * 1024 {
            blake_buf.extend_from_slice(chunk);
        } else {
            blake_overflow = true;
            blake_buf.clear();
            blake_buf.shrink_to_fit();
        }
    }
    let blake3 = if blake_overflow {
        "(>8 MB skipped)".to_owned()
    } else {
        blake3_hex(&blake_buf)
    };
    Ok((
        total,
        MultiHash {
            md5: md5.finalize_hex(),
            sha256: sha.finalize_hex(),
            sha512: sha512.finalize_hex(),
            blake3,
        },
    ))
}

/// Checks if any candidate clipboard text (32-char MD5, 64-char SHA-256/BLAKE3, or 128-char SHA-512 hex) matches `hashes`.
pub fn match_hash_against_candidates<'a>(
    hashes: &MultiHash,
    candidates: impl IntoIterator<Item = &'a str>,
) -> Option<&'static str> {
    for raw in candidates {
        let t = raw.trim();
        if t.len() == 32 && t.bytes().all(|b| b.is_ascii_hexdigit()) {
            if t.eq_ignore_ascii_case(&hashes.md5) {
                return Some("MD5");
            }
        } else if t.len() == 64 && t.bytes().all(|b| b.is_ascii_hexdigit()) {
            if t.eq_ignore_ascii_case(&hashes.sha256) {
                return Some("SHA-256");
            }
            if t.eq_ignore_ascii_case(&hashes.blake3) {
                return Some("BLAKE3");
            }
        } else if t.len() == 128
            && t.bytes().all(|b| b.is_ascii_hexdigit())
            && t.eq_ignore_ascii_case(&hashes.sha512)
        {
            return Some("SHA-512");
        }
    }
    None
}

/// Pure-Rust BLAKE3-256 lowercase hex digest (reference spec, zero external crates).
pub fn blake3_hex(input: &[u8]) -> String {
    const IV: [u32; 8] = [
        0x6A09E667, 0xBB67AE85, 0x3C6EF372, 0xA54FF53A, 0x510E527F, 0x9B05688C, 0x1F83D9AB,
        0x5BE0CD19,
    ];
    const CHUNK_START: u32 = 1 << 0;
    const CHUNK_END: u32 = 1 << 1;
    const PARENT: u32 = 1 << 2;
    const ROOT: u32 = 1 << 3;
    const PERM: [usize; 16] = [2, 6, 3, 10, 7, 0, 4, 13, 1, 11, 12, 5, 9, 14, 15, 8];

    fn g(s: &mut [u32; 16], a: usize, b: usize, c: usize, d: usize, mx: u32, my: u32) {
        s[a] = s[a].wrapping_add(s[b]).wrapping_add(mx);
        s[d] = (s[d] ^ s[a]).rotate_right(16);
        s[c] = s[c].wrapping_add(s[d]);
        s[b] = (s[b] ^ s[c]).rotate_right(12);
        s[a] = s[a].wrapping_add(s[b]).wrapping_add(my);
        s[d] = (s[d] ^ s[a]).rotate_right(8);
        s[c] = s[c].wrapping_add(s[d]);
        s[b] = (s[b] ^ s[c]).rotate_right(7);
    }

    fn compress(
        cv: &[u32; 8],
        block: &[u8; 64],
        counter: u64,
        block_len: u32,
        flags: u32,
    ) -> [u32; 16] {
        let mut m = [0u32; 16];
        let (chunks, _) = block.as_chunks::<4>();
        for (i, c) in chunks.iter().enumerate() {
            m[i] = u32::from_le_bytes(*c);
        }
        let mut s = [
            cv[0],
            cv[1],
            cv[2],
            cv[3],
            cv[4],
            cv[5],
            cv[6],
            cv[7],
            IV[0],
            IV[1],
            IV[2],
            IV[3],
            counter as u32,
            (counter >> 32) as u32,
            block_len,
            flags,
        ];
        for round in 0..7 {
            g(&mut s, 0, 4, 8, 12, m[0], m[1]);
            g(&mut s, 1, 5, 9, 13, m[2], m[3]);
            g(&mut s, 2, 6, 10, 14, m[4], m[5]);
            g(&mut s, 3, 7, 11, 15, m[6], m[7]);
            g(&mut s, 0, 5, 10, 15, m[8], m[9]);
            g(&mut s, 1, 6, 11, 12, m[10], m[11]);
            g(&mut s, 2, 7, 8, 13, m[12], m[13]);
            g(&mut s, 3, 4, 9, 14, m[14], m[15]);
            if round < 6 {
                let mut next = [0u32; 16];
                for (i, &p) in PERM.iter().enumerate() {
                    next[i] = m[p];
                }
                m = next;
            }
        }
        for i in 0..8 {
            s[i] ^= s[i + 8];
            s[i + 8] ^= cv[i];
        }
        s
    }

    fn chunk_cv(chunk: &[u8], counter: u64, is_root: bool) -> [u32; 8] {
        let mut cv = IV;
        if chunk.is_empty() {
            let block = [0u8; 64];
            let flags = CHUNK_START | CHUNK_END | if is_root { ROOT } else { 0 };
            let out = compress(&cv, &block, counter, 0, flags);
            return [
                out[0], out[1], out[2], out[3], out[4], out[5], out[6], out[7],
            ];
        }
        let total_blocks = chunk.len().div_ceil(64);
        for blk_idx in 0..total_blocks {
            let start = blk_idx * 64;
            let end = (start + 64).min(chunk.len());
            let mut block = [0u8; 64];
            block[..end - start].copy_from_slice(&chunk[start..end]);
            let mut flags = 0u32;
            if blk_idx == 0 {
                flags |= CHUNK_START;
            }
            if blk_idx + 1 == total_blocks {
                flags |= CHUNK_END;
                if is_root {
                    flags |= ROOT;
                }
            }
            let out = compress(&cv, &block, counter, (end - start) as u32, flags);
            cv.copy_from_slice(&out[..8]);
        }
        cv
    }

    fn parent_cv(left: &[u32; 8], right: &[u32; 8], is_root: bool) -> [u32; 8] {
        let mut block = [0u8; 64];
        for (i, &w) in left.iter().enumerate() {
            block[i * 4..i * 4 + 4].copy_from_slice(&w.to_le_bytes());
        }
        for (i, &w) in right.iter().enumerate() {
            block[32 + i * 4..32 + i * 4 + 4].copy_from_slice(&w.to_le_bytes());
        }
        let flags = PARENT | if is_root { ROOT } else { 0 };
        let out = compress(&IV, &block, 0, 64, flags);
        [
            out[0], out[1], out[2], out[3], out[4], out[5], out[6], out[7],
        ]
    }

    let digest_words: [u32; 8] = if input.len() <= 1024 {
        chunk_cv(input, 0, true)
    } else {
        let mut stack: Vec<[u32; 8]> = Vec::new();
        let total_chunks = input.len().div_ceil(1024);
        for idx in 0..total_chunks {
            let start = idx * 1024;
            let end = (start + 1024).min(input.len());
            let mut cv = chunk_cv(&input[start..end], idx as u64, false);
            if idx + 1 < total_chunks {
                let mut total = (idx + 1) as u64;
                while (total & 1) == 0 {
                    let Some(left) = stack.pop() else {
                        break;
                    };
                    cv = parent_cv(&left, &cv, false);
                    total >>= 1;
                }
                stack.push(cv);
            } else {
                while let Some(left) = stack.pop() {
                    let is_root = stack.is_empty();
                    cv = parent_cv(&left, &cv, is_root);
                }
                return words_to_le_hex(&cv);
            }
        }
        IV
    };
    words_to_le_hex(&digest_words)
}

fn words_to_le_hex(words: &[u32; 8]) -> String {
    let mut out = String::with_capacity(64);
    for w in words {
        for b in w.to_le_bytes() {
            out.push_str(&format!("{b:02x}"));
        }
    }
    out
}

/// Formats 16 random bytes into an RFC 4122 UUID v4 string.
pub fn format_uuid_v4(mut bytes: [u8; 16]) -> String {
    bytes[6] = (bytes[6] & 0x0f) | 0x40; // version 4
    bytes[8] = (bytes[8] & 0x3f) | 0x80; // variant RFC 4122
    format!(
        "{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        bytes[0],
        bytes[1],
        bytes[2],
        bytes[3],
        bytes[4],
        bytes[5],
        bytes[6],
        bytes[7],
        bytes[8],
        bytes[9],
        bytes[10],
        bytes[11],
        bytes[12],
        bytes[13],
        bytes[14],
        bytes[15]
    )
}

/// Formats UTC epoch seconds as an ISO-8601 string (`YYYY-MM-DDTHH:MM:SSZ`).
pub fn format_timestamp_iso_utc(epoch_secs: u64) -> String {
    let days = (epoch_secs / 86_400) as i64;
    let rem = epoch_secs % 86_400;
    let hour = rem / 3600;
    let min = (rem % 3600) / 60;
    let sec = rem % 60;
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if m <= 2 { y + 1 } else { y };
    format!("{year:04}-{m:02}-{d:02}T{hour:02}:{min:02}:{sec:02}Z")
}

/// Encodes bounded image bytes (`<= 256 KiB`) into a `data:<mime>;base64,...` URI.
pub fn encode_image_data_uri(bytes: &[u8], mime: &str) -> Result<String, &'static str> {
    if bytes.is_empty() {
        return Err("Image is empty");
    }
    if bytes.len() > MAX_IMAGE_BASE64_RAW_BYTES {
        return Err("Image exceeds 256 KiB Base64 budget — use Resize 50% first");
    }
    let b64 = encode_base64_bytes(bytes);
    Ok(format!("data:{mime};base64,{b64}"))
}

/// Fast detector for `data:image/...;base64,...` or raw Base64 PNG/JPEG/WebP/GIF payloads.
pub fn detect_base64_image_ext(raw: &str) -> Option<&'static str> {
    let s = raw.trim();
    if s.len() < 32 || s.len() > MAX_IMAGE_BASE64_TEXT_BYTES {
        return None;
    }
    let lower_prefix: String = s.chars().take(48).collect::<String>().to_ascii_lowercase();
    if lower_prefix.starts_with("data:image/png;base64,") {
        return Some("png");
    }
    if lower_prefix.starts_with("data:image/jpeg;base64,")
        || lower_prefix.starts_with("data:image/jpg;base64,")
    {
        return Some("jpg");
    }
    if lower_prefix.starts_with("data:image/webp;base64,") {
        return Some("webp");
    }
    if lower_prefix.starts_with("data:image/gif;base64,") {
        return Some("gif");
    }
    // Raw Base64 magic prefixes: PNG ("iVBORw0KGgo"), JPEG ("/9j/"), GIF ("R0lGOD"), WebP ("UklGR")
    if s.starts_with("iVBORw0KGgo") {
        return Some("png");
    }
    if s.starts_with("/9j/") {
        return Some("jpg");
    }
    if s.starts_with("R0lGOD") {
        return Some("gif");
    }
    if s.starts_with("UklGR") {
        return Some("webp");
    }
    None
}

/// Decodes a bounded Base64 image (`data:image/...;base64,...` or raw Base64) and verifies image magic.
pub fn decode_base64_image(raw: &str) -> Result<(&'static str, Vec<u8>), &'static str> {
    let s = raw.trim();
    if s.len() > MAX_IMAGE_BASE64_TEXT_BYTES {
        return Err("Base64 image exceeds 256 KiB decoded budget");
    }
    let payload = if let Some(idx) = s.find(";base64,") {
        &s[idx + 8..]
    } else {
        s
    };
    let bytes = decode_base64_bytes(payload)?;
    if bytes.len() > MAX_IMAGE_BASE64_RAW_BYTES {
        return Err("Decoded image exceeds 256 KiB budget");
    }
    let ext = sniff_image_magic(&bytes).ok_or("Base64 payload is not a valid PNG/JPEG/WebP/GIF")?;
    Ok((ext, bytes))
}

fn sniff_image_magic(bytes: &[u8]) -> Option<&'static str> {
    if bytes.len() >= 8 && &bytes[..8] == b"\x89PNG\r\n\x1a\n" {
        Some("png")
    } else if bytes.len() >= 3 && bytes[0] == 0xff && bytes[1] == 0xd8 && bytes[2] == 0xff {
        Some("jpg")
    } else if bytes.len() >= 12 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        Some("webp")
    } else if bytes.len() >= 6 && (&bytes[..6] == b"GIF87a" || &bytes[..6] == b"GIF89a") {
        Some("gif")
    } else {
        None
    }
}

fn encode_base64_bytes(data: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    let (chunks, rem) = data.as_chunks::<3>();
    for c in chunks {
        let n = ((c[0] as u32) << 16) | ((c[1] as u32) << 8) | (c[2] as u32);
        out.push(TABLE[((n >> 18) & 0x3f) as usize] as char);
        out.push(TABLE[((n >> 12) & 0x3f) as usize] as char);
        out.push(TABLE[((n >> 6) & 0x3f) as usize] as char);
        out.push(TABLE[(n & 0x3f) as usize] as char);
    }
    if rem.len() == 1 {
        let n = (rem[0] as u32) << 16;
        out.push(TABLE[((n >> 18) & 0x3f) as usize] as char);
        out.push(TABLE[((n >> 12) & 0x3f) as usize] as char);
        out.push_str("==");
    } else if rem.len() == 2 {
        let n = ((rem[0] as u32) << 16) | ((rem[1] as u32) << 8);
        out.push(TABLE[((n >> 18) & 0x3f) as usize] as char);
        out.push(TABLE[((n >> 12) & 0x3f) as usize] as char);
        out.push(TABLE[((n >> 6) & 0x3f) as usize] as char);
        out.push('=');
    }
    out
}

pub fn decode_base64_bytes(input: &str) -> Result<Vec<u8>, &'static str> {
    let mut out = Vec::with_capacity(input.len() * 3 / 4);
    let mut buf: u32 = 0;
    let mut bits: u8 = 0;
    for b in input.bytes() {
        if b.is_ascii_whitespace() || b == b'=' {
            continue;
        }
        let val = match b {
            b'A'..=b'Z' => b - b'A',
            b'a'..=b'z' => b - b'a' + 26,
            b'0'..=b'9' => b - b'0' + 52,
            b'+' | b'-' => 62,
            b'/' | b'_' => 63,
            _ => return Err("Invalid Base64 character"),
        };
        buf = (buf << 6) | (val as u32);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push(((buf >> bits) & 0xff) as u8);
        }
    }
    if out.is_empty() {
        return Err("Empty Base64 payload");
    }
    Ok(out)
}

fn hex_upper(nibble: u8) -> char {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    HEX[(nibble & 0x0f) as usize] as char
}

fn from_hex_digit(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn url_encode_decode_and_json_escape_unescape_work_on_arbitrary_text() {
        let raw = "hello world & harga = Rp 10.000 (50%)";
        let enc = url_encode_any(raw);
        assert_eq!(
            enc,
            "hello%20world%20%26%20harga%20%3D%20Rp%2010.000%20%2850%25%29"
        );
        assert_eq!(url_decode_any(&enc).unwrap(), raw);

        let multiline = "line 1\n\"quoted\" \\ path";
        let esc = json_string_escape(multiline);
        assert_eq!(esc, r#""line 1\n\"quoted\" \\ path""#);
        assert_eq!(json_string_unescape(&esc).unwrap(), multiline);
    }

    #[test]
    fn sha256_and_blake3_match_official_test_vectors() {
        assert_eq!(
            sha256_hex(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(
            blake3_hex(b""),
            "af1349b9f5f9a1a6a0404dea36dcc9499bcb25c9adc112b7cc9a93cae41f3262"
        );
        assert_eq!(
            blake3_hex(b"abc"),
            "6437b3ac38465133ffb63b75273a8db548c558465d79db03fd359c6cd5bd9d85"
        );
        // Official RFC 1321 MD5 test vectors + streaming multi-hash + Hash Match
        assert_eq!(md5_hex(b""), "d41d8cd98f00b204e9800998ecf8427e");
        assert_eq!(md5_hex(b"abc"), "900150983cd24fb0d6963f7d28e17f72");
        let mut cursor = std::io::Cursor::new(b"abc".as_slice());
        let (sz, mh) = compute_reader_hashes_bounded(&mut cursor, 1024).unwrap();
        assert_eq!(sz, 3);
        assert_eq!(mh.md5, "900150983cd24fb0d6963f7d28e17f72");
        assert_eq!(
            match_hash_against_candidates(&mh, ["hello", "900150983CD24FB0D6963F7D28E17F72"]),
            Some("MD5")
        );
        assert_eq!(
            match_hash_against_candidates(
                &mh,
                ["ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"]
            ),
            Some("SHA-256")
        );
        // Official FIPS 180-4 SHA-512 test vectors (empty, "abc", multi-block).
        assert_eq!(
            sha512_hex(b""),
            "cf83e1357eefb8bdf1542850d66d8007d620e4050b5715dc83f4a921d36ce9ce47d0d13c5d85f2b0ff8318d2877eec2f63b931bd47417a81a538327af927da3e"
        );
        assert_eq!(
            sha512_hex(b"abc"),
            "ddaf35a193617abacc417349ae20413112e6fa4e89a97ea20a9eeee64b55d39a2192992a274fc1a836ba3c23a3feebbd454d4423643ce80e2a9ac94fa54ca49f"
        );
        assert_eq!(
            sha512_hex(b"abcdefghbcdefghicdefghijdefghijkefghijklfghijklmghijklmnhijklmnoijklmnopjklmnopqklmnopqrlmnopqrsmnopqrstnopqrstu"),
            "8e959b75dae313da8cf4f72814fc143f8f7779c6eb9f7fa17299aeadb6889018501d289e4900f7e4331b99dec4b5433ac7d329eeb6dd26545e96e55b874be909"
        );
        assert_eq!(
            mh.sha512,
            "ddaf35a193617abacc417349ae20413112e6fa4e89a97ea20a9eeee64b55d39a2192992a274fc1a836ba3c23a3feebbd454d4423643ce80e2a9ac94fa54ca49f"
        );
        assert_eq!(
            match_hash_against_candidates(
                &mh,
                [
                    "DDAF35A193617ABACC417349AE20413112E6FA4E89A97EA20A9EEEE64B55D39A2192992A274FC1A836BA3C23A3FEEBBD454D4423643CE80E2A9AC94FA54CA49F"
                ]
            ),
            Some("SHA-512")
        );
        // Multi-chunk BLAKE3 (>4 KiB) exercises parent_cv tree merging without unwrap panics.
        let big = vec![b'x'; 5000];
        assert_eq!(blake3_hex(&big).len(), 64);
        assert_ne!(blake3_hex(&big), blake3_hex(&[]));
        // Oversized stream rejected cleanly.
        let mut big_cursor = std::io::Cursor::new(vec![1u8; 64]);
        assert!(compute_reader_hashes_bounded(&mut big_cursor, 32).is_err());
    }

    #[test]
    fn uuid_v4_timestamp_and_base64_image_budget_enforced() {
        let u = format_uuid_v4([0x12; 16]);
        assert_eq!(u.len(), 36);
        assert_eq!(&u[14..15], "4");
        assert_eq!(
            format_timestamp_iso_utc(1_700_000_000),
            "2023-11-14T22:13:20Z"
        );

        // Valid 1x1 PNG roundtrips cleanly.
        let png: &[u8] = b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDR";
        let uri = encode_image_data_uri(png, "image/png").expect("encode png uri");
        assert!(uri.starts_with("data:image/png;base64,"));
        assert_eq!(detect_base64_image_ext(&uri), Some("png"));
        let (ext, decoded) = decode_base64_image(&uri).expect("decode png uri");
        assert_eq!(ext, "png");
        assert_eq!(decoded, png);

        // Exceeding 256 KiB budget is cleanly rejected.
        let huge = vec![0u8; MAX_IMAGE_BASE64_RAW_BYTES + 1];
        assert!(encode_image_data_uri(&huge, "image/png").is_err());
    }
}
