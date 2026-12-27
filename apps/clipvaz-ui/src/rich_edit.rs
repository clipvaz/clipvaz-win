//! Native Win32 `RichEdit` (`MSFTEDIT.DLL`, `RICHEDIT50W`) wrapper for syntax-colored
//! inline editing inside the Preview Panel (`Raw` and `View` modes) with zero WebView2 bloat.
//! Falls back gracefully to classic `"EDIT"` if `msftedit.dll` cannot be loaded.

use std::ptr::null_mut;
use std::sync::OnceLock;

use clipvaz_core::code_highlight::{CodeLang, TokenKind, token_color_hex, tokenize_code_line};
use windows_sys::Win32::Foundation::{COLORREF, HWND, LPARAM, POINT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{HFONT, InvalidateRect};
use windows_sys::Win32::System::LibraryLoader::LoadLibraryW;
use windows_sys::Win32::UI::WindowsAndMessaging::{SendMessageW, WM_SETFONT, WM_SETREDRAW};
use windows_sys::w;

use crate::popup_chrome::rgb_to_colorref;

const EM_SETBKGNDCOLOR: u32 = 0x0443;
const EM_SETCHARFORMAT: u32 = 0x0444;
const EM_SETEVENTMASK: u32 = 0x0445;
const EM_EXGETSEL: u32 = 0x0434;
const EM_EXSETSEL: u32 = 0x0437;
const EM_SETLIMITTEXT: u32 = 0x00C5;
const EM_GETSCROLLPOS: u32 = 0x04DD;
const EM_SETSCROLLPOS: u32 = 0x04DE;

const ENM_CHANGE: usize = 0x0000_0001;
const SCF_SELECTION: usize = 0x0001;
const SCF_ALL: usize = 0x0004;
const CFM_BOLD: u32 = 0x0000_0001;
const CFM_BACKCOLOR: u32 = 0x0400_0000;
const CFM_COLOR: u32 = 0x4000_0000;
const CFE_BOLD: u32 = 0x0000_0001;
const CFE_AUTOBACKCOLOR: u32 = 0x0400_0000;
const CFE_AUTOCOLOR: u32 = 0x4000_0000;

/// Built-in variable suggestions shown in the Template Editor inline mention dropdown (`@` or `{{`).
pub const TEMPLATE_MENTION_VARS: &[(&str, &str)] = &[
    ("date", "Current date"),
    ("time", "Current time"),
    ("datetime", "Date & time"),
    ("day", "Weekday name"),
    ("iso", "ISO-8601 timestamp"),
    ("unix", "Unix epoch seconds"),
    ("uuid", "Random UUID"),
    ("clip", "Current clipboard"),
    ("user", "User name"),
    ("name", "Custom field"),
];

/// Cap live syntax highlighting so giant clips never stutter while typing.
pub const MAX_HIGHLIGHT_CHARS: usize = 8_000;

/// Generous text cap for preview editing (256 KiB).
const PREVIEW_LIMIT_CHARS: usize = 256 * 1024;

#[repr(C)]
#[derive(Clone, Copy)]
struct CharRange {
    cp_min: i32,
    cp_max: i32,
}

/// Exact Win32 `CHARFORMAT2W` layout (116 bytes on both x86 and x64).
#[repr(C)]
struct CharFormat2W {
    cb_size: u32,
    dw_mask: u32,
    dw_effects: u32,
    y_height: i32,
    y_offset: i32,
    cr_text_color: COLORREF,
    b_char_set: u8,
    b_pitch_and_family: u8,
    sz_face_name: [u16; 32],
    w_weight: u16,
    s_spacing: i16,
    cr_back_color: COLORREF,
    lcid: u32,
    dw_reserved: u32,
    s_style: i16,
    w_kerning: u16,
    b_underline_type: u8,
    b_animation: u8,
    b_rev_author: u8,
    b_underline_color: u8,
}

impl Default for CharFormat2W {
    fn default() -> Self {
        Self {
            cb_size: std::mem::size_of::<Self>() as u32,
            dw_mask: 0,
            dw_effects: 0,
            y_height: 0,
            y_offset: 0,
            cr_text_color: 0,
            b_char_set: 0,
            b_pitch_and_family: 0,
            sz_face_name: [0u16; 32],
            w_weight: 0,
            s_spacing: 0,
            cr_back_color: 0,
            lcid: 0,
            dw_reserved: 0,
            s_style: 0,
            w_kerning: 0,
            b_underline_type: 0,
            b_animation: 0,
            b_rev_author: 0,
            b_underline_color: 0,
        }
    }
}

/// Loads `msftedit.dll` at most once per process. Returns `true` when `RICHEDIT50W` is available.
pub fn is_available() -> bool {
    static LOADED: OnceLock<bool> = OnceLock::new();
    *LOADED.get_or_init(|| {
        let h = unsafe { LoadLibraryW(w!("msftedit.dll")) };
        !h.is_null()
    })
}

/// Window class to create for the Preview Panel editor (`RICHEDIT50W` or fallback `"EDIT"`).
pub fn window_class() -> *const u16 {
    if is_available() {
        w!("RICHEDIT50W")
    } else {
        w!("EDIT")
    }
}

/// Configures dark/light background, base text color, font, limit, and `ENM_CHANGE` event mask.
pub fn configure(hwnd: HWND, bg_rgb: u32, fg_rgb: u32, font: HFONT) {
    if hwnd.is_null() {
        return;
    }
    unsafe {
        if !font.is_null() {
            SendMessageW(hwnd, WM_SETFONT, font as WPARAM, 1);
        }
        SendMessageW(hwnd, EM_SETLIMITTEXT, PREVIEW_LIMIT_CHARS, 0);
        if is_available() {
            SendMessageW(hwnd, EM_SETBKGNDCOLOR, 0, rgb_to_colorref(bg_rgb) as LPARAM);
            SendMessageW(hwnd, EM_SETEVENTMASK, 0, ENM_CHANGE as LPARAM);
            let mut cf = CharFormat2W {
                dw_mask: CFM_COLOR,
                cr_text_color: rgb_to_colorref(fg_rgb),
                ..Default::default()
            };
            SendMessageW(
                hwnd,
                EM_SETCHARFORMAT,
                SCF_ALL,
                (&mut cf as *mut _) as LPARAM,
            );
        }
    }
}

/// Computes `(cp_min, cp_max, rgb)` token spans using UTF-16 code unit offsets.
/// Note: `RICHEDIT50W` treats each line break (`\r\n` or `\n`) as **1** character offset internally.
pub fn build_highlight_spans(
    text: &str,
    lang: CodeLang,
    dark: bool,
    base_fg_rgb: u32,
) -> Vec<(i32, i32, u32)> {
    let mut out = Vec::new();
    let mut cp: i32 = 0;
    let normalized = text.replace("\r\n", "\n");
    let mut budget = MAX_HIGHLIGHT_CHARS;
    for line in normalized.split('\n') {
        if budget == 0 {
            break;
        }
        let line_u16 = line.encode_utf16().count() as i32;
        let tokens = tokenize_code_line(line, lang);
        let mut cursor = cp;
        let mut covered = 0i32;
        for tok in tokens {
            let len_u16 = tok.text.encode_utf16().count() as i32;
            if len_u16 > 0 && tok.kind != TokenKind::Plain {
                let color = token_color_hex(tok.kind, dark);
                if color != base_fg_rgb {
                    out.push((cursor, cursor + len_u16, color));
                }
            }
            cursor += len_u16;
            covered += len_u16;
            if covered as usize >= budget {
                break;
            }
        }
        let consumed = line_u16.saturating_add(1).min(budget as i32);
        budget = budget.saturating_sub(consumed as usize);
        // Advance past this line + 1 char for RichEdit's single-char paragraph break.
        cp += line_u16 + 1;
    }
    out
}

/// Applies syntax highlighting in-place without triggering recursive `EN_CHANGE`,
/// flickering, or disturbing the user's caret, selection, or scroll position.
pub fn apply_syntax_colors(
    hwnd: HWND,
    text: &str,
    lang: Option<CodeLang>,
    dark: bool,
    base_fg_rgb: u32,
) {
    if hwnd.is_null() || !is_available() {
        return;
    }
    let spans = lang
        .filter(|_| !text.is_empty())
        .map(|l| build_highlight_spans(text, l, dark, base_fg_rgb))
        .unwrap_or_default();

    unsafe {
        // Suppress EN_CHANGE and painting during batch formatting.
        SendMessageW(hwnd, EM_SETEVENTMASK, 0, 0);
        SendMessageW(hwnd, WM_SETREDRAW, 0, 0);

        let mut saved_sel = CharRange {
            cp_min: 0,
            cp_max: 0,
        };
        let mut saved_scroll = POINT::default();
        SendMessageW(hwnd, EM_EXGETSEL, 0, (&mut saved_sel as *mut _) as LPARAM);
        SendMessageW(
            hwnd,
            EM_GETSCROLLPOS,
            0,
            (&mut saved_scroll as *mut _) as LPARAM,
        );

        let mut cf = CharFormat2W {
            dw_mask: CFM_COLOR,
            dw_effects: 0,
            cr_text_color: rgb_to_colorref(base_fg_rgb),
            ..Default::default()
        };
        SendMessageW(
            hwnd,
            EM_SETCHARFORMAT,
            SCF_ALL,
            (&mut cf as *mut _) as LPARAM,
        );

        for (cp_min, cp_max, rgb) in spans {
            let mut rng = CharRange { cp_min, cp_max };
            SendMessageW(hwnd, EM_EXSETSEL, 0, (&mut rng as *mut _) as LPARAM);
            cf.dw_effects &= !CFE_AUTOCOLOR;
            cf.cr_text_color = rgb_to_colorref(rgb);
            SendMessageW(
                hwnd,
                EM_SETCHARFORMAT,
                SCF_SELECTION,
                (&mut cf as *mut _) as LPARAM,
            );
        }

        SendMessageW(hwnd, EM_EXSETSEL, 0, (&mut saved_sel as *mut _) as LPARAM);
        SendMessageW(
            hwnd,
            EM_SETSCROLLPOS,
            0,
            (&mut saved_scroll as *mut _) as LPARAM,
        );
        SendMessageW(hwnd, EM_SETEVENTMASK, 0, ENM_CHANGE as LPARAM);
        SendMessageW(hwnd, WM_SETREDRAW, 1, 0);
        InvalidateRect(hwnd, null_mut(), 0);
    }
}

/// Finds UTF-16 ranges `(cp_min, cp_max)` of every `{{...}}` inline template chip.
/// Uses RichEdit's single-char newline convention (`\r\n` counts as 1 unit).
pub fn find_template_chip_spans(text: &str) -> Vec<(i32, i32)> {
    let normalized = text.replace("\r\n", "\n");
    let mut out = Vec::new();
    let mut byte_pos = 0usize;
    let mut u16_pos = 0i32;
    let bytes = normalized.as_bytes();
    while byte_pos < bytes.len() {
        if byte_pos + 1 < bytes.len()
            && bytes[byte_pos] == b'{'
            && bytes[byte_pos + 1] == b'{'
            && let Some(rel_end) = normalized[byte_pos + 2..].find("}}")
        {
            let inner = &normalized[byte_pos + 2..byte_pos + 2 + rel_end];
            if !inner.is_empty() && !inner.contains('\n') && inner.len() <= 64 {
                let total_bytes = rel_end + 4;
                let total_u16 = normalized[byte_pos..byte_pos + total_bytes]
                    .encode_utf16()
                    .count() as i32;
                out.push((u16_pos, u16_pos + total_u16));
                byte_pos += total_bytes;
                u16_pos += total_u16;
                continue;
            }
        }
        let ch = normalized[byte_pos..].chars().next().unwrap_or('\0');
        let cl = ch.len_utf8();
        u16_pos += ch.len_utf16() as i32;
        byte_pos += cl;
    }
    out
}

/// If `Backspace`/`Delete` happens right next to or inside a `{{...}}` chip, returns the
/// entire chip `(cp_min, cp_max)` so one single keypress removes the whole chip atomically.
pub fn atomic_chip_delete_range(
    text: &str,
    caret_u16: i32,
    is_backspace: bool,
) -> Option<(i32, i32)> {
    for (s, e) in find_template_chip_spans(text) {
        if is_backspace {
            if caret_u16 > s && caret_u16 <= e {
                return Some((s, e));
            }
        } else if caret_u16 >= s && caret_u16 < e {
            return Some((s, e));
        }
    }
    None
}

/// Detects an active `@prefix` or `{{prefix` mention trigger immediately before `caret_u16`.
/// Returns `(trigger_start_u16, lowercase_filter_prefix)`.
pub fn detect_template_mention(text: &str, caret_u16: i32) -> Option<(i32, String)> {
    let normalized = text.replace("\r\n", "\n");
    let target = caret_u16.max(0) as usize;
    let mut byte_idx = 0usize;
    let mut u16_idx = 0usize;
    for ch in normalized.chars() {
        if u16_idx >= target {
            break;
        }
        u16_idx += ch.len_utf16();
        byte_idx += ch.len_utf8();
    }
    let before = &normalized[..byte_idx];
    if let Some(pos) = before.rfind("{{") {
        let frag = &before[pos + 2..];
        if frag.len() <= 24
            && !frag.contains("}}")
            && frag
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
        {
            let start_u16 = before[..pos].encode_utf16().count() as i32;
            return Some((start_u16, frag.to_ascii_lowercase()));
        }
    }
    if let Some(pos) = before.rfind('@') {
        let prev_ok = pos == 0
            || before[..pos]
                .chars()
                .last()
                .is_some_and(|c| c.is_whitespace() || c == '(' || c == '[');
        let frag = &before[pos + 1..];
        if prev_ok
            && frag.len() <= 24
            && frag
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
        {
            let start_u16 = before[..pos].encode_utf16().count() as i32;
            return Some((start_u16, frag.to_ascii_lowercase()));
        }
    }
    None
}

/// Returns filtered built-in variable suggestions matching `prefix`.
pub fn filter_template_mentions(prefix: &str) -> Vec<(&'static str, &'static str)> {
    if prefix.is_empty() {
        return TEMPLATE_MENTION_VARS.to_vec();
    }
    TEMPLATE_MENTION_VARS
        .iter()
        .copied()
        .filter(|(name, _)| name.starts_with(prefix))
        .collect()
}

/// Reads current selection `(cp_min, cp_max)` from a `RICHEDIT50W` (or falls back via `EM_GETSEL`).
pub fn get_selection(hwnd: HWND) -> (i32, i32) {
    if hwnd.is_null() {
        return (0, 0);
    }
    let mut rng = CharRange {
        cp_min: 0,
        cp_max: 0,
    };
    unsafe {
        SendMessageW(hwnd, EM_EXGETSEL, 0, (&mut rng as *mut _) as LPARAM);
    }
    (rng.cp_min, rng.cp_max)
}

/// Replaces `[cp_min, cp_max)` with `replacement` inside `RICHEDIT50W`.
pub fn replace_range(hwnd: HWND, cp_min: i32, cp_max: i32, replacement: &str) {
    if hwnd.is_null() {
        return;
    }
    let mut rng = CharRange { cp_min, cp_max };
    let wide: Vec<u16> = replacement
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    unsafe {
        SendMessageW(hwnd, EM_EXSETSEL, 0, (&mut rng as *mut _) as LPARAM);
        SendMessageW(
            hwnd,
            0x00C2, /* EM_REPLACESEL */
            1,
            wide.as_ptr() as LPARAM,
        );
    }
}

/// Formats every `{{var}}` token in the Template Editor body as a bold colored inline pill chip
/// using `CHARFORMAT2W` (`CFM_COLOR | CFM_BACKCOLOR | CFM_BOLD`) without flicker or caret drift.
pub fn apply_template_chip_colors(
    hwnd: HWND,
    text: &str,
    dark: bool,
    bg_rgb: u32,
    base_fg_rgb: u32,
    accent_rgb: u32,
) {
    if hwnd.is_null() || !is_available() {
        return;
    }
    let spans = find_template_chip_spans(text);
    let chip_bg = if dark { 0x1F324D } else { 0xDBEAFE };
    let chip_fg = if dark { accent_rgb } else { 0x1D4ED8 };

    unsafe {
        SendMessageW(hwnd, EM_SETEVENTMASK, 0, 0);
        SendMessageW(hwnd, WM_SETREDRAW, 0, 0);
        SendMessageW(hwnd, EM_SETBKGNDCOLOR, 0, rgb_to_colorref(bg_rgb) as LPARAM);

        let mut saved_sel = CharRange {
            cp_min: 0,
            cp_max: 0,
        };
        let mut saved_scroll = POINT::default();
        SendMessageW(hwnd, EM_EXGETSEL, 0, (&mut saved_sel as *mut _) as LPARAM);
        SendMessageW(
            hwnd,
            EM_GETSCROLLPOS,
            0,
            (&mut saved_scroll as *mut _) as LPARAM,
        );

        let mut base_cf = CharFormat2W {
            dw_mask: CFM_COLOR | CFM_BACKCOLOR | CFM_BOLD,
            dw_effects: CFE_AUTOBACKCOLOR,
            cr_text_color: rgb_to_colorref(base_fg_rgb),
            cr_back_color: rgb_to_colorref(bg_rgb),
            ..Default::default()
        };
        SendMessageW(
            hwnd,
            EM_SETCHARFORMAT,
            SCF_ALL,
            (&mut base_cf as *mut _) as LPARAM,
        );

        for (cp_min, cp_max) in spans {
            let mut rng = CharRange { cp_min, cp_max };
            SendMessageW(hwnd, EM_EXSETSEL, 0, (&mut rng as *mut _) as LPARAM);
            let mut chip_cf = CharFormat2W {
                dw_mask: CFM_COLOR | CFM_BACKCOLOR | CFM_BOLD,
                dw_effects: CFE_BOLD,
                cr_text_color: rgb_to_colorref(chip_fg),
                cr_back_color: rgb_to_colorref(chip_bg),
                ..Default::default()
            };
            SendMessageW(
                hwnd,
                EM_SETCHARFORMAT,
                SCF_SELECTION,
                (&mut chip_cf as *mut _) as LPARAM,
            );
        }

        SendMessageW(hwnd, EM_EXSETSEL, 0, (&mut saved_sel as *mut _) as LPARAM);
        SendMessageW(
            hwnd,
            EM_SETSCROLLPOS,
            0,
            (&mut saved_scroll as *mut _) as LPARAM,
        );
        SendMessageW(hwnd, EM_SETEVENTMASK, 0, ENM_CHANGE as LPARAM);
        SendMessageW(hwnd, WM_SETREDRAW, 1, 0);
        InvalidateRect(hwnd, null_mut(), 0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn template_chip_spans_and_atomic_delete_work() {
        let s = "Hi {{name}},\nToday is {{date}}!";
        let spans = find_template_chip_spans(s);
        assert_eq!(spans.len(), 2);
        assert_eq!(spans[0], (3, 11)); // `{{name}}`
        assert_eq!(atomic_chip_delete_range(s, 11, true), Some((3, 11)));
        assert_eq!(atomic_chip_delete_range(s, 3, false), Some((3, 11)));
        assert_eq!(atomic_chip_delete_range(s, 12, true), None);
    }

    #[test]
    fn detect_template_mention_handles_at_and_braces() {
        assert_eq!(
            detect_template_mention("Hello @da", 9),
            Some((6, "da".to_owned()))
        );
        assert_eq!(
            detect_template_mention("Today {{ti", 10),
            Some((6, "ti".to_owned()))
        );
        assert_eq!(detect_template_mention("email@example.com", 17), None);
        assert_eq!(filter_template_mentions("da").len(), 3); // date, datetime, day
    }

    #[test]
    fn charformat2w_matches_win32_abi_size() {
        assert_eq!(std::mem::size_of::<CharFormat2W>(), 116);
    }

    #[test]
    fn highlight_spans_use_utf16_single_char_line_breaks() {
        let code = "let x = \"🚀\";\r\nreturn x;";
        let spans = build_highlight_spans(code, CodeLang::JavaScript, true, 0xE2E8F0);
        // `let` keyword at 0..3
        assert!(spans.iter().any(|&(a, b, _)| a == 0 && b == 3));
        // `return` starts after line 1 UTF-16 len (`let x = "🚀";` = 13 units) + 1 break = 14
        let line1_u16 = "let x = \"🚀\";".encode_utf16().count() as i32;
        assert_eq!(line1_u16, 13);
        let ret_start = line1_u16 + 1;
        assert!(
            spans
                .iter()
                .any(|&(a, b, _)| a == ret_start && b == ret_start + 6)
        );
    }

    #[test]
    fn highlight_spans_respects_max_highlight_chars_budget() {
        let long_code = "let x = 1;\n".repeat(1_500);
        let spans = build_highlight_spans(&long_code, CodeLang::JavaScript, true, 0xE2E8F0);
        let max_cp = spans.iter().map(|&(_, b, _)| b).max().unwrap_or(0);
        assert!(max_cp <= (MAX_HIGHLIGHT_CHARS as i32) + 20);
    }
}
