//! Pure-Rust contracts, parsers, WAV trim/split, and validation guards for the
//! Lean Contextual File Converter (zero new external crates, zero IO).

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

/// Maximum files allowed as raw `CF_HDROP` multi-file clipboard output before auto-zipping.
pub const MAX_DIRECT_CF_HDROP_FILES: usize = 5;
/// Minimum headroom reserved above `2 * input_bytes` when checking free disk space (16 MiB).
pub const DISK_HEADROOM_BYTES: u64 = 16 * 1024 * 1024;
/// Maximum WAV size accepted for in-memory pure-Rust trim/split (128 MiB).
pub const MAX_WAV_BYTES: u64 = 128 * 1024 * 1024;

/// High-level conversion action kind shared across core, protocol, daemon, and UI.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ConvertJobKind {
    PdfCompressBalanced,
    PdfCompressSmall,
    PdfKeepPages,
    PdfDeletePages,
    PdfMerge,
    PdfRotate90Cw,
    PdfRotate90Ccw,
    PdfStripMetadata,
    PdfExtractText,
    AudioTrimWav,
    AudioSplitWav,
    ImageToWebp,
    ImageToPng,
    ImageToJpg,
    ArchiveCreateZip,
}

impl ConvertJobKind {
    pub const fn label(self) -> &'static str {
        match self {
            Self::PdfCompressBalanced => "Compress PDF",
            Self::PdfCompressSmall => "Compress PDF (Small)",
            Self::PdfKeepPages => "Extract PDF Pages",
            Self::PdfDeletePages => "Delete PDF Pages",
            Self::PdfMerge => "Merge PDFs",
            Self::PdfRotate90Cw => "Rotate 90° CW",
            Self::PdfRotate90Ccw => "Rotate 90° CCW",
            Self::PdfStripMetadata => "Strip PDF Metadata",
            Self::PdfExtractText => "Extract PDF Text",
            Self::AudioTrimWav => "Trim WAV",
            Self::AudioSplitWav => "Split WAV",
            Self::ImageToWebp => "Convert to WebP",
            Self::ImageToPng => "Convert to PNG",
            Self::ImageToJpg => "Convert to JPG",
            Self::ArchiveCreateZip => "Create ZIP",
        }
    }
}

/// Progress snapshot reported by a running background conversion job.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConvertProgress {
    pub percent: u8,
    pub stage: &'static str,
}

/// Cooperative cancellation token shared between daemon IPC cancel and worker thread.
#[derive(Debug, Clone, Default)]
pub struct CancelToken(Arc<AtomicBool>);

impl CancelToken {
    pub fn new() -> Self {
        Self(Arc::new(AtomicBool::new(false)))
    }

    pub fn cancel(&self) {
        self.0.store(true, Ordering::Release);
    }

    pub fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::Acquire)
    }
}

/// Final output produced by a completed conversion job.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConvertOutput {
    pub output_paths: Vec<PathBuf>,
    pub text_payload: Option<String>,
    pub original_bytes: u64,
    pub output_bytes: u64,
    pub bundled_zip: bool,
}

/// Typed validation errors (safe to show inline in UI — no internal paths or payloads).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConvertError {
    EmptyRange,
    InvalidRangeSyntax,
    PageOutOfBounds { page: u32, max: u32 },
    CannotDeleteAllPages,
    InvalidTimestampSyntax,
    InvalidTrimBounds,
    InvalidSplitPoint,
    InvalidWav,
    UnsupportedWavFormat,
    InvalidSubtitle,
    InvalidAudioTag,
    InvalidIcoInput,
    DiskSpaceLow,
    Cancelled,
}

impl ConvertError {
    pub fn message(self) -> String {
        match self {
            Self::EmptyRange => "Enter a page range (e.g. 1, 3-5)".to_owned(),
            Self::InvalidRangeSyntax => "Invalid page range — use e.g. 1, 3-5, 8-end".to_owned(),
            Self::PageOutOfBounds { page, max } => {
                format!("Page {page} out of range (document has {max} pages)")
            }
            Self::CannotDeleteAllPages => "Cannot delete every page in the PDF".to_owned(),
            Self::InvalidTimestampSyntax => {
                "Invalid time — use MM:SS, HH:MM:SS, or seconds".to_owned()
            }
            Self::InvalidTrimBounds => {
                "Start time must be less than end time and duration".to_owned()
            }
            Self::InvalidSplitPoint => {
                "Split point must be between 0 and total duration".to_owned()
            }
            Self::InvalidWav => "Invalid or truncated WAV file".to_owned(),
            Self::UnsupportedWavFormat => {
                "Only uncompressed PCM/IEEE WAV is supported in Tier 1".to_owned()
            }
            Self::InvalidSubtitle => "Invalid or empty subtitle file".to_owned(),
            Self::InvalidAudioTag => "Invalid or truncated MP3/ID3 data".to_owned(),
            Self::InvalidIcoInput => "ICO requires a valid PNG (1–256 px)".to_owned(),
            Self::DiskSpaceLow => "Not enough free disk space for conversion".to_owned(),
            Self::Cancelled => "Cancelled".to_owned(),
        }
    }
}

// ── Multi-file Output Policy & Disk / Sibling Path Safety ────────────────────────────────────

/// Returns `true` when multi-file output should be auto-bundled into a single `.zip` archive.
pub const fn should_bundle_as_zip(file_count: usize) -> bool {
    file_count > MAX_DIRECT_CF_HDROP_FILES
}

/// Validates available free disk bytes against `2 * input_bytes + 16 MiB`.
pub fn check_disk_budget(available_bytes: u64, input_bytes: u64) -> Result<(), ConvertError> {
    let required = input_bytes
        .saturating_mul(2)
        .saturating_add(DISK_HEADROOM_BYTES);
    if available_bytes < required {
        Err(ConvertError::DiskSpaceLow)
    } else {
        Ok(())
    }
}

/// Maximum total uncompressed input bytes allowed for `ArchiveCreateZip` (128 MiB).
pub const MAX_ZIP_INPUT_BYTES: u64 = 128 * 1024 * 1024;

