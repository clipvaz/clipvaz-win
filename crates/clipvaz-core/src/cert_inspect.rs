//! Pure-Rust, zero-dependency bounded X.509 **public certificate** inspector (`.cer`/`.crt`/`.der`
//! and clipboard `-----BEGIN CERTIFICATE-----` text).
//! Strictly refuses private keys (`PRIVATE KEY` PEM headers) and fails closed on malformed DER.

use crate::dev_tools::{decode_base64_bytes, sha256_hex};

/// Maximum certificate payload bytes accepted for inspection (64 KiB).
pub const MAX_CERT_BYTES: usize = 64 * 1024;
const MAX_SAN_ENTRIES: usize = 16;

/// Parsed summary of a public X.509 certificate.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CertSummary {
    pub subject_cn: Option<String>,
    pub issuer_cn: Option<String>,
    pub not_before: Option<String>,
    pub not_after: Option<String>,
    pub is_expired: bool,
    pub serial_hex: String,
    pub sha256_thumbprint: String,
    pub sig_alg: &'static str,
    pub san_entries: Vec<String>,
}

/// Inspects a PEM-encoded public certificate text block.
/// Hard-rejects any input containing `PRIVATE KEY` markers.
/// Pass `now_unix_secs` (0 skips expiration comparison).
pub fn inspect_public_cert_pem(text: &str, now_unix_secs: i64) -> Option<CertSummary> {
    if text.len() > MAX_CERT_BYTES {
        return None;
    }
    let upper = text.to_ascii_uppercase();
    if upper.contains("PRIVATE KEY") {
        return None;
    }
    const BEGIN: &str = "-----BEGIN CERTIFICATE-----";
    const END: &str = "-----END CERTIFICATE-----";
    let start = text.find(BEGIN)? + BEGIN.len();
    let end = text[start..].find(END)? + start;
    let der = decode_base64_bytes(text[start..end].trim()).ok()?;
    inspect_public_cert_der(&der, now_unix_secs)
}

/// Inspects a DER-encoded X.509 certificate.
/// Pass `now_unix_secs` (0 skips expiration comparison).
pub fn inspect_public_cert_der(der: &[u8], now_unix_secs: i64) -> Option<CertSummary> {
    if der.is_empty() || der.len() > MAX_CERT_BYTES {
        return None;
    }
    // Certificate ::= SEQUENCE { tbsCertificate, signatureAlgorithm, signatureValue }
    let (cert_body, rest) = read_tlv(der, 0x30)?;
    if !rest.is_empty() {
        return None;
    }
    let (tbs, after_tbs) = read_tlv(cert_body, 0x30)?;
    let (sig_alg_seq, _) = read_tlv(after_tbs, 0x30)?;
    let sig_alg = parse_sig_alg_name(sig_alg_seq);

    let mut cur = tbs;
    // Optional [0] EXPLICIT version
    if cur.first() == Some(&0xA0) {
        let (_, r) = read_tlv(cur, 0xA0)?;
        cur = r;
    }
    // serialNumber INTEGER
    let (serial, r) = read_tlv(cur, 0x02)?;
    let serial_hex = format_hex_colon(&serial[..serial.len().min(20)]);
    // signature AlgorithmIdentifier
    let (_, r) = read_tlv(r, 0x30)?;
    // issuer Name
    let (issuer_seq, r) = read_tlv(r, 0x30)?;
    let issuer_cn = extract_cn_from_name(issuer_seq);
    // validity Validity { notBefore, notAfter }
    let (validity, r) = read_tlv(r, 0x30)?;
    let (not_before_raw, nb_tag, val_rest) = read_time_tlv(validity)?;
    let (not_after_raw, na_tag, _) = read_time_tlv(val_rest)?;
    let not_before = format_x509_time(not_before_raw, nb_tag);
    let not_after = format_x509_time(not_after_raw, na_tag);
    let is_expired = if now_unix_secs > 0 {
        parse_x509_unix_secs(not_after_raw, na_tag).is_some_and(|exp| exp < now_unix_secs)
    } else {
        false
    };
    // subject Name
    let (subject_seq, r) = read_tlv(r, 0x30)?;
    let subject_cn = extract_cn_from_name(subject_seq);
    // subjectPublicKeyInfo
    let (_, r) = read_tlv(r, 0x30)?;
    // Optional issuerUniqueID [1], subjectUniqueID [2], extensions [3]
    let mut san_entries = Vec::new();
    let mut ext_cur = r;
    while let Some(&tag) = ext_cur.first() {
        let (body, next) = read_tlv(ext_cur, tag)?;
        if tag == 0xA3 {
            san_entries = extract_san_entries(body);
        }
        ext_cur = next;
    }

    let thumb = sha256_hex(der);
    let sha256_thumbprint = format_sha256_colon(&thumb);

    Some(CertSummary {
        subject_cn,
        issuer_cn,
        not_before,
        not_after,
        is_expired,
        serial_hex,
        sha256_thumbprint,
        sig_alg,
        san_entries,
    })
}

