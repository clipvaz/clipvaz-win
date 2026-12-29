//! Pure, zero-dependency Windows DIB (`CF_DIB` / `CF_DIBV5`) parser and bounded
//! thumbnail downscaler (`P3-04`, `AC-03.7`, `NEG-31`).
//! Validates dimensions, pixel ceilings, and byte bounds strictly BEFORE any allocation.

/// Maximum permitted image width or height in pixels (`AC-03.7`).
pub const MAX_IMAGE_DIM: u32 = 8_192;
/// Maximum permitted total decoded pixel count (32 MP, e.g. 8K UHD) (`AC-03.7`, `NEG-31`).
pub const MAX_IMAGE_PIXELS: u64 = 33_554_432;
/// Maximum raw DIB payload size accepted (32 MiB, matches daemon media ceiling).
pub const MAX_DIB_BYTES: usize = 32 * 1024 * 1024;
/// Minimum thumbnail bound requested over IPC.
pub const MIN_THUMB_DIM: u32 = 16;
/// Maximum thumbnail width returned over IPC (`1440 * 1280 * 4 = 7.03 MiB < 8 MiB` postcard frame cap).
pub const MAX_THUMB_WIDTH: u32 = 1_440;
/// Maximum thumbnail height returned over IPC (preserves crisp portrait A4 PDFs and HiDPI previews).
pub const MAX_THUMB_HEIGHT: u32 = 1_280;

const BI_RGB: u32 = 0;
const BI_BITFIELDS: u32 = 3;

/// Typed rejection reasons for untrusted DIB payloads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DibError {
    TruncatedHeader,
    InvalidHeaderSize,
    InvalidDimensions,
    PixelLimitExceeded,
    UnsupportedFormat,
    TruncatedPixels,
}

/// Validated metadata parsed from a `BITMAPINFOHEADER` / `BITMAPV4HEADER` / `BITMAPV5HEADER`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DibMetadata {
    pub width: u32,
    pub height: u32,
    pub bit_count: u16,
    pub top_down: bool,
    pub compression: u32,
    pub pixel_offset: usize,
    pub row_stride: usize,
    /// Channel masks `[r, g, b, a]` used when `compression == BI_BITFIELDS`.
    pub masks: [u32; 4],
}

/// Aspect-ratio-preserving premultiplied BGRA8 thumbnail ready for `Canvas` blitting.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ThumbnailBgra {
    pub width: u32,
    pub height: u32,
    pub orig_width: u32,
    pub orig_height: u32,
    pub bgra_premul: Vec<u8>,
}

/// Premultiplied-alpha-safe RGB color inversion for quick dark/light icon contrast checks.
pub fn invert_bgra_rgb(src: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(src.len());
    let (chunks, rem) = src.as_chunks::<4>();
    for px in chunks {
        let a = px[3];
        out.push(a.saturating_sub(px[0]));
        out.push(a.saturating_sub(px[1]));
        out.push(a.saturating_sub(px[2]));
        out.push(a);
    }
    out.extend_from_slice(rem);
    out
}

/// Returns `true` if any pixel in a BGRA8 buffer has alpha `< 255`.
pub fn has_transparent_pixels(bgra: &[u8]) -> bool {
    if bgra.len() < 4 || !bgra.len().is_multiple_of(4) {
        return false;
    }
    bgra.as_chunks::<4>().0.iter().any(|px| px[3] < 255)
}

/// Applies TIFF EXIF Orientation (`1..=8`) to a premultiplied BGRA8 thumbnail.
/// Orientation `1` or out-of-range values return the thumbnail unchanged.
pub fn apply_exif_orientation_bgra(thumb: ThumbnailBgra, orientation: u16) -> ThumbnailBgra {
    if !(2..=8).contains(&orientation) || thumb.width == 0 || thumb.height == 0 {
        return thumb;
    }
    let w = thumb.width as usize;
    let h = thumb.height as usize;
    let expected = w.saturating_mul(h).saturating_mul(4);
    if thumb.bgra_premul.len() < expected {
        return thumb;
    }
    let swap = matches!(orientation, 5..=8);
    let (dst_w, dst_h) = if swap { (h, w) } else { (w, h) };
    let mut out = vec![0u8; expected];
    let src = &thumb.bgra_premul;
    for sy in 0..h {
        for sx in 0..w {
            let (dx, dy) = match orientation {
                2 => (w - 1 - sx, sy),         // Flip horizontal
                3 => (w - 1 - sx, h - 1 - sy), // Rotate 180
                4 => (sx, h - 1 - sy),         // Flip vertical
                5 => (sy, sx),                 // Transpose
                6 => (h - 1 - sy, sx),         // Rotate 90 CW
                7 => (h - 1 - sy, w - 1 - sx), // Transverse
                8 => (sy, w - 1 - sx),         // Rotate 270 CW
                _ => (sx, sy),
            };
            let si = (sy * w + sx) * 4;
            let di = (dy * dst_w + dx) * 4;
            out[di..di + 4].copy_from_slice(&src[si..si + 4]);
        }
    }
    ThumbnailBgra {
        width: dst_w as u32,
        height: dst_h as u32,
        orig_width: if swap {
            thumb.orig_height
        } else {
            thumb.orig_width
        },
        orig_height: if swap {
            thumb.orig_width
        } else {
            thumb.orig_height
        },
        bgra_premul: out,
    }
}

/// Validated dimensions parsed from a PNG `IHDR` chunk without decoding pixels (`AC-03.7`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PngMetadata {
    pub width: u32,
    pub height: u32,
}

