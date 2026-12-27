//! Ephemeral on-demand LAN QR Share server (`qrcp` + `dufs` blueprint).
//! - Pure `std::net::TcpListener`: 0 Tokio, 0 Hyper, 0 extra crates, 0 idle threads/sockets.
//! - 128-bit random one-shot URL token, 180 s TTL, auto-shutdown on transfer completion or stop.
//! - Send mode: supports `Range: bytes=start-end` (`206 Partial Content`), `?hash` (`BLAKE3`),
//!   and automatic `build_stored_zip` bundling for multi-file `CF_HDROP` clips.
//! - Receive mode: embedded mobile HTML page + bounded 25 MiB `POST` upload.

use std::io::{Read, Write};
use std::net::{IpAddr, Ipv4Addr, TcpListener, TcpStream, UdpSocket};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use clipvaz_protocol::{LanShareMode, LanTransferProgressDto};
use windows_sys::Win32::Security::Cryptography::{
    BCRYPT_USE_SYSTEM_PREFERRED_RNG, BCryptGenRandom,
};

/// Default ephemeral server lifetime before automatic shutdown (seconds).
pub const LAN_SHARE_TTL_SECS: u64 = 300;
/// Maximum allowed TTL extension window from now (seconds).
pub const MAX_LAN_SHARE_TTL_SECS: u64 = 900;
/// Maximum items accepted in a single Receive session before requiring a new session.
pub const MAX_RECEIVE_ITEMS_PER_SESSION: u32 = 32;
/// Maximum HTTP request header bytes accepted (prevents slowloris/header flooding).
const MAX_HEADER_BYTES: usize = 8 * 1024;
const SECURITY_HEADERS: &str = "\
X-Content-Type-Options: nosniff\r\n\
X-Frame-Options: DENY\r\n\
Cache-Control: no-store\r\n\
Referrer-Policy: no-referrer\r\n";

/// Maximum upload payload size accepted in Receive mode (25 MiB).
pub const MAX_RECEIVE_UPLOAD_BYTES: usize = 25 * 1024 * 1024;
/// Maximum file size served in Send mode (100 MiB, matching `zip_write`).
pub const MAX_SEND_PAYLOAD_BYTES: usize = 100 * 1024 * 1024;
/// Socket read/write timeout per connection.
const SOCKET_IO_TIMEOUT: Duration = Duration::from_secs(5);
/// Hard wall-clock deadline for a single HTTP request (prevents Slowloris drip attacks).
const MAX_REQUEST_DURATION: Duration = Duration::from_secs(30);
/// Hard wall-clock deadline for receiving a mobile upload (up to 25 MiB over Wi-Fi).
const MAX_RECEIVE_DURATION: Duration = Duration::from_secs(60);
/// Maximum concurrent worker threads for Receive mode (prevents preconnect/favicon head-of-line blocking).
const MAX_RECEIVE_CONNS: usize = 8;
/// Initial receive buffer capacity before incremental growth (avoids blind 25 MiB pre-alloc).
const INITIAL_BODY_CAP: usize = 64 * 1024;

const RECEIVE_HTML: &str = include_str!("lan_receive.html");

/// Snapshot of the current ephemeral LAN share state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LanShareSnapshot {
    pub active: bool,
    pub mode: Option<LanShareMode>,
    pub url: Option<String>,
    pub expires_at_ms: Option<i64>,
    pub transfer_count: u32,
    pub active_upload: Option<LanTransferProgressDto>,
}

/// Prepared payload for Send mode.
#[derive(Debug, Clone)]
pub struct LanSendPayload {
    pub filename: String,
    pub content_type: String,
    pub bytes: Vec<u8>,
    pub blake3_hex: String,
}

impl LanSendPayload {
    pub fn from_bytes(
        filename: impl Into<String>,
        content_type: impl Into<String>,
        bytes: Vec<u8>,
    ) -> Option<Self> {
        if bytes.is_empty() || bytes.len() > MAX_SEND_PAYLOAD_BYTES {
            return None;
        }
        let blake3_hex = blake3::hash(&bytes).to_hex().to_string();
        Some(Self {
            filename: sanitize_header_filename(&filename.into()),
            content_type: content_type.into(),
            bytes,
            blake3_hex,
        })
    }
}

/// Payload received from a mobile browser in Receive mode.
#[derive(Debug, Clone)]
pub enum LanReceivedPayload {
    Text(String),
    Binary { filename: String, bytes: Vec<u8> },
}

struct ActiveSession {
    mode: LanShareMode,
    url: String,
    expires_at_ms: Arc<AtomicI64>,
    stop_flag: Arc<AtomicBool>,
    running: Arc<AtomicBool>,
    transfer_count: Arc<AtomicU32>,
    active_upload: Arc<Mutex<Option<LanTransferProgressDto>>>,
    handle: Option<JoinHandle<()>>,
}

use std::sync::atomic::AtomicI64;

/// Manages at most one active ephemeral LAN QR Share session inside the daemon.
#[derive(Default)]
pub struct LanShareManager {
    session: Mutex<Option<ActiveSession>>,
}