/// Formats a concise multi-line certificate summary for file previews.
pub fn format_cert_summary(cert: &CertSummary) -> String {
    let mut lines = Vec::new();
    if let Some(ref s) = cert.subject_cn {
        lines.push(format!("Subject: {s}"));
    }
    if let Some(ref i) = cert.issuer_cn {
        lines.push(format!("Issuer: {i}"));
    }
    if let (Some(nb), Some(na)) = (&cert.not_before, &cert.not_after) {
        let status = if cert.is_expired { " (EXPIRED)" } else { "" };
        lines.push(format!("Valid: {nb} → {na}{status}"));
    }
    if !cert.san_entries.is_empty() {
        lines.push(format!("SAN: {}", cert.san_entries.join(", ")));
    }
    lines.push(format!("Algorithm: {}", cert.sig_alg));
    lines.push(format!("Serial: {}", cert.serial_hex));
    lines.push(format!("SHA-256: {}", cert.sha256_thumbprint));
    lines.join("\n")
}

fn read_tlv(input: &[u8], expected_tag: u8) -> Option<(&[u8], &[u8])> {
    if input.len() < 2 || input[0] != expected_tag {
        return None;
    }
    let b1 = input[1];
    let (len, hdr_len) = if (b1 & 0x80) == 0 {
        (usize::from(b1), 2usize)
    } else {
        let n = usize::from(b1 & 0x7F);
        if n == 0 || n > 4 || input.len() < 2 + n {
            return None;
        }
        let mut l = 0usize;
        for &byte in &input[2..2 + n] {
            l = (l << 8) | usize::from(byte);
        }
        (l, 2 + n)
    };
    let end = hdr_len.checked_add(len)?;
    if end > input.len() {
        return None;
    }
    Some((&input[hdr_len..end], &input[end..]))
}

fn read_time_tlv(input: &[u8]) -> Option<(&[u8], u8, &[u8])> {
    let tag = *input.first()?;
    if tag != 0x17 && tag != 0x18 {
        return None;
    }
    let (body, rest) = read_tlv(input, tag)?;
    Some((body, tag, rest))
}

fn parse_sig_alg_name(alg_seq: &[u8]) -> &'static str {
    let Some((oid, _)) = read_tlv(alg_seq, 0x06) else {
        return "Unknown";
    };
    match oid {
        [0x2A, 0x86, 0x48, 0x86, 0xF7, 0x0D, 0x01, 0x01, 0x0B] => "SHA256withRSA",
        [0x2A, 0x86, 0x48, 0x86, 0xF7, 0x0D, 0x01, 0x01, 0x0C] => "SHA384withRSA",
        [0x2A, 0x86, 0x48, 0x86, 0xF7, 0x0D, 0x01, 0x01, 0x0D] => "SHA512withRSA",
        [0x2A, 0x86, 0x48, 0xCE, 0x3D, 0x04, 0x03, 0x02] => "ECDSA-SHA256",
        [0x2A, 0x86, 0x48, 0xCE, 0x3D, 0x04, 0x03, 0x03] => "ECDSA-SHA384",
        [0x2B, 0x65, 0x70] => "Ed25519",
        _ => "Other",
    }
}

fn extract_cn_from_name(name_seq: &[u8]) -> Option<String> {
    // RDNSequence ::= SEQUENCE OF RelativeDistinguishedName (SET)
    let mut cur = name_seq;
    let mut fallback = None;
    while !cur.is_empty() {
        let (rdn_set, next_rdn) = read_tlv(cur, 0x31)?;
        let mut atv_cur = rdn_set;
        while !atv_cur.is_empty() {
            let (atv, next_atv) = read_tlv(atv_cur, 0x30)?;
            if let Some((oid, val_tlv)) = read_tlv(atv, 0x06)
                && let Some(&vtag) = val_tlv.first()
                && let Some((val, _)) = read_tlv(val_tlv, vtag)
            {
                let s = decode_x509_string(vtag, val);
                if oid == [0x55, 0x04, 0x03] && !s.is_empty() {
                    return Some(s);
                }
                if oid == [0x55, 0x04, 0x0A] && fallback.is_none() && !s.is_empty() {
                    fallback = Some(s);
                }
            }
            atv_cur = next_atv;
        }
        cur = next_rdn;
    }
    fallback
}

