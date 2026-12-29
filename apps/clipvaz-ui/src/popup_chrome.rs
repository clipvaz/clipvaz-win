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
    CreateSolidBrush, DeleteObject, FillRect, GetDC, GetMonitorInfoW, HBRUSH, HDC, InvalidateRect,
    MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromWindow, ReleaseDC, SetBkColor, SetTextColor,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RegGetValueW};
use windows_sys::Win32::UI::Accessibility::{HCF_HIGHCONTRASTON, HIGHCONTRASTW};
use windows_sys::Win32::UI::Controls::MARGINS;
use windows_sys::Win32::UI::HiDpi::GetDpiForWindow;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, GWLP_USERDATA, GetClientRect, GetCursorPos,
    GetParent, GetWindowLongPtrW, GetWindowRect, GetWindowTextLengthW, GetWindowTextW,
    RegisterClassW, SPI_GETHIGHCONTRAST, SW_HIDE, SW_SHOWNOACTIVATE, SWP_FRAMECHANGED,
    SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, SendMessageW, SetWindowLongPtrW,
    SetWindowPos, ShowWindow, SystemParametersInfoW, WM_COMMAND, WM_CTLCOLOREDIT,
    WM_CTLCOLORSTATIC, WM_ERASEBKGND, WM_SIZE, WNDCLASSW, WS_CLIPCHILDREN, WS_EX_NOACTIVATE,
    WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
};
use windows_sys::core::w;

use crate::render::{Canvas, Fonts, Palette};

const EM_GETSEL: u32 = 0x00B0;
/// `DWMERR_COMPOSITIONDISABLED` returned during RDP/display reconfiguration/GPU reset.
#[cfg(test)]
const DWMERR_COMPOSITIONDISABLED: i32 = 0x8026_3001_u32 as i32;

/// Returns `true` only when both DWM backdrop calls succeed (catches `0x80263001` and errors).
pub(crate) const fn is_dwm_backdrop_hr_ok(ext_hr: i32, attr_hr: i32) -> bool {
    ext_hr >= 0 && attr_hr >= 0
}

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
    let ext_hr = unsafe { DwmExtendFrameIntoClientArea(hwnd, &margins) };
    let attr_hr = unsafe {
        DwmSetWindowAttribute(
            hwnd,
            DWMWA_SYSTEMBACKDROP_TYPE as u32,
            (&raw const backdrop).cast(),
            std::mem::size_of::<i32>() as u32,
        )
    };
    if !is_dwm_backdrop_hr_ok(ext_hr, attr_hr) {
        apply_solid_rounded_chrome(hwnd, dark);
        return false;
    }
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
    true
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

struct FieldHostState {
    owner_hwnd: HWND,
    child_hwnd: HWND,
    bg_brush: HBRUSH,
    bg_rgb: u32,
    fg_rgb: u32,
}

/// Solid opaque owned `WS_POPUP` host (no `MARGINS(-1)` DWM Acrylic) that wraps a native
/// `RICHEDIT50W` input field so Windows 11 DWM never composites it as a zero-alpha gray slab.
/// Forwards `WM_COMMAND` back to `owner_hwnd` so existing `EN_CHANGE`/focus handlers stay intact.
pub struct FieldHost {
    pub hwnd: HWND,
    state_ptr: *mut FieldHostState,
}

impl FieldHost {
    pub fn new(owner_hwnd: HWND, bg_rgb: u32, fg_rgb: u32) -> Option<Self> {
        register_field_host_class();
        let hinst = unsafe { GetModuleHandleW(null_mut()) };
        let brush = unsafe { CreateSolidBrush(rgb_to_colorref(bg_rgb)) };
        let state = Box::new(FieldHostState {
            owner_hwnd,
            child_hwnd: null_mut(),
            bg_brush: brush,
            bg_rgb,
            fg_rgb,
        });
        let state_ptr = Box::into_raw(state);
        let hwnd = unsafe {
            CreateWindowExW(
                WS_EX_TOPMOST | WS_EX_TOOLWINDOW,
                w!("ClipvazFieldHostV1"),
                w!(""),
                WS_POPUP | WS_CLIPCHILDREN,
                0,
                0,
                10,
                10,
                owner_hwnd,
                null_mut(),
                hinst,
                null_mut(),
            )
        };
        if hwnd.is_null() {
            unsafe {
                let boxed = Box::from_raw(state_ptr);
                if !boxed.bg_brush.is_null() {
                    DeleteObject(boxed.bg_brush.cast());
                }
            }
            return None;
        }
        unsafe { SetWindowLongPtrW(hwnd, GWLP_USERDATA, state_ptr as isize) };
        Some(Self { hwnd, state_ptr })
    }