/// Validates a user- or IPC-supplied output filename suffix to block path traversal.
pub fn sanitize_output_suffix(raw: &str) -> Result<&str, ConvertError> {
    let s = raw.trim();
    if s.is_empty() || s.len() > 48 {
        return Err(ConvertError::InvalidRangeSyntax);
    }
    if s.contains("..")
        || !s
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        return Err(ConvertError::InvalidRangeSyntax);
    }
    Ok(s)
}

/// Generates a non-overwriting sibling path (`report-compressed.pdf`, `report-compressed-2.pdf`).
pub fn safe_sibling_output_path(original: &Path, suffix: &str, ext: &str) -> PathBuf {
    let parent = original.parent().unwrap_or_else(|| Path::new("."));
    let stem = original
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "output".to_owned());
    let clean_suffix = sanitize_output_suffix(suffix).unwrap_or("converted");
    let clean_ext = ext.trim_start_matches('.');
    let first = parent.join(format!("{stem}-{clean_suffix}.{clean_ext}"));
    if !first.exists() {
        return first;
    }
    for n in 2..=999u32 {
        let cand = parent.join(format!("{stem}-{clean_suffix}-{n}.{clean_ext}"));
        if !cand.exists() {
            return cand;
        }
    }
    let ts = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis();
    parent.join(format!("{stem}-{clean_suffix}-{ts}.{clean_ext}"))
}

/// Formats a compact human-readable size comparison (`4.2 MB → 380 KB`).
pub fn format_size_delta(original_bytes: u64, output_bytes: u64) -> String {
    let fmt = crate::file_list::format_file_size;
    format!("{} → {}", fmt(original_bytes), fmt(output_bytes))
}

// ── PDF Page Range Parser ────────────────────────────────────────────────────────────────────

/// Parses a 1-indexed PDF page range (`"1, 3-5, 8-end"`), returning sorted unique page numbers.
/// Rejects `0`, `> total_pages`, `start > end`, malformed syntax, and empty delete-all results.
pub fn parse_page_range(
    raw: &str,
    total_pages: u32,
    is_delete_mode: bool,
) -> Result<Vec<u32>, ConvertError> {
    if total_pages == 0 {
        return Err(ConvertError::PageOutOfBounds { page: 1, max: 0 });
    }
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        if is_delete_mode {
            return Err(ConvertError::EmptyRange);
        }
        return Ok((1..=total_pages).collect());
    }
    let mut pages = Vec::new();
    for part in trimmed.split(',') {
        let tok = part.trim();
        if tok.is_empty() {
            return Err(ConvertError::InvalidRangeSyntax);
        }
        if let Some((a_s, b_s)) = tok.split_once('-') {
            let a = parse_one_page(a_s.trim(), total_pages)?;
            let b = if b_s.trim().eq_ignore_ascii_case("end") {
                total_pages
            } else {
                parse_one_page(b_s.trim(), total_pages)?
            };
            if a > b {
                return Err(ConvertError::InvalidRangeSyntax);
            }
            for p in a..=b {
                if !pages.contains(&p) {
                    pages.push(p);
                }
            }
        } else {
            let p = parse_one_page(tok, total_pages)?;
            if !pages.contains(&p) {
                pages.push(p);
            }
        }
    }
    if pages.is_empty() {
        return Err(ConvertError::EmptyRange);
    }
    pages.sort_unstable();
    if is_delete_mode && pages.len() as u32 >= total_pages {
        return Err(ConvertError::CannotDeleteAllPages);
    }
    Ok(pages)
}

fn parse_one_page(tok: &str, max: u32) -> Result<u32, ConvertError> {
    if tok.is_empty() || !tok.bytes().all(|b| b.is_ascii_digit()) {
        return Err(ConvertError::InvalidRangeSyntax);
    }
    let p: u32 = tok.parse().map_err(|_| ConvertError::InvalidRangeSyntax)?;
    if p == 0 || p > max {
        return Err(ConvertError::PageOutOfBounds { page: p, max });
    }
    Ok(p)
}

// ── Audio Timestamp Parser & Validation ──────────────────────────────────────────────────────

/// Parses `MM:SS`, `HH:MM:SS`, `MM:SS.ms`, `HH:MM:SS.ms`, or raw seconds (`75`, `75.5`) into milliseconds.
pub fn parse_audio_timestamp_ms(raw: &str) -> Result<u64, ConvertError> {
    let s = raw.trim();
    if s.is_empty() || s.starts_with('-') {
        return Err(ConvertError::InvalidTimestampSyntax);
    }
    let parts: Vec<&str> = s.split(':').collect();
    match parts.as_slice() {
        [sec_s] => {
            let sec: f64 = sec_s
                .parse()
                .map_err(|_| ConvertError::InvalidTimestampSyntax)?;
            if !sec.is_finite() || sec < 0.0 {
                return Err(ConvertError::InvalidTimestampSyntax);
            }
            Ok((sec * 1000.0).round() as u64)
        }
        [min_s, sec_s] => {
            let min: u64 = min_s
                .parse()
                .map_err(|_| ConvertError::InvalidTimestampSyntax)?;
            let sec: f64 = sec_s
                .parse()
                .map_err(|_| ConvertError::InvalidTimestampSyntax)?;
            if !sec.is_finite() || !(0.0..60.0).contains(&sec) {
                return Err(ConvertError::InvalidTimestampSyntax);
            }
            Ok(min.saturating_mul(60_000) + (sec * 1000.0).round() as u64)
        }
        [hr_s, min_s, sec_s] => {
            let hr: u64 = hr_s
                .parse()
                .map_err(|_| ConvertError::InvalidTimestampSyntax)?;
            let min: u64 = min_s
                .parse()
                .map_err(|_| ConvertError::InvalidTimestampSyntax)?;
            let sec: f64 = sec_s
                .parse()
                .map_err(|_| ConvertError::InvalidTimestampSyntax)?;
            if min >= 60 || !sec.is_finite() || !(0.0..60.0).contains(&sec) {
                return Err(ConvertError::InvalidTimestampSyntax);
            }
            Ok(hr
                .saturating_mul(3_600_000)
                .saturating_add(min.saturating_mul(60_000))
                + (sec * 1000.0).round() as u64)
        }
        _ => Err(ConvertError::InvalidTimestampSyntax),
    }
}

