//! Optional Accurate OCR Add-on Manager (`PaddleOCR` PP-OCRv4 Mobile ONNX via `clipvaz-ml.exe`).
//!
//! - Stored isolated in `%LOCALAPPDATA%\Clipvaz\addons\ocr\` (or `CLIPVAZ_OCR_ADDON_DIR` for tests).
//! - Downloaded on-demand (~16 MB total: `det.onnx`, `rec.onnx`, `dict.txt`) with atomic `.part` swap.
//! - Zero idle RAM: `clipvaz-ml.exe --ocr` spawns on demand and exits immediately after inference.
//! - 1-click removable from Settings (`RemoveOcrAddon`).

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use clipvaz_protocol::{AddonInstallPhase, AddonInstallStatusDto, OcrDocumentDto, WireErrorCode};

/// Compact PP-OCRv4 Mobile ONNX pack (~15.6 MB total, Apache-2.0).
const OCR_PACK_FILES: [(&str, &str, u64); 3] = [
    (
        "det.onnx",
        "https://huggingface.co/monkt/paddleocr-onnx/resolve/main/detection/v4/det.onnx",
        4_800_000,
    ),
    (
        "rec.onnx",
        "https://huggingface.co/monkt/paddleocr-onnx/resolve/main/languages/english/rec.onnx",
        10_800_000,
    ),
    (
        "dict.txt",
        "https://huggingface.co/monkt/paddleocr-onnx/resolve/main/languages/english/dict.txt",
        70_000,
    ),
];

/// Resolves the isolated local OCR add-on directory (`%LOCALAPPDATA%\Clipvaz\addons\ocr`,
/// or `CLIPVAZ_OCR_ADDON_DIR` for isolated headless E2E tests).
pub fn ocr_addon_root_dir() -> PathBuf {
    if let Ok(custom) = std::env::var("CLIPVAZ_OCR_ADDON_DIR") {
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
                .join("ocr");
        }
    }
    std::env::temp_dir().join("clipvaz-addons-ocr")
}

/// Serializes promote/rename inside the installer thread against `remove_ocr_addon`.
fn dir_io_lock() -> &'static Mutex<()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| Mutex::new(()))
}

/// Returns `true` when all required Accurate OCR model files are present and non-empty on disk.
pub fn is_accurate_ocr_installed() -> bool {
    let dir = ocr_addon_root_dir();
    ["det.onnx", "rec.onnx", "dict.txt"].iter().all(|name| {
        fs::metadata(dir.join(name))
            .map(|m| m.is_file() && m.len() > 0)
            .unwrap_or(false)
    })
}

/// Computes total disk bytes used by the Accurate OCR add-on directory.
pub fn ocr_addon_disk_bytes() -> u64 {
    let dir = ocr_addon_root_dir();
    let Ok(entries) = fs::read_dir(&dir) else {
        return 0;
    };
    entries
        .flatten()
        .filter_map(|e| e.metadata().ok())
        .filter(|m| m.is_file())
        .map(|m| m.len())
        .sum()
}

/// Removes all downloaded Accurate OCR add-on files to free disk space.
/// Refuses to follow symlinks or delete outside the Clipvaz add-on directory.
pub fn remove_ocr_addon() -> Result<u64, std::io::Error> {
    let _ = cancel_ocr_addon_install();
    let _guard = dir_io_lock().lock().unwrap_or_else(|e| e.into_inner());
    let freed = ocr_addon_disk_bytes();
    let dir = ocr_addon_root_dir();
    if let Ok(meta) = fs::symlink_metadata(&dir) {
        if meta.file_type().is_symlink() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                "refusing to delete symlinked OCR add-on directory",
            ));
        }
        if meta.is_dir() {
            fs::remove_dir_all(&dir)?;
        }
    }
    Ok(freed)
}

struct OcrInstallState {
    status: AddonInstallStatusDto,
    cancel: Arc<AtomicBool>,
    attempt_id: u64,
}

fn installer_state() -> &'static Mutex<OcrInstallState> {
    static STATE: OnceLock<Mutex<OcrInstallState>> = OnceLock::new();
    STATE.get_or_init(|| {
        Mutex::new(OcrInstallState {
            status: AddonInstallStatusDto {
                preset: "ocr_accurate".to_owned(),
                target_lang: "all".to_owned(),
                phase: AddonInstallPhase::Idle,
                downloaded_bytes: 0,
                total_bytes: OCR_PACK_FILES.iter().map(|(_, _, sz)| *sz).sum(),
                error_code: None,
            },
            cancel: Arc::new(AtomicBool::new(false)),
            attempt_id: 0,
        })
    })
}

