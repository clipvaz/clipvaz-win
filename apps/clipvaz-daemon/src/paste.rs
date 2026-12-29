//! Safe clipboard publication and Ctrl+V dispatch with `AC-07.9` revalidation.
//! Never overwrites a newer clipboard sequence, never sends input to a changed target,
//! never auto-retries, and never claims `SendInput` proves target acceptance.

use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use std::ptr::null_mut;
use std::sync::{Mutex, OnceLock, RwLock};
use std::thread;
use std::time::Duration;

use clipvaz_protocol::{InsertionState, PasteStatus, PublicationState};
use windows_sys::Win32::Foundation::{
    CloseHandle, ERROR_ACCESS_DENIED, GetLastError, GlobalFree, HGLOBAL, HWND,
};
use windows_sys::Win32::System::DataExchange::{
    EmptyClipboard, GetClipboardSequenceNumber, RegisterClipboardFormatW, SetClipboardData,
};
use windows_sys::Win32::System::Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock};
use windows_sys::Win32::System::Threading::{
    OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_EXTENDEDKEY,
    KEYEVENTF_KEYUP, MapVirtualKeyW, SendInput, VK_CONTROL, VK_INSERT, VK_LEFT, VK_LWIN, VK_MENU,
    VK_RWIN, VK_SHIFT,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    GetForegroundWindow, GetWindowThreadProcessId, IsWindow,
};
use windows_sys::core::w;

use crate::capture_policy::SelfCopyRing;

const CF_DIB: u32 = 8;
const CF_UNICODETEXT: u32 = 13;
const CF_HDROP: u32 = 15;
const OPEN_RETRIES: usize = 5;
const OPEN_BACKOFF_MS: u64 = 5;
const CHORD_EVENTS: u32 = 4;

/// Classifies `SendInput` return count honestly for a 4-event Ctrl+V chord.
/// Never claims target acceptance.
pub fn classify_dispatch_count(sent: u32) -> InsertionState {
    match sent {
        0 => InsertionState::Zero,
        1..=3 => InsertionState::Partial,
        CHORD_EVENTS => InsertionState::Full,
        _ => InsertionState::Unknown,
    }
}

/// Writes UTF-16 text to the Windows clipboard after verifying `observed_sequence`.
/// Records the resulting sequence in `self_copies` (`NEG-24`) so the daemon does not
/// recapture its own write. Never injects keyboard input.
pub fn copy_text_safe(
    operation_id: u64,
    text: &str,
    observed_sequence: u32,
    self_copies: &Mutex<SelfCopyRing>,
) -> PasteStatus {
    let (publication, _) = publish_text(text, observed_sequence, self_copies);
    PasteStatus {
        operation_id,
        pending: false,
        publication,
        insertion: InsertionState::NotAttempted,
        manual_guidance_eligible: publication == PublicationState::Complete,
    }
}

/// Multi-format rich-text payload published atomically to Windows clipboard.
pub struct RichTextPublish<'a> {
    pub text: &'a str,
    pub html: Option<&'a str>,
    pub rtf: Option<&'a [u8]>,
    pub svg: Option<&'a [u8]>,
}

/// Multi-format image payload (`CF_DIB` and/or `PNG`) published atomically to Windows clipboard.
pub struct ImagePublish<'a> {
    pub bytes: &'a [u8],
    pub mime: &'a str,
    pub png_companion: Option<&'a [u8]>,
}

/// Writes `CF_UNICODETEXT` plus any stored `HTML Format`, `Rich Text Format`, and `image/svg+xml`
/// formats atomically in one clipboard session (`AC-07.1`).
pub fn copy_rich_text_safe(
    operation_id: u64,
    payload: RichTextPublish<'_>,
    observed_sequence: u32,
    self_copies: &Mutex<SelfCopyRing>,
) -> PasteStatus {
    let (publication, _) = publish_rich_text(payload, observed_sequence, self_copies);
    PasteStatus {
        operation_id,
        pending: false,
        publication,
        insertion: InsertionState::NotAttempted,
        manual_guidance_eligible: publication == PublicationState::Complete,
    }
}

/// Publishes multi-format rich text (`CF_UNICODETEXT` + HTML/RTF/SVG) and dispatches Ctrl+V.
pub fn paste_rich_text_safe(
    operation_id: u64,
    payload: RichTextPublish<'_>,
    target_hwnd: u64,
    target_pid: u32,
    observed_sequence: u32,
    self_copies: &Mutex<SelfCopyRing>,
) -> PasteStatus {
    paste_with_publisher(operation_id, target_hwnd, target_pid, || {
        publish_rich_text(payload, observed_sequence, self_copies)
    })
}

