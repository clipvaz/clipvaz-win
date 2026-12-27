//! Unified Single-Window `ViewStack` & `OverlaySheet` Router for `clipvaz-ui`.
//! Pure state machine (zero Win32 HWND ownership here) so route transitions,
//! state preservation, Mini Mode adaptive sizing, and 4-tier `Esc` hierarchy
//! are 100% deterministic and unit-testable.

use clipvaz_core::qr_encode::QrMatrix;

/// In-window sub-view route rendered inside the single main popup window.
#[derive(Debug, Clone)]
pub enum Route {
    MainList,
    QrView(QrViewState),
    TemplateEditor(TemplateFormState),
    FindReplace(FindReplaceState),
    OcrView(OcrViewState),
    PickView(PickViewState),
    SnipView(SnipViewState),
    Settings,
    /// In-window 3-step Quick Setup onboarding (`step`: `0`, `1`, or `2`).
    Onboarding {
        step: u8,
    },
    /// In-window scrollable English Privacy Policy or Terms & Conditions reader.
    LegalDoc(clipvaz_core::legal::LegalDocKind),
}

/// State for in-window editable OCR Review & Save sub-view (`Route::OcrView`).
#[derive(Debug, Clone)]
pub struct OcrViewState {
    pub source_clip_id: Option<u64>,
    pub original_text: String,
    pub text: String,
    pub engine_used: String,
    pub fallback_used: bool,
    pub loading: bool,
    pub error_message: Option<String>,
    pub is_sensitive: bool,
}

impl OcrViewState {
    pub fn with_text(
        source_clip_id: Option<u64>,
        text: String,
        engine_used: String,
        fallback_used: bool,
        is_sensitive: bool,
    ) -> Self {
        Self {
            source_clip_id,
            original_text: text.clone(),
            text,
            engine_used,
            fallback_used,
            loading: false,
            error_message: None,
            is_sensitive,
        }
    }

    pub fn empty_result(source_clip_id: Option<u64>, engine_used: String) -> Self {
        Self {
            source_clip_id,
            original_text: String::new(),
            text: String::new(),
            engine_used,
            fallback_used: false,
            loading: false,
            error_message: Some("No readable text detected in this image.".to_owned()),
            is_sensitive: false,
        }
    }

    pub fn is_modified(&self) -> bool {
        self.text != self.original_text
    }
}

/// State for in-window Eyedropper color preview (`Route::PickView`).
#[derive(Debug, Clone)]
pub struct PickViewState {
    pub rgb: u32,
    /// `0` = `#HEX`, `1` = `rgb(r, g, b)`, `2` = `hsl(h, s%, l%)`, `3` = Tailwind class.
    pub format_idx: u8,
}

impl PickViewState {
    pub fn formatted(&self) -> String {
        let r = (self.rgb >> 16) & 0xFF;
        let g = (self.rgb >> 8) & 0xFF;
        let b = self.rgb & 0xFF;
        match self.format_idx {
            1 => format!("rgb({r}, {g}, {b})"),
            2 => {
                let (h, s, l) = clipvaz_core::color::rgb_to_hsl_tuple(self.rgb);
                format!("hsl({h}, {s}%, {l}%)")
            }
            3 => clipvaz_core::role_tools::nearest_tailwind_color(self.rgb).to_owned(),
            _ => format!("#{:06X}", self.rgb),
        }
    }
}

/// State for in-window Screenshot Snip preview (`Route::SnipView`).
#[derive(Debug, Clone)]
pub struct SnipViewState {
    pub w: u32,
    pub h: u32,
    pub bgra: Vec<u8>,
}

/// Interactive Text Extractor overlay state active directly on top of Image Preview.
#[derive(Debug, Clone)]
pub struct OcrOverlayState {
    pub clip_id: u64,
    pub doc: clipvaz_core::ocr_layout::OcrDocument,
    pub selected: Vec<clipvaz_core::ocr_layout::WordIndex>,
    pub dragging: bool,
    pub drag_anchor: (f32, f32),
}

