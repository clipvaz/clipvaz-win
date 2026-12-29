//! Single-Window In-Place Sub-View & Overlay Sheet renderer (`QrView`, `TemplateEditor`,
//! `Settings`, `ConfirmSheet`, `TemplateVarsSheet`) rendered directly inside
//! the main `clipvaz-ui` popup window with zero separate OS modal windows.

use windows_sys::Win32::Foundation::RECT;

use crate::popup::WindowCtx;
use crate::popup_paint::draw_label_with_chevron;
use crate::render::{Canvas, contrast_ink};
use crate::view_router::{ConfirmAction, OverlaySheet, Route};

/// Hit-test action for any clickable element inside an in-window Sub-View or Overlay Sheet.
#[derive(Debug, Clone)]
pub(crate) enum SubViewHit {
    Back,
    QrCopyImage,
    QrCopyPayload,
    QrSelectIndex(usize),
    LanExtendTtl,
    LanCommitItem(u64),
    LanCommitAll,
    LanDiscardItem(u64),
    TemplateOpenVarMenu,
    TemplateManageApps,
    TemplateSave,
    TemplateToggleGlobal,
    OcrTrimClean,
    OcrRevert,
    OcrSelectEngine,
    OcrPaste,
    OcrSaveAsClip,
    OcrCopyOnly,
    OcrGrabChip(String),
    PickSelectFormat(u8),
    PickCopy,
    PickPaste,
    PickAgain,
    SnipCopy,
    SnipPaste,
    SnipAgain,
    ConfirmAccept(ConfirmAction),
    ConfirmCancel(Option<String>),
    TemplateVarsNext,
    TemplateVarsCancel,
    TemplateVarPickOption(usize),
    ClipNoteSave,
    ClipNoteCancel,
    ConvertPromptToggleMode,
    ConvertPromptSubmit,
    ConvertPromptCancel,
    BackupPassSubmit,
    BackupPassCancel,
    SettingsToggleCapture,
    SettingsToggleAutostart,
    SettingsCycleHotkey,
    SettingsToggleLocale,
    SettingsCycleUiScale,
    SettingsScreenProtectionMenu,
    SettingsToggleSourceTitle,
    SettingsCycleTextRetention,
    SetTextRetentionDays(u32),
    SettingsCycleMediaRetention,
    SettingsCleanCache,
    SettingsManageWorkspaces,
    WorkspaceNameSave,
    WorkspaceNameCycleColor,
    WorkspaceNameCancel,
    RenameSessionSave,
    RenameSessionCancel,
    SettingsBackupMenu,
    SettingsRestoreMenu,
    SettingsCycleTransLang,
    SettingsSelectOcrEngine,
    SettingsFfmpegAddon,
    SettingsCycleImgDim,
    SettingsToggleHistorySort,
    SettingsCycleQuota,
    SettingsManagePrivacy,
    SettingsClearHistory,
    SettingsOpenOnboarding,
    OnboardingPrev,
    OnboardingNext,
    OnboardingSkip,
    OnboardingDone,
    OnboardingSeedSamples,
    OnboardingClearSamples,
    SettingsOpenPrivacyPolicy,
    SettingsOpenTerms,
    SettingsUpdateAction,
    SettingsToggleAutoUpdate,
    SettingsOpenReleasePage,
    LegalDocSwitch(clipvaz_core::legal::LegalDocKind),
    LegalDocCopyText,
}

fn wrap_text_lines(
    canvas: &Canvas,
    font: windows_sys::Win32::Graphics::Gdi::HFONT,
    text: &str,
    max_width_px: i32,
) -> Vec<String> {
    let mut lines = Vec::new();
    let mut cur = String::new();
    for word in text.split_whitespace() {
        let candidate = if cur.is_empty() {
            word.to_owned()
        } else {
            format!("{cur} {word}")
        };
        if !cur.is_empty() && canvas.measure_text_width(font, &candidate) > max_width_px {
            lines.push(std::mem::take(&mut cur));
            cur.push_str(word);
        } else {
            cur = candidate;
        }
    }
    if !cur.is_empty() {
        lines.push(cur);
    }
    lines
}

const HEADER_H_DIP: i32 = 38;
const FOOTER_H_DIP: i32 = 36;

/// Draws a QR matrix centered inside `qr_box` with a crisp 4-module white quiet zone.
fn paint_qr_matrix(
    canvas: &mut Canvas,
    matrix: &clipvaz_core::qr_encode::QrMatrix,
    qr_box: RECT,
    inner_pad: i32,
) {
    let box_sz = (qr_box.right - qr_box.left).min(qr_box.bottom - qr_box.top);
    let quiet = 4usize;
    let total_mods = matrix.size + quiet * 2;
    let mod_px = ((box_sz - inner_pad) / total_mods as i32).max(1);
    let draw_sz = mod_px * total_mods as i32;
    let ox = qr_box.left + (box_sz - draw_sz) / 2;
    let oy = qr_box.top + (box_sz - draw_sz) / 2;
    for my in 0..matrix.size {
        for mx in 0..matrix.size {
            if matrix.get(mx, my) {
                let px = ox + (mx + quiet) as i32 * mod_px;
                let py = oy + (my + quiet) as i32 * mod_px;
                canvas.fill_rect_alpha(
                    RECT {
                        left: px,
                        top: py,
                        right: px + mod_px,
                        bottom: py + mod_px,
                    },
                    0x0F1117,
                    255,
                );
            }
        }
    }
}

