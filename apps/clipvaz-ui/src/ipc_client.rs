//! Overlapped, timed Named Pipe client using only `clipvaz-protocol`.
//! Enforces handshake, nonce, instance ID, request ID correlation, and per-I/O deadlines
//! so a stalled daemon can never freeze the Win32 UI thread.

use std::io::{self, Read, Write};
use std::ptr::{null, null_mut};
use std::thread;
use std::time::Duration;

use clipvaz_protocol::frame::{FrameIoError, read_frame, write_frame};
use clipvaz_protocol::{
    AddonInstallStatusDto, CaptureMode, ClipCursor, ClipSummaryDto, PROTOCOL_VERSION, PasteStatus,
    Reply, ReplyEnvelope, Request, RequestEnvelope, SessionSummaryDto, TemplateDto,
    TranslationJobStatusDto, TranslationStatusDto, WireErrorCode, pipe_name_for_session,
};

#[derive(Debug)]
pub enum ClientError {
    Wire(WireErrorCode),
    ProtocolMismatch,
    UnexpectedReply,
    Disconnected,
    Io(std::io::Error),
}

impl std::fmt::Display for ClientError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Wire(code) => write!(f, "daemon rejected request: {code:?}"),
            Self::ProtocolMismatch => f.write_str("protocol version or correlation mismatch"),
            Self::UnexpectedReply => f.write_str("unexpected daemon reply"),
            Self::Disconnected => f.write_str("daemon disconnected"),
            Self::Io(err) => write!(f, "ipc io error: {err}"),
        }
    }
}

impl From<FrameIoError> for ClientError {
    fn from(err: FrameIoError) -> Self {
        match err {
            FrameIoError::Wire(code) => Self::Wire(code),
            FrameIoError::UnexpectedEof => Self::Disconnected,
            FrameIoError::Io(io_err) => Self::Io(io_err),
        }
    }
}

/// Bounded premultiplied BGRA8 thumbnail returned by `GetClipThumbnail` (`P3-04`).
#[derive(Debug, Clone)]
pub struct ClipThumbnail {
    pub width: u32,
    pub height: u32,
    pub orig_width: u32,
    pub orig_height: u32,
    pub byte_len: u64,
    pub bgra_premul: Vec<u8>,
}

/// Bounded multi-frame BGRA8 animation returned by `GetClipAnimation` (`RMP-03`).
#[derive(Debug, Clone)]
pub struct ClipAnimation {
    pub width: u32,
    pub height: u32,
    pub orig_width: u32,
    pub orig_height: u32,
    pub delays_ms: Vec<u16>,
    pub frames_bgra: Vec<Vec<u8>>,
}

/// Structured Explorer file preview returned by `GetFilePreview`.
#[derive(Debug, Clone)]
pub struct FilePreviewInfo {
    pub summary: String,
    pub snippet: Option<String>,
    pub has_image_thumb: bool,
    pub file_count: u32,
}

/// Current managed storage usage and configured media quota (`AC-01.9`).
#[derive(Debug, Clone, Copy)]
pub struct StorageStatsInfo {
    pub media_bytes: u64,
    pub media_quota_mb: u32,
}

/// Result of starting a non-blocking chunked offline translation job (`FR-34`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StartTranslateReply {
    Started(TranslationJobStatusDto),
    AddonMissing {
        preset: String,
        target_lang: String,
        download_size_mb: u32,
        model_label: String,
    },
}

/// Global hotkey preset & opt-in Win+V override state (`P2-01`).
#[derive(Debug, Clone)]
pub struct HotkeySettingsInfo {
    pub preset: String,
    pub win_v_override: bool,
    pub hotkey_conflict: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SnapshotView {
    pub daemon_instance_id: u64,
    pub revision: u64,
    pub capture: CaptureMode,
    pub active_paste: Option<PasteStatus>,
    pub paused_until_ms: Option<i64>,
    pub autostart_enabled: bool,
    pub locale: String,
}

pub struct DaemonClient {
    pipe: TimedPipe,
    daemon_instance_id: u64,
    connection_nonce: u64,
    next_request_id: u64,
    next_sequence: u64,
}

impl DaemonClient {
    /// Connects to the local session daemon pipe and completes protocol negotiation.
    /// Retries briefly on `ERROR_PIPE_BUSY` (231) during rapid popup reopen.
    pub fn connect(instance_key: &str) -> Result<Self, ClientError> {
        let pipe_name = pipe_name_for_session(instance_key).map_err(ClientError::Wire)?;
        let mut pipe = open_pipe_with_retry(&pipe_name)?;

        let req_id = 1;
        let hs = RequestEnvelope {
            version: PROTOCOL_VERSION,
            connection_nonce: 0,
            request_id: req_id,
            request: Request::Handshake {
                min_version: PROTOCOL_VERSION,
                max_version: PROTOCOL_VERSION,
            },
        };
        write_frame(&mut pipe, &hs)?;
        let env: ReplyEnvelope = read_frame(&mut pipe)?;
        if env.version != PROTOCOL_VERSION || env.request_id != req_id {
            return Err(ClientError::ProtocolMismatch);
        }
        match env.reply {
            Reply::HandshakeOk {
                version,
                daemon_instance_id,
                connection_nonce,
            } if version == PROTOCOL_VERSION && connection_nonce != 0 => Ok(Self {
                pipe,
                daemon_instance_id,
                connection_nonce,
                next_request_id: 2,
                next_sequence: 1,
            }),
            Reply::Error { code } => Err(ClientError::Wire(code)),
            _ => Err(ClientError::UnexpectedReply),
        }
    }

    fn send_expect<T>(
        &mut self,
        req: Request,
        extract: impl FnOnce(Reply) -> Option<T>,
    ) -> Result<(u64, u64, T), ClientError> {
        let env = self.send(req)?;
        let out = map_reply_expect(env.reply, extract)?;
        Ok((env.daemon_instance_id, env.revision, out))
    }

    fn send_mutation_ok(&mut self, req: Request) -> Result<u64, ClientError> {
        let (_, _, op) = self.send_expect(req, |r| match r {
            Reply::MutationOk { operation_id } => Some(operation_id),
            _ => None,
        })?;
        Ok(op)
    }

    fn send_mutation_rev(&mut self, req: Request) -> Result<u64, ClientError> {
        let (_, rev, ()) = self.send_expect(req, |r| match r {
            Reply::MutationOk { .. } => Some(()),
            _ => None,
        })?;
        Ok(rev)
    }

    fn send_mutation_unit(&mut self, req: Request) -> Result<(), ClientError> {
        self.send_mutation_rev(req).map(|_| ())
    }

    /// Performs a daemon-owned bounded HTTP GET (link preview, OG image, public threat feeds).
    pub fn egress_get(&mut self, url: &str, max_bytes: u32) -> Result<(u16, Vec<u8>), ClientError> {
        let (_, _, res) = self.send_expect(
            Request::EgressGet {
                url: url.to_owned(),
                max_bytes,
            },
            |r| match r {
                Reply::EgressBytes { status, body } => Some((status, body)),
                _ => None,
            },
        )?;
        Ok(res)
    }

    /// Performs a daemon-owned bounded JSON POST without redirects (opt-in BYOK AI adapter).
    pub fn egress_ai_post(
        &mut self,
        endpoint_url: &str,
        api_key: &str,
        body: &str,
        allow_private_ips: bool,
    ) -> Result<(u16, Vec<u8>), ClientError> {
        let (_, _, res) = self.send_expect(
            Request::EgressAiPost {
                endpoint_url: endpoint_url.to_owned(),
                api_key: api_key.to_owned(),
                body: body.to_owned(),
                allow_private_ips,
            },
            |r| match r {
                Reply::EgressBytes { status, body } => Some((status, body)),
                _ => None,
            },
        )?;
        Ok(res)
    }

    /// Runs daemon-owned bounded OCR on an ephemeral screen-snip PNG/BMP (`<= 700 KiB`).
    pub fn run_image_ocr(&mut self, image_bytes: Vec<u8>) -> Result<String, ClientError> {
        let (_, _, text) = self.send_expect(Request::RunImageOcr { image_bytes }, |r| match r {
            Reply::OcrText { text } => Some(text),
            _ => None,
        })?;
        Ok(text)
    }

    /// Fetches a consistent snapshot after verifying nonce, instance, and request ID.
    pub fn get_snapshot(&mut self) -> Result<SnapshotView, ClientError> {
        let (
            daemon_instance_id,
            revision,
            (capture, active_paste, paused_until_ms, autostart_enabled, locale),
        ) = self.send_expect(Request::GetSnapshot, |r| match r {
            Reply::Snapshot {
                capture,
                active_paste,
                paused_until_ms,
                autostart_enabled,
                locale,
            } => Some((
                capture,
                active_paste,
                paused_until_ms,
                autostart_enabled,
                locale,
            )),
            _ => None,
        })?;
        Ok(SnapshotView {
            daemon_instance_id,
            revision,
            capture,
            active_paste,
            paused_until_ms,
            autostart_enabled,
            locale,
        })
    }

    /// Reads the newest bounded page of clips from the daemon.
    pub fn list_clips(&mut self, limit: u32) -> Result<(u64, Vec<ClipSummaryDto>), ClientError> {
        let (_, revision, items) = self.send_expect(Request::ListClips { limit }, |r| match r {
            Reply::ClipsPage { items } => Some(items),
            _ => None,
        })?;
        Ok((revision, items))
    }

    /// Reads a keyset-paginated page of recent clips (`O(log N)` with zero `OFFSET` scan).
    pub fn list_clips_after(
        &mut self,
        limit: u32,
        cursor: Option<ClipCursor>,
    ) -> Result<(u64, Vec<ClipSummaryDto>, bool, Option<ClipCursor>), ClientError> {
        let env = self.send(Request::ListClipsAfter { limit, cursor })?;
        match env.reply {
            Reply::ClipsPageCursor {
                items,
                has_more,
                next_cursor,
            } => Ok((env.revision, items, has_more, next_cursor)),
            Reply::Error { code } => Err(ClientError::Wire(code)),
            _ => Err(ClientError::UnexpectedReply),
        }
    }

    /// Asks the daemon to run `PRAGMA shrink_memory` + `PRAGMA optimize` after idle hide.
    pub fn trim_memory(&mut self) -> Result<(), ClientError> {
        self.send_mutation_unit(Request::TrimMemory)
    }

    /// Asks the daemon to re-verify clipboard format listener registration after sleep/wake.
    pub fn verify_capture_listener(&mut self) -> Result<(), ClientError> {
        self.send_mutation_unit(Request::VerifyCaptureListener)
    }

    /// Inserts the 3 interactive onboarding sample clips (`#10B981`, `36.5c`, `utm_*` URL).
    pub fn seed_onboarding_samples(&mut self) -> Result<(), ClientError> {
        let sequence = self.next_seq()?;
        self.send_mutation_unit(Request::SeedOnboardingSamples { sequence })
    }

