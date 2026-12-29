//! Opt-in, rate-limited GitHub Releases auto-updater (`clipvaz/clipvaz-win`).
//!
//! Deep module owned by `DaemonState` (zero process-global `OnceLock` singletons):
//! - External effects (clock, instance-scoped staging root, WinHTTP egress, disk preflight,
//!   SHA-256, PE check, `tar.exe` extraction, PowerShell spawn, tray notification) sit behind
//!   `UpdateEffects`.
//! - Enforces `attempt_id` fencing on `cancel()`, atomic claim on `apply_staged()`, consistent
//!   `store → state` lock ordering, RAII `StagingDirGuard` cleanup, and `active_staging_dir`
//!   reservation before directory creation.
//! - Re-verifies staged SHA-256/PE integrity fail-closed immediately before spawning PowerShell
//!   (note: releases are currently unsigned, so integrity relies on GitHub HTTPS TLS + SHA-256).
//! - Emits UTF-8 BOM PowerShell 5.1 scripts using `-LiteralPath` everywhere and rejecting
//!   Unicode smart-quote delimiters.

use std::collections::HashMap;
use std::fs::{self, File};
use std::io::Read;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use clipvaz_protocol::{UpdateInstallKind, UpdatePhase, UpdateStatusDto, WireErrorCode};
use serde::Deserialize;
use windows_sys::Win32::Foundation::{HANDLE, WAIT_TIMEOUT};
use windows_sys::Win32::System::Threading::WaitForSingleObject;

use crate::addon_installer::is_symlink_dir;
use crate::egress::{
    EgressError, EgressPolicy, download_to_file, egress_error_to_wire_code, fetch_bounded,
};
use crate::os_artifacts::{
    dir_disk_bytes_recursive, extract_zip_entries, has_enough_disk_space, is_safe_archive_entry,
    is_safe_flat_filename, list_zip_entries_bounded, system_powershell_exe, verify_file_sha256,
    verify_pe_file,
};
use crate::storage::Store;

/// Startup delay before automatic opt-in update check (2 minutes).
pub const UPDATE_CHECK_STARTUP_DELAY_MS: u64 = 120_000;
/// Minimum interval between automatic background checks (24 hours).
pub const UPDATE_CHECK_INTERVAL_MS: i64 = 24 * 60 * 60 * 1000;
/// Hourly wake interval for the background auto-check scheduler.
const AUTO_CHECK_POLL_MS: u32 = 60 * 60 * 1000;

const CURRENT_VERSION: &str = env!("CARGO_PKG_VERSION");
const RELEASES_API_URL: &str = "https://api.github.com/repos/clipvaz/clipvaz-win/releases/latest";
const RELEASES_HTML_PREFIX: &str = "https://github.com/clipvaz/clipvaz-win/";
const RELEASES_DOWNLOAD_PREFIX: &str = "https://github.com/clipvaz/clipvaz-win/releases/download/";
const SHA256SUMS_NAME: &str = "SHA256SUMS.txt";
const DAEMON_EXE_NAME: &str = "clipvaz-daemon.exe";
const UI_EXE_NAME: &str = "clipvaz-ui.exe";
const LAST_ERROR_FILE_NAME: &str = "last-update-error.txt";

const MAX_RELEASE_JSON_BYTES: u64 = 256 * 1024;
const MAX_SHA256SUMS_BYTES: u64 = 64 * 1024;
const MAX_UPDATE_ASSET_BYTES: u64 = 128 * 1024 * 1024;
const MAX_LAST_ERROR_BYTES: usize = 512;
const MAX_TAR_LIST_BYTES: usize = 64 * 1024;
const MIN_FREE_DISK_BYTES: u64 = 64 * 1024 * 1024;
const DEFAULT_FREE_DISK_BYTES: u64 = 256 * 1024 * 1024;

const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const DETACHED_PROCESS: u32 = 0x0000_0008;
const UTF8_BOM: &[u8] = &[0xEF, 0xBB, 0xBF];

/// Internal seam separating update orchestration from OS/network/process side effects.
pub(crate) trait UpdateEffects: Send + Sync + 'static {
    fn now_ms(&self) -> i64;
    fn update_root_dir(&self, instance_key: &str) -> PathBuf;
    fn current_exe_path(&self) -> Option<PathBuf>;
    fn fetch_bytes(
        &self,
        url: &str,
        policy: &EgressPolicy,
        cancel: &AtomicBool,
    ) -> Result<Vec<u8>, EgressError>;
    fn download_file(
        &self,
        url: &str,
        dest_part: &Path,
        policy: &EgressPolicy,
        cancel: &AtomicBool,
        on_progress: &mut dyn FnMut(u64),
    ) -> Result<u64, EgressError>;
    fn has_disk_space(&self, path: &Path, required: u64) -> bool;
    fn verify_sha256(&self, path: &Path, expected_hex: &str, cancel: &AtomicBool)
    -> Result<(), ()>;
    fn verify_pe(&self, path: &Path) -> Result<(), ()>;
    fn extract_portable(
        &self,
        zip_path: &Path,
        staging_dir: &Path,
        cancel: &AtomicBool,
    ) -> Result<(PathBuf, PathBuf), ()>;
    fn spawn_script(&self, script_path: &Path) -> Result<(), ()>;
    fn on_update_available(&self);
}

/// Sanitizes an instance key for safe use as a single subdirectory name under `updates\`.
pub fn sanitize_instance_key(raw: &str) -> String {
    let clean: String = raw
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
        .take(48)
        .collect();
    if clean.is_empty() {
        "v1".to_owned()
    } else {
        clean
    }
}

/// Production Windows adapter backing `UpdateManager`.
pub(crate) struct RealUpdateEffects;

impl UpdateEffects for RealUpdateEffects {
    fn now_ms(&self) -> i64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis().min(i64::MAX as u128) as i64)
            .unwrap_or(0)
    }

    fn update_root_dir(&self, instance_key: &str) -> PathBuf {
        let base = if let Ok(local_app_data) = std::env::var("LOCALAPPDATA") {
            let trimmed = local_app_data.trim();
            if !trimmed.is_empty() {
                PathBuf::from(trimmed).join("Clipvaz").join("updates")
            } else {
                std::env::temp_dir().join("clipvaz-updates")
            }
        } else {
            std::env::temp_dir().join("clipvaz-updates")
        };
        let safe_key = sanitize_instance_key(instance_key);
        base.join(safe_key)
    }

    fn current_exe_path(&self) -> Option<PathBuf> {
        std::env::current_exe().ok()
    }

    fn fetch_bytes(
        &self,
        url: &str,
        policy: &EgressPolicy,
        cancel: &AtomicBool,
    ) -> Result<Vec<u8>, EgressError> {
        fetch_bounded(url, policy, cancel)
    }

    fn download_file(
        &self,
        url: &str,
        dest_part: &Path,
        policy: &EgressPolicy,
        cancel: &AtomicBool,
        on_progress: &mut dyn FnMut(u64),
    ) -> Result<u64, EgressError> {
        download_to_file(url, dest_part, policy, cancel, on_progress)
    }

    fn has_disk_space(&self, path: &Path, required: u64) -> bool {
        has_enough_disk_space(path, required)
    }

    fn verify_sha256(
        &self,
        path: &Path,
        expected_hex: &str,
        cancel: &AtomicBool,
    ) -> Result<(), ()> {
        verify_file_sha256(path, expected_hex, cancel)
    }

    fn verify_pe(&self, path: &Path) -> Result<(), ()> {
        verify_pe_file(path)
    }

    fn extract_portable(
        &self,
        zip_path: &Path,
        staging_dir: &Path,
        cancel: &AtomicBool,
    ) -> Result<(PathBuf, PathBuf), ()> {
        let entries = list_zip_entries_bounded(zip_path, cancel, MAX_TAR_LIST_BYTES)?;
        let (daemon_entry, ui_entry) = validate_portable_zip_listing(&entries.join("\n"))?;
        extract_zip_entries(
            zip_path,
            staging_dir,
            &[daemon_entry.as_str(), ui_entry.as_str()],
            0,
            cancel,
            Duration::from_secs(30),
        )?;
        Ok((
            staging_dir.join(DAEMON_EXE_NAME),
            staging_dir.join(UI_EXE_NAME),
        ))
    }

    fn spawn_script(&self, script_path: &Path) -> Result<(), ()> {
        let ps_exe = system_powershell_exe().ok_or(())?;
        Command::new(ps_exe)
            .args([
                "-NoProfile",
                "-NonInteractive",
                "-ExecutionPolicy",
                "Bypass",
                "-WindowStyle",
                "Hidden",
                "-File",
            ])
            .arg(script_path)
            .creation_flags(CREATE_NO_WINDOW | DETACHED_PROCESS)
            .spawn()
            .map(|_| ())
            .map_err(|_| ())
    }

    fn on_update_available(&self) {
        crate::tray::notify_update_available_event();
    }
}