impl LanShareManager {
    /// Returns the current LAN share status (cleans up already-finished sessions).
    pub fn status(&self) -> LanShareSnapshot {
        let Ok(mut guard) = self.session.lock() else {
            return LanShareSnapshot {
                active: false,
                mode: None,
                url: None,
                expires_at_ms: None,
                transfer_count: 0,
                active_upload: None,
            };
        };
        if let Some(sess) = guard.as_mut() {
            let active = sess.running.load(Ordering::Acquire);
            let expires_at_ms = sess.expires_at_ms.load(Ordering::Acquire);
            let active_upload = sess.active_upload.lock().ok().and_then(|g| g.clone());
            let snap = LanShareSnapshot {
                active,
                mode: active.then_some(sess.mode),
                url: active.then(|| sess.url.clone()),
                expires_at_ms: active.then_some(expires_at_ms),
                transfer_count: sess.transfer_count.load(Ordering::Acquire),
                active_upload: active.then_some(active_upload).flatten(),
            };
            if !active {
                if let Some(h) = sess.handle.take() {
                    let _ = h.join();
                }
                *guard = None;
            }
            return snap;
        }
        LanShareSnapshot {
            active: false,
            mode: None,
            url: None,
            expires_at_ms: None,
            transfer_count: 0,
            active_upload: None,
        }
    }

    /// Extends the active Receive session TTL by `add_secs`, clamped to `MAX_LAN_SHARE_TTL_SECS`.
    pub fn extend_ttl(&self, add_secs: u64) -> Option<LanShareSnapshot> {
        let now_ms = unix_now_ms();
        let max_ms = now_ms.saturating_add((MAX_LAN_SHARE_TTL_SECS as i64) * 1_000);
        let add_ms = (add_secs.clamp(30, MAX_LAN_SHARE_TTL_SECS) as i64) * 1_000;
        {
            let guard = self.session.lock().ok()?;
            let sess = guard.as_ref()?;
            if !sess.running.load(Ordering::Acquire) {
                return None;
            }
            let cur = sess.expires_at_ms.load(Ordering::Acquire).max(now_ms);
            let next = cur.saturating_add(add_ms).min(max_ms);
            sess.expires_at_ms.store(next, Ordering::Release);
        }
        Some(self.status())
    }

    /// Stops any active LAN share session and joins its worker thread cleanly.
    pub fn stop(&self) {
        let mut old = {
            let Ok(mut guard) = self.session.lock() else {
                return;
            };
            guard.take()
        };
        if let Some(ref mut sess) = old {
            sess.stop_flag.store(true, Ordering::Release);
            if let Some(h) = sess.handle.take() {
                let _ = h.join();
            }
        }
    }

    /// Starts an ephemeral Send session serving `payload` at a random one-shot LAN URL.
    pub fn start_send(
        &self,
        payload: LanSendPayload,
        ttl_secs: u64,
    ) -> Result<LanShareSnapshot, &'static str> {
        self.stop();
        let host_ip = detect_lan_ipv4();
        let listener = TcpListener::bind((host_ip, 0))
            .or_else(|_| TcpListener::bind("0.0.0.0:0"))
            .map_err(|_| "failed to bind ephemeral port")?;
        let port = listener
            .local_addr()
            .map_err(|_| "failed to inspect bound port")?
            .port();
        listener
            .set_nonblocking(true)
            .map_err(|_| "failed to configure nonblocking listener")?;

        let token = generate_token_hex()?;
        let url = format!("http://{host_ip}:{port}/{token}");
        let ttl = ttl_secs.clamp(5, 600);
        let now_ms = unix_now_ms();
        let expires_at_ms = now_ms.saturating_add((ttl as i64) * 1_000);

        let stop_flag = Arc::new(AtomicBool::new(false));
        let running = Arc::new(AtomicBool::new(true));
        let transfer_count = Arc::new(AtomicU32::new(0));
        let expires_at_arc = Arc::new(AtomicI64::new(expires_at_ms));
        let active_upload = Arc::new(Mutex::new(None));

        let t_stop = Arc::clone(&stop_flag);
        let t_run = Arc::clone(&running);
        let t_count = Arc::clone(&transfer_count);
        let t_token = token.clone();
        let deadline = Instant::now() + Duration::from_secs(ttl);

        let handle = thread::Builder::new()
            .name("clipvaz-lan-send".to_owned())
            .spawn(move || {
                run_send_loop(listener, t_token, payload, deadline, t_stop, t_count);
                t_run.store(false, Ordering::Release);
            })
            .map_err(|_| "failed to spawn lan share thread")?;

