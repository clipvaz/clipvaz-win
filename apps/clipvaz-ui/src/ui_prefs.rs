//! Lightweight persistent UI preferences (`%LOCALAPPDATA%\Clipvaz\ui_prefs.ini`).
//! Keeps presentation-only preferences (like global UI scale `90%–150%`) independent
//! of daemon IPC so startup window sizing is instant and zero-latency.

use std::path::PathBuf;

pub const UI_SCALE_MIN: u16 = 90;
pub const UI_SCALE_MAX: u16 = 150;
pub const UI_SCALE_DEFAULT: u16 = 100;
pub const UI_SCALE_PRESETS: &[u16] = &[90, 100, 110, 125, 140, 150];

pub const PREVIEW_WIDTH_MIN_DIP: u16 = 280;
pub const PREVIEW_WIDTH_MAX_DIP: u16 = 1200;

/// Persisted presentation-only UI preferences.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UiPrefs {
    pub ui_scale_pct: u16,
    pub dual_pane: bool,
    pub top_session_ids: Vec<u64>,
    pub top_template_ids: Vec<u64>,
    /// Optional user-resized preview panel width in DIP (`None` = responsive auto-expand).
    pub preview_width_dip: Option<u16>,
    /// Whether History list defaults to sorting by Most Used instead of Recent.
    pub sort_most_used: bool,
    /// Hide Clipvaz popup/preview from screen captures (`WDA_EXCLUDEFROMCAPTURE`).
    pub hide_from_capture: bool,
    /// Auto-blur previews when opening popup while a meeting/capture app is running.
    pub auto_blur_calls: bool,
    /// Whether the user has completed or skipped the in-window Quick Setup onboarding.
    pub onboarding_completed: bool,
    /// Word wrap toggle for preview text/code editor (`Alt+Z`).
    pub preview_word_wrap: bool,
    /// Show quiet line-number gutter in rendered code previews (`Alt+L`).
    pub preview_line_numbers: bool,
    /// Optional per-category preview widths in DIP.
    pub preview_width_code_dip: Option<u16>,
    pub preview_width_table_dip: Option<u16>,
    pub preview_width_image_dip: Option<u16>,
    /// Persisted media preview preferences (`Loop` & `Volume 0..=1000`).
    pub preview_media_loop: bool,
    pub preview_media_volume: u16,
    /// Last Clipvaz version the user opened (drives the one-time ready/updated notice).
    pub last_seen_version: Option<String>,
}

impl Default for UiPrefs {
    fn default() -> Self {
        Self {
            ui_scale_pct: UI_SCALE_DEFAULT,
            dual_pane: false,
            top_session_ids: Vec::new(),
            top_template_ids: Vec::new(),
            preview_width_dip: None,
            sort_most_used: false,
            hide_from_capture: true,
            auto_blur_calls: false,
            onboarding_completed: false,
            preview_word_wrap: true,
            preview_line_numbers: true,
            preview_width_code_dip: None,
            preview_width_table_dip: None,
            preview_width_image_dip: None,
            preview_media_loop: false,
            preview_media_volume: 1000,
            last_seen_version: None,
        }
    }
}

/// Toggles an ID inside a "Keep at Top" list. Newly added IDs are placed at index 0.
/// Returns `true` when the item is now kept at top, or `false` when removed.
pub fn toggle_top_id(ids: &mut Vec<u64>, id: u64) -> bool {
    if let Some(pos) = ids.iter().position(|&x| x == id) {
        ids.remove(pos);
        false
    } else {
        ids.insert(0, id);
        true
    }
}

/// Stable-sorts items so those present in `top_ids` appear first (in `top_ids` order),
/// followed by all remaining items in their existing order.
pub fn sort_top_first<T>(items: &mut [T], top_ids: &[u64], id_of: impl Fn(&T) -> u64) {
    if top_ids.is_empty() || items.len() <= 1 {
        return;
    }
    items.sort_by_key(|item| {
        let id = id_of(item);
        top_ids
            .iter()
            .position(|&tid| tid == id)
            .map_or((1usize, 0usize), |rank| (0usize, rank))
    });
}

fn parse_id_list(val: &str) -> Vec<u64> {
    let mut out = Vec::new();
    for part in val.split(',') {
        if let Ok(id) = part.trim().parse::<u64>()
            && !out.contains(&id)
        {
            out.push(id);
        }
    }
    out
}

