//! Pure, zero-dependency OpenType / TrueType (`TTF`/`OTF`/`TTC`) `name` table reader.
//! Extracts the human-readable font family name from a bounded file prefix (`<= 256 KiB`)
//! so `clipvaz-ui` can render live `FR_PRIVATE` font specimens (`RMP-02`, `RMP-05`).

/// Maximum bytes read from the start of a font file to locate the `name` table.
pub const MAX_FONT_HEADER_BYTES: usize = 256 * 1024;
const NAME_TAG: u32 = u32::from_be_bytes(*b"name");
const TTCF_TAG: u32 = u32::from_be_bytes(*b"ttcf");

/// Extracts the font family name (Name ID `16` Typographic Family preferred, fallback `1` Family)
/// from an OpenType/TrueType SFNT buffer (including TrueType Collection `.ttc` headers).
pub fn parse_font_family_name(bytes: &[u8]) -> Option<String> {
    if bytes.len() < 12 {
        return None;
    }
    let first_tag = read_u32_be(bytes, 0)?;
    let sfnt_offset = if first_tag == TTCF_TAG {
        // TTC header: tag(4) + major/minor(4) + numFonts(4) + offsetTable[0](4)
        let num_fonts = read_u32_be(bytes, 8)?;
        if num_fonts == 0 || bytes.len() < 16 {
            return None;
        }
        let off = read_u32_be(bytes, 12)? as usize;
        if off.checked_add(12)? > bytes.len() {
            return None;
        }
        off
    } else {
        0
    };
    let sfnt = read_u32_be(bytes, sfnt_offset)?;
    // Valid SFNT signatures: TrueType (0x00010000), CFF/OTF ("OTTO"), or Apple ("true").
    if sfnt != 0x0001_0000
        && sfnt != u32::from_be_bytes(*b"OTTO")
        && sfnt != u32::from_be_bytes(*b"true")
    {
        return None;
    }
    let num_tables = read_u16_be(bytes, sfnt_offset + 4)? as usize;
    if num_tables == 0 || num_tables > 256 {
        return None;
    }
    let mut name_table_off = None;
    let mut name_table_len = 0usize;
    for i in 0..num_tables {
        let rec = sfnt_offset.checked_add(12 + i * 16)?;
        if rec + 16 > bytes.len() {
            break;
        }
        if read_u32_be(bytes, rec)? == NAME_TAG {
            name_table_off = Some(read_u32_be(bytes, rec + 8)? as usize);
            name_table_len = read_u32_be(bytes, rec + 12)? as usize;
            break;
        }
    }
    let off = name_table_off?;
    let end = off.checked_add(name_table_len)?;
    if end > bytes.len() || name_table_len < 6 {
        return None;
    }
    let tbl = &bytes[off..end];
    let count = read_u16_be(tbl, 2)? as usize;
    let string_offset = read_u16_be(tbl, 4)? as usize;
    if string_offset >= tbl.len() {
        return None;
    }

    let mut fallback_family: Option<String> = None;
    for i in 0..count.min(256) {
        let rec = 6 + i * 12;
        if rec + 12 > tbl.len() {
            break;
        }
        let platform_id = read_u16_be(tbl, rec)?;
        let name_id = read_u16_be(tbl, rec + 6)?;
        if name_id != 1 && name_id != 16 {
            continue;
        }
        let str_len = read_u16_be(tbl, rec + 8)? as usize;
        let str_off = string_offset.checked_add(read_u16_be(tbl, rec + 10)? as usize)?;
        let str_end = str_off.checked_add(str_len)?;
        if str_end > tbl.len() || str_len == 0 || str_len > 256 {
            continue;
        }
        let raw = &tbl[str_off..str_end];
        let decoded = match platform_id {
            3 | 0 if str_len.is_multiple_of(2) => {
                let units: Vec<u16> = raw
                    .as_chunks::<2>()
                    .0
                    .iter()
                    .map(|c| u16::from_be_bytes(*c))
                    .collect();
                String::from_utf16(&units).ok()
            }
            1 => Some(String::from_utf8_lossy(raw).into_owned()),
            _ => None,
        };
        if let Some(s) = decoded {
            let trimmed = s.trim().to_owned();
            if trimmed.is_empty() {
                continue;
            }
            if name_id == 16 && platform_id == 3 {
                return Some(trimmed);
            }
            if name_id == 1 && (platform_id == 3 || fallback_family.is_none()) {
                fallback_family = Some(trimmed);
            }
        }
    }
    fallback_family
}

