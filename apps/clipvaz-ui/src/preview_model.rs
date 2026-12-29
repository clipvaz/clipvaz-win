//! Pure Preview Surface resolver (`Single Source of Truth` for mode precedence & width slot).
//! Zero Win32 dependencies so every mode transition is unit-tested outside message loops.

use clipvaz_core::rich_preview::RichPreviewKind;

use crate::media_preview::PreviewMediaKind;
use crate::popup::PreviewWidthSlot;

/// Active preview panel rendering surface resolved in strict precedence order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PreviewSurface {
    Batch,
    Sensitive,
    Font,
    Model3D,
    MediaAudio,
    MediaVideo,
    Image,
    RichText,
    PlainText,
}

/// Pure flags describing the currently loaded preview item.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct PreviewSurfaceInput {
    pub multi_selected_len: usize,
    pub sensitive: bool,
    pub has_font: bool,
    pub has_model_3d: bool,
    pub media_kind: Option<PreviewMediaKind>,
    pub has_image: bool,
    pub rich_kind: Option<RichPreviewKind>,
}

/// Which cached surface payload should survive a mode switch (avoids reloading the active clip).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PreserveSurface {
    None,
    Model3D,
    Media,
    Font,
}

/// Pure helper applying `item_id` freshness filtering before calling `resolve_preview_surface`.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct PreviewSurfaceIds {
    pub active_clip_id: Option<u64>,
    pub multi_selected_len: usize,
    pub sensitive: bool,
    pub font_clip_id: Option<u64>,
    pub model_3d_clip_id: Option<u64>,
    pub media_clip_id: Option<(u64, PreviewMediaKind)>,
    pub image_clip_id: Option<u64>,
    pub rich_clip_id: Option<(u64, RichPreviewKind)>,
}

impl PreviewSurfaceIds {
    pub(crate) fn into_input(self) -> PreviewSurfaceInput {
        let Some(active) = self.active_clip_id else {
            return PreviewSurfaceInput {
                multi_selected_len: self.multi_selected_len,
                sensitive: self.sensitive,
                ..Default::default()
            };
        };
        PreviewSurfaceInput {
            multi_selected_len: self.multi_selected_len,
            sensitive: self.sensitive,
            has_font: self.font_clip_id == Some(active),
            has_model_3d: self.model_3d_clip_id == Some(active),
            media_kind: self
                .media_clip_id
                .filter(|(id, _)| *id == active)
                .map(|(_, k)| k),
            has_image: self.image_clip_id == Some(active),
            rich_kind: self
                .rich_clip_id
                .filter(|(id, _)| *id == active)
                .map(|(_, k)| k),
        }
    }
}

/// Canonical precedence chain shared by width-slot lookup, autofit height, and paint.
/// Matches the exact visual priority of `paint_preview_popover`:
/// `Batch > Sensitive > Model3D > MediaAudio > Font > MediaVideo/Image > RichText > PlainText`.
pub(crate) fn resolve_preview_surface(input: PreviewSurfaceInput) -> PreviewSurface {
    if input.multi_selected_len >= 2 {
        return PreviewSurface::Batch;
    }
    if input.sensitive {
        return PreviewSurface::Sensitive;
    }
    if input.has_image && input.has_model_3d {
        return PreviewSurface::Image;
    }
    if input.has_model_3d {
        return PreviewSurface::Model3D;
    }
    if input.media_kind == Some(PreviewMediaKind::Audio) {
        return PreviewSurface::MediaAudio;
    }
    if input.has_font {
        return PreviewSurface::Font;
    }
    if input.media_kind == Some(PreviewMediaKind::Video) {
        return PreviewSurface::MediaVideo;
    }
    if input.has_image {
        return PreviewSurface::Image;
    }
    if input.rich_kind.is_some() {
        return PreviewSurface::RichText;
    }
    PreviewSurface::PlainText
}

