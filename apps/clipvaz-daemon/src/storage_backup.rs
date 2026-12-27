//! Portable backup export preparation, local re-encryption, and atomic rollback-safe DB swap
//! extracted from `storage.rs` (`Store` facade).

use std::fs;
use std::path::{Path, PathBuf};

use rusqlite::{Connection, params};

use crate::storage::{StorageError, Store};

impl Store {
    /// Creates a temporary portable copy of the live SQLite DB with `html_body` and
    /// `clip_format_blobs` decrypted so the resulting `.clipvaz` backup works on any PC (`#2`).
    pub fn prepare_portable_backup_db(&self, temp_path: &Path) -> Result<(), StorageError> {
        self.checkpoint_truncate()?;
        fs::copy(&self.db_path, temp_path)?;
        let mut conn = Connection::open(temp_path)?;
        conn.execute_batch("PRAGMA journal_mode = DELETE;")?;
        let tx = conn.transaction()?;

        let html_rows: Vec<(i64, String)> = {
            let mut stmt = tx.prepare(
                "SELECT clip_id, html_body FROM clip_bodies WHERE html_body IS NOT NULL AND html_body != ''",
            )?;
            stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect::<Result<Vec<_>, _>>()?
        };
        for (id, enc) in html_rows {
            let plain = self
                .cipher
                .decrypt_text_or_legacy(&enc)
                .map_err(|_| StorageError::InvariantViolation("backup decrypt html failed"))?;
            tx.execute(
                "UPDATE clip_bodies SET html_body = ?1 WHERE clip_id = ?2",
                params![plain, id],
            )?;
        }

        let blob_rows: Vec<(i64, String, Vec<u8>)> = {
            let mut stmt =
                tx.prepare("SELECT clip_id, format_tag, payload FROM clip_format_blobs")?;
            stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
                .collect::<Result<Vec<_>, _>>()?
        };
        for (cid, tag, enc) in blob_rows {
            let plain = self
                .cipher
                .decrypt_bytes_or_legacy(&enc)
                .map_err(|_| StorageError::InvariantViolation("backup decrypt blob failed"))?;
            tx.execute(
                "UPDATE clip_format_blobs SET payload = ?1 WHERE clip_id = ?2 AND format_tag = ?3",
                params![plain, cid, tag],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    /// Re-encrypts plaintext `html_body` and `clip_format_blobs` inside a restored staging DB
    /// using this machine's `LocalCipher` before swapping it live (`#2`).
    pub fn reencrypt_staged_backup_db(&self, staging_path: &Path) -> Result<(), StorageError> {
        let mut conn = Connection::open(staging_path)?;
        let tx = conn.transaction()?;

        let html_rows: Vec<(i64, String)> = {
            let mut stmt = tx.prepare(
                "SELECT clip_id, html_body FROM clip_bodies WHERE html_body IS NOT NULL AND html_body != ''",
            )?;
            stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect::<Result<Vec<_>, _>>()?
        };
        for (id, raw) in html_rows {
            if !raw.starts_with("cvzenc1:") {
                let enc = self
                    .cipher
                    .encrypt_text_b64(&raw)
                    .map_err(|_| StorageError::InvariantViolation("html re-encrypt failed"))?;
                tx.execute(
                    "UPDATE clip_bodies SET html_body = ?1 WHERE clip_id = ?2",
                    params![enc, id],
                )?;
            }
        }

        let blob_rows: Vec<(i64, String, Vec<u8>)> = {
            let mut stmt =
                tx.prepare("SELECT clip_id, format_tag, payload FROM clip_format_blobs")?;
            stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
                .collect::<Result<Vec<_>, _>>()?
        };
        for (cid, tag, raw) in blob_rows {
            if !raw.starts_with(b"CVZENC01") {
                let enc = self
                    .cipher
                    .encrypt_bytes(&raw)
                    .map_err(|_| StorageError::InvariantViolation("blob re-encrypt failed"))?;
                tx.execute(
                    "UPDATE clip_format_blobs SET payload = ?1 WHERE clip_id = ?2 AND format_tag = ?3",
                    params![enc, cid, tag],
                )?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    /// Validates a staged SQLite backup file, releases the live OS file handles cleanly,
    /// removes stale `-wal`/`-shm` sidecars, swaps the file in with `.bak` rollback safety,
    /// and reopens the live `Store` (`#7`, `#4`).
    pub fn replace_with_staged_db(&mut self, staging_path: &Path) -> Result<(), StorageError> {
        {
            let probe = Connection::open(staging_path)?;
            let check: String = probe.query_row("PRAGMA quick_check(1)", [], |r| r.get(0))?;
            if !check.eq_ignore_ascii_case("ok") {
                return Err(StorageError::ConfirmedCorruption(check));
            }
        }
        let db_path = self.db_path.clone();
        let base = db_path.to_string_lossy().into_owned();
        let wal_path = PathBuf::from(format!("{base}-wal"));
        let shm_path = PathBuf::from(format!("{base}-shm"));
        let backup_path = db_path.with_extension("restore.bak");

        self.checkpoint_truncate()?;
        // Fail fast BEFORE releasing/deleting live files if the rollback copy cannot be created (`#4`).
        fs::copy(&db_path, &backup_path)?;

        // Release Windows file locks on `db_path`, `-wal`, and `-shm` before swapping.
        // Mark placeholder handles `query_only = ON` so if both swap and rollback fail,
        // subsequent writes fail closed instead of silently committing into RAM (`H1`).
        let dead_ro = Connection::open_in_memory()?;
        dead_ro.execute_batch("PRAGMA query_only = ON;")?;
        let dead_rw = Connection::open_in_memory()?;
        dead_rw.execute_batch("PRAGMA query_only = ON;")?;
        let prev_read = std::mem::replace(&mut self.read_conn, dead_ro);
        drop(prev_read);
        let prev_conn = std::mem::replace(&mut self.conn, dead_rw);
        drop(prev_conn);

        let sidecars_cleared = (!wal_path.exists() || fs::remove_file(&wal_path).is_ok())
            && (!shm_path.exists() || fs::remove_file(&shm_path).is_ok());
        let copy_ok = sidecars_cleared && fs::copy(staging_path, &db_path).is_ok();
        let _ = fs::remove_file(staging_path);
        let _ = fs::remove_file(format!("{}-wal", staging_path.to_string_lossy()));
        let _ = fs::remove_file(format!("{}-shm", staging_path.to_string_lossy()));

        if copy_ok && let Ok(new_store) = Store::open(&db_path) {
            let _ = fs::remove_file(&backup_path);
            *self = new_store;
            return Ok(());
        }
        let _ = fs::copy(&backup_path, &db_path);
        let _ = fs::remove_file(&backup_path);
        if let Ok(restored) = Store::open(&db_path) {
            *self = restored;
        }
        Err(StorageError::InvariantViolation(
            "backup restore swap failed",
        ))
    }
}
