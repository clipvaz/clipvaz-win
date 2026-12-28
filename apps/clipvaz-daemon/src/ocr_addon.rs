//! Optional Accurate OCR Add-on Manager (`PaddleOCR` PP-OCRv4 Mobile ONNX via `clipvaz-ml.exe`).
//!
//! - Stored isolated in `%LOCALAPPDATA%\Clipvaz\addons\ocr\` (or `CLIPVAZ_OCR_ADDON_DIR` for tests).
//! - Downloaded on-demand (~16 MB total: `det.onnx`, `rec.onnx`, `dict.txt`) with atomic swap.
//! - Zero idle RAM: `clipvaz-ml.exe --ocr` spawns on demand and exits immediately after inference.
//! - Reuses `addon_installer::SingleFlightAddon` and safe directory helpers.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};

use clipvaz_protocol::{AddonInstallPhase, AddonInstallStatusDto, OcrDocumentDto, WireErrorCode};

use crate::addon_installer::{
    SingleFlightAddon, addon_dir_from_env, dir_disk_bytes, remove_addon_dir_safely,
    unique_staging_dir,
};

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

fn total_estimated_bytes() -> u64 {
    OCR_PACK_FILES.iter().map(|(_, _, sz)| *sz).sum()
}

fn addon() -> &'static SingleFlightAddon {
    static ADDON: OnceLock<SingleFlightAddon> = OnceLock::new();
    ADDON.get_or_init(|| SingleFlightAddon::new("ocr_accurate", "all", total_estimated_bytes()))
}

/// Resolves the isolated local OCR add-on directory.
pub fn ocr_addon_root_dir() -> PathBuf {
    addon_dir_from_env("CLIPVAZ_OCR_ADDON_DIR", "ocr")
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
    dir_disk_bytes(&ocr_addon_root_dir())
}

/// Removes all downloaded Accurate OCR add-on files to free disk space.
pub fn remove_ocr_addon() -> Result<u64, std::io::Error> {
    let _ = cancel_ocr_addon_install();
    let _guard = addon().io_lock();
    remove_addon_dir_safely(
        &ocr_addon_root_dir(),
        "refusing to delete symlinked OCR add-on directory",
    )
}

/// Starts a non-blocking single-flight install of the Accurate OCR ONNX pack.
/// Requires fail-closed BLAKE3 `manifest.json` verification before promoting any file.
pub fn start_ocr_addon_install() -> AddonInstallStatusDto {
    if is_accurate_ocr_installed() {
        return addon().mark_completed(ocr_addon_disk_bytes());
    }
    let (cancel_flag, my_attempt) = match addon().begin_attempt() {
        Ok(pair) => pair,
        Err(status) => return status,
    };

    let spawned = std::thread::Builder::new()
        .name("clipvaz-ocr-dl".to_owned())
        .spawn(move || {
            let _worker_guard = addon().worker_guard();
            let dir = ocr_addon_root_dir();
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
            let res = run_ocr_pipeline(&staging_dir, &dir, my_attempt, &cancel_flag);
            let _ = fs::remove_dir_all(&staging_dir);
            if !res {
                if cancel_flag.load(Ordering::Acquire) {
                    addon().set_phase(my_attempt, AddonInstallPhase::Cancelled, None);
                } else {
                    addon().set_phase(
                        my_attempt,
                        AddonInstallPhase::Failed,
                        Some(WireErrorCode::Unavailable),
                    );
                }
            }
        });
    if spawned.is_err() {
        let _g = addon().worker_guard();
        addon().set_phase(
            my_attempt,
            AddonInstallPhase::Failed,
            Some(WireErrorCode::Unavailable),
        );
    }

    poll_ocr_addon_install()
}

fn run_ocr_pipeline(staging_dir: &Path, dir: &Path, attempt_id: u64, cancel: &AtomicBool) -> bool {
    let total_est = total_estimated_bytes();
    let mut done_bytes = 0u64;
    let dl_policy = crate::egress::EgressPolicy::download_pack(64 * 1024 * 1024, 120_000);
    for (name, url, _est_sz) in OCR_PACK_FILES {
        if cancel.load(Ordering::Acquire) {
            return false;
        }
        let part_path = staging_dir.join(format!("{name}.part"));
        let staged_path = staging_dir.join(name);
        let base_done = done_bytes;
        let Ok(len) =
            crate::egress::download_to_file(url, &part_path, &dl_policy, cancel, &mut |bytes| {
                addon().update_progress(
                    attempt_id,
                    cancel,
                    base_done + bytes,
                    total_est.max(base_done + bytes),
                );
            })
        else {
            return false;
        };
        if fs::rename(&part_path, &staged_path).is_err() {
            return false;
        }
        done_bytes += len;
        addon().update_progress(attempt_id, cancel, done_bytes, total_est.max(done_bytes));
    }

    if !addon().set_verifying(attempt_id, cancel) {
        return false;
    }
    // Fail closed: never promote remote ONNX files without a verified BLAKE3 manifest (`C1`).
    if crate::addon_installer::verify_staging_manifest(staging_dir).is_err() {
        return false;
    }

    let promoted = {
        let _guard = addon().io_lock();
        if cancel.load(Ordering::Acquire) || fs::create_dir_all(dir).is_err() {
            return false;
        }
        OCR_PACK_FILES.iter().all(|(name, _, _)| {
            !cancel.load(Ordering::Acquire)
                && fs::rename(staging_dir.join(name), dir.join(name)).is_ok()
        })
    };
    if !promoted {
        return false;
    }
    addon().finish_completed(attempt_id, cancel, ocr_addon_disk_bytes());
    true
}

pub fn poll_ocr_addon_install() -> AddonInstallStatusDto {
    addon().poll()
}

pub fn cancel_ocr_addon_install() -> AddonInstallStatusDto {
    addon().cancel()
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
        let before = addon().attempt_id();
        let _ = cancel_ocr_addon_install();
        let after = addon().attempt_id();
        assert!(
            after > before,
            "cancel must bump attempt_id to reject stale writes"
        );
        addon().set_phase(
            before,
            AddonInstallPhase::Failed,
            Some(WireErrorCode::Unavailable),
        );
        assert_ne!(poll_ocr_addon_install().phase, AddonInstallPhase::Failed);
    }
}
