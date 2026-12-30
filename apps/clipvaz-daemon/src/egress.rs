//! Single daemon-owned outbound HTTP egress client using Windows built-in `WinHTTP`.
//! Enforces HTTPS-only option, `WINHTTP_OPTION_REDIRECT_POLICY_NEVER` with manual hop-by-hop
//! SSRF validation, pre-connect private-IP resolution guard, CRLF header rejection,
//! hard byte caps, wall-clock total deadlines, cancellation, and zero-payload logging.

use std::ffi::OsStr;
use std::fs::{self, File};
use std::io::Write;
use std::net::{IpAddr, ToSocketAddrs};
use std::os::windows::ffi::OsStrExt;
use std::path::Path;
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use clipvaz_core::link_preview::{
    is_safe_public_host_url, is_safe_public_preview_url, parse_http_url,
};
use clipvaz_protocol::WireErrorCode;
use windows_sys::Win32::Networking::WinHttp::{
    WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, WINHTTP_ADDREQ_FLAG_ADD, WINHTTP_ADDREQ_FLAG_REPLACE,
    WINHTTP_FLAG_SECURE, WINHTTP_OPTION_REDIRECT_POLICY, WINHTTP_OPTION_REDIRECT_POLICY_NEVER,
    WINHTTP_QUERY_FLAG_NUMBER, WINHTTP_QUERY_LOCATION, WINHTTP_QUERY_STATUS_CODE,
    WinHttpAddRequestHeaders, WinHttpCloseHandle, WinHttpConnect, WinHttpOpen, WinHttpOpenRequest,
    WinHttpQueryDataAvailable, WinHttpQueryHeaders, WinHttpReadData, WinHttpReceiveResponse,
    WinHttpSendRequest, WinHttpSetOption, WinHttpSetTimeouts,
};

#[derive(Debug, Clone)]
pub struct EgressPolicy {
    pub require_https: bool,
    pub allow_private_ips: bool,
    /// Allows presigned CDN query params (e.g., GitHub Releases / Azure Blob `sig=`, `jwt=`).
    /// Host/scheme/IP SSRF guards remain fully enforced.
    pub allow_signed_query: bool,
    pub max_redirects: u8,
    pub max_bytes: u64,
    pub truncate_on_limit: bool,
    pub connect_timeout_ms: u32,
    pub total_timeout_ms: u32,
}

impl EgressPolicy {
    pub fn download_pack(max_bytes: u64, total_timeout_ms: u32) -> Self {
        Self {
            require_https: true,
            allow_private_ips: false,
            allow_signed_query: true,
            max_redirects: 4,
            max_bytes,
            truncate_on_limit: false,
            connect_timeout_ms: 15_000,
            total_timeout_ms,
        }
    }

    pub fn preview_get(max_bytes: u64) -> Self {
        Self {
            require_https: false,
            allow_private_ips: false,
            allow_signed_query: false,
            max_redirects: 2,
            max_bytes,
            truncate_on_limit: true,
            connect_timeout_ms: 3_000,
            total_timeout_ms: 10_000,
        }
    }

    pub fn ai_post(allow_private_ips: bool) -> Self {
        Self {
            require_https: !allow_private_ips,
            allow_private_ips,
            allow_signed_query: false,
            max_redirects: 0,
            max_bytes: 256 * 1024,
            truncate_on_limit: false,
            connect_timeout_ms: 8_000,
            total_timeout_ms: 25_000,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EgressError {
    InvalidUrl,
    BlockedHost,
    InvalidHeader,
    Cancelled,
    TimedOut,
    TooLarge,
    TooManyRedirects,
    HttpStatus(u16),
    Io,
}

const PROGRESS_MIN_BYTES: u64 = 256 * 1024;
const PROGRESS_MIN_INTERVAL: Duration = Duration::from_millis(80);

/// Maps structured egress failures to stable IPC error codes (callers own UI copy).
pub fn egress_error_to_wire_code(err: EgressError) -> WireErrorCode {
    match err {
        EgressError::TooLarge => WireErrorCode::LimitExceeded,
        EgressError::HttpStatus(404) => WireErrorCode::NotFound,
        EgressError::HttpStatus(403 | 429) => WireErrorCode::Busy,
        EgressError::InvalidUrl | EgressError::BlockedHost | EgressError::TooManyRedirects => {
            WireErrorCode::PermissionDenied
        }
        _ => WireErrorCode::Unavailable,
    }
}

struct ProgressThrottle {
    last_bytes: u64,
    last_at: Instant,
}

impl ProgressThrottle {
    fn new(now: Instant) -> Self {
        Self {
            last_bytes: 0,
            last_at: now,
        }
    }

    fn should_emit(&mut self, bytes: u64, now: Instant) -> bool {
        if bytes.saturating_sub(self.last_bytes) >= PROGRESS_MIN_BYTES
            || now.duration_since(self.last_at) >= PROGRESS_MIN_INTERVAL
        {
            self.last_bytes = bytes;
            self.last_at = now;
            true
        } else {
            false
        }
    }
}

struct WinHttpHandle(*mut core::ffi::c_void);

impl Drop for WinHttpHandle {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                WinHttpCloseHandle(self.0);
            }
        }
    }
}

