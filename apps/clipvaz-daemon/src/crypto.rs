//! Native Windows `BCrypt` AES-256-GCM (hardware AES-NI) + `DPAPI` (`CryptProtectData`)
//! key wrapping + current-user NTFS directory ACL hardening.
//! Zero external crypto crates; backward-compatible with legacy plaintext payloads.

use std::ffi::OsStr;
use std::fs;
use std::io::Write;
use std::os::windows::ffi::OsStrExt;
use std::path::Path;
use std::ptr::{null, null_mut};

use windows_sys::Win32::Foundation::{CloseHandle, HLOCAL, LocalFree};
use windows_sys::Win32::Security::Authorization::{
    ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
};
use windows_sys::Win32::Security::Cryptography::{
    BCRYPT_AES_ALGORITHM, BCRYPT_ALG_HANDLE, BCRYPT_AUTHENTICATED_CIPHER_MODE_INFO,
    BCRYPT_CHAIN_MODE_GCM, BCRYPT_CHAINING_MODE, BCRYPT_KEY_HANDLE,
    BCRYPT_USE_SYSTEM_PREFERRED_RNG, BCryptCloseAlgorithmProvider, BCryptDecrypt, BCryptDestroyKey,
    BCryptEncrypt, BCryptGenRandom, BCryptGenerateSymmetricKey, BCryptOpenAlgorithmProvider,
    BCryptSetProperty, CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptProtectData,
    CryptUnprotectData,
};
use windows_sys::Win32::Security::{
    DACL_SECURITY_INFORMATION, GetTokenInformation, PROTECTED_DACL_SECURITY_INFORMATION,
    PSECURITY_DESCRIPTOR, SetFileSecurityW, TOKEN_QUERY, TOKEN_USER, TokenUser,
};
use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

const ENC_MAGIC: &[u8; 8] = b"CVZENC01";
const NONCE_LEN: usize = 12;
const TAG_LEN: usize = 16;
const HEADER_LEN: usize = ENC_MAGIC.len() + NONCE_LEN + TAG_LEN;
const TEXT_PREFIX: &str = "cvzenc1:";

#[derive(Debug)]
pub enum CryptoError {
    Os,
    Io,
    InvalidCiphertext,
}

impl From<std::io::Error> for CryptoError {
    fn from(_: std::io::Error) -> Self {
        Self::Io
    }
}

/// Best-effort byte zeroize resistant to LLVM dead-store elimination.
pub(crate) fn zeroize_bytes(buf: &mut [u8]) {
    let ptr = buf.as_mut_ptr();
    for i in 0..buf.len() {
        unsafe {
            std::ptr::write_volatile(ptr.add(i), 0);
        }
    }
    std::sync::atomic::compiler_fence(std::sync::atomic::Ordering::SeqCst);
}

/// Process-local AES-256-GCM cipher backed by a DPAPI-protected 32-byte key.
pub struct LocalCipher {
    alg: BCRYPT_ALG_HANDLE,
    key: BCRYPT_KEY_HANDLE,
}

// SAFETY: `BCRYPT_ALG_HANDLE` and `BCRYPT_KEY_HANDLE` are thread-safe for concurrent
// `BCryptEncrypt` / `BCryptDecrypt` calls once initialized, and `Store` is guarded by a `Mutex`.
unsafe impl Send for LocalCipher {}
unsafe impl Sync for LocalCipher {}

impl LocalCipher {
    /// Opens or creates a DPAPI-wrapped 32-byte key in `data_dir/key.dpapi` and hardens
    /// `data_dir` with a current-user-only NTFS DACL.
    pub fn open_or_create(data_dir: &Path) -> Result<Self, CryptoError> {
        fs::create_dir_all(data_dir)?;
        harden_dir_current_user_only(data_dir);

        let key_path = data_dir.join("key.dpapi");
        let mut raw_key = if key_path.exists() {
            let wrapped = fs::read(&key_path)?;
            dpapi_unprotect(&wrapped)?
        } else {
            let fresh = generate_random_key()?;
            let wrapped = dpapi_protect(&fresh)?;
            let part = data_dir.join(format!("key.dpapi.{}.part", std::process::id()));
            {
                let mut f = fs::File::create(&part)?;
                f.write_all(&wrapped)?;
                f.sync_all()?;
            }
            if let Err(err) = fs::rename(&part, &key_path) {
                let _ = fs::remove_file(&part);
                return Err(err.into());
            }
            fresh
        };

        let result = Self::from_raw_key(&raw_key);
        zeroize_bytes(&mut raw_key);
        result
    }

