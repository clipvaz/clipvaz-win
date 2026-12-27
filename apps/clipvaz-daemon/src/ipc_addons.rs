//! OCR and translation add-on/job IPC handlers extracted from `ipc.rs`.

use clipvaz_core::ClipId;
use clipvaz_protocol::{OcrSettingsDto, Reply, ReplyEnvelope, WireErrorCode};

use crate::admission::ReplayTracker;
use crate::ipc::{
    AdmitSpec, DaemonState, OP_TAG_REMOVE_OCR_ADDON, OP_TAG_REMOVE_TRANSLATION_ADDON,
    OP_TAG_SET_OCR_SETTINGS, OP_TAG_SET_TRANSLATION_SETTINGS, map_storage_error,
    mutation_fingerprint, mutation_fingerprint_bytes, run_admitted_fallible, run_mutation,
};
use crate::sensitive_ram::is_ram_sensitive_id;
use crate::storage::StorageError;

fn ocr_settings_reply(
    nonce: u64,
    rev: u64,
    default_engine: String,
    auto_fallback: bool,
    reply_with: impl Fn(u64, u64, Reply) -> ReplyEnvelope,
) -> ReplyEnvelope {
    reply_with(
        nonce,
        rev,
        Reply::OcrSettings {
            settings: OcrSettingsDto {
                default_engine,
                auto_fallback,
                accurate_installed: crate::ocr_addon::is_accurate_ocr_installed(),
                accurate_disk_bytes: crate::ocr_addon::ocr_addon_disk_bytes(),
            },
        },
    )
}

pub(crate) fn handle_get_ocr_settings(
    state: &DaemonState,
    reply_with: impl Fn(u64, u64, Reply) -> ReplyEnvelope,
    nonce: u64,
) -> ReplyEnvelope {
    let error =
        |code: WireErrorCode| reply_with(nonce, state.current_revision(), Reply::Error { code });
    let Ok(store) = state.store.lock() else {
        return error(WireErrorCode::Unavailable);
    };
    match store.get_ocr_settings() {
        Ok((eng, fb)) => ocr_settings_reply(nonce, state.current_revision(), eng, fb, reply_with),
        Err(_) => error(WireErrorCode::Unavailable),
    }
}

pub(crate) fn handle_set_ocr_settings(
    sequence: u64,
    default_engine: &str,
    auto_fallback: bool,
    tracker: &mut ReplayTracker,
    state: &DaemonState,
    reply_with: impl Fn(u64, u64, Reply) -> ReplyEnvelope,
    nonce: u64,
) -> ReplyEnvelope {
    let error =
        |code: WireErrorCode| reply_with(nonce, state.current_revision(), Reply::Error { code });
    let fp = mutation_fingerprint_bytes(
        OP_TAG_SET_OCR_SETTINGS,
        &[default_engine.as_bytes(), &[u8::from(auto_fallback)]],
    );
    match run_admitted_fallible(
        AdmitSpec {
            sequence,
            op_tag: OP_TAG_SET_OCR_SETTINGS,
            fingerprint: fp,
            advance_rev: false,
        },
        tracker,
        state,
        |_rev, _op| {
            let store = state.store.lock().map_err(|_| WireErrorCode::Unavailable)?;
            store
                .get_ocr_settings()
                .map_err(|_| WireErrorCode::Unavailable)
        },
        |_op| {
            let mut store = state.store.lock().map_err(|_| WireErrorCode::Unavailable)?;
            store
                .set_ocr_settings(default_engine, auto_fallback)
                .map_err(|_| WireErrorCode::Unavailable)
        },
    ) {
        Ok((rev, (eng, fb))) => ocr_settings_reply(nonce, rev, eng, fb, reply_with),
        Err(code) => error(code),
    }
}

