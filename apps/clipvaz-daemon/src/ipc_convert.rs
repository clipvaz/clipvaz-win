//! Media/PDF/ZIP/audio conversion IPC handlers extracted from `ipc.rs`,
//! routed through the shared `run_admitted_fallible` seam.

use std::path::Path;
use std::sync::atomic::Ordering;

use clipvaz_protocol::{Reply, ReplyEnvelope, WireConvertKind, WireErrorCode};

use crate::admission::ReplayTracker;
use crate::convert::StartConvertParams;
use crate::ipc::{
    AdmitSpec, DaemonState, OP_TAG_CANCEL_CONVERT_JOB, OP_TAG_REMOVE_FFMPEG_ADDON,
    OP_TAG_SAVE_CONVERT_NEXT, OP_TAG_START_CONVERT_JOB, mutation_fingerprint,
    mutation_fingerprint_bytes, run_admitted_fallible,
};

pub(crate) struct StartConvertArgs<'a> {
    pub(crate) sequence: u64,
    pub(crate) job_id: u64,
    pub(crate) kind: WireConvertKind,
    pub(crate) input_paths: &'a [String],
    pub(crate) range_arg: &'a str,
    pub(crate) start_arg: &'a str,
    pub(crate) end_arg: &'a str,
    pub(crate) allow_remote: bool,
}

pub(crate) struct SaveConvertNextArgs<'a> {
    pub(crate) sequence: u64,
    pub(crate) job_id: u64,
    pub(crate) original_path: &'a str,
    pub(crate) suffix: &'a str,
}

pub(crate) fn handle_start_convert_job(
    args: StartConvertArgs<'_>,
    tracker: &mut ReplayTracker,
    state: &DaemonState,
    reply_with: impl Fn(u64, u64, Reply) -> ReplyEnvelope,
    nonce: u64,
) -> ReplyEnvelope {
    let StartConvertArgs {
        sequence,
        job_id,
        kind,
        input_paths,
        range_arg,
        start_arg,
        end_arg,
        allow_remote,
    } = args;
    let error =
        |code: WireErrorCode| reply_with(nonce, state.current_revision(), Reply::Error { code });
    if input_paths.is_empty()
        || input_paths.len() > 64
        || input_paths.iter().any(|p| p.len() > 2048)
        || range_arg.len() > 256
        || start_arg.len() > 64
        || end_arg.len() > 64
    {
        return error(WireErrorCode::InvalidInput);
    }
    let kind_tag = format!("{kind:?}");
    let job_bytes = job_id.to_le_bytes();
    let mut fp_parts: Vec<&[u8]> = vec![kind_tag.as_bytes()];
    for p in input_paths {
        fp_parts.push(p.as_bytes());
    }
    fp_parts.push(&job_bytes);
    let fp = mutation_fingerprint_bytes(OP_TAG_START_CONVERT_JOB, &fp_parts);
    let res = run_admitted_fallible(
        AdmitSpec {
            sequence,
            op_tag: OP_TAG_START_CONVERT_JOB,
            fingerprint: fp,
            advance_rev: false,
        },
        tracker,
        state,
        |_rev, _op| {
            state
                .convert_jobs
                .lock()
                .ok()
                .and_then(|reg| reg.poll_job(job_id))
                .ok_or(WireErrorCode::Conflict)
        },
        |_op| {
            let mut reg = state.convert_jobs.lock().map_err(|_| WireErrorCode::Busy)?;
            Ok(reg.start_job(StartConvertParams {
                job_id,
                kind,
                input_paths: input_paths.to_vec(),
                range_arg: range_arg.to_owned(),
                start_arg: start_arg.to_owned(),
                end_arg: end_arg.to_owned(),
                allow_remote,
            }))
        },
    );
    match res {
        Ok((rev, status)) => reply_with(nonce, rev, Reply::ConvertJobStatus { status }),
        Err(code) => error(code),
    }
}

