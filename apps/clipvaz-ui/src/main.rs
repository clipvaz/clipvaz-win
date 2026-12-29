#![cfg_attr(windows, windows_subsystem = "windows")]
//! `clipvaz-ui` presentation composition root.
//! Communicates with `clipvaz-daemon` exclusively through `clipvaz-protocol`.
//! Never opens storage directly and never terminates the daemon on UI exit.

#[cfg(windows)]
mod ai_client;
#[cfg(windows)]
mod anchor;
#[cfg(windows)]
mod app_icons;
mod convert_cards;
#[cfg(windows)]
mod fluent_menu;
mod ipc_client;
#[cfg(windows)]
mod link_preview;
#[cfg(windows)]
mod media_preview;
#[cfg(windows)]
mod ole_drag;
#[cfg(windows)]
mod popup;
#[cfg(windows)]
mod popup_chrome;
#[cfg(windows)]
mod popup_layout;
#[cfg(windows)]
mod popup_menus;
#[cfg(windows)]
mod popup_paint;
mod popup_state;
mod preview_cards;
mod preview_dock;
mod preview_inspectors;
mod preview_model;
mod preview_popover;
mod preview_shell;
mod preview_toolbar;
#[cfg(windows)]
mod render;
#[cfg(windows)]
mod render_3d;
#[cfg(windows)]
mod rich_edit;
#[cfg(windows)]
mod screen_share;
#[cfg(windows)]
mod screen_tools;
#[cfg(windows)]
mod selection_bar;
#[cfg(windows)]
mod sticker;
#[cfg(windows)]
mod subview_ui;
#[cfg(windows)]
mod tray_menu;
mod ui_prefs;
#[cfg(windows)]
mod update_ui;
#[cfg(windows)]
mod view_router;
#[cfg(windows)]
mod win_clipboard;

use std::process::ExitCode;

use clipvaz_protocol::PROTOCOL_VERSION;

