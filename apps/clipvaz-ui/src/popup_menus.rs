//! Re-entrant-safe Win32 context menus and safe-paste dispatch for `clipvaz-ui`.
//! Drops all `RefCell` borrows before `TrackPopupMenuEx`, `MessageBoxW`, or `ShowWindow`.

use std::cell::RefCell;
use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use std::ptr::null_mut;

use clipvaz_core::rich_table::{
    detect_tsv_table, html_to_markdown, table_to_csv, table_to_csv_semicolon, table_to_json,
    table_to_markdown, table_to_sql_in,
};
use clipvaz_core::smart_content::{TransformOp, apply_transform};
use clipvaz_core::structured_extract::{StructuredExtraction, extract_structured_parts};
use clipvaz_protocol::{CaptureMode, InsertionState, WireClipKind, WireErrorCode};
use windows_sys::Win32::Foundation::HWND;
use windows_sys::Win32::System::DataExchange::GetClipboardSequenceNumber;
use windows_sys::Win32::UI::Controls::Dialogs::{
    GetOpenFileNameW, GetSaveFileNameW, OFN_FILEMUSTEXIST, OFN_NOCHANGEDIR, OFN_OVERWRITEPROMPT,
    OFN_PATHMUSTEXIST, OPENFILENAMEW,
};
use windows_sys::Win32::UI::Shell::ShellExecuteW;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    PostMessageW, SW_HIDE, SW_SHOWNORMAL, SetForegroundWindow, SetTimer, ShowWindow, WM_CLOSE,
};
use windows_sys::core::w;

use crate::fluent_menu::{MenuItem, show_fluent_menu};
use crate::ipc_client::{ClientError, DaemonClient, StartTranslateReply};
use crate::popup::{BgOpOutcome, PasteAction, WindowCtx};
use crate::popup_chrome::show_non_focus_toast;
use crate::popup_layout::is_image_file_clip;
use crate::popup_state::{ActiveTab, flatten_for_terminal_shell, normalize_plain_text};

/// Ephemeral per-menu command table mapping Win32/Fluent 1-based handles directly to typed actions.
/// Eliminates global `MENU_*` magic integers (`0` remains non-selectable / cancel).
struct MenuCommandTable<T> {
    entries: Vec<T>,
}

impl<T> Default for MenuCommandTable<T> {
    fn default() -> Self {
        Self {
            entries: Vec::new(),
        }
    }
}

impl<T> MenuCommandTable<T> {
    fn register(&mut self, action: T) -> usize {
        self.entries.push(action);
        self.entries.len()
    }

