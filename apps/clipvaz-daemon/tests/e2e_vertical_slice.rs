//! Automated headless E2E integration test suite (`P1`–`P3`) over the real compiled
//! `clipvaz-daemon` executable, real Windows Named Pipe, and isolated SQLite WAL database.
//! Uses a unique `--instance` key + temp DB so it never touches live user data or requires manual testing.

#![cfg(windows)]

use std::fs::{File, OpenOptions};
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use clipvaz_core::image_dib::{build_dib_32bpp, format_image_preview};
use clipvaz_core::smart_content::{SmartKind, TransformOp, apply_transform, detect_smart_kind};
use clipvaz_protocol::frame::{read_frame, write_frame};
use clipvaz_protocol::{
    CaptureMode, PROTOCOL_VERSION, Reply, ReplyEnvelope, Request, RequestEnvelope, WireClipKind,
    WireErrorCode, pipe_name_for_session,
};
use rusqlite::{Connection, params};

static E2E_SEQ: AtomicU64 = AtomicU64::new(1);

struct E2eHarness {
    instance_key: String,
    db_path: PathBuf,
    daemon: Option<Child>,
}

impl E2eHarness {
    fn new(tag: &str) -> Self {
        let id = E2E_SEQ.fetch_add(1, Ordering::Relaxed);
        let pid = std::process::id();
        let instance_key = format!("e2e_{tag}_{pid}_{id}");
        let dir = std::env::temp_dir().join(format!("clipvaz-{instance_key}"));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create isolated e2e dir");
        let db_path = dir.join("history.db");
        Self {
            instance_key,
            db_path,
            daemon: None,
        }
    }

    fn start_daemon(&mut self) {
        self.start_daemon_with_env(None);
    }

    fn start_daemon_with_addon_dir(&mut self, addon_dir: &Path) {
        self.start_daemon_with_env(Some(addon_dir));
    }

    fn start_daemon_with_env(&mut self, addon_dir: Option<&Path>) {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_clipvaz-daemon"));
        cmd.arg("--db")
            .arg(&self.db_path)
            .arg("--instance")
            .arg(&self.instance_key)
            .arg("--no-tray");
        if let Some(dir) = addon_dir {
            cmd.env("CLIPVAZ_ADDON_DIR", dir);
        }
        let child = cmd.spawn().expect("spawn clipvaz-daemon");
        self.daemon = Some(child);
        // Wait until the daemon has initialized its stop event, schema, and Named Pipe.
        let mut ready = PipeClient::connect_with_child(&self.instance_key, self.daemon.as_mut());
        assert_eq!(ready.send(Request::Ping).reply, Reply::Pong);
    }

    fn stop_daemon(&mut self) {
        let status = Command::new(env!("CARGO_BIN_EXE_clipvaz-daemon"))
            .arg("--stop")
            .arg("--instance")
            .arg(&self.instance_key)
            .status()
            .expect("signal daemon stop");
        assert!(status.success(), "daemon --stop must succeed");
        if let Some(mut child) = self.daemon.take() {
            let exit = child.wait().expect("wait daemon exit");
            assert!(exit.success(), "daemon must exit 0 on --stop");
        }
    }

    fn connect(&self) -> PipeClient {
        PipeClient::connect_with_retry(&self.instance_key)
    }

    fn seed_clip(&self, body: &str, source_app: &str, ts_ms: i64) -> u64 {
        let conn = Connection::open(&self.db_path).expect("open seed db");
        conn.busy_timeout(Duration::from_millis(500)).expect("busy");
        let hash = blake3::hash(body.as_bytes());
        let preview: String = body.chars().take(160).collect();
        conn.execute(
            "INSERT INTO clips(kind, content_hash, preview, pinned, use_count, latest_ms, last_counted_ms, created_ms, is_sensitive)
             VALUES('text', ?1, ?2, 0, 1, ?3, ?3, ?3, 0)",
            params![hash.as_bytes().as_slice(), preview, ts_ms],
        )
        .expect("insert clip");
        let id = conn.last_insert_rowid();
        conn.execute(
            "INSERT INTO clip_bodies(clip_id, body, html_body) VALUES(?1, ?2, NULL)",
            params![id, body],
        )
        .expect("insert body");
        conn.execute(
            "INSERT INTO clips_fts(rowid, body) VALUES(?1, ?2)",
            params![id, body],
        )
        .expect("insert fts");
        conn.execute(
            "INSERT INTO clip_occurrences(clip_id, source_app, captured_ms) VALUES(?1, ?2, ?3)",
            params![id, source_app, ts_ms],
        )
        .expect("insert occurrence");
        id as u64
    }
}

impl Drop for E2eHarness {
    fn drop(&mut self) {
        if let Some(mut child) = self.daemon.take() {
            let _ = Command::new(env!("CARGO_BIN_EXE_clipvaz-daemon"))
                .arg("--stop")
                .arg("--instance")
                .arg(&self.instance_key)
                .status();
            let _ = child.kill();
            let _ = child.wait();
        }
        remove_db_files(&self.db_path);
    }
}

fn remove_db_files(path: &Path) {
    if let Some(dir) = path.parent() {
        let _ = std::fs::remove_dir_all(dir);
    }
}

struct PipeClient {
    pipe: File,
    nonce: u64,
    next_req_id: u64,
    next_seq: u64,
}

impl PipeClient {
    fn connect_with_retry(instance_key: &str) -> Self {
        Self::connect_with_child(instance_key, None)
    }

    fn connect_with_child(instance_key: &str, mut child: Option<&mut Child>) -> Self {
        let pipe_name = pipe_name_for_session(instance_key).expect("pipe name");
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            match OpenOptions::new().read(true).write(true).open(&pipe_name) {
                Ok(mut pipe) => {
                    let hs = RequestEnvelope {
                        version: PROTOCOL_VERSION,
                        connection_nonce: 0,
                        request_id: 1,
                        request: Request::Handshake {
                            min_version: PROTOCOL_VERSION,
                            max_version: PROTOCOL_VERSION,
                        },
                    };
                    write_frame(&mut pipe, &hs).expect("write handshake");
                    let env: ReplyEnvelope = read_frame(&mut pipe).expect("read handshake");
                    let Reply::HandshakeOk {
                        connection_nonce, ..
                    } = env.reply
                    else {
                        panic!("expected HandshakeOk, got {:?}", env.reply);
                    };
                    return Self {
                        pipe,
                        nonce: connection_nonce,
                        next_req_id: 2,
                        next_seq: 1,
                    };
                }
                Err(err) => {
                    if let Some(proc) = child.as_deref_mut()
                        && let Ok(Some(status)) = proc.try_wait()
                    {
                        panic!("E2E daemon exited before opening pipe (status={status}): {err:?}");
                    }
                    if Instant::now() >= deadline {
                        panic!("failed to connect to E2E daemon pipe within 10s: {err:?}");
                    }
                    thread::sleep(Duration::from_millis(30));
                }
            }
        }
    }

    fn send(&mut self, request: Request) -> ReplyEnvelope {
        let req_id = self.next_req_id;
        self.next_req_id += 1;
        let env = RequestEnvelope {
            version: PROTOCOL_VERSION,
            connection_nonce: self.nonce,
            request_id: req_id,
            request,
        };
        write_frame(&mut self.pipe, &env).expect("write request");
        read_frame(&mut self.pipe).expect("read reply")
    }

    fn seq(&mut self) -> u64 {
        let s = self.next_seq;
        self.next_seq += 1;
        s
    }
}

#[test]
fn e2e_vertical_slice_p1_p2_p3_over_real_named_pipe() {
    let mut h = E2eHarness::new("slice");
    h.start_daemon();

    // 1. Duplicate daemon on same --instance exits 2 cleanly (`P1-01`).
    let dup = Command::new(env!("CARGO_BIN_EXE_clipvaz-daemon"))
        .arg("--db")
        .arg(&h.db_path)
        .arg("--instance")
        .arg(&h.instance_key)
        .status()
        .expect("spawn duplicate");
    assert_eq!(dup.code(), Some(2));

    // 2. Default capture is Disabled; enable & verify persistence across daemon restart (`P1-10`).
    {
        let mut client = h.connect();
        let snap = client.send(Request::GetSnapshot);
        assert!(matches!(
            snap.reply,
            Reply::Snapshot {
                capture: CaptureMode::Disabled,
                ..
            }
        ));
        let seq = client.seq();
        let en = client.send(Request::SetCapture {
            sequence: seq,
            enabled: true,
        });
        assert!(matches!(en.reply, Reply::MutationOk { .. }));
    }
    h.stop_daemon();
    h.start_daemon();
    {
        let mut client = h.connect();
        let snap = client.send(Request::GetSnapshot);
        assert!(matches!(
            snap.reply,
            Reply::Snapshot {
                capture: CaptureMode::Active,
                ..
            }
        ));
    }

    // 3. Seed realistic P1/P2/P3 clips (>160-char JSON, Hex Color, Tracking URL, JWT).
    let long_json = format!(
        r#"{{"service":"clipvaz","status":"ok","padding":"{}","items":[1,2,3]}}"#,
        "a".repeat(220)
    );
    let color_hex = "#3b82f6";
    let tracking_url = "https://clipvaz.dev/docs?utm_source=test&page=3&fbclid=xyz";
    let jwt = "eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9.eyJzdWIiOiIxMjM0NTY3ODkwIiwibmFtZSI6IkNsaXB2YXoifQ.SflKxwRJSMeKKF2QT4fwpMeJf36POk6yJV_adQssw5c";

    let id_json = h.seed_clip(&long_json, "code.exe", 1_000);
    let id_color = h.seed_clip(color_hex, "figma.exe", 2_000);
    let id_url = h.seed_clip(tracking_url, "chrome.exe", 3_000);
    let id_jwt = h.seed_clip(jwt, "wt.exe", 4_000);

    let mut client = h.connect();

    // 4. Pin oldest clip -> History stays purely chronological, Pinned tab returns only pinned (`AC-13.3`).
    let seq = client.seq();
    assert!(matches!(
        client
            .send(Request::SetPinned {
                sequence: seq,
                clip_id: id_json,
                pinned: true,
            })
            .reply,
        Reply::MutationOk { .. }
    ));

    let Reply::ClipsPage { items: hist } = client.send(Request::ListClips { limit: 20 }).reply
    else {
        panic!("expected ClipsPage");
    };
    let hist_ids: Vec<u64> = hist.iter().map(|c| c.id).collect();
    assert_eq!(hist_ids, vec![id_jwt, id_url, id_color, id_json]);

    let Reply::ClipsPage { items: pinned } = client
        .send(Request::SearchClips {
            text: String::new(),
            pinned_only: true,
            source_app: None,
            since_ms: None,
            limit: 20,
        })
        .reply
    else {
        panic!("expected pinned ClipsPage");
    };
    assert_eq!(pinned.len(), 1);
    assert_eq!(pinned[0].id, id_json);

    // 5. GetClipBody returns full untruncated >160-char JSON + P3-01/P3-02 detectors & transforms (`AC-30.2`).
    let Reply::ClipBody { body: fetched_json } =
        client.send(Request::GetClipBody { clip_id: id_json }).reply
    else {
        panic!("expected ClipBody");
    };
    assert_eq!(fetched_json, long_json);
    assert_eq!(detect_smart_kind(&fetched_json), Some(SmartKind::Json));
    let pretty = apply_transform(&fetched_json, TransformOp::FormatJsonPretty).expect("pretty");
    assert!(pretty.contains("\n  \"service\": \"clipvaz\","));
    assert_eq!(
        detect_smart_kind(color_hex),
        Some(SmartKind::HexColor(0x3b82f6))
    );
    assert_eq!(
        apply_transform(color_hex, TransformOp::HexToRgb).expect("rgb"),
        "rgb(59, 130, 246)"
    );
    assert_eq!(
        apply_transform(tracking_url, TransformOp::StripUrlTracking).expect("strip"),
        "https://clipvaz.dev/docs?page=3"
    );
    assert_eq!(detect_smart_kind(jwt), Some(SmartKind::Jwt));
    assert!(
        apply_transform(jwt, TransformOp::DecodeJwt)
            .expect("jwt")
            .contains("\"name\": \"Clipvaz\"")
    );

    // 6. Sessions E2E (`P2-07` / `P2-09`): Save -> List (with sample_previews) -> Rename -> Resume -> Delete.
    let seq = client.seq();
    let Reply::SessionSaved { session } = client
        .send(Request::SaveSession {
            sequence: seq,
            name: "E2E Work".to_owned(),
            clip_ids: vec![id_jwt, id_color, id_json],
        })
        .reply
    else {
        panic!("expected SessionSaved");
    };
    assert_eq!(session.clip_count, 3);
    assert_eq!(session.sample_previews.len(), 3);

    let seq = client.seq();
    assert!(matches!(
        client
            .send(Request::RenameSession {
                sequence: seq,
                session_id: session.id,
                name: "E2E Renamed".to_owned(),
            })
            .reply,
        Reply::MutationOk { .. }
    ));

    let seq = client.seq();
    assert!(matches!(
        client
            .send(Request::SetSessionLastViewed {
                sequence: seq,
                session_id: session.id,
                clip_id: id_color,
            })
            .reply,
        Reply::MutationOk { .. }
    ));

    let Reply::SessionsPage { sessions } = client.send(Request::ListSessions).reply else {
        panic!("expected SessionsPage");
    };
    assert_eq!(sessions.len(), 1);
    assert_eq!(sessions[0].name, "E2E Renamed");
    assert_eq!(sessions[0].last_viewed_clip_id, Some(id_color));

    let Reply::ClipsPage { items: sclips } = client
        .send(Request::GetSessionClips {
            session_id: session.id,
            limit: 20,
        })
        .reply
    else {
        panic!("expected session ClipsPage");
    };
    assert_eq!(
        sclips.iter().map(|c| c.id).collect::<Vec<_>>(),
        vec![id_jwt, id_color, id_json]
    );

    let seq = client.seq();
    assert!(matches!(
        client
            .send(Request::DeleteSession {
                sequence: seq,
                session_id: session.id,
            })
            .reply,
        Reply::MutationOk { .. }
    ));

    // 7. ClearHistory rejects stale revision (`NEG-36`/`NEG-40`), succeeds on fresh revision, RepairFts works.
    let impact = client.send(Request::GetClearImpact);
    assert_eq!(
        impact.reply,
        Reply::ClearImpact {
            clip_count: 4,
            pinned_count: 1
        }
    );
    let seq = client.seq();
    assert_eq!(
        client
            .send(Request::ClearHistory {
                sequence: seq,
                confirmed_revision: impact.revision.saturating_sub(1),
            })
            .reply,
        Reply::Error {
            code: WireErrorCode::Conflict
        }
    );
    let seq = client.seq();
    assert!(matches!(
        client
            .send(Request::ClearHistory {
                sequence: seq,
                confirmed_revision: impact.revision,
            })
            .reply,
        Reply::MutationOk { .. }
    ));
    let seq = client.seq();
    assert!(matches!(
        client.send(Request::RepairFts { sequence: seq }).reply,
        Reply::MutationOk { .. }
    ));

    drop(client);
    h.stop_daemon();
}

fn seed_image_clip(
    db_path: &Path,
    dib: &[u8],
    width: u32,
    height: u32,
    app: &str,
    ts_ms: i64,
    is_sensitive: bool,
) -> (u64, PathBuf) {
    let preview = if is_sensitive {
        String::new()
    } else {
        format_image_preview(width, height, dib.len())
    };
    let blob_hash = *blake3::hash(dib).as_bytes();
    let hex: String = blob_hash.iter().map(|b| format!("{b:02x}")).collect();
    let media_dir = db_path
        .parent()
        .expect("db parent")
        .join("media")
        .join(&hex[..2]);
    std::fs::create_dir_all(&media_dir).expect("create media bucket");
    let rel_path = format!("{}/{hex}.blob", &hex[..2]);
    let blob_path = media_dir.join(format!("{hex}.blob"));
    std::fs::write(&blob_path, dib).expect("write blob");

    let mut content_hasher = blake3::Hasher::new();
    content_hasher.update(b"clipvaz-bundle-v1");
    content_hasher.update(b"image");
    content_hasher.update(&[1u8]);
    content_hasher.update(&(1u32).to_le_bytes());
    content_hasher.update(&(6u32).to_le_bytes());
    content_hasher.update(b"CF_DIB");
    content_hasher.update(&(dib.len() as u64).to_le_bytes());
    content_hasher.update(dib);
    let content_hash = content_hasher.finalize();

    let conn = rusqlite::Connection::open(db_path).expect("open db for image seed");
    conn.execute(
        "INSERT INTO media_blobs(hash, rel_path, byte_len, mime, created_ms)
         VALUES(?1, ?2, ?3, 'image/x-dib', ?4)",
        rusqlite::params![blob_hash.as_slice(), rel_path, dib.len() as i64, ts_ms],
    )
    .expect("insert media_blobs");
    conn.execute(
        "INSERT INTO clips(kind, content_hash, preview, pinned, use_count, latest_ms, last_counted_ms, created_ms, is_sensitive)
         VALUES('image', ?1, ?2, 0, 1, ?3, ?3, ?3, ?4)",
        rusqlite::params![
            content_hash.as_bytes().as_slice(),
            preview,
            ts_ms,
            i64::from(is_sensitive)
        ],
    )
    .expect("insert image clip");
    let id = conn.last_insert_rowid();
    conn.execute(
        "INSERT INTO clip_bodies(clip_id, body, html_body) VALUES(?1, ?2, NULL)",
        rusqlite::params![id, preview],
    )
    .expect("insert image body");
    conn.execute(
        "INSERT INTO clip_formats(clip_id, format_tag, byte_len) VALUES(?1, 'CF_DIB', ?2)",
        rusqlite::params![id, dib.len() as i64],
    )
    .expect("insert image format");
    conn.execute(
        "INSERT INTO clip_media(clip_id, media_hash) VALUES(?1, ?2)",
        rusqlite::params![id, blob_hash.as_slice()],
    )
    .expect("insert clip_media");
    conn.execute(
        "INSERT INTO clip_occurrences(clip_id, source_app, captured_ms) VALUES(?1, ?2, ?3)",
        rusqlite::params![id, app, ts_ms],
    )
    .expect("insert image occurrence");
    if !is_sensitive && !preview.is_empty() {
        conn.execute(
            "INSERT INTO clips_fts(rowid, body) VALUES(?1, ?2)",
            rusqlite::params![id, preview],
        )
        .expect("insert image fts");
    }
    (id as u64, blob_path)
}

#[test]
fn e2e_p3_04_image_capture_thumbnail_sensitive_guard_and_orphan_cleanup() {
    let mut h = E2eHarness::new("p3-04-image");
    h.start_daemon();
    h.stop_daemon();

    // Seed: 1 normal 120x60 XRGB image, 1 sensitive 32x32 image, and 1 plain text clip.
    let mut normal_px = Vec::with_capacity(120 * 60 * 4);
    for _ in 0..(120 * 60) {
        normal_px.extend_from_slice(&[0xFA, 0x82, 0x3B, 0x00]); // XRGB (alpha 0 -> opaque)
    }
    let normal_dib = build_dib_32bpp(120, 60, &normal_px);
    let (id_img, img_blob_path) = seed_image_clip(
        &h.db_path,
        &normal_dib,
        120,
        60,
        "snippingtool.exe",
        20_000,
        false,
    );

    let sens_px = vec![0x44u8; 32 * 32 * 4];
    let sens_dib = build_dib_32bpp(32, 32, &sens_px);
    let (id_sens_img, _sens_blob_path) =
        seed_image_clip(&h.db_path, &sens_dib, 32, 32, "keepass.exe", 15_000, true);

    let id_text = h.seed_clip("plain text clip", "notepad.exe", 10_000);

    h.start_daemon();
    let mut client = h.connect();

    // 1. ListClips exposes Image kind and formatted dimension/size preview.
    let Reply::ClipsPage { items } = client.send(Request::ListClips { limit: 10 }).reply else {
        panic!("expected ClipsPage");
    };
    assert_eq!(items.len(), 3);
    assert_eq!(items[0].id, id_img);
    assert_eq!(items[0].kind, WireClipKind::Image);
    assert!(items[0].preview.starts_with("Image 120×60 · "));

    // 2. GetClipThumbnail downscales preserving aspect ratio (120x60 -> 60x30) and produces opaque BGRA.
    let thumb_reply = client
        .send(Request::GetClipThumbnail {
            clip_id: id_img,
            max_width: 60,
            max_height: 60,
        })
        .reply;
    let Reply::ClipThumbnail {
        width,
        height,
        orig_width,
        orig_height,
        byte_len,
        bgra_premul,
    } = thumb_reply
    else {
        panic!("expected ClipThumbnail, got {thumb_reply:?}");
    };
    assert_eq!((width, height), (60, 30));
    assert_eq!((orig_width, orig_height), (120, 60));
    assert_eq!(byte_len as usize, normal_dib.len());
    assert_eq!(bgra_premul.len(), 60 * 30 * 4);
    assert_eq!(&bgra_premul[0..4], &[0xFA, 0x82, 0x3B, 0xFF]);

    // 3. GetClipThumbnail rejects text clips with InvalidInput and sensitive images with PermissionDenied (`AC-23.7`).
    assert_eq!(
        client
            .send(Request::GetClipThumbnail {
                clip_id: id_text,
                max_width: 60,
                max_height: 60,
            })
            .reply,
        Reply::Error {
            code: WireErrorCode::InvalidInput
        }
    );
    assert_eq!(
        client
            .send(Request::GetClipThumbnail {
                clip_id: id_sens_img,
                max_width: 60,
                max_height: 60,
            })
            .reply,
        Reply::Error {
            code: WireErrorCode::PermissionDenied
        }
    );

    // 4. DeleteClip on image removes the on-disk .blob via orphan reconciliation (`NEG-15`/`NEG-37`).
    assert!(img_blob_path.exists());
    let seq = client.seq();
    assert!(matches!(
        client
            .send(Request::DeleteClip {
                sequence: seq,
                clip_id: id_img,
            })
            .reply,
        Reply::MutationOk { .. }
    ));
    assert!(
        !img_blob_path.exists(),
        "deleting image clip over IPC must remove its orphaned media blob"
    );

    drop(client);
    h.stop_daemon();
}

#[test]
fn e2e_file_list_hdrop_roundtrip_and_preview_over_named_pipe() {
    let mut h = E2eHarness::new("file-list");
    h.start_daemon();
    h.stop_daemon();

    let paths_body = "C:\\Users\\demo\\Pictures\\screen.png\nC:\\Users\\demo\\Docs\\brief.pdf";
    let preview = "screen.png (+1 more)";
    let mut hasher = blake3::Hasher::new();
    hasher.update(b"clipvaz-bundle-v1");
    hasher.update(b"file_list");
    hasher.update(&[1u8]);
    hasher.update(&(1u32).to_le_bytes());
    hasher.update(&(8u32).to_le_bytes());
    hasher.update(b"CF_HDROP");
    hasher.update(&(paths_body.len() as u64).to_le_bytes());
    hasher.update(paths_body.as_bytes());
    let hash = hasher.finalize();

    let conn = Connection::open(&h.db_path).expect("open db");
    conn.execute(
        "INSERT INTO clips(kind, content_hash, preview, pinned, use_count, latest_ms, last_counted_ms, created_ms, is_sensitive)
         VALUES('file_list', ?1, ?2, 0, 1, 30000, 30000, 30000, 0)",
        params![hash.as_bytes().as_slice(), preview],
    )
    .expect("insert file_list clip");
    let id = conn.last_insert_rowid() as u64;
    conn.execute(
        "INSERT INTO clip_bodies(clip_id, body, html_body) VALUES(?1, ?2, NULL)",
        params![id as i64, paths_body],
    )
    .expect("insert file_list body");
    conn.execute(
        "INSERT INTO clip_formats(clip_id, format_tag, byte_len) VALUES(?1, 'CF_HDROP', ?2)",
        params![id as i64, paths_body.len() as i64],
    )
    .expect("insert format");
    conn.execute(
        "INSERT INTO clip_occurrences(clip_id, source_app, captured_ms) VALUES(?1, 'explorer.exe', 30000)",
        params![id as i64],
    )
    .expect("insert occ");
    conn.execute(
        "INSERT INTO clips_fts(rowid, body) VALUES(?1, ?2)",
        params![id as i64, paths_body],
    )
    .expect("insert fts");
    drop(conn);

    h.start_daemon();
    let mut client = h.connect();

    let Reply::ClipsPage { items } = client.send(Request::ListClips { limit: 10 }).reply else {
        panic!("expected ClipsPage");
    };
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].id, id);
    assert_eq!(items[0].kind, WireClipKind::FileList);
    assert_eq!(items[0].preview, preview);

    let Reply::ClipBody { body } = client.send(Request::GetClipBody { clip_id: id }).reply else {
        panic!("expected ClipBody");
    };
    assert_eq!(body, paths_body);

    assert_eq!(
        client
            .send(Request::GetClipThumbnail {
                clip_id: id,
                max_width: 60,
                max_height: 60,
            })
            .reply,
        Reply::Error {
            code: WireErrorCode::InvalidInput
        }
    );

    drop(client);
    h.stop_daemon();
}

