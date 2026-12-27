//! LAN QR Share IPC handlers (`StartLanShareSend`, `StartLanShareReceive`, `ExtendLanShareTtl`,
//! `CommitLanReceivedItem`, `CommitAllLanReceivedItems`, `DiscardLanReceivedItem`, `StopLanShare`)
//! extracted from `ipc.rs` and routed through the shared `run_admitted` admission seam.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use clipvaz_core::{ClipId, ClipKind};
use clipvaz_protocol::{
    LanReceivedItemDto, LanReceivedItemKind, Reply, ReplyEnvelope, WireErrorCode,
};

use crate::admission::ReplayTracker;
use crate::ipc::{
    AdmitSpec, DaemonState, OP_TAG_LAN_COMMIT_ALL, OP_TAG_LAN_COMMIT_ITEM, OP_TAG_LAN_DISCARD_ITEM,
    OP_TAG_LAN_SHARE_EXTEND, OP_TAG_LAN_SHARE_RECEIVE, OP_TAG_LAN_SHARE_SEND,
    OP_TAG_LAN_SHARE_STOP, build_lan_send_payload_for_clip, mutation_fingerprint, run_admitted,
};
use crate::lan_share::{
    LAN_SHARE_TTL_SECS, LanReceivedPayload, LanShareSnapshot, MAX_RECEIVE_ITEMS_PER_SESSION,
};
use crate::sensitive_ram::is_ram_sensitive_id;
use crate::storage::{CaptureInput, FormatPart, Store};

const MAX_STAGING_TOTAL_BYTES: u64 = 100 * 1024 * 1024;
const MAX_LAN_RECEIVED_FILES: usize = 64;
const MAX_LAN_RECEIVED_BYTES: u64 = 256 * 1024 * 1024;

struct StagedLanItem {
    dto: LanReceivedItemDto,
    text_body: Option<String>,
    file_path: Option<PathBuf>,
}

/// In-memory staging queue for items received from a phone during a `/receive` session.
/// Items stay out of Clipvaz History & Windows clipboard until explicitly added by the user.
pub(crate) struct LanReceiveStaging {
    next_id: u64,
    total_bytes: u64,
    items: Vec<StagedLanItem>,
}

impl Default for LanReceiveStaging {
    fn default() -> Self {
        Self {
            next_id: 1,
            total_bytes: 0,
            items: Vec::new(),
        }
    }
}

impl LanReceiveStaging {
    pub(crate) fn snapshot_dtos(&self) -> Vec<LanReceivedItemDto> {
        self.items.iter().map(|it| it.dto.clone()).collect()
    }

    /// Removes all staged items and deletes uncommitted temp files from disk.
    pub(crate) fn clear_and_remove_uncommitted(&mut self) {
        for item in self.items.drain(..) {
            if !item.dto.committed
                && let Some(path) = item.file_path
            {
                let _ = fs::remove_file(path);
            }
        }
        self.total_bytes = 0;
    }

