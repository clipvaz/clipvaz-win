//! Self-contained preview inspectors: Color & WCAG, Rich Link Card, Sensitive Hero, and Batch.

use std::cell::RefCell;
use std::ptr::null_mut;

use clipvaz_protocol::WireClipKind;
use windows_sys::Win32::Foundation::{HWND, RECT};
use windows_sys::Win32::Graphics::Gdi::InvalidateRect;

use crate::popup::WindowCtx;
use crate::render::{Canvas, contrast_ink};

fn collect_history_color_swatches(ctx: &WindowCtx, exclude_rgb: u32) -> Vec<(u64, u32, String)> {
    let mut out = Vec::new();
    let mut seen = std::collections::HashSet::new();
    seen.insert(exclude_rgb);
    for item in &ctx.state.items {
        if item.is_sensitive {
            continue;
        }
        if let Some(rgb) = clipvaz_core::color::parse_any_color_rgb(&item.preview)
            && seen.insert(rgb)
        {
            out.push((
                item.id,
                rgb,
                format!(
                    "#{:02X}{:02X}{:02X}",
                    (rgb >> 16) & 0xFF,
                    (rgb >> 8) & 0xFF,
                    rgb & 0xFF
                ),
            ));
            if out.len() >= 6 {
                break;
            }
        }
    }
    out
}

use clipvaz_core::color::rgb_to_hsl_tuple;

