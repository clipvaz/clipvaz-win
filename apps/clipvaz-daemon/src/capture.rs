//! Win32 clipboard format listener (`<5 ms` callback enqueue) and bounded worker.
//! Capture stays disabled by default (`CaptureState::Disabled`) until explicit P1-10 opt-in.

use std::ffi::OsString;
use std::os::windows::ffi::OsStringExt;
use std::ptr::null_mut;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, SyncSender, TrySendError, sync_channel};
use std::thread::{self, JoinHandle};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use clipvaz_core::ClipKind;
use clipvaz_core::file_list::{DROPFILES_HEADER_BYTES, MAX_FILE_LIST_BYTES, parse_dropfiles};
use clipvaz_core::image_dib::{
    MAX_DIB_BYTES, format_image_preview, parse_dib_header, parse_png_header,
};
use clipvaz_core::rich_table::{
    MAX_COMPANION_PNG_BYTES, MAX_HTML_BYTES, detect_tsv_table, extract_cf_html_source_url,
    is_valid_rtf, is_valid_svg,
};
use clipvaz_core::sensitive::detect_sensitive;
use windows_sys::Win32::Foundation::{CloseHandle, HWND, LPARAM, LRESULT, WPARAM};
use windows_sys::Win32::System::DataExchange::{
    AddClipboardFormatListener, GetClipboardData, GetClipboardOwner, GetClipboardSequenceNumber,
    IsClipboardFormatAvailable, RegisterClipboardFormatW, RemoveClipboardFormatListener,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Memory::{GlobalLock, GlobalSize, GlobalUnlock};
use windows_sys::Win32::System::Threading::{
    OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_KEYUP, MOD_ALT,
    MOD_CONTROL, MOD_NOREPEAT, MOD_SHIFT, MOD_WIN, RegisterHotKey, SendInput, UnregisterHotKey,
    VK_CONTROL, VK_LWIN, VK_MENU, VK_RWIN, VK_SHIFT,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, FindWindowW,
    GetForegroundWindow, GetMessageW, GetWindowTextW, GetWindowThreadProcessId, HHOOK,
    HWND_MESSAGE, KBDLLHOOKSTRUCT, LLKHF_INJECTED, MSG, PostMessageW, PostQuitMessage,
    RegisterClassW, SetWindowsHookExW, TranslateMessage, UnhookWindowsHookEx, WH_KEYBOARD_LL,
    WM_APP, WM_CLIPBOARDUPDATE, WM_CLOSE, WM_DESTROY, WM_HOTKEY, WM_KEYDOWN, WM_KEYUP,
    WM_SYSKEYDOWN, WM_SYSKEYUP, WNDCLASSW,
};
use windows_sys::core::w;

use crate::capture_policy::{
    CAPTURE_QUEUE_CAPACITY, CaptureCounters, ExclusionDecision, MAX_TEXT_BYTES, SourceFacts,
    evaluate_exclusion,
};
use crate::ipc::DaemonState;
use crate::storage::{CaptureInput, FormatPart};

const CF_DIB: u32 = 8;
const CF_UNICODETEXT: u32 = 13;
const CF_HDROP: u32 = 15;
const CF_DIBV5: u32 = 17;
const OPEN_CLIPBOARD_RETRIES: usize = 15;
const OPEN_CLIPBOARD_BACKOFF_MS: u64 = 10;
const HOTKEY_POPUP_ID: i32 = 1;
const HOTKEY_PLAIN_PASTE_ID: i32 = 3;
const LISTENER_CLASS_NAME: *const u16 = w!("ClipvazCaptureListenerV1");

static PLAIN_PASTE_IN_FLIGHT: AtomicBool = AtomicBool::new(false);

struct ResetFlagOnDrop(&'static AtomicBool);

impl Drop for ResetFlagOnDrop {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

/// Shared sender state read inside the `WM_CLIPBOARDUPDATE` callback.
/// Only atomic loads + `try_send` execute inside the callback (`<5 ms` budget).
struct CallbackContext {
    enabled: Arc<AtomicBool>,
    sender: SyncSender<u32>,
    counters: Arc<CaptureCounters>,
}

thread_local! {
    static CALLBACK_CTX: std::cell::RefCell<Option<CallbackContext>> = const {
        std::cell::RefCell::new(None)
    };
}

unsafe extern "system" fn listener_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_CLIPBOARDUPDATE => {
            CALLBACK_CTX.with_borrow(|slot| {
                let Some(ctx) = slot.as_ref() else {
                    return;
                };
                if !ctx.enabled.load(Ordering::Relaxed) {
                    CaptureCounters::inc(&ctx.counters.dropped_disabled);
                    return;
                }
                let seq = unsafe { GetClipboardSequenceNumber() };
                if seq == 0 {
                    return;
                }
                match ctx.sender.try_send(seq) {
                    Ok(()) => CaptureCounters::inc(&ctx.counters.enqueued),
                    Err(TrySendError::Full(_)) => {
                        CaptureCounters::inc(&ctx.counters.dropped_queue_full);
                    }
                    Err(TrySendError::Disconnected(_)) => {}
                }
            });
            0
        }
        WM_HOTKEY => {
            if wparam == HOTKEY_POPUP_ID as WPARAM {
                spawn_ui_popup();
            } else if wparam == HOTKEY_PLAIN_PASTE_ID as WPARAM
                && !PLAIN_PASTE_IN_FLIGHT.swap(true, Ordering::AcqRel)
            {
                let guard = ResetFlagOnDrop(&PLAIN_PASTE_IN_FLIGHT);
                if let Err(err) = thread::Builder::new()
                    .name("clipvaz-plain-paste".to_owned())
                    .spawn(move || {
                        let _guard = guard;
                        run_direct_plain_paste();
                    })
                {
                    let code = err.raw_os_error().unwrap_or(0).unsigned_abs();
                    eprintln!("clipvaz-daemon: plain_paste_spawn_failed code={code}");
                }
            }
            0
        }
        WM_APP_RELOAD_HOTKEY => {
            unsafe {
                let _ = UnregisterHotKey(hwnd, HOTKEY_POPUP_ID);
                let _ = UnregisterHotKey(hwnd, HOTKEY_PLAIN_PASTE_ID);
            }
            uninstall_win_v_hook();
            apply_hotkey_registration(hwnd, wparam);
            0
        }
        WM_APP_WIN_V_PRESSED => {
            mask_win_key_tap();
            spawn_ui_popup();
            0
        }
        WM_APP_REVERIFY_LISTENER => {
            unsafe {
                let _ = RemoveClipboardFormatListener(hwnd);
                let ok = AddClipboardFormatListener(hwnd) != 0;
                if !ok {
                    eprintln!("clipvaz-daemon: clipboard listener reverify failed");
                    if let Some(dir) = std::env::var_os("LOCALAPPDATA") {
                        let log_path = std::path::PathBuf::from(dir)
                            .join("Clipvaz")
                            .join("daemon.log");
                        crate::log::append_event(&log_path, "listener_reverify_failed", 1);
                    }
                }
            }
            0
        }
        WM_CLOSE => {
            LISTENER_HWND.store(0, Ordering::Relaxed);
            uninstall_win_v_hook();
            unsafe {
                let _ = UnregisterHotKey(hwnd, HOTKEY_POPUP_ID);
                let _ = UnregisterHotKey(hwnd, HOTKEY_PLAIN_PASTE_ID);
                let _ = RemoveClipboardFormatListener(hwnd);
                DestroyWindow(hwnd);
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

/// Running clipboard listener + bounded capture worker pair.
pub struct CaptureService {
    listener_hwnd: usize,
    listener_thread: Option<JoinHandle<()>>,
    worker_thread: Option<JoinHandle<()>>,
    pub counters: Arc<CaptureCounters>,
}

impl CaptureService {
    /// Starts the hidden message-only clipboard listener and bounded worker thread.
    /// Does not read clipboard contents while `state.capture_enabled` is `false`.
    pub fn start(state: Arc<DaemonState>) -> Result<Self, u32> {
        let counters = Arc::new(CaptureCounters::default());
        let (sender, receiver) = sync_channel::<u32>(CAPTURE_QUEUE_CAPACITY);
        let (ready_tx, ready_rx) = sync_channel::<Result<usize, u32>>(1);

        let worker_counters = Arc::clone(&counters);
        let worker_state = Arc::clone(&state);
        let worker_thread = thread::Builder::new()
            .name("clipvaz-capture-worker".to_owned())
            .spawn(move || {
                worker_loop(receiver, worker_state, worker_counters);
            })
            .map_err(|_| 1u32)?;

        let cb_enabled = Arc::clone(&state.capture_enabled);
        let cb_counters = Arc::clone(&counters);
        let initial_preset_code = hotkey_preset_to_code(&state.get_hotkey_preset());
        let _ = crate::image_codec::prune_expired_drag_exports(15 * 60);
        let listener_thread = thread::Builder::new()
            .name("clipvaz-capture-listener".to_owned())
            .spawn(move || {
                let hwnd = match create_message_window() {
                    Ok(h) => h,
                    Err(err) => {
                        let _ = ready_tx.send(Err(err));
                        return;
                    }
                };
                if unsafe { AddClipboardFormatListener(hwnd) } == 0 {
                    let err = unsafe { windows_sys::Win32::Foundation::GetLastError() };
                    unsafe { DestroyWindow(hwnd) };
                    let _ = ready_tx.send(Err(err));
                    return;
                }
                LISTENER_HWND.store(hwnd as isize, Ordering::Relaxed);
                apply_hotkey_registration(hwnd, initial_preset_code);
                // Copy & Accumulate (`Ctrl+Alt+C`) is deferred post-launch per docs/BRIEF.md FR-08.
                CALLBACK_CTX.set(Some(CallbackContext {
                    enabled: cb_enabled,
                    sender,
                    counters: cb_counters,
                }));
                let _ = ready_tx.send(Ok(hwnd as usize));

                let mut msg = MSG::default();
                while unsafe { GetMessageW(&mut msg, null_mut(), 0, 0) } > 0 {
                    unsafe {
                        TranslateMessage(&msg);
                        DispatchMessageW(&msg);
                    }
                }
                CALLBACK_CTX.set(None);
            })
            .map_err(|_| 1u32)?;

        let hwnd = match ready_rx.recv() {
            Ok(Ok(h)) => h,
            Ok(Err(err)) => {
                let _ = listener_thread.join();
                let _ = worker_thread.join();
                return Err(err);
            }
            Err(_) => {
                let _ = listener_thread.join();
                let _ = worker_thread.join();
                return Err(1);
            }
        };

        Ok(Self {
            listener_hwnd: hwnd,
            listener_thread: Some(listener_thread),
            worker_thread: Some(worker_thread),
            counters,
        })
    }

    /// Stops listener and worker threads cleanly without touching the clipboard.
    pub fn stop(mut self) {
        if self.listener_hwnd != 0 {
            let hwnd = self.listener_hwnd as HWND;
            unsafe { PostMessageW(hwnd, WM_CLOSE, 0, 0) };
            self.listener_hwnd = 0;
        }
        if let Some(handle) = self.listener_thread.take() {
            let _ = handle.join();
        }
        if let Some(handle) = self.worker_thread.take() {
            let _ = handle.join();
        }
        let _ = crate::image_codec::prune_expired_drag_exports(0);
    }
}

impl Drop for CaptureService {
    fn drop(&mut self) {
        if self.listener_hwnd != 0 {
            let hwnd = self.listener_hwnd as HWND;
            unsafe { PostMessageW(hwnd, WM_CLOSE, 0, 0) };
            self.listener_hwnd = 0;
        }
        if let Some(handle) = self.listener_thread.take() {
            let _ = handle.join();
        }
        if let Some(handle) = self.worker_thread.take() {
            let _ = handle.join();
        }
        let _ = crate::image_codec::prune_expired_drag_exports(0);
    }
}

use clipvaz_protocol::{WM_APP_TRAY_MENU_OFFSET, WM_APP_WAKE_UI_OFFSET};

const WM_APP_WAKE_UI: u32 = WM_APP + WM_APP_WAKE_UI_OFFSET;
const WM_APP_RELOAD_HOTKEY: u32 = WM_APP + 2;
const WM_APP_REVERIFY_LISTENER: u32 = WM_APP + 3;
const WM_APP_WIN_V_PRESSED: u32 = WM_APP + 4;
const WM_APP_TRAY_MENU: u32 = WM_APP + WM_APP_TRAY_MENU_OFFSET;

static ALLOW_WIN_V_HOOK: AtomicBool = AtomicBool::new(false);
static WIN_V_HOOK_ACTIVE: AtomicBool = AtomicBool::new(false);
static WIN_V_HELD: AtomicBool = AtomicBool::new(false);

/// Controls whether the daemon may install the reversible runtime `WH_KEYBOARD_LL` hook
/// for default `Win+V` capture (`true` for interactive desktop runs, `false` for `--no-tray` tests).
pub fn set_allow_win_v_hook(allow: bool) {
    ALLOW_WIN_V_HOOK.store(allow, Ordering::Release);
}

thread_local! {
    static WIN_V_HOOK: std::cell::Cell<HHOOK> = const { std::cell::Cell::new(null_mut()) };
}

/// Pure decision helper for the `<1 ms` opt-in `WH_KEYBOARD_LL` `Win+V` override hook (`NFR-10`).
/// Returns `true` only for a real (non-injected) bare `Win+V` key-down (no Ctrl/Alt/Shift).
const fn should_intercept_win_v(
    msg: u32,
    vk: u32,
    flags: u32,
    win_down: bool,
    ctrl_down: bool,
    alt_down: bool,
    shift_down: bool,
) -> bool {
    if (flags & LLKHF_INJECTED) != 0 {
        return false;
    }
    let is_down = msg == WM_KEYDOWN || msg == WM_SYSKEYDOWN;
    is_down && vk == b'V' as u32 && win_down && !ctrl_down && !alt_down && !shift_down
}

/// `<1 ms` opt-in low-level hook (`AC-08.3`, `NFR-10`): zero I/O, zero heap allocation, zero locks.
unsafe extern "system" fn win_v_ll_hook_proc(
    n_code: i32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if n_code >= 0 && lparam != 0 {
        let kb = unsafe { &*(lparam as *const KBDLLHOOKSTRUCT) };
        let msg = wparam as u32;
        let is_up = msg == WM_KEYUP || msg == WM_SYSKEYUP;
        if is_up
            && (kb.vkCode == b'V' as u32
                || kb.vkCode == VK_LWIN as u32
                || kb.vkCode == VK_RWIN as u32)
        {
            WIN_V_HELD.store(false, Ordering::Release);
        } else {
            let win_down = unsafe {
                GetAsyncKeyState(i32::from(VK_LWIN)) < 0 || GetAsyncKeyState(i32::from(VK_RWIN)) < 0
            };
            let ctrl_down = unsafe { GetAsyncKeyState(i32::from(VK_CONTROL)) < 0 };
            let alt_down = unsafe { GetAsyncKeyState(i32::from(VK_MENU)) < 0 };
            let shift_down = unsafe { GetAsyncKeyState(i32::from(VK_SHIFT)) < 0 };
            if should_intercept_win_v(
                msg, kb.vkCode, kb.flags, win_down, ctrl_down, alt_down, shift_down,
            ) {
                if !WIN_V_HELD.swap(true, Ordering::AcqRel) {
                    let hwnd = LISTENER_HWND.load(Ordering::Relaxed);
                    if hwnd != 0 {
                        unsafe { PostMessageW(hwnd as HWND, WM_APP_WIN_V_PRESSED, 0, 0) };
                    }
                }
                return 1;
            }
        }
    }
    unsafe { CallNextHookEx(null_mut(), n_code, wparam, lparam) }
}

fn install_win_v_hook() -> bool {
    if WIN_V_HOOK_ACTIVE.load(Ordering::Relaxed) {
        return true;
    }
    let hook =
        unsafe { SetWindowsHookExW(WH_KEYBOARD_LL, Some(win_v_ll_hook_proc), null_mut(), 0) };
    if hook.is_null() {
        return false;
    }
    WIN_V_HOOK.with(|slot| slot.set(hook));
    WIN_V_HOOK_ACTIVE.store(true, Ordering::Release);
    WIN_V_HELD.store(false, Ordering::Release);
    true
}

fn uninstall_win_v_hook() {
    WIN_V_HOOK.with(|slot| {
        let hook = slot.replace(null_mut());
        if !hook.is_null() {
            unsafe {
                let _ = UnhookWindowsHookEx(hook);
            }
        }
    });
    WIN_V_HOOK_ACTIVE.store(false, Ordering::Release);
    WIN_V_HELD.store(false, Ordering::Release);
}

/// Sends an unassigned virtual key (`0xE8`) on the listener thread (never inside the hook)
/// so releasing `Win` after swallowing `Win+V` does not pop open the Windows Start menu.
fn mask_win_key_tap() {
    let win_still_down = unsafe {
        GetAsyncKeyState(i32::from(VK_LWIN)) < 0 || GetAsyncKeyState(i32::from(VK_RWIN)) < 0
    };
    if !win_still_down {
        return;
    }
    const VK_MENU_MASK: u16 = 0xE8;
    let inputs = [
        INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: VK_MENU_MASK,
                    wScan: 0,
                    dwFlags: 0,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        },
        INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: VK_MENU_MASK,
                    wScan: 0,
                    dwFlags: KEYEVENTF_KEYUP,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        },
    ];
    unsafe {
        let _ = SendInput(
            inputs.len() as u32,
            inputs.as_ptr(),
            std::mem::size_of::<INPUT>() as i32,
        );
    }
}

static INSTANCE_KEY_SLOT: std::sync::OnceLock<String> = std::sync::OnceLock::new();

pub fn set_instance_key(key: &str) {
    let _ = INSTANCE_KEY_SLOT.set(key.to_owned());
}

fn current_instance_key() -> &'static str {
    INSTANCE_KEY_SLOT.get().map(String::as_str).unwrap_or("v1")
}

static LISTENER_HWND: std::sync::atomic::AtomicIsize = std::sync::atomic::AtomicIsize::new(0);
static HOTKEY_POPUP_CONFLICT: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);
static HOTKEY_PLAIN_PASTE_CONFLICT: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);
static HOTKEY_LAST_PRESET_CODE: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(4);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct HotkeyPlan {
    popup_mods: u32,
    popup_label: &'static str,
    register_plain_paste: bool,
    plain_paste_collides_with_popup: bool,
}

