//! Side preview popover window host, smart-card dock renderer, and convert/OCR orchestration.
//! Cohesive sibling modules own shell/media probes (`preview_shell`), inline find/chips
//! (`preview_toolbar`), inspectors (`preview_inspectors`), dock plan (`preview_dock`),
//! and surface precedence (`preview_model`).

use std::cell::RefCell;
use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use std::ptr::null_mut;

use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{
    BeginPaint, EndPaint, HDC, InvalidateRect, PAINTSTRUCT, SetBkColor, SetTextColor,
};
use windows_sys::Win32::UI::Controls::WM_MOUSELEAVE;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    DefWindowProcW, GWLP_USERDATA, GetClientRect, GetWindowLongPtrW, GetWindowRect, HTCLIENT,
    KillTimer, PostMessageW, SetTimer, WM_ACTIVATE, WM_CLOSE, WM_COMMAND, WM_CTLCOLOREDIT,
    WM_CTLCOLORSTATIC, WM_ERASEBKGND, WM_MOUSEMOVE, WM_NCACTIVATE, WM_NCCALCSIZE, WM_NCHITTEST,
    WM_PAINT,
};

use crate::media_preview::{
    PreviewMediaKind, audio_controls_rects, format_media_time_ms, scrub_ms_for_x,
    video_play_pill_rect,
};
use crate::popup::{
    EN_CHANGE, MEDIA_TICK_TIMER_ID, PREVIEW_ANIM_TIMER_ID, PREVIEW_CARD_TICK_TIMER_ID,
    PREVIEW_EDIT_ID, PREVIEW_FOOTER_DIP, PREVIEW_LEAVE_DELAY_MS, PREVIEW_LEAVE_TIMER_ID, WindowCtx,
};
use crate::popup_chrome::{is_owned_preview, read_window_text, rgb_to_colorref};
use crate::popup_paint::{
    draw_label_with_chevron, paint_code_fmt_pills, paint_rich_doc, preview_code_fmt_pill_rects,
    preview_mode_pill_rects, preview_scratchpad_pill_rects,
};
use crate::render::{Canvas, contrast_ink};

use crate::preview_inspectors::{
    apply_color_slider_x, copy_color_string_to_clipboard, handle_color_inspector_action,
    handle_link_card_action, paint_batch_inspector, paint_sensitive_safe_hero,
};
use crate::preview_shell::{invoke_sh_open_with, lookup_media_meta_cached};
use crate::preview_toolbar::{
    compute_preview_chips_bar_height, paint_inline_find_bar, paint_preview_chips_topbar,
};

fn annotate_toolbar_rects(img_rc: RECT, dip: impl Fn(i32) -> i32) -> ([RECT; 6], [RECT; 5]) {
    let h = dip(22);
    let avail = (img_rc.right - img_rc.left - dip(12)).max(dip(120));
    let mut gap = dip(3);
    let mut pill_w = dip(38);
    let mut dot_sz = dip(14);
    let mut dot_gap = dip(5);
    let mut sep = dip(8);
    let base_total = pill_w * 6 + gap * 5 + sep + dot_sz * 5 + dot_gap * 4;
    if base_total > avail && base_total > 0 {
        let scale = |v: i32, min_v: i32| ((v * avail) / base_total).max(min_v);
        gap = scale(gap, 1);
        dot_gap = scale(dot_gap, 1);
        sep = scale(sep, 3);
        pill_w = scale(pill_w, 16);
        dot_sz = scale(dot_sz, 8);
        let overflow = (pill_w * 6 + gap * 5 + sep + dot_sz * 5 + dot_gap * 4) - avail;
        if overflow > 0 {
            pill_w = (pill_w - (overflow + 5) / 6).max(12);
        }
    }
    let total = pill_w * 6 + gap * 5 + sep + dot_sz * 5 + dot_gap * 4;
    let cx = (img_rc.left + img_rc.right) / 2;
    let mut x = (cx - total / 2).max(img_rc.left + dip(6));
    let top = img_rc.top + dip(8);
    let mut tools = [RECT::default(); 6];
    for r in &mut tools {
        *r = RECT {
            left: x,
            top,
            right: x + pill_w,
            bottom: top + h,
        };
        x += pill_w + gap;
    }
    x = x - gap + sep;
    let dot_top = top + (h - dot_sz) / 2;
    let mut dots = [RECT::default(); 5];
    for d in &mut dots {
        *d = RECT {
            left: x,
            top: dot_top,
            right: x + dot_sz,
            bottom: dot_top + dot_sz,
        };
        x += dot_sz + dot_gap;
    }
    (tools, dots)
}

/// Computes `(prev_rc, next_rc)` rects for the compact multi-file stepper `‹ 1/5 ›` in the footer.
fn file_stepper_rects(
    right_edge: i32,
    footer_top: i32,
    h: i32,
    dip: impl Fn(i32) -> i32,
) -> (RECT, RECT, RECT) {
    let bw = dip(18);
    let lbl_w = dip(36);
    let top = footer_top + dip(4);
    let bot = h - dip(4);
    let next_rc = RECT {
        left: right_edge - bw,
        top,
        right: right_edge,
        bottom: bot,
    };
    let lbl_rc = RECT {
        left: next_rc.left - lbl_w,
        top,
        right: next_rc.left,
        bottom: bot,
    };
    let prev_rc = RECT {
        left: lbl_rc.left - bw,
        top,
        right: lbl_rc.left,
        bottom: bot,
    };
    (prev_rc, lbl_rc, next_rc)
}

/// Computes the compact `Specimen | Glyphs` toggle pill rect for Font previews.
fn font_mode_pill_rect(w: i32, footer_top: i32, h: i32, dip: impl Fn(i32) -> i32) -> RECT {
    let pw = dip(82);
    RECT {
        left: w - dip(10) - pw,
        top: footer_top + dip(4),
        right: w - dip(10),
        bottom: h - dip(4),
    }
}

/// Computes the compact `Open With…` pill rect for single local file previews.
fn open_with_pill_rect(w: i32, footer_top: i32, h: i32, dip: impl Fn(i32) -> i32) -> RECT {
    let pw = dip(76);
    RECT {
        left: w - dip(10) - pw,
        top: footer_top + dip(4),
        right: w - dip(10),
        bottom: h - dip(4),
    }
}

/// Computes the right edge of the multi-file stepper so it never overlaps `Find` or `Open With…`.
fn plain_footer_stepper_right(
    w: i32,
    footer_top: i32,
    h: i32,
    show_open_with: bool,
    has_text: bool,
    dip: impl Fn(i32) -> i32,
) -> i32 {
    if has_text {
        plain_footer_find_rect(w, footer_top, h, show_open_with, &dip).left - dip(6)
    } else if show_open_with {
        open_with_pill_rect(w, footer_top, h, &dip).left - dip(6)
    } else {
        w - dip(10)
    }
}

/// Computes the right edge of the multi-file stepper inside a rich-preview footer (`Raw`/`View`/`Format`/`Find`).
fn rich_footer_stepper_right(
    w: i32,
    footer_top: i32,
    h: i32,
    has_code_lang: bool,
    has_text: bool,
    dip: impl Fn(i32) -> i32,
) -> i32 {
    let (raw_rc, _) = preview_mode_pill_rects(w, footer_top, h, &dip);
    let find_right = if has_code_lang && w < dip(380) {
        raw_rc.left - dip(6) - dip(58) - dip(4)
    } else if has_code_lang {
        raw_rc.left - dip(6) - dip(120) - dip(4)
    } else {
        raw_rc.left - dip(6)
    };
    if has_text && find_right > dip(110) {
        find_right - dip(36) - dip(6)
    } else {
        find_right - dip(6)
    }
}

/// Shared stepper right-edge calculation keeping `WM_PAINT` and `WM_LBUTTONUP` identical.
fn active_footer_stepper_right(
    ctx: &WindowCtx,
    w: i32,
    footer_top: i32,
    h: i32,
    dip: impl Fn(i32) -> i32,
) -> i32 {
    if let Some((_, ref doc)) = ctx.preview.rich {
        rich_footer_stepper_right(
            w,
            footer_top,
            h,
            doc.kind.code_lang().is_some(),
            !ctx.preview.text.is_empty(),
            dip,
        )
    } else {
        plain_footer_stepper_right(
            w,
            footer_top,
            h,
            plain_footer_open_with_allowed(ctx),
            !ctx.preview.text.is_empty(),
            dip,
        )
    }
}

/// Shared guard matching plain-footer `Open With…` paint and click handling.
fn plain_footer_open_with_allowed(ctx: &WindowCtx) -> bool {
    ctx.preview.is_file_list
        && ctx.preview.file_count <= 1
        && ctx.preview.rich.is_none()
        && ctx.preview.font.is_none()
        && ctx.preview.thumb.is_none()
        && ctx.preview.media.is_none()
        && ctx.preview.model_3d.is_none()
        && !ctx.preview.dirty
        && ctx.preview.sel_chars == 0
        && ctx
            .preview
            .can_open_with
            .is_some_and(|(id, ok)| ok && ctx.preview.clip_id == Some(id))
}

/// Computes the plain-footer `Find` pill rect, shifted left when `Open With…` is visible.
fn plain_footer_find_rect(
    w: i32,
    footer_top: i32,
    h: i32,
    show_open_with: bool,
    dip: impl Fn(i32) -> i32,
) -> RECT {
    let right = if show_open_with {
        open_with_pill_rect(w, footer_top, h, &dip).left - dip(6)
    } else {
        w - dip(10)
    };
    RECT {
        left: right - dip(38),
        top: footer_top + dip(4),
        right,
        bottom: h - dip(4),
    }
}