pub(crate) fn paint_color_inspector(
    canvas: &mut Canvas,
    ctx: &WindowCtx,
    doc: &clipvaz_core::rich_preview::RichPreviewDoc,
    w: i32,
    footer_top: i32,
) {
    use crate::popup::ColorInspectorAction;
    use clipvaz_core::rich_preview::PreviewBlock;

    let base_rgb = doc
        .blocks
        .iter()
        .find_map(|b| match b {
            PreviewBlock::ColorSwatch { rgb, .. } => Some(*rgb),
            _ => None,
        })
        .unwrap_or(0x2563EB);
    let is_editing = ctx.color_edit_clip_id == ctx.preview.clip_id && ctx.color_edit_rgb.is_some();
    let active_rgb = if is_editing {
        ctx.color_edit_rgb.unwrap_or(base_rgb)
    } else {
        base_rgb
    };
    let r = ((active_rgb >> 16) & 0xFF) as u8;
    let g = ((active_rgb >> 8) & 0xFF) as u8;
    let b = (active_rgb & 0xFF) as u8;
    let hex_str = format!("#{r:02X}{g:02X}{b:02X}");
    let rgb_short = format!("{r}, {g}, {b}");
    let rgb_copy = format!("rgb({r}, {g}, {b})");
    let (h, s, l) = rgb_to_hsl_tuple(active_rgb);
    let hsl_short = format!("{h}° {s}% {l}%");
    let hsl_copy = format!("hsl({h}, {s}%, {l}%)");
    let oklch_copy = clipvaz_core::role_tools::rgb_to_oklch_string(active_rgb);
    let oklch_short = oklch_copy
        .strip_prefix("oklch(")
        .and_then(|x| x.strip_suffix(')'))
        .unwrap_or(&oklch_copy)
        .to_owned();
    let tw_token = clipvaz_core::role_tools::nearest_tailwind_color(active_rgb);

    let cw = clipvaz_core::multi_select::wcag_contrast_ratio((r, g, b), (255, 255, 255));
    let cb = clipvaz_core::multi_select::wcag_contrast_ratio((r, g, b), (0, 0, 0));
    let (best_lbl, best_ratio) = if cw >= cb {
        ("White", cw)
    } else {
        ("Black", cb)
    };
    let best_grade = clipvaz_core::color::wcag_grade_short(best_ratio);

    let p = ctx.palette;
    let m = ctx.dip(12);
    let top_pad = ctx.dip(10);
    let viewport_h = (footer_top - ctx.dip(4)).max(16);
    let scroll = ctx.preview.scroll_px.max(0);
    let mut y = top_pad - scroll;
    let mut hits: Vec<(RECT, ColorInspectorAction)> = Vec::new();
    let clip_bottom = footer_top - 1;
    canvas.set_clip_y(0, clip_bottom);

    // 1. Header Row: clean title only (Tailwind token lives once in the 2×3 format grid below).
    let hdr_h = ctx.dip(22);
    if y + hdr_h > 0 && y < clip_bottom {
        canvas.text(
            ctx.fonts.label,
            p.fg,
            RECT {
                left: m,
                top: y,
                right: w - m,
                bottom: y + hdr_h,
            },
            "Color Preview",
        );
    }
    y += hdr_h + ctx.dip(6);

    // 2. Full Color Hero Banner (`56 DIP`)
    let hero_h = ctx.dip(56);
    let hero_rc = RECT {
        left: m,
        top: y,
        right: w - m,
        bottom: y + hero_h,
    };
    if hero_rc.bottom > 0 && hero_rc.top < clip_bottom {
        let ink = contrast_ink(active_rgb);
        canvas.rounded_bordered_alpha(hero_rc, ctx.dip(10), active_rgb, 255, p.card_border, 200);
        canvas.text(
            ctx.fonts.search,
            ink,
            RECT {
                left: hero_rc.left + ctx.dip(14),
                top: hero_rc.top + ctx.dip(16),
                right: hero_rc.left + ctx.dip(130),
                bottom: hero_rc.bottom - ctx.dip(12),
            },
            &hex_str,
        );
        let pill_w = ctx.dip(136);
        let pill_rc = RECT {
            left: hero_rc.right - ctx.dip(10) - pill_w,
            top: hero_rc.top + ctx.dip(16),
            right: hero_rc.right - ctx.dip(10),
            bottom: hero_rc.bottom - ctx.dip(16),
        };
        let pill_bg = if ink == 0xFFFFFF { 0x000000 } else { 0xFFFFFF };
        canvas.rounded_rect_alpha(pill_rc, ctx.dip(12), pill_bg, 68);
        let pill_txt = format!("{best_lbl} {best_ratio:.2}:1 · {best_grade}");
        canvas.text_centered(ctx.fonts.micro, ink, pill_rc, &pill_txt);
        hits.push((
            hero_rc,
            if is_editing {
                ColorInspectorAction::PickEditColor
            } else {
                ColorInspectorAction::CopyText(hex_str.clone())
            },
        ));
    }
    y += hero_h + ctx.dip(8);

    // 3. 2×3 Multi-Format Cards (6 copyable formats: HEX, RGB, HSL, OKLCH, RGBA, Tailwind)
    let rgba_short = format!("{r}, {g}, {b}, 1");
    let rgba_copy = format!("rgba({r}, {g}, {b}, 1)");
    let card_h = ctx.dip(38);
    let gap = ctx.dip(6);
    let col_w = ((w - m * 2 - gap * 2) / 3).max(60);
    let fmt_rows = [
        [
            ("HEX", hex_str.as_str(), hex_str.clone()),
            ("RGB", rgb_short.as_str(), rgb_copy),
            ("HSL", hsl_short.as_str(), hsl_copy),
        ],
        [
            ("OKLCH", oklch_short.as_str(), oklch_copy.clone()),
            ("RGBA", rgba_short.as_str(), rgba_copy),
            ("TAILWIND", tw_token, tw_token.to_owned()),
        ],
    ];
    for row_cards in fmt_rows {
        if y + card_h > 0 && y < clip_bottom {
            for (i, (lbl, short_val, copy_val)) in row_cards.into_iter().enumerate() {
                let left = m + (col_w + gap) * i as i32;
                let rc = RECT {
                    left,
                    top: y,
                    right: left + col_w,
                    bottom: y + card_h,
                };
                canvas.rounded_bordered_alpha(rc, ctx.dip(7), p.card_well, 235, p.card_border, 190);
                canvas.text(
                    ctx.fonts.micro,
                    p.muted,
                    RECT {
                        left: rc.left + ctx.dip(8),
                        top: rc.top + ctx.dip(4),
                        right: rc.right - ctx.dip(6),
                        bottom: rc.top + ctx.dip(16),
                    },
                    lbl,
                );
                canvas.text(
                    ctx.fonts.small,
                    p.fg,
                    RECT {
                        left: rc.left + ctx.dip(8),
                        top: rc.top + ctx.dip(17),
                        right: rc.right - ctx.dip(6),
                        bottom: rc.bottom - ctx.dip(3),
                    },
                    short_val,
                );
                hits.push((rc, ColorInspectorAction::CopyText(copy_val)));
            }
        }
        y += card_h + ctx.dip(6);
    }
    y += ctx.dip(2);

    // 3b. Interactive Live H / S / L Adjust Sliders (when in Edit / Adjust mode!)
    let mut sliders: Vec<(RECT, u8)> = Vec::new();
    if is_editing {
        let (eh, es, el) = ctx.color_edit_hsl.unwrap_or((
            f64::from(h),
            f64::from(s) / 100.0,
            f64::from(l) / 100.0,
        ));
        let sl_box_h = ctx.dip(78);
        let sl_box = RECT {
            left: m,
            top: y,
            right: w - m,
            bottom: y + sl_box_h,
        };
        if sl_box.bottom > 0 && sl_box.top < clip_bottom {
            canvas.rounded_bordered_alpha(sl_box, ctx.dip(8), p.card_well, 235, p.accent, 210);
            let rows = [
                (0u8, "H", format!("{}°", eh.round() as u16), eh / 360.0),
                (1u8, "S", format!("{}%", (es * 100.0).round() as u8), es),
                (2u8, "L", format!("{}%", (el * 100.0).round() as u8), el),
            ];
            for (idx, (ch, lbl, val_txt, norm)) in rows.into_iter().enumerate() {
                let ry = sl_box.top + ctx.dip(8) + idx as i32 * ctx.dip(22);
                let track_left = sl_box.left + ctx.dip(28);
                let track_right = sl_box.right - ctx.dip(44);
                let track_w = (track_right - track_left).max(40);
                let track_rc = RECT {
                    left: track_left,
                    top: ry + ctx.dip(4),
                    right: track_right,
                    bottom: ry + ctx.dip(14),
                };
                canvas.text(
                    ctx.fonts.micro,
                    p.muted,
                    RECT {
                        left: sl_box.left + ctx.dip(8),
                        top: ry,
                        right: track_left - ctx.dip(4),
                        bottom: ry + ctx.dip(18),
                    },
                    lbl,
                );
                let segs = 24i32;
                for si in 0..segs {
                    let t = (si as f64 + 0.5) / segs as f64;
                    let seg_rgb = match ch {
                        0 => clipvaz_core::color::hsl_to_rgb_u32(t * 360.0, 0.88, 0.52),
                        1 => clipvaz_core::color::hsl_to_rgb_u32(eh, t, el),
                        _ => clipvaz_core::color::hsl_to_rgb_u32(eh, es, t),
                    };
                    let sx0 = track_left + (track_w * si) / segs;
                    let sx1 = track_left + (track_w * (si + 1)) / segs;
                    canvas.fill_rect_alpha(
                        RECT {
                            left: sx0,
                            top: track_rc.top,
                            right: sx1.max(sx0 + 1),
                            bottom: track_rc.bottom,
                        },
                        seg_rgb,
                        255,
                    );
                }
                let tx = track_left + ((norm.clamp(0.0, 1.0) * track_w as f64).round() as i32);
                let thumb_rc = RECT {
                    left: (tx - ctx.dip(4)).max(track_left - ctx.dip(2)),
                    top: track_rc.top - ctx.dip(2),
                    right: (tx + ctx.dip(4)).min(track_right + ctx.dip(2)),
                    bottom: track_rc.bottom + ctx.dip(2),
                };
                canvas.rounded_bordered_alpha(thumb_rc, ctx.dip(4), active_rgb, 255, 0xFFFFFF, 255);
                canvas.text_right(
                    ctx.fonts.micro,
                    p.fg,
                    RECT {
                        left: track_right + ctx.dip(4),
                        top: ry,
                        right: sl_box.right - ctx.dip(8),
                        bottom: ry + ctx.dip(18),
                    },
                    &val_txt,
                );
                let hit_rc = RECT {
                    left: track_left - ctx.dip(4),
                    top: ry,
                    right: track_right + ctx.dip(4),
                    bottom: ry + ctx.dip(18),
                };
                sliders.push((hit_rc, ch));
            }
        }
        y += sl_box_h + ctx.dip(8);
    }
    *ctx.color_slider_rects.borrow_mut() = sliders;

    // 4. 5-Stop Tonal Shade Strip (1-click Copy Shade HEX)
    let shades = clipvaz_core::role_tools::generate_color_shades(active_rgb);
    let strip_h = ctx.dip(22);
    let sgap = ctx.dip(4);
    let cell_w = ((w - m * 2 - sgap * 4) / 5).max(24);
    let slabels = ["100", "300", "500", "700", "900"];
    if y + strip_h > 0 && y < clip_bottom {
        for (idx, (&srgb, &lbl)) in shades.iter().zip(slabels.iter()).enumerate() {
            let left = m + (cell_w + sgap) * idx as i32;
            let crc = RECT {
                left,
                top: y,
                right: left + cell_w,
                bottom: y + strip_h,
            };
            canvas.rounded_bordered_alpha(crc, ctx.dip(5), srgb, 255, p.card_border, 175);
            canvas.text_centered(ctx.fonts.micro, contrast_ink(srgb), crc, lbl);
            let shex = format!(
                "#{:02X}{:02X}{:02X}",
                (srgb >> 16) & 0xFF,
                (srgb >> 8) & 0xFF,
                srgb & 0xFF
            );
            hits.push((crc, ColorInspectorAction::CopyText(shex)));
        }
    }
    y += strip_h + ctx.dip(8);

    // 4b. Adjustable Harmony Scheme Generator (`Comp` / `Analog` / `Triad` / `Split` / `Tetrad`)
    let harm_card_h = ctx.dip(70);
    let harm_rc = RECT {
        left: m,
        top: y,
        right: w - m,
        bottom: y + harm_card_h,
    };
    if harm_rc.bottom > 0 && harm_rc.top < clip_bottom {
        canvas.rounded_bordered_alpha(harm_rc, ctx.dip(8), p.card_well, 235, p.card_border, 195);
        let tab_y = harm_rc.top + ctx.dip(6);
        let tab_h = ctx.dip(18);
        let tgap = ctx.dip(4);
        let inner_w = harm_rc.right - harm_rc.left - ctx.dip(16);
        let tab_w = ((inner_w - tgap * 4) / 5).max(32);
        for (idx, scheme) in crate::preview_cards::HarmonyScheme::ALL.iter().enumerate() {
            let active = ctx.color_harmony_scheme == *scheme;
            let trc = RECT {
                left: harm_rc.left + ctx.dip(8) + (tab_w + tgap) * idx as i32,
                top: tab_y,
                right: harm_rc.left + ctx.dip(8) + (tab_w + tgap) * idx as i32 + tab_w,
                bottom: tab_y + tab_h,
            };
            canvas.rounded_bordered_alpha(
                trc,
                ctx.dip(4),
                if active { p.accent } else { p.bg },
                if active { 46 } else { 190 },
                if active { p.accent } else { p.card_border },
                if active { 170 } else { 150 },
            );
            canvas.text_centered(
                ctx.fonts.micro,
                if active { p.accent } else { p.muted },
                trc,
                scheme.short_label(),
            );
            hits.push((trc, ColorInspectorAction::SetHarmonyScheme(*scheme)));
        }
        let harms =
            crate::preview_cards::compute_harmony_scheme(active_rgb, ctx.color_harmony_scheme);
        let sw_y = tab_y + tab_h + ctx.dip(7);
        let sw_h = ctx.dip(32);
        let sw_gap = ctx.dip(4);
        let sw_w =
            ((inner_w - sw_gap * (harms.len() as i32 - 1)) / harms.len().max(1) as i32).max(36);
        for (idx, &(lbl, hrgb)) in harms.iter().enumerate() {
            let left = harm_rc.left + ctx.dip(8) + (sw_w + sw_gap) * idx as i32;
            let src = RECT {
                left,
                top: sw_y,
                right: left + sw_w,
                bottom: sw_y + sw_h,
            };
            let hhex = format!("#{:06X}", hrgb & 0x00FF_FFFF);
            let ink = contrast_ink(hrgb);
            canvas.rounded_bordered_alpha(src, ctx.dip(5), hrgb, 255, p.card_border, 175);
            canvas.text_centered(
                ctx.fonts.micro,
                ink,
                RECT {
                    left: src.left,
                    top: src.top + ctx.dip(2),
                    right: src.right,
                    bottom: src.top + ctx.dip(16),
                },
                lbl,
            );
            canvas.text_centered(
                ctx.fonts.micro,
                ink,
                RECT {
                    left: src.left,
                    top: src.top + ctx.dip(15),
                    right: src.right,
                    bottom: src.bottom - ctx.dip(2),
                },
                &hhex,
            );
            hits.push((src, ColorInspectorAction::CopyText(hhex)));
        }
    }
    y += harm_card_h + ctx.dip(10);

    // 5. Interactive WCAG Contrast Compare Card (defaults to latest different color clip!)
    let history_colors = collect_history_color_swatches(ctx, active_rgb);
    let default_cmp = history_colors
        .first()
        .map(|(_, c, _)| *c)
        .unwrap_or_else(|| if cw >= cb { 0xFFFFFF } else { 0x0F1117 });
    let cmp_rgb = ctx.color_compare_rgb.unwrap_or(default_cmp);
    let cmp_r = ((cmp_rgb >> 16) & 0xFF) as u8;
    let cmp_g = ((cmp_rgb >> 8) & 0xFF) as u8;
    let cmp_b = (cmp_rgb & 0xFF) as u8;
    let cmp_hex = format!("#{cmp_r:02X}{cmp_g:02X}{cmp_b:02X}");
    let cmp_ratio =
        clipvaz_core::multi_select::wcag_contrast_ratio((r, g, b), (cmp_r, cmp_g, cmp_b));
    let (cmp_grade, grade_col) = if cmp_ratio >= 7.0 {
        ("AAA", 0x10B981)
    } else if cmp_ratio >= 4.5 {
        ("AA", 0x10B981)
    } else if cmp_ratio >= 3.0 {
        ("AA Large", 0xF59E0B)
    } else {
        ("Fail", 0xEF4444)
    };

    let cmp_card_h = ctx.dip(102);
    let cmp_rc = RECT {
        left: m,
        top: y,
        right: w - m,
        bottom: y + cmp_card_h,
    };
    if cmp_rc.bottom > 0 && cmp_rc.top < clip_bottom {
        canvas.rounded_bordered_alpha(cmp_rc, ctx.dip(8), p.card_well, 235, p.card_border, 195);

        let ch_y = cmp_rc.top + ctx.dip(6);
        let ch_h = ctx.dip(20);
        canvas.text(
            ctx.fonts.small,
            p.fg,
            RECT {
                left: cmp_rc.left + ctx.dip(10),
                top: ch_y,
                right: cmp_rc.left + ctx.dip(126),
                bottom: ch_y + ch_h,
            },
            "Contrast Compare",
        );
        let swap_w = ctx.dip(44);
        let swap_rc = RECT {
            left: cmp_rc.right - ctx.dip(8) - swap_w,
            top: ch_y,
            right: cmp_rc.right - ctx.dip(8),
            bottom: ch_y + ch_h,
        };
        canvas.rounded_bordered_alpha(swap_rc, ctx.dip(5), p.bg, 220, p.card_border, 180);
        canvas.text_centered(ctx.fonts.micro, p.fg, swap_rc, "Swap");
        hits.push((swap_rc, ColorInspectorAction::SwapCompare));

        let badge_w = ctx.dip(98);
        let badge_rc = RECT {
            left: swap_rc.left - ctx.dip(6) - badge_w,
            top: ch_y,
            right: swap_rc.left - ctx.dip(6),
            bottom: ch_y + ch_h,
        };
        canvas.rounded_rect_alpha(badge_rc, ctx.dip(5), grade_col, 42);
        let badge_txt = format!("{cmp_ratio:.2}:1 · {cmp_grade}");
        canvas.text_centered(ctx.fonts.micro, grade_col, badge_rc, &badge_txt);

        let (fg_rgb, bg_rgb) = if ctx.color_compare_swapped {
            (cmp_rgb, active_rgb)
        } else {
            (active_rgb, cmp_rgb)
        };
        let sample_rc = RECT {
            left: cmp_rc.left + ctx.dip(10),
            top: ch_y + ch_h + ctx.dip(6),
            right: cmp_rc.right - ctx.dip(10),
            bottom: ch_y + ch_h + ctx.dip(36),
        };
        canvas.rounded_bordered_alpha(sample_rc, ctx.dip(6), bg_rgb, 255, p.card_border, 190);
        let sample_txt = format!("Aa  Sample Text  ·  {hex_str} on {cmp_hex}");
        canvas.text_centered(ctx.fonts.small, fg_rgb, sample_rc, &sample_txt);

        let sw_y = sample_rc.bottom + ctx.dip(8);
        let sw_sz = ctx.dip(20);
        let mut sx = cmp_rc.left + ctx.dip(10);
        for &(_, hrgb, _) in &history_colors {
            if sx + sw_sz > cmp_rc.right - ctx.dip(98) {
                break;
            }
            let src = RECT {
                left: sx,
                top: sw_y,
                right: sx + sw_sz,
                bottom: sw_y + sw_sz,
            };
            let border = if hrgb == cmp_rgb {
                p.accent
            } else {
                p.card_border
            };
            canvas.rounded_bordered_alpha(src, ctx.dip(5), hrgb, 255, border, 240);
            hits.push((src, ColorInspectorAction::SelectCompareRgb(hrgb)));
            sx += sw_sz + ctx.dip(5);
        }
        let pick_w = ctx.dip(40);
        let pick_rc = RECT {
            left: cmp_rc.right - ctx.dip(10) - pick_w,
            top: sw_y,
            right: cmp_rc.right - ctx.dip(10),
            bottom: sw_y + sw_sz,
        };
        canvas.rounded_bordered_alpha(pick_rc, ctx.dip(5), p.bg, 220, p.card_border, 190);
        canvas.text_centered(ctx.fonts.micro, p.fg, pick_rc, "Pick");
        hits.push((pick_rc, ColorInspectorAction::PickCompareColor));

        let blk_rc = RECT {
            left: pick_rc.left - ctx.dip(4) - sw_sz,
            top: sw_y,
            right: pick_rc.left - ctx.dip(4),
            bottom: sw_y + sw_sz,
        };
        canvas.rounded_bordered_alpha(
            blk_rc,
            ctx.dip(5),
            0x000000,
            255,
            if cmp_rgb == 0x000000 {
                p.accent
            } else {
                p.card_border
            },
            235,
        );
        hits.push((blk_rc, ColorInspectorAction::SelectCompareRgb(0x000000)));

        let wht_rc = RECT {
            left: blk_rc.left - ctx.dip(4) - sw_sz,
            top: sw_y,
            right: blk_rc.left - ctx.dip(4),
            bottom: sw_y + sw_sz,
        };
        canvas.rounded_bordered_alpha(
            wht_rc,
            ctx.dip(5),
            0xFFFFFF,
            255,
            if cmp_rgb == 0xFFFFFF {
                p.accent
            } else {
                p.card_border
            },
            235,
        );
        hits.push((wht_rc, ColorInspectorAction::SelectCompareRgb(0xFFFFFF)));
    }
    y += cmp_card_h + ctx.dip(10);

    // 6. Bottom Action Bar: Paste HEX | Copy OKLCH | Edit/Save
    let btn_h = ctx.dip(28);
    if y + btn_h > 0 && y < clip_bottom {
        if is_editing {
            let third_w = ((w - m * 2 - ctx.dip(12)) / 3).max(60);
            let save_rc = RECT {
                left: m,
                top: y,
                right: m + third_w,
                bottom: y + btn_h,
            };
            canvas.rounded_rect_alpha(save_rc, ctx.dip(7), active_rgb, 255);
            canvas.text_centered(
                ctx.fonts.label,
                contrast_ink(active_rgb),
                save_rc,
                "Save Color",
            );
            hits.push((save_rc, ColorInspectorAction::SaveEditedColor));

            let pick_rc = RECT {
                left: save_rc.right + ctx.dip(6),
                top: y,
                right: save_rc.right + ctx.dip(6) + third_w,
                bottom: y + btn_h,
            };
            canvas.rounded_bordered_alpha(
                pick_rc,
                ctx.dip(7),
                p.card_well,
                235,
                p.card_border,
                195,
            );
            canvas.text_centered(ctx.fonts.small, p.fg, pick_rc, "Pick Again");
            hits.push((pick_rc, ColorInspectorAction::PickEditColor));

            let cancel_rc = RECT {
                left: pick_rc.right + ctx.dip(6),
                top: y,
                right: w - m,
                bottom: y + btn_h,
            };
            canvas.rounded_bordered_alpha(
                cancel_rc,
                ctx.dip(7),
                p.card_well,
                235,
                p.card_border,
                195,
            );
            canvas.text_centered(ctx.fonts.small, p.muted, cancel_rc, "Cancel");
            hits.push((cancel_rc, ColorInspectorAction::CancelEditColor));
        } else {
            let paste_w = ((w - m * 2) * 42 / 100).max(90);
            let oklch_w = ((w - m * 2) * 28 / 100).max(74);
            let paste_rc = RECT {
                left: m,
                top: y,
                right: m + paste_w,
                bottom: y + btn_h,
            };
            canvas.rounded_rect_alpha(paste_rc, ctx.dip(7), active_rgb, 255);
            canvas.text_centered(
                ctx.fonts.label,
                contrast_ink(active_rgb),
                paste_rc,
                "Paste HEX",
            );
            hits.push((paste_rc, ColorInspectorAction::PasteText(hex_str)));

            let ok_rc = RECT {
                left: paste_rc.right + ctx.dip(6),
                top: y,
                right: paste_rc.right + ctx.dip(6) + oklch_w,
                bottom: y + btn_h,
            };
            canvas.rounded_bordered_alpha(ok_rc, ctx.dip(7), p.card_well, 235, p.card_border, 195);
            canvas.text_centered(ctx.fonts.small, p.fg, ok_rc, "Pick Color");
            hits.push((ok_rc, ColorInspectorAction::PickEditColor));

            let edit_rc = RECT {
                left: ok_rc.right + ctx.dip(6),
                top: y,
                right: w - m - ctx.dip(48),
                bottom: y + btn_h,
            };
            canvas.rounded_bordered_alpha(
                edit_rc,
                ctx.dip(7),
                p.card_well,
                235,
                p.card_border,
                195,
            );
            canvas.text_centered(ctx.fonts.small, p.fg, edit_rc, "Adjust");
            hits.push((edit_rc, ColorInspectorAction::StartInlineAdjust));

            let raw_rc = RECT {
                left: edit_rc.right + ctx.dip(6),
                top: y,
                right: w - m,
                bottom: y + btn_h,
            };
            canvas.rounded_bordered_alpha(raw_rc, ctx.dip(7), p.card_well, 235, p.card_border, 195);
            canvas.text_centered(ctx.fonts.micro, p.muted, raw_rc, "Raw");
            hits.push((raw_rc, ColorInspectorAction::SwitchRawEdit));
        }
    }
    let content_h = (y + scroll) + btn_h + ctx.dip(10);
    *ctx.color_inspector_hits.borrow_mut() = hits;
    ctx.preview
        .max_scroll_px
        .set((content_h - viewport_h).max(0));
}

