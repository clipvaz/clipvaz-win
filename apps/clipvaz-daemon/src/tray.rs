//! Native Win32 system tray icon owned by `clipvaz-daemon` (`system-tray`).
//!
//! Uses a dedicated hidden top-level `WS_POPUP` window (NOT `HWND_MESSAGE`) so Windows
//! delivers `TaskbarCreated`, `WM_SETTINGCHANGE`, `WM_DPICHANGED`, `WM_POWERBROADCAST`,
//! and `WM_QUERYENDSESSION`/`WM_ENDSESSION`. Zero new crates; zero idle GPU; zero payloads.

use std::ptr::{null, null_mut};
use std::sync::Arc;
use std::sync::atomic::{AtomicIsize, AtomicU64, Ordering};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use windows_sys::Win32::Foundation::{
    CloseHandle, HWND, LPARAM, LRESULT, POINT, WAIT_OBJECT_0, WPARAM,
};
use windows_sys::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CreateBitmap, CreateDIBSection, DIB_RGB_COLORS,
    DeleteObject, GetDC, ReleaseDC,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RegGetValueW};
use windows_sys::Win32::System::Threading::{CreateEventW, WaitForSingleObject};
use windows_sys::Win32::UI::HiDpi::{GetDpiForWindow, GetSystemMetricsForDpi};
use windows_sys::Win32::UI::Shell::{
    NIF_ICON, NIF_INFO, NIF_MESSAGE, NIF_SHOWTIP, NIF_TIP, NIIF_INFO, NIIF_WARNING, NIM_ADD,
    NIM_DELETE, NIM_MODIFY, NIM_SETVERSION, NOTIFYICON_VERSION_4, NOTIFYICONDATAW,
    Shell_NotifyIconW,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreateIconIndirect, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyIcon,
    DestroyMenu, DestroyWindow, DispatchMessageW, GetCursorPos, GetMessageW, GetSystemMetrics,
    HICON, ICONINFO, KillTimer, MF_STRING, MSG, PostMessageW, PostQuitMessage, RegisterClassW,
    RegisterWindowMessageW, SM_CXSMICON, SetForegroundWindow, SetTimer, TPM_BOTTOMALIGN,
    TPM_LEFTALIGN, TPM_RETURNCMD, TPM_RIGHTBUTTON, TrackPopupMenu, TranslateMessage, WM_APP,
    WM_CLOSE, WM_CONTEXTMENU, WM_DESTROY, WM_ENDSESSION, WM_LBUTTONUP, WM_QUERYENDSESSION,
    WM_RBUTTONUP, WM_SETTINGCHANGE, WM_TIMER, WNDCLASSW, WS_POPUP,
};
use windows_sys::core::w;

use crate::ipc::DaemonState;

const TRAY_CLASS_NAME: *const u16 = w!("ClipvazTrayHostV1");
const WM_APP_TRAY_CALLBACK: u32 = WM_APP + 20;
const WM_APP_TRAY_REFRESH: u32 = WM_APP + 21;
const WM_APP_TRAY_FALLBACK_MENU: u32 = WM_APP + 22;
const WM_APP_TRAY_UPDATE_AVAILABLE: u32 = WM_APP + 23;
const WM_DPICHANGED_MSG: u32 = 0x02E0;
const WM_POWERBROADCAST_MSG: u32 = 0x0218;
const PBT_APMRESUMEAUTOMATIC: usize = 0x0012;
// `NOTIFYICON_VERSION_4` sends `NIN_SELECT = 0x0400` (`WM_USER`) and `NIN_KEYSELECT = 0x0401`.
const SHELL_NIN_SELECT: u32 = 0x0400;
const SHELL_NIN_KEYSELECT: u32 = 0x0401;

const TRAY_RETRY_TIMER_ID: usize = 1;
const TRAY_PAUSE_TIMER_ID: usize = 2;
const PAUSE_TICK_MS: u32 = 15_000;
const UI_ACK_WARM_TIMEOUT_MS: u32 = 500;
const UI_ACK_COLD_TIMEOUT_MS: u32 = 900;
const LEFT_CLICK_DEBOUNCE_MS: u64 = 250;
const RIGHT_CLICK_COALESCE_MS: u64 = 500;
const BALLOON_COOLDOWN_SECS: u64 = 60;
const MAX_PAUSE_SECS: i64 = 86_400;
const NIM_ADD_RETRY_DELAYS_MS: &[u64] = &[250, 500, 1_000, 2_000, 4_000];

const FALLBACK_CMD_RETRY: usize = 1;
const FALLBACK_CMD_TOGGLE_PAUSE: usize = 2;
const FALLBACK_CMD_ENABLE_CAPTURE: usize = 3;
const FALLBACK_CMD_QUIT: usize = 4;

static TRAY_HWND: AtomicIsize = AtomicIsize::new(0);

/// High-level base capture state rendered by the tray icon and tooltip.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum TrayVisualState {
    Active,
    Paused { remaining_mins: u32 },
    Disabled,
}

/// Non-payload attention overlay displayed above the base capture state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum TrayAttention {
    HotkeyConflict(String),
    UnknownPaste,
    Both { shortcut: String },
}

/// Computes the base tray state and attention overlay without leaking any payload.
pub(crate) fn derive_visual_state(
    capture_enabled: bool,
    paused_until_ms: Option<i64>,
    now_ms: i64,
    hotkey_conflict: Option<String>,
    unknown_paste: bool,
) -> (TrayVisualState, Option<TrayAttention>) {
    let base = if !capture_enabled {
        // AC-05.3: Disabled always wins over expired/active pause timers.
        TrayVisualState::Disabled
    } else if let Some(until_ms) = paused_until_ms {
        let rem_ms = until_ms
            .saturating_sub(now_ms)
            .clamp(0, MAX_PAUSE_SECS * 1_000);
        if rem_ms > 0 {
            let mins = (rem_ms as u64).div_ceil(60_000) as u32;
            TrayVisualState::Paused {
                remaining_mins: mins.max(1),
            }
        } else {
            TrayVisualState::Active
        }
    } else {
        TrayVisualState::Active
    };

    let attention = match (hotkey_conflict, unknown_paste) {
        (Some(shortcut), true) => Some(TrayAttention::Both { shortcut }),
        (Some(shortcut), false) => Some(TrayAttention::HotkeyConflict(shortcut)),
        (None, true) => Some(TrayAttention::UnknownPaste),
        (None, false) => None,
    };
    (base, attention)
}

