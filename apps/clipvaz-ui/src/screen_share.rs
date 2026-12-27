//! Screen-share protection (`#1`):
//! - `apply_display_affinity`: sets Windows `WDA_EXCLUDEFROMCAPTURE` so Clipvaz never appears in
//!   Zoom/Teams/OBS/Discord captures while remaining 100% visible to the user.
//! - `detect_active_meeting_app`: zero-polling snapshot check invoked only when opening the popup.

use windows_sys::Win32::Foundation::{CloseHandle, HWND, INVALID_HANDLE_VALUE};
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
};
use windows_sys::Win32::UI::WindowsAndMessaging::SetWindowDisplayAffinity;

const WDA_NONE: u32 = 0x0000_0000;
const WDA_EXCLUDEFROMCAPTURE: u32 = 0x0000_0011;

const MEETING_APPS: &[(&str, &str)] = &[
    ("zoom.exe", "Zoom"),
    ("ms-teams.exe", "Teams"),
    ("teams.exe", "Teams"),
    ("obs64.exe", "OBS"),
    ("obs32.exe", "OBS"),
    ("discord.exe", "Discord"),
];

/// Matches a lowercased executable basename against known screen-sharing / call apps.
pub fn match_meeting_app_name(exe_name: &str) -> Option<&'static str> {
    let lower = exe_name.trim().to_ascii_lowercase();
    MEETING_APPS
        .iter()
        .find(|(exe, _)| *exe == lower)
        .map(|(_, label)| *label)
}

/// Filters out idle system-tray chat apps (e.g. background `discord.exe` with zero visible windows)
/// so `auto_blur_calls` does not mask clipboard history when no call/window is open.
pub fn should_auto_blur_for_process(
    exe_name: &str,
    has_visible_window: bool,
) -> Option<&'static str> {
    let label = match_meeting_app_name(exe_name)?;
    if matches!(label, "Discord" | "Teams") && !has_visible_window {
        return None;
    }
    Some(label)
}

fn collect_visible_window_pids() -> std::collections::HashSet<u32> {
    use windows_sys::Win32::Foundation::LPARAM;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        EnumWindows, GetWindowTextLengthW, GetWindowThreadProcessId, IsWindowVisible,
    };

    unsafe extern "system" fn visit(hwnd: HWND, lparam: LPARAM) -> i32 {
        unsafe {
            if IsWindowVisible(hwnd) != 0 && GetWindowTextLengthW(hwnd) > 0 {
                let mut pid = 0u32;
                GetWindowThreadProcessId(hwnd, &mut pid);
                if pid != 0 {
                    let set = &mut *(lparam as *mut std::collections::HashSet<u32>);
                    set.insert(pid);
                }
            }
        }
        1
    }

    let mut pids = std::collections::HashSet::new();
    unsafe {
        EnumWindows(Some(visit), (&raw mut pids) as LPARAM);
    }
    pids
}

/// Applies or clears `WDA_EXCLUDEFROMCAPTURE` on a top-level Clipvaz window.
pub fn apply_display_affinity(hwnd: HWND, exclude: bool) -> bool {
    if hwnd.is_null() {
        return false;
    }
    let affinity = if exclude {
        WDA_EXCLUDEFROMCAPTURE
    } else {
        WDA_NONE
    };
    unsafe { SetWindowDisplayAffinity(hwnd, affinity) != 0 }
}

/// Takes a single fast process snapshot (only when popup wakes — zero background polling)
/// and returns the friendly name of any active meeting/capture app.
pub fn detect_active_meeting_app() -> Option<&'static str> {
    let visible_pids = collect_visible_window_pids();
    let snap = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
    if snap == INVALID_HANDLE_VALUE || snap.is_null() {
        return None;
    }
    let mut entry: PROCESSENTRY32W = unsafe { std::mem::zeroed() };
    entry.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
    let mut found = None;
    let mut ok = unsafe { Process32FirstW(snap, &mut entry) };
    while ok != 0 {
        let len = entry
            .szExeFile
            .iter()
            .position(|&c| c == 0)
            .unwrap_or(entry.szExeFile.len());
        let name = String::from_utf16_lossy(&entry.szExeFile[..len]);
        let has_win = visible_pids.contains(&entry.th32ProcessID);
        if let Some(label) = should_auto_blur_for_process(&name, has_win) {
            found = Some(label);
            break;
        }
        ok = unsafe { Process32NextW(snap, &mut entry) };
    }
    unsafe { CloseHandle(snap) };
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn meeting_exe_matching() {
        assert_eq!(match_meeting_app_name("Zoom.EXE"), Some("Zoom"));
        assert_eq!(match_meeting_app_name("ms-teams.exe"), Some("Teams"));
        assert_eq!(match_meeting_app_name("obs64.exe"), Some("OBS"));
        assert_eq!(match_meeting_app_name("discord.exe"), Some("Discord"));
        assert_eq!(match_meeting_app_name("notepad.exe"), None);
        assert_eq!(match_meeting_app_name(""), None);
    }

    #[test]
    fn idle_tray_discord_and_teams_do_not_auto_blur() {
        assert_eq!(should_auto_blur_for_process("discord.exe", false), None);
        assert_eq!(should_auto_blur_for_process("ms-teams.exe", false), None);
        assert_eq!(
            should_auto_blur_for_process("discord.exe", true),
            Some("Discord")
        );
        assert_eq!(
            should_auto_blur_for_process("obs64.exe", false),
            Some("OBS")
        );
    }
}