    fn from_raw_key(key_bytes: &[u8; 32]) -> Result<Self, CryptoError> {
        let mut alg: BCRYPT_ALG_HANDLE = null_mut();
        let status =
            unsafe { BCryptOpenAlgorithmProvider(&mut alg, BCRYPT_AES_ALGORITHM, null(), 0) };
        if status != 0 || alg.is_null() {
            return Err(CryptoError::Os);
        }

        let mode_wide = wide_from_pcwstr(BCRYPT_CHAIN_MODE_GCM);
        let status = unsafe {
            BCryptSetProperty(
                alg,
                BCRYPT_CHAINING_MODE,
                mode_wide.as_ptr().cast::<u8>(),
                (mode_wide.len() * 2) as u32,
                0,
            )
        };
        if status != 0 {
            unsafe {
                let _ = BCryptCloseAlgorithmProvider(alg, 0);
            }
            return Err(CryptoError::Os);
        }

        let mut key: BCRYPT_KEY_HANDLE = null_mut();
        let status = unsafe {
            BCryptGenerateSymmetricKey(
                alg,
                &mut key,
                null_mut(),
                0,
                key_bytes.as_ptr(),
                key_bytes.len() as u32,
                0,
            )
        };
        if status != 0 || key.is_null() {
            unsafe {
                let _ = BCryptCloseAlgorithmProvider(alg, 0);
            }
            return Err(CryptoError::Os);
        }

        Ok(Self { alg, key })
    }

    /// Encrypts `plaintext` with a fresh 12-byte random nonce into `CVZENC01 || nonce || tag || ct`.
    pub fn encrypt_bytes(&self, plaintext: &[u8]) -> Result<Vec<u8>, CryptoError> {
        let nonce = generate_random_nonce()?;
        let mut tag = [0u8; TAG_LEN];
        let mut info = BCRYPT_AUTHENTICATED_CIPHER_MODE_INFO {
            cbSize: std::mem::size_of::<BCRYPT_AUTHENTICATED_CIPHER_MODE_INFO>() as u32,
            dwInfoVersion: 1,
            pbNonce: nonce.as_ptr().cast_mut(),
            cbNonce: NONCE_LEN as u32,
            pbTag: tag.as_mut_ptr(),
            cbTag: TAG_LEN as u32,
            ..Default::default()
        };
        let mut ct = vec![0u8; plaintext.len()];
        let mut written = 0u32;
        let status = unsafe {
            BCryptEncrypt(
                self.key,
                plaintext.as_ptr(),
                plaintext.len() as u32,
                (&mut info as *mut BCRYPT_AUTHENTICATED_CIPHER_MODE_INFO).cast(),
                null_mut(),
                0,
                ct.as_mut_ptr(),
                ct.len() as u32,
                &mut written,
                0,
            )
        };
        if status != 0 {
            return Err(CryptoError::Os);
        }
        ct.truncate(written as usize);

        let mut out = Vec::with_capacity(HEADER_LEN + ct.len());
        out.extend_from_slice(ENC_MAGIC);
        out.extend_from_slice(&nonce);
        out.extend_from_slice(&tag);
        out.extend_from_slice(&ct);
        Ok(out)
    }