/// Builds a concise, payload-free tooltip respecting default English / `id` locale.
pub(crate) fn format_tooltip(
    base: &TrayVisualState,
    attention: Option<&TrayAttention>,
    locale: &str,
) -> String {
    let is_id = locale == "id";
    let status = match (base, is_id) {
        (TrayVisualState::Active, false) => "Clipvaz — Active".to_owned(),
        (TrayVisualState::Active, true) => "Clipvaz — Aktif".to_owned(),
        (TrayVisualState::Paused { remaining_mins }, false) => {
            format!("Clipvaz — Paused ({remaining_mins}m left)")
        }
        (TrayVisualState::Paused { remaining_mins }, true) => {
            format!("Clipvaz — Dijeda ({remaining_mins}m lagi)")
        }
        (TrayVisualState::Disabled, false) => "Clipvaz — Capture disabled".to_owned(),
        (TrayVisualState::Disabled, true) => "Clipvaz — Tangkapan nonaktif".to_owned(),
    };
    let Some(att) = attention else {
        return status;
    };
    let note = match (att, is_id) {
        (TrayAttention::HotkeyConflict(sc), false) => format!("Shortcut conflict: {sc}"),
        (TrayAttention::HotkeyConflict(sc), true) => format!("Bentrok pintasan: {sc}"),
        (TrayAttention::UnknownPaste, false) => "Last paste status unknown".to_owned(),
        (TrayAttention::UnknownPaste, true) => "Status tempel terakhir tidak pasti".to_owned(),
        (TrayAttention::Both { shortcut }, false) => {
            format!("Conflict ({shortcut}); paste unknown")
        }
        (TrayAttention::Both { shortcut }, true) => {
            format!("Bentrok ({shortcut}); tempel tak pasti")
        }
    };
    format!("{status}\n{note}")
}

/// Copies `text` into a fixed `[u16; N]` Win32 buffer without splitting UTF-16 surrogates,
/// always NUL-terminating.
pub(crate) fn encode_fixed<const N: usize>(text: &str) -> [u16; N] {
    let mut out = [0u16; N];
    let mut pos = 0usize;
    let mut pair = [0u16; 2];
    for ch in text.chars() {
        let encoded = ch.encode_utf16(&mut pair);
        if pos + encoded.len() >= N {
            break;
        }
        for &unit in encoded.iter() {
            out[pos] = unit;
            pos += 1;
        }
    }
    out[pos] = 0;
    out
}

/// Deterministic non-zero `uID` derived from `instance_key` (avoids Windows `NIF_GUID` path pinning).
pub(crate) fn tray_uid_for_instance(instance_key: &str) -> u32 {
    let mut hash: u32 = 0x811c_9dc5;
    for byte in instance_key.bytes() {
        hash ^= u32::from(byte);
        hash = hash.wrapping_mul(0x0100_0193);
    }
    if hash == 0 { 1 } else { hash }
}

/// Debounces rapid left-clicks so a double-click doesn't immediately show-then-hide the popup.
struct ClickCooldown {
    last: Option<Instant>,
    window: Duration,
}

impl ClickCooldown {
    fn new(window_ms: u64) -> Self {
        Self {
            last: None,
            window: Duration::from_millis(window_ms),
        }
    }

    fn allow(&mut self, now: Instant) -> bool {
        if let Some(prev) = self.last
            && now.duration_since(prev) < self.window
        {
            return false;
        }
        self.last = Some(now);
        true
    }
}

/// Deduplicates balloon notifications per event token with a cooldown window.
struct BalloonLimiter {
    last_token: Option<&'static str>,
    last_shown: Option<Instant>,
    cooldown: Duration,
}

impl BalloonLimiter {
    fn new(cooldown_secs: u64) -> Self {
        Self {
            last_token: None,
            last_shown: None,
            cooldown: Duration::from_secs(cooldown_secs),
        }
    }

    fn allow(&mut self, token: &'static str, now: Instant) -> bool {
        if let (Some(prev_tok), Some(prev_at)) = (self.last_token, self.last_shown)
            && prev_tok == token
            && now.duration_since(prev_at) < self.cooldown
        {
            return false;
        }
        self.last_token = Some(token);
        self.last_shown = Some(now);
        true
    }
}

