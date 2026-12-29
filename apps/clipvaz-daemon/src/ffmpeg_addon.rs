//! Optional Managed `ffmpeg` Add-on Manager (Tier 3 Video/Audio Conversions).
//!
//! - Stored isolated in `%LOCALAPPDATA%\Clipvaz\addons\ffmpeg\` (or `CLIPVAZ_FFMPEG_ADDON_DIR`).
//! - Preflights free disk space (~320 MiB), refuses symlinked parent dirs, and downloads via
//!   daemon-owned WinHTTP `egress.rs` (HTTPS-only + SSRF guard) with throttled progress updates.
//! - Verifies fail-closed streaming Windows `BCrypt` SHA-256 against a pinned release archive.
//! - Extracts only `ffmpeg.exe` via `GetSystemDirectoryW` `tar.exe` (`bsdtar`), failing closed on
//!   listing truncation, path traversal, or missing PE `MZ` header, then promotes atomically.
//! - Reuses `addon_installer::SingleFlightAddon` to prevent overlapping downloads and stale writes.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use clipvaz_protocol::{AddonInstallPhase, AddonInstallStatusDto, WireErrorCode};

use crate::addon_installer::{
    SingleFlightAddon, addon_dir_from_env, is_symlink_dir, remove_addon_dir_safely,
    unique_staging_dir,
};
use crate::os_artifacts::{
    dir_disk_bytes_recursive, extract_zip_entries, has_enough_disk_space, is_safe_archive_entry,
    list_zip_entries_bounded, verify_file_sha256, verify_pe_file,
};

/// Pinned official Gyan.dev essentials release (includes `libx264`, `libmp3lame`, `aac`).
pub const FFMPEG_VERSION: &str = "9.1";
pub const FFMPEG_ARCHIVE_URL: &str =
    "https://www.gyan.dev/ffmpeg/builds/packages/ffmpeg-9.1-essentials_build.zip";
pub const FFMPEG_ARCHIVE_SHA256: &str =
    "b9bbbb3acece000cbeec994f856649354e52c773807841e78908374b24d658fd";

const FFMPEG_ESTIMATED_BYTES: u64 = 119_467_219;
const FFMPEG_MAX_ARCHIVE_BYTES: u64 = 160 * 1024 * 1024;
const FFMPEG_REQUIRED_FREE_BYTES: u64 = 320 * 1024 * 1024;
const FFMPEG_DOWNLOAD_TIMEOUT_MS: u32 = 300_000;
const FFMPEG_EXE_NAME: &str = "ffmpeg.exe";
const MAX_TAR_LIST_BYTES: usize = 256 * 1024;

fn addon() -> &'static SingleFlightAddon {
    static ADDON: OnceLock<SingleFlightAddon> = OnceLock::new();
    ADDON.get_or_init(|| {
        SingleFlightAddon::new("ffmpeg_tier3", FFMPEG_VERSION, FFMPEG_ESTIMATED_BYTES)
    })
}

/// Resolves the isolated local `ffmpeg` add-on directory.
pub fn ffmpeg_addon_root_dir() -> PathBuf {
    addon_dir_from_env("CLIPVAZ_FFMPEG_ADDON_DIR", "ffmpeg")
}

/// Returns the managed `ffmpeg.exe` path when valid (refuses symlinked dirs and files).
pub fn managed_ffmpeg_exe() -> Option<PathBuf> {
    let dir = ffmpeg_addon_root_dir();
    if is_symlink_dir(&dir) {
        return None;
    }
    let exe = dir.join(FFMPEG_EXE_NAME);
    let meta = fs::symlink_metadata(&exe).ok()?;
    if !meta.file_type().is_file() || meta.len() == 0 {
        return None;
    }
    Some(exe)
}

/// Returns `true` when the managed `ffmpeg.exe` is installed and valid on disk.
pub fn is_ffmpeg_addon_installed() -> bool {
    managed_ffmpeg_exe().is_some()
}

