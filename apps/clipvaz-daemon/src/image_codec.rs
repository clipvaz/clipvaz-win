//! Universal image codec (`PNG`, `WebP` lossless/lossy, `AVIF`/`HEIC` via Windows 11 WIC,
//! `JPEG`, `GIF`, `BMP`, `TIFF`, `ICO` via GDI+) and safe bounded Explorer `FileList` preview
//! builder (`P3-04`, `AC-03.7`, `NEG-31`).

use std::ffi::c_void;
use std::fs::{self, File};
use std::io::{Cursor, Read};
use std::path::Path;
use std::ptr::{null, null_mut};
use std::sync::OnceLock;

use clipvaz_core::file_list::{
    FilePreviewCategory, MAX_FILE_SNIPPET_BYTES, classify_file_badge, classify_file_path,
    decode_bounded_text_preview, format_file_size, is_animated_image_path, is_unc_network_path,
};
use clipvaz_core::font_meta::{MAX_FONT_HEADER_BYTES, parse_font_family_name};
use clipvaz_core::image_dib::{
    MAX_DIB_BYTES, MAX_IMAGE_DIM, MAX_IMAGE_PIXELS, MAX_THUMB_HEIGHT, MAX_THUMB_WIDTH,
    MIN_THUMB_DIM, ThumbnailBgra, apply_exif_orientation_bgra, parse_png_header,
};
use clipvaz_core::zip_inspect::{
    MAX_ZIP_TAIL_BYTES, ZipInspectError, format_zip_preview_snippet, inspect_zip_tail_detailed,
};
use image_webp::{ColorType as WebpColorType, WebPDecoder, WebPEncoder};
use windows_sys::Win32::Graphics::GdiPlus::{
    GdipCreateBitmapFromScan0, GdipDeleteGraphics, GdipDisposeImage, GdipDrawImageRectI,
    GdipGetImageGraphicsContext, GdipGetImageHeight, GdipGetImageWidth, GdipLoadImageFromStream,
    GdipSaveImageToFile, GdipSaveImageToStream, GdipSetInterpolationMode, GdiplusStartup,
    GdiplusStartupInput, GpBitmap, GpGraphics, GpImage, InterpolationModeHighQualityBicubic,
    Ok as GpOk,
};
use windows_sys::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance,
};
use windows_sys::Win32::UI::Shell::SHCreateMemStream;
use windows_sys::core::{GUID, HRESULT};

/// Standard Windows GDI+ PNG encoder CLSID `{557CF406-1A04-11D3-9A73-0000F81EF32E}`.
const CLSID_PNG_ENCODER: GUID = GUID {
    data1: 0x557C_F406,
    data2: 0x1A04,
    data3: 0x11D3,
    data4: [0x9A, 0x73, 0x00, 0x00, 0xF8, 0x1E, 0xF3, 0x2E],
};

/// Windows Imaging Component (WIC) factory CLSID `{CACAF262-9370-4615-A13B-9F5539DA4C0A}`.
const CLSID_WIC_IMAGING_FACTORY: GUID = GUID {
    data1: 0xCACA_F262,
    data2: 0x9370,
    data3: 0x4615,
    data4: [0xA1, 0x3B, 0x9F, 0x55, 0x39, 0xDA, 0x4C, 0x0A],
};

/// `IWICImagingFactory` IID `{EC5EC8A9-C395-4314-9C77-54D7A935FF70}`.
const IID_WIC_IMAGING_FACTORY: GUID = GUID {
    data1: 0xEC5E_C8A9,
    data2: 0xC395,
    data3: 0x4314,
    data4: [0x9C, 0x77, 0x54, 0xD7, 0xA9, 0x35, 0xFF, 0x70],
};

/// `GUID_WICPixelFormat32bppPBGRA` `{6FDDC324-4E03-4BFE-B185-3D77768DC910}`.
const GUID_WIC_PIXEL_FORMAT_32BPP_PBGRA: GUID = GUID {
    data1: 0x6FDD_C324,
    data2: 0x4E03,
    data3: 0x4BFE,
    data4: [0xB1, 0x85, 0x3D, 0x77, 0x76, 0x8D, 0xC9, 0x10],
};

/// Maximum output length for QR / OCR extracted text (64 KiB).
pub(crate) const MAX_EXTRACTED_TEXT_BYTES: usize = 64 * 1024;

/// GDI+ `PixelFormat32bppPARGB` (premultiplied BGRA8 in memory on little-endian x64).
const PIXEL_FORMAT_32BPP_PARGB: i32 = 0x000E_200B;
/// GDI+ `PixelFormat32bppARGB` (straight non-premultiplied BGRA8 in memory on little-endian x64).
const PIXEL_FORMAT_32BPP_ARGB: i32 = 0x0026_200A;

static GDIPLUS_READY: OnceLock<bool> = OnceLock::new();

fn ensure_gdiplus() -> bool {
    *GDIPLUS_READY.get_or_init(|| {
        let mut token: usize = 0;
        let input = GdiplusStartupInput {
            GdiplusVersion: 1,
            DebugEventCallback: 0,
            SuppressBackgroundThread: 0,
            SuppressExternalCodecs: 0,
        };
        unsafe { GdiplusStartup(&mut token, &input, null_mut()) == GpOk }
    })
}

/// Releases a COM `IStream` returned by `SHCreateMemStream` via `IUnknown::Release` (vtable slot 2).
unsafe fn release_istream(stream: *mut c_void) {
    if stream.is_null() {
        return;
    }
    let vtable = unsafe { *(stream as *const *const *const c_void) };
    let release_fn: unsafe extern "system" fn(*mut c_void) -> u32 =
        unsafe { std::mem::transmute(*vtable.add(2)) };
    unsafe { release_fn(stream) };
}

/// Returns true when `bytes` starts with a RIFF/WEBP container signature.
pub fn is_webp_bytes(bytes: &[u8]) -> bool {
    bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP"
}

/// Decodes a WebP image into full-resolution straight `RGBA8` bytes using pure-Rust `image-webp`.
fn decode_webp_rgba(bytes: &[u8]) -> Option<(u32, u32, Vec<u8>)> {
    if bytes.is_empty() || bytes.len() > MAX_DIB_BYTES {
        return None;
    }
    let mut decoder = WebPDecoder::new(Cursor::new(bytes)).ok()?;
    let (w, h) = decoder.dimensions();
    if w == 0
        || h == 0
        || w > MAX_IMAGE_DIM
        || h > MAX_IMAGE_DIM
        || u64::from(w).saturating_mul(u64::from(h)) > MAX_IMAGE_PIXELS
    {
        return None;
    }
    let has_alpha = decoder.has_alpha();
    let expected = decoder.output_buffer_size()?;
    let mut raw = vec![0u8; expected];
    decoder.read_image(&mut raw).ok()?;
    let rgba = if has_alpha {
        raw
    } else {
        let mut out = Vec::with_capacity((w as usize) * (h as usize) * 4);
        for px in raw.as_chunks::<3>().0 {
            out.extend_from_slice(&[px[0], px[1], px[2], 255]);
        }
        out
    };
    Some((w, h, rgba))
}

fn rgba_to_premul_bgra(rgba: &[u8]) -> Vec<u8> {
    let mut out = vec![0u8; rgba.len()];
    for (src, dst) in rgba
        .as_chunks::<4>()
        .0
        .iter()
        .zip(out.as_chunks_mut::<4>().0.iter_mut())
    {
        let a = u16::from(src[3]);
        dst[0] = ((u16::from(src[2]) * a + 127) / 255) as u8;
        dst[1] = ((u16::from(src[1]) * a + 127) / 255) as u8;
        dst[2] = ((u16::from(src[0]) * a + 127) / 255) as u8;
        dst[3] = src[3];
    }
    out
}

fn decode_webp_bounded(bytes: &[u8], bound_w: u32, bound_h: u32) -> Option<ThumbnailBgra> {
    let (orig_w, orig_h, rgba) = decode_webp_rgba(bytes)?;
    let (dst_w, dst_h) = fit_dimensions(orig_w, orig_h, bound_w, bound_h);
    let bgra_full = rgba_to_premul_bgra(&rgba);
    let bgra_premul = if dst_w == orig_w && dst_h == orig_h {
        bgra_full
    } else {
        // Area-averaging box downsampler for sharp, anti-aliased WebP thumbnails (no nearest-neighbor aliasing).
        let mut scaled = vec![0u8; (dst_w as usize) * (dst_h as usize) * 4];
        for dy in 0..dst_h {
            let sy0 = (u64::from(dy) * u64::from(orig_h) / u64::from(dst_h)) as usize;
            let sy1 = ((u64::from(dy + 1) * u64::from(orig_h) / u64::from(dst_h)) as usize)
                .max(sy0 + 1)
                .min(orig_h as usize);
            let y_step = ((sy1 - sy0) / 4).max(1);
            for dx in 0..dst_w {
                let sx0 = (u64::from(dx) * u64::from(orig_w) / u64::from(dst_w)) as usize;
                let sx1 = ((u64::from(dx + 1) * u64::from(orig_w) / u64::from(dst_w)) as usize)
                    .max(sx0 + 1)
                    .min(orig_w as usize);
                let x_step = ((sx1 - sx0) / 4).max(1);
                let (mut sb, mut sg, mut sr, mut sa, mut cnt) = (0u32, 0u32, 0u32, 0u32, 0u32);
                let mut sy = sy0;
                while sy < sy1 {
                    let row = sy * orig_w as usize;
                    let mut sx = sx0;
                    while sx < sx1 {
                        let si = (row + sx) * 4;
                        sb += u32::from(bgra_full[si]);
                        sg += u32::from(bgra_full[si + 1]);
                        sr += u32::from(bgra_full[si + 2]);
                        sa += u32::from(bgra_full[si + 3]);
                        cnt += 1;
                        sx += x_step;
                    }
                    sy += y_step;
                }
                let c = cnt.max(1);
                let di = (dy as usize * dst_w as usize + dx as usize) * 4;
                scaled[di] = (sb / c) as u8;
                scaled[di + 1] = (sg / c) as u8;
                scaled[di + 2] = (sr / c) as u8;
                scaled[di + 3] = (sa / c) as u8;
            }
        }
        scaled
    };
    Some(ThumbnailBgra {
        width: dst_w,
        height: dst_h,
        orig_width: orig_w,
        orig_height: orig_h,
        bgra_premul,
    })
}

/// Encodes straight `RGBA8` pixels into 100% lossless WebP bytes using pure-Rust `image-webp`.
pub fn encode_rgba_to_webp_lossless(width: u32, height: u32, rgba: &[u8]) -> Option<Vec<u8>> {
    if width == 0
        || height == 0
        || width > MAX_IMAGE_DIM
        || height > MAX_IMAGE_DIM
        || rgba.len()
            != (width as usize)
                .checked_mul(height as usize)?
                .checked_mul(4)?
    {
        return None;
    }
    let mut out = Vec::new();
    WebPEncoder::new(&mut out)
        .encode(rgba, width, height, WebpColorType::Rgba8)
        .ok()?;
    Some(out)
}

/// Decodes a GDI+ compatible image (`PNG` or `BMP`) or pure-Rust `WebP` into full-resolution straight `RGBA8`.
fn decode_gdiplus_full_rgba(bytes: &[u8]) -> Option<(u32, u32, Vec<u8>)> {
    if bytes.is_empty() || bytes.len() > MAX_DIB_BYTES {
        return None;
    }
    if is_webp_bytes(bytes) {
        return decode_webp_rgba(bytes);
    }
    if !ensure_gdiplus() {
        return None;
    }
    let stream = unsafe { SHCreateMemStream(bytes.as_ptr(), bytes.len() as u32) };
    if stream.is_null() {
        return None;
    }
    let mut src_img: *mut GpImage = null_mut();
    if unsafe { GdipLoadImageFromStream(stream, &mut src_img) } != GpOk || src_img.is_null() {
        unsafe { release_istream(stream) };
        return None;
    }
    let mut w = 0u32;
    let mut h = 0u32;
    let dim_ok = unsafe {
        GdipGetImageWidth(src_img, &mut w) == GpOk && GdipGetImageHeight(src_img, &mut h) == GpOk
    };
    if !dim_ok
        || w == 0
        || h == 0
        || w > MAX_IMAGE_DIM
        || h > MAX_IMAGE_DIM
        || u64::from(w).saturating_mul(u64::from(h)) > MAX_IMAGE_PIXELS
    {
        unsafe {
            GdipDisposeImage(src_img);
            release_istream(stream);
        }
        return None;
    }
    let mut bgra = vec![0u8; (w as usize) * (h as usize) * 4];
    let mut dst_bmp: *mut GpBitmap = null_mut();
    let mut graphics: *mut GpGraphics = null_mut();
    let ok = unsafe {
        GdipCreateBitmapFromScan0(
            w as i32,
            h as i32,
            (w as i32) * 4,
            PIXEL_FORMAT_32BPP_ARGB,
            bgra.as_mut_ptr(),
            &mut dst_bmp,
        ) == GpOk
            && !dst_bmp.is_null()
            && GdipGetImageGraphicsContext(dst_bmp.cast(), &mut graphics) == GpOk
            && !graphics.is_null()
            && GdipDrawImageRectI(graphics, src_img, 0, 0, w as i32, h as i32) == GpOk
    };
    unsafe {
        if !graphics.is_null() {
            GdipDeleteGraphics(graphics);
        }
        if !dst_bmp.is_null() {
            GdipDisposeImage(dst_bmp.cast());
        }
        GdipDisposeImage(src_img);
        release_istream(stream);
    }
    if !ok {
        return None;
    }
    // Straight BGRA -> straight RGBA (lossless channel swap).
    for px in bgra.as_chunks_mut::<4>().0 {
        px.swap(0, 2);
    }
    Some((w, h, bgra))
}

/// Re-encodes a clipboard `PNG` into lossless WebP only when WebP is strictly smaller.
pub fn compress_png_to_webp_if_smaller(png_bytes: &[u8]) -> Option<Vec<u8>> {
    let (w, h, rgba) = decode_gdiplus_full_rgba(png_bytes)?;
    let webp = encode_rgba_to_webp_lossless(w, h, &rgba)?;
    (webp.len() < png_bytes.len()).then_some(webp)
}

/// Compresses a raw `CF_DIB` payload into 100% lossless WebP (~95% disk savings).
pub fn compress_dib_to_webp_lossless(dib_bytes: &[u8]) -> Option<(Vec<u8>, u32, u32)> {
    let bmp = clipvaz_core::image_dib::build_bmp_file_from_dib(dib_bytes).ok()?;
    let (w, h, rgba) = decode_gdiplus_full_rgba(&bmp)?;
    let webp = encode_rgba_to_webp_lossless(w, h, &rgba)?;
    Some((webp, w, h))
}

