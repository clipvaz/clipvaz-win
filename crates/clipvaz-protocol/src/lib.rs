//! Versioned IPC contract DTOs, constants, bounds, and framing shared
//! between `clipvaz-daemon` and `clipvaz-ui`.
//! Must not expose SQL rows, internal storage paths, UI state, or adapter errors.

pub mod frame;

use serde::{Deserialize, Serialize};

pub const PROTOCOL_VERSION: u16 = 1;
pub const FRAME_HEADER_BYTES: usize = 4;
/// Maximum IPC frame body size (8 MiB, strictly bounded before allocation; supports HiDPI preview thumbnails).
pub const MAX_FRAME_BODY_BYTES: usize = 8_388_608;
pub const MAX_QUERY_BYTES: usize = 4_096;
pub const MAX_SOURCE_APP_BYTES: usize = 256;
pub const MAX_PAGE_LIMIT: u32 = 50;
pub const MAX_SESSION_NAME_CHARS: usize = 64;
pub const MAX_SESSION_CLIPS: usize = 50;
pub const MAX_SESSIONS: usize = 32;
pub const MAX_PENDING_OPERATIONS: usize = 4;
pub const MAX_TERMINAL_RECORDS: usize = 64;
pub const PIPE_NAME_PREFIX: &str = r"\\.\pipe\clipvaz-v1-";

/// Stable, payload-free error codes permitted across the IPC boundary.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum WireErrorCode {
    VersionMismatch,
    InvalidInput,
    LimitExceeded,
    Busy,
    NotFound,
    Conflict,
    PermissionDenied,
    StorageFull,
    Unavailable,
}

/// Effective daemon capture state exposed in status and snapshots.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum CaptureMode {
    Disabled,
    Active,
}

/// Wire representation of clip kind independent of internal storage types.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum WireClipKind {
    Text,
    RichText,
    Image,
    FileList,
    Table,
}

/// Bounded summary row returned in paged list/search replies.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClipSummaryDto {
    pub id: u64,
    pub kind: WireClipKind,
    pub preview: String,
    pub pinned: bool,
    pub use_count: u64,
    pub latest_ms: i64,
    pub is_sensitive: bool,
    pub source_app: Option<String>,
    pub source_ref: Option<String>,
    #[serde(default)]
    pub source_title: Option<String>,
    #[serde(default)]
    pub note: Option<String>,
    #[serde(default)]
    pub workspace_id: String,
    #[serde(default)]
    pub is_global: bool,
    #[serde(default)]
    pub semantic_hint: Option<String>,
}

/// Bounded summary row for a saved Clipboard Session (`P2-07`, `P2-09`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionSummaryDto {
    pub id: u64,
    pub name: String,
    pub clip_count: u32,
    pub updated_ms: i64,
    pub last_viewed_clip_id: Option<u64>,
    pub sample_previews: Vec<String>,
}

/// Clipboard publication stage without payload or target token.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum PublicationState {
    Unchanged,
    Incomplete,
    Unverified,
    Complete,
}

/// Input dispatch stage; never proves target acceptance on its own.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum InsertionState {
    NotAttempted,
    Zero,
    Partial,
    Full,
    Unknown,
}

/// Daemon-scoped status summary for an active or last unresolved paste attempt.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct PasteStatus {
    pub operation_id: u64,
    pub pending: bool,
    pub publication: PublicationState,
    pub insertion: InsertionState,
    pub manual_guidance_eligible: bool,
}

/// Local reusable template summary & body DTO (P4-03 / FR-21).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TemplateDto {
    pub id: u64,
    pub title: String,
    pub shortcut: String,
    pub version: u64,
    pub category: String,
    pub tags: String,
    pub body: String,
    pub updated_ms: i64,
    pub variables: Vec<String>,
    pub uses_clip: bool,
    #[serde(default)]
    pub workspace_id: String,
    #[serde(default)]
    pub is_global: bool,
}

/// Lightweight workspace context profile DTO (`max 5` per database).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WireWorkspaceDto {
    pub id: String,
    pub name: String,
    pub accent_color: String,
    pub sort_order: i32,
    pub created_ms: i64,
}

/// Active Presentation / Clean Mode state snapshot shared between daemon and UI.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct WirePresentationState {
    pub active: bool,
    pub started_ms: i64,
    pub allow_pins_templates: bool,
}

/// Offline translation add-on settings & installation status (`FR-34`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TranslationStatusDto {
    pub preset: String,
    pub default_target_lang: String,
    pub default_target_configured: bool,
    pub worker_installed: bool,
    pub fast_model_installed: bool,
    pub quality_model_installed: bool,
    pub disk_bytes: u64,
}

/// Lifecycle state of an active or recently finished background chunked translation job (`FR-34`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum TranslationJobPhase {
    Running,
    Completed,
    Cancelled,
    Failed,
}

/// Non-blocking progress & result snapshot for a chunked offline translation job (`FR-34`).
/// While `phase == Running`, `translated_text` carries live streamed partial chunks.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TranslationJobStatusDto {
    pub job_id: u64,
    pub clip_id: u64,
    pub phase: TranslationJobPhase,
    pub completed_chunks: u32,
    pub total_chunks: u32,
    pub source_lang: String,
    pub target_lang: String,
    pub preset: String,
    pub from_cache: bool,
    pub translated_text: Option<String>,
    pub error_code: Option<WireErrorCode>,
}

/// Lifecycle state of an on-demand offline translation add-on download/install (`AC-34.2`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum AddonInstallPhase {
    Idle,
    Downloading,
    Verifying,
    Completed,
    Cancelled,
    Failed,
}

