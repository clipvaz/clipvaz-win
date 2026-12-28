//! Non-activating Fluent 2 floating mini selection action bar (`WS_EX_NOACTIVATE`) anchored
//! right above active text selections inside the preview panel (`EM_POSFROMCHAR`).

use std::cell::RefCell;
use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use std::ptr::{null, null_mut};

use clipvaz_core::selection_bar::{SelectionAction, SelectionActionId, resolve_selection_actions};
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Dwm::{
    DWMWA_USE_IMMERSIVE_DARK_MODE, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND,
    DwmSetWindowAttribute,
};
use windows_sys::Win32::Graphics::Gdi::{
    BeginPaint, CLEARTYPE_NATURAL_QUALITY, ClientToScreen, CreateFontW, DeleteObject, EndPaint,
    FW_NORMAL, FW_SEMIBOLD, HFONT, InvalidateRect, PAINTSTRUCT,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::Controls::WM_MOUSELEAVE;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent, VK_SHIFT,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, GWLP_USERDATA, GetClientRect,
    GetWindowLongPtrW, GetWindowRect, IDC_ARROW, LoadCursorW, RegisterClassW, SW_HIDE,
    SW_SHOWNOACTIVATE, SWP_NOACTIVATE, SWP_NOZORDER, SWP_SHOWWINDOW, SendMessageW,
    SetWindowLongPtrW, SetWindowPos, ShowWindow, WM_ERASEBKGND, WM_LBUTTONDOWN, WM_MOUSEACTIVATE,
    WM_MOUSEMOVE, WM_PAINT, WNDCLASSW, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
};

use crate::popup::WindowCtx;
use crate::popup_layout::rect_contains;
use crate::render::{Canvas, Palette};

const EM_POSFROMCHAR: u32 = 0x00D6;
const MA_NOACTIVATE: LRESULT = 3;

struct BarState {
    owner_cell: *const RefCell<WindowCtx>,
    dark: bool,
    dpi: i32,
    palette: Palette,
    selected_text: String,
    clip_id: u64,
    actions: Vec<SelectionAction>,
    btn_rects: Vec<RECT>,
    hovered: Option<usize>,
    tracking: bool,
    f_label: HFONT,
    f_icon: HFONT,
}

/// Owned non-activating floating mini toolbar anchored above active preview text selections.
pub(crate) struct SelectionBarHost {
    hwnd: HWND,
    state_ptr: *mut BarState,
    last_key: (u64, usize, usize),
}