    /// Removes only clips previously created by `seed_onboarding_samples`.
    pub fn clear_onboarding_samples(&mut self) -> Result<u64, ClientError> {
        let sequence = self.next_seq()?;
        let (_, _, out) =
            self.send_expect(Request::ClearOnboardingSamples { sequence }, |r| match r {
                Reply::PruneOk { removed_clips, .. } => Some(removed_clips),
                _ => None,
            })?;
        Ok(out)
    }

    /// Runs a bounded history search against the daemon's SQLite/FTS5 store.
    pub fn search_clips(
        &mut self,
        text: &str,
        pinned_only: bool,
        source_app: Option<&str>,
        since_ms: Option<i64>,
        limit: u32,
    ) -> Result<(u64, Vec<ClipSummaryDto>), ClientError> {
        let env = self.send(Request::SearchClips {
            text: text.to_owned(),
            pinned_only,
            source_app: source_app.map(str::to_owned),
            since_ms,
            limit,
        })?;
        let env_rev = env.revision;
        let out = map_reply_expect(env.reply, |r| match r {
            Reply::ClipsPage { items } => Some((env_rev, items)),
            _ => None,
        })?;
        Ok(out)
    }

    /// Toggles pin state for `clip_id` using a monotonic mutation sequence.
    pub fn set_pinned(&mut self, clip_id: u64, pinned: bool) -> Result<u64, ClientError> {
        let sequence = self.next_seq()?;
        self.send_mutation_rev(Request::SetPinned {
            sequence,
            clip_id,
            pinned,
        })
    }

    /// Deletes `clip_id` using a monotonic mutation sequence.
    pub fn delete_clip(&mut self, clip_id: u64) -> Result<u64, ClientError> {
        let sequence = self.next_seq()?;
        self.send_mutation_rev(Request::DeleteClip { sequence, clip_id })
    }

    /// Explicitly enables or disables clipboard capture (`P1-10`).
    pub fn set_capture(&mut self, enabled: bool) -> Result<u64, ClientError> {
        let sequence = self.next_seq()?;
        self.send_mutation_rev(Request::SetCapture { sequence, enabled })
    }

    /// Requests safe paste for `clip_id` into the captured foreground target (`AC-07.9`).
    pub fn paste_clip(
        &mut self,
        clip_id: u64,
        target_hwnd: u64,
        target_pid: u32,
        observed_sequence: u32,
    ) -> Result<PasteStatus, ClientError> {
        let sequence = self.next_seq()?;
        let (_, _, out) = self.send_expect(
            Request::PasteClip {
                sequence,
                clip_id,
                target_hwnd,
                target_pid,
                observed_sequence,
            },
            |r| match r {
                Reply::PasteResult { status } => Some(status),
                _ => None,
            },
        )?;
        Ok(out)
    }

    /// Requests safe paste for a specific selected substring into the foreground target.
    pub fn paste_text(
        &mut self,
        text: String,
        target_hwnd: u64,
        target_pid: u32,
        observed_sequence: u32,
    ) -> Result<PasteStatus, ClientError> {
        let sequence = self.next_seq()?;
        let (_, _, out) = self.send_expect(
            Request::PasteText {
                sequence,
                text,
                target_hwnd,
                target_pid,
                observed_sequence,
            },
            |r| match r {
                Reply::PasteResult { status } => Some(status),
                _ => None,
            },
        )?;
        Ok(out)
    }

    /// Explicitly authorized one-time paste of a RAM-only sensitive item (`P4-01`, `FR-23`).
    pub fn paste_sensitive_confirmed(
        &mut self,
        clip_id: u64,
        target_hwnd: u64,
        target_pid: u32,
        observed_sequence: u32,
    ) -> Result<PasteStatus, ClientError> {
        let sequence = self.next_seq()?;
        let (_, _, out) = self.send_expect(
            Request::PasteSensitiveConfirmed {
                sequence,
                clip_id,
                target_hwnd,
                target_pid,
                observed_sequence,
            },
            |r| match r {
                Reply::PasteResult { status } => Some(status),
                _ => None,
            },
        )?;
        Ok(out)
    }

    /// Materializes a non-sensitive clip as a temp file and pastes/copies it as `CF_HDROP` (`FR-19`).
    pub fn paste_as_file(
        &mut self,
        clip_id: u64,
        target_hwnd: u64,
        target_pid: u32,
        observed_sequence: u32,
    ) -> Result<PasteStatus, ClientError> {
        let sequence = self.next_seq()?;
        let (_, _, out) = self.send_expect(
            Request::PasteAsFile {
                sequence,
                clip_id,
                target_hwnd,
                target_pid,
                observed_sequence,
            },
            |r| match r {
                Reply::PasteResult { status } => Some(status),
                _ => None,
            },
        )?;
        Ok(out)
    }

    /// Scans an eligible image or image-file clip for a QR code (`FR-19`).
    pub fn detect_qr(&mut self, clip_id: u64) -> Result<String, ClientError> {
        let (_, _, out) = self.send_expect(Request::DetectQr { clip_id }, |r| match r {
            Reply::ExtractedText { text } => Some(text),
            _ => None,
        })?;
        Ok(out)
    }

    /// Runs structured OCR returning word-level normalized bounding boxes (`0..=10000`).
    pub fn extract_ocr_structured(
        &mut self,
        clip_id: u64,
        engine_override: Option<&str>,
    ) -> Result<clipvaz_protocol::OcrDocumentDto, ClientError> {
        let (_, _, out) = self.send_expect(
            Request::ExtractOcrStructured {
                clip_id,
                engine_override: engine_override.map(str::to_owned),
            },
            |r| match r {
                Reply::OcrStructured { doc } => Some(doc),
                _ => None,
            },
        )?;
        Ok(out)
    }

    /// Reads persisted OCR engine preference & add-on availability.
    pub fn get_ocr_settings(&mut self) -> Result<clipvaz_protocol::OcrSettingsDto, ClientError> {
        let (_, _, out) = self.send_expect(Request::GetOcrSettings, |r| match r {
            Reply::OcrSettings { settings } => Some(settings),
            _ => None,
        })?;
        Ok(out)
    }

    /// Updates persisted OCR engine preference (`auto` | `fast` | `accurate`) & `auto_fallback`.
    pub fn set_ocr_settings(
        &mut self,
        default_engine: &str,
        auto_fallback: bool,
    ) -> Result<clipvaz_protocol::OcrSettingsDto, ClientError> {
        let sequence = self.next_seq()?;
        let (_, _, out) = self.send_expect(
            Request::SetOcrSettings {
                sequence,
                default_engine: default_engine.to_owned(),
                auto_fallback,
            },
            |r| match r {
                Reply::OcrSettings { settings } => Some(settings),
                _ => None,
            },
        )?;
        Ok(out)
    }

    /// Starts non-blocking download of the optional Accurate OCR ONNX add-on (~16 MB).
    pub fn install_ocr_addon(
        &mut self,
    ) -> Result<clipvaz_protocol::AddonInstallStatusDto, ClientError> {
        let (_, _, out) = self.send_expect(Request::InstallOcrAddon, |r| match r {
            Reply::AddonInstallStatus { status } => Some(status),
            _ => None,
        })?;
        Ok(out)
    }

    /// Polls progress of an active Accurate OCR add-on download.
    pub fn poll_ocr_addon_install(
        &mut self,
    ) -> Result<clipvaz_protocol::AddonInstallStatusDto, ClientError> {
        let (_, _, out) = self.send_expect(Request::PollOcrAddonInstall, |r| match r {
            Reply::AddonInstallStatus { status } => Some(status),
            _ => None,
        })?;
        Ok(out)
    }

    /// Removes downloaded Accurate OCR add-on files to free disk space.
    pub fn remove_ocr_addon(&mut self) -> Result<clipvaz_protocol::OcrSettingsDto, ClientError> {
        let sequence = self.next_seq()?;
        let (_, _, out) = self.send_expect(Request::RemoveOcrAddon { sequence }, |r| match r {
            Reply::OcrSettings { settings } => Some(settings),
            _ => None,
        })?;
        Ok(out)
    }

    /// Reads current GitHub Releases update state and auto-check preference.
    pub fn get_update_status(&mut self) -> Result<clipvaz_protocol::UpdateStatusDto, ClientError> {
        let (_, _, out) = self.send_expect(Request::GetUpdateStatus, |r| match r {
            Reply::UpdateStatus { status } => Some(status),
            _ => None,
        })?;
        Ok(out)
    }

    /// Persists the opt-in background auto-check preference.
    pub fn set_auto_update_enabled(
        &mut self,
        enabled: bool,
    ) -> Result<clipvaz_protocol::UpdateStatusDto, ClientError> {
        let sequence = self.next_seq()?;
        let (_, _, out) = self.send_expect(
            Request::SetAutoUpdateEnabled { sequence, enabled },
            |r| match r {
                Reply::UpdateStatus { status } => Some(status),
                _ => None,
            },
        )?;
        Ok(out)
    }

    /// Starts a non-blocking GitHub Releases latest-version check.
    pub fn check_for_updates(&mut self) -> Result<clipvaz_protocol::UpdateStatusDto, ClientError> {
        let (_, _, out) = self.send_expect(Request::CheckForUpdates, |r| match r {
            Reply::UpdateStatus { status } => Some(status),
            _ => None,
        })?;
        Ok(out)
    }

    /// Starts downloading, verifying, and staging the available GitHub release update.
    pub fn start_update_download(
        &mut self,
    ) -> Result<clipvaz_protocol::UpdateStatusDto, ClientError> {
        let (_, _, out) = self.send_expect(Request::StartUpdateDownload, |r| match r {
            Reply::UpdateStatus { status } => Some(status),
            _ => None,
        })?;
        Ok(out)
    }

    /// Cancels an active update check or download.
    pub fn cancel_update(&mut self) -> Result<clipvaz_protocol::UpdateStatusDto, ClientError> {
        let (_, _, out) = self.send_expect(Request::CancelUpdate, |r| match r {
            Reply::UpdateStatus { status } => Some(status),
            _ => None,
        })?;
        Ok(out)
    }

    /// Launches the detached updater helper for a verified staged update and shuts down daemon.
    pub fn apply_staged_update(
        &mut self,
    ) -> Result<clipvaz_protocol::UpdateStatusDto, ClientError> {
        let sequence = self.next_seq()?;
        let ui_pid = Some(std::process::id());
        let (_, _, out) = self.send_expect(
            Request::ApplyStagedUpdate { sequence, ui_pid },
            |r| match r {
                Reply::UpdateStatus { status } => Some(status),
                _ => None,
            },
        )?;
        Ok(out)
    }

    /// Resizes an image clip to `scale_percent` as a PNG file and publishes it as `CF_HDROP` (`FR-19`).
    pub fn resize_image_as_file(
        &mut self,
        clip_id: u64,
        scale_percent: u32,
        target_hwnd: u64,
        target_pid: u32,
        observed_sequence: u32,
    ) -> Result<PasteStatus, ClientError> {
        let sequence = self.next_seq()?;
        let (_, _, out) = self.send_expect(
            Request::ResizeImageAsFile {
                sequence,
                clip_id,
                scale_percent,
                target_hwnd,
                target_pid,
                observed_sequence,
            },
            |r| match r {
                Reply::PasteResult { status } => Some(status),
                _ => None,
            },
        )?;
        Ok(out)
    }