        let snap = LanShareSnapshot {
            active: true,
            mode: Some(LanShareMode::Send),
            url: Some(url.clone()),
            expires_at_ms: Some(expires_at_ms),
            transfer_count: 0,
            active_upload: None,
        };
        if let Ok(mut guard) = self.session.lock() {
            *guard = Some(ActiveSession {
                mode: LanShareMode::Send,
                url,
                expires_at_ms: expires_at_arc,
                stop_flag,
                running,
                transfer_count,
                active_upload,
                handle: Some(handle),
            });
            Ok(snap)
        } else {
            stop_flag.store(true, Ordering::Release);
            let _ = handle.join();
            Err("lan share state unavailable")
        }
    }

    /// Starts an ephemeral Receive session accepting a mobile browser upload into `on_receive`.
    /// The callback returns `Ok(())` when committed or `Err(reason)` shown directly to the phone.
    pub fn start_receive<F>(
        &self,
        ttl_secs: u64,
        on_receive: F,
    ) -> Result<LanShareSnapshot, &'static str>
    where
        F: Fn(LanReceivedPayload) -> Result<(), &'static str> + Send + Sync + 'static,
    {
        self.stop();
        let host_ip = detect_lan_ipv4();
        let listener = TcpListener::bind((host_ip, 0))
            .or_else(|_| TcpListener::bind("0.0.0.0:0"))
            .map_err(|_| "failed to bind ephemeral port")?;
        let port = listener
            .local_addr()
            .map_err(|_| "failed to inspect bound port")?
            .port();
        listener
            .set_nonblocking(true)
            .map_err(|_| "failed to configure nonblocking listener")?;

        let token = generate_token_hex()?;
        let url = format!("http://{host_ip}:{port}/{token}");
        let ttl = ttl_secs.clamp(5, MAX_LAN_SHARE_TTL_SECS);
        let now_ms = unix_now_ms();
        let expires_at_ms = now_ms.saturating_add((ttl as i64) * 1_000);

        let stop_flag = Arc::new(AtomicBool::new(false));
        let running = Arc::new(AtomicBool::new(true));
        let transfer_count = Arc::new(AtomicU32::new(0));
        let expires_at_arc = Arc::new(AtomicI64::new(expires_at_ms));
        let active_upload: Arc<Mutex<Option<LanTransferProgressDto>>> = Arc::new(Mutex::new(None));

        let t_stop = Arc::clone(&stop_flag);
        let t_run = Arc::clone(&running);
        let t_count = Arc::clone(&transfer_count);
        let t_exp = Arc::clone(&expires_at_arc);
        let t_prog = Arc::clone(&active_upload);
        let t_token = token.clone();

        let handle = thread::Builder::new()
            .name("clipvaz-lan-recv".to_owned())
            .spawn(move || {
                run_receive_loop(
                    listener, t_token, t_exp, t_stop, t_count, t_prog, on_receive,
                );
                t_run.store(false, Ordering::Release);
            })
            .map_err(|_| "failed to spawn lan receive thread")?;

        let snap = LanShareSnapshot {
            active: true,
            mode: Some(LanShareMode::Receive),
            url: Some(url.clone()),
            expires_at_ms: Some(expires_at_ms),
            transfer_count: 0,
            active_upload: None,
        };
        if let Ok(mut guard) = self.session.lock() {
            *guard = Some(ActiveSession {
                mode: LanShareMode::Receive,
                url,
                expires_at_ms: expires_at_arc,
                stop_flag,
                running,
                transfer_count,
                active_upload,
                handle: Some(handle),
            });
            Ok(snap)
        } else {
            stop_flag.store(true, Ordering::Release);
            let _ = handle.join();
            Err("lan share state unavailable")
        }
    }
}

impl Drop for LanShareManager {
    fn drop(&mut self) {
        self.stop();
    }
}

