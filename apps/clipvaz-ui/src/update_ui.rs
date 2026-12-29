//! Single UI-side owner of GitHub Releases `UpdatePhase` classification, display copy,
//! poll notices, `ClientError` formatting, and Settings action dispatch.
//!
//! Keeps `clipvaz-protocol` pure DTOs while eliminating duplicated phase logic across
//! `popup.rs`, `popup_menus.rs`, and `subview_ui.rs`.

use clipvaz_protocol::{UpdateInstallKind, UpdatePhase, UpdateStatusDto};

use crate::ipc_client::{ClientError, DaemonClient};
use crate::popup_state::PopupState;

/// Default GitHub Releases page opened when no specific release URL is cached.
pub(crate) const DEFAULT_RELEASES_URL: &str = "https://github.com/clipvaz/clipvaz-win/releases";

/// Returns `true` while a background update check, download, or checksum verification is active.
pub(crate) fn is_update_active(phase: UpdatePhase) -> bool {
    matches!(
        phase,
        UpdatePhase::Checking | UpdatePhase::Downloading | UpdatePhase::Verifying
    )
}

/// Precomputed Settings row presentation for `Software Update`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct UpdateRowDisplay {
    pub subtitle: String,
    pub pill_label: &'static str,
    pub pill_width_dip: i32,
    pub destructive: bool,
}

/// Formats `Software Update` row copy, action pill, width, and tone for all `UpdatePhase` states.
pub(crate) fn format_update_row(status: &UpdateStatusDto) -> UpdateRowDisplay {
    let install_lbl = match status.install_kind {
        UpdateInstallKind::Msi => "Installer",
        UpdateInstallKind::Portable => "Portable",
    };
    let (subtitle, pill_label, pill_width_dip, destructive) = match status.phase {
        UpdatePhase::Idle => (
            format!(
                "v{} · {install_lbl} · Check GitHub Releases",
                status.current_version
            ),
            "Check Now",
            78,
            false,
        ),
        UpdatePhase::Checking => (
            format!("v{} · Checking GitHub Releases…", status.current_version),
            "Cancel",
            64,
            false,
        ),
        UpdatePhase::UpToDate => (
            format!("v{} · You are up to date", status.current_version),
            "Check Now",
            78,
            false,
        ),
        UpdatePhase::Available => {
            let size_lbl = if status.total_bytes > 0 {
                format!(
                    " · {}",
                    clipvaz_core::file_list::format_file_size(status.total_bytes)
                )
            } else {
                String::new()
            };
            (
                format!(
                    "{} available ({install_lbl}{size_lbl} · unsigned, SHA-256 verified)",
                    status.latest_version.as_deref().unwrap_or("New version")
                ),
                "Download",
                78,
                false,
            )
        }
        UpdatePhase::Downloading => {
            let dl = clipvaz_core::file_list::format_file_size(status.downloaded_bytes);
            let txt = if status.total_bytes > 0 {
                let pct = ((status.downloaded_bytes.saturating_mul(100))
                    / status.total_bytes.max(1))
                .min(100);
                let tot = clipvaz_core::file_list::format_file_size(status.total_bytes);
                format!("Downloading… {pct}% ({dl} / {tot})")
            } else {
                format!("Downloading… {dl}")
            };
            (txt, "Cancel", 64, false)
        }
        UpdatePhase::Verifying => (
            "Verifying SHA-256 checksum…".to_owned(),
            "Cancel",
            64,
            false,
        ),
        UpdatePhase::ReadyToInstall => (
            format!(
                "{} ready (unsigned, SHA-256 verified)",
                status.latest_version.as_deref().unwrap_or("Update")
            ),
            "Restart & Install",
            112,
            false,
        ),
        UpdatePhase::Applying => (
            "Installing update and restarting…".to_owned(),
            "Restarting…",
            86,
            false,
        ),
        UpdatePhase::Cancelled => (
            status
                .error_message
                .clone()
                .unwrap_or_else(|| format!("Update cancelled · v{}", status.current_version)),
            "Check Now",
            78,
            false,
        ),
        UpdatePhase::Failed => (
            status
                .error_message
                .clone()
                .unwrap_or_else(|| "Update failed — check connection".to_owned()),
            "Retry",
            60,
            true,
        ),
    };
    UpdateRowDisplay {
        subtitle,
        pill_label,
        pill_width_dip,
        destructive,
    }
}

