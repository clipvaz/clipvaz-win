//! Tear-Off Floating Sticker (`WS_POPUP | WS_EX_TOPMOST | WS_EX_TOOLWINDOW`).
//! Spawns as an independent lightweight window so it remains pinned on top
//! even after the main Clipvaz popup closes.

use std::cell::RefCell;
use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use std::path::Path;
use std::ptr::{null, null_mut};

use windows_sys::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Dwm::{DWMWA_WINDOW_CORNER_PREFERENCE, DwmSetWindowAttribute};
use windows_sys::Win32::Graphics::Gdi::{
    BeginPaint, CreateFontW, CreatePen, CreateSolidBrush, DT_CENTER, DT_END_ELLIPSIS, DT_LEFT,
    DT_SINGLELINE, DT_VCENTER, DeleteObject, DrawTextW, EndPaint, FillRect, GetStockObject, HBRUSH,
    HFONT, InvalidateRect, LineTo, MoveToEx, NULL_BRUSH, PAINTSTRUCT, PS_SOLID, RoundRect,
    SelectObject, SetBkColor, SetBkMode, SetTextColor, TRANSPARENT,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::HiDpi::GetDpiForWindow;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{SetFocus, VK_ESCAPE};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, ES_AUTOVSCROLL, ES_MULTILINE,
    ES_READONLY, GWLP_USERDATA, GetClientRect, GetCursorPos, GetMessageW, GetWindowLongPtrW,
    HTBOTTOM, HTBOTTOMLEFT, HTBOTTOMRIGHT, HTCAPTION, HTCLIENT, HTLEFT, HTRIGHT, HTTOP, HTTOPLEFT,
    HTTOPRIGHT, IDC_ARROW, KillTimer, LWA_ALPHA, LoadCursorW, MSG, MoveWindow, PostQuitMessage,
    RegisterClassExW, SW_SHOW, SetLayeredWindowAttributes, SetTimer, SetWindowLongPtrW, ShowWindow,
    TranslateMessage, WM_CLOSE, WM_CTLCOLOREDIT, WM_CTLCOLORSTATIC, WM_DESTROY, WM_KEYDOWN,
    WM_LBUTTONDOWN, WM_MOUSEMOVE, WM_NCCALCSIZE, WM_NCHITTEST, WM_PAINT, WM_SIZE, WM_TIMER,
    WNDCLASSEXW, WS_CHILD, WS_EX_LAYERED, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP, WS_VISIBLE,
};

use crate::popup_chrome::is_dark_theme;

const HEADER_H_DIP: i32 = 34;
const PAD_DIP: i32 = 10;
const COPIED_TIMER_ID: usize = 1;

struct StickerState {
    title: String,
    body: String,
    editable: bool,
    dark: bool,
    dpi: u32,
    edit_hwnd: HWND,
    bg_brush: HBRUSH,
    font_title: HFONT,
    font_body: HFONT,
    copy_rect: RECT,
    close_rect: RECT,
    hover_copy: bool,
    hover_close: bool,
    copied_flash: bool,
}

impl StickerState {
    fn dip(&self, v: i32) -> i32 {
        (v * self.dpi as i32 + 48) / 96
    }

    fn layout_controls(&mut self, hwnd: HWND) {
        let mut rc = RECT {
            left: 0,
            top: 0,
            right: 0,
            bottom: 0,
        };
        unsafe { GetClientRect(hwnd, &mut rc) };
        let w = rc.right - rc.left;
        let h = rc.bottom - rc.top;
        let hdr = self.dip(HEADER_H_DIP);
        let btn_h = self.dip(22);
        let btn_y = (hdr - btn_h) / 2;
        let close_w = self.dip(24);
        let copy_w = self.dip(if self.editable { 62 } else { 48 });
        let pad = self.dip(8);

        self.close_rect = RECT {
            left: w - pad - close_w,
            top: btn_y,
            right: w - pad,
            bottom: btn_y + btn_h,
        };
        self.copy_rect = RECT {
            left: self.close_rect.left - self.dip(6) - copy_w,
            top: btn_y,
            right: self.close_rect.left - self.dip(6),
            bottom: btn_y + btn_h,
        };

        if !self.edit_hwnd.is_null() {
            let body_pad = self.dip(PAD_DIP);
            let ew = (w - body_pad * 2).max(20);
            let eh = (h - hdr - body_pad * 2).max(20);
            unsafe {
                MoveWindow(self.edit_hwnd, body_pad, hdr + body_pad, ew, eh, 1);
            }
        }
    }
}