/// Synthesizes both `PNG` (full alpha) and `CF_DIB` (legacy Win32) in RAM from a stored WebP blob.
pub fn decode_webp_to_png_and_dib(webp_bytes: &[u8]) -> Option<(Vec<u8>, Vec<u8>)> {
    let (w, h, rgba) = decode_webp_rgba(webp_bytes)?;
    let bgra_premul = rgba_to_premul_bgra(&rgba);
    let dib = clipvaz_core::image_dib::build_dib_32bpp(w, h, &bgra_premul);

    // Encode PNG in RAM via GDI+ IStream.
    if !ensure_gdiplus() {
        return None;
    }
    let mut bgra_straight = rgba;
    for px in bgra_straight.as_chunks_mut::<4>().0 {
        px.swap(0, 2);
    }
    let mut bmp: *mut GpBitmap = null_mut();
    let stream = unsafe { SHCreateMemStream(null(), 0) };
    if stream.is_null() {
        return None;
    }
    let saved = unsafe {
        GdipCreateBitmapFromScan0(
            w as i32,
            h as i32,
            (w as i32) * 4,
            PIXEL_FORMAT_32BPP_ARGB,
            bgra_straight.as_mut_ptr(),
            &mut bmp,
        ) == GpOk
            && !bmp.is_null()
            && GdipSaveImageToStream(bmp.cast(), stream, &CLSID_PNG_ENCODER, null()) == GpOk
    };
    let png = if saved {
        unsafe { read_all_istream(stream) }
    } else {
        None
    };
    unsafe {
        if !bmp.is_null() {
            GdipDisposeImage(bmp.cast());
        }
        release_istream(stream);
    }
    Some((png?, dib))
}

/// Reads all bytes from a COM `IStream` by seeking to end, rewinding to 0, and reading.
unsafe fn read_all_istream(stream: *mut c_void) -> Option<Vec<u8>> {
    let vtable = unsafe { *(stream as *const *const *const c_void) };
    let read_fn: unsafe extern "system" fn(*mut c_void, *mut c_void, u32, *mut u32) -> HRESULT =
        unsafe { std::mem::transmute(*vtable.add(3)) };
    let seek_fn: unsafe extern "system" fn(*mut c_void, i64, u32, *mut u64) -> HRESULT =
        unsafe { std::mem::transmute(*vtable.add(5)) };

    let mut end_pos = 0u64;
    if unsafe {
        seek_fn(stream, 0, 2 /* STREAM_SEEK_END */, &mut end_pos)
    } < 0
        || end_pos == 0
        || end_pos > MAX_DIB_BYTES as u64
    {
        return None;
    }
    let mut zero_pos = 0u64;
    if unsafe {
        seek_fn(stream, 0, 0 /* STREAM_SEEK_SET */, &mut zero_pos)
    } < 0
    {
        return None;
    }
    let mut buf = vec![0u8; end_pos as usize];
    let mut read_total = 0u32;
    if unsafe {
        read_fn(
            stream,
            buf.as_mut_ptr().cast(),
            buf.len() as u32,
            &mut read_total,
        )
    } < 0
    {
        return None;
    }
    buf.truncate(read_total as usize);
    Some(buf)
}

/// `WINCODEC_ERR_INVALID_COLOR_CONTEXT` / bad color profile error in Windows WIC.
const WINCODEC_ERR_BAD_COLOR_CONTEXT: HRESULT = 0x8898_2F72_u32 as HRESULT;

const fn is_wic_color_context_error(hr: HRESULT) -> bool {
    hr == WINCODEC_ERR_BAD_COLOR_CONTEXT
}

/// Native Windows 11 WIC (`IWICImagingFactory`) fallback decoder for `.avif`, `.heic`, `.heif`,
/// and any OS-installed codec not supported by GDI+.
fn decode_wic_bounded(bytes: &[u8], bound_w: u32, bound_h: u32) -> Option<ThumbnailBgra> {
    if bytes.is_empty() || bytes.len() > MAX_DIB_BYTES {
        return None;
    }
    let _com = crate::shell_thumb::ComGuard::init(COINIT_MULTITHREADED as u32);
    unsafe {
        let mut factory: *mut c_void = null_mut();
        if CoCreateInstance(
            &CLSID_WIC_IMAGING_FACTORY,
            null_mut(),
            CLSCTX_INPROC_SERVER,
            &IID_WIC_IMAGING_FACTORY,
            &mut factory,
        ) < 0
            || factory.is_null()
        {
            return None;
        }
        let stream = SHCreateMemStream(bytes.as_ptr(), bytes.len() as u32);
        if stream.is_null() {
            release_istream(factory);
            return None;
        }

        let f_vt = *(factory as *const *const *const c_void);
        let create_decoder: unsafe extern "system" fn(
            *mut c_void,
            *mut c_void,
            *const GUID,
            u32,
            *mut *mut c_void,
        ) -> HRESULT = std::mem::transmute(*f_vt.add(4));
        let create_converter: unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> HRESULT =
            std::mem::transmute(*f_vt.add(10));
        let create_scaler: unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> HRESULT =
            std::mem::transmute(*f_vt.add(11));

        let mut decoder: *mut c_void = null_mut();
        if create_decoder(factory, stream, null(), 0, &mut decoder) < 0 || decoder.is_null() {
            release_istream(stream);
            release_istream(factory);
            return None;
        }

        let d_vt = *(decoder as *const *const *const c_void);
        let get_frame: unsafe extern "system" fn(*mut c_void, u32, *mut *mut c_void) -> HRESULT =
            std::mem::transmute(*d_vt.add(13));
        let mut frame: *mut c_void = null_mut();
        if get_frame(decoder, 0, &mut frame) < 0 || frame.is_null() {
            release_istream(decoder);
            release_istream(stream);
            release_istream(factory);
            return None;
        }

        let fr_vt = *(frame as *const *const *const c_void);
        let get_size: unsafe extern "system" fn(*mut c_void, *mut u32, *mut u32) -> HRESULT =
            std::mem::transmute(*fr_vt.add(3));
        let mut orig_w = 0u32;
        let mut orig_h = 0u32;
        if get_size(frame, &mut orig_w, &mut orig_h) < 0
            || orig_w == 0
            || orig_h == 0
            || orig_w > MAX_IMAGE_DIM
            || orig_h > MAX_IMAGE_DIM
            || u64::from(orig_w).saturating_mul(u64::from(orig_h)) > MAX_IMAGE_PIXELS
        {
            release_istream(frame);
            release_istream(decoder);
            release_istream(stream);
            release_istream(factory);
            return None;
        }

        let (dst_w, dst_h) = fit_dimensions(orig_w, orig_h, bound_w, bound_h);
        let mut converter: *mut c_void = null_mut();
        let mut scaler: *mut c_void = null_mut();
        let mut result: Option<ThumbnailBgra> = None;

        if create_converter(factory, &mut converter) >= 0 && !converter.is_null() {
            let c_vt = *(converter as *const *const *const c_void);
            let conv_init: unsafe extern "system" fn(
                *mut c_void,
                *mut c_void,
                *const GUID,
                u32,
                *mut c_void,
                f64,
                u32,
            ) -> HRESULT = std::mem::transmute(*c_vt.add(8));
            if conv_init(
                converter,
                frame,
                &GUID_WIC_PIXEL_FORMAT_32BPP_PBGRA,
                0,
                null_mut(),
                0.0,
                0,
            ) >= 0
            {
                let source_for_copy = if dst_w != orig_w || dst_h != orig_h {
                    if create_scaler(factory, &mut scaler) >= 0 && !scaler.is_null() {
                        let s_vt = *(scaler as *const *const *const c_void);
                        let scale_init: unsafe extern "system" fn(
                            *mut c_void,
                            *mut c_void,
                            u32,
                            u32,
                            u32,
                        )
                            -> HRESULT = std::mem::transmute(*s_vt.add(8));
                        if scale_init(scaler, converter, dst_w, dst_h, 2 /* Fant/Bicubic */) >= 0 {
                            scaler
                        } else {
                            null_mut()
                        }
                    } else {
                        null_mut()
                    }
                } else {
                    converter
                };

                if !source_for_copy.is_null() {
                    let src_vt = *(source_for_copy as *const *const *const c_void);
                    let copy_pixels: unsafe extern "system" fn(
                        *mut c_void,
                        *const c_void,
                        u32,
                        u32,
                        *mut u8,
                    ) -> HRESULT = std::mem::transmute(*src_vt.add(7));
                    let stride = dst_w * 4;
                    let mut bgra_premul = vec![0u8; (stride as usize) * (dst_h as usize)];
                    let copy_hr = copy_pixels(
                        source_for_copy,
                        null(),
                        stride,
                        bgra_premul.len() as u32,
                        bgra_premul.as_mut_ptr(),
                    );
                    if copy_hr >= 0 {
                        let orient = clipvaz_core::image_meta::detect_jpeg_exif_orientation(bytes)
                            .unwrap_or(1);
                        result = Some(apply_exif_orientation_bgra(
                            ThumbnailBgra {
                                width: dst_w,
                                height: dst_h,
                                orig_width: orig_w,
                                orig_height: orig_h,
                                bgra_premul,
                            },
                            orient,
                        ));
                    } else if is_wic_color_context_error(copy_hr) {
                        // Retry directly from frame-level converter when scaler fails on ICC profile,
                        // enforcing thumbnail bounds and EXIF orientation so oversized photos never bypass IPC limits.
                        let conv_vt = *(converter as *const *const *const c_void);
                        let direct_copy: unsafe extern "system" fn(
                            *mut c_void,
                            *const c_void,
                            u32,
                            u32,
                            *mut u8,
                        )
                            -> HRESULT = std::mem::transmute(*conv_vt.add(7));
                        let raw_stride = orig_w * 4;
                        let mut raw_buf = vec![0u8; (raw_stride as usize) * (orig_h as usize)];
                        if source_for_copy != converter
                            && direct_copy(
                                converter,
                                null(),
                                raw_stride,
                                raw_buf.len() as u32,
                                raw_buf.as_mut_ptr(),
                            ) >= 0
                        {
                            let bounded = if orig_w > dst_w || orig_h > dst_h {
                                let mut scaled = vec![0u8; (dst_w as usize) * (dst_h as usize) * 4];
                                for dy in 0..dst_h {
                                    let sy = ((u64::from(dy) * u64::from(orig_h))
                                        / u64::from(dst_h))
                                    .min(u64::from(orig_h - 1))
                                        as usize;
                                    for dx in 0..dst_w {
                                        let sx = ((u64::from(dx) * u64::from(orig_w))
                                            / u64::from(dst_w))
                                        .min(u64::from(orig_w - 1))
                                            as usize;
                                        let si = (sy * orig_w as usize + sx) * 4;
                                        let di = (dy as usize * dst_w as usize + dx as usize) * 4;
                                        scaled[di..di + 4].copy_from_slice(&raw_buf[si..si + 4]);
                                    }
                                }
                                scaled
                            } else {
                                raw_buf
                            };
                            let orient =
                                clipvaz_core::image_meta::detect_jpeg_exif_orientation(bytes)
                                    .unwrap_or(1);
                            result = Some(apply_exif_orientation_bgra(
                                ThumbnailBgra {
                                    width: dst_w,
                                    height: dst_h,
                                    orig_width: orig_w,
                                    orig_height: orig_h,
                                    bgra_premul: bounded,
                                },
                                orient,
                            ));
                        }
                    }
                }
            }
        }

        if !scaler.is_null() {
            release_istream(scaler);
        }
        if !converter.is_null() {
            release_istream(converter);
        }
        release_istream(frame);
        release_istream(decoder);
        release_istream(stream);
        release_istream(factory);
        result
    }
}

/// Decodes a stored `PNG` image into a top-down 32bpp `CF_DIB` buffer in RAM so legacy
/// Win32 apps (Paint, WordPad) can paste PNG-stored screenshots seamlessly.
pub fn decode_png_to_dib_bytes(png_bytes: &[u8]) -> Option<Vec<u8>> {
    let meta = parse_png_header(png_bytes).ok()?;
    let decoded = decode_encoded_image_bounded(png_bytes, meta.width, meta.height)?;
    Some(clipvaz_core::image_dib::build_dib_32bpp(
        decoded.width,
        decoded.height,
        &decoded.bgra_premul,
    ))
}

/// Multi-frame animation decoded via Windows WIC, bounded to fit well under `1 MiB` IPC frame.
#[derive(Debug, Clone)]
pub struct AnimatedFramesBgra {
    pub width: u32,
    pub height: u32,
    pub orig_width: u32,
    pub orig_height: u32,
    pub delays_ms: Vec<u16>,
    pub frames_bgra: Vec<Vec<u8>>,
}

const MAX_ANIM_FRAMES: usize = 32;
const MAX_ANIM_TOTAL_BYTES: usize = 768 * 1024;
const MAX_ANIM_FILE_BYTES: u64 = 16 * 1024 * 1024;

/// Extracts GIF per-frame delays (in ms, clamped `30..=1000`) from Graphic Control Extensions.
fn parse_gif_frame_delays_ms(bytes: &[u8]) -> Vec<u16> {
    let mut delays = Vec::new();
    if bytes.len() < 14 || (!bytes.starts_with(b"GIF89a") && !bytes.starts_with(b"GIF87a")) {
        return delays;
    }
    let mut i = 0usize;
    while i + 8 <= bytes.len() {
        // Graphic Control Extension: 0x21 0xF9 0x04 <packed> <delay_lo> <delay_hi> <trans> 0x00
        if bytes[i] == 0x21 && bytes[i + 1] == 0xF9 && bytes[i + 2] == 0x04 && bytes[i + 7] == 0x00
        {
            let cs = u16::from_le_bytes([bytes[i + 4], bytes[i + 5]]);
            let ms = if cs <= 1 {
                100
            } else {
                (cs.saturating_mul(10)).clamp(30, 1000)
            };
            delays.push(ms);
            i += 8;
        } else {
            i += 1;
        }
    }
    delays
}