/// Live progress snapshot for an offline translation model pack installation (`AC-34.2`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AddonInstallStatusDto {
    pub preset: String,
    pub target_lang: String,
    pub phase: AddonInstallPhase,
    pub downloaded_bytes: u64,
    pub total_bytes: u64,
    pub error_code: Option<WireErrorCode>,
}

/// Conversion operation kind sent over IPC (zero new external crates).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WireConvertKind {
    PdfCompressBalanced,
    PdfCompressSmall,
    PdfKeepPages,
    PdfDeletePages,
    PdfMerge,
    PdfRotate90Cw,
    PdfRotate90Ccw,
    PdfStripMetadata,
    PdfExtractText,
    AudioTrimWav,
    AudioSplitWav,
    ArchiveCreateZip,
    VideoRemuxMp4,
    VideoMuteAudio,
    VideoTo720p,
    VideoExtractAudio,
    VideoToGif,
    AudioToMp3,
    AudioToM4a,
    AudioStripId3,
    SubtitleSrtToVtt,
    SubtitleVttToSrt,
    DocCsvToTsv,
    DocTsvToCsv,
    DocCsvToJson,
    DocCsvToMd,
    DocEnvStripValues,
    DocJsonToYaml,
    DocConfigToJson,
    DocConfigToToml,
    SvgOptimizeFile,
    SvgFileToDataUri,
    ImageStripAiLabels,
    ImageStripAllMetadata,
}

/// Lifecycle state of an asynchronous file conversion job.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WireConvertState {
    Running,
    Done,
    Failed,
    Cancelled,
}

/// Bounded status snapshot returned by `StartConvertJob` / `PollConvertJob`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WireConvertStatus {
    pub job_id: u64,
    pub state: WireConvertState,
    pub percent: u8,
    pub stage: String,
    pub error: Option<String>,
    pub output_paths: Vec<String>,
    pub text_payload: Option<String>,
    pub original_bytes: u64,
    pub output_bytes: u64,
    pub bundled_zip: bool,
}

/// Mode of an active ephemeral LAN QR Share session (`US-07`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum LanShareMode {
    Send,
    Receive,
}

/// Live in-progress upload status for an active LAN Receive transfer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LanTransferProgressDto {
    pub filename: String,
    pub received_bytes: u64,
    pub total_bytes: u64,
}

/// Kind of item staged during a LAN Receive session.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum LanReceivedItemKind {
    Text,
    File,
}

/// Metadata summary of an item received from a phone and staged before adding to History/Clipboard.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LanReceivedItemDto {
    pub item_id: u64,
    pub kind: LanReceivedItemKind,
    pub label: String,
    pub preview: String,
    pub size_bytes: u64,
    pub received_at_ms: i64,
    pub committed: bool,
}