impl SelectionBarHost {
    pub(crate) fn new(
        owner_hwnd: HWND,
        owner_cell: *const RefCell<WindowCtx>,
        dark: bool,
        dpi: i32,
        palette: Palette,
    ) -> Self {
        register_bar_class();
        let dip = |v: i32| (v * dpi + 48) / 96;
        let state = Box::new(BarState {
            owner_cell,
            dark,
            dpi,
            palette,
            selected_text: String::new(),
            clip_id: 0,
            actions: Vec::new(),
            btn_rects: Vec::new(),
            hovered: None,
            tracking: false,
            f_label: create_font("Segoe UI Variable Text", dip(11), FW_SEMIBOLD as i32),
            f_icon: create_font("Segoe Fluent Icons", dip(11), FW_NORMAL as i32),
        });
        let state_ptr = Box::into_raw(state);
        let cls = wide("ClipvazSelectionBarV1");
        let hinst = unsafe { GetModuleHandleW(null()) };
        let hwnd = unsafe {
            CreateWindowExW(
                WS_EX_NOACTIVATE | WS_EX_TOPMOST | WS_EX_TOOLWINDOW,
                cls.as_ptr(),
                cls.as_ptr(),
                WS_POPUP,
                0,
                0,
                10,
                10,
                owner_hwnd,
                null_mut(),
                hinst,
                null(),
            )
        };
        if !hwnd.is_null() {
            unsafe {
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, state_ptr as isize);
                let dark_val: i32 = i32::from(dark);
                let _ = DwmSetWindowAttribute(
                    hwnd,
                    DWMWA_USE_IMMERSIVE_DARK_MODE as u32,
                    (&dark_val as *const i32).cast(),
                    std::mem::size_of::<i32>() as u32,
                );
                let corner = DWMWCP_ROUND;
                let _ = DwmSetWindowAttribute(
                    hwnd,
                    DWMWA_WINDOW_CORNER_PREFERENCE as u32,
                    (&corner as *const i32).cast(),
                    std::mem::size_of::<i32>() as u32,
                );
            }
        }
        Self {
            hwnd,
            state_ptr,
            last_key: (0, 0, 0),
        }
    }

    pub(crate) fn hide(&mut self) {
        self.last_key = (0, 0, 0);
        if !self.hwnd.is_null() {
            unsafe { ShowWindow(self.hwnd, SW_HIDE) };
        }
    }

    /// Updates visibility, contextual buttons, and floating anchor position right above `sel_start`.
    pub(crate) fn sync(
        &mut self,
        edit_hwnd: HWND,
        clip_id: u64,
        range: (usize, usize),
        selected_text: &str,
        clip_is_sensitive: bool,
        palette: Palette,
    ) {
        let (sel_start, sel_end) = range;
        if self.hwnd.is_null() || self.state_ptr.is_null() || edit_hwnd.is_null() {
            return;
        }
        if sel_end <= sel_start || selected_text.trim().is_empty() {
            self.hide();
            return;
        }
        let key = (clip_id, sel_start, sel_end);
        if self.last_key == key {
            return;
        }
        let actions = resolve_selection_actions(selected_text, clip_is_sensitive);
        if actions.is_empty() {
            self.hide();
            return;
        }
        self.last_key = key;

        // Compute compact capsule width & button rects.
        let st = unsafe { &mut *self.state_ptr };
        st.palette = palette;
        st.clip_id = clip_id;
        st.selected_text = selected_text.to_owned();
        st.actions = actions;
        st.hovered = None;
        let dip = |v: i32| (v * st.dpi + 48) / 96;
        let pad_x = dip(4);
        let pad_y = dip(3);
        let btn_h = dip(22);
        let bar_h = btn_h + pad_y * 2;
        let mut cx = pad_x;
        st.btn_rects.clear();
        for act in &st.actions {
            let char_w = (act.label.chars().count() as i32 * dip(6)).max(dip(18));
            let bw = dip(22) + char_w + dip(6);
            st.btn_rects.push(RECT {
                left: cx,
                top: pad_y,
                right: cx + bw,
                bottom: pad_y + btn_h,
            });
            cx += bw + dip(2);
        }
        let bar_w = (cx + pad_x - dip(2)).max(dip(80));

        // Anchor cleanly right above selection start using `EM_POSFROMCHAR`, clamped to preview window.
        let packed = unsafe { SendMessageW(edit_hwnd, EM_POSFROMCHAR, sel_start, 0) } as u32;
        let mut pt = POINT {
            x: (packed & 0xFFFF) as i16 as i32,
            y: ((packed >> 16) & 0xFFFF) as i16 as i32,
        };
        unsafe { ClientToScreen(edit_hwnd, &mut pt) };
        let mut edit_rc = RECT::default();
        unsafe { GetWindowRect(edit_hwnd, &mut edit_rc) };
        let mut x =
            pt.x.clamp(edit_rc.left, (edit_rc.right - bar_w).max(edit_rc.left));
        let mut y = pt.y - bar_h - dip(6);
        if y < edit_rc.top - dip(24) {
            // Flip neatly below the first selected line if near the top edge.
            y = pt.y + dip(20);
        }
        x = x.max(8);
        y = y.max(8);

        unsafe {
            SetWindowPos(
                self.hwnd,
                null_mut(),
                x,
                y,
                bar_w,
                bar_h,
                SWP_NOACTIVATE | SWP_NOZORDER | SWP_SHOWWINDOW,
            );
            ShowWindow(self.hwnd, SW_SHOWNOACTIVATE);
            InvalidateRect(self.hwnd, null_mut(), 0);
        }
    }

    pub(crate) fn destroy(&mut self) {
        if !self.hwnd.is_null() {
            unsafe {
                SetWindowLongPtrW(self.hwnd, GWLP_USERDATA, 0);
                DestroyWindow(self.hwnd);
            }
            self.hwnd = null_mut();
        }
        if !self.state_ptr.is_null() {
            let boxed = unsafe { Box::from_raw(self.state_ptr) };
            unsafe {
                DeleteObject(boxed.f_label);
                DeleteObject(boxed.f_icon);
            }
            self.state_ptr = null_mut();
        }
    }
}

fn wide(s: &str) -> Vec<u16> {
    OsStr::new(s)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}

fn create_font(face: &str, px: i32, weight: i32) -> HFONT {
    let w = wide(face);
    unsafe {
        CreateFontW(
            -px,
            0,
            0,
            0,
            weight,
            0,
            0,
            0,
            1,
            0,
            0,
            CLEARTYPE_NATURAL_QUALITY,
            0,
            w.as_ptr(),
        )
    }
}