fn preset_to_code(preset: clipvaz_protocol::HotkeyPreset) -> usize {
    match preset {
        clipvaz_protocol::HotkeyPreset::CtrlShiftV => 0,
        clipvaz_protocol::HotkeyPreset::AltV => 1,
        clipvaz_protocol::HotkeyPreset::CtrlAltV => 2,
        clipvaz_protocol::HotkeyPreset::WinShiftV => 3,
        clipvaz_protocol::HotkeyPreset::WinV => 4,
    }
}

fn code_to_preset(code: usize) -> clipvaz_protocol::HotkeyPreset {
    match code {
        0 => clipvaz_protocol::HotkeyPreset::CtrlShiftV,
        1 => clipvaz_protocol::HotkeyPreset::AltV,
        2 => clipvaz_protocol::HotkeyPreset::CtrlAltV,
        3 => clipvaz_protocol::HotkeyPreset::WinShiftV,
        _ => clipvaz_protocol::HotkeyPreset::WinV,
    }
}

fn hotkey_preset_to_code(preset: &str) -> usize {
    preset_to_code(clipvaz_protocol::HotkeyPreset::from_slug_or_default(preset))
}

fn resolve_hotkey_plan(code: usize) -> HotkeyPlan {
    let preset = code_to_preset(code);
    let popup_mods = match preset {
        clipvaz_protocol::HotkeyPreset::CtrlShiftV => MOD_CONTROL | MOD_SHIFT | MOD_NOREPEAT,
        clipvaz_protocol::HotkeyPreset::AltV => MOD_ALT | MOD_NOREPEAT,
        clipvaz_protocol::HotkeyPreset::CtrlAltV => MOD_CONTROL | MOD_ALT | MOD_NOREPEAT,
        clipvaz_protocol::HotkeyPreset::WinShiftV => MOD_WIN | MOD_SHIFT | MOD_NOREPEAT,
        clipvaz_protocol::HotkeyPreset::WinV => MOD_WIN | MOD_NOREPEAT,
    };
    let collides = preset == clipvaz_protocol::HotkeyPreset::CtrlShiftV;
    HotkeyPlan {
        popup_mods,
        popup_label: preset.label(),
        register_plain_paste: !collides,
        plain_paste_collides_with_popup: collides,
    }
}

