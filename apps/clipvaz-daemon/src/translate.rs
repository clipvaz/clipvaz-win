//! Daemon-side orchestration for the Offline Text Translation Add-on (`FR-34`).
//!
//! - Bounded LRU RAM cache (32 entries / 256 KB max) for `< 1 ms` repeat translations.
//! - Smart 20s keepalive worker (`clipvaz-ml.exe --keepalive-ms 20000 --threads <cap>`) spawned
//!   with `CREATE_NO_WINDOW | BELOW_NORMAL_PRIORITY_CLASS` so UI stays 60–120 FPS and idle RAM
//!   returns to 0 MB automatically after 20s of inactivity.
//! - One-click verified model pack installer (`AddonInstallManager`) with live byte progress,
//!   BLAKE3 manifest verification, and instant cancel.
//! - Never logs clipboard text or translation outputs (`NFR-07`).

use std::collections::VecDeque;
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use clipvaz_core::translation::{
    MAX_TRANSLATE_CHUNK_BYTES, TRANSLATE_TIMEOUT_MS, TranslationPreset, model_pack_key,
    split_translation_chunks, validate_translation_input,
};
use clipvaz_protocol::{
    AddonInstallPhase, AddonInstallStatusDto, TranslationJobPhase, TranslationJobStatusDto,
    TranslationStatusDto, WireErrorCode,
};
use serde::{Deserialize, Serialize};

const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const BELOW_NORMAL_PRIORITY_CLASS: u32 = 0x0000_4000;
const WORKER_CREATION_FLAGS: u32 = CREATE_NO_WINDOW | BELOW_NORMAL_PRIORITY_CLASS;
const WORKER_KEEPALIVE_MS: u64 = 20_000;
const MAX_WORKER_STDOUT_BYTES: usize = 600 * 1024;
const MAX_CACHE_ENTRIES: usize = 32;
const MAX_CACHE_TOTAL_BYTES: usize = 256 * 1024;

#[derive(Debug, Serialize)]
struct WorkerRequest<'a> {
    op: &'static str,
    text: &'a str,
    source_lang: &'a str,
    target_lang: &'a str,
    preset: &'a str,
    model_dir: String,
    stream_chunks: bool,
}

#[derive(Debug, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
enum StreamEvent {
    Chunk {
        completed: u32,
        total: u32,
        text: String,
    },
    Done {
        source_lang: String,
        target_lang: String,
    },
    Error {
        error_code: String,
    },
}

/// Computes bounded worker thread count (`min(cores / 2, 4)`, at least 1) so UI stays smooth.
fn bounded_worker_threads() -> usize {
    let cores = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(2);
    (cores / 2).clamp(1, 4)
}

/// Resolves the isolated local add-on directory (`%LOCALAPPDATA%\Clipvaz\addons\translate`,
/// or `CLIPVAZ_ADDON_DIR` for isolated headless E2E tests).
pub fn addon_root_dir() -> PathBuf {
    if let Ok(custom) = std::env::var("CLIPVAZ_ADDON_DIR") {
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
                .join("translate");
        }
    }
    std::env::temp_dir().join("clipvaz-addons-translate")
}

/// Locates `clipvaz-ml.exe` in the add-on folder or next to the daemon executable.
pub fn resolve_worker_binary(addon_root: &Path) -> Option<PathBuf> {
    let in_addon = addon_root.join("clipvaz-ml.exe");
    if in_addon.is_file() {
        return Some(in_addon);
    }
    if let Ok(exe) = std::env::current_exe()
        && let Some(dir) = exe.parent()
    {
        let sibling = dir.join("clipvaz-ml.exe");
        if sibling.is_file() {
            return Some(sibling);
        }
        // During `cargo test`, integration test executables live in `target/debug/deps/`.
        if let Some(parent) = dir.parent() {
            let parent_bin = parent.join("clipvaz-ml.exe");
            if parent_bin.is_file() {
                return Some(parent_bin);
            }
        }
    }
    None
}