/// Parsed and validated GitHub latest release metadata.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReleaseInfo {
    pub version: String,
    pub release_url: String,
    pub msi_name: Option<String>,
    pub msi_url: Option<String>,
    pub msi_size: u64,
    pub portable_zip_name: Option<String>,
    pub portable_zip_url: Option<String>,
    pub portable_zip_size: u64,
    pub checksums_url: String,
}

#[derive(Debug, Deserialize)]
struct GitHubRelease {
    tag_name: String,
    html_url: String,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    prerelease: bool,
    #[serde(default)]
    assets: Vec<GitHubAsset>,
}

#[derive(Debug, Deserialize)]
struct GitHubAsset {
    name: String,
    browser_download_url: String,
    #[serde(default)]
    size: u64,
}

#[derive(Debug, Clone)]
enum StagedArtifact {
    Msi {
        staging_dir: PathBuf,
        msi_path: PathBuf,
        msi_sha256: String,
    },
    Portable {
        staging_dir: PathBuf,
        daemon_exe: PathBuf,
        daemon_sha256: String,
        ui_exe: PathBuf,
        ui_sha256: String,
    },
}

impl StagedArtifact {
    fn staging_dir(&self) -> &Path {
        match self {
            Self::Msi { staging_dir, .. } | Self::Portable { staging_dir, .. } => staging_dir,
        }
    }
}

struct StagingDirGuard {
    dir: PathBuf,
    armed: bool,
}

impl StagingDirGuard {
    fn new(dir: PathBuf) -> Self {
        Self { dir, armed: true }
    }

    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for StagingDirGuard {
    fn drop(&mut self) {
        if self.armed && !is_symlink_dir(&self.dir) {
            let _ = fs::remove_dir_all(&self.dir);
        }
    }
}

struct UpdateState {
    phase: UpdatePhase,
    release: Option<ReleaseInfo>,
    staged: Option<StagedArtifact>,
    active_staging_dir: Option<PathBuf>,
    downloaded_bytes: u64,
    total_bytes: u64,
    error_code: Option<WireErrorCode>,
    error_message: Option<String>,
    cancel: Arc<AtomicBool>,
    attempt_id: u64,
    worker_active: bool,
    instance_key: String,
    install_kind: UpdateInstallKind,
    pending_notify_version: Option<String>,
    last_notified_version: Option<String>,
}

impl UpdateState {
    fn new(install_kind: UpdateInstallKind) -> Self {
        Self {
            phase: UpdatePhase::Idle,
            release: None,
            staged: None,
            active_staging_dir: None,
            downloaded_bytes: 0,
            total_bytes: 0,
            error_code: None,
            error_message: None,
            cancel: Arc::new(AtomicBool::new(false)),
            attempt_id: 0,
            worker_active: false,
            instance_key: "v1".to_owned(),
            install_kind,
            pending_notify_version: None,
            last_notified_version: None,
        }
    }

    fn build_snapshot(&self, auto_check_enabled: bool, last_check_ms: i64) -> UpdateStatusDto {
        UpdateStatusDto {
            phase: self.phase,
            current_version: CURRENT_VERSION.to_owned(),
            latest_version: self.release.as_ref().map(|r| r.version.clone()),
            release_url: self.release.as_ref().map(|r| r.release_url.clone()),
            install_kind: self.install_kind,
            auto_check_enabled,
            last_check_ms,
            downloaded_bytes: self.downloaded_bytes,
            total_bytes: self.total_bytes,
            error_code: self.error_code,
            error_message: self.error_message.clone(),
        }
    }
}

struct WorkerGuard<'a>(&'a UpdateManager);

impl Drop for WorkerGuard<'_> {
    fn drop(&mut self) {
        let mut st = self.0.state.lock().unwrap_or_else(|e| e.into_inner());
        st.worker_active = false;
        st.active_staging_dir = None;
    }
}

/// Instance-owned auto-updater manager living on `DaemonState`.
pub struct UpdateManager {
    state: Mutex<UpdateState>,
    effects: Arc<dyn UpdateEffects>,
}

impl UpdateManager {
    pub fn new_default() -> Arc<Self> {
        Self::with_effects(Arc::new(RealUpdateEffects), detect_install_kind_from_env())
    }