    fn push_text(&mut self, text: String, now_ms: i64) -> Result<u64, &'static str> {
        if self.items.len() >= MAX_RECEIVE_ITEMS_PER_SESSION as usize {
            return Err("Session item limit reached (32). Start a new session on your PC.");
        }
        let size = text.len() as u64;
        if self.total_bytes.saturating_add(size) > MAX_STAGING_TOTAL_BYTES {
            return Err("Session total size limit reached (100 MB).");
        }
        let id = self.next_id;
        self.next_id = self.next_id.saturating_add(1);
        let preview = compact_preview(&text, 140);
        self.items.push(StagedLanItem {
            dto: LanReceivedItemDto {
                item_id: id,
                kind: LanReceivedItemKind::Text,
                label: "Text snippet".to_owned(),
                preview,
                size_bytes: size,
                received_at_ms: now_ms,
                committed: false,
            },
            text_body: Some(text),
            file_path: None,
        });
        self.total_bytes = self.total_bytes.saturating_add(size);
        Ok(id)
    }

    fn push_file(
        &mut self,
        filename: String,
        staged_path: PathBuf,
        size: u64,
        now_ms: i64,
    ) -> Result<u64, &'static str> {
        if self.items.len() >= MAX_RECEIVE_ITEMS_PER_SESSION as usize {
            let _ = fs::remove_file(&staged_path);
            return Err("Session item limit reached (32). Start a new session on your PC.");
        }
        if self.total_bytes.saturating_add(size) > MAX_STAGING_TOTAL_BYTES {
            let _ = fs::remove_file(&staged_path);
            return Err("Session total size limit reached (100 MB).");
        }
        let id = self.next_id;
        self.next_id = self.next_id.saturating_add(1);
        let label: String = filename.chars().take(96).collect();
        let preview = format_bytes_short(size);
        self.items.push(StagedLanItem {
            dto: LanReceivedItemDto {
                item_id: id,
                kind: LanReceivedItemKind::File,
                label,
                preview,
                size_bytes: size,
                received_at_ms: now_ms,
                committed: false,
            },
            text_body: None,
            file_path: Some(staged_path),
        });
        self.total_bytes = self.total_bytes.saturating_add(size);
        Ok(id)
    }

    fn discard(&mut self, item_id: u64) -> Result<(), WireErrorCode> {
        let Some(pos) = self.items.iter().position(|it| it.dto.item_id == item_id) else {
            return Err(WireErrorCode::NotFound);
        };
        if self.items[pos].dto.committed {
            self.items.remove(pos);
            return Ok(());
        }
        let item = self.items.remove(pos);
        self.total_bytes = self.total_bytes.saturating_sub(item.dto.size_bytes);
        if let Some(path) = item.file_path {
            let _ = fs::remove_file(path);
        }
        Ok(())
    }
}

fn compact_preview(text: &str, max_chars: usize) -> String {
    let flat: String = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut out: String = flat.chars().take(max_chars).collect();
    if flat.chars().count() > max_chars {
        out.push('…');
    }
    out
}

fn format_bytes_short(bytes: u64) -> String {
    if bytes < 1024 {
        format!("{bytes} B")
    } else if bytes < 1024 * 1024 {
        format!("{:.1} KB", bytes as f64 / 1024.0)
    } else {
        format!("{:.2} MB", bytes as f64 / (1024.0 * 1024.0))
    }
}

pub(crate) fn status_reply(
    nonce: u64,
    rev: u64,
    snap: LanShareSnapshot,
    state: &DaemonState,
    reply_with: &impl Fn(u64, u64, Reply) -> ReplyEnvelope,
) -> ReplyEnvelope {
    let received_items = state
        .lan_staging
        .lock()
        .map(|s| s.snapshot_dtos())
        .unwrap_or_default();
    reply_with(
        nonce,
        rev,
        Reply::LanShareStatus {
            active: snap.active,
            mode: snap.mode,
            url: snap.url,
            expires_at_ms: snap.expires_at_ms,
            transfer_count: snap.transfer_count,
            active_upload: snap.active_upload,
            received_items,
        },
    )
}

pub(crate) fn handle_start_lan_share_send(
    sequence: u64,
    clip_id: u64,
    tracker: &mut ReplayTracker,
    state: &DaemonState,
    reply_with: impl Fn(u64, u64, Reply) -> ReplyEnvelope,
    nonce: u64,
) -> ReplyEnvelope {
    let error =
        |code: WireErrorCode| reply_with(nonce, state.current_revision(), Reply::Error { code });
    if clip_id == 0 || is_ram_sensitive_id(clip_id) {
        return error(WireErrorCode::InvalidInput);
    }
    let fp = mutation_fingerprint(OP_TAG_LAN_SHARE_SEND, clip_id, 0);
    let res = run_admitted(
        AdmitSpec {
            sequence,
            op_tag: OP_TAG_LAN_SHARE_SEND,
            fingerprint: fp,
            advance_rev: true,
        },
        tracker,
        state,
        |_rev, _op| state.lan_share.status(),
        |_op| {
            let payload = build_lan_send_payload_for_clip(state, ClipId(clip_id))?;
            state
                .lan_share
                .start_send(payload, LAN_SHARE_TTL_SECS)
                .map_err(|_| WireErrorCode::Unavailable)
        },
    );
    match res {
        Ok((rev, snap)) => status_reply(nonce, rev, snap, state, &reply_with),
        Err(code) => error(code),
    }
}

