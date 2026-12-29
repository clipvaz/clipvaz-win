//! Windows Named Pipe IPC server scoped to the current user and local session.
//! Enforces current-user DACL, `PIPE_REJECT_REMOTE_CLIENTS`, handshake-first,
//! pre-allocation frame limits, bounded replay admission, and a 5 s idle timeout.

use std::ffi::OsStr;
use std::io::{self, Read, Write};
use std::os::windows::ffi::OsStrExt;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use clipvaz_core::template::parse_template;
use clipvaz_core::{ClipId, ClipKind, Revision};
use clipvaz_protocol::frame::{FrameIoError, read_frame, write_frame};
use clipvaz_protocol::{
    CaptureMode, ClipSummaryDto, MAX_FRAME_BODY_BYTES, MAX_PAGE_LIMIT, PROTOCOL_VERSION,
    PasteStatus, Reply, ReplyEnvelope, Request, RequestEnvelope, TemplateDto, WireClipKind,
    WireErrorCode,
};
use windows_sys::Win32::Foundation::{
    CloseHandle, ERROR_IO_PENDING, ERROR_PIPE_CONNECTED, GetLastError, HANDLE, HLOCAL,
    INVALID_HANDLE_VALUE, LocalFree, SYSTEMTIME, WAIT_OBJECT_0, WAIT_TIMEOUT,
};
use windows_sys::Win32::Security::Authorization::{
    ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
};
use windows_sys::Win32::Security::{
    GetTokenInformation, PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES, TOKEN_QUERY, TOKEN_USER,
    TokenUser,
};
use windows_sys::Win32::Storage::FileSystem::{
    FILE_FLAG_FIRST_PIPE_INSTANCE, FILE_FLAG_OVERLAPPED, PIPE_ACCESS_DUPLEX, ReadFile, WriteFile,
};
use windows_sys::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};
use windows_sys::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, PIPE_READMODE_BYTE,
    PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE, PIPE_WAIT,
};
use windows_sys::Win32::System::SystemInformation::{GetLocalTime, GetTickCount64};
use windows_sys::Win32::System::Threading::{
    CreateEventW, GetCurrentProcess, OpenProcessToken, ResetEvent, WaitForMultipleObjects,
};

use crate::admission::{AdmissionDecision, ReplayTracker, TerminalOutcome};
use crate::capture_policy::SelfCopyRing;
use crate::paste::{
    ImagePublish, RichTextPublish, copy_file_list_safe, copy_image_safe, copy_rich_text_safe,
    copy_text_safe, paste_file_list_safe, paste_image_safe, paste_rich_text_safe, paste_text_safe,
};
use crate::sensitive_ram::{RamSensitiveStore, is_ram_sensitive_id};
use crate::storage::{
    CaptureInput, ClipPayload, ClipSummary, ImageCommitInput, StorageError, Store, TemplateRecord,
    TemplateStoreError,
};

const IO_TIMEOUT_MS: u32 = 5_000;
const PIPE_BUFFER_BYTES: u32 = 64 * 1024;
pub(crate) const OP_TAG_SET_PINNED: u16 = 1;
pub(crate) const OP_TAG_DELETE_CLIP: u16 = 2;
const OP_TAG_SET_CAPTURE: u16 = 3;
const OP_TAG_COPY_CLIP: u16 = 4;
const OP_TAG_PASTE_CLIP: u16 = 5;
pub(crate) const OP_TAG_CLEAR_HISTORY: u16 = 7;
pub(crate) const OP_TAG_REPAIR_FTS: u16 = 8;
const OP_TAG_PAUSE_CAPTURE: u16 = 9;
const OP_TAG_SET_AUTOSTART: u16 = 10;
const OP_TAG_PASTE_TEXT: u16 = 11;
const OP_TAG_UPDATE_BODY: u16 = 12;
pub(crate) const OP_TAG_SAVE_SESSION: u16 = 13;
pub(crate) const OP_TAG_SET_SESSION_VIEW: u16 = 14;
pub(crate) const OP_TAG_DELETE_SESSION: u16 = 15;
pub(crate) const OP_TAG_RENAME_SESSION: u16 = 16;
const OP_TAG_PASTE_AS_FILE: u16 = 17;
const OP_TAG_RESIZE_IMAGE_FILE: u16 = 18;
const OP_TAG_PASTE_SENSITIVE: u16 = 19;
const OP_TAG_SET_BLACKLIST: u16 = 20;
const OP_TAG_SET_MEDIA_QUOTA: u16 = 21;
const OP_TAG_PRUNE_STORAGE: u16 = 22;
pub(crate) const OP_TAG_CREATE_TEMPLATE: u16 = 23;
pub(crate) const OP_TAG_UPDATE_TEMPLATE: u16 = 24;
pub(crate) const OP_TAG_DELETE_TEMPLATE: u16 = 25;
pub(crate) const OP_TAG_CONVERT_TEMPLATE: u16 = 26;
pub(crate) const OP_TAG_USE_TEMPLATE: u16 = 27;
const OP_TAG_SET_LOCALE: u16 = 28;
const OP_TAG_IMPORT_CONFIG: u16 = 29;
const OP_TAG_COMPRESS_PDF: u16 = 30;
const OP_TAG_SET_SHIFT_INSERT: u16 = 31;
const OP_TAG_SET_HOTKEY: u16 = 32;
const OP_TAG_SET_WIN_V: u16 = 33;
pub(crate) const OP_TAG_SET_TRANSLATION_SETTINGS: u16 = 34;
pub(crate) const OP_TAG_REMOVE_TRANSLATION_ADDON: u16 = 35;
const OP_TAG_SET_IGNORE_PATTERN: u16 = 36;
const OP_TAG_SET_IGNORED_FORMAT: u16 = 37;
const OP_TAG_IGNORE_NEXT_COPY: u16 = 38;
pub(crate) const OP_TAG_LAN_SHARE_SEND: u16 = 39;
pub(crate) const OP_TAG_LAN_SHARE_RECEIVE: u16 = 40;
pub(crate) const OP_TAG_LAN_SHARE_STOP: u16 = 41;
const OP_TAG_SET_CLIP_NOTE: u16 = 42;
const OP_TAG_SET_TEMPLATE_TARGET_APPS: u16 = 43;
const OP_TAG_SET_SOURCE_TITLE: u16 = 44;
const OP_TAG_PASTE_FORMAT: u16 = 45;
const OP_TAG_SET_RETENTION: u16 = 46;
const OP_TAG_VACUUM_DB: u16 = 47;
const OP_TAG_CLEAR_TEMP: u16 = 48;
pub(crate) const OP_TAG_EXPORT_BACKUP: u16 = 49;
pub(crate) const OP_TAG_IMPORT_BACKUP: u16 = 50;
pub(crate) const OP_TAG_START_CONVERT_JOB: u16 = 51;
const OP_TAG_SEED_ONBOARDING_SAMPLES: u16 = 52;
const OP_TAG_CLEAR_ONBOARDING_SAMPLES: u16 = 53;
const OP_TAG_SET_MEDIA_TOOLS_SETTINGS: u16 = 54;
pub(crate) const OP_TAG_SET_OCR_SETTINGS: u16 = 55;
pub(crate) const OP_TAG_REMOVE_OCR_ADDON: u16 = 56;
const OP_TAG_RESIZE_IMAGE_MAX_DIM: u16 = 57;
pub(crate) const OP_TAG_CANCEL_CONVERT_JOB: u16 = 58;
pub(crate) const OP_TAG_SAVE_CONVERT_NEXT: u16 = 59;
pub(crate) const OP_TAG_SWITCH_WORKSPACE: u16 = 60;
pub(crate) const OP_TAG_UPSERT_WORKSPACE: u16 = 61;
pub(crate) const OP_TAG_DELETE_WORKSPACE: u16 = 62;
pub(crate) const OP_TAG_MOVE_CLIP_WORKSPACE: u16 = 63;
pub(crate) const OP_TAG_TOGGLE_ITEM_GLOBAL: u16 = 64;
pub(crate) const OP_TAG_SET_PRESENTATION_MODE: u16 = 65;
pub(crate) const OP_TAG_LAN_SHARE_EXTEND: u16 = 66;
pub(crate) const OP_TAG_LAN_COMMIT_ITEM: u16 = 67;
pub(crate) const OP_TAG_LAN_COMMIT_ALL: u16 = 68;
pub(crate) const OP_TAG_LAN_DISCARD_ITEM: u16 = 69;
pub(crate) const OP_TAG_REMOVE_FFMPEG_ADDON: u16 = 70;
const OP_TAG_QUIT_DAEMON: u16 = 71;
const OP_TAG_SET_AUTO_UPDATE_ENABLED: u16 = 72;
const OP_TAG_APPLY_STAGED_UPDATE: u16 = 73;
const MAX_PASTE_TEXT_BYTES: usize = 64 * 1024;

#[derive(Debug)]
pub enum IpcError {
    OsError(u32),
    InvalidPipeName,
}

impl std::fmt::Display for IpcError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::OsError(code) => write!(f, "win32 error {code}"),
            Self::InvalidPipeName => f.write_str("invalid pipe name"),
        }
    }
}

/// Shared daemon state backing IPC reads and serialized mutations.
pub struct DaemonState {
    pub instance_id: u64,
    pub(crate) revision: std::sync::Arc<AtomicU64>,
    pub capture_enabled: std::sync::Arc<AtomicBool>,
    pub(crate) paused_until_ms: std::sync::Arc<AtomicI64>,
    ignore_next_copy: AtomicBool,
    capture_source_title: AtomicBool,
    pub self_copies: Mutex<SelfCopyRing>,
    pub(crate) active_paste: Mutex<Option<PasteStatus>>,
    pub(crate) ram_sensitive: Mutex<RamSensitiveStore>,
    pub(crate) translate_jobs: crate::translate::TranslationJobManager,
    pub(crate) addon_installer: crate::translate::AddonInstallManager,
    pub(crate) lan_share: crate::lan_share::LanShareManager,
    pub(crate) lan_staging: std::sync::Arc<Mutex<crate::ipc_lan::LanReceiveStaging>>,
    pub(crate) convert_jobs: Mutex<crate::convert::ConvertJobRegistry>,
    pub(crate) updater: std::sync::Arc<crate::update_check::UpdateManager>,
    custom_blacklist: std::sync::RwLock<Vec<String>>,
    pub(crate) ignore_patterns: std::sync::Arc<std::sync::RwLock<Vec<String>>>,
    custom_ignored_formats: std::sync::RwLock<Vec<String>>,
    pub(crate) store: std::sync::Arc<Mutex<Store>>,
    nonce_seq: AtomicU64,
    pub(crate) op_seq: AtomicU64,
    stop_event_raw: std::sync::atomic::AtomicUsize,
}

impl DaemonState {
    pub fn new(store: Store) -> Self {
        let seed = mix64(unsafe { GetTickCount64() } ^ (u64::from(std::process::id()) << 32));
        let instance_id = if seed == 0 { 1 } else { seed };
        let initial_capture = store.get_capture_enabled().unwrap_or(false);
        let initial_blacklist = store.get_custom_blacklist().unwrap_or_default();
        let initial_ignore_patterns = store.get_ignore_patterns().unwrap_or_default();
        let initial_ignored_formats = store.get_custom_ignored_formats().unwrap_or_default();
        let initial_source_title = store.get_capture_source_title_enabled().unwrap_or(true);
        crate::paste::set_shift_insert_apps(store.get_shift_insert_apps().unwrap_or_default());
        Self {
            instance_id,
            revision: std::sync::Arc::new(AtomicU64::new(0)),
            capture_enabled: std::sync::Arc::new(AtomicBool::new(initial_capture)),
            paused_until_ms: std::sync::Arc::new(AtomicI64::new(0)),
            ignore_next_copy: AtomicBool::new(false),
            capture_source_title: AtomicBool::new(initial_source_title),
            self_copies: Mutex::new(SelfCopyRing::default()),
            active_paste: Mutex::new(None),
            ram_sensitive: Mutex::new(RamSensitiveStore::default()),
            translate_jobs: crate::translate::TranslationJobManager::default(),
            addon_installer: crate::translate::AddonInstallManager::default(),
            lan_share: crate::lan_share::LanShareManager::default(),
            lan_staging: std::sync::Arc::new(Mutex::new(
                crate::ipc_lan::LanReceiveStaging::default(),
            )),
            convert_jobs: Mutex::new(crate::convert::ConvertJobRegistry::new()),
            updater: crate::update_check::UpdateManager::new_default(),
            custom_blacklist: std::sync::RwLock::new(initial_blacklist),
            ignore_patterns: std::sync::Arc::new(std::sync::RwLock::new(initial_ignore_patterns)),
            custom_ignored_formats: std::sync::RwLock::new(initial_ignored_formats),
            store: std::sync::Arc::new(Mutex::new(store)),
            nonce_seq: AtomicU64::new(seed.rotate_left(17) | 1),
            op_seq: AtomicU64::new(1),
            stop_event_raw: std::sync::atomic::AtomicUsize::new(0),
        }
    }

    /// Registers the borrowed `InstanceGuard` stop event so tray Quit and IPC `QuitDaemon`
    /// trigger the exact same graceful shutdown path as `--stop`.
    pub fn set_stop_event(&self, stop_event: HANDLE) {
        self.stop_event_raw
            .store(stop_event as usize, Ordering::Release);
    }

    /// Returns true if a shutdown stop event handle is registered.
    pub fn has_stop_event(&self) -> bool {
        self.stop_event_raw.load(Ordering::Acquire) != 0
    }

    /// Signals orderly daemon shutdown if a stop event is registered.
    pub fn request_shutdown(&self) -> bool {
        let raw = self.stop_event_raw.load(Ordering::Acquire);
        if raw == 0 {
            return false;
        }
        unsafe { windows_sys::Win32::System::Threading::SetEvent(raw as HANDLE) != 0 }
    }

    /// Updates `active_paste` and refreshes the tray icon only when `Unknown` status flips.
    pub(crate) fn record_paste_status(&self, status: PasteStatus) {
        let mut flipped_unknown = false;
        if let Ok(mut guard) = self.active_paste.lock() {
            let prev_unknown =
                guard.is_some_and(|p| p.insertion == clipvaz_protocol::InsertionState::Unknown);
            let next_unknown = status.insertion == clipvaz_protocol::InsertionState::Unknown;
            flipped_unknown = prev_unknown != next_unknown;
            *guard = Some(status);
        }
        if flipped_unknown {
            crate::tray::notify_refresh();
        }
    }

    /// Consumes the one-shot "ignore next copy" flag if armed.
    pub fn take_ignore_next_copy(&self) -> bool {
        self.ignore_next_copy.swap(false, Ordering::AcqRel)
    }

    /// Returns whether one-shot "ignore next copy" is currently armed.
    pub fn is_ignore_next_copy_armed(&self) -> bool {
        self.ignore_next_copy.load(Ordering::Acquire)
    }

    pub(crate) fn current_paused_until(&self, now_ms: i64) -> Option<i64> {
        let until = self.paused_until_ms.load(Ordering::Acquire);
        if until <= 0 {
            return None;
        }
        if now_ms >= until {
            let _ = self.paused_until_ms.compare_exchange(
                until,
                0,
                Ordering::AcqRel,
                Ordering::Acquire,
            );
            return None;
        }
        Some(until)
    }

    fn current_active_paste(&self) -> Option<PasteStatus> {
        self.active_paste.lock().ok().and_then(|g| *g)
    }

    /// Commits a capture bundle and advances revision only on success.
    /// Drops incoming captures while a timed quick-pause is active (`P2-01`).
    pub fn commit_capture(
        &self,
        input: CaptureInput<'_>,
    ) -> Option<crate::storage::CaptureOutcome> {
        self.commit_capture_with_extras(input, None, &[])
    }

    /// Commits a capture bundle with optional `HTML Format` and companion format blobs (`RTF`, `SVG`).
    pub fn commit_capture_with_extras(
        &self,
        input: CaptureInput<'_>,
        html_body: Option<&str>,
        extra_blobs: &[(&str, &[u8])],
    ) -> Option<crate::storage::CaptureOutcome> {
        if self.current_paused_until(input.captured_ms).is_some() {
            return None;
        }
        if matches!(
            input.kind,
            ClipKind::Text | ClipKind::RichText | ClipKind::Table
        ) && crate::capture_policy::should_ignore_text_content(
            input.body,
            &self.ignore_patterns_snapshot(),
        ) {
            return None;
        }
        let Ok(mut store) = self.store.lock() else {
            return None;
        };
        match store.capture_with_html(input, html_body) {
            Ok(outcome) => {
                for &(tag, payload) in extra_blobs {
                    let _ = store.attach_format_blob(outcome.clip_id, tag, payload);
                }
                let _ = self.advance_revision();
                Some(outcome)
            }
            Err(_) => None,
        }
    }

    /// Commits a validated `CF_DIB` or standalone `PNG` image capture with optional companion `PNG`.
    pub fn commit_image_capture_with_extras(
        &self,
        input: ImageCommitInput<'_>,
    ) -> Option<crate::storage::CaptureOutcome> {
        if self.current_paused_until(input.captured_ms).is_some() {
            return None;
        }
        let Ok(mut store) = self.store.lock() else {
            return None;
        };
        match store.commit_image_clip_with_extras(input) {
            Ok(outcome) => {
                let _ = self.advance_revision();
                Some(outcome)
            }
            Err(_) => None,
        }
    }

    /// Stores an auto-detected sensitive clip strictly in RAM (`P4-01`, 60 s TTL).
    /// Never writes to SQLite, FTS5, media blobs, or logs.
    pub fn commit_ram_sensitive(
        &self,
        secret_body: String,
        kind: clipvaz_core::sensitive::SensitiveKind,
        source_app: Option<String>,
        now_ms: i64,
    ) -> Option<u64> {
        if self.current_paused_until(now_ms).is_some() {
            return None;
        }
        let active_ws = self
            .store
            .lock()
            .map(|s| s.get_active_workspace_id())
            .unwrap_or_else(|_| clipvaz_core::workspace::DEFAULT_WORKSPACE_ID.to_owned());
        let Ok(mut ram) = self.ram_sensitive.lock() else {
            return None;
        };
        let id = ram.insert(secret_body, kind, source_app, &active_ws, now_ms);
        let _ = self.advance_revision();
        Some(id)
    }

    pub(crate) fn merge_ram_sensitive_into(
        &self,
        mut items: Vec<ClipSummaryDto>,
        limit: u32,
        active_ws: &str,
        pres_active: bool,
    ) -> Vec<ClipSummaryDto> {
        // Never leak RAM-only sensitive items during Presentation / Clean Mode!
        if pres_active {
            return items;
        }
        let now_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as i64;
        if let Ok(mut ram) = self.ram_sensitive.lock() {
            let mut ram_items = ram.list_summaries(now_ms, active_ws);
            if !ram_items.is_empty() {
                ram_items.append(&mut items);
                ram_items
                    .sort_by(|a, b| b.latest_ms.cmp(&a.latest_ms).then_with(|| b.id.cmp(&a.id)));
                ram_items.truncate(limit as usize);
                return ram_items;
            }
        }
        items
    }

    /// Returns the combined built-in password manager list + user-configured excluded apps (`P4-06`).
    pub fn effective_blacklist(&self) -> Vec<String> {
        let mut out: Vec<String> = crate::capture_policy::DEFAULT_EXCLUDED_APPS
            .iter()
            .map(|s| (*s).to_owned())
            .collect();
        if let Ok(custom) = self.custom_blacklist.read() {
            for app in custom.iter() {
                if !out.contains(app) {
                    out.push(app.clone());
                }
            }
        }
        out
    }

    /// Returns built-in + user-configured ignored clipboard format names.
    pub fn effective_ignored_formats(&self) -> Vec<String> {
        let mut out: Vec<String> = crate::capture_policy::DEFAULT_IGNORED_FORMATS
            .iter()
            .map(|s| (*s).to_owned())
            .collect();
        if let Ok(custom) = self.custom_ignored_formats.read() {
            for fmt in custom.iter() {
                if !out.contains(fmt) {
                    out.push(fmt.clone());
                }
            }
        }
        out
    }

    /// Returns a snapshot of user-configured content ignore patterns.
    pub fn ignore_patterns_snapshot(&self) -> Vec<String> {
        self.ignore_patterns
            .read()
            .map(|g| g.clone())
            .unwrap_or_default()
    }

    pub fn get_autostart_initialized(&self) -> bool {
        self.store
            .lock()
            .ok()
            .and_then(|s| s.get_autostart_initialized().ok())
            .unwrap_or(false)
    }

    pub fn set_autostart_initialized(&self) {
        if let Ok(mut s) = self.store.lock() {
            let _ = s.set_autostart_initialized();
        }
    }

    pub fn get_hotkey_preset(&self) -> String {
        self.store
            .lock()
            .ok()
            .and_then(|s| s.get_hotkey_preset().ok())
            .unwrap_or_else(|| {
                clipvaz_protocol::HotkeyPreset::default()
                    .as_slug()
                    .to_owned()
            })
    }

    /// Persists capture enabled state, updates atomics, advances revision, and refreshes tray.
    pub fn apply_capture_enabled(&self, enabled: bool) -> Result<u64, WireErrorCode> {
        self.store
            .lock()
            .map_err(|_| WireErrorCode::Unavailable)
            .and_then(|mut s| {
                s.set_capture_enabled(enabled)
                    .map_err(|e| map_storage_error(&e))
            })?;
        self.capture_enabled.store(enabled, Ordering::Release);
        let rev = self.advance_revision()?;
        crate::tray::notify_refresh();
        Ok(rev)
    }

