//! Pure, zero-dependency Windows `CF_HDROP` (`DROPFILES`) parser, builder, and
//! preview formatter for Explorer file/folder clipboard clips (`FR-03`).

/// Maximum number of file paths accepted from a single `CF_HDROP` payload.
pub const MAX_FILE_LIST_PATHS: usize = 256;
/// Maximum total UTF-8 byte budget for a stored file list body.
pub const MAX_FILE_LIST_BYTES: usize = 64 * 1024;
/// Standard Win32 `DROPFILES` header size in bytes (5 x `u32`).
pub const DROPFILES_HEADER_BYTES: usize = 20;

/// Typed errors when parsing untrusted `CF_HDROP` byte buffers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DropFilesError {
    TruncatedHeader,
    InvalidOffset,
    Empty,
    LimitExceeded,
}

/// Parses a raw Win32 `DROPFILES` (`CF_HDROP`) buffer into bounded UTF-8 file paths.
/// Supports both Unicode (`fWide != 0`, standard on Windows NT/10/11) and ANSI fallback.
pub fn parse_dropfiles(bytes: &[u8]) -> Result<Vec<String>, DropFilesError> {
    if bytes.len() < DROPFILES_HEADER_BYTES {
        return Err(DropFilesError::TruncatedHeader);
    }
    let p_files = u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) as usize;
    let f_wide = u32::from_le_bytes([bytes[16], bytes[17], bytes[18], bytes[19]]) != 0;
    if p_files < DROPFILES_HEADER_BYTES || p_files >= bytes.len() {
        return Err(DropFilesError::InvalidOffset);
    }

    let payload = &bytes[p_files..];
    let mut paths = Vec::new();
    let mut total_bytes = 0usize;

    if f_wide {
        let mut cursor = 0usize;
        while cursor + 1 < payload.len() {
            let mut units = Vec::new();
            while cursor + 1 < payload.len() {
                let u = u16::from_le_bytes([payload[cursor], payload[cursor + 1]]);
                cursor += 2;
                if u == 0 {
                    break;
                }
                units.push(u);
            }
            if units.is_empty() {
                break;
            }
            if paths.len() >= MAX_FILE_LIST_PATHS {
                return Err(DropFilesError::LimitExceeded);
            }
            let path = String::from_utf16_lossy(&units);
            total_bytes = total_bytes.saturating_add(path.len() + 1);
            if total_bytes > MAX_FILE_LIST_BYTES {
                return Err(DropFilesError::LimitExceeded);
            }
            paths.push(path);
        }
    } else {
        for segment in payload.split(|&b| b == 0) {
            if segment.is_empty() {
                break;
            }
            if paths.len() >= MAX_FILE_LIST_PATHS {
                return Err(DropFilesError::LimitExceeded);
            }
            let path = String::from_utf8_lossy(segment).into_owned();
            total_bytes = total_bytes.saturating_add(path.len() + 1);
            if total_bytes > MAX_FILE_LIST_BYTES {
                return Err(DropFilesError::LimitExceeded);
            }
            paths.push(path);
        }
    }

    if paths.is_empty() {
        return Err(DropFilesError::Empty);
    }
    Ok(paths)
}

/// Builds a valid Unicode Win32 `DROPFILES` (`CF_HDROP`) buffer from newline-separated paths.
pub fn build_dropfiles_wide(paths: &[&str]) -> Result<Vec<u8>, DropFilesError> {
    if paths.is_empty() {
        return Err(DropFilesError::Empty);
    }
    if paths.len() > MAX_FILE_LIST_PATHS {
        return Err(DropFilesError::LimitExceeded);
    }

    let mut out = Vec::with_capacity(DROPFILES_HEADER_BYTES + 128);
    out.extend_from_slice(&(DROPFILES_HEADER_BYTES as u32).to_le_bytes()); // pFiles
    out.extend_from_slice(&0i32.to_le_bytes()); // pt.x
    out.extend_from_slice(&0i32.to_le_bytes()); // pt.y
    out.extend_from_slice(&0u32.to_le_bytes()); // fNC
    out.extend_from_slice(&1u32.to_le_bytes()); // fWide = TRUE

    let mut count = 0usize;
    for raw in paths {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        for unit in trimmed.encode_utf16() {
            out.extend_from_slice(&unit.to_le_bytes());
        }
        out.extend_from_slice(&0u16.to_le_bytes()); // null terminator per path
        count += 1;
    }
    if count == 0 {
        return Err(DropFilesError::Empty);
    }
    out.extend_from_slice(&0u16.to_le_bytes()); // final double-null terminator
    Ok(out)
}

