//! Pure-Rust OCR layout model, reading-order word selection, and dark-mode preprocessing.
//! Zero Win32, UI, or runtime dependencies.

/// Preferred OCR engine mode configured by the user.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum OcrEngineMode {
    /// Run Fast (built-in) first; automatically fall back to Accurate add-on when installed and needed.
    #[default]
    Auto,
    /// Built-in Windows OCR with dark-mode & upscale preprocessing (0 MB download).
    Fast,
    /// Optional PaddleOCR/MNN add-on for higher accuracy on code, tables, and 100+ languages.
    Accurate,
}

impl OcrEngineMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Fast => "fast",
            Self::Accurate => "accurate",
        }
    }

    pub fn from_str_lossy(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "fast" | "light" => Self::Fast,
            "accurate" | "advanced" | "paddle" => Self::Accurate,
            _ => Self::Auto,
        }
    }

    pub fn short_label(self) -> &'static str {
        match self {
            Self::Auto => "Auto",
            Self::Fast => "Fast",
            Self::Accurate => "Accurate",
        }
    }
}

/// Bounding rectangle normalized to `[0.0, 1.0]` relative to source image dimensions.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct NormRect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl NormRect {
    /// Converts pixel coordinates into clamped normalized coordinates `[0.0, 1.0]`.
    pub fn from_px(x: f32, y: f32, w: f32, h: f32, img_w: u32, img_h: u32) -> Self {
        if img_w == 0 || img_h == 0 {
            return Self {
                x: 0.0,
                y: 0.0,
                w: 0.0,
                h: 0.0,
            };
        }
        let iw = img_w as f32;
        let ih = img_h as f32;
        let nx = (x / iw).clamp(0.0, 1.0);
        let ny = (y / ih).clamp(0.0, 1.0);
        let nw = (w / iw).clamp(0.0, 1.0 - nx);
        let nh = (h / ih).clamp(0.0, 1.0 - ny);
        Self {
            x: nx,
            y: ny,
            w: nw,
            h: nh,
        }
    }

    pub fn right(self) -> f32 {
        (self.x + self.w).min(1.0)
    }

    pub fn bottom(self) -> f32 {
        (self.y + self.h).min(1.0)
    }

    pub fn center(self) -> (f32, f32) {
        (self.x + self.w * 0.5, self.y + self.h * 0.5)
    }

    pub fn contains_padded(self, nx: f32, ny: f32, pad_x: f32, pad_y: f32) -> bool {
        nx >= (self.x - pad_x)
            && nx <= (self.right() + pad_x)
            && ny >= (self.y - pad_y)
            && ny <= (self.bottom() + pad_y)
    }

    pub fn union(self, other: Self) -> Self {
        let x0 = self.x.min(other.x);
        let y0 = self.y.min(other.y);
        let x1 = self.right().max(other.right());
        let y1 = self.bottom().max(other.bottom());
        Self {
            x: x0,
            y: y0,
            w: (x1 - x0).max(0.0),
            h: (y1 - y0).max(0.0),
        }
    }
}

/// Single recognized word with normalized bounding box.
#[derive(Debug, Clone, PartialEq)]
pub struct OcrWord {
    pub text: String,
    pub rect: NormRect,
}

/// Recognized line composed of ordered words and their enclosing box.
#[derive(Debug, Clone, PartialEq)]
pub struct OcrLine {
    pub words: Vec<OcrWord>,
    pub rect: NormRect,
}

impl OcrLine {
    pub fn from_words(words: Vec<OcrWord>) -> Option<Self> {
        let first = words.first()?;
        let mut rect = first.rect;
        for w in &words[1..] {
            rect = rect.union(w.rect);
        }
        Some(Self { words, rect })
    }

    pub fn text(&self) -> String {
        join_ocr_words(&self.words)
    }
}

/// Structured OCR output for an image.
#[derive(Debug, Clone, PartialEq)]
pub struct OcrDocument {
    pub lines: Vec<OcrLine>,
    pub engine_used: OcrEngineMode,
    pub fallback_used: bool,
    pub image_width: u32,
    pub image_height: u32,
}