/// Publishes a single registered clipboard format payload by name (e.g. `"HTML Format"`,
/// `"Rich Text Format"`, `"image/svg+xml"`, or `"PNG"`) and dispatches Ctrl+V (`#3`).
pub fn paste_named_format_safe(
    operation_id: u64,
    format_name: &str,
    bytes: &[u8],
    target_hwnd: u64,
    target_pid: u32,
    observed_sequence: u32,
    self_copies: &Mutex<SelfCopyRing>,
) -> PasteStatus {
    // Synthesize companion CF_DIB when pasting PNG so apps that ignore registered "PNG" still accept the image (`#7`).
    if format_name.eq_ignore_ascii_case("image/png") {
        if let Some(dib_bytes) = crate::image_codec::decode_png_to_dib_bytes(bytes) {
            return paste_with_publisher(operation_id, target_hwnd, target_pid, || {
                publish_image(
                    ImagePublish {
                        bytes: &dib_bytes,
                        mime: "image/x-dib",
                        png_companion: Some(bytes),
                    },
                    observed_sequence,
                    self_copies,
                )
            });
        }
        return paste_with_publisher(operation_id, target_hwnd, target_pid, || {
            publish_image(
                ImagePublish {
                    bytes,
                    mime: "image/png",
                    png_companion: None,
                },
                observed_sequence,
                self_copies,
            )
        });
    }
    let wide: Vec<u16> = OsStr::new(format_name)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let fmt = unsafe { RegisterClipboardFormatW(wide.as_ptr()) };
    if fmt == 0 {
        return PasteStatus {
            operation_id,
            pending: false,
            publication: PublicationState::Unchanged,
            insertion: InsertionState::NotAttempted,
            manual_guidance_eligible: false,
        };
    }
    paste_with_publisher(operation_id, target_hwnd, target_pid, || {
        publish_raw_format(fmt, bytes, observed_sequence, self_copies)
    })
}

/// Writes `CF_DIB` and/or `PNG` image bytes to the Windows clipboard atomically.
pub fn copy_image_safe(
    operation_id: u64,
    payload: ImagePublish<'_>,
    observed_sequence: u32,
    self_copies: &Mutex<SelfCopyRing>,
) -> PasteStatus {
    let (publication, _) = publish_image(payload, observed_sequence, self_copies);
    PasteStatus {
        operation_id,
        pending: false,
        publication,
        insertion: InsertionState::NotAttempted,
        manual_guidance_eligible: publication == PublicationState::Complete,
    }
}

/// Publishes `CF_DIB` and/or `PNG` image bytes and dispatches Ctrl+V with `AC-07.9` revalidation.
pub fn paste_image_safe(
    operation_id: u64,
    payload: ImagePublish<'_>,
    target_hwnd: u64,
    target_pid: u32,
    observed_sequence: u32,
    self_copies: &Mutex<SelfCopyRing>,
) -> PasteStatus {
    paste_with_publisher(operation_id, target_hwnd, target_pid, || {
        publish_image(payload, observed_sequence, self_copies)
    })
}

/// Writes `CF_HDROP` file paths to the Windows clipboard after verifying `observed_sequence`.
pub fn copy_file_list_safe(
    operation_id: u64,
    paths: &[String],
    observed_sequence: u32,
    self_copies: &Mutex<SelfCopyRing>,
) -> PasteStatus {
    let refs: Vec<&str> = paths.iter().map(String::as_str).collect();
    let Ok(dropfiles) = clipvaz_core::file_list::build_dropfiles_wide(&refs) else {
        return PasteStatus {
            operation_id,
            pending: false,
            publication: PublicationState::Unchanged,
            insertion: InsertionState::NotAttempted,
            manual_guidance_eligible: false,
        };
    };
    let (publication, _) = publish_raw_format(CF_HDROP, &dropfiles, observed_sequence, self_copies);
    PasteStatus {
        operation_id,
        pending: false,
        publication,
        insertion: InsertionState::NotAttempted,
        manual_guidance_eligible: publication == PublicationState::Complete,
    }
}

/// Publishes `CF_HDROP` file paths and dispatches Ctrl+V with `AC-07.9` revalidation.
pub fn paste_file_list_safe(
    operation_id: u64,
    paths: &[String],
    target_hwnd: u64,
    target_pid: u32,
    observed_sequence: u32,
    self_copies: &Mutex<SelfCopyRing>,
) -> PasteStatus {
    let refs: Vec<&str> = paths.iter().map(String::as_str).collect();
    let Ok(dropfiles) = clipvaz_core::file_list::build_dropfiles_wide(&refs) else {
        return PasteStatus {
            operation_id,
            pending: false,
            publication: PublicationState::Unchanged,
            insertion: InsertionState::NotAttempted,
            manual_guidance_eligible: false,
        };
    };
    paste_with_publisher(operation_id, target_hwnd, target_pid, || {
        publish_raw_format(CF_HDROP, &dropfiles, observed_sequence, self_copies)
    })
}

/// Maximum `VK_LEFT` steps dispatched for Espanso-style `{cursor}` / `$|$` template hints.
const MAX_CURSOR_LEFT_STEPS: u32 = 256;

/// Publishes text and dispatches Ctrl+V only when both target window/PID and
/// clipboard sequence revalidate at each boundary (`AC-07.9`).
pub fn paste_text_safe(
    operation_id: u64,
    text: &str,
    target_hwnd: u64,
    target_pid: u32,
    observed_sequence: u32,
    self_copies: &Mutex<SelfCopyRing>,
) -> PasteStatus {
    paste_with_publisher(operation_id, target_hwnd, target_pid, || {
        publish_text(text, observed_sequence, self_copies)
    })
}