/// P1 IPC request operations. Later slices extend this versioned DTO.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Request {
    Handshake {
        min_version: u16,
        max_version: u16,
    },
    GetSnapshot,
    Ping,
    ListClips {
        limit: u32,
    },
    ListClipsMostUsed {
        limit: u32,
    },
    ListClipsPage {
        limit: u32,
        offset: u32,
    },
    ListClipsAfter {
        limit: u32,
        cursor: Option<ClipCursor>,
    },
    SearchClips {
        text: String,
        pinned_only: bool,
        source_app: Option<String>,
        since_ms: Option<i64>,
        limit: u32,
    },
    SetPinned {
        sequence: u64,
        clip_id: u64,
        pinned: bool,
    },
    DeleteClip {
        sequence: u64,
        clip_id: u64,
    },
    SetCapture {
        sequence: u64,
        enabled: bool,
    },
    CopyClip {
        sequence: u64,
        clip_id: u64,
        observed_sequence: u32,
    },
    PasteClip {
        sequence: u64,
        clip_id: u64,
        target_hwnd: u64,
        target_pid: u32,
        observed_sequence: u32,
    },
    /// Explicitly authorized one-time paste of a RAM-only sensitive item (`P4-01`, `FR-23`).
    /// Removes the secret from RAM immediately upon successful clipboard publication.
    PasteSensitiveConfirmed {
        sequence: u64,
        clip_id: u64,
        target_hwnd: u64,
        target_pid: u32,
        observed_sequence: u32,
    },
    PasteAsFile {
        sequence: u64,
        clip_id: u64,
        target_hwnd: u64,
        target_pid: u32,
        observed_sequence: u32,
    },
    PasteText {
        sequence: u64,
        text: String,
        target_hwnd: u64,
        target_pid: u32,
        observed_sequence: u32,
    },
    GetClearImpact,
    ClearHistory {
        sequence: u64,
        confirmed_revision: u64,
    },
    RepairFts {
        sequence: u64,
    },
    PauseCapture {
        sequence: u64,
        duration_secs: u64,
    },
    /// Requests orderly daemon shutdown identical to `--stop` (used by tray Quit).
    QuitDaemon {
        sequence: u64,
    },
    SetIgnoreNextCopy {
        sequence: u64,
        armed: bool,
    },
    GetIgnoreNextCopy,
    StartLanShareSend {
        sequence: u64,
        clip_id: u64,
    },
    StartLanShareReceive {
        sequence: u64,
    },
    ExtendLanShareTtl {
        sequence: u64,
        add_secs: u64,
    },
    CommitLanReceivedItem {
        sequence: u64,
        item_id: u64,
        copy_to_clipboard: bool,
    },
    CommitAllLanReceivedItems {
        sequence: u64,
    },
    DiscardLanReceivedItem {
        sequence: u64,
        item_id: u64,
    },
    StopLanShare {
        sequence: u64,
    },
    GetLanShareStatus,
    SetClipNote {
        sequence: u64,
        clip_id: u64,
        note: String,
    },
    GetClipNote {
        clip_id: u64,
    },
    SetTemplateTargetApps {
        sequence: u64,
        template_id: u64,
        target_apps: Vec<String>,
    },
    GetTemplateTargetApps {
        template_id: u64,
    },
    SetAutostart {
        sequence: u64,
        enabled: bool,
    },
    UpdateClipBody {
        sequence: u64,
        clip_id: u64,
        body: String,
    },
    ListSessions,
    SaveSession {
        sequence: u64,
        name: String,
        clip_ids: Vec<u64>,
    },
    GetSessionClips {
        session_id: u64,
        limit: u32,
    },
    SetSessionLastViewed {
        sequence: u64,
        session_id: u64,
        clip_id: u64,
    },
    DeleteSession {
        sequence: u64,
        session_id: u64,
    },
    RenameSession {
        sequence: u64,
        session_id: u64,
        name: String,
    },
    GetClipBody {
        clip_id: u64,
    },
    GetClipThumbnail {
        clip_id: u64,
        max_width: u32,
        max_height: u32,
    },
    GetClipAnimation {
        clip_id: u64,
        max_width: u32,
        max_height: u32,
    },
    GetClipHtml {
        clip_id: u64,
    },
    GetFilePreview {
        clip_id: u64,
    },
    GetFilePreviewAt {
        clip_id: u64,
        file_index: u32,
    },
    /// Probes bounded audio/video header metadata in the daemon (zero UI-thread disk I/O).
    ProbeMediaMeta {
        clip_id: u64,
    },
    DetectQr {
        clip_id: u64,
    },
    ExtractOcr {
        clip_id: u64,
    },
    ResizeImageAsFile {
        sequence: u64,
        clip_id: u64,
        scale_percent: u32,
        target_hwnd: u64,
        target_pid: u32,
        observed_sequence: u32,
    },
    GetBlacklist,
    SetAppBlacklisted {
        sequence: u64,
        app_exe: String,
        blacklisted: bool,
    },
    GetPrivacyRules,
    SetIgnorePattern {
        sequence: u64,
        pattern: String,
        enabled: bool,
    },
    SetIgnoredFormat {
        sequence: u64,
        format_name: String,
        enabled: bool,
    },
    GetSourceTitleEnabled,
    SetSourceTitleEnabled {
        sequence: u64,
        enabled: bool,
    },
    ListClipFormats {
        clip_id: u64,
    },
    PasteClipFormat {
        sequence: u64,
        clip_id: u64,
        format_tag: String,
        target_hwnd: u64,
        target_pid: u32,
        observed_sequence: u32,
    },
    GetRetentionPolicy,
    SetRetentionPolicy {
        sequence: u64,
        text_days: u32,
        media_days: u32,
        max_items: u32,
    },
    GetHealthReport,
    VacuumDatabase {
        sequence: u64,
    },
    ClearTempCache {
        sequence: u64,
    },
    ExportEncryptedBackup {
        sequence: u64,
        output_path: String,
        passphrase: String,
    },
    ImportEncryptedBackup {
        sequence: u64,
        input_path: String,
        passphrase: String,
    },
    GetStorageStats,
    SetMediaQuota {
        sequence: u64,
        quota_mb: u32,
    },
    PruneStorageNow {
        sequence: u64,
    },
    ListTemplates {
        query: Option<String>,
        limit: u32,
    },
    CreateTemplate {
        sequence: u64,
        title: String,
        shortcut: String,
        category: String,
        tags: String,
        body: String,
    },
    UpdateTemplate {
        sequence: u64,
        template_id: u64,
        expected_version: u64,
        title: String,
        shortcut: String,
        category: String,
        tags: String,
        body: String,
    },
    DeleteTemplate {
        sequence: u64,
        template_id: u64,
    },
    ConvertClipToTemplate {
        sequence: u64,
        clip_id: u64,
        title: String,
        shortcut: String,
    },
    UseTemplate {
        sequence: u64,
        template_id: u64,
        expected_version: u64,
        values: Vec<(String, String)>,
        target_hwnd: u64,
        target_pid: u32,
        observed_sequence: u32,
    },
    SetLocale {
        sequence: u64,
        locale: String,
    },
    ExportConfigPack,
    ImportConfigPack {
        sequence: u64,
        json: String,
    },
    CompressPdf {
        sequence: u64,
        input_path: String,
    },
    StartConvertJob {
        sequence: u64,
        job_id: u64,
        kind: WireConvertKind,
        input_paths: Vec<String>,
        range_arg: String,
        start_arg: String,
        end_arg: String,
        allow_remote: bool,
    },
    PollConvertJob {
        job_id: u64,
    },
    CancelConvertJob {
        sequence: u64,
        job_id: u64,
    },
    SaveConvertNextToOriginal {
        sequence: u64,
        job_id: u64,
        original_path: String,
        suffix: String,
    },
    ProbeFfmpegTier3,
    InstallFfmpegAddon,
    PollFfmpegAddonInstall,
    CancelFfmpegAddonInstall,
    RemoveFfmpegAddon {
        sequence: u64,
    },
    ListWorkspaces,
    SwitchWorkspace {
        sequence: u64,
        workspace_id: String,
    },
    UpsertWorkspace {
        sequence: u64,
        id: Option<String>,
        name: String,
        accent_color: String,
    },
    DeleteWorkspace {
        sequence: u64,
        workspace_id: String,
        reassign_to_default: bool,
    },
    MoveClipWorkspace {
        sequence: u64,
        clip_id: u64,
        target_workspace_id: String,
    },
    ToggleItemGlobal {
        sequence: u64,
        is_template: bool,
        item_id: u64,
        is_global: bool,
    },
    SetPresentationMode {
        sequence: u64,
        active: bool,
        allow_pins_templates: bool,
    },
    GetShiftInsertApps,
    SetAppShiftInsert {
        sequence: u64,
        app_exe: String,
        enabled: bool,
    },
    PrepareDragExport {
        clip_id: u64,
    },
    GetHotkeySettings,
    ProbeHotkeyConflicts,
    SetHotkeyPreset {
        sequence: u64,
        preset: String,
    },
    SetWinVOverride {
        sequence: u64,
        enabled: bool,
    },
    GetTranslationSettings,
    SetTranslationSettings {
        sequence: u64,
        preset: String,
        default_target_lang: String,
    },
    StartTranslateClip {
        clip_id: u64,
        target_lang: Option<String>,
        preset_override: Option<String>,
        text_override: Option<String>,
    },
    PollTranslateJob {
        job_id: u64,
    },
    CancelTranslateJob {
        job_id: u64,
    },
    InstallTranslationAddon {
        preset: String,
        target_lang: Option<String>,
    },
    PollAddonInstall,
    CancelAddonInstall,
    RemoveTranslationAddon {
        sequence: u64,
        preset: Option<String>,
    },
    GetMediaToolsSettings,
    SetMediaToolsSettings {
        sequence: u64,
        default_max_dim: u32,
        default_image_format: String,
        pdf_mode: String,
    },
    ResizeImageMaxDim {
        sequence: u64,
        clip_id: u64,
        max_dim: u32,
        format: String,
    },
    ExtractOcrStructured {
        clip_id: u64,
        engine_override: Option<String>,
    },
    GetOcrSettings,
    SetOcrSettings {
        sequence: u64,
        default_engine: String,
        auto_fallback: bool,
    },
    InstallOcrAddon,
    PollOcrAddonInstall,
    CancelOcrAddonInstall,
    RemoveOcrAddon {
        sequence: u64,
    },
    /// Lightweight best-effort cancellation hint for an in-flight request ID.
    CancelRequest {
        request_id: u64,
    },
    /// Asks the daemon to release SQLite page caches (`PRAGMA shrink_memory`) after UI idle hide.
    TrimMemory,
    /// Re-verifies clipboard listener registration after Windows sleep/wake (`WM_POWERBROADCAST`).
    VerifyCaptureListener,
    /// Inserts the 3 interactive onboarding sample clips (`#10B981`, `36.5c`, `utm_*` URL).
    SeedOnboardingSamples {
        sequence: u64,
    },
    /// Removes only the clips previously created by `SeedOnboardingSamples`.
    ClearOnboardingSamples {
        sequence: u64,
    },
    /// Daemon-owned bounded HTTP GET (link preview, OG image, public threat feeds).
    EgressGet {
        url: String,
        max_bytes: u32,
    },
    /// Daemon-owned bounded JSON POST without redirects (opt-in BYOK AI adapter).
    EgressAiPost {
        endpoint_url: String,
        api_key: String,
        body: String,
        allow_private_ips: bool,
    },
    /// Daemon-owned bounded OCR on an ephemeral screen-snip PNG/BMP (`<= 700 KiB`).
    RunImageOcr {
        image_bytes: Vec<u8>,
    },
    /// Returns current GitHub Release auto-update status and preference.
    GetUpdateStatus,
    /// Persists opt-in background auto-check preference.
    SetAutoUpdateEnabled {
        sequence: u64,
        enabled: bool,
    },
    /// Starts a non-blocking GitHub Releases latest-version check.
    CheckForUpdates,
    /// Starts a non-blocking download, SHA-256 verification, and staging of the available update.
    StartUpdateDownload,
    /// Cancels an active update check or download.
    CancelUpdate,
    /// Launches the verified detached updater helper and shuts down the daemon for replacement.
    ApplyStagedUpdate {
        sequence: u64,
        #[serde(default)]
        ui_pid: Option<u32>,
    },
}

