//! Single-source-of-truth layout geometry and row formatting helpers for `clipvaz-ui`.
//! Eliminates duplicated hit-test / paint coordinate math across `popup.rs`.

use clipvaz_core::file_list::{FilePreviewCategory, classify_file_path};
use clipvaz_core::rich_preview::{PreviewBlock, RichPreviewDoc, RichPreviewKind};
use clipvaz_protocol::{ClipSummaryDto, WireClipKind};
use windows_sys::Win32::Foundation::RECT;

use crate::popup_state::{CategoryCounts, ClipKindFilter, estimate_preview_lines};
use crate::ui_prefs::{PREVIEW_WIDTH_MAX_DIP, PREVIEW_WIDTH_MIN_DIP};

/// Which side of the main Clipvaz popup the floating preview panel is docked to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PreviewDockSide {
    #[default]
    Right,
    Left,
}

/// Horizontal resize edge hit on the floating preview panel (outer edge only; height auto-fits).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PreviewResizeEdge {
    None,
    Right,
    Left,
}

/// Returns whether a client-space X coordinate hits the preview panel's outer horizontal resize edge.
pub fn preview_outer_resize_hit(
    local_x: i32,
    width: i32,
    dock_side: PreviewDockSide,
    grip_px: i32,
) -> PreviewResizeEdge {
    let grip = grip_px.max(4);
    if width <= grip * 2 {
        return PreviewResizeEdge::None;
    }
    match dock_side {
        PreviewDockSide::Right if local_x >= width - grip => PreviewResizeEdge::Right,
        PreviewDockSide::Left if local_x <= grip => PreviewResizeEdge::Left,
        _ => PreviewResizeEdge::None,
    }
}

/// Counts wrapped lines for a text block given a character-per-line budget.
pub fn count_text_wrapped_lines(text: &str, chars_per_line: usize) -> usize {
    let cols = chars_per_line.max(12);
    text.lines()
        .map(|l| l.chars().count().max(1).div_ceil(cols))
        .sum::<usize>()
        .max(1)
}

/// Computes the ideal auto-expanded preview panel width (in DIP) based on content shape.
/// Tables and wide code/text expand generously to avoid cramping when monitor space permits.
pub fn estimate_ideal_preview_width_dip(text: &str, rich_doc: Option<&RichPreviewDoc>) -> i32 {
    if let Some(doc) = rich_doc {
        if matches!(doc.kind, RichPreviewKind::Color | RichPreviewKind::Url) {
            return 404;
        }
        if matches!(doc.kind, RichPreviewKind::Table | RichPreviewKind::Csv) {
            let mut col_chars: Vec<usize> = Vec::new();
            for block in &doc.blocks {
                if let PreviewBlock::TableRow { cells, .. } = block {
                    if col_chars.len() < cells.len() {
                        col_chars.resize(cells.len(), 0);
                    }
                    for (idx, cell) in cells.iter().enumerate() {
                        col_chars[idx] = col_chars[idx].max(cell.chars().count().min(36));
                    }
                }
            }
            if !col_chars.is_empty() {
                let sum_dip: i32 = col_chars
                    .iter()
                    .map(|&chars| ((chars.max(4) as i32) * 8 + 18).min(240))
                    .sum();
                return (sum_dip + 36).clamp(480, 960);
            }
        }
    }

    let mut max_line_chars = text
        .lines()
        .take(60)
        .map(|l| l.chars().count())
        .max()
        .unwrap_or(0);
    if let Some(doc) = rich_doc {
        for block in &doc.blocks {
            let block_chars = match block {
                PreviewBlock::CodeLine { text, .. }
                | PreviewBlock::Paragraph { text }
                | PreviewBlock::Bullet { text }
                | PreviewBlock::Quote { text }
                | PreviewBlock::Heading { text, .. } => text.chars().count(),
                PreviewBlock::KeyValue { key, value, .. } => {
                    key.chars().count() + value.chars().count() + 4
                }
                _ => 0,
            };
            max_line_chars = max_line_chars.max(block_chars);
        }
    }
    let line_count = text.lines().count();
    let is_rich = rich_doc.is_some();

    if max_line_chars > 105 {
        860
    } else if max_line_chars > 84 || (is_rich && max_line_chars > 70) {
        740
    } else if max_line_chars > 66 || (is_rich && line_count > 16) {
        640
    } else if is_rich || line_count > 10 || text.len() > 480 || max_line_chars > 54 {
        560
    } else if line_count > 4 || max_line_chars > 40 {
        460
    } else {
        360
    }
}