    fn take(mut self, cmd: usize) -> Option<T> {
        cmd.checked_sub(1)
            .and_then(|idx| (idx < self.entries.len()).then(|| self.entries.swap_remove(idx)))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SessionMenuCmd {
    Open,
    KeepTop,
    Rename,
    Delete,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TemplateMenuCmd {
    Use,
    KeepTop,
    Edit,
    Delete,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WorkspaceMenuCmd {
    Switch(usize),
    CleanToggle,
    CleanPins,
    Add,
    Rename,
    Color,
    DeleteMove,
    Manage,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ItemMenuCmd {
    Core(clipvaz_core::context_menu::MenuActionId),
    TranslateTo(usize),
    MoveToWorkspace(usize),
    ExtractValue(usize),
    PasteFormat(usize),
    ClipNote,
    SendToPhoneLan,
}

/// Pure renderer converting `clipvaz_core::context_menu::MenuSection` into Fluent `MenuItem`s.
/// Inserts `MenuItem::Separator` strictly between non-empty sections (zero double/trailing dividers)
/// and flattens `Translate` into a single 1-level submenu with the most recently chosen language on top.
fn render_resolved_sections(
    sections: &[clipvaz_core::context_menu::MenuSection],
    preferred_lang: &str,
    ws_move_sub: &[MenuItem],
    cmds: &mut MenuCommandTable<ItemMenuCmd>,
) -> Vec<MenuItem> {
    let mut out: Vec<MenuItem> = Vec::new();
    for sec in sections {
        let mut sec_items = Vec::new();
        for entry in &sec.entries {
            if let Some(item) = render_resolved_entry(entry, preferred_lang, ws_move_sub, cmds) {
                sec_items.push(item);
            }
        }
        if !sec_items.is_empty() {
            if !out.is_empty() && !matches!(out.last(), Some(MenuItem::Separator)) {
                out.push(MenuItem::Separator);
            }
            out.extend(sec_items);
        }
    }
    while matches!(out.last(), Some(MenuItem::Separator)) {
        out.pop();
    }
    out
}

/// Validates `url` via `validate_safe_source_ref` (`http://`/`https://` only, no control chars)
/// before launching the OS handler via `ShellExecuteW`.
fn open_safe_url(url: &str) -> bool {
    let Some(safe_url) = clipvaz_core::rich_table::validate_safe_source_ref(url) else {
        return false;
    };
    let wide_url: Vec<u16> = OsStr::new(&safe_url)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let res = unsafe {
        ShellExecuteW(
            null_mut(),
            w!("open"),
            wide_url.as_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            SW_SHOWNORMAL,
        )
    };
    (res as isize) > 32
}

/// Returns supported translation languages ordered with `preferred_code` pinned at the very top.
fn ordered_translation_languages(
    preferred_code: &str,
) -> Vec<(usize, &'static clipvaz_core::translation::LanguageInfo)> {
    let mut list: Vec<(usize, &'static clipvaz_core::translation::LanguageInfo)> =
        clipvaz_core::translation::SUPPORTED_LANGUAGES
            .iter()
            .enumerate()
            .collect();
    if let Some(pos) = list
        .iter()
        .position(|(_, lang)| lang.code.eq_ignore_ascii_case(preferred_code))
    {
        let top = list.remove(pos);
        list.insert(0, top);
    }
    list
}

fn render_resolved_entry(
    entry: &clipvaz_core::context_menu::MenuEntry,
    preferred_lang: &str,
    ws_move_sub: &[MenuItem],
    cmds: &mut MenuCommandTable<ItemMenuCmd>,
) -> Option<MenuItem> {
    use clipvaz_core::context_menu::{MenuActionId, MenuEntryKind};
    match &entry.kind {
        MenuEntryKind::Submenu(children) => {
            // Flatten nested TranslateToSubmenu into a single 1-level submenu (fluent_menu supports 1 level).
            let mut sub: Vec<MenuItem> = Vec::new();
            for child in children {
                if matches!(
                    child.kind,
                    MenuEntryKind::Action(MenuActionId::TranslateToSubmenu)
                ) {
                    if !sub.is_empty() {
                        sub.push(MenuItem::Separator);
                    }
                    for (idx, lang) in ordered_translation_languages(preferred_lang) {
                        sub.push(
                            MenuItem::action(
                                cmds.register(ItemMenuCmd::TranslateTo(idx)),
                                format!("{} ({})", lang.display_name, lang.code),
                            )
                            .checked(lang.code.eq_ignore_ascii_case(preferred_lang)),
                        );
                    }
                } else if let Some(rendered) =
                    render_resolved_entry(child, preferred_lang, ws_move_sub, cmds)
                {
                    sub.push(rendered);
                }
            }
            (!sub.is_empty()).then(|| MenuItem::submenu(entry.label.clone(), entry.icon, sub))
        }
        MenuEntryKind::Action(MenuActionId::TranslateToSubmenu) => {
            let lang_items: Vec<MenuItem> = ordered_translation_languages(preferred_lang)
                .into_iter()
                .map(|(idx, lang)| {
                    MenuItem::action(
                        cmds.register(ItemMenuCmd::TranslateTo(idx)),
                        format!("{} ({})", lang.display_name, lang.code),
                    )
                    .checked(lang.code.eq_ignore_ascii_case(preferred_lang))
                })
                .collect();
            Some(MenuItem::submenu(
                entry.label.clone(),
                entry.icon,
                lang_items,
            ))
        }
        MenuEntryKind::Action(MenuActionId::MoveToWorkspaceSubmenu) => (!ws_move_sub.is_empty())
            .then(|| MenuItem::submenu(entry.label.clone(), entry.icon, ws_move_sub.to_vec())),
        MenuEntryKind::Action(id) => {
            let cmd = cmds.register(ItemMenuCmd::Core(*id));
            let mut m = MenuItem::action(cmd, entry.label.clone());
            if let Some(icon) = entry.icon {
                m = m.with_icon(icon);
            }
            if let Some(sc) = entry.shortcut {
                m = m.with_shortcut(sc);
            }
            if entry.checked {
                m = m.checked(true);
            }
            if entry.destructive {
                m = m.destructive();
            }
            Some(m)
        }
    }
}

/// Opens the session right-click Fluent 2 flyout menu with NO `RefCell` borrow held across modal display.
pub(crate) fn show_session_menu_reentrant_safe(
    cell: &RefCell<WindowCtx>,
    session_id: u64,
    screen_x: i32,
    screen_y: i32,
) -> Option<HWND> {
    let (hwnd, dpi, dark, palette, items, cmds) = {
        let mut ctx = cell.borrow_mut();
        let is_top = ctx.is_session_top(session_id);
        let is_id = ctx.state.is_id();
        let keep_label = match (is_top, is_id) {
            (true, false) => "Remove from Top",
            (true, true) => "Lepas dari Atas",
            (false, false) => "Keep at Top",
            (false, true) => "Tahan di Atas",
        };
        let mut cmds = MenuCommandTable::default();
        let items = vec![
            MenuItem::action(cmds.register(SessionMenuCmd::Open), "Open")
                .with_icon("\u{E8E5}")
                .with_shortcut("Enter"),
            MenuItem::action(cmds.register(SessionMenuCmd::KeepTop), keep_label)
                .with_icon("\u{E898}")
                .checked(is_top),
            MenuItem::action(cmds.register(SessionMenuCmd::Rename), "Rename")
                .with_icon("\u{E8AC}")
                .with_shortcut("F2"),
            MenuItem::Separator,
            MenuItem::action(cmds.register(SessionMenuCmd::Delete), "Delete")
                .with_icon("\u{E74D}")
                .with_shortcut("Del")
                .destructive(),
        ];
        ctx.in_menu = true;
        (
            ctx.hwnd,
            ctx.effective_dpi(),
            ctx.dark,
            ctx.palette,
            items,
            cmds,
        )
    };
    let cmd = show_fluent_menu(hwnd, screen_x, screen_y, dpi, dark, palette, items);
    let mut ctx = cell.borrow_mut();
    ctx.in_menu = false;
    match cmds.take(cmd) {
        Some(SessionMenuCmd::Open) => {
            ctx.open_session(session_id);
            None
        }
        Some(SessionMenuCmd::KeepTop) => {
            ctx.toggle_session_top(session_id);
            None
        }
        Some(SessionMenuCmd::Rename) => ctx.begin_rename_session(session_id),
        Some(SessionMenuCmd::Delete) => {
            ctx.state.selected_session_id = Some(session_id);
            ctx.delete_selected_session();
            None
        }
        None => None,
    }
}

/// Opens the item Fluent 2 flyout menu with NO `RefCell` borrow held across modal display.
pub(crate) fn show_item_menu_reentrant_safe(
    cell: &RefCell<WindowCtx>,
    screen_x: i32,
    screen_y: i32,
) -> Option<PasteAction> {
    let (
        hwnd,
        dpi,
        dark,
        palette,
        item_id,
        source_app,
        source_ref,
        extracted_values,
        clip_formats,
        items,
        cmds,
    ) = {
        let mut ctx = cell.borrow_mut();
        let item = ctx.state.selected_item()?.clone();
        let source_app = item.source_app.clone();
        let source_ref = item
            .source_ref
            .as_deref()
            .and_then(clipvaz_core::rich_table::validate_safe_source_ref);
        let full_probe = if !item.is_sensitive {
            ctx.client
                .as_mut()
                .and_then(|c| c.get_clip_body(item.id).ok())
                .filter(|b| !b.is_empty())
                .unwrap_or_else(|| item.preview.clone())
        } else {
            String::new()
        };
        let mut extracted_values: Vec<String> = Vec::new();
        let structured_opt = if !item.is_sensitive
            && matches!(
                item.kind,
                WireClipKind::Text | WireClipKind::RichText | WireClipKind::Table
            ) {
            extract_structured_parts(&full_probe)
        } else {
            None
        };

        let first_file_path = if item.kind == WireClipKind::FileList {
            ctx.client
                .as_mut()
                .and_then(|c| c.get_clip_body(item.id).ok())
                .and_then(|b| b.lines().next().map(str::to_owned))
        } else {
            None
        };
        let is_pdf_file = first_file_path
            .as_deref()
            .is_some_and(|p| p.to_ascii_lowercase().ends_with(".pdf"));
        let file_exists = if let Some(ref p) = first_file_path {
            std::path::Path::new(p).exists()
        } else if clipvaz_core::context_tools::is_text_file_path(&full_probe) {
            std::path::Path::new(full_probe.trim().trim_matches('"')).exists()
        } else {
            true
        };
        let shift_insert_enabled = if let Some(ref app) = source_app {
            let shift_apps = ctx
                .client
                .as_mut()
                .and_then(|c| c.get_shift_insert_apps().ok())
                .unwrap_or_default();
            let app_lower = app.to_ascii_lowercase();
            shift_apps.iter().any(|a| a == &app_lower)
        } else {
            false
        };

        let menu_kind = crate::popup_state::wire_to_core_kind(item.kind);
        let is_img_item =
            !item.is_sensitive && (item.kind == WireClipKind::Image || is_image_file_clip(&item));
        let has_qr = ctx.detected_qr_for(item.id, is_img_item).is_some();
        let default_resize_max_dim = ctx
            .client
            .as_mut()
            .and_then(|c| c.get_media_tools_settings().ok())
            .map(|m| m.default_max_dim)
            .unwrap_or(clipvaz_core::image_dib::DEFAULT_IMAGE_RESIZE_MAX_DIM);
        let menu_ctx = clipvaz_core::context_menu::MenuClipContext {
            kind: menu_kind,
            text: &full_probe,
            is_sensitive: item.is_sensitive,
            is_pinned: item.pinned,
            in_queue: ctx.state.queue.position_of(item.id).is_some(),
            in_session_view: ctx.state.active_session.is_some(),
            is_global: item.is_global,
            is_image_file: is_image_file_clip(&item),
            is_pdf_file,
            file_exists,
            has_source_ref: source_ref.is_some(),
            source_app: source_app.as_deref(),
            shift_insert_enabled,
            ocr_available: true,
            qr_available: has_qr,
        };
        let sections = clipvaz_core::context_menu::resolve_context_menu(
            &menu_ctx,
            clipvaz_core::context_menu::MenuTargetContext {
                is_terminal: ctx.target_is_terminal,
            },
            clipvaz_core::context_menu::MenuSettingsContext {
                translate_enabled: true,
                ai_enabled: false,
                finance_region: ctx.finance_region,
                default_resize_max_dim,
                workspace_count: ctx.workspaces.len().max(1),
            },
        );
        let preferred_lang = ctx.last_translate_lang.clone();
        let mut cmds = MenuCommandTable::default();
        let ws_move_sub: Vec<MenuItem> = if ctx.workspaces.len() > 1 {
            ctx.workspaces
                .iter()
                .enumerate()
                .filter(|(_, w)| w.id != item.workspace_id)
                .take(5)
                .map(|(idx, w)| {
                    MenuItem::action(
                        cmds.register(ItemMenuCmd::MoveToWorkspace(idx)),
                        w.name.clone(),
                    )
                })
                .collect()
        } else {
            Vec::new()
        };
        let mut items =
            render_resolved_sections(&sections, &preferred_lang, &ws_move_sub, &mut cmds);

        if let Some(structured) = structured_opt {
            let mut ext_items = Vec::new();
            let sub_title = match structured {
                StructuredExtraction::LabeledFields(fields) => {
                    for (idx, f) in fields.into_iter().take(16).enumerate() {
                        let preview: String = f.value.chars().take(24).collect();
                        ext_items.push(MenuItem::action(
                            cmds.register(ItemMenuCmd::ExtractValue(idx)),
                            format!("{}: {preview}", f.label),
                        ));
                        extracted_values.push(f.value);
                    }
                    "Extract Field"
                }
                StructuredExtraction::TableColumns { headers, columns } => {
                    for (idx, (hdr, col_val)) in
                        headers.into_iter().zip(columns).take(16).enumerate()
                    {
                        ext_items.push(MenuItem::action(
                            cmds.register(ItemMenuCmd::ExtractValue(idx)),
                            format!("Col {}: {hdr}", idx + 1),
                        ));
                        extracted_values.push(col_val);
                    }
                    "Extract Column"
                }
            };
            if !ext_items.is_empty() {
                let insert_at = items
                    .iter()
                    .position(|m| matches!(m, MenuItem::Separator))
                    .unwrap_or(items.len());
                items.insert(
                    insert_at,
                    MenuItem::submenu(sub_title, Some("\u{E80A}"), ext_items),
                );
            }
        }

        let mut trailing_items: Vec<MenuItem> = Vec::new();
        if !item.is_sensitive {
            let existing_note = ctx
                .client
                .as_mut()
                .and_then(|c| c.get_clip_note(item.id).ok())
                .unwrap_or_default();
            let note_lbl = if existing_note.trim().is_empty() {
                "Add Label…"
            } else {
                "Edit Label…"
            };
            trailing_items.push(
                MenuItem::action(cmds.register(ItemMenuCmd::ClipNote), note_lbl)
                    .with_icon("\u{E70B}"),
            );
        }

        let clip_formats = if !item.is_sensitive {
            ctx.client
                .as_mut()
                .and_then(|c| c.list_clip_formats(item.id).ok())
                .unwrap_or_default()
        } else {
            Vec::new()
        };
        if clip_formats.len() >= 2 {
            let fmt_items: Vec<MenuItem> = clip_formats
                .iter()
                .take(8)
                .enumerate()
                .map(|(i, tag)| {
                    let lbl = match tag.as_str() {
                        "text/plain" => "Plain Text",
                        "HTML Format" => "Formatted Text (HTML)",
                        "Rich Text Format" => "Rich Text (RTF)",
                        "image/svg+xml" => "Vector (SVG)",
                        "image/png" => "Image (PNG)",
                        other => other,
                    };
                    MenuItem::action(cmds.register(ItemMenuCmd::PasteFormat(i)), lbl)
                })
                .collect();
            trailing_items.push(MenuItem::submenu(
                "Paste as Format",
                Some("\u{E77F}"),
                fmt_items,
            ));
        }

        if !item.is_sensitive && item.kind != WireClipKind::Image {
            trailing_items.push(
                MenuItem::action(cmds.register(ItemMenuCmd::SendToPhoneLan), "Send to Phone")
                    .with_icon("\u{ED14}"),
            );
        }

        // Always insert extra items BEFORE Delete so destructive action stays anchored at the bottom.
        if !trailing_items.is_empty() {
            let insert_at = items
                .iter()
                .rposition(|m| {
                    matches!(
                        m,
                        MenuItem::Action {
                            destructive: true,
                            ..
                        }
                    )
                })
                .unwrap_or(items.len());
            items.splice(insert_at..insert_at, trailing_items);
        }

        ctx.hide_preview();
        ctx.in_menu = true;
        (
            ctx.hwnd,
            ctx.effective_dpi(),
            ctx.dark,
            ctx.palette,
            item.id,
            source_app,
            source_ref,
            extracted_values,
            clip_formats,
            items,
            cmds,
        )
    };
    let raw_cmd = show_fluent_menu(hwnd, screen_x, screen_y, dpi, dark, palette, items);
    let chosen_cmd = cmds.take(raw_cmd);
    let Some(chosen_cmd) = chosen_cmd else {
        cell.borrow_mut().in_menu = false;
        return None;
    };
    if let ItemMenuCmd::PasteFormat(fmt_idx) = chosen_cmd
        && let Some(tag) = clip_formats.get(fmt_idx).cloned()
    {
        let (preview_hwnd, thwnd, tpid, seq, mini_mode) = {
            let mut ctx = cell.borrow_mut();
            ctx.in_menu = true;
            (
                ctx.preview_hwnd,
                ctx.target_hwnd,
                ctx.target_pid,
                ctx.observed_sequence,
                ctx.state.mini_mode,
            )
        };
        unsafe {
            if !preview_hwnd.is_null() {
                ShowWindow(preview_hwnd, SW_HIDE);
            }
            if thwnd != 0 {
                SetForegroundWindow(thwnd as HWND);
            }
            if !mini_mode {
                ShowWindow(hwnd, SW_HIDE);
            }
        }
        let mut ctx = cell.borrow_mut();
        ctx.in_menu = false;
        if let Some(client) = ctx.client.as_mut() {
            let friendly = match tag.as_str() {
                "text/plain" => "Plain Text",
                "HTML Format" => "Formatted Text",
                "Rich Text Format" => "Rich Text",
                "image/svg+xml" => "Vector (SVG)",
                "image/png" => "Image",
                other => other,
            };
            match client.paste_clip_format(item_id, &tag, thwnd, tpid, seq) {
                Ok(status) if status.insertion == InsertionState::Full => {
                    ctx.state.notice = Some(format!("Pasted as {friendly}"));
                }
                Ok(_) => {
                    ctx.state.notice =
                        Some(format!("Copied as {friendly} — press Ctrl+V if not pasted"));
                }
                Err(_) => ctx.state.notice = Some("Could not paste in that format".to_owned()),
            }
        }
        ctx.invalidate();
        return None;
    }
    if let ItemMenuCmd::ExtractValue(idx) = chosen_cmd
        && let Some(val) = extracted_values.get(idx).cloned()
    {
        cell.borrow_mut().in_menu = false;
        paste_text_reentrant_safe(cell, val);
        return None;
    }
    if chosen_cmd == ItemMenuCmd::ClipNote {
        let mut ctx = cell.borrow_mut();
        ctx.in_menu = false;
        let note = ctx
            .client
            .as_mut()
            .and_then(|c| c.get_clip_note(item_id).ok())
            .unwrap_or_default();
        ctx.hide_preview();
        ctx.dismiss_autocomplete();
        ctx.view_stack
            .open_overlay(crate::view_router::OverlaySheet::ClipNote(
                crate::view_router::ClipNoteSheetState {
                    clip_id: item_id,
                    note,
                },
            ));
        ctx.sync_subview_controls();
        ctx.invalidate();
        return None;
    }
    use clipvaz_core::context_menu::MenuActionId;
    if chosen_cmd == ItemMenuCmd::Core(MenuActionId::SaveAsTemplate) {
        cell.borrow_mut().in_menu = false;
        convert_clip_to_template_reentrant_safe(cell, item_id);
        return None;
    }
    if matches!(
        chosen_cmd,
        ItemMenuCmd::Core(MenuActionId::AiRewrite | MenuActionId::AiSummary)
    ) {
        let mut ctx = cell.borrow_mut();
        ctx.in_menu = false;
        let is_sens = ctx
            .state
            .items
            .iter()
            .find(|i| i.id == item_id)
            .is_some_and(|i| i.is_sensitive);
        if is_sens {
            ctx.state.notice = Some("AI is disabled for private items".to_owned());
            ctx.invalidate();
            return None;
        }
        let body = ctx
            .client
            .as_mut()
            .and_then(|c| c.get_clip_body(item_id).ok())
            .unwrap_or_default();
        let action = if chosen_cmd == ItemMenuCmd::Core(MenuActionId::AiRewrite) {
            clipvaz_core::ai_adapter::AiAction::Rewrite
        } else {
            clipvaz_core::ai_adapter::AiAction::Summary
        };
        let settings = ctx.ai_settings.clone();
        let instance_key = ctx.instance_key.clone();
        if !settings.enabled {
            ctx.state.notice = Some("Turn on AI in Settings to use this action".to_owned());
            ctx.invalidate();
            return None;
        }
        ctx.start_bg_op("Running AI action", move |_cancel| {
            match crate::ai_client::execute_ai_action(
                &instance_key,
                &settings,
                action,
                &body,
                is_sens,
            ) {
                Ok(out) => BgOpOutcome::PasteText {
                    source_clip_id: Some(item_id),
                    text: out,
                    notice: Some("AI result ready".to_owned()),
                },
                Err(err) => {
                    use clipvaz_core::ai_adapter::AiError;
                    let msg = match err {
                        AiError::Disabled => "Turn on AI in Settings to use this action".to_owned(),
                        AiError::SensitiveBlocked => "AI is disabled for private items".to_owned(),
                        AiError::EmptyInput => "Nothing to process".to_owned(),
                        AiError::InputTooLarge => "Text is too long for AI".to_owned(),
                        AiError::MissingApiKey => "Add an AI key in Settings first".to_owned(),
                        AiError::InvalidEndpoint => "Check the AI address in Settings".to_owned(),
                        AiError::HttpError(code) => format!("AI service error ({code})"),
                        AiError::InvalidResponse => "Could not read AI response".to_owned(),
                    };
                    BgOpOutcome::Notice(msg)
                }
            }
        });
        return None;
    }
    if chosen_cmd == ItemMenuCmd::Core(MenuActionId::TearOffSticker) {
        let mut ctx = cell.borrow_mut();
        ctx.in_menu = false;
        let preview = ctx
            .state
            .items
            .iter()
            .find(|i| i.id == item_id)
            .map(|i| i.preview.clone())
            .unwrap_or_else(|| "Note".to_owned());
        let body = ctx
            .client
            .as_mut()
            .and_then(|c| c.get_clip_body(item_id).ok())
            .unwrap_or_else(|| preview.clone());
        match crate::sticker::spawn_sticker_process(&preview, &body) {
            Ok(()) => ctx.state.notice = Some("Opened floating note".to_owned()),
            Err(_) => ctx.state.notice = Some("Could not open floating note".to_owned()),
        }
        ctx.invalidate();
        return None;
    }
    if chosen_cmd == ItemMenuCmd::Core(MenuActionId::CompressPdf) {
        let pdf_path = {
            let mut ctx = cell.borrow_mut();
            ctx.in_menu = false;
            ctx.client
                .as_mut()
                .and_then(|c| c.get_clip_body(item_id).ok())
                .and_then(|b| b.lines().next().map(str::to_owned))
        };
        if let Some(p) = pdf_path {
            crate::preview_popover::start_convert_job_reentrant_safe(
                cell,
                clipvaz_protocol::WireConvertKind::PdfCompressBalanced,
                vec![p],
                String::new(),
                String::new(),
                String::new(),
            );
        }
        return None;
    }
    let mut ctx = cell.borrow_mut();
    ctx.in_menu = false;
    match chosen_cmd {
        ItemMenuCmd::Core(id) if let Some(op) = id.as_transform_op() => {
            Some(PasteAction::Transform { id: item_id, op })
        }
        ItemMenuCmd::Core(MenuActionId::OpenSourceLink) => {
            drop(ctx);
            if let Some(ref url) = source_ref {
                open_safe_url(url);
            }
            None
        }
        ItemMenuCmd::Core(MenuActionId::ToggleShiftInsert) => {
            if let Some(ref app) = source_app {
                if let Some(client) = ctx.client.as_mut() {
                    let cur = client.get_shift_insert_apps().unwrap_or_default();
                    let enabled = !cur.iter().any(|a| a.eq_ignore_ascii_case(app));
                    match client.set_app_shift_insert(app, enabled) {
                        Ok(_) => {
                            ctx.state.notice = Some(if enabled {
                                format!("{app} now uses Shift+Insert")
                            } else {
                                format!("{app} restored to Ctrl+V")
                            });
                        }
                        Err(_) => {
                            ctx.state.notice =
                                Some(format!("Failed to update Shift+Insert for {app}"));
                        }
                    }
                } else {
                    ctx.state.notice = Some("Reconnecting to Clipvaz…".to_owned());
                    ctx.reconnect_and_refresh();
                }
                ctx.invalidate();
            }
            None
        }
        ItemMenuCmd::Core(MenuActionId::Paste) => Some(PasteAction::Default(item_id)),
        ItemMenuCmd::Core(MenuActionId::PastePlainText | MenuActionId::PastePathsAsText) => {
            Some(PasteAction::PlainText(item_id))
        }
        ItemMenuCmd::Core(MenuActionId::SafePasteOneLine) => {
            Some(PasteAction::SafeOneLine(item_id))
        }
        ItemMenuCmd::Core(MenuActionId::VerifyFileHashes) => {
            Some(PasteAction::VerifyFileHashes(item_id))
        }
        ItemMenuCmd::Core(MenuActionId::OpenPathInExplorer) => {
            let path_opt = ctx
                .client
                .as_mut()
                .and_then(|c| c.get_clip_body(item_id).ok())
                .map(|b| b.trim().trim_matches('"').to_owned());
            let safe_path = path_opt.filter(|p| {
                !p.is_empty()
                    && !p.contains(['\n', '\r', '\0', '"'])
                    && !clipvaz_core::file_list::is_unc_network_path(p)
            });
            drop(ctx);
            if let Some(p) = safe_path
                && std::path::Path::new(&p).exists()
            {
                let arg: Vec<u16> = OsStr::new(&format!("/select,\"{p}\""))
                    .encode_wide()
                    .chain(std::iter::once(0))
                    .collect();
                unsafe {
                    ShellExecuteW(
                        null_mut(),
                        w!("open"),
                        w!("explorer.exe"),
                        arg.as_ptr(),
                        std::ptr::null(),
                        SW_SHOWNORMAL,
                    );
                }
            } else if let Ok(mut ctx) = cell.try_borrow_mut() {
                ctx.state.notice = Some("Path not found or blocked".to_owned());
                ctx.invalidate();
            }
            None
        }
        ItemMenuCmd::Core(MenuActionId::CopyPath) => {
            if let Some(p) = ctx
                .client
                .as_mut()
                .and_then(|c| c.get_clip_body(item_id).ok())
                .map(|b| b.trim().to_owned())
                .filter(|b| !b.is_empty())
            {
                let _ = crate::win_clipboard::write_unicode(ctx.hwnd, &p);
                ctx.state.notice = Some("Path copied to clipboard".to_owned());
                ctx.invalidate();
            }
            None
        }
        ItemMenuCmd::Core(MenuActionId::FinanceAddTax) => Some(PasteAction::FinanceAddTax(item_id)),
        ItemMenuCmd::Core(MenuActionId::FinanceSplitTax) => {
            Some(PasteAction::FinanceSplitTax(item_id))
        }
        ItemMenuCmd::Core(MenuActionId::FinanceTerbilang) => {
            Some(PasteAction::FinanceTerbilang(item_id))
        }
        ItemMenuCmd::Core(MenuActionId::FinanceCopyDirtySum) => {
            Some(PasteAction::FinanceDirtySum(item_id))
        }
        ItemMenuCmd::Core(MenuActionId::UnitConvertRaw) => Some(PasteAction::UnitConvert {
            id: item_id,
            target_idx: None,
        }),
        ItemMenuCmd::Core(MenuActionId::UnitConvertCopy(idx)) => Some(PasteAction::UnitConvert {
            id: item_id,
            target_idx: Some(idx.min(5)),
        }),
        ItemMenuCmd::Core(MenuActionId::ImageToBase64) => Some(PasteAction::ImageToBase64(item_id)),
        ItemMenuCmd::Core(MenuActionId::Base64ToImageFile) => {
            Some(PasteAction::Base64ToImageFile(item_id))
        }
        ItemMenuCmd::Core(MenuActionId::HtmlToMarkdown) => {
            Some(PasteAction::HtmlToMarkdown(item_id))
        }
        ItemMenuCmd::Core(MenuActionId::TableToMarkdown) => {
            Some(PasteAction::TableToMarkdown(item_id))
        }
        ItemMenuCmd::Core(MenuActionId::TableToCsv) => Some(PasteAction::TableToCsv(item_id)),
        ItemMenuCmd::Core(MenuActionId::TableToCsvSemicolon) => {
            Some(PasteAction::TableToCsvSemicolon(item_id))
        }
        ItemMenuCmd::Core(MenuActionId::TableToJson) => Some(PasteAction::TableToJson(item_id)),
        ItemMenuCmd::Core(MenuActionId::TableToSqlIn) => Some(PasteAction::TableToSqlIn(item_id)),
        ItemMenuCmd::Core(MenuActionId::PasteAsFile) => Some(PasteAction::PasteAsFile(item_id)),
        ItemMenuCmd::Core(MenuActionId::ScanQr) => Some(PasteAction::ScanQr(item_id)),
        ItemMenuCmd::Core(MenuActionId::ShowQr) => Some(PasteAction::ShowQr(item_id)),
        ItemMenuCmd::SendToPhoneLan => Some(PasteAction::LanShareSend(item_id)),
        ItemMenuCmd::Core(MenuActionId::ExtractOcr) => Some(PasteAction::ExtractOcr(item_id)),
        ItemMenuCmd::Core(MenuActionId::ResizeImage50) => Some(PasteAction::ResizeImage50(item_id)),
        ItemMenuCmd::Core(MenuActionId::CompressImageWebp) => {
            Some(PasteAction::ResizeImageMaxDim {
                id: item_id,
                max_dim: 16384,
                format: Some("webp"),
            })
        }
        ItemMenuCmd::Core(MenuActionId::ResizeImageMaxDim(dim)) => {
            Some(PasteAction::ResizeImageMaxDim {
                id: item_id,
                max_dim: dim,
                format: None,
            })
        }
        ItemMenuCmd::Core(MenuActionId::ExcludeApp) => {
            if let Some(app) = source_app {
                if let Some(client) = ctx.client.as_mut() {
                    match client.set_app_blacklisted(app.clone(), true) {
                        Ok(_) => {
                            ctx.state.notice = Some(format!("Excluded {app} from capture"));
                        }
                        Err(_) => {
                            ctx.state.notice = Some(format!("Failed to exclude {app}"));
                        }
                    }
                } else {
                    ctx.state.notice = Some("Reconnecting to Clipvaz…".to_owned());
                    ctx.reconnect_and_refresh();
                }
                ctx.invalidate();
            }
            None
        }
        ItemMenuCmd::Core(MenuActionId::ToggleQueue) => {
            ctx.toggle_queue_selected();
            None
        }
        ItemMenuCmd::Core(MenuActionId::TogglePin) => {
            ctx.toggle_pin_selected();
            ctx.invalidate();
            None
        }
        ItemMenuCmd::Core(MenuActionId::ToggleGlobal) => {
            if let Some(item) = ctx.state.selected_item().cloned()
                && item.pinned
            {
                let next = !item.is_global;
                if let Some(client) = ctx.client.as_mut()
                    && client.toggle_item_global(false, item.id, next).is_ok()
                {
                    if let Some(it) = ctx.state.items.iter_mut().find(|i| i.id == item.id) {
                        it.is_global = next;
                    }
                    ctx.state.notice = Some(if next {
                        "Favorite shown in all workspaces".to_owned()
                    } else {
                        "Favorite limited to this workspace".to_owned()
                    });
                }
                ctx.invalidate();
            }
            None
        }
        ItemMenuCmd::MoveToWorkspace(idx) => {
            if let Some(ws) = ctx.workspaces.get(idx).cloned()
                && let Some(client) = ctx.client.as_mut()
            {
                match client.move_clip_workspace(item_id, ws.id.clone()) {
                    Ok(()) => {
                        ctx.state.notice = Some(format!("Moved to {}", ws.name));
                        ctx.refresh_query();
                    }
                    Err(ClientError::Wire(WireErrorCode::Conflict)) => {
                        ctx.state.notice = Some(format!("Already exists in {}", ws.name));
                    }
                    Err(_) => {
                        ctx.state.notice = Some("Could not move item".to_owned());
                    }
                }
                ctx.invalidate();
            }
            None
        }
        ItemMenuCmd::Core(MenuActionId::Delete) => {
            ctx.delete_selected();
            ctx.invalidate();
            None
        }
        ItemMenuCmd::Core(MenuActionId::TranslateDefault) => Some(PasteAction::Translate {
            id: item_id,
            target_lang: None,
        }),
        ItemMenuCmd::TranslateTo(idx) => clipvaz_core::translation::SUPPORTED_LANGUAGES
            .get(idx)
            .map(|lang| PasteAction::Translate {
                id: item_id,
                target_lang: Some(lang.code),
            }),
        ItemMenuCmd::Core(_)
        | ItemMenuCmd::PasteFormat(_)
        | ItemMenuCmd::ExtractValue(_)
        | ItemMenuCmd::ClipNote => None,
    }
}

fn pick_json_file_path(owner: HWND, save: bool) -> Option<std::path::PathBuf> {
    pick_file_path_with_filter(
        owner,
        save,
        if save { "clipvaz-config.json" } else { "" },
        "JSON Config (*.json)\0*.json\0All Files (*.*)\0*.*\0\0",
        w!("json"),
    )
}

fn pick_backup_file_path(owner: HWND, save: bool) -> Option<std::path::PathBuf> {
    pick_file_path_with_filter(
        owner,
        save,
        if save { "clipvaz-backup.clipvaz" } else { "" },
        "Clipvaz Encrypted Backup (*.clipvaz)\0*.clipvaz\0All Files (*.*)\0*.*\0\0",
        w!("clipvaz"),
    )
}

fn pick_file_path_with_filter(
    owner: HWND,
    save: bool,
    default_name: &str,
    filter_spec: &str,
    def_ext: *const u16,
) -> Option<std::path::PathBuf> {
    let mut file_buf = vec![0u16; 1024];
    if !default_name.is_empty() {
        let def: Vec<u16> = OsStr::new(default_name)
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        file_buf[..def.len()].copy_from_slice(&def);
    }
    let filter: Vec<u16> = OsStr::new(filter_spec).encode_wide().collect();
    let mut ofn: OPENFILENAMEW = unsafe { std::mem::zeroed() };
    ofn.lStructSize = std::mem::size_of::<OPENFILENAMEW>() as u32;
    ofn.hwndOwner = owner;
    ofn.lpstrFilter = filter.as_ptr();
    ofn.lpstrFile = file_buf.as_mut_ptr();
    ofn.nMaxFile = file_buf.len() as u32;
    ofn.lpstrDefExt = def_ext;
    ofn.Flags = if save {
        OFN_PATHMUSTEXIST | OFN_OVERWRITEPROMPT | OFN_NOCHANGEDIR
    } else {
        OFN_FILEMUSTEXIST | OFN_PATHMUSTEXIST | OFN_NOCHANGEDIR
    };
    let ok = unsafe {
        if save {
            GetSaveFileNameW(&mut ofn)
        } else {
            GetOpenFileNameW(&mut ofn)
        }
    };
    if ok == 0 {
        return None;
    }
    let end = file_buf
        .iter()
        .position(|&c| c == 0)
        .unwrap_or(file_buf.len());
    let path = String::from_utf16_lossy(&file_buf[..end]);
    (!path.is_empty()).then(|| std::path::PathBuf::from(path))
}

/// Re-entrant-safe in-window Fluent popover for switching Workspaces, toggling Presentation /
/// Clean Mode, and adding/renaming/deleting context profiles (safe in Mini Mode `HWND_TOPMOST`).
pub(crate) fn show_workspace_footer_popover_reentrant_safe(
    cell: &RefCell<WindowCtx>,
    anchor_client_rect: windows_sys::Win32::Foundation::RECT,
) {
    let (hwnd, dpi, dark, palette, workspaces, active_id, pres, in_settings) = {
        let mut ctx = cell.borrow_mut();
        ctx.in_menu = true;
        (
            ctx.hwnd,
            ctx.dpi,
            ctx.dark,
            ctx.palette,
            ctx.workspaces.clone(),
            ctx.active_workspace_id.clone(),
            ctx.presentation,
            matches!(
                ctx.view_stack.current(),
                crate::view_router::Route::Settings
            ),
        )
    };
    let mut cmds = MenuCommandTable::default();
    let mut items = Vec::new();
    for (idx, ws) in workspaces.iter().enumerate().take(5) {
        items.push(
            MenuItem::action(
                cmds.register(WorkspaceMenuCmd::Switch(idx)),
                ws.name.clone(),
            )
            .checked(ws.id == active_id),
        );
    }
    if !items.is_empty() {
        items.push(MenuItem::Separator);
    }
    items.push(
        MenuItem::action(
            cmds.register(WorkspaceMenuCmd::CleanToggle),
            "Clean / Share-Screen Mode",
        )
        .with_icon("\u{ED1A}")
        .checked(pres.active),
    );
    if pres.active {
        items.push(
            MenuItem::action(
                cmds.register(WorkspaceMenuCmd::CleanPins),
                "Show Favorites & Templates",
            )
            .checked(pres.allow_pins_templates),
        );
    }
    items.push(MenuItem::Separator);
    if workspaces.len() < clipvaz_core::workspace::MAX_WORKSPACES {
        items.push(
            MenuItem::action(cmds.register(WorkspaceMenuCmd::Add), "Add Workspace")
                .with_icon("\u{E710}"),
        );
    }
    items.push(
        MenuItem::action(cmds.register(WorkspaceMenuCmd::Rename), "Rename Active…")
            .with_icon("\u{E8AC}"),
    );
    items.push(
        MenuItem::action(cmds.register(WorkspaceMenuCmd::Color), "Change Color")
            .with_icon("\u{E790}"),
    );
    if active_id != clipvaz_core::workspace::DEFAULT_WORKSPACE_ID {
        items.push(
            MenuItem::action(
                cmds.register(WorkspaceMenuCmd::DeleteMove),
                "Delete Workspace…",
            )
            .with_icon("\u{E74D}")
            .destructive(),
        );
    }
    if !in_settings {
        items.push(
            MenuItem::action(
                cmds.register(WorkspaceMenuCmd::Manage),
                "Manage in Settings…",
            )
            .with_icon("\u{E713}"),
        );
    }

    let mut pt = windows_sys::Win32::Foundation::POINT {
        x: anchor_client_rect.left,
        y: anchor_client_rect.top,
    };
    unsafe {
        windows_sys::Win32::Graphics::Gdi::ClientToScreen(hwnd, &mut pt);
    }
    let chosen = show_fluent_menu(hwnd, pt.x, pt.y, dpi, dark, palette, items);
    let mut ctx = cell.borrow_mut();
    ctx.in_menu = false;
    match cmds.take(chosen) {
        Some(WorkspaceMenuCmd::Switch(idx)) => {
            if let Some(ws) = workspaces.get(idx) {
                ctx.switch_workspace_safe(&ws.id);
            }
        }
        Some(WorkspaceMenuCmd::CleanToggle) => ctx.toggle_presentation_mode(None),
        Some(WorkspaceMenuCmd::CleanPins) => {
            ctx.toggle_presentation_mode(Some(!pres.allow_pins_templates));
        }
        Some(WorkspaceMenuCmd::Add) => {
            ctx.hide_preview();
            ctx.view_stack
                .open_overlay(crate::view_router::OverlaySheet::WorkspaceName(
                    crate::view_router::WorkspaceNameSheetState {
                        editing_id: None,
                        name: String::new(),
                        accent_color: clipvaz_core::workspace::WorkspaceAccent::Amber
                            .as_str()
                            .to_owned(),
                        error: None,
                    },
                ));
            ctx.sync_subview_controls();
            ctx.invalidate();
        }
        Some(WorkspaceMenuCmd::Rename) => {
            if let Some(cur) = workspaces.iter().find(|w| w.id == active_id).cloned() {
                ctx.hide_preview();
                ctx.view_stack
                    .open_overlay(crate::view_router::OverlaySheet::WorkspaceName(
                        crate::view_router::WorkspaceNameSheetState {
                            editing_id: Some(cur.id),
                            name: cur.name,
                            accent_color: cur.accent_color,
                            error: None,
                        },
                    ));
                ctx.sync_subview_controls();
                ctx.invalidate();
            }
        }
        Some(WorkspaceMenuCmd::Color) => {
            if let Some(cur) = workspaces.iter().find(|w| w.id == active_id).cloned() {
                let next =
                    clipvaz_core::workspace::WorkspaceAccent::from_str_lossy(&cur.accent_color)
                        .next();
                if let Some(client) = ctx.client.as_mut()
                    && let Ok((ws_list, act, pr)) =
                        client.upsert_workspace(Some(cur.id), cur.name, next.as_str().to_owned())
                {
                    ctx.workspaces = ws_list;
                    ctx.active_workspace_id = act;
                    ctx.presentation = pr;
                }
                ctx.invalidate();
            }
        }
        Some(WorkspaceMenuCmd::DeleteMove) => {
            let ws_name = workspaces
                .iter()
                .find(|w| w.id == active_id)
                .map(|w| w.name.clone())
                .unwrap_or_else(|| "this workspace".to_owned());
            ctx.open_confirm_sheet(crate::view_router::ConfirmSheetState {
                title: format!("Delete \"{ws_name}\"?"),
                body: "Items in this workspace will move safely to Personal.".to_owned(),
                confirm_label: "Delete Workspace".to_owned(),
                cancel_label: Some("Cancel".to_owned()),
                destructive: true,
                action: crate::view_router::ConfirmAction::DeleteWorkspace {
                    id: active_id,
                    name: ws_name,
                },
            });
        }
        Some(WorkspaceMenuCmd::Manage) => {
            ctx.push_route(crate::view_router::Route::Settings);
        }
        None => {}
    }
}

/// Dispatches completed background worker outcomes back onto the UI thread re-entrantly.
pub(crate) fn finish_bg_op_reentrant_safe(cell: &RefCell<WindowCtx>, outcome: BgOpOutcome) {
    match outcome {
        BgOpOutcome::PasteText {
            source_clip_id,
            text,
            notice,
        } => {
            let showed_in_preview = {
                let mut ctx = cell.borrow_mut();
                let preview_visible = !ctx.preview_hwnd.is_null()
                    && unsafe {
                        windows_sys::Win32::UI::WindowsAndMessaging::IsWindowVisible(
                            ctx.preview_hwnd,
                        )
                    } != 0;
                let matches_preview = match source_clip_id {
                    Some(src) => ctx.preview.clip_id == Some(src),
                    None => true,
                };
                if preview_visible
                    && matches_preview
                    && let Some(cid) = ctx.preview.clip_id
                {
                    let lbl = notice.as_deref().unwrap_or("Result ready");
                    ctx.apply_preview_transform(cid, lbl, text.clone());
                    ctx.state.notice = Some(format!("{lbl} — shown in preview"));
                    ctx.invalidate();
                    true
                } else {
                    if let Some(msg) = notice {
                        ctx.state.notice = Some(msg);
                        ctx.invalidate();
                    }
                    false
                }
            };
            if !showed_in_preview {
                paste_text_reentrant_safe(cell, text);
            }
        }
        BgOpOutcome::ShelfZipReady { path, count, kb } => {
            let _ = crate::ole_drag::run_copy_only_drag(None, Some(&path));
            let mut ctx = cell.borrow_mut();
            ctx.state.notice = Some(format!("ZIP ready ({count} files · {kb} KB)"));
            ctx.invalidate();
        }
        BgOpOutcome::HashMatch {
            clip_id,
            algo,
            report,
        } => {
            {
                let mut ctx = cell.borrow_mut();
                if let Some(a) = algo {
                    ctx.hash_matches.insert(clip_id, a);
                    ctx.state.notice = Some("File matches! Report copied".to_owned());
                } else {
                    ctx.state.notice = Some("File hash copied".to_owned());
                }
                ctx.invalidate();
            }
            paste_text_reentrant_safe(cell, report);
        }
        BgOpOutcome::ImageResized(res) => match res {
            Ok(info) => {
                let copied = copy_single_file_to_clipboard(&info.path);
                let orig_s = clipvaz_core::file_list::format_file_size(info.original_bytes);
                let out_s = clipvaz_core::file_list::format_file_size(info.output_bytes);
                let fmt_up = info.format.to_uppercase();
                let mut ctx = cell.borrow_mut();
                if copied {
                    ctx.preview.copied_key =
                        Some(("img_webp".to_owned(), std::time::Instant::now()));
                    unsafe {
                        SetTimer(
                            ctx.hwnd,
                            crate::popup::PREVIEW_CARD_TICK_TIMER_ID,
                            200,
                            None,
                        );
                    }
                }
                ctx.state.notice = Some(if copied {
                    format!(
                        "{}×{} {fmt_up} ({orig_s} → {out_s}) on clipboard — Ctrl+V",
                        info.width, info.height
                    )
                } else {
                    "Failed to place resized image on clipboard".to_owned()
                });
                let phwnd = ctx.preview_hwnd;
                ctx.invalidate();
                if !phwnd.is_null() {
                    unsafe {
                        windows_sys::Win32::Graphics::Gdi::InvalidateRect(
                            phwnd,
                            std::ptr::null_mut(),
                            0,
                        )
                    };
                }
            }
            Err(err) => {
                let mut ctx = cell.borrow_mut();
                ctx.state.notice = Some(format!("Image resize/compression failed: {err}"));
                ctx.invalidate();
            }
        },
        BgOpOutcome::OcrStructured { clip_id, doc } => {
            let lines: Vec<clipvaz_core::ocr_layout::OcrLine> = doc
                .lines
                .iter()
                .filter_map(|l| {
                    let words = l
                        .words
                        .iter()
                        .map(|w| clipvaz_core::ocr_layout::OcrWord {
                            text: w.text.clone(),
                            rect: clipvaz_core::ocr_layout::NormRect {
                                x: f32::from(w.x_bp) / 10000.0,
                                y: f32::from(w.y_bp) / 10000.0,
                                w: f32::from(w.w_bp) / 10000.0,
                                h: f32::from(w.h_bp) / 10000.0,
                            },
                        })
                        .collect();
                    clipvaz_core::ocr_layout::OcrLine::from_words(words)
                })
                .collect();
            let core_doc = clipvaz_core::ocr_layout::OcrDocument {
                lines,
                engine_used: clipvaz_core::ocr_layout::OcrEngineMode::from_str_lossy(
                    &doc.engine_used,
                ),
                fallback_used: doc.fallback_used,
                image_width: doc.image_width,
                image_height: doc.image_height,
            };
            let mut ctx = cell.borrow_mut();
            let preview_visible = !ctx.preview_hwnd.is_null()
                && unsafe {
                    windows_sys::Win32::UI::WindowsAndMessaging::IsWindowVisible(ctx.preview_hwnd)
                } != 0;
            if preview_visible && ctx.preview.clip_id == Some(clip_id) && !core_doc.is_empty() {
                let words = core_doc.word_count();
                ctx.redact_mode = false;
                ctx.ocr_overlay = Some(crate::view_router::OcrOverlayState {
                    clip_id,
                    doc: core_doc,
                    selected: Vec::new(),
                    dragging: false,
                    drag_anchor: (0.0, 0.0),
                });
                ctx.state.notice = Some(format!(
                    "Text Extractor ready ({words} words) — drag on image to select"
                ));
                let phwnd = ctx.preview_hwnd;
                ctx.invalidate();
                unsafe {
                    windows_sys::Win32::Graphics::Gdi::InvalidateRect(phwnd, null_mut(), 0);
                }
            } else {
                let text = clipvaz_core::ocr_layout::extract_all_text(&core_doc);
                let is_sensitive = ctx
                    .state
                    .items
                    .iter()
                    .find(|i| i.id == clip_id)
                    .is_some_and(|i| i.is_sensitive);
                let state = if text.trim().is_empty() {
                    crate::view_router::OcrViewState::empty_result(
                        Some(clip_id),
                        doc.engine_used.clone(),
                    )
                } else {
                    crate::view_router::OcrViewState::with_text(
                        Some(clip_id),
                        text,
                        doc.engine_used.clone(),
                        doc.fallback_used,
                        is_sensitive,
                    )
                };
                ctx.push_route(crate::view_router::Route::OcrView(state));
            }
        }
        BgOpOutcome::WavConvertPromptReady {
            clip_id,
            path,
            mode,
            badge,
            duration_ms,
        } => {
            let mut ctx = cell.borrow_mut();
            if let Some(dur) = duration_ms {
                let mut cache = ctx.preview_media_meta_cache.borrow_mut();
                if cache.len() >= 32 {
                    cache.clear();
                }
                cache.insert(path.clone(), (badge, Some(dur)));
                drop(cache);
                let end_s = format!("{:02}:{:02}", (dur / 1000) / 60, (dur / 1000) % 60);
                ctx.hide_preview();
                ctx.dismiss_autocomplete();
                ctx.view_stack
                    .open_overlay(crate::view_router::OverlaySheet::ConvertPrompt(
                        crate::view_router::ConvertPromptState {
                            clip_id,
                            path,
                            mode,
                            arg1: "00:00".to_owned(),
                            arg2: end_s,
                            duration_ms: dur,
                            max_pages: None,
                            error: None,
                        },
                    ));
                ctx.sync_subview_controls();
            } else {
                ctx.state.notice = Some("Unsupported or unreadable WAV header".to_owned());
            }
            ctx.invalidate();
        }
        BgOpOutcome::Notice(msg) => {
            let mut ctx = cell.borrow_mut();
            ctx.state.notice = Some(msg);
            ctx.invalidate();
        }
    }
}

/// Executes a paste action with `P2-02` Plain Text and `FR-11`/`AC-11.2` Safe Terminal Paste
/// safeguards, holding no `RefCell` borrow across `MessageBoxW` or `ShowWindow`.
pub(crate) fn execute_paste_action_reentrant_safe(cell: &RefCell<WindowCtx>, action: PasteAction) {
    let find_full_text = |id: u64| -> Option<String> {
        let mut ctx = cell.borrow_mut();
        if let Some(body) = ctx.client.as_mut().and_then(|c| c.get_clip_body(id).ok())
            && !body.is_empty()
        {
            return Some(body);
        }
        ctx.state
            .items
            .iter()
            .find(|it| it.id == id)
            .map(|it| it.preview.clone())
    };
    match action {
        PasteAction::QueueNext { id, queue_version } => {
            paste_clip_reentrant_safe_inner(cell, id, Some(queue_version));
        }
        PasteAction::SafeOneLine(id) => {
            let target_exe = cell.borrow().target_exe.clone();
            if let Some(text) = find_full_text(id) {
                paste_text_reentrant_safe(
                    cell,
                    flatten_for_terminal_shell(&text, target_exe.as_deref()),
                );
            }
        }
        PasteAction::PlainText(id) => {
            if let Some(text) = find_full_text(id) {
                paste_text_reentrant_safe(cell, normalize_plain_text(&text));
            }
        }
        PasteAction::Transform { id, op } => {
            if let Some(text) = find_full_text(id) {
                match apply_transform(&text, op) {
                    Ok(converted) => paste_text_reentrant_safe(cell, converted),
                    Err(msg) => {
                        let mut ctx = cell.borrow_mut();
                        ctx.state.notice = Some(msg.to_owned());
                        ctx.invalidate();
                    }
                }
            }
        }
        PasteAction::HtmlToMarkdown(id) => {
            let html = {
                let mut ctx = cell.borrow_mut();
                ctx.client.as_mut().and_then(|c| c.get_clip_html(id).ok())
            };
            if let Some(md) = html.as_deref().and_then(html_to_markdown) {
                paste_text_reentrant_safe(cell, md);
            } else {
                let mut ctx = cell.borrow_mut();
                ctx.state.notice = Some("HTML conversion unavailable".to_owned());
                ctx.invalidate();
            }
        }
        PasteAction::TableToMarkdown(id)
        | PasteAction::TableToCsv(id)
        | PasteAction::TableToCsvSemicolon(id)
        | PasteAction::TableToJson(id)
        | PasteAction::TableToSqlIn(id) => {
            let converted = find_full_text(id)
                .as_deref()
                .and_then(detect_tsv_table)
                .and_then(|tbl| match action {
                    PasteAction::TableToMarkdown(_) => table_to_markdown(&tbl),
                    PasteAction::TableToCsv(_) => table_to_csv(&tbl),
                    PasteAction::TableToCsvSemicolon(_) => table_to_csv_semicolon(&tbl),
                    PasteAction::TableToJson(_) => table_to_json(&tbl),
                    PasteAction::TableToSqlIn(_) => table_to_sql_in(&tbl),
                    _ => None,
                });
            if let Some(text) = converted {
                paste_text_reentrant_safe(cell, text);
            } else {
                let mut ctx = cell.borrow_mut();
                ctx.state.notice = Some("Table conversion failed".to_owned());
                ctx.invalidate();
            }
        }
        PasteAction::PasteAsFile(id) => {
            paste_as_file_reentrant_safe(cell, id, None);
        }
        PasteAction::ResizeImage50(id) => {
            paste_as_file_reentrant_safe(cell, id, Some(50));
        }
        PasteAction::ResizeImageMaxDim {
            id,
            max_dim,
            format,
        } => {
            let mut ctx = cell.borrow_mut();
            let instance_key = ctx.instance_key.clone();
            let fmt_resolved = format.map(str::to_owned).unwrap_or_else(|| {
                ctx.client
                    .as_mut()
                    .and_then(|c| c.get_media_tools_settings().ok())
                    .map(|m| m.default_image_format)
                    .unwrap_or_else(|| "webp".to_owned())
            });
            let label = if max_dim >= 16384 {
                "Compressing image"
            } else {
                "Resizing image"
            };
            ctx.start_bg_op(label, move |_cancel| {
                let res = DaemonClient::connect(&instance_key)
                    .and_then(|mut c| c.resize_image_max_dim(id, max_dim, &fmt_resolved));
                BgOpOutcome::ImageResized(res)
            });
        }
        PasteAction::ShowQr(id) => {
            let Some(text) = find_full_text(id) else {
                let mut ctx = cell.borrow_mut();
                ctx.state.notice = Some("Text unavailable for QR generation".to_owned());
                ctx.invalidate();
                return;
            };
            let mut ctx = cell.borrow_mut();
            match crate::view_router::QrViewState::from_text_smart(text) {
                Ok(qr) => ctx.push_route(crate::view_router::Route::QrView(qr)),
                Err(_) => {
                    ctx.state.notice = Some("Text too long for QR code".to_owned());
                    ctx.invalidate();
                }
            }
        }
        PasteAction::LanShareSend(id) => {
            let mut ctx = cell.borrow_mut();
            ctx.in_menu = true;
            let url_res = ctx
                .client
                .as_mut()
                .ok_or(())
                .and_then(|c| c.start_lan_share_send(id).map_err(|_| ()));
            match url_res {
                Ok(url) => match clipvaz_core::qr_encode::encode_qr_text(&url) {
                    Ok(matrix) => {
                        ctx.push_route(crate::view_router::Route::QrView(
                            crate::view_router::QrViewState::single(
                                "Send to Phone".to_owned(),
                                url,
                                "Scan from phone on same Wi-Fi · Esc stops share".to_owned(),
                                matrix,
                                true,
                            ),
                        ));
                    }
                    Err(_) => {
                        ctx.state.notice = Some("Could not create QR code".to_owned());
                        ctx.invalidate();
                    }
                },
                Err(()) => {
                    ctx.state.notice =
                        Some("LAN Share unavailable for this clip (sensitive or empty)".to_owned());
                    ctx.invalidate();
                }
            }
            ctx.in_menu = false;
        }
        PasteAction::ImageToBase64(id) => {
            let file_path_opt = {
                let mut ctx = cell.borrow_mut();
                ctx.client
                    .as_mut()
                    .and_then(|c| c.prepare_drag_export(id).ok())
                    .and_then(|(_, path)| path)
            };
            let Some(path_str) = file_path_opt else {
                let mut ctx = cell.borrow_mut();
                ctx.state.notice = Some("Image unavailable for Base64 export".to_owned());
                ctx.invalidate();
                return;
            };
            let path = std::path::Path::new(&path_str);
            let meta_len = std::fs::metadata(path).map(|m| m.len()).unwrap_or(0);
            if meta_len == 0
                || meta_len > clipvaz_core::dev_tools::MAX_IMAGE_BASE64_RAW_BYTES as u64
            {
                let kb = meta_len / 1024;
                let mut ctx = cell.borrow_mut();
                ctx.state.notice = Some(format!(
                    "Image is {kb} KB (>256 KB budget) — use Resize 50% first"
                ));
                ctx.invalidate();
                return;
            }
            let mime = match path
                .extension()
                .and_then(|e| e.to_str())
                .map(str::to_ascii_lowercase)
                .as_deref()
            {
                Some("webp") => "image/webp",
                Some("jpg" | "jpeg") => "image/jpeg",
                Some("gif") => "image/gif",
                _ => "image/png",
            };
            match std::fs::read(path)
                .ok()
                .and_then(|bytes| clipvaz_core::dev_tools::encode_image_data_uri(&bytes, mime).ok())
            {
                Some(uri) => paste_text_reentrant_safe(cell, uri),
                None => {
                    let mut ctx = cell.borrow_mut();
                    ctx.state.notice = Some("Failed to encode image as Base64".to_owned());
                    ctx.invalidate();
                }
            }
        }
        PasteAction::Base64ToImageFile(id) => {
            if let Some(body) = find_full_text(id) {
                match clipvaz_core::dev_tools::decode_base64_image(&body) {
                    Ok((ext, bytes)) => {
                        let dir = std::env::temp_dir().join("Clipvaz").join("paste-files");
                        let _ = std::fs::create_dir_all(&dir);
                        let ts = std::time::SystemTime::now()
                            .duration_since(std::time::UNIX_EPOCH)
                            .map(|d| d.as_millis())
                            .unwrap_or(0);
                        let out_path = dir.join(format!("clipvaz_b64_{id}_{ts}.{ext}"));
                        if std::fs::write(&out_path, &bytes).is_ok() {
                            let path_str = out_path.to_string_lossy().into_owned();
                            if copy_single_file_to_clipboard(&path_str) {
                                let mut ctx = cell.borrow_mut();
                                ctx.state.notice = Some(format!(
                                    "Decoded {ext} ({} KB) on clipboard — press Ctrl+V",
                                    (bytes.len() / 1024).max(1)
                                ));
                                ctx.invalidate();
                                return;
                            }
                        }
                        let mut ctx = cell.borrow_mut();
                        ctx.state.notice = Some("Failed to write decoded image file".to_owned());
                        ctx.invalidate();
                    }
                    Err(msg) => {
                        let mut ctx = cell.borrow_mut();
                        ctx.state.notice = Some(msg.to_owned());
                        ctx.invalidate();
                    }
                }
            }
        }
        PasteAction::VerifyFileHashes(id) => {
            let mut ctx = cell.borrow_mut();
            let first_path = ctx
                .client
                .as_mut()
                .and_then(|c| c.get_clip_body(id).ok())
                .and_then(|b| b.lines().next().map(str::to_owned));
            let Some(path_str) = first_path else {
                ctx.state.notice = Some("File path unavailable for checksum".to_owned());
                ctx.invalidate();
                return;
            };
            if !std::path::Path::new(&path_str).exists() {
                ctx.state.notice = Some("File not found on disk (moved or deleted)".to_owned());
                ctx.invalidate();
                return;
            }
            let candidates: Vec<String> = ctx
                .state
                .items
                .iter()
                .filter(|it| it.id != id && it.kind != WireClipKind::FileList)
                .take(12)
                .map(|it| it.preview.clone())
                .collect();
            ctx.start_bg_op("Computing file hashes", move |_cancel| {
                let Ok(mut f) = std::fs::File::open(&path_str) else {
                    return BgOpOutcome::Notice(
                        "Cannot read file (permission denied or locked)".to_owned(),
                    );
                };
                match clipvaz_core::dev_tools::compute_reader_hashes_bounded(
                    &mut f,
                    clipvaz_core::dev_tools::MAX_FILE_HASH_BYTES,
                ) {
                    Ok((_, mh)) => {
                        let matched = clipvaz_core::dev_tools::match_hash_against_candidates(
                            &mh,
                            candidates.iter().map(String::as_str),
                        );
                        let report = match matched {
                            Some(algo) => format!(
                                "Hash Match ({algo})\nSHA-256: {}\nSHA-512: {}\nMD5:     {}\nBLAKE3:  {}",
                                mh.sha256, mh.sha512, mh.md5, mh.blake3
                            ),
                            None => format!(
                                "SHA-256: {}\nSHA-512: {}\nMD5:     {}\nBLAKE3:  {}",
                                mh.sha256, mh.sha512, mh.md5, mh.blake3
                            ),
                        };
                        BgOpOutcome::HashMatch {
                            clip_id: id,
                            algo: matched,
                            report,
                        }
                    }
                    Err(msg) => BgOpOutcome::Notice(msg.to_owned()),
                }
            });
        }
        PasteAction::ScanQr(id) => {
            let mut ctx = cell.borrow_mut();
            let instance_key = ctx.instance_key.clone();
            ctx.start_bg_op("Scanning QR", move |_cancel| {
                match DaemonClient::connect(&instance_key).and_then(|mut c| c.detect_qr(id)) {
                    Ok(text) if !text.is_empty() => BgOpOutcome::PasteText {
                        source_clip_id: Some(id),
                        text,
                        notice: None,
                    },
                    Ok(_) => BgOpOutcome::Notice("No QR code found in image".to_owned()),
                    Err(_) => BgOpOutcome::Notice("No QR code found in image".to_owned()),
                }
            });
        }
        PasteAction::ExtractOcr(id) => {
            let mut ctx = cell.borrow_mut();
            let instance_key = ctx.instance_key.clone();
            let engine_pref = ctx.ocr_engine_default.clone();
            ctx.start_bg_op("Reading text from image…", move |_cancel| {
                match DaemonClient::connect(&instance_key)
                    .and_then(|mut c| c.extract_ocr_structured(id, Some(&engine_pref)))
                {
                    Ok(doc) => BgOpOutcome::OcrStructured { clip_id: id, doc },
                    Err(_) => BgOpOutcome::Notice("No text found in image".to_owned()),
                }
            });
        }
        PasteAction::Translate { id, target_lang } => {
            start_translate_clip_reentrant_safe(cell, id, target_lang, None);
        }
        PasteAction::FinanceAddTax(id)
        | PasteAction::FinanceSplitTax(id)
        | PasteAction::FinanceTerbilang(id)
        | PasteAction::FinanceDirtySum(id) => {
            let region = cell.borrow().finance_region;
            if let Some(text) = find_full_text(id) {
                let res = match action {
                    PasteAction::FinanceAddTax(_) => {
                        clipvaz_core::finance_tools::apply_add_regional_tax(&text, region)
                    }
                    PasteAction::FinanceSplitTax(_) => {
                        clipvaz_core::finance_tools::apply_split_regional_tax(&text, region)
                    }
                    PasteAction::FinanceTerbilang(_) => {
                        clipvaz_core::finance_tools::format_terbilang_for_region(&text, region)
                    }
                    PasteAction::FinanceDirtySum(_) => {
                        clipvaz_core::finance_tools::format_dirty_sum_total(&text, region)
                    }
                    _ => Err("Unsupported finance action"),
                };
                match res {
                    Ok(converted) => paste_text_reentrant_safe(cell, converted),
                    Err(msg) => {
                        let mut ctx = cell.borrow_mut();
                        ctx.state.notice = Some(msg.to_owned());
                        ctx.invalidate();
                    }
                }
            } else {
                let mut ctx = cell.borrow_mut();
                ctx.state.notice = Some("Clip text unavailable for finance conversion".to_owned());
                ctx.invalidate();
            }
        }
        PasteAction::UnitConvert { id, target_idx } => {
            let unit_ctx = cell.borrow().unit_ctx;
            let converted = find_full_text(id).and_then(|text| {
                let bundle = clipvaz_core::unit_engine::resolve_standalone_conversion(
                    text.trim(),
                    unit_ctx,
                )?;
                match target_idx {
                    Some(i) => bundle.targets.get(i).map(|t| t.copy_value.clone()),
                    None => bundle.targets.first().map(|t| t.raw_number.clone()),
                }
            });
            if let Some(val) = converted {
                paste_text_reentrant_safe(cell, val);
            } else {
                let mut ctx = cell.borrow_mut();
                ctx.state.notice = Some("Unit conversion unavailable".to_owned());
                ctx.invalidate();
            }
        }
        PasteAction::Default(id) => {
            let (hwnd, is_term, is_sensitive) = {
                let ctx = cell.borrow();
                let sens = ctx
                    .state
                    .items
                    .iter()
                    .find(|it| it.id == id)
                    .is_some_and(|it| it.is_sensitive);
                (ctx.hwnd, ctx.target_is_terminal, sens)
            };
            if is_sensitive {
                paste_sensitive_with_consent(cell, hwnd, id);
                return;
            }
            let body = if is_term { find_full_text(id) } else { None };
            if is_term
                && let Some(ref text) = body
                && text.contains('\n')
            {
                let mut ctx = cell.borrow_mut();
                let flattened = flatten_for_terminal_shell(text, ctx.target_exe.as_deref());
                ctx.open_confirm_sheet(crate::view_router::ConfirmSheetState {
                    title: "Paste Safely into Terminal".to_owned(),
                    body:
                        "This clip has multiple lines. Combine into one safe line before pasting?"
                            .to_owned(),
                    confirm_label: "Paste as 1 Line".to_owned(),
                    cancel_label: Some("Cancel".to_owned()),
                    destructive: false,
                    action: crate::view_router::ConfirmAction::SafeTerminalPaste {
                        clip_id: id,
                        flattened,
                    },
                });
                return;
            }
            paste_clip_reentrant_safe(cell, id);
        }
    }
}

/// Hides popup + preview and restores target foreground with NO `RefCell` borrow held,
/// preventing re-entrant `WM_ACTIVATE` panics during synchronous Win32 `ShowWindow`.
pub(crate) fn paste_clip_reentrant_safe(cell: &RefCell<WindowCtx>, clip_id: u64) {
    paste_clip_reentrant_safe_inner(cell, clip_id, None);
}

fn paste_clip_reentrant_safe_inner(
    cell: &RefCell<WindowCtx>,
    clip_id: u64,
    queue_version: Option<u64>,
) {
    let (hwnd, preview_hwnd, target_hwnd, target_pid, observed_sequence, mini_mode) = {
        let mut ctx = cell.borrow_mut();
        if ctx.client.is_none() {
            ctx.begin_auto_reconnect(true);
            return;
        }
        ctx.record_paste_frecency(clip_id);
        ctx.in_menu = true;
        (
            ctx.hwnd,
            ctx.preview_hwnd,
            ctx.target_hwnd,
            ctx.target_pid,
            ctx.observed_sequence,
            ctx.state.mini_mode,
        )
    };
    unsafe {
        if !preview_hwnd.is_null() {
            ShowWindow(preview_hwnd, SW_HIDE);
        }
        // Transfer foreground while clipvaz-ui STILL owns foreground privilege, THEN hide!
        if target_hwnd != 0 {
            SetForegroundWindow(target_hwnd as HWND);
        }
        if !mini_mode {
            ShowWindow(hwnd, SW_HIDE);
        }
    }
    let toast_msg: Option<&'static str> = {
        let mut ctx = cell.borrow_mut();
        let msg = if let Some(client) = ctx.client.as_mut() {
            match client.paste_clip(clip_id, target_hwnd, target_pid, observed_sequence) {
                Ok(status) if status.insertion == InsertionState::Full => {
                    if let Some(qv) = queue_version
                        && ctx.state.queue.advance_if_matches(qv, clip_id)
                    {
                        ctx.state.notice = if ctx.state.queue.is_empty() {
                            Some("Queue complete".to_owned())
                        } else {
                            Some(format!("Queue: {} left", ctx.state.queue.len()))
                        };
                    }
                    None
                }
                Ok(status)
                    if matches!(
                        status.insertion,
                        InsertionState::Unknown
                            | InsertionState::NotAttempted
                            | InsertionState::Zero
                            | InsertionState::Partial
                    ) =>
                {
                    if let Some(qv) = queue_version {
                        let reason = match status.insertion {
                            InsertionState::Partial => {
                                crate::popup_state::UnknownPasteReason::Partial
                            }
                            InsertionState::Zero => crate::popup_state::UnknownPasteReason::Zero,
                            InsertionState::NotAttempted => {
                                crate::popup_state::UnknownPasteReason::NotAttempted
                            }
                            _ => crate::popup_state::UnknownPasteReason::Unknown,
                        };
                        let op_id = if status.operation_id != 0 {
                            status.operation_id
                        } else {
                            ctx.queue_res_op_seq = ctx.queue_res_op_seq.saturating_add(1);
                            ctx.queue_res_op_seq
                        };
                        ctx.state
                            .queue
                            .mark_pending(crate::popup_state::PendingQueueResolution {
                                queue_version: qv,
                                clip_id,
                                operation_id: op_id,
                                target_hwnd,
                                target_pid,
                                reason,
                            });
                        ctx.state.notice =
                            Some("Press Ctrl+V, then confirm or skip field".to_owned());
                    }
                    Some("Copied — press Ctrl+V, then confirm in queue")
                }
                Ok(_) => None,
                Err(_) => {
                    if let Some(qv) = queue_version {
                        ctx.queue_res_op_seq = ctx.queue_res_op_seq.saturating_add(1);
                        let op_id = ctx.queue_res_op_seq;
                        ctx.state
                            .queue
                            .mark_pending(crate::popup_state::PendingQueueResolution {
                                queue_version: qv,
                                clip_id,
                                operation_id: op_id,
                                target_hwnd,
                                target_pid,
                                reason: crate::popup_state::UnknownPasteReason::IpcError,
                            });
                    }
                    Some("Paste unavailable — retry or press Ctrl+V")
                }
            }
        } else {
            None
        };
        ctx.in_menu = false;
        if mini_mode {
            ctx.observed_sequence = unsafe { GetClipboardSequenceNumber() };
            ctx.invalidate();
        }
        msg
    };
    if let Some(msg) = toast_msg {
        show_non_focus_toast(hwnd, msg);
    }
    if !mini_mode {
        unsafe { PostMessageW(hwnd, WM_CLOSE, 0, 0) };
    }
}

pub(crate) fn paste_text_reentrant_safe(cell: &RefCell<WindowCtx>, text: String) {
    let (hwnd, preview_hwnd, target_hwnd, target_pid, observed_sequence, mini_mode) = {
        let mut ctx = cell.borrow_mut();
        if ctx.client.is_none() {
            ctx.begin_auto_reconnect(true);
            return;
        }
        ctx.in_menu = true;
        (
            ctx.hwnd,
            ctx.preview_hwnd,
            ctx.target_hwnd,
            ctx.target_pid,
            ctx.observed_sequence,
            ctx.state.mini_mode,
        )
    };
    unsafe {
        if !preview_hwnd.is_null() {
            ShowWindow(preview_hwnd, SW_HIDE);
        }
        if target_hwnd != 0 {
            SetForegroundWindow(target_hwnd as HWND);
        }
        if !mini_mode {
            ShowWindow(hwnd, SW_HIDE);
        }
    }
    let toast_msg: Option<&'static str> = {
        let mut ctx = cell.borrow_mut();
        let msg = if let Some(client) = ctx.client.as_mut() {
            match client.paste_text(text, target_hwnd, target_pid, observed_sequence) {
                Ok(status) if status.insertion == InsertionState::Full => None,
                Ok(_) => Some("Copied — press Ctrl+V to paste"),
                Err(_) => Some("Paste unavailable — retry or press Ctrl+V"),
            }
        } else {
            None
        };
        ctx.in_menu = false;
        if mini_mode {
            ctx.observed_sequence = unsafe { GetClipboardSequenceNumber() };
            ctx.invalidate();
        }
        msg
    };
    if let Some(msg) = toast_msg {
        show_non_focus_toast(hwnd, msg);
    }
    if !mini_mode {
        unsafe { PostMessageW(hwnd, WM_CLOSE, 0, 0) };
    }
}

fn paste_as_file_reentrant_safe(
    cell: &RefCell<WindowCtx>,
    clip_id: u64,
    resize_percent: Option<u32>,
) {
    let (hwnd, preview_hwnd, target_hwnd, target_pid, observed_sequence, mini_mode) = {
        let mut ctx = cell.borrow_mut();
        if ctx.client.is_none() {
            ctx.begin_auto_reconnect(true);
            return;
        }
        ctx.in_menu = true;
        (
            ctx.hwnd,
            ctx.preview_hwnd,
            ctx.target_hwnd,
            ctx.target_pid,
            ctx.observed_sequence,
            ctx.state.mini_mode,
        )
    };
    unsafe {
        if !preview_hwnd.is_null() {
            ShowWindow(preview_hwnd, SW_HIDE);
        }
        if target_hwnd != 0 {
            SetForegroundWindow(target_hwnd as HWND);
        }
        if !mini_mode {
            ShowWindow(hwnd, SW_HIDE);
        }
    }
    let toast_msg: Option<&'static str> = {
        let mut ctx = cell.borrow_mut();
        let msg = if let Some(client) = ctx.client.as_mut() {
            let res = match resize_percent {
                Some(pct) => client.resize_image_as_file(
                    clip_id,
                    pct,
                    target_hwnd,
                    target_pid,
                    observed_sequence,
                ),
                None => client.paste_as_file(clip_id, target_hwnd, target_pid, observed_sequence),
            };
            match res {
                Ok(status) if status.insertion == InsertionState::Full => None,
                Ok(_) => Some("File ready on clipboard — press Ctrl+V"),
                Err(_) => Some("Paste as File unavailable"),
            }
        } else {
            None
        };
        ctx.in_menu = false;
        if mini_mode {
            ctx.observed_sequence = unsafe { GetClipboardSequenceNumber() };
            ctx.invalidate();
        }
        msg
    };
    if let Some(msg) = toast_msg {
        show_non_focus_toast(hwnd, msg);
    }
    if !mini_mode {
        unsafe { PostMessageW(hwnd, WM_CLOSE, 0, 0) };
    }
}

/// Requests explicit per-operation user consent before pasting a sensitive RAM-only item (`P4-01`, `FR-23`).
fn paste_sensitive_with_consent(cell: &RefCell<WindowCtx>, _hwnd: HWND, clip_id: u64) {
    {
        let mut ctx = cell.borrow_mut();
        ctx.open_confirm_sheet(crate::view_router::ConfirmSheetState {
            title: "Paste Sensitive Item?".to_owned(),
            body: "Kept only in memory for 60s. Paste once and delete it from Clipvaz?".to_owned(),
            confirm_label: "Paste & Delete".to_owned(),
            cancel_label: Some("Cancel".to_owned()),
            destructive: true,
            action: crate::view_router::ConfirmAction::PasteSensitive { clip_id },
        });
    }
}

fn paste_sensitive_confirmed_reentrant_safe(cell: &RefCell<WindowCtx>, clip_id: u64) {
    let (hwnd, preview_hwnd, target_hwnd, target_pid, observed_sequence, mini_mode) = {
        let ctx = cell.borrow();
        (
            ctx.hwnd,
            ctx.preview_hwnd,
            ctx.target_hwnd,
            ctx.target_pid,
            ctx.observed_sequence,
            ctx.state.mini_mode,
        )
    };
    unsafe {
        if !preview_hwnd.is_null() {
            ShowWindow(preview_hwnd, SW_HIDE);
        }
        if target_hwnd != 0 {
            SetForegroundWindow(target_hwnd as HWND);
        }
        if !mini_mode {
            ShowWindow(hwnd, SW_HIDE);
        }
    }
    let toast_msg: Option<&'static str> = {
        let mut ctx = cell.borrow_mut();
        let msg = if let Some(client) = ctx.client.as_mut() {
            match client.paste_sensitive_confirmed(
                clip_id,
                target_hwnd,
                target_pid,
                observed_sequence,
            ) {
                Ok(status) if status.insertion == InsertionState::Full => None,
                Ok(_) => Some("Sensitive item copied once — press Ctrl+V"),
                Err(_) => Some("Sensitive item expired or unavailable"),
            }
        } else {
            None
        };
        ctx.in_menu = false;
        if mini_mode {
            ctx.observed_sequence = unsafe { GetClipboardSequenceNumber() };
            ctx.refresh_query();
            ctx.invalidate();
        }
        msg
    };
    if let Some(msg) = toast_msg {
        show_non_focus_toast(hwnd, msg);
    }
    if !mini_mode {
        unsafe { PostMessageW(hwnd, WM_CLOSE, 0, 0) };
    }
}

/// Opens the right-click Fluent 2 flyout menu for a template row (`P4-03` / `FR-21`).
pub(crate) fn show_template_menu_reentrant_safe(
    cell: &RefCell<WindowCtx>,
    template_id: u64,
    screen_x: i32,
    screen_y: i32,
) {
    let (hwnd, dpi, dark, palette, items, cmds) = {
        let mut ctx = cell.borrow_mut();
        let is_top = ctx.is_template_top(template_id);
        let is_id = ctx.state.is_id();
        let keep_label = match (is_top, is_id) {
            (true, false) => "Remove from Top",
            (true, true) => "Lepas dari Atas",
            (false, false) => "Keep at Top",
            (false, true) => "Tahan di Atas",
        };
        let mut cmds = MenuCommandTable::default();
        let items = vec![
            MenuItem::action(cmds.register(TemplateMenuCmd::Use), "Use")
                .with_icon("\u{E77F}")
                .with_shortcut("Enter"),
            MenuItem::action(cmds.register(TemplateMenuCmd::KeepTop), keep_label)
                .with_icon("\u{E898}")
                .checked(is_top),
            MenuItem::action(cmds.register(TemplateMenuCmd::Edit), "Edit…").with_icon("\u{E70F}"),
            MenuItem::Separator,
            MenuItem::action(cmds.register(TemplateMenuCmd::Delete), "Delete")
                .with_icon("\u{E74D}")
                .with_shortcut("Del")
                .destructive(),
        ];
        ctx.in_menu = true;
        (
            ctx.hwnd,
            ctx.effective_dpi(),
            ctx.dark,
            ctx.palette,
            items,
            cmds,
        )
    };
    let cmd = show_fluent_menu(hwnd, screen_x, screen_y, dpi, dark, palette, items);
    {
        let mut ctx = cell.borrow_mut();
        ctx.in_menu = false;
    }
    match cmds.take(cmd) {
        Some(TemplateMenuCmd::Use) => use_template_reentrant_safe(cell, template_id),
        Some(TemplateMenuCmd::KeepTop) => cell.borrow_mut().toggle_template_top(template_id),
        Some(TemplateMenuCmd::Edit) => edit_template_reentrant_safe(cell, template_id),
        Some(TemplateMenuCmd::Delete) => {
            let mut ctx = cell.borrow_mut();
            ctx.state.selected_template_id = Some(template_id);
            ctx.delete_selected_template();
        }
        None => {}
    }
}

/// Prompts the user to create a new local template (`P4-03`).
pub(crate) fn create_template_reentrant_safe(cell: &RefCell<WindowCtx>) {
    let mut ctx = cell.borrow_mut();
    ctx.push_route(crate::view_router::Route::TemplateEditor(
        crate::view_router::TemplateFormState {
            header_title: "New Template".to_owned(),
            editing_id: None,
            converting_clip_id: None,
            title: String::new(),
            shortcut: String::new(),
            body: String::new(),
            target_apps: Vec::new(),
            is_global: false,
            focus_body: false,
            error: None,
        },
    ));
}

/// Prompts the user to edit an existing local template inside the single main window (`P4-03`).
pub(crate) fn edit_template_reentrant_safe(cell: &RefCell<WindowCtx>, template_id: u64) {
    let mut ctx = cell.borrow_mut();
    let Some(t) = ctx
        .state
        .templates
        .iter()
        .find(|t| t.id == template_id)
        .cloned()
    else {
        return;
    };
    let target_apps = ctx
        .client
        .as_mut()
        .and_then(|c| c.get_template_target_apps(t.id).ok())
        .unwrap_or_default();
    ctx.push_route(crate::view_router::Route::TemplateEditor(
        crate::view_router::TemplateFormState {
            header_title: "Edit Template".to_owned(),
            editing_id: Some(t.id),
            converting_clip_id: None,
            title: t.title,
            shortcut: t.shortcut,
            body: t.body,
            target_apps,
            is_global: t.is_global,
            focus_body: true,
            error: None,
        },
    ));
}

/// Converts any eligible non-sensitive text clip into an independent local template (`AC-13.2`).
pub(crate) fn convert_clip_to_template_reentrant_safe(cell: &RefCell<WindowCtx>, clip_id: u64) {
    let mut ctx = cell.borrow_mut();
    let Some(item) = ctx.state.items.iter().find(|i| i.id == clip_id).cloned() else {
        return;
    };
    let body = ctx
        .client
        .as_mut()
        .and_then(|c| c.get_clip_body(clip_id).ok())
        .filter(|b| !b.is_empty())
        .unwrap_or_else(|| item.preview.clone());
    let first_line: String = body
        .lines()
        .next()
        .unwrap_or("Template")
        .trim()
        .chars()
        .take(40)
        .collect();
    let title = if first_line.is_empty() {
        "New Template".to_owned()
    } else {
        first_line
    };
    ctx.push_route(crate::view_router::Route::TemplateEditor(
        crate::view_router::TemplateFormState {
            header_title: "Save as Template".to_owned(),
            editing_id: None,
            converting_clip_id: Some(clip_id),
            title,
            shortcut: String::new(),
            body,
            target_apps: Vec::new(),
            is_global: false,
            focus_body: false,
            error: None,
        },
    ));
}

/// Resolves interactive `{{var}}` placeholders (if any) and pastes the local template (`AC-21.6`).
pub(crate) fn use_template_reentrant_safe(cell: &RefCell<WindowCtx>, template_id: u64) {
    let (hwnd, _dark, tpl, target_hwnd, target_pid, observed_sequence, mini_mode) = {
        let mut ctx = cell.borrow_mut();
        let Some(t) = ctx
            .state
            .templates
            .iter()
            .find(|t| t.id == template_id)
            .cloned()
        else {
            return;
        };
        ctx.hide_preview();
        ctx.in_menu = true;
        (
            ctx.hwnd,
            ctx.dark,
            t,
            ctx.target_hwnd,
            ctx.target_pid,
            ctx.observed_sequence,
            ctx.state.mini_mode,
        )
    };

    if !tpl.variables.is_empty() {
        let mut ctx = cell.borrow_mut();
        ctx.in_menu = false;
        let specs = clipvaz_core::template::parse_template(&tpl.body)
            .map(|p| p.field_specs())
            .unwrap_or_default();
        let (variables, values, options): (Vec<String>, Vec<String>, Vec<Vec<String>>) =
            if !specs.is_empty() {
                (
                    specs.iter().map(|s| s.name.clone()).collect(),
                    specs
                        .iter()
                        .map(|s| s.default.clone().unwrap_or_default())
                        .collect(),
                    specs.iter().map(|s| s.options.clone()).collect(),
                )
            } else {
                (
                    tpl.variables.clone(),
                    vec![String::new(); tpl.variables.len()],
                    vec![Vec::new(); tpl.variables.len()],
                )
            };
        ctx.open_template_vars_sheet(crate::view_router::TemplateVarsState {
            template_id: tpl.id,
            template_title: tpl.title.clone(),
            variables,
            values,
            options,
            active_idx: 0,
            adhoc_body: None,
        });
        return;
    }
    let values = Vec::new();

    unsafe {
        if target_hwnd != 0 {
            SetForegroundWindow(target_hwnd as HWND);
        }
        if !mini_mode {
            ShowWindow(hwnd, SW_HIDE);
        }
    }

    let toast_msg: Option<&'static str> = {
        let mut ctx = cell.borrow_mut();
        let msg = if let Some(client) = ctx.client.as_mut() {
            match client.use_template(
                tpl.id,
                tpl.version,
                values,
                target_hwnd,
                target_pid,
                observed_sequence,
            ) {
                Ok(status) if status.insertion == InsertionState::Full => None,
                Ok(_) => Some("Template copied — press Ctrl+V"),
                Err(ClientError::Wire(WireErrorCode::Conflict)) => {
                    Some("Template updated elsewhere — please retry")
                }
                Err(_) => Some("Template placeholder unavailable or clipboard changed"),
            }
        } else {
            None
        };
        ctx.in_menu = false;
        if mini_mode {
            ctx.observed_sequence = unsafe { GetClipboardSequenceNumber() };
            ctx.invalidate();
        }
        msg
    };
    if let Some(msg) = toast_msg {
        show_non_focus_toast(hwnd, msg);
    }
    if !mini_mode {
        unsafe { PostMessageW(hwnd, WM_CLOSE, 0, 0) };
    }
}

/// Copies plain text to the Windows clipboard WITHOUT simulating `Ctrl+V` (for Chip secondary Copy Only).
pub(crate) fn copy_text_only_reentrant_safe(cell: &RefCell<WindowCtx>, text: String) {
    let ok = crate::win_clipboard::write_unicode(null_mut(), &text);
    let mut ctx = cell.borrow_mut();
    ctx.state.notice = Some(if ok {
        "Copied chip to clipboard".to_owned()
    } else {
        "Failed to copy chip (clipboard busy)".to_owned()
    });
    ctx.invalidate();
}

/// Executes a left-click (primary) or right-click/`Shift+Click` (secondary) Smart Chip action.
pub(crate) fn execute_smart_chip_action_reentrant_safe(
    cell: &RefCell<WindowCtx>,
    target: crate::popup::ChipClickTarget,
    secondary: bool,
) {
    use clipvaz_core::smart_chips::{ChipSecondaryAction, ContextualChipAction};
    match target {
        crate::popup::ChipClickTarget::GrabValue {
            value,
            secondary: sec_kind,
        } => {
            if secondary {
                match sec_kind {
                    ChipSecondaryAction::OpenUrl => {
                        let opened = open_safe_url(&value);
                        let mut ctx = cell.borrow_mut();
                        ctx.state.notice = Some(
                            if opened {
                                "Opened link in browser"
                            } else {
                                "Blocked unsafe link"
                            }
                            .to_owned(),
                        );
                        ctx.invalidate();
                    }
                    ChipSecondaryAction::OpenWhatsApp => {
                        if let Some(wa) = clipvaz_core::smart_chips::phone_to_whatsapp_url(&value)
                            && open_safe_url(&wa)
                        {
                            let mut ctx = cell.borrow_mut();
                            ctx.state.notice = Some("Opened WhatsApp chat".to_owned());
                            ctx.invalidate();
                        } else {
                            copy_text_only_reentrant_safe(cell, value);
                        }
                    }
                    ChipSecondaryAction::CopyOnly => {
                        if let Some(bundle) =
                            clipvaz_core::unit_engine::resolve_standalone_conversion(
                                &value,
                                clipvaz_core::unit_engine::UnitContext::default(),
                            )
                        {
                            let mut items: Vec<crate::fluent_menu::MenuItem> = bundle
                                .targets
                                .iter()
                                .take(5)
                                .enumerate()
                                .map(|(i, t)| {
                                    crate::fluent_menu::MenuItem::action(
                                        1 + i,
                                        format!("Copy {} ({})", t.display, t.label),
                                    )
                                })
                                .collect();
                            items.push(crate::fluent_menu::MenuItem::Separator);
                            let raw_id = 10;
                            let rep_id = 11;
                            items.push(crate::fluent_menu::MenuItem::action(
                                raw_id,
                                format!("Copy Raw Number ({})", bundle.targets[0].raw_number),
                            ));
                            let has_preview = cell
                                .try_borrow()
                                .ok()
                                .is_some_and(|c| c.preview.text.contains(&value));
                            if has_preview {
                                items.push(crate::fluent_menu::MenuItem::action(
                                    rep_id,
                                    format!("Replace in Text → {}", bundle.targets[0].copy_value),
                                ));
                            }
                            let chosen = show_settings_dropdown_reentrant_safe(cell, items);
                            if (1..=5).contains(&chosen)
                                && let Some(tgt) = bundle.targets.get(chosen - 1)
                            {
                                copy_text_only_reentrant_safe(cell, tgt.copy_value.clone());
                            } else if chosen == raw_id {
                                copy_text_only_reentrant_safe(
                                    cell,
                                    bundle.targets[0].raw_number.clone(),
                                );
                            } else if chosen == rep_id {
                                let replaced = cell.try_borrow().ok().and_then(|c| {
                                    let pos = c.preview.text.find(&value)?;
                                    clipvaz_core::unit_engine::replace_span_in_text(
                                        &c.preview.text,
                                        pos,
                                        pos + value.len(),
                                        &bundle.targets[0].copy_value,
                                    )
                                });
                                if let Some(out) = replaced {
                                    copy_text_only_reentrant_safe(cell, out);
                                }
                            }
                        } else {
                            copy_text_only_reentrant_safe(cell, value);
                        }
                    }
                }
            } else {
                paste_text_reentrant_safe(cell, value);
            }
        }
        crate::popup::ChipClickTarget::Contextual { clip_id, action } => match action {
            ContextualChipAction::StripHiddenChars => {
                let (text, preview_open) = {
                    let mut ctx = cell.borrow_mut();
                    let open = !ctx.preview_hwnd.is_null()
                        && ctx.preview.clip_id == Some(clip_id)
                        && unsafe {
                            windows_sys::Win32::UI::WindowsAndMessaging::IsWindowVisible(
                                ctx.preview_hwnd,
                            )
                        } != 0;
                    let t = ctx
                        .client
                        .as_mut()
                        .and_then(|c| c.get_clip_body(clip_id).ok())
                        .filter(|b| !b.is_empty())
                        .or_else(|| {
                            ctx.state
                                .items
                                .iter()
                                .find(|i| i.id == clip_id)
                                .map(|i| i.preview.clone())
                        });
                    (t, open)
                };
                if let Some(raw) = text {
                    let cleaned = clipvaz_core::smart_chips::strip_hidden_chars(&raw);
                    if preview_open {
                        cell.borrow_mut().apply_preview_transform(
                            clip_id,
                            "Cleaned invisible chars",
                            cleaned,
                        );
                    } else if secondary {
                        copy_text_only_reentrant_safe(cell, cleaned);
                    } else {
                        paste_text_reentrant_safe(cell, cleaned);
                    }
                }
            }
            ContextualChipAction::SafePasteOneLine => {
                execute_paste_action_reentrant_safe(cell, PasteAction::SafeOneLine(clip_id));
            }
            ContextualChipAction::ScanQr => {
                execute_paste_action_reentrant_safe(cell, PasteAction::ScanQr(clip_id));
            }
            ContextualChipAction::TableToMarkdown => {
                execute_paste_action_reentrant_safe(cell, PasteAction::TableToMarkdown(clip_id));
            }
            ContextualChipAction::PasteValue(val) => {
                if secondary {
                    copy_text_only_reentrant_safe(cell, val);
                } else {
                    paste_text_reentrant_safe(cell, val);
                }
            }
        },
    }
}

/// Copies a generated strong secret directly to Windows clipboard with
/// `ExcludeClipboardContentFromMonitorProcessing = 1` so it stays 100% RAM-only and is NEVER
/// captured or persisted into `history.db`.
pub(crate) fn paste_sensitive_ephemeral_reentrant_safe(cell: &RefCell<WindowCtx>, secret: String) {
    let (hwnd, preview_hwnd, target_hwnd, mini_mode) = {
        let mut ctx = cell.borrow_mut();
        ctx.in_menu = true;
        (
            ctx.hwnd,
            ctx.preview_hwnd,
            ctx.target_hwnd,
            ctx.state.mini_mode,
        )
    };
    let copied = crate::win_clipboard::write_ephemeral_unicode(&secret);
    unsafe {
        if !preview_hwnd.is_null() {
            ShowWindow(preview_hwnd, SW_HIDE);
        }
        if target_hwnd != 0 {
            SetForegroundWindow(target_hwnd as HWND);
        }
        if !mini_mode {
            ShowWindow(hwnd, SW_HIDE);
        }
    }
    {
        let mut ctx = cell.borrow_mut();
        ctx.in_menu = false;
        ctx.command_result = None;
        if mini_mode {
            ctx.observed_sequence = unsafe { GetClipboardSequenceNumber() };
            ctx.invalidate();
        }
    }
    if copied {
        show_non_focus_toast(hwnd, "Secret copied (not saved to history) — Ctrl+V");
    } else {
        show_non_focus_toast(hwnd, "Failed to copy secret to clipboard");
    }
    if !mini_mode {
        unsafe { PostMessageW(hwnd, WM_CLOSE, 0, 0) };
    }
}

/// Places a single local file path onto the Windows clipboard as `CF_HDROP`.
fn copy_single_file_to_clipboard(path: &str) -> bool {
    crate::win_clipboard::write_hdrops(std::ptr::null_mut(), &[path])
}

/// Starts a non-blocking offline translation for a clip or a selected text slice (`FR-34`).
/// On first use (when no default target language has been configured yet), opens a quick Fluent 2
/// dialog to choose the default target language & engine preset first.
pub(crate) fn start_translate_clip_reentrant_safe(
    cell: &RefCell<WindowCtx>,
    id: u64,
    target_lang: Option<&'static str>,
    text_override: Option<String>,
) {
    if target_lang.is_none() {
        // Smart behind-the-scenes default on first Translate use (zero blocking modal friction!).
        let mut ctx = cell.borrow_mut();
        let configured = ctx
            .client
            .as_mut()
            .and_then(|c| c.get_translation_settings().ok())
            .is_some_and(|s| s.default_target_configured);
        if !configured {
            let default_lang = clipvaz_core::translation::DEFAULT_TARGET_LANG;
            ctx.last_translate_lang = default_lang.to_owned();
            if let Some(client) = ctx.client.as_mut() {
                let _ = client.set_translation_settings("fast", default_lang);
            }
        }
    }
    if let Some(lang) = target_lang {
        cell.borrow_mut().last_translate_lang = lang.to_owned();
    }

    // Route to AI Connector when preset == "ai", otherwise run Offline ONNX (`clipvaz-ml.exe`).
    let ai_route = {
        let mut ctx = cell.borrow_mut();
        let status = ctx
            .client
            .as_mut()
            .and_then(|c| c.get_translation_settings().ok());
        if status.as_ref().is_some_and(|s| s.preset == "ai") {
            let default_target = status
                .as_ref()
                .map(|s| s.default_target_lang.clone())
                .unwrap_or_else(|| clipvaz_core::translation::DEFAULT_TARGET_LANG.to_owned());
            let is_sens = ctx
                .state
                .items
                .iter()
                .find(|it| it.id == id)
                .is_some_and(|it| it.is_sensitive);
            let raw_text = match text_override.as_ref() {
                Some(sel) if !sel.trim().is_empty() => Some(sel.clone()),
                _ => ctx.client.as_mut().and_then(|c| c.get_clip_body(id).ok()),
            };
            Some((
                ctx.instance_key.clone(),
                ctx.ai_settings.clone(),
                default_target,
                is_sens,
                raw_text,
            ))
        } else {
            None
        }
    };
    if let Some((instance_key, ai_settings, default_target, is_sens, raw_text)) = ai_route {
        let Some(text) = raw_text else {
            let mut ctx = cell.borrow_mut();
            ctx.state.notice = Some("Unable to read clip text for AI translation".to_owned());
            ctx.invalidate();
            return;
        };
        let Some(dir) = clipvaz_core::translation::resolve_translation_direction(
            &text,
            &default_target,
            target_lang,
        ) else {
            return;
        };
        let target_name = clipvaz_core::translation::find_language(dir.target_lang)
            .map(|l| l.display_name)
            .unwrap_or(dir.target_lang);
        match crate::ai_client::execute_ai_translate(
            &instance_key,
            &ai_settings,
            target_name,
            &text,
            is_sens,
        ) {
            Ok(translated) => {
                let mut ctx = cell.borrow_mut();
                let src_name = clipvaz_core::translation::find_language(dir.source_lang)
                    .map(|l| l.display_name)
                    .unwrap_or(dir.source_lang);
                let tgt_name = clipvaz_core::translation::find_language(dir.target_lang)
                    .map(|l| l.display_name)
                    .unwrap_or(dir.target_lang);
                ctx.state.notice = Some(format!(
                    "{src_name} → {tgt_name} · Enter: Paste · Esc: Close"
                ));
                ctx.translation_card = Some(crate::popup::TranslationCardState {
                    source_lang: dir.source_lang.to_owned(),
                    target_lang: dir.target_lang.to_owned(),
                    text: translated,
                    running: false,
                    completed_chunks: 1,
                    total_chunks: 1,
                });
                ctx.invalidate();
            }
            Err(clipvaz_core::ai_adapter::AiError::Disabled)
            | Err(clipvaz_core::ai_adapter::AiError::MissingApiKey) => {
                let mut ctx = cell.borrow_mut();
                ctx.state.notice =
                    Some("AI isn't set up yet — switch to Quick (Offline) in Settings".to_owned());
                ctx.invalidate();
            }
            Err(clipvaz_core::ai_adapter::AiError::SensitiveBlocked) => {
                let mut ctx = cell.borrow_mut();
                ctx.state.notice = Some("Sensitive items cannot be translated".to_owned());
                ctx.invalidate();
            }
            Err(_) => {
                let mut ctx = cell.borrow_mut();
                ctx.state.notice = Some("AI translation failed (check endpoint)".to_owned());
                ctx.invalidate();
            }
        }
        return;
    }
    let result = {
        let mut ctx = cell.borrow_mut();
        ctx.client
            .as_mut()
            .map(|c| c.start_translate_clip(id, target_lang, None, text_override.as_deref()))
    };
    match result {
        Some(Ok(StartTranslateReply::Started(job))) => {
            let mut ctx = cell.borrow_mut();
            if job.phase == clipvaz_protocol::TranslationJobPhase::Completed {
                let src_name = clipvaz_core::translation::find_language(&job.source_lang)
                    .map(|l| l.display_name)
                    .unwrap_or(&job.source_lang);
                let tgt_name = clipvaz_core::translation::find_language(&job.target_lang)
                    .map(|l| l.display_name)
                    .unwrap_or(&job.target_lang);
                ctx.state.notice = Some(format!(
                    "{src_name} → {tgt_name} · Enter: Paste · Esc: Close"
                ));
                ctx.translation_card = Some(crate::popup::TranslationCardState {
                    source_lang: job.source_lang,
                    target_lang: job.target_lang,
                    text: job.translated_text.unwrap_or_default(),
                    running: false,
                    completed_chunks: job.total_chunks.max(1),
                    total_chunks: job.total_chunks.max(1),
                });
            } else {
                ctx.active_translate_job = Some(job.job_id);
                ctx.translate_spinner_tick = 0;
                let total = job.total_chunks.max(1);
                ctx.state.notice = Some("⠋ Translating… · Esc to stop".to_owned());
                ctx.translation_card = Some(crate::popup::TranslationCardState {
                    source_lang: job.source_lang,
                    target_lang: job.target_lang,
                    text: String::new(),
                    running: true,
                    completed_chunks: 0,
                    total_chunks: total,
                });
                let hwnd = ctx.hwnd;
                unsafe {
                    SetTimer(
                        hwnd,
                        crate::popup::TRANSLATE_POLL_TIMER_ID,
                        crate::popup::TRANSLATE_POLL_MS,
                        None,
                    );
                }
            }
            ctx.invalidate();
        }
        Some(Ok(StartTranslateReply::AddonMissing {
            preset,
            target_lang: resolved_target,
            model_label,
            download_size_mb,
        })) => {
            let started = {
                let mut ctx = cell.borrow_mut();
                ctx.client.as_mut().and_then(|c| {
                    c.install_translation_addon(&preset, Some(&resolved_target))
                        .ok()
                })
            };
            let mut ctx = cell.borrow_mut();
            if let Some(st) = started {
                ctx.addon_install = Some(crate::popup::AddonInstallUiState {
                    pending_clip_id: Some(id),
                    pending_target_lang: target_lang,
                    downloaded_bytes: st.downloaded_bytes,
                    total_bytes: st
                        .total_bytes
                        .max(u64::from(download_size_mb) * 1024 * 1024),
                });
                ctx.translate_spinner_tick = 0;
                ctx.state.notice = Some(format!(
                    "⠋ Getting language pack (~{download_size_mb} MB) · Esc to stop"
                ));
                let hwnd = ctx.hwnd;
                unsafe {
                    SetTimer(
                        hwnd,
                        crate::popup::ADDON_INSTALL_TIMER_ID,
                        crate::popup::ADDON_INSTALL_POLL_MS,
                        None,
                    );
                }
            } else {
                ctx.state.notice = Some(format!(
                    "Translation add-on missing: {model_label} (~{download_size_mb} MB)"
                ));
            }
            ctx.invalidate();
        }
        Some(Err(ClientError::Wire(clipvaz_protocol::WireErrorCode::PermissionDenied))) => {
            let mut ctx = cell.borrow_mut();
            ctx.state.notice = Some("Sensitive items cannot be translated".to_owned());
            ctx.invalidate();
        }
        Some(Err(ClientError::Wire(clipvaz_protocol::WireErrorCode::LimitExceeded))) => {
            let mut ctx = cell.borrow_mut();
            ctx.state.notice = Some("Text is too long to translate at once".to_owned());
            ctx.invalidate();
        }
        _ => {
            let mut ctx = cell.borrow_mut();
            ctx.state.notice = Some("Couldn't translate this text".to_owned());
            ctx.invalidate();
        }
    }
}

/// Dispatches clicks & keyboard submits inside Single-Window Sub-Views & Overlay Sheets.
pub(crate) fn execute_subview_hit_reentrant_safe(
    cell: &RefCell<WindowCtx>,
    hit: crate::subview_ui::SubViewHit,
) {
    use crate::subview_ui::SubViewHit;
    use crate::view_router::{ConfirmAction, OverlaySheet, Route};

    match hit {
        SubViewHit::Back => {
            let mut ctx = cell.borrow_mut();
            let _ = ctx.pop_route();
        }
        SubViewHit::QrSelectIndex(idx) => {
            let mut ctx = cell.borrow_mut();
            if let Route::QrView(q) = ctx.view_stack.current_mut()
                && idx < q.items.len()
            {
                q.selected_idx = idx;
                ctx.invalidate();
            }
        }
        SubViewHit::LanExtendTtl => {
            let mut ctx = cell.borrow_mut();
            if let Some(st) = ctx
                .client
                .as_mut()
                .and_then(|c| c.extend_lan_share_ttl(300).ok())
            {
                if let Route::QrView(q) = ctx.view_stack.current_mut()
                    && let Some(ref mut lan) = q.lan_receive
                {
                    lan.expires_at_ms = st.expires_at_ms;
                    lan.expired = !st.active;
                    lan.active_upload = st.active_upload;
                    lan.received_items = st.received_items;
                }
                ctx.state.notice = Some("Session extended +5 min".to_owned());
            } else {
                ctx.state.notice = Some("Session already expired — reopen /receive".to_owned());
            }
            ctx.invalidate();
        }
        SubViewHit::LanCommitItem(item_id) => {
            let mut ctx = cell.borrow_mut();
            if let Some(st) = ctx
                .client
                .as_mut()
                .and_then(|c| c.commit_lan_received_item(item_id, true).ok())
            {
                if let Route::QrView(q) = ctx.view_stack.current_mut()
                    && let Some(ref mut lan) = q.lan_receive
                {
                    lan.expires_at_ms = st.expires_at_ms;
                    lan.expired = !st.active;
                    lan.active_upload = st.active_upload;
                    lan.received_items = st.received_items;
                }
                ctx.state.notice = Some("Added to clipboard & history".to_owned());
            } else {
                ctx.state.notice = Some("Failed to add item to clipboard".to_owned());
            }
            ctx.invalidate();
        }
        SubViewHit::LanCommitAll => {
            let mut ctx = cell.borrow_mut();
            if let Some(st) = ctx
                .client
                .as_mut()
                .and_then(|c| c.commit_all_lan_received_items().ok())
            {
                if let Route::QrView(q) = ctx.view_stack.current_mut()
                    && let Some(ref mut lan) = q.lan_receive
                {
                    lan.expires_at_ms = st.expires_at_ms;
                    lan.expired = !st.active;
                    lan.active_upload = st.active_upload;
                    lan.received_items = st.received_items;
                }
                ctx.state.notice = Some("Saved all received items to history".to_owned());
            } else {
                ctx.state.notice = Some("Failed to save staged items".to_owned());
            }
            ctx.invalidate();
        }
        SubViewHit::LanDiscardItem(item_id) => {
            let mut ctx = cell.borrow_mut();
            if let Some(st) = ctx
                .client
                .as_mut()
                .and_then(|c| c.discard_lan_received_item(item_id).ok())
            {
                if let Route::QrView(q) = ctx.view_stack.current_mut()
                    && let Some(ref mut lan) = q.lan_receive
                {
                    lan.expires_at_ms = st.expires_at_ms;
                    lan.expired = !st.active;
                    lan.active_upload = st.active_upload;
                    lan.received_items = st.received_items;
                }
                ctx.state.notice = Some("Removed staged item".to_owned());
            }
            ctx.invalidate();
        }
        SubViewHit::QrCopyPayload => {
            let payload_opt = {
                let ctx = cell.borrow();
                match ctx.view_stack.current() {
                    Route::QrView(q) => q.active_item().map(|it| it.payload.clone()),
                    _ => None,
                }
            };
            if let Some(text) = payload_opt {
                paste_text_reentrant_safe(cell, text);
            }
        }
        SubViewHit::QrCopyImage => {
            let qr_opt = {
                let ctx = cell.borrow();
                match ctx.view_stack.current() {
                    Route::QrView(q) => q.active_item().map(|it| it.matrix.clone()),
                    _ => None,
                }
            };
            if let Some(matrix) = qr_opt {
                let quiet = 4usize;
                let total = matrix.size + quiet * 2;
                let scale = (320 / total).max(4);
                let dim = (total * scale) as u32;
                let mut bgra = vec![255u8; (dim as usize) * (dim as usize) * 4];
                for my in 0..matrix.size {
                    for mx in 0..matrix.size {
                        if matrix.get(mx, my) {
                            for dy in 0..scale {
                                for dx in 0..scale {
                                    let px = (mx + quiet) * scale + dx;
                                    let py = (my + quiet) * scale + dy;
                                    let idx = (py * (dim as usize) + px) * 4;
                                    bgra[idx] = 15;
                                    bgra[idx + 1] = 17;
                                    bgra[idx + 2] = 23;
                                    bgra[idx + 3] = 255;
                                }
                            }
                        }
                    }
                }
                let ok = crate::screen_tools::copy_bgra_to_clipboard_dib(dim, dim, &bgra);
                let mut ctx = cell.borrow_mut();
                ctx.state.notice = Some(if ok {
                    "QR image copied to clipboard".to_owned()
                } else {
                    "Failed to copy QR image".to_owned()
                });
                ctx.invalidate();
            }
        }
        SubViewHit::TemplateOpenVarMenu => {
            let (hwnd, dpi, dark, palette) = {
                let mut ctx = cell.borrow_mut();
                ctx.in_menu = true;
                (ctx.hwnd, ctx.effective_dpi(), ctx.dark, ctx.palette)
            };
            let mut pt = windows_sys::Win32::Foundation::POINT::default();
            unsafe { windows_sys::Win32::UI::WindowsAndMessaging::GetCursorPos(&mut pt) };
            let presets: &[(usize, &str, &str)] = &[
                (1, "Date  ·  {{date}}", "{{date}}"),
                (2, "Time  ·  {{time}}", "{{time}}"),
                (3, "Date & Time  ·  {{datetime}}", "{{datetime}}"),
                (4, "Day  ·  {{day}}", "{{day}}"),
                (5, "ISO Timestamp  ·  {{iso}}", "{{iso}}"),
                (6, "Unix Epoch  ·  {{unix}}", "{{unix}}"),
                (7, "UUID  ·  {{uuid}}", "{{uuid}}"),
                (8, "Clipboard  ·  {{clip}}", "{{clip}}"),
                (9, "User  ·  {{user}}", "{{user}}"),
                (20, "Text input  ·  {{label}}", "{{label}}"),
                (
                    21,
                    "Default value  ·  {{label=Default}}",
                    "{{label=Default}}",
                ),
                (
                    22,
                    "Single choice  ·  {{label|A|B}}",
                    "{{label|Option A|Option B}}",
                ),
                (
                    23,
                    "Multi-select  ·  {{label+A+B}}",
                    "{{label+Item A+Item B}}",
                ),
            ];
            let mut items = Vec::with_capacity(presets.len() + 1);
            for &(id, label, _) in presets {
                if id == 20 {
                    items.push(MenuItem::Separator);
                }
                items.push(MenuItem::action(id, label));
            }
            let chosen =
                crate::fluent_menu::show_fluent_menu(hwnd, pt.x, pt.y, dpi, dark, palette, items);
            let mut ctx = cell.borrow_mut();
            ctx.in_menu = false;
            if let Some((_, _, tok)) = presets.iter().find(|(id, _, _)| *id == chosen)
                && !ctx.subview_body_hwnd.is_null()
            {
                let wtok: Vec<u16> = OsStr::new(tok)
                    .encode_wide()
                    .chain(std::iter::once(0))
                    .collect();
                unsafe {
                    windows_sys::Win32::UI::WindowsAndMessaging::SendMessageW(
                        ctx.subview_body_hwnd,
                        0x00C2, /* EM_REPLACESEL */
                        1,
                        wtok.as_ptr() as isize,
                    );
                    windows_sys::Win32::UI::Input::KeyboardAndMouse::SetFocus(
                        ctx.subview_body_hwnd,
                    );
                }
                let body = crate::popup_chrome::read_window_text(ctx.subview_body_hwnd)
                    .replace("\r\n", "\n");
                let dark = ctx.dark;
                let fg = ctx.palette.fg;
                let accent = ctx.palette.accent;
                crate::rich_edit::apply_template_chip_colors(
                    ctx.subview_body_hwnd,
                    &body,
                    dark,
                    crate::render::Palette::field_bg(dark),
                    fg,
                    accent,
                );
                if let Route::TemplateEditor(tf) = ctx.view_stack.current_mut() {
                    tf.body = body;
                    tf.error = None;
                }
                ctx.invalidate();
            }
        }
        SubViewHit::TemplateManageApps => {
            let (cur_apps, active_app) = {
                let ctx = cell.borrow();
                let apps = match ctx.view_stack.current() {
                    Route::TemplateEditor(tf) => tf.target_apps.clone(),
                    _ => Vec::new(),
                };
                (apps, ctx.target_exe.clone().unwrap_or_default())
            };
            let mut items = vec![MenuItem::action(1, "All apps").checked(cur_apps.is_empty())];
            let has_active = !active_app.is_empty()
                && cur_apps.iter().any(|a| a.eq_ignore_ascii_case(&active_app));
            if !active_app.is_empty() {
                items
                    .push(MenuItem::action(2, format!("Only in {active_app}")).checked(has_active));
            }
            for (i, app) in cur_apps.iter().enumerate() {
                if !app.eq_ignore_ascii_case(&active_app) {
                    items.push(MenuItem::action(100 + i, format!("Remove {app}")));
                }
            }
            let chosen = show_settings_dropdown_reentrant_safe(cell, items);
            let mut ctx = cell.borrow_mut();
            if let Route::TemplateEditor(tf) = ctx.view_stack.current_mut() {
                if chosen == 1 {
                    tf.target_apps.clear();
                } else if chosen == 2 && !active_app.is_empty() {
                    if let Some(pos) = tf
                        .target_apps
                        .iter()
                        .position(|a| a.eq_ignore_ascii_case(&active_app))
                    {
                        tf.target_apps.remove(pos);
                    } else {
                        tf.target_apps.push(active_app);
                    }
                } else if chosen >= 100
                    && let Some(app) = cur_apps.get(chosen - 100)
                    && let Some(pos) = tf
                        .target_apps
                        .iter()
                        .position(|a| a.eq_ignore_ascii_case(app))
                {
                    tf.target_apps.remove(pos);
                }
            }
            ctx.invalidate();
        }
        SubViewHit::TemplateToggleGlobal => {
            let mut ctx = cell.borrow_mut();
            if let Route::TemplateEditor(tf) = ctx.view_stack.current_mut() {
                tf.is_global = !tf.is_global;
            }
            ctx.invalidate();
        }
        SubViewHit::TemplateSave => {
            let mut ctx = cell.borrow_mut();
            let title = crate::popup_chrome::read_window_text(ctx.subview_title_hwnd)
                .trim()
                .to_owned();
            let body =
                crate::popup_chrome::read_window_text(ctx.subview_body_hwnd).replace("\r\n", "\n");
            if title.is_empty() || body.trim().is_empty() {
                if let Route::TemplateEditor(tf) = ctx.view_stack.current_mut() {
                    tf.error = Some("Title and body are required".to_owned());
                }
                ctx.invalidate();
                return;
            }
            let edit_meta = match ctx.view_stack.current() {
                Route::TemplateEditor(tf) => Some((
                    tf.editing_id,
                    tf.converting_clip_id,
                    tf.shortcut.clone(),
                    tf.body.clone(),
                    tf.target_apps.clone(),
                    tf.is_global,
                )),
                _ => None,
            };
            let Some((
                editing_id,
                converting_clip_id,
                shortcut,
                initial_body,
                target_apps,
                is_global,
            )) = edit_meta
            else {
                return;
            };
            let saved_ok = if let Some(tid) = editing_id {
                let ver = ctx
                    .state
                    .templates
                    .iter()
                    .find(|t| t.id == tid)
                    .map(|t| t.version)
                    .unwrap_or(1);
                ctx.client
                    .as_mut()
                    .and_then(|c| c.update_template(tid, ver, title, shortcut, body).ok())
                    .map(|t| t.id)
            } else if let Some(cid) = converting_clip_id {
                if body != initial_body {
                    ctx.client
                        .as_mut()
                        .and_then(|c| c.create_template(title, shortcut, body).ok())
                        .map(|t| t.id)
                } else {
                    ctx.client
                        .as_mut()
                        .and_then(|c| c.convert_clip_to_template(cid, title, shortcut).ok())
                        .map(|t| t.id)
                }
            } else {
                ctx.client
                    .as_mut()
                    .and_then(|c| c.create_template(title, shortcut, body).ok())
                    .map(|t| t.id)
            };
            if let Some(tid) = saved_ok {
                let multi_ws = ctx.workspaces.len() > 1;
                let mut scope_err = false;
                if let Some(client) = ctx.client.as_mut() {
                    if client.set_template_target_apps(tid, target_apps).is_err() {
                        scope_err = true;
                    }
                    if multi_ws && client.toggle_item_global(true, tid, is_global).is_err() {
                        scope_err = true;
                    }
                }
                ctx.state.active_tab = ActiveTab::Templates;
                ctx.state.selected_template_id = Some(tid);
                ctx.state.notice = Some(if scope_err {
                    "Template saved, but workspace/app scope failed to update".to_owned()
                } else {
                    "Template saved".to_owned()
                });
                ctx.refresh_templates();
                let _ = ctx.pop_route();
            } else {
                if let Route::TemplateEditor(tf) = ctx.view_stack.current_mut() {
                    tf.error = Some("Invalid template or placeholder syntax".to_owned());
                }
                ctx.invalidate();
            }
        }
        SubViewHit::OcrTrimClean => {
            let mut ctx = cell.borrow_mut();
            if let Route::OcrView(ocr) = ctx.view_stack.current_mut() {
                let mut cur = clipvaz_core::smart_chips::strip_hidden_chars(&ocr.text);
                if let Ok(unwrapped) = apply_transform(&cur, TransformOp::UnwrapPdfParagraphs) {
                    cur = unwrapped;
                }
                if let Ok(s) = apply_transform(&cur, TransformOp::TrimLines) {
                    cur = s;
                }
                ocr.text = cur;
            }
            ctx.sync_subview_controls();
            ctx.state.notice = Some("Cleaned up text".to_owned());
            ctx.invalidate();
        }
        SubViewHit::OcrRevert => {
            let mut ctx = cell.borrow_mut();
            if let Route::OcrView(ocr) = ctx.view_stack.current_mut() {
                ocr.text = ocr.original_text.clone();
            }
            ctx.sync_subview_controls();
            ctx.state.notice = Some("Restored original text".to_owned());
            ctx.invalidate();
        }
        SubViewHit::OcrSelectEngine => {
            let src_clip = match cell.borrow().view_stack.current() {
                Route::OcrView(o) => o.source_clip_id,
                _ => None,
            };
            show_ocr_engine_menu_reentrant_safe(cell, src_clip);
        }
        SubViewHit::OcrCopyOnly => {
            let text = match cell.borrow().view_stack.current() {
                Route::OcrView(o) => o.text.clone(),
                _ => String::new(),
            };
            if !text.trim().is_empty() {
                copy_text_only_reentrant_safe(cell, text);
                let mut ctx = cell.borrow_mut();
                ctx.state.notice = Some("Copied text".to_owned());
                ctx.invalidate();
            }
        }
        SubViewHit::OcrSaveAsClip => {
            let text = match cell.borrow().view_stack.current() {
                Route::OcrView(o) => o.text.clone(),
                _ => String::new(),
            };
            if !text.trim().is_empty() {
                copy_text_only_reentrant_safe(cell, text);
                let mut ctx = cell.borrow_mut();
                let _ = ctx.pop_route();
                ctx.refresh_query();
                unsafe {
                    SetTimer(
                        ctx.hwnd,
                        crate::popup::DELAYED_REFRESH_TIMER_ID,
                        crate::popup::DELAYED_REFRESH_MS,
                        None,
                    );
                }
                ctx.state.notice = Some("Saved as new clip in history".to_owned());
                ctx.invalidate();
            }
        }
        SubViewHit::OcrPaste => {
            let text = {
                let ctx = cell.borrow();
                let full = match ctx.view_stack.current() {
                    Route::OcrView(o) => o.text.clone(),
                    _ => String::new(),
                };
                if !ctx.subview_body_hwnd.is_null() {
                    const EM_GETSEL: u32 = 0x00B0;
                    let mut start: u32 = 0;
                    let mut end: u32 = 0;
                    unsafe {
                        windows_sys::Win32::UI::WindowsAndMessaging::SendMessageW(
                            ctx.subview_body_hwnd,
                            EM_GETSEL,
                            (&mut start as *mut u32) as usize,
                            (&mut end as *mut u32) as isize,
                        );
                    }
                    if end > start {
                        let raw = crate::popup_chrome::read_window_text(ctx.subview_body_hwnd);
                        slice_utf16_range(&raw, start, end).unwrap_or(full)
                    } else {
                        full
                    }
                } else {
                    full
                }
            };
            if !text.trim().is_empty() {
                {
                    let mut ctx = cell.borrow_mut();
                    let _ = ctx.pop_route();
                }
                paste_text_reentrant_safe(cell, text);
            }
        }
        SubViewHit::OcrGrabChip(val) => {
            copy_text_only_reentrant_safe(cell, val);
            let mut ctx = cell.borrow_mut();
            ctx.state.notice = Some("Copied extracted item".to_owned());
            ctx.invalidate();
        }
        SubViewHit::PickSelectFormat(idx) => {
            let mut ctx = cell.borrow_mut();
            if let Route::PickView(pv) = ctx.view_stack.current_mut() {
                pv.format_idx = idx;
                ctx.invalidate();
            }
        }
        SubViewHit::PickCopy => {
            let text = match cell.borrow().view_stack.current() {
                Route::PickView(pv) => Some(pv.formatted()),
                _ => None,
            };
            if let Some(txt) = text {
                copy_text_only_reentrant_safe(cell, txt.clone());
                let mut ctx = cell.borrow_mut();
                let _ = ctx.pop_route();
                ctx.state.notice = Some(format!("Added {txt} to clipboard & history"));
                ctx.refresh_query();
                unsafe {
                    SetTimer(
                        ctx.hwnd,
                        crate::popup::DELAYED_REFRESH_TIMER_ID,
                        crate::popup::DELAYED_REFRESH_MS,
                        None,
                    );
                }
                ctx.invalidate();
            }
        }
        SubViewHit::PickPaste => {
            let text = match cell.borrow().view_stack.current() {
                Route::PickView(pv) => Some(pv.formatted()),
                _ => None,
            };
            if let Some(txt) = text {
                {
                    let mut ctx = cell.borrow_mut();
                    let _ = ctx.pop_route();
                }
                paste_text_reentrant_safe(cell, txt);
            }
        }
        SubViewHit::PickAgain => {
            {
                let mut ctx = cell.borrow_mut();
                let _ = ctx.pop_route();
            }
            crate::popup::run_screen_tool_from_subview(
                cell,
                clipvaz_core::mini_tools::CommandAction::PickColor,
            );
        }
        SubViewHit::SnipCopy => {
            let img = match cell.borrow().view_stack.current() {
                Route::SnipView(sv) => Some((sv.w, sv.h, sv.bgra.clone())),
                _ => None,
            };
            if let Some((w, h, bgra)) = img {
                let ok = crate::screen_tools::copy_bgra_to_clipboard_dib(w, h, &bgra);
                let mut ctx = cell.borrow_mut();
                let _ = ctx.pop_route();
                ctx.state.notice = Some(if ok {
                    format!("Screenshot ({w}×{h}) added to clipboard & history")
                } else {
                    "Failed to copy screenshot".to_owned()
                });
                ctx.refresh_query();
                if ok {
                    unsafe {
                        SetTimer(
                            ctx.hwnd,
                            crate::popup::DELAYED_REFRESH_TIMER_ID,
                            crate::popup::DELAYED_REFRESH_MS,
                            None,
                        );
                    }
                }
                ctx.invalidate();
            }
        }
        SubViewHit::SnipPaste => {
            let img = match cell.borrow().view_stack.current() {
                Route::SnipView(sv) => Some((sv.w, sv.h, sv.bgra.clone())),
                _ => None,
            };
            if let Some((w, h, bgra)) = img {
                let ok = crate::screen_tools::copy_bgra_to_clipboard_dib(w, h, &bgra);
                if !ok {
                    let mut ctx = cell.borrow_mut();
                    ctx.state.notice = Some("Failed to copy screenshot".to_owned());
                    ctx.invalidate();
                    return;
                }
                let (hwnd, preview_hwnd, target_hwnd, mini_mode) = {
                    let mut ctx = cell.borrow_mut();
                    let _ = ctx.pop_route();
                    ctx.in_menu = true;
                    (
                        ctx.hwnd,
                        ctx.preview_hwnd,
                        ctx.target_hwnd,
                        ctx.state.mini_mode,
                    )
                };
                unsafe {
                    if !preview_hwnd.is_null() {
                        ShowWindow(preview_hwnd, SW_HIDE);
                    }
                    if target_hwnd != 0 {
                        SetForegroundWindow(target_hwnd as HWND);
                    }
                    if !mini_mode {
                        ShowWindow(hwnd, SW_HIDE);
                    }
                }
                if target_hwnd != 0 {
                    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
                        INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_KEYUP, SendInput,
                        VK_CONTROL, VK_V,
                    };
                    let mut inputs = [
                        INPUT {
                            r#type: INPUT_KEYBOARD,
                            Anonymous: INPUT_0 {
                                ki: KEYBDINPUT {
                                    wVk: VK_CONTROL,
                                    wScan: 0,
                                    dwFlags: 0,
                                    time: 0,
                                    dwExtraInfo: 0,
                                },
                            },
                        },
                        INPUT {
                            r#type: INPUT_KEYBOARD,
                            Anonymous: INPUT_0 {
                                ki: KEYBDINPUT {
                                    wVk: VK_V,
                                    wScan: 0,
                                    dwFlags: 0,
                                    time: 0,
                                    dwExtraInfo: 0,
                                },
                            },
                        },
                        INPUT {
                            r#type: INPUT_KEYBOARD,
                            Anonymous: INPUT_0 {
                                ki: KEYBDINPUT {
                                    wVk: VK_V,
                                    wScan: 0,
                                    dwFlags: KEYEVENTF_KEYUP,
                                    time: 0,
                                    dwExtraInfo: 0,
                                },
                            },
                        },
                        INPUT {
                            r#type: INPUT_KEYBOARD,
                            Anonymous: INPUT_0 {
                                ki: KEYBDINPUT {
                                    wVk: VK_CONTROL,
                                    wScan: 0,
                                    dwFlags: KEYEVENTF_KEYUP,
                                    time: 0,
                                    dwExtraInfo: 0,
                                },
                            },
                        },
                    ];
                    unsafe {
                        SendInput(
                            inputs.len() as u32,
                            inputs.as_mut_ptr(),
                            std::mem::size_of::<INPUT>() as i32,
                        );
                    }
                }
                let mut ctx = cell.borrow_mut();
                ctx.in_menu = false;
                ctx.state.notice = Some(if target_hwnd != 0 {
                    format!("Screenshot ({w}×{h}) pasted")
                } else {
                    format!("Screenshot ({w}×{h}) copied — press Ctrl+V")
                });
                ctx.invalidate();
            }
        }
        SubViewHit::SnipAgain => {
            {
                let mut ctx = cell.borrow_mut();
                let _ = ctx.pop_route();
            }
            crate::popup::run_screen_tool_from_subview(
                cell,
                clipvaz_core::mini_tools::CommandAction::SnipImage,
            );
        }
        SubViewHit::ConfirmCancel(cleanup_path) => {
            if let Some(p) = cleanup_path {
                let _ = std::fs::remove_file(p);
            }
            let mut ctx = cell.borrow_mut();
            let _ = ctx.view_stack.close_overlay();
            ctx.sync_subview_controls();
            ctx.invalidate();
        }
        SubViewHit::ConfirmAccept(action) => {
            {
                let mut ctx = cell.borrow_mut();
                let _ = ctx.view_stack.close_overlay();
                ctx.sync_subview_controls();
            }
            match action {
                ConfirmAction::ClearHistory { rev } => {
                    let mut ctx = cell.borrow_mut();
                    if let Some(client) = ctx.client.as_mut() {
                        match client.clear_history(rev) {
                            Ok(_) => {
                                ctx.state.notice = Some("History cleared".to_owned());
                                ctx.reconnect_and_refresh();
                            }
                            Err(_) => {
                                ctx.state.notice = Some("History changed — retry Clear".to_owned());
                                ctx.reconnect_and_refresh();
                            }
                        }
                    }
                    ctx.invalidate();
                }
                ConfirmAction::ExportConfigPack => {
                    let hwnd = cell.borrow().hwnd;
                    if let Some(path) = pick_json_file_path(hwnd, true) {
                        let mut ctx = cell.borrow_mut();
                        if let Some(client) = ctx.client.as_mut() {
                            match client
                                .export_config_pack()
                                .ok()
                                .and_then(|j| std::fs::write(&path, j).ok())
                            {
                                Some(()) => {
                                    ctx.state.notice = Some("Config pack exported".to_owned())
                                }
                                None => ctx.state.notice = Some("Config export failed".to_owned()),
                            }
                        }
                        ctx.invalidate();
                    }
                }
                ConfirmAction::ImportConfigPack => {
                    let hwnd = cell.borrow().hwnd;
                    if let Some(path) = pick_json_file_path(hwnd, false) {
                        let mut ctx = cell.borrow_mut();
                        match std::fs::read_to_string(&path) {
                            Ok(json) => {
                                if let Some(client) = ctx.client.as_mut() {
                                    match client.import_config_pack(json) {
                                        Ok((tpls, bl)) => {
                                            ctx.state.notice = Some(format!(
                                                "Imported ({tpls} templates, {bl} excluded apps)"
                                            ));
                                            ctx.reconnect_and_refresh();
                                            ctx.refresh_templates();
                                        }
                                        Err(_) => {
                                            ctx.state.notice =
                                                Some("Invalid config pack JSON".to_owned());
                                        }
                                    }
                                }
                            }
                            Err(_) => {
                                ctx.state.notice =
                                    Some("Could not read config pack file".to_owned());
                            }
                        }
                        ctx.invalidate();
                    }
                }
                ConfirmAction::SafeTerminalPaste { flattened, .. } => {
                    paste_text_reentrant_safe(cell, flattened);
                }
                ConfirmAction::PasteSensitive { clip_id } => {
                    paste_sensitive_confirmed_reentrant_safe(cell, clip_id);
                }
                ConfirmAction::ClearTranslationPacks => {
                    let mut ctx = cell.borrow_mut();
                    if let Some(client) = ctx.client.as_mut() {
                        match client.remove_translation_addon(None) {
                            Ok(_) => {
                                ctx.refresh_settings_cache();
                                ctx.state.notice =
                                    Some("Offline translation packs removed".to_owned());
                            }
                            Err(_) => {
                                ctx.state.notice =
                                    Some("Could not remove translation packs".to_owned());
                            }
                        }
                    }
                    ctx.invalidate();
                }
                ConfirmAction::DeleteWorkspace { id, name } => {
                    let mut ctx = cell.borrow_mut();
                    if let Some(client) = ctx.client.as_mut() {
                        match client.delete_workspace(id, true) {
                            Ok((ws_list, act, pr)) => {
                                ctx.workspaces = ws_list;
                                ctx.active_workspace_id = act;
                                ctx.presentation = pr;
                                ctx.state.selected_id = None;
                                ctx.preview.clip_id = None;
                                ctx.hide_preview();
                                ctx.refresh_query();
                                ctx.state.notice =
                                    Some(format!("Deleted \"{name}\" · items moved to Personal"));
                            }
                            Err(_) => {
                                ctx.state.notice =
                                    Some(format!("Could not delete workspace \"{name}\""));
                            }
                        }
                    }
                    ctx.invalidate();
                }
            }
        }
        SubViewHit::TemplateVarsCancel => {
            let mut ctx = cell.borrow_mut();
            let _ = ctx.view_stack.close_overlay();
            ctx.sync_subview_controls();
            ctx.state.notice = Some("Template cancelled".to_owned());
            ctx.invalidate();
        }
        SubViewHit::TemplateVarPickOption(opt_idx) => {
            let mut ctx = cell.borrow_mut();
            if let Some(OverlaySheet::TemplateVars(tv)) = ctx.view_stack.overlay_mut()
                && let Some(opt) = tv
                    .options
                    .get(tv.active_idx)
                    .and_then(|opts| opts.get(opt_idx))
                    .cloned()
            {
                if tv.active_idx < tv.values.len() {
                    tv.values[tv.active_idx] = opt;
                } else {
                    tv.values.push(opt);
                }
            }
            ctx.sync_subview_controls();
            ctx.invalidate();
        }
        SubViewHit::TemplateVarsNext => {
            let finished = {
                let mut ctx = cell.borrow_mut();
                let val = crate::popup_chrome::read_window_text(ctx.subview_title_hwnd);
                let mut done = None;
                if let Some(OverlaySheet::TemplateVars(tv)) = ctx.view_stack.overlay_mut() {
                    if tv.active_idx < tv.values.len() {
                        tv.values[tv.active_idx] = val;
                    } else {
                        tv.values.push(val);
                    }
                    if tv.active_idx + 1 >= tv.variables.len() {
                        let pairs: Vec<(String, String)> = tv
                            .variables
                            .iter()
                            .cloned()
                            .zip(tv.values.iter().cloned())
                            .collect();
                        done = Some((tv.template_id, pairs, tv.adhoc_body.clone()));
                    } else {
                        tv.active_idx += 1;
                    }
                }
                if done.is_some() {
                    let _ = ctx.view_stack.close_overlay();
                }
                ctx.sync_subview_controls();
                ctx.invalidate();
                done
            };
            if let Some((tid, vals, adhoc_body)) = finished {
                if let Some(mut text) = adhoc_body {
                    for (ph, val) in vals {
                        text = text.replace(&ph, &val);
                    }
                    paste_text_reentrant_safe(cell, text);
                } else {
                    let mut ctx = cell.borrow_mut();
                    let ver = ctx
                        .state
                        .templates
                        .iter()
                        .find(|t| t.id == tid)
                        .map(|t| t.version)
                        .unwrap_or(1);
                    let (thwnd, tpid, seq) =
                        (ctx.target_hwnd, ctx.target_pid, ctx.observed_sequence);
                    if let Some(client) = ctx.client.as_mut() {
                        ctx.state.notice = Some(
                            match client.use_template(tid, ver, vals, thwnd, tpid, seq) {
                                Ok(status) if status.insertion == InsertionState::Full => {
                                    "Template pasted".to_owned()
                                }
                                Ok(_) => "Template copied — press Ctrl+V".to_owned(),
                                Err(_) => "Could not paste template".to_owned(),
                            },
                        );
                    }
                    ctx.invalidate();
                }
            }
        }
        SubViewHit::SettingsToggleCapture => {
            let mut ctx = cell.borrow_mut();
            let is_paused = ctx.state.paused_until_ms.is_some();
            if is_paused {
                if let Some(client) = ctx.client.as_mut() {
                    let _ = client.pause_capture(0);
                }
                if ctx.state.capture != CaptureMode::Active {
                    ctx.toggle_capture();
                } else {
                    ctx.reconnect_and_refresh();
                }
                ctx.state.notice = Some("Clipboard history resumed".to_owned());
            } else {
                ctx.toggle_capture();
                let active = ctx.state.capture == CaptureMode::Active;
                ctx.state.notice = Some(if active {
                    "Clipboard history enabled".to_owned()
                } else {
                    "Clipboard history paused".to_owned()
                });
            }
            ctx.refresh_settings_cache();
            ctx.invalidate();
        }
        SubViewHit::SettingsToggleAutostart => {
            let mut ctx = cell.borrow_mut();
            let next = !ctx.state.autostart_enabled;
            if let Some(client) = ctx.client.as_mut()
                && client.set_autostart(next).is_ok()
            {
                ctx.state.autostart_enabled = next;
                ctx.state.notice = Some(if next {
                    "Launch at login enabled".to_owned()
                } else {
                    "Launch at login disabled".to_owned()
                });
            }
            ctx.invalidate();
        }
        SubViewHit::SettingsCycleHotkey => {
            let (cur, conflicted) = {
                let mut ctx = cell.borrow_mut();
                let probed = ctx
                    .client
                    .as_mut()
                    .and_then(|c| c.probe_hotkey_conflicts().ok())
                    .unwrap_or_default();
                (ctx.settings_cache.hotkey_preset.clone(), probed)
            };
            let labels: Vec<String> = clipvaz_protocol::HotkeyPreset::ALL
                .iter()
                .map(|preset| {
                    if conflicted.iter().any(|c| c == preset.as_slug()) {
                        format!("{} (In use)", preset.label())
                    } else {
                        preset.label().to_owned()
                    }
                })
                .collect();
            let items: Vec<MenuItem> = clipvaz_protocol::HotkeyPreset::ALL
                .iter()
                .zip(labels.iter())
                .enumerate()
                .map(|(i, (preset, lbl))| {
                    MenuItem::action(i + 1, lbl.as_str()).checked(preset.as_slug() == cur)
                })
                .collect();
            let chosen = show_settings_dropdown_reentrant_safe(cell, items);
            if chosen >= 1 && chosen <= clipvaz_protocol::HotkeyPreset::ALL.len() {
                let preset = clipvaz_protocol::HotkeyPreset::ALL[chosen - 1];
                let (next_key, next_lbl) = (preset.as_slug(), preset.label());
                let mut ctx = cell.borrow_mut();
                if let Some(client) = ctx.client.as_mut() {
                    match client.set_hotkey_preset(next_key) {
                        Ok(_) => {
                            ctx.settings_cache.hotkey_preset = next_key.to_owned();
                            ctx.settings_cache.hotkey_conflict = false;
                            ctx.state.notice = Some(format!("Shortcut set to {next_lbl}"));
                        }
                        Err(_) => {
                            ctx.state.notice = Some(format!("{next_lbl} unavailable or in use"));
                        }
                    }
                    ctx.invalidate();
                }
            }
        }
        SubViewHit::SettingsToggleLocale => {
            let is_id = cell.borrow().state.is_id();
            let items = vec![
                MenuItem::action(1, "English").checked(!is_id),
                MenuItem::action(2, "Bahasa Indonesia").checked(is_id),
            ];
            let chosen = show_settings_dropdown_reentrant_safe(cell, items);
            if chosen == 1 || chosen == 2 {
                let next = if chosen == 2 { "id" } else { "en" };
                let mut ctx = cell.borrow_mut();
                if let Some(client) = ctx.client.as_mut()
                    && client.set_locale(next).is_ok()
                {
                    ctx.state.locale = next.to_owned();
                    let title = if next == "id" {
                        w!("Clipvaz — Riwayat")
                    } else {
                        w!("Clipvaz — History")
                    };
                    unsafe {
                        windows_sys::Win32::UI::WindowsAndMessaging::SetWindowTextW(ctx.hwnd, title)
                    };
                    ctx.state.notice = Some(if next == "id" {
                        "Bahasa diubah ke Indonesia".to_owned()
                    } else {
                        "Language switched to English".to_owned()
                    });
                }
                ctx.invalidate();
            }
        }
        SubViewHit::SettingsCycleUiScale => {
            let presets = crate::ui_prefs::UI_SCALE_PRESETS;
            let cur = cell.borrow().ui_scale_pct;
            let items: Vec<MenuItem> = presets
                .iter()
                .enumerate()
                .map(|(i, &p)| MenuItem::action(i + 1, format!("{p}%")).checked(p == cur))
                .collect();
            let chosen = show_settings_dropdown_reentrant_safe(cell, items);
            if chosen >= 1 && chosen <= presets.len() {
                let next = presets[chosen - 1];
                let mut ctx = cell.borrow_mut();
                ctx.apply_ui_scale(next);
                ctx.state.notice = Some(format!("Text size set to {next}%"));
                ctx.invalidate();
            }
        }
        SubViewHit::SettingsScreenProtectionMenu => {
            let (blur, hide, auto_blur) = {
                let ctx = cell.borrow();
                (
                    ctx.state.privacy_blur,
                    ctx.hide_from_capture,
                    ctx.auto_blur_calls,
                )
            };
            let items = vec![
                MenuItem::action(1, "Auto (blur during calls)")
                    .checked(!blur && !hide && auto_blur),
                MenuItem::action(2, "Always hide from capture").checked(!blur && hide),
                MenuItem::action(3, "Blur previews now").checked(blur),
                MenuItem::action(4, "Off").checked(!blur && !hide && !auto_blur),
            ];
            let chosen = show_settings_dropdown_reentrant_safe(cell, items);
            if chosen == 0 {
                return;
            }
            let mut ctx = cell.borrow_mut();
            match chosen {
                1 => {
                    ctx.state.privacy_blur = false;
                    ctx.hide_from_capture = false;
                    ctx.auto_blur_calls = true;
                    ctx.state.notice = Some("Screen sharing: Auto (calls)".to_owned());
                }
                2 => {
                    ctx.state.privacy_blur = false;
                    ctx.hide_from_capture = true;
                    ctx.auto_blur_calls = false;
                    ctx.state.notice = Some("Hidden from screen capture".to_owned());
                }
                3 => {
                    ctx.state.privacy_blur = true;
                    ctx.hide_preview();
                    ctx.state.notice = Some("Previews blurred on screen".to_owned());
                }
                4 => {
                    ctx.state.privacy_blur = false;
                    ctx.hide_from_capture = false;
                    ctx.auto_blur_calls = false;
                    ctx.state.notice = Some("Screen sharing protection off".to_owned());
                }
                _ => return,
            }
            ctx.apply_screen_capture_affinity();
            ctx.persist_ui_prefs();
            ctx.invalidate();
        }
        SubViewHit::SettingsToggleSourceTitle => {
            let mut ctx = cell.borrow_mut();
            let next = !ctx.settings_cache.source_title_enabled;
            if let Some(client) = ctx.client.as_mut()
                && client.set_source_title_enabled(next).is_ok()
            {
                ctx.settings_cache.source_title_enabled = next;
                ctx.state.notice = Some(if next {
                    "Window title capture enabled".to_owned()
                } else {
                    "Window title capture disabled".to_owned()
                });
            }
            ctx.invalidate();
        }
        SubViewHit::SettingsCycleTransLang => {
            let langs = clipvaz_core::translation::SUPPORTED_LANGUAGES;
            let (cur, pack_bytes) = {
                let ctx = cell.borrow();
                (
                    ctx.settings_cache.trans_lang.clone(),
                    ctx.settings_cache.trans_disk_bytes,
                )
            };
            let mut items: Vec<MenuItem> = langs
                .iter()
                .enumerate()
                .map(|(i, l)| {
                    MenuItem::action(i + 1, l.display_name)
                        .checked(l.code.eq_ignore_ascii_case(&cur))
                })
                .collect();
            let remove_cmd = langs.len() + 1;
            if pack_bytes > 0 {
                let sz = clipvaz_core::file_list::format_file_size(pack_bytes);
                items.push(MenuItem::Separator);
                items.push(
                    MenuItem::action(remove_cmd, format!("Remove Offline Packs ({sz})…"))
                        .destructive(),
                );
            }
            let chosen = show_settings_dropdown_reentrant_safe(cell, items);
            if chosen >= 1 && chosen <= langs.len() {
                let next = &langs[chosen - 1];
                let mut ctx = cell.borrow_mut();
                let preset = ctx.settings_cache.trans_preset.clone();
                ctx.last_translate_lang = next.code.to_owned();
                if let Some(client) = ctx.client.as_mut()
                    && client.set_translation_settings(&preset, next.code).is_ok()
                {
                    ctx.settings_cache.trans_lang = next.code.to_owned();
                    ctx.state.notice =
                        Some(format!("Translate language set to {}", next.display_name));
                }
                ctx.invalidate();
            } else if chosen == remove_cmd && pack_bytes > 0 {
                let mut ctx = cell.borrow_mut();
                let size_lbl = clipvaz_core::file_list::format_file_size(pack_bytes);
                ctx.open_confirm_sheet(crate::view_router::ConfirmSheetState {
                    title: "Remove Offline Translation Packs".to_owned(),
                    body: format!(
                        "Delete downloaded translation packs ({size_lbl})? You can re-download anytime."
                    ),
                    confirm_label: "Remove Packs".to_owned(),
                    cancel_label: Some("Cancel".to_owned()),
                    destructive: true,
                    action: ConfirmAction::ClearTranslationPacks,
                });
            }
        }
        SubViewHit::SettingsManagePrivacy => {
            const TOKEN_PATTERNS: &[&str] = &[
                "sk-proj-*",
                "sk-ant-*",
                "sk_live_*",
                "api_key*",
                "api-key*",
                "bearer *",
            ];
            const PASSWORD_PATTERNS: &[&str] = &["password=*", "password:*"];
            const LEGACY_TOKEN_RE: &str =
                "(?i)(api[_-]?key|bearer\\s+[a-z0-9._-]{12,}|sk-[a-z0-9]{16,})";
            const LEGACY_PW_RE: &str = "(?i)password\\s*[:=]";
            const FMT_IMAGE: &str = "Image";
            let (has_tokens, has_passwords, has_img_skip, blocked_apps) = {
                let ctx = cell.borrow();
                let sc = &ctx.settings_cache;
                (
                    sc.ignore_patterns
                        .iter()
                        .any(|p| TOKEN_PATTERNS.contains(&p.as_str())),
                    sc.ignore_patterns
                        .iter()
                        .any(|p| PASSWORD_PATTERNS.contains(&p.as_str())),
                    sc.custom_ignored_formats
                        .iter()
                        .any(|f| f.eq_ignore_ascii_case(FMT_IMAGE)),
                    sc.custom_blacklist.clone(),
                )
            };
            let mut items = vec![
                MenuItem::action(1, "Skip API keys & tokens").checked(has_tokens),
                MenuItem::action(2, "Skip password fields").checked(has_passwords),
                MenuItem::action(3, "Skip copied images").checked(has_img_skip),
            ];
            if !blocked_apps.is_empty() {
                items.push(MenuItem::Separator);
                for (i, app) in blocked_apps.iter().enumerate() {
                    items.push(MenuItem::action(100 + i, format!("Unblock {app}")));
                }
            }
            let chosen = show_settings_dropdown_reentrant_safe(cell, items);
            if chosen == 1 {
                let mut ctx = cell.borrow_mut();
                let enable = !has_tokens;
                if let Some(client) = ctx.client.as_mut() {
                    let _ = client.set_ignore_pattern(LEGACY_TOKEN_RE, false);
                    let mut ok = true;
                    for pat in TOKEN_PATTERNS {
                        if client.set_ignore_pattern(pat, enable).is_err() {
                            ok = false;
                        }
                    }
                    ctx.refresh_settings_cache();
                    ctx.state.notice = Some(if ok {
                        if enable {
                            "Skipping API keys & tokens".to_owned()
                        } else {
                            "Stopped skipping API keys & tokens".to_owned()
                        }
                    } else {
                        "Some token privacy rules failed to update".to_owned()
                    });
                }
                ctx.invalidate();
            } else if chosen == 2 {
                let mut ctx = cell.borrow_mut();
                let enable = !has_passwords;
                if let Some(client) = ctx.client.as_mut() {
                    let _ = client.set_ignore_pattern(LEGACY_PW_RE, false);
                    let mut ok = true;
                    for pat in PASSWORD_PATTERNS {
                        if client.set_ignore_pattern(pat, enable).is_err() {
                            ok = false;
                        }
                    }
                    ctx.refresh_settings_cache();
                    ctx.state.notice = Some(if ok {
                        if enable {
                            "Skipping password fields".to_owned()
                        } else {
                            "Stopped skipping password fields".to_owned()
                        }
                    } else {
                        "Some password privacy rules failed to update".to_owned()
                    });
                }
                ctx.invalidate();
            } else if chosen == 3 {
                let mut ctx = cell.borrow_mut();
                if let Some(client) = ctx.client.as_mut()
                    && client.set_ignored_format(FMT_IMAGE, !has_img_skip).is_ok()
                {
                    ctx.refresh_settings_cache();
                    ctx.state.notice = Some(if !has_img_skip {
                        "Skipping copied images".to_owned()
                    } else {
                        "Saving copied images again".to_owned()
                    });
                }
                ctx.invalidate();
            } else if chosen >= 100
                && let Some(app) = blocked_apps.get(chosen - 100)
            {
                let mut ctx = cell.borrow_mut();
                if let Some(client) = ctx.client.as_mut()
                    && client.set_app_blacklisted(app.clone(), false).is_ok()
                {
                    ctx.refresh_settings_cache();
                    ctx.state.notice = Some(format!("Unblocked {app}"));
                }
                ctx.invalidate();
            }
        }
        SubViewHit::SettingsToggleHistorySort => {
            let mut ctx = cell.borrow_mut();
            ctx.state.sort_most_used = !ctx.state.sort_most_used;
            ctx.persist_ui_prefs();
            ctx.refresh_query();
            ctx.state.notice = Some(if ctx.state.sort_most_used {
                "History sorted by Most Used".to_owned()
            } else {
                "History sorted by Recent".to_owned()
            });
            ctx.invalidate();
        }
        SubViewHit::ClipNoteSave => {
            let mut ctx = cell.borrow_mut();
            let note = crate::popup_chrome::read_window_text(ctx.subview_title_hwnd)
                .trim()
                .to_owned();
            let clip_id = match ctx.view_stack.overlay() {
                Some(OverlaySheet::ClipNote(cn)) => Some(cn.clip_id),
                _ => None,
            };
            ctx.view_stack.close_overlay();
            ctx.sync_subview_controls();
            if let Some(cid) = clip_id
                && let Some(client) = ctx.client.as_mut()
            {
                match client.set_clip_note(cid, note.clone()) {
                    Ok(_) => {
                        if ctx.preview.clip_id == Some(cid) {
                            ctx.preview.note = (!note.is_empty()).then_some((cid, note.clone()));
                        }
                        if let Some(it) = ctx.state.items.iter_mut().find(|i| i.id == cid) {
                            it.note = (!note.is_empty()).then_some(note.clone());
                        }
                        ctx.state.notice = Some(if note.is_empty() {
                            "Label removed".to_owned()
                        } else {
                            "Label saved".to_owned()
                        });
                    }
                    Err(_) => {
                        ctx.state.notice = Some("Could not save label".to_owned());
                    }
                }
            }
            ctx.invalidate();
        }
        SubViewHit::ClipNoteCancel => {
            let mut ctx = cell.borrow_mut();
            ctx.view_stack.close_overlay();
            ctx.sync_subview_controls();
            ctx.invalidate();
        }
        SubViewHit::ConvertPromptToggleMode => {
            let mut ctx = cell.borrow_mut();
            let title_hwnd = ctx.subview_title_hwnd;
            let body_hwnd = ctx.subview_body_hwnd;
            if let Some(OverlaySheet::ConvertPrompt(cp)) = ctx.view_stack.overlay_mut() {
                cp.arg1 = crate::popup_chrome::read_window_text(title_hwnd);
                if matches!(cp.mode, crate::view_router::ConvertPromptMode::WavTrim) {
                    cp.arg2 = crate::popup_chrome::read_window_text(body_hwnd);
                }
                cp.mode = match cp.mode {
                    crate::view_router::ConvertPromptMode::PdfPages { keep } => {
                        crate::view_router::ConvertPromptMode::PdfPages { keep: !keep }
                    }
                    crate::view_router::ConvertPromptMode::WavTrim => {
                        crate::view_router::ConvertPromptMode::WavSplit
                    }
                    crate::view_router::ConvertPromptMode::WavSplit => {
                        crate::view_router::ConvertPromptMode::WavTrim
                    }
                };
                cp.error = None;
            }
            ctx.sync_subview_controls();
            ctx.invalidate();
        }
        SubViewHit::ConvertPromptSubmit => {
            let dispatch = {
                let mut ctx = cell.borrow_mut();
                let arg1 = crate::popup_chrome::read_window_text(ctx.subview_title_hwnd)
                    .trim()
                    .to_owned();
                let arg2 = crate::popup_chrome::read_window_text(ctx.subview_body_hwnd)
                    .trim()
                    .to_owned();
                let Some(OverlaySheet::ConvertPrompt(cp)) = ctx.view_stack.overlay_mut() else {
                    return;
                };
                cp.arg1 = arg1.clone();
                cp.arg2 = arg2.clone();
                let validation = match cp.mode {
                    crate::view_router::ConvertPromptMode::PdfPages { keep } => {
                        crate::convert_cards::validate_inline_pdf_pages(&arg1, keep, cp.max_pages)
                    }
                    crate::view_router::ConvertPromptMode::WavTrim => {
                        crate::convert_cards::validate_inline_audio_inputs(
                            false,
                            &arg1,
                            &arg2,
                            cp.duration_ms,
                        )
                    }
                    crate::view_router::ConvertPromptMode::WavSplit => {
                        crate::convert_cards::validate_inline_audio_inputs(
                            true,
                            &arg1,
                            "",
                            cp.duration_ms,
                        )
                    }
                };
                if let Err(msg) = validation {
                    cp.error = Some(msg);
                    ctx.invalidate();
                    return;
                }
                let kind = match cp.mode {
                    crate::view_router::ConvertPromptMode::PdfPages { keep: true } => {
                        clipvaz_protocol::WireConvertKind::PdfKeepPages
                    }
                    crate::view_router::ConvertPromptMode::PdfPages { keep: false } => {
                        clipvaz_protocol::WireConvertKind::PdfDeletePages
                    }
                    crate::view_router::ConvertPromptMode::WavTrim => {
                        clipvaz_protocol::WireConvertKind::AudioTrimWav
                    }
                    crate::view_router::ConvertPromptMode::WavSplit => {
                        clipvaz_protocol::WireConvertKind::AudioSplitWav
                    }
                };
                let path = cp.path.clone();
                let prompt_cid = cp.clip_id;
                let (range_arg, start_arg, end_arg) = match cp.mode {
                    crate::view_router::ConvertPromptMode::PdfPages { .. } => {
                        (arg1, String::new(), String::new())
                    }
                    crate::view_router::ConvertPromptMode::WavTrim => (String::new(), arg1, arg2),
                    crate::view_router::ConvertPromptMode::WavSplit => {
                        (String::new(), arg1, String::new())
                    }
                };
                if ctx.preview.clip_id != Some(prompt_cid) && prompt_cid != 0 {
                    ctx.view_stack.close_overlay();
                    ctx.sync_subview_controls();
                    ctx.state.notice = Some("Selection changed — reopen prompt".to_owned());
                    ctx.invalidate();
                    return;
                }
                ctx.view_stack.close_overlay();
                ctx.sync_subview_controls();
                ctx.invalidate();
                (kind, path, range_arg, start_arg, end_arg)
            };
            crate::preview_popover::start_convert_job_reentrant_safe(
                cell,
                dispatch.0,
                vec![dispatch.1],
                dispatch.2,
                dispatch.3,
                dispatch.4,
            );
        }
        SubViewHit::ConvertPromptCancel => {
            let mut ctx = cell.borrow_mut();
            ctx.view_stack.close_overlay();
            ctx.sync_subview_controls();
            ctx.invalidate();
        }
        SubViewHit::SettingsManageWorkspaces => {
            let anchor = cell.try_borrow().ok().map(|ctx| {
                let mut rc = windows_sys::Win32::Foundation::RECT::default();
                unsafe {
                    windows_sys::Win32::UI::WindowsAndMessaging::GetClientRect(ctx.hwnd, &mut rc)
                };
                windows_sys::Win32::Foundation::RECT {
                    left: ctx.dip(16),
                    top: ctx.dip(60),
                    right: rc.right - ctx.dip(16),
                    bottom: ctx.dip(84),
                }
            });
            if let Some(r) = anchor {
                show_workspace_footer_popover_reentrant_safe(cell, r);
            }
        }
        SubViewHit::WorkspaceNameCycleColor => {
            let mut ctx = cell.borrow_mut();
            let cur_name = crate::popup_chrome::read_window_text(ctx.subview_title_hwnd);
            if let Some(OverlaySheet::WorkspaceName(ws)) = ctx.view_stack.overlay_mut() {
                ws.name = cur_name;
                let next =
                    clipvaz_core::workspace::WorkspaceAccent::from_str_lossy(&ws.accent_color)
                        .next();
                ws.accent_color = next.as_str().to_owned();
            }
            ctx.invalidate();
        }
        SubViewHit::WorkspaceNameSave => {
            let mut ctx = cell.borrow_mut();
            let raw_name = crate::popup_chrome::read_window_text(ctx.subview_title_hwnd);
            let (editing_id, accent) = match ctx.view_stack.overlay_mut() {
                Some(OverlaySheet::WorkspaceName(ws)) => {
                    ws.name = raw_name.clone();
                    match clipvaz_core::workspace::validate_workspace_name(&raw_name) {
                        Ok(_) => (ws.editing_id.clone(), ws.accent_color.clone()),
                        Err(msg) => {
                            ws.error = Some(msg.to_owned());
                            ctx.invalidate();
                            return;
                        }
                    }
                }
                _ => return,
            };
            if let Some(client) = ctx.client.as_mut() {
                match client.upsert_workspace(editing_id, raw_name.trim().to_owned(), accent) {
                    Ok((ws_list, active_ws, pres)) => {
                        ctx.workspaces = ws_list;
                        ctx.active_workspace_id = active_ws;
                        ctx.presentation = pres;
                        ctx.view_stack.close_overlay();
                        ctx.sync_subview_controls();
                        ctx.state.notice = Some("Workspace saved".to_owned());
                    }
                    Err(ClientError::Wire(WireErrorCode::LimitExceeded)) => {
                        if let Some(OverlaySheet::WorkspaceName(ws)) = ctx.view_stack.overlay_mut()
                        {
                            ws.error = Some("Max 5 workspaces reached".to_owned());
                        }
                    }
                    Err(_) => {
                        if let Some(OverlaySheet::WorkspaceName(ws)) = ctx.view_stack.overlay_mut()
                        {
                            ws.error = Some("Could not save workspace".to_owned());
                        }
                    }
                }
            }
            ctx.invalidate();
        }
        SubViewHit::WorkspaceNameCancel => {
            let mut ctx = cell.borrow_mut();
            ctx.view_stack.close_overlay();
            ctx.sync_subview_controls();
            ctx.invalidate();
        }
        SubViewHit::RenameSessionSave => {
            let mut ctx = cell.borrow_mut();
            let raw_name = crate::popup_chrome::read_window_text(ctx.subview_title_hwnd);
            let trimmed = raw_name.trim().to_owned();
            let sid = match ctx.view_stack.overlay_mut() {
                Some(OverlaySheet::RenameSession(rs)) => {
                    if trimmed.is_empty() {
                        rs.error = Some("Enter a session name".to_owned());
                        ctx.invalidate();
                        return;
                    }
                    rs.session_id
                }
                _ => return,
            };
            if let Some(client) = ctx.client.as_mut() {
                match client.rename_session(sid, trimmed) {
                    Ok(_) => {
                        ctx.view_stack.close_overlay();
                        ctx.sync_subview_controls();
                        ctx.refresh_sessions();
                        ctx.state.notice = Some("Session renamed".to_owned());
                    }
                    Err(_) => {
                        if let Some(OverlaySheet::RenameSession(rs)) = ctx.view_stack.overlay_mut()
                        {
                            rs.error = Some("Could not rename session".to_owned());
                        }
                    }
                }
            }
            ctx.invalidate();
        }
        SubViewHit::RenameSessionCancel => {
            let mut ctx = cell.borrow_mut();
            ctx.view_stack.close_overlay();
            ctx.sync_subview_controls();
            ctx.invalidate();
        }
        SubViewHit::SetTextRetentionDays(days) => {
            let mut ctx = cell.borrow_mut();
            let md = ctx.settings_cache.retention_media_days;
            let mi = ctx.settings_cache.retention_max_items;
            if let Some(client) = ctx.client.as_mut()
                && client.set_retention_policy(days, md, mi).is_ok()
            {
                ctx.settings_cache.retention_text_days = days;
                ctx.state.notice = Some(if days == 0 {
                    "Text history set to Unlimited".to_owned()
                } else {
                    format!("Keep text history for {days} days")
                });
            }
            ctx.invalidate();
        }
        SubViewHit::SettingsCycleTextRetention | SubViewHit::SettingsCycleMediaRetention => {
            const DAYS: &[(u32, &str)] = &[
                (7, "7 days"),
                (14, "14 days"),
                (30, "30 days"),
                (90, "90 days"),
                (180, "180 days"),
                (365, "365 days"),
                (0, "Unlimited"),
            ];
            let is_text = matches!(hit, SubViewHit::SettingsCycleTextRetention);
            let cur = {
                let ctx = cell.borrow();
                if is_text {
                    ctx.settings_cache.retention_text_days
                } else {
                    ctx.settings_cache.retention_media_days
                }
            };
            let items: Vec<MenuItem> = DAYS
                .iter()
                .enumerate()
                .map(|(i, (d, lbl))| MenuItem::action(i + 1, *lbl).checked(*d == cur))
                .collect();
            let chosen = show_settings_dropdown_reentrant_safe(cell, items);
            if chosen >= 1 && chosen <= DAYS.len() {
                let (next_days, lbl) = DAYS[chosen - 1];
                let mut ctx = cell.borrow_mut();
                let (td, md, mi) = if is_text {
                    (
                        next_days,
                        ctx.settings_cache.retention_media_days,
                        ctx.settings_cache.retention_max_items,
                    )
                } else {
                    (
                        ctx.settings_cache.retention_text_days,
                        next_days,
                        ctx.settings_cache.retention_max_items,
                    )
                };
                if let Some(client) = ctx.client.as_mut()
                    && client.set_retention_policy(td, md, mi).is_ok()
                {
                    ctx.settings_cache.retention_text_days = td;
                    ctx.settings_cache.retention_media_days = md;
                    ctx.state.notice = Some(if is_text {
                        format!("Keep text for {lbl}")
                    } else {
                        format!("Keep images & files for {lbl}")
                    });
                }
                ctx.invalidate();
            }
        }
        SubViewHit::SettingsCleanCache => {
            let mut ctx = cell.borrow_mut();
            if let Some(client) = ctx.client.as_mut() {
                let (temp_count, temp_freed) = client.clear_temp_cache().unwrap_or((0, 0));
                let (pruned_count, pruned_freed) = client.prune_storage_now().unwrap_or((0, 0));
                let db_freed = client.vacuum_database().unwrap_or(0);
                let total_freed = temp_freed
                    .saturating_add(pruned_freed)
                    .saturating_add(db_freed);
                ctx.refresh_settings_cache();
                ctx.state.notice = Some(if temp_count > 0 || pruned_count > 0 || total_freed > 0 {
                    format!(
                        "Cache cleaned (freed {})",
                        clipvaz_core::file_list::format_file_size(total_freed)
                    )
                } else {
                    "Cache is already clean".to_owned()
                });
            }
            ctx.invalidate();
        }
        SubViewHit::SettingsBackupMenu | SubViewHit::SettingsRestoreMenu => {
            let is_export = matches!(hit, SubViewHit::SettingsBackupMenu);
            let items = if is_export {
                vec![
                    MenuItem::action(1, "Save Protected Backup… (.clipvaz)").with_icon("\u{E72E}"),
                    MenuItem::action(2, "Export Settings (JSON)").with_icon("\u{EDE1}"),
                ]
            } else {
                vec![
                    MenuItem::action(1, "Restore Protected Backup… (.clipvaz)")
                        .with_icon("\u{E72E}"),
                    MenuItem::action(2, "Import Settings (JSON)").with_icon("\u{E8E5}"),
                ]
            };
            let chosen = show_settings_dropdown_reentrant_safe(cell, items);
            match chosen {
                1 => {
                    let hwnd = cell.borrow().hwnd;
                    if let Some(path) = pick_backup_file_path(hwnd, is_export) {
                        let mut ctx = cell.borrow_mut();
                        ctx.hide_preview();
                        ctx.dismiss_autocomplete();
                        ctx.view_stack.open_overlay(OverlaySheet::BackupPassphrase(
                            crate::view_router::BackupPassphraseSheetState {
                                is_export,
                                file_path: path.to_string_lossy().into_owned(),
                                error: None,
                            },
                        ));
                        ctx.sync_subview_controls();
                        ctx.invalidate();
                    }
                }
                2 => {
                    let action = if is_export {
                        ConfirmAction::ExportConfigPack
                    } else {
                        ConfirmAction::ImportConfigPack
                    };
                    execute_subview_hit_reentrant_safe(cell, SubViewHit::ConfirmAccept(action));
                }
                _ => {}
            }
        }
        SubViewHit::BackupPassSubmit => {
            let mut ctx = cell.borrow_mut();
            let mut pass = crate::popup_chrome::read_window_text(ctx.subview_title_hwnd);
            if pass.chars().count() < 8 {
                if let Some(OverlaySheet::BackupPassphrase(bp)) = ctx.view_stack.overlay_mut() {
                    bp.error = Some("Password must be at least 8 characters".to_owned());
                }
                pass.clear();
                ctx.invalidate();
                return;
            }
            let meta = match ctx.view_stack.overlay() {
                Some(OverlaySheet::BackupPassphrase(bp)) => {
                    Some((bp.is_export, bp.file_path.clone()))
                }
                _ => None,
            };
            let Some((is_export, file_path)) = meta else {
                pass.clear();
                return;
            };
            let res = if let Some(client) = ctx.client.as_mut() {
                if is_export {
                    client.export_encrypted_backup(&file_path, &pass)
                } else {
                    client.import_encrypted_backup(&file_path, &pass)
                }
            } else {
                Err(ClientError::Disconnected)
            };
            unsafe { pass.as_bytes_mut().fill(0) };
            pass.clear();
            if !ctx.subview_title_hwnd.is_null() {
                unsafe {
                    windows_sys::Win32::UI::WindowsAndMessaging::SetWindowTextW(
                        ctx.subview_title_hwnd,
                        w!(""),
                    );
                }
            }
            match res {
                Ok(bytes) => {
                    ctx.view_stack.close_overlay();
                    ctx.sync_subview_controls();
                    ctx.state.notice = Some(if is_export {
                        format!(
                            "Encrypted backup saved ({})",
                            clipvaz_core::file_list::format_file_size(bytes)
                        )
                    } else {
                        "Backup restored successfully".to_owned()
                    });
                    if !is_export {
                        ctx.reconnect_and_refresh();
                        ctx.refresh_templates();
                    }
                    ctx.refresh_settings_cache();
                }
                Err(ClientError::Wire(WireErrorCode::PermissionDenied)) => {
                    if let Some(OverlaySheet::BackupPassphrase(bp)) = ctx.view_stack.overlay_mut() {
                        bp.error = Some("Wrong passphrase or tampered backup".to_owned());
                    }
                }
                Err(ClientError::Wire(WireErrorCode::InvalidInput)) => {
                    if let Some(OverlaySheet::BackupPassphrase(bp)) = ctx.view_stack.overlay_mut() {
                        bp.error = Some("Passphrase or backup file path is invalid".to_owned());
                    }
                }
                Err(ClientError::Wire(WireErrorCode::LimitExceeded)) => {
                    if let Some(OverlaySheet::BackupPassphrase(bp)) = ctx.view_stack.overlay_mut() {
                        bp.error = Some("Backup exceeds 512 MB limit".to_owned());
                    }
                }
                Err(_) => {
                    if let Some(OverlaySheet::BackupPassphrase(bp)) = ctx.view_stack.overlay_mut() {
                        bp.error = Some("Backup operation failed".to_owned());
                    }
                }
            }
            ctx.invalidate();
        }
        SubViewHit::BackupPassCancel => {
            let mut ctx = cell.borrow_mut();
            if !ctx.subview_title_hwnd.is_null() {
                unsafe {
                    windows_sys::Win32::UI::WindowsAndMessaging::SetWindowTextW(
                        ctx.subview_title_hwnd,
                        w!(""),
                    );
                }
            }
            ctx.view_stack.close_overlay();
            ctx.sync_subview_controls();
            ctx.invalidate();
        }
        SubViewHit::SettingsSelectOcrEngine => {
            show_ocr_engine_menu_reentrant_safe(cell, None);
        }
        SubViewHit::SettingsFfmpegAddon => {
            let mut ctx = cell.borrow_mut();
            if ctx.ffmpeg_installing {
                ctx.cancel_ffmpeg_addon_install_ui();
            } else if ctx.settings_cache.ffmpeg_managed_installed {
                if let Some(client) = ctx.client.as_mut() {
                    match client.remove_ffmpeg_addon() {
                        Ok((avail, managed, bytes)) => {
                            ctx.ffmpeg_available = Some(avail);
                            ctx.settings_cache.ffmpeg_managed_installed = managed;
                            ctx.settings_cache.ffmpeg_disk_bytes = bytes;
                            ctx.state.notice = Some("FFmpeg add-on removed".to_owned());
                        }
                        Err(_) => {
                            ctx.state.notice = Some("Could not remove FFmpeg add-on".to_owned());
                        }
                    }
                }
                ctx.invalidate();
            } else if ctx.ffmpeg_available == Some(true) {
                ctx.state.notice =
                    Some("Using system FFmpeg from PATH — nothing to install".to_owned());
                ctx.invalidate();
            } else {
                ctx.start_ffmpeg_addon_install_ui();
            }
        }
        SubViewHit::SettingsCycleImgDim => {
            let presets = clipvaz_core::image_dib::IMAGE_RESIZE_PRESETS;
            let cur = cell.borrow().settings_cache.img_max_dim;
            let items: Vec<MenuItem> = presets
                .iter()
                .enumerate()
                .map(|(i, &d)| MenuItem::action(i + 1, format!("{d} px")).checked(d == cur))
                .collect();
            let chosen = show_settings_dropdown_reentrant_safe(cell, items);
            if chosen >= 1 && chosen <= presets.len() {
                let next = presets[chosen - 1];
                let mut ctx = cell.borrow_mut();
                let fmt = ctx.settings_cache.img_format.clone();
                let pdf = ctx.settings_cache.pdf_mode.clone();
                if let Some(client) = ctx.client.as_mut()
                    && client.set_media_tools_settings(next, &fmt, &pdf).is_ok()
                {
                    ctx.settings_cache.img_max_dim = next;
                    ctx.state.notice = Some(format!("Image resize limit set to {next} px"));
                }
                ctx.invalidate();
            }
        }
        SubViewHit::SettingsCycleQuota => {
            const QUOTAS: [(u32, &str); 4] = [
                (128, "128 MB"),
                (256, "256 MB"),
                (512, "512 MB"),
                (1024, "1 GB"),
            ];
            let cur = cell.borrow().settings_cache.media_quota_mb;
            let items: Vec<MenuItem> = QUOTAS
                .iter()
                .enumerate()
                .map(|(i, (q, lbl))| MenuItem::action(i + 1, *lbl).checked(*q == cur))
                .collect();
            let chosen = show_settings_dropdown_reentrant_safe(cell, items);
            if chosen >= 1 && chosen <= QUOTAS.len() {
                let (next, lbl) = QUOTAS[chosen - 1];
                let mut ctx = cell.borrow_mut();
                if let Some(client) = ctx.client.as_mut()
                    && client.set_media_quota(next).is_ok()
                {
                    ctx.settings_cache.media_quota_mb = next;
                    ctx.state.notice = Some(format!("Image storage limit set to {lbl}"));
                }
                ctx.invalidate();
            }
        }
        SubViewHit::SettingsClearHistory => {
            let mut ctx = cell.borrow_mut();
            match ctx.client.as_mut().map(|c| c.get_clear_impact()) {
                Some(Ok((rev, clips, pinned))) => {
                    ctx.open_confirm_sheet(crate::view_router::ConfirmSheetState {
                        title: "Clear Clipboard History".to_owned(),
                        body: format!("Remove {clips} clip(s)? ({pinned} favorite(s) stay safe)"),
                        confirm_label: "Clear".to_owned(),
                        cancel_label: Some("Cancel".to_owned()),
                        destructive: true,
                        action: ConfirmAction::ClearHistory { rev },
                    });
                }
                Some(Err(_)) => {
                    ctx.state.notice = Some("Could not load history count — try again".to_owned());
                    ctx.invalidate();
                }
                None => {
                    ctx.state.notice =
                        Some("Background service unavailable — try again".to_owned());
                    ctx.invalidate();
                }
            }
        }
        SubViewHit::SettingsOpenOnboarding => {
            let mut ctx = cell.borrow_mut();
            ctx.push_route(Route::Onboarding { step: 0 });
        }
        SubViewHit::SettingsOpenPrivacyPolicy => {
            let mut ctx = cell.borrow_mut();
            ctx.legal_scroll_px = 0;
            ctx.push_route(Route::LegalDoc(
                clipvaz_core::legal::LegalDocKind::PrivacyPolicy,
            ));
        }
        SubViewHit::SettingsOpenTerms => {
            let mut ctx = cell.borrow_mut();
            ctx.legal_scroll_px = 0;
            ctx.push_route(Route::LegalDoc(clipvaz_core::legal::LegalDocKind::Terms));
        }
        SubViewHit::SettingsUpdateAction => {
            let mut ctx = cell.borrow_mut();
            let should_close = ctx.trigger_update_action_ui();
            if should_close {
                ctx.close_for_update();
            }
        }
        SubViewHit::SettingsToggleAutoUpdate => {
            let mut ctx = cell.borrow_mut();
            let next = !ctx.settings_cache.update_status.auto_check_enabled;
            let res = ctx.client.as_mut().map(|c| c.set_auto_update_enabled(next));
            match res {
                Some(Ok(st)) => {
                    ctx.settings_cache.update_status = st;
                    ctx.state.notice = Some(if next {
                        "Automatic update checks enabled (daily)".to_owned()
                    } else {
                        "Automatic update checks disabled".to_owned()
                    });
                }
                Some(Err(err)) => {
                    ctx.state.notice = Some(crate::update_ui::format_client_error(
                        "save update preference",
                        &err,
                    ));
                }
                None => {
                    ctx.state.notice =
                        Some("Daemon unavailable — cannot save update preference".to_owned());
                }
            }
            ctx.invalidate();
        }
        SubViewHit::SettingsOpenReleasePage => {
            let url = cell
                .borrow()
                .settings_cache
                .update_status
                .release_url
                .clone()
                .unwrap_or_else(|| crate::update_ui::DEFAULT_RELEASES_URL.to_owned());
            let ok = open_safe_url(&url);
            let mut ctx = cell.borrow_mut();
            if !ok {
                ctx.state.notice = Some("Could not open release page".to_owned());
                ctx.invalidate();
            }
        }
        SubViewHit::LegalDocSwitch(kind) => {
            let mut ctx = cell.borrow_mut();
            ctx.legal_scroll_px = 0;
            if let Route::LegalDoc(cur) = ctx.view_stack.current_mut() {
                *cur = kind;
            }
            ctx.invalidate();
        }
        SubViewHit::LegalDocCopyText => {
            let doc_kind = match cell.borrow().view_stack.current() {
                Route::LegalDoc(k) => Some(*k),
                _ => None,
            };
            if let Some(kind) = doc_kind {
                let text = clipvaz_core::legal::render_legal_plain_text(kind);
                let ok = crate::win_clipboard::write_unicode(null_mut(), &text);
                let mut ctx = cell.borrow_mut();
                ctx.state.notice = Some(if ok {
                    "Copied document to clipboard".to_owned()
                } else {
                    "Clipboard busy — try again".to_owned()
                });
                ctx.invalidate();
            }
        }
        SubViewHit::OnboardingPrev => {
            let mut ctx = cell.borrow_mut();
            if let Route::Onboarding { step } = ctx.view_stack.current_mut() {
                *step = step.saturating_sub(1);
            }
            ctx.invalidate();
        }
        SubViewHit::OnboardingNext => {
            let mut ctx = cell.borrow_mut();
            if let Route::Onboarding { step } = ctx.view_stack.current_mut() {
                *step = (*step + 1).min(2);
            }
            ctx.invalidate();
        }
        SubViewHit::OnboardingSkip | SubViewHit::OnboardingDone => {
            let select_sample = matches!(hit, SubViewHit::OnboardingDone);
            let mut ctx = cell.borrow_mut();
            ctx.onboarding_completed = true;
            ctx.state.notice = None;
            ctx.persist_ui_prefs();
            let _ = ctx.pop_route();
            ctx.refresh_query();
            if select_sample
                && let Some(sample_id) = ctx
                    .state
                    .items
                    .iter()
                    .find(|i| i.preview.contains("#10B981"))
                    .map(|i| i.id)
            {
                ctx.state.selected_id = Some(sample_id);
            }
            ctx.invalidate();
        }
        SubViewHit::OnboardingSeedSamples => {
            let mut ctx = cell.borrow_mut();
            let res = ctx.client.as_mut().map(|c| c.seed_onboarding_samples());
            match res {
                Some(Ok(())) => {
                    ctx.refresh_query();
                    ctx.state.notice =
                        Some("Added 3 sample clips — try them in Smart Preview".to_owned());
                }
                _ => {
                    ctx.state.notice = Some("Couldn't add sample clips".to_owned());
                }
            }
            ctx.invalidate();
        }
        SubViewHit::OnboardingClearSamples => {
            let mut ctx = cell.borrow_mut();
            let res = ctx.client.as_mut().map(|c| c.clear_onboarding_samples());
            match res {
                Some(Ok(n)) => {
                    ctx.refresh_query();
                    ctx.state.notice = Some(format!("Cleared {n} sample clip(s)"));
                }
                _ => {
                    ctx.state.notice = Some("No sample clips to clear".to_owned());
                }
            }
            ctx.invalidate();
        }
    }
}

