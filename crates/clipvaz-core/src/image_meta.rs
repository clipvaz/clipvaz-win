//! Pure-Rust lossless binary metadata stripper for PNG, JPEG, and WebP images.
//! Never decodes or re-encodes pixel bitstreams; fails closed on malformed containers.
//! Metadata removal does not detect or remove invisible pixel watermarks (e.g. SynthID).

/// Maximum image file size accepted for in-memory lossless metadata stripping (64 MiB).
pub const MAX_IMAGE_META_BYTES: u64 = 64 * 1024 * 1024;

/// Metadata removal policy.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImageMetaStripMode {
    /// Remove Content Credentials (C2PA), IPTC `DigitalSourceType` XMP tags, and known AI
    /// generator prompt/tool metadata while keeping GPS, camera EXIF, dates, copyright, ICC, and orientation.
    AiLabelsOnly,
    /// Remove all non-essential metadata (EXIF, GPS, XMP, IPTC, C2PA, comments, software, timestamps)
    /// while preserving ICC color profile and orientation.
    AllMetadata,
}

/// Detected container format for metadata stripping.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImageMetaFormat {
    Png,
    Jpeg,
    Webp,
}

impl ImageMetaFormat {
    pub const fn ext(self) -> &'static str {
        match self {
            Self::Png => "png",
            Self::Jpeg => "jpg",
            Self::Webp => "webp",
        }
    }
}

/// Output produced by [`strip_image_metadata`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImageMetaStripOutput {
    pub format: ImageMetaFormat,
    pub bytes: Vec<u8>,
    pub removed_chunks: usize,
}

/// Detects PNG, JPEG, or WebP from magic bytes.
pub fn detect_image_meta_format(bytes: &[u8]) -> Option<ImageMetaFormat> {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some(ImageMetaFormat::Png)
    } else if bytes.starts_with(&[0xFF, 0xD8]) {
        Some(ImageMetaFormat::Jpeg)
    } else if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        Some(ImageMetaFormat::Webp)
    } else {
        None
    }
}

/// Losslessly strips metadata from a PNG, JPEG, or WebP byte slice.
pub fn strip_image_metadata(
    bytes: &[u8],
    mode: ImageMetaStripMode,
) -> Result<ImageMetaStripOutput, &'static str> {
    if bytes.is_empty() {
        return Err("Image file is empty");
    }
    if bytes.len() as u64 > MAX_IMAGE_META_BYTES {
        return Err("Image exceeds 64 MB metadata strip limit");
    }
    match detect_image_meta_format(bytes) {
        Some(ImageMetaFormat::Png) => strip_png(bytes, mode),
        Some(ImageMetaFormat::Jpeg) => strip_jpeg(bytes, mode),
        Some(ImageMetaFormat::Webp) => strip_webp(bytes, mode),
        None => Err("Unsupported image format (expected PNG, JPEG, or WebP)"),
    }
}

fn contains_ascii_ci(haystack: &[u8], needle_lower: &[u8]) -> bool {
    if needle_lower.is_empty() || haystack.len() < needle_lower.len() {
        return false;
    }
    haystack
        .windows(needle_lower.len())
        .any(|w| w.eq_ignore_ascii_case(needle_lower))
}

fn has_ai_xmp_marker(payload: &[u8]) -> bool {
    contains_ascii_ci(payload, b"digitalsourcetype")
        || contains_ascii_ci(payload, b"trainedalgorithmicmedia")
        || contains_ascii_ci(payload, b"c2pa")
}

fn has_ai_text_marker(payload: &[u8]) -> bool {
    has_ai_xmp_marker(payload)
        || contains_ascii_ci(payload, b"stable diffusion")
        || contains_ascii_ci(payload, b"comfyui")
        || contains_ascii_ci(payload, b"midjourney")
        || contains_ascii_ci(payload, b"dall-e")
        || contains_ascii_ci(payload, b"adobe firefly")
        || contains_ascii_ci(payload, b"generative fill")
}

fn is_ai_png_keyword(key_lower: &[u8]) -> bool {
    matches!(
        key_lower,
        b"parameters"
            | b"prompt"
            | b"workflow"
            | b"negative_prompt"
            | b"comfyui"
            | b"sd-metadata"
            | b"dream"
            | b"software"
            | b"credit"
    )
}