/// Keyset cursor for `O(log N)` pagination ordered by `(latest_ms DESC, id DESC)`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClipCursor {
    pub pinned: bool,
    pub latest_ms: i64,
    pub id: u64,
}

/// Recognized OCR word with normalized coordinates in basis points (`0..=10000`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OcrWordDto {
    pub text: String,
    pub x_bp: u16,
    pub y_bp: u16,
    pub w_bp: u16,
    pub h_bp: u16,
}

/// Recognized OCR line composed of ordered words and its enclosing box (`0..=10000`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OcrLineDto {
    pub words: Vec<OcrWordDto>,
    pub x_bp: u16,
    pub y_bp: u16,
    pub w_bp: u16,
    pub h_bp: u16,
}

/// Structured OCR output returned to the UI for interactive overlay selection & editing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OcrDocumentDto {
    pub lines: Vec<OcrLineDto>,
    pub engine_used: String,
    pub fallback_used: bool,
    pub image_width: u32,
    pub image_height: u32,
}

/// Persisted OCR engine preference & optional add-on status.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OcrSettingsDto {
    pub default_engine: String,
    pub auto_fallback: bool,
    pub accurate_installed: bool,
    pub accurate_disk_bytes: u64,
}

/// Lifecycle phase for GitHub Releases update checking and staged installation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum UpdatePhase {
    Idle,
    Checking,
    UpToDate,
    Available,
    Downloading,
    Verifying,
    ReadyToInstall,
    Applying,
    Failed,
    Cancelled,
}