/// Opens a Fluent 2 dropdown menu anchored at the cursor for a Settings choice row.
fn show_settings_dropdown_reentrant_safe(cell: &RefCell<WindowCtx>, items: Vec<MenuItem>) -> usize {
    let (owner, dpi, dark, palette, pt) = {
        let mut ctx = cell.borrow_mut();
        ctx.in_menu = true;
        let mut pt = windows_sys::Win32::Foundation::POINT::default();
        unsafe { windows_sys::Win32::UI::WindowsAndMessaging::GetCursorPos(&mut pt) };
        (ctx.hwnd, ctx.effective_dpi(), ctx.dark, ctx.palette, pt)
    };
    let chosen = show_fluent_menu(owner, pt.x, pt.y + 6, dpi, dark, palette, items);
    cell.borrow_mut().in_menu = false;
    chosen
}

/// Opens a compact OCR copy-format dropdown (`All Lines`, `Table TSV`, `Single-Line`).
pub(crate) fn show_ocr_copy_menu_reentrant_safe(cell: &RefCell<WindowCtx>) {
    let items = vec![
        MenuItem::action(1, "Copy All (Lines)"),
        MenuItem::action(2, "Copy as Table (TSV)"),
        MenuItem::action(3, "Copy Single-Line"),
    ];
    let chosen = show_settings_dropdown_reentrant_safe(cell, items);
    if !(1..=3).contains(&chosen) {
        return;
    }
    let (text_opt, notice) = {
        let ctx = cell.borrow();
        let text = ctx.ocr_overlay.as_ref().map(|ov| match chosen {
            2 => clipvaz_core::ocr_layout::extract_table_tsv(&ov.doc),
            3 => clipvaz_core::ocr_layout::extract_single_line_text(&ov.doc),
            _ => clipvaz_core::ocr_layout::extract_all_text(&ov.doc),
        });
        let label = match chosen {
            2 => "Copied OCR table (TSV)",
            3 => "Copied OCR single-line",
            _ => "Copied all extracted text",
        };
        (text, label)
    };
    if let Some(txt) = text_opt
        && !txt.is_empty()
    {
        copy_text_only_reentrant_safe(cell, txt);
        let mut ctx = cell.borrow_mut();
        ctx.state.notice = Some(notice.to_owned());
        ctx.invalidate();
    }
}