    /// Applies a timed capture pause (`0` resumes), updates atomic, and refreshes tray.
    fn set_paused_until_ms(&self, duration_secs: u64, now_ms: i64) {
        let until = if duration_secs == 0 {
            0
        } else {
            now_ms.saturating_add(duration_secs.min(86_400) as i64 * 1_000)
        };
        self.paused_until_ms.store(until, Ordering::Release);
        crate::tray::notify_refresh();
    }

    /// Applies a timed capture pause (`0` resumes), advances revision, and refreshes tray.
    pub fn apply_pause_secs(&self, duration_secs: u64, now_ms: i64) -> Result<u64, WireErrorCode> {
        self.set_paused_until_ms(duration_secs, now_ms);
        self.advance_revision()
    }

    pub fn get_locale(&self) -> String {
        self.store
            .lock()
            .ok()
            .and_then(|s| s.get_locale().ok())
            .unwrap_or_else(|| "en".to_owned())
    }

    pub fn get_translation_settings(
        &self,
    ) -> (clipvaz_core::translation::TranslationPreset, String, bool) {
        self.store
            .lock()
            .ok()
            .map(|s| {
                let preset = s.get_translation_preset().unwrap_or_default();
                let lang = s
                    .get_translation_target_lang()
                    .unwrap_or_else(|_| clipvaz_core::translation::DEFAULT_TARGET_LANG.to_owned());
                let configured = s.is_translation_target_configured().unwrap_or(false);
                (preset, lang, configured)
            })
            .unwrap_or_else(|| {
                (
                    clipvaz_core::translation::TranslationPreset::default(),
                    clipvaz_core::translation::DEFAULT_TARGET_LANG.to_owned(),
                    false,
                )
            })
    }

    pub fn set_clip_source_ref(&self, clip_id: ClipId, source_ref: &str) {
        if let Ok(mut store) = self.store.lock() {
            let _ = store.set_latest_occurrence_source_ref(clip_id, source_ref);
        }
    }

    pub fn capture_source_title_enabled(&self) -> bool {
        self.capture_source_title.load(Ordering::Acquire)
    }

    pub fn set_clip_source_title(&self, clip_id: ClipId, source_title: &str) {
        if let Ok(mut store) = self.store.lock() {
            let _ = store.set_latest_occurrence_source_title(clip_id, source_title);
        }
    }

    pub fn current_revision(&self) -> u64 {
        self.revision.load(Ordering::Acquire)
    }

    pub(crate) fn advance_revision_arc(rev: &AtomicU64) -> Result<u64, WireErrorCode> {
        let mut current = rev.load(Ordering::Acquire);
        loop {
            let next = Revision(current)
                .next()
                .ok_or(WireErrorCode::LimitExceeded)?
                .0;
            match rev.compare_exchange_weak(current, next, Ordering::AcqRel, Ordering::Acquire) {
                Ok(_) => return Ok(next),
                Err(actual) => current = actual,
            }
        }
    }

    pub(crate) fn advance_revision(&self) -> Result<u64, WireErrorCode> {
        Self::advance_revision_arc(&self.revision)
    }

    fn next_nonce(&self) -> u64 {
        let raw = self.nonce_seq.fetch_add(1, Ordering::Relaxed);
        let mixed = mix64(raw);
        if mixed == 0 { 1 } else { mixed }
    }

    fn next_op_base(&self) -> u64 {
        self.op_seq.fetch_add(1_000, Ordering::Relaxed)
    }

    fn capture_mode(&self) -> CaptureMode {
        if self.capture_enabled.load(Ordering::Acquire) {
            CaptureMode::Active
        } else {
            CaptureMode::Disabled
        }
    }
}

fn mix64(mut x: u64) -> u64 {
    x = x.wrapping_add(0x9e37_79b9_7f4a_7c15);
    x = (x ^ (x >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    x ^ (x >> 31)
}

const MAX_PIPE_INSTANCES: u32 = 8;

struct ActiveSlotGuard<'a>(&'a std::sync::atomic::AtomicUsize);
impl Drop for ActiveSlotGuard<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

/// Serves up to `MAX_PIPE_INSTANCES` concurrent local clients until `stop_event` is signaled.
pub fn serve(pipe_name: &str, stop_event: HANDLE, state: &DaemonState) -> Result<(), IpcError> {
    state.set_stop_event(stop_event);
    let first_pipe = create_restricted_pipe(pipe_name, true)?;
    let accept_event = EventGuard(create_manual_event()?);
    let active_clients = std::sync::atomic::AtomicUsize::new(0);
    let mut next_pipe = Some(first_pipe);

    std::thread::scope(|scope| {
        loop {
            if active_clients.load(Ordering::Acquire) >= MAX_PIPE_INSTANCES as usize {
                let wait = unsafe { WaitForMultipleObjects(1, &stop_event, 0, 25) };
                if wait == WAIT_OBJECT_0 {
                    return Ok(());
                }
                continue;
            }
            let pipe = match next_pipe.take() {
                Some(p) => p,
                None => create_restricted_pipe(pipe_name, false)?,
            };
            match wait_for_client(pipe.0, accept_event.0, stop_event)? {
                ConnectOutcome::Stopped => return Ok(()),
                ConnectOutcome::TransientDisconnect => {
                    // Client disconnected mid-handshake/connect; reuse this instance cleanly.
                    unsafe {
                        DisconnectNamedPipe(pipe.0);
                    }
                    next_pipe = Some(pipe);
                }
                ConnectOutcome::Connected => {
                    active_clients.fetch_add(1, Ordering::AcqRel);
                    let active_ref = &active_clients;
                    let stop_raw = stop_event as usize;
                    scope.spawn(move || {
                        let _slot = ActiveSlotGuard(active_ref);
                        if let Ok(conn_ev) = create_manual_event() {
                            let ev_guard = EventGuard(conn_ev);
                            handle_connection(pipe.0, ev_guard.0, stop_raw as HANDLE, state);
                        }
                        unsafe {
                            DisconnectNamedPipe(pipe.0);
                        }
                        drop(pipe);
                    });
                }
            }
        }
    })
}

fn handle_connection(pipe: HANDLE, io_event: HANDLE, stop_event: HANDLE, state: &DaemonState) {
    let mut stream = OverlappedPipe {
        pipe,
        io_event,
        stop_event,
        idle_between_requests: true,
    };
    let mut active_nonce: Option<u64> = None;
    let mut tracker = ReplayTracker::new(state.next_op_base());

    loop {
        stream.idle_between_requests = true;
        let req: RequestEnvelope = match read_frame(&mut stream) {
            Ok(env) => env,
            Err(FrameIoError::UnexpectedEof) => return,
            Err(FrameIoError::Wire(code)) => {
                stream.idle_between_requests = false;
                let err_env = ReplyEnvelope {
                    version: PROTOCOL_VERSION,
                    connection_nonce: active_nonce.unwrap_or(0),
                    request_id: 0,
                    daemon_instance_id: state.instance_id,
                    revision: state.current_revision(),
                    reply: Reply::Error { code },
                };
                let _ = write_frame(&mut stream, &err_env);
                return;
            }
            Err(FrameIoError::Io(_)) => return,
        };

        stream.idle_between_requests = false;
        let reply = match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            process_request(&req, &mut active_nonce, &mut tracker, state)
        })) {
            Ok(rep) => rep,
            Err(_) => {
                eprintln!(
                    "clipvaz-daemon: recovered from panic in request handler (request_id={})",
                    req.request_id
                );
                ReplyEnvelope {
                    version: PROTOCOL_VERSION,
                    connection_nonce: active_nonce.unwrap_or(0),
                    request_id: req.request_id,
                    daemon_instance_id: state.instance_id,
                    revision: state.current_revision(),
                    reply: Reply::Error {
                        code: WireErrorCode::Unavailable,
                    },
                }
            }
        };
        let write_res = write_frame(&mut stream, &reply);
        if should_shutdown_after_reply(&req.request, &reply.reply) {
            if write_res.is_ok() {
                drain_pipe_before_shutdown(pipe, io_event, 500);
            }
            state.request_shutdown();
            return;
        }
        if write_res.is_err() {
            return;
        }
    }
}

/// Gives the client up to `timeout_ms` to consume the final reply and close the pipe
/// without blocking shutdown indefinitely on a frozen client.
fn drain_pipe_before_shutdown(pipe: HANDLE, io_event: HANDLE, timeout_ms: u32) {
    let _ = unsafe { ResetEvent(io_event) };
    let mut ov = OVERLAPPED {
        hEvent: io_event,
        ..Default::default()
    };
    let mut scratch = [0u8; 1];
    let mut read = 0u32;
    let ok = unsafe { ReadFile(pipe, scratch.as_mut_ptr(), 1, &mut read, &mut ov) };
    if ok == 0 && unsafe { GetLastError() } == ERROR_IO_PENDING {
        let wait = unsafe { WaitForMultipleObjects(1, &io_event, 0, timeout_ms) };
        if wait != WAIT_OBJECT_0 {
            unsafe {
                CancelIoEx(pipe, &ov);
                let mut ignored = 0u32;
                let _ = GetOverlappedResult(pipe, &ov, &mut ignored, 1);
            }
        }
    }
}

pub(crate) fn should_shutdown_after_reply(req: &Request, reply: &Reply) -> bool {
    (matches!(req, Request::QuitDaemon { .. }) && matches!(reply, Reply::MutationOk { .. }))
        || (matches!(req, Request::ApplyStagedUpdate { .. })
            && matches!(
                reply,
                Reply::UpdateStatus { status }
                    if status.phase == clipvaz_protocol::UpdatePhase::Applying
            ))
}