    pub(crate) fn with_effects(
        effects: Arc<dyn UpdateEffects>,
        install_kind: UpdateInstallKind,
    ) -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::new(UpdateState::new(install_kind)),
            effects,
        })
    }

    /// Records the active daemon instance key so update staging and relaunches stay isolated.
    /// Does not overwrite `install_kind` (set once at construction).
    pub fn set_instance_key(&self, instance_key: &str) {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        st.instance_key = sanitize_instance_key(instance_key);
    }

    fn root_dir(&self) -> PathBuf {
        let key = self
            .state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .instance_key
            .clone();
        self.effects.update_root_dir(&key)
    }

    /// Cleans stale staging folders for this instance and surfaces any previous rollback error.
    pub fn init_on_startup(&self) {
        let _ = self.cleanup_stale_staging_dirs(false);
        let err_path = self.root_dir().join(LAST_ERROR_FILE_NAME);
        if let Some(msg) = read_bounded_error_file(&err_path) {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            st.phase = UpdatePhase::Failed;
            st.error_code = Some(WireErrorCode::Unavailable);
            st.error_message = Some(format!("Previous update rolled back: {msg}"));
        }
    }

    /// Peeks the pending update-available notification version without consuming it.
    pub fn peek_pending_notify_version(&self) -> Option<String> {
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .pending_notify_version
            .clone()
    }

    /// Marks the pending update-available notification as delivered.
    pub fn consume_pending_notify_version(&self) {
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .pending_notify_version = None;
    }

    /// Returns a bounded snapshot of current update state paired with persisted DB settings.
    pub fn snapshot(&self, store: &Mutex<Store>) -> UpdateStatusDto {
        let (auto_enabled, last_ms) = read_store_update_settings(store).unwrap_or((false, 0));
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .build_snapshot(auto_enabled, last_ms)
    }

    /// Cleans stale `stage-*` directories for this instance, preserving active/staged dirs.
    pub fn cleanup_stale_staging_dirs(&self, keep_active: bool) -> (u64, u64) {
        let (root, keep) = {
            let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            let mut dirs = Vec::new();
            if keep_active {
                if let Some(ref p) = st.active_staging_dir {
                    dirs.push(p.clone());
                }
                if let Some(ref staged) = st.staged {
                    dirs.push(staged.staging_dir().to_path_buf());
                }
            }
            (self.effects.update_root_dir(&st.instance_key), dirs)
        };
        cleanup_stale_staging_dirs_in(&root, &keep)
    }

    /// Starts a non-blocking latest-release check against GitHub Releases.
    pub fn start_check(self: &Arc<Self>, store: Arc<Mutex<Store>>) -> UpdateStatusDto {
        let (auto_enabled, last_ms) = read_store_update_settings(&store).unwrap_or((false, 0));
        let Some((cancel, attempt_id)) = self.try_begin_check() else {
            return self
                .state
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .build_snapshot(auto_enabled, last_ms);
        };

        let mgr = Arc::clone(self);
        let spawned = thread::Builder::new()
            .name("clipvaz-update-check".to_owned())
            .spawn(move || {
                let _guard = WorkerGuard(&mgr);
                mgr.run_check_worker(attempt_id, &cancel, &store);
            });

        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if spawned.is_err() {
            reset_spawn_failure(&mut st, attempt_id);
        }
        st.build_snapshot(auto_enabled, last_ms)
    }

    fn try_begin_check(&self) -> Option<(Arc<AtomicBool>, u64)> {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if st.worker_active {
            if st.phase == UpdatePhase::Cancelled {
                st.error_message =
                    Some("Cancelling previous operation — try again shortly".to_owned());
            }
            return None;
        }
        if matches!(
            st.phase,
            UpdatePhase::Checking
                | UpdatePhase::Downloading
                | UpdatePhase::Verifying
                | UpdatePhase::Applying
        ) {
            return None;
        }
        st.attempt_id = st.attempt_id.saturating_add(1);
        st.cancel = Arc::new(AtomicBool::new(false));
        st.worker_active = true;
        st.phase = UpdatePhase::Checking;
        st.downloaded_bytes = 0;
        st.total_bytes = 0;
        st.error_code = None;
        st.error_message = None;
        Some((Arc::clone(&st.cancel), st.attempt_id))
    }

    fn run_check_worker(&self, attempt_id: u64, cancel: &AtomicBool, store: &Mutex<Store>) {
        let mut policy = EgressPolicy::preview_get(MAX_RELEASE_JSON_BYTES);
        policy.require_https = true;
        policy.truncate_on_limit = false;
        policy.max_redirects = 2;
        policy.total_timeout_ms = 10_000;

        let res = self.effects.fetch_bytes(RELEASES_API_URL, &policy, cancel);
        let checked_ms = self.effects.now_ms();

        // Always perform SQLite writes BEFORE acquiring `self.state` (consistent lock order: store -> state).
        let should_persist_ts = !cancel.load(Ordering::Acquire)
            && matches!(res, Ok(_) | Err(EgressError::HttpStatus(403 | 429)));
        if should_persist_ts {
            match store.lock() {
                Ok(mut guard) => {
                    if guard.set_last_update_check_ms(checked_ms).is_err() {
                        eprintln!("clipvaz-daemon: failed to persist update check timestamp");
                    }
                }
                Err(_) => {
                    eprintln!("clipvaz-daemon: store lock poisoned while persisting update check");
                }
            }
        }

        let should_notify = {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if st.attempt_id != attempt_id || cancel.load(Ordering::Acquire) {
                return;
            }
            match res {
                Ok(body) => match parse_release_json(&body, CURRENT_VERSION) {
                    Ok(Some(release)) => {
                        let Some((_, _, size)) = release_asset_for_kind(&release, st.install_kind)
                        else {
                            st.release = Some(release);
                            st.staged = None;
                            st.total_bytes = 0;
                            st.phase = UpdatePhase::Failed;
                            st.error_code = Some(WireErrorCode::NotFound);
                            st.error_message = Some(missing_asset_msg(st.install_kind).to_owned());
                            return;
                        };
                        let keep_staged = st
                            .release
                            .as_ref()
                            .is_some_and(|r| r.version == release.version)
                            && st.staged.is_some();
                        let ver = release.version.clone();
                        st.release = Some(release);
                        st.total_bytes = size;
                        st.phase = if keep_staged {
                            UpdatePhase::ReadyToInstall
                        } else {
                            st.staged = None;
                            UpdatePhase::Available
                        };
                        st.error_code = None;
                        st.error_message = None;
                        if !keep_staged && st.last_notified_version.as_deref() != Some(ver.as_str())
                        {
                            st.last_notified_version = Some(ver.clone());
                            st.pending_notify_version = Some(ver);
                            true
                        } else {
                            false
                        }
                    }
                    Ok(None) => {
                        st.release = None;
                        st.staged = None;
                        st.total_bytes = 0;
                        st.phase = UpdatePhase::UpToDate;
                        st.error_code = None;
                        st.error_message = None;
                        false
                    }
                    Err(()) => {
                        st.phase = UpdatePhase::Failed;
                        st.error_code = Some(WireErrorCode::InvalidInput);
                        st.error_message = Some("Invalid release metadata from GitHub".to_owned());
                        false
                    }
                },
                Err(err) => {
                    if err == EgressError::Cancelled {
                        st.phase = UpdatePhase::Cancelled;
                        st.error_code = None;
                        st.error_message = None;
                    } else {
                        st.phase = UpdatePhase::Failed;
                        st.error_code = Some(egress_error_to_wire_code(err));
                        st.error_message = Some(egress_error_message(err).to_owned());
                    }
                    false
                }
            }
        };

        if should_notify {
            self.effects.on_update_available();
        }
    }

    /// Starts a non-blocking download, SHA-256 verification, and staging of the available update.
    pub fn start_download(self: &Arc<Self>, store: &Mutex<Store>) -> UpdateStatusDto {
        let (auto_enabled, last_ms) = read_store_update_settings(store).unwrap_or((false, 0));
        let Some((release, install_kind, cancel, attempt_id)) = self.try_begin_download() else {
            return self
                .state
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .build_snapshot(auto_enabled, last_ms);
        };

        let mgr = Arc::clone(self);
        let spawned = thread::Builder::new()
            .name("clipvaz-update-dl".to_owned())
            .spawn(move || {
                let _guard = WorkerGuard(&mgr);
                mgr.run_download_worker(attempt_id, release, install_kind, &cancel);
            });

        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if spawned.is_err() {
            reset_spawn_failure(&mut st, attempt_id);
        }
        st.build_snapshot(auto_enabled, last_ms)
    }

    fn try_begin_download(&self) -> Option<(ReleaseInfo, UpdateInstallKind, Arc<AtomicBool>, u64)> {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if st.worker_active {
            if st.phase == UpdatePhase::Cancelled {
                st.error_message =
                    Some("Cancelling previous operation — try again shortly".to_owned());
            }
            return None;
        }
        if matches!(
            st.phase,
            UpdatePhase::Checking
                | UpdatePhase::Downloading
                | UpdatePhase::Verifying
                | UpdatePhase::Applying
                | UpdatePhase::ReadyToInstall
        ) {
            return None;
        }
        let release = st.release.clone()?;
        st.attempt_id = st.attempt_id.saturating_add(1);
        st.cancel = Arc::new(AtomicBool::new(false));
        st.worker_active = true;
        st.staged = None;
        st.phase = UpdatePhase::Downloading;
        st.downloaded_bytes = 0;
        st.total_bytes = release_asset_for_kind(&release, st.install_kind)
            .map(|(_, _, sz)| sz)
            .unwrap_or(0);
        st.error_code = None;
        st.error_message = None;
        Some((
            release,
            st.install_kind,
            Arc::clone(&st.cancel),
            st.attempt_id,
        ))
    }

    fn fail_download(&self, attempt_id: u64, cancel: &AtomicBool, code: WireErrorCode, msg: &str) {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if st.attempt_id != attempt_id || cancel.load(Ordering::Acquire) {
            return;
        }
        st.phase = UpdatePhase::Failed;
        st.error_code = Some(code);
        st.error_message = Some(msg.to_owned());
    }

    fn run_download_worker(
        &self,
        attempt_id: u64,
        release: ReleaseInfo,
        install_kind: UpdateInstallKind,
        cancel: &AtomicBool,
    ) {
        let Some((asset_name, asset_url, asset_size)) =
            release_asset_for_kind(&release, install_kind)
        else {
            return self.fail_download(
                attempt_id,
                cancel,
                WireErrorCode::NotFound,
                missing_asset_msg(install_kind),
            );
        };
        let asset_name = asset_name.to_owned();
        let asset_url = asset_url.to_owned();

        // Preflight disk space before creating any staging directory.
        let root = self.root_dir();
        if !self
            .effects
            .has_disk_space(&root, required_update_disk_bytes(asset_size))
        {
            return self.fail_download(
                attempt_id,
                cancel,
                WireErrorCode::StorageFull,
                "Not enough free disk space for update",
            );
        }

        // Reserve `active_staging_dir` BEFORE creating it on disk to eliminate ClearTempCache TOCTOU.
        let staging_dir = root.join(format!("stage-{attempt_id}-{}", std::process::id()));
        {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if st.attempt_id != attempt_id || cancel.load(Ordering::Acquire) {
                return;
            }
            st.active_staging_dir = Some(staging_dir.clone());
        }

        if create_staging_dir_exclusive(&root, &staging_dir).is_err() {
            return self.fail_download(
                attempt_id,
                cancel,
                WireErrorCode::Unavailable,
                "Could not create update staging folder",
            );
        }
        let mut stage_guard = StagingDirGuard::new(staging_dir.clone());

        let sums_policy = EgressPolicy::download_pack(MAX_SHA256SUMS_BYTES, 15_000);
        let sums_bytes =
            match self
                .effects
                .fetch_bytes(&release.checksums_url, &sums_policy, cancel)
            {
                Ok(b) => b,
                Err(err) => {
                    return self.fail_download(
                        attempt_id,
                        cancel,
                        egress_error_to_wire_code(err),
                        egress_error_message(err),
                    );
                }
            };
        let Ok(sums) = parse_sha256sums(&sums_bytes) else {
            return self.fail_download(
                attempt_id,
                cancel,
                WireErrorCode::InvalidInput,
                "Invalid SHA256SUMS.txt in release",
            );
        };
        let Some(expected_asset_hash) = sums.get(&asset_name).cloned() else {
            return self.fail_download(
                attempt_id,
                cancel,
                WireErrorCode::InvalidInput,
                "Release checksum missing for artifact",
            );
        };

        let part_path = staging_dir.join(format!("{asset_name}.part"));
        let final_path = staging_dir.join(&asset_name);
        let dl_policy = EgressPolicy::download_pack(MAX_UPDATE_ASSET_BYTES, 180_000);
        if let Err(err) =
            self.effects
                .download_file(&asset_url, &part_path, &dl_policy, cancel, &mut |bytes| {
                    let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
                    if st.attempt_id == attempt_id && !cancel.load(Ordering::Acquire) {
                        st.downloaded_bytes = bytes;
                    }
                })
        {
            return self.fail_download(
                attempt_id,
                cancel,
                egress_error_to_wire_code(err),
                egress_error_message(err),
            );
        }
        if cancel.load(Ordering::Acquire) {
            return;
        }
        if fs::rename(&part_path, &final_path).is_err() {
            return self.fail_download(
                attempt_id,
                cancel,
                WireErrorCode::Unavailable,
                "Could not finalize downloaded update",
            );
        }

        // Fence transition to Verifying strictly against both attempt_id and cancel flag.
        {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if st.attempt_id != attempt_id || cancel.load(Ordering::Acquire) {
                return;
            }
            st.phase = UpdatePhase::Verifying;
        }

        if self
            .effects
            .verify_sha256(&final_path, &expected_asset_hash, cancel)
            .is_err()
        {
            return self.fail_download(
                attempt_id,
                cancel,
                WireErrorCode::InvalidInput,
                "Checksum verification failed",
            );
        }

        let staged = match install_kind {
            UpdateInstallKind::Msi => StagedArtifact::Msi {
                staging_dir: staging_dir.clone(),
                msi_path: final_path,
                msi_sha256: expected_asset_hash,
            },
            UpdateInstallKind::Portable => {
                let Some(daemon_sha256) = sums.get(DAEMON_EXE_NAME).cloned() else {
                    return self.fail_download(
                        attempt_id,
                        cancel,
                        WireErrorCode::InvalidInput,
                        "Release checksum missing for daemon binary",
                    );
                };
                let Some(ui_sha256) = sums.get(UI_EXE_NAME).cloned() else {
                    return self.fail_download(
                        attempt_id,
                        cancel,
                        WireErrorCode::InvalidInput,
                        "Release checksum missing for UI binary",
                    );
                };
                match self
                    .effects
                    .extract_portable(&final_path, &staging_dir, cancel)
                {
                    Ok((daemon_exe, ui_exe)) => {
                        let ok = self.effects.verify_pe(&daemon_exe).is_ok()
                            && self.effects.verify_pe(&ui_exe).is_ok()
                            && self
                                .effects
                                .verify_sha256(&daemon_exe, &daemon_sha256, cancel)
                                .is_ok()
                            && self
                                .effects
                                .verify_sha256(&ui_exe, &ui_sha256, cancel)
                                .is_ok();
                        if !ok {
                            return self.fail_download(
                                attempt_id,
                                cancel,
                                WireErrorCode::InvalidInput,
                                "Extracted binary verification failed",
                            );
                        }
                        let _ = fs::remove_file(&final_path);
                        StagedArtifact::Portable {
                            staging_dir: staging_dir.clone(),
                            daemon_exe,
                            daemon_sha256,
                            ui_exe,
                            ui_sha256,
                        }
                    }
                    Err(()) => {
                        return self.fail_download(
                            attempt_id,
                            cancel,
                            WireErrorCode::InvalidInput,
                            "Could not extract portable update archive",
                        );
                    }
                }
            }
        };

        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if st.attempt_id != attempt_id || cancel.load(Ordering::Acquire) {
            return;
        }
        stage_guard.disarm();
        st.staged = Some(staged);
        st.phase = UpdatePhase::ReadyToInstall;
        st.error_code = None;
        st.error_message = None;
    }

    /// Cancels any active check or download and increments `attempt_id` to fence stale workers.
    pub fn cancel(&self, store: &Mutex<Store>) -> UpdateStatusDto {
        let (auto_enabled, last_ms) = read_store_update_settings(store).unwrap_or((false, 0));
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        st.cancel.store(true, Ordering::Release);
        st.attempt_id = st.attempt_id.saturating_add(1);
        if matches!(
            st.phase,
            UpdatePhase::Checking | UpdatePhase::Downloading | UpdatePhase::Verifying
        ) {
            st.phase = UpdatePhase::Cancelled;
            st.error_code = None;
            st.error_message = None;
        }
        st.build_snapshot(auto_enabled, last_ms)
    }

    /// Atomically claims `ReadyToInstall → Applying`, re-verifies staged SHA-256/PE integrity,
    /// writes a UTF-8 BOM PowerShell 5.1 script, and spawns the detached updater helper.
    pub fn apply_staged(
        &self,
        store: &Mutex<Store>,
        has_stop_event: bool,
        ui_pid: Option<u32>,
    ) -> Result<UpdateStatusDto, WireErrorCode> {
        if !has_stop_event {
            return Err(WireErrorCode::Unavailable);
        }
        let (auto_enabled, last_ms) = read_store_update_settings(store).unwrap_or((false, 0));

        // Atomic single-flight claim prevents concurrent ApplyStagedUpdate from spawning twice.
        let (staged, instance_key) = {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if st.phase != UpdatePhase::ReadyToInstall {
                return Err(WireErrorCode::Conflict);
            }
            let Some(staged) = st.staged.clone() else {
                return Err(WireErrorCode::Conflict);
            };
            st.phase = UpdatePhase::Applying;
            (staged, st.instance_key.clone())
        };

        let rollback_phase = |code: WireErrorCode, msg: Option<&str>, drop_staged: bool| {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if drop_staged {
                st.staged = None;
                st.phase = UpdatePhase::Failed;
                st.error_code = Some(code);
                st.error_message = msg.map(str::to_owned);
            } else {
                st.phase = UpdatePhase::ReadyToInstall;
            }
            Err(code)
        };

        // Re-verify staged artifacts fail-closed immediately before executing unsigned updates.
        let never_cancel = AtomicBool::new(false);
        let integrity_ok = match &staged {
            StagedArtifact::Msi {
                msi_path,
                msi_sha256,
                ..
            } => self
                .effects
                .verify_sha256(msi_path, msi_sha256, &never_cancel)
                .is_ok(),
            StagedArtifact::Portable {
                daemon_exe,
                daemon_sha256,
                ui_exe,
                ui_sha256,
                ..
            } => {
                self.effects.verify_pe(daemon_exe).is_ok()
                    && self.effects.verify_pe(ui_exe).is_ok()
                    && self
                        .effects
                        .verify_sha256(daemon_exe, daemon_sha256, &never_cancel)
                        .is_ok()
                    && self
                        .effects
                        .verify_sha256(ui_exe, ui_sha256, &never_cancel)
                        .is_ok()
            }
        };
        if !integrity_ok {
            let _ = fs::remove_dir_all(staged.staging_dir());
            return rollback_phase(
                WireErrorCode::InvalidInput,
                Some("Staged update integrity check failed"),
                true,
            );
        }

        let Some(exe_path) = self.effects.current_exe_path() else {
            return rollback_phase(WireErrorCode::Unavailable, None, false);
        };
        let Some(install_dir) = exe_path.parent() else {
            return rollback_phase(WireErrorCode::Unavailable, None, false);
        };
        let relaunch_ui = install_dir.join(UI_EXE_NAME);
        let err_log_path = self
            .effects
            .update_root_dir(&instance_key)
            .join(LAST_ERROR_FILE_NAME);
        let daemon_pid = std::process::id();

        let (script_path, script_body) = match &staged {
            StagedArtifact::Msi {
                staging_dir,
                msi_path,
                ..
            } => {
                let ctx = ApplyScriptCtx {
                    daemon_pid,
                    ui_pid,
                    staging_dir,
                    err_log_path: &err_log_path,
                    instance_key: &instance_key,
                };
                match build_apply_script_msi(&ctx, msi_path, &relaunch_ui) {
                    Ok(body) => (staging_dir.join("apply-update.ps1"), body),
                    Err(()) => return rollback_phase(WireErrorCode::InvalidInput, None, false),
                }
            }
            StagedArtifact::Portable {
                staging_dir,
                daemon_exe,
                ui_exe,
                ..
            } => {
                let ctx = ApplyScriptCtx {
                    daemon_pid,
                    ui_pid,
                    staging_dir,
                    err_log_path: &err_log_path,
                    instance_key: &instance_key,
                };
                match build_apply_script_portable(&ctx, daemon_exe, ui_exe, install_dir) {
                    Ok(body) => (staging_dir.join("apply-update.ps1"), body),
                    Err(()) => return rollback_phase(WireErrorCode::InvalidInput, None, false),
                }
            }
        };

        // Write UTF-8 with BOM so Windows PowerShell 5.1 decodes non-ASCII paths accurately.
        let mut script_bytes = Vec::with_capacity(UTF8_BOM.len() + script_body.len());
        script_bytes.extend_from_slice(UTF8_BOM);
        script_bytes.extend_from_slice(script_body.as_bytes());
        if fs::write(&script_path, &script_bytes).is_err() {
            return rollback_phase(WireErrorCode::Unavailable, None, false);
        }
        if self.effects.spawn_script(&script_path).is_err() {
            return rollback_phase(WireErrorCode::Unavailable, None, false);
        }

        let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        Ok(st.build_snapshot(auto_enabled, last_ms))
    }

    /// Starts the low-overhead opt-in background auto-check thread.
    pub fn start_auto_check_thread(self: &Arc<Self>, store: Arc<Mutex<Store>>, stop_event: HANDLE) {
        let stop_raw = stop_event as usize;
        let mgr = Arc::clone(self);
        if thread::Builder::new()
            .name("clipvaz-update-sched".to_owned())
            .spawn(move || {
                let stop_h = stop_raw as HANDLE;
                let wait_res =
                    unsafe { WaitForSingleObject(stop_h, UPDATE_CHECK_STARTUP_DELAY_MS as u32) };
                if wait_res != WAIT_TIMEOUT {
                    return;
                }
                loop {
                    if let Ok((enabled, last_ms)) = read_store_update_settings(&store)
                        && is_update_check_due(enabled, last_ms, mgr.effects.now_ms())
                    {
                        let _ = mgr.start_check(Arc::clone(&store));
                    }
                    let wait_res = unsafe { WaitForSingleObject(stop_h, AUTO_CHECK_POLL_MS) };
                    if wait_res != WAIT_TIMEOUT {
                        break;
                    }
                }
            })
            .is_err()
        {
            eprintln!("clipvaz-daemon: failed to spawn update scheduler thread");
        }
    }
}