/// Estimates the rendered height (in DIP) of a `RichPreviewDoc` at a given panel width (in DIP).
pub fn estimate_rich_blocks_height_dip(doc: &RichPreviewDoc, width_dip: i32) -> i32 {
    let chars_per_line = ((width_dip - 32) / 7).max(24) as usize;
    let body_h: i32 = doc
        .blocks
        .iter()
        .map(|b| match b {
            PreviewBlock::ColorSwatch { .. } => 56,
            PreviewBlock::ShadeStrip { .. } => 32,
            PreviewBlock::Heading { level: 1, text } => {
                count_text_wrapped_lines(text, chars_per_line.saturating_sub(6)) as i32 * 22 + 8
            }
            PreviewBlock::Heading { text, .. } => {
                count_text_wrapped_lines(text, chars_per_line.saturating_sub(4)) as i32 * 19 + 6
            }
            PreviewBlock::Paragraph { text }
            | PreviewBlock::Bullet { text }
            | PreviewBlock::Quote { text } => {
                count_text_wrapped_lines(text, chars_per_line.saturating_sub(4)) as i32 * 17 + 4
            }
            PreviewBlock::CodeLine { text, .. } => {
                count_text_wrapped_lines(text, chars_per_line.saturating_sub(2)) as i32 * 17 + 2
            }
            PreviewBlock::TableRow { .. } => 24,
            PreviewBlock::KeyValue { key, value, .. } => {
                let combined = key.chars().count() + value.chars().count() + 3;
                let lines = combined.max(1).div_ceil(chars_per_line.max(16)) as i32;
                lines * 18 + 6
            }
            PreviewBlock::Divider => 10,
        })
        .sum();
    body_h + 28
}

/// Horizontal placement result for the floating preview panel.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PreviewHorizontalPlacement {
    pub x: i32,
    pub width: i32,
    pub dock_side: PreviewDockSide,
    pub max_width_px: i32,
}

/// Input parameters for resolving preview horizontal placement.
#[derive(Clone, Copy)]
pub struct PreviewHorizontalParams {
    pub popup_rc: RECT,
    pub work: RECT,
    pub gap_px: i32,
    pub margin_px: i32,
    pub ideal_w_px: i32,
    pub manual_w_px: Option<i32>,
    pub min_w_px: i32,
    pub max_w_px: i32,
}

/// Resolves preview horizontal placement (side, x, width, and max drag-resize width)
/// utilizing available monitor work area before clamping.
pub fn resolve_preview_horizontal(params: PreviewHorizontalParams) -> PreviewHorizontalPlacement {
    let PreviewHorizontalParams {
        popup_rc,
        work,
        gap_px,
        margin_px,
        ideal_w_px,
        manual_w_px,
        min_w_px,
        max_w_px,
    } = params;
    let min_w = min_w_px.max(180);
    let cap_w = max_w_px.max(min_w);
    let avail_right = (work.right - margin_px - (popup_rc.right + gap_px)).max(0);
    let avail_left = (popup_rc.left - gap_px - (work.left + margin_px)).max(0);
    let requested = manual_w_px.unwrap_or(ideal_w_px).clamp(min_w, cap_w);

    let dock_side = if avail_right >= requested || avail_right >= avail_left {
        PreviewDockSide::Right
    } else {
        PreviewDockSide::Left
    };

    let avail_side = match dock_side {
        PreviewDockSide::Right => avail_right,
        PreviewDockSide::Left => avail_left,
    };
    let max_width_px = avail_side
        .min(cap_w)
        .max(min_w.min((work.right - work.left - margin_px * 2).max(180)));
    let width = requested.min(max_width_px).max(min_w.min(max_width_px));

    let x = match dock_side {
        PreviewDockSide::Right => {
            let rx = popup_rc.right + gap_px;
            if rx + width <= work.right - margin_px {
                rx
            } else {
                (work.right - margin_px - width).max(work.left + margin_px)
            }
        }
        PreviewDockSide::Left => (popup_rc.left - gap_px - width).max(work.left + margin_px),
    };

    PreviewHorizontalPlacement {
        x,
        width,
        dock_side,
        max_width_px,
    }
}

/// Resolves preview vertical placement (`y`, `height`), expanding up to the full monitor
/// viewport height before falling back to an internal scrollbar.
pub fn resolve_preview_vertical(
    anchor_top_y: i32,
    anchor_bot_y: i32,
    work: RECT,
    margin_px: i32,
    desired_h_px: i32,
    min_h_px: i32,
) -> (i32, i32) {
    let max_h = (work.bottom - work.top - margin_px * 2).max(min_h_px);
    let h = desired_h_px.clamp(min_h_px, max_h);
    let min_y = work.top + margin_px;
    let max_y = (work.bottom - margin_px - h).max(min_y);
    let y = if anchor_top_y + h <= work.bottom - margin_px {
        anchor_top_y.clamp(min_y, max_y)
    } else if anchor_bot_y - h >= min_y {
        (anchor_bot_y - h).clamp(min_y, max_y)
    } else {
        // Utilize full viewport vertically when tall content overflows the row anchor.
        min_y
    };
    (y, h)
}

/// Converts a physical pixel width back to a clamped DIP width for persistence.
pub fn px_width_to_clamped_dip(width_px: i32, effective_dpi: i32) -> u16 {
    let dpi = effective_dpi.max(86);
    let raw_dip = ((width_px.max(0) * 96 + dpi / 2) / dpi).clamp(0, i32::from(u16::MAX)) as u16;
    raw_dip.clamp(PREVIEW_WIDTH_MIN_DIP, PREVIEW_WIDTH_MAX_DIP)
}

/// Shared geometry for the 3 top-right header action buttons (`Pin Mini`, `Settings`, `Close`).
#[derive(Clone, Copy)]
pub struct HeaderButtonsRects {
    pub mini_mode: RECT,
    pub settings: RECT,
    pub close: RECT,
}