fn register_bar_class() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| unsafe {
        let hinst = GetModuleHandleW(null());
        let cls = wide("ClipvazSelectionBarV1");
        let wc = WNDCLASSW {
            lpfnWndProc: Some(selection_bar_wndproc),
            hInstance: hinst,
            hCursor: LoadCursorW(null_mut(), IDC_ARROW),
            lpszClassName: cls.as_ptr(),
            ..std::mem::zeroed()
        };
        RegisterClassW(&wc);
    });
}

fn paint_bar(hwnd: HWND, st: &BarState) {
    let mut ps = PAINTSTRUCT::default();
    let dst = unsafe { BeginPaint(hwnd, &mut ps) };
    if dst.is_null() {
        return;
    }
    let mut rc = RECT::default();
    unsafe { GetClientRect(hwnd, &mut rc) };
    let w = rc.right - rc.left;
    let h = rc.bottom - rc.top;
    let p = st.palette;
    let dip = |v: i32| (v * st.dpi + 48) / 96;
    let Some(mut canvas) = Canvas::new(dst, w, h, p.bg, st.dark, false) else {
        unsafe { EndPaint(hwnd, &ps) };
        return;
    };

    for (idx, (act, &br)) in st.actions.iter().zip(st.btn_rects.iter()).enumerate() {
        let hov = st.hovered == Some(idx);
        if hov {
            canvas.rounded_bordered_alpha(br, dip(5), p.accent, 64, p.accent, 170);
        } else if act.is_accent {
            canvas.rounded_bordered_alpha(br, dip(5), p.accent, 42, p.accent, 130);
        }
        let icon_c = if hov || act.is_accent {
            p.accent
        } else {
            p.muted
        };
        let text_c = if hov || act.is_accent {
            p.fg
        } else {
            p.secondary
        };
        canvas.text(
            st.f_icon,
            icon_c,
            RECT {
                left: br.left + dip(5),
                top: br.top,
                right: br.left + dip(18),
                bottom: br.bottom,
            },
            act.icon,
        );
        canvas.text(
            st.f_label,
            text_c,
            RECT {
                left: br.left + dip(19),
                top: br.top,
                right: br.right - dip(4),
                bottom: br.bottom,
            },
            &act.label,
        );
    }

    // Crisp 1px obsidian border
    canvas.fill_rect_alpha(
        RECT {
            left: 0,
            top: 0,
            right: w,
            bottom: 1,
        },
        p.outer_border,
        240,
    );
    canvas.fill_rect_alpha(
        RECT {
            left: 0,
            top: h - 1,
            right: w,
            bottom: h,
        },
        p.outer_border,
        240,
    );
    canvas.fill_rect_alpha(
        RECT {
            left: 0,
            top: 0,
            right: 1,
            bottom: h,
        },
        p.outer_border,
        240,
    );
    canvas.fill_rect_alpha(
        RECT {
            left: w - 1,
            top: 0,
            right: w,
            bottom: h,
        },
        p.outer_border,
        240,
    );

    canvas.blit(dst);
    unsafe { EndPaint(hwnd, &ps) };
}

unsafe extern "system" fn selection_bar_wndproc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut BarState };
    match msg {
        WM_MOUSEACTIVATE => return MA_NOACTIVATE,
        WM_ERASEBKGND => return 1,
        WM_PAINT if !ptr.is_null() => {
            let st = unsafe { &*ptr };
            paint_bar(hwnd, st);
            return 0;
        }
        WM_MOUSEMOVE if !ptr.is_null() => {
            let st = unsafe { &mut *ptr };
            let x = (lparam & 0xFFFF) as i16 as i32;
            let y = ((lparam >> 16) & 0xFFFF) as i16 as i32;
            if !st.tracking {
                let mut tme = TRACKMOUSEEVENT {
                    cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                    dwFlags: TME_LEAVE,
                    hwndTrack: hwnd,
                    dwHoverTime: 0,
                };
                unsafe { TrackMouseEvent(&mut tme) };
                st.tracking = true;
            }
            let next = st.btn_rects.iter().position(|&r| rect_contains(r, x, y));
            if st.hovered != next {
                st.hovered = next;
                unsafe { InvalidateRect(hwnd, null_mut(), 0) };
            }
            return 0;
        }
        WM_MOUSELEAVE if !ptr.is_null() => {
            let st = unsafe { &mut *ptr };
            st.tracking = false;
            if st.hovered.take().is_some() {
                unsafe { InvalidateRect(hwnd, null_mut(), 0) };
            }
            return 0;
        }
        WM_LBUTTONDOWN if !ptr.is_null() => {
            let st = unsafe { &*ptr };
            let x = (lparam & 0xFFFF) as i16 as i32;
            let y = ((lparam >> 16) & 0xFFFF) as i16 as i32;
            if let Some(idx) = st.btn_rects.iter().position(|&r| rect_contains(r, x, y))
                && let Some(act) = st.actions.get(idx)
                && !st.owner_cell.is_null()
            {
                let action_id = act.id.clone();
                let selected_text = st.selected_text.clone();
                let clip_id = st.clip_id;
                let owner_cell = st.owner_cell;
                let shift_down = unsafe { GetKeyState(i32::from(VK_SHIFT)) } < 0;
                unsafe { ShowWindow(hwnd, SW_HIDE) };
                dispatch_selection_action(
                    unsafe { &*owner_cell },
                    clip_id,
                    selected_text,
                    action_id,
                    shift_down,
                );
            }
            return 0;
        }
        _ => {}
    }
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