impl OcrDocument {
    pub fn is_empty(&self) -> bool {
        self.lines.iter().all(|l| l.words.is_empty())
    }

    pub fn word_count(&self) -> usize {
        self.lines.iter().map(|l| l.words.len()).sum()
    }
}

/// Reading-order word coordinate inside an `OcrDocument`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct WordIndex {
    pub line: usize,
    pub word: usize,
}

/// Locates the word directly under `(nx, ny)` or the nearest word on the closest line.
pub fn nearest_word_at(doc: &OcrDocument, nx: f32, ny: f32) -> Option<WordIndex> {
    if doc.is_empty() {
        return None;
    }
    // 1. Direct hit with slight touch/cursor padding.
    for (li, line) in doc.lines.iter().enumerate() {
        for (wi, word) in line.words.iter().enumerate() {
            if word.rect.contains_padded(nx, ny, 0.008, 0.008) {
                return Some(WordIndex { line: li, word: wi });
            }
        }
    }
    // 2. Nearest word weighted heavier vertically so horizontal drags stay on the intended line.
    let mut best: Option<(f32, WordIndex)> = None;
    for (li, line) in doc.lines.iter().enumerate() {
        for (wi, word) in line.words.iter().enumerate() {
            let (cx, cy) = word.rect.center();
            let dx = nx - cx;
            let dy = (ny - cy) * 2.5;
            let d2 = dx * dx + dy * dy;
            if best.is_none_or(|(bd, _)| d2 < bd) {
                best = Some((d2, WordIndex { line: li, word: wi }));
            }
        }
    }
    best.map(|(_, idx)| idx)
}

/// Computes all words in reading order between two normalized drag points `(a, b)`.
pub fn select_words_between(
    doc: &OcrDocument,
    anchor: (f32, f32),
    current: (f32, f32),
) -> Vec<WordIndex> {
    let Some(a) = nearest_word_at(doc, anchor.0, anchor.1) else {
        return Vec::new();
    };
    let Some(b) = nearest_word_at(doc, current.0, current.1) else {
        return Vec::new();
    };
    let (start, end) = if a <= b { (a, b) } else { (b, a) };
    let mut out = Vec::new();
    for (li, line) in doc.lines.iter().enumerate() {
        if li < start.line || li > end.line {
            continue;
        }
        let w_start = if li == start.line { start.word } else { 0 };
        let w_end = if li == end.line {
            end.word.min(line.words.len().saturating_sub(1))
        } else {
            line.words.len().saturating_sub(1)
        };
        if w_start <= w_end && !line.words.is_empty() {
            for wi in w_start..=w_end {
                out.push(WordIndex { line: li, word: wi });
            }
        }
    }
    out
}

/// Joins selected words into clean text preserving line breaks across lines.
pub fn extract_selected_text(doc: &OcrDocument, selected: &[WordIndex]) -> String {
    if selected.is_empty() {
        return String::new();
    }
    let mut sorted = selected.to_vec();
    sorted.sort_unstable();
    sorted.dedup();
    let mut out = String::new();
    let mut prev_line: Option<usize> = None;
    for idx in sorted {
        let Some(word) = doc.lines.get(idx.line).and_then(|l| l.words.get(idx.word)) else {
            continue;
        };
        if let Some(pl) = prev_line {
            if pl != idx.line {
                out.push('\n');
            } else {
                out.push(' ');
            }
        }
        out.push_str(&word.text);
        prev_line = Some(idx.line);
    }
    out
}

/// Extracts all text from an `OcrDocument`, preserving line breaks and paragraph gaps.
pub fn extract_all_text(doc: &OcrDocument) -> String {
    if doc.lines.is_empty() {
        return String::new();
    }
    let avg_h = {
        let sum: f32 = doc.lines.iter().map(|l| l.rect.h).sum();
        (sum / doc.lines.len().max(1) as f32).max(0.01)
    };
    let mut out = String::new();
    let mut prev_bottom: Option<f32> = None;
    for line in &doc.lines {
        let txt = line.text();
        if txt.is_empty() {
            continue;
        }
        if let Some(pb) = prev_bottom {
            let gap = line.rect.y - pb;
            if gap > avg_h * 1.15 {
                out.push_str("\n\n");
            } else {
                out.push('\n');
            }
        }
        out.push_str(&txt);
        prev_bottom = Some(line.rect.bottom());
    }
    out
}