    pub fn set_child(&mut self, child_hwnd: HWND) {
        if !self.state_ptr.is_null() {
            unsafe { (*self.state_ptr).child_hwnd = child_hwnd };
        }
    }

    pub fn set_theme(&mut self, bg_rgb: u32, fg_rgb: u32) {
        if self.state_ptr.is_null() {
            return;
        }
        let st = unsafe { &mut *self.state_ptr };
        if st.bg_rgb != bg_rgb {
            if !st.bg_brush.is_null() {
                unsafe { DeleteObject(st.bg_brush.cast()) };
            }
            st.bg_brush = unsafe { CreateSolidBrush(rgb_to_colorref(bg_rgb)) };
            st.bg_rgb = bg_rgb;
        }
        st.fg_rgb = fg_rgb;
        if !self.hwnd.is_null() {
            unsafe { InvalidateRect(self.hwnd, null_mut(), 1) };
        }
    }

    pub fn place_in_owner(&self, owner_hwnd: HWND, rc: RECT) {
        if self.hwnd.is_null() {
            return;
        }
        let w = (rc.right - rc.left).max(1);
        let h = (rc.bottom - rc.top).max(1);
        let mut pt = POINT {
            x: rc.left,
            y: rc.top,
        };
        unsafe {
            windows_sys::Win32::Graphics::Gdi::ClientToScreen(owner_hwnd, &mut pt);
            SetWindowPos(
                self.hwnd,
                null_mut(),
                pt.x,
                pt.y,
                w,
                h,
                SWP_NOZORDER | SWP_NOACTIVATE,
            );
            ShowWindow(self.hwnd, SW_SHOWNOACTIVATE);
            if !self.state_ptr.is_null() && !(*self.state_ptr).child_hwnd.is_null() {
                windows_sys::Win32::UI::WindowsAndMessaging::MoveWindow(
                    (*self.state_ptr).child_hwnd,
                    0,
                    0,
                    w,
                    h,
                    1,
                );
            }
        }
    }

    pub fn hide(&self) {
        if !self.hwnd.is_null() {
            unsafe { ShowWindow(self.hwnd, SW_HIDE) };
        }
    }

    pub fn matches(&self, other: HWND) -> bool {
        !other.is_null() && other == self.hwnd
    }
}

impl Drop for FieldHost {
    fn drop(&mut self) {
        if !self.hwnd.is_null() {
            unsafe {
                SetWindowLongPtrW(self.hwnd, GWLP_USERDATA, 0);
                DestroyWindow(self.hwnd);
            }
            self.hwnd = null_mut();
        }
        if !self.state_ptr.is_null() {
            unsafe {
                let boxed = Box::from_raw(self.state_ptr);
                if !boxed.bg_brush.is_null() {
                    DeleteObject(boxed.bg_brush.cast());
                }
            }
            self.state_ptr = null_mut();
        }
    }
}

fn register_field_host_class() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| unsafe {
        let hinst = GetModuleHandleW(null_mut());
        let wc = WNDCLASSW {
            lpfnWndProc: Some(field_host_wndproc),
            hInstance: hinst,
            lpszClassName: w!("ClipvazFieldHostV1"),
            ..std::mem::zeroed()
        };
        RegisterClassW(&wc);
    });
}

/// Non-activating floating `@mention` autocomplete dropdown rendered **on top** of
/// `subview_body_host` so it is never obscured by the native `RICHEDIT50W` editor.
struct MentionPopupState {
    owner_hwnd: HWND,
    dark: bool,
    dpi: i32,
    palette: Palette,
    items: Vec<clipvaz_core::template::MentionItem>,
    start_u16: i32,
    end_u16: i32,
    row_rects: Vec<RECT>,
    hovered: Option<usize>,
}

