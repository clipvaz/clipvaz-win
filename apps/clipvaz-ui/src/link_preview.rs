//! On-demand background OpenGraph + OG Image fetcher delegating HTTP egress to `clipvaz-daemon`
//! (`Request::EgressGet` → `egress.rs`) and decoding thumbnails locally via `GDI+`.
//! Zero WinHTTP or network dependencies in `clipvaz-ui`.

use std::ptr::null_mut;
use std::sync::OnceLock;

use clipvaz_core::link_preview::{
    LinkPreviewMeta, is_safe_public_preview_url, parse_opengraph_html,
};

use crate::ipc_client::DaemonClient;

const MAX_HTML_BYTES: usize = 64 * 1024;
const MAX_OG_IMAGE_BYTES: usize = 700 * 1024;
const MAX_THUMB_W: u32 = 380;
const MAX_THUMB_H: u32 = 190;

/// Decoded OpenGraph metadata plus optional premultiplied BGRA8 OG banner image.
#[derive(Debug, Clone)]
pub struct FetchedLinkPreview {
    pub meta: LinkPreviewMeta,
    pub image_bgra: Option<(u32, u32, Vec<u8>)>,
}

fn http_get_bounded(instance_key: &str, url: &str, max_bytes: usize) -> Option<Vec<u8>> {
    if !is_safe_public_preview_url(url) {
        return None;
    }
    let cap = max_bytes.min(768 * 1024) as u32;
    let mut client = DaemonClient::connect(instance_key).ok()?;
    let (status, body) = client.egress_get(url, cap).ok()?;
    if !(200..300).contains(&status) || body.is_empty() {
        return None;
    }
    Some(body)
}

/// Fetches OpenGraph HTML metadata + optional OG image synchronously (always call on worker thread).
pub fn fetch_link_preview_sync(instance_key: &str, url: &str) -> Option<FetchedLinkPreview> {
    let html_bytes = http_get_bounded(instance_key, url, MAX_HTML_BYTES)?;
    let html = String::from_utf8_lossy(&html_bytes);
    let meta = parse_opengraph_html(url, &html);
    let image_bgra = meta
        .image_url
        .as_deref()
        .and_then(|img_url| http_get_bounded(instance_key, img_url, MAX_OG_IMAGE_BYTES))
        .and_then(|bytes| decode_image_to_premul_bgra(&bytes));
    Some(FetchedLinkPreview { meta, image_bgra })
}

/// Loads the locally cached OpenPhish + URLhaus threat feed index (`<data_dir>/threat_feeds_cache.txt`).
pub fn load_threat_feed_cache(
    data_dir: &std::path::Path,
) -> clipvaz_core::link_safety::ThreatFeedIndex {
    let path = data_dir.join("threat_feeds_cache.txt");
    let Ok(raw) = std::fs::read_to_string(path) else {
        return clipvaz_core::link_safety::ThreatFeedIndex::default();
    };
    let Some((first_line, body)) = raw.split_once('\n') else {
        return clipvaz_core::link_safety::ThreatFeedIndex::default();
    };
    let updated = first_line.trim().parse::<u64>().unwrap_or(0);
    clipvaz_core::link_safety::ThreatFeedIndex::from_feed_text(body, updated)
}

/// Downloads public free threat feeds (OpenPhish + URLhaus, zero API key, zero user URL leakage),
/// saves to `<data_dir>/threat_feeds_cache.txt`, and returns the fresh offline index.
pub fn sync_threat_feeds_blocking(
    instance_key: &str,
    data_dir: &std::path::Path,
) -> Option<clipvaz_core::link_safety::ThreatFeedIndex> {
    let mut merged = String::new();
    if let Some(op) = http_get_bounded(instance_key, "https://openphish.com/feed.txt", 128 * 1024) {
        merged.push_str(&String::from_utf8_lossy(&op));
        merged.push('\n');
    }
    if let Some(uh) = http_get_bounded(
        instance_key,
        "https://urlhaus.abuse.ch/downloads/text_online/",
        256 * 1024,
    ) {
        merged.push_str(&String::from_utf8_lossy(&uh));
        merged.push('\n');
    }
    if merged.trim().is_empty() {
        return None;
    }
    let now_secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(1);
    let idx = clipvaz_core::link_safety::ThreatFeedIndex::from_feed_text(&merged, now_secs);
    if !idx.is_empty() {
        let _ = std::fs::create_dir_all(data_dir);
        let cache_file = data_dir.join("threat_feeds_cache.txt");
        let _ = std::fs::write(cache_file, format!("{now_secs}\n{merged}"));
        Some(idx)
    } else {
        None
    }
}

// ── Lightweight GDI+ image decoder (PNG / JPEG / GIF / BMP) with zero external crates ──

#[repr(C)]
struct GdiplusStartupInput {
    version: u32,
    debug_event_callback: usize,
    suppress_background_thread: i32,
    suppress_external_codecs: i32,
}