fn process_request(
    env: &RequestEnvelope,
    active_nonce: &mut Option<u64>,
    tracker: &mut ReplayTracker,
    state: &DaemonState,
) -> ReplyEnvelope {
    let reply_with = |nonce: u64, revision: u64, reply: Reply| ReplyEnvelope {
        version: PROTOCOL_VERSION,
        connection_nonce: nonce,
        request_id: env.request_id,
        daemon_instance_id: state.instance_id,
        revision,
        reply,
    };
    let error = |code: WireErrorCode, nonce: u64| {
        reply_with(nonce, state.current_revision(), Reply::Error { code })
    };

    if env.version != PROTOCOL_VERSION {
        return error(WireErrorCode::VersionMismatch, active_nonce.unwrap_or(0));
    }
    if let Err(code) = env.request.validate() {
        return error(code, active_nonce.unwrap_or(0));
    }

    if let Request::Handshake {
        min_version,
        max_version,
    } = &env.request
    {
        if *min_version > PROTOCOL_VERSION || *max_version < PROTOCOL_VERSION {
            return error(WireErrorCode::VersionMismatch, 0);
        }
        let nonce = state.next_nonce();
        *active_nonce = Some(nonce);
        *tracker = ReplayTracker::new(state.next_op_base());
        return reply_with(
            nonce,
            state.current_revision(),
            Reply::HandshakeOk {
                version: PROTOCOL_VERSION,
                daemon_instance_id: state.instance_id,
                connection_nonce: nonce,
            },
        );
    }

    let Some(nonce) = require_nonce(*active_nonce, env.connection_nonce) else {
        return error(WireErrorCode::PermissionDenied, 0);
    };
    let finish_mutation = |res: Result<(u64, u64), WireErrorCode>| match res {
        Ok((rev, op_id)) => reply_with(
            nonce,
            rev,
            Reply::MutationOk {
                operation_id: op_id,
            },
        ),
        Err(code) => error(code, nonce),
    };

    match &env.request {
        Request::Handshake { .. } => unreachable!(),
        Request::GetSnapshot => {
            let now_ms = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_millis() as i64;
            let locale = state
                .store
                .lock()
                .ok()
                .and_then(|s| s.get_locale().ok())
                .unwrap_or_else(|| "en".to_owned());
            reply_with(
                nonce,
                state.current_revision(),
                Reply::Snapshot {
                    capture: state.capture_mode(),
                    active_paste: state.current_active_paste(),
                    paused_until_ms: state.current_paused_until(now_ms),
                    autostart_enabled: crate::autostart::is_autostart_enabled(),
                    locale,
                },
            )
        }
        Request::Ping => reply_with(nonce, state.current_revision(), Reply::Pong),
        Request::ListClips { limit } => {
            crate::ipc_history::handle_list_clips(*limit, state, reply_with, nonce)
        }
        Request::ListClipsMostUsed { limit } => {
            crate::ipc_history::handle_list_clips_most_used(*limit, state, reply_with, nonce)
        }
        Request::ListClipsAfter { limit, cursor } => {
            crate::ipc_history::handle_list_clips_after(*limit, *cursor, state, reply_with, nonce)
        }
        Request::TrimMemory => {
            if let Ok(store) = state.store.lock() {
                store.trim_memory();
            }
            unsafe {
                let _ = windows_sys::Win32::System::Memory::SetProcessWorkingSetSizeEx(
                    windows_sys::Win32::System::Threading::GetCurrentProcess(),
                    usize::MAX,
                    usize::MAX,
                    0,
                );
            }
            reply_with(
                nonce,
                state.current_revision(),
                Reply::MutationOk { operation_id: 0 },
            )
        }
        Request::VerifyCaptureListener => {
            crate::capture::request_listener_reverify();
            reply_with(
                nonce,
                state.current_revision(),
                Reply::MutationOk { operation_id: 0 },
            )
        }
        Request::SeedOnboardingSamples { sequence } => {
            let fp = mutation_fingerprint(OP_TAG_SEED_ONBOARDING_SAMPLES, 0, 0);
            match run_mutation(
                nonce,
                *sequence,
                OP_TAG_SEED_ONBOARDING_SAMPLES,
                fp,
                tracker,
                state,
                |store| {
                    let now_ms = std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .unwrap_or_default()
                        .as_millis() as i64;
                    store.seed_onboarding_samples(now_ms).map(|_| true)
                },
            ) {
                Ok((rev, operation_id)) => {
                    reply_with(nonce, rev, Reply::MutationOk { operation_id })
                }
                Err(code) => error(code, nonce),
            }
        }
        Request::ClearOnboardingSamples { sequence } => {
            let fp = mutation_fingerprint(OP_TAG_CLEAR_ONBOARDING_SAMPLES, 0, 0);
            match run_admitted_fallible(
                AdmitSpec {
                    sequence: *sequence,
                    op_tag: OP_TAG_CLEAR_ONBOARDING_SAMPLES,
                    fingerprint: fp,
                    advance_rev: true,
                },
                tracker,
                state,
                |_rev, op| Ok((op, 0u64)),
                |operation_id| {
                    let mut store = state.store.lock().map_err(|_| WireErrorCode::Unavailable)?;
                    let removed_clips = store
                        .clear_onboarding_samples()
                        .map_err(|err| map_storage_error(&err))?;
                    Ok((operation_id, removed_clips))
                },
            ) {
                Ok((rev, (operation_id, removed_clips))) => reply_with(
                    nonce,
                    rev,
                    Reply::PruneOk {
                        operation_id,
                        removed_clips,
                        freed_bytes: 0,
                    },
                ),
                Err(code) => error(code, nonce),
            }
        }
        Request::ListClipsPage { limit, offset } => {
            crate::ipc_history::handle_list_clips_page(*limit, *offset, state, reply_with, nonce)
        }
        Request::SearchClips {
            text,
            pinned_only,
            source_app,
            since_ms,
            limit,
        } => crate::ipc_history::handle_search_clips(
            crate::ipc_history::SearchClipsArgs {
                text,
                pinned_only: *pinned_only,
                source_app: source_app.as_deref(),
                since_ms: *since_ms,
                limit: *limit,
            },
            state,
            reply_with,
            nonce,
        ),
        Request::SetPinned {
            sequence,
            clip_id,
            pinned,
        } => crate::ipc_history::handle_set_pinned(
            *sequence, *clip_id, *pinned, tracker, state, reply_with, nonce,
        ),
        Request::DeleteClip { sequence, clip_id } => crate::ipc_history::handle_delete_clip(
            *sequence, *clip_id, tracker, state, reply_with, nonce,
        ),
        Request::SetCapture { sequence, enabled } => {
            let fp = mutation_fingerprint(OP_TAG_SET_CAPTURE, 0, u8::from(*enabled));
            finish_mutation(run_admitted(
                AdmitSpec {
                    sequence: *sequence,
                    op_tag: OP_TAG_SET_CAPTURE,
                    fingerprint: fp,
                    advance_rev: false,
                },
                tracker,
                state,
                |_rev, op_id| op_id,
                |op_id| {
                    state.apply_capture_enabled(*enabled)?;
                    Ok(op_id)
                },
            ))
        }
        Request::CopyClip {
            sequence,
            clip_id,
            observed_sequence,
        } => {
            let fp = mutation_fingerprint(
                OP_TAG_COPY_CLIP,
                *clip_id,
                (*observed_sequence & 0xFF) as u8,
            );
            let args = ClipboardEffectArgs {
                sequence: *sequence,
                op_tag: OP_TAG_COPY_CLIP,
                fingerprint: fp,
                clip_id: *clip_id,
                paste_target: None,
                observed_sequence: *observed_sequence,
            };
            match run_clipboard_effect(args, tracker, state) {
                Ok((rev, status)) => reply_with(nonce, rev, Reply::PasteResult { status }),
                Err(code) => error(code, nonce),
            }
        }
        Request::PasteClip {
            sequence,
            clip_id,
            target_hwnd,
            target_pid,
            observed_sequence,
        } => {
            let fp = mutation_fingerprint(
                OP_TAG_PASTE_CLIP,
                *clip_id ^ *target_hwnd,
                (*observed_sequence & 0xFF) as u8,
            );
            let args = ClipboardEffectArgs {
                sequence: *sequence,
                op_tag: OP_TAG_PASTE_CLIP,
                fingerprint: fp,
                clip_id: *clip_id,
                paste_target: Some((*target_hwnd, *target_pid)),
                observed_sequence: *observed_sequence,
            };
            match run_clipboard_effect(args, tracker, state) {
                Ok((rev, status)) => reply_with(nonce, rev, Reply::PasteResult { status }),
                Err(code) => error(code, nonce),
            }
        }
        Request::PasteSensitiveConfirmed {
            sequence,
            clip_id,
            target_hwnd,
            target_pid,
            observed_sequence,
        } => {
            let fp = mutation_fingerprint(
                OP_TAG_PASTE_SENSITIVE,
                *clip_id ^ *target_hwnd,
                (*observed_sequence & 0xFF) as u8,
            );
            let res = run_admitted_fallible(
                AdmitSpec {
                    sequence: *sequence,
                    op_tag: OP_TAG_PASTE_SENSITIVE,
                    fingerprint: fp,
                    advance_rev: false,
                },
                tracker,
                state,
                |_rev, _op| state.current_active_paste().ok_or(WireErrorCode::Conflict),
                |operation_id| {
                    let now_ms = SystemTime::now()
                        .duration_since(UNIX_EPOCH)
                        .unwrap_or_default()
                        .as_millis() as i64;
                    let secret = if is_ram_sensitive_id(*clip_id) {
                        state
                            .ram_sensitive
                            .lock()
                            .ok()
                            .and_then(|mut r| r.get_secret(*clip_id, now_ms))
                    } else {
                        state
                            .store
                            .lock()
                            .ok()
                            .and_then(|s| s.get_clip_body(ClipId(*clip_id)).ok().flatten())
                            .map(|(body, _)| body)
                    }
                    .ok_or(WireErrorCode::NotFound)?;
                    let status = if *target_hwnd != 0 && *target_pid != 0 {
                        crate::paste::paste_sensitive_text_safe(
                            operation_id,
                            &secret,
                            *target_hwnd,
                            *target_pid,
                            *observed_sequence,
                            &state.self_copies,
                        )
                    } else {
                        copy_text_safe(
                            operation_id,
                            &secret,
                            *observed_sequence,
                            &state.self_copies,
                        )
                    };
                    if is_ram_sensitive_id(*clip_id)
                        && status.publication == clipvaz_protocol::PublicationState::Complete
                        && let Ok(mut ram) = state.ram_sensitive.lock()
                    {
                        ram.remove(*clip_id);
                        let _ = state.advance_revision();
                    }
                    state.record_paste_status(status);
                    Ok(status)
                },
            );
            match res {
                Ok((rev, status)) => reply_with(nonce, rev, Reply::PasteResult { status }),
                Err(code) => error(code, nonce),
            }
        }
        Request::PasteAsFile {
            sequence,
            clip_id,
            target_hwnd,
            target_pid,
            observed_sequence,
        } => {
            let fp = mutation_fingerprint(
                OP_TAG_PASTE_AS_FILE,
                *clip_id ^ *target_hwnd,
                (*observed_sequence & 0xFF) as u8,
            );
            let res = run_admitted_fallible(
                AdmitSpec {
                    sequence: *sequence,
                    op_tag: OP_TAG_PASTE_AS_FILE,
                    fingerprint: fp,
                    advance_rev: false,
                },
                tracker,
                state,
                |_rev, _op| state.current_active_paste().ok_or(WireErrorCode::Conflict),
                |operation_id| {
                    if is_ram_sensitive_id(*clip_id) {
                        return Err(WireErrorCode::PermissionDenied);
                    }
                    let payload = load_non_sensitive_payload(state, *clip_id)?;
                    let file_path =
                        crate::image_codec::materialize_clip_as_file(*clip_id, &payload)
                            .ok_or(WireErrorCode::InvalidInput)?;
                    let paths = vec![file_path];
                    let status = if *target_hwnd != 0 && *target_pid != 0 {
                        paste_file_list_safe(
                            operation_id,
                            &paths,
                            *target_hwnd,
                            *target_pid,
                            *observed_sequence,
                            &state.self_copies,
                        )
                    } else {
                        copy_file_list_safe(
                            operation_id,
                            &paths,
                            *observed_sequence,
                            &state.self_copies,
                        )
                    };
                    state.record_paste_status(status);
                    Ok(status)
                },
            );
            match res {
                Ok((rev, status)) => reply_with(nonce, rev, Reply::PasteResult { status }),
                Err(code) => error(code, nonce),
            }
        }
        Request::PasteText {
            sequence,
            text,
            target_hwnd,
            target_pid,
            observed_sequence,
        } => {
            if text.is_empty() || text.len() > MAX_PASTE_TEXT_BYTES {
                return error(WireErrorCode::InvalidInput, nonce);
            }
            let fp = mutation_fingerprint(
                OP_TAG_PASTE_TEXT,
                (text.len() as u64) ^ *target_hwnd,
                (*observed_sequence & 0xFF) as u8,
            );
            let res = run_admitted_fallible(
                AdmitSpec {
                    sequence: *sequence,
                    op_tag: OP_TAG_PASTE_TEXT,
                    fingerprint: fp,
                    advance_rev: false,
                },
                tracker,
                state,
                |_rev, _op| state.current_active_paste().ok_or(WireErrorCode::Conflict),
                |operation_id| {
                    let status = paste_text_safe(
                        operation_id,
                        text,
                        *target_hwnd,
                        *target_pid,
                        *observed_sequence,
                        &state.self_copies,
                    );
                    state.record_paste_status(status);
                    Ok(status)
                },
            );
            match res {
                Ok((rev, status)) => reply_with(nonce, rev, Reply::PasteResult { status }),
                Err(code) => error(code, nonce),
            }
        }
        Request::GetClearImpact => {
            crate::ipc_history::handle_get_clear_impact(state, reply_with, nonce)
        }
        Request::ClearHistory {
            sequence,
            confirmed_revision,
        } => crate::ipc_history::handle_clear_history(
            *sequence,
            *confirmed_revision,
            tracker,
            state,
            reply_with,
            nonce,
        ),
        Request::RepairFts { sequence } => {
            crate::ipc_history::handle_repair_fts(*sequence, tracker, state, reply_with, nonce)
        }
        Request::PauseCapture {
            sequence,
            duration_secs,
        } => {
            let fp = mutation_fingerprint(OP_TAG_PAUSE_CAPTURE, *duration_secs, 0);
            finish_mutation(run_admitted(
                AdmitSpec {
                    sequence: *sequence,
                    op_tag: OP_TAG_PAUSE_CAPTURE,
                    fingerprint: fp,
                    advance_rev: true,
                },
                tracker,
                state,
                |_rev, op_id| op_id,
                |operation_id| {
                    let now_ms = SystemTime::now()
                        .duration_since(UNIX_EPOCH)
                        .unwrap_or_default()
                        .as_millis() as i64;
                    state.set_paused_until_ms(*duration_secs, now_ms);
                    Ok(operation_id)
                },
            ))
        }
        Request::QuitDaemon { sequence } => {
            let fp = mutation_fingerprint(OP_TAG_QUIT_DAEMON, 0, 0);
            finish_mutation(run_admitted(
                AdmitSpec {
                    sequence: *sequence,
                    op_tag: OP_TAG_QUIT_DAEMON,
                    fingerprint: fp,
                    advance_rev: false,
                },
                tracker,
                state,
                |_rev, op_id| op_id,
                |operation_id| {
                    if !state.has_stop_event() {
                        return Err(WireErrorCode::Unavailable);
                    }
                    // Signal `stop_event` in `handle_connection` after flushing `MutationOk`.
                    Ok(operation_id)
                },
            ))
        }
        Request::SetAutostart { sequence, enabled } => {
            let fp = mutation_fingerprint(OP_TAG_SET_AUTOSTART, u64::from(*enabled), 0);
            finish_mutation(run_admitted(
                AdmitSpec {
                    sequence: *sequence,
                    op_tag: OP_TAG_SET_AUTOSTART,
                    fingerprint: fp,
                    advance_rev: true,
                },
                tracker,
                state,
                |_rev, op_id| op_id,
                |operation_id| {
                    crate::autostart::set_autostart(*enabled)
                        .map_err(|_| WireErrorCode::PermissionDenied)?;
                    Ok(operation_id)
                },
            ))
        }
        Request::UpdateClipBody {
            sequence,
            clip_id,
            body,
        } => {
            if body.is_empty() || body.len() > MAX_PASTE_TEXT_BYTES {
                return error(WireErrorCode::InvalidInput, nonce);
            }
            let fp = mutation_fingerprint(OP_TAG_UPDATE_BODY, *clip_id, (body.len() & 0xFF) as u8);
            finish_mutation(run_mutation(
                nonce,
                *sequence,
                OP_TAG_UPDATE_BODY,
                fp,
                tracker,
                state,
                |s| s.update_clip_body(ClipId(*clip_id), body),
            ))
        }
        Request::ListSessions => {
            crate::ipc_workspace::handle_list_sessions(state, reply_with, nonce)
        }
        Request::SaveSession {
            sequence,
            name,
            clip_ids,
        } => crate::ipc_workspace::handle_save_session(
            *sequence, name, clip_ids, tracker, state, reply_with, nonce,
        ),
        Request::GetSessionClips { session_id, limit } => {
            crate::ipc_workspace::handle_get_session_clips(
                *session_id,
                *limit,
                state,
                reply_with,
                nonce,
            )
        }
        Request::SetSessionLastViewed {
            sequence,
            session_id,
            clip_id,
        } => crate::ipc_workspace::handle_set_session_last_viewed(
            *sequence,
            *session_id,
            *clip_id,
            tracker,
            state,
            reply_with,
            nonce,
        ),
        Request::DeleteSession {
            sequence,
            session_id,
        } => crate::ipc_workspace::handle_delete_session(
            *sequence,
            *session_id,
            tracker,
            state,
            reply_with,
            nonce,
        ),
        Request::RenameSession {
            sequence,
            session_id,
            name,
        } => crate::ipc_workspace::handle_rename_session(
            *sequence,
            *session_id,
            name,
            tracker,
            state,
            reply_with,
            nonce,
        ),
        Request::GetClipBody { clip_id } => {
            if is_ram_sensitive_id(*clip_id) {
                return error(WireErrorCode::PermissionDenied, nonce);
            }
            let res = state
                .store
                .lock()
                .map_err(|_| WireErrorCode::Unavailable)
                .and_then(|s| {
                    s.get_clip_body(ClipId(*clip_id))
                        .map_err(|e| map_storage_error(&e))
                });
            match res {
                Ok(Some((_, true))) => error(WireErrorCode::PermissionDenied, nonce),
                Ok(Some((body, false))) if body.len() <= MAX_FRAME_BODY_BYTES - 1_024 => {
                    reply_with(nonce, state.current_revision(), Reply::ClipBody { body })
                }
                Ok(Some(_)) => error(WireErrorCode::LimitExceeded, nonce),
                Ok(None) => error(WireErrorCode::NotFound, nonce),
                Err(code) => error(code, nonce),
            }
        }
        Request::GetClipThumbnail {
            clip_id,
            max_width,
            max_height,
        } => {
            if is_ram_sensitive_id(*clip_id) {
                return error(WireErrorCode::PermissionDenied, nonce);
            }
            let res = state
                .store
                .lock()
                .map_err(|_| WireErrorCode::Unavailable)
                .and_then(|s| {
                    s.get_clip_payload(ClipId(*clip_id))
                        .map_err(|e| map_storage_error(&e))
                });
            match res {
                Ok(Some(
                    ClipPayload::Image {
                        is_sensitive: true, ..
                    }
                    | ClipPayload::Text {
                        is_sensitive: true, ..
                    }
                    | ClipPayload::RichText {
                        is_sensitive: true, ..
                    }
                    | ClipPayload::FileList {
                        is_sensitive: true, ..
                    },
                )) => error(WireErrorCode::PermissionDenied, nonce),
                Ok(Some(ClipPayload::Text { .. } | ClipPayload::RichText { .. })) => {
                    error(WireErrorCode::InvalidInput, nonce)
                }
                Ok(Some(ClipPayload::FileList {
                    paths,
                    is_sensitive: false,
                })) => {
                    let Some(first) = paths.first() else {
                        return error(WireErrorCode::InvalidInput, nonce);
                    };
                    let cat = clipvaz_core::file_list::classify_file_path(first);
                    let thumb_opt = if cat == clipvaz_core::file_list::FilePreviewCategory::Image {
                        crate::image_codec::decode_image_file_thumbnail(
                            std::path::Path::new(first),
                            *max_width,
                            *max_height,
                        )
                    } else if matches!(
                        cat,
                        clipvaz_core::file_list::FilePreviewCategory::Document
                            | clipvaz_core::file_list::FilePreviewCategory::Video
                            | clipvaz_core::file_list::FilePreviewCategory::Model3D
                    ) {
                        let byte_len = std::fs::metadata(first).map(|m| m.len()).unwrap_or(0);
                        let p = std::path::Path::new(first);
                        crate::shell_thumb::extract_shell_thumbnail(p, *max_width, *max_height)
                            .or_else(|| {
                                if cat == clipvaz_core::file_list::FilePreviewCategory::Document {
                                    crate::image_codec::extract_embedded_document_thumbnail(
                                        p,
                                        *max_width,
                                        *max_height,
                                    )
                                } else {
                                    None
                                }
                            })
                            .map(|t| (t, byte_len))
                    } else {
                        None
                    };
                    match thumb_opt {
                        Some((thumb, byte_len)) => reply_with(
                            nonce,
                            state.current_revision(),
                            Reply::ClipThumbnail {
                                width: thumb.width,
                                height: thumb.height,
                                orig_width: thumb.orig_width,
                                orig_height: thumb.orig_height,
                                byte_len,
                                bgra_premul: thumb.bgra_premul,
                            },
                        ),
                        None => error(WireErrorCode::InvalidInput, nonce),
                    }
                }
                Ok(Some(ClipPayload::Image {
                    bytes,
                    mime,
                    is_sensitive: false,
                    ..
                })) => {
                    let byte_len = bytes.len() as u64;
                    let thumb_opt = if mime == "image/x-dib" {
                        clipvaz_core::image_dib::make_thumbnail(&bytes, *max_width, *max_height)
                            .ok()
                    } else {
                        crate::image_codec::decode_encoded_image_thumbnail(
                            &bytes,
                            *max_width,
                            *max_height,
                        )
                    };
                    match thumb_opt {
                        Some(thumb) => reply_with(
                            nonce,
                            state.current_revision(),
                            Reply::ClipThumbnail {
                                width: thumb.width,
                                height: thumb.height,
                                orig_width: thumb.orig_width,
                                orig_height: thumb.orig_height,
                                byte_len,
                                bgra_premul: thumb.bgra_premul,
                            },
                        ),
                        None => error(WireErrorCode::InvalidInput, nonce),
                    }
                }
                Ok(None) => error(WireErrorCode::NotFound, nonce),
                Err(code) => error(code, nonce),
            }
        }
        Request::GetClipAnimation {
            clip_id,
            max_width,
            max_height,
        } => {
            if is_ram_sensitive_id(*clip_id) {
                return error(WireErrorCode::PermissionDenied, nonce);
            }
            let res = state
                .store
                .lock()
                .map_err(|_| WireErrorCode::Unavailable)
                .and_then(|s| {
                    s.get_clip_payload(ClipId(*clip_id))
                        .map_err(|e| map_storage_error(&e))
                });
            match res {
                Ok(Some(ClipPayload::Image {
                    bytes,
                    is_sensitive: false,
                    ..
                })) => match crate::image_codec::decode_animated_frames(
                    &bytes,
                    *max_width,
                    *max_height,
                ) {
                    Some(anim) => reply_with(
                        nonce,
                        state.current_revision(),
                        Reply::ClipAnimation {
                            width: anim.width,
                            height: anim.height,
                            orig_width: anim.orig_width,
                            orig_height: anim.orig_height,
                            delays_ms: anim.delays_ms,
                            frames_bgra: anim.frames_bgra,
                        },
                    ),
                    None => error(WireErrorCode::NotFound, nonce),
                },
                Ok(Some(ClipPayload::FileList {
                    paths,
                    is_sensitive: false,
                })) => {
                    let Some(first) = paths.first() else {
                        return error(WireErrorCode::NotFound, nonce);
                    };
                    match crate::image_codec::decode_animated_file_frames(
                        std::path::Path::new(first),
                        *max_width,
                        *max_height,
                    ) {
                        Some(anim) => reply_with(
                            nonce,
                            state.current_revision(),
                            Reply::ClipAnimation {
                                width: anim.width,
                                height: anim.height,
                                orig_width: anim.orig_width,
                                orig_height: anim.orig_height,
                                delays_ms: anim.delays_ms,
                                frames_bgra: anim.frames_bgra,
                            },
                        ),
                        None => error(WireErrorCode::NotFound, nonce),
                    }
                }
                Ok(Some(_)) => error(WireErrorCode::PermissionDenied, nonce),
                Ok(None) => error(WireErrorCode::NotFound, nonce),
                Err(code) => error(code, nonce),
            }
        }
        Request::GetClipHtml { clip_id } => {
            if is_ram_sensitive_id(*clip_id) {
                return error(WireErrorCode::PermissionDenied, nonce);
            }
            let res = state
                .store
                .lock()
                .map_err(|_| WireErrorCode::Unavailable)
                .and_then(|s| {
                    s.get_clip_html(ClipId(*clip_id))
                        .map_err(|e| map_storage_error(&e))
                });
            match res {
                Ok(Some((_, true))) => error(WireErrorCode::PermissionDenied, nonce),
                Ok(Some((Some(html), false))) if html.len() <= MAX_FRAME_BODY_BYTES - 1_024 => {
                    reply_with(nonce, state.current_revision(), Reply::ClipHtml { html })
                }
                Ok(Some((Some(_), false))) => error(WireErrorCode::LimitExceeded, nonce),
                Ok(Some((None, false))) | Ok(None) => error(WireErrorCode::NotFound, nonce),
                Err(code) => error(code, nonce),
            }
        }
        Request::GetFilePreview { clip_id } => {
            if is_ram_sensitive_id(*clip_id) {
                return error(WireErrorCode::PermissionDenied, nonce);
            }
            let res = state
                .store
                .lock()
                .map_err(|_| WireErrorCode::Unavailable)
                .and_then(|s| {
                    s.get_clip_payload(ClipId(*clip_id))
                        .map_err(|e| map_storage_error(&e))
                });
            match res {
                Ok(Some(
                    ClipPayload::FileList {
                        is_sensitive: true, ..
                    }
                    | ClipPayload::Text {
                        is_sensitive: true, ..
                    }
                    | ClipPayload::RichText {
                        is_sensitive: true, ..
                    }
                    | ClipPayload::Image {
                        is_sensitive: true, ..
                    },
                )) => error(WireErrorCode::PermissionDenied, nonce),
                Ok(Some(ClipPayload::FileList {
                    paths,
                    is_sensitive: false,
                })) => {
                    let preview = crate::image_codec::build_file_preview(&paths);
                    reply_with(
                        nonce,
                        state.current_revision(),
                        Reply::FilePreview {
                            summary: preview.summary,
                            snippet: preview.snippet,
                            has_image_thumb: preview.has_image_thumb,
                            missing_count: preview.missing_count,
                            file_count: u32::try_from(paths.len()).unwrap_or(u32::MAX),
                        },
                    )
                }
                Ok(Some(_)) => error(WireErrorCode::InvalidInput, nonce),
                Ok(None) => error(WireErrorCode::NotFound, nonce),
                Err(code) => error(code, nonce),
            }
        }
        Request::ProbeMediaMeta { clip_id } => {
            if is_ram_sensitive_id(*clip_id) {
                return error(WireErrorCode::PermissionDenied, nonce);
            }
            let res = state
                .store
                .lock()
                .map_err(|_| WireErrorCode::Unavailable)
                .and_then(|s| {
                    s.get_clip_payload(ClipId(*clip_id))
                        .map_err(|e| map_storage_error(&e))
                });
            match res {
                Ok(Some(
                    ClipPayload::FileList {
                        is_sensitive: true, ..
                    }
                    | ClipPayload::Text {
                        is_sensitive: true, ..
                    }
                    | ClipPayload::RichText {
                        is_sensitive: true, ..
                    }
                    | ClipPayload::Image {
                        is_sensitive: true, ..
                    },
                )) => error(WireErrorCode::PermissionDenied, nonce),
                Ok(Some(ClipPayload::FileList {
                    paths,
                    is_sensitive: false,
                })) => {
                    let (badge, duration_ms) = paths
                        .first()
                        .map(|p| crate::image_codec::probe_media_meta_path(p))
                        .unwrap_or((None, None));
                    reply_with(
                        nonce,
                        state.current_revision(),
                        Reply::MediaMeta {
                            clip_id: *clip_id,
                            badge,
                            duration_ms,
                        },
                    )
                }
                Ok(Some(_)) => error(WireErrorCode::InvalidInput, nonce),
                Ok(None) => error(WireErrorCode::NotFound, nonce),
                Err(code) => error(code, nonce),
            }
        }
        Request::GetFilePreviewAt {
            clip_id,
            file_index,
        } => {
            if is_ram_sensitive_id(*clip_id) {
                return error(WireErrorCode::PermissionDenied, nonce);
            }
            let res = state
                .store
                .lock()
                .map_err(|_| WireErrorCode::Unavailable)
                .and_then(|s| {
                    s.get_clip_payload(ClipId(*clip_id))
                        .map_err(|e| map_storage_error(&e))
                });
            match res {
                Ok(Some(ClipPayload::FileList {
                    is_sensitive: true, ..
                })) => error(WireErrorCode::PermissionDenied, nonce),
                Ok(Some(ClipPayload::FileList {
                    paths,
                    is_sensitive: false,
                })) => {
                    if paths.is_empty() {
                        return error(WireErrorCode::NotFound, nonce);
                    }
                    let idx = (*file_index as usize).min(paths.len() - 1);
                    let mut preview = crate::image_codec::build_file_preview(&paths[idx..idx + 1]);
                    if paths.len() > 1 {
                        preview.summary =
                            format!("{} ({}/{})", preview.summary, idx + 1, paths.len());
                    }
                    reply_with(
                        nonce,
                        state.current_revision(),
                        Reply::FilePreview {
                            summary: preview.summary,
                            snippet: preview.snippet,
                            has_image_thumb: preview.has_image_thumb,
                            missing_count: preview.missing_count,
                            file_count: u32::try_from(paths.len()).unwrap_or(u32::MAX),
                        },
                    )
                }
                Ok(Some(_)) => error(WireErrorCode::InvalidInput, nonce),
                Ok(None) => error(WireErrorCode::NotFound, nonce),
                Err(code) => error(code, nonce),
            }
        }
        Request::DetectQr { clip_id } => {
            if is_ram_sensitive_id(*clip_id) {
                return error(WireErrorCode::PermissionDenied, nonce);
            }
            let res = state
                .store
                .lock()
                .map_err(|_| WireErrorCode::Unavailable)
                .and_then(|s| {
                    s.get_clip_payload(ClipId(*clip_id))
                        .map_err(|e| map_storage_error(&e))
                });
            match res {
                Ok(Some(
                    ClipPayload::Image {
                        is_sensitive: true, ..
                    }
                    | ClipPayload::FileList {
                        is_sensitive: true, ..
                    }
                    | ClipPayload::Text {
                        is_sensitive: true, ..
                    }
                    | ClipPayload::RichText {
                        is_sensitive: true, ..
                    },
                )) => error(WireErrorCode::PermissionDenied, nonce),
                Ok(Some(payload)) => match crate::image_codec::detect_qr_from_payload(&payload) {
                    Some(text) => reply_with(
                        nonce,
                        state.current_revision(),
                        Reply::ExtractedText { text },
                    ),
                    None => error(WireErrorCode::NotFound, nonce),
                },
                Ok(None) => error(WireErrorCode::NotFound, nonce),
                Err(code) => error(code, nonce),
            }
        }
        Request::ExtractOcr { clip_id } => {
            if is_ram_sensitive_id(*clip_id) {
                return error(WireErrorCode::PermissionDenied, nonce);
            }
            let res = state
                .store
                .lock()
                .map_err(|_| WireErrorCode::Unavailable)
                .and_then(|s| {
                    s.get_clip_payload(ClipId(*clip_id))
                        .map_err(|e| map_storage_error(&e))
                });
            match res {
                Ok(Some(
                    ClipPayload::Image {
                        is_sensitive: true, ..
                    }
                    | ClipPayload::FileList {
                        is_sensitive: true, ..
                    }
                    | ClipPayload::Text {
                        is_sensitive: true, ..
                    }
                    | ClipPayload::RichText {
                        is_sensitive: true, ..
                    },
                )) => error(WireErrorCode::PermissionDenied, nonce),
                Ok(Some(payload)) => {
                    match crate::image_codec::extract_text_ocr_from_payload(*clip_id, &payload) {
                        Some(text) => {
                            if let Ok(mut s) = state.store.lock() {
                                let _ = s.index_clip_ocr_text(ClipId(*clip_id), &text);
                            }
                            reply_with(
                                nonce,
                                state.current_revision(),
                                Reply::ExtractedText { text },
                            )
                        }
                        None => error(WireErrorCode::NotFound, nonce),
                    }
                }
                Ok(None) => error(WireErrorCode::NotFound, nonce),
                Err(code) => error(code, nonce),
            }
        }
        Request::ResizeImageAsFile {
            sequence,
            clip_id,
            scale_percent,
            target_hwnd,
            target_pid,
            observed_sequence,
        } => {
            let fp = mutation_fingerprint(
                OP_TAG_RESIZE_IMAGE_FILE,
                *clip_id ^ *target_hwnd,
                (*scale_percent & 0xFF) as u8,
            );
            let res = run_admitted_fallible(
                AdmitSpec {
                    sequence: *sequence,
                    op_tag: OP_TAG_RESIZE_IMAGE_FILE,
                    fingerprint: fp,
                    advance_rev: false,
                },
                tracker,
                state,
                |_rev, _op| state.current_active_paste().ok_or(WireErrorCode::Conflict),
                |operation_id| {
                    if is_ram_sensitive_id(*clip_id) {
                        return Err(WireErrorCode::PermissionDenied);
                    }
                    let payload = load_non_sensitive_payload(state, *clip_id)?;
                    let file_path = crate::image_codec::resize_image_payload_to_png_file(
                        *clip_id,
                        &payload,
                        *scale_percent,
                    )
                    .ok_or(WireErrorCode::InvalidInput)?;
                    let paths = vec![file_path];
                    let status = if *target_hwnd != 0 && *target_pid != 0 {
                        paste_file_list_safe(
                            operation_id,
                            &paths,
                            *target_hwnd,
                            *target_pid,
                            *observed_sequence,
                            &state.self_copies,
                        )
                    } else {
                        copy_file_list_safe(
                            operation_id,
                            &paths,
                            *observed_sequence,
                            &state.self_copies,
                        )
                    };
                    state.record_paste_status(status);
                    Ok(status)
                },
            );
            match res {
                Ok((rev, status)) => reply_with(nonce, rev, Reply::PasteResult { status }),
                Err(code) => error(code, nonce),
            }
        }
        Request::GetBlacklist => {
            let defaults = crate::capture_policy::DEFAULT_EXCLUDED_APPS
                .iter()
                .map(|s| (*s).to_owned())
                .collect();
            let custom = state
                .custom_blacklist
                .read()
                .map(|g| g.clone())
                .unwrap_or_default();
            reply_with(
                nonce,
                state.current_revision(),
                Reply::Blacklist { defaults, custom },
            )
        }
        Request::SetAppBlacklisted {
            sequence,
            app_exe,
            blacklisted,
        } => {
            let Some(norm) = crate::capture_policy::normalize_app_exe(app_exe) else {
                return error(WireErrorCode::InvalidInput, nonce);
            };
            let fp = mutation_fingerprint_bytes(
                OP_TAG_SET_BLACKLIST,
                &[norm.as_bytes(), &[u8::from(*blacklisted)]],
            );
            finish_mutation(run_admitted(
                AdmitSpec {
                    sequence: *sequence,
                    op_tag: OP_TAG_SET_BLACKLIST,
                    fingerprint: fp,
                    advance_rev: true,
                },
                tracker,
                state,
                |_rev, op_id| op_id,
                |operation_id| {
                    let apps = state
                        .store
                        .lock()
                        .map_err(|_| WireErrorCode::Unavailable)
                        .and_then(|mut s| {
                            s.set_app_blacklisted(&norm, *blacklisted)
                                .map_err(|e| map_storage_error(&e))
                        })?;
                    if let Ok(mut guard) = state.custom_blacklist.write() {
                        *guard = apps;
                    }
                    Ok(operation_id)
                },
            ))
        }
        Request::GetPrivacyRules => {
            let ignore_patterns = state.ignore_patterns_snapshot();
            let default_ignored_formats = crate::capture_policy::DEFAULT_IGNORED_FORMATS
                .iter()
                .map(|s| (*s).to_owned())
                .collect();
            let custom_ignored_formats = state
                .custom_ignored_formats
                .read()
                .map(|g| g.clone())
                .unwrap_or_default();
            reply_with(
                nonce,
                state.current_revision(),
                Reply::PrivacyRules {
                    ignore_patterns,
                    default_ignored_formats,
                    custom_ignored_formats,
                },
            )
        }
        Request::SetIgnorePattern {
            sequence,
            pattern,
            enabled,
        } => {
            let Some(norm) = crate::capture_policy::normalize_ignore_pattern(pattern) else {
                return error(WireErrorCode::InvalidInput, nonce);
            };
            let fp = mutation_fingerprint_bytes(
                OP_TAG_SET_IGNORE_PATTERN,
                &[norm.as_bytes(), &[u8::from(*enabled)]],
            );
            finish_mutation(run_admitted(
                AdmitSpec {
                    sequence: *sequence,
                    op_tag: OP_TAG_SET_IGNORE_PATTERN,
                    fingerprint: fp,
                    advance_rev: true,
                },
                tracker,
                state,
                |_rev, op_id| op_id,
                |operation_id| {
                    let patterns = state
                        .store
                        .lock()
                        .map_err(|_| WireErrorCode::Unavailable)
                        .and_then(|mut s| {
                            s.set_ignore_pattern(&norm, *enabled)
                                .map_err(|e| map_storage_error(&e))
                        })?;
                    if let Ok(mut guard) = state.ignore_patterns.write() {
                        *guard = patterns;
                    }
                    Ok(operation_id)
                },
            ))
        }
        Request::SetIgnoredFormat {
            sequence,
            format_name,
            enabled,
        } => {
            let Some(norm) = crate::capture_policy::normalize_ignored_format(format_name) else {
                return error(WireErrorCode::InvalidInput, nonce);
            };
            let fp = mutation_fingerprint_bytes(
                OP_TAG_SET_IGNORED_FORMAT,
                &[norm.as_bytes(), &[u8::from(*enabled)]],
            );
            finish_mutation(run_admitted(
                AdmitSpec {
                    sequence: *sequence,
                    op_tag: OP_TAG_SET_IGNORED_FORMAT,
                    fingerprint: fp,
                    advance_rev: true,
                },
                tracker,
                state,
                |_rev, op_id| op_id,
                |operation_id| {
                    let formats = state
                        .store
                        .lock()
                        .map_err(|_| WireErrorCode::Unavailable)
                        .and_then(|mut s| {
                            s.set_ignored_format(&norm, *enabled)
                                .map_err(|e| map_storage_error(&e))
                        })?;
                    if let Ok(mut guard) = state.custom_ignored_formats.write() {
                        *guard = formats;
                    }
                    Ok(operation_id)
                },
            ))
        }
        Request::GetIgnoreNextCopy => reply_with(
            nonce,
            state.current_revision(),
            Reply::IgnoreNextCopyState {
                armed: state.is_ignore_next_copy_armed(),
            },
        ),
        Request::SetIgnoreNextCopy { sequence, armed } => {
            let fp = mutation_fingerprint(OP_TAG_IGNORE_NEXT_COPY, u64::from(*armed), 1);
            finish_mutation(run_admitted(
                AdmitSpec {
                    sequence: *sequence,
                    op_tag: OP_TAG_IGNORE_NEXT_COPY,
                    fingerprint: fp,
                    advance_rev: true,
                },
                tracker,
                state,
                |_rev, op_id| op_id,
                |operation_id| {
                    state.ignore_next_copy.store(*armed, Ordering::Release);
                    Ok(operation_id)
                },
            ))
        }
        Request::GetLanShareStatus => {
            let snap = state.lan_share.status();
            crate::ipc_lan::status_reply(nonce, state.current_revision(), snap, state, &reply_with)
        }
        Request::StartLanShareSend { sequence, clip_id } => {
            crate::ipc_lan::handle_start_lan_share_send(
                *sequence, *clip_id, tracker, state, reply_with, nonce,
            )
        }
        Request::StartLanShareReceive { sequence } => {
            crate::ipc_lan::handle_start_lan_share_receive(
                *sequence, tracker, state, reply_with, nonce,
            )
        }
        Request::ExtendLanShareTtl { sequence, add_secs } => {
            crate::ipc_lan::handle_extend_lan_share_ttl(
                *sequence, *add_secs, tracker, state, reply_with, nonce,
            )
        }
        Request::CommitLanReceivedItem {
            sequence,
            item_id,
            copy_to_clipboard,
        } => crate::ipc_lan::handle_commit_lan_received_item(
            *sequence,
            *item_id,
            *copy_to_clipboard,
            tracker,
            state,
            reply_with,
            nonce,
        ),
        Request::CommitAllLanReceivedItems { sequence } => {
            crate::ipc_lan::handle_commit_all_lan_received_items(
                *sequence, tracker, state, reply_with, nonce,
            )
        }
        Request::DiscardLanReceivedItem { sequence, item_id } => {
            crate::ipc_lan::handle_discard_lan_received_item(
                *sequence, *item_id, tracker, state, reply_with, nonce,
            )
        }
        Request::StopLanShare { sequence } => {
            crate::ipc_lan::handle_stop_lan_share(*sequence, tracker, state, reply_with, nonce)
        }
        Request::GetClipNote { clip_id } => {
            let res = state
                .store
                .lock()
                .map_err(|_| WireErrorCode::Unavailable)
                .and_then(|s| {
                    s.get_clip_note(ClipId(*clip_id))
                        .map_err(|e| map_storage_error(&e))
                });
            match res {
                Ok(Some(note)) => reply_with(
                    nonce,
                    state.current_revision(),
                    Reply::ClipNote {
                        clip_id: *clip_id,
                        note,
                    },
                ),
                Ok(None) => error(WireErrorCode::NotFound, nonce),
                Err(code) => error(code, nonce),
            }
        }
        Request::SetClipNote {
            sequence,
            clip_id,
            note,
        } => {
            if *clip_id == 0 {
                return error(WireErrorCode::InvalidInput, nonce);
            }
            let fp = mutation_fingerprint_bytes(
                OP_TAG_SET_CLIP_NOTE,
                &[&clip_id.to_le_bytes(), note.as_bytes()],
            );
            finish_mutation(run_mutation(
                nonce,
                *sequence,
                OP_TAG_SET_CLIP_NOTE,
                fp,
                tracker,
                state,
                |s| s.set_clip_note(ClipId(*clip_id), note).map(|o| o.is_some()),
            ))
        }
        Request::GetTemplateTargetApps { template_id } => {
            let res = state
                .store
                .lock()
                .map_err(|_| WireErrorCode::Unavailable)
                .and_then(|s| {
                    s.get_template_target_apps(*template_id)
                        .map_err(|e| map_storage_error(&e))
                });
            match res {
                Ok(Some(target_apps)) => reply_with(
                    nonce,
                    state.current_revision(),
                    Reply::TemplateTargetApps {
                        template_id: *template_id,
                        target_apps,
                    },
                ),
                Ok(None) => error(WireErrorCode::NotFound, nonce),
                Err(code) => error(code, nonce),
            }
        }
        Request::SetTemplateTargetApps {
            sequence,
            template_id,
            target_apps,
        } => {
            if *template_id == 0 {
                return error(WireErrorCode::InvalidInput, nonce);
            }
            let fp = mutation_fingerprint(
                OP_TAG_SET_TEMPLATE_TARGET_APPS,
                *template_id,
                target_apps.len() as u8,
            );
            finish_mutation(run_mutation(
                nonce,
                *sequence,
                OP_TAG_SET_TEMPLATE_TARGET_APPS,
                fp,
                tracker,
                state,
                |s| {
                    s.set_template_target_apps(*template_id, target_apps)
                        .map(|o| o.is_some())
                },
            ))
        }
        Request::GetSourceTitleEnabled => reply_with(
            nonce,
            state.current_revision(),
            Reply::SourceTitleSetting {
                enabled: state.capture_source_title_enabled(),
            },
        ),
        Request::SetSourceTitleEnabled { sequence, enabled } => {
            let fp = mutation_fingerprint(OP_TAG_SET_SOURCE_TITLE, u64::from(*enabled), 0);
            let res = run_mutation(
                nonce,
                *sequence,
                OP_TAG_SET_SOURCE_TITLE,
                fp,
                tracker,
                state,
                |s| {
                    s.set_capture_source_title_enabled(*enabled)?;
                    state
                        .capture_source_title
                        .store(*enabled, Ordering::Release);
                    Ok(true)
                },
            );
            finish_mutation(res)
        }
        Request::ListClipFormats { clip_id } => {
            if is_ram_sensitive_id(*clip_id) {
                return reply_with(
                    nonce,
                    state.current_revision(),
                    Reply::ClipFormats {
                        clip_id: *clip_id,
                        formats: Vec::new(),
                    },
                );
            }
            let res = state
                .store
                .lock()
                .map_err(|_| WireErrorCode::Unavailable)
                .and_then(|s| {
                    s.list_available_clip_formats(ClipId(*clip_id))
                        .map_err(|e| map_storage_error(&e))
                });
            match res {
                Ok(formats) => reply_with(
                    nonce,
                    state.current_revision(),
                    Reply::ClipFormats {
                        clip_id: *clip_id,
                        formats,
                    },
                ),
                Err(code) => error(code, nonce),
            }
        }
        Request::PasteClipFormat {
            sequence,
            clip_id,
            format_tag,
            target_hwnd,
            target_pid,
            observed_sequence,
        } => {
            if is_ram_sensitive_id(*clip_id) {
                return error(WireErrorCode::PermissionDenied, nonce);
            }
            if format_tag.is_empty() || format_tag.len() > 64 {
                return error(WireErrorCode::InvalidInput, nonce);
            }
            let fp = mutation_fingerprint_bytes(
                OP_TAG_PASTE_FORMAT,
                &[&clip_id.to_le_bytes(), format_tag.as_bytes()],
            );
            let res = run_admitted(
                AdmitSpec {
                    sequence: *sequence,
                    op_tag: OP_TAG_PASTE_FORMAT,
                    fingerprint: fp,
                    advance_rev: false,
                },
                tracker,
                state,
                |_rev, operation_id| PasteStatus {
                    operation_id,
                    pending: false,
                    publication: clipvaz_protocol::PublicationState::Unchanged,
                    insertion: clipvaz_protocol::InsertionState::NotAttempted,
                    manual_guidance_eligible: false,
                },
                |operation_id| {
                    let (text_opt, raw_opt) = state
                        .store
                        .lock()
                        .map_err(|_| WireErrorCode::Unavailable)
                        .and_then(|s| {
                            if format_tag == "text/plain" {
                                let opt = s
                                    .get_clip_body(ClipId(*clip_id))
                                    .map_err(|e| map_storage_error(&e))?;
                                return match opt {
                                    Some((_, true)) => Err(WireErrorCode::PermissionDenied),
                                    Some((b, false)) => Ok((b, None)),
                                    None => Err(WireErrorCode::NotFound),
                                };
                            }
                            if format_tag == "HTML Format" {
                                let opt = s
                                    .get_clip_html(ClipId(*clip_id))
                                    .map_err(|e| map_storage_error(&e))?;
                                return match opt {
                                    Some((Some(h), false)) if !h.is_empty() => {
                                        Ok((String::new(), Some(h.into_bytes())))
                                    }
                                    Some((_, true)) => Err(WireErrorCode::PermissionDenied),
                                    _ => Err(WireErrorCode::NotFound),
                                };
                            }
                            let blobs = s
                                .get_format_blobs(ClipId(*clip_id))
                                .map_err(|e| map_storage_error(&e))?;
                            match blobs
                                .into_iter()
                                .find(|(tag, _)| tag.eq_ignore_ascii_case(format_tag))
                            {
                                Some((_, bytes)) => Ok((String::new(), Some(bytes))),
                                None => Err(WireErrorCode::NotFound),
                            }
                        })?;
                    let status = if let Some(raw_bytes) = raw_opt {
                        crate::paste::paste_named_format_safe(
                            operation_id,
                            format_tag,
                            &raw_bytes,
                            *target_hwnd,
                            *target_pid,
                            *observed_sequence,
                            &state.self_copies,
                        )
                    } else {
                        crate::paste::paste_text_safe(
                            operation_id,
                            &text_opt,
                            *target_hwnd,
                            *target_pid,
                            *observed_sequence,
                            &state.self_copies,
                        )
                    };
                    Ok(status)
                },
            );
            match res {
                Ok((rev, status)) => reply_with(nonce, rev, Reply::PasteResult { status }),
                Err(code) => error(code, nonce),
            }
        }
        Request::GetRetentionPolicy => {
            let res = state
                .store
                .lock()
                .map_err(|_| WireErrorCode::Unavailable)
                .and_then(|s| s.get_retention_policy().map_err(|e| map_storage_error(&e)));
            match res {
                Ok((text_days, media_days, max_items)) => reply_with(
                    nonce,
                    state.current_revision(),
                    Reply::RetentionPolicy {
                        text_days,
                        media_days,
                        max_items,
                    },
                ),
                Err(code) => error(code, nonce),
            }
        }
        Request::SetRetentionPolicy {
            sequence,
            text_days,
            media_days,
            max_items,
        } => {
            let fp = mutation_fingerprint(
                OP_TAG_SET_RETENTION,
                u64::from(*text_days) ^ (u64::from(*media_days) << 16),
                (*max_items & 0xFF) as u8,
            );
            let now_ms = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_millis() as i64;
            let res = run_mutation(
                nonce,
                *sequence,
                OP_TAG_SET_RETENTION,
                fp,
                tracker,
                state,
                |s| {
                    let _ = s.set_retention_policy(*text_days, *media_days, *max_items)?;
                    let _ = s.prune_for_retention(now_ms)?;
                    Ok(true)
                },
            );
            finish_mutation(res)
        }
        Request::GetHealthReport => {
            let res = state
                .store
                .lock()
                .map_err(|_| WireErrorCode::Unavailable)
                .and_then(|s| {
                    let usage = s.get_storage_usage().map_err(|e| map_storage_error(&e))?;
                    let db_bytes = s.db_file_bytes();
                    let temp_bytes = crate::os_artifacts::dir_disk_bytes_recursive(
                        &crate::convert::convert_tmp_dir(),
                    );
                    Ok((usage, db_bytes, temp_bytes))
                });
            match res {
                Ok((u, db_bytes, temp_bytes)) => reply_with(
                    nonce,
                    state.current_revision(),
                    Reply::HealthReport {
                        db_bytes,
                        media_bytes: u.media_bytes,
                        temp_bytes,
                        daemon_ram_bytes: current_process_working_set_bytes(),
                        total_clips: u.total_clips,
                        protected_clips: u.protected_clips,
                        hotkey_conflict: crate::capture::is_hotkey_conflicted(),
                    },
                ),
                Err(code) => error(code, nonce),
            }
        }
        Request::VacuumDatabase { sequence } => {
            let fp = mutation_fingerprint(OP_TAG_VACUUM_DB, 0, 0);
            let res = run_admitted(
                AdmitSpec {
                    sequence: *sequence,
                    op_tag: OP_TAG_VACUUM_DB,
                    fingerprint: fp,
                    advance_rev: false,
                },
                tracker,
                state,
                |_rev, op_id| (op_id, 0u64, 0u64),
                |operation_id| {
                    let freed = state
                        .store
                        .lock()
                        .map_err(|_| WireErrorCode::Unavailable)
                        .and_then(|s| {
                            s.vacuum_and_checkpoint().map_err(|e| map_storage_error(&e))
                        })?;
                    Ok((operation_id, 0u64, freed))
                },
            );
            match res {
                Ok((rev, (operation_id, removed_clips, freed_bytes))) => reply_with(
                    nonce,
                    rev,
                    Reply::PruneOk {
                        operation_id,
                        removed_clips,
                        freed_bytes,
                    },
                ),
                Err(code) => error(code, nonce),
            }
        }
        Request::ClearTempCache { sequence } => {
            let fp = mutation_fingerprint(OP_TAG_CLEAR_TEMP, 0, 0);
            let res = run_admitted(
                AdmitSpec {
                    sequence: *sequence,
                    op_tag: OP_TAG_CLEAR_TEMP,
                    fingerprint: fp,
                    advance_rev: false,
                },
                tracker,
                state,
                |_rev, op_id| (op_id, 0u64, 0u64),
                |operation_id| {
                    if state
                        .convert_jobs
                        .lock()
                        .is_ok_and(|reg| reg.has_active_jobs())
                    {
                        return Err(WireErrorCode::Busy);
                    }
                    let temp_dir = crate::convert::convert_tmp_dir();
                    let (mut removed_clips, mut freed_bytes) = clear_dir_contents(&temp_dir);
                    let (upd_removed, upd_freed) = state.updater.cleanup_stale_staging_dirs(true);
                    removed_clips = removed_clips.saturating_add(upd_removed);
                    freed_bytes = freed_bytes.saturating_add(upd_freed);
                    Ok((operation_id, removed_clips, freed_bytes))
                },
            );
            match res {
                Ok((rev, (operation_id, removed_clips, freed_bytes))) => reply_with(
                    nonce,
                    rev,
                    Reply::PruneOk {
                        operation_id,
                        removed_clips,
                        freed_bytes,
                    },
                ),
                Err(code) => error(code, nonce),
            }
        }
        Request::ExportEncryptedBackup {
            sequence,
            output_path,
            passphrase,
        } => crate::ipc_backup::handle_export_encrypted_backup(
            *sequence,
            output_path,
            passphrase,
            tracker,
            state,
            reply_with,
            nonce,
        ),
        Request::ImportEncryptedBackup {
            sequence,
            input_path,
            passphrase,
        } => crate::ipc_backup::handle_import_encrypted_backup(
            *sequence, input_path, passphrase, tracker, state, reply_with, nonce,
        ),
        Request::GetStorageStats => {
            let res = state
                .store
                .lock()
                .map_err(|_| WireErrorCode::Unavailable)
                .and_then(|s| s.get_storage_usage().map_err(|e| map_storage_error(&e)));
            match res {
                Ok(u) => reply_with(
                    nonce,
                    state.current_revision(),
                    Reply::StorageStats {
                        media_bytes: u.media_bytes,
                        media_quota_mb: u.media_quota_mb,
                        total_clips: u.total_clips,
                        protected_clips: u.protected_clips,
                    },
                ),
                Err(code) => error(code, nonce),
            }
        }
        Request::SetMediaQuota { sequence, quota_mb } => {
            let fp = mutation_fingerprint(OP_TAG_SET_MEDIA_QUOTA, u64::from(*quota_mb), 0);
            let now_ms = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_millis() as i64;
            finish_mutation(run_mutation(
                nonce,
                *sequence,
                OP_TAG_SET_MEDIA_QUOTA,
                fp,
                tracker,
                state,
                |s| {
                    s.set_media_quota_mb(*quota_mb)?;
                    let _ = s.prune_for_retention(now_ms)?;
                    Ok(true)
                },
            ))
        }
        Request::PruneStorageNow { sequence } => {
            let fp = mutation_fingerprint(OP_TAG_PRUNE_STORAGE, 0, 0);
            let res = run_admitted(
                AdmitSpec {
                    sequence: *sequence,
                    op_tag: OP_TAG_PRUNE_STORAGE,
                    fingerprint: fp,
                    advance_rev: false,
                },
                tracker,
                state,
                |_rev, op_id| (op_id, 0u64, 0u64),
                |operation_id| {
                    let now_ms = SystemTime::now()
                        .duration_since(UNIX_EPOCH)
                        .unwrap_or_default()
                        .as_millis() as i64;
                    let report = state
                        .store
                        .lock()
                        .map_err(|_| WireErrorCode::Unavailable)
                        .and_then(|mut s| {
                            s.prune_for_retention(now_ms)
                                .map_err(|e| map_storage_error(&e))
                        })?;
                    if report.removed_clips > 0 {
                        let _ = state.advance_revision();
                    }
                    Ok((operation_id, report.removed_clips, report.freed_bytes))
                },
            );
            match res {
                Ok((rev, (operation_id, removed_clips, freed_bytes))) => reply_with(
                    nonce,
                    rev,
                    Reply::PruneOk {
                        operation_id,
                        removed_clips,
                        freed_bytes,
                    },
                ),
                Err(code) => error(code, nonce),
            }
        }
        Request::ListTemplates { query, limit } => crate::ipc_workspace::handle_list_templates(
            query.as_deref(),
            *limit,
            state,
            reply_with,
            nonce,
        ),
        Request::CreateTemplate {
            sequence,
            title,
            shortcut,
            category,
            tags,
            body,
        } => crate::ipc_workspace::handle_create_template(
            crate::ipc_workspace::CreateTemplateArgs {
                sequence: *sequence,
                title,
                shortcut,
                category,
                tags,
                body,
            },
            tracker,
            state,
            reply_with,
            nonce,
        ),
        Request::UpdateTemplate {
            sequence,
            template_id,
            expected_version,
            title,
            shortcut,
            category,
            tags,
            body,
        } => crate::ipc_workspace::handle_update_template(
            crate::ipc_workspace::UpdateTemplateArgs {
                sequence: *sequence,
                template_id: *template_id,
                expected_version: *expected_version,
                title,
                shortcut,
                category,
                tags,
                body,
            },
            tracker,
            state,
            reply_with,
            nonce,
        ),
        Request::DeleteTemplate {
            sequence,
            template_id,
        } => crate::ipc_workspace::handle_delete_template(
            *sequence,
            *template_id,
            tracker,
            state,
            reply_with,
            nonce,
        ),
        Request::ConvertClipToTemplate {
            sequence,
            clip_id,
            title,
            shortcut,
        } => crate::ipc_workspace::handle_convert_clip_to_template(
            crate::ipc_workspace::ConvertClipTemplateArgs {
                sequence: *sequence,
                clip_id: *clip_id,
                title,
                shortcut,
            },
            tracker,
            state,
            reply_with,
            nonce,
        ),
        Request::UseTemplate {
            sequence,
            template_id,
            expected_version,
            values,
            target_hwnd,
            target_pid,
            observed_sequence,
        } => crate::ipc_workspace::handle_use_template(
            crate::ipc_workspace::UseTemplateArgs {
                sequence: *sequence,
                template_id: *template_id,
                expected_version: *expected_version,
                values,
                target_hwnd: *target_hwnd,
                target_pid: *target_pid,
                observed_sequence: *observed_sequence,
            },
            tracker,
            state,
            reply_with,
            nonce,
        ),
        Request::SetLocale { sequence, locale } => {
            let fp = mutation_fingerprint(
                OP_TAG_SET_LOCALE,
                locale.len() as u64,
                locale.as_bytes().first().copied().unwrap_or(0),
            );
            finish_mutation(run_mutation(
                nonce,
                *sequence,
                OP_TAG_SET_LOCALE,
                fp,
                tracker,
                state,
                |s| {
                    s.set_locale(locale)?;
                    crate::tray::notify_refresh();
                    Ok(true)
                },
            ))
        }
        Request::ExportConfigPack => {
            let res = state
                .store
                .lock()
                .map_err(|_| WireErrorCode::Unavailable)
                .and_then(|s| {
                    s.export_config_pack_json()
                        .map_err(|e| map_storage_error(&e))
                });
            match res {
                Ok(json) => reply_with(nonce, state.current_revision(), Reply::ConfigPack { json }),
                Err(code) => error(code, nonce),
            }
        }
        Request::ImportConfigPack { sequence, json } => {
            let fp = mutation_fingerprint_str(OP_TAG_IMPORT_CONFIG, json);
            let res = run_admitted_fallible(
                AdmitSpec {
                    sequence: *sequence,
                    op_tag: OP_TAG_IMPORT_CONFIG,
                    fingerprint: fp,
                    advance_rev: true,
                },
                tracker,
                state,
                |_rev, _op| Err(WireErrorCode::Conflict),
                |operation_id| {
                    let now_ms = SystemTime::now()
                        .duration_since(UNIX_EPOCH)
                        .unwrap_or_default()
                        .as_millis() as i64;
                    let rep = state
                        .store
                        .lock()
                        .map_err(|_| WireErrorCode::Unavailable)
                        .and_then(|mut s| {
                            s.import_config_pack_json(json, now_ms)
                                .map_err(map_template_error)
                        })?;
                    if let Ok(mut bl) = state.custom_blacklist.write() {
                        *bl = rep.custom_blacklist;
                    }
                    crate::paste::set_shift_insert_apps(rep.shift_insert_apps);
                    Ok((operation_id, rep.templates_imported, rep.blacklist_imported))
                },
            );
            match res {
                Ok((rev, (operation_id, templates_imported, blacklist_imported))) => reply_with(
                    nonce,
                    rev,
                    Reply::ConfigImported {
                        operation_id,
                        templates_imported,
                        blacklist_imported,
                    },
                ),
                Err(code) => error(code, nonce),
            }
        }
        Request::GetMediaToolsSettings => {
            let Ok(store) = state.store.lock() else {
                return error(WireErrorCode::Unavailable, nonce);
            };
            match store.get_media_tools_settings() {
                Ok((default_max_dim, default_image_format, pdf_mode)) => reply_with(
                    nonce,
                    state.current_revision(),
                    Reply::MediaToolsSettings {
                        default_max_dim,
                        default_image_format,
                        pdf_mode,
                    },
                ),
                Err(_) => error(WireErrorCode::Unavailable, nonce),
            }
        }
        Request::SetMediaToolsSettings {
            sequence,
            default_max_dim,
            default_image_format,
            pdf_mode,
        } => {
            let fp = mutation_fingerprint_bytes(
                OP_TAG_SET_MEDIA_TOOLS_SETTINGS,
                &[
                    &default_max_dim.to_le_bytes(),
                    default_image_format.as_bytes(),
                    pdf_mode.as_bytes(),
                ],
            );
            match run_admitted_fallible(
                AdmitSpec {
                    sequence: *sequence,
                    op_tag: OP_TAG_SET_MEDIA_TOOLS_SETTINGS,
                    fingerprint: fp,
                    advance_rev: false,
                },
                tracker,
                state,
                |_rev, _op| {
                    let store = state.store.lock().map_err(|_| WireErrorCode::Unavailable)?;
                    store
                        .get_media_tools_settings()
                        .map_err(|_| WireErrorCode::Unavailable)
                },
                |_op| {
                    let mut store = state.store.lock().map_err(|_| WireErrorCode::Unavailable)?;
                    store
                        .set_media_tools_settings(*default_max_dim, default_image_format, pdf_mode)
                        .map_err(|_| WireErrorCode::Unavailable)
                },
            ) {
                Ok((rev, (dim, fmt, pdf))) => reply_with(
                    nonce,
                    rev,
                    Reply::MediaToolsSettings {
                        default_max_dim: dim,
                        default_image_format: fmt,
                        pdf_mode: pdf,
                    },
                ),
                Err(code) => error(code, nonce),
            }
        }
        Request::GetOcrSettings => {
            crate::ipc_addons::handle_get_ocr_settings(state, reply_with, nonce)
        }
        Request::SetOcrSettings {
            sequence,
            default_engine,
            auto_fallback,
        } => crate::ipc_addons::handle_set_ocr_settings(
            *sequence,
            default_engine,
            *auto_fallback,
            tracker,
            state,
            reply_with,
            nonce,
        ),
        Request::InstallOcrAddon => reply_with(
            nonce,
            state.current_revision(),
            Reply::AddonInstallStatus {
                status: crate::ocr_addon::start_ocr_addon_install(),
            },
        ),
        Request::PollOcrAddonInstall => reply_with(
            nonce,
            state.current_revision(),
            Reply::AddonInstallStatus {
                status: crate::ocr_addon::poll_ocr_addon_install(),
            },
        ),
        Request::CancelOcrAddonInstall => reply_with(
            nonce,
            state.current_revision(),
            Reply::AddonInstallStatus {
                status: crate::ocr_addon::cancel_ocr_addon_install(),
            },
        ),
        Request::CancelRequest { request_id: _ } => reply_with(
            nonce,
            state.current_revision(),
            Reply::MutationOk { operation_id: 0 },
        ),
        Request::RemoveOcrAddon { sequence } => {
            crate::ipc_addons::handle_remove_ocr_addon(*sequence, tracker, state, reply_with, nonce)
        }
        Request::ExtractOcrStructured {
            clip_id,
            engine_override,
        } => {
            if is_ram_sensitive_id(*clip_id) {
                return error(WireErrorCode::PermissionDenied, nonce);
            }
            let (res, ocr_prefs) = match state.store.lock() {
                Ok(s) => (
                    s.get_clip_payload(ClipId(*clip_id))
                        .map_err(|e| map_storage_error(&e)),
                    s.get_ocr_settings()
                        .unwrap_or_else(|_| ("auto".to_owned(), true)),
                ),
                Err(_) => return error(WireErrorCode::Unavailable, nonce),
            };
            match res {
                Ok(Some(
                    ClipPayload::Image {
                        is_sensitive: true, ..
                    }
                    | ClipPayload::FileList {
                        is_sensitive: true, ..
                    }
                    | ClipPayload::Text {
                        is_sensitive: true, ..
                    }
                    | ClipPayload::RichText {
                        is_sensitive: true, ..
                    },
                )) => error(WireErrorCode::PermissionDenied, nonce),
                Ok(Some(payload)) => {
                    match crate::image_codec::extract_structured_ocr_from_payload(
                        *clip_id,
                        &payload,
                        engine_override.as_deref(),
                        &ocr_prefs.0,
                        ocr_prefs.1,
                    ) {
                        Some(doc) => {
                            let plain: String = doc
                                .lines
                                .iter()
                                .map(|line| {
                                    line.words
                                        .iter()
                                        .map(|w| w.text.as_str())
                                        .collect::<Vec<_>>()
                                        .join(" ")
                                })
                                .filter(|l| !l.trim().is_empty())
                                .collect::<Vec<_>>()
                                .join("\n");
                            if !plain.is_empty()
                                && let Ok(mut s) = state.store.lock()
                            {
                                let _ = s.index_clip_ocr_text(ClipId(*clip_id), &plain);
                            }
                            reply_with(
                                nonce,
                                state.current_revision(),
                                Reply::OcrStructured { doc },
                            )
                        }
                        None => error(WireErrorCode::NotFound, nonce),
                    }
                }
                Ok(None) => error(WireErrorCode::NotFound, nonce),
                Err(code) => error(code, nonce),
            }
        }
        Request::ResizeImageMaxDim {
            sequence,
            clip_id,
            max_dim,
            format,
        } => {
            if is_ram_sensitive_id(*clip_id) {
                return error(WireErrorCode::PermissionDenied, nonce);
            }
            let norm_fmt = clipvaz_core::image_dib::normalize_image_format(format);
            let fp = mutation_fingerprint_bytes(
                OP_TAG_RESIZE_IMAGE_MAX_DIM,
                &[
                    &clip_id.to_le_bytes(),
                    &max_dim.to_le_bytes(),
                    norm_fmt.as_bytes(),
                ],
            );
            match run_admitted_fallible(
                AdmitSpec {
                    sequence: *sequence,
                    op_tag: OP_TAG_RESIZE_IMAGE_MAX_DIM,
                    fingerprint: fp,
                    advance_rev: false,
                },
                tracker,
                state,
                |_rev, _op| Err(WireErrorCode::Conflict),
                |_op| {
                    let payload = {
                        let store = state.store.lock().map_err(|_| WireErrorCode::Unavailable)?;
                        match store.get_clip_payload(ClipId(*clip_id)) {
                            Ok(Some(p)) => p,
                            Ok(None) => return Err(WireErrorCode::NotFound),
                            Err(_) => return Err(WireErrorCode::Unavailable),
                        }
                    };
                    crate::image_codec::resize_image_payload_max_dim(
                        *clip_id, &payload, *max_dim, norm_fmt,
                    )
                    .ok_or(WireErrorCode::InvalidInput)
                },
            ) {
                Ok((rev, (path, original_bytes, output_bytes, width, height))) => reply_with(
                    nonce,
                    rev,
                    Reply::ImageResized {
                        path,
                        original_bytes,
                        output_bytes,
                        width,
                        height,
                        format: norm_fmt.to_owned(),
                    },
                ),
                Err(code) => error(code, nonce),
            }
        }
        Request::StartConvertJob {
            sequence,
            job_id,
            kind,
            input_paths,
            range_arg,
            start_arg,
            end_arg,
            allow_remote,
        } => crate::ipc_convert::handle_start_convert_job(
            crate::ipc_convert::StartConvertArgs {
                sequence: *sequence,
                job_id: *job_id,
                kind: *kind,
                input_paths,
                range_arg,
                start_arg,
                end_arg,
                allow_remote: *allow_remote,
            },
            tracker,
            state,
            reply_with,
            nonce,
        ),
        Request::PollConvertJob { job_id } => {
            crate::ipc_convert::handle_poll_convert_job(*job_id, state, reply_with, nonce)
        }
        Request::CancelConvertJob { sequence, job_id } => {
            crate::ipc_convert::handle_cancel_convert_job(
                *sequence, *job_id, tracker, state, reply_with, nonce,
            )
        }
        Request::SaveConvertNextToOriginal {
            sequence,
            job_id,
            original_path,
            suffix,
        } => crate::ipc_convert::handle_save_convert_next_to_original(
            crate::ipc_convert::SaveConvertNextArgs {
                sequence: *sequence,
                job_id: *job_id,
                original_path,
                suffix,
            },
            tracker,
            state,
            reply_with,
            nonce,
        ),
        Request::ProbeFfmpegTier3 => {
            crate::ipc_convert::handle_probe_ffmpeg(state, reply_with, nonce)
        }
        Request::InstallFfmpegAddon => reply_with(
            nonce,
            state.current_revision(),
            Reply::AddonInstallStatus {
                status: crate::ffmpeg_addon::start_ffmpeg_addon_install(),
            },
        ),
        Request::PollFfmpegAddonInstall => reply_with(
            nonce,
            state.current_revision(),
            Reply::AddonInstallStatus {
                status: crate::ffmpeg_addon::poll_ffmpeg_addon_install(),
            },
        ),
        Request::CancelFfmpegAddonInstall => reply_with(
            nonce,
            state.current_revision(),
            Reply::AddonInstallStatus {
                status: crate::ffmpeg_addon::cancel_ffmpeg_addon_install(),
            },
        ),
        Request::RemoveFfmpegAddon { sequence } => crate::ipc_convert::handle_remove_ffmpeg_addon(
            *sequence, tracker, state, reply_with, nonce,
        ),
        Request::GetUpdateStatus => reply_with(
            nonce,
            state.current_revision(),
            Reply::UpdateStatus {
                status: state.updater.snapshot(&state.store),
            },
        ),
        Request::SetAutoUpdateEnabled { sequence, enabled } => {
            let fp = mutation_fingerprint(OP_TAG_SET_AUTO_UPDATE_ENABLED, u64::from(*enabled), 0);
            match run_admitted_fallible(
                AdmitSpec {
                    sequence: *sequence,
                    op_tag: OP_TAG_SET_AUTO_UPDATE_ENABLED,
                    fingerprint: fp,
                    advance_rev: false,
                },
                tracker,
                state,
                |_rev, _op| Ok(state.updater.snapshot(&state.store)),
                |_op| {
                    let mut store = state.store.lock().map_err(|_| WireErrorCode::Unavailable)?;
                    store
                        .set_auto_update_enabled(*enabled)
                        .map_err(|_| WireErrorCode::Unavailable)?;
                    drop(store);
                    Ok(state.updater.snapshot(&state.store))
                },
            ) {
                Ok((rev, status)) => reply_with(nonce, rev, Reply::UpdateStatus { status }),
                Err(code) => error(code, nonce),
            }
        }
        Request::CheckForUpdates => reply_with(
            nonce,
            state.current_revision(),
            Reply::UpdateStatus {
                status: state
                    .updater
                    .start_check(std::sync::Arc::clone(&state.store)),
            },
        ),
        Request::StartUpdateDownload => reply_with(
            nonce,
            state.current_revision(),
            Reply::UpdateStatus {
                status: state.updater.start_download(&state.store),
            },
        ),
        Request::CancelUpdate => reply_with(
            nonce,
            state.current_revision(),
            Reply::UpdateStatus {
                status: state.updater.cancel(&state.store),
            },
        ),
        Request::ApplyStagedUpdate { sequence, ui_pid } => {
            let fp = mutation_fingerprint(
                OP_TAG_APPLY_STAGED_UPDATE,
                u64::from(ui_pid.unwrap_or(0)),
                0,
            );
            match run_admitted_fallible(
                AdmitSpec {
                    sequence: *sequence,
                    op_tag: OP_TAG_APPLY_STAGED_UPDATE,
                    fingerprint: fp,
                    advance_rev: false,
                },
                tracker,
                state,
                |_rev, _op| Ok(state.updater.snapshot(&state.store)),
                |_op| {
                    state
                        .updater
                        .apply_staged(&state.store, state.has_stop_event(), *ui_pid)
                },
            ) {
                Ok((rev, status)) => reply_with(nonce, rev, Reply::UpdateStatus { status }),
                Err(code) => error(code, nonce),
            }
        }
        Request::ListWorkspaces => {
            crate::ipc_workspace::handle_list_workspaces(state, reply_with, nonce)
        }
        Request::SwitchWorkspace {
            sequence,
            workspace_id,
        } => crate::ipc_workspace::handle_switch_workspace(
            *sequence,
            workspace_id,
            tracker,
            state,
            reply_with,
            nonce,
        ),
        Request::UpsertWorkspace {
            sequence,
            id,
            name,
            accent_color,
        } => crate::ipc_workspace::handle_upsert_workspace(
            crate::ipc_workspace::UpsertWorkspaceArgs {
                sequence: *sequence,
                id: id.as_deref(),
                name,
                accent_color,
            },
            tracker,
            state,
            reply_with,
            nonce,
        ),
        Request::DeleteWorkspace {
            sequence,
            workspace_id,
            reassign_to_default,
        } => crate::ipc_workspace::handle_delete_workspace(
            *sequence,
            workspace_id,
            *reassign_to_default,
            tracker,
            state,
            reply_with,
            nonce,
        ),
        Request::MoveClipWorkspace {
            sequence,
            clip_id,
            target_workspace_id,
        } => crate::ipc_workspace::handle_move_clip_workspace(
            *sequence,
            *clip_id,
            target_workspace_id,
            tracker,
            state,
            reply_with,
            nonce,
        ),
        Request::ToggleItemGlobal {
            sequence,
            is_template,
            item_id,
            is_global,
        } => crate::ipc_workspace::handle_toggle_item_global(
            crate::ipc_workspace::ToggleItemGlobalArgs {
                sequence: *sequence,
                is_template: *is_template,
                item_id: *item_id,
                is_global: *is_global,
            },
            tracker,
            state,
            reply_with,
            nonce,
        ),
        Request::SetPresentationMode {
            sequence,
            active,
            allow_pins_templates,
        } => crate::ipc_workspace::handle_set_presentation_mode(
            *sequence,
            *active,
            *allow_pins_templates,
            tracker,
            state,
            reply_with,
            nonce,
        ),
        Request::CompressPdf {
            sequence,
            input_path,
        } => {
            if input_path.is_empty() || input_path.len() > 2048 {
                return error(WireErrorCode::InvalidInput, nonce);
            }
            let fp = mutation_fingerprint_str(OP_TAG_COMPRESS_PDF, input_path);
            let res = run_admitted_fallible(
                AdmitSpec {
                    sequence: *sequence,
                    op_tag: OP_TAG_COMPRESS_PDF,
                    fingerprint: fp,
                    advance_rev: false,
                },
                tracker,
                state,
                |_rev, _op| Err(WireErrorCode::Conflict),
                |operation_id| {
                    let compact_mode = state
                        .store
                        .lock()
                        .ok()
                        .and_then(|s| s.get_media_tools_settings().ok())
                        .is_some_and(|(_, _, mode)| mode == "compact");
                    let out = crate::pdf_compress::compress_pdf_file_with_mode(
                        std::path::Path::new(input_path),
                        compact_mode,
                        None,
                    )
                    .map_err(|err| match err {
                        crate::pdf_compress::PdfCompressError::Encrypted => {
                            WireErrorCode::PermissionDenied
                        }
                        crate::pdf_compress::PdfCompressError::TooLarge => {
                            WireErrorCode::LimitExceeded
                        }
                        crate::pdf_compress::PdfCompressError::NotFound => WireErrorCode::NotFound,
                        crate::pdf_compress::PdfCompressError::InvalidPdf
                        | crate::pdf_compress::PdfCompressError::IoFailed => {
                            WireErrorCode::InvalidInput
                        }
                    })?;
                    Ok((operation_id, out))
                },
            );
            match res {
                Ok((rev, (operation_id, out))) => reply_with(
                    nonce,
                    rev,
                    Reply::PdfCompressed {
                        operation_id,
                        original_bytes: out.original_bytes,
                        output_bytes: out.output_bytes,
                        output_path: out.output_path,
                        smaller: out.smaller,
                    },
                ),
                Err(code) => error(code, nonce),
            }
        }
        Request::GetShiftInsertApps => reply_with(
            nonce,
            state.current_revision(),
            Reply::ShiftInsertApps {
                apps: crate::paste::get_shift_insert_apps(),
            },
        ),
        Request::SetAppShiftInsert {
            sequence,
            app_exe,
            enabled,
        } => {
            let Some(norm) = crate::capture_policy::normalize_app_exe(app_exe) else {
                return error(WireErrorCode::InvalidInput, nonce);
            };
            let fp = mutation_fingerprint_bytes(
                OP_TAG_SET_SHIFT_INSERT,
                &[norm.as_bytes(), &[u8::from(*enabled)]],
            );
            finish_mutation(run_admitted(
                AdmitSpec {
                    sequence: *sequence,
                    op_tag: OP_TAG_SET_SHIFT_INSERT,
                    fingerprint: fp,
                    advance_rev: true,
                },
                tracker,
                state,
                |_rev, op_id| op_id,
                |operation_id| {
                    let updated = state
                        .store
                        .lock()
                        .map_err(|_| WireErrorCode::Unavailable)
                        .and_then(|mut s| {
                            s.set_app_shift_insert(&norm, *enabled)
                                .map_err(|e| map_storage_error(&e))
                        })?;
                    crate::paste::set_shift_insert_apps(updated);
                    Ok(operation_id)
                },
            ))
        }
        Request::PrepareDragExport { clip_id } => {
            if is_ram_sensitive_id(*clip_id) {
                return error(WireErrorCode::PermissionDenied, nonce);
            }
            let payload_res = state
                .store
                .lock()
                .map_err(|_| WireErrorCode::Unavailable)
                .and_then(|s| {
                    s.get_clip_payload(ClipId(*clip_id))
                        .map_err(|e| map_storage_error(&e))
                });
            match payload_res {
                Ok(Some(payload)) => {
                    let is_sens = match &payload {
                        ClipPayload::Text { is_sensitive, .. }
                        | ClipPayload::RichText { is_sensitive, .. }
                        | ClipPayload::Image { is_sensitive, .. }
                        | ClipPayload::FileList { is_sensitive, .. } => *is_sensitive,
                    };
                    if is_sens {
                        return error(WireErrorCode::PermissionDenied, nonce);
                    }
                    match crate::image_codec::stage_drag_export(*clip_id, &payload) {
                        Some((text, file_path)) => reply_with(
                            nonce,
                            state.current_revision(),
                            Reply::DragExportReady { text, file_path },
                        ),
                        None => error(WireErrorCode::InvalidInput, nonce),
                    }
                }
                Ok(None) => error(WireErrorCode::NotFound, nonce),
                Err(code) => error(code, nonce),
            }
        }
        Request::GetHotkeySettings => reply_with(
            nonce,
            state.current_revision(),
            Reply::HotkeySettings {
                preset: state.get_hotkey_preset(),
                win_v_override: crate::autostart::is_win_v_override_enabled(),
                hotkey_conflict: crate::capture::is_hotkey_conflicted(),
            },
        ),
        Request::ProbeHotkeyConflicts => reply_with(
            nonce,
            state.current_revision(),
            Reply::HotkeyConflicts {
                conflicted_presets: crate::capture::probe_hotkey_conflicts(),
            },
        ),
        Request::SetHotkeyPreset { sequence, preset } => {
            let fp = mutation_fingerprint(
                OP_TAG_SET_HOTKEY,
                preset.len() as u64,
                preset.as_bytes().first().copied().unwrap_or(0),
            );
            let res = run_mutation(
                nonce,
                *sequence,
                OP_TAG_SET_HOTKEY,
                fp,
                tracker,
                state,
                |s| {
                    let norm = s.set_hotkey_preset(preset)?;
                    crate::capture::reload_global_hotkey(&norm);
                    crate::tray::notify_refresh();
                    Ok(true)
                },
            );
            finish_mutation(res)
        }
        Request::SetWinVOverride { sequence, enabled } => {
            let fp = mutation_fingerprint(OP_TAG_SET_WIN_V, 0, u8::from(*enabled));
            let res = run_mutation(
                nonce,
                *sequence,
                OP_TAG_SET_WIN_V,
                fp,
                tracker,
                state,
                |s| {
                    let applied = crate::autostart::set_win_v_override(*enabled).map_err(|_| {
                        StorageError::InvariantViolation("registry win+v override failed")
                    })?;
                    if applied {
                        let _ = s.set_hotkey_preset("win_v");
                        crate::capture::reload_global_hotkey("win_v");
                    } else if s.get_hotkey_preset().ok().as_deref() == Some("win_v") {
                        let _ = s.set_hotkey_preset("alt_v");
                        crate::capture::reload_global_hotkey("alt_v");
                    }
                    crate::tray::notify_refresh();
                    Ok(true)
                },
            );
            finish_mutation(res)
        }
        Request::GetTranslationSettings => {
            crate::ipc_addons::handle_get_translation_settings(state, reply_with, nonce)
        }
        Request::SetTranslationSettings {
            sequence,
            preset,
            default_target_lang,
        } => crate::ipc_addons::handle_set_translation_settings(
            *sequence,
            preset,
            default_target_lang,
            tracker,
            state,
            reply_with,
            nonce,
        ),
        Request::StartTranslateClip {
            clip_id,
            target_lang,
            preset_override,
            text_override,
        } => crate::ipc_addons::handle_start_translate_clip(
            *clip_id,
            target_lang.as_deref(),
            preset_override.as_deref(),
            text_override.as_deref(),
            state,
            reply_with,
            nonce,
        ),
        Request::PollTranslateJob { job_id } => match state.translate_jobs.poll_job(*job_id) {
            Some(job) => reply_with(
                nonce,
                state.current_revision(),
                Reply::TranslationJobStatus { job },
            ),
            None => error(WireErrorCode::NotFound, nonce),
        },
        Request::CancelTranslateJob { job_id } => match state.translate_jobs.cancel_job(*job_id) {
            Some(job) => reply_with(
                nonce,
                state.current_revision(),
                Reply::TranslationJobStatus { job },
            ),
            None => error(WireErrorCode::NotFound, nonce),
        },
        Request::InstallTranslationAddon {
            preset,
            target_lang,
        } => crate::ipc_addons::handle_install_translation_addon(
            preset,
            target_lang.as_deref(),
            state,
            reply_with,
            nonce,
        ),
        Request::PollAddonInstall => reply_with(
            nonce,
            state.current_revision(),
            Reply::AddonInstallStatus {
                status: state.addon_installer.poll(),
            },
        ),
        Request::CancelAddonInstall => reply_with(
            nonce,
            state.current_revision(),
            Reply::AddonInstallStatus {
                status: state.addon_installer.cancel(),
            },
        ),
        Request::RemoveTranslationAddon { sequence, preset } => {
            crate::ipc_addons::handle_remove_translation_addon(
                *sequence,
                preset.as_deref(),
                tracker,
                state,
                reply_with,
                nonce,
            )
        }
        Request::EgressGet { url, max_bytes } => {
            let cancel = std::sync::atomic::AtomicBool::new(false);
            let policy = crate::egress::EgressPolicy::preview_get(*max_bytes as u64);
            match crate::egress::fetch_bounded(url, &policy, &cancel) {
                Ok(body) => reply_with(
                    nonce,
                    state.current_revision(),
                    Reply::EgressBytes { status: 200, body },
                ),
                Err(crate::egress::EgressError::HttpStatus(status)) => reply_with(
                    nonce,
                    state.current_revision(),
                    Reply::EgressBytes {
                        status,
                        body: Vec::new(),
                    },
                ),
                Err(crate::egress::EgressError::BlockedHost) => {
                    error(WireErrorCode::PermissionDenied, nonce)
                }
                Err(crate::egress::EgressError::TooLarge) => {
                    error(WireErrorCode::LimitExceeded, nonce)
                }
                Err(crate::egress::EgressError::InvalidUrl)
                | Err(crate::egress::EgressError::InvalidHeader) => {
                    error(WireErrorCode::InvalidInput, nonce)
                }
                Err(_) => error(WireErrorCode::Unavailable, nonce),
            }
        }
        Request::EgressAiPost {
            endpoint_url,
            api_key,
            body,
            allow_private_ips,
        } => {
            let cancel = std::sync::atomic::AtomicBool::new(false);
            let policy = crate::egress::EgressPolicy::ai_post(*allow_private_ips);
            let bearer = if api_key.trim().is_empty() {
                None
            } else {
                Some(api_key.as_str())
            };
            match crate::egress::post_json_bounded(endpoint_url, bearer, body, &policy, &cancel) {
                Ok(resp_body) => reply_with(
                    nonce,
                    state.current_revision(),
                    Reply::EgressBytes {
                        status: 200,
                        body: resp_body,
                    },
                ),
                Err(crate::egress::EgressError::HttpStatus(status)) => reply_with(
                    nonce,
                    state.current_revision(),
                    Reply::EgressBytes {
                        status,
                        body: Vec::new(),
                    },
                ),
                Err(crate::egress::EgressError::InvalidHeader)
                | Err(crate::egress::EgressError::InvalidUrl) => {
                    error(WireErrorCode::InvalidInput, nonce)
                }
                Err(crate::egress::EgressError::BlockedHost) => {
                    error(WireErrorCode::PermissionDenied, nonce)
                }
                Err(crate::egress::EgressError::TooLarge) => {
                    error(WireErrorCode::LimitExceeded, nonce)
                }
                Err(_) => error(WireErrorCode::Unavailable, nonce),
            }
        }
        Request::RunImageOcr { image_bytes } => {
            match crate::image_codec::run_ocr_on_bytes(image_bytes) {
                Ok(text) => reply_with(nonce, state.current_revision(), Reply::OcrText { text }),
                Err(code) => error(code, nonce),
            }
        }
    }
}