pub(crate) unsafe extern "system" fn preview_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if msg == WM_NCCALCSIZE {
        return 0;
    }
    if msg == WM_NCACTIVATE {
        return 1;
    }
    if msg == WM_NCHITTEST {
        let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *const RefCell<WindowCtx>;
        if !ptr.is_null()
            && let Ok(mut ctx) = unsafe { &*ptr }.try_borrow_mut()
        {
            let sx = (lparam & 0xFFFF) as i16 as i32;
            let mut wrc = RECT::default();
            unsafe { GetWindowRect(hwnd, &mut wrc) };
            let lx = sx - wrc.left;
            let w = wrc.right - wrc.left;
            let hit = crate::popup_layout::preview_outer_resize_hit(
                lx,
                w,
                ctx.preview.dock_side,
                ctx.dip(6),
            );
            let hovered = hit != crate::popup_layout::PreviewResizeEdge::None;
            if ctx.preview.resize_hovered != hovered {
                ctx.preview.resize_hovered = hovered;
                unsafe { InvalidateRect(hwnd, null_mut(), 0) };
            }
            return match hit {
                crate::popup_layout::PreviewResizeEdge::Right => {
                    windows_sys::Win32::UI::WindowsAndMessaging::HTRIGHT as LRESULT
                }
                crate::popup_layout::PreviewResizeEdge::Left => {
                    windows_sys::Win32::UI::WindowsAndMessaging::HTLEFT as LRESULT
                }
                crate::popup_layout::PreviewResizeEdge::None => HTCLIENT as LRESULT,
            };
        }
        return HTCLIENT as LRESULT;
    }
    if msg == windows_sys::Win32::UI::WindowsAndMessaging::WM_NCLBUTTONDBLCLK {
        let ht = wparam as u32;
        if ht == windows_sys::Win32::UI::WindowsAndMessaging::HTRIGHT
            || ht == windows_sys::Win32::UI::WindowsAndMessaging::HTLEFT
        {
            let ptr =
                unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *const RefCell<WindowCtx>;
            if !ptr.is_null()
                && let Ok(mut ctx) = unsafe { &*ptr }.try_borrow_mut()
            {
                ctx.preview.resize_hovered = false;
                ctx.reset_preview_width_to_auto();
            }
            return 0;
        }
    }
    if msg == windows_sys::Win32::UI::WindowsAndMessaging::WM_SIZING {
        let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *const RefCell<WindowCtx>;
        if !ptr.is_null()
            && lparam != 0
            && let Ok(ctx) = unsafe { &*ptr }.try_borrow()
        {
            let rect = unsafe { &mut *(lparam as *mut RECT) };
            let min_w = ctx.dip(i32::from(crate::ui_prefs::PREVIEW_WIDTH_MIN_DIP));
            let max_w = ctx.preview.max_width_px.max(min_w);
            let raw_w = rect.right - rect.left;
            let clamped_w = raw_w.clamp(min_w, max_w);
            match ctx.preview.dock_side {
                crate::popup_layout::PreviewDockSide::Right => {
                    rect.right = rect.left + clamped_w;
                }
                crate::popup_layout::PreviewDockSide::Left => {
                    rect.left = rect.right - clamped_w;
                }
            }
            let desired_h = ctx.recompute_preview_autofit_height(clamped_w);
            let (y, h) = crate::popup_layout::resolve_preview_vertical(
                ctx.preview.anchor_row_y.0,
                ctx.preview.anchor_row_y.1,
                ctx.preview.work_rc,
                ctx.dip(12),
                desired_h,
                ctx.dip(96),
            );
            rect.top = y;
            rect.bottom = y + h;
            return 1;
        }
    }
    if msg == windows_sys::Win32::UI::WindowsAndMessaging::WM_SIZE {
        let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *const RefCell<WindowCtx>;
        if !ptr.is_null()
            && let Ok(mut ctx) = unsafe { &*ptr }.try_borrow_mut()
        {
            let w = (lparam & 0xFFFF) as i32;
            let h = ((lparam >> 16) & 0xFFFF) as i32;
            if w > 0 && h > 0 {
                ctx.layout_preview_children(w, h);
                let max_s = ctx.preview.max_scroll_px.get();
                ctx.preview.scroll_px = ctx.preview.scroll_px.clamp(0, max_s);
                unsafe { InvalidateRect(hwnd, null_mut(), 0) };
            }
        }
        return 0;
    }
    if msg == windows_sys::Win32::UI::WindowsAndMessaging::WM_EXITSIZEMOVE {
        let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *const RefCell<WindowCtx>;
        if !ptr.is_null()
            && let Ok(mut ctx) = unsafe { &*ptr }.try_borrow_mut()
        {
            let mut wrc = RECT::default();
            unsafe { GetWindowRect(hwnd, &mut wrc) };
            let w = wrc.right - wrc.left;
            if w > 0 {
                let w_dip = crate::popup_layout::px_width_to_clamped_dip(w, ctx.effective_dpi());
                ctx.save_preview_width_for_active_slot(w_dip);
                ctx.persist_ui_prefs();
            }
            ctx.preview.resize_hovered = false;
            unsafe { InvalidateRect(hwnd, null_mut(), 0) };
        }
        return 0;
    }
    if msg == WM_ERASEBKGND {
        return 1;
    }
    if msg == WM_ACTIVATE {
        if (wparam & 0xFFFF) == 0 {
            let other = lparam as HWND;
            let ptr =
                unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *const RefCell<WindowCtx>;
            if !ptr.is_null()
                && let Ok(c) = unsafe { &*ptr }.try_borrow()
                && !c.in_menu
                && other != c.hwnd
                && other != c.edit_hwnd
                && !is_owned_preview(other, c.preview_hwnd, c.preview_edit_hwnd)
                && !c.is_owned_subview_window(other)
            {
                unsafe { PostMessageW(c.hwnd, WM_CLOSE, 0, 0) };
            }
        }
        return 0;
    }
    if msg == WM_COMMAND {
        let control_id = (wparam & 0xFFFF) as isize;
        let notify = ((wparam >> 16) & 0xFFFF) as u16;
        if (control_id == crate::popup::PREVIEW_FIND_ID
            || control_id == crate::popup::PREVIEW_REPLACE_ID)
            && (notify == EN_CHANGE || notify == 0x0100 || notify == 0x0200)
        {
            let ptr =
                unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *const RefCell<WindowCtx>;
            if !ptr.is_null()
                && let Ok(mut ctx) = unsafe { &*ptr }.try_borrow_mut()
            {
                if notify == EN_CHANGE {
                    if control_id == crate::popup::PREVIEW_FIND_ID {
                        ctx.inline_find.query = read_window_text(ctx.preview_find_hwnd);
                        ctx.inline_find.active_idx = 0;
                        ctx.recompute_inline_find(true);
                    } else {
                        ctx.inline_find.replace = read_window_text(ctx.preview_replace_hwnd);
                    }
                }
                unsafe { InvalidateRect(hwnd, null_mut(), 0) };
            }
            return 0;
        }
        if control_id == PREVIEW_EDIT_ID && (notify == 0x0100 || notify == 0x0200) {
            // EN_SETFOCUS / EN_KILLFOCUS: immediately update main panel's adaptive active highlight.
            let ptr =
                unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *const RefCell<WindowCtx>;
            if !ptr.is_null()
                && let Ok(ctx) = unsafe { &*ptr }.try_borrow()
            {
                ctx.invalidate();
            }
        } else if control_id == PREVIEW_EDIT_ID && notify == EN_CHANGE {
            let ptr =
                unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *const RefCell<WindowCtx>;
            if !ptr.is_null()
                && let Ok(mut ctx) = unsafe { &*ptr }.try_borrow_mut()
            {
                let cur = read_window_text(ctx.preview_edit_hwnd).replace("\r\n", "\n");
                let dirty = cur != ctx.preview.text;
                if let Some(lang) = ctx.preview_code_lang() {
                    crate::rich_edit::apply_syntax_colors(
                        ctx.preview_edit_hwnd,
                        &cur,
                        Some(lang),
                        ctx.dark,
                        ctx.palette.fg,
                    );
                }
                if ctx.preview.dirty != dirty {
                    ctx.preview.dirty = dirty;
                    ctx.invalidate();
                    unsafe { InvalidateRect(hwnd, null_mut(), 0) };
                }
            }
        }
        return 0;
    }
    if msg == WM_CTLCOLORSTATIC || msg == WM_CTLCOLOREDIT {
        let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *const RefCell<WindowCtx>;
        if !ptr.is_null()
            && let Ok(ctx) = unsafe { &*ptr }.try_borrow()
        {
            let dc = wparam as HDC;
            let ctrl = lparam as HWND;
            let is_find_field = (!ctx.preview_find_hwnd.is_null() && ctrl == ctx.preview_find_hwnd)
                || (!ctx.preview_replace_hwnd.is_null() && ctrl == ctx.preview_replace_hwnd);
            if is_find_field {
                let fbg = crate::render::Palette::field_bg(ctx.dark);
                unsafe {
                    SetTextColor(dc, rgb_to_colorref(ctx.palette.fg));
                    SetBkColor(dc, rgb_to_colorref(fbg));
                }
                return ctx.subview_field_brush as LRESULT;
            }
            unsafe {
                SetTextColor(dc, rgb_to_colorref(ctx.palette.fg));
                SetBkColor(dc, rgb_to_colorref(ctx.palette.bg));
            }
            return ctx.preview_bg_brush as LRESULT;
        }
    }
    if msg == windows_sys::Win32::UI::WindowsAndMessaging::WM_LBUTTONDOWN {
        let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *const RefCell<WindowCtx>;
        if !ptr.is_null() {
            let x = (lparam & 0xFFFF) as i16 as i32;
            let y = ((lparam >> 16) & 0xFFFF) as i16 as i32;
            let mut reveal_selectable_edit: Option<HWND> = None;
            // Inline Find & Replace bar button hits take precedence over body selection.
            let hit_find_act = unsafe { &*ptr }.try_borrow().ok().and_then(|ctx| {
                if ctx.inline_find.open {
                    ctx.inline_find_hits
                        .borrow()
                        .iter()
                        .find(|(r, _)| crate::popup_layout::rect_contains(*r, x, y))
                        .map(|(_, a)| *a)
                } else {
                    None
                }
            });
            if let Some(act) = hit_find_act {
                if let Ok(mut ctx) = unsafe { &*ptr }.try_borrow_mut() {
                    use crate::popup::InlineFindHit;
                    match act {
                        InlineFindHit::ToggleReplace => {
                            ctx.inline_find.show_replace = !ctx.inline_find.show_replace;
                            let mut rc = RECT::default();
                            unsafe { GetClientRect(hwnd, &mut rc) };
                            if rc.right > 0 && rc.bottom > 0 {
                                ctx.layout_preview_children(rc.right, rc.bottom);
                            }
                            if ctx.inline_find.show_replace && !ctx.preview_replace_hwnd.is_null() {
                                unsafe {
                                    windows_sys::Win32::UI::Input::KeyboardAndMouse::SetFocus(
                                        ctx.preview_replace_hwnd,
                                    )
                                };
                            }
                            unsafe { InvalidateRect(hwnd, null_mut(), 0) };
                        }
                        InlineFindHit::ToggleCase => {
                            ctx.inline_find.case_sensitive = !ctx.inline_find.case_sensitive;
                            ctx.recompute_inline_find(true);
                            unsafe { InvalidateRect(hwnd, null_mut(), 0) };
                        }
                        InlineFindHit::ToggleRegex => {
                            ctx.inline_find.use_regex = !ctx.inline_find.use_regex;
                            ctx.recompute_inline_find(true);
                            unsafe { InvalidateRect(hwnd, null_mut(), 0) };
                        }
                        InlineFindHit::Prev => ctx.step_inline_find(-1),
                        InlineFindHit::Next => ctx.step_inline_find(1),
                        InlineFindHit::Close => ctx.close_inline_find(true),
                        InlineFindHit::ReplaceOne => ctx.apply_inline_replace_one(),
                        InlineFindHit::ReplaceAll => ctx.apply_inline_replace_all(),
                    }
                }
                return 0;
            }
            // Interactive H/S/L slider press inside Smart Color Inspector
            let hit_slider = unsafe { &*ptr }.try_borrow().ok().and_then(|ctx| {
                if ctx.redact_mode || !ctx.preview.render_mode {
                    None
                } else {
                    ctx.color_slider_rects
                        .borrow()
                        .iter()
                        .find(|(r, _)| crate::popup_layout::rect_contains(*r, x, y))
                        .copied()
                }
            });
            if let Some((srect, ch)) = hit_slider {
                if let Ok(mut ctx) = unsafe { &*ptr }.try_borrow_mut() {
                    ctx.color_slider_dragging = Some(ch);
                    apply_color_slider_x(&mut ctx, ch, srect, x);
                    unsafe {
                        windows_sys::Win32::UI::Input::KeyboardAndMouse::SetCapture(hwnd);
                        InvalidateRect(hwnd, null_mut(), 0);
                    }
                }
                return 0;
            }
            let hit_card_action = unsafe { &*ptr }.try_borrow().ok().and_then(|ctx| {
                if ctx.redact_mode {
                    None
                } else {
                    ctx.preview
                        .card_hits
                        .borrow()
                        .iter()
                        .find(|(r, _)| crate::popup_layout::rect_contains(*r, x, y))
                        .map(|(_, a)| a.clone())
                }
            });
            if let Some(action) = hit_card_action {
                handle_preview_card_action(unsafe { &*ptr }, hwnd, action);
                return 0;
            }
            let hit_link_action = unsafe { &*ptr }.try_borrow().ok().and_then(|ctx| {
                if ctx.redact_mode || !ctx.preview.render_mode {
                    None
                } else {
                    ctx.link_card_hits
                        .borrow()
                        .iter()
                        .find(|(r, _)| crate::popup_layout::rect_contains(*r, x, y))
                        .map(|(_, a)| a.clone())
                }
            });
            if let Some(action) = hit_link_action {
                handle_link_card_action(unsafe { &*ptr }, hwnd, action);
                return 0;
            }
            let hit_color_action = unsafe { &*ptr }.try_borrow().ok().and_then(|ctx| {
                if ctx.redact_mode || !ctx.preview.render_mode {
                    None
                } else {
                    ctx.color_inspector_hits
                        .borrow()
                        .iter()
                        .find(|(r, _)| crate::popup_layout::rect_contains(*r, x, y))
                        .map(|(_, a)| a.clone())
                }
            });
            if let Some(action) = hit_color_action {
                handle_color_inspector_action(unsafe { &*ptr }, hwnd, action);
                return 0;
            }
            let hit_drawer_chip = unsafe { &*ptr }.try_borrow().ok().and_then(|ctx| {
                if ctx.redact_mode {
                    None
                } else {
                    ctx.drawer_chip_rects
                        .borrow()
                        .iter()
                        .find(|(r, _)| crate::popup_layout::rect_contains(*r, x, y))
                        .map(|(_, t)| t.clone())
                }
            });
            if let Some(chip_target) = hit_drawer_chip {
                let shift_down = unsafe {
                    windows_sys::Win32::UI::Input::KeyboardAndMouse::GetKeyState(i32::from(
                        windows_sys::Win32::UI::Input::KeyboardAndMouse::VK_SHIFT,
                    ))
                } < 0;
                crate::popup_menus::execute_smart_chip_action_reentrant_safe(
                    unsafe { &*ptr },
                    chip_target,
                    shift_down,
                );
                return 0;
            }
            let mut ocr_toolbar_act: Option<u8> = None;
            if let Ok(mut ctx) = unsafe { &*ptr }.try_borrow_mut() {
                // Viewport-scoped 3D drag orbit start (after interactive bars/chips so buttons win).
                let vp = ctx.preview.img_rect.get();
                let cid = ctx.preview.clip_id;
                if crate::popup_layout::rect_contains(vp, x, y)
                    && let Some(ref mut p3d) = ctx.preview.model_3d
                    && cid == Some(p3d.clip_id)
                {
                    p3d.dragging = true;
                    p3d.drag_origin = (x, y);
                    p3d.drag_last = (x, y);
                    p3d.drag_moved = false;
                    unsafe { windows_sys::Win32::UI::Input::KeyboardAndMouse::SetCapture(hwnd) };
                    return 0;
                }
                // Invert Colors toggle button hit inside 2D image viewport (top-left).
                if !ctx.redact_mode
                    && ctx.ocr_overlay.is_none()
                    && ctx.preview.model_3d.is_none()
                    && ctx.preview.media.is_none()
                    && vp.right - vp.left >= ctx.dip(62)
                    && ctx
                        .preview
                        .thumb
                        .as_ref()
                        .is_some_and(|(id, _)| cid == Some(*id))
                {
                    let inv_rc = RECT {
                        left: vp.left + ctx.dip(6),
                        top: vp.top + ctx.dip(6),
                        right: vp.left + ctx.dip(52),
                        bottom: vp.top + ctx.dip(24),
                    };
                    if crate::popup_layout::rect_contains(inv_rc, x, y) {
                        let next_inv = !ctx.preview.img_inverted;
                        ctx.preview.img_inverted = next_inv;
                        if next_inv
                            && let Some((tid, thumb)) = ctx
                                .preview
                                .thumb
                                .as_ref()
                                .filter(|(id, _)| cid == Some(*id))
                            && ctx.preview.img_inverted_buf.as_ref().map(|(id, _)| *id)
                                != Some(*tid)
                        {
                            let inv = clipvaz_core::image_dib::invert_bgra_rgb(&thumb.bgra_premul);
                            let tid = *tid;
                            ctx.preview.img_inverted_buf = Some((tid, inv));
                        }
                        unsafe { InvalidateRect(hwnd, null_mut(), 0) };
                        return 0;
                    }
                }
                // Pan drag start for zoomed 2D image previews (never steal clicks from Video Play pill or overlays).
                if crate::popup_layout::rect_contains(vp, x, y)
                    && !ctx.redact_mode
                    && ctx.ocr_overlay.is_none()
                    && ctx.preview.model_3d.is_none()
                    && ctx.preview.media.is_none()
                    && ctx.preview.img_view.zoom > 1.0
                    && ctx
                        .preview
                        .thumb
                        .as_ref()
                        .is_some_and(|(id, _)| cid == Some(*id))
                {
                    ctx.preview.img_view.dragging = true;
                    ctx.preview.img_view.drag_last = (x, y);
                    unsafe { windows_sys::Win32::UI::Input::KeyboardAndMouse::SetCapture(hwnd) };
                    return 0;
                }
                if ctx.ocr_overlay.is_some() {
                    let img_rc = ctx.preview.img_rect.get();
                    let dpi = ctx.dpi;
                    let dip = |v: i32| (v * dpi + 48) / 96;
                    let has_sel = ctx
                        .ocr_overlay
                        .as_ref()
                        .is_some_and(|o| !o.selected.is_empty());
                    let (copy_all_rc, copy_sel_rc, edit_rc, eng_rc, close_rc) =
                        ocr_overlay_toolbar_rects(img_rc, has_sel, dip);
                    if crate::popup_layout::rect_contains(copy_all_rc, x, y) {
                        ocr_toolbar_act = Some(1);
                    } else if has_sel && crate::popup_layout::rect_contains(copy_sel_rc, x, y) {
                        ocr_toolbar_act = Some(2);
                    } else if crate::popup_layout::rect_contains(edit_rc, x, y) {
                        ocr_toolbar_act = Some(3);
                    } else if crate::popup_layout::rect_contains(eng_rc, x, y) {
                        ocr_toolbar_act = Some(4);
                    } else if crate::popup_layout::rect_contains(close_rc, x, y) {
                        ctx.ocr_overlay = None;
                        unsafe { InvalidateRect(hwnd, null_mut(), 0) };
                        return 0;
                    } else if crate::popup_layout::rect_contains(img_rc, x, y) {
                        let dw = (img_rc.right - img_rc.left).max(1) as f32;
                        let dh = (img_rc.bottom - img_rc.top).max(1) as f32;
                        let nx = ((x - img_rc.left) as f32 / dw).clamp(0.0, 1.0);
                        let ny = ((y - img_rc.top) as f32 / dh).clamp(0.0, 1.0);
                        if let Some(ref mut ov) = ctx.ocr_overlay {
                            ov.dragging = true;
                            ov.drag_anchor = (nx, ny);
                            ov.selected = clipvaz_core::ocr_layout::select_words_between(
                                &ov.doc,
                                (nx, ny),
                                (nx, ny),
                            );
                        }
                        unsafe { InvalidateRect(hwnd, null_mut(), 0) };
                        return 0;
                    }
                } else if ctx.redact_mode {
                    let img_rc = ctx.preview.img_rect.get();
                    let dpi = ctx.effective_dpi();
                    let dip = |v: i32| (v * dpi + 48) / 96;
                    let (tool_rcs, dot_rcs) = annotate_toolbar_rects(img_rc, dip);
                    for (idx, tr) in tool_rcs.iter().enumerate() {
                        if crate::popup_layout::rect_contains(*tr, x, y) {
                            ctx.redact_tool = clipvaz_core::image_dib::AnnotateTool::ALL[idx];
                            unsafe { InvalidateRect(hwnd, null_mut(), 0) };
                            return 0;
                        }
                    }
                    for (idx, dr) in dot_rcs.iter().enumerate() {
                        if crate::popup_layout::rect_contains(*dr, x, y) {
                            ctx.redact_color_idx = idx;
                            unsafe { InvalidateRect(hwnd, null_mut(), 0) };
                            return 0;
                        }
                    }
                    if crate::popup_layout::rect_contains(img_rc, x, y) {
                        ctx.redact_dragging = true;
                        ctx.redact_drag_start = (x, y);
                        ctx.redact_drag_cur = (x, y);
                        unsafe {
                            windows_sys::Win32::UI::Input::KeyboardAndMouse::SetCapture(hwnd);
                            InvalidateRect(hwnd, null_mut(), 0);
                        }
                        return 0;
                    }
                } else {
                    let mut rc = RECT::default();
                    unsafe { GetClientRect(hwnd, &mut rc) };
                    let footer_top = (rc.bottom - rc.top - ctx.dip(PREVIEW_FOOTER_DIP)).max(0);
                    let chips_bar_h = compute_preview_chips_bar_height(&ctx, rc.right - rc.left);
                    let is_interactive_card = ctx.preview.rich.as_ref().is_some_and(|(_, d)| {
                        matches!(
                            d.kind,
                            clipvaz_core::rich_preview::RichPreviewKind::Color
                                | clipvaz_core::rich_preview::RichPreviewKind::Url
                        )
                    });
                    let is_selectable_rendered = ctx.preview.render_mode
                        && !is_interactive_card
                        && ctx.preview.rich.is_some()
                        && !ctx.preview.text.is_empty()
                        && !ctx.preview_edit_hwnd.is_null()
                        && y >= chips_bar_h
                        && y < footer_top;
                    if is_selectable_rendered {
                        // Edit directly in-place with native RichEdit syntax coloring (no flip to Raw).
                        ctx.rendered_inline_edit = true;
                        ctx.apply_preview_syntax_colors();
                        reveal_selectable_edit = Some(ctx.preview_edit_hwnd);
                    }
                }
            }
            if let Some(act) = ocr_toolbar_act {
                let cell = unsafe { &*ptr };
                match act {
                    1 => {
                        crate::popup_menus::show_ocr_copy_menu_reentrant_safe(cell);
                    }
                    2 => {
                        let txt = cell
                            .borrow()
                            .ocr_overlay
                            .as_ref()
                            .map(|o| {
                                clipvaz_core::ocr_layout::extract_selected_text(&o.doc, &o.selected)
                            })
                            .unwrap_or_default();
                        if !txt.is_empty() {
                            crate::popup_menus::copy_text_only_reentrant_safe(cell, txt);
                            let mut ctx = cell.borrow_mut();
                            ctx.state.notice = Some("Copied selected text".to_owned());
                            ctx.invalidate();
                        }
                    }
                    3 => {
                        let mut ctx = cell.borrow_mut();
                        if let Some(ov) = ctx.ocr_overlay.take() {
                            let text = if ov.selected.is_empty() {
                                clipvaz_core::ocr_layout::extract_all_text(&ov.doc)
                            } else {
                                clipvaz_core::ocr_layout::extract_selected_text(
                                    &ov.doc,
                                    &ov.selected,
                                )
                            };
                            let eng = ov.doc.engine_used.as_str().to_owned();
                            let fb = ov.doc.fallback_used;
                            let is_sens = ctx
                                .state
                                .items
                                .iter()
                                .find(|i| i.id == ov.clip_id)
                                .is_some_and(|i| i.is_sensitive);
                            ctx.push_route(crate::view_router::Route::OcrView(
                                crate::view_router::OcrViewState::with_text(
                                    Some(ov.clip_id),
                                    text,
                                    eng,
                                    fb,
                                    is_sens,
                                ),
                            ));
                        }
                    }
                    4 => {
                        let cid = cell.borrow().ocr_overlay.as_ref().map(|o| o.clip_id);
                        crate::popup_menus::show_ocr_engine_menu_reentrant_safe(cell, cid);
                    }
                    _ => {}
                }
                return 0;
            }
            if let Some(edit_hwnd) = reveal_selectable_edit {
                unsafe {
                    windows_sys::Win32::UI::WindowsAndMessaging::ShowWindow(
                        edit_hwnd,
                        windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOW,
                    );
                    windows_sys::Win32::UI::Input::KeyboardAndMouse::SetFocus(edit_hwnd);
                    InvalidateRect(edit_hwnd, null_mut(), 1);
                    InvalidateRect(hwnd, null_mut(), 0);
                    windows_sys::Win32::Graphics::Gdi::UpdateWindow(hwnd);
                }
                return 0;
            }
        }
    }
    if msg == WM_MOUSEMOVE {
        let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *const RefCell<WindowCtx>;
        if !ptr.is_null()
            && let Ok(mut ctx) = unsafe { &*ptr }.try_borrow_mut()
        {
            if ctx.preview.model_3d.as_ref().is_some_and(|m| m.dragging) {
                let x = (lparam & 0xFFFF) as i16 as i32;
                let y = ((lparam >> 16) & 0xFFFF) as i16 as i32;
                let dark = ctx.dark;
                let accent = ctx.palette.accent;
                let mut should_paint = false;
                if let Some(ref mut p3d) = ctx.preview.model_3d {
                    if !p3d.drag_moved {
                        let mdx = (x - p3d.drag_origin.0).abs();
                        let mdy = (y - p3d.drag_origin.1).abs();
                        if mdx >= 3 || mdy >= 3 {
                            p3d.drag_moved = true;
                        }
                    }
                    if p3d.drag_moved {
                        let dx = (x - p3d.drag_last.0) as f32;
                        let dy = (y - p3d.drag_last.1) as f32;
                        p3d.drag_last = (x, y);
                        p3d.orbit_by(dx * 0.012, dy * 0.012);
                        p3d.render_frame(dark, accent);
                        should_paint = true;
                    }
                }
                if should_paint {
                    unsafe {
                        InvalidateRect(hwnd, null_mut(), 0);
                        windows_sys::Win32::Graphics::Gdi::UpdateWindow(hwnd);
                    }
                }
                return 0;
            }
            if ctx.preview.img_view.dragging {
                let x = (lparam & 0xFFFF) as i16 as i32;
                let y = ((lparam >> 16) & 0xFFFF) as i16 as i32;
                let dx = (x - ctx.preview.img_view.drag_last.0) as f32;
                let dy = (y - ctx.preview.img_view.drag_last.1) as f32;
                ctx.preview.img_view.drag_last = (x, y);
                ctx.preview.img_view.pan_x += dx;
                ctx.preview.img_view.pan_y += dy;
                let img_rc = ctx.preview.img_rect.get();
                ctx.preview.img_view.clamp_pan(img_rc);
                unsafe {
                    InvalidateRect(hwnd, null_mut(), 0);
                    windows_sys::Win32::Graphics::Gdi::UpdateWindow(hwnd);
                }
                return 0;
            }
            if let Some(ch) = ctx.color_slider_dragging {
                let x = (lparam & 0xFFFF) as i16 as i32;
                let srect_opt = ctx
                    .color_slider_rects
                    .borrow()
                    .iter()
                    .find(|(_, c)| *c == ch)
                    .map(|(r, _)| *r);
                if let Some(srect) = srect_opt {
                    apply_color_slider_x(&mut ctx, ch, srect, x);
                    unsafe { InvalidateRect(hwnd, null_mut(), 0) };
                }
                return 0;
            }
            if ctx.ocr_overlay.as_ref().is_some_and(|o| o.dragging) {
                let x = (lparam & 0xFFFF) as i16 as i32;
                let y = ((lparam >> 16) & 0xFFFF) as i16 as i32;
                let img_rc = ctx.preview.img_rect.get();
                let dw = (img_rc.right - img_rc.left).max(1) as f32;
                let dh = (img_rc.bottom - img_rc.top).max(1) as f32;
                let nx = ((x - img_rc.left) as f32 / dw).clamp(0.0, 1.0);
                let ny = ((y - img_rc.top) as f32 / dh).clamp(0.0, 1.0);
                if let Some(ref mut ov) = ctx.ocr_overlay {
                    ov.selected = clipvaz_core::ocr_layout::select_words_between(
                        &ov.doc,
                        ov.drag_anchor,
                        (nx, ny),
                    );
                }
                unsafe { InvalidateRect(hwnd, null_mut(), 0) };
                return 0;
            }
            if ctx.redact_dragging {
                let x = (lparam & 0xFFFF) as i16 as i32;
                let y = ((lparam >> 16) & 0xFFFF) as i16 as i32;
                ctx.redact_drag_cur = (x, y);
                unsafe { InvalidateRect(hwnd, null_mut(), 0) };
            }
            unsafe { KillTimer(ctx.hwnd, PREVIEW_LEAVE_TIMER_ID) };
            if ctx.preview.target_alpha == 0 {
                ctx.preview.target_alpha = 255;
                unsafe { SetTimer(ctx.hwnd, PREVIEW_ANIM_TIMER_ID, 16, None) };
            }
            if !ctx.tracking_preview_mouse {
                let mut tme = TRACKMOUSEEVENT {
                    cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                    dwFlags: TME_LEAVE,
                    hwndTrack: hwnd,
                    dwHoverTime: 0,
                };
                unsafe { TrackMouseEvent(&mut tme) };
                ctx.tracking_preview_mouse = true;
            }
        }
        return 0;
    }
    if msg == WM_MOUSELEAVE {
        let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *const RefCell<WindowCtx>;
        if !ptr.is_null()
            && let Ok(mut ctx) = unsafe { &*ptr }.try_borrow_mut()
        {
            ctx.tracking_preview_mouse = false;
            unsafe {
                SetTimer(
                    ctx.hwnd,
                    PREVIEW_LEAVE_TIMER_ID,
                    PREVIEW_LEAVE_DELAY_MS,
                    None,
                )
            };
        }
        return 0;
    }
    if msg == windows_sys::Win32::UI::WindowsAndMessaging::WM_CAPTURECHANGED {
        let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *const RefCell<WindowCtx>;
        if !ptr.is_null()
            && let Ok(mut ctx) = unsafe { &*ptr }.try_borrow_mut()
        {
            ctx.preview.img_view.dragging = false;
            ctx.redact_dragging = false;
            if let Some(ref mut p3d) = ctx.preview.model_3d {
                p3d.dragging = false;
            }
        }
        return 0;
    }
    if msg == windows_sys::Win32::UI::WindowsAndMessaging::WM_LBUTTONUP {
        let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *const RefCell<WindowCtx>;
        if !ptr.is_null() {
            let click_outcome = {
                let mut ctx = match unsafe { &*ptr }.try_borrow_mut() {
                    Ok(c) => c,
                    Err(_) => return 0,
                };
                let x = (lparam & 0xFFFF) as i16 as i32;
                let y = ((lparam >> 16) & 0xFFFF) as i16 as i32;
                let mut rc = RECT::default();
                unsafe { GetClientRect(hwnd, &mut rc) };
                let w = rc.right - rc.left;
                let h = rc.bottom - rc.top;
                let footer_top = (h - ctx.dip(PREVIEW_FOOTER_DIP)).max(0);
                let dpi = ctx.effective_dpi();
                let dip = |v: i32| (v * dpi + 48) / 96;

                if let Some(ref mut p3d) = ctx.preview.model_3d
                    && p3d.dragging
                {
                    p3d.dragging = false;
                    unsafe { windows_sys::Win32::UI::Input::KeyboardAndMouse::ReleaseCapture() };
                    return 0;
                }
                if ctx.preview.img_view.dragging {
                    ctx.preview.img_view.dragging = false;
                    unsafe { windows_sys::Win32::UI::Input::KeyboardAndMouse::ReleaseCapture() };
                    return 0;
                }
                // Media Loop pill toggle (Audio & Video footer).
                if ctx
                    .preview
                    .media
                    .as_ref()
                    .is_some_and(|m| ctx.preview.clip_id == Some(m.clip_id))
                {
                    let is_video = ctx
                        .preview
                        .media
                        .as_ref()
                        .is_some_and(|m| m.kind == PreviewMediaKind::Video);
                    let loop_right = if is_video {
                        w - dip(10) - dip(68) - dip(6)
                    } else {
                        w - dip(10)
                    };
                    let loop_rc = RECT {
                        left: loop_right - dip(46),
                        top: footer_top + dip(4),
                        right: loop_right,
                        bottom: h - dip(4),
                    };
                    if crate::popup_layout::rect_contains(loop_rc, x, y) {
                        if let Some(ref mut media) = ctx.preview.media {
                            media.toggle_loop();
                            ctx.preview_media_loop = media.looping;
                        }
                        ctx.persist_ui_prefs();
                        unsafe { InvalidateRect(hwnd, null_mut(), 0) };
                        return 0;
                    }
                }
                // Font Specimen | Glyphs pill toggle.
                if ctx
                    .preview
                    .font
                    .as_ref()
                    .is_some_and(|(id, _)| ctx.preview.clip_id == Some(*id))
                {
                    let pill = font_mode_pill_rect(w, footer_top, h, dip);
                    if crate::popup_layout::rect_contains(pill, x, y) {
                        ctx.preview.font_glyph_mode = !ctx.preview.font_glyph_mode;
                        unsafe { InvalidateRect(hwnd, null_mut(), 0) };
                        return 0;
                    }
                }
                // Multi-file `‹ i/N ›` stepper click handling (`Peek` pattern).
                if ctx.preview.is_file_list
                    && ctx.preview.file_count > 1
                    && ctx.preview.thumb.is_none()
                    && !ctx.preview.dirty
                    && ctx.preview.sel_chars == 0
                {
                    let right_edge = active_footer_stepper_right(&ctx, w, footer_top, h, dip);
                    let (prev_rc, _, next_rc) = file_stepper_rects(right_edge, footer_top, h, dip);
                    if crate::popup_layout::rect_contains(prev_rc, x, y) {
                        ctx.step_multi_file_preview(-1);
                        return 0;
                    }
                    if crate::popup_layout::rect_contains(next_rc, x, y) {
                        ctx.step_multi_file_preview(1);
                        return 0;
                    }
                }
                // Safe `Open With…` action for single local file previews (uses cached check).
                if plain_footer_open_with_allowed(&ctx) {
                    let ow_rc = open_with_pill_rect(w, footer_top, h, dip);
                    if crate::popup_layout::rect_contains(ow_rc, x, y) {
                        let path = ctx.preview.file_raw.clone();
                        // Guard WM_ACTIVATE so modal SHOpenWithDialog taking focus does not close popup.
                        ctx.in_menu = true;
                        drop(ctx);
                        invoke_sh_open_with(hwnd, &path);
                        if let Ok(mut c) = unsafe { &*ptr }.try_borrow_mut() {
                            c.in_menu = false;
                        }
                        return 0;
                    }
                }
                if ctx.color_slider_dragging.take().is_some() {
                    unsafe { windows_sys::Win32::UI::Input::KeyboardAndMouse::ReleaseCapture() };
                    return 0;
                }
                if let Some(ref mut ov) = ctx.ocr_overlay
                    && ov.dragging
                {
                    ov.dragging = false;
                    unsafe { InvalidateRect(hwnd, null_mut(), 0) };
                    return 0;
                }
                // Interactive Wave D Quick Blur / Redact drag release & footer buttons.
                if ctx.redact_dragging {
                    ctx.redact_dragging = false;
                    unsafe { windows_sys::Win32::UI::Input::KeyboardAndMouse::ReleaseCapture() };
                    let (x0, y0) = ctx.redact_drag_start;
                    let (x1, y1) = (x, y);
                    let img_rc = ctx.preview.img_rect.get();
                    let dw = (img_rc.right - img_rc.left).max(1) as f32;
                    let dh = (img_rc.bottom - img_rc.top).max(1) as f32;
                    let fx0 = ((x0.min(x1) - img_rc.left) as f32 / dw).clamp(0.0, 1.0);
                    let fy0 = ((y0.min(y1) - img_rc.top) as f32 / dh).clamp(0.0, 1.0);
                    let fx1 = ((x0.max(x1) - img_rc.left) as f32 / dw).clamp(0.0, 1.0);
                    let fy1 = ((y0.max(y1) - img_rc.top) as f32 / dh).clamp(0.0, 1.0);
                    let sf0 = (
                        ((x0 - img_rc.left) as f32 / dw).clamp(0.0, 1.0),
                        ((y0 - img_rc.top) as f32 / dh).clamp(0.0, 1.0),
                    );
                    let sf1 = (
                        ((x1 - img_rc.left) as f32 / dw).clamp(0.0, 1.0),
                        ((y1 - img_rc.top) as f32 / dh).clamp(0.0, 1.0),
                    );
                    if (fx1 - fx0) > 0.01 || (fy1 - fy0) > 0.01 {
                        let thumb_info = ctx
                            .preview
                            .thumb
                            .as_ref()
                            .filter(|(id, _)| ctx.preview.clip_id == Some(*id))
                            .map(|(_, t)| (t.width, t.height));
                        if let Some((tw, th)) = thumb_info {
                            if ctx.redact_bgra.is_none() {
                                let base = ctx
                                    .preview
                                    .thumb
                                    .as_ref()
                                    .map(|(_, t)| t.bgra_premul.clone());
                                ctx.redact_bgra = base;
                            }
                            let tool = ctx.redact_tool;
                            let color = clipvaz_core::image_dib::ANNOTATE_COLORS
                                [ctx.redact_color_idx.min(4)];
                            if let Some(buf) = ctx.redact_bgra.as_mut() {
                                let px0 = (fx0 * tw as f32).round() as u32;
                                let py0 = (fy0 * th as f32).round() as u32;
                                let px1 = (fx1 * tw as f32).round() as u32;
                                let py1 = (fy1 * th as f32).round() as u32;
                                let p0 = (
                                    (sf0.0 * tw as f32).round() as i32,
                                    (sf0.1 * th as f32).round() as i32,
                                );
                                let p1 = (
                                    (sf1.0 * tw as f32).round() as i32,
                                    (sf1.1 * th as f32).round() as i32,
                                );
                                let stroke = (tw.max(th) / 140).clamp(2, 6) as i32;
                                match tool {
                                    clipvaz_core::image_dib::AnnotateTool::Blur => {
                                        let block = (tw.max(th) / 36).clamp(8, 20);
                                        clipvaz_core::image_dib::pixelate_bgra_region(
                                            buf,
                                            (tw, th),
                                            [px0, py0, px1, py1],
                                            block,
                                        );
                                    }
                                    clipvaz_core::image_dib::AnnotateTool::Arrow => {
                                        clipvaz_core::image_dib::draw_arrow_bgra(
                                            buf,
                                            (tw, th),
                                            p0,
                                            p1,
                                            stroke,
                                            color,
                                        );
                                    }
                                    clipvaz_core::image_dib::AnnotateTool::Rect => {
                                        clipvaz_core::image_dib::draw_rect_outline_bgra(
                                            buf,
                                            (tw, th),
                                            [px0, py0, px1, py1],
                                            stroke,
                                            color,
                                        );
                                    }
                                    clipvaz_core::image_dib::AnnotateTool::Ellipse => {
                                        clipvaz_core::image_dib::draw_ellipse_outline_bgra(
                                            buf,
                                            (tw, th),
                                            [px0, py0, px1, py1],
                                            stroke,
                                            color,
                                        );
                                    }
                                    clipvaz_core::image_dib::AnnotateTool::Line => {
                                        clipvaz_core::image_dib::draw_line_bgra(
                                            buf,
                                            (tw, th),
                                            p0,
                                            p1,
                                            stroke,
                                            color,
                                            255,
                                        );
                                    }
                                    clipvaz_core::image_dib::AnnotateTool::Highlight => {
                                        clipvaz_core::image_dib::draw_highlight_rect_bgra(
                                            buf,
                                            (tw, th),
                                            [px0, py0, px1, py1],
                                            color,
                                            104,
                                        );
                                    }
                                }
                                ctx.redact_box_count += 1;
                            }
                        }
                    }
                    unsafe { InvalidateRect(hwnd, null_mut(), 0) };
                    return 0;
                }
                if let Some((_, thumb)) = ctx
                    .preview
                    .thumb
                    .as_ref()
                    .filter(|(id, _)| ctx.preview.clip_id == Some(*id))
                    && ctx.preview.media.is_none()
                    && ctx.preview.anim.is_none()
                {
                    if ctx.redact_mode {
                        let (reset_rc, copy_rc) =
                            preview_scratchpad_pill_rects(w, footer_top, h, dip);
                        if crate::popup_layout::rect_contains(copy_rc, x, y) {
                            let pixels = ctx.redact_bgra.as_deref().unwrap_or(&thumb.bgra_premul);
                            let ok = crate::screen_tools::copy_bgra_to_clipboard_dib(
                                thumb.width,
                                thumb.height,
                                pixels,
                            );
                            ctx.reset_redact_state();
                            ctx.state.notice = Some(if ok {
                                "Annotated image copied — press Ctrl+V".to_owned()
                            } else {
                                "Failed to copy annotated image".to_owned()
                            });
                            ctx.invalidate();
                            unsafe { InvalidateRect(hwnd, null_mut(), 0) };
                            return 0;
                        } else if crate::popup_layout::rect_contains(reset_rc, x, y) {
                            if ctx.redact_box_count == 0 {
                                ctx.reset_redact_state();
                            } else {
                                ctx.redact_box_count = 0;
                                ctx.redact_bgra = None;
                            }
                            unsafe { InvalidateRect(hwnd, null_mut(), 0) };
                            return 0;
                        }
                    } else if ctx
                        .trim_preview
                        .as_ref()
                        .is_some_and(|tp| ctx.preview.clip_id == Some(tp.clip_id))
                    {
                        let save_rc = RECT {
                            left: w - dip(10) - dip(70),
                            top: footer_top + dip(4),
                            right: w - dip(10),
                            bottom: h - dip(4),
                        };
                        let cancel_rc = RECT {
                            left: save_rc.left - dip(5) - dip(48),
                            top: footer_top + dip(4),
                            right: save_rc.left - dip(5),
                            bottom: h - dip(4),
                        };
                        let toggle_rc = RECT {
                            left: cancel_rc.left - dip(5) - dip(52),
                            top: footer_top + dip(4),
                            right: cancel_rc.left - dip(5),
                            bottom: h - dip(4),
                        };
                        if crate::popup_layout::rect_contains(toggle_rc, x, y) {
                            if let Some(ref mut tp) = ctx.trim_preview {
                                tp.show_after = !tp.show_after;
                            }
                            unsafe { InvalidateRect(hwnd, null_mut(), 0) };
                            return 0;
                        } else if crate::popup_layout::rect_contains(cancel_rc, x, y) {
                            ctx.trim_preview = None;
                            unsafe { InvalidateRect(hwnd, null_mut(), 0) };
                            return 0;
                        } else if crate::popup_layout::rect_contains(save_rc, x, y)
                            && let Some(tp) = ctx.trim_preview.take()
                        {
                            let ok = crate::screen_tools::copy_bgra_to_clipboard_dib(
                                tp.trim_w,
                                tp.trim_h,
                                &tp.trim_bgra,
                            );
                            ctx.state.notice = Some(if ok {
                                format!(
                                    "Trimmed clip saved ({}×{}) — Ctrl+V to paste",
                                    tp.trim_w, tp.trim_h
                                )
                            } else {
                                "Failed to save trimmed image".to_owned()
                            });
                            ctx.invalidate();
                            unsafe { InvalidateRect(hwnd, null_mut(), 0) };
                            return 0;
                        }
                    } else if ctx.ocr_overlay.is_none() {
                        let footer_rects =
                            crate::popup_layout::preview_footer_image_rects(w, footer_top, h, dip);
                        let redact_rc = footer_rects.redact_rc;
                        let ocr_rc = footer_rects.ocr_rc;
                        if crate::popup_layout::rect_contains(ocr_rc, x, y) {
                            if ctx.bg_op.is_some() {
                                return 0;
                            }
                            let cid = ctx.preview.clip_id;
                            drop(ctx);
                            if let Some(id) = cid {
                                crate::popup_menus::execute_paste_action_reentrant_safe(
                                    unsafe { &*ptr },
                                    crate::popup::PasteAction::ExtractOcr(id),
                                );
                            }
                            return 0;
                        }
                        if crate::popup_layout::rect_contains(redact_rc, x, y) {
                            ctx.preview.img_view.reset();
                            ctx.redact_mode = true;
                            unsafe { InvalidateRect(hwnd, null_mut(), 0) };
                            return 0;
                        }
                    }
                }

                // Interactive Audio / Video controls.
                if ctx
                    .preview
                    .media
                    .as_ref()
                    .is_some_and(|m| ctx.preview.clip_id == Some(m.clip_id))
                {
                    let main_hwnd = ctx.hwnd;
                    let mut handled = false;
                    if let Some(ref mut media) = ctx.preview.media {
                        match media.kind {
                            PreviewMediaKind::Audio => {
                                let (play_rc, scrub_rc) = audio_controls_rects(w, footer_top, dip);
                                if crate::popup_layout::rect_contains(play_rc, x, y) {
                                    media.toggle_play(hwnd, None);
                                    handled = true;
                                } else if crate::popup_layout::rect_contains(scrub_rc, x, y)
                                    && media.duration_ms > 0
                                {
                                    let target = scrub_ms_for_x(scrub_rc, x, media.duration_ms);
                                    media.seek_to(target);
                                    handled = true;
                                }
                            }
                            PreviewMediaKind::Video => {
                                let pill_rc = video_play_pill_rect(w, footer_top, dip);
                                let footer_btn = RECT {
                                    left: w - dip(10) - dip(68),
                                    top: footer_top + dip(4),
                                    right: w - dip(10),
                                    bottom: h - dip(4),
                                };
                                if (!media.playing
                                    && crate::popup_layout::rect_contains(pill_rc, x, y))
                                    || crate::popup_layout::rect_contains(footer_btn, x, y)
                                {
                                    let vid_rc = RECT {
                                        left: dip(10),
                                        top: dip(10),
                                        right: w - dip(10),
                                        bottom: (footer_top - dip(10)).max(dip(40)),
                                    };
                                    media.toggle_play(hwnd, Some(vid_rc));
                                    handled = true;
                                }
                            }
                        }
                        if handled {
                            unsafe {
                                if media.playing {
                                    SetTimer(main_hwnd, MEDIA_TICK_TIMER_ID, 200, None);
                                } else {
                                    KillTimer(main_hwnd, MEDIA_TICK_TIMER_ID);
                                }
                                InvalidateRect(hwnd, null_mut(), 0);
                            }
                            return 0;
                        }
                    }
                }

                let mut scratch_paste_text: Option<String> = None;
                let mut open_find_dlg: Option<(HWND, bool)> = None;
                let mut open_fmt_menu: Option<(i32, bool, crate::render::Palette)> = None;
                let mode_toggle: Option<(HWND, HWND, bool)> = if ctx.scratchpad_active {
                    let (clr_rc, paste_rc) = preview_scratchpad_pill_rects(w, footer_top, h, dip);
                    if crate::popup_layout::rect_contains(paste_rc, x, y) {
                        let txt = crate::popup_chrome::read_window_text(ctx.preview_edit_hwnd)
                            .replace("\r\n", "\n");
                        if !txt.is_empty() {
                            ctx.scratchpad_text = txt.clone();
                            scratch_paste_text = Some(txt);
                        }
                        None
                    } else if crate::popup_layout::rect_contains(clr_rc, x, y) {
                        ctx.scratchpad_text.clear();
                        let empty = [0u16];
                        unsafe {
                            windows_sys::Win32::UI::WindowsAndMessaging::SetWindowTextW(
                                ctx.preview_edit_hwnd,
                                empty.as_ptr(),
                            );
                        }
                        None
                    } else {
                        None
                    }
                } else {
                    let rich_code = ctx
                        .preview
                        .rich
                        .as_ref()
                        .filter(|(id, _)| ctx.preview.clip_id == Some(*id))
                        .map(|(_, d)| d.kind.code_lang().is_some());
                    let show_ow = plain_footer_open_with_allowed(&ctx);
                    let find_rc = plain_footer_find_rect(w, footer_top, h, show_ow, dip);
                    if ctx.preview.dirty {
                        let save_rc = RECT {
                            left: w - dip(10) - dip(58),
                            top: footer_top + dip(4),
                            right: w - dip(10),
                            bottom: h - dip(4),
                        };
                        if crate::popup_layout::rect_contains(save_rc, x, y) {
                            ctx.commit_preview_save();
                            None
                        } else if rich_code == Some(true) {
                            let (b_rc, m_rc) = preview_code_fmt_pill_rects(
                                save_rc.left - dip(6),
                                footer_top,
                                h,
                                dip,
                            );
                            if crate::popup_layout::rect_contains(b_rc, x, y) {
                                ctx.apply_preview_code_format(true)
                            } else if crate::popup_layout::rect_contains(m_rc, x, y) {
                                ctx.apply_preview_code_format(false)
                            } else {
                                None
                            }
                        } else {
                            None
                        }
                    } else if ctx.preview.sel_chars > 0 && !ctx.preview_edit_hwnd.is_null() {
                        // Selection actions live exclusively in the floating overlay bar above the selection.
                        None
                    } else if rich_code.is_some() && ctx.preview.sel_chars == 0 {
                        let (raw_rc, ren_rc) = preview_mode_pill_rects(w, footer_top, h, dip);
                        let narrow_code = rich_code == Some(true) && w < dip(380);
                        let f_right = if narrow_code {
                            let fmt_rc = RECT {
                                left: raw_rc.left - dip(6) - dip(58),
                                top: footer_top + dip(4),
                                right: raw_rc.left - dip(6),
                                bottom: h - dip(4),
                            };
                            if crate::popup_layout::rect_contains(fmt_rc, x, y) {
                                open_fmt_menu = Some((ctx.effective_dpi(), ctx.dark, ctx.palette));
                            }
                            fmt_rc.left - dip(4)
                        } else if rich_code == Some(true) {
                            let (b_rc, _) = preview_code_fmt_pill_rects(
                                raw_rc.left - dip(6),
                                footer_top,
                                h,
                                dip,
                            );
                            b_rc.left - dip(4)
                        } else {
                            raw_rc.left - dip(6)
                        };
                        let rich_find_rc = RECT {
                            left: f_right - dip(36),
                            top: footer_top + dip(4),
                            right: f_right,
                            bottom: h - dip(4),
                        };
                        if crate::popup_layout::rect_contains(raw_rc, x, y) {
                            ctx.set_preview_render_mode(false)
                        } else if crate::popup_layout::rect_contains(ren_rc, x, y) {
                            ctx.set_preview_render_mode(true)
                        } else if rich_code == Some(true) && !narrow_code {
                            let (b_rc, m_rc) = preview_code_fmt_pill_rects(
                                raw_rc.left - dip(6),
                                footer_top,
                                h,
                                dip,
                            );
                            if crate::popup_layout::rect_contains(b_rc, x, y) {
                                ctx.apply_preview_code_format(true)
                            } else if crate::popup_layout::rect_contains(m_rc, x, y) {
                                ctx.apply_preview_code_format(false)
                            } else if crate::popup_layout::rect_contains(rich_find_rc, x, y) {
                                open_find_dlg = Some((hwnd, ctx.dark));
                                None
                            } else {
                                None
                            }
                        } else if crate::popup_layout::rect_contains(rich_find_rc, x, y) {
                            open_find_dlg = Some((hwnd, ctx.dark));
                            None
                        } else {
                            None
                        }
                    } else if !ctx.preview.text.is_empty()
                        && ctx.preview.sel_chars == 0
                        && crate::popup_layout::rect_contains(find_rc, x, y)
                    {
                        open_find_dlg = Some((hwnd, ctx.dark));
                        None
                    } else {
                        None
                    }
                };
                (
                    mode_toggle,
                    scratch_paste_text,
                    open_find_dlg,
                    open_fmt_menu,
                )
            };
            let (mut mode_toggle, scratch_paste_text, open_find_dlg, open_fmt_menu) = click_outcome;
            if let Some((dpi, dark, palette)) = open_fmt_menu {
                let items = vec![
                    crate::fluent_menu::MenuItem::action(1, "Beautify"),
                    crate::fluent_menu::MenuItem::action(2, "Minify"),
                ];
                let mut pt = windows_sys::Win32::Foundation::POINT::default();
                unsafe {
                    windows_sys::Win32::UI::WindowsAndMessaging::GetCursorPos(&mut pt);
                }
                let chosen = crate::fluent_menu::show_fluent_menu(
                    hwnd, pt.x, pt.y, dpi, dark, palette, items,
                );
                if (chosen == 1 || chosen == 2)
                    && let Ok(mut ctx) = unsafe { &*ptr }.try_borrow_mut()
                {
                    mode_toggle = ctx.apply_preview_code_format(chosen == 1);
                }
                if mode_toggle.is_none() {
                    return 0;
                }
            }
            if let Some(txt) = scratch_paste_text {
                crate::popup_menus::paste_text_reentrant_safe(unsafe { &*ptr }, txt);
                return 0;
            }
            if open_find_dlg.is_some()
                && let Ok(mut ctx) = unsafe { &*ptr }.try_borrow_mut()
            {
                ctx.open_inline_find(false);
            }
            // Apply ShowWindow + InvalidateRect AFTER dropping RefCell borrow so WM_CTLCOLOREDIT
            // always succeeds and paints the dark/light theme background without flashing white.
            if let Some((phwnd, edit_hwnd, show_rendered)) = mode_toggle {
                if !show_rendered && let Ok(ctx) = unsafe { &*ptr }.try_borrow() {
                    ctx.apply_preview_syntax_colors();
                }
                unsafe {
                    if !edit_hwnd.is_null() {
                        windows_sys::Win32::UI::WindowsAndMessaging::ShowWindow(
                            edit_hwnd,
                            if show_rendered {
                                windows_sys::Win32::UI::WindowsAndMessaging::SW_HIDE
                            } else {
                                windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOW
                            },
                        );
                        if !show_rendered {
                            InvalidateRect(edit_hwnd, null_mut(), 1);
                        }
                    }
                    InvalidateRect(phwnd, null_mut(), 0);
                    windows_sys::Win32::Graphics::Gdi::UpdateWindow(phwnd);
                }
            }
        }
        return 0;
    }
    if msg == windows_sys::Win32::UI::WindowsAndMessaging::WM_LBUTTONDBLCLK {
        let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *const RefCell<WindowCtx>;
        if !ptr.is_null()
            && let Ok(mut ctx) = unsafe { &*ptr }.try_borrow_mut()
        {
            let x = (lparam & 0xFFFF) as i16 as i32;
            let y = ((lparam >> 16) & 0xFFFF) as i16 as i32;
            let img_rc = ctx.preview.img_rect.get();
            if crate::popup_layout::rect_contains(img_rc, x, y)
                && !ctx.redact_mode
                && ctx.ocr_overlay.is_none()
                && ctx.preview.model_3d.is_none()
                && ctx.preview.media.is_none()
                && ctx
                    .preview
                    .thumb
                    .as_ref()
                    .is_some_and(|(id, _)| ctx.preview.clip_id == Some(*id))
            {
                ctx.preview.img_view.toggle_fit_zoom();
                unsafe {
                    InvalidateRect(hwnd, null_mut(), 0);
                    windows_sys::Win32::Graphics::Gdi::UpdateWindow(hwnd);
                }
                return 0;
            }
        }
    }
    if msg == windows_sys::Win32::UI::WindowsAndMessaging::WM_MOUSEWHEEL {
        let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *const RefCell<WindowCtx>;
        if !ptr.is_null()
            && let Ok(mut ctx) = unsafe { &*ptr }.try_borrow_mut()
        {
            let delta = ((wparam >> 16) & 0xFFFF) as i16 as i32;
            // Mouse wheel over active Audio/Video adjusts volume by ±4% (persisted).
            if delta != 0
                && ctx
                    .preview
                    .media
                    .as_ref()
                    .is_some_and(|m| ctx.preview.clip_id == Some(m.clip_id))
            {
                let notches = (delta / 120).clamp(-4, 4);
                let new_vol = ctx.preview.media.as_mut().map(|m| {
                    m.adjust_volume_pct(notches * 4);
                    m.volume
                });
                if let Some(v) = new_vol {
                    ctx.preview_media_volume = v;
                    ctx.persist_ui_prefs();
                }
                unsafe { InvalidateRect(hwnd, null_mut(), 0) };
                return 0;
            }
            // 2D image cursor-anchored zoom (0.25x..=3.0x, snaps at Fit 1.0x).
            if delta != 0
                && !ctx.redact_mode
                && ctx.ocr_overlay.is_none()
                && ctx.preview.model_3d.is_none()
                && ctx.preview.media.is_none()
                && ctx
                    .preview
                    .thumb
                    .as_ref()
                    .is_some_and(|(id, _)| ctx.preview.clip_id == Some(*id))
            {
                let mut pt = windows_sys::Win32::Foundation::POINT {
                    x: (lparam & 0xFFFF) as i16 as i32,
                    y: ((lparam >> 16) & 0xFFFF) as i16 as i32,
                };
                unsafe { windows_sys::Win32::Graphics::Gdi::ScreenToClient(hwnd, &mut pt) };
                let img_rc = ctx.preview.img_rect.get();
                if crate::popup_layout::rect_contains(img_rc, pt.x, pt.y) {
                    ctx.preview
                        .img_view
                        .zoom_at_cursor(delta as f32 / 120.0, img_rc, pt.x, pt.y);
                    unsafe {
                        InvalidateRect(hwnd, null_mut(), 0);
                        windows_sys::Win32::Graphics::Gdi::UpdateWindow(hwnd);
                    }
                    return 0;
                }
            }
            if delta != 0
                && ctx
                    .preview
                    .model_3d
                    .as_ref()
                    .is_some_and(|m| ctx.preview.clip_id == Some(m.clip_id))
            {
                let mut pt = windows_sys::Win32::Foundation::POINT {
                    x: (lparam & 0xFFFF) as i16 as i32,
                    y: ((lparam >> 16) & 0xFFFF) as i16 as i32,
                };
                unsafe { windows_sys::Win32::Graphics::Gdi::ScreenToClient(hwnd, &mut pt) };
                if crate::popup_layout::rect_contains(ctx.preview.img_rect.get(), pt.x, pt.y) {
                    let dark = ctx.dark;
                    let accent = ctx.palette.accent;
                    if let Some(ref mut p3d) = ctx.preview.model_3d {
                        p3d.zoom_by((delta as f32 / 120.0) * 0.12);
                        p3d.render_frame(dark, accent);
                    }
                    unsafe {
                        InvalidateRect(hwnd, null_mut(), 0);
                        windows_sys::Win32::Graphics::Gdi::UpdateWindow(hwnd);
                    }
                    return 0;
                }
            }
            let show_rendered = ctx
                .preview
                .rich
                .as_ref()
                .is_some_and(|(id, _)| ctx.preview.clip_id == Some(*id))
                && ctx.preview.render_mode
                && !ctx.preview.dirty;
            if show_rendered {
                let max_scroll = ctx.preview.max_scroll_px.get();
                if max_scroll > 0 && delta != 0 {
                    let step = ctx.dip(48);
                    let dir = if delta > 0 { -1 } else { 1 };
                    let mult = (delta.abs() / 120).max(1);
                    ctx.preview.scroll_px =
                        (ctx.preview.scroll_px + dir * step * mult).clamp(0, max_scroll);
                    unsafe {
                        InvalidateRect(hwnd, null_mut(), 0);
                        windows_sys::Win32::Graphics::Gdi::UpdateWindow(hwnd);
                    }
                }
            } else if !ctx.preview_edit_hwnd.is_null() && delta != 0 {
                let lines = if delta > 0 {
                    -(delta / 120).max(1) * 3
                } else {
                    ((-delta) / 120).max(1) * 3
                };
                unsafe {
                    windows_sys::Win32::UI::WindowsAndMessaging::SendMessageW(
                        ctx.preview_edit_hwnd,
                        0x00B6, // EM_LINESCROLL
                        0,
                        lines as LPARAM,
                    );
                }
            }
        }
        return 0;
    }
    if msg == windows_sys::Win32::UI::WindowsAndMessaging::WM_RBUTTONUP {
        let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *const RefCell<WindowCtx>;
        if !ptr.is_null() {
            let x = (lparam & 0xFFFF) as i16 as i32;
            let y = ((lparam >> 16) & 0xFFFF) as i16 as i32;
            let hit = unsafe { &*ptr }.try_borrow().ok().and_then(|ctx| {
                ctx.drawer_chip_rects
                    .borrow()
                    .iter()
                    .find(|(r, _)| crate::popup_layout::rect_contains(*r, x, y))
                    .map(|(_, t)| t.clone())
            });
            if let Some(chip_target) = hit {
                crate::popup_menus::execute_smart_chip_action_reentrant_safe(
                    unsafe { &*ptr },
                    chip_target,
                    true,
                );
                return 0;
            }
        }
    }
    if msg == WM_PAINT {
        let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *const RefCell<WindowCtx>;
        if !ptr.is_null()
            && let Ok(ctx) = unsafe { &*ptr }.try_borrow()
        {
            paint_preview_popover(hwnd, &ctx);
        }
        return 0;
    }
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