fn read_bounded_error_file(path: &Path) -> Option<String> {
    let meta = fs::symlink_metadata(path).ok()?;
    if !meta.file_type().is_file() {
        return None;
    }
    let file = File::open(path).ok()?;
    let mut buf = Vec::with_capacity(MAX_LAST_ERROR_BYTES);
    let _ = file.take(MAX_LAST_ERROR_BYTES as u64).read_to_end(&mut buf);
    let _ = fs::remove_file(path);
    let msg = sanitize_error_line(&String::from_utf8_lossy(&buf));
    (!msg.is_empty()).then_some(msg)
}

fn missing_asset_msg(kind: UpdateInstallKind) -> &'static str {
    match kind {
        UpdateInstallKind::Msi => "MSI installer missing from latest release",
        UpdateInstallKind::Portable => "Portable ZIP missing from latest release",
    }
}

fn egress_error_message(err: EgressError) -> &'static str {
    match err {
        EgressError::Cancelled => "Update cancelled",
        EgressError::TimedOut => "Connection timed out",
        EgressError::TooLarge => "Update file exceeded limit",
        EgressError::HttpStatus(404) => "Release asset not found",
        EgressError::HttpStatus(403 | 429) => "GitHub rate limit reached — try later",
        EgressError::HttpStatus(_) => "GitHub returned an error",
        EgressError::InvalidUrl | EgressError::BlockedHost | EgressError::TooManyRedirects => {
            "Blocked unsafe update URL"
        }
        _ => "Network error — check connection",
    }
}