fn run_send_loop(
    listener: TcpListener,
    token: String,
    payload: LanSendPayload,
    deadline: Instant,
    stop_flag: Arc<AtomicBool>,
    transfer_count: Arc<AtomicU32>,
) {
    let expected_path = format!("/{token}");
    let expected_hash_path = format!("/{token}?hash");
    while !stop_flag.load(Ordering::Acquire) && Instant::now() < deadline {
        match listener.accept() {
            Ok((mut stream, _)) => {
                let req_deadline = (Instant::now() + MAX_REQUEST_DURATION).min(deadline);
                let _ = stream.set_nonblocking(false);
                let _ = stream.set_read_timeout(Some(SOCKET_IO_TIMEOUT));
                let _ = stream.set_write_timeout(Some(SOCKET_IO_TIMEOUT));
                if handle_send_conn(
                    &mut stream,
                    &expected_path,
                    &expected_hash_path,
                    &payload,
                    &transfer_count,
                    req_deadline,
                    &stop_flag,
                ) {
                    // One-shot full transfer completed -> auto-shutdown.
                    break;
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                thread::sleep(Duration::from_millis(40));
            }
            Err(_) => break,
        }
    }
}

fn handle_send_conn(
    stream: &mut TcpStream,
    expected_path: &str,
    expected_hash_path: &str,
    payload: &LanSendPayload,
    transfer_count: &AtomicU32,
    req_deadline: Instant,
    stop_flag: &AtomicBool,
) -> bool {
    let Some(req) = read_http_head(stream, req_deadline, stop_flag) else {
        let _ = write_simple_response(stream, "400 Bad Request", "text/plain", b"Bad Request");
        return false;
    };
    if req.method != "GET" && req.method != "HEAD" {
        let _ = write_simple_response(
            stream,
            "405 Method Not Allowed",
            "text/plain",
            b"Method Not Allowed",
        );
        return false;
    }
    if req.path == expected_hash_path {
        let body = format!(
            "blake3:{}\nbytes:{}\nfilename:{}\n",
            payload.blake3_hex,
            payload.bytes.len(),
            payload.filename
        );
        let _ = write_simple_response(
            stream,
            "200 OK",
            "text/plain; charset=utf-8",
            if req.method == "HEAD" {
                b""
            } else {
                body.as_bytes()
            },
        );
        return false;
    }
    if req.path != expected_path {
        let _ = write_simple_response(stream, "404 Not Found", "text/plain", b"Not Found");
        return false;
    }

    let total = payload.bytes.len();
    if let Some(range_hdr) = req.header("range") {
        let Some((start, end_incl)) = parse_http_range(range_hdr, total) else {
            let hdr = format!(
                "HTTP/1.1 416 Range Not Satisfiable\r\nContent-Range: bytes */{total}\r\n{SECURITY_HEADERS}Connection: close\r\nContent-Length: 0\r\n\r\n"
            );
            let _ = stream.write_all(hdr.as_bytes());
            return false;
        };
        let slice = &payload.bytes[start..=end_incl];
        let hdr = format!(
            "HTTP/1.1 206 Partial Content\r\n\
             Content-Type: {}\r\n\
             Accept-Ranges: bytes\r\n\
             Content-Range: bytes {start}-{end_incl}/{total}\r\n\
             Content-Disposition: attachment; filename=\"{}\"\r\n\
             Content-Length: {}\r\n\
             {SECURITY_HEADERS}\
             Connection: close\r\n\r\n",
            payload.content_type,
            payload.filename,
            slice.len()
        );
        if stream.write_all(hdr.as_bytes()).is_ok()
            && (req.method == "HEAD" || write_body_chunked(stream, slice, req_deadline, stop_flag))
        {
            let _ = stream.flush();
            if end_incl + 1 == total && req.method == "GET" {
                transfer_count.fetch_add(1, Ordering::AcqRel);
                return true;
            }
        }
        return false;
    }

    let hdr = format!(
        "HTTP/1.1 200 OK\r\n\
         Content-Type: {}\r\n\
         Accept-Ranges: bytes\r\n\
         Content-Disposition: attachment; filename=\"{}\"\r\n\
         Content-Length: {total}\r\n\
         {SECURITY_HEADERS}\
         Connection: close\r\n\r\n",
        payload.content_type, payload.filename
    );
    if stream.write_all(hdr.as_bytes()).is_ok()
        && (req.method == "HEAD"
            || write_body_chunked(stream, &payload.bytes, req_deadline, stop_flag))
    {
        let _ = stream.flush();
        if req.method == "GET" {
            transfer_count.fetch_add(1, Ordering::AcqRel);
            return true;
        }
    }
    false
}

struct ActiveUploadGuard {
    slot: Arc<Mutex<Option<LanTransferProgressDto>>>,
    active: bool,
}

impl ActiveUploadGuard {
    fn new(slot: Arc<Mutex<Option<LanTransferProgressDto>>>) -> Self {
        Self {
            slot,
            active: false,
        }
    }

    fn update(&mut self, filename: &str, received_bytes: u64, total_bytes: u64) {
        self.active = true;
        if let Ok(mut g) = self.slot.lock() {
            *g = Some(LanTransferProgressDto {
                filename: filename.to_owned(),
                received_bytes,
                total_bytes,
            });
        }
    }
}

impl Drop for ActiveUploadGuard {
    fn drop(&mut self) {
        if self.active
            && let Ok(mut g) = self.slot.lock()
        {
            *g = None;
        }
    }
}

fn run_receive_loop<F>(
    listener: TcpListener,
    token: String,
    expires_at_ms: Arc<AtomicI64>,
    stop_flag: Arc<AtomicBool>,
    transfer_count: Arc<AtomicU32>,
    active_upload: Arc<Mutex<Option<LanTransferProgressDto>>>,
    on_receive: F,
) where
    F: Fn(LanReceivedPayload) -> Result<(), &'static str> + Send + Sync + 'static,
{
    let expected_path = format!("/{token}");
    let expected_status_path = format!("/{token}/status");
    let handler = Arc::new(on_receive);
    let active_conns = Arc::new(AtomicUsize::new(0));
    let mut workers: Vec<JoinHandle<()>> = Vec::new();

    while !stop_flag.load(Ordering::Acquire) {
        workers.retain(|h| !h.is_finished());
        let now_ms = unix_now_ms();
        let exp_ms = expires_at_ms.load(Ordering::Acquire);
        if now_ms >= exp_ms {
            stop_flag.store(true, Ordering::Release);
            break;
        }
        match listener.accept() {
            Ok((mut stream, _)) => {
                if active_conns.load(Ordering::Acquire) >= MAX_RECEIVE_CONNS {
                    let _ = stream.set_write_timeout(Some(Duration::from_millis(500)));
                    let _ = write_simple_response(
                        &mut stream,
                        "503 Service Unavailable",
                        "text/plain",
                        b"Server busy, please retry",
                    );
                    continue;
                }
                let rem_ms = (exp_ms - now_ms).max(1_000) as u64;
                let req_deadline =
                    Instant::now() + MAX_RECEIVE_DURATION.min(Duration::from_millis(rem_ms));
                let _ = stream.set_nonblocking(false);
                let _ = stream.set_read_timeout(Some(SOCKET_IO_TIMEOUT));
                let _ = stream.set_write_timeout(Some(SOCKET_IO_TIMEOUT));
                let path = expected_path.clone();
                let status_path = expected_status_path.clone();
                let t_count = Arc::clone(&transfer_count);
                let t_handler = Arc::clone(&handler);
                let t_stop = Arc::clone(&stop_flag);
                let t_exp = Arc::clone(&expires_at_ms);
                let t_prog = Arc::clone(&active_upload);
                let t_active = Arc::clone(&active_conns);
                t_active.fetch_add(1, Ordering::AcqRel);
                match thread::Builder::new()
                    .name("clipvaz-lan-conn".to_owned())
                    .spawn(move || {
                        handle_receive_conn(
                            &mut stream,
                            &path,
                            &status_path,
                            &t_count,
                            &t_exp,
                            t_prog,
                            t_handler.as_ref(),
                            req_deadline,
                            &t_stop,
                        );
                        t_active.fetch_sub(1, Ordering::AcqRel);
                    }) {
                    Ok(h) => workers.push(h),
                    Err(_) => {
                        active_conns.fetch_sub(1, Ordering::AcqRel);
                    }
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                thread::sleep(Duration::from_millis(25));
            }
            Err(_) => break,
        }
    }

    for h in workers {
        let _ = h.join();
    }
}

#[allow(clippy::too_many_arguments)]
fn handle_receive_conn<F>(
    stream: &mut TcpStream,
    expected_path: &str,
    expected_status_path: &str,
    transfer_count: &AtomicU32,
    expires_at_ms: &AtomicI64,
    active_upload: Arc<Mutex<Option<LanTransferProgressDto>>>,
    on_receive: &F,
    req_deadline: Instant,
    stop_flag: &AtomicBool,
) where
    F: Fn(LanReceivedPayload) -> Result<(), &'static str>,
{
    let Some(req) = read_http_head(stream, req_deadline, stop_flag) else {
        // Browsers routinely open and close speculative preconnect sockets with zero bytes.
        return;
    };
    let req_path = req.path.split('?').next().unwrap_or(&req.path);
    if req_path == "/favicon.ico" {
        let _ = write_empty_status(stream, "204 No Content", None);
        return;
    }
    let now_ms = unix_now_ms();
    let exp_ms = expires_at_ms.load(Ordering::Acquire);
    let is_expired = now_ms >= exp_ms;

    if req_path == expected_status_path && req.method == "GET" {
        if is_expired {
            let _ = write_simple_response(
                stream,
                "410 Gone",
                "application/json",
                br#"{"expired":true,"remaining_secs":0}"#,
            );
            return;
        }
        let rem_secs = ((exp_ms - now_ms).max(0)) / 1_000;
        let count = transfer_count.load(Ordering::Acquire);
        let body = format!(
            "{{\"expired\":false,\"remaining_secs\":{rem_secs},\"expires_at_ms\":{exp_ms},\"count\":{count}}}"
        );
        let _ = write_simple_response(stream, "200 OK", "application/json", body.as_bytes());
        return;
    }
    if req_path != expected_path {
        let _ = write_simple_response(stream, "404 Not Found", "text/plain", b"Not Found");
        return;
    }
    if is_expired {
        let _ = write_simple_response(
            stream,
            "410 Gone",
            "text/plain",
            b"This link has expired. Open /receive on your PC for a new QR code.",
        );
        return;
    }
    if req.method == "OPTIONS" {
        let _ = write_empty_status(
            stream,
            "204 No Content",
            Some("Allow: GET, HEAD, POST, OPTIONS\r\n"),
        );
        return;
    }
    if req.method == "GET" {
        let page = RECEIVE_HTML.replace("__EXPIRES_AT_MS__", &exp_ms.to_string());
        let _ = write_simple_response(
            stream,
            "200 OK",
            "text/html; charset=utf-8",
            page.as_bytes(),
        );
        return;
    }
    if req.method == "HEAD" {
        let page_len = RECEIVE_HTML.len() + exp_ms.to_string().len();
        let hdr = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {page_len}\r\n{SECURITY_HEADERS}Connection: close\r\n\r\n"
        );
        let _ = stream.write_all(hdr.as_bytes());
        let _ = stream.flush();
        return;
    }
    if req.method != "POST" {
        let _ = write_simple_response(
            stream,
            "405 Method Not Allowed",
            "text/plain",
            b"Method Not Allowed",
        );
        return;
    }
    if transfer_count.load(Ordering::Acquire) >= MAX_RECEIVE_ITEMS_PER_SESSION {
        let _ = write_simple_response(
            stream,
            "429 Too Many Requests",
            "text/plain",
            b"Session item limit reached (32). Start a new /receive session on your PC.",
        );
        return;
    }

    let Some(content_len) = req
        .header("content-length")
        .and_then(|v| v.trim().parse::<usize>().ok())
    else {
        let _ = write_simple_response(
            stream,
            "411 Length Required",
            "text/plain",
            b"Length Required",
        );
        return;
    };
    if content_len == 0 {
        let _ = write_simple_response(stream, "400 Bad Request", "text/plain", b"Empty payload");
        return;
    }
    if content_len > MAX_RECEIVE_UPLOAD_BYTES {
        let _ = write_simple_response(
            stream,
            "413 Payload Too Large",
            "text/plain",
            b"Payload exceeds 25 MB limit",
        );
        return;
    }

    // Mobile browsers / WebViews often send `Expect: 100-continue` before large uploads.
    if req
        .header("expect")
        .is_some_and(|v| v.eq_ignore_ascii_case("100-continue"))
        && (stream.write_all(b"HTTP/1.1 100 Continue\r\n\r\n").is_err() || stream.flush().is_err())
    {
        return;
    }

    let display_label = req
        .header("x-filename")
        .map(|raw| sanitize_header_filename(&percent_decode_basic(raw)))
        .unwrap_or_else(|| "Text snippet".to_owned());
    let mut progress_guard = ActiveUploadGuard::new(active_upload);
    let mut last_report_bytes = 0usize;
    let total_u64 = content_len as u64;
    if content_len >= 16 * 1024 || req.header("x-filename").is_some() {
        progress_guard.update(
            &display_label,
            req.body_prefix.len().min(content_len) as u64,
            total_u64,
        );
    }

    let mut body = Vec::with_capacity(content_len.min(INITIAL_BODY_CAP));
    body.extend_from_slice(&req.body_prefix[..req.body_prefix.len().min(content_len)]);
    let mut chunk = vec![0u8; 64 * 1024];
    while body.len() < content_len {
        if stop_flag.load(Ordering::Acquire) {
            return;
        }
        let Some(rem) = req_deadline.checked_duration_since(Instant::now()) else {
            let _ = write_simple_response(
                stream,
                "408 Request Timeout",
                "text/plain",
                b"Upload timed out - please retry",
            );
            return;
        };
        let _ = stream.set_read_timeout(Some(SOCKET_IO_TIMEOUT.min(rem)));
        let need = (content_len - body.len()).min(chunk.len());
        match stream.read(&mut chunk[..need]) {
            Ok(0) => {
                let _ = write_simple_response(
                    stream,
                    "400 Bad Request",
                    "text/plain",
                    b"Truncated upload body",
                );
                return;
            }
            Ok(n) => {
                body.extend_from_slice(&chunk[..n]);
                if (body.len().saturating_sub(last_report_bytes) >= 64 * 1024
                    || body.len() == content_len)
                    && (content_len >= 16 * 1024 || req.header("x-filename").is_some())
                {
                    last_report_bytes = body.len();
                    progress_guard.update(&display_label, body.len() as u64, total_u64);
                }
            }
            Err(e)
                if e.kind() == std::io::ErrorKind::WouldBlock
                    || e.kind() == std::io::ErrorKind::TimedOut =>
            {
                continue;
            }
            Err(_) => return,
        }
    }

    let ct = req
        .header("content-type")
        .unwrap_or("application/octet-stream")
        .to_owned();
    let filename_hdr = req.header("x-filename");
    let payload = if filename_hdr.is_none() && ct.to_ascii_lowercase().starts_with("text/plain") {
        match String::from_utf8(body) {
            Ok(s) if !s.trim().is_empty() => LanReceivedPayload::Text(s),
            _ => {
                let _ = write_simple_response(
                    stream,
                    "400 Bad Request",
                    "text/plain",
                    b"Invalid UTF-8 text",
                );
                return;
            }
        }
    } else {
        let raw_name = filename_hdr.unwrap_or("upload.bin");
        let filename = sanitize_header_filename(&percent_decode_basic(raw_name));
        LanReceivedPayload::Binary {
            filename,
            bytes: body,
        }
    };

    drop(progress_guard);
    match on_receive(payload) {
        Ok(()) => {
            let count = transfer_count.fetch_add(1, Ordering::AcqRel) + 1;
            let resp = format!("{{\"ok\":true,\"count\":{count},\"staged\":true}}");
            let _ = write_simple_response(stream, "200 OK", "application/json", resp.as_bytes());
        }
        Err(reason) => {
            let _ = write_simple_response(
                stream,
                "422 Unprocessable Entity",
                "text/plain; charset=utf-8",
                reason.as_bytes(),
            );
        }
    }
}

struct ParsedHttpHead {
    method: String,
    path: String,
    headers: Vec<(String, String)>,
    body_prefix: Vec<u8>,
}

impl ParsedHttpHead {
    fn header(&self, name_lower: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k == name_lower)
            .map(|(_, v)| v.as_str())
    }
}

