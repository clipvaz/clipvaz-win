//! Zero-bloat, on-demand native Windows Audio & Video preview controller (`RMP-06`, `RMP-07`).
//! Uses built-in Windows `winmm.dll` (`mciSendStringW`) with strict RAII `Drop` cleanup so
//! idle RAM overhead is 0 bytes and playback always stops immediately on hover exit or close.

use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use std::ptr::null_mut;

use clipvaz_core::file_list::{FilePreviewCategory, classify_file_path, is_unc_network_path};
use windows_sys::Win32::Foundation::{HWND, RECT};

const AUDIO_ALIAS: &str = "clipvaz_prev_audio";
const VIDEO_ALIAS: &str = "clipvaz_prev_video";

#[link(name = "winmm")]
unsafe extern "system" {
    fn mciSendStringW(
        lpsz_command: *const u16,
        lpsz_return_string: *mut u16,
        cch_return: u32,
        hwnd_callback: HWND,
    ) -> u32;
}

fn mci_send(cmd: &str) -> Result<String, u32> {
    let wide: Vec<u16> = OsStr::new(cmd)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let mut ret_buf = [0u16; 256];
    let err = unsafe {
        mciSendStringW(
            wide.as_ptr(),
            ret_buf.as_mut_ptr(),
            ret_buf.len() as u32,
            null_mut(),
        )
    };
    if err == 0 {
        let len = ret_buf
            .iter()
            .position(|&c| c == 0)
            .unwrap_or(ret_buf.len());
        Ok(String::from_utf16_lossy(&ret_buf[..len]))
    } else {
        Err(err)
    }
}

/// Active media kind loaded for the current hover preview.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PreviewMediaKind {
    Audio,
    Video,
}

/// RAII media preview session. Guaranteed to stop and release OS handles on `Drop`.
pub(crate) struct ActiveMediaPreview {
    pub(crate) clip_id: u64,
    pub(crate) kind: PreviewMediaKind,
    pub(crate) path: String,
    pub(crate) title: String,
    pub(crate) summary: String,
    pub(crate) opened: bool,
    pub(crate) playing: bool,
    pub(crate) duration_ms: u64,
    pub(crate) position_ms: u64,
    pub(crate) volume: u16,
    pub(crate) looping: bool,
    pub(crate) id3_summary: Option<String>,
    pub(crate) lyrics_preview: Option<String>,
    pub(crate) error_msg: Option<String>,
}