/// Validates a PNG signature and `IHDR` dimensions against `MAX_IMAGE_DIM` / `MAX_IMAGE_PIXELS`
/// strictly before any heap allocation (`AC-03.7`, `NEG-31`).
pub fn parse_png_header(bytes: &[u8]) -> Result<PngMetadata, DibError> {
    const PNG_SIG: [u8; 8] = [0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
    if bytes.len() < 24 {
        return Err(DibError::TruncatedHeader);
    }
    if bytes.len() > MAX_DIB_BYTES {
        return Err(DibError::PixelLimitExceeded);
    }
    if bytes[..8] != PNG_SIG || &bytes[12..16] != b"IHDR" {
        return Err(DibError::UnsupportedFormat);
    }
    let width = u32::from_be_bytes([bytes[16], bytes[17], bytes[18], bytes[19]]);
    let height = u32::from_be_bytes([bytes[20], bytes[21], bytes[22], bytes[23]]);
    if width == 0 || height == 0 {
        return Err(DibError::InvalidDimensions);
    }
    if width > MAX_IMAGE_DIM || height > MAX_IMAGE_DIM {
        return Err(DibError::PixelLimitExceeded);
    }
    if u64::from(width).saturating_mul(u64::from(height)) > MAX_IMAGE_PIXELS {
        return Err(DibError::PixelLimitExceeded);
    }
    Ok(PngMetadata { width, height })
}

/// Validates a `CF_DIB` / `CF_DIBV5` buffer without allocating pixel memory (`AC-03.7`, `NEG-31`).
pub fn parse_dib_header(bytes: &[u8]) -> Result<DibMetadata, DibError> {
    if bytes.len() < 40 {
        return Err(DibError::TruncatedHeader);
    }
    if bytes.len() > MAX_DIB_BYTES {
        return Err(DibError::PixelLimitExceeded);
    }

    let bi_size = read_u32_le(bytes, 0) as usize;
    if bi_size < 40 || bi_size > bytes.len() {
        return Err(DibError::InvalidHeaderSize);
    }

    let raw_width = read_i32_le(bytes, 4);
    let raw_height = read_i32_le(bytes, 8);
    if raw_width <= 0 || raw_height == 0 || raw_height == i32::MIN {
        return Err(DibError::InvalidDimensions);
    }

    let width = raw_width as u32;
    let top_down = raw_height < 0;
    let height = raw_height.unsigned_abs();

    if width > MAX_IMAGE_DIM || height > MAX_IMAGE_DIM {
        return Err(DibError::PixelLimitExceeded);
    }
    let total_pixels = u64::from(width).saturating_mul(u64::from(height));
    if total_pixels > MAX_IMAGE_PIXELS {
        return Err(DibError::PixelLimitExceeded);
    }

    let planes = read_u16_le(bytes, 12);
    let bit_count = read_u16_le(bytes, 14);
    let compression = read_u32_le(bytes, 16);
    let clr_used = read_u32_le(bytes, 32) as usize;

    if planes != 1 {
        return Err(DibError::UnsupportedFormat);
    }
    if bit_count != 24 && bit_count != 32 {
        return Err(DibError::UnsupportedFormat);
    }

    let (pixel_offset, masks) = match compression {
        BI_RGB => {
            let palette_bytes = clr_used.checked_mul(4).ok_or(DibError::InvalidHeaderSize)?;
            let offset = bi_size
                .checked_add(palette_bytes)
                .ok_or(DibError::InvalidHeaderSize)?;
            (offset, [0x00FF_0000, 0x0000_FF00, 0x0000_00FF, 0xFF00_0000])
        }
        BI_BITFIELDS if bit_count == 32 => {
            if bi_size == 40 {
                if bytes.len() < 52 {
                    return Err(DibError::TruncatedHeader);
                }
                let r = read_u32_le(bytes, 40);
                let g = read_u32_le(bytes, 44);
                let b = read_u32_le(bytes, 48);
                let a = !(r | g | b);
                (52, [r, g, b, a])
            } else if bi_size >= 56 {
                let r = read_u32_le(bytes, 40);
                let g = read_u32_le(bytes, 44);
                let b = read_u32_le(bytes, 48);
                let a = read_u32_le(bytes, 52);
                let palette_bytes = clr_used.checked_mul(4).ok_or(DibError::InvalidHeaderSize)?;
                let offset = bi_size
                    .checked_add(palette_bytes)
                    .ok_or(DibError::InvalidHeaderSize)?;
                (offset, [r, g, b, a])
            } else {
                return Err(DibError::InvalidHeaderSize);
            }
        }
        _ => return Err(DibError::UnsupportedFormat),
    };

    let bits_per_row = u64::from(width)
        .checked_mul(u64::from(bit_count))
        .ok_or(DibError::PixelLimitExceeded)?;
    let row_stride =
        usize::try_from(bits_per_row.div_ceil(32) * 4).map_err(|_| DibError::PixelLimitExceeded)?;
    let pixel_bytes = row_stride
        .checked_mul(height as usize)
        .ok_or(DibError::PixelLimitExceeded)?;
    let required = pixel_offset
        .checked_add(pixel_bytes)
        .ok_or(DibError::TruncatedPixels)?;
    if required > bytes.len() {
        return Err(DibError::TruncatedPixels);
    }

    Ok(DibMetadata {
        width,
        height,
        bit_count,
        top_down,
        compression,
        pixel_offset,
        row_stride,
        masks,
    })
}

/// Downscales a validated DIB directly into a bounded premultiplied BGRA8 thumbnail
/// without ever allocating the full decoded bitmap.
pub fn make_thumbnail(
    bytes: &[u8],
    max_width: u32,
    max_height: u32,
) -> Result<ThumbnailBgra, DibError> {
    let meta = parse_dib_header(bytes)?;
    let bound_w = max_width.clamp(MIN_THUMB_DIM, MAX_THUMB_WIDTH);
    let bound_h = max_height.clamp(MIN_THUMB_DIM, MAX_THUMB_HEIGHT);
    let (dst_w, dst_h) = fit_dimensions(meta.width, meta.height, bound_w, bound_h);

    let pixels = &bytes[meta.pixel_offset..];
    let mut raw_bgra = vec![0u8; (dst_w as usize) * (dst_h as usize) * 4];
    let mut any_nonzero_alpha = false;

    for dy in 0..dst_h {
        let sy0 = (u64::from(dy) * u64::from(meta.height) / u64::from(dst_h)) as u32;
        let sy1 = ((u64::from(dy + 1) * u64::from(meta.height) / u64::from(dst_h)) as u32)
            .max(sy0 + 1)
            .min(meta.height);
        let y_step = ((sy1 - sy0) / 4).max(1);

        for dx in 0..dst_w {
            let sx0 = (u64::from(dx) * u64::from(meta.width) / u64::from(dst_w)) as u32;
            let sx1 = ((u64::from(dx + 1) * u64::from(meta.width) / u64::from(dst_w)) as u32)
                .max(sx0 + 1)
                .min(meta.width);
            let x_step = ((sx1 - sx0) / 4).max(1);

            let (mut sum_b, mut sum_g, mut sum_r, mut sum_a, mut count) =
                (0u32, 0u32, 0u32, 0u32, 0u32);
            let mut sy = sy0;
            while sy < sy1 {
                let src_row = if meta.top_down {
                    sy as usize
                } else {
                    (meta.height - 1 - sy) as usize
                };
                let row_off = src_row * meta.row_stride;
                let mut sx = sx0;
                while sx < sx1 {
                    let (b, g, r, a) = read_pixel(pixels, row_off, sx as usize, &meta);
                    sum_b += u32::from(b);
                    sum_g += u32::from(g);
                    sum_r += u32::from(r);
                    sum_a += u32::from(a);
                    count += 1;
                    sx += x_step;
                }
                sy += y_step;
            }

            let c = count.max(1);
            let b = (sum_b / c) as u8;
            let g = (sum_g / c) as u8;
            let r = (sum_r / c) as u8;
            let a = (sum_a / c) as u8;
            if a != 0 {
                any_nonzero_alpha = true;
            }
            let out_idx = ((dy as usize) * (dst_w as usize) + (dx as usize)) * 4;
            raw_bgra[out_idx] = b;
            raw_bgra[out_idx + 1] = g;
            raw_bgra[out_idx + 2] = r;
            raw_bgra[out_idx + 3] = a;
        }
    }

    // Windows GDI screenshots often leave the 4th byte of 32bpp DIBs as 0x00 (XRGB).
    // When every sampled pixel has alpha == 0, treat the image as opaque.
    let treat_opaque = meta.bit_count == 24 || !any_nonzero_alpha;
    for px in raw_bgra.as_chunks_mut::<4>().0 {
        if treat_opaque {
            px[3] = 255;
        } else {
            let a = u32::from(px[3]);
            px[0] = ((u32::from(px[0]) * a + 127) / 255) as u8;
            px[1] = ((u32::from(px[1]) * a + 127) / 255) as u8;
            px[2] = ((u32::from(px[2]) * a + 127) / 255) as u8;
        }
    }

    Ok(ThumbnailBgra {
        width: dst_w,
        height: dst_h,
        orig_width: meta.width,
        orig_height: meta.height,
        bgra_premul: raw_bgra,
    })
}

/// Supported lock-aspect max-dimension resize presets in pixels.
pub const IMAGE_RESIZE_PRESETS: &[u32] = &[320, 640, 720, 960, 1024, 1600, 1920];
/// Default max-dimension resize preset (`1024 px`).
pub const DEFAULT_IMAGE_RESIZE_MAX_DIM: u32 = 1024;

/// Returns `true` when `dim` is one of the supported resize presets.
pub fn is_valid_resize_preset(dim: u32) -> bool {
    IMAGE_RESIZE_PRESETS.contains(&dim)
}

/// Normalizes an image output format preference (`"webp"` or `"png"`).
pub fn normalize_image_format(fmt: &str) -> &'static str {
    if fmt.eq_ignore_ascii_case("png") {
        "png"
    } else {
        "webp"
    }
}