/// Paints the active non-`MainList` sub-view inside the main popup window and records hit rects.
pub(crate) fn paint_subview(
    canvas: &mut Canvas,
    ctx: &WindowCtx,
    width: i32,
    height: i32,
) -> Vec<(RECT, SubViewHit)> {
    let mut hits = Vec::new();
    let p = ctx.palette;
    let hdr_h = ctx.dip(HEADER_H_DIP);
    let foot_h = ctx.dip(FOOTER_H_DIP);
    let m = ctx.dip(12);

    let is_id = ctx.state.is_id();
    let title = match ctx.view_stack.current() {
        Route::MainList => return hits,
        Route::QrView(s) => s.title.as_str(),
        Route::TemplateEditor(s) => s.header_title.as_str(),
        Route::OcrView(_) => "Text from Image",
        Route::PickView(_) => "Color Picker",
        Route::SnipView(_) => "Screenshot Preview",
        Route::Settings => {
            if is_id {
                "Pengaturan"
            } else {
                "Settings"
            }
        }
        Route::Onboarding { step } => match step {
            0 => "Quick Setup · 1/3",
            1 => "Quick Setup · 2/3",
            _ => "Quick Setup · 3/3",
        },
        Route::LegalDoc(kind) => clipvaz_core::legal::legal_doc_title(*kind),
    };

    // 1. Consistent Header Chrome (`38 DIP`): ← Back | Title | Esc
    canvas.fill_rect_alpha(
        RECT {
            left: 0,
            top: 0,
            right: width,
            bottom: hdr_h,
        },
        p.card_well,
        150,
    );
    canvas.fill_rect_alpha(
        RECT {
            left: 0,
            top: hdr_h - 1,
            right: width,
            bottom: hdr_h,
        },
        p.hairline,
        190,
    );
    let is_onboarding = matches!(ctx.view_stack.current(), Route::Onboarding { .. });
    let title_left = if is_onboarding {
        m
    } else {
        let back_rc = RECT {
            left: m,
            top: ctx.dip(7),
            right: m + ctx.dip(if is_id { 72 } else { 58 }),
            bottom: hdr_h - ctx.dip(7),
        };
        canvas.rounded_bordered_alpha(back_rc, ctx.dip(6), p.bg, 220, p.card_border, 190);
        canvas.text_centered(
            ctx.fonts.small,
            p.fg,
            back_rc,
            if is_id { "← Kembali" } else { "← Back" },
        );
        hits.push((back_rc, SubViewHit::Back));
        back_rc.right + ctx.dip(10)
    };

    canvas.text(
        ctx.fonts.label,
        p.fg,
        RECT {
            left: title_left,
            top: ctx.dip(9),
            right: width - m - ctx.dip(36),
            bottom: hdr_h - ctx.dip(7),
        },
        title,
    );
    canvas.text_right(
        ctx.fonts.micro,
        p.muted,
        RECT {
            left: width - m - ctx.dip(36),
            top: ctx.dip(11),
            right: width - m,
            bottom: hdr_h - ctx.dip(8),
        },
        "Esc",
    );

    // 2. Sticky Footer Chrome (`36 DIP`)
    let foot_top = (height - foot_h).max(hdr_h + ctx.dip(40));
    canvas.fill_rect_alpha(
        RECT {
            left: 0,
            top: foot_top,
            right: width,
            bottom: height,
        },
        p.card_well,
        150,
    );
    canvas.fill_rect_alpha(
        RECT {
            left: 0,
            top: foot_top,
            right: width,
            bottom: foot_top + 1,
        },
        p.hairline,
        190,
    );

    let body_top = hdr_h + ctx.dip(10);
    let body_bot = foot_top - ctx.dip(8);

    match ctx.view_stack.current() {
        Route::MainList => {}
        Route::QrView(qr) => {
            if let Some(ref lan) = qr.lan_receive
                && let Some(active) = qr.active_item()
            {
                let gap = ctx.dip(14);
                let left_w = ((width - m * 2 - gap) * 40 / 100).clamp(ctx.dip(164), ctx.dip(224));
                let left_x = m;
                let right_x = left_x + left_w + gap;
                let right_w = (width - m - right_x).max(ctx.dip(150));

                // Left column: QR code, TTL countdown badge, Extend +5m, URL
                let qr_sz = left_w
                    .min(body_bot - body_top - ctx.dip(76))
                    .clamp(ctx.dip(116), ctx.dip(196));
                let qx = left_x + (left_w - qr_sz) / 2;
                let qy = body_top + ctx.dip(2);
                let qr_box = RECT {
                    left: qx,
                    top: qy,
                    right: qx + qr_sz,
                    bottom: qy + qr_sz,
                };
                canvas.rounded_bordered_alpha(
                    qr_box,
                    ctx.dip(10),
                    0xFFFFFF,
                    255,
                    p.card_border,
                    220,
                );
                paint_qr_matrix(canvas, &active.matrix, qr_box, ctx.dip(10));

                let now_ms = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_millis() as i64;
                let rem_secs = lan.expires_at_ms.map(|exp| ((exp - now_ms).max(0)) / 1_000);
                let is_exp = lan.expired || rem_secs == Some(0);
                let ttl_txt = if is_exp {
                    "Link expired".to_owned()
                } else if let Some(s) = rem_secs {
                    format!("Expires {:02}:{:02}", s / 60, s % 60)
                } else {
                    "Session active".to_owned()
                };
                let ttl_col = if is_exp || rem_secs.is_some_and(|s| s <= 30) {
                    0xEF4444
                } else {
                    p.accent
                };
                let ttl_rc = RECT {
                    left: left_x,
                    top: qr_box.bottom + ctx.dip(8),
                    right: left_x + left_w,
                    bottom: qr_box.bottom + ctx.dip(30),
                };
                canvas.rounded_bordered_alpha(ttl_rc, ctx.dip(6), ttl_col, 30, ttl_col, 130);
                canvas.text_centered(ctx.fonts.micro, ttl_col, ttl_rc, &ttl_txt);

                let ext_rc = RECT {
                    left: left_x,
                    top: ttl_rc.bottom + ctx.dip(6),
                    right: left_x + left_w,
                    bottom: ttl_rc.bottom + ctx.dip(28),
                };
                canvas.rounded_bordered_alpha(ext_rc, ctx.dip(6), p.bg, 220, p.card_border, 195);
                canvas.text_centered(ctx.fonts.micro, p.fg, ext_rc, "Extend +5m");
                hits.push((ext_rc, SubViewHit::LanExtendTtl));

                canvas.text_centered(
                    ctx.fonts.micro,
                    p.muted,
                    RECT {
                        left: left_x,
                        top: ext_rc.bottom + ctx.dip(4),
                        right: left_x + left_w,
                        bottom: (ext_rc.bottom + ctx.dip(20)).min(body_bot),
                    },
                    &active.payload,
                );

                // Right column: live upload progress + staged items list + Add All
                let pending_count = lan.received_items.iter().filter(|it| !it.committed).count();
                let hdr_rc = RECT {
                    left: right_x,
                    top: body_top,
                    right: right_x + right_w,
                    bottom: body_top + ctx.dip(22),
                };
                let hdr_title = format!("Received ({})", lan.received_items.len());
                canvas.text(ctx.fonts.label, p.fg, hdr_rc, &hdr_title);
                if pending_count >= 2 {
                    let all_w = ctx.dip(72);
                    let all_rc = RECT {
                        left: right_x + right_w - all_w,
                        top: body_top,
                        right: right_x + right_w,
                        bottom: body_top + ctx.dip(22),
                    };
                    canvas.rounded_bordered_alpha(all_rc, ctx.dip(6), p.accent, 34, p.accent, 170);
                    canvas.text_centered(ctx.fonts.micro, p.accent, all_rc, "Add All");
                    hits.push((all_rc, SubViewHit::LanCommitAll));
                }

                let mut cur_y = body_top + ctx.dip(28);
                if let Some(ref prog) = lan.active_upload {
                    let card_h = ctx.dip(42);
                    let prc = RECT {
                        left: right_x,
                        top: cur_y,
                        right: right_x + right_w,
                        bottom: cur_y + card_h,
                    };
                    canvas.rounded_bordered_alpha(prc, ctx.dip(8), p.accent, 24, p.accent, 145);
                    let total = prog.total_bytes.max(1);
                    let pct = ((prog.received_bytes.saturating_mul(100)) / total).min(100);
                    let lbl = format!("Uploading {} · {}%", prog.filename, pct);
                    canvas.text(
                        ctx.fonts.micro,
                        p.fg,
                        RECT {
                            left: prc.left + ctx.dip(10),
                            top: prc.top + ctx.dip(6),
                            right: prc.right - ctx.dip(10),
                            bottom: prc.top + ctx.dip(24),
                        },
                        &lbl,
                    );
                    let track = RECT {
                        left: prc.left + ctx.dip(10),
                        top: prc.bottom - ctx.dip(12),
                        right: prc.right - ctx.dip(10),
                        bottom: prc.bottom - ctx.dip(6),
                    };
                    canvas.rounded_rect_alpha(track, ctx.dip(3), p.card_border, 150);
                    let fill_w = ((track.right - track.left) as u64 * pct / 100) as i32;
                    if fill_w > 0 {
                        canvas.rounded_rect_alpha(
                            RECT {
                                right: (track.left + fill_w).min(track.right),
                                ..track
                            },
                            ctx.dip(3),
                            p.accent,
                            255,
                        );
                    }
                    cur_y += card_h + ctx.dip(8);
                }

                if lan.received_items.is_empty() {
                    let empty_rc = RECT {
                        left: right_x,
                        top: cur_y + ctx.dip(6),
                        right: right_x + right_w,
                        bottom: body_bot,
                    };
                    canvas.rounded_bordered_alpha(
                        empty_rc,
                        ctx.dip(8),
                        crate::render::Palette::field_bg(ctx.dark),
                        160,
                        p.card_border,
                        140,
                    );
                    canvas.text_wrapped(
                        ctx.fonts.small,
                        p.muted,
                        RECT {
                            left: empty_rc.left + ctx.dip(14),
                            top: empty_rc.top + ctx.dip(16),
                            right: empty_rc.right - ctx.dip(14),
                            bottom: empty_rc.bottom - ctx.dip(12),
                        },
                        "Waiting for items from your phone…\n\nSend multiple texts or files here. Items stay staged until you click Add to Clipboard.",
                    );
                } else {
                    let row_h = ctx.dip(48);
                    let row_gap = ctx.dip(6);
                    for item in lan.received_items.iter().rev() {
                        if cur_y + row_h > body_bot {
                            break;
                        }
                        let rc = RECT {
                            left: right_x,
                            top: cur_y,
                            right: right_x + right_w,
                            bottom: cur_y + row_h,
                        };
                        canvas.rounded_bordered_alpha(
                            rc,
                            ctx.dip(8),
                            crate::render::Palette::field_bg(ctx.dark),
                            215,
                            if item.committed {
                                0x22C55E
                            } else {
                                p.card_border
                            },
                            if item.committed { 150 } else { 170 },
                        );
                        let icon = match item.kind {
                            clipvaz_protocol::LanReceivedItemKind::File => "\u{E8A5}",
                            clipvaz_protocol::LanReceivedItemKind::Text => "\u{E8C4}",
                        };
                        canvas.text(
                            ctx.fonts.icon,
                            if item.committed { 0x22C55E } else { p.accent },
                            RECT {
                                left: rc.left + ctx.dip(8),
                                top: rc.top,
                                right: rc.left + ctx.dip(28),
                                bottom: rc.bottom,
                            },
                            icon,
                        );
                        let act_w = if item.committed {
                            ctx.dip(64)
                        } else {
                            ctx.dip(106)
                        };
                        let disc_w = if item.committed { 0 } else { ctx.dip(22) };
                        let btn_top = rc.top + ctx.dip(11);
                        let btn_bot = rc.bottom - ctx.dip(11);
                        let right_pad = ctx.dip(8);

                        if !item.committed {
                            let disc_rc = RECT {
                                left: rc.right - right_pad - disc_w,
                                top: btn_top,
                                right: rc.right - right_pad,
                                bottom: btn_bot,
                            };
                            canvas.text_centered(ctx.fonts.micro, p.muted, disc_rc, "×");
                            hits.push((disc_rc, SubViewHit::LanDiscardItem(item.item_id)));
                        }
                        let act_right = rc.right
                            - right_pad
                            - if item.committed {
                                0
                            } else {
                                disc_w + ctx.dip(4)
                            };
                        let act_rc = RECT {
                            left: act_right - act_w,
                            top: btn_top,
                            right: act_right,
                            bottom: btn_bot,
                        };
                        if item.committed {
                            canvas.rounded_bordered_alpha(
                                act_rc,
                                ctx.dip(5),
                                0x22C55E,
                                28,
                                0x22C55E,
                                140,
                            );
                            canvas.text_centered(ctx.fonts.micro, 0x22C55E, act_rc, "✓ Added");
                        } else {
                            canvas.rounded_rect_alpha(act_rc, ctx.dip(5), p.accent, 255);
                            canvas.text_centered(
                                ctx.fonts.micro,
                                contrast_ink(p.accent),
                                act_rc,
                                "Add to Clipboard",
                            );
                        }
                        hits.push((act_rc, SubViewHit::LanCommitItem(item.item_id)));

                        let text_left = rc.left + ctx.dip(30);
                        let text_right = (act_rc.left - ctx.dip(6)).max(text_left + ctx.dip(20));
                        canvas.text(
                            ctx.fonts.small,
                            p.fg,
                            RECT {
                                left: text_left,
                                top: rc.top + ctx.dip(6),
                                right: text_right,
                                bottom: rc.top + ctx.dip(24),
                            },
                            &item.label,
                        );
                        canvas.text(
                            ctx.fonts.micro,
                            p.secondary,
                            RECT {
                                left: text_left,
                                top: rc.top + ctx.dip(24),
                                right: text_right,
                                bottom: rc.bottom - ctx.dip(5),
                            },
                            &item.preview,
                        );
                        cur_y += row_h + row_gap;
                    }
                }
            } else if qr.is_multi() {
                // Spaced multi-QR grid: generous dark separation + 4-module white quiet zone per card
                // so phone cameras can isolate and scan each link effortlessly.
                let count = qr.items.len();
                let cols = if count >= 5 { 3 } else { 2 };
                let rows = count.div_ceil(cols);
                let gap_x = ctx.dip(28);
                let gap_y = ctx.dip(22);
                let label_h = ctx.dip(18);
                let sub_h = ctx.dip(22);
                let grid_top = body_top + ctx.dip(2);
                let grid_bot = body_bot - sub_h;
                let max_cell_w =
                    ((width - m * 2 - gap_x * (cols as i32 - 1)) / cols as i32).max(96);
                let max_cell_h = ((grid_bot - grid_top - gap_y * (rows as i32 - 1)) / rows as i32
                    - label_h)
                    .max(96);
                let qr_sz = max_cell_w.min(max_cell_h).clamp(96, 196);
                let total_grid_w = cols as i32 * qr_sz + (cols as i32 - 1) * gap_x;
                let total_grid_h = rows as i32 * (qr_sz + label_h) + (rows as i32 - 1) * gap_y;
                let start_x = (width - total_grid_w) / 2;
                let start_y = grid_top + ((grid_bot - grid_top - total_grid_h).max(0)) / 2;

                for (idx, item) in qr.items.iter().enumerate() {
                    let col = (idx % cols) as i32;
                    let row = (idx / cols) as i32;
                    let qx = start_x + col * (qr_sz + gap_x);
                    let qy = start_y + row * (qr_sz + label_h + gap_y);
                    let qr_box = RECT {
                        left: qx,
                        top: qy,
                        right: qx + qr_sz,
                        bottom: qy + qr_sz,
                    };
                    let selected = idx == qr.selected_idx;
                    let border_col = if selected { p.accent } else { p.card_border };
                    let border_alpha = if selected { 255 } else { 190 };
                    if selected {
                        canvas.rounded_bordered_alpha(
                            RECT {
                                left: qr_box.left - ctx.dip(3),
                                top: qr_box.top - ctx.dip(3),
                                right: qr_box.right + ctx.dip(3),
                                bottom: qr_box.bottom + ctx.dip(3),
                            },
                            ctx.dip(12),
                            p.accent,
                            44,
                            p.accent,
                            235,
                        );
                    }
                    canvas.rounded_bordered_alpha(
                        qr_box,
                        ctx.dip(9),
                        0xFFFFFF,
                        255,
                        border_col,
                        border_alpha,
                    );
                    paint_qr_matrix(canvas, &item.matrix, qr_box, ctx.dip(8));
                    let lbl_rc = RECT {
                        left: qx - ctx.dip(4),
                        top: qr_box.bottom + ctx.dip(3),
                        right: qx + qr_sz + ctx.dip(4),
                        bottom: qr_box.bottom + label_h,
                    };
                    canvas.text_centered(
                        ctx.fonts.micro,
                        if selected { p.fg } else { p.secondary },
                        lbl_rc,
                        &item.label,
                    );
                    hits.push((
                        RECT {
                            left: qr_box.left,
                            top: qr_box.top,
                            right: qr_box.right,
                            bottom: lbl_rc.bottom,
                        },
                        SubViewHit::QrSelectIndex(idx),
                    ));
                }

                canvas.text_centered(
                    ctx.fonts.micro,
                    p.muted,
                    RECT {
                        left: m,
                        top: body_bot - sub_h + ctx.dip(2),
                        right: width - m,
                        bottom: body_bot,
                    },
                    &qr.subtitle,
                );
            } else if let Some(active) = qr.active_item() {
                // Centered white quiet-zone single QR matrix
                let avail = (body_bot - body_top - ctx.dip(56))
                    .min(width - m * 4)
                    .clamp(110, 220);
                let qx = (width - avail) / 2;
                let qy = body_top + ctx.dip(4);
                let qr_box = RECT {
                    left: qx,
                    top: qy,
                    right: qx + avail,
                    bottom: qy + avail,
                };
                canvas.rounded_bordered_alpha(
                    qr_box,
                    ctx.dip(10),
                    0xFFFFFF,
                    255,
                    p.card_border,
                    220,
                );
                paint_qr_matrix(canvas, &active.matrix, qr_box, ctx.dip(12));
                let sub_y = qr_box.bottom + ctx.dip(8);
                canvas.text_centered(
                    ctx.fonts.small,
                    p.fg,
                    RECT {
                        left: m,
                        top: sub_y,
                        right: width - m,
                        bottom: sub_y + ctx.dip(18),
                    },
                    &qr.subtitle,
                );
                canvas.text_centered(
                    ctx.fonts.micro,
                    p.muted,
                    RECT {
                        left: m,
                        top: sub_y + ctx.dip(18),
                        right: width - m,
                        bottom: (sub_y + ctx.dip(36)).min(body_bot),
                    },
                    &active.payload,
                );
            }

            // Sticky footer buttons: Copy QR | Copy Link | Done/Stop (safe down to 320px Mini Mode)
            let btn_y = foot_top + ctx.dip(5);
            let btn_h = ctx.dip(26);
            let gap = ctx.dip(6);
            let done_lbl = if qr.is_lan_share { "Stop" } else { "Done" };
            let avail_w = (width - m * 2 - gap * 2).max(ctx.dip(180));
            let done_w = (avail_w * 26 / 100).clamp(ctx.dip(58), ctx.dip(84));
            let copy_qr_w = (avail_w * 38 / 100).clamp(ctx.dip(72), ctx.dip(102));
            let copy_txt_w = (avail_w - done_w - copy_qr_w).max(ctx.dip(62));

            let copy_qr_lbl = if qr.is_multi() {
                "Copy Image"
            } else {
                "Copy QR"
            };
            let copy_qr_rc = RECT {
                left: m,
                top: btn_y,
                right: m + copy_qr_w,
                bottom: btn_y + btn_h,
            };
            canvas.rounded_rect_alpha(copy_qr_rc, ctx.dip(6), p.accent, 255);
            canvas.text_centered(
                ctx.fonts.small,
                contrast_ink(p.accent),
                copy_qr_rc,
                copy_qr_lbl,
            );
            hits.push((copy_qr_rc, SubViewHit::QrCopyImage));

            let copy_txt_rc = RECT {
                left: copy_qr_rc.right + gap,
                top: btn_y,
                right: copy_qr_rc.right + gap + copy_txt_w,
                bottom: btn_y + btn_h,
            };
            canvas.rounded_bordered_alpha(copy_txt_rc, ctx.dip(6), p.bg, 220, p.card_border, 195);
            canvas.text_centered(ctx.fonts.small, p.fg, copy_txt_rc, "Copy Link");
            hits.push((copy_txt_rc, SubViewHit::QrCopyPayload));

            let done_rc = RECT {
                left: width - m - done_w,
                top: btn_y,
                right: width - m,
                bottom: btn_y + btn_h,
            };
            canvas.rounded_bordered_alpha(done_rc, ctx.dip(6), p.bg, 220, p.card_border, 195);
            canvas.text_centered(ctx.fonts.small, p.muted, done_rc, done_lbl);
            hits.push((done_rc, SubViewHit::Back));
        }
        Route::TemplateEditor(tf) => {
            let field_bg = crate::render::Palette::field_bg(ctx.dark);
            let field_border = crate::render::Palette::field_border(ctx.dark);
            canvas.text(
                ctx.fonts.label,
                p.secondary,
                RECT {
                    left: m,
                    top: body_top,
                    right: width - m,
                    bottom: body_top + ctx.dip(17),
                },
                "Title",
            );
            // Sleek Fluent rounded container behind opaque `FieldHost` -> `subview_title_hwnd`
            let title_box = RECT {
                left: m,
                top: body_top + ctx.dip(17),
                right: width - m,
                bottom: body_top + ctx.dip(47),
            };
            let title_focused = !ctx.subview_title_hwnd.is_null()
                && unsafe {
                    windows_sys::Win32::UI::Input::KeyboardAndMouse::GetFocus()
                        == ctx.subview_title_hwnd
                };
            canvas.rounded_bordered_alpha(
                title_box,
                ctx.dip(7),
                field_bg,
                255,
                if title_focused {
                    p.accent
                } else {
                    field_border
                },
                if title_focused { 220 } else { 190 },
            );

            let chip_y = body_top + ctx.dip(53);
            canvas.text(
                ctx.fonts.label,
                p.secondary,
                RECT {
                    left: m,
                    top: chip_y,
                    right: m + ctx.dip(40),
                    bottom: chip_y + ctx.dip(22),
                },
                "Body",
            );
            let var_w = ctx.dip(68);
            let var_rc = RECT {
                left: width - m - var_w,
                top: chip_y,
                right: width - m,
                bottom: chip_y + ctx.dip(21),
            };
            canvas.rounded_bordered_alpha(var_rc, ctx.dip(6), p.accent, 28, p.accent, 145);
            crate::popup_paint::draw_label_with_chevron(
                canvas, ctx, var_rc, p.accent, p.accent, "+ Var",
            );
            hits.push((var_rc, SubViewHit::TemplateOpenVarMenu));

            // Sleek Fluent rounded container behind opaque `FieldHost` -> `subview_body_hwnd`
            let by = body_top + ctx.dip(79);
            let body_box_bot = (body_bot - ctx.dip(24)).max(by + ctx.dip(56));
            let body_box = RECT {
                left: m,
                top: by,
                right: width - m,
                bottom: body_box_bot,
            };
            let body_focused = !ctx.subview_body_hwnd.is_null()
                && unsafe {
                    windows_sys::Win32::UI::Input::KeyboardAndMouse::GetFocus()
                        == ctx.subview_body_hwnd
                };
            canvas.rounded_bordered_alpha(
                body_box,
                ctx.dip(7),
                field_bg,
                255,
                if body_focused { p.accent } else { field_border },
                if body_focused { 220 } else { 190 },
            );

            // Live `@mention` autocomplete dropdown is hosted in `ctx.mention_popup`
            // (non-activating floating `WS_POPUP`) so it always stays visible above `subview_body_host`.
            let mention_y = body_box_bot + ctx.dip(5);
            // Live detected `{{mention}}` rich chips strip below the body editor
            if let Some(ref err) = tf.error {
                canvas.text(
                    ctx.fonts.micro,
                    0xEF4444,
                    RECT {
                        left: m,
                        top: mention_y,
                        right: width - m,
                        bottom: mention_y + ctx.dip(18),
                    },
                    err,
                );
            } else {
                let mut mx = m;
                let mh = ctx.dip(18);
                match clipvaz_core::template::parse_template(&tf.body) {
                    Ok(parsed) => {
                        let mut seen: Vec<String> = Vec::new();
                        let mut pills: Vec<(String, bool)> = Vec::new();
                        for tok in &parsed.tokens {
                            let (lbl, is_custom) = match tok {
                                clipvaz_core::template::TemplateToken::Date => {
                                    ("date".to_owned(), false)
                                }
                                clipvaz_core::template::TemplateToken::Time => {
                                    ("time".to_owned(), false)
                                }
                                clipvaz_core::template::TemplateToken::DateTime => {
                                    ("datetime".to_owned(), false)
                                }
                                clipvaz_core::template::TemplateToken::Day => {
                                    ("day".to_owned(), false)
                                }
                                clipvaz_core::template::TemplateToken::Iso => {
                                    ("iso".to_owned(), false)
                                }
                                clipvaz_core::template::TemplateToken::Unix => {
                                    ("unix".to_owned(), false)
                                }
                                clipvaz_core::template::TemplateToken::Uuid => {
                                    ("uuid".to_owned(), false)
                                }
                                clipvaz_core::template::TemplateToken::Clip => {
                                    ("clip".to_owned(), false)
                                }
                                clipvaz_core::template::TemplateToken::User => {
                                    ("user".to_owned(), false)
                                }
                                clipvaz_core::template::TemplateToken::Var(v) => (v.clone(), true),
                                clipvaz_core::template::TemplateToken::VarDefault {
                                    name, ..
                                }
                                | clipvaz_core::template::TemplateToken::Choice { name, .. }
                                | clipvaz_core::template::TemplateToken::MultiChoice {
                                    name, ..
                                } => (name.clone(), true),
                                clipvaz_core::template::TemplateToken::Literal(_) => continue,
                            };
                            if !seen.iter().any(|s| s == &lbl) {
                                seen.push(lbl.clone());
                                pills.push((lbl, is_custom));
                            }
                        }
                        if pills.is_empty() {
                            canvas.text(
                                ctx.fonts.micro,
                                p.subtle,
                                RECT {
                                    left: m,
                                    top: mention_y + ctx.dip(1),
                                    right: width - m,
                                    bottom: mention_y + mh,
                                },
                                "Type @ in Body to autofill or add a variable · or click + Var",
                            );
                        } else {
                            canvas.text(
                                ctx.fonts.micro,
                                p.muted,
                                RECT {
                                    left: mx,
                                    top: mention_y + ctx.dip(1),
                                    right: mx + ctx.dip(52),
                                    bottom: mention_y + mh,
                                },
                                "Variables:",
                            );
                            mx += ctx.dip(54);
                            for (lbl, is_custom) in pills {
                                let text = format!("{{{{{lbl}}}}}");
                                let pw = ctx.dip((text.chars().count() as i32 * 6 + 14).max(40));
                                if mx + pw > width - m {
                                    break;
                                }
                                let col = if is_custom { 0x10B981u32 } else { p.accent };
                                let prc = RECT {
                                    left: mx,
                                    top: mention_y,
                                    right: mx + pw,
                                    bottom: mention_y + mh,
                                };
                                canvas.rounded_bordered_alpha(prc, ctx.dip(9), col, 32, col, 150);
                                canvas.text_centered(ctx.fonts.micro, col, prc, &text);
                                mx += pw + ctx.dip(4);
                            }
                        }
                    }
                    Err(_) => {
                        let prc = RECT {
                            left: m,
                            top: mention_y,
                            right: (m + ctx.dip(156)).min(width - m),
                            bottom: mention_y + mh,
                        };
                        canvas.rounded_bordered_alpha(prc, ctx.dip(9), 0xEF4444, 30, 0xEF4444, 150);
                        canvas.text_centered(
                            ctx.fonts.micro,
                            0xEF4444,
                            prc,
                            "Check curly braces {{ }} around field names",
                        );
                    }
                }
            }
            let btn_y = foot_top + ctx.dip(5);
            let btn_h = ctx.dip(26);
            let cancel_rc = RECT {
                left: m,
                top: btn_y,
                right: m + ctx.dip(72),
                bottom: btn_y + btn_h,
            };
            canvas.rounded_bordered_alpha(cancel_rc, ctx.dip(6), p.bg, 220, p.card_border, 185);
            canvas.text_centered(ctx.fonts.small, p.muted, cancel_rc, "Cancel");
            hits.push((cancel_rc, SubViewHit::Back));

            let save_rc = RECT {
                left: width - m - ctx.dip(106),
                top: btn_y,
                right: width - m,
                bottom: btn_y + btn_h,
            };
            canvas.rounded_rect_alpha(save_rc, ctx.dip(6), p.accent, 255);
            canvas.text_centered(
                ctx.fonts.small,
                contrast_ink(p.accent),
                save_rc,
                "Save Template",
            );
            hits.push((save_rc, SubViewHit::TemplateSave));

            let apps_lbl = if tf.target_apps.is_empty() {
                "Apps: All".to_owned()
            } else if tf.target_apps.len() == 1 {
                "Apps: 1".to_owned()
            } else {
                format!("Apps: {}", tf.target_apps.len())
            };
            let apps_w = ctx.dip(78);
            let apps_rc = RECT {
                left: save_rc.left - ctx.dip(6) - apps_w,
                top: btn_y,
                right: save_rc.left - ctx.dip(6),
                bottom: btn_y + btn_h,
            };
            let apps_accent = !tf.target_apps.is_empty();
            canvas.rounded_bordered_alpha(
                apps_rc,
                ctx.dip(6),
                p.bg,
                225,
                if apps_accent { p.accent } else { p.card_border },
                200,
            );
            let apps_fg = if apps_accent { p.accent } else { p.fg };
            draw_label_with_chevron(
                canvas,
                ctx,
                apps_rc,
                apps_fg,
                if apps_accent { p.accent } else { p.muted },
                &apps_lbl,
            );
            hits.push((apps_rc, SubViewHit::TemplateManageApps));

            if ctx.workspaces.len() > 1 {
                let gw = ctx.dip(86);
                let glob_rc = RECT {
                    left: apps_rc.left - ctx.dip(6) - gw,
                    top: btn_y,
                    right: apps_rc.left - ctx.dip(6),
                    bottom: btn_y + btn_h,
                };
                if glob_rc.left > cancel_rc.right + ctx.dip(6) {
                    canvas.rounded_bordered_alpha(
                        glob_rc,
                        ctx.dip(6),
                        p.bg,
                        225,
                        if tf.is_global {
                            p.accent
                        } else {
                            p.card_border
                        },
                        200,
                    );
                    canvas.text_centered(
                        ctx.fonts.micro,
                        if tf.is_global { p.accent } else { p.fg },
                        glob_rc,
                        if tf.is_global {
                            "✓ All Profiles"
                        } else {
                            "All Profiles"
                        },
                    );
                    hits.push((glob_rc, SubViewHit::TemplateToggleGlobal));
                }
            }
        }
        Route::OcrView(ocr) => {
            let field_bg = crate::render::Palette::field_bg(ctx.dark);
            let field_border = crate::render::Palette::field_border(ctx.dark);
            let chars = ocr.text.chars().count();
            let words = ocr.text.split_whitespace().count();
            let stats_lbl = if ocr.loading {
                "Scanning image…".to_owned()
            } else if ocr.fallback_used {
                format!("{chars} chars · {words} words · Auto-upgraded")
            } else {
                format!("{chars} chars · {words} words")
            };

            // Top bar inside body: single Clean Up + Undo (always fits) | Mode dropdown
            let bar_h = ctx.dip(24);
            let bar_y = body_top;
            let eng_lbl = clipvaz_core::ocr_layout::OcrEngineMode::from_str_lossy(&ocr.engine_used)
                .short_label();
            let eng_w = ctx.dip(80);
            let eng_rc = RECT {
                left: width - m - eng_w,
                top: bar_y,
                right: width - m,
                bottom: bar_y + bar_h,
            };
            canvas.rounded_bordered_alpha(eng_rc, ctx.dip(6), p.bg, 230, p.card_border, 195);
            draw_label_with_chevron(canvas, ctx, eng_rc, p.accent, p.accent, eng_lbl);
            hits.push((eng_rc, SubViewHit::OcrSelectEngine));

            let mut cx = m;
            if !ocr.loading && !ocr.text.is_empty() {
                let clean_w = ctx.dip(74);
                let cln_rc = RECT {
                    left: cx,
                    top: bar_y,
                    right: (cx + clean_w).min(eng_rc.left - ctx.dip(6)),
                    bottom: bar_y + bar_h,
                };
                canvas.rounded_bordered_alpha(
                    cln_rc,
                    ctx.dip(6),
                    p.card_well,
                    220,
                    p.card_border,
                    185,
                );
                canvas.text_centered(ctx.fonts.micro, p.fg, cln_rc, "Clean Up");
                hits.push((cln_rc, SubViewHit::OcrTrimClean));
                cx = cln_rc.right + ctx.dip(6);
                if ocr.is_modified() {
                    let rw = ctx.dip(52);
                    if cx + rw + ctx.dip(6) <= eng_rc.left {
                        let rrc = RECT {
                            left: cx,
                            top: bar_y,
                            right: cx + rw,
                            bottom: bar_y + bar_h,
                        };
                        canvas.rounded_bordered_alpha(rrc, ctx.dip(6), p.bg, 220, p.accent, 150);
                        canvas.text_centered(ctx.fonts.micro, p.accent, rrc, "Undo");
                        hits.push((rrc, SubViewHit::OcrRevert));
                    }
                }
            } else {
                canvas.text(
                    ctx.fonts.micro,
                    p.muted,
                    RECT {
                        left: m,
                        top: bar_y + ctx.dip(4),
                        right: eng_rc.left - ctx.dip(8),
                        bottom: bar_y + bar_h,
                    },
                    &stats_lbl,
                );
            }

            // Optional Smart Grab Chips row when non-sensitive OCR text has extractable entities
            let mut editor_top = bar_y + bar_h + ctx.dip(8);
            if !ocr.loading && !ocr.is_sensitive && !ocr.text.is_empty() {
                let smart = clipvaz_core::smart_chips::resolve_clip_smart_chips(
                    clipvaz_core::ClipKind::Text,
                    &ocr.text,
                    false,
                    ctx.target_is_terminal,
                    &[],
                    None,
                );
                if !smart.grab.is_empty() {
                    let ch_h = ctx.dip(20);
                    let mut gx = m;
                    for chip in smart.grab.iter().take(3) {
                        let lbl = if chip.label.chars().count() > 22 {
                            format!("{}…", chip.label.chars().take(21).collect::<String>())
                        } else {
                            chip.label.clone()
                        };
                        let gw = ctx.dip((lbl.chars().count() as i32 * 6 + 16).clamp(48, 150));
                        if gx + gw > width - m {
                            break;
                        }
                        let grc = RECT {
                            left: gx,
                            top: editor_top,
                            right: gx + gw,
                            bottom: editor_top + ch_h,
                        };
                        canvas.rounded_bordered_alpha(grc, ctx.dip(9), p.accent, 24, p.accent, 130);
                        canvas.text_centered(ctx.fonts.micro, p.accent, grc, &lbl);
                        hits.push((grc, SubViewHit::OcrGrabChip(chip.value.clone())));
                        gx += gw + ctx.dip(4);
                    }
                    editor_top += ch_h + ctx.dip(6);
                }
            }

            // Editor container or loading / empty state
            let editor_bot = (body_bot - ctx.dip(18)).max(editor_top + ctx.dip(60));
            let editor_rc = RECT {
                left: m,
                top: editor_top,
                right: width - m,
                bottom: editor_bot,
            };
            canvas.rounded_bordered_alpha(editor_rc, ctx.dip(8), field_bg, 250, field_border, 220);
            if ocr.loading {
                canvas.text_centered(
                    ctx.fonts.small,
                    p.muted,
                    editor_rc,
                    "Extracting text from image…",
                );
            } else if let Some(ref err) = ocr.error_message
                && ocr.text.is_empty()
            {
                canvas.text_centered(ctx.fonts.small, p.muted, editor_rc, err);
            }

            // Subtle stats line right under editor
            canvas.text(
                ctx.fonts.micro,
                p.muted,
                RECT {
                    left: m + ctx.dip(2),
                    top: editor_bot + ctx.dip(3),
                    right: width - m,
                    bottom: body_bot,
                },
                &stats_lbl,
            );

            // Sticky footer: Copy | Save as Clip | Paste
            let btn_h = ctx.dip(24);
            let btn_y = foot_top + (foot_h - btn_h) / 2;
            let paste_w = ctx.dip(72);
            let paste_rc = RECT {
                left: width - m - paste_w,
                top: btn_y,
                right: width - m,
                bottom: btn_y + btn_h,
            };
            canvas.rounded_rect(paste_rc, ctx.dip(6), p.accent);
            canvas.text_centered(ctx.fonts.micro, contrast_ink(p.accent), paste_rc, "Paste ↵");
            hits.push((paste_rc, SubViewHit::OcrPaste));

            let save_w = ctx.dip(86);
            let save_rc = RECT {
                left: paste_rc.left - ctx.dip(6) - save_w,
                top: btn_y,
                right: paste_rc.left - ctx.dip(6),
                bottom: btn_y + btn_h,
            };
            canvas.rounded_bordered_alpha(save_rc, ctx.dip(6), p.bg, 230, p.card_border, 195);
            canvas.text_centered(ctx.fonts.micro, p.fg, save_rc, "Save as Clip");
            hits.push((save_rc, SubViewHit::OcrSaveAsClip));

            let copy_w = ctx.dip(56);
            let copy_rc = RECT {
                left: save_rc.left - ctx.dip(6) - copy_w,
                top: btn_y,
                right: save_rc.left - ctx.dip(6),
                bottom: btn_y + btn_h,
            };
            canvas.rounded_bordered_alpha(copy_rc, ctx.dip(6), p.bg, 220, p.card_border, 175);
            canvas.text_centered(ctx.fonts.micro, p.muted, copy_rc, "Copy");
            hits.push((copy_rc, SubViewHit::OcrCopyOnly));

            if width >= ctx.dip(390) {
                canvas.text(
                    ctx.fonts.micro,
                    p.muted,
                    RECT {
                        left: m,
                        top: btn_y + ctx.dip(5),
                        right: copy_rc.left - ctx.dip(6),
                        bottom: btn_y + btn_h,
                    },
                    "Ctrl+↵ Paste · Esc Back",
                );
            }
        }
        Route::PickView(pv) => {
            let rgb = pv.rgb;
            let r = (rgb >> 16) & 0xFF;
            let g = (rgb >> 8) & 0xFF;
            let b = rgb & 0xFF;
            let (h_deg, s_pct, l_pct) = clipvaz_core::color::rgb_to_hsl_tuple(rgb);
            let tw = clipvaz_core::role_tools::nearest_tailwind_color(rgb);
            let active_val = pv.formatted();

            let swatch_h = ctx.dip(104);
            let swatch_rc = RECT {
                left: m,
                top: body_top,
                right: width - m,
                bottom: body_top + swatch_h,
            };
            canvas.rounded_bordered_alpha(swatch_rc, ctx.dip(10), rgb, 255, p.card_border, 220);
            let ink = contrast_ink(rgb);
            canvas.text_centered(
                ctx.fonts.search,
                ink,
                RECT {
                    left: swatch_rc.left,
                    top: swatch_rc.top + ctx.dip(18),
                    right: swatch_rc.right,
                    bottom: swatch_rc.bottom - ctx.dip(22),
                },
                &active_val,
            );
            canvas.text_centered(
                ctx.fonts.micro,
                ink,
                RECT {
                    left: swatch_rc.left,
                    top: swatch_rc.bottom - ctx.dip(26),
                    right: swatch_rc.right,
                    bottom: swatch_rc.bottom - ctx.dip(6),
                },
                &format!("Tailwind ~ {tw}"),
            );

            // Format selector cards
            let fmts: [(u8, &str, String); 4] = [
                (0, "HEX", format!("#{rgb:06X}")),
                (1, "RGB", format!("rgb({r}, {g}, {b})")),
                (2, "HSL", format!("hsl({h_deg}, {s_pct}%, {l_pct}%)")),
                (3, "Tailwind", tw.to_owned()),
            ];
            let mut fy = swatch_rc.bottom + ctx.dip(10);
            let row_h = ctx.dip(30);
            for (idx, lbl, val) in fmts {
                let is_sel = pv.format_idx == idx;
                let frc = RECT {
                    left: m,
                    top: fy,
                    right: width - m,
                    bottom: fy + row_h,
                };
                canvas.rounded_bordered_alpha(
                    frc,
                    ctx.dip(7),
                    if is_sel {
                        p.accent
                    } else {
                        crate::render::Palette::field_bg(ctx.dark)
                    },
                    if is_sel { 34 } else { 255 },
                    if is_sel {
                        p.accent
                    } else {
                        crate::render::Palette::field_border(ctx.dark)
                    },
                    if is_sel { 180 } else { 210 },
                );
                canvas.text(
                    ctx.fonts.micro,
                    if is_sel { p.accent } else { p.muted },
                    RECT {
                        left: frc.left + ctx.dip(10),
                        top: frc.top,
                        right: frc.left + ctx.dip(76),
                        bottom: frc.bottom,
                    },
                    lbl,
                );
                canvas.text(
                    ctx.fonts.mono_small,
                    p.fg,
                    RECT {
                        left: frc.left + ctx.dip(80),
                        top: frc.top,
                        right: frc.right - ctx.dip(10),
                        bottom: frc.bottom,
                    },
                    &val,
                );
                hits.push((frc, SubViewHit::PickSelectFormat(idx)));
                fy += row_h + ctx.dip(5);
            }

            let btn_h = ctx.dip(26);
            let btn_y = foot_top + (foot_h - btn_h) / 2;
            let again_rc = RECT {
                left: m,
                top: btn_y,
                right: m + ctx.dip(76),
                bottom: btn_y + btn_h,
            };
            canvas.rounded_bordered_alpha(again_rc, ctx.dip(6), p.bg, 220, p.card_border, 185);
            canvas.text_centered(ctx.fonts.micro, p.muted, again_rc, "Pick Again");
            hits.push((again_rc, SubViewHit::PickAgain));

            let paste_rc = RECT {
                left: width - m - ctx.dip(76),
                top: btn_y,
                right: width - m,
                bottom: btn_y + btn_h,
            };
            canvas.rounded_rect(paste_rc, ctx.dip(6), p.accent);
            canvas.text_centered(ctx.fonts.micro, contrast_ink(p.accent), paste_rc, "Paste ↵");
            hits.push((paste_rc, SubViewHit::PickPaste));

            let copy_rc = RECT {
                left: paste_rc.left - ctx.dip(6) - ctx.dip(112),
                top: btn_y,
                right: paste_rc.left - ctx.dip(6),
                bottom: btn_y + btn_h,
            };
            canvas.rounded_bordered_alpha(copy_rc, ctx.dip(6), p.bg, 230, p.card_border, 195);
            canvas.text_centered(ctx.fonts.micro, p.fg, copy_rc, "Add to Clipboard");
            hits.push((copy_rc, SubViewHit::PickCopy));
        }
        Route::SnipView(sv) => {
            let img_box_bot = (body_bot - ctx.dip(24)).max(body_top + ctx.dip(90));
            let img_rc = RECT {
                left: m,
                top: body_top,
                right: width - m,
                bottom: img_box_bot,
            };
            canvas.rounded_bordered_alpha(
                img_rc,
                ctx.dip(8),
                crate::render::Palette::field_bg(ctx.dark),
                255,
                crate::render::Palette::field_border(ctx.dark),
                220,
            );
            let inner = RECT {
                left: img_rc.left + ctx.dip(6),
                top: img_rc.top + ctx.dip(6),
                right: img_rc.right - ctx.dip(6),
                bottom: img_rc.bottom - ctx.dip(6),
            };
            canvas.blit_bgra_rounded(inner, ctx.dip(6), sv.w, sv.h, &sv.bgra);
            let dim_lbl = format!("{}×{} px · Auto-saves to History", sv.w, sv.h);
            canvas.text_centered(
                ctx.fonts.micro,
                p.muted,
                RECT {
                    left: m,
                    top: img_box_bot + ctx.dip(4),
                    right: width - m,
                    bottom: body_bot,
                },
                &dim_lbl,
            );

            let btn_h = ctx.dip(26);
            let btn_y = foot_top + (foot_h - btn_h) / 2;
            let again_rc = RECT {
                left: m,
                top: btn_y,
                right: m + ctx.dip(76),
                bottom: btn_y + btn_h,
            };
            canvas.rounded_bordered_alpha(again_rc, ctx.dip(6), p.bg, 220, p.card_border, 185);
            canvas.text_centered(ctx.fonts.micro, p.muted, again_rc, "Snip Again");
            hits.push((again_rc, SubViewHit::SnipAgain));

            let paste_rc = RECT {
                left: width - m - ctx.dip(76),
                top: btn_y,
                right: width - m,
                bottom: btn_y + btn_h,
            };
            canvas.rounded_rect(paste_rc, ctx.dip(6), p.accent);
            canvas.text_centered(ctx.fonts.micro, contrast_ink(p.accent), paste_rc, "Paste ↵");
            hits.push((paste_rc, SubViewHit::SnipPaste));

            let copy_rc = RECT {
                left: paste_rc.left - ctx.dip(6) - ctx.dip(112),
                top: btn_y,
                right: paste_rc.left - ctx.dip(6),
                bottom: btn_y + btn_h,
            };
            canvas.rounded_bordered_alpha(copy_rc, ctx.dip(6), p.bg, 230, p.card_border, 195);
            canvas.text_centered(ctx.fonts.micro, p.fg, copy_rc, "Add to Clipboard");
            hits.push((copy_rc, SubViewHit::SnipCopy));
        }
        Route::Settings => {
            let sc = &ctx.settings_cache;
            let scroll = ctx.settings_scroll_px.max(0);
            let viewport_h = (body_bot - body_top).max(40);
            let mut y = body_top - scroll;
            let sec_h = ctx.dip(20);
            let row_h = ctx.dip(46);
            let clip_top = hdr_h + 1;
            let clip_bot = foot_top - 1;
            canvas.set_clip_y(clip_top, clip_bot);

            let draw_group_frame =
                |canvas: &mut Canvas, y: &mut i32, title: &str, rows: i32| -> i32 {
                    if *y + sec_h > clip_top && *y < clip_bot {
                        canvas.text(
                            ctx.fonts.small,
                            p.muted,
                            RECT {
                                left: m + ctx.dip(4),
                                top: *y,
                                right: width - m,
                                bottom: *y + sec_h,
                            },
                            title,
                        );
                    }
                    *y += sec_h + ctx.dip(6);
                    let top = *y;
                    let group_h = rows * row_h;
                    let g_rc = RECT {
                        left: m,
                        top,
                        right: width - m,
                        bottom: top + group_h,
                    };
                    if g_rc.bottom > clip_top && g_rc.top < clip_bot {
                        canvas.rounded_bordered_alpha(
                            g_rc,
                            ctx.dip(10),
                            p.card_well,
                            225,
                            p.card_border,
                            165,
                        );
                    }
                    *y += group_h + ctx.dip(14);
                    top
                };

            let row_rect = |group_top: i32, idx: i32| RECT {
                left: m,
                top: group_top + idx * row_h,
                right: width - m,
                bottom: group_top + (idx + 1) * row_h,
            };

            // ── 1. General (4 rows) ──
            let g1 = draw_group_frame(canvas, &mut y, if is_id { "Umum" } else { "General" }, 4);

            // 1.0 Start with Windows
            let r = row_rect(g1, 0);
            if r.bottom > clip_top && r.top < clip_bot {
                paint_settings_group_row(
                    canvas,
                    ctx,
                    r,
                    SettingsRowSpec {
                        icon: "\u{E7E8}",
                        title: if is_id {
                            "Jalankan saat Windows mulai"
                        } else {
                            "Start with Windows"
                        },
                        subtitle: if is_id {
                            "Buka diam-diam di system tray saat masuk"
                        } else {
                            "Open quietly in the system tray at login"
                        },
                        destructive: false,
                        top_divider: false,
                        right_reserve_dip: 64,
                    },
                );
                paint_fluent_toggle(canvas, ctx, r, ctx.state.autostart_enabled);
                hits.push((r, SubViewHit::SettingsToggleAutostart));
            }

            // 1.1 Set Shortcut
            let r = row_rect(g1, 1);
            if r.bottom > clip_top && r.top < clip_bot {
                let hk_lbl =
                    clipvaz_protocol::HotkeyPreset::from_slug_or_default(&sc.hotkey_preset).label();
                let is_id = ctx.state.is_id();
                let other_conflict = sc.hotkey_conflict && sc.hotkey_preset != "win_v";
                paint_settings_group_row(
                    canvas,
                    ctx,
                    r,
                    SettingsRowSpec {
                        icon: "\u{E765}",
                        title: if is_id {
                            "Atur Pintasan"
                        } else {
                            "Set Shortcut"
                        },
                        subtitle: if other_conflict {
                            if is_id {
                                "Dipakai aplikasi lain — klik untuk ganti"
                            } else {
                                "Used by another app — click to switch"
                            }
                        } else if is_id {
                            "Tekan di mana saja untuk membuka Clipvaz"
                        } else {
                            "Press anywhere to open Clipvaz"
                        },
                        destructive: false,
                        top_divider: true,
                        right_reserve_dip: 118,
                    },
                );
                paint_settings_dropdown(canvas, ctx, r, hk_lbl, ctx.dip(98));
                hits.push((r, SubViewHit::SettingsCycleHotkey));
            }

            // 1.2 App Language
            let r = row_rect(g1, 2);
            if r.bottom > clip_top && r.top < clip_bot {
                let is_id = ctx.state.is_id();
                paint_settings_group_row(
                    canvas,
                    ctx,
                    r,
                    SettingsRowSpec {
                        icon: "\u{E774}",
                        title: if is_id {
                            "Bahasa Aplikasi"
                        } else {
                            "App Language"
                        },
                        subtitle: if is_id {
                            "Bahasa menu dan tombol"
                        } else {
                            "Menu and button language"
                        },
                        destructive: false,
                        top_divider: true,
                        right_reserve_dip: 110,
                    },
                );
                let ln_txt = if is_id { "Indonesia" } else { "English" };
                paint_settings_dropdown(canvas, ctx, r, ln_txt, ctx.dip(90));
                hits.push((r, SubViewHit::SettingsToggleLocale));
            }

            // 1.3 Text Size
            let r = row_rect(g1, 3);
            if r.bottom > clip_top && r.top < clip_bot {
                let is_id = ctx.state.is_id();
                paint_settings_group_row(
                    canvas,
                    ctx,
                    r,
                    SettingsRowSpec {
                        icon: "\u{E8D2}",
                        title: if is_id { "Ukuran Teks" } else { "Text Size" },
                        subtitle: if is_id {
                            "Perbesar atau perkecil teks dan ikon"
                        } else {
                            "Make text and icons larger or smaller"
                        },
                        destructive: false,
                        top_divider: true,
                        right_reserve_dip: 94,
                    },
                );
                let sc_txt = format!("{}%", ctx.ui_scale_pct);
                paint_settings_dropdown(canvas, ctx, r, &sc_txt, ctx.dip(74));
                hits.push((r, SubViewHit::SettingsCycleUiScale));
            }

            // ── 2. Preferences (4 rows — smart defaults, technical modes handled automatically) ──
            let g2 = draw_group_frame(
                canvas,
                &mut y,
                if is_id { "Preferensi" } else { "Preferences" },
                5,
            );

            // 2.0 Translate To
            let r = row_rect(g2, 0);
            if r.bottom > clip_top && r.top < clip_bot {
                let lang_lbl = clipvaz_core::translation::SUPPORTED_LANGUAGES
                    .iter()
                    .find(|l| l.code.eq_ignore_ascii_case(&sc.trans_lang))
                    .map(|l| l.display_name)
                    .unwrap_or("Indonesian");
                let tr_sub = if sc.trans_disk_bytes > 0 {
                    if is_id {
                        format!(
                            "Bahasa bawaan · Paket offline: {}",
                            clipvaz_core::file_list::format_file_size(sc.trans_disk_bytes)
                        )
                    } else {
                        format!(
                            "Default language · Offline packs: {}",
                            clipvaz_core::file_list::format_file_size(sc.trans_disk_bytes)
                        )
                    }
                } else if is_id {
                    "Bahasa bawaan untuk terjemahan cepat".to_owned()
                } else {
                    "Default language for quick translate".to_owned()
                };
                paint_settings_group_row(
                    canvas,
                    ctx,
                    r,
                    SettingsRowSpec {
                        icon: "\u{E8C1}",
                        title: if is_id {
                            "Terjemahkan ke"
                        } else {
                            "Translate To"
                        },
                        subtitle: &tr_sub,
                        destructive: false,
                        top_divider: false,
                        right_reserve_dip: 112,
                    },
                );
                paint_settings_dropdown(canvas, ctx, r, lang_lbl, ctx.dip(96));
                hits.push((r, SubViewHit::SettingsCycleTransLang));
            }

            // 2.1 Image Resize Limit
            let r = row_rect(g2, 1);
            if r.bottom > clip_top && r.top < clip_bot {
                paint_settings_group_row(
                    canvas,
                    ctx,
                    r,
                    SettingsRowSpec {
                        icon: "\u{EB9F}",
                        title: if is_id {
                            "Batas Ukuran Gambar"
                        } else {
                            "Image Resize Limit"
                        },
                        subtitle: if is_id {
                            "Ukuran maksimal saat mengubah ukuran gambar"
                        } else {
                            "Max size when resizing copied images"
                        },
                        destructive: false,
                        top_divider: true,
                        right_reserve_dip: 102,
                    },
                );
                let dim_lbl = format!("{} px", sc.img_max_dim);
                paint_settings_dropdown(canvas, ctx, r, &dim_lbl, ctx.dip(82));
                hits.push((r, SubViewHit::SettingsCycleImgDim));
            }

            // 2.2 Sort History By
            let r = row_rect(g2, 2);
            if r.bottom > clip_top && r.top < clip_bot {
                paint_settings_group_row(
                    canvas,
                    ctx,
                    r,
                    SettingsRowSpec {
                        icon: "\u{E8CB}",
                        title: if is_id {
                            "Urutkan Riwayat"
                        } else {
                            "Sort History By"
                        },
                        subtitle: if is_id {
                            "Urutkan klip dari terbaru atau terpopuler"
                        } else {
                            "Order clips by latest copied or most used"
                        },
                        destructive: false,
                        top_divider: true,
                        right_reserve_dip: 112,
                    },
                );
                let sort_lbl = if ctx.state.sort_most_used {
                    if is_id { "Terpopuler" } else { "Most Used" }
                } else if is_id {
                    "Terbaru"
                } else {
                    "Recent"
                };
                paint_settings_dropdown(canvas, ctx, r, sort_lbl, ctx.dip(92));
                hits.push((r, SubViewHit::SettingsToggleHistorySort));
            }

            // 2.3 Text Recognition (OCR) — Engine dropdown + 1-click Install / Remove Accurate add-on
            let r = row_rect(g2, 3);
            if r.bottom > clip_top && r.top < clip_bot {
                let ocr_sub = if sc.ocr_installing {
                    "Downloading Accurate add-on…".to_owned()
                } else if sc.ocr_accurate_installed {
                    format!(
                        "Accurate add-on installed ({})",
                        clipvaz_core::file_list::format_file_size(sc.ocr_accurate_disk_bytes)
                    )
                } else {
                    "Built-in fast mode · Accurate add-on (~16 MB)".to_owned()
                };
                paint_settings_group_row(
                    canvas,
                    ctx,
                    r,
                    SettingsRowSpec {
                        icon: "\u{E8D3}",
                        title: "Read Text in Images",
                        subtitle: &ocr_sub,
                        destructive: false,
                        top_divider: true,
                        right_reserve_dip: 108,
                    },
                );
                let eng_lbl = clipvaz_core::ocr_layout::OcrEngineMode::from_str_lossy(
                    &ctx.ocr_engine_default,
                )
                .short_label();
                paint_settings_dropdown(canvas, ctx, r, eng_lbl, ctx.dip(88));
                hits.push((r, SubViewHit::SettingsSelectOcrEngine));
            }

            // 2.4 FFmpeg Media Engine — optional 1-click install / cancel / remove
            let r = row_rect(g2, 4);
            if r.bottom > clip_top && r.top < clip_bot {
                let ff_sub = if ctx.ffmpeg_installing {
                    if ctx.ffmpeg_install_verifying {
                        "Verifying SHA-256 checksum…".to_owned()
                    } else {
                        format!("Downloading FFmpeg… {}% (~114 MB)", ctx.ffmpeg_install_pct)
                    }
                } else if sc.ffmpeg_managed_installed {
                    format!(
                        "Managed add-on installed ({})",
                        clipvaz_core::file_list::format_file_size(sc.ffmpeg_disk_bytes)
                    )
                } else if ctx.ffmpeg_available == Some(true) {
                    "Using system FFmpeg from PATH".to_owned()
                } else {
                    "Optional · Video & audio tools (~114 MB)".to_owned()
                };
                paint_settings_group_row(
                    canvas,
                    ctx,
                    r,
                    SettingsRowSpec {
                        icon: "\u{E714}",
                        title: "FFmpeg Media Engine",
                        subtitle: &ff_sub,
                        destructive: false,
                        top_divider: true,
                        right_reserve_dip: 108,
                    },
                );
                let btn_lbl = if ctx.ffmpeg_installing {
                    "Cancel"
                } else if sc.ffmpeg_managed_installed {
                    "Remove"
                } else if ctx.ffmpeg_available == Some(true) {
                    "System"
                } else {
                    "Install"
                };
                paint_settings_dropdown(canvas, ctx, r, btn_lbl, ctx.dip(88));
                hits.push((r, SubViewHit::SettingsFfmpegAddon));
            }

            // ── 3. Privacy & Data (9 rows — screen protection & backup cleanly grouped) ──
            let g3 = draw_group_frame(canvas, &mut y, "Privacy & Data", 9);

            // 3.0 Clipboard History
            let r = row_rect(g3, 0);
            if r.bottom > clip_top && r.top < clip_bot {
                let is_paused = ctx.state.paused_until_ms.is_some();
                let is_active =
                    ctx.state.capture == clipvaz_protocol::CaptureMode::Active && !is_paused;
                paint_settings_group_row(
                    canvas,
                    ctx,
                    r,
                    SettingsRowSpec {
                        icon: "\u{E81C}",
                        title: "Clipboard History",
                        subtitle: if is_paused {
                            "Paused — toggle on to resume saving"
                        } else if is_active {
                            "Automatically remember items you copy"
                        } else {
                            "Paused — new copies are not saved"
                        },
                        destructive: false,
                        top_divider: false,
                        right_reserve_dip: 64,
                    },
                );
                paint_fluent_toggle(canvas, ctx, r, is_active);
                hits.push((r, SubViewHit::SettingsToggleCapture));
            }

            // 3.1 Screen Sharing Protection (unified: Auto / Always Hide / Blur Previews / Off)
            let r = row_rect(g3, 1);
            if r.bottom > clip_top && r.top < clip_bot {
                let (prot_lbl, prot_sub) = if ctx.state.privacy_blur {
                    ("Blur Previews", "Previews blurred on screen right now")
                } else if ctx.hide_from_capture {
                    ("Always Hide", "Invisible in Zoom, Teams, and OBS")
                } else if ctx.auto_blur_calls {
                    ("Auto (Calls)", "Auto-blur when Zoom, Teams, or OBS runs")
                } else {
                    ("Off", "Clipvaz appears normally in screen shares")
                };
                paint_settings_group_row(
                    canvas,
                    ctx,
                    r,
                    SettingsRowSpec {
                        icon: "\u{ED1A}",
                        title: "Screen Sharing Protection",
                        subtitle: prot_sub,
                        destructive: false,
                        top_divider: true,
                        right_reserve_dip: 130,
                    },
                );
                paint_settings_dropdown(canvas, ctx, r, prot_lbl, ctx.dip(108));
                hits.push((r, SubViewHit::SettingsScreenProtectionMenu));
            }

            // 3.2 Image Storage Limit
            let r = row_rect(g3, 2);
            if r.bottom > clip_top && r.top < clip_bot {
                let st_sub = format!("Using {} · Older images auto-clean", sc.media_used_label);
                paint_settings_group_row(
                    canvas,
                    ctx,
                    r,
                    SettingsRowSpec {
                        icon: "\u{EDA2}",
                        title: "Image Storage Limit",
                        subtitle: &st_sub,
                        destructive: false,
                        top_divider: true,
                        right_reserve_dip: 102,
                    },
                );
                let q_lbl = if sc.media_quota_mb >= 1024 {
                    "1 GB".to_owned()
                } else {
                    format!("{} MB", sc.media_quota_mb)
                };
                paint_settings_dropdown(canvas, ctx, r, &q_lbl, ctx.dip(82));
                hits.push((r, SubViewHit::SettingsCycleQuota));
            }

            // 3.3 Ignored Apps & Secrets
            let r = row_rect(g3, 3);
            if r.bottom > clip_top && r.top < clip_bot {
                let apps_n = sc.custom_blacklist.len();
                let filters_n = sc.ignore_patterns.len() + sc.custom_ignored_formats.len();
                let priv_sub = match (apps_n, filters_n) {
                    (0, 0) => "Choose apps or sensitive items to skip".to_owned(),
                    (a, 0) => format!("{a} ignored app(s)"),
                    (0, f) => format!("{f} privacy filter(s) active"),
                    (a, f) => format!("{a} ignored app(s) · {f} filter(s)"),
                };
                paint_settings_group_row(
                    canvas,
                    ctx,
                    r,
                    SettingsRowSpec {
                        icon: "\u{E72E}",
                        title: "Ignored Apps & Secrets",
                        subtitle: &priv_sub,
                        destructive: false,
                        top_divider: true,
                        right_reserve_dip: 100,
                    },
                );
                paint_settings_dropdown(canvas, ctx, r, "Manage", ctx.dip(80));
                hits.push((r, SubViewHit::SettingsManagePrivacy));
            }

            // 3.4 Remember Source Tab/File
            let r = row_rect(g3, 4);
            if r.bottom > clip_top && r.top < clip_bot {
                paint_settings_group_row(
                    canvas,
                    ctx,
                    r,
                    SettingsRowSpec {
                        icon: "\u{E737}",
                        title: "Remember Source Tab/File",
                        subtitle: "Show which page or file each clip came from",
                        destructive: false,
                        top_divider: true,
                        right_reserve_dip: 64,
                    },
                );
                paint_fluent_toggle(canvas, ctx, r, sc.source_title_enabled);
                hits.push((r, SubViewHit::SettingsToggleSourceTitle));
            }

            // 3.5 Backup & Restore (2 clean dropdowns instead of 4 cramped mini-buttons)
            let r = row_rect(g3, 5);
            if r.bottom > clip_top && r.top < clip_bot {
                paint_settings_group_row(
                    canvas,
                    ctx,
                    r,
                    SettingsRowSpec {
                        icon: "\u{E8B7}",
                        title: "Backup & Restore",
                        subtitle: "Export or restore settings",
                        destructive: false,
                        top_divider: true,
                        right_reserve_dip: 196,
                    },
                );
                let bw = ctx.dip(84);
                let ph = ctx.dip(24);
                let py = (r.top + r.bottom - ph) / 2;
                let rest_rc = RECT {
                    left: r.right - ctx.dip(12) - bw,
                    top: py,
                    right: r.right - ctx.dip(12),
                    bottom: py + ph,
                };
                let back_rc = RECT {
                    left: rest_rc.left - ctx.dip(6) - bw,
                    top: py,
                    right: rest_rc.left - ctx.dip(6),
                    bottom: py + ph,
                };
                canvas.rounded_bordered_alpha(back_rc, ctx.dip(6), p.accent, 30, p.accent, 165);
                draw_label_with_chevron(canvas, ctx, back_rc, p.accent, p.accent, "Backup");
                hits.push((back_rc, SubViewHit::SettingsBackupMenu));

                canvas.rounded_bordered_alpha(rest_rc, ctx.dip(6), p.bg, 225, p.card_border, 190);
                draw_label_with_chevron(canvas, ctx, rest_rc, p.fg, p.muted, "Restore");
                hits.push((rest_rc, SubViewHit::SettingsRestoreMenu));
            }

            // 3.6 Delete Old Text After
            let r = row_rect(g3, 6);
            if r.bottom > clip_top && r.top < clip_bot {
                paint_settings_group_row(
                    canvas,
                    ctx,
                    r,
                    SettingsRowSpec {
                        icon: "\u{E823}",
                        title: "Delete Old Text After",
                        subtitle: "Favorites stay safe",
                        destructive: false,
                        top_divider: true,
                        right_reserve_dip: 104,
                    },
                );
                let td_lbl = if sc.retention_text_days == 0 {
                    "Unlimited".to_owned()
                } else {
                    format!("{} days", sc.retention_text_days)
                };
                paint_settings_dropdown(canvas, ctx, r, &td_lbl, ctx.dip(84));
                hits.push((r, SubViewHit::SettingsCycleTextRetention));
            }

            // 3.7 Delete Old Images After
            let r = row_rect(g3, 7);
            if r.bottom > clip_top && r.top < clip_bot {
                paint_settings_group_row(
                    canvas,
                    ctx,
                    r,
                    SettingsRowSpec {
                        icon: "\u{E91B}",
                        title: "Delete Old Images After",
                        subtitle: "Keeps disk usage light",
                        destructive: false,
                        top_divider: true,
                        right_reserve_dip: 104,
                    },
                );
                let md_lbl = if sc.retention_media_days == 0 {
                    "Unlimited".to_owned()
                } else {
                    format!("{} days", sc.retention_media_days)
                };
                paint_settings_dropdown(canvas, ctx, r, &md_lbl, ctx.dip(84));
                hits.push((r, SubViewHit::SettingsCycleMediaRetention));
            }

            // 3.8 Clear History
            let r = row_rect(g3, 8);
            if r.bottom > clip_top && r.top < clip_bot {
                paint_settings_group_row(
                    canvas,
                    ctx,
                    r,
                    SettingsRowSpec {
                        icon: "\u{E74D}",
                        title: "Clear History",
                        subtitle: "Removes regular clips. Favorites stay safe.",
                        destructive: true,
                        top_divider: true,
                        right_reserve_dip: 86,
                    },
                );
                paint_settings_pill_wide(canvas, ctx, r, "Clear…", ctx.dip(66), true);
                hits.push((r, SubViewHit::SettingsClearHistory));
            }

            // ── 4. Storage & Health (2 rows) ──
            let g4 = draw_group_frame(canvas, &mut y, "Storage & Health", 2);
            let r = row_rect(g4, 0);
            if r.bottom > clip_top && r.top < clip_bot {
                let sz_sub = format!(
                    "Database {} · Images {} · Temp {}",
                    clipvaz_core::file_list::format_file_size(sc.db_bytes),
                    sc.media_used_label,
                    clipvaz_core::file_list::format_file_size(sc.temp_bytes),
                );
                paint_settings_group_row(
                    canvas,
                    ctx,
                    r,
                    SettingsRowSpec {
                        icon: "\u{E9D9}",
                        title: "Storage & Cache",
                        subtitle: &sz_sub,
                        destructive: false,
                        top_divider: false,
                        right_reserve_dip: 106,
                    },
                );
                paint_settings_pill_wide(canvas, ctx, r, "Clean Cache", ctx.dip(86), false);
                hits.push((r, SubViewHit::SettingsCleanCache));
            }
            let r = row_rect(g4, 1);
            if r.bottom > clip_top && r.top < clip_bot {
                let total_ram = sc.daemon_ram_bytes.saturating_add(sc.ui_ram_bytes);
                let other_conflict = sc.hotkey_conflict && sc.hotkey_preset != "win_v";
                let health_sub = if other_conflict {
                    "Pick another shortcut in Set Shortcut above".to_owned()
                } else {
                    format!(
                        "Healthy · {} memory used",
                        clipvaz_core::file_list::format_file_size(total_ram),
                    )
                };
                paint_settings_group_row(
                    canvas,
                    ctx,
                    r,
                    SettingsRowSpec {
                        icon: "\u{E950}",
                        title: "Health & Setup",
                        subtitle: &health_sub,
                        destructive: false,
                        top_divider: true,
                        right_reserve_dip: 104,
                    },
                );
                paint_settings_pill_wide(canvas, ctx, r, "Quick Setup", ctx.dip(84), false);
                hits.push((r, SubViewHit::SettingsOpenOnboarding));
            }

            // ── 5. Profiles & Share Mode (1 compact row) ──
            let g5 = draw_group_frame(canvas, &mut y, "Profiles & Share Mode", 1);
            let r = row_rect(g5, 0);
            if r.bottom > clip_top && r.top < clip_bot {
                let active_name = ctx
                    .workspaces
                    .iter()
                    .find(|w| w.id == ctx.active_workspace_id)
                    .map(|w| w.name.as_str())
                    .unwrap_or("Personal");
                let clean_lbl = if ctx.presentation.active {
                    "Clean Mode ON"
                } else {
                    "Clean Mode Off"
                };
                let ws_sub = format!(
                    "{active_name} ({}/{}) · {clean_lbl}",
                    ctx.workspaces.len().max(1),
                    clipvaz_core::workspace::MAX_WORKSPACES
                );
                paint_settings_group_row(
                    canvas,
                    ctx,
                    r,
                    SettingsRowSpec {
                        icon: "\u{E821}",
                        title: "Workspace Profiles",
                        subtitle: &ws_sub,
                        destructive: false,
                        top_divider: false,
                        right_reserve_dip: 90,
                    },
                );
                paint_settings_pill_wide(canvas, ctx, r, "Manage…", ctx.dip(70), false);
                hits.push((r, SubViewHit::SettingsManageWorkspaces));
            }

            // ── 6. Updates (3 compact rows) ──
            let g_upd = draw_group_frame(canvas, &mut y, "Updates", 3);
            let us = &sc.update_status;
            let row = crate::update_ui::format_update_row(us);
            let r = row_rect(g_upd, 0);
            if r.bottom > clip_top && r.top < clip_bot {
                paint_settings_group_row(
                    canvas,
                    ctx,
                    r,
                    SettingsRowSpec {
                        icon: "\u{E895}",
                        title: "Software Update",
                        subtitle: &row.subtitle,
                        destructive: row.destructive,
                        top_divider: false,
                        right_reserve_dip: row.pill_width_dip + 20,
                    },
                );
                paint_settings_pill_wide(
                    canvas,
                    ctx,
                    r,
                    row.pill_label,
                    ctx.dip(row.pill_width_dip),
                    row.destructive,
                );
                hits.push((r, SubViewHit::SettingsUpdateAction));
            }
            let r = row_rect(g_upd, 1);
            if r.bottom > clip_top && r.top < clip_bot {
                let now_ms = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_millis() as i64)
                    .unwrap_or(us.last_check_ms);
                let last_chk =
                    crate::update_ui::format_last_checked_subtitle(us.last_check_ms, now_ms);
                paint_settings_group_row(
                    canvas,
                    ctx,
                    r,
                    SettingsRowSpec {
                        icon: "\u{E823}",
                        title: "Check Automatically",
                        subtitle: &last_chk,
                        destructive: false,
                        top_divider: true,
                        right_reserve_dip: 58,
                    },
                );
                paint_fluent_toggle(canvas, ctx, r, us.auto_check_enabled);
                hits.push((r, SubViewHit::SettingsToggleAutoUpdate));
            }
            let r = row_rect(g_upd, 2);
            if r.bottom > clip_top && r.top < clip_bot {
                let rel_sub = match us.latest_version.as_deref() {
                    Some(ver) => format!("Open {ver} release notes on GitHub"),
                    None => "Open clipvaz/clipvaz-win releases on GitHub".to_owned(),
                };
                paint_settings_group_row(
                    canvas,
                    ctx,
                    r,
                    SettingsRowSpec {
                        icon: "\u{E8A7}",
                        title: "Release Notes",
                        subtitle: &rel_sub,
                        destructive: false,
                        top_divider: true,
                        right_reserve_dip: 102,
                    },
                );
                paint_settings_pill_wide(canvas, ctx, r, "Open GitHub", ctx.dip(84), false);
                hits.push((r, SubViewHit::SettingsOpenReleasePage));
            }

            // ── 7. Legal & About (2 compact rows) ──
            let g6 = draw_group_frame(canvas, &mut y, "Legal & About", 2);
            let r = row_rect(g6, 0);
            if r.bottom > clip_top && r.top < clip_bot {
                paint_settings_group_row(
                    canvas,
                    ctx,
                    r,
                    SettingsRowSpec {
                        icon: "\u{E72E}",
                        title: "Privacy Policy",
                        subtitle: "How Clipvaz stores and protects your data locally",
                        destructive: false,
                        top_divider: false,
                        right_reserve_dip: 80,
                    },
                );
                paint_settings_pill_wide(canvas, ctx, r, "View", ctx.dip(60), false);
                hits.push((r, SubViewHit::SettingsOpenPrivacyPolicy));
            }
            let r = row_rect(g6, 1);
            if r.bottom > clip_top && r.top < clip_bot {
                paint_settings_group_row(
                    canvas,
                    ctx,
                    r,
                    SettingsRowSpec {
                        icon: "\u{E8A5}",
                        title: "Terms & Conditions",
                        subtitle: "Usage rules, third-party services, and warranty notice",
                        destructive: false,
                        top_divider: true,
                        right_reserve_dip: 80,
                    },
                );
                paint_settings_pill_wide(canvas, ctx, r, "View", ctx.dip(60), false);
                hits.push((r, SubViewHit::SettingsOpenTerms));
            }

            canvas.clear_clip_y();
            let content_h = (y + scroll) - body_top;
            let max_scroll = (content_h - viewport_h).max(0);
            ctx.settings_max_scroll_px.set(max_scroll);

            // Minimal 3px Fluent scrollbar thumb when Settings overflows vertically
            if max_scroll > 0 {
                let track_h = (body_bot - body_top).max(24);
                let thumb_h = ((viewport_h as f32 / content_h.max(1) as f32) * track_h as f32)
                    .clamp(ctx.dip(24) as f32, track_h as f32) as i32;
                let frac = (scroll as f32 / max_scroll as f32).clamp(0.0, 1.0);
                let ty = body_top + ((track_h - thumb_h) as f32 * frac) as i32;
                canvas.rounded_rect_alpha(
                    RECT {
                        left: width - ctx.dip(6),
                        top: ty,
                        right: width - ctx.dip(3),
                        bottom: ty + thumb_h,
                    },
                    ctx.dip(2),
                    p.muted,
                    140,
                );
            }

            canvas.text(
                ctx.fonts.micro,
                p.muted,
                RECT {
                    left: m,
                    top: foot_top + ctx.dip(10),
                    right: width - m,
                    bottom: height - ctx.dip(6),
                },
                if is_id {
                    "Perubahan tersimpan otomatis · Gulir untuk lainnya · Esc Kembali"
                } else {
                    "Changes save automatically · Scroll for more · Esc Back"
                },
            );
        }
        Route::LegalDoc(kind) => {
            use clipvaz_core::legal::{
                LEGAL_APP_VERSION, LEGAL_EFFECTIVE_DATE, LEGAL_PUBLISHER, LegalDocKind,
                legal_doc_sections,
            };
            let kind = *kind;
            let bar_h = ctx.dip(30);
            let tab_w = ctx.dip(98);
            let tab_gap = ctx.dip(6);
            let tabs_top = body_top + ctx.dip(2);
            let tabs = [
                (LegalDocKind::PrivacyPolicy, "Privacy"),
                (LegalDocKind::Terms, "Terms"),
            ];
            for (idx, (t_kind, t_lbl)) in tabs.iter().enumerate() {
                let tx = m + idx as i32 * (tab_w + tab_gap);
                let tr = RECT {
                    left: tx,
                    top: tabs_top,
                    right: tx + tab_w,
                    bottom: tabs_top + ctx.dip(24),
                };
                let active = *t_kind == kind;
                canvas.rounded_bordered_alpha(
                    tr,
                    ctx.dip(6),
                    if active { p.accent } else { p.card_well },
                    if active { 40 } else { 190 },
                    if active { p.accent } else { p.card_border },
                    if active { 150 } else { 180 },
                );
                canvas.text_centered(
                    ctx.fonts.small,
                    if active { p.fg } else { p.muted },
                    tr,
                    t_lbl,
                );
                hits.push((tr, SubViewHit::LegalDocSwitch(*t_kind)));
            }

            let clip_top = body_top + bar_h;
            let clip_bot = foot_top - ctx.dip(4);
            let viewport_h = (clip_bot - clip_top).max(24);
            let scroll = ctx.legal_scroll_px.max(0);
            let text_w = (width - m * 2 - ctx.dip(10)).max(120);
            let mut y = clip_top + ctx.dip(4) - scroll;

            canvas.set_clip_y(clip_top, clip_bot);
            let meta_txt = format!(
                "Version {LEGAL_APP_VERSION} · Effective {LEGAL_EFFECTIVE_DATE} · {LEGAL_PUBLISHER}"
            );
            canvas.text(
                ctx.fonts.micro,
                p.muted,
                RECT {
                    left: m,
                    top: y,
                    right: m + text_w,
                    bottom: y + ctx.dip(18),
                },
                &meta_txt,
            );
            y += ctx.dip(24);

            let line_h = ctx.dip(16);
            for section in legal_doc_sections(kind) {
                let h_rc = RECT {
                    left: m,
                    top: y,
                    right: m + text_w,
                    bottom: y + ctx.dip(20),
                };
                if h_rc.bottom > clip_top && h_rc.top < clip_bot {
                    canvas.text(ctx.fonts.small, p.fg, h_rc, section.heading);
                }
                y += ctx.dip(20);
                for para in section.paragraphs {
                    for line in wrap_text_lines(canvas, ctx.fonts.micro, para, text_w) {
                        let l_rc = RECT {
                            left: m,
                            top: y,
                            right: m + text_w,
                            bottom: y + line_h,
                        };
                        if l_rc.bottom > clip_top && l_rc.top < clip_bot {
                            canvas.text(ctx.fonts.micro, p.secondary, l_rc, &line);
                        }
                        y += line_h;
                    }
                    y += ctx.dip(6);
                }
                y += ctx.dip(8);
            }
            canvas.clear_clip_y();

            let content_h = (y + scroll) - clip_top;
            let max_scroll = (content_h - viewport_h).max(0);
            ctx.legal_max_scroll_px.set(max_scroll);
            if max_scroll > 0 {
                let track_h = (clip_bot - clip_top).max(24);
                let thumb_h = ((viewport_h as f32 / content_h.max(1) as f32) * track_h as f32)
                    .clamp(ctx.dip(24) as f32, track_h as f32) as i32;
                let frac = (scroll as f32 / max_scroll as f32).clamp(0.0, 1.0);
                let ty = clip_top + ((track_h - thumb_h) as f32 * frac) as i32;
                canvas.rounded_rect_alpha(
                    RECT {
                        left: width - ctx.dip(6),
                        top: ty,
                        right: width - ctx.dip(3),
                        bottom: ty + thumb_h,
                    },
                    ctx.dip(2),
                    p.muted,
                    140,
                );
            }

            let copy_rc = RECT {
                left: m,
                top: foot_top + ctx.dip(5),
                right: m + ctx.dip(86),
                bottom: height - ctx.dip(7),
            };
            canvas.rounded_bordered_alpha(
                copy_rc,
                ctx.dip(6),
                p.card_well,
                210,
                p.card_border,
                190,
            );
            canvas.text_centered(ctx.fonts.micro, p.fg, copy_rc, "Copy Text");
            hits.push((copy_rc, SubViewHit::LegalDocCopyText));

            canvas.text_right(
                ctx.fonts.micro,
                p.muted,
                RECT {
                    left: copy_rc.right + ctx.dip(8),
                    top: foot_top + ctx.dip(10),
                    right: width - m,
                    bottom: height - ctx.dip(6),
                },
                "Scroll to read · Esc Back",
            );
        }
        Route::Onboarding { step } => {
            let sc = &ctx.settings_cache;
            let row_h = ctx.dip(48);
            let card_gap = ctx.dip(8);
            let mut y = body_top + ctx.dip(6);

            // Step indicator dots (3 steps)
            let dot_w = ctx.dip(28);
            let dot_h = ctx.dip(4);
            let dot_gap = ctx.dip(6);
            for i in 0..3u8 {
                let dx = m + i as i32 * (dot_w + dot_gap);
                let col = if i <= *step { p.accent } else { p.card_border };
                canvas.rounded_rect_alpha(
                    RECT {
                        left: dx,
                        top: y,
                        right: dx + dot_w,
                        bottom: y + dot_h,
                    },
                    ctx.dip(2),
                    col,
                    if i == *step { 255 } else { 150 },
                );
            }
            y += dot_h + ctx.dip(14);

            let (heading, sub) = match *step {
                0 => (
                    "Welcome to Clipvaz",
                    "Confirm your shortcut and startup preference (< 30 seconds).",
                ),
                1 => (
                    "Privacy & History Retention",
                    "Local-only by default. Choose how long to keep your text history.",
                ),
                _ => (
                    "Try Smart Inspector",
                    "Add 3 sample clips to preview swatches, conversions, and URL cleaning.",
                ),
            };
            canvas.text(
                ctx.fonts.body,
                p.fg,
                RECT {
                    left: m,
                    top: y,
                    right: width - m,
                    bottom: y + ctx.dip(22),
                },
                heading,
            );
            y += ctx.dip(22);
            canvas.text(
                ctx.fonts.small,
                p.muted,
                RECT {
                    left: m,
                    top: y,
                    right: width - m,
                    bottom: y + ctx.dip(20),
                },
                sub,
            );
            y += ctx.dip(28);

            let card_box = |canvas: &mut Canvas, top: i32, rows: i32| -> RECT {
                let rc = RECT {
                    left: m,
                    top,
                    right: width - m,
                    bottom: top + rows * row_h,
                };
                canvas.rounded_bordered_alpha(
                    rc,
                    ctx.dip(10),
                    p.card_well,
                    210,
                    p.card_border,
                    190,
                );
                rc
            };
            let ob_row = |g: RECT, idx: i32| RECT {
                left: g.left,
                top: g.top + idx * row_h,
                right: g.right,
                bottom: g.top + (idx + 1) * row_h,
            };

            match *step {
                0 => {
                    let g = card_box(canvas, y, 3);
                    let r0 = ob_row(g, 0);
                    let hk_lbl =
                        clipvaz_protocol::HotkeyPreset::from_slug_or_default(&sc.hotkey_preset)
                            .label();
                    let other_conflict = sc.hotkey_conflict && sc.hotkey_preset != "win_v";
                    let hk_sub = if other_conflict {
                        format!("{hk_lbl} is in use — click Change")
                    } else {
                        format!("{hk_lbl} — press anywhere to open")
                    };
                    paint_settings_group_row(
                        canvas,
                        ctx,
                        r0,
                        SettingsRowSpec {
                            icon: "\u{E765}",
                            title: "Set Shortcut",
                            subtitle: &hk_sub,
                            destructive: false,
                            top_divider: false,
                            right_reserve_dip: 88,
                        },
                    );
                    let ph = ctx.dip(24);
                    let py = (r0.top + r0.bottom - ph) / 2;
                    let change_w = ctx.dip(64);
                    let change_rc = RECT {
                        left: r0.right - ctx.dip(12) - change_w,
                        top: py,
                        right: r0.right - ctx.dip(12),
                        bottom: py + ph,
                    };
                    canvas.rounded_bordered_alpha(
                        change_rc,
                        ctx.dip(6),
                        p.bg,
                        225,
                        p.card_border,
                        190,
                    );
                    canvas.text_centered(ctx.fonts.micro, p.fg, change_rc, "Change");
                    hits.push((change_rc, SubViewHit::SettingsCycleHotkey));

                    let r1 = ob_row(g, 1);
                    paint_settings_group_row(
                        canvas,
                        ctx,
                        r1,
                        SettingsRowSpec {
                            icon: "\u{E7E8}",
                            title: "Start with Windows",
                            subtitle: "Keep background capture ready after sign-in",
                            destructive: false,
                            top_divider: true,
                            right_reserve_dip: 64,
                        },
                    );
                    paint_fluent_toggle(canvas, ctx, r1, ctx.state.autostart_enabled);
                    hits.push((r1, SubViewHit::SettingsToggleAutostart));

                    let r2 = ob_row(g, 2);
                    paint_settings_group_row(
                        canvas,
                        ctx,
                        r2,
                        SettingsRowSpec {
                            icon: "\u{E946}",
                            title: "Essential Shortcuts",
                            subtitle: "Space preview · ? guide · / tools · Esc back",
                            destructive: false,
                            top_divider: true,
                            right_reserve_dip: 16,
                        },
                    );
                }
                1 => {
                    let ret_card_h = row_h + ctx.dip(38);
                    let g_top = y;
                    let g_bot = g_top + row_h + ret_card_h;
                    let g = RECT {
                        left: m,
                        top: g_top,
                        right: width - m,
                        bottom: g_bot,
                    };
                    canvas.rounded_bordered_alpha(
                        g,
                        ctx.dip(10),
                        p.card_well,
                        210,
                        p.card_border,
                        190,
                    );
                    let r0 = ob_row(g, 0);
                    paint_settings_group_row(
                        canvas,
                        ctx,
                        r0,
                        SettingsRowSpec {
                            icon: "\u{E72E}",
                            title: "Clipboard History",
                            subtitle: "Local-only · skips password managers & private tabs",
                            destructive: false,
                            top_divider: false,
                            right_reserve_dip: 64,
                        },
                    );
                    let cap_on = ctx.state.capture == clipvaz_protocol::CaptureMode::Active;
                    paint_fluent_toggle(canvas, ctx, r0, cap_on);
                    hits.push((r0, SubViewHit::SettingsToggleCapture));

                    let r1 = ob_row(g, 1);
                    paint_settings_group_row(
                        canvas,
                        ctx,
                        r1,
                        SettingsRowSpec {
                            icon: "\u{E823}",
                            title: "Keep History For",
                            subtitle: "Favorites are never deleted automatically",
                            destructive: false,
                            top_divider: true,
                            right_reserve_dip: 16,
                        },
                    );

                    const RET_CHOICES: [(u32, &str); 4] =
                        [(30, "30d"), (90, "90d"), (180, "180d"), (0, "Unlimited")];
                    let pill_left = g.left + ctx.dip(48);
                    let pill_right = g.right - ctx.dip(12);
                    let gap = ctx.dip(6);
                    let chip_h = ctx.dip(26);
                    let chip_y = r1.bottom + ctx.dip(2);
                    let avail = (pill_right - pill_left - gap * 3).max(ctx.dip(160));
                    let chip_w = avail / 4;
                    for (idx, (days, lbl)) in RET_CHOICES.iter().enumerate() {
                        let x0 = pill_left + idx as i32 * (chip_w + gap);
                        let x1 = if idx == 3 { pill_right } else { x0 + chip_w };
                        let chip_rc = RECT {
                            left: x0,
                            top: chip_y,
                            right: x1,
                            bottom: chip_y + chip_h,
                        };
                        let active = sc.retention_text_days == *days;
                        if active {
                            canvas.rounded_rect_alpha(chip_rc, ctx.dip(6), p.accent, 235);
                            canvas.text_centered(
                                ctx.fonts.micro,
                                contrast_ink(p.accent),
                                chip_rc,
                                lbl,
                            );
                        } else {
                            canvas.rounded_bordered_alpha(
                                chip_rc,
                                ctx.dip(6),
                                p.bg,
                                215,
                                p.card_border,
                                185,
                            );
                            canvas.text_centered(ctx.fonts.micro, p.fg, chip_rc, lbl);
                        }
                        hits.push((chip_rc, SubViewHit::SetTextRetentionDays(*days)));
                    }

                    let link_rc = RECT {
                        left: m,
                        top: g.bottom + ctx.dip(10),
                        right: m + ctx.dip(172),
                        bottom: g.bottom + ctx.dip(30),
                    };
                    canvas.text(
                        ctx.fonts.micro,
                        p.accent,
                        link_rc,
                        "Read full Privacy Policy →",
                    );
                    hits.push((link_rc, SubViewHit::SettingsOpenPrivacyPolicy));
                }
                _ => {
                    let g = card_box(canvas, y, 3);
                    let r0 = ob_row(g, 0);
                    paint_settings_group_row(
                        canvas,
                        ctx,
                        r0,
                        SettingsRowSpec {
                            icon: "",
                            title: "#10B981",
                            subtitle: "Emerald color swatch & format converter",
                            destructive: false,
                            top_divider: false,
                            right_reserve_dip: 16,
                        },
                    );
                    let sw_sz = ctx.dip(22);
                    let sw_x = r0.left + ctx.dip(14);
                    let sw_y = (r0.top + r0.bottom - sw_sz) / 2;
                    canvas.rounded_bordered_alpha(
                        RECT {
                            left: sw_x,
                            top: sw_y,
                            right: sw_x + sw_sz,
                            bottom: sw_y + sw_sz,
                        },
                        ctx.dip(5),
                        0x10B981,
                        255,
                        p.card_border,
                        180,
                    );
                    let r1 = ob_row(g, 1);
                    paint_settings_group_row(
                        canvas,
                        ctx,
                        r1,
                        SettingsRowSpec {
                            icon: "\u{E9CA}",
                            title: "36.5c",
                            subtitle: "Instant °C ↔ °F temperature conversion",
                            destructive: false,
                            top_divider: true,
                            right_reserve_dip: 16,
                        },
                    );
                    let r2 = ob_row(g, 2);
                    paint_settings_group_row(
                        canvas,
                        ctx,
                        r2,
                        SettingsRowSpec {
                            icon: "\u{E71B}",
                            title: "https://clipvaz.app/docs?utm_source=…",
                            subtitle: "One-click tracking parameter cleaner",
                            destructive: false,
                            top_divider: true,
                            right_reserve_dip: 16,
                        },
                    );
                    y = g.bottom + card_gap + ctx.dip(6);
                    let bh = ctx.dip(30);
                    let has_samples = ctx.state.items.iter().any(|i| {
                        let pv = i.preview.as_str();
                        pv.contains("#10B981") || pv.contains("clipvaz.app/docs")
                    });
                    let bw = ctx.dip(if has_samples { 150 } else { 144 });
                    let seed_rc = RECT {
                        left: m,
                        top: y,
                        right: m + bw,
                        bottom: y + bh,
                    };
                    let clr_rc = RECT {
                        left: seed_rc.right + ctx.dip(8),
                        top: y,
                        right: seed_rc.right + ctx.dip(8) + ctx.dip(116),
                        bottom: y + bh,
                    };
                    if has_samples {
                        canvas.rounded_bordered_alpha(
                            seed_rc,
                            ctx.dip(7),
                            p.card_well,
                            225,
                            p.accent,
                            180,
                        );
                        canvas.text_centered(
                            ctx.fonts.small,
                            p.accent,
                            seed_rc,
                            "✓ 3 Samples Added",
                        );
                        canvas.rounded_bordered_alpha(
                            clr_rc,
                            ctx.dip(7),
                            p.card_well,
                            220,
                            p.card_border,
                            190,
                        );
                        canvas.text_centered(ctx.fonts.small, p.fg, clr_rc, "Clear Samples");
                        hits.push((clr_rc, SubViewHit::OnboardingClearSamples));
                    } else {
                        canvas.rounded_rect_alpha(seed_rc, ctx.dip(7), p.accent, 235);
                        canvas.text_centered(
                            ctx.fonts.small,
                            contrast_ink(p.accent),
                            seed_rc,
                            "Add 3 Sample Clips",
                        );
                        hits.push((seed_rc, SubViewHit::OnboardingSeedSamples));
                    }
                }
            }

            if let Some(ref notice) = ctx.state.notice {
                canvas.text(
                    ctx.fonts.micro,
                    p.accent,
                    RECT {
                        left: m,
                        top: foot_top - ctx.dip(24),
                        right: width - m,
                        bottom: foot_top - ctx.dip(6),
                    },
                    notice,
                );
            }

            // Footer navigation: Skip | Back | Next / Done
            let btn_h = ctx.dip(26);
            let btn_y = foot_top + (FOOTER_H_DIP * ctx.effective_dpi() / 96 - btn_h) / 2;
            let skip_rc = RECT {
                left: m,
                top: btn_y,
                right: m + ctx.dip(58),
                bottom: btn_y + btn_h,
            };
            canvas.text_centered(ctx.fonts.small, p.muted, skip_rc, "Skip");
            hits.push((skip_rc, SubViewHit::OnboardingSkip));

            let primary_rc = RECT {
                left: width - m - ctx.dip(88),
                top: btn_y,
                right: width - m,
                bottom: btn_y + btn_h,
            };
            canvas.rounded_rect_alpha(primary_rc, ctx.dip(6), p.accent, 240);
            if *step < 2 {
                canvas.text_centered(ctx.fonts.small, contrast_ink(p.accent), primary_rc, "Next");
                hits.push((primary_rc, SubViewHit::OnboardingNext));
            } else {
                canvas.text_centered(
                    ctx.fonts.small,
                    contrast_ink(p.accent),
                    primary_rc,
                    "Get Started",
                );
                hits.push((primary_rc, SubViewHit::OnboardingDone));
            }
            if *step > 0 {
                let back_rc = RECT {
                    left: primary_rc.left - ctx.dip(8) - ctx.dip(68),
                    top: btn_y,
                    right: primary_rc.left - ctx.dip(8),
                    bottom: btn_y + btn_h,
                };
                canvas.rounded_bordered_alpha(back_rc, ctx.dip(6), p.bg, 220, p.card_border, 190);
                canvas.text_centered(ctx.fonts.small, p.fg, back_rc, "Back");
                hits.push((back_rc, SubViewHit::OnboardingPrev));
            }
        }
    }

    hits
}