#[test]
fn e2e_rich_text_html_and_table_converters_over_named_pipe() {
    use clipvaz_core::rich_table::{
        build_cf_html, detect_tsv_table, html_to_markdown, table_to_csv, table_to_json,
        table_to_markdown, table_to_sql_in,
    };

    let mut h = E2eHarness::new("rich-table");
    h.start_daemon();
    h.stop_daemon();

    let cf_html =
        build_cf_html("<h1>Title</h1><p>Visit <a href=\"https://clipvaz.dev\">Site</a></p>");
    let rich_text = "Title\nVisit Site";
    let tsv = "sku\tprice\nA1\t100\nB2\t250";

    let conn = Connection::open(&h.db_path).expect("open db");
    let h_rich = blake3::hash(b"e2e-rich-html");
    conn.execute(
        "INSERT INTO clips(kind, content_hash, preview, pinned, use_count, latest_ms, last_counted_ms, created_ms, is_sensitive)
         VALUES('rich_text', ?1, ?2, 0, 1, 40000, 40000, 40000, 0)",
        params![h_rich.as_bytes().as_slice(), rich_text],
    )
    .expect("insert rich clip");
    let id_rich = conn.last_insert_rowid() as u64;
    conn.execute(
        "INSERT INTO clip_bodies(clip_id, body, html_body) VALUES(?1, ?2, ?3)",
        params![id_rich as i64, rich_text, cf_html],
    )
    .expect("insert rich body");
    conn.execute(
        "INSERT INTO clip_occurrences(clip_id, source_app, captured_ms) VALUES(?1, 'msedge.exe', 40000)",
        params![id_rich as i64],
    )
    .expect("insert rich occ");

    let h_tbl = blake3::hash(b"e2e-tsv-table");
    conn.execute(
        "INSERT INTO clips(kind, content_hash, preview, pinned, use_count, latest_ms, last_counted_ms, created_ms, is_sensitive)
         VALUES('table', ?1, 'Table 3×2 · sku | price', 0, 1, 50000, 50000, 50000, 0)",
        params![h_tbl.as_bytes().as_slice()],
    )
    .expect("insert table clip");
    let id_tbl = conn.last_insert_rowid() as u64;
    conn.execute(
        "INSERT INTO clip_bodies(clip_id, body, html_body) VALUES(?1, ?2, NULL)",
        params![id_tbl as i64, tsv],
    )
    .expect("insert table body");
    conn.execute(
        "INSERT INTO clip_occurrences(clip_id, source_app, captured_ms) VALUES(?1, 'excel.exe', 50000)",
        params![id_tbl as i64],
    )
    .expect("insert table occ");
    drop(conn);

    h.start_daemon();
    let mut client = h.connect();

    let Reply::ClipsPage { items } = client.send(Request::ListClips { limit: 10 }).reply else {
        panic!("expected ClipsPage");
    };
    assert_eq!(items.len(), 2);
    assert_eq!(items[0].id, id_tbl);
    assert_eq!(items[0].kind, WireClipKind::Table);
    assert_eq!(items[1].id, id_rich);
    assert_eq!(items[1].kind, WireClipKind::RichText);

    // GetClipHtml returns companion CF_HTML and converts cleanly to Markdown.
    let Reply::ClipHtml { html } = client.send(Request::GetClipHtml { clip_id: id_rich }).reply
    else {
        panic!("expected ClipHtml");
    };
    let md = html_to_markdown(&html).expect("html to md");
    assert!(md.contains("# Title"));
    assert!(md.contains("[Site](https://clipvaz.dev)"));

    // Table without HTML returns NotFound for GetClipHtml, and full TSV converts cleanly.
    assert_eq!(
        client.send(Request::GetClipHtml { clip_id: id_tbl }).reply,
        Reply::Error {
            code: WireErrorCode::NotFound
        }
    );
    let Reply::ClipBody { body: fetched_tsv } =
        client.send(Request::GetClipBody { clip_id: id_tbl }).reply
    else {
        panic!("expected ClipBody");
    };
    let parsed = detect_tsv_table(&fetched_tsv).expect("detect tsv");
    assert!(
        table_to_markdown(&parsed)
            .expect("md")
            .contains("| sku | price |")
    );
    assert!(table_to_csv(&parsed).expect("csv").contains("A1,100"));
    assert!(
        table_to_json(&parsed)
            .expect("json")
            .contains("\"sku\": \"B2\"")
    );
    assert_eq!(table_to_sql_in(&parsed).expect("sql"), "IN ('A1', 'B2')");

    // Verify schema v6 clip_format_blobs exists and accepts RTF + SVG companion blobs cleanly.
    let conn = Connection::open(&h.db_path).expect("reopen db for v6 check");
    let ver: i64 = conn
        .query_row("SELECT version FROM schema_meta WHERE id = 1", [], |r| {
            r.get(0)
        })
        .expect("schema version");
    assert!(ver >= 6);
    conn.execute(
        "INSERT INTO clip_format_blobs(clip_id, format_tag, payload) VALUES(?1, 'Rich Text Format', ?2)",
        params![id_rich as i64, b"{\\rtf1\\ansi Title}".as_slice()],
    )
    .expect("insert rtf blob");
    conn.execute(
        "INSERT INTO clip_format_blobs(clip_id, format_tag, payload) VALUES(?1, 'image/svg+xml', ?2)",
        params![id_rich as i64, b"<svg xmlns=\"http://www.w3.org/2000/svg\"></svg>".as_slice()],
    )
    .expect("insert svg blob");
    drop(conn);

    drop(client);
    h.stop_daemon();
}

#[test]
fn e2e_file_preview_and_standalone_png_thumbnail_over_named_pipe() {
    const TINY_1X1_PNG: &[u8] = &[
        0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48, 0x44,
        0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x02, 0x00, 0x00, 0x00, 0x90,
        0x77, 0x53, 0xDE, 0x00, 0x00, 0x00, 0x0C, 0x49, 0x44, 0x41, 0x54, 0x08, 0xD7, 0x63, 0xF8,
        0xCF, 0xC0, 0x00, 0x00, 0x03, 0x01, 0x01, 0x00, 0x18, 0xDD, 0x8D, 0xB0, 0x00, 0x00, 0x00,
        0x00, 0x49, 0x45, 0x4E, 0x44, 0xAE, 0x42, 0x60, 0x82,
    ];

    let mut h = E2eHarness::new("file-preview-png");
    h.start_daemon();
    h.stop_daemon();

    let work_dir = h.db_path.parent().expect("parent").join("files");
    std::fs::create_dir_all(&work_dir).expect("mkdir files");
    let img_file = work_dir.join("banner.png");
    let code_file = work_dir.join("app.rs");
    let env_file = work_dir.join(".env");
    let missing_file = work_dir.join("deleted.pdf");
    std::fs::write(&img_file, TINY_1X1_PNG).expect("write png");
    std::fs::write(&code_file, "pub fn answer() -> u32 { 42 }\n").expect("write rs");
    std::fs::write(&env_file, "API_SECRET=super_secret_token").expect("write env");

    // Seed standalone PNG image clip + 4 FileList clips (image, code, sensitive .env, missing).
    let png_hash = *blake3::hash(TINY_1X1_PNG).as_bytes();
    let hex: String = png_hash.iter().map(|b| format!("{b:02x}")).collect();
    let media_bucket = h
        .db_path
        .parent()
        .expect("parent")
        .join("media")
        .join(&hex[..2]);
    std::fs::create_dir_all(&media_bucket).expect("mkdir media");
    let rel_path = format!("{}/{hex}.blob", &hex[..2]);
    std::fs::write(media_bucket.join(format!("{hex}.blob")), TINY_1X1_PNG).expect("write blob");

    let conn = Connection::open(&h.db_path).expect("open db");
    conn.execute(
        "INSERT INTO media_blobs(hash, rel_path, byte_len, mime, created_ms)
         VALUES(?1, ?2, ?3, 'image/png', 10000)",
        params![png_hash.as_slice(), rel_path, TINY_1X1_PNG.len() as i64],
    )
    .expect("insert png media_blob");
    conn.execute(
        "INSERT INTO clips(kind, content_hash, preview, pinned, use_count, latest_ms, last_counted_ms, created_ms, is_sensitive)
         VALUES('image', ?1, 'Image 1×1 · 1 KB (PNG)', 0, 1, 10000, 10000, 10000, 0)",
        params![blake3::hash(b"standalone-png").as_bytes().as_slice()],
    )
    .expect("insert png clip");
    let id_png = conn.last_insert_rowid() as u64;
    conn.execute(
        "INSERT INTO clip_bodies(clip_id, body, html_body) VALUES(?1, 'Image 1×1 · 1 KB (PNG)', NULL)",
        params![id_png as i64],
    )
    .expect("insert png body");
    conn.execute(
        "INSERT INTO clip_media(clip_id, media_hash) VALUES(?1, ?2)",
        params![id_png as i64, png_hash.as_slice()],
    )
    .expect("insert clip_media");

    let insert_file = |tag: &[u8], path: &Path, preview: &str, ts: i64| -> u64 {
        let p_str = path.to_string_lossy().into_owned();
        conn.execute(
            "INSERT INTO clips(kind, content_hash, preview, pinned, use_count, latest_ms, last_counted_ms, created_ms, is_sensitive)
             VALUES('file_list', ?1, ?2, 0, 1, ?3, ?3, ?3, 0)",
            params![blake3::hash(tag).as_bytes().as_slice(), preview, ts],
        )
        .expect("insert file clip");
        let cid = conn.last_insert_rowid();
        conn.execute(
            "INSERT INTO clip_bodies(clip_id, body, html_body) VALUES(?1, ?2, NULL)",
            params![cid, p_str],
        )
        .expect("insert file body");
        cid as u64
    };
    let id_img_file = insert_file(b"f-img", &img_file, "banner.png", 20_000);
    let id_code_file = insert_file(b"f-code", &code_file, "app.rs", 30_000);
    let id_env_file = insert_file(b"f-env", &env_file, ".env", 40_000);
    let id_missing_file = insert_file(b"f-miss", &missing_file, "deleted.pdf", 50_000);
    drop(conn);

    h.start_daemon();
    let mut client = h.connect();

    // 1. Standalone PNG clipboard clip decodes via GDI+ GetClipThumbnail.
    let Reply::ClipThumbnail {
        width,
        height,
        orig_width,
        orig_height,
        bgra_premul,
        ..
    } = client
        .send(Request::GetClipThumbnail {
            clip_id: id_png,
            max_width: 64,
            max_height: 64,
        })
        .reply
    else {
        panic!("expected ClipThumbnail for standalone PNG");
    };
    assert_eq!((width, height, orig_width, orig_height), (1, 1, 1, 1));
    assert_eq!(bgra_premul.len(), 4);

    // 2. Explorer image file (.png) reports has_image_thumb=true AND returns valid thumbnail!
    let Reply::FilePreview {
        has_image_thumb,
        missing_count,
        ..
    } = client
        .send(Request::GetFilePreview {
            clip_id: id_img_file,
        })
        .reply
    else {
        panic!("expected FilePreview for image file");
    };
    assert!(has_image_thumb);
    assert_eq!(missing_count, 0);
    assert!(matches!(
        client
            .send(Request::GetClipThumbnail {
                clip_id: id_img_file,
                max_width: 64,
                max_height: 64,
            })
            .reply,
        Reply::ClipThumbnail {
            orig_width: 1,
            orig_height: 1,
            ..
        }
    ));

    // 3. Code file returns bounded UTF-8 snippet.
    let Reply::FilePreview {
        snippet,
        has_image_thumb,
        ..
    } = client
        .send(Request::GetFilePreview {
            clip_id: id_code_file,
        })
        .reply
    else {
        panic!("expected FilePreview for code file");
    };
    assert!(!has_image_thumb);
    assert!(snippet.unwrap_or_default().contains("pub fn answer()"));

    // 4. Sensitive .env file hides contents completely.
    let Reply::FilePreview { snippet, .. } = client
        .send(Request::GetFilePreview {
            clip_id: id_env_file,
        })
        .reply
    else {
        panic!("expected FilePreview for .env");
    };
    assert!(!snippet.unwrap_or_default().contains("super_secret_token"));

    // 5. Missing file reports missing_count == 1 cleanly without crashing.
    let Reply::FilePreview {
        summary,
        missing_count,
        ..
    } = client
        .send(Request::GetFilePreview {
            clip_id: id_missing_file,
        })
        .reply
    else {
        panic!("expected FilePreview for missing file");
    };
    assert_eq!(missing_count, 1);
    assert!(summary.contains("Missing"));

    // 6. PasteAsFile on standalone PNG succeeds (rejects FileList with InvalidInput).
    let seq = client.seq();
    assert!(matches!(
        client
            .send(Request::PasteAsFile {
                sequence: seq,
                clip_id: id_png,
                target_hwnd: 0,
                target_pid: 0,
                observed_sequence: u32::MAX,
            })
            .reply,
        Reply::PasteResult { .. }
    ));
    let seq = client.seq();
    assert_eq!(
        client
            .send(Request::PasteAsFile {
                sequence: seq,
                clip_id: id_img_file,
                target_hwnd: 0,
                target_pid: 0,
                observed_sequence: 0,
            })
            .reply,
        Reply::Error {
            code: WireErrorCode::InvalidInput
        }
    );

    // 7. ResizeImageAsFile (50%) on PNG succeeds, and DetectQr on 1x1 blank PNG cleanly returns NotFound.
    let seq = client.seq();
    assert!(matches!(
        client
            .send(Request::ResizeImageAsFile {
                sequence: seq,
                clip_id: id_png,
                scale_percent: 50,
                target_hwnd: 0,
                target_pid: 0,
                observed_sequence: u32::MAX,
            })
            .reply,
        Reply::PasteResult { .. }
    ));
    assert_eq!(
        client.send(Request::DetectQr { clip_id: id_png }).reply,
        Reply::Error {
            code: WireErrorCode::NotFound
        }
    );

    drop(client);
    h.stop_daemon();
}

#[test]
fn e2e_p4_01_sensitive_guard_and_confirmed_paste_over_named_pipe() {
    let mut h = E2eHarness::new("p4-01-sensitive");
    h.start_daemon();
    h.stop_daemon();

    let secret = "sk-proj-1234567890abcdef9a3f";
    let conn = Connection::open(&h.db_path).expect("open db");
    conn.execute(
        "INSERT INTO clips(kind, content_hash, preview, pinned, use_count, latest_ms, last_counted_ms, created_ms, is_sensitive)
         VALUES('text', ?1, 'sk-proj-••••9a3f', 0, 1, 60000, 60000, 60000, 1)",
        params![blake3::hash(secret.as_bytes()).as_bytes().as_slice()],
    )
    .expect("insert sensitive clip");
    let id_sens = conn.last_insert_rowid() as u64;
    conn.execute(
        "INSERT INTO clip_bodies(clip_id, body, html_body) VALUES(?1, ?2, NULL)",
        params![id_sens as i64, secret],
    )
    .expect("insert sensitive body");
    drop(conn);

    h.start_daemon();
    let mut client = h.connect();

    // Normal GetClipBody and CopyClip reject sensitive clips with PermissionDenied (`AC-23.7`).
    assert_eq!(
        client.send(Request::GetClipBody { clip_id: id_sens }).reply,
        Reply::Error {
            code: WireErrorCode::PermissionDenied
        }
    );
    let seq = client.seq();
    assert_eq!(
        client
            .send(Request::CopyClip {
                sequence: seq,
                clip_id: id_sens,
                observed_sequence: 0,
            })
            .reply,
        Reply::Error {
            code: WireErrorCode::PermissionDenied
        }
    );

    // SearchClips does NOT return sensitive items (`AC-23.1`).
    assert_eq!(
        client
            .send(Request::SearchClips {
                text: "sk-proj".to_owned(),
                pinned_only: false,
                source_app: None,
                since_ms: None,
                limit: 10,
            })
            .reply,
        Reply::ClipsPage { items: vec![] }
    );

    // Explicitly confirmed sensitive paste succeeds (`P4-01`) without touching live OS clipboard.
    assert!(
        h.db_path
            .parent()
            .expect("parent")
            .join("key.dpapi")
            .exists(),
        "daemon must create DPAPI-wrapped AES-256-GCM key on startup"
    );
    let seq = client.seq();
    assert!(matches!(
        client
            .send(Request::PasteSensitiveConfirmed {
                sequence: seq,
                clip_id: id_sens,
                target_hwnd: 0,
                target_pid: 0,
                observed_sequence: u32::MAX,
            })
            .reply,
        Reply::PasteResult { .. }
    ));

    // P4-06: built-in password manager blacklist + live custom blacklist persistence across restart.
    let Reply::Blacklist { defaults, custom } = client.send(Request::GetBlacklist).reply else {
        panic!("expected Blacklist");
    };
    assert!(defaults.iter().any(|a| a == "keepassxc.exe"));
    assert!(defaults.iter().any(|a| a == "1password.exe"));
    assert!(defaults.iter().any(|a| a == "bitwarden.exe"));
    assert!(custom.is_empty());

    let seq = client.seq();
    assert!(matches!(
        client
            .send(Request::SetAppBlacklisted {
                sequence: seq,
                app_exe: "MyVaultApp.EXE".to_owned(),
                blacklisted: true,
            })
            .reply,
        Reply::MutationOk { .. }
    ));
    drop(client);
    h.stop_daemon();

    // Restart daemon and verify custom blacklist persisted in SQLite.
    h.start_daemon();
    let mut client2 = h.connect();
    let Reply::Blacklist {
        custom: persisted, ..
    } = client2.send(Request::GetBlacklist).reply
    else {
        panic!("expected Blacklist after restart");
    };
    assert_eq!(persisted, vec!["myvaultapp.exe".to_owned()]);

    // Media Quota + Auto-Prune IPC contract (AC-01.9, AC-28.3).
    let Reply::StorageStats {
        media_quota_mb: default_quota,
        ..
    } = client2.send(Request::GetStorageStats).reply
    else {
        panic!("expected StorageStats");
    };
    assert_eq!(default_quota, 256);

    let seq = client2.seq();
    assert!(matches!(
        client2
            .send(Request::SetMediaQuota {
                sequence: seq,
                quota_mb: 512,
            })
            .reply,
        Reply::MutationOk { .. }
    ));

    let seq = client2.seq();
    assert!(matches!(
        client2
            .send(Request::PruneStorageNow { sequence: seq })
            .reply,
        Reply::PruneOk { .. }
    ));

    let Reply::StorageStats {
        media_quota_mb: updated_quota,
        ..
    } = client2.send(Request::GetStorageStats).reply
    else {
        panic!("expected StorageStats after update");
    };
    assert_eq!(updated_quota, 512);

    drop(client2);
    h.stop_daemon();
}

#[test]
fn e2e_p4_03_local_templates_convert_and_placeholders_over_named_pipe() {
    let mut h = E2eHarness::new("p4-03-templates");
    h.start_daemon();
    h.stop_daemon();

    // Seed an unpinned text clip containing literal `{{clip}}`, a sensitive clip, and an image clip.
    let conn = Connection::open(&h.db_path).expect("open db");
    let raw_unpinned = "Snippet with literal {{clip}} token";
    conn.execute(
        "INSERT INTO clips(kind, content_hash, preview, pinned, use_count, latest_ms, last_counted_ms, created_ms, is_sensitive)
         VALUES('text', ?1, ?2, 0, 1, 70000, 70000, 70000, 0)",
        params![blake3::hash(raw_unpinned.as_bytes()).as_bytes().as_slice(), raw_unpinned],
    )
    .expect("insert unpinned clip");
    let id_unpinned = conn.last_insert_rowid() as u64;
    conn.execute(
        "INSERT INTO clip_bodies(clip_id, body, html_body) VALUES(?1, ?2, NULL)",
        params![id_unpinned as i64, raw_unpinned],
    )
    .expect("insert unpinned body");

    let raw_sens = "sk-proj-secret000000000000";
    conn.execute(
        "INSERT INTO clips(kind, content_hash, preview, pinned, use_count, latest_ms, last_counted_ms, created_ms, is_sensitive)
         VALUES('text', ?1, 'sk-proj-••••0000', 0, 1, 71000, 71000, 71000, 1)",
        params![blake3::hash(raw_sens.as_bytes()).as_bytes().as_slice()],
    )
    .expect("insert sensitive clip");
    let id_sens = conn.last_insert_rowid() as u64;
    conn.execute(
        "INSERT INTO clip_bodies(clip_id, body, html_body) VALUES(?1, ?2, NULL)",
        params![id_sens as i64, raw_sens],
    )
    .expect("insert sensitive body");

    conn.execute(
        "INSERT INTO clips(kind, content_hash, preview, pinned, use_count, latest_ms, last_counted_ms, created_ms, is_sensitive)
         VALUES('image', ?1, 'Image 1x1', 0, 1, 72000, 72000, 72000, 0)",
        params![blake3::hash(b"img-e2e-tpl").as_bytes().as_slice()],
    )
    .expect("insert image clip");
    let id_img = conn.last_insert_rowid() as u64;
    conn.execute(
        "INSERT INTO clip_bodies(clip_id, body, html_body) VALUES(?1, '', NULL)",
        params![id_img as i64],
    )
    .expect("insert image body");
    drop(conn);

    h.start_daemon();
    let mut client = h.connect();

    // 1. Convert ANY eligible text clip (unpinned!) into an independent template with escaped braces.
    let seq = client.seq();
    let Reply::TemplateOk {
        template: converted,
        ..
    } = client
        .send(Request::ConvertClipToTemplate {
            sequence: seq,
            clip_id: id_unpinned,
            title: "Literal Clip".to_owned(),
            shortcut: "//lit".to_owned(),
        })
        .reply
    else {
        panic!("expected TemplateOk converting unpinned clip");
    };
    assert_eq!(converted.version, 1);
    assert!(!converted.uses_clip);
    assert!(converted.variables.is_empty());

    // 2. Reject sensitive clip (PermissionDenied) and image clip (InvalidInput).
    let seq = client.seq();
    assert_eq!(
        client
            .send(Request::ConvertClipToTemplate {
                sequence: seq,
                clip_id: id_sens,
                title: "Nope".to_owned(),
                shortcut: String::new(),
            })
            .reply,
        Reply::Error {
            code: WireErrorCode::PermissionDenied
        }
    );
    let seq = client.seq();
    assert_eq!(
        client
            .send(Request::ConvertClipToTemplate {
                sequence: seq,
                clip_id: id_img,
                title: "Img".to_owned(),
                shortcut: String::new(),
            })
            .reply,
        Reply::Error {
            code: WireErrorCode::InvalidInput
        }
    );

    // 3. Create template with `{{date}}`, `{{time}}`, and interactive `{{nama}}`.
    let seq = client.seq();
    let Reply::TemplateOk { template: t_cs, .. } = client
        .send(Request::CreateTemplate {
            sequence: seq,
            title: "CS Greeting".to_owned(),
            shortcut: "//greet".to_owned(),
            category: "Support".to_owned(),
            tags: "cs,halo".to_owned(),
            body: "Halo {{nama}} pada {{date}} {{time}}".to_owned(),
        })
        .reply
    else {
        panic!("expected TemplateOk on CreateTemplate");
    };
    assert_eq!(t_cs.variables, vec!["nama".to_owned()]);
    assert!(!t_cs.uses_clip);

    // 4. Local search by shortcut label finds CS Greeting.
    let Reply::TemplatesPage { items } = client
        .send(Request::ListTemplates {
            query: Some("//greet".to_owned()),
            limit: 20,
        })
        .reply
    else {
        panic!("expected TemplatesPage");
    };
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].id, t_cs.id);

    // 5. Optimistic version check: stale version rejected with Conflict, valid version increments to 2.
    let seq = client.seq();
    assert_eq!(
        client
            .send(Request::UpdateTemplate {
                sequence: seq,
                template_id: t_cs.id,
                expected_version: 99,
                title: "Stale".to_owned(),
                shortcut: String::new(),
                category: String::new(),
                tags: String::new(),
                body: "Stale".to_owned(),
            })
            .reply,
        Reply::Error {
            code: WireErrorCode::Conflict
        }
    );
    let seq = client.seq();
    let Reply::TemplateOk {
        template: t_cs_v2, ..
    } = client
        .send(Request::UpdateTemplate {
            sequence: seq,
            template_id: t_cs.id,
            expected_version: 1,
            title: "CS Greeting v2".to_owned(),
            shortcut: "//greet".to_owned(),
            category: "Support".to_owned(),
            tags: "cs".to_owned(),
            body: "Hi {{nama}} ({{date}})".to_owned(),
        })
        .reply
    else {
        panic!("expected TemplateOk v2");
    };
    assert_eq!(t_cs_v2.version, 2);

    // 6. UseTemplate rejects missing required variable and stale version, succeeds on v2 + value.
    let seq = client.seq();
    assert_eq!(
        client
            .send(Request::UseTemplate {
                sequence: seq,
                template_id: t_cs.id,
                expected_version: 2,
                values: vec![],
                target_hwnd: 0,
                target_pid: 0,
                observed_sequence: u32::MAX,
            })
            .reply,
        Reply::Error {
            code: WireErrorCode::InvalidInput
        }
    );
    let seq = client.seq();
    assert_eq!(
        client
            .send(Request::UseTemplate {
                sequence: seq,
                template_id: t_cs.id,
                expected_version: 1,
                values: vec![("nama".to_owned(), "Budi".to_owned())],
                target_hwnd: 0,
                target_pid: 0,
                observed_sequence: u32::MAX,
            })
            .reply,
        Reply::Error {
            code: WireErrorCode::Conflict
        }
    );
    let seq = client.seq();
    assert!(matches!(
        client
            .send(Request::UseTemplate {
                sequence: seq,
                template_id: t_cs.id,
                expected_version: 2,
                values: vec![("nama".to_owned(), "Budi".to_owned())],
                target_hwnd: 0,
                target_pid: 0,
                observed_sequence: u32::MAX,
            })
            .reply,
        Reply::PasteResult { .. }
    ));

    // 7. DeleteTemplate removes template cleanly.
    let seq = client.seq();
    assert!(matches!(
        client
            .send(Request::DeleteTemplate {
                sequence: seq,
                template_id: t_cs.id,
            })
            .reply,
        Reply::MutationOk { .. }
    ));
    let Reply::TemplatesPage { items: remaining } = client
        .send(Request::ListTemplates {
            query: None,
            limit: 20,
        })
        .reply
    else {
        panic!("expected TemplatesPage");
    };
    assert_eq!(remaining.len(), 1);
    assert_eq!(remaining[0].id, converted.id);

    // 8. P4-06 Locale persistence (`en` default -> `id`) + FR-25 Config Pack Export/Import (`NEG-19`).
    let Reply::Snapshot {
        locale: def_loc, ..
    } = client.send(Request::GetSnapshot).reply
    else {
        panic!("expected Snapshot");
    };
    assert_eq!(def_loc, "en");

    let seq = client.seq();
    assert!(matches!(
        client
            .send(Request::SetLocale {
                sequence: seq,
                locale: "id".to_owned(),
            })
            .reply,
        Reply::MutationOk { .. }
    ));
    let Reply::Snapshot { locale: id_loc, .. } = client.send(Request::GetSnapshot).reply else {
        panic!("expected Snapshot after SetLocale");
    };
    assert_eq!(id_loc, "id");

    // Export config pack excludes raw history clips and includes locale + templates.
    let Reply::ConfigPack { json: exported } = client.send(Request::ExportConfigPack).reply else {
        panic!("expected ConfigPack");
    };
    assert!(exported.contains("\"locale\": \"id\""));
    assert!(exported.contains("Literal Clip"));
    assert!(!exported.contains("sk-proj-secret000000000000"));

    // Malformed / invalid-placeholder config pack is rejected atomically without mutating locale (`NEG-19`).
    let seq = client.seq();
    assert_eq!(
        client
            .send(Request::ImportConfigPack {
                sequence: seq,
                json: r#"{"schema_version":1,"locale":"en","media_quota_mb":128,"templates":[{"title":"Bad","body":"{{UPPER}}"}]}"#.to_owned(),
            })
            .reply,
        Reply::Error {
            code: WireErrorCode::InvalidInput
        }
    );
    let Reply::Snapshot {
        locale: still_id, ..
    } = client.send(Request::GetSnapshot).reply
    else {
        panic!("expected Snapshot");
    };
    assert_eq!(still_id, "id");

    // Valid ConfigPack import succeeds atomically.
    let seq = client.seq();
    assert!(matches!(
        client
            .send(Request::ImportConfigPack {
                sequence: seq,
                json: exported,
            })
            .reply,
        Reply::ConfigImported {
            templates_imported: 1,
            ..
        }
    ));

    drop(client);
    h.stop_daemon();
}

