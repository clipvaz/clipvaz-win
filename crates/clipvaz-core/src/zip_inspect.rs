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
    if tail.len() < 22 || file_len < tail.len() as u64 {
        return None;
    }
    let tail_start_offset = file_len - tail.len() as u64;

    // Scan backwards from the end for the EOCD signature (`PK\x05\x06`).
    let mut eocd_pos = None;
    let max_back = tail.len().saturating_sub(22);
    for i in (0..=max_back).rev() {
        if read_u32_le(tail, i) == Some(EOCD_SIG) {
            let comment_len = read_u16_le(tail, i + 20)? as usize;
            if i + 22 + comment_len == tail.len() {
                eocd_pos = Some(i);
                break;
            }
        }
    }
    let eocd = eocd_pos?;
    let total_entries = read_u16_le(tail, eocd + 10)? as usize;
    let cd_size = u64::from(read_u32_le(tail, eocd + 12)?);
    let cd_offset = u64::from(read_u32_le(tail, eocd + 16)?);
    if total_entries == 0 || cd_size == 0 || cd_offset < tail_start_offset {
        return None;
    }
    let rel_cd_start = usize::try_from(cd_offset - tail_start_offset).ok()?;
    let rel_cd_end = rel_cd_start.checked_add(usize::try_from(cd_size).ok()?)?;
    if rel_cd_end > eocd {
        return None;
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
        let comp = u64::from(read_u32_le(tail, pos + 20)?);
        let uncomp = u64::from(read_u32_le(tail, pos + 24)?);
        let name_len = read_u16_le(tail, pos + 28)? as usize;
        let extra_len = read_u16_le(tail, pos + 30)? as usize;
        let comment_len = read_u16_le(tail, pos + 32)? as usize;
        let name_start = pos + 46;
        let next = name_start
            .checked_add(name_len)?
            .checked_add(extra_len)?
            .checked_add(comment_len)?;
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
            });
        }
        parsed_count += 1;
        pos = next;
    }

    if parsed_count == 0 {
        return None;
    }

    Some(ZipSummary {
        total_entries,
        total_compressed,
        total_uncompressed,
        entries,
    })
}

/// Formats a compact, readable archive TOC snippet for the right-side preview panel.
pub fn format_zip_preview_snippet(summary: &ZipSummary) -> String {
    let mut out = format!(
        "{} items · {} → {}\n",
        summary.total_entries,
        format_file_size(summary.total_uncompressed),
        format_file_size(summary.total_compressed),
    );
    for entry in &summary.entries {
        if entry.is_dir {
            out.push_str(&format!("  [dir] {}\n", entry.name));
        } else {
            out.push_str(&format!(
                "  {} ({})\n",
                entry.name,
                format_file_size(entry.uncompressed_size)
            ));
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
        assert!(inspect_zip_tail(b"not a zip file at all 1234567890", 32).is_none());
    }
}