pub(crate) fn local_date_time_snapshot() -> (String, String) {
    let mut st: SYSTEMTIME = unsafe { std::mem::zeroed() };
    unsafe { GetLocalTime(&mut st) };
    (
        format!("{:04}-{:02}-{:02}", st.wYear, st.wMonth, st.wDay),
        format!("{:02}:{:02}", st.wHour, st.wMinute),
    )
}

pub(crate) fn local_weekday_name() -> &'static str {
    let mut st: SYSTEMTIME = unsafe { std::mem::zeroed() };
    unsafe { GetLocalTime(&mut st) };
    match st.wDayOfWeek {
        0 => "Sunday",
        1 => "Monday",
        2 => "Tuesday",
        3 => "Wednesday",
        4 => "Thursday",
        5 => "Friday",
        6 => "Saturday",
        _ => "Sunday",
    }
}

pub(crate) fn to_template_dto(rec: TemplateRecord) -> TemplateDto {
    let (variables, uses_clip) = parse_template(&rec.body)
        .map(|p| (p.variables, p.uses_clip))
        .unwrap_or_default();
    TemplateDto {
        id: rec.id,
        title: rec.title,
        shortcut: rec.shortcut,
        version: rec.version,
        category: rec.category,
        tags: rec.tags,
        body: rec.body,
        updated_ms: rec.updated_ms,
        variables,
        uses_clip,
        workspace_id: rec.workspace_id,
        is_global: rec.is_global,
    }
}