/// Renders the Clipvaz landing-page brand mark (`#0E1218` squircle + `#10B981` emerald
/// clipboard) as a crisp, anti-aliased multi-DPI premultiplied BGRA icon with optional badge.
pub(crate) fn render_tray_icon_bgra(
    size: u32,
    light_taskbar: bool,
    high_contrast: bool,
    state: &TrayVisualState,
    attention: bool,
) -> Vec<u8> {
    fn sdf_rbox(px: f32, py: f32, cx: f32, cy: f32, hx: f32, hy: f32, r: f32) -> f32 {
        let dx = (px - cx).abs() - (hx - r);
        let dy = (py - cy).abs() - (hy - r);
        dx.max(0.0).hypot(dy.max(0.0)) + dx.max(dy).min(0.0) - r
    }
    fn over(dst: [f32; 4], sr: f32, sg: f32, sb: f32, sa: f32) -> [f32; 4] {
        let oa = sa + dst[3] * (1.0 - sa);
        if oa <= 1e-6 {
            return [0.0; 4];
        }
        [
            (sr * sa + dst[0] * dst[3] * (1.0 - sa)) / oa,
            (sg * sa + dst[1] * dst[3] * (1.0 - sa)) / oa,
            (sb * sa + dst[2] * dst[3] * (1.0 - sa)) / oa,
            oa,
        ]
    }

    let s = size.clamp(16, 64) as usize;
    let ss = if s <= 24 { 4usize } else { 2usize };
    let px_size = 32.0 / s as f32;
    let aa = (px_size * 0.55).max(0.05);
    let boost = if px_size >= 1.5 {
        0.28
    } else if px_size >= 1.2 {
        0.14
    } else {
        0.0
    };
    let is_disabled = matches!(state, TrayVisualState::Disabled);
    let dim = if is_disabled { 0.55 } else { 1.0 };

    // Polarity-aware rim/palette matching `web/public/favicon.svg` and High Contrast mode.
    let (bg_c, rim_c, fg_c) = if high_contrast {
        if light_taskbar {
            ([1.0, 1.0, 1.0], [0.0, 0.0, 0.0], [0.0, 0.0, 0.0])
        } else {
            ([0.0, 0.0, 0.0], [1.0, 1.0, 1.0], [1.0, 1.0, 1.0])
        }
    } else if light_taskbar {
        (
            [14.0 / 255.0, 18.0 / 255.0, 24.0 / 255.0],
            [14.0 / 255.0, 18.0 / 255.0, 24.0 / 255.0],
            [16.0 / 255.0, 185.0 / 255.0, 129.0 / 255.0],
        )
    } else {
        (
            [14.0 / 255.0, 18.0 / 255.0, 24.0 / 255.0],
            [45.0 / 255.0, 57.0 / 255.0, 76.0 / 255.0],
            [16.0 / 255.0, 185.0 / 255.0, 129.0 / 255.0],
        )
    };
    let badge = if attention {
        Some([239.0 / 255.0, 68.0 / 255.0, 68.0 / 255.0])
    } else if matches!(state, TrayVisualState::Paused { .. }) {
        Some([245.0 / 255.0, 158.0 / 255.0, 11.0 / 255.0])
    } else {
        None
    };

    let mut buf = vec![0u8; s * s * 4];
    let inv = 1.0 / (ss * ss) as f32;
    for y in 0..s {
        for x in 0..s {
            let mut acc = [0.0f32; 4];
            for sy in 0..ss {
                for sx in 0..ss {
                    let px = (x as f32 + (sx as f32 + 0.5) / ss as f32) * px_size;
                    let py = (y as f32 + (sy as f32 + 0.5) / ss as f32) * px_size;
                    let mut p = [0.0f32; 4];

                    let d_bg = sdf_rbox(px, py, 16.0, 16.0, 15.2, 15.2, 7.6);
                    if d_bg < aa {
                        let cov = (0.5 - d_bg / aa).clamp(0.0, 1.0);
                        p = over(p, bg_c[0], bg_c[1], bg_c[2], cov);
                        let d_rim =
                            (d_bg + (px_size * 0.55).max(0.35)).abs() - (px_size * 0.35).max(0.18);
                        if d_rim < aa {
                            let rcov = (0.5 - d_rim / aa).clamp(0.0, 1.0) * 0.72 * cov;
                            p = over(p, rim_c[0], rim_c[1], rim_c[2], rcov);
                        }
                    }

                    let d_body = sdf_rbox(px, py, 16.0, 17.2, 6.8, 8.2, 2.7).abs() - (1.05 + boost);
                    if d_body < aa {
                        let cov = (0.5 - d_body / aa).clamp(0.0, 1.0) * dim;
                        p = over(p, fg_c[0], fg_c[1], fg_c[2], cov);
                    }

                    let d_tab = sdf_rbox(px, py, 16.0, 8.4, 3.6, 1.9, 1.2);
                    if d_tab < aa {
                        let fcov = (0.5 - d_tab / aa).clamp(0.0, 1.0);
                        p = over(p, bg_c[0], bg_c[1], bg_c[2], fcov);
                    }
                    let d_tab_s = d_tab.abs() - (0.95 + boost * 0.7);
                    if d_tab_s < aa {
                        let scov = (0.5 - d_tab_s / aa).clamp(0.0, 1.0) * dim;
                        p = over(p, fg_c[0], fg_c[1], fg_c[2], scov);
                    }

                    if is_disabled {
                        let dist =
                            ((px - py).abs() / std::f32::consts::SQRT_2) - (0.95 + boost * 0.4);
                        if dist < aa && px > 5.0 && px < 27.0 && py > 5.0 && py < 27.0 {
                            let scov = (0.5 - dist / aa).clamp(0.0, 1.0);
                            p = over(p, 0.65, 0.68, 0.73, scov);
                        }
                    }

                    if let Some(bc) = badge {
                        let d_dot = (px - 24.5).hypot(py - 24.5) - 5.2;
                        if d_dot < aa {
                            let dcov = (0.5 - d_dot / aa).clamp(0.0, 1.0);
                            p = over(p, bg_c[0], bg_c[1], bg_c[2], dcov);
                        }
                        let d_inner = (px - 24.5).hypot(py - 24.5) - 3.9;
                        if d_inner < aa {
                            let icov = (0.5 - d_inner / aa).clamp(0.0, 1.0);
                            p = over(p, bc[0], bc[1], bc[2], icov);
                        }
                    }

                    acc[0] += p[0] * p[3];
                    acc[1] += p[1] * p[3];
                    acc[2] += p[2] * p[3];
                    acc[3] += p[3];
                }
            }
            let idx = (y * s + x) * 4;
            let a = (acc[3] * inv).clamp(0.0, 1.0);
            buf[idx] = (acc[2] * inv * 255.0).round().clamp(0.0, 255.0) as u8;
            buf[idx + 1] = (acc[1] * inv * 255.0).round().clamp(0.0, 255.0) as u8;
            buf[idx + 2] = (acc[0] * inv * 255.0).round().clamp(0.0, 255.0) as u8;
            buf[idx + 3] = (a * 255.0).round().clamp(0.0, 255.0) as u8;
        }
    }
    buf
}

/// Posts an event-driven refresh to the daemon tray window (zero idle polling).
pub fn notify_refresh() {
    let raw = TRAY_HWND.load(Ordering::Relaxed);
    if raw != 0 {
        unsafe { PostMessageW(raw as HWND, WM_APP_TRAY_REFRESH, 0, 0) };
    }
}

/// Posts a tray balloon wakeup event (pending version lives on `DaemonState.updater`).
pub fn notify_update_available_event() {
    let raw = TRAY_HWND.load(Ordering::Relaxed);
    if raw != 0 {
        unsafe { PostMessageW(raw as HWND, WM_APP_TRAY_UPDATE_AVAILABLE, 0, 0) };
    }
}

/// Active tray thread handle that guarantees `NIM_DELETE` cleanup on drop.
pub struct TrayService {
    hwnd: usize,
    thread: Option<JoinHandle<()>>,
}

impl TrayService {
    pub fn start(state: Arc<DaemonState>, instance_key: String) -> Result<Self, u32> {
        let (ready_tx, ready_rx) = std::sync::mpsc::sync_channel::<Result<usize, u32>>(1);
        let thread = thread::Builder::new()
            .name("clipvaz-tray".to_owned())
            .spawn(move || run_tray_thread(state, instance_key, ready_tx))
            .map_err(|_| 1u32)?;
        let hwnd = ready_rx.recv().map_err(|_| 1u32)??;
        Ok(Self {
            hwnd,
            thread: Some(thread),
        })
    }
}

impl Drop for TrayService {
    fn drop(&mut self) {
        if self.hwnd != 0 {
            unsafe { PostMessageW(self.hwnd as HWND, WM_CLOSE, 0, 0) };
            self.hwnd = 0;
        }
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
    }
}

struct OwnedEvent(isize);