fn apply_hotkey_registration(hwnd: HWND, code: usize) {
    let plan = resolve_hotkey_plan(code);
    HOTKEY_LAST_PRESET_CODE.store(code, Ordering::Relaxed);
    let mut popup_ok =
        unsafe { RegisterHotKey(hwnd, HOTKEY_POPUP_ID, plan.popup_mods, b'V' as u32) != 0 };
    // Instant default Win+V support (AC-08.3 / NFR-10): Explorer does not release Win+V
    // without restarting explorer.exe, so use our <1 ms reversible WH_KEYBOARD_LL hook
    // whenever allowed (interactive desktop runs or explicit registry override) with zero
    // registry mutation and zero shell restart.
    if !popup_ok
        && code == 4
        && (ALLOW_WIN_V_HOOK.load(Ordering::Acquire)
            || crate::autostart::is_win_v_override_enabled())
    {
        popup_ok = install_win_v_hook();
    }
    HOTKEY_POPUP_CONFLICT.store(!popup_ok, Ordering::Relaxed);
    if !popup_ok {
        eprintln!(
            "clipvaz-daemon: popup hotkey unavailable (conflict={})",
            plan.popup_label
        );
    }
    let plain_conflict = if plan.register_plain_paste {
        let plain_ok = unsafe {
            RegisterHotKey(
                hwnd,
                HOTKEY_PLAIN_PASTE_ID,
                MOD_CONTROL | MOD_SHIFT | MOD_NOREPEAT,
                b'V' as u32,
            ) != 0
        };
        if !plain_ok {
            eprintln!("clipvaz-daemon: plain paste hotkey unavailable (conflict=Ctrl+Shift+V)");
        }
        !plain_ok
    } else {
        plan.plain_paste_collides_with_popup
    };
    HOTKEY_PLAIN_PASTE_CONFLICT.store(plain_conflict, Ordering::Relaxed);
    crate::tray::notify_refresh();
}

/// Live-reloads the daemon's global popup hotkey (`P2-01` / `FR-08`).
pub fn reload_global_hotkey(preset: &str) {
    let raw = LISTENER_HWND.load(Ordering::Relaxed);
    if raw != 0 {
        let code = hotkey_preset_to_code(preset);
        unsafe { PostMessageW(raw as HWND, WM_APP_RELOAD_HOTKEY, code, 0) };
    }
}

const HOTKEY_PROBE_ID: i32 = 0x0FFF;

const PROBED_HOTKEY_PRESETS: &[(&str, usize)] = &[
    ("ctrl_shift_v", 0),
    ("alt_v", 1),
    ("ctrl_alt_v", 2),
    ("win_shift_v", 3),
];

static HOTKEY_PROBE_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Returns `true` when `Ctrl+Shift+V` is currently registered by Clipvaz itself
/// as the Direct Plain Paste shortcut (so probing must NOT flag it as an external conflict).
const fn is_self_owned_plain_paste(
    probe_code: usize,
    active_code: usize,
    plain_conflict: bool,
) -> bool {
    probe_code == 0 && active_code != 0 && !plain_conflict
}

/// Probes each hotkey preset with a temporary `RegisterHotKey` on the calling thread,
/// skipping unregistration of active Clipvaz shortcuts (PowerToys `HasConflictWithSystemHotkey`).
pub fn probe_hotkey_conflicts() -> Vec<String> {
    let _guard = HOTKEY_PROBE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let active_code = HOTKEY_LAST_PRESET_CODE.load(Ordering::Relaxed);
    let active_conflict = HOTKEY_POPUP_CONFLICT.load(Ordering::Relaxed);
    let plain_conflict = HOTKEY_PLAIN_PASTE_CONFLICT.load(Ordering::Relaxed);
    let mut conflicts = Vec::new();
    for &(name, code) in PROBED_HOTKEY_PRESETS {
        if code == active_code {
            if active_conflict {
                conflicts.push(name.to_owned());
            }
            continue;
        }
        // Clipvaz itself holds Ctrl+Shift+V for Direct Plain Paste when active preset != ctrl_shift_v.
        if is_self_owned_plain_paste(code, active_code, plain_conflict) {
            continue;
        }
        let plan = resolve_hotkey_plan(code);
        let ok = unsafe {
            RegisterHotKey(null_mut(), HOTKEY_PROBE_ID, plan.popup_mods, b'V' as u32) != 0
        };
        if ok {
            unsafe {
                let _ = UnregisterHotKey(null_mut(), HOTKEY_PROBE_ID);
            }
        } else {
            conflicts.push(name.to_owned());
        }
    }
    conflicts
}

/// Returns true if either the popup or Direct Plain Paste hotkey failed registration (`NEG-28`).
pub fn is_hotkey_conflicted() -> bool {
    HOTKEY_POPUP_CONFLICT.load(Ordering::Relaxed)
        || HOTKEY_PLAIN_PASTE_CONFLICT.load(Ordering::Relaxed)
}

