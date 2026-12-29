//! Lightweight Workspaces (Context Profiles) & Presentation / Clean Mode persistence
//! inside the single existing SQLite database (`WAL` + `FTS5`, zero extra DB files).

use std::collections::HashSet;

use clipvaz_core::ClipId;
use clipvaz_core::workspace::{
    DEFAULT_WORKSPACE_ID, DEFAULT_WORKSPACE_NAME, MAX_WORKSPACES, WorkspaceAccent,
    slugify_workspace_id, validate_workspace_name,
};
use clipvaz_protocol::{WirePresentationState, WireWorkspaceDto};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};

use crate::storage::{StorageError, Store};

const KEY_ACTIVE_WS: &str = "active_workspace_id";
const KEY_PRESENT_STARTED_MS: &str = "presentation_started_ms";
const KEY_PRESENT_ALLOW_PINS: &str = "presentation_allow_pins";

/// Errors returned by workspace mutations (mapped cleanly to `WireErrorCode`).
#[derive(Debug)]
pub enum WorkspaceError {
    InvalidInput,
    LimitReached,
    CannotDeleteDefault,
    NotFound,
    Conflict,
    Storage(StorageError),
}

impl From<StorageError> for WorkspaceError {
    fn from(e: StorageError) -> Self {
        Self::Storage(e)
    }
}

impl From<rusqlite::Error> for WorkspaceError {
    fn from(e: rusqlite::Error) -> Self {
        Self::Storage(StorageError::from(e))
    }
}

/// Returns `true` when `clips` has the composite `UNIQUE(content_hash, workspace_id)` index.
fn clips_has_scoped_unique(conn: &Connection) -> Result<bool, StorageError> {
    let mut stmt = conn.prepare("PRAGMA index_list('clips')")?;
    let indexes: Vec<(String, i64)> = stmt
        .query_map([], |r| Ok((r.get(1)?, r.get(2)?)))?
        .collect::<Result<_, _>>()?;
    for (name, unique) in indexes {
        if unique == 0 {
            continue;
        }
        let mut info = conn.prepare(&format!(
            "PRAGMA index_info('{}')",
            name.replace('\'', "''")
        ))?;
        let cols: Vec<String> = info
            .query_map([], |r| r.get(2))?
            .collect::<Result<_, _>>()?;
        if cols.len() == 2 && cols[0] == "content_hash" && cols[1] == "workspace_id" {
            return Ok(true);
        }
    }
    Ok(false)
}

fn table_has_column(conn: &Connection, table: &str, col: &str) -> Result<bool, StorageError> {
    let mut stmt = conn.prepare(&format!("PRAGMA table_info({table})"))?;
    let cols: Vec<String> = stmt
        .query_map([], |r| r.get(1))?
        .collect::<Result<_, _>>()?;
    Ok(cols.iter().any(|c| c == col))
}

/// Safely rebuilds `clips_fts` containing ONLY non-sensitive (`is_sensitive = 0`) non-empty bodies.
/// Unlike `INSERT INTO clips_fts(clips_fts) VALUES('rebuild')`, this NEVER indexes sensitive items!
pub(crate) fn rebuild_fts_non_sensitive(
    tx: &rusqlite::Transaction<'_>,
) -> Result<(), rusqlite::Error> {
    let has_clip_bodies: bool = tx
        .query_row(
            "SELECT COUNT(*) > 0 FROM sqlite_master WHERE type='table' AND name='clip_bodies'",
            [],
            |r| r.get(0),
        )
        .unwrap_or(false);
    tx.execute("INSERT INTO clips_fts(clips_fts) VALUES('delete-all')", [])?;
    if has_clip_bodies {
        tx.execute(
            "INSERT INTO clips_fts(rowid, body)
             SELECT cb.clip_id, cb.body
             FROM clip_bodies cb
             JOIN clips c ON c.id = cb.clip_id
             WHERE c.is_sensitive = 0 AND cb.body != ''",
            [],
        )?;
    } else {
        tx.execute(
            "INSERT INTO clips_fts(rowid, body)
             SELECT id, body
             FROM clips
             WHERE is_sensitive = 0 AND body != ''",
            [],
        )?;
    }
    Ok(())
}