impl Drop for OwnedEvent {
    fn drop(&mut self) {
        if self.0 != 0 {
            unsafe { CloseHandle(self.0 as _) };
            self.0 = 0;
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct FallbackSlot {
    seq: u64,
    x: i32,
    y: i32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TrayEvent {
    LeftClick {
        now: Instant,
    },
    RightClick {
        x: i32,
        y: i32,
        now: Instant,
    },
    MenuLaunchResolved {
        seq: u64,
        x: i32,
        y: i32,
        outcome: crate::capture::TrayMenuLaunch,
    },
    AckTimeout {
        seq: u64,
        x: i32,
        y: i32,
    },
    IconResult {
        added: bool,
    },
    TaskbarCreated,
    RetryTimer,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum TrayEffect {
    SpawnUiOpen,
    StartAckWaiter {
        seq: u64,
        x: i32,
        y: i32,
        timeout_ms: u32,
    },
    LogUiFailure {
        code: u32,
    },
    ShowWarningBalloon {
        key: &'static str,
        title: &'static str,
        body: &'static str,
    },
    ShowFallback {
        x: i32,
        y: i32,
    },
    ScheduleRetry {
        delay_ms: u32,
    },
    KillRetry,
    RefreshIcon,
}

/// Pure coordinator owning tray transition ordering, cooldowns, retry backoff,
/// and ack-race invalidation so every path is unit-testable without Explorer.
struct TrayController {
    icon_added: bool,
    retry_idx: usize,
    menu_seq: u64,
    left_cd: ClickCooldown,
    right_cd: ClickCooldown,
    pending_fallback: Option<FallbackSlot>,
}

impl TrayController {
    fn new() -> Self {
        Self {
            icon_added: false,
            retry_idx: 0,
            menu_seq: 0,
            left_cd: ClickCooldown::new(LEFT_CLICK_DEBOUNCE_MS),
            right_cd: ClickCooldown::new(RIGHT_CLICK_COALESCE_MS),
            pending_fallback: None,
        }
    }

    fn next_menu_seq(&mut self) -> u64 {
        self.menu_seq = self.menu_seq.wrapping_add(1);
        self.pending_fallback = None;
        self.menu_seq
    }

    fn handle(&mut self, event: TrayEvent) -> Vec<TrayEffect> {
        let mut out = Vec::new();
        match event {
            TrayEvent::LeftClick { now } => {
                if self.left_cd.allow(now) {
                    out.push(TrayEffect::SpawnUiOpen);
                }
            }
            TrayEvent::RightClick { x, y, now } => {
                if !self.right_cd.allow(now) {
                    return out;
                }
                let seq = self.next_menu_seq();
                self.pending_fallback = Some(FallbackSlot { seq, x, y });
                out.push(TrayEffect::StartAckWaiter {
                    seq,
                    x,
                    y,
                    timeout_ms: 0,
                });
            }
            TrayEvent::MenuLaunchResolved { seq, x, y, outcome } => {
                if seq != self.menu_seq {
                    return out;
                }
                match outcome {
                    crate::capture::TrayMenuLaunch::WarmWoken => {
                        out.push(TrayEffect::StartAckWaiter {
                            seq,
                            x,
                            y,
                            timeout_ms: UI_ACK_WARM_TIMEOUT_MS,
                        });
                    }
                    crate::capture::TrayMenuLaunch::ColdSpawned => {
                        out.push(TrayEffect::StartAckWaiter {
                            seq,
                            x,
                            y,
                            timeout_ms: UI_ACK_COLD_TIMEOUT_MS,
                        });
                    }
                    crate::capture::TrayMenuLaunch::Failed => {
                        self.pending_fallback = None;
                        let _ = self.next_menu_seq();
                        out.push(TrayEffect::LogUiFailure { code: 1 });
                        out.push(TrayEffect::ShowWarningBalloon {
                            key: "ui_unavailable",
                            title: "Clipvaz UI unavailable",
                            body: "Could not open the Clipvaz menu. Opened recovery menu.",
                        });
                        out.push(TrayEffect::ShowFallback { x, y });
                    }
                }
            }
            TrayEvent::AckTimeout { seq, x, y } => {
                if seq != self.menu_seq {
                    return out;
                }
                let exact = self
                    .pending_fallback
                    .take()
                    .filter(|slot| slot.seq == seq)
                    .map(|slot| (slot.x, slot.y))
                    .unwrap_or((x, y));
                let _ = self.next_menu_seq();
                out.push(TrayEffect::LogUiFailure { code: 2 });
                out.push(TrayEffect::ShowWarningBalloon {
                    key: "ui_timeout",
                    title: "Clipvaz UI did not respond",
                    body: "Opened recovery menu so you can pause or quit safely.",
                });
                out.push(TrayEffect::ShowFallback {
                    x: exact.0,
                    y: exact.1,
                });
            }
            TrayEvent::IconResult { added } => {
                if added {
                    self.icon_added = true;
                    self.retry_idx = 0;
                    out.push(TrayEffect::KillRetry);
                } else if !self.icon_added {
                    if let Some(&delay_ms) = NIM_ADD_RETRY_DELAYS_MS.get(self.retry_idx) {
                        self.retry_idx += 1;
                        out.push(TrayEffect::ScheduleRetry {
                            delay_ms: delay_ms as u32,
                        });
                    } else {
                        out.push(TrayEffect::KillRetry);
                    }
                }
            }
            TrayEvent::TaskbarCreated => {
                self.icon_added = false;
                self.retry_idx = 0;
                out.push(TrayEffect::RefreshIcon);
            }
            TrayEvent::RetryTimer => {
                if !self.icon_added {
                    out.push(TrayEffect::RefreshIcon);
                }
            }
        }
        out
    }
}

struct TrayCtx {
    hwnd: HWND,
    state: Arc<DaemonState>,
    instance_key: String,
    uid: u32,
    taskbar_created_msg: u32,
    current_icon: HICON,
    controller: TrayController,
    balloon_limiter: BalloonLimiter,
    menu_gen: Arc<AtomicU64>,
}

impl Drop for TrayCtx {
    fn drop(&mut self) {
        // Invalidate any in-flight ack waiter before exiting.
        self.menu_gen.fetch_add(1, Ordering::Release);
        self.delete_icon();
        if !self.current_icon.is_null() {
            unsafe { DestroyIcon(self.current_icon) };
            self.current_icon = null_mut();
        }
    }
}

thread_local! {
    static TRAY_CTX: std::cell::RefCell<Option<TrayCtx>> = const {
        std::cell::RefCell::new(None)
    };
}

fn read_taskbar_is_light() -> bool {
    let mut val = 0u32;
    let mut size = std::mem::size_of::<u32>() as u32;
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            w!("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize"),
            w!("SystemUsesLightTheme"),
            RRF_RT_REG_DWORD,
            null_mut(),
            (&mut val as *mut u32).cast(),
            &mut size,
        )
    };
    status == 0 && val != 0
}

fn is_high_contrast_active() -> bool {
    use windows_sys::Win32::UI::Accessibility::{HCF_HIGHCONTRASTON, HIGHCONTRASTW};
    use windows_sys::Win32::UI::WindowsAndMessaging::{SPI_GETHIGHCONTRAST, SystemParametersInfoW};
    let mut hc = HIGHCONTRASTW {
        cbSize: std::mem::size_of::<HIGHCONTRASTW>() as u32,
        ..Default::default()
    };
    let ok = unsafe {
        SystemParametersInfoW(
            SPI_GETHIGHCONTRAST,
            hc.cbSize,
            (&mut hc as *mut HIGHCONTRASTW).cast(),
            0,
        )
    };
    ok != 0 && (hc.dwFlags & HCF_HIGHCONTRASTON) != 0
}

fn create_hicon_from_bgra(size: u32, bgra: &[u8]) -> HICON {
    let s = size as i32;
    let bmi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: s,
            biHeight: -s, // top-down DIB
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB,
            ..Default::default()
        },
        bmiColors: [Default::default(); 1],
    };
    let hdc = unsafe { GetDC(null_mut()) };
    let mut bits: *mut std::ffi::c_void = null_mut();
    let color_bmp =
        unsafe { CreateDIBSection(hdc, &bmi, DIB_RGB_COLORS, &mut bits, null_mut(), 0) };
    unsafe { ReleaseDC(null_mut(), hdc) };
    if color_bmp.is_null() || bits.is_null() {
        if !color_bmp.is_null() {
            unsafe { DeleteObject(color_bmp) };
        }
        return null_mut();
    }
    unsafe {
        std::ptr::copy_nonoverlapping(bgra.as_ptr(), bits.cast(), bgra.len());
    }
    let mask_bytes = (s as usize).div_ceil(16) * 2 * s as usize;
    let mask_buf = vec![0u8; mask_bytes];
    let mask_bmp = unsafe { CreateBitmap(s, s, 1, 1, mask_buf.as_ptr().cast()) };
    if mask_bmp.is_null() {
        unsafe { DeleteObject(color_bmp) };
        return null_mut();
    }
    let ii = ICONINFO {
        fIcon: 1,
        xHotspot: 0,
        yHotspot: 0,
        hbmMask: mask_bmp,
        hbmColor: color_bmp,
    };
    let hicon = unsafe { CreateIconIndirect(&ii) };
    unsafe {
        DeleteObject(mask_bmp);
        DeleteObject(color_bmp);
    }
    hicon
}

impl TrayCtx {
    fn base_nid(&self) -> NOTIFYICONDATAW {
        NOTIFYICONDATAW {
            cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: self.hwnd,
            uID: self.uid,
            uFlags: NIF_MESSAGE | NIF_ICON | NIF_TIP | NIF_SHOWTIP,
            uCallbackMessage: WM_APP_TRAY_CALLBACK,
            ..Default::default()
        }
    }