/// Paints an in-window centered `OverlaySheet` over a dimmed backdrop inside the main popup.
pub(crate) fn paint_overlay_sheet(
    canvas: &mut Canvas,
    ctx: &WindowCtx,
    width: i32,
    height: i32,
) -> Vec<(RECT, SubViewHit)> {
    let mut hits = Vec::new();
    let Some(sheet) = ctx.view_stack.overlay() else {
        return hits;
    };
    let p = ctx.palette;

    // Dimmed backdrop covering the entire main window
    canvas.fill_rect_alpha(
        RECT {
            left: 0,
            top: 0,
            right: width,
            bottom: height,
        },
        0x000000,
        165,
    );

    let layout = crate::view_router::overlay_layout(sheet, width, height, |v| ctx.dip(v));
    let crc = layout.card_rc;
    match sheet {
        OverlaySheet::Confirm(c) => {
            let border = if c.destructive {
                0xEF4444
            } else {
                p.card_border
            };
            canvas.rounded_bordered_alpha(crc, ctx.dip(10), p.bg, 252, border, 235);
            canvas.text(
                ctx.fonts.label,
                if c.destructive { 0xEF4444 } else { p.fg },
                RECT {
                    left: crc.left + ctx.dip(14),
                    top: crc.top + ctx.dip(12),
                    right: crc.right - ctx.dip(14),
                    bottom: crc.top + ctx.dip(34),
                },
                &c.title,
            );
            canvas.text_wrapped(
                ctx.fonts.small,
                p.secondary,
                RECT {
                    left: crc.left + ctx.dip(14),
                    top: crc.top + ctx.dip(38),
                    right: crc.right - ctx.dip(14),
                    bottom: crc.bottom - ctx.dip(44),
                },
                &c.body,
            );
            let btn_h = ctx.dip(28);
            let btn_y = crc.bottom - ctx.dip(12) - btn_h;
            let ok_w = ctx.dip(96);
            let ok_rc = RECT {
                left: crc.right - ctx.dip(14) - ok_w,
                top: btn_y,
                right: crc.right - ctx.dip(14),
                bottom: btn_y + btn_h,
            };
            let ok_bg = if c.destructive { 0xDC2626 } else { p.accent };
            canvas.rounded_rect_alpha(ok_rc, ctx.dip(6), ok_bg, 255);
            canvas.text_centered(
                ctx.fonts.small,
                contrast_ink(ok_bg),
                ok_rc,
                &c.confirm_label,
            );
            hits.push((ok_rc, SubViewHit::ConfirmAccept(c.action.clone())));

            if let Some(ref cancel_lbl) = c.cancel_label {
                let cancel_w = ctx.dip(84);
                let cancel_rc = RECT {
                    left: ok_rc.left - ctx.dip(8) - cancel_w,
                    top: btn_y,
                    right: ok_rc.left - ctx.dip(8),
                    bottom: btn_y + btn_h,
                };
                canvas.rounded_bordered_alpha(
                    cancel_rc,
                    ctx.dip(6),
                    p.card_well,
                    235,
                    p.card_border,
                    200,
                );
                canvas.text_centered(ctx.fonts.small, p.fg, cancel_rc, cancel_lbl);
                hits.push((cancel_rc, SubViewHit::ConfirmCancel(None)));
            }
        }
        OverlaySheet::TemplateVars(tv) => {
            canvas.rounded_bordered_alpha(crc, ctx.dip(10), p.bg, 252, p.accent, 235);
            let step_lbl = format!(
                "{} ({}/{})",
                tv.template_title,
                (tv.active_idx + 1).min(tv.variables.len().max(1)),
                tv.variables.len().max(1)
            );
            canvas.text(
                ctx.fonts.label,
                p.fg,
                RECT {
                    left: crc.left + ctx.dip(14),
                    top: crc.top + ctx.dip(12),
                    right: crc.right - ctx.dip(14),
                    bottom: crc.top + ctx.dip(32),
                },
                &step_lbl,
            );
            let var_name = tv
                .variables
                .get(tv.active_idx)
                .map(String::as_str)
                .unwrap_or("value");
            let prompt = format!("Fill in \"{var_name}\":");
            canvas.text(
                ctx.fonts.micro,
                p.muted,
                RECT {
                    left: crc.left + ctx.dip(14),
                    top: crc.top + ctx.dip(36),
                    right: crc.right - ctx.dip(14),
                    bottom: crc.top + ctx.dip(52),
                },
                &prompt,
            );
            paint_input_box(
                canvas,
                ctx,
                RECT {
                    left: crc.left + ctx.dip(14),
                    top: crc.top + ctx.dip(54),
                    right: crc.right - ctx.dip(14),
                    bottom: crc.top + ctx.dip(84),
                },
            );
            if let Some(opts) = tv.options.get(tv.active_idx).filter(|o| !o.is_empty()) {
                let cur_val = tv
                    .values
                    .get(tv.active_idx)
                    .map(String::as_str)
                    .unwrap_or("");
                let mut ox = crc.left + ctx.dip(14);
                let oy = crc.top + ctx.dip(86);
                let oh = ctx.dip(22);
                for (oi, opt) in opts.iter().enumerate() {
                    let ow = (ctx.dip(opt.chars().count() as i32 * 7 + 16))
                        .clamp(ctx.dip(44), ctx.dip(120));
                    if ox + ow > crc.right - ctx.dip(14) {
                        break;
                    }
                    let orc = RECT {
                        left: ox,
                        top: oy,
                        right: ox + ow,
                        bottom: oy + oh,
                    };
                    let selected = opt == cur_val;
                    canvas.rounded_bordered_alpha(
                        orc,
                        ctx.dip(10),
                        if selected { p.accent } else { p.card_well },
                        if selected { 48 } else { 225 },
                        if selected { p.accent } else { p.card_border },
                        210,
                    );
                    canvas.text_centered(
                        ctx.fonts.micro,
                        if selected { p.accent } else { p.fg },
                        orc,
                        opt,
                    );
                    hits.push((orc, SubViewHit::TemplateVarPickOption(oi)));
                    ox += ow + ctx.dip(5);
                }
            }
            let btn_h = ctx.dip(28);
            let btn_y = crc.bottom - ctx.dip(12) - btn_h;
            let next_lbl = if tv.active_idx + 1 >= tv.variables.len() {
                "Paste ↵"
            } else {
                "Next ↵"
            };
            let ok_rc = RECT {
                left: crc.right - ctx.dip(14) - ctx.dip(88),
                top: btn_y,
                right: crc.right - ctx.dip(14),
                bottom: btn_y + btn_h,
            };
            canvas.rounded_rect_alpha(ok_rc, ctx.dip(6), p.accent, 255);
            canvas.text_centered(ctx.fonts.small, contrast_ink(p.accent), ok_rc, next_lbl);
            hits.push((ok_rc, SubViewHit::TemplateVarsNext));

            let cancel_rc = RECT {
                left: ok_rc.left - ctx.dip(8) - ctx.dip(76),
                top: btn_y,
                right: ok_rc.left - ctx.dip(8),
                bottom: btn_y + btn_h,
            };
            canvas.rounded_bordered_alpha(
                cancel_rc,
                ctx.dip(6),
                p.card_well,
                235,
                p.card_border,
                200,
            );
            canvas.text_centered(ctx.fonts.small, p.fg, cancel_rc, "Cancel");
            hits.push((cancel_rc, SubViewHit::TemplateVarsCancel));
        }
        OverlaySheet::RenameSession(rs) => {
            canvas.rounded_bordered_alpha(crc, ctx.dip(10), p.bg, 252, p.accent, 235);
            canvas.text(
                ctx.fonts.label,
                p.fg,
                RECT {
                    left: crc.left + ctx.dip(14),
                    top: crc.top + ctx.dip(12),
                    right: crc.right - ctx.dip(14),
                    bottom: crc.top + ctx.dip(32),
                },
                "Rename Session",
            );
            canvas.text(
                ctx.fonts.micro,
                p.muted,
                RECT {
                    left: crc.left + ctx.dip(14),
                    top: crc.top + ctx.dip(36),
                    right: crc.right - ctx.dip(14),
                    bottom: crc.top + ctx.dip(52),
                },
                "Enter a new name for this session:",
            );
            if let Some(ref err) = rs.error {
                canvas.text(
                    ctx.fonts.micro,
                    0xEF4444,
                    RECT {
                        left: crc.left + ctx.dip(14),
                        top: crc.top + ctx.dip(88),
                        right: crc.right - ctx.dip(14),
                        bottom: crc.top + ctx.dip(108),
                    },
                    err,
                );
            }
            paint_input_box(
                canvas,
                ctx,
                RECT {
                    left: crc.left + ctx.dip(14),
                    top: crc.top + ctx.dip(54),
                    right: crc.right - ctx.dip(14),
                    bottom: crc.top + ctx.dip(86),
                },
            );
            let btn_h = ctx.dip(28);
            let btn_y = crc.bottom - ctx.dip(12) - btn_h;
            let ok_rc = RECT {
                left: crc.right - ctx.dip(14) - ctx.dip(84),
                top: btn_y,
                right: crc.right - ctx.dip(14),
                bottom: btn_y + btn_h,
            };
            canvas.rounded_rect_alpha(ok_rc, ctx.dip(6), p.accent, 255);
            canvas.text_centered(ctx.fonts.small, contrast_ink(p.accent), ok_rc, "Save ↵");
            hits.push((ok_rc, SubViewHit::RenameSessionSave));
            let cancel_rc = RECT {
                left: ok_rc.left - ctx.dip(8) - ctx.dip(76),
                top: btn_y,
                right: ok_rc.left - ctx.dip(8),
                bottom: btn_y + btn_h,
            };
            canvas.rounded_bordered_alpha(
                cancel_rc,
                ctx.dip(6),
                p.card_well,
                235,
                p.card_border,
                180,
            );
            canvas.text_centered(ctx.fonts.small, p.muted, cancel_rc, "Cancel");
            hits.push((cancel_rc, SubViewHit::RenameSessionCancel));
        }
        OverlaySheet::ClipNote(_cn) => {
            canvas.rounded_bordered_alpha(crc, ctx.dip(10), p.bg, 252, p.accent, 235);
            canvas.text(
                ctx.fonts.label,
                p.fg,
                RECT {
                    left: crc.left + ctx.dip(14),
                    top: crc.top + ctx.dip(12),
                    right: crc.right - ctx.dip(14),
                    bottom: crc.top + ctx.dip(32),
                },
                "Clip Label",
            );
            canvas.text(
                ctx.fonts.micro,
                p.muted,
                RECT {
                    left: crc.left + ctx.dip(14),
                    top: crc.top + ctx.dip(36),
                    right: crc.right - ctx.dip(14),
                    bottom: crc.top + ctx.dip(52),
                },
                "Name this clip to find it faster (empty to remove):",
            );
            paint_input_box(
                canvas,
                ctx,
                RECT {
                    left: crc.left + ctx.dip(14),
                    top: crc.top + ctx.dip(54),
                    right: crc.right - ctx.dip(14),
                    bottom: crc.top + ctx.dip(84),
                },
            );
            let btn_h = ctx.dip(28);
            let btn_y = crc.bottom - ctx.dip(12) - btn_h;
            let ok_rc = RECT {
                left: crc.right - ctx.dip(14) - ctx.dip(84),
                top: btn_y,
                right: crc.right - ctx.dip(14),
                bottom: btn_y + btn_h,
            };
            canvas.rounded_rect_alpha(ok_rc, ctx.dip(6), p.accent, 255);
            canvas.text_centered(ctx.fonts.small, contrast_ink(p.accent), ok_rc, "Save ↵");
            hits.push((ok_rc, SubViewHit::ClipNoteSave));

            let cancel_rc = RECT {
                left: ok_rc.left - ctx.dip(8) - ctx.dip(76),
                top: btn_y,
                right: ok_rc.left - ctx.dip(8),
                bottom: btn_y + btn_h,
            };
            canvas.rounded_bordered_alpha(
                cancel_rc,
                ctx.dip(6),
                p.card_well,
                235,
                p.card_border,
                180,
            );
            canvas.text_centered(ctx.fonts.small, p.muted, cancel_rc, "Cancel");
            hits.push((cancel_rc, SubViewHit::ClipNoteCancel));
        }
        OverlaySheet::ConvertPrompt(cp) => {
            let is_two = matches!(cp.mode, crate::view_router::ConvertPromptMode::WavTrim);
            canvas.rounded_bordered_alpha(crc, ctx.dip(10), p.bg, 252, p.accent, 235);
            let (title, mode_lbl, lbl1, lbl2) = match cp.mode {
                crate::view_router::ConvertPromptMode::PdfPages { keep: true } => {
                    ("PDF Pages", "Mode: Keep", "Pages (e.g. 1, 3-5)", "")
                }
                crate::view_router::ConvertPromptMode::PdfPages { keep: false } => (
                    "PDF Pages",
                    "Mode: Delete",
                    "Pages to delete (e.g. 2, 4-6)",
                    "",
                ),
                crate::view_router::ConvertPromptMode::WavTrim => (
                    "Trim or Split Audio",
                    "Mode: Trim",
                    "Start (MM:SS)",
                    "End (MM:SS)",
                ),
                crate::view_router::ConvertPromptMode::WavSplit => {
                    ("Trim or Split Audio", "Mode: Split", "Split at (MM:SS)", "")
                }
            };
            canvas.text(
                ctx.fonts.label,
                p.fg,
                RECT {
                    left: crc.left + ctx.dip(14),
                    top: crc.top + ctx.dip(12),
                    right: crc.right - ctx.dip(116),
                    bottom: crc.top + ctx.dip(32),
                },
                title,
            );
            let mode_rc = RECT {
                left: crc.right - ctx.dip(14) - ctx.dip(98),
                top: crc.top + ctx.dip(11),
                right: crc.right - ctx.dip(14),
                bottom: crc.top + ctx.dip(33),
            };
            canvas.rounded_bordered_alpha(mode_rc, ctx.dip(5), p.card_well, 235, p.accent, 145);
            draw_label_with_chevron(canvas, ctx, mode_rc, p.accent, p.accent, mode_lbl);
            hits.push((mode_rc, SubViewHit::ConvertPromptToggleMode));

            canvas.text(
                ctx.fonts.micro,
                p.muted,
                RECT {
                    left: crc.left + ctx.dip(14),
                    top: crc.top + ctx.dip(38),
                    right: crc.right - ctx.dip(14),
                    bottom: crc.top + ctx.dip(54),
                },
                lbl1,
            );
            paint_input_box(
                canvas,
                ctx,
                RECT {
                    left: crc.left + ctx.dip(14),
                    top: crc.top + ctx.dip(54),
                    right: crc.right - ctx.dip(14),
                    bottom: crc.top + ctx.dip(86),
                },
            );
            if is_two {
                canvas.text(
                    ctx.fonts.micro,
                    p.muted,
                    RECT {
                        left: crc.left + ctx.dip(14),
                        top: crc.top + ctx.dip(90),
                        right: crc.right - ctx.dip(14),
                        bottom: crc.top + ctx.dip(106),
                    },
                    lbl2,
                );
                paint_input_box(
                    canvas,
                    ctx,
                    RECT {
                        left: crc.left + ctx.dip(14),
                        top: crc.top + ctx.dip(106),
                        right: crc.right - ctx.dip(14),
                        bottom: crc.top + ctx.dip(138),
                    },
                );
            }
            if let Some(ref err) = cp.error {
                let err_top = crc.top + ctx.dip(if is_two { 138 } else { 88 });
                canvas.text(
                    ctx.fonts.micro,
                    0xf87171,
                    RECT {
                        left: crc.left + ctx.dip(14),
                        top: err_top,
                        right: crc.right - ctx.dip(14),
                        bottom: err_top + ctx.dip(22),
                    },
                    err,
                );
            }
            let btn_h = ctx.dip(28);
            let btn_y = crc.bottom - ctx.dip(12) - btn_h;
            let ok_rc = RECT {
                left: crc.right - ctx.dip(14) - ctx.dip(84),
                top: btn_y,
                right: crc.right - ctx.dip(14),
                bottom: btn_y + btn_h,
            };
            canvas.rounded_rect_alpha(ok_rc, ctx.dip(6), p.accent, 255);
            canvas.text_centered(ctx.fonts.small, contrast_ink(p.accent), ok_rc, "Apply ↵");
            hits.push((ok_rc, SubViewHit::ConvertPromptSubmit));

            let cancel_rc = RECT {
                left: ok_rc.left - ctx.dip(8) - ctx.dip(76),
                top: btn_y,
                right: ok_rc.left - ctx.dip(8),
                bottom: btn_y + btn_h,
            };
            canvas.rounded_bordered_alpha(
                cancel_rc,
                ctx.dip(6),
                p.card_well,
                235,
                p.card_border,
                180,
            );
            canvas.text_centered(ctx.fonts.small, p.muted, cancel_rc, "Cancel");
            hits.push((cancel_rc, SubViewHit::ConvertPromptCancel));
        }
        OverlaySheet::WorkspaceName(ws) => {
            canvas.rounded_bordered_alpha(crc, ctx.dip(10), p.bg, 252, p.accent, 235);
            let title = if ws.editing_id.is_some() {
                "Rename Workspace"
            } else {
                "New Workspace"
            };
            canvas.text(
                ctx.fonts.label,
                p.fg,
                RECT {
                    left: crc.left + ctx.dip(14),
                    top: crc.top + ctx.dip(12),
                    right: crc.right - ctx.dip(110),
                    bottom: crc.top + ctx.dip(32),
                },
                title,
            );
            let accent = clipvaz_core::workspace::WorkspaceAccent::from_str_lossy(&ws.accent_color);
            let dot_rc = RECT {
                left: crc.right - ctx.dip(14) - ctx.dip(86),
                top: crc.top + ctx.dip(11),
                right: crc.right - ctx.dip(14),
                bottom: crc.top + ctx.dip(33),
            };
            canvas.rounded_bordered_alpha(
                dot_rc,
                ctx.dip(5),
                p.card_well,
                235,
                accent.rgb_hex(),
                190,
            );
            let color_lbl = {
                let raw = accent.as_str();
                let mut ch = raw.chars();
                match ch.next() {
                    Some(c) => format!("{}{}", c.to_ascii_uppercase(), ch.as_str()),
                    None => "Emerald".to_owned(),
                }
            };
            let dot_sz = ctx.dip(6);
            let dot_y = (dot_rc.top + dot_rc.bottom - dot_sz) / 2;
            canvas.rounded_rect_alpha(
                RECT {
                    left: dot_rc.left + ctx.dip(7),
                    top: dot_y,
                    right: dot_rc.left + ctx.dip(7) + dot_sz,
                    bottom: dot_y + dot_sz,
                },
                ctx.dip(3),
                accent.rgb_hex(),
                245,
            );
            draw_label_with_chevron(
                canvas,
                ctx,
                RECT {
                    left: dot_rc.left + ctx.dip(12),
                    top: dot_rc.top,
                    right: dot_rc.right,
                    bottom: dot_rc.bottom,
                },
                accent.rgb_hex(),
                accent.rgb_hex(),
                &color_lbl,
            );
            hits.push((dot_rc, SubViewHit::WorkspaceNameCycleColor));
            canvas.text(
                ctx.fonts.micro,
                p.muted,
                RECT {
                    left: crc.left + ctx.dip(14),
                    top: crc.top + ctx.dip(38),
                    right: crc.right - ctx.dip(14),
                    bottom: crc.top + ctx.dip(54),
                },
                "Name (max 24 chars, e.g. Work, Client):",
            );
            paint_input_box(
                canvas,
                ctx,
                RECT {
                    left: crc.left + ctx.dip(14),
                    top: crc.top + ctx.dip(54),
                    right: crc.right - ctx.dip(14),
                    bottom: crc.top + ctx.dip(86),
                },
            );
            if let Some(ref err) = ws.error {
                canvas.text(
                    ctx.fonts.micro,
                    0xf87171,
                    RECT {
                        left: crc.left + ctx.dip(14),
                        top: crc.top + ctx.dip(88),
                        right: crc.right - ctx.dip(14),
                        bottom: crc.top + ctx.dip(108),
                    },
                    err,
                );
            }
            let btn_h = ctx.dip(28);
            let btn_y = crc.bottom - ctx.dip(12) - btn_h;
            let ok_rc = RECT {
                left: crc.right - ctx.dip(14) - ctx.dip(84),
                top: btn_y,
                right: crc.right - ctx.dip(14),
                bottom: btn_y + btn_h,
            };
            canvas.rounded_rect_alpha(ok_rc, ctx.dip(6), p.accent, 255);
            canvas.text_centered(ctx.fonts.small, contrast_ink(p.accent), ok_rc, "Save ↵");
            hits.push((ok_rc, SubViewHit::WorkspaceNameSave));
            let cancel_rc = RECT {
                left: ok_rc.left - ctx.dip(8) - ctx.dip(76),
                top: btn_y,
                right: ok_rc.left - ctx.dip(8),
                bottom: btn_y + btn_h,
            };
            canvas.rounded_bordered_alpha(
                cancel_rc,
                ctx.dip(6),
                p.card_well,
                235,
                p.card_border,
                180,
            );
            canvas.text_centered(ctx.fonts.small, p.muted, cancel_rc, "Cancel");
            hits.push((cancel_rc, SubViewHit::WorkspaceNameCancel));
        }
        OverlaySheet::BackupPassphrase(bp) => {
            canvas.rounded_bordered_alpha(crc, ctx.dip(10), p.bg, 252, p.accent, 235);
            canvas.text(
                ctx.fonts.label,
                p.fg,
                RECT {
                    left: crc.left + ctx.dip(14),
                    top: crc.top + ctx.dip(12),
                    right: crc.right - ctx.dip(14),
                    bottom: crc.top + ctx.dip(32),
                },
                if bp.is_export {
                    "Protect Backup with Password"
                } else {
                    "Unlock Backup"
                },
            );
            canvas.text(
                ctx.fonts.micro,
                p.muted,
                RECT {
                    left: crc.left + ctx.dip(14),
                    top: crc.top + ctx.dip(36),
                    right: crc.right - ctx.dip(14),
                    bottom: crc.top + ctx.dip(52),
                },
                "Enter a password (8+ characters):",
            );
            paint_input_box(
                canvas,
                ctx,
                RECT {
                    left: crc.left + ctx.dip(14),
                    top: crc.top + ctx.dip(56),
                    right: crc.right - ctx.dip(14),
                    bottom: crc.top + ctx.dip(88),
                },
            );
            if let Some(ref err) = bp.error {
                canvas.text(
                    ctx.fonts.micro,
                    0xEF4444,
                    RECT {
                        left: crc.left + ctx.dip(14),
                        top: crc.top + ctx.dip(92),
                        right: crc.right - ctx.dip(14),
                        bottom: crc.top + ctx.dip(108),
                    },
                    err,
                );
            }
            let btn_h = ctx.dip(28);
            let btn_y = crc.bottom - ctx.dip(12) - btn_h;
            let ok_rc = RECT {
                left: crc.right - ctx.dip(14) - ctx.dip(92),
                top: btn_y,
                right: crc.right - ctx.dip(14),
                bottom: btn_y + btn_h,
            };
            canvas.rounded_rect_alpha(ok_rc, ctx.dip(6), p.accent, 255);
            canvas.text_centered(
                ctx.fonts.small,
                contrast_ink(p.accent),
                ok_rc,
                if bp.is_export {
                    "Save ↵"
                } else {
                    "Restore ↵"
                },
            );
            hits.push((ok_rc, SubViewHit::BackupPassSubmit));

            let cancel_rc = RECT {
                left: ok_rc.left - ctx.dip(8) - ctx.dip(76),
                top: btn_y,
                right: ok_rc.left - ctx.dip(8),
                bottom: btn_y + btn_h,
            };
            canvas.rounded_bordered_alpha(
                cancel_rc,
                ctx.dip(6),
                p.card_well,
                235,
                p.card_border,
                180,
            );
            canvas.text_centered(ctx.fonts.small, p.muted, cancel_rc, "Cancel");
            hits.push((cancel_rc, SubViewHit::BackupPassCancel));
        }
    }

    hits
}