pub(crate) fn handle_start_lan_share_receive(
    sequence: u64,
    tracker: &mut ReplayTracker,
    state: &DaemonState,
    reply_with: impl Fn(u64, u64, Reply) -> ReplyEnvelope,
    nonce: u64,
) -> ReplyEnvelope {
    let error =
        |code: WireErrorCode| reply_with(nonce, state.current_revision(), Reply::Error { code });
    let fp = mutation_fingerprint(OP_TAG_LAN_SHARE_RECEIVE, 1, 0);
    let res = run_admitted(
        AdmitSpec {
            sequence,
            op_tag: OP_TAG_LAN_SHARE_RECEIVE,
            fingerprint: fp,
            advance_rev: true,
        },
        tracker,
        state,
        |_rev, _op| state.lan_share.status(),
        |_op| {
            if let Ok(mut staging) = state.lan_staging.lock() {
                staging.clear_and_remove_uncommitted();
            }
            let store_arc = Arc::clone(&state.store);
            let staging_arc = Arc::clone(&state.lan_staging);
            let pat_arc = Arc::clone(&state.ignore_patterns);
            let paused_until_arc: Arc<AtomicI64> = Arc::clone(&state.paused_until_ms);
            state
                .lan_share
                .start_receive(LAN_SHARE_TTL_SECS, move |received| {
                    if paused_until_arc.load(Ordering::Acquire) > unix_now_ms() {
                        return Err("Capture is paused on your PC");
                    }
                    let now_ms = unix_now_ms();
                    match received {
                        LanReceivedPayload::Text(text) => {
                            let patterns = pat_arc.read().map(|g| g.clone()).unwrap_or_default();
                            if crate::capture_policy::should_ignore_text_content(&text, &patterns) {
                                return Err("Text matched an ignore rule on your PC");
                            }
                            if clipvaz_core::sensitive::detect_sensitive(&text).is_some() {
                                return Err("Blocked: looks like sensitive data");
                            }
                            let mut staging = staging_arc
                                .lock()
                                .map_err(|_| "Clipvaz staging queue is busy - retry")?;
                            staging.push_text(text, now_ms).map(|_| ())
                        }
                        LanReceivedPayload::Binary { filename, bytes } => {
                            let recv_dir = match store_arc.lock() {
                                Ok(s) => lan_received_dir(&s),
                                Err(_) => return Err("Clipvaz storage is busy - retry"),
                            };
                            let stage_dir = recv_dir.join("staging");
                            if fs::create_dir_all(&stage_dir).is_err() {
                                return Err("Could not create receive staging folder on PC");
                            }
                            prune_stale_uploads(&recv_dir);
                            let safe_name =
                                clipvaz_core::zip_write::sanitize_zip_entry_name(&filename, 0);
                            let seq_tag = format!("{now_ms}-{safe_name}");
                            let dest = stage_dir.join(&seq_tag);
                            let part = stage_dir.join(format!("{seq_tag}.part"));
                            if fs::write(&part, &bytes).is_err() {
                                let _ = fs::remove_file(&part);
                                return Err("Could not write uploaded file on PC");
                            }
                            if fs::rename(&part, &dest).is_err() {
                                let _ = fs::remove_file(&part);
                                return Err("Could not finalize uploaded file on PC");
                            }
                            let Ok(mut staging) = staging_arc.lock() else {
                                let _ = fs::remove_file(&dest);
                                return Err("Clipvaz staging queue is busy - retry");
                            };
                            staging
                                .push_file(safe_name, dest, bytes.len() as u64, now_ms)
                                .map(|_| ())
                        }
                    }
                })
                .map_err(|_| WireErrorCode::Unavailable)
        },
    );
    match res {
        Ok((rev, snap)) => status_reply(nonce, rev, snap, state, &reply_with),
        Err(code) => error(code),
    }
}

pub(crate) fn handle_extend_lan_share_ttl(
    sequence: u64,
    add_secs: u64,
    tracker: &mut ReplayTracker,
    state: &DaemonState,
    reply_with: impl Fn(u64, u64, Reply) -> ReplyEnvelope,
    nonce: u64,
) -> ReplyEnvelope {
    let error =
        |code: WireErrorCode| reply_with(nonce, state.current_revision(), Reply::Error { code });
    let fp = mutation_fingerprint(OP_TAG_LAN_SHARE_EXTEND, add_secs, 0);
    let res = run_admitted(
        AdmitSpec {
            sequence,
            op_tag: OP_TAG_LAN_SHARE_EXTEND,
            fingerprint: fp,
            advance_rev: false,
        },
        tracker,
        state,
        |_rev, _op| state.lan_share.status(),
        |_op| {
            state
                .lan_share
                .extend_ttl(add_secs)
                .ok_or(WireErrorCode::NotFound)
        },
    );
    match res {
        Ok((rev, snap)) => status_reply(nonce, rev, snap, state, &reply_with),
        Err(code) => error(code),
    }
}