impl ActiveMediaPreview {
    /// Creates an idle (click-to-play) media preview metadata handle without starting playback.
    pub(crate) fn new_idle(
        clip_id: u64,
        kind: PreviewMediaKind,
        path: String,
        summary: String,
    ) -> Option<Self> {
        if is_unc_network_path(&path)
            || classify_file_path(&path) == FilePreviewCategory::SensitiveBlocked
        {
            return None;
        }
        let title = std::path::Path::new(&path)
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| path.clone());
        let (id3_summary, lyrics_preview) = if kind == PreviewMediaKind::Audio {
            (
                read_audio_id3_summary(&path),
                read_sidecar_lrc_preview(&path),
            )
        } else {
            (None, None)
        };
        Some(Self {
            clip_id,
            kind,
            path,
            title,
            summary,
            opened: false,
            playing: false,
            duration_ms: 0,
            position_ms: 0,
            volume: 1000,
            looping: false,
            id3_summary,
            lyrics_preview,
            error_msg: None,
        })
    }

    fn alias(&self) -> &'static str {
        match self.kind {
            PreviewMediaKind::Audio => AUDIO_ALIAS,
            PreviewMediaKind::Video => VIDEO_ALIAS,
        }
    }

    /// Opens the media file on demand (on first Play click) and starts playback.
    /// For `Video`, embeds the child playback surface at `video_rect` inside `parent_hwnd`.
    pub(crate) fn toggle_play(&mut self, parent_hwnd: HWND, video_rect: Option<RECT>) {
        if !self.opened {
            let alias = self.alias();
            let _ = mci_send(&format!("close {alias}"));
            let safe_path = self.path.replace(['"', '\r', '\n'], "");
            let open_cmd = match self.kind {
                PreviewMediaKind::Audio => {
                    format!("open \"{safe_path}\" type mpegvideo alias {alias}")
                }
                PreviewMediaKind::Video => {
                    let parent_id = parent_hwnd as usize;
                    format!(
                        "open \"{safe_path}\" type mpegvideo alias {alias} style child parent {parent_id}"
                    )
                }
            };
            if mci_send(&open_cmd).is_err() {
                self.error_msg = Some("Preview unavailable — press Enter to paste".to_owned());
                self.playing = false;
                return;
            }
            let _ = mci_send(&format!("set {alias} time format milliseconds"));
            if let Ok(len_str) = mci_send(&format!("status {alias} length")) {
                self.duration_ms = len_str.trim().parse::<u64>().unwrap_or(0);
            }
            if self.kind == PreviewMediaKind::Video
                && let Some(rc) = video_rect
            {
                let vw = (rc.right - rc.left).max(16);
                let vh = (rc.bottom - rc.top).max(16);
                let _ = mci_send(&format!(
                    "put {alias} window at {} {} {} {}",
                    rc.left, rc.top, vw, vh
                ));
            }
            self.opened = true;
            self.error_msg = None;
        }

        let alias = self.alias();
        if self.playing {
            let _ = mci_send(&format!("pause {alias}"));
            self.playing = false;
        } else {
            if self.duration_ms > 0 && self.position_ms >= self.duration_ms.saturating_sub(150) {
                let _ = mci_send(&format!("seek {alias} to start"));
                self.position_ms = 0;
            }
            if mci_send(&format!(
                "play {alias}{}",
                if self.looping { " repeat" } else { "" }
            ))
            .is_ok()
            {
                let _ = mci_send(&format!("setaudio {alias} volume to {}", self.volume));
                self.playing = true;
                self.error_msg = None;
            } else {
                self.error_msg = Some("Playback unavailable".to_owned());
                self.playing = false;
            }
        }
    }

    /// Seeks to `target_ms` (and resumes playback if currently playing).
    pub(crate) fn seek_to(&mut self, target_ms: u64) {
        if !self.opened || self.duration_ms == 0 {
            return;
        }
        let clamped = target_ms.min(self.duration_ms);
        let alias = self.alias();
        if self.playing {
            let _ = mci_send(&format!(
                "play {alias} from {clamped}{}",
                if self.looping { " repeat" } else { "" }
            ));
        } else {
            let _ = mci_send(&format!("seek {alias} to {clamped}"));
        }
        self.position_ms = clamped;
    }

    /// Relative seek (`±delta_ms`, clamped to `0..=duration_ms`).
    pub(crate) fn seek_relative_ms(&mut self, delta_ms: i64) {
        self.seek_to(clamp_seek_ms(self.position_ms, delta_ms, self.duration_ms));
    }

    /// Sets MCI volume (`0..=1000`, where `1000` = 100%).
    pub(crate) fn set_volume(&mut self, vol: u16) {
        self.volume = vol.min(1000);
        if self.opened {
            let _ = mci_send(&format!(
                "setaudio {} volume to {}",
                self.alias(),
                self.volume
            ));
        }
    }

    /// Adjusts volume by percentage delta (e.g. `±4` per mouse-wheel notch).
    pub(crate) fn adjust_volume_pct(&mut self, delta_pct: i32) {
        let next = ((i32::from(self.volume) + delta_pct * 10).clamp(0, 1000)) as u16;
        self.set_volume(next);
    }

    /// Toggles loop playback mode; applies immediately if currently playing.
    pub(crate) fn toggle_loop(&mut self) {
        self.looping = !self.looping;
        if self.opened && self.playing {
            let _ = mci_send(&format!(
                "play {} from {}{}",
                self.alias(),
                self.position_ms,
                if self.looping { " repeat" } else { "" }
            ));
        }
    }

    /// Polls current playback position and auto-updates `playing` when reaching the end.
    pub(crate) fn poll_progress(&mut self) -> bool {
        if !self.opened {
            return false;
        }
        let alias = self.alias();
        if let Ok(pos_str) = mci_send(&format!("status {alias} position"))
            && let Ok(pos) = pos_str.trim().parse::<u64>()
        {
            self.position_ms = pos;
        }
        if let Ok(mode) = mci_send(&format!("status {alias} mode"))
            && mode.trim() != "playing"
        {
            self.playing = false;
        }
        self.playing
    }
}

