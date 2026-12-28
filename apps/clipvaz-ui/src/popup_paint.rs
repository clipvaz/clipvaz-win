//! Fluent 2 offscreen DIB canvas rendering for the main popup and side preview popover.

use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use std::time::{SystemTime, UNIX_EPOCH};

use clipvaz_core::smart_content::{SmartKind, detect_smart_kind};
use clipvaz_protocol::WireClipKind;
use windows_sys::Win32::Foundation::RECT;
use windows_sys::Win32::Graphics::Gdi::{BeginPaint, EndPaint, PAINTSTRUCT};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::GetFocus;
use windows_sys::Win32::UI::WindowsAndMessaging::GetClientRect;

use crate::popup::{
    FOOTER_HEIGHT_DIP, LIST_TOP_DIP, MARGIN_DIP, ROW_GAP_DIP, ROW_INSET_DIP, SEARCH_BAR_HEIGHT_DIP,
    SECTION_TOP_DIP, SESSION_ROW_HEIGHT_DIP, WindowCtx,
};
use crate::popup_chrome::read_edit_selection;
use crate::popup_layout::{
    CategoryBarLayout, CategoryBarParams, HeaderButtonsRects, TabBarRects, is_image_file_clip,
    item_display_text, item_row_metrics, row_action_rects, source_app_fallback_glyph,
};
use crate::popup_state::{
    ActiveTab, MAX_QUEUE_LEN, PlaceholderAnimator, PopupState, PopupStatus, parse_query,
    suggest_at_completion,
};
use crate::render::Palette;
use crate::render::{Canvas, contrast_ink};

/// Height of the compact P2-06 queue resolution strip (shown only when a paste outcome is unclear).
pub(crate) const QUEUE_RES_BAR_HEIGHT_DIP: i32 = 46;

fn paint_queue_resolution_bar(
    canvas: &mut Canvas,
    ctx: &WindowCtx,
    width: i32,
    inset: i32,
    list_top: i32,
    p: crate::render::Palette,
) {
    let Some(pending) = ctx.state.queue.pending() else {
        *ctx.queue_res_rects.borrow_mut() = [RECT::default(); 4];
        return;
    };
    let bar_h = ctx.dip(QUEUE_RES_BAR_HEIGHT_DIP);
    let bar_rc = RECT {
        left: inset,
        top: list_top - bar_h + ctx.dip(2),
        right: width - inset,
        bottom: list_top - ctx.dip(6),
    };
    let amber = 0xF59E0Bu32;
    canvas.rounded_bordered_alpha(bar_rc, ctx.dip(6), amber, 28, amber, 128);
    let label_rc = RECT {
        left: bar_rc.left + ctx.dip(8),
        top: bar_rc.top + ctx.dip(2),
        right: bar_rc.right - ctx.dip(8),
        bottom: bar_rc.top + ctx.dip(17),
    };
    let msg = format!(
        "Field pending ({}) · Ctrl+V or choose:",
        pending.reason.short_label()
    );
    canvas.text(ctx.fonts.micro, p.fg, label_rc, &msg);

    let btn_top = bar_rc.top + ctx.dip(19);
    let btn_bot = bar_rc.bottom - ctx.dip(4);
    let gap = ctx.dip(4);
    let labels = ["Mark Pasted (Y)", "Skip (K)", "Copy", "Clear"];
    let widths_dip = [96, 56, 46, 44];
    let mut x = bar_rc.left + ctx.dip(8);
    let max_r = bar_rc.right - ctx.dip(8);
    let mut rects = [RECT::default(); 4];
    for (i, (&label, &wd)) in labels.iter().zip(widths_dip.iter()).enumerate() {
        let w = ctx.dip(wd).min((max_r - x).max(0));
        if w <= 0 {
            continue;
        }
        let r = RECT {
            left: x,
            top: btn_top,
            right: x + w,
            bottom: btn_bot,
        };
        rects[i] = r;
        let (fill_c, fill_a, border_c, border_a, text_c) = if i == 0 {
            (amber, 46, amber, 155, p.fg)
        } else {
            (p.keycap, 150, p.keycap_border, 220, p.secondary)
        };
        canvas.rounded_bordered_alpha(r, ctx.dip(4), fill_c, fill_a, border_c, border_a);
        canvas.text_centered(ctx.fonts.micro, text_c, r, label);
        x += w + gap;
    }
    *ctx.queue_res_rects.borrow_mut() = rects;
}