/// Returns the active popup shortcut label (e.g. `"Alt+V"`) for tray notifications.
pub fn current_popup_hotkey_label() -> &'static str {
    resolve_hotkey_plan(HOTKEY_LAST_PRESET_CODE.load(Ordering::Relaxed)).popup_label
}

/// Returns a concise, payload-free description of conflicted shortcut(s) for tray tooltips (`AC-08.4`).
pub fn hotkey_conflict_summary() -> Option<String> {
    let popup = HOTKEY_POPUP_CONFLICT.load(Ordering::Relaxed);
    let plain = HOTKEY_PLAIN_PASTE_CONFLICT.load(Ordering::Relaxed);
    let label = current_popup_hotkey_label();
    match (popup, plain) {
        (true, true) => Some(format!("{label}, Ctrl+Shift+V")),
        (true, false) => Some(label.to_owned()),
        (false, true) => Some("Ctrl+Shift+V".to_owned()),
        (false, false) => None,
    }
}

/// Re-registers the clipboard format listener on the listener thread after sleep/wake (`WM_POWERBROADCAST`).
pub fn request_listener_reverify() {
    let raw = LISTENER_HWND.load(Ordering::Relaxed);
    if raw != 0 {
        unsafe { PostMessageW(raw as HWND, WM_APP_REVERIFY_LISTENER, 0, 0) };
    }
}

fn resolve_ui_exe_path(
    daemon_exe: &std::path::Path,
    override_env: Option<&std::ffi::OsStr>,
) -> std::path::PathBuf {
    if let Some(raw) = override_env.filter(|v| !v.is_empty()) {
        let candidate = std::path::PathBuf::from(raw);
        if candidate.is_file() {
            return candidate;
        }
    }
    daemon_exe.with_file_name("clipvaz-ui.exe")
}

fn spawn_ui_popup() {
    let _ = spawn_ui_for_instance(current_instance_key(), None);
}

fn find_ui_window(instance_key: &str) -> HWND {
    let cls = clipvaz_protocol::ui_window_class_for_instance(instance_key);
    let wide: Vec<u16> = cls.encode_utf16().chain(std::iter::once(0)).collect();
    unsafe { FindWindowW(wide.as_ptr(), std::ptr::null()) }
}

fn spawn_ui_command(
    instance_key: &str,
    args: &[&str],
) -> Result<std::path::PathBuf, (std::path::PathBuf, i32)> {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let exe = std::env::current_exe().map_err(|e| {
        (
            std::path::PathBuf::from("clipvaz-ui.exe"),
            e.raw_os_error().unwrap_or(-1),
        )
    })?;
    let ui_exe = resolve_ui_exe_path(&exe, std::env::var_os("CLIPVAZ_UI_EXE").as_deref());
    let mut cmd = std::process::Command::new(&ui_exe);
    cmd.args(clipvaz_protocol::instance_cli_args(instance_key));
    cmd.args(args)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
        .map(|_| ui_exe.clone())
        .map_err(|err| (ui_exe, err.raw_os_error().unwrap_or(-1)))
}

/// Wakes an existing warm-hidden `clipvaz-ui` for `instance_key`, or spawns a fresh hidden child.
pub(crate) fn spawn_ui_for_instance(instance_key: &str, extra_arg: Option<&str>) -> bool {
    // Fast path (< 0.1 ms): wake existing warm-hidden clipvaz-ui window for this instance.
    let existing = find_ui_window(instance_key);
    if !existing.is_null() && extra_arg.is_none() {
        let _ = unsafe { PostMessageW(existing, WM_APP_WAKE_UI, 0, 0) };
        return true;
    }
    let args: Vec<&str> = extra_arg.into_iter().collect();
    match spawn_ui_command(instance_key, &args) {
        Ok(_) => true,
        Err((ui_exe, os_code)) => {
            eprintln!(
                "clipvaz-daemon: failed to spawn clipvaz-ui (os_error={os_code}): {}",
                ui_exe.display()
            );
            if let Some(dir) = std::env::var_os("LOCALAPPDATA") {
                let log_path = std::path::PathBuf::from(dir)
                    .join("Clipvaz")
                    .join("daemon.log");
                crate::log::append_event(&log_path, "spawn_ui_failed", os_code.unsigned_abs());
            }
            false
        }
    }
}

/// Result of dispatching a tray context menu open request to `clipvaz-ui`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TrayMenuLaunch {
    WarmWoken,
    ColdSpawned,
    Failed,
}

/// Opens the Fluent 2 tray context menu at screen coordinates `(x, y)` via warm wake or cold spawn.
pub(crate) fn spawn_ui_tray_menu(instance_key: &str, x: i32, y: i32) -> TrayMenuLaunch {
    let existing = find_ui_window(instance_key);
    if !existing.is_null() {
        let ok = unsafe { PostMessageW(existing, WM_APP_TRAY_MENU, x as WPARAM, y as LPARAM) != 0 };
        if ok {
            return TrayMenuLaunch::WarmWoken;
        }
    }
    let xs = x.to_string();
    let ys = y.to_string();
    if spawn_ui_command(instance_key, &["--tray-menu", &xs, &ys]).is_ok() {
        TrayMenuLaunch::ColdSpawned
    } else {
        TrayMenuLaunch::Failed
    }
}

/// Global Direct Paste as Plain Text (`Ctrl+Shift+V`): strips HTML/RTF formatting by
/// republishing only `CF_UNICODETEXT` (excluded from re-capture) and dispatching `Ctrl+V`.
fn run_direct_plain_paste() {
    let Some(plain) = read_clipboard_text_simple() else {
        return;
    };
    if plain.is_empty() {
        return;
    }
    publish_excluded_unicode_text(&plain);
    let key = |vk: u16, flags: u32| INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: vk,
                wScan: 0,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: 0,
            },
        },
    };
    // Release Shift from `Ctrl+Shift+V` before sending virtual `Ctrl+V`.
    let chord = [
        key(
            windows_sys::Win32::UI::Input::KeyboardAndMouse::VK_SHIFT,
            KEYEVENTF_KEYUP,
        ),
        key(VK_CONTROL, 0),
        key(b'V' as u16, 0),
        key(b'V' as u16, KEYEVENTF_KEYUP),
        key(VK_CONTROL, KEYEVENTF_KEYUP),
    ];
    unsafe {
        SendInput(
            chord.len() as u32,
            chord.as_ptr(),
            std::mem::size_of::<INPUT>() as i32,
        );
    }
}

fn read_clipboard_text_simple() -> Option<String> {
    let _clip =
        crate::win_clipboard::open_bounded(OPEN_CLIPBOARD_RETRIES, OPEN_CLIPBOARD_BACKOFF_MS)?;
    unsafe {
        let handle = GetClipboardData(CF_UNICODETEXT);
        if handle.is_null() {
            return None;
        }
        let ptr = GlobalLock(handle) as *const u16;
        if ptr.is_null() {
            return None;
        }
        let mut len = 0usize;
        while len < 524_288 && *ptr.add(len) != 0 {
            len += 1;
        }
        let slice = std::slice::from_raw_parts(ptr, len);
        let text = String::from_utf16_lossy(slice);
        GlobalUnlock(handle);
        Some(text)
    }
}

fn publish_excluded_unicode_text(text: &str) {
    let _ = crate::win_clipboard::write_excluded_unicode(text);
}

fn create_message_window() -> Result<HWND, u32> {
    let hinstance = unsafe { GetModuleHandleW(null_mut()) };
    let class = WNDCLASSW {
        hInstance: hinstance,
        lpszClassName: LISTENER_CLASS_NAME,
        lpfnWndProc: Some(listener_wnd_proc),
        ..Default::default()
    };
    unsafe { RegisterClassW(&class) };
    let hwnd = unsafe {
        CreateWindowExW(
            0,
            LISTENER_CLASS_NAME,
            w!("ClipvazCapture"),
            0,
            0,
            0,
            0,
            0,
            HWND_MESSAGE,
            null_mut(),
            hinstance,
            null_mut(),
        )
    };
    if hwnd.is_null() {
        return Err(unsafe { windows_sys::Win32::Foundation::GetLastError() });
    }
    Ok(hwnd)
}

const DELAYED_RENDER_DEBOUNCE_MS: u64 = 55;
const STORM_MAX_EVENTS_PER_SEC: usize = 6;

/// Bounded sliding-window rate limiter protecting against RDP / Parsec / WSL clipboard storms.
struct StormRateLimiter {
    recent: std::collections::VecDeque<std::time::Instant>,
}

