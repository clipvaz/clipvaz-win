#![cfg_attr(windows, windows_subsystem = "windows")]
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
mod os_artifacts;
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
mod tray;
#[cfg(windows)]
mod update_check;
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
        no_tray: bool,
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
    let mut no_tray = false;

    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "--check" => mode_check = true,
            "--stop" => mode_stop = true,
            "--no-tray" => no_tray = true,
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
            no_tray,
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

fn attach_parent_console_for_cli() {
    #[cfg(windows)]
    {
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn AttachConsole(dw_process_id: u32) -> i32;
            fn GetStdHandle(n_std_handle: u32) -> *mut std::ffi::c_void;
        }
        const ATTACH_PARENT_PROCESS: u32 = u32::MAX;
        const STD_OUTPUT_HANDLE: u32 = (-11i32) as u32;
        const INVALID_HANDLE: *mut std::ffi::c_void = (-1isize) as *mut std::ffi::c_void;
        let out = unsafe { GetStdHandle(STD_OUTPUT_HANDLE) };
        if out.is_null() || out == INVALID_HANDLE {
            unsafe {
                let _ = AttachConsole(ATTACH_PARENT_PROCESS);
            }
        }
    }
}

fn print_out_safe(line: &str) {
    use std::io::Write;
    let _ = writeln!(std::io::stdout(), "{line}");
}

fn print_err_safe(line: &str) {
    use std::io::Write;
    let _ = writeln!(std::io::stderr(), "{line}");
}

fn main() -> ExitCode {
    let cmd = parse_command(std::env::args().skip(1));
    match cmd {
        Command::Invalid(msg) => {
            attach_parent_console_for_cli();
            print_err_safe(&format!("clipvaz-daemon: {msg}"));
            ExitCode::from(1)
        }
        Command::Check => {
            attach_parent_console_for_cli();
            let revision = Revision::default();
            let capture = CaptureState::default();
            print_out_safe(&format!(
                "clipvaz-daemon ok protocol=v{PROTOCOL_VERSION} revision={} capture={capture:?}",
                revision.0
            ));
            ExitCode::SUCCESS
        }
        #[cfg(windows)]
        Command::Stop { instance_key } => {
            attach_parent_console_for_cli();
            match instance::InstanceGuard::signal_stop(&instance_key) {
                Ok(()) => ExitCode::SUCCESS,
                Err(err) => {
                    print_err_safe(&format!("clipvaz-daemon: stop failed: {err:?}"));
                    ExitCode::from(1)
                }
            }
        }
        #[cfg(windows)]
        Command::Run {
            db_path,
            instance_key,
            no_tray,
        } => {
            // Match `clipvaz-ui`'s PerMonitorV2 DPI awareness so tray `GetCursorPos` /
            // `NOTIFYICON_VERSION_4` coordinates are real physical pixels instead of
            // 96-DPI virtualized offsets on 125%+ displays.
            unsafe {
                use windows_sys::Win32::UI::HiDpi::{
                    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext,
                };
                let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
            }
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
                    state.set_stop_event(guard.stop_event());
                    if !no_tray && !state.get_autostart_initialized() {
                        match autostart::set_autostart(true) {
                            Ok(_) => state.set_autostart_initialized(),
                            Err(err) => {
                                eprintln!(
                                    "clipvaz-daemon: default autostart registration failed: win32 error {err}"
                                );
                            }
                        }
                    }
                    capture::set_instance_key(&instance_key);
                    capture::set_allow_win_v_hook(!no_tray);
                    state.updater.set_instance_key(&instance_key);
                    state.updater.init_on_startup();
                    if !no_tray {
                        state.updater.start_auto_check_thread(
                            std::sync::Arc::clone(&state.store),
                            guard.stop_event(),
                        );
                    }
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
                    let tray_svc = if no_tray {
                        None
                    } else {
                        match tray::TrayService::start(
                            std::sync::Arc::clone(&state),
                            instance_key.clone(),
                        ) {
                            Ok(svc) => Some(svc),
                            Err(err) => {
                                eprintln!("clipvaz-daemon: tray unavailable: win32 error {err}");
                                None
                            }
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
                        "clipvaz-daemon started protocol=v{PROTOCOL_VERSION} instance={} capture={initial_capture} tray={}",
                        state.instance_id,
                        tray_svc.is_some()
                    );
                    let result = ipc::serve(&pipe_name, guard.stop_event(), &state);
                    let summary = capture_svc.counters.snapshot_summary();
                    drop(tray_svc);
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
                "e2e_1".to_owned(),
                "--no-tray".to_owned(),
            ]),
            Command::Run {
                db_path: Some(_),
                ref instance_key,
                no_tray: true,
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