/// Computes total disk bytes used by the managed `ffmpeg` add-on directory.
pub fn ffmpeg_addon_disk_bytes() -> u64 {
    dir_disk_bytes_recursive(&ffmpeg_addon_root_dir())
}

/// Validates a `tar -tf` listing and returns the single safe `ffmpeg.exe` entry + strip depth.
pub(crate) fn select_ffmpeg_zip_entry(listing: &str) -> Option<(String, usize)> {
    let mut matched: Option<(String, usize)> = None;
    for raw_line in listing.lines() {
        let entry = raw_line.trim_end_matches('\r').trim();
        if entry.is_empty() {
            continue;
        }
        if !is_safe_archive_entry(entry) {
            return None;
        }
        let lower = entry.to_ascii_lowercase();
        if lower == FFMPEG_EXE_NAME || lower.ends_with("/bin/ffmpeg.exe") {
            if matched.is_some() {
                return None;
            }
            matched = Some((entry.to_owned(), entry.matches('/').count()));
        }
    }
    matched
}

/// Safely extracts only `ffmpeg.exe` from `zip_path` into `staging_dir` using `System32\tar.exe`.
pub(crate) fn extract_ffmpeg_from_zip(
    zip_path: &Path,
    staging_dir: &Path,
    cancel: &AtomicBool,
) -> Result<PathBuf, ()> {
    let entries = list_zip_entries_bounded(zip_path, cancel, MAX_TAR_LIST_BYTES)?;
    let (entry, strip) = select_ffmpeg_zip_entry(&entries.join("\n")).ok_or(())?;
    extract_zip_entries(
        zip_path,
        staging_dir,
        &[entry.as_str()],
        strip,
        cancel,
        Duration::from_secs(60),
    )?;
    let staged_exe = staging_dir.join(FFMPEG_EXE_NAME);
    verify_pe_file(&staged_exe)?;
    Ok(staged_exe)
}

fn promote_exe_atomically(staged_exe: &Path, dir: &Path) -> bool {
    if is_symlink_dir(dir) || fs::create_dir_all(dir).is_err() {
        return false;
    }
    let dest = dir.join(FFMPEG_EXE_NAME);
    if fs::symlink_metadata(&dest).is_err() {
        return fs::rename(staged_exe, &dest).is_ok();
    }
    let backup = dir.join("ffmpeg.exe.old");
    let _ = fs::remove_file(&backup);
    if fs::rename(&dest, &backup).is_err() {
        return false;
    }
    if fs::rename(staged_exe, &dest).is_ok() {
        let _ = fs::remove_file(&backup);
        true
    } else {
        let _ = fs::rename(&backup, &dest);
        false
    }
}

fn fail_or_cancel(attempt_id: u64, cancel: &AtomicBool, err: WireErrorCode) {
    if cancel.load(Ordering::Acquire) {
        addon().set_phase(attempt_id, AddonInstallPhase::Cancelled, None);
    } else {
        addon().set_phase(attempt_id, AddonInstallPhase::Failed, Some(err));
    }
}