impl StormRateLimiter {
    fn new() -> Self {
        Self {
            recent: std::collections::VecDeque::with_capacity(STORM_MAX_EVENTS_PER_SEC + 1),
        }
    }

    fn allow(&mut self, now: std::time::Instant) -> bool {
        let window = Duration::from_secs(1);
        while let Some(&front) = self.recent.front() {
            if now.saturating_duration_since(front) >= window {
                self.recent.pop_front();
            } else {
                break;
            }
        }
        if self.recent.len() >= STORM_MAX_EVENTS_PER_SEC {
            return false;
        }
        self.recent.push_back(now);
        true
    }
}

fn worker_loop(receiver: Receiver<u32>, state: Arc<DaemonState>, counters: Arc<CaptureCounters>) {
    let fmt_exclude =
        unsafe { RegisterClipboardFormatW(w!("ExcludeClipboardContentFromMonitorProcessing")) };
    let fmt_history = unsafe { RegisterClipboardFormatW(w!("CanIncludeInClipboardHistory")) };
    let fmt_self_copy = unsafe { RegisterClipboardFormatW(w!("ClipvazSelfCopy")) };
    let fmt_html = unsafe { RegisterClipboardFormatW(w!("HTML Format")) };
    let fmt_rtf = unsafe { RegisterClipboardFormatW(w!("Rich Text Format")) };
    let fmt_svg = unsafe { RegisterClipboardFormatW(w!("image/svg+xml")) };
    let fmt_png = unsafe { RegisterClipboardFormatW(w!("PNG")) };
    let fmt_gif = unsafe { RegisterClipboardFormatW(w!("GIF")) };
    let extra_fmts = ExtraFormats {
        html: fmt_html,
        rtf: fmt_rtf,
        svg: fmt_svg,
        png: fmt_png,
        gif: fmt_gif,
        self_copy: fmt_self_copy,
    };
    let mut last_seen_seq = 0u32;
    let mut storm_limiter = StormRateLimiter::new();

    while let Ok(mut seq) = receiver.recv() {
        // Delayed-rendering settle (Excel/Word/Photoshop) + storm coalescing to latest seq.
        thread::sleep(Duration::from_millis(DELAYED_RENDER_DEBOUNCE_MS));
        while let Ok(newer) = receiver.try_recv() {
            seq = newer;
        }
        if !state.capture_enabled.load(Ordering::Relaxed) {
            CaptureCounters::inc(&counters.dropped_disabled);
            continue;
        }
        if !storm_limiter.allow(std::time::Instant::now()) {
            CaptureCounters::inc(&counters.dropped_queue_full);
            continue;
        }
        if seq == last_seen_seq {
            CaptureCounters::inc(&counters.dropped_duplicate_seq);
            continue;
        }
        if state
            .self_copies
            .lock()
            .is_ok_and(|ring| ring.contains(seq))
        {
            CaptureCounters::inc(&counters.dropped_self_copy);
            last_seen_seq = seq;
            continue;
        }
        if state.take_ignore_next_copy() {
            CaptureCounters::inc(&counters.dropped_ignored_once);
            last_seen_seq = seq;
            continue;
        }
        // Fail closed if Windows failed to register either privacy format.
        if fmt_exclude == 0 || fmt_history == 0 {
            CaptureCounters::inc(&counters.dropped_indeterminate);
            continue;
        }
        last_seen_seq = seq;
        let blacklist_owned = state.effective_blacklist();
        let blacklist_refs: Vec<&str> = blacklist_owned.iter().map(String::as_str).collect();
        process_sequence(
            seq,
            fmt_exclude,
            fmt_history,
            extra_fmts,
            &blacklist_refs,
            &state,
            &counters,
        );
    }
}

#[derive(Clone, Copy)]
struct ExtraFormats {
    html: u32,
    rtf: u32,
    svg: u32,
    png: u32,
    gif: u32,
    self_copy: u32,
}