    /// Adds or removes an app basename (e.g. `"keepassxc.exe"`) from the live capture blacklist (`P4-06`).
    pub fn set_app_blacklisted(
        &mut self,
        app_exe: String,
        blacklisted: bool,
    ) -> Result<u64, ClientError> {
        let sequence = self.next_seq()?;
        self.send_mutation_rev(Request::SetAppBlacklisted {
            sequence,
            app_exe,
            blacklisted,
        })
    }

    /// Starts an ephemeral LAN QR Share Send session for `clip_id` and returns its one-shot URL.
    pub fn start_lan_share_send(&mut self, clip_id: u64) -> Result<String, ClientError> {
        let sequence = self.next_seq()?;
        let (_, _, out) = self.send_expect(
            Request::StartLanShareSend { sequence, clip_id },
            |r| match r {
                Reply::LanShareStatus {
                    active: true,
                    url: Some(url),
                    ..
                } => Some(url),
                _ => None,
            },
        )?;
        Ok(out)
    }

    /// Starts an ephemeral LAN QR Share Receive session and returns its full status snapshot.
    pub fn start_lan_share_receive_status(&mut self) -> Result<LanShareStatusInfo, ClientError> {
        let sequence = self.next_seq()?;
        let (_, _, out) =
            self.send_expect(Request::StartLanShareReceive { sequence }, |r| match r {
                Reply::LanShareStatus {
                    active,
                    url,
                    expires_at_ms,
                    transfer_count,
                    active_upload,
                    received_items,
                    ..
                } if active => Some(LanShareStatusInfo {
                    active,
                    url,
                    expires_at_ms,
                    transfer_count,
                    active_upload,
                    received_items,
                }),
                _ => None,
            })?;
        Ok(out)
    }

    /// Starts an ephemeral LAN QR Share Receive session and returns its URL.
    #[allow(dead_code)]
    pub fn start_lan_share_receive(&mut self) -> Result<String, ClientError> {
        self.start_lan_share_receive_status()?
            .url
            .ok_or(ClientError::UnexpectedReply)
    }

    pub fn extend_lan_share_ttl(
        &mut self,
        add_secs: u64,
    ) -> Result<LanShareStatusInfo, ClientError> {
        let sequence = self.next_seq()?;
        let (_, _, out) = self.send_expect(
            Request::ExtendLanShareTtl { sequence, add_secs },
            |r| match r {
                Reply::LanShareStatus {
                    active,
                    url,
                    expires_at_ms,
                    transfer_count,
                    active_upload,
                    received_items,
                    ..
                } => Some(LanShareStatusInfo {
                    active,
                    url,
                    expires_at_ms,
                    transfer_count,
                    active_upload,
                    received_items,
                }),
                _ => None,
            },
        )?;
        Ok(out)
    }

    pub fn commit_lan_received_item(
        &mut self,
        item_id: u64,
        copy_to_clipboard: bool,
    ) -> Result<LanShareStatusInfo, ClientError> {
        let sequence = self.next_seq()?;
        let (_, _, out) = self.send_expect(
            Request::CommitLanReceivedItem {
                sequence,
                item_id,
                copy_to_clipboard,
            },
            |r| match r {
                Reply::LanShareStatus {
                    active,
                    url,
                    expires_at_ms,
                    transfer_count,
                    active_upload,
                    received_items,
                    ..
                } => Some(LanShareStatusInfo {
                    active,
                    url,
                    expires_at_ms,
                    transfer_count,
                    active_upload,
                    received_items,
                }),
                _ => None,
            },
        )?;
        Ok(out)
    }

    pub fn commit_all_lan_received_items(&mut self) -> Result<LanShareStatusInfo, ClientError> {
        let sequence = self.next_seq()?;
        let (_, _, out) = self.send_expect(
            Request::CommitAllLanReceivedItems { sequence },
            |r| match r {
                Reply::LanShareStatus {
                    active,
                    url,
                    expires_at_ms,
                    transfer_count,
                    active_upload,
                    received_items,
                    ..
                } => Some(LanShareStatusInfo {
                    active,
                    url,
                    expires_at_ms,
                    transfer_count,
                    active_upload,
                    received_items,
                }),
                _ => None,
            },
        )?;
        Ok(out)
    }

    pub fn discard_lan_received_item(
        &mut self,
        item_id: u64,
    ) -> Result<LanShareStatusInfo, ClientError> {
        let sequence = self.next_seq()?;
        let (_, _, out) = self.send_expect(
            Request::DiscardLanReceivedItem { sequence, item_id },
            |r| match r {
                Reply::LanShareStatus {
                    active,
                    url,
                    expires_at_ms,
                    transfer_count,
                    active_upload,
                    received_items,
                    ..
                } => Some(LanShareStatusInfo {
                    active,
                    url,
                    expires_at_ms,
                    transfer_count,
                    active_upload,
                    received_items,
                }),
                _ => None,
            },
        )?;
        Ok(out)
    }

    /// Reads current managed media bytes and configured quota in MiB.
    pub fn get_storage_stats(&mut self) -> Result<StorageStatsInfo, ClientError> {
        let (_, _, out) = self.send_expect(Request::GetStorageStats, |r| match r {
            Reply::StorageStats {
                media_bytes,
                media_quota_mb,
                ..
            } => Some(StorageStatsInfo {
                media_bytes,
                media_quota_mb,
            }),
            _ => None,
        })?;
        Ok(out)
    }

    /// Updates the managed media quota in MiB and immediately applies retention pruning.
    pub fn set_media_quota(&mut self, quota_mb: u32) -> Result<u64, ClientError> {
        let sequence = self.next_seq()?;
        self.send_mutation_rev(Request::SetMediaQuota { sequence, quota_mb })
    }

    /// Reads clear-history impact counts and the snapshot revision required to confirm.
    pub fn get_clear_impact(&mut self) -> Result<(u64, u64, u64), ClientError> {
        let env = self.send(Request::GetClearImpact)?;
        let env_rev = env.revision;
        let out = map_reply_expect(env.reply, |r| match r {
            Reply::ClearImpact {
                clip_count,
                pinned_count,
            } => Some((env_rev, clip_count, pinned_count)),
            _ => None,
        })?;
        Ok(out)
    }

    /// Clears history only if the daemon is still at `confirmed_revision`.
    pub fn clear_history(&mut self, confirmed_revision: u64) -> Result<u64, ClientError> {
        let sequence = self.next_seq()?;
        self.send_mutation_rev(Request::ClearHistory {
            sequence,
            confirmed_revision,
        })
    }

    /// Rebuilds the daemon FTS5 index from eligible clips without losing history.
    pub fn repair_fts(&mut self) -> Result<u64, ClientError> {
        let sequence = self.next_seq()?;
        self.send_mutation_rev(Request::RepairFts { sequence })
    }

    /// Pauses clipboard capture for `duration_secs` (`0` resumes immediately, P2-01).
    pub fn pause_capture(&mut self, duration_secs: u64) -> Result<u64, ClientError> {
        let sequence = self.next_seq()?;
        self.send_mutation_rev(Request::PauseCapture {
            sequence,
            duration_secs,
        })
    }

    /// Requests graceful daemon shutdown via the trusted local pipe (`system-tray`).
    pub fn quit_daemon(&mut self) -> Result<u64, ClientError> {
        let sequence = self.next_seq()?;
        self.send_mutation_rev(Request::QuitDaemon { sequence })
    }

    /// Enables or disables current-user Windows auto-start (`P2-01`).
    pub fn set_autostart(&mut self, enabled: bool) -> Result<u64, ClientError> {
        let sequence = self.next_seq()?;
        self.send_mutation_rev(Request::SetAutostart { sequence, enabled })
    }

    /// Updates a clip's stored text body inline (`P2-04`).
    pub fn update_clip_body(&mut self, clip_id: u64, body: String) -> Result<u64, ClientError> {
        let sequence = self.next_seq()?;
        self.send_mutation_rev(Request::UpdateClipBody {
            sequence,
            clip_id,
            body,
        })
    }

    /// Lists saved Clipboard Sessions (`P2-07`).
    pub fn list_sessions(&mut self) -> Result<Vec<SessionSummaryDto>, ClientError> {
        let (_, _, out) = self.send_expect(Request::ListSessions, |r| match r {
            Reply::SessionsPage { sessions } => Some(sessions),
            _ => None,
        })?;
        Ok(out)
    }

    /// Saves a Clipboard Session from `clip_ids` (`P2-07`).
    pub fn save_session(
        &mut self,
        name: String,
        clip_ids: Vec<u64>,
    ) -> Result<SessionSummaryDto, ClientError> {
        let sequence = self.next_seq()?;
        let (_, _, out) = self.send_expect(
            Request::SaveSession {
                sequence,
                name,
                clip_ids,
            },
            |r| match r {
                Reply::SessionSaved { session } => Some(session),
                _ => None,
            },
        )?;
        Ok(out)
    }

    /// Loads clips belonging to a saved session (`P2-07`).
    pub fn get_session_clips(
        &mut self,
        session_id: u64,
        limit: u32,
    ) -> Result<(u64, Vec<ClipSummaryDto>), ClientError> {
        let env = self.send(Request::GetSessionClips { session_id, limit })?;
        let env_rev = env.revision;
        let out = map_reply_expect(env.reply, |r| match r {
            Reply::ClipsPage { items } => Some((env_rev, items)),
            _ => None,
        })?;
        Ok(out)
    }

    /// Persists the last viewed clip for `session_id` (`P2-09` Resume My Work).
    pub fn set_session_last_viewed(
        &mut self,
        session_id: u64,
        clip_id: u64,
    ) -> Result<u64, ClientError> {
        let sequence = self.next_seq()?;
        self.send_mutation_rev(Request::SetSessionLastViewed {
            sequence,
            session_id,
            clip_id,
        })
    }

    /// Deletes a saved session without removing its underlying clips (`P2-07`).
    pub fn delete_session(&mut self, session_id: u64) -> Result<u64, ClientError> {
        let sequence = self.next_seq()?;
        self.send_mutation_rev(Request::DeleteSession {
            sequence,
            session_id,
        })
    }

    /// Renames a saved session (`P2-07`).
    pub fn rename_session(&mut self, session_id: u64, name: String) -> Result<u64, ClientError> {
        let sequence = self.next_seq()?;
        self.send_mutation_rev(Request::RenameSession {
            sequence,
            session_id,
            name,
        })
    }

    /// Lists local templates matching an optional search query (`P4-03` / `FR-21`).
    pub fn list_templates(
        &mut self,
        query: Option<String>,
        limit: u32,
    ) -> Result<Vec<TemplateDto>, ClientError> {
        let (_, _, out) =
            self.send_expect(Request::ListTemplates { query, limit }, |r| match r {
                Reply::TemplatesPage { items } => Some(items),
                _ => None,
            })?;
        Ok(out)
    }