#[test]
fn e2e_webp_lossless_blob_and_explorer_webp_avif_preview_over_named_pipe() {
    let mut h = E2eHarness::new("webp-avif");
    h.start_daemon();
    h.stop_daemon();

    // Minimal valid 1x1 lossless WebP (VP8L) generated by image-webp.
    let mut webp_bytes = Vec::new();
    image_webp::WebPEncoder::new(&mut webp_bytes)
        .encode(
            &[0x20, 0x90, 0xF0, 0xFF],
            1,
            1,
            image_webp::ColorType::Rgba8,
        )
        .expect("encode 1x1 webp");

    let sample_dir = h.db_path.parent().expect("parent").join("webp_samples");
    std::fs::create_dir_all(&sample_dir).expect("mkdir");
    let webp_file = sample_dir.join("sample.webp");
    std::fs::write(&webp_file, &webp_bytes).expect("write webp file");
    let avif_file = sample_dir.join("photo.avif");
    std::fs::write(&avif_file, b"\x00\x00\x00\x1cftypavif").expect("write avif stub");

    let media_dir = h.db_path.parent().expect("parent").join("media");
    std::fs::create_dir_all(&media_dir).expect("mkdir media");
    let webp_hash = *blake3::hash(&webp_bytes).as_bytes();
    let webp_rel = format!("{}.blob", blake3::Hash::from_bytes(webp_hash).to_hex());
    std::fs::write(media_dir.join(&webp_rel), &webp_bytes).expect("write webp blob");

    let conn = Connection::open(&h.db_path).expect("open db");
    conn.execute(
        "INSERT INTO media_blobs(hash, rel_path, byte_len, mime, created_ms)
         VALUES(?1, ?2, ?3, 'image/webp', 80000)",
        params![webp_hash.as_slice(), webp_rel, webp_bytes.len() as i64],
    )
    .expect("insert webp blob row");
    conn.execute(
        "INSERT INTO clips(kind, content_hash, preview, pinned, use_count, latest_ms, last_counted_ms, created_ms, is_sensitive)
         VALUES('image', ?1, 'Image 1x1 (WebP)', 0, 1, 80000, 80000, 80000, 0)",
        params![webp_hash.as_slice()],
    )
    .expect("insert webp clip");
    let id_webp = conn.last_insert_rowid() as u64;
    conn.execute(
        "INSERT INTO clip_bodies(clip_id, body, html_body) VALUES(?1, '', NULL)",
        params![id_webp as i64],
    )
    .expect("insert webp body");
    conn.execute(
        "INSERT INTO clip_media(clip_id, media_hash) VALUES(?1, ?2)",
        params![id_webp as i64, webp_hash.as_slice()],
    )
    .expect("attach webp media");

    let webp_path_str = webp_file.to_string_lossy().into_owned();
    conn.execute(
        "INSERT INTO clips(kind, content_hash, preview, pinned, use_count, latest_ms, last_counted_ms, created_ms, is_sensitive)
         VALUES('file_list', ?1, 'sample.webp', 0, 1, 81000, 81000, 81000, 0)",
        params![blake3::hash(webp_path_str.as_bytes()).as_bytes().as_slice()],
    )
    .expect("insert webp file clip");
    let id_webp_file = conn.last_insert_rowid() as u64;
    conn.execute(
        "INSERT INTO clip_bodies(clip_id, body, html_body) VALUES(?1, ?2, NULL)",
        params![id_webp_file as i64, webp_path_str],
    )
    .expect("insert webp file body");

    let avif_path_str = avif_file.to_string_lossy().into_owned();
    conn.execute(
        "INSERT INTO clips(kind, content_hash, preview, pinned, use_count, latest_ms, last_counted_ms, created_ms, is_sensitive)
         VALUES('file_list', ?1, 'photo.avif', 0, 1, 82000, 82000, 82000, 0)",
        params![blake3::hash(avif_path_str.as_bytes()).as_bytes().as_slice()],
    )
    .expect("insert avif file clip");
    let id_avif_file = conn.last_insert_rowid() as u64;
    conn.execute(
        "INSERT INTO clip_bodies(clip_id, body, html_body) VALUES(?1, ?2, NULL)",
        params![id_avif_file as i64, avif_path_str],
    )
    .expect("insert avif file body");
    drop(conn);

    h.start_daemon();
    let mut client = h.connect();

    // 1. Stored `image/webp` clip decodes cleanly via GetClipThumbnail over Named Pipe.
    let Reply::ClipThumbnail {
        width,
        height,
        orig_width,
        orig_height,
        bgra_premul,
        ..
    } = client
        .send(Request::GetClipThumbnail {
            clip_id: id_webp,
            max_width: 64,
            max_height: 64,
        })
        .reply
    else {
        panic!("expected ClipThumbnail for stored image/webp");
    };
    assert_eq!((width, height, orig_width, orig_height), (1, 1, 1, 1));
    assert_eq!(bgra_premul, vec![0xF0, 0x90, 0x20, 0xFF]);

    // 2. Explorer `.webp` file reports has_image_thumb=true AND returns valid thumbnail.
    let Reply::FilePreview {
        has_image_thumb, ..
    } = client
        .send(Request::GetFilePreview {
            clip_id: id_webp_file,
        })
        .reply
    else {
        panic!("expected FilePreview for .webp file");
    };
    assert!(has_image_thumb);
    assert!(matches!(
        client
            .send(Request::GetClipThumbnail {
                clip_id: id_webp_file,
                max_width: 64,
                max_height: 64,
            })
            .reply,
        Reply::ClipThumbnail {
            orig_width: 1,
            orig_height: 1,
            ..
        }
    ));

    // 3. Explorer `.avif` file is recognized as Image (`has_image_thumb=true`) cleanly without crashing on invalid stub.
    let Reply::FilePreview {
        has_image_thumb: avif_thumb,
        missing_count,
        ..
    } = client
        .send(Request::GetFilePreview {
            clip_id: id_avif_file,
        })
        .reply
    else {
        panic!("expected FilePreview for .avif file");
    };
    assert!(avif_thumb);
    assert_eq!(missing_count, 0);

    // 4. Lazy-load pagination (`ListClipsPage`) over Named Pipe returns exact pages and `has_more`.
    let Reply::ClipsPagePaged {
        items: p1,
        has_more: more1,
    } = client
        .send(Request::ListClipsPage {
            limit: 2,
            offset: 0,
        })
        .reply
    else {
        panic!("expected ClipsPagePaged page 1");
    };
    assert_eq!(p1.len(), 2);
    assert!(more1);

    let Reply::ClipsPagePaged {
        items: p2,
        has_more: more2,
    } = client
        .send(Request::ListClipsPage {
            limit: 2,
            offset: 2,
        })
        .reply
    else {
        panic!("expected ClipsPagePaged page 2");
    };
    assert_eq!(p2.len(), 1);
    assert!(!more2);
    assert_ne!(p1[0].id, p2[0].id);

    // 5. P4-06 Per-App Shift+Insert persistence + P3-04 Local PDF Compression over Named Pipe.
    let seq = client.seq();
    assert!(matches!(
        client
            .send(Request::SetAppShiftInsert {
                sequence: seq,
                app_exe: "Mintty.EXE".to_owned(),
                enabled: true,
            })
            .reply,
        Reply::MutationOk { .. }
    ));
    let Reply::ShiftInsertApps { apps } = client.send(Request::GetShiftInsertApps).reply else {
        panic!("expected ShiftInsertApps");
    };
    assert_eq!(apps, vec!["mintty.exe".to_owned()]);

    // Build a minimal valid uncompressed PDF on disk and compress it over Named Pipe.
    use lopdf::dictionary;
    let pdf_path = sample_dir.join("e2e-doc.pdf");
    let mut doc = lopdf::Document::with_version("1.5");
    let pages_id = doc.new_object_id();
    let content = format!(
        "BT /F1 12 Tf 72 720 Td {} ET",
        "(Clipvaz E2E PDF compression test line) Tj T* ".repeat(80)
    );
    let content_id = doc.add_object(lopdf::Stream::new(
        lopdf::Dictionary::new(),
        content.into_bytes(),
    ));
    let page_id = doc.add_object(dictionary! {
        "Type" => "Page",
        "Parent" => pages_id,
        "Contents" => content_id,
        "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
    });
    doc.objects.insert(
        pages_id,
        lopdf::Object::Dictionary(dictionary! {
            "Type" => "Pages",
            "Kids" => vec![page_id.into()],
            "Count" => 1,
        }),
    );
    let catalog_id = doc.add_object(dictionary! {
        "Type" => "Catalog",
        "Pages" => pages_id,
    });
    doc.trailer.set("Root", catalog_id);
    doc.save(&pdf_path).expect("save e2e pdf");

    let seq = client.seq();
    let Reply::PdfCompressed {
        original_bytes,
        output_bytes,
        output_path,
        smaller,
        ..
    } = client
        .send(Request::CompressPdf {
            sequence: seq,
            input_path: pdf_path.to_string_lossy().into_owned(),
        })
        .reply
    else {
        panic!("expected PdfCompressed");
    };
    assert!(smaller);
    assert!(output_bytes < original_bytes);
    assert!(std::path::Path::new(&output_path).exists());

    // 6. P2-05 OLE Drag-Out staged export (stages PNG for WebP clip, never exposes DB/media path).
    let Reply::DragExportReady {
        file_path: Some(staged_png),
        ..
    } = client
        .send(Request::PrepareDragExport { clip_id: id_webp })
        .reply
    else {
        panic!("expected DragExportReady with staged PNG");
    };
    assert!(staged_png.ends_with(".png"));
    assert!(std::path::Path::new(&staged_png).exists());
    assert!(!staged_png.contains("media"));
    let _ = std::fs::remove_file(&staged_png);

    // 7. P2-01 Custom Hotkey preset persistence & live reload over Named Pipe.
    let Reply::HotkeySettings {
        preset: def_preset, ..
    } = client.send(Request::GetHotkeySettings).reply
    else {
        panic!("expected HotkeySettings");
    };
    assert_eq!(def_preset, "win_v");
    let seq = client.seq();
    assert!(matches!(
        client
            .send(Request::SetHotkeyPreset {
                sequence: seq,
                preset: "alt_v".to_owned(),
            })
            .reply,
        Reply::MutationOk { .. }
    ));
    let Reply::HotkeySettings {
        preset: updated_preset,
        ..
    } = client.send(Request::GetHotkeySettings).reply
    else {
        panic!("expected HotkeySettings after update");
    };
    assert_eq!(updated_preset, "alt_v");

    // 8. P3-05 Structured Field Extraction (`FR-30`) roundtrip via GetClipBody + PasteText.
    let labeled = "Nama: Budi Santoso\nNo. HP: 0812-9999\nKota: Bandung";
    let Some(clipvaz_core::structured_extract::StructuredExtraction::LabeledFields(fields)) =
        clipvaz_core::structured_extract::extract_structured_parts(labeled)
    else {
        panic!("expected LabeledFields");
    };
    assert_eq!(fields[1].label, "No. HP");
    assert_eq!(fields[1].value, "0812-9999");
    let seq = client.seq();
    assert!(matches!(
        client
            .send(Request::PasteText {
                sequence: seq,
                text: fields[1].value.clone(),
                target_hwnd: 0,
                target_pid: 0,
                observed_sequence: u32::MAX,
            })
            .reply,
        Reply::PasteResult { .. }
    ));

    drop(client);
    h.stop_daemon();
}

#[test]
fn e2e_wave1_rich_previews_gif_animation_zip_and_font_over_named_pipe() {
    let mut h = E2eHarness::new("wave1-rich-previews");
    h.start_daemon();
    h.stop_daemon();
    let dir = h.db_path.parent().expect("parent").join("wave1_files");
    std::fs::create_dir_all(&dir).expect("mkdir wave1_files");

    // 1. Minimal valid 2-frame animated GIF89a (1x1 px, 100ms delay per frame).
    let gif_path = dir.join("anim.gif");
    #[rustfmt::skip]
    let gif_bytes: &[u8] = &[
        b'G', b'I', b'F', b'8', b'9', b'a',
        0x01, 0x00, 0x01, 0x00, 0x80, 0x00, 0x00,
        0xFF, 0x00, 0x00, 0x00, 0x00, 0xFF,
        0x21, 0xF9, 0x04, 0x00, 0x0A, 0x00, 0x00, 0x00,
        0x2C, 0x00, 0x00, 0x00, 0x00, 0x01, 0x00, 0x01, 0x00, 0x00,
        0x02, 0x02, 0x44, 0x01, 0x00,
        0x21, 0xF9, 0x04, 0x00, 0x0A, 0x00, 0x00, 0x00,
        0x2C, 0x00, 0x00, 0x00, 0x00, 0x01, 0x00, 0x01, 0x00, 0x00,
        0x02, 0x02, 0x4C, 0x01, 0x00,
        0x3B,
    ];
    std::fs::write(&gif_path, gif_bytes).expect("write anim.gif");

    // 2. Minimal valid ZIP archive with 2 entries.
    let zip_path = dir.join("bundle.zip");
    let mut zip_bytes = Vec::new();
    let mut cd = Vec::new();
    for &(name, comp, uncomp) in &[
        ("docs/readme.md", 120u32, 400u32),
        ("app.bin", 500u32, 900u32),
    ] {
        let local_off = zip_bytes.len() as u32;
        zip_bytes.extend_from_slice(&0x0403_4b50u32.to_le_bytes());
        zip_bytes.extend_from_slice(&[0u8; 22]);
        zip_bytes.extend_from_slice(&(name.len() as u16).to_le_bytes());
        zip_bytes.extend_from_slice(&0u16.to_le_bytes());
        zip_bytes.extend_from_slice(name.as_bytes());
        cd.extend_from_slice(&0x0201_4b50u32.to_le_bytes());
        cd.extend_from_slice(&[0u8; 16]);
        cd.extend_from_slice(&comp.to_le_bytes());
        cd.extend_from_slice(&uncomp.to_le_bytes());
        cd.extend_from_slice(&(name.len() as u16).to_le_bytes());
        cd.extend_from_slice(&0u16.to_le_bytes());
        cd.extend_from_slice(&0u16.to_le_bytes());
        cd.extend_from_slice(&[0u8; 8]);
        cd.extend_from_slice(&local_off.to_le_bytes());
        cd.extend_from_slice(name.as_bytes());
    }
    let cd_off = zip_bytes.len() as u32;
    let cd_sz = cd.len() as u32;
    zip_bytes.extend_from_slice(&cd);
    zip_bytes.extend_from_slice(&0x0605_4b50u32.to_le_bytes());
    zip_bytes.extend_from_slice(&0u16.to_le_bytes());
    zip_bytes.extend_from_slice(&0u16.to_le_bytes());
    zip_bytes.extend_from_slice(&2u16.to_le_bytes());
    zip_bytes.extend_from_slice(&2u16.to_le_bytes());
    zip_bytes.extend_from_slice(&cd_sz.to_le_bytes());
    zip_bytes.extend_from_slice(&cd_off.to_le_bytes());
    zip_bytes.extend_from_slice(&0u16.to_le_bytes());
    std::fs::write(&zip_path, &zip_bytes).expect("write bundle.zip");

    // 3. Minimal valid TTF header with Windows UTF-16 family name "Clipvaz Sans".
    let ttf_path = dir.join("clipvaz.ttf");
    let utf16: Vec<u8> = "Clipvaz Sans"
        .encode_utf16()
        .flat_map(|u| u.to_be_bytes())
        .collect();
    let mut name_tbl = Vec::new();
    name_tbl.extend_from_slice(&0u16.to_be_bytes());
    name_tbl.extend_from_slice(&1u16.to_be_bytes());
    name_tbl.extend_from_slice(&18u16.to_be_bytes());
    name_tbl.extend_from_slice(&3u16.to_be_bytes());
    name_tbl.extend_from_slice(&1u16.to_be_bytes());
    name_tbl.extend_from_slice(&0x0409u16.to_be_bytes());
    name_tbl.extend_from_slice(&1u16.to_be_bytes());
    name_tbl.extend_from_slice(&(utf16.len() as u16).to_be_bytes());
    name_tbl.extend_from_slice(&0u16.to_be_bytes());
    name_tbl.extend_from_slice(&utf16);
    let mut ttf = Vec::new();
    ttf.extend_from_slice(&0x0001_0000u32.to_be_bytes());
    ttf.extend_from_slice(&1u16.to_be_bytes());
    ttf.extend_from_slice(&[0u8; 6]);
    ttf.extend_from_slice(b"name");
    ttf.extend_from_slice(&0u32.to_be_bytes());
    ttf.extend_from_slice(&28u32.to_be_bytes());
    ttf.extend_from_slice(&(name_tbl.len() as u32).to_be_bytes());
    ttf.extend_from_slice(&name_tbl);
    std::fs::write(&ttf_path, &ttf).expect("write clipvaz.ttf");

    {
        let conn = rusqlite::Connection::open(&h.db_path).expect("open db");
        for (idx, p) in [&gif_path, &zip_path, &ttf_path].iter().enumerate() {
            let s = p.to_string_lossy().into_owned();
            let preview = p.file_name().unwrap().to_string_lossy().into_owned();
            let hash = blake3::hash(s.as_bytes());
            let ts = 1_700_000_000_000i64 + idx as i64;
            conn.execute(
                "INSERT INTO clips(kind, content_hash, preview, pinned, use_count, latest_ms, last_counted_ms, created_ms, is_sensitive)
                 VALUES('file_list', ?1, ?2, 0, 1, ?3, ?3, ?3, 0)",
                rusqlite::params![hash.as_bytes().as_slice(), preview, ts],
            )
            .expect("insert file clip");
            let cid = conn.last_insert_rowid();
            conn.execute(
                "INSERT INTO clip_bodies(clip_id, body, html_body) VALUES(?1, ?2, NULL)",
                rusqlite::params![cid, s],
            )
            .expect("insert file body");
        }
    }

    h.start_daemon();
    let mut client = PipeClient::connect_with_retry(&h.instance_key);

    let Reply::ClipsPage { items } = client.send(Request::ListClips { limit: 10 }).reply else {
        panic!("expected ClipsPage");
    };
    let id_gif = items.iter().find(|i| i.preview == "anim.gif").unwrap().id;
    let id_zip = items.iter().find(|i| i.preview == "bundle.zip").unwrap().id;
    let id_ttf = items
        .iter()
        .find(|i| i.preview == "clipvaz.ttf")
        .unwrap()
        .id;

    // Verify animated GIF returns 2 frames with 100ms delays over Named Pipe.
    let Reply::ClipAnimation {
        width,
        height,
        delays_ms,
        frames_bgra,
        ..
    } = client
        .send(Request::GetClipAnimation {
            clip_id: id_gif,
            max_width: 128,
            max_height: 128,
        })
        .reply
    else {
        panic!("expected ClipAnimation for 2-frame anim.gif");
    };
    assert_eq!(frames_bgra.len(), 2);
    assert_eq!(delays_ms, vec![100, 100]);
    assert!(width >= 1 && height >= 1);

    // Verify ZIP preview returns bounded TOC without decompressing.
    let Reply::FilePreview {
        summary, snippet, ..
    } = client
        .send(Request::GetFilePreview { clip_id: id_zip })
        .reply
    else {
        panic!("expected FilePreview for bundle.zip");
    };
    assert!(summary.contains("Archive"));
    let zip_text = snippet.unwrap_or_default();
    assert!(zip_text.contains("2 items"));
    assert!(zip_text.contains("docs/readme.md"));

    // Verify TTF font preview extracts OpenType family name.
    let Reply::FilePreview { summary, .. } = client
        .send(Request::GetFilePreview { clip_id: id_ttf })
        .reply
    else {
        panic!("expected FilePreview for clipvaz.ttf");
    };
    assert!(summary.contains("Font File · Clipvaz Sans"));

    drop(client);
    h.stop_daemon();
}

#[test]
fn e2e_wave4_sqlite_csv_and_ipynb_previews_over_named_pipe() {
    let mut h = E2eHarness::new("wave4-rich-previews");
    h.start_daemon();
    h.stop_daemon();
    let dir = h.db_path.parent().expect("parent").join("wave4_files");
    std::fs::create_dir_all(&dir).expect("mkdir wave4_files");

    // 1. Real SQLite database file with 1 table and 2 rows.
    let sqlite_path = dir.join("orders.sqlite");
    {
        let conn = rusqlite::Connection::open(&sqlite_path).expect("create orders.sqlite");
        conn.execute_batch(
            "CREATE TABLE orders (id INTEGER PRIMARY KEY, item TEXT, qty INTEGER);
             INSERT INTO orders (item, qty) VALUES ('Keyboard', 2), ('Mouse', 5);",
        )
        .expect("seed orders");
    }

    // 2. Real CSV file.
    let csv_path = dir.join("sales.csv");
    std::fs::write(&csv_path, "Product,Qty,Price\nLaptop,3,1500\nMouse,10,25\n")
        .expect("write sales.csv");

    // 3. Real Jupyter Notebook (.ipynb) file.
    let nb_path = dir.join("analysis.ipynb");
    std::fs::write(
        &nb_path,
        r##"{"cells":[{"cell_type":"markdown","source":["# Sales Report"]},{"cell_type":"code","source":["print(145000 * 1.11)"]}]}"##,
    )
    .expect("write analysis.ipynb");

    // 4. Real TypeScript React (.tsx) source file.
    let tsx_path = dir.join("SignUp.tsx");
    std::fs::write(
        &tsx_path,
        "export function validateEmail(email: string): boolean {\n  const re = /^[^@]+@[^@]+$/;\n  return re.test(email);\n}\n",
    )
    .expect("write SignUp.tsx");

    {
        let conn = rusqlite::Connection::open(&h.db_path).expect("open db");
        for (idx, p) in [&sqlite_path, &csv_path, &nb_path, &tsx_path]
            .iter()
            .enumerate()
        {
            let s = p.to_string_lossy().into_owned();
            let preview = p.file_name().unwrap().to_string_lossy().into_owned();
            let hash = blake3::hash(s.as_bytes());
            let ts = 1_700_000_000_000i64 + idx as i64;
            conn.execute(
                "INSERT INTO clips(kind, content_hash, preview, pinned, use_count, latest_ms, last_counted_ms, created_ms, is_sensitive)
                 VALUES('file_list', ?1, ?2, 0, 1, ?3, ?3, ?3, 0)",
                rusqlite::params![hash.as_bytes().as_slice(), preview, ts],
            )
            .expect("insert file clip");
            let cid = conn.last_insert_rowid();
            conn.execute(
                "INSERT INTO clip_bodies(clip_id, body, html_body) VALUES(?1, ?2, NULL)",
                rusqlite::params![cid, s],
            )
            .expect("insert file body");
        }
    }

    h.start_daemon();
    let mut client = PipeClient::connect_with_retry(&h.instance_key);
    let Reply::ClipsPage { items } = client.send(Request::ListClips { limit: 10 }).reply else {
        panic!("expected ClipsPage");
    };
    let id_db = items
        .iter()
        .find(|i| i.preview == "orders.sqlite")
        .unwrap()
        .id;
    let id_csv = items.iter().find(|i| i.preview == "sales.csv").unwrap().id;
    let id_nb = items
        .iter()
        .find(|i| i.preview == "analysis.ipynb")
        .unwrap()
        .id;

    let Reply::FilePreview {
        summary: db_sum,
        snippet: db_snip,
        ..
    } = client
        .send(Request::GetFilePreview { clip_id: id_db })
        .reply
    else {
        panic!("expected FilePreview for orders.sqlite");
    };
    assert!(db_sum.contains("SQLite DB"));
    let db_text = db_snip.unwrap_or_default();
    assert!(db_text.contains("`orders` (2 rows)"));
    assert!(db_text.contains("| 1 | Keyboard | 2 |"));

    let Reply::FilePreview {
        summary: csv_sum,
        snippet: csv_snip,
        ..
    } = client
        .send(Request::GetFilePreview { clip_id: id_csv })
        .reply
    else {
        panic!("expected FilePreview for sales.csv");
    };
    assert!(csv_sum.contains("CSV File"));
    assert!(csv_snip.unwrap_or_default().contains("Laptop,3,1500"));

    let Reply::FilePreview {
        summary: nb_sum,
        snippet: nb_snip,
        ..
    } = client
        .send(Request::GetFilePreview { clip_id: id_nb })
        .reply
    else {
        panic!("expected FilePreview for analysis.ipynb");
    };
    assert!(nb_sum.contains("Jupyter Notebook"));
    assert!(nb_snip.unwrap_or_default().contains("Sales Report"));

    let id_tsx = items.iter().find(|i| i.preview == "SignUp.tsx").unwrap().id;
    let Reply::FilePreview {
        summary: tsx_sum,
        snippet: tsx_snip,
        ..
    } = client
        .send(Request::GetFilePreview { clip_id: id_tsx })
        .reply
    else {
        panic!("expected FilePreview for SignUp.tsx");
    };
    let tsx_text = tsx_snip.unwrap_or_default();
    assert!(tsx_sum.contains("SignUp.tsx"));
    let doc = clipvaz_core::rich_preview::build_rich_preview_for_file("SignUp.tsx", &tsx_text)
        .expect("tsx rich preview");
    assert_eq!(doc.kind.badge(), "TypeScript");
    let min_ts = clipvaz_core::smart_content::apply_transform(
        &tsx_text,
        clipvaz_core::smart_content::TransformOp::MinifyCode,
    )
    .expect("minify tsx");
    assert!(!min_ts.contains('\n'));
    assert!(min_ts.len() < tsx_text.len());
    let pretty_ts = clipvaz_core::smart_content::apply_transform(
        &min_ts,
        clipvaz_core::smart_content::TransformOp::BeautifyCode,
    )
    .expect("beautify tsx");
    assert!(pretty_ts.contains("{\n  const re"));

    // Verify Dev Quick Transforms (URL encode/decode any text, JSON escape/unescape, SHA-256, BLAKE3).
    let enc = clipvaz_core::smart_content::apply_transform(
        &tsx_text,
        clipvaz_core::smart_content::TransformOp::UrlEncode,
    )
    .expect("url encode");
    assert_eq!(
        clipvaz_core::smart_content::apply_transform(
            &enc,
            clipvaz_core::smart_content::TransformOp::UrlDecode,
        )
        .expect("url decode"),
        tsx_text
    );
    let esc = clipvaz_core::smart_content::apply_transform(
        &tsx_text,
        clipvaz_core::smart_content::TransformOp::JsonStringEscape,
    )
    .expect("json escape");
    assert_eq!(
        clipvaz_core::smart_content::apply_transform(
            &esc,
            clipvaz_core::smart_content::TransformOp::JsonStringUnescape,
        )
        .expect("json unescape"),
        tsx_text
    );
    assert_eq!(
        clipvaz_core::smart_content::apply_transform(
            "abc",
            clipvaz_core::smart_content::TransformOp::HashSha256,
        )
        .expect("sha256"),
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );
    assert_eq!(
        clipvaz_core::smart_content::apply_transform(
            "abc",
            clipvaz_core::smart_content::TransformOp::HashBlake3,
        )
        .expect("blake3"),
        "6437b3ac38465133ffb63b75273a8db548c558465d79db03fd359c6cd5bd9d85"
    );

    // Verify Developer, Designer, and Admin role tools end-to-end.
    assert_eq!(
        clipvaz_core::smart_content::apply_transform(
            "user_first-name",
            clipvaz_core::smart_content::TransformOp::CamelCase,
        )
        .expect("camelCase"),
        "userFirstName"
    );
    assert!(
        clipvaz_core::smart_content::apply_transform(
            "#10B981",
            clipvaz_core::smart_content::TransformOp::HexToOklch,
        )
        .expect("oklch")
        .starts_with("oklch(")
    );
    assert!(
        clipvaz_core::smart_content::apply_transform(
            "Contact budi@mail.com or 081234567890",
            clipvaz_core::smart_content::TransformOp::MaskPii,
        )
        .expect("mask pii")
        .contains("b***@mail.com")
    );

    // Verify Wave A mini-tools (HTML entity, Slugify, .env Sanitizer, JSON<->YAML<->TOML).
    assert_eq!(
        clipvaz_core::smart_content::apply_transform(
            "Laporan Q4 / Revisi Final!",
            clipvaz_core::smart_content::TransformOp::SlugifySafeFilename,
        )
        .expect("slugify"),
        "laporan-q4-revisi-final"
    );
    assert_eq!(
        clipvaz_core::smart_content::apply_transform(
            "DB_HOST=localhost\nDB_PASS=secret123",
            clipvaz_core::smart_content::TransformOp::StripEnvValues,
        )
        .expect("strip env"),
        "DB_HOST=\nDB_PASS="
    );
    let yaml_cfg = clipvaz_core::smart_content::apply_transform(
        r#"{"app": "clipvaz", "port": 8080}"#,
        clipvaz_core::smart_content::TransformOp::ConfigToYaml,
    )
    .expect("json->yaml");
    assert!(yaml_cfg.contains("app: clipvaz"));

    // Verify Wave B streaming file hash + Hash Match + bounded Find & Replace.
    let mut csv_file = std::fs::File::open(&csv_path).expect("open sales.csv");
    let (_, fh) = clipvaz_core::dev_tools::compute_reader_hashes_bounded(
        &mut csv_file,
        clipvaz_core::dev_tools::MAX_FILE_HASH_BYTES,
    )
    .expect("hash sales.csv");
    assert_eq!(
        clipvaz_core::dev_tools::match_hash_against_candidates(
            &fh,
            ["not-a-hash", &fh.sha256.to_ascii_uppercase()]
        ),
        Some("SHA-256")
    );
    let (rx_rep, rx_cnt) =
        clipvaz_core::mini_tools::find_and_replace(&tsx_text, "email", "addr", true)
            .expect("regex replace");
    assert!(rx_cnt >= 2);
    assert!(rx_rep.contains("addr: string"));

    drop(client);
    h.stop_daemon();
}