fn process_sequence(
    expected_seq: u32,
    fmt_exclude: u32,
    fmt_history: u32,
    extra: ExtraFormats,
    blacklist_lower: &[&str],
    state: &DaemonState,
    counters: &CaptureCounters,
) {
    let Some(_clip) = open_clipboard_bounded() else {
        CaptureCounters::inc(&counters.dropped_indeterminate);
        return;
    };

    if unsafe { GetClipboardSequenceNumber() } != expected_seq {
        CaptureCounters::inc(&counters.dropped_race_seq_changed);
        return;
    }

    // Race-free self-copy suppression via custom registered marker (`CopyQ` / `Ditto` pattern).
    if extra.self_copy != 0 && unsafe { IsClipboardFormatAvailable(extra.self_copy) } != 0 {
        CaptureCounters::inc(&counters.dropped_self_copy);
        return;
    }

    let (app_exe_lower, raw_owner_title) = resolve_owner_exe_and_title();
    let owner_is_incognito = raw_owner_title
        .as_deref()
        .is_some_and(crate::capture_policy::is_incognito_window_title);
    let fg_is_incognito = if !owner_is_incognito {
        read_foreground_window_title()
            .as_deref()
            .is_some_and(crate::capture_policy::is_incognito_window_title)
    } else {
        false
    };
    if owner_is_incognito || fg_is_incognito {
        CaptureCounters::inc(&counters.dropped_excluded);
        return;
    }
    let clean_source_title = if state.capture_source_title_enabled() {
        raw_owner_title
            .as_deref()
            .and_then(|t| crate::capture_policy::sanitize_source_title(t, app_exe_lower.as_deref()))
    } else {
        None
    };
    let exclude_present = unsafe { IsClipboardFormatAvailable(fmt_exclude) } != 0;
    let can_include = read_optional_dword(fmt_history);
    let seq_still_same = unsafe { GetClipboardSequenceNumber() } == expected_seq;

    let facts = SourceFacts {
        owner_verified_same_seq: seq_still_same,
        exclude_from_monitor_present: exclude_present,
        can_include_in_history: can_include,
        app_exe_lower: app_exe_lower.clone(),
    };

    match evaluate_exclusion(&facts, blacklist_lower) {
        ExclusionDecision::DenyExcluded => {
            CaptureCounters::inc(&counters.dropped_excluded);
            return;
        }
        ExclusionDecision::DenyIndeterminate => {
            CaptureCounters::inc(&counters.dropped_indeterminate);
            return;
        }
        ExclusionDecision::Allow => {}
    }

    // Maccy-inspired custom ignored clipboard format names checked before reading any payload.
    // The logical `"Image"` sentinel skips GIF/PNG/CF_DIB captures directly (never registers a dummy format).
    let effective_ignored_formats = state.effective_ignored_formats();
    let skip_images = crate::capture_policy::should_skip_image_formats(&effective_ignored_formats);
    for fmt_name in &effective_ignored_formats {
        if fmt_name.eq_ignore_ascii_case("image") {
            continue;
        }
        let wide: Vec<u16> = fmt_name.encode_utf16().chain(std::iter::once(0)).collect();
        let fmt_id = unsafe { RegisterClipboardFormatW(wide.as_ptr()) };
        if fmt_id != 0 && unsafe { IsClipboardFormatAvailable(fmt_id) } != 0 {
            CaptureCounters::inc(&counters.dropped_ignored_format);
            return;
        }
    }

    let now_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64;

    // 1. Explorer file/folder copy (`CF_HDROP`, FR-03) takes priority because it is unambiguous.
    match read_bounded_file_list() {
        ReadFilesOutcome::Files(paths) => {
            if unsafe { GetClipboardSequenceNumber() } != expected_seq {
                CaptureCounters::inc(&counters.dropped_race_seq_changed);
                return;
            }
            let body = paths.join("\n");
            let formats = [FormatPart {
                tag: "CF_HDROP",
                bytes: body.as_bytes(),
            }];
            if let Some(outcome) = state.commit_capture(CaptureInput {
                kind: ClipKind::FileList,
                complete: true,
                body: &body,
                formats: &formats,
                source_app: app_exe_lower.as_deref(),
                captured_ms: now_ms,
                is_sensitive: false,
            }) {
                if let Some(ref t) = clean_source_title {
                    state.set_clip_source_title(outcome.clip_id, t);
                }
                if outcome.deduplicated && outcome.use_count >= 1 {
                    CaptureCounters::inc(&counters.deduplicated);
                }
                CaptureCounters::inc(&counters.committed);
            }
            return;
        }
        ReadFilesOutcome::Oversized => {
            CaptureCounters::inc(&counters.dropped_oversized);
            return;
        }
        ReadFilesOutcome::Missing => {}
    }

    // 2. Unicode text (`CF_UNICODETEXT`), with optional companion HTML / RTF / SVG formats.
    let has_dib = unsafe {
        IsClipboardFormatAvailable(CF_DIB) != 0
            || IsClipboardFormatAvailable(CF_DIBV5) != 0
            || (extra.png != 0 && IsClipboardFormatAvailable(extra.png) != 0)
    };
    match read_bounded_unicode_text() {
        ReadTextOutcome::Text(text) if !(has_dib && text.trim().is_empty()) => {
            let ignore_patterns = state.ignore_patterns_snapshot();
            if crate::capture_policy::should_ignore_text_content(&text, &ignore_patterns) {
                CaptureCounters::inc(&counters.dropped_ignored_pattern);
                return;
            }
            if let Some(sens_kind) = detect_sensitive(&text) {
                if unsafe { GetClipboardSequenceNumber() } != expected_seq {
                    CaptureCounters::inc(&counters.dropped_race_seq_changed);
                    return;
                }
                // P4-01: Sensitive text NEVER touches SQLite, FTS5, media, or logs.
                if state
                    .commit_ram_sensitive(text, sens_kind, app_exe_lower, now_ms)
                    .is_some()
                {
                    CaptureCounters::inc(&counters.committed);
                }
                return;
            }
            let html_opt = if extra.html != 0 {
                read_bounded_utf8_format(extra.html, MAX_HTML_BYTES)
            } else {
                None
            };
            let rtf_opt = if extra.rtf != 0 {
                read_bounded_raw_format(extra.rtf, MAX_HTML_BYTES).filter(|b| is_valid_rtf(b))
            } else {
                None
            };
            let svg_opt = if extra.svg != 0 {
                read_bounded_utf8_format(extra.svg, MAX_HTML_BYTES)
                    .filter(|s| is_valid_svg(s))
                    .map(String::into_bytes)
            } else {
                None
            };
            if unsafe { GetClipboardSequenceNumber() } != expected_seq {
                CaptureCounters::inc(&counters.dropped_race_seq_changed);
                return;
            }
            let kind = if detect_tsv_table(&text).is_some() {
                ClipKind::Table
            } else if html_opt.is_some() || rtf_opt.is_some() || svg_opt.is_some() {
                ClipKind::RichText
            } else {
                ClipKind::Text
            };
            let mut formats = Vec::with_capacity(4);
            formats.push(FormatPart {
                tag: "CF_UNICODETEXT",
                bytes: text.as_bytes(),
            });
            if let Some(ref html) = html_opt {
                formats.push(FormatPart {
                    tag: "HTML Format",
                    bytes: html.as_bytes(),
                });
            }
            let mut extra_blobs: Vec<(&str, &[u8])> = Vec::new();
            if let Some(ref rtf) = rtf_opt {
                formats.push(FormatPart {
                    tag: "Rich Text Format",
                    bytes: rtf.as_slice(),
                });
                extra_blobs.push(("Rich Text Format", rtf.as_slice()));
            }
            if let Some(ref svg) = svg_opt {
                formats.push(FormatPart {
                    tag: "image/svg+xml",
                    bytes: svg.as_slice(),
                });
                extra_blobs.push(("image/svg+xml", svg.as_slice()));
            }
            // Excel/Word/Figma companion PNG (<= 2 MiB) enables Paste as Image (PNG) (`#3`).
            const MAX_COMPANION_BLOB_PNG_BYTES: usize = 2 * 1_048_576;
            let companion_png_opt = if extra.png != 0 {
                read_bounded_raw_format(extra.png, MAX_COMPANION_BLOB_PNG_BYTES)
                    .filter(|b| parse_png_header(b).is_ok())
            } else {
                None
            };
            if let Some(ref png) = companion_png_opt {
                formats.push(FormatPart {
                    tag: "image/png",
                    bytes: png.as_slice(),
                });
                extra_blobs.push(("image/png", png.as_slice()));
            }
            if let Some(outcome) = state.commit_capture_with_extras(
                CaptureInput {
                    kind,
                    complete: true,
                    body: &text,
                    formats: &formats,
                    source_app: app_exe_lower.as_deref(),
                    captured_ms: now_ms,
                    is_sensitive: false,
                },
                html_opt.as_deref(),
                &extra_blobs,
            ) {
                if let Some(ref html) = html_opt
                    && let Some(src_url) = extract_cf_html_source_url(html)
                {
                    state.set_clip_source_ref(outcome.clip_id, &src_url);
                }
                if let Some(ref t) = clean_source_title {
                    state.set_clip_source_title(outcome.clip_id, t);
                }
                if outcome.deduplicated && outcome.use_count >= 1 {
                    CaptureCounters::inc(&counters.deduplicated);
                }
                CaptureCounters::inc(&counters.committed);
            }
        }
        ReadTextOutcome::Oversized => {
            CaptureCounters::inc(&counters.dropped_oversized);
        }
        ReadTextOutcome::Missing | ReadTextOutcome::Text(_) => {
            if skip_images {
                CaptureCounters::inc(&counters.dropped_ignored_format);
                return;
            }
            // 2b. Animated GIF clipboard format (`GIF` registered format) preserved intact as `image/gif`.
            let gif_opt = if extra.gif != 0 {
                read_bounded_raw_format(extra.gif, MAX_COMPANION_PNG_BYTES).filter(|b| {
                    b.len() >= 14 && (b.starts_with(b"GIF89a") || b.starts_with(b"GIF87a"))
                })
            } else {
                None
            };
            if let Some(gif_bytes) = gif_opt {
                if unsafe { GetClipboardSequenceNumber() } != expected_seq {
                    CaptureCounters::inc(&counters.dropped_race_seq_changed);
                    return;
                }
                let gw = u32::from(u16::from_le_bytes([gif_bytes[6], gif_bytes[7]])).max(1);
                let gh = u32::from(u16::from_le_bytes([gif_bytes[8], gif_bytes[9]])).max(1);
                let preview = format_image_preview(gw, gh, gif_bytes.len());
                if let Some(outcome) =
                    state.commit_image_capture_with_extras(crate::storage::ImageCommitInput {
                        primary_bytes: &gif_bytes,
                        mime: "image/gif",
                        format_tag: "GIF",
                        png_companion: None,
                        preview: &preview,
                        source_app: app_exe_lower.as_deref(),
                        captured_ms: now_ms,
                        is_sensitive: false,
                    })
                {
                    if outcome.deduplicated && outcome.use_count >= 1 {
                        CaptureCounters::inc(&counters.deduplicated);
                    }
                    CaptureCounters::inc(&counters.committed);
                    return;
                }
            }
            // 3. WebP-lossless / PNG compressed image capture (~25-30% smaller than PNG, ~95% smaller than CF_DIB).
            let png_opt = if extra.png != 0 {
                read_bounded_raw_format(extra.png, MAX_COMPANION_PNG_BYTES)
                    .filter(|b| parse_png_header(b).is_ok())
            } else {
                None
            };
            if let Some(png_bytes) = png_opt {
                if unsafe { GetClipboardSequenceNumber() } != expected_seq {
                    CaptureCounters::inc(&counters.dropped_race_seq_changed);
                    return;
                }
                if let Ok(meta) = parse_png_header(&png_bytes) {
                    let (store_bytes, mime, format_tag) =
                        match crate::image_codec::compress_png_to_webp_if_smaller(&png_bytes) {
                            Some(webp) => (webp, "image/webp", "WEBP"),
                            None => (png_bytes, "image/png", "PNG"),
                        };
                    let preview = format_image_preview(meta.width, meta.height, store_bytes.len());
                    if let Some(outcome) =
                        state.commit_image_capture_with_extras(crate::storage::ImageCommitInput {
                            primary_bytes: &store_bytes,
                            mime,
                            format_tag,
                            png_companion: None,
                            preview: &preview,
                            source_app: app_exe_lower.as_deref(),
                            captured_ms: now_ms,
                            is_sensitive: false,
                        })
                    {
                        if outcome.deduplicated && outcome.use_count >= 1 {
                            CaptureCounters::inc(&counters.deduplicated);
                        }
                        CaptureCounters::inc(&counters.committed);
                    }
                    return;
                }
            }
            // 4. Fallback to bounded CF_DIB -> CF_DIBV5, auto-compressed to lossless WebP (~95% smaller).
            match read_bounded_dib() {
                ReadDibOutcome::Dib(bytes) => {
                    if unsafe { GetClipboardSequenceNumber() } != expected_seq {
                        CaptureCounters::inc(&counters.dropped_race_seq_changed);
                        return;
                    }
                    let Ok(meta) = parse_dib_header(&bytes) else {
                        CaptureCounters::inc(&counters.dropped_oversized);
                        return;
                    };
                    let (store_bytes, mime, format_tag) =
                        match crate::image_codec::compress_dib_to_webp_lossless(&bytes) {
                            Some((webp, _, _)) => (webp, "image/webp", "WEBP"),
                            None => (bytes, "image/x-dib", "CF_DIB"),
                        };
                    let preview = format_image_preview(meta.width, meta.height, store_bytes.len());
                    if let Some(outcome) =
                        state.commit_image_capture_with_extras(crate::storage::ImageCommitInput {
                            primary_bytes: &store_bytes,
                            mime,
                            format_tag,
                            png_companion: None,
                            preview: &preview,
                            source_app: app_exe_lower.as_deref(),
                            captured_ms: now_ms,
                            is_sensitive: false,
                        })
                    {
                        if outcome.deduplicated && outcome.use_count >= 1 {
                            CaptureCounters::inc(&counters.deduplicated);
                        }
                        CaptureCounters::inc(&counters.committed);
                    }
                }
                ReadDibOutcome::Oversized => {
                    CaptureCounters::inc(&counters.dropped_oversized);
                }
                ReadDibOutcome::Missing => {
                    if extra.svg != 0
                        && let Some(svg_text) = read_bounded_utf8_format(extra.svg, MAX_HTML_BYTES)
                            .filter(|s| is_valid_svg(s))
                    {
                        // 5. Standalone SVG vector (`image/svg+xml` from Figma/Inkscape).
                        if unsafe { GetClipboardSequenceNumber() } != expected_seq {
                            CaptureCounters::inc(&counters.dropped_race_seq_changed);
                            return;
                        }
                        let formats = [FormatPart {
                            tag: "image/svg+xml",
                            bytes: svg_text.as_bytes(),
                        }];
                        let blobs = [("image/svg+xml", svg_text.as_bytes())];
                        if let Some(outcome) = state.commit_capture_with_extras(
                            CaptureInput {
                                kind: ClipKind::RichText,
                                complete: true,
                                body: &svg_text,
                                formats: &formats,
                                source_app: app_exe_lower.as_deref(),
                                captured_ms: now_ms,
                                is_sensitive: false,
                            },
                            None,
                            &blobs,
                        ) {
                            if outcome.deduplicated && outcome.use_count >= 1 {
                                CaptureCounters::inc(&counters.deduplicated);
                            }
                            CaptureCounters::inc(&counters.committed);
                        }
                    }
                }
            }
        }
    }
}

