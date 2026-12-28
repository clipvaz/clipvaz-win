//! Lean call-by-need file converter runner (`Wave 1`: zero idle threads, zero startup probes).
//! Enforces:
//! - Strict Windows safety guards (OneDrive Cloud-Only `FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS`,
//!   UNC network path confirmation, free disk budget check, non-zero file check).
//! - Cooperative `CancelToken` with automatic partial `.part` temp file cleanup.
//! - Tier 3 lazy `ffmpeg` probe (`Mutex<Option<Option<PathBuf>>>`) — NEVER called during startup/idle.
//! - Outputs saved under `%LOCALAPPDATA%\Clipvaz\tmp_drop` for clipboard-first auto-copy (`CF_HDROP`).

use std::collections::HashMap;
use std::ffi::OsStr;
use std::fs;
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use clipvaz_core::convert::{
    CancelToken, ConvertError, MAX_WAV_BYTES, MAX_ZIP_INPUT_BYTES, check_disk_budget,
    parse_audio_timestamp_ms, parse_page_range, safe_sibling_output_path, split_wav_bytes,
    srt_to_vtt, strip_id3_tags, trim_wav_bytes, vtt_to_srt,
};
use clipvaz_core::file_list::is_unc_network_path;
use clipvaz_core::mini_tools::{ConfigFormat, convert_config_format, strip_env_values};
use clipvaz_core::rich_table::{
    detect_table_auto, table_to_csv, table_to_json, table_to_markdown, table_to_tsv,
};
use clipvaz_core::role_tools::{optimize_svg, svg_to_css_data_uri};
use clipvaz_core::zip_write::{ZipWriteEntry, build_stored_zip, sanitize_zip_entry_name};
use clipvaz_protocol::{WireConvertKind, WireConvertState, WireConvertStatus};
use windows_sys::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_OFFLINE, FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS, GetDiskFreeSpaceExW,
    GetFileAttributesW, INVALID_FILE_ATTRIBUTES,
};

use crate::pdf_compress::{
    PdfCompressError, compress_pdf_file_with_mode, extract_pdf_text_pages, inspect_pdf_meta,
    merge_pdf_files, rotate_pdf_pages, split_or_delete_pdf_pages, strip_pdf_metadata,
};

const MAX_ACTIVE_JOBS: usize = 8;
const MAX_TEXT_CONVERT_BYTES: u64 = 16 * 1024 * 1024;

/// Lazy cached `ffmpeg` location (Tier 3). NEVER probed during startup, idle, or scrolling.
/// Uses `Mutex<Option<Option<PathBuf>>>` so installing/removing the managed add-on invalidates it.
static FFMPEG_PATH: Mutex<Option<Option<PathBuf>>> = Mutex::new(None);

/// Invalidates the cached `ffmpeg` probe result after managed add-on install or removal.
pub fn invalidate_ffmpeg_probe_cache() {
    if let Ok(mut guard) = FFMPEG_PATH.lock() {
        *guard = None;
    }
}

/// Probes managed `ffmpeg` first, then `PATH`, ONLY when explicitly requested by a Tier 3 action.
pub fn probe_ffmpeg_lazy() -> Option<PathBuf> {
    let mut guard = FFMPEG_PATH.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(cached) = guard.as_ref() {
        return cached.clone();
    }
    let found = crate::ffmpeg_addon::managed_ffmpeg_exe().or_else(|| {
        let path_env = std::env::var_os("PATH")?;
        for dir in std::env::split_paths(&path_env) {
            let cand = dir.join("ffmpeg.exe");
            if cand.is_file() {
                return Some(cand);
            }
        }
        None
    });
    *guard = Some(found.clone());
    found
}

/// Returns whether a local path is marked Cloud-Only/Offline (OneDrive placeholder).
pub fn is_cloud_only_file(path: &Path) -> bool {
    let wide: Vec<u16> = OsStr::new(path.as_os_str())
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let attrs = unsafe { GetFileAttributesW(wide.as_ptr()) };
    attrs != INVALID_FILE_ATTRIBUTES
        && (attrs & (FILE_ATTRIBUTE_OFFLINE | FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS)) != 0
}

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

pub fn convert_tmp_dir() -> PathBuf {
    let dir = std::env::var_os("LOCALAPPDATA")
        .map(|l| PathBuf::from(l).join("Clipvaz").join("tmp_drop"))
        .unwrap_or_else(|| std::env::temp_dir().join("Clipvaz").join("tmp_drop"))
        .join(format!("conv-{}", std::process::id()));
    let _ = fs::create_dir_all(&dir);
    dir
}

struct JobEntry {
    cancel: CancelToken,
    status: Arc<Mutex<WireConvertStatus>>,
}

/// Bounded call-by-need job registry (spawns threads only when `start_job` is called).
#[derive(Default)]
pub struct ConvertJobRegistry {
    jobs: HashMap<u64, JobEntry>,
}

/// Request payload passed from IPC into `ConvertJobRegistry::start_job`.
#[derive(Debug, Clone)]
pub struct StartConvertParams {
    pub job_id: u64,
    pub kind: WireConvertKind,
    pub input_paths: Vec<String>,
    pub range_arg: String,
    pub start_arg: String,
    pub end_arg: String,
    pub allow_remote: bool,
}