pub(crate) fn paint_popup(ctx: &mut WindowCtx) {
    let mut ps = PAINTSTRUCT::default();
    let dst = unsafe { BeginPaint(ctx.hwnd, &mut ps) };
    if dst.is_null() {
        return;
    }
    let mut rc = RECT::default();
    unsafe { GetClientRect(ctx.hwnd, &mut rc) };
    let width = rc.right - rc.left;
    let height = rc.bottom - rc.top;
    let p = ctx.palette;

    let m = ctx.dip(MARGIN_DIP);
    let search_h = ctx.dip(SEARCH_BAR_HEIGHT_DIP);
    let frame = crate::popup_layout::compute_frame_layout(
        width,
        height,
        search_h,
        ctx.dip(FOOTER_HEIGHT_DIP),
        m,
    );

    let Some(mut canvas) = Canvas::take_or_new(
        &ctx.main_canvas,
        dst,
        width,
        height,
        p.bg,
        ctx.dark,
        ctx.acrylic_active,
    ) else {
        unsafe { EndPaint(ctx.hwnd, &ps) };
        return;
    };
    let glass = ctx.acrylic_active;

    // Single-Window ViewStack: render active Sub-View (+ optional OverlaySheet) in-place!
    if !ctx.view_stack.is_main_list() {
        let mut hits = crate::subview_ui::paint_subview(&mut canvas, ctx, width, height);
        if ctx.view_stack.has_overlay() {
            hits = crate::subview_ui::paint_overlay_sheet(&mut canvas, ctx, width, height);
        }
        *ctx.subview_hits.borrow_mut() = hits;
        let (border_hex, border_alpha) = if glass {
            (p.glass_layer, if ctx.dark { 22u32 } else { 32u32 })
        } else {
            (p.card_border, 255u32)
        };
        canvas.fill_rect_alpha(
            RECT {
                left: 0,
                top: 0,
                right: width,
                bottom: 1,
            },
            border_hex,
            border_alpha,
        );
        canvas.fill_rect_alpha(
            RECT {
                left: 0,
                top: height - 1,
                right: width,
                bottom: height,
            },
            border_hex,
            border_alpha,
        );
        canvas.fill_rect_alpha(
            RECT {
                left: 0,
                top: 0,
                right: 1,
                bottom: height,
            },
            border_hex,
            border_alpha,
        );
        canvas.fill_rect_alpha(
            RECT {
                left: width - 1,
                top: 0,
                right: width,
                bottom: height,
            },
            border_hex,
            border_alpha,
        );
        canvas.blit(dst);
        *ctx.main_canvas.borrow_mut() = Some(canvas);
        unsafe { EndPaint(ctx.hwnd, &ps) };
        return;
    }

    // 1. Compact Raycast search bar with inline @-filter chips and Tab autofill
    canvas.text(
        ctx.fonts.icon,
        p.muted,
        RECT {
            left: frame.header_rc.left,
            top: frame.header_rc.top,
            right: ctx.dip(32),
            bottom: frame.header_rc.bottom,
        },
        "\u{e721}",
    );
    let parsed_q = parse_query(&ctx.state.query);
    if ctx.state.mini_mode {
        // Subtle 28x3 DIP top drag-grip pill indicating the Mini Mode window is draggable.
        let grip_w = ctx.dip(28);
        let grip_h = ctx.dip(3).max(2);
        let gx = (width - grip_w) / 2;
        let gy = ctx.dip(4);
        let grip_rect = RECT {
            left: gx,
            top: gy,
            right: gx + grip_w,
            bottom: gy + grip_h,
        };
        if glass {
            canvas.rounded_rect_alpha(grip_rect, ctx.dip(2), p.glass_layer, 68);
        } else {
            canvas.rounded_rect(grip_rect, ctx.dip(2), p.muted);
        }
    }
    let chips = parsed_q.active_chips();
    let has_ac_items = ctx
        .autocomplete
        .as_ref()
        .is_some_and(|a| !a.items.is_empty());
    let ghost_suffix: Option<String> = ctx
        .autocomplete
        .as_ref()
        .and_then(|ac| {
            clipvaz_core::search_guide::selected_ghost_suffix(
                &ctx.state.query,
                ac,
                ctx.autocomplete_idx,
            )
        })
        .or_else(|| suggest_at_completion(&ctx.state.query).map(|(_, s)| s.to_owned()));

    let mut text_left = ctx.dip(34);
    let hdr_btns = HeaderButtonsRects::compute(width, m, search_h, |v| ctx.dip(v));
    let right_reserve = if ctx.state.query_error.is_some() {
        ctx.dip(154)
    } else if ghost_suffix.is_some() || has_ac_items {
        ctx.dip(112)
    } else {
        ctx.dip(84)
    };
    let search_right = (width - m - right_reserve).max(text_left + ctx.dip(40));

    let edit_focused = !ctx.edit_hwnd.is_null() && unsafe { GetFocus() } == ctx.edit_hwnd;
    {
        // Render recognized @-filters as compact rounded accent chips inline
        for chip in &chips {
            let wchip: Vec<u16> = OsStr::new(chip).encode_wide().collect();
            let chip_w = canvas.measure_wide_width(ctx.fonts.micro, &wchip) + ctx.dip(12);
            if text_left + chip_w + ctx.dip(40) > search_right {
                break;
            }
            let chip_rect = RECT {
                left: text_left,
                top: ctx.dip(9),
                right: text_left + chip_w,
                bottom: search_h - ctx.dip(9),
            };
            canvas.rounded_bordered_alpha(chip_rect, ctx.dip(5), p.accent, 34, p.accent, 84);
            canvas.text_centered(ctx.fonts.micro, p.fg, chip_rect, chip);
            text_left = chip_rect.right + ctx.dip(5);
        }

        let search_rect = RECT {
            left: text_left,
            top: 0,
            right: search_right,
            bottom: search_h,
        };
        let display_query: String = if chips.is_empty() || ghost_suffix.is_some() {
            if chips.is_empty() {
                ctx.state.query.clone()
            } else {
                let mut rest = parsed_q.text.clone();
                if let Some(last) = ctx.state.query.split_whitespace().last()
                    && ghost_suffix.is_some()
                    && !rest.ends_with(last)
                {
                    if !rest.is_empty() {
                        rest.push(' ');
                    }
                    rest.push_str(last);
                }
                rest
            }
        } else {
            parsed_q.text.clone()
        };

        if display_query.is_empty() && chips.is_empty() {
            let is_id = ctx.state.is_id();
            if !edit_focused {
                canvas.text(
                    ctx.fonts.search,
                    p.muted,
                    search_rect,
                    PlaceholderAnimator::unfocused_text(is_id),
                );
            } else {
                let curr_hint = ctx.placeholder_anim.current_text(is_id);
                if let Some(prev_hint) = ctx.placeholder_anim.prev_text(is_id) {
                    let t = ctx.placeholder_anim.eased();
                    let slide_px = ctx.dip(12) as f32;
                    let prev_dy = -(t * slide_px).round() as i32;
                    let curr_dy = ((1.0 - t) * slide_px).round() as i32;
                    let prev_col = lerp_rgb(p.muted, p.bg, t);
                    let curr_col = lerp_rgb(p.bg, p.muted, t);
                    canvas.set_clip_y(
                        search_rect.top + ctx.dip(4),
                        search_rect.bottom - ctx.dip(4),
                    );
                    canvas.text(
                        ctx.fonts.search,
                        prev_col,
                        RECT {
                            left: search_rect.left,
                            top: search_rect.top + prev_dy,
                            right: search_rect.right,
                            bottom: search_rect.bottom + prev_dy,
                        },
                        prev_hint,
                    );
                    canvas.text(
                        ctx.fonts.search,
                        curr_col,
                        RECT {
                            left: search_rect.left,
                            top: search_rect.top + curr_dy,
                            right: search_rect.right,
                            bottom: search_rect.bottom + curr_dy,
                        },
                        curr_hint,
                    );
                    canvas.clear_clip_y();
                } else {
                    canvas.text(ctx.fonts.search, p.muted, search_rect, curr_hint);
                }
            }
            if edit_focused && ctx.caret_visible {
                canvas.fill_rect_alpha(
                    RECT {
                        left: search_rect.left,
                        top: ctx.dip(11),
                        right: search_rect.left + ctx.dip(2).max(1),
                        bottom: search_h - ctx.dip(11),
                    },
                    p.accent,
                    235,
                );
            }
        } else {
            let wide_q: Vec<u16> = OsStr::new(&display_query).encode_wide().collect();
            let text_w = canvas.measure_wide_width(ctx.fonts.search, &wide_q);
            if chips.is_empty() {
                let (sel_start, sel_end) = read_edit_selection(ctx.edit_hwnd, wide_q.len());
                if sel_start < sel_end {
                    let x_start = search_rect.left
                        + canvas.measure_wide_width(ctx.fonts.search, &wide_q[..sel_start]);
                    let x_end = (search_rect.left
                        + canvas.measure_wide_width(ctx.fonts.search, &wide_q[..sel_end]))
                    .min(search_rect.right);
                    if x_end > x_start {
                        canvas.rounded_rect_alpha(
                            RECT {
                                left: x_start,
                                top: ctx.dip(9),
                                right: x_end,
                                bottom: search_h - ctx.dip(9),
                            },
                            ctx.dip(4),
                            p.accent,
                            90,
                        );
                    }
                }
            }
            if !display_query.is_empty() {
                canvas.text(ctx.fonts.search, p.fg, search_rect, &display_query);
            }
            if let Some(ref suffix) = ghost_suffix {
                let ghost_left = search_rect.left + text_w;
                if ghost_left + ctx.dip(8) < search_rect.right {
                    canvas.text(
                        ctx.fonts.search,
                        p.subtle,
                        RECT {
                            left: ghost_left,
                            top: 0,
                            right: search_rect.right,
                            bottom: search_h,
                        },
                        suffix,
                    );
                }
            }
            if ghost_suffix.is_some() || has_ac_items {
                let tab_right = hdr_btns.mini_mode.left - ctx.dip(6);
                let tab_rect = RECT {
                    left: tab_right - ctx.dip(28),
                    top: ctx.dip(10),
                    right: tab_right,
                    bottom: search_h - ctx.dip(10),
                };
                canvas.rounded_bordered_alpha(tab_rect, ctx.dip(4), p.accent, 24, p.accent, 80);
                canvas.text_centered(ctx.fonts.micro, p.muted, tab_rect, "Tab");
            }
            if edit_focused && ctx.caret_visible {
                let caret_x = if chips.is_empty() {
                    let (_, sel_end) = read_edit_selection(ctx.edit_hwnd, wide_q.len());
                    search_rect.left
                        + canvas.measure_wide_width(ctx.fonts.search, &wide_q[..sel_end])
                } else {
                    search_rect.left + text_w
                }
                .min(search_rect.right - 2);
                canvas.fill_rect_alpha(
                    RECT {
                        left: caret_x,
                        top: ctx.dip(11),
                        right: caret_x + ctx.dip(2).max(1),
                        bottom: search_h - ctx.dip(11),
                    },
                    p.accent,
                    235,
                );
            }
        }
    }
    if ctx.state.query_error.is_some() {
        let err_lbl = if width < ctx.dip(300) {
            "Bad regex"
        } else {
            "Invalid regex"
        };
        canvas.text_right(
            ctx.fonts.micro,
            0xf87171,
            RECT {
                left: (hdr_btns.mini_mode.left - ctx.dip(78)).max(ctx.dip(34)),
                top: 0,
                right: hdr_btns.mini_mode.left - ctx.dip(6),
                bottom: search_h,
            },
            err_lbl,
        );
    }
    // Top-right 3 compact header buttons: Pin Mini Mode, Settings, Close.
    if ctx.state.mini_mode {
        canvas.rounded_rect_alpha(hdr_btns.mini_mode, ctx.dip(6), p.card_bg, 240);
        canvas.rounded_bordered_alpha(hdr_btns.mini_mode, ctx.dip(6), p.accent, 30, p.accent, 130);
    } else if ctx.mini_btn_hovered {
        canvas.rounded_bordered_alpha(
            hdr_btns.mini_mode,
            ctx.dip(6),
            p.row_selected,
            230,
            p.row_selected_border,
            220,
        );
    }
    canvas.text_centered(
        ctx.fonts.icon,
        if ctx.state.mini_mode {
            p.accent
        } else if ctx.mini_btn_hovered {
            p.fg
        } else {
            p.muted
        },
        hdr_btns.mini_mode,
        "\u{E718}",
    );
    if ctx.settings_hovered {
        canvas.rounded_bordered_alpha(
            hdr_btns.settings,
            ctx.dip(6),
            p.row_selected,
            230,
            p.row_selected_border,
            220,
        );
    }
    canvas.text_centered(
        ctx.fonts.icon,
        if ctx.settings_hovered { p.fg } else { p.muted },
        hdr_btns.settings,
        "\u{E713}",
    );
    if ctx.close_btn_hovered {
        canvas.rounded_bordered_alpha(
            hdr_btns.close,
            ctx.dip(6),
            p.row_selected,
            230,
            p.row_selected_border,
            220,
        );
    }
    canvas.text_centered(
        ctx.fonts.icon,
        if ctx.close_btn_hovered { p.fg } else { p.muted },
        hdr_btns.close,
        "\u{E8BB}",
    );
    canvas.fill_rect_alpha(
        RECT {
            left: 0,
            top: search_h,
            right: width,
            bottom: search_h + 1,
        },
        p.hairline,
        240,
    );

    // 2. Clean horizontal tab strip ("[★] History ▾  Sessions  Templates", right "Save" / "+ New")
    let sec_top = ctx.dip(SECTION_TOP_DIP);
    let active_cat = ctx.current_effective_category();
    let is_id = ctx.state.is_id();
    if let Some(sess) = ctx.state.active_session.as_ref() {
        let ren_rc = crate::popup_layout::session_rename_rect(width, m, sec_top, |v| ctx.dip(v));
        let show_count = width >= ctx.dip(320);
        let count_txt = if show_count {
            match ctx.state.items.len() {
                0 => String::new(),
                1 => "1 clip".to_owned(),
                n => format!("{n} clips"),
            }
        } else {
            String::new()
        };
        let count_w = if count_txt.is_empty() { 0 } else { ctx.dip(52) };
        let back_label = format!("← {}", sess.name);
        let back_right = (ren_rc.left - count_w - ctx.dip(8)).max(m + ctx.dip(24));
        canvas.text(
            ctx.fonts.label,
            p.accent,
            RECT {
                left: m,
                top: sec_top,
                right: back_right,
                bottom: sec_top + ctx.dip(22),
            },
            &back_label,
        );
        if !count_txt.is_empty() {
            canvas.text_right(
                ctx.fonts.micro,
                p.muted,
                RECT {
                    left: (ren_rc.left - count_w - ctx.dip(6)).max(back_right),
                    top: sec_top,
                    right: ren_rc.left - ctx.dip(6),
                    bottom: sec_top + ctx.dip(22),
                },
                &count_txt,
            );
        }
        canvas.rounded_bordered_alpha(
            ren_rc,
            ctx.dip(6),
            p.card_bg,
            if glass { 196 } else { 242 },
            p.card_border,
            if glass { 205 } else { 240 },
        );
        let ren_lbl = if width < ctx.dip(300) {
            "\u{E8AC}"
        } else {
            "\u{E8AC} Rename"
        };
        canvas.text_centered(ctx.fonts.micro, p.secondary, ren_rc, ren_lbl);
    } else {
        let tab = ctx.state.active_tab;
        let tabs = TabBarRects::compute(width, m, sec_top, active_cat, |v| ctx.dip(v));
        let active_pill = match tab {
            ActiveTab::Pinned => tabs.pinned,
            ActiveTab::History => tabs.history,
            ActiveTab::Sessions => tabs.sessions,
            ActiveTab::Templates => tabs.templates,
        };
        let is_filtered_history = tab == ActiveTab::History && active_cat.is_some();
        canvas.rounded_bordered_alpha(
            active_pill,
            ctx.dip(6),
            if is_filtered_history {
                p.accent
            } else {
                p.row_selected
            },
            if is_filtered_history {
                34
            } else if glass {
                196
            } else {
                242
            },
            if is_filtered_history {
                p.accent
            } else {
                p.row_selected_border
            },
            if is_filtered_history {
                125
            } else if glass {
                210
            } else {
                245
            },
        );
        canvas.text_centered(
            ctx.fonts.icon,
            if tab == ActiveTab::Pinned {
                p.accent
            } else {
                p.muted
            },
            tabs.pinned,
            if tab == ActiveTab::Pinned {
                "\u{E735}"
            } else {
                "\u{E734}"
            },
        );
        if let Some(cat) = active_cat {
            let clear_r = tabs.history_clear.unwrap_or(tabs.history);
            let label_r = RECT {
                left: tabs.history.left + ctx.dip(6),
                top: tabs.history.top,
                right: clear_r.left,
                bottom: tabs.history.bottom,
            };
            let hist_lbl = if width < ctx.dip(360) {
                cat.label(is_id).to_owned()
            } else {
                format!(
                    "{} · {}",
                    if is_id { "Riwayat" } else { "History" },
                    cat.label(is_id)
                )
            };
            canvas.text(
                ctx.fonts.label,
                if tab == ActiveTab::History {
                    p.fg
                } else {
                    p.muted
                },
                label_r,
                &hist_lbl,
            );
            canvas.text_centered(ctx.fonts.icon_small, p.muted, clear_r, "\u{E711}");
        } else {
            let chevron_glyph = if ctx.state.category_bar_open && tab == ActiveTab::History {
                "\u{E70E}" // ChevronUp (Segoe Fluent Icons)
            } else {
                "\u{E70D}" // ChevronDown (Segoe Fluent Icons)
            };
            let base_lbl = if width < ctx.dip(295) {
                if is_id { "Riw" } else { "Hist" }
            } else if is_id {
                "Riwayat"
            } else {
                "History"
            };
            let hist_col = if tab == ActiveTab::History {
                p.fg
            } else {
                p.muted
            };
            let chev_w = ctx.dip(18);
            let label_r = RECT {
                left: tabs.history.left + ctx.dip(8),
                top: tabs.history.top,
                right: tabs.history.right - chev_w,
                bottom: tabs.history.bottom,
            };
            let chev_r = RECT {
                left: tabs.history.right - chev_w - ctx.dip(2),
                top: tabs.history.top,
                right: tabs.history.right - ctx.dip(4),
                bottom: tabs.history.bottom,
            };
            canvas.text(ctx.fonts.label, hist_col, label_r, base_lbl);
            canvas.text_centered(ctx.fonts.icon_small, p.muted, chev_r, chevron_glyph);
        }
        canvas.text_centered(
            ctx.fonts.label,
            if tab == ActiveTab::Sessions {
                p.fg
            } else {
                p.muted
            },
            tabs.sessions,
            if width < ctx.dip(295) {
                if is_id { "Sesi" } else { "Sess" }
            } else if is_id {
                "Sesi"
            } else {
                "Sessions"
            },
        );
        canvas.text_centered(
            ctx.fonts.label,
            if tab == ActiveTab::Templates {
                p.fg
            } else {
                p.muted
            },
            tabs.templates,
            if width < ctx.dip(295) {
                "Tmpl"
            } else if is_id {
                "Templat"
            } else {
                "Templates"
            },
        );
    }

    if ctx.state.active_tab == ActiveTab::Templates {
        let new_rect = TabBarRects::compute(width, m, sec_top, active_cat, |v| ctx.dip(v)).save;
        canvas.rounded_bordered_alpha(
            new_rect,
            ctx.dip(6),
            p.card_bg,
            if glass { 196 } else { 242 },
            p.card_border,
            if glass { 205 } else { 240 },
        );
        canvas.text_centered(
            ctx.fonts.small,
            p.fg,
            new_rect,
            if is_id { "+ Baru" } else { "+ New" },
        );
    } else if ctx.state.active_tab == ActiveTab::History && !ctx.state.items.is_empty() {
        let save_rect = TabBarRects::compute(width, m, sec_top, active_cat, |v| ctx.dip(v)).save;
        canvas.rounded_bordered_alpha(
            save_rect,
            ctx.dip(6),
            p.card_bg,
            if glass { 196 } else { 242 },
            p.card_border,
            if glass { 205 } else { 240 },
        );
        canvas.text_centered(
            ctx.fonts.small,
            p.secondary,
            save_rect,
            if is_id { "Simpan" } else { "Save" },
        );
    } else {
        let count_label =
            if ctx.state.active_tab == ActiveTab::Sessions && ctx.state.active_session.is_none() {
                match ctx.state.sessions.len() {
                    0 => String::new(),
                    1 => "1 session".to_owned(),
                    n => format!("{n} sessions"),
                }
            } else {
                match ctx.state.items.len() {
                    0 => String::new(),
                    1 => "1 item".to_owned(),
                    n => format!("{n} items"),
                }
            };
        if !count_label.is_empty() {
            canvas.text_right(
                ctx.fonts.small,
                p.muted,
                RECT {
                    left: width / 2,
                    top: sec_top,
                    right: width - m,
                    bottom: sec_top + ctx.dip(18),
                },
                &count_label,
            );
        }
    }

    // 2b. Collapsible 1-line horizontal Category Filter Strip (`All N · Text N · Images N ... [×]`)
    if ctx.is_category_bar_visible() {
        let bar_top = ctx.dip(LIST_TOP_DIP) - ctx.dip(2);
        let cat = CategoryBarLayout::compute(
            CategoryBarParams {
                width,
                margin: m,
                top: bar_top,
                counts: ctx.state.category_counts,
                active_filter: active_cat,
                is_id,
                scroll_x: ctx.category_scroll_px,
            },
            |v| ctx.dip(v),
        );
        canvas.fill_rect_alpha(
            RECT {
                left: m,
                top: bar_top,
                right: width - m,
                bottom: bar_top + 1,
            },
            p.hairline,
            160,
        );
        canvas.set_clip_x(cat.chips_clip.left, cat.chips_clip.right);
        for chip in &cat.chips {
            if chip.rect.right <= cat.chips_clip.left || chip.rect.left >= cat.chips_clip.right {
                continue;
            }
            let is_active = active_cat == chip.filter;
            let count = ctx.state.category_counts.get(chip.filter);
            canvas.rounded_bordered_alpha(
                chip.rect,
                ctx.dip(10),
                if is_active { p.accent } else { p.card_bg },
                if is_active {
                    42
                } else if glass {
                    140
                } else {
                    215
                },
                if is_active { p.accent } else { p.card_border },
                if is_active {
                    145
                } else if glass {
                    155
                } else {
                    210
                },
            );
            let name = match chip.filter {
                None => {
                    if is_id {
                        "Semua"
                    } else {
                        "All"
                    }
                }
                Some(kf) => kf.label(is_id),
            };
            let pill_txt = format!("{name} {count}");
            canvas.text_centered(
                ctx.fonts.micro,
                if is_active {
                    p.fg
                } else if count == 0 {
                    p.muted
                } else {
                    p.secondary
                },
                chip.rect,
                &pill_txt,
            );
        }
        canvas.clear_clip_x();
        // Compact ‹ / › scroll pills appear only when chips actually overflow left or right.
        for (opt_rc, glyph) in [
            (cat.scroll_left_rect, "\u{E76B}"),
            (cat.scroll_right_rect, "\u{E76C}"),
        ] {
            if let Some(rc) = opt_rc {
                canvas.rounded_bordered_alpha(
                    rc,
                    ctx.dip(10),
                    p.card_bg,
                    if glass { 225 } else { 245 },
                    p.card_border,
                    if glass { 215 } else { 240 },
                );
                canvas.text_centered(ctx.fonts.icon_small, p.fg, rc, glyph);
            }
        }
        // Pinned [×] clear/close button on the right edge of the category strip
        canvas.rounded_bordered_alpha(
            cat.clear_rect,
            ctx.dip(10),
            p.card_bg,
            if glass { 165 } else { 225 },
            p.card_border,
            if glass { 170 } else { 220 },
        );
        canvas.text_centered(
            ctx.fonts.icon_small,
            if active_cat.is_some() { p.fg } else { p.muted },
            cat.clear_rect,
            "\u{E711}",
        );
    }

    // Crisp 1px hairline separator beneath the tab / category strip
    let list_top = ctx.effective_list_top_px();
    let tab_div_y = list_top - ctx.dip(4);
    canvas.fill_rect_alpha(
        RECT {
            left: 0,
            top: tab_div_y,
            right: width,
            bottom: tab_div_y + 1,
        },
        p.hairline,
        240,
    );

    // Optional P2-06 explicit per-field resolution strip when queue paste outcome is unclear.
    let inset = ctx.dip(ROW_INSET_DIP);
    if ctx.is_queue_res_bar_visible() {
        paint_queue_resolution_bar(&mut canvas, ctx, width, inset, list_top, p);
    } else {
        *ctx.queue_res_rects.borrow_mut() = [RECT::default(); 4];
    }

    // 3. Adaptive 1–3 line command-palette rows (or live `=` / `>` command / translation preview card)
    let footer_top = frame.footer_rc.top.min(frame.list_rc.bottom).max(list_top);

    if let Some(ref ac) = ctx.autocomplete
        && !ac.items.is_empty()
    {
        paint_autocomplete_popover(&mut canvas, ctx, ac, width, list_top, footer_top);
    } else if let Some(ref card) = ctx.translation_card {
        ctx.autocomplete_rects.borrow_mut().clear();
        let card_h = ctx.dip(118);
        let card_rc = RECT {
            left: inset,
            top: list_top + ctx.dip(4),
            right: width - inset,
            bottom: (list_top + ctx.dip(4) + card_h).min(footer_top - ctx.dip(4)),
        };
        canvas.rounded_bordered_alpha(card_rc, ctx.dip(8), p.accent, 28, p.accent, 145);
        let src_name = clipvaz_core::translation::find_language(&card.source_lang)
            .map(|l| l.display_name)
            .unwrap_or(&card.source_lang);
        let tgt_name = clipvaz_core::translation::find_language(&card.target_lang)
            .map(|l| l.display_name)
            .unwrap_or(&card.target_lang);
        let header = if card.running {
            let total = card.total_chunks.max(1);
            if total > 1 {
                let pct = (card.completed_chunks.saturating_mul(100) / total).min(99);
                format!("Translating · {src_name} → {tgt_name} ({pct}%)")
            } else {
                format!("Translating · {src_name} → {tgt_name}")
            }
        } else {
            format!("{src_name} → {tgt_name}")
        };
        let pill_w = ctx.dip(62);
        let pill_h = ctx.dip(20);
        let pill_rc = RECT {
            left: card_rc.right - ctx.dip(10) - pill_w,
            top: card_rc.top + ctx.dip(8),
            right: card_rc.right - ctx.dip(10),
            bottom: card_rc.top + ctx.dip(8) + pill_h,
        };
        if !card.running && !card.text.is_empty() {
            canvas.rounded_rect(pill_rc, ctx.dip(5), p.accent);
            canvas.text_centered(ctx.fonts.micro, contrast_ink(p.accent), pill_rc, "Paste ↵");
        }
        canvas.text(
            ctx.fonts.small,
            p.accent,
            RECT {
                left: card_rc.left + ctx.dip(12),
                top: card_rc.top + ctx.dip(8),
                right: pill_rc.left - ctx.dip(8),
                bottom: card_rc.top + ctx.dip(28),
            },
            &header,
        );
        let preview_body: String = if card.text.is_empty() {
            "Translating…".to_owned()
        } else {
            card.text.chars().take(360).collect()
        };
        canvas.text_wrapped(
            ctx.fonts.body,
            p.fg,
            RECT {
                left: card_rc.left + ctx.dip(12),
                top: card_rc.top + ctx.dip(30),
                right: card_rc.right - ctx.dip(12),
                bottom: card_rc.bottom - ctx.dip(22),
            },
            &preview_body,
        );
        let hint = if card.running {
            "Esc: Stop"
        } else {
            "Enter: Paste · Shift+Enter: Copy · Esc: Close"
        };
        canvas.text(
            ctx.fonts.micro,
            p.subtle,
            RECT {
                left: card_rc.left + ctx.dip(12),
                top: card_rc.bottom - ctx.dip(20),
                right: card_rc.right - ctx.dip(12),
                bottom: card_rc.bottom - ctx.dip(4),
            },
            hint,
        );
    } else if let Some(ref cmd) = ctx.command_result {
        let card_h = ctx.dip(58);
        let card_rc = RECT {
            left: inset,
            top: list_top + ctx.dip(4),
            right: width - inset,
            bottom: (list_top + ctx.dip(4) + card_h).min(footer_top - ctx.dip(4)),
        };
        canvas.rounded_bordered_alpha(card_rc, ctx.dip(8), p.accent, 34, p.accent, 145);
        let q_start = ctx.state.query.trim_start();
        let icon_glyph = if cmd.is_sensitive {
            "\u{E72E}"
        } else if !q_start.starts_with('/') && !q_start.starts_with('>') {
            "\u{E8EF}"
        } else {
            "\u{E945}"
        };
        canvas.text(
            ctx.fonts.icon,
            p.accent,
            RECT {
                left: card_rc.left + ctx.dip(12),
                top: card_rc.top,
                right: card_rc.left + ctx.dip(32),
                bottom: card_rc.bottom,
            },
            icon_glyph,
        );
        let has_action = !cmd.output.is_empty()
            || cmd.action != clipvaz_core::mini_tools::CommandAction::PasteText;
        let right_limit = if has_action {
            let pill_w = ctx.dip(62);
            let pill_h = ctx.dip(22);
            let pill_rc = RECT {
                left: card_rc.right - ctx.dip(10) - pill_w,
                top: (card_rc.top + card_rc.bottom - pill_h) / 2,
                right: card_rc.right - ctx.dip(10),
                bottom: (card_rc.top + card_rc.bottom + pill_h) / 2,
            };
            canvas.rounded_rect(pill_rc, ctx.dip(6), p.accent);
            let pill_lbl = if cmd.is_sensitive {
                "Copy ↵"
            } else if cmd.action != clipvaz_core::mini_tools::CommandAction::PasteText {
                "Run ↵"
            } else {
                "Paste ↵"
            };
            canvas.text_centered(ctx.fonts.micro, contrast_ink(p.accent), pill_rc, pill_lbl);
            pill_rc.left - ctx.dip(8)
        } else {
            card_rc.right - ctx.dip(12)
        };
        let tx_left = card_rc.left + ctx.dip(36);
        let mid = card_rc.top + ctx.dip(30);
        canvas.text(
            ctx.fonts.search,
            p.fg,
            RECT {
                left: tx_left,
                top: card_rc.top + ctx.dip(8),
                right: right_limit,
                bottom: mid,
            },
            &cmd.title,
        );
        canvas.text(
            ctx.fonts.micro,
            p.secondary,
            RECT {
                left: tx_left,
                top: mid,
                right: right_limit,
                bottom: card_rc.bottom - ctx.dip(6),
            },
            &cmd.subtitle,
        );
    } else if ctx.state.active_tab == ActiveTab::Sessions && ctx.state.active_session.is_none() {
        if ctx.state.sessions.is_empty() {
            canvas.text_wrapped(
                ctx.fonts.body,
                p.muted,
                RECT {
                    left: m,
                    top: list_top + ctx.dip(12),
                    right: width - m,
                    bottom: footer_top,
                },
                "No saved sessions yet.\nGo to History and save a group of clips.",
            );
            let cta_rc = RECT {
                left: m,
                top: list_top + ctx.dip(60),
                right: m + ctx.dip(148),
                bottom: list_top + ctx.dip(88),
            };
            canvas.rounded_bordered_alpha(cta_rc, ctx.dip(6), p.accent, 34, p.accent, 155);
            canvas.text_centered(ctx.fonts.small, p.accent, cta_rc, "Save Current History");
        } else {
            let now_ms = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_millis() as i64;
            ctx.clamp_scroll();
            let total_h = ctx.total_list_height_px();
            let viewport_h = (footer_top - list_top).max(1);
            let has_overflow = total_h > viewport_h;
            let right_edge = if has_overflow {
                width - inset - ctx.dip(8)
            } else {
                width - inset
            };
            let row_h = ctx.dip(SESSION_ROW_HEIGHT_DIP);
            let gap = ctx.dip(ROW_GAP_DIP + 2);
            canvas.set_clip_y(list_top, footer_top);
            let mut cur_y = list_top - ctx.scroll_px.round() as i32;
            for sess in &ctx.state.sessions {
                let row_bottom = cur_y + row_h;
                if cur_y >= footer_top {
                    break;
                }
                if row_bottom <= list_top {
                    cur_y += row_h + gap;
                    continue;
                }
                let row_rect = RECT {
                    left: inset,
                    top: cur_y,
                    right: right_edge,
                    bottom: row_bottom,
                };
                cur_y += row_h + gap;
                let selected = ctx.state.selected_session_id == Some(sess.id);
                let hovered = ctx.state.hover_session_id == Some(sess.id);
                let is_active = hovered || (selected && ctx.state.hover_session_id.is_none());
                let is_fresh = ctx.highlight_session_id == Some(sess.id) && ctx.highlight_ticks > 0;
                if is_fresh {
                    let boost = (ctx.highlight_ticks as u32 * 4).min(72);
                    canvas.rounded_rect_alpha(row_rect, ctx.dip(8), 0x000000, 76);
                    canvas.rounded_bordered_alpha(
                        row_rect,
                        ctx.dip(8),
                        p.accent,
                        24 + boost / 2,
                        p.accent,
                        90 + boost,
                    );
                } else if is_active {
                    if glass {
                        canvas.rounded_rect_alpha(row_rect, ctx.dip(8), 0x000000, 72);
                        canvas.rounded_bordered_alpha(
                            row_rect,
                            ctx.dip(8),
                            p.accent,
                            22,
                            p.accent,
                            68,
                        );
                    } else {
                        canvas.rounded_bordered(
                            row_rect,
                            ctx.dip(8),
                            p.row_selected,
                            p.row_selected_border,
                        );
                    }
                    canvas.rounded_rect_alpha(
                        RECT {
                            left: row_rect.left + ctx.dip(2),
                            top: row_rect.top + ctx.dip(8),
                            right: row_rect.left + ctx.dip(4),
                            bottom: row_rect.bottom - ctx.dip(8),
                        },
                        ctx.dip(1),
                        p.accent,
                        220,
                    );
                } else if glass {
                    canvas.rounded_bordered_alpha(
                        row_rect,
                        ctx.dip(8),
                        p.glass_layer,
                        8,
                        p.glass_layer,
                        20,
                    );
                }

                // Line 1: Icon (animated emerald checkmark on fresh save) + Name + crisp Count & Time
                let top_h = ctx.dip(28);
                if is_fresh {
                    let check_alpha = (110 + (ctx.highlight_ticks as u32 * 8)).min(245);
                    let check_rect = RECT {
                        left: row_rect.left + ctx.dip(8),
                        top: row_rect.top + ctx.dip(6),
                        right: row_rect.left + ctx.dip(26),
                        bottom: row_rect.top + ctx.dip(24),
                    };
                    canvas.rounded_bordered_alpha(
                        check_rect,
                        ctx.dip(9),
                        0x10b981,
                        (check_alpha / 3).min(90),
                        0x10b981,
                        check_alpha,
                    );
                    canvas.text_centered(
                        ctx.fonts.icon,
                        Palette::success(ctx.dark),
                        check_rect,
                        "\u{E73E}",
                    );
                } else {
                    let is_top = ctx.is_session_top(sess.id);
                    let (glyph, color) = if is_top {
                        ("\u{E898}", p.accent)
                    } else if is_active {
                        ("\u{E898}", p.muted)
                    } else {
                        ("\u{E8F1}", p.accent)
                    };
                    canvas.text(
                        ctx.fonts.icon,
                        color,
                        RECT {
                            left: row_rect.left + ctx.dip(10),
                            top: row_rect.top + ctx.dip(2),
                            right: row_rect.left + ctx.dip(28),
                            bottom: row_rect.top + top_h,
                        },
                        glyph,
                    );
                }
                let age = PopupState::format_relative_age(sess.updated_ms, now_ms);
                let meta = format!("{} clips · {age}", sess.clip_count);
                let chevron_w = ctx.dip(16);
                let chevron_rect = RECT {
                    left: row_rect.right - chevron_w - ctx.dip(6),
                    top: row_rect.top,
                    right: row_rect.right - ctx.dip(6),
                    bottom: row_rect.bottom,
                };
                canvas.text_centered(
                    ctx.fonts.icon,
                    if is_active || is_fresh { p.fg } else { p.muted },
                    chevron_rect,
                    "\u{E76C}",
                );
                let right_limit = chevron_rect.left - ctx.dip(4);
                let meta_w = ctx.dip(126);
                if is_fresh {
                    let badge_alpha = (90 + (ctx.highlight_ticks as u32 * 8)).min(235);
                    let saved_pill = RECT {
                        left: right_limit - ctx.dip(56),
                        top: row_rect.top + ctx.dip(6),
                        right: right_limit,
                        bottom: row_rect.top + ctx.dip(24),
                    };
                    canvas.rounded_bordered_alpha(
                        saved_pill,
                        ctx.dip(5),
                        0x10b981,
                        (badge_alpha / 4).min(70),
                        0x10b981,
                        badge_alpha,
                    );
                    canvas.text_centered(
                        ctx.fonts.micro,
                        Palette::success(ctx.dark),
                        saved_pill,
                        "Saved",
                    );
                } else {
                    canvas.text_right(
                        ctx.fonts.small,
                        p.secondary,
                        RECT {
                            left: right_limit - meta_w,
                            top: row_rect.top + ctx.dip(2),
                            right: right_limit,
                            bottom: row_rect.top + top_h,
                        },
                        &meta,
                    );
                }
                canvas.text(
                    ctx.fonts.body,
                    p.fg,
                    RECT {
                        left: row_rect.left + ctx.dip(30),
                        top: row_rect.top + ctx.dip(2),
                        right: right_limit - meta_w - ctx.dip(8),
                        bottom: row_rect.top + top_h,
                    },
                    &sess.name,
                );

                // Line 2: Compact sample preview chips (up to 3) for instant overview
                let mut chip_x = row_rect.left + ctx.dip(30);
                let chip_y = row_rect.top + ctx.dip(30);
                let chip_h = ctx.dip(19);
                let chip_limit_x = right_limit;
                for sample in &sess.sample_previews {
                    let wsample: Vec<u16> = OsStr::new(sample).encode_wide().collect();
                    let cw = (canvas.measure_wide_width(ctx.fonts.micro, &wsample) + ctx.dip(12))
                        .min(ctx.dip(116));
                    if chip_x + cw > chip_limit_x {
                        break;
                    }
                    let crect = RECT {
                        left: chip_x,
                        top: chip_y,
                        right: chip_x + cw,
                        bottom: chip_y + chip_h,
                    };
                    if glass {
                        canvas.rounded_bordered_alpha(
                            crect,
                            ctx.dip(4),
                            p.glass_layer,
                            16,
                            p.glass_layer,
                            34,
                        );
                    } else {
                        canvas.rounded_bordered(crect, ctx.dip(4), p.bg, p.hairline);
                    }
                    canvas.text(
                        ctx.fonts.micro,
                        p.secondary,
                        RECT {
                            left: crect.left + ctx.dip(5),
                            top: crect.top,
                            right: crect.right - ctx.dip(5),
                            bottom: crect.bottom,
                        },
                        sample,
                    );
                    chip_x = crect.right + ctx.dip(5);
                }
            }
            canvas.clear_clip_y();
            if has_overflow {
                let track_top = list_top + ctx.dip(2);
                let track_h = (footer_top - track_top - ctx.dip(6)).max(24);
                let thumb_h = ((track_h as f32 * viewport_h as f32) / total_h as f32)
                    .max(ctx.dip(24) as f32)
                    .min(track_h as f32) as i32;
                let max_px = (total_h - viewport_h).max(1) as f32;
                let frac = (ctx.scroll_px / max_px).clamp(0.0, 1.0);
                let thumb_y = track_top + ((track_h - thumb_h) as f32 * frac).round() as i32;
                let thumb_rect = RECT {
                    left: width - ctx.dip(8),
                    top: thumb_y,
                    right: width - ctx.dip(5),
                    bottom: (thumb_y + thumb_h).min(footer_top - ctx.dip(4)),
                };
                if glass {
                    canvas.rounded_rect_alpha(thumb_rect, ctx.dip(2), p.glass_layer, 56);
                } else {
                    canvas.rounded_rect(thumb_rect, ctx.dip(2), p.scrollbar);
                }
            }
        }
    } else if ctx.state.active_tab == ActiveTab::Templates {
        if ctx.state.templates.is_empty() {
            canvas.text_wrapped(
                ctx.fonts.body,
                p.muted,
                RECT {
                    left: m,
                    top: list_top + ctx.dip(12),
                    right: width - m,
                    bottom: footer_top,
                },
                "No templates yet\nCreate one here, or right-click any text clip → Save as Template",
            );
            let cta_rc = RECT {
                left: m,
                top: list_top + ctx.dip(60),
                right: m + ctx.dip(128),
                bottom: list_top + ctx.dip(88),
            };
            canvas.rounded_bordered_alpha(cta_rc, ctx.dip(6), p.accent, 34, p.accent, 155);
            canvas.text_centered(ctx.fonts.small, p.accent, cta_rc, "+ New Template");
        } else {
            ctx.clamp_scroll();
            let total_h = ctx.total_list_height_px();
            let viewport_h = (footer_top - list_top).max(1);
            let has_overflow = total_h > viewport_h;
            let row_h = ctx.dip(SESSION_ROW_HEIGHT_DIP);
            let gap = ctx.dip(ROW_GAP_DIP + 2);
            let mut y = list_top - ctx.scroll_px.round() as i32;
            let active_tpl_id = ctx
                .state
                .hover_template_id
                .or(ctx.state.selected_template_id);
            canvas.set_clip_y(list_top, footer_top);
            for tpl in &ctx.state.templates {
                let row_rect = RECT {
                    left: inset,
                    top: y,
                    right: width - inset - if has_overflow { ctx.dip(6) } else { 0 },
                    bottom: y + row_h,
                };
                y += row_h + gap;
                if row_rect.bottom <= list_top || row_rect.top >= footer_top {
                    continue;
                }
                let is_active = active_tpl_id == Some(tpl.id);
                if glass {
                    if is_active {
                        canvas.rounded_bordered_alpha(
                            row_rect,
                            ctx.dip(8),
                            p.accent,
                            40,
                            p.accent,
                            115,
                        );
                    } else {
                        canvas.rounded_bordered_alpha(
                            row_rect,
                            ctx.dip(8),
                            p.glass_layer,
                            8,
                            p.glass_layer,
                            20,
                        );
                    }
                } else {
                    canvas.rounded_bordered(
                        row_rect,
                        ctx.dip(8),
                        if is_active { p.row_selected } else { p.bg },
                        if is_active {
                            p.row_selected_border
                        } else {
                            p.hairline
                        },
                    );
                }
                let top_h = ctx.dip(26);
                let mut badge_right = row_rect.right - ctx.dip(10);
                if !tpl.variables.is_empty() {
                    let var_label = if tpl.variables.len() == 1 {
                        format!("{{{{{}}}}}", tpl.variables[0])
                    } else {
                        format!("{} vars", tpl.variables.len())
                    };
                    let bw = ((var_label.chars().count() as i32 * 6) + 12).clamp(42, 92);
                    let brect = RECT {
                        left: badge_right - ctx.dip(bw),
                        top: row_rect.top + ctx.dip(5),
                        right: badge_right,
                        bottom: row_rect.top + ctx.dip(21),
                    };
                    canvas.rounded_bordered_alpha(brect, ctx.dip(4), p.accent, 32, p.accent, 95);
                    canvas.text_centered(ctx.fonts.micro, p.fg, brect, &var_label);
                    badge_right = brect.left - ctx.dip(6);
                }
                if !tpl.shortcut.is_empty() {
                    let sw = ((tpl.shortcut.chars().count() as i32 * 6) + 10).clamp(34, 80);
                    let srect = RECT {
                        left: badge_right - ctx.dip(sw),
                        top: row_rect.top + ctx.dip(5),
                        right: badge_right,
                        bottom: row_rect.top + ctx.dip(21),
                    };
                    canvas.rounded_bordered_alpha(
                        srect,
                        ctx.dip(4),
                        p.glass_layer,
                        18,
                        p.glass_layer,
                        38,
                    );
                    canvas.text_centered(ctx.fonts.micro, p.secondary, srect, &tpl.shortcut);
                    badge_right = srect.left - ctx.dip(6);
                }
                let is_top = ctx.is_template_top(tpl.id);
                let (tpl_glyph, tpl_color) = if is_top {
                    ("\u{E898}", p.accent)
                } else if is_active {
                    ("\u{E898}", p.muted)
                } else {
                    ("\u{E8A5}", p.muted)
                };
                canvas.text(
                    ctx.fonts.icon,
                    tpl_color,
                    RECT {
                        left: row_rect.left + ctx.dip(10),
                        top: row_rect.top + ctx.dip(4),
                        right: row_rect.left + ctx.dip(28),
                        bottom: row_rect.top + top_h,
                    },
                    tpl_glyph,
                );
                canvas.text(
                    ctx.fonts.label,
                    p.fg,
                    RECT {
                        left: row_rect.left + ctx.dip(30),
                        top: row_rect.top + ctx.dip(5),
                        right: badge_right.max(row_rect.left + ctx.dip(60)),
                        bottom: row_rect.top + top_h,
                    },
                    &tpl.title,
                );
                let body_preview: String = tpl
                    .body
                    .replace('\r', "")
                    .replace('\n', " · ")
                    .chars()
                    .take(80)
                    .collect();
                canvas.text(
                    ctx.fonts.small,
                    p.muted,
                    RECT {
                        left: row_rect.left + ctx.dip(30),
                        top: row_rect.top + top_h + ctx.dip(2),
                        right: row_rect.right - ctx.dip(10),
                        bottom: row_rect.bottom - ctx.dip(6),
                    },
                    &body_preview,
                );
            }
            canvas.clear_clip_y();
            if has_overflow {
                let track_top = list_top + ctx.dip(2);
                let track_h = (footer_top - track_top - ctx.dip(6)).max(24);
                let thumb_h = ((track_h as f32 * viewport_h as f32) / total_h as f32)
                    .max(ctx.dip(24) as f32)
                    .min(track_h as f32) as i32;
                let max_px = (total_h - viewport_h).max(1) as f32;
                let frac = (ctx.scroll_px / max_px).clamp(0.0, 1.0);
                let thumb_y = track_top + ((track_h - thumb_h) as f32 * frac).round() as i32;
                let thumb_rect = RECT {
                    left: width - ctx.dip(8),
                    top: thumb_y,
                    right: width - ctx.dip(5),
                    bottom: (thumb_y + thumb_h).min(footer_top - ctx.dip(4)),
                };
                if glass {
                    canvas.rounded_rect_alpha(thumb_rect, ctx.dip(2), p.glass_layer, 56);
                } else {
                    canvas.rounded_rect(thumb_rect, ctx.dip(2), p.scrollbar);
                }
            }
        }
    } else if ctx.state.items.is_empty() {
        canvas.text_wrapped(
            ctx.fonts.body,
            p.muted,
            RECT {
                left: m,
                top: list_top + ctx.dip(14),
                right: width - m,
                bottom: footer_top,
            },
            &ctx.state.status_message(),
        );
        if matches!(
            ctx.state.status,
            crate::popup_state::PopupStatus::Disconnected
        ) {
            let btn_rc = RECT {
                left: m,
                top: list_top + ctx.dip(62),
                right: m + ctx.dip(106),
                bottom: list_top + ctx.dip(90),
            };
            canvas.rounded_rect(btn_rc, ctx.dip(6), p.accent);
            canvas.text_centered(ctx.fonts.small, contrast_ink(p.accent), btn_rc, "Reconnect");
        } else if matches!(
            ctx.state.status,
            crate::popup_state::PopupStatus::EmptyHistory
        ) && ctx.state.capture == clipvaz_protocol::CaptureMode::Disabled
        {
            let btn_rc = RECT {
                left: m,
                top: list_top + ctx.dip(62),
                right: m + ctx.dip(132),
                bottom: list_top + ctx.dip(90),
            };
            canvas.rounded_rect(btn_rc, ctx.dip(6), p.accent);
            canvas.text_centered(
                ctx.fonts.small,
                contrast_ink(p.accent),
                btn_rc,
                "Turn On History",
            );
        }
    } else {
        let now_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as i64;
        ctx.recommended_chip_rects.borrow_mut().clear();
        ctx.row_chip_rects.borrow_mut().clear();
        let rows_top = list_top;

        ctx.clamp_scroll();
        let total_h = ctx.total_list_height_px();
        let viewport_h = (footer_top - rows_top).max(1);
        let has_overflow = total_h > viewport_h;
        let right_edge = if has_overflow {
            width - inset - ctx.dip(8)
        } else {
            width - inset
        };

        canvas.set_clip_y(rows_top, footer_top);
        let mut cur_y = rows_top - ctx.scroll_px.round() as i32;
        let mut vis_idx = 0usize;
        for item in &ctx.state.items {
            let (row_h_dip, _) = item_row_metrics(item);
            let row_h = ctx.dip(row_h_dip);
            let row_bottom = cur_y + row_h;
            if cur_y >= footer_top {
                break;
            }
            if row_bottom <= rows_top {
                cur_y += row_h + ctx.dip(ROW_GAP_DIP);
                continue;
            }
            let row_rect = RECT {
                left: inset,
                top: cur_y,
                right: right_edge,
                bottom: row_bottom,
            };
            cur_y += row_h + ctx.dip(ROW_GAP_DIP);
            let this_vis_idx = vis_idx;
            vis_idx += 1;

            let selected = ctx.state.selected_id == Some(item.id);
            let hovered = ctx.state.hover_id == Some(item.id);
            let preview_engaged = ctx.preview_sel_chars > 0
                || ctx.preview_dirty
                || (!ctx.preview_edit_hwnd.is_null()
                    && unsafe { GetFocus() } == ctx.preview_edit_hwnd);

            let is_active =
                !preview_engaged && (hovered || (selected && ctx.state.hover_id.is_none()));
            let is_preview_anchor = preview_engaged && ctx.preview_clip_id == Some(item.id);
            let is_image_row = (item.kind == WireClipKind::Image || is_image_file_clip(item))
                && !ctx.state.privacy_blur
                && !item.is_sensitive;
            let allow_pin_ui = ctx.state.active_session.is_none();
            let age = PopupState::format_relative_age(item.latest_ms, now_ms);

            // Modern airy borderless list: active row gets a clean Fluent 2 translucent highlight;
            // inactive rows sit flush on Smoked/Frosted Acrylic separated by a crisp 1px bottom hairline.
            if is_active {
                let hi_rect = RECT {
                    left: row_rect.left,
                    top: row_rect.top + ctx.dip(2),
                    right: row_rect.right,
                    bottom: row_rect.bottom - ctx.dip(2),
                };
                canvas.rounded_rect_alpha(
                    hi_rect,
                    ctx.dip(7),
                    p.row_selected,
                    if glass { 196 } else { 245 },
                );
                canvas.rounded_bordered_alpha(hi_rect, ctx.dip(7), p.accent, 18, p.accent, 96);
            } else if is_preview_anchor {
                let hi_rect = RECT {
                    left: row_rect.left,
                    top: row_rect.top + ctx.dip(2),
                    right: row_rect.right,
                    bottom: row_rect.bottom - ctx.dip(2),
                };
                canvas.rounded_bordered_alpha(
                    hi_rect,
                    ctx.dip(7),
                    p.row_selected,
                    if glass { 175 } else { 220 },
                    p.row_selected_border,
                    195,
                );
            } else {
                canvas.fill_rect_alpha(
                    RECT {
                        left: m,
                        top: row_rect.bottom - 1,
                        right: width - m,
                        bottom: row_rect.bottom,
                    },
                    p.hairline,
                    if glass { 185 } else { 215 },
                );
            }

            if is_image_row {
                // Airy image row: 68 DIP full-bleed cover-cropped banner + 22 DIP caption row.
                let pad_x = ctx.dip(6);
                let cap_h = ctx.dip(22);
                let img_area = RECT {
                    left: row_rect.left + pad_x,
                    top: row_rect.top + ctx.dip(6),
                    right: row_rect.right - pad_x,
                    bottom: (row_rect.bottom - cap_h - ctx.dip(4)).max(row_rect.top + ctx.dip(28)),
                };
                canvas.rounded_bordered_alpha(
                    img_area,
                    ctx.dip(6),
                    p.card_well,
                    if glass { 215 } else { 245 },
                    p.card_border,
                    195,
                );
                if let Some(thumb) = ctx.row_thumbs.get(&item.id) {
                    canvas.blit_bgra_rounded(
                        RECT {
                            left: img_area.left + 1,
                            top: img_area.top + 1,
                            right: img_area.right - 1,
                            bottom: img_area.bottom - 1,
                        },
                        ctx.dip(5),
                        thumb.width,
                        thumb.height,
                        &thumb.bgra_premul,
                    );
                }
                let cap_top = img_area.bottom + ctx.dip(2);
                let cap_bot = row_rect.bottom - ctx.dip(4);
                // Favorite star (if favorited) or app icon on caption left
                let icon_left = row_rect.left + pad_x + ctx.dip(2);
                if item.pinned {
                    canvas.text(
                        ctx.fonts.icon,
                        p.accent,
                        RECT {
                            left: icon_left,
                            top: cap_top,
                            right: icon_left + ctx.dip(16),
                            bottom: cap_bot,
                        },
                        "\u{E735}",
                    );
                } else {
                    let drawn_icon = if ctx.icons_ready
                        && let Some(exe) = item.source_app.as_deref()
                        && let Some(bmp) = ctx.app_icons.get(exe)
                    {
                        let iy = cap_top + (cap_bot - cap_top - bmp.height) / 2;
                        canvas.blit_argb(icon_left, iy, bmp.width, bmp.height, &bmp.pixels);
                        true
                    } else {
                        false
                    };
                    if !drawn_icon {
                        canvas.text(
                            ctx.fonts.icon,
                            p.secondary,
                            RECT {
                                left: icon_left,
                                top: cap_top,
                                right: icon_left + ctx.dip(16),
                                bottom: cap_bot,
                            },
                            source_app_fallback_glyph(item),
                        );
                    }
                }
                let caption = format!("{} · {age}", item_display_text(item));
                let cap_right = if ctx.ctrl_held && this_vis_idx < 9 {
                    row_rect.right - ctx.dip(26)
                } else {
                    row_rect.right - pad_x
                };
                canvas.text(
                    ctx.fonts.small,
                    p.muted,
                    RECT {
                        left: icon_left + ctx.dip(18),
                        top: cap_top,
                        right: cap_right,
                        bottom: cap_bot,
                    },
                    &caption,
                );
                if ctx.ctrl_held && this_vis_idx < 9 {
                    canvas.text_right(
                        ctx.fonts.micro,
                        p.accent,
                        RECT {
                            left: row_rect.right - ctx.dip(24),
                            top: cap_top,
                            right: row_rect.right - pad_x,
                            bottom: cap_bot,
                        },
                        &(this_vis_idx + 1).to_string(),
                    );
                }
                continue;
            }

            // Left icon column: Favorite star button (hover/favorited), live color swatch, math/CSV glyph, or app icon.
            let icon_pad_x = ctx.dip(10);
            let smart = if !ctx.state.privacy_blur && !item.is_sensitive {
                detect_smart_kind(&item.preview)
            } else {
                None
            };
            let math_answer = if !ctx.state.privacy_blur
                && !item.is_sensitive
                && item.kind != WireClipKind::FileList
            {
                clipvaz_core::rich_preview::evaluate_math_preview(&item.preview)
            } else {
                None
            };
            let num_stats = if !ctx.state.privacy_blur
                && !item.is_sensitive
                && item.kind != WireClipKind::FileList
                && math_answer.is_none()
            {
                clipvaz_core::role_tools::compute_number_list_stats(&item.preview)
            } else {
                None
            };
            let tz_conv = if !ctx.state.privacy_blur
                && !item.is_sensitive
                && item.kind != WireClipKind::FileList
                && math_answer.is_none()
                && num_stats.is_none()
            {
                clipvaz_core::mini_tools::detect_timezone_conversion(
                    &item.preview,
                    ctx.local_tz_offset_mins,
                    &ctx.local_tz_label,
                )
            } else {
                None
            };
            let csv_dims = if !ctx.state.privacy_blur
                && !item.is_sensitive
                && item.kind != WireClipKind::FileList
            {
                clipvaz_core::rich_preview::csv_dimensions(&item.preview)
            } else {
                None
            };
            let is_csv_file = item.kind == WireClipKind::FileList
                && item
                    .preview
                    .split(" (+")
                    .next()
                    .unwrap_or("")
                    .to_ascii_lowercase()
                    .ends_with(".csv");
            let code_lang = if !ctx.state.privacy_blur
                && !item.is_sensitive
                && math_answer.is_none()
                && csv_dims.is_none()
                && !is_csv_file
                && !matches!(
                    smart,
                    Some(SmartKind::HexColor(_) | SmartKind::Url | SmartKind::Email)
                ) {
                if item.kind == WireClipKind::FileList {
                    clipvaz_core::code_highlight::lang_from_filename(&item.preview)
                } else {
                    clipvaz_core::code_highlight::detect_code_language(&item.preview, None)
                }
            } else {
                None
            };
            let color_rgb_val = (!ctx.state.privacy_blur && !item.is_sensitive)
                .then(|| clipvaz_core::role_tools::parse_any_color_rgb(&item.preview))
                .flatten();
            let url_raw = if !ctx.state.privacy_blur
                && !item.is_sensitive
                && smart == Some(SmartKind::Url)
                && item.kind != WireClipKind::FileList
            {
                let u = item.preview.trim();
                if !ctx.link_preview_cache.contains_key(u)
                    && clipvaz_core::link_preview::is_safe_public_preview_url(u)
                {
                    let mut pending = ctx.pending_link_urls.borrow_mut();
                    if pending.len() < 4 && !pending.iter().any(|x| x == u) {
                        pending.push(u.to_owned());
                    }
                }
                Some(u)
            } else {
                None
            };
            let link_loaded = url_raw.and_then(|u| match ctx.link_preview_cache.get(u) {
                Some(crate::popup::LinkPreviewState::Loaded(f)) => Some(f),
                _ => None,
            });
            let is_dark_theme = p.glass_layer == 0xffffff;
            if allow_pin_ui && (hovered || item.pinned) {
                let pin_rect = ctx.row_pin_button_rect(row_rect.top, row_rect.bottom);
                if hovered {
                    canvas.rounded_bordered_alpha(
                        pin_rect,
                        ctx.dip(5),
                        p.accent,
                        if item.pinned { 38 } else { 22 },
                        p.accent,
                        110,
                    );
                }
                canvas.text_centered(
                    ctx.fonts.icon,
                    if item.pinned { p.accent } else { p.fg },
                    pin_rect,
                    if item.pinned { "\u{E735}" } else { "\u{E734}" },
                );
            } else if let Some(rgb) = color_rgb_val {
                let sw = ctx.dip(20);
                let sy = (row_rect.top + row_rect.bottom - sw) / 2;
                let sx = row_rect.left + ctx.dip(7);
                canvas.rounded_bordered_alpha(
                    RECT {
                        left: sx,
                        top: sy,
                        right: sx + sw,
                        bottom: sy + sw,
                    },
                    ctx.dip(6),
                    rgb,
                    255,
                    p.glass_layer,
                    120,
                );
            } else if let Some(fetched) = link_loaded
                && let Some((iw, ih, bgra)) = fetched.image_bgra.as_ref()
                && *iw > 0
                && *ih > 0
            {
                let sw = ctx.dip(22);
                let sy = (row_rect.top + row_rect.bottom - sw) / 2;
                let sx = row_rect.left + ctx.dip(6);
                let trc = RECT {
                    left: sx,
                    top: sy,
                    right: sx + sw,
                    bottom: sy + sw,
                };
                canvas.rounded_bordered_alpha(
                    trc,
                    ctx.dip(5),
                    p.card_well,
                    240,
                    p.card_border,
                    190,
                );
                canvas.blit_bgra_rounded(trc, ctx.dip(4), *iw, *ih, bgra);
            } else if let Some((c1, c2)) = (!ctx.state.privacy_blur && !item.is_sensitive)
                .then(|| clipvaz_core::context_tools::parse_css_gradient_stops(&item.preview))
                .flatten()
            {
                // Live mini CSS gradient swatch on card left.
                let sw = ctx.dip(15);
                let sy = (row_rect.top + row_rect.bottom - sw) / 2;
                let sx = row_rect.left + icon_pad_x;
                let bands = 5i32;
                for bi in 0..bands {
                    let x0 = sx + (sw * bi) / bands;
                    let x1 = sx + (sw * (bi + 1)) / bands;
                    let col = lerp_rgb(c1, c2, bi as f32 / (bands - 1) as f32);
                    canvas.fill_rect_alpha(
                        RECT {
                            left: x0,
                            top: sy,
                            right: x1.max(x0 + 1),
                            bottom: sy + sw,
                        },
                        col,
                        255,
                    );
                }
                canvas.rounded_bordered_alpha(
                    RECT {
                        left: sx,
                        top: sy,
                        right: sx + sw,
                        bottom: sy + sw,
                    },
                    ctx.dip(4),
                    p.bg,
                    0,
                    p.glass_layer,
                    150,
                );
            } else if let Some(shadow_tint) = (!ctx.state.privacy_blur && !item.is_sensitive)
                .then(|| clipvaz_core::context_tools::detect_css_box_shadow(&item.preview))
                .flatten()
            {
                // Live mini CSS box-shadow elevated card preview.
                let sw = ctx.dip(13);
                let sy = (row_rect.top + row_rect.bottom - sw) / 2;
                let sx = row_rect.left + icon_pad_x;
                canvas.rounded_rect_alpha(
                    RECT {
                        left: sx + ctx.dip(3),
                        top: sy + ctx.dip(3),
                        right: sx + sw + ctx.dip(3),
                        bottom: sy + sw + ctx.dip(3),
                    },
                    ctx.dip(3),
                    shadow_tint,
                    165,
                );
                canvas.rounded_bordered(
                    RECT {
                        left: sx,
                        top: sy,
                        right: sx + sw,
                        bottom: sy + sw,
                    },
                    ctx.dip(3),
                    p.card_bg,
                    p.accent,
                );
            } else if math_answer.is_some() || num_stats.is_some() {
                canvas.text(
                    ctx.fonts.icon,
                    p.secondary,
                    RECT {
                        left: row_rect.left + icon_pad_x,
                        top: row_rect.top,
                        right: row_rect.left + ctx.dip(28),
                        bottom: row_rect.bottom,
                    },
                    "\u{E8EF}",
                );
            } else if tz_conv.is_some() {
                canvas.text(
                    ctx.fonts.icon,
                    p.accent,
                    RECT {
                        left: row_rect.left + icon_pad_x,
                        top: row_rect.top,
                        right: row_rect.left + ctx.dip(28),
                        bottom: row_rect.bottom,
                    },
                    "\u{E823}",
                );
            } else if csv_dims.is_some() || is_csv_file {
                canvas.text(
                    ctx.fonts.icon,
                    p.accent,
                    RECT {
                        left: row_rect.left + icon_pad_x,
                        top: row_rect.top,
                        right: row_rect.left + ctx.dip(28),
                        bottom: row_rect.bottom,
                    },
                    "\u{E80A}",
                );
            } else if let Some(lang) = code_lang {
                let bw = ctx.dip(22);
                let bh = ctx.dip(15);
                let bx = row_rect.left + ctx.dip(6);
                let by = (row_rect.top + row_rect.bottom - bh) / 2;
                let b_rc = RECT {
                    left: bx,
                    top: by,
                    right: bx + bw,
                    bottom: by + bh,
                };
                let lc = lang.badge_color();
                canvas.rounded_bordered_alpha(b_rc, ctx.dip(4), lc, 38, lc, 150);
                canvas.text_centered(ctx.fonts.micro, lc, b_rc, lang.short_tag());
            } else {
                let glyph = source_app_fallback_glyph(item);
                let drawn_real_icon = if ctx.icons_ready
                    && let Some(exe) = item.source_app.as_deref()
                    && let Some(bmp) = ctx.app_icons.get(exe)
                {
                    let ix = row_rect.left + icon_pad_x;
                    let iy = (row_rect.top + row_rect.bottom - bmp.height) / 2;
                    canvas.blit_argb(ix, iy, bmp.width, bmp.height, &bmp.pixels);
                    true
                } else {
                    false
                };
                if !drawn_real_icon {
                    canvas.text(
                        ctx.fonts.icon,
                        p.secondary,
                        RECT {
                            left: row_rect.left + icon_pad_x,
                            top: row_rect.top,
                            right: row_rect.left + ctx.dip(28),
                            bottom: row_rect.bottom,
                        },
                        glyph,
                    );
                }
            }

            // Shortcut number (1..9) appears ONLY while Ctrl is held; active row shows quiet "Paste ›" text hint & "•••".
            if ctx.ctrl_held && this_vis_idx < 9 {
                let num_rect = RECT {
                    left: row_rect.right - ctx.dip(20),
                    top: row_rect.top,
                    right: row_rect.right - ctx.dip(7),
                    bottom: row_rect.bottom,
                };
                canvas.text_right(
                    ctx.fonts.micro,
                    p.accent,
                    num_rect,
                    &(this_vis_idx + 1).to_string(),
                );
            }

            let text_right_edge = if let Some(q_pos) = ctx.state.queue.position_of(item.id) {
                let q_w = ctx.dip(26);
                let q_right = row_rect.right - ctx.dip(if ctx.ctrl_held { 22 } else { 8 });
                let q_rect = RECT {
                    left: q_right - q_w,
                    top: (row_rect.top + row_rect.bottom - ctx.dip(20)) / 2,
                    right: q_right,
                    bottom: (row_rect.top + row_rect.bottom + ctx.dip(20)) / 2,
                };
                canvas.rounded_bordered_alpha(q_rect, ctx.dip(5), p.accent, 52, p.accent, 140);
                canvas.text_centered(ctx.fonts.micro, p.fg, q_rect, &format!("#{q_pos}"));
                q_rect.left - ctx.dip(6)
            } else if is_active {
                let (paste_rect, more_rect) =
                    row_action_rects(row_rect, ctx.ctrl_held, |v| ctx.dip(v));
                let is_term_warn = ctx.target_is_terminal && item.preview.contains('\n');
                let (hint_col, hint_lbl) = if is_term_warn {
                    (if ctx.dark { 0xfbbf24u32 } else { 0xd97706u32 }, "1-Line")
                } else {
                    (p.accent, "Paste")
                };
                if paste_rect.right - paste_rect.left >= ctx.dip(40) {
                    let chev_w = ctx.dip(12);
                    let text_rc = RECT {
                        left: paste_rect.left,
                        top: paste_rect.top,
                        right: (paste_rect.right - chev_w).max(paste_rect.left),
                        bottom: paste_rect.bottom,
                    };
                    let chev_rc = RECT {
                        left: (paste_rect.right - chev_w).max(paste_rect.left),
                        top: paste_rect.top,
                        right: paste_rect.right,
                        bottom: paste_rect.bottom,
                    };
                    canvas.text_right(ctx.fonts.micro, hint_col, text_rc, hint_lbl);
                    canvas.text_centered(ctx.fonts.icon, hint_col, chev_rc, "\u{E76C}");
                } else {
                    canvas.text_centered(ctx.fonts.icon, hint_col, paste_rect, "\u{E76C}");
                }
                canvas.rounded_bordered_alpha(
                    more_rect,
                    ctx.dip(6),
                    p.keycap,
                    238,
                    p.keycap_border,
                    240,
                );
                canvas.text_centered(ctx.fonts.icon_small, p.secondary, more_rect, "\u{E712}");
                paste_rect.left - ctx.dip(8)
            } else {
                row_rect.right - ctx.dip(if ctx.ctrl_held { 24 } else { 10 })
            };

            // 2-line compact card hierarchy: always show original clipboard text on top.
            let content_left = row_rect.left + ctx.dip(32);
            let label = if ctx.state.privacy_blur {
                "••••••••••••".to_owned()
            } else if csv_dims.is_some() {
                clipvaz_core::rich_preview::format_csv_card_header(&item.preview).unwrap_or_else(
                    || {
                        item_display_text(item)
                            .lines()
                            .next()
                            .unwrap_or("")
                            .trim()
                            .to_owned()
                    },
                )
            } else {
                item_display_text(item)
                    .lines()
                    .next()
                    .unwrap_or("")
                    .trim()
                    .to_owned()
            };
            let kind_tag = if item.is_sensitive {
                "Sensitive"
            } else {
                match item.kind {
                    WireClipKind::FileList => {
                        clipvaz_core::file_list::classify_file_badge(&item.preview)
                    }
                    WireClipKind::Table => "Table",
                    WireClipKind::RichText => {
                        clipvaz_core::rich_preview::classify_text_badge(&item.preview, true, false)
                    }
                    WireClipKind::Text => {
                        clipvaz_core::rich_preview::classify_text_badge(&item.preview, false, false)
                    }
                    WireClipKind::Image => "Image",
                }
            };
            let jwt_sub = if !ctx.state.privacy_blur && !item.is_sensitive {
                clipvaz_core::context_tools::jwt_expiry_subtext(&item.preview, now_ms / 1_000)
            } else {
                None
            };
            let cron_sub = if !ctx.state.privacy_blur
                && !item.is_sensitive
                && jwt_sub.is_none()
                && item.kind != WireClipKind::FileList
            {
                clipvaz_core::rich_preview::explain_cron_expr(&item.preview)
            } else {
                None
            };
            let ar_sub = if !ctx.state.privacy_blur
                && !item.is_sensitive
                && jwt_sub.is_none()
                && cron_sub.is_none()
                && item.kind != WireClipKind::FileList
            {
                clipvaz_core::context_tools::detect_aspect_ratio(&item.preview).map(|a| a.subtext())
            } else {
                None
            };
            let ts_cross_sub = if !ctx.state.privacy_blur
                && !item.is_sensitive
                && jwt_sub.is_none()
                && cron_sub.is_none()
                && ar_sub.is_none()
                && item.kind != WireClipKind::FileList
            {
                clipvaz_core::context_tools::ulid_to_iso_utc(&item.preview)
                    .map(|iso| format!("ID Date · {iso}"))
                    .or_else(|| {
                        clipvaz_core::context_tools::iso_to_unix_secs(&item.preview)
                            .map(|u| format!("Timestamp: {u}"))
                    })
            } else {
                None
            };
            let dirty_sum = if !ctx.state.privacy_blur
                && !item.is_sensitive
                && num_stats.is_none()
                && item.kind != WireClipKind::FileList
            {
                clipvaz_core::finance_tools::quick_sum_dirty_text(&item.preview)
            } else {
                None
            };
            let fin_words_sub = if !ctx.state.privacy_blur
                && !item.is_sensitive
                && jwt_sub.is_none()
                && cron_sub.is_none()
                && ar_sub.is_none()
                && ts_cross_sub.is_none()
                && math_answer.is_none()
                && tz_conv.is_none()
                && num_stats.is_none()
                && dirty_sum.is_none()
                && item.kind != WireClipKind::FileList
                && clipvaz_core::finance_tools::is_financial_number(&item.preview)
            {
                clipvaz_core::finance_tools::format_terbilang_for_region(
                    &item.preview,
                    ctx.finance_region,
                )
                .ok()
            } else {
                None
            };
            let unit_sub = if !ctx.state.privacy_blur
                && !item.is_sensitive
                && jwt_sub.is_none()
                && cron_sub.is_none()
                && ar_sub.is_none()
                && ts_cross_sub.is_none()
                && math_answer.is_none()
                && tz_conv.is_none()
                && num_stats.is_none()
                && dirty_sum.is_none()
                && fin_words_sub.is_none()
                && item.kind != WireClipKind::FileList
                && color_rgb_val.is_none()
                && smart != Some(SmartKind::Url)
            {
                let trimmed_p = item.preview.trim();
                let is_plain_int =
                    !trimmed_p.is_empty() && trimmed_p.bytes().all(|b| b.is_ascii_digit());
                if is_plain_int {
                    None
                } else {
                    clipvaz_core::unit_engine::resolve_standalone_conversion(
                        trimmed_p,
                        ctx.unit_ctx,
                    )
                    .map(|b| b.inline_subtext)
                }
            } else {
                None
            };
            let (subline, subline_color) = if !item.is_sensitive
                && let Some(ref note) = item.note
                && !note.trim().is_empty()
            {
                let short: String = note.trim().chars().take(28).collect();
                let txt = if note.trim().chars().count() > 28 {
                    format!("Label: {short}… · {age}")
                } else {
                    format!("Label: {short} · {age}")
                };
                (txt, p.accent)
            } else if let Some(fetched) = link_loaded {
                let host = clipvaz_core::link_preview::extract_host(item.preview.trim());
                let desc = fetched.meta.description.trim();
                let txt = if !desc.is_empty() {
                    format!("{host} · {desc}")
                } else {
                    format!("{host} · {age}")
                };
                (txt, p.secondary)
            } else if let Some(&_algo) = ctx.hash_matches.get(&item.id) {
                (
                    format!("File Match · {age}"),
                    Palette::success(is_dark_theme),
                )
            } else if let Some(ref jwt_s) = jwt_sub {
                let col = if jwt_s.contains("Expired") {
                    Palette::warning(is_dark_theme)
                } else {
                    p.accent
                };
                (format!("{jwt_s} · {age}"), col)
            } else if let Some(ref cron_s) = cron_sub {
                (format!("Schedule: {cron_s} · {age}"), p.accent)
            } else if let Some(ref ar_s) = ar_sub {
                (format!("{ar_s} · {age}"), p.accent)
            } else if let Some(ref ts_s) = ts_cross_sub {
                (format!("{ts_s} · {age}"), p.accent)
            } else if let Some(ref ans) = math_answer {
                (format!("{ans} · {age}"), p.accent)
            } else if let Some(ref tz_str) = tz_conv {
                (format!("{tz_str} · {age}"), p.accent)
            } else if let Some(st) = num_stats {
                let sum_s = clipvaz_core::role_tools::format_stat_number(st.sum);
                let avg_s = clipvaz_core::role_tools::format_stat_number(st.avg);
                (
                    format!("Sum: {sum_s} · Avg: {avg_s} · {} nums · {age}", st.count),
                    p.accent,
                )
            } else if let Some(ref ds) = dirty_sum {
                let tot = if ds.has_rp {
                    format!(
                        "Rp {}",
                        clipvaz_core::finance_tools::format_grouped_number(ds.total, true)
                    )
                } else {
                    ctx.finance_region.format_money(ds.total)
                };
                (
                    format!("Total: {tot} ({} items) · {age}", ds.count),
                    p.accent,
                )
            } else if let Some(ref words) = fin_words_sub {
                (format!("{words} · {age}"), p.accent)
            } else if let Some(ref usub) = unit_sub {
                (format!("{usub} · {age}"), p.accent)
            } else if let Some((cols, rows)) = csv_dims {
                let text = if item.use_count > 1 {
                    format!("Table · {cols}×{rows} · ×{} · {age}", item.use_count)
                } else {
                    format!("Table · {cols}×{rows} · {age}")
                };
                (text, p.muted)
            } else if item.kind == WireClipKind::FileList || item.is_sensitive {
                if !item.is_sensitive
                    && let Some(ref title) = item.source_title
                {
                    (format!("{title} · {age}"), p.muted)
                } else {
                    (format!("{kind_tag} · {age}"), p.muted)
                }
            } else if let Some(ref title) = item.source_title {
                let text = if item.use_count > 1 {
                    format!("{title} · ×{} · {age}", item.use_count)
                } else {
                    format!("{title} · {age}")
                };
                (text, p.muted)
            } else {
                let chars = item.preview.chars().count();
                let text = if item.use_count > 1 {
                    format!("{kind_tag} · {chars} chars · ×{} · {age}", item.use_count)
                } else {
                    format!("{kind_tag} · {chars} chars · {age}")
                };
                (text, p.muted)
            };
            // Generous vertical padding: center the 30 DIP 2-line text stack inside the 48-52 DIP row.
            let text_block_h = ctx.dip(30);
            let primary_h = ctx.dip(16);
            let text_top = row_rect.top + ((row_rect.bottom - row_rect.top) - text_block_h) / 2;
            let mid_y = text_top + primary_h;
            let primary_rect = RECT {
                left: content_left,
                top: text_top,
                right: text_right_edge.max(content_left + ctx.dip(40)),
                bottom: mid_y,
            };
            if let Some(fetched) = link_loaded {
                let title_txt = if !fetched.meta.title.trim().is_empty() {
                    fetched.meta.title.trim()
                } else {
                    &label
                };
                canvas.text(
                    ctx.fonts.body,
                    if is_active { p.fg } else { p.secondary },
                    primary_rect,
                    title_txt,
                );
            } else if let Some(lang) = code_lang
                && item.kind != WireClipKind::FileList
            {
                let code_line = item
                    .preview
                    .lines()
                    .find(|l| !l.trim().is_empty())
                    .unwrap_or(&label)
                    .trim();
                let tokens = clipvaz_core::code_highlight::tokenize_code_line(code_line, lang);
                let spans: Vec<(&str, u32)> = tokens
                    .iter()
                    .map(|t| {
                        (
                            t.text,
                            clipvaz_core::code_highlight::token_color_hex(t.kind, is_dark_theme),
                        )
                    })
                    .collect();
                canvas.text_spans(ctx.fonts.mono, primary_rect, &spans);
            } else {
                let base_color = if is_active { p.fg } else { p.secondary };
                let hl_query = if !ctx.state.privacy_blur && !item.is_sensitive {
                    clipvaz_core::fuzzy_search::extract_highlight_query(&ctx.state.query)
                } else {
                    None
                };
                if let Some(hq) = hl_query
                    && let Some((_, indices)) =
                        clipvaz_core::fuzzy_search::score_fuzzy_match_with_indices(hq, &label)
                    && !indices.is_empty()
                {
                    let spans: Vec<(&str, u32)> =
                        clipvaz_core::fuzzy_search::split_highlight_spans(&label, &indices)
                            .into_iter()
                            .map(|(s, hl)| (s, if hl { p.accent } else { base_color }))
                            .collect();
                    canvas.text_spans(ctx.fonts.body, primary_rect, &spans);
                } else {
                    canvas.text(ctx.fonts.body, base_color, primary_rect, &label);
                }
            }
            let smart_chips = if !ctx.state.privacy_blur && !item.is_sensitive {
                ctx.smart_chips_for(item)
            } else {
                clipvaz_core::smart_chips::ClipSmartChips::default()
            };
            let subline_display = if !is_active && smart_chips.total_count() > 0 {
                if let Some(first_ctx) = smart_chips.contextual.first() {
                    format!("{subline} · {}", first_ctx.label)
                } else {
                    let n = smart_chips.grab.len();
                    if n == 1 {
                        format!("{subline} · 1 chip")
                    } else {
                        format!("{subline} · {n} chips")
                    }
                }
            } else {
                subline
            };
            let sub_right = text_right_edge.max(content_left + ctx.dip(40));
            canvas.text(
                ctx.fonts.micro,
                subline_color,
                RECT {
                    left: content_left,
                    top: mid_y,
                    right: sub_right,
                    bottom: text_top + text_block_h,
                },
                &subline_display,
            );
        }

        canvas.clear_clip_y();

        // Minimal 3 DIP Fluent scrollbar thumb synced smoothly to pixel scroll offset
        if has_overflow {
            let track_top = list_top + ctx.dip(2);
            let track_h = (footer_top - track_top - ctx.dip(6)).max(24);
            let thumb_h = ((track_h as f32 * viewport_h as f32) / total_h as f32)
                .max(ctx.dip(24) as f32)
                .min(track_h as f32) as i32;
            let max_px = (total_h - viewport_h).max(1) as f32;
            let frac = (ctx.scroll_px / max_px).clamp(0.0, 1.0);
            let thumb_y = track_top + ((track_h - thumb_h) as f32 * frac).round() as i32;
            let thumb_rect = RECT {
                left: width - ctx.dip(8),
                top: thumb_y,
                right: width - ctx.dip(5),
                bottom: (thumb_y + thumb_h).min(footer_top - ctx.dip(4)),
            };
            if glass {
                canvas.rounded_rect_alpha(thumb_rect, ctx.dip(2), p.glass_layer, 56);
            } else {
                canvas.rounded_rect(thumb_rect, ctx.dip(2), p.scrollbar);
            }
        }
    }

    if !has_ac_items {
        ctx.autocomplete_rects.borrow_mut().clear();
    }

    // 4. Fluent 2 translucent footer bar (status dot + brand left, crisp keycap shortcuts right)
    canvas.fill_rect_alpha(
        RECT {
            left: 0,
            top: footer_top + 1,
            right: width,
            bottom: height,
        },
        p.footer_bg,
        if glass { 188 } else { 244 },
    );
    canvas.fill_rect_alpha(
        RECT {
            left: 0,
            top: footer_top,
            right: width,
            bottom: footer_top + 1,
        },
        p.hairline,
        if glass { 195 } else { 240 },
    );
    let paused_status = ctx.state.paused_until_ms.map(|until| {
        let now_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as i64;
        let mins = ((until.saturating_sub(now_ms)).max(0) / 60_000) + 1;
        format!("Paused ({mins}m)")
    });
    let (footer_left, footer_left_color) = if let Some(msg) = ctx.state.notice.as_deref() {
        (msg.to_owned(), p.accent)
    } else if !ctx.state.queue.is_empty() {
        (
            format!("Queue {}/{MAX_QUEUE_LEN} · Ctrl+↵", ctx.state.queue.len()),
            p.accent,
        )
    } else if ctx.state.mini_mode {
        ("Mini · Always on Top".to_owned(), p.accent)
    } else if let Some(pmsg) = paused_status {
        (pmsg, p.accent)
    } else if ctx.state.privacy_blur {
        ("Privacy blur".to_owned(), p.accent)
    } else {
        ("Clipvaz".to_owned(), p.subtle)
    };
    // Thin 2px Fluent accent progress bar along the top edge of the footer during active translation or download.
    let active_progress: Option<f32> = if let Some(ref card) = ctx.translation_card
        && card.running
    {
        Some((card.completed_chunks as f32 / card.total_chunks.max(1) as f32).clamp(0.06, 0.98))
    } else if let Some(ref inst) = ctx.addon_install {
        let ratio = if inst.total_bytes > 0 {
            inst.downloaded_bytes as f32 / inst.total_bytes as f32
        } else {
            0.15
        };
        Some(ratio.clamp(0.06, 0.98))
    } else {
        None
    };
    if let Some(frac) = active_progress {
        let bar_w = ((width as f32) * frac).round() as i32;
        canvas.fill_rect_alpha(
            RECT {
                left: 0,
                top: footer_top,
                right: bar_w.max(ctx.dip(12)),
                bottom: footer_top + ctx.dip(2),
            },
            p.accent,
            255,
        );
    }

    // Subtle status dot left + brand/mode label, clean keycap shortcuts right.
    // Invisible by default: when 1 workspace & Clean Mode off, render unchanged `● Clipvaz` (0px overhead).
    let show_ws_ui = clipvaz_core::workspace::should_show_workspace_ui(
        ctx.workspaces.len(),
        ctx.presentation.active,
    );
    let active_ws = ctx
        .workspaces
        .iter()
        .find(|w| w.id == ctx.active_workspace_id);
    let active_ws_accent = active_ws
        .map(|w| {
            clipvaz_core::workspace::WorkspaceAccent::from_str_lossy(&w.accent_color).rgb_hex()
        })
        .unwrap_or(p.accent);
    let dot_color = if ctx.presentation.active {
        0x10B981
    } else if show_ws_ui {
        active_ws_accent
    } else {
        p.accent
    };
    let (pill_label, pill_fg, pill_has_chevron) = if ctx.state.notice.is_some()
        || !ctx.state.queue.is_empty()
        || ctx.state.mini_mode
        || ctx.state.privacy_blur
        || !show_ws_ui
    {
        (footer_left, footer_left_color, false)
    } else if ctx.presentation.active {
        ("Clean Mode".to_owned(), 0x10B981, true)
    } else {
        let name = active_ws.map(|w| w.name.as_str()).unwrap_or("Personal");
        (name.to_owned(), active_ws_accent, true)
    };
    let hints_right = width - m;
    let hints_left = if ctx.state.status == PopupStatus::Ready {
        let hint_items: &[(&str, &str, i32)] = if width < ctx.dip(315) {
            &[("Paste", "↵", 18), ("", "Esc", 26)]
        } else {
            &[("Paste", "↵", 18), ("Fav", "P", 18), ("", "Esc", 26)]
        };
        draw_footer_hint(
            &mut canvas,
            ctx,
            footer_top,
            height,
            hints_right,
            hint_items,
        )
    } else {
        let hint_txt = ctx.state.footer_hint();
        let hint_w = canvas
            .measure_text_width(ctx.fonts.micro, &hint_txt)
            .min((hints_right - m).max(0));
        canvas.text_right(
            ctx.fonts.micro,
            p.subtle,
            RECT {
                left: (hints_right - hint_w).max(m),
                top: footer_top,
                right: hints_right,
                bottom: height,
            },
            &hint_txt,
        );
        hints_right - hint_w
    };
    let dot_sz = ctx.dip(6);
    let dot_y = footer_top + (height - footer_top - dot_sz) / 2;
    canvas.rounded_rect_alpha(
        RECT {
            left: m,
            top: dot_y,
            right: m + dot_sz,
            bottom: dot_y + dot_sz,
        },
        ctx.dip(3),
        dot_color,
        220,
    );
    let text_left = m + dot_sz + ctx.dip(6);
    let max_left_edge = (hints_left - ctx.dip(8)).max(text_left);
    let text_max_right = if pill_has_chevron {
        ctx.dip(164)
            .min((max_left_edge - ctx.dip(15)).max(text_left))
    } else {
        ctx.dip(180).min(max_left_edge)
    };
    let pill_rc = RECT {
        left: m,
        top: footer_top,
        right: if pill_has_chevron {
            (text_max_right + ctx.dip(15)).min(max_left_edge)
        } else {
            text_max_right
        },
        bottom: height,
    };
    if text_max_right > text_left {
        canvas.text(
            ctx.fonts.small,
            pill_fg,
            RECT {
                left: text_left,
                top: footer_top,
                right: text_max_right,
                bottom: height,
            },
            &pill_label,
        );
    }
    if pill_has_chevron && text_max_right > text_left {
        let lbl_w = canvas
            .measure_text_width(ctx.fonts.small, &pill_label)
            .min(text_max_right - text_left);
        let chev_left = text_left + lbl_w + ctx.dip(3);
        if chev_left + ctx.dip(12) <= max_left_edge {
            canvas.text_centered(
                ctx.fonts.icon_small,
                pill_fg,
                RECT {
                    left: chev_left,
                    top: footer_top,
                    right: chev_left + ctx.dip(12),
                    bottom: height,
                },
                "\u{E70D}",
            );
        }
    }
    ctx.ws_pill_rect.set(show_ws_ui.then_some(pill_rc));

    // Crisp 1px outer frame (top edge shifts to active workspace accent / Clean Mode emerald).
    let (border_hex, border_alpha) = (p.outer_border, 235);
    let top_hairline_hex = if ctx.presentation.active {
        0x10B981
    } else if ctx.workspaces.len() > 1
        && ctx.active_workspace_id != clipvaz_core::workspace::DEFAULT_WORKSPACE_ID
    {
        active_ws_accent
    } else {
        border_hex
    };
    canvas.fill_rect_alpha(
        RECT {
            left: 0,
            top: 0,
            right: width,
            bottom: 1,
        },
        top_hairline_hex,
        border_alpha,
    );
    canvas.fill_rect_alpha(
        RECT {
            left: 0,
            top: height - 1,
            right: width,
            bottom: height,
        },
        border_hex,
        border_alpha,
    );
    canvas.fill_rect_alpha(
        RECT {
            left: 0,
            top: 0,
            right: 1,
            bottom: height,
        },
        border_hex,
        border_alpha,
    );
    canvas.fill_rect_alpha(
        RECT {
            left: width - 1,
            top: 0,
            right: width,
            bottom: height,
        },
        border_hex,
        border_alpha,
    );

    if ctx.view_stack.has_overlay() {
        let hits = crate::subview_ui::paint_overlay_sheet(&mut canvas, ctx, width, height);
        *ctx.subview_hits.borrow_mut() = hits;
    } else {
        ctx.subview_hits.borrow_mut().clear();
    }

    canvas.blit(dst);
    *ctx.main_canvas.borrow_mut() = Some(canvas);
    unsafe { EndPaint(ctx.hwnd, &ps) };
}

