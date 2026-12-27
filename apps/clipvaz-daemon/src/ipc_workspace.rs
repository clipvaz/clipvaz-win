//! Workspace, Session, and Template IPC handlers extracted from `ipc.rs`.

use std::time::{SystemTime, UNIX_EPOCH};

use clipvaz_core::ClipId;
use clipvaz_core::template::{TemplateRenderContext, parse_template, render_template_with_ctx};
use clipvaz_protocol::{
    MAX_PAGE_LIMIT, MAX_QUERY_BYTES, MAX_SESSION_CLIPS, MAX_SESSION_NAME_CHARS, Reply,
    ReplyEnvelope, SessionSummaryDto, WireErrorCode,
};

use crate::admission::ReplayTracker;
use crate::ipc::{
    AdmitSpec, DaemonState, OP_TAG_CONVERT_TEMPLATE, OP_TAG_CREATE_TEMPLATE, OP_TAG_DELETE_SESSION,
    OP_TAG_DELETE_TEMPLATE, OP_TAG_DELETE_WORKSPACE, OP_TAG_MOVE_CLIP_WORKSPACE,
    OP_TAG_RENAME_SESSION, OP_TAG_SAVE_SESSION, OP_TAG_SET_PRESENTATION_MODE,
    OP_TAG_SET_SESSION_VIEW, OP_TAG_SWITCH_WORKSPACE, OP_TAG_TOGGLE_ITEM_GLOBAL,
    OP_TAG_UPDATE_TEMPLATE, OP_TAG_UPSERT_WORKSPACE, OP_TAG_USE_TEMPLATE, local_date_time_snapshot,
    local_weekday_name, map_storage_error, map_template_error, map_workspace_error,
    mutation_fingerprint, mutation_fingerprint_bytes, run_admitted_fallible, run_mutation,
    summary_to_dto, to_template_dto,
};
use crate::sensitive_ram::is_ram_sensitive_id;
use crate::storage::TemplateInput;

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

pub(crate) fn handle_list_sessions(
    state: &DaemonState,
    reply_with: impl Fn(u64, u64, Reply) -> ReplyEnvelope,
    nonce: u64,
) -> ReplyEnvelope {
    let error =
        |code: WireErrorCode| reply_with(nonce, state.current_revision(), Reply::Error { code });
    let res = state
        .store
        .lock()
        .map_err(|_| WireErrorCode::Unavailable)
        .and_then(|s| s.list_sessions().map_err(|e| map_storage_error(&e)));
    match res {
        Ok(list) => {
            let sessions = list
                .into_iter()
                .map(|s| SessionSummaryDto {
                    id: s.id,
                    name: s.name,
                    clip_count: s.clip_count,
                    updated_ms: s.updated_ms,
                    last_viewed_clip_id: s.last_viewed_clip_id,
                    sample_previews: s.sample_previews,
                })
                .collect();
            reply_with(
                nonce,
                state.current_revision(),
                Reply::SessionsPage { sessions },
            )
        }
        Err(code) => error(code),
    }
}

pub(crate) fn handle_save_session(
    sequence: u64,
    name: &str,
    clip_ids: &[u64],
    tracker: &mut ReplayTracker,
    state: &DaemonState,
    reply_with: impl Fn(u64, u64, Reply) -> ReplyEnvelope,
    nonce: u64,
) -> ReplyEnvelope {
    let error =
        |code: WireErrorCode| reply_with(nonce, state.current_revision(), Reply::Error { code });
    let clean = name.trim();
    if clean.is_empty()
        || clean.chars().count() > MAX_SESSION_NAME_CHARS
        || clip_ids.is_empty()
        || clip_ids.len() > MAX_SESSION_CLIPS
    {
        return error(WireErrorCode::InvalidInput);
    }
    let fp = mutation_fingerprint_bytes(
        OP_TAG_SAVE_SESSION,
        &[clean.as_bytes(), &(clip_ids.len() as u64).to_le_bytes()],
    );
    let save_now = || {
        state
            .store
            .lock()
            .map_err(|_| WireErrorCode::Unavailable)
            .and_then(|mut s| {
                s.save_session(clean, clip_ids, now_ms())
                    .map_err(|e| map_storage_error(&e))
            })
            .map(|s| SessionSummaryDto {
                id: s.id,
                name: s.name,
                clip_count: s.clip_count,
                updated_ms: s.updated_ms,
                last_viewed_clip_id: s.last_viewed_clip_id,
                sample_previews: s.sample_previews,
            })
    };
    match run_admitted_fallible(
        AdmitSpec {
            sequence,
            op_tag: OP_TAG_SAVE_SESSION,
            fingerprint: fp,
            advance_rev: true,
        },
        tracker,
        state,
        |_rev, _op| save_now(),
        |_op| save_now(),
    ) {
        Ok((rev, session)) => reply_with(nonce, rev, Reply::SessionSaved { session }),
        Err(code) => error(code),
    }
}

