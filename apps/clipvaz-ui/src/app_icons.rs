//! Resolves and caches real Windows application icons (`HICON` -> 32-bit ARGB) by exe name.
//! Built once per popup open from a fast running-process snapshot + `App Paths` registry fallback,
//! avoiding any per-frame disk/shell I/O during `WM_PAINT`.

use std::collections::HashMap;
use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use std::ptr::null_mut;

use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
use windows_sys::Win32::Graphics::Gdi::{
    BITMAPINFO, BITMAPINFOHEADER, CreateCompatibleDC, CreateDIBSection, DIB_RGB_COLORS, DeleteDC,
    DeleteObject, GdiFlush, SelectObject,
};
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
};
use windows_sys::Win32::System::Registry::{
    HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ, RegGetValueW,
};
use windows_sys::Win32::System::Threading::{
    OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
};
use windows_sys::Win32::UI::Shell::ExtractIconExW;
use windows_sys::Win32::UI::WindowsAndMessaging::{DI_NORMAL, DestroyIcon, DrawIconEx, HICON};

const MAX_CACHED_ICONS: usize = 64;

/// Premultiplied 32-bit ARGB bitmap for a crisp DPI-scaled application icon.
pub struct IconBitmap {
    pub width: i32,
    pub height: i32,
    pub pixels: Vec<u32>,
}

/// Bounded in-memory cache mapping lowercase exe basenames (`code.exe`) to rendered icons.
pub struct AppIconCache {
    icon_px: i32,
    icons: HashMap<String, Option<IconBitmap>>,
}

impl AppIconCache {
    pub fn new(icon_px: i32) -> Self {
        Self {
            icon_px: icon_px.clamp(12, 32),
            icons: HashMap::new(),
        }
    }

    /// Returns a cached real application icon for `exe_name`, resolving on first miss
    /// without eagerly opening every running process at popup startup (`NFR-01 <= 100 ms`).
    pub fn get(&mut self, exe_name: &str) -> Option<&IconBitmap> {
        let key = exe_name.trim().to_ascii_lowercase();
        if key.is_empty() {
            return None;
        }
        if !self.icons.contains_key(&key) {
            if self.icons.len() >= MAX_CACHED_ICONS {
                return None;
            }
            let full_path = lookup_app_path_registry(&key).or_else(|| find_running_exe_path(&key));
            let bmp = full_path
                .as_deref()
                .and_then(|p| extract_icon_bitmap(p, self.icon_px));
            self.icons.insert(key.clone(), bmp);
        }
        self.icons.get(&key).and_then(|v| v.as_ref())
    }
}

fn find_running_exe_path(exe_lower: &str) -> Option<String> {
    let snap = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
    if snap == INVALID_HANDLE_VALUE || snap.is_null() {
        return None;
    }
    let mut entry = PROCESSENTRY32W {
        dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32,
        ..Default::default()
    };
    let mut found = None;
    let mut ok = unsafe { Process32FirstW(snap, &raw mut entry) };
    while ok != 0 {
        let nul = entry
            .szExeFile
            .iter()
            .position(|&c| c == 0)
            .unwrap_or(entry.szExeFile.len());
        let name = String::from_utf16_lossy(&entry.szExeFile[..nul]).to_ascii_lowercase();
        if name == exe_lower
            && let Some(full) = query_process_path(entry.th32ProcessID)
        {
            found = Some(full);
            break;
        }
        ok = unsafe { Process32NextW(snap, &raw mut entry) };
    }
    unsafe { CloseHandle(snap) };
    found
}

/// Returns the lowercase `.exe` basename for a live process ID (`P2-02` terminal detection).
pub fn query_process_basename(pid: u32) -> Option<String> {
    let full = query_process_path(pid)?;
    full.rsplit(['\\', '/'])
        .next()
        .filter(|s| !s.is_empty())
        .map(|s| s.to_ascii_lowercase())
}