fn dispatch_selection_action(
    cell: &RefCell<WindowCtx>,
    clip_id: u64,
    selected_text: String,
    action: SelectionActionId,
    shift_down: bool,
) {
    use clipvaz_core::smart_content::{TransformOp, apply_transform};
    match action {
        SelectionActionId::Paste => {
            crate::popup_menus::paste_text_reentrant_safe(cell, selected_text);
        }
        SelectionActionId::Copy => {
            if shift_down {
                crate::popup_menus::paste_text_reentrant_safe(cell, selected_text);
            } else {
                crate::popup_menus::copy_text_only_reentrant_safe(cell, selected_text);
            }
        }
        SelectionActionId::PinSnippet => {
            let title_seed: String = selected_text
                .lines()
                .next()
                .unwrap_or("Snippet")
                .trim()
                .chars()
                .take(32)
                .collect();
            let mut ctx = cell.borrow_mut();
            ctx.in_menu = false;
            ctx.push_route(crate::view_router::Route::TemplateEditor(
                crate::view_router::TemplateFormState {
                    header_title: "Save as Template".to_owned(),
                    editing_id: None,
                    converting_clip_id: None,
                    title: title_seed,
                    shortcut: String::new(),
                    body: selected_text,
                    target_apps: Vec::new(),
                    is_global: false,
                    focus_body: false,
                    error: None,
                },
            ));
        }
        SelectionActionId::MaskCopy => {
            let masked = clipvaz_core::role_tools::mask_pii_text(&selected_text);
            crate::popup_menus::copy_text_only_reentrant_safe(cell, masked);
        }
        SelectionActionId::OpenUrl => {
            crate::popup_menus::execute_smart_chip_action_reentrant_safe(
                cell,
                crate::popup::ChipClickTarget::GrabValue {
                    value: selected_text,
                    secondary: clipvaz_core::smart_chips::ChipSecondaryAction::OpenUrl,
                },
                true,
            );
        }
        SelectionActionId::OpenWhatsApp => {
            crate::popup_menus::execute_smart_chip_action_reentrant_safe(
                cell,
                crate::popup::ChipClickTarget::GrabValue {
                    value: selected_text,
                    secondary: clipvaz_core::smart_chips::ChipSecondaryAction::OpenWhatsApp,
                },
                true,
            );
        }
        SelectionActionId::ShowQr => {
            let mut ctx = cell.borrow_mut();
            match crate::view_router::QrViewState::from_text_smart(selected_text) {
                Ok(qr) => ctx.push_route(crate::view_router::Route::QrView(qr)),
                Err(_) => {
                    ctx.state.notice = Some("Selected text is too long for a QR code".to_owned());
                    ctx.invalidate();
                }
            }
        }
        SelectionActionId::Translate => {
            crate::popup_menus::start_translate_clip_reentrant_safe(
                cell,
                clip_id,
                None,
                Some(selected_text),
            );
        }
        SelectionActionId::PasteComputed(val) => {
            if shift_down {
                crate::popup_menus::paste_text_reentrant_safe(cell, val);
            } else {
                crate::popup_menus::copy_text_only_reentrant_safe(cell, val);
            }
        }
        SelectionActionId::DecodeJwt => {
            if let Ok(decoded) = apply_transform(&selected_text, TransformOp::DecodeJwt) {
                crate::popup_menus::copy_text_only_reentrant_safe(cell, decoded);
            }
        }
        SelectionActionId::DecodeBase64 => {
            if let Ok(decoded) = apply_transform(&selected_text, TransformOp::DecodeBase64) {
                crate::popup_menus::copy_text_only_reentrant_safe(cell, decoded);
            }
        }
        SelectionActionId::FormatJson => {
            if let Ok(pretty) = apply_transform(&selected_text, TransformOp::FormatJsonPretty) {
                crate::popup_menus::copy_text_only_reentrant_safe(cell, pretty);
            }
        }
    }
}
