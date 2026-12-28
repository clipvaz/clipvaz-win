//! Pure UI state, stale-result guard, Single Inline Result Bar formatter, and Last-Used
//! ranking for the Lean Contextual File Converter (`Wave 1`).

use clipvaz_core::convert::{
    format_size_delta, parse_audio_timestamp_ms, validate_audio_split, validate_audio_trim,
};
use clipvaz_protocol::{WireConvertKind, WireConvertState, WireConvertStatus};

/// Compact active job tracker inside `WindowCtx` enforcing the Stale-Result Guard.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActiveConvertUiState {
    pub job_id: u64,
    pub clip_id: u64,
    pub original_path: String,
    pub kind: WireConvertKind,
    pub status: WireConvertStatus,
}

impl ActiveConvertUiState {
    /// Returns `true` only when a polled update matches the currently inspected clip & job ID.
    pub fn accepts_update(&self, clip_id: Option<u64>, incoming: &WireConvertStatus) -> bool {
        clip_id == Some(self.clip_id) && incoming.job_id == self.job_id
    }

    /// Formats the Single Inline Result Bar text (`✓ 4.2 MB → 380 KB • Copied`).
    pub fn result_bar_text(&self) -> Option<String> {
        match self.status.state {
            WireConvertState::Done => {
                if self.status.text_payload.is_some() {
                    Some(format!("{} chars • Copied", self.status.output_bytes))
                } else {
                    let delta =
                        format_size_delta(self.status.original_bytes, self.status.output_bytes);
                    let meta_note = if matches!(
                        self.kind,
                        WireConvertKind::ImageStripAiLabels
                            | WireConvertKind::ImageStripAllMetadata
                    ) || self.status.stage.contains("watermark")
                    {
                        " • meta only (no watermark)"
                    } else {
                        ""
                    };
                    Some(if self.status.output_paths.len() > 1 {
                        format!(
                            "{delta} ({} files) • Copied{meta_note}",
                            self.status.output_paths.len()
                        )
                    } else {
                        format!("{delta} • Copied{meta_note}")
                    })
                }
            }
            WireConvertState::Running => {
                Some(format!("{} {}%", self.status.stage, self.status.percent))
            }
            WireConvertState::Cancelled => Some("Cancelled".to_owned()),
            WireConvertState::Failed => {
                self.status.error.as_deref().map(|e| format!("Failed: {e}"))
            }
        }
    }
}

/// Validates inline PDF page range input syntax (`1, 3-5, 8-end`) against `max_pages` when known.
pub fn validate_inline_pdf_pages(
    raw: &str,
    keep: bool,
    max_pages: Option<u32>,
) -> Result<(), String> {
    if raw.trim().is_empty() {
        return Err("Enter pages, e.g. 1, 3-5".to_owned());
    }
    clipvaz_core::convert::parse_page_range(raw, max_pages.unwrap_or(10_000), !keep)
        .map(|_| ())
        .map_err(|e| e.message())
}

/// Validates inline Audio Trim/Split inputs against total duration (real-time inline error).
pub fn validate_inline_audio_inputs(
    is_split_mode: bool,
    start_or_at: &str,
    end: &str,
    duration_ms: u64,
) -> Result<(), String> {
    let start_ms = parse_audio_timestamp_ms(start_or_at).map_err(|e| e.message())?;
    if is_split_mode {
        validate_audio_split(start_ms, duration_ms).map_err(|e| e.message())
    } else {
        let end_ms = parse_audio_timestamp_ms(end).map_err(|e| e.message())?;
        validate_audio_trim(start_ms, end_ms, duration_ms).map_err(|e| e.message())
    }
}