fn paint_preview_popover(hwnd: HWND, ctx: &WindowCtx) {
    let mut ps = PAINTSTRUCT::default();
    let dst = unsafe { BeginPaint(hwnd, &mut ps) };
    if dst.is_null() {
        return;
    }
    let mut rc = RECT::default();
    unsafe { GetClientRect(hwnd, &mut rc) };
    let w = rc.right - rc.left;
    let h = rc.bottom - rc.top;
    let p = ctx.palette;
    let Some(mut canvas) =
        Canvas::take_or_new(&ctx.preview_canvas, dst, w, h, p.bg, ctx.dark, false)
    else {
        unsafe { EndPaint(hwnd, &ps) };
        return;
    };

    // Reactive footer: animated GIF -> frames/FPS; font -> live specimen; image -> dims; text -> selection/edit.
    let footer_h = ctx.dip(PREVIEW_FOOTER_DIP);
    let footer_top = (h - footer_h).max(0);

    // Dedicated auto-wrapping Quick Copy top bar inside the right preview panel.
    ctx.drawer_chip_rects.borrow_mut().clear();
    ctx.color_inspector_hits.borrow_mut().clear();
    ctx.color_slider_rects.borrow_mut().clear();
    ctx.link_card_hits.borrow_mut().clear();
    ctx.preview.card_hits.borrow_mut().clear();

    if ctx.state.multi_selected.len() >= 2 {
        paint_batch_inspector(&mut canvas, ctx, w, footer_top, h);
        let b_hex = p.accent;
        canvas.fill_rect_alpha(
            RECT {
                left: 0,
                top: 0,
                right: w,
                bottom: 1,
            },
            b_hex,
            88,
        );
        canvas.fill_rect_alpha(
            RECT {
                left: 0,
                top: h - 1,
                right: w,
                bottom: h,
            },
            b_hex,
            88,
        );
        canvas.fill_rect_alpha(
            RECT {
                left: 0,
                top: 0,
                right: 1,
                bottom: h,
            },
            b_hex,
            88,
        );
        canvas.fill_rect_alpha(
            RECT {
                left: w - 1,
                top: 0,
                right: w,
                bottom: h,
            },
            b_hex,
            88,
        );
        canvas.blit(dst);
        *ctx.preview_canvas.borrow_mut() = Some(canvas);
        unsafe { EndPaint(hwnd, &ps) };
        return;
    }

    if ctx.preview.sensitive_item {
        paint_sensitive_safe_hero(&mut canvas, ctx, w, footer_top, h);
        let b_hex = p.accent;
        canvas.fill_rect_alpha(
            RECT {
                left: 0,
                top: 0,
                right: w,
                bottom: 1,
            },
            b_hex,
            88,
        );
        canvas.fill_rect_alpha(
            RECT {
                left: 0,
                top: h - 1,
                right: w,
                bottom: h,
            },
            b_hex,
            88,
        );
        canvas.fill_rect_alpha(
            RECT {
                left: 0,
                top: 0,
                right: 1,
                bottom: h,
            },
            b_hex,
            88,
        );
        canvas.fill_rect_alpha(
            RECT {
                left: w - 1,
                top: 0,
                right: w,
                bottom: h,
            },
            b_hex,
            88,
        );
        canvas.blit(dst);
        *ctx.preview_canvas.borrow_mut() = Some(canvas);
        unsafe { EndPaint(hwnd, &ps) };
        return;
    }

    let chips_bar_h = paint_preview_chips_topbar(&mut canvas, ctx, w);
    let find_bar_h = paint_inline_find_bar(&mut canvas, ctx, w, chips_bar_h);
    let content_top_y = chips_bar_h + find_bar_h;
    let anim_preview = ctx
        .preview
        .anim
        .as_ref()
        .filter(|(id, _)| ctx.preview.clip_id == Some(*id))
        .map(|(_, a)| a);
    let font_preview = ctx
        .preview
        .font
        .as_ref()
        .filter(|(id, _)| ctx.preview.clip_id == Some(*id))
        .map(|(_, f)| f);
    let media_preview = ctx
        .preview
        .media
        .as_ref()
        .filter(|m| ctx.preview.clip_id == Some(m.clip_id));
    let model3d_preview = ctx
        .preview
        .model_3d
        .as_ref()
        .filter(|m| ctx.preview.clip_id == Some(m.clip_id));
    let rich_preview = ctx
        .preview
        .rich
        .as_ref()
        .filter(|(id, _)| ctx.preview.clip_id == Some(*id))
        .map(|(_, d)| d);
    let show_rich_rendered =
        rich_preview.is_some() && ctx.preview.render_mode && !ctx.rendered_inline_edit;
    let image_preview = ctx
        .preview
        .thumb
        .as_ref()
        .filter(|(id, _)| ctx.preview.clip_id == Some(*id))
        .map(|(_, t)| t);

    let active_surface = ctx.resolve_preview_surface();
    match active_surface {
        crate::preview_model::PreviewSurface::Image
        | crate::preview_model::PreviewSurface::MediaVideo
            if anim_preview.is_some_and(|a| !a.frames_bgra.is_empty()) =>
        {
            if let Some(anim) = anim_preview {
                let frame_idx = ctx.preview.anim_frame % anim.frames_bgra.len();
                let pad_x = ctx.dip(10);
                let pad_y = ctx.dip(10);
                let avail_w = (w - pad_x * 2).max(16);
                let avail_h = (footer_top - chips_bar_h - pad_y * 2).max(16);
                let img_rect = crate::render::fit_rect_contain(
                    RECT {
                        left: pad_x,
                        top: chips_bar_h + pad_y,
                        right: pad_x + avail_w,
                        bottom: chips_bar_h + pad_y + avail_h,
                    },
                    anim.width,
                    anim.height,
                );
                canvas.rounded_bordered_alpha(
                    RECT {
                        left: img_rect.left - 1,
                        top: img_rect.top - 1,
                        right: img_rect.right + 1,
                        bottom: img_rect.bottom + 1,
                    },
                    ctx.dip(6),
                    p.card_well,
                    245,
                    p.card_border,
                    220,
                );
                if ctx
                    .preview
                    .anim_has_alpha
                    .is_some_and(|(id, has)| has && ctx.preview.clip_id == Some(id))
                {
                    let (c1, c2) = if ctx.dark {
                        (0x26262a, 0x323238)
                    } else {
                        (0xe4e6eb, 0xf5f6f9)
                    };
                    canvas.fill_checkerboard_rounded(img_rect, ctx.dip(5), ctx.dip(8), c1, c2);
                }
                canvas.blit_bgra_rounded(
                    img_rect,
                    ctx.dip(5),
                    anim.width,
                    anim.height,
                    &anim.frames_bgra[frame_idx],
                );
            }
        }
        crate::preview_model::PreviewSurface::Model3D if model3d_preview.is_some() => {
            if let Some(p3d) = model3d_preview {
                let pad_x = ctx.dip(10);
                let pad_y = ctx.dip(10);
                let top_y = chips_bar_h + pad_y;
                let img_rect = RECT {
                    left: pad_x,
                    top: top_y,
                    right: (w - pad_x).max(pad_x + 16),
                    bottom: (footer_top - pad_y).max(top_y + 16),
                };
                ctx.preview.img_rect.set(img_rect);
                canvas.rounded_bordered_alpha(
                    RECT {
                        left: img_rect.left - 1,
                        top: img_rect.top - 1,
                        right: img_rect.right + 1,
                        bottom: img_rect.bottom + 1,
                    },
                    ctx.dip(6),
                    p.card_well,
                    245,
                    p.card_border,
                    220,
                );
                canvas.blit_bgra_rounded(
                    img_rect,
                    ctx.dip(5),
                    p3d.width,
                    p3d.height,
                    &p3d.bgra_premul,
                );
                let cap_txt = p3d.caption();
                let cap_w = (canvas.measure_text_width(ctx.fonts.small, &cap_txt) + ctx.dip(12))
                    .min((img_rect.right - img_rect.left - ctx.dip(12)).max(ctx.dip(40)));
                let cap_h = ctx.dip(18);
                let cap_bg = RECT {
                    left: img_rect.left + ctx.dip(6),
                    top: img_rect.bottom - cap_h - ctx.dip(6),
                    right: img_rect.left + ctx.dip(6) + cap_w,
                    bottom: img_rect.bottom - ctx.dip(6),
                };
                canvas.rounded_bordered_alpha(
                    cap_bg,
                    ctx.dip(5),
                    p.card_bg,
                    210,
                    p.card_border,
                    160,
                );
                let cap_rc = RECT {
                    left: cap_bg.left + ctx.dip(6),
                    top: cap_bg.top,
                    right: cap_bg.right - ctx.dip(6),
                    bottom: cap_bg.bottom,
                };
                canvas.text(ctx.fonts.small, p.muted, cap_rc, &cap_txt);
            }
        }
        crate::preview_model::PreviewSurface::MediaAudio
            if media_preview.is_some_and(|m| m.kind == PreviewMediaKind::Audio) =>
        {
            if let Some(media) = media_preview {
                let m = ctx.dip(14);
                let top_y = chips_bar_h + ctx.dip(12);
                canvas.text(
                    ctx.fonts.icon,
                    p.accent,
                    RECT {
                        left: m,
                        top: top_y,
                        right: m + ctx.dip(20),
                        bottom: top_y + ctx.dip(22),
                    },
                    "\u{E8D6}",
                );
                canvas.text(
                    ctx.fonts.label,
                    p.fg,
                    RECT {
                        left: m + ctx.dip(22),
                        top: top_y,
                        right: w - m,
                        bottom: top_y + ctx.dip(18),
                    },
                    &media.title,
                );
                let sub_text = media
                    .error_msg
                    .as_deref()
                    .or(media.id3_summary.as_deref())
                    .unwrap_or(&media.summary);
                canvas.text(
                    ctx.fonts.micro,
                    if media.error_msg.is_some() {
                        0xf87171
                    } else {
                        p.muted
                    },
                    RECT {
                        left: m + ctx.dip(22),
                        top: top_y + ctx.dip(18),
                        right: w - m,
                        bottom: top_y + ctx.dip(34),
                    },
                    sub_text,
                );
                if let Some(ref lrc) = media.lyrics_preview {
                    canvas.text(
                        ctx.fonts.micro,
                        p.subtle,
                        RECT {
                            left: m + ctx.dip(22),
                            top: top_y + ctx.dip(34),
                            right: w - m,
                            bottom: top_y + ctx.dip(50),
                        },
                        lrc,
                    );
                }
                let (play_rc, scrub_rc) = audio_controls_rects(w, footer_top, |v| ctx.dip(v));
                canvas.rounded_rect(play_rc, ctx.dip(6), p.accent);
                canvas.text_centered(
                    ctx.fonts.micro,
                    contrast_ink(p.accent),
                    play_rc,
                    if media.playing {
                        "⏸ Pause"
                    } else {
                        "▶ Play"
                    },
                );
                let track_h = ctx.dip(4).max(3);
                let cy = (scrub_rc.top + scrub_rc.bottom) / 2;
                let track_rc = RECT {
                    left: scrub_rc.left,
                    top: cy - track_h / 2,
                    right: scrub_rc.right,
                    bottom: cy + track_h / 2,
                };
                canvas.rounded_rect_alpha(track_rc, ctx.dip(2), p.card_border, 220);
                if media.duration_ms > 0 {
                    let frac =
                        (media.position_ms as f64 / media.duration_ms as f64).clamp(0.0, 1.0);
                    let fill_w = ((track_rc.right - track_rc.left) as f64 * frac).round() as i32;
                    if fill_w > 0 {
                        canvas.rounded_rect(
                            RECT {
                                left: track_rc.left,
                                top: track_rc.top,
                                right: (track_rc.left + fill_w).min(track_rc.right),
                                bottom: track_rc.bottom,
                            },
                            ctx.dip(2),
                            p.accent,
                        );
                    }
                }
                let time_str = if media.duration_ms > 0 {
                    format!(
                        "{} / {}",
                        format_media_time_ms(media.position_ms),
                        format_media_time_ms(media.duration_ms)
                    )
                } else {
                    "0:00".to_owned()
                };
                canvas.text_right(
                    ctx.fonts.micro,
                    p.muted,
                    RECT {
                        left: scrub_rc.right + ctx.dip(6),
                        top: play_rc.top,
                        right: w - m,
                        bottom: play_rc.bottom,
                    },
                    &time_str,
                );
            }
        }
        crate::preview_model::PreviewSurface::Font if font_preview.is_some() => {
            if let Some(font) = font_preview {
                let m = ctx.dip(14);
                let top_y = chips_bar_h + ctx.dip(10);
                canvas.text(
                    ctx.fonts.small,
                    p.accent,
                    RECT {
                        left: m,
                        top: top_y,
                        right: w - m,
                        bottom: top_y + ctx.dip(18),
                    },
                    &font.family,
                );
                if ctx.preview.font_glyph_mode {
                    canvas.text(
                        font.body_font,
                        p.fg,
                        RECT {
                            left: m,
                            top: top_y + ctx.dip(22),
                            right: w - m,
                            bottom: top_y + ctx.dip(54),
                        },
                        "A B C D E F G H I J K L M N",
                    );
                    canvas.text(
                        font.body_font,
                        p.fg,
                        RECT {
                            left: m,
                            top: top_y + ctx.dip(52),
                            right: w - m,
                            bottom: top_y + ctx.dip(84),
                        },
                        "O P Q R S T U V W X Y Z",
                    );
                    canvas.text(
                        font.body_font,
                        p.secondary,
                        RECT {
                            left: m,
                            top: top_y + ctx.dip(82),
                            right: w - m,
                            bottom: top_y + ctx.dip(112),
                        },
                        "a b c d e f g h i j k l m n o p q r s t u v w x y z",
                    );
                    canvas.text(
                        font.small_font,
                        p.muted,
                        RECT {
                            left: m,
                            top: top_y + ctx.dip(114),
                            right: w - m,
                            bottom: (footer_top - ctx.dip(8)).max(top_y + ctx.dip(126)),
                        },
                        "0 1 2 3 4 5 6 7 8 9  ! @ # $ % & * ( ) { } [ ] < > / ? + - =",
                    );
                } else {
                    canvas.text(
                        font.display_font,
                        p.fg,
                        RECT {
                            left: m,
                            top: top_y + ctx.dip(22),
                            right: w - m,
                            bottom: top_y + ctx.dip(74),
                        },
                        "Aa Bb Cc 0123",
                    );
                    canvas.text(
                        font.body_font,
                        p.secondary,
                        RECT {
                            left: m,
                            top: top_y + ctx.dip(80),
                            right: w - m,
                            bottom: top_y + ctx.dip(114),
                        },
                        "The quick brown fox jumps over the lazy dog.",
                    );
                    canvas.text(
                        font.small_font,
                        p.muted,
                        RECT {
                            left: m,
                            top: top_y + ctx.dip(122),
                            right: w - m,
                            bottom: (footer_top - ctx.dip(8)).max(top_y + ctx.dip(126)),
                        },
                        "ABCDEFGHIJKLMNOPQRSTUVWXYZ  abcdefghijklmnopqrstuvwxyz  0123456789",
                    );
                }
            }
        }
        crate::preview_model::PreviewSurface::RichText if show_rich_rendered => {
            if let Some(doc) = rich_preview {
                let dock_plan = resolve_dock_plan_for_ctx(ctx, Some(doc));
                let dock_h = dock_plan.as_ref().map_or(0, |pl| ctx.dip(pl.height_dip));
                let body_bottom = (footer_top - dock_h).max(content_top_y + ctx.dip(48));
                paint_rich_doc(&mut canvas, ctx, doc, w, content_top_y, body_bottom);
                canvas.clear_clip_y();
                if let Some(plan) = dock_plan {
                    paint_smart_card_dock(&mut canvas, ctx, &plan, w, body_bottom, footer_top);
                }
            }
        }
        crate::preview_model::PreviewSurface::Image
        | crate::preview_model::PreviewSurface::MediaVideo
            if image_preview.is_some() =>
        {
            if let Some(thumb) = image_preview {
                let active_trim = ctx
                    .trim_preview
                    .as_ref()
                    .filter(|tp| ctx.preview.clip_id == Some(tp.clip_id));
                let (src_w, src_h, draw_pixels) = if let Some(tp) = active_trim {
                    if tp.show_after {
                        (tp.trim_w, tp.trim_h, tp.trim_bgra.as_slice())
                    } else {
                        (tp.orig_w, tp.orig_h, tp.orig_bgra.as_slice())
                    }
                } else {
                    let pixels = if ctx.preview.img_inverted {
                        ctx.preview
                            .img_inverted_buf
                            .as_ref()
                            .filter(|(id, _)| ctx.preview.clip_id == Some(*id))
                            .map(|(_, b)| b.as_slice())
                            .unwrap_or(&thumb.bgra_premul)
                    } else {
                        ctx.redact_bgra.as_deref().unwrap_or(&thumb.bgra_premul)
                    };
                    (thumb.width, thumb.height, pixels)
                };
                let img_bar_h = if !ctx.redact_mode
                    && ctx.ocr_overlay.is_none()
                    && active_trim.is_none()
                    && media_preview.is_none()
                {
                    ctx.dip(30)
                } else {
                    0
                };
                let pad_x = ctx.dip(10);
                let pad_y = ctx.dip(10);
                let avail_w = (w - pad_x * 2).max(16);
                let avail_h = (footer_top - chips_bar_h - img_bar_h - pad_y * 2).max(16);
                let (draw_w, draw_h) = if src_w > 0 && src_h > 0 {
                    let lhs = i64::from(src_w) * i64::from(avail_h);
                    let rhs = i64::from(avail_w) * i64::from(src_h);
                    if lhs >= rhs {
                        let dw = avail_w;
                        let dh =
                            ((i64::from(src_h) * i64::from(dw)) / i64::from(src_w)).max(1) as i32;
                        (dw, dh.min(avail_h))
                    } else {
                        let dh = avail_h;
                        let dw =
                            ((i64::from(src_w) * i64::from(dh)) / i64::from(src_h)).max(1) as i32;
                        (dw.min(avail_w), dh)
                    }
                } else {
                    (avail_w, avail_h)
                };
                let img_left = (w - draw_w) / 2;
                let img_top = chips_bar_h + pad_y + (avail_h - draw_h) / 2;
                let img_rect = RECT {
                    left: img_left,
                    top: img_top,
                    right: img_left + draw_w,
                    bottom: img_top + draw_h,
                };
                canvas.rounded_bordered_alpha(
                    RECT {
                        left: img_rect.left - 1,
                        top: img_rect.top - 1,
                        right: img_rect.right + 1,
                        bottom: img_rect.bottom + 1,
                    },
                    ctx.dip(6),
                    p.bg,
                    180,
                    p.glass_layer,
                    48,
                );
                ctx.preview.img_rect.set(img_rect);
                if ctx
                    .preview
                    .img_has_alpha
                    .is_some_and(|(id, has)| has && ctx.preview.clip_id == Some(id))
                {
                    let (c1, c2) = if ctx.dark {
                        (0x26262a, 0x323238)
                    } else {
                        (0xe4e6eb, 0xf5f6f9)
                    };
                    canvas.fill_checkerboard_rounded(img_rect, ctx.dip(5), ctx.dip(8), c1, c2);
                }
                canvas.blit_bgra_rounded_zoomed(
                    img_rect,
                    ctx.dip(5),
                    src_w,
                    src_h,
                    draw_pixels,
                    ctx.preview.img_view.zoom,
                    ctx.preview.img_view.pan_x,
                    ctx.preview.img_view.pan_y,
                );
                let img_w = img_rect.right - img_rect.left;
                if !ctx.preview.img_view.is_fit()
                    && ctx.ocr_overlay.is_none()
                    && !ctx.redact_mode
                    && img_w >= ctx.dip(114)
                {
                    let ztxt = format!("{}%", (ctx.preview.img_view.zoom * 100.0).round() as i32);
                    let zw = (canvas.measure_text_width(ctx.fonts.micro, &ztxt) + ctx.dip(12))
                        .max(ctx.dip(40));
                    let zh = ctx.dip(18);
                    let zrc = RECT {
                        left: img_rect.right - zw - ctx.dip(6),
                        top: img_rect.top + ctx.dip(6),
                        right: img_rect.right - ctx.dip(6),
                        bottom: img_rect.top + ctx.dip(6) + zh,
                    };
                    canvas.rounded_bordered_alpha(
                        zrc,
                        ctx.dip(5),
                        p.card_bg,
                        220,
                        p.card_border,
                        175,
                    );
                    canvas.text_centered(ctx.fonts.micro, p.fg, zrc, &ztxt);
                }
                if ctx.ocr_overlay.is_none()
                    && !ctx.redact_mode
                    && media_preview.is_none()
                    && img_w >= ctx.dip(62)
                {
                    let inv_rc = RECT {
                        left: img_rect.left + ctx.dip(6),
                        top: img_rect.top + ctx.dip(6),
                        right: img_rect.left + ctx.dip(52),
                        bottom: img_rect.top + ctx.dip(24),
                    };
                    if ctx.preview.img_inverted {
                        canvas.rounded_bordered_alpha(
                            inv_rc,
                            ctx.dip(5),
                            p.accent,
                            64,
                            p.accent,
                            190,
                        );
                    } else {
                        canvas.rounded_bordered_alpha(
                            inv_rc,
                            ctx.dip(5),
                            p.card_bg,
                            195,
                            p.card_border,
                            160,
                        );
                    }
                    canvas.text_centered(
                        ctx.fonts.micro,
                        if ctx.preview.img_inverted {
                            p.fg
                        } else {
                            p.secondary
                        },
                        inv_rc,
                        "Invert",
                    );
                }
                if let Some(ref ov) = ctx.ocr_overlay
                    && ctx.preview.clip_id == Some(ov.clip_id)
                {
                    // Dim image backdrop so detected text blocks stand out like Windows 11 Snipping Tool.
                    canvas.rounded_rect_alpha(img_rect, ctx.dip(5), 0x000000, 108);
                    let iw = (img_rect.right - img_rect.left).max(1) as f32;
                    let ih = (img_rect.bottom - img_rect.top).max(1) as f32;
                    let to_rc = |nr: clipvaz_core::ocr_layout::NormRect| RECT {
                        left: img_rect.left + (nr.x * iw).round() as i32,
                        top: img_rect.top + (nr.y * ih).round() as i32,
                        right: img_rect.left + (nr.right() * iw).round() as i32,
                        bottom: img_rect.top + (nr.bottom() * ih).round() as i32,
                    };
                    for (li, line) in ov.doc.lines.iter().enumerate() {
                        let lrc = to_rc(line.rect);
                        canvas.rounded_bordered_alpha(lrc, ctx.dip(3), 0xFFFFFF, 34, p.accent, 95);
                        for (wi, word) in line.words.iter().enumerate() {
                            let is_sel =
                                ov.selected.contains(&clipvaz_core::ocr_layout::WordIndex {
                                    line: li,
                                    word: wi,
                                });
                            if is_sel {
                                let wrc = to_rc(word.rect);
                                canvas.rounded_bordered_alpha(
                                    wrc,
                                    ctx.dip(2),
                                    p.accent,
                                    125,
                                    p.accent,
                                    235,
                                );
                            }
                        }
                    }
                    let (copy_all_rc, copy_sel_rc, edit_rc, eng_rc, close_rc) =
                        ocr_overlay_toolbar_rects(img_rect, !ov.selected.is_empty(), |v| {
                            ctx.dip(v)
                        });
                    let bar_rc = RECT {
                        left: copy_all_rc.left - ctx.dip(4),
                        top: copy_all_rc.top - ctx.dip(3),
                        right: close_rc.right + ctx.dip(4),
                        bottom: close_rc.bottom + ctx.dip(3),
                    };
                    canvas.rounded_bordered_alpha(
                        bar_rc,
                        ctx.dip(8),
                        0x161920,
                        240,
                        p.card_border,
                        220,
                    );
                    canvas.rounded_bordered_alpha(
                        copy_all_rc,
                        ctx.dip(5),
                        p.bg,
                        220,
                        p.card_border,
                        175,
                    );
                    draw_label_with_chevron(&mut canvas, ctx, copy_all_rc, p.fg, p.muted, "Copy");
                    if !ov.selected.is_empty() {
                        canvas.rounded_rect(copy_sel_rc, ctx.dip(5), p.accent);
                        canvas.text_centered(
                            ctx.fonts.micro,
                            contrast_ink(p.accent),
                            copy_sel_rc,
                            "Copy Selected",
                        );
                    }
                    canvas.rounded_bordered_alpha(edit_rc, ctx.dip(5), p.bg, 220, p.accent, 170);
                    canvas.text_centered(ctx.fonts.micro, p.accent, edit_rc, "Edit & Save");
                    canvas.rounded_bordered_alpha(
                        eng_rc,
                        ctx.dip(5),
                        p.bg,
                        220,
                        p.card_border,
                        175,
                    );
                    draw_label_with_chevron(
                        &mut canvas,
                        ctx,
                        eng_rc,
                        p.secondary,
                        p.muted,
                        ov.doc.engine_used.short_label(),
                    );
                    canvas.text_centered(ctx.fonts.icon_small, p.muted, close_rc, "\u{E711}");
                } else if ctx.redact_mode {
                    let (tool_rcs, dot_rcs) = annotate_toolbar_rects(img_rect, |v| ctx.dip(v));
                    let bar_rc = RECT {
                        left: tool_rcs[0].left - ctx.dip(4),
                        top: tool_rcs[0].top - ctx.dip(3),
                        right: dot_rcs[4].right + ctx.dip(5),
                        bottom: tool_rcs[0].bottom + ctx.dip(3),
                    };
                    canvas.rounded_bordered_alpha(
                        bar_rc,
                        ctx.dip(8),
                        0x161920,
                        238,
                        p.card_border,
                        220,
                    );
                    for (idx, tr) in tool_rcs.iter().enumerate() {
                        let tool = clipvaz_core::image_dib::AnnotateTool::ALL[idx];
                        let active = ctx.redact_tool == tool;
                        if active {
                            canvas.rounded_rect(*tr, ctx.dip(5), p.accent);
                        } else {
                            canvas.rounded_bordered_alpha(
                                *tr,
                                ctx.dip(5),
                                p.bg,
                                210,
                                p.card_border,
                                160,
                            );
                        }
                        canvas.text_centered(
                            ctx.fonts.micro,
                            if active { contrast_ink(p.accent) } else { p.fg },
                            *tr,
                            tool.label(),
                        );
                    }
                    for (idx, dr) in dot_rcs.iter().enumerate() {
                        let col = clipvaz_core::image_dib::ANNOTATE_COLORS[idx];
                        let active = ctx.redact_color_idx == idx;
                        let border = if active { p.accent } else { 0x6b7280 };
                        let rad = (dr.bottom - dr.top) / 2;
                        canvas.rounded_bordered_alpha(
                            *dr,
                            rad,
                            col,
                            255,
                            border,
                            if active { 255 } else { 180 },
                        );
                    }
                    if ctx.redact_dragging {
                        let (x0, y0) = ctx.redact_drag_start;
                        let (x1, y1) = ctx.redact_drag_cur;
                        let preview_col =
                            clipvaz_core::image_dib::ANNOTATE_COLORS[ctx.redact_color_idx.min(4)];
                        if ctx.redact_tool == clipvaz_core::image_dib::AnnotateTool::Blur {
                            let sel = RECT {
                                left: x0.min(x1).max(img_rect.left),
                                top: y0.min(y1).max(img_rect.top),
                                right: x0.max(x1).min(img_rect.right),
                                bottom: y0.max(y1).min(img_rect.bottom),
                            };
                            if sel.right > sel.left + 2 && sel.bottom > sel.top + 2 {
                                canvas.rounded_bordered_alpha(
                                    sel,
                                    ctx.dip(3),
                                    preview_col,
                                    32,
                                    preview_col,
                                    230,
                                );
                            }
                        } else {
                            canvas.draw_annotate_preview(
                                img_rect,
                                ctx.redact_tool,
                                (x0, y0),
                                (x1, y1),
                                preview_col,
                            );
                        }
                    }
                }
                if let Some(media) = media_preview
                    && media.kind == PreviewMediaKind::Video
                    && !media.playing
                {
                    let pill_rc = video_play_pill_rect(w, footer_top, |v| ctx.dip(v));
                    canvas.rounded_bordered_alpha(
                        pill_rc,
                        ctx.dip(14),
                        0x0b0d11,
                        210,
                        p.accent,
                        220,
                    );
                    canvas.text_centered(ctx.fonts.small, 0xffffff, pill_rc, "▶ Play");
                } else if img_bar_h > 0 {
                    paint_image_palette_bar(
                        &mut canvas,
                        ctx,
                        w,
                        footer_top - img_bar_h,
                        footer_top,
                    );
                }
            }
        }
        crate::preview_model::PreviewSurface::MediaVideo => {
            // Standalone video fallback when no thumbnail frame is loaded yet.
            let pill_rc = video_play_pill_rect(w, footer_top, |v| ctx.dip(v));
            canvas.rounded_bordered_alpha(pill_rc, ctx.dip(14), 0x0b0d11, 210, p.accent, 220);
            canvas.text_centered(ctx.fonts.small, 0xffffff, pill_rc, "▶ Play");
        }
        crate::preview_model::PreviewSurface::Batch
        | crate::preview_model::PreviewSurface::Sensitive
        | crate::preview_model::PreviewSurface::Model3D
        | crate::preview_model::PreviewSurface::MediaAudio
        | crate::preview_model::PreviewSurface::Font
        | crate::preview_model::PreviewSurface::Image
        | crate::preview_model::PreviewSurface::RichText
        | crate::preview_model::PreviewSurface::PlainText => {
            if !ctx.scratchpad_active
                && let Some(plan) = resolve_dock_plan_for_ctx(ctx, None)
            {
                let dock_h = ctx.dip(plan.height_dip);
                let body_bottom = (footer_top - dock_h).max(content_top_y + ctx.dip(48));
                paint_smart_card_dock(&mut canvas, ctx, &plan, w, body_bottom, footer_top);
            }
        }
    }

    let is_dirty = ctx.preview.dirty;
    let has_sel = ctx.preview.sel_chars > 0;
    let active = is_dirty || has_sel;
    canvas.fill_rect_alpha(
        RECT {
            left: 0,
            top: footer_top,
            right: w,
            bottom: footer_top + 1,
        },
        if active { p.accent } else { p.glass_layer },
        if active { 76 } else { 22 },
    );
    if let Some(err) = ctx.inline_find.error
        && ctx.inline_find.open
    {
        canvas.text(
            ctx.fonts.micro,
            0xF87171,
            RECT {
                left: ctx.dip(10),
                top: footer_top,
                right: w - ctx.dip(56),
                bottom: h,
            },
            err,
        );
        if !ctx.preview.text.is_empty() {
            let find_rc = RECT {
                left: w - ctx.dip(10) - ctx.dip(38),
                top: footer_top + ctx.dip(4),
                right: w - ctx.dip(10),
                bottom: h - ctx.dip(4),
            };
            canvas.rounded_bordered_alpha(find_rc, ctx.dip(4), p.keycap, 210, p.keycap_border, 200);
            canvas.text_centered(ctx.fonts.micro, p.secondary, find_rc, "Find");
        }
    } else if let Some(anim) = anim_preview {
        let avg_ms = anim
            .delays_ms
            .iter()
            .map(|&d| u32::from(d))
            .sum::<u32>()
            .checked_div(anim.delays_ms.len() as u32)
            .unwrap_or(80)
            .max(1);
        let fps = (1000 / avg_ms).max(1);
        let meta = format!(
            "GIF · {}×{} · {}f · {fps} FPS",
            anim.orig_width,
            anim.orig_height,
            anim.frames_bgra.len()
        );
        canvas.text(
            ctx.fonts.micro,
            p.secondary,
            RECT {
                left: ctx.dip(10),
                top: footer_top,
                right: w - ctx.dip(92),
                bottom: h,
            },
            &meta,
        );
    } else if let Some(font) = font_preview {
        canvas.text(
            ctx.fonts.micro,
            p.secondary,
            RECT {
                left: ctx.dip(10),
                top: footer_top,
                right: (w - ctx.dip(100)).max(ctx.dip(40)),
                bottom: h,
            },
            &font.summary,
        );
        let pill = font_mode_pill_rect(w, footer_top, h, |v| ctx.dip(v));
        canvas.rounded_bordered_alpha(pill, ctx.dip(4), p.keycap, 210, p.keycap_border, 200);
        canvas.text_centered(
            ctx.fonts.micro,
            p.secondary,
            pill,
            if ctx.preview.font_glyph_mode {
                "Specimen"
            } else {
                "Glyphs"
            },
        );
    } else if let Some(p3d) = model3d_preview {
        let meta = format!(
            "{} · {} tris · {} verts",
            p3d.mesh.format.label(),
            p3d.mesh.triangles.len(),
            p3d.mesh.vertices.len()
        );
        canvas.text(
            ctx.fonts.micro,
            p.secondary,
            RECT {
                left: ctx.dip(10),
                top: footer_top,
                right: w - ctx.dip(84),
                bottom: h,
            },
            &meta,
        );
        let badge_w = ctx.dip(68);
        let badge_rect = RECT {
            left: w - ctx.dip(10) - badge_w,
            top: footer_top + ctx.dip(4),
            right: w - ctx.dip(10),
            bottom: h - ctx.dip(4),
        };
        canvas.rounded_bordered_alpha(badge_rect, ctx.dip(5), p.accent, 42, p.accent, 115);
        canvas.text_centered(ctx.fonts.micro, p.fg, badge_rect, "3D Live");
    } else if let Some(media) = media_preview {
        let vol_pct = media.volume / 10;
        let left_meta = if let Some(ref err) = media.error_msg {
            err.clone()
        } else if media.duration_ms > 0 {
            format!(
                "{} · {} / {} · Vol {vol_pct}%",
                if media.kind == PreviewMediaKind::Video {
                    "Video"
                } else {
                    "Audio"
                },
                format_media_time_ms(media.position_ms),
                format_media_time_ms(media.duration_ms)
            )
        } else {
            format!("{} · Vol {vol_pct}%", media.summary)
        };
        let left_meta_right = if media.kind == PreviewMediaKind::Video {
            w - ctx.dip(136)
        } else {
            w - ctx.dip(62)
        };
        canvas.text(
            ctx.fonts.micro,
            p.secondary,
            RECT {
                left: ctx.dip(10),
                top: footer_top,
                right: left_meta_right.max(ctx.dip(40)),
                bottom: h,
            },
            &left_meta,
        );
        if media.kind == PreviewMediaKind::Audio {
            let loop_rc = RECT {
                left: w - ctx.dip(10) - ctx.dip(46),
                top: footer_top + ctx.dip(4),
                right: w - ctx.dip(10),
                bottom: h - ctx.dip(4),
            };
            if media.looping {
                canvas.rounded_bordered_alpha(loop_rc, ctx.dip(4), p.accent, 52, p.accent, 160);
            } else {
                canvas.rounded_bordered_alpha(
                    loop_rc,
                    ctx.dip(4),
                    p.keycap,
                    210,
                    p.keycap_border,
                    200,
                );
            }
            canvas.text_centered(
                ctx.fonts.micro,
                if media.looping { p.fg } else { p.secondary },
                loop_rc,
                "Loop",
            );
        } else if media.kind == PreviewMediaKind::Video {
            let btn_rc = RECT {
                left: w - ctx.dip(10) - ctx.dip(68),
                top: footer_top + ctx.dip(4),
                right: w - ctx.dip(10),
                bottom: h - ctx.dip(4),
            };
            let loop_rc = RECT {
                left: btn_rc.left - ctx.dip(6) - ctx.dip(46),
                top: footer_top + ctx.dip(4),
                right: btn_rc.left - ctx.dip(6),
                bottom: h - ctx.dip(4),
            };
            if media.looping {
                canvas.rounded_bordered_alpha(loop_rc, ctx.dip(4), p.accent, 52, p.accent, 160);
            } else {
                canvas.rounded_bordered_alpha(
                    loop_rc,
                    ctx.dip(4),
                    p.keycap,
                    210,
                    p.keycap_border,
                    200,
                );
            }
            canvas.text_centered(
                ctx.fonts.micro,
                if media.looping { p.fg } else { p.secondary },
                loop_rc,
                "Loop",
            );
            canvas.rounded_bordered_alpha(btn_rc, ctx.dip(5), p.accent, 44, p.accent, 130);
            canvas.text_centered(
                ctx.fonts.micro,
                p.fg,
                btn_rc,
                if media.playing {
                    "⏸ Pause"
                } else {
                    "▶ Play"
                },
            );
        }
    } else if let Some(thumb) = image_preview {
        if ctx.redact_mode {
            let lbl = if ctx.redact_box_count == 0 {
                format!("Drag to {}", ctx.redact_tool.label().to_ascii_lowercase())
            } else {
                format!(
                    "{} edit{}",
                    ctx.redact_box_count,
                    if ctx.redact_box_count == 1 { "" } else { "s" }
                )
            };
            canvas.text(
                ctx.fonts.micro,
                p.accent,
                RECT {
                    left: ctx.dip(10),
                    top: footer_top,
                    right: w - ctx.dip(116),
                    bottom: h,
                },
                &lbl,
            );
            let (reset_rc, copy_rc) =
                preview_scratchpad_pill_rects(w, footer_top, h, |v| ctx.dip(v));
            canvas.rounded_bordered_alpha(
                reset_rc,
                ctx.dip(4),
                p.keycap,
                210,
                p.keycap_border,
                200,
            );
            canvas.text_centered(
                ctx.fonts.micro,
                p.secondary,
                reset_rc,
                if ctx.redact_box_count == 0 {
                    "Done"
                } else {
                    "Reset"
                },
            );
            canvas.rounded_rect(copy_rc, ctx.dip(5), p.accent);
            canvas.text_centered(ctx.fonts.micro, contrast_ink(p.accent), copy_rc, "Copy ↵");
        } else if let Some(tp) = ctx
            .trim_preview
            .as_ref()
            .filter(|tp| ctx.preview.clip_id == Some(tp.clip_id))
        {
            let save_rc = RECT {
                left: w - ctx.dip(10) - ctx.dip(70),
                top: footer_top + ctx.dip(4),
                right: w - ctx.dip(10),
                bottom: h - ctx.dip(4),
            };
            let cancel_rc = RECT {
                left: save_rc.left - ctx.dip(5) - ctx.dip(48),
                top: footer_top + ctx.dip(4),
                right: save_rc.left - ctx.dip(5),
                bottom: h - ctx.dip(4),
            };
            let toggle_rc = RECT {
                left: cancel_rc.left - ctx.dip(5) - ctx.dip(52),
                top: footer_top + ctx.dip(4),
                right: cancel_rc.left - ctx.dip(5),
                bottom: h - ctx.dip(4),
            };
            let info = if tp.show_after {
                format!(
                    "After · {}×{} → {}×{}",
                    tp.orig_w, tp.orig_h, tp.trim_w, tp.trim_h
                )
            } else {
                format!("Before · {}×{}", tp.orig_w, tp.orig_h)
            };
            canvas.text(
                ctx.fonts.micro,
                p.accent,
                RECT {
                    left: ctx.dip(10),
                    top: footer_top,
                    right: toggle_rc.left - ctx.dip(6),
                    bottom: h,
                },
                &info,
            );
            canvas.rounded_bordered_alpha(toggle_rc, ctx.dip(4), p.keycap, 215, p.accent, 150);
            canvas.text_centered(
                ctx.fonts.micro,
                p.fg,
                toggle_rc,
                if tp.show_after { "Before" } else { "After" },
            );
            canvas.rounded_bordered_alpha(
                cancel_rc,
                ctx.dip(4),
                p.keycap,
                210,
                p.keycap_border,
                200,
            );
            canvas.text_centered(ctx.fonts.micro, p.secondary, cancel_rc, "Cancel");
            canvas.rounded_rect(save_rc, ctx.dip(5), p.accent);
            canvas.text_centered(
                ctx.fonts.micro,
                contrast_ink(p.accent),
                save_rc,
                "Save Clip",
            );
        } else if let Some(ref ov) = ctx.ocr_overlay
            && ctx.preview.clip_id == Some(ov.clip_id)
        {
            let lbl = if ov.selected.is_empty() {
                format!(
                    "Text Extractor · {} words · Drag on image to select",
                    ov.doc.word_count()
                )
            } else {
                format!(
                    "{} word{} selected · Copy Selected or Edit & Save",
                    ov.selected.len(),
                    if ov.selected.len() == 1 { "" } else { "s" }
                )
            };
            canvas.text(
                ctx.fonts.micro,
                p.accent,
                RECT {
                    left: ctx.dip(10),
                    top: footer_top,
                    right: w - ctx.dip(10),
                    bottom: h,
                },
                &lbl,
            );
        } else {
            let footer_rects =
                crate::popup_layout::preview_footer_image_rects(w, footer_top, h, |v| ctx.dip(v));
            let kb = (thumb.byte_len / 1024).max(1);
            let meta = format!("{}×{} · {kb} KB", thumb.orig_width, thumb.orig_height);
            canvas.text(
                ctx.fonts.micro,
                p.secondary,
                RECT {
                    left: ctx.dip(10),
                    top: footer_top,
                    right: (footer_rects.ocr_rc.left - ctx.dip(6)).max(ctx.dip(40)),
                    bottom: h,
                },
                &meta,
            );
            let badge_rect = footer_rects.badge_rc;
            let redact_rc = footer_rects.redact_rc;
            let ocr_rc = footer_rects.ocr_rc;
            let ocr_busy = ctx
                .bg_op
                .as_ref()
                .is_some_and(|op| op.label.contains("Reading text"));
            canvas.rounded_bordered_alpha(ocr_rc, ctx.dip(4), p.accent, 34, p.accent, 135);
            canvas.text_centered(
                ctx.fonts.micro,
                p.accent,
                ocr_rc,
                if ocr_busy {
                    "Scanning…"
                } else {
                    "Extract Text"
                },
            );
            canvas.rounded_bordered_alpha(
                redact_rc,
                ctx.dip(4),
                p.keycap,
                210,
                p.keycap_border,
                200,
            );
            canvas.text_centered(ctx.fonts.micro, p.secondary, redact_rc, "Annotate");
            canvas.rounded_bordered_alpha(badge_rect, ctx.dip(5), p.accent, 42, p.accent, 115);
            canvas.text_centered(ctx.fonts.micro, p.fg, badge_rect, "Enter paste");
        }
    } else if ctx.scratchpad_active {
        canvas.text(
            ctx.fonts.micro,
            p.accent,
            RECT {
                left: ctx.dip(10),
                top: footer_top,
                right: w - ctx.dip(120),
                bottom: h,
            },
            "Quick Scratchpad",
        );
        let (clr_rc, paste_rc) = preview_scratchpad_pill_rects(w, footer_top, h, |v| ctx.dip(v));
        canvas.rounded_bordered_alpha(clr_rc, ctx.dip(4), p.keycap, 210, p.keycap_border, 200);
        canvas.text_centered(ctx.fonts.micro, p.secondary, clr_rc, "Clear");
        canvas.rounded_rect(paste_rc, ctx.dip(5), p.accent);
        canvas.text_centered(ctx.fonts.micro, contrast_ink(p.accent), paste_rc, "Paste ↵");
    } else if is_dirty {
        let badge_w = ctx.dip(58);
        let badge_rect = RECT {
            left: w - ctx.dip(10) - badge_w,
            top: footer_top + ctx.dip(4),
            right: w - ctx.dip(10),
            bottom: h - ctx.dip(4),
        };
        let left_limit = if rich_preview.is_some_and(|d| d.kind.code_lang().is_some()) {
            paint_code_fmt_pills(
                &mut canvas,
                ctx,
                badge_rect.left - ctx.dip(6),
                footer_top,
                h,
            ) - ctx.dip(6)
        } else {
            badge_rect.left - ctx.dip(6)
        };
        if left_limit > ctx.dip(36) {
            canvas.text(
                ctx.fonts.micro,
                p.accent,
                RECT {
                    left: ctx.dip(10),
                    top: footer_top,
                    right: left_limit,
                    bottom: h,
                },
                "Edited · Shift+↵ newline",
            );
        }
        canvas.rounded_bordered_alpha(badge_rect, ctx.dip(5), p.accent, 52, p.accent, 140);
        canvas.text_centered(ctx.fonts.micro, p.fg, badge_rect, "Save ↵");
    } else if has_sel {
        // All selection actions live in the floating overlay bar to avoid footer duplication.
        let sel_label = format!("{} selected", ctx.preview.sel_chars);
        canvas.text(
            ctx.fonts.micro,
            p.accent,
            RECT {
                left: ctx.dip(10),
                top: footer_top,
                right: w - ctx.dip(10),
                bottom: h,
            },
            &sel_label,
        );
    } else if let Some(doc) = rich_preview {
        let (raw_rc, ren_rc) = preview_mode_pill_rects(w, footer_top, h, |v| ctx.dip(v));
        let find_right = if doc.kind.code_lang().is_some() && w < ctx.dip(380) {
            let fmt_rc = RECT {
                left: raw_rc.left - ctx.dip(6) - ctx.dip(58),
                top: footer_top + ctx.dip(4),
                right: raw_rc.left - ctx.dip(6),
                bottom: h - ctx.dip(4),
            };
            canvas.rounded_bordered_alpha(fmt_rc, ctx.dip(4), p.keycap, 210, p.keycap_border, 200);
            draw_label_with_chevron(&mut canvas, ctx, fmt_rc, p.secondary, p.muted, "Format");
            fmt_rc.left - ctx.dip(4)
        } else if doc.kind.code_lang().is_some() {
            paint_code_fmt_pills(&mut canvas, ctx, raw_rc.left - ctx.dip(6), footer_top, h)
                - ctx.dip(4)
        } else {
            raw_rc.left - ctx.dip(6)
        };
        let mut badge_right = find_right - ctx.dip(6);
        if !ctx.preview.text.is_empty() && find_right > ctx.dip(110) {
            let find_rc = RECT {
                left: find_right - ctx.dip(36),
                top: footer_top + ctx.dip(4),
                right: find_right,
                bottom: h - ctx.dip(4),
            };
            canvas.rounded_bordered_alpha(find_rc, ctx.dip(4), p.keycap, 210, p.keycap_border, 200);
            canvas.text_centered(ctx.fonts.micro, p.secondary, find_rc, "Find");
            badge_right = find_rc.left - ctx.dip(6);
        }
        if ctx.preview.is_file_list && ctx.preview.file_count > 1 {
            let stepper_right = active_footer_stepper_right(ctx, w, footer_top, h, |v| ctx.dip(v));
            let (prev_rc, lbl_rc, next_rc) =
                file_stepper_rects(stepper_right, footer_top, h, |v| ctx.dip(v));
            let lbl = format!("{}/{}", ctx.preview.file_index + 1, ctx.preview.file_count);
            canvas.rounded_bordered_alpha(prev_rc, ctx.dip(4), p.keycap, 210, p.keycap_border, 200);
            canvas.text_centered(ctx.fonts.micro, p.secondary, prev_rc, "‹");
            canvas.text_centered(ctx.fonts.micro, p.subtle, lbl_rc, &lbl);
            canvas.rounded_bordered_alpha(next_rc, ctx.dip(4), p.keycap, 210, p.keycap_border, 200);
            canvas.text_centered(ctx.fonts.micro, p.secondary, next_rc, "›");
            badge_right = prev_rc.left - ctx.dip(6);
        }
        if badge_right > ctx.dip(42) {
            let badge_lbl = if doc.kind.code_lang().is_some() && badge_right > ctx.dip(130) {
                format!("{} · Alt+L", doc.kind.badge())
            } else {
                doc.kind.badge().to_owned()
            };
            canvas.text(
                ctx.fonts.micro,
                p.accent,
                RECT {
                    left: ctx.dip(10),
                    top: footer_top,
                    right: badge_right,
                    bottom: h,
                },
                &badge_lbl,
            );
        }
        let raw_on = !ctx.preview.render_mode;
        if raw_on {
            canvas.rounded_bordered_alpha(raw_rc, ctx.dip(4), p.accent, 44, p.accent, 130);
        } else {
            canvas.rounded_bordered_alpha(raw_rc, ctx.dip(4), p.keycap, 210, p.keycap_border, 200);
        }
        canvas.text_centered(
            ctx.fonts.micro,
            if raw_on { p.fg } else { p.muted },
            raw_rc,
            "Raw",
        );
        if !raw_on {
            canvas.rounded_bordered_alpha(ren_rc, ctx.dip(4), p.accent, 44, p.accent, 130);
        } else {
            canvas.rounded_bordered_alpha(ren_rc, ctx.dip(4), p.keycap, 210, p.keycap_border, 200);
        }
        canvas.text_centered(
            ctx.fonts.micro,
            if !raw_on { p.fg } else { p.muted },
            ren_rc,
            "View",
        );
    } else {
        let active_note = ctx
            .preview
            .note
            .as_ref()
            .filter(|(id, _)| ctx.preview.clip_id == Some(*id))
            .map(|(_, n)| n.as_str());
        let stats_lbl = if let Some(note) = active_note {
            let short: String = note.chars().take(42).collect();
            if note.chars().count() > 42 {
                format!("Label: {short}…")
            } else {
                format!("Label: {short}")
            }
        } else if ctx.preview.oversized {
            "Large text · Showing preview".to_owned()
        } else if !ctx.preview.text.is_empty() {
            let resolved = clipvaz_core::type_registry::analyze_clip(
                &clipvaz_core::type_registry::ClassifyInput {
                    container: Some(if ctx.preview.is_file_list {
                        clipvaz_core::type_registry::RawContainer::FileDrop
                    } else {
                        clipvaz_core::type_registry::RawContainer::Text
                    }),
                    text: &ctx.preview.text,
                    file_path: if ctx.preview.is_file_list {
                        Some(&ctx.preview.file_raw)
                    } else {
                        None
                    },
                    byte_len: ctx.preview.text.len() as u64,
                    ..Default::default()
                },
            )
            .clip_type;
            let stats = crate::preview_cards::TextStats::compute(&ctx.preview.text).format_footer();
            if resolved.semantic == clipvaz_core::type_registry::SemanticType::PlainText {
                stats
            } else {
                format!("{} · {stats}", resolved.badge)
            }
        } else if ctx.preview.is_file_list {
            let info = crate::preview_cards::parse_file_card_info(&ctx.preview.file_raw);
            if info.is_pdf {
                "PDF Document".to_owned()
            } else {
                "File Preview".to_owned()
            }
        } else {
            "Click to edit or select".to_owned()
        };
        let show_open_with = plain_footer_open_with_allowed(ctx);
        let show_stepper = ctx.preview.is_file_list && ctx.preview.file_count > 1;
        let find_rc = plain_footer_find_rect(w, footer_top, h, show_open_with, |v| ctx.dip(v));
        let stepper_right = plain_footer_stepper_right(
            w,
            footer_top,
            h,
            show_open_with,
            !ctx.preview.text.is_empty(),
            |v| ctx.dip(v),
        );
        let right_reserve = if show_stepper {
            let (prev_rc, _, _) = file_stepper_rects(stepper_right, footer_top, h, |v| ctx.dip(v));
            (w - prev_rc.left + ctx.dip(6)).max(ctx.dip(92))
        } else if !ctx.preview.text.is_empty() {
            (w - find_rc.left + ctx.dip(6)).max(ctx.dip(56))
        } else if show_open_with {
            ctx.dip(92)
        } else {
            ctx.dip(16)
        };
        let footer_lbl = if !ctx.preview.text.is_empty()
            && crate::rich_edit::is_available()
            && w - right_reserve > ctx.dip(220)
        {
            format!("{stats_lbl} · Alt+Z")
        } else {
            stats_lbl
        };
        canvas.text(
            ctx.fonts.micro,
            p.subtle,
            RECT {
                left: ctx.dip(10),
                top: footer_top,
                right: (w - right_reserve).max(ctx.dip(40)),
                bottom: h,
            },
            &footer_lbl,
        );
        if show_stepper {
            let (prev_rc, lbl_rc, next_rc) =
                file_stepper_rects(stepper_right, footer_top, h, |v| ctx.dip(v));
            let lbl = format!("{}/{}", ctx.preview.file_index + 1, ctx.preview.file_count);
            canvas.rounded_bordered_alpha(prev_rc, ctx.dip(4), p.keycap, 210, p.keycap_border, 200);
            canvas.text_centered(ctx.fonts.micro, p.secondary, prev_rc, "‹");
            canvas.text_centered(ctx.fonts.micro, p.subtle, lbl_rc, &lbl);
            canvas.rounded_bordered_alpha(next_rc, ctx.dip(4), p.keycap, 210, p.keycap_border, 200);
            canvas.text_centered(ctx.fonts.micro, p.secondary, next_rc, "›");
        }
        if show_open_with {
            let ow_rc = open_with_pill_rect(w, footer_top, h, |v| ctx.dip(v));
            canvas.rounded_bordered_alpha(ow_rc, ctx.dip(4), p.keycap, 210, p.keycap_border, 200);
            canvas.text_centered(ctx.fonts.micro, p.secondary, ow_rc, "Open With…");
        }
        if !ctx.preview.text.is_empty() {
            canvas.rounded_bordered_alpha(find_rc, ctx.dip(4), p.keycap, 210, p.keycap_border, 200);
            canvas.text_centered(ctx.fonts.micro, p.secondary, find_rc, "Find");
        }
    }

    let b_hex = p.accent;
    let b_alpha = 88;
    canvas.fill_rect_alpha(
        RECT {
            left: 0,
            top: 0,
            right: w,
            bottom: 1,
        },
        b_hex,
        b_alpha,
    );
    canvas.fill_rect_alpha(
        RECT {
            left: 0,
            top: h - 1,
            right: w,
            bottom: h,
        },
        b_hex,
        b_alpha,
    );
    canvas.fill_rect_alpha(
        RECT {
            left: 0,
            top: 0,
            right: 1,
            bottom: h,
        },
        b_hex,
        b_alpha,
    );
    canvas.fill_rect_alpha(
        RECT {
            left: w - 1,
            top: 0,
            right: w,
            bottom: h,
        },
        b_hex,
        b_alpha,
    );

    if ctx.preview.resize_hovered {
        let grip_w = ctx.dip(2).max(2);
        let (gx0, gx1) = match ctx.preview.dock_side {
            crate::popup_layout::PreviewDockSide::Right => (w - grip_w, w),
            crate::popup_layout::PreviewDockSide::Left => (0, grip_w),
        };
        canvas.fill_rect_alpha(
            RECT {
                left: gx0,
                top: 0,
                right: gx1,
                bottom: h,
            },
            p.accent,
            195,
        );
        let pill_h = ctx.dip(36).min((h - ctx.dip(24)).max(16));
        let pill_y = (h - pill_h) / 2;
        let pill_w = ctx.dip(3).max(3);
        let (px0, px1) = match ctx.preview.dock_side {
            crate::popup_layout::PreviewDockSide::Right => {
                (w - pill_w - ctx.dip(2), w - ctx.dip(2))
            }
            crate::popup_layout::PreviewDockSide::Left => (ctx.dip(2), ctx.dip(2) + pill_w),
        };
        canvas.rounded_rect_alpha(
            RECT {
                left: px0,
                top: pill_y,
                right: px1,
                bottom: pill_y + pill_h,
            },
            pill_w,
            p.accent,
            235,
        );
    }

    canvas.blit(dst);
    *ctx.preview_canvas.borrow_mut() = Some(canvas);
    unsafe { EndPaint(hwnd, &ps) };
}

