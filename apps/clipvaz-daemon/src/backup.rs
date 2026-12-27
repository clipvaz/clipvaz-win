//! Encrypted portable local backup & restore (`.clipvaz`) using native Windows `BCrypt`
//! `PBKDF2-HMAC-SHA256` (200,000 iterations) + `AES-256-GCM` authenticated encryption.
//! Zero external crypto crates; zero password/payload logging (`NFR-07`).

use std::fs;
use std::path::Path;
use std::ptr::{null, null_mut};

use windows_sys::Win32::Security::Cryptography::{
    BCRYPT_AES_ALGORITHM, BCRYPT_ALG_HANDLE, BCRYPT_ALG_HANDLE_HMAC_FLAG,
    BCRYPT_AUTHENTICATED_CIPHER_MODE_INFO, BCRYPT_CHAIN_MODE_GCM, BCRYPT_CHAINING_MODE,
    BCRYPT_KEY_HANDLE, BCRYPT_SHA256_ALGORITHM, BCRYPT_USE_SYSTEM_PREFERRED_RNG,
    BCryptCloseAlgorithmProvider, BCryptDecrypt, BCryptDeriveKeyPBKDF2, BCryptDestroyKey,
    BCryptEncrypt, BCryptGenRandom, BCryptGenerateSymmetricKey, BCryptOpenAlgorithmProvider,
    BCryptSetProperty,
};

const BACKUP_MAGIC_V1: &[u8; 8] = b"CLVZBK1\0";
const BACKUP_MAGIC: &[u8; 8] = b"CLVZBK2\0";
const BACKUP_VERSION_V1: u16 = 1;
const BACKUP_VERSION: u16 = 2;
const MAX_MEDIA_FILES: usize = 4_096;
const PBKDF2_ITERS: u32 = 200_000;
const SALT_LEN: usize = 16;
const NONCE_LEN: usize = 12;
const TAG_LEN: usize = 16;
const KEY_LEN: usize = 32;
/// Fixed header size: magic(8) + version(2) + flags(2) + iters(4) + salt(16) + nonce(12) = 44 bytes.
const HEADER_LEN: usize = 8 + 2 + 2 + 4 + SALT_LEN + NONCE_LEN;
pub const MAX_BACKUP_BYTES: usize = 512 * 1024 * 1024;
pub const MIN_PASSPHRASE_CHARS: usize = 8;
pub const MAX_PASSPHRASE_CHARS: usize = 256;

#[derive(Debug, PartialEq, Eq)]
pub enum BackupError {
    WeakPassphrase,
    InvalidPath,
    TooLarge,
    InvalidFormat,
    AuthFailed,
    CryptoFailed,
    Io,
}

/// Validates user-supplied backup passphrase length without ever storing or logging it.
pub fn validate_passphrase(passphrase: &str) -> Result<(), BackupError> {
    let chars = passphrase.chars().count();
    if !(MIN_PASSPHRASE_CHARS..=MAX_PASSPHRASE_CHARS).contains(&chars) || passphrase.contains('\0')
    {
        return Err(BackupError::WeakPassphrase);
    }
    Ok(())
}

/// Encrypts raw bytes into a self-contained portable `.clipvaz` archive buffer.
pub fn seal_backup_bytes(plaintext: &[u8], passphrase: &str) -> Result<Vec<u8>, BackupError> {
    validate_passphrase(passphrase)?;
    if plaintext.len() > MAX_BACKUP_BYTES {
        return Err(BackupError::TooLarge);
    }

    let mut salt = [0u8; SALT_LEN];
    let mut nonce = [0u8; NONCE_LEN];
    fill_random(&mut salt)?;
    fill_random(&mut nonce)?;

    let mut key = derive_pbkdf2_key(passphrase.as_bytes(), &salt, PBKDF2_ITERS)?;
    let mut header = Vec::with_capacity(HEADER_LEN);
    header.extend_from_slice(BACKUP_MAGIC);
    header.extend_from_slice(&BACKUP_VERSION.to_le_bytes());
    header.extend_from_slice(&0u16.to_le_bytes());
    header.extend_from_slice(&PBKDF2_ITERS.to_le_bytes());
    header.extend_from_slice(&salt);
    header.extend_from_slice(&nonce);

    let seal_res = aes_gcm_encrypt(&key, &nonce, &header, plaintext);
    key.fill(0);
    let (ciphertext, tag) = seal_res?;

    let mut out = Vec::with_capacity(HEADER_LEN + ciphertext.len() + TAG_LEN);
    out.extend_from_slice(&header);
    out.extend_from_slice(&ciphertext);
    out.extend_from_slice(&tag);
    Ok(out)
}

