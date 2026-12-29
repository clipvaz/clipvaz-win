//! Fluent 2 System Tray Context Menu builder, ack signaler, and standalone cold-start runner.
//! Reuses `fluent_menu::show_fluent_menu` so tray chrome stays strictly native Fluent 2.
//! Zero clipboard payloads, previews, or destructive Clear History actions appear here.

use std::ptr::{null, null_mut};
use std::time::{SystemTime, UNIX_EPOCH};

use clipvaz_protocol::{CaptureMode, InsertionState};
use windows_sys::Win32::Foundation::{CloseHandle, HWND};
use windows_sys::Win32::Graphics::Gdi::{MONITOR_DEFAULTTONEAREST, MonitorFromPoint};
use windows_sys::Win32::System::Threading::{EVENT_MODIFY_STATE, OpenEventW, SetEvent};
use windows_sys::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, GetDpiForMonitor, MDT_EFFECTIVE_DPI,
    SetProcessDpiAwarenessContext,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DestroyWindow, WS_EX_TOOLWINDOW, WS_POPUP,
};
use windows_sys::core::w;

use crate::fluent_menu::{MenuItem, show_fluent_menu};
use crate::ipc_client::{DaemonClient, connect_with_auto_start};
use crate::popup_chrome::{is_dark_theme, read_windows_accent_rgb};
use crate::render::Palette;

pub const TRAY_CMD_OPEN: usize = 1;
pub const TRAY_CMD_PAUSE_5M: usize = 2;
pub const TRAY_CMD_PAUSE_15M: usize = 3;
pub const TRAY_CMD_PAUSE_1H: usize = 4;
pub const TRAY_CMD_RESUME: usize = 5;
pub const TRAY_CMD_ENABLE_CAPTURE: usize = 6;
pub const TRAY_CMD_IGNORE_NEXT: usize = 7;
pub const TRAY_CMD_PRIVACY_BLUR: usize = 8;
pub const TRAY_CMD_LAST_PASTE: usize = 9;
pub const TRAY_CMD_SETTINGS: usize = 10;
pub const TRAY_CMD_QUIT: usize = 11;
pub const TRAY_CMD_FIX_SHORTCUT: usize = 12;

/// Pure view model driving Fluent 2 tray menu items across both warm and cold paths.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrayMenuModel {
    pub locale: String,
    pub capture_enabled: bool,
    pub paused_remaining_mins: Option<u32>,
    pub hotkey_label: String,
    pub hotkey_conflict: bool,
    pub ignore_next_copy: bool,
    pub privacy_blur: bool,
    pub unknown_paste: bool,
}

impl Default for TrayMenuModel {
    fn default() -> Self {
        Self {
            locale: "en".to_owned(),
            capture_enabled: true,
            paused_remaining_mins: None,
            hotkey_label: clipvaz_protocol::HotkeyPreset::default().label().to_owned(),
            hotkey_conflict: false,
            ignore_next_copy: false,
            privacy_blur: false,
            unknown_paste: false,
        }
    }
}

/// Converts a persisted hotkey preset slug into a short display label.
pub fn hotkey_preset_label(preset: &str) -> String {
    clipvaz_protocol::HotkeyPreset::from_slug_or_default(preset)
        .label()
        .to_owned()
}

/// Builds a fresh `TrayMenuModel` from a live daemon client without reading any clip payloads.
pub fn load_tray_model(client: &mut DaemonClient, privacy_blur: bool) -> TrayMenuModel {
    let mut model = TrayMenuModel {
        privacy_blur,
        ..Default::default()
    };
    if let Ok(snap) = client.get_snapshot() {
        model.locale = snap.locale;
        model.capture_enabled = matches!(snap.capture, CaptureMode::Active);
        if model.capture_enabled
            && let Some(until_ms) = snap.paused_until_ms
        {
            let now_ms = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_millis() as i64;
            let rem_ms = until_ms.saturating_sub(now_ms).clamp(0, 86_400_000);
            if rem_ms > 0 {
                model.paused_remaining_mins =
                    Some(((rem_ms as u64).div_ceil(60_000) as u32).max(1));
            }
        }
        model.unknown_paste = snap
            .active_paste
            .is_some_and(|p| p.insertion == InsertionState::Unknown);
    }
    if let Ok(hk) = client.get_hotkey_settings() {
        model.hotkey_label = hotkey_preset_label(&hk.preset);
        model.hotkey_conflict = hk.hotkey_conflict;
    }
    if let Ok(armed) = client.get_ignore_next_copy() {
        model.ignore_next_copy = armed;
    }
    model
}

