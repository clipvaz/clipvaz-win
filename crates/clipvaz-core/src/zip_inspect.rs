//! Pure, zero-dependency ZIP End-of-Central-Directory (EOCD) & Central Directory inspector.
//! Reads only a bounded tail slice (`<= 64 KiB`) — never decompresses any entry and is
//! immune to zip bombs (`RMP-02`).

use crate::file_list::format_file_size;

/// Maximum bytes read from the end of a `.zip` file to locate EOCD + Central Directory.
pub const MAX_ZIP_TAIL_BYTES: usize = 64 * 1024;
/// Maximum number of entries displayed in a hover preview.
pub const MAX_ZIP_PREVIEW_ENTRIES: usize = 24;

const EOCD_SIG: u32 = 0x0605_4b50;
const CD_SIG: u32 = 0x0201_4b50;

/// Single file/folder entry extracted from a ZIP Central Directory header.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ZipEntrySummary {
    pub name: String,
    pub compressed_size: u64,
    pub uncompressed_size: u64,
    pub is_dir: bool,
    pub is_encrypted: bool,
    pub modified_dos: Option<String>,
}

/// Maximum size permitted when extracting an uncompressed (`method = 0`) embedded thumbnail.
pub const MAX_STORED_THUMB_BYTES: usize = 512 * 1024;

/// Returns `true` for ZIP-based archive, package, document, and design container extensions.
pub fn is_zip_container_ext(lower_path: &str) -> bool {
    const EXTS: &[&str] = &[
        ".zip", ".epub", ".cbz", ".jar", ".nupkg", ".whl", ".egg", ".pyz", ".vsix", ".xpi", ".apk",
        ".docx", ".xlsx", ".pptx", ".odt", ".ods", ".odp", ".kra", ".xmind", ".sketch", ".fig",
        ".xd",
    ];
    EXTS.iter().any(|ext| lower_path.ends_with(ext))
}

/// Converts MS-DOS time/date fields from a ZIP Central Directory header into `YYYY-MM-DD HH:MM`.
pub fn format_dos_datetime(dos_time: u16, dos_date: u16) -> Option<String> {
    if dos_date == 0 {
        return None;
    }
    let year = 1980 + u32::from((dos_date >> 9) & 0x7F);
    let month = u32::from((dos_date >> 5) & 0x0F);
    let day = u32::from(dos_date & 0x1F);
    if !crate::context_tools::is_valid_calendar_date(year as i32, month, day) {
        return None;
    }
    let hour = u32::from((dos_time >> 11) & 0x1F);
    let minute = u32::from((dos_time >> 5) & 0x3F);
    if hour > 23 || minute > 59 {
        return None;
    }
    Some(format!(
        "{year:04}-{month:02}-{day:02} {hour:02}:{minute:02}"
    ))
}

/// Extracts the first matching **uncompressed** (`method = 0`) entry within
/// `MAX_STORED_THUMB_BYTES`. Falls back to Central Directory offsets when a local header sets
/// the Data Descriptor flag (`0x0008`) with zeroed sizes.
pub fn extract_zip_stored_entry(bytes: &[u8], targets: &[&str]) -> Option<Vec<u8>> {
    const LFH_SIG: u32 = 0x0403_4b50;
    let mut pos = 0usize;
    let mut entries_checked = 0usize;
    while pos + 30 <= bytes.len() && entries_checked < 256 {
        if read_u32_le(bytes, pos) != Some(LFH_SIG) {
            break;
        }
        entries_checked += 1;
        let gp_flags = read_u16_le(bytes, pos + 6)?;
        if (gp_flags & 0x0008) != 0 {
            // Data Descriptor mode: local comp_size may be 0; consult Central Directory instead.
            return extract_zip_stored_entry_via_cd(bytes, targets);
        }
        let method = read_u16_le(bytes, pos + 8)?;
        let comp_size = read_u32_le(bytes, pos + 18)? as usize;
        let uncomp_size = read_u32_le(bytes, pos + 22)? as usize;
        let name_len = read_u16_le(bytes, pos + 26)? as usize;
        let extra_len = read_u16_le(bytes, pos + 28)? as usize;
        let name_start = pos.checked_add(30)?;
        let data_start = name_start.checked_add(name_len)?.checked_add(extra_len)?;
        let data_end = data_start.checked_add(comp_size)?;
        if data_end > bytes.len() {
            break;
        }
        let name = String::from_utf8_lossy(&bytes[name_start..name_start + name_len]);
        if method == 0
            && comp_size == uncomp_size
            && comp_size > 0
            && comp_size <= MAX_STORED_THUMB_BYTES
            && targets.iter().any(|t| name.eq_ignore_ascii_case(t))
        {
            return Some(bytes[data_start..data_end].to_vec());
        }
        pos = data_end;
    }
    extract_zip_stored_entry_via_cd(bytes, targets)
}