/// Idempotently creates `workspaces`, rebuilds `clips` to replace table-level
/// `UNIQUE(content_hash)` with `UNIQUE(content_hash, workspace_id)` (preserving `pin_expires_ms`
/// and every existing row), and adds `workspace_id` + `is_global` to `templates`.
///
/// Safe to call on legacy `v10`, `v11`, or fresh databases.
pub fn ensure_workspace_schema(conn: &mut Connection, now_ms: i64) -> Result<(), StorageError> {
    let has_ws_table: bool = conn
        .query_row(
            "SELECT COUNT(*) > 0 FROM sqlite_master WHERE type='table' AND name='workspaces'",
            [],
            |r| r.get(0),
        )
        .unwrap_or(false);
    let clips_ok = has_ws_table
        && table_has_column(conn, "clips", "workspace_id")?
        && table_has_column(conn, "clips", "is_global")?
        && clips_has_scoped_unique(conn)?;
    let templates_ok = table_has_column(conn, "templates", "workspace_id")?
        && table_has_column(conn, "templates", "is_global")?;

    if clips_ok && templates_ok {
        return Ok(());
    }

    let has_note = table_has_column(conn, "clips", "note")?;
    let has_html = table_has_column(conn, "clips", "html_body")?;
    let has_pin_exp = table_has_column(conn, "clips", "pin_expires_ms")?;
    let has_semantic_hint = table_has_column(conn, "clips", "semantic_hint")?;

    // SQLite ignores `PRAGMA foreign_keys = OFF` inside a transaction — toggle OUTSIDE!
    conn.execute_batch("PRAGMA foreign_keys = OFF;")?;
    let res = (|| -> Result<(), StorageError> {
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute_batch(
            "CREATE TABLE IF NOT EXISTS workspaces (
                 id TEXT PRIMARY KEY,
                 name TEXT NOT NULL,
                 accent_color TEXT NOT NULL DEFAULT 'emerald',
                 sort_order INTEGER NOT NULL DEFAULT 0,
                 created_ms INTEGER NOT NULL
             );",
        )?;
        tx.execute(
            "INSERT OR IGNORE INTO workspaces(id, name, accent_color, sort_order, created_ms)
             VALUES (?1, ?2, ?3, 0, ?4)",
            params![
                DEFAULT_WORKSPACE_ID,
                DEFAULT_WORKSPACE_NAME,
                WorkspaceAccent::Emerald.as_str(),
                now_ms
            ],
        )?;

        if !clips_ok {
            let has_body = table_has_column(&tx, "clips", "body")?;
            let body_col_ddl = if has_body {
                "body TEXT NOT NULL,\n                     html_body TEXT,"
            } else {
                ""
            };
            let body_ins_cols = if has_body { "body, html_body," } else { "" };
            let body_sel_cols = if has_body {
                let html_sel = if has_html { "html_body" } else { "NULL" };
                format!("body, {html_sel},")
            } else {
                String::new()
            };
            let note_sel = if has_note { "note" } else { "''" };
            let pin_exp_sel = if has_pin_exp {
                "pin_expires_ms"
            } else {
                "NULL"
            };
            let ws_sel = if table_has_column(&tx, "clips", "workspace_id")? {
                "COALESCE(NULLIF(workspace_id, ''), 'default')"
            } else {
                "'default'"
            };
            let glob_sel = if table_has_column(&tx, "clips", "is_global")? {
                "is_global"
            } else {
                "0"
            };
            let hint_sel = if has_semantic_hint {
                "semantic_hint"
            } else {
                "NULL"
            };
            tx.execute_batch(&format!(
                "DROP TABLE IF EXISTS clips_new;
                 CREATE TABLE clips_new (
                     id INTEGER PRIMARY KEY,
                     kind TEXT NOT NULL,
                     content_hash BLOB NOT NULL,
                     preview TEXT NOT NULL,
                     {body_col_ddl}
                     pinned INTEGER NOT NULL DEFAULT 0,
                     use_count INTEGER NOT NULL DEFAULT 1,
                     latest_ms INTEGER NOT NULL,
                     last_counted_ms INTEGER NOT NULL,
                     created_ms INTEGER NOT NULL,
                     is_sensitive INTEGER NOT NULL DEFAULT 0,
                     note TEXT NOT NULL DEFAULT '',
                     pin_expires_ms INTEGER,
                     workspace_id TEXT NOT NULL DEFAULT 'default' REFERENCES workspaces(id),
                     is_global INTEGER NOT NULL DEFAULT 0,
                     semantic_hint TEXT,
                     UNIQUE(content_hash, workspace_id)
                 );
                 INSERT INTO clips_new(
                     id, kind, content_hash, preview, {body_ins_cols} pinned,
                     use_count, latest_ms, last_counted_ms, created_ms, is_sensitive,
                     note, pin_expires_ms, workspace_id, is_global, semantic_hint
                 )
                 SELECT
                     id, kind, content_hash, preview, {body_sel_cols} pinned,
                     use_count, latest_ms, last_counted_ms, created_ms, is_sensitive,
                     {note_sel}, {pin_exp_sel}, {ws_sel}, {glob_sel}, {hint_sel}
                 FROM clips;
                 DROP TABLE clips;
                 ALTER TABLE clips_new RENAME TO clips;
                 CREATE INDEX IF NOT EXISTS idx_clips_recent
                     ON clips(latest_ms DESC, id DESC);
                 CREATE INDEX IF NOT EXISTS idx_clips_list_covering
                     ON clips(pinned DESC, latest_ms DESC, id DESC);
                 CREATE INDEX IF NOT EXISTS idx_clips_ws_pin_recent
                     ON clips(workspace_id, pinned DESC, latest_ms DESC, id DESC);"
            ))?;
            rebuild_fts_non_sensitive(&tx)?;
        }

        if !table_has_column(&tx, "templates", "workspace_id")? {
            tx.execute(
                "ALTER TABLE templates ADD COLUMN workspace_id TEXT NOT NULL DEFAULT 'default'",
                [],
            )?;
        }
        if !table_has_column(&tx, "templates", "is_global")? {
            tx.execute(
                "ALTER TABLE templates ADD COLUMN is_global INTEGER NOT NULL DEFAULT 0",
                [],
            )?;
        }
        tx.commit()?;
        Ok(())
    })();
    let _ = conn.execute_batch("PRAGMA foreign_keys = ON;");
    res?;
    let fk_err: Option<String> = conn
        .query_row("PRAGMA foreign_key_check", [], |r| r.get::<_, String>(0))
        .optional()?;
    if fk_err.is_some() {
        return Err(StorageError::InvariantViolation(
            "foreign_key_check failed after workspace migration",
        ));
    }
    Ok(())
}