/// Pure, unit-testable builder for the Fluent 2 tray context menu.
/// Uses English by default and Indonesian when `model.locale == "id"`.
pub fn build_tray_menu_items(model: &TrayMenuModel) -> Vec<MenuItem> {
    let is_id = model.locale == "id";
    let status_text = if !model.capture_enabled {
        if is_id {
            "Clipvaz — Tangkapan nonaktif".to_owned()
        } else {
            "Clipvaz — Capture disabled".to_owned()
        }
    } else if let Some(mins) = model.paused_remaining_mins {
        if is_id {
            format!("Clipvaz — Dijeda ({mins}m lagi)")
        } else {
            format!("Clipvaz — Paused ({mins}m left)")
        }
    } else if is_id {
        "Clipvaz — Aktif".to_owned()
    } else {
        "Clipvaz — Active".to_owned()
    };

    let mut items = vec![MenuItem::action(0, status_text).with_icon("\u{E946}")];
    if model.hotkey_conflict {
        let lbl = if is_id {
            format!("Bentrok pintasan ({})", model.hotkey_label)
        } else {
            format!("Shortcut conflict ({})", model.hotkey_label)
        };
        items.push(MenuItem::action(TRAY_CMD_FIX_SHORTCUT, lbl).with_icon("\u{E7BA}"));
    }
    items.push(MenuItem::Separator);

    let open_lbl = if is_id {
        "Buka Clipvaz"
    } else {
        "Open Clipvaz"
    };
    items.push(
        MenuItem::action(TRAY_CMD_OPEN, open_lbl)
            .with_icon("\u{E8A7}")
            .with_shortcut(&model.hotkey_label),
    );

    if !model.capture_enabled {
        let lbl = if is_id {
            "Aktifkan Tangkapan"
        } else {
            "Enable Capture"
        };
        items.push(MenuItem::action(TRAY_CMD_ENABLE_CAPTURE, lbl).with_icon("\u{E768}"));
    } else if model.paused_remaining_mins.is_some() {
        let lbl = if is_id {
            "Lanjutkan Tangkapan"
        } else {
            "Resume Capture"
        };
        items.push(MenuItem::action(TRAY_CMD_RESUME, lbl).with_icon("\u{E768}"));
    } else {
        let pause_lbl = if is_id {
            "Jeda Tangkapan"
        } else {
            "Pause Capture"
        };
        let sub = vec![
            MenuItem::action(
                TRAY_CMD_PAUSE_5M,
                if is_id { "5 menit" } else { "5 minutes" },
            ),
            MenuItem::action(
                TRAY_CMD_PAUSE_15M,
                if is_id { "15 menit" } else { "15 minutes" },
            ),
            MenuItem::action(TRAY_CMD_PAUSE_1H, if is_id { "1 jam" } else { "1 hour" }),
        ];
        items.push(MenuItem::submenu(pause_lbl, Some("\u{E769}"), sub));
    }

    let ignore_lbl = if is_id {
        "Abaikan Salinan Berikutnya"
    } else {
        "Ignore Next Copy"
    };
    items.push(
        MenuItem::action(TRAY_CMD_IGNORE_NEXT, ignore_lbl)
            .with_icon("\u{E711}")
            .checked(model.ignore_next_copy),
    );

    let blur_lbl = if is_id {
        "Samarkan Pratinjau"
    } else {
        "Privacy Blur"
    };
    items.push(
        MenuItem::action(TRAY_CMD_PRIVACY_BLUR, blur_lbl)
            .with_icon("\u{ED1A}")
            .checked(model.privacy_blur),
    );

    if model.unknown_paste {
        let lbl = if is_id {
            "Status Tempel Terakhir…"
        } else {
            "Last Paste Status…"
        };
        items.push(MenuItem::action(TRAY_CMD_LAST_PASTE, lbl).with_icon("\u{E7BA}"));
    }

    let settings_lbl = if is_id {
        "Pengaturan…"
    } else {
        "Settings…"
    };
    items.push(MenuItem::action(TRAY_CMD_SETTINGS, settings_lbl).with_icon("\u{E713}"));
    items.push(MenuItem::Separator);

    let quit_lbl = if is_id {
        "Keluar dari Clipvaz"
    } else {
        "Quit Clipvaz"
    };
    items.push(
        MenuItem::action(TRAY_CMD_QUIT, quit_lbl)
            .with_icon("\u{E7E8}")
            .destructive(),
    );
    items
}

