//! Pure-Rust bounded ZIP archive writer (`STORED` method, IEEE 802.3 CRC-32).
//! Used by Mini Mode Drop-In Temporary Shelf & Batch `.zip` export without adding external crates.

const MAX_ZIP_FILES: usize = 100;
const MAX_ZIP_TOTAL_BYTES: usize = 100 * 1024 * 1024; // 100 MiB

/// One file entry to pack into a batch `.zip` archive.
#[derive(Debug, Clone)]
pub struct ZipWriteEntry<'a> {
    pub name: &'a str,
    pub bytes: &'a [u8],
}

/// Errors returned when validating or building a batch `.zip` archive.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ZipWriteError {
    Empty,
    TooManyFiles,
    PayloadTooLarge,
}

/// Sanitizes an archive entry filename to prevent path traversal (`..`, drive letters, control chars).
pub fn sanitize_zip_entry_name(raw: &str, fallback_idx: usize) -> String {
    let base = raw
        .rsplit(['\\', '/'])
        .next()
        .unwrap_or("")
        .trim_matches(['.', ' ', '\t', '\r', '\n']);
    let clean: String = base
        .chars()
        .filter(|&c| !c.is_control() && !matches!(c, '<' | '>' | ':' | '"' | '|' | '?' | '*'))
        .take(120)
        .collect();
    if clean.is_empty() {
        return format!("item_{fallback_idx}.bin");
    }
    let stem = clean
        .split('.')
        .next()
        .unwrap_or("")
        .trim_end()
        .to_ascii_uppercase();
    let is_reserved = matches!(
        stem.as_str(),
        "CON"
            | "PRN"
            | "AUX"
            | "NUL"
            | "COM1"
            | "COM2"
            | "COM3"
            | "COM4"
            | "COM5"
            | "COM6"
            | "COM7"
            | "COM8"
            | "COM9"
            | "LPT1"
            | "LPT2"
            | "LPT3"
            | "LPT4"
            | "LPT5"
            | "LPT6"
            | "LPT7"
            | "LPT8"
            | "LPT9"
    );
    if is_reserved {
        format!("_{clean}")
    } else {
        clean
    }
}