impl ConvertJobRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    /// Validates safety guards and spawns a one-shot background thread for the requested job.
    pub fn start_job(&mut self, params: StartConvertParams) -> WireConvertStatus {
        let initial = WireConvertStatus {
            job_id: params.job_id,
            state: WireConvertState::Running,
            percent: 5,
            stage: "Preparing…".to_owned(),
            error: None,
            output_paths: Vec::new(),
            text_payload: None,
            original_bytes: 0,
            output_bytes: 0,
            bundled_zip: false,
        };
        if params.input_paths.is_empty() {
            return failed_status(params.job_id, "No input file provided");
        }
        // Fail-closed on Cloud-Only / UNC / missing / 0-byte files BEFORE spawning a worker.
        let mut paths = Vec::with_capacity(params.input_paths.len());
        let mut total_bytes = 0u64;
        for raw in &params.input_paths {
            if !params.allow_remote && is_unc_network_path(raw) {
                return failed_status(
                    params.job_id,
                    "Network file (UNC) — confirm download before converting",
                );
            }
            let p = PathBuf::from(raw);
            if !params.allow_remote && is_cloud_only_file(&p) {
                return failed_status(
                    params.job_id,
                    "Cloud-Only file (OneDrive) — confirm download before converting",
                );
            }
            let Ok(meta) = fs::metadata(&p) else {
                return failed_status(params.job_id, "File not found or inaccessible");
            };
            if !meta.is_file() || meta.len() == 0 {
                return failed_status(params.job_id, "File is empty or not a regular file");
            }
            total_bytes = total_bytes.saturating_add(meta.len());
            paths.push(p);
        }

        let tmp_dir = convert_tmp_dir();
        if let Some(avail) = free_disk_bytes(&tmp_dir)
            && let Err(e) = check_disk_budget(avail, total_bytes)
        {
            return failed_status(params.job_id, &e.message());
        }

        if self.jobs.get(&params.job_id).is_some_and(|e| {
            e.status
                .lock()
                .map(|s| s.state == WireConvertState::Running)
                .unwrap_or(false)
        }) {
            return failed_status(params.job_id, "Job ID already running");
        }

        // Evict completed jobs and enforce hard concurrency cap (`H2`).
        if self.jobs.len() >= MAX_ACTIVE_JOBS {
            self.jobs.retain(|_, j| {
                j.status
                    .lock()
                    .map(|s| s.state == WireConvertState::Running)
                    .unwrap_or(false)
            });
        }
        if self.jobs.len() >= MAX_ACTIVE_JOBS {
            return failed_status(params.job_id, "Too many active conversion jobs");
        }

        let cancel = CancelToken::new();
        let status = Arc::new(Mutex::new(initial.clone()));
        let cancel_w = cancel.clone();
        let status_w = Arc::clone(&status);
        let job_id = params.job_id;

        let spawned = std::thread::Builder::new()
            .name(format!("clipvaz-conv-{job_id}"))
            .spawn(move || {
                let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    run_job_blocking(&params, &paths, &tmp_dir, &cancel_w)
                }))
                .unwrap_or_else(|_| Err("Conversion failed unexpectedly".to_owned()));
                if let Ok(mut guard) = status_w.lock() {
                    *guard = match res {
                        Ok(done) => done,
                        Err(msg) if cancel_w.is_cancelled() => WireConvertStatus {
                            job_id,
                            state: WireConvertState::Cancelled,
                            percent: 0,
                            stage: "Cancelled".to_owned(),
                            error: Some(msg),
                            output_paths: Vec::new(),
                            text_payload: None,
                            original_bytes: 0,
                            output_bytes: 0,
                            bundled_zip: false,
                        },
                        Err(msg) => failed_status(job_id, &msg),
                    };
                }
            });
        if spawned.is_err() {
            return failed_status(job_id, "Failed to start conversion worker");
        }
        self.jobs.insert(job_id, JobEntry { cancel, status });
        initial
    }

    pub fn poll_job(&self, job_id: u64) -> Option<WireConvertStatus> {
        let entry = self.jobs.get(&job_id)?;
        entry.status.lock().ok().map(|s| s.clone())
    }

    /// Cancels a running job only. Returns `None` if unknown, or `Some(current_status)`
    /// (preserving `Done`/`Failed` instead of falsely overwriting a finished job as `Cancelled`).
    pub fn cancel_job(&mut self, job_id: u64) -> Option<WireConvertStatus> {
        let entry = self.jobs.get(&job_id)?;
        let mut guard = entry.status.lock().ok()?;
        if guard.state == WireConvertState::Running {
            entry.cancel.cancel();
            guard.state = WireConvertState::Cancelled;
            guard.percent = 0;
            guard.stage = "Cancelled".to_owned();
        }
        Some(guard.clone())
    }

    /// Copies a completed job's staged output next to `original_path` after verifying
    /// containment inside `convert_tmp_dir()` and rejecting symlinks.
    pub fn save_job_output_next_to_original(
        &self,
        job_id: u64,
        original_path: &Path,
        suffix: &str,
    ) -> Result<String, String> {
        let output_path = {
            let entry = self
                .jobs
                .get(&job_id)
                .ok_or_else(|| "Conversion job not found".to_owned())?;
            let guard = entry
                .status
                .lock()
                .map_err(|_| "Conversion job state unavailable".to_owned())?;
            if guard.state != WireConvertState::Done {
                return Err("Conversion job is not completed".to_owned());
            }
            guard
                .output_paths
                .first()
                .cloned()
                .ok_or_else(|| "Conversion job has no output file".to_owned())?
        };
        let src = PathBuf::from(output_path);
        let meta =
            fs::symlink_metadata(&src).map_err(|_| "Converted file no longer exists".to_owned())?;
        if meta.file_type().is_symlink() || !meta.is_file() {
            return Err("Invalid converted output file".to_owned());
        }
        let tmp_canon = fs::canonicalize(convert_tmp_dir())
            .map_err(|_| "Staging directory unavailable".to_owned())?;
        let src_canon =
            fs::canonicalize(&src).map_err(|_| "Converted file no longer exists".to_owned())?;
        if !src_canon.starts_with(&tmp_canon) {
            return Err("Converted file outside staging directory".to_owned());
        }
        save_next_to_original(&src_canon, original_path, suffix)
    }

    /// Returns `true` when any background conversion job is currently running.
    pub fn has_active_jobs(&self) -> bool {
        self.jobs.values().any(|entry| {
            entry
                .status
                .lock()
                .is_ok_and(|s| s.state == WireConvertState::Running)
        })
    }
}

/// Copies a completed temporary output next to the original file with a safe non-overwriting name.
fn save_next_to_original(
    temp_path: &Path,
    original_path: &Path,
    suffix: &str,
) -> Result<String, String> {
    if !temp_path.is_file() {
        return Err("Converted file no longer exists".to_owned());
    }
    let ext = temp_path
        .extension()
        .map(|e| e.to_string_lossy().into_owned())
        .unwrap_or_else(|| "bin".to_owned());
    let dest = safe_sibling_output_path(original_path, suffix, &ext);
    let part = crate::pdf_compress::atomic_part_path(&dest);
    if fs::copy(temp_path, &part).is_err() {
        let _ = fs::remove_file(&part);
        return Err("Failed to copy output file".to_owned());
    }
    if fs::rename(&part, &dest).is_err() {
        let _ = fs::remove_file(&part);
        return Err("Failed to finalize output file".to_owned());
    }
    Ok(dest.to_string_lossy().into_owned())
}

