//! Optional Managed `ffmpeg` Add-on Manager (Tier 3 Video/Audio Conversions).
//!
//! - Stored isolated in `%LOCALAPPDATA%\Clipvaz\addons\ffmpeg\` (or `CLIPVAZ_FFMPEG_ADDON_DIR`).
//! - Preflights free disk space (~320 MiB), refuses symlinked parent dirs, and downloads via
//!   daemon-owned WinHTTP `egress.rs` (HTTPS-only + SSRF guard) with throttled progress updates.
//! - Verifies fail-closed streaming Windows `BCrypt` SHA-256 against a pinned release archive.
//! - Extracts only `ffmpeg.exe` via `GetSystemDirectoryW` `tar.exe` (`bsdtar`), failing closed on
//!   listing truncation, path traversal, or missing PE `MZ` header, then promotes atomically.
//! - Reuses `addon_installer::SingleFlightAddon` to prevent overlapping downloads and stale writes.

use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::ptr::{null, null_mut};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use clipvaz_protocol::{AddonInstallPhase, AddonInstallStatusDto, WireErrorCode};
use windows_sys::Win32::Security::Cryptography::{
    BCRYPT_ALG_HANDLE, BCRYPT_HASH_HANDLE, BCRYPT_SHA256_ALGORITHM, BCryptCloseAlgorithmProvider,
    BCryptCreateHash, BCryptDestroyHash, BCryptFinishHash, BCryptHashData,
    BCryptOpenAlgorithmProvider,
};
use windows_sys::Win32::System::SystemInformation::GetSystemDirectoryW;

use crate::addon_installer::{
    SingleFlightAddon, addon_dir_from_env, dir_disk_bytes, is_symlink_dir, remove_addon_dir_safely,
    unique_staging_dir,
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
const PROGRESS_MIN_BYTES: u64 = 256 * 1024;
const PROGRESS_MIN_INTERVAL: Duration = Duration::from_millis(80);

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
    dir_disk_bytes(&ffmpeg_addon_root_dir())
}

pub(crate) fn has_enough_disk_space(avail: Option<u64>, required: u64) -> bool {
    avail.is_none_or(|b| b >= required)
}

fn existing_ancestor(path: &Path) -> Option<&Path> {
    path.ancestors().find(|p| p.exists())
}

struct BcryptAlgGuard(BCRYPT_ALG_HANDLE);
impl Drop for BcryptAlgGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                BCryptCloseAlgorithmProvider(self.0, 0);
            }
        }
    }
}

struct BcryptHashGuard(BCRYPT_HASH_HANDLE);
impl Drop for BcryptHashGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                BCryptDestroyHash(self.0);
            }
        }
    }
}

fn decode_hex_32(hex: &str) -> Option<[u8; 32]> {
    let bytes = hex.trim().as_bytes();
    if bytes.len() != 64 {
        return None;
    }
    let nibble = |b: u8| match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    };
    let mut out = [0u8; 32];
    for i in 0..32 {
        out[i] = (nibble(bytes[i * 2])? << 4) | nibble(bytes[i * 2 + 1])?;
    }
    Some(out)
}

