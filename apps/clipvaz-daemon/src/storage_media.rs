//! Managed media reconciliation, storage usage accounting, and O(N) batched retention pruning
//! extracted from `storage.rs` (`Store` facade).

use std::collections::HashSet;
use std::fs;

use rusqlite::{TransactionBehavior, params};

use crate::storage::{PruneReport, ReconcileReport, StorageError, StorageUsage, Store};
use clipvaz_core::ClipId;

impl Store {
    /// Reconciles staging `.part` files, unreferenced media rows, and orphan `.blob` files
    /// while preserving any blob hashes currently in `active_hashes` (`NEG-14`, `NEG-15`).
    pub fn reconcile_media(
        &mut self,
        active_hashes: &HashSet<[u8; 32]>,
    ) -> Result<ReconcileReport, StorageError> {
        let mut report = ReconcileReport::default();
        let staging_dir = self.media_dir.join("staging");
        if staging_dir.is_dir() {
            for entry in fs::read_dir(&staging_dir)?.flatten() {
                let p = entry.path();
                if p.extension().is_some_and(|e| e == "part") && fs::remove_file(&p).is_ok() {
                    report.removed_staging += 1;
                }
            }
        }

        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mut stmt = tx.prepare(
            "SELECT m.hash, m.rel_path,
                    EXISTS(SELECT 1 FROM clip_media cm WHERE cm.media_hash = m.hash)
             FROM media_blobs m",
        )?;
        let rows: Vec<(Vec<u8>, String, i64)> = stmt
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
            .collect::<Result<_, _>>()?;
        drop(stmt);

        let mut keep_paths = HashSet::new();
        for (raw_hash, rel_path, referenced) in rows {
            let mut key = [0u8; 32];
            let valid_len = raw_hash.len() == 32;
            if valid_len {
                key.copy_from_slice(&raw_hash);
            }
            let pinned_in_use = valid_len && active_hashes.contains(&key);
            if referenced == 0 && !pinned_in_use {
                tx.execute("DELETE FROM media_blobs WHERE hash = ?1", params![raw_hash])?;
                let disk_path = self.media_dir.join(&rel_path);
                if disk_path.exists() && fs::remove_file(&disk_path).is_ok() {
                    report.removed_orphans += 1;
                }
            } else {
                let disk_path = self.media_dir.join(&rel_path);
                if !disk_path.exists() {
                    report.missing_blobs += 1;
                }
                keep_paths.insert(rel_path);
            }
        }
        tx.commit()?;

        if self.media_dir.is_dir() {
            for bucket in fs::read_dir(&self.media_dir)?.flatten() {
                let bucket_path = bucket.path();
                if !bucket_path.is_dir() || bucket.file_name() == "staging" {
                    continue;
                }
                let bucket_name = bucket.file_name().to_string_lossy().into_owned();
                for file in fs::read_dir(&bucket_path)?.flatten() {
                    let fpath = file.path();
                    if fpath.extension().is_none_or(|e| e != "blob") {
                        continue;
                    }
                    let fname = file.file_name().to_string_lossy().into_owned();
                    let rel = format!("{bucket_name}/{fname}");
                    if !keep_paths.contains(&rel) && fs::remove_file(&fpath).is_ok() {
                        report.removed_orphans += 1;
                    }
                }
            }
        }
        Ok(report)
    }

    /// Returns current managed media size, quota, total clips, and protected (Pin/Session) clip count.
    pub fn get_storage_usage(&self) -> Result<StorageUsage, StorageError> {
        let media_bytes: i64 = self.conn.query_row(
            "SELECT COALESCE(SUM(byte_len), 0) FROM media_blobs",
            [],
            |r| r.get(0),
        )?;
        let total_clips: i64 = self
            .conn
            .query_row("SELECT COUNT(*) FROM clips", [], |r| r.get(0))?;
        let protected_clips: i64 = self.conn.query_row(
            "SELECT COUNT(*) FROM clips
             WHERE pinned = 1
                OR EXISTS (SELECT 1 FROM session_clips sc WHERE sc.clip_id = clips.id)",
            [],
            |r| r.get(0),
        )?;
        Ok(StorageUsage {
            media_bytes: media_bytes.max(0) as u64,
            media_quota_mb: self.get_media_quota_mb()?,
            total_clips: total_clips.max(0) as u64,
            protected_clips: protected_clips.max(0) as u64,
        })
    }