pub struct MentionPopup {
    pub hwnd: HWND,
    state_ptr: *mut MentionPopupState,
}

pub const WM_APP_MENTION_PICK: u32 = 0x8000 + 49;

impl MentionPopup {
    pub fn new(owner_hwnd: HWND, dark: bool, dpi: i32, palette: Palette) -> Option<Self> {
        register_mention_popup_class();
        let hinst = unsafe { GetModuleHandleW(null_mut()) };
        let state = Box::new(MentionPopupState {
            owner_hwnd,
            dark,
            dpi,
            palette,
            items: Vec::new(),
            start_u16: 0,
            end_u16: 0,
            row_rects: Vec::new(),
            hovered: Some(0),
        });
        let state_ptr = Box::into_raw(state);
        let hwnd = unsafe {
            CreateWindowExW(
                WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
                w!("ClipvazMentionPopupV1"),
                w!(""),
                WS_POPUP,
                0,
                0,
                10,
                10,
                owner_hwnd,
                null_mut(),
                hinst,
                null_mut(),
            )
        };
        if hwnd.is_null() {
            unsafe {
                let _ = Box::from_raw(state_ptr);
            }
            return None;
        }
        unsafe {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, state_ptr as isize);
            let corner = DWMWCP_ROUND;
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWA_WINDOW_CORNER_PREFERENCE as u32,
                (&raw const corner).cast(),
                std::mem::size_of::<i32>() as u32,
            );
        }
        Some(Self { hwnd, state_ptr })
    }

    pub fn show(
        &mut self,
        anchor_owner_rc: RECT,
        dark: bool,
        dpi: i32,
        palette: Palette,
        m: &clipvaz_core::template::MentionMatch,
    ) {
        if self.hwnd.is_null() || self.state_ptr.is_null() || m.items.is_empty() {
            self.hide();
            return;
        }
        let st = unsafe { &mut *self.state_ptr };
        st.dark = dark;
        st.dpi = dpi;
        st.palette = palette;
        st.items = m.items.clone();
        st.start_u16 = m.start_utf16 as i32;
        st.end_u16 = m.end_utf16 as i32;
        st.hovered = Some(0);
        let dip = |v: i32| (v * dpi + 48) / 96;
        let row_h = dip(26);
        let visible = st.items.len().min(7);
        let w = (anchor_owner_rc.right - anchor_owner_rc.left).clamp(dip(240), dip(380));
        let h = visible as i32 * row_h + dip(8);
        st.row_rects.clear();
        for i in 0..visible {
            let y = dip(4) + i as i32 * row_h;
            st.row_rects.push(RECT {
                left: dip(4),
                top: y,
                right: w - dip(4),
                bottom: y + row_h - dip(2),
            });
        }
        let mut pt = POINT {
            x: anchor_owner_rc.left + dip(6),
            y: anchor_owner_rc.bottom - h - dip(6),
        };
        if pt.y < anchor_owner_rc.top + dip(4) {
            pt.y = anchor_owner_rc.top + dip(4);
        }
        let hwnd_topmost = -1isize as HWND;
        unsafe {
            windows_sys::Win32::Graphics::Gdi::ClientToScreen(st.owner_hwnd, &mut pt);
            SetWindowPos(
                self.hwnd,
                hwnd_topmost,
                pt.x,
                pt.y,
                w,
                h,
                SWP_NOACTIVATE | windows_sys::Win32::UI::WindowsAndMessaging::SWP_SHOWWINDOW,
            );
            ShowWindow(self.hwnd, SW_SHOWNOACTIVATE);
            InvalidateRect(self.hwnd, null_mut(), 0);
        }
    }

    pub fn hide(&mut self) {
        if !self.hwnd.is_null() {
            unsafe { ShowWindow(self.hwnd, SW_HIDE) };
        }
        if !self.state_ptr.is_null() {
            unsafe {
                (*self.state_ptr).items.clear();
                (*self.state_ptr).hovered = None;
            }
        }
    }

    pub fn is_visible(&self) -> bool {
        !self.hwnd.is_null()
            && !self.state_ptr.is_null()
            && unsafe { !(*self.state_ptr).items.is_empty() }
    }

    pub fn selected_token(&self) -> Option<(i32, i32, String)> {
        if self.state_ptr.is_null() {
            return None;
        }
        let st = unsafe { &*self.state_ptr };
        let idx = st.hovered.unwrap_or(0);
        let item = st.items.get(idx)?;
        Some((st.start_u16, st.end_u16, item.token.clone()))
    }

    pub fn move_selection(&mut self, delta: i32) {
        if self.state_ptr.is_null() {
            return;
        }
        let st = unsafe { &mut *self.state_ptr };
        let len = st.items.len().min(7) as i32;
        if len <= 0 {
            return;
        }
        let cur = st.hovered.unwrap_or(0) as i32;
        st.hovered = Some((cur + delta).rem_euclid(len) as usize);
        if !self.hwnd.is_null() {
            unsafe { InvalidateRect(self.hwnd, null_mut(), 0) };
        }
    }

    pub fn item_at(&self, idx: usize) -> Option<(i32, i32, String)> {
        if self.state_ptr.is_null() {
            return None;
        }
        let st = unsafe { &*self.state_ptr };
        let item = st.items.get(idx)?;
        Some((st.start_u16, st.end_u16, item.token.clone()))
    }

    pub fn matches(&self, other: HWND) -> bool {
        !other.is_null() && other == self.hwnd
    }
}