/// Verifies magic/version/GCM auth tag and decrypts a portable `.clipvaz` archive buffer.
/// Supports both `CLVZBK2\0` (portable bundle) and legacy `CLVZBK1\0` (raw SQLite).
#[cfg(test)]
pub fn open_backup_bytes(archive: &[u8], passphrase: &str) -> Result<Vec<u8>, BackupError> {
    open_backup_bytes_with_version(archive, passphrase).map(|(_, data)| data)
}

fn open_backup_bytes_with_version(
    archive: &[u8],
    passphrase: &str,
) -> Result<(u16, Vec<u8>), BackupError> {
    validate_passphrase(passphrase)?;
    if archive.len() > MAX_BACKUP_BYTES + HEADER_LEN + TAG_LEN {
        return Err(BackupError::TooLarge);
    }
    if archive.len() < HEADER_LEN + TAG_LEN {
        return Err(BackupError::InvalidFormat);
    }
    let magic = &archive[..8];
    if magic != BACKUP_MAGIC && magic != BACKUP_MAGIC_V1 {
        return Err(BackupError::InvalidFormat);
    }
    let version = u16::from_le_bytes([archive[8], archive[9]]);
    let valid_pair = (magic == BACKUP_MAGIC && version == BACKUP_VERSION)
        || (magic == BACKUP_MAGIC_V1 && version == BACKUP_VERSION_V1);
    if !valid_pair {
        return Err(BackupError::InvalidFormat);
    }
    let iters = u32::from_le_bytes([archive[12], archive[13], archive[14], archive[15]]);
    if !(10_000..=2_000_000).contains(&iters) {
        return Err(BackupError::InvalidFormat);
    }
    let header = &archive[..HEADER_LEN];
    let salt: [u8; SALT_LEN] = archive[16..16 + SALT_LEN]
        .try_into()
        .map_err(|_| BackupError::InvalidFormat)?;
    let nonce: [u8; NONCE_LEN] = archive[16 + SALT_LEN..HEADER_LEN]
        .try_into()
        .map_err(|_| BackupError::InvalidFormat)?;
    let body = &archive[HEADER_LEN..archive.len() - TAG_LEN];
    let tag: [u8; TAG_LEN] = archive[archive.len() - TAG_LEN..]
        .try_into()
        .map_err(|_| BackupError::InvalidFormat)?;

    let mut key = derive_pbkdf2_key(passphrase.as_bytes(), &salt, iters)?;
    let open_res = aes_gcm_decrypt(&key, &nonce, header, body, &tag);
    key.fill(0);
    open_res.map(|data| (version, data))
}

fn is_safe_rel_media_path(rel: &str) -> bool {
    if rel.is_empty()
        || rel.len() > 240
        || rel.starts_with(['/', '\\'])
        || rel.contains(['\\', '\0', ':'])
    {
        return false;
    }
    let mut has_normal = false;
    for comp in Path::new(rel).components() {
        match comp {
            std::path::Component::Normal(seg) => {
                if seg.is_empty() || seg == "." || seg == ".." {
                    return false;
                }
                has_normal = true;
            }
            _ => return false,
        }
    }
    has_normal
}