/// Decodes multi-frame GIF/WebP animation via Windows 11 WIC into bounded premultiplied BGRA frames.
/// Returns `None` for static single-frame images or invalid inputs.
pub fn decode_animated_frames(
    bytes: &[u8],
    max_width: u32,
    max_height: u32,
) -> Option<AnimatedFramesBgra> {
    if bytes.is_empty() || bytes.len() > MAX_DIB_BYTES {
        return None;
    }
    let bound_w = max_width.clamp(MIN_THUMB_DIM, MAX_THUMB_WIDTH);
    let bound_h = max_height.clamp(MIN_THUMB_DIM, MAX_THUMB_HEIGHT);
    let gif_delays = parse_gif_frame_delays_ms(bytes);

    let _com = crate::shell_thumb::ComGuard::init(COINIT_MULTITHREADED as u32);
    unsafe {
        let mut factory: *mut c_void = null_mut();
        if CoCreateInstance(
            &CLSID_WIC_IMAGING_FACTORY,
            null_mut(),
            CLSCTX_INPROC_SERVER,
            &IID_WIC_IMAGING_FACTORY,
            &mut factory,
        ) < 0
            || factory.is_null()
        {
            return None;
        }
        let stream = SHCreateMemStream(bytes.as_ptr(), bytes.len() as u32);
        if stream.is_null() {
            release_istream(factory);
            return None;
        }
        let f_vt = *(factory as *const *const *const c_void);
        let create_decoder: unsafe extern "system" fn(
            *mut c_void,
            *mut c_void,
            *const GUID,
            u32,
            *mut *mut c_void,
        ) -> HRESULT = std::mem::transmute(*f_vt.add(4));
        let create_converter: unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> HRESULT =
            std::mem::transmute(*f_vt.add(10));
        let create_scaler: unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> HRESULT =
            std::mem::transmute(*f_vt.add(11));

        let mut decoder: *mut c_void = null_mut();
        if create_decoder(factory, stream, null(), 0, &mut decoder) < 0 || decoder.is_null() {
            release_istream(stream);
            release_istream(factory);
            return None;
        }
        let d_vt = *(decoder as *const *const *const c_void);
        let get_frame_count: unsafe extern "system" fn(*mut c_void, *mut u32) -> HRESULT =
            std::mem::transmute(*d_vt.add(12));
        let get_frame: unsafe extern "system" fn(*mut c_void, u32, *mut *mut c_void) -> HRESULT =
            std::mem::transmute(*d_vt.add(13));

        let mut total_frames = 0u32;
        if get_frame_count(decoder, &mut total_frames) < 0 || total_frames <= 1 {
            release_istream(decoder);
            release_istream(stream);
            release_istream(factory);
            return None;
        }

        // Probe frame 0 dimensions to compute a uniform budget-safe target size.
        let mut frame0: *mut c_void = null_mut();
        if get_frame(decoder, 0, &mut frame0) < 0 || frame0.is_null() {
            release_istream(decoder);
            release_istream(stream);
            release_istream(factory);
            return None;
        }
        let fr0_vt = *(frame0 as *const *const *const c_void);
        let get_size0: unsafe extern "system" fn(*mut c_void, *mut u32, *mut u32) -> HRESULT =
            std::mem::transmute(*fr0_vt.add(3));
        let mut orig_w = 0u32;
        let mut orig_h = 0u32;
        let dim_ok = get_size0(frame0, &mut orig_w, &mut orig_h) >= 0;
        release_istream(frame0);
        if !dim_ok || orig_w == 0 || orig_h == 0 || orig_w > MAX_IMAGE_DIM || orig_h > MAX_IMAGE_DIM
        {
            release_istream(decoder);
            release_istream(stream);
            release_istream(factory);
            return None;
        }

        let target_count = (total_frames as usize).min(MAX_ANIM_FRAMES);
        let (mut dst_w, mut dst_h) = fit_dimensions(orig_w, orig_h, bound_w, bound_h);
        // Scale down uniformly if total animation bytes would exceed `MAX_ANIM_TOTAL_BYTES`.
        let total_px = (dst_w as usize)
            .saturating_mul(dst_h as usize)
            .saturating_mul(target_count)
            .saturating_mul(4);
        if total_px > MAX_ANIM_TOTAL_BYTES {
            let ratio = (MAX_ANIM_TOTAL_BYTES as f64 / total_px as f64).sqrt();
            dst_w = ((dst_w as f64 * ratio).floor() as u32).max(MIN_THUMB_DIM);
            dst_h = ((dst_h as f64 * ratio).floor() as u32).max(MIN_THUMB_DIM);
        }

        let mut frames_bgra = Vec::with_capacity(target_count);
        let mut delays_ms = Vec::with_capacity(target_count);
        let mut canvas_bgra = vec![0u8; (dst_w as usize) * (dst_h as usize) * 4];
        for slot in 0..target_count {
            let src_idx = ((slot * total_frames as usize) / target_count) as u32;
            let mut frame: *mut c_void = null_mut();
            if get_frame(decoder, src_idx, &mut frame) < 0 || frame.is_null() {
                continue;
            }
            let mut converter: *mut c_void = null_mut();
            let mut scaler: *mut c_void = null_mut();
            if create_converter(factory, &mut converter) >= 0 && !converter.is_null() {
                let c_vt = *(converter as *const *const *const c_void);
                let conv_init: unsafe extern "system" fn(
                    *mut c_void,
                    *mut c_void,
                    *const GUID,
                    u32,
                    *mut c_void,
                    f64,
                    u32,
                ) -> HRESULT = std::mem::transmute(*c_vt.add(8));
                if conv_init(
                    converter,
                    frame,
                    &GUID_WIC_PIXEL_FORMAT_32BPP_PBGRA,
                    0,
                    null_mut(),
                    0.0,
                    0,
                ) >= 0
                {
                    let source_for_copy =
                        if create_scaler(factory, &mut scaler) >= 0 && !scaler.is_null() {
                            let s_vt = *(scaler as *const *const *const c_void);
                            let scale_init: unsafe extern "system" fn(
                                *mut c_void,
                                *mut c_void,
                                u32,
                                u32,
                                u32,
                            )
                                -> HRESULT = std::mem::transmute(*s_vt.add(8));
                            if scale_init(scaler, converter, dst_w, dst_h, 2) >= 0 {
                                scaler
                            } else {
                                converter
                            }
                        } else {
                            converter
                        };
                    let src_vt = *(source_for_copy as *const *const *const c_void);
                    let copy_pixels: unsafe extern "system" fn(
                        *mut c_void,
                        *const c_void,
                        u32,
                        u32,
                        *mut u8,
                    ) -> HRESULT = std::mem::transmute(*src_vt.add(7));
                    let stride = dst_w * 4;
                    let mut buf = vec![0u8; (stride as usize) * (dst_h as usize)];
                    if copy_pixels(
                        source_for_copy,
                        null(),
                        stride,
                        buf.len() as u32,
                        buf.as_mut_ptr(),
                    ) >= 0
                    {
                        // Composite frame alpha-over previous canvas so delta-encoded GIFs never flash black.
                        if frames_bgra.is_empty() {
                            canvas_bgra.copy_from_slice(&buf);
                        } else {
                            for (dst, src) in canvas_bgra
                                .as_chunks_mut::<4>()
                                .0
                                .iter_mut()
                                .zip(buf.as_chunks::<4>().0.iter())
                            {
                                let sa = u32::from(src[3]);
                                if sa == 255 {
                                    *dst = *src;
                                } else if sa > 0 {
                                    let inv = 255 - sa;
                                    dst[0] =
                                        (u32::from(src[0]) + (u32::from(dst[0]) * inv + 127) / 255)
                                            .min(255) as u8;
                                    dst[1] =
                                        (u32::from(src[1]) + (u32::from(dst[1]) * inv + 127) / 255)
                                            .min(255) as u8;
                                    dst[2] =
                                        (u32::from(src[2]) + (u32::from(dst[2]) * inv + 127) / 255)
                                            .min(255) as u8;
                                    dst[3] =
                                        (sa + (u32::from(dst[3]) * inv + 127) / 255).min(255) as u8;
                                }
                            }
                        }
                        frames_bgra.push(canvas_bgra.clone());
                        let base_delay = gif_delays.get(src_idx as usize).copied().unwrap_or(80);
                        let step_mult = (total_frames as usize / target_count).max(1) as u16;
                        delays_ms.push(base_delay.saturating_mul(step_mult).clamp(30, 1000));
                    }
                }
            }
            if !scaler.is_null() {
                release_istream(scaler);
            }
            if !converter.is_null() {
                release_istream(converter);
            }
            release_istream(frame);
        }

        release_istream(decoder);
        release_istream(stream);
        release_istream(factory);

        if frames_bgra.len() <= 1 {
            return None;
        }
        Some(AnimatedFramesBgra {
            width: dst_w,
            height: dst_h,
            orig_width: orig_w,
            orig_height: orig_h,
            delays_ms,
            frames_bgra,
        })
    }
}

/// Returns true if a local path is an offline/OneDrive cloud-only placeholder.
fn is_cloud_only_placeholder(path: &Path) -> bool {
    crate::convert::is_cloud_only_file(path)
}

/// Decodes a local non-UNC animated `.gif`/`.webp` file into bounded premultiplied BGRA frames.
pub fn decode_animated_file_frames(
    path: &Path,
    max_width: u32,
    max_height: u32,
) -> Option<AnimatedFramesBgra> {
    let raw = path.to_string_lossy();
    if is_unc_network_path(&raw)
        || is_cloud_only_placeholder(path)
        || classify_file_path(&raw) == FilePreviewCategory::SensitiveBlocked
        || !is_animated_image_path(&raw)
    {
        return None;
    }
    let meta = fs::metadata(path).ok()?;
    if !meta.is_file() || meta.len() == 0 || meta.len() > MAX_ANIM_FILE_BYTES {
        return None;
    }
    let bytes = fs::read(path).ok()?;
    decode_animated_frames(&bytes, max_width, max_height)
}

/// Decodes an encoded image (`PNG`, `JPEG`, `GIF`, `BMP`, `TIFF`, `ICO`) from memory into a
/// bounded premultiplied BGRA8 bitmap using native Windows GDI+.
/// Enforces `MAX_IMAGE_DIM` and `MAX_IMAGE_PIXELS` strictly before allocating output memory.
pub fn decode_encoded_image_thumbnail(
    bytes: &[u8],
    max_width: u32,
    max_height: u32,
) -> Option<ThumbnailBgra> {
    let bound_w = max_width.clamp(MIN_THUMB_DIM, MAX_THUMB_WIDTH);
    let bound_h = max_height.clamp(MIN_THUMB_DIM, MAX_THUMB_HEIGHT);
    decode_encoded_image_bounded(bytes, bound_w, bound_h)
}

fn decode_encoded_image_bounded(bytes: &[u8], bound_w: u32, bound_h: u32) -> Option<ThumbnailBgra> {
    if bytes.is_empty() || bytes.len() > MAX_DIB_BYTES {
        return None;
    }
    if is_webp_bytes(bytes) {
        return decode_webp_bounded(bytes, bound_w, bound_h);
    }
    if bytes.starts_with(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A])
        && parse_png_header(bytes).is_err()
    {
        return None;
    }
    if !ensure_gdiplus() {
        return decode_wic_bounded(bytes, bound_w, bound_h);
    }

    let stream = unsafe { SHCreateMemStream(bytes.as_ptr(), bytes.len() as u32) };
    if stream.is_null() {
        return None;
    }

    let mut src_img: *mut GpImage = null_mut();
    let load_status = unsafe { GdipLoadImageFromStream(stream, &mut src_img) };
    if load_status != GpOk || src_img.is_null() {
        unsafe { release_istream(stream) };
        // Fallback to native Windows 11 WIC for AVIF, HEIC, HEIF, and other OS-installed codecs.
        return decode_wic_bounded(bytes, bound_w, bound_h);
    }

    let mut orig_w: u32 = 0;
    let mut orig_h: u32 = 0;
    let dim_ok = unsafe {
        GdipGetImageWidth(src_img, &mut orig_w) == GpOk
            && GdipGetImageHeight(src_img, &mut orig_h) == GpOk
    };
    if !dim_ok
        || orig_w == 0
        || orig_h == 0
        || orig_w > MAX_IMAGE_DIM
        || orig_h > MAX_IMAGE_DIM
        || u64::from(orig_w).saturating_mul(u64::from(orig_h)) > MAX_IMAGE_PIXELS
    {
        unsafe {
            GdipDisposeImage(src_img);
            release_istream(stream);
        }
        return None;
    }

    let (dst_w, dst_h) = fit_dimensions(orig_w, orig_h, bound_w, bound_h);
    let stride = (dst_w as i32) * 4;
    let mut bgra_premul = vec![0u8; (dst_w as usize) * (dst_h as usize) * 4];

    let mut dst_bmp: *mut GpBitmap = null_mut();
    let mut graphics: *mut GpGraphics = null_mut();
    let ok = unsafe {
        GdipCreateBitmapFromScan0(
            dst_w as i32,
            dst_h as i32,
            stride,
            PIXEL_FORMAT_32BPP_PARGB,
            bgra_premul.as_mut_ptr(),
            &mut dst_bmp,
        ) == GpOk
            && !dst_bmp.is_null()
            && GdipGetImageGraphicsContext(dst_bmp.cast(), &mut graphics) == GpOk
            && !graphics.is_null()
            && {
                let _ = GdipSetInterpolationMode(graphics, InterpolationModeHighQualityBicubic);
                GdipDrawImageRectI(graphics, src_img, 0, 0, dst_w as i32, dst_h as i32) == GpOk
            }
    };

    unsafe {
        if !graphics.is_null() {
            GdipDeleteGraphics(graphics);
        }
        if !dst_bmp.is_null() {
            GdipDisposeImage(dst_bmp.cast());
        }
        GdipDisposeImage(src_img);
        release_istream(stream);
    }

    if !ok {
        return None;
    }

    let thumb = ThumbnailBgra {
        width: dst_w,
        height: dst_h,
        orig_width: orig_w,
        orig_height: orig_h,
        bgra_premul,
    };
    if let Some(orient) = clipvaz_core::image_meta::detect_jpeg_exif_orientation(bytes) {
        Some(apply_exif_orientation_bgra(thumb, orient))
    } else {
        Some(thumb)
    }
}

/// Reads a bounded image file from disk without holding a file lock and decodes its thumbnail.
pub fn decode_image_file_thumbnail(
    path: &Path,
    max_width: u32,
    max_height: u32,
) -> Option<(ThumbnailBgra, u64)> {
    let meta = fs::metadata(path).ok()?;
    if !meta.is_file() || meta.len() == 0 || meta.len() > MAX_DIB_BYTES as u64 {
        return None;
    }
    let bytes = fs::read(path).ok()?;
    let thumb = decode_encoded_image_thumbnail(&bytes, max_width, max_height)?;
    Some((thumb, meta.len()))
}

/// Structured preview returned by `Request::GetFilePreview` for `FileList` clips.
pub struct FilePreviewResult {
    pub summary: String,
    pub snippet: Option<String>,
    pub has_image_thumb: bool,
    pub missing_count: u32,
}

