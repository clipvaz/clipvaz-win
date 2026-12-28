//! Pure, anti-clutter resolver for the Floating Mini Selection Action Bar.
//! Single source of truth for active text-selection actions (no duplicate footer buttons):
//! - Primary CTA: `Enter to paste` (`Paste`) first for instant one-click or Enter-key pasting.
//! - Core actions: `Copy`, `Save`, plus up to 2 highest-relevance contextual actions (`<= 5` total).
//! - Sensitive Data Guard: sensitive selections ONLY allow `Copy` + `Mask` (never `Paste`, `QR`, `Translate`, or `Save`).

use crate::qr_encode::MAX_QR_INPUT_BYTES;
use crate::rich_preview::evaluate_math_preview;
use crate::role_tools::nearest_tailwind_color;
use crate::sensitive::detect_sensitive;
use crate::smart_chips::phone_to_whatsapp_url;
use crate::smart_content::{SmartKind, detect_smart_kind};

/// Maximum buttons ever shown in the floating selection bar (anti-clutter hard budget).
pub const MAX_SELECTION_BAR_ACTIONS: usize = 5;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SelectionActionId {
    Paste,
    Copy,
    PinSnippet,
    MaskCopy,
    OpenUrl,
    OpenWhatsApp,
    ShowQr,
    Translate,
    PasteComputed(String),
    DecodeJwt,
    DecodeBase64,
    FormatJson,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SelectionAction {
    pub id: SelectionActionId,
    pub icon: &'static str,
    pub label: String,
    pub is_accent: bool,
}

/// Resolves up to `MAX_SELECTION_BAR_ACTIONS` (5) actions for an active text selection.
/// Returns empty when `selected_text` is empty or whitespace-only.
pub fn resolve_selection_actions(
    selected_text: &str,
    clip_is_sensitive: bool,
) -> Vec<SelectionAction> {
    let trimmed = selected_text.trim();
    if trimmed.is_empty() {
        return Vec::new();
    }

    let sensitive = clip_is_sensitive || detect_sensitive(trimmed).is_some();
    if sensitive {
        return vec![
            SelectionAction {
                id: SelectionActionId::Copy,
                icon: "\u{E8C8}",
                label: "Copy".to_owned(),
                is_accent: false,
            },
            SelectionAction {
                id: SelectionActionId::MaskCopy,
                icon: "\u{ED1A}",
                label: "Mask".to_owned(),
                is_accent: true,
            },
        ];
    }

    let mut out = Vec::with_capacity(MAX_SELECTION_BAR_ACTIONS);
    out.push(SelectionAction {
        id: SelectionActionId::Paste,
        icon: "\u{E77F}",
        label: "Enter to paste".to_owned(),
        is_accent: true,
    });
    out.push(SelectionAction {
        id: SelectionActionId::Copy,
        icon: "\u{E8C8}",
        label: "Copy".to_owned(),
        is_accent: false,
    });
    out.push(SelectionAction {
        id: SelectionActionId::PinSnippet,
        icon: "\u{E8A5}",
        label: "Save".to_owned(),
        is_accent: false,
    });

    let can_qr = trimmed.len() <= MAX_QR_INPUT_BYTES;

    // Contextual priority (strictly max 2 extra actions -> total <= 5).
    if trimmed.starts_with("https://") || trimmed.starts_with("http://") {
        out.push(SelectionAction {
            id: SelectionActionId::OpenUrl,
            icon: "\u{E8A7}",
            label: "Open".to_owned(),
            is_accent: false,
        });
        if can_qr {
            out.push(SelectionAction {
                id: SelectionActionId::ShowQr,
                icon: "\u{ED14}",
                label: "QR".to_owned(),
                is_accent: false,
            });
        }
    } else if is_phone_selection(trimmed) && phone_to_whatsapp_url(trimmed).is_some() {
        out.push(SelectionAction {
            id: SelectionActionId::OpenWhatsApp,
            icon: "\u{E717}",
            label: "WA".to_owned(),
            is_accent: false,
        });
        if can_qr {
            out.push(SelectionAction {
                id: SelectionActionId::ShowQr,
                icon: "\u{ED14}",
                label: "QR".to_owned(),
                is_accent: false,
            });
        }
    } else if let Some(ans) = evaluate_math_preview(trimmed) {
        let clean = ans.trim_start_matches("= ").replace(',', "");
        out.push(SelectionAction {
            id: SelectionActionId::PasteComputed(clean),
            icon: "\u{E8EF}",
            label: ans,
            is_accent: false,
        });
    } else if let Some(bundle) = crate::unit_engine::resolve_standalone_conversion(
        trimmed,
        crate::unit_engine::UnitContext::default(),
    ) && let Some(first) = bundle.targets.first()
    {
        out.push(SelectionAction {
            id: SelectionActionId::PasteComputed(first.copy_value.clone()),
            icon: "\u{E8EF}",
            label: format!("= {}", first.display),
            is_accent: false,
        });
    } else if let Some(SmartKind::HexColor(rgb)) = detect_smart_kind(trimmed) {
        let tw = nearest_tailwind_color(rgb);
        out.push(SelectionAction {
            id: SelectionActionId::PasteComputed(tw.to_owned()),
            icon: "\u{E790}",
            label: tw.to_owned(),
            is_accent: false,
        });
    } else if matches!(detect_smart_kind(trimmed), Some(SmartKind::Jwt)) {
        out.push(SelectionAction {
            id: SelectionActionId::DecodeJwt,
            icon: "\u{E8D7}",
            label: "Decode".to_owned(),
            is_accent: false,
        });
    } else if matches!(detect_smart_kind(trimmed), Some(SmartKind::Json)) {
        out.push(SelectionAction {
            id: SelectionActionId::FormatJson,
            icon: "\u{E943}",
            label: "Pretty".to_owned(),
            is_accent: false,
        });
    } else if matches!(detect_smart_kind(trimmed), Some(SmartKind::Base64)) {
        out.push(SelectionAction {
            id: SelectionActionId::DecodeBase64,
            icon: "\u{E8D2}",
            label: "Decode".to_owned(),
            is_accent: false,
        });
    } else {
        out.push(SelectionAction {
            id: SelectionActionId::Translate,
            icon: "\u{E8C1}",
            label: "Translate".to_owned(),
            is_accent: false,
        });
        if can_qr {
            out.push(SelectionAction {
                id: SelectionActionId::ShowQr,
                icon: "\u{ED14}",
                label: "QR".to_owned(),
                is_accent: false,
            });
        }
    }

    out.truncate(MAX_SELECTION_BAR_ACTIONS);
    out
}

fn is_phone_selection(s: &str) -> bool {
    if !s
        .chars()
        .all(|c| c.is_ascii_digit() || matches!(c, '+' | '-' | ' '))
    {
        return false;
    }
    let digits: String = s.chars().filter(char::is_ascii_digit).collect();
    (10..=14).contains(&digits.len())
        && (s.starts_with("+62") || digits.starts_with("08") || digits.starts_with("628"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_contextual_actions_within_5_button_budget() {
        assert!(resolve_selection_actions("   ", false).is_empty());

        let url = resolve_selection_actions("https://clipvaz.dev/docs", false);
        assert_eq!(url.len(), 5);
        assert_eq!(url[0].id, SelectionActionId::Paste);
        assert_eq!(url[0].label, "Enter to paste");
        assert!(url[0].is_accent);
        assert!(url.iter().any(|a| a.id == SelectionActionId::OpenUrl));
        assert!(url.iter().any(|a| a.id == SelectionActionId::ShowQr));

        let phone = resolve_selection_actions("081234567890", false);
        assert_eq!(phone.len(), 5);
        assert_eq!(phone[0].id, SelectionActionId::Paste);
        assert!(
            phone
                .iter()
                .any(|a| a.id == SelectionActionId::OpenWhatsApp)
        );

        let math = resolve_selection_actions("145000 * 1.11", false);
        assert!(math.len() <= 5);
        assert_eq!(math[0].id, SelectionActionId::Paste);
        assert!(
            math.iter()
                .any(|a| a.id == SelectionActionId::PasteComputed("160950".to_owned()))
        );

        let color = resolve_selection_actions("#10B981", false);
        assert!(color.len() <= 5);
        assert!(color.iter().any(
            |a| matches!(a.id, SelectionActionId::PasteComputed(ref s) if s.contains("emerald"))
        ));

        let plain = resolve_selection_actions("Hello world from Clipvaz", false);
        assert_eq!(plain.len(), 5);
        assert_eq!(plain[0].id, SelectionActionId::Paste);
        assert!(plain.iter().any(|a| a.id == SelectionActionId::Translate));
        assert!(plain.iter().any(|a| a.id == SelectionActionId::ShowQr));
    }

    #[test]
    fn sensitive_selection_blocks_paste_qr_translate_and_save() {
        let sens = resolve_selection_actions("https://example.com", true);
        assert_eq!(sens.len(), 2);
        assert!(sens.iter().any(|a| a.id == SelectionActionId::Copy));
        assert!(sens.iter().any(|a| a.id == SelectionActionId::MaskCopy));
        assert!(!sens.iter().any(|a| a.id == SelectionActionId::Paste));
        assert!(!sens.iter().any(|a| a.id == SelectionActionId::ShowQr));
        assert!(!sens.iter().any(|a| a.id == SelectionActionId::Translate));
        assert!(!sens.iter().any(|a| a.id == SelectionActionId::PinSnippet));
    }
}