fn collect_media_files(
    root: &Path,
    cur: &Path,
    out: &mut Vec<(String, Vec<u8>)>,
    total_bytes: &mut usize,
) -> Result<(), BackupError> {
    let Ok(entries) = fs::read_dir(cur) else {
        return Ok(());
    };
    for entry in entries.flatten() {
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if ft.is_symlink() {
            continue;
        }
        let path = entry.path();
        if ft.is_dir() {
            collect_media_files(root, &path, out, total_bytes)?;
        } else if ft.is_file() {
            if out.len() >= MAX_MEDIA_FILES {
                return Err(BackupError::TooLarge);
            }
            let rel = path
                .strip_prefix(root)
                .map_err(|_| BackupError::InvalidPath)?
                .to_string_lossy()
                .replace('\\', "/");
            if !is_safe_rel_media_path(&rel) {
                continue;
            }
            let data = fs::read(&path).map_err(|_| BackupError::Io)?;
            *total_bytes = total_bytes.saturating_add(data.len());
            if *total_bytes > MAX_BACKUP_BYTES {
                return Err(BackupError::TooLarge);
            }
            out.push((rel, data));
        }
    }
    Ok(())
}

/// Packs a SQLite DB snapshot and all `media/` files into a versioned binary bundle (`CLVZBK2\0`).
pub fn pack_portable_bundle(db_bytes: &[u8], media_dir: &Path) -> Result<Vec<u8>, BackupError> {
    let mut media_files = Vec::new();
    let mut total_bytes = db_bytes.len();
    if total_bytes > MAX_BACKUP_BYTES {
        return Err(BackupError::TooLarge);
    }
    collect_media_files(media_dir, media_dir, &mut media_files, &mut total_bytes)?;

    let mut out = Vec::with_capacity(total_bytes + 64 + media_files.len() * 32);
    out.extend_from_slice(&(db_bytes.len() as u64).to_le_bytes());
    out.extend_from_slice(db_bytes);
    out.extend_from_slice(&(media_files.len() as u32).to_le_bytes());
    for (rel, data) in media_files {
        let rb = rel.as_bytes();
        out.extend_from_slice(&(rb.len() as u32).to_le_bytes());
        out.extend_from_slice(rb);
        out.extend_from_slice(&(data.len() as u64).to_le_bytes());
        out.extend_from_slice(&data);
    }
    Ok(out)
}

/// Unpacked DB bytes and `(relative_path, data)` media entries from a portable backup.
pub type UnpackedPortableBundle = (Vec<u8>, Vec<(String, Vec<u8>)>);

/// Unpacks and strictly validates a `CLVZBK2\0` portable binary bundle.
pub fn unpack_portable_bundle(bundle: &[u8]) -> Result<UnpackedPortableBundle, BackupError> {
    let mut pos = 0usize;
    let take_slice = |p: &mut usize, n: usize| -> Result<&[u8], BackupError> {
        let end = p.checked_add(n).ok_or(BackupError::InvalidFormat)?;
        let s = bundle.get(*p..end).ok_or(BackupError::InvalidFormat)?;
        *p = end;
        Ok(s)
    };
    let db_len_b: [u8; 8] = take_slice(&mut pos, 8)?
        .try_into()
        .map_err(|_| BackupError::InvalidFormat)?;
    let db_len = u64::from_le_bytes(db_len_b) as usize;
    if db_len > MAX_BACKUP_BYTES {
        return Err(BackupError::TooLarge);
    }
    let db_bytes = take_slice(&mut pos, db_len)?.to_vec();
    if !db_bytes.starts_with(b"SQLite format 3\0") {
        return Err(BackupError::InvalidFormat);
    }
    let count_b: [u8; 4] = take_slice(&mut pos, 4)?
        .try_into()
        .map_err(|_| BackupError::InvalidFormat)?;
    let count = u32::from_le_bytes(count_b) as usize;
    if count > MAX_MEDIA_FILES {
        return Err(BackupError::TooLarge);
    }
    let mut media = Vec::with_capacity(count);
    for _ in 0..count {
        let name_len_b: [u8; 4] = take_slice(&mut pos, 4)?
            .try_into()
            .map_err(|_| BackupError::InvalidFormat)?;
        let name_len = u32::from_le_bytes(name_len_b) as usize;
        if name_len > 240 {
            return Err(BackupError::InvalidFormat);
        }
        let rel = std::str::from_utf8(take_slice(&mut pos, name_len)?)
            .map_err(|_| BackupError::InvalidFormat)?
            .to_owned();
        if !is_safe_rel_media_path(&rel) {
            return Err(BackupError::InvalidFormat);
        }
        let data_len_b: [u8; 8] = take_slice(&mut pos, 8)?
            .try_into()
            .map_err(|_| BackupError::InvalidFormat)?;
        let data_len = u64::from_le_bytes(data_len_b) as usize;
        let data = take_slice(&mut pos, data_len)?.to_vec();
        media.push((rel, data));
    }
    if pos != bundle.len() {
        return Err(BackupError::InvalidFormat);
    }
    Ok((db_bytes, media))
}