/// Starts a non-blocking single-flight install of the Accurate OCR ONNX pack.
/// Downloads/stages into an isolated temp directory and requires fail-closed BLAKE3
/// `manifest.json` verification before promoting any file into `ocr_addon_root_dir()`.
pub fn start_ocr_addon_install() -> AddonInstallStatusDto {
    let total_est: u64 = OCR_PACK_FILES.iter().map(|(_, _, sz)| *sz).sum();
    if is_accurate_ocr_installed() {
        let mut st = installer_state().lock().unwrap_or_else(|e| e.into_inner());
        st.status = AddonInstallStatusDto {
            preset: "ocr_accurate".to_owned(),
            target_lang: "all".to_owned(),
            phase: AddonInstallPhase::Completed,
            downloaded_bytes: ocr_addon_disk_bytes(),
            total_bytes: ocr_addon_disk_bytes().max(1),
            error_code: None,
        };
        return st.status.clone();
    }

    let (cancel_flag, my_attempt) = {
        let mut st = installer_state().lock().unwrap_or_else(|e| e.into_inner());
        if matches!(
            st.status.phase,
            AddonInstallPhase::Downloading | AddonInstallPhase::Verifying
        ) {
            return st.status.clone();
        }
        st.attempt_id = st.attempt_id.saturating_add(1);
        st.cancel = Arc::new(AtomicBool::new(false));
        st.status = AddonInstallStatusDto {
            preset: "ocr_accurate".to_owned(),
            target_lang: "all".to_owned(),
            phase: AddonInstallPhase::Downloading,
            downloaded_bytes: 0,
            total_bytes: total_est,
            error_code: None,
        };
        (Arc::clone(&st.cancel), st.attempt_id)
    };

    let spawned = std::thread::Builder::new()
        .name("clipvaz-ocr-dl".to_owned())
        .spawn(move || {
            let dir = ocr_addon_root_dir();
            let staging_dir = crate::addon_installer::unique_staging_dir(&dir);
            let _ = fs::remove_dir_all(&staging_dir);
            if fs::create_dir_all(&staging_dir).is_err() {
                set_install_failed(my_attempt);
                return;
            }
            let mut done_bytes = 0u64;
            for (name, url, _est_sz) in OCR_PACK_FILES {
                if cancel_flag.load(Ordering::Acquire) {
                    let _ = fs::remove_dir_all(&staging_dir);
                    set_install_cancelled(my_attempt);
                    return;
                }
                let part_path = staging_dir.join(format!("{name}.part"));
                let staged_path = staging_dir.join(name);
                let dl_policy =
                    crate::egress::EgressPolicy::download_pack(64 * 1024 * 1024, 120_000);
                let base_done = done_bytes;
                let dl_res = crate::egress::download_to_file(
                    url,
                    &part_path,
                    &dl_policy,
                    &cancel_flag,
                    &mut |bytes| {
                        update_install_progress(
                            my_attempt,
                            &cancel_flag,
                            base_done + bytes,
                            total_est.max(base_done + bytes),
                        );
                    },
                );
                match dl_res {
                    Ok(len) => {
                        if fs::rename(&part_path, &staged_path).is_err() {
                            let _ = fs::remove_dir_all(&staging_dir);
                            set_install_failed(my_attempt);
                            return;
                        }
                        done_bytes += len;
                        update_install_progress(
                            my_attempt,
                            &cancel_flag,
                            done_bytes,
                            total_est.max(done_bytes),
                        );
                    }
                    Err(crate::egress::EgressError::Cancelled) => {
                        let _ = fs::remove_dir_all(&staging_dir);
                        set_install_cancelled(my_attempt);
                        return;
                    }
                    Err(_) => {
                        let _ = fs::remove_dir_all(&staging_dir);
                        set_install_failed(my_attempt);
                        return;
                    }
                }
            }

            if cancel_flag.load(Ordering::Acquire) {
                let _ = fs::remove_dir_all(&staging_dir);
                set_install_cancelled(my_attempt);
                return;
            }
            {
                let mut st = installer_state().lock().unwrap_or_else(|e| e.into_inner());
                if st.attempt_id != my_attempt || cancel_flag.load(Ordering::Acquire) {
                    let _ = fs::remove_dir_all(&staging_dir);
                    return;
                }
                st.status.phase = AddonInstallPhase::Verifying;
            }
            // Fail closed: never promote remote ONNX files without a verified BLAKE3 manifest (`C1`).
            if crate::addon_installer::verify_staging_manifest(&staging_dir).is_err() {
                let _ = fs::remove_dir_all(&staging_dir);
                set_install_failed(my_attempt);
                return;
            }
            let promote_ok = {
                let _guard = dir_io_lock().lock().unwrap_or_else(|e| e.into_inner());
                if cancel_flag.load(Ordering::Acquire) {
                    let _ = fs::remove_dir_all(&staging_dir);
                    set_install_cancelled(my_attempt);
                    return;
                }
                if fs::create_dir_all(&dir).is_err() {
                    false
                } else {
                    let mut ok = true;
                    for (name, _, _) in OCR_PACK_FILES {
                        if cancel_flag.load(Ordering::Acquire) {
                            let _ = fs::remove_dir_all(&staging_dir);
                            set_install_cancelled(my_attempt);
                            return;
                        }
                        if fs::rename(staging_dir.join(name), dir.join(name)).is_err() {
                            ok = false;
                            break;
                        }
                    }
                    ok
                }
            };
            if !promote_ok {
                let _ = fs::remove_dir_all(&staging_dir);
                set_install_failed(my_attempt);
                return;
            }
            let _ = fs::remove_dir_all(&staging_dir);

            let mut st = installer_state().lock().unwrap_or_else(|e| e.into_inner());
            if st.attempt_id != my_attempt || cancel_flag.load(Ordering::Acquire) {
                return;
            }
            st.status.phase = AddonInstallPhase::Completed;
            st.status.downloaded_bytes = ocr_addon_disk_bytes();
            st.status.total_bytes = st.status.downloaded_bytes.max(1);
            st.status.error_code = None;
        });
    if spawned.is_err() {
        set_install_failed(my_attempt);
    }

    poll_ocr_addon_install()
}