fn to_wide(s: &str) -> Vec<u16> {
    OsStr::new(s)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}

fn rgb(r: u8, g: u8, b: u8) -> COLORREF {
    u32::from(r) | (u32::from(g) << 8) | (u32::from(b) << 16)
}

fn pt_in_rect(rc: RECT, x: i32, y: i32) -> bool {
    x >= rc.left && x < rc.right && y >= rc.top && y < rc.bottom
}

fn copy_text_to_clipboard(hwnd: HWND, text: &str) -> bool {
    crate::win_clipboard::write_unicode(hwnd, text)
}

const MAX_STICKER_PAYLOAD_BYTES: u64 = 1024 * 1024;

static STICKER_TMP_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

fn spawn_detached_payload(flag: &str, prefix: &str, title: &str, body: &str) -> Result<(), String> {
    use std::io::Write;

    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    let seq = STICKER_TMP_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let tmp_path = std::env::temp_dir().join(format!(
        "{prefix}_{}_{}_{}.txt",
        std::process::id(),
        stamp,
        seq
    ));
    let clean_title: String = title
        .lines()
        .next()
        .unwrap_or("Sticker")
        .trim()
        .chars()
        .take(40)
        .collect();
    let payload = format!("{clean_title}\n{body}");
    {
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp_path)
            .map_err(|e| e.to_string())?;
        if let Err(e) = f.write_all(payload.as_bytes()) {
            drop(f);
            let _ = std::fs::remove_file(&tmp_path);
            return Err(e.to_string());
        }
    }
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    if let Err(e) = std::process::Command::new(exe)
        .arg(flag)
        .arg(&tmp_path)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
    {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(e.to_string());
    }
    Ok(())
}

fn is_valid_sticker_payload_path(path: &Path) -> bool {
    let Ok(meta) = std::fs::symlink_metadata(path) else {
        return false;
    };
    if meta.file_type().is_symlink() || !meta.is_file() || meta.len() > MAX_STICKER_PAYLOAD_BYTES {
        return false;
    }
    let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
        return false;
    };
    let prefix_ok = name.starts_with("clipvaz_sticker_") || name.starts_with("clipvaz_note_");
    if !prefix_ok || !name.ends_with(".txt") {
        return false;
    }
    let (Ok(canon_path), Ok(canon_tmp)) = (
        std::fs::canonicalize(path),
        std::fs::canonicalize(std::env::temp_dir()),
    ) else {
        return false;
    };
    canon_path.parent() == Some(canon_tmp.as_path())
}

/// Spawns a detached `clipvaz-ui --sticker <temp_file>` process so the floating sticker
/// stays alive even after the main Clipvaz popup closes.
pub fn spawn_sticker_process(title: &str, body: &str) -> Result<(), String> {
    spawn_detached_payload("--sticker", "clipvaz_sticker", title, body)
}

/// Spawns a detached editable floating note window (`clipvaz-ui --note <temp_file>`)
/// with a `Save` button that saves the note straight to clipboard & Clipvaz history.
pub fn spawn_floating_note_process(seed: &str) -> Result<(), String> {
    spawn_detached_payload("--note", "clipvaz_note", "Floating Note", seed)
}

/// Entrypoint for `clipvaz-ui --sticker <payload_file>` or `--note <payload_file>`.
pub fn run_sticker_from_file(path: &Path, editable: bool) -> Result<(), String> {
    if !is_valid_sticker_payload_path(path) {
        return Err("Invalid sticker payload path".to_owned());
    }
    let raw = std::fs::read_to_string(path).map_err(|e| e.to_string())?;
    let _ = std::fs::remove_file(path);
    let (title, body) = match raw.split_once('\n') {
        Some((t, b)) => (t.trim().to_owned(), b.to_owned()),
        None => (
            if editable {
                "Floating Note".to_owned()
            } else {
                "Note".to_owned()
            },
            raw,
        ),
    };
    let display_title = if title.is_empty() {
        "Floating Note".to_owned()
    } else {
        title
    };
    run_sticker_window(display_title, body, editable)
}