/// Exports a portable SQLite DB snapshot + `media/` blobs to an encrypted `CLVZBK2\0` `.clipvaz` file.
pub fn export_portable_backup_file(
    portable_db_path: &Path,
    media_dir: &Path,
    output_path: &Path,
    passphrase: &str,
) -> Result<u64, BackupError> {
    if output_path.as_os_str().is_empty() || output_path.is_dir() {
        return Err(BackupError::InvalidPath);
    }
    let db_raw = fs::read(portable_db_path).map_err(|_| BackupError::Io)?;
    let bundle = pack_portable_bundle(&db_raw, media_dir)?;
    let sealed = seal_backup_bytes(&bundle, passphrase)?;
    if let Some(parent) = output_path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent).map_err(|_| BackupError::Io)?;
    }
    let tmp = crate::pdf_compress::atomic_part_path(output_path);
    fs::write(&tmp, &sealed).map_err(|_| {
        let _ = fs::remove_file(&tmp);
        BackupError::Io
    })?;
    if fs::rename(&tmp, output_path).is_err() {
        let _ = fs::remove_file(&tmp);
        return Err(BackupError::Io);
    }
    Ok(sealed.len() as u64)
}

/// Decrypts either a `CLVZBK2\0` portable backup or legacy `CLVZBK1\0` raw SQLite backup
/// into `staging_path` and extracts bundled media blobs into `media_staging_dir`.
/// Call `promote_staged_media` only after the staged DB passes validation and swaps live.
pub fn decrypt_portable_backup(
    input_path: &Path,
    staging_path: &Path,
    media_staging_dir: &Path,
    passphrase: &str,
) -> Result<u64, BackupError> {
    let meta = fs::metadata(input_path).map_err(|_| BackupError::Io)?;
    if meta.len() as usize > MAX_BACKUP_BYTES + HEADER_LEN + TAG_LEN {
        return Err(BackupError::TooLarge);
    }
    let archive = fs::read(input_path).map_err(|_| BackupError::Io)?;
    let (version, plaintext) = open_backup_bytes_with_version(&archive, passphrase)?;
    let (db_bytes, media_files) = if version == BACKUP_VERSION {
        unpack_portable_bundle(&plaintext)?
    } else {
        if !plaintext.starts_with(b"SQLite format 3\0") {
            return Err(BackupError::InvalidFormat);
        }
        (plaintext, Vec::new())
    };
    if let Some(parent) = staging_path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent).map_err(|_| BackupError::Io)?;
    }
    fs::write(staging_path, &db_bytes).map_err(|_| BackupError::Io)?;
    let _ = fs::remove_dir_all(media_staging_dir);
    for (rel, data) in media_files {
        if !is_safe_rel_media_path(&rel) {
            let _ = fs::remove_dir_all(media_staging_dir);
            return Err(BackupError::InvalidFormat);
        }
        let dest = media_staging_dir.join(&rel);
        if let Some(parent) = dest.parent() {
            fs::create_dir_all(parent).map_err(|_| {
                let _ = fs::remove_dir_all(media_staging_dir);
                BackupError::Io
            })?;
        }
        fs::write(&dest, &data).map_err(|_| {
            let _ = fs::remove_dir_all(media_staging_dir);
            BackupError::Io
        })?;
    }
    Ok(db_bytes.len() as u64)
}