impl Drop for MentionPopup {
    fn drop(&mut self) {
        if !self.hwnd.is_null() {
            unsafe {
                SetWindowLongPtrW(self.hwnd, GWLP_USERDATA, 0);
                DestroyWindow(self.hwnd);
            }
            self.hwnd = null_mut();
        }
        if !self.state_ptr.is_null() {
            unsafe {
                let _ = Box::from_raw(self.state_ptr);
            }
            self.state_ptr = null_mut();
        }
    }
}

fn register_mention_popup_class() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| unsafe {
        let hinst = GetModuleHandleW(null_mut());
        let wc = WNDCLASSW {
            lpfnWndProc: Some(mention_popup_wndproc),
            hInstance: hinst,
            hCursor: windows_sys::Win32::UI::WindowsAndMessaging::LoadCursorW(
                null_mut(),
                windows_sys::Win32::UI::WindowsAndMessaging::IDC_ARROW,
            ),
            lpszClassName: w!("ClipvazMentionPopupV1"),
            ..std::mem::zeroed()
        };
        RegisterClassW(&wc);
    });
}

unsafe extern "system" fn mention_popup_wndproc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> windows_sys::Win32::Foundation::LRESULT {
    use windows_sys::Win32::Graphics::Gdi::{BeginPaint, EndPaint, PAINTSTRUCT};
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        WM_LBUTTONDOWN, WM_MOUSEACTIVATE, WM_MOUSEMOVE, WM_PAINT,
    };
    const MA_NOACTIVATE: windows_sys::Win32::Foundation::LRESULT = 3;
    let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut MentionPopupState };
    match msg {
        WM_MOUSEACTIVATE => return MA_NOACTIVATE,
        WM_ERASEBKGND => return 1,
        WM_PAINT if !ptr.is_null() => {
            let st = unsafe { &*ptr };
            let mut ps = PAINTSTRUCT::default();
            let dst = unsafe { BeginPaint(hwnd, &mut ps) };
            if !dst.is_null() {
                let mut rc = RECT::default();
                unsafe { GetClientRect(hwnd, &mut rc) };
                let w = rc.right - rc.left;
                let h = rc.bottom - rc.top;
                let dip = |v: i32| (v * st.dpi + 48) / 96;
                let bg = if st.dark { 0x1D2026 } else { 0xFFFFFF };
                if let Some(mut canvas) = Canvas::new(dst, w, h, bg, st.dark, false) {
                    let fonts = Fonts::new(dip);
                    let p = st.palette;
                    canvas.rounded_bordered(
                        RECT {
                            left: 0,
                            top: 0,
                            right: w,
                            bottom: h,
                        },
                        dip(7),
                        bg,
                        p.accent,
                    );
                    for (i, (item, &rrc)) in st.items.iter().zip(st.row_rects.iter()).enumerate() {
                        if st.hovered == Some(i) {
                            canvas.rounded_rect_alpha(rrc, dip(5), p.accent, 42);
                        }
                        let tok_w = dip(128).min((w * 48) / 100);
                        canvas.text(
                            fonts.mono_small,
                            p.accent,
                            RECT {
                                left: rrc.left + dip(8),
                                top: rrc.top,
                                right: rrc.left + tok_w,
                                bottom: rrc.bottom,
                            },
                            &item.token,
                        );
                        canvas.text(
                            fonts.micro,
                            p.muted,
                            RECT {
                                left: rrc.left + tok_w + dip(6),
                                top: rrc.top,
                                right: rrc.right - dip(8),
                                bottom: rrc.bottom,
                            },
                            &item.description,
                        );
                    }
                    canvas.blit(dst);
                }
                unsafe { EndPaint(hwnd, &ps) };
            }
            return 0;
        }
        WM_MOUSEMOVE if !ptr.is_null() => {
            let st = unsafe { &mut *ptr };
            let x = (lparam & 0xFFFF) as i16 as i32;
            let y = ((lparam >> 16) & 0xFFFF) as i16 as i32;
            let next = st
                .row_rects
                .iter()
                .position(|&r| crate::popup_layout::rect_contains(r, x, y));
            if st.hovered != next {
                st.hovered = next;
                unsafe { InvalidateRect(hwnd, null_mut(), 0) };
            }
            return 0;
        }
        WM_LBUTTONDOWN if !ptr.is_null() => {
            let st = unsafe { &*ptr };
            let x = (lparam & 0xFFFF) as i16 as i32;
            let y = ((lparam >> 16) & 0xFFFF) as i16 as i32;
            if let Some(idx) = st
                .row_rects
                .iter()
                .position(|&r| crate::popup_layout::rect_contains(r, x, y))
            {
                unsafe {
                    windows_sys::Win32::UI::WindowsAndMessaging::PostMessageW(
                        st.owner_hwnd,
                        WM_APP_MENTION_PICK,
                        idx,
                        0,
                    );
                }
            }
            return 0;
        }
        _ => {}
    }
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

