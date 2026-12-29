//! OS shell, Open-With safety check, and async media metadata probe adapters for preview.

use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use std::ptr::null_mut;

use windows_sys::Win32::Foundation::HWND;
use windows_sys::Win32::Graphics::Gdi::InvalidateRect;

use crate::popup::WindowCtx;

/// Fail-closed check before invoking Windows `SHOpenWithDialog` on a previewed file path.
/// Canonicalizes the path so symlinks/junctions pointing at sensitive or UNC targets are blocked.
/// Fail-closed check returning the canonicalized safe local path before invoking Windows shell handlers.
/// Rejects control chars, quotes, NTFS Alternate Data Streams, UNC paths, sensitive files, and symlinks
/// pointing at sensitive or network targets.
pub(crate) fn validate_shell_open_path(path: &str) -> Option<std::path::PathBuf> {
    let trimmed = path.trim();
    if trimmed.is_empty()
        || trimmed.contains(['\n', '\r', '\0', '"'])
        || clipvaz_core::file_list::is_unc_network_path(trimmed)
    {
        return None;
    }
    if clipvaz_core::file_list::classify_file_path(trimmed)
        == clipvaz_core::file_list::FilePreviewCategory::SensitiveBlocked
    {
        return None;
    }
    let resolved = std::fs::canonicalize(trimmed).ok()?;
    let resolved_str = resolved.to_string_lossy();
    let normalized = resolved_str.strip_prefix(r"\\?\").unwrap_or(&resolved_str);
    if normalized.starts_with(r"UNC\")
        || clipvaz_core::file_list::is_unc_network_path(normalized)
        || clipvaz_core::file_list::classify_file_path(normalized)
            == clipvaz_core::file_list::FilePreviewCategory::SensitiveBlocked
        || !resolved.is_file()
    {
        return None;
    }
    Some(std::path::PathBuf::from(normalized))
}

pub(crate) fn can_open_file_with_shell(path: &str) -> bool {
    validate_shell_open_path(path).is_some()
}

/// Opens the native Windows 11 `Open with…` dialog using the validated canonicalized path (no TOCTOU).
pub(crate) fn invoke_sh_open_with(owner: HWND, path: &str) {
    let Some(canonical) = validate_shell_open_path(path) else {
        return;
    };
    #[repr(C)]
    struct OpenAsInfo {
        pcsz_file: *const u16,
        pcsz_class: *const u16,
        oaif_in_flags: u32,
    }
    #[link(name = "shell32")]
    unsafe extern "system" {
        fn SHOpenWithDialog(hwnd_parent: HWND, poainfo: *const OpenAsInfo) -> i32;
    }
    const OAIF_ALLOW_REGISTRATION: u32 = 0x0001;
    const OAIF_EXEC: u32 = 0x0004;
    let wide: Vec<u16> = OsStr::new(&canonical)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let info = OpenAsInfo {
        pcsz_file: wide.as_ptr(),
        pcsz_class: std::ptr::null(),
        oaif_in_flags: OAIF_ALLOW_REGISTRATION | OAIF_EXEC,
    };
    unsafe {
        let _ = SHOpenWithDialog(owner, &info);
    }
}

pub(crate) fn lookup_media_meta_cached(
    ctx: &WindowCtx,
    path: &str,
    ext: &str,
) -> (Option<String>, Option<u64>) {
    use std::collections::HashSet;
    use std::sync::{Mutex, OnceLock};

    static PROBE_RESULTS: OnceLock<Mutex<crate::popup::MediaMetaCache>> = OnceLock::new();
    static IN_FLIGHT: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();

    if let Some(cached) = ctx.preview_media_meta_cache.borrow().get(path) {
        return cached.clone();
    }
    let results_map = PROBE_RESULTS.get_or_init(|| Mutex::new(std::collections::HashMap::new()));
    if let Ok(mut map) = results_map.lock()
        && let Some(done) = map.remove(path)
    {
        let mut cache = ctx.preview_media_meta_cache.borrow_mut();
        if cache.len() >= 32 {
            cache.clear();
        }
        cache.insert(path.to_owned(), done.clone());
        return done;
    }
    // Never perform synchronous disk I/O on WM_PAINT; skip UNC/SMB network paths entirely.
    if clipvaz_core::file_list::is_unc_network_path(path) {
        let empty = (None, None);
        ctx.preview_media_meta_cache
            .borrow_mut()
            .insert(path.to_owned(), empty.clone());
        return empty;
    }
    let in_flight = IN_FLIGHT.get_or_init(|| Mutex::new(HashSet::new()));
    let should_spawn = if let Ok(mut set) = in_flight.lock() {
        if set.contains(path) || set.len() >= 2 {
            false
        } else {
            set.insert(path.to_owned());
            true
        }
    } else {
        false
    };
    if should_spawn {
        struct InFlightGuard<'a> {
            set: &'a Mutex<HashSet<String>>,
            key: String,
        }
        impl Drop for InFlightGuard<'_> {
            fn drop(&mut self) {
                if let Ok(mut set) = self.set.lock() {
                    set.remove(&self.key);
                }
            }
        }
        let path_owned = path.to_owned();
        let ext_owned = ext.to_owned();
        let target_hwnd = ctx.preview_hwnd as usize;
        let guard = InFlightGuard {
            set: in_flight,
            key: path_owned.clone(),
        };
        if std::thread::Builder::new()
            .name("clipvaz-media-meta".to_owned())
            .spawn(move || {
                let _guard = guard;
                let parsed = probe_media_meta_sync(&path_owned, &ext_owned);
                if let Ok(mut map) = results_map.lock() {
                    if map.len() >= 32 {
                        map.clear();
                    }
                    map.insert(path_owned, parsed);
                }
                if target_hwnd != 0 {
                    unsafe {
                        let hwnd = target_hwnd as HWND;
                        if windows_sys::Win32::UI::WindowsAndMessaging::IsWindow(hwnd) != 0 {
                            InvalidateRect(hwnd, null_mut(), 0);
                        }
                    }
                }
            })
            .is_err()
        {
            // `_guard` is dropped automatically inside `spawn`'s error path.
        }
    }
    (None, None)
}