fn read_http_head(
    stream: &mut TcpStream,
    req_deadline: Instant,
    stop_flag: &AtomicBool,
) -> Option<ParsedHttpHead> {
    let mut buf = Vec::with_capacity(1024);
    let mut tmp = [0u8; 1024];
    let head_deadline = (Instant::now() + SOCKET_IO_TIMEOUT).min(req_deadline);
    let header_end = loop {
        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break pos;
        }
        if buf.len() >= MAX_HEADER_BYTES || stop_flag.load(Ordering::Acquire) {
            return None;
        }
        let rem = head_deadline.checked_duration_since(Instant::now())?;
        let poll = Duration::from_millis(250).min(rem);
        let _ = stream.set_read_timeout(Some(poll));
        match stream.read(&mut tmp) {
            Ok(0) => return None,
            Ok(n) => buf.extend_from_slice(&tmp[..n]),
            Err(e)
                if e.kind() == std::io::ErrorKind::WouldBlock
                    || e.kind() == std::io::ErrorKind::TimedOut =>
            {
                continue;
            }
            Err(_) => return None,
        }
    };

    let head_str = std::str::from_utf8(&buf[..header_end]).ok()?;
    let mut lines = head_str.split("\r\n");
    let req_line = lines.next()?;
    let mut parts = req_line.split_whitespace();
    let method = parts.next()?.to_owned();
    let path = parts.next()?.to_owned();

    let mut headers = Vec::new();
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            headers.push((k.trim().to_ascii_lowercase(), v.trim().to_owned()));
        }
    }
    let body_prefix = buf[header_end + 4..].to_vec();
    Some(ParsedHttpHead {
        method,
        path,
        headers,
        body_prefix,
    })
}