/// Maps active `OverlaySheet` / `Route` keyboard Enter submits to their primary `SubViewHit`.
pub(crate) fn primary_submit_hit(
    overlay: Option<&OverlaySheet>,
    route: &Route,
    ctrl_down: bool,
) -> Option<SubViewHit> {
    if let Some(sheet) = overlay {
        return match sheet {
            OverlaySheet::TemplateVars(_) => Some(SubViewHit::TemplateVarsNext),
            OverlaySheet::ClipNote(_) => Some(SubViewHit::ClipNoteSave),
            OverlaySheet::ConvertPrompt(_) => Some(SubViewHit::ConvertPromptSubmit),
            OverlaySheet::RenameSession(_) => Some(SubViewHit::RenameSessionSave),
            OverlaySheet::WorkspaceName(_) => Some(SubViewHit::WorkspaceNameSave),
            OverlaySheet::BackupPassphrase(_) => Some(SubViewHit::BackupPassSubmit),
            OverlaySheet::Confirm(_) => None,
        };
    }
    match route {
        Route::TemplateEditor(_) if ctrl_down => Some(SubViewHit::TemplateSave),
        Route::OcrView(_) if ctrl_down => Some(SubViewHit::OcrPaste),
        Route::PickView(_) => Some(SubViewHit::PickPaste),
        Route::SnipView(_) => Some(SubViewHit::SnipPaste),
        _ => None,
    }
}