    /// Creates a new local template (`P4-03`).
    pub fn create_template(
        &mut self,
        title: String,
        shortcut: String,
        body: String,
    ) -> Result<TemplateDto, ClientError> {
        let sequence = self.next_seq()?;
        let (_, _, out) = self.send_expect(
            Request::CreateTemplate {
                sequence,
                title,
                shortcut,
                category: String::new(),
                tags: String::new(),
                body,
            },
            |r| match r {
                Reply::TemplateOk { template, .. } => Some(template),
                _ => None,
            },
        )?;
        Ok(out)
    }

    /// Updates an existing local template with optimistic version checking (`P4-03`).
    pub fn update_template(
        &mut self,
        template_id: u64,
        expected_version: u64,
        title: String,
        shortcut: String,
        body: String,
    ) -> Result<TemplateDto, ClientError> {
        let sequence = self.next_seq()?;
        let (_, _, out) = self.send_expect(
            Request::UpdateTemplate {
                sequence,
                template_id,
                expected_version,
                title,
                shortcut,
                category: String::new(),
                tags: String::new(),
                body,
            },
            |r| match r {
                Reply::TemplateOk { template, .. } => Some(template),
                _ => None,
            },
        )?;
        Ok(out)
    }

    /// Deletes a local template (`P4-03`).
    pub fn delete_template(&mut self, template_id: u64) -> Result<u64, ClientError> {
        let sequence = self.next_seq()?;
        self.send_mutation_rev(Request::DeleteTemplate {
            sequence,
            template_id,
        })
    }

    /// Converts any eligible non-sensitive text clip to an independent local template (`AC-13.2`).
    pub fn convert_clip_to_template(
        &mut self,
        clip_id: u64,
        title: String,
        shortcut: String,
    ) -> Result<TemplateDto, ClientError> {
        let sequence = self.next_seq()?;
        let (_, _, out) = self.send_expect(
            Request::ConvertClipToTemplate {
                sequence,
                clip_id,
                title,
                shortcut,
            },
            |r| match r {
                Reply::TemplateOk { template, .. } => Some(template),
                _ => None,
            },
        )?;
        Ok(out)
    }

    /// Renders and pastes a local template using explicit placeholder values (`AC-21.6`, `AC-21.7`).
    pub fn use_template(
        &mut self,
        template_id: u64,
        expected_version: u64,
        values: Vec<(String, String)>,
        target_hwnd: u64,
        target_pid: u32,
        observed_sequence: u32,
    ) -> Result<PasteStatus, ClientError> {
        let sequence = self.next_seq()?;
        let (_, _, out) = self.send_expect(
            Request::UseTemplate {
                sequence,
                template_id,
                expected_version,
                values,
                target_hwnd,
                target_pid,
                observed_sequence,
            },
            |r| match r {
                Reply::PasteResult { status } => Some(status),
                _ => None,
            },
        )?;
        Ok(out)
    }

    /// Persists explicit UI language (`"en"` or `"id"`, `FR-25` / `AC-25.3`).
    pub fn set_locale(&mut self, locale: &str) -> Result<u64, ClientError> {
        let sequence = self.next_seq()?;
        self.send_mutation_rev(Request::SetLocale {
            sequence,
            locale: locale.to_owned(),
        })
    }

    /// Exports settings, blacklist, and local templates as a validated JSON Config Pack (`AC-25.1`).
    pub fn export_config_pack(&mut self) -> Result<String, ClientError> {
        let (_, _, out) = self.send_expect(Request::ExportConfigPack, |r| match r {
            Reply::ConfigPack { json } => Some(json),
            _ => None,
        })?;
        Ok(out)
    }

    /// Validates and atomically imports a JSON Config Pack (`AC-25.1`, `NEG-19`).
    pub fn import_config_pack(&mut self, json: String) -> Result<(u32, u32), ClientError> {
        let sequence = self.next_seq()?;
        let (_, _, out) =
            self.send_expect(Request::ImportConfigPack { sequence, json }, |r| match r {
                Reply::ConfigImported {
                    templates_imported,
                    blacklist_imported,
                    ..
                } => Some((templates_imported, blacklist_imported)),
                _ => None,
            })?;
        Ok(out)
    }

    /// Probes bounded audio/video header metadata for a `FileList` clip via the daemon.
    pub fn probe_media_meta(
        &mut self,
        clip_id: u64,
    ) -> Result<(Option<String>, Option<u64>), ClientError> {
        let (_, _, out) = self.send_expect(Request::ProbeMediaMeta { clip_id }, |r| match r {
            Reply::MediaMeta {
                badge, duration_ms, ..
            } => Some((badge, duration_ms)),
            _ => None,
        })?;
        Ok(out)
    }

    /// Starts an asynchronous call-by-need conversion job.
    pub fn start_convert_job(
        &mut self,
        req: StartConvertReq,
    ) -> Result<clipvaz_protocol::WireConvertStatus, ClientError> {
        let sequence = self.next_seq()?;
        let (_, _, out) = self.send_expect(
            Request::StartConvertJob {
                sequence,
                job_id: req.job_id,
                kind: req.kind,
                input_paths: req.input_paths,
                range_arg: req.range_arg,
                start_arg: req.start_arg,
                end_arg: req.end_arg,
                allow_remote: req.allow_remote,
            },
            |r| match r {
                Reply::ConvertJobStatus { status } => Some(status),
                _ => None,
            },
        )?;
        Ok(out)
    }

    /// Polls an active or completed conversion job status.
    pub fn poll_convert_job(
        &mut self,
        job_id: u64,
    ) -> Result<clipvaz_protocol::WireConvertStatus, ClientError> {
        let (_, _, out) = self.send_expect(Request::PollConvertJob { job_id }, |r| match r {
            Reply::ConvertJobStatus { status } => Some(status),
            _ => None,
        })?;
        Ok(out)
    }

    /// Cooperatively cancels a running conversion job (daemon deletes partial temp files).
    pub fn cancel_convert_job(&mut self, job_id: u64) -> Result<(), ClientError> {
        let sequence = self.next_seq()?;
        let (_, _, out) = self.send_expect(
            Request::CancelConvertJob { sequence, job_id },
            |r| match r {
                Reply::ConvertJobStatus { .. } => Some(()),
                _ => None,
            },
        )?;
        Ok(out)
    }

    /// Copies a completed conversion job's staged output next to the original file safely.
    pub fn save_convert_next_to_original(
        &mut self,
        job_id: u64,
        original_path: String,
        suffix: String,
    ) -> Result<String, ClientError> {
        let sequence = self.next_seq()?;
        let (_, _, out) = self.send_expect(
            Request::SaveConvertNextToOriginal {
                sequence,
                job_id,
                original_path,
                suffix,
            },
            |r| match r {
                Reply::ConvertSaved { saved_path, .. } => Some(saved_path),
                _ => None,
            },
        )?;
        Ok(out)
    }

    pub fn list_workspaces(
        &mut self,
    ) -> Result<
        (
            Vec<clipvaz_protocol::WireWorkspaceDto>,
            String,
            clipvaz_protocol::WirePresentationState,
        ),
        ClientError,
    > {
        let (_, _, out) = self.send_expect(Request::ListWorkspaces, |r| match r {
            Reply::WorkspacesList {
                workspaces,
                active_workspace_id,
                presentation,
            } => Some((workspaces, active_workspace_id, presentation)),
            _ => None,
        })?;
        Ok(out)
    }

    pub fn switch_workspace(
        &mut self,
        workspace_id: String,
    ) -> Result<(String, clipvaz_protocol::WirePresentationState), ClientError> {
        let sequence = self.next_seq()?;
        let (_, _, out) = self.send_expect(
            Request::SwitchWorkspace {
                sequence,
                workspace_id,
            },
            |r| match r {
                Reply::WorkspaceAck {
                    active_workspace_id,
                    presentation,
                } => Some((active_workspace_id, presentation)),
                _ => None,
            },
        )?;
        Ok(out)
    }

    pub fn upsert_workspace(
        &mut self,
        id: Option<String>,
        name: String,
        accent_color: String,
    ) -> Result<
        (
            Vec<clipvaz_protocol::WireWorkspaceDto>,
            String,
            clipvaz_protocol::WirePresentationState,
        ),
        ClientError,
    > {
        let sequence = self.next_seq()?;
        let (_, _, out) = self.send_expect(
            Request::UpsertWorkspace {
                sequence,
                id,
                name,
                accent_color,
            },
            |r| match r {
                Reply::WorkspacesList {
                    workspaces,
                    active_workspace_id,
                    presentation,
                } => Some((workspaces, active_workspace_id, presentation)),
                _ => None,
            },
        )?;
        Ok(out)
    }

    pub fn delete_workspace(
        &mut self,
        workspace_id: String,
        reassign_to_default: bool,
    ) -> Result<
        (
            Vec<clipvaz_protocol::WireWorkspaceDto>,
            String,
            clipvaz_protocol::WirePresentationState,
        ),
        ClientError,
    > {
        let sequence = self.next_seq()?;
        let (_, _, out) = self.send_expect(
            Request::DeleteWorkspace {
                sequence,
                workspace_id,
                reassign_to_default,
            },
            |r| match r {
                Reply::WorkspacesList {
                    workspaces,
                    active_workspace_id,
                    presentation,
                } => Some((workspaces, active_workspace_id, presentation)),
                _ => None,
            },
        )?;
        Ok(out)
    }

    pub fn move_clip_workspace(
        &mut self,
        clip_id: u64,
        target_workspace_id: String,
    ) -> Result<(), ClientError> {
        let sequence = self.next_seq()?;
        let (_, _, out) = self.send_expect(
            Request::MoveClipWorkspace {
                sequence,
                clip_id,
                target_workspace_id,
            },
            |r| match r {
                Reply::WorkspaceAck { .. } => Some(()),
                _ => None,
            },
        )?;
        Ok(out)
    }

    pub fn toggle_item_global(
        &mut self,
        is_template: bool,
        item_id: u64,
        is_global: bool,
    ) -> Result<(), ClientError> {
        let sequence = self.next_seq()?;
        let (_, _, out) = self.send_expect(
            Request::ToggleItemGlobal {
                sequence,
                is_template,
                item_id,
                is_global,
            },
            |r| match r {
                Reply::WorkspaceAck { .. } => Some(()),
                _ => None,
            },
        )?;
        Ok(out)
    }

    pub fn set_presentation_mode(
        &mut self,
        active: bool,
        allow_pins_templates: bool,
    ) -> Result<(String, clipvaz_protocol::WirePresentationState), ClientError> {
        let sequence = self.next_seq()?;
        let (_, _, out) = self.send_expect(
            Request::SetPresentationMode {
                sequence,
                active,
                allow_pins_templates,
            },
            |r| match r {
                Reply::WorkspaceAck {
                    active_workspace_id,
                    presentation,
                } => Some((active_workspace_id, presentation)),
                _ => None,
            },
        )?;
        Ok(out)
    }