/// Install distribution mode detected from the running executable location.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum UpdateInstallKind {
    Portable,
    Msi,
}

/// Bounded update state exposed over IPC (never exposes local filesystem paths).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdateStatusDto {
    pub phase: UpdatePhase,
    pub current_version: String,
    pub latest_version: Option<String>,
    pub release_url: Option<String>,
    pub install_kind: UpdateInstallKind,
    pub auto_check_enabled: bool,
    pub last_check_ms: i64,
    pub downloaded_bytes: u64,
    pub total_bytes: u64,
    pub error_code: Option<WireErrorCode>,
    pub error_message: Option<String>,
}

/// Versioned request envelope sent from `clipvaz-ui` to `clipvaz-daemon`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RequestEnvelope {
    pub version: u16,
    pub connection_nonce: u64,
    pub request_id: u64,
    pub request: Request,
}

/// Typed reply payload returned by `clipvaz-daemon`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Reply {
    HandshakeOk {
        version: u16,
        daemon_instance_id: u64,
        connection_nonce: u64,
    },
    Snapshot {
        capture: CaptureMode,
        active_paste: Option<PasteStatus>,
        paused_until_ms: Option<i64>,
        autostart_enabled: bool,
        locale: String,
    },
    Pong,
    ClipsPage {
        items: Vec<ClipSummaryDto>,
    },
    ClipsPagePaged {
        items: Vec<ClipSummaryDto>,
        has_more: bool,
    },
    ClipsPageCursor {
        items: Vec<ClipSummaryDto>,
        has_more: bool,
        next_cursor: Option<ClipCursor>,
    },
    SessionsPage {
        sessions: Vec<SessionSummaryDto>,
    },
    SessionSaved {
        session: SessionSummaryDto,
    },
    ClipBody {
        body: String,
    },
    ClipHtml {
        html: String,
    },
    FilePreview {
        summary: String,
        snippet: Option<String>,
        has_image_thumb: bool,
        missing_count: u32,
        file_count: u32,
    },
    MediaMeta {
        clip_id: u64,
        badge: Option<String>,
        duration_ms: Option<u64>,
    },
    ExtractedText {
        text: String,
    },
    Blacklist {
        defaults: Vec<String>,
        custom: Vec<String>,
    },
    PrivacyRules {
        ignore_patterns: Vec<String>,
        default_ignored_formats: Vec<String>,
        custom_ignored_formats: Vec<String>,
    },
    SourceTitleSetting {
        enabled: bool,
    },
    ClipFormats {
        clip_id: u64,
        formats: Vec<String>,
    },
    RetentionPolicy {
        text_days: u32,
        media_days: u32,
        max_items: u32,
    },
    HealthReport {
        db_bytes: u64,
        media_bytes: u64,
        temp_bytes: u64,
        daemon_ram_bytes: u64,
        total_clips: u64,
        protected_clips: u64,
        hotkey_conflict: bool,
    },
    IgnoreNextCopyState {
        armed: bool,
    },
    LanShareStatus {
        active: bool,
        mode: Option<LanShareMode>,
        url: Option<String>,
        expires_at_ms: Option<i64>,
        transfer_count: u32,
        active_upload: Option<LanTransferProgressDto>,
        received_items: Vec<LanReceivedItemDto>,
    },
    ClipNote {
        clip_id: u64,
        note: String,
    },
    TemplateTargetApps {
        template_id: u64,
        target_apps: Vec<String>,
    },
    StorageStats {
        media_bytes: u64,
        media_quota_mb: u32,
        total_clips: u64,
        protected_clips: u64,
    },
    PruneOk {
        operation_id: u64,
        removed_clips: u64,
        freed_bytes: u64,
    },
    BackupOk {
        operation_id: u64,
        bytes: u64,
    },
    TemplatesPage {
        items: Vec<TemplateDto>,
    },
    TemplateOk {
        operation_id: u64,
        template: TemplateDto,
    },
    ConfigPack {
        json: String,
    },
    ConfigImported {
        operation_id: u64,
        templates_imported: u32,
        blacklist_imported: u32,
    },
    PdfCompressed {
        operation_id: u64,
        original_bytes: u64,
        output_bytes: u64,
        output_path: String,
        smaller: bool,
    },
    ConvertJobStatus {
        status: WireConvertStatus,
    },
    ConvertSaved {
        operation_id: u64,
        saved_path: String,
    },
    FfmpegAvailability {
        available: bool,
        managed_installed: bool,
        disk_bytes: u64,
    },
    ShiftInsertApps {
        apps: Vec<String>,
    },
    DragExportReady {
        text: Option<String>,
        file_path: Option<String>,
    },
    HotkeySettings {
        preset: String,
        win_v_override: bool,
        hotkey_conflict: bool,
    },
    HotkeyConflicts {
        conflicted_presets: Vec<String>,
    },
    TranslationSettings {
        status: TranslationStatusDto,
    },
    TranslationAddonMissing {
        preset: String,
        target_lang: String,
        download_size_mb: u32,
        model_label: String,
    },
    TranslationJobStatus {
        job: TranslationJobStatusDto,
    },
    AddonInstallStatus {
        status: AddonInstallStatusDto,
    },
    MediaToolsSettings {
        default_max_dim: u32,
        default_image_format: String,
        pdf_mode: String,
    },
    OcrStructured {
        doc: OcrDocumentDto,
    },
    OcrSettings {
        settings: OcrSettingsDto,
    },
    ImageResized {
        path: String,
        original_bytes: u64,
        output_bytes: u64,
        width: u32,
        height: u32,
        format: String,
    },
    ClipThumbnail {
        width: u32,
        height: u32,
        orig_width: u32,
        orig_height: u32,
        byte_len: u64,
        bgra_premul: Vec<u8>,
    },
    ClipAnimation {
        width: u32,
        height: u32,
        orig_width: u32,
        orig_height: u32,
        delays_ms: Vec<u16>,
        frames_bgra: Vec<Vec<u8>>,
    },
    MutationOk {
        operation_id: u64,
    },
    PasteResult {
        status: PasteStatus,
    },
    ClearImpact {
        clip_count: u64,
        pinned_count: u64,
    },
    WorkspacesList {
        workspaces: Vec<WireWorkspaceDto>,
        active_workspace_id: String,
        presentation: WirePresentationState,
    },
    WorkspaceAck {
        active_workspace_id: String,
        presentation: WirePresentationState,
    },
    /// Raw bounded HTTP response body returned by daemon-owned `egress`.
    EgressBytes {
        status: u16,
        body: Vec<u8>,
    },
    /// Bounded UTF-8 text extracted by daemon-owned OCR (`RunImageOcr`).
    OcrText {
        text: String,
    },
    /// Current GitHub Releases update state and auto-check preference.
    UpdateStatus {
        status: UpdateStatusDto,
    },
    Error {
        code: WireErrorCode,
    },
}