/// Maps the active preview surface and optional rich document kind onto its saved width slot.
pub(crate) fn width_slot_for_surface(
    surface: PreviewSurface,
    rich_kind: Option<RichPreviewKind>,
) -> PreviewWidthSlot {
    match surface {
        PreviewSurface::Model3D | PreviewSurface::Image => PreviewWidthSlot::Image,
        PreviewSurface::RichText => match rich_kind {
            Some(RichPreviewKind::Table | RichPreviewKind::Csv) => PreviewWidthSlot::Table,
            Some(
                RichPreviewKind::Code(_)
                | RichPreviewKind::Json
                | RichPreviewKind::Jwt
                | RichPreviewKind::Diff
                | RichPreviewKind::Registry
                | RichPreviewKind::Notebook,
            ) => PreviewWidthSlot::Code,
            _ => PreviewWidthSlot::Global,
        },
        PreviewSurface::Batch
        | PreviewSurface::Sensitive
        | PreviewSurface::Font
        | PreviewSurface::MediaAudio
        | PreviewSurface::MediaVideo
        | PreviewSurface::PlainText => PreviewWidthSlot::Global,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn surface_precedence_is_deterministic() {
        let mut inp = PreviewSurfaceInput::default();
        assert_eq!(resolve_preview_surface(inp), PreviewSurface::PlainText);

        inp.rich_kind = Some(RichPreviewKind::Json);
        assert_eq!(resolve_preview_surface(inp), PreviewSurface::RichText);

        inp.has_image = true;
        assert_eq!(resolve_preview_surface(inp), PreviewSurface::Image);

        inp.media_kind = Some(PreviewMediaKind::Video);
        assert_eq!(resolve_preview_surface(inp), PreviewSurface::MediaVideo);

        inp.has_font = true;
        assert_eq!(resolve_preview_surface(inp), PreviewSurface::Font);

        inp.media_kind = Some(PreviewMediaKind::Audio);
        assert_eq!(resolve_preview_surface(inp), PreviewSurface::MediaAudio);

        inp.has_model_3d = true;
        inp.has_image = false;
        assert_eq!(resolve_preview_surface(inp), PreviewSurface::Model3D);

        inp.sensitive = true;
        assert_eq!(resolve_preview_surface(inp), PreviewSurface::Sensitive);

        inp.multi_selected_len = 2;
        assert_eq!(resolve_preview_surface(inp), PreviewSurface::Batch);
    }

    #[test]
    fn stale_surface_ids_do_not_hijack_active_clip() {
        let ids = PreviewSurfaceIds {
            active_clip_id: Some(42),
            font_clip_id: Some(7),
            model_3d_clip_id: Some(8),
            media_clip_id: Some((9, PreviewMediaKind::Audio)),
            image_clip_id: Some(10),
            rich_clip_id: Some((42, RichPreviewKind::Json)),
            ..Default::default()
        };
        assert_eq!(
            resolve_preview_surface(ids.into_input()),
            PreviewSurface::RichText
        );
        assert_eq!(
            resolve_preview_surface(
                PreviewSurfaceIds {
                    active_clip_id: None,
                    font_clip_id: Some(42),
                    ..Default::default()
                }
                .into_input()
            ),
            PreviewSurface::PlainText
        );
    }

    #[test]
    fn width_slot_maps_image_table_code_and_global_consistently() {
        assert_eq!(
            width_slot_for_surface(PreviewSurface::Image, None),
            PreviewWidthSlot::Image
        );
        assert_eq!(
            width_slot_for_surface(PreviewSurface::Model3D, None),
            PreviewWidthSlot::Image
        );
        assert_eq!(
            width_slot_for_surface(PreviewSurface::RichText, Some(RichPreviewKind::Table)),
            PreviewWidthSlot::Table
        );
        assert_eq!(
            width_slot_for_surface(PreviewSurface::RichText, Some(RichPreviewKind::Json)),
            PreviewWidthSlot::Code
        );
        assert_eq!(
            width_slot_for_surface(PreviewSurface::PlainText, None),
            PreviewWidthSlot::Global
        );
    }
}
