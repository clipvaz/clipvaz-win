//! Win32 DWM Acrylic chrome, theme/accent queries, non-focus recovery toast,
//! and stateless HWND inspection helpers for `clipvaz-ui`.

use std::ptr::null_mut;

use windows_sys::Win32::Foundation::{HWND, LPARAM, POINT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Dwm::{
    DWMSBT_TRANSIENTWINDOW, DWMWA_CLOAK, DWMWA_SYSTEMBACKDROP_TYPE, DWMWA_USE_IMMERSIVE_DARK_MODE,
    DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND, DwmExtendFrameIntoClientArea,
    DwmSetWindowAttribute,
};
use windows_sys::Win32::Graphics::Gdi::{
    GetDC, GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromWindow, ReleaseDC,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RegGetValueW};
use windows_sys::Win32::UI::Accessibility::{HCF_HIGHCONTRASTON, HIGHCONTRASTW};
use windows_sys::Win32::UI::Controls::MARGINS;
use windows_sys::Win32::UI::HiDpi::GetDpiForWindow;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DestroyWindow, GetCursorPos, GetParent, GetWindowRect, GetWindowTextLengthW,
    GetWindowTextW, SPI_GETHIGHCONTRAST, SW_SHOWNOACTIVATE, SWP_FRAMECHANGED, SWP_NOACTIVATE,
    SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, SendMessageW, SetWindowPos, ShowWindow,
    SystemParametersInfoW, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
};
use windows_sys::core::w;

use crate::render::{Canvas, Fonts, Palette};

const EM_GETSEL: u32 = 0x00B0;

pub const fn rgb_to_colorref(hex: u32) -> u32 {
    ((hex & 0xff) << 16) | (hex & 0x0000_ff00) | ((hex >> 16) & 0xff)
}

pub fn cursor_in_window(hwnd: HWND) -> bool {
    if hwnd.is_null() {
        return false;
    }
    let mut pt = POINT::default();
    let mut rc = RECT::default();
    if unsafe { GetCursorPos(&mut pt) } == 0 || unsafe { GetWindowRect(hwnd, &mut rc) } == 0 {
        return false;
    }
    pt.x >= rc.left && pt.x <= rc.right && pt.y >= rc.top && pt.y <= rc.bottom
}

pub fn is_owned_preview(other: HWND, preview_hwnd: HWND, preview_edit_hwnd: HWND) -> bool {
    if other.is_null() {
        return false;
    }
    if other == preview_hwnd || other == preview_edit_hwnd {
        return true;
    }
    let parent = unsafe { GetParent(other) };
    !parent.is_null() && parent == preview_hwnd
}

pub fn set_dwm_cloak(hwnd: HWND, cloak: bool) {
    let val: i32 = i32::from(cloak);
    unsafe {
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_CLOAK as u32,
            (&raw const val).cast(),
            std::mem::size_of::<i32>() as u32,
        );
    }
}

pub fn apply_solid_rounded_chrome(hwnd: HWND, dark: bool) {
    let dark_val: i32 = i32::from(dark);
    let corner = DWMWCP_ROUND;
    unsafe {
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_USE_IMMERSIVE_DARK_MODE as u32,
            (&raw const dark_val).cast(),
            std::mem::size_of::<i32>() as u32,
        );
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_WINDOW_CORNER_PREFERENCE as u32,
            (&raw const corner).cast(),
            std::mem::size_of::<i32>() as u32,
        );
        SetWindowPos(
            hwnd,
            null_mut(),
            0,
            0,
            0,
            0,
            SWP_FRAMECHANGED | SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
        );
    }
}

pub fn apply_window_chrome(hwnd: HWND, dark: bool) -> bool {
    let dark_val: i32 = i32::from(dark);
    let corner = DWMWCP_ROUND;
    unsafe {
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_USE_IMMERSIVE_DARK_MODE as u32,
            (&raw const dark_val).cast(),
            std::mem::size_of::<i32>() as u32,
        );
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_WINDOW_CORNER_PREFERENCE as u32,
            (&raw const corner).cast(),
            std::mem::size_of::<i32>() as u32,
        );
    }
    if !transparency_allowed() {
        return false;
    }
    let margins = MARGINS {
        cxLeftWidth: -1,
        cxRightWidth: -1,
        cyTopHeight: -1,
        cyBottomHeight: -1,
    };
    let backdrop = DWMSBT_TRANSIENTWINDOW;
    let ext_ok = unsafe { DwmExtendFrameIntoClientArea(hwnd, &margins) } == 0;
    let attr_ok = unsafe {
        DwmSetWindowAttribute(
            hwnd,
            DWMWA_SYSTEMBACKDROP_TYPE as u32,
            (&raw const backdrop).cast(),
            std::mem::size_of::<i32>() as u32,
        )
    } == 0;
    unsafe {
        SetWindowPos(
            hwnd,
            null_mut(),
            0,
            0,
            0,
            0,
            SWP_FRAMECHANGED | SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER,
        );
    }
    ext_ok && attr_ok
}