fn probe_media_meta_sync(path: &str, ext: &str) -> (Option<String>, Option<u64>) {
    (|| {
        use std::io::Read;
        let mut f = std::fs::File::open(path).ok()?;
        let flen = f.metadata().ok().map(|m| m.len());
        let mut buf = vec![0u8; 65_536];
        let n = f.read(&mut buf).ok()?;
        let slice = &buf[..n];
        match ext {
            "wav" => {
                let w = clipvaz_core::convert::inspect_wav_header(slice).ok()?;
                let info = clipvaz_core::convert::AudioHeaderInfo {
                    format: "WAV",
                    sample_rate: w.sample_rate,
                    channels: w.channels as u8,
                    bits_per_sample: Some(w.bits_per_sample as u8),
                    bitrate_kbps: Some(w.bitrate_kbps),
                    duration_ms: Some(w.duration_ms),
                };
                Some((
                    Some(clipvaz_core::convert::format_audio_header_badge(&info)),
                    info.duration_ms,
                ))
            }
            "flac" => {
                let info = clipvaz_core::convert::inspect_flac_header(slice)?;
                Some((
                    Some(clipvaz_core::convert::format_audio_header_badge(&info)),
                    info.duration_ms,
                ))
            }
            "mp3" => {
                let info = clipvaz_core::convert::inspect_mp3_header(slice, flen)?;
                Some((
                    Some(clipvaz_core::convert::format_audio_header_badge(&info)),
                    info.duration_ms,
                ))
            }
            "mp4" | "mov" | "m4v" | "m4a" => {
                if let Some(dur) = clipvaz_core::convert::inspect_mp4_duration_ms(slice) {
                    return Some((None, Some(dur)));
                }
                // Non-faststart MP4s (OBS/phone recordings) place `moov` at EOF.
                let total_len = flen?;
                if total_len > 65_536 {
                    use std::io::Seek;
                    let tail_len = total_len.min(512 * 1024);
                    f.seek(std::io::SeekFrom::End(-(tail_len as i64))).ok()?;
                    let mut tail = vec![0u8; tail_len as usize];
                    let tn = f.read(&mut tail).ok()?;
                    let dur = clipvaz_core::convert::inspect_mp4_duration_ms(&tail[..tn])?;
                    return Some((None, Some(dur)));
                }
                None
            }
            _ => None,
        }
    })()
    .unwrap_or((None, None))
}