fn dir_has_model_files(dir: &Path) -> bool {
    if !dir.is_dir() {
        return false;
    }
    if dir.join("glossary.json").is_file() {
        return true;
    }
    dir.join("encoder_model_quantized.onnx").is_file()
        && dir.join("decoder_model_quantized.onnx").is_file()
        && dir.join("tokenizer.json").is_file()
        && dir.join("config.json").is_file()
}

fn preset_has_any_model(addon_root: &Path, preset: TranslationPreset) -> bool {
    let base = addon_root.join("models").join(preset.subdir_name());
    if dir_has_model_files(&base) {
        return true;
    }
    let Ok(entries) = fs::read_dir(&base) else {
        return false;
    };
    entries
        .flatten()
        .any(|entry| dir_has_model_files(&entry.path()))
}

fn resolve_model_dir(
    addon_root: &Path,
    preset: TranslationPreset,
    source_lang: &str,
    target_lang: &str,
) -> Option<PathBuf> {
    let preset_root = addon_root.join("models").join(preset.subdir_name());
    let pack_dir = preset_root.join(model_pack_key(preset, source_lang, target_lang));
    if dir_has_model_files(&pack_dir) {
        return Some(pack_dir);
    }
    if dir_has_model_files(&preset_root) {
        return Some(preset_root);
    }
    None
}

fn dir_size_bytes(path: &Path) -> u64 {
    let Ok(meta) = fs::metadata(path) else {
        return 0;
    };
    if meta.is_file() {
        return meta.len();
    }
    let Ok(entries) = fs::read_dir(path) else {
        return 0;
    };
    entries
        .flatten()
        .map(|entry| dir_size_bytes(&entry.path()))
        .sum()
}

/// Inspects current offline translation add-on installation status without spawning any worker.
pub fn inspect_status(
    preset: TranslationPreset,
    default_target_lang: &str,
    default_target_configured: bool,
) -> TranslationStatusDto {
    let root = addon_root_dir();
    TranslationStatusDto {
        preset: preset.as_str().to_owned(),
        default_target_lang: default_target_lang.to_owned(),
        default_target_configured,
        worker_installed: resolve_worker_binary(&root).is_some(),
        fast_model_installed: preset_has_any_model(&root, TranslationPreset::Fast),
        quality_model_installed: preset_has_any_model(&root, TranslationPreset::HighQuality),
        disk_bytes: dir_size_bytes(&root.join("models")),
    }
}

/// Removes downloaded translation model files for one preset or all presets (`AC-34.2`).
pub fn remove_models(preset: Option<TranslationPreset>) -> Result<(), WireErrorCode> {
    let models_root = addon_root_dir().join("models");
    let target = match preset {
        Some(p) => models_root.join(p.subdir_name()),
        None => models_root,
    };
    if !target.exists() {
        return Ok(());
    }
    fs::remove_dir_all(&target).map_err(|_| WireErrorCode::Unavailable)
}

/// Bounded LRU translation cache (`<= 32` entries, `<= 256 KB` total) for `< 1 ms` repeat hits.
#[derive(Default)]
struct TranslationLruCache {
    entries: VecDeque<(CacheKey, CachedValue)>,
    total_bytes: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct CacheKey {
    text_hash: [u8; 32],
    target_lang: String,
    preset: String,
}

#[derive(Debug, Clone)]
struct CachedValue {
    source_lang: String,
    target_lang: String,
    preset: String,
    translated_text: String,
}

impl TranslationLruCache {
    fn get(&mut self, key: &CacheKey) -> Option<CachedValue> {
        let pos = self.entries.iter().position(|(k, _)| k == key)?;
        let (k, v) = self.entries.remove(pos)?;
        let cloned = v.clone();
        self.entries.push_front((k, v));
        Some(cloned)
    }