/// Versioned reply envelope binding responses to connection, instance, and revision.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReplyEnvelope {
    pub version: u16,
    pub connection_nonce: u64,
    pub request_id: u64,
    pub daemon_instance_id: u64,
    pub revision: u64,
    pub reply: Reply,
}

impl Request {
    /// Centralized protocol-seam bounds validation executed before daemon handler routing.
    /// Rejects oversized collections/strings early with `WireErrorCode::InvalidInput`.
    pub fn validate(&self) -> Result<(), WireErrorCode> {
        match self {
            Request::UseTemplate { values, .. } => {
                if values.len() > 64
                    || values
                        .iter()
                        .any(|(k, v)| k.len() > 128 || v.len() > 64 * 1024)
                {
                    return Err(WireErrorCode::InvalidInput);
                }
            }
            Request::ExportEncryptedBackup { output_path, .. }
            | Request::ImportEncryptedBackup {
                input_path: output_path,
                ..
            } => {
                if output_path.is_empty() || output_path.len() > 1024 {
                    return Err(WireErrorCode::InvalidInput);
                }
            }
            Request::StartTranslateClip {
                text_override: Some(text),
                ..
            } if text.len() > 262_144 => {
                return Err(WireErrorCode::LimitExceeded);
            }
            Request::SaveConvertNextToOriginal {
                job_id,
                original_path,
                suffix,
                ..
            } if *job_id == 0
                || original_path.is_empty()
                || original_path.len() > 2048
                || suffix.len() > 48 =>
            {
                return Err(WireErrorCode::InvalidInput);
            }
            Request::EgressGet { url, max_bytes }
                if url.is_empty()
                    || url.len() > 2048
                    || *max_bytes == 0
                    || *max_bytes > 768 * 1024 =>
            {
                return Err(WireErrorCode::InvalidInput);
            }
            Request::EgressAiPost {
                endpoint_url,
                api_key,
                body,
                ..
            } if endpoint_url.is_empty()
                || endpoint_url.len() > 2048
                || api_key.len() > 1024
                || body.len() > 262_144 =>
            {
                return Err(WireErrorCode::InvalidInput);
            }
            Request::RunImageOcr { image_bytes } if image_bytes.is_empty() => {
                return Err(WireErrorCode::InvalidInput);
            }
            Request::RunImageOcr { image_bytes } if image_bytes.len() > 700 * 1024 => {
                return Err(WireErrorCode::LimitExceeded);
            }
            _ => {}
        }
        Ok(())
    }
}

/// Validates a frame body length before any body allocation.
pub fn validate_frame_len(len: u32) -> Result<usize, WireErrorCode> {
    let body_len = len as usize;
    if body_len == 0 {
        return Err(WireErrorCode::InvalidInput);
    }
    if body_len > MAX_FRAME_BODY_BYTES {
        return Err(WireErrorCode::LimitExceeded);
    }
    Ok(body_len)
}

/// Shared `WM_APP` message offsets between `clipvaz-daemon` and `clipvaz-ui`.
pub const WM_APP_WAKE_UI_OFFSET: u32 = 1;
pub const WM_APP_SHOW_POPUP_OFFSET: u32 = 2;
pub const WM_APP_OPEN_SETTINGS_OFFSET: u32 = 3;
pub const WM_APP_TRAY_MENU_OFFSET: u32 = 4;
pub const WM_APP_SHOW_PASTE_STATUS_OFFSET: u32 = 5;

/// Validates an instance/session key (`1..=64` ASCII `[A-Za-z0-9_-]`).
pub fn validate_instance_key(session_key: &str) -> Result<&str, WireErrorCode> {
    if session_key.is_empty()
        || session_key.len() > 64
        || !session_key
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        return Err(WireErrorCode::InvalidInput);
    }
    Ok(session_key)
}

