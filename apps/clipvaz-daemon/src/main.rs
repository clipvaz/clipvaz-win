//! `clipvaz-daemon` composition root.
//! Owns capture, application use cases, single-instance lifecycle, IPC, and persistence.
//! Must stay alive if `clipvaz-ui` exits or crashes.

#[cfg(windows)]
mod addon_installer;
#[cfg(windows)]
mod admission;
#[cfg(windows)]
mod autostart;
#[cfg(windows)]
mod backup;
#[cfg(windows)]
mod capture;
#[cfg(windows)]
mod capture_policy;
#[cfg(windows)]
mod convert;
#[cfg(windows)]
mod crypto;
#[cfg(windows)]
mod egress;
#[cfg(windows)]
mod ffmpeg_addon;
#[cfg(windows)]
mod image_codec;
#[cfg(windows)]
mod instance;
#[cfg(windows)]
mod ipc;
#[cfg(windows)]
mod ipc_addons;
#[cfg(windows)]
mod ipc_backup;
#[cfg(windows)]
mod ipc_convert;
#[cfg(windows)]
mod ipc_history;
#[cfg(windows)]
mod ipc_lan;
#[cfg(windows)]
mod ipc_workspace;
#[cfg(windows)]
mod lan_share;
#[cfg(windows)]
mod log;
#[cfg(windows)]
mod ocr_addon;
#[cfg(windows)]
mod paste;
#[cfg(windows)]
mod pdf_compress;
#[cfg(windows)]
mod sensitive_ram;
#[cfg(windows)]
mod shell_thumb;
#[cfg(windows)]
mod storage;
#[cfg(windows)]
mod storage_backup;
#[cfg(windows)]
mod storage_media;
#[cfg(windows)]
mod storage_schema;
#[cfg(windows)]
mod subprocess;
#[cfg(windows)]
mod translate;
#[cfg(windows)]
mod win_clipboard;
#[cfg(windows)]
mod workspace_store;

use std::path::PathBuf;
use std::process::ExitCode;

use clipvaz_core::{CaptureState, Revision};
use clipvaz_protocol::{PROTOCOL_VERSION, pipe_name_for_session};

const DEFAULT_INSTANCE: &str = "v1";

enum Command {
    Run {
        db_path: Option<PathBuf>,
        instance_key: String,
    },
    Check,
    Stop {
        instance_key: String,
    },
    Invalid(String),
}

fn parse_command(args: impl IntoIterator<Item = String>) -> Command {
    let mut iter = args.into_iter();
    let mut db_path: Option<PathBuf> = None;
    let mut instance_key = DEFAULT_INSTANCE.to_owned();
    let mut mode_check = false;
    let mut mode_stop = false;

    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "--check" => mode_check = true,
            "--stop" => mode_stop = true,
            "--db" => {
                let Some(path) = iter.next() else {
                    return Command::Invalid("missing path after --db".to_owned());
                };
                db_path = Some(PathBuf::from(path));
            }
            "--instance" => {
                let Some(key) = iter.next() else {
                    return Command::Invalid("missing key after --instance".to_owned());
                };
                instance_key = key;
            }
            other => return Command::Invalid(format!("unknown argument: {other}")),
        }
    }

    if mode_check && (mode_stop || db_path.is_some()) {
        return Command::Invalid("conflicting flags with --check".to_owned());
    }
    if mode_check {
        Command::Check
    } else if mode_stop {
        Command::Stop { instance_key }
    } else {
        Command::Run {
            db_path,
            instance_key,
        }
    }
}

#[cfg(windows)]
fn default_db_path() -> Result<PathBuf, String> {
    // Portable Mode: if `portable` or `clipvaz.portable` exists next to the executable,
    // store DB, media, and keys in `<exe_dir>/data/` for effortless USB/folder portability.
    if let Ok(exe) = std::env::current_exe()
        && let Some(dir) = exe.parent()
        && (dir.join("portable").exists() || dir.join("clipvaz.portable").exists())
    {
        return Ok(dir.join("data").join("history.db"));
    }
    let local_app_data = std::env::var_os("LOCALAPPDATA")
        .ok_or_else(|| "LOCALAPPDATA environment variable not set".to_owned())?;
    Ok(PathBuf::from(local_app_data)
        .join("Clipvaz")
        .join("history.db"))
}