pub(crate) fn handle_get_session_clips(
    session_id: u64,
    limit: u32,
    state: &DaemonState,
    reply_with: impl Fn(u64, u64, Reply) -> ReplyEnvelope,
    nonce: u64,
) -> ReplyEnvelope {
    let error =
        |code: WireErrorCode| reply_with(nonce, state.current_revision(), Reply::Error { code });
    let bounded = limit.clamp(1, MAX_PAGE_LIMIT);
    let res = state
        .store
        .lock()
        .map_err(|_| WireErrorCode::Unavailable)
        .and_then(|s| {
            s.get_session_clips(session_id, bounded)
                .map_err(|e| map_storage_error(&e))
        });
    match res {
        Ok(rows) => reply_with(
            nonce,
            state.current_revision(),
            Reply::ClipsPage {
                items: rows.into_iter().map(summary_to_dto).collect(),
            },
        ),
        Err(code) => error(code),
    }
}

pub(crate) fn handle_set_session_last_viewed(
    sequence: u64,
    session_id: u64,
    clip_id: u64,
    tracker: &mut ReplayTracker,
    state: &DaemonState,
    reply_with: impl Fn(u64, u64, Reply) -> ReplyEnvelope,
    nonce: u64,
) -> ReplyEnvelope {
    let fp = mutation_fingerprint(OP_TAG_SET_SESSION_VIEW, session_id ^ clip_id, 0);
    match run_mutation(
        nonce,
        sequence,
        OP_TAG_SET_SESSION_VIEW,
        fp,
        tracker,
        state,
        |s| s.set_session_last_viewed(session_id, clip_id),
    ) {
        Ok((rev, operation_id)) => reply_with(nonce, rev, Reply::MutationOk { operation_id }),
        Err(code) => reply_with(nonce, state.current_revision(), Reply::Error { code }),
    }
}

pub(crate) fn handle_delete_session(
    sequence: u64,
    session_id: u64,
    tracker: &mut ReplayTracker,
    state: &DaemonState,
    reply_with: impl Fn(u64, u64, Reply) -> ReplyEnvelope,
    nonce: u64,
) -> ReplyEnvelope {
    let fp = mutation_fingerprint(OP_TAG_DELETE_SESSION, session_id, 0);
    match run_mutation(
        nonce,
        sequence,
        OP_TAG_DELETE_SESSION,
        fp,
        tracker,
        state,
        |s| s.delete_session(session_id),
    ) {
        Ok((rev, operation_id)) => reply_with(nonce, rev, Reply::MutationOk { operation_id }),
        Err(code) => reply_with(nonce, state.current_revision(), Reply::Error { code }),
    }
}

pub(crate) fn handle_rename_session(
    sequence: u64,
    session_id: u64,
    name: &str,
    tracker: &mut ReplayTracker,
    state: &DaemonState,
    reply_with: impl Fn(u64, u64, Reply) -> ReplyEnvelope,
    nonce: u64,
) -> ReplyEnvelope {
    let clean = name.trim();
    if clean.is_empty() || clean.chars().count() > MAX_SESSION_NAME_CHARS {
        return reply_with(
            nonce,
            state.current_revision(),
            Reply::Error {
                code: WireErrorCode::InvalidInput,
            },
        );
    }
    let fp = mutation_fingerprint_bytes(
        OP_TAG_RENAME_SESSION,
        &[&session_id.to_le_bytes(), clean.as_bytes()],
    );
    let ts = now_ms();
    match run_mutation(
        nonce,
        sequence,
        OP_TAG_RENAME_SESSION,
        fp,
        tracker,
        state,
        |s| s.rename_session(session_id, clean, ts),
    ) {
        Ok((rev, operation_id)) => reply_with(nonce, rev, Reply::MutationOk { operation_id }),
        Err(code) => reply_with(nonce, state.current_revision(), Reply::Error { code }),
    }
}

