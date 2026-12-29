//! SQLite WAL FULL + FTS5 trigram storage adapter (P1-04).
//! Enforces foreign keys, versioned semantic-format identity (`AC-02.6`),
//! bounded per-copy occurrence provenance (`AC-26.3`), and FTS-only repair.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use clipvaz_core::template::{
    MAX_TEMPLATE_BODY_BYTES, MAX_TEMPLATE_CATEGORY_BYTES, MAX_TEMPLATE_SHORTCUT_BYTES,
    MAX_TEMPLATE_TAGS_BYTES, MAX_TEMPLATE_TITLE_BYTES, escape_template_literal, parse_template,
};
use clipvaz_core::{ClipId, ClipKind};
use rusqlite::{Connection, ErrorCode, OptionalExtension, TransactionBehavior, params};
use serde::{Deserialize, Serialize};

use crate::crypto::LocalCipher;

pub(crate) const SCHEMA_VERSION: i64 = 13;
const MAX_SESSIONS_STORED: i64 = 32;
const MAX_CLIPS_PER_SESSION: usize = 50;
const MAX_SESSION_NAME_LEN: usize = 64;
const BUSY_TIMEOUT_MS: u32 = 100;
const DEDUP_USE_WINDOW_MS: i64 = 300;
const MAX_OCCURRENCES_PER_CLIP: i64 = 32;
const OCCURRENCE_RETENTION_MS: i64 = 30 * 86_400 * 1_000;
pub const DEFAULT_MEDIA_QUOTA_MB: u32 = 256;
pub const MIN_MEDIA_QUOTA_MB: u32 = 32;
pub const MAX_MEDIA_QUOTA_MB: u32 = 4_096;
pub const MAX_CONFIG_PACK_BYTES: usize = 512 * 1024;
pub const CONFIG_PACK_SCHEMA_VERSION: u32 = 1;
const CLIP_RETENTION_MS: i64 = 30 * 86_400 * 1_000;
const MAX_UNPROTECTED_CLIPS: i64 = 10_000;
const MAX_PREVIEW_CHARS: usize = 160;
const MAX_MEDIA_BLOB_BYTES: usize = 32 * 1024 * 1024;
const IDENTITY_TAG: &[u8] = b"clipvaz-id-v1";

static STAGE_SEQ: AtomicU64 = AtomicU64::new(1);

#[derive(Debug)]
pub enum StorageError {
    Sql(rusqlite::Error),
    Io(std::io::Error),
    IncompatibleSchema { found: i64, supported: i64 },
    ConfirmedCorruption(String),
    InvariantViolation(&'static str),
    HashCollision,
}

impl StorageError {
    /// Returns true for transient lock/permission/disk/I/O failures that must never
    /// trigger destructive DB replacement (`NEG-30`, `NFR-08`).
    pub fn is_transient(&self) -> bool {
        match self {
            Self::Sql(rusqlite::Error::SqliteFailure(err, _)) => matches!(
                err.code,
                ErrorCode::DatabaseBusy
                    | ErrorCode::DatabaseLocked
                    | ErrorCode::SystemIoFailure
                    | ErrorCode::PermissionDenied
                    | ErrorCode::ReadOnly
                    | ErrorCode::DiskFull
            ),
            Self::Io(_) => true,
            _ => false,
        }
    }
}

impl std::fmt::Display for StorageError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Sql(err) => write!(f, "sqlite error: {err}"),
            Self::Io(err) => write!(f, "storage i/o error: {err}"),
            Self::IncompatibleSchema { found, supported } => {
                write!(
                    f,
                    "incompatible schema version {found} (supported: {supported})"
                )
            }
            Self::ConfirmedCorruption(detail) => write!(f, "confirmed db corruption: {detail}"),
            Self::InvariantViolation(msg) => write!(f, "storage invariant failed: {msg}"),
            Self::HashCollision => f.write_str("canonical content hash collision"),
        }
    }
}

impl From<rusqlite::Error> for StorageError {
    fn from(err: rusqlite::Error) -> Self {
        if let rusqlite::Error::SqliteFailure(code, ref detail) = err
            && matches!(
                code.code,
                ErrorCode::DatabaseCorrupt | ErrorCode::NotADatabase
            )
        {
            return Self::ConfirmedCorruption(
                detail.clone().unwrap_or_else(|| format!("{:?}", code.code)),
            );
        }
        Self::Sql(err)
    }
}

impl From<std::io::Error> for StorageError {
    fn from(err: std::io::Error) -> Self {
        Self::Io(err)
    }
}

/// Stored clip payload fetched for clipboard publication or thumbnail rendering.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClipPayload {
    Text {
        body: String,
        is_sensitive: bool,
    },
    RichText {
        text: String,
        html: Option<String>,
        rtf: Option<Vec<u8>>,
        svg: Option<Vec<u8>>,
        is_sensitive: bool,
    },
    Image {
        bytes: Vec<u8>,
        mime: String,
        png_companion: Option<Vec<u8>>,
        is_sensitive: bool,
    },
    FileList {
        paths: Vec<String>,
        is_sensitive: bool,
    },
}

/// Storage usage and configured media quota (`AC-01.9`, `AC-28.3`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StorageUsage {
    pub media_bytes: u64,
    pub media_quota_mb: u32,
    pub total_clips: u64,
    pub protected_clips: u64,
}

/// Local reusable template record stored in SQLite (`P4-03` / `FR-21`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TemplateRecord {
    pub id: u64,
    pub title: String,
    pub shortcut: String,
    pub version: u64,
    pub category: String,
    pub tags: String,
    pub body: String,
    pub updated_ms: i64,
    pub workspace_id: String,
    pub is_global: bool,
}

/// Validated input fields for creating or updating a local template.
#[derive(Debug, Clone, Copy)]
pub struct TemplateInput<'a> {
    pub title: &'a str,
    pub shortcut: &'a str,
    pub category: &'a str,
    pub tags: &'a str,
    pub body: &'a str,
    pub now_ms: i64,
}

#[derive(Debug)]
pub enum TemplateStoreError {
    InvalidInput,
    NotFound,
    Conflict,
    PermissionDenied,
    Storage(StorageError),
}

impl From<StorageError> for TemplateStoreError {
    fn from(err: StorageError) -> Self {
        Self::Storage(err)
    }
}

impl From<rusqlite::Error> for TemplateStoreError {
    fn from(err: rusqlite::Error) -> Self {
        Self::Storage(StorageError::from(err))
    }
}

/// Summary returned after an atomic validated Config Pack JSON import (`FR-25`, `NEG-19`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigImportReport {
    pub templates_imported: u32,
    pub blacklist_imported: u32,
    pub custom_blacklist: Vec<String>,
    pub shift_insert_apps: Vec<String>,
}

#[derive(Debug, Serialize, Deserialize)]
struct ConfigPackTemplate {
    title: String,
    #[serde(default)]
    shortcut: String,
    #[serde(default)]
    category: String,
    #[serde(default)]
    tags: String,
    body: String,
}

#[derive(Debug, Serialize, Deserialize)]
struct ConfigPackV1 {
    schema_version: u32,
    #[serde(default)]
    scope_note: String,
    locale: String,
    media_quota_mb: u32,
    #[serde(default)]
    custom_blacklist: Vec<String>,
    #[serde(default)]
    shift_insert_apps: Vec<String>,
    #[serde(default)]
    translate_preset: Option<String>,
    #[serde(default)]
    translate_target_lang: Option<String>,
    #[serde(default)]
    templates: Vec<ConfigPackTemplate>,
}

/// Summary of an automatic or manual retention/quota prune run.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct PruneReport {
    pub removed_clips: u64,
    pub freed_bytes: u64,
}

/// Summary of startup/manual media staging & orphan reconciliation.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct ReconcileReport {
    pub removed_staging: usize,
    pub removed_orphans: usize,
    pub missing_blobs: usize,
}

/// Result of `PRAGMA wal_checkpoint(PASSIVE)`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CheckpointStats {
    pub busy: i64,
    pub log_pages: i64,
    pub checkpointed_pages: i64,
}

/// One semantic format captured from the clipboard.
pub struct FormatPart<'a> {
    pub tag: &'a str,
    pub bytes: &'a [u8],
}

/// Input bundle passed into the single writer transaction.
pub struct CaptureInput<'a> {
    pub kind: ClipKind,
    pub complete: bool,
    pub body: &'a str,
    pub formats: &'a [FormatPart<'a>],
    pub source_app: Option<&'a str>,
    pub captured_ms: i64,
    pub is_sensitive: bool,
}

/// Bundled inputs for committing a validated `CF_DIB` or `PNG` image clip.
pub struct ImageCommitInput<'a> {
    pub primary_bytes: &'a [u8],
    pub mime: &'a str,
    pub format_tag: &'a str,
    pub png_companion: Option<&'a [u8]>,
    pub preview: &'a str,
    pub source_app: Option<&'a str>,
    pub captured_ms: i64,
    pub is_sensitive: bool,
}

/// Result of a committed capture/dedup transaction.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CaptureOutcome {
    pub clip_id: ClipId,
    pub deduplicated: bool,
    pub use_count: u64,
}

/// Query filter for history listing and search.
#[derive(Debug, Default)]
pub struct SearchQuery<'a> {
    pub text: &'a str,
    pub pinned_only: bool,
    pub source_app: Option<&'a str>,
    pub since_ms: Option<i64>,
    pub limit: u32,
}

const CLIP_SUMMARY_SELECT_COLS: &str =
    "c.id, c.kind, c.preview, c.pinned, c.use_count, c.latest_ms, c.is_sensitive,
     (SELECT o.source_app FROM clip_occurrences o
      WHERE o.clip_id = c.id
      ORDER BY o.captured_ms DESC, o.id DESC
      LIMIT 1),
     (SELECT o.source_ref FROM clip_occurrences o
      WHERE o.clip_id = c.id AND o.source_ref IS NOT NULL
      ORDER BY o.captured_ms DESC, o.id DESC
      LIMIT 1),
     (SELECT o.source_title FROM clip_occurrences o
      WHERE o.clip_id = c.id AND o.source_title IS NOT NULL
      ORDER BY o.captured_ms DESC, o.id DESC
      LIMIT 1),
     NULLIF(c.note, ''),
     c.workspace_id,
     c.is_global,
     c.semantic_hint";

fn map_clip_summary_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<ClipSummary> {
    let kind_raw: String = r.get(1)?;
    Ok(ClipSummary {
        id: ClipId(r.get::<_, i64>(0)? as u64),
        kind: ClipKind::parse(&kind_raw).unwrap_or(ClipKind::Text),
        preview: r.get(2)?,
        pinned: r.get::<_, i64>(3)? != 0,
        use_count: r.get::<_, i64>(4)? as u64,
        latest_ms: r.get(5)?,
        is_sensitive: r.get::<_, i64>(6)? != 0,
        source_app: r.get(7)?,
        source_ref: r.get(8)?,
        source_title: r.get(9)?,
        note: r.get::<_, Option<String>>(10)?.filter(|n| !n.is_empty()),
        workspace_id: r
            .get::<_, String>(11)
            .unwrap_or_else(|_| clipvaz_core::workspace::DEFAULT_WORKSPACE_ID.to_owned()),
        is_global: r.get::<_, i64>(12).unwrap_or(0) != 0,
        semantic_hint: r.get::<_, Option<String>>(13).unwrap_or(None),
    })
}

/// Summary row returned to daemon callers without exposing SQL rows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClipSummary {
    pub id: ClipId,
    pub kind: ClipKind,
    pub preview: String,
    pub pinned: bool,
    pub use_count: u64,
    pub latest_ms: i64,
    pub is_sensitive: bool,
    pub source_app: Option<String>,
    pub source_ref: Option<String>,
    pub source_title: Option<String>,
    pub note: Option<String>,
    pub workspace_id: String,
    pub is_global: bool,
    pub semantic_hint: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionSummary {
    pub id: u64,
    pub name: String,
    pub clip_count: u32,
    pub updated_ms: i64,
    pub last_viewed_clip_id: Option<u64>,
    pub sample_previews: Vec<String>,
}

pub struct Store {
    // Drop `read_conn` BEFORE `conn` so the writer connection is the last handle
    // and SQLite can checkpoint & clean up `-wal`/`-shm` cleanly on close.
    pub(crate) read_conn: Connection,
    pub(crate) conn: Connection,
    pub(crate) db_path: PathBuf,
    pub(crate) media_dir: PathBuf,
    pub(crate) cipher: LocalCipher,
}

fn open_read_only_connection(path: &Path) -> Result<Connection, StorageError> {
    let ro = Connection::open_with_flags(
        path,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_URI,
    )?;
    ro.busy_timeout(std::time::Duration::from_millis(BUSY_TIMEOUT_MS as u64))?;
    ro.execute_batch(
        "PRAGMA query_only = ON;
         PRAGMA temp_store = MEMORY;
         PRAGMA cache_size = -4000;
         PRAGMA mmap_size = 0;",
    )?;
    Ok(ro)
}

