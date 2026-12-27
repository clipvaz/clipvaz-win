//! History list, search, pin, delete, clear, and FTS repair IPC handlers extracted from `ipc.rs`.

use clipvaz_core::ClipId;
use clipvaz_protocol::{
    ClipCursor, ClipSummaryDto, MAX_QUERY_BYTES, MAX_SOURCE_APP_BYTES, Reply, ReplyEnvelope,
    WireErrorCode,
};

use crate::admission::ReplayTracker;
use crate::ipc::{
    AdmitSpec, DaemonState, OP_TAG_CLEAR_HISTORY, OP_TAG_DELETE_CLIP, OP_TAG_REPAIR_FTS,
    OP_TAG_SET_PINNED, map_storage_error, mutation_fingerprint, run_admitted, run_mutation,
    summary_to_dto, validate_page_limit,
};
use crate::sensitive_ram::is_ram_sensitive_id;
use crate::storage::SearchQuery;

fn validate_limit_err(limit: u32) -> Result<u32, WireErrorCode> {
    validate_page_limit(limit).ok_or(if limit == 0 {
        WireErrorCode::InvalidInput
    } else {
        WireErrorCode::LimitExceeded
    })
}

pub(crate) fn handle_list_clips(
    limit: u32,
    state: &DaemonState,
    reply_with: impl Fn(u64, u64, Reply) -> ReplyEnvelope,
    nonce: u64,
) -> ReplyEnvelope {
    let error =
        |code: WireErrorCode| reply_with(nonce, state.current_revision(), Reply::Error { code });
    let limit = match validate_limit_err(limit) {
        Ok(l) => l,
        Err(c) => return error(c),
    };
    let Ok(store) = state.store.lock() else {
        return error(WireErrorCode::Unavailable);
    };
    let rev = state.current_revision();
    match store.search(&SearchQuery {
        limit,
        ..Default::default()
    }) {
        Ok(rows) => {
            let db_items: Vec<ClipSummaryDto> = rows.into_iter().map(summary_to_dto).collect();
            let items = state.merge_ram_sensitive_into(
                db_items,
                limit,
                &store.get_active_workspace_id(),
                store.get_presentation_state().active,
            );
            reply_with(nonce, rev, Reply::ClipsPage { items })
        }
        Err(err) => error(map_storage_error(&err)),
    }
}

pub(crate) fn handle_list_clips_most_used(
    limit: u32,
    state: &DaemonState,
    reply_with: impl Fn(u64, u64, Reply) -> ReplyEnvelope,
    nonce: u64,
) -> ReplyEnvelope {
    let error =
        |code: WireErrorCode| reply_with(nonce, state.current_revision(), Reply::Error { code });
    let limit = match validate_limit_err(limit) {
        Ok(l) => l,
        Err(c) => return error(c),
    };
    let Ok(store) = state.store.lock() else {
        return error(WireErrorCode::Unavailable);
    };
    let rev = state.current_revision();
    match store.list_most_used(limit as usize) {
        Ok(rows) => {
            let items: Vec<ClipSummaryDto> = rows.into_iter().map(summary_to_dto).collect();
            reply_with(nonce, rev, Reply::ClipsPage { items })
        }
        Err(err) => error(map_storage_error(&err)),
    }
}

pub(crate) fn handle_list_clips_after(
    limit: u32,
    cursor: Option<ClipCursor>,
    state: &DaemonState,
    reply_with: impl Fn(u64, u64, Reply) -> ReplyEnvelope,
    nonce: u64,
) -> ReplyEnvelope {
    let error =
        |code: WireErrorCode| reply_with(nonce, state.current_revision(), Reply::Error { code });
    let limit = match validate_limit_err(limit) {
        Ok(l) => l,
        Err(c) => return error(c),
    };
    let Ok(store) = state.store.lock() else {
        return error(WireErrorCode::Unavailable);
    };
    let rev = state.current_revision();
    let cur = cursor.map(|c| (c.latest_ms, c.id));
    match store.list_recent_cursor(limit as usize, cur) {
        Ok((rows, has_more)) => {
            let next_cursor = rows.last().map(|r| ClipCursor {
                pinned: r.pinned,
                latest_ms: r.latest_ms,
                id: r.id.0,
            });
            let db_items: Vec<ClipSummaryDto> = rows.into_iter().map(summary_to_dto).collect();
            let items = if cursor.is_none() {
                state.merge_ram_sensitive_into(
                    db_items,
                    limit,
                    &store.get_active_workspace_id(),
                    store.get_presentation_state().active,
                )
            } else {
                db_items
            };
            reply_with(
                nonce,
                rev,
                Reply::ClipsPageCursor {
                    items,
                    has_more,
                    next_cursor,
                },
            )
        }
        Err(err) => error(map_storage_error(&err)),
    }
}