/// Validates `0 <= start_ms < end_ms <= duration_ms`.
pub fn validate_audio_trim(
    start_ms: u64,
    end_ms: u64,
    duration_ms: u64,
) -> Result<(), ConvertError> {
    if duration_ms == 0 || start_ms >= end_ms || end_ms > duration_ms {
        Err(ConvertError::InvalidTrimBounds)
    } else {
        Ok(())
    }
}

/// Validates `0 < at_ms < duration_ms`.
pub fn validate_audio_split(at_ms: u64, duration_ms: u64) -> Result<(), ConvertError> {
    if duration_ms == 0 || at_ms == 0 || at_ms >= duration_ms {
        Err(ConvertError::InvalidSplitPoint)
    } else {
        Ok(())
    }
}

/// Formats milliseconds as `MM:SS` or `H:MM:SS`.
pub fn format_duration_ms(ms: u64) -> String {
    let total_s = ms / 1000;
    let h = total_s / 3600;
    let m = (total_s % 3600) / 60;
    let s = total_s % 60;
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m:02}:{s:02}")
    }
}

// ── Pure-Rust WAV Header Reader, Trim & Split ────────────────────────────────────────────────

/// Parsed header metadata from a RIFF/WAVE file (zero external crates).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WavInfo {
    pub audio_format: u16, // 1 = PCM, 3 = IEEE float
    pub channels: u16,
    pub sample_rate: u32,
    pub bits_per_sample: u16,
    pub block_align: u16,
    pub data_offset: usize,
    pub data_len: usize,
    pub duration_ms: u64,
    pub bitrate_kbps: u32,
}

/// Inspects a RIFF/WAVE buffer without decoding audio samples.
pub fn inspect_wav_header(bytes: &[u8]) -> Result<WavInfo, ConvertError> {
    if bytes.len() < 44 || &bytes[0..4] != b"RIFF" || &bytes[8..12] != b"WAVE" {
        return Err(ConvertError::InvalidWav);
    }
    let mut pos = 12usize;
    let mut fmt_info: Option<(u16, u16, u32, u16, u16)> = None;
    let mut data_span: Option<(usize, usize)> = None;

    while pos + 8 <= bytes.len() {
        let id = &bytes[pos..pos + 4];
        let size = u32::from_le_bytes([
            bytes[pos + 4],
            bytes[pos + 5],
            bytes[pos + 6],
            bytes[pos + 7],
        ]) as usize;
        let body_start = pos + 8;
        let body_end = body_start.saturating_add(size).min(bytes.len());
        if id == b"fmt " && body_end - body_start >= 16 {
            let af = u16::from_le_bytes([bytes[body_start], bytes[body_start + 1]]);
            let ch = u16::from_le_bytes([bytes[body_start + 2], bytes[body_start + 3]]);
            let sr = u32::from_le_bytes([
                bytes[body_start + 4],
                bytes[body_start + 5],
                bytes[body_start + 6],
                bytes[body_start + 7],
            ]);
            let ba = u16::from_le_bytes([bytes[body_start + 12], bytes[body_start + 13]]);
            let bps = u16::from_le_bytes([bytes[body_start + 14], bytes[body_start + 15]]);
            fmt_info = Some((af, ch, sr, ba, bps));
        } else if id == b"data" {
            data_span = Some((body_start, body_end - body_start));
            break;
        }
        // Chunks are 2-byte aligned in RIFF.
        pos = body_start.saturating_add(size).saturating_add(size & 1);
    }

    let (audio_format, channels, sample_rate, block_align, bits_per_sample) =
        fmt_info.ok_or(ConvertError::InvalidWav)?;
    let (data_offset, data_len) = data_span.ok_or(ConvertError::InvalidWav)?;
    if !matches!(audio_format, 1 | 3) {
        return Err(ConvertError::UnsupportedWavFormat);
    }
    if channels == 0 || sample_rate == 0 || block_align == 0 || bits_per_sample == 0 {
        return Err(ConvertError::InvalidWav);
    }
    let byte_rate = u64::from(sample_rate).saturating_mul(u64::from(block_align));
    let duration_ms = (data_len as u64)
        .saturating_mul(1000)
        .checked_div(byte_rate)
        .unwrap_or(0);
    let bitrate_kbps = (byte_rate.saturating_mul(8) / 1000) as u32;
    Ok(WavInfo {
        audio_format,
        channels,
        sample_rate,
        bits_per_sample,
        block_align,
        data_offset,
        data_len,
        duration_ms,
        bitrate_kbps,
    })
}

/// Trims an uncompressed WAV buffer on exact frame boundaries and emits a valid RIFF/WAVE file.
pub fn trim_wav_bytes(bytes: &[u8], start_ms: u64, end_ms: u64) -> Result<Vec<u8>, ConvertError> {
    let info = inspect_wav_header(bytes)?;
    validate_audio_trim(start_ms, end_ms, info.duration_ms)?;
    let byte_rate = u64::from(info.sample_rate) * u64::from(info.block_align);
    let align = info.block_align as usize;
    let raw_start = ((start_ms.saturating_mul(byte_rate)) / 1000) as usize;
    let raw_end = ((end_ms.saturating_mul(byte_rate)) / 1000) as usize;
    let s_off = (raw_start / align) * align;
    let e_off = ((raw_end / align) * align).min(info.data_len);
    if e_off <= s_off {
        return Err(ConvertError::InvalidTrimBounds);
    }
    let pcm = &bytes[info.data_offset + s_off..info.data_offset + e_off];
    Ok(build_wav_file(&info, pcm))
}