const DEFAULT_INSTANCE: &str = "v1";
const DEFAULT_PAGE_LIMIT: u32 = 20;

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
    let raw_args: Vec<String> = std::env::args().skip(1).collect();
    let mut instance_key = DEFAULT_INSTANCE.to_owned();
    let mut args = Vec::with_capacity(raw_args.len());
    let mut i = 0;
    while i < raw_args.len() {
        if raw_args[i] == "--instance" {
            let Some(key) = raw_args.get(i + 1) else {
                attach_parent_console_for_cli();
                print_err_safe("clipvaz-ui: missing key after --instance");
                return ExitCode::from(1);
            };
            instance_key = key.clone();
            i += 2;
        } else {
            args.push(raw_args[i].clone());
            i += 1;
        }
    }

    match args.first().map(String::as_str) {
        Some("--check") if args.len() == 1 => {
            attach_parent_console_for_cli();
            print_out_safe(&format!("clipvaz-ui ok protocol=v{PROTOCOL_VERSION}"));
            ExitCode::SUCCESS
        }
        Some("--status") if args.len() == 1 => run_connected(&instance_key, |client| {
            let snap = client.get_snapshot()?;
            println!(
                "clipvaz-ui connected protocol=v{PROTOCOL_VERSION} instance={} revision={} capture={:?} active_paste={}",
                snap.daemon_instance_id,
                snap.revision,
                snap.capture,
                snap.active_paste.is_some()
            );
            Ok(())
        }),
        Some("--list") if args.len() == 1 => run_connected(&instance_key, |client| {
            let (rev, items) = client.list_clips(DEFAULT_PAGE_LIMIT)?;
            println!("revision={rev} count={}", items.len());
            for item in items {
                println!(
                    "id={} kind={:?} pinned={} uses={}",
                    item.id, item.kind, item.pinned, item.use_count
                );
            }
            Ok(())
        }),
        Some("--search") if args.len() == 2 => {
            let query = &args[1];
            run_connected(&instance_key, |client| {
                let (rev, items) =
                    client.search_clips(query, false, None, None, DEFAULT_PAGE_LIMIT)?;
                println!("revision={rev} count={}", items.len());
                for item in items {
                    println!(
                        "id={} kind={:?} pinned={} uses={}",
                        item.id, item.kind, item.pinned, item.use_count
                    );
                }
                Ok(())
            })
        }
        Some("--enable-capture") if args.len() == 1 => run_connected(&instance_key, |client| {
            let rev = client.set_capture(true)?;
            println!("capture=Active revision={rev}");
            Ok(())
        }),
        Some("--disable-capture") if args.len() == 1 => run_connected(&instance_key, |client| {
            let rev = client.set_capture(false)?;
            println!("capture=Disabled revision={rev}");
            Ok(())
        }),
        Some("--clear-history") if args.len() == 1 => run_connected(&instance_key, |client| {
            let (rev, clips, pinned) = client.get_clear_impact()?;
            let next_rev = client.clear_history(rev)?;
            println!(
                "cleared clips={clips} pinned={pinned} revision={next_rev} (logical deletion only)"
            );
            Ok(())
        }),
        Some("--repair-fts") if args.len() == 1 => run_connected(&instance_key, |client| {
            let rev = client.repair_fts()?;
            println!("fts_rebuilt=true revision={rev}");
            Ok(())
        }),
        #[cfg(windows)]
        Some("--sticker") if args.len() == 2 => {
            match sticker::run_sticker_from_file(std::path::Path::new(&args[1]), false) {
                Ok(()) => ExitCode::SUCCESS,
                Err(msg) => {
                    eprintln!("clipvaz-ui: sticker failed: {msg}");
                    ExitCode::from(1)
                }
            }
        }
        #[cfg(windows)]
        Some("--note") if args.len() == 2 => {
            match sticker::run_sticker_from_file(std::path::Path::new(&args[1]), true) {
                Ok(()) => ExitCode::SUCCESS,
                Err(msg) => {
                    eprintln!("clipvaz-ui: floating note failed: {msg}");
                    ExitCode::from(1)
                }
            }
        }
        #[cfg(windows)]
        Some("--live-crop") if args.len() == 6 => {
            let (Ok(target), Ok(l), Ok(t), Ok(r), Ok(b)) = (
                args[1].parse::<usize>(),
                args[2].parse::<i32>(),
                args[3].parse::<i32>(),
                args[4].parse::<i32>(),
                args[5].parse::<i32>(),
            ) else {
                attach_parent_console_for_cli();
                eprintln!("clipvaz-ui: invalid live-crop arguments");
                return ExitCode::from(1);
            };
            match sticker::run_live_crop_sticker(target, l, t, r, b) {
                Ok(()) => ExitCode::SUCCESS,
                Err(msg) => {
                    attach_parent_console_for_cli();
                    print_err_safe(&format!("clipvaz-ui: live-crop failed: {msg}"));
                    ExitCode::from(1)
                }
            }
        }
        #[cfg(windows)]
        Some("--tray-menu") if args.len() == 3 => {
            let (Ok(x), Ok(y)) = (args[1].parse::<i32>(), args[2].parse::<i32>()) else {
                attach_parent_console_for_cli();
                print_err_safe("clipvaz-ui: invalid tray menu coordinates");
                return ExitCode::from(1);
            };
            match tray_menu::run_tray_menu_standalone(&instance_key, x, y) {
                Ok(()) => ExitCode::SUCCESS,
                Err(msg) => {
                    print_err_safe(&format!("clipvaz-ui: tray menu failed: {msg}"));
                    ExitCode::from(1)
                }
            }
        }
        #[cfg(windows)]
        Some("--open-settings") if args.len() == 1 => {
            match popup::run_popup_mode(false, &instance_key, popup::PopupLaunchMode::Settings) {
                Ok(_) => ExitCode::SUCCESS,
                Err(msg) => {
                    eprintln!("clipvaz-ui: popup failed: {msg}");
                    ExitCode::from(1)
                }
            }
        }
        #[cfg(windows)]
        Some("--fix-shortcut") if args.len() == 1 => {
            match popup::run_popup_mode(false, &instance_key, popup::PopupLaunchMode::FixShortcut) {
                Ok(_) => ExitCode::SUCCESS,
                Err(msg) => {
                    print_err_safe(&format!("clipvaz-ui: popup failed: {msg}"));
                    ExitCode::from(1)
                }
            }
        }
        #[cfg(windows)]
        Some("--show-paste-status") if args.len() == 1 => {
            match popup::run_popup_mode(false, &instance_key, popup::PopupLaunchMode::PasteStatus) {
                Ok(_) => ExitCode::SUCCESS,
                Err(msg) => {
                    eprintln!("clipvaz-ui: popup failed: {msg}");
                    ExitCode::from(1)
                }
            }
        }
        #[cfg(windows)]
        Some("--privacy-blur") if args.len() == 1 => {
            match popup::run_popup_mode(false, &instance_key, popup::PopupLaunchMode::PrivacyBlur) {
                Ok(_) => ExitCode::SUCCESS,
                Err(msg) => {
                    print_err_safe(&format!("clipvaz-ui: popup failed: {msg}"));
                    ExitCode::from(1)
                }
            }
        }
        #[cfg(windows)]
        Some("--popup-smoke") if args.len() == 1 => {
            attach_parent_console_for_cli();
            match popup::run_popup(true, &instance_key) {
                Ok((acrylic, count)) => {
                    print_out_safe(&format!(
                        "clipvaz-ui popup ok acrylic={acrylic} count={count}"
                    ));
                    ExitCode::SUCCESS
                }
                Err(msg) => {
                    print_err_safe(&format!("clipvaz-ui: popup failed: {msg}"));
                    ExitCode::from(1)
                }
            }
        }
        #[cfg(windows)]
        None => match popup::run_popup(false, &instance_key) {
            Ok(_) => ExitCode::SUCCESS,
            Err(msg) => {
                eprintln!("clipvaz-ui: popup failed: {msg}");
                ExitCode::from(1)
            }
        },
        #[cfg(windows)]
        Some("--popup") if args.len() == 1 => match popup::run_popup(false, &instance_key) {
            Ok(_) => ExitCode::SUCCESS,
            Err(msg) => {
                eprintln!("clipvaz-ui: popup failed: {msg}");
                ExitCode::from(1)
            }
        },
        #[cfg(not(windows))]
        None | Some("--popup") | Some("--popup-smoke") => {
            eprintln!("clipvaz-ui: Windows 11 x64 is the only supported runtime target");
            ExitCode::from(1)
        }
        Some(other) => {
            attach_parent_console_for_cli();
            print_err_safe(&format!("clipvaz-ui: invalid arguments near '{other}'"));
            ExitCode::from(1)
        }
    }
}

fn run_connected(
    instance_key: &str,
    action: impl FnOnce(&mut ipc_client::DaemonClient) -> Result<(), ipc_client::ClientError>,
) -> ExitCode {
    attach_parent_console_for_cli();
    let mut client = match ipc_client::DaemonClient::connect(instance_key) {
        Ok(c) => c,
        Err(err) => {
            eprintln!("clipvaz-ui: daemon unavailable: {err}");
            return ExitCode::from(1);
        }
    };
    match action(&mut client) {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("clipvaz-ui: request failed: {err}");
            ExitCode::from(1)
        }
    }
}
