//! Preview inline find/replace bar and Smart Chips topbar rendering.

use windows_sys::Win32::Foundation::RECT;

use crate::popup::WindowCtx;
use crate::popup_paint::{ChipPillStyle, paint_smart_chip_pill};
use crate::preview_popover::InlineFindLayout;
use crate::render::Canvas;

pub(crate) fn compute_inline_find_bar_h(ctx: &WindowCtx) -> i32 {
    if !ctx.inline_find.open || !ctx.preview_find_eligible() {
        return 0;
    }
    ctx.dip(if ctx.inline_find.show_replace { 64 } else { 34 })
}

pub(crate) fn compute_inline_find_layout(
    w: i32,
    top: i32,
    show_replace: bool,
    dip: impl Fn(i32) -> i32,
) -> InlineFindLayout {
    let compact = w < dip(340);
    let m = dip(8);
    let row_h = dip(24);
    let y1 = top + dip(5);
    let g = dip(2);

    let toggle_rc = RECT {
        left: m,
        top: y1,
        right: m + dip(18),
        bottom: y1 + row_h,
    };

    let close_rc = RECT {
        left: w - m - dip(20),
        top: y1,
        right: w - m,
        bottom: y1 + row_h,
    };
    let next_rc = RECT {
        left: close_rc.left - g - dip(20),
        top: y1,
        right: close_rc.left - g,
        bottom: y1 + row_h,
    };
    let prev_rc = RECT {
        left: next_rc.left - g - dip(20),
        top: y1,
        right: next_rc.left - g,
        bottom: y1 + row_h,
    };
    let count_w = dip(if compact { 30 } else { 38 });
    let count_rc = RECT {
        left: prev_rc.left - dip(4) - count_w,
        top: y1,
        right: prev_rc.left - dip(4),
        bottom: y1 + row_h,
    };
    let regex_rc = RECT {
        left: count_rc.left - dip(4) - dip(22),
        top: y1,
        right: count_rc.left - dip(4),
        bottom: y1 + row_h,
    };
    let case_rc = RECT {
        left: regex_rc.left - g - dip(22),
        top: y1,
        right: regex_rc.left - g,
        bottom: y1 + row_h,
    };
    let find_input = RECT {
        left: toggle_rc.right + dip(4),
        top: y1,
        right: (case_rc.left - dip(4)).max(toggle_rc.right + dip(40)),
        bottom: y1 + row_h,
    };

    let (replace_input, replace_one_rc, replace_all_rc) = if show_replace {
        let y2 = y1 + dip(29);
        let all_w = dip(if compact { 30 } else { 36 });
        let all_rc = RECT {
            left: w - m - all_w,
            top: y2,
            right: w - m,
            bottom: y2 + row_h,
        };
        let one_w = dip(if compact { 36 } else { 54 });
        let one_rc = RECT {
            left: all_rc.left - dip(4) - one_w,
            top: y2,
            right: all_rc.left - dip(4),
            bottom: y2 + row_h,
        };
        let r_in = RECT {
            left: toggle_rc.right + dip(4),
            top: y2,
            right: (one_rc.left - dip(4)).max(toggle_rc.right + dip(40)),
            bottom: y2 + row_h,
        };
        (Some(r_in), Some(one_rc), Some(all_rc))
    } else {
        (None, None, None)
    };

    InlineFindLayout {
        toggle_rc,
        find_input,
        case_rc,
        regex_rc,
        count_rc,
        prev_rc,
        next_rc,
        close_rc,
        replace_input,
        replace_one_rc,
        replace_all_rc,
        compact,
    }
}