/// Shared geometry for the inline Find & Replace bar inside the preview panel.
#[derive(Clone, Copy)]
pub(crate) struct InlineFindLayout {
    pub toggle_rc: RECT,
    pub find_input: RECT,
    pub case_rc: RECT,
    pub regex_rc: RECT,
    pub count_rc: RECT,
    pub prev_rc: RECT,
    pub next_rc: RECT,
    pub close_rc: RECT,
    pub replace_input: Option<RECT>,
    pub replace_one_rc: Option<RECT>,
    pub replace_all_rc: Option<RECT>,
    pub compact: bool,
}

/// Resolves the single winning `SmartCardPlan` for the current preview context.
pub(crate) fn resolve_dock_plan_for_ctx(
    ctx: &WindowCtx,
    doc: Option<&clipvaz_core::rich_preview::RichPreviewDoc>,
) -> Option<crate::preview_dock::SmartCardPlan> {
    let undo_action_label = ctx
        .preview
        .undo_backup
        .as_ref()
        .filter(|(id, _, _)| ctx.preview.clip_id == Some(*id))
        .map(|(_, _, lbl)| lbl.as_str());
    let active_convert_matches = ctx
        .active_convert
        .as_ref()
        .is_some_and(|a| Some(a.clip_id) == ctx.preview.clip_id && a.result_bar_text().is_some());
    crate::preview_dock::resolve_smart_card_plan(&crate::preview_dock::SmartCardInput {
        preview_text: &ctx.preview.text,
        doc,
        sensitive: ctx.preview.sensitive_item,
        scratchpad_active: ctx.scratchpad_active,
        redact_mode: ctx.redact_mode,
        undo_action_label,
        is_file_list: ctx.preview.is_file_list,
        file_raw: &ctx.preview.file_raw,
        active_convert_matches,
        table_fmt: ctx.preview.table_fmt,
        table_transposed: ctx.preview.table_transposed,
        table_sort: ctx.preview.table_sort,
        finance_region: ctx.finance_region,
        unit_ctx: ctx.unit_ctx,
    })
}