/// Formats the `Check Automatically` row subtitle including relative last-check age.
pub(crate) fn format_last_checked_subtitle(last_check_ms: i64, now_ms: i64) -> String {
    if last_check_ms <= 0 {
        return "Daily GitHub check · Never checked".to_owned();
    }
    let ago = PopupState::format_relative_age(last_check_ms, now_ms);
    format!("Daily GitHub check · Last checked {ago}")
}

/// Returns the toast notice to display when polling observes a terminal update transition.
pub(crate) fn format_poll_notice(status: &UpdateStatusDto) -> Option<String> {
    match status.phase {
        UpdatePhase::UpToDate => Some(format!("You are up to date (v{})", status.current_version)),
        UpdatePhase::Available => Some(format!(
            "Update {} available — click Download in Settings",
            status.latest_version.as_deref().unwrap_or("new")
        )),
        UpdatePhase::ReadyToInstall => Some(format!(
            "Update {} ready — click Restart & Install",
            status.latest_version.as_deref().unwrap_or("")
        )),
        UpdatePhase::Cancelled => status
            .error_message
            .clone()
            .or_else(|| Some("Update cancelled".to_owned())),
        UpdatePhase::Failed => status
            .error_message
            .clone()
            .or_else(|| Some("Update failed — check connection".to_owned())),
        _ => None,
    }
}

/// Formats IPC client failures without silently dropping error context.
pub(crate) fn format_client_error(action: &str, err: &ClientError) -> String {
    match err {
        ClientError::Wire(code) => format!("{action} failed ({code:?})"),
        ClientError::ProtocolMismatch => {
            format!("{action} failed (protocol mismatch — restart)")
        }
        ClientError::Disconnected => format!("Daemon unavailable — cannot {action}"),
        ClientError::UnexpectedReply | ClientError::Io(_) => {
            format!("{action} failed — connection error")
        }
    }
}

/// Side effect requested of `popup.rs` after executing an update action.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum UpdateActionEffect {
    None,
    StartPoll,
    StopPoll,
    CloseForApply,
}