fn strip_png(bytes: &[u8], mode: ImageMetaStripMode) -> Result<ImageMetaStripOutput, &'static str> {
    const SIG: &[u8] = b"\x89PNG\r\n\x1a\n";
    let mut out = Vec::with_capacity(bytes.len());
    out.extend_from_slice(SIG);
    let mut pos = SIG.len();
    let mut removed = 0usize;
    let mut saw_ihdr = false;
    let mut saw_iend = false;

    while pos < bytes.len() {
        let header_end = pos.checked_add(8).ok_or("Truncated PNG chunk header")?;
        if header_end > bytes.len() {
            return Err("Truncated PNG chunk header");
        }
        let len = u32::from_be_bytes([bytes[pos], bytes[pos + 1], bytes[pos + 2], bytes[pos + 3]])
            as usize;
        let ctype: [u8; 4] = [
            bytes[pos + 4],
            bytes[pos + 5],
            bytes[pos + 6],
            bytes[pos + 7],
        ];
        let data_end = header_end
            .checked_add(len)
            .ok_or("PNG chunk length overflow")?;
        let chunk_end = data_end.checked_add(4).ok_or("PNG chunk CRC overflow")?;
        if chunk_end > bytes.len() {
            return Err("Truncated PNG chunk payload");
        }
        let data = &bytes[header_end..data_end];
        if &ctype == b"IHDR" {
            saw_ihdr = true;
        }
        if &ctype == b"IEND" {
            saw_iend = true;
        }

        let drop_chunk = match mode {
            ImageMetaStripMode::AllMetadata => matches!(
                &ctype,
                b"tEXt" | b"zTXt" | b"iTXt" | b"eXIf" | b"tIME" | b"caBX"
            ),
            ImageMetaStripMode::AiLabelsOnly => should_drop_png_chunk_ai(&ctype, data),
        };

        if drop_chunk {
            removed += 1;
        } else {
            out.extend_from_slice(&bytes[pos..chunk_end]);
        }
        pos = chunk_end;
        if saw_iend {
            break;
        }
    }

    if !saw_ihdr || !saw_iend {
        return Err("Invalid PNG structure (missing IHDR or IEND)");
    }
    Ok(ImageMetaStripOutput {
        format: ImageMetaFormat::Png,
        bytes: out,
        removed_chunks: removed,
    })
}

fn should_drop_png_chunk_ai(ctype: &[u8; 4], data: &[u8]) -> bool {
    if ctype == b"caBX" {
        return true;
    }
    if !matches!(ctype, b"tEXt" | b"zTXt" | b"iTXt") {
        return false;
    }
    let sep = data.iter().position(|&b| b == 0).unwrap_or(data.len());
    let key_lower = data[..sep].to_ascii_lowercase();
    if is_ai_png_keyword(&key_lower) {
        return true;
    }
    let rest = data.get(sep + 1..).unwrap_or(&[]);
    if key_lower == b"xml:com.adobe.xmp" {
        return has_ai_xmp_marker(rest);
    }
    if key_lower == b"comment" || key_lower == b"description" {
        return has_ai_text_marker(rest);
    }
    false
}

/// Parses TIFF EXIF Orientation tag (`0x0112`) from an `APP1` `"Exif\0\0"` payload.
pub fn extract_exif_orientation(exif_payload: &[u8]) -> Option<u16> {
    let tiff = exif_payload.strip_prefix(b"Exif\0\0")?;
    if tiff.len() < 8 {
        return None;
    }
    let le = match &tiff[0..2] {
        b"II" => true,
        b"MM" => false,
        _ => return None,
    };
    let read_u16 = |off: usize| -> Option<u16> {
        let s = tiff.get(off..off + 2)?;
        Some(if le {
            u16::from_le_bytes([s[0], s[1]])
        } else {
            u16::from_be_bytes([s[0], s[1]])
        })
    };
    let read_u32 = |off: usize| -> Option<u32> {
        let s = tiff.get(off..off + 4)?;
        Some(if le {
            u32::from_le_bytes([s[0], s[1], s[2], s[3]])
        } else {
            u32::from_be_bytes([s[0], s[1], s[2], s[3]])
        })
    };
    if read_u16(2)? != 42 {
        return None;
    }
    let ifd_off = read_u32(4)? as usize;
    let count = read_u16(ifd_off)? as usize;
    for i in 0..count.min(256) {
        let entry = ifd_off.checked_add(2 + i * 12)?;
        let tag = read_u16(entry)?;
        if tag == 0x0112 {
            let val = read_u16(entry + 8)?;
            if (1..=8).contains(&val) {
                return Some(val);
            }
            return None;
        }
    }
    None
}