pub fn transparency_allowed() -> bool {
    let mut contrast = HIGHCONTRASTW {
        cbSize: std::mem::size_of::<HIGHCONTRASTW>() as u32,
        ..Default::default()
    };
    let ok = unsafe {
        SystemParametersInfoW(
            SPI_GETHIGHCONTRAST,
            contrast.cbSize,
            (&raw mut contrast).cast(),
            0,
        )
    };
    if ok == 0 || (contrast.dwFlags & HCF_HIGHCONTRASTON) != 0 {
        return false;
    }
    personalization_dword(w!("EnableTransparency")) == Some(1)
}

pub fn is_dark_theme() -> bool {
    personalization_dword(w!("AppsUseLightTheme")) == Some(0)
}

pub fn read_windows_accent_rgb() -> Option<u32> {
    let abgr = reg_dword(w!("Software\\Microsoft\\Windows\\DWM"), w!("AccentColor"))?;
    let r = abgr & 0xff;
    let g = (abgr >> 8) & 0xff;
    let b = (abgr >> 16) & 0xff;
    Some((r << 16) | (g << 8) | b)
}

fn personalization_dword(name: *const u16) -> Option<u32> {
    reg_dword(
        w!("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize"),
        name,
    )
}

fn reg_dword(subkey: *const u16, name: *const u16) -> Option<u32> {
    let mut val = 0u32;
    let mut size = std::mem::size_of::<u32>() as u32;
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            subkey,
            name,
            RRF_RT_REG_DWORD,
            null_mut(),
            (&raw mut val).cast(),
            &mut size,
        )
    };
    (status == 0).then_some(val)
}

pub fn read_window_text(hwnd: HWND) -> String {
    if hwnd.is_null() {
        return String::new();
    }
    let len = unsafe { GetWindowTextLengthW(hwnd) };
    if len <= 0 {
        return String::new();
    }
    let mut buf = vec![0u16; (len as usize) + 1];
    let copied = unsafe { GetWindowTextW(hwnd, buf.as_mut_ptr(), buf.len() as i32) };
    String::from_utf16_lossy(&buf[..copied.max(0) as usize])
}

pub fn read_edit_selection(hwnd: HWND, max_len: usize) -> (usize, usize) {
    if hwnd.is_null() {
        return (0, 0);
    }
    let mut start = 0u32;
    let mut end = 0u32;
    unsafe {
        SendMessageW(
            hwnd,
            EM_GETSEL,
            (&raw mut start) as WPARAM,
            (&raw mut end) as LPARAM,
        );
    }
    let a = (start as usize).min(max_len);
    let b = (end as usize).min(max_len);
    if a <= b { (a, b) } else { (b, a) }
}

/// Shows a brief non-focus-stealing Fluent 2 recovery toast (`AC-07.4`, `NEG-13`, `NEG-21`)
/// at the bottom-right work area so the user knows the clip was copied without losing focus.
pub fn show_non_focus_toast(owner_hwnd: HWND, text: &str) {
    let hinstance = unsafe { GetModuleHandleW(null_mut()) };
    let dpi = unsafe { GetDpiForWindow(owner_hwnd) as i32 }.max(96);
    let scale = |v: i32| (v * dpi + 48) / 96;
    let w = scale(252);
    let h = scale(38);
    let mut mi = MONITORINFO {
        cbSize: std::mem::size_of::<MONITORINFO>() as u32,
        ..unsafe { std::mem::zeroed() }
    };
    let mon = unsafe { MonitorFromWindow(owner_hwnd, MONITOR_DEFAULTTONEAREST) };
    let (x, y) = if unsafe { GetMonitorInfoW(mon, &mut mi) } != 0 {
        (
            mi.rcWork.right - w - scale(16),
            mi.rcWork.bottom - h - scale(16),
        )
    } else {
        (scale(32), scale(32))
    };
    let dark = is_dark_theme();
    let mut palette = Palette::for_theme(dark);
    if let Some(accent) = read_windows_accent_rgb() {
        palette.accent = accent;
    }
    let fonts = Fonts::new(scale);
    let toast_hwnd = unsafe {
        CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
            w!("STATIC"),
            w!("Clipvaz Notice"),
            WS_POPUP,
            x,
            y,
            w,
            h,
            null_mut(),
            null_mut(),
            hinstance,
            null_mut(),
        )
    };
    if toast_hwnd.is_null() {
        return;
    }
    apply_solid_rounded_chrome(toast_hwnd, dark);
    unsafe { ShowWindow(toast_hwnd, SW_SHOWNOACTIVATE) };
    let hdc = unsafe { GetDC(toast_hwnd) };
    if !hdc.is_null() {
        if let Some(mut canvas) = Canvas::new(hdc, w, h, palette.bg, dark, false) {
            let full = RECT {
                left: 0,
                top: 0,
                right: w,
                bottom: h,
            };
            canvas.rounded_bordered(full, scale(8), palette.bg, palette.accent);
            canvas.text_centered(fonts.small, palette.fg, full, text);
            canvas.blit(hdc);
        }
        unsafe { ReleaseDC(toast_hwnd, hdc) };
    }
    std::thread::sleep(std::time::Duration::from_millis(1_800));
    unsafe { DestroyWindow(toast_hwnd) };
}