/// Returns `true` when `c` is a CJK, Hiragana, Katakana, Hangul, or full-width CJK punctuation char.
pub fn is_cjk_char(c: char) -> bool {
    matches!(
        c as u32,
        0x3000..=0x303F // CJK Symbols and Punctuation
            | 0x3040..=0x30FF // Hiragana + Katakana
            | 0x3400..=0x4DBF // CJK Ext A
            | 0x4E00..=0x9FFF // CJK Unified
            | 0xAC00..=0xD7AF // Hangul Syllables
            | 0xF900..=0xFAFF // CJK Compatibility
            | 0xFF00..=0xFFEF // Halfwidth and Fullwidth Forms
    )
}

fn push_ocr_chunk(out: &mut String, chunk: &str) {
    let t = chunk.trim();
    if t.is_empty() {
        return;
    }
    if !out.is_empty() {
        let prev_cjk = out.chars().last().is_some_and(is_cjk_char);
        let next_cjk = t.chars().next().is_some_and(is_cjk_char);
        if !(prev_cjk && next_cjk) {
            out.push(' ');
        }
    }
    out.push_str(t);
}

/// Joins OCR words using spaces for Latin/alphabetic text or no separator between CJK glyphs.
pub fn join_ocr_words(words: &[OcrWord]) -> String {
    let mut out = String::new();
    for word in words {
        push_ocr_chunk(&mut out, &word.text);
    }
    out
}