#[derive(Clone, Copy)]
pub(crate) struct ChipPillStyle {
    pub(crate) border_col: u32,
    pub(crate) icon_col: u32,
    pub(crate) text_col: u32,
    pub(crate) radius: i32,
}

pub(crate) fn paint_smart_chip_pill(
    canvas: &mut Canvas,
    ctx: &WindowCtx,
    rc: RECT,
    icon: Option<&'static str>,
    label: &str,
    style: ChipPillStyle,
) {
    let p = ctx.palette;
    canvas.rounded_bordered_alpha(rc, style.radius, p.card_bg, 226, style.border_col, 130);
    if let Some(glyph) = icon {
        let icon_w = ctx.dip(13);
        let pad_l = ctx.dip(5);
        canvas.text_centered(
            ctx.fonts.icon,
            style.icon_col,
            RECT {
                left: rc.left + pad_l,
                top: rc.top,
                right: (rc.left + pad_l + icon_w).min(rc.right),
                bottom: rc.bottom,
            },
            glyph,
        );
        canvas.text(
            ctx.fonts.micro,
            style.text_col,
            RECT {
                left: (rc.left + pad_l + icon_w + ctx.dip(2)).min(rc.right),
                top: rc.top,
                right: (rc.right - ctx.dip(5)).max(rc.left + pad_l),
                bottom: rc.bottom,
            },
            label,
        );
    } else {
        canvas.text_centered(ctx.fonts.micro, style.text_col, rc, label);
    }
}

