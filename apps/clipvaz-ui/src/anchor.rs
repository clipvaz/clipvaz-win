//! 4-tier Windows 11 caret & focused input-field anchor resolver.
//! Cascade (matching Windows 11 `Win+V` / IME flyout behavior):
//! 1. `GetGUIThreadInfo` (`rcCaret` + `hwndCaret` -> `ClientToScreen`) — classic Win32 (<0.1 ms)
//! 2. UI Automation (`CUIAutomation8::GetFocusedElement`):
//!    2a. `IUIAutomationTextPattern2::GetCaretRange` -> `GetBoundingRectangles` (Chrome, Edge, VS Code, Terminal, WinUI)
//!    2b. `IUIAutomationElement::get_CurrentBoundingRectangle` (focused input field rect when caret range unavailable)
//! 3. Focused child HWND rect (`GetGUIThreadInfo::hwndFocus`)
//! 4. Mouse cursor (`GetCursorPos`) fallback
//!
//! Final coordinates are clamped strictly inside the target monitor's `rcWork`.

use std::ffi::c_void;
use std::ptr::null_mut;

use windows_sys::Win32::Foundation::{HWND, POINT, RECT};
use windows_sys::Win32::Graphics::Gdi::{
    ClientToScreen, GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromPoint,
};
use windows_sys::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx,
    CoUninitialize, SAFEARRAY,
};
use windows_sys::Win32::System::Ole::{
    SafeArrayAccessData, SafeArrayDestroy, SafeArrayGetLBound, SafeArrayGetUBound,
    SafeArrayUnaccessData,
};
use windows_sys::Win32::UI::Accessibility::{CUIAutomation8, UIA_TextPattern2Id};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    GUITHREADINFO, GetCursorPos, GetGUIThreadInfo, GetWindowRect, GetWindowThreadProcessId,
};
use windows_sys::core::{GUID, HRESULT};

// Exact COM IIDs from Windows SDK `UIAutomationClient.h`
const IID_IUIAUTOMATION: GUID = GUID::from_u128(0x30cbe57d_d9d0_452a_ab13_7ac5ac4825ee);
const IID_IUIAUTOMATION_TEXT_PATTERN2: GUID =
    GUID::from_u128(0x506a921a_fcc9_409f_b23b_37eb74106872);

// Exact COM vtable indices verified against Windows SDK 10.0.26100.0 `UIAutomationClient.h`
const SLOT_RELEASE: usize = 2;
const SLOT_UIA_GET_FOCUSED_ELEMENT: usize = 8;
const SLOT_ELEM_GET_CURRENT_PATTERN_AS: usize = 14;
const SLOT_ELEM_GET_CURRENT_BOUNDING_RECT: usize = 43;
const SLOT_TP2_GET_CARET_RANGE: usize = 10;
const SLOT_RANGE_GET_BOUNDING_RECTS: usize = 10;

/// Resolves the best screen `(x, y)` origin for a popup of size `(popup_w, popup_h)`
/// anchored to the active text caret / focused input field of `prior_hwnd`.
pub fn resolve_popup_origin(
    prior_hwnd: HWND,
    popup_w: i32,
    popup_h: i32,
    gap_px: i32,
) -> (i32, i32) {
    let anchor = caret_via_gui_thread_info(prior_hwnd)
        .or_else(caret_or_field_via_uia)
        .or_else(|| focused_child_rect(prior_hwnd))
        .unwrap_or_else(cursor_anchor_rect);

    let probe = POINT {
        x: anchor.left,
        y: anchor.top,
    };
    let work = monitor_work_area(probe, popup_w, popup_h);
    place_popup_near_anchor(anchor, popup_w, popup_h, gap_px, work)
}