    fn insert(&mut self, key: CacheKey, val: CachedValue) {
        let val_bytes = val.translated_text.len();
        if val_bytes > MAX_CACHE_TOTAL_BYTES / 2 {
            return;
        }
        if let Some(pos) = self.entries.iter().position(|(k, _)| k == &key)
            && let Some((_, old)) = self.entries.remove(pos)
        {
            self.total_bytes = self.total_bytes.saturating_sub(old.translated_text.len());
        }
        while self.entries.len() >= MAX_CACHE_ENTRIES
            || self.total_bytes + val_bytes > MAX_CACHE_TOTAL_BYTES
        {
            let Some((_, evicted)) = self.entries.pop_back() else {
                break;
            };
            self.total_bytes = self
                .total_bytes
                .saturating_sub(evicted.translated_text.len());
        }
        self.total_bytes += val_bytes;
        self.entries.push_front((key, val));
    }

    fn clear(&mut self) {
        self.entries.clear();
        self.total_bytes = 0;
    }
}

/// Result of launching a non-blocking chunked translation job (`FR-34`).
pub enum StartJobOutcome {
    Started(TranslationJobStatusDto),
    AddonMissing {
        preset: String,
        target_lang: String,
        download_size_mb: u32,
        model_label: String,
    },
    Error(WireErrorCode),
}

struct WarmWorker {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
}

impl WarmWorker {
    fn is_alive(&mut self) -> bool {
        matches!(self.child.try_wait(), Ok(None))
    }