    /// Decrypts a `CVZENC01` envelope with strict GCM authentication, or returns legacy plaintext
    /// untouched when `ENC_MAGIC` is absent.
    pub fn decrypt_bytes_or_legacy(&self, stored: &[u8]) -> Result<Vec<u8>, CryptoError> {
        if !stored.starts_with(ENC_MAGIC) {
            return Ok(stored.to_vec());
        }
        if stored.len() < HEADER_LEN {
            return Err(CryptoError::InvalidCiphertext);
        }
        let nonce = &stored[ENC_MAGIC.len()..ENC_MAGIC.len() + NONCE_LEN];
        let mut tag = [0u8; TAG_LEN];
        tag.copy_from_slice(&stored[ENC_MAGIC.len() + NONCE_LEN..HEADER_LEN]);
        let ct = &stored[HEADER_LEN..];

        let mut info = BCRYPT_AUTHENTICATED_CIPHER_MODE_INFO {
            cbSize: std::mem::size_of::<BCRYPT_AUTHENTICATED_CIPHER_MODE_INFO>() as u32,
            dwInfoVersion: 1,
            pbNonce: nonce.as_ptr().cast_mut(),
            cbNonce: NONCE_LEN as u32,
            pbTag: tag.as_mut_ptr(),
            cbTag: TAG_LEN as u32,
            ..Default::default()
        };
        let mut pt = vec![0u8; ct.len()];
        let mut written = 0u32;
        let status = unsafe {
            BCryptDecrypt(
                self.key,
                ct.as_ptr(),
                ct.len() as u32,
                (&mut info as *mut BCRYPT_AUTHENTICATED_CIPHER_MODE_INFO).cast(),
                null_mut(),
                0,
                pt.as_mut_ptr(),
                pt.len() as u32,
                &mut written,
                0,
            )
        };
        if status != 0 {
            return Err(CryptoError::InvalidCiphertext);
        }
        pt.truncate(written as usize);
        Ok(pt)
    }

    /// Encrypts UTF-8 text (`html_body`) into a printable `cvzenc1:<base64>` string.
    pub fn encrypt_text_b64(&self, plaintext: &str) -> Result<String, CryptoError> {
        let enc = self.encrypt_bytes(plaintext.as_bytes())?;
        Ok(format!("{TEXT_PREFIX}{}", encode_b64(&enc)))
    }

    /// Decrypts `cvzenc1:<base64>` or returns legacy plaintext UTF-8 unchanged.
    pub fn decrypt_text_or_legacy(&self, stored: &str) -> Result<String, CryptoError> {
        let Some(b64) = stored.strip_prefix(TEXT_PREFIX) else {
            return Ok(stored.to_owned());
        };
        let raw = decode_b64(b64).ok_or(CryptoError::InvalidCiphertext)?;
        let pt = self.decrypt_bytes_or_legacy(&raw)?;
        String::from_utf8(pt).map_err(|_| CryptoError::InvalidCiphertext)
    }
}

impl Drop for LocalCipher {
    fn drop(&mut self) {
        unsafe {
            let _ = BCryptDestroyKey(self.key);
            let _ = BCryptCloseAlgorithmProvider(self.alg, 0);
        }
    }
}

/// Applies a protected NTFS DACL granting Full Control strictly to the current user SID
/// (plus SYSTEM/Administrators recovery) on `dir` so other local accounts cannot read Clipvaz data.
pub fn harden_dir_current_user_only(dir: &Path) {
    let Some(sid) = current_user_sid_string() else {
        return;
    };
    let sddl = format!("D:PAI(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)(A;OICI;FA;;;{sid})");
    let wide_sddl: Vec<u16> = OsStr::new(&sddl)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let wide_path: Vec<u16> = dir
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let mut sd: PSECURITY_DESCRIPTOR = null_mut();
    let ok = unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            wide_sddl.as_ptr(),
            SDDL_REVISION_1,
            &mut sd,
            null_mut(),
        )
    };
    if ok != 0 && !sd.is_null() {
        unsafe {
            let _ = SetFileSecurityW(
                wide_path.as_ptr(),
                DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
                sd,
            );
            LocalFree(sd as HLOCAL);
        }
    }
}

fn generate_random_key() -> Result<[u8; 32], CryptoError> {
    let mut key = [0u8; 32];
    let status = unsafe {
        BCryptGenRandom(
            null_mut(),
            key.as_mut_ptr(),
            key.len() as u32,
            BCRYPT_USE_SYSTEM_PREFERRED_RNG,
        )
    };
    if status != 0 {
        return Err(CryptoError::Os);
    }
    Ok(key)
}

