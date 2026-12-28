//! Shared add-on staging, single-flight install state machine, safe directory helpers,
//! and fail-closed BLAKE3 manifest verification used by `translate.rs`, `ocr_addon.rs`,
//! and `ffmpeg_addon.rs`.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

use clipvaz_protocol::{AddonInstallPhase, AddonInstallStatusDto, WireErrorCode};
use serde::Deserialize;

static STAGING_ATTEMPT_SEQ: AtomicU64 = AtomicU64::new(1);

const MAX_MANIFEST_BYTES: u64 = 1024 * 1024;

#[derive(Debug, Deserialize)]
struct PackManifest {
    #[serde(default)]
    files_blake3: HashMap<String, String>,
}

/// Resolves an isolated add-on directory (`override_var`, then `%LOCALAPPDATA%\Clipvaz\addons\<folder>`,
/// else a temp fallback).
pub(crate) fn addon_dir_from_env(override_var: &str, folder_name: &str) -> PathBuf {
    if let Ok(custom) = std::env::var(override_var) {
        let trimmed = custom.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed);
        }
    }
    if let Ok(local_app_data) = std::env::var("LOCALAPPDATA") {
        let trimmed = local_app_data.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed)
                .join("Clipvaz")
                .join("addons")
                .join(folder_name);
        }
    }
    std::env::temp_dir().join(format!("clipvaz-addons-{folder_name}"))
}

/// Returns `true` when `path` exists as a symlink/reparse point.
pub(crate) fn is_symlink_dir(path: &Path) -> bool {
    fs::symlink_metadata(path)
        .map(|m| m.file_type().is_symlink())
        .unwrap_or(false)
}

/// Computes total direct file bytes inside `dir` (returns `0` if missing/unreadable).
pub(crate) fn dir_disk_bytes(dir: &Path) -> u64 {
    let Ok(entries) = fs::read_dir(dir) else {
        return 0;
    };
    entries
        .flatten()
        .filter_map(|e| e.metadata().ok())
        .filter(|m| m.is_file())
        .map(|m| m.len())
        .sum()
}

/// Removes an add-on directory without ever following symlinks.
pub(crate) fn remove_addon_dir_safely(
    dir: &Path,
    err_msg: &'static str,
) -> Result<u64, std::io::Error> {
    let freed = dir_disk_bytes(dir);
    if let Ok(meta) = fs::symlink_metadata(dir) {
        if meta.file_type().is_symlink() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                err_msg,
            ));
        }
        if meta.is_dir() {
            fs::remove_dir_all(dir)?;
        }
    }
    Ok(freed)
}

struct AddonSlotState {
    status: AddonInstallStatusDto,
    cancel: Arc<AtomicBool>,
    attempt_id: u64,
    worker_active: bool,
}

/// Reusable single-flight install state machine preventing concurrent downloads,
/// stale-worker status overwrites, and promote-vs-remove races.
pub(crate) struct SingleFlightAddon {
    preset: &'static str,
    target_lang: &'static str,
    initial_total_bytes: u64,
    state: Mutex<AddonSlotState>,
    io_lock: Mutex<()>,
}

/// RAII guard that releases the active worker flag even if a worker thread returns early or panics.
pub(crate) struct WorkerGuard<'a>(&'a SingleFlightAddon);

impl Drop for WorkerGuard<'_> {
    fn drop(&mut self) {
        let mut st = self.0.state.lock().unwrap_or_else(|e| e.into_inner());
        st.worker_active = false;
    }
}

impl SingleFlightAddon {
    pub(crate) fn new(
        preset: &'static str,
        target_lang: &'static str,
        initial_total_bytes: u64,
    ) -> Self {
        Self {
            preset,
            target_lang,
            initial_total_bytes,
            state: Mutex::new(AddonSlotState {
                status: AddonInstallStatusDto {
                    preset: preset.to_owned(),
                    target_lang: target_lang.to_owned(),
                    phase: AddonInstallPhase::Idle,
                    downloaded_bytes: 0,
                    total_bytes: initial_total_bytes,
                    error_code: None,
                },
                cancel: Arc::new(AtomicBool::new(false)),
                attempt_id: 0,
                worker_active: false,
            }),
            io_lock: Mutex::new(()),
        }
    }

    pub(crate) fn io_lock(&self) -> MutexGuard<'_, ()> {
        self.io_lock.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub(crate) fn mark_completed(&self, bytes: u64) -> AddonInstallStatusDto {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        st.status = AddonInstallStatusDto {
            preset: self.preset.to_owned(),
            target_lang: self.target_lang.to_owned(),
            phase: AddonInstallPhase::Completed,
            downloaded_bytes: bytes,
            total_bytes: bytes.max(1),
            error_code: None,
        };
        st.status.clone()
    }