pub(crate) fn map_workspace_error(err: crate::workspace_store::WorkspaceError) -> WireErrorCode {
    use crate::workspace_store::WorkspaceError;
    match err {
        WorkspaceError::InvalidInput | WorkspaceError::CannotDeleteDefault => {
            WireErrorCode::InvalidInput
        }
        WorkspaceError::LimitReached => WireErrorCode::LimitExceeded,
        WorkspaceError::NotFound => WireErrorCode::NotFound,
        WorkspaceError::Conflict => WireErrorCode::Conflict,
        WorkspaceError::Storage(e) => map_storage_error(&e),
    }
}

pub(crate) fn map_template_error(err: TemplateStoreError) -> WireErrorCode {
    match err {
        TemplateStoreError::InvalidInput => WireErrorCode::InvalidInput,
        TemplateStoreError::NotFound => WireErrorCode::NotFound,
        TemplateStoreError::Conflict => WireErrorCode::Conflict,
        TemplateStoreError::PermissionDenied => WireErrorCode::PermissionDenied,
        TemplateStoreError::Storage(e) => map_storage_error(&e),
    }
}

struct ClipboardEffectArgs {
    sequence: u64,
    op_tag: u16,
    fingerprint: u64,
    clip_id: u64,
    paste_target: Option<(u64, u32)>,
    observed_sequence: u32,
}

