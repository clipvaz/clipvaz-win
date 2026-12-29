//! Win32 Hybrid Native Raycast-style command-palette popup (`440 x 440 DIP`, P1-06).
//! Uses embedded ComCtl32 v6 manifest so the native `EDIT` control renders caret,
//! selection highlight, IME composition, and cue banner with zero subclass hacks.

use std::cell::RefCell;
use std::collections::HashMap;
use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use std::ptr::{null, null_mut};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use clipvaz_core::smart_content::TransformOp;
use clipvaz_protocol::{CaptureMode, ClipSummaryDto, WireClipKind};
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Dwm::DwmFlush;
use windows_sys::Win32::Graphics::Gdi::{
    AddFontResourceExW, CLEARTYPE_NATURAL_QUALITY, ClientToScreen, CreateFontW, CreateSolidBrush,
    DeleteObject, FR_PRIVATE, GetMonitorInfoW, HBRUSH, HFONT, InvalidateRect,
    MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromWindow, OUT_TT_PRECIS, RemoveFontResourceExW,
    UpdateWindow,
};
use windows_sys::Win32::System::DataExchange::GetClipboardSequenceNumber;
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Memory::SetProcessWorkingSetSizeEx;
use windows_sys::Win32::System::Threading::GetCurrentProcess;
use windows_sys::Win32::UI::Controls::WM_MOUSELEAVE;
use windows_sys::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, GetDpiForWindow, SetProcessDpiAwarenessContext,
};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, ReleaseCapture, SetFocus, TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent, VK_APPS,
    VK_B, VK_CONTROL, VK_DELETE, VK_DOWN, VK_E, VK_ESCAPE, VK_F2, VK_F5, VK_M, VK_P, VK_Q,
    VK_RETURN, VK_S, VK_SHIFT, VK_SPACE, VK_T, VK_TAB, VK_UP,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, ES_AUTOHSCROLL,
    ES_AUTOVSCROLL, ES_MULTILINE, ES_NOHIDESEL, GWLP_USERDATA, GetClientRect, GetForegroundWindow,
    GetMessageW, GetWindowLongPtrW, GetWindowRect, GetWindowTextLengthW, GetWindowThreadProcessId,
    HTBOTTOM, HTBOTTOMLEFT, HTBOTTOMRIGHT, HTCAPTION, HTCLIENT, HTLEFT, HTRIGHT, HTTOP, HTTOPLEFT,
    HTTOPRIGHT, IDC_ARROW, IsWindowVisible, KillTimer, LWA_ALPHA, LoadCursorW, MINMAXINFO, MSG,
    MoveWindow, PostMessageW, PostQuitMessage, RegisterClassW, SW_HIDE, SW_SHOW, SWP_NOACTIVATE,
    SWP_NOZORDER, SWP_SHOWWINDOW, SendMessageW, SetForegroundWindow, SetLayeredWindowAttributes,
    SetTimer, SetWindowLongPtrW, SetWindowPos, SetWindowTextW, ShowWindow, TranslateMessage,
    WM_ACTIVATE, WM_APP, WM_CLOSE, WM_COMMAND, WM_DESTROY, WM_ERASEBKGND, WM_GETMINMAXINFO,
    WM_KEYDOWN, WM_KEYUP, WM_LBUTTONDBLCLK, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE,
    WM_MOUSEWHEEL, WM_NCACTIVATE, WM_NCCALCSIZE, WM_NCHITTEST, WM_NCLBUTTONDOWN, WM_PAINT,
    WM_RBUTTONUP, WM_SIZE, WM_TIMER, WNDCLASSW, WS_CHILD, WS_EX_LAYERED, WS_EX_TOOLWINDOW,
    WS_EX_TOPMOST, WS_POPUP, WS_TABSTOP, WS_THICKFRAME, WS_VISIBLE,
};
use windows_sys::core::w;

use crate::app_icons::{AppIconCache, query_process_basename};
use crate::ipc_client::{
    ClientError, ClipAnimation, ClipThumbnail, DaemonClient, ImageResizedInfo,
};
use crate::media_preview::{ActiveMediaPreview, PreviewMediaKind};
use crate::popup_chrome::{
    apply_solid_rounded_chrome, apply_window_chrome, cursor_in_window, is_dark_theme,
    is_owned_preview, read_edit_selection, read_window_text, read_windows_accent_rgb,
    rgb_to_colorref, set_dwm_cloak,
};
use crate::popup_layout::{
    CATEGORY_BAR_HEIGHT_DIP, CategoryBarLayout, CategoryBarParams, HeaderButtonsRects,
    MiniHitGeometry, MiniHitZone, TabBarRects, count_wrapped_lines, is_image_file_clip,
    item_display_text, item_row_metrics, mini_mode_hit_test, rect_contains, row_action_rects,
};
use crate::popup_menus::{
    create_template_reentrant_safe, execute_paste_action_reentrant_safe, paste_clip_reentrant_safe,
    paste_sensitive_ephemeral_reentrant_safe, paste_text_reentrant_safe,
    show_item_menu_reentrant_safe, show_session_menu_reentrant_safe,
    show_template_menu_reentrant_safe, use_template_reentrant_safe,
};
use crate::popup_paint::paint_popup;
use crate::popup_state::{
    ActiveTab, BgOpTracker, CategoryCounts, ClipKindFilter, MAX_QUEUE_LEN, PlaceholderAnimator,
    PopupState, PopupStatus, apply_at_completion, filter_items, is_terminal_exe, parse_query,
    strip_kind_tokens_from_query,
};
use crate::preview_popover::preview_wnd_proc;
use crate::render::{Fonts, Palette};
use crate::render_3d::Preview3D;

const POPUP_WIDTH_DIP: i32 = 420;
const POPUP_HEIGHT_DIP: i32 = 460;
const MINI_WIDTH_DIP: i32 = 300;
const MINI_HEIGHT_DIP: i32 = 388;
pub(crate) const SEARCH_BAR_HEIGHT_DIP: i32 = 36;
pub(crate) const SECTION_TOP_DIP: i32 = 44;
pub(crate) const LIST_TOP_DIP: i32 = 76;
pub(crate) const ROW_GAP_DIP: i32 = 0;
pub(crate) const FOOTER_HEIGHT_DIP: i32 = 30;
pub(crate) const MARGIN_DIP: i32 = 14;
pub(crate) const ROW_INSET_DIP: i32 = 8;
const EDIT_ID: isize = 101;
const SUBVIEW_TITLE_ID: isize = 103;
const SUBVIEW_BODY_ID: isize = 104;
pub(crate) const PREVIEW_EDIT_ID: isize = 102;
pub(crate) const PREVIEW_FIND_ID: isize = 109;
pub(crate) const PREVIEW_REPLACE_ID: isize = 110;

/// State for the inline Find & Replace bar docked inside the preview panel.
#[derive(Debug, Default)]
pub(crate) struct InlineFindState {
    pub(crate) open: bool,
    pub(crate) show_replace: bool,
    pub(crate) query: String,
    pub(crate) replace: String,
    pub(crate) case_sensitive: bool,
    pub(crate) use_regex: bool,
    pub(crate) matches: Vec<clipvaz_core::mini_tools::MatchSpan>,
    pub(crate) active_idx: usize,
    pub(crate) error: Option<&'static str>,
}

/// Interactive button hit-targets inside the inline Find & Replace bar.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum InlineFindHit {
    ToggleReplace,
    ToggleCase,
    ToggleRegex,
    Prev,
    Next,
    Close,
    ReplaceOne,
    ReplaceAll,
}
const CARET_TIMER_ID: usize = 1;
pub(crate) const PREVIEW_LEAVE_TIMER_ID: usize = 2;
pub(crate) const PREVIEW_ANIM_TIMER_ID: usize = 3;
const LOAD_ICONS_TIMER_ID: usize = 4;
const SCROLL_ANIM_TIMER_ID: usize = 5;
const HIGHLIGHT_ANIM_TIMER_ID: usize = 6;
const GIF_ANIM_TIMER_ID: usize = 7;
pub(crate) const MEDIA_TICK_TIMER_ID: usize = 8;
const MODEL3D_ANIM_TIMER_ID: usize = 9;
pub(crate) const SESSION_ROW_HEIGHT_DIP: i32 = 58;
pub(crate) const PREVIEW_LEAVE_DELAY_MS: u32 = 320;
pub(crate) const MENU_PASTE: usize = 1;
pub(crate) const MENU_PIN: usize = 2;
pub(crate) const MENU_DELETE: usize = 3;
pub(crate) const MENU_PASTE_PLAIN: usize = 4;
pub(crate) const MENU_PASTE_SAFE_1LINE: usize = 5;
pub(crate) const MENU_TOGGLE_QUEUE: usize = 6;
pub(crate) const MENU_SESSION_OPEN: usize = 20;
pub(crate) const MENU_SESSION_RENAME: usize = 21;
pub(crate) const MENU_SESSION_DELETE: usize = 22;
pub(crate) const MENU_TX_JSON_PRETTY: usize = 30;
pub(crate) const MENU_TX_JSON_MINIFY: usize = 31;
pub(crate) const MENU_TX_JWT_DECODE: usize = 32;
pub(crate) const MENU_TX_B64_DECODE: usize = 33;
pub(crate) const MENU_TX_B64_ENCODE: usize = 34;
pub(crate) const MENU_TX_HEX_RGB: usize = 35;
pub(crate) const MENU_TX_URL_CLEAN: usize = 36;
pub(crate) const MENU_TX_UPPER: usize = 37;
pub(crate) const MENU_TX_LOWER: usize = 38;
pub(crate) const MENU_TX_TITLE: usize = 39;
pub(crate) const MENU_TX_HTML_MD: usize = 40;
pub(crate) const MENU_TX_TBL_MD: usize = 41;
pub(crate) const MENU_TX_TBL_CSV: usize = 42;
pub(crate) const MENU_TX_TBL_JSON: usize = 43;
pub(crate) const MENU_TX_TBL_SQL: usize = 44;
pub(crate) const MENU_TX_TRIM_LINES: usize = 45;
pub(crate) const MENU_TX_SORT_UNIQUE: usize = 46;
pub(crate) const MENU_TX_JOIN_LINES: usize = 47;
pub(crate) const MENU_TX_UNWRAP_PDF: usize = 48;
pub(crate) const MENU_PASTE_AS_FILE: usize = 49;
pub(crate) const MENU_IMG_SCAN_QR: usize = 50;
pub(crate) const MENU_IMG_OCR: usize = 51;
pub(crate) const MENU_IMG_RESIZE_50: usize = 52;
pub(crate) const MENU_EXCLUDE_APP: usize = 53;
pub(crate) const MENU_SAVE_AS_TEMPLATE: usize = 59;
pub(crate) const MENU_TEMPLATE_USE: usize = 60;
pub(crate) const MENU_TEMPLATE_EDIT: usize = 61;
pub(crate) const MENU_TEMPLATE_DELETE: usize = 62;
pub(crate) const MENU_COMPRESS_PDF: usize = 67;
pub(crate) const MENU_TOGGLE_SHIFT_INSERT: usize = 69;
pub(crate) const MENU_OPEN_SOURCE_LINK: usize = 70;
pub(crate) const MENU_TX_CODE_BEAUTIFY: usize = 76;
pub(crate) const MENU_TX_CODE_MINIFY: usize = 77;
pub(crate) const MENU_TX_URL_ENCODE: usize = 78;
pub(crate) const MENU_TX_URL_DECODE: usize = 79;
pub(crate) const MENU_TX_JSON_ESCAPE: usize = 80;
pub(crate) const MENU_TX_JSON_UNESCAPE: usize = 81;
pub(crate) const MENU_TX_HASH_SHA256: usize = 82;
pub(crate) const MENU_TX_HASH_BLAKE3: usize = 83;
pub(crate) const MENU_IMG_TO_BASE64: usize = 84;
pub(crate) const MENU_BASE64_TO_IMG: usize = 85;
pub(crate) const MENU_TX_CAMEL: usize = 89;
pub(crate) const MENU_TX_SNAKE: usize = 90;
pub(crate) const MENU_TX_KEBAB: usize = 91;
pub(crate) const MENU_TX_PASCAL: usize = 92;
pub(crate) const MENU_TX_QUERY_TO_JSON: usize = 93;
pub(crate) const MENU_TX_JSON_TO_QUERY: usize = 94;
pub(crate) const MENU_TX_HEX_HSL: usize = 95;
pub(crate) const MENU_TX_HEX_OKLCH: usize = 96;
pub(crate) const MENU_TX_SVG_OPT: usize = 97;
pub(crate) const MENU_TX_SVG_CSS: usize = 98;
pub(crate) const MENU_TX_EXTRACT_EMAILS: usize = 99;
pub(crate) const MENU_TX_EXTRACT_WA: usize = 100;
pub(crate) const MENU_TX_MASK_PII: usize = 101;
pub(crate) const MENU_TX_HTML_ENT_ENC: usize = 130;
pub(crate) const MENU_TX_HTML_ENT_DEC: usize = 131;
pub(crate) const MENU_TX_SLUGIFY: usize = 132;
pub(crate) const MENU_TX_STRIP_ENV: usize = 133;
pub(crate) const MENU_TX_CFG_JSON: usize = 134;
pub(crate) const MENU_TX_CFG_YAML: usize = 135;
pub(crate) const MENU_TX_CFG_TOML: usize = 136;
pub(crate) const MENU_TX_HASH_MD5: usize = 137;
pub(crate) const MENU_FILE_VERIFY_HASH: usize = 138;
pub(crate) const MENU_TX_SENTENCE: usize = 140;
pub(crate) const MENU_TX_HASH_SHA512: usize = 141;
pub(crate) const MENU_TX_COLLAPSE_SPACES: usize = 142;
pub(crate) const MENU_TX_REMOVE_BLANKS: usize = 143;
pub(crate) const MENU_TX_ONE_SENTENCE_LINE: usize = 144;
pub(crate) const MENU_TX_LINE_NUMBERS: usize = 145;
pub(crate) const MENU_TX_SORT_ASC: usize = 146;
pub(crate) const MENU_TX_DEDUP_ORDER: usize = 147;
pub(crate) const MENU_TX_REVERSE_TEXT: usize = 148;
pub(crate) const MENU_TRANSLATE_DEFAULT: usize = 102;
pub(crate) const MENU_TRANSLATE_TO_BASE: usize = 110;
pub(crate) const MENU_SHOW_QR: usize = 210;
pub(crate) const MENU_TEAR_OFF_STICKER: usize = 211;
pub(crate) const MENU_AI_REWRITE: usize = 212;
pub(crate) const MENU_AI_SUMMARY: usize = 213;
pub(crate) const MENU_IMG_COMPRESS_WEBP: usize = 214;
pub(crate) const MENU_IMG_RESIZE_PRESET_BASE: usize = 220;
pub(crate) const MENU_TX_CURL_URL: usize = 230;
pub(crate) const MENU_TX_CURL_STRIP_HDRS: usize = 231;
pub(crate) const MENU_TX_CURL_FETCH: usize = 232;
pub(crate) const MENU_TX_CURL_PY_REQ: usize = 233;
pub(crate) const MENU_TX_ISO_TO_UNIX: usize = 234;
pub(crate) const MENU_TX_ULID_TO_ISO: usize = 235;
pub(crate) const MENU_TX_SWAP_SLASH: usize = 236;
pub(crate) const MENU_OPEN_PATH_EXPLORER: usize = 237;
pub(crate) const MENU_TX_AR_COPY: usize = 238;
pub(crate) const MENU_TX_AR_SCALE_50: usize = 239;
pub(crate) const MENU_TX_AR_SCALE_200: usize = 240;
pub(crate) const MENU_TX_NORMALIZE_CHAT: usize = 241;
pub(crate) const MENU_FIN_ADD_TAX: usize = 242;
pub(crate) const MENU_FIN_SPLIT_TAX: usize = 243;
pub(crate) const MENU_FIN_TERBILANG: usize = 244;
pub(crate) const MENU_FIN_SWAP_US_ID: usize = 245;
pub(crate) const MENU_FIN_RAW_NUM: usize = 246;
pub(crate) const MENU_FIN_DIRTY_SUM: usize = 247;
pub(crate) const MENU_TX_TBL_CSV_SEMI: usize = 248;
pub(crate) const MENU_UNIT_CONV_BASE: usize = 340;
pub(crate) const MENU_UNIT_CONV_RAW: usize = 349;
pub(crate) const MENU_PASTE_FORMAT_BASE: usize = 360;
pub(crate) const MENU_EXTRACT_BASE: usize = 400;
pub(crate) const MENU_LAN_SEND_QR: usize = 913;
pub(crate) const MENU_SESSION_KEEP_TOP: usize = 280;
pub(crate) const MENU_TEMPLATE_KEEP_TOP: usize = 281;
pub(crate) const MENU_CLIP_NOTE: usize = 282;
pub(crate) const MENU_WS_TOGGLE_GLOBAL: usize = 285;
pub(crate) const MENU_WS_MOVE_BASE: usize = 290;
pub(crate) const MENU_WS_SWITCH_BASE: usize = 300;
pub(crate) const MENU_WS_CLEAN_TOGGLE: usize = 306;
pub(crate) const MENU_WS_CLEAN_PINS: usize = 307;
pub(crate) const MENU_WS_MANAGE: usize = 308;
pub(crate) const MENU_WS_ADD: usize = 309;
pub(crate) const MENU_WS_RENAME: usize = 310;
pub(crate) const MENU_WS_COLOR: usize = 311;
pub(crate) const MENU_WS_DEL_MOVE: usize = 312;
const VK_OEM_5: u16 = 0xDC;
pub(crate) const EN_CHANGE: u16 = 0x0300;
const EM_SETSEL: u32 = 0x00B1;
const PREVIEW_CLASS_NAME: *const u16 = w!("ClipvazPreviewV1");
const PREVIEW_WIDTH_DIP: i32 = 340;
pub(crate) const PREVIEW_FOOTER_DIP: i32 = 26;
const PREVIEW_GAP_DIP: i32 = 2;
const MAX_FETCH_ROWS: u32 = clipvaz_protocol::MAX_PAGE_LIMIT;
const MAX_LOADED_HISTORY_ITEMS: usize = 500;
const SEARCH_DEBOUNCE_TIMER_ID: usize = 22;
const SEARCH_DEBOUNCE_MS: u32 = 45;
pub(crate) const TRANSLATE_POLL_TIMER_ID: usize = 12;
pub(crate) const TRANSLATE_POLL_MS: u32 = 60;
pub(crate) const ADDON_INSTALL_TIMER_ID: usize = 13;
pub(crate) const ADDON_INSTALL_POLL_MS: u32 = 120;
pub(crate) const BG_OP_POLL_TIMER_ID: usize = 14;
pub(crate) const OCR_ADDON_POLL_TIMER_ID: usize = 25;
pub(crate) const FFMPEG_ADDON_POLL_TIMER_ID: usize = 29;
pub(crate) const BG_OP_POLL_MS: u32 = 60;
const BG_OP_TIMEOUT_MS: u128 = 30_000;
const PLACEHOLDER_CYCLE_TIMER_ID: usize = 15;
const PLACEHOLDER_CYCLE_MS: u32 = 3_800;
const PLACEHOLDER_ANIM_TIMER_ID: usize = 16;
pub(crate) const PREVIEW_CARD_TICK_TIMER_ID: usize = 17;
const PLACEHOLDER_ANIM_MS: u32 = 16;
const FX_SYNC_TIMER_ID: usize = 23;
/// Open-delay timer (120 ms) for hover contextual popover on `•••`.
const HOVER_MENU_OPEN_TIMER_ID: usize = 18;
/// Non-blocking poll timer (60 ms) for background OpenGraph Rich Link Preview fetch.
const LINK_PREVIEW_POLL_TIMER_ID: usize = 19;
/// Non-blocking poll timer (150 ms) for background 12h OpenPhish/URLhaus feed cache refresh.
const THREAT_FEED_POLL_TIMER_ID: usize = 20;
/// Non-blocking poll timer (120 ms) active ONLY while a file conversion job is running.
pub(crate) const CONVERT_POLL_TIMER_ID: usize = 21;
/// One-shot idle trim timer (7 s after warm-hide) that releases daemon SQLite cache and OS working set.
const IDLE_TRIM_TIMER_ID: usize = 24;
const IDLE_TRIM_DELAY_MS: u32 = 7_000;
/// Non-blocking poll timer (250 ms) active ONLY while LAN Receive sub-view is open.
const LAN_SHARE_POLL_TIMER_ID: usize = 27;
const LAN_SHARE_POLL_MS: u32 = 250;
/// One-shot delayed history refresh timer (120 ms) after clipboard-first sub-view copies.
pub(crate) const DELAYED_REFRESH_TIMER_ID: usize = 28;
pub(crate) const DELAYED_REFRESH_MS: u32 = 120;
/// Non-blocking poll timer (100 ms) active ONLY while a freshly spawned daemon finishes booting.
const AUTO_RECONNECT_TIMER_ID: usize = 30;
/// Stage-2 idle exit timer (13 s after trim = 20 s total hidden) that exits `clipvaz-ui`
/// cleanly so true idle RAM drops to `clipvaz-daemon` alone; hotkey respawns UI on demand.
const IDLE_EXIT_TIMER_ID: usize = 26;
const IDLE_EXIT_AFTER_TRIM_MS: u32 = 13_000;
const MAX_ROW_THUMB_BYTES: usize = 8 * 1024 * 1024;
const LIST_THUMB_W: u32 = 160;
const LIST_THUMB_H: u32 = 96;
const FX_SYNC_POLL_MS: u32 = 180;

/// Action payload attached to a clickable Smart Chip in the main list or Expand Drawer.
#[derive(Debug, Clone)]
pub(crate) enum ChipClickTarget {
    GrabValue {
        value: String,
        secondary: clipvaz_core::smart_chips::ChipSecondaryAction,
    },
    Contextual {
        clip_id: u64,
        action: clipvaz_core::smart_chips::ContextualChipAction,
    },
}

/// Completed result from a non-blocking background UI operation (`BG_OP_POLL_TIMER_ID`).
pub(crate) enum BgOpOutcome {
    PasteText {
        source_clip_id: Option<u64>,
        text: String,
        notice: Option<String>,
    },
    HashMatch {
        clip_id: u64,
        algo: Option<&'static str>,
        report: String,
    },
    ImageResized(Result<ImageResizedInfo, ClientError>),
    OcrStructured {
        clip_id: u64,
        doc: clipvaz_protocol::OcrDocumentDto,
    },
    ShelfZipReady {
        path: String,
        count: usize,
        kb: usize,
    },
    Notice(String),
}

/// Active non-blocking background worker handle with request-ID staleness guard & `Esc` cancellation.
pub(crate) struct BgOpHandle {
    pub(crate) label: &'static str,
    pub(crate) started_at: Instant,
    pub(crate) cancel: Arc<AtomicBool>,
    pub(crate) rx: mpsc::Receiver<(u64, BgOpOutcome)>,
}

/// Live inline translation preview card state (`FR-34` / `AC-34.4`).
pub(crate) struct TranslationCardState {
    pub(crate) source_lang: String,
    pub(crate) target_lang: String,
    pub(crate) text: String,
    pub(crate) running: bool,
    pub(crate) completed_chunks: u32,
    pub(crate) total_chunks: u32,
}

/// Active one-click model pack download progress state (`AC-34.2`).
pub(crate) struct AddonInstallUiState {
    pub(crate) pending_clip_id: Option<u64>,
    pub(crate) pending_target_lang: Option<&'static str>,
    pub(crate) downloaded_bytes: u64,
    pub(crate) total_bytes: u64,
}
const WM_APP_WAKE_UI: u32 = WM_APP + clipvaz_protocol::WM_APP_WAKE_UI_OFFSET;
const WM_APP_SHOW_POPUP: u32 = WM_APP + clipvaz_protocol::WM_APP_SHOW_POPUP_OFFSET;
const WM_APP_OPEN_SETTINGS: u32 = WM_APP + clipvaz_protocol::WM_APP_OPEN_SETTINGS_OFFSET;
const WM_APP_TRAY_MENU: u32 = WM_APP + clipvaz_protocol::WM_APP_TRAY_MENU_OFFSET;
const WM_APP_SHOW_PASTE_STATUS: u32 = WM_APP + clipvaz_protocol::WM_APP_SHOW_PASTE_STATUS_OFFSET;

/// Optional startup view mode when launched from the system tray.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PopupLaunchMode {
    Normal,
    Settings,
    FixShortcut,
    PasteStatus,
    PrivacyBlur,
}

fn popup_class_name_for_instance(instance_key: &str) -> Vec<u16> {
    clipvaz_protocol::ui_window_class_for_instance(instance_key)
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect()
}

#[derive(Clone, Copy)]
pub(crate) enum PasteAction {
    Default(u64),
    PlainText(u64),
    SafeOneLine(u64),
    QueueNext {
        id: u64,
        queue_version: u64,
    },
    Transform {
        id: u64,
        op: TransformOp,
    },
    HtmlToMarkdown(u64),
    TableToMarkdown(u64),
    TableToCsv(u64),
    TableToCsvSemicolon(u64),
    TableToJson(u64),
    TableToSqlIn(u64),
    PasteAsFile(u64),
    ScanQr(u64),
    ShowQr(u64),
    LanShareSend(u64),
    ExtractOcr(u64),
    Translate {
        id: u64,
        target_lang: Option<&'static str>,
    },
    ResizeImage50(u64),
    ResizeImageMaxDim {
        id: u64,
        max_dim: u32,
        format: Option<&'static str>,
    },
    ImageToBase64(u64),
    Base64ToImageFile(u64),
    VerifyFileHashes(u64),
    FinanceAddTax(u64),
    FinanceSplitTax(u64),
    FinanceTerbilang(u64),
    FinanceDirtySum(u64),
    UnitConvert {
        id: u64,
        target_idx: Option<usize>,
    },
}

/// RAII handle for a process-private `.ttf`/`.otf` font loaded on hover (`FR_PRIVATE`).
/// Automatically frees all GDI `HFONT`s and unregisters the font on hover exit (`~0 idle RAM`).
pub(crate) struct LoadedFontSpecimen {
    wide_path: Vec<u16>,
    pub(crate) family: String,
    pub(crate) summary: String,
    pub(crate) display_font: HFONT,
    pub(crate) body_font: HFONT,
    pub(crate) small_font: HFONT,
}

impl LoadedFontSpecimen {
    fn load(
        path: &str,
        family: String,
        summary: String,
        scale: impl Fn(i32) -> i32,
    ) -> Option<Self> {
        let wide_path: Vec<u16> = OsStr::new(path)
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        let added = unsafe { AddFontResourceExW(wide_path.as_ptr(), FR_PRIVATE, null()) };
        if added == 0 {
            return None;
        }
        let wide_face: Vec<u16> = OsStr::new(&family)
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        let make = |h: i32| unsafe {
            CreateFontW(
                -h.max(10),
                0,
                0,
                0,
                400,
                0,
                0,
                0,
                1,
                OUT_TT_PRECIS as u32,
                0,
                CLEARTYPE_NATURAL_QUALITY,
                0,
                wide_face.as_ptr(),
            )
        };
        let display_font = make(scale(26));
        let body_font = make(scale(15));
        let small_font = make(scale(11));
        if display_font.is_null() || body_font.is_null() || small_font.is_null() {
            unsafe {
                if !display_font.is_null() {
                    DeleteObject(display_font.cast());
                }
                if !body_font.is_null() {
                    DeleteObject(body_font.cast());
                }
                if !small_font.is_null() {
                    DeleteObject(small_font.cast());
                }
                RemoveFontResourceExW(wide_path.as_ptr(), FR_PRIVATE, null());
            }
            return None;
        }
        Some(Self {
            wide_path,
            family,
            summary,
            display_font,
            body_font,
            small_font,
        })
    }
}

/// Cached snapshot of global Settings displayed inside `Route::Settings` (zero IPC during `WM_PAINT`).
#[derive(Debug, Clone)]
pub(crate) struct SettingsViewCache {
    pub media_bytes: u64,
    pub media_used_label: String,
    pub media_quota_mb: u32,
    pub hotkey_preset: String,
    pub win_v_override: bool,
    pub hotkey_conflict: bool,
    pub trans_preset: String,
    pub trans_lang: String,
    pub trans_disk_bytes: u64,
    pub img_max_dim: u32,
    pub img_format: String,
    pub pdf_mode: String,
    pub ignore_next_copy: bool,
    pub custom_blacklist: Vec<String>,
    pub ignore_patterns: Vec<String>,
    pub custom_ignored_formats: Vec<String>,
    pub source_title_enabled: bool,
    pub retention_text_days: u32,
    pub retention_media_days: u32,
    pub retention_max_items: u32,
    pub db_bytes: u64,
    pub temp_bytes: u64,
    pub daemon_ram_bytes: u64,
    pub ui_ram_bytes: u64,
    pub ocr_accurate_installed: bool,
    pub ocr_accurate_disk_bytes: u64,
    pub ocr_installing: bool,
    pub ffmpeg_managed_installed: bool,
    pub ffmpeg_disk_bytes: u64,
}

impl Default for SettingsViewCache {
    fn default() -> Self {
        Self {
            media_bytes: 0,
            media_used_label: "0 B".to_owned(),
            media_quota_mb: 256,
            hotkey_preset: "ctrl_shift_v".to_owned(),
            win_v_override: false,
            hotkey_conflict: false,
            trans_preset: "fast".to_owned(),
            trans_lang: clipvaz_core::translation::DEFAULT_TARGET_LANG.to_owned(),
            trans_disk_bytes: 0,
            img_max_dim: clipvaz_core::image_dib::DEFAULT_IMAGE_RESIZE_MAX_DIM,
            img_format: "webp".to_owned(),
            pdf_mode: "safe".to_owned(),
            ocr_accurate_installed: false,
            ocr_accurate_disk_bytes: 0,
            ocr_installing: false,
            ffmpeg_managed_installed: false,
            ffmpeg_disk_bytes: 0,
            ignore_next_copy: false,
            custom_blacklist: Vec::new(),
            ignore_patterns: Vec::new(),
            custom_ignored_formats: Vec::new(),
            source_title_enabled: true,
            retention_text_days: 180,
            retention_media_days: 30,
            retention_max_items: 10_000,
            db_bytes: 0,
            temp_bytes: 0,
            daemon_ram_bytes: 0,
            ui_ram_bytes: 0,
        }
    }
}

/// Async OpenGraph Rich Link Preview cache entry.
#[derive(Debug, Clone)]
pub(crate) enum LinkPreviewState {
    Loading,
    Loaded(crate::link_preview::FetchedLinkPreview),
    Failed,
}

/// Interactive click target inside the Rich Link Preview card.
#[derive(Debug, Clone)]
pub(crate) enum LinkCardAction {
    OpenUrl(String),
    CopyText(String),
}

/// Interactive click target inside the Smart Color & WCAG Contrast Inspector.
#[derive(Debug, Clone)]
pub(crate) enum ColorInspectorAction {
    CopyText(String),
    PasteText(String),
    SelectCompareRgb(u32),
    SwapCompare,
    PickCompareColor,
    StartInlineAdjust,
    PickEditColor,
    SaveEditedColor,
    CancelEditColor,
    SwitchRawEdit,
    SetHarmonyScheme(crate::preview_cards::HarmonyScheme),
}

impl Drop for LoadedFontSpecimen {
    fn drop(&mut self) {
        unsafe {
            DeleteObject(self.display_font.cast());
            DeleteObject(self.body_font.cast());
            DeleteObject(self.small_font.cast());
            RemoveFontResourceExW(self.wide_path.as_ptr(), FR_PRIVATE, null());
        }
    }
}

pub(crate) type MediaMetaCache = HashMap<String, (Option<String>, Option<u64>)>;
type FxFetchResult = Option<(String, Vec<(String, f64)>)>;

/// Interactive Before/After review state for image Auto-Trim inside the Preview Panel.
pub(crate) struct TrimPreviewState {
    pub(crate) clip_id: u64,
    pub(crate) orig_w: u32,
    pub(crate) orig_h: u32,
    pub(crate) orig_bgra: Vec<u8>,
    pub(crate) trim_w: u32,
    pub(crate) trim_h: u32,
    pub(crate) trim_bgra: Vec<u8>,
    pub(crate) show_after: bool,
}

pub(crate) struct WindowCtx {
    pub(crate) hwnd: HWND,
    pub(crate) edit_hwnd: HWND,
    pub(crate) preview_hwnd: HWND,
    pub(crate) preview_edit_hwnd: HWND,
    pub(crate) preview_find_hwnd: HWND,
    pub(crate) preview_replace_hwnd: HWND,
    pub(crate) inline_find: InlineFindState,
    pub(crate) inline_find_hits: RefCell<Vec<(RECT, InlineFindHit)>>,
    pub(crate) sel_bar: Option<crate::selection_bar::SelectionBarHost>,
    pub(crate) preview_bg_brush: HBRUSH,
    pub(crate) subview_field_brush: HBRUSH,
    pub(crate) preview_clip_id: Option<u64>,
    pub(crate) preview_text: String,
    pub(crate) preview_sel_chars: usize,
    pub(crate) preview_selections: HashMap<u64, (usize, usize)>,
    pub(crate) preview_dirty: bool,
    pub(crate) preview_thumb: Option<(u64, ClipThumbnail)>,
    pub(crate) preview_anim: Option<(u64, ClipAnimation)>,
    pub(crate) preview_anim_frame: usize,
    pub(crate) preview_font: Option<(u64, LoadedFontSpecimen)>,
    pub(crate) preview_media: Option<ActiveMediaPreview>,
    pub(crate) preview_3d: Option<Preview3D>,
    pub(crate) preview_rich: Option<(u64, clipvaz_core::rich_preview::RichPreviewDoc)>,
    pub(crate) preview_render_mode: bool,
    pub(crate) preview_pinned: bool,
    pub(crate) preview_sensitive_item: bool,
    pub(crate) preview_sensitive_reveal: Option<(u64, Instant)>,
    pub(crate) preview_is_file_list: bool,
    pub(crate) preview_file_raw: String,
    pub(crate) preview_cloud_load_allowed: Option<u64>,
    pub(crate) preview_oversized: bool,
    /// `(clip_id, original_text_opt, action_label)` for in-place preview transforms + `← Back` undo.
    pub(crate) preview_undo_backup: Option<(u64, Option<String>, String)>,
    pub(crate) preview_table_fmt: crate::preview_cards::TableConvertFmt,
    pub(crate) preview_table_transposed: bool,
    pub(crate) preview_table_sort: Option<(usize, bool)>,
    pub(crate) preview_url_disabled_params: Vec<usize>,
    pub(crate) preview_img_palette: Option<(u64, Vec<u32>)>,
    pub(crate) preview_can_trim: Option<(u64, bool)>,
    pub(crate) trim_preview: Option<TrimPreviewState>,
    pub(crate) preview_regex_test: Option<(u64, String, bool)>,
    pub(crate) preview_copied_key: Option<(String, Instant)>,
    pub(crate) preview_note: Option<(u64, String)>,
    pub(crate) preview_card_hits: RefCell<Vec<(RECT, crate::preview_cards::PreviewCardAction)>>,
    pub(crate) preview_scroll_px: i32,
    pub(crate) preview_max_scroll_px: std::cell::Cell<i32>,
    pub(crate) preview_width_dip: Option<u16>,
    pub(crate) preview_dock_side: crate::popup_layout::PreviewDockSide,
    pub(crate) preview_max_width_px: i32,
    pub(crate) preview_anchor_row_y: (i32, i32),
    pub(crate) preview_work_rc: RECT,
    pub(crate) preview_resize_hovered: bool,
    pub(crate) command_result: Option<clipvaz_core::mini_tools::SearchCommandResult>,
    pub(crate) autocomplete: Option<clipvaz_core::search_guide::AutocompleteResult>,
    pub(crate) autocomplete_idx: usize,
    pub(crate) autocomplete_rects: std::cell::RefCell<Vec<RECT>>,
    pub(crate) autocomplete_bounds: std::cell::Cell<RECT>,
    pub(crate) last_used_triggers: Vec<String>,
    pub(crate) scratchpad_active: bool,
    pub(crate) scratchpad_text: String,
    pub(crate) quick_edit_active: bool,
    pub(crate) rendered_inline_edit: bool,
    pub(crate) hover_more_target: Option<(u64, i32, i32)>,
    pub(crate) hash_matches: HashMap<u64, &'static str>,
    pub(crate) redact_mode: bool,
    pub(crate) ocr_overlay: Option<crate::view_router::OcrOverlayState>,
    pub(crate) ocr_engine_default: String,
    pub(crate) redact_dragging: bool,
    pub(crate) redact_drag_start: (i32, i32),
    pub(crate) redact_drag_cur: (i32, i32),
    pub(crate) redact_box_count: usize,
    pub(crate) redact_bgra: Option<Vec<u8>>,
    pub(crate) preview_img_rect: std::cell::Cell<RECT>,
    pub(crate) local_tz_offset_mins: i32,
    pub(crate) local_tz_label: String,
    pub(crate) row_thumbs: HashMap<u64, ClipThumbnail>,
    pub(crate) row_thumbs_order: Vec<u64>,
    pub(crate) row_thumbs_bytes: usize,
    pub(crate) onboarding_completed: bool,
    pub(crate) preview_alpha: u8,
    pub(crate) preview_target_alpha: u8,
    pub(crate) scroll_px: f32,
    pub(crate) scroll_target_px: f32,
    pub(crate) category_scroll_px: i32,
    pub(crate) highlight_session_id: Option<u64>,
    pub(crate) highlight_ticks: u8,
    pub(crate) fonts: Fonts,
    pub(crate) app_icons: AppIconCache,
    pub(crate) icons_ready: bool,
    pub(crate) dpi: i32,
    pub(crate) ui_scale_pct: u16,
    pub(crate) top_session_ids: Vec<u64>,
    pub(crate) top_template_ids: Vec<u64>,
    pub(crate) hide_from_capture: bool,
    pub(crate) auto_blur_calls: bool,
    pub(crate) dark: bool,
    pub(crate) palette: Palette,
    pub(crate) acrylic_active: bool,
    pub(crate) caret_visible: bool,
    pub(crate) ctrl_held: bool,
    pub(crate) mini_btn_hovered: bool,
    pub(crate) settings_hovered: bool,
    pub(crate) close_btn_hovered: bool,
    pub(crate) tracking_mouse: bool,
    pub(crate) tracking_preview_mouse: bool,
    pub(crate) in_menu: bool,
    pub(crate) drag_origin: Option<(u64, i32, i32)>,
    pub(crate) search_drag_origin: Option<(i32, i32)>,
    pub(crate) cat_drag_origin: Option<(i32, i32)>,
    pub(crate) drag_consumed_click: bool,
    pub(crate) target_hwnd: u64,
    pub(crate) target_pid: u32,
    pub(crate) target_exe: Option<String>,
    pub(crate) target_is_terminal: bool,
    pub(crate) observed_sequence: u32,
    pub(crate) instance_key: String,
    pub(crate) smoke_exit: bool,
    pub(crate) target_frecency: Vec<clipvaz_core::smart_chips::TargetFrecencyEntry>,
    pub(crate) smart_chip_cache:
        RefCell<HashMap<(u64, bool), clipvaz_core::smart_chips::ClipSmartChips>>,
    pub(crate) qr_probe_cache: RefCell<HashMap<u64, Option<String>>>,
    pub(crate) qr_probing: RefCell<std::collections::HashSet<u64>>,
    pub(crate) qr_probe_tx: mpsc::Sender<(u64, Option<String>)>,
    pub(crate) qr_probe_rx: mpsc::Receiver<(u64, Option<String>)>,
    pub(crate) preview_chips: clipvaz_core::smart_chips::ClipSmartChips,
    pub(crate) recommended_chip_rects: RefCell<Vec<(RECT, u64)>>,
    pub(crate) queue_res_rects: RefCell<[RECT; 4]>,
    pub(crate) queue_res_op_seq: u64,
    pub(crate) row_chip_rects: RefCell<Vec<(RECT, ChipClickTarget)>>,
    pub(crate) drawer_chip_rects: RefCell<Vec<(RECT, ChipClickTarget)>>,
    pub(crate) color_inspector_hits: RefCell<Vec<(RECT, ColorInspectorAction)>>,
    pub(crate) color_slider_rects: RefCell<Vec<(RECT, u8)>>,
    pub(crate) link_card_hits: RefCell<Vec<(RECT, LinkCardAction)>>,
    pub(crate) link_preview_cache: HashMap<String, LinkPreviewState>,
    pub(crate) link_preview_tx:
        mpsc::Sender<(String, Option<crate::link_preview::FetchedLinkPreview>)>,
    pub(crate) link_preview_rx:
        mpsc::Receiver<(String, Option<crate::link_preview::FetchedLinkPreview>)>,
    pub(crate) pending_link_urls: RefCell<Vec<String>>,
    pub(crate) link_fetches_in_flight: usize,
    pub(crate) threat_feeds: clipvaz_core::link_safety::ThreatFeedIndex,
    pub(crate) threat_feed_rx: Option<mpsc::Receiver<clipvaz_core::link_safety::ThreatFeedIndex>>,
    pub(crate) view_stack: crate::view_router::ViewStack,
    pub(crate) subview_hits: RefCell<Vec<(RECT, crate::subview_ui::SubViewHit)>>,
    pub(crate) subview_title_hwnd: HWND,
    pub(crate) subview_body_hwnd: HWND,
    pub(crate) subview_title_host: Option<crate::popup_chrome::FieldHost>,
    pub(crate) subview_body_host: Option<crate::popup_chrome::FieldHost>,
    pub(crate) subview_title_rc: Option<RECT>,
    pub(crate) subview_body_rc: Option<RECT>,
    pub(crate) mention_popup: Option<crate::popup_chrome::MentionPopup>,
    pub(crate) settings_cache: SettingsViewCache,
    pub(crate) settings_scroll_px: i32,
    pub(crate) settings_max_scroll_px: std::cell::Cell<i32>,
    pub(crate) legal_scroll_px: i32,
    pub(crate) legal_max_scroll_px: std::cell::Cell<i32>,
    pub(crate) color_compare_rgb: Option<u32>,
    pub(crate) color_harmony_scheme: crate::preview_cards::HarmonyScheme,
    pub(crate) unit_ctx: clipvaz_core::unit_engine::UnitContext,
    pub(crate) active_convert: Option<crate::convert_cards::ActiveConvertUiState>,
    pub(crate) next_convert_job_id: u64,
    pub(crate) last_convert_kind: HashMap<u8, clipvaz_protocol::WireConvertKind>,
    pub(crate) preview_media_meta_cache: RefCell<MediaMetaCache>,
    pub(crate) main_canvas: RefCell<Option<crate::render::Canvas>>,
    pub(crate) preview_canvas: RefCell<Option<crate::render::Canvas>>,
    pub(crate) workspaces: Vec<clipvaz_protocol::WireWorkspaceDto>,
    pub(crate) active_workspace_id: String,
    pub(crate) presentation: clipvaz_protocol::WirePresentationState,
    pub(crate) ws_pill_rect: std::cell::Cell<Option<RECT>>,
    pub(crate) ffmpeg_available: Option<bool>,
    pub(crate) ffmpeg_installing: bool,
    pub(crate) ffmpeg_install_pct: u8,
    pub(crate) ffmpeg_install_verifying: bool,
    pub(crate) color_compare_swapped: bool,
    pub(crate) color_edit_clip_id: Option<u64>,
    pub(crate) color_edit_rgb: Option<u32>,
    pub(crate) color_edit_hsl: Option<(f64, f64, f64)>,
    pub(crate) color_slider_dragging: Option<u8>,
    pub(crate) active_translate_job: Option<u64>,
    pub(crate) translate_spinner_tick: u8,
    pub(crate) last_translate_lang: String,
    pub(crate) ai_settings: crate::ai_client::AiSettings,
    pub(crate) translation_card: Option<TranslationCardState>,
    pub(crate) addon_install: Option<AddonInstallUiState>,
    pub(crate) bg_op_tracker: BgOpTracker,
    pub(crate) bg_op: Option<BgOpHandle>,
    pub(crate) bg_spinner_tick: u8,
    pub(crate) placeholder_anim: PlaceholderAnimator,
    pub(crate) finance_region: clipvaz_core::finance_tools::FinanceRegion,
    pub(crate) fx_cache: clipvaz_core::finance_tools::FxRatesCache,
    pub(crate) fx_fetch_rx: Option<mpsc::Receiver<FxFetchResult>>,
    pub(crate) auto_reconnect_ticks: u8,
    pub(crate) client: Option<DaemonClient>,
    pub(crate) state: PopupState,
}

impl WindowCtx {
    pub(crate) fn effective_dpi(&self) -> i32 {
        crate::ui_prefs::effective_dpi(self.dpi, self.ui_scale_pct)
    }

    pub(crate) fn dip(&self, value: i32) -> i32 {
        (value * self.effective_dpi() + 48) / 96
    }

    pub(crate) fn persist_ui_prefs(&self) {
        crate::ui_prefs::save_ui_prefs(&crate::ui_prefs::UiPrefs {
            ui_scale_pct: self.ui_scale_pct,
            dual_pane: self.preview_pinned,
            top_session_ids: self.top_session_ids.clone(),
            top_template_ids: self.top_template_ids.clone(),
            preview_width_dip: self.preview_width_dip,
            sort_most_used: self.state.sort_most_used,
            hide_from_capture: self.hide_from_capture,
            auto_blur_calls: self.auto_blur_calls,
            onboarding_completed: self.onboarding_completed,
        });
    }

    /// Applies `WDA_EXCLUDEFROMCAPTURE` to both popup and preview windows.
    pub(crate) fn apply_screen_capture_affinity(&self) {
        let _ = crate::screen_share::apply_display_affinity(self.hwnd, self.hide_from_capture);
        if !self.preview_hwnd.is_null() {
            let _ = crate::screen_share::apply_display_affinity(
                self.preview_hwnd,
                self.hide_from_capture,
            );
        }
    }

    /// Stops any active daemon LAN QR Share session when leaving the share screen.
    pub(crate) fn stop_active_lan_share_if_needed(&mut self) {
        unsafe { KillTimer(self.hwnd, LAN_SHARE_POLL_TIMER_ID) };
        if let Some(client) = self.client.as_mut()
            && let Ok(status) = client.get_lan_share_status()
            && status.active
        {
            let _ = client.stop_lan_share();
            self.state.notice = Some(if status.transfer_count > 0 {
                format!(
                    "Stopped LAN sharing ({} transfer(s))",
                    status.transfer_count
                )
            } else {
                "Stopped LAN sharing".to_owned()
            });
        }
    }

    /// Computes the auto-fit height (in physical pixels) for the current preview content
    /// at a given panel width, including Smart Chips bar, Smart Card Dock, and footer.
    pub(crate) fn recompute_preview_autofit_height(&self, width_px: i32) -> i32 {
        let eff_dpi = self.effective_dpi().max(86);
        let width_dip = ((width_px.max(120) * 96 + eff_dpi / 2) / eff_dpi).max(200);
        let item_id = self.preview_clip_id.unwrap_or(0);
        let rich_ref = self
            .preview_rich
            .as_ref()
            .filter(|(id, _)| *id == item_id)
            .map(|(_, d)| d);
        let dock_h = crate::preview_popover::compute_smart_card_dock_h(self, rich_ref);
        let chip_top_reserve =
            crate::preview_popover::compute_preview_chips_bar_height(self, width_px);

        if self.state.multi_selected.len() >= 2 {
            return self.dip(220) + dock_h;
        }
        if self.preview_sensitive_item {
            return self.dip(200);
        }
        if self.preview_font.is_some() {
            return self.dip(188) + chip_top_reserve;
        }
        if self.preview_3d.is_some() {
            return self.dip(340) + chip_top_reserve;
        }
        if let Some(ref media) = self.preview_media {
            let media_dip = if media.kind == crate::media_preview::PreviewMediaKind::Audio {
                142
            } else {
                256
            };
            return self.dip(media_dip) + chip_top_reserve;
        }
        let img_dims = self
            .preview_anim
            .as_ref()
            .filter(|(id, _)| *id == item_id)
            .map(|(_, a)| (a.orig_width.max(a.width), a.orig_height.max(a.height)))
            .or_else(|| {
                self.preview_thumb
                    .as_ref()
                    .filter(|(id, _)| *id == item_id)
                    .map(|(_, t)| (t.orig_width.max(t.width), t.orig_height.max(t.height)))
            });
        if let Some((ow, oh)) = img_dims {
            let draw_w = (width_dip - 20).max(160) as f32;
            let draw_h = ((oh.max(1) as f32 * draw_w) / ow.max(1) as f32)
                .round()
                .clamp(96.0, 720.0) as i32;
            let img_bar = if !self.redact_mode && self.ocr_overlay.is_none() {
                30
            } else {
                0
            };
            return self.dip(draw_h + 20 + img_bar + PREVIEW_FOOTER_DIP)
                + chip_top_reserve
                + dock_h;
        }

        let show_rendered = rich_ref.is_some() && self.preview_render_mode && !self.preview_dirty;
        if let Some(doc) = rich_ref
            && show_rendered
        {
            return match doc.kind {
                clipvaz_core::rich_preview::RichPreviewKind::Color => self.dip(536) + dock_h,
                clipvaz_core::rich_preview::RichPreviewKind::Url => {
                    let raw_url = self.preview_text.trim();
                    let safety = clipvaz_core::link_safety::assess_link_safety(
                        raw_url,
                        Some(&self.threat_feeds),
                    );
                    let (og_dims, is_loading, has_desc) = match self.link_preview_cache.get(raw_url)
                    {
                        Some(LinkPreviewState::Loaded(f)) => (
                            f.image_bgra.as_ref().map(|(w, h, _)| (*w, *h)),
                            false,
                            !f.meta.description.trim().is_empty(),
                        ),
                        Some(LinkPreviewState::Loading) => (None, true, true),
                        _ => (None, false, true),
                    };
                    let url_dip = crate::preview_popover::compute_link_preview_content_height_dip(
                        width_dip,
                        safety.primary_reason.is_some(),
                        og_dims,
                        is_loading,
                        has_desc,
                    );
                    self.dip(url_dip) + chip_top_reserve + dock_h
                }
                _ => {
                    let rich_h_dip =
                        crate::popup_layout::estimate_rich_blocks_height_dip(doc, width_dip);
                    self.dip((rich_h_dip + PREVIEW_FOOTER_DIP).max(112)) + chip_top_reserve + dock_h
                }
            };
        }

        let chars_per_line = ((width_dip - 32) / 7).max(24) as usize;
        let lines =
            crate::popup_layout::count_text_wrapped_lines(&self.preview_text, chars_per_line)
                as i32;
        let find_bar_h = crate::preview_popover::compute_inline_find_bar_h(self);
        self.dip((lines * 18 + 24 + PREVIEW_FOOTER_DIP).max(108))
            + chip_top_reserve
            + find_bar_h
            + dock_h
    }

    /// Re-fits the visible preview window height to its current content (e.g. after async OG fetch).
    pub(crate) fn refit_preview_window_height(&mut self) {
        if self.preview_hwnd.is_null() || unsafe { IsWindowVisible(self.preview_hwnd) } == 0 {
            return;
        }
        let mut rc = RECT::default();
        unsafe { GetWindowRect(self.preview_hwnd, &mut rc) };
        let pw = (rc.right - rc.left).max(self.dip(200));
        let desired_ph = self.recompute_preview_autofit_height(pw);
        let (row_top, row_bot) = self.preview_anchor_row_y;
        let (y, ph) = crate::popup_layout::resolve_preview_vertical(
            row_top,
            row_bot,
            self.preview_work_rc,
            self.dip(12),
            desired_ph,
            self.dip(96),
        );
        if (rc.bottom - rc.top) != ph || rc.top != y {
            unsafe {
                SetWindowPos(
                    self.preview_hwnd,
                    null_mut(),
                    rc.left,
                    y,
                    pw,
                    ph,
                    SWP_NOACTIVATE | SWP_NOZORDER,
                );
            }
            self.layout_preview_children(pw, ph);
        }
    }

    /// Repositions the preview edit and inline Find & Replace child controls cleanly inside `preview_hwnd`.
    pub(crate) fn layout_preview_children(&self, pw: i32, ph: i32) {
        if self.preview_edit_hwnd.is_null() {
            return;
        }
        let item_id = self.preview_clip_id.unwrap_or(0);
        let non_text = self.state.multi_selected.len() >= 2
            || self.preview_sensitive_item
            || self
                .preview_thumb
                .as_ref()
                .is_some_and(|(id, _)| *id == item_id)
            || self
                .preview_anim
                .as_ref()
                .is_some_and(|(id, _)| *id == item_id)
            || self
                .preview_font
                .as_ref()
                .is_some_and(|(id, _)| *id == item_id)
            || self
                .preview_media
                .as_ref()
                .is_some_and(|m| m.clip_id == item_id)
            || self
                .preview_3d
                .as_ref()
                .is_some_and(|m| m.clip_id == item_id);
        unsafe {
            if non_text {
                ShowWindow(self.preview_edit_hwnd, SW_HIDE);
                if !self.preview_find_hwnd.is_null() {
                    ShowWindow(self.preview_find_hwnd, SW_HIDE);
                }
                if !self.preview_replace_hwnd.is_null() {
                    ShowWindow(self.preview_replace_hwnd, SW_HIDE);
                }
                return;
            }
            let pad_x = self.dip(10);
            let pad_y = self.dip(8);
            let footer_h = self.dip(PREVIEW_FOOTER_DIP);
            let rich_ref = self
                .preview_rich
                .as_ref()
                .filter(|(id, _)| *id == item_id)
                .map(|(_, d)| d);
            let dock_h = crate::preview_popover::compute_smart_card_dock_h(self, rich_ref);
            let chip_top_reserve =
                crate::preview_popover::compute_preview_chips_bar_height(self, pw);
            let find_bar_h = crate::preview_popover::compute_inline_find_bar_h(self);
            if find_bar_h > 0 {
                let lay = crate::preview_popover::compute_inline_find_layout(
                    pw,
                    chip_top_reserve,
                    self.inline_find.show_replace,
                    |v| self.dip(v),
                );
                if !self.preview_find_hwnd.is_null() {
                    let rc = lay.find_input;
                    MoveWindow(
                        self.preview_find_hwnd,
                        rc.left + self.dip(6),
                        rc.top + self.dip(2),
                        (rc.right - rc.left - self.dip(12)).max(24),
                        (rc.bottom - rc.top - self.dip(4)).max(14),
                        1,
                    );
                    ShowWindow(self.preview_find_hwnd, SW_SHOW);
                }
                if !self.preview_replace_hwnd.is_null() {
                    if let Some(rc) = lay.replace_input {
                        MoveWindow(
                            self.preview_replace_hwnd,
                            rc.left + self.dip(6),
                            rc.top + self.dip(2),
                            (rc.right - rc.left - self.dip(12)).max(24),
                            (rc.bottom - rc.top - self.dip(4)).max(14),
                            1,
                        );
                        ShowWindow(self.preview_replace_hwnd, SW_SHOW);
                    } else {
                        ShowWindow(self.preview_replace_hwnd, SW_HIDE);
                    }
                }
            } else {
                if !self.preview_find_hwnd.is_null() {
                    ShowWindow(self.preview_find_hwnd, SW_HIDE);
                }
                if !self.preview_replace_hwnd.is_null() {
                    ShowWindow(self.preview_replace_hwnd, SW_HIDE);
                }
            }
            MoveWindow(
                self.preview_edit_hwnd,
                pad_x,
                pad_y + chip_top_reserve + find_bar_h,
                (pw - pad_x * 2).max(40),
                (ph - footer_h - dock_h - pad_y * 2 - chip_top_reserve - find_bar_h).max(24),
                1,
            );
        }
    }

    /// Resets any manual preview panel width back to responsive auto-expand mode.
    pub(crate) fn reset_preview_width_to_auto(&mut self) {
        self.preview_width_dip = None;
        self.persist_ui_prefs();
        self.state.notice = Some("Preview width reset to Auto".to_owned());
        self.invalidate();
        if self.preview_clip_id.is_some() {
            self.preview_clip_id = None;
            let _ = self.sync_hover_preview(None);
        }
    }

    pub(crate) fn is_session_top(&self, id: u64) -> bool {
        self.top_session_ids.contains(&id)
    }

    pub(crate) fn is_template_top(&self, id: u64) -> bool {
        self.top_template_ids.contains(&id)
    }

    pub(crate) fn toggle_session_top(&mut self, id: u64) {
        let kept = crate::ui_prefs::toggle_top_id(&mut self.top_session_ids, id);
        self.persist_ui_prefs();
        crate::ui_prefs::sort_top_first(&mut self.state.sessions, &self.top_session_ids, |s| s.id);
        self.state.notice = Some(if kept {
            "Session kept at top".to_owned()
        } else {
            "Removed from top".to_owned()
        });
        self.invalidate();
    }

    pub(crate) fn toggle_template_top(&mut self, id: u64) {
        let kept = crate::ui_prefs::toggle_top_id(&mut self.top_template_ids, id);
        self.persist_ui_prefs();
        crate::ui_prefs::sort_top_first(&mut self.state.templates, &self.top_template_ids, |t| {
            t.id
        });
        self.state.notice = Some(if kept {
            "Template kept at top".to_owned()
        } else {
            "Removed from top".to_owned()
        });
        self.invalidate();
    }

    /// Re-sends `WM_SETFONT` to live child `EDIT` controls before dropping the previous `Fonts`.
    pub(crate) fn apply_fonts(&mut self, new_fonts: Fonts) {
        unsafe {
            if !self.edit_hwnd.is_null() {
                SendMessageW(self.edit_hwnd, 0x0030, new_fonts.search as WPARAM, 1);
            }
            if !self.subview_title_hwnd.is_null() {
                SendMessageW(self.subview_title_hwnd, 0x0030, new_fonts.body as WPARAM, 1);
            }
            if !self.subview_body_hwnd.is_null() {
                SendMessageW(self.subview_body_hwnd, 0x0030, new_fonts.body as WPARAM, 1);
            }
            if !self.preview_edit_hwnd.is_null() {
                SendMessageW(
                    self.preview_edit_hwnd,
                    0x0030,
                    new_fonts.search as WPARAM,
                    1,
                );
            }
            if !self.preview_find_hwnd.is_null() {
                SendMessageW(self.preview_find_hwnd, 0x0030, new_fonts.small as WPARAM, 1);
            }
            if !self.preview_replace_hwnd.is_null() {
                SendMessageW(
                    self.preview_replace_hwnd,
                    0x0030,
                    new_fonts.small as WPARAM,
                    1,
                );
            }
        }
        self.fonts = new_fonts;
    }

    /// Updates theme flag, DWM chrome, GDI brushes, and palette together.
    pub(crate) fn apply_theme(&mut self, dark: bool, palette: Palette) {
        if self.dark != dark {
            self.dark = dark;
            self.acrylic_active = apply_window_chrome(self.hwnd, dark);
            if !self.preview_hwnd.is_null() {
                apply_solid_rounded_chrome(self.preview_hwnd, dark);
            }
            if !self.preview_bg_brush.is_null() {
                unsafe { DeleteObject(self.preview_bg_brush.cast()) };
            }
            self.preview_bg_brush = unsafe { CreateSolidBrush(rgb_to_colorref(palette.bg)) };
            if !self.subview_field_brush.is_null() {
                unsafe { DeleteObject(self.subview_field_brush.cast()) };
            }
            let field_bg = Palette::field_bg(dark);
            self.subview_field_brush = unsafe { CreateSolidBrush(rgb_to_colorref(field_bg)) };
        }
        self.palette = palette;
        if !self.preview_edit_hwnd.is_null() {
            let font = if self.preview_code_lang().is_some() {
                self.fonts.mono
            } else {
                self.fonts.search
            };
            crate::rich_edit::configure(self.preview_edit_hwnd, palette.bg, palette.fg, font);
            self.apply_preview_syntax_colors();
        }
        let fbg = Palette::field_bg(dark);
        if let Some(ref mut h) = self.subview_title_host {
            h.set_theme(fbg, palette.fg);
        }
        if let Some(ref mut h) = self.subview_body_host {
            h.set_theme(fbg, palette.fg);
        }
        if !self.subview_title_hwnd.is_null() {
            crate::rich_edit::configure(self.subview_title_hwnd, fbg, palette.fg, self.fonts.body);
        }
        if !self.subview_body_hwnd.is_null() {
            crate::rich_edit::configure(self.subview_body_hwnd, fbg, palette.fg, self.fonts.body);
        }
        if !self.preview_find_hwnd.is_null() {
            crate::rich_edit::configure(self.preview_find_hwnd, fbg, palette.fg, self.fonts.small);
        }
        if !self.preview_replace_hwnd.is_null() {
            crate::rich_edit::configure(
                self.preview_replace_hwnd,
                fbg,
                palette.fg,
                self.fonts.small,
            );
        }
    }

    /// Returns the detected `CodeLang` for the currently previewed clip, if it is code/JSON/SQL/config.
    pub(crate) fn preview_code_lang(&self) -> Option<clipvaz_core::code_highlight::CodeLang> {
        let from_rich = self
            .preview_rich
            .as_ref()
            .filter(|(id, _)| self.preview_clip_id == Some(*id))
            .and_then(|(_, d)| d.kind.code_lang());
        if from_rich.is_some() {
            return from_rich;
        }
        if self.preview_text.is_empty() || self.scratchpad_active {
            return None;
        }
        clipvaz_core::code_highlight::detect_code_language(&self.preview_text, None)
    }

    /// Re-applies native `RichEdit` syntax coloring & font to `preview_edit_hwnd` (zero flicker).
    pub(crate) fn apply_preview_syntax_colors(&self) {
        if self.preview_edit_hwnd.is_null()
            || !crate::rich_edit::is_available()
            || unsafe { IsWindowVisible(self.preview_edit_hwnd) } == 0
        {
            return;
        }
        let lang = self.preview_code_lang();
        let text = read_window_text(self.preview_edit_hwnd).replace("\r\n", "\n");
        let font = if lang.is_some() {
            self.fonts.mono
        } else {
            self.fonts.search
        };
        crate::rich_edit::configure(
            self.preview_edit_hwnd,
            self.palette.bg,
            self.palette.fg,
            font,
        );
        crate::rich_edit::apply_syntax_colors(
            self.preview_edit_hwnd,
            &text,
            lang,
            self.dark,
            self.palette.fg,
        );
    }

    /// Updates global UI scale (`90%–150%`), rebuilds fonts, resizes/re-clamps window, and persists.
    pub(crate) fn apply_ui_scale(&mut self, new_pct: u16) {
        let clamped = crate::ui_prefs::clamp_ui_scale(new_pct);
        self.ui_scale_pct = clamped;
        self.persist_ui_prefs();
        let eff = self.effective_dpi();
        self.apply_fonts(Fonts::new(|v| (v * eff + 48) / 96));
        self.hide_preview();

        let w = self.dip(if self.state.mini_mode {
            MINI_WIDTH_DIP
        } else {
            POPUP_WIDTH_DIP
        });
        let h = self.dip(POPUP_HEIGHT_DIP);
        let mut wr = RECT::default();
        if unsafe { GetWindowRect(self.hwnd, &mut wr) } != 0 {
            let mon = unsafe { MonitorFromWindow(self.hwnd, MONITOR_DEFAULTTONEAREST) };
            let mut mi = MONITORINFO {
                cbSize: std::mem::size_of::<MONITORINFO>() as u32,
                ..Default::default()
            };
            let (nx, ny) = if unsafe { GetMonitorInfoW(mon, &mut mi) } != 0 {
                let work = mi.rcWork;
                let max_x = (work.right - w).max(work.left);
                let max_y = (work.bottom - h).max(work.top);
                (
                    wr.left.clamp(work.left, max_x),
                    wr.top.clamp(work.top, max_y),
                )
            } else {
                (wr.left, wr.top)
            };
            unsafe {
                SetWindowPos(
                    self.hwnd,
                    null_mut(),
                    nx,
                    ny,
                    w,
                    h,
                    SWP_NOZORDER | SWP_NOACTIVATE,
                );
            }
        }
        self.clamp_scroll();
        self.invalidate();
    }

    /// Returns `true` only when `clipvaz-ui` is idle and safe to exit cleanly without
    /// interrupting any visible UI, menu, or active background operation.
    pub(crate) fn can_exit_on_idle(&self, window_visible: bool) -> bool {
        can_exit_on_idle_flags(
            window_visible,
            self.in_menu,
            self.active_translate_job.is_some(),
            self.addon_install.is_some(),
            self.bg_op.is_some(),
            self.active_convert.is_some(),
        )
    }

    /// Releases decoded bitmaps, animations, rich preview buffers, and transient caches
    /// when the popup hides to standby so idle working set stays minimal.
    /// Preserves `preview_pinned` so Dual-Pane preference survives across wakes.
    pub(crate) fn trim_standby_memory(&mut self) {
        self.hide_preview();
        self.preview_thumb = None;
        self.row_thumbs.clear();
        self.row_thumbs.shrink_to_fit();
        self.row_thumbs_order.clear();
        self.row_thumbs_order.shrink_to_fit();
        self.row_thumbs_bytes = 0;
        self.smart_chip_cache.borrow_mut().clear();
        self.qr_probe_cache.borrow_mut().clear();
        self.hash_matches.clear();
        self.hash_matches.shrink_to_fit();
        self.preview_selections.clear();
        self.preview_selections.shrink_to_fit();
        *self.main_canvas.borrow_mut() = None;
        *self.preview_canvas.borrow_mut() = None;
        self.bg_op = None;
    }

    /// Toggles keyboard-driven Dual-Pane preview (`Ctrl + \`) for the selected item
    /// and remembers the choice persistently across wakes and restarts.
    pub(crate) fn toggle_dual_pane_preview(&mut self) -> Option<HWND> {
        if self.preview_pinned {
            self.preview_pinned = false;
            self.persist_ui_prefs();
            self.hide_preview();
            self.state.notice = Some("Dual-Pane preview: Off".to_owned());
            None
        } else {
            self.preview_pinned = true;
            self.persist_ui_prefs();
            self.state.notice = Some("Dual-Pane preview: On (remembered)".to_owned());
            self.sync_pinned_preview()
        }
    }

    /// Returns remaining reveal seconds (1..=5) if the currently previewed sensitive clip is revealed.
    pub(crate) fn sensitive_reveal_remaining_secs(&self) -> Option<u64> {
        let cid = self.preview_clip_id?;
        let (rev_id, until) = self.preview_sensitive_reveal?;
        if rev_id != cid {
            return None;
        }
        let now = Instant::now();
        if until > now {
            Some((until - now).as_secs().max(1))
        } else {
            None
        }
    }

    /// Applies a non-destructive in-place preview update (e.g. Clean Invisible Chars, OCR, QR)
    /// so the user sees the result first and can click `← Back` to restore the original clip.
    pub(crate) fn apply_preview_transform(&mut self, clip_id: u64, label: &str, new_text: String) {
        if self
            .preview_undo_backup
            .as_ref()
            .is_none_or(|(id, _, _)| *id != clip_id)
        {
            let orig = if self.preview_text.is_empty() {
                None
            } else {
                Some(self.preview_text.clone())
            };
            self.preview_undo_backup = Some((clip_id, orig, label.to_owned()));
        } else if let Some((_, _, ref mut lbl)) = self.preview_undo_backup {
            *lbl = label.to_owned();
        }
        self.preview_clip_id = Some(clip_id);
        self.preview_thumb = None;
        self.preview_anim = None;
        self.preview_rich = None;
        self.preview_text = new_text.clone();
        self.preview_chips = clipvaz_core::smart_chips::resolve_clip_smart_chips(
            clipvaz_core::smart_chips::SmartClipKind::Text,
            &new_text,
            false,
            self.target_is_terminal,
            &[],
            None,
        );
        if !self.preview_edit_hwnd.is_null() {
            let (clamped, _was_clamped) = clipvaz_core::fts_sanitize::clamp_for_layout(
                &new_text,
                clipvaz_core::fts_sanitize::DEFAULT_LAYOUT_MAX_BYTES,
                clipvaz_core::fts_sanitize::DEFAULT_LAYOUT_MAX_LINE_BYTES,
            );
            let crlf = clamped.replace("\r\n", "\n").replace('\n', "\r\n");
            let wide: Vec<u16> = OsStr::new(&crlf)
                .encode_wide()
                .chain(std::iter::once(0))
                .collect();
            unsafe {
                SetWindowTextW(self.preview_edit_hwnd, wide.as_ptr());
                ShowWindow(self.preview_edit_hwnd, SW_SHOW);
            }
            self.apply_preview_syntax_colors();
        }
        if !self.preview_hwnd.is_null() {
            let mut rc = RECT::default();
            unsafe { GetClientRect(self.preview_hwnd, &mut rc) };
            let pw = rc.right - rc.left;
            let ph = rc.bottom - rc.top;
            if !self.preview_edit_hwnd.is_null() && pw > 40 && ph > 60 {
                let pad_x = self.dip(10);
                let pad_y = self.dip(8);
                let footer_h = self.dip(PREVIEW_FOOTER_DIP);
                let dock_h = crate::preview_popover::compute_smart_card_dock_h(self, None);
                let chip_top = crate::preview_popover::compute_preview_chips_bar_height(self, pw);
                unsafe {
                    MoveWindow(
                        self.preview_edit_hwnd,
                        pad_x,
                        pad_y + chip_top,
                        (pw - pad_x * 2).max(40),
                        (ph - footer_h - dock_h - pad_y * 2 - chip_top).max(24),
                        1,
                    );
                }
            }
            unsafe { InvalidateRect(self.preview_hwnd, null_mut(), 0) };
        }
    }

    /// Reverts the last in-place preview transform (`← Back`), restoring original text or image.
    pub(crate) fn undo_preview_transform(&mut self) -> Option<HWND> {
        let (cid, orig_opt, _) = self.preview_undo_backup.take()?;
        if let Some(orig) = orig_opt {
            self.preview_text = orig.clone();
            self.preview_chips = clipvaz_core::smart_chips::resolve_clip_smart_chips(
                clipvaz_core::smart_chips::SmartClipKind::Text,
                &orig,
                false,
                self.target_is_terminal,
                &[],
                None,
            );
            if !self.preview_edit_hwnd.is_null() {
                let crlf = orig.replace("\r\n", "\n").replace('\n', "\r\n");
                let wide: Vec<u16> = OsStr::new(&crlf)
                    .encode_wide()
                    .chain(std::iter::once(0))
                    .collect();
                unsafe { SetWindowTextW(self.preview_edit_hwnd, wide.as_ptr()) };
                self.apply_preview_syntax_colors();
            }
            if !self.preview_hwnd.is_null() {
                unsafe { InvalidateRect(self.preview_hwnd, null_mut(), 0) };
            }
            None
        } else {
            self.preview_clip_id = None;
            self.state.hover_id = Some(cid);
            self.sync_hover_preview(None)
        }
    }

    /// Returns true if the given Smart Card key was copied within the last 1.4 seconds.
    pub(crate) fn is_card_copied(&self, key: &str) -> bool {
        self.preview_copied_key
            .as_ref()
            .is_some_and(|(k, t)| k == key && t.elapsed().as_millis() < 1400)
    }

    /// Keeps the pinned Dual-Pane preview synchronized with `selected_id`.
    pub(crate) fn sync_pinned_preview(&mut self) -> Option<HWND> {
        if !self.preview_pinned || !self.view_stack.is_main_list() || self.view_stack.has_overlay()
        {
            return None;
        }
        self.sync_hover_preview(None)
    }

    /// Drains any completed background QR probes and invalidates smart chip cache for hits.
    pub(crate) fn drain_qr_probes(&self) {
        let mut any_hit = false;
        while let Ok((cid, qr)) = self.qr_probe_rx.try_recv() {
            self.qr_probing.borrow_mut().remove(&cid);
            if qr.is_some() {
                any_hit = true;
                self.smart_chip_cache
                    .borrow_mut()
                    .retain(|(id, _), _| *id != cid);
            }
            self.qr_probe_cache.borrow_mut().insert(cid, qr);
        }
        if any_hit {
            self.invalidate();
        }
    }

    /// Returns cached QR payload if genuinely detected on `clip_id`.
    /// Lazily schedules a single non-blocking background probe for unseen image clips (zero UI freeze).
    pub(crate) fn detected_qr_for(&self, clip_id: u64, is_image: bool) -> Option<String> {
        self.drain_qr_probes();
        if !is_image {
            return None;
        }
        if let Some(cached) = self.qr_probe_cache.borrow().get(&clip_id) {
            return cached.clone();
        }
        if self.qr_probing.borrow().len() >= 2 {
            return None;
        }
        if self.qr_probing.borrow_mut().insert(clip_id) {
            let instance_key = self.instance_key.clone();
            let tx = self.qr_probe_tx.clone();
            std::thread::spawn(move || {
                let found = DaemonClient::connect(&instance_key)
                    .and_then(|mut c| c.detect_qr(clip_id))
                    .ok()
                    .filter(|s| !s.trim().is_empty());
                let _ = tx.send((clip_id, found));
            });
        }
        None
    }

    /// Returns cached Smart Chips for `item` (computed once per `(clip_id, target_is_terminal)`).
    pub(crate) fn smart_chips_for(
        &self,
        item: &ClipSummaryDto,
    ) -> clipvaz_core::smart_chips::ClipSmartChips {
        let is_img =
            !item.is_sensitive && (item.kind == WireClipKind::Image || is_image_file_clip(item));
        let qr_detected = self.detected_qr_for(item.id, is_img);
        let key = (item.id, self.target_is_terminal);
        if let Some(cached) = self.smart_chip_cache.borrow().get(&key) {
            return cached.clone();
        }
        let kind = match item.kind {
            WireClipKind::Text => clipvaz_core::smart_chips::SmartClipKind::Text,
            WireClipKind::RichText => clipvaz_core::smart_chips::SmartClipKind::RichText,
            WireClipKind::Table => clipvaz_core::smart_chips::SmartClipKind::Table,
            WireClipKind::Image => clipvaz_core::smart_chips::SmartClipKind::Image,
            WireClipKind::FileList => clipvaz_core::smart_chips::SmartClipKind::FileList,
        };
        let resolved = clipvaz_core::smart_chips::resolve_clip_smart_chips(
            kind,
            &item.preview,
            item.is_sensitive,
            self.target_is_terminal,
            &[],
            qr_detected.as_deref(),
        );
        let mut cache = self.smart_chip_cache.borrow_mut();
        if cache.len() >= 256 {
            cache.clear();
        }
        cache.insert(key, resolved.clone());
        resolved
    }

    /// Whether the collapsible 1-line category filter strip is currently visible.
    pub(crate) fn is_category_bar_visible(&self) -> bool {
        self.state.active_tab == ActiveTab::History
            && self.state.active_session.is_none()
            && self.state.category_bar_open
    }

    /// Returns the active content-category filter (search-bar `#kind` or category pill).
    pub(crate) fn current_effective_category(&self) -> Option<ClipKindFilter> {
        let parsed = parse_query(&self.state.query);
        self.state.effective_kind_filter(&parsed)
    }

    /// Keeps `category_scroll_px` within bounds after window resize and optionally reveals `reveal_filter`.
    pub(crate) fn clamp_category_scroll(&mut self, reveal_filter: Option<Option<ClipKindFilter>>) {
        if !self.is_category_bar_visible() {
            return;
        }
        let mut rc = RECT::default();
        unsafe { GetClientRect(self.hwnd, &mut rc) };
        let bar_top = self.dip(LIST_TOP_DIP) - self.dip(2);
        let cat = CategoryBarLayout::compute(
            CategoryBarParams {
                width: rc.right,
                margin: self.dip(MARGIN_DIP),
                top: bar_top,
                counts: self.state.category_counts,
                active_filter: self.current_effective_category(),
                is_id: self.state.is_id(),
                scroll_x: self.category_scroll_px,
            },
            |v| self.dip(v),
        );
        self.category_scroll_px = match reveal_filter {
            Some(target) => cat.scroll_into_view(target, self.dip(22)),
            None => cat.scroll_x,
        };
    }

    /// Applies a category filter cleanly without conflicting with search-bar `#kind` tokens.
    /// Any existing `#img`/`#url`/etc. token is stripped while preserving free-text & other operators.
    pub(crate) fn set_category_filter(&mut self, filter: Option<ClipKindFilter>) {
        self.state.category_filter = filter;
        let cleaned = strip_kind_tokens_from_query(&self.state.query);
        if cleaned != self.state.query {
            self.state.query = cleaned.clone();
            if !self.edit_hwnd.is_null() {
                let wide: Vec<u16> = OsStr::new(&cleaned)
                    .encode_wide()
                    .chain(std::iter::once(0))
                    .collect();
                unsafe { SetWindowTextW(self.edit_hwnd, wide.as_ptr()) };
            }
        }
        self.scroll_px = 0.0;
        self.scroll_target_px = 0.0;
        self.refresh_query();
        self.clamp_category_scroll(Some(filter));
        self.clamp_scroll();
        self.invalidate();
    }

    /// Effective top Y coordinate of the history list (shifts down when category bar is open).
    /// Loads live daemon settings into `settings_cache` before painting `Route::Settings`.
    pub(crate) fn start_ffmpeg_addon_install_ui(&mut self) {
        let Some(st) = self
            .client
            .as_mut()
            .and_then(|c| c.install_ffmpeg_addon().ok())
        else {
            self.state.notice = Some("Daemon unavailable — cannot download FFmpeg".to_owned());
            self.invalidate();
            return;
        };
        match st.phase {
            clipvaz_protocol::AddonInstallPhase::Completed => {
                self.ffmpeg_available = Some(true);
                self.ffmpeg_installing = false;
                self.settings_cache.ffmpeg_managed_installed = true;
                self.settings_cache.ffmpeg_disk_bytes = st.downloaded_bytes;
                self.state.notice = Some("FFmpeg ready — media conversions unlocked".to_owned());
            }
            clipvaz_protocol::AddonInstallPhase::Downloading
            | clipvaz_protocol::AddonInstallPhase::Verifying => {
                self.ffmpeg_installing = true;
                self.ffmpeg_install_verifying =
                    st.phase == clipvaz_protocol::AddonInstallPhase::Verifying;
                let total = st.total_bytes.max(1);
                self.ffmpeg_install_pct =
                    ((st.downloaded_bytes.saturating_mul(100)) / total).min(100) as u8;
                self.state.notice =
                    Some("Downloading FFmpeg (~114 MB, SHA-256 verified)…".to_owned());
                unsafe {
                    SetTimer(self.hwnd, FFMPEG_ADDON_POLL_TIMER_ID, 250, None);
                }
            }
            _ => {
                self.state.notice = Some("Failed to start FFmpeg download".to_owned());
            }
        }
        self.invalidate();
    }

    pub(crate) fn cancel_ffmpeg_addon_install_ui(&mut self) {
        let _ = self
            .client
            .as_mut()
            .and_then(|c| c.cancel_ffmpeg_addon_install().ok());
        unsafe {
            KillTimer(self.hwnd, FFMPEG_ADDON_POLL_TIMER_ID);
        }
        self.ffmpeg_installing = false;
        self.ffmpeg_install_verifying = false;
        self.ffmpeg_install_pct = 0;
        self.state.notice = Some("FFmpeg download cancelled".to_owned());
        self.invalidate();
    }

    pub(crate) fn refresh_settings_cache(&mut self) {
        let Some(client) = self.client.as_mut() else {
            return;
        };
        if let Ok(stats) = client.get_storage_stats() {
            self.settings_cache.media_bytes = stats.media_bytes;
            self.settings_cache.media_quota_mb = stats.media_quota_mb;
            self.settings_cache.media_used_label =
                clipvaz_core::file_list::format_file_size(stats.media_bytes);
        }
        if let Ok(hk) = client.get_hotkey_settings() {
            self.settings_cache.hotkey_preset = hk.preset;
            self.settings_cache.win_v_override = hk.win_v_override;
            self.settings_cache.hotkey_conflict = hk.hotkey_conflict;
        }
        if let Ok(ts) = client.get_translation_settings() {
            self.settings_cache.trans_preset = ts.preset;
            self.settings_cache.trans_lang = ts.default_target_lang.clone();
            self.settings_cache.trans_disk_bytes = ts.disk_bytes;
            self.last_translate_lang = ts.default_target_lang;
        }
        if let Ok(mc) = client.get_media_tools_settings() {
            self.settings_cache.img_max_dim = mc.default_max_dim;
            self.settings_cache.img_format = mc.default_image_format;
            self.settings_cache.pdf_mode = mc.pdf_mode;
        }
        if let Ok(os) = client.get_ocr_settings() {
            self.ocr_engine_default = os.default_engine;
            self.settings_cache.ocr_accurate_installed = os.accurate_installed;
            self.settings_cache.ocr_accurate_disk_bytes = os.accurate_disk_bytes;
        }
        if let Ok(st) = client.poll_ocr_addon_install() {
            self.settings_cache.ocr_installing = matches!(
                st.phase,
                clipvaz_protocol::AddonInstallPhase::Downloading
                    | clipvaz_protocol::AddonInstallPhase::Verifying
            );
        }
        if let Ok((avail, managed, bytes)) = client.probe_ffmpeg_tier3() {
            self.ffmpeg_available = Some(avail);
            self.settings_cache.ffmpeg_managed_installed = managed;
            self.settings_cache.ffmpeg_disk_bytes = bytes;
        }
        if let Ok(armed) = client.get_ignore_next_copy() {
            self.settings_cache.ignore_next_copy = armed;
        }
        if let Ok((_defaults, custom)) = client.get_blacklist() {
            self.settings_cache.custom_blacklist = custom;
        }
        if let Ok(rules) = client.get_privacy_rules() {
            self.settings_cache.ignore_patterns = rules.ignore_patterns;
            self.settings_cache.custom_ignored_formats = rules.custom_ignored_formats;
        }
        if let Ok(enabled) = client.get_source_title_enabled() {
            self.settings_cache.source_title_enabled = enabled;
        }
        if let Ok((td, md, mi)) = client.get_retention_policy() {
            self.settings_cache.retention_text_days = td;
            self.settings_cache.retention_media_days = md;
            self.settings_cache.retention_max_items = mi;
        }
        if let Ok(hr) = client.get_health_report() {
            self.settings_cache.db_bytes = hr.db_bytes;
            self.settings_cache.temp_bytes = hr.temp_bytes;
            self.settings_cache.daemon_ram_bytes = hr.daemon_ram_bytes;
            self.settings_cache.hotkey_conflict = hr.hotkey_conflict;
            self.settings_cache.media_bytes = hr.media_bytes;
            self.settings_cache.media_used_label =
                clipvaz_core::file_list::format_file_size(hr.media_bytes);
        }
        self.settings_cache.ui_ram_bytes = current_ui_working_set_bytes();
    }

    /// Pushes an in-window sub-view (`QrView`, `TemplateEditor`, `Settings`)
    /// onto `view_stack` while preserving 100% of `MainList` state (tab, query, scroll, selection).
    pub(crate) fn push_route(&mut self, route: crate::view_router::Route) {
        if matches!(
            route,
            crate::view_router::Route::Settings | crate::view_router::Route::Onboarding { .. }
        ) {
            self.settings_scroll_px = 0;
            self.refresh_settings_cache();
        }
        self.hide_preview();
        self.dismiss_autocomplete();
        let mut wr = RECT::default();
        unsafe { GetWindowRect(self.hwnd, &mut wr) };
        let cur_w = wr.right - wr.left;
        let cur_h = wr.bottom - wr.top;
        let (min_w_dip, min_h_dip) = match &route {
            crate::view_router::Route::QrView(q) => q.recommended_size_dip(),
            _ => (400, 420),
        };
        if let Some((nw, nh)) = crate::view_router::ViewStack::adaptive_size_for_route(
            &route,
            cur_w,
            cur_h,
            self.dip(min_w_dip),
            self.dip(min_h_dip),
            self.dip(720),
            self.dip(680),
        ) {
            unsafe {
                SetWindowPos(
                    self.hwnd,
                    null_mut(),
                    wr.left,
                    wr.top,
                    nw,
                    nh,
                    SWP_NOZORDER | SWP_NOACTIVATE,
                );
            }
        }
        self.view_stack.push(route, Some((cur_w, cur_h)));
        self.sync_subview_controls();
        self.invalidate();
    }

    /// Pops the top sub-view back to the previous route (restoring Mini Mode size & MainList state).
    pub(crate) fn pop_route(&mut self) -> bool {
        let Some((popped, restore)) = self.view_stack.pop() else {
            return false;
        };
        if matches!(popped, crate::view_router::Route::QrView(ref q) if q.is_lan_share) {
            self.stop_active_lan_share_if_needed();
            self.reconnect_and_refresh();
        }
        if let Some((rw, rh)) = restore {
            let mut wr = RECT::default();
            unsafe { GetWindowRect(self.hwnd, &mut wr) };
            unsafe {
                SetWindowPos(
                    self.hwnd,
                    null_mut(),
                    wr.left,
                    wr.top,
                    rw,
                    rh,
                    SWP_NOZORDER | SWP_NOACTIVATE,
                );
            }
        }
        self.sync_subview_controls();
        self.invalidate();
        true
    }

    /// Opens an in-window confirmation / alert overlay sheet over a dimmed backdrop.
    pub(crate) fn open_confirm_sheet(&mut self, sheet: crate::view_router::ConfirmSheetState) {
        self.hide_preview();
        self.dismiss_autocomplete();
        self.view_stack
            .open_overlay(crate::view_router::OverlaySheet::Confirm(sheet));
        self.sync_subview_controls();
        self.invalidate();
    }

    /// Opens an in-window Template Variables input sheet over a dimmed backdrop.
    pub(crate) fn open_template_vars_sheet(
        &mut self,
        sheet: crate::view_router::TemplateVarsState,
    ) {
        self.hide_preview();
        self.dismiss_autocomplete();
        self.view_stack
            .open_overlay(crate::view_router::OverlaySheet::TemplateVars(sheet));
        self.sync_subview_controls();
        self.invalidate();
    }

    /// Returns `true` if `other` belongs to an owned subview `FieldHost`, editor, or `@mention` popup.
    pub(crate) fn is_owned_subview_window(&self, other: HWND) -> bool {
        if other.is_null() {
            return false;
        }
        other == self.subview_title_hwnd
            || other == self.subview_body_hwnd
            || self
                .subview_title_host
                .as_ref()
                .is_some_and(|h| h.matches(other))
            || self
                .subview_body_host
                .as_ref()
                .is_some_and(|h| h.matches(other))
            || self
                .mention_popup
                .as_ref()
                .is_some_and(|m| m.matches(other))
    }

    /// Hides both native subview editors, their opaque `FieldHost` wrappers, and `@mention` popup.
    pub(crate) fn hide_subview_fields(&mut self) {
        self.subview_title_rc = None;
        self.subview_body_rc = None;
        if let Some(ref mut mp) = self.mention_popup {
            mp.hide();
        }
        unsafe {
            if !self.subview_title_hwnd.is_null() {
                ShowWindow(self.subview_title_hwnd, SW_HIDE);
            }
            if !self.subview_body_hwnd.is_null() {
                ShowWindow(self.subview_body_hwnd, SW_HIDE);
            }
        }
        if let Some(ref h) = self.subview_title_host {
            h.hide();
        }
        if let Some(ref h) = self.subview_body_host {
            h.hide();
        }
    }

    /// Repositions visible `FieldHost` windows on `WM_MOVE` without resetting text or caret.
    pub(crate) fn reposition_subview_hosts(&self) {
        if let (Some(rc), Some(host)) = (self.subview_title_rc, self.subview_title_host.as_ref()) {
            host.place_in_owner(self.hwnd, rc);
        }
        if let (Some(rc), Some(host)) = (self.subview_body_rc, self.subview_body_host.as_ref()) {
            host.place_in_owner(self.hwnd, rc);
        }
    }

    /// Shows and places a subview input inside its opaque `FieldHost` (zero `MARGINS(-1)` gray slab).
    fn place_subview_field(&mut self, is_body: bool, rc: RECT, text: &str) -> usize {
        let wide: Vec<u16> = OsStr::new(text)
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        let (ctrl, host_opt) = if is_body {
            self.subview_body_rc = Some(rc);
            (self.subview_body_hwnd, self.subview_body_host.as_ref())
        } else {
            self.subview_title_rc = Some(rc);
            (self.subview_title_hwnd, self.subview_title_host.as_ref())
        };
        if !ctrl.is_null() {
            unsafe {
                SetWindowTextW(ctrl, wide.as_ptr());
                if let Some(host) = host_opt {
                    host.place_in_owner(self.hwnd, rc);
                } else {
                    MoveWindow(
                        ctrl,
                        rc.left,
                        rc.top,
                        rc.right - rc.left,
                        rc.bottom - rc.top,
                        1,
                    );
                }
                ShowWindow(ctrl, SW_SHOW);
            }
        }
        wide.len().saturating_sub(1)
    }

    /// Syncs the floating `@mention` autocomplete dropdown directly over `subview_body_host`.
    pub(crate) fn sync_template_mention_popup(&mut self) {
        if !matches!(
            self.view_stack.current(),
            crate::view_router::Route::TemplateEditor(_)
        ) || self.subview_body_hwnd.is_null()
        {
            if let Some(ref mut mp) = self.mention_popup {
                mp.hide();
            }
            return;
        }
        let Some(anchor_rc) = self.subview_body_rc else {
            if let Some(ref mut mp) = self.mention_popup {
                mp.hide();
            }
            return;
        };
        let live_body = read_window_text(self.subview_body_hwnd).replace("\r\n", "\n");
        let (_, caret) = crate::rich_edit::get_selection(self.subview_body_hwnd);
        let mention =
            clipvaz_core::template::resolve_template_mentions(&live_body, caret.max(0) as usize);
        if let Some(m) = mention {
            let dark = self.dark;
            let eff = self.effective_dpi();
            let pal = self.palette;
            if let Some(ref mut mp) = self.mention_popup {
                mp.show(anchor_rc, dark, eff, pal, &m);
            }
        } else if let Some(ref mut mp) = self.mention_popup {
            mp.hide();
        }
    }

    /// Inserts the selected `@mention` token as an inline chip inside `subview_body_hwnd`.
    pub(crate) fn apply_mention_token(&mut self, start_u16: i32, end_u16: i32, token: &str) {
        if self.subview_body_hwnd.is_null() {
            return;
        }
        crate::rich_edit::replace_range(self.subview_body_hwnd, start_u16, end_u16, token);
        let updated = read_window_text(self.subview_body_hwnd).replace("\r\n", "\n");
        let dark = self.dark;
        let fg = self.palette.fg;
        let accent = self.palette.accent;
        crate::rich_edit::apply_template_chip_colors(
            self.subview_body_hwnd,
            &updated,
            dark,
            Palette::field_bg(dark),
            fg,
            accent,
        );
        if let Some(ref mut mp) = self.mention_popup {
            mp.hide();
        }
        if let crate::view_router::Route::TemplateEditor(tf) = self.view_stack.current_mut() {
            tf.body = updated;
            tf.error = None;
        }
        unsafe { SetFocus(self.subview_body_hwnd) };
        self.invalidate();
    }

    /// Positions, populates, and focuses native child `EDIT` controls for active in-window forms.
    pub(crate) fn sync_subview_controls(&mut self) {
        let mut rc = RECT::default();
        unsafe { GetClientRect(self.hwnd, &mut rc) };
        let w = rc.right - rc.left;
        let h = rc.bottom - rc.top;
        let m = self.dip(12);
        let hdr_h = self.dip(38);
        let foot_h = self.dip(36);
        let body_top = hdr_h + self.dip(10);
        let body_bot = (h - foot_h - self.dip(8)).max(body_top + self.dip(40));

        // Hide form inputs + opaque hosts by default
        self.hide_subview_fields();

        if !self.subview_title_hwnd.is_null() {
            unsafe {
                SendMessageW(
                    self.subview_title_hwnd,
                    0x00CC, // EM_SETPASSWORDCHAR
                    0,
                    0,
                );
            }
        }
        if let Some(sheet) = self.view_stack.overlay().cloned() {
            let layout = crate::view_router::overlay_layout(&sheet, w, h, |v| self.dip(v));
            match &sheet {
                crate::view_router::OverlaySheet::Confirm(_) => {}
                crate::view_router::OverlaySheet::TemplateVars(tv) => {
                    if let Some(trc) = layout.title_rc
                        && !self.subview_title_hwnd.is_null()
                    {
                        let cur_val = tv
                            .values
                            .get(tv.active_idx)
                            .map(String::as_str)
                            .unwrap_or("");
                        self.place_subview_field(false, trc, cur_val);
                        unsafe { SetFocus(self.subview_title_hwnd) };
                    }
                }
                crate::view_router::OverlaySheet::BackupPassphrase(_bp) => {
                    if let Some(trc) = layout.title_rc
                        && !self.subview_title_hwnd.is_null()
                    {
                        unsafe {
                            SendMessageW(
                                self.subview_title_hwnd,
                                0x00CC, // EM_SETPASSWORDCHAR
                                usize::from(b'*'),
                                0,
                            );
                        }
                        self.place_subview_field(false, trc, "");
                        unsafe { SetFocus(self.subview_title_hwnd) };
                    }
                }
                crate::view_router::OverlaySheet::ConvertPrompt(cp) => {
                    if let Some(trc) = layout.title_rc
                        && !self.subview_title_hwnd.is_null()
                    {
                        self.place_subview_field(false, trc, &cp.arg1);
                        unsafe { SetFocus(self.subview_title_hwnd) };
                    }
                    if let Some(brc) = layout.body_rc
                        && !self.subview_body_hwnd.is_null()
                    {
                        self.place_subview_field(true, brc, &cp.arg2);
                    }
                }
                crate::view_router::OverlaySheet::WorkspaceName(ws) => {
                    if let Some(trc) = layout.title_rc
                        && !self.subview_title_hwnd.is_null()
                    {
                        self.place_subview_field(false, trc, &ws.name);
                        unsafe { SetFocus(self.subview_title_hwnd) };
                    }
                }
                crate::view_router::OverlaySheet::RenameSession(rs) => {
                    if let Some(trc) = layout.title_rc
                        && !self.subview_title_hwnd.is_null()
                    {
                        let end_pos = self.place_subview_field(false, trc, &rs.name);
                        unsafe {
                            SetFocus(self.subview_title_hwnd);
                            SendMessageW(self.subview_title_hwnd, EM_SETSEL, 0, end_pos as LPARAM);
                        }
                    }
                }
                crate::view_router::OverlaySheet::ClipNote(cn) => {
                    if let Some(trc) = layout.title_rc
                        && !self.subview_title_hwnd.is_null()
                    {
                        self.place_subview_field(false, trc, &cn.note);
                        unsafe { SetFocus(self.subview_title_hwnd) };
                    }
                }
            }
            return;
        }

        let current_route = self.view_stack.current().clone();
        match current_route {
            crate::view_router::Route::TemplateEditor(tf) => {
                let body_crlf = tf.body.replace("\r\n", "\n").replace('\n', "\r\n");
                let trc = RECT {
                    left: m + self.dip(8),
                    top: body_top + self.dip(22),
                    right: m + self.dip(8) + (w - m * 2 - self.dip(16)).max(40),
                    bottom: body_top + self.dip(42),
                };
                if !self.subview_title_hwnd.is_null() {
                    self.place_subview_field(false, trc, &tf.title);
                }
                if !self.subview_body_hwnd.is_null() {
                    let fbg = Palette::field_bg(self.dark);
                    crate::rich_edit::configure(
                        self.subview_body_hwnd,
                        fbg,
                        self.palette.fg,
                        self.fonts.body,
                    );
                    let by = body_top + self.dip(79);
                    let body_box_bot = (body_bot - self.dip(24)).max(by + self.dip(56));
                    let brc = RECT {
                        left: m + self.dip(8),
                        top: by + self.dip(6),
                        right: m + self.dip(8) + (w - m * 2 - self.dip(16)).max(40),
                        bottom: by
                            + self.dip(6)
                            + (body_box_bot - by - self.dip(12)).max(self.dip(44)),
                    };
                    self.place_subview_field(true, brc, &body_crlf);
                    crate::rich_edit::apply_template_chip_colors(
                        self.subview_body_hwnd,
                        &tf.body,
                        self.dark,
                        fbg,
                        self.palette.fg,
                        self.palette.accent,
                    );
                }
                let focus_target = if tf.focus_body && !self.subview_body_hwnd.is_null() {
                    self.subview_body_hwnd
                } else {
                    self.subview_title_hwnd
                };
                if !focus_target.is_null() {
                    unsafe { SetFocus(focus_target) };
                }
            }
            crate::view_router::Route::OcrView(ocr) => {
                if !ocr.loading
                    && !(ocr.error_message.is_some() && ocr.text.is_empty())
                    && !self.subview_body_hwnd.is_null()
                {
                    let has_chips = !ocr.is_sensitive
                        && !ocr.text.is_empty()
                        && !clipvaz_core::smart_chips::resolve_clip_smart_chips(
                            clipvaz_core::smart_chips::SmartClipKind::Text,
                            &ocr.text,
                            false,
                            self.target_is_terminal,
                            &[],
                            None,
                        )
                        .grab
                        .is_empty();
                    let editor_top = body_top
                        + self.dip(24)
                        + self.dip(8)
                        + if has_chips { self.dip(26) } else { 0 };
                    let editor_bot = (body_bot - self.dip(18)).max(editor_top + self.dip(60));
                    let body_crlf = ocr.text.replace("\r\n", "\n").replace('\n', "\r\n");
                    let brc = RECT {
                        left: m + self.dip(8),
                        top: editor_top + self.dip(6),
                        right: m + self.dip(8) + (w - m * 2 - self.dip(16)).max(40),
                        bottom: editor_top
                            + self.dip(6)
                            + (editor_bot - editor_top - self.dip(12)).max(self.dip(44)),
                    };
                    self.place_subview_field(true, brc, &body_crlf);
                    unsafe { SetFocus(self.subview_body_hwnd) };
                }
            }
            crate::view_router::Route::MainList => {
                if !self.edit_hwnd.is_null() && !self.view_stack.has_overlay() {
                    unsafe { SetFocus(self.edit_hwnd) };
                }
            }
            _ => {
                unsafe { SetFocus(self.hwnd) };
            }
        }
    }

    /// Runs the 4-tier `Esc` hierarchy. Returns `true` if an overlay or sub-view consumed `Esc`.
    pub(crate) fn handle_subview_escape(&mut self) -> bool {
        let (outcome, restore) = self.view_stack.handle_escape();
        match outcome {
            crate::view_router::EscOutcome::DismissedOverlay => {
                self.sync_subview_controls();
                self.invalidate();
                true
            }
            crate::view_router::EscOutcome::PoppedRoute(popped) => {
                if matches!(popped, crate::view_router::Route::QrView(ref q) if q.is_lan_share) {
                    self.stop_active_lan_share_if_needed();
                    self.reconnect_and_refresh();
                }
                if let Some((rw, rh)) = restore {
                    let mut wr = RECT::default();
                    unsafe { GetWindowRect(self.hwnd, &mut wr) };
                    unsafe {
                        SetWindowPos(
                            self.hwnd,
                            null_mut(),
                            wr.left,
                            wr.top,
                            rw,
                            rh,
                            SWP_NOZORDER | SWP_NOACTIVATE,
                        );
                    }
                }
                self.sync_subview_controls();
                self.invalidate();
                true
            }
            crate::view_router::EscOutcome::DelegateToMainList => false,
        }
    }

    /// Starts a bounded background OpenGraph fetch for `url` if safe, public, and not cached yet.
    /// Automatically blocks OG fetches for high-risk/phishing URLs and refreshes stale 12h threat feeds.
    pub(crate) fn ensure_link_preview_fetch(&mut self, url: &str) {
        let key = url.trim();
        // Refresh offline OpenPhish/URLhaus cache in background if stale (>=12h), without sending user URL.
        let now_secs = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        if self.threat_feeds.is_stale(now_secs)
            && self.threat_feed_rx.is_none()
            && let Some(dir) = clipvaz_ui_data_dir()
        {
            let (tx, rx) = mpsc::channel();
            self.threat_feed_rx = Some(rx);
            let instance_key = self.instance_key.clone();
            let _ = std::thread::Builder::new()
                .name("clipvaz-threat-feed".to_owned())
                .spawn(move || {
                    if let Some(fresh) =
                        crate::link_preview::sync_threat_feeds_blocking(&instance_key, &dir)
                    {
                        let _ = tx.send(fresh);
                    }
                });
            unsafe { SetTimer(self.hwnd, THREAT_FEED_POLL_TIMER_ID, 150, None) };
        }
        let safety = clipvaz_core::link_safety::assess_link_safety(key, Some(&self.threat_feeds));
        if safety.block_og_fetch || !clipvaz_core::link_preview::is_safe_public_preview_url(key) {
            return;
        }
        if self.link_preview_cache.contains_key(key) || self.link_fetches_in_flight >= 4 {
            return;
        }
        if self.link_preview_cache.len() >= 64 {
            self.link_preview_cache
                .retain(|_, v| matches!(v, LinkPreviewState::Loading));
        }
        self.link_preview_cache
            .insert(key.to_owned(), LinkPreviewState::Loading);
        let url_owned = key.to_owned();
        let instance_key = self.instance_key.clone();
        let tx = self.link_preview_tx.clone();
        match std::thread::Builder::new()
            .name("clipvaz-og-fetch".to_owned())
            .spawn(move || {
                let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    crate::link_preview::fetch_link_preview_sync(&instance_key, &url_owned)
                }))
                .unwrap_or(None);
                let _ = tx.send((url_owned, res));
            }) {
            Ok(_) => {
                self.link_fetches_in_flight = self.link_fetches_in_flight.saturating_add(1);
                unsafe { SetTimer(self.hwnd, LINK_PREVIEW_POLL_TIMER_ID, 60, None) };
            }
            Err(_) => {
                self.link_preview_cache
                    .insert(key.to_owned(), LinkPreviewState::Failed);
            }
        }
    }

    pub(crate) fn drain_pending_link_fetches(&mut self) {
        let urls: Vec<String> = self.pending_link_urls.borrow_mut().drain(..).collect();
        for url in urls {
            if self.link_fetches_in_flight >= 4 {
                break;
            }
            self.ensure_link_preview_fetch(&url);
        }
    }

    pub(crate) fn is_queue_res_bar_visible(&self) -> bool {
        self.state.queue.pending().is_some()
            && matches!(
                self.state.active_tab,
                ActiveTab::History | ActiveTab::Pinned
            )
    }

    pub(crate) fn effective_list_top_px(&self) -> i32 {
        self.dip(LIST_TOP_DIP)
            + if self.is_category_bar_visible() {
                self.dip(CATEGORY_BAR_HEIGHT_DIP)
            } else {
                0
            }
            + if self.is_queue_res_bar_visible() {
                self.dip(crate::popup_paint::QUEUE_RES_BAR_HEIGHT_DIP)
            } else {
                0
            }
    }

    /// Executes one of the 4 explicit P2-06 queue-resolution strip buttons:
    /// 0 = Mark Pasted (Y), 1 = Skip (K), 2 = Copy Only, 3 = Clear.
    pub(crate) fn handle_queue_resolution_action(&mut self, idx: usize) {
        let Some(pending) = self.state.queue.pending().copied() else {
            return;
        };
        match idx {
            0 => {
                if self.state.queue.resolve_pending_pasted(
                    pending.queue_version,
                    pending.clip_id,
                    pending.operation_id,
                ) {
                    self.state.notice = if self.state.queue.is_empty() {
                        Some("Queue complete".to_owned())
                    } else {
                        Some(format!("Marked pasted · {} left", self.state.queue.len()))
                    };
                }
            }
            1 => {
                if self.state.queue.resolve_pending_skip(
                    pending.queue_version,
                    pending.clip_id,
                    pending.operation_id,
                ) {
                    self.state.notice = if self.state.queue.is_empty() {
                        Some("Skipped · queue empty".to_owned())
                    } else {
                        Some(format!("Skipped · {} left", self.state.queue.len()))
                    };
                }
            }
            2 => {
                let text = self
                    .client
                    .as_mut()
                    .and_then(|c| c.get_clip_body(pending.clip_id).ok())
                    .filter(|s| !s.is_empty())
                    .or_else(|| {
                        self.state
                            .items
                            .iter()
                            .find(|it| it.id == pending.clip_id)
                            .map(|it| it.preview.clone())
                    });
                if let Some(body) = text {
                    let ok = crate::win_clipboard::write_unicode(null_mut(), &body);
                    self.state.notice = Some(if ok {
                        "Copied field — press Ctrl+V".to_owned()
                    } else {
                        "Clipboard busy — try again".to_owned()
                    });
                } else {
                    self.state.notice = Some("Field text unavailable".to_owned());
                }
            }
            3 => {
                self.state.queue.clear();
                self.state.notice = Some("Queue cleared".to_owned());
            }
            _ => return,
        }
        self.invalidate();
    }

    /// Records a clip paste into `target_exe` for Target-Aware Recommended Chips frecency.
    pub(crate) fn record_paste_frecency(&mut self, clip_id: u64) {
        let Some(ref exe) = self.target_exe else {
            return;
        };
        let now_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as i64;
        clipvaz_core::smart_chips::record_target_frecency(
            &mut self.target_frecency,
            exe,
            clip_id,
            now_ms,
        );
        save_target_frecency(&self.target_frecency);
    }

    /// Spawns a non-blocking background operation with anti-double-trigger, spinner feedback,
    /// `Esc` cancellation, 30s timeout, and monotonic request-ID staleness protection.
    pub(crate) fn start_bg_op<F>(&mut self, label: &'static str, work: F) -> bool
    where
        F: FnOnce(Arc<AtomicBool>) -> BgOpOutcome + Send + 'static,
    {
        let Some(op_id) = self.bg_op_tracker.begin() else {
            self.state.notice = Some("Operation in progress — press Esc to cancel".to_owned());
            self.invalidate();
            return false;
        };
        let cancel = Arc::new(AtomicBool::new(false));
        let cancel_worker = Arc::clone(&cancel);
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let outcome = work(cancel_worker);
            let _ = tx.send((op_id, outcome));
        });
        self.bg_op = Some(BgOpHandle {
            label,
            started_at: Instant::now(),
            cancel,
            rx,
        });
        self.bg_spinner_tick = 0;
        self.state.notice = Some(format!("⠋ {label}... · Esc to cancel"));
        unsafe {
            SetTimer(self.hwnd, BG_OP_POLL_TIMER_ID, BG_OP_POLL_MS, None);
        }
        self.invalidate();
        true
    }

    pub(crate) fn apply_connected_snapshot(&mut self) -> bool {
        let Some(client) = self.client.as_mut() else {
            self.bg_op = None;
            self.active_translate_job = None;
            self.settings_cache.ocr_installing = false;
            self.state.mark_disconnected();
            return false;
        };
        match client.get_snapshot() {
            Ok(snap) => {
                self.auto_reconnect_ticks = 0;
                unsafe { KillTimer(self.hwnd, AUTO_RECONNECT_TIMER_ID) };
                if self.state.notice.as_deref() == Some("Starting Clipvaz...") {
                    self.state.notice = None;
                }
                self.state.capture = snap.capture;
                self.state.revision = snap.revision;
                self.state.paused_until_ms = snap.paused_until_ms;
                self.state.autostart_enabled = snap.autostart_enabled;
                self.state.locale = snap.locale;
                if let Ok(os) = client.get_ocr_settings() {
                    self.ocr_engine_default = os.default_engine;
                }
                if let Ok((ws_list, active_ws, pres)) = client.list_workspaces() {
                    self.workspaces = ws_list;
                    self.active_workspace_id = active_ws;
                    self.presentation = pres;
                }
                if self.state.queue.pending().is_some() {
                    self.state.queue.mark_pending_interrupted();
                }
                self.refresh_query();
                true
            }
            Err(_) => {
                self.client = None;
                if self.state.queue.pending().is_some() {
                    self.state.queue.mark_pending_interrupted();
                }
                self.state.mark_disconnected();
                false
            }
        }
    }

    pub(crate) fn reconnect_and_refresh(&mut self) {
        if self.client.is_none() {
            let (connected, spawned) =
                crate::ipc_client::connect_with_auto_start(&self.instance_key, !self.smoke_exit);
            self.client = connected;
            if self.client.is_none() && spawned && !self.smoke_exit {
                self.auto_reconnect_ticks = 1;
                self.state.mark_disconnected();
                self.state.notice = Some("Starting Clipvaz...".to_owned());
                unsafe {
                    SetTimer(
                        self.hwnd,
                        AUTO_RECONNECT_TIMER_ID,
                        crate::ipc_client::AUTO_RECONNECT_INTERVAL_MS,
                        None,
                    );
                }
                return;
            }
        }
        let _ = self.apply_connected_snapshot();
    }

    /// Safely switches active workspace: resets selection/preview to prevent stale cross-context display.
    pub(crate) fn switch_workspace_safe(&mut self, target_id: &str) {
        let Some(client) = self.client.as_mut() else {
            return;
        };
        match client.switch_workspace(target_id.to_owned()) {
            Ok((active_ws, pres)) => {
                self.active_workspace_id = active_ws;
                self.presentation = pres;
                self.state.selected_id = None;
                self.state.multi_selected.clear();
                self.preview_clip_id = None;
                self.hide_preview();
                self.refresh_query();
                let name = self
                    .workspaces
                    .iter()
                    .find(|w| w.id == self.active_workspace_id)
                    .map(|w| w.name.as_str())
                    .unwrap_or("Personal");
                self.state.notice = Some(format!("Workspace: {name}"));
                self.invalidate();
            }
            Err(_) => {
                self.state.notice = Some("Could not switch workspace".to_owned());
                self.invalidate();
            }
        }
    }

    pub(crate) fn cycle_workspace(&mut self) {
        if self.workspaces.len() < 2 {
            return;
        }
        let cur_idx = self
            .workspaces
            .iter()
            .position(|w| w.id == self.active_workspace_id)
            .unwrap_or(0);
        let next_id = self.workspaces[(cur_idx + 1) % self.workspaces.len()]
            .id
            .clone();
        self.switch_workspace_safe(&next_id);
    }

    pub(crate) fn toggle_presentation_mode(&mut self, allow_pins_override: Option<bool>) {
        let (next_active, next_allow_pins) = match allow_pins_override {
            Some(ap) => (self.presentation.active, ap),
            None => (
                !self.presentation.active,
                self.presentation.allow_pins_templates,
            ),
        };
        let Some(client) = self.client.as_mut() else {
            return;
        };
        match client.set_presentation_mode(next_active, next_allow_pins) {
            Ok((active_ws, pres)) => {
                self.active_workspace_id = active_ws;
                self.presentation = pres;
                self.state.selected_id = None;
                self.state.multi_selected.clear();
                self.preview_clip_id = None;
                self.hide_preview();
                self.refresh_query();
                self.state.notice = Some(if pres.active {
                    "Clean Mode ON — history hidden".to_owned()
                } else {
                    "Clean Mode OFF — history restored".to_owned()
                });
                self.invalidate();
            }
            Err(_) => {
                self.state.notice = Some("Could not toggle Clean Mode".to_owned());
                self.invalidate();
            }
        }
    }

    /// Triggers a single-flight, anti-spam background sync of ECB FX rates from Frankfurter API
    /// ONLY when cache TTL (12h) and failure backoff have elapsed. Never sends clipboard content.
    fn maybe_sync_fx_rates_background(&mut self) {
        if let Some(ref rx) = self.fx_fetch_rx {
            match rx.try_recv() {
                Ok(result) => {
                    self.fx_fetch_rx = None;
                    let now_secs = SystemTime::now()
                        .duration_since(UNIX_EPOCH)
                        .unwrap_or_default()
                        .as_secs();
                    if let Some((date, rates)) = result {
                        self.fx_cache.apply_synced(date, rates, now_secs);
                    } else {
                        self.fx_cache.record_failure(now_secs);
                    }
                    save_fx_cache(&self.fx_cache);
                }
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.fx_fetch_rx = None;
                }
                Err(mpsc::TryRecvError::Empty) => return,
            }
        }
        let now_secs = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        if !self.fx_cache.should_fetch(now_secs) {
            return;
        }
        let (tx, rx) = mpsc::channel();
        self.fx_fetch_rx = Some(rx);
        let mut cache_snapshot = self.fx_cache.clone();
        let instance_key = self.instance_key.clone();
        std::thread::spawn(move || {
            let parsed = crate::ipc_client::DaemonClient::connect(&instance_key)
                .ok()
                .and_then(|mut c| {
                    c.egress_get("https://api.frankfurter.dev/v1/latest?base=USD", 64 * 1024)
                        .ok()
                })
                .filter(|(status, _)| (200..300).contains(status))
                .and_then(|(_, body)| String::from_utf8(body).ok())
                .and_then(|json| clipvaz_core::finance_tools::parse_frankfurter_json(&json));
            // Persist cache directly from the worker so closing the popup early never loses
            // the 12-hour TTL / failure backoff anti-spam record.
            let done_secs = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_secs();
            if let Some((ref date, ref rates)) = parsed {
                cache_snapshot.apply_synced(date.clone(), rates.clone(), done_secs);
            } else {
                cache_snapshot.record_failure(done_secs);
            }
            save_fx_cache(&cache_snapshot);
            let _ = tx.send(parsed);
        });
        unsafe {
            SetTimer(self.hwnd, FX_SYNC_TIMER_ID, FX_SYNC_POLL_MS, None);
        }
    }

    pub(crate) fn refresh_query(&mut self) {
        let q_trim = self.state.query.trim();
        if !q_trim.is_empty() {
            let now_ms = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_millis() as u64;
            let seed = random_bytes_32();
            let selected_clip_num = self
                .state
                .selected_id
                .and_then(|sid| self.state.items.iter().find(|it| it.id == sid))
                .filter(|it| !it.is_sensitive)
                .and_then(|it| {
                    clipvaz_core::finance_tools::parse_single_money_or_number(&it.preview)
                });
            let eval_ctx = clipvaz_core::query_eval::QueryEvalContext {
                region: self.finance_region,
                fx_cache: &self.fx_cache,
                random_bytes: &seed,
                epoch_ms: now_ms,
                tz_offset_secs: 0,
                selected_clip_value: selected_clip_num,
            };
            if let Some(outcome) = clipvaz_core::query_eval::eval_query(q_trim, &eval_ctx) {
                self.command_result = Some(outcome.command);
                self.hide_preview();
                if outcome.needs_fx_sync {
                    self.maybe_sync_fx_rates_background();
                }
                return;
            }
        }
        self.command_result = None;
        if self.state.active_tab == ActiveTab::Templates {
            self.refresh_templates();
            return;
        }
        let Some(client) = self.client.as_mut() else {
            self.state.mark_disconnected();
            return;
        };
        let parsed = parse_query(&self.state.query);
        self.state.query_error = parsed.regex_error.clone();
        if parsed.regex_error.is_some() {
            return;
        }
        let generation = self.state.next_search_generation();
        let since_ms = parsed.since_days.map(|days| {
            let now_ms = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_millis() as i64;
            now_ms.saturating_sub(i64::from(days) * 86_400 * 1_000)
        });
        let pinned_only = parsed.pinned_only || self.state.active_tab == ActiveTab::Pinned;
        let is_plain_history = self.state.active_tab == ActiveTab::History
            && self.state.active_session.is_none()
            && parsed.text.is_empty()
            && !pinned_only
            && parsed.source_app.is_none()
            && since_ms.is_none();
        let result = if is_plain_history && self.state.sort_most_used {
            let rev = self.state.revision;
            client
                .list_clips_most_used(MAX_FETCH_ROWS)
                .map(|items| (rev, items, false))
        } else if is_plain_history {
            client
                .list_clips_after(MAX_FETCH_ROWS, None)
                .map(|(rev, items, has_more, _)| (rev, items, has_more))
        } else {
            client
                .search_clips(
                    &parsed.text,
                    pinned_only,
                    parsed.source_app.as_deref(),
                    since_ms,
                    MAX_FETCH_ROWS,
                )
                .map(|(rev, items)| (rev, items, false))
        };
        match result {
            Ok((rev, items, has_more)) => {
                // Compute live per-category counts BEFORE applying the active category filter
                // so switching pills never zeroes out sibling categories.
                let mut pre_cat_parsed = parsed.clone();
                pre_cat_parsed.kind_filter = None;
                let pre_cat = filter_items(items, &pre_cat_parsed);
                self.state.category_counts = CategoryCounts::from_items(&pre_cat);
                let effective_kind = self.state.effective_kind_filter(&parsed);
                let filtered = if let Some(kf) = effective_kind {
                    pre_cat
                        .into_iter()
                        .filter(|it| kf.matches_item(it))
                        .collect()
                } else {
                    pre_cat
                };
                self.state
                    .apply_page_for_generation(generation, rev, filtered);
                self.state.has_more_items =
                    has_more && is_plain_history && effective_kind.is_none();
                self.prefetch_visible_image_thumbnails();
            }
            Err(ClientError::Wire(code)) => {
                self.state.has_more_items = false;
                self.state.status = PopupStatus::Error(format!("{code:?}"));
            }
            Err(_) => {
                self.client = None;
                self.clear_row_thumbs();
                self.preview_thumb = None;
                self.state.has_more_items = false;
                self.state.mark_disconnected();
            }
        }
    }

    fn clear_row_thumbs(&mut self) {
        self.row_thumbs.clear();
        self.row_thumbs_order.clear();
        self.row_thumbs_bytes = 0;
    }

    fn insert_row_thumb_lru(&mut self, id: u64, thumb: ClipThumbnail) {
        let entry_bytes = thumb.bgra_premul.len();
        if entry_bytes == 0 || entry_bytes > MAX_ROW_THUMB_BYTES {
            return;
        }
        if let Some(old) = self.row_thumbs.remove(&id) {
            self.row_thumbs_bytes = self.row_thumbs_bytes.saturating_sub(old.bgra_premul.len());
            self.row_thumbs_order.retain(|&x| x != id);
        }
        while self.row_thumbs_bytes.saturating_add(entry_bytes) > MAX_ROW_THUMB_BYTES {
            let Some(evict_id) = self.row_thumbs_order.first().copied() else {
                break;
            };
            self.row_thumbs_order.remove(0);
            if let Some(evicted) = self.row_thumbs.remove(&evict_id) {
                self.row_thumbs_bytes = self
                    .row_thumbs_bytes
                    .saturating_sub(evicted.bgra_premul.len());
            }
        }
        self.row_thumbs_bytes = self.row_thumbs_bytes.saturating_add(entry_bytes);
        self.row_thumbs_order.push(id);
        self.row_thumbs.insert(id, thumb);
    }

    fn load_more_history(&mut self) {
        if !self.state.has_more_items
            || self.state.active_tab != ActiveTab::History
            || self.state.active_session.is_some()
            || !self.state.query.trim().is_empty()
            || self.state.items.len() >= MAX_LOADED_HISTORY_ITEMS
        {
            return;
        }
        let cursor = self
            .state
            .items
            .last()
            .map(|it| clipvaz_protocol::ClipCursor {
                pinned: it.pinned,
                latest_ms: it.latest_ms,
                id: it.id,
            });
        let Some(client) = self.client.as_mut() else {
            return;
        };
        match client.list_clips_after(MAX_FETCH_ROWS, cursor) {
            Ok((rev, more, has_more, _)) => {
                self.state.revision = rev;
                let existing: std::collections::HashSet<u64> =
                    self.state.items.iter().map(|it| it.id).collect();
                let mut added = 0usize;
                for item in more {
                    if self.state.items.len() >= MAX_LOADED_HISTORY_ITEMS {
                        break;
                    }
                    if !existing.contains(&item.id) {
                        self.state.items.push(item);
                        added += 1;
                    }
                }
                self.state.has_more_items =
                    has_more && added > 0 && self.state.items.len() < MAX_LOADED_HISTORY_ITEMS;
                if added > 0 {
                    self.prefetch_visible_image_thumbnails();
                }
            }
            Err(_) => {
                self.state.has_more_items = false;
            }
        }
    }

    fn prefetch_visible_image_thumbnails(&mut self) {
        let ids: Vec<u64> = self
            .state
            .items
            .iter()
            .filter(|it| {
                (it.kind == WireClipKind::Image || is_image_file_clip(it))
                    && !it.is_sensitive
                    && !self.row_thumbs.contains_key(&it.id)
            })
            .take(6)
            .map(|it| it.id)
            .collect();
        if ids.is_empty() {
            return;
        }
        let mut fetched = Vec::with_capacity(ids.len());
        if let Some(client) = self.client.as_mut() {
            for id in ids {
                if let Ok(thumb) = client.get_clip_thumbnail(id, LIST_THUMB_W, LIST_THUMB_H) {
                    fetched.push((id, thumb));
                }
            }
        }
        for (id, thumb) in fetched {
            self.insert_row_thumb_lru(id, thumb);
        }
    }

    pub(crate) fn toggle_pin_selected(&mut self) {
        let Some(item) = self.state.selected_item().cloned() else {
            return;
        };
        let Some(client) = self.client.as_mut() else {
            self.state.mark_disconnected();
            return;
        };
        if client.set_pinned(item.id, !item.pinned).is_ok() {
            self.refresh_query();
        } else {
            self.client = None;
            self.state.mark_disconnected();
        }
    }

    pub(crate) fn delete_selected(&mut self) {
        let Some(item) = self.state.selected_item().cloned() else {
            return;
        };
        let Some(client) = self.client.as_mut() else {
            self.state.mark_disconnected();
            return;
        };
        if client.delete_clip(item.id).is_ok() {
            self.refresh_query();
        } else {
            self.client = None;
            self.state.mark_disconnected();
        }
    }

    pub(crate) fn toggle_capture(&mut self) {
        let desired = self.state.capture == CaptureMode::Disabled;
        let Some(client) = self.client.as_mut() else {
            self.state.mark_disconnected();
            return;
        };
        if client.set_capture(desired).is_ok() {
            self.reconnect_and_refresh();
        } else {
            self.client = None;
            self.state.mark_disconnected();
        }
    }

    fn visible_row_capacity(&self) -> usize {
        let mut rc = RECT::default();
        unsafe { GetClientRect(self.hwnd, &mut rc) };
        let list_top = self.effective_list_top_px();
        let footer_top = rc.bottom - self.dip(FOOTER_HEIGHT_DIP);
        let mut y = list_top;
        let mut count = 0usize;
        for item in self.state.items.iter().skip(self.state.scroll_offset) {
            let (row_h_dip, _) = item_row_metrics(item);
            let h = self.dip(row_h_dip);
            if y + h > footer_top {
                break;
            }
            y += h + self.dip(ROW_GAP_DIP);
            count += 1;
        }
        count.max(1)
    }

    pub(crate) fn header_buttons_rects(&self) -> HeaderButtonsRects {
        let mut rc = RECT::default();
        unsafe { GetClientRect(self.hwnd, &mut rc) };
        let w = rc.right - rc.left;
        HeaderButtonsRects::compute(
            w,
            self.dip(MARGIN_DIP),
            self.dip(SEARCH_BAR_HEIGHT_DIP),
            |v| self.dip(v),
        )
    }

    pub(crate) fn toggle_mini_mode(&mut self) {
        self.state.mini_mode = !self.state.mini_mode;
        let (w_dip, h_dip) = if self.state.mini_mode {
            (MINI_WIDTH_DIP, MINI_HEIGHT_DIP)
        } else {
            (POPUP_WIDTH_DIP, POPUP_HEIGHT_DIP)
        };
        let w = self.dip(w_dip);
        let h = self.dip(h_dip);
        let mut wr = RECT::default();
        unsafe { GetWindowRect(self.hwnd, &mut wr) };
        let mut x = wr.left;
        let mut y = wr.top;
        let mut mi = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..unsafe { std::mem::zeroed() }
        };
        let mon = unsafe { MonitorFromWindow(self.hwnd, MONITOR_DEFAULTTONEAREST) };
        if unsafe { GetMonitorInfoW(mon, &mut mi) } != 0 {
            x = x.clamp(mi.rcWork.left, (mi.rcWork.right - w).max(mi.rcWork.left));
            y = y.clamp(mi.rcWork.top, (mi.rcWork.bottom - h).max(mi.rcWork.top));
        }
        unsafe {
            SetWindowPos(
                self.hwnd,
                null_mut(),
                x,
                y,
                w,
                h,
                SWP_NOZORDER | SWP_NOACTIVATE,
            );
        }
        self.state.notice = Some(if self.state.mini_mode {
            "Mini Mode pinned".to_owned()
        } else {
            "Normal popup mode".to_owned()
        });
        self.clamp_scroll();
        self.invalidate();
    }

    pub(crate) fn toggle_queue_selected(&mut self) {
        let Some(id) = self.state.selected_id else {
            return;
        };
        match self.state.queue.toggle(id) {
            Ok(Some(pos)) => {
                self.state.notice = Some(format!(
                    "Queued #{pos} ({}/{MAX_QUEUE_LEN})",
                    self.state.queue.len()
                ));
            }
            Ok(None) => {
                self.state.notice = Some("Removed from queue".to_owned());
            }
            Err(msg) => {
                self.state.notice = Some(msg.to_owned());
            }
        }
        self.invalidate();
    }

    pub(crate) fn refresh_sessions(&mut self) {
        let Some(client) = self.client.as_mut() else {
            return;
        };
        if let Ok(mut list) = client.list_sessions() {
            let before = self.top_session_ids.len();
            self.top_session_ids
                .retain(|id| list.iter().any(|s| s.id == *id));
            if self.top_session_ids.len() != before {
                self.persist_ui_prefs();
            }
            crate::ui_prefs::sort_top_first(&mut list, &self.top_session_ids, |s| s.id);
            if let Some(sel) = self.state.selected_session_id
                && !list.iter().any(|s| s.id == sel)
            {
                self.state.selected_session_id = list.first().map(|s| s.id);
            } else if self.state.selected_session_id.is_none() {
                self.state.selected_session_id = list.first().map(|s| s.id);
            }
            self.state.sessions = list;
        }
    }

    pub(crate) fn refresh_templates(&mut self) {
        let query = self.state.query.trim().to_owned();
        let q_opt = (!query.is_empty()).then_some(query);
        if let Some(client) = self.client.as_mut()
            && let Ok(mut list) = client.list_templates(q_opt.clone(), 100)
        {
            if q_opt.is_none() {
                let before = self.top_template_ids.len();
                self.top_template_ids
                    .retain(|id| list.iter().any(|t| t.id == *id));
                if self.top_template_ids.len() != before {
                    self.persist_ui_prefs();
                }
            }
            crate::ui_prefs::sort_top_first(&mut list, &self.top_template_ids, |t| t.id);
            if let Some(active_exe) = self.target_exe.as_deref()
                && !active_exe.is_empty()
                && list.len() > 1
                && let Some(client) = self.client.as_mut()
            {
                let mut matched_ids = std::collections::HashSet::new();
                for t in &list {
                    if !self.top_template_ids.contains(&t.id)
                        && let Ok(apps) = client.get_template_target_apps(t.id)
                        && apps.iter().any(|a| a.eq_ignore_ascii_case(active_exe))
                    {
                        matched_ids.insert(t.id);
                    }
                }
                if !matched_ids.is_empty() {
                    let top_set: std::collections::HashSet<u64> =
                        self.top_template_ids.iter().copied().collect();
                    list.sort_by_key(|t| {
                        if top_set.contains(&t.id) {
                            0u8
                        } else if matched_ids.contains(&t.id) {
                            1u8
                        } else {
                            2u8
                        }
                    });
                }
            }
            if let Some(sel) = self.state.selected_template_id
                && !list.iter().any(|t| t.id == sel)
            {
                self.state.selected_template_id = list.first().map(|t| t.id);
            } else if self.state.selected_template_id.is_none() {
                self.state.selected_template_id = list.first().map(|t| t.id);
            }
            self.state.templates = list;
        }
    }

    pub(crate) fn delete_selected_template(&mut self) {
        let Some(tid) = self.state.selected_template_id else {
            return;
        };
        if let Some(client) = self.client.as_mut()
            && client.delete_template(tid).is_ok()
        {
            self.state.notice = Some("Template deleted".to_owned());
            self.refresh_templates();
            self.invalidate();
        }
    }

    fn switch_tab(&mut self, tab: ActiveTab) {
        self.state.active_tab = tab;
        self.state.active_session = None;
        self.state.hover_id = None;
        self.state.hover_session_id = None;
        self.state.hover_template_id = None;
        self.scroll_px = 0.0;
        self.scroll_target_px = 0.0;
        self.hide_preview();
        match tab {
            ActiveTab::Sessions => self.refresh_sessions(),
            ActiveTab::Templates => self.refresh_templates(),
            ActiveTab::History | ActiveTab::Pinned => self.refresh_query(),
        }
        self.invalidate();
    }

    fn save_current_session(&mut self) {
        let chosen_items: Vec<&ClipSummaryDto> = if !self.state.queue.is_empty() {
            self.state
                .items
                .iter()
                .filter(|it| self.state.queue.position_of(it.id).is_some())
                .collect()
        } else {
            self.state.items.iter().take(10).collect()
        };
        let clip_ids: Vec<u64> = chosen_items.iter().map(|it| it.id).collect();
        if clip_ids.is_empty() {
            self.state.notice = Some("No clips to save".to_owned());
            self.invalidate();
            return;
        }
        let app_prefix = chosen_items
            .first()
            .and_then(|it| it.source_app.as_deref())
            .map(|exe| {
                let stem = exe.strip_suffix(".exe").unwrap_or(exe);
                let mut chars = stem.chars();
                match chars.next() {
                    Some(c) => format!("{}{}", c.to_ascii_uppercase(), chars.as_str()),
                    None => "Work".to_owned(),
                }
            })
            .unwrap_or_else(|| "Session".to_owned());
        self.refresh_sessions();
        let mut num = self.state.sessions.len() + 1;
        let name = loop {
            let candidate = format!("{app_prefix} #{num}");
            if !self.state.sessions.iter().any(|s| s.name == candidate) {
                break candidate;
            }
            num += 1;
        };
        if let Some(client) = self.client.as_mut() {
            match client.save_session(name, clip_ids) {
                Ok(saved) => {
                    // Auto-switch to Sessions tab, focus newly saved session, and play highlight flash.
                    self.state.active_tab = ActiveTab::Sessions;
                    self.state.active_session = None;
                    self.hide_preview();
                    self.refresh_sessions();
                    self.state.selected_session_id = Some(saved.id);
                    self.scroll_px = 0.0;
                    self.scroll_target_px = 0.0;
                    self.highlight_session_id = Some(saved.id);
                    self.highlight_ticks = 18;
                    unsafe { SetTimer(self.hwnd, HIGHLIGHT_ANIM_TIMER_ID, 45, None) };
                    self.state.notice = Some(format!("Saved '{}' · F2 rename", saved.name));
                }
                Err(_) => {
                    self.state.notice = Some("Failed to save session".to_owned());
                }
            }
        }
        self.invalidate();
    }

    pub(crate) fn begin_rename_session(&mut self, session_id: u64) -> Option<HWND> {
        let current_name = self
            .state
            .sessions
            .iter()
            .find(|s| s.id == session_id)?
            .name
            .clone();
        self.view_stack
            .open_overlay(crate::view_router::OverlaySheet::RenameSession(
                crate::view_router::RenameSessionSheetState {
                    session_id,
                    name: current_name,
                    error: None,
                },
            ));
        self.sync_subview_controls();
        self.invalidate();
        (!self.subview_title_hwnd.is_null()).then_some(self.subview_title_hwnd)
    }

    pub(crate) fn open_session(&mut self, session_id: u64) {
        let Some(sess) = self
            .state
            .sessions
            .iter()
            .find(|s| s.id == session_id)
            .cloned()
        else {
            return;
        };
        let loaded = self
            .client
            .as_mut()
            .and_then(|c| c.get_session_clips(session_id, MAX_FETCH_ROWS).ok());
        if let Some((rev, items)) = loaded {
            self.state.active_session = Some(sess.clone());
            self.state.apply_page(rev, items);
            // P2-09 Resume My Work: restore last viewed clip if still present in session.
            if let Some(last_id) = sess.last_viewed_clip_id
                && self.state.items.iter().any(|it| it.id == last_id)
            {
                self.state.selected_id = Some(last_id);
            }
            self.scroll_px = 0.0;
            self.scroll_target_px = 0.0;
            self.ensure_selected_visible_smooth();
            self.invalidate();
        }
    }

    fn persist_active_session_view(&mut self) {
        if let (Some(sess), Some(clip_id)) =
            (self.state.active_session.as_mut(), self.state.selected_id)
            && sess.last_viewed_clip_id != Some(clip_id)
        {
            sess.last_viewed_clip_id = Some(clip_id);
            let sid = sess.id;
            if let Some(client) = self.client.as_mut() {
                let _ = client.set_session_last_viewed(sid, clip_id);
            }
        }
    }

    pub(crate) fn delete_selected_session(&mut self) {
        let Some(sid) = self.state.selected_session_id else {
            return;
        };
        if let Some(client) = self.client.as_mut()
            && client.delete_session(sid).is_ok()
        {
            self.state.notice = Some("Session deleted".to_owned());
            self.refresh_sessions();
            self.invalidate();
        }
    }

    pub(crate) fn viewing_sessions_list(&self) -> bool {
        self.state.active_tab == ActiveTab::Sessions && self.state.active_session.is_none()
    }

    pub(crate) fn viewing_templates_list(&self) -> bool {
        self.state.active_tab == ActiveTab::Templates
    }

    fn template_at_y(&self, y: i32) -> Option<u64> {
        let list_top = self.effective_list_top_px();
        let mut rc = RECT::default();
        unsafe { GetClientRect(self.hwnd, &mut rc) };
        let footer_top = rc.bottom - self.dip(FOOTER_HEIGHT_DIP);
        if y < list_top || y >= footer_top {
            return None;
        }
        let row_h = self.dip(SESSION_ROW_HEIGHT_DIP);
        let gap = self.dip(ROW_GAP_DIP + 2);
        let mut cur_y = list_top - self.scroll_px.round() as i32;
        for tpl in &self.state.templates {
            if cur_y >= footer_top {
                break;
            }
            let row_bottom = cur_y + row_h;
            if row_bottom > list_top && y >= cur_y.max(list_top) && y < row_bottom.min(footer_top) {
                return Some(tpl.id);
            }
            cur_y += row_h + gap;
        }
        None
    }

    fn session_at_y(&self, y: i32) -> Option<u64> {
        let list_top = self.effective_list_top_px();
        let mut rc = RECT::default();
        unsafe { GetClientRect(self.hwnd, &mut rc) };
        let footer_top = rc.bottom - self.dip(FOOTER_HEIGHT_DIP);
        if y < list_top || y >= footer_top {
            return None;
        }
        let row_h = self.dip(SESSION_ROW_HEIGHT_DIP);
        let gap = self.dip(ROW_GAP_DIP + 2);
        let mut cur_y = list_top - self.scroll_px.round() as i32;
        for sess in &self.state.sessions {
            if cur_y >= footer_top {
                break;
            }
            let row_bottom = cur_y + row_h;
            if row_bottom > list_top && y >= cur_y.max(list_top) && y < row_bottom.min(footer_top) {
                return Some(sess.id);
            }
            cur_y += row_h + gap;
        }
        None
    }

    /// Computes the vertically centered clickable Pin icon rect in the left icon column (`\u{E718}`).
    pub(crate) fn row_pin_button_rect(&self, row_top: i32, row_bottom: i32) -> RECT {
        let left = self.dip(ROW_INSET_DIP) + self.dip(6);
        let sz = self.dip(20);
        let top = (row_top + row_bottom - sz) / 2;
        RECT {
            left,
            top,
            right: left + sz,
            bottom: top + sz,
        }
    }

    pub(crate) fn total_list_height_px(&self) -> i32 {
        if self.viewing_sessions_list() || self.viewing_templates_list() {
            let count = if self.viewing_templates_list() {
                self.state.templates.len() as i32
            } else {
                self.state.sessions.len() as i32
            };
            if count == 0 {
                return 0;
            }
            let row_h = self.dip(SESSION_ROW_HEIGHT_DIP);
            let gap = self.dip(ROW_GAP_DIP + 2);
            return count * row_h + (count - 1) * gap;
        }
        let gap = self.dip(ROW_GAP_DIP);
        let mut h = 0i32;
        for (i, item) in self.state.items.iter().enumerate() {
            let (row_h_dip, _) = item_row_metrics(item);
            h += self.dip(row_h_dip);
            if i + 1 < self.state.items.len() {
                h += gap;
            }
        }
        h
    }

    fn viewport_height_px(&self) -> i32 {
        let mut rc = RECT::default();
        unsafe { GetClientRect(self.hwnd, &mut rc) };
        (rc.bottom - self.effective_list_top_px() - self.dip(FOOTER_HEIGHT_DIP)).max(1)
    }

    fn max_scroll_px(&self) -> f32 {
        (self.total_list_height_px() - self.viewport_height_px()).max(0) as f32
    }

    pub(crate) fn clamp_scroll(&mut self) {
        let max = self.max_scroll_px();
        self.scroll_target_px = self.scroll_target_px.clamp(0.0, max);
        self.scroll_px = self.scroll_px.clamp(0.0, max);
    }

    fn scroll_to_px(&mut self, target: f32) {
        let max = self.max_scroll_px();
        self.scroll_target_px = target.clamp(0.0, max);
        if self.state.has_more_items
            && self.scroll_target_px >= (max - self.dip(180) as f32).max(0.0)
        {
            self.load_more_history();
            let new_max = self.max_scroll_px();
            self.scroll_target_px = target.clamp(0.0, new_max);
        }
        unsafe { SetTimer(self.hwnd, SCROLL_ANIM_TIMER_ID, 16, None) };
    }

    fn ensure_selected_visible_smooth(&mut self) {
        if self.viewing_templates_list() {
            let Some(sel_id) = self.state.selected_template_id else {
                return;
            };
            let row_h = self.dip(SESSION_ROW_HEIGHT_DIP);
            let gap = self.dip(ROW_GAP_DIP + 2);
            if let Some(idx) = self.state.templates.iter().position(|t| t.id == sel_id) {
                let y = (idx as i32) * (row_h + gap);
                let vh = self.viewport_height_px();
                let top = y as f32;
                let bot = (y + row_h) as f32;
                if top < self.scroll_target_px {
                    self.scroll_to_px(top);
                } else if bot > self.scroll_target_px + vh as f32 {
                    self.scroll_to_px(bot - vh as f32);
                }
            }
            return;
        }
        if self.viewing_sessions_list() {
            let Some(sel_id) = self.state.selected_session_id else {
                return;
            };
            let row_h = self.dip(SESSION_ROW_HEIGHT_DIP);
            let gap = self.dip(ROW_GAP_DIP + 2);
            if let Some(idx) = self.state.sessions.iter().position(|s| s.id == sel_id) {
                let y = (idx as i32) * (row_h + gap);
                let vh = self.viewport_height_px();
                let top = y as f32;
                let bot = (y + row_h) as f32;
                if top < self.scroll_target_px {
                    self.scroll_to_px(top);
                } else if bot > self.scroll_target_px + vh as f32 {
                    self.scroll_to_px(bot - vh as f32);
                }
            }
            return;
        }
        let Some(sel_id) = self.state.selected_id else {
            return;
        };
        let gap = self.dip(ROW_GAP_DIP);
        let mut y = 0i32;
        for item in &self.state.items {
            let (row_h_dip, _) = item_row_metrics(item);
            let h = self.dip(row_h_dip);
            if item.id == sel_id {
                let vh = self.viewport_height_px();
                let top = y as f32;
                let bot = (y + h) as f32;
                if top < self.scroll_target_px {
                    self.scroll_to_px(top);
                } else if bot > self.scroll_target_px + vh as f32 {
                    self.scroll_to_px(bot - vh as f32);
                }
                return;
            }
            y += h + gap;
        }
    }

    /// Maps a 0-based visible keycap slot (`Ctrl+1..9`) to the clip currently rendered
    /// at that visible slot under smooth pixel scroll (`NEG-41`).
    fn visible_clip_id_at_slot(&self, slot: usize) -> Option<u64> {
        let list_top = self.dip(LIST_TOP_DIP);
        let mut rc = RECT::default();
        unsafe { GetClientRect(self.hwnd, &mut rc) };
        let footer_top = (rc.bottom - self.dip(FOOTER_HEIGHT_DIP)).max(list_top);
        let mut cur_y = list_top - self.scroll_px.round() as i32;
        let mut vis_idx = 0usize;
        for item in &self.state.items {
            let (row_h_dip, _) = item_row_metrics(item);
            let h = self.dip(row_h_dip);
            let row_bottom = cur_y + h;
            if cur_y >= footer_top {
                break;
            }
            if row_bottom <= list_top {
                cur_y += h + self.dip(ROW_GAP_DIP);
                continue;
            }
            if vis_idx == slot {
                return Some(item.id);
            }
            vis_idx += 1;
            cur_y += h + self.dip(ROW_GAP_DIP);
        }
        None
    }

    fn row_at_y(&self, y: i32) -> Option<(u64, i32, i32)> {
        if self.command_result.is_some() || self.autocomplete.is_some() {
            return None;
        }
        let list_top = self.effective_list_top_px();
        let mut rc = RECT::default();
        unsafe { GetClientRect(self.hwnd, &mut rc) };
        let footer_top = rc.bottom - self.dip(FOOTER_HEIGHT_DIP);
        if y < list_top || y >= footer_top {
            return None;
        }
        let mut cur_y = list_top - self.scroll_px.round() as i32;
        for item in &self.state.items {
            let (row_h_dip, _) = item_row_metrics(item);
            let h = self.dip(row_h_dip);
            if cur_y >= footer_top {
                break;
            }
            let row_bottom = cur_y + h;
            if row_bottom > list_top && y >= cur_y.max(list_top) && y < row_bottom.min(footer_top) {
                return Some((item.id, cur_y.max(list_top), row_bottom.min(footer_top)));
            }
            cur_y += h + self.dip(ROW_GAP_DIP);
        }
        None
    }

    /// Updates the remembered `Raw | Rendered` mode without performing re-entrant Win32 paint calls.
    /// Caller MUST drop the `RefCell` borrow before applying `ShowWindow` / `UpdateWindow`.
    pub(crate) fn set_preview_render_mode(&mut self, rendered: bool) -> Option<(HWND, HWND, bool)> {
        self.preview_render_mode = rendered;
        self.rendered_inline_edit = false;
        self.preview_scroll_px = 0;
        self.preview_max_scroll_px.set(0);
        save_preview_render_mode_pref(rendered);
        let show_rendered = rendered
            && self
                .preview_rich
                .as_ref()
                .is_some_and(|(id, _)| self.preview_clip_id == Some(*id));
        if self.preview_hwnd.is_null() {
            return None;
        }
        Some((self.preview_hwnd, self.preview_edit_hwnd, show_rendered))
    }

    /// Formats or minifies the currently previewed code clip in-place so the user can inspect
    /// the result live before saving (`Save ↵`) or discarding.
    pub(crate) fn apply_preview_code_format(
        &mut self,
        beautify: bool,
    ) -> Option<(HWND, HWND, bool)> {
        let clip_id = self.preview_clip_id?;
        if self.preview_text.is_empty() {
            return None;
        }
        let op = if beautify {
            TransformOp::BeautifyCode
        } else {
            TransformOp::MinifyCode
        };
        let formatted =
            clipvaz_core::smart_content::apply_transform(&self.preview_text, op).ok()?;
        if formatted == self.preview_text {
            return None;
        }
        self.preview_text = formatted.clone();
        self.preview_dirty = true;
        self.preview_scroll_px = 0;
        self.preview_max_scroll_px.set(0);
        if !self.preview_edit_hwnd.is_null() {
            let win_text = formatted.replace('\n', "\r\n");
            let wide: Vec<u16> = OsStr::new(&win_text)
                .encode_wide()
                .chain(std::iter::once(0))
                .collect();
            unsafe { SetWindowTextW(self.preview_edit_hwnd, wide.as_ptr()) };
        }
        let new_doc = clipvaz_core::rich_preview::build_rich_preview(&formatted, None, false);
        self.preview_rich = new_doc.map(|d| (clip_id, d));
        let show_rendered = self.preview_render_mode && self.preview_rich.is_some();
        if self.preview_hwnd.is_null() {
            return None;
        }
        Some((self.preview_hwnd, self.preview_edit_hwnd, show_rendered))
    }

    pub(crate) fn update_autocomplete(&mut self) {
        let mut apps: Vec<String> = Vec::new();
        for item in self.state.items.iter().take(60) {
            if let Some(ref app) = item.source_app
                && !apps.iter().any(|a| a.eq_ignore_ascii_case(app))
            {
                apps.push(app.clone());
                if apps.len() >= 6 {
                    break;
                }
            }
        }
        let next = clipvaz_core::search_guide::resolve_autocomplete(
            &clipvaz_core::search_guide::AutocompleteContext {
                query: &self.state.query,
                dynamic_apps: &apps,
                last_used: &self.last_used_triggers,
                active_tab_images: self.current_effective_category() == Some(ClipKindFilter::Image),
            },
        );
        if self.autocomplete.as_ref().map(|a| a.items.len()) != next.as_ref().map(|a| a.items.len())
        {
            self.autocomplete_idx = 0;
        } else if let Some(ref ac) = next
            && self.autocomplete_idx >= ac.items.len()
        {
            self.autocomplete_idx = 0;
        }
        self.autocomplete = next;
        if self.autocomplete.is_some() && !self.scratchpad_active {
            self.hide_preview();
        }
    }

    pub(crate) fn dismiss_autocomplete(&mut self) {
        self.autocomplete = None;
        self.autocomplete_idx = 0;
        self.autocomplete_rects.borrow_mut().clear();
        self.invalidate();
    }

    /// Accepts or auto-fills autocomplete item at `idx`, updates search edit text, persists Last Used,
    /// and returns `true` when `allow_exec` is set and the accepted command should execute immediately.
    pub(crate) fn accept_autocomplete(&mut self, idx: usize, allow_exec: bool) -> bool {
        let Some(ac) = self.autocomplete.clone() else {
            return false;
        };
        let Some(item) = ac.items.get(idx) else {
            return false;
        };
        let trigger_used = item.trigger.clone();
        let Some((new_query, should_exec)) =
            clipvaz_core::search_guide::apply_suggestion(&self.state.query, &ac, idx)
        else {
            return false;
        };
        clipvaz_core::search_guide::record_last_used(&mut self.last_used_triggers, &trigger_used);
        save_last_used_triggers(&self.last_used_triggers);
        self.state.query = new_query.clone();
        if !self.edit_hwnd.is_null() {
            let wtext: Vec<u16> = OsStr::new(&new_query)
                .encode_wide()
                .chain(std::iter::once(0))
                .collect();
            let end_pos = wtext.len().saturating_sub(1);
            unsafe {
                SetWindowTextW(self.edit_hwnd, wtext.as_ptr());
                SendMessageW(self.edit_hwnd, EM_SETSEL, end_pos, end_pos as LPARAM);
                SetFocus(self.edit_hwnd);
            }
        }
        self.refresh_query();
        if should_exec {
            // Close autocomplete so either immediate execution runs (`Enter`) or the live
            // command preview card appears cleanly below the search bar (`Tab` auto-fill).
            self.autocomplete = None;
        } else {
            self.update_autocomplete();
        }
        self.invalidate();
        allow_exec && should_exec
    }

    pub(crate) fn commit_preview_save(&mut self) {
        self.save_preview_edit();
    }

    /// Opens Inline Quick Edit (`E` / `F2`) on the selected non-sensitive text clip.
    /// `Enter` performs a one-shot paste without mutating DB; `Ctrl+Enter` saves & pastes; `Esc` cancels.
    pub(crate) fn open_quick_edit_selected(&mut self) {
        if self.preview_hwnd.is_null() || self.preview_edit_hwnd.is_null() {
            return;
        }
        let Some((id, preview)) = self
            .state
            .selected_item()
            .filter(|i| {
                !i.is_sensitive
                    && matches!(
                        i.kind,
                        WireClipKind::Text | WireClipKind::RichText | WireClipKind::Table
                    )
            })
            .map(|i| (i.id, i.preview.clone()))
        else {
            return;
        };
        let body = self
            .client
            .as_mut()
            .and_then(|c| c.get_clip_body(id).ok())
            .unwrap_or(preview);
        self.scratchpad_active = false;
        self.quick_edit_active = true;
        self.preview_clip_id = Some(id);
        self.preview_rich = None;
        self.preview_thumb = None;
        self.preview_anim = None;
        self.preview_font = None;
        self.preview_media = None;
        self.preview_3d = None;
        self.preview_dirty = false;
        self.preview_sel_chars = 0;
        self.state.notice = Some(
            "Quick Edit: Enter = Paste Once · Ctrl+Enter = Save & Paste · Esc = Cancel".to_owned(),
        );

        let win_text = body.replace("\r\n", "\n").replace('\n', "\r\n");
        let wide: Vec<u16> = OsStr::new(&win_text)
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        unsafe {
            SetWindowTextW(self.preview_edit_hwnd, wide.as_ptr());
            let mut rc = RECT {
                left: 0,
                top: 0,
                right: 0,
                bottom: 0,
            };
            GetWindowRect(self.hwnd, &mut rc);
            let pw = self.dip(380);
            let ph = self.dip(280);
            let px = rc.right + self.dip(PREVIEW_GAP_DIP);
            let py = rc.top;
            SetWindowPos(
                self.preview_hwnd,
                windows_sys::Win32::UI::WindowsAndMessaging::HWND_TOPMOST,
                px,
                py,
                pw,
                ph,
                SWP_NOACTIVATE | SWP_SHOWWINDOW,
            );
            let pad = self.dip(10);
            let foot = self.dip(PREVIEW_FOOTER_DIP);
            MoveWindow(
                self.preview_edit_hwnd,
                pad,
                pad,
                (pw - pad * 2).max(20),
                (ph - pad - foot - self.dip(4)).max(20),
                1,
            );
            ShowWindow(self.preview_edit_hwnd, SW_SHOW);
            SetFocus(self.preview_edit_hwnd);
            InvalidateRect(self.preview_hwnd, null_mut(), 0);
        }
        self.invalidate();
    }

    /// Opens the right preview panel in lightweight plain-text Quick Scratchpad mode (`/note`).
    /// Retained as fallback if detached floating note spawning is unavailable.
    #[allow(dead_code)]
    pub(crate) fn open_scratchpad(&mut self, seed: &str) -> Option<(HWND, HWND)> {
        if self.preview_hwnd.is_null() || self.preview_edit_hwnd.is_null() {
            return None;
        }
        if !seed.is_empty() {
            if !self.scratchpad_text.is_empty() && !self.scratchpad_text.ends_with('\n') {
                self.scratchpad_text.push('\n');
            }
            self.scratchpad_text.push_str(seed);
        }
        self.scratchpad_active = true;
        self.state.query.clear();
        self.command_result = None;
        self.autocomplete = None;
        self.autocomplete_idx = 0;
        self.autocomplete_rects.borrow_mut().clear();
        self.preview_clip_id = None;
        self.preview_sensitive_item = false;
        self.preview_rich = None;
        self.preview_thumb = None;
        self.preview_anim = None;
        self.preview_font = None;
        self.preview_media = None;
        self.preview_3d = None;
        self.preview_dirty = false;
        self.preview_sel_chars = 0;

        let win_text = self.scratchpad_text.replace('\n', "\r\n");
        let wide: Vec<u16> = OsStr::new(&win_text)
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        unsafe {
            if !self.edit_hwnd.is_null() {
                SetWindowTextW(self.edit_hwnd, w!(""));
            }
            SetWindowTextW(self.preview_edit_hwnd, wide.as_ptr());
            let mut rc = RECT::default();
            GetWindowRect(self.hwnd, &mut rc);
            let pw = self.dip(380);
            let ph = self.dip(280);
            let gap = self.dip(PREVIEW_GAP_DIP);
            let mon = MonitorFromWindow(self.hwnd, MONITOR_DEFAULTTONEAREST);
            let mut mi = MONITORINFO {
                cbSize: std::mem::size_of::<MONITORINFO>() as u32,
                ..Default::default()
            };
            let work = if GetMonitorInfoW(mon, &mut mi) != 0 {
                mi.rcWork
            } else {
                RECT {
                    left: 0,
                    top: 0,
                    right: rc.right + gap + pw + 32,
                    bottom: rc.bottom + 32,
                }
            };
            let px = if rc.right + gap + pw <= work.right {
                rc.right + gap
            } else {
                (rc.left - gap - pw).max(work.left)
            };
            let py = rc.top.clamp(work.top, (work.bottom - ph).max(work.top));
            KillTimer(self.hwnd, PREVIEW_ANIM_TIMER_ID);
            self.preview_alpha = 255;
            self.preview_target_alpha = 255;
            set_dwm_cloak(self.preview_hwnd, true);
            SetLayeredWindowAttributes(self.preview_hwnd, 0, 255, LWA_ALPHA);
            SetWindowPos(
                self.preview_hwnd,
                windows_sys::Win32::UI::WindowsAndMessaging::HWND_TOPMOST,
                px,
                py,
                pw,
                ph,
                SWP_NOACTIVATE | SWP_SHOWWINDOW,
            );
            let pad = self.dip(10);
            let foot = self.dip(PREVIEW_FOOTER_DIP);
            MoveWindow(
                self.preview_edit_hwnd,
                pad,
                pad,
                (pw - pad * 2).max(20),
                (ph - pad - foot - self.dip(4)).max(20),
                1,
            );
            ShowWindow(self.preview_edit_hwnd, SW_SHOW);
            InvalidateRect(self.preview_hwnd, null_mut(), 0);
        }
        self.invalidate();
        Some((self.preview_hwnd, self.preview_edit_hwnd))
    }

    /// Returns true if the current preview clip supports inline Find & Replace.
    pub(crate) fn preview_find_eligible(&self) -> bool {
        let item_id = self.preview_clip_id.unwrap_or(0);
        let non_text = self.state.multi_selected.len() >= 2
            || self.preview_sensitive_item
            || self
                .preview_thumb
                .as_ref()
                .is_some_and(|(id, _)| *id == item_id)
            || self
                .preview_anim
                .as_ref()
                .is_some_and(|(id, _)| *id == item_id)
            || self
                .preview_font
                .as_ref()
                .is_some_and(|(id, _)| *id == item_id)
            || self
                .preview_media
                .as_ref()
                .is_some_and(|m| m.clip_id == item_id)
            || self
                .preview_3d
                .as_ref()
                .is_some_and(|m| m.clip_id == item_id);
        !non_text && (self.scratchpad_active || !self.preview_text.is_empty())
    }

    fn preview_live_text(&self) -> String {
        if (self.scratchpad_active || self.preview_dirty) && !self.preview_edit_hwnd.is_null() {
            read_window_text(self.preview_edit_hwnd).replace("\r\n", "\n")
        } else {
            self.preview_text.clone()
        }
    }

    fn snapshot_preview_undo(&mut self, label: &str) {
        if self.scratchpad_active {
            return;
        }
        let Some(cid) = self.preview_clip_id else {
            return;
        };
        if self
            .preview_undo_backup
            .as_ref()
            .is_none_or(|(id, _, _)| *id != cid)
        {
            let orig = (!self.preview_text.is_empty()).then(|| self.preview_text.clone());
            self.preview_undo_backup = Some((cid, orig, label.to_owned()));
        } else if let Some((_, _, ref mut lbl)) = self.preview_undo_backup {
            *lbl = label.to_owned();
        }
    }

    fn highlight_active_find_match(&self) {
        if self.preview_edit_hwnd.is_null() {
            return;
        }
        let Some(&sp) = self.inline_find.matches.get(self.inline_find.active_idx) else {
            return;
        };
        unsafe {
            SendMessageW(
                self.preview_edit_hwnd,
                EM_SETSEL,
                sp.utf16_start,
                sp.utf16_end as LPARAM,
            );
            SendMessageW(
                self.preview_edit_hwnd,
                0x00B7, /* EM_SCROLLCARET */
                0,
                0,
            );
        }
    }

    pub(crate) fn recompute_inline_find(&mut self, select_active: bool) {
        if !self.inline_find.open || !self.preview_find_eligible() {
            self.inline_find.matches.clear();
            self.inline_find.active_idx = 0;
            self.inline_find.error = None;
            return;
        }
        let src = self.preview_live_text();
        let opts = clipvaz_core::mini_tools::FindOptions {
            case_sensitive: self.inline_find.case_sensitive,
            use_regex: self.inline_find.use_regex,
        };
        match clipvaz_core::mini_tools::find_matches(&src, &self.inline_find.query, opts) {
            Ok(matches) => {
                self.inline_find.error = None;
                self.inline_find.active_idx = if matches.is_empty() {
                    0
                } else {
                    self.inline_find.active_idx.min(matches.len() - 1)
                };
                self.inline_find.matches = matches;
                if select_active {
                    self.highlight_active_find_match();
                }
            }
            Err(err) => {
                self.inline_find.matches.clear();
                self.inline_find.active_idx = 0;
                self.inline_find.error = Some(err);
            }
        }
    }

    pub(crate) fn open_inline_find(&mut self, show_replace: bool) {
        if !self.preview_find_eligible() || self.preview_hwnd.is_null() {
            return;
        }
        // Switch rendered Markdown/code into editable syntax-colored view so EM_SETSEL highlights live.
        if self.preview_render_mode && self.preview_rich.is_some() && !self.rendered_inline_edit {
            self.rendered_inline_edit = true;
            if !self.preview_edit_hwnd.is_null() {
                unsafe { ShowWindow(self.preview_edit_hwnd, SW_SHOW) };
            }
            self.apply_preview_syntax_colors();
        }
        // Pre-fill single-line selection (<= 80 chars) when opening Find fresh.
        if !self.inline_find.open && !self.preview_edit_hwnd.is_null() {
            let full = read_window_text(self.preview_edit_hwnd);
            let wide: Vec<u16> = OsStr::new(&full).encode_wide().collect();
            let (s, e) = read_edit_selection(self.preview_edit_hwnd, wide.len());
            if s < e && e - s <= 80 {
                let sel = String::from_utf16_lossy(&wide[s..e]).replace("\r\n", "\n");
                if !sel.is_empty() && !sel.contains('\n') {
                    self.inline_find.query = sel.clone();
                    if !self.preview_find_hwnd.is_null() {
                        let sw: Vec<u16> = OsStr::new(&sel)
                            .encode_wide()
                            .chain(std::iter::once(0))
                            .collect();
                        unsafe { SetWindowTextW(self.preview_find_hwnd, sw.as_ptr()) };
                    }
                }
            }
        }
        self.inline_find.open = true;
        if show_replace {
            self.inline_find.show_replace = true;
        }
        self.recompute_inline_find(true);
        let mut rc = RECT::default();
        unsafe { GetClientRect(self.preview_hwnd, &mut rc) };
        if rc.right > 0 && rc.bottom > 0 {
            self.layout_preview_children(rc.right, rc.bottom);
        }
        let focus_hwnd = if show_replace
            && !self.inline_find.query.is_empty()
            && !self.preview_replace_hwnd.is_null()
        {
            self.preview_replace_hwnd
        } else {
            self.preview_find_hwnd
        };
        if !focus_hwnd.is_null() {
            unsafe {
                SetFocus(focus_hwnd);
                SendMessageW(focus_hwnd, EM_SETSEL, 0, -1isize as LPARAM);
            }
        }
        unsafe { InvalidateRect(self.preview_hwnd, null_mut(), 0) };
    }

    pub(crate) fn close_inline_find(&mut self, restore_focus: bool) {
        if !self.inline_find.open {
            return;
        }
        self.inline_find.open = false;
        self.inline_find.matches.clear();
        self.inline_find.active_idx = 0;
        self.inline_find.error = None;
        self.inline_find_hits.borrow_mut().clear();
        if !self.preview_find_hwnd.is_null() {
            unsafe { ShowWindow(self.preview_find_hwnd, SW_HIDE) };
        }
        if !self.preview_replace_hwnd.is_null() {
            unsafe { ShowWindow(self.preview_replace_hwnd, SW_HIDE) };
        }
        if !self.preview_hwnd.is_null() {
            let mut rc = RECT::default();
            unsafe { GetClientRect(self.preview_hwnd, &mut rc) };
            if rc.right > 0 && rc.bottom > 0 {
                self.layout_preview_children(rc.right, rc.bottom);
            }
            unsafe { InvalidateRect(self.preview_hwnd, null_mut(), 0) };
        }
        if restore_focus && !self.preview_edit_hwnd.is_null() {
            unsafe { SetFocus(self.preview_edit_hwnd) };
        }
    }

    pub(crate) fn step_inline_find(&mut self, delta: isize) {
        let len = self.inline_find.matches.len();
        if len == 0 {
            return;
        }
        let next =
            ((self.inline_find.active_idx as isize + delta).rem_euclid(len as isize)) as usize;
        self.inline_find.active_idx = next;
        self.highlight_active_find_match();
        if !self.preview_hwnd.is_null() {
            unsafe { InvalidateRect(self.preview_hwnd, null_mut(), 0) };
        }
    }

    fn apply_replaced_preview_text(&mut self, updated: String, notice: String) {
        if self.scratchpad_active {
            self.scratchpad_text = updated.clone();
        } else {
            self.preview_text = updated.clone();
            self.preview_dirty = true;
            if let Some(cid) = self.preview_clip_id {
                self.preview_rich =
                    clipvaz_core::rich_preview::build_rich_preview(&updated, None, false)
                        .map(|d| (cid, d));
            }
        }
        if !self.preview_edit_hwnd.is_null() {
            let win_text = updated.replace('\n', "\r\n");
            let wide: Vec<u16> = OsStr::new(&win_text)
                .encode_wide()
                .chain(std::iter::once(0))
                .collect();
            unsafe { SetWindowTextW(self.preview_edit_hwnd, wide.as_ptr()) };
        }
        self.state.notice = Some(notice);
        self.recompute_inline_find(true);
        self.invalidate();
        if !self.preview_hwnd.is_null() {
            unsafe { InvalidateRect(self.preview_hwnd, null_mut(), 0) };
        }
    }

    pub(crate) fn apply_inline_replace_one(&mut self) {
        let Some(&sp) = self.inline_find.matches.get(self.inline_find.active_idx) else {
            return;
        };
        let src = self.preview_live_text();
        let updated = clipvaz_core::mini_tools::replace_single(&src, sp, &self.inline_find.replace);
        self.snapshot_preview_undo("Replace");
        self.apply_replaced_preview_text(updated, "Replaced 1 match".to_owned());
    }

    pub(crate) fn apply_inline_replace_all(&mut self) {
        if self.inline_find.query.is_empty() || self.inline_find.matches.is_empty() {
            return;
        }
        let src = self.preview_live_text();
        let opts = clipvaz_core::mini_tools::FindOptions {
            case_sensitive: self.inline_find.case_sensitive,
            use_regex: self.inline_find.use_regex,
        };
        match clipvaz_core::mini_tools::find_and_replace_opts(
            &src,
            &self.inline_find.query,
            &self.inline_find.replace,
            opts,
        ) {
            Ok((updated, count)) if count > 0 => {
                self.snapshot_preview_undo("Replace All");
                self.apply_replaced_preview_text(
                    updated,
                    format!(
                        "Replaced {count} match{}",
                        if count == 1 { "" } else { "es" }
                    ),
                );
            }
            Ok(_) => {
                self.state.notice = Some("No matches found".to_owned());
                self.invalidate();
            }
            Err(err) => {
                self.inline_find.error = Some(err);
                if !self.preview_hwnd.is_null() {
                    unsafe { InvalidateRect(self.preview_hwnd, null_mut(), 0) };
                }
            }
        }
    }

    pub(crate) fn invalidate(&self) {
        unsafe { InvalidateRect(self.hwnd, null_mut(), 0) };
    }

    pub(crate) fn hide_preview(&mut self) {
        if let Some(ref mut bar) = self.sel_bar {
            bar.hide();
        }
        if !self.preview_hwnd.is_null() {
            unsafe { ShowWindow(self.preview_hwnd, SW_HIDE) };
        }
        if !self.preview_find_hwnd.is_null() {
            unsafe { ShowWindow(self.preview_find_hwnd, SW_HIDE) };
        }
        if !self.preview_replace_hwnd.is_null() {
            unsafe { ShowWindow(self.preview_replace_hwnd, SW_HIDE) };
        }
        self.inline_find.open = false;
        self.inline_find.matches.clear();
        self.inline_find.active_idx = 0;
        self.inline_find.error = None;
        self.inline_find_hits.borrow_mut().clear();
        unsafe {
            KillTimer(self.hwnd, PREVIEW_ANIM_TIMER_ID);
            KillTimer(self.hwnd, GIF_ANIM_TIMER_ID);
            KillTimer(self.hwnd, MEDIA_TICK_TIMER_ID);
            KillTimer(self.hwnd, MODEL3D_ANIM_TIMER_ID);
            KillTimer(self.hwnd, PREVIEW_CARD_TICK_TIMER_ID);
        }
        self.tracking_preview_mouse = false;
        self.scratchpad_active = false;
        self.redact_mode = false;
        self.ocr_overlay = None;
        self.redact_dragging = false;
        self.redact_box_count = 0;
        self.redact_bgra = None;
        self.preview_clip_id = None;
        self.preview_sensitive_item = false;
        self.preview_sensitive_reveal = None;
        self.preview_is_file_list = false;
        self.preview_file_raw.clear();
        self.preview_cloud_load_allowed = None;
        self.preview_oversized = false;
        self.preview_undo_backup = None;
        self.preview_url_disabled_params.clear();
        self.preview_table_transposed = false;
        self.preview_table_sort = None;
        self.preview_img_palette = None;
        self.preview_regex_test = None;
        self.preview_copied_key = None;
        self.preview_card_hits.borrow_mut().clear();
        self.preview_anim = None;
        self.preview_anim_frame = 0;
        self.preview_font = None;
        self.preview_media = None;
        self.preview_3d = None;
        self.preview_rich = None;
        self.preview_scroll_px = 0;
        self.preview_max_scroll_px.set(0);
        self.preview_sel_chars = 0;
        self.preview_dirty = false;
        self.preview_alpha = 0;
        self.preview_target_alpha = 0;
        self.preview_text.clear();
    }

    fn fade_out_preview(&mut self) {
        if self.preview_hwnd.is_null() || self.preview_dirty || self.ocr_overlay.is_some() {
            return;
        }
        if unsafe { IsWindowVisible(self.preview_hwnd) } == 0 {
            self.hide_preview();
            return;
        }
        self.preview_target_alpha = 0;
        unsafe { SetTimer(self.hwnd, PREVIEW_ANIM_TIMER_ID, 16, None) };
    }

    /// Positions the side preview popover with smooth fade-in animation and returns
    /// `Some(preview_hwnd)` when a newly-shown cloaked preview needs a post-borrow `UpdateWindow` + uncloak.
    pub(crate) fn sync_hover_preview(&mut self, row_bounds: Option<(i32, i32)>) -> Option<HWND> {
        if !self.view_stack.is_main_list() || self.view_stack.has_overlay() {
            self.hide_preview();
            return None;
        }
        if self.scratchpad_active {
            return None;
        }
        if self.command_result.is_some() || self.autocomplete.is_some() {
            self.hide_preview();
            return None;
        }
        if self.preview_dirty
            || self.redact_mode
            || self.ocr_overlay.is_some()
            || self.trim_preview.is_some()
        {
            return None;
        }
        if self.preview_hwnd.is_null() || self.in_menu || self.state.privacy_blur {
            self.hide_preview();
            return None;
        }
        let target_id = self.state.hover_id.or(if self.preview_pinned {
            self.state.selected_id
        } else {
            None
        });
        let Some(hover_id) = target_id else {
            self.fade_out_preview();
            return None;
        };
        if self.preview_clip_id != Some(hover_id) {
            self.redact_mode = false;
            self.redact_dragging = false;
            self.redact_box_count = 0;
            self.redact_bgra = None;
            self.preview_sensitive_reveal = None;
            self.preview_undo_backup = None;
            self.preview_url_disabled_params.clear();
            self.preview_table_transposed = false;
            self.preview_table_sort = None;
            self.preview_regex_test = None;
            self.preview_copied_key = None;
            // Clear all per-clip preview slots so moving from text/URL/color/media to an image
            // (or vice versa) never leaks stale Quick Copy chips, notes, palettes, or thumbnails.
            self.preview_chips = clipvaz_core::smart_chips::ClipSmartChips::default();
            self.preview_note = None;
            self.preview_img_palette = None;
            self.preview_can_trim = None;
            self.trim_preview = None;
            self.preview_text.clear();
            self.preview_sel_chars = 0;
            self.preview_dirty = false;
            self.preview_rich = None;
            self.preview_thumb = None;
            self.preview_anim = None;
            self.preview_anim_frame = 0;
            self.preview_font = None;
            self.preview_media = None;
            self.preview_3d = None;
            self.preview_scroll_px = 0;
            self.preview_max_scroll_px.set(0);
            if !self.preview_edit_hwnd.is_null() {
                unsafe {
                    ShowWindow(self.preview_edit_hwnd, SW_HIDE);
                    SetWindowTextW(self.preview_edit_hwnd, w!(""));
                }
            }
        }
        let Some(item) = self.state.items.iter().find(|i| i.id == hover_id) else {
            self.fade_out_preview();
            return None;
        };
        if !crate::popup_layout::should_show_preview_panel(
            self.command_result.is_some(),
            self.autocomplete.is_some(),
            true,
        ) {
            self.fade_out_preview();
            return None;
        }
        let item_id = item.id;
        let is_sensitive = item.is_sensitive;
        self.preview_sensitive_item = is_sensitive;
        self.preview_is_file_list = item.kind == WireClipKind::FileList && !is_sensitive;
        self.preview_file_raw = if self.preview_is_file_list {
            let ext = item
                .preview
                .split(" (+")
                .next()
                .unwrap_or("")
                .rsplit('.')
                .next()
                .unwrap_or("")
                .to_ascii_lowercase();
            if self.ffmpeg_available.is_none()
                && matches!(
                    ext.as_str(),
                    "mp4"
                        | "mkv"
                        | "webm"
                        | "mov"
                        | "avi"
                        | "mp3"
                        | "wav"
                        | "flac"
                        | "m4a"
                        | "ogg"
                        | "opus"
                )
            {
                self.ffmpeg_available = self
                    .client
                    .as_mut()
                    .and_then(|c| c.probe_ffmpeg_tier3().ok())
                    .map(|(avail, managed, bytes)| {
                        self.settings_cache.ffmpeg_managed_installed = managed;
                        self.settings_cache.ffmpeg_disk_bytes = bytes;
                        avail
                    });
            }
            item.preview.clone()
        } else {
            String::new()
        };
        if is_sensitive {
            // Sensitive Safe Blurred Hero: never expose Grab Chips, media, or raw EDIT control.
            self.preview_clip_id = Some(item_id);
            self.preview_chips = clipvaz_core::smart_chips::ClipSmartChips::default();
            self.preview_anim = None;
            self.preview_font = None;
            self.preview_media = None;
            self.preview_3d = None;
            self.preview_thumb = None;
            self.preview_rich = None;
            self.preview_text = self
                .client
                .as_mut()
                .and_then(|c| c.get_clip_body(item_id).ok())
                .unwrap_or_else(|| item.preview.clone());
            self.preview_dirty = false;
            self.preview_sel_chars = 0;
            if !self.preview_edit_hwnd.is_null() {
                unsafe { ShowWindow(self.preview_edit_hwnd, SW_HIDE) };
            }
            let pw = self.dip(PREVIEW_WIDTH_DIP);
            let ph = self.dip(188);
            let mut wr = RECT::default();
            unsafe { GetWindowRect(self.hwnd, &mut wr) };
            let gap = self.dip(PREVIEW_GAP_DIP);
            let mon = unsafe { MonitorFromWindow(self.hwnd, MONITOR_DEFAULTTONEAREST) };
            let mut mi = MONITORINFO {
                cbSize: std::mem::size_of::<MONITORINFO>() as u32,
                ..Default::default()
            };
            let work = if unsafe { GetMonitorInfoW(mon, &mut mi) } != 0 {
                mi.rcWork
            } else {
                RECT {
                    left: 0,
                    top: 0,
                    right: 1920,
                    bottom: 1080,
                }
            };
            let px = if wr.right + gap + pw <= work.right {
                wr.right + gap
            } else {
                (wr.left - gap - pw).max(work.left)
            };
            let py = wr.top.clamp(work.top, (work.bottom - ph).max(work.top));
            let was_visible = unsafe { IsWindowVisible(self.preview_hwnd) } != 0;
            if !was_visible {
                set_dwm_cloak(self.preview_hwnd, true);
                self.preview_alpha = 255;
                self.preview_target_alpha = 255;
                unsafe {
                    SetLayeredWindowAttributes(self.preview_hwnd, 0, 255, LWA_ALPHA);
                    SetWindowPos(
                        self.preview_hwnd,
                        null_mut(),
                        px,
                        py,
                        pw,
                        ph,
                        SWP_NOACTIVATE | SWP_SHOWWINDOW,
                    );
                }
                return Some(self.preview_hwnd);
            }
            unsafe {
                SetWindowPos(
                    self.preview_hwnd,
                    null_mut(),
                    px,
                    py,
                    pw,
                    ph,
                    SWP_NOACTIVATE | SWP_SHOWWINDOW,
                );
                InvalidateRect(self.preview_hwnd, null_mut(), 0);
            }
            return None;
        }
        let is_file_list = item.kind == WireClipKind::FileList;
        let is_cloud_blocked = is_file_list
            && self.preview_cloud_load_allowed != Some(item_id)
            && crate::preview_cards::parse_file_card_info(&item.preview).cloud_only;
        let file_preview = if is_file_list && !is_cloud_blocked {
            self.client
                .as_mut()
                .and_then(|c| c.get_file_preview(item_id).ok())
        } else {
            None
        };
        let file_cat = if is_file_list {
            file_preview
                .as_ref()
                .and_then(|fp| fp.snippet.as_deref())
                .map(clipvaz_core::file_list::classify_file_path)
        } else {
            None
        };
        let is_font_file = file_cat == Some(clipvaz_core::file_list::FilePreviewCategory::Font);
        let is_audio_file = file_cat == Some(clipvaz_core::file_list::FilePreviewCategory::Audio);
        let is_video_file = file_cat == Some(clipvaz_core::file_list::FilePreviewCategory::Video);
        let is_model3d_file =
            file_cat == Some(clipvaz_core::file_list::FilePreviewCategory::Model3D);
        let is_image = item.kind == WireClipKind::Image
            || is_video_file
            || file_preview.as_ref().is_some_and(|fp| fp.has_image_thumb);
        let mut desired_image_w_dip: Option<i32> = None;
        let mut desired_image_h_dip: Option<i32> = None;
        let mut wrapped_lines = 1usize;

        if is_model3d_file {
            unsafe {
                KillTimer(self.hwnd, GIF_ANIM_TIMER_ID);
                KillTimer(self.hwnd, MEDIA_TICK_TIMER_ID);
            }
            self.preview_anim = None;
            self.preview_anim_frame = 0;
            self.preview_font = None;
            self.preview_media = None;
            self.preview_rich = None;
            self.preview_clip_id = Some(item_id);
            self.preview_text.clear();
            self.preview_dirty = false;
            self.preview_sel_chars = 0;
            if self.preview_3d.as_ref().map(|m| m.clip_id) != Some(item_id) {
                unsafe { KillTimer(self.hwnd, MODEL3D_ANIM_TIMER_ID) };
                self.preview_img_rect.set(RECT::default());
                let path = file_preview
                    .as_ref()
                    .and_then(|f| f.snippet.as_deref())
                    .unwrap_or("");
                self.preview_3d = Preview3D::load_from_file(
                    item_id,
                    path,
                    320,
                    240,
                    self.dark,
                    self.palette.accent,
                );
                if self.preview_3d.is_some() {
                    unsafe { SetTimer(self.hwnd, MODEL3D_ANIM_TIMER_ID, 33, None) };
                }
            }
            if self.preview_3d.is_some() {
                self.preview_thumb = None;
                if !self.preview_edit_hwnd.is_null() {
                    unsafe { ShowWindow(self.preview_edit_hwnd, SW_HIDE) };
                }
                desired_image_w_dip = Some(340);
                desired_image_h_dip = Some(260 + PREVIEW_FOOTER_DIP);
            } else if self.preview_thumb.as_ref().map(|(id, _)| *id) != Some(item_id) {
                // Fallback to Shell thumbnail (e.g. for .fbx)
                let fetched = self
                    .client
                    .as_mut()
                    .and_then(|c| c.get_clip_thumbnail(item_id, 960, 720).ok());
                self.preview_thumb = fetched.map(|t| (item_id, t));
                self.preview_img_palette = self.preview_thumb.as_ref().map(|(id, t)| {
                    (
                        *id,
                        crate::preview_cards::extract_dominant_palette(
                            &t.bgra_premul,
                            t.width,
                            t.height,
                        ),
                    )
                });
                if self.preview_thumb.is_some() && !self.preview_edit_hwnd.is_null() {
                    unsafe { ShowWindow(self.preview_edit_hwnd, SW_HIDE) };
                }
                desired_image_w_dip = Some(340);
                desired_image_h_dip = Some(260 + PREVIEW_FOOTER_DIP);
            }
        } else if is_audio_file {
            unsafe {
                KillTimer(self.hwnd, GIF_ANIM_TIMER_ID);
                KillTimer(self.hwnd, MODEL3D_ANIM_TIMER_ID);
            }
            self.preview_3d = None;
            self.preview_anim = None;
            self.preview_anim_frame = 0;
            self.preview_font = None;
            self.preview_thumb = None;
            self.preview_rich = None;
            self.preview_clip_id = Some(item_id);
            self.preview_text.clear();
            self.preview_dirty = false;
            self.preview_sel_chars = 0;
            if self.preview_media.as_ref().map(|m| m.clip_id) != Some(item_id) {
                unsafe { KillTimer(self.hwnd, MEDIA_TICK_TIMER_ID) };
                let fp = file_preview.as_ref();
                let path = fp
                    .and_then(|f| f.snippet.as_deref())
                    .unwrap_or("")
                    .to_owned();
                let summary = fp.map(|f| f.summary.clone()).unwrap_or_default();
                self.preview_media =
                    ActiveMediaPreview::new_idle(item_id, PreviewMediaKind::Audio, path, summary);
            }
            if self.preview_media.is_some() {
                if !self.preview_edit_hwnd.is_null() {
                    unsafe { ShowWindow(self.preview_edit_hwnd, SW_HIDE) };
                }
                desired_image_w_dip = Some(348);
                desired_image_h_dip = Some(96 + PREVIEW_FOOTER_DIP);
            }
        } else if is_font_file {
            unsafe {
                KillTimer(self.hwnd, GIF_ANIM_TIMER_ID);
                KillTimer(self.hwnd, MEDIA_TICK_TIMER_ID);
                KillTimer(self.hwnd, MODEL3D_ANIM_TIMER_ID);
            }
            self.preview_3d = None;
            self.preview_anim = None;
            self.preview_anim_frame = 0;
            self.preview_thumb = None;
            self.preview_media = None;
            self.preview_rich = None;
            self.preview_clip_id = Some(item_id);
            self.preview_text.clear();
            self.preview_dirty = false;
            self.preview_sel_chars = 0;
            if self.preview_font.as_ref().map(|(id, _)| *id) != Some(item_id) {
                let fp = file_preview.as_ref();
                let font_path = fp.and_then(|f| f.snippet.as_deref()).unwrap_or("");
                let summary = fp.map(|f| f.summary.clone()).unwrap_or_default();
                let family = summary
                    .split(" · Font File · ")
                    .nth(1)
                    .or_else(|| summary.split(" · Font · ").nth(1))
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or("Font")
                    .to_owned();
                let eff_dpi = self.effective_dpi();
                self.preview_font = LoadedFontSpecimen::load(font_path, family, summary, |v| {
                    (v * eff_dpi + 48) / 96
                })
                .map(|spec| (item_id, spec));
            }
            if self.preview_font.is_some() {
                if !self.preview_edit_hwnd.is_null() {
                    unsafe { ShowWindow(self.preview_edit_hwnd, SW_HIDE) };
                }
                desired_image_w_dip = Some(360);
                desired_image_h_dip = Some(196 + PREVIEW_FOOTER_DIP);
            } else if !self.preview_edit_hwnd.is_null() {
                unsafe { ShowWindow(self.preview_edit_hwnd, SW_SHOW) };
            }
        } else if is_image {
            const IMAGE_PREVIEW_MAX_W_DIP: i32 = 960;
            const IMAGE_PREVIEW_MAX_H_DIP: i32 = 720;
            unsafe { KillTimer(self.hwnd, MODEL3D_ANIM_TIMER_ID) };
            self.preview_3d = None;
            self.preview_font = None;
            self.preview_rich = None;
            if is_video_file {
                if self.preview_media.as_ref().map(|m| m.clip_id) != Some(item_id) {
                    unsafe { KillTimer(self.hwnd, MEDIA_TICK_TIMER_ID) };
                    let fp = file_preview.as_ref();
                    let path = fp
                        .and_then(|f| f.snippet.as_deref())
                        .unwrap_or("")
                        .to_owned();
                    let summary = fp.map(|f| f.summary.clone()).unwrap_or_default();
                    self.preview_media = ActiveMediaPreview::new_idle(
                        item_id,
                        PreviewMediaKind::Video,
                        path,
                        summary,
                    );
                }
            } else if self.preview_media.is_some() {
                unsafe { KillTimer(self.hwnd, MEDIA_TICK_TIMER_ID) };
                self.preview_media = None;
            }
            let primary_name = item
                .preview
                .split(" (+")
                .next()
                .unwrap_or(item.preview.as_str());
            let summary_name = file_preview
                .as_ref()
                .and_then(|fp| fp.summary.split(" · ").next())
                .unwrap_or("");
            let may_animate = item.kind == WireClipKind::Image
                || file_preview
                    .as_ref()
                    .and_then(|fp| fp.snippet.as_deref())
                    .is_some_and(clipvaz_core::file_list::is_animated_image_path)
                || clipvaz_core::file_list::is_animated_image_path(primary_name)
                || clipvaz_core::file_list::is_animated_image_path(summary_name);
            if may_animate && self.preview_anim.as_ref().map(|(id, _)| *id) != Some(item_id) {
                unsafe { KillTimer(self.hwnd, GIF_ANIM_TIMER_ID) };
                let anim = self
                    .client
                    .as_mut()
                    .and_then(|c| c.get_clip_animation(item_id, 360, 280).ok());
                self.preview_anim = anim.map(|a| (item_id, a));
                self.preview_anim_frame = 0;
                if let Some((_, ref a)) = self.preview_anim {
                    let delay = a.delays_ms.first().copied().unwrap_or(80) as u32;
                    unsafe { SetTimer(self.hwnd, GIF_ANIM_TIMER_ID, delay, None) };
                }
            } else if !may_animate {
                unsafe { KillTimer(self.hwnd, GIF_ANIM_TIMER_ID) };
                self.preview_anim = None;
                self.preview_anim_frame = 0;
            }
            if self.preview_anim.is_none()
                && self.preview_thumb.as_ref().map(|(id, _)| *id) != Some(item_id)
            {
                let eff_dpi = self.effective_dpi().max(96) as u32;
                let req_w = ((IMAGE_PREVIEW_MAX_W_DIP as u32) * eff_dpi / 96).clamp(960, 1_440);
                let req_h = ((IMAGE_PREVIEW_MAX_H_DIP as u32) * eff_dpi / 96).clamp(960, 1_280);
                let fetched = self
                    .client
                    .as_mut()
                    .and_then(|c| c.get_clip_thumbnail(item_id, req_w, req_h).ok());
                self.preview_thumb = fetched.map(|t| (item_id, t));
                self.preview_img_palette = self.preview_thumb.as_ref().map(|(id, t)| {
                    (
                        *id,
                        crate::preview_cards::extract_dominant_palette(
                            &t.bgra_premul,
                            t.width,
                            t.height,
                        ),
                    )
                });
                self.preview_can_trim = self.preview_thumb.as_ref().map(|(id, t)| {
                    (
                        *id,
                        clipvaz_core::image_dib::auto_trim_bounds(
                            &t.bgra_premul,
                            t.width,
                            t.height,
                            8,
                        )
                        .is_some(),
                    )
                });
            }
            self.preview_clip_id = Some(item_id);
            self.preview_text.clear();
            self.preview_dirty = false;
            self.preview_sel_chars = 0;
            if !self.preview_edit_hwnd.is_null() {
                unsafe {
                    ShowWindow(self.preview_edit_hwnd, SW_HIDE);
                    SetWindowTextW(self.preview_edit_hwnd, w!(""));
                }
            }
            let dims = self
                .preview_anim
                .as_ref()
                .map(|(_, a)| (a.orig_width.max(a.width), a.orig_height.max(a.height)))
                .or_else(|| {
                    self.preview_thumb
                        .as_ref()
                        .map(|(_, t)| (t.orig_width.max(t.width), t.orig_height.max(t.height)))
                });
            if let Some((ow, oh)) = dims {
                let src_w = ow.max(1) as f32;
                let src_h = oh.max(1) as f32;
                let scale = (IMAGE_PREVIEW_MAX_W_DIP as f32 / src_w)
                    .min(IMAGE_PREVIEW_MAX_H_DIP as f32 / src_h);
                let draw_w = ((src_w * scale).round() as i32).clamp(320, IMAGE_PREVIEW_MAX_W_DIP);
                let draw_h = ((src_h * scale).round() as i32).clamp(96, IMAGE_PREVIEW_MAX_H_DIP);
                desired_image_w_dip = Some(draw_w + 20);
                desired_image_h_dip = Some(draw_h + 20 + PREVIEW_FOOTER_DIP);
            }
        } else {
            unsafe {
                KillTimer(self.hwnd, GIF_ANIM_TIMER_ID);
                KillTimer(self.hwnd, MEDIA_TICK_TIMER_ID);
                KillTimer(self.hwnd, MODEL3D_ANIM_TIMER_ID);
            }
            self.preview_3d = None;
            self.preview_anim = None;
            self.preview_anim_frame = 0;
            self.preview_font = None;
            self.preview_media = None;
            self.preview_thumb = None;
            let item_kind = item.kind;
            let fallback_text = item_display_text(item);
            let file_snippet_opt = file_preview.as_ref().and_then(|fp| fp.snippet.clone());
            let primary_file_name = item
                .preview
                .split(" (+")
                .next()
                .unwrap_or(item.preview.as_str())
                .to_owned();
            let raw_text = if let Some(fp) = file_preview {
                match fp.snippet {
                    Some(snip) if !snip.is_empty() => format!("{}\n\n{snip}", fp.summary),
                    _ => fp.summary,
                }
            } else if is_cloud_blocked {
                format!(
                    "{}\n\nStored in OneDrive. Click \"Load Preview\" below to view.",
                    item.preview
                )
            } else if self.preview_clip_id == Some(item_id) && !self.preview_text.is_empty() {
                self.preview_text.clone()
            } else {
                self.client
                    .as_mut()
                    .and_then(|c| c.get_clip_body(item_id).ok())
                    .filter(|b| !b.is_empty())
                    .unwrap_or(fallback_text)
            };
            self.preview_oversized =
                raw_text.len() as u64 > clipvaz_core::type_registry::MAX_AUTO_SNIFF_BYTES;
            let text = if self.preview_oversized {
                clipvaz_core::type_registry::truncate_utf8_safe(&raw_text, 4096)
            } else {
                raw_text
            };
            let html_opt = if item_kind == WireClipKind::RichText {
                self.client
                    .as_mut()
                    .and_then(|c| c.get_clip_html(item_id).ok())
            } else {
                None
            };
            let rich_doc = if is_file_list {
                file_snippet_opt.as_deref().and_then(|snip| {
                    clipvaz_core::rich_preview::build_rich_preview_for_file(
                        &primary_file_name,
                        snip,
                    )
                })
            } else {
                clipvaz_core::rich_preview::build_rich_preview(
                    &text,
                    html_opt.as_deref(),
                    item_kind == WireClipKind::Table,
                )
            };
            let is_color_doc = rich_doc
                .as_ref()
                .is_some_and(|d| d.kind == clipvaz_core::rich_preview::RichPreviewKind::Color);
            let is_url_doc = rich_doc
                .as_ref()
                .is_some_and(|d| d.kind == clipvaz_core::rich_preview::RichPreviewKind::Url);
            if is_color_doc || is_url_doc {
                // Always open Smart Color / Rich Link Preview card when hovering color or link clips.
                self.preview_render_mode = true;
            }
            if is_url_doc {
                self.ensure_link_preview_fetch(text.trim());
            }
            let show_rendered =
                rich_doc.is_some() && self.preview_render_mode && !self.preview_dirty;
            // Responsive auto-expand width: tables and wide code/text expand generously to use viewport space.
            let target_w_dip =
                crate::popup_layout::estimate_ideal_preview_width_dip(&text, rich_doc.as_ref());
            desired_image_w_dip = Some(target_w_dip);
            let chars_per_line = ((target_w_dip - 32) / 7).max(36) as usize;
            wrapped_lines = count_wrapped_lines(&text, chars_per_line);
            if let Some(ref doc) = rich_doc
                && show_rendered
            {
                let est_h = crate::popup_layout::estimate_rich_blocks_height_dip(doc, target_w_dip);
                desired_image_h_dip = Some((est_h + PREVIEW_FOOTER_DIP).max(112));
            }
            self.preview_rich = rich_doc.map(|d| (item_id, d));
            self.preview_chips = if let Some(it) = self.state.items.iter().find(|i| i.id == item_id)
            {
                let kind = match it.kind {
                    WireClipKind::Text => clipvaz_core::smart_chips::SmartClipKind::Text,
                    WireClipKind::RichText => clipvaz_core::smart_chips::SmartClipKind::RichText,
                    WireClipKind::Table => clipvaz_core::smart_chips::SmartClipKind::Table,
                    WireClipKind::Image => clipvaz_core::smart_chips::SmartClipKind::Image,
                    WireClipKind::FileList => clipvaz_core::smart_chips::SmartClipKind::FileList,
                };
                let is_img =
                    !it.is_sensitive && (it.kind == WireClipKind::Image || is_image_file_clip(it));
                let qr_detected = self.detected_qr_for(it.id, is_img);
                clipvaz_core::smart_chips::resolve_clip_smart_chips(
                    kind,
                    &text,
                    it.is_sensitive,
                    self.target_is_terminal,
                    &[],
                    qr_detected.as_deref(),
                )
            } else {
                clipvaz_core::smart_chips::ClipSmartChips::default()
            };
            if !self.preview_edit_hwnd.is_null() {
                unsafe {
                    ShowWindow(
                        self.preview_edit_hwnd,
                        if show_rendered { SW_HIDE } else { SW_SHOW },
                    );
                }
            }
            if self.preview_clip_id != Some(item_id) || self.preview_text != text {
                self.preview_clip_id = Some(item_id);
                self.preview_text = text.clone();
                self.preview_note = self
                    .client
                    .as_mut()
                    .and_then(|c| c.get_clip_note(item_id).ok())
                    .filter(|n| !n.trim().is_empty())
                    .map(|n| (item_id, n));
                self.preview_dirty = false;
                self.preview_scroll_px = 0;
                self.preview_max_scroll_px.set(0);
                if !self.preview_edit_hwnd.is_null() {
                    let crlf = text.replace("\r\n", "\n").replace('\n', "\r\n");
                    let wide: Vec<u16> = OsStr::new(&crlf)
                        .encode_wide()
                        .chain(std::iter::once(0))
                        .collect();
                    let max_len = wide.len().saturating_sub(1);
                    unsafe { SetWindowTextW(self.preview_edit_hwnd, wide.as_ptr()) };
                    if let Some(&(s, e)) = self.preview_selections.get(&item_id) {
                        let cs = s.min(max_len);
                        let ce = e.min(max_len);
                        if cs < ce {
                            unsafe {
                                SendMessageW(self.preview_edit_hwnd, EM_SETSEL, cs, ce as LPARAM);
                            }
                            self.preview_sel_chars = ce - cs;
                        } else {
                            self.preview_sel_chars = 0;
                        }
                    } else {
                        self.preview_sel_chars = 0;
                    }
                } else {
                    self.preview_sel_chars = 0;
                }
            }
        }

        let mut popup_rc = RECT::default();
        unsafe { GetWindowRect(self.hwnd, &mut popup_rc) };
        let is_color_rich = self.preview_rich.as_ref().is_some_and(|(id, d)| {
            *id == item_id && d.kind == clipvaz_core::rich_preview::RichPreviewKind::Color
        });
        let ideal_w_px = self.dip(desired_image_w_dip.unwrap_or(if is_color_rich {
            440
        } else if is_image {
            960
        } else {
            PREVIEW_WIDTH_DIP
        }));
        let gap = self.dip(PREVIEW_GAP_DIP);
        let margin = self.dip(12);

        let (row_top_c, row_bot_c) =
            row_bounds.unwrap_or((self.dip(LIST_TOP_DIP), self.dip(LIST_TOP_DIP + 44)));
        let mut top_pt = POINT { x: 0, y: row_top_c };
        let mut bot_pt = POINT { x: 0, y: row_bot_c };
        unsafe {
            ClientToScreen(self.hwnd, &mut top_pt);
            ClientToScreen(self.hwnd, &mut bot_pt);
        }

        let mut mi = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        let work = unsafe {
            let mon = MonitorFromWindow(self.hwnd, MONITOR_DEFAULTTONEAREST);
            if !mon.is_null() && GetMonitorInfoW(mon, &mut mi) != 0 {
                mi.rcWork
            } else {
                RECT {
                    left: 0,
                    top: 0,
                    right: popup_rc.right + ideal_w_px + gap + 64,
                    bottom: popup_rc.bottom + 64,
                }
            }
        };

        let manual_w_px = self.preview_width_dip.map(|w| self.dip(i32::from(w)));
        let min_w_px = self.dip(i32::from(crate::ui_prefs::PREVIEW_WIDTH_MIN_DIP));
        let max_w_px = self.dip(i32::from(crate::ui_prefs::PREVIEW_WIDTH_MAX_DIP));
        let horiz = crate::popup_layout::resolve_preview_horizontal(
            crate::popup_layout::PreviewHorizontalParams {
                popup_rc,
                work,
                gap_px: gap,
                margin_px: margin,
                ideal_w_px,
                manual_w_px,
                min_w_px,
                max_w_px,
            },
        );
        let x = horiz.x;
        let pw = horiz.width;
        self.preview_dock_side = horiz.dock_side;
        self.preview_max_width_px = horiz.max_width_px;
        self.preview_anchor_row_y = (top_pt.y, bot_pt.y);
        self.preview_work_rc = work;

        // Auto-fit full height up to monitor work area (minus margin), including chips, dock & footer.
        let _ = (wrapped_lines, desired_image_h_dip);
        let desired_ph = self.recompute_preview_autofit_height(pw);
        let (y, ph) = crate::popup_layout::resolve_preview_vertical(
            top_pt.y,
            bot_pt.y,
            work,
            margin,
            desired_ph,
            self.dip(96),
        );

        let was_hidden = unsafe { IsWindowVisible(self.preview_hwnd) } == 0;
        self.preview_target_alpha = 255;
        unsafe {
            if was_hidden {
                self.preview_alpha = 24;
                SetLayeredWindowAttributes(self.preview_hwnd, 0, self.preview_alpha, LWA_ALPHA);
                set_dwm_cloak(self.preview_hwnd, true);
            }
            SetTimer(self.hwnd, PREVIEW_ANIM_TIMER_ID, 16, None);
            SetWindowPos(
                self.preview_hwnd,
                null_mut(),
                x,
                y,
                pw,
                ph,
                SWP_NOACTIVATE | SWP_NOZORDER | SWP_SHOWWINDOW,
            );
            self.layout_preview_children(pw, ph);
            self.rendered_inline_edit = false;
            self.apply_preview_syntax_colors();
            InvalidateRect(self.preview_hwnd, null_mut(), 0);
        }
        was_hidden.then_some(self.preview_hwnd)
    }

    fn save_preview_edit(&mut self) {
        let Some(clip_id) = self.preview_clip_id else {
            return;
        };
        if self.preview_edit_hwnd.is_null() {
            return;
        }
        let edited = read_window_text(self.preview_edit_hwnd).replace("\r\n", "\n");
        if edited.is_empty() {
            return;
        }
        if let Some(client) = self.client.as_mut()
            && client.update_clip_body(clip_id, edited.clone()).is_ok()
        {
            self.preview_text = edited.clone();
            self.preview_dirty = false;
            self.preview_rich =
                clipvaz_core::rich_preview::build_rich_preview(&edited, None, false)
                    .map(|d| (clip_id, d));
            if self.rendered_inline_edit {
                self.rendered_inline_edit = false;
                if self.preview_render_mode && self.preview_rich.is_some() {
                    unsafe { ShowWindow(self.preview_edit_hwnd, SW_HIDE) };
                }
            }
            self.state.notice = Some("Saved changes".to_owned());
            self.refresh_query();
            self.invalidate();
            unsafe { InvalidateRect(self.preview_hwnd, null_mut(), 0) };
        }
    }
}

impl Drop for WindowCtx {
    fn drop(&mut self) {
        if !self.preview_bg_brush.is_null() {
            unsafe { DeleteObject(self.preview_bg_brush.cast()) };
        }
        if !self.subview_field_brush.is_null() {
            unsafe { DeleteObject(self.subview_field_brush.cast()) };
        }
    }
}

/// Copies one or more local file paths onto the Windows clipboard as `CF_HDROP`.
pub(crate) fn copy_paths_to_clipboard_hdrop(hwnd: HWND, paths: &[String]) -> bool {
    let refs: Vec<&str> = paths.iter().map(String::as_str).collect();
    crate::win_clipboard::write_hdrops(hwnd, &refs)
}

/// Returns current UI working set bytes for Settings -> Storage & Health (`#8`).
fn current_ui_working_set_bytes() -> u64 {
    use windows_sys::Win32::System::ProcessStatus::{
        K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS,
    };
    let mut pmc: PROCESS_MEMORY_COUNTERS = unsafe { std::mem::zeroed() };
    pmc.cb = std::mem::size_of::<PROCESS_MEMORY_COUNTERS>() as u32;
    let ok = unsafe {
        K32GetProcessMemoryInfo(
            windows_sys::Win32::System::Threading::GetCurrentProcess(),
            &mut pmc,
            pmc.cb,
        )
    };
    if ok != 0 {
        pmc.WorkingSetSize as u64
    } else {
        0
    }
}

/// Returns 32 CSPRNG bytes from Windows `BCryptGenRandom` (falls back to monotonic nanos).
fn random_bytes_32() -> [u8; 32] {
    #[link(name = "bcrypt")]
    unsafe extern "system" {
        fn BCryptGenRandom(
            h_algorithm: *mut std::ffi::c_void,
            pb_buffer: *mut u8,
            cb_buffer: u32,
            dw_flags: u32,
        ) -> i32;
    }
    const BCRYPT_USE_SYSTEM_PREFERRED_RNG: u32 = 0x0000_0002;
    let mut buf = [0u8; 32];
    let status = unsafe {
        BCryptGenRandom(
            null_mut(),
            buf.as_mut_ptr(),
            32,
            BCRYPT_USE_SYSTEM_PREFERRED_RNG,
        )
    };
    if status != 0 {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        buf[0..16].copy_from_slice(&nanos.to_le_bytes());
        buf[16..32].copy_from_slice(&nanos.to_be_bytes());
    }
    buf
}

/// Queries the local Windows timezone offset in minutes from UTC and a compact label (`WIB`, `UTC+7`, etc.).
fn query_local_tz_offset_mins() -> (i32, String) {
    #[repr(C)]
    struct SystemTimeWin {
        w_year: u16,
        w_month: u16,
        w_day_of_week: u16,
        w_day: u16,
        w_hour: u16,
        w_minute: u16,
        w_second: u16,
        w_milliseconds: u16,
    }
    #[repr(C)]
    struct TimeZoneInfo {
        bias: i32,
        standard_name: [u16; 32],
        standard_date: SystemTimeWin,
        standard_bias: i32,
        daylight_name: [u16; 32],
        daylight_date: SystemTimeWin,
        daylight_bias: i32,
    }
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetTimeZoneInformation(lp_time_zone_information: *mut TimeZoneInfo) -> u32;
    }
    let mut tzi = unsafe { std::mem::zeroed::<TimeZoneInfo>() };
    let state = unsafe { GetTimeZoneInformation(&mut tzi) };
    let total_bias = tzi.bias
        + if state == 2 {
            tzi.daylight_bias
        } else {
            tzi.standard_bias
        };
    // Windows Bias = UTC - Local, so Local - UTC = -Bias
    let offset_mins = -total_bias;
    let label = match offset_mins {
        420 => "WIB".to_owned(),
        480 => "WITA".to_owned(),
        540 => "WIT".to_owned(),
        0 => "UTC".to_owned(),
        m => {
            let sign = if m >= 0 { '+' } else { '-' };
            let abs = m.abs();
            if abs % 60 == 0 {
                format!("UTC{sign}{}", abs / 60)
            } else {
                format!("UTC{sign}{}:{:02}", abs / 60, abs % 60)
            }
        }
    };
    (offset_mins, label)
}

/// Runs the native Win32 command-palette popup. When `smoke_exit` is true, paints once and exits.
fn last_used_triggers_path() -> Option<std::path::PathBuf> {
    Some(clipvaz_ui_data_dir()?.join("recent_search_triggers.txt"))
}

fn load_last_used_triggers() -> Vec<String> {
    let Some(path) = last_used_triggers_path() else {
        return Vec::new();
    };
    let Ok(raw) = std::fs::read_to_string(path) else {
        return Vec::new();
    };
    raw.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .take(3)
        .map(str::to_owned)
        .collect()
}

fn save_last_used_triggers(list: &[String]) {
    let Some(path) = last_used_triggers_path() else {
        return;
    };
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let _ = std::fs::write(path, list.join("\n"));
}

fn clipvaz_ui_data_dir() -> Option<std::path::PathBuf> {
    if let Ok(exe) = std::env::current_exe()
        && let Some(dir) = exe.parent()
        && (dir.join("portable").exists() || dir.join("clipvaz.portable").exists())
    {
        return Some(dir.join("data"));
    }
    let base = std::env::var_os("LOCALAPPDATA")?;
    Some(std::path::PathBuf::from(base).join("Clipvaz"))
}

fn target_frecency_path() -> Option<std::path::PathBuf> {
    Some(clipvaz_ui_data_dir()?.join("target_frecency.tsv"))
}

fn load_finance_region() -> clipvaz_core::finance_tools::FinanceRegion {
    let Some(dir) = clipvaz_ui_data_dir() else {
        return clipvaz_core::finance_tools::FinanceRegion::default();
    };
    let p = dir.join("finance_region.txt");
    std::fs::read_to_string(p)
        .map(|s| clipvaz_core::finance_tools::FinanceRegion::from_code(&s))
        .unwrap_or_default()
}

fn load_fx_cache() -> clipvaz_core::finance_tools::FxRatesCache {
    let Some(dir) = std::env::var_os("LOCALAPPDATA") else {
        return clipvaz_core::finance_tools::FxRatesCache::offline_seed();
    };
    let p = std::path::PathBuf::from(dir)
        .join("Clipvaz")
        .join("fx_rates.cache");
    std::fs::read_to_string(p)
        .map(|s| clipvaz_core::finance_tools::FxRatesCache::parse_tsv(&s))
        .unwrap_or_default()
}

fn save_fx_cache(cache: &clipvaz_core::finance_tools::FxRatesCache) {
    if let Some(dir) = std::env::var_os("LOCALAPPDATA") {
        let p = std::path::PathBuf::from(dir)
            .join("Clipvaz")
            .join("fx_rates.cache");
        if let Some(parent) = p.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let pid = std::process::id();
        let tid = format!("{:?}", std::thread::current().id())
            .chars()
            .filter(|c| c.is_ascii_alphanumeric())
            .collect::<String>();
        let tmp = p.with_extension(format!("cache.{pid}.{tid}.tmp"));
        if std::fs::write(&tmp, cache.serialize_tsv()).is_ok() {
            let _ = std::fs::rename(&tmp, &p).map_err(|_| {
                let _ = std::fs::remove_file(&tmp);
            });
        }
    }
}

fn load_target_frecency() -> Vec<clipvaz_core::smart_chips::TargetFrecencyEntry> {
    let Some(path) = target_frecency_path() else {
        return Vec::new();
    };
    let Ok(raw) = std::fs::read_to_string(path) else {
        return Vec::new();
    };
    clipvaz_core::smart_chips::parse_frecency_tsv(&raw)
}

fn save_target_frecency(entries: &[clipvaz_core::smart_chips::TargetFrecencyEntry]) {
    let Some(path) = target_frecency_path() else {
        return;
    };
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let _ = std::fs::write(
        path,
        clipvaz_core::smart_chips::serialize_frecency_tsv(entries),
    );
}

fn preview_mode_pref_path() -> Option<std::path::PathBuf> {
    Some(clipvaz_ui_data_dir()?.join("preview_mode.txt"))
}

fn load_preview_render_mode_pref() -> bool {
    let Some(p) = preview_mode_pref_path() else {
        return true;
    };
    match std::fs::read_to_string(p) {
        Ok(s) => s.trim() != "raw",
        Err(_) => true,
    }
}

fn save_preview_render_mode_pref(rendered: bool) {
    if let Some(p) = preview_mode_pref_path() {
        if let Some(dir) = p.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let _ = std::fs::write(p, if rendered { "rendered" } else { "raw" });
    }
}

pub fn run_popup(smoke_exit: bool, instance_key: &str) -> Result<(bool, usize), String> {
    run_popup_mode(smoke_exit, instance_key, PopupLaunchMode::Normal)
}

pub fn run_popup_mode(
    smoke_exit: bool,
    instance_key: &str,
    launch_mode: PopupLaunchMode,
) -> Result<(bool, usize), String> {
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
    let hinstance = unsafe { GetModuleHandleW(null_mut()) };
    let dark = is_dark_theme();
    let mut palette = Palette::for_theme(dark);
    if let Some(accent) = read_windows_accent_rgb() {
        palette.accent = accent;
    }
    let class_bg_brush = unsafe { CreateSolidBrush(rgb_to_colorref(palette.bg)) };

    let popup_class_wide = popup_class_name_for_instance(instance_key);
    let app_icon = unsafe {
        windows_sys::Win32::UI::WindowsAndMessaging::LoadIconW(
            hinstance,
            std::ptr::without_provenance(1),
        )
    };
    let class = WNDCLASSW {
        hInstance: hinstance,
        lpszClassName: popup_class_wide.as_ptr(),
        lpfnWndProc: Some(popup_wnd_proc),
        hIcon: app_icon,
        hCursor: unsafe { LoadCursorW(null_mut(), IDC_ARROW) },
        hbrBackground: class_bg_brush,
        ..Default::default()
    };
    unsafe { RegisterClassW(&class) };

    let preview_class = WNDCLASSW {
        hInstance: hinstance,
        lpszClassName: PREVIEW_CLASS_NAME,
        lpfnWndProc: Some(preview_wnd_proc),
        hCursor: unsafe { LoadCursorW(null_mut(), IDC_ARROW) },
        hbrBackground: class_bg_brush,
        ..Default::default()
    };
    unsafe { RegisterClassW(&preview_class) };

    let prior_hwnd = unsafe { GetForegroundWindow() };
    let mut prior_pid = 0u32;
    if !prior_hwnd.is_null() {
        unsafe { GetWindowThreadProcessId(prior_hwnd, &mut prior_pid) };
    }
    let observed_sequence = unsafe { GetClipboardSequenceNumber() };

    // Resolve caret / focused input-field anchor BEFORE creating our window so UIA
    // `GetFocusedElement` reads the target app's active field with zero focus interference.
    let ui_prefs = crate::ui_prefs::load_ui_prefs();
    let ui_scale_pct = ui_prefs.ui_scale_pct;
    let initial_dual_pane = ui_prefs.dual_pane;
    let initial_top_sessions = ui_prefs.top_session_ids;
    let initial_top_templates = ui_prefs.top_template_ids;
    let initial_preview_width_dip = ui_prefs.preview_width_dip;
    let initial_sort_most_used = ui_prefs.sort_most_used;
    let initial_hide_from_capture = ui_prefs.hide_from_capture;
    let initial_auto_blur_calls = ui_prefs.auto_blur_calls;
    let initial_onboarding_completed = ui_prefs.onboarding_completed;
    let prior_dpi = if prior_hwnd.is_null() {
        96
    } else {
        unsafe { GetDpiForWindow(prior_hwnd) as i32 }.max(96)
    };
    let est_eff_dpi = crate::ui_prefs::effective_dpi(prior_dpi, ui_scale_pct);
    let est_w = (POPUP_WIDTH_DIP * est_eff_dpi + 48) / 96;
    let est_h = (POPUP_HEIGHT_DIP * est_eff_dpi + 48) / 96;
    let est_gap = (6 * est_eff_dpi + 48) / 96;
    let (x, y) = crate::anchor::resolve_popup_origin(prior_hwnd, est_w, est_h, est_gap);

    // Windows 11 DWM Acrylic best practice: WS_POPUP | WS_THICKFRAME + WM_NCCALCSIZE = 0
    // keeps real DWM Desktop Acrylic + rounded corners + drop shadow without a titlebar.
    let hwnd = unsafe {
        CreateWindowExW(
            WS_EX_TOPMOST,
            popup_class_wide.as_ptr(),
            w!("Clipvaz — History"),
            WS_POPUP | WS_THICKFRAME,
            x,
            y,
            est_w,
            est_h,
            null_mut(),
            null_mut(),
            hinstance,
            null_mut(),
        )
    };
    if hwnd.is_null() {
        return Err("failed to create popup window".to_owned());
    }

    let dpi = unsafe { GetDpiForWindow(hwnd) as i32 }.max(96);
    let eff_dpi = crate::ui_prefs::effective_dpi(dpi, ui_scale_pct);
    let scale = |v: i32| (v * eff_dpi + 48) / 96;
    let width = scale(POPUP_WIDTH_DIP);
    let height = scale(POPUP_HEIGHT_DIP);
    if width != est_w || height != est_h {
        unsafe { MoveWindow(hwnd, x, y, width, height, 0) };
    }

    let acrylic_active = apply_window_chrome(hwnd, dark);

    // Keep native ComCtl32 v6 EDIT off-screen so it handles IME, selection, and shortcuts
    // cleanly without creating a GDI zero-alpha glitch rectangle on top of DWM Acrylic glass.
    let edit_hwnd = unsafe {
        CreateWindowExW(
            0,
            w!("EDIT"),
            w!(""),
            WS_CHILD | WS_VISIBLE | WS_TABSTOP | ES_AUTOHSCROLL as u32,
            -2000,
            0,
            width,
            scale(24),
            hwnd,
            EDIT_ID as _,
            hinstance,
            null_mut(),
        )
    };
    let fonts = Fonts::new(scale);
    if !edit_hwnd.is_null() {
        unsafe {
            SendMessageW(edit_hwnd, 0x0030, fonts.search as WPARAM, 1); // WM_SETFONT
            // EM_SETCUEBANNER exposes a clean English UIA name ("Search history") for Narrator/UIA.
            SendMessageW(edit_hwnd, 0x1501, 1, w!("Search history") as LPARAM);
        }
    }

    let init_field_bg = Palette::field_bg(dark);
    let mut subview_title_host =
        crate::popup_chrome::FieldHost::new(hwnd, init_field_bg, palette.fg);
    let mut subview_body_host =
        crate::popup_chrome::FieldHost::new(hwnd, init_field_bg, palette.fg);
    let title_parent = subview_title_host.as_ref().map_or(hwnd, |h| h.hwnd);
    let body_parent = subview_body_host.as_ref().map_or(hwnd, |h| h.hwnd);
    let subview_title_hwnd = unsafe {
        CreateWindowExW(
            0,
            crate::rich_edit::window_class(),
            w!(""),
            WS_CHILD | WS_TABSTOP | ES_AUTOHSCROLL as u32,
            0,
            0,
            100,
            scale(20),
            title_parent,
            SUBVIEW_TITLE_ID as _,
            hinstance,
            null_mut(),
        )
    };
    let subview_body_hwnd = unsafe {
        CreateWindowExW(
            0,
            crate::rich_edit::window_class(),
            w!(""),
            WS_CHILD
                | WS_TABSTOP
                | ES_MULTILINE as u32
                | ES_AUTOVSCROLL as u32
                | windows_sys::Win32::UI::WindowsAndMessaging::ES_WANTRETURN as u32,
            0,
            0,
            100,
            scale(90),
            body_parent,
            SUBVIEW_BODY_ID as _,
            hinstance,
            null_mut(),
        )
    };
    if let Some(ref mut h) = subview_title_host {
        h.set_child(subview_title_hwnd);
    }
    if let Some(ref mut h) = subview_body_host {
        h.set_child(subview_body_hwnd);
    }
    let mention_popup = crate::popup_chrome::MentionPopup::new(hwnd, dark, eff_dpi, palette);
    if !subview_title_hwnd.is_null() {
        crate::rich_edit::configure(subview_title_hwnd, init_field_bg, palette.fg, fonts.body);
    }
    if !subview_body_hwnd.is_null() {
        crate::rich_edit::configure(subview_body_hwnd, init_field_bg, palette.fg, fonts.body);
    }

    let preview_hwnd = unsafe {
        CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_LAYERED,
            PREVIEW_CLASS_NAME,
            w!("Clipvaz Preview"),
            WS_POPUP | WS_THICKFRAME,
            0,
            0,
            scale(PREVIEW_WIDTH_DIP),
            scale(80),
            hwnd,
            null_mut(),
            hinstance,
            null_mut(),
        )
    };
    let preview_edit_hwnd = if !preview_hwnd.is_null() {
        apply_solid_rounded_chrome(preview_hwnd, dark);
        unsafe { SetLayeredWindowAttributes(preview_hwnd, 0, 0, LWA_ALPHA) };
        let pe = unsafe {
            CreateWindowExW(
                0,
                crate::rich_edit::window_class(),
                w!(""),
                WS_CHILD
                    | WS_VISIBLE
                    | ES_MULTILINE as u32
                    | ES_NOHIDESEL as u32
                    | ES_AUTOVSCROLL as u32,
                scale(10),
                scale(8),
                scale(PREVIEW_WIDTH_DIP - 20),
                scale(64),
                preview_hwnd,
                PREVIEW_EDIT_ID as _,
                hinstance,
                null_mut(),
            )
        };
        if !pe.is_null() {
            crate::rich_edit::configure(pe, palette.bg, palette.fg, fonts.search);
            if !crate::rich_edit::is_available() {
                unsafe {
                    SendMessageW(pe, 0x1501, 1, w!("Clip preview") as LPARAM);
                }
            }
        }
        pe
    } else {
        null_mut()
    };
    let preview_find_hwnd = if !preview_hwnd.is_null() {
        let fh = unsafe {
            CreateWindowExW(
                0,
                crate::rich_edit::window_class(),
                w!(""),
                WS_CHILD | WS_TABSTOP | ES_AUTOHSCROLL as u32,
                0,
                0,
                scale(120),
                scale(20),
                preview_hwnd,
                PREVIEW_FIND_ID as _,
                hinstance,
                null_mut(),
            )
        };
        if !fh.is_null() {
            crate::rich_edit::configure(fh, Palette::field_bg(dark), palette.fg, fonts.small);
        }
        fh
    } else {
        null_mut()
    };
    let preview_replace_hwnd = if !preview_hwnd.is_null() {
        let rh = unsafe {
            CreateWindowExW(
                0,
                crate::rich_edit::window_class(),
                w!(""),
                WS_CHILD | WS_TABSTOP | ES_AUTOHSCROLL as u32,
                0,
                0,
                scale(120),
                scale(20),
                preview_hwnd,
                PREVIEW_REPLACE_ID as _,
                hinstance,
                null_mut(),
            )
        };
        if !rh.is_null() {
            crate::rich_edit::configure(rh, Palette::field_bg(dark), palette.fg, fonts.small);
        }
        rh
    } else {
        null_mut()
    };
    let preview_bg_brush = unsafe { CreateSolidBrush(rgb_to_colorref(palette.bg)) };
    let field_bg = Palette::field_bg(dark);
    let subview_field_brush = unsafe { CreateSolidBrush(rgb_to_colorref(field_bg)) };

    let (qr_probe_tx, qr_probe_rx) = mpsc::channel();
    let (link_preview_tx, link_preview_rx) = mpsc::channel();
    let ctx = Box::new(RefCell::new(WindowCtx {
        hwnd,
        edit_hwnd,
        preview_hwnd,
        preview_edit_hwnd,
        preview_find_hwnd,
        preview_replace_hwnd,
        inline_find: InlineFindState::default(),
        inline_find_hits: RefCell::new(Vec::new()),
        sel_bar: None,
        preview_bg_brush,
        subview_field_brush,
        preview_clip_id: None,
        preview_text: String::new(),
        preview_sel_chars: 0,
        preview_selections: HashMap::new(),
        preview_dirty: false,
        preview_thumb: None,
        preview_anim: None,
        preview_anim_frame: 0,
        preview_font: None,
        preview_media: None,
        preview_3d: None,
        preview_rich: None,
        preview_render_mode: load_preview_render_mode_pref(),
        preview_pinned: initial_dual_pane,
        preview_sensitive_item: false,
        preview_sensitive_reveal: None,
        preview_is_file_list: false,
        preview_file_raw: String::new(),
        preview_cloud_load_allowed: None,
        preview_oversized: false,
        preview_undo_backup: None,
        preview_table_fmt: crate::preview_cards::TableConvertFmt::Markdown,
        preview_table_transposed: false,
        preview_table_sort: None,
        preview_url_disabled_params: Vec::new(),
        preview_img_palette: None,
        preview_can_trim: None,
        trim_preview: None,
        preview_regex_test: None,
        preview_copied_key: None,
        preview_note: None,
        preview_card_hits: RefCell::new(Vec::new()),
        preview_scroll_px: 0,
        preview_max_scroll_px: std::cell::Cell::new(0),
        preview_width_dip: initial_preview_width_dip,
        preview_dock_side: crate::popup_layout::PreviewDockSide::Right,
        preview_max_width_px: 1200,
        preview_anchor_row_y: (0, 0),
        preview_work_rc: RECT {
            left: 0,
            top: 0,
            right: 1920,
            bottom: 1080,
        },
        preview_resize_hovered: false,
        command_result: None,
        autocomplete: None,
        autocomplete_idx: 0,
        autocomplete_rects: std::cell::RefCell::new(Vec::new()),
        autocomplete_bounds: std::cell::Cell::new(RECT {
            left: 0,
            top: 0,
            right: 0,
            bottom: 0,
        }),
        last_used_triggers: load_last_used_triggers(),
        scratchpad_active: false,
        scratchpad_text: String::new(),
        quick_edit_active: false,
        rendered_inline_edit: false,
        hover_more_target: None,
        hash_matches: HashMap::new(),
        redact_mode: false,
        ocr_overlay: None,
        ocr_engine_default: "auto".to_owned(),
        redact_dragging: false,
        redact_drag_start: (0, 0),
        redact_drag_cur: (0, 0),
        redact_box_count: 0,
        redact_bgra: None,
        preview_img_rect: std::cell::Cell::new(RECT {
            left: 0,
            top: 0,
            right: 0,
            bottom: 0,
        }),
        local_tz_offset_mins: query_local_tz_offset_mins().0,
        local_tz_label: query_local_tz_offset_mins().1,
        row_thumbs: HashMap::new(),
        row_thumbs_order: Vec::new(),
        row_thumbs_bytes: 0,
        onboarding_completed: initial_onboarding_completed,
        preview_alpha: 0,
        preview_target_alpha: 0,
        scroll_px: 0.0,
        scroll_target_px: 0.0,
        category_scroll_px: 0,
        highlight_session_id: None,
        highlight_ticks: 0,
        fonts,
        app_icons: AppIconCache::new(scale(14)),
        icons_ready: false,
        dpi,
        ui_scale_pct,
        top_session_ids: initial_top_sessions,
        top_template_ids: initial_top_templates,
        hide_from_capture: initial_hide_from_capture,
        auto_blur_calls: initial_auto_blur_calls,
        dark,
        palette,
        acrylic_active,
        caret_visible: true,
        ctrl_held: false,
        mini_btn_hovered: false,
        settings_hovered: false,
        close_btn_hovered: false,
        tracking_mouse: false,
        tracking_preview_mouse: false,
        in_menu: false,
        drag_origin: None,
        search_drag_origin: None,
        cat_drag_origin: None,
        drag_consumed_click: false,
        target_hwnd: prior_hwnd as usize as u64,
        target_pid: prior_pid,
        target_exe: query_process_basename(prior_pid),
        target_is_terminal: query_process_basename(prior_pid)
            .is_some_and(|exe| is_terminal_exe(&exe)),
        observed_sequence,
        instance_key: instance_key.to_owned(),
        smoke_exit,
        target_frecency: load_target_frecency(),
        smart_chip_cache: RefCell::new(HashMap::new()),
        qr_probe_cache: RefCell::new(HashMap::new()),
        qr_probing: RefCell::new(std::collections::HashSet::new()),
        qr_probe_tx,
        qr_probe_rx,
        preview_chips: clipvaz_core::smart_chips::ClipSmartChips::default(),
        recommended_chip_rects: RefCell::new(Vec::new()),
        queue_res_rects: RefCell::new([RECT::default(); 4]),
        queue_res_op_seq: 0,
        row_chip_rects: RefCell::new(Vec::new()),
        drawer_chip_rects: RefCell::new(Vec::new()),
        color_inspector_hits: RefCell::new(Vec::new()),
        color_slider_rects: RefCell::new(Vec::new()),
        link_card_hits: RefCell::new(Vec::new()),
        link_preview_cache: HashMap::new(),
        link_preview_tx,
        link_preview_rx,
        pending_link_urls: RefCell::new(Vec::new()),
        link_fetches_in_flight: 0,
        threat_feeds: clipvaz_ui_data_dir()
            .map(|d| crate::link_preview::load_threat_feed_cache(&d))
            .unwrap_or_default(),
        threat_feed_rx: None,
        view_stack: crate::view_router::ViewStack::new(),
        subview_hits: RefCell::new(Vec::new()),
        subview_title_hwnd,
        subview_body_hwnd,
        subview_title_host,
        subview_body_host,
        subview_title_rc: None,
        subview_body_rc: None,
        mention_popup,
        settings_cache: SettingsViewCache::default(),
        settings_scroll_px: 0,
        settings_max_scroll_px: std::cell::Cell::new(0),
        legal_scroll_px: 0,
        legal_max_scroll_px: std::cell::Cell::new(0),
        color_compare_rgb: None,
        color_harmony_scheme: crate::preview_cards::HarmonyScheme::default(),
        unit_ctx: clipvaz_core::unit_engine::UnitContext::default(),
        active_convert: None,
        next_convert_job_id: 1,
        last_convert_kind: HashMap::new(),
        preview_media_meta_cache: RefCell::new(HashMap::new()),
        main_canvas: RefCell::new(None),
        preview_canvas: RefCell::new(None),
        workspaces: Vec::new(),
        active_workspace_id: clipvaz_core::workspace::DEFAULT_WORKSPACE_ID.to_owned(),
        presentation: clipvaz_protocol::WirePresentationState::default(),
        ws_pill_rect: std::cell::Cell::new(None),
        ffmpeg_available: None,
        ffmpeg_installing: false,
        ffmpeg_install_pct: 0,
        ffmpeg_install_verifying: false,
        color_compare_swapped: false,
        color_edit_clip_id: None,
        color_edit_rgb: None,
        color_edit_hsl: None,
        color_slider_dragging: None,
        active_translate_job: None,
        translate_spinner_tick: 0,
        last_translate_lang: clipvaz_core::translation::DEFAULT_TARGET_LANG.to_owned(),
        ai_settings: crate::ai_client::AiSettings::default(),
        translation_card: None,
        addon_install: None,
        bg_op_tracker: BgOpTracker::default(),
        bg_op: None,
        bg_spinner_tick: 0,
        placeholder_anim: PlaceholderAnimator::default(),
        finance_region: load_finance_region(),
        fx_cache: load_fx_cache(),
        fx_fetch_rx: None,
        auto_reconnect_ticks: 0,
        client: None,
        state: PopupState {
            sort_most_used: initial_sort_most_used,
            ..PopupState::default()
        },
    }));
    ctx.borrow_mut().reconnect_and_refresh();
    let item_count = ctx.borrow().state.items.len();

    let raw_ctx = Box::into_raw(ctx);
    unsafe {
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, raw_ctx as isize);
        if !preview_hwnd.is_null() {
            SetWindowLongPtrW(preview_hwnd, GWLP_USERDATA, raw_ctx as isize);
            let bar = {
                let c = (&*raw_ctx).borrow();
                crate::selection_bar::SelectionBarHost::new(
                    preview_hwnd,
                    raw_ctx,
                    c.dark,
                    c.dpi,
                    c.palette,
                )
            };
            (&*raw_ctx).borrow_mut().sel_bar = Some(bar);
        }
        if launch_mode == PopupLaunchMode::Settings {
            (&*raw_ctx)
                .borrow_mut()
                .push_route(crate::view_router::Route::Settings);
        } else if launch_mode == PopupLaunchMode::FixShortcut {
            let mut c = (&*raw_ctx).borrow_mut();
            c.push_route(crate::view_router::Route::Settings);
            c.settings_scroll_px = 0;
            c.state.notice = Some("Choose a non-conflicting Open Shortcut below.".to_owned());
        } else if launch_mode == PopupLaunchMode::PrivacyBlur {
            (&*raw_ctx).borrow_mut().state.privacy_blur = true;
        } else if launch_mode == PopupLaunchMode::PasteStatus {
            (&*raw_ctx).borrow_mut().state.notice = Some(
                "Last paste status unknown — check target app and paste manually if needed (AC-07.8)."
                    .to_owned(),
            );
        }
        // DWM cloak -> ShowWindow -> UpdateWindow -> DwmFlush -> uncloak ensures DWM
        // has composed our dark painted frame BEFORE the window becomes visible (zero white flash).
        set_dwm_cloak(hwnd, true);
        let show_cmd = if launch_mode == PopupLaunchMode::PasteStatus {
            windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNA
        } else {
            SW_SHOW
        };
        ShowWindow(hwnd, show_cmd);
        windows_sys::Win32::UI::Shell::DragAcceptFiles(hwnd, 1);
        InvalidateRect(hwnd, null_mut(), 0);
        UpdateWindow(hwnd);
        let _ = DwmFlush();
        set_dwm_cloak(hwnd, false);
        if !smoke_exit {
            SetTimer(hwnd, CARET_TIMER_ID, 530, None);
            SetTimer(hwnd, PLACEHOLDER_CYCLE_TIMER_ID, PLACEHOLDER_CYCLE_MS, None);
            // Defer real .exe icon resolution by 1 frame so first paint meets NFR-01 <= 100 ms.
            SetTimer(hwnd, LOAD_ICONS_TIMER_ID, 16, None);
            if launch_mode != PopupLaunchMode::PasteStatus {
                SetForegroundWindow(hwnd);
                // Keep focus on the list by default; press Space (or /) to focus search.
                SetFocus(hwnd);
            }
            let reveal_preview = (&*raw_ctx).borrow_mut().sync_pinned_preview();
            if let Some(phwnd) = reveal_preview {
                UpdateWindow(phwnd);
                let _ = DwmFlush();
                set_dwm_cloak(phwnd, false);
            }
        }
    }
    if smoke_exit {
        unsafe { PostMessageW(hwnd, WM_CLOSE, 0, 0) };
    }

    let mut msg = MSG::default();
    while unsafe { GetMessageW(&mut msg, null_mut(), 0, 0) } > 0 {
        if msg.message == WM_KEYDOWN {
            let vk = msg.wParam as u16;
            if vk == VK_CONTROL {
                let held = unsafe { GetKeyState(i32::from(VK_CONTROL)) } < 0;
                let ptr =
                    unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *const RefCell<WindowCtx>;
                if !ptr.is_null()
                    && let Ok(mut ctx) = unsafe { &*ptr }.try_borrow_mut()
                    && ctx.ctrl_held != held
                {
                    ctx.ctrl_held = held;
                    ctx.invalidate();
                }
            }
            // Atomic 1-keypress deletion of inline `{{var}}` chips in TemplateEditor body.
            if vk == windows_sys::Win32::UI::Input::KeyboardAndMouse::VK_BACK
                || vk == windows_sys::Win32::UI::Input::KeyboardAndMouse::VK_DELETE
            {
                let ptr =
                    unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *const RefCell<WindowCtx>;
                if !ptr.is_null()
                    && let Ok(mut ctx) = unsafe { &*ptr }.try_borrow_mut()
                    && !ctx.subview_body_hwnd.is_null()
                    && msg.hwnd == ctx.subview_body_hwnd
                    && matches!(
                        ctx.view_stack.current(),
                        crate::view_router::Route::TemplateEditor(_)
                    )
                {
                    let (sel_a, sel_b) = crate::rich_edit::get_selection(ctx.subview_body_hwnd);
                    if sel_a == sel_b {
                        let cur = read_window_text(ctx.subview_body_hwnd).replace("\r\n", "\n");
                        let is_bs = vk == windows_sys::Win32::UI::Input::KeyboardAndMouse::VK_BACK;
                        if let Some((cs, ce)) =
                            crate::rich_edit::atomic_chip_delete_range(&cur, sel_a, is_bs)
                        {
                            crate::rich_edit::replace_range(ctx.subview_body_hwnd, cs, ce, "");
                            let updated =
                                read_window_text(ctx.subview_body_hwnd).replace("\r\n", "\n");
                            let dark = ctx.dark;
                            let fg = ctx.palette.fg;
                            let accent = ctx.palette.accent;
                            crate::rich_edit::apply_template_chip_colors(
                                ctx.subview_body_hwnd,
                                &updated,
                                dark,
                                Palette::field_bg(dark),
                                fg,
                                accent,
                            );
                            if let crate::view_router::Route::TemplateEditor(tf) =
                                ctx.view_stack.current_mut()
                            {
                                tf.body = updated;
                                tf.error = None;
                            }
                            ctx.invalidate();
                            continue;
                        }
                    }
                }
            }
        } else if msg.message == WM_KEYUP {
            let vk = msg.wParam as u16;
            if vk == VK_CONTROL {
                let held = unsafe { GetKeyState(i32::from(VK_CONTROL)) } < 0;
                let ptr =
                    unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *const RefCell<WindowCtx>;
                if !ptr.is_null()
                    && let Ok(mut ctx) = unsafe { &*ptr }.try_borrow_mut()
                    && ctx.ctrl_held != held
                {
                    ctx.ctrl_held = held;
                    ctx.invalidate();
                }
            }
        }
        if msg.message == WM_MOUSEWHEEL
            && !preview_edit_hwnd.is_null()
            && msg.hwnd == preview_edit_hwnd
        {
            let delta = ((msg.wParam >> 16) & 0xFFFF) as i16 as i32;
            let lines = if delta > 0 {
                -(delta / 120).max(1) * 3
            } else if delta < 0 {
                ((-delta) / 120).max(1) * 3
            } else {
                0
            };
            if lines != 0 {
                unsafe {
                    SendMessageW(
                        preview_edit_hwnd,
                        0x00B6, /* EM_LINESCROLL */
                        0,
                        lines as LPARAM,
                    )
                };
            }
            continue;
        }
        if msg.message == WM_KEYDOWN
            && (!preview_edit_hwnd.is_null()
                && (msg.hwnd == preview_edit_hwnd
                    || (!preview_find_hwnd.is_null() && msg.hwnd == preview_find_hwnd)
                    || (!preview_replace_hwnd.is_null() && msg.hwnd == preview_replace_hwnd)))
        {
            let is_repeat = (msg.lParam & (1 << 30)) != 0;
            let vk = msg.wParam as u16;
            let ctrl_down = unsafe { GetKeyState(i32::from(VK_CONTROL)) } < 0;
            let shift_down = unsafe { GetKeyState(i32::from(VK_SHIFT)) } < 0;
            let in_find = !preview_find_hwnd.is_null() && msg.hwnd == preview_find_hwnd;
            let in_replace = !preview_replace_hwnd.is_null() && msg.hwnd == preview_replace_hwnd;
            // Ctrl+F (Find) / Ctrl+H (Find & Replace) inside Preview Panel
            if ctrl_down && (vk == 0x46 || vk == 0x48) && !is_repeat {
                let ptr =
                    unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *const RefCell<WindowCtx>;
                if !ptr.is_null()
                    && let Ok(mut c) = unsafe { &*ptr }.try_borrow_mut()
                {
                    c.open_inline_find(vk == 0x48);
                }
                continue;
            }
            if in_find || in_replace {
                let ptr =
                    unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *const RefCell<WindowCtx>;
                if vk == VK_ESCAPE && !is_repeat {
                    if !ptr.is_null()
                        && let Ok(mut c) = unsafe { &*ptr }.try_borrow_mut()
                    {
                        c.close_inline_find(true);
                    }
                    continue;
                }
                if vk == VK_TAB && !is_repeat {
                    if !ptr.is_null()
                        && let Ok(c) = unsafe { &*ptr }.try_borrow()
                        && c.inline_find.show_replace
                    {
                        let target = if in_find {
                            c.preview_replace_hwnd
                        } else {
                            c.preview_find_hwnd
                        };
                        if !target.is_null() {
                            unsafe { SetFocus(target) };
                        }
                    }
                    continue;
                }
                if (vk == VK_RETURN || vk == 0x72/* VK_F3 */) && !is_repeat {
                    if !ptr.is_null()
                        && let Ok(mut c) = unsafe { &*ptr }.try_borrow_mut()
                    {
                        if in_replace && vk == VK_RETURN && !shift_down {
                            c.apply_inline_replace_one();
                        } else {
                            c.step_inline_find(if shift_down { -1 } else { 1 });
                        }
                    }
                    continue;
                }
            }
        }
        if msg.message == WM_KEYDOWN
            && !preview_edit_hwnd.is_null()
            && msg.hwnd == preview_edit_hwnd
        {
            let is_repeat = (msg.lParam & (1 << 30)) != 0;
            let vk = msg.wParam as u16;
            if vk == VK_ESCAPE && !is_repeat {
                let ptr =
                    unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *const RefCell<WindowCtx>;
                let cancelled_qe = if !ptr.is_null()
                    && let Ok(mut c) = unsafe { &*ptr }.try_borrow_mut()
                    && (c.quick_edit_active || c.rendered_inline_edit)
                {
                    let was_rendered = c.rendered_inline_edit;
                    c.quick_edit_active = false;
                    c.rendered_inline_edit = false;
                    c.preview_dirty = false;
                    c.state.notice = None;
                    if was_rendered && c.preview_render_mode && c.preview_rich.is_some() {
                        unsafe {
                            ShowWindow(c.preview_edit_hwnd, SW_HIDE);
                            InvalidateRect(c.preview_hwnd, null_mut(), 0);
                        }
                    }
                    c.invalidate();
                    true
                } else {
                    false
                };
                if cancelled_qe {
                    unsafe { SetFocus(hwnd) };
                } else {
                    unsafe { PostMessageW(hwnd, WM_CLOSE, 0, 0) };
                }
                continue;
            }
            if (vk == VK_RETURN || vk == VK_SPACE) && !is_repeat {
                let shift_down = unsafe { GetKeyState(i32::from(VK_SHIFT)) } < 0;
                let ctrl_down = unsafe { GetKeyState(i32::from(VK_CONTROL)) } < 0;
                let ptr =
                    unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *const RefCell<WindowCtx>;
                if !ptr.is_null() {
                    let cell = unsafe { &*ptr };
                    let is_qe = cell.try_borrow().is_ok_and(|c| c.quick_edit_active);
                    if is_qe && vk == VK_RETURN && !shift_down {
                        let edited = read_window_text(preview_edit_hwnd).replace("\r\n", "\n");
                        if let Ok(mut c) = cell.try_borrow_mut() {
                            if ctrl_down {
                                c.save_preview_edit();
                            }
                            c.quick_edit_active = false;
                            c.preview_dirty = false;
                            c.state.notice = None;
                        }
                        if !edited.is_empty() {
                            paste_text_reentrant_safe(cell, edited);
                        }
                        continue;
                    }
                    let is_dirty = cell.try_borrow().is_ok_and(|c| c.preview_dirty);
                    if is_dirty {
                        // In dirty edit mode: Enter (without Shift) saves changes to clipboard DB;
                        // Space and Shift+Enter type normally!
                        if vk == VK_RETURN && !shift_down {
                            if let Ok(mut c) = cell.try_borrow_mut() {
                                c.save_preview_edit();
                            }
                            continue;
                        }
                    } else {
                        let full = read_window_text(preview_edit_hwnd);
                        let wide: Vec<u16> = OsStr::new(&full).encode_wide().collect();
                        let (sel_start, sel_end) =
                            read_edit_selection(preview_edit_hwnd, wide.len());
                        if sel_start < sel_end {
                            let chosen = String::from_utf16_lossy(&wide[sel_start..sel_end])
                                .replace("\r\n", "\n");
                            if !chosen.is_empty() {
                                paste_text_reentrant_safe(cell, chosen);
                                continue;
                            }
                        } else if vk == VK_RETURN
                            && !shift_down
                            && let Some(id) = cell.try_borrow().ok().and_then(|c| c.state.hover_id)
                        {
                            paste_clip_reentrant_safe(cell, id);
                            continue;
                        }
                    }
                }
            }
        }
        if msg.message == windows_sys::Win32::UI::WindowsAndMessaging::WM_SYSKEYDOWN {
            let vk = msg.wParam as u16;
            // Alt+Left: Back navigation in Single-Window ViewStack
            if vk == 0x25 {
                let ptr =
                    unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *const RefCell<WindowCtx>;
                if !ptr.is_null()
                    && let Ok(mut ctx) = unsafe { &*ptr }.try_borrow_mut()
                    && ctx.pop_route()
                {
                    continue;
                }
            }
            // Keyboard-only Vim/ergonomic navigation: Alt+J (down) / Alt+K (up)
            if vk == 0x4A || vk == 0x4B {
                let mapped = if vk == 0x4A { VK_DOWN } else { VK_UP };
                unsafe { SendMessageW(hwnd, WM_KEYDOWN, usize::from(mapped), 0) };
                continue;
            }
            // Alt+C / Alt+R: toggle Match Case / Regex while inline Find & Replace is active.
            if (vk == 0x43 || vk == 0x52)
                && ((!preview_find_hwnd.is_null() && msg.hwnd == preview_find_hwnd)
                    || (!preview_replace_hwnd.is_null() && msg.hwnd == preview_replace_hwnd)
                    || (!preview_edit_hwnd.is_null() && msg.hwnd == preview_edit_hwnd))
            {
                let ptr =
                    unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *const RefCell<WindowCtx>;
                if !ptr.is_null()
                    && let Ok(mut ctx) = unsafe { &*ptr }.try_borrow_mut()
                    && ctx.inline_find.open
                {
                    if vk == 0x43 {
                        ctx.inline_find.case_sensitive = !ctx.inline_find.case_sensitive;
                    } else {
                        ctx.inline_find.use_regex = !ctx.inline_find.use_regex;
                    }
                    ctx.recompute_inline_find(true);
                    if !ctx.preview_hwnd.is_null() {
                        unsafe { InvalidateRect(ctx.preview_hwnd, null_mut(), 0) };
                    }
                    continue;
                }
            }
            // Alt+W: cycle active Workspace context profile (when >1 workspace exists)
            if vk == 0x57 {
                let ptr =
                    unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *const RefCell<WindowCtx>;
                if !ptr.is_null()
                    && let Ok(mut ctx) = unsafe { &*ptr }.try_borrow_mut()
                    && ctx.workspaces.len() > 1
                {
                    ctx.cycle_workspace();
                    continue;
                }
            }
        }
        // Keyboard handling inside in-window SubView / Overlay child EDIT controls
        if msg.message == WM_KEYDOWN
            && ((!subview_title_hwnd.is_null() && msg.hwnd == subview_title_hwnd)
                || (!subview_body_hwnd.is_null() && msg.hwnd == subview_body_hwnd))
        {
            let is_repeat = (msg.lParam & (1 << 30)) != 0;
            let vk = msg.wParam as u16;
            let ctrl_down = unsafe { GetKeyState(i32::from(VK_CONTROL)) } < 0;
            // Navigate / accept / dismiss the floating `@mention` popup inside TemplateEditor body.
            if !subview_body_hwnd.is_null() && msg.hwnd == subview_body_hwnd {
                let ptr =
                    unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *const RefCell<WindowCtx>;
                if !ptr.is_null() {
                    let mention_open = unsafe { &*ptr }
                        .try_borrow()
                        .ok()
                        .is_some_and(|c| c.mention_popup.as_ref().is_some_and(|m| m.is_visible()));
                    if mention_open {
                        match vk {
                            VK_UP | VK_DOWN => {
                                if let Ok(mut ctx) = unsafe { &*ptr }.try_borrow_mut()
                                    && let Some(ref mut mp) = ctx.mention_popup
                                {
                                    mp.move_selection(if vk == VK_UP { -1 } else { 1 });
                                }
                                continue;
                            }
                            VK_RETURN | VK_TAB if !is_repeat && !ctrl_down => {
                                if let Ok(mut ctx) = unsafe { &*ptr }.try_borrow_mut() {
                                    let sel = ctx
                                        .mention_popup
                                        .as_ref()
                                        .and_then(|mp| mp.selected_token());
                                    if let Some((s, e, tok)) = sel {
                                        ctx.apply_mention_token(s, e, &tok);
                                    }
                                }
                                continue;
                            }
                            VK_ESCAPE if !is_repeat => {
                                if let Ok(mut ctx) = unsafe { &*ptr }.try_borrow_mut()
                                    && let Some(ref mut mp) = ctx.mention_popup
                                {
                                    mp.hide();
                                }
                                continue;
                            }
                            _ => {}
                        }
                    }
                }
            }
            if vk == VK_ESCAPE && !is_repeat {
                let ptr =
                    unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *const RefCell<WindowCtx>;
                if !ptr.is_null()
                    && let Ok(mut ctx) = unsafe { &*ptr }.try_borrow_mut()
                {
                    let _ = ctx.handle_subview_escape();
                }
                continue;
            }
            if vk == VK_TAB
                && !is_repeat
                && !subview_title_hwnd.is_null()
                && !subview_body_hwnd.is_null()
                && unsafe { IsWindowVisible(subview_body_hwnd) } != 0
            {
                let target = if msg.hwnd == subview_title_hwnd {
                    subview_body_hwnd
                } else {
                    subview_title_hwnd
                };
                unsafe { SetFocus(target) };
                continue;
            }
            if vk == VK_RETURN && !is_repeat && (ctrl_down || msg.hwnd == subview_title_hwnd) {
                let ptr =
                    unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *const RefCell<WindowCtx>;
                if !ptr.is_null() {
                    let cell = unsafe { &*ptr };
                    let submit_hit = cell.try_borrow().ok().and_then(|ctx| {
                        crate::subview_ui::primary_submit_hit(
                            ctx.view_stack.overlay(),
                            ctx.view_stack.current(),
                            ctrl_down,
                        )
                    });
                    if let Some(hit) = submit_hit {
                        crate::popup_menus::execute_subview_hit_reentrant_safe(cell, hit);
                        continue;
                    }
                }
            }
            if vk == 0x53 /* 'S' */ && ctrl_down && !is_repeat {
                let ptr =
                    unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *const RefCell<WindowCtx>;
                if !ptr.is_null() {
                    let cell = unsafe { &*ptr };
                    let is_ocr = cell.try_borrow().is_ok_and(|ctx| {
                        matches!(
                            ctx.view_stack.current(),
                            crate::view_router::Route::OcrView(_)
                        )
                    });
                    if is_ocr {
                        crate::popup_menus::execute_subview_hit_reentrant_safe(
                            cell,
                            crate::subview_ui::SubViewHit::OcrSaveAsClip,
                        );
                        continue;
                    }
                }
            }
        }
        if msg.message == WM_KEYDOWN && !edit_hwnd.is_null() && msg.hwnd == edit_hwnd {
            let is_repeat = (msg.lParam & (1 << 30)) != 0;
            let vk = msg.wParam as u16;
            let ctrl_down = unsafe { GetKeyState(i32::from(VK_CONTROL)) } < 0;
            match vk {
                0x31..=0x39 if ctrl_down && !is_repeat => {
                    unsafe { SendMessageW(hwnd, WM_KEYDOWN, msg.wParam, msg.lParam) };
                    continue;
                }
                VK_ESCAPE if !is_repeat => {
                    let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) }
                        as *const RefCell<WindowCtx>;
                    let handled_esc = if !ptr.is_null()
                        && let Ok(mut ctx) = unsafe { &*ptr }.try_borrow_mut()
                    {
                        if ctx.autocomplete.is_some() {
                            ctx.dismiss_autocomplete();
                            true
                        } else if !ctx.state.query.is_empty() {
                            ctx.state.query.clear();
                            let empty = [0u16];
                            unsafe { SetWindowTextW(edit_hwnd, empty.as_ptr()) };
                            ctx.refresh_query();
                            ctx.invalidate();
                            true
                        } else {
                            false
                        }
                    } else {
                        false
                    };
                    if !handled_esc {
                        unsafe { PostMessageW(hwnd, WM_CLOSE, 0, 0) };
                    }
                    continue;
                }
                VK_F5 if !is_repeat => {
                    unsafe { SendMessageW(hwnd, WM_KEYDOWN, msg.wParam, msg.lParam) };
                    continue;
                }
                VK_UP | VK_DOWN => {
                    // Command-palette flow: arrows navigate popover first, then list!
                    unsafe { SendMessageW(hwnd, WM_KEYDOWN, msg.wParam, msg.lParam) };
                    continue;
                }
                VK_TAB if !is_repeat => {
                    let has_ac = {
                        let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) }
                            as *const RefCell<WindowCtx>;
                        !ptr.is_null()
                            && unsafe { &*ptr }
                                .try_borrow()
                                .is_ok_and(|c| c.autocomplete.is_some())
                    };
                    if has_ac {
                        unsafe { SendMessageW(hwnd, WM_KEYDOWN, msg.wParam, msg.lParam) };
                        continue;
                    }
                    let current = read_window_text(edit_hwnd);
                    if let Some(completed) = apply_at_completion(&current) {
                        let wtext: Vec<u16> = OsStr::new(&completed)
                            .encode_wide()
                            .chain(std::iter::once(0))
                            .collect();
                        let end_pos = wtext.len().saturating_sub(1);
                        unsafe {
                            SetWindowTextW(edit_hwnd, wtext.as_ptr());
                            SendMessageW(edit_hwnd, EM_SETSEL, end_pos, end_pos as LPARAM);
                        }
                        continue;
                    }
                }
                VK_RETURN if !is_repeat => {
                    // Direct Enter pastes the selected clip immediately from search or list!
                    unsafe { SendMessageW(hwnd, WM_KEYDOWN, msg.wParam, msg.lParam) };
                    continue;
                }
                _ => {}
            }
        }
        unsafe {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        if (msg.message == WM_KEYUP || msg.message == WM_KEYDOWN)
            && !edit_hwnd.is_null()
            && msg.hwnd == edit_hwnd
        {
            unsafe { InvalidateRect(hwnd, null_mut(), 0) };
        }
        if !subview_body_hwnd.is_null()
            && msg.hwnd == subview_body_hwnd
            && matches!(msg.message, WM_KEYUP | WM_LBUTTONUP | WM_LBUTTONDBLCLK)
        {
            let ptr =
                unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *const RefCell<WindowCtx>;
            if !ptr.is_null()
                && let Ok(mut ctx) = unsafe { &*ptr }.try_borrow_mut()
                && matches!(
                    ctx.view_stack.current(),
                    crate::view_router::Route::TemplateEditor(_)
                )
            {
                ctx.sync_template_mention_popup();
            }
        }
        if !preview_edit_hwnd.is_null()
            && msg.hwnd == preview_edit_hwnd
            && matches!(
                msg.message,
                WM_LBUTTONUP | WM_LBUTTONDBLCLK | WM_KEYUP | WM_MOUSEMOVE
            )
            && (msg.message != WM_MOUSEMOVE || (msg.wParam & 0x0001) != 0)
        {
            let ptr =
                unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *const RefCell<WindowCtx>;
            if !ptr.is_null()
                && let Ok(mut ctx) = unsafe { &*ptr }.try_borrow_mut()
            {
                let len = unsafe { GetWindowTextLengthW(preview_edit_hwnd) }.max(0) as usize;
                let (s, e) = read_edit_selection(preview_edit_hwnd, len);
                let sel_chars = e.saturating_sub(s);
                if let Some(cid) = ctx.preview_clip_id {
                    if sel_chars > 0 {
                        ctx.preview_selections.insert(cid, (s, e));
                    } else {
                        ctx.preview_selections.remove(&cid);
                    }
                }
                if ctx.preview_sel_chars != sel_chars {
                    ctx.preview_sel_chars = sel_chars;
                    ctx.invalidate();
                    unsafe { InvalidateRect(ctx.preview_hwnd, null_mut(), 0) };
                }
                if sel_chars > 0 {
                    let full_raw = read_window_text(preview_edit_hwnd);
                    let utf16: Vec<u16> = full_raw.encode_utf16().collect();
                    let s_clamped = s.min(utf16.len());
                    let e_clamped = e.min(utf16.len());
                    let sel_text = if e_clamped > s_clamped {
                        String::from_utf16_lossy(&utf16[s_clamped..e_clamped]).replace("\r\n", "\n")
                    } else {
                        String::new()
                    };
                    let clip_id = ctx.preview_clip_id.unwrap_or(0);
                    let clip_sens = ctx
                        .state
                        .items
                        .iter()
                        .find(|i| i.id == clip_id)
                        .is_some_and(|i| i.is_sensitive);
                    let palette = ctx.palette;
                    if let Some(ref mut bar) = ctx.sel_bar {
                        bar.sync(
                            preview_edit_hwnd,
                            clip_id,
                            (s_clamped, e_clamped),
                            &sel_text,
                            clip_sens,
                            palette,
                        );
                    }
                } else if let Some(ref mut bar) = ctx.sel_bar {
                    bar.hide();
                }
            }
        }
    }

    unsafe {
        let boxed = Box::from_raw(raw_ctx);
        if let Some(ref mut bar) = boxed.borrow_mut().sel_bar {
            bar.destroy();
        }
        drop(boxed);
    }
    Ok((acrylic_active, item_count))
}

unsafe extern "system" fn popup_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *const RefCell<WindowCtx>;
    if msg == WM_NCCALCSIZE {
        return 0;
    }
    if msg == WM_NCACTIVATE {
        return 1;
    }
    if msg == WM_NCHITTEST {
        if !ptr.is_null() {
            let cell = unsafe { &*ptr };
            if let Ok(ctx) = cell.try_borrow()
                && ctx.state.mini_mode
            {
                let mut wr = RECT::default();
                unsafe { GetWindowRect(hwnd, &mut wr) };
                let sx = (lparam & 0xFFFF) as i16 as i32;
                let sy = ((lparam >> 16) & 0xFFFF) as i16 as i32;
                let lx = sx - wr.left;
                let ly = sy - wr.top;
                let w = wr.right - wr.left;
                let h = wr.bottom - wr.top;
                let m = ctx.dip(MARGIN_DIP);
                let sec_top = ctx.dip(SECTION_TOP_DIP);
                let list_top = ctx.dip(LIST_TOP_DIP);
                let footer_top = (h - ctx.dip(FOOTER_HEIGHT_DIP)).max(list_top);
                // Keep footer workspace / Clean Mode pill clickable instead of swallowing it as HTCAPTION drag.
                if ctx
                    .ws_pill_rect
                    .get()
                    .is_some_and(|r| rect_contains(r, lx, ly))
                {
                    return HTCLIENT as LRESULT;
                }
                let tabs =
                    TabBarRects::compute(w, m, sec_top, ctx.current_effective_category(), |v| {
                        ctx.dip(v)
                    });
                let zone = mini_mode_hit_test(
                    lx,
                    ly,
                    MiniHitGeometry {
                        width: w,
                        height: h,
                        border: ctx.dip(6),
                        top_handle_h: ctx.dip(12),
                        sec_top,
                        list_top,
                        tab_track_right: tabs.track.right,
                        save_left: tabs.save.left,
                        footer_top,
                        settings_left: w,
                    },
                );
                return match zone {
                    MiniHitZone::Client => HTCLIENT,
                    MiniHitZone::Caption => HTCAPTION,
                    MiniHitZone::Left => HTLEFT,
                    MiniHitZone::Right => HTRIGHT,
                    MiniHitZone::Top => HTTOP,
                    MiniHitZone::Bottom => HTBOTTOM,
                    MiniHitZone::TopLeft => HTTOPLEFT,
                    MiniHitZone::TopRight => HTTOPRIGHT,
                    MiniHitZone::BottomLeft => HTBOTTOMLEFT,
                    MiniHitZone::BottomRight => HTBOTTOMRIGHT,
                } as LRESULT;
            }
        }
        return HTCLIENT as LRESULT;
    }
    if msg == WM_ERASEBKGND {
        return 1;
    }
    if ptr.is_null() {
        if msg == WM_DESTROY {
            unsafe { PostQuitMessage(0) };
            return 0;
        }
        return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
    }

    let cell = unsafe { &*ptr };
    match msg {
        WM_GETMINMAXINFO => {
            if let Ok(ctx) = cell.try_borrow()
                && ctx.state.mini_mode
                && lparam != 0
            {
                let mmi = unsafe { &mut *(lparam as *mut MINMAXINFO) };
                mmi.ptMinTrackSize.x = ctx.dip(260);
                mmi.ptMinTrackSize.y = ctx.dip(240);
                mmi.ptMaxTrackSize.x = ctx.dip(720);
                mmi.ptMaxTrackSize.y = ctx.dip(900);
                return 0;
            }
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
        0x0133 /* WM_CTLCOLOREDIT */ => {
            if let Ok(ctx) = cell.try_borrow() {
                let hdc = wparam as windows_sys::Win32::Graphics::Gdi::HDC;
                let ctrl = lparam as HWND;
                let is_subview_field = (!ctx.subview_title_hwnd.is_null()
                    && ctrl == ctx.subview_title_hwnd)
                    || (!ctx.subview_body_hwnd.is_null() && ctrl == ctx.subview_body_hwnd);
                let bk = if is_subview_field {
                    Palette::field_bg(ctx.dark)
                } else {
                    ctx.palette.bg
                };
                let rgb_ref = |hex: u32| -> u32 {
                    ((hex >> 16) & 0xFF) | (hex & 0xFF00) | ((hex & 0xFF) << 16)
                };
                unsafe {
                    windows_sys::Win32::Graphics::Gdi::SetTextColor(hdc, rgb_ref(ctx.palette.fg));
                    windows_sys::Win32::Graphics::Gdi::SetBkColor(hdc, rgb_ref(bk));
                }
                let brush = if is_subview_field && !ctx.subview_field_brush.is_null() {
                    ctx.subview_field_brush
                } else {
                    ctx.preview_bg_brush
                };
                if !brush.is_null() {
                    return brush as LRESULT;
                }
            }
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
        0x0003 /* WM_MOVE */ => {
            if let Ok(ctx) = cell.try_borrow() {
                ctx.reposition_subview_hosts();
            }
            0
        }
        WM_SIZE => {
            if let Ok(mut ctx) = cell.try_borrow_mut() {
                ctx.clamp_category_scroll(None);
                ctx.clamp_scroll();
                if !ctx.view_stack.is_main_list() || ctx.view_stack.has_overlay() {
                    ctx.sync_subview_controls();
                }
                ctx.invalidate();
            }
            0
        }
        // PerMonitorV2 dynamic DPI re-scaling when Mini Mode moves across 100% <-> 150% monitors.
        0x02E0 /* WM_DPICHANGED */ => {
            let new_dpi = ((wparam & 0xFFFF) as i32).max(96);
            if let Ok(mut ctx) = cell.try_borrow_mut() {
                ctx.dpi = new_dpi;
                let eff = ctx.effective_dpi();
                ctx.apply_fonts(Fonts::new(|v| (v * eff + 48) / 96));
                let suggested = lparam as *const RECT;
                if !suggested.is_null() {
                    let sr = unsafe { *suggested };
                    unsafe {
                        SetWindowPos(
                            hwnd,
                            null_mut(),
                            sr.left,
                            sr.top,
                            (sr.right - sr.left).max(200),
                            (sr.bottom - sr.top).max(200),
                            SWP_NOZORDER | SWP_NOACTIVATE,
                        );
                    }
                }
                ctx.clamp_scroll();
                if !ctx.view_stack.is_main_list() || ctx.view_stack.has_overlay() {
                    ctx.sync_subview_controls();
                }
                ctx.invalidate();
            }
            0
        }
        // Live Windows 11 Light/Dark theme & DWM Accent Color refresh (`Rememory` pattern).
        0x001A /* WM_SETTINGCHANGE */ | 0x0320 /* WM_DWMCOLORIZATIONCOLORCHANGED */ => {
            if let Ok(mut ctx) = cell.try_borrow_mut() {
                let dark = is_dark_theme();
                let mut palette = Palette::for_theme(dark);
                if let Some(accent) = read_windows_accent_rgb() {
                    palette.accent = accent;
                }
                if ctx.dark != dark
                    || ctx.palette.bg != palette.bg
                    || ctx.palette.accent != palette.accent
                {
                    ctx.apply_theme(dark, palette);
                    ctx.invalidate();
                    if !ctx.preview_hwnd.is_null() {
                        unsafe { InvalidateRect(ctx.preview_hwnd, null_mut(), 0) };
                    }
                }
            }
            0
        }
        0x0218 /* WM_POWERBROADCAST */ => {
            const PBT_APMRESUMESUSPEND: usize = 0x0007;
            const PBT_APMRESUMEAUTOMATIC: usize = 0x0012;
            if (wparam == PBT_APMRESUMEAUTOMATIC || wparam == PBT_APMRESUMESUSPEND)
                && let Ok(mut ctx) = cell.try_borrow_mut()
                && let Some(client) = ctx.client.as_mut()
            {
                let _ = client.verify_capture_listener();
            }
            1
        }
        // Re-clamp popup inside nearest monitor `rcWork` when external monitors disconnect.
        0x007E /* WM_DISPLAYCHANGE */ => {
            if let Ok(ctx) = cell.try_borrow() {
                let mut wr = RECT::default();
                if unsafe { GetWindowRect(hwnd, &mut wr) } != 0 {
                    let w = wr.right - wr.left;
                    let h = wr.bottom - wr.top;
                    let mon = unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST) };
                    let mut mi = MONITORINFO {
                        cbSize: std::mem::size_of::<MONITORINFO>() as u32,
                        ..Default::default()
                    };
                    if !mon.is_null() && unsafe { GetMonitorInfoW(mon, &mut mi) } != 0 {
                        let x = wr
                            .left
                            .clamp(mi.rcWork.left, (mi.rcWork.right - w).max(mi.rcWork.left));
                        let y = wr
                            .top
                            .clamp(mi.rcWork.top, (mi.rcWork.bottom - h).max(mi.rcWork.top));
                        unsafe {
                            SetWindowPos(
                                hwnd,
                                null_mut(),
                                x,
                                y,
                                w,
                                h,
                                SWP_NOZORDER | SWP_NOACTIVATE,
                            );
                        }
                    }
                }
                ctx.invalidate();
            }
            0
        }
        WM_TIMER => {
            if wparam == CARET_TIMER_ID {
                if let Ok(mut ctx) = cell.try_borrow_mut() {
                    ctx.caret_visible = !ctx.caret_visible;
                    ctx.invalidate();
                }
            } else if wparam == LOAD_ICONS_TIMER_ID {
                unsafe { KillTimer(hwnd, LOAD_ICONS_TIMER_ID) };
                if let Ok(mut ctx) = cell.try_borrow_mut() {
                    ctx.icons_ready = true;
                    ctx.invalidate();
                }
            } else if wparam == SCROLL_ANIM_TIMER_ID {
                if let Ok(mut ctx) = cell.try_borrow_mut() {
                    let diff = ctx.scroll_target_px - ctx.scroll_px;
                    if diff.abs() < 0.6 {
                        ctx.scroll_px = ctx.scroll_target_px;
                        unsafe { KillTimer(hwnd, SCROLL_ANIM_TIMER_ID) };
                    } else {
                        ctx.scroll_px += diff * 0.34;
                    }
                    ctx.invalidate();
                }
            } else if wparam == HIGHLIGHT_ANIM_TIMER_ID {
                if let Ok(mut ctx) = cell.try_borrow_mut() {
                    if ctx.highlight_ticks > 1 {
                        ctx.highlight_ticks -= 1;
                    } else {
                        ctx.highlight_ticks = 0;
                        ctx.highlight_session_id = None;
                        unsafe { KillTimer(hwnd, HIGHLIGHT_ANIM_TIMER_ID) };
                    }
                    ctx.invalidate();
                }
            } else if wparam == IDLE_TRIM_TIMER_ID {
                unsafe { KillTimer(hwnd, IDLE_TRIM_TIMER_ID) };
                if unsafe { IsWindowVisible(hwnd) } != 0 {
                    return 0;
                }
                if let Ok(mut ctx) = cell.try_borrow_mut() {
                    if let Some(client) = ctx.client.as_mut() {
                        let _ = client.trim_memory();
                    }
                    ctx.clear_row_thumbs();
                    ctx.row_thumbs.shrink_to_fit();
                    ctx.row_thumbs_order.shrink_to_fit();
                }
                unsafe {
                    let _ = SetProcessWorkingSetSizeEx(GetCurrentProcess(), usize::MAX, usize::MAX, 0);
                    SetTimer(hwnd, IDLE_EXIT_TIMER_ID, IDLE_EXIT_AFTER_TRIM_MS, None);
                }
            } else if wparam == IDLE_EXIT_TIMER_ID {
                unsafe { KillTimer(hwnd, IDLE_EXIT_TIMER_ID) };
                let visible = unsafe { IsWindowVisible(hwnd) } != 0;
                let (safe_to_exit, preview_hwnd) = {
                    let Ok(mut ctx) = cell.try_borrow_mut() else {
                        return 0;
                    };
                    if !ctx.can_exit_on_idle(visible) {
                        (false, null_mut())
                    } else {
                        if let Some(client) = ctx.client.as_mut() {
                            let _ = client.trim_memory();
                        }
                        (true, ctx.preview_hwnd)
                    }
                };
                if safe_to_exit {
                    unsafe {
                        if !preview_hwnd.is_null() {
                            SetWindowLongPtrW(preview_hwnd, GWLP_USERDATA, 0);
                            DestroyWindow(preview_hwnd);
                        }
                        SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                        DestroyWindow(hwnd);
                    }
                }
            } else if wparam == SEARCH_DEBOUNCE_TIMER_ID {
                unsafe { KillTimer(hwnd, SEARCH_DEBOUNCE_TIMER_ID) };
                if let Ok(mut ctx) = cell.try_borrow_mut() {
                    if ctx.client.is_none() {
                        ctx.reconnect_and_refresh();
                    } else {
                        ctx.refresh_query();
                    }
                    ctx.invalidate();
                }
            } else if wparam == TRANSLATE_POLL_TIMER_ID {
                if let Ok(mut ctx) = cell.try_borrow_mut() {
                    if let Some(job_id) = ctx.active_translate_job {
                        let polled = ctx
                            .client
                            .as_mut()
                            .and_then(|c| c.poll_translate_job(job_id).ok());
                        match polled {
                            Some(job)
                                if job.phase == clipvaz_protocol::TranslationJobPhase::Running =>
                            {
                                const SPINNER: [&str; 10] =
                                    ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];
                                let spin =
                                    SPINNER[(ctx.translate_spinner_tick as usize) % SPINNER.len()];
                                ctx.translate_spinner_tick =
                                    ctx.translate_spinner_tick.wrapping_add(1);
                                let total = job.total_chunks.max(1);
                                let pct =
                                    (job.completed_chunks.saturating_mul(100) / total).min(99);
                                ctx.state.notice = Some(if total > 1 {
                                    format!("{spin} Translating… {pct}% · Esc to stop")
                                } else {
                                    format!("{spin} Translating… · Esc to stop")
                                });
                                ctx.translation_card = Some(TranslationCardState {
                                    source_lang: job.source_lang,
                                    target_lang: job.target_lang,
                                    text: job.translated_text.unwrap_or_default(),
                                    running: true,
                                    completed_chunks: job.completed_chunks,
                                    total_chunks: total,
                                });
                                ctx.invalidate();
                            }
                            Some(job)
                                if job.phase
                                    == clipvaz_protocol::TranslationJobPhase::Completed =>
                            {
                                unsafe { KillTimer(hwnd, TRANSLATE_POLL_TIMER_ID) };
                                ctx.active_translate_job = None;
                                let src_name =
                                    clipvaz_core::translation::find_language(&job.source_lang)
                                        .map(|l| l.display_name)
                                        .unwrap_or(&job.source_lang);
                                let tgt_name =
                                    clipvaz_core::translation::find_language(&job.target_lang)
                                        .map(|l| l.display_name)
                                        .unwrap_or(&job.target_lang);
                                ctx.state.notice = Some(format!(
                                    "{src_name} → {tgt_name} · Enter: Paste · Esc: Close"
                                ));
                                ctx.translation_card = Some(TranslationCardState {
                                    source_lang: job.source_lang,
                                    target_lang: job.target_lang,
                                    text: job.translated_text.unwrap_or_default(),
                                    running: false,
                                    completed_chunks: job.total_chunks.max(1),
                                    total_chunks: job.total_chunks.max(1),
                                });
                                ctx.invalidate();
                            }
                            Some(job)
                                if job.phase
                                    == clipvaz_protocol::TranslationJobPhase::Cancelled =>
                            {
                                unsafe { KillTimer(hwnd, TRANSLATE_POLL_TIMER_ID) };
                                ctx.active_translate_job = None;
                                ctx.translation_card = None;
                                ctx.state.notice = Some("Translation cancelled".to_owned());
                                ctx.invalidate();
                            }
                            Some(job) => {
                                unsafe { KillTimer(hwnd, TRANSLATE_POLL_TIMER_ID) };
                                ctx.active_translate_job = None;
                                ctx.translation_card = None;
                                ctx.state.notice = Some(match job.error_code {
                                    Some(clipvaz_protocol::WireErrorCode::LimitExceeded) => {
                                        "Text is too long to translate at once".to_owned()
                                    }
                                    Some(clipvaz_protocol::WireErrorCode::Busy) => {
                                        "Translation took too long — try a shorter selection"
                                            .to_owned()
                                    }
                                    _ => "Couldn't translate this text".to_owned(),
                                });
                                ctx.invalidate();
                            }
                            None => {
                                unsafe { KillTimer(hwnd, TRANSLATE_POLL_TIMER_ID) };
                                ctx.active_translate_job = None;
                                ctx.translation_card = None;
                                ctx.state.notice =
                                    Some("Translation interrupted — try again".to_owned());
                                ctx.invalidate();
                            }
                        }
                    } else {
                        unsafe { KillTimer(hwnd, TRANSLATE_POLL_TIMER_ID) };
                    }
                }
            } else if wparam == ADDON_INSTALL_TIMER_ID {
                let mut auto_translate: Option<(u64, Option<&'static str>)> = None;
                if let Ok(mut ctx) = cell.try_borrow_mut() {
                    if ctx.addon_install.is_some() {
                        let polled = ctx
                            .client
                            .as_mut()
                            .and_then(|c| c.poll_addon_install().ok());
                        match polled {
                            Some(st)
                                if matches!(
                                    st.phase,
                                    clipvaz_protocol::AddonInstallPhase::Downloading
                                        | clipvaz_protocol::AddonInstallPhase::Verifying
                                ) =>
                            {
                                const SPINNER: [&str; 10] =
                                    ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];
                                let spin =
                                    SPINNER[(ctx.translate_spinner_tick as usize) % SPINNER.len()];
                                ctx.translate_spinner_tick =
                                    ctx.translate_spinner_tick.wrapping_add(1);
                                if let Some(ref mut inst) = ctx.addon_install {
                                    inst.downloaded_bytes = st.downloaded_bytes;
                                    inst.total_bytes = st.total_bytes.max(1);
                                }
                                let pct = st
                                    .downloaded_bytes
                                    .saturating_mul(100)
                                    .checked_div(st.total_bytes)
                                    .unwrap_or(0)
                                    .min(99);
                                let phase_lbl =
                                    if st.phase == clipvaz_protocol::AddonInstallPhase::Verifying {
                                        "Finishing setup…".to_owned()
                                    } else {
                                        format!("Getting language pack… {pct}%")
                                    };
                                ctx.state.notice =
                                    Some(format!("{spin} {phase_lbl} · Esc to stop"));
                                ctx.invalidate();
                            }
                            Some(st)
                                if st.phase == clipvaz_protocol::AddonInstallPhase::Completed =>
                            {
                                unsafe { KillTimer(hwnd, ADDON_INSTALL_TIMER_ID) };
                                if let Some(inst) = ctx.addon_install.take()
                                    && let Some(cid) = inst.pending_clip_id
                                {
                                    auto_translate = Some((cid, inst.pending_target_lang));
                                }
                                ctx.state.notice = Some("Language pack ready".to_owned());
                                ctx.invalidate();
                            }
                            Some(st)
                                if st.phase == clipvaz_protocol::AddonInstallPhase::Cancelled =>
                            {
                                unsafe { KillTimer(hwnd, ADDON_INSTALL_TIMER_ID) };
                                ctx.addon_install = None;
                                ctx.state.notice = Some("Download cancelled".to_owned());
                                ctx.invalidate();
                            }
                            _ => {
                                unsafe { KillTimer(hwnd, ADDON_INSTALL_TIMER_ID) };
                                ctx.addon_install = None;
                                ctx.state.notice = Some(
                                    "Couldn't download language pack — check connection".to_owned(),
                                );
                                ctx.invalidate();
                            }
                        }
                    } else {
                        unsafe { KillTimer(hwnd, ADDON_INSTALL_TIMER_ID) };
                    }
                }
                if let Some((cid, lang)) = auto_translate {
                    crate::popup_menus::execute_paste_action_reentrant_safe(
                        cell,
                        PasteAction::Translate {
                            id: cid,
                            target_lang: lang,
                        },
                    );
                }
            } else if wparam == BG_OP_POLL_TIMER_ID {
                let mut completed_outcome: Option<BgOpOutcome> = None;
                if let Ok(mut ctx) = cell.try_borrow_mut() {
                    if let Some(ref handle) = ctx.bg_op {
                        match handle.rx.try_recv() {
                            Ok((recv_id, outcome)) => {
                                unsafe { KillTimer(hwnd, BG_OP_POLL_TIMER_ID) };
                                let valid = ctx.bg_op_tracker.is_active_id(recv_id)
                                    && !handle.cancel.load(Ordering::Relaxed);
                                ctx.bg_op = None;
                                ctx.bg_op_tracker.finish_or_cancel();
                                if valid {
                                    completed_outcome = Some(outcome);
                                }
                            }
                            Err(mpsc::TryRecvError::Disconnected) => {
                                unsafe { KillTimer(hwnd, BG_OP_POLL_TIMER_ID) };
                                let lbl = handle.label;
                                ctx.bg_op = None;
                                ctx.bg_op_tracker.finish_or_cancel();
                                ctx.state.notice = Some(format!("{lbl} failed unexpectedly"));
                                ctx.invalidate();
                            }
                            Err(mpsc::TryRecvError::Empty) => {
                                let elapsed = handle.started_at.elapsed().as_millis();
                                if ctx.bg_op_tracker.is_timed_out(elapsed, BG_OP_TIMEOUT_MS) {
                                    unsafe { KillTimer(hwnd, BG_OP_POLL_TIMER_ID) };
                                    handle.cancel.store(true, Ordering::Relaxed);
                                    let lbl = handle.label;
                                    ctx.bg_op = None;
                                    ctx.bg_op_tracker.finish_or_cancel();
                                    ctx.state.notice = Some(format!("{lbl} timed out (30s)"));
                                    ctx.invalidate();
                                } else {
                                    let lbl = handle.label;
                                    const SPINNER: [&str; 10] =
                                        ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];
                                    let spin =
                                        SPINNER[(ctx.bg_spinner_tick as usize) % SPINNER.len()];
                                    ctx.bg_spinner_tick = ctx.bg_spinner_tick.wrapping_add(1);
                                    ctx.state.notice =
                                        Some(format!("{spin} {lbl}... · Esc to cancel"));
                                    ctx.invalidate();
                                }
                            }
                        }
                    } else {
                        unsafe { KillTimer(hwnd, BG_OP_POLL_TIMER_ID) };
                        ctx.bg_op_tracker.finish_or_cancel();
                    }
                }
                if let Some(outcome) = completed_outcome {
                    crate::popup_menus::finish_bg_op_reentrant_safe(cell, outcome);
                }
            } else if wparam == OCR_ADDON_POLL_TIMER_ID {
                if let Ok(mut ctx) = cell.try_borrow_mut() {
                    let poll = ctx
                        .client
                        .as_mut()
                        .and_then(|c| c.poll_ocr_addon_install().ok());
                    match poll {
                        Some(st)
                            if matches!(
                                st.phase,
                                clipvaz_protocol::AddonInstallPhase::Downloading
                                    | clipvaz_protocol::AddonInstallPhase::Verifying
                            ) =>
                        {
                            ctx.settings_cache.ocr_installing = true;
                            ctx.invalidate();
                        }
                        Some(st) => {
                            unsafe { KillTimer(hwnd, OCR_ADDON_POLL_TIMER_ID) };
                            ctx.settings_cache.ocr_installing = false;
                            ctx.refresh_settings_cache();
                            ctx.state.notice = Some(match st.phase {
                                clipvaz_protocol::AddonInstallPhase::Completed => {
                                    "Accurate OCR add-on ready".to_owned()
                                }
                                clipvaz_protocol::AddonInstallPhase::Cancelled => {
                                    "Accurate OCR download cancelled".to_owned()
                                }
                                _ => "Accurate OCR download failed — check connection".to_owned(),
                            });
                            ctx.invalidate();
                        }
                        None => {
                            unsafe { KillTimer(hwnd, OCR_ADDON_POLL_TIMER_ID) };
                            ctx.settings_cache.ocr_installing = false;
                            ctx.invalidate();
                        }
                    }
                }
            } else if wparam == FFMPEG_ADDON_POLL_TIMER_ID {
                if let Ok(mut ctx) = cell.try_borrow_mut() {
                    let poll = ctx
                        .client
                        .as_mut()
                        .and_then(|c| c.poll_ffmpeg_addon_install().ok());
                    match poll {
                        Some(st)
                            if matches!(
                                st.phase,
                                clipvaz_protocol::AddonInstallPhase::Downloading
                                    | clipvaz_protocol::AddonInstallPhase::Verifying
                            ) =>
                        {
                            ctx.ffmpeg_installing = true;
                            ctx.ffmpeg_install_verifying =
                                st.phase == clipvaz_protocol::AddonInstallPhase::Verifying;
                            let total = st.total_bytes.max(1);
                            let pct = ((st.downloaded_bytes.saturating_mul(100)) / total).min(100);
                            ctx.ffmpeg_install_pct = pct as u8;
                            ctx.invalidate();
                            if !ctx.preview_hwnd.is_null() {
                                unsafe { InvalidateRect(ctx.preview_hwnd, null_mut(), 0) };
                            }
                        }
                        Some(st) => {
                            unsafe { KillTimer(hwnd, FFMPEG_ADDON_POLL_TIMER_ID) };
                            ctx.ffmpeg_installing = false;
                            ctx.ffmpeg_install_verifying = false;
                            ctx.ffmpeg_install_pct = 0;
                            match st.phase {
                                clipvaz_protocol::AddonInstallPhase::Completed => {
                                    ctx.ffmpeg_available = Some(true);
                                    if let Ok((avail, managed, bytes)) = ctx
                                        .client
                                        .as_mut()
                                        .ok_or(())
                                        .and_then(|c| c.probe_ffmpeg_tier3().map_err(|_| ()))
                                    {
                                        ctx.ffmpeg_available = Some(avail);
                                        ctx.settings_cache.ffmpeg_managed_installed = managed;
                                        ctx.settings_cache.ffmpeg_disk_bytes = bytes;
                                    }
                                    ctx.state.notice =
                                        Some("FFmpeg ready — media conversions unlocked".to_owned());
                                }
                                clipvaz_protocol::AddonInstallPhase::Cancelled => {
                                    ctx.state.notice =
                                        Some("FFmpeg download cancelled".to_owned());
                                }
                                clipvaz_protocol::AddonInstallPhase::Failed
                                    if st.error_code
                                        == Some(clipvaz_protocol::WireErrorCode::InvalidInput) =>
                                {
                                    ctx.state.notice = Some(
                                        "Not enough free disk space for FFmpeg (~320 MB required)"
                                            .to_owned(),
                                    );
                                }
                                _ => {
                                    ctx.state.notice = Some(
                                        "FFmpeg download failed — check connection".to_owned(),
                                    );
                                }
                            }
                            ctx.invalidate();
                            if !ctx.preview_hwnd.is_null() {
                                unsafe { InvalidateRect(ctx.preview_hwnd, null_mut(), 0) };
                            }
                        }
                        None => {
                            unsafe { KillTimer(hwnd, FFMPEG_ADDON_POLL_TIMER_ID) };
                            ctx.ffmpeg_installing = false;
                            ctx.ffmpeg_install_verifying = false;
                            ctx.ffmpeg_install_pct = 0;
                            ctx.invalidate();
                            if !ctx.preview_hwnd.is_null() {
                                unsafe { InvalidateRect(ctx.preview_hwnd, null_mut(), 0) };
                            }
                        }
                    }
                }
            } else if wparam == PLACEHOLDER_CYCLE_TIMER_ID {
                if let Ok(mut ctx) = cell.try_borrow_mut()
                    && ctx.state.query.is_empty()
                    && ctx.autocomplete.is_none()
                    && !ctx.edit_hwnd.is_null()
                    && unsafe {
                        windows_sys::Win32::UI::Input::KeyboardAndMouse::GetFocus()
                    } == ctx.edit_hwnd
                {
                    ctx.placeholder_anim.advance();
                    unsafe {
                        SetTimer(hwnd, PLACEHOLDER_ANIM_TIMER_ID, PLACEHOLDER_ANIM_MS, None);
                    }
                    ctx.invalidate();
                }
            } else if wparam == FX_SYNC_TIMER_ID {
                if let Ok(mut ctx) = cell.try_borrow_mut() {
                    if let Some(ref rx) = ctx.fx_fetch_rx {
                        match rx.try_recv() {
                            Ok(result) => {
                                unsafe { KillTimer(hwnd, FX_SYNC_TIMER_ID) };
                                ctx.fx_fetch_rx = None;
                                let now_secs = SystemTime::now()
                                    .duration_since(UNIX_EPOCH)
                                    .unwrap_or_default()
                                    .as_secs();
                                if let Some((date, rates)) = result {
                                    ctx.fx_cache.apply_synced(date, rates, now_secs);
                                } else {
                                    ctx.fx_cache.record_failure(now_secs);
                                }
                                save_fx_cache(&ctx.fx_cache);
                                ctx.refresh_query();
                                ctx.invalidate();
                            }
                            Err(mpsc::TryRecvError::Disconnected) => {
                                unsafe { KillTimer(hwnd, FX_SYNC_TIMER_ID) };
                                ctx.fx_fetch_rx = None;
                            }
                            Err(mpsc::TryRecvError::Empty) => {}
                        }
                    } else {
                        unsafe { KillTimer(hwnd, FX_SYNC_TIMER_ID) };
                    }
                }
            } else if wparam == LAN_SHARE_POLL_TIMER_ID {
                if let Ok(mut ctx) = cell.try_borrow_mut() {
                    let is_lan_recv = matches!(
                        ctx.view_stack.current(),
                        crate::view_router::Route::QrView(q) if q.lan_receive.is_some()
                    );
                    if !is_lan_recv {
                        unsafe { KillTimer(hwnd, LAN_SHARE_POLL_TIMER_ID) };
                    } else if let Some(status) = ctx
                        .client
                        .as_mut()
                        .and_then(|c| c.get_lan_share_status().ok())
                    {
                        let now_sec = SystemTime::now()
                            .duration_since(UNIX_EPOCH)
                            .unwrap_or_default()
                            .as_secs() as i64;
                        let mut changed = false;
                        if let crate::view_router::Route::QrView(q) =
                            ctx.view_stack.current_mut()
                            && let Some(ref mut lan) = q.lan_receive
                        {
                            let new_expired = !status.active;
                            if lan.expires_at_ms != status.expires_at_ms
                                || lan.expired != new_expired
                                || lan.active_upload != status.active_upload
                                || lan.received_items != status.received_items
                                || lan.last_rendered_sec != now_sec
                            {
                                lan.expires_at_ms = status.expires_at_ms;
                                lan.expired = new_expired;
                                lan.active_upload = status.active_upload;
                                lan.received_items = status.received_items;
                                lan.last_rendered_sec = now_sec;
                                changed = true;
                            }
                            if new_expired && lan.active_upload.is_none() {
                                unsafe { KillTimer(hwnd, LAN_SHARE_POLL_TIMER_ID) };
                            }
                        }
                        if changed {
                            ctx.invalidate();
                        }
                    }
                }
            } else if wparam == CONVERT_POLL_TIMER_ID {
                let mut copied_text: Option<(String, Option<String>)> = None;
                let mut copied_paths: Option<Vec<String>> = None;
                if let Ok(mut ctx) = cell.try_borrow_mut() {
                    let active_info = ctx
                        .active_convert
                        .as_ref()
                        .map(|a| (a.job_id, a.clip_id));
                    if let Some((job_id, _)) = active_info {
                        let polled = ctx
                            .client
                            .as_mut()
                            .and_then(|c| c.poll_convert_job(job_id).ok());
                        if let Some(st) = polled {
                            let is_running = st.state == clipvaz_protocol::WireConvertState::Running;
                            let active_clip = ctx.preview_clip_id;
                            if let Some(ref mut cur) = ctx.active_convert
                                && cur.job_id == st.job_id
                            {
                                let matches_active = cur.accepts_update(active_clip, &st);
                                cur.status = st.clone();
                                if matches_active {
                                    if st.state == clipvaz_protocol::WireConvertState::Done {
                                        let notice_txt = cur.result_bar_text();
                                        if let Some(txt) = st.text_payload.clone() {
                                            copied_text = Some((txt, notice_txt.clone()));
                                        } else if !st.output_paths.is_empty() {
                                            copied_paths = Some(st.output_paths.clone());
                                        }
                                        ctx.state.notice = notice_txt;
                                    } else if st.state == clipvaz_protocol::WireConvertState::Failed
                                    {
                                        ctx.state.notice = cur.result_bar_text();
                                    }
                                }
                            }
                            if (copied_paths.is_some() || copied_text.is_some())
                                && let Some(c) = ctx.client.as_mut()
                            {
                                let _ = c.set_ignore_next_copy(true);
                            }
                            if !is_running {
                                unsafe { KillTimer(hwnd, CONVERT_POLL_TIMER_ID) };
                            }
                            ctx.invalidate();
                            if !ctx.preview_hwnd.is_null() {
                                unsafe { InvalidateRect(ctx.preview_hwnd, null_mut(), 0) };
                            }
                        } else {
                            unsafe { KillTimer(hwnd, CONVERT_POLL_TIMER_ID) };
                        }
                    } else {
                        unsafe { KillTimer(hwnd, CONVERT_POLL_TIMER_ID) };
                    }
                }
                if let Some((txt, notice_txt)) = copied_text {
                    let ok = crate::win_clipboard::write_unicode(null_mut(), &txt);
                    let mut ctx = cell.borrow_mut();
                    ctx.state.notice = Some(if ok {
                        notice_txt.unwrap_or_else(|| "Converted text copied".to_owned())
                    } else {
                        "Failed to copy converted text (clipboard busy)".to_owned()
                    });
                    ctx.invalidate();
                } else if let Some(paths) = copied_paths
                    && !copy_paths_to_clipboard_hdrop(hwnd, &paths)
                {
                    let mut ctx = cell.borrow_mut();
                    ctx.state.notice = Some("Failed to copy converted file to clipboard".to_owned());
                    ctx.invalidate();
                }
            } else if wparam == AUTO_RECONNECT_TIMER_ID {
                if let Ok(mut ctx) = cell.try_borrow_mut() {
                    match DaemonClient::connect(&ctx.instance_key) {
                        Ok(c) => {
                            ctx.client = Some(c);
                            if ctx.apply_connected_snapshot() {
                                ctx.invalidate();
                            }
                        }
                        Err(err) => {
                            ctx.auto_reconnect_ticks = ctx.auto_reconnect_ticks.saturating_add(1);
                            let stop = !crate::ipc_client::is_missing_pipe_error(&err)
                                || ctx.auto_reconnect_ticks
                                    >= crate::ipc_client::AUTO_RECONNECT_MAX_TICKS;
                            if stop {
                                unsafe { KillTimer(hwnd, AUTO_RECONNECT_TIMER_ID) };
                                ctx.auto_reconnect_ticks = 0;
                                if ctx.state.notice.as_deref() == Some("Starting Clipvaz...") {
                                    ctx.state.notice = None;
                                }
                                ctx.invalidate();
                            }
                        }
                    }
                }
            } else if wparam == DELAYED_REFRESH_TIMER_ID {
                unsafe { KillTimer(hwnd, DELAYED_REFRESH_TIMER_ID) };
                if let Ok(mut ctx) = cell.try_borrow_mut() {
                    ctx.refresh_query();
                    ctx.invalidate();
                }
            } else if wparam == THREAT_FEED_POLL_TIMER_ID {
                if let Ok(mut ctx) = cell.try_borrow_mut() {
                    let done = if let Some(ref rx) = ctx.threat_feed_rx {
                        match rx.try_recv() {
                            Ok(fresh) => {
                                ctx.threat_feeds = fresh;
                                true
                            }
                            Err(mpsc::TryRecvError::Disconnected) => true,
                            Err(mpsc::TryRecvError::Empty) => false,
                        }
                    } else {
                        true
                    };
                    if done {
                        unsafe { KillTimer(hwnd, THREAT_FEED_POLL_TIMER_ID) };
                        ctx.threat_feed_rx = None;
                        if !ctx.preview_hwnd.is_null() {
                            unsafe { InvalidateRect(ctx.preview_hwnd, null_mut(), 0) };
                        }
                    }
                }
            } else if wparam == LINK_PREVIEW_POLL_TIMER_ID {
                if let Ok(mut ctx) = cell.try_borrow_mut() {
                    let mut updated = false;
                    while let Ok((url, res)) = ctx.link_preview_rx.try_recv() {
                        ctx.link_fetches_in_flight = ctx.link_fetches_in_flight.saturating_sub(1);
                        let state = match res {
                            Some(p) => LinkPreviewState::Loaded(p),
                            None => LinkPreviewState::Failed,
                        };
                        ctx.link_preview_cache.insert(url, state);
                        updated = true;
                    }
                    if ctx.link_fetches_in_flight == 0 {
                        unsafe { KillTimer(hwnd, LINK_PREVIEW_POLL_TIMER_ID) };
                    }
                    if updated {
                        ctx.invalidate();
                        ctx.refit_preview_window_height();
                        if !ctx.preview_hwnd.is_null() {
                            unsafe { InvalidateRect(ctx.preview_hwnd, null_mut(), 0) };
                        }
                    }
                }
            } else if wparam == HOVER_MENU_OPEN_TIMER_ID {
                unsafe { KillTimer(hwnd, HOVER_MENU_OPEN_TIMER_ID) };
                let hover_pt = {
                    let mut ctx = cell.borrow_mut();
                    let target = ctx.hover_more_target.take();
                    if !ctx.in_menu
                        && let Some((id, mx, my)) = target
                    {
                        ctx.state.selected_id = Some(id);
                        let mut pt = POINT { x: mx, y: my };
                        unsafe { ClientToScreen(hwnd, &mut pt) };
                        Some((pt.x, pt.y))
                    } else {
                        None
                    }
                };
                if let Some((sx, sy)) = hover_pt
                    && let Some(action) = show_item_menu_reentrant_safe(cell, sx, sy)
                {
                    execute_paste_action_reentrant_safe(cell, action);
                }
            } else if wparam == PLACEHOLDER_ANIM_TIMER_ID {
                if let Ok(mut ctx) = cell.try_borrow_mut() {
                    if !ctx.state.query.is_empty()
                        || !ctx.placeholder_anim.step(0.065)
                    {
                        unsafe { KillTimer(hwnd, PLACEHOLDER_ANIM_TIMER_ID) };
                    }
                    ctx.invalidate();
                }
            } else if wparam == PREVIEW_CARD_TICK_TIMER_ID {
                if let Ok(mut ctx) = cell.try_borrow_mut() {
                    let reveal_active = ctx.sensitive_reveal_remaining_secs().is_some();
                    if !reveal_active {
                        ctx.preview_sensitive_reveal = None;
                    }
                    let copied_active = ctx
                        .preview_copied_key
                        .as_ref()
                        .is_some_and(|(_, t)| t.elapsed().as_millis() < 1400);
                    if !copied_active {
                        ctx.preview_copied_key = None;
                    }
                    if !reveal_active && !copied_active {
                        unsafe { KillTimer(hwnd, PREVIEW_CARD_TICK_TIMER_ID) };
                    }
                    if !ctx.preview_hwnd.is_null() {
                        unsafe { InvalidateRect(ctx.preview_hwnd, null_mut(), 0) };
                    }
                }
            } else if wparam == PREVIEW_LEAVE_TIMER_ID {
                unsafe { KillTimer(hwnd, PREVIEW_LEAVE_TIMER_ID) };
                if let Ok(mut ctx) = cell.try_borrow_mut()
                    && !ctx.preview_dirty
                    && !cursor_in_window(ctx.hwnd)
                    && !cursor_in_window(ctx.preview_hwnd)
                    && (ctx.state.hover_id.is_some()
                        || ctx.state.hover_session_id.is_some()
                        || ctx.mini_btn_hovered
                        || ctx.settings_hovered
                        || ctx.close_btn_hovered)
                {
                    ctx.state.hover_id = None;
                    ctx.state.hover_session_id = None;
                    ctx.mini_btn_hovered = false;
                    ctx.settings_hovered = false;
                    ctx.close_btn_hovered = false;
                    if !ctx.preview_pinned {
                        ctx.fade_out_preview();
                    }
                    ctx.invalidate();
                }
            } else if wparam == PREVIEW_ANIM_TIMER_ID
                && let Ok(mut ctx) = cell.try_borrow_mut()
            {
                if ctx.preview_alpha < ctx.preview_target_alpha {
                    ctx.preview_alpha = ctx.preview_alpha.saturating_add(48);
                    unsafe {
                        SetLayeredWindowAttributes(
                            ctx.preview_hwnd,
                            0,
                            ctx.preview_alpha,
                            LWA_ALPHA,
                        );
                    }
                    if ctx.preview_alpha >= ctx.preview_target_alpha {
                        unsafe { KillTimer(hwnd, PREVIEW_ANIM_TIMER_ID) };
                    }
                } else if ctx.preview_alpha > ctx.preview_target_alpha {
                    ctx.preview_alpha = ctx.preview_alpha.saturating_sub(36);
                    unsafe {
                        SetLayeredWindowAttributes(
                            ctx.preview_hwnd,
                            0,
                            ctx.preview_alpha,
                            LWA_ALPHA,
                        );
                    }
                    if ctx.preview_alpha == 0 {
                        ctx.hide_preview();
                    }
                } else {
                    unsafe { KillTimer(hwnd, PREVIEW_ANIM_TIMER_ID) };
                }
            } else if wparam == GIF_ANIM_TIMER_ID
                && let Ok(mut ctx) = cell.try_borrow_mut()
            {
                let next_step = ctx.preview_anim.as_ref().and_then(|(_, anim)| {
                    if anim.frames_bgra.len() > 1 {
                        let next_idx = (ctx.preview_anim_frame + 1) % anim.frames_bgra.len();
                        let next_delay = anim.delays_ms.get(next_idx).copied().unwrap_or(80) as u32;
                        Some((next_idx, next_delay))
                    } else {
                        None
                    }
                });
                if let Some((next_idx, next_delay)) = next_step {
                    ctx.preview_anim_frame = next_idx;
                    let phwnd = ctx.preview_hwnd;
                    unsafe {
                        SetTimer(hwnd, GIF_ANIM_TIMER_ID, next_delay, None);
                        if !phwnd.is_null() {
                            InvalidateRect(phwnd, null_mut(), 0);
                            UpdateWindow(phwnd);
                        }
                    }
                } else {
                    unsafe { KillTimer(hwnd, GIF_ANIM_TIMER_ID) };
                }
            } else if wparam == MEDIA_TICK_TIMER_ID
                && let Ok(mut ctx) = cell.try_borrow_mut()
            {
                let still_playing = ctx
                    .preview_media
                    .as_mut()
                    .is_some_and(ActiveMediaPreview::poll_progress);
                let phwnd = ctx.preview_hwnd;
                unsafe {
                    if !still_playing {
                        KillTimer(hwnd, MEDIA_TICK_TIMER_ID);
                    }
                    if !phwnd.is_null() {
                        InvalidateRect(phwnd, null_mut(), 0);
                        UpdateWindow(phwnd);
                    }
                }
            } else if wparam == MODEL3D_ANIM_TIMER_ID
                && let Ok(mut ctx) = cell.try_borrow_mut()
            {
                let dark = ctx.dark;
                let accent = ctx.palette.accent;
                let phwnd = ctx.preview_hwnd;
                if let Some(ref mut p3d) = ctx.preview_3d {
                    if p3d.auto_rotate {
                        p3d.step_and_render(dark, accent);
                        unsafe {
                            if !phwnd.is_null() {
                                InvalidateRect(phwnd, null_mut(), 0);
                                UpdateWindow(phwnd);
                            }
                        }
                    } else {
                        unsafe { KillTimer(hwnd, MODEL3D_ANIM_TIMER_ID) };
                    }
                } else {
                    unsafe { KillTimer(hwnd, MODEL3D_ANIM_TIMER_ID) };
                }
            }
            0
        }
        crate::popup_chrome::WM_APP_MENTION_PICK => {
            if let Ok(mut ctx) = cell.try_borrow_mut() {
                let picked = ctx
                    .mention_popup
                    .as_ref()
                    .and_then(|mp| mp.item_at(wparam));
                if let Some((start_u16, end_u16, tok)) = picked {
                    ctx.apply_mention_token(start_u16, end_u16, &tok);
                }
            }
            0
        }
        WM_ACTIVATE => {
            if (wparam & 0xFFFF) == 0 {
                let other = lparam as HWND;
                let should_close = if let Ok(mut c) = cell.try_borrow_mut() {
                    let active_lan_share = matches!(
                        c.view_stack.current(),
                        crate::view_router::Route::QrView(q) if q.is_lan_share
                    );
                    let is_owned = is_owned_preview(other, c.preview_hwnd, c.preview_edit_hwnd)
                        || c.is_owned_subview_window(other);
                    if !should_close_on_blur(
                        c.in_menu,
                        is_owned,
                        c.state.mini_mode,
                        active_lan_share,
                    ) {
                        if c.state.mini_mode && !c.in_menu && !is_owned && !other.is_null() {
                            // In Always-on-Top Mini Mode (FR-14), stay visible on blur and track external target.
                            let mut pid = 0u32;
                            unsafe { GetWindowThreadProcessId(other, &mut pid) };
                            let target_hwnd = other as usize as u64;
                            c.target_hwnd = target_hwnd;
                            c.target_pid = pid;
                            c.state
                                .queue
                                .mark_pending_target_changed(target_hwnd, pid);
                            c.target_is_terminal = query_process_basename(pid)
                                .is_some_and(|exe| is_terminal_exe(&exe));
                            c.observed_sequence = unsafe { GetClipboardSequenceNumber() };
                        }
                        false
                    } else {
                        true
                    }
                } else {
                    false
                };
                if should_close {
                    unsafe { PostMessageW(hwnd, WM_CLOSE, 0, 0) };
                }
            }
            0
        }
        WM_COMMAND => {
            let control_id = (wparam & 0xFFFF) as isize;
            let notify = ((wparam >> 16) & 0xFFFF) as u16;
            if (control_id == EDIT_ID
                || control_id == SUBVIEW_TITLE_ID
                || control_id == SUBVIEW_BODY_ID)
                && (notify == 0x0100 || notify == 0x0200)
            {
                // EN_SETFOCUS / EN_KILLFOCUS: immediately update placeholder / accent focus border.
                if let Ok(mut ctx) = cell.try_borrow_mut() {
                    if control_id == SUBVIEW_BODY_ID
                        && notify == 0x0200
                        && let Some(ref mut mp) = ctx.mention_popup
                    {
                        mp.hide();
                    }
                    ctx.invalidate();
                }
                return 0;
            }
            if control_id == EDIT_ID && notify == EN_CHANGE {
                if unsafe { IsWindowVisible(hwnd) } == 0 {
                    return 0;
                }
                // Use try_borrow_mut: programmatic SetWindowTextW inside accept_autocomplete /
                // open_scratchpad triggers EN_CHANGE synchronously while ctx is already borrowed.
                let Ok(mut ctx) = cell.try_borrow_mut() else {
                    return 0;
                };
                ctx.caret_visible = true;
                let q = read_window_text(ctx.edit_hwnd);
                let ql = q.trim().to_ascii_lowercase();
                if ql == "/guide" || ql == ">guide" || ql == ">onboarding" {
                    ctx.state.query.clear();
                    let eh = ctx.edit_hwnd;
                    ctx.push_route(crate::view_router::Route::Onboarding { step: 0 });
                    drop(ctx);
                    if !eh.is_null() {
                        unsafe { SetWindowTextW(eh, w!("")) };
                    }
                    return 0;
                }
                ctx.state.query = q;
                ctx.update_autocomplete();
                if ctx.state.query.is_empty() {
                    unsafe { KillTimer(hwnd, SEARCH_DEBOUNCE_TIMER_ID) };
                    if ctx.client.is_none() {
                        ctx.reconnect_and_refresh();
                    } else {
                        ctx.refresh_query();
                    }
                } else {
                    // Debounce 45 ms so fast typing does not hit Named Pipe + FTS5 on every keystroke.
                    unsafe { SetTimer(hwnd, SEARCH_DEBOUNCE_TIMER_ID, SEARCH_DEBOUNCE_MS, None) };
                }
                ctx.invalidate();
            } else if control_id == SUBVIEW_TITLE_ID
                && notify == EN_CHANGE
                && let Ok(mut ctx) = cell.try_borrow_mut()
            {
                let val = read_window_text(ctx.subview_title_hwnd);
                if let Some(crate::view_router::OverlaySheet::ConvertPrompt(cp)) =
                    ctx.view_stack.overlay_mut()
                {
                    cp.arg1 = val;
                    cp.error = match cp.mode {
                        crate::view_router::ConvertPromptMode::PdfPages { keep } => {
                            crate::convert_cards::validate_inline_pdf_pages(
                                &cp.arg1,
                                keep,
                                cp.max_pages,
                            )
                            .err()
                        }
                        crate::view_router::ConvertPromptMode::WavTrim => {
                            crate::convert_cards::validate_inline_audio_inputs(
                                false,
                                &cp.arg1,
                                &cp.arg2,
                                cp.duration_ms,
                            )
                            .err()
                        }
                        crate::view_router::ConvertPromptMode::WavSplit => {
                            crate::convert_cards::validate_inline_audio_inputs(
                                true,
                                &cp.arg1,
                                "",
                                cp.duration_ms,
                            )
                            .err()
                        }
                    };
                    ctx.invalidate();
                }
            } else if control_id == SUBVIEW_BODY_ID
                && notify == EN_CHANGE
                && let Ok(mut ctx) = cell.try_borrow_mut()
            {
                let body = read_window_text(ctx.subview_body_hwnd).replace("\r\n", "\n");
                if let Some(crate::view_router::OverlaySheet::ConvertPrompt(cp)) =
                    ctx.view_stack.overlay_mut()
                {
                    cp.arg2 = body;
                    if matches!(cp.mode, crate::view_router::ConvertPromptMode::WavTrim) {
                        cp.error = crate::convert_cards::validate_inline_audio_inputs(
                            false,
                            &cp.arg1,
                            &cp.arg2,
                            cp.duration_ms,
                        )
                        .err();
                    }
                    ctx.invalidate();
                } else if let crate::view_router::Route::TemplateEditor(tf) =
                    ctx.view_stack.current_mut()
                {
                    tf.body = body.clone();
                    tf.error = None;
                    let dark = ctx.dark;
                    let fg = ctx.palette.fg;
                    let accent = ctx.palette.accent;
                    crate::rich_edit::apply_template_chip_colors(
                        ctx.subview_body_hwnd,
                        &body,
                        dark,
                        Palette::field_bg(dark),
                        fg,
                        accent,
                    );
                    ctx.sync_template_mention_popup();
                    ctx.invalidate();
                } else if let crate::view_router::Route::OcrView(ocr) = ctx.view_stack.current_mut()
                {
                    ocr.text = body;
                    ocr.error_message = None;
                    ctx.invalidate();
                }
            }
            0
        }
        WM_KEYDOWN => {
            let is_repeat = (lparam & (1 << 30)) != 0;
            let vk = wparam as u16;
            // Pressing Enter while an in-window Confirm Sheet is open immediately confirms it.
            if vk == VK_RETURN && !is_repeat {
                let confirm_act = cell.try_borrow().ok().and_then(|ctx| {
                    if let Some(crate::view_router::OverlaySheet::Confirm(c)) =
                        ctx.view_stack.overlay()
                    {
                        Some(c.action.clone())
                    } else {
                        None
                    }
                });
                if let Some(act) = confirm_act {
                    crate::popup_menus::execute_subview_hit_reentrant_safe(
                        cell,
                        crate::subview_ui::SubViewHit::ConfirmAccept(act),
                    );
                    return 0;
                }
            }
            let mut paste_id = None;
            let mut cmd_paste: Option<(String, bool)> = None;
            let mut screen_tool_action: Option<clipvaz_core::mini_tools::CommandAction> = None;
            let mut use_template_id = None;
            let mut focus_edit = None;
            let mut open_item_menu_at = None;
            let mut reveal_preview: Option<HWND> = None;
            {
                let mut ctx = cell.borrow_mut();
                // Strict Priority: when Smart Autocomplete popover is open, Up/Down/Tab/Enter/Esc
                // operate strictly inside the popover without touching the main history list!
                let nav_opt = match vk {
                    VK_UP => Some(clipvaz_core::search_guide::NavKey::Up),
                    VK_DOWN => Some(clipvaz_core::search_guide::NavKey::Down),
                    VK_TAB if !is_repeat => Some(clipvaz_core::search_guide::NavKey::Tab),
                    VK_RETURN if !is_repeat => Some(clipvaz_core::search_guide::NavKey::Enter),
                    VK_ESCAPE if !is_repeat => Some(clipvaz_core::search_guide::NavKey::Escape),
                    _ => None,
                };
                let ac_count = ctx.autocomplete.as_ref().map_or(0, |a| a.items.len());
                if let Some(nav) = nav_opt {
                    match clipvaz_core::search_guide::handle_autocomplete_key(
                        ctx.autocomplete.is_some(),
                        ac_count,
                        ctx.autocomplete_idx,
                        nav,
                    ) {
                        clipvaz_core::search_guide::AutocompleteKeyOutcome::PassThrough => {}
                        clipvaz_core::search_guide::AutocompleteKeyOutcome::MovedSelection(
                            next,
                        ) => {
                            ctx.autocomplete_idx = next;
                            ctx.invalidate();
                            return 0;
                        }
                        clipvaz_core::search_guide::AutocompleteKeyOutcome::DismissPopover => {
                            ctx.dismiss_autocomplete();
                            return 0;
                        }
                        clipvaz_core::search_guide::AutocompleteKeyOutcome::AutoFill(idx) => {
                            let _ = ctx.accept_autocomplete(idx, false);
                            return 0;
                        }
                        clipvaz_core::search_guide::AutocompleteKeyOutcome::Accept(idx) => {
                            let should_exec = ctx.accept_autocomplete(idx, true);
                            if should_exec && let Some(ref cmd) = ctx.command_result {
                                match cmd.action {
                                    clipvaz_core::mini_tools::CommandAction::OpenScratchpad => {
                                        let seed = cmd.output.clone();
                                        let _ = crate::sticker::spawn_floating_note_process(&seed);
                                        ctx.state.query.clear();
                                        ctx.command_result = None;
                                        ctx.autocomplete = None;
                                        unsafe { PostMessageW(hwnd, WM_CLOSE, 0, 0) };
                                        return 0;
                                    }
                                    clipvaz_core::mini_tools::CommandAction::PickColor
                                    | clipvaz_core::mini_tools::CommandAction::SnipOcr
                                    | clipvaz_core::mini_tools::CommandAction::SnipImage
                                    | clipvaz_core::mini_tools::CommandAction::LanReceiveQr => {
                                        screen_tool_action = Some(cmd.action);
                                    }
                                    clipvaz_core::mini_tools::CommandAction::PasteText => {
                                        if !cmd.output.is_empty() {
                                            cmd_paste =
                                                Some((cmd.output.clone(), cmd.is_sensitive));
                                        }
                                    }
                                }
                            } else {
                                return 0;
                            }
                        }
                    }
                }
                if screen_tool_action.is_none() && cmd_paste.is_none() {
                    match vk {
                        VK_ESCAPE if !is_repeat => {
                            if ctx.handle_subview_escape() {
                                return 0;
                            }
                            if ctx.ocr_overlay.take().is_some()
                                || ctx.trim_preview.take().is_some()
                                || ctx.redact_mode
                            {
                                ctx.redact_mode = false;
                                ctx.redact_dragging = false;
                                if !ctx.preview_hwnd.is_null() {
                                    unsafe { InvalidateRect(ctx.preview_hwnd, null_mut(), 0) };
                                }
                                ctx.invalidate();
                                return 0;
                            }
                            let shift_down = unsafe { GetKeyState(i32::from(VK_SHIFT)) } < 0;
                            if let Some(handle) = ctx.bg_op.take() {
                                unsafe { KillTimer(hwnd, BG_OP_POLL_TIMER_ID) };
                                handle.cancel.store(true, Ordering::Relaxed);
                                ctx.bg_op_tracker.finish_or_cancel();
                                ctx.state.notice = Some(format!("Cancelled {}", handle.label));
                                ctx.invalidate();
                            } else if ctx.addon_install.take().is_some() {
                                unsafe { KillTimer(hwnd, ADDON_INSTALL_TIMER_ID) };
                                if let Some(client) = ctx.client.as_mut() {
                                    let _ = client.cancel_addon_install();
                                }
                                ctx.state.notice = Some("Download cancelled".to_owned());
                                ctx.invalidate();
                            } else if let Some(job_id) = ctx.active_translate_job.take() {
                                unsafe { KillTimer(hwnd, TRANSLATE_POLL_TIMER_ID) };
                                ctx.translation_card = None;
                                if let Some(client) = ctx.client.as_mut() {
                                    let _ = client.cancel_translate_job(job_id);
                                }
                                ctx.state.notice = Some("Translation cancelled".to_owned());
                                ctx.invalidate();
                            } else if ctx.translation_card.take().is_some() {
                                ctx.state.notice = None;
                                ctx.invalidate();
                            } else if shift_down && !ctx.state.queue.is_empty() {
                                ctx.state.queue.clear();
                                ctx.state.notice = Some("Queue cleared".to_owned());
                                ctx.invalidate();
                            } else if ctx.state.active_session.is_some() {
                                ctx.switch_tab(ActiveTab::Sessions);
                            } else if !ctx.state.multi_selected.is_empty() {
                                ctx.state.multi_selected.clear();
                                ctx.state.notice = None;
                                ctx.invalidate();
                            } else if !ctx.state.query.is_empty() {
                                ctx.state.query.clear();
                                if !ctx.edit_hwnd.is_null() {
                                    let empty = [0u16];
                                    unsafe { SetWindowTextW(ctx.edit_hwnd, empty.as_ptr()) };
                                }
                                ctx.refresh_query();
                                ctx.invalidate();
                            } else {
                                unsafe { PostMessageW(hwnd, WM_CLOSE, 0, 0) };
                            }
                        }
                        VK_TAB if !is_repeat => {
                            let next = match ctx.state.active_tab {
                                ActiveTab::Pinned => ActiveTab::History,
                                ActiveTab::History => ActiveTab::Sessions,
                                ActiveTab::Sessions => ActiveTab::Templates,
                                ActiveTab::Templates => ActiveTab::Pinned,
                            };
                            ctx.switch_tab(next);
                        }
                        VK_UP => {
                            if ctx.viewing_templates_list() {
                                if !ctx.state.templates.is_empty() {
                                    let cur = ctx
                                        .state
                                        .selected_template_id
                                        .and_then(|id| {
                                            ctx.state.templates.iter().position(|t| t.id == id)
                                        })
                                        .unwrap_or(0);
                                    let next = cur.saturating_sub(1);
                                    ctx.state.selected_template_id =
                                        Some(ctx.state.templates[next].id);
                                    ctx.ensure_selected_visible_smooth();
                                    ctx.invalidate();
                                }
                            } else if ctx.state.active_tab == ActiveTab::Sessions
                                && ctx.state.active_session.is_none()
                            {
                                if !ctx.state.sessions.is_empty() {
                                    let cur = ctx
                                        .state
                                        .selected_session_id
                                        .and_then(|id| {
                                            ctx.state.sessions.iter().position(|s| s.id == id)
                                        })
                                        .unwrap_or(0);
                                    let next = cur.saturating_sub(1);
                                    ctx.state.selected_session_id =
                                        Some(ctx.state.sessions[next].id);
                                    ctx.ensure_selected_visible_smooth();
                                    ctx.invalidate();
                                }
                            } else {
                                let cap = ctx.visible_row_capacity();
                                ctx.state.move_selection(-1, cap);
                                ctx.ensure_selected_visible_smooth();
                                ctx.persist_active_session_view();
                                if ctx.preview_pinned {
                                    reveal_preview = ctx.sync_pinned_preview();
                                }
                                ctx.invalidate();
                            }
                        }
                        VK_DOWN => {
                            if ctx.viewing_templates_list() {
                                if !ctx.state.templates.is_empty() {
                                    let cur = ctx
                                        .state
                                        .selected_template_id
                                        .and_then(|id| {
                                            ctx.state.templates.iter().position(|t| t.id == id)
                                        })
                                        .unwrap_or(0);
                                    let next = (cur + 1).min(ctx.state.templates.len() - 1);
                                    ctx.state.selected_template_id =
                                        Some(ctx.state.templates[next].id);
                                    ctx.ensure_selected_visible_smooth();
                                    ctx.invalidate();
                                }
                            } else if ctx.state.active_tab == ActiveTab::Sessions
                                && ctx.state.active_session.is_none()
                            {
                                if !ctx.state.sessions.is_empty() {
                                    let cur = ctx
                                        .state
                                        .selected_session_id
                                        .and_then(|id| {
                                            ctx.state.sessions.iter().position(|s| s.id == id)
                                        })
                                        .unwrap_or(0);
                                    let next = (cur + 1).min(ctx.state.sessions.len() - 1);
                                    ctx.state.selected_session_id =
                                        Some(ctx.state.sessions[next].id);
                                    ctx.ensure_selected_visible_smooth();
                                    ctx.invalidate();
                                }
                            } else {
                                let cap = ctx.visible_row_capacity();
                                ctx.state.move_selection(1, cap);
                                ctx.ensure_selected_visible_smooth();
                                ctx.persist_active_session_view();
                                if ctx.preview_pinned {
                                    reveal_preview = ctx.sync_pinned_preview();
                                }
                                ctx.invalidate();
                            }
                        }
                        VK_S if !is_repeat && ctx.state.active_tab == ActiveTab::History => {
                            ctx.save_current_session();
                        }
                        VK_F2 if !is_repeat => {
                            let shift_down = unsafe { GetKeyState(i32::from(VK_SHIFT)) } < 0;
                            if ctx.state.active_tab == ActiveTab::Sessions
                                && ctx.state.active_session.is_none()
                            {
                                if let Some(sid) = ctx.state.selected_session_id {
                                    focus_edit = ctx.begin_rename_session(sid);
                                }
                            } else if shift_down
                                && let Some(item) = ctx.state.selected_item().cloned()
                                && !item.is_sensitive
                            {
                                let note = ctx
                                    .client
                                    .as_mut()
                                    .and_then(|c| c.get_clip_note(item.id).ok())
                                    .unwrap_or_default();
                                ctx.hide_preview();
                                ctx.dismiss_autocomplete();
                                ctx.view_stack.open_overlay(
                                    crate::view_router::OverlaySheet::ClipNote(
                                        crate::view_router::ClipNoteSheetState {
                                            clip_id: item.id,
                                            note,
                                        },
                                    ),
                                );
                                ctx.sync_subview_controls();
                                ctx.invalidate();
                            } else {
                                ctx.open_quick_edit_selected();
                            }
                        }
                        VK_P if !is_repeat && ctx.state.active_session.is_none() => {
                            ctx.toggle_pin_selected();
                            ctx.invalidate();
                        }
                        VK_Q if !is_repeat => {
                            ctx.toggle_queue_selected();
                        }
                        0x59 /* VK_Y */ if !is_repeat && ctx.is_queue_res_bar_visible() => {
                            ctx.handle_queue_resolution_action(0);
                        }
                        0x4B /* VK_K */ if !is_repeat && ctx.is_queue_res_bar_visible() => {
                            ctx.handle_queue_resolution_action(1);
                        }
                        VK_T if !is_repeat => {
                            let shift_down = unsafe { GetKeyState(i32::from(VK_SHIFT)) } < 0;
                            if shift_down {
                                if let Some((id, preview)) = ctx
                                    .state
                                    .selected_item()
                                    .filter(|i| {
                                        !i.is_sensitive
                                            && matches!(
                                                i.kind,
                                                WireClipKind::Text
                                                    | WireClipKind::RichText
                                                    | WireClipKind::Table
                                            )
                                    })
                                    .map(|i| (i.id, i.preview.clone()))
                                {
                                    let body = ctx
                                        .client
                                        .as_mut()
                                        .and_then(|c| c.get_clip_body(id).ok())
                                        .unwrap_or_else(|| preview.clone());
                                    match crate::sticker::spawn_sticker_process(&preview, &body) {
                                        Ok(()) => {
                                            ctx.state.notice =
                                                Some("Opened floating sticker".to_owned());
                                        }
                                        Err(e) => {
                                            ctx.state.notice = Some(format!("Sticker failed: {e}"));
                                        }
                                    }
                                    ctx.invalidate();
                                }
                            } else if let Some(item) = ctx.state.selected_item()
                                && !item.is_sensitive
                                && matches!(item.kind, WireClipKind::Text | WireClipKind::RichText)
                            {
                                paste_id = Some(PasteAction::Translate {
                                    id: item.id,
                                    target_lang: None,
                                });
                            }
                        }
                        VK_M if !is_repeat => {
                            ctx.toggle_mini_mode();
                        }
                        VK_B if !is_repeat => {
                            ctx.state.privacy_blur = !ctx.state.privacy_blur;
                            if ctx.state.privacy_blur {
                                ctx.hide_preview();
                            }
                            ctx.invalidate();
                        }
                        VK_E if !is_repeat => {
                            if ctx.state.capture == CaptureMode::Disabled {
                                ctx.toggle_capture();
                                ctx.invalidate();
                            } else {
                                ctx.open_quick_edit_selected();
                            }
                        }
                        0x56 /* VK_V */ if !is_repeat => {
                            let ctrl_down = unsafe { GetKeyState(i32::from(VK_CONTROL)) } < 0;
                            let shift_down = unsafe { GetKeyState(i32::from(VK_SHIFT)) } < 0;
                            if ctrl_down
                                && shift_down
                                && let Some(id) = ctx.state.selected_id
                            {
                                paste_id = Some(PasteAction::PlainText(id));
                            }
                        }
                        VK_RETURN if !is_repeat => {
                            if let Some(ws_cmd) =
                                clipvaz_core::workspace::parse_workspace_command(&ctx.state.query)
                            {
                                match ws_cmd {
                                    clipvaz_core::workspace::WorkspaceCommand::ToggleCleanMode => {
                                        ctx.toggle_presentation_mode(None);
                                    }
                                    clipvaz_core::workspace::WorkspaceCommand::Switch(arg) => {
                                        if arg.is_empty() {
                                            ctx.cycle_workspace();
                                        } else if let Some(target_id) = ctx
                                            .workspaces
                                            .iter()
                                            .find(|w| {
                                                w.id.eq_ignore_ascii_case(&arg)
                                                    || w.name.eq_ignore_ascii_case(&arg)
                                                    || w.name.to_ascii_lowercase().starts_with(&arg)
                                            })
                                            .map(|w| w.id.clone())
                                        {
                                            ctx.switch_workspace_safe(&target_id);
                                        } else {
                                            ctx.state.notice =
                                                Some(format!("Workspace '{arg}' not found"));
                                        }
                                    }
                                }
                                ctx.state.query.clear();
                                if !ctx.edit_hwnd.is_null() {
                                    unsafe { SetWindowTextW(ctx.edit_hwnd, w!("")) };
                                }
                                ctx.dismiss_autocomplete();
                                ctx.invalidate();
                            } else if let Some(card) = ctx.translation_card.as_ref()
                                && !card.running
                                && !card.text.is_empty()
                            {
                                let shift_down = unsafe { GetKeyState(i32::from(VK_SHIFT)) } < 0;
                                cmd_paste = Some((card.text.clone(), shift_down));
                                ctx.translation_card = None;
                                ctx.invalidate();
                            } else if let Some(ref cmd) = ctx.command_result {
                                match cmd.action {
                                    clipvaz_core::mini_tools::CommandAction::OpenScratchpad => {
                                        let seed = cmd.output.clone();
                                        let _ = crate::sticker::spawn_floating_note_process(&seed);
                                        ctx.state.query.clear();
                                        ctx.command_result = None;
                                        ctx.autocomplete = None;
                                        unsafe { PostMessageW(hwnd, WM_CLOSE, 0, 0) };
                                        return 0;
                                    }
                                    clipvaz_core::mini_tools::CommandAction::PickColor
                                    | clipvaz_core::mini_tools::CommandAction::SnipOcr
                                    | clipvaz_core::mini_tools::CommandAction::SnipImage
                                    | clipvaz_core::mini_tools::CommandAction::LanReceiveQr => {
                                        screen_tool_action = Some(cmd.action);
                                    }
                                    clipvaz_core::mini_tools::CommandAction::PasteText => {
                                        if !cmd.output.is_empty() {
                                            cmd_paste =
                                                Some((cmd.output.clone(), cmd.is_sensitive));
                                        }
                                    }
                                }
                            } else if ctx.viewing_templates_list() {
                                use_template_id = ctx.state.selected_template_id;
                            } else if ctx.state.active_tab == ActiveTab::Sessions
                                && ctx.state.active_session.is_none()
                            {
                                if let Some(sid) = ctx.state.selected_session_id {
                                    ctx.open_session(sid);
                                }
                            } else {
                                let ctrl_down = unsafe { GetKeyState(i32::from(VK_CONTROL)) } < 0;
                                let shift_down = unsafe { GetKeyState(i32::from(VK_SHIFT)) } < 0;
                                if ctrl_down && let Some(head_id) = ctx.state.queue.peek() {
                                    if ctx.state.queue.pending().is_some() {
                                        ctx.state.notice = Some(
                                            "Confirm or skip pending field first (Y / K)".to_owned(),
                                        );
                                        ctx.invalidate();
                                    } else {
                                        paste_id = Some(PasteAction::QueueNext {
                                            id: head_id,
                                            queue_version: ctx.state.queue.version(),
                                        });
                                    }
                                } else if ctx.state.multi_selected.len() >= 2 {
                                    let ids = std::mem::take(&mut ctx.state.multi_selected);
                                    let mut parts = Vec::with_capacity(ids.len());
                                    for mid in ids {
                                        let preview_opt = ctx
                                            .state
                                            .items
                                            .iter()
                                            .find(|i| i.id == mid && !i.is_sensitive)
                                            .map(|i| i.preview.clone());
                                        if let Some(preview) = preview_opt {
                                            let txt = ctx
                                                .client
                                                .as_mut()
                                                .and_then(|c| c.get_clip_body(mid).ok())
                                                .unwrap_or(preview);
                                            parts.push(txt);
                                        }
                                    }
                                    let refs: Vec<&str> = parts.iter().map(String::as_str).collect();
                                    let merged =
                                        clipvaz_core::multi_select::merge_selected_texts(&refs, "\n");
                                    ctx.state.notice = None;
                                    if !merged.is_empty() {
                                        cmd_paste = Some((merged, false));
                                    }
                                    ctx.invalidate();
                                } else if let Some(id) = ctx.state.selected_id {
                                    paste_id = Some(if shift_down {
                                        if ctx.target_is_terminal {
                                            PasteAction::SafeOneLine(id)
                                        } else {
                                            PasteAction::PlainText(id)
                                        }
                                    } else {
                                        PasteAction::Default(id)
                                    });
                                }
                            }
                        }
                        0x31..=0x39 if !is_repeat => {
                            let ctrl_down = unsafe { GetKeyState(i32::from(VK_CONTROL)) } < 0;
                            if ctrl_down
                                && let Some(id) = ctx.visible_clip_id_at_slot((vk - 0x31) as usize)
                            {
                                paste_id = Some(PasteAction::Default(id));
                            }
                        }
                        VK_DELETE if !is_repeat => {
                            if ctx.viewing_templates_list() {
                                ctx.delete_selected_template();
                            } else if ctx.state.active_tab == ActiveTab::Sessions
                                && ctx.state.active_session.is_none()
                            {
                                ctx.delete_selected_session();
                            } else {
                                ctx.delete_selected();
                                ctx.invalidate();
                            }
                        }
                        0x43 /* VK_C */ if !is_repeat => {
                            let ctrl_down = unsafe { GetKeyState(i32::from(VK_CONTROL)) } < 0;
                            if ctrl_down
                                && let Some(ref ov) = ctx.ocr_overlay
                                && !ov.selected.is_empty()
                            {
                                let txt = clipvaz_core::ocr_layout::extract_selected_text(
                                    &ov.doc,
                                    &ov.selected,
                                );
                                if !txt.is_empty() {
                                    drop(ctx);
                                    crate::popup_menus::copy_text_only_reentrant_safe(cell, txt);
                                    let mut ctx = cell.borrow_mut();
                                    ctx.state.notice = Some("Copied selected OCR text".to_owned());
                                    ctx.invalidate();
                                    return 0;
                                }
                            }
                        }
                        VK_F5 if !is_repeat => {
                            ctx.reconnect_and_refresh();
                            ctx.invalidate();
                        }
                        VK_APPS if !is_repeat => {
                            let mut pt = POINT {
                                x: ctx.dip(MARGIN_DIP + 24),
                                y: ctx.dip(LIST_TOP_DIP + 16),
                            };
                            unsafe { ClientToScreen(hwnd, &mut pt) };
                            open_item_menu_at = Some((pt.x, pt.y));
                        }
                        VK_OEM_5 if !is_repeat => {
                            let ctrl_down = unsafe { GetKeyState(i32::from(VK_CONTROL)) } < 0;
                            if ctrl_down {
                                reveal_preview = ctx.toggle_dual_pane_preview();
                                ctx.invalidate();
                            }
                        }
                        VK_SPACE | 0xBF if !is_repeat && !ctx.edit_hwnd.is_null() => {
                            ctx.caret_visible = true;
                            focus_edit = Some(ctx.edit_hwnd);
                            ctx.invalidate();
                        }
                        _ => {}
                    }
                }
            }
            if let Some(st_action) = screen_tool_action {
                execute_screen_tool_reentrant_safe(cell, st_action);
                return 0;
            }
            if let Some((out, is_sensitive)) = cmd_paste {
                if is_sensitive {
                    paste_sensitive_ephemeral_reentrant_safe(cell, out);
                } else {
                    paste_text_reentrant_safe(cell, out);
                }
            }
            if let Some(tid) = use_template_id {
                use_template_reentrant_safe(cell, tid);
            }
            if let Some((mx, my)) = open_item_menu_at {
                paste_id = show_item_menu_reentrant_safe(cell, mx, my);
            }
            if let Some(phwnd) = reveal_preview {
                unsafe {
                    UpdateWindow(phwnd);
                    let _ = DwmFlush();
                    set_dwm_cloak(phwnd, false);
                }
            }
            if let Some(eh) = focus_edit {
                unsafe { SetFocus(eh) };
            }
            if let Some(action) = paste_id {
                execute_paste_action_reentrant_safe(cell, action);
            }
            0
        }
        WM_MOUSEWHEEL => {
            let delta = ((wparam >> 16) & 0xFFFF) as i16 as f32;
            let mut ctx = cell.borrow_mut();
            if matches!(ctx.view_stack.current(), crate::view_router::Route::Settings)
                && !ctx.view_stack.has_overlay()
            {
                let max_sc = ctx.settings_max_scroll_px.get();
                if max_sc > 0 {
                    let step = -((delta / 120.0) * ctx.dip(48) as f32) as i32;
                    ctx.settings_scroll_px = (ctx.settings_scroll_px + step).clamp(0, max_sc);
                    ctx.invalidate();
                }
                return 0;
            }
            if matches!(
                ctx.view_stack.current(),
                crate::view_router::Route::LegalDoc(_)
            ) && !ctx.view_stack.has_overlay()
            {
                let max_sc = ctx.legal_max_scroll_px.get();
                if max_sc > 0 {
                    let step = -((delta / 120.0) * ctx.dip(48) as f32) as i32;
                    ctx.legal_scroll_px = (ctx.legal_scroll_px + step).clamp(0, max_sc);
                    ctx.invalidate();
                }
                return 0;
            }
            if ctx.is_category_bar_visible() {
                let mut pt = POINT {
                    x: (lparam & 0xFFFF) as i16 as i32,
                    y: ((lparam >> 16) & 0xFFFF) as i16 as i32,
                };
                unsafe { windows_sys::Win32::Graphics::Gdi::ScreenToClient(ctx.hwnd, &mut pt) };
                let bar_top = ctx.dip(LIST_TOP_DIP) - ctx.dip(2);
                let list_top = ctx.effective_list_top_px();
                if pt.y >= bar_top && pt.y < list_top {
                    let mut rc = RECT::default();
                    unsafe { GetClientRect(ctx.hwnd, &mut rc) };
                    let cat = CategoryBarLayout::compute(
                        CategoryBarParams {
                            width: rc.right,
                            margin: ctx.dip(MARGIN_DIP),
                            top: bar_top,
                            counts: ctx.state.category_counts,
                            active_filter: ctx.current_effective_category(),
                            is_id: ctx.state.is_id(),
                            scroll_x: ctx.category_scroll_px,
                        },
                        |v| ctx.dip(v),
                    );
                    let step = -((delta / 120.0) * ctx.dip(56) as f32) as i32;
                    ctx.category_scroll_px = (ctx.category_scroll_px + step).clamp(0, cat.max_scroll_px);
                    ctx.invalidate();
                    return 0;
                }
            }
            let step_px = -(delta / 120.0) * ctx.dip(84) as f32;
            let next = ctx.scroll_target_px + step_px;
            ctx.scroll_to_px(next);
            ctx.invalidate();
            0
        }
        // Horizontal wheel / trackpad 2-finger swipe pans overflowing category filter pills.
        0x020E /* WM_MOUSEHWHEEL */ => {
            let delta = ((wparam >> 16) & 0xFFFF) as i16 as f32;
            let mut ctx = cell.borrow_mut();
            if ctx.is_category_bar_visible() {
                let mut pt = POINT {
                    x: (lparam & 0xFFFF) as i16 as i32,
                    y: ((lparam >> 16) & 0xFFFF) as i16 as i32,
                };
                unsafe { windows_sys::Win32::Graphics::Gdi::ScreenToClient(ctx.hwnd, &mut pt) };
                let bar_top = ctx.dip(LIST_TOP_DIP) - ctx.dip(2);
                let list_top = ctx.effective_list_top_px();
                if pt.y >= bar_top && pt.y < list_top {
                    let mut rc = RECT::default();
                    unsafe { GetClientRect(ctx.hwnd, &mut rc) };
                    let cat = CategoryBarLayout::compute(
                        CategoryBarParams {
                            width: rc.right,
                            margin: ctx.dip(MARGIN_DIP),
                            top: bar_top,
                            counts: ctx.state.category_counts,
                            active_filter: ctx.current_effective_category(),
                            is_id: ctx.state.is_id(),
                            scroll_x: ctx.category_scroll_px,
                        },
                        |v| ctx.dip(v),
                    );
                    let step = ((delta / 120.0) * ctx.dip(64) as f32) as i32;
                    ctx.category_scroll_px = (cat.scroll_x + step).clamp(0, cat.max_scroll_px);
                    ctx.invalidate();
                }
            }
            0
        }
        WM_LBUTTONDOWN => {
            let x = (lparam & 0xFFFF) as i16 as i32;
            let y = ((lparam >> 16) & 0xFFFF) as i16 as i32;
            let mut ctx = cell.borrow_mut();
            ctx.drag_origin = None;
            ctx.search_drag_origin = None;
            ctx.cat_drag_origin = None;
            ctx.drag_consumed_click = false;
            if ctx.is_category_bar_visible() {
                let tab_bottom = ctx.dip(LIST_TOP_DIP);
                if y >= tab_bottom && y < tab_bottom + ctx.dip(CATEGORY_BAR_HEIGHT_DIP) {
                    let mut rc = RECT::default();
                    unsafe { GetClientRect(ctx.hwnd, &mut rc) };
                    let cat = CategoryBarLayout::compute(
                        CategoryBarParams {
                            width: rc.right,
                            margin: ctx.dip(MARGIN_DIP),
                            top: tab_bottom - ctx.dip(2),
                            counts: ctx.state.category_counts,
                            active_filter: ctx.current_effective_category(),
                            is_id: ctx.state.is_id(),
                            scroll_x: ctx.category_scroll_px,
                        },
                        |v| ctx.dip(v),
                    );
                    let on_nav = rect_contains(cat.clear_rect, x, y)
                        || cat.scroll_left_rect.is_some_and(|r| rect_contains(r, x, y))
                        || cat.scroll_right_rect.is_some_and(|r| rect_contains(r, x, y));
                    if !on_nav && cat.max_scroll_px > 0 && rect_contains(cat.chips_clip, x, y) {
                        ctx.cat_drag_origin = Some((x, ctx.category_scroll_px));
                    }
                    return 0;
                }
            }
            if ctx.state.mini_mode && y < ctx.dip(SEARCH_BAR_HEIGHT_DIP) {
                let hdr = ctx.header_buttons_rects();
                if x < hdr.mini_mode.left {
                    ctx.search_drag_origin = Some((x, y));
                    return 0;
                }
            }
            if let Some(pill_rc) = ctx.ws_pill_rect.get()
                && x >= pill_rc.left
                && x <= pill_rc.right
                && y >= pill_rc.top
                && y <= pill_rc.bottom
            {
                drop(ctx);
                crate::popup_menus::show_workspace_footer_popover_reentrant_safe(cell, pill_rc);
                return 0;
            }
            if !ctx.viewing_sessions_list()
                && !ctx.viewing_templates_list()
                && let Some((id, row_top, row_bottom)) = ctx.row_at_y(y)
            {
                let pr = ctx.row_pin_button_rect(row_top, row_bottom);
                let on_pin = ctx.state.active_session.is_none()
                    && x >= pr.left
                    && x <= pr.right
                    && y >= pr.top
                    && y <= pr.bottom;
                let is_sens = ctx
                    .state
                    .items
                    .iter()
                    .find(|it| it.id == id)
                    .is_some_and(|it| it.is_sensitive);
                if !on_pin && !is_sens {
                    ctx.drag_origin = Some((id, x, y));
                }
            }
            0
        }
        WM_MOUSEMOVE => {
            unsafe { KillTimer(hwnd, PREVIEW_LEAVE_TIMER_ID) };
            let x = (lparam & 0xFFFF) as i16 as i32;
            let y = ((lparam >> 16) & 0xFFFF) as i16 as i32;
            let (start_drag_id, start_window_drag) = {
                let mut ctx = cell.borrow_mut();
                if let Some((dx, start_scroll)) = ctx.cat_drag_origin {
                    let delta_x = x - dx;
                    if ctx.drag_consumed_click || delta_x.abs() >= 5 {
                        ctx.drag_consumed_click = true;
                        let mut rc = RECT::default();
                        unsafe { GetClientRect(ctx.hwnd, &mut rc) };
                        let cat = CategoryBarLayout::compute(
                            CategoryBarParams {
                                width: rc.right,
                                margin: ctx.dip(MARGIN_DIP),
                                top: ctx.dip(LIST_TOP_DIP) - ctx.dip(2),
                                counts: ctx.state.category_counts,
                                active_filter: ctx.current_effective_category(),
                                is_id: ctx.state.is_id(),
                                scroll_x: start_scroll,
                            },
                            |v| ctx.dip(v),
                        );
                        let next = (start_scroll - delta_x).clamp(0, cat.max_scroll_px);
                        if next != ctx.category_scroll_px {
                            ctx.category_scroll_px = next;
                            ctx.invalidate();
                        }
                    }
                    return 0;
                }
                if let Some((dx, dy)) = ctx.search_drag_origin
                    && ((x - dx).abs() >= 6 || (y - dy).abs() >= 6)
                {
                    ctx.search_drag_origin = None;
                    ctx.drag_consumed_click = true;
                    (None, true)
                } else if let Some((id, dx, dy)) = ctx.drag_origin
                    && ((x - dx).abs() >= 6 || (y - dy).abs() >= 6)
                {
                    ctx.drag_origin = None;
                    ctx.drag_consumed_click = true;
                    ctx.hide_preview();
                    ctx.in_menu = true;
                    (Some(id), false)
                } else {
                    (None, false)
                }
            };
            if start_window_drag {
                unsafe {
                    ReleaseCapture();
                    SendMessageW(hwnd, WM_NCLBUTTONDOWN, HTCAPTION as WPARAM, 0);
                }
                return 0;
            }
            if let Some(drag_id) = start_drag_id {
                let (staged, fade_during_drag) = {
                    let mut ctx = cell.borrow_mut();
                    let s = ctx
                        .client
                        .as_mut()
                        .and_then(|c| c.prepare_drag_export(drag_id).ok());
                    (s, !ctx.state.mini_mode)
                };
                if let Some((text, file_path)) = staged {
                    // Dim popup opacity during OLE drag (except Mini Mode) so drop targets stay clear.
                    const GWL_EXSTYLE: i32 = -20;
                    let orig_ex = if fade_during_drag {
                        let ex = unsafe { GetWindowLongPtrW(hwnd, GWL_EXSTYLE) };
                        unsafe {
                            SetWindowLongPtrW(hwnd, GWL_EXSTYLE, ex | WS_EX_LAYERED as isize);
                            SetLayeredWindowAttributes(hwnd, 0, 96, LWA_ALPHA);
                        }
                        Some(ex)
                    } else {
                        None
                    };
                    let _ =
                        crate::ole_drag::run_copy_only_drag(text.as_deref(), file_path.as_deref());
                    if let Some(ex) = orig_ex {
                        unsafe {
                            SetLayeredWindowAttributes(hwnd, 0, 255, LWA_ALPHA);
                            if (ex & WS_EX_LAYERED as isize) == 0 {
                                SetWindowLongPtrW(hwnd, GWL_EXSTYLE, ex);
                            }
                        }
                    }
                }
                let mut ctx = cell.borrow_mut();
                ctx.in_menu = false;
                ctx.invalidate();
                return 0;
            }
            let reveal_preview = {
                let mut ctx = cell.borrow_mut();
                if !ctx.tracking_mouse {
                    let mut tme = TRACKMOUSEEVENT {
                        cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                        dwFlags: TME_LEAVE,
                        hwndTrack: hwnd,
                        dwHoverTime: 0,
                    };
                    unsafe { TrackMouseEvent(&mut tme) };
                    ctx.tracking_mouse = true;
                }
                if !ctx.view_stack.is_main_list() || ctx.view_stack.has_overlay() {
                    if ctx.hover_more_target.take().is_some() {
                        unsafe { KillTimer(hwnd, HOVER_MENU_OPEN_TIMER_ID) };
                    }
                    ctx.hide_preview();
                    None
                } else {
                let hdr = ctx.header_buttons_rects();
                let on_mini = rect_contains(hdr.mini_mode, x, y);
                let on_settings = rect_contains(hdr.settings, x, y);
                let on_close = rect_contains(hdr.close, x, y);
                let hdr_changed = ctx.mini_btn_hovered != on_mini
                    || ctx.settings_hovered != on_settings
                    || ctx.close_btn_hovered != on_close;
                if ctx.viewing_templates_list() {
                    let hit_tpl = ctx.template_at_y(y);
                    if ctx.state.hover_template_id != hit_tpl || hdr_changed {
                        ctx.state.hover_template_id = hit_tpl;
                        if let Some(tid) = hit_tpl {
                            ctx.state.selected_template_id = Some(tid);
                        }
                        ctx.mini_btn_hovered = on_mini;
                        ctx.settings_hovered = on_settings;
                        ctx.close_btn_hovered = on_close;
                        ctx.invalidate();
                    }
                    None
                } else if ctx.state.active_tab == ActiveTab::Sessions
                    && ctx.state.active_session.is_none()
                {
                    let hit_sess = ctx.session_at_y(y);
                    if ctx.state.hover_session_id != hit_sess || hdr_changed {
                        ctx.state.hover_session_id = hit_sess;
                        if let Some(sid) = hit_sess {
                            ctx.state.selected_session_id = Some(sid);
                        }
                        ctx.mini_btn_hovered = on_mini;
                        ctx.settings_hovered = on_settings;
                        ctx.close_btn_hovered = on_close;
                        ctx.invalidate();
                    }
                    None
                } else if ctx.command_result.is_some()
                    || ctx.autocomplete.is_some()
                    || ctx.scratchpad_active
                {
                    if ctx.hover_more_target.take().is_some() {
                        unsafe { KillTimer(hwnd, HOVER_MENU_OPEN_TIMER_ID) };
                    }
                    if !ctx.scratchpad_active {
                        ctx.hide_preview();
                    }
                    if hdr_changed {
                        ctx.mini_btn_hovered = on_mini;
                        ctx.settings_hovered = on_settings;
                        ctx.close_btn_hovered = on_close;
                        ctx.invalidate();
                    }
                    None
                } else {
                    let hit_row = ctx.row_at_y(y);
                    let hit = hit_row.map(|(id, _, _)| id);
                    let hit_bounds = hit_row.map(|(_, top, bot)| (top, bot));
                    // Hover Contextual Popover on `•••` (120 ms open delay, zero extra click).
                    if let Some((id, rtop, rbot)) = hit_row
                        && !ctx.in_menu
                    {
                        let mut rc = RECT::default();
                        unsafe { GetClientRect(hwnd, &mut rc) };
                        let inset = ctx.dip(ROW_INSET_DIP);
                        let rrect = RECT {
                            left: inset,
                            top: rtop,
                            right: rc.right - inset,
                            bottom: rbot,
                        };
                        let (_, more_rect) =
                            row_action_rects(rrect, ctx.ctrl_held, |v| ctx.dip(v));
                        if rect_contains(more_rect, x, y) {
                            let target = (id, more_rect.left, more_rect.bottom);
                            if ctx.hover_more_target != Some(target) {
                                ctx.hover_more_target = Some(target);
                                unsafe { SetTimer(hwnd, HOVER_MENU_OPEN_TIMER_ID, 120, None) };
                            }
                        } else if ctx.hover_more_target.take().is_some() {
                            unsafe { KillTimer(hwnd, HOVER_MENU_OPEN_TIMER_ID) };
                        }
                    } else if ctx.hover_more_target.take().is_some() {
                        unsafe { KillTimer(hwnd, HOVER_MENU_OPEN_TIMER_ID) };
                    }
                    if ctx.state.hover_id != hit || hdr_changed {
                        ctx.state.hover_id = hit;
                        if let Some(id) = hit {
                            ctx.state.selected_id = Some(id);
                        }
                        ctx.mini_btn_hovered = on_mini;
                        ctx.settings_hovered = on_settings;
                        ctx.close_btn_hovered = on_close;
                        let reveal = ctx.sync_hover_preview(hit_bounds);
                        ctx.invalidate();
                        reveal
                    } else {
                        None
                    }
                }
                }
            };
            // Paint -> DwmFlush -> uncloak newly shown preview AFTER dropping RefCell borrow.
            if let Some(phwnd) = reveal_preview {
                unsafe {
                    UpdateWindow(phwnd);
                    let _ = DwmFlush();
                    set_dwm_cloak(phwnd, false);
                }
            }
            0
        }
        WM_MOUSELEAVE => {
            if let Ok(mut ctx) = cell.try_borrow_mut() {
                ctx.tracking_mouse = false;
                // Give a 320 ms grace window so the cursor can cross calmly into preview_hwnd.
                unsafe { SetTimer(hwnd, PREVIEW_LEAVE_TIMER_ID, PREVIEW_LEAVE_DELAY_MS, None) };
            }
            0
        }
        WM_LBUTTONUP => {
            {
                let mut ctx = cell.borrow_mut();
                ctx.drag_origin = None;
                ctx.search_drag_origin = None;
                ctx.cat_drag_origin = None;
                if ctx.drag_consumed_click {
                    ctx.drag_consumed_click = false;
                    return 0;
                }
            }
            let x = (lparam & 0xFFFF) as i16 as i32;
            let y = ((lparam >> 16) & 0xFFFF) as i16 as i32;
            // Single-Window ViewStack: intercept clicks when a Sub-View or Overlay Sheet is active.
            let subview_hit = {
                let ctx = cell.borrow();
                if !ctx.view_stack.is_main_list() || ctx.view_stack.has_overlay() {
                    let hit = ctx
                        .subview_hits
                        .borrow()
                        .iter()
                        .find(|(r, _)| rect_contains(*r, x, y))
                        .map(|(_, h)| h.clone());
                    Some(hit)
                } else {
                    None
                }
            };
            if let Some(hit_opt) = subview_hit {
                if let Some(hit) = hit_opt {
                    crate::popup_menus::execute_subview_hit_reentrant_safe(cell, hit);
                }
                return 0;
            }
            let mut paste_id = None;
            let mut open_item_menu_pt = None;
            let mut use_template_id = None;
            let mut create_new_template = false;
            let mut focus_target = None;
            let mut open_settings = false;
            let mut close_popup = false;
            let mut ac_exec_paste: Option<(String, bool)> = None;
            let mut ac_exec_screen: Option<clipvaz_core::mini_tools::CommandAction> = None;
            {
                let mut ctx = cell.borrow_mut();
                if ctx.state.items.is_empty() && ctx.view_stack.is_main_list() {
                    let m = ctx.dip(MARGIN_DIP);
                    let list_top = ctx.effective_list_top_px();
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
                        if rect_contains(btn_rc, x, y) {
                            ctx.state.notice = Some("Reconnecting to Clipvaz…".to_owned());
                            ctx.reconnect_and_refresh();
                            ctx.invalidate();
                            return 0;
                        }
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
                        if rect_contains(btn_rc, x, y) {
                            ctx.toggle_capture();
                            ctx.invalidate();
                            return 0;
                        }
                    }
                }
                if ctx.autocomplete.is_some() {
                    let hit_idx = ctx
                        .autocomplete_rects
                        .borrow()
                        .iter()
                        .position(|&r| rect_contains(r, x, y));
                    let in_bounds = rect_contains(ctx.autocomplete_bounds.get(), x, y);
                    if let Some(idx) = hit_idx {
                        let should_exec = ctx.accept_autocomplete(idx, true);
                        if should_exec && let Some(ref cmd) = ctx.command_result {
                            match cmd.action {
                                clipvaz_core::mini_tools::CommandAction::OpenScratchpad => {
                                    let seed = cmd.output.clone();
                                    let _ = crate::sticker::spawn_floating_note_process(&seed);
                                    ctx.state.query.clear();
                                    ctx.command_result = None;
                                    ctx.autocomplete = None;
                                    unsafe { PostMessageW(hwnd, WM_CLOSE, 0, 0) };
                                    return 0;
                                }
                                clipvaz_core::mini_tools::CommandAction::PickColor
                                | clipvaz_core::mini_tools::CommandAction::SnipOcr
                                | clipvaz_core::mini_tools::CommandAction::SnipImage
                                | clipvaz_core::mini_tools::CommandAction::LanReceiveQr => {
                                    ac_exec_screen = Some(cmd.action);
                                }
                                clipvaz_core::mini_tools::CommandAction::PasteText => {
                                    if !cmd.output.is_empty() {
                                        ac_exec_paste =
                                            Some((cmd.output.clone(), cmd.is_sensitive));
                                    }
                                }
                            }
                        }
                    } else if !in_bounds {
                        ctx.dismiss_autocomplete();
                    }
                    if ac_exec_paste.is_none() && ac_exec_screen.is_none() {
                        return 0;
                    }
                    if let Some(st_action) = ac_exec_screen {
                        drop(ctx);
                        execute_screen_tool_reentrant_safe(cell, st_action);
                        return 0;
                    }
                    if let Some((out, is_sens)) = ac_exec_paste {
                        drop(ctx);
                        if is_sens {
                            paste_sensitive_ephemeral_reentrant_safe(cell, out);
                        } else {
                            paste_text_reentrant_safe(cell, out);
                        }
                        return 0;
                    }
                }
                let mut rc = RECT::default();
                unsafe { GetClientRect(ctx.hwnd, &mut rc) };
                let sec_top = ctx.dip(SECTION_TOP_DIP);
                let tab_bottom = ctx.dip(LIST_TOP_DIP);
                let list_top = ctx.effective_list_top_px();
                let m = ctx.dip(MARGIN_DIP);
                if let Some(cmd) = ctx.command_result.clone() {
                    let inset = ctx.dip(ROW_INSET_DIP);
                    let footer_top = rc.bottom - ctx.dip(FOOTER_HEIGHT_DIP);
                    let card_rc = RECT {
                        left: inset,
                        top: list_top + ctx.dip(4),
                        right: rc.right - inset,
                        bottom: (list_top + ctx.dip(4 + 58)).min(footer_top - ctx.dip(4)),
                    };
                    if rect_contains(card_rc, x, y) {
                        match cmd.action {
                            clipvaz_core::mini_tools::CommandAction::OpenScratchpad => {
                                let seed = cmd.output.clone();
                                let _ = crate::sticker::spawn_floating_note_process(&seed);
                                ctx.state.query.clear();
                                ctx.command_result = None;
                                ctx.autocomplete = None;
                                unsafe { PostMessageW(hwnd, WM_CLOSE, 0, 0) };
                                return 0;
                            }
                            clipvaz_core::mini_tools::CommandAction::PickColor
                            | clipvaz_core::mini_tools::CommandAction::SnipOcr
                            | clipvaz_core::mini_tools::CommandAction::SnipImage
                            | clipvaz_core::mini_tools::CommandAction::LanReceiveQr => {
                                drop(ctx);
                                execute_screen_tool_reentrant_safe(cell, cmd.action);
                                return 0;
                            }
                            clipvaz_core::mini_tools::CommandAction::PasteText => {
                                if !cmd.output.is_empty() {
                                    drop(ctx);
                                    if cmd.is_sensitive {
                                        paste_sensitive_ephemeral_reentrant_safe(cell, cmd.output);
                                    } else {
                                        paste_text_reentrant_safe(cell, cmd.output);
                                    }
                                    return 0;
                                }
                            }
                        }
                    }
                }
                // Check Target-Aware Recommended Strip chips first.
                let hit_qres_idx = if ctx.is_queue_res_bar_visible() {
                    ctx.queue_res_rects
                        .borrow()
                        .iter()
                        .position(|r| r.right > r.left && rect_contains(*r, x, y))
                } else {
                    None
                };
                if let Some(qidx) = hit_qres_idx {
                    ctx.handle_queue_resolution_action(qidx);
                    return 0;
                }
                let hit_rec_id = ctx
                    .recommended_chip_rects
                    .borrow()
                    .iter()
                    .find(|(r, _)| rect_contains(*r, x, y))
                    .map(|(_, id)| *id);
                let hit_row_chip = if hit_rec_id.is_none() {
                    ctx.row_chip_rects
                        .borrow()
                        .iter()
                        .find(|(r, _)| rect_contains(*r, x, y))
                        .map(|(_, t)| t.clone())
                } else {
                    None
                };
                if let Some(rec_id) = hit_rec_id {
                    paste_id = Some(PasteAction::Default(rec_id));
                } else if let Some(chip_target) = hit_row_chip {
                    drop(ctx);
                    let shift_down = unsafe { GetKeyState(i32::from(VK_SHIFT)) } < 0;
                    crate::popup_menus::execute_smart_chip_action_reentrant_safe(
                        cell,
                        chip_target,
                        shift_down,
                    );
                    return 0;
                } else if y < ctx.dip(SEARCH_BAR_HEIGHT_DIP) {
                    let hdr = ctx.header_buttons_rects();
                    if rect_contains(hdr.mini_mode, x, y) {
                        ctx.toggle_mini_mode();
                    } else if rect_contains(hdr.settings, x, y) {
                        open_settings = true;
                    } else if rect_contains(hdr.close, x, y) {
                        close_popup = true;
                    } else if !ctx.edit_hwnd.is_null() {
                        ctx.caret_visible = true;
                        focus_target = Some(ctx.edit_hwnd);
                        ctx.invalidate();
                    }
                } else if y >= sec_top && y < tab_bottom {
                    let active_cat = ctx.current_effective_category();
                    let tabs = TabBarRects::compute(
                        rc.right,
                        m,
                        sec_top,
                        active_cat,
                        |v| ctx.dip(v),
                    );
                    if let Some(sess_id) = ctx.state.active_session.as_ref().map(|s| s.id) {
                        let ren_rc = crate::popup_layout::session_rename_rect(
                            rc.right,
                            m,
                            sec_top,
                            |v| ctx.dip(v),
                        );
                        if rect_contains(ren_rc, x, y) {
                            ctx.begin_rename_session(sess_id);
                        } else if x < (ren_rc.left - ctx.dip(6)).min(m + ctx.dip(140)) {
                            ctx.switch_tab(ActiveTab::Sessions);
                        }
                    } else if tabs
                        .history_clear
                        .is_some_and(|cr| rect_contains(cr, x, y))
                    {
                        ctx.set_category_filter(None);
                    } else if rect_contains(tabs.history, x, y) {
                        if ctx.state.active_tab == ActiveTab::History {
                            ctx.state.category_bar_open = !ctx.state.category_bar_open;
                            ctx.category_scroll_px = 0;
                            ctx.clamp_scroll();
                            ctx.invalidate();
                        } else {
                            ctx.switch_tab(ActiveTab::History);
                        }
                    } else if rect_contains(tabs.pinned, x, y) {
                        ctx.switch_tab(ActiveTab::Pinned);
                    } else if rect_contains(tabs.sessions, x, y) {
                        ctx.switch_tab(ActiveTab::Sessions);
                    } else if rect_contains(tabs.templates, x, y) {
                        ctx.switch_tab(ActiveTab::Templates);
                    } else if ctx.state.active_tab == ActiveTab::Templates
                        && rect_contains(tabs.save, x, y)
                    {
                        create_new_template = true;
                    } else if ctx.state.active_tab == ActiveTab::History
                        && rect_contains(tabs.save, x, y)
                    {
                        ctx.save_current_session();
                    }
                } else if ctx.is_category_bar_visible()
                    && y >= tab_bottom
                    && y < tab_bottom + ctx.dip(CATEGORY_BAR_HEIGHT_DIP)
                {
                    let bar_top = tab_bottom - ctx.dip(2);
                    let active_cat = ctx.current_effective_category();
                    let cat = CategoryBarLayout::compute(
                        CategoryBarParams {
                            width: rc.right,
                            margin: m,
                            top: bar_top,
                            counts: ctx.state.category_counts,
                            active_filter: active_cat,
                            is_id: ctx.state.is_id(),
                            scroll_x: ctx.category_scroll_px,
                        },
                        |v| ctx.dip(v),
                    );
                    if rect_contains(cat.clear_rect, x, y) {
                        if active_cat.is_some() {
                            ctx.set_category_filter(None);
                        } else {
                            ctx.state.category_bar_open = false;
                            ctx.category_scroll_px = 0;
                            ctx.clamp_scroll();
                            ctx.invalidate();
                        }
                    } else if cat.scroll_left_rect.is_some_and(|r| rect_contains(r, x, y)) {
                        ctx.category_scroll_px =
                            (cat.scroll_x - ctx.dip(110)).clamp(0, cat.max_scroll_px);
                        ctx.invalidate();
                    } else if cat.scroll_right_rect.is_some_and(|r| rect_contains(r, x, y)) {
                        ctx.category_scroll_px =
                            (cat.scroll_x + ctx.dip(110)).clamp(0, cat.max_scroll_px);
                        ctx.invalidate();
                    } else if rect_contains(cat.chips_clip, x, y)
                        && let Some(hit_chip) =
                            cat.chips.iter().find(|c| rect_contains(c.rect, x, y))
                    {
                        ctx.set_category_filter(hit_chip.filter);
                    }
                } else if ctx.viewing_templates_list() {
                    if let Some(tid) = ctx.template_at_y(y) {
                        ctx.state.selected_template_id = Some(tid);
                        let icon_right = ctx.dip(ROW_INSET_DIP) + ctx.dip(28);
                        if x <= icon_right {
                            ctx.toggle_template_top(tid);
                        } else {
                            use_template_id = Some(tid);
                        }
                    } else if ctx.state.templates.is_empty() {
                        let cta_rc = RECT {
                            left: m,
                            top: list_top + ctx.dip(60),
                            right: m + ctx.dip(128),
                            bottom: list_top + ctx.dip(88),
                        };
                        if rect_contains(cta_rc, x, y) {
                            create_new_template = true;
                        }
                    }
                } else if ctx.state.active_tab == ActiveTab::Sessions
                    && ctx.state.active_session.is_none()
                {
                    if let Some(sid) = ctx.session_at_y(y) {
                        ctx.state.selected_session_id = Some(sid);
                        let icon_right = ctx.dip(ROW_INSET_DIP) + ctx.dip(28);
                        if x <= icon_right {
                            ctx.toggle_session_top(sid);
                        } else {
                            ctx.open_session(sid);
                        }
                    } else if ctx.state.sessions.is_empty() {
                        let cta_rc = RECT {
                            left: m,
                            top: list_top + ctx.dip(60),
                            right: m + ctx.dip(148),
                            bottom: list_top + ctx.dip(88),
                        };
                        if rect_contains(cta_rc, x, y) {
                            ctx.save_current_session();
                        }
                    }
                } else if let Some((id, row_top, row_bottom)) = ctx.row_at_y(y) {
                    let pr = ctx.row_pin_button_rect(row_top, row_bottom);
                    let clicked_pin = ctx.state.active_session.is_none()
                        && x >= pr.left
                        && x <= pr.right
                        && y >= pr.top
                        && y <= pr.bottom;
                    let is_img_card =
                        ctx.state
                            .items
                            .iter()
                            .find(|it| it.id == id)
                            .is_some_and(|it| {
                                (it.kind == WireClipKind::Image || is_image_file_clip(it))
                                    && !it.is_sensitive
                            });
                    let inset = ctx.dip(ROW_INSET_DIP);
                    let row_rect = RECT {
                        left: inset,
                        top: row_top,
                        right: rc.right - inset,
                        bottom: row_bottom,
                    };
                    let (_, more_rect) = row_action_rects(row_rect, ctx.ctrl_held, |v| ctx.dip(v));
                    let clicked_more = !is_img_card
                        && ctx.state.queue.position_of(id).is_none()
                        && rect_contains(more_rect, x, y);
                    ctx.state.selected_id = Some(id);
                    if clicked_pin {
                        ctx.toggle_pin_selected();
                        ctx.invalidate();
                    } else if clicked_more {
                        let mut pt = POINT {
                            x: more_rect.left,
                            y: more_rect.bottom,
                        };
                        unsafe { ClientToScreen(hwnd, &mut pt) };
                        open_item_menu_pt = Some((pt.x, pt.y));
                    } else {
                        let ctrl_down = unsafe { GetKeyState(i32::from(VK_CONTROL)) } < 0;
                        let shift_down = unsafe { GetKeyState(i32::from(VK_SHIFT)) } < 0;
                        if ctrl_down {
                            if let Some(pos) =
                                ctx.state.multi_selected.iter().position(|&x| x == id)
                            {
                                ctx.state.multi_selected.remove(pos);
                            } else {
                                ctx.state.multi_selected.push(id);
                            }
                            if ctx.state.multi_selected.len() >= 2 && !ctx.preview_edit_hwnd.is_null()
                            {
                                unsafe { ShowWindow(ctx.preview_edit_hwnd, SW_HIDE) };
                            }
                            if !ctx.preview_hwnd.is_null() {
                                unsafe { InvalidateRect(ctx.preview_hwnd, null_mut(), 0) };
                            }
                            let previews: Vec<&str> = ctx
                                .state
                                .multi_selected
                                .iter()
                                .filter_map(|&mid| {
                                    ctx.state
                                        .items
                                        .iter()
                                        .find(|i| i.id == mid && !i.is_sensitive)
                                        .map(|i| i.preview.as_str())
                                })
                                .collect();
                            ctx.state.notice = if ctx.state.multi_selected.is_empty() {
                                None
                            } else if let Some(stats) =
                                clipvaz_core::multi_select::compute_selection_stats(&previews)
                            {
                                Some(format!(
                                    "{} · Enter = Merge",
                                    clipvaz_core::multi_select::format_selection_stats(&stats)
                                ))
                            } else {
                                Some(format!(
                                    "{} selected · Enter = Merge Paste · Esc = Clear",
                                    ctx.state.multi_selected.len()
                                ))
                            };
                            ctx.invalidate();
                        } else {
                            ctx.state.multi_selected.clear();
                            paste_id = Some(if shift_down {
                                if ctx.target_is_terminal {
                                    PasteAction::SafeOneLine(id)
                                } else {
                                    PasteAction::PlainText(id)
                                }
                            } else {
                                PasteAction::Default(id)
                            });
                        }
                    }
                }
            }
            if let Some(st_action) = ac_exec_screen {
                execute_screen_tool_reentrant_safe(cell, st_action);
                return 0;
            }
            if let Some((out, is_sens)) = ac_exec_paste {
                if is_sens {
                    paste_sensitive_ephemeral_reentrant_safe(cell, out);
                } else {
                    paste_text_reentrant_safe(cell, out);
                }
                return 0;
            }
            if close_popup {
                unsafe { PostMessageW(hwnd, WM_CLOSE, 0, 0) };
            }
            if let Some((mx, my)) = open_item_menu_pt
                && let Some(action) = show_item_menu_reentrant_safe(cell, mx, my)
            {
                execute_paste_action_reentrant_safe(cell, action);
            }
            if create_new_template {
                create_template_reentrant_safe(cell);
            }
            if let Some(tid) = use_template_id {
                use_template_reentrant_safe(cell, tid);
            }
            if open_settings {
                cell.borrow_mut().push_route(crate::view_router::Route::Settings);
            }
            if let Some(target) = focus_target {
                unsafe { SetFocus(target) };
            }
            if let Some(action) = paste_id {
                execute_paste_action_reentrant_safe(cell, action);
            }
            0
        }
        WM_RBUTTONUP => {
            let x = (lparam & 0xFFFF) as i16 as i32;
            let y = ((lparam >> 16) & 0xFFFF) as i16 as i32;
            let hit_row_chip = {
                let ctx = cell.borrow();
                ctx.row_chip_rects
                    .borrow()
                    .iter()
                    .find(|(r, _)| rect_contains(*r, x, y))
                    .map(|(_, t)| t.clone())
            };
            if let Some(chip_target) = hit_row_chip {
                crate::popup_menus::execute_smart_chip_action_reentrant_safe(
                    cell,
                    chip_target,
                    true,
                );
                return 0;
            }
            let (menu_pt, session_menu_pt, template_menu_pt) = {
                let mut ctx = cell.borrow_mut();
                if ctx.viewing_templates_list() {
                    if let Some(tid) = ctx.template_at_y(y) {
                        ctx.state.selected_template_id = Some(tid);
                        ctx.invalidate();
                        let mut pt = POINT { x, y };
                        unsafe { ClientToScreen(hwnd, &mut pt) };
                        (None, None, Some((tid, pt.x, pt.y)))
                    } else {
                        (None, None, None)
                    }
                } else if ctx.state.active_tab == ActiveTab::Sessions
                    && ctx.state.active_session.is_none()
                {
                    if let Some(sid) = ctx.session_at_y(y) {
                        ctx.state.selected_session_id = Some(sid);
                        ctx.invalidate();
                        let mut pt = POINT { x, y };
                        unsafe { ClientToScreen(hwnd, &mut pt) };
                        (None, Some((sid, pt.x, pt.y)), None)
                    } else {
                        (None, None, None)
                    }
                } else if let Some((id, _, _)) = ctx.row_at_y(y) {
                    ctx.state.selected_id = Some(id);
                    ctx.invalidate();
                    let mut pt = POINT { x, y };
                    unsafe { ClientToScreen(hwnd, &mut pt) };
                    (Some((pt.x, pt.y)), None, None)
                } else {
                    (None, None, None)
                }
            };
            if let Some((tid, mx, my)) = template_menu_pt {
                show_template_menu_reentrant_safe(cell, tid, mx, my);
            } else if let Some((sid, mx, my)) = session_menu_pt {
                if let Some(eh) = show_session_menu_reentrant_safe(cell, sid, mx, my) {
                    unsafe { SetFocus(eh) };
                }
            } else if let Some((mx, my)) = menu_pt
                && let Some(action) = show_item_menu_reentrant_safe(cell, mx, my)
            {
                execute_paste_action_reentrant_safe(cell, action);
            }
            0
        }
        WM_PAINT => {
            if let Ok(mut ctx) = cell.try_borrow_mut() {
                paint_popup(&mut ctx);
                ctx.drain_pending_link_fetches();
            }
            0
        }
        WM_APP_SHOW_POPUP => {
            if unsafe { IsWindowVisible(hwnd) } != 0 {
                unsafe {
                    SetForegroundWindow(hwnd);
                    SetFocus(hwnd);
                }
                return 0;
            }
            unsafe { PostMessageW(hwnd, WM_APP_WAKE_UI, 0, 0) };
            0
        }
        WM_APP_OPEN_SETTINGS => {
            {
                let mut ctx = cell.borrow_mut();
                if !matches!(
                    ctx.view_stack.current(),
                    crate::view_router::Route::Settings
                ) {
                    ctx.push_route(crate::view_router::Route::Settings);
                }
                if wparam == 1 {
                    ctx.settings_scroll_px = 0;
                    ctx.state.notice =
                        Some("Choose a non-conflicting Open Shortcut below.".to_owned());
                }
                ctx.reconnect_and_refresh();
            }
            unsafe {
                if IsWindowVisible(hwnd) == 0 {
                    set_dwm_cloak(hwnd, true);
                    ShowWindow(hwnd, SW_SHOW);
                    InvalidateRect(hwnd, null_mut(), 0);
                    UpdateWindow(hwnd);
                    let _ = DwmFlush();
                    set_dwm_cloak(hwnd, false);
                } else {
                    InvalidateRect(hwnd, null_mut(), 0);
                }
                SetForegroundWindow(hwnd);
                SetFocus(hwnd);
            }
            0
        }
        WM_APP_SHOW_PASTE_STATUS => {
            {
                let mut ctx = cell.borrow_mut();
                ctx.state.notice = Some(
                    "Last paste status unknown — check target app and paste manually if needed (AC-07.8)."
                        .to_owned(),
                );
            }
            unsafe {
                if IsWindowVisible(hwnd) == 0 {
                    set_dwm_cloak(hwnd, true);
                    ShowWindow(hwnd, windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNA);
                    InvalidateRect(hwnd, null_mut(), 0);
                    UpdateWindow(hwnd);
                    let _ = DwmFlush();
                    set_dwm_cloak(hwnd, false);
                } else {
                    InvalidateRect(hwnd, null_mut(), 0);
                    UpdateWindow(hwnd);
                }
            }
            0
        }
        WM_APP_TRAY_MENU => {
            if cell.borrow().in_menu {
                return 0;
            }
            let x = wparam as i32;
            let y = lparam as i32;
            let (instance_key, dpi, dark, palette, model) = {
                let mut ctx = cell.borrow_mut();
                ctx.in_menu = true;
                if ctx.client.is_none() {
                    ctx.client = DaemonClient::connect(&ctx.instance_key).ok();
                }
                let blur = ctx.state.privacy_blur;
                let model = if let Some(ref mut c) = ctx.client {
                    crate::tray_menu::load_tray_model(c, blur)
                } else {
                    crate::tray_menu::TrayMenuModel {
                        privacy_blur: blur,
                        ..Default::default()
                    }
                };
                (
                    ctx.instance_key.clone(),
                    ctx.dpi,
                    ctx.dark,
                    ctx.palette,
                    model,
                )
            };
            crate::tray_menu::signal_tray_ack(&instance_key);
            let items = crate::tray_menu::build_tray_menu_items(&model);
            let chosen = crate::fluent_menu::show_fluent_menu(hwnd, x, y, dpi, dark, palette, items);
            cell.borrow_mut().in_menu = false;
            let ensure_client = |cell: &RefCell<WindowCtx>| {
                let mut ctx = cell.borrow_mut();
                if ctx.client.is_none() {
                    ctx.client = DaemonClient::connect(&ctx.instance_key).ok();
                }
            };
            match chosen {
                crate::tray_menu::TRAY_CMD_OPEN => {
                    unsafe { PostMessageW(hwnd, WM_APP_SHOW_POPUP, 0, 0) };
                }
                crate::tray_menu::TRAY_CMD_SETTINGS => {
                    unsafe { PostMessageW(hwnd, WM_APP_OPEN_SETTINGS, 0, 0) };
                }
                crate::tray_menu::TRAY_CMD_FIX_SHORTCUT => {
                    unsafe { PostMessageW(hwnd, WM_APP_OPEN_SETTINGS, 1, 0) };
                }
                crate::tray_menu::TRAY_CMD_LAST_PASTE => {
                    unsafe { PostMessageW(hwnd, WM_APP_SHOW_PASTE_STATUS, 0, 0) };
                }
                crate::tray_menu::TRAY_CMD_PAUSE_5M => {
                    ensure_client(cell);
                    if let Some(ref mut c) = cell.borrow_mut().client {
                        let _ = c.pause_capture(5 * 60);
                    }
                    cell.borrow_mut().reconnect_and_refresh();
                }
                crate::tray_menu::TRAY_CMD_PAUSE_15M => {
                    ensure_client(cell);
                    if let Some(ref mut c) = cell.borrow_mut().client {
                        let _ = c.pause_capture(15 * 60);
                    }
                    cell.borrow_mut().reconnect_and_refresh();
                }
                crate::tray_menu::TRAY_CMD_PAUSE_1H => {
                    ensure_client(cell);
                    if let Some(ref mut c) = cell.borrow_mut().client {
                        let _ = c.pause_capture(60 * 60);
                    }
                    cell.borrow_mut().reconnect_and_refresh();
                }
                crate::tray_menu::TRAY_CMD_RESUME => {
                    ensure_client(cell);
                    if let Some(ref mut c) = cell.borrow_mut().client {
                        let _ = c.pause_capture(0);
                    }
                    cell.borrow_mut().reconnect_and_refresh();
                }
                crate::tray_menu::TRAY_CMD_ENABLE_CAPTURE => {
                    ensure_client(cell);
                    if let Some(ref mut c) = cell.borrow_mut().client {
                        let _ = c.set_capture(true);
                    }
                    cell.borrow_mut().reconnect_and_refresh();
                }
                crate::tray_menu::TRAY_CMD_IGNORE_NEXT => {
                    ensure_client(cell);
                    if let Some(ref mut c) = cell.borrow_mut().client {
                        let _ = c.set_ignore_next_copy(!model.ignore_next_copy);
                    }
                }
                crate::tray_menu::TRAY_CMD_PRIVACY_BLUR => {
                    let mut ctx = cell.borrow_mut();
                    ctx.state.privacy_blur = !ctx.state.privacy_blur;
                    ctx.invalidate();
                }
                crate::tray_menu::TRAY_CMD_QUIT => {
                    ensure_client(cell);
                    if let Some(ref mut c) = cell.borrow_mut().client {
                        let _ = c.quit_daemon();
                    }
                    let preview_hwnd = cell.borrow().preview_hwnd;
                    unsafe {
                        if !preview_hwnd.is_null() {
                            SetWindowLongPtrW(preview_hwnd, GWLP_USERDATA, 0);
                            DestroyWindow(preview_hwnd);
                        }
                        DestroyWindow(hwnd);
                    }
                }
                _ => {}
            }
            0
        }
        WM_APP_WAKE_UI => {
            // Instant warm-wake (< 15 ms) or toggle-hide when Ctrl+Shift+V is pressed again.
            if unsafe { IsWindowVisible(hwnd) } != 0 {
                unsafe { PostMessageW(hwnd, WM_CLOSE, 0, 0) };
                return 0;
            }
            let prior_hwnd = unsafe { GetForegroundWindow() };
            let mut prior_pid = 0u32;
            if !prior_hwnd.is_null() {
                unsafe { GetWindowThreadProcessId(prior_hwnd, &mut prior_pid) };
            }
            let observed_sequence = unsafe { GetClipboardSequenceNumber() };
            let (x, y, w, h) = {
                let mut ctx = cell.borrow_mut();
                let dpi = if prior_hwnd.is_null() {
                    ctx.dpi
                } else {
                    unsafe { GetDpiForWindow(prior_hwnd) as i32 }.max(96)
                };
                if ctx.dpi != dpi {
                    ctx.dpi = dpi;
                    let eff = ctx.effective_dpi();
                    ctx.apply_fonts(Fonts::new(|v| (v * eff + 48) / 96));
                }
                // Sync Windows 11 Dark/Light theme and accent color live on every warm wake.
                let dark = is_dark_theme();
                let mut palette = Palette::for_theme(dark);
                if let Some(win_accent) = read_windows_accent_rgb() {
                    palette.accent = win_accent;
                }
                ctx.apply_theme(dark, palette);
                let w = ctx.dip(if ctx.state.mini_mode {
                    MINI_WIDTH_DIP
                } else {
                    POPUP_WIDTH_DIP
                });
                let h = ctx.dip(POPUP_HEIGHT_DIP);
                let gap = ctx.dip(6);
                let (ax, ay) = crate::anchor::resolve_popup_origin(prior_hwnd, w, h, gap);
                let target_hwnd = prior_hwnd as usize as u64;
                ctx.target_hwnd = target_hwnd;
                ctx.target_pid = prior_pid;
                ctx.state
                    .queue
                    .mark_pending_target_changed(target_hwnd, prior_pid);
                ctx.target_is_terminal =
                    query_process_basename(prior_pid).is_some_and(|exe| is_terminal_exe(&exe));
                ctx.observed_sequence = observed_sequence;
                ctx.scroll_px = 0.0;
                ctx.scroll_target_px = 0.0;
                ctx.state.hover_id = None;
                ctx.state.hover_session_id = None;
                ctx.state.hover_template_id = None;
                ctx.state.notice = None;
                ctx.apply_screen_capture_affinity();
                if ctx.auto_blur_calls
                    && !ctx.state.privacy_blur
                    && let Some(app) = crate::screen_share::detect_active_meeting_app()
                {
                    ctx.state.privacy_blur = true;
                    ctx.state.notice = Some(format!("{app} detected — previews hidden"));
                }
                ctx.reconnect_and_refresh();
                if !ctx.onboarding_completed
                    && ctx.state.items.is_empty()
                    && ctx.view_stack.is_main_list()
                {
                    ctx.push_route(crate::view_router::Route::Onboarding { step: 0 });
                }
                (ax, ay, w, h)
            };
            unsafe {
                KillTimer(hwnd, IDLE_TRIM_TIMER_ID);
                KillTimer(hwnd, IDLE_EXIT_TIMER_ID);
                set_dwm_cloak(hwnd, true);
                SetWindowPos(hwnd, null_mut(), x, y, w, h, SWP_NOZORDER);
                ShowWindow(hwnd, SW_SHOW);
                InvalidateRect(hwnd, null_mut(), 0);
                UpdateWindow(hwnd);
                let _ = DwmFlush();
                set_dwm_cloak(hwnd, false);
                SetTimer(hwnd, CARET_TIMER_ID, 530, None);
                SetForegroundWindow(hwnd);
                SetFocus(hwnd);
            }
            let reveal_preview = cell.borrow_mut().sync_pinned_preview();
            if let Some(phwnd) = reveal_preview {
                unsafe {
                    UpdateWindow(phwnd);
                    let _ = DwmFlush();
                    set_dwm_cloak(phwnd, false);
                }
            }
            0
        }
        0x0233 /* WM_DROPFILES */ => {
            use windows_sys::Win32::UI::Shell::{DragFinish, DragQueryFileW, HDROP};
            let hdrop = wparam as HDROP;
            let count = unsafe { DragQueryFileW(hdrop, u32::MAX, null_mut(), 0) };
            let mut paths = Vec::new();
            for idx in 0..count.min(100) {
                let len = unsafe { DragQueryFileW(hdrop, idx, null_mut(), 0) };
                if len > 0 {
                    let mut buf = vec![0u16; len as usize + 1];
                    unsafe { DragQueryFileW(hdrop, idx, buf.as_mut_ptr(), buf.len() as u32) };
                    let s = String::from_utf16_lossy(&buf[..len as usize]);
                    let p = std::path::PathBuf::from(s);
                    if p.is_file() {
                        paths.push(p);
                    }
                }
            }
            unsafe { DragFinish(hdrop) };
            if !paths.is_empty() {
                let mut ctx = cell.borrow_mut();
                ctx.start_bg_op("Packing batch ZIP", move |cancel| {
                    // Clean up abandoned shelf ZIPs older than 1 hour.
                    if let Ok(rd) = std::fs::read_dir(std::env::temp_dir()) {
                        for entry in rd.flatten() {
                            let name = entry.file_name();
                            let s = name.to_string_lossy();
                            if s.starts_with("clipvaz_shelf_")
                                && s.ends_with(".zip")
                                && let Ok(meta) = entry.metadata()
                                && let Ok(modified) = meta.modified()
                                && modified
                                    .elapsed()
                                    .is_ok_and(|age| age > std::time::Duration::from_secs(3600))
                            {
                                let _ = std::fs::remove_file(entry.path());
                            }
                        }
                    }
                    let mut owned: Vec<(String, Vec<u8>)> = Vec::new();
                    let mut total = 0usize;
                    for p in &paths {
                        if cancel.load(Ordering::Acquire) {
                            return BgOpOutcome::Notice("Batch ZIP cancelled".to_owned());
                        }
                        let Ok(meta) = std::fs::metadata(p) else {
                            continue;
                        };
                        let sz = meta.len() as usize;
                        if sz == 0 || total.saturating_add(sz) > 64 * 1024 * 1024 {
                            continue;
                        }
                        if let Ok(bytes) = std::fs::read(p) {
                            total += bytes.len();
                            let name = p
                                .file_name()
                                .map(|n| n.to_string_lossy().into_owned())
                                .unwrap_or_else(|| "file.bin".to_owned());
                            owned.push((name, bytes));
                        }
                    }
                    let entries: Vec<clipvaz_core::zip_write::ZipWriteEntry<'_>> = owned
                        .iter()
                        .map(|(n, b)| clipvaz_core::zip_write::ZipWriteEntry {
                            name: n.as_str(),
                            bytes: b.as_slice(),
                        })
                        .collect();
                    match clipvaz_core::zip_write::build_stored_zip(&entries) {
                        Ok(zip_bytes) => {
                            let ts = SystemTime::now()
                                .duration_since(UNIX_EPOCH)
                                .map(|d| d.as_millis())
                                .unwrap_or(0);
                            let zip_path =
                                std::env::temp_dir().join(format!("clipvaz_shelf_{ts}.zip"));
                            if std::fs::write(&zip_path, &zip_bytes).is_ok() {
                                BgOpOutcome::ShelfZipReady {
                                    path: zip_path.to_string_lossy().into_owned(),
                                    count: entries.len(),
                                    kb: zip_bytes.len() / 1024,
                                }
                            } else {
                                BgOpOutcome::Notice("Failed to write batch ZIP".to_owned())
                            }
                        }
                        Err(_) => {
                            BgOpOutcome::Notice("Drop-In Shelf: no valid files to pack".to_owned())
                        }
                    }
                });
            }
            0
        }
        0x020B /* WM_XBUTTONDOWN */ => {
            let xbtn = ((wparam >> 16) & 0xFFFF) as u16;
            if xbtn == 1 {
                let mut ctx = cell.borrow_mut();
                let _ = ctx.pop_route();
                return 1;
            }
            0
        }
        WM_CLOSE => {
            let smoke_exit = cell.borrow().smoke_exit;
            kill_all_popup_timers(hwnd);
            if !smoke_exit {
                // Keep clipvaz-ui warm and hidden in standby for instant (< 15 ms) next wake,
                // while aggressively releasing bitmap/preview caches and trimming OS working set.
                let edit_hwnd = {
                    let mut ctx = cell.borrow_mut();
                    if matches!(
                        ctx.view_stack.current(),
                        crate::view_router::Route::QrView(q) if q.is_lan_share
                    ) {
                        ctx.stop_active_lan_share_if_needed();
                    }
                    ctx.trim_standby_memory();
                    ctx.state.query.clear();
                    ctx.state.active_session = None;
                    ctx.scroll_px = 0.0;
                    ctx.scroll_target_px = 0.0;
                    ctx.state.hover_id = None;
                    ctx.state.hover_session_id = None;
                    ctx.state.hover_template_id = None;
                    ctx.edit_hwnd
                };
                unsafe {
                    if !edit_hwnd.is_null() {
                        SetWindowTextW(edit_hwnd, w!(""));
                    }
                    ShowWindow(hwnd, SW_HIDE);
                    let _ = SetProcessWorkingSetSizeEx(GetCurrentProcess(), usize::MAX, usize::MAX, 0);
                    SetTimer(hwnd, IDLE_TRIM_TIMER_ID, IDLE_TRIM_DELAY_MS, None);
                }
                return 0;
            }
            let preview = cell.borrow().preview_hwnd;
            unsafe {
                if !preview.is_null() {
                    SetWindowLongPtrW(preview, GWLP_USERDATA, 0);
                    DestroyWindow(preview);
                }
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                DestroyWindow(hwnd);
            }
            0
        }
        0x0011 /* WM_QUERYENDSESSION */ => 1,
        0x0016 /* WM_ENDSESSION */ => {
            if wparam != 0 {
                if let Ok(mut ctx) = cell.try_borrow_mut() {
                    ctx.trim_standby_memory();
                    ctx.client = None;
                }
                unsafe { PostQuitMessage(0) };
            }
            0
        }
        WM_DESTROY => {
            unsafe { PostQuitMessage(0) };
            0
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

pub(crate) fn run_screen_tool_from_subview(
    cell: &RefCell<WindowCtx>,
    st_action: clipvaz_core::mini_tools::CommandAction,
) {
    execute_screen_tool_reentrant_safe(cell, st_action);
}

fn execute_screen_tool_reentrant_safe(
    cell: &RefCell<WindowCtx>,
    st_action: clipvaz_core::mini_tools::CommandAction,
) {
    let (main_hwnd, prev_hwnd, edit_hwnd) = {
        let mut ctx = cell.borrow_mut();
        ctx.in_menu = true;
        ctx.command_result = None;
        ctx.autocomplete = None;
        ctx.state.query.clear();
        (ctx.hwnd, ctx.preview_hwnd, ctx.edit_hwnd)
    };
    unsafe {
        if !edit_hwnd.is_null() {
            SetWindowTextW(edit_hwnd, w!(""));
        }
        if !prev_hwnd.is_null() {
            ShowWindow(prev_hwnd, SW_HIDE);
        }
        ShowWindow(main_hwnd, SW_HIDE);
    }
    std::thread::sleep(std::time::Duration::from_millis(60));
    match st_action {
        clipvaz_core::mini_tools::CommandAction::PickColor => {
            if let Some(rgb) = crate::screen_tools::run_screen_eyedropper() {
                let mut ctx = cell.borrow_mut();
                ctx.in_menu = false;
                ctx.push_route(crate::view_router::Route::PickView(
                    crate::view_router::PickViewState { rgb, format_idx: 0 },
                ));
                drop(ctx);
            } else {
                let mut ctx = cell.borrow_mut();
                ctx.in_menu = false;
                ctx.state.notice = Some("Eyedropper cancelled".to_owned());
                drop(ctx);
            }
            unsafe {
                ShowWindow(main_hwnd, SW_SHOW);
                SetForegroundWindow(main_hwnd);
                InvalidateRect(main_hwnd, null_mut(), 0);
            }
        }
        clipvaz_core::mini_tools::CommandAction::SnipOcr => {
            let png_opt = crate::screen_tools::capture_screen_snip_png();
            let mut ctx = cell.borrow_mut();
            let ocr_res = png_opt.and_then(|png| {
                ctx.client
                    .as_mut()
                    .and_then(|c| crate::screen_tools::submit_screen_snip_ocr(c, png))
            });
            ctx.in_menu = false;
            let eng = ctx.ocr_engine_default.clone();
            let state = match ocr_res {
                Some(t) if !t.trim().is_empty() => {
                    crate::view_router::OcrViewState::with_text(None, t, eng, false, false)
                }
                _ => crate::view_router::OcrViewState::empty_result(None, eng),
            };
            ctx.push_route(crate::view_router::Route::OcrView(state));
            drop(ctx);
            unsafe {
                ShowWindow(main_hwnd, SW_SHOW);
                SetForegroundWindow(main_hwnd);
                InvalidateRect(main_hwnd, null_mut(), 0);
            }
        }
        clipvaz_core::mini_tools::CommandAction::LanReceiveQr => {
            let mut ctx = cell.borrow_mut();
            let status_opt = ctx
                .client
                .as_mut()
                .and_then(|c| c.start_lan_share_receive_status().ok());
            if let Some(st) = status_opt
                && let Some(url) = st.url
                && let Ok(matrix) = clipvaz_core::qr_encode::encode_qr_text(&url)
            {
                ctx.push_route(crate::view_router::Route::QrView(
                    crate::view_router::QrViewState::lan_receive(url, matrix, st.expires_at_ms),
                ));
                unsafe {
                    SetTimer(main_hwnd, LAN_SHARE_POLL_TIMER_ID, LAN_SHARE_POLL_MS, None);
                }
            } else {
                ctx.state.notice = Some("Failed to start LAN Receive server".to_owned());
                ctx.invalidate();
            }
            ctx.in_menu = false;
            drop(ctx);
            unsafe {
                ShowWindow(main_hwnd, SW_SHOW);
                SetForegroundWindow(main_hwnd);
                InvalidateRect(main_hwnd, null_mut(), 0);
            }
        }
        clipvaz_core::mini_tools::CommandAction::SnipImage => {
            let snipped = crate::screen_tools::capture_screen_snip_bgra();
            let mut ctx = cell.borrow_mut();
            ctx.in_menu = false;
            if let Some((w, h, bgra)) = snipped {
                ctx.push_route(crate::view_router::Route::SnipView(
                    crate::view_router::SnipViewState { w, h, bgra },
                ));
            } else {
                ctx.state.notice = Some("Snip cancelled".to_owned());
            }
            drop(ctx);
            unsafe {
                ShowWindow(main_hwnd, SW_SHOW);
                SetForegroundWindow(main_hwnd);
                InvalidateRect(main_hwnd, null_mut(), 0);
            }
        }
        _ => {
            cell.borrow_mut().in_menu = false;
            unsafe {
                ShowWindow(main_hwnd, SW_SHOW);
                SetForegroundWindow(main_hwnd);
                InvalidateRect(main_hwnd, null_mut(), 0);
            }
        }
    }
}

fn kill_all_popup_timers(hwnd: HWND) {
    const ALL_TIMERS: [usize; 26] = [
        CARET_TIMER_ID,
        PREVIEW_LEAVE_TIMER_ID,
        PREVIEW_ANIM_TIMER_ID,
        LOAD_ICONS_TIMER_ID,
        SCROLL_ANIM_TIMER_ID,
        HIGHLIGHT_ANIM_TIMER_ID,
        GIF_ANIM_TIMER_ID,
        MEDIA_TICK_TIMER_ID,
        MODEL3D_ANIM_TIMER_ID,
        SEARCH_DEBOUNCE_TIMER_ID,
        TRANSLATE_POLL_TIMER_ID,
        ADDON_INSTALL_TIMER_ID,
        BG_OP_POLL_TIMER_ID,
        PLACEHOLDER_CYCLE_TIMER_ID,
        PLACEHOLDER_ANIM_TIMER_ID,
        PREVIEW_CARD_TICK_TIMER_ID,
        FX_SYNC_TIMER_ID,
        HOVER_MENU_OPEN_TIMER_ID,
        LINK_PREVIEW_POLL_TIMER_ID,
        THREAT_FEED_POLL_TIMER_ID,
        CONVERT_POLL_TIMER_ID,
        IDLE_TRIM_TIMER_ID,
        IDLE_EXIT_TIMER_ID,
        OCR_ADDON_POLL_TIMER_ID,
        FFMPEG_ADDON_POLL_TIMER_ID,
        LAN_SHARE_POLL_TIMER_ID,
    ];
    for id in ALL_TIMERS {
        unsafe { KillTimer(hwnd, id) };
    }
}

fn should_close_on_blur(
    in_menu: bool,
    is_owned_preview: bool,
    mini_mode: bool,
    active_lan_share: bool,
) -> bool {
    !in_menu && !is_owned_preview && !mini_mode && !active_lan_share
}

fn can_exit_on_idle_flags(
    window_visible: bool,
    in_menu: bool,
    has_translate_job: bool,
    has_addon_install: bool,
    has_bg_op: bool,
    has_convert_job: bool,
) -> bool {
    !window_visible
        && !in_menu
        && !has_translate_job
        && !has_addon_install
        && !has_bg_op
        && !has_convert_job
}

#[cfg(test)]
mod timer_tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn active_lan_share_keeps_popup_open_on_blur() {
        assert!(should_close_on_blur(false, false, false, false));
        assert!(!should_close_on_blur(false, false, false, true));
        assert!(!should_close_on_blur(false, false, true, false));
        assert!(!should_close_on_blur(true, false, false, false));
        assert!(!should_close_on_blur(false, true, false, false));
    }

    #[test]
    fn menu_ids_are_unique_and_disjoint() {
        let singles = [
            ("MENU_PASTE", MENU_PASTE),
            ("MENU_PIN", MENU_PIN),
            ("MENU_DELETE", MENU_DELETE),
            ("MENU_PASTE_PLAIN", MENU_PASTE_PLAIN),
            ("MENU_PASTE_SAFE_1LINE", MENU_PASTE_SAFE_1LINE),
            ("MENU_TOGGLE_QUEUE", MENU_TOGGLE_QUEUE),
            ("MENU_SESSION_OPEN", MENU_SESSION_OPEN),
            ("MENU_SESSION_RENAME", MENU_SESSION_RENAME),
            ("MENU_SESSION_DELETE", MENU_SESSION_DELETE),
            ("MENU_TX_JSON_PRETTY", MENU_TX_JSON_PRETTY),
            ("MENU_TX_JSON_MINIFY", MENU_TX_JSON_MINIFY),
            ("MENU_TX_JWT_DECODE", MENU_TX_JWT_DECODE),
            ("MENU_TX_B64_DECODE", MENU_TX_B64_DECODE),
            ("MENU_TX_B64_ENCODE", MENU_TX_B64_ENCODE),
            ("MENU_TX_HEX_RGB", MENU_TX_HEX_RGB),
            ("MENU_TX_URL_CLEAN", MENU_TX_URL_CLEAN),
            ("MENU_TX_UPPER", MENU_TX_UPPER),
            ("MENU_TX_LOWER", MENU_TX_LOWER),
            ("MENU_TX_TITLE", MENU_TX_TITLE),
            ("MENU_TX_HTML_MD", MENU_TX_HTML_MD),
            ("MENU_TX_TBL_MD", MENU_TX_TBL_MD),
            ("MENU_TX_TBL_CSV", MENU_TX_TBL_CSV),
            ("MENU_TX_TBL_JSON", MENU_TX_TBL_JSON),
            ("MENU_TX_TBL_SQL", MENU_TX_TBL_SQL),
            ("MENU_TX_TRIM_LINES", MENU_TX_TRIM_LINES),
            ("MENU_TX_SORT_UNIQUE", MENU_TX_SORT_UNIQUE),
            ("MENU_TX_JOIN_LINES", MENU_TX_JOIN_LINES),
            ("MENU_TX_UNWRAP_PDF", MENU_TX_UNWRAP_PDF),
            ("MENU_PASTE_AS_FILE", MENU_PASTE_AS_FILE),
            ("MENU_IMG_SCAN_QR", MENU_IMG_SCAN_QR),
            ("MENU_IMG_OCR", MENU_IMG_OCR),
            ("MENU_IMG_RESIZE_50", MENU_IMG_RESIZE_50),
            ("MENU_EXCLUDE_APP", MENU_EXCLUDE_APP),
            ("MENU_SAVE_AS_TEMPLATE", MENU_SAVE_AS_TEMPLATE),
            ("MENU_TEMPLATE_USE", MENU_TEMPLATE_USE),
            ("MENU_TEMPLATE_EDIT", MENU_TEMPLATE_EDIT),
            ("MENU_TEMPLATE_DELETE", MENU_TEMPLATE_DELETE),
            ("MENU_COMPRESS_PDF", MENU_COMPRESS_PDF),
            ("MENU_TOGGLE_SHIFT_INSERT", MENU_TOGGLE_SHIFT_INSERT),
            ("MENU_OPEN_SOURCE_LINK", MENU_OPEN_SOURCE_LINK),
            ("MENU_TX_CODE_BEAUTIFY", MENU_TX_CODE_BEAUTIFY),
            ("MENU_TX_CODE_MINIFY", MENU_TX_CODE_MINIFY),
            ("MENU_TX_URL_ENCODE", MENU_TX_URL_ENCODE),
            ("MENU_TX_URL_DECODE", MENU_TX_URL_DECODE),
            ("MENU_TX_JSON_ESCAPE", MENU_TX_JSON_ESCAPE),
            ("MENU_TX_JSON_UNESCAPE", MENU_TX_JSON_UNESCAPE),
            ("MENU_TX_HASH_SHA256", MENU_TX_HASH_SHA256),
            ("MENU_TX_HASH_BLAKE3", MENU_TX_HASH_BLAKE3),
            ("MENU_IMG_TO_BASE64", MENU_IMG_TO_BASE64),
            ("MENU_BASE64_TO_IMG", MENU_BASE64_TO_IMG),
            ("MENU_TX_CAMEL", MENU_TX_CAMEL),
            ("MENU_TX_SNAKE", MENU_TX_SNAKE),
            ("MENU_TX_KEBAB", MENU_TX_KEBAB),
            ("MENU_TX_PASCAL", MENU_TX_PASCAL),
            ("MENU_TX_QUERY_TO_JSON", MENU_TX_QUERY_TO_JSON),
            ("MENU_TX_JSON_TO_QUERY", MENU_TX_JSON_TO_QUERY),
            ("MENU_TX_HEX_HSL", MENU_TX_HEX_HSL),
            ("MENU_TX_HEX_OKLCH", MENU_TX_HEX_OKLCH),
            ("MENU_TX_SVG_OPT", MENU_TX_SVG_OPT),
            ("MENU_TX_SVG_CSS", MENU_TX_SVG_CSS),
            ("MENU_TX_EXTRACT_EMAILS", MENU_TX_EXTRACT_EMAILS),
            ("MENU_TX_EXTRACT_WA", MENU_TX_EXTRACT_WA),
            ("MENU_TX_MASK_PII", MENU_TX_MASK_PII),
            ("MENU_TRANSLATE_DEFAULT", MENU_TRANSLATE_DEFAULT),
            ("MENU_TX_HTML_ENT_ENC", MENU_TX_HTML_ENT_ENC),
            ("MENU_TX_HTML_ENT_DEC", MENU_TX_HTML_ENT_DEC),
            ("MENU_TX_SLUGIFY", MENU_TX_SLUGIFY),
            ("MENU_TX_STRIP_ENV", MENU_TX_STRIP_ENV),
            ("MENU_TX_CFG_JSON", MENU_TX_CFG_JSON),
            ("MENU_TX_CFG_YAML", MENU_TX_CFG_YAML),
            ("MENU_TX_CFG_TOML", MENU_TX_CFG_TOML),
            ("MENU_TX_HASH_MD5", MENU_TX_HASH_MD5),
            ("MENU_FILE_VERIFY_HASH", MENU_FILE_VERIFY_HASH),
            ("MENU_TX_SENTENCE", MENU_TX_SENTENCE),
            ("MENU_TX_HASH_SHA512", MENU_TX_HASH_SHA512),
            ("MENU_TX_COLLAPSE_SPACES", MENU_TX_COLLAPSE_SPACES),
            ("MENU_TX_REMOVE_BLANKS", MENU_TX_REMOVE_BLANKS),
            ("MENU_TX_ONE_SENTENCE_LINE", MENU_TX_ONE_SENTENCE_LINE),
            ("MENU_TX_LINE_NUMBERS", MENU_TX_LINE_NUMBERS),
            ("MENU_TX_SORT_ASC", MENU_TX_SORT_ASC),
            ("MENU_TX_DEDUP_ORDER", MENU_TX_DEDUP_ORDER),
            ("MENU_TX_REVERSE_TEXT", MENU_TX_REVERSE_TEXT),
            ("MENU_SHOW_QR", MENU_SHOW_QR),
            ("MENU_TEAR_OFF_STICKER", MENU_TEAR_OFF_STICKER),
            ("MENU_AI_REWRITE", MENU_AI_REWRITE),
            ("MENU_AI_SUMMARY", MENU_AI_SUMMARY),
            ("MENU_IMG_COMPRESS_WEBP", MENU_IMG_COMPRESS_WEBP),
            ("MENU_TX_CURL_URL", MENU_TX_CURL_URL),
            ("MENU_TX_CURL_STRIP_HDRS", MENU_TX_CURL_STRIP_HDRS),
            ("MENU_TX_CURL_FETCH", MENU_TX_CURL_FETCH),
            ("MENU_TX_CURL_PY_REQ", MENU_TX_CURL_PY_REQ),
            ("MENU_TX_ISO_TO_UNIX", MENU_TX_ISO_TO_UNIX),
            ("MENU_TX_ULID_TO_ISO", MENU_TX_ULID_TO_ISO),
            ("MENU_TX_SWAP_SLASH", MENU_TX_SWAP_SLASH),
            ("MENU_OPEN_PATH_EXPLORER", MENU_OPEN_PATH_EXPLORER),
            ("MENU_TX_AR_COPY", MENU_TX_AR_COPY),
            ("MENU_TX_AR_SCALE_50", MENU_TX_AR_SCALE_50),
            ("MENU_TX_AR_SCALE_200", MENU_TX_AR_SCALE_200),
            ("MENU_TX_NORMALIZE_CHAT", MENU_TX_NORMALIZE_CHAT),
            ("MENU_FIN_ADD_TAX", MENU_FIN_ADD_TAX),
            ("MENU_FIN_SPLIT_TAX", MENU_FIN_SPLIT_TAX),
            ("MENU_FIN_TERBILANG", MENU_FIN_TERBILANG),
            ("MENU_FIN_SWAP_US_ID", MENU_FIN_SWAP_US_ID),
            ("MENU_FIN_RAW_NUM", MENU_FIN_RAW_NUM),
            ("MENU_FIN_DIRTY_SUM", MENU_FIN_DIRTY_SUM),
            ("MENU_TX_TBL_CSV_SEMI", MENU_TX_TBL_CSV_SEMI),
            ("MENU_SESSION_KEEP_TOP", MENU_SESSION_KEEP_TOP),
            ("MENU_TEMPLATE_KEEP_TOP", MENU_TEMPLATE_KEEP_TOP),
            ("MENU_CLIP_NOTE", MENU_CLIP_NOTE),
            ("MENU_WS_TOGGLE_GLOBAL", MENU_WS_TOGGLE_GLOBAL),
            ("MENU_UNIT_CONV_RAW", MENU_UNIT_CONV_RAW),
            ("MENU_LAN_SEND_QR", MENU_LAN_SEND_QR),
        ];
        let mut seen = HashSet::new();
        for (name, id) in singles {
            assert!(seen.insert(id), "duplicate menu ID {id} for {name}");
        }
        let ranges = [
            (
                "MENU_TRANSLATE_TO_BASE",
                MENU_TRANSLATE_TO_BASE,
                clipvaz_core::translation::SUPPORTED_LANGUAGES.len(),
            ),
            (
                "MENU_IMG_RESIZE_PRESET_BASE",
                MENU_IMG_RESIZE_PRESET_BASE,
                clipvaz_core::image_dib::IMAGE_RESIZE_PRESETS.len(),
            ),
            ("MENU_WS_MOVE_BASE", MENU_WS_MOVE_BASE, 5),
            ("MENU_UNIT_CONV_BASE", MENU_UNIT_CONV_BASE, 6),
            ("MENU_PASTE_FORMAT_BASE", MENU_PASTE_FORMAT_BASE, 8),
            ("MENU_EXTRACT_BASE", MENU_EXTRACT_BASE, 16),
        ];
        for (name, base, len) in ranges {
            for i in 0..len {
                let id = base + i;
                assert!(
                    seen.insert(id),
                    "overlapping menu ID {id} in range {name}+{i}"
                );
            }
        }
    }

    #[test]
    fn timer_ids_are_unique() {
        let ids = [
            ("CARET_TIMER_ID", CARET_TIMER_ID),
            ("PREVIEW_LEAVE_TIMER_ID", PREVIEW_LEAVE_TIMER_ID),
            ("PREVIEW_ANIM_TIMER_ID", PREVIEW_ANIM_TIMER_ID),
            ("LOAD_ICONS_TIMER_ID", LOAD_ICONS_TIMER_ID),
            ("SCROLL_ANIM_TIMER_ID", SCROLL_ANIM_TIMER_ID),
            ("HIGHLIGHT_ANIM_TIMER_ID", HIGHLIGHT_ANIM_TIMER_ID),
            ("GIF_ANIM_TIMER_ID", GIF_ANIM_TIMER_ID),
            ("MEDIA_TICK_TIMER_ID", MEDIA_TICK_TIMER_ID),
            ("MODEL3D_ANIM_TIMER_ID", MODEL3D_ANIM_TIMER_ID),
            ("SEARCH_DEBOUNCE_TIMER_ID", SEARCH_DEBOUNCE_TIMER_ID),
            ("TRANSLATE_POLL_TIMER_ID", TRANSLATE_POLL_TIMER_ID),
            ("ADDON_INSTALL_TIMER_ID", ADDON_INSTALL_TIMER_ID),
            ("BG_OP_POLL_TIMER_ID", BG_OP_POLL_TIMER_ID),
            ("PLACEHOLDER_CYCLE_TIMER_ID", PLACEHOLDER_CYCLE_TIMER_ID),
            ("PLACEHOLDER_ANIM_TIMER_ID", PLACEHOLDER_ANIM_TIMER_ID),
            ("PREVIEW_CARD_TICK_TIMER_ID", PREVIEW_CARD_TICK_TIMER_ID),
            ("FX_SYNC_TIMER_ID", FX_SYNC_TIMER_ID),
            ("HOVER_MENU_OPEN_TIMER_ID", HOVER_MENU_OPEN_TIMER_ID),
            ("LINK_PREVIEW_POLL_TIMER_ID", LINK_PREVIEW_POLL_TIMER_ID),
            ("THREAT_FEED_POLL_TIMER_ID", THREAT_FEED_POLL_TIMER_ID),
            ("CONVERT_POLL_TIMER_ID", CONVERT_POLL_TIMER_ID),
            ("IDLE_TRIM_TIMER_ID", IDLE_TRIM_TIMER_ID),
            ("IDLE_EXIT_TIMER_ID", IDLE_EXIT_TIMER_ID),
            ("OCR_ADDON_POLL_TIMER_ID", OCR_ADDON_POLL_TIMER_ID),
            ("FFMPEG_ADDON_POLL_TIMER_ID", FFMPEG_ADDON_POLL_TIMER_ID),
            ("LAN_SHARE_POLL_TIMER_ID", LAN_SHARE_POLL_TIMER_ID),
            ("DELAYED_REFRESH_TIMER_ID", DELAYED_REFRESH_TIMER_ID),
            ("AUTO_RECONNECT_TIMER_ID", AUTO_RECONNECT_TIMER_ID),
        ];
        let mut seen = HashSet::new();
        for (name, id) in ids {
            assert!(seen.insert(id), "duplicate timer ID {id} for {name}");
        }
    }

    #[test]
    fn idle_exit_policy_blocks_when_visible_or_busy() {
        assert!(can_exit_on_idle_flags(
            false, false, false, false, false, false
        ));
        assert!(!can_exit_on_idle_flags(
            true, false, false, false, false, false
        ));
        assert!(!can_exit_on_idle_flags(
            false, true, false, false, false, false
        ));
        assert!(!can_exit_on_idle_flags(
            false, false, true, false, false, false
        ));
        assert!(!can_exit_on_idle_flags(
            false, false, false, true, false, false
        ));
        assert!(!can_exit_on_idle_flags(
            false, false, false, false, true, false
        ));
        assert!(!can_exit_on_idle_flags(
            false, false, false, false, false, true
        ));
    }
}