fn sanitize_error_line(raw: &str) -> String {
    raw.chars()
        .filter(|c| !c.is_control())
        .collect::<String>()
        .trim()
        .chars()
        .take(160)
        .collect()
}

/// Removes stale `stage-*` directories inside `root`, skipping symlinks and `keep_dirs`.
pub fn cleanup_stale_staging_dirs_in(root: &Path, keep_dirs: &[PathBuf]) -> (u64, u64) {
    if is_symlink_dir(root) {
        return (0, 0);
    }
    let Ok(entries) = fs::read_dir(root) else {
        return (0, 0);
    };
    let mut removed = 0u64;
    let mut freed = 0u64;
    for entry in entries.flatten() {
        let path = entry.path();
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if !name.starts_with("stage-") {
            continue;
        }
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        if meta.file_type().is_symlink() || !meta.is_dir() {
            continue;
        }
        if keep_dirs
            .iter()
            .any(|k| same_dir_case_insensitive(k, &path))
        {
            continue;
        }
        let bytes = dir_disk_bytes_recursive(&path);
        if fs::remove_dir_all(&path).is_ok() {
            removed = removed.saturating_add(1);
            freed = freed.saturating_add(bytes);
        }
    }
    (removed, freed)
}

/// Computes the minimum free disk space required before downloading an update asset.
pub fn required_update_disk_bytes(asset_size_bytes: u64) -> u64 {
    if asset_size_bytes > 0 {
        asset_size_bytes.saturating_mul(2).max(MIN_FREE_DISK_BYTES)
    } else {
        DEFAULT_FREE_DISK_BYTES
    }
}

/// Detects whether the current executable is running from the per-user MSI install directory
/// (`%LOCALAPPDATA%\Programs\Clipvaz`) or as a portable bundle.
pub fn detect_install_kind_for(
    exe_path: Option<&Path>,
    local_app_data: Option<&Path>,
) -> UpdateInstallKind {
    let Some(exe) = exe_path else {
        return UpdateInstallKind::Portable;
    };
    let Some(dir) = exe.parent() else {
        return UpdateInstallKind::Portable;
    };
    if dir.join("portable").exists() || dir.join("clipvaz.portable").exists() {
        return UpdateInstallKind::Portable;
    }
    if let Some(lad) = local_app_data {
        let msi_dir = lad.join("Programs").join("Clipvaz");
        if same_dir_case_insensitive(dir, &msi_dir) {
            return UpdateInstallKind::Msi;
        }
    }
    UpdateInstallKind::Portable
}

fn detect_install_kind_from_env() -> UpdateInstallKind {
    let exe = std::env::current_exe().ok();
    let lad = std::env::var_os("LOCALAPPDATA").map(PathBuf::from);
    detect_install_kind_for(exe.as_deref(), lad.as_deref())
}

fn same_dir_case_insensitive(a: &Path, b: &Path) -> bool {
    let norm = |p: &Path| {
        p.to_string_lossy()
            .replace('/', "\\")
            .trim_end_matches('\\')
            .to_ascii_lowercase()
    };
    norm(a) == norm(b)
}

/// Parses strict stable `v1.2.3` or `1.2.3` into `(major, minor, patch)`.
/// Rejects malformed, extra segments, and pre-release/build suffixes (`-rc.1`, `+build`).
pub fn parse_semver(raw: &str) -> Option<(u32, u32, u32)> {
    let trimmed = raw.trim().strip_prefix('v').unwrap_or(raw.trim());
    if trimmed.contains('-') || trimmed.contains('+') {
        return None;
    }
    let mut parts = trimmed.split('.');
    let major = parts.next()?.parse::<u32>().ok()?;
    let minor = parts.next()?.parse::<u32>().ok()?;
    let patch = parts.next()?.parse::<u32>().ok()?;
    if parts.next().is_some() {
        return None;
    }
    Some((major, minor, patch))
}

/// Returns `true` when `candidate` is strictly newer than `current`.
pub fn is_newer_version(current: &str, candidate: &str) -> bool {
    match (parse_semver(current), parse_semver(candidate)) {
        (Some(cur), Some(cand)) => cand > cur,
        _ => false,
    }
}

/// Returns `true` when automatic opt-in checking is due under the 24-hour rate limit.
pub fn is_update_check_due(enabled: bool, last_check_ms: i64, now_ms: i64) -> bool {
    if !enabled {
        return false;
    }
    now_ms.saturating_sub(last_check_ms) >= UPDATE_CHECK_INTERVAL_MS
}

fn is_safe_asset_url(url: &str, tag: &str) -> bool {
    if url.bytes().any(|b| b < 0x20 || b == 0x7f) {
        return false;
    }
    let expected_prefix = format!("{RELEASES_DOWNLOAD_PREFIX}{tag}/");
    url.starts_with(&expected_prefix)
}

