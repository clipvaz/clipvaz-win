//! Current-user Windows Auto-Start (`HKCU\Software\Microsoft\Windows\CurrentVersion\Run`, P2-01).
//! Never requires elevation and preserves any unrelated Run entries.

use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use std::ptr::null_mut;

use windows_sys::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_SUCCESS};
use windows_sys::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, KEY_QUERY_VALUE, KEY_SET_VALUE, REG_SZ, RRF_RT_REG_SZ, RegCloseKey,
    RegDeleteValueW, RegGetValueW, RegOpenKeyExW, RegSetValueExW,
};
use windows_sys::core::w;

const RUN_SUBKEY: *const u16 = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run");
const VALUE_NAME: *const u16 = w!("Clipvaz");
const EXPLORER_ADV_SUBKEY: *const u16 =
    w!("Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\Advanced");
const DISABLED_HOTKEYS_NAME: *const u16 = w!("DisabledHotkeys");

/// Returns true if the current-user `Run\Clipvaz` registry entry exists.
pub fn is_autostart_enabled() -> bool {
    let mut size = 0u32;
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            RUN_SUBKEY,
            VALUE_NAME,
            RRF_RT_REG_SZ,
            null_mut(),
            null_mut(),
            &mut size,
        )
    };
    status == ERROR_SUCCESS && size > 2
}

/// Enables or disables current-user Windows auto-start for the running `clipvaz-daemon.exe`.
pub fn set_autostart(enabled: bool) -> Result<bool, u32> {
    let mut key: HKEY = null_mut();
    let open = unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, RUN_SUBKEY, 0, KEY_SET_VALUE, &mut key) };
    if open != ERROR_SUCCESS {
        return Err(open);
    }
    let result = if enabled {
        let exe = std::env::current_exe().map_err(|_| 2u32)?;
        let quoted = format!("\"{}\"", exe.display());
        let wide: Vec<u16> = OsStr::new(&quoted)
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        let byte_len = (wide.len() * std::mem::size_of::<u16>()) as u32;
        let status =
            unsafe { RegSetValueExW(key, VALUE_NAME, 0, REG_SZ, wide.as_ptr().cast(), byte_len) };
        if status == ERROR_SUCCESS {
            Ok(true)
        } else {
            Err(status)
        }
    } else {
        let status = unsafe { RegDeleteValueW(key, VALUE_NAME) };
        if status == ERROR_SUCCESS || status == ERROR_FILE_NOT_FOUND {
            Ok(false)
        } else {
            Err(status)
        }
    };
    unsafe { RegCloseKey(key) };
    result
}

fn read_disabled_hotkeys_string() -> String {
    let mut size = 0u32;
    let st = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            EXPLORER_ADV_SUBKEY,
            DISABLED_HOTKEYS_NAME,
            RRF_RT_REG_SZ,
            null_mut(),
            null_mut(),
            &mut size,
        )
    };
    if st != ERROR_SUCCESS || !(2..=512).contains(&size) {
        return String::new();
    }
    let mut buf = vec![0u16; (size as usize).div_ceil(2)];
    let st2 = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            EXPLORER_ADV_SUBKEY,
            DISABLED_HOTKEYS_NAME,
            RRF_RT_REG_SZ,
            null_mut(),
            buf.as_mut_ptr().cast(),
            &mut size,
        )
    };
    if st2 != ERROR_SUCCESS {
        return String::new();
    }
    let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..end])
}

/// Returns true if `V` is present in `Explorer\Advanced\DisabledHotkeys` (`P2-01` opt-in Win+V).
pub fn is_win_v_override_enabled() -> bool {
    read_disabled_hotkeys_string()
        .chars()
        .any(|c| c.eq_ignore_ascii_case(&'V'))
}

/// Computes the next `DisabledHotkeys` string while preserving all unrelated letters (`NEG-10`/`NEG-50`).
fn toggle_disabled_hotkey_v(current: &str, enabled: bool) -> String {
    let mut next: String = current
        .chars()
        .filter(|c| !c.eq_ignore_ascii_case(&'V'))
        .collect();
    if enabled {
        next.push('V');
    }
    next
}

/// Opt-in `Win+V` Explorer hotkey override with exact rollback (`NEG-10`, `NEG-50`).
/// Preserves any unrelated letters in `DisabledHotkeys`; deletes the value if empty on disable.
pub fn set_win_v_override(enabled: bool) -> Result<bool, u32> {
    let current = read_disabled_hotkeys_string();
    let next = toggle_disabled_hotkey_v(&current, enabled);

    let mut key: HKEY = null_mut();
    let open = unsafe {
        RegOpenKeyExW(
            HKEY_CURRENT_USER,
            EXPLORER_ADV_SUBKEY,
            0,
            KEY_QUERY_VALUE | KEY_SET_VALUE,
            &mut key,
        )
    };
    if open != ERROR_SUCCESS {
        return Err(open);
    }
    let result = if next.is_empty() {
        let st = unsafe { RegDeleteValueW(key, DISABLED_HOTKEYS_NAME) };
        if st == ERROR_SUCCESS || st == ERROR_FILE_NOT_FOUND {
            Ok(false)
        } else {
            Err(st)
        }
    } else {
        let wide: Vec<u16> = OsStr::new(&next)
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        let byte_len = (wide.len() * std::mem::size_of::<u16>()) as u32;
        let st = unsafe {
            RegSetValueExW(
                key,
                DISABLED_HOTKEYS_NAME,
                0,
                REG_SZ,
                wide.as_ptr().cast(),
                byte_len,
            )
        };
        if st == ERROR_SUCCESS {
            Ok(enabled)
        } else {
            Err(st)
        }
    };
    unsafe { RegCloseKey(key) };
    result
}

#[cfg(test)]
mod tests {
    use super::toggle_disabled_hotkey_v;

    #[test]
    fn win_v_override_toggle_preserves_unrelated_letters_and_is_idempotent() {
        assert_eq!(toggle_disabled_hotkey_v("", true), "V");
        assert_eq!(toggle_disabled_hotkey_v("V", true), "V");
        assert_eq!(toggle_disabled_hotkey_v("v", true), "V");
        assert_eq!(toggle_disabled_hotkey_v("RC", true), "RCV");
        assert_eq!(toggle_disabled_hotkey_v("RCV", false), "RC");
        assert_eq!(toggle_disabled_hotkey_v("RCvX", false), "RCX");
        assert_eq!(toggle_disabled_hotkey_v("V", false), "");
        assert_eq!(toggle_disabled_hotkey_v("", false), "");
    }
}