/// Signals the daemon's tray ack event so it knows the Fluent 2 menu opened cleanly.
pub fn signal_tray_ack(instance_key: &str) {
    let Ok(name) = clipvaz_protocol::tray_ack_event_name(instance_key) else {
        return;
    };
    let wide: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
    let handle = unsafe { OpenEventW(EVENT_MODIFY_STATE, 0, wide.as_ptr()) };
    if !handle.is_null() {
        unsafe {
            let _ = SetEvent(handle);
            let _ = CloseHandle(handle);
        }
    }
}

/// Outcome returned by `execute_tray_action` so warm (`popup.rs`) and cold
/// (`run_tray_menu_standalone`) adapters share one command dispatch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayActionOutcome {
    None,
    OpenPopup,
    OpenSettings { fix_shortcut: bool },
    ShowPasteStatus,
    TogglePrivacyBlur,
    DaemonStateChanged,
    Quit,
}

fn mutate_daemon<F>(client: Option<&mut DaemonClient>, f: F) -> TrayActionOutcome
where
    F: FnOnce(&mut DaemonClient) -> Result<u64, crate::ipc_client::ClientError>,
{
    if let Some(c) = client {
        let _ = f(c);
    }
    TrayActionOutcome::DaemonStateChanged
}

/// Executes a selected tray menu command against the optional daemon client and returns
/// the follow-up window action for the warm or cold adapter to apply.
pub fn execute_tray_action(
    cmd: usize,
    model: &TrayMenuModel,
    client: Option<&mut DaemonClient>,
) -> TrayActionOutcome {
    match cmd {
        TRAY_CMD_OPEN => TrayActionOutcome::OpenPopup,
        TRAY_CMD_SETTINGS => TrayActionOutcome::OpenSettings {
            fix_shortcut: false,
        },
        TRAY_CMD_FIX_SHORTCUT => TrayActionOutcome::OpenSettings { fix_shortcut: true },
        TRAY_CMD_LAST_PASTE => TrayActionOutcome::ShowPasteStatus,
        TRAY_CMD_PAUSE_5M => mutate_daemon(client, |c| c.pause_capture(5 * 60)),
        TRAY_CMD_PAUSE_15M => mutate_daemon(client, |c| c.pause_capture(15 * 60)),
        TRAY_CMD_PAUSE_1H => mutate_daemon(client, |c| c.pause_capture(60 * 60)),
        TRAY_CMD_RESUME => mutate_daemon(client, |c| c.pause_capture(0)),
        TRAY_CMD_ENABLE_CAPTURE => mutate_daemon(client, |c| c.set_capture(true)),
        TRAY_CMD_IGNORE_NEXT => {
            if let Some(c) = client {
                let _ = c.set_ignore_next_copy(!model.ignore_next_copy);
            }
            TrayActionOutcome::None
        }
        TRAY_CMD_PRIVACY_BLUR => TrayActionOutcome::TogglePrivacyBlur,
        TRAY_CMD_QUIT => {
            if let Some(c) = client {
                let _ = c.quit_daemon();
            }
            TrayActionOutcome::Quit
        }
        _ => TrayActionOutcome::None,
    }
}