impl HeaderButtonsRects {
    pub fn compute(width: i32, margin: i32, search_h: i32, dip: impl Fn(i32) -> i32) -> Self {
        let btn = dip(22);
        let gap = dip(4);
        let top = (search_h - btn) / 2;
        let close = RECT {
            left: width - margin - btn,
            top,
            right: width - margin,
            bottom: top + btn,
        };
        let settings = RECT {
            left: close.left - gap - btn,
            top,
            right: close.left - gap,
            bottom: top + btn,
        };
        let mini_mode = RECT {
            left: settings.left - gap - btn,
            top,
            right: settings.left - gap,
            bottom: top + btn,
        };
        Self {
            mini_mode,
            settings,
            close,
        }
    }
}

/// Shared geometry for the compact horizontal `[★] History ▾ | Sessions | Templates` tab strip.
#[derive(Clone, Copy)]
pub struct TabBarRects {
    pub track: RECT,
    pub pinned: RECT,
    pub history: RECT,
    pub history_clear: Option<RECT>,
    pub sessions: RECT,
    pub templates: RECT,
    pub save: RECT,
}

/// Returns the active-session `Rename` button rect (compacts to icon-only below `300 DIP`).
pub fn session_rename_rect(
    width: i32,
    margin: i32,
    sec_top: i32,
    dip: impl Fn(i32) -> i32,
) -> RECT {
    let btn_w = if width < dip(300) { dip(26) } else { dip(68) };
    RECT {
        left: width - margin - btn_w,
        top: sec_top,
        right: width - margin,
        bottom: sec_top + dip(22),
    }
}

impl TabBarRects {
    pub fn compute(
        width: i32,
        margin: i32,
        sec_top: i32,
        active_filter: Option<ClipKindFilter>,
        dip: impl Fn(i32) -> i32,
    ) -> Self {
        let h = dip(26);
        let ultra = width < dip(295);
        let compact = width < dip(360);
        let g = if compact { dip(2) } else { dip(3) };
        let save_w = if ultra {
            dip(38)
        } else if compact {
            dip(42)
        } else {
            dip(48)
        };
        let save = RECT {
            left: width - margin - save_w,
            top: sec_top,
            right: width - margin,
            bottom: sec_top + h,
        };
        let pinned = RECT {
            left: margin,
            top: sec_top,
            right: margin
                + dip(if ultra {
                    22
                } else if compact {
                    24
                } else {
                    28
                }),
            bottom: sec_top + h,
        };
        let history_w = match (active_filter.is_some(), ultra, compact) {
            (true, true, _) => dip(68),
            (true, false, true) => dip(76),
            (true, false, false) => dip(124),
            (false, true, _) => dip(52),
            (false, false, true) => dip(64),
            (false, false, false) => dip(84),
        };
        let history = RECT {
            left: pinned.right + g,
            top: sec_top,
            right: pinned.right + g + history_w,
            bottom: sec_top + h,
        };
        let history_clear = active_filter.map(|_| RECT {
            left: history.right - dip(20),
            top: sec_top,
            right: history.right,
            bottom: sec_top + h,
        });
        let sessions_w = if ultra {
            dip(42)
        } else if compact {
            dip(48)
        } else {
            dip(68)
        };
        let sessions = RECT {
            left: history.right + g,
            top: sec_top,
            right: history.right + g + sessions_w,
            bottom: sec_top + h,
        };
        let max_tpl_right = save.left - dip(6);
        let tpl_w = if ultra {
            dip(46)
        } else if compact {
            dip(64)
        } else {
            dip(78)
        };
        let templates = RECT {
            left: sessions.right + g,
            top: sec_top,
            right: (sessions.right + g + tpl_w).min(max_tpl_right),
            bottom: sec_top + h,
        };
        let track = RECT {
            left: pinned.left,
            top: sec_top,
            right: templates.right,
            bottom: sec_top + h,
        };
        Self {
            track,
            pinned,
            history,
            history_clear,
            sessions,
            templates,
            save,
        }
    }
}

/// Height in DIP of the collapsible 1-line category filter strip beneath the tab bar.
pub const CATEGORY_BAR_HEIGHT_DIP: i32 = 28;

/// Single clickable pill inside the collapsible category filter strip.
#[derive(Clone, Copy)]
pub struct CategoryChipRect {
    pub filter: Option<ClipKindFilter>,
    pub rect: RECT,
}

/// Inputs for computing the horizontal category filter strip layout.
#[derive(Clone, Copy)]
pub struct CategoryBarParams {
    pub width: i32,
    pub margin: i32,
    pub top: i32,
    pub counts: CategoryCounts,
    pub active_filter: Option<ClipKindFilter>,
    pub is_id: bool,
    pub scroll_x: i32,
}

/// Computed layout for the horizontal category filter strip (`[All N] [Text N] ... [×]`).
pub struct CategoryBarLayout {
    pub chips_clip: RECT,
    pub chips: Vec<CategoryChipRect>,
    pub scroll_left_rect: Option<RECT>,
    pub scroll_right_rect: Option<RECT>,
    pub clear_rect: RECT,
    pub scroll_x: i32,
    pub max_scroll_px: i32,
}

