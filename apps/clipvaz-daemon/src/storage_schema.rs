//! Cohesive SQLite schema creation, sequential v1→v12 migrations, and covering indexes
//! extracted from `storage.rs` (`Store` facade).

use rusqlite::{Connection, OptionalExtension, TransactionBehavior};

use crate::storage::{SCHEMA_VERSION, StorageError};

pub(crate) fn column_exists(
    conn: &Connection,
    table: &str,
    column: &str,
) -> Result<bool, StorageError> {
    let mut stmt = conn.prepare(&format!("PRAGMA table_info({table})"))?;
    let mut rows = stmt.query([])?;
    while let Some(row) = rows.next()? {
        let name: String = row.get(1)?;
        if name.eq_ignore_ascii_case(column) {
            return Ok(true);
        }
    }
    Ok(false)
}

fn migrate_to_v11_vertical_partition(conn: &mut Connection) -> Result<(), StorageError> {
    if !column_exists(conn, "clips", "body")? {
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS clip_bodies (
                 clip_id INTEGER PRIMARY KEY REFERENCES clips(id) ON DELETE CASCADE,
                 body TEXT NOT NULL,
                 html_body TEXT
             );
             CREATE INDEX IF NOT EXISTS idx_clips_list_covering
                 ON clips(pinned DESC, latest_ms DESC, id DESC);
             CREATE INDEX IF NOT EXISTS idx_clip_occurrences_latest
                 ON clip_occurrences(clip_id, captured_ms DESC, id DESC);
             CREATE INDEX IF NOT EXISTS idx_clip_occurrences_source_title
                 ON clip_occurrences(clip_id, captured_ms DESC, id DESC)
                 WHERE source_title IS NOT NULL;
             UPDATE schema_meta SET version = 11 WHERE id = 1;",
        )?;
        return Ok(());
    }

    let has_html = column_exists(conn, "clips", "html_body")?;
    let has_note = column_exists(conn, "clips", "note")?;
    let has_pin_exp = column_exists(conn, "clips", "pin_expires_ms")?;
    let html_expr = if has_html { "html_body" } else { "NULL" };
    let note_expr = if has_note { "note" } else { "''" };
    let pin_exp_expr = if has_pin_exp {
        "pin_expires_ms"
    } else {
        "NULL"
    };

    conn.execute_batch("PRAGMA foreign_keys = OFF;")?;
    let result = (|| -> Result<(), StorageError> {
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute_batch(&format!(
            "CREATE TABLE IF NOT EXISTS clip_bodies (
                 clip_id INTEGER PRIMARY KEY REFERENCES clips(id) ON DELETE CASCADE,
                 body TEXT NOT NULL,
                 html_body TEXT
             );
             DELETE FROM clip_bodies;
             INSERT INTO clip_bodies(clip_id, body, html_body)
                 SELECT id, body, {html_expr} FROM clips;
             CREATE TABLE clips_v11 (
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
             INSERT INTO clips_v11(
                 id, kind, content_hash, preview, pinned, pin_expires_ms,
                 use_count, latest_ms, last_counted_ms, created_ms, is_sensitive, note
             )
             SELECT id, kind, content_hash, preview, pinned, {pin_exp_expr},
                    use_count, latest_ms, last_counted_ms, created_ms, is_sensitive, {note_expr}
             FROM clips;
             DROP TABLE clips;
             ALTER TABLE clips_v11 RENAME TO clips;
             CREATE INDEX IF NOT EXISTS idx_clips_recent
                 ON clips(latest_ms DESC, id DESC);
             CREATE INDEX IF NOT EXISTS idx_clips_list_covering
                 ON clips(pinned DESC, latest_ms DESC, id DESC);
             DROP TABLE IF EXISTS clips_fts;
             CREATE VIRTUAL TABLE clips_fts USING fts5(
                 body,
                 content='clip_bodies',
                 content_rowid='clip_id',
                 tokenize='trigram'
             );
             INSERT INTO clips_fts(rowid, body)
                 SELECT cb.clip_id, cb.body
                 FROM clip_bodies cb
                 JOIN clips c ON c.id = cb.clip_id
                 WHERE c.is_sensitive = 0 AND cb.body != '';
             UPDATE schema_meta SET version = 11 WHERE id = 1;"
        ))?;
        tx.commit()?;
        Ok(())
    })();
    let fk_res = conn.execute_batch("PRAGMA foreign_keys = ON;");
    result?;
    fk_res?;
    Ok(())
}