fn open_clipboard_bounded() -> Option<crate::win_clipboard::ClipboardLock> {
    crate::win_clipboard::open_bounded(OPEN_CLIPBOARD_RETRIES, OPEN_CLIPBOARD_BACKOFF_MS)
}

/// RAII read-only lock for a clipboard `HGLOBAL`: guarantees `GlobalUnlock` on every exit path.
struct GlobalReadLock {
    handle: windows_sys::Win32::Foundation::HGLOBAL,
    ptr: *const u8,
    len: usize,
}

impl GlobalReadLock {
    fn lock(handle: windows_sys::Win32::Foundation::HGLOBAL, len: usize) -> Option<Self> {
        let ptr = unsafe { GlobalLock(handle) };
        if ptr.is_null() {
            None
        } else {
            Some(Self {
                handle,
                ptr: ptr.cast::<u8>(),
                len,
            })
        }
    }

    fn as_bytes(&self) -> &[u8] {
        unsafe { std::slice::from_raw_parts(self.ptr, self.len) }
    }
}

impl Drop for GlobalReadLock {
    fn drop(&mut self) {
        unsafe { GlobalUnlock(self.handle) };
    }
}

fn read_optional_dword(format: u32) -> Option<Result<u32, ()>> {
    if unsafe { IsClipboardFormatAvailable(format) } == 0 {
        return None;
    }
    let handle = unsafe { GetClipboardData(format) };
    if handle.is_null() {
        return Some(Err(()));
    }
    let size = unsafe { GlobalSize(handle) };
    if size < 4 {
        return Some(Err(()));
    }
    let Some(lock) = GlobalReadLock::lock(handle, 4) else {
        return Some(Err(()));
    };
    let bytes = lock.as_bytes();
    let val = u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
    Some(Ok(val))
}

enum ReadTextOutcome {
    Missing,
    Oversized,
    Text(String),
}

fn read_bounded_unicode_text() -> ReadTextOutcome {
    if unsafe { IsClipboardFormatAvailable(CF_UNICODETEXT) } == 0 {
        return ReadTextOutcome::Missing;
    }
    let handle = unsafe { GetClipboardData(CF_UNICODETEXT) };
    if handle.is_null() {
        return ReadTextOutcome::Missing;
    }
    // Check GlobalSize before copying onto the Rust heap (NEG-03 / NEG-35).
    let byte_len = unsafe { GlobalSize(handle) };
    if byte_len == 0 {
        return ReadTextOutcome::Missing;
    }
    if byte_len > MAX_TEXT_BYTES {
        return ReadTextOutcome::Oversized;
    }
    let Some(lock) = GlobalReadLock::lock(handle, byte_len) else {
        return ReadTextOutcome::Missing;
    };
    let u16_len = byte_len / 2;
    let slice = unsafe { std::slice::from_raw_parts(lock.ptr.cast::<u16>(), u16_len) };
    let end = slice.iter().position(|&c| c == 0).unwrap_or(slice.len());
    let text = String::from_utf16_lossy(&slice[..end]);
    if text.is_empty() {
        ReadTextOutcome::Missing
    } else {
        ReadTextOutcome::Text(text)
    }
}

fn read_bounded_raw_format(format: u32, max_bytes: usize) -> Option<Vec<u8>> {
    if unsafe { IsClipboardFormatAvailable(format) } == 0 {
        return None;
    }
    let handle = unsafe { GetClipboardData(format) };
    if handle.is_null() {
        return None;
    }
    let byte_len = unsafe { GlobalSize(handle) };
    if byte_len == 0 || byte_len > max_bytes {
        return None;
    }
    let lock = GlobalReadLock::lock(handle, byte_len)?;
    Some(lock.as_bytes().to_vec())
}

fn read_bounded_utf8_format(format: u32, max_bytes: usize) -> Option<String> {
    let raw = read_bounded_raw_format(format, max_bytes)?;
    let end = raw.iter().position(|&b| b == 0).unwrap_or(raw.len());
    let text = String::from_utf8_lossy(&raw[..end]).into_owned();
    if text.trim().is_empty() {
        None
    } else {
        Some(text)
    }
}

enum ReadFilesOutcome {
    Missing,
    Oversized,
    Files(Vec<String>),
}

fn read_bounded_file_list() -> ReadFilesOutcome {
    if unsafe { IsClipboardFormatAvailable(CF_HDROP) } == 0 {
        return ReadFilesOutcome::Missing;
    }
    let handle = unsafe { GetClipboardData(CF_HDROP) };
    if handle.is_null() {
        return ReadFilesOutcome::Missing;
    }
    let byte_len = unsafe { GlobalSize(handle) };
    let max_raw = MAX_FILE_LIST_BYTES * 2 + DROPFILES_HEADER_BYTES;
    if byte_len < DROPFILES_HEADER_BYTES {
        return ReadFilesOutcome::Missing;
    }
    if byte_len > max_raw {
        return ReadFilesOutcome::Oversized;
    }
    let Some(lock) = GlobalReadLock::lock(handle, byte_len) else {
        return ReadFilesOutcome::Missing;
    };
    match parse_dropfiles(lock.as_bytes()) {
        Ok(paths) => ReadFilesOutcome::Files(paths),
        Err(clipvaz_core::file_list::DropFilesError::LimitExceeded) => ReadFilesOutcome::Oversized,
        Err(_) => ReadFilesOutcome::Missing,
    }
}

enum ReadDibOutcome {
    Missing,
    Oversized,
    Dib(Vec<u8>),
}

fn read_bounded_dib() -> ReadDibOutcome {
    // Prefer standard 40-byte CF_DIB first (always synthesized cleanly by Windows),
    // then fall back to CF_DIBV5 if CF_DIB is unavailable or fails header validation.
    let mut saw_oversized = false;
    for format in [CF_DIB, CF_DIBV5] {
        if unsafe { IsClipboardFormatAvailable(format) } == 0 {
            continue;
        }
        let handle = unsafe { GetClipboardData(format) };
        if handle.is_null() {
            continue;
        }
        let byte_len = unsafe { GlobalSize(handle) };
        if byte_len < 40 {
            continue;
        }
        if byte_len > MAX_DIB_BYTES {
            saw_oversized = true;
            continue;
        }
        let Some(lock) = GlobalReadLock::lock(handle, byte_len) else {
            continue;
        };
        // Validate DIB dimensions & pixel ceiling BEFORE copying onto the Rust heap (AC-03.7, NEG-31).
        let raw = lock.as_bytes();
        if parse_dib_header(raw).is_ok() {
            return ReadDibOutcome::Dib(raw.to_vec());
        }
        saw_oversized = true;
    }
    if saw_oversized {
        ReadDibOutcome::Oversized
    } else {
        ReadDibOutcome::Missing
    }
}

