//! Pure domain types and invariants for Clipvaz.
//! Contains no Win32, UI, SQLite, networking, or async runtime dependencies.

pub mod ai_adapter;
pub mod code_format;
pub mod code_highlight;
pub mod color;
pub mod context_menu;
pub mod context_tools;
pub mod convert;
pub mod daily_tools;
pub mod dev_tools;
pub mod fend_eval;
pub mod file_list;
pub mod finance_tools;
pub mod font_meta;
pub mod fts_sanitize;
pub mod fuzzy_search;
pub mod image_dib;
pub mod image_meta;
pub(crate) mod json_mini;
pub mod legal;
pub mod link_preview;
pub mod link_safety;
pub mod mesh3d;
pub mod mini_tools;
pub mod multi_select;
pub mod ocr_layout;
pub mod qr_encode;
pub mod query_eval;
pub mod rich_preview;
pub mod rich_table;
pub mod role_tools;
pub mod search_guide;
pub mod selection_bar;
pub mod sensitive;
pub mod smart_chips;
pub mod smart_content;
pub mod structured_extract;
pub mod template;
pub mod translation;
pub mod type_registry;
pub mod unit_engine;
pub mod workspace;
pub mod zip_inspect;
pub mod zip_write;

/// Immutable identifier assigned to a stored clip.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ClipId(pub u64);

/// Monotonic state revision advanced on each committed mutation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub struct Revision(pub u64);

impl Revision {
    /// Returns the next revision, failing closed on `u64::MAX`.
    pub fn next(self) -> Option<Self> {
        self.0.checked_add(1).map(Self)
    }
}

/// Effective clipboard capture state owned by the daemon.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CaptureState {
    /// Capture stays disabled until the user explicitly enables it (P1-10).
    #[default]
    Disabled,
    Active,
}

/// Canonical semantic kind of a captured clip.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClipKind {
    Text,
    RichText,
    Image,
    FileList,
    Table,
}

impl ClipKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Text => "text",
            Self::RichText => "rich_text",
            Self::Image => "image",
            Self::FileList => "file_list",
            Self::Table => "table",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "text" => Some(Self::Text),
            "rich_text" => Some(Self::RichText),
            "image" => Some(Self::Image),
            "file_list" => Some(Self::FileList),
            "table" => Some(Self::Table),
            _ => None,
        }
    }
}

/// Returns a UTF-8 safe prefix of `s` at most `max_bytes` bytes long.
pub fn bounded_utf8_prefix(s: &str, max_bytes: usize) -> &str {
    &s[..s.floor_char_boundary(max_bytes.min(s.len()))]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn capture_defaults_to_disabled() {
        assert_eq!(CaptureState::default(), CaptureState::Disabled);
    }

    #[test]
    fn revision_increments_and_rejects_overflow() {
        assert_eq!(Revision(0).next(), Some(Revision(1)));
        assert_eq!(Revision(u64::MAX).next(), None);
    }
}