/// Splits an uncompressed WAV buffer at `at_ms` into two valid RIFF/WAVE files (`part1`, `part2`).
pub fn split_wav_bytes(bytes: &[u8], at_ms: u64) -> Result<(Vec<u8>, Vec<u8>), ConvertError> {
    let info = inspect_wav_header(bytes)?;
    validate_audio_split(at_ms, info.duration_ms)?;
    let byte_rate = u64::from(info.sample_rate) * u64::from(info.block_align);
    let align = info.block_align as usize;
    let raw_mid = ((at_ms.saturating_mul(byte_rate)) / 1000) as usize;
    let mid = ((raw_mid / align) * align).clamp(align, info.data_len.saturating_sub(align));
    let data = &bytes[info.data_offset..info.data_offset + info.data_len];
    Ok((
        build_wav_file(&info, &data[..mid]),
        build_wav_file(&info, &data[mid..]),
    ))
}

fn build_wav_file(info: &WavInfo, pcm: &[u8]) -> Vec<u8> {
    let data_len = pcm.len() as u32;
    let riff_size = 36u32.saturating_add(data_len);
    let byte_rate = info.sample_rate.saturating_mul(u32::from(info.block_align));
    let mut out = Vec::with_capacity(44 + pcm.len());
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&riff_size.to_le_bytes());
    out.extend_from_slice(b"WAVE");
    out.extend_from_slice(b"fmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&info.audio_format.to_le_bytes());
    out.extend_from_slice(&info.channels.to_le_bytes());
    out.extend_from_slice(&info.sample_rate.to_le_bytes());
    out.extend_from_slice(&byte_rate.to_le_bytes());
    out.extend_from_slice(&info.block_align.to_le_bytes());
    out.extend_from_slice(&info.bits_per_sample.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data_len.to_le_bytes());
    out.extend_from_slice(pcm);
    out
}

// ── Pure-Rust Converters & Header Inspectors (Zero New Crates, Zero IO) ─────────────────────

/// Lightweight header-only metadata extracted from WAV, FLAC, or MP3 files.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AudioHeaderInfo {
    pub format: &'static str,
    pub sample_rate: u32,
    pub channels: u8,
    pub bits_per_sample: Option<u8>,
    pub bitrate_kbps: Option<u32>,
    pub duration_ms: Option<u64>,
}

/// Formats `AudioHeaderInfo` into a compact Preview Panel badge (e.g. `03:42 · 44.1 kHz · 128 kbps`).
pub fn format_audio_header_badge(info: &AudioHeaderInfo) -> String {
    let mut parts = Vec::with_capacity(3);
    if let Some(ms) = info.duration_ms {
        let secs = ms / 1000;
        parts.push(format!("{:02}:{:02}", secs / 60, secs % 60));
    }
    if info.sample_rate > 0 {
        let khz = info.sample_rate as f64 / 1000.0;
        if info.sample_rate.is_multiple_of(1000) {
            parts.push(format!("{} kHz", info.sample_rate / 1000));
        } else {
            parts.push(format!("{khz:.1} kHz"));
        }
    }
    if let Some(br) = info.bitrate_kbps {
        parts.push(format!("{br} kbps"));
    }
    if parts.is_empty() {
        info.format.to_owned()
    } else {
        parts.join(" · ")
    }
}

/// Converts SubRip (`.srt`) content into WebVTT (`.vtt`) purely in memory.
pub fn srt_to_vtt(raw: &str) -> Result<String, ConvertError> {
    let norm = raw
        .strip_prefix('\u{feff}')
        .unwrap_or(raw)
        .replace("\r\n", "\n")
        .replace('\r', "\n");
    if !norm.contains("-->") {
        return Err(ConvertError::InvalidSubtitle);
    }
    let mut out = String::with_capacity(norm.len() + 16);
    out.push_str("WEBVTT\n\n");
    let mut cues = 0usize;
    for line in norm.lines() {
        let t = line.trim();
        if is_subtitle_cue_line(t) {
            let vtt_ts = t.replace(',', ".");
            out.push_str(&vtt_ts);
            out.push('\n');
            cues += 1;
        } else {
            out.push_str(line.trim_end());
            out.push('\n');
        }
    }
    if cues == 0 {
        return Err(ConvertError::InvalidSubtitle);
    }
    Ok(out.trim_end().to_owned() + "\n")
}

/// Returns `true` only for real SRT/VTT cue timestamp lines (`00:00:01,000 --> 00:00:02,000`).
fn is_subtitle_cue_line(line: &str) -> bool {
    let Some((left, right)) = line.split_once("-->") else {
        return false;
    };
    let lhs = left.trim();
    let rhs = right.split_whitespace().next().unwrap_or("");
    let looks_like_ts = |s: &str| {
        s.len() >= 7
            && s.contains(':')
            && s.bytes()
                .all(|b| b.is_ascii_digit() || matches!(b, b':' | b',' | b'.'))
    };
    looks_like_ts(lhs) && looks_like_ts(rhs)
}

/// Converts WebVTT (`.vtt`) content into SubRip (`.srt`) purely in memory.
pub fn vtt_to_srt(raw: &str) -> Result<String, ConvertError> {
    let norm = raw
        .strip_prefix('\u{feff}')
        .unwrap_or(raw)
        .replace("\r\n", "\n")
        .replace('\r', "\n");
    if !norm.contains("-->") {
        return Err(ConvertError::InvalidSubtitle);
    }
    let mut out_blocks = Vec::new();
    let mut idx = 1usize;
    for block in norm.split("\n\n") {
        let lines: Vec<&str> = block
            .lines()
            .map(str::trim_end)
            .filter(|l| !l.trim().is_empty())
            .collect();
        if lines.is_empty() {
            continue;
        }
        let first = lines[0].trim();
        if first.starts_with("WEBVTT")
            || first.starts_with("NOTE")
            || first.starts_with("STYLE")
            || first.starts_with("REGION")
        {
            continue;
        }
        let Some(ts_pos) = lines.iter().position(|l| l.contains("-->")) else {
            continue;
        };
        let ts_raw = lines[ts_pos].trim();
        let (start_part, rest) = ts_raw
            .split_once("-->")
            .ok_or(ConvertError::InvalidSubtitle)?;
        let end_tok = rest.split_whitespace().next().unwrap_or("");
        let start_srt = normalize_vtt_ts_to_srt(start_part.trim());
        let end_srt = normalize_vtt_ts_to_srt(end_tok);
        let mut cue = format!("{idx}\n{start_srt} --> {end_srt}\n");
        for text_line in &lines[ts_pos + 1..] {
            cue.push_str(text_line);
            cue.push('\n');
        }
        out_blocks.push(cue);
        idx += 1;
    }
    if out_blocks.is_empty() {
        return Err(ConvertError::InvalidSubtitle);
    }
    Ok(out_blocks.join("\n"))
}

