//! Pure Smart-Card Dock Planner (`Single Source of Truth` for priority, parsed payload, and DIP height).
//! Zero Win32 dependencies so card precedence, defensive guards, and exact heights are unit-tested
//! without creating an `HWND`.

use clipvaz_core::finance_tools::FinanceRegion;
use clipvaz_core::rich_preview::{RichPreviewDoc, RichPreviewKind};
use clipvaz_core::type_registry::ImageDataUriInfo;
use clipvaz_core::unit_engine::UnitContext;

use crate::preview_cards::{
    CssVisualKind, RegexCardInfo, SvgCardInfo, TableConvertFmt, UrlQueryBreakdown, ValueCardCell,
};

/// Pure input snapshot for resolving the bottom Smart-Card Dock.
pub(crate) struct SmartCardInput<'a> {
    pub preview_text: &'a str,
    pub doc: Option<&'a RichPreviewDoc>,
    pub sensitive: bool,
    pub scratchpad_active: bool,
    pub redact_mode: bool,
    pub undo_action_label: Option<&'a str>,
    pub is_file_list: bool,
    pub file_raw: &'a str,
    pub active_convert_matches: bool,
    pub table_fmt: TableConvertFmt,
    pub table_transposed: bool,
    pub table_sort: Option<(usize, bool)>,
    pub finance_region: FinanceRegion,
    pub unit_ctx: UnitContext,
}

/// Already-parsed payload for the single winning Smart Card dock variant.
#[derive(Debug, Clone)]
pub(crate) enum SmartCardPayload {
    Undo {
        action_label: String,
    },
    ColorHarmony {
        rgb: u32,
    },
    UrlQueryParams {
        breakdown: UrlQueryBreakdown,
    },
    CurlActions,
    SvgInfo {
        info: SvgCardInfo,
    },
    RegexInfo {
        info: RegexCardInfo,
    },
    CssVisual {
        kind: CssVisualKind,
    },
    ImageDataUri {
        info: ImageDataUriInfo,
    },
    FileConvert,
    TableConvert {
        converted: String,
    },
    ValueGrid {
        cells: Vec<ValueCardCell>,
        is_css_unit: bool,
    },
}

/// Single winning Smart-Card Dock plan carrying both its parsed payload and exact DIP height.
#[derive(Debug, Clone)]
pub(crate) struct SmartCardPlan {
    pub payload: SmartCardPayload,
    pub height_dip: i32,
}