fn generate_random_nonce() -> Result<[u8; NONCE_LEN], CryptoError> {
    let mut nonce = [0u8; NONCE_LEN];
    let status = unsafe {
        BCryptGenRandom(
            null_mut(),
            nonce.as_mut_ptr(),
            nonce.len() as u32,
            BCRYPT_USE_SYSTEM_PREFERRED_RNG,
        )
    };
    if status != 0 {
        return Err(CryptoError::Os);
    }
    Ok(nonce)
}

fn dpapi_protect(raw_key: &[u8; 32]) -> Result<Vec<u8>, CryptoError> {
    let in_blob = CRYPT_INTEGER_BLOB {
        cbData: raw_key.len() as u32,
        pbData: raw_key.as_ptr().cast_mut(),
    };
    let mut out_blob = CRYPT_INTEGER_BLOB::default();
    let ok = unsafe {
        CryptProtectData(
            &in_blob,
            null(),
            null(),
            null_mut(),
            null(),
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut out_blob,
        )
    };
    if ok == 0 || out_blob.pbData.is_null() {
        return Err(CryptoError::InvalidCiphertext);
    }
    let wrapped =
        unsafe { std::slice::from_raw_parts(out_blob.pbData, out_blob.cbData as usize) }.to_vec();
    unsafe { LocalFree(out_blob.pbData as HLOCAL) };
    Ok(wrapped)
}

fn dpapi_unprotect(wrapped: &[u8]) -> Result<[u8; 32], CryptoError> {
    let in_blob = CRYPT_INTEGER_BLOB {
        cbData: wrapped.len() as u32,
        pbData: wrapped.as_ptr().cast_mut(),
    };
    let mut out_blob = CRYPT_INTEGER_BLOB::default();
    let ok = unsafe {
        CryptUnprotectData(
            &in_blob,
            null_mut(),
            null(),
            null_mut(),
            null(),
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut out_blob,
        )
    };
    if ok == 0 || out_blob.pbData.is_null() {
        return Err(CryptoError::InvalidCiphertext);
    }
    let slice = unsafe { std::slice::from_raw_parts(out_blob.pbData, out_blob.cbData as usize) };
    let res = if slice.len() == 32 {
        let mut key = [0u8; 32];
        key.copy_from_slice(slice);
        Ok(key)
    } else {
        Err(CryptoError::InvalidCiphertext)
    };
    unsafe {
        std::ptr::write_bytes(out_blob.pbData, 0, out_blob.cbData as usize);
        LocalFree(out_blob.pbData as HLOCAL);
    }
    res
}

fn current_user_sid_string() -> Option<String> {
    let mut token = null_mut();
    if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) } == 0 {
        return None;
    }
    let mut needed = 0u32;
    unsafe {
        GetTokenInformation(token, TokenUser, null_mut(), 0, &mut needed);
    }
    if needed == 0 {
        unsafe { CloseHandle(token) };
        return None;
    }
    let mut buf = vec![0u8; needed as usize];
    let ok = unsafe {
        GetTokenInformation(
            token,
            TokenUser,
            buf.as_mut_ptr().cast(),
            needed,
            &mut needed,
        )
    };
    unsafe { CloseHandle(token) };
    if ok == 0 {
        return None;
    }
    let user = unsafe { &*(buf.as_ptr().cast::<TOKEN_USER>()) };
    let mut sid_ptr: *mut u16 = null_mut();
    if unsafe { ConvertSidToStringSidW(user.User.Sid, &mut sid_ptr) } == 0 || sid_ptr.is_null() {
        return None;
    }
    let sid_wide = wide_from_pcwstr(sid_ptr);
    unsafe { LocalFree(sid_ptr as HLOCAL) };
    String::from_utf16(&sid_wide[..sid_wide.len().saturating_sub(1)]).ok()
}

fn wide_from_pcwstr(ptr: *const u16) -> Vec<u16> {
    let mut len = 0usize;
    unsafe {
        while *ptr.add(len) != 0 {
            len += 1;
        }
        std::slice::from_raw_parts(ptr, len + 1).to_vec()
    }
}