fn read_u16_be(b: &[u8], off: usize) -> Option<u16> {
    let s = b.get(off..off + 2)?;
    Some(u16::from_be_bytes([s[0], s[1]]))
}

fn read_u32_be(b: &[u8], off: usize) -> Option<u32> {
    let s = b.get(off..off + 4)?;
    Some(u32::from_be_bytes([s[0], s[1], s[2], s[3]]))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn build_minimal_ttf(family: &str) -> Vec<u8> {
        let utf16: Vec<u8> = family
            .encode_utf16()
            .flat_map(|u| u.to_be_bytes())
            .collect();
        let name_tbl_off = 28u32;
        let string_off = 6u16 + 12u16;
        let mut name_tbl = Vec::new();
        name_tbl.extend_from_slice(&0u16.to_be_bytes()); // format
        name_tbl.extend_from_slice(&1u16.to_be_bytes()); // count
        name_tbl.extend_from_slice(&string_off.to_be_bytes());
        // NameRecord: platform=3 (Windows), encoding=1, lang=0x0409, nameID=1
        name_tbl.extend_from_slice(&3u16.to_be_bytes());
        name_tbl.extend_from_slice(&1u16.to_be_bytes());
        name_tbl.extend_from_slice(&0x0409u16.to_be_bytes());
        name_tbl.extend_from_slice(&1u16.to_be_bytes());
        name_tbl.extend_from_slice(&(utf16.len() as u16).to_be_bytes());
        name_tbl.extend_from_slice(&0u16.to_be_bytes());
        name_tbl.extend_from_slice(&utf16);

        let mut out = Vec::new();
        out.extend_from_slice(&0x0001_0000u32.to_be_bytes()); // sfnt
        out.extend_from_slice(&1u16.to_be_bytes()); // numTables
        out.extend_from_slice(&[0u8; 6]);
        // Table record (16 bytes)
        out.extend_from_slice(b"name");
        out.extend_from_slice(&0u32.to_be_bytes());
        out.extend_from_slice(&name_tbl_off.to_be_bytes());
        out.extend_from_slice(&(name_tbl.len() as u32).to_be_bytes());
        out.extend_from_slice(&name_tbl);
        out
    }

    #[test]
    fn parses_windows_utf16_family_name_and_rejects_invalid_headers() {
        let ttf = build_minimal_ttf("Inter Display");
        assert_eq!(
            parse_font_family_name(&ttf).as_deref(),
            Some("Inter Display")
        );
        // Build a minimal TTC wrapping the TTF at offset 16 (and adjust its internal name table offset).
        let mut inner = ttf.clone();
        let adj_name_off = 16u32 + 28u32;
        inner[20..24].copy_from_slice(&adj_name_off.to_be_bytes());
        let mut ttc = Vec::new();
        ttc.extend_from_slice(b"ttcf");
        ttc.extend_from_slice(&0x0001_0000u32.to_be_bytes());
        ttc.extend_from_slice(&1u32.to_be_bytes()); // numFonts = 1
        ttc.extend_from_slice(&16u32.to_be_bytes()); // offsetTable[0] = 16
        ttc.extend_from_slice(&inner);
        assert_eq!(
            parse_font_family_name(&ttc).as_deref(),
            Some("Inter Display")
        );

        // Corrupt / zero-font TTC fails closed.
        let mut bad_ttc = vec![0u8; 16];
        bad_ttc[0..4].copy_from_slice(b"ttcf");
        assert!(parse_font_family_name(&bad_ttc).is_none());
        assert!(parse_font_family_name(b"not a font").is_none());
        assert!(parse_font_family_name(&[]).is_none());
    }
}