fn migrate_to_v12_sessions_autoincrement(conn: &mut Connection) -> Result<(), StorageError> {
    let table_sql: Option<String> = conn
        .query_row(
            "SELECT sql FROM sqlite_master WHERE type = 'table' AND name = 'sessions'",
            [],
            |r| r.get(0),
        )
        .optional()?;
    let already_auto = table_sql
        .as_deref()
        .is_some_and(|s| s.to_ascii_uppercase().contains("AUTOINCREMENT"));
    if already_auto {
        conn.execute("UPDATE schema_meta SET version = 12 WHERE id = 1;", [])?;
        return Ok(());
    }

    conn.execute_batch("PRAGMA foreign_keys = OFF;")?;
    let result = (|| -> Result<(), StorageError> {
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute_batch(
            "CREATE TABLE sessions_v12 (
                 id INTEGER PRIMARY KEY AUTOINCREMENT,
                 name TEXT NOT NULL UNIQUE,
                 created_ms INTEGER NOT NULL,
                 updated_ms INTEGER NOT NULL,
                 last_viewed_clip_id INTEGER
             );
             INSERT INTO sessions_v12(id, name, created_ms, updated_ms, last_viewed_clip_id)
                 SELECT id, name, created_ms, updated_ms, last_viewed_clip_id FROM sessions;
             DROP TABLE sessions;
             ALTER TABLE sessions_v12 RENAME TO sessions;
             INSERT INTO sqlite_sequence(name, seq)
                 SELECT 'sessions', COALESCE(MAX(id), 0) FROM sessions
                 WHERE NOT EXISTS (SELECT 1 FROM sqlite_sequence WHERE name = 'sessions');
             UPDATE sqlite_sequence
                 SET seq = MAX(seq, (SELECT COALESCE(MAX(id), 0) FROM sessions))
                 WHERE name = 'sessions';
             UPDATE schema_meta SET version = 12 WHERE id = 1;",
        )?;
        tx.commit()?;
        Ok(())
    })();
    let fk_res = conn.execute_batch("PRAGMA foreign_keys = ON;");
    result?;
    fk_res?;
    Ok(())
}

fn migrate_to_v13_semantic_hint(conn: &mut Connection) -> Result<(), StorageError> {
    let has_hint = column_exists(conn, "clips", "semantic_hint")?;
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    if !has_hint {
        tx.execute("ALTER TABLE clips ADD COLUMN semantic_hint TEXT;", [])?;
    }
    tx.execute("UPDATE schema_meta SET version = 13 WHERE id = 1;", [])?;
    tx.commit()?;
    Ok(())
}

fn ensure_latest_indexes(conn: &Connection) -> Result<(), StorageError> {
    conn.execute_batch(
        "CREATE INDEX IF NOT EXISTS idx_clip_occurrences_latest
             ON clip_occurrences(clip_id, captured_ms DESC, id DESC);
         CREATE INDEX IF NOT EXISTS idx_clip_occurrences_source_title
             ON clip_occurrences(clip_id, captured_ms DESC, id DESC)
             WHERE source_title IS NOT NULL;",
    )?;
    Ok(())
}