    /// Lazily probes whether optional Tier 3 `ffmpeg` is available (managed install or `PATH`).
    pub fn probe_ffmpeg_tier3(&mut self) -> Result<(bool, bool, u64), ClientError> {
        let (_, _, out) = self.send_expect(Request::ProbeFfmpegTier3, |r| match r {
            Reply::FfmpegAvailability {
                available,
                managed_installed,
                disk_bytes,
            } => Some((available, managed_installed, disk_bytes)),
            _ => None,
        })?;
        Ok(out)
    }

    /// Starts non-blocking download and SHA-256 verification of the managed `ffmpeg` add-on.
    pub fn install_ffmpeg_addon(
        &mut self,
    ) -> Result<clipvaz_protocol::AddonInstallStatusDto, ClientError> {
        let (_, _, out) = self.send_expect(Request::InstallFfmpegAddon, |r| match r {
            Reply::AddonInstallStatus { status } => Some(status),
            _ => None,
        })?;
        Ok(out)
    }

    /// Polls progress of an active managed `ffmpeg` add-on installation.
    pub fn poll_ffmpeg_addon_install(
        &mut self,
    ) -> Result<clipvaz_protocol::AddonInstallStatusDto, ClientError> {
        let (_, _, out) = self.send_expect(Request::PollFfmpegAddonInstall, |r| match r {
            Reply::AddonInstallStatus { status } => Some(status),
            _ => None,
        })?;
        Ok(out)
    }

    /// Cancels an active managed `ffmpeg` add-on download/extraction.
    pub fn cancel_ffmpeg_addon_install(
        &mut self,
    ) -> Result<clipvaz_protocol::AddonInstallStatusDto, ClientError> {
        let (_, _, out) = self.send_expect(Request::CancelFfmpegAddonInstall, |r| match r {
            Reply::AddonInstallStatus { status } => Some(status),
            _ => None,
        })?;
        Ok(out)
    }

    /// Removes the managed `ffmpeg` add-on to free disk space.
    pub fn remove_ffmpeg_addon(&mut self) -> Result<(bool, bool, u64), ClientError> {
        let sequence = self.next_seq()?;
        let (_, _, out) =
            self.send_expect(Request::RemoveFfmpegAddon { sequence }, |r| match r {
                Reply::FfmpegAvailability {
                    available,
                    managed_installed,
                    disk_bytes,
                } => Some((available, managed_installed, disk_bytes)),
                _ => None,
            })?;
        Ok(out)
    }

    /// Lists applications configured to receive `Shift+Insert` instead of `Ctrl+V` (`AC-25.2`).
    pub fn get_shift_insert_apps(&mut self) -> Result<Vec<String>, ClientError> {
        let (_, _, out) = self.send_expect(Request::GetShiftInsertApps, |r| match r {
            Reply::ShiftInsertApps { apps } => Some(apps),
            _ => None,
        })?;
        Ok(out)
    }

    /// Toggles `Shift+Insert` paste key for an application executable (`AC-25.2`).
    pub fn set_app_shift_insert(
        &mut self,
        app_exe: &str,
        enabled: bool,
    ) -> Result<u64, ClientError> {
        let sequence = self.next_seq()?;
        self.send_mutation_rev(Request::SetAppShiftInsert {
            sequence,
            app_exe: app_exe.to_owned(),
            enabled,
        })
    }

    /// Fetches the full untruncated text body for `clip_id` (avoids 160-char preview truncation).
    pub fn get_clip_body(&mut self, clip_id: u64) -> Result<String, ClientError> {
        let (_, _, out) = self.send_expect(Request::GetClipBody { clip_id }, |r| match r {
            Reply::ClipBody { body } => Some(body),
            _ => None,
        })?;
        Ok(out)
    }

    /// Fetches the stored companion `HTML Format` payload for a rich-text clip (`FR-07`, `FR-18`).
    pub fn get_clip_html(&mut self, clip_id: u64) -> Result<String, ClientError> {
        let (_, _, out) = self.send_expect(Request::GetClipHtml { clip_id }, |r| match r {
            Reply::ClipHtml { html } => Some(html),
            _ => None,
        })?;
        Ok(out)
    }

    /// Fetches structured metadata and bounded text/code snippet for a `FileList` clip.
    pub fn get_file_preview(&mut self, clip_id: u64) -> Result<FilePreviewInfo, ClientError> {
        let (_, _, out) = self.send_expect(Request::GetFilePreview { clip_id }, |r| match r {
            Reply::FilePreview {
                summary,
                snippet,
                has_image_thumb,
                file_count,
                ..
            } => Some(FilePreviewInfo {
                summary,
                snippet,
                has_image_thumb,
                file_count,
            }),
            _ => None,
        })?;
        Ok(out)
    }

    /// Fetches preview for a single entry inside a multi-file `FileList` clip (`Peek` stepping).
    pub fn get_file_preview_at(
        &mut self,
        clip_id: u64,
        file_index: u32,
    ) -> Result<FilePreviewInfo, ClientError> {
        let (_, _, out) = self.send_expect(
            Request::GetFilePreviewAt {
                clip_id,
                file_index,
            },
            |r| match r {
                Reply::FilePreview {
                    summary,
                    snippet,
                    has_image_thumb,
                    file_count,
                    ..
                } => Some(FilePreviewInfo {
                    summary,
                    snippet,
                    has_image_thumb,
                    file_count,
                }),
                _ => None,
            },
        )?;
        Ok(out)
    }

    /// Fetches a bounded aspect-ratio-preserving BGRA8 thumbnail for an image clip (`P3-04`).
    pub fn get_clip_thumbnail(
        &mut self,
        clip_id: u64,
        max_width: u32,
        max_height: u32,
    ) -> Result<ClipThumbnail, ClientError> {
        let (_, _, out) = self.send_expect(
            Request::GetClipThumbnail {
                clip_id,
                max_width,
                max_height,
            },
            |r| match r {
                Reply::ClipThumbnail {
                    width,
                    height,
                    orig_width,
                    orig_height,
                    byte_len,
                    bgra_premul,
                } => Some(ClipThumbnail {
                    width,
                    height,
                    orig_width,
                    orig_height,
                    byte_len,
                    bgra_premul,
                }),
                _ => None,
            },
        )?;
        Ok(out)
    }

    /// Fetches bounded multi-frame BGRA8 animation frames for an animated GIF/WebP clip (`RMP-03`).
    pub fn get_clip_animation(
        &mut self,
        clip_id: u64,
        max_width: u32,
        max_height: u32,
    ) -> Result<ClipAnimation, ClientError> {
        let (_, _, out) = self.send_expect(
            Request::GetClipAnimation {
                clip_id,
                max_width,
                max_height,
            },
            |r| match r {
                Reply::ClipAnimation {
                    width,
                    height,
                    orig_width,
                    orig_height,
                    delays_ms,
                    frames_bgra,
                } => Some(ClipAnimation {
                    width,
                    height,
                    orig_width,
                    orig_height,
                    delays_ms,
                    frames_bgra,
                }),
                _ => None,
            },
        )?;
        Ok(out)
    }

    fn next_seq(&mut self) -> Result<u64, ClientError> {
        let seq = self.next_sequence;
        self.next_sequence = self
            .next_sequence
            .checked_add(1)
            .ok_or(ClientError::ProtocolMismatch)?;
        Ok(seq)
    }

    /// Requests a bounded, copy-only staged export for OLE drag-out (`P2-05`).
    pub fn prepare_drag_export(
        &mut self,
        clip_id: u64,
    ) -> Result<(Option<String>, Option<String>), ClientError> {
        let (_, _, out) =
            self.send_expect(Request::PrepareDragExport { clip_id }, |r| match r {
                Reply::DragExportReady { text, file_path } => Some((text, file_path)),
                _ => None,
            })?;
        Ok(out)
    }

    /// Fetches the current global hotkey preset, opt-in Win+V state, and conflict status (`P2-01`).
    pub fn get_hotkey_settings(&mut self) -> Result<HotkeySettingsInfo, ClientError> {
        let (_, _, out) = self.send_expect(Request::GetHotkeySettings, |r| match r {
            Reply::HotkeySettings {
                preset,
                win_v_override,
                hotkey_conflict,
            } => Some(HotkeySettingsInfo {
                preset,
                win_v_override,
                hotkey_conflict,
            }),
            _ => None,
        })?;
        Ok(out)
    }

    /// Probes which global hotkey presets are currently occupied by another app or Windows.
    pub fn probe_hotkey_conflicts(&mut self) -> Result<Vec<String>, ClientError> {
        let (_, _, out) = self.send_expect(Request::ProbeHotkeyConflicts, |r| match r {
            Reply::HotkeyConflicts { conflicted_presets } => Some(conflicted_presets),
            _ => None,
        })?;
        Ok(out)
    }

    /// Updates and live-reloads the daemon's global popup hotkey preset (`P2-01`).
    pub fn set_hotkey_preset(&mut self, preset: &str) -> Result<u64, ClientError> {
        let sequence = self.next_seq()?;
        self.send_mutation_rev(Request::SetHotkeyPreset {
            sequence,
            preset: preset.to_owned(),
        })
    }

    /// Reads offline translation add-on preset, default target language, and disk usage (`FR-34`).
    pub fn get_translation_settings(&mut self) -> Result<TranslationStatusDto, ClientError> {
        let (_, _, out) = self.send_expect(Request::GetTranslationSettings, |r| match r {
            Reply::TranslationSettings { status } => Some(status),
            _ => None,
        })?;
        Ok(out)
    }

    /// Persists offline translation engine preset and default target language (`AC-34.2`, `AC-34.3`).
    pub fn set_translation_settings(
        &mut self,
        preset: &str,
        default_target_lang: &str,
    ) -> Result<u64, ClientError> {
        let sequence = self.next_seq()?;
        self.send_mutation_rev(Request::SetTranslationSettings {
            sequence,
            preset: preset.to_owned(),
            default_target_lang: default_target_lang.to_owned(),
        })
    }

    /// Starts a non-blocking per-chunk offline translation job (`FR-34`).
    pub fn start_translate_clip(
        &mut self,
        clip_id: u64,
        target_lang: Option<&str>,
        preset_override: Option<&str>,
        text_override: Option<&str>,
    ) -> Result<StartTranslateReply, ClientError> {
        let (_, _, out) = self.send_expect(
            Request::StartTranslateClip {
                clip_id,
                target_lang: target_lang.map(str::to_owned),
                preset_override: preset_override.map(str::to_owned),
                text_override: text_override.map(str::to_owned),
            },
            |r| match r {
                Reply::TranslationJobStatus { job } => Some(StartTranslateReply::Started(job)),
                Reply::TranslationAddonMissing {
                    preset,
                    target_lang,
                    download_size_mb,
                    model_label,
                } => Some(StartTranslateReply::AddonMissing {
                    preset,
                    target_lang,
                    download_size_mb,
                    model_label,
                }),
                _ => None,
            },
        )?;
        Ok(out)
    }

    /// Polls progress or final output of an active background translation job (`FR-34`).
    pub fn poll_translate_job(
        &mut self,
        job_id: u64,
    ) -> Result<TranslationJobStatusDto, ClientError> {
        let (_, _, out) = self.send_expect(Request::PollTranslateJob { job_id }, |r| match r {
            Reply::TranslationJobStatus { job } => Some(job),
            _ => None,
        })?;
        Ok(out)
    }

