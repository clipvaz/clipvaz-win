//! Encrypted portable backup export/import IPC handlers extracted from `ipc.rs`,
//! routed through the shared `run_admitted` admission seam.

use std::fs;
use std::path::Path;

use clipvaz_protocol::{Reply, ReplyEnvelope, WireErrorCode};

use crate::admission::ReplayTracker;
use crate::backup::BackupError;
use crate::ipc::{
    AdmitSpec, DaemonState, OP_TAG_EXPORT_BACKUP, OP_TAG_IMPORT_BACKUP, mutation_fingerprint_bytes,
    run_admitted,
};
use crate::storage::StorageError;

pub(crate) fn handle_export_encrypted_backup(
    sequence: u64,
    output_path: &str,
    passphrase: &str,
    tracker: &mut ReplayTracker,
    state: &DaemonState,
    reply_with: impl Fn(u64, u64, Reply) -> ReplyEnvelope,
    nonce: u64,
) -> ReplyEnvelope {
    let error =
        |code: WireErrorCode| reply_with(nonce, state.current_revision(), Reply::Error { code });
    if crate::backup::validate_passphrase(passphrase).is_err() {
        return error(WireErrorCode::InvalidInput);
    }
    let pass_hash = blake3::hash(passphrase.as_bytes());
    let fp = mutation_fingerprint_bytes(
        OP_TAG_EXPORT_BACKUP,
        &[output_path.as_bytes(), &pass_hash.as_bytes()[..8]],
    );
    let res = run_admitted(
        AdmitSpec {
            sequence,
            op_tag: OP_TAG_EXPORT_BACKUP,
            fingerprint: fp,
            advance_rev: false,
        },
        tracker,
        state,
        |_rev, operation_id| (operation_id, 0u64),
        |operation_id| {
            let (portable_db, media_dir) = {
                let s = state.store.lock().map_err(|_| WireErrorCode::Unavailable)?;
                let tmp_db = s.db_path().with_extension("export.tmp");
                if s.prepare_portable_backup_db(&tmp_db).is_err() {
                    let _ = fs::remove_file(&tmp_db);
                    return Err(WireErrorCode::Unavailable);
                }
                (tmp_db, s.media_dir().to_path_buf())
            };
            let export_res = crate::backup::export_portable_backup_file(
                &portable_db,
                &media_dir,
                Path::new(output_path),
                passphrase,
            );
            let _ = fs::remove_file(&portable_db);
            match export_res {
                Ok(bytes) => Ok((operation_id, bytes)),
                Err(BackupError::WeakPassphrase) | Err(BackupError::InvalidPath) => {
                    Err(WireErrorCode::InvalidInput)
                }
                Err(BackupError::TooLarge) => Err(WireErrorCode::LimitExceeded),
                Err(_) => Err(WireErrorCode::Unavailable),
            }
        },
    );
    match res {
        Ok((rev, (operation_id, bytes))) => reply_with(
            nonce,
            rev,
            Reply::BackupOk {
                operation_id,
                bytes,
            },
        ),
        Err(code) => error(code),
    }
}

pub(crate) fn handle_import_encrypted_backup(
    sequence: u64,
    input_path: &str,
    passphrase: &str,
    tracker: &mut ReplayTracker,
    state: &DaemonState,
    reply_with: impl Fn(u64, u64, Reply) -> ReplyEnvelope,
    nonce: u64,
) -> ReplyEnvelope {
    let error =
        |code: WireErrorCode| reply_with(nonce, state.current_revision(), Reply::Error { code });
    if crate::backup::validate_passphrase(passphrase).is_err() {
        return error(WireErrorCode::InvalidInput);
    }
    let pass_hash = blake3::hash(passphrase.as_bytes());
    let fp = mutation_fingerprint_bytes(
        OP_TAG_IMPORT_BACKUP,
        &[input_path.as_bytes(), &pass_hash.as_bytes()[..8]],
    );
    let res = run_admitted(
        AdmitSpec {
            sequence,
            op_tag: OP_TAG_IMPORT_BACKUP,
            fingerprint: fp,
            advance_rev: true,
        },
        tracker,
        state,
        |_rev, operation_id| (operation_id, 0u64),
        |operation_id| {
            let mut store_guard = state.store.lock().map_err(|_| WireErrorCode::Unavailable)?;
            let db_path = store_guard.db_path().to_path_buf();
            let media_dir = store_guard.media_dir().to_path_buf();
            let staging_path = db_path.with_extension("restore.tmp");
            let media_staging_dir = db_path.with_extension("media.restore.tmp");
            let cleanup = || {
                let _ = fs::remove_file(&staging_path);
                let _ = fs::remove_dir_all(&media_staging_dir);
            };
            let bytes = match crate::backup::decrypt_portable_backup(
                Path::new(input_path),
                &staging_path,
                &media_staging_dir,
                passphrase,
            ) {
                Ok(b) => b,
                Err(BackupError::AuthFailed) => {
                    cleanup();
                    return Err(WireErrorCode::PermissionDenied);
                }
                Err(BackupError::TooLarge) => {
                    cleanup();
                    return Err(WireErrorCode::LimitExceeded);
                }
                Err(_) => {
                    cleanup();
                    return Err(WireErrorCode::InvalidInput);
                }
            };
            if store_guard
                .reencrypt_staged_backup_db(&staging_path)
                .is_err()
            {
                cleanup();
                return Err(WireErrorCode::InvalidInput);
            }
            // Promote content-addressed media blobs BEFORE swapping the live DB so a failed
            // media promotion can never leave the live DB pointing at missing blobs.
            if crate::backup::promote_staged_media(&media_staging_dir, &media_dir).is_err() {
                cleanup();
                return Err(WireErrorCode::Unavailable);
            }
            if let Err(err) = store_guard.replace_with_staged_db(&staging_path) {
                cleanup();
                let code = match err {
                    StorageError::ConfirmedCorruption(_) => WireErrorCode::InvalidInput,
                    _ => WireErrorCode::Unavailable,
                };
                return Err(code);
            }
            cleanup();
            Ok((operation_id, bytes))
        },
    );
    match res {
        Ok((rev, (operation_id, bytes))) => reply_with(
            nonce,
            rev,
            Reply::BackupOk {
                operation_id,
                bytes,
            },
        ),
        Err(code) => error(code),
    }
}