fn run_clipboard_effect(
    args: ClipboardEffectArgs,
    tracker: &mut ReplayTracker,
    state: &DaemonState,
) -> Result<(u64, PasteStatus), WireErrorCode> {
    run_admitted_fallible(
        AdmitSpec {
            sequence: args.sequence,
            op_tag: args.op_tag,
            fingerprint: args.fingerprint,
            advance_rev: false,
        },
        tracker,
        state,
        |_rev, _op| state.current_active_paste().ok_or(WireErrorCode::Conflict),
        |operation_id| {
            if args.paste_target.is_some()
                && state
                    .active_paste
                    .lock()
                    .is_ok_and(|g| g.is_some_and(|p| p.pending))
            {
                return Err(WireErrorCode::Busy);
            }
            if is_ram_sensitive_id(args.clip_id) {
                return Err(WireErrorCode::PermissionDenied);
            }
            let payload = load_non_sensitive_payload(state, args.clip_id)?;

            let status = match (payload, args.paste_target) {
                (ClipPayload::Text { body, .. }, Some((hwnd, pid))) => paste_text_safe(
                    operation_id,
                    &body,
                    hwnd,
                    pid,
                    args.observed_sequence,
                    &state.self_copies,
                ),
                (ClipPayload::Text { body, .. }, None) => copy_text_safe(
                    operation_id,
                    &body,
                    args.observed_sequence,
                    &state.self_copies,
                ),
                (
                    ClipPayload::RichText {
                        text,
                        html,
                        rtf,
                        svg,
                        ..
                    },
                    Some((hwnd, pid)),
                ) => paste_rich_text_safe(
                    operation_id,
                    RichTextPublish {
                        text: &text,
                        html: html.as_deref(),
                        rtf: rtf.as_deref(),
                        svg: svg.as_deref(),
                    },
                    hwnd,
                    pid,
                    args.observed_sequence,
                    &state.self_copies,
                ),
                (
                    ClipPayload::RichText {
                        text,
                        html,
                        rtf,
                        svg,
                        ..
                    },
                    None,
                ) => copy_rich_text_safe(
                    operation_id,
                    RichTextPublish {
                        text: &text,
                        html: html.as_deref(),
                        rtf: rtf.as_deref(),
                        svg: svg.as_deref(),
                    },
                    args.observed_sequence,
                    &state.self_copies,
                ),
                (
                    ClipPayload::Image {
                        bytes,
                        mime,
                        png_companion,
                        ..
                    },
                    Some((hwnd, pid)),
                ) => paste_image_safe(
                    operation_id,
                    ImagePublish {
                        bytes: &bytes,
                        mime: &mime,
                        png_companion: png_companion.as_deref(),
                    },
                    hwnd,
                    pid,
                    args.observed_sequence,
                    &state.self_copies,
                ),
                (
                    ClipPayload::Image {
                        bytes,
                        mime,
                        png_companion,
                        ..
                    },
                    None,
                ) => copy_image_safe(
                    operation_id,
                    ImagePublish {
                        bytes: &bytes,
                        mime: &mime,
                        png_companion: png_companion.as_deref(),
                    },
                    args.observed_sequence,
                    &state.self_copies,
                ),
                (ClipPayload::FileList { paths, .. }, Some((hwnd, pid))) => paste_file_list_safe(
                    operation_id,
                    &paths,
                    hwnd,
                    pid,
                    args.observed_sequence,
                    &state.self_copies,
                ),
                (ClipPayload::FileList { paths, .. }, None) => copy_file_list_safe(
                    operation_id,
                    &paths,
                    args.observed_sequence,
                    &state.self_copies,
                ),
            };
            state.record_paste_status(status);
            Ok(status)
        },
    )
}

pub(crate) struct AdmitSpec {
    pub(crate) sequence: u64,
    pub(crate) op_tag: u16,
    pub(crate) fingerprint: u64,
    pub(crate) advance_rev: bool,
}

/// Shared admission seam for all sequence-tracked IPC mutations, allowing duplicate
/// terminal lookups to return `Err(code)` (e.g. clipboard paste replies without active status).
pub(crate) fn run_admitted_fallible<T>(
    spec: AdmitSpec,
    tracker: &mut ReplayTracker,
    state: &DaemonState,
    on_dup: impl FnOnce(u64, u64) -> Result<T, WireErrorCode>,
    action: impl FnOnce(u64) -> Result<T, WireErrorCode>,
) -> Result<(u64, T), WireErrorCode> {
    match tracker.admit(spec.sequence, spec.op_tag, spec.fingerprint) {
        AdmissionDecision::DuplicateTerminal {
            outcome:
                TerminalOutcome::Succeeded {
                    revision,
                    operation_id,
                },
        } => Ok((revision, on_dup(revision, operation_id)?)),
        AdmissionDecision::DuplicateTerminal {
            outcome: TerminalOutcome::Rejected { code },
        } => Err(code),
        AdmissionDecision::DuplicatePending { .. } | AdmissionDecision::Conflict => {
            Err(WireErrorCode::Conflict)
        }
        AdmissionDecision::Busy => Err(WireErrorCode::Busy),
        AdmissionDecision::Admitted { operation_id } => match action(operation_id) {
            Ok(value) => {
                let rev = if spec.advance_rev {
                    state.advance_revision()?
                } else {
                    state.current_revision()
                };
                tracker.finish(
                    spec.sequence,
                    TerminalOutcome::Succeeded {
                        revision: rev,
                        operation_id,
                    },
                );
                Ok((rev, value))
            }
            Err(code) => {
                tracker.finish(spec.sequence, TerminalOutcome::Rejected { code });
                Err(code)
            }
        },
    }
}

/// Shared admission seam for all sequence-tracked IPC mutations:
/// enforces replay/conflict/busy decisions, runs `action`, optionally advances revision,
/// and records the terminal outcome in one place.
pub(crate) fn run_admitted<T>(
    spec: AdmitSpec,
    tracker: &mut ReplayTracker,
    state: &DaemonState,
    on_dup: impl FnOnce(u64, u64) -> T,
    action: impl FnOnce(u64) -> Result<T, WireErrorCode>,
) -> Result<(u64, T), WireErrorCode> {
    run_admitted_fallible(spec, tracker, state, |rev, op| Ok(on_dup(rev, op)), action)
}

fn load_non_sensitive_payload(
    state: &DaemonState,
    clip_id: u64,
) -> Result<ClipPayload, WireErrorCode> {
    let store = state.store.lock().map_err(|_| WireErrorCode::Unavailable)?;
    match store.get_clip_payload(ClipId(clip_id)) {
        Ok(Some(
            ClipPayload::Text {
                is_sensitive: true, ..
            }
            | ClipPayload::RichText {
                is_sensitive: true, ..
            }
            | ClipPayload::Image {
                is_sensitive: true, ..
            }
            | ClipPayload::FileList {
                is_sensitive: true, ..
            },
        )) => Err(WireErrorCode::PermissionDenied),
        Ok(Some(p)) => Ok(p),
        Ok(None) => Err(WireErrorCode::NotFound),
        Err(err) => Err(map_storage_error(&err)),
    }
}

pub(crate) fn run_mutation(
    _nonce: u64,
    sequence: u64,
    op_tag: u16,
    fingerprint: u64,
    tracker: &mut ReplayTracker,
    state: &DaemonState,
    mutate: impl FnOnce(&mut Store) -> Result<bool, StorageError>,
) -> Result<(u64, u64), WireErrorCode> {
    run_admitted(
        AdmitSpec {
            sequence,
            op_tag,
            fingerprint,
            advance_rev: true,
        },
        tracker,
        state,
        |_rev, op_id| op_id,
        |operation_id| {
            let mut store = state.store.lock().map_err(|_| WireErrorCode::Unavailable)?;
            match mutate(&mut store) {
                Ok(true) => Ok(operation_id),
                Ok(false) => Err(WireErrorCode::NotFound),
                Err(err) => Err(map_storage_error(&err)),
            }
        },
    )
}

pub(crate) fn mutation_fingerprint(op_tag: u16, clip_id: u64, flag: u8) -> u64 {
    let mut hasher = blake3::Hasher::new();
    hasher.update(&op_tag.to_le_bytes());
    hasher.update(&clip_id.to_le_bytes());
    hasher.update(&[flag]);
    let digest = hasher.finalize();
    let b = digest.as_bytes();
    u64::from_le_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]])
}

pub(crate) fn mutation_fingerprint_str(op_tag: u16, value: &str) -> u64 {
    mutation_fingerprint_bytes(op_tag, &[value.as_bytes()])
}