/// Publishes sensitive text with Windows OS privacy flags (`ExcludeClipboardContentFromMonitorProcessing`,
/// `CanIncludeInClipboardHistory = 0`, `CanUploadToCloudClipboard = 0`) so one-time sensitive paste
/// never leaks to `Win+V` or Microsoft Cloud Clipboard (`1Password/arboard` + `clipboard-win` practice).
pub fn paste_sensitive_text_safe(
    operation_id: u64,
    text: &str,
    target_hwnd: u64,
    target_pid: u32,
    observed_sequence: u32,
    self_copies: &Mutex<SelfCopyRing>,
) -> PasteStatus {
    paste_with_publisher(operation_id, target_hwnd, target_pid, || {
        publish_sensitive_text(text, observed_sequence, self_copies)
    })
}

/// Publishes text, dispatches Ctrl+V, and if `cursor_left_steps > 0` moves the caret left by
/// `min(cursor_left_steps, 256)` characters (Espanso `{cursor}` / `$|$` cursor hint).
pub fn paste_text_with_cursor_safe(
    operation_id: u64,
    text: &str,
    cursor_left_steps: u32,
    target_hwnd: u64,
    target_pid: u32,
    observed_sequence: u32,
    self_copies: &Mutex<SelfCopyRing>,
) -> PasteStatus {
    let status = paste_text_safe(
        operation_id,
        text,
        target_hwnd,
        target_pid,
        observed_sequence,
        self_copies,
    );
    if status.insertion == InsertionState::Full && cursor_left_steps > 0 {
        thread::sleep(Duration::from_millis(15));
        if target_is_foreground(target_hwnd as HWND, target_pid) {
            send_left_arrow_steps(cursor_left_steps.min(MAX_CURSOR_LEFT_STEPS));
        }
    }
    status
}

fn paste_with_publisher(
    operation_id: u64,
    target_hwnd: u64,
    target_pid: u32,
    publish: impl FnOnce() -> (PublicationState, Option<u32>),
) -> PasteStatus {
    let hwnd = target_hwnd as HWND;
    if !target_still_valid(hwnd, target_pid) {
        return PasteStatus {
            operation_id,
            pending: false,
            publication: PublicationState::Unchanged,
            insertion: InsertionState::NotAttempted,
            manual_guidance_eligible: false,
        };
    }

    let (publication, written_seq) = publish();
    let Some(expected_seq) = written_seq else {
        return PasteStatus {
            operation_id,
            pending: false,
            publication,
            insertion: InsertionState::NotAttempted,
            manual_guidance_eligible: publication == PublicationState::Complete,
        };
    };

    // Wait briefly (up to 150 ms) for Windows' async SetForegroundWindow transition from
    // clipvaz-ui back to target_hwnd to settle, while revalidating sequence & target identity.
    let mut foreground_ready = target_is_foreground(hwnd, target_pid);
    for _ in 0..15 {
        if foreground_ready {
            break;
        }
        if !target_still_valid(hwnd, target_pid)
            || unsafe { GetClipboardSequenceNumber() } != expected_seq
        {
            break;
        }
        thread::sleep(Duration::from_millis(10));
        foreground_ready = target_is_foreground(hwnd, target_pid);
    }

    // Revalidate foreground target AND our written clipboard sequence right before dispatch.
    if !foreground_ready || unsafe { GetClipboardSequenceNumber() } != expected_seq {
        return PasteStatus {
            operation_id,
            pending: false,
            publication,
            insertion: InsertionState::NotAttempted,
            manual_guidance_eligible: unsafe { GetClipboardSequenceNumber() } == expected_seq,
        };
    }

    // Brief settle so the restored foreground app's focused input control accepts Ctrl+V.
    thread::sleep(Duration::from_millis(15));
    if !target_is_foreground(hwnd, target_pid)
        || unsafe { GetClipboardSequenceNumber() } != expected_seq
    {
        return PasteStatus {
            operation_id,
            pending: false,
            publication,
            insertion: InsertionState::NotAttempted,
            manual_guidance_eligible: unsafe { GetClipboardSequenceNumber() } == expected_seq,
        };
    }

    // Windows UIPI guard: if target window runs Elevated (Admin) while daemon is non-elevated,
    // `SendInput` is silently blocked by Windows — skip chord and surface manual Ctrl+V guidance.
    if is_target_uipi_blocked(target_pid) {
        let still_ours = unsafe { GetClipboardSequenceNumber() } == expected_seq;
        return PasteStatus {
            operation_id,
            pending: false,
            publication,
            insertion: InsertionState::NotAttempted,
            manual_guidance_eligible: still_ours,
        };
    }

    let use_shift_insert = target_uses_shift_insert(target_pid);
    release_held_modifiers(use_shift_insert);
    let sent = send_paste_chord(use_shift_insert);
    let insertion = classify_dispatch_count(sent);
    let still_ours = unsafe { GetClipboardSequenceNumber() } == expected_seq;
    PasteStatus {
        operation_id,
        pending: false,
        publication,
        insertion,
        manual_guidance_eligible: still_ours,
    }
}