fn write_body_chunked(
    stream: &mut TcpStream,
    bytes: &[u8],
    req_deadline: Instant,
    stop_flag: &AtomicBool,
) -> bool {
    const CHUNK: usize = 64 * 1024;
    for slice in bytes.chunks(CHUNK) {
        if stop_flag.load(Ordering::Acquire) {
            return false;
        }
        let Some(rem) = req_deadline.checked_duration_since(Instant::now()) else {
            return false;
        };
        let _ = stream.set_write_timeout(Some(SOCKET_IO_TIMEOUT.min(rem)));
        if stream.write_all(slice).is_err() {
            return false;
        }
    }
    true
}

fn write_empty_status(
    stream: &mut TcpStream,
    status: &str,
    extra_headers: Option<&str>,
) -> std::io::Result<()> {
    let extra = extra_headers.unwrap_or("");
    let hdr = format!(
        "HTTP/1.1 {status}\r\n{SECURITY_HEADERS}{extra}Content-Length: 0\r\nConnection: close\r\n\r\n"
    );
    stream.write_all(hdr.as_bytes())?;
    stream.flush()
}

fn write_simple_response(
    stream: &mut TcpStream,
    status: &str,
    content_type: &str,
    body: &[u8],
) -> std::io::Result<()> {
    let extra_csp = if content_type.starts_with("text/html") {
        "Content-Security-Policy: default-src 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; connect-src 'self'; base-uri 'none'; form-action 'self'; frame-ancestors 'none'\r\n"
    } else {
        ""
    };
    let hdr = format!(
        "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\n{SECURITY_HEADERS}{extra_csp}Connection: close\r\n\r\n",
        body.len()
    );
    stream.write_all(hdr.as_bytes())?;
    if !body.is_empty() {
        stream.write_all(body)?;
    }
    stream.flush()
}