/// Displays the Fluent 2 tray menu in a cold-start standalone invocation (`--tray-menu <x> <y>`).
pub fn run_tray_menu_standalone(instance_key: &str, x: i32, y: i32) -> Result<(), String> {
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
    let mon = unsafe {
        MonitorFromPoint(
            windows_sys::Win32::Foundation::POINT { x, y },
            MONITOR_DEFAULTTONEAREST,
        )
    };
    let mut dpi_x = 96u32;
    let mut dpi_y = 96u32;
    if !mon.is_null() {
        unsafe {
            let _ = GetDpiForMonitor(mon, MDT_EFFECTIVE_DPI, &mut dpi_x, &mut dpi_y);
        }
    }
    let dpi = (dpi_x as i32).max(96);
    let dark = is_dark_theme();
    let mut palette = Palette::for_theme(dark);
    if let Some(accent) = read_windows_accent_rgb() {
        palette.accent = accent;
    }

    let (mut client_opt, _) = connect_with_auto_start(instance_key, false);
    let model = if let Some(ref mut c) = client_opt {
        load_tray_model(c, false)
    } else {
        TrayMenuModel::default()
    };
    let items = build_tray_menu_items(&model);

    let owner: HWND = unsafe {
        CreateWindowExW(
            WS_EX_TOOLWINDOW,
            w!("STATIC"),
            w!(""),
            WS_POPUP,
            x,
            y,
            1,
            1,
            null_mut(),
            null_mut(),
            null_mut(),
            null(),
        )
    };
    signal_tray_ack(instance_key);
    let chosen = show_fluent_menu(owner, x, y, dpi, dark, palette, items);
    if !owner.is_null() {
        unsafe { DestroyWindow(owner) };
    }

    match execute_tray_action(chosen, &model, client_opt.as_mut()) {
        TrayActionOutcome::OpenPopup => spawn_self(instance_key, &["--popup"]),
        TrayActionOutcome::OpenSettings {
            fix_shortcut: false,
        } => spawn_self(instance_key, &["--open-settings"]),
        TrayActionOutcome::OpenSettings { fix_shortcut: true } => {
            spawn_self(instance_key, &["--fix-shortcut"])
        }
        TrayActionOutcome::ShowPasteStatus => spawn_self(instance_key, &["--show-paste-status"]),
        // Cold standalone runs only when no UI window exists (initial privacy_blur is false),
        // so spawning `--privacy-blur` matches toggling false -> true on the warm path.
        TrayActionOutcome::TogglePrivacyBlur => spawn_self(instance_key, &["--privacy-blur"]),
        TrayActionOutcome::DaemonStateChanged
        | TrayActionOutcome::Quit
        | TrayActionOutcome::None => {}
    }
    Ok(())
}

fn spawn_self(instance_key: &str, args: &[&str]) {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let Ok(exe) = std::env::current_exe() else {
        return;
    };
    let mut cmd = std::process::Command::new(exe);
    cmd.args(clipvaz_protocol::instance_cli_args(instance_key));
    cmd.args(args);
    let _ = cmd
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .creation_flags(CREATE_NO_WINDOW)
        .spawn();
}

#[cfg(test)]
mod tests {
    use super::*;

    fn collect_ids(items: &[MenuItem], out: &mut Vec<usize>) {
        for item in items {
            match item {
                MenuItem::Action { id, .. } => {
                    if *id != 0 {
                        out.push(*id);
                    }
                }
                MenuItem::Submenu { items: sub, .. } => collect_ids(sub, out),
                MenuItem::Separator => {}
            }
        }
    }

    fn collect_labels(items: &[MenuItem], out: &mut Vec<String>) {
        for item in items {
            match item {
                MenuItem::Action { label, .. } => out.push(label.clone()),
                MenuItem::Submenu {
                    label, items: sub, ..
                } => {
                    out.push(label.clone());
                    collect_labels(sub, out);
                }
                MenuItem::Separator => {}
            }
        }
    }