pub(crate) fn lerp_rgb(from: u32, to: u32, t: f32) -> u32 {
    let t = t.clamp(0.0, 1.0);
    let r0 = ((from >> 16) & 0xFF) as f32;
    let g0 = ((from >> 8) & 0xFF) as f32;
    let b0 = (from & 0xFF) as f32;
    let r1 = ((to >> 16) & 0xFF) as f32;
    let g1 = ((to >> 8) & 0xFF) as f32;
    let b1 = (to & 0xFF) as f32;
    let r = (r0 + (r1 - r0) * t).round().clamp(0.0, 255.0) as u32;
    let g = (g0 + (g1 - g0) * t).round().clamp(0.0, 255.0) as u32;
    let b = (b0 + (b1 - b0) * t).round().clamp(0.0, 255.0) as u32;
    (r << 16) | (g << 8) | b
}

fn paint_autocomplete_popover(
    canvas: &mut Canvas,
    ctx: &WindowCtx,
    ac: &clipvaz_core::search_guide::AutocompleteResult,
    width: i32,
    list_top: i32,
    footer_top: i32,
) {
    let p = ctx.palette;
    let m = ctx.dip(MARGIN_DIP);
    let pop_left = m;
    let pop_right = width - m;
    let pop_top = list_top;
    let row_h = ctx.dip(29);
    let hdr_h = ctx.dip(18);
    let pad = ctx.dip(2);

    // Count distinct categories so thin category headers appear ONLY when > 1 category is present.
    let mut cats = Vec::new();
    for item in &ac.items {
        if !cats.contains(&item.category) {
            cats.push(item.category);
        }
    }
    let show_headers = cats.len() > 1;
    let max_rows = ac.items.len().min(8);
    let pop_bot = footer_top - ctx.dip(4);
    let pop_rc = RECT {
        left: pop_left,
        top: pop_top,
        right: pop_right,
        bottom: pop_bot,
    };
    ctx.autocomplete_bounds.set(pop_rc);

    let mut hit_rects = Vec::with_capacity(max_rows);
    let mut y = pop_top + pad;
    let mut last_cat = None;
    for (idx, item) in ac.items.iter().take(max_rows).enumerate() {
        if show_headers && last_cat != Some(item.category) {
            if y + hdr_h <= pop_bot - pad {
                canvas.text(
                    ctx.fonts.micro,
                    p.subtle,
                    RECT {
                        left: pop_left + ctx.dip(6),
                        top: y,
                        right: pop_right - ctx.dip(6),
                        bottom: y + hdr_h,
                    },
                    item.category.label(),
                );
            }
            y += hdr_h;
            last_cat = Some(item.category);
        }
        if y + row_h > pop_bot {
            break;
        }
        let r = RECT {
            left: pop_left,
            top: y,
            right: pop_right,
            bottom: y + row_h,
        };
        hit_rects.push(r);
        if r.bottom > r.top + 4 {
            let selected = idx == ctx.autocomplete_idx;
            if selected {
                canvas.rounded_bordered_alpha(r, ctx.dip(5), p.accent, 34, p.accent, 110);
            }
            canvas.text(
                ctx.fonts.icon,
                if selected { p.accent } else { p.muted },
                RECT {
                    left: r.left + ctx.dip(7),
                    top: r.top,
                    right: r.left + ctx.dip(24),
                    bottom: r.bottom,
                },
                item.icon,
            );
            let trig_w = (canvas.measure_text_width(ctx.fonts.label, &item.trigger) + ctx.dip(8))
                .min(ctx.dip(130));
            let trig_left = r.left + ctx.dip(26);
            canvas.text(
                ctx.fonts.label,
                if selected || item.is_recent {
                    p.accent
                } else {
                    p.fg
                },
                RECT {
                    left: trig_left,
                    top: r.top,
                    right: trig_left + trig_w,
                    bottom: r.bottom,
                },
                &item.trigger,
            );
            let show_hint = item.is_recent || (r.right - r.left) >= ctx.dip(360);
            let right_hint = if !show_hint {
                ""
            } else if item.is_recent {
                "Recent"
            } else {
                item.hint.as_str()
            };
            let hint_w = if right_hint.is_empty() {
                0
            } else {
                (canvas.measure_text_width(ctx.fonts.micro, right_hint) + ctx.dip(10))
                    .min(ctx.dip(110))
            };
            if hint_w > 0 {
                canvas.text_right(
                    ctx.fonts.micro,
                    if item.is_recent { p.accent } else { p.subtle },
                    RECT {
                        left: r.right - hint_w - ctx.dip(6),
                        top: r.top,
                        right: r.right - ctx.dip(8),
                        bottom: r.bottom,
                    },
                    right_hint,
                );
            }
            let desc_left = trig_left + trig_w + ctx.dip(2);
            let desc_right = r.right - hint_w - ctx.dip(10);
            if desc_right > desc_left + ctx.dip(24) {
                canvas.text(
                    ctx.fonts.micro,
                    p.muted,
                    RECT {
                        left: desc_left,
                        top: r.top,
                        right: desc_right,
                        bottom: r.bottom,
                    },
                    &item.description,
                );
            }
        }
        y += row_h;
    }
    *ctx.autocomplete_rects.borrow_mut() = hit_rects;
}