pub(crate) fn handle_list_templates(
    query: Option<&str>,
    limit: u32,
    state: &DaemonState,
    reply_with: impl Fn(u64, u64, Reply) -> ReplyEnvelope,
    nonce: u64,
) -> ReplyEnvelope {
    let error =
        |code: WireErrorCode| reply_with(nonce, state.current_revision(), Reply::Error { code });
    if query.is_some_and(|q| q.len() > MAX_QUERY_BYTES) {
        return error(WireErrorCode::InvalidInput);
    }
    let cap = (limit as usize).clamp(1, MAX_PAGE_LIMIT as usize);
    let res = state
        .store
        .lock()
        .map_err(|_| WireErrorCode::Unavailable)
        .and_then(|s| {
            s.list_templates(query, cap)
                .map_err(|e| map_storage_error(&e))
        });
    match res {
        Ok(records) => reply_with(
            nonce,
            state.current_revision(),
            Reply::TemplatesPage {
                items: records.into_iter().map(to_template_dto).collect(),
            },
        ),
        Err(code) => error(code),
    }
}

pub(crate) struct CreateTemplateArgs<'a> {
    pub(crate) sequence: u64,
    pub(crate) title: &'a str,
    pub(crate) shortcut: &'a str,
    pub(crate) category: &'a str,
    pub(crate) tags: &'a str,
    pub(crate) body: &'a str,
}

pub(crate) struct UpdateTemplateArgs<'a> {
    pub(crate) sequence: u64,
    pub(crate) template_id: u64,
    pub(crate) expected_version: u64,
    pub(crate) title: &'a str,
    pub(crate) shortcut: &'a str,
    pub(crate) category: &'a str,
    pub(crate) tags: &'a str,
    pub(crate) body: &'a str,
}

pub(crate) struct ConvertClipTemplateArgs<'a> {
    pub(crate) sequence: u64,
    pub(crate) clip_id: u64,
    pub(crate) title: &'a str,
    pub(crate) shortcut: &'a str,
}

pub(crate) struct UseTemplateArgs<'a> {
    pub(crate) sequence: u64,
    pub(crate) template_id: u64,
    pub(crate) expected_version: u64,
    pub(crate) values: &'a [(String, String)],
    pub(crate) target_hwnd: u64,
    pub(crate) target_pid: u32,
    pub(crate) observed_sequence: u32,
}

pub(crate) struct UpsertWorkspaceArgs<'a> {
    pub(crate) sequence: u64,
    pub(crate) id: Option<&'a str>,
    pub(crate) name: &'a str,
    pub(crate) accent_color: &'a str,
}

pub(crate) struct ToggleItemGlobalArgs {
    pub(crate) sequence: u64,
    pub(crate) is_template: bool,
    pub(crate) item_id: u64,
    pub(crate) is_global: bool,
}

pub(crate) fn handle_create_template(
    args: CreateTemplateArgs<'_>,
    tracker: &mut ReplayTracker,
    state: &DaemonState,
    reply_with: impl Fn(u64, u64, Reply) -> ReplyEnvelope,
    nonce: u64,
) -> ReplyEnvelope {
    let CreateTemplateArgs {
        sequence,
        title,
        shortcut,
        category,
        tags,
        body,
    } = args;
    let fp = mutation_fingerprint_bytes(
        OP_TAG_CREATE_TEMPLATE,
        &[title.as_bytes(), shortcut.as_bytes(), body.as_bytes()],
    );
    let res = run_admitted_fallible(
        AdmitSpec {
            sequence,
            op_tag: OP_TAG_CREATE_TEMPLATE,
            fingerprint: fp,
            advance_rev: true,
        },
        tracker,
        state,
        |_rev, _op| Err(WireErrorCode::Conflict),
        |operation_id| {
            let rec = state
                .store
                .lock()
                .map_err(|_| WireErrorCode::Unavailable)
                .and_then(|mut s| {
                    s.create_template(TemplateInput {
                        title,
                        shortcut,
                        category,
                        tags,
                        body,
                        now_ms: now_ms(),
                    })
                    .map_err(map_template_error)
                })?;
            Ok((operation_id, to_template_dto(rec)))
        },
    );
    match res {
        Ok((rev, (operation_id, template))) => reply_with(
            nonce,
            rev,
            Reply::TemplateOk {
                operation_id,
                template,
            },
        ),
        Err(code) => reply_with(nonce, state.current_revision(), Reply::Error { code }),
    }
}