/// Maximum UTF-8 bytes read for inline text/code file previews (8 KiB).
pub const MAX_FILE_SNIPPET_BYTES: usize = 8 * 1024;

/// Semantic preview category for an Explorer file path (`CF_HDROP`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FilePreviewCategory {
    Image,
    TextCode,
    SensitiveBlocked,
    Document,
    Archive,
    Font,
    Audio,
    Video,
    Model3D,
    Database,
    Executable,
    Other,
}

/// Returns `true` for UNC network paths (`\\server\share` or `//server/share`) which must
/// never block hover previews on unreachable network shares.
pub fn is_unc_network_path(path: &str) -> bool {
    let trimmed = path.trim();
    trimmed.starts_with(r"\\") || trimmed.starts_with("//")
}

/// Returns a detailed, human-readable file type badge for a file path (`Audio File`,
/// `Markdown File`, `HTML File`, `PDF File`, `Code File`, etc.).
pub fn classify_file_badge(path: &str) -> &'static str {
    let primary = path.split(" (+").next().unwrap_or(path).trim();
    if classify_file_path(primary) == FilePreviewCategory::SensitiveBlocked {
        return "Sensitive File";
    }
    let basename = primary
        .rsplit(['\\', '/'])
        .find(|seg| !seg.is_empty())
        .unwrap_or(primary)
        .to_ascii_lowercase();
    let ext = basename.rsplit_once('.').map(|(_, e)| e).unwrap_or("");
    match ext {
        "html" | "htm" => "HTML File",
        "md" | "markdown" => "Markdown File",
        "json" => "JSON File",
        "yaml" | "yml" => "YAML File",
        "toml" => "TOML File",
        "xml" => "XML File",
        "csv" => "CSV File",
        "tsv" => "TSV File",
        "svg" => "SVG File",
        "pdf" => "PDF File",
        "doc" | "docx" | "odt" | "rtf" => "Word File",
        "xls" | "xlsx" => "Excel File",
        "ppt" | "pptx" => "PowerPoint File",
        "psd" => "PSD File",
        "gif" => "GIF Image",
        "png" | "jpg" | "jpeg" | "bmp" | "ico" | "tif" | "tiff" | "webp" | "heic" | "avif" => {
            "Image File"
        }
        "mp3" | "wav" | "flac" | "ogg" | "m4a" | "aac" | "opus" => "Audio File",
        "mp4" | "mkv" | "mov" | "avi" | "webm" => "Video File",
        "ttf" | "otf" => "Font File",
        "stl" | "obj" | "glb" | "gltf" | "fbx" => "3D Model",
        "zip" | "7z" | "rar" | "tar" | "gz" | "bz2" | "xz" => "Archive File",
        "epub" => "EPUB Book",
        "ipynb" => "Jupyter Notebook",
        "db" | "sqlite" | "sqlite3" => "SQLite DB",
        "rs" | "ts" | "tsx" | "js" | "jsx" | "mjs" | "cjs" | "py" | "go" | "java" | "c" | "cpp"
        | "cc" | "h" | "hpp" | "cs" | "css" | "scss" | "sql" | "sh" | "ps1" | "bat" | "cmd" => {
            "Code File"
        }
        "txt" | "log" | "ini" | "cfg" | "conf" => "Text File",
        "exe" | "msi" | "dll" => "App File",
        _ => "File",
    }
}

/// Returns `true` when the file extension can contain multi-frame animation (`.gif`, `.webp`).
pub fn is_animated_image_path(path: &str) -> bool {
    let lower = path.trim().to_ascii_lowercase();
    lower.ends_with(".gif") || lower.ends_with(".webp")
}