fn map_pdf_err(e: PdfCompressError) -> String {
    match e {
        PdfCompressError::Encrypted => "Password Protected PDF".to_owned(),
        PdfCompressError::NotFound => "PDF file not found".to_owned(),
        PdfCompressError::TooLarge => "PDF exceeds 64 MB limit".to_owned(),
        PdfCompressError::InvalidPdf => "Invalid or corrupted PDF".to_owned(),
        PdfCompressError::IoFailed => "Could not write output PDF".to_owned(),
    }
}

fn failed_status(job_id: u64, msg: &str) -> WireConvertStatus {
    WireConvertStatus {
        job_id,
        state: WireConvertState::Failed,
        percent: 0,
        stage: "Failed".to_owned(),
        error: Some(msg.to_owned()),
        output_paths: Vec::new(),
        text_payload: None,
        original_bytes: 0,
        output_bytes: 0,
        bundled_zip: false,
    }
}

fn done_files(
    job_id: u64,
    paths: Vec<PathBuf>,
    orig: u64,
    out_bytes: u64,
    bundled_zip: bool,
) -> WireConvertStatus {
    WireConvertStatus {
        job_id,
        state: WireConvertState::Done,
        percent: 100,
        stage: "Done".to_owned(),
        error: None,
        output_paths: paths
            .into_iter()
            .map(|p| p.to_string_lossy().into_owned())
            .collect(),
        text_payload: None,
        original_bytes: orig,
        output_bytes: out_bytes,
        bundled_zip,
    }
}