#[test]
fn e2e_fr34_offline_translation_addon_settings_worker_and_removal() {
    let mut h = E2eHarness::new("fr34-translate");
    let addon_dir = h.db_path.parent().expect("parent").join("addon-translate");
    std::fs::create_dir_all(&addon_dir).expect("mkdir addon_dir");

    h.start_daemon_with_addon_dir(&addon_dir);
    let en_clip_id = h.seed_clip("Hello world", "notepad.exe", 90_000);
    let id_clip_id = h.seed_clip("Saya suka kopi ini", "notepad.exe", 91_000);
    let long_6kb_text = "Hello world. ".repeat(500); // ~6.5 KB (> 4 KB, < 256 KB)
    let long_clip_id = h.seed_clip(&long_6kb_text, "notepad.exe", 92_000);
    let huge_300kb_text = "a".repeat(300_000); // > 256 KB hard limit
    let huge_clip_id = h.seed_clip(&huge_300kb_text, "notepad.exe", 93_000);
    let mut client = h.connect();

    // 1. Default settings: Fast preset + Indonesian default target, no models installed yet.
    let Reply::TranslationSettings { status } = client.send(Request::GetTranslationSettings).reply
    else {
        panic!("expected TranslationSettings");
    };
    assert_eq!(status.preset, "fast");
    assert_eq!(status.default_target_lang, "id");
    assert!(!status.default_target_configured);
    assert!(!status.fast_model_installed);
    assert!(!status.quality_model_installed);
    assert_eq!(status.disk_bytes, 0);

    // 2. Missing model pack reports TranslationAddonMissing cleanly.
    let Reply::TranslationAddonMissing {
        preset,
        target_lang,
        download_size_mb,
        ..
    } = client
        .send(Request::StartTranslateClip {
            clip_id: en_clip_id,
            target_lang: None,
            preset_override: None,
            text_override: None,
        })
        .reply
    else {
        panic!("expected TranslationAddonMissing");
    };
    assert_eq!(preset, "fast");
    assert_eq!(target_lang, "id");
    assert!(download_size_mb > 0);

    // 3. Persist preset + default target language across daemon restart, reject invalid inputs.
    assert_eq!(
        client
            .send(Request::SetTranslationSettings {
                sequence: 0,
                preset: "bogus".to_owned(),
                default_target_lang: "id".to_owned(),
            })
            .reply,
        Reply::Error {
            code: WireErrorCode::InvalidInput
        }
    );
    let seq = client.seq();
    assert!(matches!(
        client
            .send(Request::SetTranslationSettings {
                sequence: seq,
                preset: "high_quality".to_owned(),
                default_target_lang: "ja".to_owned(),
            })
            .reply,
        Reply::MutationOk { .. }
    ));
    drop(client);
    h.stop_daemon();

    h.start_daemon_with_addon_dir(&addon_dir);
    let mut client = h.connect();
    let Reply::TranslationSettings { status: persisted } =
        client.send(Request::GetTranslationSettings).reply
    else {
        panic!("expected persisted TranslationSettings");
    };
    assert_eq!(persisted.preset, "high_quality");
    assert_eq!(persisted.default_target_lang, "ja");
    assert!(persisted.default_target_configured);

    // Switch back to Fast + default target "id" and stage verified offline packs.
    let seq = client.seq();
    assert!(matches!(
        client
            .send(Request::SetTranslationSettings {
                sequence: seq,
                preset: "fast".to_owned(),
                default_target_lang: "id".to_owned(),
            })
            .reply,
        Reply::MutationOk { .. }
    ));

    let fast_en_id = addon_dir.join("models").join("fast").join("opus-mt-en-id");
    std::fs::create_dir_all(&fast_en_id).expect("mkdir fast en-id");
    let g1 = br#"{"exact":{"en->id:hello world":"Halo dunia"},"words":{"hello":"halo","world":"dunia"}}"#;
    std::fs::write(fast_en_id.join("glossary.json"), g1).expect("write g1");
    let d1 = blake3::hash(g1).to_hex().to_string();
    std::fs::write(
        fast_en_id.join("manifest.json"),
        format!(r#"{{"files_blake3":{{"glossary.json":"{d1}"}}}}"#),
    )
    .expect("write m1");

    let fast_id_en = addon_dir.join("models").join("fast").join("opus-mt-id-en");
    std::fs::create_dir_all(&fast_id_en).expect("mkdir fast id-en");
    let g2 = br#"{"exact":{"id->en:saya suka kopi ini":"I like this coffee"},"words":{}}"#;
    std::fs::write(fast_id_en.join("glossary.json"), g2).expect("write g2");
    let d2 = blake3::hash(g2).to_hex().to_string();
    std::fs::write(
        fast_id_en.join("manifest.json"),
        format!(r#"{{"files_blake3":{{"glossary.json":"{d2}"}}}}"#),
    )
    .expect("write m2");

    let Reply::TranslationSettings { status: installed } =
        client.send(Request::GetTranslationSettings).reply
    else {
        panic!("expected TranslationSettings after staging models");
    };
    assert!(installed.fast_model_installed);
    assert!(installed.disk_bytes > 0);

    // 4. Execute real `clipvaz-ml.exe` worker (EN -> ID default target) via StartTranslateClip + PollTranslateJob.
    if installed.worker_installed {
        let Reply::TranslationJobStatus { job: started_en } = client
            .send(Request::StartTranslateClip {
                clip_id: en_clip_id,
                target_lang: None,
                preset_override: None,
                text_override: None,
            })
            .reply
        else {
            panic!("expected TranslationJobStatus for EN -> ID");
        };
        let mut en_job = started_en;
        for _ in 0..200 {
            if en_job.phase != clipvaz_protocol::TranslationJobPhase::Running {
                break;
            }
            std::thread::sleep(Duration::from_millis(15));
            if let Reply::TranslationJobStatus { job: polled } = client
                .send(Request::PollTranslateJob {
                    job_id: en_job.job_id,
                })
                .reply
            {
                en_job = polled;
            }
        }
        assert_eq!(
            en_job.phase,
            clipvaz_protocol::TranslationJobPhase::Completed
        );
        assert_eq!(en_job.clip_id, en_clip_id);
        assert_eq!(en_job.source_lang, "en");
        assert_eq!(en_job.target_lang, "id");
        assert_eq!(en_job.preset, "fast");
        assert_eq!(en_job.translated_text.as_deref(), Some("Halo dunia"));

        // 5. Smart Auto-Direction: Indonesian source with default target "id" flips to "en".
        let Reply::TranslationJobStatus { job: started_id } = client
            .send(Request::StartTranslateClip {
                clip_id: id_clip_id,
                target_lang: None,
                preset_override: None,
                text_override: None,
            })
            .reply
        else {
            panic!("expected TranslationJobStatus for smart ID -> EN flip");
        };
        let mut id_job = started_id;
        for _ in 0..200 {
            if id_job.phase != clipvaz_protocol::TranslationJobPhase::Running {
                break;
            }
            std::thread::sleep(Duration::from_millis(15));
            if let Reply::TranslationJobStatus { job: polled } = client
                .send(Request::PollTranslateJob {
                    job_id: id_job.job_id,
                })
                .reply
            {
                id_job = polled;
            }
        }
        assert_eq!(
            id_job.phase,
            clipvaz_protocol::TranslationJobPhase::Completed
        );
        assert_eq!(id_job.source_lang, "id");
        assert_eq!(id_job.target_lang, "en");
        assert_eq!(
            id_job.translated_text.as_deref(),
            Some("I like this coffee")
        );

        // 5b. Non-blocking per-chunk streaming job on 6.5 KB text (`StartTranslateClip` + `PollTranslateJob`).
        let Reply::TranslationJobStatus { job: started } = client
            .send(Request::StartTranslateClip {
                clip_id: long_clip_id,
                target_lang: Some("id".to_owned()),
                preset_override: None,
                text_override: None,
            })
            .reply
        else {
            panic!("expected TranslationJobStatus on StartTranslateClip");
        };
        assert!(started.total_chunks > 1);
        let mut final_job = started.clone();
        for _ in 0..200 {
            if final_job.phase != clipvaz_protocol::TranslationJobPhase::Running {
                break;
            }
            std::thread::sleep(Duration::from_millis(15));
            let Reply::TranslationJobStatus { job: polled } = client
                .send(Request::PollTranslateJob {
                    job_id: started.job_id,
                })
                .reply
            else {
                panic!("expected TranslationJobStatus on PollTranslateJob");
            };
            final_job = polled;
        }
        assert_eq!(
            final_job.phase,
            clipvaz_protocol::TranslationJobPhase::Completed
        );
        assert_eq!(final_job.completed_chunks, final_job.total_chunks);
        let long_out = final_job.translated_text.expect("translated_text");
        assert!(long_out.contains("halo dunia."));
        assert!(long_out.len() > 4_096);

        // 5c. Oversized text (> 256 KB) is still bounded and returns LimitExceeded safely.
        assert_eq!(
            client
                .send(Request::StartTranslateClip {
                    clip_id: huge_clip_id,
                    target_lang: Some("id".to_owned()),
                    preset_override: None,
                    text_override: None,
                })
                .reply,
            Reply::Error {
                code: WireErrorCode::LimitExceeded
            }
        );
    }

    // 6. Remove downloaded models frees disk space cleanly (`AC-34.2`).
    let seq = client.seq();
    assert!(matches!(
        client
            .send(Request::RemoveTranslationAddon {
                sequence: seq,
                preset: None,
            })
            .reply,
        Reply::MutationOk { .. }
    ));
    let Reply::TranslationSettings { status: cleaned } =
        client.send(Request::GetTranslationSettings).reply
    else {
        panic!("expected TranslationSettings after removal");
    };
    assert!(!cleaned.fast_model_installed);
    assert_eq!(cleaned.disk_bytes, 0);

    drop(client);
    h.stop_daemon();
}

#[test]
fn e2e_daemon_survives_abrupt_client_disconnects() {
    let mut h = E2eHarness::new("abrupt_disconnect");
    h.start_daemon();

    let pipe_name = pipe_name_for_session(&h.instance_key).expect("pipe name");

    // Simulate 20 rapid abrupt client connects/disconnects (no handshake, partial frame, immediate close).
    for i in 0..20 {
        for _ in 0..20 {
            if let Ok(mut file) = OpenOptions::new().read(true).write(true).open(&pipe_name) {
                if i % 2 == 0 {
                    use std::io::Write;
                    let _ = file.write_all(&[0x01, 0x00]); // Truncated frame before immediate drop
                }
                drop(file);
                break;
            }
            thread::sleep(Duration::from_millis(5));
        }
    }

    // Daemon must remain alive and serve a normal handshake + Ping cleanly.
    let mut client = h.connect();
    assert_eq!(client.send(Request::Ping).reply, Reply::Pong);
    drop(client);

    h.stop_daemon();
}

#[test]
fn e2e_nucleo_search_and_privacy_ignore_rules_over_named_pipe() {
    let mut h = E2eHarness::new("nucleo_privacy_rules");
    h.start_daemon();
    let mut client = h.connect();
    assert_eq!(client.send(Request::Ping).reply, Reply::Pong);
    h.seed_clip(
        "Café Espresso Receipt #108",
        "notepad.exe",
        1_700_000_001_000,
    );
    h.seed_clip("ClipVaz Native Engine", "code.exe", 1_700_000_002_000);
    h.seed_clip("Monthly invoice #99", "chrome.exe", 1_700_000_003_000);

    // 1. Track 1: nucleo-matcher Unicode normalization + subsequence + 1-edit typo over real IPC.
    let Reply::ClipsPage { items, .. } = client
        .send(Request::SearchClips {
            text: "cafe".to_owned(),
            limit: 10,
            pinned_only: false,
            source_app: None,
            since_ms: None,
        })
        .reply
    else {
        panic!("expected ClipsPage for unicode query");
    };
    assert_eq!(items.len(), 1);
    assert!(items[0].preview.contains("Café"));

    let Reply::ClipsPage { items, .. } = client
        .send(Request::SearchClips {
            text: "clpvz".to_owned(),
            limit: 10,
            pinned_only: false,
            source_app: None,
            since_ms: None,
        })
        .reply
    else {
        panic!("expected ClipsPage for subsequence query");
    };
    assert_eq!(items.len(), 1);
    assert!(items[0].preview.contains("ClipVaz"));

    let Reply::ClipsPage { items, .. } = client
        .send(Request::SearchClips {
            text: "invoiec".to_owned(),
            limit: 10,
            pinned_only: false,
            source_app: None,
            since_ms: None,
        })
        .reply
    else {
        panic!("expected ClipsPage for 1-edit typo query");
    };
    assert_eq!(items.len(), 1);
    assert!(items[0].preview.contains("invoice"));

    // 2. Track 3: Privacy rules (ignore_patterns + ignored_formats) CRUD + persistence + validation.
    let Reply::PrivacyRules {
        ignore_patterns,
        default_ignored_formats,
        custom_ignored_formats,
    } = client.send(Request::GetPrivacyRules).reply
    else {
        panic!("expected PrivacyRules");
    };
    assert!(ignore_patterns.is_empty());
    assert!(
        default_ignored_formats
            .iter()
            .any(|f| f == "Clipboard Viewer Ignore")
    );
    assert!(custom_ignored_formats.is_empty());

    // Reject pure wildcard `*` fail-closed (rejected before admission, so do not consume seq).
    let bad = client.send(Request::SetIgnorePattern {
        sequence: 999,
        pattern: "***".to_owned(),
        enabled: true,
    });
    assert_eq!(
        bad.reply,
        Reply::Error {
            code: WireErrorCode::InvalidInput
        }
    );

    // Add valid pattern and custom ignored format.
    let seq = client.seq();
    assert!(matches!(
        client
            .send(Request::SetIgnorePattern {
                sequence: seq,
                pattern: "SECRET_*_TOKEN".to_owned(),
                enabled: true,
            })
            .reply,
        Reply::MutationOk { .. }
    ));
    let seq = client.seq();
    assert!(matches!(
        client
            .send(Request::SetIgnoredFormat {
                sequence: seq,
                format_name: "MyVaultTransient".to_owned(),
                enabled: true,
            })
            .reply,
        Reply::MutationOk { .. }
    ));

    // Restart daemon and verify persistence.
    drop(client);
    h.stop_daemon();
    h.start_daemon();
    let mut client2 = h.connect();

    let Reply::PrivacyRules {
        ignore_patterns,
        custom_ignored_formats,
        ..
    } = client2.send(Request::GetPrivacyRules).reply
    else {
        panic!("expected PrivacyRules after restart");
    };
    assert_eq!(ignore_patterns, vec!["SECRET_*_TOKEN".to_owned()]);
    assert_eq!(custom_ignored_formats, vec!["MyVaultTransient".to_owned()]);

    // Remove both and verify clean state.
    let seq = client2.seq();
    assert!(matches!(
        client2
            .send(Request::SetIgnorePattern {
                sequence: seq,
                pattern: "SECRET_*_TOKEN".to_owned(),
                enabled: false,
            })
            .reply,
        Reply::MutationOk { .. }
    ));
    let seq = client2.seq();
    assert!(matches!(
        client2
            .send(Request::SetIgnoredFormat {
                sequence: seq,
                format_name: "MyVaultTransient".to_owned(),
                enabled: false,
            })
            .reply,
        Reply::MutationOk { .. }
    ));
    let Reply::PrivacyRules {
        ignore_patterns,
        custom_ignored_formats,
        ..
    } = client2.send(Request::GetPrivacyRules).reply
    else {
        panic!("expected PrivacyRules after removal");
    };
    assert!(ignore_patterns.is_empty());
    assert!(custom_ignored_formats.is_empty());

    drop(client2);
    h.stop_daemon();
}

#[test]
fn e2e_wave2_power_search_most_used_ignore_once_and_lan_share() {
    use std::io::{Read, Write};
    use std::net::TcpStream;

    let mut h = E2eHarness::new("wave2_power_lan");
    h.start_daemon();
    let mut client = h.connect();
    assert_eq!(client.send(Request::Ping).reply, Reply::Pong);

    let id_final = h.seed_clip("Final invoice #42", "notepad.exe", 1_700_000_001_000);
    let _id_draft = h.seed_clip("Draft invoice #42", "notepad.exe", 1_700_000_002_000);
    let _id_url = h.seed_clip("https://clipvaz.dev/docs", "chrome.exe", 1_700_000_003_000);

    // 1. Track B: fzf/Nucleo modifiers (`!draft` and `^https`) over real Named Pipe.
    let Reply::ClipsPage { items } = client
        .send(Request::SearchClips {
            text: "invoice !draft".to_owned(),
            limit: 10,
            pinned_only: false,
            source_app: None,
            since_ms: None,
        })
        .reply
    else {
        panic!("expected ClipsPage for modifier query");
    };
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].id, id_final);

    let Reply::ClipsPage { items } = client
        .send(Request::SearchClips {
            text: "^https".to_owned(),
            limit: 10,
            pinned_only: false,
            source_app: None,
            since_ms: None,
        })
        .reply
    else {
        panic!("expected ClipsPage for prefix query");
    };
    assert_eq!(items.len(), 1);
    assert!(items[0].preview.starts_with("https://"));

    // 2. Track C: ListClipsMostUsed + one-shot IgnoreNextCopy.
    let Reply::ClipsPage { items } = client.send(Request::ListClipsMostUsed { limit: 10 }).reply
    else {
        panic!("expected ClipsPage for MostUsed");
    };
    assert_eq!(items.len(), 3);

    assert_eq!(
        client.send(Request::GetIgnoreNextCopy).reply,
        Reply::IgnoreNextCopyState { armed: false }
    );
    let seq = client.seq();
    assert!(matches!(
        client
            .send(Request::SetIgnoreNextCopy {
                sequence: seq,
                armed: true,
            })
            .reply,
        Reply::MutationOk { .. }
    ));
    assert_eq!(
        client.send(Request::GetIgnoreNextCopy).reply,
        Reply::IgnoreNextCopyState { armed: true }
    );
    let seq = client.seq();
    assert!(matches!(
        client
            .send(Request::SetIgnoreNextCopy {
                sequence: seq,
                armed: false,
            })
            .reply,
        Reply::MutationOk { .. }
    ));
    assert_eq!(
        client.send(Request::GetIgnoreNextCopy).reply,
        Reply::IgnoreNextCopyState { armed: false }
    );

    // 3. Track D: Ephemeral LAN QR Share Send (`?hash`, `Range` 206, full GET auto-shutdown).
    let seq = client.seq();
    let Reply::LanShareStatus {
        active,
        mode,
        url: Some(send_url),
        ..
    } = client
        .send(Request::StartLanShareSend {
            sequence: seq,
            clip_id: id_final,
        })
        .reply
    else {
        panic!("expected active LanShareStatus for send");
    };
    assert!(active);
    assert_eq!(mode, Some(clipvaz_protocol::LanShareMode::Send));

    let without_scheme = send_url.strip_prefix("http://").expect("http");
    let (host_port, token) = without_scheme.split_once('/').expect("token");

    let do_http = |req: &str| -> String {
        let mut s = TcpStream::connect(host_port).expect("connect");
        s.set_read_timeout(Some(Duration::from_secs(3)))
            .expect("timeout");
        s.write_all(req.as_bytes()).expect("write");
        let mut resp = String::new();
        s.read_to_string(&mut resp).expect("read");
        resp
    };

    let hash_resp = do_http(&format!(
        "GET /{token}?hash HTTP/1.1\r\nHost: localhost\r\n\r\n"
    ));
    assert!(hash_resp.starts_with("HTTP/1.1 200"));
    assert!(hash_resp.contains("blake3:"));

    let range_resp = do_http(&format!(
        "GET /{token} HTTP/1.1\r\nHost: localhost\r\nRange: bytes=0-4\r\n\r\n"
    ));
    assert!(range_resp.starts_with("HTTP/1.1 206"));
    assert!(range_resp.ends_with("Final"));

    let full_resp = do_http(&format!("GET /{token} HTTP/1.1\r\nHost: localhost\r\n\r\n"));
    assert!(full_resp.starts_with("HTTP/1.1 200"));
    assert!(full_resp.ends_with("Final invoice #42"));

    let shutdown_deadline = Instant::now() + Duration::from_secs(1);
    let mut still_active = true;
    while Instant::now() < shutdown_deadline {
        let Reply::LanShareStatus { active, .. } = client.send(Request::GetLanShareStatus).reply
        else {
            panic!("expected LanShareStatus");
        };
        if !active {
            still_active = false;
            break;
        }
        thread::sleep(Duration::from_millis(15));
    }
    assert!(!still_active, "LAN share did not auto-shutdown within 1s");

    // 4. Track D: Ephemeral LAN QR Share Receive -> stages text first, commits on explicit Add.
    let seq = client.seq();
    let Reply::LanShareStatus {
        active,
        mode,
        url: Some(recv_url),
        ..
    } = client
        .send(Request::StartLanShareReceive { sequence: seq })
        .reply
    else {
        panic!("expected active LanShareStatus for receive");
    };
    assert!(active);
    assert_eq!(mode, Some(clipvaz_protocol::LanShareMode::Receive));

    let without_scheme = recv_url.strip_prefix("http://").expect("http");
    let (host_port, token) = without_scheme.split_once('/').expect("token");
    let body = "Uploaded from Phone over LAN";
    let mut s = TcpStream::connect(host_port).expect("connect recv");
    s.set_read_timeout(Some(Duration::from_secs(3)))
        .expect("timeout");
    s.write_all(
        format!(
            "POST /{token} HTTP/1.1\r\nHost: localhost\r\nContent-Type: text/plain; charset=utf-8\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        )
        .as_bytes(),
    )
    .expect("write recv");
    let mut recv_resp = String::new();
    s.read_to_string(&mut recv_resp).expect("read recv");
    assert!(recv_resp.starts_with("HTTP/1.1 200"));

    // Verify staged item is NOT in History yet, then commit it explicitly.
    let Reply::LanShareStatus {
        active,
        received_items,
        ..
    } = client.send(Request::GetLanShareStatus).reply
    else {
        panic!("expected LanShareStatus after upload");
    };
    assert!(active, "multi-transfer receive session should stay open");
    assert_eq!(received_items.len(), 1);
    assert!(!received_items[0].committed);
    let item_id = received_items[0].item_id;

    let Reply::ClipsPage { items } = client.send(Request::ListClips { limit: 10 }).reply else {
        panic!("expected ClipsPage before commit");
    };
    assert!(!items.iter().any(|c| c.preview.contains(body)));

    let seq = client.seq();
    let Reply::LanShareStatus { received_items, .. } = client
        .send(Request::CommitLanReceivedItem {
            sequence: seq,
            item_id,
            copy_to_clipboard: false,
        })
        .reply
    else {
        panic!("expected LanShareStatus after commit");
    };
    assert!(received_items[0].committed);

    let Reply::ClipsPage { items } = client.send(Request::ListClips { limit: 10 }).reply else {
        panic!("expected ClipsPage after LAN receive commit");
    };
    assert!(items.iter().any(|c| c.preview.contains(body)));

    drop(client);
    h.stop_daemon();
}

#[test]
fn e2e_wave3_clip_notes_cursor_templates_and_app_scope_over_named_pipe() {
    let mut h = E2eHarness::new("wave3_notes_templates");
    h.start_daemon();
    let mut client = h.connect();
    assert_eq!(client.send(Request::Ping).reply, Reply::Pong);

    // 1. Track 3: Clip Note searchable without altering the pasted body, persisted across restart.
    let clip_id = h.seed_clip("1234-5678-9012", "notepad.exe", 1_700_000_001_000);
    let seq = client.seq();
    assert!(matches!(
        client
            .send(Request::SetClipNote {
                sequence: seq,
                clip_id,
                note: "Rekening BCA Kantor".to_owned(),
            })
            .reply,
        Reply::MutationOk { .. }
    ));

    let Reply::ClipNote { note, .. } = client.send(Request::GetClipNote { clip_id }).reply else {
        panic!("expected ClipNote");
    };
    assert_eq!(note, "Rekening BCA Kantor");

    let Reply::ClipsPage { items } = client
        .send(Request::SearchClips {
            text: "BCA Kantor".to_owned(),
            limit: 10,
            pinned_only: false,
            source_app: None,
            since_ms: None,
        })
        .reply
    else {
        panic!("expected ClipsPage for note search");
    };
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].id, clip_id);

    // Body remains untouched!
    let Reply::ClipBody { body, .. } = client.send(Request::GetClipBody { clip_id }).reply else {
        panic!("expected ClipBody");
    };
    assert_eq!(body, "1234-5678-9012");

    // 2. Track 2: Template with `{cursor}` hint + app-scoped `target_apps` persisted across restart.
    let seq = client.seq();
    let Reply::TemplateOk { template, .. } = client
        .send(Request::CreateTemplate {
            sequence: seq,
            title: "SQL Select".to_owned(),
            shortcut: ":sql".to_owned(),
            category: "Dev".to_owned(),
            tags: "sql".to_owned(),
            body: "SELECT * FROM {cursor} WHERE id = 1;".to_owned(),
        })
        .reply
    else {
        panic!("expected TemplateOk");
    };
    let seq = client.seq();
    assert!(matches!(
        client
            .send(Request::SetTemplateTargetApps {
                sequence: seq,
                template_id: template.id,
                target_apps: vec!["Code.exe".to_owned(), "dbeaver.exe".to_owned()],
            })
            .reply,
        Reply::MutationOk { .. }
    ));

    // Restart daemon and verify persistence of both Clip Note and Template Target Apps.
    drop(client);
    h.stop_daemon();
    h.start_daemon();
    let mut client2 = h.connect();

    let Reply::ClipNote { note, .. } = client2.send(Request::GetClipNote { clip_id }).reply else {
        panic!("expected ClipNote after restart");
    };
    assert_eq!(note, "Rekening BCA Kantor");

    let Reply::TemplateTargetApps { target_apps, .. } = client2
        .send(Request::GetTemplateTargetApps {
            template_id: template.id,
        })
        .reply
    else {
        panic!("expected TemplateTargetApps after restart");
    };
    assert_eq!(
        target_apps,
        vec!["code.exe".to_owned(), "dbeaver.exe".to_owned()]
    );

    drop(client2);
    h.stop_daemon();
}