pub(crate) fn handle_update_template(
    args: UpdateTemplateArgs<'_>,
    tracker: &mut ReplayTracker,
    state: &DaemonState,
    reply_with: impl Fn(u64, u64, Reply) -> ReplyEnvelope,
    nonce: u64,
) -> ReplyEnvelope {
    let UpdateTemplateArgs {
        sequence,
        template_id,
        expected_version,
        title,
        shortcut,
        category,
        tags,
        body,
    } = args;
    let fp = mutation_fingerprint_bytes(
        OP_TAG_UPDATE_TEMPLATE,
        &[
            &template_id.to_le_bytes(),
            &expected_version.to_le_bytes(),
            title.as_bytes(),
            body.as_bytes(),
        ],
    );
    let res = run_admitted_fallible(
        AdmitSpec {
            sequence,
            op_tag: OP_TAG_UPDATE_TEMPLATE,
            fingerprint: fp,
            advance_rev: true,
        },
        tracker,
        state,
        |_rev, _op| Err(WireErrorCode::Conflict),
        |operation_id| {
            let rec = state
                .store
                .lock()
                .map_err(|_| WireErrorCode::Unavailable)
                .and_then(|mut s| {
                    s.update_template(
                        template_id,
                        expected_version,
                        TemplateInput {
                            title,
                            shortcut,
                            category,
                            tags,
                            body,
                            now_ms: now_ms(),
                        },
                    )
                    .map_err(map_template_error)
                })?;
            Ok((operation_id, to_template_dto(rec)))
        },
    );
    match res {
        Ok((rev, (operation_id, template))) => reply_with(
            nonce,
            rev,
            Reply::TemplateOk {
                operation_id,
                template,
            },
        ),
        Err(code) => reply_with(nonce, state.current_revision(), Reply::Error { code }),
    }
}

pub(crate) fn handle_delete_template(
    sequence: u64,
    template_id: u64,
    tracker: &mut ReplayTracker,
    state: &DaemonState,
    reply_with: impl Fn(u64, u64, Reply) -> ReplyEnvelope,
    nonce: u64,
) -> ReplyEnvelope {
    let fp = mutation_fingerprint(OP_TAG_DELETE_TEMPLATE, template_id, 0);
    match run_mutation(
        nonce,
        sequence,
        OP_TAG_DELETE_TEMPLATE,
        fp,
        tracker,
        state,
        |s| s.delete_template(template_id),
    ) {
        Ok((rev, operation_id)) => reply_with(nonce, rev, Reply::MutationOk { operation_id }),
        Err(code) => reply_with(nonce, state.current_revision(), Reply::Error { code }),
    }
}