/// Builds the SQL predicate restricting `clips` to the active workspace (or global pins)
/// AND, when Presentation / Clean Mode is active, hiding sensitive & older history items.
/// Parameters are numbered starting at `base_idx` (1-indexed).
pub fn sql_clip_context_predicate(
    alias: &str,
    active_ws: &str,
    presentation: WirePresentationState,
    base_idx: usize,
) -> (String, Vec<rusqlite::types::Value>) {
    let mut clauses = Vec::with_capacity(2);
    let mut vals: Vec<rusqlite::types::Value> = Vec::with_capacity(2);
    let ws_idx = base_idx;
    vals.push(active_ws.to_owned().into());
    clauses.push(format!(
        "({alias}.workspace_id = ?{ws_idx} OR ({alias}.pinned = 1 AND {alias}.is_global = 1))"
    ));
    if presentation.active {
        let ts_idx = base_idx + vals.len();
        vals.push(presentation.started_ms.into());
        if presentation.allow_pins_templates {
            clauses.push(format!(
                "({alias}.is_sensitive = 0 AND ({alias}.created_ms >= ?{ts_idx} OR {alias}.pinned = 1))"
            ));
        } else {
            clauses.push(format!(
                "({alias}.is_sensitive = 0 AND {alias}.created_ms >= ?{ts_idx})"
            ));
        }
    }
    (clauses.join(" AND "), vals)
}