/// Computes vertical height in pixels reserved for Smart Cards at the bottom of the preview body.
pub(crate) fn compute_smart_card_dock_h(
    ctx: &WindowCtx,
    doc: Option<&clipvaz_core::rich_preview::RichPreviewDoc>,
) -> i32 {
    resolve_dock_plan_for_ctx(ctx, doc).map_or(0, |plan| ctx.dip(plan.height_dip))
}

struct CardPillSpec<'a> {
    rect: RECT,
    radius_dip: i32,
    label: &'a str,
    copied: bool,
    accent: bool,
}

fn draw_card_pill_button(
    canvas: &mut Canvas,
    ctx: &WindowCtx,
    hits: &mut Vec<(RECT, crate::preview_cards::PreviewCardAction)>,
    spec: CardPillSpec<'_>,
    action: crate::preview_cards::PreviewCardAction,
) {
    let p = ctx.palette;
    let (bg, bg_a, border, border_a, fg) = if spec.copied {
        (0x10b981, 42, 0x10b981, 145, 0x34d399)
    } else if spec.accent {
        (p.accent, 44, p.accent, 145, p.fg)
    } else {
        (p.card_bg, 220, p.card_border, 205, p.fg)
    };
    canvas.rounded_bordered_alpha(
        spec.rect,
        ctx.dip(spec.radius_dip),
        bg,
        bg_a,
        border,
        border_a,
    );
    canvas.text_centered(ctx.fonts.micro, fg, spec.rect, spec.label);
    hits.push((spec.rect, action));
}

/// Computes single-row horizontal button rects that stop cleanly before `max_right`.
fn flow_row_button_rects(
    start_x: i32,
    y: i32,
    height: i32,
    gap: i32,
    max_right: i32,
    widths: &[i32],
) -> Vec<RECT> {
    let mut out = Vec::with_capacity(widths.len());
    let mut x = start_x;
    for &w in widths {
        if w <= 0 || x + w > max_right {
            break;
        }
        out.push(RECT {
            left: x,
            top: y,
            right: x + w,
            bottom: y + height,
        });
        x += w + gap;
    }
    out
}

/// Paints Smart Cards from a precomputed `SmartCardPlan` (zero re-parsing),
/// strictly clipped vertically to `[top, bottom]` so short windows cannot bleed over the footer.
fn paint_smart_card_dock(
    canvas: &mut Canvas,
    ctx: &WindowCtx,
    plan: &crate::preview_dock::SmartCardPlan,
    w: i32,
    top: i32,
    bottom: i32,
) {
    if bottom <= top {
        return;
    }
    canvas.set_clip_y(top, bottom);
    paint_smart_card_dock_inner(canvas, ctx, plan, w, top, bottom);
    canvas.clear_clip_y();
}