/// Promotes the most recently used conversion action to slot #0 without duplicating entries.
pub fn rank_last_used_first<T: Copy + PartialEq>(items: &[T], last_used: Option<T>) -> Vec<T> {
    let mut out = Vec::with_capacity(items.len());
    if let Some(lu) = last_used
        && items.contains(&lu)
    {
        out.push(lu);
    }
    for &item in items {
        if Some(item) != last_used {
            out.push(item);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stale_result_guard_rejects_old_job_and_different_clip() {
        let ui = ActiveConvertUiState {
            job_id: 42,
            clip_id: 7,
            original_path: "C:\\a.pdf".to_owned(),
            kind: WireConvertKind::PdfCompressBalanced,
            status: WireConvertStatus {
                job_id: 42,
                state: WireConvertState::Done,
                percent: 100,
                stage: "Done".to_owned(),
                error: None,
                output_paths: vec!["C:\\tmp\\a.pdf".to_owned()],
                text_payload: None,
                original_bytes: 4_200_000,
                output_bytes: 380_000,
                bundled_zip: false,
            },
        };
        assert!(ui.accepts_update(Some(7), &ui.status));
        assert!(!ui.accepts_update(Some(8), &ui.status));

        let mut stale = ui.status.clone();
        stale.job_id = 41;
        assert!(!ui.accepts_update(Some(7), &stale));

        let bar = ui.result_bar_text().unwrap();
        assert!(bar.contains("Copied"));
        assert!(bar.contains("→"));
    }

    #[test]
    fn audio_validation_and_last_used_ranking_work() {
        assert!(validate_inline_audio_inputs(false, "00:10", "01:25", 120_000).is_ok());
        assert!(validate_inline_audio_inputs(false, "01:30", "01:00", 120_000).is_err());
        assert!(validate_inline_audio_inputs(false, "", "01:00", 120_000).is_err());
        assert!(validate_inline_audio_inputs(false, "00:00", "02:00", 120_000).is_ok());
        assert!(validate_inline_audio_inputs(false, "00:00", "02:01", 120_000).is_err());
        assert!(validate_inline_audio_inputs(true, "00:45", "", 120_000).is_ok());
        assert!(validate_inline_audio_inputs(true, "00:00", "", 120_000).is_err());
        assert!(validate_inline_audio_inputs(true, "02:00", "", 120_000).is_err());
        assert!(validate_inline_audio_inputs(true, "abc", "", 120_000).is_err());

        assert!(validate_inline_pdf_pages("1, 3-5", true, None).is_ok());
        assert!(validate_inline_pdf_pages("", true, None).is_err());
        assert!(validate_inline_pdf_pages("5-2", true, None).is_err());
        assert!(validate_inline_pdf_pages("abc", false, None).is_err());
        assert!(validate_inline_pdf_pages("1-3", true, Some(3)).is_ok());
        assert!(validate_inline_pdf_pages("50", true, Some(3)).is_err());

        let ranked_pdf = rank_last_used_first(
            &[
                WireConvertKind::PdfCompressBalanced,
                WireConvertKind::PdfExtractText,
                WireConvertKind::PdfRotate90Cw,
            ],
            Some(WireConvertKind::PdfRotate90Cw),
        );
        assert_eq!(ranked_pdf[0], WireConvertKind::PdfRotate90Cw);
        assert_eq!(ranked_pdf.len(), 3);

        let ranked_vid = rank_last_used_first(
            &[
                WireConvertKind::VideoTo720p,
                WireConvertKind::VideoExtractAudio,
                WireConvertKind::VideoMuteAudio,
            ],
            Some(WireConvertKind::VideoMuteAudio),
        );
        assert_eq!(ranked_vid[0], WireConvertKind::VideoMuteAudio);

        let ranked_aud = rank_last_used_first(
            &[WireConvertKind::AudioToMp3, WireConvertKind::AudioToM4a],
            Some(WireConvertKind::AudioToM4a),
        );
        assert_eq!(ranked_aud[0], WireConvertKind::AudioToM4a);
    }

    #[test]
    fn image_metadata_strip_result_bar_includes_watermark_disclaimer() {
        let ui = ActiveConvertUiState {
            job_id: 99,
            clip_id: 3,
            original_path: "C:\\a.png".to_owned(),
            kind: WireConvertKind::ImageStripAiLabels,
            status: WireConvertStatus {
                job_id: 99,
                state: WireConvertState::Done,
                percent: 100,
                stage: "Done (metadata only; pixel watermarks untouched)".to_owned(),
                error: None,
                output_paths: vec!["C:\\tmp\\a-no-ai-meta.png".to_owned()],
                text_payload: None,
                original_bytes: 100_000,
                output_bytes: 98_000,
                bundled_zip: false,
            },
        };
        let bar = ui.result_bar_text().unwrap();
        assert!(bar.contains("meta only"));
        assert!(bar.contains("watermark"));
    }
}