fn target_still_valid(hwnd: HWND, expected_pid: u32) -> bool {
    if hwnd.is_null() || expected_pid == 0 {
        return false;
    }
    if unsafe { IsWindow(hwnd) } == 0 {
        return false;
    }
    let mut pid = 0u32;
    unsafe { GetWindowThreadProcessId(hwnd, &mut pid) };
    pid == expected_pid
}

fn target_is_foreground(hwnd: HWND, expected_pid: u32) -> bool {
    target_still_valid(hwnd, expected_pid) && unsafe { GetForegroundWindow() } == hwnd
}

fn publish_text(
    text: &str,
    observed_sequence: u32,
    self_copies: &Mutex<SelfCopyRing>,
) -> (PublicationState, Option<u32>) {
    let utf16: Vec<u16> = OsStr::new(text)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let byte_slice = unsafe {
        std::slice::from_raw_parts(
            utf16.as_ptr().cast::<u8>(),
            utf16.len() * std::mem::size_of::<u16>(),
        )
    };
    publish_raw_format(CF_UNICODETEXT, byte_slice, observed_sequence, self_copies)
}

fn publish_sensitive_text(
    text: &str,
    observed_sequence: u32,
    self_copies: &Mutex<SelfCopyRing>,
) -> (PublicationState, Option<u32>) {
    let Some(_lock) = open_clipboard_bounded() else {
        return (PublicationState::Unchanged, None);
    };
    if observed_sequence != 0 && unsafe { GetClipboardSequenceNumber() } != observed_sequence {
        return (PublicationState::Unchanged, None);
    }
    if unsafe { EmptyClipboard() } == 0 {
        return (PublicationState::Unchanged, None);
    }

    let utf16: Vec<u16> = OsStr::new(text)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let byte_slice = unsafe {
        std::slice::from_raw_parts(
            utf16.as_ptr().cast::<u8>(),
            utf16.len() * std::mem::size_of::<u16>(),
        )
    };
    if !set_hglobal_format(CF_UNICODETEXT, byte_slice) {
        return (PublicationState::Incomplete, None);
    }

    // Attach ClipvazSelfCopy marker + Windows OS privacy flags so neither Clipvaz's own
    // capture thread nor Win+V / Cloud Clipboard ever stores this secret.
    attach_self_copy_marker();
    let zero_dword = 0u32.to_le_bytes();
    for fmt_w in [
        w!("ExcludeClipboardContentFromMonitorProcessing"),
        w!("CanIncludeInClipboardHistory"),
        w!("CanUploadToCloudClipboard"),
    ] {
        let fmt_id = unsafe { RegisterClipboardFormatW(fmt_w) };
        if fmt_id != 0 {
            let _ = set_hglobal_format(fmt_id, &zero_dword);
        }
    }

    let new_seq = unsafe { GetClipboardSequenceNumber() };
    if let Ok(mut ring) = self_copies.lock() {
        ring.record(new_seq);
    }
    (PublicationState::Complete, Some(new_seq))
}

fn build_left_arrow_inputs(steps: u32) -> Vec<INPUT> {
    let clamped = steps.min(MAX_CURSOR_LEFT_STEPS) as usize;
    let scan_left = unsafe { MapVirtualKeyW(u32::from(VK_LEFT), 0) } as u16;
    let mut inputs = Vec::with_capacity(clamped * 2);
    for _ in 0..clamped {
        inputs.push(INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: VK_LEFT,
                    wScan: scan_left,
                    dwFlags: KEYEVENTF_EXTENDEDKEY,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        });
        inputs.push(INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: VK_LEFT,
                    wScan: scan_left,
                    dwFlags: KEYEVENTF_EXTENDEDKEY | KEYEVENTF_KEYUP,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        });
    }
    inputs
}

fn send_left_arrow_steps(steps: u32) {
    let inputs = build_left_arrow_inputs(steps);
    if inputs.is_empty() {
        return;
    }
    unsafe {
        SendInput(
            inputs.len() as u32,
            inputs.as_ptr(),
            std::mem::size_of::<INPUT>() as i32,
        );
    }
}