/// Streams a file through Windows `BCrypt` SHA-256 and verifies fail-closed against `expected_hex`.
pub(crate) fn verify_file_sha256(
    path: &Path,
    expected_hex: &str,
    cancel: &AtomicBool,
) -> Result<(), ()> {
    let expected = decode_hex_32(expected_hex).ok_or(())?;
    let meta = fs::symlink_metadata(path).map_err(|_| ())?;
    if !meta.file_type().is_file() || meta.len() == 0 {
        return Err(());
    }
    let mut file = File::open(path).map_err(|_| ())?;

    let mut alg: BCRYPT_ALG_HANDLE = null_mut();
    if unsafe { BCryptOpenAlgorithmProvider(&mut alg, BCRYPT_SHA256_ALGORITHM, null(), 0) } != 0 {
        return Err(());
    }
    let alg_guard = BcryptAlgGuard(alg);

    let mut hash: BCRYPT_HASH_HANDLE = null_mut();
    if unsafe { BCryptCreateHash(alg_guard.0, &mut hash, null_mut(), 0, null(), 0, 0) } != 0 {
        return Err(());
    }
    let hash_guard = BcryptHashGuard(hash);

    let mut buf = [0u8; 64 * 1024];
    loop {
        if cancel.load(Ordering::Acquire) {
            return Err(());
        }
        let n = file.read(&mut buf).map_err(|_| ())?;
        if n == 0 {
            break;
        }
        if unsafe { BCryptHashData(hash_guard.0, buf.as_ptr(), n as u32, 0) } != 0 {
            return Err(());
        }
    }

    let mut actual = [0u8; 32];
    if unsafe { BCryptFinishHash(hash_guard.0, actual.as_mut_ptr(), actual.len() as u32, 0) } != 0 {
        return Err(());
    }
    if actual == expected { Ok(()) } else { Err(()) }
}

/// Resolves Windows `System32\tar.exe` via `GetSystemDirectoryW` (never consults `PATH`).
fn system_tar_exe() -> Option<PathBuf> {
    let mut buf = [0u16; 260];
    let len = unsafe { GetSystemDirectoryW(buf.as_mut_ptr(), buf.len() as u32) };
    let sys_dir = if len > 0 && (len as usize) < buf.len() {
        PathBuf::from(String::from_utf16_lossy(&buf[..len as usize]))
    } else {
        let root = PathBuf::from(std::env::var_os("SystemRoot")?);
        if !root.is_absolute() {
            return None;
        }
        root.join("System32")
    };
    let cand = sys_dir.join("tar.exe");
    cand.is_file().then_some(cand)
}