/// Builds a bounded local pipe name scoped to a caller-supplied instance key.
pub fn pipe_name_for_session(session_key: &str) -> Result<String, WireErrorCode> {
    let key = validate_instance_key(session_key)?;
    let mut name = String::with_capacity(PIPE_NAME_PREFIX.len() + key.len());
    name.push_str(PIPE_NAME_PREFIX);
    name.push_str(key);
    Ok(name)
}

/// Canonical global popup hotkey presets shared across daemon and UI (`FR-08`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum HotkeyPreset {
    #[default]
    WinV,
    AltV,
    CtrlAltV,
    WinShiftV,
    CtrlShiftV,
}

impl HotkeyPreset {
    pub const ALL: [Self; 5] = [
        Self::WinV,
        Self::AltV,
        Self::CtrlAltV,
        Self::WinShiftV,
        Self::CtrlShiftV,
    ];

    pub const fn as_slug(self) -> &'static str {
        match self {
            Self::WinV => "win_v",
            Self::AltV => "alt_v",
            Self::CtrlAltV => "ctrl_alt_v",
            Self::WinShiftV => "win_shift_v",
            Self::CtrlShiftV => "ctrl_shift_v",
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::WinV => "Win+V",
            Self::AltV => "Alt+V",
            Self::CtrlAltV => "Ctrl+Alt+V",
            Self::WinShiftV => "Win+Shift+V",
            Self::CtrlShiftV => "Ctrl+Shift+V",
        }
    }

    pub fn from_slug(raw: &str) -> Option<Self> {
        match raw.trim() {
            "win_v" => Some(Self::WinV),
            "alt_v" => Some(Self::AltV),
            "ctrl_alt_v" => Some(Self::CtrlAltV),
            "win_shift_v" => Some(Self::WinShiftV),
            "ctrl_shift_v" => Some(Self::CtrlShiftV),
            _ => None,
        }
    }

    pub fn from_slug_or_default(raw: &str) -> Self {
        Self::from_slug(raw).unwrap_or_default()
    }
}

/// Returns `["--instance", key]` when `key` identifies a non-default isolated instance.
pub fn instance_cli_args(instance_key: &str) -> Vec<&str> {
    if instance_key.is_empty() || instance_key == "v1" || instance_key == "default" {
        Vec::new()
    } else {
        vec!["--instance", instance_key]
    }
}

/// Maps an instance key to its isolated Win32 popup window class name.
pub fn ui_window_class_for_instance(instance_key: &str) -> String {
    if instance_key.is_empty() || instance_key == "v1" || instance_key == "default" {
        "ClipvazPopupV1".to_owned()
    } else {
        format!("ClipvazPopupV1_{instance_key}")
    }
}