fn publish_rich_text(
    payload: RichTextPublish<'_>,
    observed_sequence: u32,
    self_copies: &Mutex<SelfCopyRing>,
) -> (PublicationState, Option<u32>) {
    let Some(_lock) = open_clipboard_bounded() else {
        return (PublicationState::Unchanged, None);
    };
    if observed_sequence != 0 && unsafe { GetClipboardSequenceNumber() } != observed_sequence {
        return (PublicationState::Unchanged, None);
    }
    if unsafe { EmptyClipboard() } == 0 {
        return (PublicationState::Unchanged, None);
    }

    let utf16: Vec<u16> = OsStr::new(payload.text)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let text_bytes = unsafe {
        std::slice::from_raw_parts(
            utf16.as_ptr().cast::<u8>(),
            utf16.len() * std::mem::size_of::<u16>(),
        )
    };
    if !set_hglobal_format(CF_UNICODETEXT, text_bytes) {
        return (PublicationState::Incomplete, None);
    }

    if let Some(html_str) = payload.html {
        let fmt_html = unsafe { RegisterClipboardFormatW(w!("HTML Format")) };
        if fmt_html != 0 {
            let mut html_buf = if html_str.starts_with("Version:") {
                html_str.as_bytes().to_vec()
            } else {
                clipvaz_core::rich_table::build_cf_html(html_str).into_bytes()
            };
            html_buf.push(0);
            let _ = set_hglobal_format(fmt_html, &html_buf);
        }
    }

    if let Some(rtf_bytes) = payload.rtf {
        let fmt_rtf = unsafe { RegisterClipboardFormatW(w!("Rich Text Format")) };
        if fmt_rtf != 0 {
            let mut buf = rtf_bytes.to_vec();
            if buf.last() != Some(&0) {
                buf.push(0);
            }
            let _ = set_hglobal_format(fmt_rtf, &buf);
        }
    }

    if let Some(svg_bytes) = payload.svg {
        let fmt_svg = unsafe { RegisterClipboardFormatW(w!("image/svg+xml")) };
        if fmt_svg != 0 {
            let _ = set_hglobal_format(fmt_svg, svg_bytes);
        }
    }
    attach_self_copy_marker();

    drop(_lock);
    let new_seq = unsafe { GetClipboardSequenceNumber() };
    if let Ok(mut ring) = self_copies.lock() {
        ring.record(new_seq);
    }
    if new_seq == 0 {
        (PublicationState::Unverified, None)
    } else {
        (PublicationState::Complete, Some(new_seq))
    }
}

fn publish_image(
    payload: ImagePublish<'_>,
    observed_sequence: u32,
    self_copies: &Mutex<SelfCopyRing>,
) -> (PublicationState, Option<u32>) {
    if payload.bytes.is_empty() {
        return (PublicationState::Unchanged, None);
    }
    let Some(_lock) = open_clipboard_bounded() else {
        return (PublicationState::Unchanged, None);
    };
    if observed_sequence != 0 && unsafe { GetClipboardSequenceNumber() } != observed_sequence {
        return (PublicationState::Unchanged, None);
    }
    if unsafe { EmptyClipboard() } == 0 {
        return (PublicationState::Unchanged, None);
    }

    if payload.mime == "image/webp" {
        let Some((png_bytes, dib_bytes)) =
            crate::image_codec::decode_webp_to_png_and_dib(payload.bytes)
        else {
            return (PublicationState::Incomplete, None);
        };
        let fmt_png = unsafe { RegisterClipboardFormatW(w!("PNG")) };
        let png_ok = fmt_png != 0 && set_hglobal_format(fmt_png, &png_bytes);
        let dib_ok = set_hglobal_format(CF_DIB, &dib_bytes);
        if !png_ok && !dib_ok {
            return (PublicationState::Incomplete, None);
        }
    } else if payload.mime == "image/png" {
        let fmt_png = unsafe { RegisterClipboardFormatW(w!("PNG")) };
        let png_ok = fmt_png != 0 && set_hglobal_format(fmt_png, payload.bytes);
        // Also synthesize CF_DIB on-the-fly so legacy apps (Paint/WordPad) accept PNG-first clips.
        let dib_ok = crate::image_codec::decode_png_to_dib_bytes(payload.bytes)
            .is_some_and(|dib| set_hglobal_format(CF_DIB, &dib));
        if !png_ok && !dib_ok {
            return (PublicationState::Incomplete, None);
        }
    } else {
        if !set_hglobal_format(CF_DIB, payload.bytes) {
            return (PublicationState::Incomplete, None);
        }
        if let Some(png) = payload.png_companion {
            let fmt_png = unsafe { RegisterClipboardFormatW(w!("PNG")) };
            if fmt_png != 0 {
                let _ = set_hglobal_format(fmt_png, png);
            }
        }
    }
    attach_self_copy_marker();

    drop(_lock);
    let new_seq = unsafe { GetClipboardSequenceNumber() };
    if let Ok(mut ring) = self_copies.lock() {
        ring.record(new_seq);
    }
    if new_seq == 0 {
        (PublicationState::Unverified, None)
    } else {
        (PublicationState::Complete, Some(new_seq))
    }
}

/// RAII owner for a `GMEM_MOVEABLE` allocation: frees automatically on drop unless
/// ownership is transferred to Windows via `into_raw()` after a successful `SetClipboardData`.
struct HGlobalGuard(HGLOBAL);

impl HGlobalGuard {
    fn alloc_with_bytes(bytes: &[u8]) -> Option<Self> {
        let hmem = unsafe { GlobalAlloc(GMEM_MOVEABLE, bytes.len()) };
        if hmem.is_null() {
            return None;
        }
        let guard = Self(hmem);
        {
            let lock = GlobalLockGuard::lock(guard.0)?;
            unsafe {
                std::ptr::copy_nonoverlapping(bytes.as_ptr(), lock.ptr, bytes.len());
            }
        }
        Some(guard)
    }