pub(crate) fn handle_list_clips_page(
    limit: u32,
    offset: u32,
    state: &DaemonState,
    reply_with: impl Fn(u64, u64, Reply) -> ReplyEnvelope,
    nonce: u64,
) -> ReplyEnvelope {
    let error =
        |code: WireErrorCode| reply_with(nonce, state.current_revision(), Reply::Error { code });
    let limit = match validate_limit_err(limit) {
        Ok(l) => l,
        Err(c) => return error(c),
    };
    if offset > 10_000 {
        return error(WireErrorCode::LimitExceeded);
    }
    let Ok(store) = state.store.lock() else {
        return error(WireErrorCode::Unavailable);
    };
    let rev = state.current_revision();
    match store.list_recent_paged(limit as usize, offset as usize) {
        Ok((rows, has_more)) => {
            let db_items: Vec<ClipSummaryDto> = rows.into_iter().map(summary_to_dto).collect();
            let items = if offset == 0 {
                state.merge_ram_sensitive_into(
                    db_items,
                    limit,
                    &store.get_active_workspace_id(),
                    store.get_presentation_state().active,
                )
            } else {
                db_items
            };
            reply_with(nonce, rev, Reply::ClipsPagePaged { items, has_more })
        }
        Err(err) => error(map_storage_error(&err)),
    }
}

pub(crate) struct SearchClipsArgs<'a> {
    pub(crate) text: &'a str,
    pub(crate) pinned_only: bool,
    pub(crate) source_app: Option<&'a str>,
    pub(crate) since_ms: Option<i64>,
    pub(crate) limit: u32,
}

pub(crate) fn handle_search_clips(
    args: SearchClipsArgs<'_>,
    state: &DaemonState,
    reply_with: impl Fn(u64, u64, Reply) -> ReplyEnvelope,
    nonce: u64,
) -> ReplyEnvelope {
    let SearchClipsArgs {
        text,
        pinned_only,
        source_app,
        since_ms,
        limit,
    } = args;
    let error =
        |code: WireErrorCode| reply_with(nonce, state.current_revision(), Reply::Error { code });
    if text.len() > MAX_QUERY_BYTES || source_app.is_some_and(|s| s.len() > MAX_SOURCE_APP_BYTES) {
        return error(WireErrorCode::LimitExceeded);
    }
    let limit = match validate_limit_err(limit) {
        Ok(l) => l,
        Err(c) => return error(c),
    };
    let Ok(store) = state.store.lock() else {
        return error(WireErrorCode::Unavailable);
    };
    let rev = state.current_revision();
    match store.search(&SearchQuery {
        text,
        pinned_only,
        source_app,
        since_ms,
        limit,
    }) {
        Ok(rows) => {
            let db_items: Vec<ClipSummaryDto> = rows.into_iter().map(summary_to_dto).collect();
            let items =
                if text.is_empty() && !pinned_only && source_app.is_none() && since_ms.is_none() {
                    state.merge_ram_sensitive_into(
                        db_items,
                        limit,
                        &store.get_active_workspace_id(),
                        store.get_presentation_state().active,
                    )
                } else {
                    db_items
                };
            reply_with(nonce, rev, Reply::ClipsPage { items })
        }
        Err(err) => error(map_storage_error(&err)),
    }
}

pub(crate) fn handle_set_pinned(
    sequence: u64,
    clip_id: u64,
    pinned: bool,
    tracker: &mut ReplayTracker,
    state: &DaemonState,
    reply_with: impl Fn(u64, u64, Reply) -> ReplyEnvelope,
    nonce: u64,
) -> ReplyEnvelope {
    if is_ram_sensitive_id(clip_id) {
        return reply_with(
            nonce,
            state.current_revision(),
            Reply::Error {
                code: WireErrorCode::PermissionDenied,
            },
        );
    }
    let fp = mutation_fingerprint(OP_TAG_SET_PINNED, clip_id, u8::from(pinned));
    match run_mutation(
        nonce,
        sequence,
        OP_TAG_SET_PINNED,
        fp,
        tracker,
        state,
        |s| s.set_pinned(ClipId(clip_id), pinned),
    ) {
        Ok((rev, operation_id)) => reply_with(nonce, rev, Reply::MutationOk { operation_id }),
        Err(code) => reply_with(nonce, state.current_revision(), Reply::Error { code }),
    }
}