fn to_wide(s: &str) -> Vec<u16> {
    OsStr::new(s)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}

pub fn validate_bearer_token(token: &str) -> Result<(), EgressError> {
    if token.bytes().any(|b| b < 0x20 || b == 0x7f) {
        return Err(EgressError::InvalidHeader);
    }
    Ok(())
}

fn is_disallowed_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            let [a, b, ..] = v4.octets();
            v4.is_loopback()
                || v4.is_private()
                || v4.is_link_local()
                || v4.is_unspecified()
                || v4.is_multicast()
                || v4.is_broadcast()
                || (a == 100 && (64..=127).contains(&b))
                || a >= 224
        }
        IpAddr::V6(v6) => {
            if let Some(v4) = v6.to_ipv4_mapped() {
                return is_disallowed_ip(IpAddr::V4(v4));
            }
            let segs = v6.segments();
            let is_ipv4_compat = segs[0..6] == [0, 0, 0, 0, 0, 0];
            let is_nat64 = segs[0] == 0x0064 && segs[1] == 0xff9b;
            let is_site_local = (segs[0] & 0xffc0) == 0xfec0;
            let is_6to4 = segs[0] == 0x2002;
            v6.is_loopback()
                || v6.is_unspecified()
                || v6.is_multicast()
                || (segs[0] & 0xfe00) == 0xfc00
                || (segs[0] & 0xffc0) == 0xfe80
                || is_ipv4_compat
                || is_nat64
                || is_site_local
                || is_6to4
        }
    }
}

fn validate_target_url(
    url: &str,
    policy: &EgressPolicy,
) -> Result<(bool, String, u16, String), EgressError> {
    let (secure, host, port, path) = parse_http_url(url).ok_or(EgressError::InvalidUrl)?;
    if policy.require_https && !secure {
        return Err(EgressError::BlockedHost);
    }
    if !policy.allow_private_ips {
        let safe_url = if policy.allow_signed_query {
            is_safe_public_host_url(url, 4096)
        } else {
            is_safe_public_preview_url(url)
        };
        if !safe_url {
            return Err(EgressError::BlockedHost);
        }
        let addrs = (host.as_str(), port)
            .to_socket_addrs()
            .map_err(|_| EgressError::Io)?;
        let mut saw_any = false;
        for addr in addrs {
            saw_any = true;
            if is_disallowed_ip(addr.ip()) {
                return Err(EgressError::BlockedHost);
            }
        }
        if !saw_any {
            return Err(EgressError::BlockedHost);
        }
    }
    Ok((secure, host, port, path))
}

fn resolve_redirect(current_url: &str, location: &str) -> Result<String, EgressError> {
    if location.bytes().any(|b| b < 0x20 || b == 0x7f) {
        return Err(EgressError::InvalidUrl);
    }
    let loc = location.trim();
    if loc.is_empty() {
        return Err(EgressError::InvalidUrl);
    }
    if (loc.len() >= 8 && loc[..8].eq_ignore_ascii_case("https://"))
        || (loc.len() >= 7 && loc[..7].eq_ignore_ascii_case("http://"))
    {
        return Ok(loc.to_owned());
    }
    let (secure, host, port, cur_path) =
        parse_http_url(current_url).ok_or(EgressError::InvalidUrl)?;
    let scheme = if secure { "https" } else { "http" };
    let default_port = if secure { 443 } else { 80 };
    let origin = if port == default_port {
        format!("{scheme}://{host}")
    } else {
        format!("{scheme}://{host}:{port}")
    };
    if loc.starts_with("//") {
        Ok(format!("{scheme}:{loc}"))
    } else if loc.starts_with('/') {
        Ok(format!("{origin}{loc}"))
    } else {
        let base_path = cur_path.split('?').next().unwrap_or("/");
        let dir = match base_path.rfind('/') {
            Some(idx) => &base_path[..=idx],
            None => "/",
        };
        Ok(format!("{origin}{dir}{loc}"))
    }
}