struct SettingsRowSpec<'a> {
    icon: &'a str,
    title: &'a str,
    subtitle: &'a str,
    destructive: bool,
    top_divider: bool,
    right_reserve_dip: i32,
}

fn paint_input_box(canvas: &mut Canvas, ctx: &WindowCtx, rc: RECT) {
    let field_bg = crate::render::Palette::field_bg(ctx.dark);
    let field_border = crate::render::Palette::field_border(ctx.dark);
    canvas.rounded_bordered_alpha(rc, ctx.dip(7), field_bg, 255, field_border, 220);
}

fn paint_settings_group_row(
    canvas: &mut Canvas,
    ctx: &WindowCtx,
    rc: RECT,
    spec: SettingsRowSpec<'_>,
) {
    let p = ctx.palette;
    let icon_sz = ctx.dip(26);
    let ix = rc.left + ctx.dip(12);
    let iy = (rc.top + rc.bottom - icon_sz) / 2;
    let tx = ix + icon_sz + ctx.dip(10);
    if spec.top_divider {
        canvas.fill_rect_alpha(
            RECT {
                left: tx,
                top: rc.top,
                right: rc.right - ctx.dip(12),
                bottom: rc.top + 1,
            },
            p.card_border,
            115,
        );
    }
    let icon_rc = RECT {
        left: ix,
        top: iy,
        right: ix + icon_sz,
        bottom: iy + icon_sz,
    };
    canvas.rounded_rect_alpha(
        icon_rc,
        ctx.dip(6),
        if spec.destructive { 0xEF4444 } else { p.bg },
        if spec.destructive { 28 } else { 175 },
    );
    canvas.text_centered(
        ctx.fonts.icon,
        if spec.destructive { 0xEF4444 } else { p.muted },
        icon_rc,
        spec.icon,
    );
    let tr = rc.right - ctx.dip(spec.right_reserve_dip.max(16));
    canvas.text(
        ctx.fonts.small,
        if spec.destructive { 0xEF4444 } else { p.fg },
        RECT {
            left: tx,
            top: rc.top + ctx.dip(7),
            right: tr,
            bottom: rc.top + ctx.dip(24),
        },
        spec.title,
    );
    canvas.text(
        ctx.fonts.micro,
        p.muted,
        RECT {
            left: tx,
            top: rc.top + ctx.dip(24),
            right: tr,
            bottom: rc.bottom - ctx.dip(6),
        },
        spec.subtitle,
    );
}