    pub fn prune_with_per_type_limits(
        &mut self,
        now_ms: i64,
        quota_bytes: u64,
        text_retention_ms: i64,
        media_retention_ms: i64,
        max_unprotected: i64,
    ) -> Result<PruneReport, StorageError> {
        let before_bytes = self.get_storage_usage()?.media_bytes;
        let mut removed_clips: u64 = 0;

        // 1. Per-type age-based prune for unprotected clips (Text vs Image/FileList).
        let text_cutoff = now_ms.saturating_sub(text_retention_ms);
        let media_cutoff = now_ms.saturating_sub(media_retention_ms);
        let old_ids: Vec<i64> = {
            let mut stmt = self.conn.prepare(
                "SELECT id FROM clips
                 WHERE pinned = 0
                   AND (
                       (kind IN ('image', 'file_list') AND latest_ms < ?1)
                       OR (kind NOT IN ('image', 'file_list') AND latest_ms < ?2)
                   )
                   AND NOT EXISTS (SELECT 1 FROM session_clips sc WHERE sc.clip_id = clips.id)
                 ORDER BY latest_ms ASC, id ASC
                 LIMIT 500",
            )?;
            stmt.query_map(params![media_cutoff, text_cutoff], |r| r.get(0))?
                .collect::<Result<Vec<_>, _>>()?
        };
        if !old_ids.is_empty() {
            let tx = self
                .conn
                .transaction_with_behavior(TransactionBehavior::Immediate)?;
            for id in old_ids {
                if Self::delete_clip_in_tx(&tx, ClipId(id as u64))?.is_some() {
                    removed_clips += 1;
                }
            }
            tx.commit()?;
        }

        // 2. Count-based prune (> max_unprotected) for unprotected clips.
        let unprotected_count: i64 = self.conn.query_row(
            "SELECT COUNT(*) FROM clips
             WHERE pinned = 0
               AND NOT EXISTS (SELECT 1 FROM session_clips sc WHERE sc.clip_id = clips.id)",
            [],
            |r| r.get(0),
        )?;
        if unprotected_count > max_unprotected {
            let excess = (unprotected_count - max_unprotected).min(500);
            let excess_ids: Vec<i64> = {
                let mut stmt = self.conn.prepare(
                    "SELECT id FROM clips
                     WHERE pinned = 0
                       AND NOT EXISTS (SELECT 1 FROM session_clips sc WHERE sc.clip_id = clips.id)
                     ORDER BY latest_ms ASC, id ASC
                     LIMIT ?1",
                )?;
                stmt.query_map(params![excess], |r| r.get(0))?
                    .collect::<Result<Vec<_>, _>>()?
            };
            if !excess_ids.is_empty() {
                let tx = self
                    .conn
                    .transaction_with_behavior(TransactionBehavior::Immediate)?;
                for id in excess_ids {
                    if Self::delete_clip_in_tx(&tx, ClipId(id as u64))?.is_some() {
                        removed_clips += 1;
                    }
                }
                tx.commit()?;
            }
        }

        // 3. Media quota prune: evict oldest unprotected image clips until media_bytes <= quota_bytes.
        let mut current_media = self.get_storage_usage()?.media_bytes;
        if current_media > quota_bytes {
            let victims: Vec<(i64, u64)> = {
                let mut stmt = self.conn.prepare(
                    "SELECT c.id, COALESCE((SELECT SUM(mb.byte_len)
                                            FROM clip_media cm
                                            JOIN media_blobs mb ON mb.hash = cm.media_hash
                                            WHERE cm.clip_id = c.id), 0)
                     FROM clips c
                     WHERE c.kind = 'image'
                       AND c.pinned = 0
                       AND NOT EXISTS (SELECT 1 FROM session_clips sc WHERE sc.clip_id = c.id)
                     ORDER BY c.latest_ms ASC, c.id ASC",
                )?;
                stmt.query_map([], |r| {
                    Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?.max(0) as u64))
                })?
                .collect::<Result<Vec<_>, _>>()?
            };
            if !victims.is_empty() {
                let tx = self
                    .conn
                    .transaction_with_behavior(TransactionBehavior::Immediate)?;
                for (id, bytes) in victims {
                    if current_media <= quota_bytes {
                        break;
                    }
                    if Self::delete_clip_in_tx(&tx, ClipId(id as u64))?.is_some() {
                        removed_clips += 1;
                        current_media = current_media.saturating_sub(bytes);
                    }
                }
                tx.commit()?;
            }
        }

        if removed_clips > 0 {
            let _ = self.reconcile_media(&HashSet::new());
            let _ = self.checkpoint_passive();
        }
        let after_bytes = self.get_storage_usage()?.media_bytes;
        Ok(PruneReport {
            removed_clips,
            freed_bytes: before_bytes.saturating_sub(after_bytes),
        })
    }
}