/// Pure work-area-aware placement: prefers below the caret/input, flips above if near
/// the bottom edge, and clamps strictly inside `work`.
pub fn place_popup_near_anchor(
    anchor: RECT,
    popup_w: i32,
    popup_h: i32,
    gap_px: i32,
    work: RECT,
) -> (i32, i32) {
    let max_x = (work.right - popup_w).max(work.left);
    let max_y = (work.bottom - popup_h).max(work.top);

    let x = anchor.left.clamp(work.left, max_x);
    let below_y = anchor.bottom + gap_px;
    let y = if below_y + popup_h <= work.bottom {
        below_y.max(work.top)
    } else {
        let above_y = anchor.top - popup_h - gap_px;
        if above_y >= work.top {
            above_y
        } else {
            below_y.clamp(work.top, max_y)
        }
    };
    (x, y)
}

/// Tier 1: Classic Win32 system caret via `GetGUIThreadInfo`.
fn caret_via_gui_thread_info(prior_hwnd: HWND) -> Option<RECT> {
    if prior_hwnd.is_null() {
        return None;
    }
    let tid = unsafe { GetWindowThreadProcessId(prior_hwnd, null_mut()) };
    if tid == 0 {
        return None;
    }
    let mut gti = GUITHREADINFO {
        cbSize: std::mem::size_of::<GUITHREADINFO>() as u32,
        ..Default::default()
    };
    if unsafe { GetGUIThreadInfo(tid, &mut gti) } == 0 || gti.hwndCaret.is_null() {
        return None;
    }
    if gti.rcCaret.right <= gti.rcCaret.left && gti.rcCaret.bottom <= gti.rcCaret.top {
        return None;
    }
    let mut tl = POINT {
        x: gti.rcCaret.left,
        y: gti.rcCaret.top,
    };
    let mut br = POINT {
        x: gti.rcCaret.right,
        y: gti.rcCaret.bottom,
    };
    unsafe {
        if ClientToScreen(gti.hwndCaret, &mut tl) == 0
            || ClientToScreen(gti.hwndCaret, &mut br) == 0
        {
            return None;
        }
    }
    let h = (br.y - tl.y).max(16);
    Some(RECT {
        left: tl.x,
        top: tl.y,
        right: br.x.max(tl.x + 2),
        bottom: tl.y + h,
    })
}

/// Tier 2: UI Automation `GetFocusedElement` -> `TextPattern2::GetCaretRange` (2a)
/// or focused control `CurrentBoundingRectangle` (2b).
fn caret_or_field_via_uia() -> Option<RECT> {
    let hr_init = unsafe { CoInitializeEx(null_mut(), COINIT_APARTMENTTHREADED as u32) };
    let need_uninit = hr_init >= 0;

    let result = (|| -> Option<RECT> {
        let mut uia: *mut c_void = null_mut();
        let clsid = CUIAutomation8;
        let iid = IID_IUIAUTOMATION;
        let hr = unsafe {
            CoCreateInstance(
                &raw const clsid,
                null_mut(),
                CLSCTX_INPROC_SERVER,
                &raw const iid,
                &raw mut uia,
            )
        };
        if hr < 0 || uia.is_null() {
            return None;
        }
        let _uia_guard = ComGuard(uia);

        let mut elem: *mut c_void = null_mut();
        let get_focused: unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> HRESULT =
            unsafe { std::mem::transmute(vtable_fn(uia, SLOT_UIA_GET_FOCUSED_ELEMENT)) };
        if unsafe { get_focused(uia, &raw mut elem) } < 0 || elem.is_null() {
            return None;
        }
        let _elem_guard = ComGuard(elem);

        // Tier 2a: Exact text caret via IUIAutomationTextPattern2::GetCaretRange
        if let Some(caret_rc) = uia_text_pattern2_caret(elem) {
            return Some(caret_rc);
        }

        // Tier 2b: Focused input element bounding rect (only if reasonably sized, not fullscreen)
        let mut rc = RECT::default();
        let get_rect: unsafe extern "system" fn(*mut c_void, *mut RECT) -> HRESULT =
            unsafe { std::mem::transmute(vtable_fn(elem, SLOT_ELEM_GET_CURRENT_BOUNDING_RECT)) };
        if unsafe { get_rect(elem, &raw mut rc) } >= 0 {
            let w = rc.right - rc.left;
            let h = rc.bottom - rc.top;
            if w > 8 && h > 8 && h <= 160 && w <= 1600 {
                return Some(rc);
            }
        }
        None
    })();

    if need_uninit {
        unsafe { CoUninitialize() };
    }
    result
}