fn format_id_list(ids: &[u64]) -> String {
    ids.iter().map(u64::to_string).collect::<Vec<_>>().join(",")
}

/// Clamps any requested UI scale percentage to the safe `[90, 150]` range.
pub fn clamp_ui_scale(pct: u16) -> u16 {
    pct.clamp(UI_SCALE_MIN, UI_SCALE_MAX)
}

/// Clamps any user-resized preview width (in DIP) to the safe `[280, 1200]` range.
pub fn clamp_preview_width_dip(width_dip: u16) -> u16 {
    width_dip.clamp(PREVIEW_WIDTH_MIN_DIP, PREVIEW_WIDTH_MAX_DIP)
}

/// Computes the effective DPI used by `dip()` and font creation from the monitor's
/// physical DPI and the user's global UI scale percentage (`90%–150%`).
pub fn effective_dpi(monitor_dpi: i32, ui_scale_pct: u16) -> i32 {
    let base = monitor_dpi.max(96);
    let scale = i32::from(clamp_ui_scale(ui_scale_pct));
    ((base * scale + 50) / 100).max(86)
}

/// Parses `ui_scale_pct=<N>` and `dual_pane=<true|false>` from a simple key=value `.ini` string.
/// Falls back to safe defaults on empty, missing, or corrupt input.
pub fn parse_ui_prefs_ini(content: &str) -> UiPrefs {
    let mut prefs = UiPrefs::default();
    for raw_line in content.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
            continue;
        }
        let Some((key, val)) = line.split_once('=') else {
            continue;
        };
        let key = key.trim();
        let val = val.trim();
        match key {
            "ui_scale_pct" => {
                if let Ok(parsed) = val.parse::<u16>() {
                    prefs.ui_scale_pct = clamp_ui_scale(parsed);
                }
            }
            "dual_pane" => match val.to_ascii_lowercase().as_str() {
                "true" | "1" | "yes" | "on" => prefs.dual_pane = true,
                "false" | "0" | "no" | "off" => prefs.dual_pane = false,
                _ => {}
            },
            "top_session_ids" => prefs.top_session_ids = parse_id_list(val),
            "top_template_ids" => prefs.top_template_ids = parse_id_list(val),
            "preview_width_dip" => {
                if val.eq_ignore_ascii_case("auto") || val.is_empty() {
                    prefs.preview_width_dip = None;
                } else if let Ok(parsed) = val.parse::<u16>() {
                    prefs.preview_width_dip = Some(clamp_preview_width_dip(parsed));
                }
            }
            "sort_most_used" => match val.to_ascii_lowercase().as_str() {
                "true" | "1" | "yes" | "on" => prefs.sort_most_used = true,
                "false" | "0" | "no" | "off" => prefs.sort_most_used = false,
                _ => {}
            },
            "hide_from_capture" => match val.to_ascii_lowercase().as_str() {
                "true" | "1" | "yes" | "on" => prefs.hide_from_capture = true,
                "false" | "0" | "no" | "off" => prefs.hide_from_capture = false,
                _ => {}
            },
            "auto_blur_calls" => match val.to_ascii_lowercase().as_str() {
                "true" | "1" | "yes" | "on" => prefs.auto_blur_calls = true,
                "false" | "0" | "no" | "off" => prefs.auto_blur_calls = false,
                _ => {}
            },
            "onboarding_completed" => match val.to_ascii_lowercase().as_str() {
                "true" | "1" | "yes" | "on" => prefs.onboarding_completed = true,
                "false" | "0" | "no" | "off" => prefs.onboarding_completed = false,
                _ => {}
            },
            "preview_word_wrap" => match val.to_ascii_lowercase().as_str() {
                "true" | "1" | "yes" | "on" => prefs.preview_word_wrap = true,
                "false" | "0" | "no" | "off" => prefs.preview_word_wrap = false,
                _ => {}
            },
            "preview_line_numbers" => match val.to_ascii_lowercase().as_str() {
                "true" | "1" | "yes" | "on" => prefs.preview_line_numbers = true,
                "false" | "0" | "no" | "off" => prefs.preview_line_numbers = false,
                _ => {}
            },
            "preview_width_code_dip" => {
                if let Ok(parsed) = val.parse::<u16>() {
                    prefs.preview_width_code_dip = Some(clamp_preview_width_dip(parsed));
                }
            }
            "preview_width_table_dip" => {
                if let Ok(parsed) = val.parse::<u16>() {
                    prefs.preview_width_table_dip = Some(clamp_preview_width_dip(parsed));
                }
            }
            "preview_width_image_dip" => {
                if let Ok(parsed) = val.parse::<u16>() {
                    prefs.preview_width_image_dip = Some(clamp_preview_width_dip(parsed));
                }
            }
            "preview_media_loop" => match val.to_ascii_lowercase().as_str() {
                "true" | "1" | "yes" | "on" => prefs.preview_media_loop = true,
                "false" | "0" | "no" | "off" => prefs.preview_media_loop = false,
                _ => {}
            },
            "preview_media_volume" => {
                if let Ok(parsed) = val.parse::<u16>() {
                    prefs.preview_media_volume = parsed.min(1000);
                }
            }
            "last_seen_version" => {
                let v = val.trim();
                if !v.is_empty() && v.len() <= 32 {
                    prefs.last_seen_version = Some(v.to_owned());
                }
            }
            _ => {}
        }
    }
    prefs
}