/// Opens the in-workflow OCR Engine Switcher dropdown (`Auto`, `Fast`, `Accurate`) and optionally
/// re-runs OCR on `re_scan_clip_id` with the chosen engine.
pub(crate) fn show_ocr_engine_menu_reentrant_safe(
    cell: &RefCell<WindowCtx>,
    re_scan_clip_id: Option<u64>,
) {
    let (cur, installed) = {
        let mut ctx = cell.borrow_mut();
        if let Some(client) = ctx.client.as_mut()
            && let Ok(os) = client.get_ocr_settings()
        {
            ctx.ocr_engine_default = os.default_engine;
            ctx.settings_cache.ocr_accurate_installed = os.accurate_installed;
            ctx.settings_cache.ocr_accurate_disk_bytes = os.accurate_disk_bytes;
        }
        (
            ctx.ocr_engine_default.clone(),
            ctx.settings_cache.ocr_accurate_installed,
        )
    };
    let acc_label = if installed {
        "Accurate (Add-on)"
    } else {
        "Install Accurate Mode (~16 MB)…"
    };
    let mut items = vec![
        MenuItem::action(1, "Smart (Auto)").checked(cur == "auto"),
        MenuItem::action(2, "Fast (Built-in)").checked(cur == "fast"),
        MenuItem::action(3, acc_label).checked(installed && cur == "accurate"),
    ];
    if installed {
        items.push(MenuItem::Separator);
        items.push(MenuItem::action(4, "Remove Accurate Add-on").destructive());
    }
    let chosen = show_settings_dropdown_reentrant_safe(cell, items);
    if chosen == 4 && installed {
        let mut ctx = cell.borrow_mut();
        if let Some(client) = ctx.client.as_mut() {
            match client.remove_ocr_addon() {
                Ok(os) => {
                    ctx.settings_cache.ocr_accurate_installed = os.accurate_installed;
                    ctx.settings_cache.ocr_accurate_disk_bytes = os.accurate_disk_bytes;
                    ctx.settings_cache.ocr_installing = false;
                    ctx.state.notice = Some("Accurate add-on removed".to_owned());
                }
                Err(_) => {
                    ctx.state.notice = Some("Could not remove Accurate add-on".to_owned());
                }
            }
        }
        ctx.invalidate();
        return;
    }
    if chosen == 3 && !installed {
        let mut ctx = cell.borrow_mut();
        if let Some(client) = ctx.client.as_mut() {
            match client.install_ocr_addon() {
                Ok(_) => {
                    ctx.settings_cache.ocr_installing = true;
                    unsafe {
                        SetTimer(ctx.hwnd, crate::popup::OCR_ADDON_POLL_TIMER_ID, 250, None);
                    }
                    ctx.state.notice =
                        Some("Downloading Accurate add-on (~16 MB) in background…".to_owned());
                }
                Err(_) => {
                    ctx.state.notice = Some("Could not start download".to_owned());
                }
            }
        }
        ctx.invalidate();
        return;
    }
    let next = match chosen {
        1 => "auto",
        2 => "fast",
        3 => "accurate",
        _ => return,
    };
    {
        let mut ctx = cell.borrow_mut();
        ctx.ocr_engine_default = next.to_owned();
        let saved_ok = ctx
            .client
            .as_mut()
            .is_some_and(|c| c.set_ocr_settings(next, next == "auto").is_ok());
        if let crate::view_router::Route::OcrView(ocr) = ctx.view_stack.current_mut() {
            ocr.engine_used = next.to_owned();
        }
        ctx.state.notice = Some(if saved_ok {
            format!("Default OCR set to {}", next.to_uppercase())
        } else {
            "Could not save OCR engine preference".to_owned()
        });
        ctx.invalidate();
    }
    if let Some(cid) = re_scan_clip_id {
        execute_paste_action_reentrant_safe(cell, crate::popup::PasteAction::ExtractOcr(cid));
    }
}