pub(crate) fn paint_inline_find_bar(canvas: &mut Canvas, ctx: &WindowCtx, w: i32, top: i32) -> i32 {
    use crate::popup::InlineFindHit;
    ctx.inline_find_hits.borrow_mut().clear();
    let bar_h = compute_inline_find_bar_h(ctx);
    if bar_h == 0 {
        return 0;
    }
    let p = ctx.palette;
    let fbg = crate::render::Palette::field_bg(ctx.dark);
    let fborder = crate::render::Palette::field_border(ctx.dark);
    let lay = compute_inline_find_layout(w, top, ctx.inline_find.show_replace, |v| ctx.dip(v));
    let mut hits = Vec::with_capacity(8);

    canvas.fill_rect_alpha(
        RECT {
            left: 0,
            top,
            right: w,
            bottom: top + bar_h - 1,
        },
        p.card_well,
        220,
    );
    canvas.fill_rect_alpha(
        RECT {
            left: 0,
            top: top + bar_h - 1,
            right: w,
            bottom: top + bar_h,
        },
        p.hairline,
        215,
    );

    // Toggle Replace chevron
    canvas.rounded_bordered_alpha(
        lay.toggle_rc,
        ctx.dip(4),
        p.card_bg,
        195,
        p.card_border,
        160,
    );
    canvas.text_centered(
        ctx.fonts.icon_small,
        p.secondary,
        lay.toggle_rc,
        if ctx.inline_find.show_replace {
            "\u{E70D}"
        } else {
            "\u{E76C}"
        },
    );
    hits.push((lay.toggle_rc, InlineFindHit::ToggleReplace));

    // Find input well (accent ring when focused)
    let focused_hwnd = unsafe { windows_sys::Win32::UI::Input::KeyboardAndMouse::GetFocus() };
    let find_focused = !ctx.preview_find_hwnd.is_null() && focused_hwnd == ctx.preview_find_hwnd;
    canvas.rounded_bordered_alpha(
        lay.find_input,
        ctx.dip(5),
        fbg,
        255,
        if ctx.inline_find.error.is_some() {
            0xEF4444
        } else if find_focused {
            p.accent
        } else {
            fborder
        },
        235,
    );

    // [Aa] Match Case and [.*] Regex toggles
    for (rc, active, lbl, hit) in [
        (
            lay.case_rc,
            ctx.inline_find.case_sensitive,
            "Aa",
            InlineFindHit::ToggleCase,
        ),
        (
            lay.regex_rc,
            ctx.inline_find.use_regex,
            ".*",
            InlineFindHit::ToggleRegex,
        ),
    ] {
        canvas.rounded_bordered_alpha(
            rc,
            ctx.dip(4),
            if active { p.accent } else { p.card_bg },
            if active { 48 } else { 190 },
            if active { p.accent } else { p.card_border },
            if active { 195 } else { 160 },
        );
        canvas.text_centered(
            ctx.fonts.micro,
            if active { p.accent } else { p.secondary },
            rc,
            lbl,
        );
        hits.push((rc, hit));
    }

    // Match counter (`N/M`, `0/0`, or `!` on regex error)
    let match_len = ctx.inline_find.matches.len();
    let (cnt_txt, cnt_col) = if ctx.inline_find.error.is_some() {
        ("!".to_owned(), 0xF87171)
    } else if ctx.inline_find.query.is_empty() {
        (String::new(), p.muted)
    } else if match_len == 0 {
        ("0/0".to_owned(), 0xF87171)
    } else {
        (
            format!("{}/{}", ctx.inline_find.active_idx + 1, match_len),
            p.secondary,
        )
    };
    if !cnt_txt.is_empty() {
        canvas.text_centered(ctx.fonts.micro, cnt_col, lay.count_rc, &cnt_txt);
    }

    // Prev / Next / Close buttons
    let has_matches = match_len > 0;
    for (rc, glyph, enabled, hit) in [
        (lay.prev_rc, "\u{E70E}", has_matches, InlineFindHit::Prev),
        (lay.next_rc, "\u{E70D}", has_matches, InlineFindHit::Next),
        (lay.close_rc, "\u{E711}", true, InlineFindHit::Close),
    ] {
        canvas.rounded_bordered_alpha(rc, ctx.dip(4), p.card_bg, 190, p.card_border, 150);
        canvas.text_centered(
            ctx.fonts.icon_small,
            if enabled { p.fg } else { p.muted },
            rc,
            glyph,
        );
        if enabled {
            hits.push((rc, hit));
        }
    }

    if let (Some(r_in), Some(one_rc), Some(all_rc)) =
        (lay.replace_input, lay.replace_one_rc, lay.replace_all_rc)
    {
        let repl_focused =
            !ctx.preview_replace_hwnd.is_null() && focused_hwnd == ctx.preview_replace_hwnd;
        canvas.rounded_bordered_alpha(
            r_in,
            ctx.dip(5),
            fbg,
            255,
            if repl_focused { p.accent } else { fborder },
            235,
        );
        let one_lbl = if lay.compact { "Rep" } else { "Replace" };
        for (rc, lbl, hit) in [
            (one_rc, one_lbl, InlineFindHit::ReplaceOne),
            (all_rc, "All", InlineFindHit::ReplaceAll),
        ] {
            canvas.rounded_bordered_alpha(
                rc,
                ctx.dip(4),
                if has_matches { p.accent } else { p.card_bg },
                if has_matches { 42 } else { 175 },
                if has_matches { p.accent } else { p.card_border },
                if has_matches { 185 } else { 140 },
            );
            canvas.text_centered(
                ctx.fonts.micro,
                if has_matches { p.fg } else { p.muted },
                rc,
                lbl,
            );
            if has_matches {
                hits.push((rc, hit));
            }
        }
    }

    *ctx.inline_find_hits.borrow_mut() = hits;
    bar_h
}