pub(crate) fn handle_commit_lan_received_item(
    sequence: u64,
    item_id: u64,
    copy_to_clipboard: bool,
    tracker: &mut ReplayTracker,
    state: &DaemonState,
    reply_with: impl Fn(u64, u64, Reply) -> ReplyEnvelope,
    nonce: u64,
) -> ReplyEnvelope {
    let error =
        |code: WireErrorCode| reply_with(nonce, state.current_revision(), Reply::Error { code });
    let fp = mutation_fingerprint(OP_TAG_LAN_COMMIT_ITEM, item_id, u8::from(copy_to_clipboard));
    let res = run_admitted(
        AdmitSpec {
            sequence,
            op_tag: OP_TAG_LAN_COMMIT_ITEM,
            fingerprint: fp,
            advance_rev: true,
        },
        tracker,
        state,
        |_rev, _op| state.lan_share.status(),
        |op_id| {
            let copied = commit_single_staged_item(state, item_id, op_id, copy_to_clipboard)?;
            let _ = copied;
            Ok(state.lan_share.status())
        },
    );
    match res {
        Ok((rev, snap)) => status_reply(nonce, rev, snap, state, &reply_with),
        Err(code) => error(code),
    }
}

pub(crate) fn handle_commit_all_lan_received_items(
    sequence: u64,
    tracker: &mut ReplayTracker,
    state: &DaemonState,
    reply_with: impl Fn(u64, u64, Reply) -> ReplyEnvelope,
    nonce: u64,
) -> ReplyEnvelope {
    let error =
        |code: WireErrorCode| reply_with(nonce, state.current_revision(), Reply::Error { code });
    let fp = mutation_fingerprint(OP_TAG_LAN_COMMIT_ALL, 1, 0);
    let res = run_admitted(
        AdmitSpec {
            sequence,
            op_tag: OP_TAG_LAN_COMMIT_ALL,
            fingerprint: fp,
            advance_rev: true,
        },
        tracker,
        state,
        |_rev, _op| state.lan_share.status(),
        |op_id| {
            let pending_ids: Vec<u64> = state
                .lan_staging
                .lock()
                .map_err(|_| WireErrorCode::Unavailable)?
                .items
                .iter()
                .filter(|it| !it.dto.committed)
                .map(|it| it.dto.item_id)
                .collect();
            for id in pending_ids {
                let _ = commit_single_staged_item(state, id, op_id, false)?;
            }
            Ok(state.lan_share.status())
        },
    );
    match res {
        Ok((rev, snap)) => status_reply(nonce, rev, snap, state, &reply_with),
        Err(code) => error(code),
    }
}

pub(crate) fn handle_discard_lan_received_item(
    sequence: u64,
    item_id: u64,
    tracker: &mut ReplayTracker,
    state: &DaemonState,
    reply_with: impl Fn(u64, u64, Reply) -> ReplyEnvelope,
    nonce: u64,
) -> ReplyEnvelope {
    let error =
        |code: WireErrorCode| reply_with(nonce, state.current_revision(), Reply::Error { code });
    let fp = mutation_fingerprint(OP_TAG_LAN_DISCARD_ITEM, item_id, 0);
    let res = run_admitted(
        AdmitSpec {
            sequence,
            op_tag: OP_TAG_LAN_DISCARD_ITEM,
            fingerprint: fp,
            advance_rev: false,
        },
        tracker,
        state,
        |_rev, _op| state.lan_share.status(),
        |_op| {
            let mut staging = state
                .lan_staging
                .lock()
                .map_err(|_| WireErrorCode::Unavailable)?;
            staging.discard(item_id)?;
            Ok(state.lan_share.status())
        },
    );
    match res {
        Ok((rev, snap)) => status_reply(nonce, rev, snap, state, &reply_with),
        Err(code) => error(code),
    }
}