fn paint_smart_card_dock_inner(
    canvas: &mut Canvas,
    ctx: &WindowCtx,
    plan: &crate::preview_dock::SmartCardPlan,
    w: i32,
    top: i32,
    bottom: i32,
) {
    use crate::preview_dock::SmartCardPayload;
    let p = ctx.palette;
    let m = ctx.dip(10);
    canvas.fill_rect_alpha(
        RECT {
            left: m,
            top,
            right: w - m,
            bottom: top + 1,
        },
        p.hairline,
        180,
    );
    let mut hits = ctx.preview.card_hits.borrow_mut();

    // 0. In-Place Preview Result Bar (`✓ {label}` · `← Back` · `Copy` · `Paste ↵`)
    if let SmartCardPayload::Undo {
        action_label: action_lbl,
    } = &plan.payload
    {
        let btn_h = ctx.dip(22);
        let btn_y = top + ((bottom - top - btn_h) / 2).max(2);
        let paste_rc = RECT {
            left: w - m - ctx.dip(58),
            top: btn_y,
            right: w - m,
            bottom: btn_y + btn_h,
        };
        let copy_rc = RECT {
            left: paste_rc.left - ctx.dip(5) - ctx.dip(52),
            top: btn_y,
            right: paste_rc.left - ctx.dip(5),
            bottom: btn_y + btn_h,
        };
        let back_rc = RECT {
            left: copy_rc.left - ctx.dip(5) - ctx.dip(56),
            top: btn_y,
            right: copy_rc.left - ctx.dip(5),
            bottom: btn_y + btn_h,
        };
        let lbl_rc = RECT {
            left: m,
            top: btn_y,
            right: (back_rc.left - ctx.dip(6)).max(m + ctx.dip(20)),
            bottom: btn_y + btn_h,
        };
        canvas.text(
            ctx.fonts.micro,
            0x34d399,
            lbl_rc,
            &format!("✓ {action_lbl}"),
        );
        let copied = ctx.is_card_copied("preview_tx_copy");
        draw_card_pill_button(
            canvas,
            ctx,
            &mut hits,
            CardPillSpec {
                rect: back_rc,
                radius_dip: 5,
                label: "← Back",
                copied: false,
                accent: false,
            },
            crate::preview_cards::PreviewCardAction::UndoPreviewTransform,
        );
        draw_card_pill_button(
            canvas,
            ctx,
            &mut hits,
            CardPillSpec {
                rect: copy_rc,
                radius_dip: 5,
                label: if copied { "✓ Done" } else { "Copy" },
                copied,
                accent: false,
            },
            crate::preview_cards::PreviewCardAction::CopyPreviewText,
        );
        draw_card_pill_button(
            canvas,
            ctx,
            &mut hits,
            CardPillSpec {
                rect: paste_rc,
                radius_dip: 5,
                label: "Paste ↵",
                copied: false,
                accent: true,
            },
            crate::preview_cards::PreviewCardAction::PastePreviewText,
        );
        return;
    }

    // 0a. Color Harmonies Strip (skip in rendered Color Inspector mode where swatches already appear)
    if let SmartCardPayload::ColorHarmony { rgb } = plan.payload {
        if ctx.preview.render_mode {
            return;
        }
        let harmonies = crate::preview_cards::compute_harmony_scheme(rgb, ctx.color_harmony_scheme);
        let gap = ctx.dip(5);
        let cnt = harmonies.len().max(1) as i32;
        let sw_w = ((w - m * 2 - gap * (cnt - 1)) / cnt).max(36);
        let sw_h = ctx.dip(28);
        let sy = top + ctx.dip(8);
        for (idx, (lbl, hrgb)) in harmonies.iter().enumerate() {
            let sx = m + (idx as i32) * (sw_w + gap);
            let r = RECT {
                left: sx,
                top: sy,
                right: sx + sw_w,
                bottom: sy + sw_h,
            };
            let key = format!("harm_{idx}");
            let hex = format!("#{hrgb:06X}");
            let copied = ctx.is_card_copied(&key);
            canvas.rounded_bordered_alpha(r, ctx.dip(5), *hrgb, 235, p.card_border, 190);
            let ink = contrast_ink(*hrgb);
            if copied {
                canvas.text_centered(ctx.fonts.icon_small, ink, r, "\u{E73E}");
            } else {
                canvas.text_centered(ctx.fonts.micro, ink, r, lbl);
            }
            hits.push((
                r,
                crate::preview_cards::PreviewCardAction::CopyValue { key, value: hex },
            ));
        }
        return;
    }

    // 0b. Interactive URL Query Params Table (toggle per-param + Copy Rebuilt URL + QR)
    if let SmartCardPayload::UrlQueryParams { breakdown: bd } = &plan.payload {
        let cid = ctx.preview.clip_id.unwrap_or(0);
        let mut ry = top + ctx.dip(5);
        let row_h = ctx.dip(18);
        for (idx, (k, v, is_tracker)) in bd.params.iter().take(4).enumerate() {
            let disabled = ctx.preview.url_disabled_params.contains(&idx);
            let r = RECT {
                left: m,
                top: ry,
                right: w - m,
                bottom: ry + row_h,
            };
            let check_glyph = if disabled { "\u{E739}" } else { "\u{E73A}" };
            let txt = format!("{k}={v}");
            let col = if disabled {
                p.subtle
            } else if *is_tracker {
                0xfbbf24
            } else {
                p.secondary
            };
            let chk_w = ctx.dip(14);
            canvas.text_centered(
                ctx.fonts.icon_small,
                col,
                RECT {
                    left: r.left,
                    top: r.top,
                    right: r.left + chk_w,
                    bottom: r.bottom,
                },
                check_glyph,
            );
            canvas.text(
                ctx.fonts.micro,
                col,
                RECT {
                    left: r.left + chk_w + ctx.dip(2),
                    top: r.top,
                    right: r.right,
                    bottom: r.bottom,
                },
                &txt,
            );
            hits.push((
                r,
                crate::preview_cards::PreviewCardAction::UrlToggleParam(idx),
            ));
            ry += row_h + ctx.dip(2);
        }
        let btn_y = bottom - ctx.dip(24);
        let btn_h = ctx.dip(20);
        let qr_x = if ctx.preview.render_mode {
            m
        } else {
            let copied = ctx.is_card_copied("url_rebuilt");
            let copy_rc = RECT {
                left: m,
                top: btn_y,
                right: m + ctx.dip(84),
                bottom: btn_y + btn_h,
            };
            draw_card_pill_button(
                canvas,
                ctx,
                &mut hits,
                CardPillSpec {
                    rect: copy_rc,
                    radius_dip: 4,
                    label: if copied { "✓ Copied" } else { "Copy Clean" },
                    copied,
                    accent: true,
                },
                crate::preview_cards::PreviewCardAction::UrlCopyRebuilt,
            );
            copy_rc.right + ctx.dip(6)
        };

        let qr_rc = RECT {
            left: qr_x,
            top: btn_y,
            right: qr_x + ctx.dip(42),
            bottom: btn_y + btn_h,
        };
        draw_card_pill_button(
            canvas,
            ctx,
            &mut hits,
            CardPillSpec {
                rect: qr_rc,
                radius_dip: 4,
                label: "QR",
                copied: false,
                accent: false,
            },
            crate::preview_cards::PreviewCardAction::UrlShowQr(cid),
        );
        return;
    }

    // 0c. cURL Quick Converter Card (`Extract URL`, `Strip Hdrs`, `fetch()`, `Python`)
    if matches!(plan.payload, SmartCardPayload::CurlActions) {
        let btn_y = top + ctx.dip(8);
        let btn_h = ctx.dip(22);
        let gap = ctx.dip(5);
        let specs: [(&str, &str); 4] = [
            ("url", "URL"),
            ("strip", "Remove Headers"),
            ("fetch", "fetch()"),
            ("python", "Python"),
        ];
        let labels: Vec<(bool, &str)> = specs
            .iter()
            .map(|(op, lbl)| {
                let copied = ctx.is_card_copied(&format!("curl_{op}"));
                (copied, if copied { "✓ Copied" } else { *lbl })
            })
            .collect();
        let widths: Vec<i32> = labels
            .iter()
            .map(|(_, txt)| ctx.dip((txt.len() as i32 * 6 + 14).clamp(44, 84)))
            .collect();
        let rects = flow_row_button_rects(m, btn_y, btn_h, gap, w - m, &widths);
        for (i, rect) in rects.into_iter().enumerate() {
            let (copied, txt) = labels[i];
            draw_card_pill_button(
                canvas,
                ctx,
                &mut hits,
                CardPillSpec {
                    rect,
                    radius_dip: 5,
                    label: txt,
                    copied,
                    accent: false,
                },
                crate::preview_cards::PreviewCardAction::CurlAction { op: specs[i].0 },
            );
        }
        return;
    }

    // 0d. SVG Visual Metadata + Safety Badge + Swatches + Optimize / Data URI Card
    if let SmartCardPayload::SvgInfo { info: svg } = &plan.payload {
        let meta = if let Some(note) = svg.safety_note {
            format!("SVG {} · {note}", svg.dims_label)
        } else {
            format!(
                "Vector (SVG) {} · {} shapes",
                svg.dims_label, svg.primitive_count
            )
        };
        canvas.text(
            ctx.fonts.micro,
            if svg.safe_to_render {
                p.secondary
            } else {
                0xfbbf24
            },
            RECT {
                left: m,
                top: top + ctx.dip(5),
                right: w - m,
                bottom: top + ctx.dip(21),
            },
            &meta,
        );
        let btn_y = top + ctx.dip(26);
        let btn_h = ctx.dip(22);
        let mut bx = m;
        for (idx, &rgb) in svg.colors.iter().enumerate() {
            let sw = RECT {
                left: bx,
                top: btn_y + ctx.dip(2),
                right: bx + ctx.dip(18),
                bottom: btn_y + ctx.dip(20),
            };
            let key = format!("svg_c_{idx}");
            let hex = format!("#{rgb:06X}");
            canvas.rounded_bordered_alpha(sw, ctx.dip(4), rgb, 240, p.card_border, 195);
            if ctx.is_card_copied(&key) {
                canvas.text_centered(ctx.fonts.icon_small, contrast_ink(rgb), sw, "\u{E73E}");
            }
            hits.push((
                sw,
                crate::preview_cards::PreviewCardAction::CopyValue { key, value: hex },
            ));
            bx += ctx.dip(22);
        }
        let opt_copied = ctx.is_card_copied("svg_opt");
        let uri_copied = ctx.is_card_copied("svg_uri");
        let uri_rc = RECT {
            left: w - m - ctx.dip(66),
            top: btn_y,
            right: w - m,
            bottom: btn_y + btn_h,
        };
        let opt_rc = RECT {
            left: uri_rc.left - ctx.dip(6) - ctx.dip(68),
            top: btn_y,
            right: uri_rc.left - ctx.dip(6),
            bottom: btn_y + btn_h,
        };
        draw_card_pill_button(
            canvas,
            ctx,
            &mut hits,
            CardPillSpec {
                rect: opt_rc,
                radius_dip: 5,
                label: if opt_copied { "✓ Opt" } else { "Optimize" },
                copied: opt_copied,
                accent: false,
            },
            crate::preview_cards::PreviewCardAction::SvgOptimize,
        );
        draw_card_pill_button(
            canvas,
            ctx,
            &mut hits,
            CardPillSpec {
                rect: uri_rc,
                radius_dip: 5,
                label: if uri_copied { "✓ URI" } else { "Data URI" },
                copied: uri_copied,
                accent: false,
            },
            crate::preview_cards::PreviewCardAction::SvgDataUri,
        );
        return;
    }

    // 0e. Regex Pattern Inspector + ReDoS-safe Live Test Card
    if let SmartCardPayload::RegexInfo { info: rx } = &plan.payload {
        let cid = ctx.preview.clip_id.unwrap_or(0);
        let status = if rx.valid { "Valid Pattern" } else { "Invalid" };
        let hdr = format!("{status} · {}", rx.flags_summary);
        canvas.text(
            ctx.fonts.micro,
            if rx.valid { 0x34d399 } else { 0xf87171 },
            RECT {
                left: m,
                top: top + ctx.dip(5),
                right: w - m,
                bottom: top + ctx.dip(21),
            },
            &hdr,
        );
        let btn_y = top + ctx.dip(24);
        let btn_h = ctx.dip(22);
        let test_rc = RECT {
            left: m,
            top: btn_y,
            right: m + ctx.dip(92),
            bottom: btn_y + btn_h,
        };
        canvas.rounded_bordered_alpha(test_rc, ctx.dip(5), p.accent, 40, p.accent, 130);
        canvas.text_centered(ctx.fonts.micro, p.fg, test_rc, "Test String...");
        hits.push((
            test_rc,
            crate::preview_cards::PreviewCardAction::RegexPromptTest,
        ));
        if let Some((_, sample, matched)) = ctx
            .preview
            .regex_test
            .as_ref()
            .filter(|(id, _, _)| *id == cid)
        {
            let res_txt = if *matched {
                format!("✓ Match: \"{sample}\"")
            } else {
                format!("✕ No match: \"{sample}\"")
            };
            canvas.text(
                ctx.fonts.micro,
                if *matched { 0x34d399 } else { 0xf87171 },
                RECT {
                    left: test_rc.right + ctx.dip(8),
                    top: btn_y,
                    right: w - m,
                    bottom: btn_y + btn_h,
                },
                &res_txt,
            );
        }
        return;
    }

    // 0f. CSS Gradient / Box-Shadow Live Visual Preview Card
    if let SmartCardPayload::CssVisual { kind: css_vis } = plan.payload {
        let bar_rc = RECT {
            left: m,
            top: top + ctx.dip(8),
            right: w - m,
            bottom: bottom - ctx.dip(8),
        };
        match css_vis {
            crate::preview_cards::CssVisualKind::Gradient(a, b) => {
                let steps = 24i32;
                let total_w = (bar_rc.right - bar_rc.left).max(steps);
                for s in 0..steps {
                    let x0 = bar_rc.left + (s * total_w) / steps;
                    let x1 = bar_rc.left + ((s + 1) * total_w) / steps;
                    let col = crate::preview_cards::lerp_rgb(a, b, s as f32 / (steps - 1) as f32);
                    canvas.fill_rect_alpha(
                        RECT {
                            left: x0,
                            top: bar_rc.top,
                            right: x1,
                            bottom: bar_rc.bottom,
                        },
                        col,
                        235,
                    );
                }
                canvas.rounded_bordered_alpha(bar_rc, ctx.dip(6), 0, 0, p.card_border, 210);
                let copied = ctx.is_card_copied("css_vis");
                canvas.text_centered(
                    ctx.fonts.micro,
                    contrast_ink(crate::preview_cards::lerp_rgb(a, b, 0.5)),
                    bar_rc,
                    if copied {
                        "✓ Copied CSS"
                    } else {
                        "CSS Gradient · Click to Copy"
                    },
                );
            }
            crate::preview_cards::CssVisualKind::BoxShadow(col) => {
                let shadow_rc = RECT {
                    left: bar_rc.left + ctx.dip(4),
                    top: bar_rc.top + ctx.dip(4),
                    right: bar_rc.right + ctx.dip(2),
                    bottom: bar_rc.bottom + ctx.dip(2),
                };
                canvas.rounded_bordered_alpha(shadow_rc, ctx.dip(6), col, 110, col, 60);
                canvas.rounded_bordered_alpha(
                    bar_rc,
                    ctx.dip(6),
                    p.card_bg,
                    240,
                    p.card_border,
                    210,
                );
                let copied = ctx.is_card_copied("css_vis");
                canvas.text_centered(
                    ctx.fonts.micro,
                    if copied { 0x34d399 } else { p.fg },
                    bar_rc,
                    if copied {
                        "✓ Copied CSS"
                    } else {
                        "CSS Box-Shadow · Click to Copy"
                    },
                );
            }
        }
        hits.push((
            bar_rc,
            crate::preview_cards::PreviewCardAction::CopyValue {
                key: "css_vis".to_owned(),
                value: ctx.preview.text.clone(),
            },
        ));
        return;
    }

    // 0g. Image Data URI Card (`Copy Base64` + `Save Image`)
    if let SmartCardPayload::ImageDataUri { info: uri } = &plan.payload {
        let cid = ctx.preview.clip_id.unwrap_or(0);
        let kb = uri.est_decoded_bytes.div_ceil(1024);
        let subtype = uri
            .mime
            .strip_prefix("image/")
            .unwrap_or(&uri.mime)
            .to_ascii_uppercase();
        let lbl = format!("Embedded Image ({subtype}) · ~{kb} KB");
        canvas.text(
            ctx.fonts.micro,
            p.secondary,
            RECT {
                left: m,
                top: top + ctx.dip(6),
                right: w - m - ctx.dip(146),
                bottom: top + ctx.dip(36),
            },
            &lbl,
        );
        let btn_y = top + ctx.dip(10);
        let btn_h = ctx.dip(24);
        let save_rc = RECT {
            left: w - m - ctx.dip(72),
            top: btn_y,
            right: w - m,
            bottom: btn_y + btn_h,
        };
        let copy_rc = RECT {
            left: save_rc.left - ctx.dip(6) - ctx.dip(66),
            top: btn_y,
            right: save_rc.left - ctx.dip(6),
            bottom: btn_y + btn_h,
        };
        let copied = ctx.is_card_copied("data_uri_b64");
        draw_card_pill_button(
            canvas,
            ctx,
            &mut hits,
            CardPillSpec {
                rect: copy_rc,
                radius_dip: 5,
                label: if copied { "✓ Copied" } else { "Copy Code" },
                copied,
                accent: false,
            },
            crate::preview_cards::PreviewCardAction::CopyValue {
                key: "data_uri_b64".to_owned(),
                value: uri.payload.clone(),
            },
        );
        draw_card_pill_button(
            canvas,
            ctx,
            &mut hits,
            CardPillSpec {
                rect: save_rc,
                radius_dip: 5,
                label: "Save Image",
                copied: false,
                accent: true,
            },
            crate::preview_cards::PreviewCardAction::DataUriSaveImage(cid),
        );
        return;
    }

    // 1. File / PDF Action Card
    if matches!(plan.payload, SmartCardPayload::FileConvert) {
        let info = crate::preview_cards::parse_file_card_info(&ctx.preview.file_raw);
        let cid = ctx.preview.clip_id.unwrap_or(0);
        let (status_txt, status_col, is_cloud) = if info.cloud_only {
            ("Cloud", 0x60a5fa, true)
        } else {
            match info.exists {
                Some(true) => ("Exists", 0x34d399, false),
                Some(false) => ("Missing", 0xf87171, false),
                None => ("Network", p.muted, false),
            }
        };
        let status_y = top + ctx.dip(6);
        let status_bot = top + ctx.dip(22);
        let text_x = if is_cloud {
            canvas.text_centered(
                ctx.fonts.icon_small,
                status_col,
                RECT {
                    left: m,
                    top: status_y,
                    right: m + ctx.dip(12),
                    bottom: status_bot,
                },
                "\u{E753}",
            );
            m + ctx.dip(15)
        } else {
            let dot_sz = ctx.dip(6);
            let dot_y = status_y + (status_bot - status_y - dot_sz) / 2;
            canvas.rounded_rect_alpha(
                RECT {
                    left: m,
                    top: dot_y,
                    right: m + dot_sz,
                    bottom: dot_y + dot_sz,
                },
                ctx.dip(3),
                status_col,
                235,
            );
            m + dot_sz + ctx.dip(5)
        };
        canvas.text(
            ctx.fonts.micro,
            status_col,
            RECT {
                left: text_x,
                top: status_y,
                right: m + ctx.dip(76),
                bottom: status_bot,
            },
            status_txt,
        );
        let low_ext_hdr = info
            .primary_path
            .rsplit('.')
            .next()
            .unwrap_or("")
            .to_ascii_lowercase();
        let (audio_badge, media_dur_ms) = if !info.cloud_only
            && info.exists == Some(true)
            && matches!(
                low_ext_hdr.as_str(),
                "mp3" | "wav" | "flac" | "mp4" | "mov" | "m4v" | "m4a"
            ) {
            lookup_media_meta_cached(ctx, &info.primary_path, &low_ext_hdr)
        } else {
            (None, None)
        };
        let name_lbl = if info.is_batch() {
            format!("{} (+{} more)", info.basename, info.extra_count)
        } else if let Some(ref badge) = audio_badge {
            format!("{} · {badge}", info.basename)
        } else {
            info.basename.clone()
        };
        canvas.text(
            ctx.fonts.micro,
            p.secondary,
            RECT {
                left: m + ctx.dip(74),
                top: top + ctx.dip(6),
                right: w - m,
                bottom: top + ctx.dip(22),
            },
            &name_lbl,
        );

        let btn_y = top + ctx.dip(28);
        let btn_h = ctx.dip(24);
        let gap = ctx.dip(6);
        let mut bx = m;
        let mut cur_y = btn_y;
        let mut row_idx = 0i32;
        let more_w = ctx.dip(58);
        let mut overflow_items: Vec<(String, crate::preview_cards::PreviewCardAction)> = Vec::new();
        let mut add_btn =
            |label: &str,
             copied_key: Option<&str>,
             action: crate::preview_cards::PreviewCardAction| {
                if !overflow_items.is_empty() {
                    overflow_items.push((label.to_owned(), action));
                    return;
                }
                let copied = copied_key.is_some_and(|k| ctx.is_card_copied(k));
                let txt = if copied { "✓ Copied" } else { label };
                let bw = ctx.dip((txt.chars().count() as i32 * 6 + 16).clamp(54, 108));
                let row_limit = if row_idx >= 1 {
                    w - m - more_w - gap
                } else {
                    w - m
                };
                if bx + bw > row_limit {
                    if row_idx >= 1 {
                        overflow_items.push((label.to_owned(), action));
                        return;
                    }
                    row_idx += 1;
                    bx = m;
                    cur_y += btn_h + ctx.dip(4);
                }
                let r = RECT {
                    left: bx,
                    top: cur_y,
                    right: bx + bw,
                    bottom: cur_y + btn_h,
                };
                draw_card_pill_button(
                    canvas,
                    ctx,
                    &mut hits,
                    CardPillSpec {
                        rect: r,
                        radius_dip: 5,
                        label: txt,
                        copied,
                        accent: false,
                    },
                    action,
                );
                bx += bw + gap;
            };
        add_btn(
            "Copy Path",
            Some("file_path"),
            crate::preview_cards::PreviewCardAction::FileCopyPath(info.primary_path.clone()),
        );
        if info.cloud_only && ctx.preview.cloud_load_allowed != Some(cid) {
            add_btn(
                "Load Preview",
                None,
                crate::preview_cards::PreviewCardAction::FileLoadCloudPreview(cid),
            );
        } else if info.exists != Some(false) {
            if info.is_pdf {
                let base_pdf = [
                    clipvaz_protocol::WireConvertKind::PdfCompressBalanced,
                    clipvaz_protocol::WireConvertKind::PdfCompressSmall,
                    clipvaz_protocol::WireConvertKind::PdfExtractText,
                    clipvaz_protocol::WireConvertKind::PdfRotate90Cw,
                    clipvaz_protocol::WireConvertKind::PdfRotate90Ccw,
                    clipvaz_protocol::WireConvertKind::PdfStripMetadata,
                ];
                let ordered_pdf = crate::convert_cards::rank_last_used_first(
                    &base_pdf,
                    ctx.last_convert_kind.get(&0).copied(),
                );
                for kind in ordered_pdf {
                    let lbl = match kind {
                        clipvaz_protocol::WireConvertKind::PdfCompressBalanced => "Compress",
                        clipvaz_protocol::WireConvertKind::PdfCompressSmall => "Compact",
                        clipvaz_protocol::WireConvertKind::PdfExtractText => "Get Text",
                        clipvaz_protocol::WireConvertKind::PdfRotate90Cw => "↻ 90°",
                        clipvaz_protocol::WireConvertKind::PdfRotate90Ccw => "↺ 90°",
                        clipvaz_protocol::WireConvertKind::PdfStripMetadata => "Clean Info",
                        _ => continue,
                    };
                    add_btn(
                        lbl,
                        None,
                        crate::preview_cards::PreviewCardAction::StartConvert {
                            kind,
                            path: info.primary_path.clone(),
                        },
                    );
                }
                add_btn(
                    "Pages…",
                    None,
                    crate::preview_cards::PreviewCardAction::OpenConvertPrompt {
                        mode: crate::view_router::ConvertPromptMode::PdfPages { keep: true },
                        path: info.primary_path.clone(),
                    },
                );
            } else {
                add_btn(
                    "Open Folder",
                    None,
                    crate::preview_cards::PreviewCardAction::FileOpenFolder(
                        info.primary_path.clone(),
                    ),
                );
                add_btn(
                    "Check Hash",
                    None,
                    crate::preview_cards::PreviewCardAction::FileVerifyHash(cid),
                );
                let low_ext = info
                    .primary_path
                    .rsplit('.')
                    .next()
                    .unwrap_or("")
                    .to_ascii_lowercase();
                let is_video_ext =
                    matches!(low_ext.as_str(), "mp4" | "mkv" | "webm" | "mov" | "avi");
                let is_audio_ext = matches!(
                    low_ext.as_str(),
                    "mp3" | "wav" | "flac" | "m4a" | "ogg" | "opus"
                );
                if (is_video_ext || is_audio_ext) && ctx.ffmpeg_available == Some(false) {
                    if ctx.ffmpeg_installing {
                        let lbl = if ctx.ffmpeg_install_verifying {
                            "Verifying…".to_owned()
                        } else {
                            format!("Cancel ({}%)", ctx.ffmpeg_install_pct)
                        };
                        add_btn(
                            &lbl,
                            None,
                            crate::preview_cards::PreviewCardAction::CancelFfmpegAddon,
                        );
                    } else {
                        add_btn(
                            "Install FFmpeg",
                            None,
                            crate::preview_cards::PreviewCardAction::InstallFfmpegAddon,
                        );
                    }
                }
                if is_video_ext && ctx.ffmpeg_available == Some(true) {
                    let mut base_vid = vec![
                        clipvaz_protocol::WireConvertKind::VideoTo720p,
                        clipvaz_protocol::WireConvertKind::VideoExtractAudio,
                        clipvaz_protocol::WireConvertKind::VideoMuteAudio,
                    ];
                    if matches!(low_ext.as_str(), "mkv" | "mov" | "webm") {
                        base_vid.push(clipvaz_protocol::WireConvertKind::VideoRemuxMp4);
                    }
                    if media_dur_ms.is_some_and(|d| d > 0 && d <= 15_000) {
                        base_vid.push(clipvaz_protocol::WireConvertKind::VideoToGif);
                    }
                    let ordered_vid = crate::convert_cards::rank_last_used_first(
                        &base_vid,
                        ctx.last_convert_kind.get(&1).copied(),
                    );
                    for kind in ordered_vid {
                        let lbl = match kind {
                            clipvaz_protocol::WireConvertKind::VideoTo720p => "720p",
                            clipvaz_protocol::WireConvertKind::VideoExtractAudio => "Audio",
                            clipvaz_protocol::WireConvertKind::VideoMuteAudio => "Mute",
                            clipvaz_protocol::WireConvertKind::VideoRemuxMp4 => "→ MP4",
                            clipvaz_protocol::WireConvertKind::VideoToGif => "→ GIF",
                            _ => continue,
                        };
                        add_btn(
                            lbl,
                            None,
                            crate::preview_cards::PreviewCardAction::StartConvert {
                                kind,
                                path: info.primary_path.clone(),
                            },
                        );
                    }
                } else if matches!(
                    low_ext.as_str(),
                    "mp3" | "wav" | "flac" | "m4a" | "ogg" | "opus"
                ) {
                    if low_ext == "wav" {
                        add_btn(
                            "Trim / Split",
                            None,
                            crate::preview_cards::PreviewCardAction::OpenConvertPrompt {
                                mode: crate::view_router::ConvertPromptMode::WavTrim,
                                path: info.primary_path.clone(),
                            },
                        );
                    } else if low_ext == "mp3" {
                        add_btn(
                            "Clear Tags",
                            None,
                            crate::preview_cards::PreviewCardAction::StartConvert {
                                kind: clipvaz_protocol::WireConvertKind::AudioStripId3,
                                path: info.primary_path.clone(),
                            },
                        );
                    }
                    if ctx.ffmpeg_available == Some(true) {
                        let base_aud = [
                            clipvaz_protocol::WireConvertKind::AudioToMp3,
                            clipvaz_protocol::WireConvertKind::AudioToM4a,
                        ];
                        let ordered_aud = crate::convert_cards::rank_last_used_first(
                            &base_aud,
                            ctx.last_convert_kind.get(&2).copied(),
                        );
                        for kind in ordered_aud {
                            let lbl = match kind {
                                clipvaz_protocol::WireConvertKind::AudioToMp3 => "→ MP3",
                                clipvaz_protocol::WireConvertKind::AudioToM4a => "→ M4A",
                                _ => continue,
                            };
                            add_btn(
                                lbl,
                                None,
                                crate::preview_cards::PreviewCardAction::StartConvert {
                                    kind,
                                    path: info.primary_path.clone(),
                                },
                            );
                        }
                    }
                } else {
                    let lower_name = info.basename.to_ascii_lowercase();
                    let is_env_file = lower_name == ".env" || lower_name.ends_with(".env");
                    let doc_pills: Vec<clipvaz_protocol::WireConvertKind> = if is_env_file {
                        vec![clipvaz_protocol::WireConvertKind::DocEnvStripValues]
                    } else {
                        match low_ext.as_str() {
                            "srt" => vec![clipvaz_protocol::WireConvertKind::SubtitleSrtToVtt],
                            "vtt" => vec![clipvaz_protocol::WireConvertKind::SubtitleVttToSrt],
                            "csv" => vec![
                                clipvaz_protocol::WireConvertKind::DocCsvToTsv,
                                clipvaz_protocol::WireConvertKind::DocCsvToJson,
                                clipvaz_protocol::WireConvertKind::DocCsvToMd,
                            ],
                            "tsv" => vec![
                                clipvaz_protocol::WireConvertKind::DocTsvToCsv,
                                clipvaz_protocol::WireConvertKind::DocCsvToJson,
                                clipvaz_protocol::WireConvertKind::DocCsvToMd,
                            ],
                            "json" => vec![
                                clipvaz_protocol::WireConvertKind::DocJsonToYaml,
                                clipvaz_protocol::WireConvertKind::DocConfigToToml,
                            ],
                            "yaml" | "yml" => vec![
                                clipvaz_protocol::WireConvertKind::DocConfigToJson,
                                clipvaz_protocol::WireConvertKind::DocConfigToToml,
                            ],
                            "toml" => vec![
                                clipvaz_protocol::WireConvertKind::DocConfigToJson,
                                clipvaz_protocol::WireConvertKind::DocJsonToYaml,
                            ],
                            "svg" => vec![
                                clipvaz_protocol::WireConvertKind::SvgOptimizeFile,
                                clipvaz_protocol::WireConvertKind::SvgFileToDataUri,
                            ],
                            "png" | "jpg" | "jpeg" | "webp" => vec![
                                clipvaz_protocol::WireConvertKind::ImageStripAiLabels,
                                clipvaz_protocol::WireConvertKind::ImageStripAllMetadata,
                            ],
                            _ => Vec::new(),
                        }
                    };
                    if !doc_pills.is_empty() {
                        let bucket = if matches!(
                            doc_pills.first(),
                            Some(
                                clipvaz_protocol::WireConvertKind::ImageStripAiLabels
                                    | clipvaz_protocol::WireConvertKind::ImageStripAllMetadata
                            )
                        ) {
                            4
                        } else {
                            3
                        };
                        let ordered_doc = crate::convert_cards::rank_last_used_first(
                            &doc_pills,
                            ctx.last_convert_kind.get(&bucket).copied(),
                        );
                        for kind in ordered_doc {
                            let lbl = match kind {
                                clipvaz_protocol::WireConvertKind::SubtitleSrtToVtt => "→ VTT",
                                clipvaz_protocol::WireConvertKind::SubtitleVttToSrt => "→ SRT",
                                clipvaz_protocol::WireConvertKind::DocCsvToTsv => "→ TSV",
                                clipvaz_protocol::WireConvertKind::DocTsvToCsv => "→ CSV",
                                clipvaz_protocol::WireConvertKind::DocCsvToJson => "→ JSON",
                                clipvaz_protocol::WireConvertKind::DocCsvToMd => "→ MD",
                                clipvaz_protocol::WireConvertKind::DocEnvStripValues => {
                                    "Clear Values"
                                }
                                clipvaz_protocol::WireConvertKind::DocJsonToYaml => "→ YAML",
                                clipvaz_protocol::WireConvertKind::DocConfigToJson => "→ JSON",
                                clipvaz_protocol::WireConvertKind::DocConfigToToml => "→ TOML",
                                clipvaz_protocol::WireConvertKind::SvgOptimizeFile => "Optimize",
                                clipvaz_protocol::WireConvertKind::SvgFileToDataUri => "Data URI",
                                clipvaz_protocol::WireConvertKind::ImageStripAiLabels => {
                                    "Strip AI Meta"
                                }
                                clipvaz_protocol::WireConvertKind::ImageStripAllMetadata => {
                                    "Strip All Meta"
                                }
                                _ => continue,
                            };
                            add_btn(
                                lbl,
                                None,
                                crate::preview_cards::PreviewCardAction::StartConvert {
                                    kind,
                                    path: info.primary_path.clone(),
                                },
                            );
                        }
                    }
                }
            }
        }
        if !overflow_items.is_empty() {
            let more_rc = RECT {
                left: bx,
                top: cur_y,
                right: (bx + more_w).min(w - m),
                bottom: cur_y + btn_h,
            };
            canvas.rounded_bordered_alpha(more_rc, ctx.dip(5), p.card_bg, 225, p.accent, 145);
            draw_label_with_chevron(canvas, ctx, more_rc, p.accent, p.accent, "More");
            hits.push((
                more_rc,
                crate::preview_cards::PreviewCardAction::OpenOverflow(overflow_items),
            ));
        }
        // Single Inline Result Bar (progress + Cancel, or `✓ 4.2 MB → 380 KB • Copied` + `Save`)
        if let Some(ref active) = ctx.active_convert
            && Some(active.clip_id) == ctx.preview.clip_id
            && let Some(bar_txt) = active.result_bar_text()
        {
            let ry = cur_y + btn_h + ctx.dip(6);
            let rh = ctx.dip(20);
            let is_running = active.status.state == clipvaz_protocol::WireConvertState::Running;
            let is_done_file = active.status.state == clipvaz_protocol::WireConvertState::Done
                && !active.status.output_paths.is_empty();
            let act_w = if is_running || is_done_file {
                ctx.dip(52)
            } else {
                0
            };
            let bar_rc = RECT {
                left: m,
                top: ry,
                right: (w - m - act_w - if act_w > 0 { ctx.dip(5) } else { 0 }).max(m + 40),
                bottom: ry + rh,
            };
            let tint = match active.status.state {
                clipvaz_protocol::WireConvertState::Done => 0x10b981u32,
                clipvaz_protocol::WireConvertState::Failed => 0xef4444u32,
                _ => p.accent,
            };
            canvas.rounded_bordered_alpha(bar_rc, ctx.dip(4), tint, 32, tint, 130);
            canvas.text(
                ctx.fonts.micro,
                tint,
                RECT {
                    left: bar_rc.left + ctx.dip(6),
                    top: bar_rc.top,
                    right: bar_rc.right - ctx.dip(4),
                    bottom: bar_rc.bottom,
                },
                &bar_txt,
            );
            if is_running {
                let c_rc = RECT {
                    left: w - m - act_w,
                    top: ry,
                    right: w - m,
                    bottom: ry + rh,
                };
                canvas.rounded_bordered_alpha(c_rc, ctx.dip(4), p.card_bg, 225, p.card_border, 195);
                canvas.text_centered(ctx.fonts.micro, p.fg, c_rc, "Cancel");
                hits.push((c_rc, crate::preview_cards::PreviewCardAction::CancelConvert));
            } else if is_done_file {
                let s_rc = RECT {
                    left: w - m - act_w,
                    top: ry,
                    right: w - m,
                    bottom: ry + rh,
                };
                canvas.rounded_bordered_alpha(s_rc, ctx.dip(4), p.accent, 44, p.accent, 150);
                canvas.text_centered(ctx.fonts.micro, p.fg, s_rc, "Save");
                hits.push((
                    s_rc,
                    crate::preview_cards::PreviewCardAction::SaveConvertNext,
                ));
            }
        }
        return;
    }

    // 2. Tabular Converter Card (`MD | CSV , | CSV ; | JSON | SQL IN` + `Pivot` / `Sort Col` + live snippet)
    if let SmartCardPayload::TableConvert { converted } = &plan.payload {
        let pill_y = top + ctx.dip(6);
        let pill_h = ctx.dip(20);
        let copy_w = ctx.dip(56);
        let more_w = ctx.dip(44);
        let copy_left = (w - m - copy_w).max(m + ctx.dip(120));
        let mut px = m;
        let mut tbl_overflow: Vec<(String, crate::preview_cards::PreviewCardAction)> = Vec::new();
        for &fmt in crate::preview_cards::TableConvertFmt::ALL {
            let active = ctx.preview.table_fmt == fmt;
            let pw = ctx.dip((fmt.label().len() as i32 * 6 + 12).max(32));
            let limit = if tbl_overflow.is_empty() {
                copy_left - ctx.dip(6) - more_w
            } else {
                0
            };
            if !tbl_overflow.is_empty() || px + pw > limit {
                tbl_overflow.push((
                    fmt.label().to_owned(),
                    crate::preview_cards::PreviewCardAction::SelectTableFmt(fmt),
                ));
                continue;
            }
            let r = RECT {
                left: px,
                top: pill_y,
                right: px + pw,
                bottom: pill_y + pill_h,
            };
            canvas.rounded_bordered_alpha(
                r,
                ctx.dip(4),
                if active { p.accent } else { p.card_bg },
                if active { 44 } else { 200 },
                if active { p.accent } else { p.card_border },
                if active { 145 } else { 190 },
            );
            canvas.text_centered(
                ctx.fonts.micro,
                if active { p.fg } else { p.secondary },
                r,
                fmt.label(),
            );
            hits.push((
                r,
                crate::preview_cards::PreviewCardAction::SelectTableFmt(fmt),
            ));
            px += pw + ctx.dip(4);
        }
        if !tbl_overflow.is_empty() {
            let mr = RECT {
                left: px,
                top: pill_y,
                right: (px + more_w).min(copy_left - ctx.dip(4)),
                bottom: pill_y + pill_h,
            };
            if mr.right - mr.left >= ctx.dip(28) {
                canvas.rounded_bordered_alpha(mr, ctx.dip(4), p.card_bg, 220, p.accent, 145);
                draw_label_with_chevron(canvas, ctx, mr, p.accent, p.accent, "More");
                hits.push((
                    mr,
                    crate::preview_cards::PreviewCardAction::OpenOverflow(tbl_overflow),
                ));
            }
        }
        let copied = ctx.is_card_copied("tbl_copy");
        let copy_rc = RECT {
            left: copy_left,
            top: pill_y,
            right: w - m,
            bottom: pill_y + pill_h,
        };
        draw_card_pill_button(
            canvas,
            ctx,
            &mut hits,
            CardPillSpec {
                rect: copy_rc,
                radius_dip: 4,
                label: if copied { "✓ Copied" } else { "Copy" },
                copied,
                accent: true,
            },
            crate::preview_cards::PreviewCardAction::CopyTableConverted(ctx.preview.table_fmt),
        );

        // Row 2: Pivot / Transpose ⇄ and Sort Column ↑/↓ controls
        let ctrl_y = pill_y + pill_h + ctx.dip(4);
        let ctrl_h = ctx.dip(18);
        let piv_w = ctx.dip(66);
        let piv_rc = RECT {
            left: m,
            top: ctrl_y,
            right: m + piv_w,
            bottom: ctrl_y + ctrl_h,
        };
        let p_on = ctx.preview.table_transposed;
        canvas.rounded_bordered_alpha(
            piv_rc,
            ctx.dip(4),
            if p_on { p.accent } else { p.card_bg },
            if p_on { 44 } else { 200 },
            if p_on { p.accent } else { p.card_border },
            if p_on { 150 } else { 190 },
        );
        canvas.text_centered(
            ctx.fonts.micro,
            if p_on { p.fg } else { p.secondary },
            piv_rc,
            "Pivot ⇄",
        );
        hits.push((
            piv_rc,
            crate::preview_cards::PreviewCardAction::ToggleTableTranspose,
        ));

        let sort_lbl = match ctx.preview.table_sort {
            Some((col, asc)) => {
                let arrow = if asc { "↑" } else { "↓" };
                format!("Sort Col {} {arrow}", col + 1)
            }
            None => "Sort Col…".to_owned(),
        };
        let sort_rc = RECT {
            left: piv_rc.right + ctx.dip(5),
            top: ctrl_y,
            right: (piv_rc.right + ctx.dip(5) + ctx.dip(86)).min(w - m),
            bottom: ctrl_y + ctrl_h,
        };
        let s_on = ctx.preview.table_sort.is_some();
        canvas.rounded_bordered_alpha(
            sort_rc,
            ctx.dip(4),
            if s_on { p.accent } else { p.card_bg },
            if s_on { 44 } else { 200 },
            if s_on { p.accent } else { p.card_border },
            if s_on { 150 } else { 190 },
        );
        canvas.text_centered(
            ctx.fonts.micro,
            if s_on { p.fg } else { p.secondary },
            sort_rc,
            &sort_lbl,
        );
        hits.push((
            sort_rc,
            crate::preview_cards::PreviewCardAction::CycleTableSort,
        ));

        let snip_box = RECT {
            left: m,
            top: ctrl_y + ctrl_h + ctx.dip(4),
            right: w - m,
            bottom: bottom - ctx.dip(4),
        };
        canvas.rounded_bordered_alpha(snip_box, ctx.dip(5), p.card_bg, 210, p.card_border, 175);
        let lines = crate::preview_cards::preview_snippet_lines(converted, 4);
        for (idx, line) in lines.iter().enumerate() {
            let ly = snip_box.top + ctx.dip(4) + (idx as i32) * ctx.dip(14);
            canvas.text(
                ctx.fonts.micro,
                p.secondary,
                RECT {
                    left: snip_box.left + ctx.dip(6),
                    top: ly,
                    right: snip_box.right - ctx.dip(6),
                    bottom: ly + ctx.dip(14),
                },
                line,
            );
        }
        return;
    }

    // 3. Interactive 2-Column Value Grid (Finance / Aspect Ratio / Timestamp / ULID / Phone / Units)
    let SmartCardPayload::ValueGrid { cells, is_css_unit } = &plan.payload else {
        return;
    };
    if cells.is_empty() {
        return;
    }
    let mut grid_top = top + ctx.dip(6);
    if *is_css_unit {
        let pill_h = ctx.dip(18);
        let root_rc = RECT {
            left: m,
            top: grid_top,
            right: m + ctx.dip(76),
            bottom: grid_top + pill_h,
        };
        let dpi_rc = RECT {
            left: root_rc.right + ctx.dip(6),
            top: grid_top,
            right: root_rc.right + ctx.dip(6) + ctx.dip(64),
            bottom: grid_top + pill_h,
        };
        canvas.rounded_bordered_alpha(root_rc, ctx.dip(4), p.card_well, 235, p.accent, 145);
        canvas.text_centered(
            ctx.fonts.micro,
            p.accent,
            root_rc,
            &format!("Root: {}px", ctx.unit_ctx.root_px as i32),
        );
        canvas.rounded_bordered_alpha(dpi_rc, ctx.dip(4), p.card_well, 235, p.card_border, 185);
        canvas.text_centered(
            ctx.fonts.micro,
            p.fg,
            dpi_rc,
            &format!("Print: {}", ctx.unit_ctx.dpi as i32),
        );
        hits.push((
            root_rc,
            crate::preview_cards::PreviewCardAction::CycleUnitRootPx,
        ));
        hits.push((
            dpi_rc,
            crate::preview_cards::PreviewCardAction::CycleUnitDpi,
        ));
        grid_top += pill_h + ctx.dip(6);
    }
    let gap = ctx.dip(6);
    let col_w = ((w - m * 2 - gap) / 2).max(60);
    let cell_h = ctx.dip(30);
    for (idx, cell) in cells.iter().enumerate() {
        let row = (idx / 2) as i32;
        let col = (idx % 2) as i32;
        let cx = m + col * (col_w + gap);
        let cy = grid_top + row * (cell_h + ctx.dip(4));
        let r = RECT {
            left: cx,
            top: cy,
            right: cx + col_w,
            bottom: cy + cell_h,
        };
        let copied = ctx.is_card_copied(&cell.key);
        canvas.rounded_bordered_alpha(
            r,
            ctx.dip(5),
            if copied { 0x10b981 } else { p.card_bg },
            if copied { 42 } else { 215 },
            if copied { 0x10b981 } else { p.card_border },
            if copied { 145 } else { 195 },
        );
        canvas.text(
            ctx.fonts.micro,
            if copied { 0x34d399 } else { p.muted },
            RECT {
                left: r.left + ctx.dip(6),
                top: r.top + ctx.dip(2),
                right: r.right - ctx.dip(6),
                bottom: r.top + ctx.dip(14),
            },
            if copied { "✓ Copied" } else { &cell.label },
        );
        canvas.text(
            ctx.fonts.micro,
            p.fg,
            RECT {
                left: r.left + ctx.dip(6),
                top: r.top + ctx.dip(14),
                right: r.right - ctx.dip(6),
                bottom: r.bottom - ctx.dip(2),
            },
            &cell.display,
        );
        hits.push((
            r,
            if cell.key == "adhoc_ph" {
                crate::preview_cards::PreviewCardAction::OpenAdhocPlaceholders
            } else {
                crate::preview_cards::PreviewCardAction::CopyValue {
                    key: cell.key.clone(),
                    value: cell.copy_value.clone(),
                }
            },
        ));
    }
}