unsafe extern "system" fn field_host_wndproc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> windows_sys::Win32::Foundation::LRESULT {
    let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut FieldHostState };
    if !ptr.is_null() {
        let st = unsafe { &*ptr };
        match msg {
            WM_ERASEBKGND => {
                let hdc = wparam as HDC;
                if !hdc.is_null() && !st.bg_brush.is_null() {
                    let mut rc = RECT::default();
                    unsafe {
                        GetClientRect(hwnd, &mut rc);
                        FillRect(hdc, &rc, st.bg_brush);
                    }
                    return 1;
                }
            }
            WM_CTLCOLOREDIT | WM_CTLCOLORSTATIC => {
                let hdc = wparam as HDC;
                if !hdc.is_null() && !st.bg_brush.is_null() {
                    unsafe {
                        SetTextColor(hdc, rgb_to_colorref(st.fg_rgb));
                        SetBkColor(hdc, rgb_to_colorref(st.bg_rgb));
                    }
                    return st.bg_brush as windows_sys::Win32::Foundation::LRESULT;
                }
            }
            WM_COMMAND => {
                if !st.owner_hwnd.is_null() {
                    return unsafe { SendMessageW(st.owner_hwnd, WM_COMMAND, wparam, lparam) };
                }
            }
            WM_SIZE if !st.child_hwnd.is_null() => {
                let w = (lparam & 0xFFFF) as i32;
                let h = ((lparam >> 16) & 0xFFFF) as i32;
                unsafe {
                    windows_sys::Win32::UI::WindowsAndMessaging::MoveWindow(
                        st.child_hwnd,
                        0,
                        0,
                        w.max(1),
                        h.max(1),
                        1,
                    );
                }
                return 0;
            }
            _ => {}
        }
    }
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dwm_backdrop_hr_check_rejects_composition_disabled_and_errors() {
        assert!(is_dwm_backdrop_hr_ok(0, 0));
        assert!(!is_dwm_backdrop_hr_ok(DWMERR_COMPOSITIONDISABLED, 0));
        assert!(!is_dwm_backdrop_hr_ok(0, DWMERR_COMPOSITIONDISABLED));
        assert!(!is_dwm_backdrop_hr_ok(-1, 0));
    }
}