    /// Cancels an active background translation job and terminates `clipvaz-ml.exe` (`FR-34`).
    pub fn cancel_translate_job(
        &mut self,
        job_id: u64,
    ) -> Result<TranslationJobStatusDto, ClientError> {
        let (_, _, out) =
            self.send_expect(Request::CancelTranslateJob { job_id }, |r| match r {
                Reply::TranslationJobStatus { job } => Some(job),
                _ => None,
            })?;
        Ok(out)
    }

    /// Starts downloading and verifying an offline translation model pack (`AC-34.2`).
    pub fn install_translation_addon(
        &mut self,
        preset: &str,
        target_lang: Option<&str>,
    ) -> Result<AddonInstallStatusDto, ClientError> {
        let (_, _, out) = self.send_expect(
            Request::InstallTranslationAddon {
                preset: preset.to_owned(),
                target_lang: target_lang.map(str::to_owned),
            },
            |r| match r {
                Reply::AddonInstallStatus { status } => Some(status),
                _ => None,
            },
        )?;
        Ok(out)
    }

    /// Polls live download/verification progress of an active model pack install (`AC-34.2`).
    pub fn poll_addon_install(&mut self) -> Result<AddonInstallStatusDto, ClientError> {
        let (_, _, out) = self.send_expect(Request::PollAddonInstall, |r| match r {
            Reply::AddonInstallStatus { status } => Some(status),
            _ => None,
        })?;
        Ok(out)
    }

    /// Cancels an in-progress model pack download and cleans staging files (`AC-34.2`).
    pub fn cancel_addon_install(&mut self) -> Result<AddonInstallStatusDto, ClientError> {
        let (_, _, out) = self.send_expect(Request::CancelAddonInstall, |r| match r {
            Reply::AddonInstallStatus { status } => Some(status),
            _ => None,
        })?;
        Ok(out)
    }

    fn send(&mut self, request: Request) -> Result<ReplyEnvelope, ClientError> {
        let request_id = self.next_request_id;
        self.next_request_id = self
            .next_request_id
            .checked_add(1)
            .ok_or(ClientError::ProtocolMismatch)?;
        let envelope = RequestEnvelope {
            version: PROTOCOL_VERSION,
            connection_nonce: self.connection_nonce,
            request_id,
            request,
        };
        write_frame(&mut self.pipe, &envelope)?;
        let reply: ReplyEnvelope = read_frame(&mut self.pipe)?;
        if reply.version != PROTOCOL_VERSION
            || reply.connection_nonce != self.connection_nonce
            || reply.daemon_instance_id != self.daemon_instance_id
            || reply.request_id != request_id
        {
            return Err(ClientError::ProtocolMismatch);
        }
        Ok(reply)
    }

    pub fn get_media_tools_settings(&mut self) -> Result<MediaToolsSettingsInfo, ClientError> {
        let (_, _, out) = self.send_expect(Request::GetMediaToolsSettings, |r| match r {
            Reply::MediaToolsSettings {
                default_max_dim,
                default_image_format,
                pdf_mode,
            } => Some(MediaToolsSettingsInfo {
                default_max_dim,
                default_image_format,
                pdf_mode,
            }),
            _ => None,
        })?;
        Ok(out)
    }

    pub fn set_media_tools_settings(
        &mut self,
        default_max_dim: u32,
        default_image_format: &str,
        pdf_mode: &str,
    ) -> Result<MediaToolsSettingsInfo, ClientError> {
        let sequence = self.next_seq()?;
        let (_, _, out) = self.send_expect(
            Request::SetMediaToolsSettings {
                sequence,
                default_max_dim,
                default_image_format: default_image_format.to_owned(),
                pdf_mode: pdf_mode.to_owned(),
            },
            |r| match r {
                Reply::MediaToolsSettings {
                    default_max_dim,
                    default_image_format,
                    pdf_mode,
                } => Some(MediaToolsSettingsInfo {
                    default_max_dim,
                    default_image_format,
                    pdf_mode,
                }),
                _ => None,
            },
        )?;
        Ok(out)
    }

    pub fn resize_image_max_dim(
        &mut self,
        clip_id: u64,
        max_dim: u32,
        format: &str,
    ) -> Result<ImageResizedInfo, ClientError> {
        let sequence = self.next_seq()?;
        let (_, _, out) = self.send_expect(
            Request::ResizeImageMaxDim {
                sequence,
                clip_id,
                max_dim,
                format: format.to_owned(),
            },
            |r| match r {
                Reply::ImageResized {
                    path,
                    original_bytes,
                    output_bytes,
                    width,
                    height,
                    format,
                } => Some(ImageResizedInfo {
                    path,
                    original_bytes,
                    output_bytes,
                    width,
                    height,
                    format,
                }),
                _ => None,
            },
        )?;
        Ok(out)
    }

    pub fn list_clips_most_used(&mut self, limit: u32) -> Result<Vec<ClipSummaryDto>, ClientError> {
        let (_, _, out) = self.send_expect(Request::ListClipsMostUsed { limit }, |r| match r {
            Reply::ClipsPage { items } => Some(items),
            _ => None,
        })?;
        Ok(out)
    }

    pub fn set_ignore_next_copy(&mut self, armed: bool) -> Result<u64, ClientError> {
        let sequence = self.next_seq()?;
        self.send_mutation_ok(Request::SetIgnoreNextCopy { sequence, armed })
    }

    pub fn get_ignore_next_copy(&mut self) -> Result<bool, ClientError> {
        let (_, _, out) = self.send_expect(Request::GetIgnoreNextCopy, |r| match r {
            Reply::IgnoreNextCopyState { armed } => Some(armed),
            _ => None,
        })?;
        Ok(out)
    }

    pub fn stop_lan_share(&mut self) -> Result<u64, ClientError> {
        let sequence = self.next_seq()?;
        self.send_mutation_ok(Request::StopLanShare { sequence })
    }

    pub fn get_lan_share_status(&mut self) -> Result<LanShareStatusInfo, ClientError> {
        let (_, _, out) = self.send_expect(Request::GetLanShareStatus, |r| match r {
            Reply::LanShareStatus {
                active,
                url,
                expires_at_ms,
                transfer_count,
                active_upload,
                received_items,
                ..
            } => Some(LanShareStatusInfo {
                active,
                url,
                expires_at_ms,
                transfer_count,
                active_upload,
                received_items,
            }),
            _ => None,
        })?;
        Ok(out)
    }

    pub fn get_clip_note(&mut self, clip_id: u64) -> Result<String, ClientError> {
        let (_, _, out) = self.send_expect(Request::GetClipNote { clip_id }, |r| match r {
            Reply::ClipNote { note, .. } => Some(note),
            _ => None,
        })?;
        Ok(out)
    }

    pub fn set_clip_note(&mut self, clip_id: u64, note: String) -> Result<u64, ClientError> {
        let sequence = self.next_seq()?;
        self.send_mutation_ok(Request::SetClipNote {
            sequence,
            clip_id,
            note,
        })
    }

    pub fn get_template_target_apps(
        &mut self,
        template_id: u64,
    ) -> Result<Vec<String>, ClientError> {
        let (_, _, out) = self.send_expect(
            Request::GetTemplateTargetApps { template_id },
            |r| match r {
                Reply::TemplateTargetApps { target_apps, .. } => Some(target_apps),
                _ => None,
            },
        )?;
        Ok(out)
    }

    pub fn set_template_target_apps(
        &mut self,
        template_id: u64,
        target_apps: Vec<String>,
    ) -> Result<u64, ClientError> {
        let sequence = self.next_seq()?;
        self.send_mutation_ok(Request::SetTemplateTargetApps {
            sequence,
            template_id,
            target_apps,
        })
    }

    pub fn get_blacklist(&mut self) -> Result<(Vec<String>, Vec<String>), ClientError> {
        let (_, _, out) = self.send_expect(Request::GetBlacklist, |r| match r {
            Reply::Blacklist { defaults, custom } => Some((defaults, custom)),
            _ => None,
        })?;
        Ok(out)
    }

    pub fn get_privacy_rules(&mut self) -> Result<PrivacyRulesInfo, ClientError> {
        let (_, _, out) = self.send_expect(Request::GetPrivacyRules, |r| match r {
            Reply::PrivacyRules {
                ignore_patterns,
                custom_ignored_formats,
                ..
            } => Some(PrivacyRulesInfo {
                ignore_patterns,
                custom_ignored_formats,
            }),
            _ => None,
        })?;
        Ok(out)
    }

    pub fn set_ignore_pattern(&mut self, pattern: &str, enabled: bool) -> Result<u64, ClientError> {
        let sequence = self.next_seq()?;
        self.send_mutation_ok(Request::SetIgnorePattern {
            sequence,
            pattern: pattern.to_owned(),
            enabled,
        })
    }

    pub fn set_ignored_format(
        &mut self,
        format_name: &str,
        enabled: bool,
    ) -> Result<u64, ClientError> {
        let sequence = self.next_seq()?;
        self.send_mutation_ok(Request::SetIgnoredFormat {
            sequence,
            format_name: format_name.to_owned(),
            enabled,
        })
    }

    pub fn prune_storage_now(&mut self) -> Result<(u64, u64), ClientError> {
        let sequence = self.next_seq()?;
        let (_, _, out) = self.send_expect(Request::PruneStorageNow { sequence }, |r| match r {
            Reply::PruneOk {
                removed_clips,
                freed_bytes,
                ..
            } => Some((removed_clips, freed_bytes)),
            _ => None,
        })?;
        Ok(out)
    }

    pub fn get_source_title_enabled(&mut self) -> Result<bool, ClientError> {
        let (_, _, out) = self.send_expect(Request::GetSourceTitleEnabled, |r| match r {
            Reply::SourceTitleSetting { enabled } => Some(enabled),
            _ => None,
        })?;
        Ok(out)
    }

    pub fn set_source_title_enabled(&mut self, enabled: bool) -> Result<u64, ClientError> {
        let sequence = self.next_seq()?;
        self.send_mutation_ok(Request::SetSourceTitleEnabled { sequence, enabled })
    }

    pub fn remove_translation_addon(&mut self, preset: Option<&str>) -> Result<u64, ClientError> {
        let sequence = self.next_seq()?;
        self.send_mutation_ok(Request::RemoveTranslationAddon {
            sequence,
            preset: preset.map(str::to_owned),
        })
    }

    pub fn list_clip_formats(&mut self, clip_id: u64) -> Result<Vec<String>, ClientError> {
        let (_, _, out) = self.send_expect(Request::ListClipFormats { clip_id }, |r| match r {
            Reply::ClipFormats { formats, .. } => Some(formats),
            _ => None,
        })?;
        Ok(out)
    }

    pub fn paste_clip_format(
        &mut self,
        clip_id: u64,
        format_tag: &str,
        target_hwnd: u64,
        target_pid: u32,
        observed_sequence: u32,
    ) -> Result<clipvaz_protocol::PasteStatus, ClientError> {
        let sequence = self.next_seq()?;
        let (_, _, out) = self.send_expect(
            Request::PasteClipFormat {
                sequence,
                clip_id,
                format_tag: format_tag.to_owned(),
                target_hwnd,
                target_pid,
                observed_sequence,
            },
            |r| match r {
                Reply::PasteResult { status } => Some(status),
                _ => None,
            },
        )?;
        Ok(out)
    }