/// Computes the reserved height (in physical pixels) of the auto-wrapping `Quick Copy`
/// top bar inside the right preview panel so both `preview_edit_hwnd` and `paint_rich_doc`
/// start cleanly below it with zero overlap.
pub(crate) fn compute_preview_chips_bar_height(ctx: &WindowCtx, panel_w: i32) -> i32 {
    let is_color_inspector = ctx.preview.rich.as_ref().is_some_and(|(id, d)| {
        ctx.preview.clip_id == Some(*id)
            && d.kind == clipvaz_core::rich_preview::RichPreviewKind::Color
    }) && ctx.preview.render_mode
        && !ctx.rendered_inline_edit;
    if is_color_inspector || ctx.preview_chips.total_count() == 0 || ctx.state.privacy_blur {
        return 0;
    }
    let m = ctx.dip(10);
    let max_x = (panel_w - m).max(m + ctx.dip(80));
    let chip_h = ctx.dip(20);
    let gap_x = ctx.dip(5);
    let gap_y = ctx.dip(5);
    let max_rows = 3usize;

    let mut rows = 1usize;
    let mut cx = m;
    let est_width = |label: &str, max_dip: i32| -> i32 {
        let approx = (label.chars().count() as i32 * 6 + 32).min(max_dip);
        ctx.dip(approx.max(48))
    };
    for c in &ctx.preview_chips.contextual {
        let cw = est_width(&c.label, 188);
        if cx > m && cx + cw > max_x {
            rows += 1;
            if rows > max_rows {
                rows = max_rows;
                break;
            }
            cx = m;
        }
        cx += cw + gap_x;
    }
    for g in &ctx.preview_chips.grab {
        let cw = est_width(&g.label, 148);
        if cx > m && cx + cw > max_x {
            rows += 1;
            if rows > max_rows {
                rows = max_rows;
                break;
            }
            cx = m;
        }
        cx += cw + gap_x;
    }
    let header_h = ctx.dip(16);
    let pad_top = ctx.dip(6);
    let pad_bot = ctx.dip(8);
    pad_top + header_h + ctx.dip(4) + (rows as i32) * chip_h + (rows as i32 - 1) * gap_y + pad_bot
}