/// Normalizes a PDF compression mode preference (`"safe"` or `"compact"`).
pub fn normalize_pdf_mode(mode: &str) -> &'static str {
    if mode.eq_ignore_ascii_case("compact") {
        "compact"
    } else {
        "safe"
    }
}

/// Computes lock-aspect-ratio target dimensions bounded by `max_dim` on the longest side.
/// **Never upscales**: if `max(orig_w, orig_h) <= max_dim`, returns `(orig_w, orig_h)` unchanged.
pub fn compute_max_dim_size(orig_w: u32, orig_h: u32, max_dim: u32) -> (u32, u32) {
    if orig_w == 0 || orig_h == 0 || max_dim == 0 {
        return (orig_w.max(1), orig_h.max(1));
    }
    let longest = orig_w.max(orig_h);
    if longest <= max_dim {
        return (orig_w, orig_h);
    }
    let scale = f64::from(max_dim) / f64::from(longest);
    let dst_w = ((f64::from(orig_w) * scale).round() as u32).max(1);
    let dst_h = ((f64::from(orig_h) * scale).round() as u32).max(1);
    (dst_w, dst_h)
}

/// Formats a compact, human-readable preview label for an image clip row.
pub fn format_image_preview(width: u32, height: u32, byte_len: usize) -> String {
    if byte_len >= 1024 * 1024 {
        let mb_tenths = (byte_len as u64 * 10) / (1024 * 1024);
        format!(
            "Image {width}×{height} · {}.{} MB",
            mb_tenths / 10,
            mb_tenths % 10
        )
    } else {
        let kb = (byte_len / 1024).max(1);
        format!("Image {width}×{height} · {kb} KB")
    }
}

/// Annotation tool selected in the image Annotate / Redact overlay (`ZoomIt` inspired).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AnnotateTool {
    #[default]
    Blur,
    Arrow,
    Rect,
    Ellipse,
    Line,
    Highlight,
}

impl AnnotateTool {
    pub const ALL: [Self; 6] = [
        Self::Blur,
        Self::Arrow,
        Self::Rect,
        Self::Ellipse,
        Self::Line,
        Self::Highlight,
    ];

    pub const fn label(self) -> &'static str {
        match self {
            Self::Blur => "Blur",
            Self::Arrow => "Arrow",
            Self::Rect => "Rect",
            Self::Ellipse => "Oval",
            Self::Line => "Line",
            Self::Highlight => "Mark",
        }
    }
}

/// Curated 5-dot annotation palette: Red, Blue, Green, White, Black.
pub const ANNOTATE_COLORS: [u32; 5] = [0xEF4444, 0x3B82F6, 0x22C55E, 0xFFFFFF, 0x111318];