pub(crate) fn handle_stop_lan_share(
    sequence: u64,
    tracker: &mut ReplayTracker,
    state: &DaemonState,
    reply_with: impl Fn(u64, u64, Reply) -> ReplyEnvelope,
    nonce: u64,
) -> ReplyEnvelope {
    let error =
        |code: WireErrorCode| reply_with(nonce, state.current_revision(), Reply::Error { code });
    let fp = mutation_fingerprint(OP_TAG_LAN_SHARE_STOP, 1, 0);
    let res = run_admitted(
        AdmitSpec {
            sequence,
            op_tag: OP_TAG_LAN_SHARE_STOP,
            fingerprint: fp,
            advance_rev: true,
        },
        tracker,
        state,
        |_rev, op| op,
        |op| {
            state.lan_share.stop();
            if let Ok(mut staging) = state.lan_staging.lock() {
                staging.clear_and_remove_uncommitted();
            }
            Ok(op)
        },
    );
    match res {
        Ok((rev, operation_id)) => reply_with(nonce, rev, Reply::MutationOk { operation_id }),
        Err(code) => error(code),
    }
}

fn commit_single_staged_item(
    state: &DaemonState,
    item_id: u64,
    op_id: u64,
    copy_to_clipboard: bool,
) -> Result<bool, WireErrorCode> {
    let (kind, text_opt, staged_path_opt, label, already_committed) = {
        let staging = state
            .lan_staging
            .lock()
            .map_err(|_| WireErrorCode::Unavailable)?;
        let Some(item) = staging.items.iter().find(|it| it.dto.item_id == item_id) else {
            return Err(WireErrorCode::NotFound);
        };
        (
            item.dto.kind,
            item.text_body.clone(),
            item.file_path.clone(),
            item.dto.label.clone(),
            item.dto.committed,
        )
    };

    match kind {
        LanReceivedItemKind::Text => {
            let text = text_opt.ok_or(WireErrorCode::NotFound)?;
            if !already_committed {
                let now_ms = unix_now_ms();
                let formats = [FormatPart {
                    tag: "CF_UNICODETEXT",
                    bytes: text.as_bytes(),
                }];
                let mut store = state.store.lock().map_err(|_| WireErrorCode::Unavailable)?;
                store
                    .capture_with_html(
                        CaptureInput {
                            kind: ClipKind::Text,
                            complete: true,
                            body: &text,
                            formats: &formats,
                            source_app: Some("lan-share"),
                            captured_ms: now_ms,
                            is_sensitive: false,
                        },
                        None,
                    )
                    .map_err(|_| WireErrorCode::Unavailable)?;
                drop(store);
                if let Ok(mut staging) = state.lan_staging.lock()
                    && let Some(item) = staging
                        .items
                        .iter_mut()
                        .find(|it| it.dto.item_id == item_id)
                {
                    item.dto.committed = true;
                }
            }
            if copy_to_clipboard {
                let obs = unsafe {
                    windows_sys::Win32::System::DataExchange::GetClipboardSequenceNumber()
                };
                let _ = crate::paste::copy_text_safe(op_id, &text, obs, &state.self_copies);
            }
            Ok(true)
        }
        LanReceivedItemKind::File => {
            let current_path = staged_path_opt.ok_or(WireErrorCode::NotFound)?;
            let final_path = if already_committed {
                current_path
            } else {
                let mut store = state.store.lock().map_err(|_| WireErrorCode::Unavailable)?;
                let recv_dir = lan_received_dir(&store);
                let _ = fs::create_dir_all(&recv_dir);
                let now_ms = unix_now_ms();
                let safe_name = clipvaz_core::zip_write::sanitize_zip_entry_name(&label, 0);
                let dest = recv_dir.join(format!("{now_ms}-{safe_name}"));
                let promoted = if fs::rename(&current_path, &dest).is_ok() {
                    dest
                } else {
                    current_path
                };
                let path_str = promoted.to_string_lossy().into_owned();
                let formats = [FormatPart {
                    tag: "CF_HDROP",
                    bytes: path_str.as_bytes(),
                }];
                store
                    .capture_with_html(
                        CaptureInput {
                            kind: ClipKind::FileList,
                            complete: true,
                            body: &path_str,
                            formats: &formats,
                            source_app: Some("lan-share"),
                            captured_ms: now_ms,
                            is_sensitive: false,
                        },
                        None,
                    )
                    .map_err(|_| WireErrorCode::Unavailable)?;
                drop(store);
                if let Ok(mut staging) = state.lan_staging.lock()
                    && let Some(item) = staging
                        .items
                        .iter_mut()
                        .find(|it| it.dto.item_id == item_id)
                {
                    item.dto.committed = true;
                    item.file_path = Some(promoted.clone());
                }
                promoted
            };
            if copy_to_clipboard {
                let obs = unsafe {
                    windows_sys::Win32::System::DataExchange::GetClipboardSequenceNumber()
                };
                let paths = vec![final_path.to_string_lossy().into_owned()];
                let _ = crate::paste::copy_file_list_safe(op_id, &paths, obs, &state.self_copies);
            }
            Ok(true)
        }
    }
}