/// Moves validated media files from `media_staging_dir` into the live `media_dir`
/// after a backup DB swap succeeds, then removes `media_staging_dir`.
pub fn promote_staged_media(media_staging_dir: &Path, media_dir: &Path) -> Result<(), BackupError> {
    if !media_staging_dir.is_dir() {
        return Ok(());
    }
    copy_dir_recursive(media_staging_dir, media_dir)?;
    let _ = fs::remove_dir_all(media_staging_dir);
    Ok(())
}

fn copy_dir_recursive(src: &Path, dst: &Path) -> Result<(), BackupError> {
    fs::create_dir_all(dst).map_err(|_| BackupError::Io)?;
    for entry in fs::read_dir(src).map_err(|_| BackupError::Io)? {
        let entry = entry.map_err(|_| BackupError::Io)?;
        if entry.file_type().map_err(|_| BackupError::Io)?.is_symlink() {
            return Err(BackupError::InvalidPath);
        }
        let from = entry.path();
        let to = dst.join(entry.file_name());
        if from.is_dir() {
            copy_dir_recursive(&from, &to)?;
        } else {
            fs::copy(&from, &to).map_err(|_| BackupError::Io)?;
        }
    }
    Ok(())
}

fn fill_random(buf: &mut [u8]) -> Result<(), BackupError> {
    let st = unsafe {
        BCryptGenRandom(
            null_mut(),
            buf.as_mut_ptr(),
            buf.len() as u32,
            BCRYPT_USE_SYSTEM_PREFERRED_RNG,
        )
    };
    if st == 0 {
        Ok(())
    } else {
        Err(BackupError::CryptoFailed)
    }
}

fn derive_pbkdf2_key(
    passphrase: &[u8],
    salt: &[u8],
    iterations: u32,
) -> Result<[u8; KEY_LEN], BackupError> {
    let mut prf: BCRYPT_ALG_HANDLE = null_mut();
    let st = unsafe {
        BCryptOpenAlgorithmProvider(
            &mut prf,
            BCRYPT_SHA256_ALGORITHM,
            null(),
            BCRYPT_ALG_HANDLE_HMAC_FLAG,
        )
    };
    if st != 0 || prf.is_null() {
        return Err(BackupError::CryptoFailed);
    }
    let mut key = [0u8; KEY_LEN];
    let dst = unsafe {
        BCryptDeriveKeyPBKDF2(
            prf,
            passphrase.as_ptr(),
            passphrase.len() as u32,
            salt.as_ptr(),
            salt.len() as u32,
            u64::from(iterations),
            key.as_mut_ptr(),
            key.len() as u32,
            0,
        )
    };
    unsafe { BCryptCloseAlgorithmProvider(prf, 0) };
    if dst == 0 {
        Ok(key)
    } else {
        key.fill(0);
        Err(BackupError::CryptoFailed)
    }
}