fn next_compare_preset_rgb(current: u32) -> u32 {
    const PRESETS: [u32; 4] = [0xFFFFFF, 0x0F1117, 0x1E293B, 0xF8FAFC];
    let pos = PRESETS.iter().position(|&c| c == current).unwrap_or(0);
    PRESETS[(pos + 1) % PRESETS.len()]
}

pub(crate) fn copy_color_string_to_clipboard(hwnd: HWND, text: &str) -> bool {
    crate::win_clipboard::write_unicode(hwnd, text)
}

pub(crate) fn apply_color_slider_x(ctx: &mut WindowCtx, ch: u8, srect: RECT, x: i32) {
    let w = (srect.right - srect.left).max(1) as f64;
    let t = ((x - srect.left) as f64 / w).clamp(0.0, 1.0);
    let base_rgb = ctx
        .color_edit_rgb
        .or_else(|| clipvaz_core::color::parse_any_color_rgb(&ctx.preview.text))
        .unwrap_or(0x2563EB);
    let (h0, s0, l0) = rgb_to_hsl_tuple(base_rgb);
    let (mut h, mut s, mut l) =
        ctx.color_edit_hsl
            .unwrap_or((f64::from(h0), f64::from(s0) / 100.0, f64::from(l0) / 100.0));
    match ch {
        0 => h = t * 359.0,
        1 => s = t,
        _ => l = t,
    }
    ctx.color_edit_hsl = Some((h, s, l));
    ctx.color_edit_clip_id = ctx.preview.clip_id;
    ctx.color_edit_rgb = Some(clipvaz_core::color::hsl_to_rgb_u32(h, s, l));
}