/// Slices a `RICHEDIT50W` string using single-char newline (`\n`) UTF-16 offsets so multiline
/// selections and emoji surrogate pairs never drift by 1 character per line.
pub(crate) fn slice_utf16_range(text_raw: &str, start_u16: u32, end_u16: u32) -> Option<String> {
    if end_u16 <= start_u16 {
        return None;
    }
    let norm = text_raw.replace("\r\n", "\n");
    let wide: Vec<u16> = norm.encode_utf16().collect();
    let s = (start_u16 as usize).min(wide.len());
    let e = (end_u16 as usize).min(wide.len());
    (e > s).then(|| String::from_utf16_lossy(&wide[s..e]))
}

#[cfg(test)]
mod subview_helper_tests {
    use super::slice_utf16_range;

    #[test]
    fn menu_command_table_maps_one_based_handles_and_rejects_cancel_or_oob() {
        let mut table = super::MenuCommandTable::default();
        let h1 = table.register("first");
        let h2 = table.register("second");
        assert_eq!((h1, h2), (1, 2));
        assert_eq!(table.take(0), None);
        let mut table = super::MenuCommandTable::default();
        let _ = table.register("first");
        let h2 = table.register("second");
        assert_eq!(table.take(99), None);
        let mut table = super::MenuCommandTable::default();
        let _ = table.register("first");
        let _ = table.register("second");
        assert_eq!(table.take(h2), Some("second"));
    }

