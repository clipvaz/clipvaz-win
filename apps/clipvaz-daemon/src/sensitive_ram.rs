//! Bounded RAM-only store for auto-detected sensitive clipboard items (`P4-01`, `FR-23`).
//! Never writes to SQLite, FTS5, media blobs, temp files, or logs (`AC-23.1`, `AC-23.7`, `NEG-34`).
//! Enforces a 60 s TTL and paste-confirmed one-time removal.

use std::collections::VecDeque;

use clipvaz_core::sensitive::{
    MAX_RAM_SENSITIVE_ITEMS, RAM_ONLY_TTL_MS, SensitiveKind, mask_sensitive_preview,
};
use clipvaz_protocol::{ClipSummaryDto, WireClipKind};

/// High-bit ID namespace so RAM-only sensitive IDs never collide with SQLite `clips.id`.
pub const RAM_CLIP_ID_BASE: u64 = 1u64 << 62;

pub fn is_ram_sensitive_id(id: u64) -> bool {
    id >= RAM_CLIP_ID_BASE
}

struct RamSensitiveEntry {
    id: u64,
    masked_preview: String,
    secret_body: String,
    source_app: Option<String>,
    workspace_id: String,
    captured_ms: i64,
    expires_ms: i64,
}

impl Drop for RamSensitiveEntry {
    fn drop(&mut self) {
        // SAFETY: writing ASCII zeroes preserves valid UTF-8 for `String`.
        unsafe {
            crate::crypto::zeroize_bytes(self.secret_body.as_bytes_mut());
        }
    }
}

/// Bounded FIFO ring of RAM-only sensitive items with automatic 60 s expiry.
pub struct RamSensitiveStore {
    next_id: u64,
    entries: VecDeque<RamSensitiveEntry>,
}

impl Default for RamSensitiveStore {
    fn default() -> Self {
        Self {
            next_id: RAM_CLIP_ID_BASE,
            entries: VecDeque::new(),
        }
    }
}

impl RamSensitiveStore {
    /// Removes all entries whose TTL has elapsed at `now_ms`.
    pub fn prune_expired(&mut self, now_ms: i64) {
        self.entries.retain(|e| now_ms < e.expires_ms);
    }

    /// Inserts or refreshes a RAM-only sensitive item and returns its synthetic ID.
    pub fn insert(
        &mut self,
        secret_body: String,
        kind: SensitiveKind,
        source_app: Option<String>,
        workspace_id: &str,
        now_ms: i64,
    ) -> u64 {
        self.prune_expired(now_ms);
        // Deduplicate identical active secret in RAM within the same workspace by refreshing its TTL.
        if let Some(pos) = self
            .entries
            .iter()
            .position(|e| e.secret_body == secret_body && e.workspace_id == workspace_id)
            && let Some(mut existing) = self.entries.remove(pos)
        {
            existing.captured_ms = now_ms;
            existing.expires_ms = now_ms.saturating_add(RAM_ONLY_TTL_MS);
            existing.source_app = source_app;
            let id = existing.id;
            self.entries.push_front(existing);
            return id;
        }
        while self.entries.len() >= MAX_RAM_SENSITIVE_ITEMS {
            self.entries.pop_back();
        }
        let id = self.next_id;
        self.next_id = self.next_id.saturating_add(1);
        let masked_preview = mask_sensitive_preview(&secret_body, kind);
        self.entries.push_front(RamSensitiveEntry {
            id,
            masked_preview,
            secret_body,
            source_app,
            workspace_id: workspace_id.to_owned(),
            captured_ms: now_ms,
            expires_ms: now_ms.saturating_add(RAM_ONLY_TTL_MS),
        });
        id
    }

    /// Returns masked summaries for active non-expired RAM-only items in `active_workspace_id`.
    pub fn list_summaries(
        &mut self,
        now_ms: i64,
        active_workspace_id: &str,
    ) -> Vec<ClipSummaryDto> {
        self.prune_expired(now_ms);
        self.entries
            .iter()
            .filter(|e| e.workspace_id == active_workspace_id)
            .map(|e| ClipSummaryDto {
                id: e.id,
                kind: WireClipKind::Text,
                preview: e.masked_preview.clone(),
                pinned: false,
                use_count: 1,
                latest_ms: e.captured_ms,
                is_sensitive: true,
                source_app: e.source_app.clone(),
                source_ref: None,
                source_title: None,
                note: None,
                workspace_id: e.workspace_id.clone(),
                is_global: false,
                semantic_hint: None,
            })
            .collect()
    }

    /// Peeks the secret body for an explicitly confirmed paste without removing until published.
    pub fn get_secret(&mut self, id: u64, now_ms: i64) -> Option<String> {
        self.prune_expired(now_ms);
        self.entries
            .iter()
            .find(|e| e.id == id)
            .map(|e| e.secret_body.clone())
    }

    /// Removes one RAM-only item (used for delete and paste-confirmed removal).
    pub fn remove(&mut self, id: u64) -> bool {
        if let Some(pos) = self.entries.iter().position(|e| e.id == id) {
            self.entries.remove(pos);
            true
        } else {
            false
        }
    }

    /// Clears all RAM-only items immediately (used by `ClearHistory`).
    pub fn clear(&mut self) {
        self.entries.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ram_store_masks_expires_at_60s_and_removes_on_take() {
        let mut store = RamSensitiveStore::default();
        let id = store.insert(
            "sk-proj-1234567890abcdef9a3f".to_owned(),
            SensitiveKind::ApiKey,
            Some("code.exe".to_owned()),
            "default",
            10_000,
        );
        assert!(is_ram_sensitive_id(id));

        let rows = store.list_summaries(20_000, "default");
        assert_eq!(rows.len(), 1);
        assert!(rows[0].is_sensitive);
        assert_eq!(rows[0].preview, "sk-proj-••••9a3f");
        assert!(
            store.list_summaries(20_000, "work").is_empty(),
            "RAM sensitive items must stay isolated per workspace"
        );

        // Secret is readable before expiry and removed cleanly.
        assert_eq!(
            store.get_secret(id, 69_999).as_deref(),
            Some("sk-proj-1234567890abcdef9a3f")
        );
        assert!(store.remove(id));
        assert!(store.list_summaries(20_000, "default").is_empty());

        // TTL expiry at exactly captured_ms + 60_000 ms.
        let id2 = store.insert(
            "ghp_1234567890abcdef1234567890".to_owned(),
            SensitiveKind::ApiKey,
            None,
            "default",
            100_000,
        );
        assert!(store.get_secret(id2, 159_999).is_some());
        assert!(store.get_secret(id2, 160_000).is_none());
        assert!(store.list_summaries(160_000, "default").is_empty());
    }
}