fn normalize_vtt_ts_to_srt(ts: &str) -> String {
    let base = ts.replace('.', ",");
    let colon_count = base.matches(':').count();
    if colon_count == 1 {
        format!("00:{base}")
    } else {
        base
    }
}

/// Computes the byte offset where an ID3v2 prefix ends (`0` if absent). Returns `Err` if truncated.
pub fn id3v2_header_len(bytes: &[u8]) -> Result<usize, ConvertError> {
    if bytes.len() < 10 || &bytes[0..3] != b"ID3" {
        return Ok(0);
    }
    let s0 = bytes[6];
    let s1 = bytes[7];
    let s2 = bytes[8];
    let s3 = bytes[9];
    if (s0 | s1 | s2 | s3) & 0x80 != 0 {
        return Err(ConvertError::InvalidAudioTag);
    }
    let payload =
        ((s0 as usize) << 21) | ((s1 as usize) << 14) | ((s2 as usize) << 7) | (s3 as usize);
    let footer = if (bytes[5] & 0x10) != 0 { 10 } else { 0 };
    let total = 10usize
        .checked_add(payload)
        .and_then(|v| v.checked_add(footer))
        .ok_or(ConvertError::InvalidAudioTag)?;
    if total > bytes.len() {
        return Err(ConvertError::InvalidAudioTag);
    }
    Ok(total)
}

/// Lightweight read-only ID3v2 text metadata (`TIT2`, `TPE1`, `TALB`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Id3v2Meta {
    pub title: Option<String>,
    pub artist: Option<String>,
    pub album: Option<String>,
}

/// Parses bounded ID3v2.3 / ID3v2.4 text frames (`<= 128 KiB`) without external audio crates.
pub fn parse_id3v2_text_meta(bytes: &[u8]) -> Option<Id3v2Meta> {
    if bytes.len() < 10 || &bytes[0..3] != b"ID3" {
        return None;
    }
    let version = bytes[3];
    if version != 3 && version != 4 {
        return None;
    }
    let tag_end = id3v2_header_len(bytes)
        .ok()?
        .min(bytes.len())
        .min(128 * 1024);
    let mut pos = 10usize;
    let mut meta = Id3v2Meta::default();
    let mut frames = 0usize;
    while pos + 10 <= tag_end && frames < 64 {
        frames += 1;
        let id = &bytes[pos..pos + 4];
        if id == [0, 0, 0, 0] {
            break;
        }
        let sz = if version == 4 {
            let s0 = bytes[pos + 4];
            let s1 = bytes[pos + 5];
            let s2 = bytes[pos + 6];
            let s3 = bytes[pos + 7];
            if (s0 | s1 | s2 | s3) & 0x80 != 0 {
                break;
            }
            ((s0 as usize) << 21) | ((s1 as usize) << 14) | ((s2 as usize) << 7) | (s3 as usize)
        } else {
            u32::from_be_bytes([
                bytes[pos + 4],
                bytes[pos + 5],
                bytes[pos + 6],
                bytes[pos + 7],
            ]) as usize
        };
        let data_start = pos + 10;
        let data_end = data_start.checked_add(sz)?;
        if sz == 0 || data_end > tag_end {
            break;
        }
        if matches!(id, b"TIT2" | b"TPE1" | b"TALB")
            && let Some(val) = decode_id3_text_frame(&bytes[data_start..data_end])
        {
            match id {
                b"TIT2" if meta.title.is_none() => meta.title = Some(val),
                b"TPE1" if meta.artist.is_none() => meta.artist = Some(val),
                b"TALB" if meta.album.is_none() => meta.album = Some(val),
                _ => {}
            }
        }
        pos = data_end;
    }
    if meta.title.is_some() || meta.artist.is_some() || meta.album.is_some() {
        Some(meta)
    } else {
        None
    }
}

fn decode_id3_text_frame(frame: &[u8]) -> Option<String> {
    let (&enc, payload) = frame.split_first()?;
    if payload.is_empty() || payload.len() > 2048 {
        return None;
    }
    let decoded = match enc {
        0 => payload.iter().map(|&b| b as char).collect::<String>(),
        3 => String::from_utf8_lossy(payload).into_owned(),
        1 => {
            let (be, body) = if let Some(r) = payload.strip_prefix(&[0xFF, 0xFE]) {
                (false, r)
            } else if let Some(r) = payload.strip_prefix(&[0xFE, 0xFF]) {
                (true, r)
            } else {
                (false, payload)
            };
            let units: Vec<u16> = body[..(body.len() & !1)]
                .as_chunks::<2>()
                .0
                .iter()
                .map(|&p| {
                    if be {
                        u16::from_be_bytes(p)
                    } else {
                        u16::from_le_bytes(p)
                    }
                })
                .collect();
            String::from_utf16_lossy(&units)
        }
        2 => {
            let units: Vec<u16> = payload[..(payload.len() & !1)]
                .as_chunks::<2>()
                .0
                .iter()
                .map(|&p| u16::from_be_bytes(p))
                .collect();
            String::from_utf16_lossy(&units)
        }
        _ => return None,
    };
    let clean = decoded.trim_matches('\0').trim();
    if clean.is_empty() {
        None
    } else {
        Some(clean.to_owned())
    }
}