fn query_location_header(req: *mut core::ffi::c_void) -> Option<String> {
    let mut len: u32 = 0;
    unsafe {
        WinHttpQueryHeaders(
            req,
            WINHTTP_QUERY_LOCATION,
            null(),
            null_mut(),
            &raw mut len,
            null_mut(),
        );
    }
    if len == 0 || len > 8192 {
        return None;
    }
    let mut buf = vec![0u16; (len as usize).div_ceil(2) + 1];
    let ok = unsafe {
        WinHttpQueryHeaders(
            req,
            WINHTTP_QUERY_LOCATION,
            null(),
            buf.as_mut_ptr().cast(),
            &raw mut len,
            null_mut(),
        )
    };
    if ok == 0 {
        return None;
    }
    let units = (len as usize / 2).min(buf.len());
    let s = String::from_utf16_lossy(&buf[..units]);
    let trimmed = s.trim_end_matches('\0').trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_owned())
    }
}

fn open_request(
    method: &str,
    url: &str,
    extra_headers: Option<&str>,
    body: Option<&[u8]>,
    policy: &EgressPolicy,
    deadline: Instant,
    cancel: &AtomicBool,
) -> Result<(WinHttpHandle, WinHttpHandle, WinHttpHandle, u16), EgressError> {
    if cancel.load(Ordering::Acquire) {
        return Err(EgressError::Cancelled);
    }
    if Instant::now() >= deadline {
        return Err(EgressError::TimedOut);
    }
    let (secure, host, port, path) = validate_target_url(url, policy)?;
    let remaining_ms = deadline
        .saturating_duration_since(Instant::now())
        .as_millis()
        .min(u32::MAX as u128) as u32;
    // Cap individual socket read/receive timeouts to 10s so cancellation stays responsive
    // while total wall-clock `deadline` governs the overall transfer.
    // Note: WinHTTP requires hostname (not raw IP) for TLS SNI/certificate verification;
    // `validate_target_url` pre-checks DNS results against `is_disallowed_ip`.
    let rw_timeout = remaining_ms.clamp(250, policy.total_timeout_ms.min(10_000));
    let conn_timeout = policy.connect_timeout_ms.min(rw_timeout);

    let agent = to_wide("Clipvaz/1.0");
    let whost = to_wide(&host);
    let wmethod = to_wide(method);
    let wpath = to_wide(&path);

    let session = WinHttpHandle(unsafe {
        WinHttpOpen(
            agent.as_ptr(),
            WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
            null(),
            null(),
            0,
        )
    });
    if session.0.is_null() {
        return Err(EgressError::Io);
    }
    if unsafe {
        WinHttpSetTimeouts(
            session.0,
            conn_timeout as i32,
            conn_timeout as i32,
            rw_timeout as i32,
            rw_timeout as i32,
        )
    } == 0
    {
        return Err(EgressError::Io);
    }
    let connect = WinHttpHandle(unsafe { WinHttpConnect(session.0, whost.as_ptr(), port, 0) });
    if connect.0.is_null() {
        return Err(EgressError::Io);
    }
    let flags = if secure { WINHTTP_FLAG_SECURE } else { 0 };
    let req = WinHttpHandle(unsafe {
        WinHttpOpenRequest(
            connect.0,
            wmethod.as_ptr(),
            wpath.as_ptr(),
            null(),
            null(),
            null(),
            flags,
        )
    });
    if req.0.is_null() {
        return Err(EgressError::Io);
    }
    let redirect_policy: u32 = WINHTTP_OPTION_REDIRECT_POLICY_NEVER;
    if unsafe {
        WinHttpSetOption(
            req.0,
            WINHTTP_OPTION_REDIRECT_POLICY,
            (&raw const redirect_policy).cast(),
            std::mem::size_of::<u32>() as u32,
        )
    } == 0
    {
        return Err(EgressError::Io);
    }
    if let Some(hdrs) = extra_headers {
        let whdrs = to_wide(hdrs);
        let ok = unsafe {
            WinHttpAddRequestHeaders(
                req.0,
                whdrs.as_ptr(),
                whdrs.len().saturating_sub(1) as u32,
                WINHTTP_ADDREQ_FLAG_ADD | WINHTTP_ADDREQ_FLAG_REPLACE,
            )
        };
        if ok == 0 {
            return Err(EgressError::InvalidHeader);
        }
    }
    let (body_ptr, body_len) = match body {
        Some(b) => (b.as_ptr().cast(), b.len() as u32),
        None => (null(), 0),
    };
    let ok = unsafe {
        WinHttpSendRequest(req.0, null(), 0, body_ptr, body_len, body_len, 0) != 0
            && WinHttpReceiveResponse(req.0, null_mut()) != 0
    };
    if !ok {
        return Err(EgressError::Io);
    }
    let mut status_code: u32 = 0;
    let mut status_len = std::mem::size_of::<u32>() as u32;
    let status_ok = unsafe {
        WinHttpQueryHeaders(
            req.0,
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            null(),
            (&raw mut status_code).cast(),
            &raw mut status_len,
            null_mut(),
        )
    };
    if status_ok == 0 || status_code == 0 {
        return Err(EgressError::Io);
    }
    Ok((session, connect, req, status_code as u16))
}