    fn into_raw(self) -> HGLOBAL {
        let raw = self.0;
        std::mem::forget(self);
        raw
    }
}

impl Drop for HGlobalGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { GlobalFree(self.0) };
        }
    }
}

/// RAII lock for an `HGLOBAL` handle: always calls `GlobalUnlock` on drop.
struct GlobalLockGuard {
    handle: HGLOBAL,
    ptr: *mut u8,
}

impl GlobalLockGuard {
    fn lock(handle: HGLOBAL) -> Option<Self> {
        let ptr = unsafe { GlobalLock(handle) };
        if ptr.is_null() {
            None
        } else {
            Some(Self {
                handle,
                ptr: ptr.cast::<u8>(),
            })
        }
    }
}

impl Drop for GlobalLockGuard {
    fn drop(&mut self) {
        unsafe { GlobalUnlock(self.handle) };
    }
}

fn set_hglobal_format(format: u32, bytes: &[u8]) -> bool {
    let Some(guard) = HGlobalGuard::alloc_with_bytes(bytes) else {
        return false;
    };
    let hmem = guard.0;
    if unsafe { SetClipboardData(format, hmem) }.is_null() {
        // `guard` drops and calls `GlobalFree(hmem)` automatically.
        return false;
    }
    // Ownership transferred to Windows.
    let _ = guard.into_raw();
    true
}

/// Attaches a 1-byte registered `"ClipvazSelfCopy"` format while the clipboard is open so
/// `capture.rs` suppresses our own internal writes without racing `SelfCopyRing`.
fn attach_self_copy_marker() {
    let fmt = unsafe { RegisterClipboardFormatW(w!("ClipvazSelfCopy")) };
    if fmt != 0 {
        let _ = set_hglobal_format(fmt, &[1u8]);
    }
}

fn publish_raw_format(
    format: u32,
    bytes: &[u8],
    observed_sequence: u32,
    self_copies: &Mutex<SelfCopyRing>,
) -> (PublicationState, Option<u32>) {
    if bytes.is_empty() {
        return (PublicationState::Unchanged, None);
    }
    let Some(_lock) = open_clipboard_bounded() else {
        return (PublicationState::Unchanged, None);
    };
    // AC-07.9: never overwrite a newer clipboard sequence.
    if observed_sequence != 0 && unsafe { GetClipboardSequenceNumber() } != observed_sequence {
        return (PublicationState::Unchanged, None);
    }
    if unsafe { EmptyClipboard() } == 0 {
        return (PublicationState::Unchanged, None);
    }

    if !set_hglobal_format(format, bytes) {
        return (PublicationState::Incomplete, None);
    }
    attach_self_copy_marker();

    // CloseClipboard MUST run before reading GetClipboardSequenceNumber(), because Windows
    // synthesizes CF_TEXT/CF_OEMTEXT/CF_LOCALE on CloseClipboard and increments the sequence!
    drop(_lock);

    let new_seq = unsafe { GetClipboardSequenceNumber() };
    if let Ok(mut ring) = self_copies.lock() {
        ring.record(new_seq);
    }
    if new_seq == 0 {
        (PublicationState::Unverified, None)
    } else {
        (PublicationState::Complete, Some(new_seq))
    }
}

fn open_clipboard_bounded() -> Option<crate::win_clipboard::ClipboardLock> {
    crate::win_clipboard::open_bounded(OPEN_RETRIES, OPEN_BACKOFF_MS)
}

static SHIFT_INSERT_APPS: OnceLock<RwLock<Vec<String>>> = OnceLock::new();

fn shift_insert_store() -> &'static RwLock<Vec<String>> {
    SHIFT_INSERT_APPS.get_or_init(|| RwLock::new(Vec::new()))
}

/// Replaces the in-memory per-app `Shift+Insert` paste-key list (`AC-25.2`).
pub fn set_shift_insert_apps(apps: Vec<String>) {
    if let Ok(mut guard) = shift_insert_store().write() {
        *guard = apps;
    }
}

/// Returns a snapshot of configured `Shift+Insert` app executable basenames.
pub fn get_shift_insert_apps() -> Vec<String> {
    shift_insert_store()
        .read()
        .map(|g| g.clone())
        .unwrap_or_default()
}

fn query_process_exe_lower(pid: u32) -> Option<String> {
    if pid == 0 {
        return None;
    }
    let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if handle.is_null() {
        return None;
    }
    let mut buf = [0u16; 512];
    let mut len = buf.len() as u32;
    let ok = unsafe { QueryFullProcessImageNameW(handle, 0, buf.as_mut_ptr(), &mut len) };
    unsafe { CloseHandle(handle) };
    if ok == 0 || len == 0 {
        return None;
    }
    let full = String::from_utf16_lossy(&buf[..len as usize]);
    full.rsplit(['\\', '/'])
        .next()
        .map(|s| s.to_ascii_lowercase())
}

fn is_uipi_blocked(self_elevated: bool, target_elevated: bool) -> bool {
    !self_elevated && target_elevated
}