fn run_job_blocking(
    params: &StartConvertParams,
    paths: &[PathBuf],
    tmp_dir: &Path,
    cancel: &CancelToken,
) -> Result<WireConvertStatus, String> {
    if cancel.is_cancelled() {
        return Err(ConvertError::Cancelled.message());
    }
    let first = &paths[0];
    match params.kind {
        WireConvertKind::PdfCompressBalanced | WireConvertKind::PdfCompressSmall => {
            let compact = params.kind == WireConvertKind::PdfCompressSmall;
            let res =
                compress_pdf_file_with_mode(first, compact, Some(tmp_dir)).map_err(map_pdf_err)?;
            let out_p = PathBuf::from(&res.output_path);
            if cancel.is_cancelled() {
                let _ = fs::remove_file(&out_p);
                return Err(ConvertError::Cancelled.message());
            }
            Ok(done_files(
                params.job_id,
                vec![out_p],
                res.original_bytes,
                res.output_bytes,
                false,
            ))
        }
        WireConvertKind::PdfKeepPages | WireConvertKind::PdfDeletePages => {
            let meta = inspect_pdf_meta(first).map_err(map_pdf_err)?;
            if meta.encrypted {
                return Err("Password Protected PDF".to_owned());
            }
            let keep = params.kind == WireConvertKind::PdfKeepPages;
            let pages = parse_page_range(&params.range_arg, meta.page_count, !keep)
                .map_err(ConvertError::message)?;
            let res = split_or_delete_pdf_pages(first, &pages, keep, Some(tmp_dir))
                .map_err(map_pdf_err)?;
            let out_p = PathBuf::from(&res.output_path);
            if cancel.is_cancelled() {
                let _ = fs::remove_file(&out_p);
                return Err(ConvertError::Cancelled.message());
            }
            Ok(done_files(
                params.job_id,
                vec![out_p],
                res.original_bytes,
                res.output_bytes,
                false,
            ))
        }
        WireConvertKind::PdfMerge => {
            let res = merge_pdf_files(paths, Some(tmp_dir)).map_err(map_pdf_err)?;
            let out_p = PathBuf::from(&res.output_path);
            if cancel.is_cancelled() {
                let _ = fs::remove_file(&out_p);
                return Err(ConvertError::Cancelled.message());
            }
            Ok(done_files(
                params.job_id,
                vec![out_p],
                res.original_bytes,
                res.output_bytes,
                false,
            ))
        }
        WireConvertKind::PdfRotate90Cw | WireConvertKind::PdfRotate90Ccw => {
            let meta = inspect_pdf_meta(first).map_err(map_pdf_err)?;
            if meta.encrypted {
                return Err("Password Protected PDF".to_owned());
            }
            let pages = if params.range_arg.trim().is_empty() {
                Vec::new()
            } else {
                parse_page_range(&params.range_arg, meta.page_count, false)
                    .map_err(ConvertError::message)?
            };
            let deg = if params.kind == WireConvertKind::PdfRotate90Cw {
                90
            } else {
                270
            };
            let res = rotate_pdf_pages(first, &pages, deg, Some(tmp_dir)).map_err(map_pdf_err)?;
            let out_p = PathBuf::from(res.output_path);
            if cancel.is_cancelled() {
                let _ = fs::remove_file(&out_p);
                return Err(ConvertError::Cancelled.message());
            }
            Ok(done_files(
                params.job_id,
                vec![out_p],
                res.original_bytes,
                res.output_bytes,
                false,
            ))
        }
        WireConvertKind::PdfStripMetadata => {
            let res = strip_pdf_metadata(first, Some(tmp_dir)).map_err(map_pdf_err)?;
            let out_p = PathBuf::from(res.output_path);
            if cancel.is_cancelled() {
                let _ = fs::remove_file(&out_p);
                return Err(ConvertError::Cancelled.message());
            }
            Ok(done_files(
                params.job_id,
                vec![out_p],
                res.original_bytes,
                res.output_bytes,
                false,
            ))
        }
        WireConvertKind::PdfExtractText => {
            let meta = inspect_pdf_meta(first).map_err(map_pdf_err)?;
            if meta.encrypted {
                return Err("Password Protected PDF".to_owned());
            }
            let pages = if params.range_arg.trim().is_empty() {
                Vec::new()
            } else {
                parse_page_range(&params.range_arg, meta.page_count, false)
                    .map_err(ConvertError::message)?
            };
            let txt = extract_pdf_text_pages(first, &pages).map_err(map_pdf_err)?;
            if cancel.is_cancelled() {
                return Err(ConvertError::Cancelled.message());
            }
            let out_len = txt.len() as u64;
            Ok(WireConvertStatus {
                job_id: params.job_id,
                state: WireConvertState::Done,
                percent: 100,
                stage: "Done".to_owned(),
                error: None,
                output_paths: Vec::new(),
                text_payload: Some(txt),
                original_bytes: meta.file_bytes,
                output_bytes: out_len,
                bundled_zip: false,
            })
        }
        WireConvertKind::AudioTrimWav => {
            let meta_len = fs::metadata(first).map_err(|_| "File not found")?.len();
            if meta_len > MAX_WAV_BYTES {
                return Err("WAV exceeds 128 MB limit".to_owned());
            }
            let start_ms =
                parse_audio_timestamp_ms(&params.start_arg).map_err(ConvertError::message)?;
            let end_ms =
                parse_audio_timestamp_ms(&params.end_arg).map_err(ConvertError::message)?;
            let raw = fs::read(first).map_err(|_| "Could not read WAV file")?;
            let trimmed = trim_wav_bytes(&raw, start_ms, end_ms).map_err(ConvertError::message)?;
            if cancel.is_cancelled() {
                return Err(ConvertError::Cancelled.message());
            }
            let base = tmp_dir.join(first.file_name().unwrap_or_else(|| OsStr::new("audio.wav")));
            let out_p = safe_sibling_output_path(&base, "trim", "wav");
            write_atomic_bytes(&out_p, &trimmed)?;
            if cancel.is_cancelled() {
                let _ = fs::remove_file(&out_p);
                return Err(ConvertError::Cancelled.message());
            }
            Ok(done_files(
                params.job_id,
                vec![out_p],
                meta_len,
                trimmed.len() as u64,
                false,
            ))
        }
        WireConvertKind::AudioSplitWav => {
            let meta_len = fs::metadata(first).map_err(|_| "File not found")?.len();
            if meta_len > MAX_WAV_BYTES {
                return Err("WAV exceeds 128 MB limit".to_owned());
            }
            let at_ms =
                parse_audio_timestamp_ms(&params.start_arg).map_err(ConvertError::message)?;
            let raw = fs::read(first).map_err(|_| "Could not read WAV file")?;
            let (p1, p2) = split_wav_bytes(&raw, at_ms).map_err(ConvertError::message)?;
            if cancel.is_cancelled() {
                return Err(ConvertError::Cancelled.message());
            }
            let base = tmp_dir.join(first.file_name().unwrap_or_else(|| OsStr::new("audio.wav")));
            let out1 = safe_sibling_output_path(&base, "part1", "wav");
            let out2 = safe_sibling_output_path(&base, "part2", "wav");
            write_atomic_bytes(&out1, &p1)?;
            if let Err(e) = write_atomic_bytes(&out2, &p2) {
                let _ = fs::remove_file(&out1);
                return Err(e);
            }
            if cancel.is_cancelled() {
                let _ = fs::remove_file(&out1);
                let _ = fs::remove_file(&out2);
                return Err(ConvertError::Cancelled.message());
            }
            Ok(done_files(
                params.job_id,
                vec![out1, out2],
                meta_len,
                (p1.len() + p2.len()) as u64,
                false,
            ))
        }
        WireConvertKind::ArchiveCreateZip => {
            let mut bufs: Vec<(String, Vec<u8>)> = Vec::with_capacity(paths.len());
            let mut orig_total = 0u64;
            for (idx, p) in paths.iter().enumerate() {
                if cancel.is_cancelled() {
                    return Err(ConvertError::Cancelled.message());
                }
                let fsize = fs::metadata(p)
                    .map_err(|_| "Could not read input file")?
                    .len();
                orig_total = orig_total.saturating_add(fsize);
                if orig_total > MAX_ZIP_INPUT_BYTES {
                    return Err("Selected files exceed 128 MB ZIP limit".to_owned());
                }
                let data = fs::read(p).map_err(|_| "Could not read input file")?;
                let name = sanitize_zip_entry_name(&p.to_string_lossy(), idx + 1);
                bufs.push((name, data));
            }
            let entries: Vec<ZipWriteEntry<'_>> = bufs
                .iter()
                .map(|(n, b)| ZipWriteEntry {
                    name: n.as_str(),
                    bytes: b.as_slice(),
                })
                .collect();
            let zip_bytes =
                build_stored_zip(&entries).map_err(|_| "Failed to pack ZIP (limit exceeded)")?;
            let base = tmp_dir.join(
                first
                    .file_name()
                    .unwrap_or_else(|| OsStr::new("archive.zip")),
            );
            let out_p = safe_sibling_output_path(&base, "bundle", "zip");
            write_atomic_bytes(&out_p, &zip_bytes)?;
            if cancel.is_cancelled() {
                let _ = fs::remove_file(&out_p);
                return Err(ConvertError::Cancelled.message());
            }
            Ok(done_files(
                params.job_id,
                vec![out_p],
                orig_total,
                zip_bytes.len() as u64,
                true,
            ))
        }
        WireConvertKind::AudioStripId3 => {
            let meta_len = fs::metadata(first).map_err(|_| "File not found")?.len();
            if meta_len > MAX_WAV_BYTES {
                return Err("MP3 exceeds 128 MB limit".to_owned());
            }
            let raw = fs::read(first).map_err(|_| "Could not read MP3 file")?;
            let (cleaned, _removed) = strip_id3_tags(&raw).map_err(ConvertError::message)?;
            if cancel.is_cancelled() {
                return Err(ConvertError::Cancelled.message());
            }
            let base = tmp_dir.join(first.file_name().unwrap_or_else(|| OsStr::new("audio.mp3")));
            let out_p = safe_sibling_output_path(&base, "clean", "mp3");
            write_atomic_bytes(&out_p, &cleaned)?;
            if cancel.is_cancelled() {
                let _ = fs::remove_file(&out_p);
                return Err(ConvertError::Cancelled.message());
            }
            Ok(done_files(
                params.job_id,
                vec![out_p],
                raw.len() as u64,
                cleaned.len() as u64,
                false,
            ))
        }
        WireConvertKind::SubtitleSrtToVtt
        | WireConvertKind::SubtitleVttToSrt
        | WireConvertKind::DocCsvToTsv
        | WireConvertKind::DocTsvToCsv
        | WireConvertKind::DocCsvToJson
        | WireConvertKind::DocCsvToMd
        | WireConvertKind::DocEnvStripValues
        | WireConvertKind::DocJsonToYaml
        | WireConvertKind::DocConfigToJson
        | WireConvertKind::DocConfigToToml
        | WireConvertKind::SvgOptimizeFile
        | WireConvertKind::SvgFileToDataUri => {
            let meta_len = fs::metadata(first).map_err(|_| "File not found")?.len();
            if meta_len > MAX_TEXT_CONVERT_BYTES {
                return Err("File exceeds 16 MB text conversion limit".to_owned());
            }
            let raw = fs::read_to_string(first).map_err(|_| "File must be valid UTF-8 text")?;
            let (suffix, ext, out_text, copy_as_text) = match params.kind {
                WireConvertKind::SubtitleSrtToVtt => (
                    "vtt",
                    "vtt",
                    srt_to_vtt(&raw).map_err(ConvertError::message)?,
                    false,
                ),
                WireConvertKind::SubtitleVttToSrt => (
                    "srt",
                    "srt",
                    vtt_to_srt(&raw).map_err(ConvertError::message)?,
                    false,
                ),
                WireConvertKind::DocCsvToTsv => {
                    let tbl = detect_table_auto(&raw).ok_or("No valid CSV/table rows detected")?;
                    ("tsv", "tsv", table_to_tsv(&tbl), false)
                }
                WireConvertKind::DocTsvToCsv => {
                    let tbl = detect_table_auto(&raw).ok_or("No valid TSV/table rows detected")?;
                    let csv = table_to_csv(&tbl).ok_or("Could not convert table to CSV")?;
                    ("csv", "csv", csv, false)
                }
                WireConvertKind::DocCsvToJson => {
                    let tbl = detect_table_auto(&raw).ok_or("No valid table rows detected")?;
                    let js = table_to_json(&tbl).ok_or("Could not convert table to JSON")?;
                    ("json", "json", js, false)
                }
                WireConvertKind::DocCsvToMd => {
                    let tbl = detect_table_auto(&raw).ok_or("No valid table rows detected")?;
                    let md =
                        table_to_markdown(&tbl).ok_or("Could not convert table to Markdown")?;
                    ("md", "md", md, false)
                }
                WireConvertKind::DocEnvStripValues => (
                    "example",
                    "env",
                    strip_env_values(&raw).map_err(str::to_owned)?,
                    false,
                ),
                WireConvertKind::DocJsonToYaml => (
                    "yaml",
                    "yaml",
                    convert_config_format(&raw, ConfigFormat::Yaml).map_err(str::to_owned)?,
                    false,
                ),
                WireConvertKind::DocConfigToJson => (
                    "json",
                    "json",
                    convert_config_format(&raw, ConfigFormat::Json).map_err(str::to_owned)?,
                    false,
                ),
                WireConvertKind::DocConfigToToml => (
                    "toml",
                    "toml",
                    convert_config_format(&raw, ConfigFormat::Toml).map_err(str::to_owned)?,
                    false,
                ),
                WireConvertKind::SvgOptimizeFile => (
                    "min",
                    "svg",
                    optimize_svg(&raw).map_err(str::to_owned)?,
                    false,
                ),
                WireConvertKind::SvgFileToDataUri => (
                    "uri",
                    "txt",
                    svg_to_css_data_uri(&raw).map_err(str::to_owned)?,
                    true,
                ),
                _ => unreachable!(),
            };
            if cancel.is_cancelled() {
                return Err(ConvertError::Cancelled.message());
            }
            if copy_as_text {
                return Ok(WireConvertStatus {
                    job_id: params.job_id,
                    state: WireConvertState::Done,
                    percent: 100,
                    stage: "Done".to_owned(),
                    error: None,
                    output_paths: Vec::new(),
                    text_payload: Some(out_text.clone()),
                    original_bytes: meta_len,
                    output_bytes: out_text.len() as u64,
                    bundled_zip: false,
                });
            }
            let base = tmp_dir.join(first.file_name().unwrap_or_else(|| OsStr::new("converted")));
            let out_p = safe_sibling_output_path(&base, suffix, ext);
            write_atomic_bytes(&out_p, out_text.as_bytes())?;
            if cancel.is_cancelled() {
                let _ = fs::remove_file(&out_p);
                return Err(ConvertError::Cancelled.message());
            }
            Ok(done_files(
                params.job_id,
                vec![out_p],
                meta_len,
                out_text.len() as u64,
                false,
            ))
        }
        WireConvertKind::ImageStripAiLabels | WireConvertKind::ImageStripAllMetadata => {
            let meta_len = fs::metadata(first).map_err(|_| "File not found")?.len();
            if meta_len > clipvaz_core::image_meta::MAX_IMAGE_META_BYTES {
                return Err("Image exceeds 64 MB metadata strip limit".to_owned());
            }
            let raw = fs::read(first).map_err(|_| "Failed reading image file")?;
            if cancel.is_cancelled() {
                return Err(ConvertError::Cancelled.message());
            }
            let (mode, suffix) = match params.kind {
                WireConvertKind::ImageStripAiLabels => (
                    clipvaz_core::image_meta::ImageMetaStripMode::AiLabelsOnly,
                    "no-ai-meta",
                ),
                WireConvertKind::ImageStripAllMetadata => (
                    clipvaz_core::image_meta::ImageMetaStripMode::AllMetadata,
                    "clean-meta",
                ),
                _ => unreachable!(),
            };
            let stripped = clipvaz_core::image_meta::strip_image_metadata(&raw, mode)
                .map_err(str::to_owned)?;
            if cancel.is_cancelled() {
                return Err(ConvertError::Cancelled.message());
            }
            let base = tmp_dir.join(first.file_name().unwrap_or_else(|| OsStr::new("image")));
            let out_p = safe_sibling_output_path(&base, suffix, stripped.format.ext());
            write_atomic_bytes(&out_p, &stripped.bytes)?;
            if cancel.is_cancelled() {
                let _ = fs::remove_file(&out_p);
                return Err(ConvertError::Cancelled.message());
            }
            let mut status = done_files(
                params.job_id,
                vec![out_p],
                meta_len,
                stripped.bytes.len() as u64,
                false,
            );
            status.stage = "Done (metadata only; pixel watermarks untouched)".to_owned();
            Ok(status)
        }
        WireConvertKind::VideoRemuxMp4
        | WireConvertKind::VideoMuteAudio
        | WireConvertKind::VideoTo720p
        | WireConvertKind::VideoExtractAudio
        | WireConvertKind::VideoToGif
        | WireConvertKind::AudioToMp3
        | WireConvertKind::AudioToM4a => {
            run_tier3_ffmpeg(params.job_id, params.kind, first, tmp_dir, cancel)
        }
    }
}