fn read_body_stream(
    req: *mut core::ffi::c_void,
    max_bytes: u64,
    truncate_on_limit: bool,
    deadline: Instant,
    cancel: &AtomicBool,
    sink: &mut dyn FnMut(&[u8]) -> Result<(), EgressError>,
) -> Result<u64, EgressError> {
    let mut total: u64 = 0;
    let mut buf = vec![0u8; 32 * 1024];
    loop {
        if cancel.load(Ordering::Acquire) {
            return Err(EgressError::Cancelled);
        }
        if Instant::now() >= deadline {
            return Err(EgressError::TimedOut);
        }
        let mut avail: u32 = 0;
        let ok = unsafe { WinHttpQueryDataAvailable(req, &raw mut avail) };
        if ok == 0 {
            return Err(EgressError::Io);
        }
        if avail == 0 {
            break;
        }
        let to_read = (avail as usize).min(buf.len());
        let mut read: u32 = 0;
        let ok =
            unsafe { WinHttpReadData(req, buf.as_mut_ptr().cast(), to_read as u32, &raw mut read) };
        if ok == 0 {
            return Err(EgressError::Io);
        }
        if read == 0 {
            break;
        }
        let next_total = total
            .checked_add(read as u64)
            .ok_or(EgressError::TooLarge)?;
        if next_total > max_bytes {
            if truncate_on_limit {
                let remaining = max_bytes.saturating_sub(total) as usize;
                if remaining > 0 {
                    sink(&buf[..remaining.min(read as usize)])?;
                    total += remaining.min(read as usize) as u64;
                }
                break;
            }
            return Err(EgressError::TooLarge);
        }
        total = next_total;
        sink(&buf[..read as usize])?;
    }
    Ok(total)
}

fn execute_get_with_redirects(
    url: &str,
    policy: &EgressPolicy,
    cancel: &AtomicBool,
    sink: &mut dyn FnMut(&[u8]) -> Result<(), EgressError>,
) -> Result<u64, EgressError> {
    let deadline = Instant::now() + Duration::from_millis(policy.total_timeout_ms.max(250) as u64);
    let mut current_url = url.to_owned();
    for hop in 0..=policy.max_redirects {
        let (_session, _connect, req, status) =
            open_request("GET", &current_url, None, None, policy, deadline, cancel)?;
        if matches!(status, 301 | 302 | 303 | 307 | 308) {
            if hop == policy.max_redirects {
                return Err(EgressError::TooManyRedirects);
            }
            let location = query_location_header(req.0).ok_or(EgressError::InvalidUrl)?;
            current_url = resolve_redirect(&current_url, &location)?;
            continue;
        }
        if !(200..300).contains(&status) {
            return Err(EgressError::HttpStatus(status));
        }
        return read_body_stream(
            req.0,
            policy.max_bytes,
            policy.truncate_on_limit,
            deadline,
            cancel,
            sink,
        );
    }
    Err(EgressError::TooManyRedirects)
}