pub(crate) fn mutation_fingerprint_bytes(op_tag: u16, parts: &[&[u8]]) -> u64 {
    let mut hasher = blake3::Hasher::new();
    hasher.update(&op_tag.to_le_bytes());
    for part in parts {
        hasher.update(&(part.len() as u64).to_le_bytes());
        hasher.update(part);
    }
    let digest = hasher.finalize();
    let b = digest.as_bytes();
    u64::from_le_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]])
}

pub(crate) fn validate_page_limit(limit: u32) -> Option<u32> {
    (1..=MAX_PAGE_LIMIT).contains(&limit).then_some(limit)
}

pub(crate) fn map_storage_error(err: &StorageError) -> WireErrorCode {
    match err {
        StorageError::Sql(sql_err) => {
            let text = sql_err.to_string();
            if text.contains("SQLITE_FULL") || text.contains("disk is full") {
                WireErrorCode::StorageFull
            } else if err.is_transient() {
                WireErrorCode::Busy
            } else {
                WireErrorCode::Unavailable
            }
        }
        StorageError::Io(_) => WireErrorCode::Busy,
        StorageError::IncompatibleSchema { .. }
        | StorageError::ConfirmedCorruption(_)
        | StorageError::InvariantViolation(_)
        | StorageError::HashCollision => WireErrorCode::Unavailable,
    }
}

pub(crate) fn summary_to_dto(row: ClipSummary) -> ClipSummaryDto {
    let kind = match row.kind {
        ClipKind::Text => WireClipKind::Text,
        ClipKind::RichText => WireClipKind::RichText,
        ClipKind::Image => WireClipKind::Image,
        ClipKind::FileList => WireClipKind::FileList,
        ClipKind::Table => WireClipKind::Table,
    };
    ClipSummaryDto {
        id: row.id.0,
        kind,
        preview: row.preview,
        pinned: row.pinned,
        use_count: row.use_count,
        latest_ms: row.latest_ms,
        is_sensitive: row.is_sensitive,
        source_app: row.source_app,
        source_ref: row.source_ref,
        source_title: row.source_title,
        note: row.note,
        workspace_id: row.workspace_id,
        is_global: row.is_global,
        semantic_hint: row.semantic_hint,
    }
}

fn require_nonce(active: Option<u64>, supplied: u64) -> Option<u64> {
    active.filter(|&expected| expected != 0 && expected == supplied)
}

pub(crate) fn build_lan_send_payload_for_clip(
    state: &DaemonState,
    clip_id: ClipId,
) -> Result<crate::lan_share::LanSendPayload, WireErrorCode> {
    let (kind, body, is_sensitive) = {
        let Ok(store) = state.store.lock() else {
            return Err(WireErrorCode::Unavailable);
        };
        store
            .get_clip_kind_and_body(clip_id)
            .map_err(|e| map_storage_error(&e))?
            .ok_or(WireErrorCode::NotFound)?
    };
    if is_sensitive {
        return Err(WireErrorCode::InvalidInput);
    }
    match kind {
        ClipKind::Text | ClipKind::RichText | ClipKind::Table => {
            crate::lan_share::LanSendPayload::from_bytes(
                "clipvaz-clip.txt",
                "text/plain; charset=utf-8",
                body.into_bytes(),
            )
            .ok_or(WireErrorCode::LimitExceeded)
        }
        ClipKind::FileList => {
            let paths: Vec<&str> = body
                .lines()
                .map(str::trim)
                .filter(|p| !p.is_empty())
                .collect();
            if paths.is_empty() {
                return Err(WireErrorCode::NotFound);
            }
            if paths.len() == 1 {
                let path = std::path::Path::new(paths[0]);
                let meta = std::fs::metadata(path).map_err(|_| WireErrorCode::NotFound)?;
                if !meta.is_file() || meta.len() as usize > crate::lan_share::MAX_SEND_PAYLOAD_BYTES
                {
                    return Err(WireErrorCode::LimitExceeded);
                }
                let bytes = std::fs::read(path).map_err(|_| WireErrorCode::NotFound)?;
                let name = path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("clipvaz-file.bin");
                return crate::lan_share::LanSendPayload::from_bytes(
                    name,
                    "application/octet-stream",
                    bytes,
                )
                .ok_or(WireErrorCode::LimitExceeded);
            }
            let mut owned_files: Vec<(String, Vec<u8>)> = Vec::new();
            let mut total = 0usize;
            for (idx, raw_p) in paths.iter().enumerate().take(100) {
                let p = std::path::Path::new(raw_p);
                let Ok(meta) = std::fs::metadata(p) else {
                    continue;
                };
                if !meta.is_file() {
                    continue;
                }
                let len = meta.len() as usize;
                if total.saturating_add(len) > crate::lan_share::MAX_SEND_PAYLOAD_BYTES {
                    return Err(WireErrorCode::LimitExceeded);
                }
                if let Ok(bytes) = std::fs::read(p) {
                    total += bytes.len();
                    let name = clipvaz_core::zip_write::sanitize_zip_entry_name(raw_p, idx);
                    owned_files.push((name, bytes));
                }
            }
            let entries: Vec<clipvaz_core::zip_write::ZipWriteEntry<'_>> = owned_files
                .iter()
                .map(|(n, b)| clipvaz_core::zip_write::ZipWriteEntry {
                    name: n.as_str(),
                    bytes: b.as_slice(),
                })
                .collect();
            let zip_bytes = clipvaz_core::zip_write::build_stored_zip(&entries)
                .map_err(|_| WireErrorCode::LimitExceeded)?;
            crate::lan_share::LanSendPayload::from_bytes(
                "clipvaz-files.zip",
                "application/zip",
                zip_bytes,
            )
            .ok_or(WireErrorCode::LimitExceeded)
        }
        ClipKind::Image => Err(WireErrorCode::InvalidInput),
    }
}

enum ConnectOutcome {
    Connected,
    TransientDisconnect,
    Stopped,
}

fn is_transient_pipe_disconnect(err: u32) -> bool {
    const ERROR_BROKEN_PIPE: u32 = 109;
    const ERROR_NO_DATA: u32 = 232;
    const ERROR_PIPE_NOT_CONNECTED: u32 = 233;
    matches!(
        err,
        ERROR_BROKEN_PIPE | ERROR_NO_DATA | ERROR_PIPE_NOT_CONNECTED
    )
}

fn wait_for_client(
    pipe: HANDLE,
    io_event: HANDLE,
    stop_event: HANDLE,
) -> Result<ConnectOutcome, IpcError> {
    // SAFETY: `io_event` is an owned manual-reset event; reset before starting overlapped connect.
    unsafe {
        let _ = ResetEvent(io_event);
    }
    let mut ov = OVERLAPPED {
        hEvent: io_event,
        ..Default::default()
    };
    // SAFETY: `pipe` is an overlapped server pipe and `ov` lives for the wait.
    let rc = unsafe { ConnectNamedPipe(pipe, &mut ov) };
    if rc != 0 {
        return Ok(ConnectOutcome::Connected);
    }
    let err = unsafe { GetLastError() };
    if err == ERROR_PIPE_CONNECTED {
        return Ok(ConnectOutcome::Connected);
    }
    if is_transient_pipe_disconnect(err) {
        return Ok(ConnectOutcome::TransientDisconnect);
    }
    if err != ERROR_IO_PENDING {
        return Err(IpcError::OsError(err));
    }

    let handles = [stop_event, io_event];
    let wait = unsafe { WaitForMultipleObjects(2, handles.as_ptr(), 0, u32::MAX) };
    if wait == WAIT_OBJECT_0 {
        unsafe { CancelIoEx(pipe, &ov) };
        let mut transferred = 0u32;
        unsafe { GetOverlappedResult(pipe, &ov, &mut transferred, 1) };
        return Ok(ConnectOutcome::Stopped);
    }
    if wait == WAIT_OBJECT_0 + 1 {
        let mut transferred = 0u32;
        if unsafe { GetOverlappedResult(pipe, &ov, &mut transferred, 0) } == 0 {
            let ov_err = unsafe { GetLastError() };
            if is_transient_pipe_disconnect(ov_err) {
                return Ok(ConnectOutcome::TransientDisconnect);
            }
            return Err(IpcError::OsError(ov_err));
        }
        return Ok(ConnectOutcome::Connected);
    }
    Err(IpcError::OsError(unsafe { GetLastError() }))
}

struct OverlappedPipe {
    pipe: HANDLE,
    io_event: HANDLE,
    stop_event: HANDLE,
    idle_between_requests: bool,
}

impl OverlappedPipe {
    fn wait_io(&self, ov: &OVERLAPPED) -> io::Result<u32> {
        let handles = [self.stop_event, self.io_event];
        let timeout_ms = if self.idle_between_requests {
            u32::MAX
        } else {
            IO_TIMEOUT_MS
        };
        let wait = unsafe { WaitForMultipleObjects(2, handles.as_ptr(), 0, timeout_ms) };
        if wait == WAIT_OBJECT_0 {
            unsafe { CancelIoEx(self.pipe, ov) };
            let mut n = 0u32;
            unsafe { GetOverlappedResult(self.pipe, ov, &mut n, 1) };
            return Err(io::Error::new(
                io::ErrorKind::ConnectionAborted,
                "daemon stopping",
            ));
        }
        if wait == WAIT_TIMEOUT {
            unsafe { CancelIoEx(self.pipe, ov) };
            let mut n = 0u32;
            unsafe { GetOverlappedResult(self.pipe, ov, &mut n, 1) };
            return Err(io::Error::new(io::ErrorKind::TimedOut, "ipc idle timeout"));
        }
        if wait != WAIT_OBJECT_0 + 1 {
            return Err(io::Error::from_raw_os_error(
                unsafe { GetLastError() } as i32
            ));
        }
        let mut transferred = 0u32;
        if unsafe { GetOverlappedResult(self.pipe, ov, &mut transferred, 0) } == 0 {
            let err = unsafe { GetLastError() };
            return Err(map_pipe_error(err));
        }
        Ok(transferred)
    }
}

impl Read for OverlappedPipe {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let to_read = u32::try_from(buf.len()).unwrap_or(u32::MAX);
        // SAFETY: `self.io_event` is an owned manual-reset event.
        unsafe {
            let _ = ResetEvent(self.io_event);
        }
        let mut ov = OVERLAPPED {
            hEvent: self.io_event,
            ..Default::default()
        };
        let mut read_now = 0u32;
        // SAFETY: `buf` remains valid until `GetOverlappedResult` completes inside `wait_io`.
        let rc = unsafe { ReadFile(self.pipe, buf.as_mut_ptr(), to_read, &mut read_now, &mut ov) };
        if rc != 0 {
            self.idle_between_requests = false;
            return Ok(read_now as usize);
        }
        let err = unsafe { GetLastError() };
        if err != ERROR_IO_PENDING {
            return Err(map_pipe_error(err));
        }
        let n = self.wait_io(&ov)? as usize;
        // Once the first header bytes arrive, enforce the 5 s transfer timeout for the body.
        self.idle_between_requests = false;
        Ok(n)
    }
}

impl Write for OverlappedPipe {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let to_write = u32::try_from(buf.len()).unwrap_or(u32::MAX);
        // SAFETY: `self.io_event` is an owned manual-reset event.
        unsafe {
            let _ = ResetEvent(self.io_event);
        }
        let mut ov = OVERLAPPED {
            hEvent: self.io_event,
            ..Default::default()
        };
        let mut written_now = 0u32;
        // SAFETY: `buf` remains valid until `GetOverlappedResult` completes inside `wait_io`.
        let rc = unsafe { WriteFile(self.pipe, buf.as_ptr(), to_write, &mut written_now, &mut ov) };
        if rc != 0 {
            return Ok(written_now as usize);
        }
        let err = unsafe { GetLastError() };
        if err != ERROR_IO_PENDING {
            return Err(map_pipe_error(err));
        }
        Ok(self.wait_io(&ov)? as usize)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn map_pipe_error(err: u32) -> io::Error {
    if is_transient_pipe_disconnect(err) {
        io::Error::new(io::ErrorKind::UnexpectedEof, "client disconnected")
    } else {
        io::Error::from_raw_os_error(err as i32)
    }
}

struct EventGuard(HANDLE);
impl Drop for EventGuard {
    fn drop(&mut self) {
        unsafe { CloseHandle(self.0) };
    }
}

struct PipeGuard(HANDLE);
// SAFETY: A Win32 Named Pipe HANDLE is an OS kernel handle safe to transfer across threads.
unsafe impl Send for PipeGuard {}
impl Drop for PipeGuard {
    fn drop(&mut self) {
        unsafe { CloseHandle(self.0) };
    }
}

struct LocalSdGuard(PSECURITY_DESCRIPTOR);
impl Drop for LocalSdGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { LocalFree(self.0 as HLOCAL) };
        }
    }
}

fn create_manual_event() -> Result<HANDLE, IpcError> {
    let handle = unsafe { CreateEventW(std::ptr::null(), 1, 0, std::ptr::null()) };
    if handle.is_null() {
        return Err(IpcError::OsError(unsafe { GetLastError() }));
    }
    Ok(handle)
}

fn create_restricted_pipe(pipe_name: &str, first_instance: bool) -> Result<PipeGuard, IpcError> {
    if pipe_name.is_empty() || pipe_name.len() > MAX_FRAME_BODY_BYTES {
        return Err(IpcError::InvalidPipeName);
    }
    let sd = build_current_user_sd()?;
    let sa = SECURITY_ATTRIBUTES {
        nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: sd.0,
        bInheritHandle: 0,
    };
    let wide: Vec<u16> = OsStr::new(pipe_name)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let open_mode = PIPE_ACCESS_DUPLEX
        | FILE_FLAG_OVERLAPPED
        | if first_instance {
            FILE_FLAG_FIRST_PIPE_INSTANCE
        } else {
            0
        };
    // SAFETY: `wide` and `sa` stay live for the duration of `CreateNamedPipeW`.
    let handle = unsafe {
        CreateNamedPipeW(
            wide.as_ptr(),
            open_mode,
            PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
            MAX_PIPE_INSTANCES,
            PIPE_BUFFER_BYTES,
            PIPE_BUFFER_BYTES,
            IO_TIMEOUT_MS,
            &sa,
        )
    };
    if handle == INVALID_HANDLE_VALUE {
        return Err(IpcError::OsError(unsafe { GetLastError() }));
    }
    Ok(PipeGuard(handle))
}

fn build_current_user_sd() -> Result<LocalSdGuard, IpcError> {
    let mut token: HANDLE = std::ptr::null_mut();
    if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) } == 0 {
        return Err(IpcError::OsError(unsafe { GetLastError() }));
    }
    let _token_guard = EventGuard(token);

    let mut needed = 0u32;
    unsafe { GetTokenInformation(token, TokenUser, std::ptr::null_mut(), 0, &mut needed) };
    if needed == 0 {
        return Err(IpcError::OsError(unsafe { GetLastError() }));
    }
    let mut buf = vec![0u64; (needed as usize).div_ceil(8)];
    if unsafe {
        GetTokenInformation(
            token,
            TokenUser,
            buf.as_mut_ptr().cast(),
            needed,
            &mut needed,
        )
    } == 0
    {
        return Err(IpcError::OsError(unsafe { GetLastError() }));
    }
    let user = unsafe { &*(buf.as_ptr().cast::<TOKEN_USER>()) };

    let mut sid_ptr: *mut u16 = std::ptr::null_mut();
    if unsafe { ConvertSidToStringSidW(user.User.Sid, &mut sid_ptr) } == 0 {
        return Err(IpcError::OsError(unsafe { GetLastError() }));
    }
    let mut len = 0usize;
    unsafe {
        while *sid_ptr.add(len) != 0 {
            len += 1;
        }
    }
    let sid_str = String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(sid_ptr, len) });
    unsafe { LocalFree(sid_ptr as HLOCAL) };

    // Protected DACL granting full access only to the current user SID.
    let sddl = format!("D:P(A;;GA;;;{sid_str})");
    let wide_sddl: Vec<u16> = OsStr::new(&sddl)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let mut sd: PSECURITY_DESCRIPTOR = std::ptr::null_mut();
    let mut sd_size = 0u32;
    if unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            wide_sddl.as_ptr(),
            SDDL_REVISION_1,
            &mut sd,
            &mut sd_size,
        )
    } == 0
    {
        return Err(IpcError::OsError(unsafe { GetLastError() }));
    }
    Ok(LocalSdGuard(sd))
}

fn clear_dir_contents(dir: &std::path::Path) -> (u64, u64) {
    if crate::addon_installer::is_symlink_dir(dir) {
        return (0, 0);
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return (0, 0);
    };
    let mut removed = 0u64;
    let mut freed = 0u64;
    for entry in entries.flatten() {
        let p = entry.path();
        let Ok(meta) = std::fs::symlink_metadata(&p) else {
            continue;
        };
        if meta.file_type().is_symlink() {
            continue;
        }
        if meta.is_file() && std::fs::remove_file(&p).is_ok() {
            removed += 1;
            freed = freed.saturating_add(meta.len());
        } else if meta.is_dir() {
            let sz = crate::os_artifacts::dir_disk_bytes_recursive(&p);
            if std::fs::remove_dir_all(&p).is_ok() {
                removed += 1;
                freed = freed.saturating_add(sz);
            }
        }
    }
    (removed, freed)
}