impl CategoryBarLayout {
    pub fn compute(p: CategoryBarParams, dip: impl Fn(i32) -> i32) -> Self {
        let bar_h = dip(CATEGORY_BAR_HEIGHT_DIP);
        let pill_h = dip(20);
        let pill_top = p.top + (bar_h - pill_h) / 2;
        let gap = dip(5);
        let clear_w = dip(20);
        let clear_rect = RECT {
            left: p.width - p.margin - clear_w,
            top: pill_top,
            right: p.width - p.margin,
            bottom: pill_top + pill_h,
        };
        let chips_clip = RECT {
            left: p.margin,
            top: p.top,
            right: (clear_rect.left - dip(6)).max(p.margin),
            bottom: p.top + bar_h,
        };

        let mut entries: Vec<Option<ClipKindFilter>> = Vec::with_capacity(11);
        entries.push(None);
        // Hide any 0-count category pill so the filter strip stays strictly clutter-free.
        for &kf in ClipKindFilter::ALL {
            if p.counts.get(Some(kf)) > 0 || p.active_filter == Some(kf) {
                entries.push(Some(kf));
            }
        }

        let mut total_w = 0i32;
        let mut widths = Vec::with_capacity(entries.len());
        for &entry in &entries {
            let label = match entry {
                None => {
                    if p.is_id {
                        "Semua"
                    } else {
                        "All"
                    }
                }
                Some(kf) => kf.label(p.is_id),
            };
            let count = p.counts.get(entry);
            let digits = if count >= 100 {
                3
            } else if count >= 10 {
                2
            } else {
                1
            };
            // Generous horizontal padding so labels like "Color 2" never hug the pill border.
            let char_w = dip(6);
            let pill_w = dip(22) + (label.len() as i32) * char_w + dip(5) + digits * dip(6);
            widths.push(pill_w);
            total_w += pill_w + gap;
        }
        let avail_w = (chips_clip.right - chips_clip.left).max(1);
        let max_scroll_px = (total_w - gap - avail_w).max(0);
        let clamped_scroll = p.scroll_x.clamp(0, max_scroll_px);

        let mut chips = Vec::with_capacity(entries.len());
        let mut cursor_x = p.margin - clamped_scroll;
        for (entry, pill_w) in entries.into_iter().zip(widths) {
            let rect = RECT {
                left: cursor_x,
                top: pill_top,
                right: cursor_x + pill_w,
                bottom: pill_top + pill_h,
            };
            chips.push(CategoryChipRect {
                filter: entry,
                rect,
            });
            cursor_x += pill_w + gap;
        }

        let chev_w = dip(18);
        let scroll_left_rect = (clamped_scroll > 0).then_some(RECT {
            left: chips_clip.left,
            top: pill_top,
            right: chips_clip.left + chev_w,
            bottom: pill_top + pill_h,
        });
        let scroll_right_rect = (clamped_scroll < max_scroll_px).then_some(RECT {
            left: (chips_clip.right - chev_w).max(chips_clip.left),
            top: pill_top,
            right: chips_clip.right,
            bottom: pill_top + pill_h,
        });

        Self {
            chips_clip,
            chips,
            scroll_left_rect,
            scroll_right_rect,
            clear_rect,
            scroll_x: clamped_scroll,
            max_scroll_px,
        }
    }

    /// Returns the horizontal scroll offset needed so `filter`'s pill stays cleanly inside `chips_clip`.
    pub fn scroll_into_view(&self, filter: Option<ClipKindFilter>, pad_px: i32) -> i32 {
        let Some(chip) = self.chips.iter().find(|c| c.filter == filter) else {
            return self.scroll_x;
        };
        let min_x = self.chips_clip.left + pad_px;
        let max_x = (self.chips_clip.right - pad_px).max(min_x);
        let mut next = self.scroll_x;
        if chip.rect.left < min_x {
            next -= min_x - chip.rect.left;
        } else if chip.rect.right > max_x {
            next += chip.rect.right - max_x;
        }
        next.clamp(0, self.max_scroll_px)
    }
}

/// Action rects (`Paste ›` text hint and `•••` button) on the right side of an active/hovered row.
/// Compacts to chevron-only on narrow rows (`< 320 DIP`, e.g., Mini Mode) to preserve title width.
pub fn row_action_rects(row_rect: RECT, ctrl_held: bool, dip: impl Fn(i32) -> i32) -> (RECT, RECT) {
    let btn_h = dip(22);
    let cy = (row_rect.top + row_rect.bottom) / 2;
    let top = cy - btn_h / 2;
    let more_w = dip(24);
    let compact = (row_rect.right - row_rect.left) < dip(320);
    let paste_w = if compact { dip(20) } else { dip(48) };
    let right_edge = row_rect.right - dip(if ctrl_held { 22 } else { 8 });
    let more = RECT {
        left: right_edge - more_w,
        top,
        right: right_edge,
        bottom: top + btn_h,
    };
    let paste = RECT {
        left: more.left - dip(5) - paste_w,
        top,
        right: more.left - dip(5),
        bottom: top + btn_h,
    };
    (paste, more)
}

pub const fn rect_contains(r: RECT, x: i32, y: i32) -> bool {
    x >= r.left && x <= r.right && y >= r.top && y <= r.bottom
}

/// Hit-test zone for resizable/draggable Mini Mode (`FR-14`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MiniHitZone {
    Client,
    Caption,
    Left,
    Right,
    Top,
    Bottom,
    TopLeft,
    TopRight,
    BottomLeft,
    BottomRight,
}