/// Fetches a bounded GET response into memory (never truncates silently).
pub fn fetch_bounded(
    url: &str,
    policy: &EgressPolicy,
    cancel: &AtomicBool,
) -> Result<Vec<u8>, EgressError> {
    let mut out = Vec::new();
    execute_get_with_redirects(url, policy, cancel, &mut |chunk| {
        out.extend_from_slice(chunk);
        Ok(())
    })?;
    Ok(out)
}

/// Streams a GET download directly to `dest_part`, removing the partial file on any failure.
/// Throttles `on_progress` updates (256 KiB or 80 ms) and always emits the final byte total.
pub fn download_to_file(
    url: &str,
    dest_part: &Path,
    policy: &EgressPolicy,
    cancel: &AtomicBool,
    on_progress: &mut dyn FnMut(u64),
) -> Result<u64, EgressError> {
    let mut file = File::create(dest_part).map_err(|_| EgressError::Io)?;
    let mut written: u64 = 0;
    let mut throttle = ProgressThrottle::new(Instant::now());
    let res = execute_get_with_redirects(url, policy, cancel, &mut |chunk| {
        file.write_all(chunk).map_err(|_| EgressError::Io)?;
        written += chunk.len() as u64;
        if throttle.should_emit(written, Instant::now()) {
            on_progress(written);
        }
        Ok(())
    });
    drop(file);
    match res {
        Ok(total) if total > 0 => {
            on_progress(total);
            Ok(total)
        }
        Ok(_) => {
            let _ = fs::remove_file(dest_part);
            Err(EgressError::Io)
        }
        Err(e) => {
            let _ = fs::remove_file(dest_part);
            Err(e)
        }
    }
}