fn blend_pixel_bgra(buf: &mut [u8], w: u32, h: u32, x: i32, y: i32, rgb: u32, alpha: u8) {
    if x < 0 || y < 0 || x >= w as i32 || y >= h as i32 {
        return;
    }
    let idx = ((y as usize) * (w as usize) + (x as usize)) * 4;
    if idx + 4 > buf.len() {
        return;
    }
    let a = u32::from(alpha);
    let inv = 255 - a;
    let sr = (rgb >> 16) & 0xFF;
    let sg = (rgb >> 8) & 0xFF;
    let sb = rgb & 0xFF;
    buf[idx] = ((sb * a + u32::from(buf[idx]) * inv + 127) / 255) as u8;
    buf[idx + 1] = ((sg * a + u32::from(buf[idx + 1]) * inv + 127) / 255) as u8;
    buf[idx + 2] = ((sr * a + u32::from(buf[idx + 2]) * inv + 127) / 255) as u8;
    buf[idx + 3] = (a + (u32::from(buf[idx + 3]) * inv + 127) / 255) as u8;
}

const MAX_ANNOTATE_STROKE: i32 = 64;

fn stamp_disc_bgra(
    buf: &mut [u8],
    dims: (u32, u32),
    center: (i32, i32),
    r: i32,
    rgb: u32,
    alpha: u8,
) {
    let (w, h) = dims;
    let (cx, cy) = center;
    let rad = r.clamp(0, MAX_ANNOTATE_STROKE / 2);
    let r2 = rad * rad;
    for dy in -rad..=rad {
        for dx in -rad..=rad {
            if dx * dx + dy * dy <= r2 {
                blend_pixel_bgra(
                    buf,
                    w,
                    h,
                    cx.saturating_add(dx),
                    cy.saturating_add(dy),
                    rgb,
                    alpha,
                );
            }
        }
    }
}

/// Draws a thick line segment into a premultiplied BGRA8 buffer.
pub fn draw_line_bgra(
    buf: &mut [u8],
    dims: (u32, u32),
    p0: (i32, i32),
    p1: (i32, i32),
    stroke: i32,
    rgb: u32,
    alpha: u8,
) {
    let (w, h) = dims;
    if w == 0 || h == 0 || buf.len() < (w as usize).saturating_mul(h as usize).saturating_mul(4) {
        return;
    }
    let dx = i64::from(p1.0) - i64::from(p0.0);
    let dy = i64::from(p1.1) - i64::from(p0.1);
    let max_span = i64::from(w.max(h)).saturating_mul(2).max(1);
    let raw_steps = dx.abs().max(dy.abs());
    let steps = raw_steps.min(max_span);
    let r = (stroke.clamp(1, MAX_ANNOTATE_STROKE) / 2).max(1);
    if steps == 0 {
        stamp_disc_bgra(buf, (w, h), p0, r, rgb, alpha);
        return;
    }
    let dx_f = dx as f64;
    let dy_f = dy as f64;
    for i in 0..=steps {
        let t = i as f64 / steps as f64;
        let x = (f64::from(p0.0) + dx_f * t)
            .round()
            .clamp(i32::MIN as f64, i32::MAX as f64) as i32;
        let y = (f64::from(p0.1) + dy_f * t)
            .round()
            .clamp(i32::MIN as f64, i32::MAX as f64) as i32;
        stamp_disc_bgra(buf, (w, h), (x, y), r, rgb, alpha);
    }
}

/// Draws an arrow from `p0` to `p1` with symmetric ±30° arrowhead wings.
pub fn draw_arrow_bgra(
    buf: &mut [u8],
    dims: (u32, u32),
    p0: (i32, i32),
    p1: (i32, i32),
    stroke: i32,
    rgb: u32,
) {
    draw_line_bgra(buf, dims, p0, p1, stroke, rgb, 255);
    let dx = (p1.0 - p0.0) as f32;
    let dy = (p1.1 - p0.1) as f32;
    let len = dx.hypot(dy);
    if len < 4.0 {
        return;
    }
    let head = (len * 0.25).clamp((stroke * 3) as f32, (stroke * 6).max(18) as f32);
    let angle = dy.atan2(dx);
    let spread = 0.52f32; // ~30 deg
    for sign in [-1.0f32, 1.0f32] {
        let a = angle + std::f32::consts::PI + sign * spread;
        let wx = (p1.0 as f32 + head * a.cos()).round() as i32;
        let wy = (p1.1 as f32 + head * a.sin()).round() as i32;
        draw_line_bgra(buf, dims, p1, (wx, wy), stroke, rgb, 255);
    }
}

/// Draws a rectangular outline into a premultiplied BGRA8 buffer.
pub fn draw_rect_outline_bgra(
    buf: &mut [u8],
    dims: (u32, u32),
    bounds: [u32; 4],
    stroke: i32,
    rgb: u32,
) {
    let (x0, y0, x1, y1) = (
        bounds[0].min(bounds[2]) as i32,
        bounds[1].min(bounds[3]) as i32,
        bounds[0].max(bounds[2]) as i32,
        bounds[1].max(bounds[3]) as i32,
    );
    draw_line_bgra(buf, dims, (x0, y0), (x1, y0), stroke, rgb, 255);
    draw_line_bgra(buf, dims, (x1, y0), (x1, y1), stroke, rgb, 255);
    draw_line_bgra(buf, dims, (x1, y1), (x0, y1), stroke, rgb, 255);
    draw_line_bgra(buf, dims, (x0, y1), (x0, y0), stroke, rgb, 255);
}

/// Draws an elliptical outline inscribed in `bounds` into a premultiplied BGRA8 buffer.
pub fn draw_ellipse_outline_bgra(
    buf: &mut [u8],
    dims: (u32, u32),
    bounds: [u32; 4],
    stroke: i32,
    rgb: u32,
) {
    let (w, h) = dims;
    if w == 0 || h == 0 || buf.len() < (w as usize).saturating_mul(h as usize).saturating_mul(4) {
        return;
    }
    let x0 = bounds[0].min(bounds[2]) as f32;
    let y0 = bounds[1].min(bounds[3]) as f32;
    let x1 = bounds[0].max(bounds[2]) as f32;
    let y1 = bounds[1].max(bounds[3]) as f32;
    let rx = ((x1 - x0) * 0.5).max(1.0);
    let ry = ((y1 - y0) * 0.5).max(1.0);
    let cx = x0 + rx;
    let cy = y0 + ry;
    let perim = 2.0 * std::f32::consts::PI * ((rx * rx + ry * ry) * 0.5).sqrt();
    let steps = (perim * 1.2).clamp(24.0, 2048.0) as usize;
    let r = (stroke / 2).max(1);
    for i in 0..steps {
        let th = (i as f32 / steps as f32) * 2.0 * std::f32::consts::PI;
        let px = (cx + rx * th.cos()).round() as i32;
        let py = (cy + ry * th.sin()).round() as i32;
        stamp_disc_bgra(buf, (w, h), (px, py), r, rgb, 255);
    }
}