    fn current_visuals(&self) -> (TrayVisualState, Option<TrayAttention>, String, HICON) {
        let now_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as i64;
        let capture_enabled = self.state.capture_enabled.load(Ordering::Acquire);
        let paused_until = self.state.current_paused_until(now_ms);
        let locale = self.state.get_locale();
        let conflict = crate::capture::hotkey_conflict_summary();
        let unknown_paste = self
            .state
            .active_paste
            .lock()
            .ok()
            .and_then(|g| *g)
            .is_some_and(|p| p.insertion == clipvaz_protocol::InsertionState::Unknown);
        let (base, att) = derive_visual_state(
            capture_enabled,
            paused_until,
            now_ms,
            conflict,
            unknown_paste,
        );
        let tip = format_tooltip(&base, att.as_ref(), &locale);
        let dpi = unsafe { GetDpiForWindow(self.hwnd) };
        let raw_size = if dpi > 0 {
            unsafe { GetSystemMetricsForDpi(SM_CXSMICON, dpi) }
        } else {
            unsafe { GetSystemMetrics(SM_CXSMICON) }
        };
        let size = raw_size.clamp(16, 64) as u32;
        let light = read_taskbar_is_light();
        let hc = is_high_contrast_active();
        let bgra = render_tray_icon_bgra(size, light, hc, &base, att.is_some());
        let hicon = create_hicon_from_bgra(size, &bgra);
        (base, att, tip, hicon)
    }

    fn sync_pause_timer(&self, base: &TrayVisualState) {
        if matches!(base, TrayVisualState::Paused { .. }) {
            unsafe { SetTimer(self.hwnd, TRAY_PAUSE_TIMER_ID, PAUSE_TICK_MS, None) };
        } else {
            unsafe { KillTimer(self.hwnd, TRAY_PAUSE_TIMER_ID) };
        }
    }

    fn add_or_update_icon(&mut self) {
        let (base, _att, tip, new_icon) = self.current_visuals();
        self.sync_pause_timer(&base);
        let mut nid = self.base_nid();
        nid.hIcon = if new_icon.is_null() {
            self.current_icon
        } else {
            new_icon
        };
        nid.szTip = encode_fixed::<128>(&tip);
        let ok = if self.controller.icon_added {
            unsafe { Shell_NotifyIconW(NIM_MODIFY, &nid) != 0 }
        } else {
            let added = unsafe { Shell_NotifyIconW(NIM_ADD, &nid) != 0 };
            if added {
                nid.Anonymous.uVersion = NOTIFYICON_VERSION_4;
                let _ = unsafe { Shell_NotifyIconW(NIM_SETVERSION, &nid) };
                for eff in self
                    .controller
                    .handle(TrayEvent::IconResult { added: true })
                {
                    self.run_effect(eff);
                }
                self.maybe_show_intro_balloon();
            }
            added
        };
        if !new_icon.is_null() {
            if !self.current_icon.is_null() {
                unsafe { DestroyIcon(self.current_icon) };
            }
            self.current_icon = new_icon;
        }
        if !ok && !self.controller.icon_added {
            for eff in self
                .controller
                .handle(TrayEvent::IconResult { added: false })
            {
                self.run_effect(eff);
            }
        }
    }

    fn delete_icon(&mut self) {
        if self.controller.icon_added {
            let nid = self.base_nid();
            let _ = unsafe { Shell_NotifyIconW(NIM_DELETE, &nid) };
            self.controller.icon_added = false;
        }
    }

    fn maybe_show_intro_balloon(&mut self) {
        let already = self
            .state
            .store
            .lock()
            .ok()
            .and_then(|s| s.get_tray_intro_shown().ok())
            .unwrap_or(true);
        if already {
            return;
        }
        if let Ok(mut s) = self.state.store.lock() {
            let _ = s.set_tray_intro_shown();
        }
        let shortcut = crate::capture::current_popup_hotkey_label();
        let locale = self.state.get_locale();
        let (title, body) = if locale == "id" {
            (
                "Clipvaz berjalan di system tray",
                format!("Tekan {shortcut} kapan saja untuk membuka riwayat."),
            )
        } else {
            (
                "Clipvaz is running in the system tray",
                format!("Press {shortcut} anytime to open history."),
            )
        };
        self.send_balloon(NIIF_INFO, title, &body);
    }

    fn send_balloon(&self, info_flags: u32, title: &str, body: &str) {
        let mut nid = self.base_nid();
        nid.uFlags = NIF_INFO;
        nid.dwInfoFlags = info_flags;
        nid.szInfoTitle = encode_fixed::<64>(title);
        nid.szInfo = encode_fixed::<256>(body);
        let _ = unsafe { Shell_NotifyIconW(NIM_MODIFY, &nid) };
    }

    fn show_info_balloon(&mut self, token: &'static str, title: &str, body: &str) -> bool {
        if !self.controller.icon_added || !self.balloon_limiter.allow(token, Instant::now()) {
            return false;
        }
        self.send_balloon(NIIF_INFO, title, body);
        true
    }

    fn show_warning_balloon(&mut self, token: &'static str, title: &str, body: &str) {
        if !self.controller.icon_added || !self.balloon_limiter.allow(token, Instant::now()) {
            return;
        }
        self.send_balloon(NIIF_WARNING, title, body);
    }