fn extract_zip_stored_entry_via_cd(bytes: &[u8], targets: &[&str]) -> Option<Vec<u8>> {
    const LFH_SIG: u32 = 0x0403_4b50;
    if bytes.len() < 22 {
        return None;
    }
    let tail_start = bytes.len().saturating_sub(MAX_ZIP_TAIL_BYTES);
    let tail = &bytes[tail_start..];
    let max_back = tail.len().saturating_sub(22);
    let mut eocd_pos = None;
    for i in (0..=max_back).rev() {
        if read_u32_le(tail, i) == Some(EOCD_SIG) {
            let comment_len = read_u16_le(tail, i + 20)? as usize;
            if i + 22 + comment_len == tail.len() {
                eocd_pos = Some(tail_start + i);
                break;
            }
        }
    }
    let eocd = eocd_pos?;
    let total = read_u16_le(bytes, eocd + 10)? as usize;
    let cd_size = read_u32_le(bytes, eocd + 12)? as usize;
    let cd_off = read_u32_le(bytes, eocd + 16)? as usize;
    let cd_end = cd_off.checked_add(cd_size)?;
    if total == 0 || cd_end > eocd {
        return None;
    }
    let mut pos = cd_off;
    for _ in 0..total.min(4096) {
        if pos + 46 > cd_end || read_u32_le(bytes, pos) != Some(CD_SIG) {
            break;
        }
        let method = read_u16_le(bytes, pos + 10)?;
        let comp = read_u32_le(bytes, pos + 20)? as usize;
        let uncomp = read_u32_le(bytes, pos + 24)? as usize;
        let name_len = read_u16_le(bytes, pos + 28)? as usize;
        let extra_len = read_u16_le(bytes, pos + 30)? as usize;
        let comment_len = read_u16_le(bytes, pos + 32)? as usize;
        let lfh_off = read_u32_le(bytes, pos + 42)? as usize;
        let name_start = pos + 46;
        let next = name_start
            .checked_add(name_len)?
            .checked_add(extra_len)?
            .checked_add(comment_len)?;
        if next > cd_end {
            break;
        }
        let name = String::from_utf8_lossy(&bytes[name_start..name_start + name_len]);
        if method == 0
            && comp == uncomp
            && comp > 0
            && comp <= MAX_STORED_THUMB_BYTES
            && targets.iter().any(|t| name.eq_ignore_ascii_case(t))
        {
            if read_u32_le(bytes, lfh_off) != Some(LFH_SIG) {
                return None;
            }
            let ln = read_u16_le(bytes, lfh_off + 26)? as usize;
            let le = read_u16_le(bytes, lfh_off + 28)? as usize;
            let data_start = lfh_off.checked_add(30)?.checked_add(ln)?.checked_add(le)?;
            let data_end = data_start.checked_add(comp)?;
            if data_end <= bytes.len() {
                return Some(bytes[data_start..data_end].to_vec());
            }
        }
        pos = next;
    }
    None
}

/// Reason why tail-only ZIP Central Directory inspection could not produce a listing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ZipInspectError {
    /// Archive uses ZIP64 sentinels or its Central Directory exceeds the 64 KiB tail budget.
    Zip64OrLargeCentralDir,
    /// Malformed or non-ZIP buffer.
    Invalid,
}