pub(crate) fn handle_poll_convert_job(
    job_id: u64,
    state: &DaemonState,
    reply_with: impl Fn(u64, u64, Reply) -> ReplyEnvelope,
    nonce: u64,
) -> ReplyEnvelope {
    let status = state
        .convert_jobs
        .lock()
        .ok()
        .and_then(|reg| reg.poll_job(job_id));
    match status {
        Some(status) => reply_with(
            nonce,
            state.current_revision(),
            Reply::ConvertJobStatus { status },
        ),
        None => reply_with(
            nonce,
            state.current_revision(),
            Reply::Error {
                code: WireErrorCode::NotFound,
            },
        ),
    }
}

pub(crate) fn handle_cancel_convert_job(
    sequence: u64,
    job_id: u64,
    tracker: &mut ReplayTracker,
    state: &DaemonState,
    reply_with: impl Fn(u64, u64, Reply) -> ReplyEnvelope,
    nonce: u64,
) -> ReplyEnvelope {
    let fp = mutation_fingerprint(OP_TAG_CANCEL_CONVERT_JOB, job_id, 0);
    let res = run_admitted_fallible(
        AdmitSpec {
            sequence,
            op_tag: OP_TAG_CANCEL_CONVERT_JOB,
            fingerprint: fp,
            advance_rev: false,
        },
        tracker,
        state,
        |_rev, _op| {
            state
                .convert_jobs
                .lock()
                .ok()
                .and_then(|reg| reg.poll_job(job_id))
                .ok_or(WireErrorCode::NotFound)
        },
        |_op| {
            let mut reg = state.convert_jobs.lock().map_err(|_| WireErrorCode::Busy)?;
            reg.cancel_job(job_id).ok_or(WireErrorCode::NotFound)
        },
    );
    match res {
        Ok((rev, status)) => reply_with(nonce, rev, Reply::ConvertJobStatus { status }),
        Err(code) => reply_with(nonce, state.current_revision(), Reply::Error { code }),
    }
}

pub(crate) fn handle_save_convert_next_to_original(
    args: SaveConvertNextArgs<'_>,
    tracker: &mut ReplayTracker,
    state: &DaemonState,
    reply_with: impl Fn(u64, u64, Reply) -> ReplyEnvelope,
    nonce: u64,
) -> ReplyEnvelope {
    let SaveConvertNextArgs {
        sequence,
        job_id,
        original_path,
        suffix,
    } = args;
    let error =
        |code: WireErrorCode| reply_with(nonce, state.current_revision(), Reply::Error { code });
    if job_id == 0
        || original_path.len() > 2048
        || clipvaz_core::convert::sanitize_output_suffix(suffix).is_err()
    {
        return error(WireErrorCode::InvalidInput);
    }
    let fp = mutation_fingerprint_bytes(
        OP_TAG_SAVE_CONVERT_NEXT,
        &[
            &job_id.to_le_bytes(),
            original_path.as_bytes(),
            suffix.as_bytes(),
        ],
    );
    match run_admitted_fallible(
        AdmitSpec {
            sequence,
            op_tag: OP_TAG_SAVE_CONVERT_NEXT,
            fingerprint: fp,
            advance_rev: false,
        },
        tracker,
        state,
        |_rev, _op| Err(WireErrorCode::Conflict),
        |_op| {
            let saved_path = state
                .convert_jobs
                .lock()
                .map_err(|_| WireErrorCode::Busy)?
                .save_job_output_next_to_original(job_id, Path::new(original_path), suffix)
                .map_err(|_| WireErrorCode::InvalidInput)?;
            Ok((state.op_seq.fetch_add(1, Ordering::Relaxed), saved_path))
        },
    ) {
        Ok((rev, (operation_id, saved_path))) => reply_with(
            nonce,
            rev,
            Reply::ConvertSaved {
                operation_id,
                saved_path,
            },
        ),
        Err(code) => error(code),
    }
}

pub(crate) fn handle_probe_ffmpeg(
    state: &DaemonState,
    reply_with: impl Fn(u64, u64, Reply) -> ReplyEnvelope,
    nonce: u64,
) -> ReplyEnvelope {
    let available = crate::convert::probe_ffmpeg_lazy().is_some();
    let managed_installed = crate::ffmpeg_addon::is_ffmpeg_addon_installed();
    let disk_bytes = crate::ffmpeg_addon::ffmpeg_addon_disk_bytes();
    reply_with(
        nonce,
        state.current_revision(),
        Reply::FfmpegAvailability {
            available,
            managed_installed,
            disk_bytes,
        },
    )
}