impl Drop for ActiveMediaPreview {
    fn drop(&mut self) {
        if self.opened {
            let _ = mci_send(&format!("close {}", self.alias()));
            self.opened = false;
            self.playing = false;
        }
    }
}

/// Reads bounded ID3v2 text metadata (`TIT2`/`TPE1`/`TALB`) from an `.mp3` file header.
fn read_audio_id3_summary(path: &str) -> Option<String> {
    use std::io::Read;
    if !path.to_ascii_lowercase().ends_with(".mp3") {
        return None;
    }
    let mut buf = Vec::with_capacity(4096);
    std::fs::File::open(path)
        .ok()?
        .take(32 * 1024)
        .read_to_end(&mut buf)
        .ok()?;
    let meta = clipvaz_core::convert::parse_id3v2_text_meta(&buf)?;
    let parts: Vec<&str> = [
        meta.title.as_deref(),
        meta.artist.as_deref(),
        meta.album.as_deref(),
    ]
    .into_iter()
    .flatten()
    .collect();
    if parts.is_empty() {
        None
    } else {
        Some(parts.join(" · "))
    }
}

/// Reads the first line of an optional sidecar `.lrc` lyrics file (`<= 32 KiB`, local safe only).
fn read_sidecar_lrc_preview(audio_path: &str) -> Option<String> {
    use std::io::Read;
    let lrc_path = std::path::Path::new(audio_path).with_extension("lrc");
    let lrc_str = lrc_path.to_string_lossy();
    if is_unc_network_path(&lrc_str)
        || classify_file_path(&lrc_str) == FilePreviewCategory::SensitiveBlocked
    {
        return None;
    }
    let meta = std::fs::metadata(&lrc_path).ok()?;
    if !meta.is_file() || meta.len() == 0 || meta.len() > 32 * 1024 {
        return None;
    }
    let mut buf = Vec::new();
    std::fs::File::open(&lrc_path)
        .ok()?
        .take(32 * 1024)
        .read_to_end(&mut buf)
        .ok()?;
    let text = clipvaz_core::file_list::decode_bounded_text_preview(&buf, meta.len())
        .map(|d| d.text)
        .unwrap_or_else(|| String::from_utf8_lossy(&buf).into_owned());
    text.lines()
        .map(|l| l.trim())
        .find(|l| !l.is_empty() && !l.starts_with("[ti:") && !l.starts_with("[ar:"))
        .map(|l| l.to_owned())
}

/// Pure clamping helper for relative media seeking (`0..=duration_ms`).
pub(crate) fn clamp_seek_ms(position_ms: u64, delta_ms: i64, duration_ms: u64) -> u64 {
    (position_ms as i64)
        .saturating_add(delta_ms)
        .clamp(0, duration_ms as i64) as u64
}

/// Formats milliseconds as `M:SS` or `H:MM:SS` for the compact media player bar.
pub(crate) fn format_media_time_ms(ms: u64) -> String {
    let total_secs = ms / 1000;
    let hours = total_secs / 3600;
    let mins = (total_secs % 3600) / 60;
    let secs = total_secs % 60;
    if hours > 0 {
        format!("{hours}:{mins:02}:{secs:02}")
    } else {
        format!("{mins}:{secs:02}")
    }
}

/// Maps a horizontal click `x` inside `bar_rect` to a millisecond seek offset.
pub(crate) fn scrub_ms_for_x(bar_rect: RECT, x: i32, duration_ms: u64) -> u64 {
    let width = (bar_rect.right - bar_rect.left).max(1);
    let rel = (x - bar_rect.left).clamp(0, width) as u64;
    (rel.saturating_mul(duration_ms)) / (width as u64)
}