pub(crate) fn preview_scratchpad_pill_rects(
    w: i32,
    footer_top: i32,
    h: i32,
    dip: impl Fn(i32) -> i32,
) -> (RECT, RECT) {
    let top = footer_top + dip(4);
    let bot = h - dip(4);
    let paste_w = dip(56);
    let clr_w = dip(42);
    let right = w - dip(10);
    let paste_rc = RECT {
        left: right - paste_w,
        top,
        right,
        bottom: bot,
    };
    let clr_rc = RECT {
        left: paste_rc.left - dip(4) - clr_w,
        top,
        right: paste_rc.left - dip(4),
        bottom: bot,
    };
    (clr_rc, paste_rc)
}

pub(crate) fn paint_code_fmt_pills(
    canvas: &mut Canvas,
    ctx: &WindowCtx,
    right_edge: i32,
    footer_top: i32,
    h: i32,
) -> i32 {
    let p = ctx.palette;
    let (b_rc, m_rc) = preview_code_fmt_pill_rects(right_edge, footer_top, h, |v| ctx.dip(v));
    canvas.rounded_bordered_alpha(b_rc, ctx.dip(4), p.keycap, 210, p.keycap_border, 200);
    canvas.text_centered(ctx.fonts.micro, p.secondary, b_rc, "Beautify");
    canvas.rounded_bordered_alpha(m_rc, ctx.dip(4), p.keycap, 210, p.keycap_border, 200);
    canvas.text_centered(ctx.fonts.micro, p.secondary, m_rc, "Minify");
    b_rc.left
}