fn extract_san_entries(exts_wrapper: &[u8]) -> Vec<String> {
    let mut out = Vec::new();
    let Some((exts_seq, _)) = read_tlv(exts_wrapper, 0x30) else {
        return out;
    };
    let mut cur = exts_seq;
    while !cur.is_empty() && out.len() < MAX_SAN_ENTRIES {
        let Some((ext, next)) = read_tlv(cur, 0x30) else {
            break;
        };
        if let Some((oid, mut r)) = read_tlv(ext, 0x06)
            && oid == [0x55, 0x1D, 0x11]
        {
            if r.first() == Some(&0x01) {
                let Some((_, rest)) = read_tlv(r, 0x01) else {
                    break;
                };
                r = rest;
            }
            if let Some((oct, _)) = read_tlv(r, 0x04)
                && let Some((gn_seq, _)) = read_tlv(oct, 0x30)
            {
                let mut gc = gn_seq;
                while !gc.is_empty() && out.len() < MAX_SAN_ENTRIES {
                    let gtag = gc[0];
                    let Some((gval, gnext)) = read_tlv(gc, gtag) else {
                        break;
                    };
                    if gtag == 0x82 {
                        let dns = String::from_utf8_lossy(gval);
                        let trimmed = dns.trim();
                        if !trimmed.is_empty() && !trimmed.chars().any(char::is_control) {
                            out.push(trimmed.to_owned());
                        }
                    } else if gtag == 0x87 && gval.len() == 4 {
                        out.push(format!("{}.{}.{}.{}", gval[0], gval[1], gval[2], gval[3]));
                    }
                    gc = gnext;
                }
            }
        }
        cur = next;
    }
    out
}

fn decode_x509_string(vtag: u8, val: &[u8]) -> String {
    if vtag == 0x1E && val.len().is_multiple_of(2) {
        let u16s: Vec<u16> = val
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| u16::from_be_bytes(*c))
            .collect();
        return String::from_utf16_lossy(&u16s).trim().to_owned();
    }
    String::from_utf8_lossy(val).trim().to_owned()
}

fn parse_time_components(raw: &[u8], tag: u8) -> Option<(i32, u32, u32, u32, u32)> {
    let s = std::str::from_utf8(raw).ok()?;
    if !s.ends_with('Z') {
        return None;
    }
    let (y, rest) = if tag == 0x17 && s.len() == 13 {
        let yy = s[0..2].parse::<i32>().ok()?;
        (if yy >= 50 { 1900 + yy } else { 2000 + yy }, &s[2..])
    } else if tag == 0x18 && s.len() == 15 {
        (s[0..4].parse::<i32>().ok()?, &s[4..])
    } else {
        return None;
    };
    let m = rest.get(0..2)?.parse::<u32>().ok()?;
    let d = rest.get(2..4)?.parse::<u32>().ok()?;
    let hh = rest.get(4..6)?.parse::<u32>().ok()?;
    let mm = rest.get(6..8)?.parse::<u32>().ok()?;
    let ss = rest.get(8..10)?.parse::<u32>().ok()?;
    if !crate::context_tools::is_valid_calendar_date(y, m, d) || hh > 23 || mm > 59 || ss > 59 {
        return None;
    }
    Some((y, m, d, hh, mm))
}

fn format_x509_time(raw: &[u8], tag: u8) -> Option<String> {
    let (y, m, d, hh, mm) = parse_time_components(raw, tag)?;
    Some(format!("{y:04}-{m:02}-{d:02} {hh:02}:{mm:02}Z"))
}

fn parse_x509_unix_secs(raw: &[u8], tag: u8) -> Option<i64> {
    let (y, m, d, hh, mm) = parse_time_components(raw, tag)?;
    let y_adj = if m <= 2 { y - 1 } else { y } as i64;
    let era = y_adj.div_euclid(400);
    let yoe = (y_adj - era * 400) as u64;
    let mp = if m > 2 { m - 3 } else { m + 9 } as u64;
    let doy = (153 * mp + 2) / 5 + u64::from(d) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe as i64 - 719_468;
    Some(days * 86_400 + i64::from(hh) * 3600 + i64::from(mm) * 60)
}

fn format_hex_colon(bytes: &[u8]) -> String {
    bytes
        .iter()
        .map(|b| format!("{b:02X}"))
        .collect::<Vec<_>>()
        .join(":")
}