/// Fills a translucent highlighter rectangle directly into a premultiplied BGRA8 buffer.
pub fn draw_highlight_rect_bgra(
    buf: &mut [u8],
    dims: (u32, u32),
    bounds: [u32; 4],
    rgb: u32,
    alpha: u8,
) {
    let (w, h) = dims;
    if w == 0 || h == 0 || buf.len() < (w as usize).saturating_mul(h as usize).saturating_mul(4) {
        return;
    }
    let x0 = bounds[0].min(bounds[2]).min(w) as i32;
    let y0 = bounds[1].min(bounds[3]).min(h) as i32;
    let x1 = bounds[0].max(bounds[2]).min(w) as i32;
    let y1 = bounds[1].max(bounds[3]).min(h) as i32;
    for y in y0..y1 {
        for x in x0..x1 {
            blend_pixel_bgra(buf, w, h, x, y, rgb, alpha);
        }
    }
}

/// Applies irreversible mosaic block pixelation to `rect = [x0, y0, x1, y1]` inside a 32-bit BGRA buffer.
/// Used by Wave D Quick Blur / Redact on Image Preview (zero allocations, bounds-checked).
pub fn pixelate_bgra_region(pixels: &mut [u8], dims: (u32, u32), rect: [u32; 4], block_size: u32) {
    let (width, height) = dims;
    let [x0, y0, x1, y1] = rect;
    let w = width as usize;
    let h = height as usize;
    if w == 0 || h == 0 || pixels.len() < w.saturating_mul(h).saturating_mul(4) {
        return;
    }
    let rx0 = (x0.min(x1) as usize).min(w);
    let ry0 = (y0.min(y1) as usize).min(h);
    let rx1 = (x0.max(x1) as usize).min(w);
    let ry1 = (y0.max(y1) as usize).min(h);
    if rx0 >= rx1 || ry0 >= ry1 {
        return;
    }
    let bs = (block_size.max(4) as usize).min(64);
    let mut by = ry0;
    while by < ry1 {
        let by_end = (by + bs).min(ry1);
        let mut bx = rx0;
        while bx < rx1 {
            let bx_end = (bx + bs).min(rx1);
            let mut sum_b = 0u64;
            let mut sum_g = 0u64;
            let mut sum_r = 0u64;
            let mut sum_a = 0u64;
            let mut cnt = 0u64;
            for y in by..by_end {
                for x in bx..bx_end {
                    let idx = (y * w + x) * 4;
                    sum_b += u64::from(pixels[idx]);
                    sum_g += u64::from(pixels[idx + 1]);
                    sum_r += u64::from(pixels[idx + 2]);
                    sum_a += u64::from(pixels[idx + 3]);
                    cnt += 1;
                }
            }
            if let Some(ab) = sum_b.checked_div(cnt) {
                let ab = ab as u8;
                let ag = sum_g.checked_div(cnt).unwrap_or(0) as u8;
                let ar = sum_r.checked_div(cnt).unwrap_or(0) as u8;
                let aa = sum_a.checked_div(cnt).unwrap_or(0) as u8;
                for y in by..by_end {
                    for x in bx..bx_end {
                        let idx = (y * w + x) * 4;
                        pixels[idx] = ab;
                        pixels[idx + 1] = ag;
                        pixels[idx + 2] = ar;
                        pixels[idx + 3] = aa;
                    }
                }
            }
            bx = bx_end;
        }
        by = by_end;
    }
}

/// Wraps a validated `CF_DIB` buffer in a 14-byte `BITMAPFILEHEADER` to produce a standalone `.bmp` file.
pub fn build_bmp_file_from_dib(dib_bytes: &[u8]) -> Result<Vec<u8>, DibError> {
    let meta = parse_dib_header(dib_bytes)?;
    let file_size = u32::try_from(14usize.saturating_add(dib_bytes.len()))
        .map_err(|_| DibError::PixelLimitExceeded)?;
    let pixel_data_offset = u32::try_from(14usize.saturating_add(meta.pixel_offset))
        .map_err(|_| DibError::PixelLimitExceeded)?;
    let mut out = Vec::with_capacity(14 + dib_bytes.len());
    out.extend_from_slice(b"BM");
    out.extend_from_slice(&file_size.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&pixel_data_offset.to_le_bytes());
    out.extend_from_slice(dib_bytes);
    Ok(out)
}

/// Builds a valid top-down 32bpp `BI_RGB` `CF_DIB` buffer from BGRA pixel bytes.
pub fn build_dib_32bpp(width: u32, height: u32, bgra_top_down: &[u8]) -> Vec<u8> {
    let expected = (width as usize) * (height as usize) * 4;
    assert_eq!(
        bgra_top_down.len(),
        expected,
        "bgra_top_down must be width * height * 4 bytes"
    );
    let mut out = Vec::with_capacity(40 + expected);
    out.extend_from_slice(&40u32.to_le_bytes()); // biSize
    out.extend_from_slice(&(width as i32).to_le_bytes()); // biWidth
    out.extend_from_slice(&(-(height as i32)).to_le_bytes()); // biHeight (top-down)
    out.extend_from_slice(&1u16.to_le_bytes()); // biPlanes
    out.extend_from_slice(&32u16.to_le_bytes()); // biBitCount
    out.extend_from_slice(&BI_RGB.to_le_bytes()); // biCompression
    out.extend_from_slice(&(expected as u32).to_le_bytes()); // biSizeImage
    out.extend_from_slice(&0i32.to_le_bytes()); // biXPelsPerMeter
    out.extend_from_slice(&0i32.to_le_bytes()); // biYPelsPerMeter
    out.extend_from_slice(&0u32.to_le_bytes()); // biClrUsed
    out.extend_from_slice(&0u32.to_le_bytes()); // biClrImportant
    out.extend_from_slice(bgra_top_down);
    out
}