pub(crate) fn preview_code_fmt_pill_rects(
    right_edge: i32,
    footer_top: i32,
    h: i32,
    dip: impl Fn(i32) -> i32,
) -> (RECT, RECT) {
    let top = footer_top + dip(4);
    let bot = h - dip(4);
    let min_w = dip(44);
    let bty_w = dip(50);
    let min_rc = RECT {
        left: right_edge - min_w,
        top,
        right: right_edge,
        bottom: bot,
    };
    let bty_rc = RECT {
        left: min_rc.left - dip(4) - bty_w,
        top,
        right: min_rc.left - dip(4),
        bottom: bot,
    };
    (bty_rc, min_rc)
}

pub(crate) fn preview_mode_pill_rects(
    w: i32,
    footer_top: i32,
    h: i32,
    dip: impl Fn(i32) -> i32,
) -> (RECT, RECT) {
    let top = footer_top + dip(4);
    let bot = h - dip(4);
    let ren_w = dip(38);
    let raw_w = dip(34);
    let right = w - dip(10);
    let ren_rc = RECT {
        left: right - ren_w,
        top,
        right,
        bottom: bot,
    };
    let raw_rc = RECT {
        left: ren_rc.left - dip(4) - raw_w,
        top,
        right: ren_rc.left - dip(4),
        bottom: bot,
    };
    (raw_rc, ren_rc)
}