/// Bounded summary of a ZIP archive's contents.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ZipSummary {
    pub total_entries: usize,
    pub total_compressed: u64,
    pub total_uncompressed: u64,
    pub entries: Vec<ZipEntrySummary>,
}

/// Parses a bounded tail slice (up to `MAX_ZIP_TAIL_BYTES`) from a `.zip` file.
/// `file_len` is the total byte length of the file so Central Directory offsets can be mapped.
pub fn inspect_zip_tail(tail: &[u8], file_len: u64) -> Option<ZipSummary> {
    inspect_zip_tail_detailed(tail, file_len).ok()
}

/// Detailed tail-only ZIP inspector distinguishing ZIP64/oversized CDs from corrupt buffers.
pub fn inspect_zip_tail_detailed(
    tail: &[u8],
    file_len: u64,
) -> Result<ZipSummary, ZipInspectError> {
    if tail.len() < 22 || file_len < tail.len() as u64 {
        return Err(ZipInspectError::Invalid);
    }
    let tail_start_offset = file_len - tail.len() as u64;

    // Scan backwards from the end for the EOCD signature (`PK\x05\x06`).
    let mut eocd_pos = None;
    let max_back = tail.len().saturating_sub(22);
    for i in (0..=max_back).rev() {
        if read_u32_le(tail, i) == Some(EOCD_SIG) {
            let comment_len = read_u16_le(tail, i + 20).ok_or(ZipInspectError::Invalid)? as usize;
            if i + 22 + comment_len == tail.len() {
                eocd_pos = Some(i);
                break;
            }
        }
    }
    let eocd = eocd_pos.ok_or(ZipInspectError::Invalid)?;
    let total_entries_raw = read_u16_le(tail, eocd + 10).ok_or(ZipInspectError::Invalid)?;
    let cd_size_raw = read_u32_le(tail, eocd + 12).ok_or(ZipInspectError::Invalid)?;
    let cd_offset_raw = read_u32_le(tail, eocd + 16).ok_or(ZipInspectError::Invalid)?;
    if total_entries_raw == 0xFFFF || cd_size_raw == 0xFFFF_FFFF || cd_offset_raw == 0xFFFF_FFFF {
        return Err(ZipInspectError::Zip64OrLargeCentralDir);
    }
    let total_entries = total_entries_raw as usize;
    let cd_size = u64::from(cd_size_raw);
    let cd_offset = u64::from(cd_offset_raw);
    if total_entries == 0 || cd_size == 0 {
        return Err(ZipInspectError::Invalid);
    }
    if cd_offset < tail_start_offset {
        return Err(ZipInspectError::Zip64OrLargeCentralDir);
    }
    let rel_cd_start = usize::try_from(cd_offset - tail_start_offset)
        .map_err(|_| ZipInspectError::Zip64OrLargeCentralDir)?;
    let rel_cd_end = rel_cd_start
        .checked_add(usize::try_from(cd_size).map_err(|_| ZipInspectError::Invalid)?)
        .ok_or(ZipInspectError::Invalid)?;
    if rel_cd_end > eocd {
        return Err(ZipInspectError::Invalid);
    }

    let mut pos = rel_cd_start;
    let mut entries = Vec::new();
    let mut total_compressed = 0u64;
    let mut total_uncompressed = 0u64;
    let mut parsed_count = 0usize;

    while pos + 46 <= rel_cd_end && parsed_count < total_entries.min(4096) {
        if read_u32_le(tail, pos) != Some(CD_SIG) {
            break;
        }
        let gp_flags = read_u16_le(tail, pos + 8).ok_or(ZipInspectError::Invalid)?;
        let is_encrypted = (gp_flags & 0x0001) != 0;
        let dos_time = read_u16_le(tail, pos + 12).ok_or(ZipInspectError::Invalid)?;
        let dos_date = read_u16_le(tail, pos + 14).ok_or(ZipInspectError::Invalid)?;
        let modified_dos = format_dos_datetime(dos_time, dos_date);
        let comp = u64::from(read_u32_le(tail, pos + 20).ok_or(ZipInspectError::Invalid)?);
        let uncomp = u64::from(read_u32_le(tail, pos + 24).ok_or(ZipInspectError::Invalid)?);
        let name_len = read_u16_le(tail, pos + 28).ok_or(ZipInspectError::Invalid)? as usize;
        let extra_len = read_u16_le(tail, pos + 30).ok_or(ZipInspectError::Invalid)? as usize;
        let comment_len = read_u16_le(tail, pos + 32).ok_or(ZipInspectError::Invalid)? as usize;
        let name_start = pos + 46;
        let next = name_start
            .checked_add(name_len)
            .and_then(|v| v.checked_add(extra_len))
            .and_then(|v| v.checked_add(comment_len))
            .ok_or(ZipInspectError::Invalid)?;
        if next > rel_cd_end {
            break;
        }
        let raw_name = &tail[name_start..name_start + name_len];
        let name = String::from_utf8_lossy(raw_name).into_owned();
        let is_dir = name.ends_with('/');
        total_compressed = total_compressed.saturating_add(comp);
        total_uncompressed = total_uncompressed.saturating_add(uncomp);
        if entries.len() < MAX_ZIP_PREVIEW_ENTRIES {
            entries.push(ZipEntrySummary {
                name,
                compressed_size: comp,
                uncompressed_size: uncomp,
                is_dir,
                is_encrypted,
                modified_dos,
            });
        }
        parsed_count += 1;
        pos = next;
    }

    if parsed_count == 0 {
        return Err(ZipInspectError::Invalid);
    }

    Ok(ZipSummary {
        total_entries,
        total_compressed,
        total_uncompressed,
        entries,
    })
}