    #[test]
    fn render_resolved_sections_handles_move_to_workspace_without_double_separators() {
        use clipvaz_core::context_menu::{
            MenuClipContext, MenuSettingsContext, MenuTargetContext, resolve_context_menu,
        };
        let clip = MenuClipContext {
            kind: clipvaz_core::ClipKind::Text,
            text: "hello world",
            is_sensitive: false,
            is_pinned: false,
            in_queue: false,
            in_session_view: false,
            is_global: false,
            is_image_file: false,
            is_pdf_file: false,
            file_exists: true,
            has_source_ref: false,
            source_app: None,
            shift_insert_enabled: false,
            ocr_available: false,
            qr_available: false,
        };
        let settings = MenuSettingsContext {
            workspace_count: 2,
            ..Default::default()
        };
        let sections = resolve_context_menu(&clip, MenuTargetContext::default(), settings);
        let mut cmds = super::MenuCommandTable::default();
        let empty_rendered = super::render_resolved_sections(&sections, "en", &[], &mut cmds);
        assert!(!matches!(
            empty_rendered.last(),
            Some(crate::fluent_menu::MenuItem::Separator)
        ));
        assert!(!empty_rendered.windows(2).any(|w| {
            matches!(
                (&w[0], &w[1]),
                (
                    crate::fluent_menu::MenuItem::Separator,
                    crate::fluent_menu::MenuItem::Separator
                )
            )
        }));
        let ws_sub = vec![crate::fluent_menu::MenuItem::action(
            cmds.register(super::ItemMenuCmd::MoveToWorkspace(1)),
            "Work",
        )];
        let with_ws = super::render_resolved_sections(&sections, "en", &ws_sub, &mut cmds);
        assert!(with_ws.iter().any(|mi| matches!(
            mi,
            crate::fluent_menu::MenuItem::Submenu { label, items, .. }
                if label == "Move to Workspace" && items.len() == 1
        )));
    }

    #[test]
    fn slice_utf16_range_matches_richedit_multiline_and_emoji_offsets() {
        // RICHEDIT50W counts "\r\n" as 1 UTF-16 unit, and 🚀 as 2 UTF-16 units.
        let raw = "line1\r\nline2\r\n🚀 ok";
        // "line1\nline2\n" = 12 units -> slice "🚀 ok" = [12, 17)
        assert_eq!(slice_utf16_range(raw, 12, 17).as_deref(), Some("🚀 ok"));
        assert_eq!(slice_utf16_range(raw, 6, 11).as_deref(), Some("line2"));
        assert_eq!(slice_utf16_range(raw, 5, 5), None);
    }
}