/// Starts a non-blocking single-flight download + SHA-256 verification + extraction of `ffmpeg.exe`.
pub fn start_ffmpeg_addon_install() -> AddonInstallStatusDto {
    if is_ffmpeg_addon_installed() {
        return addon().mark_completed(ffmpeg_addon_disk_bytes());
    }
    let (cancel_flag, my_attempt) = match addon().begin_attempt() {
        Ok(pair) => pair,
        Err(status) => return status,
    };

    let spawned = std::thread::Builder::new()
        .name("clipvaz-ffmpeg-dl".to_owned())
        .spawn(move || {
            let _worker_guard = addon().worker_guard();
            let dir = ffmpeg_addon_root_dir();
            if !has_enough_disk_space(&dir, FFMPEG_REQUIRED_FREE_BYTES) {
                addon().set_phase(
                    my_attempt,
                    AddonInstallPhase::Failed,
                    Some(WireErrorCode::StorageFull),
                );
                return;
            }

            let staging_dir = unique_staging_dir(&dir);
            let _ = fs::remove_dir_all(&staging_dir);
            if fs::create_dir_all(&staging_dir).is_err() {
                addon().set_phase(
                    my_attempt,
                    AddonInstallPhase::Failed,
                    Some(WireErrorCode::Unavailable),
                );
                return;
            }

            let result = run_install_pipeline(&staging_dir, &dir, my_attempt, &cancel_flag);
            let _ = fs::remove_dir_all(&staging_dir);
            if let Err(err) = result {
                fail_or_cancel(my_attempt, &cancel_flag, err);
            }
        });
    if spawned.is_err() {
        // Thread never started: clear worker_active via temporary guard.
        let _g = addon().worker_guard();
        addon().set_phase(
            my_attempt,
            AddonInstallPhase::Failed,
            Some(WireErrorCode::Unavailable),
        );
    }

    poll_ffmpeg_addon_install()
}

fn run_install_pipeline(
    staging_dir: &Path,
    dest_dir: &Path,
    attempt_id: u64,
    cancel: &AtomicBool,
) -> Result<(), WireErrorCode> {
    let part_path = staging_dir.join("ffmpeg.zip.part");
    let zip_path = staging_dir.join("ffmpeg.zip");
    let policy = crate::egress::EgressPolicy::download_pack(
        FFMPEG_MAX_ARCHIVE_BYTES,
        FFMPEG_DOWNLOAD_TIMEOUT_MS,
    );

    let len = crate::egress::download_to_file(
        FFMPEG_ARCHIVE_URL,
        &part_path,
        &policy,
        cancel,
        &mut |bytes| {
            addon().update_progress(attempt_id, cancel, bytes, FFMPEG_ESTIMATED_BYTES.max(bytes));
        },
    )
    .map_err(crate::egress::egress_error_to_wire_code)?;

    fs::rename(&part_path, &zip_path).map_err(|_| WireErrorCode::Unavailable)?;
    addon().update_progress(attempt_id, cancel, len, FFMPEG_ESTIMATED_BYTES.max(len));

    if !addon().set_verifying(attempt_id, cancel) {
        return Err(WireErrorCode::Unavailable);
    }
    // Fail closed: never extract without an exact pinned SHA-256 match.
    verify_file_sha256(&zip_path, FFMPEG_ARCHIVE_SHA256, cancel)
        .map_err(|_| WireErrorCode::Unavailable)?;
    let staged_exe = extract_ffmpeg_from_zip(&zip_path, staging_dir, cancel)
        .map_err(|_| WireErrorCode::Unavailable)?;

    let promoted = {
        let _guard = addon().io_lock();
        if cancel.load(Ordering::Acquire) {
            return Err(WireErrorCode::Unavailable);
        }
        promote_exe_atomically(&staged_exe, dest_dir)
    };
    if !promoted {
        return Err(WireErrorCode::Unavailable);
    }

    crate::convert::invalidate_ffmpeg_probe_cache();
    addon().finish_completed(attempt_id, cancel, ffmpeg_addon_disk_bytes());
    Ok(())
}

/// Returns the latest progress snapshot for the managed `ffmpeg` installer.
pub fn poll_ffmpeg_addon_install() -> AddonInstallStatusDto {
    addon().poll()
}

/// Cooperatively cancels any active `ffmpeg` download/extraction and invalidates stale updates.
pub fn cancel_ffmpeg_addon_install() -> AddonInstallStatusDto {
    addon().cancel()
}