    /// Reserves the single worker slot. Returns `Err(current_status)` if an install is active
    /// or a cancelled worker thread has not exited yet (preventing duplicate concurrent downloads).
    pub(crate) fn begin_attempt(&self) -> Result<(Arc<AtomicBool>, u64), AddonInstallStatusDto> {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if st.worker_active
            || matches!(
                st.status.phase,
                AddonInstallPhase::Downloading | AddonInstallPhase::Verifying
            )
        {
            return Err(st.status.clone());
        }
        st.attempt_id = st.attempt_id.saturating_add(1);
        st.cancel = Arc::new(AtomicBool::new(false));
        st.worker_active = true;
        st.status = AddonInstallStatusDto {
            preset: self.preset.to_owned(),
            target_lang: self.target_lang.to_owned(),
            phase: AddonInstallPhase::Downloading,
            downloaded_bytes: 0,
            total_bytes: self.initial_total_bytes,
            error_code: None,
        };
        Ok((Arc::clone(&st.cancel), st.attempt_id))
    }

    pub(crate) fn worker_guard(&self) -> WorkerGuard<'_> {
        WorkerGuard(self)
    }

    pub(crate) fn update_progress(
        &self,
        attempt_id: u64,
        cancel: &AtomicBool,
        downloaded: u64,
        total: u64,
    ) {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if st.attempt_id != attempt_id || cancel.load(Ordering::Acquire) {
            return;
        }
        st.status.downloaded_bytes = downloaded;
        st.status.total_bytes = total.max(1);
    }

    pub(crate) fn set_verifying(&self, attempt_id: u64, cancel: &AtomicBool) -> bool {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if st.attempt_id != attempt_id || cancel.load(Ordering::Acquire) {
            return false;
        }
        st.status.phase = AddonInstallPhase::Verifying;
        true
    }

    pub(crate) fn finish_completed(&self, attempt_id: u64, cancel: &AtomicBool, bytes: u64) {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if st.attempt_id != attempt_id || cancel.load(Ordering::Acquire) {
            return;
        }
        st.status.phase = AddonInstallPhase::Completed;
        st.status.downloaded_bytes = bytes;
        st.status.total_bytes = bytes.max(1);
        st.status.error_code = None;
    }

    pub(crate) fn set_phase(
        &self,
        attempt_id: u64,
        phase: AddonInstallPhase,
        error_code: Option<WireErrorCode>,
    ) {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if st.attempt_id != attempt_id {
            return;
        }
        st.status.phase = phase;
        st.status.error_code = error_code;
    }

    pub(crate) fn poll(&self) -> AddonInstallStatusDto {
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .status
            .clone()
    }

    pub(crate) fn cancel(&self) -> AddonInstallStatusDto {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        st.cancel.store(true, Ordering::Release);
        st.attempt_id = st.attempt_id.saturating_add(1);
        if matches!(
            st.status.phase,
            AddonInstallPhase::Downloading | AddonInstallPhase::Verifying
        ) {
            st.status.phase = AddonInstallPhase::Cancelled;
            st.status.error_code = None;
        }
        st.status.clone()
    }

    #[cfg(test)]
    pub(crate) fn attempt_id(&self) -> u64 {
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .attempt_id
    }
}

/// Returns a unique sibling staging directory so concurrent/restarted attempts never collide.
pub fn unique_staging_dir(dest_dir: &Path) -> PathBuf {
    let seq = STAGING_ATTEMPT_SEQ.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();
    let ext = format!("staging-{pid}-{seq}");
    dest_dir.with_extension(ext)
}

/// Verifies `manifest.json` inside `staging_dir` **fail-closed**:
/// - Returns `Err(())` if `manifest.json` is missing, unreadable, oversized, or empty.
/// - Rejects relative paths containing `..`, `/`, or `\`.
/// - Verifies every declared file's BLAKE3 digest matches case-insensitively.
pub fn verify_staging_manifest(staging_dir: &Path) -> Result<(), ()> {
    let manifest_path = staging_dir.join("manifest.json");
    if !manifest_path.is_file() {
        return Err(());
    }
    let meta = fs::metadata(&manifest_path).map_err(|_| ())?;
    if meta.len() == 0 || meta.len() > MAX_MANIFEST_BYTES {
        return Err(());
    }
    let raw = fs::read(&manifest_path).map_err(|_| ())?;
    let manifest: PackManifest = serde_json::from_slice(&raw).map_err(|_| ())?;
    if manifest.files_blake3.is_empty() {
        return Err(());
    }
    for (rel, expected) in &manifest.files_blake3 {
        if rel.is_empty() || rel.contains("..") || rel.contains('/') || rel.contains('\\') {
            return Err(());
        }
        let target = staging_dir.join(rel);
        if !target.is_file() {
            return Err(());
        }
        let bytes = fs::read(&target).map_err(|_| ())?;
        let actual = blake3::hash(&bytes).to_hex().to_string();
        if !actual.eq_ignore_ascii_case(expected.trim()) {
            return Err(());
        }
    }
    Ok(())
}