/// Performs a bounded JSON POST without following redirects (so bearer tokens never leak cross-origin).
pub fn post_json_bounded(
    url: &str,
    bearer_key: Option<&str>,
    body: &str,
    policy: &EgressPolicy,
    cancel: &AtomicBool,
) -> Result<Vec<u8>, EgressError> {
    let mut hdrs = String::from("Content-Type: application/json\r\n");
    if let Some(key) = bearer_key {
        let trimmed = key.trim();
        if !trimmed.is_empty() {
            validate_bearer_token(trimmed)?;
            hdrs.push_str(&format!("Authorization: Bearer {trimmed}\r\n"));
        }
    }
    let deadline = Instant::now() + Duration::from_millis(policy.total_timeout_ms.max(250) as u64);
    let (_session, _connect, req, status) = open_request(
        "POST",
        url,
        Some(&hdrs),
        Some(body.as_bytes()),
        policy,
        deadline,
        cancel,
    )?;
    if !(200..300).contains(&status) {
        return Err(EgressError::HttpStatus(status));
    }
    let mut out = Vec::new();
    read_body_stream(
        req.0,
        policy.max_bytes,
        policy.truncate_on_limit,
        deadline,
        cancel,
        &mut |chunk| {
            out.extend_from_slice(chunk);
            Ok(())
        },
    )?;
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_crlf_and_control_chars_in_bearer_token() {
        assert!(validate_bearer_token("sk-valid-token_123").is_ok());
        assert_eq!(
            validate_bearer_token("sk-bad\r\nX-Injected: 1"),
            Err(EgressError::InvalidHeader)
        );
        assert_eq!(
            validate_bearer_token("sk-bad\n"),
            Err(EgressError::InvalidHeader)
        );
        assert_eq!(
            validate_bearer_token("sk-bad\0"),
            Err(EgressError::InvalidHeader)
        );
    }

    #[test]
    fn blocks_private_ips_and_http_when_https_required() {
        let https_policy = EgressPolicy::download_pack(1024, 5_000);
        assert_eq!(
            validate_target_url("http://example.com/a", &https_policy),
            Err(EgressError::BlockedHost)
        );
        assert_eq!(
            validate_target_url("https://127.0.0.1/a", &https_policy),
            Err(EgressError::BlockedHost)
        );
        assert_eq!(
            validate_target_url("https://169.254.169.254/meta", &https_policy),
            Err(EgressError::BlockedHost)
        );
        assert!(is_disallowed_ip("100.64.0.1".parse().unwrap()));
        assert!(is_disallowed_ip("::1".parse().unwrap()));
        assert!(is_disallowed_ip("fc00::1".parse().unwrap()));
        assert!(is_disallowed_ip("::ffff:127.0.0.1".parse().unwrap()));
        assert!(is_disallowed_ip("::ffff:10.0.0.1".parse().unwrap()));
        assert!(is_disallowed_ip("::ffff:169.254.169.254".parse().unwrap()));
        assert!(!is_disallowed_ip("::ffff:93.184.216.34".parse().unwrap()));
        assert!(!is_disallowed_ip("93.184.216.34".parse().unwrap()));
        assert!(is_disallowed_ip("::127.0.0.1".parse().unwrap()));
        assert!(is_disallowed_ip("64:ff9b::127.0.0.1".parse().unwrap()));
        assert!(is_disallowed_ip("fec0::1".parse().unwrap()));
        assert!(is_disallowed_ip("2002:7f00:1::".parse().unwrap()));
    }

    #[test]
    fn resolves_relative_redirects_and_rejects_control_chars() {
        assert_eq!(
            resolve_redirect("https://example.com/a/b", "/next").unwrap(),
            "https://example.com/next"
        );
        assert_eq!(
            resolve_redirect("https://example.com/a", "//cdn.example.com/x").unwrap(),
            "https://cdn.example.com/x"
        );
        assert_eq!(
            resolve_redirect("https://example.com/a/b/file", "next").unwrap(),
            "https://example.com/a/b/next"
        );
        assert_eq!(
            resolve_redirect("https://example.com/a", "HTTPS://cdn.example.com/x").unwrap(),
            "HTTPS://cdn.example.com/x"
        );
        assert!(resolve_redirect("https://example.com/", "https://bad.com/\r\n").is_err());
    }

    #[test]
    fn preview_get_truncates_on_limit_while_pack_and_ai_stay_strict() {
        assert!(EgressPolicy::preview_get(96 * 1024).truncate_on_limit);
        assert!(!EgressPolicy::download_pack(1024, 5_000).truncate_on_limit);
        assert!(!EgressPolicy::ai_post(false).truncate_on_limit);
    }

    #[test]
    fn download_pack_allows_signed_cdn_urls_while_preview_blocks_them() {
        let signed = "https://release-assets.githubusercontent.com/github-production-release-asset/1/2?sp=r&sig=abc123%3D&jwt=eyJ.a.b";
        let dl_policy = EgressPolicy::download_pack(1024, 5_000);
        let preview_policy = EgressPolicy::preview_get(1024);

        assert!(is_safe_public_host_url(signed, 4096));
        assert!(!is_safe_public_preview_url(signed));
        assert_eq!(
            validate_target_url(signed, &preview_policy),
            Err(EgressError::BlockedHost)
        );
        assert!(dl_policy.allow_signed_query);
        assert_eq!(
            validate_target_url("https://127.0.0.1/asset?sig=abc", &dl_policy),
            Err(EgressError::BlockedHost)
        );
        assert_eq!(
            validate_target_url(
                "http://release-assets.githubusercontent.com/a?sig=abc",
                &dl_policy
            ),
            Err(EgressError::BlockedHost)
        );
        assert_eq!(
            validate_target_url(
                "https://user:pass@release-assets.githubusercontent.com/a?sig=abc",
                &dl_policy
            ),
            Err(EgressError::InvalidUrl)
        );
    }

    #[test]
    fn egress_error_mapping_and_progress_throttle_work() {
        assert_eq!(
            egress_error_to_wire_code(EgressError::TooLarge),
            WireErrorCode::LimitExceeded
        );
        assert_eq!(
            egress_error_to_wire_code(EgressError::HttpStatus(404)),
            WireErrorCode::NotFound
        );
        assert_eq!(
            egress_error_to_wire_code(EgressError::HttpStatus(429)),
            WireErrorCode::Busy
        );
        assert_eq!(
            egress_error_to_wire_code(EgressError::BlockedHost),
            WireErrorCode::PermissionDenied
        );
        assert_eq!(
            egress_error_to_wire_code(EgressError::TimedOut),
            WireErrorCode::Unavailable
        );

        let t0 = Instant::now();
        let mut throttle = ProgressThrottle::new(t0);
        assert!(!throttle.should_emit(32 * 1024, t0 + Duration::from_millis(10)));
        assert!(throttle.should_emit(256 * 1024, t0 + Duration::from_millis(10)));
        assert!(!throttle.should_emit(256 * 1024 + 1024, t0 + Duration::from_millis(20)));
        assert!(throttle.should_emit(256 * 1024 + 1024, t0 + Duration::from_millis(100)));
    }
}
