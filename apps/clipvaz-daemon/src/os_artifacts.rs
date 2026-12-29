//! Shared lower-level Windows OS artifact helpers used by `update_check`, `ffmpeg_addon`,
//! `convert`, and `addon_installer`.
//!
//! Keeps `System32` binary resolution, streaming `BCrypt` SHA-256, PE `MZ` validation,
//! bounded `tar.exe` archive listing/extraction, traversal guards, recursive directory sizing,
//! and disk-space preflight behind one cohesive seam so peer feature modules never import
//! OS primitives from one another.

use std::ffi::OsStr;
use std::fs::{self, File};
use std::io::Read;
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use windows_sys::Win32::Security::Cryptography::{
    BCRYPT_ALG_HANDLE, BCRYPT_HASH_HANDLE, BCRYPT_SHA256_ALGORITHM, BCryptCloseAlgorithmProvider,
    BCryptCreateHash, BCryptDestroyHash, BCryptFinishHash, BCryptHashData,
    BCryptOpenAlgorithmProvider,
};
use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
use windows_sys::Win32::System::SystemInformation::GetSystemDirectoryW;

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

pub(crate) fn decode_hex_32(hex: &str) -> Option<[u8; 32]> {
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

/// Resolves a binary strictly under Windows `System32` (never consults `PATH`).
/// Rejects non-absolute `SystemRoot` fallbacks.
pub(crate) fn system_binary_exe(rel_path: &Path) -> Option<PathBuf> {
    if rel_path.is_absolute()
        || rel_path
            .components()
            .any(|c| matches!(c, std::path::Component::ParentDir))
    {
        return None;
    }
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
    let cand = sys_dir.join(rel_path);
    cand.is_file().then_some(cand)
}

/// Resolves Windows `System32\tar.exe`.
pub(crate) fn system_tar_exe() -> Option<PathBuf> {
    system_binary_exe(Path::new("tar.exe"))
}

/// Resolves Windows `System32\WindowsPowerShell\v1.0\powershell.exe`.
pub(crate) fn system_powershell_exe() -> Option<PathBuf> {
    system_binary_exe(Path::new(r"WindowsPowerShell\v1.0\powershell.exe"))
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

/// Validates that `path` is a regular non-symlink file beginning with the PE `MZ` signature.
pub(crate) fn verify_pe_file(path: &Path) -> Result<(), ()> {
    let meta = fs::symlink_metadata(path).map_err(|_| ())?;
    if !meta.file_type().is_file() || meta.len() < 2 {
        return Err(());
    }
    let mut f = File::open(path).map_err(|_| ())?;
    let mut magic = [0u8; 2];
    f.read_exact(&mut magic).map_err(|_| ())?;
    if magic == *b"MZ" { Ok(()) } else { Err(()) }
}

/// Rejects empty, NUL, absolute, backslash, drive/ADS colon, or `..` traversal archive entries.
pub(crate) fn is_safe_archive_entry(entry: &str) -> bool {
    !entry.is_empty()
        && !entry.contains('\0')
        && !entry.starts_with('/')
        && !entry.contains('\\')
        && !entry.contains(':')
        && !entry.split('/').any(|seg| seg == "..")
}

/// Rejects manifest filenames containing path separators, drive/ADS colons, or traversal.
pub(crate) fn is_safe_flat_filename(name: &str) -> bool {
    is_safe_archive_entry(name) && !name.contains('/')
}

/// Lists entries in a ZIP archive using `System32\tar.exe`, failing closed on listing truncation
/// or any unsafe traversal entry.
pub(crate) fn list_zip_entries_bounded(
    zip_path: &Path,
    cancel: &AtomicBool,
    max_list_bytes: usize,
) -> Result<Vec<String>, ()> {
    let tar = system_tar_exe().ok_or(())?;
    let mut list_cmd = Command::new(&tar);
    list_cmd.arg("-tf").arg(zip_path);
    let list_bytes = crate::subprocess::run_bounded(
        &mut list_cmd,
        Duration::from_secs(15),
        Some(&|| cancel.load(Ordering::Acquire)),
        max_list_bytes,
    )
    .map_err(|_| ())?;
    if list_bytes.len() >= max_list_bytes {
        return Err(());
    }
    let text = String::from_utf8_lossy(&list_bytes);
    let mut out = Vec::new();
    for raw_line in text.lines() {
        let entry = raw_line.trim_end_matches(['\r', '\n']);
        if entry.is_empty() {
            continue;
        }
        if !is_safe_archive_entry(entry) {
            return Err(());
        }
        out.push(entry.to_owned());
    }
    Ok(out)
}

/// Extracts only the explicitly validated `entries` from `zip_path` into `staging_dir`.
pub(crate) fn extract_zip_entries(
    zip_path: &Path,
    staging_dir: &Path,
    entries: &[&str],
    strip_components: usize,
    cancel: &AtomicBool,
    timeout: Duration,
) -> Result<(), ()> {
    if entries.is_empty() || entries.iter().any(|e| !is_safe_archive_entry(e)) {
        return Err(());
    }
    let tar = system_tar_exe().ok_or(())?;
    let mut extract_cmd = Command::new(&tar);
    extract_cmd
        .arg("-xf")
        .arg(zip_path)
        .arg("-C")
        .arg(staging_dir);
    if strip_components > 0 {
        extract_cmd.arg(format!("--strip-components={strip_components}"));
    }
    extract_cmd.arg("--");
    for entry in entries {
        extract_cmd.arg(entry);
    }
    crate::subprocess::run_bounded(
        &mut extract_cmd,
        timeout,
        Some(&|| cancel.load(Ordering::Acquire)),
        64 * 1024,
    )
    .map_err(|_| ())?;
    Ok(())
}

/// Returns the first existing ancestor of `path` so disk checks work before creating staging dirs.
pub(crate) fn existing_ancestor(path: &Path) -> Option<&Path> {
    path.ancestors().find(|p| p.exists())
}

/// Queries free bytes available to the caller on the volume holding `dir`.
pub(crate) fn free_disk_bytes(dir: &Path) -> Option<u64> {
    let wide: Vec<u16> = OsStr::new(dir.as_os_str())
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let mut avail: u64 = 0;
    let ok = unsafe {
        GetDiskFreeSpaceExW(
            wide.as_ptr(),
            &mut avail,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        )
    };
    (ok != 0).then_some(avail)
}

/// Returns `true` when `avail` is unknown (`None`) or meets `required`.
pub(crate) fn has_enough_disk_space_bytes(avail: Option<u64>, required: u64) -> bool {
    avail.is_none_or(|b| b >= required)
}

/// Checks whether the volume hosting `path` (or its closest existing ancestor) has `required` free bytes.
pub(crate) fn has_enough_disk_space(path: &Path, required: u64) -> bool {
    let avail = existing_ancestor(path).and_then(free_disk_bytes);
    has_enough_disk_space_bytes(avail, required)
}

const MAX_DIR_DEPTH: usize = 32;

/// Recursively sums regular file bytes inside `dir`, skipping symlinks/reparse points
/// and bounding recursion depth.
pub(crate) fn dir_disk_bytes_recursive(dir: &Path) -> u64 {
    dir_disk_bytes_recursive_depth(dir, 0)
}

fn dir_disk_bytes_recursive_depth(dir: &Path, depth: usize) -> u64 {
    if depth >= MAX_DIR_DEPTH {
        return 0;
    }
    let Ok(meta) = fs::symlink_metadata(dir) else {
        return 0;
    };
    if meta.file_type().is_symlink() || !meta.is_dir() {
        return 0;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return 0;
    };
    let mut total = 0u64;
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(m) = fs::symlink_metadata(&path) else {
            continue;
        };
        if m.file_type().is_symlink() {
            continue;
        }
        if m.is_file() {
            total = total.saturating_add(m.len());
        } else if m.is_dir() {
            total = total.saturating_add(dir_disk_bytes_recursive_depth(&path, depth + 1));
        }
    }
    total
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn archive_and_flat_filename_guards_reject_traversal_and_ads() {
        assert!(is_safe_archive_entry("dir/file.exe"));
        assert!(is_safe_archive_entry("clipvaz-daemon.exe"));
        assert!(!is_safe_archive_entry(""));
        assert!(!is_safe_archive_entry("/abs/path"));
        assert!(!is_safe_archive_entry("../evil.exe"));
        assert!(!is_safe_archive_entry("a\\b.exe"));
        assert!(!is_safe_archive_entry("file.exe:zone"));

        assert!(is_safe_flat_filename("manifest.json"));
        assert!(!is_safe_flat_filename("sub/manifest.json"));
        assert!(!is_safe_flat_filename("manifest.json:ads"));
    }

    #[test]
    fn disk_space_and_recursive_dir_bytes_work() {
        assert!(!has_enough_disk_space_bytes(Some(10), 100));
        assert!(has_enough_disk_space_bytes(Some(100), 100));
        assert!(has_enough_disk_space_bytes(None, 100));

        let root =
            std::env::temp_dir().join(format!("clipvaz-os-artifacts-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let nested = root.join("sub").join("deep");
        fs::create_dir_all(&nested).unwrap();
        fs::write(root.join("a.bin"), b"1234").unwrap();
        fs::write(nested.join("b.bin"), b"56789").unwrap();
        assert_eq!(dir_disk_bytes_recursive(&root), 9);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn verify_file_sha256_and_system_binaries_work() {
        assert!(system_tar_exe().is_some());
        assert!(system_powershell_exe().is_some());
        assert!(system_binary_exe(Path::new("../cmd.exe")).is_none());

        let dir = std::env::temp_dir().join(format!("clipvaz-sha256-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let file = dir.join("sample.bin");
        fs::write(&file, b"abc").unwrap();
        let cancel = AtomicBool::new(false);
        let expected = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
        assert!(verify_file_sha256(&file, expected, &cancel).is_ok());
        assert!(verify_file_sha256(&file, &expected.to_ascii_uppercase(), &cancel).is_ok());
        assert!(verify_file_sha256(&file, "short", &cancel).is_err());
        assert!(verify_file_sha256(&dir.join("missing.bin"), expected, &cancel).is_err());
        let empty = dir.join("empty.bin");
        fs::write(&empty, b"").unwrap();
        assert!(verify_file_sha256(&empty, expected, &cancel).is_err());
        let _ = fs::remove_dir_all(&dir);
    }
}