/// Shared bounded JPEG segment walker (stops at SOS `0xDA` or EOI `0xD9`).
/// Guaranteed to terminate because `pos` strictly advances past each marker.
fn walk_jpeg_segments<'a>(
    bytes: &'a [u8],
    mut visit: impl FnMut(u8, usize, usize, &'a [u8]) -> Result<bool, &'static str>,
) -> Result<bool, &'static str> {
    if bytes.len() < 4 || bytes[0] != 0xFF || bytes[1] != 0xD8 {
        return Err("Invalid JPEG header");
    }
    let mut pos = 2usize;
    while pos < bytes.len() {
        if bytes[pos] != 0xFF {
            return Err("Malformed JPEG marker stream");
        }
        let marker_start = pos;
        while pos < bytes.len() && bytes[pos] == 0xFF {
            pos += 1;
        }
        if pos >= bytes.len() {
            return Err("Truncated JPEG marker");
        }
        let marker = bytes[pos];
        pos += 1;
        if marker == 0xDA || marker == 0xD9 {
            return visit(marker, marker_start, pos, &[]);
        }
        if marker == 0x01 || (0xD0..=0xD8).contains(&marker) {
            if !visit(marker, marker_start, pos, &[])? {
                return Ok(false);
            }
            continue;
        }
        let len_end = pos.checked_add(2).ok_or("Truncated JPEG segment length")?;
        if len_end > bytes.len() {
            return Err("Truncated JPEG segment length");
        }
        let seg_len = u16::from_be_bytes([bytes[pos], bytes[pos + 1]]) as usize;
        if seg_len < 2 {
            return Err("Invalid JPEG segment length");
        }
        let seg_end = pos.checked_add(seg_len).ok_or("JPEG segment overflow")?;
        if seg_end > bytes.len() {
            return Err("Truncated JPEG segment payload");
        }
        if !visit(marker, marker_start, seg_end, &bytes[len_end..seg_end])? {
            return Ok(false);
        }
        pos = seg_end;
    }
    Ok(false)
}

/// Read-only camera metadata extracted from JPEG EXIF (never exposes GPS coordinates).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ExifSummary {
    pub make: Option<String>,
    pub model: Option<String>,
    pub date_time: Option<String>,
    pub has_gps: bool,
}

impl ExifSummary {
    pub fn format_compact(&self) -> Option<String> {
        let mut parts = Vec::new();
        match (&self.make, &self.model) {
            (Some(mk), Some(md)) if md.to_ascii_lowercase().contains(&mk.to_ascii_lowercase()) => {
                parts.push(md.clone());
            }
            (Some(mk), Some(md)) => parts.push(format!("{mk} {md}")),
            (None, Some(md)) => parts.push(md.clone()),
            (Some(mk), None) => parts.push(mk.clone()),
            (None, None) => {}
        }
        if let Some(ref dt) = self.date_time {
            parts.push(dt.clone());
        }
        if self.has_gps {
            parts.push("GPS present".to_owned());
        }
        if parts.is_empty() {
            None
        } else {
            Some(parts.join(" · "))
        }
    }
}

/// Extracts bounded read-only camera EXIF metadata (`Make`, `Model`, `DateTime`, `has_gps`).
pub fn detect_jpeg_exif_summary(bytes: &[u8]) -> Option<ExifSummary> {
    let mut summary = None;
    let _ = walk_jpeg_segments(bytes, |marker, _s, _e, payload| {
        if marker == 0xDA || marker == 0xD9 {
            return Ok(false);
        }
        if marker == 0xE1
            && let Some(exif) = parse_exif_summary_tiff(payload)
        {
            summary = Some(exif);
            return Ok(false);
        }
        Ok(true)
    });
    summary
}