/// Marks a Smart Card key as recently copied and arms the auto-clear timer (0% idle CPU).
fn mark_card_copied(ctx: &mut WindowCtx, preview_hwnd: HWND, key: String) {
    ctx.preview.copied_key = Some((key, std::time::Instant::now()));
    unsafe {
        SetTimer(ctx.hwnd, PREVIEW_CARD_TICK_TIMER_ID, 450, None);
        InvalidateRect(preview_hwnd, null_mut(), 0);
    }
}

/// Dispatches interactive clicks on Smart Cards inside `preview_wnd_proc`.
fn handle_preview_card_action(
    cell: &RefCell<WindowCtx>,
    preview_hwnd: HWND,
    action: crate::preview_cards::PreviewCardAction,
) {
    use crate::preview_cards::PreviewCardAction;
    match action {
        PreviewCardAction::CycleUnitRootPx => {
            if let Ok(mut ctx) = cell.try_borrow_mut() {
                ctx.unit_ctx.root_px = match ctx.unit_ctx.root_px.round() as i32 {
                    16 => 14.0,
                    14 => 18.0,
                    18 => 20.0,
                    _ => 16.0,
                };
                ctx.invalidate();
                unsafe { InvalidateRect(preview_hwnd, null_mut(), 0) };
            }
        }
        PreviewCardAction::CycleUnitDpi => {
            if let Ok(mut ctx) = cell.try_borrow_mut() {
                ctx.unit_ctx.dpi = match ctx.unit_ctx.dpi.round() as i32 {
                    96 => 300.0,
                    300 => 72.0,
                    _ => 96.0,
                };
                ctx.invalidate();
                unsafe { InvalidateRect(preview_hwnd, null_mut(), 0) };
            }
        }
        PreviewCardAction::OpenOverflow(entries) => {
            let (dpi, dark, palette, opened_clip_id) = {
                let ctx = cell.borrow();
                (
                    ctx.effective_dpi(),
                    ctx.dark,
                    ctx.palette,
                    ctx.preview.clip_id,
                )
            };
            let menu_items: Vec<crate::fluent_menu::MenuItem> = entries
                .iter()
                .enumerate()
                .map(|(i, (lbl, _))| crate::fluent_menu::MenuItem::action(i + 1, lbl.clone()))
                .collect();
            let mut pt = windows_sys::Win32::Foundation::POINT::default();
            unsafe {
                windows_sys::Win32::UI::WindowsAndMessaging::GetCursorPos(&mut pt);
            }
            let chosen = crate::fluent_menu::show_fluent_menu(
                preview_hwnd,
                pt.x,
                pt.y,
                dpi,
                dark,
                palette,
                menu_items,
            );
            if chosen >= 1
                && cell.borrow().preview.clip_id == opened_clip_id
                && let Some((_, chosen_action)) = entries.into_iter().nth(chosen - 1)
            {
                handle_preview_card_action(cell, preview_hwnd, chosen_action);
            }
        }
        PreviewCardAction::CopyValue { key, value } => {
            if copy_color_string_to_clipboard(preview_hwnd, &value)
                && let Ok(mut ctx) = cell.try_borrow_mut()
            {
                mark_card_copied(&mut ctx, preview_hwnd, key);
            }
        }
        PreviewCardAction::SelectTableFmt(fmt) => {
            if let Ok(mut ctx) = cell.try_borrow_mut() {
                ctx.preview.table_fmt = fmt;
                unsafe { InvalidateRect(preview_hwnd, null_mut(), 0) };
            }
        }
        PreviewCardAction::ToggleTableTranspose => {
            if let Ok(mut ctx) = cell.try_borrow_mut() {
                ctx.preview.table_transposed = !ctx.preview.table_transposed;
                unsafe { InvalidateRect(preview_hwnd, null_mut(), 0) };
            }
        }
        PreviewCardAction::CycleTableSort => {
            if let Ok(mut ctx) = cell.try_borrow_mut() {
                let cols = clipvaz_core::rich_table::detect_tsv_table(&ctx.preview.text)
                    .map(|t| t.cols)
                    .unwrap_or(0);
                if cols > 0 {
                    ctx.preview.table_sort = match ctx.preview.table_sort {
                        None => Some((0, true)),
                        Some((c, true)) => Some((c, false)),
                        Some((c, false)) if c + 1 < cols => Some((c + 1, true)),
                        Some(_) => None,
                    };
                }
                unsafe { InvalidateRect(preview_hwnd, null_mut(), 0) };
            }
        }
        PreviewCardAction::CopyTableConverted(fmt) => {
            let converted = cell.try_borrow().ok().and_then(|ctx| {
                let mut t = clipvaz_core::rich_table::detect_tsv_table(&ctx.preview.text)?;
                if let Some((col, asc)) = ctx.preview.table_sort {
                    t = clipvaz_core::rich_table::sort_table_by_column(&t, col, asc);
                }
                if ctx.preview.table_transposed {
                    t = clipvaz_core::rich_table::transpose_table(&t);
                }
                fmt.convert_text(&clipvaz_core::rich_table::table_to_tsv(&t))
            });
            if let Some(out) = converted
                && copy_color_string_to_clipboard(preview_hwnd, &out)
                && let Ok(mut ctx) = cell.try_borrow_mut()
            {
                mark_card_copied(&mut ctx, preview_hwnd, "tbl_copy".to_owned());
            }
        }
        PreviewCardAction::SensitiveRevealToggle(cid) => {
            if let Ok(mut ctx) = cell.try_borrow_mut() {
                if ctx.sensitive_reveal_remaining_secs().is_some() {
                    ctx.preview.sensitive_reveal = None;
                } else {
                    ctx.preview.sensitive_reveal = Some((
                        cid,
                        std::time::Instant::now() + std::time::Duration::from_secs(5),
                    ));
                    unsafe { SetTimer(ctx.hwnd, PREVIEW_CARD_TICK_TIMER_ID, 450, None) };
                }
                unsafe { InvalidateRect(preview_hwnd, null_mut(), 0) };
            }
        }
        PreviewCardAction::SensitiveCopyMasked(_) => {
            let masked = cell
                .try_borrow()
                .ok()
                .map(|ctx| clipvaz_core::role_tools::mask_pii_text(&ctx.preview.text));
            if let Some(m) = masked
                && copy_color_string_to_clipboard(preview_hwnd, &m)
                && let Ok(mut ctx) = cell.try_borrow_mut()
            {
                mark_card_copied(&mut ctx, preview_hwnd, "sens_mask".to_owned());
            }
        }
        PreviewCardAction::FileCopyPath(path) => {
            if copy_color_string_to_clipboard(preview_hwnd, &path)
                && let Ok(mut ctx) = cell.try_borrow_mut()
            {
                mark_card_copied(&mut ctx, preview_hwnd, "file_path".to_owned());
            }
        }
        PreviewCardAction::FileOpenFolder(path) => {
            let trimmed = path.trim();
            if trimmed.is_empty()
                || trimmed.contains(['\n', '\r', '\0', '"'])
                || clipvaz_core::file_list::is_unc_network_path(trimmed)
            {
                return;
            }
            let arg = format!("/select,\"{trimmed}\"");
            let w_exe: Vec<u16> = OsStr::new("explorer.exe")
                .encode_wide()
                .chain(std::iter::once(0))
                .collect();
            let w_arg: Vec<u16> = OsStr::new(&arg)
                .encode_wide()
                .chain(std::iter::once(0))
                .collect();
            let w_open: Vec<u16> = OsStr::new("open")
                .encode_wide()
                .chain(std::iter::once(0))
                .collect();
            unsafe {
                windows_sys::Win32::UI::Shell::ShellExecuteW(
                    null_mut(),
                    w_open.as_ptr(),
                    w_exe.as_ptr(),
                    w_arg.as_ptr(),
                    std::ptr::null(),
                    windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL,
                );
            }
        }
        PreviewCardAction::StartConvert { kind, path } => {
            start_convert_job_reentrant_safe(
                cell,
                kind,
                vec![path],
                String::new(),
                String::new(),
                String::new(),
            );
        }
        PreviewCardAction::OpenConvertPrompt { mode, path } => {
            if let Ok(mut ctx) = cell.try_borrow_mut() {
                let cid = ctx.preview.clip_id.unwrap_or(0);
                let (duration_ms, arg1, arg2) = match mode {
                    crate::view_router::ConvertPromptMode::PdfPages { .. } => {
                        (0u64, String::new(), String::new())
                    }
                    crate::view_router::ConvertPromptMode::WavTrim
                    | crate::view_router::ConvertPromptMode::WavSplit => {
                        let cached_dur = ctx
                            .preview_media_meta_cache
                            .borrow()
                            .get(&path)
                            .and_then(|(_, d)| *d);
                        let Some(dur) = cached_dur else {
                            let instance_key = ctx.instance_key.clone();
                            ctx.start_bg_op("Reading audio info…", move |_cancel| {
                                match crate::ipc_client::DaemonClient::connect(&instance_key)
                                    .and_then(|mut c| c.probe_media_meta(cid))
                                {
                                    Ok((badge, duration_ms)) => {
                                        crate::popup::BgOpOutcome::WavConvertPromptReady {
                                            clip_id: cid,
                                            path,
                                            mode,
                                            badge,
                                            duration_ms,
                                        }
                                    }
                                    Err(_) => crate::popup::BgOpOutcome::Notice(
                                        "Unsupported or unreadable WAV header".to_owned(),
                                    ),
                                }
                            });
                            return;
                        };
                        let end_s = format!("{:02}:{:02}", (dur / 1000) / 60, (dur / 1000) % 60);
                        (dur, "00:00".to_owned(), end_s)
                    }
                };
                let max_pages =
                    if matches!(mode, crate::view_router::ConvertPromptMode::PdfPages { .. }) {
                        ctx.preview_media_meta_cache
                            .borrow()
                            .get(&path)
                            .and_then(|(s, _)| s.as_deref())
                            .and_then(|label| {
                                label
                                    .split_whitespace()
                                    .zip(label.split_whitespace().skip(1))
                                    .find(|(_, unit)| unit.starts_with("page"))
                                    .and_then(|(n, _)| n.parse::<u32>().ok())
                            })
                    } else {
                        None
                    };
                ctx.hide_preview();
                ctx.dismiss_autocomplete();
                ctx.view_stack
                    .open_overlay(crate::view_router::OverlaySheet::ConvertPrompt(
                        crate::view_router::ConvertPromptState {
                            clip_id: cid,
                            path,
                            mode,
                            arg1,
                            arg2,
                            duration_ms,
                            max_pages,
                            error: None,
                        },
                    ));
                ctx.sync_subview_controls();
                ctx.invalidate();
            }
        }
        PreviewCardAction::BatchConvert { kind } => {
            let paths: Vec<String> = cell
                .try_borrow_mut()
                .ok()
                .map(|mut ctx| {
                    let ids: Vec<u64> = ctx
                        .state
                        .multi_selected
                        .iter()
                        .copied()
                        .filter(|id| {
                            ctx.state.items.iter().any(|i| {
                                i.id == *id
                                    && !i.is_sensitive
                                    && i.kind == clipvaz_protocol::WireClipKind::FileList
                            })
                        })
                        .collect();
                    let mut out = Vec::new();
                    for id in ids {
                        if let Some(body) =
                            ctx.client.as_mut().and_then(|c| c.get_clip_body(id).ok())
                        {
                            for line in body.lines().map(str::trim).filter(|l| !l.is_empty()) {
                                let p = std::path::Path::new(line);
                                if p.is_file() {
                                    let is_pdf = p
                                        .extension()
                                        .is_some_and(|e| e.eq_ignore_ascii_case("pdf"));
                                    if kind != clipvaz_protocol::WireConvertKind::PdfMerge || is_pdf
                                    {
                                        out.push(line.to_owned());
                                    }
                                }
                            }
                        }
                    }
                    out
                })
                .unwrap_or_default();
            if paths.len() < 2 {
                if let Ok(mut ctx) = cell.try_borrow_mut() {
                    ctx.state.notice = Some("Select at least 2 existing files".to_owned());
                    ctx.invalidate();
                }
                return;
            }
            start_convert_job_reentrant_safe(
                cell,
                kind,
                paths,
                String::new(),
                String::new(),
                String::new(),
            );
        }
        PreviewCardAction::CancelConvert => {
            if let Ok(mut ctx) = cell.try_borrow_mut() {
                if let Some(ref active) = ctx.active_convert {
                    let jid = active.job_id;
                    if let Some(client) = ctx.client.as_mut() {
                        let _ = client.cancel_convert_job(jid);
                    }
                }
                ctx.active_convert = None;
                unsafe { KillTimer(ctx.hwnd, crate::popup::CONVERT_POLL_TIMER_ID) };
                ctx.invalidate();
                unsafe { InvalidateRect(preview_hwnd, null_mut(), 0) };
            }
        }
        PreviewCardAction::SaveConvertNext => {
            if let Ok(mut ctx) = cell.try_borrow_mut() {
                let pair = ctx.active_convert.as_ref().and_then(|a| {
                    if a.status.output_paths.is_empty() {
                        return None;
                    }
                    Some((a.job_id, a.original_path.clone()))
                });
                if let Some((job_id, orig)) = pair {
                    let saved = ctx.client.as_mut().map(|c| {
                        c.save_convert_next_to_original(job_id, orig, "converted".to_owned())
                    });
                    ctx.state.notice = Some(match saved {
                        Some(Ok(_)) => "Saved next to original file".to_owned(),
                        Some(Err(e)) => format!("Could not save next to original: {e}"),
                        None => "Daemon disconnected".to_owned(),
                    });
                    ctx.invalidate();
                    unsafe { InvalidateRect(preview_hwnd, null_mut(), 0) };
                }
            }
        }
        PreviewCardAction::FileVerifyHash(cid) => {
            crate::popup_menus::execute_paste_action_reentrant_safe(
                cell,
                crate::popup::PasteAction::VerifyFileHashes(cid),
            );
        }
        PreviewCardAction::InstallFfmpegAddon => {
            if let Ok(mut ctx) = cell.try_borrow_mut() {
                ctx.start_ffmpeg_addon_install_ui();
                unsafe { InvalidateRect(preview_hwnd, null_mut(), 0) };
            }
        }
        PreviewCardAction::CancelFfmpegAddon => {
            if let Ok(mut ctx) = cell.try_borrow_mut() {
                ctx.cancel_ffmpeg_addon_install_ui();
                unsafe { InvalidateRect(preview_hwnd, null_mut(), 0) };
            }
        }
        PreviewCardAction::UrlToggleParam(idx) => {
            if let Ok(mut ctx) = cell.try_borrow_mut() {
                if let Some(pos) = ctx
                    .preview
                    .url_disabled_params
                    .iter()
                    .position(|&x| x == idx)
                {
                    ctx.preview.url_disabled_params.remove(pos);
                } else {
                    ctx.preview.url_disabled_params.push(idx);
                }
                unsafe { InvalidateRect(preview_hwnd, null_mut(), 0) };
            }
        }
        PreviewCardAction::UrlCopyRebuilt => {
            let rebuilt = cell.try_borrow().ok().and_then(|ctx| {
                let bd = crate::preview_cards::parse_url_query_params(&ctx.preview.text)?;
                Some(bd.rebuild_without(&ctx.preview.url_disabled_params))
            });
            if let Some(url) = rebuilt
                && copy_color_string_to_clipboard(preview_hwnd, &url)
                && let Ok(mut ctx) = cell.try_borrow_mut()
            {
                mark_card_copied(&mut ctx, preview_hwnd, "url_rebuilt".to_owned());
            }
        }
        PreviewCardAction::UrlShowQr(cid) => {
            crate::popup_menus::execute_paste_action_reentrant_safe(
                cell,
                crate::popup::PasteAction::ShowQr(cid),
            );
        }
        PreviewCardAction::ImageAutoTrim(cid) => {
            let fetched = cell.try_borrow_mut().ok().and_then(|mut ctx| {
                ctx.client
                    .as_mut()
                    .and_then(|c| c.get_clip_thumbnail(cid, 1920, 1920).ok())
                    .or_else(|| {
                        ctx.preview
                            .thumb
                            .as_ref()
                            .filter(|(id, _)| *id == cid)
                            .map(|(_, t)| t.clone())
                    })
            });
            let trimmed_opt = fetched.and_then(|t| {
                clipvaz_core::image_dib::auto_trim_bgra_margin(&t.bgra_premul, t.width, t.height, 8)
                    .map(|(tw, th, trim_bgra)| crate::popup::TrimPreviewState {
                        clip_id: cid,
                        orig_w: t.width,
                        orig_h: t.height,
                        orig_bgra: t.bgra_premul,
                        trim_w: tw,
                        trim_h: th,
                        trim_bgra,
                        show_after: true,
                    })
            });
            if let Ok(mut ctx) = cell.try_borrow_mut() {
                match trimmed_opt {
                    Some(tp) => {
                        ctx.state.notice = Some(format!(
                            "Trim preview: {}×{} → {}×{}",
                            tp.orig_w, tp.orig_h, tp.trim_w, tp.trim_h
                        ));
                        ctx.trim_preview = Some(tp);
                    }
                    None => {
                        ctx.preview.can_trim = Some((cid, false));
                        ctx.state.notice =
                            Some("No solid or transparent margin to trim".to_owned());
                    }
                }
                ctx.invalidate();
                unsafe { InvalidateRect(preview_hwnd, null_mut(), 0) };
            }
        }
        PreviewCardAction::BatchStitchImages { vertical } => {
            let ids: Vec<u64> = cell
                .try_borrow()
                .ok()
                .map(|ctx| {
                    ctx.state
                        .multi_selected
                        .iter()
                        .copied()
                        .filter(|id| {
                            ctx.state.items.iter().any(|i| {
                                i.id == *id
                                    && !i.is_sensitive
                                    && i.kind == clipvaz_protocol::WireClipKind::Image
                            })
                        })
                        .take(4)
                        .collect()
                })
                .unwrap_or_default();
            let imgs: Vec<(u32, u32, Vec<u8>)> = cell
                .try_borrow_mut()
                .ok()
                .map(|mut ctx| {
                    ids.into_iter()
                        .filter_map(|id| {
                            let t = ctx
                                .client
                                .as_mut()?
                                .get_clip_thumbnail(id, 1280, 1280)
                                .ok()?;
                            Some((t.width, t.height, t.bgra_premul))
                        })
                        .collect()
                })
                .unwrap_or_default();
            let outcome = if imgs.len() < 2 {
                Err("Select 2–4 images to stitch")
            } else {
                match clipvaz_core::image_dib::stitch_bgra_images(&imgs, vertical) {
                    Some((ow, oh, buf)) => {
                        if crate::screen_tools::copy_bgra_to_clipboard_dib(ow, oh, &buf) {
                            Ok((imgs.len(), ow, oh))
                        } else {
                            Err("Failed to copy stitched image to clipboard")
                        }
                    }
                    None => Err("Could not stitch selected images (size limit exceeded)"),
                }
            };
            if let Ok(mut ctx) = cell.try_borrow_mut() {
                ctx.state.notice = Some(match outcome {
                    Ok((n, ow, oh)) => format!("Stitched {n} images copied ({ow}×{oh})"),
                    Err(msg) => msg.to_owned(),
                });
                ctx.invalidate();
                unsafe { InvalidateRect(preview_hwnd, null_mut(), 0) };
            }
        }
        PreviewCardAction::OpenAdhocPlaceholders => {
            if let Ok(mut ctx) = cell.try_borrow_mut() {
                let vars = clipvaz_core::daily_tools::detect_adhoc_placeholders(&ctx.preview.text);
                if !vars.is_empty() {
                    let count = vars.len();
                    let body = ctx.preview.text.clone();
                    ctx.open_template_vars_sheet(crate::view_router::TemplateVarsState {
                        template_id: 0,
                        template_title: "Fill Placeholders".to_owned(),
                        values: vec![String::new(); count],
                        options: vec![Vec::new(); count],
                        variables: vars,
                        active_idx: 0,
                        adhoc_body: Some(body),
                    });
                    ctx.invalidate();
                }
            }
        }
        PreviewCardAction::ImageWebP(cid) => {
            crate::popup_menus::execute_paste_action_reentrant_safe(
                cell,
                crate::popup::PasteAction::ResizeImageMaxDim {
                    id: cid,
                    max_dim: 0,
                    format: Some("webp"),
                },
            );
        }
        PreviewCardAction::CurlAction { op } => {
            let out = cell.try_borrow().ok().and_then(|ctx| match op {
                "url" => clipvaz_core::context_tools::curl_extract_url(&ctx.preview.text).ok(),
                "strip" => clipvaz_core::context_tools::curl_strip_headers(&ctx.preview.text).ok(),
                "fetch" => clipvaz_core::context_tools::curl_to_fetch(&ctx.preview.text).ok(),
                "python" => {
                    clipvaz_core::context_tools::curl_to_python_requests(&ctx.preview.text).ok()
                }
                _ => None,
            });
            if let Some(res) = out
                && copy_color_string_to_clipboard(preview_hwnd, &res)
                && let Ok(mut ctx) = cell.try_borrow_mut()
            {
                mark_card_copied(&mut ctx, preview_hwnd, format!("curl_{op}"));
            }
        }
        PreviewCardAction::BatchMergePaste => {
            let merged = cell.try_borrow_mut().ok().map(|mut ctx| {
                let ids: Vec<(u64, String)> = ctx
                    .state
                    .multi_selected
                    .iter()
                    .filter_map(|&id| {
                        ctx.state
                            .items
                            .iter()
                            .find(|i| i.id == id && !i.is_sensitive)
                            .map(|i| (i.id, i.preview.clone()))
                    })
                    .collect();
                let bodies: Vec<String> = ids
                    .into_iter()
                    .map(|(id, fallback)| {
                        ctx.client
                            .as_mut()
                            .and_then(|c| c.get_clip_body(id).ok())
                            .unwrap_or(fallback)
                    })
                    .collect();
                let refs: Vec<&str> = bodies.iter().map(String::as_str).collect();
                clipvaz_core::multi_select::merge_selected_texts(&refs, "\n")
            });
            if let Some(txt) = merged
                && !txt.is_empty()
            {
                crate::popup_menus::paste_text_reentrant_safe(cell, txt);
            }
        }
        PreviewCardAction::SvgOptimize => {
            let opt = cell
                .try_borrow()
                .ok()
                .map(|ctx| clipvaz_core::role_tools::optimize_svg(&ctx.preview.text));
            match opt {
                Some(Ok(s)) => {
                    if copy_color_string_to_clipboard(preview_hwnd, &s) {
                        if let Ok(mut ctx) = cell.try_borrow_mut() {
                            mark_card_copied(&mut ctx, preview_hwnd, "svg_opt".to_owned());
                        }
                    } else if let Ok(mut ctx) = cell.try_borrow_mut() {
                        ctx.state.notice = Some("Failed to copy optimized SVG".to_owned());
                        ctx.invalidate();
                    }
                }
                Some(Err(err)) => {
                    if let Ok(mut ctx) = cell.try_borrow_mut() {
                        ctx.state.notice = Some(err.to_owned());
                        ctx.invalidate();
                    }
                }
                None => {}
            }
        }
        PreviewCardAction::SvgDataUri => {
            let uri = cell
                .try_borrow()
                .ok()
                .map(|ctx| clipvaz_core::role_tools::svg_to_css_data_uri(&ctx.preview.text));
            match uri {
                Some(Ok(s)) => {
                    if copy_color_string_to_clipboard(preview_hwnd, &s) {
                        if let Ok(mut ctx) = cell.try_borrow_mut() {
                            mark_card_copied(&mut ctx, preview_hwnd, "svg_uri".to_owned());
                        }
                    } else if let Ok(mut ctx) = cell.try_borrow_mut() {
                        ctx.state.notice = Some("Failed to copy SVG data URI".to_owned());
                        ctx.invalidate();
                    }
                }
                Some(Err(err)) => {
                    if let Ok(mut ctx) = cell.try_borrow_mut() {
                        ctx.state.notice = Some(err.to_owned());
                        ctx.invalidate();
                    }
                }
                None => {}
            }
        }
        PreviewCardAction::RegexPromptTest => {
            if let Ok(mut ctx) = cell.try_borrow_mut()
                && let Some(cid) = ctx.preview.clip_id
                && let Some(rx) = crate::preview_cards::parse_regex_card_info(&ctx.preview.text)
            {
                let sample = ctx
                    .state
                    .items
                    .iter()
                    .find(|it| it.id != cid && !it.is_sensitive && !it.preview.is_empty())
                    .map(|it| it.preview.clone())
                    .unwrap_or_else(|| "test@example.com 12345".to_owned());
                match crate::preview_cards::test_regex_sample(&rx.pattern, &sample) {
                    Ok(matched) => {
                        ctx.preview.regex_test = Some((cid, sample, matched));
                    }
                    Err(err) => {
                        ctx.state.notice = Some(format!("Regex test failed: {err}"));
                        ctx.invalidate();
                    }
                }
                unsafe { InvalidateRect(preview_hwnd, null_mut(), 0) };
            }
        }
        PreviewCardAction::DataUriSaveImage(cid) => {
            crate::popup_menus::execute_paste_action_reentrant_safe(
                cell,
                crate::popup::PasteAction::Base64ToImageFile(cid),
            );
        }
        PreviewCardAction::FileLoadCloudPreview(cid) => {
            let reveal = cell.try_borrow_mut().ok().and_then(|mut ctx| {
                ctx.preview.cloud_load_allowed = Some(cid);
                ctx.sync_hover_preview(None)
            });
            if let Some(phwnd) = reveal {
                unsafe {
                    windows_sys::Win32::Graphics::Gdi::UpdateWindow(phwnd);
                    let _ = windows_sys::Win32::Graphics::Dwm::DwmFlush();
                    crate::popup_chrome::set_dwm_cloak(phwnd, false);
                }
            }
        }
        PreviewCardAction::UndoPreviewTransform => {
            let reveal = cell
                .try_borrow_mut()
                .ok()
                .and_then(|mut ctx| ctx.undo_preview_transform());
            if let Some(phwnd) = reveal {
                unsafe {
                    windows_sys::Win32::Graphics::Gdi::UpdateWindow(phwnd);
                    let _ = windows_sys::Win32::Graphics::Dwm::DwmFlush();
                    crate::popup_chrome::set_dwm_cloak(phwnd, false);
                }
            }
        }
        PreviewCardAction::CopyPreviewText => {
            let txt = cell.try_borrow().ok().map(|ctx| ctx.preview.text.clone());
            if let Some(t) = txt
                && !t.is_empty()
                && copy_color_string_to_clipboard(preview_hwnd, &t)
                && let Ok(mut ctx) = cell.try_borrow_mut()
            {
                mark_card_copied(&mut ctx, preview_hwnd, "preview_tx_copy".to_owned());
            }
        }
        PreviewCardAction::PastePreviewText => {
            let txt = cell.try_borrow().ok().map(|ctx| ctx.preview.text.clone());
            if let Some(t) = txt
                && !t.is_empty()
            {
                crate::popup_menus::paste_text_reentrant_safe(cell, t);
            }
        }
    }
}