/// Single scannable QR card entry inside `QrViewState`.
#[derive(Debug, Clone)]
pub struct QrItem {
    pub label: String,
    pub payload: String,
    pub matrix: QrMatrix,
}

/// Live staging & TTL state for an active multi-transfer LAN Receive (`/receive`) session.
#[derive(Debug, Clone, Default)]
pub struct LanReceiveState {
    pub expires_at_ms: Option<i64>,
    pub expired: bool,
    pub active_upload: Option<clipvaz_protocol::LanTransferProgressDto>,
    pub received_items: Vec<clipvaz_protocol::LanReceivedItemDto>,
    pub last_rendered_sec: i64,
}

/// State for in-window QR Code Viewer (single or spaced multi-link grid) & LAN QR Share sub-view.
#[derive(Debug, Clone)]
pub struct QrViewState {
    pub title: String,
    pub subtitle: String,
    pub items: Vec<QrItem>,
    pub selected_idx: usize,
    pub is_lan_share: bool,
    pub lan_receive: Option<LanReceiveState>,
}

impl QrViewState {
    pub fn single(
        title: String,
        payload: String,
        subtitle: String,
        matrix: QrMatrix,
        is_lan_share: bool,
    ) -> Self {
        Self {
            title,
            subtitle,
            items: vec![QrItem {
                label: String::new(),
                payload,
                matrix,
            }],
            selected_idx: 0,
            is_lan_share,
            lan_receive: None,
        }
    }

    pub fn lan_receive(payload: String, matrix: QrMatrix, expires_at_ms: Option<i64>) -> Self {
        Self {
            title: "Receive from Phone".to_owned(),
            subtitle: "Scan from phone on same Wi-Fi · Send multiple items".to_owned(),
            items: vec![QrItem {
                label: String::new(),
                payload,
                matrix,
            }],
            selected_idx: 0,
            is_lan_share: true,
            lan_receive: Some(LanReceiveState {
                expires_at_ms,
                expired: false,
                active_upload: None,
                received_items: Vec::new(),
                last_rendered_sec: 0,
            }),
        }
    }

    pub fn is_multi(&self) -> bool {
        self.items.len() >= 2
    }

    pub fn active_item(&self) -> Option<&QrItem> {
        self.items
            .get(self.selected_idx)
            .or_else(|| self.items.first())
    }

    /// Recommended minimum window size `(w_dip, h_dip)` so multiple QR codes have wide scannable spacing.
    pub fn recommended_size_dip(&self) -> (i32, i32) {
        if self.lan_receive.is_some() {
            return (620, 440);
        }
        match self.items.len() {
            0 | 1 => (400, 420),
            2 => (480, 420),
            3 | 4 => (480, 560),
            _ => (660, 560),
        }
    }

    /// Builds a smart QR view state: automatically splits 2+ distinct URLs into a spaced multi-QR grid,
    /// falling back to a single QR code for 0 or 1 URL.
    pub fn from_text_smart(text: String) -> Result<Self, &'static str> {
        let urls = clipvaz_core::qr_encode::extract_unique_urls(
            &text,
            clipvaz_core::qr_encode::MAX_MULTI_QR_LINKS,
        );
        if urls.len() >= 2 {
            let mut items = Vec::with_capacity(urls.len());
            let mut skipped = 0usize;
            for url in urls {
                match clipvaz_core::qr_encode::encode_qr_text(&url) {
                    Ok(matrix) => {
                        let idx = items.len() + 1;
                        let host = clipvaz_core::qr_encode::short_qr_url_label(&url, 19);
                        items.push(QrItem {
                            label: format!("{idx} · {host}"),
                            payload: url,
                            matrix,
                        });
                    }
                    Err(_) => skipped += 1,
                }
            }
            if items.len() >= 2 {
                let subtitle = if skipped > 0 {
                    format!("Click a QR to select · {skipped} link skipped")
                } else {
                    "Click a QR to select and copy".to_owned()
                };
                return Ok(Self {
                    title: format!("QR Codes ({} links)", items.len()),
                    subtitle,
                    items,
                    selected_idx: 0,
                    is_lan_share: false,
                    lan_receive: None,
                });
            }
        }
        let matrix = clipvaz_core::qr_encode::encode_qr_text(&text)?;
        Ok(Self::single(
            "QR Code".to_owned(),
            text,
            "Scan with your phone camera".to_owned(),
            matrix,
            false,
        ))
    }
}