fn fit_dimensions(src_w: u32, src_h: u32, max_w: u32, max_h: u32) -> (u32, u32) {
    if src_w <= max_w && src_h <= max_h {
        return (src_w.max(1), src_h.max(1));
    }
    let lhs = u64::from(src_w) * u64::from(max_h);
    let rhs = u64::from(max_w) * u64::from(src_h);
    if lhs >= rhs {
        let w = max_w.max(1);
        let h = ((u64::from(src_h) * u64::from(w)) / u64::from(src_w)).max(1) as u32;
        (w, h.min(max_h))
    } else {
        let h = max_h.max(1);
        let w = ((u64::from(src_w) * u64::from(h)) / u64::from(src_h)).max(1) as u32;
        (w.min(max_w), h)
    }
}

fn read_pixel(pixels: &[u8], row_off: usize, sx: usize, meta: &DibMetadata) -> (u8, u8, u8, u8) {
    if meta.bit_count == 24 {
        let off = row_off + sx * 3;
        return (pixels[off], pixels[off + 1], pixels[off + 2], 255);
    }
    let off = row_off + sx * 4;
    if meta.compression == BI_BITFIELDS {
        let px = read_u32_le(pixels, off);
        let r = extract_channel(px, meta.masks[0]);
        let g = extract_channel(px, meta.masks[1]);
        let b = extract_channel(px, meta.masks[2]);
        let a = if meta.masks[3] == 0 {
            255
        } else {
            extract_channel(px, meta.masks[3])
        };
        return (b, g, r, a);
    }
    (
        pixels[off],
        pixels[off + 1],
        pixels[off + 2],
        pixels[off + 3],
    )
}

fn extract_channel(pixel: u32, mask: u32) -> u8 {
    if mask == 0 {
        return 0;
    }
    let shift = mask.trailing_zeros();
    let max_val = mask >> shift;
    if max_val == 0 {
        return 0;
    }
    let raw = (pixel & mask) >> shift;
    if max_val == 255 {
        raw as u8
    } else {
        ((u64::from(raw) * 255 + u64::from(max_val) / 2) / u64::from(max_val)) as u8
    }
}

fn read_u16_le(bytes: &[u8], off: usize) -> u16 {
    u16::from_le_bytes([bytes[off], bytes[off + 1]])
}

fn read_u32_le(bytes: &[u8], off: usize) -> u32 {
    u32::from_le_bytes([bytes[off], bytes[off + 1], bytes[off + 2], bytes[off + 3]])
}

fn read_i32_le(bytes: &[u8], off: usize) -> i32 {
    i32::from_le_bytes([bytes[off], bytes[off + 1], bytes[off + 2], bytes[off + 3]])
}

/// Computes trimmable `(left, top, new_w, new_h)` for solid-color or transparent outer margins
/// without allocating a cropped buffer. Returns `None` if no edge can be trimmed or the image is uniform.
pub fn auto_trim_bounds(
    bgra: &[u8],
    width: u32,
    height: u32,
    tolerance: u8,
) -> Option<(usize, usize, usize, usize)> {
    let w = width as usize;
    let h = height as usize;
    if w < 2 || h < 2 || bgra.len() < w * h * 4 {
        return None;
    }
    let ref_px = &bgra[0..4];
    let is_bg = |x: usize, y: usize| -> bool {
        let i = (y * w + x) * 4;
        let px = &bgra[i..i + 4];
        if ref_px[3] == 0 && px[3] <= tolerance {
            return true;
        }
        (0..4).all(|c| px[c].abs_diff(ref_px[c]) <= tolerance)
    };
    let mut top = 0usize;
    while top < h && (0..w).all(|x| is_bg(x, top)) {
        top += 1;
    }
    if top == h {
        return None;
    }
    let mut bottom = h - 1;
    while bottom > top && (0..w).all(|x| is_bg(x, bottom)) {
        bottom -= 1;
    }
    let mut left = 0usize;
    while left < w && (top..=bottom).all(|y| is_bg(left, y)) {
        left += 1;
    }
    let mut right = w - 1;
    while right > left && (top..=bottom).all(|y| is_bg(right, y)) {
        right -= 1;
    }
    if top == 0 && bottom == h - 1 && left == 0 && right == w - 1 {
        return None;
    }
    Some((left, top, right - left + 1, bottom - top + 1))
}

/// Auto-trims solid-color or transparent outer margins around a BGRA8 image (`tolerance` per channel).
/// Returns `None` if no margin can be trimmed or the image is empty/uniform.
pub fn auto_trim_bgra_margin(
    bgra: &[u8],
    width: u32,
    height: u32,
    tolerance: u8,
) -> Option<(u32, u32, Vec<u8>)> {
    let w = width as usize;
    let (left, top, nw, nh) = auto_trim_bounds(bgra, width, height, tolerance)?;
    let mut out = vec![0u8; nw * nh * 4];
    for y in 0..nh {
        let src_start = ((top + y) * w + left) * 4;
        let dst_start = y * nw * 4;
        out[dst_start..dst_start + nw * 4].copy_from_slice(&bgra[src_start..src_start + nw * 4]);
    }
    Some((nw as u32, nh as u32, out))
}