/// Reports whether the bundled `clipvaz-ml.exe` supports `--ocr` PP-OCRv4 inference.
/// Currently `false` until `--ocr` ships in `apps/clipvaz-ml`, preventing guaranteed 25 s hangs.
pub fn worker_supports_ocr() -> bool {
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, Cursor, Read};

    fn read_line_bounded<R: BufRead>(
        reader: &mut R,
        max_bytes: usize,
    ) -> Result<Option<String>, ()> {
        let mut buf = Vec::new();
        let mut limited = Read::take(&mut *reader, (max_bytes as u64).saturating_add(1));
        let n = limited.read_until(b'\n', &mut buf).map_err(|_| ())?;
        if n == 0 {
            return Ok(None);
        }
        if buf.len() > max_bytes {
            return Err(());
        }
        String::from_utf8(buf).map(Some).map_err(|_| ())
    }

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "clipvaz_addon_test_{}_{}_{}",
            tag,
            std::process::id(),
            STAGING_ATTEMPT_SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn single_flight_addon_blocks_overlap_and_rejects_stale_updates() {
        let slot = SingleFlightAddon::new("test_pack", "1.0", 100);
        let (_cancel, attempt1) = slot.begin_attempt().expect("first attempt starts");
        let guard = slot.worker_guard();
        assert_eq!(slot.poll().phase, AddonInstallPhase::Downloading);

        // Even right after cancel, worker_active still blocks a second overlapping worker.
        let cancelled = slot.cancel();
        assert_eq!(cancelled.phase, AddonInstallPhase::Cancelled);
        assert!(slot.begin_attempt().is_err());

        // Stale attempt write cannot overwrite Cancelled state.
        slot.set_phase(
            attempt1,
            AddonInstallPhase::Failed,
            Some(WireErrorCode::Unavailable),
        );
        assert_eq!(slot.poll().phase, AddonInstallPhase::Cancelled);

        // Releasing guard allows a new attempt.
        drop(guard);
        let (_cancel2, attempt2) = slot.begin_attempt().expect("new attempt after exit");
        assert!(attempt2 > attempt1);
    }

    #[test]
    fn verify_staging_manifest_fails_closed_when_missing() {
        let dir = temp_dir("missing");
        assert!(verify_staging_manifest(&dir).is_err());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn verify_staging_manifest_rejects_hash_mismatch_and_traversal() {
        let dir = temp_dir("mismatch");
        fs::write(dir.join("model.bin"), b"hello").unwrap();
        fs::write(
            dir.join("manifest.json"),
            r#"{"files_blake3":{"model.bin":"0000"}}"#,
        )
        .unwrap();
        assert!(verify_staging_manifest(&dir).is_err());

        fs::write(
            dir.join("manifest.json"),
            r#"{"files_blake3":{"../evil":"0000"}}"#,
        )
        .unwrap();
        assert!(verify_staging_manifest(&dir).is_err());

        let hash = blake3::hash(b"hello").to_hex().to_string();
        fs::write(
            dir.join("manifest.json"),
            format!(r#"{{"files_blake3":{{"model.bin":"{hash}"}}}}"#),
        )
        .unwrap();
        assert!(verify_staging_manifest(&dir).is_ok());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn unique_staging_dir_differs_across_attempts() {
        let base = PathBuf::from("C:\\tmp\\pack");
        assert_ne!(unique_staging_dir(&base), unique_staging_dir(&base));
    }

    #[test]
    fn read_line_bounded_rejects_oversized_line() {
        let mut cur = Cursor::new(b"abcdef\n".to_vec());
        assert!(read_line_bounded(&mut cur, 4).is_err());
        let mut ok = Cursor::new(b"hi\n".to_vec());
        assert_eq!(
            read_line_bounded(&mut ok, 4).unwrap().as_deref(),
            Some("hi\n")
        );
    }
}
