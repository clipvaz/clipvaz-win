//! Single RAII Windows clipboard writer module for `clipvaz-ui`.
//! Ensures `CloseClipboard()` always runs and `GlobalFree()` always frees any `HGLOBAL`
//! whose ownership was not transferred via a non-null `SetClipboardData()` return.

use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use std::ptr::null_mut;

use windows_sys::Win32::Foundation::{GlobalFree, HGLOBAL, HWND};
use windows_sys::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, OpenClipboard, RegisterClipboardFormatW, SetClipboardData,
};
use windows_sys::Win32::System::Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock};
use windows_sys::core::w;

const CF_DIB: u32 = 8;
const CF_UNICODETEXT: u32 = 13;
const CF_HDROP: u32 = 15;

struct ClipboardGuard;

impl ClipboardGuard {
    fn open(hwnd: HWND) -> Option<Self> {
        // SAFETY: Win32 OpenClipboard returns nonzero when acquired; Drop closes it.
        if unsafe { OpenClipboard(hwnd) } == 0 {
            return None;
        }
        Some(Self)
    }
}

impl Drop for ClipboardGuard {
    fn drop(&mut self) {
        // SAFETY: Only constructed after OpenClipboard succeeded.
        unsafe {
            CloseClipboard();
        }
    }
}

struct GlobalMem(HGLOBAL);

impl GlobalMem {
    fn from_bytes(bytes: &[u8]) -> Option<Self> {
        let hmem = unsafe { GlobalAlloc(GMEM_MOVEABLE, bytes.len()) };
        if hmem.is_null() {
            return None;
        }
        let guard = Self(hmem);
        let ptr = unsafe { GlobalLock(guard.0) } as *mut u8;
        if ptr.is_null() {
            return None; // Drop frees hmem.
        }
        unsafe {
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), ptr, bytes.len());
            GlobalUnlock(guard.0);
        }
        Some(guard)
    }

    /// Transfers ownership to Windows clipboard. Returns `true` on success; on failure Drop frees.
    fn set_format(self, format: u32) -> bool {
        let ok = unsafe { !SetClipboardData(format, self.0).is_null() };
        if ok {
            std::mem::forget(self); // Windows now owns the HGLOBAL.
        }
        ok
    }
}

impl Drop for GlobalMem {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                let _ = GlobalFree(self.0);
            }
        }
    }
}

pub(crate) fn encode_utf16_nul(text: &str) -> Vec<u8> {
    let wide: Vec<u16> = OsStr::new(text)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let mut bytes = Vec::with_capacity(wide.len() * 2);
    for unit in wide {
        bytes.extend_from_slice(&unit.to_le_bytes());
    }
    bytes
}

/// Copies UTF-16 text (`CF_UNICODETEXT`) to the clipboard.
pub(crate) fn write_unicode(hwnd: HWND, text: &str) -> bool {
    let Some(_clip) = ClipboardGuard::open(hwnd) else {
        return false;
    };
    unsafe { EmptyClipboard() };
    let bytes = encode_utf16_nul(text);
    GlobalMem::from_bytes(&bytes).is_some_and(|m| m.set_format(CF_UNICODETEXT))
}

/// Copies sensitive UTF-16 text with `ExcludeClipboardContentFromMonitorProcessing = 1`
/// so clip monitors and Windows Cloud Clipboard never persist it.
pub(crate) fn write_ephemeral_unicode(text: &str) -> bool {
    let excl_fmt =
        unsafe { RegisterClipboardFormatW(w!("ExcludeClipboardContentFromMonitorProcessing")) };
    let Some(_clip) = ClipboardGuard::open(null_mut()) else {
        return false;
    };
    unsafe { EmptyClipboard() };
    let bytes = encode_utf16_nul(text);
    let ok = GlobalMem::from_bytes(&bytes).is_some_and(|m| m.set_format(CF_UNICODETEXT));
    if ok && excl_fmt != 0 {
        let one = 1u32.to_le_bytes();
        if let Some(flag) = GlobalMem::from_bytes(&one) {
            let _ = flag.set_format(excl_fmt);
        }
    }
    ok
}