/// Parses `Range: bytes=start-end` into inclusive `(start, end_incl)` bounds.
pub fn parse_http_range(header: &str, total: usize) -> Option<(usize, usize)> {
    if total == 0 {
        return None;
    }
    let spec = header.trim().strip_prefix("bytes=")?;
    if spec.contains(',') {
        return None; // Multi-range not needed for single-file LAN share.
    }
    let (start_s, end_s) = spec.split_once('-')?;
    if start_s.is_empty() {
        let suffix: usize = end_s.parse().ok()?;
        if suffix == 0 {
            return None;
        }
        let start = total.saturating_sub(suffix);
        return Some((start, total - 1));
    }
    let start: usize = start_s.parse().ok()?;
    if start >= total {
        return None;
    }
    let end_incl = if end_s.is_empty() {
        total - 1
    } else {
        end_s.parse::<usize>().ok()?.min(total - 1)
    };
    if end_incl < start {
        return None;
    }
    Some((start, end_incl))
}

fn detect_lan_ipv4() -> Ipv4Addr {
    if let Ok(sock) = UdpSocket::bind("0.0.0.0:0")
        && sock.connect("1.1.1.1:80").is_ok()
        && let Ok(addr) = sock.local_addr()
        && let IpAddr::V4(v4) = addr.ip()
        && !v4.is_loopback()
        && !v4.is_unspecified()
    {
        return v4;
    }
    Ipv4Addr::LOCALHOST
}

fn generate_token_hex() -> Result<String, &'static str> {
    let mut bytes = [0u8; 16];
    let status = unsafe {
        BCryptGenRandom(
            std::ptr::null_mut(),
            bytes.as_mut_ptr(),
            bytes.len() as u32,
            BCRYPT_USE_SYSTEM_PREFERRED_RNG,
        )
    };
    if status != 0 {
        return Err("failed to generate secure lan share token");
    }
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(32);
    for b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    Ok(out)
}

fn unix_now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64
}

fn sanitize_header_filename(raw: &str) -> String {
    let clean: String = raw
        .chars()
        .filter(|&c| !c.is_control() && !matches!(c, '"' | '\\' | '/' | ':' | ';' | '<' | '>'))
        .take(96)
        .collect();
    if clean.is_empty() {
        "clipvaz-file.bin".to_owned()
    } else {
        clean
    }
}