fn format_sha256_colon(hex: &str) -> String {
    hex.as_bytes()
        .chunks(2)
        .map(|c| std::str::from_utf8(c).unwrap_or("").to_ascii_uppercase())
        .collect::<Vec<_>>()
        .join(":")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tlv(tag: u8, body: &[u8]) -> Vec<u8> {
        let mut out = vec![tag];
        if body.len() < 128 {
            out.push(body.len() as u8);
        } else {
            out.push(0x81);
            out.push(body.len() as u8);
        }
        out.extend_from_slice(body);
        out
    }

    fn build_name(cn: &str) -> Vec<u8> {
        let oid = tlv(0x06, &[0x55, 0x04, 0x03]);
        let val = tlv(0x0C, cn.as_bytes());
        let atv = tlv(0x30, &[oid, val].concat());
        let set = tlv(0x31, &atv);
        tlv(0x30, &set)
    }

    fn build_minimal_cert(subject: &str, issuer: &str, not_after: &[u8]) -> Vec<u8> {
        let serial = tlv(0x02, &[0x01, 0x2A]);
        let alg_oid = tlv(
            0x06,
            &[0x2A, 0x86, 0x48, 0x86, 0xF7, 0x0D, 0x01, 0x01, 0x0B],
        );
        let alg = tlv(0x30, &alg_oid);
        let validity = tlv(
            0x30,
            &[tlv(0x17, b"250101000000Z"), tlv(0x17, not_after)].concat(),
        );
        let spki = tlv(0x30, &[alg.clone(), tlv(0x03, &[0x00, 0xAA])].concat());
        let tbs = tlv(
            0x30,
            &[
                serial,
                alg.clone(),
                build_name(issuer),
                validity,
                build_name(subject),
                spki,
            ]
            .concat(),
        );
        let sig = tlv(0x03, &[0x00, 0xBB]);
        tlv(0x30, &[tbs, alg, sig].concat())
    }

    #[test]
    fn parses_public_cert_der_and_rejects_private_keys_or_garbage() {
        let der = build_minimal_cert("clipvaz.local", "Test CA", b"270101000000Z");
        let parsed = inspect_public_cert_der(&der, 1_767_225_600).expect("valid cert");
        assert_eq!(parsed.subject_cn.as_deref(), Some("clipvaz.local"));
        assert_eq!(parsed.issuer_cn.as_deref(), Some("Test CA"));
        assert_eq!(parsed.sig_alg, "SHA256withRSA");
        assert_eq!(parsed.serial_hex, "01:2A");
        assert!(!parsed.is_expired);

        let expired = inspect_public_cert_der(&der, 1_900_000_000).expect("expired cert");
        assert!(expired.is_expired);

        // Hard reject private keys even if a CERTIFICATE block is also present.
        let mixed = "-----BEGIN PRIVATE KEY-----\nAAAA\n-----END PRIVATE KEY-----\n-----BEGIN CERTIFICATE-----\nAAAA\n-----END CERTIFICATE-----";
        assert!(inspect_public_cert_pem(mixed, 1_767_225_600).is_none());
        assert!(inspect_public_cert_der(b"garbage", 0).is_none());
        // Full 32-byte SHA-256 thumbprint (64 hex chars + 31 colons = 95 bytes).
        assert_eq!(parsed.sha256_thumbprint.len(), 95);
        // Invalid ASN.1 time month/hour, impossible calendar date, and missing Z rejected cleanly.
        assert!(parse_time_components(b"279999999999Z", 0x17).is_none());
        assert!(parse_time_components(b"250229000000Z", 0x17).is_none());
        assert!(parse_time_components(b"20240229120000Z", 0x18).is_some());
        assert!(parse_time_components(b"270101000000", 0x17).is_none());
        // BMPString UTF-16BE CN decodes cleanly without null bytes.
        assert_eq!(decode_x509_string(0x1E, b"\0c\0a\0.\0t"), "ca.t");
        // Malformed base64 & RSA/ENCRYPTED PRIVATE KEY rejected cleanly.
        assert!(
            inspect_public_cert_pem(
                "-----BEGIN RSA PRIVATE KEY-----\nAAAA\n-----END RSA PRIVATE KEY-----",
                0
            )
            .is_none()
        );
        assert!(
            inspect_public_cert_pem(
                "-----BEGIN ENCRYPTED PRIVATE KEY-----\nAAAA\n-----END ENCRYPTED PRIVATE KEY-----",
                0
            )
            .is_none()
        );
        assert!(
            inspect_public_cert_pem(
                "-----BEGIN CERTIFICATE-----\n!!!bad!!!\n-----END CERTIFICATE-----",
                0
            )
            .is_none()
        );
    }
}
