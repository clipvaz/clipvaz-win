//! Shared bounded child-process runner for `clipvaz-daemon`.
//! Always sets `CREATE_NO_WINDOW`, nulls stdin/stderr, enforces wall-clock deadline and
//! optional cancellation, caps stdout reads, and guarantees `kill()` + `wait()` cleanup.

use std::io::Read;
use std::os::windows::process::CommandExt;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

pub(crate) const CREATE_NO_WINDOW: u32 = 0x0800_0000;

const MAX_STDERR_TAIL_BYTES: usize = 4 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum SubprocessError {
    SpawnFailed,
    TimedOut,
    Cancelled,
    ExitFailed(Option<i32>, String),
    Io,
}

/// Runs `cmd` synchronously with window suppression, optional cooperative cancel,
/// strict wall-clock timeout, bounded stdout capture (`0` = discard stdout), and bounded stderr tail.
pub(crate) fn run_bounded(
    cmd: &mut Command,
    timeout: Duration,
    cancel: Option<&dyn Fn() -> bool>,
    max_stdout_bytes: usize,
) -> Result<Vec<u8>, SubprocessError> {
    cmd.creation_flags(CREATE_NO_WINDOW)
        .stdin(Stdio::null())
        .stderr(Stdio::piped())
        .stdout(if max_stdout_bytes > 0 {
            Stdio::piped()
        } else {
            Stdio::null()
        });

    let mut child = cmd.spawn().map_err(|_| SubprocessError::SpawnFailed)?;
    let reader = child.stdout.take().map(|mut stdout| {
        std::thread::spawn(move || {
            let mut buf = Vec::new();
            let _ = stdout
                .by_ref()
                .take(max_stdout_bytes as u64)
                .read_to_end(&mut buf);
            buf
        })
    });
    let stderr_reader = child.stderr.take().map(|mut stderr| {
        std::thread::spawn(move || {
            let mut buf = Vec::new();
            let _ = stderr
                .by_ref()
                .take(MAX_STDERR_TAIL_BYTES as u64)
                .read_to_end(&mut buf);
            String::from_utf8_lossy(&buf)
                .lines()
                .map(str::trim)
                .rfind(|l| !l.is_empty())
                .unwrap_or("")
                .chars()
                .take(180)
                .collect::<String>()
        })
    });

    let deadline = Instant::now() + timeout;
    let outcome = loop {
        if cancel.is_some_and(|c| c()) {
            let _ = child.kill();
            let _ = child.wait();
            break Err(SubprocessError::Cancelled);
        }
        match child.try_wait() {
            Ok(Some(status)) if status.success() => break Ok(()),
            Ok(Some(status)) => {
                let tail = stderr_reader
                    .and_then(|h| h.join().ok())
                    .unwrap_or_default();
                break Err(SubprocessError::ExitFailed(status.code(), tail));
            }
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    break Err(SubprocessError::TimedOut);
                }
                std::thread::sleep(Duration::from_millis(25));
            }
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                break Err(SubprocessError::Io);
            }
        }
    };

    // Detach stdout reader on timeout/cancel/io so a surviving grandchild cannot block return (`M2`).
    outcome?;
    let bytes = match reader {
        Some(handle) => handle.join().map_err(|_| SubprocessError::Io)?,
        None => Vec::new(),
    };
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn captures_bounded_stdout_and_honors_cancel() {
        let mut ok_cmd = Command::new("cmd.exe");
        ok_cmd.args(["/C", "echo hello"]);
        let out = run_bounded(&mut ok_cmd, Duration::from_secs(5), None, 64).expect("echo ok");
        assert!(String::from_utf8_lossy(&out).contains("hello"));

        let mut cancel_cmd = Command::new("cmd.exe");
        cancel_cmd.args(["/C", "ping -n 5 127.0.0.1 >nul"]);
        let err = run_bounded(&mut cancel_cmd, Duration::from_secs(5), Some(&|| true), 0);
        assert_eq!(err, Err(SubprocessError::Cancelled));
    }
}