/// Classifies a file path by filename/extension for safe previewing.
/// Strips multi-file preview suffixes (` (+N more)`) and blocks known secret/credential filenames
/// (`.env`, `.pem`, `.key`, `id_rsa`, etc.) before reading.
pub fn classify_file_path(path: &str) -> FilePreviewCategory {
    let primary = path.split(" (+").next().unwrap_or(path).trim();
    let basename = primary
        .rsplit(['\\', '/'])
        .find(|seg| !seg.is_empty())
        .unwrap_or(primary)
        .to_ascii_lowercase();

    if basename == ".env"
        || basename.starts_with(".env.")
        || basename == "id_rsa"
        || basename == "id_ed25519"
        || basename == "id_ecdsa"
        || basename == "credentials.json"
        || basename.starts_with("secrets.")
    {
        return FilePreviewCategory::SensitiveBlocked;
    }

    let ext = basename.rsplit_once('.').map(|(_, e)| e).unwrap_or("");
    match ext {
        "pem" | "key" | "pfx" | "p12" | "kdbx" | "jks" | "ppk" => {
            FilePreviewCategory::SensitiveBlocked
        }
        "png" | "jpg" | "jpeg" | "bmp" | "gif" | "ico" | "tif" | "tiff" | "webp" | "heic"
        | "avif" => FilePreviewCategory::Image,
        "txt" | "md" | "markdown" | "json" | "ipynb" | "toml" | "yaml" | "yml" | "csv" | "tsv"
        | "rs" | "ts" | "tsx" | "js" | "jsx" | "mjs" | "cjs" | "py" | "go" | "java" | "c"
        | "cpp" | "cc" | "h" | "hpp" | "cs" | "html" | "htm" | "css" | "scss" | "xml" | "sql"
        | "log" | "ini" | "cfg" | "conf" | "sh" | "ps1" | "bat" | "cmd" | "svg" => {
            FilePreviewCategory::TextCode
        }
        "pdf" | "doc" | "docx" | "xls" | "xlsx" | "ppt" | "pptx" | "odt" | "rtf" | "psd" => {
            FilePreviewCategory::Document
        }
        "zip" | "epub" | "7z" | "rar" | "tar" | "gz" | "bz2" | "xz" => FilePreviewCategory::Archive,
        "ttf" | "otf" => FilePreviewCategory::Font,
        "mp3" | "wav" | "flac" | "ogg" | "m4a" | "aac" | "opus" => FilePreviewCategory::Audio,
        "mp4" | "mkv" | "mov" | "avi" | "webm" => FilePreviewCategory::Video,
        "stl" | "obj" | "glb" | "gltf" | "fbx" => FilePreviewCategory::Model3D,
        "db" | "sqlite" | "sqlite3" => FilePreviewCategory::Database,
        "exe" | "msi" | "dll" => FilePreviewCategory::Executable,
        _ => FilePreviewCategory::Other,
    }
}

/// Formats a byte count into a compact human-readable file size string.
pub fn format_file_size(bytes: u64) -> String {
    const KB: u64 = 1024;
    const MB: u64 = 1024 * KB;
    const GB: u64 = 1024 * MB;
    if bytes >= GB {
        let tenths = (bytes * 10) / GB;
        format!("{}.{} GB", tenths / 10, tenths % 10)
    } else if bytes >= MB {
        let tenths = (bytes * 10) / MB;
        format!("{}.{} MB", tenths / 10, tenths % 10)
    } else if bytes >= KB {
        format!("{} KB", bytes / KB)
    } else {
        format!("{bytes} B")
    }
}