pub(crate) fn migrate(conn: &mut Connection) -> Result<(), StorageError> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS schema_meta (
             id INTEGER PRIMARY KEY CHECK (id = 1),
             version INTEGER NOT NULL
         );",
    )?;
    let current: Option<i64> = conn
        .query_row("SELECT version FROM schema_meta WHERE id = 1", [], |r| {
            r.get(0)
        })
        .optional()?;
    let mut version = match current {
        Some(v) if v == SCHEMA_VERSION => return ensure_latest_indexes(conn),
        Some(v) if (1..SCHEMA_VERSION).contains(&v) => v,
        Some(v) => {
            return Err(StorageError::IncompatibleSchema {
                found: v,
                supported: SCHEMA_VERSION,
            });
        }
        None => 0,
    };

    if version > 0 {
        while version < SCHEMA_VERSION {
            match version {
                1 | 2 => {
                    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
                    tx.execute_batch(
                        "CREATE TABLE IF NOT EXISTS app_state (
                             key TEXT PRIMARY KEY,
                             value TEXT NOT NULL
                         );
                         CREATE TABLE IF NOT EXISTS media_blobs (
                             hash BLOB PRIMARY KEY,
                             rel_path TEXT NOT NULL,
                             byte_len INTEGER NOT NULL,
                             mime TEXT NOT NULL,
                             created_ms INTEGER NOT NULL
                         );
                         CREATE TABLE IF NOT EXISTS clip_media (
                             clip_id INTEGER NOT NULL REFERENCES clips(id) ON DELETE CASCADE,
                             media_hash BLOB NOT NULL REFERENCES media_blobs(hash),
                             PRIMARY KEY (clip_id, media_hash)
                         );
                         UPDATE schema_meta SET version = 3 WHERE id = 1;",
                    )?;
                    tx.commit()?;
                    version = 3;
                }
                3 => {
                    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
                    tx.execute_batch(
                        "CREATE TABLE IF NOT EXISTS sessions (
                             id INTEGER PRIMARY KEY,
                             name TEXT NOT NULL UNIQUE,
                             created_ms INTEGER NOT NULL,
                             updated_ms INTEGER NOT NULL,
                             last_viewed_clip_id INTEGER
                         );
                         CREATE TABLE IF NOT EXISTS session_clips (
                             session_id INTEGER NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
                             clip_id INTEGER NOT NULL REFERENCES clips(id) ON DELETE CASCADE,
                             ordinal INTEGER NOT NULL,
                             PRIMARY KEY (session_id, clip_id)
                         );
                         UPDATE schema_meta SET version = 4 WHERE id = 1;",
                    )?;
                    tx.commit()?;
                    version = 4;
                }
                4..=7 => {
                    let has_html = column_exists(conn, "clips", "html_body")?;
                    let has_body = column_exists(conn, "clips", "body")?;
                    let has_source_ref = column_exists(conn, "clip_occurrences", "source_ref")?;
                    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
                    if has_body && !has_html {
                        tx.execute("ALTER TABLE clips ADD COLUMN html_body TEXT;", [])?;
                    }
                    tx.execute_batch(
                        "CREATE TABLE IF NOT EXISTS clip_format_blobs (
                             clip_id INTEGER NOT NULL REFERENCES clips(id) ON DELETE CASCADE,
                             format_tag TEXT NOT NULL,
                             payload BLOB NOT NULL,
                             PRIMARY KEY (clip_id, format_tag)
                         );
                         CREATE TABLE IF NOT EXISTS templates (
                             id INTEGER PRIMARY KEY AUTOINCREMENT,
                             title TEXT NOT NULL,
                             shortcut TEXT NOT NULL DEFAULT '',
                             version INTEGER NOT NULL DEFAULT 1 CHECK (version > 0),
                             category TEXT NOT NULL DEFAULT '',
                             tags TEXT NOT NULL DEFAULT '',
                             body TEXT NOT NULL,
                             updated_ms INTEGER NOT NULL
                         );",
                    )?;
                    if !has_source_ref {
                        tx.execute(
                            "ALTER TABLE clip_occurrences ADD COLUMN source_ref TEXT;",
                            [],
                        )?;
                    }
                    tx.execute("UPDATE schema_meta SET version = 8 WHERE id = 1;", [])?;
                    tx.commit()?;
                    version = 8;
                }
                8 | 9 => {
                    let has_note = column_exists(conn, "clips", "note")?;
                    let has_target_apps = column_exists(conn, "templates", "target_apps")?;
                    let has_source_title = column_exists(conn, "clip_occurrences", "source_title")?;
                    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
                    if !has_note {
                        tx.execute(
                            "ALTER TABLE clips ADD COLUMN note TEXT NOT NULL DEFAULT '';",
                            [],
                        )?;
                    }
                    if !has_target_apps {
                        tx.execute(
                            "ALTER TABLE templates ADD COLUMN target_apps TEXT NOT NULL DEFAULT '';",
                            [],
                        )?;
                    }
                    if !has_source_title {
                        tx.execute(
                            "ALTER TABLE clip_occurrences ADD COLUMN source_title TEXT;",
                            [],
                        )?;
                    }
                    tx.execute_batch(
                        "CREATE INDEX IF NOT EXISTS idx_clip_occurrences_source_ref
                             ON clip_occurrences(clip_id, captured_ms DESC, id DESC)
                             WHERE source_ref IS NOT NULL;
                         UPDATE schema_meta SET version = 10 WHERE id = 1;",
                    )?;
                    tx.commit()?;
                    version = 10;
                }
                10 => {
                    migrate_to_v11_vertical_partition(conn)?;
                    version = 11;
                }
                11 => {
                    migrate_to_v12_sessions_autoincrement(conn)?;
                    version = 12;
                }
                12 => {
                    migrate_to_v13_semantic_hint(conn)?;
                    version = 13;
                }
                v => {
                    return Err(StorageError::IncompatibleSchema {
                        found: v,
                        supported: SCHEMA_VERSION,
                    });
                }
            }
        }
        ensure_latest_indexes(conn)?;
        return Ok(());
    }

    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    tx.execute_batch(
        "CREATE TABLE clips (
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
             note TEXT NOT NULL DEFAULT '',
             semantic_hint TEXT
         );
         CREATE TABLE clip_bodies (
             clip_id INTEGER PRIMARY KEY REFERENCES clips(id) ON DELETE CASCADE,
             body TEXT NOT NULL,
             html_body TEXT
         );
         CREATE TABLE clip_formats (
             clip_id INTEGER NOT NULL REFERENCES clips(id) ON DELETE CASCADE,
             format_tag TEXT NOT NULL,
             byte_len INTEGER NOT NULL,
             PRIMARY KEY (clip_id, format_tag)
         );
         CREATE TABLE clip_occurrences (
             id INTEGER PRIMARY KEY,
             clip_id INTEGER NOT NULL REFERENCES clips(id) ON DELETE CASCADE,
             source_app TEXT,
             captured_ms INTEGER NOT NULL,
             source_ref TEXT,
             source_title TEXT
         );
         CREATE TABLE media_blobs (
             hash BLOB PRIMARY KEY,
             rel_path TEXT NOT NULL,
             byte_len INTEGER NOT NULL,
             mime TEXT NOT NULL,
             created_ms INTEGER NOT NULL
         );
         CREATE TABLE clip_media (
             clip_id INTEGER NOT NULL REFERENCES clips(id) ON DELETE CASCADE,
             media_hash BLOB NOT NULL REFERENCES media_blobs(hash),
             PRIMARY KEY (clip_id, media_hash)
         );
         CREATE TABLE app_state (
             key TEXT PRIMARY KEY,
             value TEXT NOT NULL
         );
         CREATE TABLE sessions (
             id INTEGER PRIMARY KEY AUTOINCREMENT,
             name TEXT NOT NULL UNIQUE,
             created_ms INTEGER NOT NULL,
             updated_ms INTEGER NOT NULL,
             last_viewed_clip_id INTEGER
         );
         CREATE TABLE session_clips (
             session_id INTEGER NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
             clip_id INTEGER NOT NULL REFERENCES clips(id) ON DELETE CASCADE,
             ordinal INTEGER NOT NULL,
             PRIMARY KEY (session_id, clip_id)
         );
         CREATE TABLE clip_format_blobs (
             clip_id INTEGER NOT NULL REFERENCES clips(id) ON DELETE CASCADE,
             format_tag TEXT NOT NULL,
             payload BLOB NOT NULL,
             PRIMARY KEY (clip_id, format_tag)
         );
         CREATE TABLE templates (
             id INTEGER PRIMARY KEY AUTOINCREMENT,
             title TEXT NOT NULL,
             shortcut TEXT NOT NULL DEFAULT '',
             version INTEGER NOT NULL DEFAULT 1 CHECK (version > 0),
             category TEXT NOT NULL DEFAULT '',
             tags TEXT NOT NULL DEFAULT '',
             body TEXT NOT NULL,
             updated_ms INTEGER NOT NULL,
             target_apps TEXT NOT NULL DEFAULT ''
         );
         CREATE INDEX idx_clip_occurrences_lookup
             ON clip_occurrences(clip_id, source_app, captured_ms DESC);
         CREATE INDEX idx_clip_occurrences_latest
             ON clip_occurrences(clip_id, captured_ms DESC, id DESC);
         CREATE INDEX idx_clip_occurrences_source_ref
             ON clip_occurrences(clip_id, captured_ms DESC, id DESC)
             WHERE source_ref IS NOT NULL;
         CREATE INDEX idx_clip_occurrences_source_title
             ON clip_occurrences(clip_id, captured_ms DESC, id DESC)
             WHERE source_title IS NOT NULL;
         CREATE INDEX idx_clips_recent
             ON clips(latest_ms DESC, id DESC);
         CREATE INDEX idx_clips_list_covering
             ON clips(pinned DESC, latest_ms DESC, id DESC);
         CREATE VIRTUAL TABLE clips_fts USING fts5(
             body,
             content='clip_bodies',
             content_rowid='clip_id',
             tokenize='trigram'
         );
         INSERT INTO schema_meta(id, version) VALUES(1, 13);",
    )?;
    tx.commit()?;
    Ok(())
}