fn open_aes_gcm(
    key_bytes: &[u8; KEY_LEN],
) -> Result<(BCRYPT_ALG_HANDLE, BCRYPT_KEY_HANDLE), BackupError> {
    let mut alg: BCRYPT_ALG_HANDLE = null_mut();
    if unsafe { BCryptOpenAlgorithmProvider(&mut alg, BCRYPT_AES_ALGORITHM, null(), 0) } != 0
        || alg.is_null()
    {
        return Err(BackupError::CryptoFailed);
    }
    let mode_w: Vec<u16> = {
        let mut v = Vec::new();
        let mut p = BCRYPT_CHAIN_MODE_GCM;
        unsafe {
            while *p != 0 {
                v.push(*p);
                p = p.add(1);
            }
        }
        v.push(0);
        v
    };
    if unsafe {
        BCryptSetProperty(
            alg,
            BCRYPT_CHAINING_MODE,
            mode_w.as_ptr().cast(),
            (mode_w.len() * 2) as u32,
            0,
        )
    } != 0
    {
        unsafe { BCryptCloseAlgorithmProvider(alg, 0) };
        return Err(BackupError::CryptoFailed);
    }
    let mut key: BCRYPT_KEY_HANDLE = null_mut();
    if unsafe {
        BCryptGenerateSymmetricKey(
            alg,
            &mut key,
            null_mut(),
            0,
            key_bytes.as_ptr(),
            key_bytes.len() as u32,
            0,
        )
    } != 0
        || key.is_null()
    {
        unsafe { BCryptCloseAlgorithmProvider(alg, 0) };
        return Err(BackupError::CryptoFailed);
    }
    Ok((alg, key))
}

fn aes_gcm_encrypt(
    key_bytes: &[u8; KEY_LEN],
    nonce: &[u8; NONCE_LEN],
    aad: &[u8],
    plaintext: &[u8],
) -> Result<(Vec<u8>, [u8; TAG_LEN]), BackupError> {
    let (alg, key) = open_aes_gcm(key_bytes)?;
    let mut tag = [0u8; TAG_LEN];
    let mut info: BCRYPT_AUTHENTICATED_CIPHER_MODE_INFO = unsafe { std::mem::zeroed() };
    info.cbSize = std::mem::size_of::<BCRYPT_AUTHENTICATED_CIPHER_MODE_INFO>() as u32;
    info.dwInfoVersion = 1;
    info.pbNonce = nonce.as_ptr().cast_mut();
    info.cbNonce = nonce.len() as u32;
    info.pbAuthData = aad.as_ptr().cast_mut();
    info.cbAuthData = aad.len() as u32;
    info.pbTag = tag.as_mut_ptr();
    info.cbTag = tag.len() as u32;

    let mut ciphertext = vec![0u8; plaintext.len()];
    let mut out_len = 0u32;
    let st = unsafe {
        BCryptEncrypt(
            key,
            plaintext.as_ptr(),
            plaintext.len() as u32,
            (&mut info as *mut BCRYPT_AUTHENTICATED_CIPHER_MODE_INFO).cast(),
            null_mut(),
            0,
            ciphertext.as_mut_ptr(),
            ciphertext.len() as u32,
            &mut out_len,
            0,
        )
    };
    unsafe {
        BCryptDestroyKey(key);
        BCryptCloseAlgorithmProvider(alg, 0);
    }
    if st != 0 {
        return Err(BackupError::CryptoFailed);
    }
    ciphertext.truncate(out_len as usize);
    Ok((ciphertext, tag))
}