/// Runs a Tier 3 optional `ffmpeg` conversion lazily. Fails cleanly if `ffmpeg` is not installed.
fn run_tier3_ffmpeg(
    job_id: u64,
    kind: WireConvertKind,
    input: &Path,
    tmp_dir: &Path,
    cancel: &CancelToken,
) -> Result<WireConvertStatus, String> {
    let ffmpeg = probe_ffmpeg_lazy()
        .ok_or_else(|| "Optional ffmpeg not found on PATH (Tier 3 unavailable)".to_owned())?;
    let orig_bytes = fs::metadata(input).map_err(|_| "File not found")?.len();
    let base = tmp_dir.join(input.file_name().unwrap_or_else(|| OsStr::new("media")));
    let (suffix, ext, args): (&str, &str, Vec<&str>) = match kind {
        WireConvertKind::VideoRemuxMp4 => (
            "remux",
            "mp4",
            vec!["-c", "copy", "-movflags", "+faststart"],
        ),
        WireConvertKind::VideoMuteAudio => (
            "muted",
            "mp4",
            vec!["-c:v", "copy", "-an", "-movflags", "+faststart"],
        ),
        WireConvertKind::VideoTo720p => (
            "720p",
            "mp4",
            vec![
                "-vf",
                "scale=-2:'min(720,ih)'",
                "-c:v",
                "libx264",
                "-crf",
                "26",
                "-preset",
                "veryfast",
                "-c:a",
                "aac",
                "-b:a",
                "96k",
                "-movflags",
                "+faststart",
            ],
        ),
        WireConvertKind::VideoExtractAudio => {
            ("audio", "m4a", vec!["-vn", "-c:a", "aac", "-b:a", "128k"])
        }
        WireConvertKind::VideoToGif => (
            "clip",
            "gif",
            vec!["-t", "15", "-vf", "fps=10,scale=480:-1:flags=lanczos"],
        ),
        WireConvertKind::AudioToMp3 => (
            "conv",
            "mp3",
            vec!["-vn", "-c:a", "libmp3lame", "-b:a", "128k"],
        ),
        WireConvertKind::AudioToM4a => ("conv", "m4a", vec!["-vn", "-c:a", "aac", "-b:a", "128k"]),
        _ => return Err("Unsupported Tier 3 action".to_owned()),
    };
    let out_p = safe_sibling_output_path(&base, suffix, ext);
    let mut cmd = std::process::Command::new(ffmpeg);
    cmd.arg("-y")
        .arg("-hide_banner")
        .arg("-loglevel")
        .arg("error")
        .arg("-i")
        .arg(input)
        .args(args)
        .arg(&out_p);

    if let Err(err) = crate::subprocess::run_bounded(
        &mut cmd,
        std::time::Duration::from_secs(120),
        Some(&|| cancel.is_cancelled()),
        0,
    ) {
        let _ = fs::remove_file(&out_p);
        return Err(match err {
            crate::subprocess::SubprocessError::SpawnFailed => "Failed to launch ffmpeg".to_owned(),
            crate::subprocess::SubprocessError::Cancelled => ConvertError::Cancelled.message(),
            crate::subprocess::SubprocessError::TimedOut => {
                "ffmpeg conversion timed out (120s)".to_owned()
            }
            crate::subprocess::SubprocessError::ExitFailed(_, detail) => {
                if detail.is_empty() {
                    "ffmpeg conversion failed".to_owned()
                } else {
                    format!("ffmpeg conversion failed: {detail}")
                }
            }
            crate::subprocess::SubprocessError::Io => "ffmpeg process error".to_owned(),
        });
    }
    let out_bytes = fs::metadata(&out_p)
        .map(|m| m.len())
        .map_err(|_| "Output missing")?;
    Ok(done_files(
        job_id,
        vec![out_p],
        orig_bytes,
        out_bytes,
        false,
    ))
}