/// Inspects an Explorer `FileList` clip safely without reading sensitive files or blocking on large files.
pub fn build_file_preview(paths: &[String]) -> FilePreviewResult {
    if paths.is_empty() {
        return FilePreviewResult {
            summary: "0 files".to_owned(),
            snippet: None,
            has_image_thumb: false,
            missing_count: 0,
        };
    }

    if paths.len() == 1 {
        let raw = &paths[0];
        let p = Path::new(raw);
        let name = p
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| raw.clone());
        let Ok(meta) = fs::metadata(p) else {
            return FilePreviewResult {
                summary: format!("{name} · Missing on disk"),
                snippet: Some(format!("File moved or deleted:\n{raw}")),
                has_image_thumb: false,
                missing_count: 1,
            };
        };
        if meta.is_dir() {
            let count = fs::read_dir(p)
                .map(|rd| rd.take(1_000).count())
                .unwrap_or(0);
            let suffix = if count >= 1_000 { "1000+" } else { "" };
            let count_str = if suffix.is_empty() {
                format!("{count} items")
            } else {
                format!("{suffix} items")
            };
            return FilePreviewResult {
                summary: format!("{name} · Folder · {count_str}"),
                snippet: Some(raw.clone()),
                has_image_thumb: false,
                missing_count: 0,
            };
        }

        let size_str = format_file_size(meta.len());
        if is_unc_network_path(raw) {
            return FilePreviewResult {
                summary: format!("{name} · {size_str} · Network Path"),
                snippet: Some(format!(
                    "Network path preview skipped for responsiveness.\n\n{raw}"
                )),
                has_image_thumb: false,
                missing_count: 0,
            };
        }
        if is_cloud_only_placeholder(Path::new(raw)) {
            return FilePreviewResult {
                summary: format!("{name} · {size_str} · Cloud-Only"),
                snippet: Some(format!(
                    "Skipped to avoid downloading an online-only file.\n\n{raw}"
                )),
                has_image_thumb: false,
                missing_count: 0,
            };
        }
        let badge = classify_file_badge(raw);
        match classify_file_path(raw) {
            FilePreviewCategory::SensitiveBlocked => FilePreviewResult {
                summary: format!("{name} · {size_str} · Sensitive File"),
                snippet: Some(format!(
                    "Content hidden for security (.env / key / certificate).\n\n{raw}"
                )),
                has_image_thumb: false,
                missing_count: 0,
            },
            FilePreviewCategory::Image => {
                let lower = raw.to_ascii_lowercase();
                let exif_suffix =
                    if (lower.ends_with(".jpg") || lower.ends_with(".jpeg")) && meta.len() > 0 {
                        read_jpeg_exif_line(p)
                    } else {
                        None
                    };
                let summary = match exif_suffix {
                    Some(exif) => format!("{name} · {size_str} · {badge} · {exif}"),
                    None => format!("{name} · {size_str} · {badge}"),
                };
                FilePreviewResult {
                    summary,
                    snippet: None,
                    has_image_thumb: meta.len() > 0 && meta.len() <= MAX_DIB_BYTES as u64,
                    missing_count: 0,
                }
            }
            FilePreviewCategory::TextCode => {
                let (snippet, summary_suffix) = match read_bounded_text_snippet(p, meta.len()) {
                    Some(dec) if dec.truncated => (dec.text, " (0 ~ 8 KB)"),
                    Some(dec) => (dec.text, ""),
                    None => (raw.clone(), ""),
                };
                FilePreviewResult {
                    summary: format!("{name} · {size_str} · {badge}{summary_suffix}"),
                    snippet: Some(snippet),
                    has_image_thumb: false,
                    missing_count: 0,
                }
            }
            FilePreviewCategory::Archive => {
                let lower = raw.to_ascii_lowercase();
                let zip_snippet = if clipvaz_core::zip_inspect::is_zip_container_ext(&lower) {
                    read_zip_preview_snippet(p, meta.len())
                } else {
                    None
                };
                FilePreviewResult {
                    summary: format!("{name} · {size_str} · {badge}"),
                    snippet: Some(zip_snippet.unwrap_or_else(|| raw.clone())),
                    has_image_thumb: false,
                    missing_count: 0,
                }
            }
            FilePreviewCategory::Database => {
                let db_snippet = read_sqlite_preview_snippet(p);
                FilePreviewResult {
                    summary: format!("{name} · {size_str} · {badge}"),
                    snippet: Some(db_snippet.unwrap_or_else(|| raw.clone())),
                    has_image_thumb: false,
                    missing_count: 0,
                }
            }
            FilePreviewCategory::Executable => {
                let exe_snippet = read_exe_version_snippet(p);
                FilePreviewResult {
                    summary: format!("{name} · {size_str} · {badge}"),
                    snippet: Some(exe_snippet.unwrap_or_else(|| raw.clone())),
                    has_image_thumb: false,
                    missing_count: 0,
                }
            }
            FilePreviewCategory::Font => {
                let family = read_font_family_from_path(p);
                let summary = match family {
                    Some(fam) => format!("{name} · {size_str} · {badge} · {fam}"),
                    None => format!("{name} · {size_str} · {badge}"),
                };
                FilePreviewResult {
                    summary,
                    snippet: Some(raw.clone()),
                    has_image_thumb: false,
                    missing_count: 0,
                }
            }
            FilePreviewCategory::Document
            | FilePreviewCategory::Video
            | FilePreviewCategory::Model3D => {
                let lower = raw.to_ascii_lowercase();
                let has_thumb = crate::shell_thumb::is_safe_local_shell_thumb_candidate(p)
                    || lower.ends_with(".pdn")
                    || lower.ends_with(".kra")
                    || lower.ends_with(".xmind");
                let snippet = if lower.ends_with(".cer")
                    || lower.ends_with(".crt")
                    || lower.ends_with(".der")
                {
                    read_public_cert_snippet(p).unwrap_or_else(|| raw.clone())
                } else if clipvaz_core::zip_inspect::is_zip_container_ext(&lower) {
                    read_zip_preview_snippet(p, meta.len()).unwrap_or_else(|| raw.clone())
                } else {
                    raw.clone()
                };
                FilePreviewResult {
                    summary: format!("{name} · {size_str} · {badge}"),
                    snippet: Some(snippet),
                    has_image_thumb: has_thumb,
                    missing_count: 0,
                }
            }
            FilePreviewCategory::Audio | FilePreviewCategory::Other => {
                let lower = raw.to_ascii_lowercase();
                let snippet = if lower.ends_with(".url") {
                    read_safe_url_shortcut_snippet(p).unwrap_or_else(|| raw.clone())
                } else {
                    raw.clone()
                };
                FilePreviewResult {
                    summary: format!("{name} · {size_str} · {badge}"),
                    snippet: Some(snippet),
                    has_image_thumb: false,
                    missing_count: 0,
                }
            }
        }
    } else {
        let mut total_bytes: u64 = 0;
        let mut missing_count: u32 = 0;
        let mut lines = Vec::with_capacity(paths.len().min(32));
        let mut first_image_exists = false;

        for (idx, raw) in paths.iter().enumerate() {
            let p = Path::new(raw);
            let name = p
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| raw.clone());
            match fs::metadata(p) {
                Ok(meta) => {
                    if meta.is_file() {
                        total_bytes = total_bytes.saturating_add(meta.len());
                        if idx == 0
                            && classify_file_path(raw) == FilePreviewCategory::Image
                            && meta.len() <= MAX_DIB_BYTES as u64
                        {
                            first_image_exists = true;
                        }
                        if lines.len() < 30 {
                            lines.push(format!("{name} ({})", format_file_size(meta.len())));
                        }
                    } else if lines.len() < 30 {
                        lines.push(format!("{name} (Folder)"));
                    }
                }
                Err(_) => {
                    missing_count += 1;
                    if lines.len() < 30 {
                        lines.push(format!("{name} (Missing)"));
                    }
                }
            }
        }
        if paths.len() > 30 {
            lines.push(format!("... +{} more", paths.len() - 30));
        }

        let summary = if missing_count > 0 {
            format!(
                "{} items · {} · {missing_count} missing",
                paths.len(),
                format_file_size(total_bytes)
            )
        } else {
            format!("{} items · {}", paths.len(), format_file_size(total_bytes))
        };
        FilePreviewResult {
            summary,
            snippet: Some(lines.join("\n")),
            has_image_thumb: first_image_exists,
            missing_count,
        }
    }
}

fn read_zip_preview_snippet(path: &Path, file_len: u64) -> Option<String> {
    use std::io::{Read, Seek, SeekFrom};
    if file_len < 22 {
        return None;
    }
    let mut file = fs::File::open(path).ok()?;
    let read_len = (file_len as usize).min(MAX_ZIP_TAIL_BYTES);
    let start = file_len - read_len as u64;
    file.seek(SeekFrom::Start(start)).ok()?;
    let mut buf = vec![0u8; read_len];
    file.read_exact(&mut buf).ok()?;
    match inspect_zip_tail_detailed(&buf, file_len) {
        Ok(summary) => Some(format_zip_preview_snippet(&summary)),
        Err(ZipInspectError::Zip64OrLargeCentralDir) => Some(
            "Archive directory exceeds 64 KB preview tail (ZIP64 or large archive) — press Enter to paste."
                .to_owned(),
        ),
        Err(ZipInspectError::Invalid) => None,
    }
}

fn read_font_family_from_path(path: &Path) -> Option<String> {
    use std::io::Read;
    let mut file = fs::File::open(path).ok()?;
    let mut buf = vec![0u8; MAX_FONT_HEADER_BYTES];
    let n = file.read(&mut buf).ok()?;
    buf.truncate(n);
    parse_font_family_name(&buf)
}

fn read_bounded_text_snippet(
    path: &Path,
    file_len: u64,
) -> Option<clipvaz_core::file_list::DecodedTextSnippet> {
    let file = File::open(path).ok()?;
    let mut buf = Vec::with_capacity(MAX_FILE_SNIPPET_BYTES.min(4096));
    file.take(MAX_FILE_SNIPPET_BYTES as u64)
        .read_to_end(&mut buf)
        .ok()?;
    decode_bounded_text_preview(&buf, file_len)
}

/// Safely inspects a local SQLite database strictly in read-only mode (`SQLITE_OPEN_READ_ONLY` +
/// `PRAGMA query_only = ON`) and formats tables + first 8 rows of the first table as Markdown.
fn read_sqlite_preview_snippet(path: &Path) -> Option<String> {
    use rusqlite::{Connection, OpenFlags, types::ValueRef};

    let conn = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .ok()?;
    let _ = conn.execute_batch(
        "PRAGMA query_only = ON; PRAGMA trusted_schema = OFF; PRAGMA busy_timeout = 120;",
    );

    let mut stmt = conn
        .prepare("SELECT name FROM sqlite_master WHERE type = 'table' AND name NOT LIKE 'sqlite_%' ORDER BY name LIMIT 16")
        .ok()?;
    let tables: Vec<String> = stmt
        .query_map([], |row| row.get::<_, String>(0))
        .ok()?
        .filter_map(Result::ok)
        .collect();
    if tables.is_empty() {
        return Some("## SQLite Database\n\nNo user tables found.".to_owned());
    }

    let mut out = String::new();
    out.push_str(&format!("## Tables ({})\n", tables.len()));
    let mut first_table_rows: Option<(String, i64)> = None;
    for tbl in &tables {
        let escaped = tbl.replace('"', "\"\"");
        let count: i64 = conn
            .query_row(
                &format!("SELECT COUNT(*) FROM (SELECT 1 FROM \"{escaped}\" LIMIT 100001)"),
                [],
                |r| r.get(0),
            )
            .unwrap_or(0);
        let count_lbl = if count > 100_000 {
            "100,000+ rows".to_owned()
        } else {
            format!("{count} rows")
        };
        out.push_str(&format!("- `{tbl}` ({count_lbl})\n"));
        if first_table_rows.is_none() {
            first_table_rows = Some((tbl.clone(), count));
        }
    }

    if let Some((first_tbl, _)) = first_table_rows {
        let escaped = first_tbl.replace('"', "\"\"");
        if let Ok(mut sample) = conn.prepare(&format!("SELECT * FROM \"{escaped}\" LIMIT 8")) {
            let col_names: Vec<String> = sample
                .column_names()
                .take(6)
                .map(|c| c.replace('|', "/"))
                .collect();
            if !col_names.is_empty() {
                out.push_str(&format!("\n## Preview: {first_tbl}\n"));
                out.push_str(&format!("| {} |\n", col_names.join(" | ")));
                let sep: Vec<&str> = col_names.iter().map(|_| "---").collect();
                out.push_str(&format!("| {} |\n", sep.join(" | ")));
                let col_count = col_names.len();
                if let Ok(rows) = sample.query_map([], |row| {
                    let mut cells = Vec::with_capacity(col_count);
                    for i in 0..col_count {
                        let cell = match row.get_ref(i) {
                            Ok(ValueRef::Null) => "NULL".to_owned(),
                            Ok(ValueRef::Integer(v)) => v.to_string(),
                            Ok(ValueRef::Real(v)) => format!("{v:.4}")
                                .trim_end_matches('0')
                                .trim_end_matches('.')
                                .to_owned(),
                            Ok(ValueRef::Text(bytes)) => {
                                let s = String::from_utf8_lossy(bytes)
                                    .replace(['\r', '\n'], " ")
                                    .replace('|', "/");
                                if s.chars().count() > 28 {
                                    format!("{}…", s.chars().take(27).collect::<String>())
                                } else {
                                    s
                                }
                            }
                            Ok(ValueRef::Blob(b)) => format!("<BLOB {} B>", b.len()),
                            Err(_) => "?".to_owned(),
                        };
                        cells.push(cell);
                    }
                    Ok(cells)
                }) {
                    for cells in rows.flatten() {
                        out.push_str(&format!("| {} |\n", cells.join(" | ")));
                    }
                }
            }
        }
    }
    Some(out)
}

/// Reads a bounded JPEG header (`<= 64 KiB`) for read-only EXIF summary (no GPS coordinates).
fn read_jpeg_exif_line(path: &Path) -> Option<String> {
    let mut buf = Vec::with_capacity(4096);
    File::open(path)
        .ok()?
        .take(64 * 1024)
        .read_to_end(&mut buf)
        .ok()?;
    clipvaz_core::image_meta::detect_jpeg_exif_summary(&buf)?.format_compact()
}

/// Reads a bounded public X.509 certificate file (`.cer`/`.crt`/`.der`), refusing private keys.
fn read_public_cert_snippet(path: &Path) -> Option<String> {
    let mut buf = Vec::with_capacity(4096);
    File::open(path)
        .ok()?
        .take(clipvaz_core::cert_inspect::MAX_CERT_BYTES as u64)
        .read_to_end(&mut buf)
        .ok()?;
    let now_secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .ok()
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let cert = if let Ok(text) = std::str::from_utf8(&buf)
        && text.contains("-----BEGIN")
    {
        clipvaz_core::cert_inspect::inspect_public_cert_pem(text, now_secs)
    } else {
        clipvaz_core::cert_inspect::inspect_public_cert_der(&buf, now_secs)
    }?;
    Some(clipvaz_core::cert_inspect::format_cert_summary(&cert))
}

/// Reads a bounded `.url` Windows InternetShortcut safely (HTTP/HTTPS only).
fn read_safe_url_shortcut_snippet(path: &Path) -> Option<String> {
    let file = File::open(path).ok()?;
    let mut buf = Vec::with_capacity(512);
    file.take(2048).read_to_end(&mut buf).ok()?;
    let decoded = clipvaz_core::file_list::decode_bounded_text_preview(&buf, buf.len() as u64);
    let text = decoded
        .map(|d| d.text)
        .unwrap_or_else(|| String::from_utf8_lossy(&buf).into_owned());
    for raw_line in text.lines() {
        let line = raw_line.trim();
        if let Some((k, v)) = line.split_once('=')
            && k.trim().eq_ignore_ascii_case("URL")
        {
            let target = v.trim();
            return if clipvaz_core::link_preview::parse_http_url(target).is_some() {
                Some(target.to_owned())
            } else {
                Some("Unsafe shortcut target hidden (only http/https URLs allowed).".to_owned())
            };
        }
    }
    None
}

/// Extracts an embedded thumbnail from `.pdn` (XML Base64) or ZIP-based design/Office files
/// (`.kra`, `.xmind`, `.docx`, `.xlsx`, `.pptx`) without decompressing any deflate stream.
pub fn extract_embedded_document_thumbnail(
    path: &Path,
    max_width: u32,
    max_height: u32,
) -> Option<ThumbnailBgra> {
    let lower = path.to_string_lossy().to_ascii_lowercase();
    let meta = fs::metadata(path).ok()?;
    if !meta.is_file() || meta.len() == 0 || meta.len() > 32 * 1024 * 1024 {
        return None;
    }
    let img_bytes = if lower.ends_with(".pdn") {
        let mut buf = Vec::with_capacity(64 * 1024);
        File::open(path)
            .ok()?
            .take(256 * 1024)
            .read_to_end(&mut buf)
            .ok()?;
        read_pdn_embedded_thumbnail_bytes(&buf)?
    } else if clipvaz_core::zip_inspect::is_zip_container_ext(&lower) {
        let mut buf = Vec::with_capacity(64 * 1024);
        File::open(path)
            .ok()?
            .take(2 * 1024 * 1024)
            .read_to_end(&mut buf)
            .ok()?;
        clipvaz_core::zip_inspect::extract_zip_stored_entry(
            &buf,
            &[
                "preview.png",
                "mergedimage.png",
                "Thumbnails/thumbnail.png",
                "docProps/thumbnail.jpeg",
                "docProps/thumbnail.png",
            ],
        )?
    } else {
        return None;
    };
    decode_encoded_image_thumbnail(&img_bytes, max_width, max_height)
}

/// Parses a Paint.NET (`.pdn`) header XML `<thumb png="..."/>` Base64 thumbnail safely.
fn read_pdn_embedded_thumbnail_bytes(bytes: &[u8]) -> Option<Vec<u8>> {
    if !bytes.starts_with(b"PDN3") {
        return None;
    }
    let text = String::from_utf8_lossy(bytes);
    let marker = "png=\"";
    let start = text.find(marker)? + marker.len();
    let end = text[start..].find('"')? + start;
    let (_, raw_img) = clipvaz_core::dev_tools::decode_base64_image(&text[start..end]).ok()?;
    Some(raw_img)
}