fn run_sticker_window(title: String, body: String, editable: bool) -> Result<(), String> {
    let hinstance = unsafe { GetModuleHandleW(null()) };
    let class_name = to_wide("ClipvazFloatingStickerWnd");

    let wc = WNDCLASSEXW {
        cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
        style: 0,
        lpfnWndProc: Some(sticker_wnd_proc),
        cbClsExtra: 0,
        cbWndExtra: 0,
        hInstance: hinstance,
        hIcon: null_mut(),
        hCursor: unsafe { LoadCursorW(null_mut(), IDC_ARROW) },
        hbrBackground: null_mut(),
        lpszMenuName: null(),
        lpszClassName: class_name.as_ptr(),
        hIconSm: null_mut(),
    };
    unsafe { RegisterClassExW(&wc) };

    let mut cur = POINT { x: 240, y: 180 };
    unsafe { GetCursorPos(&mut cur) };
    let win_w = if editable { 360 } else { 320 };
    let win_h = if editable { 260 } else { 190 };
    let x = (cur.x - win_w / 2).max(24);
    let y = (cur.y - 24).max(24);

    let wtitle = to_wide(&title);
    let hwnd = unsafe {
        CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_LAYERED,
            class_name.as_ptr(),
            wtitle.as_ptr(),
            WS_POPUP | WS_VISIBLE,
            x,
            y,
            win_w,
            win_h,
            null_mut(),
            null_mut(),
            hinstance,
            null_mut(),
        )
    };
    if hwnd.is_null() {
        return Err("CreateWindowExW failed for sticker".to_owned());
    }

    let dark = is_dark_theme();
    let dpi = unsafe { GetDpiForWindow(hwnd) }.max(96);
    let bg_color = if dark {
        rgb(38, 41, 48)
    } else {
        rgb(248, 249, 252)
    };
    let bg_brush = unsafe { CreateSolidBrush(bg_color) };

    let font_name = to_wide("Segoe UI Variable Text");
    let font_title = unsafe {
        CreateFontW(
            -((12 * dpi as i32 + 48) / 96),
            0,
            0,
            0,
            600,
            0,
            0,
            0,
            1,
            0,
            0,
            5,
            0,
            font_name.as_ptr(),
        )
    };
    let font_body = unsafe {
        CreateFontW(
            -((13 * dpi as i32 + 48) / 96),
            0,
            0,
            0,
            400,
            0,
            0,
            0,
            1,
            0,
            0,
            5,
            0,
            font_name.as_ptr(),
        )
    };

    let crlf_body = body.replace("\r\n", "\n").replace('\n', "\r\n");
    let wbody = to_wide(&crlf_body);
    let edit_style = if editable {
        WS_CHILD
            | WS_VISIBLE
            | (ES_MULTILINE as u32)
            | (ES_AUTOVSCROLL as u32)
            | (windows_sys::Win32::UI::WindowsAndMessaging::ES_WANTRETURN as u32)
    } else {
        WS_CHILD
            | WS_VISIBLE
            | (ES_MULTILINE as u32)
            | (ES_READONLY as u32)
            | (ES_AUTOVSCROLL as u32)
    };
    let edit_hwnd = unsafe {
        CreateWindowExW(
            0,
            crate::rich_edit::window_class(),
            wbody.as_ptr(),
            edit_style,
            10,
            44,
            300,
            136,
            hwnd,
            null_mut(),
            hinstance,
            null_mut(),
        )
    };
    if !edit_hwnd.is_null() {
        let fg_hex = if dark { 0xF2F4F8u32 } else { 0x1A1D24u32 };
        let bg_hex = if dark { 0x262930u32 } else { 0xF8F9FCu32 };
        crate::rich_edit::configure(edit_hwnd, bg_hex, fg_hex, font_body);
    }

    let corner_pref: u32 = 2; // DWMWCP_ROUND
    unsafe {
        DwmSetWindowAttribute(
            hwnd,
            DWMWA_WINDOW_CORNER_PREFERENCE as u32,
            (&raw const corner_pref).cast(),
            std::mem::size_of::<u32>() as u32,
        );
        SetLayeredWindowAttributes(hwnd, 0, 242, LWA_ALPHA);
    }

    let state = Box::new(RefCell::new(StickerState {
        title,
        body,
        editable,
        dark,
        dpi,
        edit_hwnd,
        bg_brush,
        font_title,
        font_body,
        copy_rect: RECT {
            left: 0,
            top: 0,
            right: 0,
            bottom: 0,
        },
        close_rect: RECT {
            left: 0,
            top: 0,
            right: 0,
            bottom: 0,
        },
        hover_copy: false,
        hover_close: false,
        copied_flash: false,
    }));
    state.borrow_mut().layout_controls(hwnd);
    let ptr = Box::into_raw(state);
    unsafe {
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, ptr as isize);
        ShowWindow(hwnd, SW_SHOW);
        SetFocus(if editable && !edit_hwnd.is_null() {
            edit_hwnd
        } else {
            hwnd
        });
    }

    let mut msg: MSG = unsafe { std::mem::zeroed() };
    while unsafe { GetMessageW(&mut msg, null_mut(), 0, 0) } > 0 {
        if msg.message == WM_KEYDOWN && msg.wParam as u16 == VK_ESCAPE {
            unsafe { DestroyWindow(hwnd) };
            continue;
        }
        unsafe {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }

    unsafe {
        let boxed = Box::from_raw(ptr);
        let st = boxed.borrow();
        if !st.bg_brush.is_null() {
            DeleteObject(st.bg_brush as _);
        }
        if !st.font_title.is_null() {
            DeleteObject(st.font_title as _);
        }
        if !st.font_body.is_null() {
            DeleteObject(st.font_body as _);
        }
    }
    Ok(())
}