#[repr(C)]
struct GpRect {
    x: i32,
    y: i32,
    width: i32,
    height: i32,
}

#[repr(C)]
struct BitmapData {
    width: u32,
    height: u32,
    stride: i32,
    pixel_format: i32,
    scan0: *mut u8,
    reserved: usize,
}

#[link(name = "gdiplus")]
unsafe extern "system" {
    fn GdiplusStartup(
        token: *mut usize,
        input: *const GdiplusStartupInput,
        output: *mut std::ffi::c_void,
    ) -> i32;
    fn GdipCreateBitmapFromStream(
        stream: *mut std::ffi::c_void,
        bitmap: *mut *mut std::ffi::c_void,
    ) -> i32;
    fn GdipGetImageWidth(image: *mut std::ffi::c_void, width: *mut u32) -> i32;
    fn GdipGetImageHeight(image: *mut std::ffi::c_void, height: *mut u32) -> i32;
    fn GdipBitmapLockBits(
        bitmap: *mut std::ffi::c_void,
        rect: *const GpRect,
        flags: u32,
        format: i32,
        locked_data: *mut BitmapData,
    ) -> i32;
    fn GdipBitmapUnlockBits(bitmap: *mut std::ffi::c_void, locked_data: *mut BitmapData) -> i32;
    fn GdipDisposeImage(image: *mut std::ffi::c_void) -> i32;
    fn GdipCreateBitmapFromScan0(
        width: i32,
        height: i32,
        stride: i32,
        format: i32,
        scan0: *mut u8,
        bitmap: *mut *mut std::ffi::c_void,
    ) -> i32;
    fn GdipSaveImageToStream(
        image: *mut std::ffi::c_void,
        stream: *mut std::ffi::c_void,
        clsid_encoder: *const [u8; 16],
        encoder_params: *const std::ffi::c_void,
    ) -> i32;
}

#[link(name = "shlwapi")]
unsafe extern "system" {
    fn SHCreateMemStream(p_init: *const u8, cb_init: u32) -> *mut std::ffi::c_void;
}

fn ensure_gdiplus() -> bool {
    static INIT: OnceLock<bool> = OnceLock::new();
    *INIT.get_or_init(|| {
        let mut token: usize = 0;
        let input = GdiplusStartupInput {
            version: 1,
            debug_event_callback: 0,
            suppress_background_thread: 0,
            suppress_external_codecs: 0,
        };
        unsafe { GdiplusStartup(&raw mut token, &raw const input, null_mut()) == 0 }
    })
}

fn decode_image_to_premul_bgra(bytes: &[u8]) -> Option<(u32, u32, Vec<u8>)> {
    if bytes.is_empty() || bytes.len() > MAX_OG_IMAGE_BYTES || !ensure_gdiplus() {
        return None;
    }
    const PIXEL_FORMAT_32BPP_PARGB: i32 = 0x000E_200B;
    const IMAGE_LOCK_MODE_READ: u32 = 1;

    unsafe {
        let stream = SHCreateMemStream(bytes.as_ptr(), bytes.len() as u32);
        if stream.is_null() {
            return None;
        }
        let mut bitmap: *mut std::ffi::c_void = null_mut();
        let st = GdipCreateBitmapFromStream(stream, &raw mut bitmap);
        // Release IStream COM ref (vtable slot 2 = Release)
        let vtbl = *(stream as *const *const usize);
        let release: unsafe extern "system" fn(*mut std::ffi::c_void) -> u32 =
            std::mem::transmute(*vtbl.add(2));
        release(stream);
        if st != 0 || bitmap.is_null() {
            return None;
        }

        let mut sw = 0u32;
        let mut sh = 0u32;
        if GdipGetImageWidth(bitmap, &raw mut sw) != 0
            || GdipGetImageHeight(bitmap, &raw mut sh) != 0
            || sw == 0
            || sh == 0
            || sw > 4096
            || sh > 4096
        {
            GdipDisposeImage(bitmap);
            return None;
        }

        let rect = GpRect {
            x: 0,
            y: 0,
            width: sw as i32,
            height: sh as i32,
        };
        let mut data = BitmapData {
            width: 0,
            height: 0,
            stride: 0,
            pixel_format: 0,
            scan0: null_mut(),
            reserved: 0,
        };
        if GdipBitmapLockBits(
            bitmap,
            &raw const rect,
            IMAGE_LOCK_MODE_READ,
            PIXEL_FORMAT_32BPP_PARGB,
            &raw mut data,
        ) != 0
            || data.scan0.is_null()
        {
            GdipDisposeImage(bitmap);
            return None;
        }

        // Downscale with crisp nearest/box sampling to bounded thumbnail dimensions.
        let scale = (f64::from(MAX_THUMB_W) / f64::from(sw))
            .min(f64::from(MAX_THUMB_H) / f64::from(sh))
            .min(1.0);
        let dw = ((f64::from(sw) * scale).round() as u32).max(1);
        let dh = ((f64::from(sh) * scale).round() as u32).max(1);
        let mut out = vec![0u8; (dw as usize) * (dh as usize) * 4];
        let stride = data.stride as isize;
        for y in 0..dh {
            let sy =
                ((u64::from(y) * u64::from(sh)) / u64::from(dh)).min(u64::from(sh - 1)) as usize;
            let row_ptr = data.scan0.offset((sy as isize) * stride);
            for x in 0..dw {
                let sx = ((u64::from(x) * u64::from(sw)) / u64::from(dw)).min(u64::from(sw - 1))
                    as usize;
                let px = row_ptr.add(sx * 4);
                let dst = ((y as usize) * (dw as usize) + (x as usize)) * 4;
                out[dst] = *px;
                out[dst + 1] = *px.add(1);
                out[dst + 2] = *px.add(2);
                out[dst + 3] = *px.add(3);
            }
        }

        GdipBitmapUnlockBits(bitmap, &raw mut data);
        GdipDisposeImage(bitmap);
        Some((dw, dh, out))
    }
}