fn paint_settings_dropdown(
    canvas: &mut Canvas,
    ctx: &WindowCtx,
    row_rc: RECT,
    label: &str,
    pill_w: i32,
) {
    let p = ctx.palette;
    let ph = ctx.dip(26);
    let py = (row_rc.top + row_rc.bottom - ph) / 2;
    let pill = RECT {
        left: row_rc.right - ctx.dip(12) - pill_w,
        top: py,
        right: row_rc.right - ctx.dip(12),
        bottom: py + ph,
    };
    canvas.rounded_bordered_alpha(pill, ctx.dip(6), p.bg, 230, p.card_border, 195);
    let chev_w = ctx.dip(16);
    let lbl_rc = RECT {
        left: pill.left + ctx.dip(8),
        top: pill.top,
        right: pill.right - chev_w,
        bottom: pill.bottom,
    };
    canvas.text(ctx.fonts.micro, p.fg, lbl_rc, label);
    let chev_rc = RECT {
        left: pill.right - chev_w - ctx.dip(2),
        top: pill.top,
        right: pill.right - ctx.dip(2),
        bottom: pill.bottom,
    };
    canvas.text_centered(ctx.fonts.icon_small, p.muted, chev_rc, "\u{E70D}");
}

fn paint_settings_pill_wide(
    canvas: &mut Canvas,
    ctx: &WindowCtx,
    row_rc: RECT,
    label: &str,
    pill_w: i32,
    destructive: bool,
) {
    let p = ctx.palette;
    let ph = ctx.dip(24);
    let py = (row_rc.top + row_rc.bottom - ph) / 2;
    let pill = RECT {
        left: row_rc.right - ctx.dip(12) - pill_w,
        top: py,
        right: row_rc.right - ctx.dip(12),
        bottom: py + ph,
    };
    canvas.rounded_bordered_alpha(
        pill,
        ctx.dip(6),
        p.bg,
        225,
        if destructive { 0xEF4444 } else { p.card_border },
        190,
    );
    canvas.text_centered(
        ctx.fonts.micro,
        if destructive { 0xEF4444 } else { p.accent },
        pill,
        label,
    );
}

fn paint_fluent_toggle(canvas: &mut Canvas, ctx: &WindowCtx, row_rc: RECT, on: bool) {
    let p = ctx.palette;
    let tw = ctx.dip(38);
    let th = ctx.dip(20);
    let ty = (row_rc.top + row_rc.bottom - th) / 2;
    let track = RECT {
        left: row_rc.right - ctx.dip(12) - tw,
        top: ty,
        right: row_rc.right - ctx.dip(12),
        bottom: ty + th,
    };
    let track_bg = if on { p.accent } else { p.bg };
    let track_border = if on { p.accent } else { p.card_border };
    canvas.rounded_bordered_alpha(track, th / 2, track_bg, 255, track_border, 220);
    let knob = ctx.dip(14);
    let kx = if on {
        track.right - ctx.dip(3) - knob
    } else {
        track.left + ctx.dip(3)
    };
    let ky = ty + (th - knob) / 2;
    let knob_col = if on { contrast_ink(p.accent) } else { p.muted };
    canvas.rounded_rect_alpha(
        RECT {
            left: kx,
            top: ky,
            right: kx + knob,
            bottom: ky + knob,
        },
        knob / 2,
        knob_col,
        255,
    );
}