/// Serializes UI preferences into a minimal `.ini` payload.
pub fn serialize_ui_prefs_ini(prefs: &UiPrefs) -> String {
    let preview_w = prefs
        .preview_width_dip
        .map(|w| clamp_preview_width_dip(w).to_string())
        .unwrap_or_else(|| "auto".to_owned());
    let fmt_opt_w = |o: Option<u16>| {
        o.map(|w| clamp_preview_width_dip(w).to_string())
            .unwrap_or_else(|| "auto".to_owned())
    };
    let last_ver = prefs.last_seen_version.as_deref().unwrap_or("");
    format!(
        "ui_scale_pct={}\ndual_pane={}\ntop_session_ids={}\ntop_template_ids={}\npreview_width_dip={}\nsort_most_used={}\nhide_from_capture={}\nauto_blur_calls={}\nonboarding_completed={}\npreview_word_wrap={}\npreview_line_numbers={}\npreview_width_code_dip={}\npreview_width_table_dip={}\npreview_width_image_dip={}\npreview_media_loop={}\npreview_media_volume={}\nlast_seen_version={}\n",
        clamp_ui_scale(prefs.ui_scale_pct),
        prefs.dual_pane,
        format_id_list(&prefs.top_session_ids),
        format_id_list(&prefs.top_template_ids),
        preview_w,
        prefs.sort_most_used,
        prefs.hide_from_capture,
        prefs.auto_blur_calls,
        prefs.onboarding_completed,
        prefs.preview_word_wrap,
        prefs.preview_line_numbers,
        fmt_opt_w(prefs.preview_width_code_dip),
        fmt_opt_w(prefs.preview_width_table_dip),
        fmt_opt_w(prefs.preview_width_image_dip),
        prefs.preview_media_loop,
        prefs.preview_media_volume.min(1000),
        last_ver,
    )
}

fn prefs_path() -> Option<PathBuf> {
    std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .map(|base| base.join("Clipvaz").join("ui_prefs.ini"))
}

/// Loads persisted UI preferences from `%LOCALAPPDATA%\Clipvaz\ui_prefs.ini`.
pub fn load_ui_prefs() -> UiPrefs {
    let Some(path) = prefs_path() else {
        return UiPrefs::default();
    };
    let Ok(content) = std::fs::read_to_string(path) else {
        return UiPrefs::default();
    };
    parse_ui_prefs_ini(&content)
}