fn parse_exif_summary_tiff(exif_payload: &[u8]) -> Option<ExifSummary> {
    let tiff = exif_payload.strip_prefix(b"Exif\0\0")?;
    if tiff.len() < 8 {
        return None;
    }
    let le = match &tiff[0..2] {
        b"II" => true,
        b"MM" => false,
        _ => return None,
    };
    let read_u16 = |off: usize| -> Option<u16> {
        let s = tiff.get(off..off + 2)?;
        Some(if le {
            u16::from_le_bytes([s[0], s[1]])
        } else {
            u16::from_be_bytes([s[0], s[1]])
        })
    };
    let read_u32 = |off: usize| -> Option<u32> {
        let s = tiff.get(off..off + 4)?;
        Some(if le {
            u32::from_le_bytes([s[0], s[1], s[2], s[3]])
        } else {
            u32::from_be_bytes([s[0], s[1], s[2], s[3]])
        })
    };
    let read_ascii = |count: usize, val_off_field: usize| -> Option<String> {
        if count == 0 || count > 128 {
            return None;
        }
        let slice = if count <= 4 {
            tiff.get(val_off_field..val_off_field + count)?
        } else {
            let off = read_u32(val_off_field)? as usize;
            tiff.get(off..off.checked_add(count)?)?
        };
        let end = slice.iter().position(|&b| b == 0).unwrap_or(slice.len());
        let s = String::from_utf8_lossy(&slice[..end]).trim().to_owned();
        if s.is_empty() { None } else { Some(s) }
    };
    if read_u16(2)? != 42 {
        return None;
    }
    let ifd_off = read_u32(4)? as usize;
    let count = read_u16(ifd_off)? as usize;
    let mut out = ExifSummary::default();
    for i in 0..count.min(256) {
        let entry = ifd_off.checked_add(2 + i * 12)?;
        let tag = read_u16(entry)?;
        let ty = read_u16(entry + 2)?;
        let cnt = read_u32(entry + 4)? as usize;
        match tag {
            0x010F if ty == 2 => out.make = read_ascii(cnt, entry + 8),
            0x0110 if ty == 2 => out.model = read_ascii(cnt, entry + 8),
            0x0132 if ty == 2 => out.date_time = read_ascii(cnt, entry + 8),
            0x8825 => out.has_gps = true,
            _ => {}
        }
    }
    if out.format_compact().is_some() {
        Some(out)
    } else {
        None
    }
}

/// Scans a JPEG header for an `APP1` EXIF Orientation tag (`0x0112`).
/// Strictly bounded and fail-closed on malformed marker streams.
pub fn detect_jpeg_exif_orientation(bytes: &[u8]) -> Option<u16> {
    let mut found = None;
    let _ = walk_jpeg_segments(bytes, |marker, _start, _end, payload| {
        if marker == 0xDA || marker == 0xD9 {
            return Ok(false);
        }
        if marker == 0xE1
            && let Some(orient) = extract_exif_orientation(payload)
        {
            found = Some(orient);
            return Ok(false);
        }
        Ok(true)
    });
    found
}
fn build_minimal_orientation_app1(orientation: u16) -> [u8; 34] {
    let mut seg = [0u8; 34];
    // FF E1 + length (32 = 0x0020)
    seg[0] = 0xFF;
    seg[1] = 0xE1;
    seg[2] = 0x00;
    seg[3] = 0x20;
    // "Exif\0\0"
    seg[4..10].copy_from_slice(b"Exif\0\0");
    // TIFF little-endian header: "II", 42, IFD0 offset = 8
    seg[10..12].copy_from_slice(b"II");
    seg[12..14].copy_from_slice(&42u16.to_le_bytes());
    seg[14..18].copy_from_slice(&8u32.to_le_bytes());
    // IFD0: 1 entry
    seg[18..20].copy_from_slice(&1u16.to_le_bytes());
    // Tag 0x0112 (Orientation), type SHORT (3), count 1, value
    seg[20..22].copy_from_slice(&0x0112u16.to_le_bytes());
    seg[22..24].copy_from_slice(&3u16.to_le_bytes());
    seg[24..28].copy_from_slice(&1u32.to_le_bytes());
    seg[28..30].copy_from_slice(&orientation.to_le_bytes());
    // Next IFD offset = 0 (bytes 30..34 already zero)
    seg
}