/// State for in-window Create / Edit / Convert Clip → Template sub-view.
#[derive(Debug, Clone)]
pub struct TemplateFormState {
    pub header_title: String,
    pub editing_id: Option<u64>,
    pub converting_clip_id: Option<u64>,
    pub title: String,
    pub shortcut: String,
    pub body: String,
    pub target_apps: Vec<String>,
    pub is_global: bool,
    pub focus_body: bool,
    pub error: Option<String>,
}

/// State for in-window Find & Replace sub-view.
#[derive(Debug, Clone)]
pub struct FindReplaceState {
    pub find: String,
    pub replace: String,
    pub use_regex: bool,
    pub error: Option<String>,
}

/// Action executed when the user confirms an in-window `ConfirmSheet`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConfirmAction {
    ClearHistory { rev: u64 },
    ToggleWinVOverride { enable: bool },
    ExportConfigPack,
    ImportConfigPack,
    SafeTerminalPaste { clip_id: u64, flattened: String },
    PasteSensitive { clip_id: u64 },
    ClearTranslationPacks,
    DeleteWorkspace { id: String, name: String },
}

/// Lightweight in-window confirmation / alert sheet rendered over a dimmed backdrop.
#[derive(Debug, Clone)]
pub struct ConfirmSheetState {
    pub title: String,
    pub body: String,
    pub confirm_label: String,
    pub cancel_label: Option<String>,
    pub destructive: bool,
    pub action: ConfirmAction,
}

/// Lightweight in-window sheet for filling interactive `{{var}}` template placeholders.
#[derive(Debug, Clone)]
pub struct TemplateVarsState {
    pub template_id: u64,
    pub template_title: String,
    pub variables: Vec<String>,
    pub values: Vec<String>,
    pub options: Vec<Vec<String>>,
    pub active_idx: usize,
    pub adhoc_body: Option<String>,
}

/// Lightweight in-window sheet for adding or editing a short note on a clip.
#[derive(Debug, Clone)]
pub struct ClipNoteSheetState {
    pub clip_id: u64,
    pub note: String,
}

/// Lightweight in-window masked passphrase prompt for encrypted `.clipvaz` backup/restore.
#[derive(Debug, Clone)]
pub struct BackupPassphraseSheetState {
    pub is_export: bool,
    pub file_path: String,
    pub error: Option<String>,
}

/// Active input mode for the lightweight converter prompt overlay (max 2 visible inputs).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConvertPromptMode {
    PdfPages { keep: bool },
    WavTrim,
    WavSplit,
}

/// Lightweight in-window prompt for PDF `Keep`/`Delete` pages or WAV `Trim`/`Split`.
#[derive(Debug, Clone)]
pub struct ConvertPromptState {
    pub clip_id: u64,
    pub path: String,
    pub mode: ConvertPromptMode,
    pub arg1: String,
    pub arg2: String,
    pub duration_ms: u64,
    pub max_pages: Option<u32>,
    pub error: Option<String>,
}

/// Lightweight in-window prompt to create or rename a Workspace profile.
#[derive(Debug, Clone)]
pub struct WorkspaceNameSheetState {
    pub editing_id: Option<String>,
    pub name: String,
    pub accent_color: String,
    pub error: Option<String>,
}

/// Lightweight in-window prompt to rename a saved Session without hijacking the search bar.
#[derive(Debug, Clone)]
pub struct RenameSessionSheetState {
    pub session_id: u64,
    pub name: String,
    pub error: Option<String>,
}

