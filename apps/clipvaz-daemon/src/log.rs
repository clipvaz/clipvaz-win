//! Zero-PII rotating diagnostic logger (`2 MB` max per file, 1 backup `.old`).
//!
//! Strictly accepts static event codes and numeric error metadata only.
//! Never pass clipboard contents, OCR text, passwords, tokens, or full user paths.

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

/// Maximum active log file size before rotating to `.old`.
pub const MAX_LOG_BYTES: u64 = 2 * 1024 * 1024;

/// Appends one zero-PII structured error/event line to `log_path`, rotating when over `max_bytes`.
pub fn append_event(log_path: &Path, event_code: &str, detail_code: u32) {
    append_event_capped(log_path, event_code, detail_code, MAX_LOG_BYTES);
}

pub fn append_event_capped(log_path: &Path, event_code: &str, detail_code: u32, max_bytes: u64) {
    let safe_code: String = event_code
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
        .take(48)
        .collect();
    if safe_code.is_empty() {
        return;
    }
    static LOG_LOCK: std::sync::OnceLock<std::sync::Mutex<()>> = std::sync::OnceLock::new();
    let _guard = LOG_LOCK
        .get_or_init(|| std::sync::Mutex::new(()))
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    if let Some(parent) = log_path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    if fs::metadata(log_path).is_ok_and(|m| m.len() >= max_bytes) {
        let old_path = rotated_path(log_path);
        let _ = fs::remove_file(&old_path);
        let _ = fs::rename(log_path, &old_path);
    }
    let ts_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis();
    let line = format!("{ts_ms} event={safe_code} code={detail_code}\n");
    if let Ok(mut file) = OpenOptions::new().create(true).append(true).open(log_path) {
        let _ = file.write_all(line.as_bytes());
    }
}

fn rotated_path(log_path: &Path) -> PathBuf {
    let mut name = log_path.as_os_str().to_os_string();
    name.push(".old");
    PathBuf::from(name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rotates_at_cap_and_strips_unsafe_characters() {
        let dir = std::env::temp_dir().join(format!("clipvaz-log-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let log = dir.join("daemon.log");

        for i in 0..8u32 {
            append_event_capped(&log, "capture_retry secret/token password=123", i, 64);
        }
        let active = fs::read_to_string(&log).unwrap_or_default();
        let old = fs::read_to_string(rotated_path(&log)).unwrap_or_default();
        assert!(!active.is_empty());
        assert!(!old.is_empty());
        assert!(!active.contains(' ') || active.contains("event="));
        assert!(!active.contains('/') && !old.contains('/'));
        assert!(!active.contains('=') || active.matches('=').count().is_multiple_of(2));
        let _ = fs::remove_dir_all(&dir);
    }
}