/// Parses GitHub's `/releases/latest` JSON payload strictly via `serde_json`.
pub fn parse_release_json(body: &[u8], current_version: &str) -> Result<Option<ReleaseInfo>, ()> {
    let rel: GitHubRelease = serde_json::from_slice(body).map_err(|_| ())?;
    if rel.draft || rel.prerelease {
        return Ok(None);
    }
    let tag = rel.tag_name.trim();
    if parse_semver(tag).is_none() || tag.bytes().any(|b| b < 0x20 || b == 0x7f) {
        return Err(());
    }
    let html = rel.html_url.trim();
    if !html.starts_with(RELEASES_HTML_PREFIX) || html.bytes().any(|b| b < 0x20 || b == 0x7f) {
        return Err(());
    }
    if !is_newer_version(current_version, tag) {
        return Ok(None);
    }
    let ver = tag.strip_prefix('v').unwrap_or(tag);
    let expected_msi = format!("clipvaz-{ver}-windows-x64.msi");
    let expected_zip = format!("clipvaz-{ver}-windows-x64-portable.zip");

    let mut msi_name = None;
    let mut msi_url = None;
    let mut msi_size = 0u64;
    let mut portable_zip_name = None;
    let mut portable_zip_url = None;
    let mut portable_zip_size = 0u64;
    let mut checksums_url = None;

    for asset in rel.assets {
        let name = asset.name.trim();
        let url = asset.browser_download_url.trim();
        if !is_safe_asset_url(url, tag) {
            continue;
        }
        if name == expected_msi {
            msi_name = Some(name.to_owned());
            msi_url = Some(url.to_owned());
            msi_size = asset.size;
        } else if name == expected_zip {
            portable_zip_name = Some(name.to_owned());
            portable_zip_url = Some(url.to_owned());
            portable_zip_size = asset.size;
        } else if name == SHA256SUMS_NAME {
            checksums_url = Some(url.to_owned());
        }
    }

    let Some(checksums_url) = checksums_url else {
        return Err(());
    };
    Ok(Some(ReleaseInfo {
        version: tag.to_owned(),
        release_url: html.to_owned(),
        msi_name,
        msi_url,
        msi_size,
        portable_zip_name,
        portable_zip_url,
        portable_zip_size,
        checksums_url,
    }))
}

fn release_asset_for_kind(
    release: &ReleaseInfo,
    install_kind: UpdateInstallKind,
) -> Option<(&str, &str, u64)> {
    match install_kind {
        UpdateInstallKind::Msi => Some((
            release.msi_name.as_deref()?,
            release.msi_url.as_deref()?,
            release.msi_size,
        )),
        UpdateInstallKind::Portable => Some((
            release.portable_zip_name.as_deref()?,
            release.portable_zip_url.as_deref()?,
            release.portable_zip_size,
        )),
    }
}

/// Parses `SHA256SUMS.txt` (`<64-hex>  <filename>`) strictly into a filename → lowercase hex map.
pub fn parse_sha256sums(body: &[u8]) -> Result<HashMap<String, String>, ()> {
    let text = std::str::from_utf8(body).map_err(|_| ())?;
    let mut out = HashMap::new();
    for raw_line in text.lines() {
        let line = raw_line.trim();
        if line.is_empty() {
            continue;
        }
        let mut parts = line.split_whitespace();
        let Some(hash) = parts.next() else {
            return Err(());
        };
        let Some(name_raw) = parts.next() else {
            return Err(());
        };
        if parts.next().is_some() {
            return Err(());
        }
        if hash.len() != 64 || !hash.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(());
        }
        let name = name_raw.strip_prefix('*').unwrap_or(name_raw);
        if !is_safe_flat_filename(name) {
            return Err(());
        }
        let lower = hash.to_ascii_lowercase();
        if let Some(prev) = out.insert(name.to_owned(), lower.clone())
            && prev != lower
        {
            return Err(());
        }
    }
    if out.is_empty() {
        return Err(());
    }
    Ok(out)
}

/// Validates a `tar -tf` listing for the portable ZIP and returns safe exe entry names.
pub fn validate_portable_zip_listing(listing: &str) -> Result<(String, String), ()> {
    let mut daemon_entry: Option<String> = None;
    let mut ui_entry: Option<String> = None;
    for raw_line in listing.lines() {
        let entry = raw_line.trim_end_matches('\r').trim();
        if entry.is_empty() {
            continue;
        }
        if !is_safe_archive_entry(entry) {
            return Err(());
        }
        if entry.eq_ignore_ascii_case(DAEMON_EXE_NAME) {
            if daemon_entry.is_some() {
                return Err(());
            }
            daemon_entry = Some(entry.to_owned());
        } else if entry.eq_ignore_ascii_case(UI_EXE_NAME) {
            if ui_entry.is_some() {
                return Err(());
            }
            ui_entry = Some(entry.to_owned());
        }
    }
    match (daemon_entry, ui_entry) {
        (Some(d), Some(u)) => Ok((d, u)),
        _ => Err(()),
    }
}

fn read_store_update_settings(store: &Mutex<Store>) -> Result<(bool, i64), ()> {
    let guard = store.lock().map_err(|_| ())?;
    guard.get_update_settings().map_err(|_| ())
}

fn create_staging_dir_exclusive(root: &Path, dir: &Path) -> Result<(), ()> {
    if is_symlink_dir(root) {
        return Err(());
    }
    fs::create_dir_all(root).map_err(|_| ())?;
    if is_symlink_dir(dir) {
        return Err(());
    }
    if dir.exists() {
        fs::remove_dir_all(dir).map_err(|_| ())?;
    }
    fs::create_dir(dir).map_err(|_| ())
}

fn reset_spawn_failure(st: &mut UpdateState, attempt_id: u64) {
    if st.attempt_id == attempt_id {
        st.worker_active = false;
        st.active_staging_dir = None;
        st.phase = UpdatePhase::Failed;
        st.error_code = Some(WireErrorCode::Unavailable);
        st.error_message = Some("Could not start update worker".to_owned());
    }
}

fn ps_single_quote(raw: &str) -> Result<String, ()> {
    if raw
        .chars()
        .any(|c| c.is_control() || matches!(c, '\u{2018}' | '\u{2019}' | '\u{201A}' | '\u{201B}'))
    {
        return Err(());
    }
    Ok(format!("'{}'", raw.replace('\'', "''")))
}

fn wait_pid_block(var_name: &str, pid: u32) -> String {
    format!(
        "for ($i = 0; $i -lt 60; $i++) {{\n  \
         if (-not (Get-Process -Id {pid} -ErrorAction SilentlyContinue)) {{ break }}\n  \
         Start-Sleep -Milliseconds 250\n\
         }} # wait {var_name}\n"
    )
}

/// Shared process/directory context for generating detached PowerShell updater scripts.
pub struct ApplyScriptCtx<'a> {
    pub daemon_pid: u32,
    pub ui_pid: Option<u32>,
    pub staging_dir: &'a Path,
    pub err_log_path: &'a Path,
    pub instance_key: &'a str,
}

fn build_apply_script_shell(
    ctx: &ApplyScriptCtx<'_>,
    extra_vars: &str,
    install_body: &str,
    relaunch_var: &str,
) -> Result<String, ()> {
    let stage_q = ps_single_quote(&ctx.staging_dir.to_string_lossy())?;
    let err_q = ps_single_quote(&ctx.err_log_path.to_string_lossy())?;
    let wait_daemon = wait_pid_block("daemonPid", ctx.daemon_pid);
    let wait_ui = ctx
        .ui_pid
        .filter(|&p| p != 0 && p != ctx.daemon_pid)
        .map(|p| wait_pid_block("uiPid", p))
        .unwrap_or_default();
    let args_line = if ctx.instance_key == "v1" || ctx.instance_key.is_empty() {
        format!("Start-Process -FilePath {relaunch_var} | Out-Null")
    } else {
        let inst_q = ps_single_quote(ctx.instance_key)?;
        format!(
            "Start-Process -FilePath {relaunch_var} -ArgumentList @('--instance', {inst_q}) | Out-Null"
        )
    };
    Ok(format!(
        "$ErrorActionPreference = 'Stop'\n\
         {extra_vars}\
         $stageDir = {stage_q}\n\
         $errLog = {err_q}\n\
         {wait_daemon}\
         {wait_ui}\
         try {{\n\
           {install_body}\
         }} catch {{\n\
           $msg = ($_.Exception.Message -replace '[\\r\\n]+', ' ').Trim()\n\
           if ($msg.Length -gt 160) {{ $msg = $msg.Substring(0, 160) }}\n\
           Set-Content -LiteralPath $errLog -Value $msg -Encoding utf8 -ErrorAction SilentlyContinue\n\
         }}\n\
         if (Test-Path -LiteralPath {relaunch_var}) {{ {args_line} }}\n\
         Remove-Item -LiteralPath $stageDir -Recurse -Force -ErrorAction SilentlyContinue\n"
    ))
}