/// Parses pure-Rust DOS/PE header fields (`Arch`, `Subsystem`, `Built`, `Signed`) from <= 4 KiB prefix.
fn parse_pe_header_info(bytes: &[u8]) -> Option<String> {
    if bytes.len() < 0x40 || &bytes[0..2] != b"MZ" {
        return None;
    }
    let pe_off = u32::from_le_bytes([bytes[0x3C], bytes[0x3D], bytes[0x3E], bytes[0x3F]]) as usize;
    let coff = pe_off.checked_add(4)?;
    if coff.checked_add(20)? > bytes.len() || &bytes[pe_off..coff] != b"PE\0\0" {
        return None;
    }
    let machine = u16::from_le_bytes([bytes[coff], bytes[coff + 1]]);
    let arch = match machine {
        0x8664 => "x64",
        0x014C => "x86",
        0xAA64 => "ARM64",
        _ => "Unknown",
    };
    let ts = u32::from_le_bytes([
        bytes[coff + 4],
        bytes[coff + 5],
        bytes[coff + 6],
        bytes[coff + 7],
    ]);
    let opt_size = u16::from_le_bytes([bytes[coff + 16], bytes[coff + 17]]) as usize;
    let opt = coff + 20;
    let opt_end = opt.checked_add(opt_size)?;
    if opt_end > bytes.len() || opt_size < 72 {
        return Some(format!("Arch: {arch}"));
    }
    let magic = u16::from_le_bytes([bytes[opt], bytes[opt + 1]]);
    let subsystem_code = u16::from_le_bytes([bytes[opt + 68], bytes[opt + 69]]);
    let subsystem = match subsystem_code {
        2 => "GUI",
        3 => "Console",
        1 => "Native",
        _ => "Other",
    };
    let (num_rva_off, dd_off) = match magic {
        0x020B => (opt + 108, opt + 112), // PE32+
        0x010B => (opt + 92, opt + 96),   // PE32
        _ => return Some(format!("Arch: {arch} · Subsystem: {subsystem}")),
    };
    let num_rva = if num_rva_off + 4 <= opt_end {
        u32::from_le_bytes([
            bytes[num_rva_off],
            bytes[num_rva_off + 1],
            bytes[num_rva_off + 2],
            bytes[num_rva_off + 3],
        ])
    } else {
        0
    };
    let sec_dir_off = dd_off + 4 * 8; // IMAGE_DIRECTORY_ENTRY_SECURITY = 4
    let signed = if num_rva > 4 && sec_dir_off + 8 <= opt_end {
        let sec_size = u32::from_le_bytes([
            bytes[sec_dir_off + 4],
            bytes[sec_dir_off + 5],
            bytes[sec_dir_off + 6],
            bytes[sec_dir_off + 7],
        ]);
        if sec_size > 0 { "Yes" } else { "No" }
    } else if num_rva_off + 4 <= opt_end && num_rva <= 4 {
        "No"
    } else {
        "Unknown"
    };
    let mut info = format!("Arch: {arch} · Subsystem: {subsystem} · Signed: {signed}");
    if ts > 0 {
        let (y, m, d) =
            clipvaz_core::context_tools::civil_from_days(i64::from(ts).div_euclid(86_400));
        info.push_str(&format!(" · Built: {y:04}-{m:02}-{d:02}"));
    }
    Some(info)
}

/// Reads Windows PE header + version metadata purely without executing the binary.
#[cfg(windows)]
fn read_exe_version_snippet(path: &Path) -> Option<String> {
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;

    #[link(name = "version")]
    unsafe extern "system" {
        fn GetFileVersionInfoSizeW(lptstrfilename: *const u16, lpdwhandle: *mut u32) -> u32;
        fn GetFileVersionInfoW(
            lptstrfilename: *const u16,
            dwhandle: u32,
            dwlen: u32,
            lpdata: *mut u8,
        ) -> i32;
        fn VerQueryValueW(
            pblock: *const u8,
            lpsubblock: *const u16,
            lplpbuffer: *mut *const std::ffi::c_void,
            pulen: *mut u32,
        ) -> i32;
    }

    let mut lines = Vec::new();
    if let Ok(mut f) = File::open(path) {
        let mut hdr = vec![0u8; 4096];
        if let Ok(n) = f.read(&mut hdr)
            && let Some(pe_line) = parse_pe_header_info(&hdr[..n])
        {
            lines.push(pe_line);
        }
    }

    let wide_path: Vec<u16> = OsStr::new(path)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let mut handle: u32 = 0;
    let size = unsafe { GetFileVersionInfoSizeW(wide_path.as_ptr(), &mut handle) };
    if size > 0 && size <= 4 * 1024 * 1024 {
        let mut buf = vec![0u8; size as usize];
        let ok = unsafe { GetFileVersionInfoW(wide_path.as_ptr(), handle, size, buf.as_mut_ptr()) };
        if ok != 0 {
            let trans_q: Vec<u16> = "\\VarFileInfo\\Translation\0".encode_utf16().collect();
            let mut trans_ptr: *const std::ffi::c_void = std::ptr::null();
            let mut trans_len: u32 = 0;
            let (lang, codepage) = if unsafe {
                VerQueryValueW(
                    buf.as_ptr(),
                    trans_q.as_ptr(),
                    &mut trans_ptr,
                    &mut trans_len,
                )
            } != 0
                && !trans_ptr.is_null()
                && trans_len >= 4
            {
                let pair = unsafe { std::slice::from_raw_parts(trans_ptr as *const u16, 2) };
                (pair[0], pair[1])
            } else {
                (0x0409u16, 0x04B0u16)
            };

            for &(label, key) in &[
                ("Product", "ProductName"),
                ("Version", "FileVersion"),
                ("Company", "CompanyName"),
                ("Description", "FileDescription"),
                ("Copyright", "LegalCopyright"),
            ] {
                let sub = format!("\\StringFileInfo\\{lang:04x}{codepage:04x}\\{key}\0");
                let sub_w: Vec<u16> = sub.encode_utf16().collect();
                let mut val_ptr: *const std::ffi::c_void = std::ptr::null();
                let mut val_len: u32 = 0;
                if unsafe {
                    VerQueryValueW(buf.as_ptr(), sub_w.as_ptr(), &mut val_ptr, &mut val_len)
                } != 0
                    && !val_ptr.is_null()
                    && val_len > 1
                {
                    let slice = unsafe {
                        std::slice::from_raw_parts(val_ptr as *const u16, val_len as usize)
                    };
                    let trimmed_end = slice.iter().position(|&c| c == 0).unwrap_or(slice.len());
                    let val = String::from_utf16_lossy(&slice[..trimmed_end])
                        .trim()
                        .to_owned();
                    if !val.is_empty() {
                        lines.push(format!("{label}: {val}"));
                    }
                }
            }
        }
    }
    if lines.is_empty() {
        None
    } else {
        Some(lines.join("\n"))
    }
}

#[cfg(not(windows))]
fn read_exe_version_snippet(_path: &Path) -> Option<String> {
    None
}

/// Materializes a non-sensitive clip payload into a bounded temp file for `Paste as File` (`FR-19`).
/// Automatically prunes old temp files beyond 32 entries so `%TEMP%` stays bounded.
pub fn materialize_clip_as_file(
    clip_id: u64,
    payload: &crate::storage::ClipPayload,
) -> Option<String> {
    use crate::storage::ClipPayload;
    use clipvaz_core::image_dib::build_bmp_file_from_dib;
    use clipvaz_core::rich_table::{detect_tsv_table, is_valid_svg};
    use clipvaz_core::smart_content::{SmartKind, detect_smart_kind};

    let (ext, owned_bytes): (&str, Vec<u8>) = match payload {
        ClipPayload::Text {
            is_sensitive: true, ..
        }
        | ClipPayload::RichText {
            is_sensitive: true, ..
        }
        | ClipPayload::Image {
            is_sensitive: true, ..
        }
        | ClipPayload::FileList { .. } => return None,
        ClipPayload::Text { body, .. } => {
            let ext = if detect_smart_kind(body) == Some(SmartKind::Json) {
                "json"
            } else if detect_tsv_table(body).is_some() {
                "tsv"
            } else if is_valid_svg(body) {
                "svg"
            } else {
                "txt"
            };
            (ext, body.as_bytes().to_vec())
        }
        ClipPayload::RichText {
            text, html, svg, ..
        } => {
            if let Some(svg_bytes) = svg {
                ("svg", svg_bytes.clone())
            } else if let Some(html_str) = html {
                let frag = clipvaz_core::rich_table::extract_cf_html_fragment(html_str);
                ("html", frag.as_bytes().to_vec())
            } else {
                ("txt", text.as_bytes().to_vec())
            }
        }
        ClipPayload::Image {
            bytes,
            mime,
            png_companion,
            ..
        } => {
            if mime == "image/webp" {
                ("webp", bytes.clone())
            } else if mime == "image/png" {
                ("png", bytes.clone())
            } else if let Some(png) = png_companion {
                ("png", png.clone())
            } else {
                let bmp = build_bmp_file_from_dib(bytes).ok()?;
                ("bmp", bmp)
            }
        }
    };

    if owned_bytes.is_empty() || owned_bytes.len() > MAX_DIB_BYTES {
        return None;
    }

    let dir = std::env::temp_dir().join("Clipvaz").join("paste-files");
    fs::create_dir_all(&dir).ok()?;
    prune_paste_files(&dir, 32);

    let ts = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis();
    let path = dir.join(format!("clip-{clip_id}-{ts}.{ext}"));
    fs::write(&path, &owned_bytes).ok()?;
    Some(path.to_string_lossy().into_owned())
}

fn tmp_drop_dir() -> std::path::PathBuf {
    if let Some(local) = std::env::var_os("LOCALAPPDATA") {
        std::path::PathBuf::from(local)
            .join("Clipvaz")
            .join("tmp_drop")
    } else {
        std::env::temp_dir().join("Clipvaz").join("tmp_drop")
    }
}

/// Deletes `target` ONLY if it is a regular non-symlink file whose canonical path sits
/// strictly inside `root`'s canonical directory (prevents symlink/junction escape).
fn safe_remove_file_within(root: &Path, target: &Path) -> bool {
    let Ok(meta) = fs::symlink_metadata(target) else {
        return false;
    };
    if meta.file_type().is_symlink() || !meta.is_file() {
        return false;
    }
    let (Ok(root_canon), Ok(target_canon)) = (fs::canonicalize(root), fs::canonicalize(target))
    else {
        return false;
    };
    if !target_canon.starts_with(&root_canon) || target_canon == root_canon {
        return false;
    }
    fs::remove_file(&target_canon).is_ok()
}

/// Runs a subprocess with a strict wall-clock timeout and stdout capture, killing the child
/// process immediately if it exceeds `timeout` (prevents infinite hangs & zombie processes).
fn run_command_stdout_with_timeout(
    cmd: &mut std::process::Command,
    timeout: std::time::Duration,
) -> Option<Vec<u8>> {
    crate::subprocess::run_bounded(cmd, timeout, None, 512 * 1024).ok()
}

/// Removes expired OLE drag-out staged exports older than `max_age_secs` (`P2-05`, `NEG-14`).
/// Stores inside `%LOCALAPPDATA%\Clipvaz\tmp_drop` (user-SID DACL protected) and sweeps cleanly on shutdown (`max_age_secs = 0`).
pub fn prune_expired_drag_exports(max_age_secs: u64) -> usize {
    prune_expired_in_dir(&tmp_drop_dir(), max_age_secs)
}

fn prune_expired_in_dir(dir: &Path, max_age_secs: u64) -> usize {
    let Ok(entries) = fs::read_dir(dir) else {
        return 0;
    };
    let now = std::time::SystemTime::now();
    let mut removed = 0usize;
    for entry in entries.flatten() {
        let p = entry.path();
        let Ok(meta) = fs::symlink_metadata(&p) else {
            continue;
        };
        if meta.file_type().is_symlink() || !meta.is_file() {
            continue;
        }
        let expired = max_age_secs == 0
            || meta
                .modified()
                .ok()
                .and_then(|t| now.duration_since(t).ok())
                .is_some_and(|age| age.as_secs() >= max_age_secs);
        if expired && safe_remove_file_within(dir, &p) {
            removed += 1;
        }
    }
    removed
}

/// Stages an eligible non-sensitive clip for copy-only OLE drag-out (`P2-05` / `FR-12`).
/// Never exposes history DB or internal `media/` paths; cleans expired (>15m) exports first.
pub fn stage_drag_export(
    clip_id: u64,
    payload: &crate::storage::ClipPayload,
) -> Option<(Option<String>, Option<String>)> {
    use crate::storage::ClipPayload;
    let _ = prune_expired_drag_exports(15 * 60);

    match payload {
        ClipPayload::Text {
            is_sensitive: true, ..
        }
        | ClipPayload::RichText {
            is_sensitive: true, ..
        }
        | ClipPayload::Image {
            is_sensitive: true, ..
        }
        | ClipPayload::FileList {
            is_sensitive: true, ..
        } => None,
        ClipPayload::Text { body, .. } => {
            if body.is_empty() {
                None
            } else {
                Some((Some(body.clone()), None))
            }
        }
        ClipPayload::RichText { text, .. } => {
            if text.is_empty() {
                None
            } else {
                Some((Some(text.clone()), None))
            }
        }
        ClipPayload::FileList { paths, .. } => {
            let first = paths.first()?.clone();
            if Path::new(&first).exists() {
                Some((Some(paths.join("\r\n")), Some(first)))
            } else {
                Some((Some(paths.join("\r\n")), None))
            }
        }
        ClipPayload::Image {
            bytes,
            mime,
            png_companion,
            ..
        } => {
            // Export as PNG (universal drop target compatibility in browsers, Figma, Discord, Explorer).
            let (ext, out_bytes) = if mime == "image/png" {
                ("png", bytes.clone())
            } else if mime == "image/webp" {
                let (png, _) = decode_webp_to_png_and_dib(bytes)?;
                ("png", png)
            } else if let Some(png) = png_companion {
                ("png", png.clone())
            } else {
                let bmp = clipvaz_core::image_dib::build_bmp_file_from_dib(bytes).ok()?;
                ("bmp", bmp)
            };
            if out_bytes.is_empty() || out_bytes.len() > MAX_DIB_BYTES {
                return None;
            }
            let dir = tmp_drop_dir();
            fs::create_dir_all(&dir).ok()?;
            let ts = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_millis();
            let path = dir.join(format!("clipvaz-drag-{clip_id}-{ts}.{ext}"));
            fs::write(&path, &out_bytes).ok()?;
            Some((None, Some(path.to_string_lossy().into_owned())))
        }
    }
}

fn prune_paste_files(dir: &Path, max_keep: usize) {
    let Ok(rd) = fs::read_dir(dir) else {
        return;
    };
    let mut entries: Vec<(std::time::SystemTime, std::path::PathBuf)> = rd
        .flatten()
        .filter_map(|e| {
            let p = e.path();
            let modified = e.metadata().ok()?.modified().ok()?;
            Some((modified, p))
        })
        .collect();
    if entries.len() < max_keep {
        return;
    }
    entries.sort_by_key(|(m, _)| *m);
    let drop_count = entries.len().saturating_sub(max_keep.saturating_sub(1));
    for (_, p) in entries.into_iter().take(drop_count) {
        let _ = safe_remove_file_within(dir, &p);
    }
}