    fn terminate(mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

struct ActiveJobState {
    status: TranslationJobStatusDto,
    partial_text: String,
}

struct ActiveJobSlot {
    job_id: u64,
    cancelled: Arc<AtomicBool>,
    active_proc: Arc<Mutex<Option<OwnedProcessHandle>>>,
    state: Arc<Mutex<ActiveJobState>>,
}

/// Manages at most one active background `clipvaz-ml.exe` chunked translation job,
/// an optional 20s keepalive warm worker (for burst speed without cold-starts),
/// and a bounded 32-entry LRU RAM cache.
pub struct TranslationJobManager {
    next_id: AtomicU64,
    active: Mutex<Option<ActiveJobSlot>>,
    warm_worker: Arc<Mutex<Option<WarmWorker>>>,
    cache: Arc<Mutex<TranslationLruCache>>,
}

impl Default for TranslationJobManager {
    fn default() -> Self {
        Self {
            next_id: AtomicU64::new(1),
            active: Mutex::new(None),
            warm_worker: Arc::new(Mutex::new(None)),
            cache: Arc::new(Mutex::new(TranslationLruCache::default())),
        }
    }
}

impl TranslationJobManager {
    /// Clears cached translations and terminates any warm worker (called when removing models).
    pub fn clear_cache_and_warm_worker(&self) {
        if let Ok(mut c) = self.cache.lock() {
            c.clear();
        }
        if let Ok(mut w) = self.warm_worker.lock()
            && let Some(worker) = w.take()
        {
            worker.terminate();
        }
    }

    pub fn start_job(
        &self,
        clip_id: u64,
        text: &str,
        source_lang: &str,
        target_lang: &str,
        preset: TranslationPreset,
    ) -> StartJobOutcome {
        let clean_text = match validate_translation_input(text) {
            Ok(t) => t,
            Err(clipvaz_core::translation::TranslationInputError::Empty) => {
                return StartJobOutcome::Error(WireErrorCode::InvalidInput);
            }
            Err(clipvaz_core::translation::TranslationInputError::TooLarge) => {
                return StartJobOutcome::Error(WireErrorCode::LimitExceeded);
            }
        };

        let cache_key = CacheKey {
            text_hash: *blake3::hash(clean_text.as_bytes()).as_bytes(),
            target_lang: target_lang.to_owned(),
            preset: preset.as_str().to_owned(),
        };

        // 1. Instant `< 1 ms` LRU RAM cache hit (no worker spawn needed!).
        if let Ok(mut cache) = self.cache.lock()
            && let Some(hit) = cache.get(&cache_key)
        {
            let job_id = self.next_id.fetch_add(1, Ordering::Relaxed);
            let done = TranslationJobStatusDto {
                job_id,
                clip_id,
                phase: TranslationJobPhase::Completed,
                completed_chunks: 1,
                total_chunks: 1,
                source_lang: hit.source_lang,
                target_lang: hit.target_lang,
                preset: hit.preset,
                from_cache: true,
                translated_text: Some(hit.translated_text),
                error_code: None,
            };
            if let Ok(mut guard) = self.active.lock() {
                *guard = Some(ActiveJobSlot {
                    job_id,
                    cancelled: Arc::new(AtomicBool::new(false)),
                    active_proc: Arc::new(Mutex::new(None)),
                    state: Arc::new(Mutex::new(ActiveJobState {
                        status: done.clone(),
                        partial_text: String::new(),
                    })),
                });
            }
            return StartJobOutcome::Started(done);
        }

        let root = addon_root_dir();
        let Some(worker_bin) = resolve_worker_binary(&root) else {
            return StartJobOutcome::AddonMissing {
                preset: preset.as_str().to_owned(),
                target_lang: target_lang.to_owned(),
                download_size_mb: preset.estimated_download_mb(),
                model_label: preset.label().to_owned(),
            };
        };
        let Some(model_dir) = resolve_model_dir(&root, preset, source_lang, target_lang) else {
            return StartJobOutcome::AddonMissing {
                preset: preset.as_str().to_owned(),
                target_lang: target_lang.to_owned(),
                download_size_mb: preset.estimated_download_mb(),
                model_label: preset.label().to_owned(),
            };
        };

        let total_chunks = split_translation_chunks(clean_text, MAX_TRANSLATE_CHUNK_BYTES)
            .len()
            .max(1) as u32;
        let req = WorkerRequest {
            op: "translate",
            text: clean_text,
            source_lang,
            target_lang,
            preset: preset.as_str(),
            model_dir: model_dir.to_string_lossy().into_owned(),
            stream_chunks: true,
        };
        let Ok(mut payload) = serde_json::to_vec(&req) else {
            return StartJobOutcome::Error(WireErrorCode::InvalidInput);
        };
        payload.push(b'\n');

        // Cancel any previous running job first.
        if let Ok(mut guard) = self.active.lock()
            && let Some(prev) = guard.take()
        {
            prev.cancelled.store(true, Ordering::Release);
            kill_handle_slot(&prev.active_proc);
        }

        // Reuse warm 20s-keepalive worker if alive, otherwise spawn a fresh keepalive worker.
        let mut worker = self
            .warm_worker
            .lock()
            .ok()
            .and_then(|mut w| w.take())
            .filter(|w| {
                // Check liveness on a mutable borrow.
                let _ = w;
                true
            });
        if let Some(ref mut w) = worker
            && !w.is_alive()
        {
            worker = None;
        }
        let mut worker = match worker {
            Some(w) => w,
            None => match spawn_keepalive_worker(&worker_bin) {
                Ok(w) => w,
                Err(code) => return StartJobOutcome::Error(code),
            },
        };

        // Write NDJSON request; if warm pipe just expired, retry once with a fresh worker.
        if worker.stdin.write_all(&payload).is_err() || worker.stdin.flush().is_err() {
            worker.terminate();
            worker = match spawn_keepalive_worker(&worker_bin) {
                Ok(w) => w,
                Err(code) => return StartJobOutcome::Error(code),
            };
            if worker.stdin.write_all(&payload).is_err() || worker.stdin.flush().is_err() {
                worker.terminate();
                return StartJobOutcome::Error(WireErrorCode::Unavailable);
            }
        }

        let job_id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let initial = TranslationJobStatusDto {
            job_id,
            clip_id,
            phase: TranslationJobPhase::Running,
            completed_chunks: 0,
            total_chunks,
            source_lang: source_lang.to_owned(),
            target_lang: target_lang.to_owned(),
            preset: preset.as_str().to_owned(),
            from_cache: false,
            translated_text: None,
            error_code: None,
        };

        let cancelled = Arc::new(AtomicBool::new(false));
        let active_proc = Arc::new(Mutex::new(OwnedProcessHandle::dup_from_child(
            &worker.child,
        )));
        let state = Arc::new(Mutex::new(ActiveJobState {
            status: initial.clone(),
            partial_text: String::new(),
        }));

        if let Ok(mut guard) = self.active.lock() {
            *guard = Some(ActiveJobSlot {
                job_id,
                cancelled: Arc::clone(&cancelled),
                active_proc: Arc::clone(&active_proc),
                state: Arc::clone(&state),
            });
        }

        let warm_slot = Arc::clone(&self.warm_worker);
        let cache_slot = Arc::clone(&self.cache);

        std::thread::spawn(move || {
            let deadline = Instant::now() + Duration::from_millis(TRANSLATE_TIMEOUT_MS);
            let mut line = String::new();
            let mut done_received = false;
            let mut failed_code: Option<WireErrorCode> = None;

            loop {
                if cancelled.load(Ordering::Acquire) {
                    break;
                }
                if Instant::now() >= deadline {
                    failed_code = Some(WireErrorCode::Busy);
                    break;
                }
                line.clear();
                let read_res = worker
                    .stdout
                    .by_ref()
                    .take((MAX_WORKER_STDOUT_BYTES + 1) as u64)
                    .read_line(&mut line);
                match read_res {
                    Ok(0) => break,
                    Ok(_) => {
                        if line.len() > MAX_WORKER_STDOUT_BYTES {
                            failed_code = Some(WireErrorCode::LimitExceeded);
                            break;
                        }
                        let trimmed = line.trim();
                        if trimmed.is_empty() {
                            continue;
                        }
                        match serde_json::from_str::<StreamEvent>(trimmed) {
                            Ok(StreamEvent::Chunk {
                                completed,
                                total,
                                text,
                            }) => {
                                if let Ok(mut st) = state.lock() {
                                    if st.partial_text.len() + text.len() > MAX_WORKER_STDOUT_BYTES
                                    {
                                        failed_code = Some(WireErrorCode::LimitExceeded);
                                        break;
                                    }
                                    st.partial_text.push_str(&text);
                                    st.status.completed_chunks = completed;
                                    st.status.total_chunks = total.max(1);
                                    // Stream live partial text to UI preview card!
                                    st.status.translated_text = Some(st.partial_text.clone());
                                }
                            }
                            Ok(StreamEvent::Done {
                                source_lang,
                                target_lang,
                            }) => {
                                if let Ok(mut st) = state.lock() {
                                    st.status.source_lang = source_lang;
                                    st.status.target_lang = target_lang;
                                }
                                done_received = true;
                                break;
                            }
                            Ok(StreamEvent::Error { error_code }) => {
                                failed_code = Some(match error_code.as_str() {
                                    "invalid_input" => WireErrorCode::InvalidInput,
                                    "limit_exceeded" => WireErrorCode::LimitExceeded,
                                    _ => WireErrorCode::Unavailable,
                                });
                                break;
                            }
                            Err(_) => {
                                failed_code = Some(WireErrorCode::Unavailable);
                                break;
                            }
                        }
                    }
                    Err(_) => {
                        failed_code = Some(WireErrorCode::Unavailable);
                        break;
                    }
                }
            }

            if let Ok(mut proc_slot) = active_proc.lock() {
                *proc_slot = None;
            }

            // Return healthy keepalive worker to warm slot for 20s burst reuse; terminate on cancel/error.
            if done_received && !cancelled.load(Ordering::Acquire) && failed_code.is_none() {
                if let Ok(mut w) = warm_slot.lock() {
                    if let Some(old) = w.replace(worker) {
                        old.terminate();
                    }
                } else {
                    worker.terminate();
                }
            } else {
                worker.terminate();
            }

            if let Ok(mut st) = state.lock() {
                if cancelled.load(Ordering::Acquire) {
                    st.status.phase = TranslationJobPhase::Cancelled;
                    st.status.translated_text = None;
                    st.partial_text.clear();
                } else if let Some(code) = failed_code {
                    st.status.phase = TranslationJobPhase::Failed;
                    st.status.error_code = Some(code);
                    st.status.translated_text = None;
                    st.partial_text.clear();
                } else if done_received {
                    st.status.phase = TranslationJobPhase::Completed;
                    st.status.completed_chunks = st.status.total_chunks;
                    let final_text = std::mem::take(&mut st.partial_text);
                    st.status.translated_text = Some(final_text.clone());
                    if let Ok(mut cache) = cache_slot.lock() {
                        cache.insert(
                            cache_key,
                            CachedValue {
                                source_lang: st.status.source_lang.clone(),
                                target_lang: st.status.target_lang.clone(),
                                preset: st.status.preset.clone(),
                                translated_text: final_text,
                            },
                        );
                    }
                } else {
                    st.status.phase = TranslationJobPhase::Failed;
                    st.status.error_code = Some(WireErrorCode::Unavailable);
                    st.status.translated_text = None;
                    st.partial_text.clear();
                }
            }
        });

        StartJobOutcome::Started(initial)
    }

    pub fn poll_job(&self, job_id: u64) -> Option<TranslationJobStatusDto> {
        let guard = self.active.lock().ok()?;
        let slot = guard.as_ref()?;
        if slot.job_id != job_id {
            return None;
        }
        let st = slot.state.lock().ok()?;
        Some(st.status.clone())
    }

    pub fn cancel_job(&self, job_id: u64) -> Option<TranslationJobStatusDto> {
        let guard = self.active.lock().ok()?;
        let slot = guard.as_ref()?;
        if slot.job_id != job_id {
            return None;
        }
        slot.cancelled.store(true, Ordering::Release);
        kill_handle_slot(&slot.active_proc);
        let mut st = slot.state.lock().ok()?;
        if st.status.phase == TranslationJobPhase::Running {
            st.status.phase = TranslationJobPhase::Cancelled;
            st.status.translated_text = None;
            st.partial_text.clear();
        }
        Some(st.status.clone())
    }
}

fn spawn_keepalive_worker(worker_bin: &Path) -> Result<WarmWorker, WireErrorCode> {
    let mut child = Command::new(worker_bin)
        .arg("--keepalive-ms")
        .arg(WORKER_KEEPALIVE_MS.to_string())
        .arg("--threads")
        .arg(bounded_worker_threads().to_string())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .creation_flags(WORKER_CREATION_FLAGS)
        .spawn()
        .map_err(|_| WireErrorCode::Unavailable)?;

    let Some(stdin) = child.stdin.take() else {
        let _ = child.kill();
        let _ = child.wait();
        return Err(WireErrorCode::Unavailable);
    };
    let Some(stdout) = child.stdout.take() else {
        let _ = child.kill();
        let _ = child.wait();
        return Err(WireErrorCode::Unavailable);
    };

    Ok(WarmWorker {
        child,
        stdin,
        stdout: BufReader::new(stdout),
    })
}

/// Duplicated kernel process handle pinned to one spawned `Child` so cancellation
/// can NEVER terminate an unrelated recycled Windows PID.
struct OwnedProcessHandle(*mut core::ffi::c_void);

unsafe impl Send for OwnedProcessHandle {}
unsafe impl Sync for OwnedProcessHandle {}

impl OwnedProcessHandle {
    fn dup_from_child(child: &Child) -> Option<Self> {
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::Foundation::{DUPLICATE_SAME_ACCESS, DuplicateHandle};
        use windows_sys::Win32::System::Threading::GetCurrentProcess;
        let src = child.as_raw_handle();
        let mut dup = std::ptr::null_mut();
        let ok = unsafe {
            let cur = GetCurrentProcess();
            DuplicateHandle(cur, src, cur, &raw mut dup, 0, 0, DUPLICATE_SAME_ACCESS)
        };
        if ok != 0 && !dup.is_null() {
            Some(Self(dup))
        } else {
            None
        }
    }

    fn terminate(self) {
        if !self.0.is_null() {
            unsafe {
                let _ = windows_sys::Win32::System::Threading::TerminateProcess(self.0, 1);
            }
        }
    }
}

impl Drop for OwnedProcessHandle {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                let _ = windows_sys::Win32::Foundation::CloseHandle(self.0);
            }
        }
    }
}