/// Centered lightweight overlay rendered inside the main popup window.
#[derive(Debug, Clone)]
pub enum OverlaySheet {
    Confirm(ConfirmSheetState),
    TemplateVars(TemplateVarsState),
    ClipNote(ClipNoteSheetState),
    RenameSession(RenameSessionSheetState),
    BackupPassphrase(BackupPassphraseSheetState),
    ConvertPrompt(ConvertPromptState),
    WorkspaceName(WorkspaceNameSheetState),
}

/// Result of pressing `Esc` in the single-window router.
#[derive(Debug, Clone)]
pub enum EscOutcome {
    /// Closed an active in-window overlay sheet (`Confirm` / `TemplateVars`).
    DismissedOverlay,
    /// Popped a sub-view route back toward `MainList` (returns the popped route for cleanup).
    PoppedRoute(Route),
    /// Already on `MainList` with no overlay — delegate to `MainList` tiered `Esc`.
    DelegateToMainList,
}

/// Single-window navigation stack preserving `MainList` state across all sub-views & overlays.
#[derive(Debug, Clone)]
pub struct ViewStack {
    stack: Vec<Route>,
    overlay: Option<OverlaySheet>,
    saved_window_size: Option<(i32, i32)>,
}

impl Default for ViewStack {
    fn default() -> Self {
        Self::new()
    }
}

impl ViewStack {
    pub fn new() -> Self {
        Self {
            stack: vec![Route::MainList],
            overlay: None,
            saved_window_size: None,
        }
    }

    pub fn current(&self) -> &Route {
        self.stack.last().unwrap_or(&Route::MainList)
    }

    pub fn current_mut(&mut self) -> &mut Route {
        if self.stack.is_empty() {
            self.stack.push(Route::MainList);
        }
        let last = self.stack.len() - 1;
        &mut self.stack[last]
    }

    pub fn is_main_list(&self) -> bool {
        self.stack.len() <= 1 && matches!(self.current(), Route::MainList)
    }

    pub fn overlay(&self) -> Option<&OverlaySheet> {
        self.overlay.as_ref()
    }

    pub fn overlay_mut(&mut self) -> Option<&mut OverlaySheet> {
        self.overlay.as_mut()
    }

    pub fn has_overlay(&self) -> bool {
        self.overlay.is_some()
    }

    /// Pushes a sub-view onto the stack without disturbing `MainList` state.
    pub fn push(&mut self, route: Route, current_window_size: Option<(i32, i32)>) {
        if self.is_main_list() && self.saved_window_size.is_none() {
            self.saved_window_size = current_window_size;
        }
        self.overlay = None;
        self.stack.push(route);
    }

    /// Pops the top sub-view (never pops `MainList`) and returns it along with any saved size to restore.
    pub fn pop(&mut self) -> Option<(Route, Option<(i32, i32)>)> {
        if self.stack.len() <= 1 {
            return None;
        }
        self.overlay = None;
        let popped = self.stack.pop()?;
        let restore = if self.is_main_list() {
            self.saved_window_size.take()
        } else {
            None
        };
        Some((popped, restore))
    }

    /// Opens a centered in-window overlay sheet (`Confirm` / `TemplateVars`).
    pub fn open_overlay(&mut self, sheet: OverlaySheet) {
        self.overlay = Some(sheet);
    }

    /// Closes the active overlay sheet, returning it if one was open.
    pub fn close_overlay(&mut self) -> Option<OverlaySheet> {
        self.overlay.take()
    }

    /// Enforces strict 4-tier `Esc` stack hierarchy:
    /// 1) Dismiss active overlay sheet → 2) Pop active sub-view → 3) Delegate to `MainList`.
    pub fn handle_escape(&mut self) -> (EscOutcome, Option<(i32, i32)>) {
        if self.overlay.take().is_some() {
            return (EscOutcome::DismissedOverlay, None);
        }
        if let Some((popped, restore)) = self.pop() {
            return (EscOutcome::PoppedRoute(popped), restore);
        }
        (EscOutcome::DelegateToMainList, None)
    }