/// Geometry inputs for Mini Mode resize/drag hit-testing (`FR-14`).
#[derive(Debug, Clone, Copy)]
pub struct MiniHitGeometry {
    pub width: i32,
    pub height: i32,
    pub border: i32,
    pub top_handle_h: i32,
    pub sec_top: i32,
    pub list_top: i32,
    pub tab_track_right: i32,
    pub save_left: i32,
    pub footer_top: i32,
    pub settings_left: i32,
}

pub fn mini_mode_hit_test(lx: i32, ly: i32, g: MiniHitGeometry) -> MiniHitZone {
    let on_left = lx < g.border;
    let on_right = lx >= g.width - g.border;
    let on_top = ly < g.border;
    let on_bottom = ly >= g.height - g.border;

    match (on_left, on_right, on_top, on_bottom) {
        (true, _, true, _) => MiniHitZone::TopLeft,
        (_, true, true, _) => MiniHitZone::TopRight,
        (true, _, _, true) => MiniHitZone::BottomLeft,
        (_, true, _, true) => MiniHitZone::BottomRight,
        (true, _, _, _) => MiniHitZone::Left,
        (_, true, _, _) => MiniHitZone::Right,
        (_, _, true, _) => MiniHitZone::Top,
        (_, _, _, true) => MiniHitZone::Bottom,
        _ => {
            let in_top_grip = ly < g.top_handle_h;
            let in_tab_gap =
                ly >= g.sec_top && ly < g.list_top && lx > g.tab_track_right && lx < g.save_left;
            let in_footer_drag = ly >= g.footer_top && lx < g.settings_left;
            if in_top_grip || in_tab_gap || in_footer_drag {
                MiniHitZone::Caption
            } else {
                MiniHitZone::Client
            }
        }
    }
}

pub fn count_wrapped_lines(text: &str, chars_per_line: usize) -> usize {
    let width = chars_per_line.max(12);
    text.split('\n')
        .map(|seg| {
            seg.trim_end_matches('\r')
                .chars()
                .count()
                .max(1)
                .div_ceil(width)
        })
        .sum::<usize>()
        .max(1)
}

pub fn source_app_fallback_glyph(item: &ClipSummaryDto) -> &'static str {
    let raw = item.source_app.as_deref().unwrap_or("");
    let stem = raw
        .strip_suffix(".exe")
        .or_else(|| raw.strip_suffix(".EXE"))
        .unwrap_or(raw)
        .to_ascii_lowercase();
    if item.is_sensitive {
        "\u{e72e}" // Lock / Shield
    } else if item.pinned {
        "\u{e718}" // Pin
    } else if item.kind == WireClipKind::Image || is_image_file_clip(item) {
        "\u{e91b}" // Picture
    } else if item.kind == WireClipKind::FileList {
        "\u{e8b7}" // Folder / File
    } else if item.kind == WireClipKind::Table {
        "\u{f0e2}" // Grid / Table
    } else if item.kind == WireClipKind::RichText {
        "\u{e8d2}" // Font / RichText
    } else if matches!(
        stem.as_str(),
        "windowsterminal" | "wt" | "pwsh" | "powershell" | "cmd"
    ) {
        "\u{e756}" // CommandPrompt / Terminal
    } else if matches!(
        stem.as_str(),
        "code" | "antigravity" | "cursor" | "devenv" | "idea64" | "zed"
    ) {
        "\u{e943}" // Code
    } else if matches!(
        stem.as_str(),
        "chrome" | "msedge" | "firefox" | "brave" | "opera" | "arc" | "vivaldi"
    ) {
        "\u{e774}" // Browser Globe
    } else if stem == "explorer" {
        "\u{e8b7}" // Folder
    } else if matches!(
        stem.as_str(),
        "discord" | "slack" | "teams" | "ms-teams" | "telegram" | "whatsapp"
    ) {
        "\u{e8bd}" // Chat
    } else {
        "\u{e8a5}" // Document
    }
}

pub fn item_display_text(item: &ClipSummaryDto) -> String {
    if item.is_sensitive {
        if item.preview.trim().is_empty() {
            "[Sensitive item hidden]".to_owned()
        } else {
            item.preview.trim().to_owned()
        }
    } else if item.preview.is_empty() {
        format!("[{:?}]", item.kind)
    } else {
        item.preview.trim().to_owned()
    }
}

/// Returns true if `item` is an Explorer `FileList` whose primary file is a supported image.
pub fn is_image_file_clip(item: &ClipSummaryDto) -> bool {
    if item.kind != WireClipKind::FileList || item.is_sensitive {
        return false;
    }
    let primary = item
        .preview
        .split(" (+")
        .next()
        .unwrap_or(item.preview.as_str())
        .trim();
    classify_file_path(primary) == FilePreviewCategory::Image
}

pub fn item_row_metrics(item: &ClipSummaryDto) -> (i32, bool) {
    if (item.kind == WireClipKind::Image || is_image_file_clip(item)) && !item.is_sensitive {
        // Airy image row: 68 DIP full-bleed cover-cropped banner + 22 DIP caption + 10 DIP vertical padding.
        return (100, true);
    }
    if item.kind == WireClipKind::FileList && !item.is_sensitive {
        return (50, true);
    }
    if item.kind == WireClipKind::Table && !item.is_sensitive {
        return (50, true);
    }
    let text = item_display_text(item);
    let (lines, truncated) = estimate_preview_lines(&text, 44);
    let height_dip = if lines <= 1 { 48 } else { 52 };
    (height_dip, truncated)
}