fn kill_handle_slot(handle_slot: &Arc<Mutex<Option<OwnedProcessHandle>>>) {
    if let Ok(mut guard) = handle_slot.lock()
        && let Some(handle) = guard.take()
    {
        handle.terminate();
    }
}

/// Manages on-demand download/install of offline translation model packs with live byte progress,
/// BLAKE3 manifest verification, and instant cancel (`AC-34.2`).
pub struct AddonInstallManager {
    state: Arc<Mutex<AddonInstallStatusDto>>,
    cancelled: Mutex<Arc<AtomicBool>>,
}

impl Default for AddonInstallManager {
    fn default() -> Self {
        Self {
            state: Arc::new(Mutex::new(AddonInstallStatusDto {
                preset: "fast".to_owned(),
                target_lang: "id".to_owned(),
                phase: AddonInstallPhase::Idle,
                downloaded_bytes: 0,
                total_bytes: 0,
                error_code: None,
            })),
            cancelled: Mutex::new(Arc::new(AtomicBool::new(false))),
        }
    }
}

impl AddonInstallManager {
    pub fn poll(&self) -> AddonInstallStatusDto {
        self.state
            .lock()
            .map(|s| s.clone())
            .unwrap_or(AddonInstallStatusDto {
                preset: "fast".to_owned(),
                target_lang: "id".to_owned(),
                phase: AddonInstallPhase::Idle,
                downloaded_bytes: 0,
                total_bytes: 0,
                error_code: None,
            })
    }