pub(crate) fn handle_color_inspector_action(
    cell: &RefCell<WindowCtx>,
    preview_hwnd: HWND,
    action: crate::popup::ColorInspectorAction,
) {
    use crate::popup::ColorInspectorAction;
    match action {
        ColorInspectorAction::StartInlineAdjust => {
            if let Ok(mut ctx) = cell.try_borrow_mut() {
                let base = ctx
                    .color_edit_rgb
                    .or_else(|| clipvaz_core::color::parse_any_color_rgb(&ctx.preview.text))
                    .unwrap_or(0x2563EB);
                let (h, s, l) = rgb_to_hsl_tuple(base);
                ctx.color_edit_clip_id = ctx.preview.clip_id;
                ctx.color_edit_rgb = Some(base);
                ctx.color_edit_hsl =
                    Some((f64::from(h), f64::from(s) / 100.0, f64::from(l) / 100.0));
                unsafe { InvalidateRect(preview_hwnd, null_mut(), 0) };
            }
        }
        ColorInspectorAction::CopyText(text) => {
            if copy_color_string_to_clipboard(preview_hwnd, &text)
                && let Ok(mut ctx) = cell.try_borrow_mut()
            {
                ctx.state.notice = Some(format!("Copied {text}"));
                ctx.invalidate();
            }
        }
        ColorInspectorAction::PasteText(text) => {
            crate::popup_menus::paste_text_reentrant_safe(cell, text);
        }
        ColorInspectorAction::SelectCompareRgb(rgb) => {
            if let Ok(mut ctx) = cell.try_borrow_mut() {
                ctx.color_compare_rgb = Some(rgb);
                unsafe { InvalidateRect(preview_hwnd, null_mut(), 0) };
            }
        }
        ColorInspectorAction::SwapCompare => {
            if let Ok(mut ctx) = cell.try_borrow_mut() {
                ctx.color_compare_swapped = !ctx.color_compare_swapped;
                unsafe { InvalidateRect(preview_hwnd, null_mut(), 0) };
            }
        }
        ColorInspectorAction::PickCompareColor => {
            if let Ok(mut ctx) = cell.try_borrow_mut() {
                let cur = ctx.color_compare_rgb.unwrap_or(0xFFFFFF);
                ctx.color_compare_rgb = Some(next_compare_preset_rgb(cur));
                unsafe { InvalidateRect(preview_hwnd, null_mut(), 0) };
            }
        }
        ColorInspectorAction::PickEditColor => {
            handle_color_inspector_action(
                cell,
                preview_hwnd,
                ColorInspectorAction::StartInlineAdjust,
            );
        }
        ColorInspectorAction::SaveEditedColor => {
            if let Ok(mut ctx) = cell.try_borrow_mut()
                && let (Some(clip_id), Some(rgb)) = (ctx.color_edit_clip_id, ctx.color_edit_rgb)
            {
                let hex = format!(
                    "#{:02X}{:02X}{:02X}",
                    (rgb >> 16) & 0xFF,
                    (rgb >> 8) & 0xFF,
                    rgb & 0xFF
                );
                let save_res = match ctx.client.as_mut() {
                    Some(c) => c
                        .update_clip_body(clip_id, hex.clone())
                        .map_err(|e| format!("{e:?}")),
                    None => Err("Disconnected from daemon".to_owned()),
                };
                match save_res {
                    Ok(_) => {
                        ctx.preview.text = hex.clone();
                        ctx.preview.rich =
                            clipvaz_core::rich_preview::build_rich_preview(&hex, None, false)
                                .map(|d| (clip_id, d));
                        ctx.color_edit_rgb = None;
                        ctx.color_edit_hsl = None;
                        ctx.color_edit_clip_id = None;
                        ctx.refresh_query();
                        ctx.state.notice = Some(format!("Saved {hex}"));
                    }
                    Err(err) => {
                        ctx.state.notice = Some(format!("Failed to save color: {err}"));
                    }
                }
                ctx.invalidate();
                unsafe { InvalidateRect(preview_hwnd, null_mut(), 0) };
            }
        }
        ColorInspectorAction::CancelEditColor => {
            if let Ok(mut ctx) = cell.try_borrow_mut() {
                ctx.color_edit_rgb = None;
                ctx.color_edit_hsl = None;
                ctx.color_edit_clip_id = None;
                ctx.state.notice = None;
                ctx.invalidate();
                unsafe { InvalidateRect(preview_hwnd, null_mut(), 0) };
            }
        }
        ColorInspectorAction::SetHarmonyScheme(scheme) => {
            if let Ok(mut ctx) = cell.try_borrow_mut() {
                ctx.color_harmony_scheme = scheme;
                ctx.invalidate();
                unsafe { InvalidateRect(preview_hwnd, null_mut(), 0) };
            }
        }
        ColorInspectorAction::SwitchRawEdit => {
            let edit_opt = if let Ok(mut ctx) = cell.try_borrow_mut() {
                ctx.preview.render_mode = false;
                if !ctx.preview_edit_hwnd.is_null() {
                    Some(ctx.preview_edit_hwnd)
                } else {
                    None
                }
            } else {
                None
            };
            if let Some(edit_hwnd) = edit_opt {
                unsafe {
                    windows_sys::Win32::UI::WindowsAndMessaging::ShowWindow(
                        edit_hwnd,
                        windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOW,
                    );
                    windows_sys::Win32::UI::Input::KeyboardAndMouse::SetFocus(edit_hwnd);
                    InvalidateRect(edit_hwnd, null_mut(), 1);
                    InvalidateRect(preview_hwnd, null_mut(), 0);
                }
            }
        }
    }
}