fn strip_jpeg(
    bytes: &[u8],
    mode: ImageMetaStripMode,
) -> Result<ImageMetaStripOutput, &'static str> {
    let mut out = Vec::with_capacity(bytes.len());
    out.extend_from_slice(&[0xFF, 0xD8]);
    let mut removed = 0usize;
    let mut saw_sos = false;

    walk_jpeg_segments(bytes, |marker, marker_start, seg_end, payload| {
        // Entropy-coded scan starts at SOS: copy verbatim to EOF.
        if marker == 0xDA {
            out.extend_from_slice(&bytes[marker_start..]);
            saw_sos = true;
            return Ok(false);
        }
        if marker == 0xD9 {
            out.extend_from_slice(&bytes[marker_start..seg_end]);
            return Ok(false);
        }
        // Standalone markers without payload length.
        if marker == 0x01 || (0xD0..=0xD8).contains(&marker) {
            out.extend_from_slice(&bytes[marker_start..seg_end]);
            return Ok(true);
        }

        match (mode, marker) {
            (ImageMetaStripMode::AllMetadata, 0xE1) => {
                // Keep only Orientation tag when non-default so photos never rotate sideways.
                if let Some(orient) = extract_exif_orientation(payload)
                    && orient != 1
                {
                    out.extend_from_slice(&build_minimal_orientation_app1(orient));
                }
                removed += 1;
            }
            (ImageMetaStripMode::AllMetadata, 0xEB | 0xED | 0xFE) => {
                removed += 1;
            }
            (ImageMetaStripMode::AiLabelsOnly, 0xE1) => {
                let is_xmp = payload.starts_with(b"http://ns.adobe.com/xap/1.0/\0")
                    || payload.starts_with(b"http://ns.adobe.com/xmp/extension/\0");
                if is_xmp && has_ai_xmp_marker(payload) {
                    removed += 1;
                } else {
                    out.extend_from_slice(&bytes[marker_start..seg_end]);
                }
            }
            (ImageMetaStripMode::AiLabelsOnly, 0xEB) => {
                if contains_ascii_ci(payload, b"c2pa") {
                    removed += 1;
                } else {
                    out.extend_from_slice(&bytes[marker_start..seg_end]);
                }
            }
            (ImageMetaStripMode::AiLabelsOnly, 0xED) => {
                if has_ai_xmp_marker(payload) {
                    removed += 1;
                } else {
                    out.extend_from_slice(&bytes[marker_start..seg_end]);
                }
            }
            (ImageMetaStripMode::AiLabelsOnly, 0xFE) if has_ai_text_marker(payload) => {
                removed += 1;
            }
            _ => {
                out.extend_from_slice(&bytes[marker_start..seg_end]);
            }
        }
        Ok(true)
    })?;

    if !saw_sos && !bytes.ends_with(&[0xFF, 0xD9]) {
        return Err("Invalid JPEG structure (missing scan data or EOI)");
    }
    Ok(ImageMetaStripOutput {
        format: ImageMetaFormat::Jpeg,
        bytes: out,
        removed_chunks: removed,
    })
}