fn update_install_progress(attempt_id: u64, cancel: &AtomicBool, downloaded: u64, total: u64) {
    let mut st = installer_state().lock().unwrap_or_else(|e| e.into_inner());
    if st.attempt_id != attempt_id || cancel.load(Ordering::Acquire) {
        return;
    }
    st.status.downloaded_bytes = downloaded;
    st.status.total_bytes = total.max(1);
}

fn set_install_failed(attempt_id: u64) {
    let mut st = installer_state().lock().unwrap_or_else(|e| e.into_inner());
    if st.attempt_id != attempt_id {
        return;
    }
    st.status.phase = AddonInstallPhase::Failed;
    st.status.error_code = Some(WireErrorCode::Unavailable);
}

fn set_install_cancelled(attempt_id: u64) {
    let mut st = installer_state().lock().unwrap_or_else(|e| e.into_inner());
    if st.attempt_id != attempt_id {
        return;
    }
    st.status.phase = AddonInstallPhase::Cancelled;
    st.status.error_code = None;
}

pub fn poll_ocr_addon_install() -> AddonInstallStatusDto {
    installer_state()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .status
        .clone()
}

pub fn cancel_ocr_addon_install() -> AddonInstallStatusDto {
    let mut st = installer_state().lock().unwrap_or_else(|e| e.into_inner());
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

/// Runs the on-demand `clipvaz-ml.exe --ocr <png_path> <model_dir>` worker (0 MB idle RAM).
/// Returns `None` if worker binary or model files are unavailable, allowing clean fallback to Fast.
pub fn run_accurate_ocr_via_ml_worker(
    png_path: &Path,
    orig_w: u32,
    orig_h: u32,
    fallback_used: bool,
) -> Option<OcrDocumentDto> {
    if !crate::addon_installer::worker_supports_ocr() || !is_accurate_ocr_installed() {
        return None;
    }
    let model_dir = ocr_addon_root_dir();
    let worker = crate::translate::resolve_worker_binary(&crate::translate::addon_root_dir())?;
    let mut cmd = Command::new(worker);
    cmd.arg("--ocr").arg(png_path).arg(&model_dir);
    let out_bytes = crate::subprocess::run_bounded(
        &mut cmd,
        std::time::Duration::from_secs(25),
        None,
        512 * 1024,
    )
    .ok()?;
    crate::image_codec::parse_ocr_document_json(
        &out_bytes,
        orig_w,
        orig_h,
        "accurate",
        fallback_used,
        crate::image_codec::MAX_EXTRACTED_TEXT_BYTES,
    )
    .filter(|doc| !doc.lines.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cancel_ocr_addon_install_transitions_idle_safely() {
        let st = cancel_ocr_addon_install();
        assert!(matches!(
            st.phase,
            AddonInstallPhase::Idle | AddonInstallPhase::Cancelled | AddonInstallPhase::Completed
        ));
        let before = installer_state().lock().unwrap().attempt_id;
        let _ = cancel_ocr_addon_install();
        let after = installer_state().lock().unwrap().attempt_id;
        assert!(
            after > before,
            "cancel must bump attempt_id to reject stale writes"
        );
        // Stale attempt ID must never overwrite status.
        set_install_failed(before);
        assert_ne!(poll_ocr_addon_install().phase, AddonInstallPhase::Failed);
    }
}