/// Pure DIP height calculation mirroring `paint_link_preview_card` so URL preview panels
/// auto-fit tightly with zero trailing blank space whether OG banner is loaded, loading, or absent.
pub(crate) fn compute_link_preview_content_height_dip(
    width_dip: i32,
    has_threat_banner: bool,
    og_banner_dims: Option<(u32, u32)>,
    is_loading: bool,
    has_desc: bool,
) -> i32 {
    let mut h = 10; // top pad
    if has_threat_banner {
        h += 40 + 8;
    }
    if let Some((iw, ih)) = og_banner_dims
        && iw > 0
        && ih > 0
    {
        let avail_w = (width_dip - 24).max(120) as u64;
        let banner_h = ((avail_w * ih as u64) / iw as u64).clamp(88, 176) as i32;
        h += banner_h + 10;
    } else if is_loading {
        h += 76 + 10;
    }
    h += if has_desc { 118 } else { 78 };
    h += 10; // gap before action bar
    h += 28 + 12; // action bar + bottom pad
    h + crate::popup::PREVIEW_FOOTER_DIP
}

pub(crate) fn paint_link_preview_card(
    canvas: &mut Canvas,
    ctx: &WindowCtx,
    w: i32,
    content_top: i32,
    footer_top: i32,
) {
    use crate::popup::{LinkCardAction, LinkPreviewState};

    let raw_url = ctx.preview.text.trim();
    let safety = clipvaz_core::link_safety::assess_link_safety(raw_url, Some(&ctx.threat_feeds));
    let clean_url = clipvaz_core::smart_content::apply_transform(
        raw_url,
        clipvaz_core::smart_content::TransformOp::StripUrlTracking,
    )
    .unwrap_or_else(|_| raw_url.to_owned());
    let host = clipvaz_core::link_preview::extract_host(raw_url);
    let state = ctx.link_preview_cache.get(raw_url);

    let p = ctx.palette;
    let m = ctx.dip(12);
    let clip_bottom = footer_top - 1;
    let viewport_h = (footer_top - content_top - ctx.dip(4)).max(16);
    let scroll = ctx.preview.scroll_px.max(0);
    let mut y = content_top + ctx.dip(10) - scroll;
    let mut hits: Vec<(RECT, LinkCardAction)> = Vec::new();
    canvas.set_clip_y(content_top, clip_bottom);

    // 0. Red / Amber Threat Warning Banner (2-Layer Local Heuristics + Offline OpenPhish/URLhaus)
    if let Some(reason) = safety.primary_reason {
        let is_danger = safety.level == clipvaz_core::link_safety::LinkRiskLevel::Danger;
        let warn_col = if is_danger { 0xEF4444u32 } else { 0xF59E0Bu32 };
        let banner_h = ctx.dip(40);
        let wrc = RECT {
            left: m,
            top: y,
            right: w - m,
            bottom: y + banner_h,
        };
        if wrc.bottom > content_top && wrc.top < clip_bottom {
            canvas.rounded_bordered_alpha(wrc, ctx.dip(7), warn_col, 38, warn_col, 220);
            let hdr = if is_danger {
                "High Risk Link — Preview Blocked"
            } else {
                "Caution"
            };
            canvas.text(
                ctx.fonts.small,
                warn_col,
                RECT {
                    left: wrc.left + ctx.dip(10),
                    top: wrc.top + ctx.dip(5),
                    right: wrc.right - ctx.dip(8),
                    bottom: wrc.top + ctx.dip(20),
                },
                hdr,
            );
            canvas.text(
                ctx.fonts.micro,
                p.fg,
                RECT {
                    left: wrc.left + ctx.dip(10),
                    top: wrc.top + ctx.dip(21),
                    right: wrc.right - ctx.dip(8),
                    bottom: wrc.bottom - ctx.dip(4),
                },
                reason,
            );
        }
        y += banner_h + ctx.dip(8);
    }

    let (site_name, title, desc, accent_col, og_img, is_loading) = match state {
        Some(LinkPreviewState::Loaded(fetched)) => (
            if fetched.meta.site_name.trim().is_empty() {
                host.as_str()
            } else {
                fetched.meta.site_name.as_str()
            },
            if fetched.meta.title.trim().is_empty() {
                host.as_str()
            } else {
                fetched.meta.title.as_str()
            },
            fetched.meta.description.as_str(),
            fetched.meta.theme_color.unwrap_or(p.accent),
            fetched.image_bgra.as_ref(),
            false,
        ),
        Some(LinkPreviewState::Loading) => (
            host.as_str(),
            "Loading link preview…",
            "Fetching OpenGraph title, description & preview image…",
            p.accent,
            None,
            true,
        ),
        _ => (
            host.as_str(),
            host.as_str(),
            "Link preview unavailable",
            p.accent,
            None,
            false,
        ),
    };

    // 1. OG Hero Image Banner (if loaded) or sleek loading card
    if let Some((iw, ih, bgra)) = og_img
        && *iw > 0
        && *ih > 0
    {
        let avail_w = (w - m * 2).max(120);
        let banner_h = ((avail_w as u64 * *ih as u64) / (*iw as u64).max(1))
            .clamp(ctx.dip(88) as u64, ctx.dip(176) as u64) as i32;
        let brc = RECT {
            left: m,
            top: y,
            right: w - m,
            bottom: y + banner_h,
        };
        if brc.bottom > content_top && brc.top < clip_bottom {
            canvas.rounded_bordered_alpha(brc, ctx.dip(9), p.card_well, 240, p.card_border, 200);
            canvas.blit_bgra_rounded(brc, ctx.dip(8), *iw, *ih, bgra);
            hits.push((brc, LinkCardAction::OpenUrl(raw_url.to_owned())));
        }
        y += banner_h + ctx.dip(10);
    } else if is_loading {
        let sk_h = ctx.dip(76);
        let sk_rc = RECT {
            left: m,
            top: y,
            right: w - m,
            bottom: y + sk_h,
        };
        if sk_rc.bottom > content_top && sk_rc.top < clip_bottom {
            canvas.rounded_bordered_alpha(sk_rc, ctx.dip(9), p.card_well, 220, p.card_border, 180);
            canvas.text_centered(
                ctx.fonts.small,
                p.muted,
                sk_rc,
                "Fetching OpenGraph preview…",
            );
        }
        y += sk_h + ctx.dip(10);
    }

    // 2. Rich Embed Metadata Card (left accent bar + site name + title + description + URL)
    let has_desc = !desc.is_empty();
    let card_h = ctx.dip(if has_desc { 118 } else { 78 });
    let card_rc = RECT {
        left: m,
        top: y,
        right: w - m,
        bottom: y + card_h,
    };
    if card_rc.bottom > content_top && card_rc.top < clip_bottom {
        canvas.rounded_bordered_alpha(card_rc, ctx.dip(8), p.card_well, 235, p.card_border, 195);
        canvas.fill_rect_alpha(
            RECT {
                left: card_rc.left + 1,
                top: card_rc.top + ctx.dip(6),
                right: card_rc.left + ctx.dip(4),
                bottom: card_rc.bottom - ctx.dip(6),
            },
            accent_col,
            245,
        );
        let tx = card_rc.left + ctx.dip(12);
        let tr = card_rc.right - ctx.dip(10);
        canvas.text(
            ctx.fonts.micro,
            accent_col,
            RECT {
                left: tx,
                top: card_rc.top + ctx.dip(7),
                right: tr,
                bottom: card_rc.top + ctx.dip(22),
            },
            site_name,
        );
        // Skip duplicate domain title when OG metadata did not return a distinct page title.
        if title != site_name {
            canvas.text_wrapped(
                ctx.fonts.label,
                p.fg,
                RECT {
                    left: tx,
                    top: card_rc.top + ctx.dip(23),
                    right: tr,
                    bottom: card_rc.top + ctx.dip(57),
                },
                title,
            );
        }
        if has_desc {
            let desc_top = if title == site_name {
                card_rc.top + ctx.dip(28)
            } else {
                card_rc.top + ctx.dip(58)
            };
            canvas.text_wrapped(
                ctx.fonts.micro,
                p.secondary,
                RECT {
                    left: tx,
                    top: desc_top,
                    right: tr,
                    bottom: card_rc.bottom - ctx.dip(22),
                },
                desc,
            );
        }
        canvas.text(
            ctx.fonts.micro,
            p.muted,
            RECT {
                left: tx,
                top: card_rc.bottom - ctx.dip(20),
                right: tr,
                bottom: card_rc.bottom - ctx.dip(5),
            },
            &clean_url,
        );
        hits.push((card_rc, LinkCardAction::OpenUrl(raw_url.to_owned())));
    }
    y += card_h + ctx.dip(10);

    // 3. Action Bar: Open Link | Copy Clean URL | Copy MD
    let btn_h = ctx.dip(28);
    if y + btn_h > content_top && y < clip_bottom {
        let open_w = ((w - m * 2) * 38 / 100).max(88);
        let clean_w = ((w - m * 2) * 34 / 100).max(86);
        let open_rc = RECT {
            left: m,
            top: y,
            right: m + open_w,
            bottom: y + btn_h,
        };
        let is_danger = safety.level == clipvaz_core::link_safety::LinkRiskLevel::Danger;
        let open_bg = if is_danger { 0xDC2626u32 } else { accent_col };
        let open_lbl = if is_danger {
            "Open Anyway"
        } else {
            "Open Link"
        };
        canvas.rounded_rect_alpha(open_rc, ctx.dip(7), open_bg, 255);
        canvas.text_centered(ctx.fonts.label, contrast_ink(open_bg), open_rc, open_lbl);
        hits.push((open_rc, LinkCardAction::OpenUrl(raw_url.to_owned())));

        let clean_rc = RECT {
            left: open_rc.right + ctx.dip(6),
            top: y,
            right: open_rc.right + ctx.dip(6) + clean_w,
            bottom: y + btn_h,
        };
        let copy_lbl = if clean_url != raw_url {
            "Copy Clean"
        } else {
            "Copy Link"
        };
        canvas.rounded_bordered_alpha(clean_rc, ctx.dip(7), p.card_well, 235, p.card_border, 195);
        canvas.text_centered(ctx.fonts.small, p.fg, clean_rc, copy_lbl);
        hits.push((clean_rc, LinkCardAction::CopyText(clean_url.clone())));

        let md_rc = RECT {
            left: clean_rc.right + ctx.dip(6),
            top: y,
            right: w - m,
            bottom: y + btn_h,
        };
        canvas.rounded_bordered_alpha(md_rc, ctx.dip(7), p.card_well, 235, p.card_border, 195);
        canvas.text_centered(ctx.fonts.small, p.fg, md_rc, "Copy MD");
        let md_link = format!("[{title}]({clean_url})");
        hits.push((md_rc, LinkCardAction::CopyText(md_link)));
    }

    canvas.clear_clip_y();
    let content_h = (y + scroll - content_top) + btn_h + ctx.dip(10);
    *ctx.link_card_hits.borrow_mut() = hits;
    ctx.preview
        .max_scroll_px
        .set((content_h - viewport_h).max(0));
}