fn aes_gcm_decrypt(
    key_bytes: &[u8; KEY_LEN],
    nonce: &[u8; NONCE_LEN],
    aad: &[u8],
    ciphertext: &[u8],
    tag: &[u8; TAG_LEN],
) -> Result<Vec<u8>, BackupError> {
    let (alg, key) = open_aes_gcm(key_bytes)?;
    let mut tag_buf = *tag;
    let mut info: BCRYPT_AUTHENTICATED_CIPHER_MODE_INFO = unsafe { std::mem::zeroed() };
    info.cbSize = std::mem::size_of::<BCRYPT_AUTHENTICATED_CIPHER_MODE_INFO>() as u32;
    info.dwInfoVersion = 1;
    info.pbNonce = nonce.as_ptr().cast_mut();
    info.cbNonce = nonce.len() as u32;
    info.pbAuthData = aad.as_ptr().cast_mut();
    info.cbAuthData = aad.len() as u32;
    info.pbTag = tag_buf.as_mut_ptr();
    info.cbTag = tag_buf.len() as u32;

    let mut plaintext = vec![0u8; ciphertext.len()];
    let mut out_len = 0u32;
    let st = unsafe {
        BCryptDecrypt(
            key,
            ciphertext.as_ptr(),
            ciphertext.len() as u32,
            (&mut info as *mut BCRYPT_AUTHENTICATED_CIPHER_MODE_INFO).cast(),
            null_mut(),
            0,
            plaintext.as_mut_ptr(),
            plaintext.len() as u32,
            &mut out_len,
            0,
        )
    };
    unsafe {
        BCryptDestroyKey(key);
        BCryptCloseAlgorithmProvider(alg, 0);
    }
    if st != 0 {
        plaintext.fill(0);
        return Err(BackupError::AuthFailed);
    }
    plaintext.truncate(out_len as usize);
    Ok(plaintext)
}

#[cfg(test)]
mod path_safety_tests {
    use super::*;

    #[test]
    fn rejects_traversal_and_rooted_backup_media_paths() {
        assert!(is_safe_rel_media_path("ab/deadbeef.webp"));
        assert!(is_safe_rel_media_path("file.png"));
        assert!(!is_safe_rel_media_path(""));
        assert!(!is_safe_rel_media_path("../escape.png"));
        assert!(!is_safe_rel_media_path("ab/../../escape.png"));
        assert!(!is_safe_rel_media_path("/abs/path.png"));
        assert!(!is_safe_rel_media_path("C:\\Windows\\system32"));
        assert!(!is_safe_rel_media_path("bad\0name.png"));
        assert!(!is_safe_rel_media_path("a\\b.png"));
        assert!(!is_safe_rel_media_path(&"a".repeat(241)));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encrypted_roundtrip_wrong_password_and_tamper_rejected() {
        let payload = b"SQLite format 3\0mock-db-bytes-for-clipvaz-backup";
        let sealed = seal_backup_bytes(payload, "correct-horse-battery").expect("seal");
        assert!(sealed.starts_with(BACKUP_MAGIC));
        assert!(!sealed.windows(payload.len()).any(|w| w == payload));

        let opened = open_backup_bytes(&sealed, "correct-horse-battery").expect("open");
        assert_eq!(opened.as_slice(), payload);

        // Wrong password fails auth tag cleanly.
        assert_eq!(
            open_backup_bytes(&sealed, "wrong-passphrase-123"),
            Err(BackupError::AuthFailed)
        );

        // 1-byte tamper in ciphertext fails auth tag.
        let mut tampered = sealed.clone();
        let last = tampered.len() - 1;
        tampered[last] ^= 0x01;
        assert_eq!(
            open_backup_bytes(&tampered, "correct-horse-battery"),
            Err(BackupError::AuthFailed)
        );

        // Weak passphrase rejected.
        assert_eq!(
            seal_backup_bytes(payload, "short"),
            Err(BackupError::WeakPassphrase)
        );

        // Portable bundle roundtrip & path-traversal rejection.
        let dir = std::env::temp_dir().join(format!("clipvaz-bk-media-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("ab")).expect("mkdir");
        fs::write(dir.join("ab").join("sample.webp"), b"WEBPDATA").expect("write");
        let packed = pack_portable_bundle(payload, &dir).expect("pack");
        let (db_out, media_out) = unpack_portable_bundle(&packed).expect("unpack");
        assert_eq!(db_out.as_slice(), payload);
        assert_eq!(media_out.len(), 1);
        assert_eq!(media_out[0].0, "ab/sample.webp");
        assert_eq!(media_out[0].1, b"WEBPDATA");
        assert!(!is_safe_rel_media_path("../escape.db"));
        assert!(!is_safe_rel_media_path("C:/abs.db"));
        let _ = fs::remove_dir_all(&dir);
    }
}