fn current_process_working_set_bytes() -> u64 {
    use windows_sys::Win32::System::ProcessStatus::{
        K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS,
    };
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    let mut pmc: PROCESS_MEMORY_COUNTERS = unsafe { std::mem::zeroed() };
    pmc.cb = std::mem::size_of::<PROCESS_MEMORY_COUNTERS>() as u32;
    let ok = unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), &mut pmc, pmc.cb) };
    if ok != 0 {
        pmc.WorkingSetSize as u64
    } else {
        0
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::{CaptureInput, FormatPart};
    use std::path::PathBuf;
    use std::sync::atomic::AtomicU64;

    struct TempDb(PathBuf);
    impl TempDb {
        fn new(tag: &str) -> Self {
            static SEQ: AtomicU64 = AtomicU64::new(0);
            let id = SEQ.fetch_add(1, Ordering::Relaxed);
            let dir =
                std::env::temp_dir().join(format!("clipvaz-ipc-{tag}-{}-{id}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).expect("create temp ipc test dir");
            Self(dir.join("history.db"))
        }
    }
    impl Drop for TempDb {
        fn drop(&mut self) {
            if let Some(dir) = self.0.parent() {
                let _ = std::fs::remove_dir_all(dir);
            }
        }
    }

    fn handshake(nonce: &mut Option<u64>, tracker: &mut ReplayTracker, state: &DaemonState) -> u64 {
        let hs = RequestEnvelope {
            version: PROTOCOL_VERSION,
            connection_nonce: 0,
            request_id: 1,
            request: Request::Handshake {
                min_version: PROTOCOL_VERSION,
                max_version: PROTOCOL_VERSION,
            },
        };
        let Reply::HandshakeOk {
            connection_nonce, ..
        } = process_request(&hs, nonce, tracker, state).reply
        else {
            panic!("expected HandshakeOk");
        };
        connection_nonce
    }

    #[test]
    fn handshake_required_before_status_or_snapshot() {
        let tmp = TempDb::new("hs");
        let state = DaemonState::new(Store::open(&tmp.0).expect("open"));
        let mut nonce = None;
        let mut tracker = ReplayTracker::default();
        let pre = RequestEnvelope {
            version: PROTOCOL_VERSION,
            connection_nonce: 0,
            request_id: 1,
            request: Request::GetSnapshot,
        };
        assert_eq!(
            process_request(&pre, &mut nonce, &mut tracker, &state).reply,
            Reply::Error {
                code: WireErrorCode::PermissionDenied
            }
        );

        let connection_nonce = handshake(&mut nonce, &mut tracker, &state);
        let snap = RequestEnvelope {
            version: PROTOCOL_VERSION,
            connection_nonce,
            request_id: 2,
            request: Request::GetSnapshot,
        };
        assert!(matches!(
            process_request(&snap, &mut nonce, &mut tracker, &state).reply,
            Reply::Snapshot {
                capture: CaptureMode::Disabled,
                active_paste: None,
                paused_until_ms: None,
                ..
            }
        ));
    }

    #[test]
    fn ipc_lists_searches_pins_dedups_and_deletes_end_to_end() {
        let tmp = TempDb::new("e2e");
        let mut store = Store::open(&tmp.0).expect("open");
        let out = store
            .capture(CaptureInput {
                kind: ClipKind::Text,
                complete: true,
                body: "kopi jakarta",
                formats: &[FormatPart {
                    tag: "CF_UNICODETEXT",
                    bytes: b"kopi jakarta",
                }],
                source_app: Some("alpha"),
                captured_ms: 1_000,
                is_sensitive: false,
            })
            .expect("capture");
        let state = DaemonState::new(store);
        let mut nonce = None;
        let mut tracker = ReplayTracker::default();
        let cn = handshake(&mut nonce, &mut tracker, &state);

        // Pin mutation admitted once; exact retry returns same op_id + revision; changed arg conflicts.
        let pin = RequestEnvelope {
            version: PROTOCOL_VERSION,
            connection_nonce: cn,
            request_id: 2,
            request: Request::SetPinned {
                sequence: 1,
                clip_id: out.clip_id.0,
                pinned: true,
            },
        };
        let first = process_request(&pin, &mut nonce, &mut tracker, &state);
        let Reply::MutationOk { operation_id } = first.reply else {
            panic!("expected MutationOk, got {:?}", first.reply);
        };
        assert_eq!(first.revision, 1);

        let retry = process_request(&pin, &mut nonce, &mut tracker, &state);
        assert_eq!(retry.revision, 1);
        assert_eq!(retry.reply, Reply::MutationOk { operation_id });

        let conflict = RequestEnvelope {
            version: PROTOCOL_VERSION,
            connection_nonce: cn,
            request_id: 3,
            request: Request::SetPinned {
                sequence: 1,
                clip_id: out.clip_id.0,
                pinned: false,
            },
        };
        assert_eq!(
            process_request(&conflict, &mut nonce, &mut tracker, &state).reply,
            Reply::Error {
                code: WireErrorCode::Conflict
            }
        );

        // Search finds pinned clip; oversized query rejected before DB access.
        let search = RequestEnvelope {
            version: PROTOCOL_VERSION,
            connection_nonce: cn,
            request_id: 4,
            request: Request::SearchClips {
                text: "jakarta".to_owned(),
                pinned_only: true,
                source_app: Some("alpha".to_owned()),
                since_ms: Some(1_000),
                limit: 10,
            },
        };
        let Reply::ClipsPage { items } =
            process_request(&search, &mut nonce, &mut tracker, &state).reply
        else {
            panic!("expected ClipsPage");
        };
        assert_eq!(items.len(), 1);
        assert!(items[0].pinned);

        let too_big = RequestEnvelope {
            version: PROTOCOL_VERSION,
            connection_nonce: cn,
            request_id: 5,
            request: Request::SearchClips {
                text: "a".repeat(clipvaz_protocol::MAX_QUERY_BYTES + 1),
                pinned_only: false,
                source_app: None,
                since_ms: None,
                limit: 10,
            },
        };
        assert_eq!(
            process_request(&too_big, &mut nonce, &mut tracker, &state).reply,
            Reply::Error {
                code: WireErrorCode::LimitExceeded
            }
        );

        // Delete advances revision; second delete returns NotFound.
        let del = RequestEnvelope {
            version: PROTOCOL_VERSION,
            connection_nonce: cn,
            request_id: 6,
            request: Request::DeleteClip {
                sequence: 2,
                clip_id: out.clip_id.0,
            },
        };
        let del_reply = process_request(&del, &mut nonce, &mut tracker, &state);
        assert_eq!(del_reply.revision, 2);
        assert!(matches!(del_reply.reply, Reply::MutationOk { .. }));

        let del_missing = RequestEnvelope {
            version: PROTOCOL_VERSION,
            connection_nonce: cn,
            request_id: 7,
            request: Request::DeleteClip {
                sequence: 3,
                clip_id: out.clip_id.0,
            },
        };
        assert_eq!(
            process_request(&del_missing, &mut nonce, &mut tracker, &state).reply,
            Reply::Error {
                code: WireErrorCode::NotFound
            }
        );
    }

    #[test]
    fn clear_history_rejects_stale_revision_and_preserves_newer_clip() {
        let tmp = TempDb::new("clear_race");
        let state = DaemonState::new(Store::open(&tmp.0).expect("open"));
        let mut nonce = None;
        let mut tracker = ReplayTracker::default();
        let cn = handshake(&mut nonce, &mut tracker, &state);

        // Read impact at revision 0.
        let imp = process_request(
            &RequestEnvelope {
                version: PROTOCOL_VERSION,
                connection_nonce: cn,
                request_id: 2,
                request: Request::GetClearImpact,
            },
            &mut nonce,
            &mut tracker,
            &state,
        );
        assert_eq!(imp.revision, 0);

        // Newer clip commits before user confirms clear (revision advances to 1).
        assert!(
            state
                .commit_capture(CaptureInput {
                    kind: ClipKind::Text,
                    complete: true,
                    body: "clip baru",
                    formats: &[FormatPart {
                        tag: "CF_UNICODETEXT",
                        bytes: b"clip baru",
                    }],
                    source_app: Some("alpha"),
                    captured_ms: 1_000,
                    is_sensitive: false,
                })
                .is_some()
        );

        // Stale clear at revision 0 MUST conflict and preserve the newer clip.
        let stale = process_request(
            &RequestEnvelope {
                version: PROTOCOL_VERSION,
                connection_nonce: cn,
                request_id: 3,
                request: Request::ClearHistory {
                    sequence: 1,
                    confirmed_revision: 0,
                },
            },
            &mut nonce,
            &mut tracker,
            &state,
        );
        assert_eq!(
            stale.reply,
            Reply::Error {
                code: WireErrorCode::Conflict
            }
        );

        // Fresh confirmation at revision 1 succeeds.
        let fresh = process_request(
            &RequestEnvelope {
                version: PROTOCOL_VERSION,
                connection_nonce: cn,
                request_id: 4,
                request: Request::ClearHistory {
                    sequence: 2,
                    confirmed_revision: 1,
                },
            },
            &mut nonce,
            &mut tracker,
            &state,
        );
        assert_eq!(fresh.revision, 2);
        assert!(matches!(fresh.reply, Reply::MutationOk { .. }));
    }

    #[test]
    fn quick_pause_blocks_capture_until_resumed_or_expired() {
        let tmp = TempDb::new("pause");
        let state = DaemonState::new(Store::open(&tmp.0).expect("open"));
        let mut tracker = ReplayTracker::new(state.next_op_base());
        let mut nonce = None;
        let hs = process_request(
            &RequestEnvelope {
                version: PROTOCOL_VERSION,
                connection_nonce: 0,
                request_id: 1,
                request: Request::Handshake {
                    min_version: PROTOCOL_VERSION,
                    max_version: PROTOCOL_VERSION,
                },
            },
            &mut nonce,
            &mut tracker,
            &state,
        );
        let Reply::HandshakeOk {
            connection_nonce: cn,
            ..
        } = hs.reply
        else {
            panic!("expected HandshakeOk");
        };

        let pause_rep = process_request(
            &RequestEnvelope {
                version: PROTOCOL_VERSION,
                connection_nonce: cn,
                request_id: 2,
                request: Request::PauseCapture {
                    sequence: 1,
                    duration_secs: 300,
                },
            },
            &mut nonce,
            &mut tracker,
            &state,
        );
        assert!(matches!(pause_rep.reply, Reply::MutationOk { .. }));

        let now_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as i64;
        // Capture during active pause window is dropped cleanly.
        assert!(
            state
                .commit_capture(CaptureInput {
                    kind: ClipKind::Text,
                    complete: true,
                    body: "blocked during pause",
                    formats: &[FormatPart {
                        tag: "CF_UNICODETEXT",
                        bytes: b"blocked during pause",
                    }],
                    source_app: Some("editor"),
                    captured_ms: now_ms,
                    is_sensitive: false,
                })
                .is_none()
        );

        // Resume clears the pause immediately.
        let resume_rep = process_request(
            &RequestEnvelope {
                version: PROTOCOL_VERSION,
                connection_nonce: cn,
                request_id: 3,
                request: Request::PauseCapture {
                    sequence: 2,
                    duration_secs: 0,
                },
            },
            &mut nonce,
            &mut tracker,
            &state,
        );
        assert!(matches!(resume_rep.reply, Reply::MutationOk { .. }));
        assert!(
            state
                .commit_capture(CaptureInput {
                    kind: ClipKind::Text,
                    complete: true,
                    body: "allowed after resume",
                    formats: &[FormatPart {
                        tag: "CF_UNICODETEXT",
                        bytes: b"allowed after resume",
                    }],
                    source_app: Some("editor"),
                    captured_ms: now_ms + 10,
                    is_sensitive: false,
                })
                .is_some()
        );
    }

    #[test]
    fn competing_delete_vs_paste_and_clear_before_capture() {
        let tmp = TempDb::new("delete_paste_race");
        let state = DaemonState::new(Store::open(&tmp.0).expect("open"));
        let mut nonce = None;
        let mut tracker = ReplayTracker::default();
        let cn = handshake(&mut nonce, &mut tracker, &state);

        let clip = state
            .commit_capture(CaptureInput {
                kind: ClipKind::Text,
                complete: true,
                body: "race payload",
                formats: &[FormatPart {
                    tag: "CF_UNICODETEXT",
                    bytes: b"race payload",
                }],
                source_app: Some("notepad.exe"),
                captured_ms: 5_000,
                is_sensitive: false,
            })
            .expect("commit");

        // Order A: Delete wins before Paste -> Paste returns NotFound without touching clipboard.
        let del = process_request(
            &RequestEnvelope {
                version: PROTOCOL_VERSION,
                connection_nonce: cn,
                request_id: 2,
                request: Request::DeleteClip {
                    sequence: 1,
                    clip_id: clip.clip_id.0,
                },
            },
            &mut nonce,
            &mut tracker,
            &state,
        );
        assert!(matches!(del.reply, Reply::MutationOk { .. }));

        let paste_deleted = process_request(
            &RequestEnvelope {
                version: PROTOCOL_VERSION,
                connection_nonce: cn,
                request_id: 3,
                request: Request::PasteClip {
                    sequence: 2,
                    clip_id: clip.clip_id.0,
                    target_hwnd: 0,
                    target_pid: 0,
                    observed_sequence: 0,
                },
            },
            &mut nonce,
            &mut tracker,
            &state,
        );
        assert_eq!(
            paste_deleted.reply,
            Reply::Error {
                code: WireErrorCode::NotFound
            }
        );

        // Order B: Clear before Capture -> Clear succeeds, then Capture commits at newer revision.
        let clear_ok = process_request(
            &RequestEnvelope {
                version: PROTOCOL_VERSION,
                connection_nonce: cn,
                request_id: 4,
                request: Request::ClearHistory {
                    sequence: 3,
                    confirmed_revision: del.revision,
                },
            },
            &mut nonce,
            &mut tracker,
            &state,
        );
        assert!(matches!(clear_ok.reply, Reply::MutationOk { .. }));
        let post_clear = state
            .commit_capture(CaptureInput {
                kind: ClipKind::Text,
                complete: true,
                body: "after clear",
                formats: &[FormatPart {
                    tag: "CF_UNICODETEXT",
                    bytes: b"after clear",
                }],
                source_app: Some("notepad.exe"),
                captured_ms: 6_000,
                is_sensitive: false,
            })
            .expect("commit after clear");
        assert!(!post_clear.deduplicated);
        assert!(state.current_revision() > clear_ok.revision);
    }

    #[test]
    fn ipc_sessions_and_get_clip_body_enforce_bounds_and_roundtrip() {
        let tmp = TempDb::new("ipc_sessions_body");
        let state = DaemonState::new(Store::open(&tmp.0).expect("open"));
        let mut nonce = None;
        let mut tracker = ReplayTracker::default();
        let cn = handshake(&mut nonce, &mut tracker, &state);

        let long_body = format!("{}END_MARKER", "x".repeat(300));
        let clip = state
            .commit_capture(CaptureInput {
                kind: ClipKind::Text,
                complete: true,
                body: &long_body,
                formats: &[FormatPart {
                    tag: "CF_UNICODETEXT",
                    bytes: long_body.as_bytes(),
                }],
                source_app: Some("code.exe"),
                captured_ms: 10_000,
                is_sensitive: false,
            })
            .expect("commit");

        // GetClipBody returns full untruncated >160-char body (`#1` fix).
        let got = process_request(
            &RequestEnvelope {
                version: PROTOCOL_VERSION,
                connection_nonce: cn,
                request_id: 2,
                request: Request::GetClipBody {
                    clip_id: clip.clip_id.0,
                },
            },
            &mut nonce,
            &mut tracker,
            &state,
        );
        assert_eq!(got.reply, Reply::ClipBody { body: long_body });

        // Missing clip returns NotFound.
        let missing = process_request(
            &RequestEnvelope {
                version: PROTOCOL_VERSION,
                connection_nonce: cn,
                request_id: 3,
                request: Request::GetClipBody { clip_id: 99_999 },
            },
            &mut nonce,
            &mut tracker,
            &state,
        );
        assert_eq!(
            missing.reply,
            Reply::Error {
                code: WireErrorCode::NotFound
            }
        );

        // SaveSession enforces bounds (empty name rejected).
        let bad_save = process_request(
            &RequestEnvelope {
                version: PROTOCOL_VERSION,
                connection_nonce: cn,
                request_id: 4,
                request: Request::SaveSession {
                    sequence: 1,
                    name: "   ".to_owned(),
                    clip_ids: vec![clip.clip_id.0],
                },
            },
            &mut nonce,
            &mut tracker,
            &state,
        );
        assert_eq!(
            bad_save.reply,
            Reply::Error {
                code: WireErrorCode::InvalidInput
            }
        );

        // Valid SaveSession -> ListSessions -> RenameSession -> GetSessionClips -> DeleteSession.
        let saved = process_request(
            &RequestEnvelope {
                version: PROTOCOL_VERSION,
                connection_nonce: cn,
                request_id: 5,
                request: Request::SaveSession {
                    sequence: 1,
                    name: "Sprint 1".to_owned(),
                    clip_ids: vec![clip.clip_id.0],
                },
            },
            &mut nonce,
            &mut tracker,
            &state,
        );
        let Reply::SessionSaved { session } = saved.reply else {
            panic!("expected SessionSaved");
        };
        assert_eq!(session.clip_count, 1);

        let renamed = process_request(
            &RequestEnvelope {
                version: PROTOCOL_VERSION,
                connection_nonce: cn,
                request_id: 6,
                request: Request::RenameSession {
                    sequence: 2,
                    session_id: session.id,
                    name: "Sprint Alpha".to_owned(),
                },
            },
            &mut nonce,
            &mut tracker,
            &state,
        );
        assert!(matches!(renamed.reply, Reply::MutationOk { .. }));

        let listed = process_request(
            &RequestEnvelope {
                version: PROTOCOL_VERSION,
                connection_nonce: cn,
                request_id: 7,
                request: Request::ListSessions,
            },
            &mut nonce,
            &mut tracker,
            &state,
        );
        let Reply::SessionsPage { sessions } = listed.reply else {
            panic!("expected SessionsPage");
        };
        assert_eq!(sessions.len(), 1);
        assert_eq!(sessions[0].name, "Sprint Alpha");
        assert_eq!(sessions[0].sample_previews.len(), 1);

        let del = process_request(
            &RequestEnvelope {
                version: PROTOCOL_VERSION,
                connection_nonce: cn,
                request_id: 8,
                request: Request::DeleteSession {
                    sequence: 3,
                    session_id: session.id,
                },
            },
            &mut nonce,
            &mut tracker,
            &state,
        );
        assert!(matches!(del.reply, Reply::MutationOk { .. }));
    }

    #[test]
    fn ipc_ram_only_sensitive_masks_blocks_egress_and_removes_on_confirmed_paste() {
        let dir = std::env::temp_dir().join(format!("clipvaz-ram-ipc-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("mkdir");
        let store = Store::open(&dir.join("history.db")).expect("open");
        let state = DaemonState::new(store);
        let now_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as i64;
        let ram_id = state
            .commit_ram_sensitive(
                "sk-proj-1234567890abcdef9a3f".to_owned(),
                clipvaz_core::sensitive::SensitiveKind::ApiKey,
                Some("code.exe".to_owned()),
                now_ms,
            )
            .expect("commit ram sensitive");

        let mut nonce = None;
        let mut tracker = ReplayTracker::new(1);
        let hs = process_request(
            &RequestEnvelope {
                version: PROTOCOL_VERSION,
                connection_nonce: 0,
                request_id: 1,
                request: Request::Handshake {
                    min_version: PROTOCOL_VERSION,
                    max_version: PROTOCOL_VERSION,
                },
            },
            &mut nonce,
            &mut tracker,
            &state,
        );
        let Reply::HandshakeOk {
            connection_nonce: cn,
            ..
        } = hs.reply
        else {
            panic!("expected HandshakeOk");
        };

        // ListClips returns masked preview and is_sensitive=true.
        let list = process_request(
            &RequestEnvelope {
                version: PROTOCOL_VERSION,
                connection_nonce: cn,
                request_id: 2,
                request: Request::ListClips { limit: 10 },
            },
            &mut nonce,
            &mut tracker,
            &state,
        );
        let Reply::ClipsPage { items } = list.reply else {
            panic!("expected ClipsPage");
        };
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].id, ram_id);
        assert!(items[0].is_sensitive);
        assert_eq!(items[0].preview, "sk-proj-••••9a3f");

        // Text search NEVER matches RAM-only secrets (`AC-23.1`).
        let search = process_request(
            &RequestEnvelope {
                version: PROTOCOL_VERSION,
                connection_nonce: cn,
                request_id: 3,
                request: Request::SearchClips {
                    text: "sk-proj".to_owned(),
                    pinned_only: false,
                    source_app: None,
                    since_ms: None,
                    limit: 10,
                },
            },
            &mut nonce,
            &mut tracker,
            &state,
        );
        assert_eq!(search.reply, Reply::ClipsPage { items: vec![] });

        // GetClipBody, SetPinned, and normal CopyClip all fail closed with PermissionDenied (`AC-23.7`).
        assert_eq!(
            process_request(
                &RequestEnvelope {
                    version: PROTOCOL_VERSION,
                    connection_nonce: cn,
                    request_id: 4,
                    request: Request::GetClipBody { clip_id: ram_id },
                },
                &mut nonce,
                &mut tracker,
                &state,
            )
            .reply,
            Reply::Error {
                code: WireErrorCode::PermissionDenied
            }
        );
        assert_eq!(
            process_request(
                &RequestEnvelope {
                    version: PROTOCOL_VERSION,
                    connection_nonce: cn,
                    request_id: 5,
                    request: Request::SetPinned {
                        sequence: 1,
                        clip_id: ram_id,
                        pinned: true,
                    },
                },
                &mut nonce,
                &mut tracker,
                &state,
            )
            .reply,
            Reply::Error {
                code: WireErrorCode::PermissionDenied
            }
        );
        assert_eq!(
            process_request(
                &RequestEnvelope {
                    version: PROTOCOL_VERSION,
                    connection_nonce: cn,
                    request_id: 6,
                    request: Request::CopyClip {
                        sequence: 1,
                        clip_id: ram_id,
                        observed_sequence: 0,
                    },
                },
                &mut nonce,
                &mut tracker,
                &state,
            )
            .reply,
            Reply::Error {
                code: WireErrorCode::PermissionDenied
            }
        );

        // DeleteClip removes RAM-only secret cleanly.
        assert!(matches!(
            process_request(
                &RequestEnvelope {
                    version: PROTOCOL_VERSION,
                    connection_nonce: cn,
                    request_id: 7,
                    request: Request::DeleteClip {
                        sequence: 2,
                        clip_id: ram_id,
                    },
                },
                &mut nonce,
                &mut tracker,
                &state,
            )
            .reply,
            Reply::MutationOk { .. }
        ));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn transient_pipe_disconnect_errors_are_classified_without_terminating_server() {
        assert!(is_transient_pipe_disconnect(109)); // ERROR_BROKEN_PIPE
        assert!(is_transient_pipe_disconnect(232)); // ERROR_NO_DATA
        assert!(is_transient_pipe_disconnect(233)); // ERROR_PIPE_NOT_CONNECTED
        assert!(!is_transient_pipe_disconnect(0));
        assert!(!is_transient_pipe_disconnect(5)); // ERROR_ACCESS_DENIED
        assert!(!is_transient_pipe_disconnect(6)); // ERROR_INVALID_HANDLE

        assert_eq!(map_pipe_error(109).kind(), io::ErrorKind::UnexpectedEof);
        assert_eq!(map_pipe_error(232).kind(), io::ErrorKind::UnexpectedEof);
        assert_eq!(map_pipe_error(233).kind(), io::ErrorKind::UnexpectedEof);
        assert_ne!(map_pipe_error(5).kind(), io::ErrorKind::UnexpectedEof);
    }

    #[test]
    fn shutdown_after_reply_ignores_non_apply_update_status_replies() {
        let applying = Reply::UpdateStatus {
            status: clipvaz_protocol::UpdateStatusDto {
                phase: clipvaz_protocol::UpdatePhase::Applying,
                current_version: "0.1.2".to_owned(),
                latest_version: Some("v0.1.3".to_owned()),
                release_url: None,
                install_kind: clipvaz_protocol::UpdateInstallKind::Portable,
                auto_check_enabled: false,
                last_check_ms: 0,
                downloaded_bytes: 0,
                total_bytes: 0,
                error_code: None,
                error_message: None,
            },
        };
        assert!(!should_shutdown_after_reply(
            &Request::GetUpdateStatus,
            &applying
        ));
        assert!(should_shutdown_after_reply(
            &Request::ApplyStagedUpdate {
                sequence: 1,
                ui_pid: None,
            },
            &applying
        ));
        assert!(should_shutdown_after_reply(
            &Request::QuitDaemon { sequence: 1 },
            &Reply::MutationOk { operation_id: 1 }
        ));
        assert!(!should_shutdown_after_reply(
            &Request::ApplyStagedUpdate {
                sequence: 1,
                ui_pid: None,
            },
            &Reply::Error {
                code: WireErrorCode::Conflict,
            }
        ));
    }

    #[test]
    fn daemon_state_capture_and_pause_helpers_advance_revision() {
        let dir = std::env::temp_dir().join(format!(
            "clipvaz_ipc_seam_{}",
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        let _ = std::fs::create_dir_all(&dir);
        let store = Store::open(&dir.join("history.db")).expect("open store");
        let state = DaemonState::new(store);
        let r0 = state.current_revision();
        let r1 = state.apply_capture_enabled(true).expect("enable capture");
        assert_eq!(r1, r0 + 1);
        assert!(state.capture_enabled.load(Ordering::Acquire));

        let r2 = state.apply_pause_secs(900, 1_000_000).expect("pause 15m");
        assert_eq!(r2, r1 + 1);
        assert_eq!(state.current_paused_until(1_000_000), Some(1_900_000));

        let r3 = state.apply_pause_secs(0, 1_000_000).expect("resume");
        assert_eq!(r3, r2 + 1);
        assert_eq!(state.current_paused_until(1_000_000), None);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