pub(crate) fn handle_convert_clip_to_template(
    args: ConvertClipTemplateArgs<'_>,
    tracker: &mut ReplayTracker,
    state: &DaemonState,
    reply_with: impl Fn(u64, u64, Reply) -> ReplyEnvelope,
    nonce: u64,
) -> ReplyEnvelope {
    let ConvertClipTemplateArgs {
        sequence,
        clip_id,
        title,
        shortcut,
    } = args;
    let error =
        |code: WireErrorCode| reply_with(nonce, state.current_revision(), Reply::Error { code });
    if is_ram_sensitive_id(clip_id) {
        return error(WireErrorCode::PermissionDenied);
    }
    let fp = mutation_fingerprint_bytes(
        OP_TAG_CONVERT_TEMPLATE,
        &[
            &clip_id.to_le_bytes(),
            title.as_bytes(),
            shortcut.as_bytes(),
        ],
    );
    let res = run_admitted_fallible(
        AdmitSpec {
            sequence,
            op_tag: OP_TAG_CONVERT_TEMPLATE,
            fingerprint: fp,
            advance_rev: true,
        },
        tracker,
        state,
        |_rev, _op| Err(WireErrorCode::Conflict),
        |operation_id| {
            let rec = state
                .store
                .lock()
                .map_err(|_| WireErrorCode::Unavailable)
                .and_then(|mut s| {
                    s.convert_clip_to_template(ClipId(clip_id), title, shortcut, now_ms())
                        .map_err(map_template_error)
                })?;
            Ok((operation_id, to_template_dto(rec)))
        },
    );
    match res {
        Ok((rev, (operation_id, template))) => reply_with(
            nonce,
            rev,
            Reply::TemplateOk {
                operation_id,
                template,
            },
        ),
        Err(code) => error(code),
    }
}

pub(crate) fn handle_use_template(
    args: UseTemplateArgs<'_>,
    tracker: &mut ReplayTracker,
    state: &DaemonState,
    reply_with: impl Fn(u64, u64, Reply) -> ReplyEnvelope,
    nonce: u64,
) -> ReplyEnvelope {
    let UseTemplateArgs {
        sequence,
        template_id,
        expected_version,
        values,
        target_hwnd,
        target_pid,
        observed_sequence,
    } = args;
    let error =
        |code: WireErrorCode| reply_with(nonce, state.current_revision(), Reply::Error { code });
    if values.len() > 64
        || values
            .iter()
            .any(|(k, v)| k.len() > 128 || v.len() > 64 * 1024)
    {
        return error(WireErrorCode::InvalidInput);
    }
    let fp = mutation_fingerprint(
        OP_TAG_USE_TEMPLATE,
        template_id,
        (expected_version & 0xFF) as u8,
    );
    let res = run_admitted_fallible(
        AdmitSpec {
            sequence,
            op_tag: OP_TAG_USE_TEMPLATE,
            fingerprint: fp,
            advance_rev: false,
        },
        tracker,
        state,
        |_rev, _op| Err(WireErrorCode::Conflict),
        |operation_id| {
            let store = state.store.lock().map_err(|_| WireErrorCode::Unavailable)?;
            let rec = store
                .get_template(template_id)
                .map_err(|e| map_storage_error(&e))?
                .ok_or(WireErrorCode::NotFound)?;
            if rec.version != expected_version {
                return Err(WireErrorCode::Conflict);
            }
            let parsed = parse_template(&rec.body).map_err(|_| WireErrorCode::InvalidInput)?;
            let clip_snapshot = if parsed.uses_clip {
                store
                    .latest_non_sensitive_text_body()
                    .map_err(|e| map_storage_error(&e))?
            } else {
                None
            };
            drop(store);
            let (date_str, time_str) = local_date_time_snapshot();
            let epoch_secs = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_secs())
                .unwrap_or(0);
            let iso_str = clipvaz_core::dev_tools::format_timestamp_iso_utc(epoch_secs);
            let unix_str = epoch_secs.to_string();
            let day_str = local_weekday_name();
            let user_str = std::env::var("USERNAME").unwrap_or_default();
            let mut uuid_bytes = [0u8; 16];
            let nanos = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0);
            uuid_bytes.copy_from_slice(&nanos.to_le_bytes());
            let uuid_str = clipvaz_core::dev_tools::format_uuid_v4(uuid_bytes);
            let text = render_template_with_ctx(
                &parsed,
                &TemplateRenderContext {
                    date_str: &date_str,
                    time_str: &time_str,
                    day_str,
                    iso_str: &iso_str,
                    unix_str: &unix_str,
                    uuid_str: &uuid_str,
                    user_str: &user_str,
                    clip_snapshot: clip_snapshot.as_deref(),
                },
                values,
            )
            .map_err(|_| WireErrorCode::InvalidInput)?;
            let (clean_text, cursor_left) = clipvaz_core::template::extract_cursor_hint(&text);
            let status = crate::paste::paste_text_with_cursor_safe(
                operation_id,
                &clean_text,
                cursor_left.unwrap_or(0),
                target_hwnd,
                target_pid,
                observed_sequence,
                &state.self_copies,
            );
            if let Ok(mut guard) = state.active_paste.lock() {
                *guard = Some(status);
            }
            Ok(status)
        },
    );
    match res {
        Ok((rev, status)) => reply_with(nonce, rev, Reply::PasteResult { status }),
        Err(code) => error(code),
    }
}