/// Persists UI preferences to `%LOCALAPPDATA%\Clipvaz\ui_prefs.ini` atomically.
pub fn save_ui_prefs(prefs: &UiPrefs) {
    let Some(path) = prefs_path() else {
        return;
    };
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let payload = serialize_ui_prefs_ini(prefs);
    let tmp = path.with_extension("ini.tmp");
    if std::fs::write(&tmp, &payload).is_ok() && std::fs::rename(&tmp, &path).is_err() {
        let _ = std::fs::write(&path, &payload);
        let _ = std::fs::remove_file(&tmp);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clamp_ui_scale_bounds_extremes() {
        assert_eq!(clamp_ui_scale(0), 90);
        assert_eq!(clamp_ui_scale(89), 90);
        assert_eq!(clamp_ui_scale(90), 90);
        assert_eq!(clamp_ui_scale(100), 100);
        assert_eq!(clamp_ui_scale(125), 125);
        assert_eq!(clamp_ui_scale(150), 150);
        assert_eq!(clamp_ui_scale(250), 150);
    }

    #[test]
    fn effective_dpi_scales_across_monitor_dpis() {
        assert_eq!(effective_dpi(96, 100), 96);
        assert_eq!(effective_dpi(96, 90), 86);
        assert_eq!(effective_dpi(96, 125), 120);
        assert_eq!(effective_dpi(96, 150), 144);
        assert_eq!(effective_dpi(144, 100), 144);
        assert_eq!(effective_dpi(144, 125), 180);
        assert_eq!(effective_dpi(192, 110), 211);
        // Invalid low monitor DPI is floored to 96 first.
        assert_eq!(effective_dpi(0, 100), 96);
    }

    #[test]
    fn ini_roundtrip_and_negative_cases() {
        for &preset in UI_SCALE_PRESETS {
            for dual in [false, true] {
                let prefs = UiPrefs {
                    ui_scale_pct: preset,
                    dual_pane: dual,
                    top_session_ids: vec![7, 2],
                    top_template_ids: vec![11],
                    preview_width_dip: if dual { Some(620) } else { None },
                    sort_most_used: dual,
                    hide_from_capture: dual,
                    auto_blur_calls: !dual,
                    onboarding_completed: dual,
                    preview_word_wrap: !dual,
                    preview_line_numbers: dual,
                    preview_width_code_dip: if dual { Some(520) } else { None },
                    preview_width_table_dip: None,
                    preview_width_image_dip: if dual { Some(480) } else { None },
                    preview_media_loop: dual,
                    preview_media_volume: if dual { 640 } else { 1000 },
                    last_seen_version: if dual { Some("0.1.5".to_owned()) } else { None },
                };
                let raw = serialize_ui_prefs_ini(&prefs);
                assert_eq!(parse_ui_prefs_ini(&raw), prefs);
            }
        }
        // Legacy file with only ui_scale_pct defaults dual_pane, top lists, and preview_width_dip.
        assert_eq!(
            parse_ui_prefs_ini("ui_scale_pct=125\n"),
            UiPrefs {
                ui_scale_pct: 125,
                ..UiPrefs::default()
            }
        );
        // Empty, comments, unknown keys, corrupt values -> safe defaults.
        assert_eq!(parse_ui_prefs_ini(""), UiPrefs::default());
        assert_eq!(
            parse_ui_prefs_ini("# comment\nother=120\n"),
            UiPrefs::default()
        );
        assert_eq!(
            parse_ui_prefs_ini(
                "ui_scale_pct=abc\ndual_pane=maybe\ntop_session_ids=x,5,5,2\npreview_width_dip=bad\nsort_most_used=wat\n"
            ),
            UiPrefs {
                top_session_ids: vec![5, 2],
                ..UiPrefs::default()
            }
        );
        // Out-of-range numeric values are clamped.
        assert_eq!(
            parse_ui_prefs_ini(
                "ui_scale_pct=40\ndual_pane=1\npreview_width_dip=50\nsort_most_used=1\npreview_media_volume=9999\n"
            ),
            UiPrefs {
                ui_scale_pct: 90,
                dual_pane: true,
                preview_width_dip: Some(PREVIEW_WIDTH_MIN_DIP),
                sort_most_used: true,
                preview_media_volume: 1000,
                ..UiPrefs::default()
            }
        );
        assert_eq!(parse_ui_prefs_ini("ui_scale_pct=999\n").ui_scale_pct, 150);
        assert_eq!(
            parse_ui_prefs_ini("preview_width_dip=9999\n").preview_width_dip,
            Some(PREVIEW_WIDTH_MAX_DIP)
        );
        assert_eq!(
            parse_ui_prefs_ini("preview_width_dip=auto\n").preview_width_dip,
            None
        );
    }

    #[test]
    fn toggle_and_sort_top_first_preserves_order() {
        let mut top = Vec::new();
        assert!(toggle_top_id(&mut top, 3));
        assert!(toggle_top_id(&mut top, 5));
        assert_eq!(top, vec![5, 3]);
        let mut items = vec![1u64, 2, 3, 4, 5];
        sort_top_first(&mut items, &top, |&x| x);
        assert_eq!(items, vec![5, 3, 1, 2, 4]);
        assert!(!toggle_top_id(&mut top, 5));
        assert_eq!(top, vec![3]);
        sort_top_first(&mut items, &top, |&x| x);
        assert_eq!(items, vec![3, 5, 1, 2, 4]);
    }
}