/// Decides whether the side preview panel may show for clipboard hover/selection.
/// Always hides in command/search-tool/autocomplete mode; shows for every valid clip
/// (including 1-line text and color clips) so rich inspector/swatch panels are reachable.
pub fn should_show_preview_panel(
    has_command_result: bool,
    has_autocomplete: bool,
    has_target_item: bool,
) -> bool {
    !has_command_result && !has_autocomplete && has_target_item
}

/// Pure single-source-of-truth geometry for primary popup bands (header, list viewport, footer)
/// so paint and hit-testing consume identical bounds without `RefCell` mutation during `WM_PAINT`.
#[cfg(windows)]
#[derive(Clone, Copy)]
pub(crate) struct FrameLayout {
    pub header_rc: RECT,
    pub list_rc: RECT,
    pub footer_rc: RECT,
}

#[cfg(windows)]
pub(crate) fn compute_frame_layout(
    width: i32,
    height: i32,
    header_h: i32,
    footer_h: i32,
    margin: i32,
) -> FrameLayout {
    let inner_left = margin.max(0);
    let inner_right = (width - margin).max(inner_left);
    let hdr_bottom = header_h.clamp(0, height.max(0));
    let ftr_top = (height - footer_h).max(hdr_bottom);
    FrameLayout {
        header_rc: RECT {
            left: inner_left,
            top: 0,
            right: inner_right,
            bottom: hdr_bottom,
        },
        list_rc: RECT {
            left: inner_left,
            top: hdr_bottom,
            right: inner_right,
            bottom: ftr_top,
        },
        footer_rc: RECT {
            left: inner_left,
            top: ftr_top,
            right: inner_right,
            bottom: height.max(ftr_top),
        },
    }
}

/// Shared single-source-of-truth rects for the image preview footer pills (`badge`, `Redact`, `Extract Text`).
#[cfg(windows)]
#[derive(Clone, Copy)]
pub(crate) struct PreviewFooterImageRects {
    pub badge_rc: RECT,
    pub redact_rc: RECT,
    pub ocr_rc: RECT,
}

