//! Universal Windows 11 Shell Thumbnail Extractor (`IShellItemImageFactory`) (`RMP-04`).
//! Extracts crisp OS-rendered thumbnails for PDFs (page 1), Videos (poster frame),
//! Office documents (`.docx`/`.xlsx`/`.pptx`), PSDs, and 3D files with ZERO binary bloat.
//! Strictly fail-closed on sensitive files, UNC network shares, and offline cloud placeholders.

use std::ffi::{OsStr, c_void};
use std::os::windows::ffi::OsStrExt;
use std::path::Path;
use std::ptr::{null, null_mut};

use clipvaz_core::file_list::{FilePreviewCategory, classify_file_path, is_unc_network_path};
use clipvaz_core::image_dib::{MAX_THUMB_HEIGHT, MAX_THUMB_WIDTH, MIN_THUMB_DIM, ThumbnailBgra};
use windows_sys::Win32::Foundation::SIZE;
use windows_sys::Win32::Graphics::Gdi::{
    BI_RGB, BITMAP, BITMAPINFO, BITMAPINFOHEADER, CreateCompatibleDC, DIB_RGB_COLORS, DeleteDC,
    DeleteObject, GetDIBits, GetObjectW, HBITMAP,
};
use windows_sys::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize};

/// RAII guard balancing `CoInitializeEx` with `CoUninitialize` on `S_OK` / `S_FALSE`.
pub(crate) struct ComGuard(bool);

impl ComGuard {
    pub(crate) fn init(coinit: u32) -> Self {
        let hr = unsafe { CoInitializeEx(null(), coinit) };
        Self(hr == 0 || hr == 1)
    }
}

impl Drop for ComGuard {
    fn drop(&mut self) {
        if self.0 {
            unsafe {
                CoUninitialize();
            }
        }
    }
}
use windows_sys::core::{GUID, HRESULT};

const IID_ISHELL_ITEM_IMAGE_FACTORY: GUID = GUID {
    data1: 0xbcc1_8b79,
    data2: 0xba16,
    data3: 0x442f,
    data4: [0x80, 0xc4, 0x8a, 0x59, 0xc3, 0x0c, 0x46, 0x3b],
};

/// `SIIGBF_RESIZETOFIT | SIIGBF_BIGGERSIZEOK | SIIGBF_THUMBNAILONLY`
const SIIGBF_THUMBNAIL_ONLY_FIT: u32 = 0x0000_0001 | 0x0000_0008;

#[link(name = "shell32")]
unsafe extern "system" {
    fn SHCreateItemFromParsingName(
        psz_path: *const u16,
        pbc: *mut c_void,
        riid: *const GUID,
        ppv: *mut *mut c_void,
    ) -> HRESULT;
}

/// Returns `true` when `path` is a safe, local, non-offline file eligible for Shell thumbnails.
pub fn is_safe_local_shell_thumb_candidate(path: &Path) -> bool {
    let raw = path.to_string_lossy();
    if is_unc_network_path(&raw) {
        return false;
    }
    let cat = classify_file_path(&raw);
    if !matches!(
        cat,
        FilePreviewCategory::Document | FilePreviewCategory::Video | FilePreviewCategory::Model3D
    ) {
        return false;
    }
    // Never trigger OneDrive/cloud download stalls on hover, and reject missing paths early.
    if !path.exists() || crate::convert::is_cloud_only_file(path) {
        return false;
    }
    true
}

/// Extracts a premultiplied `BGRA8` thumbnail via Windows 11 `IShellItemImageFactory`.
/// Returns `None` if no native thumbnail handler exists or the file is blocked/offline.
pub fn extract_shell_thumbnail(
    path: &Path,
    max_width: u32,
    max_height: u32,
) -> Option<ThumbnailBgra> {
    if !is_safe_local_shell_thumb_candidate(path) {
        return None;
    }
    let bound_w = max_width.clamp(MIN_THUMB_DIM, MAX_THUMB_WIDTH) as i32;
    let bound_h = max_height.clamp(MIN_THUMB_DIM, MAX_THUMB_HEIGHT) as i32;
    let req_dim = bound_w.max(bound_h);
    let wide: Vec<u16> = OsStr::new(path.as_os_str())
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();

    let _com = ComGuard::init(COINIT_APARTMENTTHREADED as u32);
    unsafe {
        let mut factory: *mut c_void = null_mut();
        let hr = SHCreateItemFromParsingName(
            wide.as_ptr(),
            null_mut(),
            &IID_ISHELL_ITEM_IMAGE_FACTORY,
            &mut factory,
        );
        if hr < 0 || factory.is_null() {
            return None;
        }
        let vt = *(factory as *const *const *const c_void);
        let release: unsafe extern "system" fn(*mut c_void) -> u32 =
            std::mem::transmute(*vt.add(2));
        let get_image: unsafe extern "system" fn(*mut c_void, SIZE, u32, *mut HBITMAP) -> HRESULT =
            std::mem::transmute(*vt.add(3));

        let mut hbmp: HBITMAP = null_mut();
        let hr_img = get_image(
            factory,
            SIZE {
                cx: req_dim,
                cy: req_dim,
            },
            SIIGBF_THUMBNAIL_ONLY_FIT,
            &mut hbmp,
        );
        release(factory);
        if hr_img < 0 || hbmp.is_null() {
            return None;
        }
        let thumb = hbitmap_to_thumbnail(hbmp, bound_w as u32, bound_h as u32);
        DeleteObject(hbmp.cast());
        thumb
    }
}