#[test]
fn e2e_privacy_retention_health_formats_and_encrypted_backup() {
    let mut h = E2eHarness::new("privacy-health-backup");
    h.start_daemon();
    let mut client = h.connect();

    // 1. Wave A: Source window title privacy toggle persists across daemon restart.
    let Reply::SourceTitleSetting { enabled } = client.send(Request::GetSourceTitleEnabled).reply
    else {
        panic!("expected SourceTitleSetting");
    };
    assert!(enabled);
    let seq = client.seq();
    assert!(matches!(
        client
            .send(Request::SetSourceTitleEnabled {
                sequence: seq,
                enabled: false,
            })
            .reply,
        Reply::MutationOk { .. }
    ));

    // 2. Wave B: Retention policy roundtrip + Health Report + Vacuum + ClearTemp.
    let seq = client.seq();
    assert!(matches!(
        client
            .send(Request::SetRetentionPolicy {
                sequence: seq,
                text_days: 90,
                media_days: 14,
                max_items: 5_000,
            })
            .reply,
        Reply::MutationOk { .. }
    ));
    let Reply::RetentionPolicy {
        text_days,
        media_days,
        max_items,
    } = client.send(Request::GetRetentionPolicy).reply
    else {
        panic!("expected RetentionPolicy");
    };
    assert_eq!((text_days, media_days, max_items), (90, 14, 5_000));

    let Reply::HealthReport {
        db_bytes,
        daemon_ram_bytes,
        ..
    } = client.send(Request::GetHealthReport).reply
    else {
        panic!("expected HealthReport");
    };
    assert!(db_bytes > 0);
    assert!(daemon_ram_bytes > 0);

    let seq = client.seq();
    assert!(matches!(
        client.send(Request::VacuumDatabase { sequence: seq }).reply,
        Reply::PruneOk { .. }
    ));
    let seq = client.seq();
    assert!(matches!(
        client.send(Request::ClearTempCache { sequence: seq }).reply,
        Reply::PruneOk { .. }
    ));

    // 3. Wave B: ListClipFormats on seeded clip.
    let clip_id = h.seed_clip("Multi-format test clip", "code.exe", 1_000);
    let Reply::ClipFormats { formats, .. } =
        client.send(Request::ListClipFormats { clip_id }).reply
    else {
        panic!("expected ClipFormats");
    };
    assert!(formats.contains(&"text/plain".to_owned()));

    // 4. Wave C: Encrypted .clipvaz backup export, wrong-password reject, and full restore.
    let backup_path = h.db_path.parent().expect("e2e dir").join("backup.clipvaz");
    let _ = std::fs::remove_file(&backup_path);
    let pass = "clipvaz-strong-pass-2026";
    let seq = client.seq();
    let Reply::BackupOk { bytes, .. } = client
        .send(Request::ExportEncryptedBackup {
            sequence: seq,
            output_path: backup_path.to_string_lossy().into_owned(),
            passphrase: pass.to_owned(),
        })
        .reply
    else {
        panic!("expected BackupOk on export");
    };
    assert!(bytes > 64);

    // Wrong passphrase fails fail-closed with PermissionDenied.
    let seq = client.seq();
    assert_eq!(
        client
            .send(Request::ImportEncryptedBackup {
                sequence: seq,
                input_path: backup_path.to_string_lossy().into_owned(),
                passphrase: "wrong-password-here".to_owned(),
            })
            .reply,
        Reply::Error {
            code: WireErrorCode::PermissionDenied
        }
    );

    // Delete the clip, then restore from encrypted .clipvaz and verify clip returns.
    let seq = client.seq();
    assert!(matches!(
        client
            .send(Request::DeleteClip {
                sequence: seq,
                clip_id,
            })
            .reply,
        Reply::MutationOk { .. }
    ));
    let seq = client.seq();
    assert!(matches!(
        client
            .send(Request::ImportEncryptedBackup {
                sequence: seq,
                input_path: backup_path.to_string_lossy().into_owned(),
                passphrase: pass.to_owned(),
            })
            .reply,
        Reply::BackupOk { .. }
    ));
    let Reply::ClipBody { body } = client.send(Request::GetClipBody { clip_id }).reply else {
        panic!("expected restored ClipBody");
    };
    assert_eq!(body, "Multi-format test clip");

    let _ = std::fs::remove_file(&backup_path);
    drop(client);
    h.stop_daemon();
}

#[test]
fn e2e_ocr_settings_and_structured_ocr_guards_over_named_pipe() {
    let mut h = E2eHarness::new("ocr-structured-settings");
    h.start_daemon();
    let mut client = h.connect();

    // 1. Default OCR settings are Auto + auto_fallback=true.
    let Reply::OcrSettings { settings } = client.send(Request::GetOcrSettings).reply else {
        panic!("expected OcrSettings");
    };
    assert_eq!(settings.default_engine, "auto");
    assert!(settings.auto_fallback);

    // 2. Updating OCR settings persists cleanly across GetOcrSettings.
    let seq = client.seq();
    let Reply::OcrSettings { settings: updated } = client
        .send(Request::SetOcrSettings {
            sequence: seq,
            default_engine: "fast".to_owned(),
            auto_fallback: false,
        })
        .reply
    else {
        panic!("expected updated OcrSettings");
    };
    assert_eq!(updated.default_engine, "fast");
    assert!(!updated.auto_fallback);

    let Reply::OcrSettings { settings: reloaded } = client.send(Request::GetOcrSettings).reply
    else {
        panic!("expected reloaded OcrSettings");
    };
    assert_eq!(reloaded.default_engine, "fast");
    assert!(!reloaded.auto_fallback);

    // 3. PollOcrAddonInstall & RemoveOcrAddon roundtrip cleanly.
    let Reply::AddonInstallStatus { status } = client.send(Request::PollOcrAddonInstall).reply
    else {
        panic!("expected AddonInstallStatus for PollOcrAddonInstall");
    };
    assert_eq!(status.preset, "ocr_accurate");

    let seq = client.seq();
    let Reply::OcrSettings { settings: cleared } =
        client.send(Request::RemoveOcrAddon { sequence: seq }).reply
    else {
        panic!("expected OcrSettings after RemoveOcrAddon");
    };
    assert!(!cleared.accurate_installed);
    assert_eq!(cleared.accurate_disk_bytes, 0);

    // 4. Negative case: ExtractOcrStructured on missing clip returns NotFound cleanly.
    assert_eq!(
        client
            .send(Request::ExtractOcrStructured {
                clip_id: 999_999,
                engine_override: None,
            })
            .reply,
        Reply::Error {
            code: WireErrorCode::NotFound
        }
    );

    drop(client);
    h.stop_daemon();
}

#[test]
fn e2e_ipc_multi_client_concurrency_version_mismatch_and_chaos_recovery() {
    use clipvaz_protocol::frame::{read_frame, write_frame};
    use clipvaz_protocol::{ReplyEnvelope, RequestEnvelope, pipe_name_for_session};

    let mut h = E2eHarness::new("ipc-multi-chaos");
    h.start_daemon();

    // 1. Hold 4 simultaneous live Named Pipe connections (proves nMaxInstances > 1, zero ERROR_PIPE_BUSY).
    let mut c1 = h.connect();
    let mut c2 = h.connect();
    let mut c3 = h.connect();
    let mut c4 = h.connect();
    for c in [&mut c1, &mut c2, &mut c3, &mut c4] {
        assert!(matches!(
            c.send(Request::GetSnapshot).reply,
            Reply::Snapshot { .. }
        ));
        assert!(matches!(
            c.send(Request::ListClips { limit: 10 }).reply,
            Reply::ClipsPage { .. }
        ));
    }

    // 2. CancelRequest returns cleanly on an active connection.
    assert!(matches!(
        c1.send(Request::CancelRequest { request_id: 777 }).reply,
        Reply::MutationOk { .. }
    ));

    // 3. Protocol version mismatch returns structured VersionMismatch without harming other clients.
    {
        let pipe_name = pipe_name_for_session(&h.instance_key).expect("pipe name");
        let mut raw = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&pipe_name)
            .expect("open pipe for version mismatch");
        let bad = RequestEnvelope {
            version: 99,
            connection_nonce: 0,
            request_id: 1,
            request: Request::Handshake {
                min_version: 99,
                max_version: 99,
            },
        };
        write_frame(&mut raw, &bad).expect("write bad handshake");
        let rep: ReplyEnvelope = read_frame(&mut raw).expect("read mismatch reply");
        assert_eq!(
            rep.reply,
            Reply::Error {
                code: WireErrorCode::VersionMismatch
            }
        );
    }

    // Existing client c1 still works cleanly after bad client disconnected.
    assert!(matches!(
        c1.send(Request::GetSnapshot).reply,
        Reply::Snapshot { .. }
    ));
    drop(c1);
    drop(c2);
    drop(c3);
    drop(c4);

    // 4. Rapid 30x connect/list/disconnect stress (verifies zero HANDLE/slot leak).
    for _ in 0..30 {
        let mut c = h.connect();
        assert!(matches!(
            c.send(Request::ListClips { limit: 5 }).reply,
            Reply::ClipsPage { .. }
        ));
    }

    // 5. Chaos disconnect & daemon restart recovery.
    let stale_client = h.connect();
    h.stop_daemon();
    drop(stale_client);

    h.start_daemon();
    let mut recovered = h.connect();
    assert!(matches!(
        recovered.send(Request::GetSnapshot).reply,
        Reply::Snapshot { .. }
    ));
    drop(recovered);
    h.stop_daemon();
}

#[test]
fn e2e_p2_07_09_sessions_barrier_resume_stale_clear_and_delete() {
    let mut h = E2eHarness::new("p2-sessions");
    h.start_daemon();
    let c1 = h.seed_clip("alpha session item", "Code.exe", 1_700_000_010_000);
    let c2 = h.seed_clip("beta session item", "Code.exe", 1_700_000_020_000);
    let c3 = h.seed_clip("gamma session item", "notepad.exe", 1_700_000_030_000);
    let mut client = h.connect();

    // Capture revision BEFORE SaveSession to test stale ClearHistory barrier (`NEG-45` / `AC-28.9`).
    let snap_before = client.send(Request::GetSnapshot);
    let stale_rev = snap_before.revision;

    // Empty name must be rejected cleanly with zero partial session (does not advance sequence).
    let bad_save = client.send(Request::SaveSession {
        sequence: 1,
        name: "   ".to_owned(),
        clip_ids: vec![c1, c2],
    });
    assert_eq!(
        bad_save.reply,
        Reply::Error {
            code: WireErrorCode::InvalidInput
        }
    );

    // Save session with [c1, c2, c3].
    let s = client.seq();
    let saved = client.send(Request::SaveSession {
        sequence: s,
        name: "Sprint P2".to_owned(),
        clip_ids: vec![c1, c2, c3],
    });
    let session = match saved.reply {
        Reply::SessionSaved { session } => session,
        other => panic!("expected SessionSaved, got {other:?}"),
    };
    let sid = session.id;
    assert_eq!(session.clip_count, 3);
    assert!(saved.revision > stale_rev);

    // Stale ClearHistory using pre-SaveSession revision MUST fail and preserve clips & session.
    let s = client.seq();
    let stale_clear = client.send(Request::ClearHistory {
        sequence: s,
        confirmed_revision: stale_rev,
    });
    assert_eq!(
        stale_clear.reply,
        Reply::Error {
            code: WireErrorCode::Conflict
        }
    );
    match client.send(Request::ListClips { limit: 10 }).reply {
        Reply::ClipsPage { items, .. } => assert_eq!(items.len(), 3),
        other => panic!("expected ClipsPage, got {other:?}"),
    }

    // Rename & set last_viewed_clip_id (`P2-09`), then verify survival across daemon restart.
    let s = client.seq();
    assert!(matches!(
        client
            .send(Request::RenameSession {
                sequence: s,
                session_id: sid,
                name: "Sprint P2 Renamed".to_owned(),
            })
            .reply,
        Reply::MutationOk { .. }
    ));
    let s = client.seq();
    assert!(matches!(
        client
            .send(Request::SetSessionLastViewed {
                sequence: s,
                session_id: sid,
                clip_id: c2,
            })
            .reply,
        Reply::MutationOk { .. }
    ));

    drop(client);
    h.stop_daemon();
    h.start_daemon();
    let mut client = h.connect();

    let sessions = match client.send(Request::ListSessions).reply {
        Reply::SessionsPage { sessions } => sessions,
        other => panic!("expected SessionsPage, got {other:?}"),
    };
    assert_eq!(sessions.len(), 1);
    assert_eq!(sessions[0].id, sid);
    assert_eq!(sessions[0].name, "Sprint P2 Renamed");
    assert_eq!(sessions[0].last_viewed_clip_id, Some(c2));

    // Delete last_viewed clip c2: session remains readable with 2 surviving clips (`P2-09`).
    let s = client.seq();
    assert!(matches!(
        client
            .send(Request::DeleteClip {
                sequence: s,
                clip_id: c2,
            })
            .reply,
        Reply::MutationOk { .. }
    ));
    match client
        .send(Request::GetSessionClips {
            session_id: sid,
            limit: 10,
        })
        .reply
    {
        Reply::ClipsPage { items, .. } => {
            assert_eq!(items.len(), 2);
            assert!(items.iter().all(|it| it.id != c2));
        }
        other => panic!("expected ClipsPage for session, got {other:?}"),
    }

    // DeleteSession preserves underlying clips c1 and c3 in History.
    let s = client.seq();
    assert!(matches!(
        client
            .send(Request::DeleteSession {
                sequence: s,
                session_id: sid,
            })
            .reply,
        Reply::MutationOk { .. }
    ));
    match client.send(Request::ListClips { limit: 10 }).reply {
        Reply::ClipsPage { items, .. } => {
            assert_eq!(items.len(), 2);
            assert!(items.iter().any(|it| it.id == c1));
            assert!(items.iter().any(|it| it.id == c3));
        }
        other => panic!("expected ClipsPage after DeleteSession, got {other:?}"),
    }

    // Same-name recreation MUST get a strictly fresh session ID (schema v12 AUTOINCREMENT, `NEG-48`)
    // with zero resurrected clips (`last_viewed_clip_id == None`).
    let s = client.seq();
    let recreated = client.send(Request::SaveSession {
        sequence: s,
        name: "Sprint P2 Renamed".to_owned(),
        clip_ids: vec![c1],
    });
    match recreated.reply {
        Reply::SessionSaved { session: s2 } => {
            assert_ne!(s2.id, sid);
            assert!(s2.id > sid);
            assert_eq!(s2.clip_count, 1);
            assert_eq!(s2.last_viewed_clip_id, None);
        }
        other => panic!("expected SessionSaved on recreate, got {other:?}"),
    }

    drop(client);
    h.stop_daemon();
}

#[test]
fn e2e_lan_receive_file_upload_preconnect_and_pause_error() {
    use std::io::{Read, Write};
    use std::net::TcpStream;

    let mut h = E2eHarness::new("lan_receive_e2e");
    h.start_daemon();
    let mut client = h.connect();
    assert_eq!(client.send(Request::Ping).reply, Reply::Pong);

    // 1. Start LAN Receive, hold idle preconnect socket open, fetch HTML, upload binary file.
    let seq = client.seq();
    let Reply::LanShareStatus {
        active,
        mode,
        url: Some(recv_url),
        ..
    } = client
        .send(Request::StartLanShareReceive { sequence: seq })
        .reply
    else {
        panic!("expected active LanShareStatus");
    };
    assert!(active);
    assert_eq!(mode, Some(clipvaz_protocol::LanShareMode::Receive));

    let without_scheme = recv_url.strip_prefix("http://").expect("http");
    let (host_port, token) = without_scheme.split_once('/').expect("token");

    let idle = TcpStream::connect(host_port).expect("idle preconnect");
    thread::sleep(Duration::from_millis(20));

    // Fetch mobile HTML page while idle socket is still open.
    let mut get_s = TcpStream::connect(host_port).expect("connect get");
    get_s
        .set_read_timeout(Some(Duration::from_secs(3)))
        .expect("timeout");
    get_s
        .write_all(format!("GET /{token} HTTP/1.1\r\nHost: localhost\r\n\r\n").as_bytes())
        .expect("write get");
    let mut html_resp = String::new();
    get_s.read_to_string(&mut html_resp).expect("read html");
    assert!(html_resp.starts_with("HTTP/1.1 200"));
    assert!(html_resp.contains("Content-Security-Policy:"));
    assert!(html_resp.contains("fileEl.click()"));

    // Upload a binary file with Expect: 100-continue and URL-encoded filename.
    let png_bytes: Vec<u8> = b"\x89PNG\r\n\x1a\nclipvaz-test-payload".to_vec();
    let mut up_s = TcpStream::connect(host_port).expect("connect upload");
    up_s.set_read_timeout(Some(Duration::from_secs(3)))
        .expect("timeout");
    up_s.write_all(
        format!(
            "POST /{token} HTTP/1.1\r\nHost: localhost\r\nExpect: 100-continue\r\nContent-Type: image/png\r\nX-Filename: photo%20test.png\r\nContent-Length: {}\r\n\r\n",
            png_bytes.len()
        )
        .as_bytes(),
    )
    .expect("write upload headers");
    let mut cont = [0u8; 64];
    let n = up_s.read(&mut cont).expect("read 100 continue");
    assert!(
        String::from_utf8_lossy(&cont[..n]).starts_with("HTTP/1.1 100 Continue"),
        "expected 100 Continue"
    );
    up_s.write_all(&png_bytes).expect("write upload body");
    let mut up_resp = String::new();
    up_s.read_to_string(&mut up_resp).expect("read upload resp");
    assert!(up_resp.starts_with("HTTP/1.1 200"));

    // Verify binary upload is staged (NOT yet in History), check /status, then commit explicitly.
    let mut st_s = TcpStream::connect(host_port).expect("connect status");
    st_s.set_read_timeout(Some(Duration::from_secs(3)))
        .expect("timeout");
    st_s.write_all(format!("GET /{token}/status HTTP/1.1\r\nHost: localhost\r\n\r\n").as_bytes())
        .expect("write status");
    let mut status_resp = String::new();
    st_s.read_to_string(&mut status_resp).expect("read status");
    assert!(status_resp.starts_with("HTTP/1.1 200"));
    assert!(status_resp.contains("\"count\":1"));

    let Reply::LanShareStatus {
        active,
        expires_at_ms: initial_exp,
        received_items,
        ..
    } = client.send(Request::GetLanShareStatus).reply
    else {
        panic!("expected LanShareStatus after binary upload");
    };
    assert!(active);
    let file_item_id = received_items
        .iter()
        .find(|it| {
            it.kind == clipvaz_protocol::LanReceivedItemKind::File
                && it.label.contains("photo test.png")
                && !it.committed
        })
        .expect("staged file item missing")
        .item_id;

    // Extend TTL works and increases expiry window.
    let seq = client.seq();
    let Reply::LanShareStatus {
        expires_at_ms: extended_exp,
        ..
    } = client
        .send(Request::ExtendLanShareTtl {
            sequence: seq,
            add_secs: 300,
        })
        .reply
    else {
        panic!("expected LanShareStatus after ExtendLanShareTtl");
    };
    assert!(extended_exp >= initial_exp);

    // Send a second text item in the SAME session (proves multi-transfer works!).
    let second_txt = "Second staged text";
    let mut s2 = TcpStream::connect(host_port).expect("connect second");
    s2.set_read_timeout(Some(Duration::from_secs(3)))
        .expect("timeout");
    s2.write_all(
        format!(
            "POST /{token} HTTP/1.1\r\nHost: localhost\r\nContent-Type: text/plain; charset=utf-8\r\nContent-Length: {}\r\n\r\n{second_txt}",
            second_txt.len()
        )
        .as_bytes(),
    )
    .expect("write second");
    let mut s2_resp = String::new();
    s2.read_to_string(&mut s2_resp).expect("read second");
    assert!(s2_resp.starts_with("HTTP/1.1 200"));

    // Discard second item and confirm it disappears without entering History.
    let Reply::LanShareStatus { received_items, .. } =
        client.send(Request::GetLanShareStatus).reply
    else {
        panic!("expected LanShareStatus");
    };
    assert_eq!(received_items.len(), 2);
    let discard_id = received_items
        .iter()
        .find(|it| it.preview.contains(second_txt))
        .expect("second staged item")
        .item_id;
    let seq = client.seq();
    let Reply::LanShareStatus { received_items, .. } = client
        .send(Request::DiscardLanReceivedItem {
            sequence: seq,
            item_id: discard_id,
        })
        .reply
    else {
        panic!("expected LanShareStatus after discard");
    };
    assert_eq!(received_items.len(), 1);

    // Commit binary file explicitly -> appears as FileList in ListClips.
    let seq = client.seq();
    let Reply::LanShareStatus { received_items, .. } = client
        .send(Request::CommitLanReceivedItem {
            sequence: seq,
            item_id: file_item_id,
            copy_to_clipboard: false,
        })
        .reply
    else {
        panic!("expected LanShareStatus after commit");
    };
    assert!(received_items[0].committed);

    let Reply::ClipsPage { items } = client.send(Request::ListClips { limit: 10 }).reply else {
        panic!("expected ClipsPage after binary LAN commit");
    };
    let uploaded_item = items
        .iter()
        .find(|c| {
            c.kind == clipvaz_protocol::WireClipKind::FileList
                && c.preview.contains("photo test.png")
        })
        .expect("committed file clip missing from history");
    assert_eq!(uploaded_item.kind, clipvaz_protocol::WireClipKind::FileList);
    drop(idle);

    // 2. Verify paused capture returns explicit 422 reason and keeps server open for retry.
    let seq = client.seq();
    let Reply::LanShareStatus {
        url: Some(recv_url2),
        ..
    } = client
        .send(Request::StartLanShareReceive { sequence: seq })
        .reply
    else {
        panic!("expected second active LanShareStatus");
    };
    let seq = client.seq();
    assert!(matches!(
        client
            .send(Request::PauseCapture {
                sequence: seq,
                duration_secs: 60,
            })
            .reply,
        Reply::MutationOk { .. }
    ));

    let without_scheme2 = recv_url2.strip_prefix("http://").expect("http");
    let (host_port2, token2) = without_scheme2.split_once('/').expect("token");
    let txt = "Retry after resume";
    let mut p_s = TcpStream::connect(host_port2).expect("connect paused post");
    p_s.set_read_timeout(Some(Duration::from_secs(3)))
        .expect("timeout");
    p_s.write_all(
        format!(
            "POST /{token2} HTTP/1.1\r\nHost: localhost\r\nContent-Type: text/plain; charset=utf-8\r\nContent-Length: {}\r\n\r\n{txt}",
            txt.len()
        )
        .as_bytes(),
    )
    .expect("write paused post");
    let mut paused_resp = String::new();
    p_s.read_to_string(&mut paused_resp)
        .expect("read paused resp");
    assert!(paused_resp.starts_with("HTTP/1.1 422"));
    assert!(paused_resp.contains("Capture is paused on your PC"));

    // Resume capture and retry on the SAME session URL.
    let seq = client.seq();
    assert!(matches!(
        client
            .send(Request::PauseCapture {
                sequence: seq,
                duration_secs: 0,
            })
            .reply,
        Reply::MutationOk { .. }
    ));
    let mut r_s = TcpStream::connect(host_port2).expect("connect retry post");
    r_s.set_read_timeout(Some(Duration::from_secs(3)))
        .expect("timeout");
    r_s.write_all(
        format!(
            "POST /{token2} HTTP/1.1\r\nHost: localhost\r\nContent-Type: text/plain; charset=utf-8\r\nContent-Length: {}\r\n\r\n{txt}",
            txt.len()
        )
        .as_bytes(),
    )
    .expect("write retry post");
    let mut retry_resp = String::new();
    r_s.read_to_string(&mut retry_resp)
        .expect("read retry resp");
    assert!(retry_resp.starts_with("HTTP/1.1 200"));

    let Reply::LanShareStatus { received_items, .. } =
        client.send(Request::GetLanShareStatus).reply
    else {
        panic!("expected LanShareStatus after retry");
    };
    let retry_id = received_items
        .iter()
        .find(|it| it.preview.contains(txt))
        .expect("retry staged item missing")
        .item_id;
    let seq = client.seq();
    assert!(matches!(
        client
            .send(Request::CommitLanReceivedItem {
                sequence: seq,
                item_id: retry_id,
                copy_to_clipboard: false,
            })
            .reply,
        Reply::LanShareStatus { .. }
    ));

    let Reply::ClipsPage { items } = client.send(Request::ListClips { limit: 10 }).reply else {
        panic!("expected ClipsPage after retry commit");
    };
    assert!(items.iter().any(|c| c.preview.contains(txt)));

    drop(client);
    h.stop_daemon();
}

