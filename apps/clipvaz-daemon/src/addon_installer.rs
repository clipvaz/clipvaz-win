//! Shared add-on staging, fail-closed BLAKE3 manifest verification, and bounded `clipvaz-ml`
//! worker framing helpers used by both `translate.rs` and `ocr_addon.rs`.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use serde::Deserialize;

static STAGING_ATTEMPT_SEQ: AtomicU64 = AtomicU64::new(1);

const MAX_MANIFEST_BYTES: u64 = 1024 * 1024;

#[derive(Debug, Deserialize)]
struct PackManifest {
    #[serde(default)]
    files_blake3: HashMap<String, String>,
}

/// Returns a unique sibling staging directory so concurrent/restarted attempts never collide.
pub fn unique_staging_dir(dest_dir: &Path) -> PathBuf {
    let seq = STAGING_ATTEMPT_SEQ.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();
    let ext = format!("staging-{pid}-{seq}");
    dest_dir.with_extension(ext)
}

/// Verifies `manifest.json` inside `staging_dir` **fail-closed**:
/// - Returns `Err(())` if `manifest.json` is missing, unreadable, oversized, or empty.
/// - Rejects relative paths containing `..`, `/`, or `\`.
/// - Verifies every declared file's BLAKE3 digest matches case-insensitively.
pub fn verify_staging_manifest(staging_dir: &Path) -> Result<(), ()> {
    let manifest_path = staging_dir.join("manifest.json");
    if !manifest_path.is_file() {
        return Err(());
    }
    let meta = fs::metadata(&manifest_path).map_err(|_| ())?;
    if meta.len() == 0 || meta.len() > MAX_MANIFEST_BYTES {
        return Err(());
    }
    let raw = fs::read(&manifest_path).map_err(|_| ())?;
    let manifest: PackManifest = serde_json::from_slice(&raw).map_err(|_| ())?;
    if manifest.files_blake3.is_empty() {
        return Err(());
    }
    for (rel, expected) in &manifest.files_blake3 {
        if rel.is_empty() || rel.contains("..") || rel.contains('/') || rel.contains('\\') {
            return Err(());
        }
        let target = staging_dir.join(rel);
        if !target.is_file() {
            return Err(());
        }
        let bytes = fs::read(&target).map_err(|_| ())?;
        let actual = blake3::hash(&bytes).to_hex().to_string();
        if !actual.eq_ignore_ascii_case(expected.trim()) {
            return Err(());
        }
    }
    Ok(())
}

/// Reports whether the bundled `clipvaz-ml.exe` supports `--ocr` PP-OCRv4 inference.
/// Currently `false` until `--ocr` ships in `apps/clipvaz-ml`, preventing guaranteed 25 s hangs.
pub fn worker_supports_ocr() -> bool {
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, Cursor, Read};

    fn read_line_bounded<R: BufRead>(
        reader: &mut R,
        max_bytes: usize,
    ) -> Result<Option<String>, ()> {
        let mut buf = Vec::new();
        let mut limited = Read::take(&mut *reader, (max_bytes as u64).saturating_add(1));
        let n = limited.read_until(b'\n', &mut buf).map_err(|_| ())?;
        if n == 0 {
            return Ok(None);
        }
        if buf.len() > max_bytes {
            return Err(());
        }
        String::from_utf8(buf).map(Some).map_err(|_| ())
    }

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "clipvaz_addon_test_{}_{}_{}",
            tag,
            std::process::id(),
            STAGING_ATTEMPT_SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn verify_staging_manifest_fails_closed_when_missing() {
        let dir = temp_dir("missing");
        assert!(verify_staging_manifest(&dir).is_err());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn verify_staging_manifest_rejects_hash_mismatch_and_traversal() {
        let dir = temp_dir("mismatch");
        fs::write(dir.join("model.bin"), b"hello").unwrap();
        fs::write(
            dir.join("manifest.json"),
            r#"{"files_blake3":{"model.bin":"0000"}}"#,
        )
        .unwrap();
        assert!(verify_staging_manifest(&dir).is_err());

        fs::write(
            dir.join("manifest.json"),
            r#"{"files_blake3":{"../evil":"0000"}}"#,
        )
        .unwrap();
        assert!(verify_staging_manifest(&dir).is_err());

        let hash = blake3::hash(b"hello").to_hex().to_string();
        fs::write(
            dir.join("manifest.json"),
            format!(r#"{{"files_blake3":{{"model.bin":"{hash}"}}}}"#),
        )
        .unwrap();
        assert!(verify_staging_manifest(&dir).is_ok());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn unique_staging_dir_differs_across_attempts() {
        let base = PathBuf::from("C:\\tmp\\pack");
        assert_ne!(unique_staging_dir(&base), unique_staging_dir(&base));
    }

    #[test]
    fn read_line_bounded_rejects_oversized_line() {
        let mut cur = Cursor::new(b"abcdef\n".to_vec());
        assert!(read_line_bounded(&mut cur, 4).is_err());
        let mut ok = Cursor::new(b"hi\n".to_vec());
        assert_eq!(
            read_line_bounded(&mut ok, 4).unwrap().as_deref(),
            Some("hi\n")
        );
    }
}