fn percent_decode_basic(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let Ok(hex) = std::str::from_utf8(&bytes[i + 1..i + 3])
            && let Ok(val) = u8::from_str_radix(hex, 16)
        {
            out.push(val);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn http_exchange(url: &str, raw_request: &str) -> String {
        let without_scheme = url.strip_prefix("http://").expect("http scheme");
        let (host_port, _) = without_scheme.split_once('/').expect("slash");
        let mut stream = TcpStream::connect(host_port).expect("connect");
        stream
            .set_read_timeout(Some(Duration::from_secs(3)))
            .expect("timeout");
        stream.write_all(raw_request.as_bytes()).expect("write");
        let mut resp = String::new();
        stream.read_to_string(&mut resp).expect("read");
        resp
    }

    #[test]
    fn send_mode_supports_hash_range_404_and_auto_shutdown() {
        let mgr = LanShareManager::default();
        let payload = LanSendPayload::from_bytes(
            "notes.txt",
            "text/plain; charset=utf-8",
            b"0123456789ABCDEF".to_vec(),
        )
        .expect("payload");
        let expected_hash = payload.blake3_hex.clone();
        let snap = mgr.start_send(payload, 30).expect("start send");
        assert!(snap.active);
        let url = snap.url.expect("url");
        let path = &url[url.find('/').unwrap() + 2..];
        let path = &path[path.find('/').unwrap()..];

        // 1. Wrong token -> 404
        let bad = http_exchange(&url, "GET /wrongtoken HTTP/1.1\r\nHost: localhost\r\n\r\n");
        assert!(bad.starts_with("HTTP/1.1 404"));

        // 2. ?hash returns BLAKE3 digest without shutting down server
        let hash_resp = http_exchange(
            &url,
            &format!("GET {path}?hash HTTP/1.1\r\nHost: localhost\r\n\r\n"),
        );
        assert!(hash_resp.starts_with("HTTP/1.1 200"));
        assert!(hash_resp.contains(&expected_hash));
        assert!(hash_resp.contains("X-Content-Type-Options: nosniff"));
        assert!(hash_resp.contains("Cache-Control: no-store"));
        assert!(mgr.status().active);

        // 3. Partial Range request returns 206 Partial Content
        let partial = http_exchange(
            &url,
            &format!("GET {path} HTTP/1.1\r\nHost: localhost\r\nRange: bytes=0-4\r\n\r\n"),
        );
        assert!(partial.starts_with("HTTP/1.1 206"));
        assert!(partial.ends_with("01234"));

        // 4. Full GET triggers one-shot auto-shutdown
        let full = http_exchange(
            &url,
            &format!("GET {path} HTTP/1.1\r\nHost: localhost\r\n\r\n"),
        );
        assert!(full.starts_with("HTTP/1.1 200"));
        assert!(full.ends_with("0123456789ABCDEF"));

        thread::sleep(Duration::from_millis(80));
        assert!(!mgr.status().active);
    }

    #[test]
    fn receive_mode_accepts_text_rejects_oversized_and_auto_shuts_down() {
        let mgr = LanShareManager::default();
        let received = Arc::new(Mutex::new(None::<String>));
        let sink = Arc::clone(&received);
        let snap = mgr
            .start_receive(30, move |p| match p {
                LanReceivedPayload::Text(t) => {
                    *sink.lock().unwrap() = Some(t);
                    Ok(())
                }
                _ => Err("Unexpected binary payload"),
            })
            .expect("start receive");
        let url = snap.url.expect("url");
        let path = &url[url.find('/').unwrap() + 2..];
        let path = &path[path.find('/').unwrap()..];

        // 1. Oversized Content-Length rejected with 413 before allocation
        let big = http_exchange(
            &url,
            &format!(
                "POST {path} HTTP/1.1\r\nHost: localhost\r\nContent-Type: text/plain\r\nContent-Length: 99999999\r\n\r\n"
            ),
        );
        assert!(big.starts_with("HTTP/1.1 413"));

        // 2. Valid text uploads keep session alive (multi-transfer until Stop/TTL).
        let body = "Hello from mobile!";
        let ok = http_exchange(
            &url,
            &format!(
                "POST {path} HTTP/1.1\r\nHost: localhost\r\nContent-Type: text/plain; charset=utf-8\r\nContent-Length: {}\r\n\r\n{body}",
                body.len()
            ),
        );
        assert!(ok.starts_with("HTTP/1.1 200"));
        assert_eq!(received.lock().unwrap().as_deref(), Some(body));
        assert!(mgr.status().active);
        assert_eq!(mgr.status().transfer_count, 1);

        let body2 = "Second item!";
        let ok2 = http_exchange(
            &url,
            &format!(
                "POST {path} HTTP/1.1\r\nHost: localhost\r\nContent-Type: text/plain; charset=utf-8\r\nContent-Length: {}\r\n\r\n{body2}",
                body2.len()
            ),
        );
        assert!(ok2.starts_with("HTTP/1.1 200"));
        assert_eq!(mgr.status().transfer_count, 2);

        mgr.stop();
        assert!(!mgr.status().active);
    }

    #[test]
    fn receive_mode_handles_preconnect_expect_100_txt_file_and_exact_errors() {
        let mgr = LanShareManager::default();
        let received = Arc::new(Mutex::new(None::<LanReceivedPayload>));
        let reject_once = Arc::new(AtomicBool::new(true));
        let sink = Arc::clone(&received);
        let rej = Arc::clone(&reject_once);
        let snap = mgr
            .start_receive(30, move |p| {
                if rej.swap(false, Ordering::AcqRel) {
                    return Err("Capture is paused on your PC");
                }
                *sink.lock().unwrap() = Some(p);
                Ok(())
            })
            .expect("start receive");
        let url = snap.url.expect("url");
        let without_scheme = url.strip_prefix("http://").unwrap();
        let (host_port, token) = without_scheme.split_once('/').unwrap();
        let path = format!("/{token}");

        // Hold an idle preconnect socket open (simulates Chrome/Safari speculative socket).
        let idle = TcpStream::connect(host_port).expect("idle preconnect");
        thread::sleep(Duration::from_millis(20));

        // 1. Favicon & OPTIONS & GET HTML work immediately without being blocked by idle socket.
        let fav = http_exchange(&url, "GET /favicon.ico HTTP/1.1\r\nHost: localhost\r\n\r\n");
        assert!(fav.starts_with("HTTP/1.1 204"));
        let opts = http_exchange(
            &url,
            &format!("OPTIONS {path} HTTP/1.1\r\nHost: localhost\r\n\r\n"),
        );
        assert!(opts.starts_with("HTTP/1.1 204"));
        let html = http_exchange(
            &url,
            &format!("GET {path} HTTP/1.1\r\nHost: localhost\r\n\r\n"),
        );
        assert!(html.starts_with("HTTP/1.1 200"));
        assert!(html.contains("fileEl.click()"));
        assert!(html.contains("xhr.upload.onprogress"));

        // 2. Policy rejection returns exact reason in 422 and keeps server alive.
        let rejected = http_exchange(
            &url,
            &format!(
                "POST {path} HTTP/1.1\r\nHost: localhost\r\nContent-Type: text/plain\r\nContent-Length: 5\r\n\r\nhello"
            ),
        );
        assert!(rejected.starts_with("HTTP/1.1 422"));
        assert!(rejected.contains("Capture is paused on your PC"));
        assert!(mgr.status().active);

        // 3. Expect: 100-continue + .txt file with X-Filename stays Binary (not Text).
        let file_bytes = b"line1\nline2\n";
        let mut s = TcpStream::connect(host_port).expect("connect upload");
        s.set_read_timeout(Some(Duration::from_secs(3)))
            .expect("timeout");
        s.write_all(
            format!(
                "POST {path} HTTP/1.1\r\nHost: localhost\r\nExpect: 100-continue\r\nContent-Type: text/plain\r\nX-Filename: my%20note.txt\r\nContent-Length: {}\r\n\r\n",
                file_bytes.len()
            )
            .as_bytes(),
        )
        .expect("write headers");
        let mut cont = [0u8; 64];
        let n = s.read(&mut cont).expect("read 100 continue");
        let cont_str = String::from_utf8_lossy(&cont[..n]);
        assert!(
            cont_str.starts_with("HTTP/1.1 100 Continue"),
            "got: {cont_str}"
        );
        s.write_all(file_bytes).expect("write body");
        let mut final_resp = String::new();
        s.read_to_string(&mut final_resp).expect("read final");
        assert!(final_resp.starts_with("HTTP/1.1 200"));

        match received.lock().unwrap().as_ref() {
            Some(LanReceivedPayload::Binary { filename, bytes }) => {
                assert_eq!(filename, "my note.txt");
                assert_eq!(bytes.as_slice(), file_bytes);
            }
            other => panic!("expected Binary payload for .txt file upload, got {other:?}"),
        }
        drop(idle);
        assert!(mgr.status().active);
        mgr.stop();
        assert!(!mgr.status().active);
    }

    #[test]
    fn token_hex_is_32_lowercase_hex_chars_and_unique() {
        let a = generate_token_hex().expect("token a");
        let b = generate_token_hex().expect("token b");
        assert_eq!(a.len(), 32);
        assert_eq!(b.len(), 32);
        assert_ne!(a, b);
        assert!(a.bytes().all(|c| c.is_ascii_hexdigit()));
    }
}