fn query_token_elevated(process_handle: windows_sys::Win32::Foundation::HANDLE) -> Option<bool> {
    use windows_sys::Win32::Security::{
        GetTokenInformation, TOKEN_ELEVATION, TOKEN_QUERY, TokenElevation,
    };
    use windows_sys::Win32::System::Threading::OpenProcessToken;
    let mut token = null_mut();
    if unsafe { OpenProcessToken(process_handle, TOKEN_QUERY, &mut token) } == 0 || token.is_null()
    {
        return None;
    }
    let mut elev = TOKEN_ELEVATION { TokenIsElevated: 0 };
    let mut ret_len = 0u32;
    let ok = unsafe {
        GetTokenInformation(
            token,
            TokenElevation,
            (&mut elev as *mut TOKEN_ELEVATION).cast(),
            std::mem::size_of::<TOKEN_ELEVATION>() as u32,
            &mut ret_len,
        )
    };
    unsafe { CloseHandle(token) };
    (ok != 0).then_some(elev.TokenIsElevated != 0)
}

fn is_target_uipi_blocked(target_pid: u32) -> bool {
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    if target_pid == 0 {
        return false;
    }
    let self_elevated = query_token_elevated(unsafe { GetCurrentProcess() }).unwrap_or(false);
    if self_elevated {
        return false;
    }
    let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, target_pid) };
    if handle.is_null() {
        return unsafe { GetLastError() } == ERROR_ACCESS_DENIED;
    }
    let target_elevated = query_token_elevated(handle).unwrap_or(false);
    unsafe { CloseHandle(handle) };
    is_uipi_blocked(self_elevated, target_elevated)
}

fn target_uses_shift_insert(target_pid: u32) -> bool {
    let Some(exe) = query_process_exe_lower(target_pid) else {
        return false;
    };
    shift_insert_store()
        .read()
        .is_ok_and(|g| g.iter().any(|a| a == &exe))
}

/// Builds `KEYEVENTF_KEYUP` events for any conflicting modifier keys currently held by the user
/// (e.g. `Alt`, `Shift`, or `Win` lingering from a global hotkey or `Shift+Enter` plain-text paste),
/// followed by a sentinel `VK 0xFF` key-up so Windows never fires Start Menu / menu-bar focus.
fn build_modifier_release_inputs(held_vks: &[u16]) -> Vec<INPUT> {
    if held_vks.is_empty() {
        return Vec::new();
    }
    let needs_sentinel = held_vks
        .iter()
        .any(|&vk| matches!(vk, VK_MENU | VK_LWIN | VK_RWIN));
    let mut out: Vec<INPUT> = held_vks
        .iter()
        .map(|&vk| {
            let ext = if matches!(vk, VK_LWIN | VK_RWIN) {
                KEYEVENTF_EXTENDEDKEY
            } else {
                0
            };
            INPUT {
                r#type: INPUT_KEYBOARD,
                Anonymous: INPUT_0 {
                    ki: KEYBDINPUT {
                        wVk: vk,
                        wScan: unsafe { MapVirtualKeyW(u32::from(vk), 0) as u16 },
                        dwFlags: ext | KEYEVENTF_KEYUP,
                        time: 0,
                        dwExtraInfo: 0,
                    },
                },
            }
        })
        .collect();
    if needs_sentinel {
        out.push(INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: 0xFF,
                    wScan: 0,
                    dwFlags: KEYEVENTF_KEYUP,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        });
    }
    out
}

/// Releases lingering modifier keys (`espanso` / `Ditto` pattern) right before dispatching Ctrl+V
/// or Shift+Insert so Windows does not misinterpret the chord as Ctrl+Alt+V or Ctrl+Shift+V.
fn release_held_modifiers(use_shift_insert: bool) {
    let candidates = if use_shift_insert {
        [VK_MENU, VK_CONTROL, VK_LWIN, VK_RWIN]
    } else {
        [VK_MENU, VK_SHIFT, VK_LWIN, VK_RWIN]
    };
    let held: Vec<u16> = candidates
        .into_iter()
        .filter(|&vk| unsafe { GetAsyncKeyState(i32::from(vk)) } < 0)
        .collect();
    let inputs = build_modifier_release_inputs(&held);
    if !inputs.is_empty() {
        unsafe {
            SendInput(
                inputs.len() as u32,
                inputs.as_ptr(),
                std::mem::size_of::<INPUT>() as i32,
            );
        }
    }
}

fn build_paste_chord_inputs(use_shift_insert: bool) -> [INPUT; 4] {
    let key = |vk: u16, flags: u32| INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: vk,
                wScan: unsafe { MapVirtualKeyW(u32::from(vk), 0) as u16 },
                dwFlags: flags,
                time: 0,
                dwExtraInfo: 0,
            },
        },
    };
    if use_shift_insert {
        [
            key(VK_SHIFT, 0),
            key(VK_INSERT, KEYEVENTF_EXTENDEDKEY),
            key(VK_INSERT, KEYEVENTF_EXTENDEDKEY | KEYEVENTF_KEYUP),
            key(VK_SHIFT, KEYEVENTF_KEYUP),
        ]
    } else {
        [
            key(VK_CONTROL, 0),
            key(b'V' as u16, 0),
            key(b'V' as u16, KEYEVENTF_KEYUP),
            key(VK_CONTROL, KEYEVENTF_KEYUP),
        ]
    }
}