#[test]
fn e2e_all_categories_and_category_actions() {
    use clipvaz_core::context_menu::{
        MenuActionId, MenuClipContext, MenuEntryKind, MenuSection, MenuSettingsContext,
        MenuTargetContext, resolve_context_menu,
    };
    use clipvaz_core::file_list::{FilePreviewCategory, classify_file_path};
    use clipvaz_core::rich_table::{
        detect_tsv_table, html_to_markdown, table_to_csv, table_to_csv_semicolon, table_to_json,
        table_to_markdown, table_to_sql_in,
    };

    fn collect_actions(sections: &[MenuSection]) -> Vec<MenuActionId> {
        fn walk(entries: &[clipvaz_core::context_menu::MenuEntry], out: &mut Vec<MenuActionId>) {
            for e in entries {
                match &e.kind {
                    MenuEntryKind::Action(id) => out.push(*id),
                    MenuEntryKind::Submenu(sub) => walk(sub, out),
                }
            }
        }
        let mut out = Vec::new();
        for s in sections {
            walk(&s.entries, &mut out);
        }
        out
    }

    let mut h = E2eHarness::new("all_categories");
    let work_dir = h.db_path.parent().expect("db parent").join("files");
    std::fs::create_dir_all(&work_dir).expect("create files dir");

    let png_path = work_dir.join("shot.png");
    let png2_path = work_dir.join("shot2.png");
    let pdf_path = work_dir.join("spec.pdf");
    let missing_path = work_dir.join("missing.pdf");
    const TINY_PNG: &[u8] = &[
        0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x48, 0x44,
        0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00, 0x00, 0x1f,
        0x15, 0xc4, 0x89, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x44, 0x41, 0x54, 0x78, 0x9c, 0x63, 0xf8,
        0xcf, 0xc0, 0xf0, 0x1f, 0x00, 0x05, 0x00, 0x01, 0xff, 0x89, 0x99, 0x3d, 0x1d, 0x00, 0x00,
        0x00, 0x00, 0x49, 0x45, 0x4e, 0x44, 0xae, 0x42, 0x60, 0x82,
    ];
    std::fs::write(&png_path, TINY_PNG).expect("write png1");
    std::fs::write(&png2_path, TINY_PNG).expect("write png2");
    std::fs::write(&pdf_path, b"%PDF-1.4\n1 0 obj<<>>endobj\n%%EOF\n").expect("write pdf");

    h.start_daemon();
    let mut client = h.connect();

    let id_text = h.seed_clip("Plain hello clipvaz", "notepad.exe", 10_000);
    let id_url = h.seed_clip(
        "https://example.com/item?id=7&utm_source=ig&fbclid=abc",
        "msedge.exe",
        11_000,
    );
    let id_color = h.seed_clip("#3b82f6", "figma.exe", 12_000);
    let id_code = h.seed_clip(
        "fn main() {\n    let x = 42;\n    println!(\"{x}\");\n}",
        "Code.exe",
        13_000,
    );
    let id_json_obj = h.seed_clip(r#"{"host":"localhost","port":8080}"#, "Code.exe", 14_000);
    let id_json_arr = h.seed_clip("[1, 2, 3]", "Code.exe", 15_000);
    let id_yaml = h.seed_clip(
        "host: localhost\nport: 8080\ndebug: true",
        "Code.exe",
        16_000,
    );
    let id_env = h.seed_clip("API_KEY=secret\nPORT=8080", "Code.exe", 17_000);
    let id_fin = h.seed_clip("Rp 1.500.000", "excel.exe", 18_000);
    let id_email = h.seed_clip("dev@clipvaz.app", "outlook.exe", 19_000);
    let id_phone = h.seed_clip("0812-3456-7890", "whatsapp.exe", 20_000);

    let (id_rich, id_tbl, id_multi_png, id_pdf, _id_missing) = {
        let conn = Connection::open(&h.db_path).expect("open db");
        conn.busy_timeout(Duration::from_millis(500)).expect("busy");

        let h_rich = blake3::hash(b"all-cat-rich");
        let cf_html =
            "Version:0.9\r\n<!--StartFragment--><p>Hello <b>Clipvaz</b></p><!--EndFragment-->";
        conn.execute(
            "INSERT INTO clips(kind, content_hash, preview, pinned, use_count, latest_ms, last_counted_ms, created_ms, is_sensitive)
             VALUES('rich_text', ?1, 'Hello Clipvaz', 0, 1, 21000, 21000, 21000, 0)",
            params![h_rich.as_bytes().as_slice()],
        )
        .expect("insert rich");
        let id_rich = conn.last_insert_rowid() as u64;
        conn.execute(
            "INSERT INTO clip_bodies(clip_id, body, html_body) VALUES(?1, 'Hello Clipvaz', ?2)",
            params![id_rich as i64, cf_html],
        )
        .expect("insert rich body");

        let h_tbl = blake3::hash(b"all-cat-table");
        let tsv = "name\tage\nAlice\t30\nBob\t25";
        conn.execute(
            "INSERT INTO clips(kind, content_hash, preview, pinned, use_count, latest_ms, last_counted_ms, created_ms, is_sensitive)
             VALUES('table', ?1, 'Table 3×2 · name | age', 0, 1, 22000, 22000, 22000, 0)",
            params![h_tbl.as_bytes().as_slice()],
        )
        .expect("insert table");
        let id_tbl = conn.last_insert_rowid() as u64;
        conn.execute(
            "INSERT INTO clip_bodies(clip_id, body, html_body) VALUES(?1, ?2, NULL)",
            params![id_tbl as i64, tsv],
        )
        .expect("insert table body");

        let multi_body = format!("{}\n{}", png_path.display(), png2_path.display());
        let h_mpng = blake3::hash(multi_body.as_bytes());
        conn.execute(
            "INSERT INTO clips(kind, content_hash, preview, pinned, use_count, latest_ms, last_counted_ms, created_ms, is_sensitive)
             VALUES('file_list', ?1, 'shot.png (+1 more)', 0, 1, 23000, 23000, 23000, 0)",
            params![h_mpng.as_bytes().as_slice()],
        )
        .expect("insert multi png");
        let id_mpng = conn.last_insert_rowid() as u64;
        conn.execute(
            "INSERT INTO clip_bodies(clip_id, body, html_body) VALUES(?1, ?2, NULL)",
            params![id_mpng as i64, multi_body],
        )
        .expect("insert multi png body");

        let pdf_body = pdf_path.to_string_lossy().into_owned();
        let h_pdf = blake3::hash(pdf_body.as_bytes());
        conn.execute(
            "INSERT INTO clips(kind, content_hash, preview, pinned, use_count, latest_ms, last_counted_ms, created_ms, is_sensitive)
             VALUES('file_list', ?1, 'spec.pdf', 0, 1, 24000, 24000, 24000, 0)",
            params![h_pdf.as_bytes().as_slice()],
        )
        .expect("insert pdf");
        let id_pdf = conn.last_insert_rowid() as u64;
        conn.execute(
            "INSERT INTO clip_bodies(clip_id, body, html_body) VALUES(?1, ?2, NULL)",
            params![id_pdf as i64, pdf_body],
        )
        .expect("insert pdf body");

        let miss_body = missing_path.to_string_lossy().into_owned();
        let h_miss = blake3::hash(miss_body.as_bytes());
        conn.execute(
            "INSERT INTO clips(kind, content_hash, preview, pinned, use_count, latest_ms, last_counted_ms, created_ms, is_sensitive)
             VALUES('file_list', ?1, 'missing.pdf', 0, 1, 25000, 25000, 25000, 0)",
            params![h_miss.as_bytes().as_slice()],
        )
        .expect("insert missing");
        let id_miss = conn.last_insert_rowid() as u64;
        conn.execute(
            "INSERT INTO clip_bodies(clip_id, body, html_body) VALUES(?1, ?2, NULL)",
            params![id_miss as i64, miss_body],
        )
        .expect("insert missing body");

        (id_rich, id_tbl, id_mpng, id_pdf, id_miss)
    };

    let bgra = [0x99u8, 0x66, 0x33, 0xff].repeat(16);
    let dib = build_dib_32bpp(4, 4, &bgra);
    let (id_img, _img_blob) = seed_image_clip(&h.db_path, &dib, 4, 4, "mspaint.exe", 26_000, false);

    // 1. Verify ListClips includes all seeded categories and multi-file classification strips suffix.
    let Reply::ClipsPage { items } = client.send(Request::ListClips { limit: 50 }).reply else {
        panic!("expected ClipsPage");
    };
    assert!(items.len() >= 17, "expected >= 17 seeded clips");
    let multi_item = items
        .iter()
        .find(|i| i.id == id_multi_png)
        .expect("multi png");
    assert_eq!(
        classify_file_path(&multi_item.preview),
        FilePreviewCategory::Image
    );

    // 2. Verify rich text HTML & table category transforms on daemon-fetched payloads.
    let Reply::ClipHtml { html } = client.send(Request::GetClipHtml { clip_id: id_rich }).reply
    else {
        panic!("expected ClipHtml");
    };
    assert!(
        html_to_markdown(&html)
            .expect("html->md")
            .contains("Clipvaz")
    );

    let Reply::ClipBody { body: tsv_body } =
        client.send(Request::GetClipBody { clip_id: id_tbl }).reply
    else {
        panic!("expected table body");
    };
    let parsed_tbl = detect_tsv_table(&tsv_body).expect("detect tsv");
    assert!(table_to_markdown(&parsed_tbl).is_some());
    assert!(table_to_csv(&parsed_tbl).is_some());
    assert!(table_to_csv_semicolon(&parsed_tbl).is_some());
    assert!(table_to_json(&parsed_tbl).is_some());
    assert!(table_to_sql_in(&parsed_tbl).is_some());

    // 3. Verify text/url/color/code/json/yaml/env/finance/contacts category transforms + menu rules.
    let settings = MenuSettingsContext {
        workspace_count: 2,
        ..MenuSettingsContext::default()
    };
    let mut check_menu_and_tx = |id: u64,
                                 expected: MenuActionId,
                                 forbidden: Option<MenuActionId>,
                                 op: Option<TransformOp>| {
        let Reply::ClipBody { body } = client.send(Request::GetClipBody { clip_id: id }).reply
        else {
            panic!("expected body for clip {id}");
        };
        let ctx = MenuClipContext {
            kind: clipvaz_core::ClipKind::Text,
            text: &body,
            is_sensitive: false,
            is_pinned: false,
            in_queue: false,
            in_session_view: false,
            is_global: false,
            is_image_file: false,
            is_pdf_file: false,
            file_exists: true,
            has_source_ref: false,
            source_app: Some("Code.exe"),
            shift_insert_enabled: false,
            ocr_available: true,
            qr_available: false,
        };
        let actions = collect_actions(&resolve_context_menu(
            &ctx,
            MenuTargetContext::default(),
            settings,
        ));
        assert!(
            actions.contains(&expected),
            "clip {id} missing {expected:?}"
        );
        if let Some(bad) = forbidden {
            assert!(
                !actions.contains(&bad),
                "clip {id} unexpectedly has {bad:?}"
            );
        }
        if let Some(t) = op {
            assert!(
                apply_transform(&body, t).is_ok(),
                "transform {t:?} failed for clip {id}"
            );
        }
    };
    check_menu_and_tx(
        id_url,
        MenuActionId::StripUrlTracking,
        None,
        Some(TransformOp::StripUrlTracking),
    );
    check_menu_and_tx(
        id_color,
        MenuActionId::HexToOklch,
        None,
        Some(TransformOp::HexToOklch),
    );
    check_menu_and_tx(
        id_code,
        MenuActionId::BeautifyCode,
        Some(MenuActionId::ConfigToYaml),
        Some(TransformOp::BeautifyCode),
    );
    check_menu_and_tx(
        id_json_obj,
        MenuActionId::ConfigToYaml,
        None,
        Some(TransformOp::ConfigToYaml),
    );
    check_menu_and_tx(
        id_json_arr,
        MenuActionId::FormatJsonPretty,
        Some(MenuActionId::ConfigToYaml),
        Some(TransformOp::FormatJsonPretty),
    );
    check_menu_and_tx(
        id_yaml,
        MenuActionId::ConfigToJson,
        None,
        Some(TransformOp::ConfigToJson),
    );
    check_menu_and_tx(
        id_env,
        MenuActionId::StripEnvValues,
        None,
        Some(TransformOp::StripEnvValues),
    );
    check_menu_and_tx(
        id_fin,
        MenuActionId::FinanceRawNumber,
        None,
        Some(TransformOp::FinanceRawNumber),
    );
    check_menu_and_tx(
        id_email,
        MenuActionId::ExtractEmails,
        None,
        Some(TransformOp::ExtractEmails),
    );
    check_menu_and_tx(
        id_phone,
        MenuActionId::ExtractPhonesWa,
        None,
        Some(TransformOp::ExtractPhonesWa),
    );

    // Missing file menu contains ONLY PastePathsAsText + Delete.
    let miss_ctx = MenuClipContext {
        kind: clipvaz_core::ClipKind::FileList,
        text: "missing.pdf",
        is_sensitive: false,
        is_pinned: false,
        in_queue: false,
        in_session_view: false,
        is_global: false,
        is_image_file: false,
        is_pdf_file: true,
        file_exists: false,
        has_source_ref: false,
        source_app: None,
        shift_insert_enabled: false,
        ocr_available: false,
        qr_available: false,
    };
    assert_eq!(
        collect_actions(&resolve_context_menu(
            &miss_ctx,
            MenuTargetContext::default(),
            settings
        )),
        vec![MenuActionId::PastePathsAsText, MenuActionId::Delete]
    );

    // 4. Verify Image category actions over Named Pipe (WebP + PNG resize + 50% file resize).
    for (max_dim, fmt) in [(16384, "webp"), (1024, "png")] {
        let seq = client.seq();
        let Reply::ImageResized {
            path, output_bytes, ..
        } = client
            .send(Request::ResizeImageMaxDim {
                sequence: seq,
                clip_id: id_img,
                max_dim,
                format: fmt.to_owned(),
            })
            .reply
        else {
            panic!("expected ImageResized for {fmt}");
        };
        assert!(output_bytes > 0);
        assert!(Path::new(&path).exists());
    }
    let seq = client.seq();
    assert!(matches!(
        client
            .send(Request::ResizeImageAsFile {
                sequence: seq,
                clip_id: id_img,
                scale_percent: 50,
                target_hwnd: 0,
                target_pid: 0,
                observed_sequence: u32::MAX,
            })
            .reply,
        Reply::PasteResult { .. }
    ));

    // 5. Verify FileList PDF preview & ListClipFormats + label/note + workspace + global pin + session + template.
    assert!(matches!(
        client
            .send(Request::GetFilePreview { clip_id: id_pdf })
            .reply,
        Reply::FilePreview { .. }
    ));
    assert!(matches!(
        client
            .send(Request::ListClipFormats { clip_id: id_rich })
            .reply,
        Reply::ClipFormats { .. }
    ));

    let seq = client.seq();
    assert!(matches!(
        client
            .send(Request::SetClipNote {
                sequence: seq,
                clip_id: id_text,
                note: "category-label".to_owned(),
            })
            .reply,
        Reply::MutationOk { .. }
    ));
    let Reply::ClipNote { note, .. } = client.send(Request::GetClipNote { clip_id: id_text }).reply
    else {
        panic!("expected ClipNote");
    };
    assert_eq!(note, "category-label");

    let seq = client.seq();
    assert!(matches!(
        client
            .send(Request::UpsertWorkspace {
                sequence: seq,
                id: None,
                name: "Work".to_owned(),
                accent_color: "#3b82f6".to_owned(),
            })
            .reply,
        Reply::WorkspacesList { .. }
    ));
    let Reply::WorkspacesList { workspaces, .. } = client.send(Request::ListWorkspaces).reply
    else {
        panic!("expected WorkspacesList");
    };
    let work_ws_id = workspaces
        .iter()
        .find(|w| w.name == "Work")
        .expect("Work workspace")
        .id
        .clone();
    let seq = client.seq();
    assert!(matches!(
        client
            .send(Request::MoveClipWorkspace {
                sequence: seq,
                clip_id: id_text,
                target_workspace_id: work_ws_id,
            })
            .reply,
        Reply::WorkspaceAck { .. }
    ));
    // Unpinned clips cannot be marked global; pin first, then ToggleItemGlobal succeeds.
    let seq = client.seq();
    assert_eq!(
        client
            .send(Request::ToggleItemGlobal {
                sequence: seq,
                is_template: false,
                item_id: id_text,
                is_global: true,
            })
            .reply,
        Reply::Error {
            code: WireErrorCode::NotFound
        }
    );
    let seq = client.seq();
    assert!(matches!(
        client
            .send(Request::SetPinned {
                sequence: seq,
                clip_id: id_text,
                pinned: true,
            })
            .reply,
        Reply::MutationOk { .. }
    ));
    let seq = client.seq();
    assert!(matches!(
        client
            .send(Request::ToggleItemGlobal {
                sequence: seq,
                is_template: false,
                item_id: id_text,
                is_global: true,
            })
            .reply,
        Reply::WorkspaceAck { .. }
    ));

    let seq = client.seq();
    assert!(matches!(
        client
            .send(Request::SaveSession {
                sequence: seq,
                name: "AllCats".to_owned(),
                clip_ids: vec![id_url, id_color, id_code],
            })
            .reply,
        Reply::SessionSaved { .. }
    ));
    let seq = client.seq();
    let Reply::TemplateOk { template, .. } = client
        .send(Request::CreateTemplate {
            sequence: seq,
            title: "Greeting".to_owned(),
            shortcut: "/hi".to_owned(),
            category: "General".to_owned(),
            tags: "test".to_owned(),
            body: "Hello {{name}}".to_owned(),
        })
        .reply
    else {
        panic!("expected TemplateOk");
    };
    let seq = client.seq();
    assert!(matches!(
        client
            .send(Request::UseTemplate {
                sequence: seq,
                template_id: template.id,
                expected_version: template.version,
                values: vec![("name".to_owned(), "Clipvaz".to_owned())],
                target_hwnd: 0,
                target_pid: 0,
                observed_sequence: u32::MAX,
            })
            .reply,
        Reply::PasteResult { .. }
    ));

    drop(client);
    h.stop_daemon();
}

#[test]
fn e2e_converters_csv_pdf_save_next_and_cancel_security() {
    use clipvaz_protocol::{WireConvertKind, WireConvertState};

    fn poll_until_done(
        client: &mut PipeClient,
        job_id: u64,
    ) -> clipvaz_protocol::WireConvertStatus {
        for _ in 0..100 {
            match client.send(Request::PollConvertJob { job_id }).reply {
                Reply::ConvertJobStatus { status } if status.state != WireConvertState::Running => {
                    return status;
                }
                Reply::ConvertJobStatus { .. } => thread::sleep(Duration::from_millis(25)),
                other => panic!("unexpected poll reply: {other:?}"),
            }
        }
        panic!("convert job {job_id} timed out");
    }

    let mut h = E2eHarness::new("converters_audit");
    let work_dir = h.db_path.parent().expect("db parent").join("conv_files");
    std::fs::create_dir_all(&work_dir).expect("mkdir conv_files");

    // Seed comma CSV, SRT, SVG, and valid uncompressed PDF.
    let csv_path = work_dir.join("data.csv");
    std::fs::write(
        &csv_path,
        "name,city,amount\nAlice,\"Jakarta, ID\",150000\nBob,Bandung,75000\n",
    )
    .expect("write csv");

    let srt_path = work_dir.join("sub.srt");
    std::fs::write(
        &srt_path,
        "1\n00:00:01,000 --> 00:00:02,500\nHalo, dunia --> tes, ya\n",
    )
    .expect("write srt");

    let svg_path = work_dir.join("icon.svg");
    std::fs::write(
        &svg_path,
        "<svg xmlns=\"http://www.w3.org/2000/svg\"><!-- comment -->  <path d=\"M0 0h10\"/></svg>",
    )
    .expect("write svg");

    let pdf_path = work_dir.join("report.pdf");
    {
        use lopdf::dictionary;
        let mut doc = lopdf::Document::with_version("1.5");
        let pages_id = doc.new_object_id();
        let page_id = doc.new_object_id();
        let content_id = doc.add_object(lopdf::Stream::new(
            dictionary! {},
            b"BT (Clipvaz PDF E2E) Tj ET".repeat(20),
        ));
        doc.objects.insert(
            page_id,
            lopdf::Object::Dictionary(dictionary! {
                "Type" => "Page",
                "Parent" => pages_id,
                "MediaBox" => vec![0.into(), 0.into(), 595.into(), 842.into()],
                "Contents" => content_id,
            }),
        );
        doc.objects.insert(
            pages_id,
            lopdf::Object::Dictionary(dictionary! {
                "Type" => "Pages",
                "Kids" => vec![page_id.into()],
                "Count" => 1,
            }),
        );
        let cat_id = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages_id });
        doc.trailer.set("Root", cat_id);
        doc.save(&pdf_path).expect("save pdf");
    }

    let wav_path = work_dir.join("clip.wav");
    {
        // 1s mono 8000Hz 16-bit PCM WAV (16000 bytes PCM)
        let pcm = vec![0u8; 16_000];
        let mut wav = Vec::with_capacity(44 + pcm.len());
        wav.extend_from_slice(b"RIFF");
        wav.extend_from_slice(&(36u32 + pcm.len() as u32).to_le_bytes());
        wav.extend_from_slice(b"WAVEfmt ");
        wav.extend_from_slice(&16u32.to_le_bytes());
        wav.extend_from_slice(&1u16.to_le_bytes());
        wav.extend_from_slice(&1u16.to_le_bytes());
        wav.extend_from_slice(&8000u32.to_le_bytes());
        wav.extend_from_slice(&16000u32.to_le_bytes());
        wav.extend_from_slice(&2u16.to_le_bytes());
        wav.extend_from_slice(&16u16.to_le_bytes());
        wav.extend_from_slice(b"data");
        wav.extend_from_slice(&(pcm.len() as u32).to_le_bytes());
        wav.extend_from_slice(&pcm);
        std::fs::write(&wav_path, wav).expect("write wav");
    }

    h.start_daemon();
    let mut client = h.connect();

    // 1. Comma CSV -> TSV / JSON / MD all succeed with quoted commas intact.
    for (jid, kind, expected) in [
        (101u64, WireConvertKind::DocCsvToTsv, "Jakarta, ID"),
        (102, WireConvertKind::DocCsvToJson, "\"Jakarta, ID\""),
        (103, WireConvertKind::DocCsvToMd, "| name | city | amount |"),
    ] {
        let seq = client.seq();
        assert!(matches!(
            client
                .send(Request::StartConvertJob {
                    sequence: seq,
                    job_id: jid,
                    kind,
                    input_paths: vec![csv_path.to_string_lossy().into_owned()],
                    range_arg: String::new(),
                    start_arg: String::new(),
                    end_arg: String::new(),
                    allow_remote: false,
                })
                .reply,
            Reply::ConvertJobStatus { .. }
        ));
        let done = poll_until_done(&mut client, jid);
        assert_eq!(
            done.state,
            WireConvertState::Done,
            "{kind:?} failed: {:?}",
            done.error
        );
        let body = std::fs::read_to_string(&done.output_paths[0]).expect("read converted csv");
        assert!(body.contains(expected), "{kind:?} missing {expected}");
    }

    // 2. SRT -> VTT keeps dialogue commas intact even when dialogue contains `-->`.
    let seq = client.seq();
    let _ = client.send(Request::StartConvertJob {
        sequence: seq,
        job_id: 104,
        kind: WireConvertKind::SubtitleSrtToVtt,
        input_paths: vec![srt_path.to_string_lossy().into_owned()],
        range_arg: String::new(),
        start_arg: String::new(),
        end_arg: String::new(),
        allow_remote: false,
    });
    let vtt_done = poll_until_done(&mut client, 104);
    assert_eq!(vtt_done.state, WireConvertState::Done);
    let vtt = std::fs::read_to_string(&vtt_done.output_paths[0]).expect("read vtt");
    assert!(vtt.contains("00:00:01.000 --> 00:00:02.500"));
    assert!(vtt.contains("Halo, dunia --> tes, ya"));

    // 3. SVG optimize + SVG Data URI + WAV trim + ZIP bundle.
    for (jid, kind, paths, s_arg, e_arg) in [
        (
            105u64,
            WireConvertKind::SvgOptimizeFile,
            vec![svg_path.to_string_lossy().into_owned()],
            "",
            "",
        ),
        (
            106,
            WireConvertKind::SvgFileToDataUri,
            vec![svg_path.to_string_lossy().into_owned()],
            "",
            "",
        ),
        (
            107,
            WireConvertKind::AudioTrimWav,
            vec![wav_path.to_string_lossy().into_owned()],
            "00:00",
            "00:00.500",
        ),
        (
            108,
            WireConvertKind::ArchiveCreateZip,
            vec![
                csv_path.to_string_lossy().into_owned(),
                svg_path.to_string_lossy().into_owned(),
            ],
            "",
            "",
        ),
    ] {
        let seq = client.seq();
        let _ = client.send(Request::StartConvertJob {
            sequence: seq,
            job_id: jid,
            kind,
            input_paths: paths,
            range_arg: String::new(),
            start_arg: s_arg.to_owned(),
            end_arg: e_arg.to_owned(),
            allow_remote: false,
        });
        let done = poll_until_done(&mut client, jid);
        assert_eq!(
            done.state,
            WireConvertState::Done,
            "{kind:?} failed: {:?}",
            done.error
        );
    }

    // 4. Lossless PNG AI-label & all-metadata strip keeps source file untouched and preserves IDAT pixels.
    let meta_png_path = work_dir.join("ai_sample.png");
    let mut meta_png = b"\x89PNG\r\n\x1a\n".to_vec();
    let push_chunk = |buf: &mut Vec<u8>, ctype: &[u8; 4], data: &[u8]| {
        buf.extend_from_slice(&(data.len() as u32).to_be_bytes());
        buf.extend_from_slice(ctype);
        buf.extend_from_slice(data);
        buf.extend_from_slice(&[0u8; 4]);
    };
    push_chunk(&mut meta_png, b"IHDR", &[0u8; 13]);
    push_chunk(&mut meta_png, b"caBX", b"c2pa-manifest");
    push_chunk(&mut meta_png, b"tEXt", b"parameters\0prompt: cat");
    push_chunk(&mut meta_png, b"tEXt", b"Author\0Bob");
    push_chunk(&mut meta_png, b"IDAT", b"KEEP-PIXELS");
    push_chunk(&mut meta_png, b"IEND", b"");
    std::fs::write(&meta_png_path, &meta_png).expect("write ai png");

    for (jid, kind, expect_author) in [
        (110u64, WireConvertKind::ImageStripAiLabels, true),
        (111u64, WireConvertKind::ImageStripAllMetadata, false),
    ] {
        let seq = client.seq();
        let _ = client.send(Request::StartConvertJob {
            sequence: seq,
            job_id: jid,
            kind,
            input_paths: vec![meta_png_path.to_string_lossy().into_owned()],
            range_arg: String::new(),
            start_arg: String::new(),
            end_arg: String::new(),
            allow_remote: false,
        });
        let done = poll_until_done(&mut client, jid);
        assert_eq!(
            done.state,
            WireConvertState::Done,
            "{kind:?}: {:?}",
            done.error
        );
        let out_bytes = std::fs::read(&done.output_paths[0]).expect("read stripped png");
        assert!(out_bytes.windows(11).any(|w| w == b"KEEP-PIXELS"));
        assert!(!out_bytes.windows(4).any(|w| w == b"caBX"));
        assert!(!out_bytes.windows(10).any(|w| w == b"parameters"));
        assert_eq!(out_bytes.windows(3).any(|w| w == b"Bob"), expect_author);
        assert!(done.stage.contains("watermark"));
    }
    assert_eq!(
        std::fs::read(&meta_png_path).expect("source intact"),
        meta_png
    );

    // 5. PdfCompressBalanced stages in tmp_dir, SaveConvertNextToOriginal succeeds, and traversal suffix fails.
    let seq = client.seq();
    let _ = client.send(Request::StartConvertJob {
        sequence: seq,
        job_id: 109,
        kind: WireConvertKind::PdfCompressBalanced,
        input_paths: vec![pdf_path.to_string_lossy().into_owned()],
        range_arg: String::new(),
        start_arg: String::new(),
        end_arg: String::new(),
        allow_remote: false,
    });
    let pdf_done = poll_until_done(&mut client, 109);
    assert_eq!(
        pdf_done.state,
        WireConvertState::Done,
        "pdf err: {:?}",
        pdf_done.error
    );
    assert!(
        !work_dir.join("report-compressed.pdf").exists(),
        "staged PDF compress must not write next to original before explicit Save"
    );

    // Traversal suffixes are rejected before ReplayTracker admission, so they must not consume seq.
    let unconsumed_seq = client.next_seq;
    for bad_suffix in ["../evil", "a\\b", "a/b", ""] {
        assert_eq!(
            client
                .send(Request::SaveConvertNextToOriginal {
                    sequence: unconsumed_seq,
                    job_id: 109,
                    original_path: pdf_path.to_string_lossy().into_owned(),
                    suffix: bad_suffix.to_owned(),
                })
                .reply,
            Reply::Error {
                code: WireErrorCode::InvalidInput
            },
            "expected InvalidInput for traversal suffix {bad_suffix:?}"
        );
    }

    let seq = client.seq();
    let Reply::ConvertSaved { saved_path, .. } = client
        .send(Request::SaveConvertNextToOriginal {
            sequence: seq,
            job_id: 109,
            original_path: pdf_path.to_string_lossy().into_owned(),
            suffix: "compact".to_owned(),
        })
        .reply
    else {
        panic!("expected ConvertSaved for staged PDF compress");
    };
    assert!(Path::new(&saved_path).exists());

    // 5. CancelConvertJob rejects unknown IDs (NotFound) and preserves Done status.
    let seq = client.seq();
    assert_eq!(
        client
            .send(Request::CancelConvertJob {
                sequence: seq,
                job_id: 999_999,
            })
            .reply,
        Reply::Error {
            code: WireErrorCode::NotFound
        }
    );
    let seq = client.seq();
    let Reply::ConvertJobStatus { status } = client
        .send(Request::CancelConvertJob {
            sequence: seq,
            job_id: 109,
        })
        .reply
    else {
        panic!("expected ConvertJobStatus for finished job cancel");
    };
    assert_eq!(status.state, WireConvertState::Done);

    drop(client);
    h.stop_daemon();
}