/// Removes the managed `ffmpeg` add-on directory and invalidates the lazy probe cache.
pub fn remove_ffmpeg_addon() -> Result<u64, std::io::Error> {
    let _ = cancel_ffmpeg_addon_install();
    let _guard = addon().io_lock();
    let freed = remove_addon_dir_safely(
        &ffmpeg_addon_root_dir(),
        "refusing to delete symlinked ffmpeg add-on directory",
    )?;
    crate::convert::invalidate_ffmpeg_probe_cache();
    Ok(freed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "clipvaz_ffmpeg_test_{tag}_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn select_ffmpeg_zip_entry_validates_single_safe_entry() {
        let good = "\
ffmpeg-9.1-essentials_build/\r\n\
ffmpeg-9.1-essentials_build/LICENSE\r\n\
ffmpeg-9.1-essentials_build/bin/ffmpeg.exe\r\n\
ffmpeg-9.1-essentials_build/bin/ffprobe.exe\r\n";
        assert_eq!(
            select_ffmpeg_zip_entry(good),
            Some(("ffmpeg-9.1-essentials_build/bin/ffmpeg.exe".to_owned(), 2))
        );
        assert_eq!(
            select_ffmpeg_zip_entry("ffmpeg.exe\n"),
            Some(("ffmpeg.exe".to_owned(), 0))
        );
        assert_eq!(select_ffmpeg_zip_entry("a/../bin/ffmpeg.exe\n"), None);
        assert_eq!(select_ffmpeg_zip_entry("/abs/bin/ffmpeg.exe\n"), None);
        assert_eq!(select_ffmpeg_zip_entry("a\\bin\\ffmpeg.exe\n"), None);
        assert_eq!(
            select_ffmpeg_zip_entry("a/bin/ffmpeg.exe\nb/bin/ffmpeg.exe\n"),
            None
        );
        assert_eq!(select_ffmpeg_zip_entry("a/bin/ffprobe.exe\n"), None);
    }

    #[test]
    fn extract_ffmpeg_from_local_zip_fixture_verifies_pe_magic() {
        let dir = temp_dir("extract");
        let pkg_bin = dir.join("pkg").join("bin");
        fs::create_dir_all(&pkg_bin).unwrap();
        let mut f = std::fs::File::create(pkg_bin.join("ffmpeg.exe")).unwrap();
        f.write_all(b"MZfake-ffmpeg-binary-payload").unwrap();
        drop(f);

        let zip_path = dir.join("fixture.zip");
        let tar =
            crate::os_artifacts::system_tar_exe().expect("Windows System32 tar.exe must exist");
        let status = std::process::Command::new(&tar)
            .arg("-a")
            .arg("-cf")
            .arg(&zip_path)
            .arg("-C")
            .arg(&dir)
            .arg("pkg/bin/ffmpeg.exe")
            .status()
            .expect("create fixture zip");
        assert!(status.success());

        let staging = dir.join("staging");
        fs::create_dir_all(&staging).unwrap();
        let cancel = AtomicBool::new(false);
        let extracted = extract_ffmpeg_from_zip(&zip_path, &staging, &cancel)
            .expect("extract valid ffmpeg.exe from zip");
        assert_eq!(
            fs::read(&extracted).unwrap(),
            b"MZfake-ffmpeg-binary-payload"
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn cancel_ffmpeg_addon_install_bumps_attempt_id_and_rejects_stale_updates() {
        let _ = cancel_ffmpeg_addon_install();
        let before = addon().attempt_id();
        let st = cancel_ffmpeg_addon_install();
        assert!(matches!(
            st.phase,
            AddonInstallPhase::Idle | AddonInstallPhase::Cancelled | AddonInstallPhase::Completed
        ));
        assert!(addon().attempt_id() > before);
        addon().set_phase(
            before,
            AddonInstallPhase::Failed,
            Some(WireErrorCode::Unavailable),
        );
        assert_ne!(poll_ffmpeg_addon_install().phase, AddonInstallPhase::Failed);
    }

    #[test]
    fn pinned_constants_are_well_formed() {
        assert!(FFMPEG_ARCHIVE_URL.starts_with("https://"));
        assert!(crate::os_artifacts::decode_hex_32(FFMPEG_ARCHIVE_SHA256).is_some());
    }
}