impl Store {
    pub fn list_workspaces(&self) -> Result<Vec<WireWorkspaceDto>, StorageError> {
        let mut stmt = self.conn_ref().prepare(
            "SELECT id, name, accent_color, sort_order, created_ms
             FROM workspaces
             ORDER BY sort_order ASC, created_ms ASC, id ASC",
        )?;
        let rows = stmt
            .query_map([], |r| {
                Ok(WireWorkspaceDto {
                    id: r.get(0)?,
                    name: r.get(1)?,
                    accent_color: r.get(2)?,
                    sort_order: r.get(3)?,
                    created_ms: r.get(4)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    pub fn get_active_workspace_id(&self) -> String {
        let stored: Option<String> = self
            .conn_ref()
            .query_row(
                "SELECT value FROM app_state WHERE key = ?1",
                params![KEY_ACTIVE_WS],
                |r| r.get(0),
            )
            .optional()
            .ok()
            .flatten();
        if let Some(id) = stored {
            let exists: bool = self
                .conn_ref()
                .query_row(
                    "SELECT COUNT(*) > 0 FROM workspaces WHERE id = ?1",
                    params![id],
                    |r| r.get(0),
                )
                .unwrap_or(false);
            if exists {
                return id;
            }
        }
        DEFAULT_WORKSPACE_ID.to_owned()
    }

    pub fn set_active_workspace_id(&mut self, ws_id: &str) -> Result<String, WorkspaceError> {
        let target = ws_id.trim();
        let exists: bool = self.conn_ref().query_row(
            "SELECT COUNT(*) > 0 FROM workspaces WHERE id = ?1",
            params![target],
            |r| r.get(0),
        )?;
        if !exists {
            return Err(WorkspaceError::NotFound);
        }
        self.conn_mut().execute(
            "INSERT INTO app_state(key, value) VALUES(?1, ?2)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![KEY_ACTIVE_WS, target],
        )?;
        Ok(target.to_owned())
    }

    pub fn upsert_workspace(
        &mut self,
        id: Option<&str>,
        name: &str,
        accent_color: &str,
        now_ms: i64,
    ) -> Result<WireWorkspaceDto, WorkspaceError> {
        let clean_name = validate_workspace_name(name).map_err(|_| WorkspaceError::InvalidInput)?;
        let accent = WorkspaceAccent::from_str_lossy(accent_color).as_str();
        let tx = self.tx_immediate()?;
        let result = if let Some(existing_id) = id.map(str::trim).filter(|s| !s.is_empty()) {
            let updated = tx.execute(
                "UPDATE workspaces SET name = ?1, accent_color = ?2 WHERE id = ?3",
                params![clean_name, accent, existing_id],
            )?;
            if updated == 0 {
                return Err(WorkspaceError::NotFound);
            }
            let (sort_order, created_ms): (i32, i64) = tx.query_row(
                "SELECT sort_order, created_ms FROM workspaces WHERE id = ?1",
                params![existing_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?;
            WireWorkspaceDto {
                id: existing_id.to_owned(),
                name: clean_name,
                accent_color: accent.to_owned(),
                sort_order,
                created_ms,
            }
        } else {
            let mut stmt = tx.prepare("SELECT id, sort_order FROM workspaces")?;
            let rows: Vec<(String, i32)> = stmt
                .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect::<Result<_, _>>()?;
            drop(stmt);
            if rows.len() >= MAX_WORKSPACES {
                return Err(WorkspaceError::LimitReached);
            }
            let id_refs: Vec<&str> = rows.iter().map(|(i, _)| i.as_str()).collect();
            let slug = slugify_workspace_id(&clean_name, &id_refs);
            let next_order = rows.iter().map(|(_, o)| *o).max().unwrap_or(0) + 1;
            tx.execute(
                "INSERT INTO workspaces(id, name, accent_color, sort_order, created_ms)
                 VALUES(?1, ?2, ?3, ?4, ?5)",
                params![slug, clean_name, accent, next_order, now_ms],
            )?;
            WireWorkspaceDto {
                id: slug,
                name: clean_name,
                accent_color: accent.to_owned(),
                sort_order: next_order,
                created_ms: now_ms,
            }
        };
        tx.commit()?;
        Ok(result)
    }

    pub fn delete_workspace(
        &mut self,
        ws_id: &str,
        reassign_to_default: bool,
    ) -> Result<String, WorkspaceError> {
        let target = ws_id.trim();
        if target == DEFAULT_WORKSPACE_ID {
            return Err(WorkspaceError::CannotDeleteDefault);
        }
        let need_fts_rebuild = false;
        let _ = need_fts_rebuild;
        let active_after = {
            let tx = self.tx_immediate()?;
            let exists: bool = tx.query_row(
                "SELECT COUNT(*) > 0 FROM workspaces WHERE id = ?1",
                params![target],
                |r| r.get(0),
            )?;
            if !exists {
                return Err(WorkspaceError::NotFound);
            }
            let active_now: Option<String> = tx
                .query_row(
                    "SELECT value FROM app_state WHERE key = ?1",
                    params![KEY_ACTIVE_WS],
                    |r| r.get(0),
                )
                .optional()?;
            let next_active = if active_now.as_deref() == Some(target) {
                tx.execute(
                    "INSERT INTO app_state(key, value) VALUES(?1, ?2)
                     ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                    params![KEY_ACTIVE_WS, DEFAULT_WORKSPACE_ID],
                )?;
                DEFAULT_WORKSPACE_ID.to_owned()
            } else {
                active_now.unwrap_or_else(|| DEFAULT_WORKSPACE_ID.to_owned())
            };

            let removed_clips = if reassign_to_default {
                // Move non-colliding clips to default; drop duplicates whose hash already exists there.
                let dropped = tx.execute(
                    "DELETE FROM clips
                     WHERE workspace_id = ?1
                       AND content_hash IN (SELECT content_hash FROM clips WHERE workspace_id = ?2)",
                    params![target, DEFAULT_WORKSPACE_ID],
                )?;
                tx.execute(
                    "UPDATE clips SET workspace_id = ?2 WHERE workspace_id = ?1",
                    params![target, DEFAULT_WORKSPACE_ID],
                )?;
                tx.execute(
                    "UPDATE templates SET workspace_id = ?2 WHERE workspace_id = ?1",
                    params![target, DEFAULT_WORKSPACE_ID],
                )?;
                dropped
            } else {
                let deleted =
                    tx.execute("DELETE FROM clips WHERE workspace_id = ?1", params![target])?;
                tx.execute(
                    "DELETE FROM templates WHERE workspace_id = ?1",
                    params![target],
                )?;
                deleted
            };
            tx.execute("DELETE FROM workspaces WHERE id = ?1", params![target])?;
            if removed_clips > 0 {
                tx.execute(
                    "UPDATE sessions SET last_viewed_clip_id = NULL
                     WHERE last_viewed_clip_id IS NOT NULL
                       AND last_viewed_clip_id NOT IN (SELECT id FROM clips)",
                    [],
                )?;
                rebuild_fts_non_sensitive(&tx)?;
            }
            tx.commit()?;
            next_active
        };
        let _ = self.reconcile_media(&HashSet::new());
        Ok(active_after)
    }

    pub fn move_clip_workspace(
        &mut self,
        clip_id: ClipId,
        target_ws_id: &str,
    ) -> Result<(), WorkspaceError> {
        let target = target_ws_id.trim();
        let tx = self.tx_immediate()?;
        let ws_ok: bool = tx.query_row(
            "SELECT COUNT(*) > 0 FROM workspaces WHERE id = ?1",
            params![target],
            |r| r.get(0),
        )?;
        if !ws_ok {
            return Err(WorkspaceError::NotFound);
        }
        let hash_row: Option<(Vec<u8>, String)> = tx
            .query_row(
                "SELECT content_hash, workspace_id FROM clips WHERE id = ?1",
                params![clip_id.0 as i64],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        let Some((hash, cur_ws)) = hash_row else {
            return Err(WorkspaceError::NotFound);
        };
        if cur_ws == target {
            return Ok(());
        }
        let collision: bool = tx.query_row(
            "SELECT COUNT(*) > 0 FROM clips WHERE content_hash = ?1 AND workspace_id = ?2",
            params![hash, target],
            |r| r.get(0),
        )?;
        if collision {
            return Err(WorkspaceError::Conflict);
        }
        tx.execute(
            "UPDATE clips SET workspace_id = ?1 WHERE id = ?2",
            params![target, clip_id.0 as i64],
        )?;
        tx.commit()?;
        Ok(())
    }

    pub fn toggle_item_global(
        &mut self,
        is_template: bool,
        item_id: u64,
        is_global: bool,
    ) -> Result<(), WorkspaceError> {
        let flag = i64::from(is_global);
        let updated = if is_template {
            self.conn_mut().execute(
                "UPDATE templates SET is_global = ?1 WHERE id = ?2",
                params![flag, item_id as i64],
            )?
        } else {
            self.conn_mut().execute(
                "UPDATE clips SET is_global = ?1 WHERE id = ?2 AND pinned = 1",
                params![flag, item_id as i64],
            )?
        };
        if updated == 0 {
            return Err(WorkspaceError::NotFound);
        }
        Ok(())
    }

    pub fn get_presentation_state(&self) -> WirePresentationState {
        let started: Option<i64> = self
            .conn_ref()
            .query_row(
                "SELECT value FROM app_state WHERE key = ?1",
                params![KEY_PRESENT_STARTED_MS],
                |r| r.get::<_, String>(0),
            )
            .optional()
            .ok()
            .flatten()
            .and_then(|s| s.parse::<i64>().ok());
        let allow_pins: bool = self
            .conn_ref()
            .query_row(
                "SELECT value FROM app_state WHERE key = ?1",
                params![KEY_PRESENT_ALLOW_PINS],
                |r| r.get::<_, String>(0),
            )
            .optional()
            .ok()
            .flatten()
            .is_some_and(|s| s == "1");
        match started {
            Some(ts) if ts > 0 => WirePresentationState {
                active: true,
                started_ms: ts,
                allow_pins_templates: allow_pins,
            },
            _ => WirePresentationState::default(),
        }
    }

    pub fn set_presentation_state(
        &mut self,
        active: bool,
        allow_pins_templates: bool,
        now_ms: i64,
    ) -> Result<WirePresentationState, StorageError> {
        let existing = self.get_presentation_state();
        let started_ms = if active {
            if existing.active {
                existing.started_ms
            } else {
                now_ms.max(1)
            }
        } else {
            0
        };
        let tx = self.tx_immediate()?;
        if active {
            tx.execute(
                "INSERT INTO app_state(key, value) VALUES(?1, ?2)
                 ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                params![KEY_PRESENT_STARTED_MS, started_ms.to_string()],
            )?;
        } else {
            tx.execute(
                "DELETE FROM app_state WHERE key = ?1",
                params![KEY_PRESENT_STARTED_MS],
            )?;
        }
        tx.execute(
            "INSERT INTO app_state(key, value) VALUES(?1, ?2)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![
                KEY_PRESENT_ALLOW_PINS,
                if allow_pins_templates { "1" } else { "0" }
            ],
        )?;
        tx.commit()?;
        Ok(WirePresentationState {
            active,
            started_ms,
            allow_pins_templates,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::{CaptureInput, FormatPart, SearchQuery, TemplateInput};
    use clipvaz_core::ClipKind;

    fn temp_db(tag: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("clipvaz-ws-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("mkdir");
        dir.join("history.db")
    }

    #[test]
    fn migrates_legacy_unique_clips_and_preserves_pin_expires() {
        let path = temp_db("mig");
        {
            let mut conn = Connection::open(&path).expect("open");
            conn.execute_batch(
                "CREATE TABLE schema_meta (id INTEGER PRIMARY KEY CHECK (id = 1), version INTEGER NOT NULL);
                 INSERT INTO schema_meta VALUES (1, 10);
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
                     note TEXT NOT NULL DEFAULT '',
                     pin_expires_ms INTEGER
                 );
                 CREATE TABLE templates (
                     id INTEGER PRIMARY KEY AUTOINCREMENT,
                     title TEXT NOT NULL,
                     shortcut TEXT NOT NULL DEFAULT '',
                     version INTEGER NOT NULL DEFAULT 1,
                     category TEXT NOT NULL DEFAULT '',
                     tags TEXT NOT NULL DEFAULT '',
                     body TEXT NOT NULL,
                     updated_ms INTEGER NOT NULL,
                     target_apps TEXT NOT NULL DEFAULT ''
                 );
                 CREATE VIRTUAL TABLE clips_fts USING fts5(body, content='clips', content_rowid='id', tokenize='trigram');
                 INSERT INTO clips VALUES (1, 'text', X'AA', 'legacy', 'legacy secret-free', NULL, 1, 2, 1000, 1000, 1000, 0, 'keep', 9999);
                 INSERT INTO templates(title, body, updated_ms) VALUES ('T1', 'hello', 1000);
                 INSERT INTO clips_fts(clips_fts) VALUES('rebuild');",
            )
            .expect("seed legacy");
            ensure_workspace_schema(&mut conn, 2000).expect("migrate");
            // Idempotent re-run
            ensure_workspace_schema(&mut conn, 3000).expect("re-migrate");

            let (ws, exp): (String, Option<i64>) = conn
                .query_row(
                    "SELECT workspace_id, pin_expires_ms FROM clips WHERE id = 1",
                    [],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .expect("query migrated clip");
            assert_eq!(ws, "default");
            assert_eq!(exp, Some(9999));
            assert!(clips_has_scoped_unique(&conn).expect("idx"));
        }
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn isolation_dedup_global_clean_mode_and_safe_delete_work() {
        let path = temp_db("iso");
        let mut store = Store::open(&path).expect("open store");
        let w1 = store
            .upsert_workspace(None, "Work", "amber", 100)
            .expect("add work");
        assert_eq!(w1.id, "work");
        assert!(store.upsert_workspace(None, "Client A", "sky", 101).is_ok());
        assert!(
            store
                .upsert_workspace(None, "Client B", "violet", 102)
                .is_ok()
        );
        assert!(
            store
                .upsert_workspace(None, "Client C", "rose", 103)
                .is_ok()
        );
        assert!(
            matches!(
                store.upsert_workspace(None, "Sixth", "emerald", 104),
                Err(WorkspaceError::LimitReached)
            ),
            "max 5 workspaces enforced"
        );

        let same_fmt = [FormatPart {
            tag: "text",
            bytes: b"shared-payload",
        }];
        let p_clip = store
            .capture(CaptureInput {
                kind: ClipKind::Text,
                complete: true,
                formats: &same_fmt,
                body: "shared-payload",
                source_app: Some("notepad.exe"),
                captured_ms: 1_000,
                is_sensitive: false,
            })
            .expect("personal cap");
        store.set_pinned(p_clip.clip_id, true).expect("pin");

        // Switch to Work -> same text creates a SECOND independent row (per-workspace dedup!)
        store.set_active_workspace_id("work").expect("switch work");
        let w_clip = store
            .capture(CaptureInput {
                kind: ClipKind::Text,
                complete: true,
                formats: &same_fmt,
                body: "shared-payload",
                source_app: Some("code.exe"),
                captured_ms: 2_000,
                is_sensitive: false,
            })
            .expect("work cap");
        assert_ne!(p_clip.clip_id, w_clip.clip_id);
        assert!(!w_clip.deduplicated);

        // Personal pin is hidden from Work until marked global.
        let (rows_before, _) = store.list_recent_paged(20, 0).expect("list work");
        assert_eq!(rows_before.len(), 1);
        store
            .toggle_item_global(false, p_clip.clip_id.0, true)
            .expect("global pin");
        let (rows_after, _) = store.list_recent_paged(20, 0).expect("list work global");
        assert_eq!(rows_after.len(), 2);

        // Global template visible across workspaces; non-global isolated.
        let tpl = store
            .create_template(TemplateInput {
                title: "Sig",
                shortcut: "sig",
                category: "",
                tags: "",
                body: "Best",
                now_ms: 2_100,
            })
            .expect("tpl");
        store
            .set_active_workspace_id("default")
            .expect("switch default");
        assert_eq!(store.list_templates(None, 20).unwrap().len(), 0);
        store
            .toggle_item_global(true, tpl.id, true)
            .expect("global tpl");
        assert_eq!(store.list_templates(None, 20).unwrap().len(), 1);

        // Presentation / Clean Mode hides old & sensitive items without deleting them.
        store
            .capture(CaptureInput {
                kind: ClipKind::Text,
                complete: true,
                formats: &[FormatPart {
                    tag: "text",
                    bytes: b"secret-token",
                }],
                body: "secret-token",
                source_app: None,
                captured_ms: 5_000,
                is_sensitive: true,
            })
            .expect("sens");
        store
            .set_presentation_state(true, false, 6_000)
            .expect("clean on");
        let clean_rows = store
            .search(&SearchQuery {
                text: "",
                pinned_only: false,
                source_app: None,
                since_ms: None,
                limit: 20,
            })
            .unwrap();
        assert!(clean_rows.is_empty());
        let new_live = store
            .capture(CaptureInput {
                kind: ClipKind::Text,
                complete: true,
                formats: &[FormatPart {
                    tag: "text",
                    bytes: b"safe-demo-text",
                }],
                body: "safe-demo-text",
                source_app: None,
                captured_ms: 6_500,
                is_sensitive: false,
            })
            .expect("demo");
        let live_rows = store.list_recent_paged(20, 0).unwrap().0;
        assert_eq!(live_rows.len(), 1);
        assert_eq!(live_rows[0].id, new_live.clip_id);
        store
            .set_presentation_state(false, false, 7_000)
            .expect("clean off");
        assert!(store.list_recent_paged(20, 0).unwrap().0.len() >= 2);

        // Deleting default rejected; deleting active workspace falls back to default.
        assert!(matches!(
            store.delete_workspace("default", true),
            Err(WorkspaceError::CannotDeleteDefault)
        ));
        store.set_active_workspace_id("work").unwrap();
        let next_ws = store.delete_workspace("work", false).unwrap();
        assert_eq!(next_ws, "default");
        assert_eq!(store.get_active_workspace_id(), "default");

        drop(store);
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn sensitive_rows_never_enter_fts_after_migration_or_delete() {
        let path = temp_db("secfts");
        let mut store = Store::open(&path).expect("open");
        store
            .capture(CaptureInput {
                kind: ClipKind::Text,
                complete: true,
                formats: &[FormatPart {
                    tag: "text",
                    bytes: b"ultra-secret-fts-probe",
                }],
                body: "ultra-secret-fts-probe",
                source_app: None,
                captured_ms: 1_000,
                is_sensitive: true,
            })
            .expect("sens");
        store
            .upsert_workspace(None, "Work", "amber", 1_100)
            .expect("ws");
        store.set_active_workspace_id("work").expect("sw");
        store
            .capture(CaptureInput {
                kind: ClipKind::Text,
                complete: true,
                formats: &[FormatPart {
                    tag: "text",
                    bytes: b"work-public-item",
                }],
                body: "work-public-item",
                source_app: None,
                captured_ms: 1_200,
                is_sensitive: false,
            })
            .expect("pub");
        // Verify get_clear_impact is scoped to active workspace ('work': 1 total, 0 pinned).
        assert_eq!(store.get_clear_impact().expect("impact work"), (1, 0));
        // Deleting 'work' triggers rebuild_fts_non_sensitive -> sensitive row stays OUT of FTS5!
        store.delete_workspace("work", false).expect("del work");
        let fts_hits: i64 = store
            .conn_ref()
            .query_row(
                "SELECT COUNT(*) FROM clips_fts WHERE clips_fts MATCH '\"ultra-secret-fts-probe\"'",
                [],
                |r| r.get(0),
            )
            .expect("fts check");
        assert_eq!(fts_hits, 0, "sensitive body MUST NEVER enter clips_fts");
        drop(store);
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }
}