/// Losslessly strips ID3v2 prefix and trailing 128-byte ID3v1 `TAG` from MP3 bytes.
/// Returns `(cleaned_bytes, removed_bytes)`.
pub fn strip_id3_tags(bytes: &[u8]) -> Result<(Vec<u8>, usize), ConvertError> {
    if bytes.is_empty() {
        return Err(ConvertError::InvalidAudioTag);
    }
    let start = id3v2_header_len(bytes)?;
    let mut end = bytes.len();
    if end.saturating_sub(start) >= 128 && &bytes[end - 128..end - 125] == b"TAG" {
        end -= 128;
    }
    if end <= start {
        return Err(ConvertError::InvalidAudioTag);
    }
    let removed = start + (bytes.len() - end);
    Ok((bytes[start..end].to_vec(), removed))
}

/// Reads exact FLAC metadata from the mandatory `STREAMINFO` block (header-only, <1 KB).
pub fn inspect_flac_header(bytes: &[u8]) -> Option<AudioHeaderInfo> {
    if bytes.len() < 42 || &bytes[0..4] != b"fLaC" {
        return None;
    }
    let block_type = bytes[4] & 0x7F;
    let block_len = ((bytes[5] as usize) << 16) | ((bytes[6] as usize) << 8) | (bytes[7] as usize);
    if block_type != 0 || block_len < 34 || bytes.len() < 8 + 34 {
        return None;
    }
    let si = &bytes[8..42];
    let sample_rate = ((si[10] as u32) << 12) | ((si[11] as u32) << 4) | ((si[12] as u32) >> 4);
    if sample_rate == 0 {
        return None;
    }
    let channels = ((si[12] >> 1) & 0x07) + 1;
    let bps = (((si[12] & 0x01) << 4) | (si[13] >> 4)) + 1;
    let total_samples = ((u64::from(si[13] & 0x0F)) << 32)
        | (u64::from(si[14]) << 24)
        | (u64::from(si[15]) << 16)
        | (u64::from(si[16]) << 8)
        | u64::from(si[17]);
    let duration_ms =
        (total_samples > 0).then(|| total_samples.saturating_mul(1000) / u64::from(sample_rate));
    Some(AudioHeaderInfo {
        format: "FLAC",
        sample_rate,
        channels,
        bits_per_sample: Some(bps),
        bitrate_kbps: None,
        duration_ms,
    })
}

/// Reads MP3 frame header metadata (after skipping ID3v2) and estimates CBR duration from `total_file_bytes`.
pub fn inspect_mp3_header(bytes: &[u8], total_file_bytes: Option<u64>) -> Option<AudioHeaderInfo> {
    let start = id3v2_header_len(bytes).ok()?;
    let scan_end = bytes.len().min(start.saturating_add(16_384));
    let mut i = start;
    while i + 4 <= scan_end {
        if bytes[i] == 0xFF && (bytes[i + 1] & 0xE0) == 0xE0 {
            let b1 = bytes[i + 1];
            let b2 = bytes[i + 2];
            let b3 = bytes[i + 3];
            let ver_bits = (b1 >> 3) & 0x03;
            let layer_bits = (b1 >> 1) & 0x03;
            let br_idx = ((b2 >> 4) & 0x0F) as usize;
            let sr_idx = ((b2 >> 2) & 0x03) as usize;
            if ver_bits == 1 || layer_bits != 1 || br_idx == 0 || br_idx == 15 || sr_idx == 3 {
                i += 1;
                continue;
            }
            const MPEG1_L3_BR: [u32; 15] = [
                0, 32, 40, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320,
            ];
            const MPEG2_L3_BR: [u32; 15] =
                [0, 8, 16, 24, 32, 40, 48, 56, 64, 80, 96, 112, 128, 144, 160];
            let (bitrate_kbps, sample_rate) = match ver_bits {
                3 => (MPEG1_L3_BR[br_idx], [44_100u32, 48_000, 32_000][sr_idx]),
                2 => (MPEG2_L3_BR[br_idx], [22_050u32, 24_000, 16_000][sr_idx]),
                _ => (MPEG2_L3_BR[br_idx], [11_025u32, 12_000, 8_000][sr_idx]),
            };
            let channels = if ((b3 >> 6) & 0x03) == 3 { 1 } else { 2 };
            let duration_ms = total_file_bytes.and_then(|flen| {
                let audio_bytes = flen.saturating_sub(start as u64);
                (bitrate_kbps > 0).then(|| audio_bytes.saturating_mul(8) / u64::from(bitrate_kbps))
            });
            return Some(AudioHeaderInfo {
                format: "MP3",
                sample_rate,
                channels,
                bits_per_sample: None,
                bitrate_kbps: Some(bitrate_kbps),
                duration_ms,
            });
        }
        i += 1;
    }
    None
}

/// Reads duration in milliseconds from an MP4/MOV/M4A `moov -> mvhd` atom without decoding video.
pub fn inspect_mp4_duration_ms(bytes: &[u8]) -> Option<u64> {
    find_mp4_mvhd_duration(bytes, 0, bytes.len(), 0)
}