/// Detects and decodes the first QR code in an eligible image or image-file clip (`FR-19`).
pub fn detect_qr_from_payload(payload: &crate::storage::ClipPayload) -> Option<String> {
    let encoded = load_encoded_image_bytes(payload)?;
    let img = decode_encoded_image_bounded(&encoded, 1024, 1024)?;
    let w = img.width as usize;
    let h = img.height as usize;
    let mut prepared = rqrr::PreparedImage::prepare_from_greyscale(w, h, |x, y| {
        let off = (y * w + x) * 4;
        let b = u32::from(img.bgra_premul[off]);
        let g = u32::from(img.bgra_premul[off + 1]);
        let r = u32::from(img.bgra_premul[off + 2]);
        ((r * 77 + g * 150 + b * 29) >> 8) as u8
    });
    for grid in prepared.detect_grids() {
        if let Ok((_meta, content)) = grid.decode() {
            let trimmed = content.trim();
            if !trimmed.is_empty() && trimmed.len() <= MAX_EXTRACTED_TEXT_BYTES {
                return Some(trimmed.to_owned());
            }
        }
    }
    None
}

/// Resizes an image or image-file clip by `scale_percent` (`10..=100`) and saves it as PNG
/// using Windows native GDI+ encoder (`FR-19`, zero extra crates).
pub fn resize_image_payload_to_png_file(
    clip_id: u64,
    payload: &crate::storage::ClipPayload,
    scale_percent: u32,
) -> Option<String> {
    use std::os::windows::ffi::OsStrExt;

    let (_, encoded) = load_gdiplus_encoded_bytes(payload)?;
    if !ensure_gdiplus() {
        return None;
    }
    let pct = scale_percent.clamp(10, 100);
    let stream = unsafe { SHCreateMemStream(encoded.as_ptr(), encoded.len() as u32) };
    if stream.is_null() {
        return None;
    }
    let mut src_img: *mut GpImage = null_mut();
    if unsafe { GdipLoadImageFromStream(stream, &mut src_img) } != GpOk || src_img.is_null() {
        unsafe { release_istream(stream) };
        return None;
    }
    let mut orig_w: u32 = 0;
    let mut orig_h: u32 = 0;
    let dim_ok = unsafe {
        GdipGetImageWidth(src_img, &mut orig_w) == GpOk
            && GdipGetImageHeight(src_img, &mut orig_h) == GpOk
    };
    if !dim_ok
        || orig_w == 0
        || orig_h == 0
        || orig_w > MAX_IMAGE_DIM
        || orig_h > MAX_IMAGE_DIM
        || u64::from(orig_w).saturating_mul(u64::from(orig_h)) > MAX_IMAGE_PIXELS
    {
        unsafe {
            GdipDisposeImage(src_img);
            release_istream(stream);
        }
        return None;
    }

    let dst_w = ((u64::from(orig_w) * u64::from(pct)) / 100).max(1) as u32;
    let dst_h = ((u64::from(orig_h) * u64::from(pct)) / 100).max(1) as u32;
    let mut buf = vec![0u8; (dst_w as usize) * (dst_h as usize) * 4];
    let mut dst_bmp: *mut GpBitmap = null_mut();
    let mut graphics: *mut GpGraphics = null_mut();

    let dir = std::env::temp_dir().join("Clipvaz").join("paste-files");
    if fs::create_dir_all(&dir).is_err() {
        unsafe {
            GdipDisposeImage(src_img);
            release_istream(stream);
        }
        return None;
    }
    prune_paste_files(&dir, 32);
    let ts = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis();
    let out_path = dir.join(format!("clip-{clip_id}-{pct}pct-{ts}.png"));
    let wide_path: Vec<u16> = out_path
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();

    let saved = unsafe {
        GdipCreateBitmapFromScan0(
            dst_w as i32,
            dst_h as i32,
            (dst_w as i32) * 4,
            PIXEL_FORMAT_32BPP_PARGB,
            buf.as_mut_ptr(),
            &mut dst_bmp,
        ) == GpOk
            && !dst_bmp.is_null()
            && GdipGetImageGraphicsContext(dst_bmp.cast(), &mut graphics) == GpOk
            && !graphics.is_null()
            && {
                let _ = GdipSetInterpolationMode(graphics, InterpolationModeHighQualityBicubic);
                GdipDrawImageRectI(graphics, src_img, 0, 0, dst_w as i32, dst_h as i32) == GpOk
            }
            && GdipSaveImageToFile(
                dst_bmp.cast(),
                wide_path.as_ptr(),
                &CLSID_PNG_ENCODER,
                null_mut(),
            ) == GpOk
    };

    unsafe {
        if !graphics.is_null() {
            GdipDeleteGraphics(graphics);
        }
        if !dst_bmp.is_null() {
            GdipDisposeImage(dst_bmp.cast());
        }
        GdipDisposeImage(src_img);
        release_istream(stream);
    }

    if saved {
        Some(out_path.to_string_lossy().into_owned())
    } else {
        let _ = fs::remove_file(&out_path);
        None
    }
}

/// Resizes an image clip to fit within `max_dim` (lock-aspect, anti-upscale) and encodes as
/// lossless WebP (`"webp"`) or PNG (`"png"`), returning `(path, orig_bytes, out_bytes, dst_w, dst_h)`.
pub fn resize_image_payload_max_dim(
    clip_id: u64,
    payload: &crate::storage::ClipPayload,
    max_dim: u32,
    format: &str,
) -> Option<(String, u64, u64, u32, u32)> {
    use std::os::windows::ffi::OsStrExt;

    let (orig_bytes, encoded) = load_gdiplus_encoded_bytes(payload)?;
    if !ensure_gdiplus() {
        return None;
    }
    let stream = unsafe { SHCreateMemStream(encoded.as_ptr(), encoded.len() as u32) };
    if stream.is_null() {
        return None;
    }
    let mut src_img: *mut GpImage = null_mut();
    if unsafe { GdipLoadImageFromStream(stream, &mut src_img) } != GpOk || src_img.is_null() {
        unsafe { release_istream(stream) };
        return None;
    }
    let mut orig_w: u32 = 0;
    let mut orig_h: u32 = 0;
    let dim_ok = unsafe {
        GdipGetImageWidth(src_img, &mut orig_w) == GpOk
            && GdipGetImageHeight(src_img, &mut orig_h) == GpOk
    };
    if !dim_ok
        || orig_w == 0
        || orig_h == 0
        || orig_w > MAX_IMAGE_DIM
        || orig_h > MAX_IMAGE_DIM
        || u64::from(orig_w).saturating_mul(u64::from(orig_h)) > MAX_IMAGE_PIXELS
    {
        unsafe {
            GdipDisposeImage(src_img);
            release_istream(stream);
        }
        return None;
    }

    let (dst_w, dst_h) = clipvaz_core::image_dib::compute_max_dim_size(orig_w, orig_h, max_dim);
    let mut bgra = vec![0u8; (dst_w as usize) * (dst_h as usize) * 4];
    let mut dst_bmp: *mut GpBitmap = null_mut();
    let mut graphics: *mut GpGraphics = null_mut();

    let dir = std::env::temp_dir().join("Clipvaz").join("paste-files");
    if fs::create_dir_all(&dir).is_err() {
        unsafe {
            GdipDisposeImage(src_img);
            release_istream(stream);
        }
        return None;
    }
    prune_paste_files(&dir, 32);
    let ts = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis();
    let norm_fmt = clipvaz_core::image_dib::normalize_image_format(format);
    let out_path = dir.join(format!("clip-{clip_id}-{dst_w}x{dst_h}-{ts}.{norm_fmt}"));

    let rendered = unsafe {
        GdipCreateBitmapFromScan0(
            dst_w as i32,
            dst_h as i32,
            (dst_w as i32) * 4,
            PIXEL_FORMAT_32BPP_PARGB,
            bgra.as_mut_ptr(),
            &mut dst_bmp,
        ) == GpOk
            && !dst_bmp.is_null()
            && GdipGetImageGraphicsContext(dst_bmp.cast(), &mut graphics) == GpOk
            && !graphics.is_null()
            && {
                let _ = GdipSetInterpolationMode(graphics, InterpolationModeHighQualityBicubic);
                GdipDrawImageRectI(graphics, src_img, 0, 0, dst_w as i32, dst_h as i32) == GpOk
            }
    };

    let saved = if rendered {
        if norm_fmt == "webp" {
            let mut rgba = Vec::with_capacity(bgra.len());
            for px in bgra.as_chunks::<4>().0 {
                let a = px[3];
                let (r, g, b) = if a == 0 || a == 255 {
                    (px[2], px[1], px[0])
                } else {
                    let af = u32::from(a);
                    (
                        ((u32::from(px[2]) * 255 + af / 2) / af).min(255) as u8,
                        ((u32::from(px[1]) * 255 + af / 2) / af).min(255) as u8,
                        ((u32::from(px[0]) * 255 + af / 2) / af).min(255) as u8,
                    )
                };
                rgba.extend_from_slice(&[r, g, b, a]);
            }
            encode_rgba_to_webp_lossless(dst_w, dst_h, &rgba)
                .is_some_and(|bytes| fs::write(&out_path, bytes).is_ok())
        } else {
            let wide_path: Vec<u16> = out_path
                .as_os_str()
                .encode_wide()
                .chain(std::iter::once(0))
                .collect();
            unsafe {
                GdipSaveImageToFile(
                    dst_bmp.cast(),
                    wide_path.as_ptr(),
                    &CLSID_PNG_ENCODER,
                    null_mut(),
                ) == GpOk
            }
        }
    } else {
        false
    };

    unsafe {
        if !graphics.is_null() {
            GdipDeleteGraphics(graphics);
        }
        if !dst_bmp.is_null() {
            GdipDisposeImage(dst_bmp.cast());
        }
        GdipDisposeImage(src_img);
        release_istream(stream);
    }

    if saved {
        let out_bytes = fs::metadata(&out_path).map(|m| m.len()).unwrap_or(0);
        Some((
            out_path.to_string_lossy().into_owned(),
            orig_bytes,
            out_bytes,
            dst_w,
            dst_h,
        ))
    } else {
        let _ = fs::remove_file(&out_path);
        None
    }
}

/// Saves a preprocessed BGRA image (`preprocess_bgra_for_ocr`) to a temporary PNG file for OCR.
/// Returns `(png_path, orig_w, orig_h)`.
fn prepare_preprocessed_ocr_png(
    clip_id: u64,
    payload: &crate::storage::ClipPayload,
) -> Option<(String, u32, u32)> {
    use std::os::windows::ffi::OsStrExt;

    let (_, encoded) = load_gdiplus_encoded_bytes(payload)?;
    if !ensure_gdiplus() {
        return None;
    }
    let stream = unsafe { SHCreateMemStream(encoded.as_ptr(), encoded.len() as u32) };
    if stream.is_null() {
        return None;
    }
    let mut src_img: *mut GpImage = null_mut();
    if unsafe { GdipLoadImageFromStream(stream, &mut src_img) } != GpOk || src_img.is_null() {
        unsafe { release_istream(stream) };
        return None;
    }
    let mut orig_w: u32 = 0;
    let mut orig_h: u32 = 0;
    let dim_ok = unsafe {
        GdipGetImageWidth(src_img, &mut orig_w) == GpOk
            && GdipGetImageHeight(src_img, &mut orig_h) == GpOk
    };
    if !dim_ok
        || orig_w == 0
        || orig_h == 0
        || orig_w > MAX_IMAGE_DIM
        || orig_h > MAX_IMAGE_DIM
        || u64::from(orig_w).saturating_mul(u64::from(orig_h)) > MAX_IMAGE_PIXELS
    {
        unsafe {
            GdipDisposeImage(src_img);
            release_istream(stream);
        }
        return None;
    }

    let mut raw_buf = vec![0u8; (orig_w as usize) * (orig_h as usize) * 4];
    let mut raw_bmp: *mut GpBitmap = null_mut();
    let mut graphics: *mut GpGraphics = null_mut();
    let decoded_ok = unsafe {
        GdipCreateBitmapFromScan0(
            orig_w as i32,
            orig_h as i32,
            (orig_w as i32) * 4,
            PIXEL_FORMAT_32BPP_PARGB,
            raw_buf.as_mut_ptr(),
            &mut raw_bmp,
        ) == GpOk
            && !raw_bmp.is_null()
            && GdipGetImageGraphicsContext(raw_bmp.cast(), &mut graphics) == GpOk
            && !graphics.is_null()
            && GdipDrawImageRectI(graphics, src_img, 0, 0, orig_w as i32, orig_h as i32) == GpOk
    };
    unsafe {
        if !graphics.is_null() {
            GdipDeleteGraphics(graphics);
        }
        if !raw_bmp.is_null() {
            GdipDisposeImage(raw_bmp.cast());
        }
        GdipDisposeImage(src_img);
        release_istream(stream);
    }
    if !decoded_ok {
        return None;
    }

    let (mut proc_buf, proc_w, proc_h) =
        clipvaz_core::ocr_layout::preprocess_bgra_for_ocr(&raw_buf, orig_w, orig_h);
    let dir = std::env::temp_dir().join("Clipvaz").join("paste-files");
    if fs::create_dir_all(&dir).is_err() {
        return None;
    }
    prune_paste_files(&dir, 32);
    let ts = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis();
    let out_path = dir.join(format!("ocr-{clip_id}-{ts}.png"));
    let wide_path: Vec<u16> = out_path
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();

    let mut out_bmp: *mut GpBitmap = null_mut();
    let saved = unsafe {
        GdipCreateBitmapFromScan0(
            proc_w as i32,
            proc_h as i32,
            (proc_w as i32) * 4,
            PIXEL_FORMAT_32BPP_PARGB,
            proc_buf.as_mut_ptr(),
            &mut out_bmp,
        ) == GpOk
            && !out_bmp.is_null()
            && GdipSaveImageToFile(
                out_bmp.cast(),
                wide_path.as_ptr(),
                &CLSID_PNG_ENCODER,
                null_mut(),
            ) == GpOk
    };
    unsafe {
        if !out_bmp.is_null() {
            GdipDisposeImage(out_bmp.cast());
        }
    }
    if saved {
        Some((out_path.to_string_lossy().into_owned(), orig_w, orig_h))
    } else {
        let _ = fs::remove_file(&out_path);
        None
    }
}

/// Runs 2-Tier structured OCR (`Fast` built-in Windows OCR + optional `Accurate` PaddleOCR add-on)
/// with automatic `Fast → Accurate` fallback when `auto_fallback` is enabled and `Accurate` is installed.
pub fn extract_structured_ocr_from_payload(
    clip_id: u64,
    payload: &crate::storage::ClipPayload,
    engine_override: Option<&str>,
    default_engine: &str,
    auto_fallback: bool,
) -> Option<clipvaz_protocol::OcrDocumentDto> {
    let (png_path, orig_w, orig_h) = prepare_preprocessed_ocr_png(clip_id, payload)?;
    let requested = clipvaz_core::ocr_layout::OcrEngineMode::from_str_lossy(
        engine_override.unwrap_or(default_engine),
    );
    let accurate_ready = crate::ocr_addon::is_accurate_ocr_installed();

    if requested == clipvaz_core::ocr_layout::OcrEngineMode::Accurate
        && accurate_ready
        && let Some(doc) = crate::ocr_addon::run_accurate_ocr_via_ml_worker(
            std::path::Path::new(&png_path),
            orig_w,
            orig_h,
            false,
        )
    {
        let _ = fs::remove_file(&png_path);
        return Some(doc);
    }

    let output_bytes = run_winrt_ocr_on_path(std::path::Path::new(&png_path));

    let fast_doc = output_bytes.and_then(|stdout| {
        parse_ocr_document_json(
            &stdout,
            orig_w,
            orig_h,
            "fast",
            false,
            MAX_EXTRACTED_TEXT_BYTES,
        )
    });

    let should_fallback = accurate_ready
        && (auto_fallback || requested == clipvaz_core::ocr_layout::OcrEngineMode::Auto)
        && fast_doc.as_ref().is_none_or(|d| d.lines.is_empty());
    let final_doc = if should_fallback {
        crate::ocr_addon::run_accurate_ocr_via_ml_worker(
            std::path::Path::new(&png_path),
            orig_w,
            orig_h,
            true,
        )
        .or(fast_doc)
    } else {
        fast_doc
    };
    let _ = fs::remove_file(&png_path);
    final_doc
}