/// Collapses all OCR lines into a single clean line with normalized whitespace (CJK-aware).
pub fn extract_single_line_text(doc: &OcrDocument) -> String {
    let mut out = String::new();
    for line in &doc.lines {
        let joined = join_ocr_words(&line.words);
        push_ocr_chunk(&mut out, &joined);
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Reconstructs tabular OCR output as TSV (`\t` columns, `\n` rows) by clustering
/// inset word/cell bounds into horizontal rows and vertical columns (PowerOCR pattern).
pub fn extract_table_tsv(doc: &OcrDocument) -> String {
    // Group adjacent words within the same OCR line (small horizontal gap <= 0.65 * line height)
    // into cohesive cell boxes so headers like "Unit Price" stay in one column.
    let mut cells: Vec<OcrWord> = Vec::new();
    for line in &doc.lines {
        let max_gap = (line.rect.h * 0.65).max(0.004);
        let mut sorted: Vec<&OcrWord> = line
            .words
            .iter()
            .filter(|w| !w.text.trim().is_empty())
            .collect();
        sorted.sort_by(|a, b| a.rect.x.total_cmp(&b.rect.x));
        let mut cur: Option<OcrWord> = None;
        for w in sorted {
            if let Some(ref mut prev) = cur
                && (w.rect.x - prev.rect.right()) <= max_gap
            {
                push_ocr_chunk(&mut prev.text, &w.text);
                prev.rect = prev.rect.union(w.rect);
            } else {
                if let Some(done) = cur.take() {
                    cells.push(done);
                }
                cur = Some(w.clone());
            }
        }
        if let Some(done) = cur {
            cells.push(done);
        }
    }
    if cells.is_empty() {
        return String::new();
    }

    let min_dim_x = if doc.image_width > 0 {
        10.0 / doc.image_width as f32
    } else {
        0.01
    };
    let inset_x = if doc.image_width > 0 {
        3.0 / doc.image_width as f32
    } else {
        0.002
    };
    let min_dim_y = if doc.image_height > 0 {
        10.0 / doc.image_height as f32
    } else {
        0.01
    };
    let inset_y = if doc.image_height > 0 {
        3.0 / doc.image_height as f32
    } else {
        0.002
    };

    let inset_interval = |start: f32, size: f32, min_d: f32, ins: f32| -> (f32, f32) {
        if size > min_d {
            (start + ins, (start + size - ins).max(start + ins))
        } else {
            (start, start + size)
        }
    };

    let merge_intervals = |mut spans: Vec<(f32, f32)>| -> Vec<(f32, f32)> {
        spans.sort_by(|a, b| a.0.total_cmp(&b.0));
        let mut merged: Vec<(f32, f32)> = Vec::new();
        for (s, e) in spans {
            if let Some(last) = merged.last_mut()
                && s <= last.1
            {
                last.1 = last.1.max(e);
            } else {
                merged.push((s, e));
            }
        }
        merged
    };

    let row_bands = merge_intervals(
        cells
            .iter()
            .map(|c| inset_interval(c.rect.y, c.rect.h, min_dim_y, inset_y))
            .collect(),
    );
    let col_bands = merge_intervals(
        cells
            .iter()
            .map(|c| inset_interval(c.rect.x, c.rect.w, min_dim_x, inset_x))
            .collect(),
    );

    let best_band = |bands: &[(f32, f32)], s: f32, e: f32| -> usize {
        let mut best_i = 0usize;
        let mut best_ov = -1.0f32;
        for (i, &(bs, be)) in bands.iter().enumerate() {
            let ov = (e.min(be) - s.max(bs)).max(0.0);
            if ov > best_ov {
                best_ov = ov;
                best_i = i;
            }
        }
        best_i
    };

    let mut grid: Vec<Vec<Vec<&OcrWord>>> =
        vec![vec![Vec::new(); col_bands.len()]; row_bands.len()];
    for cell in &cells {
        let r = best_band(&row_bands, cell.rect.y, cell.rect.bottom());
        let c = best_band(&col_bands, cell.rect.x, cell.rect.right());
        grid[r][c].push(cell);
    }

    let mut lines_out = Vec::new();
    for mut row in grid {
        while row.last().is_some_and(Vec::is_empty) {
            row.pop();
        }
        if row.is_empty() {
            continue;
        }
        let cols: Vec<String> = row
            .into_iter()
            .map(|mut bucket| {
                bucket.sort_by(|a, b| a.rect.x.total_cmp(&b.rect.x));
                let owned: Vec<OcrWord> = bucket.into_iter().cloned().collect();
                join_ocr_words(&owned)
            })
            .collect();
        lines_out.push(cols.join("\t"));
    }
    lines_out.join("\n")
}

/// Preprocesses a top-down 32-bit BGRA image to significantly improve `Windows.Media.Ocr`
/// accuracy on dark-mode UI screenshots and small fonts.
///
/// - Detects dark background (`mean_luma < 115`) and inverts + boosts contrast to crisp dark-on-light.
/// - Upscales small images (`< 1000px` wide and `< 1000px` tall) by 2× (clamped to `<= 2400px`).
/// - Leaves already-large, light-background images untouched for zero wasted work.
pub fn preprocess_bgra_for_ocr(bgra: &[u8], width: u32, height: u32) -> (Vec<u8>, u32, u32) {
    let expected = (width as usize)
        .saturating_mul(height as usize)
        .saturating_mul(4);
    if width == 0 || height == 0 || bgra.len() < expected {
        return (bgra.to_vec(), width, height);
    }

    // 1. Sample average luminance (stride by 4 pixels for speed).
    let pixel_count = (width as usize) * (height as usize);
    let step = (pixel_count / 4096).max(1);
    let mut luma_sum: u64 = 0;
    let mut samples: u64 = 0;
    let mut i = 0usize;
    while i < pixel_count {
        let off = i * 4;
        let b = bgra[off] as u64;
        let g = bgra[off + 1] as u64;
        let r = bgra[off + 2] as u64;
        luma_sum += (r * 299 + g * 587 + b * 114) / 1000;
        samples += 1;
        i += step;
    }
    let is_dark = samples > 0 && (luma_sum / samples) < 115;
    let needs_upscale = width < 1000 && height < 1000 && width * 2 <= 2400 && height * 2 <= 2400;

    if !is_dark && !needs_upscale {
        return (bgra[..expected].to_vec(), width, height);
    }

    // 2. Apply dark-mode inversion + gentle contrast stretch if dark.
    let mut working = bgra[..expected].to_vec();
    if is_dark {
        for px in working.as_chunks_mut::<4>().0 {
            for ch in px.iter_mut().take(3) {
                let inv = 255 - *ch;
                // Gentle 1.15x contrast around midpoint 128
                let stretched = ((inv as i32 - 128) * 115 / 100 + 128).clamp(0, 255) as u8;
                *ch = stretched;
            }
            px[3] = 255;
        }
    }

    if !needs_upscale {
        return (working, width, height);
    }

    // 3. 2× bilinear upscale for crisp small-font OCR.
    let out_w = width * 2;
    let out_h = height * 2;
    let mut out = vec![0u8; (out_w as usize) * (out_h as usize) * 4];
    for oy in 0..out_h {
        let sy = (oy / 2).min(height - 1);
        let sy1 = (sy + 1).min(height - 1);
        let fy = oy & 1;
        for ox in 0..out_w {
            let sx = (ox / 2).min(width - 1);
            let sx1 = (sx + 1).min(width - 1);
            let fx = ox & 1;
            let dst = ((oy as usize) * (out_w as usize) + (ox as usize)) * 4;
            let i00 = ((sy as usize) * (width as usize) + (sx as usize)) * 4;
            if fx == 0 && fy == 0 {
                out[dst..dst + 4].copy_from_slice(&working[i00..i00 + 4]);
            } else {
                let i10 = ((sy as usize) * (width as usize) + (sx1 as usize)) * 4;
                let i01 = ((sy1 as usize) * (width as usize) + (sx as usize)) * 4;
                let i11 = ((sy1 as usize) * (width as usize) + (sx1 as usize)) * 4;
                for c in 0..3 {
                    let v = match (fx, fy) {
                        (1, 0) => (working[i00 + c] as u16 + working[i10 + c] as u16) / 2,
                        (0, 1) => (working[i00 + c] as u16 + working[i01 + c] as u16) / 2,
                        _ => {
                            (working[i00 + c] as u16
                                + working[i10 + c] as u16
                                + working[i01 + c] as u16
                                + working[i11 + c] as u16)
                                / 4
                        }
                    };
                    out[dst + c] = v as u8;
                }
                out[dst + 3] = 255;
            }
        }
    }
    (out, out_w, out_h)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_doc() -> OcrDocument {
        let l1 = OcrLine::from_words(vec![
            OcrWord {
                text: "Hello".into(),
                rect: NormRect::from_px(10.0, 10.0, 40.0, 16.0, 200, 200),
            },
            OcrWord {
                text: "world".into(),
                rect: NormRect::from_px(60.0, 10.0, 45.0, 16.0, 200, 200),
            },
        ])
        .unwrap();
        let l2 = OcrLine::from_words(vec![
            OcrWord {
                text: "Second".into(),
                rect: NormRect::from_px(10.0, 32.0, 50.0, 16.0, 200, 200),
            },
            OcrWord {
                text: "line".into(),
                rect: NormRect::from_px(68.0, 32.0, 32.0, 16.0, 200, 200),
            },
        ])
        .unwrap();
        let l3 = OcrLine::from_words(vec![OcrWord {
            text: "Paragraph".into(),
            rect: NormRect::from_px(10.0, 90.0, 70.0, 16.0, 200, 200),
        }])
        .unwrap();
        OcrDocument {
            lines: vec![l1, l2, l3],
            engine_used: OcrEngineMode::Fast,
            fallback_used: false,
            image_width: 200,
            image_height: 200,
        }
    }

    #[test]
    fn drag_selection_forward_and_reverse_respects_reading_order() {
        let doc = sample_doc();
        // Drag from "world" (line 0, word 1) to "Second" (line 1, word 0)
        let fwd = select_words_between(&doc, (0.40, 0.09), (0.15, 0.20));
        let rev = select_words_between(&doc, (0.15, 0.20), (0.40, 0.09));
        assert_eq!(fwd, rev);
        assert_eq!(extract_selected_text(&doc, &fwd), "world\nSecond");
    }

    #[test]
    fn extract_all_text_preserves_lines_and_paragraph_gaps() {
        let doc = sample_doc();
        assert_eq!(
            extract_all_text(&doc),
            "Hello world\nSecond line\n\nParagraph"
        );
    }

    #[test]
    fn dark_small_image_is_inverted_and_upscaled_while_large_bright_passes_through() {
        // Dark 4x4 image (rgb=20)
        let dark = vec![20u8; 4 * 4 * 4];
        let (out, w, h) = preprocess_bgra_for_ocr(&dark, 4, 4);
        assert_eq!((w, h), (8, 8));
        assert!(out[0] > 200, "dark pixels should be inverted to light");

        // Large bright 1200x1000 image passes through untouched
        let bright = vec![240u8; 1200 * 1000 * 4];
        let (out2, w2, h2) = preprocess_bgra_for_ocr(&bright, 1200, 1000);
        assert_eq!((w2, h2), (1200, 1000));
        assert_eq!(out2[0], 240);
    }

    #[test]
    fn ocr_table_tsv_single_line_and_cjk_join() {
        let mk = |text: &str, x: f32, y: f32, w: f32, h: f32| OcrWord {
            text: text.to_owned(),
            rect: NormRect::from_px(x, y, w, h, 400, 200),
        };
        let doc = OcrDocument {
            lines: vec![
                OcrLine::from_words(vec![
                    mk("Item", 10.0, 10.0, 60.0, 20.0),
                    mk("Price", 200.0, 10.0, 60.0, 20.0),
                ])
                .unwrap(),
                OcrLine::from_words(vec![
                    mk("Apple", 10.0, 50.0, 60.0, 20.0),
                    mk("120", 200.0, 50.0, 50.0, 20.0),
                ])
                .unwrap(),
                OcrLine::from_words(vec![mk("Total", 10.0, 90.0, 60.0, 20.0)]).unwrap(),
            ],
            engine_used: OcrEngineMode::Fast,
            fallback_used: false,
            image_width: 400,
            image_height: 200,
        };
        assert_eq!(extract_table_tsv(&doc), "Item\tPrice\nApple\t120\nTotal");
        assert_eq!(extract_single_line_text(&doc), "Item Price Apple 120 Total");
        let cjk = vec![
            mk("日本", 0.0, 0.0, 20.0, 20.0),
            mk("語", 22.0, 0.0, 12.0, 20.0),
            mk("。", 35.0, 0.0, 10.0, 20.0),
        ];
        assert_eq!(join_ocr_words(&cjk), "日本語。");
        let ko = vec![
            mk("안녕", 0.0, 0.0, 20.0, 20.0),
            mk("하세요", 22.0, 0.0, 30.0, 20.0),
        ];
        assert_eq!(join_ocr_words(&ko), "안녕하세요");
        let mixed = vec![
            mk("Rust", 0.0, 0.0, 40.0, 20.0),
            mk("入門", 44.0, 0.0, 24.0, 20.0),
        ];
        assert_eq!(join_ocr_words(&mixed), "Rust 入門");
        // Multi-word cell header stays merged in one TSV column when gap <= 0.65 * line height.
        let multi_hdr = OcrDocument {
            lines: vec![
                OcrLine::from_words(vec![
                    mk("Unit", 10.0, 10.0, 32.0, 20.0),
                    mk("Price", 47.0, 10.0, 38.0, 20.0),
                    mk("Qty", 200.0, 10.0, 30.0, 20.0),
                ])
                .unwrap(),
                OcrLine::from_words(vec![
                    mk("12.5", 10.0, 50.0, 32.0, 20.0),
                    mk("4", 200.0, 50.0, 14.0, 20.0),
                ])
                .unwrap(),
            ],
            engine_used: OcrEngineMode::Fast,
            fallback_used: false,
            image_width: 400,
            image_height: 200,
        };
        assert_eq!(extract_table_tsv(&multi_hdr), "Unit Price\tQty\n12.5\t4");
    }
}