/// Stitches 2–4 BGRA8 images either vertically (`vertical = true`) or horizontally (`false`).
/// Enforces a safe output pixel ceiling so giant multi-select images cannot exhaust RAM.
pub fn stitch_bgra_images(
    images: &[(u32, u32, Vec<u8>)],
    vertical: bool,
) -> Option<(u32, u32, Vec<u8>)> {
    if !(2..=4).contains(&images.len()) {
        return None;
    }
    let (out_w, out_h) = if vertical {
        let w = images.iter().map(|i| i.0).max()?;
        let h: u64 = images.iter().map(|i| u64::from(i.1)).sum();
        (w, u32::try_from(h).ok()?)
    } else {
        let w: u64 = images.iter().map(|i| u64::from(i.0)).sum();
        let h = images.iter().map(|i| i.1).max()?;
        (u32::try_from(w).ok()?, h)
    };
    if out_w == 0 || out_h == 0 || (u64::from(out_w) * u64::from(out_h)) > 32_000_000 {
        return None;
    }
    let mut out = vec![0u8; out_w as usize * out_h as usize * 4];
    let mut cursor = 0usize;
    for (iw, ih, buf) in images {
        let w = *iw as usize;
        let h = *ih as usize;
        if buf.len() < w * h * 4 {
            return None;
        }
        for y in 0..h {
            let dst_x = if vertical { 0 } else { cursor };
            let dst_y = if vertical { cursor + y } else { y };
            let dst = (dst_y * out_w as usize + dst_x) * 4;
            let src = y * w * 4;
            out[dst..dst + w * 4].copy_from_slice(&buf[src..src + w * 4]);
        }
        cursor += if vertical { h } else { w };
    }
    Some((out_w, out_h, out))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_rejects_oversized_dimensions_before_allocation() {
        // Bomb header claiming 20_000 x 20_000 pixels (400 MP) in a tiny 40-byte buffer.
        let mut bomb = vec![0u8; 64];
        bomb[0..4].copy_from_slice(&40u32.to_le_bytes());
        bomb[4..8].copy_from_slice(&20_000i32.to_le_bytes());
        bomb[8..12].copy_from_slice(&20_000i32.to_le_bytes());
        bomb[12..14].copy_from_slice(&1u16.to_le_bytes());
        bomb[14..16].copy_from_slice(&32u16.to_le_bytes());
        assert_eq!(parse_dib_header(&bomb), Err(DibError::PixelLimitExceeded));

        // Dimension within 8192 but total pixels > 32 MP (7000 x 7000 = 49 MP).
        bomb[4..8].copy_from_slice(&7_000i32.to_le_bytes());
        bomb[8..12].copy_from_slice(&7_000i32.to_le_bytes());
        assert_eq!(parse_dib_header(&bomb), Err(DibError::PixelLimitExceeded));

        // Zero or i32::MIN height rejected cleanly.
        bomb[4..8].copy_from_slice(&100i32.to_le_bytes());
        bomb[8..12].copy_from_slice(&i32::MIN.to_le_bytes());
        assert_eq!(parse_dib_header(&bomb), Err(DibError::InvalidDimensions));
    }

    #[test]
    fn thumbnail_downscales_32bpp_and_handles_zero_alpha_xrgb() {
        // 80x40 solid blue-ish XRGB image (alpha byte = 0 as emitted by Win32 GDI).
        let mut pixels = Vec::with_capacity(80 * 40 * 4);
        for _ in 0..(80 * 40) {
            pixels.extend_from_slice(&[0xEE, 0x88, 0x22, 0x00]);
        }
        let dib = build_dib_32bpp(80, 40, &pixels);
        let thumb = make_thumbnail(&dib, 40, 40).expect("thumbnail should succeed");
        assert_eq!((thumb.width, thumb.height), (40, 20));
        assert_eq!((thumb.orig_width, thumb.orig_height), (80, 40));
        assert_eq!(thumb.bgra_premul.len(), 40 * 20 * 4);
        // Zero-alpha XRGB must be treated as opaque (alpha = 255).
        assert_eq!(&thumb.bgra_premul[0..4], &[0xEE, 0x88, 0x22, 0xFF]);
    }

    #[test]
    fn thumbnail_supports_24bpp_bottom_up_with_row_padding() {
        // 3x2 24bpp bottom-up: stride = ((3*24+31)/32)*4 = 12 bytes (3*3=9 + 3 pad bytes).
        let mut dib = vec![0u8; 40 + 24];
        dib[0..4].copy_from_slice(&40u32.to_le_bytes());
        dib[4..8].copy_from_slice(&3i32.to_le_bytes());
        dib[8..12].copy_from_slice(&2i32.to_le_bytes()); // positive = bottom-up
        dib[12..14].copy_from_slice(&1u16.to_le_bytes());
        dib[14..16].copy_from_slice(&24u16.to_le_bytes());
        // Bottom row (y=1 in top-down) = green (0, 255, 0)
        for x in 0..3 {
            dib[40 + x * 3..40 + x * 3 + 3].copy_from_slice(&[0, 255, 0]);
        }
        // Top row (y=0 in top-down) = red (0, 0, 255)
        for x in 0..3 {
            dib[52 + x * 3..52 + x * 3 + 3].copy_from_slice(&[0, 0, 255]);
        }
        let thumb = make_thumbnail(&dib, 64, 64).expect("24bpp thumbnail");
        assert_eq!((thumb.width, thumb.height), (3, 2));
        // Top row pixel (0,0) should be red BGRA = [0, 0, 255, 255].
        assert_eq!(&thumb.bgra_premul[0..4], &[0, 0, 255, 255]);
        // Bottom row pixel (0,1) should be green BGRA = [0, 255, 0, 255].
        assert_eq!(&thumb.bgra_premul[12..16], &[0, 255, 0, 255]);
    }

    #[test]
    fn format_preview_displays_dimensions_and_units() {
        assert_eq!(
            format_image_preview(1920, 1080, 420 * 1024),
            "Image 1920×1080 · 420 KB"
        );
        assert_eq!(
            format_image_preview(3840, 2160, 2 * 1024 * 1024 + 512 * 1024),
            "Image 3840×2160 · 2.5 MB"
        );
    }

    #[test]
    fn compute_max_dim_size_locks_aspect_and_never_upscales() {
        assert_eq!(compute_max_dim_size(1920, 1080, 960), (960, 540));
        assert_eq!(compute_max_dim_size(1080, 1920, 640), (360, 640));
        assert_eq!(compute_max_dim_size(800, 600, 1024), (800, 600));
        assert_eq!(compute_max_dim_size(320, 320, 320), (320, 320));
        assert!(is_valid_resize_preset(1024));
        assert!(!is_valid_resize_preset(999));
        assert_eq!(normalize_image_format("PNG"), "png");
        assert_eq!(normalize_image_format("webp"), "webp");
        assert_eq!(normalize_pdf_mode("compact"), "compact");
        assert_eq!(normalize_pdf_mode("other"), "safe");
    }

    #[test]
    fn parse_png_header_validates_ihdr_and_rejects_bombs() {
        let mut png = vec![
            0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 0, 0, 0, 13, b'I', b'H', b'D', b'R',
        ];
        png.extend_from_slice(&1280u32.to_be_bytes());
        png.extend_from_slice(&720u32.to_be_bytes());
        assert_eq!(
            parse_png_header(&png),
            Ok(PngMetadata {
                width: 1280,
                height: 720
            })
        );

        // Oversized PNG bomb (20000 x 20000) rejected before decode.
        png[16..20].copy_from_slice(&20_000u32.to_be_bytes());
        png[20..24].copy_from_slice(&20_000u32.to_be_bytes());
        assert_eq!(parse_png_header(&png), Err(DibError::PixelLimitExceeded));
    }

    #[test]
    fn pixelate_bgra_region_averages_inside_and_preserves_outside() {
        let mut buf = vec![0u8; 8 * 8 * 4];
        // Fill top-left 4x4 with alternating 0 and 200 so average is 100.
        for y in 0..4 {
            for x in 0..4 {
                let idx = (y * 8 + x) * 4;
                let v = if (x + y) % 2 == 0 { 0 } else { 200 };
                buf[idx..idx + 4].copy_from_slice(&[v, v, v, 255]);
            }
        }
        // Marker pixel outside redaction region at (7, 7)
        let out_idx = (7 * 8 + 7) * 4;
        buf[out_idx..out_idx + 4].copy_from_slice(&[11, 22, 33, 255]);

        pixelate_bgra_region(&mut buf, (8, 8), [0, 0, 4, 4], 4);
        assert_eq!(&buf[0..4], &[100, 100, 100, 255]);
        assert_eq!(&buf[out_idx..out_idx + 4], &[11, 22, 33, 255]);
    }

    #[test]
    fn auto_trim_and_stitch_bgra_work() {
        // 6x6 solid white border surrounding a 2x2 red center.
        let mut img = vec![255u8; 6 * 6 * 4];
        for y in 2..4 {
            for x in 2..4 {
                let i = (y * 6 + x) * 4;
                img[i..i + 4].copy_from_slice(&[0, 0, 255, 255]);
            }
        }
        assert_eq!(auto_trim_bounds(&img, 6, 6, 4), Some((2, 2, 2, 2)));
        let (tw, th, trimmed) = auto_trim_bgra_margin(&img, 6, 6, 4).expect("should trim");
        assert_eq!((tw, th), (2, 2));
        assert_eq!(trimmed.len(), 2 * 2 * 4);
        // Opaque image with varied outer edge has nothing to trim.
        let mut varied = vec![0u8; 3 * 3 * 4];
        for (idx, px) in varied.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            let v = (idx as u8).saturating_mul(40);
            *px = [v, v.wrapping_add(80), v.wrapping_add(160), 255];
        }
        assert_eq!(auto_trim_bounds(&varied, 3, 3, 8), None);

        let a = (2u32, 2u32, vec![10u8; 2 * 2 * 4]);
        let b = (3u32, 2u32, vec![20u8; 3 * 2 * 4]);
        let (hw, hh, hbuf) = stitch_bgra_images(&[a.clone(), b.clone()], false).expect("h-stitch");
        assert_eq!((hw, hh), (5, 2));
        assert_eq!(hbuf.len(), 5 * 2 * 4);
        let (vw, vh, vbuf) = stitch_bgra_images(&[a, b], true).expect("v-stitch");
        assert_eq!((vw, vh), (3, 4));
        assert_eq!(vbuf.len(), 3 * 4 * 4);
    }

    #[test]
    fn hidpi_portrait_thumbnail_preserves_crisp_a4_height() {
        assert_eq!(
            fit_dimensions(905, 1_280, MAX_THUMB_WIDTH, MAX_THUMB_HEIGHT),
            (905, 1_280)
        );
        assert_eq!(
            fit_dimensions(1_654, 2_339, MAX_THUMB_WIDTH, MAX_THUMB_HEIGHT),
            (905, 1_280)
        );
    }

    #[test]
    fn exif_orientation_rotates_pixels_and_detects_transparency() {
        // 2x1 image: left=red, right=blue (opaque).
        let base = ThumbnailBgra {
            width: 2,
            height: 1,
            orig_width: 20,
            orig_height: 10,
            bgra_premul: vec![0, 0, 255, 255, 255, 0, 0, 255],
        };
        assert!(!has_transparent_pixels(&base.bgra_premul));
        let rot90 = apply_exif_orientation_bgra(base.clone(), 6);
        assert_eq!((rot90.width, rot90.height), (1, 2));
        assert_eq!((rot90.orig_width, rot90.orig_height), (10, 20));
        assert_eq!(&rot90.bgra_premul[0..4], &[0, 0, 255, 255]); // top = red
        assert_eq!(&rot90.bgra_premul[4..8], &[255, 0, 0, 255]); // bottom = blue

        let flip = apply_exif_orientation_bgra(base, 2);
        assert_eq!(&flip.bgra_premul[0..4], &[255, 0, 0, 255]); // swapped left = blue

        let trans = vec![0, 0, 0, 128];
        assert!(has_transparent_pixels(&trans));

        let inv = invert_bgra_rgb(&[10, 50, 100, 200]);
        assert_eq!(inv, vec![190, 150, 100, 200]);
    }

    #[test]
    fn annotation_shapes_draw_safely_and_clamp_oob() {
        let mut buf = vec![0u8; 40 * 40 * 4];
        draw_line_bgra(&mut buf, (40, 40), (-5, 5), (45, 5), 2, 0xEF4444, 255);
        assert!(buf.as_chunks::<4>().0.iter().any(|p| p[2] > 200));
        draw_arrow_bgra(&mut buf, (40, 40), (2, 20), (35, 20), 2, 0x3B82F6);
        assert!(buf.as_chunks::<4>().0.iter().any(|p| p[0] > 200));
        draw_rect_outline_bgra(&mut buf, (40, 40), [4, 4, 30, 30], 2, 0x22C55E);
        assert!(buf.as_chunks::<4>().0.iter().any(|p| p[1] == 0xC5));
        draw_ellipse_outline_bgra(&mut buf, (40, 40), [5, 5, 35, 35], 2, 0xFFFFFF);
        draw_highlight_rect_bgra(&mut buf, (40, 40), [10, 10, 20, 20], 0xEF4444, 100);
        let mut empty = Vec::new();
        draw_arrow_bgra(&mut empty, (0, 0), (0, 0), (10, 10), 2, 0xEF4444);
        // Extreme coordinates and huge stroke must clamp cleanly without overflow or panic.
        draw_line_bgra(
            &mut buf,
            (40, 40),
            (i32::MIN, i32::MAX),
            (i32::MAX, i32::MIN),
            i32::MAX,
            0xFFFFFF,
            255,
        );
    }
}