pub(crate) fn handle_list_workspaces(
    state: &DaemonState,
    reply_with: impl Fn(u64, u64, Reply) -> ReplyEnvelope,
    nonce: u64,
) -> ReplyEnvelope {
    let error =
        |code: WireErrorCode| reply_with(nonce, state.current_revision(), Reply::Error { code });
    let Ok(store) = state.store.lock() else {
        return error(WireErrorCode::Unavailable);
    };
    match store.list_workspaces() {
        Ok(workspaces) => {
            let active_workspace_id = store.get_active_workspace_id();
            let presentation = store.get_presentation_state();
            reply_with(
                nonce,
                state.current_revision(),
                Reply::WorkspacesList {
                    workspaces,
                    active_workspace_id,
                    presentation,
                },
            )
        }
        Err(e) => error(map_storage_error(&e)),
    }
}

fn run_workspace_ack(
    spec: AdmitSpec,
    tracker: &mut ReplayTracker,
    state: &DaemonState,
    reply_with: impl Fn(u64, u64, Reply) -> ReplyEnvelope,
    nonce: u64,
    mutate: impl FnOnce(&mut crate::storage::Store) -> Result<String, WireErrorCode>,
) -> ReplyEnvelope {
    match run_admitted_fallible(
        spec,
        tracker,
        state,
        |_rev, _op| {
            let store = state.store.lock().map_err(|_| WireErrorCode::Unavailable)?;
            Ok((
                store.get_active_workspace_id(),
                store.get_presentation_state(),
            ))
        },
        |_op| {
            let mut store = state.store.lock().map_err(|_| WireErrorCode::Unavailable)?;
            let active_workspace_id = mutate(&mut store)?;
            Ok((active_workspace_id, store.get_presentation_state()))
        },
    ) {
        Ok((rev, (active_workspace_id, presentation))) => reply_with(
            nonce,
            rev,
            Reply::WorkspaceAck {
                active_workspace_id,
                presentation,
            },
        ),
        Err(code) => reply_with(nonce, state.current_revision(), Reply::Error { code }),
    }
}

fn run_workspaces_list_mutation(
    spec: AdmitSpec,
    tracker: &mut ReplayTracker,
    state: &DaemonState,
    reply_with: impl Fn(u64, u64, Reply) -> ReplyEnvelope,
    nonce: u64,
    mutate: impl FnOnce(&mut crate::storage::Store) -> Result<String, WireErrorCode>,
) -> ReplyEnvelope {
    match run_admitted_fallible(
        spec,
        tracker,
        state,
        |_rev, _op| Err(WireErrorCode::Conflict),
        |_op| {
            let mut store = state.store.lock().map_err(|_| WireErrorCode::Unavailable)?;
            let active_workspace_id = mutate(&mut store)?;
            let workspaces = store.list_workspaces().map_err(|e| map_storage_error(&e))?;
            Ok((
                workspaces,
                active_workspace_id,
                store.get_presentation_state(),
            ))
        },
    ) {
        Ok((rev, (workspaces, active_workspace_id, presentation))) => reply_with(
            nonce,
            rev,
            Reply::WorkspacesList {
                workspaces,
                active_workspace_id,
                presentation,
            },
        ),
        Err(code) => reply_with(nonce, state.current_revision(), Reply::Error { code }),
    }
}