/// Dispatches the primary `Software Update` button click based on the current phase.
pub(crate) fn dispatch_update_action(
    client: Option<&mut DaemonClient>,
    status: &mut UpdateStatusDto,
) -> (UpdateActionEffect, Option<String>) {
    let Some(client) = client else {
        return (
            UpdateActionEffect::None,
            Some("Daemon unavailable — cannot manage updates".to_owned()),
        );
    };
    match status.phase {
        UpdatePhase::Checking | UpdatePhase::Downloading | UpdatePhase::Verifying => {
            match client.cancel_update() {
                Ok(next) => {
                    *status = next;
                    (
                        UpdateActionEffect::StopPoll,
                        Some("Update cancelled".to_owned()),
                    )
                }
                Err(err) => (
                    UpdateActionEffect::None,
                    Some(format_client_error("cancel update", &err)),
                ),
            }
        }
        UpdatePhase::Available => match client.start_update_download() {
            Ok(next) => {
                let active = is_update_active(next.phase);
                let msg = if active {
                    Some("Downloading verified update…".to_owned())
                } else {
                    next.error_message.clone()
                };
                *status = next;
                (
                    if active {
                        UpdateActionEffect::StartPoll
                    } else {
                        UpdateActionEffect::None
                    },
                    msg,
                )
            }
            Err(err) => (
                UpdateActionEffect::None,
                Some(format_client_error("download update", &err)),
            ),
        },
        UpdatePhase::ReadyToInstall => match client.apply_staged_update() {
            Ok(next) if next.phase == UpdatePhase::Applying => {
                *status = next;
                (UpdateActionEffect::CloseForApply, None)
            }
            Ok(next) => {
                *status = next;
                (
                    UpdateActionEffect::None,
                    Some("Update is not ready to install yet".to_owned()),
                )
            }
            Err(err) => (
                UpdateActionEffect::None,
                Some(format_client_error("launch updater", &err)),
            ),
        },
        UpdatePhase::Applying => (UpdateActionEffect::None, None),
        _ => match client.check_for_updates() {
            Ok(next) => {
                let active = is_update_active(next.phase);
                let msg = if active {
                    Some("Checking GitHub Releases…".to_owned())
                } else {
                    next.error_message.clone()
                };
                *status = next;
                (
                    if active {
                        UpdateActionEffect::StartPoll
                    } else {
                        UpdateActionEffect::None
                    },
                    msg,
                )
            }
            Err(err) => (
                UpdateActionEffect::None,
                Some(format_client_error("check for updates", &err)),
            ),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn status_with(phase: UpdatePhase) -> UpdateStatusDto {
        UpdateStatusDto {
            phase,
            current_version: "0.1.2".to_owned(),
            latest_version: Some("v0.1.3".to_owned()),
            release_url: Some(
                "https://github.com/clipvaz/clipvaz-win/releases/tag/v0.1.3".to_owned(),
            ),
            install_kind: UpdateInstallKind::Portable,
            auto_check_enabled: false,
            last_check_ms: 0,
            downloaded_bytes: 512 * 1024,
            total_bytes: 1024 * 1024,
            error_code: None,
            error_message: None,
        }
    }

    #[test]
    fn active_predicate_covers_only_in_flight_phases() {
        assert!(is_update_active(UpdatePhase::Checking));
        assert!(is_update_active(UpdatePhase::Downloading));
        assert!(is_update_active(UpdatePhase::Verifying));
        assert!(!is_update_active(UpdatePhase::Idle));
        assert!(!is_update_active(UpdatePhase::Available));
        assert!(!is_update_active(UpdatePhase::ReadyToInstall));
        assert!(!is_update_active(UpdatePhase::Applying));
        assert!(!is_update_active(UpdatePhase::Cancelled));
        assert!(!is_update_active(UpdatePhase::Failed));
    }

    #[test]
    fn format_row_and_notices_stay_consistent_across_phases() {
        let avail = format_update_row(&status_with(UpdatePhase::Available));
        assert_eq!(avail.pill_label, "Download");
        assert!(avail.subtitle.contains("unsigned, SHA-256 verified"));
        assert!(avail.subtitle.contains("1.0 MB") || avail.subtitle.contains("1024"));

        let dl = format_update_row(&status_with(UpdatePhase::Downloading));
        assert_eq!(dl.pill_label, "Cancel");
        assert!(dl.subtitle.contains("50%"));

        let mut cancelled = status_with(UpdatePhase::Cancelled);
        assert_eq!(
            format_poll_notice(&cancelled).as_deref(),
            Some("Update cancelled")
        );
        cancelled.error_message =
            Some("Cancelling previous operation — try again shortly".to_owned());
        assert_eq!(
            format_poll_notice(&cancelled).as_deref(),
            Some("Cancelling previous operation — try again shortly")
        );
        assert!(
            format_update_row(&cancelled)
                .subtitle
                .contains("Cancelling")
        );

        let failed = format_update_row(&status_with(UpdatePhase::Failed));
        assert!(failed.destructive);
        assert_eq!(failed.pill_label, "Retry");
    }

    #[test]
    fn last_checked_and_client_error_formatting() {
        assert_eq!(
            format_last_checked_subtitle(0, 1_000_000),
            "Daily GitHub check · Never checked"
        );
        assert_eq!(
            format_last_checked_subtitle(1_000_000, 1_030_000),
            "Daily GitHub check · Last checked just now"
        );
        assert_eq!(
            format_last_checked_subtitle(1, 120_001),
            "Daily GitHub check · Last checked 2m ago"
        );
        assert_eq!(
            format_last_checked_subtitle(1, 3 * 3_600_000 + 1),
            "Daily GitHub check · Last checked 3h ago"
        );
        assert!(
            format_client_error("check for updates", &ClientError::ProtocolMismatch)
                .contains("protocol mismatch")
        );
    }
}