fn read_foreground_window_title() -> Option<String> {
    let hwnd = unsafe { GetForegroundWindow() };
    if hwnd.is_null() {
        return None;
    }
    let mut title_buf = [0u16; 256];
    let title_len = unsafe { GetWindowTextW(hwnd, title_buf.as_mut_ptr(), title_buf.len() as i32) };
    (title_len > 0).then(|| String::from_utf16_lossy(&title_buf[..title_len as usize]))
}

fn resolve_owner_exe_and_title() -> (Option<String>, Option<String>) {
    let hwnd = unsafe { GetClipboardOwner() };
    if hwnd.is_null() {
        return (None, None);
    }
    let mut title_buf = [0u16; 256];
    let title_len = unsafe { GetWindowTextW(hwnd, title_buf.as_mut_ptr(), title_buf.len() as i32) };
    let title = (title_len > 0).then(|| String::from_utf16_lossy(&title_buf[..title_len as usize]));
    let mut pid = 0u32;
    unsafe { GetWindowThreadProcessId(hwnd, &mut pid) };
    if pid == 0 {
        return (None, title);
    }
    let process = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if process.is_null() {
        return (None, title);
    }
    let mut buf = [0u16; 512];
    let mut size = buf.len() as u32;
    let ok = unsafe { QueryFullProcessImageNameW(process, 0, buf.as_mut_ptr(), &mut size) };
    unsafe { CloseHandle(process) };
    if ok == 0 || size == 0 {
        return (None, title);
    }
    let full = OsString::from_wide(&buf[..size as usize]);
    let exe = std::path::Path::new(&full)
        .file_name()
        .map(|n| n.to_string_lossy().to_ascii_lowercase());
    (exe, title)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn self_owned_plain_paste_skips_false_conflict_for_ctrl_shift_v() {
        assert!(is_self_owned_plain_paste(0, 1, false));
        assert!(is_self_owned_plain_paste(0, 2, false));
        assert!(!is_self_owned_plain_paste(0, 1, true));
        assert!(!is_self_owned_plain_paste(0, 0, false));
        assert!(!is_self_owned_plain_paste(2, 1, false));
    }
    use std::time::Instant;

    #[test]
    fn callback_enqueue_stays_strictly_under_5ms_and_bounds_queue() {
        let counters = Arc::new(CaptureCounters::default());
        let enabled = Arc::new(AtomicBool::new(true));
        let (sender, receiver) = sync_channel::<u32>(CAPTURE_QUEUE_CAPACITY);
        CALLBACK_CTX.set(Some(CallbackContext {
            enabled,
            sender,
            counters: Arc::clone(&counters),
        }));

        let mut max_ns = 0u128;
        for _ in 0..1_000 {
            let start = Instant::now();
            unsafe {
                listener_wnd_proc(null_mut(), WM_CLIPBOARDUPDATE, 0, 0);
            }
            max_ns = max_ns.max(start.elapsed().as_nanos());
        }
        CALLBACK_CTX.set(None);

        let enqueued = counters.enqueued.load(Ordering::Relaxed);
        let dropped = counters.dropped_queue_full.load(Ordering::Relaxed);
        let drained = receiver.try_iter().count() as u64;
        // When OS clipboard sequence is non-zero, queue holds at most CAPTURE_QUEUE_CAPACITY.
        assert!(drained <= CAPTURE_QUEUE_CAPACITY as u64);
        assert_eq!(enqueued, drained);
        assert!(max_ns < 5_000_000, "callback exceeded 5ms: {max_ns} ns");
        assert!(enqueued + dropped <= 1_000);

        // StormRateLimiter allows <= 6 events/sec and blocks burst storms until window expires.
        let mut limiter = StormRateLimiter::new();
        let t0 = Instant::now();
        for _ in 0..STORM_MAX_EVENTS_PER_SEC {
            assert!(limiter.allow(t0));
        }
        assert!(!limiter.allow(t0));
        assert!(limiter.allow(t0 + Duration::from_millis(1_050)));
    }

    #[test]
    fn resolve_ui_exe_path_prefers_existing_override_and_falls_back_to_sibling() {
        let daemon = std::env::current_exe().expect("current exe");
        let missing = std::ffi::OsStr::new(r"C:\nonexistent\clipvaz-ui-missing.exe");
        assert_eq!(
            resolve_ui_exe_path(&daemon, Some(missing)),
            daemon.with_file_name("clipvaz-ui.exe")
        );
        assert_eq!(
            resolve_ui_exe_path(&daemon, None),
            daemon.with_file_name("clipvaz-ui.exe")
        );
        // Existing file override wins.
        assert_eq!(
            resolve_ui_exe_path(&daemon, Some(daemon.as_os_str())),
            daemon
        );
    }

    #[test]
    fn default_hotkey_plan_avoids_plain_paste_collision_and_flags_explicit_conflict() {
        // Default preset is Win+V (`code = 4`) — no self-collision with Ctrl+Shift+V plain paste.
        assert_eq!(hotkey_preset_to_code("win_v"), 4);
        assert_eq!(hotkey_preset_to_code("unknown_value"), 4);
        let default_plan = resolve_hotkey_plan(hotkey_preset_to_code("win_v"));
        assert_eq!(default_plan.popup_label, "Win+V");
        assert!(default_plan.register_plain_paste);
        assert!(!default_plan.plain_paste_collides_with_popup);

        // Alt+V preset (`code = 1`) also keeps Ctrl+Shift+V plain paste distinct.
        assert_eq!(hotkey_preset_to_code("alt_v"), 1);
        let alt_plan = resolve_hotkey_plan(hotkey_preset_to_code("alt_v"));
        assert_eq!(alt_plan.popup_label, "Alt+V");
        assert!(alt_plan.register_plain_paste);
        assert!(!alt_plan.plain_paste_collides_with_popup);

        // Explicit Ctrl+Shift+V skips duplicate plain-paste registration and flags collision.
        let conflict_plan = resolve_hotkey_plan(hotkey_preset_to_code("ctrl_shift_v"));
        assert_eq!(conflict_plan.popup_label, "Ctrl+Shift+V");
        assert!(!conflict_plan.register_plain_paste);
        assert!(conflict_plan.plain_paste_collides_with_popup);

        // Window class isolation per instance key.
        assert_eq!(
            clipvaz_protocol::ui_window_class_for_instance("v1"),
            "ClipvazPopupV1"
        );
        assert_eq!(
            clipvaz_protocol::ui_window_class_for_instance("e2e_42"),
            "ClipvazPopupV1_e2e_42"
        );
    }

    #[test]
    fn should_intercept_win_v_only_matches_real_bare_win_v_keydown() {
        assert!(should_intercept_win_v(
            WM_KEYDOWN,
            b'V' as u32,
            0,
            true,
            false,
            false,
            false
        ));
        assert!(should_intercept_win_v(
            WM_SYSKEYDOWN,
            b'V' as u32,
            0,
            true,
            false,
            false,
            false
        ));
        // Ignore injected events, key-up, other keys, and extra modifiers (Win+Shift+V, etc.).
        assert!(!should_intercept_win_v(
            WM_KEYDOWN,
            b'V' as u32,
            LLKHF_INJECTED,
            true,
            false,
            false,
            false
        ));
        assert!(!should_intercept_win_v(
            WM_KEYUP,
            b'V' as u32,
            0,
            true,
            false,
            false,
            false
        ));
        assert!(!should_intercept_win_v(
            WM_KEYDOWN,
            b'C' as u32,
            0,
            true,
            false,
            false,
            false
        ));
        assert!(!should_intercept_win_v(
            WM_KEYDOWN,
            b'V' as u32,
            0,
            true,
            false,
            false,
            true
        ));
        assert!(!should_intercept_win_v(
            WM_KEYDOWN,
            b'V' as u32,
            0,
            true,
            true,
            false,
            false
        ));
        assert!(!should_intercept_win_v(
            WM_KEYDOWN,
            b'V' as u32,
            0,
            false,
            false,
            false,
            false
        ));
    }
}