pub(crate) fn handle_switch_workspace(
    sequence: u64,
    workspace_id: &str,
    tracker: &mut ReplayTracker,
    state: &DaemonState,
    reply_with: impl Fn(u64, u64, Reply) -> ReplyEnvelope,
    nonce: u64,
) -> ReplyEnvelope {
    if workspace_id.trim().is_empty() || workspace_id.len() > 64 {
        return reply_with(
            nonce,
            state.current_revision(),
            Reply::Error {
                code: WireErrorCode::InvalidInput,
            },
        );
    }
    run_workspace_ack(
        AdmitSpec {
            sequence,
            op_tag: OP_TAG_SWITCH_WORKSPACE,
            fingerprint: mutation_fingerprint_bytes(
                OP_TAG_SWITCH_WORKSPACE,
                &[workspace_id.as_bytes()],
            ),
            advance_rev: true,
        },
        tracker,
        state,
        reply_with,
        nonce,
        |store| {
            store
                .set_active_workspace_id(workspace_id)
                .map_err(map_workspace_error)
        },
    )
}

pub(crate) fn handle_upsert_workspace(
    args: UpsertWorkspaceArgs<'_>,
    tracker: &mut ReplayTracker,
    state: &DaemonState,
    reply_with: impl Fn(u64, u64, Reply) -> ReplyEnvelope,
    nonce: u64,
) -> ReplyEnvelope {
    let UpsertWorkspaceArgs {
        sequence,
        id,
        name,
        accent_color,
    } = args;
    if name.len() > 128 || accent_color.len() > 32 {
        return reply_with(
            nonce,
            state.current_revision(),
            Reply::Error {
                code: WireErrorCode::InvalidInput,
            },
        );
    }
    run_workspaces_list_mutation(
        AdmitSpec {
            sequence,
            op_tag: OP_TAG_UPSERT_WORKSPACE,
            fingerprint: mutation_fingerprint_bytes(
                OP_TAG_UPSERT_WORKSPACE,
                &[
                    id.unwrap_or("").as_bytes(),
                    name.as_bytes(),
                    accent_color.as_bytes(),
                ],
            ),
            advance_rev: true,
        },
        tracker,
        state,
        reply_with,
        nonce,
        |store| {
            store
                .upsert_workspace(id, name, accent_color, now_ms())
                .map_err(map_workspace_error)?;
            Ok(store.get_active_workspace_id())
        },
    )
}

pub(crate) fn handle_delete_workspace(
    sequence: u64,
    workspace_id: &str,
    reassign_to_default: bool,
    tracker: &mut ReplayTracker,
    state: &DaemonState,
    reply_with: impl Fn(u64, u64, Reply) -> ReplyEnvelope,
    nonce: u64,
) -> ReplyEnvelope {
    if workspace_id.trim().is_empty() || workspace_id.len() > 64 {
        return reply_with(
            nonce,
            state.current_revision(),
            Reply::Error {
                code: WireErrorCode::InvalidInput,
            },
        );
    }
    run_workspaces_list_mutation(
        AdmitSpec {
            sequence,
            op_tag: OP_TAG_DELETE_WORKSPACE,
            fingerprint: mutation_fingerprint_bytes(
                OP_TAG_DELETE_WORKSPACE,
                &[workspace_id.as_bytes(), &[u8::from(reassign_to_default)]],
            ),
            advance_rev: true,
        },
        tracker,
        state,
        reply_with,
        nonce,
        |store| {
            store
                .delete_workspace(workspace_id, reassign_to_default)
                .map_err(map_workspace_error)
        },
    )
}

pub(crate) fn handle_move_clip_workspace(
    sequence: u64,
    clip_id: u64,
    target_workspace_id: &str,
    tracker: &mut ReplayTracker,
    state: &DaemonState,
    reply_with: impl Fn(u64, u64, Reply) -> ReplyEnvelope,
    nonce: u64,
) -> ReplyEnvelope {
    let error =
        |code: WireErrorCode| reply_with(nonce, state.current_revision(), Reply::Error { code });
    if is_ram_sensitive_id(clip_id) {
        return error(WireErrorCode::PermissionDenied);
    }
    if target_workspace_id.trim().is_empty() || target_workspace_id.len() > 64 {
        return error(WireErrorCode::InvalidInput);
    }
    run_workspace_ack(
        AdmitSpec {
            sequence,
            op_tag: OP_TAG_MOVE_CLIP_WORKSPACE,
            fingerprint: mutation_fingerprint_bytes(
                OP_TAG_MOVE_CLIP_WORKSPACE,
                &[&clip_id.to_le_bytes(), target_workspace_id.as_bytes()],
            ),
            advance_rev: true,
        },
        tracker,
        state,
        reply_with,
        nonce,
        |store| {
            store
                .move_clip_workspace(ClipId(clip_id), target_workspace_id)
                .map_err(map_workspace_error)?;
            Ok(store.get_active_workspace_id())
        },
    )
}