#[cfg(windows)]
pub(crate) fn preview_footer_image_rects(
    w: i32,
    footer_top: i32,
    h: i32,
    dip: impl Fn(i32) -> i32,
) -> PreviewFooterImageRects {
    let badge_rc = RECT {
        left: w - dip(10) - dip(68),
        top: footer_top + dip(4),
        right: w - dip(10),
        bottom: h - dip(4),
    };
    let redact_rc = RECT {
        left: badge_rc.left - dip(4) - dip(64),
        top: footer_top + dip(4),
        right: badge_rc.left - dip(4),
        bottom: h - dip(4),
    };
    let ocr_rc = RECT {
        left: redact_rc.left - dip(4) - dip(74),
        top: footer_top + dip(4),
        right: redact_rc.left - dip(4),
        bottom: h - dip(4),
    };
    PreviewFooterImageRects {
        badge_rc,
        redact_rc,
        ocr_rc,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tab_bar_rects_never_overlap_save_at_320px() {
        let tabs = TabBarRects::compute(320, 12, 40, Some(ClipKindFilter::Image), |v| v);
        assert!(
            tabs.templates.right + 6 <= tabs.save.left,
            "templates.right ({}) collided with save.left ({})",
            tabs.templates.right,
            tabs.save.left
        );
        let mini = TabBarRects::compute(300, 12, 40, Some(ClipKindFilter::Image), |v| v);
        assert!(
            mini.templates.right + 6 <= mini.save.left,
            "mini templates.right ({}) collided with save.left ({})",
            mini.templates.right,
            mini.save.left
        );
        assert!(
            mini.templates.right - mini.templates.left >= 60,
            "mini templates width ({}) too narrow when filtered",
            mini.templates.right - mini.templates.left
        );
        // Ultra-compact minimum Mini Mode resize width (260 DIP).
        let ultra = TabBarRects::compute(260, 12, 40, Some(ClipKindFilter::Image), |v| v);
        assert!(ultra.templates.right + 6 <= ultra.save.left);
        assert!(ultra.templates.right - ultra.templates.left >= 24);
        assert!(ultra.pinned.right < ultra.history.left);
        assert!(ultra.history.right < ultra.sessions.left);
        assert!(ultra.sessions.right < ultra.templates.left);
        let ren_narrow = session_rename_rect(260, 12, 40, |v| v);
        assert_eq!(ren_narrow.right - ren_narrow.left, 26);
        let ren_wide = session_rename_rect(420, 14, 40, |v| v);
        assert_eq!(ren_wide.right - ren_wide.left, 68);
    }

    #[test]
    fn mini_mode_hit_test_covers_corners_edges_drag_handles_and_client() {
        let g = MiniHitGeometry {
            width: 300,
            height: 380,
            border: 6,
            top_handle_h: 12,
            sec_top: 40,
            list_top: 68,
            tab_track_right: 230,
            save_left: 244,
            footer_top: 350,
            settings_left: 266,
        };
        assert_eq!(mini_mode_hit_test(2, 2, g), MiniHitZone::TopLeft);
        assert_eq!(mini_mode_hit_test(298, 378, g), MiniHitZone::BottomRight);
        assert_eq!(mini_mode_hit_test(2, 180, g), MiniHitZone::Left);
        assert_eq!(mini_mode_hit_test(150, 378, g), MiniHitZone::Bottom);
        assert_eq!(mini_mode_hit_test(150, 9, g), MiniHitZone::Caption);
        assert_eq!(mini_mode_hit_test(120, 360, g), MiniHitZone::Caption);
        assert_eq!(mini_mode_hit_test(275, 360, g), MiniHitZone::Client);
        assert_eq!(mini_mode_hit_test(120, 150, g), MiniHitZone::Client);
    }

    #[test]
    fn header_buttons_tabs_and_row_actions_do_not_overlap() {
        let hdr = HeaderButtonsRects::compute(420, 14, 36, |v| v);
        assert!(hdr.mini_mode.right < hdr.settings.left);
        assert!(hdr.settings.right < hdr.close.left);
        assert_eq!(hdr.close.right, 406);
        assert_eq!(hdr.close.left - hdr.mini_mode.right, 26 + 4);

        let tabs = TabBarRects::compute(420, 14, 44, None, |v| v);
        assert!(tabs.pinned.right < tabs.history.left);
        assert!(tabs.history.right < tabs.sessions.left);
        assert!(tabs.sessions.right < tabs.templates.left);
        assert!(tabs.templates.right < tabs.save.left);
        assert!(tabs.history_clear.is_none());

        let tabs_filtered = TabBarRects::compute(420, 14, 44, Some(ClipKindFilter::Image), |v| v);
        assert!(tabs_filtered.history.right < tabs_filtered.sessions.left);
        assert!(tabs_filtered.templates.right < tabs_filtered.save.left);
        assert!(tabs_filtered.history_clear.is_some());

        let cat = CategoryBarLayout::compute(
            CategoryBarParams {
                width: 420,
                margin: 14,
                top: 70,
                counts: CategoryCounts {
                    total: 10,
                    text: 4,
                    image: 2,
                    url: 0,
                    code: 1,
                    file: 0,
                    docs: 1,
                    color: 1,
                    table: 0,
                    numbers: 0,
                    contacts: 1,
                },
                active_filter: None,
                is_id: false,
                scroll_x: 0,
            },
            |v| v,
        );
        // All + 6 non-zero categories (Text, Images, Code, Docs, Color, Contacts) = 7 pills; all 0-count omitted.
        assert_eq!(cat.chips.len(), 7);
        assert!(cat.chips_clip.right < cat.clear_rect.left);
        assert!(cat.scroll_left_rect.is_none());
        assert!(cat.scroll_right_rect.is_some());

        let scrolled_cat = CategoryBarLayout::compute(
            CategoryBarParams {
                width: 300,
                margin: 12,
                top: 70,
                counts: CategoryCounts {
                    total: 10,
                    text: 4,
                    image: 2,
                    url: 1,
                    code: 1,
                    file: 1,
                    docs: 0,
                    color: 1,
                    table: 0,
                    numbers: 0,
                    contacts: 0,
                },
                active_filter: Some(ClipKindFilter::Color),
                is_id: false,
                scroll_x: 9999,
            },
            |v| v,
        );
        assert_eq!(scrolled_cat.scroll_x, scrolled_cat.max_scroll_px);
        assert!(scrolled_cat.scroll_left_rect.is_some());
        assert!(scrolled_cat.scroll_right_rect.is_none());
        let target_sc = scrolled_cat.scroll_into_view(None, 20);
        assert_eq!(target_sc, 0);

        let mini_row = RECT {
            left: 8,
            top: 100,
            right: 292,
            bottom: 146,
        };
        let (mini_paste, mini_more) = row_action_rects(mini_row, false, |v| v);
        assert!(mini_paste.right - mini_paste.left <= 24);
        assert!(mini_paste.right < mini_more.left);

        let row = RECT {
            left: 8,
            top: 100,
            right: 412,
            bottom: 146,
        };
        let (paste, more) = row_action_rects(row, false, |v| v);
        assert!(paste.left > row.left);
        assert!(paste.right < more.left);
        assert!(more.right < row.right);
        assert!(paste.top >= row.top && paste.bottom <= row.bottom);
        let (_, more_ctrl) = row_action_rects(row, true, |v| v);
        assert!(more_ctrl.right < more.right);
    }

    #[test]
    fn responsive_preview_expands_tables_flips_when_cramped_and_autofits_viewport() {
        // Wide table should auto-expand generously beyond legacy 540 DIP cap.
        let table_doc = RichPreviewDoc {
            kind: RichPreviewKind::Table,
            blocks: vec![
                PreviewBlock::TableRow {
                    cells: vec![
                        "Service Name".into(),
                        "Region".into(),
                        "Latency p95".into(),
                        "Throughput".into(),
                        "Error Rate".into(),
                        "Owner Team".into(),
                    ],
                    is_header: true,
                },
                PreviewBlock::TableRow {
                    cells: vec![
                        "clipvaz-daemon".into(),
                        "ap-southeast-1".into(),
                        "1.4 ms".into(),
                        "12,400 req/s".into(),
                        "0.00%".into(),
                        "Core Platform".into(),
                    ],
                    is_header: false,
                },
            ],
        };
        let table_w = estimate_ideal_preview_width_dip("", Some(&table_doc));
        assert!((640..=960).contains(&table_w), "table_w={table_w}");

        // Right-docked when ample space exists on the right.
        let work = RECT {
            left: 0,
            top: 0,
            right: 1920,
            bottom: 1040,
        };
        let popup_left = RECT {
            left: 200,
            top: 180,
            right: 620,
            bottom: 720,
        };
        let placed = resolve_preview_horizontal(PreviewHorizontalParams {
            popup_rc: popup_left,
            work,
            gap_px: 8,
            margin_px: 12,
            ideal_w_px: table_w,
            manual_w_px: None,
            min_w_px: 280,
            max_w_px: 1200,
        });
        assert_eq!(placed.dock_side, PreviewDockSide::Right);
        assert_eq!(placed.width, table_w);
        assert_eq!(placed.x, 628);

        // Flips left when popup sits near right edge of monitor.
        let popup_right = RECT {
            left: 1450,
            top: 180,
            right: 1870,
            bottom: 720,
        };
        let flipped = resolve_preview_horizontal(PreviewHorizontalParams {
            popup_rc: popup_right,
            work,
            gap_px: 8,
            margin_px: 12,
            ideal_w_px: table_w,
            manual_w_px: None,
            min_w_px: 280,
            max_w_px: 1200,
        });
        assert_eq!(flipped.dock_side, PreviewDockSide::Left);
        assert_eq!(flipped.width, table_w);
        assert!(flipped.x + flipped.width <= popup_right.left - 8);

        // Outer resize edge hit-testing respects dock side (never hits inner edge).
        assert_eq!(
            preview_outer_resize_hit(placed.width - 2, placed.width, PreviewDockSide::Right, 6),
            PreviewResizeEdge::Right
        );
        assert_eq!(
            preview_outer_resize_hit(2, placed.width, PreviewDockSide::Right, 6),
            PreviewResizeEdge::None
        );
        assert_eq!(
            preview_outer_resize_hit(2, flipped.width, PreviewDockSide::Left, 6),
            PreviewResizeEdge::Left
        );

        // Vertical auto-fit expands up to viewport ceiling before scrolling.
        let (y_fit, h_fit) = resolve_preview_vertical(220, 270, work, 12, 600, 96);
        assert_eq!(h_fit, 600);
        assert_eq!(y_fit, 220);

        let (y_tall, h_tall) = resolve_preview_vertical(220, 270, work, 12, 1600, 96);
        assert_eq!(h_tall, 1016); // 1040 - 2*12
        assert_eq!(y_tall, 12);
    }

    #[test]
    fn preview_footer_image_rects_are_ordered_and_non_overlapping() {
        let r = preview_footer_image_rects(340, 400, 426, |v| v);
        assert!(r.ocr_rc.right <= r.redact_rc.left);
        assert!(r.redact_rc.right <= r.badge_rc.left);
        assert!(r.badge_rc.right <= 340);
        let r150 = preview_footer_image_rects(510, 600, 639, |v| (v * 144 + 48) / 96);
        assert!(r150.ocr_rc.right <= r150.redact_rc.left);
        assert!(r150.redact_rc.right <= r150.badge_rc.left);
    }

    #[test]
    fn compute_frame_layout_partitions_vertically_at_100_and_150_dpi() {
        let f100 = compute_frame_layout(420, 560, 88, 32, 12);
        assert_eq!(f100.header_rc.bottom, f100.list_rc.top);
        assert_eq!(f100.list_rc.bottom, f100.footer_rc.top);
        assert!(f100.list_rc.bottom > f100.list_rc.top);

        let f150 = compute_frame_layout(630, 840, 132, 48, 18);
        assert_eq!(f150.header_rc.left, 18);
        assert_eq!(f150.footer_rc.bottom, 840);
        assert!(f150.list_rc.bottom > f150.list_rc.top);
    }

    #[test]
    fn should_show_preview_panel_blocks_command_and_autocomplete_allows_short_clips() {
        assert!(!should_show_preview_panel(true, false, true));
        assert!(!should_show_preview_panel(false, true, true));
        assert!(!should_show_preview_panel(false, false, false));
        assert!(should_show_preview_panel(false, false, true));
    }

    #[test]
    fn source_app_fallback_glyph_uses_picture_for_image_files() {
        let base = ClipSummaryDto {
            id: 1,
            kind: WireClipKind::FileList,
            preview: "banner_emerald.png".to_owned(),
            pinned: false,
            use_count: 1,
            latest_ms: 0,
            is_sensitive: false,
            source_app: None,
            source_ref: None,
            source_title: None,
            note: None,
            workspace_id: String::new(),
            is_global: false,
            semantic_hint: None,
        };
        assert_eq!(source_app_fallback_glyph(&base), "\u{e91b}");
        let doc = ClipSummaryDto {
            preview: "notes.txt".to_owned(),
            ..base
        };
        assert_eq!(source_app_fallback_glyph(&doc), "\u{e8b7}");
    }
}