/// Runs bounded Windows 11 native `Windows.Media.Ocr.OcrEngine` on an image file path.
fn run_winrt_ocr_on_path(path: &Path) -> Option<Vec<u8>> {
    use std::process::Command;

    let script = r#"
$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName System.Runtime.WindowsRuntime
$asTaskGeneric = ([System.WindowsRuntimeSystemExtensions].GetMethods() | Where-Object { $_.Name -eq 'AsTask' -and $_.GetParameters().Count -eq 1 -and $_.GetParameters()[0].ParameterType.Name -eq 'IAsyncOperation`1' })[0]
function Await($op, $t) {
    $m = $asTaskGeneric.MakeGenericMethod($t)
    $task = $m.Invoke($null, @($op))
    $task.Wait(15000) | Out-Null
    return $task.Result
}
[Windows.Storage.StorageFile, Windows.Storage, ContentType=WindowsRuntime] | Out-Null
[Windows.Graphics.Imaging.BitmapDecoder, Windows.Graphics.Imaging, ContentType=WindowsRuntime] | Out-Null
[Windows.Media.Ocr.OcrEngine, Windows.Media.Ocr, ContentType=WindowsRuntime] | Out-Null
$file = Await ([Windows.Storage.StorageFile]::GetFileFromPathAsync($env:CLIPVAZ_OCR_PATH)) ([Windows.Storage.StorageFile])
$stream = Await ($file.OpenAsync([Windows.Storage.FileAccessMode]::Read)) ([Windows.Storage.Streams.IRandomAccessStream])
$decoder = Await ([Windows.Graphics.Imaging.BitmapDecoder]::CreateAsync($stream)) ([Windows.Graphics.Imaging.BitmapDecoder])
$bitmap = Await ($decoder.GetSoftwareBitmapAsync()) ([Windows.Graphics.Imaging.SoftwareBitmap])
$engine = [Windows.Media.Ocr.OcrEngine]::TryCreateFromUserProfileLanguages()
$res = Await ($engine.RecognizeAsync($bitmap)) ([Windows.Media.Ocr.OcrResult])
$linesOut = New-Object System.Collections.ArrayList
foreach ($line in $res.Lines) {
    $wordsOut = New-Object System.Collections.ArrayList
    foreach ($w in $line.Words) {
        $r = $w.BoundingRect
        [void]$wordsOut.Add(@{
            t = $w.Text
            x = [math]::Round($r.X, 1)
            y = [math]::Round($r.Y, 1)
            w = [math]::Round($r.Width, 1)
            h = [math]::Round($r.Height, 1)
        })
    }
    if ($wordsOut.Count -gt 0) {
        [void]$linesOut.Add($wordsOut)
    }
}
$obj = @{
    iw = $bitmap.PixelWidth
    ih = $bitmap.PixelHeight
    lines = $linesOut
}
[Console]::OutputEncoding = [System.Text.Encoding]::UTF8
[Console]::Write(($obj | ConvertTo-Json -Depth 5 -Compress))
"#;
    let ps_exe = crate::os_artifacts::system_powershell_exe()?;
    let mut cmd = Command::new(ps_exe);
    cmd.args(["-NoProfile", "-NonInteractive", "-Command", script])
        .env("CLIPVAZ_OCR_PATH", path);
    run_command_stdout_with_timeout(&mut cmd, std::time::Duration::from_secs(20))
}

struct TempOcrFileGuard(std::path::PathBuf);

impl Drop for TempOcrFileGuard {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

/// Runs bounded daemon-owned WinRT OCR on ephemeral PNG/BMP bytes (`<= 700 KiB`)
/// with RAII temp-file cleanup so UI snip-OCR never spawns `powershell.exe` or leaks temp files.
pub fn run_ocr_on_bytes(bytes: &[u8]) -> Result<String, clipvaz_protocol::WireErrorCode> {
    use std::sync::atomic::{AtomicU64, Ordering};
    static SEQ: AtomicU64 = AtomicU64::new(1);

    const MAX_BYTES: usize = 700 * 1024;
    if bytes.is_empty() {
        return Err(clipvaz_protocol::WireErrorCode::InvalidInput);
    }
    if bytes.len() > MAX_BYTES {
        return Err(clipvaz_protocol::WireErrorCode::LimitExceeded);
    }
    let ext = if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        "png"
    } else if bytes.starts_with(b"BM") {
        "bmp"
    } else {
        return Err(clipvaz_protocol::WireErrorCode::InvalidInput);
    };

    let dir = std::env::temp_dir().join("Clipvaz").join("paste-files");
    fs::create_dir_all(&dir).map_err(|_| clipvaz_protocol::WireErrorCode::Unavailable)?;
    let seq = SEQ.fetch_add(1, Ordering::Relaxed);
    let ts = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis();
    let path = dir.join(format!("snip-ocr-{}-{ts}-{seq}.{ext}", std::process::id()));
    let _guard = TempOcrFileGuard(path.clone());
    fs::write(&path, bytes).map_err(|_| clipvaz_protocol::WireErrorCode::Unavailable)?;

    let Some(stdout) = run_winrt_ocr_on_path(&path) else {
        return Ok(String::new());
    };
    let Some(dto) = parse_ocr_document_json(&stdout, 1, 1, "fast", false, MAX_EXTRACTED_TEXT_BYTES)
    else {
        return Ok(String::new());
    };
    Ok(ocr_dto_to_text(&dto).trim().to_owned())
}

/// Parses normalized OCR worker JSON (`{iw, ih, lines: [[{t,x,y,w,h}]]}`) into an
/// `OcrDocumentDto`, clamping all bounding boxes to `0..=10000` basis points and
/// capping accumulated extracted text to `max_text_bytes`.
pub(crate) fn parse_ocr_document_json(
    bytes: &[u8],
    orig_w: u32,
    orig_h: u32,
    engine: &str,
    fallback_used: bool,
    max_text_bytes: usize,
) -> Option<clipvaz_protocol::OcrDocumentDto> {
    let raw_json = String::from_utf8_lossy(bytes);
    let parsed: serde_json::Value = serde_json::from_str(raw_json.trim()).ok()?;
    let iw = parsed
        .get("iw")
        .and_then(|v| v.as_f64())
        .unwrap_or(f64::from(orig_w))
        .max(1.0);
    let ih = parsed
        .get("ih")
        .and_then(|v| v.as_f64())
        .unwrap_or(f64::from(orig_h))
        .max(1.0);
    let to_bp =
        |val: f64, denom: f64| -> u16 { ((val / denom).clamp(0.0, 1.0) * 10000.0).round() as u16 };

    let mut lines = Vec::new();
    let mut total_bytes = 0usize;
    if let Some(arr) = parsed.get("lines").and_then(|v| v.as_array()) {
        for line_val in arr {
            let Some(w_arr) = line_val.as_array() else {
                continue;
            };
            let mut words = Vec::new();
            let mut min_x = u16::MAX;
            let mut min_y = u16::MAX;
            let mut max_r = 0u16;
            let mut max_b = 0u16;
            for wv in w_arr {
                let text = wv.get("t").and_then(|v| v.as_str()).unwrap_or("").trim();
                if text.is_empty() {
                    continue;
                }
                total_bytes = total_bytes.saturating_add(text.len() + 1);
                if total_bytes > max_text_bytes {
                    break;
                }
                let x_bp = to_bp(wv.get("x").and_then(|v| v.as_f64()).unwrap_or(0.0), iw);
                let y_bp = to_bp(wv.get("y").and_then(|v| v.as_f64()).unwrap_or(0.0), ih);
                let w_bp = to_bp(wv.get("w").and_then(|v| v.as_f64()).unwrap_or(0.0), iw)
                    .min(10000u16.saturating_sub(x_bp));
                let h_bp = to_bp(wv.get("h").and_then(|v| v.as_f64()).unwrap_or(0.0), ih)
                    .min(10000u16.saturating_sub(y_bp));
                min_x = min_x.min(x_bp);
                min_y = min_y.min(y_bp);
                max_r = max_r.max(x_bp.saturating_add(w_bp).min(10000));
                max_b = max_b.max(y_bp.saturating_add(h_bp).min(10000));
                words.push(clipvaz_protocol::OcrWordDto {
                    text: text.to_owned(),
                    x_bp,
                    y_bp,
                    w_bp,
                    h_bp,
                });
            }
            if !words.is_empty() {
                lines.push(clipvaz_protocol::OcrLineDto {
                    words,
                    x_bp: min_x,
                    y_bp: min_y,
                    w_bp: max_r.saturating_sub(min_x),
                    h_bp: max_b.saturating_sub(min_y),
                });
            }
            if total_bytes > max_text_bytes {
                break;
            }
        }
    }
    Some(clipvaz_protocol::OcrDocumentDto {
        lines,
        engine_used: engine.to_owned(),
        fallback_used,
        image_width: orig_w,
        image_height: orig_h,
    })
}

fn ocr_dto_to_text(dto: &clipvaz_protocol::OcrDocumentDto) -> String {
    let lines: Vec<clipvaz_core::ocr_layout::OcrLine> = dto
        .lines
        .iter()
        .filter_map(|l| {
            let words = l
                .words
                .iter()
                .map(|w| clipvaz_core::ocr_layout::OcrWord {
                    text: w.text.clone(),
                    rect: clipvaz_core::ocr_layout::NormRect {
                        x: f32::from(w.x_bp) / 10000.0,
                        y: f32::from(w.y_bp) / 10000.0,
                        w: f32::from(w.w_bp) / 10000.0,
                        h: f32::from(w.h_bp) / 10000.0,
                    },
                })
                .collect();
            clipvaz_core::ocr_layout::OcrLine::from_words(words)
        })
        .collect();
    let doc = clipvaz_core::ocr_layout::OcrDocument {
        lines,
        engine_used: clipvaz_core::ocr_layout::OcrEngineMode::Fast,
        fallback_used: dto.fallback_used,
        image_width: dto.image_width,
        image_height: dto.image_height,
    };
    clipvaz_core::ocr_layout::extract_all_text(&doc)
}

/// Runs Windows 11 native `Windows.Media.Ocr.OcrEngine` on demand (`FR-19`, 0 MB idle RAM)
/// with dark-mode & upscale preprocessing, returning line-preserved text.
pub fn extract_text_ocr_from_payload(
    clip_id: u64,
    payload: &crate::storage::ClipPayload,
) -> Option<String> {
    let dto = extract_structured_ocr_from_payload(clip_id, payload, None, "auto", true)?;
    if dto.lines.is_empty() {
        return None;
    }
    let text = ocr_dto_to_text(&dto);
    if text.trim().is_empty() {
        None
    } else {
        Some(text)
    }
}

/// Loads encoded image bytes guaranteed to be readable by Windows GDI+ (`GdipLoadImageFromStream`).
/// WebP payloads (`image/webp` clips or `.webp` files) are decoded to PNG bytes via pure-Rust `image-webp`
/// while preserving the original stored byte count for accurate size-delta reporting.
fn load_gdiplus_encoded_bytes(payload: &crate::storage::ClipPayload) -> Option<(u64, Vec<u8>)> {
    let raw = load_encoded_image_bytes(payload)?;
    let orig_bytes = raw.len() as u64;
    if is_webp_bytes(&raw) {
        let (png, _) = decode_webp_to_png_and_dib(&raw)?;
        Some((orig_bytes, png))
    } else {
        Some((orig_bytes, raw))
    }
}