fn uia_text_pattern2_caret(elem: *mut c_void) -> Option<RECT> {
    let mut tp2: *mut c_void = null_mut();
    let get_pat: unsafe extern "system" fn(
        *mut c_void,
        i32,
        *const GUID,
        *mut *mut c_void,
    ) -> HRESULT =
        unsafe { std::mem::transmute(vtable_fn(elem, SLOT_ELEM_GET_CURRENT_PATTERN_AS)) };
    let iid_tp2 = IID_IUIAUTOMATION_TEXT_PATTERN2;
    let hr = unsafe { get_pat(elem, UIA_TextPattern2Id, &raw const iid_tp2, &raw mut tp2) };
    if hr < 0 || tp2.is_null() {
        return None;
    }
    let _tp2_guard = ComGuard(tp2);

    let mut is_active = 0i32;
    let mut range: *mut c_void = null_mut();
    let get_caret: unsafe extern "system" fn(*mut c_void, *mut i32, *mut *mut c_void) -> HRESULT =
        unsafe { std::mem::transmute(vtable_fn(tp2, SLOT_TP2_GET_CARET_RANGE)) };
    if unsafe { get_caret(tp2, &raw mut is_active, &raw mut range) } < 0 || range.is_null() {
        return None;
    }
    let _range_guard = ComGuard(range);

    let mut sa: *mut SAFEARRAY = null_mut();
    let get_rects: unsafe extern "system" fn(*mut c_void, *mut *mut SAFEARRAY) -> HRESULT =
        unsafe { std::mem::transmute(vtable_fn(range, SLOT_RANGE_GET_BOUNDING_RECTS)) };
    if unsafe { get_rects(range, &raw mut sa) } < 0 || sa.is_null() {
        return None;
    }

    unsafe {
        let mut lbound = 0i32;
        let mut ubound = -1i32;
        let bounds_ok = SafeArrayGetLBound(sa, 1, &raw mut lbound) >= 0
            && SafeArrayGetUBound(sa, 1, &raw mut ubound) >= 0;
        let count = if bounds_ok {
            (ubound - lbound + 1).max(0) as usize
        } else {
            0
        };
        let mut out = None;
        if count >= 4 {
            let mut data: *mut c_void = null_mut();
            if SafeArrayAccessData(sa, &raw mut data) >= 0 && !data.is_null() {
                let vals = std::slice::from_raw_parts(data.cast::<f64>(), count);
                let (x, y, w, h) = (vals[0], vals[1], vals[2], vals[3]);
                if x.is_finite() && y.is_finite() && h.is_finite() && (h > 0.0 || w > 0.0) {
                    let left = x.round() as i32;
                    let top = y.round() as i32;
                    let height = (h.round() as i32).max(16);
                    let width = (w.round() as i32).max(2);
                    out = Some(RECT {
                        left,
                        top,
                        right: left + width,
                        bottom: top + height,
                    });
                }
                let _ = SafeArrayUnaccessData(sa);
            }
        }
        let _ = SafeArrayDestroy(sa);
        out
    }
}