fn send_paste_chord(use_shift_insert: bool) -> u32 {
    let inputs = build_paste_chord_inputs(use_shift_insert);
    unsafe {
        SendInput(
            inputs.len() as u32,
            inputs.as_ptr(),
            std::mem::size_of::<INPUT>() as i32,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paste_chord_emits_shift_insert_when_configured_and_ctrl_v_by_default() {
        let ctrl_v = build_paste_chord_inputs(false);
        let shift_ins = build_paste_chord_inputs(true);
        unsafe {
            assert_eq!(ctrl_v[0].Anonymous.ki.wVk, VK_CONTROL);
            assert_eq!(ctrl_v[1].Anonymous.ki.wVk, b'V' as u16);
            assert_eq!(shift_ins[0].Anonymous.ki.wVk, VK_SHIFT);
            assert_eq!(shift_ins[1].Anonymous.ki.wVk, VK_INSERT);
            assert_ne!(shift_ins[1].Anonymous.ki.dwFlags & KEYEVENTF_EXTENDEDKEY, 0);
        }
        // UIPI elevation guard blocks SendInput strictly when non-admin -> admin.
        assert!(is_uipi_blocked(false, true));
        assert!(!is_uipi_blocked(false, false));
        assert!(!is_uipi_blocked(true, true));
    }

    #[test]
    fn classify_dispatch_count_maps_all_four_event_outcomes() {
        assert_eq!(classify_dispatch_count(0), InsertionState::Zero);
        assert_eq!(classify_dispatch_count(1), InsertionState::Partial);
        assert_eq!(classify_dispatch_count(3), InsertionState::Partial);
        assert_eq!(classify_dispatch_count(4), InsertionState::Full);
        assert_eq!(classify_dispatch_count(5), InsertionState::Unknown);
    }

    #[test]
    fn paste_rejects_null_target_without_touching_clipboard() {
        let ring = Mutex::new(SelfCopyRing::default());
        let status = paste_text_safe(7, "hello", 0, 0, 0, &ring);
        assert_eq!(status.publication, PublicationState::Unchanged);
        assert_eq!(status.insertion, InsertionState::NotAttempted);
        assert!(!status.manual_guidance_eligible);
    }

    #[test]
    fn left_arrow_inputs_are_paired_and_bounded_to_max_steps() {
        assert_eq!(build_left_arrow_inputs(0).len(), 0);
        assert_eq!(build_left_arrow_inputs(5).len(), 10);
        assert_eq!(
            build_left_arrow_inputs(9_999).len(),
            (MAX_CURSOR_LEFT_STEPS as usize) * 2
        );
    }

    #[test]
    fn modifier_release_inputs_emit_keyup_only_for_held_keys() {
        assert!(build_modifier_release_inputs(&[]).is_empty());
        let rel = build_modifier_release_inputs(&[VK_MENU, VK_SHIFT, VK_LWIN]);
        assert_eq!(rel.len(), 4);
        unsafe {
            assert_eq!(rel[0].Anonymous.ki.wVk, VK_MENU);
            assert_ne!(rel[0].Anonymous.ki.dwFlags & KEYEVENTF_KEYUP, 0);
            assert_eq!(rel[2].Anonymous.ki.wVk, VK_LWIN);
            assert_ne!(
                rel[2].Anonymous.ki.dwFlags & (KEYEVENTF_EXTENDEDKEY | KEYEVENTF_KEYUP),
                0
            );
            // Sentinel VK 0xFF prevents Start Menu / menu-bar activation after Alt/Win release.
            assert_eq!(rel[3].Anonymous.ki.wVk, 0xFF);
            assert_ne!(rel[3].Anonymous.ki.dwFlags & KEYEVENTF_KEYUP, 0);
        }
        // Shift-only release does not need the sentinel key-up.
        let shift_only = build_modifier_release_inputs(&[VK_SHIFT]);
        assert_eq!(shift_only.len(), 1);
    }

    #[test]
    fn dispatch_classification_and_uipi_matrix_stay_honest() {
        assert_eq!(classify_dispatch_count(0), InsertionState::Zero);
        assert_eq!(classify_dispatch_count(1), InsertionState::Partial);
        assert_eq!(classify_dispatch_count(2), InsertionState::Partial);
        assert_eq!(classify_dispatch_count(3), InsertionState::Partial);
        assert_eq!(classify_dispatch_count(4), InsertionState::Full);
        assert_eq!(classify_dispatch_count(5), InsertionState::Unknown);
        assert_eq!(classify_dispatch_count(u32::MAX), InsertionState::Unknown);

        assert!(!is_uipi_blocked(false, false));
        assert!(is_uipi_blocked(false, true));
        assert!(!is_uipi_blocked(true, false));
        assert!(!is_uipi_blocked(true, true));
    }
}