pub(crate) fn paint_rich_doc(
    canvas: &mut Canvas,
    ctx: &WindowCtx,
    doc: &clipvaz_core::rich_preview::RichPreviewDoc,
    w: i32,
    content_top: i32,
    footer_top: i32,
) {
    if doc.kind == clipvaz_core::rich_preview::RichPreviewKind::Color {
        crate::preview_popover::paint_color_inspector(canvas, ctx, doc, w, footer_top);
        return;
    }
    if doc.kind == clipvaz_core::rich_preview::RichPreviewKind::Url {
        crate::preview_popover::paint_link_preview_card(canvas, ctx, w, content_top, footer_top);
        return;
    }
    use clipvaz_core::rich_preview::{LineTone, PreviewBlock};
    let p = ctx.palette;
    let m = ctx.dip(12);
    let top_pad = content_top + ctx.dip(10);
    let viewport_h = (footer_top - content_top - ctx.dip(4)).max(16);
    let scroll = ctx.preview_scroll_px.max(0);
    let mut y = top_pad - scroll;
    let mut content_y = top_pad;
    let mut code_line_no: usize = 0;
    let is_dark_theme = p.glass_layer == 0xffffff;
    let preview_code_lang = doc
        .kind
        .code_lang()
        .unwrap_or(clipvaz_core::code_highlight::CodeLang::JavaScript);
    let clip_bottom = footer_top - 1;
    canvas.set_clip_y(content_top, clip_bottom);

    for block in &doc.blocks {
        let block_h = match block {
            PreviewBlock::ColorSwatch { rgb, hex, .. } => {
                let sw_h = ctx.dip(44);
                let sw_rc = RECT {
                    left: m,
                    top: y,
                    right: w - m,
                    bottom: y + sw_h,
                };
                if sw_rc.bottom > 0 && sw_rc.top < clip_bottom {
                    canvas.rounded_bordered_alpha(sw_rc, ctx.dip(7), *rgb, 255, p.card_border, 220);
                    canvas.text_centered(ctx.fonts.search, contrast_ink(*rgb), sw_rc, hex);
                }
                sw_h + ctx.dip(8)
            }
            PreviewBlock::ShadeStrip { shades } => {
                let strip_h = ctx.dip(24);
                let gap = ctx.dip(4);
                let total_w = (w - m * 2).max(60);
                let cell_w = (total_w - gap * 4) / 5;
                let labels = ["100", "300", "500", "700", "900"];
                if y + strip_h > 0 && y < clip_bottom {
                    for (idx, (&rgb, &lbl)) in shades.iter().zip(labels.iter()).enumerate() {
                        let left = m + (cell_w + gap) * idx as i32;
                        let cell_rc = RECT {
                            left,
                            top: y,
                            right: left + cell_w,
                            bottom: y + strip_h,
                        };
                        canvas.rounded_bordered_alpha(
                            cell_rc,
                            ctx.dip(4),
                            rgb,
                            255,
                            p.card_border,
                            180,
                        );
                        canvas.text_centered(ctx.fonts.micro, contrast_ink(rgb), cell_rc, lbl);
                    }
                }
                strip_h + ctx.dip(8)
            }
            PreviewBlock::Heading { level, text } => {
                let chars_per_line = ((w - m * 2) / ctx.dip(8).max(1)).max(24) as usize;
                let lines = crate::popup_layout::count_wrapped_lines(text, chars_per_line) as i32;
                let line_h = ctx.dip(if *level <= 1 { 21 } else { 18 });
                let row_h = lines * line_h;
                if y + row_h > 0 && y < clip_bottom {
                    let font = if *level <= 1 {
                        ctx.fonts.search
                    } else {
                        ctx.fonts.label
                    };
                    canvas.text_wrapped(
                        font,
                        if *level <= 1 { p.fg } else { p.accent },
                        RECT {
                            left: m,
                            top: y,
                            right: w - m,
                            bottom: y + row_h,
                        },
                        text,
                    );
                    if *level <= 1 {
                        canvas.fill_rect_alpha(
                            RECT {
                                left: m,
                                top: y + row_h + 1,
                                right: w - m,
                                bottom: y + row_h + 2,
                            },
                            p.hairline,
                            220,
                        );
                    }
                }
                row_h + ctx.dip(6)
            }
            PreviewBlock::Paragraph { text } => {
                let chars_per_line = ((w - m * 2) / ctx.dip(7).max(1)).max(28) as usize;
                let lines = crate::popup_layout::count_wrapped_lines(text, chars_per_line) as i32;
                let row_h = lines * ctx.dip(17);
                if y + row_h > 0 && y < clip_bottom {
                    canvas.text_wrapped(
                        ctx.fonts.body,
                        p.secondary,
                        RECT {
                            left: m,
                            top: y,
                            right: w - m,
                            bottom: y + row_h,
                        },
                        text,
                    );
                }
                row_h + ctx.dip(4)
            }
            PreviewBlock::Bullet { text } => {
                let chars_per_line =
                    ((w - m * 2 - ctx.dip(14)) / ctx.dip(7).max(1)).max(26) as usize;
                let lines = crate::popup_layout::count_wrapped_lines(text, chars_per_line) as i32;
                let row_h = lines * ctx.dip(17);
                if y + row_h > 0 && y < clip_bottom {
                    canvas.text(
                        ctx.fonts.body,
                        p.accent,
                        RECT {
                            left: m + ctx.dip(2),
                            top: y,
                            right: m + ctx.dip(14),
                            bottom: y + ctx.dip(18),
                        },
                        "•",
                    );
                    canvas.text_wrapped(
                        ctx.fonts.body,
                        p.secondary,
                        RECT {
                            left: m + ctx.dip(14),
                            top: y,
                            right: w - m,
                            bottom: y + row_h,
                        },
                        text,
                    );
                }
                row_h + ctx.dip(3)
            }
            PreviewBlock::Quote { text } => {
                let chars_per_line =
                    ((w - m * 2 - ctx.dip(10)) / ctx.dip(7).max(1)).max(26) as usize;
                let lines = crate::popup_layout::count_wrapped_lines(text, chars_per_line) as i32;
                let row_h = lines * ctx.dip(17) + ctx.dip(2);
                if y + row_h > 0 && y < clip_bottom {
                    canvas.fill_rect_alpha(
                        RECT {
                            left: m,
                            top: y + ctx.dip(2),
                            right: m + ctx.dip(2).max(2),
                            bottom: y + row_h - ctx.dip(2),
                        },
                        p.accent,
                        220,
                    );
                    canvas.text_wrapped(
                        ctx.fonts.body,
                        p.muted,
                        RECT {
                            left: m + ctx.dip(8),
                            top: y,
                            right: w - m,
                            bottom: y + row_h,
                        },
                        text,
                    );
                }
                row_h + ctx.dip(4)
            }
            PreviewBlock::CodeLine { text, tone } => {
                let row_h = ctx.dip(17);
                let is_diff = matches!(
                    tone,
                    LineTone::DiffAdd | LineTone::DiffDel | LineTone::DiffHunk
                );
                if !is_diff {
                    code_line_no += 1;
                }
                if y + row_h > 0 && y < clip_bottom {
                    let line_rc = RECT {
                        left: m,
                        top: y,
                        right: w - m,
                        bottom: y + row_h,
                    };
                    match tone {
                        LineTone::DiffAdd => {
                            canvas.rounded_rect_alpha(line_rc, ctx.dip(3), 0x16a34a, 44);
                        }
                        LineTone::DiffDel => {
                            canvas.rounded_rect_alpha(line_rc, ctx.dip(3), 0xdc2626, 44);
                        }
                        LineTone::DiffHunk => {
                            canvas.rounded_rect_alpha(line_rc, ctx.dip(3), p.accent, 28);
                        }
                        _ => {
                            canvas.rounded_rect_alpha(line_rc, ctx.dip(2), p.card_well, 210);
                        }
                    }
                    if is_diff {
                        let col = match tone {
                            LineTone::DiffAdd => 0x4ade80,
                            LineTone::DiffDel => 0xf87171,
                            _ => p.accent,
                        };
                        canvas.text(
                            ctx.fonts.mono_small,
                            col,
                            RECT {
                                left: m + ctx.dip(6),
                                top: y,
                                right: w - m - ctx.dip(4),
                                bottom: y + row_h,
                            },
                            text,
                        );
                    } else {
                        // VS Code-style quiet line-number gutter + token-colored monospace spans.
                        let gutter_w = ctx.dip(24);
                        canvas.text_right(
                            ctx.fonts.micro,
                            p.subtle,
                            RECT {
                                left: m + ctx.dip(2),
                                top: y,
                                right: m + gutter_w,
                                bottom: y + row_h,
                            },
                            &code_line_no.to_string(),
                        );
                        let code_rc = RECT {
                            left: m + gutter_w + ctx.dip(8),
                            top: y,
                            right: w - m - ctx.dip(4),
                            bottom: y + row_h,
                        };
                        let tokens = clipvaz_core::code_highlight::tokenize_code_line(
                            text,
                            preview_code_lang,
                        );
                        let spans: Vec<(&str, u32)> = tokens
                            .iter()
                            .map(|t| {
                                (
                                    t.text,
                                    clipvaz_core::code_highlight::token_color_hex(
                                        t.kind,
                                        is_dark_theme,
                                    ),
                                )
                            })
                            .collect();
                        canvas.text_spans(ctx.fonts.mono_small, code_rc, &spans);
                    }
                }
                row_h + ctx.dip(1)
            }
            PreviewBlock::TableRow { cells, is_header } => {
                let row_h = ctx.dip(20);
                if y + row_h > 0 && y < clip_bottom {
                    let row_rc = RECT {
                        left: m,
                        top: y,
                        right: w - m,
                        bottom: y + row_h,
                    };
                    if *is_header {
                        canvas.rounded_rect_alpha(row_rc, ctx.dip(4), p.row_selected, 230);
                    } else {
                        canvas.fill_rect_alpha(
                            RECT {
                                left: m,
                                top: row_rc.bottom - 1,
                                right: w - m,
                                bottom: row_rc.bottom,
                            },
                            p.hairline,
                            190,
                        );
                    }
                    let cols = cells.len().clamp(1, 5);
                    let col_w = ((w - m * 2) / cols as i32).max(ctx.dip(36));
                    for (ci, cell) in cells.iter().take(cols).enumerate() {
                        let cx = m + ci as i32 * col_w;
                        canvas.text(
                            if *is_header {
                                ctx.fonts.label
                            } else {
                                ctx.fonts.small
                            },
                            if *is_header { p.fg } else { p.secondary },
                            RECT {
                                left: cx + ctx.dip(4),
                                top: y,
                                right: (cx + col_w - ctx.dip(4)).min(w - m),
                                bottom: row_rc.bottom,
                            },
                            cell,
                        );
                    }
                }
                row_h
            }
            PreviewBlock::KeyValue { key, value, accent } => {
                let row_h = ctx.dip(18);
                if y + row_h > 0 && y < clip_bottom {
                    let key_w = ctx.dip(72);
                    canvas.text(
                        ctx.fonts.micro,
                        p.muted,
                        RECT {
                            left: m,
                            top: y,
                            right: m + key_w,
                            bottom: y + row_h,
                        },
                        key,
                    );
                    canvas.text(
                        ctx.fonts.small,
                        if *accent { p.accent } else { p.fg },
                        RECT {
                            left: m + key_w + ctx.dip(6),
                            top: y,
                            right: w - m,
                            bottom: y + row_h,
                        },
                        value,
                    );
                }
                row_h + ctx.dip(2)
            }
            PreviewBlock::Divider => {
                if y + ctx.dip(9) > 0 && y < clip_bottom {
                    let cy = y + ctx.dip(4);
                    canvas.fill_rect_alpha(
                        RECT {
                            left: m,
                            top: cy,
                            right: w - m,
                            bottom: cy + 1,
                        },
                        p.hairline,
                        210,
                    );
                }
                ctx.dip(9)
            }
        };
        y += block_h;
        content_y += block_h;
    }

    canvas.clear_clip_y();
    let total_h = content_y + ctx.dip(8);
    let max_scroll = (total_h - viewport_h).max(0);
    ctx.preview_max_scroll_px.set(max_scroll);

    // Draw thin 3 DIP Fluent 2 scroll indicator ONLY when content overflows.
    if max_scroll > 0 {
        let track_top = ctx.dip(6);
        let track_h = (footer_top - track_top - ctx.dip(6)).max(24);
        let thumb_h = ((track_h as f32 * viewport_h as f32) / total_h as f32)
            .max(ctx.dip(22) as f32)
            .min(track_h as f32) as i32;
        let frac = (scroll as f32 / max_scroll as f32).clamp(0.0, 1.0);
        let thumb_y = track_top + ((track_h - thumb_h) as f32 * frac).round() as i32;
        canvas.rounded_rect_alpha(
            RECT {
                left: w - ctx.dip(6),
                top: thumb_y,
                right: w - ctx.dip(3),
                bottom: (thumb_y + thumb_h).min(footer_top - ctx.dip(4)),
            },
            ctx.dip(2),
            p.scrollbar,
            190,
        );
    }
}