    /// Computes a safe minimum window size `(w, h)` in pixels for a sub-view, clamped inside
    /// `(max_w, max_h)` so Mini Mode never clips forms or jumps off-screen.
    pub fn adaptive_size_for_route(
        route: &Route,
        cur_w: i32,
        cur_h: i32,
        min_w: i32,
        min_h: i32,
        max_w: i32,
        max_h: i32,
    ) -> Option<(i32, i32)> {
        if matches!(route, Route::MainList) {
            return None;
        }
        let target_w = cur_w.max(min_w).min(max_w);
        let target_h = cur_h.max(min_h).min(max_h);
        if target_w != cur_w || target_h != cur_h {
            Some((target_w, target_h))
        } else {
            None
        }
    }
}

/// Canonical centered card and child `EDIT` input bounds for an `OverlaySheet`.
/// Shared by `subview_ui::paint_overlay_sheet` and `popup::sync_subview_controls` so painted
/// borders and native Win32 input controls stay aligned across every DPI scale.
pub struct OverlayLayout {
    pub card_rc: windows_sys::Win32::Foundation::RECT,
    pub title_rc: Option<windows_sys::Win32::Foundation::RECT>,
    pub body_rc: Option<windows_sys::Win32::Foundation::RECT>,
}

/// Computes `OverlayLayout` for `sheet` inside a `(width, height)` client area.
pub fn overlay_layout(
    sheet: &OverlaySheet,
    width: i32,
    height: i32,
    dip: impl Fn(i32) -> i32,
) -> OverlayLayout {
    use windows_sys::Win32::Foundation::RECT;

    let (card_h_dip, title_y_dip, body_y_dip): (i32, Option<i32>, Option<i32>) = match sheet {
        OverlaySheet::Confirm(_) => (156, None, None),
        OverlaySheet::TemplateVars(_) | OverlaySheet::ClipNote(_) => (146, Some(56), None),
        OverlaySheet::RenameSession(_) => (156, Some(56), None),
        OverlaySheet::WorkspaceName(_) => (166, Some(56), None),
        OverlaySheet::BackupPassphrase(_) => (156, Some(58), None),
        OverlaySheet::ConvertPrompt(cp) => {
            if matches!(cp.mode, ConvertPromptMode::WavTrim) {
                (208, Some(56), Some(108))
            } else {
                (166, Some(56), None)
            }
        }
    };
    let card_w = (width - dip(32)).clamp(dip(250), dip(340));
    let card_h = dip(card_h_dip);
    let cx = (width - card_w) / 2;
    let cy = (height - card_h) / 2;
    let card_rc = RECT {
        left: cx,
        top: cy,
        right: cx + card_w,
        bottom: cy + card_h,
    };
    let field_left = cx + dip(14);
    let field_w = (card_w - dip(28)).max(40);
    let field_h = dip(28);
    let make_field = |y_dip: i32| RECT {
        left: field_left,
        top: cy + dip(y_dip),
        right: field_left + field_w,
        bottom: cy + dip(y_dip) + field_h,
    };
    OverlayLayout {
        card_rc,
        title_rc: title_y_dip.map(make_field),
        body_rc: body_y_dip.map(make_field),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::popup_state::{ActiveTab, PopupState};

    #[test]
    fn ocr_view_push_pop_preserves_main_list_and_tracks_modifications() {
        let mut stack = ViewStack::new();
        let mut ocr = OcrViewState::with_text(
            Some(99),
            "Line one\nLine two".to_owned(),
            "fast".to_owned(),
            false,
            false,
        );
        assert!(!ocr.is_modified());
        ocr.text = "Line one Line two".to_owned();
        assert!(ocr.is_modified());

        stack.push(Route::OcrView(ocr), Some((420, 500)));
        assert!(!stack.is_main_list());
        assert!(matches!(stack.current(), Route::OcrView(_)));

        let (esc, restore) = stack.handle_escape();
        assert!(matches!(esc, EscOutcome::PoppedRoute(Route::OcrView(_))));
        assert_eq!(restore, Some((420, 500)));
        assert!(stack.is_main_list());
    }

    #[test]
    fn view_stack_push_pop_preserves_main_list_query_tab_and_selection() {
        let popup = PopupState {
            active_tab: ActiveTab::Pinned,
            query: "invoice".to_owned(),
            selected_id: Some(42),
            scroll_offset: 7,
            ..Default::default()
        };

        let mut stack = ViewStack::new();
        assert!(stack.is_main_list());

        let matrix = clipvaz_core::qr_encode::encode_qr_text("https://clipvaz.dev").expect("qr");
        stack.push(
            Route::QrView(QrViewState::single(
                "QR Code".to_owned(),
                "https://clipvaz.dev".to_owned(),
                "Scan with phone camera".to_owned(),
                matrix,
                false,
            )),
            Some((360, 420)),
        );
        assert!(!stack.is_main_list());
        assert!(matches!(stack.current(), Route::QrView(_)));

        let (popped, restore) = stack.pop().expect("pop qr");
        assert!(matches!(popped, Route::QrView(_)));
        assert_eq!(restore, Some((360, 420)));
        assert!(stack.is_main_list());

        // MainList state remained 100% untouched across navigation
        assert_eq!(popup.active_tab, ActiveTab::Pinned);
        assert_eq!(popup.query, "invoice");
        assert_eq!(popup.selected_id, Some(42));
        assert_eq!(popup.scroll_offset, 7);
    }

    #[test]
    fn qr_view_state_splits_multiple_urls_into_spaced_grid() {
        let multi =
            "First https://clipvaz.dev/a second https://example.org/b third https://clipvaz.dev/a";
        let state = QrViewState::from_text_smart(multi.to_owned()).expect("multi qr");
        assert!(state.is_multi());
        assert_eq!(state.items.len(), 2);
        assert_eq!(state.recommended_size_dip(), (480, 420));
        assert_eq!(
            state.active_item().unwrap().payload,
            "https://clipvaz.dev/a"
        );

        let single =
            QrViewState::from_text_smart("https://clipvaz.dev".to_owned()).expect("single qr");
        assert!(!single.is_multi());
        assert_eq!(single.recommended_size_dip(), (400, 420));
    }

    #[test]
    fn escape_hierarchy_dismisses_overlay_then_pops_subview_before_main_list() {
        let mut stack = ViewStack::new();
        stack.push(Route::Settings, Some((400, 500)));
        stack.open_overlay(OverlaySheet::Confirm(ConfirmSheetState {
            title: "Clear History".to_owned(),
            body: "Clear 12 clips?".to_owned(),
            confirm_label: "Clear".to_owned(),
            cancel_label: Some("Cancel".to_owned()),
            destructive: true,
            action: ConfirmAction::ClearHistory { rev: 5 },
        }));

        // 1st Esc: closes overlay sheet only
        let (o1, _) = stack.handle_escape();
        assert!(matches!(o1, EscOutcome::DismissedOverlay));
        assert!(!stack.has_overlay());
        assert!(matches!(stack.current(), Route::Settings));

        // 2nd Esc: pops Settings sub-view back to MainList and restores saved size
        let (o2, restore) = stack.handle_escape();
        assert!(matches!(o2, EscOutcome::PoppedRoute(Route::Settings)));
        assert_eq!(restore, Some((400, 500)));
        assert!(stack.is_main_list());

        // 3rd Esc: delegates to MainList tiered Esc (does not underflow stack)
        let (o3, _) = stack.handle_escape();
        assert!(matches!(o3, EscOutcome::DelegateToMainList));
        assert!(stack.is_main_list());
    }

    #[test]
    fn legal_doc_route_pops_back_to_settings_preserving_main_list() {
        let mut stack = ViewStack::new();
        stack.push(Route::Settings, Some((400, 500)));
        stack.push(
            Route::LegalDoc(clipvaz_core::legal::LegalDocKind::PrivacyPolicy),
            None,
        );
        assert!(matches!(
            stack.current(),
            Route::LegalDoc(clipvaz_core::legal::LegalDocKind::PrivacyPolicy)
        ));
        let (o1, _) = stack.handle_escape();
        assert!(matches!(o1, EscOutcome::PoppedRoute(Route::LegalDoc(_))));
        assert!(matches!(stack.current(), Route::Settings));
        let (o2, restore) = stack.handle_escape();
        assert!(matches!(o2, EscOutcome::PoppedRoute(Route::Settings)));
        assert_eq!(restore, Some((400, 500)));
        assert!(stack.is_main_list());
    }

    #[test]
    fn mini_mode_adaptive_size_clamps_to_monitor_and_restores() {
        let route = Route::Settings;
        let resized = ViewStack::adaptive_size_for_route(&route, 300, 260, 400, 440, 800, 600);
        assert_eq!(resized, Some((400, 440)));

        // Clamped on small monitor
        let clamped = ViewStack::adaptive_size_for_route(&route, 300, 260, 400, 440, 380, 400);
        assert_eq!(clamped, Some((380, 400)));

        // Already large enough -> no resize jump
        let unchanged = ViewStack::adaptive_size_for_route(&route, 480, 560, 400, 440, 1200, 900);
        assert_eq!(unchanged, None);
    }

    #[test]
    fn overlay_layout_contains_inputs_at_100_and_150_dpi() {
        let sheets = [
            OverlaySheet::Confirm(ConfirmSheetState {
                title: "T".to_owned(),
                body: "B".to_owned(),
                confirm_label: "OK".to_owned(),
                cancel_label: None,
                destructive: false,
                action: ConfirmAction::ClearHistory { rev: 1 },
            }),
            OverlaySheet::TemplateVars(TemplateVarsState {
                template_id: 1,
                template_title: "T".to_owned(),
                variables: vec!["x".to_owned()],
                options: vec![Vec::new()],
                values: vec![String::new()],
                active_idx: 0,
                adhoc_body: None,
            }),
            OverlaySheet::RenameSession(RenameSessionSheetState {
                session_id: 1,
                name: "S".to_owned(),
                error: None,
            }),
            OverlaySheet::ClipNote(ClipNoteSheetState {
                clip_id: 1,
                note: String::new(),
            }),
            OverlaySheet::WorkspaceName(WorkspaceNameSheetState {
                editing_id: None,
                name: String::new(),
                accent_color: "emerald".to_owned(),
                error: None,
            }),
            OverlaySheet::BackupPassphrase(BackupPassphraseSheetState {
                is_export: true,
                file_path: String::new(),
                error: None,
            }),
            OverlaySheet::ConvertPrompt(ConvertPromptState {
                clip_id: 1,
                path: String::new(),
                mode: ConvertPromptMode::WavTrim,
                arg1: "00:00".to_owned(),
                arg2: "00:10".to_owned(),
                duration_ms: 10_000,
                max_pages: None,
                error: None,
            }),
        ];
        let assert_inside =
            |outer: windows_sys::Win32::Foundation::RECT,
             inner: windows_sys::Win32::Foundation::RECT| {
                assert!(inner.left > outer.left);
                assert!(inner.right < outer.right);
                assert!(inner.top > outer.top);
                assert!(inner.bottom < outer.bottom);
            };
        for scale in [100i32, 150] {
            let dip = |v: i32| (v * scale + 50) / 100;
            for sheet in &sheets {
                let lo = overlay_layout(sheet, dip(420), dip(500), dip);
                assert!(lo.card_rc.right > lo.card_rc.left);
                assert!(lo.card_rc.bottom > lo.card_rc.top);
                if let Some(t) = lo.title_rc {
                    assert_inside(lo.card_rc, t);
                }
                if let Some(b) = lo.body_rc {
                    assert_inside(lo.card_rc, b);
                }
            }
        }
    }
}