fn find_mp4_mvhd_duration(bytes: &[u8], start: usize, end: usize, depth: u8) -> Option<u64> {
    if depth > 4 {
        return None;
    }
    let mut off = start;
    while off + 8 <= end {
        let size32 =
            u32::from_be_bytes([bytes[off], bytes[off + 1], bytes[off + 2], bytes[off + 3]]);
        let kind = &bytes[off + 4..off + 8];
        let (hdr, box_end) = if size32 == 1 {
            if off + 16 > end {
                return None;
            }
            let size64 = u64::from_be_bytes([
                bytes[off + 8],
                bytes[off + 9],
                bytes[off + 10],
                bytes[off + 11],
                bytes[off + 12],
                bytes[off + 13],
                bytes[off + 14],
                bytes[off + 15],
            ]);
            let be = off
                .saturating_add(size64.min(usize::MAX as u64) as usize)
                .min(end);
            (16usize, be)
        } else if size32 == 0 {
            (8usize, end)
        } else if size32 < 8 {
            return None;
        } else {
            (8usize, off.saturating_add(size32 as usize).min(end))
        };
        let payload_start = off + hdr;
        if kind == b"moov" {
            if let Some(d) = find_mp4_mvhd_duration(bytes, payload_start, box_end, depth + 1) {
                return Some(d);
            }
        } else if kind == b"mvhd" && payload_start + 20 <= box_end {
            let ver = bytes[payload_start];
            if ver == 0 && payload_start + 20 <= box_end {
                let timescale = u32::from_be_bytes([
                    bytes[payload_start + 12],
                    bytes[payload_start + 13],
                    bytes[payload_start + 14],
                    bytes[payload_start + 15],
                ]) as u64;
                let duration = u32::from_be_bytes([
                    bytes[payload_start + 16],
                    bytes[payload_start + 17],
                    bytes[payload_start + 18],
                    bytes[payload_start + 19],
                ]) as u64;
                if let Some(d) = duration.saturating_mul(1000).checked_div(timescale) {
                    return Some(d);
                }
            } else if ver == 1 && payload_start + 32 <= box_end {
                let timescale = u32::from_be_bytes([
                    bytes[payload_start + 20],
                    bytes[payload_start + 21],
                    bytes[payload_start + 22],
                    bytes[payload_start + 23],
                ]) as u64;
                let duration = u64::from_be_bytes([
                    bytes[payload_start + 24],
                    bytes[payload_start + 25],
                    bytes[payload_start + 26],
                    bytes[payload_start + 27],
                    bytes[payload_start + 28],
                    bytes[payload_start + 29],
                    bytes[payload_start + 30],
                    bytes[payload_start + 31],
                ]);
                if let Some(d) = duration.saturating_mul(1000).checked_div(timescale) {
                    return Some(d);
                }
            }
        }
        if box_end <= off {
            return None;
        }
        off = box_end;
    }
    None
}

