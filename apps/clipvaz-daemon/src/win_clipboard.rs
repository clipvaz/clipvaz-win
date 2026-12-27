//! Shared RAII Windows clipboard lock and global-memory helper for `clipvaz-daemon`.
//! Unifies `ClipboardLock`, retry/backoff on `ERROR_ACCESS_DENIED`, and safe `GlobalFree` cleanup
//! across `capture.rs` and `paste.rs`.

use std::ptr::null_mut;
use std::thread;
use std::time::Duration;

use windows_sys::Win32::Foundation::{ERROR_ACCESS_DENIED, GetLastError, GlobalFree, HGLOBAL};
use windows_sys::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, OpenClipboard, RegisterClipboardFormatW, SetClipboardData,
};
use windows_sys::Win32::System::Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock};
use windows_sys::core::w;

const CF_UNICODETEXT: u32 = 13;

pub(crate) struct ClipboardLock;

impl Drop for ClipboardLock {
    fn drop(&mut self) {
        unsafe { CloseClipboard() };
    }
}

/// Acquires `OpenClipboard(NULL)` with bounded retries strictly on `ERROR_ACCESS_DENIED`.
pub(crate) fn open_bounded(retries: usize, backoff_ms: u64) -> Option<ClipboardLock> {
    let attempts = retries.max(1);
    for attempt in 0..attempts {
        if unsafe { OpenClipboard(null_mut()) } != 0 {
            return Some(ClipboardLock);
        }
        let err = unsafe { GetLastError() };
        if err != ERROR_ACCESS_DENIED || attempt + 1 == attempts {
            return None;
        }
        thread::sleep(Duration::from_millis(backoff_ms));
    }
    None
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

    fn set_format(self, format: u32) -> bool {
        let ok = unsafe { !SetClipboardData(format, self.0).is_null() };
        if ok {
            std::mem::forget(self); // Windows now owns the handle.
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
    let mut out = Vec::with_capacity((text.len() + 1) * 2);
    for unit in text.encode_utf16().chain(std::iter::once(0)) {
        out.extend_from_slice(&unit.to_le_bytes());
    }
    out
}

/// Publishes UTF-16 text with `ExcludeClipboardContentFromMonitorProcessing = 1`.
pub(crate) fn write_excluded_unicode(text: &str) -> bool {
    let excl_fmt =
        unsafe { RegisterClipboardFormatW(w!("ExcludeClipboardContentFromMonitorProcessing")) };
    let Some(_clip) = open_bounded(4, 15) else {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encode_utf16_nul_terminates_and_handles_surrogates() {
        assert_eq!(encode_utf16_nul(""), vec![0, 0]);
        let emoji = encode_utf16_nul("😀");
        assert_eq!(emoji.len(), 6);
        assert_eq!(&emoji[4..6], &[0, 0]);
    }
}