pub(crate) fn handle_delete_clip(
    sequence: u64,
    clip_id: u64,
    tracker: &mut ReplayTracker,
    state: &DaemonState,
    reply_with: impl Fn(u64, u64, Reply) -> ReplyEnvelope,
    nonce: u64,
) -> ReplyEnvelope {
    let fp = mutation_fingerprint(OP_TAG_DELETE_CLIP, clip_id, 0);
    let res = if is_ram_sensitive_id(clip_id) {
        run_admitted(
            AdmitSpec {
                sequence,
                op_tag: OP_TAG_DELETE_CLIP,
                fingerprint: fp,
                advance_rev: true,
            },
            tracker,
            state,
            |_rev, op_id| op_id,
            |op_id| {
                let removed = state
                    .ram_sensitive
                    .lock()
                    .is_ok_and(|mut r| r.remove(clip_id));
                if removed {
                    Ok(op_id)
                } else {
                    Err(WireErrorCode::NotFound)
                }
            },
        )
    } else {
        run_mutation(
            nonce,
            sequence,
            OP_TAG_DELETE_CLIP,
            fp,
            tracker,
            state,
            |s| s.delete_clip(ClipId(clip_id)),
        )
    };
    match res {
        Ok((rev, operation_id)) => reply_with(nonce, rev, Reply::MutationOk { operation_id }),
        Err(code) => reply_with(nonce, state.current_revision(), Reply::Error { code }),
    }
}

pub(crate) fn handle_get_clear_impact(
    state: &DaemonState,
    reply_with: impl Fn(u64, u64, Reply) -> ReplyEnvelope,
    nonce: u64,
) -> ReplyEnvelope {
    let error =
        |code: WireErrorCode| reply_with(nonce, state.current_revision(), Reply::Error { code });
    let Ok(store) = state.store.lock() else {
        return error(WireErrorCode::Unavailable);
    };
    let rev = state.current_revision();
    match store.get_clear_impact() {
        Ok((clip_count, pinned_count)) => reply_with(
            nonce,
            rev,
            Reply::ClearImpact {
                clip_count,
                pinned_count,
            },
        ),
        Err(err) => error(map_storage_error(&err)),
    }
}

pub(crate) fn handle_clear_history(
    sequence: u64,
    confirmed_revision: u64,
    tracker: &mut ReplayTracker,
    state: &DaemonState,
    reply_with: impl Fn(u64, u64, Reply) -> ReplyEnvelope,
    nonce: u64,
) -> ReplyEnvelope {
    let fp = mutation_fingerprint(OP_TAG_CLEAR_HISTORY, confirmed_revision, 0);
    match run_admitted(
        AdmitSpec {
            sequence,
            op_tag: OP_TAG_CLEAR_HISTORY,
            fingerprint: fp,
            advance_rev: true,
        },
        tracker,
        state,
        |_rev, op_id| op_id,
        |operation_id| {
            let mut store = state.store.lock().map_err(|_| WireErrorCode::Unavailable)?;
            if state.current_revision() != confirmed_revision {
                return Err(WireErrorCode::Conflict);
            }
            store.clear_history().map_err(|e| map_storage_error(&e))?;
            if let Ok(mut ram) = state.ram_sensitive.lock() {
                ram.clear();
            }
            if let Ok(mut guard) = state.active_paste.lock() {
                *guard = None;
            }
            Ok(operation_id)
        },
    ) {
        Ok((rev, operation_id)) => reply_with(nonce, rev, Reply::MutationOk { operation_id }),
        Err(code) => reply_with(nonce, state.current_revision(), Reply::Error { code }),
    }
}

pub(crate) fn handle_repair_fts(
    sequence: u64,
    tracker: &mut ReplayTracker,
    state: &DaemonState,
    reply_with: impl Fn(u64, u64, Reply) -> ReplyEnvelope,
    nonce: u64,
) -> ReplyEnvelope {
    let fp = mutation_fingerprint(OP_TAG_REPAIR_FTS, 0, 0);
    match run_mutation(
        nonce,
        sequence,
        OP_TAG_REPAIR_FTS,
        fp,
        tracker,
        state,
        |s| s.rebuild_fts().map(|()| true),
    ) {
        Ok((rev, operation_id)) => reply_with(nonce, rev, Reply::MutationOk { operation_id }),
        Err(code) => reply_with(nonce, state.current_revision(), Reply::Error { code }),
    }
}