/// Paints the 5-swatch Dominant Palette + `OCR` / `WebP` quick bar beneath an Image Hero.
fn paint_image_palette_bar(canvas: &mut Canvas, ctx: &WindowCtx, w: i32, top: i32, bottom: i32) {
    let p = ctx.palette;
    let m = ctx.dip(10);
    let cid = ctx.preview.clip_id.unwrap_or(0);
    let sw = ctx.dip(18);
    let sy = top + ((bottom - top - sw) / 2).max(2);
    let mut sx = m;
    let mut hits = ctx.preview.card_hits.borrow_mut();

    if let Some((_, pal)) = ctx
        .preview
        .img_palette
        .as_ref()
        .filter(|(id, _)| *id == cid)
    {
        for (idx, &rgb) in pal.iter().enumerate() {
            let r = RECT {
                left: sx,
                top: sy,
                right: sx + sw,
                bottom: sy + sw,
            };
            let key = format!("img_sw_{idx}");
            let hex = format!("#{rgb:06X}");
            canvas.rounded_bordered_alpha(r, ctx.dip(4), rgb, 245, p.card_border, 200);
            if ctx.is_card_copied(&key) {
                canvas.text_centered(ctx.fonts.icon_small, contrast_ink(rgb), r, "\u{E73E}");
            }
            hits.push((
                r,
                crate::preview_cards::PreviewCardAction::CopyValue { key, value: hex },
            ));
            sx += sw + ctx.dip(5);
        }
    }

    let btn_h = ctx.dip(20);
    let by = top + ((bottom - top - btn_h) / 2).max(2);
    let webp_rc = RECT {
        left: w - m - ctx.dip(46),
        top: by,
        right: w - m,
        bottom: by + btn_h,
    };
    let can_trim = ctx.preview.can_trim.is_some_and(|(id, ok)| id == cid && ok);
    let webp_ok = ctx.is_card_copied("img_webp");
    if can_trim {
        let trim_rc = RECT {
            left: webp_rc.left - ctx.dip(5) - ctx.dip(40),
            top: by,
            right: webp_rc.left - ctx.dip(5),
            bottom: by + btn_h,
        };
        canvas.rounded_bordered_alpha(trim_rc, ctx.dip(4), p.card_bg, 220, p.card_border, 200);
        canvas.text_centered(ctx.fonts.micro, p.secondary, trim_rc, "Trim");
        hits.push((
            trim_rc,
            crate::preview_cards::PreviewCardAction::ImageAutoTrim(cid),
        ));
    }
    canvas.rounded_bordered_alpha(
        webp_rc,
        ctx.dip(4),
        if webp_ok { 0x22C55E } else { p.card_bg },
        if webp_ok { 40 } else { 220 },
        if webp_ok { 0x22C55E } else { p.card_border },
        200,
    );
    canvas.text_centered(
        ctx.fonts.micro,
        if webp_ok { 0x22C55E } else { p.secondary },
        webp_rc,
        if webp_ok { "✓" } else { "WebP" },
    );
    hits.push((
        webp_rc,
        crate::preview_cards::PreviewCardAction::ImageWebP(cid),
    ));
}

fn convert_category_for_kind(kind: clipvaz_protocol::WireConvertKind) -> Option<u8> {
    use clipvaz_protocol::WireConvertKind as K;
    match kind {
        K::PdfCompressBalanced
        | K::PdfCompressSmall
        | K::PdfExtractText
        | K::PdfRotate90Cw
        | K::PdfRotate90Ccw
        | K::PdfStripMetadata
        | K::PdfKeepPages
        | K::PdfDeletePages
        | K::PdfMerge => Some(0),
        K::VideoTo720p
        | K::VideoExtractAudio
        | K::VideoMuteAudio
        | K::VideoRemuxMp4
        | K::VideoToGif => Some(1),
        K::AudioToMp3 | K::AudioToM4a | K::AudioTrimWav | K::AudioSplitWav | K::AudioStripId3 => {
            Some(2)
        }
        K::SubtitleSrtToVtt
        | K::SubtitleVttToSrt
        | K::DocCsvToTsv
        | K::DocTsvToCsv
        | K::DocCsvToJson
        | K::DocCsvToMd
        | K::DocEnvStripValues
        | K::DocJsonToYaml
        | K::DocConfigToJson
        | K::DocConfigToToml
        | K::SvgOptimizeFile
        | K::SvgFileToDataUri => Some(3),
        K::ImageStripAiLabels | K::ImageStripAllMetadata => Some(4),
        K::ArchiveCreateZip => None,
    }
}

/// Shared re-entrant-safe launcher for call-by-need file converter jobs (used by Preview Panel,
/// Batch Inspector, ConvertPrompt overlay, and context menu `Compress PDF`).
pub(crate) fn start_convert_job_reentrant_safe(
    cell: &RefCell<WindowCtx>,
    kind: clipvaz_protocol::WireConvertKind,
    input_paths: Vec<String>,
    range_arg: String,
    start_arg: String,
    end_arg: String,
) {
    if let Ok(mut ctx) = cell.try_borrow_mut() {
        let Some(first_path) = input_paths.first().cloned() else {
            return;
        };
        let cid = ctx.preview.clip_id.unwrap_or(0);
        let job_id = ctx.next_convert_job_id;
        ctx.next_convert_job_id = ctx.next_convert_job_id.saturating_add(1);
        let req = crate::ipc_client::StartConvertReq {
            job_id,
            kind,
            input_paths,
            range_arg,
            start_arg,
            end_arg,
            allow_remote: false,
        };
        let res = ctx
            .client
            .as_mut()
            .and_then(|c| c.start_convert_job(req).ok());
        if let Some(status) = res {
            if let Some(cat) = convert_category_for_kind(kind) {
                ctx.last_convert_kind.insert(cat, kind);
            }
            let running = status.state == clipvaz_protocol::WireConvertState::Running;
            ctx.active_convert = Some(crate::convert_cards::ActiveConvertUiState {
                job_id,
                clip_id: cid,
                original_path: first_path,
                kind,
                status,
            });
            if running {
                unsafe { SetTimer(ctx.hwnd, crate::popup::CONVERT_POLL_TIMER_ID, 120, None) };
            }
            ctx.invalidate();
            if !ctx.preview_hwnd.is_null() {
                unsafe { InvalidateRect(ctx.preview_hwnd, null_mut(), 0) };
            }
        } else {
            ctx.state.notice = Some("Could not start conversion".to_owned());
            ctx.invalidate();
        }
    }
}

/// Computes the 5 floating toolbar pill rects `(copy_all, copy_sel, edit_save, engine, close)`
/// centered near the top of `img_rc` for the Interactive Text Extractor Overlay.
fn ocr_overlay_toolbar_rects(
    img_rc: RECT,
    has_selection: bool,
    dip: impl Fn(i32) -> i32,
) -> (RECT, RECT, RECT, RECT, RECT) {
    let h = dip(22);
    let gap = dip(4);
    let w_all = dip(56);
    let w_sel = if has_selection { dip(84) } else { 0 };
    let w_edit = dip(68);
    let w_eng = dip(48);
    let w_close = dip(20);
    let total = w_all
        + if has_selection { gap + w_sel } else { 0 }
        + gap
        + w_edit
        + gap
        + w_eng
        + gap
        + w_close;
    let cx = (img_rc.left + img_rc.right) / 2;
    let mut x = (cx - total / 2).max(img_rc.left + dip(6));
    let top = img_rc.top + dip(8);
    let bot = top + h;

    let copy_all = RECT {
        left: x,
        top,
        right: x + w_all,
        bottom: bot,
    };
    x += w_all + gap;

    let copy_sel = if has_selection {
        let r = RECT {
            left: x,
            top,
            right: x + w_sel,
            bottom: bot,
        };
        x += w_sel + gap;
        r
    } else {
        RECT {
            left: 0,
            top: 0,
            right: 0,
            bottom: 0,
        }
    };

    let edit_save = RECT {
        left: x,
        top,
        right: x + w_edit,
        bottom: bot,
    };
    x += w_edit + gap;

    let engine = RECT {
        left: x,
        top,
        right: x + w_eng,
        bottom: bot,
    };
    x += w_eng + gap;

    let close = RECT {
        left: x,
        top,
        right: x + w_close,
        bottom: bot,
    };
    (copy_all, copy_sel, edit_save, engine, close)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::preview_inspectors::compute_link_preview_content_height_dip;
    use crate::preview_shell::can_open_file_with_shell;
    use crate::preview_toolbar::compute_inline_find_layout;

    #[test]
    fn inline_find_layout_stays_non_overlapping_at_narrow_and_normal_widths() {
        for (w, show_repl) in [(300, false), (300, true), (420, false), (420, true)] {
            let lay = compute_inline_find_layout(w, 0, show_repl, |v| v);
            assert!(lay.toggle_rc.right < lay.find_input.left);
            assert!(lay.find_input.right < lay.case_rc.left);
            assert!(lay.case_rc.right < lay.regex_rc.left);
            assert!(lay.regex_rc.right < lay.count_rc.left);
            assert!(lay.count_rc.right < lay.prev_rc.left);
            assert!(lay.prev_rc.right < lay.next_rc.left);
            assert!(lay.next_rc.right < lay.close_rc.left);
            if show_repl {
                let rin = lay.replace_input.unwrap();
                let one = lay.replace_one_rc.unwrap();
                let all = lay.replace_all_rc.unwrap();
                assert!(rin.right < one.left);
                assert!(one.right < all.left);
                assert!(all.right < w);
            }
        }
    }

    #[test]
    fn flow_row_button_rects_clips_overflow_without_overlap() {
        let rects = flow_row_button_rects(10, 8, 22, 5, 130, &[40, 50, 40]);
        assert_eq!(rects.len(), 2);
        assert_eq!((rects[0].left, rects[0].right), (10, 50));
        assert_eq!((rects[1].left, rects[1].right), (55, 105));
        assert!(rects[1].right <= 130);
    }

    #[test]
    fn ocr_overlay_toolbar_rects_stays_ordered_at_100_and_150_dpi() {
        for scale in [100, 150] {
            let dip = |v: i32| (v * scale + 50) / 100;
            let img = RECT {
                left: 0,
                top: 0,
                right: dip(360),
                bottom: dip(240),
            };
            let (all, sel, edit, eng, close) = ocr_overlay_toolbar_rects(img, true, dip);
            assert!(all.right < sel.left);
            assert!(sel.right < edit.left);
            assert!(edit.right < eng.left);
            assert!(eng.right < close.left);
            assert!(close.right <= img.right);
        }
    }

    #[test]
    fn link_preview_autofit_height_eliminates_empty_space_without_og_banner() {
        let compact = compute_link_preview_content_height_dip(420, false, None, false, true);
        let loading = compute_link_preview_content_height_dip(420, false, None, true, true);
        let with_og =
            compute_link_preview_content_height_dip(420, false, Some((1280, 640)), false, true);
        let with_warn = compute_link_preview_content_height_dip(420, true, None, false, true);
        assert!(
            compact < 220,
            "failed/compact link should fit tightly, got {compact}"
        );
        assert!(loading > compact);
        assert!(with_og > loading);
        assert_eq!(with_warn, compact + 48);
    }

    #[test]
    fn can_open_file_with_shell_fails_closed_on_sensitive_unc_and_missing() {
        assert!(!can_open_file_with_shell(""));
        assert!(!can_open_file_with_shell("C:\\a.txt\nC:\\b.txt"));
        assert!(!can_open_file_with_shell(r"\\server\share\report.pdf"));
        assert!(!can_open_file_with_shell(r"C:\app\.env"));
        assert!(!can_open_file_with_shell(r"C:\certs\private.pem"));
        assert!(!can_open_file_with_shell(r"C:\certs\private.pem:$DATA"));
        assert!(!can_open_file_with_shell(r#"C:\docs\a"b.txt"#));
        assert!(!can_open_file_with_shell(
            r"C:\definitely-nonexistent-clipvaz-file-12345.txt"
        ));
        let tmp =
            std::env::temp_dir().join(format!("clipvaz-shell-check-{}.txt", std::process::id()));
        std::fs::write(&tmp, "safe").expect("write temp file");
        let ok = can_open_file_with_shell(&tmp.to_string_lossy());
        #[cfg(windows)]
        {
            let link =
                std::env::temp_dir().join(format!("clipvaz-shell-sym-{}.txt", std::process::id()));
            let secret = std::env::temp_dir()
                .join(format!("clipvaz-shell-secret-{}.pem", std::process::id()));
            let _ = std::fs::write(&secret, "dummy");
            if std::os::windows::fs::symlink_file(&secret, &link).is_ok() {
                assert!(
                    !can_open_file_with_shell(&link.to_string_lossy()),
                    "symlink pointing to sensitive .pem must be rejected"
                );
                let _ = std::fs::remove_file(&link);
            }
            let _ = std::fs::remove_file(&secret);
        }
        let _ = std::fs::remove_file(&tmp);
        assert!(
            ok,
            "valid local regular file must pass shell open validation"
        );
    }

    #[test]
    fn plain_footer_find_and_open_with_do_not_overlap() {
        let dip = |v: i32| v;
        let ow = open_with_pill_rect(340, 200, 226, dip);
        let find_with_ow = plain_footer_find_rect(340, 200, 226, true, dip);
        let find_solo = plain_footer_find_rect(340, 200, 226, false, dip);
        assert!(find_with_ow.right < ow.left);
        assert_eq!(find_solo.right, 330);
        // Stepper clears Find even when Open With is also visible.
        let sr = plain_footer_stepper_right(340, 200, 226, true, true, dip);
        assert!(sr < find_with_ow.left);
    }

    #[test]
    fn annotate_toolbar_rects_stay_ordered_with_five_color_dots() {
        let img = RECT {
            left: 0,
            top: 0,
            right: 420,
            bottom: 300,
        };
        let (tools, dots) = annotate_toolbar_rects(img, |v| v);
        for i in 0..5 {
            assert!(tools[i].right < tools[i + 1].left);
        }
        assert!(tools[5].right < dots[0].left);
        for i in 0..4 {
            assert!(dots[i].right < dots[i + 1].left);
        }
        assert!(dots[4].right <= img.right);
        let narrow = RECT {
            left: 0,
            top: 0,
            right: 200,
            bottom: 150,
        };
        let (ntools, ndots) = annotate_toolbar_rects(narrow, |v| v);
        assert!(ntools[0].left >= narrow.left);
        assert!(ntools[5].right < ndots[0].left);
        assert!(ndots[4].right <= narrow.right);
        // Rich footer stepper must stay strictly left of Raw/View pills.
        let (raw_rc, _) = preview_mode_pill_rects(380, 200, 226, |v| v);
        let sr = rich_footer_stepper_right(380, 200, 226, false, true, |v| v);
        assert!(sr < raw_rc.left);
    }
}