    pub fn get_retention_policy(&mut self) -> Result<(u32, u32, u32), ClientError> {
        let (_, _, out) = self.send_expect(Request::GetRetentionPolicy, |r| match r {
            Reply::RetentionPolicy {
                text_days,
                media_days,
                max_items,
            } => Some((text_days, media_days, max_items)),
            _ => None,
        })?;
        Ok(out)
    }

    pub fn set_retention_policy(
        &mut self,
        text_days: u32,
        media_days: u32,
        max_items: u32,
    ) -> Result<u64, ClientError> {
        let sequence = self.next_seq()?;
        self.send_mutation_ok(Request::SetRetentionPolicy {
            sequence,
            text_days,
            media_days,
            max_items,
        })
    }

    pub fn get_health_report(&mut self) -> Result<HealthReportInfo, ClientError> {
        let (_, _, out) = self.send_expect(Request::GetHealthReport, |r| match r {
            Reply::HealthReport {
                db_bytes,
                media_bytes,
                temp_bytes,
                daemon_ram_bytes,
                hotkey_conflict,
                ..
            } => Some(HealthReportInfo {
                db_bytes,
                media_bytes,
                temp_bytes,
                daemon_ram_bytes,
                hotkey_conflict,
            }),
            _ => None,
        })?;
        Ok(out)
    }

    pub fn vacuum_database(&mut self) -> Result<u64, ClientError> {
        let sequence = self.next_seq()?;
        let (_, _, out) = self.send_expect(Request::VacuumDatabase { sequence }, |r| match r {
            Reply::PruneOk { freed_bytes, .. } => Some(freed_bytes),
            _ => None,
        })?;
        Ok(out)
    }

    pub fn clear_temp_cache(&mut self) -> Result<(u64, u64), ClientError> {
        let sequence = self.next_seq()?;
        let (_, _, out) = self.send_expect(Request::ClearTempCache { sequence }, |r| match r {
            Reply::PruneOk {
                removed_clips,
                freed_bytes,
                ..
            } => Some((removed_clips, freed_bytes)),
            _ => None,
        })?;
        Ok(out)
    }

    pub fn export_encrypted_backup(
        &mut self,
        output_path: &str,
        passphrase: &str,
    ) -> Result<u64, ClientError> {
        let sequence = self.next_seq()?;
        let (_, _, out) = self.send_expect(
            Request::ExportEncryptedBackup {
                sequence,
                output_path: output_path.to_owned(),
                passphrase: passphrase.to_owned(),
            },
            |r| match r {
                Reply::BackupOk { bytes, .. } => Some(bytes),
                _ => None,
            },
        )?;
        Ok(out)
    }

    pub fn import_encrypted_backup(
        &mut self,
        input_path: &str,
        passphrase: &str,
    ) -> Result<u64, ClientError> {
        let sequence = self.next_seq()?;
        let (_, _, out) = self.send_expect(
            Request::ImportEncryptedBackup {
                sequence,
                input_path: input_path.to_owned(),
                passphrase: passphrase.to_owned(),
            },
            |r| match r {
                Reply::BackupOk { bytes, .. } => Some(bytes),
                _ => None,
            },
        )?;
        Ok(out)
    }
}

/// Live storage & memory health summary returned by daemon (`#8`).
#[derive(Debug, Clone, Default)]
pub struct HealthReportInfo {
    pub db_bytes: u64,
    pub media_bytes: u64,
    pub temp_bytes: u64,
    pub daemon_ram_bytes: u64,
    pub hotkey_conflict: bool,
}

/// Active LAN QR Share session status snapshot.
#[derive(Debug, Clone)]
pub struct LanShareStatusInfo {
    pub active: bool,
    pub url: Option<String>,
    pub expires_at_ms: Option<i64>,
    pub transfer_count: u32,
    pub active_upload: Option<clipvaz_protocol::LanTransferProgressDto>,
    pub received_items: Vec<clipvaz_protocol::LanReceivedItemDto>,
}

/// Custom privacy ignore patterns and ignored clipboard formats.
#[derive(Debug, Clone, Default)]
pub struct PrivacyRulesInfo {
    pub ignore_patterns: Vec<String>,
    pub custom_ignored_formats: Vec<String>,
}

/// Input parameters for `DaemonClient::start_convert_job`.
#[derive(Debug, Clone)]
pub struct StartConvertReq {
    pub job_id: u64,
    pub kind: clipvaz_protocol::WireConvertKind,
    pub input_paths: Vec<String>,
    pub range_arg: String,
    pub start_arg: String,
    pub end_arg: String,
    pub allow_remote: bool,
}

/// Persisted Image & PDF tools presets returned by daemon.
#[derive(Debug, Clone)]
pub struct MediaToolsSettingsInfo {
    pub default_max_dim: u32,
    pub default_image_format: String,
    pub pdf_mode: String,
}

/// Output summary from lock-aspect max-dimension resize / WebP compression.
#[derive(Debug, Clone)]
pub struct ImageResizedInfo {
    pub path: String,
    pub original_bytes: u64,
    pub output_bytes: u64,
    pub width: u32,
    pub height: u32,
    pub format: String,
}

/// Zero main-thread blocking on cold boot: spawn daemon immediately and poll via UI timer.
pub const AUTO_START_FAST_DELAYS_MS: &[u64] = &[];
pub const AUTO_RECONNECT_INTERVAL_MS: u32 = 100;
pub const AUTO_RECONNECT_MAX_TICKS: u8 = 35;

pub(crate) fn is_missing_pipe_error(err: &ClientError) -> bool {
    const ERROR_FILE_NOT_FOUND: i32 = 2;
    matches!(
        err,
        ClientError::Io(io_err) if io_err.raw_os_error() == Some(ERROR_FILE_NOT_FOUND)
    )
}

/// Returns `true` for transient IPC/pipe errors that should keep `AUTO_RECONNECT_TIMER_ID` retrying.
pub(crate) fn is_retryable_reconnect_error(err: &ClientError) -> bool {
    const ERROR_FILE_NOT_FOUND: i32 = 2;
    const ERROR_PIPE_BUSY: i32 = 231;
    match err {
        ClientError::ProtocolMismatch | ClientError::Wire(_) => false,
        ClientError::Io(io_err) => {
            matches!(
                io_err.raw_os_error(),
                Some(ERROR_FILE_NOT_FOUND | ERROR_PIPE_BUSY)
            ) || matches!(
                io_err.kind(),
                io::ErrorKind::NotFound
                    | io::ErrorKind::ConnectionRefused
                    | io::ErrorKind::ConnectionReset
                    | io::ErrorKind::BrokenPipe
                    | io::ErrorKind::WouldBlock
                    | io::ErrorKind::TimedOut
            )
        }
        _ => true,
    }
}

pub(crate) fn connect_with_retry_fn<T, E>(
    delays_ms: &[u64],
    mut connect: impl FnMut() -> Result<T, E>,
    should_retry: impl Fn(&E) -> bool,
    mut spawn_once: impl FnMut() -> bool,
    mut sleep_ms: impl FnMut(u64),
) -> (Option<T>, bool) {
    match connect() {
        Ok(client) => return (Some(client), false),
        Err(err) if !should_retry(&err) => return (None, false),
        Err(_) => {}
    }
    let spawned = spawn_once();
    if !spawned {
        return (None, false);
    }
    for &delay in delays_ms {
        sleep_ms(delay);
        match connect() {
            Ok(client) => return (Some(client), true),
            Err(err) if !should_retry(&err) => return (None, true),
            Err(_) => {}
        }
    }
    (None, true)
}

/// Connects to `clipvaz-daemon`, spawning a hidden sibling daemon once if the pipe is absent
/// and polling briefly (`AUTO_START_FAST_DELAYS_MS`) for cold-boot readiness.
pub fn connect_with_auto_start(
    instance_key: &str,
    allow_spawn: bool,
) -> (Option<DaemonClient>, bool) {
    connect_with_retry_fn(
        AUTO_START_FAST_DELAYS_MS,
        || DaemonClient::connect(instance_key),
        is_missing_pipe_error,
        || allow_spawn && try_auto_start_daemon(instance_key),
        |ms| thread::sleep(Duration::from_millis(ms)),
    )
}

/// Safe best-effort spawn of sibling `clipvaz-daemon.exe` when the pipe is absent.
/// Protected by the daemon's Win32 Named Mutex single-instance guard (never spawns duplicates).
pub fn try_auto_start_daemon(instance_key: &str) -> bool {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let Ok(exe) = std::env::current_exe() else {
        return false;
    };
    let Some(dir) = exe.parent() else {
        return false;
    };
    let daemon_exe = dir.join("clipvaz-daemon.exe");
    if !daemon_exe.is_file() {
        return false;
    }
    let mut cmd = std::process::Command::new(daemon_exe);
    if !instance_key.is_empty() && instance_key != "v1" && instance_key != "default" {
        cmd.arg("--instance").arg(instance_key);
    }
    cmd.stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
        .is_ok()
}

/// Default per-I/O deadline on client Named Pipe operations (prevents UI-thread hang).
const CLIENT_IO_TIMEOUT_MS: u32 = 3_500;

/// RAII Win32 Overlapped Named Pipe stream with strict per-operation deadline & `CancelIoEx`.
struct TimedPipe {
    pipe: *mut std::ffi::c_void,
    io_event: *mut std::ffi::c_void,
    timeout_ms: u32,
}

// SAFETY: Win32 kernel handles (`pipe` + manual-reset `io_event`) are owned exclusively by
// `TimedPipe` and safe to move between threads.
unsafe impl Send for TimedPipe {}

impl Drop for TimedPipe {
    fn drop(&mut self) {
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn CancelIoEx(
                h_file: *mut std::ffi::c_void,
                lp_overlapped: *const std::ffi::c_void,
            ) -> i32;
            fn CloseHandle(h_object: *mut std::ffi::c_void) -> i32;
        }
        unsafe {
            if !self.pipe.is_null() {
                let _ = CancelIoEx(self.pipe, null());
                let _ = CloseHandle(self.pipe);
            }
            if !self.io_event.is_null() {
                let _ = CloseHandle(self.io_event);
            }
        }
    }
}

#[repr(C)]
#[derive(Default)]
struct ClientOverlapped {
    internal: usize,
    internal_high: usize,
    offset: u32,
    offset_high: u32,
    h_event: *mut std::ffi::c_void,
}