fn load_encoded_image_bytes(payload: &crate::storage::ClipPayload) -> Option<Vec<u8>> {
    use crate::storage::ClipPayload;
    match payload {
        ClipPayload::Image {
            is_sensitive: true, ..
        }
        | ClipPayload::FileList {
            is_sensitive: true, ..
        }
        | ClipPayload::Text { .. }
        | ClipPayload::RichText { .. } => None,
        ClipPayload::Image {
            bytes,
            mime,
            png_companion,
            ..
        } => {
            if mime == "image/webp" || mime == "image/png" {
                Some(bytes.clone())
            } else if let Some(png) = png_companion {
                Some(png.clone())
            } else {
                clipvaz_core::image_dib::build_bmp_file_from_dib(bytes).ok()
            }
        }
        ClipPayload::FileList { paths, .. } => {
            let first = paths.first()?;
            if classify_file_path(first) != FilePreviewCategory::Image {
                return None;
            }
            let meta = fs::metadata(first).ok()?;
            if !meta.is_file() || meta.len() == 0 || meta.len() > MAX_DIB_BYTES as u64 {
                return None;
            }
            fs::read(first).ok()
        }
    }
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

/// Probes bounded audio/video header metadata (`WAV`/`FLAC`/`MP3`/`MP4`/`MOV`/`M4V`/`M4A`)
/// for a daemon-resolved local file path, failing closed on UNC/ADS/sensitive paths.
pub fn probe_media_meta_path(path: &str) -> (Option<String>, Option<u64>) {
    let trimmed = path.trim();
    if trimmed.is_empty()
        || trimmed.contains(['\n', '\r', '\0'])
        || clipvaz_core::file_list::is_unc_network_path(trimmed)
        || clipvaz_core::file_list::classify_file_path(trimmed)
            == clipvaz_core::file_list::FilePreviewCategory::SensitiveBlocked
    {
        return (None, None);
    }
    let ext = std::path::Path::new(trimmed)
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();
    (|| {
        use std::io::{Read, Seek};
        let mut f = std::fs::File::open(trimmed).ok()?;
        let flen = f.metadata().ok().map(|m| m.len());
        let mut buf = vec![0u8; 65_536];
        let n = f.read(&mut buf).ok()?;
        let slice = &buf[..n];
        match ext.as_str() {
            "wav" => {
                let w = clipvaz_core::convert::inspect_wav_header(slice).ok()?;
                let info = clipvaz_core::convert::AudioHeaderInfo {
                    format: "WAV",
                    sample_rate: w.sample_rate,
                    channels: w.channels as u8,
                    bits_per_sample: Some(w.bits_per_sample as u8),
                    bitrate_kbps: Some(w.bitrate_kbps),
                    duration_ms: Some(w.duration_ms),
                };
                Some((
                    Some(clipvaz_core::convert::format_audio_header_badge(&info)),
                    info.duration_ms,
                ))
            }
            "flac" => {
                let info = clipvaz_core::convert::inspect_flac_header(slice)?;
                Some((
                    Some(clipvaz_core::convert::format_audio_header_badge(&info)),
                    info.duration_ms,
                ))
            }
            "mp3" => {
                let info = clipvaz_core::convert::inspect_mp3_header(slice, flen)?;
                Some((
                    Some(clipvaz_core::convert::format_audio_header_badge(&info)),
                    info.duration_ms,
                ))
            }
            "mp4" | "mov" | "m4v" | "m4a" => {
                if let Some(dur) = clipvaz_core::convert::inspect_mp4_duration_ms(slice) {
                    return Some((None, Some(dur)));
                }
                let total_len = flen?;
                if total_len > 65_536 {
                    let tail_len = total_len.min(512 * 1024);
                    f.seek(std::io::SeekFrom::End(-(tail_len as i64))).ok()?;
                    let mut tail = vec![0u8; tail_len as usize];
                    let tn = f.read(&mut tail).ok()?;
                    let dur = clipvaz_core::convert::inspect_mp4_duration_ms(&tail[..tn])?;
                    return Some((None, Some(dur)));
                }
                None
            }
            _ => None,
        }
    })()
    .unwrap_or((None, None))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Valid minimal 1x1 solid orange PNG (69 bytes).
    const TINY_1X1_PNG: &[u8] = &[
        0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48, 0x44,
        0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x02, 0x00, 0x00, 0x00, 0x90,
        0x77, 0x53, 0xDE, 0x00, 0x00, 0x00, 0x0C, 0x49, 0x44, 0x41, 0x54, 0x08, 0xD7, 0x63, 0xF8,
        0xCF, 0xC0, 0x00, 0x00, 0x03, 0x01, 0x01, 0x00, 0x18, 0xDD, 0x8D, 0xB0, 0x00, 0x00, 0x00,
        0x00, 0x49, 0x45, 0x4E, 0x44, 0xAE, 0x42, 0x60, 0x82,
    ];

    #[test]
    fn gdiplus_decodes_png_bytes_and_rejects_oversized_png_bomb() {
        let thumb = decode_encoded_image_thumbnail(TINY_1X1_PNG, 64, 64).expect("decode 1x1 png");
        assert_eq!((thumb.width, thumb.height), (1, 1));
        assert_eq!((thumb.orig_width, thumb.orig_height), (1, 1));
        assert_eq!(thumb.bgra_premul.len(), 4);
        assert_eq!(thumb.bgra_premul[3], 255);

        let mut bomb = TINY_1X1_PNG.to_vec();
        bomb[16..20].copy_from_slice(&20_000u32.to_be_bytes());
        bomb[20..24].copy_from_slice(&20_000u32.to_be_bytes());
        assert!(decode_encoded_image_thumbnail(&bomb, 64, 64).is_none());
    }

    #[test]
    fn file_preview_handles_text_image_sensitive_and_missing_files() {
        let dir = std::env::temp_dir().join(format!("clipvaz-fprev-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("mkdir");

        let txt = dir.join("hello.rs");
        fs::write(&txt, "fn main() { println!(\"hi\"); }").expect("write txt");
        let r_txt = build_file_preview(&[txt.to_string_lossy().into_owned()]);
        assert!(!r_txt.has_image_thumb);
        assert_eq!(r_txt.missing_count, 0);
        assert!(r_txt.snippet.unwrap_or_default().contains("fn main()"));

        let env_file = dir.join(".env");
        fs::write(&env_file, "SECRET_KEY=topsecret").expect("write env");
        let r_env = build_file_preview(&[env_file.to_string_lossy().into_owned()]);
        assert!(!r_env.snippet.unwrap_or_default().contains("topsecret"));

        let png_file = dir.join("shot.png");
        fs::write(&png_file, TINY_1X1_PNG).expect("write png");
        let r_png = build_file_preview(&[png_file.to_string_lossy().into_owned()]);
        assert!(r_png.has_image_thumb);

        let missing = dir.join("gone.pdf");
        let r_miss = build_file_preview(&[missing.to_string_lossy().into_owned()]);
        assert_eq!(r_miss.missing_count, 1);
        assert!(r_miss.summary.contains("Missing"));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn resize_image_exports_valid_png_at_50_percent_and_qr_returns_none_on_blank() {
        let dib = clipvaz_core::image_dib::build_dib_32bpp(40, 20, &vec![0xFFu8; 40 * 20 * 4]);
        let payload = crate::storage::ClipPayload::Image {
            bytes: dib,
            mime: "image/x-dib".to_owned(),
            png_companion: None,
            is_sensitive: false,
        };
        let out_path = resize_image_payload_to_png_file(999, &payload, 50).expect("resize to png");
        let png_bytes = fs::read(&out_path).expect("read resized png");
        let _ = fs::remove_file(&out_path);
        let meta = parse_png_header(&png_bytes).expect("valid resized png header");
        assert_eq!((meta.width, meta.height), (20, 10));

        // Blank white image contains no QR code.
        assert_eq!(detect_qr_from_payload(&payload), None);
    }

    #[test]
    fn webp_lossless_roundtrip_paste_synthesis_and_wic_decoder_work() {
        // 32x16 solid RGBA image -> lossless WebP -> thumbnail + PNG/DIB paste synthesis.
        let mut rgba = Vec::with_capacity(32 * 16 * 4);
        for _ in 0..(32 * 16) {
            rgba.extend_from_slice(&[0x10, 0x80, 0xE0, 0xFF]);
        }
        let webp = encode_rgba_to_webp_lossless(32, 16, &rgba).expect("encode lossless webp");
        assert!(is_webp_bytes(&webp));
        assert!(
            webp.len() < rgba.len(),
            "lossless WebP must compress solid RGBA"
        );

        let thumb = decode_encoded_image_thumbnail(&webp, 64, 64).expect("decode webp thumb");
        assert_eq!(
            (
                thumb.width,
                thumb.height,
                thumb.orig_width,
                thumb.orig_height
            ),
            (32, 16, 32, 16)
        );
        assert_eq!(&thumb.bgra_premul[0..4], &[0xE0, 0x80, 0x10, 0xFF]);

        // Paste synthesis produces BOTH valid PNG (alpha) and CF_DIB (legacy Win32).
        let (png, dib) = decode_webp_to_png_and_dib(&webp).expect("synthesize png + dib");
        let png_meta = parse_png_header(&png).expect("valid synthesized png");
        let dib_meta =
            clipvaz_core::image_dib::parse_dib_header(&dib).expect("valid synthesized dib");
        assert_eq!((png_meta.width, png_meta.height), (32, 16));
        assert_eq!((dib_meta.width, dib_meta.height), (32, 16));

        // Raw CF_DIB auto-compresses to lossless WebP (~95% smaller).
        let (webp_from_dib, w, h) = compress_dib_to_webp_lossless(&dib).expect("dib -> webp");
        assert_eq!((w, h), (32, 16));
        assert!(webp_from_dib.len() < dib.len());

        // Stored image/webp payloads must succeed in Resize/Compress/PNG/full-RGBA paths too.
        let webp_payload = crate::storage::ClipPayload::Image {
            bytes: webp.clone(),
            mime: "image/webp".to_owned(),
            png_companion: None,
            is_sensitive: false,
        };
        let (out_webp_path, orig_sz, out_sz, rw, rh) =
            resize_image_payload_max_dim(999, &webp_payload, 0, "webp")
                .expect("webp -> webp resize/compress");
        assert_eq!((rw, rh), (32, 16));
        assert_eq!(orig_sz, webp.len() as u64);
        assert!(out_sz > 0);
        let _ = std::fs::remove_file(&out_webp_path);

        let out_png_path =
            resize_image_payload_to_png_file(999, &webp_payload, 50).expect("webp -> 50% png");
        assert!(std::path::Path::new(&out_png_path).exists());
        let _ = std::fs::remove_file(&out_png_path);

        let (fw, fh, frgba) = decode_gdiplus_full_rgba(&webp).expect("decode webp via full_rgba");
        assert_eq!((fw, fh), (32, 16));
        assert_eq!(frgba.len(), 32 * 16 * 4);

        // Native Windows 11 WIC COM decoder works cleanly on valid encoded streams.
        let wic_thumb = decode_wic_bounded(TINY_1X1_PNG, 64, 64).expect("wic decode");
        assert_eq!((wic_thumb.width, wic_thumb.height), (1, 1));

        // File classifier recognizes both .webp and .avif as Image.
        assert_eq!(
            classify_file_path(r"C:\Pictures\shot.webp"),
            FilePreviewCategory::Image
        );
        assert_eq!(
            classify_file_path(r"C:\Pictures\photo.avif"),
            FilePreviewCategory::Image
        );
    }

    #[test]
    fn wave4_sqlite_readonly_and_exe_version_inspectors_work() {
        let dir = std::env::temp_dir().join("clipvaz_wave4_unit");
        let _ = std::fs::create_dir_all(&dir);
        let db_path = dir.join("sample.sqlite");
        let _ = std::fs::remove_file(&db_path);
        {
            let conn = rusqlite::Connection::open(&db_path).expect("create sample db");
            conn.execute_batch(
                "CREATE TABLE users (id INTEGER PRIMARY KEY, name TEXT, role TEXT);
                 INSERT INTO users (name, role) VALUES ('Alice', 'Admin'), ('Bob', 'Editor');",
            )
            .expect("seed db");
        }
        let snip = read_sqlite_preview_snippet(&db_path).expect("sqlite preview");
        assert!(snip.contains("`users` (2 rows)"));
        assert!(snip.contains("| id | name | role |"));
        assert!(snip.contains("| 1 | Alice | Admin |"));
        let _ = std::fs::remove_file(&db_path);

        // Windows PE version inspector succeeds on notepad.exe and rejects missing paths.
        assert!(read_exe_version_snippet(Path::new(r"C:\NonExistent\ghost.exe")).is_none());
        let notepad = Path::new(r"C:\Windows\System32\notepad.exe");
        if notepad.exists() {
            let meta = read_exe_version_snippet(notepad).expect("notepad version info");
            assert!(meta.contains("Version:") || meta.contains("Product:"));
        }
    }

    #[test]
    fn qr_encode_roundtrips_through_rqrr_scanner() {
        for sample in [
            "https://clipvaz.dev/share?id=42",
            "Invoice INV-2026-0042 Rp 1.450.000 — Clipvaz Offline QR",
        ] {
            let mat = clipvaz_core::qr_encode::encode_qr_text(sample).expect("encode qr");
            let quiet = 4usize;
            let scale = 4usize;
            let dim = (mat.size + quiet * 2) * scale;
            let mut luma = vec![255u8; dim * dim];
            for py in 0..dim {
                let my = py / scale;
                for px in 0..dim {
                    let mx = px / scale;
                    if mx >= quiet
                        && my >= quiet
                        && mx < quiet + mat.size
                        && my < quiet + mat.size
                        && mat.get(mx - quiet, my - quiet)
                    {
                        luma[py * dim + px] = 0;
                    }
                }
            }
            let mut prepared =
                rqrr::PreparedImage::prepare_from_greyscale(dim, dim, |x, y| luma[y * dim + x]);
            let grids = prepared.detect_grids();
            assert!(
                !grids.is_empty(),
                "rqrr must detect generated QR for {sample}"
            );
            let (_, content) = grids[0].decode().expect("rqrr decode");
            assert_eq!(content, sample);
        }
    }

    #[test]
    fn parse_ocr_document_json_clamps_bboxes_and_caps_text() {
        let json = br#"{"iw":100,"ih":50,"lines":[[{"t":"hello","x":90,"y":-10,"w":40,"h":80},{"t":"overflow","x":0,"y":0,"w":10,"h":10}]]}"#;
        let doc = parse_ocr_document_json(json, 100, 50, "fast", false, 8).expect("parsed");
        assert_eq!(doc.lines.len(), 1);
        assert_eq!(doc.lines[0].words.len(), 1);
        let w = &doc.lines[0].words[0];
        assert_eq!(w.text, "hello");
        assert_eq!(w.x_bp, 9000);
        assert_eq!(w.y_bp, 0);
        assert_eq!(w.w_bp, 1000);
        assert_eq!(w.h_bp, 10000);
    }

    #[test]
    fn run_ocr_on_bytes_rejects_empty_oversized_and_bad_magic() {
        assert_eq!(
            run_ocr_on_bytes(&[]),
            Err(clipvaz_protocol::WireErrorCode::InvalidInput)
        );
        assert_eq!(
            run_ocr_on_bytes(&vec![0u8; 700 * 1024 + 1]),
            Err(clipvaz_protocol::WireErrorCode::LimitExceeded)
        );
        assert_eq!(
            run_ocr_on_bytes(b"not-an-image"),
            Err(clipvaz_protocol::WireErrorCode::InvalidInput)
        );
    }

    #[test]
    fn prune_expired_in_dir_respects_15_min_boundary_and_shutdown_sweep() {
        let dir = std::env::temp_dir().join(format!(
            "clipvaz-p205-ttl-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        fs::create_dir_all(&dir).expect("create temp dir");
        let now = std::time::SystemTime::now();
        let fresh = dir.join("fresh-890s.png");
        let expired = dir.join("expired-905s.png");

        let f_fresh = fs::File::create(&fresh).expect("fresh");
        f_fresh
            .set_modified(now - std::time::Duration::from_secs(890))
            .expect("set mtime fresh");
        drop(f_fresh);

        let f_exp = fs::File::create(&expired).expect("expired");
        f_exp
            .set_modified(now - std::time::Duration::from_secs(905))
            .expect("set mtime expired");
        drop(f_exp);

        // 15-min TTL removes >= 900s only, leaving recent exports intact (`P2-05` / `NEG-14`).
        let removed_ttl = prune_expired_in_dir(&dir, 15 * 60);
        assert_eq!(removed_ttl, 1);
        assert!(fresh.exists());
        assert!(!expired.exists());

        // Shutdown sweep (`max_age_secs = 0`) removes remaining staged exports cleanly.
        let removed_all = prune_expired_in_dir(&dir, 0);
        assert_eq!(removed_all, 1);
        assert!(!fresh.exists());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn parse_pe_header_info_handles_overflow_and_small_data_dirs() {
        assert!(parse_pe_header_info(b"not-a-pe").is_none());
        let mut bad_off = vec![0u8; 128];
        bad_off[0..2].copy_from_slice(b"MZ");
        bad_off[0x3C..0x40].copy_from_slice(&0xFFFF_FFFEu32.to_le_bytes());
        assert!(parse_pe_header_info(&bad_off).is_none());

        let mut pe = vec![0u8; 512];
        pe[0..2].copy_from_slice(b"MZ");
        pe[0x3C..0x40].copy_from_slice(&0x80u32.to_le_bytes());
        pe[0x80..0x84].copy_from_slice(b"PE\0\0");
        pe[0x84..0x86].copy_from_slice(&0x8664u16.to_le_bytes());
        pe[0x94..0x96].copy_from_slice(&240u16.to_le_bytes());
        let opt = 0x98;
        pe[opt..opt + 2].copy_from_slice(&0x020Bu16.to_le_bytes());
        pe[opt + 68..opt + 70].copy_from_slice(&3u16.to_le_bytes()); // Console
        // NumberOfRvaAndSizes = 2 (smaller than SECURITY index 4) with garbage in slot 4.
        pe[opt + 108..opt + 112].copy_from_slice(&2u32.to_le_bytes());
        pe[opt + 112 + 32 + 4..opt + 112 + 32 + 8].copy_from_slice(&999u32.to_le_bytes());
        let info = parse_pe_header_info(&pe).expect("pe info");
        assert!(info.contains("Arch: x64"), "got: {info}");
        assert!(info.contains("Subsystem: Console"), "got: {info}");
        assert!(info.contains("Signed: No"), "got: {info}");
    }
}