#[test]
fn e2e_backup_restore_media_and_ocr_addon_guards() {
    let mut h = E2eHarness::new("backup_media_ocr");
    let dib = build_dib_32bpp(4, 4, &[0x22u8, 0x44, 0x88, 0xff].repeat(16));
    let backup_path = h.db_path.parent().expect("db parent").join("full.clipvaz");
    let corrupt_path = h
        .db_path
        .parent()
        .expect("db parent")
        .join("corrupt.clipvaz");
    std::fs::write(&corrupt_path, b"not-a-valid-backup-archive").expect("write corrupt");

    h.start_daemon();
    let mut client = h.connect();
    let id_text = h.seed_clip("Backup important note", "notepad.exe", 50_000);
    let (id_img, blob_path) = seed_image_clip(&h.db_path, &dib, 4, 4, "mspaint.exe", 51_000, false);
    assert!(blob_path.exists());

    // 1. Export portable backup containing both DB rows and media blob.
    let pass = "Str0ng-Clipvaz-Backup!".to_owned();
    let seq = client.seq();
    let Reply::BackupOk { bytes, .. } = client
        .send(Request::ExportEncryptedBackup {
            sequence: seq,
            output_path: backup_path.to_string_lossy().into_owned(),
            passphrase: pass.clone(),
        })
        .reply
    else {
        panic!("expected BackupOk on export");
    };
    assert!(bytes > 0 && backup_path.exists());

    // 2. Delete both clips & remove media blob from disk so restore must bring both back.
    let seq = client.seq();
    assert!(matches!(
        client
            .send(Request::DeleteClip {
                sequence: seq,
                clip_id: id_text,
            })
            .reply,
        Reply::MutationOk { .. }
    ));
    let seq = client.seq();
    assert!(matches!(
        client
            .send(Request::DeleteClip {
                sequence: seq,
                clip_id: id_img,
            })
            .reply,
        Reply::MutationOk { .. }
    ));
    let _ = std::fs::remove_file(&blob_path);
    assert!(!blob_path.exists());

    // 3. Wrong passphrase -> PermissionDenied, DB unchanged, no leftover staging dirs/files.
    let seq = client.seq();
    assert_eq!(
        client
            .send(Request::ImportEncryptedBackup {
                sequence: seq,
                input_path: backup_path.to_string_lossy().into_owned(),
                passphrase: "Wrong-Passphrase-123!".to_owned(),
            })
            .reply,
        Reply::Error {
            code: WireErrorCode::PermissionDenied
        }
    );
    assert!(!h.db_path.with_extension("restore.tmp").exists());
    assert!(!h.db_path.with_extension("media.restore.tmp").exists());

    // 4. Corrupt backup -> InvalidInput, live DB still healthy.
    let seq = client.seq();
    assert_eq!(
        client
            .send(Request::ImportEncryptedBackup {
                sequence: seq,
                input_path: corrupt_path.to_string_lossy().into_owned(),
                passphrase: pass.clone(),
            })
            .reply,
        Reply::Error {
            code: WireErrorCode::InvalidInput
        }
    );

    // 5. Valid restore recovers both text clip and media blob on disk.
    let seq = client.seq();
    assert!(matches!(
        client
            .send(Request::ImportEncryptedBackup {
                sequence: seq,
                input_path: backup_path.to_string_lossy().into_owned(),
                passphrase: pass,
            })
            .reply,
        Reply::BackupOk { .. }
    ));
    let Reply::ClipsPage { items } = client.send(Request::ListClips { limit: 20 }).reply else {
        panic!("expected ClipsPage after restore");
    };
    assert!(
        items.iter().any(|i| i.preview.contains("Backup important")),
        "text clip must be restored"
    );
    assert!(
        items.iter().any(|i| i.kind == WireClipKind::Image),
        "image clip must be restored"
    );
    assert!(
        blob_path.exists(),
        "media blob must be restored alongside DB"
    );
    assert!(!h.db_path.with_extension("restore.tmp").exists());
    assert!(!h.db_path.with_extension("media.restore.tmp").exists());

    // 6. RemoveOcrAddon when idle/cancelled succeeds cleanly without panic.
    let seq = client.seq();
    assert!(matches!(
        client.send(Request::RemoveOcrAddon { sequence: seq }).reply,
        Reply::OcrSettings { .. }
    ));

    drop(client);
    h.stop_daemon();
}

#[test]
fn e2e_ffmpeg_addon_lifecycle_and_replay_guard_over_named_pipe() {
    let mut h = E2eHarness::new("ffmpeg_addon_lifecycle");
    let addon_dir = h
        .db_path
        .parent()
        .expect("db parent dir")
        .join("ffmpeg-addon-isolated");
    std::fs::create_dir_all(&addon_dir).unwrap();
    let fake_exe = addon_dir.join("ffmpeg.exe");
    std::fs::write(&fake_exe, b"MZfake-ffmpeg").unwrap();

    // Start daemon with isolated CLIPVAZ_FFMPEG_ADDON_DIR so we never touch %LOCALAPPDATA%.
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_clipvaz-daemon"));
    cmd.arg("--db")
        .arg(&h.db_path)
        .arg("--instance")
        .arg(&h.instance_key)
        .arg("--no-tray")
        .env("CLIPVAZ_FFMPEG_ADDON_DIR", &addon_dir)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    h.daemon = Some(cmd.spawn().expect("spawn clipvaz-daemon"));
    let mut client = PipeClient::connect_with_child(&h.instance_key, h.daemon.as_mut());
    assert_eq!(client.send(Request::Ping).reply, Reply::Pong);

    // 1. Poll starts Idle.
    let Reply::AddonInstallStatus { status } = client.send(Request::PollFfmpegAddonInstall).reply
    else {
        panic!("expected AddonInstallStatus");
    };
    assert_eq!(status.preset, "ffmpeg_tier3");
    assert_eq!(status.phase, clipvaz_protocol::AddonInstallPhase::Idle);

    // 2. Probe sees managed fake ffmpeg.exe.
    let Reply::FfmpegAvailability {
        available,
        managed_installed,
        disk_bytes,
    } = client.send(Request::ProbeFfmpegTier3).reply
    else {
        panic!("expected FfmpegAvailability");
    };
    assert!(available);
    assert!(managed_installed);
    assert!(disk_bytes > 0);

    // 3. Install when already present completes immediately without network access.
    let Reply::AddonInstallStatus { status } = client.send(Request::InstallFfmpegAddon).reply
    else {
        panic!("expected AddonInstallStatus");
    };
    assert_eq!(status.phase, clipvaz_protocol::AddonInstallPhase::Completed);

    // 4. Cancel is idempotent and never errors.
    assert!(matches!(
        client.send(Request::CancelFfmpegAddonInstall).reply,
        Reply::AddonInstallStatus { .. }
    ));

    // 5. RemoveFfmpegAddon rejects sequence 0 and deduplicates replay.
    assert_eq!(
        client
            .send(Request::RemoveFfmpegAddon { sequence: 0 })
            .reply,
        Reply::Error {
            code: WireErrorCode::Conflict
        }
    );
    let seq = client.seq();
    let Reply::FfmpegAvailability {
        managed_installed,
        disk_bytes,
        ..
    } = client
        .send(Request::RemoveFfmpegAddon { sequence: seq })
        .reply
    else {
        panic!("expected FfmpegAvailability after remove");
    };
    assert!(!managed_installed);
    assert_eq!(disk_bytes, 0);
    assert!(!fake_exe.exists());

    // Replay with the same sequence returns cached status cleanly.
    assert!(matches!(
        client
            .send(Request::RemoveFfmpegAddon { sequence: seq })
            .reply,
        Reply::FfmpegAvailability {
            managed_installed: false,
            ..
        }
    ));

    drop(client);
    h.stop_daemon();
}

#[test]
fn e2e_quit_daemon_exits_gracefully_with_no_tray() {
    let mut h = E2eHarness::new("quit_daemon");
    h.start_daemon();
    let mut client = h.connect();

    // Reject sequence 0 through standard mutation admission.
    assert_eq!(
        client.send(Request::QuitDaemon { sequence: 0 }).reply,
        Reply::Error {
            code: WireErrorCode::Conflict
        }
    );

    let seq = client.seq();
    let reply = client.send(Request::QuitDaemon { sequence: seq }).reply;
    assert!(matches!(reply, Reply::MutationOk { .. }), "got {reply:?}");
    drop(client);

    let mut child = h.daemon.take().expect("daemon child running");
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    loop {
        if let Some(status) = child.try_wait().expect("poll daemon exit") {
            assert!(status.success(), "daemon must exit 0 on QuitDaemon");
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "daemon did not exit gracefully after QuitDaemon"
        );
        std::thread::sleep(Duration::from_millis(25));
    }
}