/// Wraps a PNG payload (`1..=256 px`) inside a standard Windows `.ico` container (zero deps).
pub fn wrap_png_as_ico(png_bytes: &[u8], width: u32, height: u32) -> Result<Vec<u8>, ConvertError> {
    const PNG_SIG: [u8; 8] = [137, 80, 78, 71, 13, 10, 26, 10];
    if width == 0
        || height == 0
        || width > 256
        || height > 256
        || png_bytes.len() < PNG_SIG.len()
        || png_bytes[..8] != PNG_SIG
    {
        return Err(ConvertError::InvalidIcoInput);
    }
    let size_u32 = u32::try_from(png_bytes.len()).map_err(|_| ConvertError::InvalidIcoInput)?;
    let mut out = Vec::with_capacity(22 + png_bytes.len());
    out.extend_from_slice(&0u16.to_le_bytes()); // reserved
    out.extend_from_slice(&1u16.to_le_bytes()); // type: 1 = icon
    out.extend_from_slice(&1u16.to_le_bytes()); // image count: 1
    out.push(if width == 256 { 0 } else { width as u8 });
    out.push(if height == 256 { 0 } else { height as u8 });
    out.push(0); // color count
    out.push(0); // reserved
    out.extend_from_slice(&1u16.to_le_bytes()); // planes
    out.extend_from_slice(&32u16.to_le_bytes()); // bpp
    out.extend_from_slice(&size_u32.to_le_bytes()); // bytes in resource
    out.extend_from_slice(&22u32.to_le_bytes()); // offset
    out.extend_from_slice(png_bytes);
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_test_wav(seconds: u32) -> Vec<u8> {
        let info = WavInfo {
            audio_format: 1,
            channels: 1,
            sample_rate: 8_000,
            bits_per_sample: 16,
            block_align: 2,
            data_offset: 44,
            data_len: (seconds * 8_000 * 2) as usize,
            duration_ms: u64::from(seconds) * 1000,
            bitrate_kbps: 128,
        };
        let mut pcm = Vec::with_capacity(info.data_len);
        for i in 0..(seconds * 8_000) {
            pcm.extend_from_slice(&(i as i16).to_le_bytes());
        }
        build_wav_file(&info, &pcm)
    }

    #[test]
    fn pdf_page_range_parser_handles_valid_and_rejects_invalid() {
        assert_eq!(parse_page_range("", 5, false).unwrap(), vec![1, 2, 3, 4, 5]);
        assert_eq!(
            parse_page_range("1, 3-5, 8-end", 10, false).unwrap(),
            vec![1, 3, 4, 5, 8, 9, 10]
        );
        assert_eq!(parse_page_range("2, 2, 1", 4, false).unwrap(), vec![1, 2]);
        assert_eq!(
            parse_page_range("0", 5, false),
            Err(ConvertError::PageOutOfBounds { page: 0, max: 5 })
        );
        assert_eq!(
            parse_page_range("6", 5, false),
            Err(ConvertError::PageOutOfBounds { page: 6, max: 5 })
        );
        assert_eq!(
            parse_page_range("5-2", 5, false),
            Err(ConvertError::InvalidRangeSyntax)
        );
        assert_eq!(
            parse_page_range("1-3", 3, true),
            Err(ConvertError::CannotDeleteAllPages)
        );
    }

    #[test]
    fn audio_timestamp_parser_and_wav_trim_split_are_exact() {
        assert_eq!(parse_audio_timestamp_ms("01:25").unwrap(), 85_000);
        assert_eq!(parse_audio_timestamp_ms("01:02:03.5").unwrap(), 3_723_500);
        assert_eq!(parse_audio_timestamp_ms("75").unwrap(), 75_000);
        assert!(parse_audio_timestamp_ms("-5").is_err());
        assert!(parse_audio_timestamp_ms("01:75").is_err());

        let wav = make_test_wav(4); // 4 seconds at 8kHz mono 16-bit
        let info = inspect_wav_header(&wav).unwrap();
        assert_eq!(info.duration_ms, 4_000);
        assert_eq!(info.sample_rate, 8_000);

        let trimmed = trim_wav_bytes(&wav, 1_000, 3_000).unwrap();
        let t_info = inspect_wav_header(&trimmed).unwrap();
        assert_eq!(t_info.duration_ms, 2_000);
        assert_eq!(t_info.data_len % (t_info.block_align as usize), 0);

        let (p1, p2) = split_wav_bytes(&wav, 1_500).unwrap();
        assert_eq!(inspect_wav_header(&p1).unwrap().duration_ms, 1_500);
        assert_eq!(inspect_wav_header(&p2).unwrap().duration_ms, 2_500);

        assert_eq!(
            trim_wav_bytes(&wav, 3_000, 1_000),
            Err(ConvertError::InvalidTrimBounds)
        );
        assert_eq!(
            split_wav_bytes(&wav, 4_000),
            Err(ConvertError::InvalidSplitPoint)
        );
    }

    #[test]
    fn cancel_token_disk_budget_and_zip_policy_work() {
        let tok = CancelToken::new();
        assert!(!tok.is_cancelled());
        tok.cancel();
        assert!(tok.is_cancelled());

        assert!(check_disk_budget(50 * 1024 * 1024, 10 * 1024 * 1024).is_ok());
        assert_eq!(
            check_disk_budget(10 * 1024 * 1024, 10 * 1024 * 1024),
            Err(ConvertError::DiskSpaceLow)
        );
        assert!(!should_bundle_as_zip(5));
        assert!(should_bundle_as_zip(6));
    }

    #[test]
    fn srt_vtt_roundtrip_and_invalid_rejected() {
        let srt = "1\r\n00:00:01,250 --> 00:00:04,500\r\nHalo dunia\r\n\r\n2\r\n00:00:05,000 --> 00:00:06,100\r\nBaris dua\r\n";
        let vtt = srt_to_vtt(srt).unwrap();
        assert!(vtt.starts_with("WEBVTT\n\n"));
        assert!(vtt.contains("00:00:01.250 --> 00:00:04.500"));
        let back = vtt_to_srt(&vtt).unwrap();
        assert!(back.contains("1\n00:00:01,250 --> 00:00:04,500\nHalo dunia"));
        assert!(back.contains("2\n00:00:05,000 --> 00:00:06,100\nBaris dua"));
        assert_eq!(srt_to_vtt("plain text"), Err(ConvertError::InvalidSubtitle));
        assert_eq!(vtt_to_srt("WEBVTT\n\n"), Err(ConvertError::InvalidSubtitle));
    }

    #[test]
    fn srt_to_vtt_preserves_commas_in_dialogue_containing_arrow() {
        let srt = "1\n00:00:01,000 --> 00:00:02,500\nfoo, bar --> baz, qux\n";
        let vtt = srt_to_vtt(srt).expect("srt to vtt");
        assert!(vtt.contains("00:00:01.000 --> 00:00:02.500"));
        assert!(vtt.contains("foo, bar --> baz, qux"));
        assert!(sanitize_output_suffix("compact_2").is_ok());
        assert!(sanitize_output_suffix("../evil").is_err());
        assert!(sanitize_output_suffix("a\\b").is_err());
        assert!(sanitize_output_suffix("a/b").is_err());
        assert!(sanitize_output_suffix("").is_err());
    }

    #[test]
    fn id3_strip_and_audio_mp4_ico_headers_work() {
        let mut mp3 = vec![b'I', b'D', b'3', 3, 0, 0, 0, 0, 0, 5];
        mp3.extend_from_slice(b"abcde");
        mp3.extend_from_slice(&[0xFF, 0xFB, 0x90, 0x00]);
        mp3.extend_from_slice(&[0u8; 12]);
        let audio_len = 16usize;
        let mut id3v1 = vec![0u8; 128];
        id3v1[0..3].copy_from_slice(b"TAG");
        mp3.extend_from_slice(&id3v1);

        let info = inspect_mp3_header(&mp3, Some(mp3.len() as u64)).unwrap();
        assert_eq!(info.format, "MP3");
        assert_eq!(info.sample_rate, 44_100);
        assert_eq!(info.bitrate_kbps, Some(128));
        assert!(format_audio_header_badge(&info).contains("44.1 kHz"));

        let (stripped, removed) = strip_id3_tags(&mp3).unwrap();
        assert_eq!(removed, 15 + 128);
        assert_eq!(stripped.len(), audio_len);

        let mut flac = vec![b'f', b'L', b'a', b'C', 0x80, 0, 0, 34];
        let mut si = [0u8; 34];
        let sr = 44_100u32;
        si[10] = (sr >> 12) as u8;
        si[11] = (sr >> 4) as u8;
        si[12] = ((sr & 0x0F) as u8) << 4 | (1 << 1);
        si[13] = 0xF0;
        si[14..18].copy_from_slice(&88_200u32.to_be_bytes());
        flac.extend_from_slice(&si);
        let finfo = inspect_flac_header(&flac).unwrap();
        assert_eq!(finfo.duration_ms, Some(2_000));
        assert_eq!(finfo.channels, 2);
        assert_eq!(finfo.bits_per_sample, Some(16));

        let mut mvhd = Vec::new();
        mvhd.extend_from_slice(&28u32.to_be_bytes());
        mvhd.extend_from_slice(b"mvhd");
        mvhd.extend_from_slice(&[0u8; 12]);
        mvhd.extend_from_slice(&1000u32.to_be_bytes());
        mvhd.extend_from_slice(&12_500u32.to_be_bytes());
        let mut moov = Vec::new();
        moov.extend_from_slice(&((8 + mvhd.len()) as u32).to_be_bytes());
        moov.extend_from_slice(b"moov");
        moov.extend_from_slice(&mvhd);
        assert_eq!(inspect_mp4_duration_ms(&moov), Some(12_500));

        let fake_png = [137u8, 80, 78, 71, 13, 10, 26, 10, 0, 0, 0, 0];
        let ico = wrap_png_as_ico(&fake_png, 256, 256).unwrap();
        assert_eq!(ico[2], 1);
        assert_eq!(ico[6], 0);
        assert!(wrap_png_as_ico(b"not png", 32, 32).is_err());
        assert!(wrap_png_as_ico(&fake_png, 512, 512).is_err());
    }
}