/// Renders the dedicated auto-wrapping `Quick Copy` top bar at the top of the preview panel
/// and returns its exact pixel height so content below never collides.
pub(crate) fn paint_preview_chips_topbar(canvas: &mut Canvas, ctx: &WindowCtx, w: i32) -> i32 {
    let total_h = compute_preview_chips_bar_height(ctx, w);
    if total_h == 0 {
        return 0;
    }
    let p = ctx.palette;
    let m = ctx.dip(10);
    let max_x = (w - m).max(m + ctx.dip(80));
    let chip_h = ctx.dip(20);
    let gap_x = ctx.dip(5);
    let gap_y = ctx.dip(5);
    let max_rows = 3usize;
    let clip_id = ctx.preview.clip_id.unwrap_or(0);

    // Subtle tinted header surface + 1px bottom hairline divider
    canvas.fill_rect_alpha(
        RECT {
            left: 0,
            top: 0,
            right: w,
            bottom: total_h - 1,
        },
        p.card_well,
        155,
    );
    canvas.fill_rect_alpha(
        RECT {
            left: 0,
            top: total_h - 1,
            right: w,
            bottom: total_h,
        },
        p.hairline,
        195,
    );

    // Top UX label row: `Quick Copy` (left) · `Click item to copy` (right)
    let hdr_top = ctx.dip(6);
    let hdr_h = ctx.dip(16);
    canvas.text(
        ctx.fonts.micro,
        p.fg,
        RECT {
            left: m,
            top: hdr_top,
            right: m + ctx.dip(120),
            bottom: hdr_top + hdr_h,
        },
        "Quick Copy",
    );
    canvas.text_right(
        ctx.fonts.micro,
        p.muted,
        RECT {
            left: m + ctx.dip(120),
            top: hdr_top,
            right: max_x,
            bottom: hdr_top + hdr_h,
        },
        "Click to paste · Shift+Click copy",
    );

    // Auto-wrapping chip rows
    let mut row = 1usize;
    let mut cx = m;
    let mut cy = hdr_top + hdr_h + ctx.dip(4);
    let mut drawer_rects = Vec::new();

    for c in &ctx.preview_chips.contextual {
        let cw =
            (canvas.measure_text_width(ctx.fonts.micro, &c.label) + ctx.dip(30)).min(ctx.dip(188));
        if cx > m && cx + cw > max_x {
            row += 1;
            if row > max_rows {
                break;
            }
            cx = m;
            cy += chip_h + gap_y;
        }
        let rc = RECT {
            left: cx,
            top: cy,
            right: (cx + cw).min(max_x),
            bottom: cy + chip_h,
        };
        let (bc, ic, tc) = if c.is_warning {
            (0xf59e0bu32, 0xfbbf24u32, 0xfbbf24u32)
        } else {
            (p.accent, p.accent, p.fg)
        };
        paint_smart_chip_pill(
            canvas,
            ctx,
            rc,
            Some(c.icon),
            &c.label,
            ChipPillStyle {
                border_col: bc,
                icon_col: ic,
                text_col: tc,
                radius: ctx.dip(10),
            },
        );
        drawer_rects.push((
            rc,
            crate::popup::ChipClickTarget::Contextual {
                clip_id,
                action: c.action.clone(),
            },
        ));
        cx += cw + gap_x;
    }

    for g in &ctx.preview_chips.grab {
        let cw =
            (canvas.measure_text_width(ctx.fonts.micro, &g.label) + ctx.dip(24)).min(ctx.dip(148));
        if cx > m && cx + cw > max_x {
            row += 1;
            if row > max_rows {
                break;
            }
            cx = m;
            cy += chip_h + gap_y;
        }
        let rc = RECT {
            left: cx,
            top: cy,
            right: (cx + cw).min(max_x),
            bottom: cy + chip_h,
        };
        paint_smart_chip_pill(
            canvas,
            ctx,
            rc,
            Some(g.icon()),
            &g.label,
            ChipPillStyle {
                border_col: p.card_border,
                icon_col: p.muted,
                text_col: p.fg,
                radius: ctx.dip(10),
            },
        );
        drawer_rects.push((
            rc,
            crate::popup::ChipClickTarget::GrabValue {
                value: g.value.clone(),
                secondary: g.secondary,
            },
        ));
        cx += cw + gap_x;
    }

    *ctx.drawer_chip_rects.borrow_mut() = drawer_rects;
    total_h
}