pub(crate) fn handle_remove_ocr_addon(
    sequence: u64,
    tracker: &mut ReplayTracker,
    state: &DaemonState,
    reply_with: impl Fn(u64, u64, Reply) -> ReplyEnvelope,
    nonce: u64,
) -> ReplyEnvelope {
    let error =
        |code: WireErrorCode| reply_with(nonce, state.current_revision(), Reply::Error { code });
    let fp = mutation_fingerprint(OP_TAG_REMOVE_OCR_ADDON, 0, 0);
    let read_settings = || {
        let store = state.store.lock().map_err(|_| WireErrorCode::Unavailable)?;
        store
            .get_ocr_settings()
            .map_err(|_| WireErrorCode::Unavailable)
    };
    match run_admitted_fallible(
        AdmitSpec {
            sequence,
            op_tag: OP_TAG_REMOVE_OCR_ADDON,
            fingerprint: fp,
            advance_rev: false,
        },
        tracker,
        state,
        |_rev, _op| read_settings(),
        |_op| {
            let _ = crate::ocr_addon::cancel_ocr_addon_install();
            if crate::ocr_addon::remove_ocr_addon().is_err() {
                return Err(WireErrorCode::Unavailable);
            }
            read_settings()
        },
    ) {
        Ok((rev, (eng, fb))) => ocr_settings_reply(nonce, rev, eng, fb, reply_with),
        Err(code) => error(code),
    }
}

pub(crate) fn handle_get_translation_settings(
    state: &DaemonState,
    reply_with: impl Fn(u64, u64, Reply) -> ReplyEnvelope,
    nonce: u64,
) -> ReplyEnvelope {
    let (preset, default_target_lang, configured) = state.get_translation_settings();
    let status = crate::translate::inspect_status(preset, &default_target_lang, configured);
    reply_with(
        nonce,
        state.current_revision(),
        Reply::TranslationSettings { status },
    )
}

pub(crate) fn handle_set_translation_settings(
    sequence: u64,
    preset: &str,
    default_target_lang: &str,
    tracker: &mut ReplayTracker,
    state: &DaemonState,
    reply_with: impl Fn(u64, u64, Reply) -> ReplyEnvelope,
    nonce: u64,
) -> ReplyEnvelope {
    let error =
        |code: WireErrorCode| reply_with(nonce, state.current_revision(), Reply::Error { code });
    if clipvaz_core::translation::TranslationPreset::parse(preset).is_none()
        || clipvaz_core::translation::normalize_language_code(default_target_lang).is_none()
    {
        return error(WireErrorCode::InvalidInput);
    }
    let fp = mutation_fingerprint(
        OP_TAG_SET_TRANSLATION_SETTINGS,
        preset.len() as u64,
        default_target_lang.as_bytes().first().copied().unwrap_or(0),
    );
    match run_mutation(
        nonce,
        sequence,
        OP_TAG_SET_TRANSLATION_SETTINGS,
        fp,
        tracker,
        state,
        |s| {
            s.set_translation_settings(preset, default_target_lang)?;
            Ok(true)
        },
    ) {
        Ok((rev, operation_id)) => reply_with(nonce, rev, Reply::MutationOk { operation_id }),
        Err(code) => error(code),
    }
}