impl TimedPipe {
    fn wait_io(&self, ov: &ClientOverlapped) -> io::Result<u32> {
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn WaitForSingleObject(h_handle: *mut std::ffi::c_void, dw_milliseconds: u32) -> u32;
            fn CancelIoEx(
                h_file: *mut std::ffi::c_void,
                lp_overlapped: *const std::ffi::c_void,
            ) -> i32;
            fn GetOverlappedResult(
                h_file: *mut std::ffi::c_void,
                lp_overlapped: *const ClientOverlapped,
                lp_number_of_bytes_transferred: *mut u32,
                b_wait: i32,
            ) -> i32;
            fn GetLastError() -> u32;
        }
        const WAIT_OBJECT_0: u32 = 0;
        const WAIT_TIMEOUT: u32 = 0x0000_0102;

        let wait = unsafe { WaitForSingleObject(self.io_event, self.timeout_ms) };
        if wait != WAIT_OBJECT_0 {
            unsafe {
                let _ = CancelIoEx(self.pipe, (ov as *const ClientOverlapped).cast());
                let mut n = 0u32;
                let _ = GetOverlappedResult(self.pipe, ov, &mut n, 1);
            }
            let msg = if wait == WAIT_TIMEOUT {
                "ipc client io timeout"
            } else {
                "ipc client wait failed"
            };
            return Err(io::Error::new(io::ErrorKind::UnexpectedEof, msg));
        }
        let mut transferred = 0u32;
        if unsafe { GetOverlappedResult(self.pipe, ov, &mut transferred, 0) } == 0 {
            let err = unsafe { GetLastError() };
            return Err(map_client_pipe_err(err));
        }
        Ok(transferred)
    }
}

fn map_client_pipe_err(err: u32) -> io::Error {
    const ERROR_BROKEN_PIPE: u32 = 109;
    const ERROR_NO_DATA: u32 = 232;
    const ERROR_PIPE_NOT_CONNECTED: u32 = 233;
    if matches!(
        err,
        ERROR_BROKEN_PIPE | ERROR_NO_DATA | ERROR_PIPE_NOT_CONNECTED
    ) {
        io::Error::new(io::ErrorKind::UnexpectedEof, "daemon pipe disconnected")
    } else {
        io::Error::from_raw_os_error(err as i32)
    }
}

impl Read for TimedPipe {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn ResetEvent(h_event: *mut std::ffi::c_void) -> i32;
            fn ReadFile(
                h_file: *mut std::ffi::c_void,
                lp_buffer: *mut u8,
                n_number_of_bytes_to_read: u32,
                lp_number_of_bytes_read: *mut u32,
                lp_overlapped: *mut ClientOverlapped,
            ) -> i32;
            fn GetLastError() -> u32;
        }
        const ERROR_IO_PENDING: u32 = 997;

        let to_read = u32::try_from(buf.len()).unwrap_or(u32::MAX);
        unsafe {
            let _ = ResetEvent(self.io_event);
        }
        let mut ov = ClientOverlapped {
            h_event: self.io_event,
            ..Default::default()
        };
        let mut read_now = 0u32;
        let rc = unsafe { ReadFile(self.pipe, buf.as_mut_ptr(), to_read, &mut read_now, &mut ov) };
        if rc != 0 {
            return Ok(read_now as usize);
        }
        let err = unsafe { GetLastError() };
        if err != ERROR_IO_PENDING {
            return Err(map_client_pipe_err(err));
        }
        Ok(self.wait_io(&ov)? as usize)
    }
}

impl Write for TimedPipe {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn ResetEvent(h_event: *mut std::ffi::c_void) -> i32;
            fn WriteFile(
                h_file: *mut std::ffi::c_void,
                lp_buffer: *const u8,
                n_number_of_bytes_to_write: u32,
                lp_number_of_bytes_written: *mut u32,
                lp_overlapped: *mut ClientOverlapped,
            ) -> i32;
            fn GetLastError() -> u32;
        }
        const ERROR_IO_PENDING: u32 = 997;

        let to_write = u32::try_from(buf.len()).unwrap_or(u32::MAX);
        unsafe {
            let _ = ResetEvent(self.io_event);
        }
        let mut ov = ClientOverlapped {
            h_event: self.io_event,
            ..Default::default()
        };
        let mut written_now = 0u32;
        let rc = unsafe { WriteFile(self.pipe, buf.as_ptr(), to_write, &mut written_now, &mut ov) };
        if rc != 0 {
            return Ok(written_now as usize);
        }
        let err = unsafe { GetLastError() };
        if err != ERROR_IO_PENDING {
            return Err(map_client_pipe_err(err));
        }
        Ok(self.wait_io(&ov)? as usize)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn open_pipe_with_retry(pipe_name: &str) -> Result<TimedPipe, ClientError> {
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn WaitNamedPipeW(lp_named_pipe_name: *const u16, n_time_out: u32) -> i32;
        fn CreateFileW(
            lp_file_name: *const u16,
            dw_desired_access: u32,
            dw_share_mode: u32,
            lp_security_attributes: *const std::ffi::c_void,
            dw_creation_disposition: u32,
            dw_flags_and_attributes: u32,
            h_template_file: *mut std::ffi::c_void,
        ) -> *mut std::ffi::c_void;
        fn CreateEventW(
            lp_event_attributes: *const std::ffi::c_void,
            b_manual_reset: i32,
            b_initial_state: i32,
            lp_name: *const u16,
        ) -> *mut std::ffi::c_void;
        fn CloseHandle(h_object: *mut std::ffi::c_void) -> i32;
        fn GetLastError() -> u32;
    }

    const GENERIC_READ: u32 = 0x8000_0000;
    const GENERIC_WRITE: u32 = 0x4000_0000;
    const OPEN_EXISTING: u32 = 3;
    const FILE_FLAG_OVERLAPPED: u32 = 0x4000_0000;
    const INVALID_HANDLE: *mut std::ffi::c_void = (-1isize) as *mut std::ffi::c_void;
    const ERROR_PIPE_BUSY: u32 = 231;

    let wide: Vec<u16> = OsStr::new(pipe_name)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    for attempt in 0..8 {
        let handle = unsafe {
            CreateFileW(
                wide.as_ptr(),
                GENERIC_READ | GENERIC_WRITE,
                0,
                null(),
                OPEN_EXISTING,
                FILE_FLAG_OVERLAPPED,
                null_mut(),
            )
        };
        if handle != INVALID_HANDLE && !handle.is_null() {
            let ev = unsafe { CreateEventW(null(), 1, 0, null()) };
            if ev.is_null() {
                unsafe {
                    let _ = CloseHandle(handle);
                }
                return Err(ClientError::Disconnected);
            }
            return Ok(TimedPipe {
                pipe: handle,
                io_event: ev,
                timeout_ms: CLIENT_IO_TIMEOUT_MS,
            });
        }
        let err = unsafe { GetLastError() };
        if err == ERROR_PIPE_BUSY && attempt < 7 {
            let waited = unsafe { WaitNamedPipeW(wide.as_ptr(), 300) };
            if waited == 0 {
                thread::sleep(Duration::from_millis(20));
            }
            continue;
        }
        return Err(ClientError::Io(io::Error::from_raw_os_error(err as i32)));
    }
    Err(ClientError::Disconnected)
}

fn map_reply_expect<T>(
    reply: Reply,
    extract: impl FnOnce(Reply) -> Option<T>,
) -> Result<T, ClientError> {
    match reply {
        Reply::Error { code } => Err(ClientError::Wire(code)),
        other => extract(other).ok_or(ClientError::UnexpectedReply),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn map_reply_expect_maps_errors_and_mismatches() {
        let err = map_reply_expect(
            Reply::Error {
                code: WireErrorCode::Busy,
            },
            |_| Some(()),
        );
        assert!(matches!(err, Err(ClientError::Wire(WireErrorCode::Busy))));

        let mismatch = map_reply_expect(Reply::Pong, |r| match r {
            Reply::ClipsPage { items } => Some(items),
            _ => None,
        });
        assert!(matches!(mismatch, Err(ClientError::UnexpectedReply)));
    }

    #[test]
    fn connect_with_retry_handles_fast_path_cold_boot_and_fatal_error() {
        const TEST_DELAYS: &[u64] = &[25, 40, 60, 100, 125];
        // 1. Daemon already running: connects immediately without spawning or sleeping.
        let mut spawned = 0;
        let mut slept = Vec::new();
        let (ok, did_spawn) = connect_with_retry_fn(
            TEST_DELAYS,
            || Ok::<_, i32>(42),
            |e| *e == 2,
            || {
                spawned += 1;
                true
            },
            |ms| slept.push(ms),
        );
        assert_eq!(ok, Some(42));
        assert!(!did_spawn);
        assert_eq!(spawned, 0);
        assert!(slept.is_empty());

        // 2. Cold boot: missing pipe spawns once and succeeds on attempt 4.
        let mut attempts = 0;
        let mut spawned = 0;
        let mut slept = Vec::new();
        let (ok, did_spawn) = connect_with_retry_fn(
            TEST_DELAYS,
            || {
                attempts += 1;
                if attempts < 4 { Err(2) } else { Ok(7) }
            },
            |e| *e == 2,
            || {
                spawned += 1;
                true
            },
            |ms| slept.push(ms),
        );
        assert_eq!(ok, Some(7));
        assert!(did_spawn);
        assert_eq!(spawned, 1);
        assert_eq!(slept, vec![25, 40, 60]);

        // 3. Non-retryable error aborts without spawning.
        let mut spawned = 0;
        let (err, did_spawn) = connect_with_retry_fn(
            TEST_DELAYS,
            || Err::<i32, _>(99),
            |e| *e == 2,
            || {
                spawned += 1;
                true
            },
            |_| {},
        );
        assert_eq!(err, None);
        assert!(!did_spawn);
        assert_eq!(spawned, 0);

        // 4. Exhaustion reports did_spawn=true so UI can continue polling asynchronously.
        let mut slept = Vec::new();
        let (none, did_spawn) = connect_with_retry_fn(
            TEST_DELAYS,
            || Err::<i32, _>(2),
            |e| *e == 2,
            || true,
            |ms| slept.push(ms),
        );
        assert_eq!(none, None);
        assert!(did_spawn);
        assert_eq!(slept, TEST_DELAYS);
    }

    #[test]
    fn is_missing_pipe_error_matches_only_error_file_not_found() {
        assert!(is_missing_pipe_error(&ClientError::Io(
            io::Error::from_raw_os_error(2)
        )));
        assert!(!is_missing_pipe_error(&ClientError::Io(
            io::Error::from_raw_os_error(5)
        )));
        assert!(!is_missing_pipe_error(&ClientError::ProtocolMismatch));
    }

    #[test]
    fn is_retryable_reconnect_error_retries_transient_but_stops_on_mismatch() {
        assert!(is_retryable_reconnect_error(&ClientError::Io(
            io::Error::from_raw_os_error(2)
        )));
        assert!(is_retryable_reconnect_error(&ClientError::Io(
            io::Error::from_raw_os_error(231)
        )));
        assert!(is_retryable_reconnect_error(&ClientError::Io(
            io::Error::new(io::ErrorKind::BrokenPipe, "pipe closed")
        )));
        assert!(!is_retryable_reconnect_error(
            &ClientError::ProtocolMismatch
        ));
        assert!(!is_retryable_reconnect_error(&ClientError::Wire(
            clipvaz_protocol::WireErrorCode::Busy
        )));
    }
}