/// Formats a compact, readable archive TOC snippet for the right-side preview panel.
pub fn format_zip_preview_snippet(summary: &ZipSummary) -> String {
    let encrypted_any = summary.entries.iter().any(|e| e.is_encrypted);
    let mut out = format!(
        "{} items · {} → {}{}\n",
        summary.total_entries,
        format_file_size(summary.total_uncompressed),
        format_file_size(summary.total_compressed),
        if encrypted_any { " · *encrypted" } else { "" },
    );
    for entry in &summary.entries {
        if entry.is_dir {
            out.push_str(&format!("  [dir] {}\n", entry.name));
        } else {
            let star = if entry.is_encrypted { "*" } else { "" };
            match entry.modified_dos {
                Some(ref dt) => out.push_str(&format!(
                    "  {}{star} ({} · {dt})\n",
                    entry.name,
                    format_file_size(entry.uncompressed_size)
                )),
                None => out.push_str(&format!(
                    "  {}{star} ({})\n",
                    entry.name,
                    format_file_size(entry.uncompressed_size)
                )),
            }
        }
    }
    if summary.total_entries > summary.entries.len() {
        out.push_str(&format!(
            "  … +{} more items",
            summary.total_entries - summary.entries.len()
        ));
    }
    out.trim_end().to_owned()
}

fn read_u16_le(b: &[u8], off: usize) -> Option<u16> {
    let slice = b.get(off..off + 2)?;
    Some(u16::from_le_bytes([slice[0], slice[1]]))
}