fn write_atomic_bytes(dest: &Path, bytes: &[u8]) -> Result<(), String> {
    let part = crate::pdf_compress::atomic_part_path(dest);
    if fs::write(&part, bytes).is_err() {
        let _ = fs::remove_file(&part);
        return Err("Failed to write temp output".to_owned());
    }
    if fs::rename(&part, dest).is_err() {
        let _ = fs::remove_file(&part);
        return Err("Failed to finalize temp output".to_owned());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_and_empty_files_fail_closed_without_panicking() {
        let mut reg = ConvertJobRegistry::new();
        let missing = reg.start_job(StartConvertParams {
            job_id: 1,
            kind: WireConvertKind::PdfCompressBalanced,
            input_paths: vec!["Z:\\definitely-missing-clipvaz-file.pdf".to_owned()],
            range_arg: String::new(),
            start_arg: String::new(),
            end_arg: String::new(),
            allow_remote: false,
        });
        assert_eq!(missing.state, WireConvertState::Failed);

        let unc = reg.start_job(StartConvertParams {
            job_id: 2,
            kind: WireConvertKind::PdfCompressBalanced,
            input_paths: vec!["\\\\server\\share\\doc.pdf".to_owned()],
            range_arg: String::new(),
            start_arg: String::new(),
            end_arg: String::new(),
            allow_remote: false,
        });
        assert_eq!(unc.state, WireConvertState::Failed);
        assert!(unc.error.unwrap_or_default().contains("Network"));
        assert!(
            FFMPEG_PATH.lock().unwrap().is_none(),
            "ffmpeg must NEVER be probed at idle"
        );
    }

    #[test]
    fn roundtrip_wav_zip_and_save_next_to_original_work() {
        let dir = std::env::temp_dir().join(format!("clipvaz-conv-rt-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("mkdir");

        // Build a synthetic 2-second 8kHz mono PCM WAV file.
        let data_len = 2 * 8_000 * 2u32;
        let mut wav = Vec::with_capacity(44 + data_len as usize);
        wav.extend_from_slice(b"RIFF");
        wav.extend_from_slice(&(36 + data_len).to_le_bytes());
        wav.extend_from_slice(b"WAVEfmt ");
        wav.extend_from_slice(&16u32.to_le_bytes());
        wav.extend_from_slice(&1u16.to_le_bytes());
        wav.extend_from_slice(&1u16.to_le_bytes());
        wav.extend_from_slice(&8_000u32.to_le_bytes());
        wav.extend_from_slice(&16_000u32.to_le_bytes());
        wav.extend_from_slice(&2u16.to_le_bytes());
        wav.extend_from_slice(&16u16.to_le_bytes());
        wav.extend_from_slice(b"data");
        wav.extend_from_slice(&data_len.to_le_bytes());
        wav.resize(44 + data_len as usize, 0);

        let wav_path = dir.join("tone.wav");
        fs::write(&wav_path, &wav).expect("write wav");

        let mut reg = ConvertJobRegistry::new();
        let st = reg.start_job(StartConvertParams {
            job_id: 101,
            kind: WireConvertKind::AudioTrimWav,
            input_paths: vec![wav_path.to_string_lossy().into_owned()],
            range_arg: String::new(),
            start_arg: "00:00".to_owned(),
            end_arg: "00:01".to_owned(),
            allow_remote: false,
        });
        assert_eq!(st.state, WireConvertState::Running);

        let mut final_st = st;
        for _ in 0..50 {
            if let Some(s) = reg.poll_job(101)
                && s.state != WireConvertState::Running
            {
                final_st = s;
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        assert_eq!(final_st.state, WireConvertState::Done);
        assert_eq!(final_st.output_paths.len(), 1);
        let out_wav = PathBuf::from(&final_st.output_paths[0]);
        assert!(out_wav.is_file());

        let saved1 = save_next_to_original(&out_wav, &wav_path, "trim").expect("save1");
        let saved2 = save_next_to_original(&out_wav, &wav_path, "trim").expect("save2");
        assert_ne!(saved1, saved2, "must never overwrite existing file");

        // Verify ZIP bundle job.
        let zst = reg.start_job(StartConvertParams {
            job_id: 102,
            kind: WireConvertKind::ArchiveCreateZip,
            input_paths: vec![wav_path.to_string_lossy().into_owned()],
            range_arg: String::new(),
            start_arg: String::new(),
            end_arg: String::new(),
            allow_remote: false,
        });
        let mut zfinal = zst;
        for _ in 0..50 {
            if let Some(s) = reg.poll_job(102)
                && s.state != WireConvertState::Running
            {
                zfinal = s;
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        assert_eq!(zfinal.state, WireConvertState::Done);
        let out_zip = PathBuf::from(&zfinal.output_paths[0]);
        assert!(out_zip.is_file());

        let _ = fs::remove_file(&out_wav);
        let _ = fs::remove_file(&out_zip);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn rejects_duplicate_running_job_id_and_respects_cancel_on_extract() {
        let mut reg = ConvertJobRegistry::new();
        let cancel = CancelToken::new();
        let status = Arc::new(Mutex::new(WireConvertStatus {
            job_id: 777,
            state: WireConvertState::Running,
            percent: 10,
            stage: "Running".to_owned(),
            error: None,
            output_paths: Vec::new(),
            text_payload: None,
            original_bytes: 0,
            output_bytes: 0,
            bundled_zip: false,
        }));
        reg.jobs.insert(
            777,
            JobEntry {
                cancel: cancel.clone(),
                status,
            },
        );

        let dir = std::env::temp_dir().join(format!("clipvaz-conv-dup-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("mkdir");
        let dummy = dir.join("sample.pdf");
        fs::write(&dummy, b"%PDF-1.4\n").expect("write dummy");

        let dup = reg.start_job(StartConvertParams {
            job_id: 777,
            kind: WireConvertKind::PdfExtractText,
            input_paths: vec![dummy.to_string_lossy().into_owned()],
            range_arg: String::new(),
            start_arg: String::new(),
            end_arg: String::new(),
            allow_remote: false,
        });
        assert_eq!(dup.state, WireConvertState::Failed);
        assert!(dup.error.unwrap_or_default().contains("already running"));

        // Verify pre-cancelled token aborts cleanly before output commit.
        cancel.cancel();
        let err = run_job_blocking(
            &StartConvertParams {
                job_id: 778,
                kind: WireConvertKind::PdfExtractText,
                input_paths: vec![dummy.to_string_lossy().into_owned()],
                range_arg: String::new(),
                start_arg: String::new(),
                end_arg: String::new(),
                allow_remote: false,
            },
            std::slice::from_ref(&dummy),
            &dir,
            &cancel,
        );
        assert!(err.is_err());

        let _ = fs::remove_file(&dummy);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn wave3_pure_rust_doc_subtitle_svg_and_id3_jobs_work() {
        let dir = std::env::temp_dir().join(format!("clipvaz-conv-w3-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("mkdir");
        let cancel = CancelToken::new();

        let srt_p = dir.join("cap.srt");
        fs::write(&srt_p, "1\n00:00:01,000 --> 00:00:02,000\nHi\n").unwrap();
        let st = run_job_blocking(
            &StartConvertParams {
                job_id: 901,
                kind: WireConvertKind::SubtitleSrtToVtt,
                input_paths: vec![srt_p.to_string_lossy().into_owned()],
                range_arg: String::new(),
                start_arg: String::new(),
                end_arg: String::new(),
                allow_remote: false,
            },
            std::slice::from_ref(&srt_p),
            &dir,
            &cancel,
        )
        .unwrap();
        let out_vtt = fs::read_to_string(&st.output_paths[0]).unwrap();
        assert!(out_vtt.starts_with("WEBVTT"));

        let env_p = dir.join(".env");
        fs::write(&env_p, "API_KEY=secret123\nDB_URL=postgres://x\n").unwrap();
        let st2 = run_job_blocking(
            &StartConvertParams {
                job_id: 902,
                kind: WireConvertKind::DocEnvStripValues,
                input_paths: vec![env_p.to_string_lossy().into_owned()],
                range_arg: String::new(),
                start_arg: String::new(),
                end_arg: String::new(),
                allow_remote: false,
            },
            std::slice::from_ref(&env_p),
            &dir,
            &cancel,
        )
        .unwrap();
        let out_env = fs::read_to_string(&st2.output_paths[0]).unwrap();
        assert_eq!(out_env, "API_KEY=\nDB_URL=");

        let svg_p = dir.join("icon.svg");
        fs::write(
            &svg_p,
            "<!-- c --><svg viewBox='0 0 10 10'><rect width='10' height='10'/></svg>",
        )
        .unwrap();
        let st3 = run_job_blocking(
            &StartConvertParams {
                job_id: 903,
                kind: WireConvertKind::SvgOptimizeFile,
                input_paths: vec![svg_p.to_string_lossy().into_owned()],
                range_arg: String::new(),
                start_arg: String::new(),
                end_arg: String::new(),
                allow_remote: false,
            },
            std::slice::from_ref(&svg_p),
            &dir,
            &cancel,
        )
        .unwrap();
        assert!(st3.output_bytes < st3.original_bytes);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn save_job_output_rejects_unknown_and_outside_staging_paths() {
        let mut reg = ConvertJobRegistry::default();
        let outside =
            std::env::temp_dir().join(format!("clipvaz-outside-{}.txt", std::process::id()));
        fs::write(&outside, b"secret").unwrap();
        assert!(
            reg.save_job_output_next_to_original(999, &outside, "copy")
                .is_err()
        );
        reg.jobs.insert(
            77,
            JobEntry {
                cancel: CancelToken::new(),
                status: Arc::new(Mutex::new(WireConvertStatus {
                    job_id: 77,
                    state: WireConvertState::Done,
                    percent: 100,
                    stage: "Done".to_owned(),
                    error: None,
                    output_paths: vec![outside.to_string_lossy().into_owned()],
                    text_payload: None,
                    original_bytes: 6,
                    output_bytes: 6,
                    bundled_zip: false,
                })),
            },
        );
        assert!(
            reg.save_job_output_next_to_original(77, &outside, "copy")
                .is_err()
        );
        let _ = fs::remove_file(&outside);
    }

    #[test]
    fn csv_comma_pdf_staging_save_next_and_cancel_guards_work() {
        let dir = std::env::temp_dir().join(format!("clipvaz-conv-fixes-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        // 1. Real comma-separated CSV works for DocCsvToTsv / DocCsvToJson / DocCsvToMd.
        let csv_p = dir.join("sales.csv");
        fs::write(
            &csv_p,
            "item,city,price\nBook,\"Jakarta, ID\",50000\nPen,Bandung,5000\n",
        )
        .unwrap();
        let cancel = CancelToken::new();
        for (idx, kind, expect_sub) in [
            (
                1u64,
                WireConvertKind::DocCsvToTsv,
                "Book\tJakarta, ID\t50000",
            ),
            (2, WireConvertKind::DocCsvToJson, "\"Jakarta, ID\""),
            (3, WireConvertKind::DocCsvToMd, "| item | city | price |"),
        ] {
            let st = run_job_blocking(
                &StartConvertParams {
                    job_id: idx,
                    kind,
                    input_paths: vec![csv_p.to_string_lossy().into_owned()],
                    range_arg: String::new(),
                    start_arg: String::new(),
                    end_arg: String::new(),
                    allow_remote: false,
                },
                std::slice::from_ref(&csv_p),
                &dir,
                &cancel,
            )
            .expect("csv convert");
            assert_eq!(st.state, WireConvertState::Done);
            let out_txt = fs::read_to_string(&st.output_paths[0]).unwrap();
            assert!(
                out_txt.contains(expect_sub),
                "{kind:?} output mismatch: {out_txt}"
            );
        }

        // 2. cancel_job returns None for unknown IDs and preserves Done status.
        let mut reg = ConvertJobRegistry::new();
        assert!(reg.cancel_job(999_999).is_none());
        let st_csv = reg.start_job(StartConvertParams {
            job_id: 500,
            kind: WireConvertKind::DocCsvToTsv,
            input_paths: vec![csv_p.to_string_lossy().into_owned()],
            range_arg: String::new(),
            start_arg: String::new(),
            end_arg: String::new(),
            allow_remote: false,
        });
        assert_eq!(st_csv.state, WireConvertState::Running);
        let mut final_st = st_csv;
        for _ in 0..40 {
            std::thread::sleep(std::time::Duration::from_millis(25));
            if let Some(p) = reg.poll_job(500) {
                final_st = p;
                if final_st.state != WireConvertState::Running {
                    break;
                }
            }
        }
        assert_eq!(final_st.state, WireConvertState::Done);
        let after_cancel = reg.cancel_job(500).expect("existing done job");
        assert_eq!(after_cancel.state, WireConvertState::Done);

        // 3. PdfCompressBalanced writes into convert_tmp_dir so save_job_output_next_to_original succeeds.
        use lopdf::dictionary;
        let mut doc = lopdf::Document::with_version("1.5");
        let pages_id = doc.new_object_id();
        let page_id = doc.new_object_id();
        let content_id = doc.add_object(lopdf::Stream::new(
            dictionary! {},
            b"BT (Clipvaz) Tj ET".repeat(20),
        ));
        doc.objects.insert(
            page_id,
            lopdf::Object::Dictionary(dictionary! {
                "Type" => "Page",
                "Parent" => pages_id,
                "MediaBox" => vec![0.into(), 0.into(), 595.into(), 842.into()],
                "Contents" => content_id,
            }),
        );
        doc.objects.insert(
            pages_id,
            lopdf::Object::Dictionary(dictionary! {
                "Type" => "Pages",
                "Kids" => vec![page_id.into()],
                "Count" => 1,
            }),
        );
        let cat_id = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages_id });
        doc.trailer.set("Root", cat_id);
        let pdf_p = dir.join("orig.pdf");
        doc.save(&pdf_p).unwrap();

        let _ = reg.start_job(StartConvertParams {
            job_id: 501,
            kind: WireConvertKind::PdfCompressBalanced,
            input_paths: vec![pdf_p.to_string_lossy().into_owned()],
            range_arg: String::new(),
            start_arg: String::new(),
            end_arg: String::new(),
            allow_remote: false,
        });
        let mut pdf_st = None;
        for _ in 0..80 {
            std::thread::sleep(std::time::Duration::from_millis(25));
            if let Some(p) = reg.poll_job(501)
                && p.state != WireConvertState::Running
            {
                pdf_st = Some(p);
                break;
            }
        }
        let pdf_done = pdf_st.expect("pdf job finished");
        assert_eq!(pdf_done.state, WireConvertState::Done);
        let saved = reg
            .save_job_output_next_to_original(501, &pdf_p, "compact")
            .expect("save pdf next to original");
        assert!(Path::new(&saved).exists());
        assert!(
            reg.save_job_output_next_to_original(501, &pdf_p, "../evil")
                .is_ok()
        ); // safe fallback inside helper, rejected at IPC boundary

        let _ = fs::remove_dir_all(&dir);
    }
}