pub(crate) fn handle_link_card_action(
    cell: &RefCell<WindowCtx>,
    preview_hwnd: HWND,
    action: crate::popup::LinkCardAction,
) {
    use crate::popup::LinkCardAction;
    match action {
        LinkCardAction::OpenUrl(url) => {
            use std::ffi::OsStr;
            use std::os::windows::ffi::OsStrExt;
            let wurl: Vec<u16> = OsStr::new(&url)
                .encode_wide()
                .chain(std::iter::once(0))
                .collect();
            let wopen: Vec<u16> = OsStr::new("open")
                .encode_wide()
                .chain(std::iter::once(0))
                .collect();
            unsafe {
                windows_sys::Win32::UI::Shell::ShellExecuteW(
                    null_mut(),
                    wopen.as_ptr(),
                    wurl.as_ptr(),
                    std::ptr::null(),
                    std::ptr::null(),
                    windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL,
                );
            }
        }
        LinkCardAction::CopyText(text) => {
            if copy_color_string_to_clipboard(preview_hwnd, &text)
                && let Ok(mut ctx) = cell.try_borrow_mut()
            {
                ctx.state.notice = Some("Copied link".to_owned());
                ctx.invalidate();
            }
        }
    }
}

/// Sensitive Safe Blurred Hero (never exposes Grab Chips or AI; supports 5s reveal & Copy Masked).
pub(crate) fn paint_sensitive_safe_hero(
    canvas: &mut Canvas,
    ctx: &WindowCtx,
    w: i32,
    footer_top: i32,
    h: i32,
) {
    let p = ctx.palette;
    let m = ctx.dip(12);
    let cid = ctx.preview.clip_id.unwrap_or(0);
    let rem_secs = ctx.sensitive_reveal_remaining_secs();
    let is_revealed = rem_secs.is_some();

    let badge_rc = RECT {
        left: m,
        top: m,
        right: m + ctx.dip(148),
        bottom: m + ctx.dip(22),
    };
    canvas.rounded_bordered_alpha(badge_rc, ctx.dip(6), 0xf59e0b, 34, 0xf59e0b, 125);
    let badge_txt = if let Some(s) = rem_secs {
        format!("Visible · {s}s")
    } else {
        "Private Item".to_owned()
    };
    canvas.text_centered(ctx.fonts.micro, 0xfbbf24, badge_rc, &badge_txt);

    let card_rc = RECT {
        left: m,
        top: badge_rc.bottom + ctx.dip(10),
        right: w - m,
        bottom: footer_top - ctx.dip(44),
    };
    canvas.rounded_bordered_alpha(card_rc, ctx.dip(8), p.card_bg, 220, p.card_border, 200);
    if is_revealed {
        let snippet: String = ctx.preview.text.chars().take(180).collect();
        canvas.text(
            ctx.fonts.small,
            p.fg,
            RECT {
                left: card_rc.left + ctx.dip(10),
                top: card_rc.top + ctx.dip(8),
                right: card_rc.right - ctx.dip(10),
                bottom: card_rc.bottom - ctx.dip(8),
            },
            &snippet,
        );
    } else {
        let mid_y = (card_rc.top + card_rc.bottom) / 2;
        canvas.text_centered(
            ctx.fonts.label,
            p.muted,
            RECT {
                left: card_rc.left + ctx.dip(10),
                top: (mid_y - ctx.dip(22)).max(card_rc.top + ctx.dip(6)),
                right: card_rc.right - ctx.dip(10),
                bottom: mid_y + ctx.dip(2),
            },
            "••••••••••••••••••••••••",
        );
        canvas.text_centered(
            ctx.fonts.micro,
            p.subtle,
            RECT {
                left: card_rc.left + ctx.dip(10),
                top: mid_y + ctx.dip(2),
                right: card_rc.right - ctx.dip(10),
                bottom: (mid_y + ctx.dip(22)).min(card_rc.bottom - ctx.dip(6)),
            },
            "Hidden for your privacy",
        );
    }

    let btn_y = footer_top - ctx.dip(34);
    let btn_h = ctx.dip(24);
    let half_w = (w - m * 2 - ctx.dip(8)) / 2;
    let reveal_rc = RECT {
        left: m,
        top: btn_y,
        right: m + half_w,
        bottom: btn_y + btn_h,
    };
    let mask_rc = RECT {
        left: reveal_rc.right + ctx.dip(8),
        top: btn_y,
        right: w - m,
        bottom: btn_y + btn_h,
    };
    canvas.rounded_bordered_alpha(reveal_rc, ctx.dip(6), p.accent, 38, p.accent, 125);
    canvas.text_centered(
        ctx.fonts.micro,
        p.fg,
        reveal_rc,
        if is_revealed { "Hide Now" } else { "Show (5s)" },
    );
    let copied_mask = ctx.is_card_copied("sens_mask");
    canvas.rounded_bordered_alpha(
        mask_rc,
        ctx.dip(6),
        if copied_mask { 0x10b981 } else { p.card_bg },
        if copied_mask { 44 } else { 220 },
        if copied_mask { 0x10b981 } else { p.card_border },
        if copied_mask { 145 } else { 210 },
    );
    canvas.text_centered(
        ctx.fonts.micro,
        if copied_mask { 0x34d399 } else { p.secondary },
        mask_rc,
        if copied_mask {
            "✓ Copied"
        } else {
            "Copy Masked"
        },
    );

    let mut hits = ctx.preview.card_hits.borrow_mut();
    hits.push((
        reveal_rc,
        crate::preview_cards::PreviewCardAction::SensitiveRevealToggle(cid),
    ));
    hits.push((
        mask_rc,
        crate::preview_cards::PreviewCardAction::SensitiveCopyMasked(cid),
    ));

    canvas.fill_rect_alpha(
        RECT {
            left: 0,
            top: footer_top,
            right: w,
            bottom: footer_top + 1,
        },
        p.glass_layer,
        24,
    );
    canvas.text(
        ctx.fonts.micro,
        p.subtle,
        RECT {
            left: m,
            top: footer_top,
            right: w - m,
            bottom: h,
        },
        "Hides automatically when you leave",
    );
}