fn encode_b64(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b0 = u32::from(chunk[0]);
        let b1 = u32::from(*chunk.get(1).unwrap_or(&0));
        let b2 = u32::from(*chunk.get(2).unwrap_or(&0));
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((n >> 18) & 0x3f) as usize] as char);
        out.push(TABLE[((n >> 12) & 0x3f) as usize] as char);
        out.push(if chunk.len() > 1 {
            TABLE[((n >> 6) & 0x3f) as usize] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            TABLE[(n & 0x3f) as usize] as char
        } else {
            '='
        });
    }
    out
}

fn decode_b64(input: &str) -> Option<Vec<u8>> {
    let bytes = input.as_bytes();
    if !bytes.len().is_multiple_of(4) {
        return None;
    }
    let val = |b: u8| -> Option<u32> {
        match b {
            b'A'..=b'Z' => Some(u32::from(b - b'A')),
            b'a'..=b'z' => Some(u32::from(b - b'a' + 26)),
            b'0'..=b'9' => Some(u32::from(b - b'0' + 52)),
            b'+' => Some(62),
            b'/' => Some(63),
            _ => None,
        }
    };
    let mut out = Vec::with_capacity((bytes.len() / 4) * 3);
    for chunk in bytes.as_chunks::<4>().0 {
        let a = val(chunk[0])?;
        let b = val(chunk[1])?;
        let pad1 = chunk[2] == b'=';
        let pad2 = chunk[3] == b'=';
        let c = if pad1 { 0 } else { val(chunk[2])? };
        let d = if pad2 { 0 } else { val(chunk[3])? };
        let n = (a << 18) | (b << 12) | (c << 6) | d;
        out.push(((n >> 16) & 0xff) as u8);
        if !pad1 {
            out.push(((n >> 8) & 0xff) as u8);
        }
        if !pad2 {
            out.push((n & 0xff) as u8);
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dpapi_bcrypt_roundtrips_detects_tampering_and_supports_legacy_plaintext() {
        let dir = std::env::temp_dir().join(format!("clipvaz-crypto-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);

        let c1 = LocalCipher::open_or_create(&dir).expect("create cipher");
        assert!(dir.join("key.dpapi").exists());

        let msg = b"Clipvaz screenshot & RTF payload bytes";
        let ct1 = c1.encrypt_bytes(msg).expect("enc 1");
        let ct2 = c1.encrypt_bytes(msg).expect("enc 2");
        assert!(ct1.starts_with(ENC_MAGIC));
        assert_ne!(ct1, ct2, "each encryption must use a fresh random nonce");

        // Reopen with persisted DPAPI key and decrypt cleanly.
        let c2 = LocalCipher::open_or_create(&dir).expect("reopen cipher");
        assert_eq!(c2.decrypt_bytes_or_legacy(&ct1).expect("dec 1"), msg);
        assert_eq!(c2.decrypt_bytes_or_legacy(&ct2).expect("dec 2"), msg);

        // Tampered ciphertext must fail closed (GCM auth tag mismatch).
        let mut tampered = ct1.clone();
        let last = tampered.len() - 1;
        tampered[last] ^= 0x01;
        assert!(c2.decrypt_bytes_or_legacy(&tampered).is_err());

        // Legacy plaintext without CVZENC01 magic passes through cleanly.
        assert_eq!(
            c2.decrypt_bytes_or_legacy(b"legacy raw bytes")
                .expect("legacy"),
            b"legacy raw bytes"
        );

        // Printable text wrapper roundtrips & handles legacy HTML.
        let enc_html = c2
            .encrypt_text_b64("<p>Hello <b>Clipvaz</b></p>")
            .expect("enc html");
        assert!(enc_html.starts_with(TEXT_PREFIX));
        assert_eq!(
            c2.decrypt_text_or_legacy(&enc_html).expect("dec html"),
            "<p>Hello <b>Clipvaz</b></p>"
        );
        assert_eq!(
            c2.decrypt_text_or_legacy("<p>Legacy</p>")
                .expect("legacy html"),
            "<p>Legacy</p>"
        );

        let _ = fs::remove_dir_all(&dir);
    }
}