    fn run_effect(&mut self, effect: TrayEffect) {
        match effect {
            TrayEffect::SpawnUiOpen => {
                crate::capture::spawn_ui_for_instance(&self.instance_key, None);
            }
            TrayEffect::StartAckWaiter {
                seq,
                x,
                y,
                timeout_ms,
            } => {
                if timeout_ms == 0 {
                    // Initial right-click trigger: create event, launch UI, then dispatch resolution.
                    self.menu_gen.store(seq, Ordering::Release);
                    let ack_ev = clipvaz_protocol::tray_ack_event_name(&self.instance_key)
                        .ok()
                        .and_then(|name| {
                            let wide: Vec<u16> =
                                name.encode_utf16().chain(std::iter::once(0)).collect();
                            let h = unsafe { CreateEventW(null(), 1, 0, wide.as_ptr()) };
                            if h.is_null() {
                                None
                            } else {
                                Some(OwnedEvent(h as isize))
                            }
                        });
                    let outcome = crate::capture::spawn_ui_tray_menu(&self.instance_key, x, y);
                    let effects = self.controller.handle(TrayEvent::MenuLaunchResolved {
                        seq,
                        x,
                        y,
                        outcome,
                    });
                    if outcome == crate::capture::TrayMenuLaunch::Failed {
                        for eff in effects {
                            self.run_effect(eff);
                        }
                        return;
                    }
                    let Some(ack_owned) = ack_ev else {
                        return;
                    };
                    let Some(TrayEffect::StartAckWaiter {
                        timeout_ms: wait_ms,
                        ..
                    }) = effects.into_iter().next()
                    else {
                        return;
                    };
                    let tray_hwnd_raw = self.hwnd as isize;
                    let menu_gen = Arc::clone(&self.menu_gen);
                    // Move owned event handle into the waiter thread so `TrayCtx::drop` cannot close it mid-wait.
                    let _ = thread::Builder::new()
                        .name("clipvaz-tray-ack".to_owned())
                        .spawn(move || {
                            let _ev = ack_owned;
                            let wait = unsafe { WaitForSingleObject(_ev.0 as _, wait_ms) };
                            if wait != WAIT_OBJECT_0
                                && menu_gen.load(Ordering::Acquire) == seq
                                && TRAY_HWND.load(Ordering::Acquire) == tray_hwnd_raw
                            {
                                // Pass `seq` via wparam; exact `(x, y)` lives in `controller.pending_fallback`.
                                unsafe {
                                    PostMessageW(
                                        tray_hwnd_raw as HWND,
                                        WM_APP_TRAY_FALLBACK_MENU,
                                        seq as WPARAM,
                                        0,
                                    );
                                }
                            }
                        });
                }
            }
            TrayEffect::LogUiFailure { code } => self.log_ui_failure(code),
            TrayEffect::ShowWarningBalloon { key, title, body } => {
                self.show_warning_balloon(key, title, body);
            }
            TrayEffect::ShowFallback { x, y } => self.show_fallback_menu(x, y),
            TrayEffect::ScheduleRetry { delay_ms } => {
                unsafe { SetTimer(self.hwnd, TRAY_RETRY_TIMER_ID, delay_ms, None) };
            }
            TrayEffect::KillRetry => {
                unsafe { KillTimer(self.hwnd, TRAY_RETRY_TIMER_ID) };
            }
            TrayEffect::RefreshIcon => self.add_or_update_icon(),
        }
    }

    fn dispatch(&mut self, event: TrayEvent) {
        for eff in self.controller.handle(event) {
            self.run_effect(eff);
        }
    }

    fn log_ui_failure(&self, code: u32) {
        if let Some(dir) = std::env::var_os("LOCALAPPDATA") {
            let log_path = std::path::PathBuf::from(dir)
                .join("Clipvaz")
                .join("daemon.log");
            crate::log::append_event(&log_path, "tray_menu_ui_failed", code);
        }
    }

    fn show_fallback_menu(&mut self, x: i32, y: i32) {
        let now_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as i64;
        let capture_enabled = self.state.capture_enabled.load(Ordering::Acquire);
        let is_paused = self.state.current_paused_until(now_ms).is_some();
        let menu = unsafe { CreatePopupMenu() };
        if menu.is_null() {
            return;
        }
        let (capture_cmd, capture_label) = if !capture_enabled {
            (FALLBACK_CMD_ENABLE_CAPTURE, w!("Enable Capture"))
        } else if is_paused {
            (FALLBACK_CMD_TOGGLE_PAUSE, w!("Resume Capture"))
        } else {
            (FALLBACK_CMD_TOGGLE_PAUSE, w!("Pause 15 minutes"))
        };
        unsafe {
            let _ = AppendMenuW(
                menu,
                MF_STRING,
                FALLBACK_CMD_RETRY,
                w!("Retry Open Clipvaz"),
            );
            let _ = AppendMenuW(menu, MF_STRING, capture_cmd, capture_label);
            let _ = AppendMenuW(menu, MF_STRING, FALLBACK_CMD_QUIT, w!("Quit Clipvaz"));
            SetForegroundWindow(self.hwnd);
            let cmd = TrackPopupMenu(
                menu,
                TPM_RETURNCMD | TPM_RIGHTBUTTON | TPM_LEFTALIGN | TPM_BOTTOMALIGN,
                x,
                y,
                0,
                self.hwnd,
                null(),
            ) as usize;
            PostMessageW(self.hwnd, 0, 0, 0);
            DestroyMenu(menu);
            match cmd {
                FALLBACK_CMD_RETRY => {
                    crate::capture::spawn_ui_for_instance(&self.instance_key, None);
                }
                FALLBACK_CMD_ENABLE_CAPTURE => {
                    if self.state.apply_capture_enabled(true).is_err() {
                        self.show_warning_balloon(
                            "fallback_err",
                            "Could not enable capture",
                            "Open Clipvaz to retry.",
                        );
                    }
                }
                FALLBACK_CMD_TOGGLE_PAUSE => {
                    let secs = if is_paused { 0 } else { 15 * 60 };
                    if self.state.apply_pause_secs(secs, now_ms).is_err() {
                        self.show_warning_balloon(
                            "fallback_err",
                            "Could not update pause state",
                            "Open Clipvaz to retry.",
                        );
                    }
                }
                FALLBACK_CMD_QUIT => {
                    self.delete_icon();
                    self.state.request_shutdown();
                }
                _ => {}
            }
        }
    }
}

unsafe extern "system" fn tray_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let taskbar_msg = TRAY_CTX.with_borrow(|slot| slot.as_ref().map(|c| c.taskbar_created_msg));
    if Some(msg) == taskbar_msg && msg != 0 {
        TRAY_CTX.with_borrow_mut(|slot| {
            if let Some(ctx) = slot.as_mut() {
                ctx.dispatch(TrayEvent::TaskbarCreated);
            }
        });
        return 0;
    }