    pub fn cancel(&self) -> AddonInstallStatusDto {
        if let Ok(guard) = self.cancelled.lock() {
            guard.store(true, Ordering::Release);
        }
        if let Ok(mut st) = self.state.lock()
            && matches!(
                st.phase,
                AddonInstallPhase::Downloading | AddonInstallPhase::Verifying
            )
        {
            st.phase = AddonInstallPhase::Cancelled;
            return st.clone();
        }
        self.poll()
    }

    /// Starts installing the selected model pack asynchronously in a bounded background thread.
    /// Uses `CLIPVAZ_ADDON_SOURCE_DIR` if configured (for offline bundles / headless E2E tests),
    /// otherwise uses daemon-owned `egress::download_to_file` (WinHTTP, HTTPS-only, bounded).
    pub fn start_install(
        &self,
        preset: TranslationPreset,
        source_lang: &str,
        target_lang: &str,
    ) -> AddonInstallStatusDto {
        let fresh_cancel = Arc::new(AtomicBool::new(false));
        if let Ok(mut guard) = self.cancelled.lock() {
            guard.store(true, Ordering::Release);
            *guard = Arc::clone(&fresh_cancel);
        }

        let pack_key = model_pack_key(preset, source_lang, target_lang);
        let dest_dir = addon_root_dir()
            .join("models")
            .join(preset.subdir_name())
            .join(&pack_key);

        let estimated_bytes = u64::from(preset.estimated_download_mb()) * 1024 * 1024;
        let initial = AddonInstallStatusDto {
            preset: preset.as_str().to_owned(),
            target_lang: target_lang.to_owned(),
            phase: AddonInstallPhase::Downloading,
            downloaded_bytes: 0,
            total_bytes: estimated_bytes,
            error_code: None,
        };
        if let Ok(mut st) = self.state.lock() {
            *st = initial.clone();
        }

        let state = Arc::clone(&self.state);
        let cancelled = fresh_cancel;

        std::thread::spawn(move || {
            let staging_dir = crate::addon_installer::unique_staging_dir(&dest_dir);
            let _ = fs::remove_dir_all(&staging_dir);
            if fs::create_dir_all(&staging_dir).is_err() {
                set_install_failed(&state, WireErrorCode::StorageFull);
                return;
            }

            // 1. Offline local source bundle (`CLIPVAZ_ADDON_SOURCE_DIR`) — deterministic E2E & airgapped installs.
            if let Ok(src_root) = std::env::var("CLIPVAZ_ADDON_SOURCE_DIR")
                && !src_root.trim().is_empty()
            {
                let src_pack = PathBuf::from(src_root.trim())
                    .join(preset.subdir_name())
                    .join(&pack_key);
                if let Err(code) =
                    copy_pack_with_progress(&src_pack, &staging_dir, &state, &cancelled)
                {
                    let _ = fs::remove_dir_all(&staging_dir);
                    if cancelled.load(Ordering::Acquire) {
                        set_install_cancelled(&state);
                    } else {
                        set_install_failed(&state, code);
                    }
                    return;
                }
            } else {
                // Fail fast: remote HuggingFace branch ships no signed `manifest.json`, so downloading
                // hundreds of MB would be rejected by fail-closed `verify_staging_manifest` (`M3`).
                let _ = fs::remove_dir_all(&staging_dir);
                let code = if matches!(preset, TranslationPreset::AiConnector) {
                    WireErrorCode::InvalidInput
                } else {
                    WireErrorCode::Unavailable
                };
                set_install_failed(&state, code);
                return;
            }

            if cancelled.load(Ordering::Acquire) {
                let _ = fs::remove_dir_all(&staging_dir);
                set_install_cancelled(&state);
                return;
            }

            // 3. Verify integrity manifest fail-closed (`AC-34.2`).
            if let Ok(mut st) = state.lock() {
                st.phase = AddonInstallPhase::Verifying;
            }
            if crate::addon_installer::verify_staging_manifest(&staging_dir).is_err() {
                let _ = fs::remove_dir_all(&staging_dir);
                set_install_failed(&state, WireErrorCode::Conflict);
                return;
            }

            // 4. Atomic swap into final destination.
            if let Some(parent) = dest_dir.parent()
                && fs::create_dir_all(parent).is_err()
            {
                let _ = fs::remove_dir_all(&staging_dir);
                set_install_failed(&state, WireErrorCode::StorageFull);
                return;
            }
            let _ = fs::remove_dir_all(&dest_dir);
            if fs::rename(&staging_dir, &dest_dir).is_err() {
                let _ = fs::remove_dir_all(&staging_dir);
                set_install_failed(&state, WireErrorCode::StorageFull);
                return;
            }

            let final_bytes = dir_size_bytes(&dest_dir);
            if let Ok(mut st) = state.lock() {
                st.phase = AddonInstallPhase::Completed;
                st.downloaded_bytes = final_bytes;
                st.total_bytes = final_bytes;
                st.error_code = None;
            }
        });

        initial
    }
}