/// Draws a centered micro label paired with a crisp Segoe Fluent chevron-down icon (`\u{E70D}`).
pub(crate) fn draw_label_with_chevron(
    canvas: &mut Canvas,
    ctx: &WindowCtx,
    rc: RECT,
    text_color: u32,
    chev_color: u32,
    label: &str,
) {
    let chev_w = ctx.dip(10);
    let gap = ctx.dip(2);
    let inner_w = (rc.right - rc.left - ctx.dip(6)).max(0);
    let max_lbl_w = (inner_w - chev_w - gap).max(0);
    let lbl_w = canvas
        .measure_text_width(ctx.fonts.micro, label)
        .min(max_lbl_w);
    let group_w = lbl_w + gap + chev_w;
    let start_x = rc.left + ((rc.right - rc.left - group_w) / 2).max(ctx.dip(3));
    canvas.text(
        ctx.fonts.micro,
        text_color,
        RECT {
            left: start_x,
            top: rc.top,
            right: (start_x + lbl_w + ctx.dip(1)).min(rc.right),
            bottom: rc.bottom,
        },
        label,
    );
    canvas.text_centered(
        ctx.fonts.icon_small,
        chev_color,
        RECT {
            left: start_x + lbl_w + gap,
            top: rc.top,
            right: (start_x + lbl_w + gap + chev_w).min(rc.right),
            bottom: rc.bottom,
        },
        "\u{E70D}",
    );
}

fn draw_footer_hint(
    canvas: &mut Canvas,
    ctx: &WindowCtx,
    top: i32,
    bottom: i32,
    mut right: i32,
    items: &[(&str, &str, i32)],
) -> i32 {
    let p = ctx.palette;
    let mut leftmost = right;
    for &(label, key, cap_dip) in items.iter().rev() {
        let label_w = if label.is_empty() {
            0
        } else {
            ctx.dip((label.len() as i32 * 6).clamp(18, 38))
        };
        if label_w > 0 {
            let label_left = right - label_w;
            canvas.text_right(
                ctx.fonts.micro,
                p.muted,
                RECT {
                    left: label_left,
                    top,
                    right,
                    bottom,
                },
                label,
            );
            right = label_left - ctx.dip(4);
        }
        let cap_w = ctx.dip(cap_dip);
        let cap_rect = RECT {
            left: right - cap_w,
            top: top + ctx.dip(6),
            right,
            bottom: bottom - ctx.dip(6),
        };
        canvas.rounded_bordered_alpha(cap_rect, ctx.dip(4), p.keycap, 245, p.keycap_border, 245);
        canvas.text_centered(ctx.fonts.micro, p.secondary, cap_rect, key);
        leftmost = cap_rect.left;
        right = cap_rect.left - ctx.dip(8);
    }
    leftmost
}