/// Returns the visual frame bounds of `hwnd` excluding invisible Windows 11 drop shadows,
/// falling back to `GetWindowRect` if DWM composition is unavailable.
pub(crate) fn get_extended_window_bounds(hwnd: HWND) -> Option<RECT> {
    if hwnd.is_null() {
        return None;
    }
    let mut rc = RECT::default();
    let hr = unsafe {
        windows_sys::Win32::Graphics::Dwm::DwmGetWindowAttribute(
            hwnd,
            windows_sys::Win32::Graphics::Dwm::DWMWA_EXTENDED_FRAME_BOUNDS as u32,
            (&raw mut rc).cast(),
            std::mem::size_of::<RECT>() as u32,
        )
    };
    if hr >= 0 && rc.right > rc.left && rc.bottom > rc.top {
        return Some(rc);
    }
    if unsafe { GetWindowRect(hwnd, &mut rc) } != 0 && rc.right > rc.left && rc.bottom > rc.top {
        Some(rc)
    } else {
        None
    }
}

/// Tier 3: Focused child control rect when distinct from the top-level window.
fn focused_child_rect(prior_hwnd: HWND) -> Option<RECT> {
    if prior_hwnd.is_null() {
        return None;
    }
    let tid = unsafe { GetWindowThreadProcessId(prior_hwnd, null_mut()) };
    if tid == 0 {
        return None;
    }
    let mut gti = GUITHREADINFO {
        cbSize: std::mem::size_of::<GUITHREADINFO>() as u32,
        ..Default::default()
    };
    if unsafe { GetGUIThreadInfo(tid, &mut gti) } == 0
        || gti.hwndFocus.is_null()
        || gti.hwndFocus == prior_hwnd
    {
        return None;
    }
    let rc = get_extended_window_bounds(gti.hwndFocus)?;
    let h = rc.bottom - rc.top;
    if h > 8 && h <= 160 { Some(rc) } else { None }
}

/// Tier 4: Mouse cursor fallback anchor.
fn cursor_anchor_rect() -> RECT {
    let mut pt = POINT::default();
    if unsafe { GetCursorPos(&mut pt) } != 0 {
        RECT {
            left: pt.x,
            top: pt.y,
            right: pt.x + 2,
            bottom: pt.y + 18,
        }
    } else {
        RECT {
            left: 120,
            top: 120,
            right: 122,
            bottom: 138,
        }
    }
}

fn monitor_work_area(pt: POINT, fallback_w: i32, fallback_h: i32) -> RECT {
    let mut mi = MONITORINFO {
        cbSize: std::mem::size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    unsafe {
        let mon = MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST);
        if !mon.is_null() && GetMonitorInfoW(mon, &mut mi) != 0 {
            return mi.rcWork;
        }
    }
    RECT {
        left: 0,
        top: 0,
        right: (pt.x + fallback_w + 64).max(1280),
        bottom: (pt.y + fallback_h + 64).max(720),
    }
}

unsafe fn vtable_fn(obj: *mut c_void, slot: usize) -> *const c_void {
    unsafe {
        let vtbl = *(obj.cast::<*const *const c_void>());
        *vtbl.add(slot)
    }
}

struct ComGuard(*mut c_void);
impl Drop for ComGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                let release: unsafe extern "system" fn(*mut c_void) -> u32 =
                    std::mem::transmute(vtable_fn(self.0, SLOT_RELEASE));
                release(self.0);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn place_popup_prefers_below_caret_and_flips_above_near_bottom() {
        let work = RECT {
            left: 0,
            top: 0,
            right: 1920,
            bottom: 1040,
        };
        let caret = RECT {
            left: 400,
            top: 200,
            right: 402,
            bottom: 220,
        };
        assert_eq!(
            place_popup_near_anchor(caret, 420, 412, 6, work),
            (400, 226)
        );

        // Near bottom edge: flips cleanly above caret.
        let low_caret = RECT {
            left: 1700,
            top: 900,
            right: 1702,
            bottom: 920,
        };
        assert_eq!(
            place_popup_near_anchor(low_caret, 420, 412, 6, work),
            (1500, 482)
        );
        assert!(get_extended_window_bounds(null_mut()).is_none());
    }
}