/// Formats a compact, scannable preview label for a `FileList` clip row.
pub fn format_file_list_preview(paths: &[String]) -> String {
    let Some(first) = paths.first() else {
        return "0 files".to_owned();
    };
    let basename = first
        .rsplit(['\\', '/'])
        .find(|seg| !seg.is_empty())
        .unwrap_or(first.as_str());
    if paths.len() == 1 {
        basename.to_owned()
    } else {
        format!("{basename} (+{} more)", paths.len() - 1)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dropfiles_wide_roundtrips_and_formats_preview() {
        let input = [
            r"C:\Users\demo\Pictures\screenshot.png",
            r"C:\Users\demo\Documents\spec.pdf",
            r"C:\Users\demo\Desktop\notes.txt",
        ];
        let buf = build_dropfiles_wide(&input).expect("build dropfiles");
        let parsed = parse_dropfiles(&buf).expect("parse dropfiles");
        assert_eq!(parsed.len(), 3);
        assert_eq!(parsed[0], input[0]);
        assert_eq!(parsed[2], input[2]);
        assert_eq!(
            format_file_list_preview(&parsed),
            "screenshot.png (+2 more)"
        );
        assert_eq!(format_file_list_preview(&parsed[..1]), "screenshot.png");
    }

    #[test]
    fn dropfiles_rejects_malformed_and_oversized_inputs() {
        assert_eq!(
            parse_dropfiles(&[0u8; 10]),
            Err(DropFilesError::TruncatedHeader)
        );

        let mut bad_off = vec![0u8; 24];
        bad_off[0..4].copy_from_slice(&8u32.to_le_bytes());
        assert_eq!(
            parse_dropfiles(&bad_off),
            Err(DropFilesError::InvalidOffset)
        );

        let many: Vec<String> = (0..=MAX_FILE_LIST_PATHS)
            .map(|i| format!(r"C:\tmp\file_{i}.txt"))
            .collect();
        let refs: Vec<&str> = many.iter().map(String::as_str).collect();
        assert_eq!(
            build_dropfiles_wide(&refs),
            Err(DropFilesError::LimitExceeded)
        );
    }

    #[test]
    fn file_classifier_identifies_images_code_and_blocks_sensitive_files() {
        assert_eq!(
            classify_file_path(r"C:\Pictures\shot.PNG"),
            FilePreviewCategory::Image
        );
        assert_eq!(
            classify_file_path(r"E:\code\main.rs"),
            FilePreviewCategory::TextCode
        );
        assert_eq!(
            classify_file_path(r"C:\docs\report.pdf"),
            FilePreviewCategory::Document
        );
        assert_eq!(
            classify_file_path(r"C:\fonts\Inter.ttf"),
            FilePreviewCategory::Font
        );
        assert_eq!(
            classify_file_path(r"C:\music\track.mp3"),
            FilePreviewCategory::Audio
        );
        assert_eq!(
            classify_file_path(r"C:\videos\demo.mp4"),
            FilePreviewCategory::Video
        );
        assert_eq!(
            classify_file_path(r"C:\models\cube.glb"),
            FilePreviewCategory::Model3D
        );
        assert!(is_unc_network_path(r"\\fileserver\share\video.mp4"));
        assert!(!is_unc_network_path(r"C:\Users\me\video.mp4"));
        assert!(is_animated_image_path(r"C:\Pictures\cat.GIF"));
        assert!(!is_animated_image_path(r"C:\Pictures\shot.png"));
        assert_eq!(classify_file_badge(r"C:\music\beat.mp3"), "Audio File");
        assert_eq!(classify_file_badge(r"C:\docs\readme.md"), "Markdown File");
        assert_eq!(classify_file_badge(r"C:\web\index.html"), "HTML File");
        assert_eq!(classify_file_badge(r"C:\docs\spec.pdf"), "PDF File");
        assert_eq!(classify_file_badge(r"C:\models\ship.glb"), "3D Model");
        assert_eq!(classify_file_badge(r"C:\fonts\Inter.ttf"), "Font File");
        assert_eq!(
            classify_file_path(r"C:\app\.env"),
            FilePreviewCategory::SensitiveBlocked
        );
        assert_eq!(
            classify_file_path(r"C:\app\.env.production"),
            FilePreviewCategory::SensitiveBlocked
        );
        assert_eq!(
            classify_file_path(r"C:\certs\server.key"),
            FilePreviewCategory::SensitiveBlocked
        );
        assert_eq!(
            classify_file_path(r"C:\Users\u\.ssh\id_rsa"),
            FilePreviewCategory::SensitiveBlocked
        );
        assert_eq!(format_file_size(512), "512 B");
        assert_eq!(format_file_size(2048), "2 KB");
        assert_eq!(format_file_size(2 * 1024 * 1024 + 512 * 1024), "2.5 MB");
    }

    #[test]
    fn file_classifier_strips_multi_file_preview_suffix() {
        assert_eq!(
            classify_file_path("screenshot.png (+2 more)"),
            FilePreviewCategory::Image
        );
        assert_eq!(
            classify_file_path("spec.pdf (+1 more)"),
            FilePreviewCategory::Document
        );
        assert_eq!(
            classify_file_path(".env (+3 more)"),
            FilePreviewCategory::SensitiveBlocked
        );
        assert_eq!(
            classify_file_path("archive.zip (+4 more)"),
            FilePreviewCategory::Archive
        );
    }
}