#[test]
fn e2e_quicklook_patterns_utf16_truncation_encrypted_zip_and_ttc_over_named_pipe() {
    let mut h = E2eHarness::new("ql-patterns");
    h.start_daemon();
    h.stop_daemon();
    let dir = h.db_path.parent().expect("parent").join("ql_files");
    std::fs::create_dir_all(&dir).expect("mkdir ql_files");

    // 1. UTF-16 LE BOM text file (previously rejected by buf.contains(&0)).
    let utf16_path = dir.join("unicode_log.txt");
    let mut utf16_bytes = vec![0xFFu8, 0xFEu8];
    for u in "Clipvaz UTF-16 OK\r\nLine two".encode_utf16() {
        utf16_bytes.extend_from_slice(&u.to_le_bytes());
    }
    std::fs::write(&utf16_path, &utf16_bytes).expect("write utf16");

    // 2. Oversized UTF-8 text file (> 8 KiB) reports "(0 ~ 8 KB)" truncation suffix.
    let big_txt_path = dir.join("large_notes.txt");
    let big_content = "alpha line\n".repeat(1_200);
    std::fs::write(&big_txt_path, big_content.as_bytes()).expect("write big txt");

    // 3. Minimal ZIP with GP bit flag 0 (encrypted) set in Central Directory.
    let enc_zip_path = dir.join("locked.zip");
    {
        const CD_SIG: u32 = 0x0201_4b50;
        const EOCD_SIG: u32 = 0x0605_4b50;
        let name = b"vault.txt";
        let mut out = Vec::new();
        out.extend_from_slice(&0x0403_4b50u32.to_le_bytes());
        out.extend_from_slice(&[0u8; 22]);
        out.extend_from_slice(&(name.len() as u16).to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(name);
        let cd_off = out.len() as u32;
        let mut cd = Vec::new();
        cd.extend_from_slice(&CD_SIG.to_le_bytes());
        cd.extend_from_slice(&[0u8; 4]);
        cd.extend_from_slice(&0x0001u16.to_le_bytes()); // GP flag bit 0 = encrypted
        cd.extend_from_slice(&[0u8; 10]);
        cd.extend_from_slice(&64u32.to_le_bytes());
        cd.extend_from_slice(&128u32.to_le_bytes());
        cd.extend_from_slice(&(name.len() as u16).to_le_bytes());
        cd.extend_from_slice(&0u16.to_le_bytes());
        cd.extend_from_slice(&0u16.to_le_bytes());
        cd.extend_from_slice(&[0u8; 8]);
        cd.extend_from_slice(&0u32.to_le_bytes());
        cd.extend_from_slice(name);
        let cd_size = cd.len() as u32;
        out.extend_from_slice(&cd);
        out.extend_from_slice(&EOCD_SIG.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&1u16.to_le_bytes());
        out.extend_from_slice(&1u16.to_le_bytes());
        out.extend_from_slice(&cd_size.to_le_bytes());
        out.extend_from_slice(&cd_off.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        std::fs::write(&enc_zip_path, &out).expect("write encrypted zip");
    }

    // 4. Minimal TrueType Collection (.ttc) wrapping one SFNT font with family "Clipvaz TTC".
    let ttc_path = dir.join("collection.ttc");
    {
        let fam_utf16: Vec<u8> = "Clipvaz TTC"
            .encode_utf16()
            .flat_map(u16::to_be_bytes)
            .collect();
        let mut name_tbl = Vec::new();
        name_tbl.extend_from_slice(&0u16.to_be_bytes());
        name_tbl.extend_from_slice(&1u16.to_be_bytes());
        name_tbl.extend_from_slice(&18u16.to_be_bytes());
        name_tbl.extend_from_slice(&3u16.to_be_bytes());
        name_tbl.extend_from_slice(&1u16.to_be_bytes());
        name_tbl.extend_from_slice(&0x0409u16.to_be_bytes());
        name_tbl.extend_from_slice(&1u16.to_be_bytes());
        name_tbl.extend_from_slice(&(fam_utf16.len() as u16).to_be_bytes());
        name_tbl.extend_from_slice(&0u16.to_be_bytes());
        name_tbl.extend_from_slice(&fam_utf16);

        let mut ttc = Vec::new();
        ttc.extend_from_slice(b"ttcf");
        ttc.extend_from_slice(&0x0001_0000u32.to_be_bytes());
        ttc.extend_from_slice(&1u32.to_be_bytes());
        ttc.extend_from_slice(&16u32.to_be_bytes());
        // SFNT at offset 16 (name table starts at 16 + 12 + 16 = 44)
        ttc.extend_from_slice(&0x0001_0000u32.to_be_bytes());
        ttc.extend_from_slice(&1u16.to_be_bytes());
        ttc.extend_from_slice(&[0u8; 6]);
        ttc.extend_from_slice(b"name");
        ttc.extend_from_slice(&0u32.to_be_bytes());
        ttc.extend_from_slice(&44u32.to_be_bytes());
        ttc.extend_from_slice(&(name_tbl.len() as u32).to_be_bytes());
        ttc.extend_from_slice(&name_tbl);
        std::fs::write(&ttc_path, &ttc).expect("write ttc");
    }

    {
        let conn = rusqlite::Connection::open(&h.db_path).expect("open db");
        for (idx, p) in [&utf16_path, &big_txt_path, &enc_zip_path, &ttc_path]
            .iter()
            .enumerate()
        {
            let s = p.to_string_lossy().into_owned();
            let preview = p.file_name().unwrap().to_string_lossy().into_owned();
            let hash = blake3::hash(s.as_bytes());
            let ts = 1_700_000_010_000i64 + idx as i64;
            conn.execute(
                "INSERT INTO clips(kind, content_hash, preview, pinned, use_count, latest_ms, last_counted_ms, created_ms, is_sensitive)
                 VALUES('file_list', ?1, ?2, 0, 1, ?3, ?3, ?3, 0)",
                rusqlite::params![hash.as_bytes().as_slice(), preview, ts],
            )
            .expect("insert file clip");
            let cid = conn.last_insert_rowid();
            conn.execute(
                "INSERT INTO clip_bodies(clip_id, body, html_body) VALUES(?1, ?2, NULL)",
                rusqlite::params![cid, s],
            )
            .expect("insert file body");
        }
    }

    h.start_daemon();
    let mut client = PipeClient::connect_with_retry(&h.instance_key);

    let Reply::ClipsPage { items } = client.send(Request::ListClips { limit: 10 }).reply else {
        panic!("expected ClipsPage");
    };
    let id_utf16 = items
        .iter()
        .find(|i| i.preview == "unicode_log.txt")
        .unwrap()
        .id;
    let id_big = items
        .iter()
        .find(|i| i.preview == "large_notes.txt")
        .unwrap()
        .id;
    let id_zip = items.iter().find(|i| i.preview == "locked.zip").unwrap().id;
    let id_ttc = items
        .iter()
        .find(|i| i.preview == "collection.ttc")
        .unwrap()
        .id;

    let Reply::FilePreview { snippet, .. } = client
        .send(Request::GetFilePreview { clip_id: id_utf16 })
        .reply
    else {
        panic!("expected FilePreview for UTF-16 file");
    };
    assert!(
        snippet.unwrap_or_default().contains("Clipvaz UTF-16 OK"),
        "UTF-16 LE BOM text file must preview decoded text"
    );

    let Reply::FilePreview { summary, .. } = client
        .send(Request::GetFilePreview { clip_id: id_big })
        .reply
    else {
        panic!("expected FilePreview for large UTF-8 file");
    };
    assert!(
        summary.contains("(0 ~ 8 KB)"),
        "large text preview must show truncation range, got: {summary}"
    );

    let Reply::FilePreview { snippet, .. } = client
        .send(Request::GetFilePreview { clip_id: id_zip })
        .reply
    else {
        panic!("expected FilePreview for encrypted zip");
    };
    let ztext = snippet.unwrap_or_default();
    assert!(ztext.contains("*encrypted"), "got: {ztext}");
    assert!(ztext.contains("vault.txt*"), "got: {ztext}");

    let Reply::FilePreview { summary, .. } = client
        .send(Request::GetFilePreview { clip_id: id_ttc })
        .reply
    else {
        panic!("expected FilePreview for collection.ttc");
    };
    assert!(
        summary.contains("Font File · Clipvaz TTC"),
        "TTC font preview must extract family name, got: {summary}"
    );

    drop(client);
    h.stop_daemon();
}

#[test]
fn e2e_hotkey_probe_over_named_pipe() {
    let mut h = E2eHarness::new("hotkey-probe");
    h.start_daemon();
    let mut client = PipeClient::connect_with_retry(&h.instance_key);
    let Reply::HotkeyConflicts { conflicted_presets } =
        client.send(Request::ProbeHotkeyConflicts).reply
    else {
        panic!("expected Reply::HotkeyConflicts");
    };
    const VALID: [&str; 5] = [
        "ctrl_shift_v",
        "alt_v",
        "ctrl_alt_v",
        "win_shift_v",
        "win_v",
    ];
    for p in &conflicted_presets {
        assert!(
            VALID.contains(&p.as_str()),
            "unexpected preset returned by probe: {p}"
        );
    }
    drop(client);
    h.stop_daemon();
}

#[test]
fn e2e_multi_file_stepping_and_reg_preview_over_named_pipe() {
    let mut h = E2eHarness::new("multi-file-step");
    h.start_daemon();
    h.stop_daemon();
    let dir = h.db_path.parent().expect("parent").join("step_files");
    std::fs::create_dir_all(&dir).expect("mkdir step_files");
    let f1 = dir.join("alpha.txt");
    let f2 = dir.join("settings.reg");
    std::fs::write(&f1, "First file contents").expect("write alpha");
    let mut reg_utf16 = vec![0xFFu8, 0xFEu8];
    for u in "Windows Registry Editor Version 5.00\r\n[HKEY_CURRENT_USER\\Software\\Demo]\r\n\"Flag\"=dword:00000001\r\n"
        .encode_utf16()
    {
        reg_utf16.extend_from_slice(&u.to_le_bytes());
    }
    std::fs::write(&f2, &reg_utf16).expect("write reg");

    let joined = format!("{}\n{}", f1.to_string_lossy(), f2.to_string_lossy());
    let cid = {
        let conn = rusqlite::Connection::open(&h.db_path).expect("open db");
        let hash = blake3::hash(joined.as_bytes());
        let ts = 1_700_000_050_000i64;
        conn.execute(
            "INSERT INTO clips(kind, content_hash, preview, pinned, use_count, latest_ms, last_counted_ms, created_ms, is_sensitive)
             VALUES('file_list', ?1, 'alpha.txt (+1 more)', 0, 1, ?2, ?2, ?2, 0)",
            rusqlite::params![hash.as_bytes().as_slice(), ts],
        )
        .expect("insert multi-file clip");
        let id = conn.last_insert_rowid() as u64;
        conn.execute(
            "INSERT INTO clip_bodies(clip_id, body, html_body) VALUES(?1, ?2, NULL)",
            rusqlite::params![id as i64, joined],
        )
        .expect("insert body");
        id
    };

    h.start_daemon();
    let mut client = PipeClient::connect_with_retry(&h.instance_key);
    let Reply::FilePreview {
        summary: s0,
        snippet: sn0,
        file_count: fc0,
        ..
    } = client
        .send(Request::GetFilePreviewAt {
            clip_id: cid,
            file_index: 0,
        })
        .reply
    else {
        panic!("expected FilePreview at index 0");
    };
    assert_eq!(fc0, 2);
    assert!(s0.contains("(1/2)"), "got {s0}");
    assert!(sn0.unwrap_or_default().contains("First file contents"));

    let Reply::FilePreview {
        summary: s1,
        snippet: sn1,
        file_count: fc1,
        ..
    } = client
        .send(Request::GetFilePreviewAt {
            clip_id: cid,
            file_index: 1,
        })
        .reply
    else {
        panic!("expected FilePreview at index 1");
    };
    assert_eq!(fc1, 2);
    assert!(s1.contains("Registry File"), "got {s1}");
    assert!(s1.contains("(2/2)"), "got {s1}");
    assert!(
        sn1.unwrap_or_default()
            .contains("HKEY_CURRENT_USER\\Software\\Demo")
    );

    // Out-of-bounds index clamps safely to the last file (no panic or error).
    let Reply::FilePreview {
        summary: s_oob,
        file_count: fc_oob,
        ..
    } = client
        .send(Request::GetFilePreviewAt {
            clip_id: cid,
            file_index: 99,
        })
        .reply
    else {
        panic!("expected clamped FilePreview");
    };
    assert_eq!(fc_oob, 2);
    assert!(s_oob.contains("(2/2)"), "got {s_oob}");

    drop(client);
    h.stop_daemon();

    // Negative cases: sensitive FileList denied & literal "(+2 more)" filename reports file_count == 1.
    let (sens_id, deceptive_id) = {
        let dir = h.db_path.parent().expect("parent").join("mf_neg");
        std::fs::create_dir_all(&dir).expect("mkdir mf_neg");
        let f_dec = dir.join("notes (+2 more).txt");
        std::fs::write(&f_dec, "Only one file").expect("write dec");
        let conn = rusqlite::Connection::open(&h.db_path).expect("open db");
        let sid: i64 = conn
            .query_row("SELECT COALESCE(MAX(id), 0) + 1 FROM clips", [], |r| {
                r.get(0)
            })
            .expect("next id");
        let sens_hash = blake3::hash(b"mf-sens");
        conn.execute(
            "INSERT INTO clips(id, kind, content_hash, preview, pinned, use_count, latest_ms, last_counted_ms, created_ms, is_sensitive) \
             VALUES(?1, 'file_list', ?2, 'secret.env', 0, 1, 1700000002, 1700000002, 1700000002, 1)",
            rusqlite::params![sid, sens_hash.as_bytes().as_slice()],
        )
        .expect("insert sens clip");
        conn.execute(
            "INSERT INTO clip_bodies(clip_id, body, html_body) VALUES(?1, ?2, NULL)",
            rusqlite::params![sid, f_dec.to_string_lossy().as_ref()],
        )
        .expect("insert sens body");
        conn.execute(
            "INSERT INTO clip_occurrences(clip_id, source_app, captured_ms) VALUES(?1, 'explorer.exe', 1700000002)",
            rusqlite::params![sid],
        )
        .expect("insert sens occurrence");

        let did = sid + 1;
        let dec_hash = blake3::hash(b"mf-dec");
        conn.execute(
            "INSERT INTO clips(id, kind, content_hash, preview, pinned, use_count, latest_ms, last_counted_ms, created_ms, is_sensitive) \
             VALUES(?1, 'file_list', ?2, 'notes (+2 more).txt', 0, 1, 1700000003, 1700000003, 1700000003, 0)",
            rusqlite::params![did, dec_hash.as_bytes().as_slice()],
        )
        .expect("insert dec clip");
        conn.execute(
            "INSERT INTO clip_bodies(clip_id, body, html_body) VALUES(?1, ?2, NULL)",
            rusqlite::params![did, f_dec.to_string_lossy().as_ref()],
        )
        .expect("insert dec body");
        conn.execute(
            "INSERT INTO clip_occurrences(clip_id, source_app, captured_ms) VALUES(?1, 'explorer.exe', 1700000003)",
            rusqlite::params![did],
        )
        .expect("insert dec occurrence");
        (sid as u64, did as u64)
    };
    h.start_daemon();
    let mut client = PipeClient::connect_with_retry(&h.instance_key);
    assert!(matches!(
        client
            .send(Request::GetFilePreviewAt {
                clip_id: sens_id,
                file_index: 0,
            })
            .reply,
        Reply::Error {
            code: WireErrorCode::PermissionDenied
        }
    ));
    let Reply::FilePreview {
        summary: sd,
        file_count: fcd,
        ..
    } = client
        .send(Request::GetFilePreview {
            clip_id: deceptive_id,
        })
        .reply
    else {
        panic!("expected FilePreview for single deceptive filename");
    };
    assert_eq!(fcd, 1, "summary={sd}");

    drop(client);
    h.stop_daemon();
}

#[test]
fn e2e_quicklook_wave2_pe_zip_url_cert_and_psv_over_named_pipe() {
    let mut h = E2eHarness::new("ql-wave2");
    h.start_daemon();
    h.stop_daemon();
    let dir = h.db_path.parent().expect("parent").join("ql_w2");
    std::fs::create_dir_all(&dir).expect("mkdir ql_w2");

    // 1. Minimal synthetic PE32+ (x64 GUI, Signed=No)
    let exe_path = dir.join("sample.exe");
    {
        let mut pe = vec![0u8; 512];
        pe[0..2].copy_from_slice(b"MZ");
        pe[0x3C..0x40].copy_from_slice(&0x80u32.to_le_bytes());
        pe[0x80..0x84].copy_from_slice(b"PE\0\0");
        pe[0x84..0x86].copy_from_slice(&0x8664u16.to_le_bytes()); // x64
        pe[0x88..0x8C].copy_from_slice(&1_735_689_600u32.to_le_bytes()); // 2025-01-01
        pe[0x94..0x96].copy_from_slice(&240u16.to_le_bytes()); // SizeOfOptionalHeader
        let opt = 0x98;
        pe[opt..opt + 2].copy_from_slice(&0x020Bu16.to_le_bytes()); // PE32+
        pe[opt + 68..opt + 70].copy_from_slice(&2u16.to_le_bytes()); // GUI
        std::fs::write(&exe_path, &pe).expect("write exe");
    }

    // 2. .url safe HTTPS shortcut vs unsafe javascript: shortcut
    let safe_url_path = dir.join("docs.url");
    std::fs::write(
        &safe_url_path,
        "[InternetShortcut]\r\nURL=https://example.com/guide\r\n",
    )
    .expect("write safe url");
    let bad_url_path = dir.join("evil.url");
    std::fs::write(
        &bad_url_path,
        "[InternetShortcut]\r\nURL=javascript:alert(1)\r\n",
    )
    .expect("write bad url");

    // 3. .jar ZIP container with MS-DOS modified date
    let jar_path = dir.join("lib.jar");
    {
        let name = b"META-INF/MANIFEST.MF";
        let mut out = Vec::new();
        out.extend_from_slice(&0x0403_4b50u32.to_le_bytes());
        out.extend_from_slice(&[0u8; 22]);
        out.extend_from_slice(&(name.len() as u16).to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(name);
        let cd_off = out.len() as u32;
        let dos_date: u16 = ((2026 - 1980) << 9) | (12 << 5) | 29;
        let dos_time: u16 = (8 << 11) | (15 << 5);
        let mut cd = Vec::new();
        cd.extend_from_slice(&0x0201_4b50u32.to_le_bytes());
        cd.extend_from_slice(&[0u8; 8]);
        cd.extend_from_slice(&dos_time.to_le_bytes());
        cd.extend_from_slice(&dos_date.to_le_bytes());
        cd.extend_from_slice(&[0u8; 4]);
        cd.extend_from_slice(&10u32.to_le_bytes());
        cd.extend_from_slice(&20u32.to_le_bytes());
        cd.extend_from_slice(&(name.len() as u16).to_le_bytes());
        cd.extend_from_slice(&0u16.to_le_bytes());
        cd.extend_from_slice(&0u16.to_le_bytes());
        cd.extend_from_slice(&[0u8; 8]);
        cd.extend_from_slice(&0u32.to_le_bytes());
        cd.extend_from_slice(name);
        let cd_size = cd.len() as u32;
        out.extend_from_slice(&cd);
        out.extend_from_slice(&0x0605_4b50u32.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&1u16.to_le_bytes());
        out.extend_from_slice(&1u16.to_le_bytes());
        out.extend_from_slice(&cd_size.to_le_bytes());
        out.extend_from_slice(&cd_off.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        std::fs::write(&jar_path, &out).expect("write jar");
    }

    // 4. .psv pipe-delimited file & sensitive .pem must remain blocked
    let psv_path = dir.join("users.psv");
    std::fs::write(&psv_path, "id|name\n1|alice\n2|bob\n").expect("write psv");
    let pem_path = dir.join("secret.pem");
    std::fs::write(
        &pem_path,
        "-----BEGIN PRIVATE KEY-----\nSECRET\n-----END PRIVATE KEY-----",
    )
    .expect("write pem");
    let crt_key_path = dir.join("leak.crt");
    std::fs::write(
        &crt_key_path,
        "-----BEGIN RSA PRIVATE KEY-----\nSECRET\n-----END RSA PRIVATE KEY-----",
    )
    .expect("write leak crt");
    let utf16_url_path = dir.join("utf16.url");
    {
        let txt = "[InternetShortcut]\r\nURL=https://example.org/u16\r\n";
        let mut bytes = vec![0xFFu8, 0xFEu8];
        for u in txt.encode_utf16() {
            bytes.extend_from_slice(&u.to_le_bytes());
        }
        std::fs::write(&utf16_url_path, &bytes).expect("write utf16 url");
    }

    {
        let conn = rusqlite::Connection::open(&h.db_path).expect("open db");
        for (idx, p) in [
            &exe_path,
            &safe_url_path,
            &bad_url_path,
            &jar_path,
            &psv_path,
            &pem_path,
            &crt_key_path,
            &utf16_url_path,
        ]
        .iter()
        .enumerate()
        {
            let s = p.to_string_lossy().into_owned();
            let preview = p.file_name().unwrap().to_string_lossy().into_owned();
            let hash = blake3::hash(s.as_bytes());
            let ts = 1_700_000_020_000i64 + idx as i64;
            conn.execute(
                "INSERT INTO clips(kind, content_hash, preview, pinned, use_count, latest_ms, last_counted_ms, created_ms, is_sensitive)
                 VALUES('file_list', ?1, ?2, 0, 1, ?3, ?3, ?3, 0)",
                rusqlite::params![hash.as_bytes().as_slice(), preview, ts],
            )
            .expect("insert file clip");
            let cid = conn.last_insert_rowid();
            conn.execute(
                "INSERT INTO clip_bodies(clip_id, body, html_body) VALUES(?1, ?2, NULL)",
                rusqlite::params![cid, s],
            )
            .expect("insert file body");
        }
    }

    h.start_daemon();
    let mut client = PipeClient::connect_with_retry(&h.instance_key);
    let Reply::ClipsPage { items } = client.send(Request::ListClips { limit: 10 }).reply else {
        panic!("expected ClipsPage");
    };
    let find_id = |name: &str| items.iter().find(|i| i.preview == name).unwrap().id;

    let Reply::FilePreview { snippet, .. } = client
        .send(Request::GetFilePreview {
            clip_id: find_id("sample.exe"),
        })
        .reply
    else {
        panic!("expected exe FilePreview");
    };
    let pe_text = snippet.unwrap_or_default();
    assert!(pe_text.contains("Arch: x64"), "got: {pe_text}");
    assert!(pe_text.contains("Subsystem: GUI"), "got: {pe_text}");
    assert!(pe_text.contains("Built: 2025-01-01"), "got: {pe_text}");

    let Reply::FilePreview { snippet, .. } = client
        .send(Request::GetFilePreview {
            clip_id: find_id("docs.url"),
        })
        .reply
    else {
        panic!("expected safe url FilePreview");
    };
    assert_eq!(snippet.as_deref(), Some("https://example.com/guide"));

    let Reply::FilePreview { snippet, .. } = client
        .send(Request::GetFilePreview {
            clip_id: find_id("evil.url"),
        })
        .reply
    else {
        panic!("expected unsafe url FilePreview");
    };
    assert!(
        snippet
            .unwrap_or_default()
            .contains("Unsafe shortcut target")
    );

    let Reply::FilePreview { snippet, .. } = client
        .send(Request::GetFilePreview {
            clip_id: find_id("lib.jar"),
        })
        .reply
    else {
        panic!("expected jar FilePreview");
    };
    let jar_text = snippet.unwrap_or_default();
    assert!(jar_text.contains("META-INF/MANIFEST.MF"), "got: {jar_text}");
    assert!(jar_text.contains("2026-12-29 08:15"), "got: {jar_text}");

    let Reply::FilePreview {
        summary, snippet, ..
    } = client
        .send(Request::GetFilePreview {
            clip_id: find_id("users.psv"),
        })
        .reply
    else {
        panic!("expected psv FilePreview");
    };
    assert!(summary.contains("PSV File"), "got: {summary}");
    assert!(snippet.unwrap_or_default().contains("1|alice"));

    let Reply::FilePreview {
        summary, snippet, ..
    } = client
        .send(Request::GetFilePreview {
            clip_id: find_id("secret.pem"),
        })
        .reply
    else {
        panic!("expected pem blocked FilePreview");
    };
    assert!(summary.contains("Sensitive File"), "got: {summary}");
    assert!(snippet.unwrap_or_default().contains("hidden for security"));

    // `.crt` containing RSA PRIVATE KEY must never leak raw key bytes.
    let Reply::FilePreview { snippet, .. } = client
        .send(Request::GetFilePreview {
            clip_id: find_id("leak.crt"),
        })
        .reply
    else {
        panic!("expected leak.crt FilePreview");
    };
    let leak_snip = snippet.unwrap_or_default();
    assert!(!leak_snip.contains("SECRET"), "leaked key: {leak_snip}");

    // UTF-16 LE `.url` shortcut resolves cleanly to safe HTTPS target.
    let Reply::FilePreview { snippet, .. } = client
        .send(Request::GetFilePreview {
            clip_id: find_id("utf16.url"),
        })
        .reply
    else {
        panic!("expected utf16.url FilePreview");
    };
    assert_eq!(snippet.as_deref(), Some("https://example.org/u16"));

    drop(client);
    h.stop_daemon();
}

#[test]
fn e2e_update_settings_and_fail_closed_apply() {
    let mut h = E2eHarness::new("update_settings");
    h.start_daemon();
    let mut client = h.connect();

    // 1. Default state is opt-in (auto_check_enabled = false) and Idle.
    let Reply::UpdateStatus { status: init } = client.send(Request::GetUpdateStatus).reply else {
        panic!("expected UpdateStatus");
    };
    assert_eq!(init.phase, clipvaz_protocol::UpdatePhase::Idle);
    assert!(!init.auto_check_enabled);
    assert_eq!(init.current_version, env!("CARGO_PKG_VERSION"));
    assert_eq!(init.last_check_ms, 0);

    // 2. Zero sequence is rejected with Conflict by admission tracker.
    let Reply::Error { code } = client
        .send(Request::SetAutoUpdateEnabled {
            sequence: 0,
            enabled: true,
        })
        .reply
    else {
        panic!("expected Error for zero sequence");
    };
    assert_eq!(code, WireErrorCode::Conflict);

    // 3. Valid mutation persists, replays idempotently, and rejects conflicting reuse.
    let Reply::UpdateStatus { status: enabled } = client
        .send(Request::SetAutoUpdateEnabled {
            sequence: 1,
            enabled: true,
        })
        .reply
    else {
        panic!("expected UpdateStatus after enabling auto-update");
    };
    assert!(enabled.auto_check_enabled);

    let Reply::UpdateStatus { status: replay } = client
        .send(Request::SetAutoUpdateEnabled {
            sequence: 1,
            enabled: true,
        })
        .reply
    else {
        panic!("expected idempotent replay UpdateStatus");
    };
    assert!(replay.auto_check_enabled);

    let Reply::Error { code } = client
        .send(Request::SetAutoUpdateEnabled {
            sequence: 1,
            enabled: false,
        })
        .reply
    else {
        panic!("expected Conflict on mismatched sequence reuse");
    };
    assert_eq!(code, WireErrorCode::Conflict);

    // 4. CancelUpdate is safe when idle.
    let Reply::UpdateStatus { status: cancelled } = client.send(Request::CancelUpdate).reply else {
        panic!("expected UpdateStatus from CancelUpdate");
    };
    assert!(cancelled.auto_check_enabled);

    // 5. ApplyStagedUpdate fails closed when nothing is staged (daemon stays alive).
    let Reply::Error { code } = client
        .send(Request::ApplyStagedUpdate {
            sequence: 2,
            ui_pid: Some(std::process::id()),
        })
        .reply
    else {
        panic!("expected Conflict when applying without staged update");
    };
    assert_eq!(code, WireErrorCode::Conflict);

    // 5b. ClearTempCache succeeds and triggers stale update staging cleanup cleanly.
    let Reply::PruneOk { .. } = client.send(Request::ClearTempCache { sequence: 3 }).reply else {
        panic!("expected PruneOk from ClearTempCache");
    };

    // 6. Auto-check preference survives daemon restart on the same DB.
    drop(client);
    h.stop_daemon();
    h.start_daemon();
    let mut client2 = h.connect();
    let Reply::UpdateStatus { status: persisted } = client2.send(Request::GetUpdateStatus).reply
    else {
        panic!("expected persisted UpdateStatus after restart");
    };
    assert!(persisted.auto_check_enabled);

    drop(client2);
    h.stop_daemon();
}

#[test]
fn probe_media_meta_reads_wav_duration_and_fails_closed_on_text_or_sensitive() {
    let mut h = E2eHarness::new("probe-media-meta");
    h.start_daemon();
    h.stop_daemon();
    let dir = h.db_path.parent().expect("db parent").join("media");
    std::fs::create_dir_all(&dir).expect("create media dir");
    let wav_path = dir.join("tone.wav");
    // Minimal 1-second 16 kHz mono 16-bit PCM WAV header + silence.
    let mut wav = Vec::with_capacity(44 + 32_000);
    wav.extend_from_slice(b"RIFF");
    wav.extend_from_slice(&(36u32 + 32_000).to_le_bytes());
    wav.extend_from_slice(b"WAVEfmt ");
    wav.extend_from_slice(&16u32.to_le_bytes());
    wav.extend_from_slice(&1u16.to_le_bytes()); // PCM
    wav.extend_from_slice(&1u16.to_le_bytes()); // mono
    wav.extend_from_slice(&16_000u32.to_le_bytes()); // sample rate
    wav.extend_from_slice(&32_000u32.to_le_bytes()); // byte rate
    wav.extend_from_slice(&2u16.to_le_bytes()); // block align
    wav.extend_from_slice(&16u16.to_le_bytes()); // bits per sample
    wav.extend_from_slice(b"data");
    wav.extend_from_slice(&32_000u32.to_le_bytes());
    wav.resize(44 + 32_000, 0);
    std::fs::write(&wav_path, &wav).expect("write wav");

    let pem_path = dir.join("secret.pem");
    std::fs::write(
        &pem_path,
        "-----BEGIN PRIVATE KEY-----\nX\n-----END PRIVATE KEY-----",
    )
    .expect("write pem");

    let (wav_id, pem_id, text_id);
    {
        let conn = rusqlite::Connection::open(&h.db_path).expect("open db");
        let wav_s = wav_path.to_string_lossy().into_owned();
        let h1 = blake3::hash(wav_s.as_bytes());
        conn.execute(
            "INSERT INTO clips(kind, content_hash, preview, pinned, use_count, latest_ms, last_counted_ms, created_ms, is_sensitive)
             VALUES('file_list', ?1, 'tone.wav', 0, 1, 1700000030000, 1700000030000, 1700000030000, 0)",
            rusqlite::params![h1.as_bytes().as_slice()],
        )
        .unwrap();
        wav_id = conn.last_insert_rowid() as u64;
        conn.execute(
            "INSERT INTO clip_bodies(clip_id, body, html_body) VALUES(?1, ?2, NULL)",
            rusqlite::params![wav_id as i64, wav_s],
        )
        .unwrap();

        let pem_s = pem_path.to_string_lossy().into_owned();
        let h2 = blake3::hash(pem_s.as_bytes());
        conn.execute(
            "INSERT INTO clips(kind, content_hash, preview, pinned, use_count, latest_ms, last_counted_ms, created_ms, is_sensitive)
             VALUES('file_list', ?1, 'secret.pem', 0, 1, 1700000030001, 1700000030001, 1700000030001, 0)",
            rusqlite::params![h2.as_bytes().as_slice()],
        )
        .unwrap();
        pem_id = conn.last_insert_rowid() as u64;
        conn.execute(
            "INSERT INTO clip_bodies(clip_id, body, html_body) VALUES(?1, ?2, NULL)",
            rusqlite::params![pem_id as i64, pem_s],
        )
        .unwrap();

        let h3 = blake3::hash(b"hello");
        conn.execute(
            "INSERT INTO clips(kind, content_hash, preview, pinned, use_count, latest_ms, last_counted_ms, created_ms, is_sensitive)
             VALUES('text', ?1, 'hello', 0, 1, 1700000030002, 1700000030002, 1700000030002, 0)",
            rusqlite::params![h3.as_bytes().as_slice()],
        )
        .unwrap();
        text_id = conn.last_insert_rowid() as u64;
        conn.execute(
            "INSERT INTO clip_bodies(clip_id, body, html_body) VALUES(?1, 'hello', NULL)",
            rusqlite::params![text_id as i64],
        )
        .unwrap();
    }

    h.start_daemon();
    let mut client = h.connect();

    let Reply::MediaMeta {
        clip_id,
        badge,
        duration_ms,
    } = client
        .send(Request::ProbeMediaMeta { clip_id: wav_id })
        .reply
    else {
        panic!("expected MediaMeta for wav");
    };
    assert_eq!(clip_id, wav_id);
    assert_eq!(badge.as_deref(), Some("00:01 · 16 kHz · 256 kbps"));
    assert_eq!(duration_ms, Some(1000));

    let Reply::MediaMeta {
        badge: pem_badge,
        duration_ms: pem_dur,
        ..
    } = client
        .send(Request::ProbeMediaMeta { clip_id: pem_id })
        .reply
    else {
        panic!("expected empty MediaMeta for sensitive path");
    };
    assert!(pem_badge.is_none() && pem_dur.is_none());

    let Reply::Error { code } = client
        .send(Request::ProbeMediaMeta { clip_id: text_id })
        .reply
    else {
        panic!("expected InvalidInput for non-FileList clip");
    };
    assert_eq!(code, WireErrorCode::InvalidInput);

    drop(client);
    h.stop_daemon();
}

#[test]
fn list_clips_returns_semantic_hint_for_truncated_json_svg_and_redacts_sensitive() {
    let mut h = E2eHarness::new("semantic_hint_ipc");
    h.start_daemon();
    let mut client = h.connect();

    let items = vec!["\"abcdefghij\""; 20].join(",");
    let long_json = format!("{{\"items\":[{items}],\"ok\":true}}");
    let long_svg = format!(
        "<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 100 100\">{}</svg>",
        "<rect x=\"1\" y=\"1\" width=\"2\" height=\"2\" fill=\"#fff\"/>".repeat(6)
    );
    let json_id = h.seed_clip("placeholder json", "code.exe", 1_700_000_010_000);
    let svg_id = h.seed_clip("placeholder svg", "figma.exe", 1_700_000_020_000);
    let sens_id = h.seed_clip("placeholder sens", "keepass.exe", 1_700_000_030_000);

    let seq = client.seq();
    assert!(matches!(
        client
            .send(Request::UpdateClipBody {
                sequence: seq,
                clip_id: json_id,
                body: long_json,
            })
            .reply,
        Reply::MutationOk { .. }
    ));
    let seq = client.seq();
    assert!(matches!(
        client
            .send(Request::UpdateClipBody {
                sequence: seq,
                clip_id: svg_id,
                body: long_svg,
            })
            .reply,
        Reply::MutationOk { .. }
    ));
    let seq = client.seq();
    assert!(matches!(
        client
            .send(Request::UpdateClipBody {
                sequence: seq,
                clip_id: sens_id,
                body: "-----BEGIN RSA PRIVATE KEY-----\nabc\n-----END RSA PRIVATE KEY-----"
                    .to_owned(),
            })
            .reply,
        Reply::MutationOk { .. }
    ));

    let Reply::ClipsPage { items } = client.send(Request::ListClips { limit: 10 }).reply else {
        panic!("expected ClipsPage");
    };
    let json_item = items.iter().find(|c| c.id == json_id).expect("json item");
    assert_eq!(json_item.semantic_hint.as_deref(), Some("|JSON"));
    let svg_item = items.iter().find(|c| c.id == svg_id).expect("svg item");
    assert_eq!(svg_item.semantic_hint.as_deref(), Some("|SVG Vector"));
    let sens_item = items.iter().find(|c| c.id == sens_id).expect("sens item");
    assert_eq!(sens_item.semantic_hint, None);

    drop(client);
    h.stop_daemon();
}