impl Store {
    /// Opens or creates the local database, enforces WAL FULL + foreign keys,
    /// runs `quick_check(1)`, migrates additively to `SCHEMA_VERSION`, and reconciles
    /// staged/orphan media only after integrity and schema checks succeed.
    pub fn open(path: &Path) -> Result<Self, StorageError> {
        let mut conn = Connection::open(path)?;
        conn.busy_timeout(std::time::Duration::from_millis(BUSY_TIMEOUT_MS as u64))?;
        conn.execute_batch(
            "PRAGMA journal_mode = WAL;
             PRAGMA synchronous = FULL;
             PRAGMA secure_delete = ON;
             PRAGMA foreign_keys = ON;
             PRAGMA temp_store = MEMORY;
             PRAGMA cache_size = -2000;
             PRAGMA mmap_size = 0;
             PRAGMA wal_autocheckpoint = 1000;",
        )?;

        let journal_mode: String = conn.query_row("PRAGMA journal_mode", [], |r| r.get(0))?;
        if !journal_mode.eq_ignore_ascii_case("wal") {
            return Err(StorageError::InvariantViolation("journal_mode is not WAL"));
        }
        let synchronous: i64 = conn.query_row("PRAGMA synchronous", [], |r| r.get(0))?;
        if synchronous != 2 {
            return Err(StorageError::InvariantViolation("synchronous is not FULL"));
        }
        let foreign_keys: i64 = conn.query_row("PRAGMA foreign_keys", [], |r| r.get(0))?;
        if foreign_keys != 1 {
            return Err(StorageError::InvariantViolation("foreign_keys not enabled"));
        }
        let check: String = conn.query_row("PRAGMA quick_check(1)", [], |r| r.get(0))?;
        if !check.eq_ignore_ascii_case("ok") {
            return Err(StorageError::ConfirmedCorruption(check));
        }

        backup_before_v11_migration(&conn, path);
        migrate(&mut conn)?;
        // Additive column for Pin TTL (`Today` / `3 Days`); harmless if already present.
        let _ = conn.execute("ALTER TABLE clips ADD COLUMN pin_expires_ms INTEGER", []);
        let ws_now_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() as i64)
            .unwrap_or(0);
        crate::workspace_store::ensure_workspace_schema(&mut conn, ws_now_ms)?;
        let read_conn = open_read_only_connection(path)?;
        let data_dir = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        let cipher = LocalCipher::open_or_create(data_dir)
            .map_err(|_| StorageError::InvariantViolation("local cipher init failed"))?;
        let media_dir = data_dir.join("media");
        let _ = fs::create_dir_all(&media_dir);
        crate::crypto::harden_dir_current_user_only(&media_dir);
        let mut store = Self {
            conn,
            read_conn,
            db_path: path.to_path_buf(),
            media_dir,
            cipher,
        };
        let _ = store.reconcile_media(&HashSet::new())?;
        Ok(store)
    }

    pub(crate) fn conn_ref(&self) -> &Connection {
        &self.conn
    }

    pub(crate) fn conn_mut(&mut self) -> &mut Connection {
        &mut self.conn
    }

    pub(crate) fn tx_immediate(&mut self) -> Result<rusqlite::Transaction<'_>, rusqlite::Error> {
        self.conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
    }

    /// Reclaims SQLite page caches on both writer and read-only connections and updates stats.
    pub fn trim_memory(&self) {
        let _ = self.read_conn.execute_batch("PRAGMA shrink_memory;");
        let _ = self
            .conn
            .execute_batch("PRAGMA optimize; PRAGMA shrink_memory;");
    }

    /// Opens the database with `NEG-06`/`NEG-30` confirmed-corruption recovery:
    /// ONLY `StorageError::ConfirmedCorruption` triggers a non-destructive backup
    /// (`<db>.corrupt-<epoch_ms>.bak`) and fresh store creation.
    /// Transient lock/I/O/permission/disk-full and incompatible-schema errors are
    /// returned untouched without moving or overwriting the database.
    pub fn open_with_recovery(path: &Path) -> Result<(Self, Option<PathBuf>), StorageError> {
        match Self::open(path) {
            Ok(store) => Ok((store, None)),
            Err(StorageError::ConfirmedCorruption(_)) if path.exists() => {
                let ts = SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_millis();
                let base_name = path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("history.db");
                let backup_path = path.with_file_name(format!("{base_name}.corrupt-{ts}.bak"));
                std::fs::rename(path, &backup_path)?;
                // Move matching WAL/SHM sidecars so the fresh DB does not replay corrupted frames.
                for suffix in ["-wal", "-shm"] {
                    let sidecar = path.with_file_name(format!("{base_name}{suffix}"));
                    if sidecar.exists() {
                        let sidecar_bak =
                            path.with_file_name(format!("{base_name}.corrupt-{ts}.bak{suffix}"));
                        let _ = std::fs::rename(&sidecar, &sidecar_bak);
                    }
                }
                let fresh = Self::open(path)?;
                Ok((fresh, Some(backup_path)))
            }
            Err(err) => Err(err),
        }
    }

    /// Commits a capture or deduplicates against an existing verified bundle.
    pub fn capture(&mut self, input: CaptureInput<'_>) -> Result<CaptureOutcome, StorageError> {
        self.capture_with_html(input, None)
    }

    /// Commits a capture with optional companion `HTML Format` payload (`FR-07`, `FR-18`).
    pub fn capture_with_html(
        &mut self,
        input: CaptureInput<'_>,
        html_body: Option<&str>,
    ) -> Result<CaptureOutcome, StorageError> {
        let hash = canonical_bundle_hash(input.kind, input.complete, input.formats);
        let mut sorted_meta: Vec<(&str, i64)> = input
            .formats
            .iter()
            .map(|f| (f.tag, f.bytes.len() as i64))
            .collect();
        sorted_meta.sort_unstable_by(|a, b| a.0.cmp(b.0));

        let active_ws = self.get_active_workspace_id();
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let existing: Option<(i64, i64, i64, i64, i64)> = tx
            .query_row(
                "SELECT id, use_count, latest_ms, last_counted_ms, is_sensitive FROM clips WHERE content_hash = ?1 AND workspace_id = ?2",
                params![hash.as_slice(), active_ws],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
            )
            .optional()?;

        let outcome = if let Some((id, prev_count, prev_latest, prev_counted, prev_sensitive)) =
            existing
        {
            let mut stmt = tx.prepare(
                "SELECT format_tag, byte_len FROM clip_formats WHERE clip_id = ?1 ORDER BY format_tag ASC",
            )?;
            let stored_meta: Vec<(String, i64)> = stmt
                .query_map(params![id], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect::<Result<_, _>>()?;
            drop(stmt);

            let matches_bundle = stored_meta.len() == sorted_meta.len()
                && stored_meta
                    .iter()
                    .zip(sorted_meta.iter())
                    .all(|((t1, l1), (t2, l2))| t1 == t2 && l1 == l2);
            if !matches_bundle {
                return Err(StorageError::HashCollision);
            }

            // AC-02.3: compare against the last COUNTED use, not the previous uncounted occurrence.
            let should_count =
                input.captured_ms.saturating_sub(prev_counted) >= DEDUP_USE_WINDOW_MS;
            let next_count = if should_count {
                prev_count + 1
            } else {
                prev_count
            };
            let next_counted = if should_count {
                input.captured_ms
            } else {
                prev_counted
            };
            let next_latest = prev_latest.max(input.captured_ms);
            let next_sensitive = prev_sensitive != 0 || input.is_sensitive;
            if next_sensitive && prev_sensitive == 0 {
                // Remove old text from FTS when stricter sensitivity applies on dedup.
                let old_body: String = tx
                    .query_row(
                        "SELECT body FROM clip_bodies WHERE clip_id = ?1",
                        params![id],
                        |r| r.get(0),
                    )
                    .optional()?
                    .unwrap_or_default();
                if !old_body.is_empty() {
                    tx.execute(
                        "INSERT INTO clips_fts(clips_fts, rowid, body) VALUES('delete', ?1, ?2)",
                        params![id, old_body],
                    )?;
                }
            }
            tx.execute(
                "UPDATE clips SET use_count = ?1, latest_ms = ?2, last_counted_ms = ?3, is_sensitive = ?4,
                    semantic_hint = CASE WHEN ?4 != 0 THEN NULL ELSE semantic_hint END
                 WHERE id = ?5",
                params![next_count, next_latest, next_counted, i64::from(next_sensitive), id],
            )?;
            insert_and_prune_occurrence(&tx, id, input.source_app, input.captured_ms)?;
            CaptureOutcome {
                clip_id: ClipId(id as u64),
                deduplicated: true,
                use_count: next_count as u64,
            }
        } else {
            let preview = if input.is_sensitive {
                String::new()
            } else if input.kind == ClipKind::FileList {
                let paths: Vec<String> = input
                    .body
                    .lines()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToOwned::to_owned)
                    .collect();
                clipvaz_core::file_list::format_file_list_preview(&paths)
                    .chars()
                    .take(MAX_PREVIEW_CHARS)
                    .collect()
            } else if input.kind == ClipKind::Table {
                clipvaz_core::rich_table::detect_tsv_table(input.body)
                    .map(|t| clipvaz_core::rich_table::format_table_preview(&t))
                    .unwrap_or_else(|| input.body.chars().take(MAX_PREVIEW_CHARS).collect())
                    .chars()
                    .take(MAX_PREVIEW_CHARS)
                    .collect()
            } else {
                input.body.chars().take(MAX_PREVIEW_CHARS).collect()
            };
            let stored_html = match html_body {
                Some(h) if !h.is_empty() => Some(
                    self.cipher
                        .encrypt_text_b64(h)
                        .map_err(|_| StorageError::InvariantViolation("html encrypt failed"))?,
                ),
                _ => None,
            };
            let semantic_hint = clipvaz_core::type_registry::encode_semantic_hint(
                input.body,
                input.kind,
                input.is_sensitive,
            );
            tx.execute(
                "INSERT INTO clips(kind, content_hash, preview, pinned, use_count, latest_ms, last_counted_ms, created_ms, is_sensitive, workspace_id, is_global, semantic_hint)
                 VALUES(?1, ?2, ?3, 0, 1, ?4, ?4, ?4, ?5, ?6, 0, ?7)",
                params![
                    input.kind.as_str(),
                    hash.as_slice(),
                    preview,
                    input.captured_ms,
                    i64::from(input.is_sensitive),
                    active_ws,
                    semantic_hint,
                ],
            )?;
            let id = tx.last_insert_rowid();
            tx.execute(
                "INSERT INTO clip_bodies(clip_id, body, html_body) VALUES(?1, ?2, ?3)",
                params![id, input.body, stored_html],
            )?;
            for (tag, byte_len) in &sorted_meta {
                tx.execute(
                    "INSERT INTO clip_formats(clip_id, format_tag, byte_len) VALUES(?1, ?2, ?3)",
                    params![id, tag, byte_len],
                )?;
            }
            if !input.is_sensitive && !input.body.is_empty() {
                tx.execute(
                    "INSERT INTO clips_fts(rowid, body) VALUES(?1, ?2)",
                    params![id, input.body],
                )?;
            }
            insert_and_prune_occurrence(&tx, id, input.source_app, input.captured_ms)?;
            CaptureOutcome {
                clip_id: ClipId(id as u64),
                deduplicated: false,
                use_count: 1,
            }
        };

        tx.commit()?;
        Ok(outcome)
    }

    /// Reads the stored text body and sensitivity flag for a single clip ID.
    pub fn get_clip_body(&self, id: ClipId) -> Result<Option<(String, bool)>, StorageError> {
        let row: Option<(String, i64)> = self
            .read_conn
            .query_row(
                "SELECT cb.body, c.is_sensitive
                 FROM clips c
                 JOIN clip_bodies cb ON cb.clip_id = c.id
                 WHERE c.id = ?1",
                params![id.0 as i64],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        Ok(row.map(|(body, sens)| (body, sens != 0)))
    }

    /// Reads kind, body, and sensitivity flag for LAN QR Share (`US-07`).
    pub fn get_clip_kind_and_body(
        &self,
        id: ClipId,
    ) -> Result<Option<(ClipKind, String, bool)>, StorageError> {
        let row: Option<(String, String, i64)> = self
            .read_conn
            .query_row(
                "SELECT c.kind, cb.body, c.is_sensitive
                 FROM clips c
                 JOIN clip_bodies cb ON cb.clip_id = c.id
                 WHERE c.id = ?1",
                params![id.0 as i64],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?;
        Ok(row.map(|(k, body, sens)| {
            (
                ClipKind::parse(&k).unwrap_or(ClipKind::Text),
                body,
                sens != 0,
            )
        }))
    }

    /// Sets an optional searchable user note/alias on a non-sensitive clip (CopyQ/Ditto pattern).
    /// Does not modify the underlying clip body that gets pasted.
    pub fn set_clip_note(
        &mut self,
        id: ClipId,
        raw_note: &str,
    ) -> Result<Option<String>, StorageError> {
        let clean: String = raw_note
            .trim()
            .chars()
            .filter(|&c| !c.is_control())
            .take(160)
            .collect();
        let sens: Option<i64> = self
            .conn
            .query_row(
                "SELECT is_sensitive FROM clips WHERE id = ?1",
                params![id.0 as i64],
                |r| r.get(0),
            )
            .optional()?;
        match sens {
            None => return Ok(None),
            Some(v) if v != 0 => {
                return Err(StorageError::InvariantViolation(
                    "cannot attach note to sensitive clip",
                ));
            }
            Some(_) => {}
        }
        self.conn.execute(
            "UPDATE clips SET note = ?1 WHERE id = ?2",
            params![clean, id.0 as i64],
        )?;
        Ok(Some(clean))
    }

    /// Reads the stored user note/alias for a clip ID.
    pub fn get_clip_note(&self, id: ClipId) -> Result<Option<String>, StorageError> {
        self.conn
            .query_row(
                "SELECT note FROM clips WHERE id = ?1 AND is_sensitive = 0",
                params![id.0 as i64],
                |r| r.get(0),
            )
            .optional()
            .map_err(StorageError::from)
    }

    /// Updates optional app-scoped executable basenames for a template (Espanso pattern).
    pub fn set_template_target_apps(
        &mut self,
        template_id: u64,
        raw_apps: &[String],
    ) -> Result<Option<Vec<String>>, StorageError> {
        let norm = clipvaz_core::template::normalize_target_apps(raw_apps);
        let serialized = norm.join("\n");
        let changed = self.conn.execute(
            "UPDATE templates SET target_apps = ?1 WHERE id = ?2",
            params![serialized, template_id as i64],
        )?;
        if changed == 0 {
            return Ok(None);
        }
        Ok(Some(norm))
    }

    /// Reads app-scoped executable basenames for a template.
    pub fn get_template_target_apps(
        &self,
        template_id: u64,
    ) -> Result<Option<Vec<String>>, StorageError> {
        let raw: Option<String> = self
            .conn
            .query_row(
                "SELECT target_apps FROM templates WHERE id = ?1",
                params![template_id as i64],
                |r| r.get(0),
            )
            .optional()?;
        Ok(raw.map(|s| {
            let parts: Vec<String> = s.lines().map(str::to_owned).collect();
            clipvaz_core::template::normalize_target_apps(&parts)
        }))
    }

    /// Commits a validated `CF_DIB` image clip with staged content-addressed media blob (`P3-04`).
    #[cfg(test)]
    pub fn commit_image_clip(
        &mut self,
        dib_bytes: &[u8],
        preview: &str,
        source_app: Option<&str>,
        captured_ms: i64,
        is_sensitive: bool,
    ) -> Result<CaptureOutcome, StorageError> {
        self.commit_image_clip_with_extras(ImageCommitInput {
            primary_bytes: dib_bytes,
            mime: "image/x-dib",
            format_tag: "CF_DIB",
            png_companion: None,
            preview,
            source_app,
            captured_ms,
            is_sensitive,
        })
    }

    /// Commits a validated `CF_DIB` or standalone `PNG` image clip with optional companion `PNG` alpha bytes.
    pub fn commit_image_clip_with_extras(
        &mut self,
        input: ImageCommitInput<'_>,
    ) -> Result<CaptureOutcome, StorageError> {
        let hash =
            self.stage_and_commit_media(input.primary_bytes, input.mime, input.captured_ms)?;
        let formats = [FormatPart {
            tag: input.format_tag,
            bytes: input.primary_bytes,
        }];
        let outcome = self.capture(CaptureInput {
            kind: ClipKind::Image,
            complete: true,
            body: input.preview,
            formats: &formats,
            source_app: input.source_app,
            captured_ms: input.captured_ms,
            is_sensitive: input.is_sensitive,
        })?;
        self.attach_media(outcome.clip_id, &hash)?;
        if let Some(png) = input.png_companion {
            self.attach_format_blob(outcome.clip_id, "PNG", png)?;
        }
        let _ = self.prune_for_retention(input.captured_ms);
        Ok(outcome)
    }

    /// Stores a bounded companion format payload (`Rich Text Format`, `image/svg+xml`, `PNG`) encrypted with AES-256-GCM.
    pub fn attach_format_blob(
        &mut self,
        clip_id: ClipId,
        format_tag: &str,
        payload: &[u8],
    ) -> Result<(), StorageError> {
        if payload.is_empty() || payload.len() > MAX_MEDIA_BLOB_BYTES {
            return Err(StorageError::InvariantViolation(
                "format blob size out of bounds",
            ));
        }
        let encrypted = self
            .cipher
            .encrypt_bytes(payload)
            .map_err(|_| StorageError::InvariantViolation("format blob encrypt failed"))?;
        self.conn.execute(
            "INSERT OR REPLACE INTO clip_format_blobs(clip_id, format_tag, payload)
             VALUES(?1, ?2, ?3)",
            params![clip_id.0 as i64, format_tag, encrypted],
        )?;
        Ok(())
    }

    /// Reads and decrypts all stored companion format blobs for `clip_id` (backward-compatible with legacy plaintext).
    pub fn get_format_blobs(
        &self,
        clip_id: ClipId,
    ) -> Result<Vec<(String, Vec<u8>)>, StorageError> {
        let mut stmt = self.conn.prepare(
            "SELECT format_tag, payload FROM clip_format_blobs WHERE clip_id = ?1 ORDER BY format_tag ASC",
        )?;
        let raw_rows: Vec<(String, Vec<u8>)> = stmt
            .query_map(params![clip_id.0 as i64], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<Result<Vec<_>, _>>()?;
        let mut out = Vec::with_capacity(raw_rows.len());
        for (tag, raw) in raw_rows {
            let plain = self
                .cipher
                .decrypt_bytes_or_legacy(&raw)
                .map_err(|_| StorageError::InvariantViolation("format blob decrypt failed"))?;
            out.push((tag, plain));
        }
        Ok(out)
    }

    /// Reads and decrypts the stored companion `HTML Format` payload and sensitivity flag for a clip ID.
    pub fn get_clip_html(
        &self,
        id: ClipId,
    ) -> Result<Option<(Option<String>, bool)>, StorageError> {
        let row: Option<(Option<String>, i64)> = self
            .read_conn
            .query_row(
                "SELECT cb.html_body, c.is_sensitive
                 FROM clips c
                 JOIN clip_bodies cb ON cb.clip_id = c.id
                 WHERE c.id = ?1",
                params![id.0 as i64],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        match row {
            None => Ok(None),
            Some((None, sens)) => Ok(Some((None, sens != 0))),
            Some((Some(raw), sens)) => {
                let plain = self
                    .cipher
                    .decrypt_text_or_legacy(&raw)
                    .map_err(|_| StorageError::InvariantViolation("html decrypt failed"))?;
                Ok(Some((Some(plain), sens != 0)))
            }
        }
    }

    /// Reads either text, rich-text HTML, file list, or raw image blob bytes for a clip ID.
    pub fn get_clip_payload(&self, id: ClipId) -> Result<Option<ClipPayload>, StorageError> {
        let row: Option<(String, String, Option<String>, i64)> = self
            .read_conn
            .query_row(
                "SELECT c.kind, cb.body, cb.html_body, c.is_sensitive
                 FROM clips c
                 JOIN clip_bodies cb ON cb.clip_id = c.id
                 WHERE c.id = ?1",
                params![id.0 as i64],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .optional()?;
        let Some((kind_raw, body, html_body, sens)) = row else {
            return Ok(None);
        };
        let is_sensitive = sens != 0;
        if ClipKind::parse(&kind_raw) == Some(ClipKind::Image) {
            let media_row: Option<(String, String)> = self
                .conn
                .query_row(
                    "SELECT m.rel_path, m.mime
                     FROM clip_media cm
                     JOIN media_blobs m ON m.hash = cm.media_hash
                     WHERE cm.clip_id = ?1
                     LIMIT 1",
                    params![id.0 as i64],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?;
            let Some((rel, mime)) = media_row else {
                return Ok(None);
            };
            let full_path = self.media_dir.join(rel);
            let raw_disk = fs::read(full_path)?;
            let bytes = self
                .cipher
                .decrypt_bytes_or_legacy(&raw_disk)
                .map_err(|_| StorageError::InvariantViolation("media blob decrypt failed"))?;
            if bytes.len() > MAX_MEDIA_BLOB_BYTES {
                return Err(StorageError::InvariantViolation(
                    "stored media blob exceeds limit",
                ));
            }
            let png_companion = self
                .get_format_blobs(id)?
                .into_iter()
                .find(|(tag, _)| tag == "PNG")
                .map(|(_, data)| data);
            return Ok(Some(ClipPayload::Image {
                bytes,
                mime,
                png_companion,
                is_sensitive,
            }));
        }
        if ClipKind::parse(&kind_raw) == Some(ClipKind::FileList) {
            let paths: Vec<String> = body
                .lines()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned)
                .collect();
            return Ok(Some(ClipPayload::FileList {
                paths,
                is_sensitive,
            }));
        }
        let extra = self.get_format_blobs(id)?;
        let rtf = extra
            .iter()
            .find(|(tag, _)| tag == "Rich Text Format")
            .map(|(_, data)| data.clone());
        let svg = extra
            .iter()
            .find(|(tag, _)| tag == "image/svg+xml")
            .map(|(_, data)| data.clone());
        let html = match html_body.filter(|h| !h.is_empty()) {
            Some(raw) => Some(
                self.cipher
                    .decrypt_text_or_legacy(&raw)
                    .map_err(|_| StorageError::InvariantViolation("html decrypt failed"))?,
            ),
            None => None,
        };
        if html.is_some() || rtf.is_some() || svg.is_some() {
            return Ok(Some(ClipPayload::RichText {
                text: body,
                html,
                rtf,
                svg,
                is_sensitive,
            }));
        }
        Ok(Some(ClipPayload::Text { body, is_sensitive }))
    }

    /// Updates pin state without ever recreating a missing clip ID.
    pub fn set_pinned(&mut self, id: ClipId, pinned: bool) -> Result<bool, StorageError> {
        self.set_pinned_with_ttl(id, pinned, None)
    }

    /// Updates pin state with optional expiration timestamp (`None` = Permanent).
    pub fn set_pinned_with_ttl(
        &mut self,
        id: ClipId,
        pinned: bool,
        expires_ms: Option<i64>,
    ) -> Result<bool, StorageError> {
        let exp = if pinned { expires_ms } else { None };
        let changed = self.conn.execute(
            "UPDATE clips SET pinned = ?1, pin_expires_ms = ?2 WHERE id = ?3",
            params![i64::from(pinned), exp, id.0 as i64],
        )?;
        Ok(changed > 0)
    }

    /// Unpins any clips whose Pin TTL (`pin_expires_ms`) has passed without deleting the clip.
    pub fn expire_due_pins(&mut self, now_ms: i64) -> Result<usize, StorageError> {
        let changed = self.conn.execute(
            "UPDATE clips SET pinned = 0, pin_expires_ms = NULL
             WHERE pinned = 1 AND pin_expires_ms IS NOT NULL AND pin_expires_ms <= ?1",
            params![now_ms],
        )?;
        Ok(changed)
    }

    /// Updates a text clip's body, preview, and FTS5 index atomically (`P2-04` inline edit).
    pub fn update_clip_body(&mut self, id: ClipId, new_body: &str) -> Result<bool, StorageError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let existing: Option<(String, i64, String)> = tx
            .query_row(
                "SELECT cb.body, c.is_sensitive, c.kind
                 FROM clips c
                 JOIN clip_bodies cb ON cb.clip_id = c.id
                 WHERE c.id = ?1",
                params![id.0 as i64],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?;
        let Some((old_body, is_sensitive, kind_raw)) = existing else {
            return Ok(false);
        };
        if is_sensitive == 0 && !old_body.is_empty() {
            tx.execute(
                "INSERT INTO clips_fts(clips_fts, rowid, body) VALUES('delete', ?1, ?2)",
                params![id.0 as i64, old_body],
            )?;
        }
        let new_preview: String = if is_sensitive != 0 {
            String::new()
        } else {
            new_body.chars().take(MAX_PREVIEW_CHARS).collect()
        };
        let clip_kind = ClipKind::parse(&kind_raw).unwrap_or(ClipKind::Text);
        let new_hint = clipvaz_core::type_registry::encode_semantic_hint(
            new_body,
            clip_kind,
            is_sensitive != 0,
        );
        tx.execute(
            "UPDATE clips SET preview = ?1, semantic_hint = ?2 WHERE id = ?3",
            params![new_preview, new_hint, id.0 as i64],
        )?;
        tx.execute(
            "UPDATE clip_bodies SET body = ?1 WHERE clip_id = ?2",
            params![new_body, id.0 as i64],
        )?;
        if is_sensitive == 0 && !new_body.is_empty() {
            tx.execute(
                "INSERT INTO clips_fts(rowid, body) VALUES(?1, ?2)",
                params![id.0 as i64, new_body],
            )?;
        }
        tx.commit()?;
        Ok(true)
    }

    /// Indexes extracted OCR text into `clip_bodies.body` + `clips_fts` for an existing,
    /// non-sensitive `image` clip (`AC-16.2`) while keeping `clips.preview` intact.
    /// Returns `Ok(false)` if the clip was deleted during OCR (`NEG-37`), is sensitive (`NEG-08`),
    /// or is not an image clip — never resurrects deleted rows or leaks secrets into FTS5.
    pub fn index_clip_ocr_text(
        &mut self,
        id: ClipId,
        ocr_text: &str,
    ) -> Result<bool, StorageError> {
        const MAX_OCR_INDEX_BYTES: usize = 64 * 1024;
        let trimmed = ocr_text.trim();
        if trimmed.is_empty() {
            return Ok(false);
        }
        let bounded = if trimmed.len() <= MAX_OCR_INDEX_BYTES {
            trimmed
        } else {
            let mut end = MAX_OCR_INDEX_BYTES;
            while end > 0 && !trimmed.is_char_boundary(end) {
                end -= 1;
            }
            &trimmed[..end]
        };
        if bounded.is_empty() {
            return Ok(false);
        }
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let existing: Option<(String, String, i64)> = tx
            .query_row(
                "SELECT c.kind, cb.body, c.is_sensitive
                 FROM clips c
                 JOIN clip_bodies cb ON cb.clip_id = c.id
                 WHERE c.id = ?1",
                params![id.0 as i64],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?;
        let Some((kind_raw, old_body, is_sensitive)) = existing else {
            return Ok(false);
        };
        if ClipKind::parse(&kind_raw) != Some(ClipKind::Image) || is_sensitive != 0 {
            return Ok(false);
        }
        if old_body == bounded {
            return Ok(false);
        }
        if !old_body.is_empty() {
            tx.execute(
                "INSERT INTO clips_fts(clips_fts, rowid, body) VALUES('delete', ?1, ?2)",
                params![id.0 as i64, old_body],
            )?;
        }
        tx.execute(
            "UPDATE clip_bodies SET body = ?1 WHERE clip_id = ?2",
            params![bounded, id.0 as i64],
        )?;
        tx.execute(
            "INSERT INTO clips_fts(rowid, body) VALUES(?1, ?2)",
            params![id.0 as i64, bounded],
        )?;
        tx.commit()?;
        Ok(true)
    }

    /// Deletes one clip and removes its FTS entry, formats, occurrences, and orphaned media atomically.
    pub fn delete_clip(&mut self, id: ClipId) -> Result<bool, StorageError> {
        let Some(kind_raw) = self.delete_clip_no_reconcile(id)? else {
            return Ok(false);
        };
        if kind_raw == "image" {
            let _ = self.reconcile_media(&HashSet::new());
        }
        Ok(true)
    }

    pub(crate) fn delete_clip_in_tx(
        tx: &rusqlite::Transaction<'_>,
        id: ClipId,
    ) -> Result<Option<String>, StorageError> {
        let existing: Option<(String, String, i64)> = tx
            .query_row(
                "SELECT c.kind, cb.body, c.is_sensitive
                 FROM clips c
                 JOIN clip_bodies cb ON cb.clip_id = c.id
                 WHERE c.id = ?1",
                params![id.0 as i64],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?;
        let Some((kind_raw, body, is_sensitive)) = existing else {
            return Ok(None);
        };
        if is_sensitive == 0 && !body.is_empty() {
            tx.execute(
                "INSERT INTO clips_fts(clips_fts, rowid, body) VALUES('delete', ?1, ?2)",
                params![id.0 as i64, body],
            )?;
        }
        tx.execute("DELETE FROM clips WHERE id = ?1", params![id.0 as i64])?;
        Ok(Some(kind_raw))
    }

    pub(crate) fn delete_clip_no_reconcile(
        &mut self,
        id: ClipId,
    ) -> Result<Option<String>, StorageError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let out = Self::delete_clip_in_tx(&tx, id)?;
        tx.commit()?;
        Ok(out)
    }

    /// Searches clips using FTS5 trigram for >=3 chars and literal `instr()` fallback for 1–2 chars.
    /// App and time filters always match the same occurrence row.
    /// Preserves strict chronological ordering (`latest_ms DESC, id DESC`); pinned clips live in
    /// the dedicated `Pinned` tab (`pinned_only: true`) or `@pin` search without distorting History.
    pub fn search(&self, query: &SearchQuery<'_>) -> Result<Vec<ClipSummary>, StorageError> {
        let active_ws = self.get_active_workspace_id();
        let pres = self.get_presentation_state();
        let (sql, values) = build_search_sql(query, &active_ws, pres);
        let mut stmt = self.read_conn.prepare(&sql)?;
        let mut rows = stmt
            .query_map(rusqlite::params_from_iter(values), map_clip_summary_row)?
            .collect::<Result<Vec<_>, _>>()?;

        let trimmed = query.text.trim();
        if !trimmed.is_empty() {
            let limit = query.limit.clamp(1, 200) as usize;
            let mut fuzzy_scorer = clipvaz_core::fuzzy_search::FuzzyScorer::new();
            let uses_modifiers = clipvaz_core::fuzzy_search::has_nucleo_modifiers(trimmed);
            if uses_modifiers {
                // Modifier queries (`^prefix`, `suffix$`, `'exact`, `!exclude`) bypass FTS5 literal hits
                // and evaluate against the bounded recent candidate pool using nucleo-matcher.
                rows.clear();
            }
            // Bounded fuzzy typo-tolerant / modifier fallback when FTS5 trigram returns few hits.
            if (trimmed.chars().count() >= 3 && rows.len() < 5) || uses_modifiers {
                let fallback_query = SearchQuery {
                    text: "",
                    pinned_only: query.pinned_only,
                    source_app: query.source_app,
                    since_ms: query.since_ms,
                    limit: 300,
                };
                let (fb_sql, fb_vals) = build_search_sql(&fallback_query, &active_ws, pres);
                if let Ok(mut fb_stmt) = self.read_conn.prepare(&fb_sql)
                    && let Ok(fb_iter) =
                        fb_stmt.query_map(rusqlite::params_from_iter(fb_vals), map_clip_summary_row)
                {
                    let mut seen: HashSet<u64> = rows.iter().map(|r| r.id.0).collect();
                    for cand in fb_iter.flatten() {
                        if cand.is_sensitive || seen.contains(&cand.id.0) {
                            continue;
                        }
                        let mode = if cand.kind == ClipKind::FileList {
                            clipvaz_core::fuzzy_search::MatchMode::Path
                        } else {
                            clipvaz_core::fuzzy_search::MatchMode::Text
                        };
                        // Only rescue non-exact fuzzy/Unicode/typo hits (< 1000) for plain queries;
                        // exact >=3-char substrings are owned by FTS5 so corrupted FTS indexes are
                        // never masked. Modifier queries accept all valid nucleo matches.
                        if fuzzy_scorer
                            .score_with_mode(trimmed, &cand.preview, mode)
                            .is_some_and(|s| uses_modifiers || s < 1000)
                        {
                            seen.insert(cand.id.0);
                            rows.push(cand);
                        }
                    }
                }
            }

            // Also include non-sensitive clips whose user-attached `note` OR `source_title` matches the query.
            if !uses_modifiers {
                let (ctx_sql, mut ctx_vals) =
                    crate::workspace_store::sql_clip_context_predicate("c", &active_ws, pres, 2);
                ctx_vals.insert(0, trimmed.to_owned().into());
                let note_sql = format!(
                    "SELECT {CLIP_SUMMARY_SELECT_COLS}
                     FROM clips c
                     WHERE c.is_sensitive = 0
                       AND {ctx_sql}
                       AND (
                           (c.note != '' AND instr(lower(c.note), lower(?1)) > 0)
                           OR EXISTS (
                               SELECT 1 FROM clip_occurrences ot
                               WHERE ot.clip_id = c.id
                                 AND ot.source_title IS NOT NULL
                                 AND instr(lower(ot.source_title), lower(?1)) > 0
                           )
                       )
                     ORDER BY c.latest_ms DESC, c.id DESC
                     LIMIT 50"
                );
                if let Ok(mut note_stmt) = self.read_conn.prepare(&note_sql)
                    && let Ok(note_iter) = note_stmt
                        .query_map(rusqlite::params_from_iter(ctx_vals), map_clip_summary_row)
                {
                    let mut seen: HashSet<u64> = rows.iter().map(|r| r.id.0).collect();
                    for cand in note_iter.flatten() {
                        if seen.insert(cand.id.0) {
                            rows.push(cand);
                        }
                    }
                }
            }

            // Precompute scores once with the reusable `nucleo-matcher` scratch buffer,
            // boosting clips matched by user-attached `note` (alias) or `source_title`.
            let q_lower = trimmed.to_ascii_lowercase();
            let mut scored: Vec<(u32, ClipSummary)> = rows
                .into_iter()
                .map(|row| {
                    let mode = if row.kind == ClipKind::FileList {
                        clipvaz_core::fuzzy_search::MatchMode::Path
                    } else {
                        clipvaz_core::fuzzy_search::MatchMode::Text
                    };
                    let mut s = fuzzy_scorer
                        .score_with_mode(trimmed, &row.preview, mode)
                        .unwrap_or(0);
                    if let Some(ref note) = row.note {
                        let n_low = note.to_ascii_lowercase();
                        if n_low == q_lower || n_low.starts_with(&q_lower) {
                            s = s.saturating_add(2_000);
                        } else if n_low.contains(&q_lower) {
                            s = s.saturating_add(1_200);
                        }
                    }
                    if let Some(ref title) = row.source_title
                        && title.to_ascii_lowercase().contains(&q_lower)
                    {
                        s = s.saturating_add(200);
                    }
                    (s, row)
                })
                .collect();
            scored.sort_by(|(sa, a), (sb, b)| {
                sb.cmp(sa)
                    .then_with(|| b.latest_ms.cmp(&a.latest_ms))
                    .then_with(|| b.id.0.cmp(&a.id.0))
            });
            scored.truncate(limit);
            rows = scored.into_iter().map(|(_, row)| row).collect();
        }

        Ok(rows)
    }

    /// Returns `EXPLAIN QUERY PLAN` detail lines for the exact SQL generated by `search`.
    #[cfg(test)]
    pub fn explain_search_plan(
        &self,
        query: &SearchQuery<'_>,
    ) -> Result<Vec<String>, StorageError> {
        let active_ws = self.get_active_workspace_id();
        let pres = self.get_presentation_state();
        let (sql, values) = build_search_sql(query, &active_ws, pres);
        let explain_sql = format!("EXPLAIN QUERY PLAN {sql}");
        let mut stmt = self.conn.prepare(&explain_sql)?;
        let details = stmt
            .query_map(rusqlite::params_from_iter(values), |r| {
                r.get::<_, String>(3)
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(details)
    }

    /// Runs a non-blocking passive WAL checkpoint (`plan.md §5`).
    pub fn checkpoint_passive(&self) -> Result<CheckpointStats, StorageError> {
        let (busy, log_pages, checkpointed_pages) =
            self.conn
                .query_row("PRAGMA wal_checkpoint(PASSIVE)", [], |r| {
                    Ok((r.get(0)?, r.get(1)?, r.get(2)?))
                })?;
        Ok(CheckpointStats {
            busy,
            log_pages,
            checkpointed_pages,
        })
    }

    /// Stages media bytes to disk, fsyncs, verifies length/hash, renames into content-addressed
    /// storage, and commits metadata (`NEG-14`). Partial `.part` files are removed on any failure.
    pub fn stage_and_commit_media(
        &mut self,
        bytes: &[u8],
        mime: &str,
        now_ms: i64,
    ) -> Result<[u8; 32], StorageError> {
        if bytes.is_empty() || bytes.len() > MAX_MEDIA_BLOB_BYTES {
            return Err(StorageError::InvariantViolation(
                "media blob size out of bounds",
            ));
        }
        let staging_dir = self.media_dir.join("staging");
        fs::create_dir_all(&staging_dir)?;

        let seq = STAGE_SEQ.fetch_add(1, Ordering::Relaxed);
        let part_path = staging_dir.join(format!("{}-{seq}.part", std::process::id()));
        let encrypted = self
            .cipher
            .encrypt_bytes(bytes)
            .map_err(|_| StorageError::InvariantViolation("media blob encrypt failed"))?;
        let hash_val = *blake3::hash(bytes).as_bytes();
        let write_result = (|| -> Result<[u8; 32], StorageError> {
            let mut file = fs::File::create(&part_path)?;
            file.write_all(&encrypted)?;
            file.sync_all()?;
            let written = file.metadata()?.len();
            if written != encrypted.len() as u64 {
                return Err(StorageError::InvariantViolation(
                    "staged byte count mismatch",
                ));
            }
            Ok(hash_val)
        })();
        let hash = match write_result {
            Ok(h) => h,
            Err(err) => {
                let _ = fs::remove_file(&part_path);
                return Err(err);
            }
        };

        let hex = encode_hex(&hash);
        let bucket_dir = self.media_dir.join(&hex[..2]);
        fs::create_dir_all(&bucket_dir)?;
        let rel_path = format!("{}/{hex}.blob", &hex[..2]);
        let final_path = self.media_dir.join(&rel_path);
        if final_path.exists() {
            let _ = fs::remove_file(&part_path);
        } else if let Err(err) = fs::rename(&part_path, &final_path) {
            let _ = fs::remove_file(&part_path);
            return Err(err.into());
        }

        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute(
            "INSERT OR IGNORE INTO media_blobs(hash, rel_path, byte_len, mime, created_ms)
             VALUES(?1, ?2, ?3, ?4, ?5)",
            params![hash.as_slice(), rel_path, bytes.len() as i64, mime, now_ms],
        )?;
        tx.commit()?;
        Ok(hash)
    }

    /// Associates a committed media blob with a clip row.
    pub fn attach_media(&mut self, clip_id: ClipId, hash: &[u8; 32]) -> Result<(), StorageError> {
        self.conn.execute(
            "INSERT OR IGNORE INTO clip_media(clip_id, media_hash) VALUES(?1, ?2)",
            params![clip_id.0 as i64, hash.as_slice()],
        )?;
        Ok(())
    }

    /// Returns persisted capture opt-in preference (defaults to `false`).
    pub fn get_capture_enabled(&self) -> Result<bool, StorageError> {
        let val: Option<String> = self
            .conn
            .query_row(
                "SELECT value FROM app_state WHERE key = 'capture_enabled'",
                [],
                |r| r.get(0),
            )
            .optional()?;
        Ok(val.as_deref() == Some("1"))
    }

    /// Persists capture opt-in preference across daemon restarts (`P1-10`).
    pub fn set_capture_enabled(&mut self, enabled: bool) -> Result<(), StorageError> {
        self.conn.execute(
            "INSERT INTO app_state(key, value) VALUES('capture_enabled', ?1)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![if enabled { "1" } else { "0" }],
        )?;
        Ok(())
    }

    /// Reads persisted user-configured excluded app basenames (`P4-06`).
    pub fn get_custom_blacklist(&self) -> Result<Vec<String>, StorageError> {
        let val: Option<String> = self
            .conn
            .query_row(
                "SELECT value FROM app_state WHERE key = 'custom_blacklist'",
                [],
                |r| r.get(0),
            )
            .optional()?;
        let mut apps: Vec<String> = val
            .unwrap_or_default()
            .lines()
            .filter_map(crate::capture_policy::normalize_app_exe)
            .collect();
        apps.sort();
        apps.dedup();
        Ok(apps)
    }

    /// Adds or removes a normalized app basename from the persisted custom blacklist (`P4-06`).
    pub fn set_app_blacklisted(
        &mut self,
        app_exe: &str,
        blacklisted: bool,
    ) -> Result<Vec<String>, StorageError> {
        let Some(norm) = crate::capture_policy::normalize_app_exe(app_exe) else {
            return Err(StorageError::InvariantViolation("invalid app exe name"));
        };
        let mut apps = self.get_custom_blacklist()?;
        if blacklisted {
            if !apps.contains(&norm) {
                if apps.len() >= crate::capture_policy::MAX_CUSTOM_BLACKLIST_APPS {
                    return Err(StorageError::InvariantViolation("blacklist limit reached"));
                }
                apps.push(norm);
                apps.sort();
            }
        } else {
            apps.retain(|a| a != &norm);
        }
        let serialized = apps.join("\n");
        self.conn.execute(
            "INSERT INTO app_state(key, value) VALUES('custom_blacklist', ?1)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![serialized],
        )?;
        Ok(apps)
    }

    /// Reads persisted user-configured content ignore patterns (Maccy-inspired).
    pub fn get_ignore_patterns(&self) -> Result<Vec<String>, StorageError> {
        let val: Option<String> = self
            .conn
            .query_row(
                "SELECT value FROM app_state WHERE key = 'ignore_patterns'",
                [],
                |r| r.get(0),
            )
            .optional()?;
        let mut patterns: Vec<String> = val
            .unwrap_or_default()
            .lines()
            .filter_map(crate::capture_policy::normalize_ignore_pattern)
            .collect();
        patterns.sort();
        patterns.dedup();
        Ok(patterns)
    }

    /// Adds or removes a normalized content ignore pattern in `app_state`.
    pub fn set_ignore_pattern(
        &mut self,
        pattern: &str,
        enabled: bool,
    ) -> Result<Vec<String>, StorageError> {
        let Some(norm) = crate::capture_policy::normalize_ignore_pattern(pattern) else {
            return Err(StorageError::InvariantViolation("invalid ignore pattern"));
        };
        let mut patterns = self.get_ignore_patterns()?;
        if enabled {
            if !patterns.contains(&norm) {
                if patterns.len() >= crate::capture_policy::MAX_IGNORE_PATTERNS {
                    return Err(StorageError::InvariantViolation(
                        "ignore pattern limit reached",
                    ));
                }
                patterns.push(norm);
                patterns.sort();
            }
        } else {
            patterns.retain(|p| p != &norm);
        }
        let serialized = patterns.join("\n");
        self.conn.execute(
            "INSERT INTO app_state(key, value) VALUES('ignore_patterns', ?1)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![serialized],
        )?;
        Ok(patterns)
    }

    /// Reads persisted custom ignored clipboard format names.
    pub fn get_custom_ignored_formats(&self) -> Result<Vec<String>, StorageError> {
        let val: Option<String> = self
            .conn
            .query_row(
                "SELECT value FROM app_state WHERE key = 'ignored_formats'",
                [],
                |r| r.get(0),
            )
            .optional()?;
        let mut formats: Vec<String> = val
            .unwrap_or_default()
            .lines()
            .filter_map(crate::capture_policy::normalize_ignored_format)
            .collect();
        formats.sort();
        formats.dedup();
        Ok(formats)
    }

    /// Adds or removes a normalized custom ignored clipboard format name in `app_state`.
    pub fn set_ignored_format(
        &mut self,
        format_name: &str,
        enabled: bool,
    ) -> Result<Vec<String>, StorageError> {
        let Some(norm) = crate::capture_policy::normalize_ignored_format(format_name) else {
            return Err(StorageError::InvariantViolation("invalid ignored format"));
        };
        let mut formats = self.get_custom_ignored_formats()?;
        if enabled {
            if !formats.contains(&norm) {
                if formats.len() >= crate::capture_policy::MAX_IGNORED_FORMATS {
                    return Err(StorageError::InvariantViolation(
                        "ignored format limit reached",
                    ));
                }
                formats.push(norm);
                formats.sort();
            }
        } else {
            formats.retain(|f| f != &norm);
        }
        let serialized = formats.join("\n");
        self.conn.execute(
            "INSERT INTO app_state(key, value) VALUES('ignored_formats', ?1)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![serialized],
        )?;
        Ok(formats)
    }

    /// Attaches a validated browser `SourceURL:` reference to the latest occurrence of `clip_id` (`P2-08`).
    pub fn set_latest_occurrence_source_ref(
        &mut self,
        clip_id: ClipId,
        source_ref: &str,
    ) -> Result<(), StorageError> {
        let Some(clean) = clipvaz_core::rich_table::validate_safe_source_ref(source_ref) else {
            return Ok(());
        };
        self.conn.execute(
            "UPDATE clip_occurrences
             SET source_ref = ?1
             WHERE id = (
                 SELECT id FROM clip_occurrences
                 WHERE clip_id = ?2
                 ORDER BY captured_ms DESC, id DESC
                 LIMIT 1
             )",
            params![clean, clip_id.0 as i64],
        )?;
        Ok(())
    }

    /// Stores a sanitized source window title on the most recent occurrence of `clip_id`.
    pub fn set_latest_occurrence_source_title(
        &mut self,
        clip_id: ClipId,
        source_title: &str,
    ) -> Result<(), StorageError> {
        let clean: String = source_title
            .chars()
            .filter(|&c| !c.is_control())
            .take(80)
            .collect();
        let clean = clean.trim();
        if clean.is_empty() {
            return Ok(());
        }
        self.conn.execute(
            "UPDATE clip_occurrences
             SET source_title = ?1
             WHERE id = (
                 SELECT id FROM clip_occurrences
                 WHERE clip_id = ?2
                 ORDER BY captured_ms DESC, id DESC
                 LIMIT 1
             )",
            params![clean, clip_id.0 as i64],
        )?;
        Ok(())
    }

    /// Reads whether capturing sanitized source window titles is enabled (default `true`).
    pub fn get_capture_source_title_enabled(&self) -> Result<bool, StorageError> {
        let val: Option<String> = self
            .conn
            .query_row(
                "SELECT value FROM app_state WHERE key = 'capture_source_title'",
                [],
                |r| r.get(0),
            )
            .optional()?;
        Ok(!matches!(val.as_deref(), Some("0") | Some("false")))
    }

    /// Persists whether capturing sanitized source window titles is enabled.
    pub fn set_capture_source_title_enabled(&mut self, enabled: bool) -> Result<(), StorageError> {
        let v = if enabled { "1" } else { "0" };
        self.conn.execute(
            "INSERT INTO app_state(key, value) VALUES('capture_source_title', ?1)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![v],
        )?;
        Ok(())
    }

    /// Returns true once the one-time system tray intro notification has been shown.
    pub fn get_tray_intro_shown(&self) -> Result<bool, StorageError> {
        let val: Option<String> = self
            .conn
            .query_row(
                "SELECT value FROM app_state WHERE key = 'tray_intro_shown'",
                [],
                |r| r.get(0),
            )
            .optional()?;
        Ok(val.as_deref() == Some("1"))
    }

    /// Persists that the one-time system tray intro notification has been shown.
    pub fn set_tray_intro_shown(&mut self) -> Result<(), StorageError> {
        self.conn.execute(
            "INSERT INTO app_state(key, value) VALUES('tray_intro_shown', '1')
             ON CONFLICT(key) DO UPDATE SET value = '1'",
            [],
        )?;
        Ok(())
    }

    /// Returns true once the one-time autostart default-on initialization has run.
    pub fn get_autostart_initialized(&self) -> Result<bool, StorageError> {
        let val: Option<String> = self
            .conn
            .query_row(
                "SELECT value FROM app_state WHERE key = 'autostart_initialized'",
                [],
                |r| r.get(0),
            )
            .optional()?;
        Ok(val.as_deref() == Some("1"))
    }

    /// Marks one-time autostart initialization complete so user opt-outs persist forever.
    pub fn set_autostart_initialized(&mut self) -> Result<(), StorageError> {
        self.conn.execute(
            "INSERT INTO app_state(key, value) VALUES('autostart_initialized', '1')
             ON CONFLICT(key) DO UPDATE SET value = '1'",
            [],
        )?;
        Ok(())
    }

    /// Reads persisted global hotkey preset (`FR-08`, defaults to `HotkeyPreset::WinV`).
    pub fn get_hotkey_preset(&self) -> Result<String, StorageError> {
        let val: Option<String> = self
            .conn
            .query_row(
                "SELECT value FROM app_state WHERE key = 'hotkey_preset'",
                [],
                |r| r.get(0),
            )
            .optional()?;
        Ok(val
            .as_deref()
            .map(clipvaz_protocol::HotkeyPreset::from_slug_or_default)
            .unwrap_or_default()
            .as_slug()
            .to_owned())
    }

    /// Persists a validated global hotkey preset (`P2-01`).
    pub fn set_hotkey_preset(&mut self, preset: &str) -> Result<String, StorageError> {
        let norm = clipvaz_protocol::HotkeyPreset::from_slug(preset)
            .ok_or(StorageError::InvariantViolation(
                "unsupported hotkey preset",
            ))?
            .as_slug();
        self.conn.execute(
            "INSERT INTO app_state(key, value) VALUES('hotkey_preset', ?1)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![norm],
        )?;
        Ok(norm.to_owned())
    }

    /// Reads persisted per-app `Shift+Insert` paste-key rules (`AC-25.2`).
    pub fn get_shift_insert_apps(&self) -> Result<Vec<String>, StorageError> {
        let val: Option<String> = self
            .conn
            .query_row(
                "SELECT value FROM app_state WHERE key = 'shift_insert_apps'",
                [],
                |r| r.get(0),
            )
            .optional()?;
        let mut apps: Vec<String> = val
            .unwrap_or_default()
            .lines()
            .filter_map(crate::capture_policy::normalize_app_exe)
            .collect();
        apps.sort();
        apps.dedup();
        Ok(apps)
    }

    /// Adds or removes an application executable from the `Shift+Insert` paste-key list (`AC-25.2`).
    pub fn set_app_shift_insert(
        &mut self,
        app_exe: &str,
        enabled: bool,
    ) -> Result<Vec<String>, StorageError> {
        let Some(norm) = crate::capture_policy::normalize_app_exe(app_exe) else {
            return Err(StorageError::InvariantViolation("invalid app exe name"));
        };
        let mut apps = self.get_shift_insert_apps()?;
        if enabled {
            if !apps.contains(&norm) {
                if apps.len() >= crate::capture_policy::MAX_CUSTOM_BLACKLIST_APPS {
                    return Err(StorageError::InvariantViolation(
                        "shift-insert limit reached",
                    ));
                }
                apps.push(norm);
                apps.sort();
            }
        } else {
            apps.retain(|a| a != &norm);
        }
        self.conn.execute(
            "INSERT INTO app_state(key, value) VALUES('shift_insert_apps', ?1)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![apps.join("\n")],
        )?;
        Ok(apps)
    }

    /// Reads persisted UI locale (`"en"` default per `AC-25.3`, or `"id"`).
    pub fn get_locale(&self) -> Result<String, StorageError> {
        let val: Option<String> = self
            .conn
            .query_row(
                "SELECT value FROM app_state WHERE key = 'locale'",
                [],
                |r| r.get(0),
            )
            .optional()?;
        match val.as_deref() {
            Some("id") => Ok("id".to_owned()),
            _ => Ok("en".to_owned()),
        }
    }

    /// Persists explicit UI locale (`"en"` or `"id"`).
    pub fn set_locale(&mut self, locale: &str) -> Result<String, StorageError> {
        let norm = match locale.trim() {
            "en" => "en",
            "id" => "id",
            _ => return Err(StorageError::InvariantViolation("unsupported locale")),
        };
        self.conn.execute(
            "INSERT INTO app_state(key, value) VALUES('locale', ?1)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![norm],
        )?;
        Ok(norm.to_owned())
    }

    /// Reads persisted offline translation preset (`"fast"` default per `FR-34` / `AC-34.2`).
    pub fn get_translation_preset(
        &self,
    ) -> Result<clipvaz_core::translation::TranslationPreset, StorageError> {
        let val: Option<String> = self
            .conn
            .query_row(
                "SELECT value FROM app_state WHERE key = 'translate_preset'",
                [],
                |r| r.get(0),
            )
            .optional()?;
        Ok(val
            .as_deref()
            .and_then(clipvaz_core::translation::TranslationPreset::parse)
            .unwrap_or_default())
    }

    /// Reads persisted default translation target language (`"id"` default per `AC-34.3`).
    pub fn get_translation_target_lang(&self) -> Result<String, StorageError> {
        let val: Option<String> = self
            .conn
            .query_row(
                "SELECT value FROM app_state WHERE key = 'translate_target_lang'",
                [],
                |r| r.get(0),
            )
            .optional()?;
        let code = val
            .as_deref()
            .and_then(clipvaz_core::translation::normalize_language_code)
            .unwrap_or(clipvaz_core::translation::DEFAULT_TARGET_LANG);
        Ok(code.to_owned())
    }

    /// Returns `true` if the user has explicitly saved a default translation target language.
    pub fn is_translation_target_configured(&self) -> Result<bool, StorageError> {
        let val: Option<String> = self
            .conn
            .query_row(
                "SELECT value FROM app_state WHERE key = 'translate_target_lang'",
                [],
                |r| r.get(0),
            )
            .optional()?;
        Ok(val
            .as_deref()
            .and_then(clipvaz_core::translation::normalize_language_code)
            .is_some())
    }

    /// Persists validated offline translation preset and default target language (`AC-34.2`, `AC-34.3`).
    pub fn set_translation_settings(
        &mut self,
        preset: &str,
        target_lang: &str,
    ) -> Result<(clipvaz_core::translation::TranslationPreset, String), StorageError> {
        let parsed_preset = clipvaz_core::translation::TranslationPreset::parse(preset).ok_or(
            StorageError::InvariantViolation("unsupported translation preset"),
        )?;
        let norm_lang = clipvaz_core::translation::normalize_language_code(target_lang).ok_or(
            StorageError::InvariantViolation("unsupported translation target language"),
        )?;
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute(
            "INSERT INTO app_state(key, value) VALUES('translate_preset', ?1)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![parsed_preset.as_str()],
        )?;
        tx.execute(
            "INSERT INTO app_state(key, value) VALUES('translate_target_lang', ?1)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![norm_lang],
        )?;
        tx.commit()?;
        Ok((parsed_preset, norm_lang.to_owned()))
    }

    /// Exports settings, app blacklist, and local templates as a validated JSON Config Pack (`AC-25.1`).
    /// Strictly excludes clipboard history, pinned clips, sessions, media, and sensitive items.
    pub fn export_config_pack_json(&self) -> Result<String, StorageError> {
        let locale = self.get_locale()?;
        let media_quota_mb = self.get_media_quota_mb()?;
        let custom_blacklist = self.get_custom_blacklist()?;
        let shift_insert_apps = self.get_shift_insert_apps()?;
        let translate_preset = Some(self.get_translation_preset()?.as_str().to_owned());
        let translate_target_lang = Some(self.get_translation_target_lang()?);
        let templates: Vec<ConfigPackTemplate> = self
            .list_templates(None, 200)?
            .into_iter()
            .map(|t| ConfigPackTemplate {
                title: t.title,
                shortcut: t.shortcut,
                category: t.category,
                tags: t.tags,
                body: t.body,
            })
            .collect();
        let pack = ConfigPackV1 {
            schema_version: CONFIG_PACK_SCHEMA_VERSION,
            scope_note: "Clipvaz Config Pack: settings, app rules, and local templates only. Excludes clipboard history, pinned clips, sessions, and media.".to_owned(),
            locale,
            media_quota_mb,
            custom_blacklist,
            shift_insert_apps,
            translate_preset,
            translate_target_lang,
            templates,
        };
        serde_json::to_string_pretty(&pack)
            .map_err(|_| StorageError::InvariantViolation("failed to serialize config pack"))
    }

    /// Validates an entire Config Pack JSON payload BEFORE mutating anything, then applies
    /// settings, blacklist, and templates atomically in one transaction (`NEG-19`, `AC-25.1`).
    pub fn import_config_pack_json(
        &mut self,
        json: &str,
        now_ms: i64,
    ) -> Result<ConfigImportReport, TemplateStoreError> {
        if json.is_empty() || json.len() > MAX_CONFIG_PACK_BYTES {
            return Err(TemplateStoreError::InvalidInput);
        }
        let pack: ConfigPackV1 =
            serde_json::from_str(json).map_err(|_| TemplateStoreError::InvalidInput)?;
        if pack.schema_version != CONFIG_PACK_SCHEMA_VERSION {
            return Err(TemplateStoreError::InvalidInput);
        }
        let locale = match pack.locale.trim() {
            "en" => "en",
            "id" => "id",
            _ => return Err(TemplateStoreError::InvalidInput),
        };
        let translate_preset = match pack.translate_preset.as_deref() {
            Some(raw) => Some(
                clipvaz_core::translation::TranslationPreset::parse(raw)
                    .ok_or(TemplateStoreError::InvalidInput)?,
            ),
            None => None,
        };
        let translate_target_lang = match pack.translate_target_lang.as_deref() {
            Some(raw) => Some(
                clipvaz_core::translation::normalize_language_code(raw)
                    .ok_or(TemplateStoreError::InvalidInput)?,
            ),
            None => None,
        };
        if !(MIN_MEDIA_QUOTA_MB..=MAX_MEDIA_QUOTA_MB).contains(&pack.media_quota_mb) {
            return Err(TemplateStoreError::InvalidInput);
        }
        if pack.custom_blacklist.len() > crate::capture_policy::MAX_CUSTOM_BLACKLIST_APPS
            || pack.shift_insert_apps.len() > crate::capture_policy::MAX_CUSTOM_BLACKLIST_APPS
            || pack.templates.len() > 200
        {
            return Err(TemplateStoreError::InvalidInput);
        }

        // Validate every app rule and every template BEFORE opening write transaction.
        let mut clean_blacklist = Vec::with_capacity(pack.custom_blacklist.len());
        for raw_app in &pack.custom_blacklist {
            let norm = crate::capture_policy::normalize_app_exe(raw_app)
                .ok_or(TemplateStoreError::InvalidInput)?;
            if !clean_blacklist.contains(&norm) {
                clean_blacklist.push(norm);
            }
        }
        clean_blacklist.sort();

        let mut clean_shift_insert = Vec::with_capacity(pack.shift_insert_apps.len());
        for raw_app in &pack.shift_insert_apps {
            let norm = crate::capture_policy::normalize_app_exe(raw_app)
                .ok_or(TemplateStoreError::InvalidInput)?;
            if !clean_shift_insert.contains(&norm) {
                clean_shift_insert.push(norm);
            }
        }
        clean_shift_insert.sort();

        let mut clean_templates: Vec<(String, String, String, String, String)> =
            Vec::with_capacity(pack.templates.len());
        let mut seen_titles = HashSet::new();
        for tpl in &pack.templates {
            let (t, sc, cat, tg) = Self::validate_template_fields(TemplateInput {
                title: &tpl.title,
                shortcut: &tpl.shortcut,
                category: &tpl.category,
                tags: &tpl.tags,
                body: &tpl.body,
                now_ms,
            })?;
            if !seen_titles.insert(t.to_ascii_lowercase()) {
                return Err(TemplateStoreError::InvalidInput);
            }
            clean_templates.push((t, sc, cat, tg, tpl.body.clone()));
        }

        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute(
            "INSERT INTO app_state(key, value) VALUES('locale', ?1)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![locale],
        )?;
        tx.execute(
            "INSERT INTO app_state(key, value) VALUES('media_quota_mb', ?1)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![pack.media_quota_mb.to_string()],
        )?;
        tx.execute(
            "INSERT INTO app_state(key, value) VALUES('custom_blacklist', ?1)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![clean_blacklist.join("\n")],
        )?;
        if let Some(preset) = translate_preset {
            tx.execute(
                "INSERT INTO app_state(key, value) VALUES('translate_preset', ?1)
                 ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                params![preset.as_str()],
            )?;
        }
        if let Some(lang) = translate_target_lang {
            tx.execute(
                "INSERT INTO app_state(key, value) VALUES('translate_target_lang', ?1)
                 ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                params![lang],
            )?;
        }
        tx.execute(
            "INSERT INTO app_state(key, value) VALUES('shift_insert_apps', ?1)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![clean_shift_insert.join("\n")],
        )?;

        let mut templates_imported = 0u32;
        for (t, sc, cat, tg, body) in &clean_templates {
            let existing: Option<(i64, i64)> = tx
                .query_row(
                    "SELECT id, version FROM templates WHERE lower(title) = lower(?1) LIMIT 1",
                    params![t],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?;
            if let Some((id, ver)) = existing {
                tx.execute(
                    "UPDATE templates
                     SET title = ?1, shortcut = ?2, version = ?3, category = ?4, tags = ?5, body = ?6, updated_ms = ?7
                     WHERE id = ?8",
                    params![t, sc, ver + 1, cat, tg, body, now_ms, id],
                )?;
            } else {
                tx.execute(
                    "INSERT INTO templates(title, shortcut, version, category, tags, body, updated_ms)
                     VALUES(?1, ?2, 1, ?3, ?4, ?5, ?6)",
                    params![t, sc, cat, tg, body, now_ms],
                )?;
            }
            templates_imported += 1;
        }
        tx.commit()?;

        Ok(ConfigImportReport {
            templates_imported,
            blacklist_imported: clean_blacklist.len() as u32,
            custom_blacklist: clean_blacklist,
            shift_insert_apps: clean_shift_insert,
        })
    }

    /// Persists Image/PDF tools presets in `app_state`.
    pub fn get_media_tools_settings(&self) -> Result<(u32, String, String), StorageError> {
        let read_key = |k: &str| -> Result<Option<String>, StorageError> {
            self.conn
                .query_row(
                    "SELECT value FROM app_state WHERE key = ?1",
                    params![k],
                    |r| r.get(0),
                )
                .optional()
                .map_err(StorageError::from)
        };
        let dim = read_key("image_resize_max_dim")?
            .and_then(|s| s.parse::<u32>().ok())
            .filter(|&d| clipvaz_core::image_dib::is_valid_resize_preset(d))
            .unwrap_or(clipvaz_core::image_dib::DEFAULT_IMAGE_RESIZE_MAX_DIM);
        let fmt = read_key("image_output_format")?
            .map(|s| clipvaz_core::image_dib::normalize_image_format(&s).to_owned())
            .unwrap_or_else(|| "webp".to_owned());
        let pdf = read_key("pdf_compress_mode")?
            .map(|s| clipvaz_core::image_dib::normalize_pdf_mode(&s).to_owned())
            .unwrap_or_else(|| "safe".to_owned());
        Ok((dim, fmt, pdf))
    }

    /// Reads persisted OCR engine preference (`auto` | `fast` | `accurate`) & `auto_fallback`.
    pub fn get_ocr_settings(&self) -> Result<(String, bool), StorageError> {
        let read_key = |k: &str| -> Result<Option<String>, StorageError> {
            self.conn
                .query_row(
                    "SELECT value FROM app_state WHERE key = ?1",
                    params![k],
                    |r| r.get(0),
                )
                .optional()
                .map_err(StorageError::from)
        };
        let engine = read_key("ocr_default_engine")?
            .map(|s| {
                clipvaz_core::ocr_layout::OcrEngineMode::from_str_lossy(&s)
                    .as_str()
                    .to_owned()
            })
            .unwrap_or_else(|| "auto".to_owned());
        let auto_fallback = read_key("ocr_auto_fallback")?
            .map(|s| s != "0" && !s.eq_ignore_ascii_case("false"))
            .unwrap_or(true);
        Ok((engine, auto_fallback))
    }

    pub fn set_ocr_settings(
        &mut self,
        default_engine: &str,
        auto_fallback: bool,
    ) -> Result<(String, bool), StorageError> {
        let eng = clipvaz_core::ocr_layout::OcrEngineMode::from_str_lossy(default_engine)
            .as_str()
            .to_owned();
        let fb = if auto_fallback { "1" } else { "0" };
        let tx = self.conn.transaction()?;
        for (k, v) in [
            ("ocr_default_engine", eng.as_str()),
            ("ocr_auto_fallback", fb),
        ] {
            tx.execute(
                "INSERT INTO app_state(key, value) VALUES(?1, ?2)
                 ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                params![k, v],
            )?;
        }
        tx.commit()?;
        Ok((eng, auto_fallback))
    }

    /// Reads persisted software-update preferences (`auto_update_enabled`, `last_update_check_ms`).
    /// Defaults to opt-in (`false`, `0`) to match Clipvaz's local-first privacy policy.
    pub fn get_update_settings(&self) -> Result<(bool, i64), StorageError> {
        let read_key = |k: &str| -> Result<Option<String>, StorageError> {
            self.conn
                .query_row(
                    "SELECT value FROM app_state WHERE key = ?1",
                    params![k],
                    |r| r.get(0),
                )
                .optional()
                .map_err(StorageError::from)
        };
        let enabled = read_key("auto_update_enabled")?
            .map(|s| s == "1" || s.eq_ignore_ascii_case("true"))
            .unwrap_or(false);
        let last_ms = read_key("last_update_check_ms")?
            .and_then(|s| s.parse::<i64>().ok())
            .unwrap_or(0)
            .max(0);
        Ok((enabled, last_ms))
    }

    pub fn set_auto_update_enabled(&mut self, enabled: bool) -> Result<bool, StorageError> {
        let val = if enabled { "1" } else { "0" };
        self.conn.execute(
            "INSERT INTO app_state(key, value) VALUES('auto_update_enabled', ?1)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![val],
        )?;
        Ok(enabled)
    }

    pub fn set_last_update_check_ms(&mut self, now_ms: i64) -> Result<(), StorageError> {
        let val = now_ms.max(0).to_string();
        self.conn.execute(
            "INSERT INTO app_state(key, value) VALUES('last_update_check_ms', ?1)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![val],
        )?;
        Ok(())
    }

    pub fn set_media_tools_settings(
        &mut self,
        max_dim: u32,
        image_format: &str,
        pdf_mode: &str,
    ) -> Result<(u32, String, String), StorageError> {
        let dim = if clipvaz_core::image_dib::is_valid_resize_preset(max_dim) {
            max_dim
        } else {
            clipvaz_core::image_dib::DEFAULT_IMAGE_RESIZE_MAX_DIM
        };
        let fmt = clipvaz_core::image_dib::normalize_image_format(image_format);
        let pdf = clipvaz_core::image_dib::normalize_pdf_mode(pdf_mode);
        let tx = self.conn.transaction()?;
        for (k, v) in [
            ("image_resize_max_dim", dim.to_string()),
            ("image_output_format", fmt.to_owned()),
            ("pdf_compress_mode", pdf.to_owned()),
        ] {
            tx.execute(
                "INSERT INTO app_state(key, value) VALUES(?1, ?2)
                 ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                params![k, v],
            )?;
        }
        tx.commit()?;
        Ok((dim, fmt.to_owned(), pdf.to_owned()))
    }

    /// Reads the configured media quota in MiB (`AC-01.9`, defaults to 256 MiB).
    pub fn get_media_quota_mb(&self) -> Result<u32, StorageError> {
        let val: Option<String> = self
            .conn
            .query_row(
                "SELECT value FROM app_state WHERE key = 'media_quota_mb'",
                [],
                |r| r.get(0),
            )
            .optional()?;
        let parsed = val
            .as_deref()
            .and_then(|s| s.parse::<u32>().ok())
            .unwrap_or(DEFAULT_MEDIA_QUOTA_MB);
        Ok(parsed.clamp(MIN_MEDIA_QUOTA_MB, MAX_MEDIA_QUOTA_MB))
    }

    /// Updates the configured media quota in MiB (`32..=4096`) and persists it in `app_state`.
    pub fn set_media_quota_mb(&mut self, quota_mb: u32) -> Result<u32, StorageError> {
        let clamped = quota_mb.clamp(MIN_MEDIA_QUOTA_MB, MAX_MEDIA_QUOTA_MB);
        self.conn.execute(
            "INSERT INTO app_state(key, value) VALUES('media_quota_mb', ?1)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![clamped.to_string()],
        )?;
        Ok(clamped)
    }

    /// Reads configured retention limits `(max_items, retention_days)` from `app_state`.
    /// `0` means unlimited / forever.
    pub fn get_retention_limits(&self) -> Result<(u32, u32), StorageError> {
        let read_u32 = |k: &str, default: u32| -> Result<u32, StorageError> {
            let v: Option<String> = self
                .conn
                .query_row(
                    "SELECT value FROM app_state WHERE key = ?1",
                    params![k],
                    |r| r.get(0),
                )
                .optional()?;
            Ok(v.and_then(|s| s.parse::<u32>().ok()).unwrap_or(default))
        };
        let default_days = (CLIP_RETENTION_MS / 86_400_000) as u32;
        let max_items = read_u32("max_history_items", MAX_UNPROTECTED_CLIPS as u32)?;
        let days = read_u32("retention_days", default_days)?;
        Ok((max_items, days))
    }

    /// Persists `(max_items, retention_days)` in `app_state` (`0` = unlimited/forever).
    #[cfg(test)]
    pub fn set_retention_limits(
        &mut self,
        max_items: u32,
        days: u32,
    ) -> Result<(u32, u32), StorageError> {
        let clamped_items = if max_items == 0 {
            0
        } else {
            max_items.clamp(100, 100_000)
        };
        let clamped_days = if days == 0 { 0 } else { days.clamp(1, 3650) };
        let tx = self.conn.transaction()?;
        for (k, v) in [
            ("max_history_items", clamped_items.to_string()),
            ("retention_days", clamped_days.to_string()),
        ] {
            tx.execute(
                "INSERT INTO app_state(key, value) VALUES(?1, ?2)
                 ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                params![k, v],
            )?;
        }
        tx.commit()?;
        Ok((clamped_items, clamped_days))
    }

    /// Lists selectable paste formats available for a non-sensitive clip (`#3` Multi-Format Paste).
    pub fn list_available_clip_formats(&self, id: ClipId) -> Result<Vec<String>, StorageError> {
        let row: Option<(String, Option<String>, i64)> = self
            .read_conn
            .query_row(
                "SELECT c.kind, cb.html_body, c.is_sensitive
                 FROM clips c
                 JOIN clip_bodies cb ON cb.clip_id = c.id
                 WHERE c.id = ?1",
                params![id.0 as i64],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?;
        let Some((kind_raw, html_body, is_sens)) = row else {
            return Ok(Vec::new());
        };
        if is_sens != 0 {
            return Ok(Vec::new());
        }
        let mut out = Vec::new();
        if !matches!(kind_raw.as_str(), "image" | "file_list") {
            out.push("text/plain".to_owned());
        }
        if html_body.as_deref().is_some_and(|h| !h.is_empty()) {
            out.push("HTML Format".to_owned());
        }
        let mut stmt = self.conn.prepare(
            "SELECT format_tag FROM clip_format_blobs WHERE clip_id = ?1 ORDER BY format_tag ASC",
        )?;
        let tags = stmt
            .query_map(params![id.0 as i64], |r| r.get::<_, String>(0))?
            .collect::<Result<Vec<_>, _>>()?;
        for tag in tags {
            if !out
                .iter()
                .any(|existing| existing.eq_ignore_ascii_case(&tag))
            {
                out.push(tag);
            }
        }
        Ok(out)
    }

    /// Returns the live SQLite database path.
    pub fn db_path(&self) -> &Path {
        &self.db_path
    }

    /// Returns the combined on-disk size of `clipvaz.db` + `-wal` + `-shm`.
    pub fn db_file_bytes(&self) -> u64 {
        let base = self.db_path.as_os_str().to_string_lossy();
        let candidates = [
            self.db_path.clone(),
            PathBuf::from(format!("{base}-wal")),
            PathBuf::from(format!("{base}-shm")),
        ];
        candidates
            .iter()
            .filter_map(|p| fs::metadata(p).ok().map(|m| m.len()))
            .sum()
    }

    /// Runs `PRAGMA wal_checkpoint(TRUNCATE);` so all committed pages live inside the `.db` file.
    pub fn checkpoint_truncate(&self) -> Result<(), StorageError> {
        self.conn
            .execute_batch("PRAGMA wal_checkpoint(TRUNCATE);")?;
        Ok(())
    }

    /// Returns the media directory path holding content-addressed image blobs.
    pub fn media_dir(&self) -> &Path {
        &self.media_dir
    }

    /// Runs `PRAGMA wal_checkpoint(TRUNCATE); VACUUM;` and returns bytes reclaimed (`#8`).
    pub fn vacuum_and_checkpoint(&self) -> Result<u64, StorageError> {
        let before = self.db_file_bytes();
        self.conn
            .execute_batch("PRAGMA wal_checkpoint(TRUNCATE); VACUUM;")?;
        let after = self.db_file_bytes();
        Ok(before.saturating_sub(after))
    }

    /// Reads configured per-type retention policy `(text_days, media_days, max_items)` (`#6`).
    /// Falls back cleanly to legacy `retention_days` when new keys are absent.
    pub fn get_retention_policy(&self) -> Result<(u32, u32, u32), StorageError> {
        let read_u32 = |k: &str, default: u32| -> Result<u32, StorageError> {
            let v: Option<String> = self
                .conn
                .query_row(
                    "SELECT value FROM app_state WHERE key = ?1",
                    params![k],
                    |r| r.get(0),
                )
                .optional()?;
            Ok(v.and_then(|s| s.parse::<u32>().ok()).unwrap_or(default))
        };
        let (max_items, legacy_days) = self.get_retention_limits()?;
        let default_text = if legacy_days == 30 { 180 } else { legacy_days };
        let text_days = read_u32("retention_text_days", default_text)?;
        let media_days = read_u32("retention_media_days", 30)?;
        Ok((text_days, media_days, max_items))
    }

    /// Persists per-type retention policy `(text_days, media_days, max_items)` (`0` = forever).
    pub fn set_retention_policy(
        &mut self,
        text_days: u32,
        media_days: u32,
        max_items: u32,
    ) -> Result<(u32, u32, u32), StorageError> {
        let c_text = if text_days == 0 {
            0
        } else {
            text_days.clamp(1, 3650)
        };
        let c_media = if media_days == 0 {
            0
        } else {
            media_days.clamp(1, 3650)
        };
        let c_items = if max_items == 0 {
            0
        } else {
            max_items.clamp(100, 100_000)
        };
        let tx = self.conn.transaction()?;
        for (k, v) in [
            ("retention_text_days", c_text.to_string()),
            ("retention_media_days", c_media.to_string()),
            ("max_history_items", c_items.to_string()),
        ] {
            tx.execute(
                "INSERT INTO app_state(key, value) VALUES(?1, ?2)
                 ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                params![k, v],
            )?;
        }
        tx.commit()?;
        Ok((c_text, c_media, c_items))
    }

    /// Enforces configured age, count, media quota, and Pin TTL expiry (`AC-01.9`, `AC-28.3`, `#6`).
    /// Never removes clips that are `pinned = 1` or referenced in saved `session_clips`.
    pub fn prune_for_retention(&mut self, now_ms: i64) -> Result<PruneReport, StorageError> {
        let _ = self.expire_due_pins(now_ms);
        let quota_bytes = u64::from(self.get_media_quota_mb()?) * 1_048_576;
        let (text_days, media_days, max_items) = self.get_retention_policy()?;
        let text_retention_ms = if text_days == 0 {
            i64::MAX / 2
        } else {
            i64::from(text_days) * 86_400_000
        };
        let media_retention_ms = if media_days == 0 {
            i64::MAX / 2
        } else {
            i64::from(media_days) * 86_400_000
        };
        let max_unprotected = if max_items == 0 {
            i64::MAX
        } else {
            i64::from(max_items)
        };
        self.prune_with_per_type_limits(
            now_ms,
            quota_bytes,
            text_retention_ms,
            media_retention_ms,
            max_unprotected,
        )
    }

    #[cfg(test)]
    pub fn prune_with_limits(
        &mut self,
        now_ms: i64,
        quota_bytes: u64,
        retention_ms: i64,
        max_unprotected: i64,
    ) -> Result<PruneReport, StorageError> {
        self.prune_with_per_type_limits(
            now_ms,
            quota_bytes,
            retention_ms,
            retention_ms,
            max_unprotected,
        )
    }

    /// Reads total and pinned clip counts for the active workspace from one snapshot (`FR-32`).
    pub fn get_clear_impact(&self) -> Result<(u64, u64), StorageError> {
        let active_ws = self.get_active_workspace_id();
        let (total, pinned): (i64, i64) = self.conn.query_row(
            "SELECT COUNT(*), COALESCE(SUM(pinned), 0) FROM clips WHERE workspace_id = ?1",
            params![active_ws],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        Ok((total.max(0) as u64, pinned.max(0) as u64))
    }

    /// Clears all clips, formats, occurrences, and FTS entries atomically while
    /// preserving `app_state` settings and advancing `history_generation` (`FR-32`).
    /// Performs logical deletion only; makes no physical SSD/WAL erasure claim.
    pub fn clear_history(&mut self) -> Result<u64, StorageError> {
        let active_ws = self.get_active_workspace_id();
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let cleared = tx.execute(
            "DELETE FROM clips WHERE workspace_id = ?1 AND pinned = 0",
            params![active_ws],
        )? as u64;
        tx.execute(
            "DELETE FROM session_clips WHERE clip_id NOT IN (SELECT id FROM clips)",
            [],
        )?;
        tx.execute(
            "UPDATE sessions SET last_viewed_clip_id = NULL WHERE last_viewed_clip_id NOT IN (SELECT id FROM clips)",
            [],
        )?;
        crate::workspace_store::rebuild_fts_non_sensitive(&tx)?;
        tx.execute(
            "INSERT INTO app_state(key, value) VALUES('history_generation', '1')
             ON CONFLICT(key) DO UPDATE SET value = CAST(CAST(value AS INTEGER) + 1 AS TEXT)",
            [],
        )?;
        tx.commit()?;
        let _ = self.reconcile_media(&HashSet::new());
        let _ = self.checkpoint_passive();
        Ok(cleared)
    }

    /// Bounded old-history reclassification (`AC-23.9` / `P4-01`).
    /// Scans up to `batch_limit` non-sensitive text/rich/table clips, marks newly detected secrets
    /// `is_sensitive = 1`, masks `preview`, removes them from `session_clips`, and purges `clips_fts`.
    pub fn reclassify_sensitive_history(
        &mut self,
        batch_limit: usize,
    ) -> Result<usize, StorageError> {
        let limit = batch_limit.clamp(1, 1000) as i64;
        let candidates: Vec<(i64, String)> = {
            let mut stmt = self.conn.prepare(
                "SELECT c.id, cb.body
                 FROM clips c
                 JOIN clip_bodies cb ON cb.clip_id = c.id
                 WHERE c.is_sensitive = 0
                   AND c.kind IN ('text', 'rich_text', 'table')
                 ORDER BY c.id DESC
                 LIMIT ?1",
            )?;
            let rows = stmt.query_map(params![limit], |r| Ok((r.get(0)?, r.get(1)?)))?;
            let mut out = Vec::new();
            for row in rows {
                out.push(row?);
            }
            out
        };
        let mut reclassified: Vec<(i64, String, String)> = Vec::new();
        for (id, body) in candidates {
            if let Some(kind) = clipvaz_core::sensitive::detect_sensitive(&body) {
                let masked = clipvaz_core::sensitive::mask_sensitive_preview(&body, kind);
                reclassified.push((id, body, masked));
            }
        }
        if reclassified.is_empty() {
            return Ok(0);
        }
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        for (id, old_body, masked_preview) in &reclassified {
            if !old_body.is_empty() {
                tx.execute(
                    "INSERT INTO clips_fts(clips_fts, rowid, body) VALUES('delete', ?1, ?2)",
                    params![*id, old_body],
                )?;
            }
            tx.execute(
                "UPDATE clips SET is_sensitive = 1, preview = ?1, semantic_hint = NULL WHERE id = ?2",
                params![masked_preview, *id],
            )?;
            tx.execute("DELETE FROM session_clips WHERE clip_id = ?1", params![*id])?;
        }
        tx.commit()?;
        Ok(reclassified.len())
    }

    /// Rebuilds the external-content FTS5 index from eligible non-sensitive rows only.
    /// Runs bounded sensitive reclassification first (`AC-23.9` / `NEG-46`).
    pub fn rebuild_fts(&mut self) -> Result<(), StorageError> {
        let _ = self.reclassify_sensitive_history(1000)?;
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute("INSERT INTO clips_fts(clips_fts) VALUES('delete-all')", [])?;
        tx.execute(
            "INSERT INTO clips_fts(rowid, body)
             SELECT cb.clip_id, cb.body
             FROM clip_bodies cb
             JOIN clips c ON c.id = cb.clip_id
             WHERE c.is_sensitive = 0 AND cb.body != ''",
            [],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Saves a bounded Clipboard Session (`P2-07`, `FR-28`) atomically, keeping only
    /// existing non-sensitive clips and enforcing `MAX_SESSIONS_STORED` / `MAX_CLIPS_PER_SESSION`.
    pub fn save_session(
        &mut self,
        name: &str,
        clip_ids: &[u64],
        now_ms: i64,
    ) -> Result<SessionSummary, StorageError> {
        let clean = name.trim();
        if clean.is_empty() || clean.chars().count() > MAX_SESSION_NAME_LEN {
            return Err(StorageError::InvariantViolation("invalid session name"));
        }
        if clip_ids.is_empty() || clip_ids.len() > MAX_CLIPS_PER_SESSION {
            return Err(StorageError::InvariantViolation(
                "invalid session clip count",
            ));
        }
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let existing_id: Option<i64> = tx
            .query_row(
                "SELECT id FROM sessions WHERE name = ?1",
                params![clean],
                |r| r.get(0),
            )
            .optional()?;
        if existing_id.is_none() {
            let total: i64 = tx.query_row("SELECT COUNT(*) FROM sessions", [], |r| r.get(0))?;
            if total >= MAX_SESSIONS_STORED {
                return Err(StorageError::InvariantViolation("session limit reached"));
            }
        }
        let session_id = if let Some(id) = existing_id {
            tx.execute(
                "UPDATE sessions SET updated_ms = ?1 WHERE id = ?2",
                params![now_ms, id],
            )?;
            tx.execute(
                "DELETE FROM session_clips WHERE session_id = ?1",
                params![id],
            )?;
            id
        } else {
            tx.execute(
                "INSERT INTO sessions(name, created_ms, updated_ms, last_viewed_clip_id)
                 VALUES(?1, ?2, ?2, NULL)",
                params![clean, now_ms],
            )?;
            tx.last_insert_rowid()
        };

        let mut inserted: u32 = 0;
        let mut seen = HashSet::new();
        for &cid in clip_ids {
            if !seen.insert(cid) {
                continue;
            }
            let eligible: Option<i64> = tx
                .query_row(
                    "SELECT id FROM clips WHERE id = ?1 AND is_sensitive = 0",
                    params![cid as i64],
                    |r| r.get(0),
                )
                .optional()?;
            if eligible.is_some() {
                tx.execute(
                    "INSERT INTO session_clips(session_id, clip_id, ordinal)
                     VALUES(?1, ?2, ?3)",
                    params![session_id, cid as i64, inserted as i64],
                )?;
                inserted += 1;
            }
        }
        if inserted == 0 {
            return Err(StorageError::InvariantViolation(
                "session has no eligible clips",
            ));
        }
        let last_viewed: Option<i64> = tx
            .query_row(
                "SELECT last_viewed_clip_id FROM sessions WHERE id = ?1",
                params![session_id],
                |r| r.get(0),
            )
            .optional()?
            .flatten();
        tx.commit()?;
        let sample_previews = self.load_session_sample_previews(session_id)?;
        Ok(SessionSummary {
            id: session_id as u64,
            name: clean.to_owned(),
            clip_count: inserted,
            updated_ms: now_ms,
            last_viewed_clip_id: last_viewed.map(|v| v as u64),
            sample_previews,
        })
    }

    fn load_session_sample_previews(&self, session_id: i64) -> Result<Vec<String>, StorageError> {
        let mut stmt = self.conn.prepare(
            "SELECT c.preview
             FROM session_clips sc
             JOIN clips c ON c.id = sc.clip_id
             WHERE sc.session_id = ?1
             ORDER BY sc.ordinal ASC
             LIMIT 3",
        )?;
        let rows = stmt
            .query_map(params![session_id], |r| r.get::<_, String>(0))?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows
            .into_iter()
            .map(|raw| {
                let first_line = raw
                    .split(['\r', '\n'])
                    .map(str::trim)
                    .find(|l| !l.is_empty())
                    .unwrap_or("");
                let mut out = String::new();
                for (i, ch) in first_line.chars().enumerate() {
                    if i >= 20 {
                        out.push('…');
                        break;
                    }
                    out.push(ch);
                }
                out
            })
            .filter(|s| !s.is_empty())
            .collect())
    }

    /// Lists all saved sessions newest-updated first (`P2-07`), fetching up to 3 sample preview
    /// chips per session in a single batched query (zero N+1 queries).
    pub fn list_sessions(&self) -> Result<Vec<SessionSummary>, StorageError> {
        let mut stmt = self.conn.prepare(
            "SELECT s.id, s.name,
                    (SELECT COUNT(*) FROM session_clips sc WHERE sc.session_id = s.id),
                    s.updated_ms, s.last_viewed_clip_id
             FROM sessions s
             ORDER BY s.updated_ms DESC, s.id DESC",
        )?;
        let mut rows = stmt
            .query_map([], |r| {
                let last: Option<i64> = r.get(4)?;
                Ok(SessionSummary {
                    id: r.get::<_, i64>(0)? as u64,
                    name: r.get(1)?,
                    clip_count: r.get::<_, i64>(2)?.max(0) as u32,
                    updated_ms: r.get(3)?,
                    last_viewed_clip_id: last.map(|v| v as u64),
                    sample_previews: Vec::new(),
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        if rows.is_empty() {
            return Ok(rows);
        }
        let mut preview_stmt = self.conn.prepare(
            "SELECT sc.session_id, c.preview
             FROM session_clips sc
             JOIN clips c ON c.id = sc.clip_id
             WHERE sc.ordinal < 3
             ORDER BY sc.session_id ASC, sc.ordinal ASC",
        )?;
        let mut by_session: HashMap<u64, Vec<String>> = HashMap::new();
        let preview_rows = preview_stmt.query_map([], |r| {
            Ok((r.get::<_, i64>(0)? as u64, r.get::<_, String>(1)?))
        })?;
        for entry in preview_rows {
            let (sid, raw) = entry?;
            let list = by_session.entry(sid).or_default();
            if list.len() >= 3 {
                continue;
            }
            let first_line = raw
                .split(['\r', '\n'])
                .map(str::trim)
                .find(|l| !l.is_empty())
                .unwrap_or("");
            if !first_line.is_empty() {
                let mut out = String::new();
                for (i, ch) in first_line.chars().enumerate() {
                    if i >= 20 {
                        out.push('…');
                        break;
                    }
                    out.push(ch);
                }
                list.push(out);
            }
        }
        for row in &mut rows {
            if let Some(samples) = by_session.remove(&row.id) {
                row.sample_previews = samples;
            }
        }
        Ok(rows)
    }

    /// Renames a saved session atomically (`P2-07`), rejecting empty/duplicate names cleanly.
    pub fn rename_session(
        &mut self,
        session_id: u64,
        new_name: &str,
        now_ms: i64,
    ) -> Result<bool, StorageError> {
        let clean = new_name.trim();
        if clean.is_empty() || clean.chars().count() > MAX_SESSION_NAME_LEN {
            return Err(StorageError::InvariantViolation("invalid session name"));
        }
        let conflict: Option<i64> = self
            .conn
            .query_row(
                "SELECT id FROM sessions WHERE name = ?1 AND id != ?2",
                params![clean, session_id as i64],
                |r| r.get(0),
            )
            .optional()?;
        if conflict.is_some() {
            return Err(StorageError::InvariantViolation("session name exists"));
        }
        let updated = self.conn.execute(
            "UPDATE sessions SET name = ?1, updated_ms = ?2 WHERE id = ?3",
            params![clean, now_ms, session_id as i64],
        )?;
        Ok(updated > 0)
    }

    /// Returns a bounded page of recent clips ordered by `(latest_ms DESC, id DESC)` using
    /// `O(log N)` keyset pagination (zero `OFFSET` scan overhead).
    pub fn list_recent_cursor(
        &self,
        limit: usize,
        cursor: Option<(i64, u64)>,
    ) -> Result<(Vec<ClipSummary>, bool), StorageError> {
        let cap = limit.clamp(1, 200);
        let fetch = (cap + 1) as i64;
        let active_ws = self.get_active_workspace_id();
        let pres = self.get_presentation_state();
        let mut rows = if let Some((cur_ms, cur_id)) = cursor {
            let (ctx_sql, mut vals) =
                crate::workspace_store::sql_clip_context_predicate("c", &active_ws, pres, 3);
            vals.insert(0, cur_ms.into());
            vals.insert(1, (cur_id as i64).into());
            vals.push(fetch.into());
            let sql = format!(
                "SELECT {CLIP_SUMMARY_SELECT_COLS}
                 FROM clips c
                 WHERE (c.latest_ms < ?1 OR (c.latest_ms = ?1 AND c.id < ?2)) AND {ctx_sql}
                 ORDER BY c.latest_ms DESC, c.id DESC
                 LIMIT ?{}",
                vals.len()
            );
            let mut stmt = self.read_conn.prepare(&sql)?;
            stmt.query_map(rusqlite::params_from_iter(vals), map_clip_summary_row)?
                .collect::<Result<Vec<_>, _>>()?
        } else {
            let (ctx_sql, mut vals) =
                crate::workspace_store::sql_clip_context_predicate("c", &active_ws, pres, 1);
            vals.push(fetch.into());
            let sql = format!(
                "SELECT {CLIP_SUMMARY_SELECT_COLS}
                 FROM clips c
                 WHERE {ctx_sql}
                 ORDER BY c.latest_ms DESC, c.id DESC
                 LIMIT ?{}",
                vals.len()
            );
            let mut stmt = self.read_conn.prepare(&sql)?;
            stmt.query_map(rusqlite::params_from_iter(vals), map_clip_summary_row)?
                .collect::<Result<Vec<_>, _>>()?
        };
        let has_more = rows.len() > cap;
        if has_more {
            rows.truncate(cap);
        }
        Ok((rows, has_more))
    }

    /// Returns a bounded page of recent clips ordered by `(latest_ms DESC, id DESC)` plus `has_more`
    /// using `limit + 1` in a single index scan (zero `COUNT(*)` overhead).
    pub fn list_recent_paged(
        &self,
        limit: usize,
        offset: usize,
    ) -> Result<(Vec<ClipSummary>, bool), StorageError> {
        let cap = limit.clamp(1, 200);
        let fetch = (cap + 1) as i64;
        let off = offset.min(10_000) as i64;
        let active_ws = self.get_active_workspace_id();
        let pres = self.get_presentation_state();
        let (ctx_sql, mut vals) =
            crate::workspace_store::sql_clip_context_predicate("c", &active_ws, pres, 1);
        vals.push(fetch.into());
        vals.push(off.into());
        let sql = format!(
            "SELECT {CLIP_SUMMARY_SELECT_COLS}
             FROM clips c
             WHERE {ctx_sql}
             ORDER BY c.latest_ms DESC, c.id DESC
             LIMIT ?{} OFFSET ?{}",
            vals.len() - 1,
            vals.len()
        );
        let mut stmt = self.read_conn.prepare(&sql)?;
        let mut rows = stmt
            .query_map(rusqlite::params_from_iter(vals), map_clip_summary_row)?
            .collect::<Result<Vec<_>, _>>()?;
        let has_more = rows.len() > cap;
        if has_more {
            rows.truncate(cap);
        }
        Ok((rows, has_more))
    }

    /// Lists clips ordered by copy/use frequency descending (`use_count DESC`, Maccy-inspired).
    pub fn list_most_used(&self, limit: usize) -> Result<Vec<ClipSummary>, StorageError> {
        let cap = limit.clamp(1, 200) as i64;
        let active_ws = self.get_active_workspace_id();
        let pres = self.get_presentation_state();
        let (ctx_sql, mut vals) =
            crate::workspace_store::sql_clip_context_predicate("c", &active_ws, pres, 1);
        vals.push(cap.into());
        let sql = format!(
            "SELECT {CLIP_SUMMARY_SELECT_COLS}
             FROM clips c
             WHERE c.is_sensitive = 0 AND {ctx_sql}
             ORDER BY c.use_count DESC, c.latest_ms DESC, c.id DESC
             LIMIT ?{}",
            vals.len()
        );
        let mut stmt = self.read_conn.prepare(&sql)?;
        let rows = stmt
            .query_map(rusqlite::params_from_iter(vals), map_clip_summary_row)?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    /// Loads clips belonging to `session_id` in saved ordinal order (`P2-07`, `P2-09`).
    pub fn get_session_clips(
        &self,
        session_id: u64,
        limit: u32,
    ) -> Result<Vec<ClipSummary>, StorageError> {
        let lim = limit.clamp(1, 200) as i64;
        let mut stmt = self.conn.prepare(
            "SELECT c.id, c.kind, c.preview, c.pinned, c.use_count, c.latest_ms, c.is_sensitive,
                    (SELECT o.source_app FROM clip_occurrences o
                     WHERE o.clip_id = c.id
                     ORDER BY o.captured_ms DESC, o.id DESC
                     LIMIT 1),
                    (SELECT o.source_ref FROM clip_occurrences o
                     WHERE o.clip_id = c.id AND o.source_ref IS NOT NULL
                     ORDER BY o.captured_ms DESC, o.id DESC
                     LIMIT 1),
                    (SELECT o.source_title FROM clip_occurrences o
                     WHERE o.clip_id = c.id AND o.source_title IS NOT NULL
                     ORDER BY o.captured_ms DESC, o.id DESC
                     LIMIT 1),
                    NULLIF(c.note, ''),
                    c.workspace_id,
                    c.is_global,
                    c.semantic_hint
             FROM session_clips sc
             JOIN clips c ON c.id = sc.clip_id
             WHERE sc.session_id = ?1
             ORDER BY sc.ordinal ASC
             LIMIT ?2",
        )?;
        let rows = stmt
            .query_map(params![session_id as i64, lim], map_clip_summary_row)?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    /// Persists the last viewed clip for `session_id` (`P2-09` Resume My Work).
    pub fn set_session_last_viewed(
        &mut self,
        session_id: u64,
        clip_id: u64,
    ) -> Result<bool, StorageError> {
        let updated = self.conn.execute(
            "UPDATE sessions SET last_viewed_clip_id = ?1 WHERE id = ?2",
            params![clip_id as i64, session_id as i64],
        )?;
        Ok(updated > 0)
    }

    /// Deletes a saved session without deleting the underlying history clips (`P2-07`).
    pub fn delete_session(&mut self, session_id: u64) -> Result<bool, StorageError> {
        let deleted = self.conn.execute(
            "DELETE FROM sessions WHERE id = ?1",
            params![session_id as i64],
        )?;
        Ok(deleted > 0)
    }

    /// Returns the number of retained occurrence rows for a clip.
    #[cfg(test)]
    pub fn occurrence_count(&self, id: ClipId) -> Result<i64, StorageError> {
        Ok(self.conn.query_row(
            "SELECT COUNT(*) FROM clip_occurrences WHERE clip_id = ?1",
            params![id.0 as i64],
            |r| r.get(0),
        )?)
    }
}

fn build_search_sql(
    query: &SearchQuery<'_>,
    active_ws: &str,
    presentation: clipvaz_protocol::WirePresentationState,
) -> (String, Vec<rusqlite::types::Value>) {
    let limit = query.limit.clamp(1, 200) as i64;
    let mut clauses = Vec::new();
    let mut values: Vec<rusqlite::types::Value> = Vec::new();

    let (ctx_sql, ctx_vals) =
        crate::workspace_store::sql_clip_context_predicate("c", active_ws, presentation, 1);
    clauses.push(ctx_sql);
    values.extend(ctx_vals);

    if query.pinned_only {
        clauses.push("c.pinned = 1".to_owned());
    }

    if query.source_app.is_some() || query.since_ms.is_some() {
        let mut occ_clauses = vec!["o.clip_id = c.id".to_owned()];
        if let Some(app) = query.source_app {
            values.push(app.to_owned().into());
            occ_clauses.push(format!("o.source_app = ?{}", values.len()));
        }
        if let Some(since) = query.since_ms {
            values.push(since.into());
            occ_clauses.push(format!("o.captured_ms >= ?{}", values.len()));
        }
        clauses.push(format!(
            "EXISTS (SELECT 1 FROM clip_occurrences o WHERE {})",
            occ_clauses.join(" AND ")
        ));
    }

    if !query.text.is_empty() {
        clauses.push("c.is_sensitive = 0".to_owned());
        if let Some(sanitized) = clipvaz_core::fts_sanitize::sanitize_fts_query(query.text) {
            values.push(sanitized.into());
            clauses.push(format!(
                "c.id IN (SELECT rowid FROM clips_fts WHERE clips_fts MATCH ?{})",
                values.len()
            ));
        } else {
            values.push(query.text.to_owned().into());
            clauses.push(format!(
                "EXISTS (SELECT 1 FROM clip_bodies cb WHERE cb.clip_id = c.id AND instr(cb.body, ?{}) > 0)",
                values.len()
            ));
        }
    }

    let where_sql = if clauses.is_empty() {
        String::new()
    } else {
        format!("WHERE {}", clauses.join(" AND "))
    };
    values.push(limit.into());
    let sql = format!(
        "SELECT {CLIP_SUMMARY_SELECT_COLS}
         FROM clips c {where_sql}
         ORDER BY c.latest_ms DESC, c.id DESC
         LIMIT ?{}",
        values.len()
    );
    (sql, values)
}

fn encode_hex(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

fn insert_and_prune_occurrence(
    tx: &rusqlite::Transaction<'_>,
    clip_id: i64,
    source_app: Option<&str>,
    captured_ms: i64,
) -> Result<(), rusqlite::Error> {
    tx.execute(
        "INSERT INTO clip_occurrences(clip_id, source_app, captured_ms) VALUES(?1, ?2, ?3)",
        params![clip_id, source_app, captured_ms],
    )?;
    let cutoff_ms = captured_ms.saturating_sub(OCCURRENCE_RETENTION_MS);
    tx.execute(
        "DELETE FROM clip_occurrences WHERE clip_id = ?1 AND captured_ms < ?2",
        params![clip_id, cutoff_ms],
    )?;
    let boundary: Option<(i64, i64)> = tx
        .query_row(
            "SELECT captured_ms, id FROM clip_occurrences
             WHERE clip_id = ?1
             ORDER BY captured_ms DESC, id DESC
             LIMIT 1 OFFSET ?2",
            params![clip_id, MAX_OCCURRENCES_PER_CLIP - 1],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    if let Some((b_ms, b_id)) = boundary {
        tx.execute(
            "DELETE FROM clip_occurrences
             WHERE clip_id = ?1 AND (captured_ms < ?2 OR (captured_ms = ?2 AND id < ?3))",
            params![clip_id, b_ms, b_id],
        )?;
    }
    Ok(())
}

impl Store {
    fn validate_template_fields(
        input: TemplateInput<'_>,
    ) -> Result<(String, String, String, String), TemplateStoreError> {
        let t = input.title.trim();
        let sc = input.shortcut.trim();
        let cat = input.category.trim();
        let tg = input.tags.trim();
        if t.is_empty()
            || t.len() > MAX_TEMPLATE_TITLE_BYTES
            || sc.len() > MAX_TEMPLATE_SHORTCUT_BYTES
            || cat.len() > MAX_TEMPLATE_CATEGORY_BYTES
            || tg.len() > MAX_TEMPLATE_TAGS_BYTES
            || input.body.is_empty()
            || input.body.len() > MAX_TEMPLATE_BODY_BYTES
        {
            return Err(TemplateStoreError::InvalidInput);
        }
        parse_template(input.body).map_err(|_| TemplateStoreError::InvalidInput)?;
        Ok((t.to_owned(), sc.to_owned(), cat.to_owned(), tg.to_owned()))
    }

    pub fn list_templates(
        &self,
        query: Option<&str>,
        limit: usize,
    ) -> Result<Vec<TemplateRecord>, StorageError> {
        let pres = self.get_presentation_state();
        if pres.active && !pres.allow_pins_templates {
            return Ok(Vec::new());
        }
        let active_ws = self.get_active_workspace_id();
        let cap = limit.clamp(1, 200);
        let q = query.unwrap_or("").trim().to_ascii_lowercase();
        let mut stmt = self.conn.prepare(
            "SELECT id, title, shortcut, version, category, tags, body, updated_ms, workspace_id, is_global
             FROM templates
             WHERE workspace_id = ?1 OR is_global = 1
             ORDER BY updated_ms DESC, id DESC",
        )?;
        let rows = stmt.query_map(params![active_ws], |r| {
            Ok(TemplateRecord {
                id: r.get::<_, i64>(0)? as u64,
                title: r.get(1)?,
                shortcut: r.get(2)?,
                version: r.get::<_, i64>(3)? as u64,
                category: r.get(4)?,
                tags: r.get(5)?,
                body: r.get(6)?,
                updated_ms: r.get(7)?,
                workspace_id: r.get(8)?,
                is_global: r.get::<_, i64>(9)? != 0,
            })
        })?;
        let mut out = Vec::new();
        for row in rows {
            let rec = row?;
            if !q.is_empty() {
                let hay = format!(
                    "{}\n{}\n{}\n{}\n{}",
                    rec.title.to_ascii_lowercase(),
                    rec.shortcut.to_ascii_lowercase(),
                    rec.category.to_ascii_lowercase(),
                    rec.tags.to_ascii_lowercase(),
                    rec.body.to_ascii_lowercase()
                );
                if !q.split_whitespace().all(|tok| hay.contains(tok)) {
                    continue;
                }
            }
            out.push(rec);
            if out.len() >= cap {
                break;
            }
        }
        Ok(out)
    }

    pub fn get_template(&self, id: u64) -> Result<Option<TemplateRecord>, StorageError> {
        self.conn
            .query_row(
                "SELECT id, title, shortcut, version, category, tags, body, updated_ms, workspace_id, is_global
                 FROM templates WHERE id = ?1",
                params![id as i64],
                |r| {
                    Ok(TemplateRecord {
                        id: r.get::<_, i64>(0)? as u64,
                        title: r.get(1)?,
                        shortcut: r.get(2)?,
                        version: r.get::<_, i64>(3)? as u64,
                        category: r.get(4)?,
                        tags: r.get(5)?,
                        body: r.get(6)?,
                        updated_ms: r.get(7)?,
                        workspace_id: r.get(8)?,
                        is_global: r.get::<_, i64>(9)? != 0,
                    })
                },
            )
            .optional()
            .map_err(StorageError::from)
    }

    pub fn create_template(
        &mut self,
        input: TemplateInput<'_>,
    ) -> Result<TemplateRecord, TemplateStoreError> {
        let (t, sc, cat, tg) = Self::validate_template_fields(input)?;
        let active_ws = self.get_active_workspace_id();
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute(
            "INSERT INTO templates(title, shortcut, version, category, tags, body, updated_ms, workspace_id, is_global)
             VALUES(?1, ?2, 1, ?3, ?4, ?5, ?6, ?7, 0)",
            params![t, sc, cat, tg, input.body, input.now_ms, active_ws],
        )?;
        let id = tx.last_insert_rowid() as u64;
        tx.commit()?;
        Ok(TemplateRecord {
            id,
            title: t,
            shortcut: sc,
            version: 1,
            category: cat,
            tags: tg,
            body: input.body.to_owned(),
            updated_ms: input.now_ms,
            workspace_id: active_ws,
            is_global: false,
        })
    }

    pub fn update_template(
        &mut self,
        id: u64,
        expected_version: u64,
        input: TemplateInput<'_>,
    ) -> Result<TemplateRecord, TemplateStoreError> {
        let (t, sc, cat, tg) = Self::validate_template_fields(input)?;
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let current_ver: Option<i64> = tx
            .query_row(
                "SELECT version FROM templates WHERE id = ?1",
                params![id as i64],
                |r| r.get(0),
            )
            .optional()?;
        let Some(ver) = current_ver else {
            return Err(TemplateStoreError::NotFound);
        };
        if ver as u64 != expected_version {
            return Err(TemplateStoreError::Conflict);
        }
        let next_ver = expected_version.saturating_add(1);
        tx.execute(
            "UPDATE templates
             SET title = ?1, shortcut = ?2, version = ?3, category = ?4, tags = ?5, body = ?6, updated_ms = ?7
             WHERE id = ?8 AND version = ?9",
            params![
                t,
                sc,
                next_ver as i64,
                cat,
                tg,
                input.body,
                input.now_ms,
                id as i64,
                expected_version as i64
            ],
        )?;
        let (ws_id, is_global): (String, i64) = tx.query_row(
            "SELECT workspace_id, is_global FROM templates WHERE id = ?1",
            params![id as i64],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        tx.commit()?;
        Ok(TemplateRecord {
            id,
            title: t,
            shortcut: sc,
            version: next_ver,
            category: cat,
            tags: tg,
            body: input.body.to_owned(),
            updated_ms: input.now_ms,
            workspace_id: ws_id,
            is_global: is_global != 0,
        })
    }

    pub fn delete_template(&mut self, id: u64) -> Result<bool, StorageError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let n = tx.execute("DELETE FROM templates WHERE id = ?1", params![id as i64])?;
        tx.commit()?;
        Ok(n > 0)
    }

    /// Converts ANY eligible non-sensitive text clip (pinned or unpinned) into an
    /// independent local template with literal braces/backslashes escaped (`AC-13.2`).
    pub fn convert_clip_to_template(
        &mut self,
        clip_id: ClipId,
        title: &str,
        shortcut: &str,
        now_ms: i64,
    ) -> Result<TemplateRecord, TemplateStoreError> {
        let active_ws = self.get_active_workspace_id();
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let row: Option<(String, String, i64)> = tx
            .query_row(
                "SELECT c.kind, cb.body, c.is_sensitive
                 FROM clips c
                 JOIN clip_bodies cb ON cb.clip_id = c.id
                 WHERE c.id = ?1",
                params![clip_id.0 as i64],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?;
        let Some((kind_str, raw_body, is_sensitive)) = row else {
            return Err(TemplateStoreError::NotFound);
        };
        if is_sensitive != 0 {
            return Err(TemplateStoreError::PermissionDenied);
        }
        if !matches!(kind_str.as_str(), "text" | "rich_text" | "table") || raw_body.is_empty() {
            return Err(TemplateStoreError::InvalidInput);
        }
        let escaped_body = escape_template_literal(&raw_body);
        let (t, sc, cat, tg) = Self::validate_template_fields(TemplateInput {
            title,
            shortcut,
            category: "",
            tags: "",
            body: &escaped_body,
            now_ms,
        })?;
        tx.execute(
            "INSERT INTO templates(title, shortcut, version, category, tags, body, updated_ms, workspace_id, is_global)
             VALUES(?1, ?2, 1, ?3, ?4, ?5, ?6, ?7, 0)",
            params![t, sc, cat, tg, escaped_body, now_ms, active_ws],
        )?;
        let id = tx.last_insert_rowid() as u64;
        tx.commit()?;
        Ok(TemplateRecord {
            id,
            title: t,
            shortcut: sc,
            version: 1,
            category: cat,
            tags: tg,
            body: escaped_body,
            updated_ms: now_ms,
            workspace_id: active_ws,
            is_global: false,
        })
    }

    /// Returns the latest non-sensitive text clip body for `{{clip}}` placeholder resolution.
    pub fn latest_non_sensitive_text_body(&self) -> Result<Option<String>, StorageError> {
        let row: Option<(String, String, i64)> = self
            .read_conn
            .query_row(
                "SELECT c.kind, cb.body, c.is_sensitive
                 FROM clips c
                 JOIN clip_bodies cb ON cb.clip_id = c.id
                 ORDER BY c.latest_ms DESC, c.id DESC
                 LIMIT 1",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?;
        match row {
            Some((kind, body, 0))
                if matches!(kind.as_str(), "text" | "rich_text" | "table") && !body.is_empty() =>
            {
                Ok(Some(body))
            }
            _ => Ok(None),
        }
    }

    /// Inserts the 3 interactive onboarding sample clips (`#10B981`, `36.5c`, and a `utm_*` URL)
    /// and records their IDs in `app_state` so `clear_onboarding_samples` removes only them.
    pub fn seed_onboarding_samples(&mut self, now_ms: i64) -> Result<Vec<u64>, StorageError> {
        const SAMPLES: [(&str, &str); 3] = [
            ("#10B981", "Onboarding: Color Swatch"),
            ("36.5c", "Onboarding: Unit Converter"),
            (
                "https://clipvaz.app/docs?utm_source=onboarding&utm_medium=sample&ref=guide",
                "Onboarding: URL Tracker Stripper",
            ),
        ];
        let mut ids = Vec::with_capacity(SAMPLES.len());
        for (idx, (body, title)) in SAMPLES.iter().enumerate() {
            let outcome = self.capture(CaptureInput {
                kind: ClipKind::Text,
                complete: true,
                body,
                formats: &[FormatPart {
                    tag: "CF_UNICODETEXT",
                    bytes: body.as_bytes(),
                }],
                source_app: Some("clipvaz-onboarding"),
                captured_ms: now_ms + idx as i64,
                is_sensitive: false,
            })?;
            let _ = self.set_clip_note(outcome.clip_id, title);
            ids.push(outcome.clip_id.0);
        }
        let encoded = ids.iter().map(u64::to_string).collect::<Vec<_>>().join(",");
        self.conn.execute(
            "INSERT INTO app_state(key, value) VALUES('onboarding_sample_ids', ?1)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![encoded],
        )?;
        Ok(ids)
    }

    /// Removes only clips previously inserted by `seed_onboarding_samples`.
    pub fn clear_onboarding_samples(&mut self) -> Result<u64, StorageError> {
        let raw: Option<String> = self
            .conn
            .query_row(
                "SELECT value FROM app_state WHERE key = 'onboarding_sample_ids'",
                [],
                |r| r.get(0),
            )
            .optional()?;
        let Some(encoded) = raw else {
            return Ok(0);
        };
        let mut removed = 0u64;
        for part in encoded.split(',') {
            if let Ok(id) = part.trim().parse::<u64>()
                && self.delete_clip(ClipId(id))?
            {
                removed += 1;
            }
        }
        self.conn.execute(
            "DELETE FROM app_state WHERE key = 'onboarding_sample_ids'",
            [],
        )?;
        Ok(removed)
    }
}

/// Computes the versioned canonical BLAKE3 bundle identity (`AC-02.6`).
/// Origin metadata and timestamps are intentionally excluded.
pub fn canonical_bundle_hash(
    kind: ClipKind,
    complete: bool,
    formats: &[FormatPart<'_>],
) -> [u8; 32] {
    let mut ordered: Vec<&FormatPart<'_>> = formats.iter().collect();
    ordered.sort_unstable_by(|a, b| a.tag.cmp(b.tag));

    let mut hasher = blake3::Hasher::new();
    hasher.update(IDENTITY_TAG);
    hasher.update(kind.as_str().as_bytes());
    hasher.update(&[u8::from(complete)]);
    hasher.update(&(ordered.len() as u32).to_le_bytes());
    for part in ordered {
        hasher.update(&(part.tag.len() as u32).to_le_bytes());
        hasher.update(part.tag.as_bytes());
        hasher.update(&(part.bytes.len() as u64).to_le_bytes());
        hasher.update(part.bytes);
    }
    *hasher.finalize().as_bytes()
}

fn backup_before_v11_migration(conn: &Connection, path: &Path) {
    let ver: Option<i64> = conn
        .query_row("SELECT version FROM schema_meta WHERE id = 1", [], |r| {
            r.get(0)
        })
        .optional()
        .ok()
        .flatten();
    if let Some(v) = ver
        && v < SCHEMA_VERSION
        && path.exists()
    {
        let bak = path.with_extension(format!("v{v}.bak"));
        if !bak.exists() {
            let _ = conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);");
            let _ = fs::copy(path, bak);
        }
    }
}

#[cfg(test)]
use crate::storage_schema::column_exists;
use crate::storage_schema::migrate;

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    struct TempDb(PathBuf);
    impl TempDb {
        fn new(tag: &str) -> Self {
            static SEQ: AtomicU64 = AtomicU64::new(0);
            let id = SEQ.fetch_add(1, Ordering::Relaxed);
            let dir = std::env::temp_dir()
                .join(format!("clipvaz-storage-{tag}-{}-{id}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).expect("create temp test dir");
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

    fn capture_text(
        store: &mut Store,
        body: &str,
        app: Option<&str>,
        ms: i64,
    ) -> Result<CaptureOutcome, StorageError> {
        let formats = [FormatPart {
            tag: "CF_UNICODETEXT",
            bytes: body.as_bytes(),
        }];
        store.capture(CaptureInput {
            kind: ClipKind::Text,
            complete: true,
            body,
            formats: &formats,
            source_app: app,
            captured_ms: ms,
            is_sensitive: false,
        })
    }

    #[test]
    fn wal_full_persists_across_reopen() {
        let tmp = TempDb::new("reopen");
        let saved_id = {
            let mut store = Store::open(&tmp.0).expect("open");
            let out =
                capture_text(&mut store, "halo indonesia", Some("alpha"), 1_000).expect("capture");
            assert!(!out.deduplicated);
            assert!(store.set_pinned(out.clip_id, true).expect("pin"));
            out.clip_id
        };
        let reopened = Store::open(&tmp.0).expect("reopen");
        let rows = reopened
            .search(&SearchQuery {
                pinned_only: true,
                limit: 10,
                ..Default::default()
            })
            .expect("search");
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].id, saved_id);
        assert_eq!(rows[0].preview, "halo indonesia");
    }

    #[test]
    fn dedup_respects_299_300ms_and_format_completeness() {
        let tmp = TempDb::new("dedup");
        let mut store = Store::open(&tmp.0).expect("open");
        let a = capture_text(&mut store, "invoice 42", Some("alpha"), 1_000).expect("first");
        let b = capture_text(&mut store, "invoice 42", Some("beta"), 1_299).expect("299ms");
        assert!(b.deduplicated);
        assert_eq!(b.clip_id, a.clip_id);
        assert_eq!(b.use_count, 1);

        let c = capture_text(&mut store, "invoice 42", Some("beta"), 1_300).expect("300ms");
        assert!(c.deduplicated);
        assert_eq!(c.use_count, 2);

        // Partial capture with same bytes must produce a distinct clip identity.
        let partial = store
            .capture(CaptureInput {
                kind: ClipKind::Text,
                complete: false,
                body: "invoice 42",
                formats: &[FormatPart {
                    tag: "CF_UNICODETEXT",
                    bytes: b"invoice 42",
                }],
                source_app: Some("beta"),
                captured_ms: 2_000,
                is_sensitive: false,
            })
            .expect("partial");
        assert!(!partial.deduplicated);
        assert_ne!(partial.clip_id, a.clip_id);
    }

    #[test]
    fn occurrence_retention_and_same_occurrence_filter() {
        let tmp = TempDb::new("occ");
        let mut store = Store::open(&tmp.0).expect("open");
        let first = capture_text(&mut store, "shared clip", Some("alpha"), 1_000).expect("alpha");
        for i in 1..40i64 {
            let ms = 1_000 + i * 500;
            let app = if i == 39 { "beta" } else { "gamma" };
            capture_text(&mut store, "shared clip", Some(app), ms).expect("repeat");
        }
        assert_eq!(store.occurrence_count(first.clip_id).expect("count"), 32);

        // alpha is older than the 32 kept occurrences; beta@latest matches.
        let beta_hit = store
            .search(&SearchQuery {
                source_app: Some("beta"),
                since_ms: Some(20_000),
                limit: 10,
                ..Default::default()
            })
            .expect("beta search");
        assert_eq!(beta_hit.len(), 1);
        let gamma_late = store
            .search(&SearchQuery {
                source_app: Some("gamma"),
                since_ms: Some(20_500),
                limit: 10,
                ..Default::default()
            })
            .expect("gamma late");
        assert!(gamma_late.is_empty());
    }

    #[test]
    fn search_supports_short_unicode_trigram_and_excludes_sensitive() {
        let tmp = TempDb::new("search");
        let mut store = Store::open(&tmp.0).expect("open");
        capture_text(&mut store, "é café jakarta", Some("alpha"), 1_000).expect("unicode");
        store
            .capture(CaptureInput {
                kind: ClipKind::Text,
                complete: true,
                body: "secret token abcdef",
                formats: &[FormatPart {
                    tag: "CF_UNICODETEXT",
                    bytes: b"secret token abcdef",
                }],
                source_app: Some("alpha"),
                captured_ms: 2_000,
                is_sensitive: true,
            })
            .expect("sensitive");

        let short = store
            .search(&SearchQuery {
                text: "é",
                limit: 10,
                ..Default::default()
            })
            .expect("short");
        assert_eq!(short.len(), 1);

        let trigram = store
            .search(&SearchQuery {
                text: "jakarta",
                limit: 10,
                ..Default::default()
            })
            .expect("trigram");
        assert_eq!(trigram.len(), 1);

        let secret_hit = store
            .search(&SearchQuery {
                text: "secret",
                limit: 10,
                ..Default::default()
            })
            .expect("secret search");
        assert!(secret_hit.is_empty());

        let all = store
            .search(&SearchQuery {
                limit: 10,
                ..Default::default()
            })
            .expect("list all");
        assert_eq!(all.len(), 2);
        assert!(all[0].is_sensitive);
        assert!(all[0].preview.is_empty());
    }

    #[test]
    fn fts_rebuild_repairs_index_and_delete_cascades() {
        let tmp = TempDb::new("fts");
        let mut store = Store::open(&tmp.0).expect("open");
        let kept =
            capture_text(&mut store, "tagihan bulanan", Some("alpha"), 1_000).expect("capture");
        // Simulate corrupted/empty FTS index only.
        store
            .conn
            .execute("INSERT INTO clips_fts(clips_fts) VALUES('delete-all')", [])
            .expect("wipe fts");
        assert!(
            store
                .search(&SearchQuery {
                    text: "tagihan",
                    limit: 10,
                    ..Default::default()
                })
                .expect("empty")
                .is_empty()
        );
        store.rebuild_fts().expect("rebuild");
        assert_eq!(
            store
                .search(&SearchQuery {
                    text: "tagihan",
                    limit: 10,
                    ..Default::default()
                })
                .expect("repaired")
                .len(),
            1
        );

        assert!(store.delete_clip(kept.clip_id).expect("delete"));
        assert!(!store.delete_clip(kept.clip_id).expect("delete twice"));
        assert_eq!(store.occurrence_count(kept.clip_id).expect("cascaded"), 0);
        assert!(
            store
                .search(&SearchQuery {
                    text: "tagihan",
                    limit: 10,
                    ..Default::default()
                })
                .expect("deleted")
                .is_empty()
        );
    }

    #[test]
    fn incompatible_newer_schema_is_rejected_without_touching_data() {
        let tmp = TempDb::new("schema");
        {
            let conn = Connection::open(&tmp.0).expect("seed");
            conn.execute_batch(
                "CREATE TABLE schema_meta (id INTEGER PRIMARY KEY CHECK (id = 1), version INTEGER NOT NULL);
                 INSERT INTO schema_meta(id, version) VALUES(1, 99);",
            )
            .expect("insert");
        }
        assert!(matches!(
            Store::open(&tmp.0),
            Err(StorageError::IncompatibleSchema {
                found: 99,
                supported: SCHEMA_VERSION
            })
        ));
    }

    #[test]
    fn clear_history_removes_clips_and_preserves_capture_opt_in() {
        let tmp = TempDb::new("clear");
        {
            let mut store = Store::open(&tmp.0).expect("open");
            assert!(!store.get_capture_enabled().expect("default"));
            store.set_capture_enabled(true).expect("enable");
            let c1 = capture_text(&mut store, "clip satu", Some("alpha"), 1_000).expect("c1");
            capture_text(&mut store, "clip dua", Some("beta"), 2_000).expect("c2");
            store.set_pinned(c1.clip_id, true).expect("pin");

            assert_eq!(store.get_clear_impact().expect("impact"), (2, 1));
            // Per workspace plan: Clear History removes active-workspace non-pinned clips only.
            assert_eq!(store.clear_history().expect("clear"), 1);
            assert_eq!(store.get_clear_impact().expect("after"), (1, 1));
            assert!(
                store
                    .search(&SearchQuery {
                        text: "dua",
                        limit: 10,
                        ..Default::default()
                    })
                    .expect("fts cleared for unpinned")
                    .is_empty()
            );
        }
        // Reopen proves capture opt-in survived clear + restart.
        let reopened = Store::open(&tmp.0).expect("reopen");
        assert!(reopened.get_capture_enabled().expect("persisted"));
        assert_eq!(reopened.get_clear_impact().expect("pinned stays"), (1, 1));
    }

    #[test]
    fn staged_media_reconciles_orphans_and_protects_active_blobs() {
        let tmp = TempDb::new("media");
        let mut store = Store::open(&tmp.0).expect("open");
        let clip = capture_text(&mut store, "screenshot", Some("snip"), 1_000).expect("clip");

        // Stage two blobs: one attached to a clip, one currently active in-use (NEG-15).
        let attached_hash = store
            .stage_and_commit_media(b"png-bytes-attached", "image/png", 1_000)
            .expect("stage attached");
        store
            .attach_media(clip.clip_id, &attached_hash)
            .expect("attach");
        let active_hash = store
            .stage_and_commit_media(b"png-bytes-in-use", "image/png", 1_001)
            .expect("stage active");

        // Plant a stale .part file and an unreferenced orphan .blob file (NEG-14).
        let staging_dir = store.media_dir.join("staging");
        fs::create_dir_all(&staging_dir).expect("staging dir");
        fs::write(staging_dir.join("stale.part"), b"partial").expect("write part");
        let orphan_bucket = store.media_dir.join("ff");
        fs::create_dir_all(&orphan_bucket).expect("orphan dir");
        fs::write(orphan_bucket.join("deadbeef.blob"), b"orphan").expect("write orphan");

        let mut active = HashSet::new();
        active.insert(active_hash);
        let rep = store.reconcile_media(&active).expect("reconcile");
        assert_eq!(rep.removed_staging, 1);
        assert_eq!(rep.removed_orphans, 1);
        assert_eq!(rep.missing_blobs, 0);

        // Once active_hash is no longer in-use, reconcile cleans it up cleanly.
        let rep2 = store.reconcile_media(&HashSet::new()).expect("reconcile 2");
        assert_eq!(rep2.removed_orphans, 1);
        assert_eq!(rep2.missing_blobs, 0);

        // Deleting the clip + reconciling removes the attached blob too.
        assert!(store.delete_clip(clip.clip_id).expect("delete"));
        let rep3 = store.reconcile_media(&HashSet::new()).expect("reconcile 3");
        assert_eq!(rep3.removed_orphans, 1);
    }

    #[test]
    fn transient_errors_are_distinct_from_corruption() {
        let busy = StorageError::Sql(rusqlite::Error::SqliteFailure(
            rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_BUSY),
            None,
        ));
        let disk_full = StorageError::Sql(rusqlite::Error::SqliteFailure(
            rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_FULL),
            None,
        ));
        let corrupt = StorageError::ConfirmedCorruption("page 2 malformed".to_owned());
        assert!(busy.is_transient());
        assert!(disk_full.is_transient());
        assert!(!corrupt.is_transient());
    }

    #[test]
    fn checkpoint_and_query_plan_use_indexes_at_10k_scale() {
        let tmp = TempDb::new("scale10k");
        let mut store = Store::open(&tmp.0).expect("open");

        // Seed 10,000 realistic synthetic clips in one transaction for fast CI/unit execution.
        {
            let tx = store
                .conn
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .expect("tx");
            for i in 0..10_000i64 {
                let body = if i % 500 == 0 {
                    format!("Clipvaz invoice-{i} deployment token needle-alpha-{i}")
                } else {
                    format!("Routine clipboard snippet number {i} from editor workflow")
                };
                let hash = *blake3::hash(body.as_bytes()).as_bytes();
                let preview =
                    clipvaz_core::fts_sanitize::truncate_utf8_chars(&body, MAX_PREVIEW_CHARS);
                tx.execute(
                    "INSERT INTO clips(kind, content_hash, preview, pinned, use_count, latest_ms, last_counted_ms, created_ms, is_sensitive)
                     VALUES('text', ?1, ?2, ?3, 1, ?4, ?4, ?4, 0)",
                    params![
                        hash.as_slice(),
                        preview,
                        i64::from(i % 250 == 0),
                        1_700_000_000_000i64 + i * 10,
                    ],
                )
                .expect("insert clip");
                let id = tx.last_insert_rowid();
                tx.execute(
                    "INSERT INTO clip_bodies(clip_id, body, html_body) VALUES(?1, ?2, NULL)",
                    params![id, body],
                )
                .expect("insert body");
                tx.execute(
                    "INSERT INTO clips_fts(rowid, body) VALUES(?1, ?2)",
                    params![id, body],
                )
                .expect("insert fts");
            }
            tx.commit().expect("commit 10k");
        }

        // Verify EXPLAIN QUERY PLAN uses idx_clips_recent and clips_fts virtual index.
        let recent_plan = store
            .explain_search_plan(&SearchQuery {
                limit: 50,
                ..Default::default()
            })
            .expect("recent plan");
        assert!(
            recent_plan
                .iter()
                .any(|s| s.contains("idx_clips_ws_pin_recent") || s.contains("idx_clips_recent")),
            "expected idx_clips_ws_pin_recent or idx_clips_recent in plan, got: {recent_plan:?}"
        );

        let fts_plan = store
            .explain_search_plan(&SearchQuery {
                text: "needle-alpha",
                limit: 50,
                ..Default::default()
            })
            .expect("fts plan");
        assert!(
            fts_plan.iter().any(|s| s.contains("clips_fts")),
            "expected clips_fts in plan, got: {fts_plan:?}"
        );

        // Measure 40 searches on 10,000 rows and assert p95 well within NFR-01 (<= 50 ms).
        let mut samples_us = Vec::with_capacity(40);
        for _ in 0..40 {
            let t0 = std::time::Instant::now();
            let hits = store
                .search(&SearchQuery {
                    text: "needle-alpha",
                    limit: 50,
                    ..Default::default()
                })
                .expect("search 10k");
            samples_us.push(t0.elapsed().as_micros());
            assert_eq!(hits.len(), 20);
        }
        samples_us.sort_unstable();
        let p50_ms = samples_us[samples_us.len() / 2] as f64 / 1_000.0;
        let p95_ms = samples_us[(samples_us.len() * 95) / 100] as f64 / 1_000.0;
        eprintln!("10k FTS search: p50={p50_ms:.3}ms p95={p95_ms:.3}ms plan={fts_plan:?}");
        // Debug builds running concurrently with 100+ tests on shared CI runners can hit
        // transient OS scheduling spikes; keep strict <= 50 ms NFR-01 budget locally and in release.
        let p95_budget_ms = if cfg!(debug_assertions) && std::env::var_os("CI").is_some() {
            250.0
        } else {
            50.0
        };
        assert!(
            p95_ms <= p95_budget_ms,
            "10k search p95 exceeded {p95_budget_ms:.0}ms: {p95_ms:.3}ms"
        );

        let ckpt = store.checkpoint_passive().expect("checkpoint");
        assert_eq!(ckpt.busy, 0);
        assert!(ckpt.checkpointed_pages >= 0);
    }

    #[test]
    fn confirmed_corruption_backs_up_and_recovers_while_schema_mismatch_does_not() {
        let tmp = TempDb::new("corrupt_recovery");
        {
            let mut store = Store::open(&tmp.0).expect("open initial");
            capture_text(&mut store, "before corruption", Some("notepad.exe"), 1_000)
                .expect("capture");
        }
        std::fs::write(&tmp.0, b"NOT_A_SQLITE_DB_CORRUPTED_HEADER_BYTES_1234567890")
            .expect("corrupt file");
        let (mut recovered, backup_opt) =
            Store::open_with_recovery(&tmp.0).expect("recover from corruption");
        let backup = backup_opt.expect("backup path must be returned on confirmed corruption");
        assert!(backup.exists(), "corrupted db backup must be preserved");
        assert!(
            backup
                .file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.contains(".corrupt-")),
            "backup filename should include .corrupt-"
        );
        let out =
            capture_text(&mut recovered, "after recovery", Some("code.exe"), 2_000).expect("cap");
        assert!(!out.deduplicated);
        let hits = recovered.search(&SearchQuery::default()).expect("search");
        assert_eq!(hits.len(), 1);
        let _ = std::fs::remove_file(&backup);

        let tmp2 = TempDb::new("future_schema_no_backup");
        {
            let conn = Connection::open(&tmp2.0).expect("raw open");
            conn.execute_batch(
                "CREATE TABLE schema_meta (id INTEGER PRIMARY KEY CHECK (id = 1), version INTEGER NOT NULL);
                 INSERT INTO schema_meta(id, version) VALUES(1, 99);",
            )
            .expect("set v99");
        }
        let err = Store::open_with_recovery(&tmp2.0)
            .err()
            .expect("future schema must fail");
        assert!(matches!(
            err,
            StorageError::IncompatibleSchema { found: 99, .. }
        ));
        assert!(
            tmp2.0.exists(),
            "original future-schema DB must stay untouched"
        );
    }

    #[test]
    fn pin_retention_survives_restart_and_pin_filter_finds_it() {
        let tmp = TempDb::new("pin_restart");
        let pinned_id = {
            let mut store = Store::open(&tmp.0).expect("open 1");
            let a = capture_text(&mut store, "pinned secret note", Some("code.exe"), 1_000)
                .expect("cap a");
            let _b = capture_text(&mut store, "unpinned transient", Some("code.exe"), 2_000)
                .expect("cap b");
            assert!(store.set_pinned(a.clip_id, true).expect("pin"));
            a.clip_id
        };
        let mut store = Store::open(&tmp.0).expect("reopen");
        let pinned = store
            .search(&SearchQuery {
                pinned_only: true,
                limit: 50,
                ..Default::default()
            })
            .expect("search pinned");
        assert_eq!(pinned.len(), 1);
        assert_eq!(pinned[0].id, pinned_id);
        assert!(pinned[0].pinned);

        assert!(store.set_pinned(pinned_id, false).expect("unpin"));
        let pinned_after = store
            .search(&SearchQuery {
                pinned_only: true,
                limit: 50,
                ..Default::default()
            })
            .expect("search after unpin");
        assert!(pinned_after.is_empty());
    }

    #[test]
    fn find_by_context_matches_same_occurrence_and_utc_boundaries() {
        let tmp = TempDb::new("context_same_occ");
        let mut store = Store::open(&tmp.0).expect("open");
        capture_text(
            &mut store,
            "shared context snippet",
            Some("code.exe"),
            1_000,
        )
        .expect("cap 1");
        capture_text(
            &mut store,
            "shared context snippet",
            Some("chrome.exe"),
            10_000,
        )
        .expect("cap 2");

        let mismatch = store
            .search(&SearchQuery {
                source_app: Some("code.exe"),
                since_ms: Some(5_000),
                limit: 50,
                ..Default::default()
            })
            .expect("mismatch");
        assert!(mismatch.is_empty());

        let exact = store
            .search(&SearchQuery {
                source_app: Some("chrome.exe"),
                since_ms: Some(10_000),
                limit: 50,
                ..Default::default()
            })
            .expect("exact");
        assert_eq!(exact.len(), 1);

        let after = store
            .search(&SearchQuery {
                source_app: Some("chrome.exe"),
                since_ms: Some(10_001),
                limit: 50,
                ..Default::default()
            })
            .expect("after");
        assert!(after.is_empty());
    }

    #[test]
    fn default_feed_places_pinned_clips_immediately_below_latest_and_sessions_roundtrip() {
        let tmp = TempDb::new("pin_order_and_sessions");
        let mut store = Store::open(&tmp.0).expect("open");
        let c1 = capture_text(&mut store, "oldest pinned", Some("code.exe"), 1_000).expect("c1");
        let c2 = capture_text(&mut store, "middle unpinned", Some("code.exe"), 2_000).expect("c2");
        let c3 = capture_text(&mut store, "newest latest", Some("code.exe"), 3_000).expect("c3");
        assert!(store.set_pinned(c1.clip_id, true).expect("pin c1"));

        // Default History feed stays purely chronological: [c3, c2, c1].
        let feed = store
            .search(&SearchQuery {
                limit: 10,
                ..Default::default()
            })
            .expect("feed");
        assert_eq!(feed.len(), 3);
        assert_eq!(feed[0].id, c3.clip_id);
        assert_eq!(feed[1].id, c2.clip_id);
        assert_eq!(feed[2].id, c1.clip_id);
        // Dedicated Pinned tab (`pinned_only: true`) returns pinned clips cleanly.
        let pins = store
            .search(&SearchQuery {
                pinned_only: true,
                limit: 10,
                ..Default::default()
            })
            .expect("pins");
        assert_eq!(pins.len(), 1);
        assert_eq!(pins[0].id, c1.clip_id);

        // Sessions save, list, resume last_viewed, and delete without deleting clips (`P2-07`/`P2-09`).
        let saved = store
            .save_session("Work Sprint", &[c1.clip_id.0, c3.clip_id.0], 5_000)
            .expect("save session");
        assert_eq!(saved.clip_count, 2);
        assert!(
            store
                .set_session_last_viewed(saved.id, c3.clip_id.0)
                .expect("set last viewed")
        );
        let sessions = store.list_sessions().expect("list sessions");
        assert_eq!(sessions.len(), 1);
        assert_eq!(sessions[0].last_viewed_clip_id, Some(c3.clip_id.0));
        assert_eq!(sessions[0].sample_previews.len(), 2);
        assert!(
            store
                .rename_session(saved.id, "Renamed Sprint", 6_000)
                .expect("rename session")
        );
        assert_eq!(
            store.list_sessions().expect("list renamed")[0].name,
            "Renamed Sprint"
        );
        let sclips = store
            .get_session_clips(saved.id, 50)
            .expect("session clips");
        assert_eq!(sclips.len(), 2);
        assert_eq!(sclips[0].id, c1.clip_id);
        assert_eq!(sclips[1].id, c3.clip_id);

        assert!(store.delete_session(saved.id).expect("delete session"));
        assert!(store.list_sessions().expect("list after delete").is_empty());
        // Clips themselves survive session deletion.
        assert_eq!(
            store
                .search(&SearchQuery {
                    limit: 10,
                    ..Default::default()
                })
                .expect("clips")
                .len(),
            3
        );
    }

    #[test]
    fn image_clip_commits_dedups_reads_payload_and_cleans_orphan_blob_on_delete() {
        let tmp = TempDb::new("image-clip");
        let mut store = Store::open(&tmp.0).expect("open");

        let pixels = vec![0x33u8; 64 * 32 * 4];
        let dib = clipvaz_core::image_dib::build_dib_32bpp(64, 32, &pixels);
        let preview = clipvaz_core::image_dib::format_image_preview(64, 32, dib.len());

        let first = store
            .commit_image_clip(&dib, &preview, Some("mspaint.exe"), 1_000, false)
            .expect("commit image");
        assert!(!first.deduplicated);
        assert_eq!(first.use_count, 1);

        // Identical image >=300ms later deduplicates and increments use_count.
        let second = store
            .commit_image_clip(&dib, &preview, Some("mspaint.exe"), 2_000, false)
            .expect("dedup image");
        assert!(second.deduplicated);
        assert_eq!(second.clip_id, first.clip_id);
        assert_eq!(second.use_count, 2);

        // Payload round-trips exact DIB bytes.
        let payload = store
            .get_clip_payload(first.clip_id)
            .expect("payload")
            .expect("exists");
        assert_eq!(
            payload,
            ClipPayload::Image {
                bytes: dib.clone(),
                mime: "image/x-dib".to_owned(),
                png_companion: None,
                is_sensitive: false
            }
        );

        // Deleting the image clip removes the row AND reconciles the orphaned .blob file.
        assert!(store.delete_clip(first.clip_id).expect("delete image"));
        assert!(
            store
                .get_clip_payload(first.clip_id)
                .expect("after delete")
                .is_none()
        );
        let hash_hex = encode_hex(blake3::hash(&dib).as_bytes());
        let blob_path = tmp
            .0
            .parent()
            .expect("parent")
            .join("media")
            .join(&hash_hex[..2])
            .join(format!("{hash_hex}.blob"));
        assert!(
            !blob_path.exists(),
            "orphan blob must be deleted on clip delete"
        );
    }

    #[test]
    fn file_list_clip_formats_preview_and_returns_paths_payload() {
        let tmp = TempDb::new("file-list");
        let mut store = Store::open(&tmp.0).expect("open");
        let body = "C:\\Users\\demo\\Pictures\\a.png\nC:\\Users\\demo\\Documents\\b.pdf";
        let formats = [FormatPart {
            tag: "CF_HDROP",
            bytes: body.as_bytes(),
        }];
        let out = store
            .capture(CaptureInput {
                kind: ClipKind::FileList,
                complete: true,
                body,
                formats: &formats,
                source_app: Some("explorer.exe"),
                captured_ms: 5_000,
                is_sensitive: false,
            })
            .expect("capture file list");

        let rows = store
            .search(&SearchQuery {
                limit: 10,
                ..Default::default()
            })
            .expect("search");
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].kind, ClipKind::FileList);
        assert_eq!(rows[0].preview, "a.png (+1 more)");

        let payload = store
            .get_clip_payload(out.clip_id)
            .expect("payload")
            .expect("exists");
        assert_eq!(
            payload,
            ClipPayload::FileList {
                paths: vec![
                    r"C:\Users\demo\Pictures\a.png".to_owned(),
                    r"C:\Users\demo\Documents\b.pdf".to_owned(),
                ],
                is_sensitive: false,
            }
        );
    }

    #[test]
    fn rich_text_and_table_clips_store_html_body_format_preview_and_migrate_from_v4() {
        let tmp = TempDb::new("rich-table");
        let mut store = Store::open(&tmp.0).expect("open");

        let html = clipvaz_core::rich_table::build_cf_html("<p>Hello <strong>World</strong></p>");
        let formats = [
            FormatPart {
                tag: "CF_UNICODETEXT",
                bytes: b"Hello World",
            },
            FormatPart {
                tag: "HTML Format",
                bytes: html.as_bytes(),
            },
        ];
        let rich = store
            .capture_with_html(
                CaptureInput {
                    kind: ClipKind::RichText,
                    complete: true,
                    body: "Hello World",
                    formats: &formats,
                    source_app: Some("chrome.exe"),
                    captured_ms: 1_000,
                    is_sensitive: false,
                },
                Some(&html),
            )
            .expect("capture rich text");

        assert_eq!(
            store.get_clip_payload(rich.clip_id).expect("payload"),
            Some(ClipPayload::RichText {
                text: "Hello World".to_owned(),
                html: Some(html.clone()),
                rtf: None,
                svg: None,
                is_sensitive: false,
            })
        );
        assert_eq!(
            store.get_clip_html(rich.clip_id).expect("html"),
            Some((Some(html), false))
        );

        let tsv = "id\tname\n1\tAlice\n2\tBob";
        let t_formats = [FormatPart {
            tag: "CF_UNICODETEXT",
            bytes: tsv.as_bytes(),
        }];
        store
            .capture(CaptureInput {
                kind: ClipKind::Table,
                complete: true,
                body: tsv,
                formats: &t_formats,
                source_app: Some("excel.exe"),
                captured_ms: 2_000,
                is_sensitive: false,
            })
            .expect("capture table");

        let rows = store
            .search(&SearchQuery {
                limit: 10,
                ..Default::default()
            })
            .expect("search");
        assert_eq!(rows[0].kind, ClipKind::Table);
        assert_eq!(rows[0].preview, "Table 3×2 · id | name");
        assert_eq!(rows[1].kind, ClipKind::RichText);
    }

    #[test]
    fn extra_format_blobs_roundtrip_rtf_svg_and_png_companion() {
        let tmp = TempDb::new("extra-blobs");
        let mut store = Store::open(&tmp.0).expect("open");

        let rtf = b"{\\rtf1\\ansi Hello Word}".to_vec();
        let svg = b"<svg xmlns=\"http://www.w3.org/2000/svg\"></svg>".to_vec();
        let formats = [FormatPart {
            tag: "CF_UNICODETEXT",
            bytes: b"Hello Word",
        }];
        let out = store
            .capture(CaptureInput {
                kind: ClipKind::RichText,
                complete: true,
                body: "Hello Word",
                formats: &formats,
                source_app: Some("winword.exe"),
                captured_ms: 1_000,
                is_sensitive: false,
            })
            .expect("capture rtf");
        store
            .attach_format_blob(out.clip_id, "Rich Text Format", &rtf)
            .expect("attach rtf");
        store
            .attach_format_blob(out.clip_id, "image/svg+xml", &svg)
            .expect("attach svg");

        assert_eq!(
            store.get_clip_payload(out.clip_id).expect("payload"),
            Some(ClipPayload::RichText {
                text: "Hello Word".to_owned(),
                html: None,
                rtf: Some(rtf),
                svg: Some(svg),
                is_sensitive: false,
            })
        );

        let dib = clipvaz_core::image_dib::build_dib_32bpp(8, 8, &vec![0xFFu8; 8 * 8 * 4]);
        let png = vec![
            0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 0, 0, 0, 13, b'I', b'H', b'D', b'R', 0,
            0, 0, 8, 0, 0, 0, 8,
        ];
        let img = store
            .commit_image_clip_with_extras(ImageCommitInput {
                primary_bytes: &dib,
                mime: "image/x-dib",
                format_tag: "CF_DIB",
                png_companion: Some(&png),
                preview: "Image 8×8 · 1 KB",
                source_app: Some("figma.exe"),
                captured_ms: 2_000,
                is_sensitive: false,
            })
            .expect("commit img with png");
        assert_eq!(
            store.get_clip_payload(img.clip_id).expect("img payload"),
            Some(ClipPayload::Image {
                bytes: dib.clone(),
                mime: "image/x-dib".to_owned(),
                png_companion: Some(png),
                is_sensitive: false,
            })
        );

        // Verify raw media .blob file on disk is AES-256-GCM encrypted (starts with CVZENC01, not raw DIB).
        let hash_hex = encode_hex(blake3::hash(&dib).as_bytes());
        let blob_path = tmp
            .0
            .parent()
            .expect("parent")
            .join("media")
            .join(&hash_hex[..2])
            .join(format!("{hash_hex}.blob"));
        let disk_bytes = fs::read(&blob_path).expect("read encrypted blob");
        assert!(
            disk_bytes.starts_with(b"CVZENC01"),
            "media blob on disk must be encrypted with BCrypt AES-256-GCM"
        );
    }

    #[test]
    fn quota_prune_evicts_oldest_unprotected_media_while_protecting_pins_and_sessions() {
        let tmp = TempDb::new("quota-prune");
        let mut store = Store::open(&tmp.0).expect("open");

        let make_dib =
            |fill: u8| clipvaz_core::image_dib::build_dib_32bpp(32, 32, &vec![fill; 32 * 32 * 4]);
        // 3 images (~4.1 KB each): #1 pinned, #2 in session, #3 unprotected oldest, #4 unprotected newest
        let img1 = store
            .commit_image_clip(&make_dib(0x11), "Image 1", None, 1_000, false)
            .expect("img1");
        store.set_pinned(img1.clip_id, true).expect("pin img1");

        let img2 = store
            .commit_image_clip(&make_dib(0x22), "Image 2", None, 2_000, false)
            .expect("img2");
        store
            .save_session("Protected Session", &[img2.clip_id.0], 2_500)
            .expect("session");

        let img3 = store
            .commit_image_clip(&make_dib(0x33), "Image 3", None, 3_000, false)
            .expect("img3");
        let img4 = store
            .commit_image_clip(&make_dib(0x44), "Image 4", None, 4_000, false)
            .expect("img4");

        // Enforce tight 12 KB quota -> must evict img3 (oldest unprotected), keep img1 (pinned), img2 (session), img4 (newest).
        let report = store
            .prune_with_limits(5_000, 12_500, CLIP_RETENTION_MS, MAX_UNPROTECTED_CLIPS)
            .expect("prune");
        assert_eq!(report.removed_clips, 1);
        assert!(report.freed_bytes > 0);
        assert!(
            store
                .get_clip_payload(img1.clip_id)
                .expect("img1")
                .is_some()
        );
        assert!(
            store
                .get_clip_payload(img2.clip_id)
                .expect("img2")
                .is_some()
        );
        assert!(
            store
                .get_clip_payload(img3.clip_id)
                .expect("img3")
                .is_none()
        );
        assert!(
            store
                .get_clip_payload(img4.clip_id)
                .expect("img4")
                .is_some()
        );

        // Quota persistence roundtrip.
        assert_eq!(store.set_media_quota_mb(512).expect("set quota"), 512);
        assert_eq!(store.get_media_quota_mb().expect("get quota"), 512);
    }

    #[test]
    fn templates_crud_version_conflict_and_any_clip_conversion_work() {
        let tmp = TempDb::new("templates");
        let mut store = Store::open(&tmp.0).expect("open");

        let t1 = store
            .create_template(TemplateInput {
                title: "Greeting CS",
                shortcut: "//greet",
                category: "Support",
                tags: "cs,hello",
                body: "Halo {{nama}} pada {{date}}",
                now_ms: 1_000,
            })
            .expect("create template");
        assert_eq!(t1.version, 1);
        assert_eq!(
            store
                .list_templates(Some("//greet"), 10)
                .expect("search")
                .len(),
            1
        );

        assert!(matches!(
            store.update_template(
                t1.id,
                99,
                TemplateInput {
                    title: "New",
                    shortcut: "",
                    category: "",
                    tags: "",
                    body: "Hi",
                    now_ms: 2_000,
                },
            ),
            Err(TemplateStoreError::Conflict)
        ));
        let t1_v2 = store
            .update_template(
                t1.id,
                1,
                TemplateInput {
                    title: "Greeting CS v2",
                    shortcut: "//greet",
                    category: "Support",
                    tags: "cs",
                    body: "Hi {{nama}}",
                    now_ms: 2_000,
                },
            )
            .expect("update v2");
        assert_eq!(t1_v2.version, 2);

        // Convert an UNPINNED text clip containing literal `{{clip}}` — succeeds and escapes braces!
        let unpinned_body = "Literal {{clip}} value";
        let unpinned = store
            .capture(CaptureInput {
                kind: ClipKind::Text,
                complete: true,
                body: unpinned_body,
                formats: &[FormatPart {
                    tag: "CF_UNICODETEXT",
                    bytes: unpinned_body.as_bytes(),
                }],
                source_app: Some("notepad.exe"),
                captured_ms: 3_000,
                is_sensitive: false,
            })
            .expect("commit unpinned");
        let converted = store
            .convert_clip_to_template(unpinned.clip_id, "From Unpinned", "//lit", 3_100)
            .expect("convert unpinned clip");
        let parsed =
            clipvaz_core::template::parse_template(&converted.body).expect("parse escaped");
        assert!(!parsed.uses_clip);
        let rendered =
            clipvaz_core::template::render_template(&parsed, "", "", None, &[]).expect("render");
        assert_eq!(rendered, "Literal {{clip}} value");

        // Sensitive clip conversion is rejected with PermissionDenied.
        let sens_body = "sk-proj-secret1234567890";
        let sens = store
            .capture(CaptureInput {
                kind: ClipKind::Text,
                complete: true,
                body: sens_body,
                formats: &[FormatPart {
                    tag: "CF_UNICODETEXT",
                    bytes: sens_body.as_bytes(),
                }],
                source_app: None,
                captured_ms: 3_200,
                is_sensitive: true,
            })
            .expect("commit sensitive");
        assert!(matches!(
            store.convert_clip_to_template(sens.clip_id, "Leak", "", 3_300),
            Err(TemplateStoreError::PermissionDenied)
        ));

        // Clear history does NOT delete independent templates (`AC-13.2`).
        store.clear_history().expect("clear history");
        assert_eq!(
            store.list_templates(None, 20).expect("still there").len(),
            2
        );

        assert!(store.delete_template(t1.id).expect("delete"));
        assert_eq!(store.list_templates(None, 20).expect("1 left").len(), 1);
    }

    #[test]
    fn list_recent_paged_returns_exact_slices_and_has_more_flag() {
        let tmp = TempDb::new("paged");
        let mut store = Store::open(&tmp.0).expect("open");
        for i in 1..=7i64 {
            let body = format!("clip-{i}");
            store
                .capture(CaptureInput {
                    kind: ClipKind::Text,
                    complete: true,
                    body: &body,
                    formats: &[FormatPart {
                        tag: "CF_UNICODETEXT",
                        bytes: body.as_bytes(),
                    }],
                    source_app: None,
                    captured_ms: i * 1_000,
                    is_sensitive: false,
                })
                .expect("capture");
        }

        let (p1, more1) = store.list_recent_paged(3, 0).expect("page 1");
        assert!(more1);
        assert_eq!(p1.len(), 3);
        assert_eq!(p1[0].preview, "clip-7");

        let (p2, more2) = store.list_recent_paged(3, 3).expect("page 2");
        assert!(more2);
        assert_eq!(p2.len(), 3);
        assert_eq!(p2[0].preview, "clip-4");

        let (p3, more3) = store.list_recent_paged(3, 6).expect("page 3");
        assert!(!more3);
        assert_eq!(p3.len(), 1);
        assert_eq!(p3[0].preview, "clip-1");
    }

    #[test]
    fn config_pack_exports_without_history_and_rejects_invalid_import_atomically() {
        let tmp = TempDb::new("config-pack");
        let mut store = Store::open(&tmp.0).expect("open");

        // Seed history clip + settings + blacklist + template.
        store
            .capture(CaptureInput {
                kind: ClipKind::Text,
                complete: true,
                body: "PRIVATE_HISTORY_NEVER_EXPORTED",
                formats: &[FormatPart {
                    tag: "CF_UNICODETEXT",
                    bytes: b"PRIVATE_HISTORY_NEVER_EXPORTED",
                }],
                source_app: None,
                captured_ms: 1_000,
                is_sensitive: false,
            })
            .expect("capture");
        store.set_locale("id").expect("set locale");
        store.set_media_quota_mb(512).expect("set quota");
        store
            .set_app_blacklisted("vault.exe", true)
            .expect("blacklist");
        store
            .create_template(TemplateInput {
                title: "Standup",
                shortcut: "//standup",
                category: "Work",
                tags: "daily",
                body: "Update {{date}}: {{status}}",
                now_ms: 1_000,
            })
            .expect("template");

        let exported = store.export_config_pack_json().expect("export");
        assert!(!exported.contains("PRIVATE_HISTORY_NEVER_EXPORTED"));
        assert!(exported.contains("\"locale\": \"id\""));
        assert!(exported.contains("\"media_quota_mb\": 512"));
        assert!(exported.contains("vault.exe"));
        assert!(exported.contains("Standup"));

        // Invalid JSON (bad placeholder {{UPPER}}) is rejected atomically without mutating state (`NEG-19`).
        let bad_pack = r#"{
            "schema_version": 1,
            "locale": "en",
            "media_quota_mb": 128,
            "custom_blacklist": ["newapp.exe"],
            "templates": [{"title": "Broken", "body": "Bad {{UPPER}}"}]
        }"#;
        assert!(matches!(
            store.import_config_pack_json(bad_pack, 2_000),
            Err(TemplateStoreError::InvalidInput)
        ));
        assert_eq!(store.get_locale().expect("locale unchanged"), "id");
        assert_eq!(store.get_media_quota_mb().expect("quota unchanged"), 512);

        // Import exported pack into a fresh DB restores settings, blacklist, and templates cleanly.
        let tmp2 = TempDb::new("config-pack-import");
        let mut store2 = Store::open(&tmp2.0).expect("open 2");
        let rep = store2
            .import_config_pack_json(&exported, 3_000)
            .expect("import");
        assert_eq!(rep.templates_imported, 1);
        assert_eq!(rep.blacklist_imported, 1);
        assert_eq!(store2.get_locale().expect("locale"), "id");
        assert_eq!(store2.get_media_quota_mb().expect("quota"), 512);
        assert_eq!(
            store2.get_custom_blacklist().expect("bl"),
            vec!["vault.exe"]
        );
        assert_eq!(store2.list_templates(None, 10).expect("tpls").len(), 1);
    }

    #[test]
    fn secure_delete_pragma_is_enabled() {
        let tmp = TempDb::new("secure-delete");
        let store = Store::open(&tmp.0).expect("open");
        let mode: i64 = store
            .conn
            .query_row("PRAGMA secure_delete", [], |r| r.get(0))
            .expect("pragma");
        assert_eq!(mode, 1);
    }

    #[test]
    fn fuzzy_search_reranks_and_matches_typos() {
        let tmp = TempDb::new("fuzzy-search");
        let mut store = Store::open(&tmp.0).expect("open");
        store
            .capture(CaptureInput {
                kind: ClipKind::Text,
                complete: true,
                body: "Invoice #402 - Tokopedia",
                formats: &[FormatPart {
                    tag: "CF_UNICODETEXT",
                    bytes: b"Invoice #402 - Tokopedia",
                }],
                source_app: Some("chrome.exe"),
                captured_ms: 1_000,
                is_sensitive: false,
            })
            .expect("cap1");
        store
            .capture(CaptureInput {
                kind: ClipKind::Text,
                complete: true,
                body: "Clipvaz clipboard manager",
                formats: &[FormatPart {
                    tag: "CF_UNICODETEXT",
                    bytes: b"Clipvaz clipboard manager",
                }],
                source_app: Some("code.exe"),
                captured_ms: 2_000,
                is_sensitive: false,
            })
            .expect("cap2");

        // 1-edit typo should match via bounded fuzzy fallback
        let typo_hits = store
            .search(&SearchQuery {
                text: "invoce",
                limit: 10,
                ..Default::default()
            })
            .expect("typo search");
        assert_eq!(typo_hits.len(), 1);
        assert!(typo_hits[0].preview.contains("Invoice #402"));

        // Subsequence match
        let sub_hits = store
            .search(&SearchQuery {
                text: "clpvz",
                limit: 10,
                ..Default::default()
            })
            .expect("subseq search");
        assert_eq!(sub_hits.len(), 1);
        assert!(sub_hits[0].preview.contains("Clipvaz"));
    }

    #[test]
    fn pin_ttl_expires_without_deleting_and_retention_limits_persist() {
        let tmp = TempDb::new("pin-ttl-retention");
        let mut store = Store::open(&tmp.0).expect("open");
        let cap = store
            .capture(CaptureInput {
                kind: ClipKind::Text,
                complete: true,
                body: "Temporary pinned tracking code",
                formats: &[FormatPart {
                    tag: "CF_UNICODETEXT",
                    bytes: b"Temporary pinned tracking code",
                }],
                source_app: None,
                captured_ms: 1_000,
                is_sensitive: false,
            })
            .expect("cap");
        assert!(
            store
                .set_pinned_with_ttl(cap.clip_id, true, Some(5_000))
                .expect("pin ttl")
        );
        // Before expiry: still pinned
        assert_eq!(store.expire_due_pins(4_999).expect("before"), 0);
        // After expiry: unpinned cleanly, clip still exists
        assert_eq!(store.expire_due_pins(5_000).expect("after"), 1);
        assert!(store.get_clip_body(cap.clip_id).expect("body").is_some());

        // Retention limits roundtrip
        let (items, days) = store.set_retention_limits(2_000, 90).expect("set limits");
        assert_eq!((items, days), (2_000, 90));
        assert_eq!(
            store.get_retention_limits().expect("get limits"),
            (2_000, 90)
        );
    }

    #[test]
    fn source_title_persists_and_note_alias_boosts_search_rank() {
        let tmp = TempDb::new("source-title-note-boost");
        let mut store = Store::open(&tmp.0).expect("open");
        let older = store
            .capture(CaptureInput {
                kind: ClipKind::Text,
                complete: true,
                body: "1234567890",
                formats: &[FormatPart {
                    tag: "CF_UNICODETEXT",
                    bytes: b"1234567890",
                }],
                source_app: Some("chrome.exe"),
                captured_ms: 1_000,
                is_sensitive: false,
            })
            .expect("cap older");
        store
            .set_latest_occurrence_source_title(older.clip_id, "Invoice #402")
            .expect("set source_title");
        store
            .set_clip_note(older.clip_id, "bca transfer")
            .expect("set note");

        let _newer = store
            .capture(CaptureInput {
                kind: ClipKind::Text,
                complete: true,
                body: "random text mentioning bca later",
                formats: &[FormatPart {
                    tag: "CF_UNICODETEXT",
                    bytes: b"random text mentioning bca later",
                }],
                source_app: Some("notepad.exe"),
                captured_ms: 2_000,
                is_sensitive: false,
            })
            .expect("cap newer");

        let hits = store
            .search(&SearchQuery {
                text: "bca",
                limit: 10,
                ..Default::default()
            })
            .expect("search bca");
        assert!(hits.len() >= 2);
        // Note prefix boost lifts `older` above `newer`.
        assert_eq!(hits[0].id, older.clip_id);
        assert_eq!(hits[0].note.as_deref(), Some("bca transfer"));
        assert_eq!(hits[0].source_title.as_deref(), Some("Invoice #402"));

        // Searching by source_title also locates the clip.
        let title_hits = store
            .search(&SearchQuery {
                text: "Invoice #402",
                limit: 10,
                ..Default::default()
            })
            .expect("search title");
        assert!(title_hits.iter().any(|h| h.id == older.clip_id));

        // Source title setting persists.
        assert!(store.get_capture_source_title_enabled().expect("get"));
        store.set_capture_source_title_enabled(false).expect("set");
        assert!(!store.get_capture_source_title_enabled().expect("get2"));
    }

    #[test]
    fn per_type_retention_prunes_media_before_text() {
        let tmp = TempDb::new("per-type-retention");
        let mut store = Store::open(&tmp.0).expect("open");
        let day = 86_400_000i64;
        let now = 200 * day;

        let text_clip = store
            .capture(CaptureInput {
                kind: ClipKind::Text,
                complete: true,
                body: "keep this 15 day old text",
                formats: &[FormatPart {
                    tag: "CF_UNICODETEXT",
                    bytes: b"keep this 15 day old text",
                }],
                source_app: None,
                captured_ms: now - 15 * day,
                is_sensitive: false,
            })
            .expect("text cap");
        let media_clip = store
            .capture(CaptureInput {
                kind: ClipKind::FileList,
                complete: true,
                body: r"C:\tmp\old.png",
                formats: &[FormatPart {
                    tag: "CF_HDROP",
                    bytes: br"C:\tmp\old.png",
                }],
                source_app: None,
                captured_ms: now - 15 * day,
                is_sensitive: false,
            })
            .expect("media cap");
        let pinned_media = store
            .capture(CaptureInput {
                kind: ClipKind::FileList,
                complete: true,
                body: r"C:\tmp\pinned.png",
                formats: &[FormatPart {
                    tag: "CF_HDROP",
                    bytes: br"C:\tmp\pinned.png",
                }],
                source_app: None,
                captured_ms: now - 15 * day,
                is_sensitive: false,
            })
            .expect("pinned media cap");
        store.set_pinned(pinned_media.clip_id, true).expect("pin");

        store.set_retention_policy(180, 7, 10_000).expect("policy");
        let rep = store.prune_for_retention(now).expect("prune");
        assert_eq!(rep.removed_clips, 1);
        assert!(store.get_clip_body(text_clip.clip_id).expect("t").is_some());
        assert!(
            store
                .get_clip_body(media_clip.clip_id)
                .expect("m")
                .is_none()
        );
        assert!(
            store
                .get_clip_body(pinned_media.clip_id)
                .expect("pm")
                .is_some()
        );

        let freed = store.vacuum_and_checkpoint().expect("vacuum");
        assert!(freed < 100 * 1024 * 1024);
    }

    #[test]
    fn v10_to_v11_migration_preserves_clips_bodies_html_and_fts() {
        let tmp = TempDb::new("migrate_v10_v11");
        {
            let conn = Connection::open(&tmp.0).expect("open legacy");
            conn.execute_batch(
                "CREATE TABLE schema_meta (id INTEGER PRIMARY KEY CHECK (id = 1), version INTEGER NOT NULL);
                 INSERT INTO schema_meta(id, version) VALUES(1, 10);
                 CREATE TABLE clips (
                     id INTEGER PRIMARY KEY,
                     kind TEXT NOT NULL,
                     content_hash BLOB NOT NULL UNIQUE,
                     preview TEXT NOT NULL,
                     body TEXT NOT NULL,
                     html_body TEXT,
                     pinned INTEGER NOT NULL DEFAULT 0,
                     use_count INTEGER NOT NULL DEFAULT 1,
                     latest_ms INTEGER NOT NULL,
                     last_counted_ms INTEGER NOT NULL,
                     created_ms INTEGER NOT NULL,
                     is_sensitive INTEGER NOT NULL DEFAULT 0,
                     note TEXT NOT NULL DEFAULT ''
                 );
                 CREATE TABLE clip_formats (clip_id INTEGER NOT NULL REFERENCES clips(id) ON DELETE CASCADE, format_tag TEXT NOT NULL, byte_len INTEGER NOT NULL, PRIMARY KEY (clip_id, format_tag));
                 CREATE TABLE clip_occurrences (id INTEGER PRIMARY KEY, clip_id INTEGER NOT NULL REFERENCES clips(id) ON DELETE CASCADE, source_app TEXT, captured_ms INTEGER NOT NULL, source_ref TEXT, source_title TEXT);
                 CREATE TABLE media_blobs (hash BLOB PRIMARY KEY, rel_path TEXT NOT NULL, byte_len INTEGER NOT NULL, mime TEXT NOT NULL, created_ms INTEGER NOT NULL);
                 CREATE TABLE clip_media (clip_id INTEGER NOT NULL REFERENCES clips(id) ON DELETE CASCADE, media_hash BLOB NOT NULL REFERENCES media_blobs(hash), PRIMARY KEY (clip_id, media_hash));
                 CREATE TABLE app_state (key TEXT PRIMARY KEY, value TEXT NOT NULL);
                 CREATE TABLE sessions (id INTEGER PRIMARY KEY, name TEXT NOT NULL UNIQUE, created_ms INTEGER NOT NULL, updated_ms INTEGER NOT NULL, last_viewed_clip_id INTEGER);
                 CREATE TABLE session_clips (session_id INTEGER NOT NULL REFERENCES sessions(id) ON DELETE CASCADE, clip_id INTEGER NOT NULL REFERENCES clips(id) ON DELETE CASCADE, ordinal INTEGER NOT NULL, PRIMARY KEY (session_id, clip_id));
                 CREATE TABLE clip_format_blobs (clip_id INTEGER NOT NULL REFERENCES clips(id) ON DELETE CASCADE, format_tag TEXT NOT NULL, payload BLOB NOT NULL, PRIMARY KEY (clip_id, format_tag));
                 CREATE TABLE templates (id INTEGER PRIMARY KEY AUTOINCREMENT, title TEXT NOT NULL, shortcut TEXT NOT NULL DEFAULT '', version INTEGER NOT NULL DEFAULT 1 CHECK (version > 0), category TEXT NOT NULL DEFAULT '', tags TEXT NOT NULL DEFAULT '', body TEXT NOT NULL, updated_ms INTEGER NOT NULL, target_apps TEXT NOT NULL DEFAULT '');
                 CREATE VIRTUAL TABLE clips_fts USING fts5(body, content='clips', content_rowid='id', tokenize='trigram');
                 INSERT INTO clips(id, kind, content_hash, preview, body, html_body, pinned, use_count, latest_ms, last_counted_ms, created_ms, is_sensitive, note)
                 VALUES(1, 'rich_text', X'01020304', 'hello legacy', 'hello legacy world needle-mig', '<b>hello</b>', 1, 3, 5000, 5000, 5000, 0, 'alias-mig');
                 INSERT INTO clip_occurrences(id, clip_id, source_app, captured_ms, source_title)
                 VALUES(1, 1, 'code.exe', 5000, 'main.rs');
                 INSERT INTO sessions(id, name, created_ms, updated_ms, last_viewed_clip_id)
                 VALUES(1, 'legacy-sess', 5000, 5000, 1);
                 INSERT INTO session_clips(session_id, clip_id, ordinal)
                 VALUES(1, 1, 0);"
            ).expect("seed v10");
        }

        let mut store = Store::open(&tmp.0).expect("open upgraded");
        let body = store
            .get_clip_body(ClipId(1))
            .expect("body")
            .expect("exists");
        assert_eq!(body.0, "hello legacy world needle-mig");
        let hits = store
            .search(&SearchQuery {
                text: "needle-mig",
                limit: 10,
                ..Default::default()
            })
            .expect("fts after mig");
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].note.as_deref(), Some("alias-mig"));

        // Verify v12 migration preserved session + membership and enforces AUTOINCREMENT (`P2-09`/`NEG-48`).
        let s_list = store.list_sessions().expect("list sessions after v12");
        assert_eq!(s_list.len(), 1);
        assert_eq!(s_list[0].id, 1);
        assert_eq!(s_list[0].clip_count, 1);
        assert_eq!(s_list[0].last_viewed_clip_id, Some(1));
        assert!(store.delete_session(1).expect("delete legacy session"));
        let recreated = store
            .save_session("legacy-sess", &[1], 6000)
            .expect("recreate same-name session");
        assert!(
            recreated.id > 1,
            "expected AUTOINCREMENT session id > 1, got {}",
            recreated.id
        );
        assert_eq!(recreated.last_viewed_clip_id, None);
        assert!(store.list_recent_cursor(10, None).expect("cursor").0.len() == 1);
        assert!(tmp.0.with_extension("v10.bak").exists());
        let _ = fs::remove_file(tmp.0.with_extension("v10.bak"));
    }

    #[test]
    fn v12_to_v13_migration_adds_nullable_semantic_hint_and_preserves_rows() {
        let tmp = TempDb::new("migrate_v12_v13");
        {
            let conn = Connection::open(&tmp.0).expect("open v12");
            conn.execute_batch(
                "CREATE TABLE schema_meta (id INTEGER PRIMARY KEY CHECK (id = 1), version INTEGER NOT NULL);
                 INSERT INTO schema_meta(id, version) VALUES(1, 12);
                 CREATE TABLE clips (
                     id INTEGER PRIMARY KEY,
                     kind TEXT NOT NULL,
                     content_hash BLOB NOT NULL UNIQUE,
                     preview TEXT NOT NULL,
                     pinned INTEGER NOT NULL DEFAULT 0,
                     pin_expires_ms INTEGER,
                     use_count INTEGER NOT NULL DEFAULT 1,
                     latest_ms INTEGER NOT NULL,
                     last_counted_ms INTEGER NOT NULL,
                     created_ms INTEGER NOT NULL,
                     is_sensitive INTEGER NOT NULL DEFAULT 0,
                     note TEXT NOT NULL DEFAULT ''
                 );
                 CREATE TABLE clip_bodies (clip_id INTEGER PRIMARY KEY REFERENCES clips(id) ON DELETE CASCADE, body TEXT NOT NULL, html_body TEXT);
                 CREATE TABLE clip_formats (clip_id INTEGER NOT NULL REFERENCES clips(id) ON DELETE CASCADE, format_tag TEXT NOT NULL, byte_len INTEGER NOT NULL, PRIMARY KEY (clip_id, format_tag));
                 CREATE TABLE clip_occurrences (id INTEGER PRIMARY KEY, clip_id INTEGER NOT NULL REFERENCES clips(id) ON DELETE CASCADE, source_app TEXT, captured_ms INTEGER NOT NULL, source_ref TEXT, source_title TEXT);
                 CREATE TABLE media_blobs (hash BLOB PRIMARY KEY, rel_path TEXT NOT NULL, byte_len INTEGER NOT NULL, mime TEXT NOT NULL, created_ms INTEGER NOT NULL);
                 CREATE TABLE clip_media (clip_id INTEGER NOT NULL REFERENCES clips(id) ON DELETE CASCADE, media_hash BLOB NOT NULL REFERENCES media_blobs(hash), PRIMARY KEY (clip_id, media_hash));
                 CREATE TABLE app_state (key TEXT PRIMARY KEY, value TEXT NOT NULL);
                 CREATE TABLE sessions (id INTEGER PRIMARY KEY AUTOINCREMENT, name TEXT NOT NULL UNIQUE, created_ms INTEGER NOT NULL, updated_ms INTEGER NOT NULL, last_viewed_clip_id INTEGER);
                 CREATE TABLE session_clips (session_id INTEGER NOT NULL REFERENCES sessions(id) ON DELETE CASCADE, clip_id INTEGER NOT NULL REFERENCES clips(id) ON DELETE CASCADE, ordinal INTEGER NOT NULL, PRIMARY KEY (session_id, clip_id));
                 CREATE TABLE clip_format_blobs (clip_id INTEGER NOT NULL REFERENCES clips(id) ON DELETE CASCADE, format_tag TEXT NOT NULL, payload BLOB NOT NULL, PRIMARY KEY (clip_id, format_tag));
                 CREATE TABLE templates (id INTEGER PRIMARY KEY AUTOINCREMENT, title TEXT NOT NULL, shortcut TEXT NOT NULL DEFAULT '', version INTEGER NOT NULL DEFAULT 1 CHECK (version > 0), category TEXT NOT NULL DEFAULT '', tags TEXT NOT NULL DEFAULT '', body TEXT NOT NULL, updated_ms INTEGER NOT NULL, target_apps TEXT NOT NULL DEFAULT '');
                 CREATE VIRTUAL TABLE clips_fts USING fts5(body, content='clip_bodies', content_rowid='clip_id', tokenize='trigram');
                 INSERT INTO clips(id, kind, content_hash, preview, pinned, use_count, latest_ms, last_counted_ms, created_ms, is_sensitive, note)
                 VALUES(1, 'text', X'AA01', 'legacy plain', 0, 1, 1000, 1000, 1000, 0, '');
                 INSERT INTO clip_bodies(clip_id, body, html_body) VALUES(1, 'legacy plain', NULL);"
            ).expect("seed v12");
        }

        let mut store = Store::open(&tmp.0).expect("open upgraded v13");
        let rows = store.list_recent_cursor(10, None).expect("list legacy").0;
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].semantic_hint, None);

        let items = vec!["\"abcdefghij\""; 20].join(",");
        let long_json = format!("{{\"items\":[{items}],\"ok\":true}}");
        let json_out = capture_text(&mut store, &long_json, Some("code.exe"), 2000).expect("json");
        let rows = store.list_recent_cursor(10, None).expect("list json").0;
        let json_row = rows
            .iter()
            .find(|r| r.id == json_out.clip_id)
            .expect("json row");
        assert!(json_row.preview.chars().count() <= MAX_PREVIEW_CHARS);
        assert_eq!(json_row.semantic_hint.as_deref(), Some("|JSON"));

        let oversized =
            "z".repeat((clipvaz_core::type_registry::MAX_AUTO_SNIFF_BYTES as usize) + 8);
        let big_out = capture_text(&mut store, &oversized, Some("notepad.exe"), 3000).expect("big");
        let rows = store.list_recent_cursor(10, None).expect("list big").0;
        let big_row = rows
            .iter()
            .find(|r| r.id == big_out.clip_id)
            .expect("big row");
        assert_eq!(big_row.semantic_hint.as_deref(), Some("o|Oversized"));

        assert!(
            store
                .update_clip_body(
                    json_out.clip_id,
                    "pub fn add(a: i32, b: i32) -> i32 { a + b }"
                )
                .expect("update body")
        );
        let rows = store.list_recent_cursor(10, None).expect("list updated").0;
        let upd_row = rows
            .iter()
            .find(|r| r.id == json_out.clip_id)
            .expect("upd row");
        assert_eq!(upd_row.semantic_hint.as_deref(), Some("c|Rust"));

        // Sensitive dedup escalation clears semantic_hint to None.
        let esc_body = "export function token() { return 1; }";
        let esc_out = capture_text(&mut store, esc_body, Some("code.exe"), 3500).expect("esc");
        let rows = store.list_recent_cursor(10, None).expect("list esc").0;
        let esc_row = rows
            .iter()
            .find(|r| r.id == esc_out.clip_id)
            .expect("esc row");
        assert!(esc_row.semantic_hint.is_some());
        let formats = [FormatPart {
            tag: "CF_UNICODETEXT",
            bytes: esc_body.as_bytes(),
        }];
        let dedup = store
            .capture(CaptureInput {
                kind: ClipKind::Text,
                complete: true,
                body: esc_body,
                formats: &formats,
                source_app: Some("keepass.exe"),
                captured_ms: 4000,
                is_sensitive: true,
            })
            .expect("sensitive dedup");
        assert!(dedup.deduplicated);
        assert_eq!(dedup.clip_id, esc_out.clip_id);
        let rows = store.list_recent_cursor(10, None).expect("list sens").0;
        let sens_row = rows
            .iter()
            .find(|r| r.id == esc_out.clip_id)
            .expect("sens row");
        assert!(sens_row.is_sensitive);
        assert_eq!(sens_row.semantic_hint, None);

        let _ = fs::remove_file(tmp.0.with_extension("v12.bak"));
    }

    #[test]
    fn ocr_search_indexes_image_rejects_sensitive_and_deleted_clip_neg37() {
        let tmp = TempDb::new("ocr-fts-neg37");
        let mut store = Store::open(&tmp.0).expect("open");

        let pixels = vec![0x44u8; 32 * 32 * 4];
        let dib = clipvaz_core::image_dib::build_dib_32bpp(32, 32, &pixels);
        let preview = clipvaz_core::image_dib::format_image_preview(32, 32, dib.len());
        let img = store
            .commit_image_clip(&dib, &preview, Some("snipping.exe"), 1_000, false)
            .expect("commit image");

        // Index OCR text into FTS5 (`AC-16.2`) without overwriting image dimension preview.
        assert!(
            store
                .index_clip_ocr_text(img.clip_id, "Invoice INV-2026-9988 Total Rp 450.000")
                .expect("index ocr")
        );
        // Active media blob stays protected while reader/indexing finishes.
        let rep = store
            .reconcile_media(&HashSet::new())
            .expect("reconcile keeps active blob");
        assert_eq!(rep.removed_orphans, 0);

        let hits = store
            .search(&SearchQuery {
                text: "INV-2026-9988",
                limit: 10,
                ..Default::default()
            })
            .expect("search ocr image");
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].id, img.clip_id);
        assert_eq!(hits[0].kind, ClipKind::Image);
        assert_eq!(hits[0].preview, preview);

        // Idempotent repeat returns false.
        assert!(
            !store
                .index_clip_ocr_text(img.clip_id, "Invoice INV-2026-9988 Total Rp 450.000")
                .expect("idempotent ocr")
        );

        // Sensitive image refuses OCR FTS5 indexing (`NEG-08`).
        let pixels2 = vec![0x88u8; 32 * 32 * 4];
        let dib2 = clipvaz_core::image_dib::build_dib_32bpp(32, 32, &pixels2);
        let sens = store
            .commit_image_clip(&dib2, &preview, Some("keepass.exe"), 2_000, true)
            .expect("commit sens image");
        assert!(
            !store
                .index_clip_ocr_text(sens.clip_id, "sk-live-secret-ocr")
                .expect("reject sensitive ocr")
        );

        // Stale OCR write after clip delete MUST NOT resurrect or leak into FTS5 (`NEG-37`).
        assert!(store.delete_clip(img.clip_id).expect("delete img"));
        assert!(
            !store
                .index_clip_ocr_text(img.clip_id, "stale-late-ocr-needle")
                .expect("reject deleted ocr")
        );
        let ghost = store
            .search(&SearchQuery {
                text: "stale-late-ocr-needle",
                limit: 10,
                ..Default::default()
            })
            .expect("search after delete");
        assert!(ghost.is_empty());
    }

    #[test]
    fn reclassify_sensitive_history_masks_purges_fts_and_blocks_neg46_leak() {
        let tmp = TempDb::new("p401-reclassify-neg46");
        let mut store = Store::open(&tmp.0).expect("open");

        let fake_key = "sk-proj-1234567890abcdefghijklmnop";
        // Simulate legacy unexamined secret stored before sensitive detector was active.
        let secret_id = {
            let conn = Connection::open(&tmp.0).expect("seed conn");
            let hash = blake3::hash(fake_key.as_bytes());
            conn.execute(
                "INSERT INTO clips(kind, content_hash, preview, pinned, use_count, latest_ms, last_counted_ms, created_ms, is_sensitive)
                 VALUES('text', ?1, ?2, 0, 1, 1000, 1000, 1000, 0)",
                params![hash.as_bytes().as_slice(), fake_key],
            )
            .expect("insert legacy secret");
            let id = conn.last_insert_rowid();
            conn.execute(
                "INSERT INTO clip_bodies(clip_id, body, html_body) VALUES(?1, ?2, NULL)",
                params![id, fake_key],
            )
            .expect("insert body");
            conn.execute(
                "INSERT INTO clips_fts(rowid, body) VALUES(?1, ?2)",
                params![id, fake_key],
            )
            .expect("insert fts");
            id as u64
        };
        let safe_in = CaptureInput {
            kind: ClipKind::Text,
            body: "ordinary meeting notes",
            source_app: Some("notepad.exe"),
            captured_ms: 2_000,
            is_sensitive: false,
            complete: true,
            formats: &[],
        };
        let safe = store.capture(safe_in).expect("safe capture");
        let sess = store
            .save_session("mix", &[secret_id, safe.clip_id.0], 2_500)
            .expect("save session");
        assert_eq!(sess.clip_count, 2);

        let count = store
            .reclassify_sensitive_history(100)
            .expect("reclassify sensitive");
        assert_eq!(count, 1);

        // Secret purged from FTS5, masked in preview, and removed from saved session (`AC-23.9`).
        assert!(
            store
                .search(&SearchQuery {
                    text: "abcdefghijklmnop",
                    limit: 10,
                    ..Default::default()
                })
                .expect("search after reclassify")
                .is_empty()
        );
        let sess_clips = store
            .get_session_clips(sess.id, 10)
            .expect("session clips after reclassify");
        assert_eq!(sess_clips.len(), 1);
        assert_eq!(sess_clips[0].id, safe.clip_id);

        // `NEG-46`: rebuilding FTS5 never resurrects the quarantined secret.
        store.rebuild_fts().expect("rebuild fts");
        assert!(
            store
                .search(&SearchQuery {
                    text: "abcdefghijklmnop",
                    limit: 10,
                    ..Default::default()
                })
                .expect("search after rebuild")
                .is_empty()
        );
        assert_eq!(
            store
                .search(&SearchQuery {
                    text: "ordinary meeting",
                    limit: 10,
                    ..Default::default()
                })
                .expect("safe clip still searchable")
                .len(),
            1
        );
    }

    #[test]
    fn stress_20k_keyset_pagination_and_fts_sanitizer() {
        let tmp = TempDb::new("stress20k");
        let mut store = Store::open(&tmp.0).expect("open");
        {
            let tx = store
                .conn
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .expect("tx");
            for i in 0..20_000i64 {
                let body = if i % 400 == 0 {
                    format!("Stress C++ foo-bar needle20k-{i} http://example.com?x=1")
                } else {
                    format!("Synthetic line item #{i} for scale benchmark")
                };
                let hash = *blake3::hash(body.as_bytes()).as_bytes();
                let preview =
                    clipvaz_core::fts_sanitize::truncate_utf8_chars(&body, MAX_PREVIEW_CHARS);
                tx.execute(
                    "INSERT INTO clips(kind, content_hash, preview, pinned, use_count, latest_ms, last_counted_ms, created_ms, is_sensitive)
                     VALUES('text', ?1, ?2, ?3, 1, ?4, ?4, ?4, 0)",
                    params![
                        hash.as_slice(),
                        preview,
                        i64::from(i % 500 == 0),
                        1_700_000_000_000i64 + i * 10,
                    ],
                )
                .expect("insert clip");
                let id = tx.last_insert_rowid();
                tx.execute(
                    "INSERT INTO clip_bodies(clip_id, body, html_body) VALUES(?1, ?2, NULL)",
                    params![id, body],
                )
                .expect("insert body");
                tx.execute(
                    "INSERT INTO clips_fts(rowid, body) VALUES(?1, ?2)",
                    params![id, body],
                )
                .expect("insert fts");
            }
            tx.commit().expect("commit 20k");
        }

        let t0 = std::time::Instant::now();
        let (page1, has_more1) = store.list_recent_cursor(100, None).expect("page 1");
        let p1_ms = t0.elapsed().as_secs_f64() * 1000.0;
        assert_eq!(page1.len(), 100);
        assert!(has_more1);

        // Advance cursor to page 100 (row 9,900..10,000).
        let mut cursor = page1.last().map(|r| (r.latest_ms, r.id.0));
        let mut page100_ms = 0.0;
        for step in 2..=100 {
            let ts = std::time::Instant::now();
            let (rows, _) = store.list_recent_cursor(100, cursor).expect("cursor page");
            if step == 100 {
                page100_ms = ts.elapsed().as_secs_f64() * 1000.0;
            }
            assert_eq!(rows.len(), 100);
            cursor = rows.last().map(|r| (r.latest_ms, r.id.0));
        }

        let t_off = std::time::Instant::now();
        let (off_page, _) = store.list_recent_paged(100, 9900).expect("offset page 100");
        let off100_ms = t_off.elapsed().as_secs_f64() * 1000.0;
        assert_eq!(off_page.len(), 100);

        let t_fts = std::time::Instant::now();
        let hits = store
            .search(&SearchQuery {
                text: "needle20k-",
                limit: 50,
                ..Default::default()
            })
            .expect("fts 20k");
        let fts_ms = t_fts.elapsed().as_secs_f64() * 1000.0;
        assert!(!hits.is_empty());

        for nasty in ["C++", "foo-bar", "\"unclosed", "a:b", "AND OR NOT", "👨‍👩‍👧‍👦"]
        {
            let _ = store
                .search(&SearchQuery {
                    text: nasty,
                    limit: 10,
                    ..Default::default()
                })
                .expect("sanitizer must never error");
        }

        eprintln!(
            "BENCH_20K: page1={p1_ms:.2}ms cursor_p100={page100_ms:.2}ms offset_p100={off100_ms:.2}ms fts={fts_ms:.2}ms hits={}",
            hits.len()
        );
        store.trim_memory();
    }

    #[test]
    fn onboarding_samples_seed_and_clear_only_samples() {
        let tmp = TempDb::new("onboarding_samples");
        let mut store = Store::open(&tmp.0).expect("open");
        let real =
            capture_text(&mut store, "keep my real clip", Some("code.exe"), 1_000).expect("real");
        let ids = store.seed_onboarding_samples(2_000).expect("seed");
        assert_eq!(ids.len(), 3);
        let removed = store.clear_onboarding_samples().expect("clear");
        assert_eq!(removed, 3);
        assert!(
            store
                .get_clip_body(real.clip_id)
                .expect("real body")
                .is_some()
        );
        for id in ids {
            assert!(store.get_clip_body(ClipId(id)).expect("gone").is_none());
        }
    }

    #[test]
    fn v1_to_v11_migration_creates_all_intermediate_tables_and_columns() {
        let tmp = TempDb::new("migrate_v1_v11");
        {
            let conn = Connection::open(&tmp.0).expect("open v1");
            conn.execute_batch(
                "CREATE TABLE schema_meta (id INTEGER PRIMARY KEY CHECK (id = 1), version INTEGER NOT NULL);
                 INSERT INTO schema_meta(id, version) VALUES(1, 1);
                 CREATE TABLE clips (
                     id INTEGER PRIMARY KEY,
                     kind TEXT NOT NULL,
                     content_hash BLOB NOT NULL UNIQUE,
                     preview TEXT NOT NULL,
                     body TEXT NOT NULL,
                     pinned INTEGER NOT NULL DEFAULT 0,
                     use_count INTEGER NOT NULL DEFAULT 1,
                     latest_ms INTEGER NOT NULL,
                     last_counted_ms INTEGER NOT NULL,
                     created_ms INTEGER NOT NULL,
                     is_sensitive INTEGER NOT NULL DEFAULT 0
                 );
                 CREATE TABLE clip_formats (clip_id INTEGER NOT NULL REFERENCES clips(id) ON DELETE CASCADE, format_tag TEXT NOT NULL, byte_len INTEGER NOT NULL, PRIMARY KEY (clip_id, format_tag));
                 CREATE TABLE clip_occurrences (id INTEGER PRIMARY KEY, clip_id INTEGER NOT NULL REFERENCES clips(id) ON DELETE CASCADE, source_app TEXT, captured_ms INTEGER NOT NULL);
                 CREATE VIRTUAL TABLE clips_fts USING fts5(body, content='clips', content_rowid='id', tokenize='trigram');
                 INSERT INTO clips(id, kind, content_hash, preview, body, pinned, use_count, latest_ms, last_counted_ms, created_ms, is_sensitive)
                 VALUES(1, 'text', X'01020305', 'v1 clip', 'v1 legacy clip body', 0, 1, 1000, 1000, 1000, 0);
                 INSERT INTO clip_occurrences(id, clip_id, source_app, captured_ms) VALUES(1, 1, 'notepad.exe', 1000);",
            )
            .expect("seed v1");
        }
        let store = Store::open(&tmp.0).expect("open upgraded from v1");
        assert_eq!(
            store
                .get_clip_body(ClipId(1))
                .expect("body")
                .map(|(b, _)| b)
                .as_deref(),
            Some("v1 legacy clip body")
        );
        let conn = store.conn_ref();
        assert!(column_exists(conn, "templates", "target_apps").expect("templates.target_apps"));
        assert!(
            column_exists(conn, "clip_occurrences", "source_ref")
                .expect("clip_occurrences.source_ref")
        );
        assert!(
            column_exists(conn, "clip_occurrences", "source_title")
                .expect("clip_occurrences.source_title")
        );
        assert!(
            column_exists(conn, "sessions", "last_viewed_clip_id")
                .expect("sessions.last_viewed_clip_id")
        );
        let has_latest_idx: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type='index' AND name='idx_clip_occurrences_latest'",
                [],
                |r| r.get(0),
            )
            .expect("idx check");
        assert_eq!(has_latest_idx, 1);
    }

    #[test]
    fn defaults_and_unlimited_retention_never_prune_text() {
        let tmp = TempDb::new("defaults_unlimited");
        let mut store = Store::open(&tmp.0).expect("open store");
        assert_eq!(store.get_hotkey_preset().expect("default preset"), "win_v");
        assert!(!store.get_autostart_initialized().expect("init false"));
        store.set_autostart_initialized().expect("set init");
        assert!(store.get_autostart_initialized().expect("init true"));

        let now_ms = 1_800_000_000_000i64;
        let very_old_ms = now_ms - 4000i64 * 86_400_000;
        let _ = store
            .capture(CaptureInput {
                kind: ClipKind::Text,
                complete: true,
                body: "ancient text kept forever",
                formats: &[FormatPart {
                    tag: "CF_UNICODETEXT",
                    bytes: b"ancient text kept forever",
                }],
                source_app: Some("notepad.exe"),
                captured_ms: very_old_ms,
                is_sensitive: false,
            })
            .expect("capture ancient clip");
        let (td, md, mi) = store.set_retention_policy(0, 30, 0).expect("set unlimited");
        assert_eq!((td, md, mi), (0, 30, 0));
        let report = store.prune_for_retention(now_ms).expect("prune");
        assert_eq!(report.removed_clips, 0);
    }
}