/// Computes `(play_btn_rect, scrub_bar_rect)` for the compact Audio Player preview card.
pub(crate) fn audio_controls_rects(
    w: i32,
    footer_top: i32,
    dip: impl Fn(i32) -> i32,
) -> (RECT, RECT) {
    let m = dip(14);
    let btn_w = dip(64);
    let btn_h = dip(26);
    let bar_y = footer_top - dip(28);
    let play_rc = RECT {
        left: m,
        top: bar_y - btn_h / 2,
        right: m + btn_w,
        bottom: bar_y + btn_h / 2,
    };
    let scrub_rc = RECT {
        left: play_rc.right + dip(10),
        top: bar_y - dip(8),
        right: w - m - dip(68),
        bottom: bar_y + dip(8),
    };
    (play_rc, scrub_rc)
}

/// Computes the centered `▶ Play` overlay pill rect on top of a video poster preview.
pub(crate) fn video_play_pill_rect(w: i32, footer_top: i32, dip: impl Fn(i32) -> i32) -> RECT {
    let pw = dip(74);
    let ph = dip(28);
    let cx = w / 2;
    let cy = footer_top / 2;
    RECT {
        left: cx - pw / 2,
        top: cy - ph / 2,
        right: cx + pw / 2,
        bottom: cy + ph / 2,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_media_time_and_computes_scrub_position() {
        assert_eq!(format_media_time_ms(0), "0:00");
        assert_eq!(format_media_time_ms(14_900), "0:14");
        assert_eq!(format_media_time_ms(222_000), "3:42");
        assert_eq!(format_media_time_ms(3_725_000), "1:02:05");

        let bar = RECT {
            left: 100,
            top: 0,
            right: 300,
            bottom: 16,
        };
        assert_eq!(scrub_ms_for_x(bar, 100, 120_000), 0);
        assert_eq!(scrub_ms_for_x(bar, 200, 120_000), 60_000);
        assert_eq!(scrub_ms_for_x(bar, 350, 120_000), 120_000);
    }

    #[test]
    fn rejects_sensitive_and_unc_media_paths() {
        assert!(
            ActiveMediaPreview::new_idle(
                1,
                PreviewMediaKind::Audio,
                r"\\server\share\song.mp3".to_owned(),
                "song.mp3".to_owned(),
            )
            .is_none()
        );
        assert!(
            ActiveMediaPreview::new_idle(
                2,
                PreviewMediaKind::Audio,
                r"C:\app\.env".to_owned(),
                ".env".to_owned(),
            )
            .is_none()
        );
    }

    #[test]
    fn volume_clamp_loop_and_relative_seek_bounds() {
        let mut m = ActiveMediaPreview {
            clip_id: 1,
            kind: PreviewMediaKind::Audio,
            path: String::new(),
            title: "t".to_owned(),
            summary: "s".to_owned(),
            opened: false,
            playing: false,
            duration_ms: 10_000,
            position_ms: 3_000,
            volume: 1000,
            looping: false,
            id3_summary: None,
            lyrics_preview: None,
            error_msg: None,
        };
        m.adjust_volume_pct(20);
        assert_eq!(m.volume, 1000);
        m.adjust_volume_pct(-4);
        assert_eq!(m.volume, 960);
        m.adjust_volume_pct(-200);
        assert_eq!(m.volume, 0);
        m.toggle_loop();
        assert!(m.looping);
        // Closed handle ignores seek_to safely; pure helper clamps both bounds.
        m.seek_relative_ms(-5_000);
        assert_eq!(m.position_ms, 3_000);
        assert_eq!(clamp_seek_ms(3_000, -5_000, 10_000), 0);
        assert_eq!(clamp_seek_ms(8_000, 5_000, 10_000), 10_000);
    }

    #[test]
    fn sidecar_lrc_decodes_utf16_and_skips_metadata_headers() {
        let dir = std::env::temp_dir().join(format!(
            "clipvaz-lrc-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        let _ = std::fs::create_dir_all(&dir);
        let audio = dir.join("track.mp3");
        let lrc = dir.join("track.lrc");
        let content = "[ti:Song]\r\n[ar:Artist]\r\n\r\n[00:01.00]Hello lyric\r\n";
        let mut bytes = vec![0xFFu8, 0xFEu8];
        for u in content.encode_utf16() {
            bytes.extend_from_slice(&u.to_le_bytes());
        }
        std::fs::write(&lrc, &bytes).expect("write lrc");
        assert_eq!(
            read_sidecar_lrc_preview(&audio.to_string_lossy()).as_deref(),
            Some("[00:01.00]Hello lyric")
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