fn strip_webp(
    bytes: &[u8],
    mode: ImageMetaStripMode,
) -> Result<ImageMetaStripOutput, &'static str> {
    if bytes.len() < 12 || &bytes[0..4] != b"RIFF" || &bytes[8..12] != b"WEBP" {
        return Err("Invalid WebP RIFF header");
    }
    let riff_size = u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]) as usize;
    let total_end = riff_size.checked_add(8).ok_or("WebP RIFF size overflow")?;
    if total_end > bytes.len() || total_end < 12 {
        return Err("Truncated WebP RIFF container");
    }

    let mut out = Vec::with_capacity(bytes.len());
    out.extend_from_slice(&bytes[0..12]);
    let mut pos = 12usize;
    let mut removed = 0usize;
    let mut dropped_exif = false;
    let mut dropped_xmp = false;
    let mut vp8x_flag_offset: Option<usize> = None;

    while pos < total_end {
        let hdr_end = pos.checked_add(8).ok_or("Truncated WebP chunk header")?;
        if hdr_end > total_end {
            return Err("Truncated WebP chunk header");
        }
        let fourcc = &bytes[pos..pos + 4];
        let chunk_size = u32::from_le_bytes([
            bytes[pos + 4],
            bytes[pos + 5],
            bytes[pos + 6],
            bytes[pos + 7],
        ]) as usize;
        let pad = chunk_size & 1;
        let data_end = hdr_end
            .checked_add(chunk_size)
            .ok_or("WebP chunk size overflow")?;
        let next_pos = data_end.checked_add(pad).ok_or("WebP chunk pad overflow")?;
        if data_end > total_end {
            return Err("Truncated WebP chunk payload");
        }
        let payload = &bytes[hdr_end..data_end];
        let drop_chunk = match (mode, fourcc) {
            (ImageMetaStripMode::AllMetadata, b"EXIF") => {
                dropped_exif = true;
                true
            }
            (ImageMetaStripMode::AllMetadata, b"XMP ") => {
                dropped_xmp = true;
                true
            }
            (ImageMetaStripMode::AiLabelsOnly, b"XMP ") if has_ai_xmp_marker(payload) => {
                dropped_xmp = true;
                true
            }
            _ => false,
        };

        if drop_chunk {
            removed += 1;
        } else {
            if fourcc == b"VP8X" && chunk_size >= 10 {
                vp8x_flag_offset = Some(out.len() + 8);
            }
            out.extend_from_slice(&bytes[pos..data_end]);
            if pad == 1 {
                out.push(0);
            }
        }
        pos = next_pos;
    }

    if let Some(off) = vp8x_flag_offset {
        if dropped_exif {
            out[off] &= !0x08;
        }
        if dropped_xmp {
            out[off] &= !0x04;
        }
    }
    let new_riff_size = (out.len() - 8) as u32;
    out[4..8].copy_from_slice(&new_riff_size.to_le_bytes());

    Ok(ImageMetaStripOutput {
        format: ImageMetaFormat::Webp,
        bytes: out,
        removed_chunks: removed,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn png_chunk(ctype: &[u8; 4], data: &[u8]) -> Vec<u8> {
        let mut out = Vec::with_capacity(12 + data.len());
        out.extend_from_slice(&(data.len() as u32).to_be_bytes());
        out.extend_from_slice(ctype);
        out.extend_from_slice(data);
        out.extend_from_slice(&[0xDE, 0xAD, 0xBE, 0xEF]); // dummy CRC preserved verbatim
        out
    }

    fn sample_png() -> Vec<u8> {
        let mut b = Vec::from(b"\x89PNG\r\n\x1a\n".as_slice());
        b.extend_from_slice(&png_chunk(b"IHDR", &[0; 13]));
        b.extend_from_slice(&png_chunk(b"iCCP", b"sRGB\0\0"));
        b.extend_from_slice(&png_chunk(b"caBX", b"c2pa-manifest-bytes"));
        b.extend_from_slice(&png_chunk(b"tEXt", b"parameters\0steps: 20, cfg: 7"));
        b.extend_from_slice(&png_chunk(b"tEXt", b"Author\0Alice"));
        b.extend_from_slice(&png_chunk(b"eXIf", b"GPS-DATA"));
        b.extend_from_slice(&png_chunk(b"IDAT", b"PIXEL-DATA-EXACT"));
        b.extend_from_slice(&png_chunk(b"IEND", b""));
        b
    }

    fn jpeg_seg(marker: u8, payload: &[u8]) -> Vec<u8> {
        let mut out = Vec::with_capacity(4 + payload.len());
        out.extend_from_slice(&[0xFF, marker]);
        out.extend_from_slice(&((payload.len() + 2) as u16).to_be_bytes());
        out.extend_from_slice(payload);
        out
    }

    fn sample_jpeg_with_orientation(orient: u16) -> Vec<u8> {
        let mut exif = b"Exif\0\0II".to_vec();
        exif.extend_from_slice(&42u16.to_le_bytes());
        exif.extend_from_slice(&8u32.to_le_bytes());
        exif.extend_from_slice(&1u16.to_le_bytes());
        exif.extend_from_slice(&0x0112u16.to_le_bytes());
        exif.extend_from_slice(&3u16.to_le_bytes());
        exif.extend_from_slice(&1u32.to_le_bytes());
        exif.extend_from_slice(&orient.to_le_bytes());
        exif.extend_from_slice(&[0, 0]);
        exif.extend_from_slice(&0u32.to_le_bytes());
        exif.extend_from_slice(b"GPS-CAMERA-SECRET");

        let mut xmp = b"http://ns.adobe.com/xap/1.0/\0".to_vec();
        xmp.extend_from_slice(b"<xmp>DigitalSourceType=trainedAlgorithmicMedia</xmp>");
        let mut ext_xmp = b"http://ns.adobe.com/xmp/extension/\0".to_vec();
        ext_xmp.extend_from_slice(b"<xmp>c2pa:extended</xmp>");

        let mut b = vec![0xFF, 0xD8];
        b.extend_from_slice(&jpeg_seg(0xE0, b"JFIF\0\x01\x02"));
        b.extend_from_slice(&jpeg_seg(0xE1, &exif));
        b.extend_from_slice(&jpeg_seg(0xE1, &xmp));
        b.extend_from_slice(&jpeg_seg(0xE1, &ext_xmp));
        b.extend_from_slice(&jpeg_seg(0xE2, b"ICC_PROFILE\0raw-icc"));
        b.extend_from_slice(&jpeg_seg(0xEB, b"jumb\0c2pa-content-cred"));
        b.extend_from_slice(&jpeg_seg(0xED, b"IPTC-COPYRIGHT"));
        b.extend_from_slice(&[0xFF, 0xDA, 0x00, 0x08, 0x01, 0x02, 0x03, 0x04, 0xFF, 0xD9]);
        b
    }

    fn webp_chunk(fourcc: &[u8; 4], payload: &[u8]) -> Vec<u8> {
        let mut out = Vec::with_capacity(8 + payload.len() + 1);
        out.extend_from_slice(fourcc);
        out.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        out.extend_from_slice(payload);
        if payload.len() & 1 == 1 {
            out.push(0);
        }
        out
    }

    fn sample_webp() -> Vec<u8> {
        let mut body = Vec::new();
        body.extend_from_slice(b"WEBP");
        body.extend_from_slice(&webp_chunk(b"VP8X", &[0x2C, 0, 0, 0, 0, 0, 0, 0, 0, 0]));
        body.extend_from_slice(&webp_chunk(b"ICCP", b"icc-data"));
        body.extend_from_slice(&webp_chunk(b"EXIF", b"camera-gps"));
        body.extend_from_slice(&webp_chunk(b"XMP ", b"<xmp>c2pa DigitalSourceType</xmp>"));
        body.extend_from_slice(&webp_chunk(b"VP8 ", b"WEBP-PIXELS"));
        let mut out = Vec::with_capacity(8 + body.len());
        out.extend_from_slice(b"RIFF");
        out.extend_from_slice(&(body.len() as u32).to_le_bytes());
        out.extend_from_slice(&body);
        out
    }

    #[test]
    fn png_strip_modes_preserve_pixels_and_crc() {
        let src = sample_png();
        let ai = strip_image_metadata(&src, ImageMetaStripMode::AiLabelsOnly).unwrap();
        assert_eq!(ai.format, ImageMetaFormat::Png);
        assert_eq!(ai.removed_chunks, 2); // caBX + parameters
        assert!(ai.bytes.windows(16).any(|w| w == b"PIXEL-DATA-EXACT"));
        assert!(ai.bytes.windows(4).any(|w| w == b"iCCP"));
        assert!(ai.bytes.windows(5).any(|w| w == b"Alice"));
        assert!(ai.bytes.windows(8).any(|w| w == b"GPS-DATA"));
        assert!(!ai.bytes.windows(4).any(|w| w == b"caBX"));
        assert!(!ai.bytes.windows(10).any(|w| w == b"parameters"));

        let all = strip_image_metadata(&src, ImageMetaStripMode::AllMetadata).unwrap();
        assert!(all.bytes.windows(16).any(|w| w == b"PIXEL-DATA-EXACT"));
        assert!(all.bytes.windows(4).any(|w| w == b"iCCP"));
        assert!(!all.bytes.windows(5).any(|w| w == b"Alice"));
        assert!(!all.bytes.windows(8).any(|w| w == b"GPS-DATA"));
    }

    #[test]
    fn jpeg_strip_modes_preserve_scan_icc_and_orientation() {
        let src = sample_jpeg_with_orientation(6);
        let ai = strip_image_metadata(&src, ImageMetaStripMode::AiLabelsOnly).unwrap();
        assert!(ai.bytes.windows(17).any(|w| w == b"GPS-CAMERA-SECRET"));
        assert!(ai.bytes.windows(11).any(|w| w == b"ICC_PROFILE"));
        assert!(!ai.bytes.windows(17).any(|w| w == b"DigitalSourceType"));
        assert!(!ai.bytes.windows(13).any(|w| w == b"c2pa:extended"));
        assert!(!ai.bytes.windows(4).any(|w| w == b"c2pa"));

        let all = strip_image_metadata(&src, ImageMetaStripMode::AllMetadata).unwrap();
        assert!(all.bytes.windows(11).any(|w| w == b"ICC_PROFILE"));
        assert!(!all.bytes.windows(17).any(|w| w == b"GPS-CAMERA-SECRET"));
        assert!(!all.bytes.windows(14).any(|w| w == b"IPTC-COPYRIGHT"));
        // Minimal EXIF orientation APP1 preserved (value 6).
        let pos = all
            .bytes
            .windows(6)
            .position(|w| w == b"Exif\0\0")
            .expect("orientation exif preserved");
        assert_eq!(extract_exif_orientation(&all.bytes[pos..pos + 30]), Some(6));
        assert!(
            all.bytes
                .ends_with(&[0xFF, 0xDA, 0x00, 0x08, 0x01, 0x02, 0x03, 0x04, 0xFF, 0xD9])
        );
    }

    #[test]
    fn webp_strip_updates_vp8x_flags_and_riff_size() {
        let src = sample_webp();
        let ai = strip_image_metadata(&src, ImageMetaStripMode::AiLabelsOnly).unwrap();
        assert!(ai.bytes.windows(11).any(|w| w == b"WEBP-PIXELS"));
        assert!(ai.bytes.windows(10).any(|w| w == b"camera-gps"));
        assert!(!ai.bytes.windows(4).any(|w| w == b"XMP "));
        let vp8x_off = ai.bytes.windows(4).position(|w| w == b"VP8X").unwrap() + 8;
        assert_eq!(ai.bytes[vp8x_off] & 0x04, 0); // XMP cleared
        assert_ne!(ai.bytes[vp8x_off] & 0x08, 0); // EXIF kept
        let riff_len = u32::from_le_bytes([ai.bytes[4], ai.bytes[5], ai.bytes[6], ai.bytes[7]]);
        assert_eq!(riff_len as usize + 8, ai.bytes.len());

        let all = strip_image_metadata(&src, ImageMetaStripMode::AllMetadata).unwrap();
        assert!(all.bytes.windows(11).any(|w| w == b"WEBP-PIXELS"));
        assert!(all.bytes.windows(8).any(|w| w == b"icc-data"));
        assert!(!all.bytes.windows(4).any(|w| w == b"EXIF"));
        let vp8x_all = all.bytes.windows(4).position(|w| w == b"VP8X").unwrap() + 8;
        assert_eq!(all.bytes[vp8x_all] & 0x0C, 0); // both EXIF and XMP cleared
    }

    #[test]
    fn malformed_or_truncated_images_fail_closed() {
        assert!(strip_image_metadata(b"", ImageMetaStripMode::AllMetadata).is_err());
        assert!(strip_image_metadata(b"not an image", ImageMetaStripMode::AllMetadata).is_err());
        assert!(
            strip_image_metadata(
                b"\x89PNG\r\n\x1a\n\x00\x00\x00\x0DIHDR",
                ImageMetaStripMode::AllMetadata
            )
            .is_err()
        );
        assert!(
            strip_image_metadata(b"\xFF\xD8\xFF\xE1\xFF\xFF", ImageMetaStripMode::AllMetadata)
                .is_err()
        );
        assert!(
            strip_image_metadata(b"RIFF\xFF\x00\x00\x00WEBP", ImageMetaStripMode::AllMetadata)
                .is_err()
        );
    }

    #[test]
    fn detect_jpeg_exif_orientation_reads_valid_tag_and_fails_closed() {
        let rot6 = sample_jpeg_with_orientation(6);
        assert_eq!(detect_jpeg_exif_orientation(&rot6), Some(6));
        let rot3 = sample_jpeg_with_orientation(3);
        assert_eq!(detect_jpeg_exif_orientation(&rot3), Some(3));
        assert_eq!(
            detect_jpeg_exif_orientation(b"\xFF\xD8\xFF\xE1\xFF\xFF"),
            None
        );
        assert_eq!(detect_jpeg_exif_orientation(b"not a jpeg"), None);
    }
}