unsafe extern "system" fn sticker_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *const RefCell<StickerState>;
    if ptr.is_null() {
        return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
    }
    let cell = unsafe { &*ptr };

    match msg {
        WM_NCCALCSIZE => 0,
        WM_SIZE => {
            if let Ok(mut st) = cell.try_borrow_mut() {
                st.layout_controls(hwnd);
            }
            unsafe { InvalidateRect(hwnd, null(), 0) };
            0
        }
        WM_NCHITTEST => {
            let mut pt = POINT {
                x: (lparam & 0xFFFF) as i16 as i32,
                y: ((lparam >> 16) & 0xFFFF) as i16 as i32,
            };
            let mut wr = RECT {
                left: 0,
                top: 0,
                right: 0,
                bottom: 0,
            };
            unsafe {
                windows_sys::Win32::UI::WindowsAndMessaging::GetWindowRect(hwnd, &mut wr);
            }
            let border = 6;
            let left = pt.x - wr.left < border;
            let right = wr.right - pt.x < border;
            let top = pt.y - wr.top < border;
            let bottom = wr.bottom - pt.y < border;
            if top && left {
                return HTTOPLEFT as LRESULT;
            }
            if top && right {
                return HTTOPRIGHT as LRESULT;
            }
            if bottom && left {
                return HTBOTTOMLEFT as LRESULT;
            }
            if bottom && right {
                return HTBOTTOMRIGHT as LRESULT;
            }
            if left {
                return HTLEFT as LRESULT;
            }
            if right {
                return HTRIGHT as LRESULT;
            }
            if top {
                return HTTOP as LRESULT;
            }
            if bottom {
                return HTBOTTOM as LRESULT;
            }
            pt.x -= wr.left;
            pt.y -= wr.top;
            if let Ok(st) = cell.try_borrow() {
                let hdr = st.dip(HEADER_H_DIP);
                if pt.y < hdr
                    && !pt_in_rect(st.copy_rect, pt.x, pt.y)
                    && !pt_in_rect(st.close_rect, pt.x, pt.y)
                {
                    return HTCAPTION as LRESULT;
                }
            }
            HTCLIENT as LRESULT
        }
        WM_MOUSEMOVE => {
            let x = (lparam & 0xFFFF) as i16 as i32;
            let y = ((lparam >> 16) & 0xFFFF) as i16 as i32;
            if let Ok(mut st) = cell.try_borrow_mut() {
                let hc = pt_in_rect(st.copy_rect, x, y);
                let hx = pt_in_rect(st.close_rect, x, y);
                if hc != st.hover_copy || hx != st.hover_close {
                    st.hover_copy = hc;
                    st.hover_close = hx;
                    unsafe { InvalidateRect(hwnd, null(), 0) };
                }
            }
            0
        }
        WM_LBUTTONDOWN => {
            let x = (lparam & 0xFFFF) as i16 as i32;
            let y = ((lparam >> 16) & 0xFFFF) as i16 as i32;
            let mut should_close = false;
            let mut copy_body: Option<String> = None;
            if let Ok(st) = cell.try_borrow() {
                if pt_in_rect(st.close_rect, x, y) {
                    should_close = true;
                } else if pt_in_rect(st.copy_rect, x, y) {
                    copy_body = Some(if st.editable && !st.edit_hwnd.is_null() {
                        crate::popup_chrome::read_window_text(st.edit_hwnd).replace("\r\n", "\n")
                    } else {
                        st.body.clone()
                    });
                }
            }
            if should_close {
                unsafe { DestroyWindow(hwnd) };
            } else if let Some(text) = copy_body
                && !text.is_empty()
                && copy_text_to_clipboard(hwnd, &text)
                && let Ok(mut st) = cell.try_borrow_mut()
            {
                st.body = text;
                st.copied_flash = true;
                unsafe {
                    SetTimer(hwnd, COPIED_TIMER_ID, 1100, None);
                    InvalidateRect(hwnd, null(), 0);
                }
            }
            0
        }
        WM_TIMER if wparam == COPIED_TIMER_ID => {
            unsafe { KillTimer(hwnd, COPIED_TIMER_ID) };
            if let Ok(mut st) = cell.try_borrow_mut() {
                st.copied_flash = false;
            }
            unsafe { InvalidateRect(hwnd, null(), 0) };
            0
        }
        WM_CTLCOLORSTATIC | WM_CTLCOLOREDIT => {
            let hdc = wparam as windows_sys::Win32::Graphics::Gdi::HDC;
            if let Ok(st) = cell.try_borrow() {
                let fg = if st.dark {
                    rgb(242, 244, 248)
                } else {
                    rgb(26, 29, 36)
                };
                let bg = if st.dark {
                    rgb(38, 41, 48)
                } else {
                    rgb(248, 249, 252)
                };
                unsafe {
                    SetTextColor(hdc, fg);
                    SetBkColor(hdc, bg);
                }
                return st.bg_brush as LRESULT;
            }
            0
        }
        WM_PAINT => {
            let mut ps: PAINTSTRUCT = unsafe { std::mem::zeroed() };
            let hdc = unsafe { BeginPaint(hwnd, &mut ps) };
            let mut rc = RECT {
                left: 0,
                top: 0,
                right: 0,
                bottom: 0,
            };
            unsafe { GetClientRect(hwnd, &mut rc) };
            if let Ok(st) = cell.try_borrow() {
                let hdr_h = st.dip(HEADER_H_DIP);
                let hdr_bg = if st.dark {
                    rgb(32, 35, 42)
                } else {
                    rgb(238, 241, 246)
                };
                let border_col = if st.dark {
                    rgb(62, 68, 82)
                } else {
                    rgb(206, 212, 222)
                };
                let fg = if st.dark {
                    rgb(235, 238, 245)
                } else {
                    rgb(24, 28, 36)
                };
                let accent = rgb(16, 185, 129);

                unsafe {
                    FillRect(hdc, &rc, st.bg_brush);
                    let hdr_rc = RECT {
                        left: 0,
                        top: 0,
                        right: rc.right,
                        bottom: hdr_h,
                    };
                    let hbr = CreateSolidBrush(hdr_bg);
                    FillRect(hdc, &hdr_rc, hbr);
                    DeleteObject(hbr as _);

                    // Header divider + outer border
                    let pen = CreatePen(PS_SOLID, 1, border_col);
                    let old_pen = SelectObject(hdc, pen as _);
                    let old_br = SelectObject(hdc, GetStockObject(NULL_BRUSH));
                    MoveToEx(hdc, 0, hdr_h, null_mut());
                    LineTo(hdc, rc.right, hdr_h);
                    RoundRect(hdc, 0, 0, rc.right, rc.bottom, 10, 10);
                    SelectObject(hdc, old_br);
                    SelectObject(hdc, old_pen);
                    DeleteObject(pen as _);

                    // Title
                    SetBkMode(hdc, TRANSPARENT as i32);
                    SelectObject(hdc, st.font_title as _);
                    SetTextColor(hdc, if st.copied_flash { accent } else { fg });
                    let mut title_rc = RECT {
                        left: st.dip(10),
                        top: 0,
                        right: st.copy_rect.left - st.dip(6),
                        bottom: hdr_h,
                    };
                    let lbl = if st.copied_flash {
                        if st.editable {
                            "Saved to clipboard"
                        } else {
                            "Copied to clipboard"
                        }
                    } else {
                        &st.title
                    };
                    let mut wlbl = to_wide(lbl);
                    DrawTextW(
                        hdc,
                        wlbl.as_mut_ptr(),
                        (wlbl.len().saturating_sub(1)) as i32,
                        &mut title_rc,
                        DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS,
                    );

                    // Copy button
                    let copy_bg = if st.hover_copy {
                        if st.dark {
                            rgb(48, 54, 66)
                        } else {
                            rgb(220, 226, 236)
                        }
                    } else if st.dark {
                        rgb(38, 42, 52)
                    } else {
                        rgb(228, 233, 242)
                    };
                    let cbr = CreateSolidBrush(copy_bg);
                    let cpen = CreatePen(PS_SOLID, 1, border_col);
                    let op = SelectObject(hdc, cpen as _);
                    let ob = SelectObject(hdc, cbr as _);
                    RoundRect(
                        hdc,
                        st.copy_rect.left,
                        st.copy_rect.top,
                        st.copy_rect.right,
                        st.copy_rect.bottom,
                        6,
                        6,
                    );
                    SelectObject(hdc, ob);
                    SelectObject(hdc, op);
                    DeleteObject(cbr as _);
                    DeleteObject(cpen as _);
                    SetTextColor(hdc, fg);
                    let mut crc = st.copy_rect;
                    let btn_lbl = if st.editable { "Save" } else { "Copy" };
                    let mut wcopy = to_wide(btn_lbl);
                    DrawTextW(
                        hdc,
                        wcopy.as_mut_ptr(),
                        btn_lbl.len() as i32,
                        &mut crc,
                        DT_CENTER | DT_VCENTER | DT_SINGLELINE,
                    );

                    // Close button
                    if st.hover_close {
                        let xbr = CreateSolidBrush(rgb(185, 58, 58));
                        let xpen = CreatePen(PS_SOLID, 1, rgb(185, 58, 58));
                        let op2 = SelectObject(hdc, xpen as _);
                        let ob2 = SelectObject(hdc, xbr as _);
                        RoundRect(
                            hdc,
                            st.close_rect.left,
                            st.close_rect.top,
                            st.close_rect.right,
                            st.close_rect.bottom,
                            6,
                            6,
                        );
                        SelectObject(hdc, ob2);
                        SelectObject(hdc, op2);
                        DeleteObject(xbr as _);
                        DeleteObject(xpen as _);
                    }
                    SetTextColor(
                        hdc,
                        if st.hover_close {
                            rgb(255, 255, 255)
                        } else {
                            fg
                        },
                    );
                    let mut xrc = st.close_rect;
                    let mut wx = to_wide("\u{00D7}");
                    DrawTextW(
                        hdc,
                        wx.as_mut_ptr(),
                        1,
                        &mut xrc,
                        DT_CENTER | DT_VCENTER | DT_SINGLELINE,
                    );
                }
            }
            unsafe { EndPaint(hwnd, &ps) };
            0
        }
        WM_CLOSE => {
            unsafe { DestroyWindow(hwnd) };
            0
        }
        WM_DESTROY => {
            unsafe { PostQuitMessage(0) };
            0
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn valid_sticker_payload_path_enforces_temp_containment_and_prefix() {
        let ok_path = std::env::temp_dir().join(format!(
            "clipvaz_sticker_test_{}_{}.txt",
            std::process::id(),
            STICKER_TMP_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        std::fs::write(&ok_path, "Title\nBody").unwrap();
        assert!(is_valid_sticker_payload_path(&ok_path));
        let _ = std::fs::remove_file(&ok_path);

        let bad_prefix = std::env::temp_dir().join(format!("other_{}.txt", std::process::id()));
        std::fs::write(&bad_prefix, "x").unwrap();
        assert!(!is_valid_sticker_payload_path(&bad_prefix));
        let _ = std::fs::remove_file(&bad_prefix);

        let sub_dir = std::env::temp_dir().join(format!("clipvaz_sub_{}", std::process::id()));
        let _ = std::fs::create_dir_all(&sub_dir);
        let nested = sub_dir.join("clipvaz_sticker_nested.txt");
        std::fs::write(&nested, "x").unwrap();
        assert!(!is_valid_sticker_payload_path(&nested));
        let _ = std::fs::remove_dir_all(&sub_dir);
    }
}