fn read_u32_le(b: &[u8], off: usize) -> Option<u32> {
    let slice = b.get(off..off + 4)?;
    Some(u32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn build_minimal_zip(files: &[(&str, u32, u32)]) -> Vec<u8> {
        let mut out = Vec::new();
        let mut cd = Vec::new();
        for &(name, comp, uncomp) in files {
            let local_off = out.len() as u32;
            // Minimal local header (30 bytes + name)
            out.extend_from_slice(&0x0403_4b50u32.to_le_bytes());
            out.extend_from_slice(&[0u8; 22]);
            out.extend_from_slice(&(name.len() as u16).to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(name.as_bytes());

            // Central Directory entry (46 bytes + name)
            cd.extend_from_slice(&CD_SIG.to_le_bytes());
            cd.extend_from_slice(&[0u8; 16]);
            cd.extend_from_slice(&comp.to_le_bytes());
            cd.extend_from_slice(&uncomp.to_le_bytes());
            cd.extend_from_slice(&(name.len() as u16).to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes()); // extra
            cd.extend_from_slice(&0u16.to_le_bytes()); // comment
            cd.extend_from_slice(&[0u8; 8]);
            cd.extend_from_slice(&local_off.to_le_bytes());
            cd.extend_from_slice(name.as_bytes());
        }
        let cd_offset = out.len() as u32;
        let cd_size = cd.len() as u32;
        out.extend_from_slice(&cd);

        // EOCD (22 bytes)
        out.extend_from_slice(&EOCD_SIG.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&(files.len() as u16).to_le_bytes());
        out.extend_from_slice(&(files.len() as u16).to_le_bytes());
        out.extend_from_slice(&cd_size.to_le_bytes());
        out.extend_from_slice(&cd_offset.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out
    }

    #[test]
    fn inspect_zip_tail_reads_entries_and_formats_summary() {
        let raw = build_minimal_zip(&[
            ("docs/", 0, 0),
            ("docs/readme.md", 1200, 4800),
            ("app.exe", 50_000, 120_000),
        ]);
        let summary = inspect_zip_tail(&raw, raw.len() as u64).expect("valid zip");
        assert_eq!(summary.total_entries, 3);
        assert_eq!(summary.entries.len(), 3);
        assert!(summary.entries[0].is_dir);
        assert_eq!(summary.entries[1].name, "docs/readme.md");
        assert_eq!(summary.total_uncompressed, 124_800);
        let text = format_zip_preview_snippet(&summary);
        assert!(text.contains("3 items"));
        assert!(text.contains("docs/readme.md"));
        assert!(text.contains("[dir] docs/"));
    }

    #[test]
    fn inspect_zip_tail_rejects_corrupt_and_truncated_buffers() {
        assert!(inspect_zip_tail(&[], 0).is_none());
        assert_eq!(
            inspect_zip_tail_detailed(b"not a zip file at all 1234567890", 32),
            Err(ZipInspectError::Invalid)
        );
    }

    #[test]
    fn inspect_zip_tail_marks_encrypted_entries_and_flags_zip64() {
        let mut raw = build_minimal_zip(&[("secret.txt", 120, 480)]);
        // Set GP bit flag 0 (encrypted) in Central Directory entry.
        let cd_pos = raw
            .windows(4)
            .position(|w| w == CD_SIG.to_le_bytes())
            .expect("cd");
        raw[cd_pos + 8] = 0x01;
        let summary = inspect_zip_tail(&raw, raw.len() as u64).expect("valid encrypted zip");
        assert!(summary.entries[0].is_encrypted);
        let text = format_zip_preview_snippet(&summary);
        assert!(text.contains("*encrypted"));
        assert!(text.contains("secret.txt*"));

        // ZIP64 sentinel in EOCD returns Zip64OrLargeCentralDir instead of generic Invalid.
        let mut z64 = vec![0u8; 22];
        z64[0..4].copy_from_slice(&EOCD_SIG.to_le_bytes());
        z64[10..12].copy_from_slice(&0xFFFFu16.to_le_bytes());
        assert_eq!(
            inspect_zip_tail_detailed(&z64, 22),
            Err(ZipInspectError::Zip64OrLargeCentralDir)
        );
    }

    #[test]
    fn zip_container_ext_dos_date_and_stored_entry_extraction() {
        assert!(is_zip_container_ext("app.vsix"));
        assert!(is_zip_container_ext("report.docx"));
        assert!(is_zip_container_ext("board.xmind"));
        assert!(!is_zip_container_ext("photo.png"));

        // 2026-12-29 08:30
        let dos_date = ((2026 - 1980) << 9) | (12 << 5) | 29;
        let dos_time = (8 << 11) | (30 << 5);
        assert_eq!(
            format_dos_datetime(dos_time, dos_date).as_deref(),
            Some("2026-12-29 08:30")
        );
        assert_eq!(format_dos_datetime(0, 0), None);

        // Synthetic stored local file entry.
        let name = b"preview.png";
        let body = b"\x89PNG\r\n\x1a\n1234";
        let mut z = Vec::new();
        z.extend_from_slice(&0x0403_4b50u32.to_le_bytes());
        z.extend_from_slice(&20u16.to_le_bytes()); // version
        z.extend_from_slice(&0u16.to_le_bytes()); // flags
        z.extend_from_slice(&0u16.to_le_bytes()); // method = STORE
        z.extend_from_slice(&0u32.to_le_bytes()); // time/date
        z.extend_from_slice(&0u32.to_le_bytes()); // crc
        z.extend_from_slice(&(body.len() as u32).to_le_bytes());
        z.extend_from_slice(&(body.len() as u32).to_le_bytes());
        z.extend_from_slice(&(name.len() as u16).to_le_bytes());
        z.extend_from_slice(&0u16.to_le_bytes());
        z.extend_from_slice(name);
        z.extend_from_slice(body);
        assert_eq!(
            extract_zip_stored_entry(&z, &["preview.png"]).as_deref(),
            Some(body.as_slice())
        );
        assert!(extract_zip_stored_entry(&z, &["missing.png"]).is_none());
        // Impossible DOS date (Feb 30) rejected cleanly.
        let bad_date = ((2026 - 1980) << 9) | (2 << 5) | 30;
        assert_eq!(format_dos_datetime(dos_time, bad_date), None);
    }

    #[test]
    fn extract_zip_stored_entry_handles_data_descriptor_via_cd_and_rejects_deflate() {
        let name = b"preview.png";
        let body = b"\x89PNG\r\n\x1a\nABCD";
        let mut z = Vec::new();
        // LFH with Data Descriptor flag (0x0008) and zeroed comp/uncomp sizes.
        z.extend_from_slice(&0x0403_4b50u32.to_le_bytes());
        z.extend_from_slice(&20u16.to_le_bytes());
        z.extend_from_slice(&0x0008u16.to_le_bytes());
        z.extend_from_slice(&0u16.to_le_bytes()); // STORE
        z.extend_from_slice(&0u32.to_le_bytes());
        z.extend_from_slice(&0u32.to_le_bytes());
        z.extend_from_slice(&0u32.to_le_bytes());
        z.extend_from_slice(&0u32.to_le_bytes());
        z.extend_from_slice(&(name.len() as u16).to_le_bytes());
        z.extend_from_slice(&0u16.to_le_bytes());
        z.extend_from_slice(name);
        z.extend_from_slice(body);
        let cd_off = z.len() as u32;
        z.extend_from_slice(&CD_SIG.to_le_bytes());
        z.extend_from_slice(&[0u8; 6]);
        z.extend_from_slice(&0u16.to_le_bytes()); // method = STORE
        z.extend_from_slice(&[0u8; 8]);
        z.extend_from_slice(&(body.len() as u32).to_le_bytes());
        z.extend_from_slice(&(body.len() as u32).to_le_bytes());
        z.extend_from_slice(&(name.len() as u16).to_le_bytes());
        z.extend_from_slice(&0u16.to_le_bytes());
        z.extend_from_slice(&0u16.to_le_bytes());
        z.extend_from_slice(&[0u8; 8]);
        z.extend_from_slice(&0u32.to_le_bytes());
        z.extend_from_slice(name);
        let cd_size = (z.len() as u32) - cd_off;
        z.extend_from_slice(&EOCD_SIG.to_le_bytes());
        z.extend_from_slice(&0u32.to_le_bytes());
        z.extend_from_slice(&1u16.to_le_bytes());
        z.extend_from_slice(&1u16.to_le_bytes());
        z.extend_from_slice(&cd_size.to_le_bytes());
        z.extend_from_slice(&cd_off.to_le_bytes());
        z.extend_from_slice(&0u16.to_le_bytes());
        assert_eq!(
            extract_zip_stored_entry(&z, &["preview.png"]).as_deref(),
            Some(body.as_slice())
        );

        // Method = 8 (deflate) must be rejected without attempting decompression.
        let cd_pos = z
            .windows(4)
            .position(|w| w == CD_SIG.to_le_bytes())
            .expect("cd");
        z[cd_pos + 10] = 8;
        assert!(extract_zip_stored_entry(&z, &["preview.png"]).is_none());
    }
}