/// Resolves the Smart-Card Dock once using the canonical 11-branch priority cascade.
/// Both autofit height and dock paint consume this plan so priority and height can never drift.
pub(crate) fn resolve_smart_card_plan(input: &SmartCardInput<'_>) -> Option<SmartCardPlan> {
    if input.sensitive || input.scratchpad_active || input.redact_mode {
        return None;
    }

    // 0. In-Place Preview Undo Bar
    if let Some(action_label) = input.undo_action_label {
        return Some(SmartCardPlan {
            payload: SmartCardPayload::Undo {
                action_label: action_label.to_owned(),
            },
            height_dip: 40,
        });
    }

    // 0a. Color Harmonies Strip
    if input.doc.is_some_and(|d| d.kind == RichPreviewKind::Color)
        && let Some(rgb) = clipvaz_core::color::parse_any_color_rgb(input.preview_text)
    {
        return Some(SmartCardPlan {
            payload: SmartCardPayload::ColorHarmony { rgb },
            height_dip: 44,
        });
    }

    // 0b. Interactive URL Query Params Table
    if input.doc.is_some_and(|d| d.kind == RichPreviewKind::Url)
        && let Some(breakdown) = crate::preview_cards::parse_url_query_params(input.preview_text)
    {
        let rows = breakdown.params.len().min(4) as i32;
        return Some(SmartCardPlan {
            payload: SmartCardPayload::UrlQueryParams { breakdown },
            height_dip: 34 + rows * 20,
        });
    }

    // 0c. cURL Quick Converter Card
    if clipvaz_core::context_tools::is_curl_command(input.preview_text) {
        return Some(SmartCardPlan {
            payload: SmartCardPayload::CurlActions,
            height_dip: 38,
        });
    }

    // 0d. SVG Visual Metadata & Actions Card
    if let Some(info) = crate::preview_cards::parse_svg_card_info(input.preview_text) {
        return Some(SmartCardPlan {
            payload: SmartCardPayload::SvgInfo { info },
            height_dip: 58,
        });
    }

    // 0e. Regex Pattern Inspector Card
    if let Some(info) = crate::preview_cards::parse_regex_card_info(input.preview_text) {
        return Some(SmartCardPlan {
            payload: SmartCardPayload::RegexInfo { info },
            height_dip: 54,
        });
    }

    // 0f. CSS Gradient / Box-Shadow Preview Card
    if let Some(kind) = crate::preview_cards::detect_css_visual_card(input.preview_text) {
        return Some(SmartCardPlan {
            payload: SmartCardPayload::CssVisual { kind },
            height_dip: 46,
        });
    }

    // 0g. Image Data URI Card
    if let Some(info) = clipvaz_core::type_registry::parse_image_data_uri(input.preview_text) {
        return Some(SmartCardPlan {
            payload: SmartCardPayload::ImageDataUri { info },
            height_dip: 48,
        });
    }

    // 1. File / PDF Action Card
    if input.is_file_list && !input.file_raw.is_empty() {
        let extra_row = if input.active_convert_matches { 26 } else { 0 };
        return Some(SmartCardPlan {
            payload: SmartCardPayload::FileConvert,
            height_dip: 98 + extra_row,
        });
    }

    // 2. Tabular Converter Card
    if input
        .doc
        .is_some_and(|d| matches!(d.kind, RichPreviewKind::Table | RichPreviewKind::Csv))
        && let Some(mut tbl) = clipvaz_core::rich_table::detect_tsv_table(input.preview_text)
    {
        if let Some((col, asc)) = input.table_sort {
            tbl = clipvaz_core::rich_table::sort_table_by_column(&tbl, col, asc);
        }
        if input.table_transposed {
            tbl = clipvaz_core::rich_table::transpose_table(&tbl);
        }
        if let Some(converted) = input
            .table_fmt
            .convert_text(&clipvaz_core::rich_table::table_to_tsv(&tbl))
        {
            return Some(SmartCardPlan {
                payload: SmartCardPayload::TableConvert { converted },
                height_dip: 144,
            });
        }
    }

    // 3. Interactive 2-Column Value Grid
    let cells = crate::preview_cards::resolve_value_cards(
        input.preview_text,
        input.finance_region,
        input.unit_ctx,
    );
    if !cells.is_empty() {
        let rows = cells.len().div_ceil(2) as i32;
        let is_css_unit = crate::preview_cards::is_css_unit_text(input.preview_text);
        let tweak_h = if is_css_unit { 24 } else { 0 };
        return Some(SmartCardPlan {
            payload: SmartCardPayload::ValueGrid { cells, is_css_unit },
            height_dip: 14 + tweak_h + rows * 34,
        });
    }

    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn base_input<'a>(text: &'a str) -> SmartCardInput<'a> {
        SmartCardInput {
            preview_text: text,
            doc: None,
            sensitive: false,
            scratchpad_active: false,
            redact_mode: false,
            undo_action_label: None,
            is_file_list: false,
            file_raw: "",
            active_convert_matches: false,
            table_fmt: TableConvertFmt::Markdown,
            table_transposed: false,
            table_sort: None,
            finance_region: FinanceRegion::default(),
            unit_ctx: UnitContext::default(),
        }
    }

    #[test]
    fn defensive_guards_suppress_every_dock_card() {
        let mut inp = base_input("curl https://example.com");
        inp.sensitive = true;
        assert!(resolve_smart_card_plan(&inp).is_none());

        inp.sensitive = false;
        inp.scratchpad_active = true;
        assert!(resolve_smart_card_plan(&inp).is_none());

        inp.scratchpad_active = false;
        inp.redact_mode = true;
        assert!(resolve_smart_card_plan(&inp).is_none());
    }

    #[test]
    fn undo_preempts_color_and_all_other_cards() {
        let doc = clipvaz_core::rich_preview::build_rich_preview("#3b82f6", None, false);
        let mut inp = base_input("#3b82f6");
        inp.doc = doc.as_ref();
        inp.undo_action_label = Some("Uppercase");
        let plan = resolve_smart_card_plan(&inp).expect("undo plan");
        assert!(matches!(plan.payload, SmartCardPayload::Undo { .. }));
        assert_eq!(plan.height_dip, 40);

        inp.undo_action_label = None;
        let color_plan = resolve_smart_card_plan(&inp).expect("color plan");
        assert!(matches!(
            color_plan.payload,
            SmartCardPayload::ColorHarmony { rgb: 0x3B82F6 }
        ));
        assert_eq!(color_plan.height_dip, 44);
    }

    #[test]
    fn url_curl_svg_file_and_value_grid_heights_match_specs() {
        let url_text = "https://clipvaz.dev/?utm_source=x&a=1&b=2";
        let url_doc = clipvaz_core::rich_preview::build_rich_preview(url_text, None, false);
        let mut url_inp = base_input(url_text);
        url_inp.doc = url_doc.as_ref();
        let url_plan = resolve_smart_card_plan(&url_inp).expect("url plan");
        assert!(matches!(
            url_plan.payload,
            SmartCardPayload::UrlQueryParams { .. }
        ));
        assert_eq!(url_plan.height_dip, 34 + 3 * 20);

        let curl_plan = resolve_smart_card_plan(&base_input("curl -X GET https://api.test"))
            .expect("curl plan");
        assert!(matches!(curl_plan.payload, SmartCardPayload::CurlActions));
        assert_eq!(curl_plan.height_dip, 38);

        let mut file_inp = base_input(r"C:\docs\spec.pdf");
        file_inp.is_file_list = true;
        file_inp.file_raw = r"C:\docs\spec.pdf";
        assert_eq!(resolve_smart_card_plan(&file_inp).unwrap().height_dip, 98);
        file_inp.active_convert_matches = true;
        assert_eq!(resolve_smart_card_plan(&file_inp).unwrap().height_dip, 124);

        let fin_plan =
            resolve_smart_card_plan(&base_input("Rp 1.500.000")).expect("finance grid plan");
        assert!(matches!(
            fin_plan.payload,
            SmartCardPayload::ValueGrid { .. }
        ));
        assert!(fin_plan.height_dip > 14);
    }
}