    #[test]
    fn tray_menu_states_and_locales_stay_bounded_and_payload_free() {
        // Active English default shows Pause submenu, hides Last Paste Status, omits Clear History.
        let active = TrayMenuModel::default();
        let items = build_tray_menu_items(&active);
        let mut ids = Vec::new();
        let mut labels = Vec::new();
        collect_ids(&items, &mut ids);
        collect_labels(&items, &mut labels);
        assert!(ids.contains(&TRAY_CMD_OPEN));
        assert!(ids.contains(&TRAY_CMD_PAUSE_5M));
        assert!(ids.contains(&TRAY_CMD_PAUSE_15M));
        assert!(ids.contains(&TRAY_CMD_PAUSE_1H));
        assert!(ids.contains(&TRAY_CMD_SETTINGS));
        assert!(ids.contains(&TRAY_CMD_QUIT));
        assert!(!ids.contains(&TRAY_CMD_LAST_PASTE));
        assert!(!labels.iter().any(|l| l.to_lowercase().contains("clear")));

        // Paused shows Resume instead of Pause submenu.
        let paused = TrayMenuModel {
            paused_remaining_mins: Some(4),
            ..Default::default()
        };
        let mut ids = Vec::new();
        collect_ids(&build_tray_menu_items(&paused), &mut ids);
        assert!(ids.contains(&TRAY_CMD_RESUME));
        assert!(!ids.contains(&TRAY_CMD_PAUSE_5M));

        // Disabled shows Enable Capture even if pause mins were set.
        let disabled = TrayMenuModel {
            capture_enabled: false,
            paused_remaining_mins: Some(4),
            unknown_paste: true,
            hotkey_conflict: true,
            locale: "id".to_owned(),
            ..Default::default()
        };
        let d_items = build_tray_menu_items(&disabled);
        let mut d_ids = Vec::new();
        let mut d_labels = Vec::new();
        collect_ids(&d_items, &mut d_ids);
        collect_labels(&d_items, &mut d_labels);
        assert!(d_ids.contains(&TRAY_CMD_ENABLE_CAPTURE));
        assert!(d_ids.contains(&TRAY_CMD_LAST_PASTE));
        assert!(d_labels.iter().any(|l| l.contains("nonaktif")));

        // Shared warm/cold command executor parity + protocol hotkey labels.
        assert_eq!(TrayMenuModel::default().hotkey_label, "Win+V");
        assert_eq!(hotkey_preset_label("alt_v"), "Alt+V");
        assert_eq!(hotkey_preset_label("unknown"), "Win+V");
        assert_eq!(
            execute_tray_action(TRAY_CMD_OPEN, &disabled, None),
            TrayActionOutcome::OpenPopup
        );
        assert_eq!(
            execute_tray_action(TRAY_CMD_SETTINGS, &disabled, None),
            TrayActionOutcome::OpenSettings {
                fix_shortcut: false
            }
        );
        assert_eq!(
            execute_tray_action(TRAY_CMD_FIX_SHORTCUT, &disabled, None),
            TrayActionOutcome::OpenSettings { fix_shortcut: true }
        );
        assert_eq!(
            execute_tray_action(TRAY_CMD_LAST_PASTE, &disabled, None),
            TrayActionOutcome::ShowPasteStatus
        );
        assert_eq!(
            execute_tray_action(TRAY_CMD_PRIVACY_BLUR, &disabled, None),
            TrayActionOutcome::TogglePrivacyBlur
        );
        assert_eq!(
            execute_tray_action(TRAY_CMD_PAUSE_15M, &disabled, None),
            TrayActionOutcome::DaemonStateChanged
        );
        assert_eq!(
            execute_tray_action(TRAY_CMD_QUIT, &disabled, None),
            TrayActionOutcome::Quit
        );
        assert_eq!(
            execute_tray_action(999, &disabled, None),
            TrayActionOutcome::None
        );
        assert!(d_labels.iter().any(|l| l.contains("Bentrok pintasan")));
        // Status header uses id=0 so fluent_menu treats it as non-selectable info row.
        assert!(matches!(
            d_items.first(),
            Some(MenuItem::Action { id: 0, .. })
        ));

        // Privacy Blur checkmark reflects model state.
        let blurred = TrayMenuModel {
            privacy_blur: true,
            ..Default::default()
        };
        let b_items = build_tray_menu_items(&blurred);
        assert!(b_items.iter().any(|item| matches!(
            item,
            MenuItem::Action {
                id: TRAY_CMD_PRIVACY_BLUR,
                checked: true,
                ..
            }
        )));
    }
}