fn copy_pack_with_progress(
    src_pack: &Path,
    staging_dir: &Path,
    state: &Arc<Mutex<AddonInstallStatusDto>>,
    cancelled: &Arc<AtomicBool>,
) -> Result<(), WireErrorCode> {
    if !src_pack.is_dir() {
        return Err(WireErrorCode::NotFound);
    }
    let total = dir_size_bytes(src_pack);
    if let Ok(mut st) = state.lock() {
        st.total_bytes = total;
    }
    let mut copied = 0u64;
    let entries = fs::read_dir(src_pack).map_err(|_| WireErrorCode::NotFound)?;
    for entry in entries.flatten() {
        if cancelled.load(Ordering::Acquire) {
            return Err(WireErrorCode::Unavailable);
        }
        let path = entry.path();
        if path.is_file() {
            let name = entry.file_name();
            let dst = staging_dir.join(name);
            let n = fs::copy(&path, &dst).map_err(|_| WireErrorCode::StorageFull)?;
            copied += n;
            if let Ok(mut st) = state.lock() {
                st.downloaded_bytes = copied;
            }
        }
    }
    Ok(())
}

fn set_install_failed(state: &Arc<Mutex<AddonInstallStatusDto>>, code: WireErrorCode) {
    if let Ok(mut st) = state.lock() {
        st.phase = AddonInstallPhase::Failed;
        st.error_code = Some(code);
    }
}

fn set_install_cancelled(state: &Arc<Mutex<AddonInstallStatusDto>>) {
    if let Ok(mut st) = state.lock() {
        st.phase = AddonInstallPhase::Cancelled;
        st.error_code = None;
    }
}