/// Validates a `tar -tf` listing and returns the single safe `ffmpeg.exe` entry + strip depth.
pub(crate) fn select_ffmpeg_zip_entry(listing: &str) -> Option<(String, usize)> {
    let mut matched: Option<(String, usize)> = None;
    for raw_line in listing.lines() {
        let entry = raw_line.trim_end_matches('\r').trim();
        if entry.is_empty() {
            continue;
        }
        if entry.starts_with('/')
            || entry.contains('\\')
            || entry.contains(':')
            || entry.split('/').any(|seg| seg == "..")
        {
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

fn verify_pe_file(path: &Path) -> Result<(), ()> {
    let meta = fs::symlink_metadata(path).map_err(|_| ())?;
    if !meta.file_type().is_file() || meta.len() < 2 {
        return Err(());
    }
    let mut f = File::open(path).map_err(|_| ())?;
    let mut magic = [0u8; 2];
    f.read_exact(&mut magic).map_err(|_| ())?;
    if magic == *b"MZ" { Ok(()) } else { Err(()) }
}

/// Safely extracts only `ffmpeg.exe` from `zip_path` into `staging_dir` using `System32\tar.exe`.
pub(crate) fn extract_ffmpeg_from_zip(
    zip_path: &Path,
    staging_dir: &Path,
    cancel: &AtomicBool,
) -> Result<PathBuf, ()> {
    let tar = system_tar_exe().ok_or(())?;
    let mut list_cmd = Command::new(&tar);
    list_cmd.arg("-tf").arg(zip_path);
    let list_bytes = crate::subprocess::run_bounded(
        &mut list_cmd,
        Duration::from_secs(15),
        Some(&|| cancel.load(Ordering::Acquire)),
        MAX_TAR_LIST_BYTES,
    )
    .map_err(|_| ())?;
    // Fail closed if listing hit the stdout truncation cap.
    if list_bytes.len() >= MAX_TAR_LIST_BYTES {
        return Err(());
    }
    let (entry, strip) = select_ffmpeg_zip_entry(&String::from_utf8_lossy(&list_bytes)).ok_or(())?;

    let mut extract_cmd = Command::new(&tar);
    extract_cmd
        .arg("-xf")
        .arg(zip_path)
        .arg("-C")
        .arg(staging_dir)
        .arg(format!("--strip-components={strip}"))
        .arg("--")
        .arg(&entry);
    crate::subprocess::run_bounded(
        &mut extract_cmd,
        Duration::from_secs(60),
        Some(&|| cancel.load(Ordering::Acquire)),
        64 * 1024,
    )
    .map_err(|_| ())?;

    let staged_exe = staging_dir.join(FFMPEG_EXE_NAME);
    verify_pe_file(&staged_exe)?;
    Ok(staged_exe)
}

fn promote_exe_atomically(staged_exe: &Path, dir: &Path) -> bool {
    if is_symlink_dir(dir) || fs::create_dir_all(dir).is_err() {
        return false;
    }
    let dest = dir.join(FFMPEG_EXE_NAME);
    if !dest.exists() {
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
            let avail = existing_ancestor(&dir).and_then(crate::convert::free_disk_bytes);
            if !has_enough_disk_space(avail, FFMPEG_REQUIRED_FREE_BYTES) {
                addon().set_phase(
                    my_attempt,
                    AddonInstallPhase::Failed,
                    Some(WireErrorCode::InvalidInput),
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

    let mut last_bytes = 0u64;
    let mut last_at = Instant::now();
    let len = crate::egress::download_to_file(
        FFMPEG_ARCHIVE_URL,
        &part_path,
        &policy,
        cancel,
        &mut |bytes| {
            if bytes.saturating_sub(last_bytes) >= PROGRESS_MIN_BYTES
                || last_at.elapsed() >= PROGRESS_MIN_INTERVAL
            {
                last_bytes = bytes;
                last_at = Instant::now();
                addon().update_progress(
                    attempt_id,
                    cancel,
                    bytes,
                    FFMPEG_ESTIMATED_BYTES.max(bytes),
                );
            }
        },
    )
    .map_err(|_| WireErrorCode::Unavailable)?;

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
    fn disk_space_preflight_blocks_insufficient_free_bytes() {
        assert!(!has_enough_disk_space(
            Some(100),
            FFMPEG_REQUIRED_FREE_BYTES
        ));
        assert!(has_enough_disk_space(
            Some(FFMPEG_REQUIRED_FREE_BYTES),
            FFMPEG_REQUIRED_FREE_BYTES
        ));
        assert!(has_enough_disk_space(None, FFMPEG_REQUIRED_FREE_BYTES));
    }

    #[test]
    fn verify_file_sha256_accepts_match_and_rejects_mismatch_or_missing() {
        let dir = temp_dir("sha256");
        let file = dir.join("sample.bin");
        fs::write(&file, b"abc").unwrap();
        let cancel = AtomicBool::new(false);
        let expected_lower = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";

        assert!(verify_file_sha256(&file, expected_lower, &cancel).is_ok());
        assert!(verify_file_sha256(&file, &expected_lower.to_ascii_uppercase(), &cancel).is_ok());
        assert!(
            verify_file_sha256(
                &file,
                "0000000000000000000000000000000000000000000000000000000000000000",
                &cancel
            )
            .is_err()
        );
        assert!(verify_file_sha256(&file, "short", &cancel).is_err());
        assert!(verify_file_sha256(&dir.join("missing.bin"), expected_lower, &cancel).is_err());
        let empty = dir.join("empty.bin");
        fs::write(&empty, b"").unwrap();
        assert!(verify_file_sha256(&empty, expected_lower, &cancel).is_err());
        let _ = fs::remove_dir_all(&dir);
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
        let mut f = File::create(pkg_bin.join("ffmpeg.exe")).unwrap();
        f.write_all(b"MZfake-ffmpeg-binary-payload").unwrap();
        drop(f);

        let zip_path = dir.join("fixture.zip");
        let tar = system_tar_exe().expect("Windows System32 tar.exe must exist");
        let status = Command::new(&tar)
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
        assert!(decode_hex_32(FFMPEG_ARCHIVE_SHA256).is_some());
    }
}