unsafe fn hbitmap_to_thumbnail(hbmp: HBITMAP, max_w: u32, max_h: u32) -> Option<ThumbnailBgra> {
    let mut bm = BITMAP::default();
    if unsafe {
        GetObjectW(
            hbmp.cast(),
            std::mem::size_of::<BITMAP>() as i32,
            (&mut bm as *mut BITMAP).cast(),
        )
    } == 0
    {
        return None;
    }
    let w = u32::try_from(bm.bmWidth).ok()?;
    let h = u32::try_from(bm.bmHeight.abs()).ok()?;
    if w == 0 || h == 0 || w > 2048 || h > 2048 {
        return None;
    }
    let mut bi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: w as i32,
            biHeight: -(h as i32), // top-down
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB,
            ..Default::default()
        },
        ..Default::default()
    };
    let mut raw = vec![0u8; (w as usize) * (h as usize) * 4];
    let hdc = unsafe { CreateCompatibleDC(null_mut()) };
    if hdc.is_null() {
        return None;
    }
    let lines = unsafe {
        GetDIBits(
            hdc,
            hbmp,
            0,
            h,
            raw.as_mut_ptr().cast(),
            &mut bi,
            DIB_RGB_COLORS,
        )
    };
    unsafe { DeleteDC(hdc) };
    if lines == 0 {
        return None;
    }

    // Handle opaque XRGB bitmaps where alpha channel is all-zero.
    let any_alpha = raw.as_chunks::<4>().0.iter().any(|px| px[3] != 0);
    if !any_alpha {
        for px in raw.as_chunks_mut::<4>().0 {
            px[3] = 255;
        }
    } else {
        for px in raw.as_chunks_mut::<4>().0 {
            let a = u32::from(px[3]);
            if a < 255 {
                px[0] = ((u32::from(px[0]) * a + 127) / 255) as u8;
                px[1] = ((u32::from(px[1]) * a + 127) / 255) as u8;
                px[2] = ((u32::from(px[2]) * a + 127) / 255) as u8;
            }
        }
    }

    // Downscale if Shell returned a bitmap larger than requested bounds.
    let (dst_w, dst_h) = if w <= max_w && h <= max_h {
        (w, h)
    } else {
        let lhs = u64::from(w) * u64::from(max_h);
        let rhs = u64::from(max_w) * u64::from(h);
        if lhs >= rhs {
            let nw = max_w.max(1);
            let nh = ((u64::from(h) * u64::from(nw)) / u64::from(w)).max(1) as u32;
            (nw, nh.min(max_h))
        } else {
            let nh = max_h.max(1);
            let nw = ((u64::from(w) * u64::from(nh)) / u64::from(h)).max(1) as u32;
            (nw.min(max_w), nh)
        }
    };

    let bgra_premul = if dst_w == w && dst_h == h {
        raw
    } else {
        let mut out = vec![0u8; (dst_w as usize) * (dst_h as usize) * 4];
        for dy in 0..dst_h {
            let sy0 = (u64::from(dy) * u64::from(h) / u64::from(dst_h)) as usize;
            let sy1 = ((u64::from(dy + 1) * u64::from(h) / u64::from(dst_h)) as usize)
                .max(sy0 + 1)
                .min(h as usize);
            let y_step = ((sy1 - sy0) / 4).max(1);
            for dx in 0..dst_w {
                let sx0 = (u64::from(dx) * u64::from(w) / u64::from(dst_w)) as usize;
                let sx1 = ((u64::from(dx + 1) * u64::from(w) / u64::from(dst_w)) as usize)
                    .max(sx0 + 1)
                    .min(w as usize);
                let x_step = ((sx1 - sx0) / 4).max(1);
                let (mut sb, mut sg, mut sr, mut sa, mut cnt) = (0u32, 0u32, 0u32, 0u32, 0u32);
                let mut sy = sy0;
                while sy < sy1 {
                    let row = sy * w as usize;
                    let mut sx = sx0;
                    while sx < sx1 {
                        let si = (row + sx) * 4;
                        sb += u32::from(raw[si]);
                        sg += u32::from(raw[si + 1]);
                        sr += u32::from(raw[si + 2]);
                        sa += u32::from(raw[si + 3]);
                        cnt += 1;
                        sx += x_step;
                    }
                    sy += y_step;
                }
                let c = cnt.max(1);
                let di = (dy as usize * dst_w as usize + dx as usize) * 4;
                out[di] = (sb / c) as u8;
                out[di + 1] = (sg / c) as u8;
                out[di + 2] = (sr / c) as u8;
                out[di + 3] = (sa / c) as u8;
            }
        }
        out
    };

    Some(ThumbnailBgra {
        width: dst_w,
        height: dst_h,
        orig_width: w,
        orig_height: h,
        bgra_premul,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_sensitive_unc_and_missing_paths() {
        assert!(!is_safe_local_shell_thumb_candidate(Path::new(
            r"C:\app\.env"
        )));
        assert!(!is_safe_local_shell_thumb_candidate(Path::new(
            r"\\server\share\report.pdf"
        )));
        assert!(!is_safe_local_shell_thumb_candidate(Path::new(
            r"C:\definitely_missing_clipvaz_99999\report.pdf"
        )));
    }
}