/// Builds a validated per-instance tray menu ack kernel event name.
pub fn tray_ack_event_name(instance_key: &str) -> Result<String, WireErrorCode> {
    let key = validate_instance_key(instance_key)?;
    Ok(format!("Local\\clipvaz-tray-ack-{key}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::frame::{FrameIoError, decode_body, encode_frame, read_frame};
    use std::io::Cursor;

    #[test]
    fn frame_len_enforces_exact_bounds() {
        assert_eq!(validate_frame_len(0), Err(WireErrorCode::InvalidInput));
        assert_eq!(validate_frame_len(1), Ok(1));
        assert_eq!(
            validate_frame_len(MAX_FRAME_BODY_BYTES as u32),
            Ok(MAX_FRAME_BODY_BYTES)
        );
        assert_eq!(
            validate_frame_len(MAX_FRAME_BODY_BYTES as u32 + 1),
            Err(WireErrorCode::LimitExceeded)
        );
    }

    #[test]
    fn pipe_name_rejects_traversal_and_empty() {
        assert_eq!(pipe_name_for_session(""), Err(WireErrorCode::InvalidInput));
        assert_eq!(
            pipe_name_for_session(r"..\other"),
            Err(WireErrorCode::InvalidInput)
        );
        assert_eq!(
            pipe_name_for_session("s_1-ok"),
            Ok(r"\\.\pipe\clipvaz-v1-s_1-ok".to_owned())
        );
    }

    #[test]
    fn request_roundtrips_and_rejects_trailing_bytes() {
        let req = RequestEnvelope {
            version: PROTOCOL_VERSION,
            connection_nonce: 42,
            request_id: 7,
            request: Request::SearchClips {
                text: "jakarta".to_owned(),
                pinned_only: false,
                source_app: Some("alpha".to_owned()),
                since_ms: Some(1_000),
                limit: 20,
            },
        };
        let frame = encode_frame(&req).expect("encode");
        let mut cursor = Cursor::new(&frame);
        let decoded: RequestEnvelope = read_frame(&mut cursor).expect("decode");
        assert_eq!(decoded, req);

        let mut with_trailing = frame[FRAME_HEADER_BYTES..].to_vec();
        with_trailing.push(0xFF);
        assert_eq!(
            decode_body::<RequestEnvelope>(&with_trailing),
            Err(WireErrorCode::InvalidInput)
        );
    }

    #[test]
    fn read_frame_rejects_oversized_and_truncated_input() {
        let oversized = (MAX_FRAME_BODY_BYTES as u32 + 1).to_le_bytes();
        let mut cursor = Cursor::new(oversized);
        assert!(matches!(
            read_frame::<_, RequestEnvelope>(&mut cursor),
            Err(FrameIoError::Wire(WireErrorCode::LimitExceeded))
        ));

        let truncated = [10u8, 0, 0, 0, 1, 2, 3];
        let mut cursor = Cursor::new(truncated);
        assert!(matches!(
            read_frame::<_, RequestEnvelope>(&mut cursor),
            Err(FrameIoError::UnexpectedEof)
        ));
    }

    #[test]
    fn translation_request_and_reply_roundtrip() {
        let req = RequestEnvelope {
            version: PROTOCOL_VERSION,
            connection_nonce: 9,
            request_id: 11,
            request: Request::StartTranslateClip {
                clip_id: 42,
                target_lang: Some("id".to_owned()),
                preset_override: Some("fast".to_owned()),
                text_override: None,
            },
        };
        let frame = encode_frame(&req).expect("encode req");
        let mut cursor = Cursor::new(&frame);
        let decoded: RequestEnvelope = read_frame(&mut cursor).expect("decode req");
        assert_eq!(decoded, req);

        let rep = ReplyEnvelope {
            version: PROTOCOL_VERSION,
            connection_nonce: 9,
            request_id: 11,
            daemon_instance_id: 1,
            revision: 5,
            reply: Reply::TranslationJobStatus {
                job: TranslationJobStatusDto {
                    job_id: 1,
                    clip_id: 42,
                    phase: TranslationJobPhase::Completed,
                    completed_chunks: 1,
                    total_chunks: 1,
                    source_lang: "en".to_owned(),
                    target_lang: "id".to_owned(),
                    preset: "fast".to_owned(),
                    from_cache: false,
                    translated_text: Some("Halo dunia".to_owned()),
                    error_code: None,
                },
            },
        };
        let rep_frame = encode_frame(&rep).expect("encode rep");
        let mut rep_cursor = Cursor::new(&rep_frame);
        let decoded_rep: ReplyEnvelope = read_frame(&mut rep_cursor).expect("decode rep");
        assert_eq!(decoded_rep, rep);
    }

    #[test]
    fn request_validate_rejects_oversized_use_template_values() {
        let ok = Request::UseTemplate {
            sequence: 1,
            template_id: 1,
            expected_version: 1,
            values: vec![("name".to_owned(), "Clipvaz".to_owned())],
            target_hwnd: 0,
            target_pid: 0,
            observed_sequence: 0,
        };
        assert_eq!(ok.validate(), Ok(()));

        let too_many = Request::UseTemplate {
            sequence: 1,
            template_id: 1,
            expected_version: 1,
            values: (0..65).map(|i| (format!("k{i}"), "v".to_owned())).collect(),
            target_hwnd: 0,
            target_pid: 0,
            observed_sequence: 0,
        };
        assert_eq!(too_many.validate(), Err(WireErrorCode::InvalidInput));
    }

    #[test]
    fn request_validate_enforces_run_image_ocr_bounds() {
        let empty = Request::RunImageOcr {
            image_bytes: Vec::new(),
        };
        assert_eq!(empty.validate(), Err(WireErrorCode::InvalidInput));

        let ok = Request::RunImageOcr {
            image_bytes: vec![0x89, b'P', b'N', b'G'],
        };
        assert_eq!(ok.validate(), Ok(()));

        let too_large = Request::RunImageOcr {
            image_bytes: vec![0u8; 700 * 1024 + 1],
        };
        assert_eq!(too_large.validate(), Err(WireErrorCode::LimitExceeded));
    }

    #[test]
    fn quit_daemon_request_roundtrips_and_validates() {
        let req = RequestEnvelope {
            version: PROTOCOL_VERSION,
            connection_nonce: 42,
            request_id: 7,
            request: Request::QuitDaemon { sequence: 9 },
        };
        assert_eq!(req.request.validate(), Ok(()));
        let frame = encode_frame(&req).expect("encode quit daemon");
        let mut cursor = Cursor::new(&frame);
        let decoded: RequestEnvelope = read_frame(&mut cursor).expect("decode quit daemon");
        assert_eq!(decoded, req);
    }

    #[test]
    fn instance_window_and_tray_ack_helpers_validate_and_isolate() {
        assert_eq!(ui_window_class_for_instance("v1"), "ClipvazPopupV1");
        assert_eq!(ui_window_class_for_instance("default"), "ClipvazPopupV1");
        assert_eq!(
            ui_window_class_for_instance("e2e_42"),
            "ClipvazPopupV1_e2e_42"
        );
        assert_eq!(
            tray_ack_event_name("v1").as_deref(),
            Ok("Local\\clipvaz-tray-ack-v1")
        );
        assert_eq!(
            tray_ack_event_name("../bad"),
            Err(WireErrorCode::InvalidInput)
        );
        assert_eq!(tray_ack_event_name(""), Err(WireErrorCode::InvalidInput));
    }

    #[test]
    fn hotkey_preset_and_instance_cli_args_roundtrip() {
        assert_eq!(HotkeyPreset::default(), HotkeyPreset::WinV);
        assert_eq!(HotkeyPreset::default().as_slug(), "win_v");
        assert_eq!(HotkeyPreset::default().label(), "Win+V");
        for preset in HotkeyPreset::ALL {
            assert_eq!(HotkeyPreset::from_slug(preset.as_slug()), Some(preset));
            assert_eq!(HotkeyPreset::from_slug_or_default(preset.as_slug()), preset);
            assert!(!preset.label().is_empty());
        }
        assert_eq!(HotkeyPreset::from_slug("unknown"), None);
        assert_eq!(
            HotkeyPreset::from_slug_or_default("unknown"),
            HotkeyPreset::WinV
        );
        assert!(instance_cli_args("").is_empty());
        assert!(instance_cli_args("v1").is_empty());
        assert!(instance_cli_args("default").is_empty());
        assert_eq!(instance_cli_args("e2e_42"), vec!["--instance", "e2e_42"]);
    }
}