/// Generates a PowerShell script for per-user MSI installation using the shared script shell.
pub fn build_apply_script_msi(
    ctx: &ApplyScriptCtx<'_>,
    msi_path: &Path,
    relaunch_ui_path: &Path,
) -> Result<String, ()> {
    let msi_q = ps_single_quote(&msi_path.to_string_lossy())?;
    let ui_q = ps_single_quote(&relaunch_ui_path.to_string_lossy())?;
    let extra_vars = format!("$msiPath = {msi_q}\n$uiExe = {ui_q}\n");
    let body = "\
        $p = Start-Process -FilePath 'msiexec.exe' -ArgumentList @('/i', $msiPath, '/passive', '/norestart') -Wait -PassThru\n\
        if ($p.ExitCode -ne 0 -and $p.ExitCode -ne 3010) { throw \"MSI exit code $($p.ExitCode)\" }\n";
    build_apply_script_shell(ctx, &extra_vars, body, "$uiExe")
}

/// Generates a PowerShell script for portable binary replacement with `.bak` rollback.
pub fn build_apply_script_portable(
    ctx: &ApplyScriptCtx<'_>,
    staged_daemon: &Path,
    staged_ui: &Path,
    install_dir: &Path,
) -> Result<String, ()> {
    let sd_q = ps_single_quote(&staged_daemon.to_string_lossy())?;
    let su_q = ps_single_quote(&staged_ui.to_string_lossy())?;
    let dir_q = ps_single_quote(&install_dir.to_string_lossy())?;
    let extra_vars = format!(
        "$srcDaemon = {sd_q}\n$srcUi = {su_q}\n$installDir = {dir_q}\n\
         $dstDaemon = Join-Path $installDir 'clipvaz-daemon.exe'\n\
         $dstUi = Join-Path $installDir 'clipvaz-ui.exe'\n\
         $bakDaemon = Join-Path $installDir 'clipvaz-daemon.exe.bak'\n\
         $bakUi = Join-Path $installDir 'clipvaz-ui.exe.bak'\n"
    );
    let body = "\
        Start-Sleep -Milliseconds 300\n\
        try {\n\
          if (Test-Path -LiteralPath $bakDaemon) { Remove-Item -LiteralPath $bakDaemon -Force -ErrorAction SilentlyContinue }\n\
          if (Test-Path -LiteralPath $bakUi) { Remove-Item -LiteralPath $bakUi -Force -ErrorAction SilentlyContinue }\n\
          if (Test-Path -LiteralPath $dstDaemon) { Move-Item -LiteralPath $dstDaemon -Destination $bakDaemon -Force }\n\
          if (Test-Path -LiteralPath $dstUi) { Move-Item -LiteralPath $dstUi -Destination $bakUi -Force }\n\
          Copy-Item -LiteralPath $srcDaemon -Destination $dstDaemon -Force\n\
          Copy-Item -LiteralPath $srcUi -Destination $dstUi -Force\n\
          Remove-Item -LiteralPath $bakDaemon -Force -ErrorAction SilentlyContinue\n\
          Remove-Item -LiteralPath $bakUi -Force -ErrorAction SilentlyContinue\n\
        } catch {\n\
          if (Test-Path -LiteralPath $bakDaemon) { Move-Item -LiteralPath $bakDaemon -Destination $dstDaemon -Force -ErrorAction SilentlyContinue }\n\
          if (Test-Path -LiteralPath $bakUi) { Move-Item -LiteralPath $bakUi -Destination $dstUi -Force -ErrorAction SilentlyContinue }\n\
          throw\n\
        }\n";
    build_apply_script_shell(ctx, &extra_vars, body, "$dstUi")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    type FetchFn = Box<dyn Fn(&str) -> Result<Vec<u8>, EgressError> + Send + Sync>;

    struct FakeEffects {
        root: PathBuf,
        exe: PathBuf,
        now: Mutex<i64>,
        fetch_fn: FetchFn,
        download_result: Mutex<Result<Vec<u8>, EgressError>>,
        disk_ok: AtomicBool,
        sha_ok: AtomicBool,
        pe_ok: AtomicBool,
        notify_count: AtomicUsize,
        spawn_count: AtomicUsize,
        last_script_bytes: Mutex<Vec<u8>>,
    }

    impl FakeEffects {
        fn new(tag: &str, json: Vec<u8>, sums: Vec<u8>) -> Self {
            let root =
                std::env::temp_dir().join(format!("clipvaz-upd-fake-{tag}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&root);
            fs::create_dir_all(&root).unwrap();
            let exe = root.join("clipvaz-daemon.exe");
            Self {
                root,
                exe,
                now: Mutex::new(1_700_000_000_000),
                fetch_fn: Box::new(move |url| {
                    if url.contains("api.github.com") {
                        Ok(json.clone())
                    } else {
                        Ok(sums.clone())
                    }
                }),
                download_result: Mutex::new(Ok(b"MZfake-zip-bytes".to_vec())),
                disk_ok: AtomicBool::new(true),
                sha_ok: AtomicBool::new(true),
                pe_ok: AtomicBool::new(true),
                notify_count: AtomicUsize::new(0),
                spawn_count: AtomicUsize::new(0),
                last_script_bytes: Mutex::new(Vec::new()),
            }
        }
    }

    impl Drop for FakeEffects {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    impl UpdateEffects for FakeEffects {
        fn now_ms(&self) -> i64 {
            *self.now.lock().unwrap()
        }
        fn update_root_dir(&self, instance_key: &str) -> PathBuf {
            self.root.join(sanitize_instance_key(instance_key))
        }
        fn current_exe_path(&self) -> Option<PathBuf> {
            Some(self.exe.clone())
        }
        fn fetch_bytes(
            &self,
            url: &str,
            _policy: &EgressPolicy,
            _cancel: &AtomicBool,
        ) -> Result<Vec<u8>, EgressError> {
            (self.fetch_fn)(url)
        }
        fn download_file(
            &self,
            _url: &str,
            dest_part: &Path,
            _policy: &EgressPolicy,
            _cancel: &AtomicBool,
            on_progress: &mut dyn FnMut(u64),
        ) -> Result<u64, EgressError> {
            let bytes = self.download_result.lock().unwrap().clone()?;
            fs::write(dest_part, &bytes).map_err(|_| EgressError::Io)?;
            on_progress(bytes.len() as u64);
            Ok(bytes.len() as u64)
        }
        fn has_disk_space(&self, _path: &Path, _required: u64) -> bool {
            self.disk_ok.load(Ordering::Acquire)
        }
        fn verify_sha256(
            &self,
            _path: &Path,
            _expected_hex: &str,
            _cancel: &AtomicBool,
        ) -> Result<(), ()> {
            self.sha_ok.load(Ordering::Acquire).then_some(()).ok_or(())
        }
        fn verify_pe(&self, _path: &Path) -> Result<(), ()> {
            self.pe_ok.load(Ordering::Acquire).then_some(()).ok_or(())
        }
        fn extract_portable(
            &self,
            _zip_path: &Path,
            staging_dir: &Path,
            _cancel: &AtomicBool,
        ) -> Result<(PathBuf, PathBuf), ()> {
            let d = staging_dir.join(DAEMON_EXE_NAME);
            let u = staging_dir.join(UI_EXE_NAME);
            fs::write(&d, b"MZdaemon").map_err(|_| ())?;
            fs::write(&u, b"MZui").map_err(|_| ())?;
            Ok((d, u))
        }
        fn spawn_script(&self, script_path: &Path) -> Result<(), ()> {
            *self.last_script_bytes.lock().unwrap() = fs::read(script_path).map_err(|_| ())?;
            self.spawn_count.fetch_add(1, Ordering::AcqRel);
            Ok(())
        }
        fn on_update_available(&self) {
            self.notify_count.fetch_add(1, Ordering::AcqRel);
        }
    }

    fn temp_store(tag: &str) -> (PathBuf, Arc<Mutex<Store>>) {
        let dir =
            std::env::temp_dir().join(format!("clipvaz-upd-store-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let store = Store::open(&dir.join("history.db")).expect("open temp store");
        (dir, Arc::new(Mutex::new(store)))
    }

    fn sample_release_json() -> Vec<u8> {
        br#"{
            "tag_name":"v0.9.0",
            "html_url":"https://github.com/clipvaz/clipvaz-win/releases/tag/v0.9.0",
            "draft":false,
            "prerelease":false,
            "assets":[
                {"name":"clipvaz-0.9.0-windows-x64.msi","size":12345,"browser_download_url":"https://github.com/clipvaz/clipvaz-win/releases/download/v0.9.0/clipvaz-0.9.0-windows-x64.msi"},
                {"name":"clipvaz-0.9.0-windows-x64-portable.zip","size":6789,"browser_download_url":"https://github.com/clipvaz/clipvaz-win/releases/download/v0.9.0/clipvaz-0.9.0-windows-x64-portable.zip"},
                {"name":"SHA256SUMS.txt","size":200,"browser_download_url":"https://github.com/clipvaz/clipvaz-win/releases/download/v0.9.0/SHA256SUMS.txt"}
            ]
        }"#.to_vec()
    }

    fn sample_sums() -> Vec<u8> {
        let h = "a".repeat(64);
        format!(
            "{h}  clipvaz-0.9.0-windows-x64.msi\n\
             {h}  clipvaz-0.9.0-windows-x64-portable.zip\n\
             {h}  clipvaz-daemon.exe\n\
             {h}  clipvaz-ui.exe\n"
        )
        .into_bytes()
    }

    fn run_check_sync(mgr: &UpdateManager, store: &Mutex<Store>) {
        let (cancel, attempt) = mgr.try_begin_check().unwrap();
        mgr.run_check_worker(attempt, &cancel, store);
        let _g = WorkerGuard(mgr);
    }

    fn run_download_sync(mgr: &UpdateManager) {
        let (rel, kind, cancel, attempt) = mgr.try_begin_download().unwrap();
        mgr.run_download_worker(attempt, rel, kind, &cancel);
        let _g = WorkerGuard(mgr);
    }

    #[test]
    fn full_lifecycle_writes_bom_re_verifies_and_blocks_double_apply() {
        let (store_dir, store) = temp_store("lifecycle");
        let fx = Arc::new(FakeEffects::new(
            "lifecycle",
            sample_release_json(),
            sample_sums(),
        ));
        let mgr = UpdateManager::with_effects(fx.clone(), UpdateInstallKind::Portable);
        mgr.set_instance_key("inst_a");
        assert_eq!(
            mgr.snapshot(&store).install_kind,
            UpdateInstallKind::Portable
        );

        run_check_sync(&mgr, &store);
        assert_eq!(mgr.snapshot(&store).phase, UpdatePhase::Available);
        assert_eq!(fx.notify_count.load(Ordering::Acquire), 1);
        assert_eq!(mgr.peek_pending_notify_version().as_deref(), Some("v0.9.0"));
        mgr.consume_pending_notify_version();
        assert!(mgr.peek_pending_notify_version().is_none());

        run_download_sync(&mgr);
        assert_eq!(mgr.snapshot(&store).phase, UpdatePhase::ReadyToInstall);

        let applied = mgr.apply_staged(&store, true, Some(4242)).expect("apply");
        assert_eq!(applied.phase, UpdatePhase::Applying);
        assert_eq!(fx.spawn_count.load(Ordering::Acquire), 1);
        assert!(fx.last_script_bytes.lock().unwrap().starts_with(UTF8_BOM));

        // Second apply while Applying is rejected cleanly.
        assert_eq!(
            mgr.apply_staged(&store, true, Some(4242)).unwrap_err(),
            WireErrorCode::Conflict
        );
        assert_eq!(fx.spawn_count.load(Ordering::Acquire), 1);
        let _ = fs::remove_dir_all(&store_dir);
    }

    #[test]
    fn apply_staged_re_verifies_integrity_and_fails_closed_on_tamper() {
        let (store_dir, store) = temp_store("tamper");
        let fx = Arc::new(FakeEffects::new(
            "tamper",
            sample_release_json(),
            sample_sums(),
        ));
        let mgr = UpdateManager::with_effects(fx.clone(), UpdateInstallKind::Portable);
        run_check_sync(&mgr, &store);
        run_download_sync(&mgr);

        // Simulate tampering between download and apply.
        fx.sha_ok.store(false, Ordering::Release);
        assert_eq!(
            mgr.apply_staged(&store, true, None).unwrap_err(),
            WireErrorCode::InvalidInput
        );
        assert_eq!(fx.spawn_count.load(Ordering::Acquire), 0);
        assert_eq!(mgr.snapshot(&store).phase, UpdatePhase::Failed);
        let _ = fs::remove_dir_all(&store_dir);
    }

    #[test]
    fn cancel_fences_attempt_id_and_blocks_stale_worker_overwrite() {
        let (store_dir, store) = temp_store("cancel_fence");
        let fx = Arc::new(FakeEffects::new(
            "cancel_fence",
            sample_release_json(),
            sample_sums(),
        ));
        let mgr = UpdateManager::with_effects(fx, UpdateInstallKind::Portable);
        run_check_sync(&mgr, &store);
        let (rel, kind, dcancel, dattempt) = mgr.try_begin_download().unwrap();
        assert_eq!(mgr.cancel(&store).phase, UpdatePhase::Cancelled);
        mgr.run_download_worker(dattempt, rel, kind, &dcancel);
        let _g = WorkerGuard(&mgr);
        let final_snap = mgr.snapshot(&store);
        assert_eq!(final_snap.phase, UpdatePhase::Cancelled);
        assert_eq!(final_snap.downloaded_bytes, 0);
        let _ = fs::remove_dir_all(&store_dir);
    }

    #[test]
    fn instance_isolation_and_bounded_error_file_on_startup() {
        let (store_dir, store) = temp_store("iso");
        let fx = Arc::new(FakeEffects::new(
            "iso",
            sample_release_json(),
            sample_sums(),
        ));
        let mgr_a = UpdateManager::with_effects(fx.clone(), UpdateInstallKind::Portable);
        mgr_a.set_instance_key("live");
        let live_stage = fx.update_root_dir("live").join("stage-9-1");
        fs::create_dir_all(&live_stage).unwrap();

        let mgr_b = UpdateManager::with_effects(fx.clone(), UpdateInstallKind::Portable);
        mgr_b.set_instance_key("e2e_other");
        let err_b = fx.update_root_dir("e2e_other").join(LAST_ERROR_FILE_NAME);
        fs::create_dir_all(err_b.parent().unwrap()).unwrap();
        fs::write(&err_b, "X".repeat(4096)).unwrap();

        mgr_b.init_on_startup();
        assert!(live_stage.exists());
        assert!(!err_b.exists());
        let msg = mgr_b.snapshot(&store).error_message.unwrap_or_default();
        assert!(msg.len() <= 200);
        let _ = fs::remove_dir_all(&store_dir);
    }

    #[test]
    fn smart_quotes_rejected_and_literal_path_used() {
        assert!(ps_single_quote("C:\\Users\\bad\u{2019}quote").is_err());
        let ctx = ApplyScriptCtx {
            daemon_pid: 42,
            ui_pid: Some(99),
            staging_dir: Path::new(r"C:\Users\[test]\stage"),
            err_log_path: Path::new(r"C:\Users\[test]\err.txt"),
            instance_key: "v1",
        };
        let msi = build_apply_script_msi(
            &ctx,
            Path::new(r"C:\Users\[test]\app.msi"),
            Path::new(r"C:\Users\[test]\ui.exe"),
        )
        .unwrap();
        assert!(msi.contains("Test-Path -LiteralPath $uiExe"));
        assert!(msi.contains("try {"));
        assert!(msi.contains("-Encoding utf8"));

        let port = build_apply_script_portable(
            &ctx,
            Path::new(r"C:\Users\[test]\clipvaz-daemon.exe"),
            Path::new(r"C:\Users\[test]\clipvaz-ui.exe"),
            Path::new(r"C:\Users\[test]"),
        )
        .unwrap();
        assert!(port.contains("Test-Path -LiteralPath $dstDaemon"));
        assert!(port.contains("Test-Path -LiteralPath $dstUi"));
    }

    #[test]
    fn sanitize_instance_key_blocks_traversal() {
        assert_eq!(sanitize_instance_key("../evil/key!"), "evilkey");
        assert_eq!(sanitize_instance_key(""), "v1");
    }
}