    match msg {
        WM_APP_TRAY_CALLBACK => {
            let ev = (lparam as u32) & 0xFFFF;
            match ev {
                SHELL_NIN_SELECT | SHELL_NIN_KEYSELECT | WM_LBUTTONUP => {
                    TRAY_CTX.with_borrow_mut(|slot| {
                        if let Some(ctx) = slot.as_mut() {
                            ctx.dispatch(TrayEvent::LeftClick {
                                now: Instant::now(),
                            });
                        }
                    });
                }
                WM_CONTEXTMENU | WM_RBUTTONUP => {
                    // `NOTIFYICON_VERSION_4` passes the icon anchor in `wparam` for keyboard
                    // `Shift+F10` / `WM_CONTEXTMENU`; fall back to cursor position if `(0, 0)`.
                    let wx = (wparam as u32 & 0xFFFF) as i16 as i32;
                    let wy = ((wparam as u32 >> 16) & 0xFFFF) as i16 as i32;
                    let (x, y) = if ev == WM_CONTEXTMENU && (wx != 0 || wy != 0) {
                        (wx, wy)
                    } else {
                        let mut pt = POINT::default();
                        unsafe { GetCursorPos(&mut pt) };
                        (pt.x, pt.y)
                    };
                    TRAY_CTX.with_borrow_mut(|slot| {
                        if let Some(ctx) = slot.as_mut() {
                            ctx.dispatch(TrayEvent::RightClick {
                                x,
                                y,
                                now: Instant::now(),
                            });
                        }
                    });
                }
                _ => {}
            }
            0
        }
        WM_APP_TRAY_REFRESH | WM_SETTINGCHANGE | WM_DPICHANGED_MSG => {
            TRAY_CTX.with_borrow_mut(|slot| {
                if let Some(ctx) = slot.as_mut() {
                    ctx.add_or_update_icon();
                }
            });
            0
        }
        WM_APP_TRAY_UPDATE_AVAILABLE => {
            TRAY_CTX.with_borrow_mut(|slot| {
                if let Some(ctx) = slot.as_mut()
                    && let Some(ver) = ctx.state.updater.peek_pending_notify_version()
                {
                    let is_id = ctx.state.get_locale() == "id";
                    let (title, body) = if is_id {
                        (
                            format!("Update Clipvaz {ver} tersedia"),
                            "Buka Settings → Updates untuk mengunduh dan memasang.".to_owned(),
                        )
                    } else {
                        (
                            format!("Clipvaz {ver} is available"),
                            "Open Settings → Updates to download and install.".to_owned(),
                        )
                    };
                    if ctx.show_info_balloon("update_avail", &title, &body) {
                        ctx.state.updater.consume_pending_notify_version();
                    }
                }
            });
            0
        }
        WM_POWERBROADCAST_MSG => {
            if wparam == PBT_APMRESUMEAUTOMATIC {
                TRAY_CTX.with_borrow_mut(|slot| {
                    if let Some(ctx) = slot.as_mut() {
                        ctx.add_or_update_icon();
                    }
                });
            }
            1
        }
        WM_APP_TRAY_FALLBACK_MENU => {
            TRAY_CTX.with_borrow_mut(|slot| {
                if let Some(ctx) = slot.as_mut() {
                    let seq = wparam as u64;
                    let mut pt = POINT::default();
                    unsafe { GetCursorPos(&mut pt) };
                    ctx.dispatch(TrayEvent::AckTimeout {
                        seq,
                        x: pt.x,
                        y: pt.y,
                    });
                }
            });
            0
        }
        WM_TIMER => {
            if wparam == TRAY_RETRY_TIMER_ID {
                unsafe { KillTimer(hwnd, TRAY_RETRY_TIMER_ID) };
                TRAY_CTX.with_borrow_mut(|slot| {
                    if let Some(ctx) = slot.as_mut() {
                        ctx.dispatch(TrayEvent::RetryTimer);
                    }
                });
            } else if wparam == TRAY_PAUSE_TIMER_ID {
                TRAY_CTX.with_borrow_mut(|slot| {
                    if let Some(ctx) = slot.as_mut() {
                        ctx.add_or_update_icon();
                    }
                });
            }
            0
        }
        WM_QUERYENDSESSION => 1,
        WM_ENDSESSION => {
            if wparam != 0 {
                TRAY_CTX.with_borrow_mut(|slot| {
                    if let Some(ctx) = slot.as_mut() {
                        ctx.delete_icon();
                        ctx.state.request_shutdown();
                    }
                });
            }
            0
        }
        WM_CLOSE => {
            TRAY_HWND.store(0, Ordering::Relaxed);
            TRAY_CTX.with_borrow_mut(|slot| {
                if let Some(ctx) = slot.as_mut() {
                    ctx.delete_icon();
                }
            });
            unsafe { DestroyWindow(hwnd) };
            0
        }
        WM_DESTROY => {
            TRAY_CTX.set(None);
            unsafe { PostQuitMessage(0) };
            0
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

fn run_tray_thread(
    state: Arc<DaemonState>,
    instance_key: String,
    ready_tx: std::sync::mpsc::SyncSender<Result<usize, u32>>,
) {
    let hinstance = unsafe { GetModuleHandleW(null_mut()) };
    let class = WNDCLASSW {
        hInstance: hinstance,
        lpszClassName: TRAY_CLASS_NAME,
        lpfnWndProc: Some(tray_wnd_proc),
        ..Default::default()
    };
    unsafe { RegisterClassW(&class) };
    // Hidden top-level window (parent = null_mut(), NOT HWND_MESSAGE) so TaskbarCreated arrives.
    let hwnd = unsafe {
        CreateWindowExW(
            0,
            TRAY_CLASS_NAME,
            w!("ClipvazTray"),
            WS_POPUP,
            0,
            0,
            0,
            0,
            null_mut(),
            null_mut(),
            hinstance,
            null_mut(),
        )
    };
    if hwnd.is_null() {
        let err = unsafe { windows_sys::Win32::Foundation::GetLastError() };
        let _ = ready_tx.send(Err(err));
        return;
    }

    let taskbar_created_msg = unsafe { RegisterWindowMessageW(w!("TaskbarCreated")) };
    let uid = tray_uid_for_instance(&instance_key);
    let mut ctx = TrayCtx {
        hwnd,
        state,
        instance_key,
        uid,
        taskbar_created_msg,
        current_icon: null_mut(),
        controller: TrayController::new(),
        balloon_limiter: BalloonLimiter::new(BALLOON_COOLDOWN_SECS),
        menu_gen: Arc::new(AtomicU64::new(0)),
    };
    ctx.add_or_update_icon();
    TRAY_CTX.set(Some(ctx));
    TRAY_HWND.store(hwnd as isize, Ordering::Relaxed);
    let _ = ready_tx.send(Ok(hwnd as usize));

    let mut msg = MSG::default();
    while unsafe { GetMessageW(&mut msg, null_mut(), 0, 0) } > 0 {
        unsafe {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
    TRAY_HWND.store(0, Ordering::Relaxed);
    TRAY_CTX.set(None);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn derive_visual_state_respects_disabled_over_pause_and_clock_jumps() {
        // Disabled stays Disabled even when pause timer is set or expired.
        let (st, att) = derive_visual_state(false, Some(5_000), 10_000, None, false);
        assert_eq!(st, TrayVisualState::Disabled);
        assert!(att.is_none());

        // Active pause rounds up remaining minutes and clamps extreme clock jumps.
        let (st, _) = derive_visual_state(true, Some(10_000 + 61_000), 10_000, None, false);
        assert_eq!(st, TrayVisualState::Paused { remaining_mins: 2 });

        let (st, _) = derive_visual_state(true, Some(i64::MAX), 0, None, false);
        assert_eq!(
            st,
            TrayVisualState::Paused {
                remaining_mins: 1440
            }
        );

        // Expired pause returns to Active when capture is enabled.
        let (st, _) = derive_visual_state(true, Some(5_000), 10_000, None, false);
        assert_eq!(st, TrayVisualState::Active);

        // Attention overlay combines hotkey conflict + unknown paste cleanly.
        let (_, att) = derive_visual_state(true, None, 0, Some("Alt+V".to_owned()), true);
        assert_eq!(
            att,
            Some(TrayAttention::Both {
                shortcut: "Alt+V".to_owned()
            })
        );
    }

    #[test]
    fn tooltip_respects_locale_payload_free_and_utf16_surrogate_bounds() {
        let tip_en = format_tooltip(
            &TrayVisualState::Paused { remaining_mins: 5 },
            Some(&TrayAttention::HotkeyConflict("Alt+V".to_owned())),
            "en",
        );
        assert!(tip_en.contains("Paused (5m left)"));
        assert!(tip_en.contains("Alt+V"));

        let tip_id = format_tooltip(&TrayVisualState::Disabled, None, "id");
        assert!(tip_id.contains("nonaktif"));

        // Truncate right on an emoji boundary (2 UTF-16 code units each) without splitting surrogates.
        let emoji_flood = "🔒".repeat(100);
        let buf = encode_fixed::<128>(&emoji_flood);
        assert_eq!(buf[127], 0);
        let nul = buf.iter().position(|&u| u == 0).unwrap();
        assert!(nul <= 127);
        assert_eq!(nul % 2, 0, "must not leave lone UTF-16 surrogate");
        assert!(String::from_utf16(&buf[..nul]).is_ok());
    }

    #[test]
    fn uid_debounce_coalesce_and_balloon_cooldown_behave_correctly() {
        assert_ne!(tray_uid_for_instance("v1"), 0);
        assert_ne!(tray_uid_for_instance("v1"), tray_uid_for_instance("e2e_1"));

        let t0 = Instant::now();
        let mut cd = ClickCooldown::new(LEFT_CLICK_DEBOUNCE_MS);
        assert!(cd.allow(t0));
        assert!(!cd.allow(t0 + Duration::from_millis(100)));
        assert!(cd.allow(t0 + Duration::from_millis(260)));

        let mut bl = BalloonLimiter::new(BALLOON_COOLDOWN_SECS);
        assert!(bl.allow("ui_timeout", t0));
        assert!(!bl.allow("ui_timeout", t0 + Duration::from_secs(10)));
        assert!(bl.allow("ui_unavailable", t0 + Duration::from_secs(10)));
        assert!(bl.allow("ui_timeout", t0 + Duration::from_secs(61)));
    }

    #[test]
    fn render_tray_icon_supports_polarity_and_state_badges() {
        let dark = render_tray_icon_bgra(16, false, false, &TrayVisualState::Active, false);
        let light = render_tray_icon_bgra(16, true, false, &TrayVisualState::Active, false);
        let attn = render_tray_icon_bgra(16, false, false, &TrayVisualState::Active, true);
        let paused = render_tray_icon_bgra(
            16,
            false,
            false,
            &TrayVisualState::Paused { remaining_mins: 5 },
            false,
        );
        let disabled = render_tray_icon_bgra(16, false, false, &TrayVisualState::Disabled, false);
        assert_eq!(dark.len(), 16 * 16 * 4);
        assert_ne!(
            dark, light,
            "dark and light taskbar icons must invert polarity"
        );
        assert_ne!(dark, attn, "attention icon must display badge");
        assert_ne!(dark, paused, "paused icon must display badge");
        assert_ne!(dark, disabled, "disabled icon must look distinct");
    }

    #[test]
    fn tray_controller_spawn_failure_emits_single_log_and_balloon() {
        let mut ctrl = TrayController::new();
        let t0 = Instant::now();
        let start = ctrl.handle(TrayEvent::RightClick {
            x: 120,
            y: 340,
            now: t0,
        });
        let seq = match start.as_slice() {
            [TrayEffect::StartAckWaiter { seq, .. }] => *seq,
            other => panic!("unexpected start effects: {other:?}"),
        };
        let fail = ctrl.handle(TrayEvent::MenuLaunchResolved {
            seq,
            x: 120,
            y: 340,
            outcome: crate::capture::TrayMenuLaunch::Failed,
        });
        assert_eq!(
            fail,
            vec![
                TrayEffect::LogUiFailure { code: 1 },
                TrayEffect::ShowWarningBalloon {
                    key: "ui_unavailable",
                    title: "Clipvaz UI unavailable",
                    body: "Could not open the Clipvaz menu. Opened recovery menu.",
                },
                TrayEffect::ShowFallback { x: 120, y: 340 },
            ]
        );
        // A late timeout for the SAME sequence is ignored because pending_fallback was cleared.
        let late_same_seq = ctrl.handle(TrayEvent::AckTimeout {
            seq,
            x: 999,
            y: 999,
        });
        assert!(
            late_same_seq.is_empty(),
            "late ack timeout for resolved seq must be ignored"
        );
        // Advancing seq with a new RightClick also ignores the previous sequence timeout.
        let _ = ctrl.handle(TrayEvent::RightClick {
            x: 0,
            y: 0,
            now: t0 + Duration::from_secs(1),
        });
        let stale = ctrl.handle(TrayEvent::AckTimeout {
            seq,
            x: 999,
            y: 999,
        });
        assert!(stale.is_empty(), "stale ack timeout must be ignored");
    }

    #[test]
    fn tray_controller_preserves_zero_zero_anchor_on_timeout() {
        let mut ctrl = TrayController::new();
        let t0 = Instant::now();
        let start = ctrl.handle(TrayEvent::RightClick {
            x: 0,
            y: 0,
            now: t0,
        });
        let seq = match start.as_slice() {
            [TrayEffect::StartAckWaiter { seq, .. }] => *seq,
            other => panic!("unexpected start effects: {other:?}"),
        };
        let timeout = ctrl.handle(TrayEvent::AckTimeout {
            seq,
            x: 500,
            y: 600,
        });
        assert_eq!(
            timeout.last(),
            Some(&TrayEffect::ShowFallback { x: 0, y: 0 })
        );
    }

    #[test]
    fn tray_controller_retry_backoff_and_taskbar_created() {
        let mut ctrl = TrayController::new();
        for &expected in NIM_ADD_RETRY_DELAYS_MS {
            assert_eq!(
                ctrl.handle(TrayEvent::IconResult { added: false }),
                vec![TrayEffect::ScheduleRetry {
                    delay_ms: expected as u32
                }]
            );
        }
        assert_eq!(
            ctrl.handle(TrayEvent::IconResult { added: false }),
            vec![TrayEffect::KillRetry]
        );
        assert_eq!(
            ctrl.handle(TrayEvent::IconResult { added: true }),
            vec![TrayEffect::KillRetry]
        );
        assert_eq!(
            ctrl.handle(TrayEvent::RetryTimer),
            Vec::<TrayEffect>::new(),
            "RetryTimer must no-op once icon is added"
        );
        assert_eq!(
            ctrl.handle(TrayEvent::TaskbarCreated),
            vec![TrayEffect::RefreshIcon]
        );
        assert!(!ctrl.icon_added);
        assert_eq!(ctrl.retry_idx, 0);
    }
}