pub(crate) fn handle_start_translate_clip(
    clip_id: u64,
    target_lang: Option<&str>,
    preset_override: Option<&str>,
    text_override: Option<&str>,
    state: &DaemonState,
    reply_with: impl Fn(u64, u64, Reply) -> ReplyEnvelope,
    nonce: u64,
) -> ReplyEnvelope {
    let error =
        |code: WireErrorCode| reply_with(nonce, state.current_revision(), Reply::Error { code });
    if is_ram_sensitive_id(clip_id) {
        return error(WireErrorCode::PermissionDenied);
    }
    let (default_preset, default_target_lang, _) = state.get_translation_settings();
    let preset = match preset_override {
        Some(raw) => match clipvaz_core::translation::TranslationPreset::parse(raw) {
            Some(p) => p,
            None => return error(WireErrorCode::InvalidInput),
        },
        None => default_preset,
    };
    let (full_body, is_sensitive) = match state.store.lock() {
        Ok(s) => match s.get_clip_body(ClipId(clip_id)) {
            Ok(Some(pair)) => pair,
            Ok(None) => return error(WireErrorCode::NotFound),
            Err(e) => return error(map_storage_error(&e)),
        },
        Err(_) => return error(WireErrorCode::Unavailable),
    };
    if is_sensitive {
        return error(WireErrorCode::PermissionDenied);
    }
    let body = match text_override {
        Some(sel) if !sel.trim().is_empty() => sel.to_owned(),
        _ => full_body,
    };
    let Some(dir) = clipvaz_core::translation::resolve_translation_direction(
        &body,
        &default_target_lang,
        target_lang,
    ) else {
        return error(WireErrorCode::InvalidInput);
    };
    match state
        .translate_jobs
        .start_job(clip_id, &body, dir.source_lang, dir.target_lang, preset)
    {
        crate::translate::StartJobOutcome::Started(job) => reply_with(
            nonce,
            state.current_revision(),
            Reply::TranslationJobStatus { job },
        ),
        crate::translate::StartJobOutcome::AddonMissing {
            preset,
            target_lang,
            download_size_mb,
            model_label,
        } => reply_with(
            nonce,
            state.current_revision(),
            Reply::TranslationAddonMissing {
                preset,
                target_lang,
                download_size_mb,
                model_label,
            },
        ),
        crate::translate::StartJobOutcome::Error(code) => error(code),
    }
}

pub(crate) fn handle_install_translation_addon(
    preset: &str,
    target_lang: Option<&str>,
    state: &DaemonState,
    reply_with: impl Fn(u64, u64, Reply) -> ReplyEnvelope,
    nonce: u64,
) -> ReplyEnvelope {
    let error =
        |code: WireErrorCode| reply_with(nonce, state.current_revision(), Reply::Error { code });
    let Some(parsed) = clipvaz_core::translation::TranslationPreset::parse(preset) else {
        return error(WireErrorCode::InvalidInput);
    };
    let (_, default_target, _) = state.get_translation_settings();
    let target = match target_lang {
        Some(raw) => match clipvaz_core::translation::normalize_language_code(raw) {
            Some(norm) => norm.to_owned(),
            None => return error(WireErrorCode::InvalidInput),
        },
        None => default_target,
    };
    let source = if target == "en" { "id" } else { "en" };
    let status = state.addon_installer.start_install(parsed, source, &target);
    reply_with(
        nonce,
        state.current_revision(),
        Reply::AddonInstallStatus { status },
    )
}

pub(crate) fn handle_remove_translation_addon(
    sequence: u64,
    preset: Option<&str>,
    tracker: &mut ReplayTracker,
    state: &DaemonState,
    reply_with: impl Fn(u64, u64, Reply) -> ReplyEnvelope,
    nonce: u64,
) -> ReplyEnvelope {
    let error =
        |code: WireErrorCode| reply_with(nonce, state.current_revision(), Reply::Error { code });
    let parsed = match preset {
        Some(raw) => match clipvaz_core::translation::TranslationPreset::parse(raw) {
            Some(p) => Some(p),
            None => return error(WireErrorCode::InvalidInput),
        },
        None => None,
    };
    let fp = mutation_fingerprint(
        OP_TAG_REMOVE_TRANSLATION_ADDON,
        parsed
            .map(|p| p.estimated_download_mb() as u64)
            .unwrap_or(0),
        0,
    );
    state.translate_jobs.clear_cache_and_warm_worker();
    match run_mutation(
        nonce,
        sequence,
        OP_TAG_REMOVE_TRANSLATION_ADDON,
        fp,
        tracker,
        state,
        |_s| {
            crate::translate::remove_models(parsed).map_err(|_| {
                StorageError::InvariantViolation("failed to remove translation models")
            })?;
            Ok(true)
        },
    ) {
        Ok((rev, operation_id)) => reply_with(nonce, rev, Reply::MutationOk { operation_id }),
        Err(code) => error(code),
    }
}