/// Encodes top-down 32-bit BGRA pixels (forcing opaque alpha) into a lossless PNG buffer
/// using the already-linked Windows GDI+ PNG encoder, rejecting outputs over `max_bytes`.
pub(crate) fn encode_bgra_to_png(w: u32, h: u32, bgra: &[u8], max_bytes: usize) -> Option<Vec<u8>> {
    const PIXEL_FORMAT_32BPP_ARGB: i32 = 0x0026_200A;
    // {557CF406-1A04-11D3-9A73-0000F81EF32E} in little-endian GUID byte layout.
    static CLSID_PNG_ENCODER: [u8; 16] = [
        0x06, 0xF4, 0x7C, 0x55, 0x04, 0x1A, 0xD3, 0x11, 0x9A, 0x73, 0x00, 0x00, 0xF8, 0x1E, 0xF3,
        0x2E,
    ];
    let expected = (w as usize).checked_mul(h as usize)?.checked_mul(4)?;
    if w == 0 || h == 0 || w > 8192 || h > 8192 || bgra.len() < expected || !ensure_gdiplus() {
        return None;
    }
    let mut opaque = bgra[..expected].to_vec();
    for px in opaque.as_chunks_mut::<4>().0 {
        px[3] = 0xFF;
    }
    unsafe {
        let stream = SHCreateMemStream(std::ptr::null(), 0);
        if stream.is_null() {
            return None;
        }
        let mut bitmap: *mut std::ffi::c_void = null_mut();
        let saved = GdipCreateBitmapFromScan0(
            w as i32,
            h as i32,
            (w as i32) * 4,
            PIXEL_FORMAT_32BPP_ARGB,
            opaque.as_mut_ptr(),
            &raw mut bitmap,
        ) == 0
            && !bitmap.is_null()
            && GdipSaveImageToStream(
                bitmap,
                stream,
                &raw const CLSID_PNG_ENCODER,
                std::ptr::null(),
            ) == 0;
        let result = if saved {
            read_istream_bounded(stream, max_bytes)
        } else {
            None
        };
        if !bitmap.is_null() {
            GdipDisposeImage(bitmap);
        }
        let vtbl = *(stream as *const *const usize);
        let release: unsafe extern "system" fn(*mut std::ffi::c_void) -> u32 =
            std::mem::transmute(*vtbl.add(2));
        release(stream);
        result
    }
}

unsafe fn read_istream_bounded(stream: *mut std::ffi::c_void, max_bytes: usize) -> Option<Vec<u8>> {
    unsafe {
        let vtbl = *(stream as *const *const usize);
        let read_fn: unsafe extern "system" fn(
            *mut std::ffi::c_void,
            *mut u8,
            u32,
            *mut u32,
        ) -> i32 = std::mem::transmute(*vtbl.add(3));
        let seek_fn: unsafe extern "system" fn(*mut std::ffi::c_void, i64, u32, *mut u64) -> i32 =
            std::mem::transmute(*vtbl.add(5));
        let mut end_pos = 0u64;
        if seek_fn(stream, 0, 2 /* STREAM_SEEK_END */, &raw mut end_pos) < 0
            || end_pos == 0
            || end_pos > max_bytes as u64
        {
            return None;
        }
        if seek_fn(stream, 0, 0 /* STREAM_SEEK_SET */, &raw mut end_pos) < 0 {
            return None;
        }
        let mut out = Vec::with_capacity(end_pos as usize);
        let mut chunk = [0u8; 8192];
        loop {
            let mut got = 0u32;
            let hr = read_fn(stream, chunk.as_mut_ptr(), chunk.len() as u32, &raw mut got);
            if hr < 0 || got == 0 {
                break;
            }
            let next = out.len().saturating_add(got as usize);
            if next > max_bytes {
                return None;
            }
            out.extend_from_slice(&chunk[..got as usize]);
        }
        if out.is_empty() { None } else { Some(out) }
    }
}