fn lan_received_dir(store: &Store) -> PathBuf {
    store
        .db_path()
        .parent()
        .map(|p| p.join("lan-received"))
        .unwrap_or_else(|| std::env::temp_dir().join("clipvaz-lan-received"))
}

fn prune_stale_uploads(recv_dir: &Path) {
    let Ok(entries) = fs::read_dir(recv_dir) else {
        return;
    };
    let mut kept: Vec<(PathBuf, u64, SystemTime)> = Vec::new();
    for entry in entries.flatten() {
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        if !meta.is_file() {
            continue;
        }
        let mod_t = meta.modified().unwrap_or(UNIX_EPOCH);
        if mod_t.elapsed().is_ok_and(|age| age.as_secs() > 86_400) {
            let _ = fs::remove_file(entry.path());
            continue;
        }
        kept.push((entry.path(), meta.len(), mod_t));
    }
    kept.sort_by_key(|(_, _, t)| *t);
    let mut total_bytes: u64 = kept.iter().map(|(_, sz, _)| *sz).sum();
    let mut remaining = kept.len();
    for (path, sz, _) in kept {
        if remaining <= MAX_LAN_RECEIVED_FILES && total_bytes <= MAX_LAN_RECEIVED_BYTES {
            break;
        }
        if fs::remove_file(path).is_ok() {
            remaining = remaining.saturating_sub(1);
            total_bytes = total_bytes.saturating_sub(sz);
        }
    }
}

fn unix_now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prune_stale_uploads_caps_file_count_oldest_first() {
        let dir = std::env::temp_dir().join(format!(
            "clipvaz_lan_prune_{}_{}",
            std::process::id(),
            unix_now_ms()
        ));
        let _ = fs::create_dir_all(&dir);
        for i in 0..(MAX_LAN_RECEIVED_FILES + 4) {
            let _ = fs::write(dir.join(format!("f_{i:03}.bin")), b"x");
        }
        prune_stale_uploads(&dir);
        let count = fs::read_dir(&dir).unwrap().count();
        assert_eq!(count, MAX_LAN_RECEIVED_FILES);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn staging_push_discard_and_clear_clean_up_uncommitted_files() {
        let dir = std::env::temp_dir().join(format!(
            "clipvaz_lan_stage_{}_{}",
            std::process::id(),
            unix_now_ms()
        ));
        let _ = fs::create_dir_all(&dir);
        let f1 = dir.join("one.bin");
        let f2 = dir.join("two.bin");
        fs::write(&f1, b"abc").unwrap();
        fs::write(&f2, b"defg").unwrap();

        let mut staging = LanReceiveStaging::default();
        let id_txt = staging.push_text("hello world".to_owned(), 100).unwrap();
        let id_f1 = staging
            .push_file("one.bin".to_owned(), f1.clone(), 3, 101)
            .unwrap();
        let _id_f2 = staging
            .push_file("two.bin".to_owned(), f2.clone(), 4, 102)
            .unwrap();
        assert_eq!(staging.snapshot_dtos().len(), 3);
        assert_eq!(staging.total_bytes, 18);

        staging.discard(id_f1).unwrap();
        assert!(!f1.exists());
        assert_eq!(staging.snapshot_dtos().len(), 2);
        assert!(staging.snapshot_dtos().iter().any(|d| d.item_id == id_txt));

        staging.clear_and_remove_uncommitted();
        assert!(!f2.exists());
        assert!(staging.snapshot_dtos().is_empty());
        assert_eq!(staging.total_bytes, 0);
        let _ = fs::remove_dir_all(&dir);
    }
}