/// Multi-Select Batch Inspector (Inline 2-Text Diff, 2-Color WCAG, Live Sum/Avg, Merge Paste).
pub(crate) fn paint_batch_inspector(
    canvas: &mut Canvas,
    ctx: &WindowCtx,
    w: i32,
    footer_top: i32,
    h: i32,
) {
    let p = ctx.palette;
    let m = ctx.dip(12);
    let selected_texts: Vec<&str> = ctx
        .state
        .multi_selected
        .iter()
        .filter_map(|&id| {
            ctx.state
                .items
                .iter()
                .find(|i| i.id == id && !i.is_sensitive)
                .map(|i| i.preview.as_str())
        })
        .collect();
    let count = ctx.state.multi_selected.len();

    let hdr = format!("{count} items selected");
    canvas.text(
        ctx.fonts.label,
        p.accent,
        RECT {
            left: m,
            top: m,
            right: w - m,
            bottom: m + ctx.dip(22),
        },
        &hdr,
    );

    let mut hits = ctx.preview.card_hits.borrow_mut();
    let content_top = m + ctx.dip(28);
    let content_bottom = footer_top - ctx.dip(36);

    if let Some(stats) = clipvaz_core::multi_select::compute_selection_stats(&selected_texts) {
        match stats {
            clipvaz_core::multi_select::SelectionStats::WcagContrast {
                ratio,
                grade,
                hex_a,
                hex_b,
            } => {
                let hero = RECT {
                    left: m,
                    top: content_top,
                    right: w - m,
                    bottom: content_top + ctx.dip(64),
                };
                canvas.rounded_bordered_alpha(hero, ctx.dip(8), p.card_bg, 220, p.accent, 130);
                let title = format!("Contrast {ratio:.1}:1 · {grade}");
                canvas.text_centered(
                    ctx.fonts.label,
                    p.fg,
                    RECT {
                        left: hero.left,
                        top: hero.top + ctx.dip(8),
                        right: hero.right,
                        bottom: hero.top + ctx.dip(34),
                    },
                    &title,
                );
                let sub = format!("{hex_a}  vs  {hex_b}");
                canvas.text_centered(
                    ctx.fonts.micro,
                    p.secondary,
                    RECT {
                        left: hero.left,
                        top: hero.top + ctx.dip(36),
                        right: hero.right,
                        bottom: hero.bottom - ctx.dip(6),
                    },
                    &sub,
                );
            }
            clipvaz_core::multi_select::SelectionStats::Numbers {
                count: n,
                sum,
                avg,
                currency_rp,
            } => {
                let sum_s = if currency_rp {
                    format!("Rp {:.0}", sum)
                } else {
                    format!("{sum:.2}")
                };
                let avg_s = if currency_rp {
                    format!("Rp {:.0}", avg)
                } else {
                    format!("{avg:.2}")
                };
                let sum_rc = RECT {
                    left: m,
                    top: content_top,
                    right: w - m,
                    bottom: content_top + ctx.dip(38),
                };
                let copied = ctx.is_card_copied("batch_sum");
                canvas.rounded_bordered_alpha(
                    sum_rc,
                    ctx.dip(6),
                    if copied { 0x10b981 } else { p.card_bg },
                    if copied { 42 } else { 220 },
                    if copied { 0x10b981 } else { p.card_border },
                    145,
                );
                let lbl = if copied {
                    "✓ Copied Sum".to_owned()
                } else {
                    format!("Sum ({n} items): {sum_s}  ·  Avg: {avg_s}")
                };
                canvas.text_centered(ctx.fonts.small, p.fg, sum_rc, &lbl);
                hits.push((
                    sum_rc,
                    crate::preview_cards::PreviewCardAction::CopyValue {
                        key: "batch_sum".to_owned(),
                        value: sum_s,
                    },
                ));
            }
        }
    } else if selected_texts.len() == 2 {
        let diff =
            crate::preview_cards::compute_bounded_line_diff(selected_texts[0], selected_texts[1]);
        let box_rc = RECT {
            left: m,
            top: content_top,
            right: w - m,
            bottom: content_bottom,
        };
        canvas.rounded_bordered_alpha(box_rc, ctx.dip(6), p.card_bg, 215, p.card_border, 190);
        let mut dy = box_rc.top + ctx.dip(6);
        let line_h = ctx.dip(16);
        for dl in &diff {
            if dy + line_h > box_rc.bottom - ctx.dip(4) {
                break;
            }
            let (prefix, txt, col) = match dl {
                crate::preview_cards::DiffLine::Same(s) => ("  ", s.as_str(), p.muted),
                crate::preview_cards::DiffLine::Removed(s) => ("- ", s.as_str(), 0xf87171),
                crate::preview_cards::DiffLine::Added(s) => ("+ ", s.as_str(), 0x34d399),
            };
            let line_str = format!("{prefix}{txt}");
            canvas.text(
                ctx.fonts.micro,
                col,
                RECT {
                    left: box_rc.left + ctx.dip(6),
                    top: dy,
                    right: box_rc.right - ctx.dip(6),
                    bottom: dy + line_h,
                },
                &line_str,
            );
            dy += line_h;
        }
    }

    let file_items: Vec<&str> = ctx
        .state
        .multi_selected
        .iter()
        .filter_map(|id| {
            ctx.state
                .items
                .iter()
                .find(|i| i.id == *id && !i.is_sensitive && i.kind == WireClipKind::FileList)
                .map(|i| i.preview.as_str())
        })
        .collect();
    let pdf_count = file_items
        .iter()
        .filter(|prev| {
            prev.lines()
                .next()
                .unwrap_or("")
                .trim()
                .to_ascii_lowercase()
                .ends_with(".pdf")
        })
        .count();
    if file_items.len() >= 2 {
        let sy = footer_top - ctx.dip(58);
        if pdf_count >= 2 {
            let half_w = ((w - m * 2 - ctx.dip(6)) / 2).max(60);
            let merge_pdf_rc = RECT {
                left: m,
                top: sy,
                right: m + half_w,
                bottom: sy + ctx.dip(22),
            };
            let zip_rc = RECT {
                left: merge_pdf_rc.right + ctx.dip(6),
                top: sy,
                right: w - m,
                bottom: sy + ctx.dip(22),
            };
            canvas.rounded_bordered_alpha(merge_pdf_rc, ctx.dip(5), p.card_bg, 230, p.accent, 145);
            canvas.text_centered(ctx.fonts.micro, p.fg, merge_pdf_rc, "Combine PDFs");
            canvas.rounded_bordered_alpha(zip_rc, ctx.dip(5), p.card_bg, 230, p.accent, 145);
            canvas.text_centered(ctx.fonts.micro, p.fg, zip_rc, "Create ZIP");
            hits.push((
                merge_pdf_rc,
                crate::preview_cards::PreviewCardAction::BatchConvert {
                    kind: clipvaz_protocol::WireConvertKind::PdfMerge,
                },
            ));
            hits.push((
                zip_rc,
                crate::preview_cards::PreviewCardAction::BatchConvert {
                    kind: clipvaz_protocol::WireConvertKind::ArchiveCreateZip,
                },
            ));
        } else {
            let zip_rc = RECT {
                left: m,
                top: sy,
                right: w - m,
                bottom: sy + ctx.dip(22),
            };
            canvas.rounded_bordered_alpha(zip_rc, ctx.dip(5), p.card_bg, 230, p.accent, 145);
            canvas.text_centered(
                ctx.fonts.micro,
                p.fg,
                zip_rc,
                &format!("Create ZIP ({} files)", file_items.len()),
            );
            hits.push((
                zip_rc,
                crate::preview_cards::PreviewCardAction::BatchConvert {
                    kind: clipvaz_protocol::WireConvertKind::ArchiveCreateZip,
                },
            ));
        }
    }

    let img_count = ctx
        .state
        .multi_selected
        .iter()
        .filter(|id| {
            ctx.state
                .items
                .iter()
                .any(|i| i.id == **id && !i.is_sensitive && i.kind == WireClipKind::Image)
        })
        .count();
    if (2..=4).contains(&img_count) {
        let half_w = ((w - m * 2 - ctx.dip(6)) / 2).max(60);
        let sy = footer_top - ctx.dip(58);
        let v_rc = RECT {
            left: m,
            top: sy,
            right: m + half_w,
            bottom: sy + ctx.dip(22),
        };
        let h_rc = RECT {
            left: v_rc.right + ctx.dip(6),
            top: sy,
            right: w - m,
            bottom: sy + ctx.dip(22),
        };
        canvas.rounded_bordered_alpha(v_rc, ctx.dip(5), p.card_bg, 230, p.accent, 145);
        canvas.text_centered(ctx.fonts.micro, p.fg, v_rc, "Stitch ↕ (Vertical)");
        canvas.rounded_bordered_alpha(h_rc, ctx.dip(5), p.card_bg, 230, p.accent, 145);
        canvas.text_centered(ctx.fonts.micro, p.fg, h_rc, "Stitch ↔ (Horizontal)");
        hits.push((
            v_rc,
            crate::preview_cards::PreviewCardAction::BatchStitchImages { vertical: true },
        ));
        hits.push((
            h_rc,
            crate::preview_cards::PreviewCardAction::BatchStitchImages { vertical: false },
        ));
    }

    let merge_rc = RECT {
        left: m,
        top: footer_top - ctx.dip(30),
        right: w - m,
        bottom: footer_top - ctx.dip(6),
    };
    canvas.rounded_bordered_alpha(merge_rc, ctx.dip(6), p.accent, 44, p.accent, 140);
    canvas.text_centered(
        ctx.fonts.micro,
        p.fg,
        merge_rc,
        &format!("Merge & Paste ({count} items) ↵"),
    );
    hits.push((
        merge_rc,
        crate::preview_cards::PreviewCardAction::BatchMergePaste,
    ));

    canvas.fill_rect_alpha(
        RECT {
            left: 0,
            top: footer_top,
            right: w,
            bottom: footer_top + 1,
        },
        p.glass_layer,
        24,
    );
    canvas.text(
        ctx.fonts.micro,
        p.subtle,
        RECT {
            left: m,
            top: footer_top,
            right: w - m,
            bottom: h,
        },
        "Ctrl+Click items to add or remove",
    );
}