fn main() -> ExitCode {
    let cmd = parse_command(std::env::args().skip(1));
    match cmd {
        Command::Invalid(msg) => {
            eprintln!("clipvaz-daemon: {msg}");
            ExitCode::from(1)
        }
        Command::Check => {
            let revision = Revision::default();
            let capture = CaptureState::default();
            println!(
                "clipvaz-daemon ok protocol=v{PROTOCOL_VERSION} revision={} capture={capture:?}",
                revision.0
            );
            ExitCode::SUCCESS
        }
        #[cfg(windows)]
        Command::Stop { instance_key } => match instance::InstanceGuard::signal_stop(&instance_key)
        {
            Ok(()) => ExitCode::SUCCESS,
            Err(err) => {
                eprintln!("clipvaz-daemon: stop failed: {err:?}");
                ExitCode::from(1)
            }
        },
        #[cfg(windows)]
        Command::Run {
            db_path,
            instance_key,
        } => {
            let Ok(pipe_name) = pipe_name_for_session(&instance_key) else {
                eprintln!("clipvaz-daemon: invalid pipe name");
                return ExitCode::from(1);
            };
            let db_path = match db_path.map(Ok).unwrap_or_else(default_db_path) {
                Ok(p) => p,
                Err(msg) => {
                    eprintln!("clipvaz-daemon: {msg}");
                    return ExitCode::from(1);
                }
            };
            if let Some(parent) = db_path.parent()
                && !parent.as_os_str().is_empty()
                && let Err(err) = std::fs::create_dir_all(parent)
            {
                eprintln!("clipvaz-daemon: failed to create data dir: {err}");
                return ExitCode::from(1);
            }
            match instance::InstanceGuard::acquire(&instance_key) {
                Ok(guard) => {
                    let (store, recovered_backup) =
                        match storage::Store::open_with_recovery(&db_path) {
                            Ok(res) => res,
                            Err(err) => {
                                eprintln!("clipvaz-daemon: storage failed: {err}");
                                return ExitCode::from(1);
                            }
                        };
                    if let Some(bak) = recovered_backup {
                        eprintln!(
                            "clipvaz-daemon: recovered from confirmed db corruption (backup={})",
                            bak.display()
                        );
                    }
                    let state = std::sync::Arc::new(ipc::DaemonState::new(store));
                    let capture_svc =
                        match capture::CaptureService::start(std::sync::Arc::clone(&state)) {
                            Ok(svc) => svc,
                            Err(err) => {
                                eprintln!(
                                    "clipvaz-daemon: capture listener failed: win32 error {err}"
                                );
                                return ExitCode::from(1);
                            }
                        };
                    let initial_capture = if state
                        .capture_enabled
                        .load(std::sync::atomic::Ordering::Acquire)
                    {
                        "Active"
                    } else {
                        "Disabled"
                    };
                    eprintln!(
                        "clipvaz-daemon started protocol=v{PROTOCOL_VERSION} instance={} capture={initial_capture}",
                        state.instance_id
                    );
                    let result = ipc::serve(&pipe_name, guard.stop_event(), &state);
                    let summary = capture_svc.counters.snapshot_summary();
                    capture_svc.stop();
                    match result {
                        Ok(()) => {
                            eprintln!("clipvaz-daemon stopped {summary}");
                            ExitCode::SUCCESS
                        }
                        Err(err) => {
                            eprintln!("clipvaz-daemon: ipc failed: {err} {summary}");
                            ExitCode::from(1)
                        }
                    }
                }
                Err(instance::InstanceError::AlreadyRunning) => {
                    eprintln!("clipvaz-daemon: already running");
                    ExitCode::from(2)
                }
                Err(err) => {
                    eprintln!("clipvaz-daemon: startup failed: {err:?}");
                    ExitCode::from(1)
                }
            }
        }
        #[cfg(not(windows))]
        Command::Stop | Command::Run { .. } => {
            eprintln!("clipvaz-daemon: Windows 11 x64 is the only supported runtime target");
            ExitCode::from(1)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_command_handles_valid_and_invalid_args() {
        assert!(matches!(
            parse_command(Vec::<String>::new()),
            Command::Run { db_path: None, .. }
        ));
        assert!(matches!(
            parse_command([
                "--db".to_owned(),
                "test.db".to_owned(),
                "--instance".to_owned(),
                "e2e_1".to_owned()
            ]),
            Command::Run {
                db_path: Some(_),
                ref instance_key
            } if instance_key == "e2e_1"
        ));
        assert!(matches!(
            parse_command(["--db".to_owned()]),
            Command::Invalid(_)
        ));
        assert!(matches!(
            parse_command(["--check".to_owned()]),
            Command::Check
        ));
        assert!(matches!(
            parse_command(["--stop".to_owned()]),
            Command::Stop { .. }
        ));
        assert!(matches!(
            parse_command(["--nope".to_owned()]),
            Command::Invalid(_)
        ));
    }
}