/// Builds a valid standard ZIP archive (PKZIP 2.0 `STORED` method) in memory.
pub fn build_stored_zip(entries: &[ZipWriteEntry<'_>]) -> Result<Vec<u8>, ZipWriteError> {
    if entries.is_empty() {
        return Err(ZipWriteError::Empty);
    }
    if entries.len() > MAX_ZIP_FILES {
        return Err(ZipWriteError::TooManyFiles);
    }
    let total_payload: usize = entries
        .iter()
        .try_fold(0usize, |acc, e| acc.checked_add(e.bytes.len()))
        .ok_or(ZipWriteError::PayloadTooLarge)?;
    if total_payload > MAX_ZIP_TOTAL_BYTES {
        return Err(ZipWriteError::PayloadTooLarge);
    }

    let mut out = Vec::with_capacity(total_payload + entries.len() * 128 + 64);
    let mut central_dir = Vec::with_capacity(entries.len() * 96);
    let mut used_names = std::collections::HashSet::<String>::with_capacity(entries.len());

    for (idx, entry) in entries.iter().enumerate() {
        let base_name = sanitize_zip_entry_name(entry.name, idx + 1);
        let mut name = base_name.clone();
        let mut suffix = 2usize;
        while !used_names.insert(name.to_ascii_lowercase()) {
            name = format!("{suffix}_{base_name}");
            suffix += 1;
        }
        let name_bytes = name.as_bytes();
        let local_offset = out.len() as u32;
        let crc = crc32_ieee(entry.bytes);
        let size = entry.bytes.len() as u32;
        let name_len = name_bytes.len() as u16;

        // Local File Header (`PK\x03\x04`)
        out.extend_from_slice(&0x0403_4b50u32.to_le_bytes());
        out.extend_from_slice(&20u16.to_le_bytes()); // version needed: 2.0
        out.extend_from_slice(&0x0800u16.to_le_bytes()); // UTF-8 filename flag
        out.extend_from_slice(&0u16.to_le_bytes()); // method: 0 (STORED)
        out.extend_from_slice(&0u16.to_le_bytes()); // mod time
        out.extend_from_slice(&0x5821u16.to_le_bytes()); // mod date (2024-01-01)
        out.extend_from_slice(&crc.to_le_bytes());
        out.extend_from_slice(&size.to_le_bytes());
        out.extend_from_slice(&size.to_le_bytes());
        out.extend_from_slice(&name_len.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes()); // extra len
        out.extend_from_slice(name_bytes);
        out.extend_from_slice(entry.bytes);

        // Central Directory Header (`PK\x01\x02`)
        central_dir.extend_from_slice(&0x0201_4b50u32.to_le_bytes());
        central_dir.extend_from_slice(&20u16.to_le_bytes()); // version made by
        central_dir.extend_from_slice(&20u16.to_le_bytes()); // version needed
        central_dir.extend_from_slice(&0x0800u16.to_le_bytes()); // UTF-8 flag
        central_dir.extend_from_slice(&0u16.to_le_bytes()); // method: STORED
        central_dir.extend_from_slice(&0u16.to_le_bytes()); // mod time
        central_dir.extend_from_slice(&0x5821u16.to_le_bytes()); // mod date
        central_dir.extend_from_slice(&crc.to_le_bytes());
        central_dir.extend_from_slice(&size.to_le_bytes());
        central_dir.extend_from_slice(&size.to_le_bytes());
        central_dir.extend_from_slice(&name_len.to_le_bytes());
        central_dir.extend_from_slice(&0u16.to_le_bytes()); // extra len
        central_dir.extend_from_slice(&0u16.to_le_bytes()); // comment len
        central_dir.extend_from_slice(&0u16.to_le_bytes()); // disk start
        central_dir.extend_from_slice(&0u16.to_le_bytes()); // internal attrs
        central_dir.extend_from_slice(&0u32.to_le_bytes()); // external attrs
        central_dir.extend_from_slice(&local_offset.to_le_bytes());
        central_dir.extend_from_slice(name_bytes);
    }

    let cd_offset = out.len() as u32;
    let cd_size = central_dir.len() as u32;
    let count = entries.len() as u16;
    out.extend_from_slice(&central_dir);

    // End of Central Directory (`PK\x05\x06`)
    out.extend_from_slice(&0x0605_4b50u32.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes()); // disk number
    out.extend_from_slice(&0u16.to_le_bytes()); // cd start disk
    out.extend_from_slice(&count.to_le_bytes());
    out.extend_from_slice(&count.to_le_bytes());
    out.extend_from_slice(&cd_size.to_le_bytes());
    out.extend_from_slice(&cd_offset.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes()); // comment len
    Ok(out)
}

fn crc32_ieee(data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &byte in data {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
        }
    }
    !crc
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_valid_zip_verified_by_zip_inspect_and_sanitizes_paths() {
        let zip = build_stored_zip(&[
            ZipWriteEntry {
                name: "../../etc/passwd",
                bytes: b"hello world",
            },
            ZipWriteEntry {
                name: r"C:\Users\demo\invoice.txt",
                bytes: b"INV-2026-001",
            },
        ])
        .expect("zip build");

        let summary =
            crate::zip_inspect::inspect_zip_tail(&zip, zip.len() as u64).expect("inspect zip");
        assert_eq!(summary.total_entries, 2);
        assert_eq!(summary.entries[0].name, "passwd");
        assert_eq!(summary.entries[1].name, "invoice.txt");
        assert_eq!(build_stored_zip(&[]), Err(ZipWriteError::Empty));
        assert_eq!(sanitize_zip_entry_name("CON.txt", 1), "_CON.txt");
        assert_eq!(sanitize_zip_entry_name("nul", 1), "_nul");
        assert_eq!(sanitize_zip_entry_name("com1.pdf", 1), "_com1.pdf");

        let dup_zip = build_stored_zip(&[
            ZipWriteEntry {
                name: "a.txt",
                bytes: b"1",
            },
            ZipWriteEntry {
                name: "a.txt",
                bytes: b"2",
            },
            ZipWriteEntry {
                name: "2_a.txt",
                bytes: b"3",
            },
        ])
        .expect("dup zip");
        let dup_sum =
            crate::zip_inspect::inspect_zip_tail(&dup_zip, dup_zip.len() as u64).expect("inspect");
        let names: std::collections::HashSet<&str> =
            dup_sum.entries.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names.len(), 3);
    }
}