/// Places one or more local file paths onto the Windows clipboard as `CF_HDROP`.
pub(crate) fn write_hdrops(hwnd: HWND, paths: &[&str]) -> bool {
    let Ok(drop_bytes) = clipvaz_core::file_list::build_dropfiles_wide(paths) else {
        return false;
    };
    let Some(_clip) = ClipboardGuard::open(hwnd) else {
        return false;
    };
    unsafe { EmptyClipboard() };
    GlobalMem::from_bytes(&drop_bytes).is_some_and(|m| m.set_format(CF_HDROP))
}

/// Places a top-down 32-bit BGRA image buffer onto the Windows clipboard as bottom-up `CF_DIB`.
pub(crate) fn write_dib(w: u32, h: u32, bgra: &[u8]) -> bool {
    let Some(dib) = build_bottom_up_dib(w, h, bgra) else {
        return false;
    };
    let Some(_clip) = ClipboardGuard::open(null_mut()) else {
        return false;
    };
    unsafe { EmptyClipboard() };
    GlobalMem::from_bytes(&dib).is_some_and(|m| m.set_format(CF_DIB))
}

fn build_bottom_up_dib(w: u32, h: u32, bgra: &[u8]) -> Option<Vec<u8>> {
    let stride = (w as usize).checked_mul(4)?;
    let pixel_bytes = stride.checked_mul(h as usize)?;
    if pixel_bytes == 0 || bgra.len() < pixel_bytes {
        return None;
    }
    let mut dib = Vec::with_capacity(40 + pixel_bytes);
    dib.extend_from_slice(&40u32.to_le_bytes());
    dib.extend_from_slice(&(w as i32).to_le_bytes());
    dib.extend_from_slice(&(h as i32).to_le_bytes());
    dib.extend_from_slice(&1u16.to_le_bytes());
    dib.extend_from_slice(&32u16.to_le_bytes());
    dib.extend_from_slice(&0u32.to_le_bytes());
    dib.extend_from_slice(&(pixel_bytes as u32).to_le_bytes());
    dib.extend_from_slice(&0i32.to_le_bytes());
    dib.extend_from_slice(&0i32.to_le_bytes());
    dib.extend_from_slice(&0u32.to_le_bytes());
    dib.extend_from_slice(&0u32.to_le_bytes());
    for row in (0..h as usize).rev() {
        let start = row * stride;
        dib.extend_from_slice(&bgra[start..start + stride]);
    }
    Some(dib)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encode_utf16_nul_handles_empty_ascii_and_emoji() {
        assert_eq!(encode_utf16_nul(""), vec![0, 0]);
        assert_eq!(encode_utf16_nul("A"), vec![b'A', 0, 0, 0]);
        let emoji = encode_utf16_nul("😀");
        assert_eq!(emoji.len(), 6); // surrogate pair (4 bytes) + NUL (2 bytes)
        assert_eq!(&emoji[4..6], &[0, 0]);
    }

    #[test]
    fn build_bottom_up_dib_flips_rows_and_rejects_short_buf() {
        assert!(build_bottom_up_dib(0, 1, &[]).is_none());
        assert!(build_bottom_up_dib(2, 2, &[0; 4]).is_none());
        let top = [1, 2, 3, 4];
        let bot = [5, 6, 7, 8];
        let mut src = Vec::new();
        src.extend_from_slice(&top);
        src.extend_from_slice(&bot);
        let dib = build_bottom_up_dib(1, 2, &src).unwrap();
        assert_eq!(dib.len(), 48);
        assert_eq!(&dib[40..44], &bot);
        assert_eq!(&dib[44..48], &top);
    }
}