fn query_process_path(pid: u32) -> Option<String> {
    if pid == 0 {
        return None;
    }
    let proc = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if proc.is_null() {
        return None;
    }
    let mut buf = [0u16; 512];
    let mut len = buf.len() as u32;
    let ok = unsafe { QueryFullProcessImageNameW(proc, 0, buf.as_mut_ptr(), &raw mut len) };
    unsafe { CloseHandle(proc) };
    if ok == 0 || len == 0 {
        return None;
    }
    Some(String::from_utf16_lossy(&buf[..len as usize]))
}

fn lookup_app_path_registry(exe_lower: &str) -> Option<String> {
    let subkey = format!("Software\\Microsoft\\Windows\\CurrentVersion\\App Paths\\{exe_lower}");
    let wsub: Vec<u16> = OsStr::new(&subkey)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    for root in [HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE] {
        let mut buf = [0u16; 512];
        let mut bytes = (buf.len() * std::mem::size_of::<u16>()) as u32;
        let status = unsafe {
            RegGetValueW(
                root,
                wsub.as_ptr(),
                null_mut(),
                RRF_RT_REG_SZ,
                null_mut(),
                buf.as_mut_ptr().cast(),
                &raw mut bytes,
            )
        };
        if status == 0 && bytes > 2 {
            let chars = (bytes as usize / 2).saturating_sub(1);
            let path = String::from_utf16_lossy(&buf[..chars])
                .trim_matches('"')
                .to_owned();
            if !path.is_empty() {
                return Some(path);
            }
        }
    }
    None
}

fn extract_icon_bitmap(exe_path: &str, size: i32) -> Option<IconBitmap> {
    let wpath: Vec<u16> = OsStr::new(exe_path)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let mut small_icon: HICON = null_mut();
    let count = unsafe { ExtractIconExW(wpath.as_ptr(), 0, null_mut(), &raw mut small_icon, 1) };
    if count == 0 || small_icon.is_null() {
        return None;
    }
    let bmp = render_hicon_to_argb(small_icon, size);
    unsafe { DestroyIcon(small_icon) };
    bmp
}

fn render_hicon_to_argb(hicon: HICON, size: i32) -> Option<IconBitmap> {
    let info = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: size,
            biHeight: -size,
            biPlanes: 1,
            biBitCount: 32,
            ..Default::default()
        },
        ..Default::default()
    };
    let dc = unsafe { CreateCompatibleDC(null_mut()) };
    if dc.is_null() {
        return None;
    }
    let mut bits = null_mut();
    let dib = unsafe { CreateDIBSection(dc, &info, DIB_RGB_COLORS, &mut bits, null_mut(), 0) };
    if dib.is_null() || bits.is_null() {
        if !dib.is_null() {
            unsafe { DeleteObject(dib.cast()) };
        }
        unsafe { DeleteDC(dc) };
        return None;
    }
    let old = unsafe { SelectObject(dc, dib.cast()) };
    let total = (size * size) as usize;
    unsafe {
        std::slice::from_raw_parts_mut(bits.cast::<u32>(), total).fill(0);
        DrawIconEx(dc, 0, 0, hicon, size, size, 0, null_mut(), DI_NORMAL);
        GdiFlush();
    }
    let mut pixels = unsafe { std::slice::from_raw_parts(bits.cast::<u32>(), total) }.to_vec();
    unsafe {
        SelectObject(dc, old);
        DeleteObject(dib.cast());
        DeleteDC(dc);
    }

    // Legacy icons without an alpha channel leave alpha=0 on non-black pixels; promote to opaque.
    let has_alpha = pixels.iter().any(|&px| (px >> 24) != 0);
    if !has_alpha {
        for px in &mut pixels {
            if (*px & 0x00ff_ffff) != 0 {
                *px |= 0xff00_0000;
            }
        }
    }
    if pixels.iter().all(|&px| (px >> 24) == 0) {
        return None;
    }
    Some(IconBitmap {
        width: size,
        height: size,
        pixels,
    })
}