pub(crate) fn handle_remove_ffmpeg_addon(
    sequence: u64,
    tracker: &mut ReplayTracker,
    state: &DaemonState,
    reply_with: impl Fn(u64, u64, Reply) -> ReplyEnvelope,
    nonce: u64,
) -> ReplyEnvelope {
    let error =
        |code: WireErrorCode| reply_with(nonce, state.current_revision(), Reply::Error { code });
    let fp = mutation_fingerprint(OP_TAG_REMOVE_FFMPEG_ADDON, 0, 0);
    let read_status = || {
        Ok((
            crate::convert::probe_ffmpeg_lazy().is_some(),
            crate::ffmpeg_addon::is_ffmpeg_addon_installed(),
            crate::ffmpeg_addon::ffmpeg_addon_disk_bytes(),
        ))
    };
    match run_admitted_fallible(
        AdmitSpec {
            sequence,
            op_tag: OP_TAG_REMOVE_FFMPEG_ADDON,
            fingerprint: fp,
            advance_rev: false,
        },
        tracker,
        state,
        |_rev, _op| read_status(),
        |_op| {
            crate::ffmpeg_addon::remove_ffmpeg_addon().map_err(|_| WireErrorCode::Unavailable)?;
            read_status()
        },
    ) {
        Ok((rev, (available, managed_installed, disk_bytes))) => reply_with(
            nonce,
            rev,
            Reply::FfmpegAvailability {
                available,
                managed_installed,
                disk_bytes,
            },
        ),
        Err(code) => error(code),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::Store;

    #[test]
    fn ocr_settings_and_remove_reject_zero_sequence_and_dedup_replay() {
        let dir = std::env::temp_dir().join(format!(
            "clipvaz_ipc_ocr_replay_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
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
        let zero = crate::ipc_addons::handle_set_ocr_settings(
            0,
            "fast",
            true,
            &mut tracker,
            &state,
            reply_with,
            1,
        );
        assert!(matches!(
            zero.reply,
            Reply::Error {
                code: WireErrorCode::Conflict
            }
        ));
        let first = crate::ipc_addons::handle_set_ocr_settings(
            1,
            "fast",
            true,
            &mut tracker,
            &state,
            reply_with,
            1,
        );
        assert!(matches!(first.reply, Reply::OcrSettings { .. }));
        let dup = crate::ipc_addons::handle_set_ocr_settings(
            1,
            "fast",
            true,
            &mut tracker,
            &state,
            reply_with,
            1,
        );
        assert!(matches!(dup.reply, Reply::OcrSettings { .. }));
        let mismatch = crate::ipc_addons::handle_set_ocr_settings(
            1,
            "accurate",
            false,
            &mut tracker,
            &state,
            reply_with,
            1,
        );
        assert!(matches!(
            mismatch.reply,
            Reply::Error {
                code: WireErrorCode::Conflict
            }
        ));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn duplicate_start_convert_job_sequence_reuses_or_conflicts_cleanly() {
        let dir = std::env::temp_dir().join(format!(
            "clipvaz_ipc_convert_test_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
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
        let r1 = handle_start_convert_job(
            StartConvertArgs {
                sequence: 1,
                job_id: 9001,
                kind: WireConvertKind::ArchiveCreateZip,
                input_paths: &[r"C:\nonexistent\a.png".to_owned()],
                range_arg: "",
                start_arg: "",
                end_arg: "",
                allow_remote: false,
            },
            &mut tracker,
            &state,
            reply_with,
            1,
        );
        assert!(matches!(r1.reply, Reply::ConvertJobStatus { .. }));
        // Same sequence + different input path must reject as Conflict.
        let r2 = handle_start_convert_job(
            StartConvertArgs {
                sequence: 1,
                job_id: 9001,
                kind: WireConvertKind::ArchiveCreateZip,
                input_paths: &[r"C:\nonexistent\b.png".to_owned()],
                range_arg: "",
                start_arg: "",
                end_arg: "",
                allow_remote: false,
            },
            &mut tracker,
            &state,
            reply_with,
            1,
        );
        assert!(matches!(
            r2.reply,
            Reply::Error {
                code: WireErrorCode::Conflict
            }
        ));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