pub(crate) fn handle_toggle_item_global(
    args: ToggleItemGlobalArgs,
    tracker: &mut ReplayTracker,
    state: &DaemonState,
    reply_with: impl Fn(u64, u64, Reply) -> ReplyEnvelope,
    nonce: u64,
) -> ReplyEnvelope {
    let ToggleItemGlobalArgs {
        sequence,
        is_template,
        item_id,
        is_global,
    } = args;
    if !is_template && is_ram_sensitive_id(item_id) {
        return reply_with(
            nonce,
            state.current_revision(),
            Reply::Error {
                code: WireErrorCode::PermissionDenied,
            },
        );
    }
    run_workspace_ack(
        AdmitSpec {
            sequence,
            op_tag: OP_TAG_TOGGLE_ITEM_GLOBAL,
            fingerprint: mutation_fingerprint_bytes(
                OP_TAG_TOGGLE_ITEM_GLOBAL,
                &[
                    &[u8::from(is_template)],
                    &item_id.to_le_bytes(),
                    &[u8::from(is_global)],
                ],
            ),
            advance_rev: true,
        },
        tracker,
        state,
        reply_with,
        nonce,
        |store| {
            store
                .toggle_item_global(is_template, item_id, is_global)
                .map_err(map_workspace_error)?;
            Ok(store.get_active_workspace_id())
        },
    )
}

pub(crate) fn handle_set_presentation_mode(
    sequence: u64,
    active: bool,
    allow_pins_templates: bool,
    tracker: &mut ReplayTracker,
    state: &DaemonState,
    reply_with: impl Fn(u64, u64, Reply) -> ReplyEnvelope,
    nonce: u64,
) -> ReplyEnvelope {
    run_workspace_ack(
        AdmitSpec {
            sequence,
            op_tag: OP_TAG_SET_PRESENTATION_MODE,
            fingerprint: mutation_fingerprint_bytes(
                OP_TAG_SET_PRESENTATION_MODE,
                &[&[u8::from(active)], &[u8::from(allow_pins_templates)]],
            ),
            advance_rev: true,
        },
        tracker,
        state,
        reply_with,
        nonce,
        |store| {
            store
                .set_presentation_state(active, allow_pins_templates, now_ms())
                .map_err(|e| map_storage_error(&e))?;
            Ok(store.get_active_workspace_id())
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::Store;

    #[test]
    fn use_template_rejects_oversized_values_without_pipe() {
        let dir = std::env::temp_dir().join(format!(
            "clipvaz_ipc_ws_test_{}_{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        let _ = std::fs::create_dir_all(&dir);
        let store = Store::open(&dir.join("test.db")).expect("open store");
        let state = DaemonState::new(store);
        let mut tracker = ReplayTracker::new(1);
        let reply_with = |nonce, revision, reply| ReplyEnvelope {
            version: clipvaz_protocol::PROTOCOL_VERSION,
            connection_nonce: nonce,
            request_id: 1,
            daemon_instance_id: state.instance_id,
            revision,
            reply,
        };
        let too_many: Vec<(String, String)> =
            (0..65).map(|i| (format!("k{i}"), "v".to_owned())).collect();
        let r = handle_use_template(
            UseTemplateArgs {
                sequence: 1,
                template_id: 1,
                expected_version: 1,
                values: &too_many,
                target_hwnd: 0,
                target_pid: 0,
                observed_sequence: 0,
            },
            &mut tracker,
            &state,
            reply_with,
            1,
        );
        assert!(matches!(
            r.reply,
            Reply::Error {
                code: WireErrorCode::InvalidInput
            }
        ));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
