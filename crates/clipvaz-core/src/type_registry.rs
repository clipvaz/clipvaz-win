//! Unified Data Type Registry, 7-Stage Strict Precedence Resolver, 16-Byte Magic-Byte Sniffer,
//! SVG Sanitizer, and Semantic Micro-Parsers (`Single Source of Truth`).
//!
//! Pure Rust with zero Win32, UI, SQLite, or network dependencies.

use crate::code_highlight::{CodeLang, detect_code_language};
use crate::color::parse_any_color_rgb;
use crate::context_tools::{
    detect_aspect_ratio, detect_css_box_shadow, is_curl_command, is_text_file_path,
    iso_to_unix_secs, parse_css_gradient_stops, ulid_to_iso_utc,
};
use crate::daily_tools::is_single_phone_number;
use crate::file_list::{FilePreviewCategory, classify_file_path, is_unc_network_path};
use crate::finance_tools::{is_financial_number, quick_sum_dirty_text};
use crate::mini_tools::looks_like_env_file;
use crate::rich_preview::{csv_dimensions, evaluate_math_preview};
use crate::rich_table::{detect_tsv_table, is_valid_svg};
use crate::sensitive::detect_sensitive;
use crate::smart_content::{SmartKind, detect_smart_kind};

/// Maximum auto-read byte budget (`128 KB`) for text/code/SVG sniffing before marking `Oversized`.
pub const MAX_AUTO_SNIFF_BYTES: u64 = 128 * 1024;

/// Raw OS clipboard container type (kept strictly separate from semantic classification).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RawContainer {
    Text,
    RichHtml,
    BitmapImage,
    FileDrop,
    MultiSelect,
}

/// Top-level semantic category for UI grouping, icons, and contextual action routing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SemanticCategory {
    TextMarkup,
    TabularStructured,
    VisualColorVector,
    CodeDevConfig,
    SemanticMicro,
    FileMedia,
    SpecialDefensive,
}

/// 3-Tier preview rendering budget so binary size and RAM stay lean.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RenderTier {
    /// Tier 1: Pure-Rust native decode/render (<5 ms, zero external runtime).
    T1Native,
    /// Tier 2: Windows Shell (`IShellItemImageFactory`) / WIC + light header metadata.
    T2ShellWic,
    /// Tier 3: Safe metadata & opt-in card (zero heavy decode or auto-download).
    T3MetadataSafety,
}

impl RenderTier {
    pub const fn badge(self) -> &'static str {
        match self {
            Self::T1Native => "T1",
            Self::T2ShellWic => "T2",
            Self::T3MetadataSafety => "T3",
        }
    }
}

/// Special or defensive states that preempt normal auto-rendering.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SpecialState {
    SensitiveSecret,
    MissingFile,
    CloudOnly,
    UncNetwork,
    Encrypted,
    Oversized,
    CorruptBinary,
}

/// Canonical semantic type resolved by the 7-stage precedence chain.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SemanticType {
    PlainText,
    Markdown,
    HtmlMarkup,
    GitDiff,
    LatexMath,
    DiagramMermaid,
    TsvTable,
    CsvTable,
    JsonData,
    YamlConfig,
    TomlConfig,
    XmlData,
    EnvConfig,
    ColorValue,
    CssVisual,
    InlineSvg,
    ImageDataUri,
    CodeSnippet(CodeLang),
    UrlLink,
    CurlCommand,
    JwtToken,
    PemCertificate,
    WifiPayload,
    VCardOrIcal,
    StackTrace,
    SubtitleText,
    CronExpr,
    IpCidr,
    HttpStatus,
    UuidOrUlid,
    TimestampValue,
    FinanceOrMath,
    AspectRatio,
    PhoneNumber,
    EmailAddress,
    RegexLiteral,
    Base64Encoded,
    FilePathText,
    UnicodeGlyph,
    FileRasterImage,
    FileVectorSvg,
    FileModel3D,
    FileAudio,
    FileVideo,
    FilePdf,
    FileOfficeDoc,
    FileArchive,
    FileFont,
    FileDatabase,
    FileExecutable,
    FileUnknown,
    MultiSelectBatch,
    Special(SpecialState),
}

/// Deterministic classification output consumed by Preview Panel, Smart Chips & Context Menu.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ResolvedClipType {
    pub category: SemanticCategory,
    pub semantic: SemanticType,
    pub tier: RenderTier,
    pub badge: &'static str,
}

/// Complete single-pass clip analysis snapshot shared by badge, filter, preview, chips, and menu.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ResolvedClipAnalysis {
    pub clip_type: ResolvedClipType,
    pub smart_kind: Option<SmartKind>,
    pub color_rgb: Option<u32>,
    pub code_lang: Option<CodeLang>,
    pub is_table: bool,
    pub is_color: bool,
    pub is_number_or_finance: bool,
    pub is_contact: bool,
}

impl ResolvedClipAnalysis {
    fn from_type(clip_type: ResolvedClipType) -> Self {
        Self {
            clip_type,
            smart_kind: None,
            color_rgb: None,
            code_lang: None,
            is_table: false,
            is_color: false,
            is_number_or_finance: false,
            is_contact: false,
        }
    }
}

/// Pure input snapshot for `classify_clip`.
#[derive(Debug, Clone, Default)]
pub struct ClassifyInput<'a> {
    pub container: Option<RawContainer>,
    pub text: &'a str,
    pub file_path: Option<&'a str>,
    pub magic_header: Option<&'a [u8]>,
    pub byte_len: u64,
    pub is_sensitive: bool,
    pub file_missing: bool,
    pub file_cloud_only: bool,
    pub file_encrypted: bool,
}

/// Sniffs common binary/media/archive formats from up to the first 16 header bytes.
pub fn sniff_magic_bytes(header: &[u8]) -> Option<SemanticType> {
    if header.len() >= 8 && header.starts_with(b"\x89PNG\r\n\x1a\n") {
        return Some(SemanticType::FileRasterImage);
    }
    if header.len() >= 3 && header[0] == 0xFF && header[1] == 0xD8 && header[2] == 0xFF {
        return Some(SemanticType::FileRasterImage);
    }
    if header.len() >= 6 && (header.starts_with(b"GIF87a") || header.starts_with(b"GIF89a")) {
        return Some(SemanticType::FileRasterImage);
    }
    if header.len() >= 12 && &header[0..4] == b"RIFF" && &header[8..12] == b"WEBP" {
        return Some(SemanticType::FileRasterImage);
    }
    if header.len() >= 12 && &header[0..4] == b"RIFF" && &header[8..12] == b"WAVE" {
        return Some(SemanticType::FileAudio);
    }
    if header.len() >= 4 && header.starts_with(b"%PDF") {
        return Some(SemanticType::FilePdf);
    }
    if header.len() >= 4 && header.starts_with(b"PK\x03\x04") {
        return Some(SemanticType::FileArchive);
    }
    if header.len() >= 6 && header.starts_with(b"7z\xBC\xAF\x27\x1C") {
        return Some(SemanticType::FileArchive);
    }
    if header.len() >= 7 && header.starts_with(b"Rar!\x1A\x07") {
        return Some(SemanticType::FileArchive);
    }
    if header.len() >= 16 && header.starts_with(b"SQLite format 3\0") {
        return Some(SemanticType::FileDatabase);
    }
    if header.len() >= 4 && header.starts_with(b"glTF") {
        return Some(SemanticType::FileModel3D);
    }
    if header.len() >= 4
        && (header.starts_with(b"wOF2")
            || header.starts_with(b"wOFF")
            || header.starts_with(b"OTTO")
            || header.starts_with(&[0x00, 0x01, 0x00, 0x00]))
    {
        return Some(SemanticType::FileFont);
    }
    if header.len() >= 4 && header.starts_with(b"fLaC") {
        return Some(SemanticType::FileAudio);
    }
    if header.len() >= 8 && &header[4..8] == b"ftyp" {
        return Some(SemanticType::FileVideo);
    }
    if header.len() >= 2 && header.starts_with(b"MZ") {
        return Some(SemanticType::FileExecutable);
    }
    if header.len() >= 4 && header.starts_with(b"\x7FELF") {
        return Some(SemanticType::FileExecutable);
    }
    None
}

/// Single-pass semantic analyzer returning both `ResolvedClipType` and derived flags/hints
/// so callers never re-run `detect_smart_kind`, color, table, code, or contact classifiers.
pub fn analyze_clip(input: &ClassifyInput<'_>) -> ResolvedClipAnalysis {
    let trimmed = input.text.trim();

    if input.container == Some(RawContainer::MultiSelect) {
        return ResolvedClipAnalysis::from_type(ResolvedClipType {
            category: SemanticCategory::SpecialDefensive,
            semantic: SemanticType::MultiSelectBatch,
            tier: RenderTier::T1Native,
            badge: "Batch",
        });
    }

    // Stage 1: Sensitive / Secret Guard (highest priority — beats Hex, URL, Base64, PEM, etc.).
    let is_private_pem = parse_pem_block(trimmed).is_some_and(|p| p.is_private_key);
    let is_otpauth = trimmed.to_ascii_lowercase().starts_with("otpauth://");
    let non_jwt_secret =
        detect_sensitive(trimmed).is_some_and(|k| k != crate::sensitive::SensitiveKind::JwtToken);
    if input.is_sensitive || is_private_pem || is_otpauth || non_jwt_secret {
        return ResolvedClipAnalysis::from_type(ResolvedClipType {
            category: SemanticCategory::SpecialDefensive,
            semantic: SemanticType::Special(SpecialState::SensitiveSecret),
            tier: RenderTier::T3MetadataSafety,
            badge: "Sensitive",
        });
    }

    // Stage 2: Special File States (Missing > CloudOnly > UNC > Encrypted > Oversized).
    if input.file_missing {
        return ResolvedClipAnalysis::from_type(ResolvedClipType {
            category: SemanticCategory::SpecialDefensive,
            semantic: SemanticType::Special(SpecialState::MissingFile),
            tier: RenderTier::T3MetadataSafety,
            badge: "Missing File",
        });
    }
    if input.file_cloud_only {
        return ResolvedClipAnalysis::from_type(ResolvedClipType {
            category: SemanticCategory::SpecialDefensive,
            semantic: SemanticType::Special(SpecialState::CloudOnly),
            tier: RenderTier::T3MetadataSafety,
            badge: "Cloud-Only",
        });
    }
    if let Some(fp) = input.file_path
        && is_unc_network_path(fp)
    {
        return ResolvedClipAnalysis::from_type(ResolvedClipType {
            category: SemanticCategory::SpecialDefensive,
            semantic: SemanticType::Special(SpecialState::UncNetwork),
            tier: RenderTier::T3MetadataSafety,
            badge: "Network File",
        });
    }
    if input.file_encrypted {
        return ResolvedClipAnalysis::from_type(ResolvedClipType {
            category: SemanticCategory::SpecialDefensive,
            semantic: SemanticType::Special(SpecialState::Encrypted),
            tier: RenderTier::T3MetadataSafety,
            badge: "Encrypted",
        });
    }
    if input.byte_len > MAX_AUTO_SNIFF_BYTES
        && matches!(
            input.container,
            Some(RawContainer::Text | RawContainer::RichHtml)
        )
    {
        return ResolvedClipAnalysis::from_type(ResolvedClipType {
            category: SemanticCategory::SpecialDefensive,
            semantic: SemanticType::Special(SpecialState::Oversized),
            tier: RenderTier::T3MetadataSafety,
            badge: "Oversized",
        });
    }

    // Stage 3: FileDrop (Magic Bytes + Extension) or BitmapImage.
    if input.container == Some(RawContainer::BitmapImage) {
        return ResolvedClipAnalysis::from_type(ResolvedClipType {
            category: SemanticCategory::FileMedia,
            semantic: SemanticType::FileRasterImage,
            tier: RenderTier::T1Native,
            badge: "Image",
        });
    }
    if input.container == Some(RawContainer::FileDrop) || input.file_path.is_some() {
        let clip_type = classify_file_drop(input.file_path.unwrap_or(trimmed), input.magic_header);
        let code_lang =
            crate::code_highlight::lang_from_filename(input.file_path.unwrap_or(trimmed));
        return ResolvedClipAnalysis {
            code_lang,
            ..ResolvedClipAnalysis::from_type(clip_type)
        };
    }

    // Single `detect_smart_kind` evaluation reused across stages 4–5.
    let smart_kind = detect_smart_kind(trimmed);
    let color_rgb = parse_any_color_rgb(trimmed);

    // Stage 4: Exact Visual / Structured Payload.
    if parse_image_data_uri(trimmed).is_some() {
        return ResolvedClipAnalysis {
            smart_kind,
            ..ResolvedClipAnalysis::from_type(ResolvedClipType {
                category: SemanticCategory::VisualColorVector,
                semantic: SemanticType::ImageDataUri,
                tier: RenderTier::T1Native,
                badge: "Image Data URI",
            })
        };
    }
    if is_valid_svg(trimmed) {
        return ResolvedClipAnalysis {
            smart_kind,
            ..ResolvedClipAnalysis::from_type(ResolvedClipType {
                category: SemanticCategory::VisualColorVector,
                semantic: SemanticType::InlineSvg,
                tier: RenderTier::T1Native,
                badge: "SVG Vector",
            })
        };
    }
    if let Some(rgb) = color_rgb {
        return ResolvedClipAnalysis {
            smart_kind,
            color_rgb: Some(rgb),
            is_color: true,
            ..ResolvedClipAnalysis::from_type(ResolvedClipType {
                category: SemanticCategory::VisualColorVector,
                semantic: SemanticType::ColorValue,
                tier: RenderTier::T1Native,
                badge: "Color",
            })
        };
    }
    if parse_css_gradient_stops(trimmed).is_some() || detect_css_box_shadow(trimmed).is_some() {
        return ResolvedClipAnalysis {
            smart_kind,
            ..ResolvedClipAnalysis::from_type(ResolvedClipType {
                category: SemanticCategory::VisualColorVector,
                semantic: SemanticType::CssVisual,
                tier: RenderTier::T1Native,
                badge: "CSS Visual",
            })
        };
    }
    if smart_kind == Some(SmartKind::Jwt) {
        return ResolvedClipAnalysis {
            smart_kind,
            ..ResolvedClipAnalysis::from_type(ResolvedClipType {
                category: SemanticCategory::SemanticMicro,
                semantic: SemanticType::JwtToken,
                tier: RenderTier::T1Native,
                badge: "JWT",
            })
        };
    }
    if parse_pem_block(trimmed).is_some() {
        return ResolvedClipAnalysis {
            smart_kind,
            ..ResolvedClipAnalysis::from_type(ResolvedClipType {
                category: SemanticCategory::SemanticMicro,
                semantic: SemanticType::PemCertificate,
                tier: RenderTier::T1Native,
                badge: "X.509 PEM",
            })
        };
    }
    if parse_wifi_payload(trimmed).is_some() {
        return ResolvedClipAnalysis {
            smart_kind,
            ..ResolvedClipAnalysis::from_type(ResolvedClipType {
                category: SemanticCategory::SemanticMicro,
                semantic: SemanticType::WifiPayload,
                tier: RenderTier::T1Native,
                badge: "Wi-Fi QR",
            })
        };
    }
    if parse_vcard_or_ical(trimmed).is_some() {
        return ResolvedClipAnalysis {
            smart_kind,
            is_contact: true,
            ..ResolvedClipAnalysis::from_type(ResolvedClipType {
                category: SemanticCategory::SemanticMicro,
                semantic: SemanticType::VCardOrIcal,
                tier: RenderTier::T1Native,
                badge: "Contact/Event",
            })
        };
    }
    if is_curl_command(trimmed) {
        return ResolvedClipAnalysis {
            smart_kind,
            ..ResolvedClipAnalysis::from_type(ResolvedClipType {
                category: SemanticCategory::SemanticMicro,
                semantic: SemanticType::CurlCommand,
                tier: RenderTier::T1Native,
                badge: "cURL",
            })
        };
    }
    if smart_kind == Some(SmartKind::Url) {
        return ResolvedClipAnalysis {
            smart_kind,
            ..ResolvedClipAnalysis::from_type(ResolvedClipType {
                category: SemanticCategory::SemanticMicro,
                semantic: SemanticType::UrlLink,
                tier: RenderTier::T1Native,
                badge: "URL",
            })
        };
    }
    if detect_tsv_table(trimmed).is_some() {
        return ResolvedClipAnalysis {
            smart_kind,
            is_table: true,
            ..ResolvedClipAnalysis::from_type(ResolvedClipType {
                category: SemanticCategory::TabularStructured,
                semantic: SemanticType::TsvTable,
                tier: RenderTier::T1Native,
                badge: "TSV Table",
            })
        };
    }
    if csv_dimensions(trimmed).is_some() {
        return ResolvedClipAnalysis {
            smart_kind,
            is_table: true,
            ..ResolvedClipAnalysis::from_type(ResolvedClipType {
                category: SemanticCategory::TabularStructured,
                semantic: SemanticType::CsvTable,
                tier: RenderTier::T1Native,
                badge: "CSV Table",
            })
        };
    }
    if smart_kind == Some(SmartKind::Json) {
        return ResolvedClipAnalysis {
            smart_kind,
            ..ResolvedClipAnalysis::from_type(ResolvedClipType {
                category: SemanticCategory::TabularStructured,
                semantic: SemanticType::JsonData,
                tier: RenderTier::T1Native,
                badge: "JSON",
            })
        };
    }
    if looks_like_env_file(trimmed) {
        return ResolvedClipAnalysis {
            smart_kind,
            ..ResolvedClipAnalysis::from_type(ResolvedClipType {
                category: SemanticCategory::TabularStructured,
                semantic: SemanticType::EnvConfig,
                tier: RenderTier::T1Native,
                badge: ".env Config",
            })
        };
    }
    if trimmed.starts_with("<?xml")
        || (trimmed.starts_with('<')
            && trimmed.ends_with('>')
            && trimmed.contains("</")
            && !crate::rich_preview::looks_like_html(trimmed))
    {
        return ResolvedClipAnalysis {
            smart_kind,
            ..ResolvedClipAnalysis::from_type(ResolvedClipType {
                category: SemanticCategory::TabularStructured,
                semantic: SemanticType::XmlData,
                tier: RenderTier::T1Native,
                badge: "XML",
            })
        };
    }

    // Stage 5: Semantic Micro-Parsers.
    if crate::rich_preview::explain_cron_expr(trimmed).is_some() {
        return ResolvedClipAnalysis {
            smart_kind,
            ..ResolvedClipAnalysis::from_type(ResolvedClipType {
                category: SemanticCategory::SemanticMicro,
                semantic: SemanticType::CronExpr,
                tier: RenderTier::T1Native,
                badge: "Cron",
            })
        };
    }
    if parse_stack_trace_top_frame(trimmed).is_some() {
        return ResolvedClipAnalysis {
            smart_kind,
            ..ResolvedClipAnalysis::from_type(ResolvedClipType {
                category: SemanticCategory::SemanticMicro,
                semantic: SemanticType::StackTrace,
                tier: RenderTier::T1Native,
                badge: "Stack Trace",
            })
        };
    }
    if crate::rich_preview::looks_like_diff(trimmed) {
        return ResolvedClipAnalysis {
            smart_kind,
            ..ResolvedClipAnalysis::from_type(ResolvedClipType {
                category: SemanticCategory::TextMarkup,
                semantic: SemanticType::GitDiff,
                tier: RenderTier::T1Native,
                badge: "Git Diff",
            })
        };
    }
    if strip_subtitle_timestamps(trimmed).is_some() {
        return ResolvedClipAnalysis {
            smart_kind,
            ..ResolvedClipAnalysis::from_type(ResolvedClipType {
                category: SemanticCategory::SemanticMicro,
                semantic: SemanticType::SubtitleText,
                tier: RenderTier::T1Native,
                badge: "Subtitle",
            })
        };
    }
    if detect_aspect_ratio(trimmed).is_some() {
        return ResolvedClipAnalysis {
            smart_kind,
            ..ResolvedClipAnalysis::from_type(ResolvedClipType {
                category: SemanticCategory::SemanticMicro,
                semantic: SemanticType::AspectRatio,
                tier: RenderTier::T1Native,
                badge: "Aspect Ratio",
            })
        };
    }
    if iso_to_unix_secs(trimmed).is_some()
        || crate::rich_preview::try_build_timestamp_doc(trimmed).is_some()
    {
        return ResolvedClipAnalysis {
            smart_kind,
            ..ResolvedClipAnalysis::from_type(ResolvedClipType {
                category: SemanticCategory::SemanticMicro,
                semantic: SemanticType::TimestampValue,
                tier: RenderTier::T1Native,
                badge: "Timestamp",
            })
        };
    }
    if evaluate_math_preview(trimmed).is_some()
        || is_financial_number(trimmed)
        || quick_sum_dirty_text(trimmed).is_some()
        || crate::role_tools::compute_number_list_stats(trimmed).is_some()
    {
        return ResolvedClipAnalysis {
            smart_kind,
            is_number_or_finance: true,
            ..ResolvedClipAnalysis::from_type(ResolvedClipType {
                category: SemanticCategory::SemanticMicro,
                semantic: SemanticType::FinanceOrMath,
                tier: RenderTier::T1Native,
                badge: "Finance/Math",
            })
        };
    }
    if let Some(unit_b) = crate::unit_engine::resolve_standalone_conversion(
        trimmed,
        crate::unit_engine::UnitContext::default(),
    ) {
        return ResolvedClipAnalysis {
            smart_kind,
            is_number_or_finance: true,
            ..ResolvedClipAnalysis::from_type(ResolvedClipType {
                category: SemanticCategory::SemanticMicro,
                semantic: SemanticType::FinanceOrMath,
                tier: RenderTier::T1Native,
                badge: unit_b.badge,
            })
        };
    }
    if is_single_phone_number(trimmed) {
        return ResolvedClipAnalysis {
            smart_kind,
            is_contact: true,
            ..ResolvedClipAnalysis::from_type(ResolvedClipType {
                category: SemanticCategory::SemanticMicro,
                semantic: SemanticType::PhoneNumber,
                tier: RenderTier::T1Native,
                badge: "Phone",
            })
        };
    }
    if ulid_to_iso_utc(trimmed).is_some() || smart_kind == Some(SmartKind::Uuid) {
        return ResolvedClipAnalysis {
            smart_kind,
            ..ResolvedClipAnalysis::from_type(ResolvedClipType {
                category: SemanticCategory::SemanticMicro,
                semantic: SemanticType::UuidOrUlid,
                tier: RenderTier::T1Native,
                badge: "UUID/ULID",
            })
        };
    }
    if smart_kind == Some(SmartKind::Email) {
        return ResolvedClipAnalysis {
            smart_kind,
            is_contact: true,
            ..ResolvedClipAnalysis::from_type(ResolvedClipType {
                category: SemanticCategory::SemanticMicro,
                semantic: SemanticType::EmailAddress,
                tier: RenderTier::T1Native,
                badge: "Email",
            })
        };
    }
    if smart_kind == Some(SmartKind::Base64) {
        return ResolvedClipAnalysis {
            smart_kind,
            ..ResolvedClipAnalysis::from_type(ResolvedClipType {
                category: SemanticCategory::SemanticMicro,
                semantic: SemanticType::Base64Encoded,
                tier: RenderTier::T1Native,
                badge: "Base64",
            })
        };
    }
    if is_text_file_path(trimmed) {
        return ResolvedClipAnalysis {
            smart_kind,
            ..ResolvedClipAnalysis::from_type(ResolvedClipType {
                category: SemanticCategory::SemanticMicro,
                semantic: SemanticType::FilePathText,
                tier: RenderTier::T1Native,
                badge: "File Path",
            })
        };
    }
    if inspect_unicode_glyph(trimmed).is_some() {
        return ResolvedClipAnalysis {
            smart_kind,
            ..ResolvedClipAnalysis::from_type(ResolvedClipType {
                category: SemanticCategory::SemanticMicro,
                semantic: SemanticType::UnicodeGlyph,
                tier: RenderTier::T1Native,
                badge: "Unicode",
            })
        };
    }

    // Stage 6: Code / Markdown / Diagram / Markup.
    if looks_like_mermaid(trimmed) {
        return ResolvedClipAnalysis {
            smart_kind,
            ..ResolvedClipAnalysis::from_type(ResolvedClipType {
                category: SemanticCategory::TextMarkup,
                semantic: SemanticType::DiagramMermaid,
                tier: RenderTier::T1Native,
                badge: "Mermaid",
            })
        };
    }
    if crate::rich_preview::looks_like_html(trimmed) {
        return ResolvedClipAnalysis {
            smart_kind,
            ..ResolvedClipAnalysis::from_type(ResolvedClipType {
                category: SemanticCategory::TextMarkup,
                semantic: SemanticType::HtmlMarkup,
                tier: RenderTier::T1Native,
                badge: "HTML Text",
            })
        };
    }
    if let Some(lang) = detect_code_language(trimmed, None) {
        return ResolvedClipAnalysis {
            smart_kind,
            code_lang: Some(lang),
            ..ResolvedClipAnalysis::from_type(ResolvedClipType {
                category: SemanticCategory::CodeDevConfig,
                semantic: SemanticType::CodeSnippet(lang),
                tier: RenderTier::T1Native,
                badge: lang.display_name(),
            })
        };
    }
    if crate::rich_preview::looks_like_markdown(trimmed) {
        return ResolvedClipAnalysis {
            smart_kind,
            ..ResolvedClipAnalysis::from_type(ResolvedClipType {
                category: SemanticCategory::TextMarkup,
                semantic: SemanticType::Markdown,
                tier: RenderTier::T1Native,
                badge: "Markdown Text",
            })
        };
    }

    // Stage 7: Plain Text fallback.
    ResolvedClipAnalysis {
        smart_kind,
        ..ResolvedClipAnalysis::from_type(ResolvedClipType {
            category: SemanticCategory::TextMarkup,
            semantic: SemanticType::PlainText,
            tier: RenderTier::T1Native,
            badge: if input.container == Some(RawContainer::RichHtml) {
                "Rich Text"
            } else {
                "Plain Text"
            },
        })
    }
}

pub fn classify_file_drop(path: &str, magic_header: Option<&[u8]>) -> ResolvedClipType {
    let primary = path.split(" (+").next().unwrap_or(path).trim();
    let lower = primary.to_ascii_lowercase();
    if lower.ends_with(".svg") {
        return ResolvedClipType {
            category: SemanticCategory::VisualColorVector,
            semantic: SemanticType::FileVectorSvg,
            tier: RenderTier::T1Native,
            badge: "SVG File",
        };
    }
    if lower.ends_with(".json") || lower.ends_with(".jsonc") {
        return ResolvedClipType {
            category: SemanticCategory::TabularStructured,
            semantic: SemanticType::JsonData,
            tier: RenderTier::T1Native,
            badge: "JSON File",
        };
    }
    if lower.ends_with(".yaml") || lower.ends_with(".yml") {
        return ResolvedClipType {
            category: SemanticCategory::TabularStructured,
            semantic: SemanticType::YamlConfig,
            tier: RenderTier::T1Native,
            badge: "YAML File",
        };
    }
    if lower.ends_with(".toml") {
        return ResolvedClipType {
            category: SemanticCategory::TabularStructured,
            semantic: SemanticType::TomlConfig,
            tier: RenderTier::T1Native,
            badge: "TOML File",
        };
    }
    if lower.ends_with(".pdf") {
        return ResolvedClipType {
            category: SemanticCategory::FileMedia,
            semantic: SemanticType::FilePdf,
            tier: RenderTier::T1Native,
            badge: "PDF File",
        };
    }
    if lower.ends_with(".docx") || lower.ends_with(".xlsx") || lower.ends_with(".pptx") {
        return ResolvedClipType {
            category: SemanticCategory::FileMedia,
            semantic: SemanticType::FileOfficeDoc,
            tier: RenderTier::T1Native,
            badge: "Office Doc",
        };
    }
    if let Some(hdr) = magic_header
        && let Some(magic_ty) = sniff_magic_bytes(hdr)
    {
        let (tier, badge) = match magic_ty {
            SemanticType::FileRasterImage => (RenderTier::T1Native, "Image File"),
            SemanticType::FilePdf => (RenderTier::T1Native, "PDF File"),
            SemanticType::FileArchive => (RenderTier::T1Native, "Archive"),
            SemanticType::FileDatabase => (RenderTier::T1Native, "SQLite DB"),
            SemanticType::FileFont => (RenderTier::T1Native, "Font File"),
            SemanticType::FileAudio => (RenderTier::T2ShellWic, "Audio File"),
            SemanticType::FileVideo => (RenderTier::T2ShellWic, "Video File"),
            SemanticType::FileModel3D => (RenderTier::T2ShellWic, "3D Model"),
            SemanticType::FileExecutable => (RenderTier::T3MetadataSafety, "Executable"),
            _ => (RenderTier::T3MetadataSafety, "File"),
        };
        return ResolvedClipType {
            category: SemanticCategory::FileMedia,
            semantic: magic_ty,
            tier,
            badge,
        };
    }
    match classify_file_path(primary) {
        FilePreviewCategory::Image => ResolvedClipType {
            category: SemanticCategory::FileMedia,
            semantic: SemanticType::FileRasterImage,
            tier: RenderTier::T1Native,
            badge: "Image File",
        },
        FilePreviewCategory::Model3D => ResolvedClipType {
            category: SemanticCategory::FileMedia,
            semantic: SemanticType::FileModel3D,
            tier: RenderTier::T2ShellWic,
            badge: "3D Model",
        },
        FilePreviewCategory::Audio => ResolvedClipType {
            category: SemanticCategory::FileMedia,
            semantic: SemanticType::FileAudio,
            tier: RenderTier::T2ShellWic,
            badge: "Audio File",
        },
        FilePreviewCategory::Video => ResolvedClipType {
            category: SemanticCategory::FileMedia,
            semantic: SemanticType::FileVideo,
            tier: RenderTier::T2ShellWic,
            badge: "Video File",
        },
        FilePreviewCategory::Archive => ResolvedClipType {
            category: SemanticCategory::FileMedia,
            semantic: SemanticType::FileArchive,
            tier: RenderTier::T1Native,
            badge: "Archive",
        },
        FilePreviewCategory::Font => ResolvedClipType {
            category: SemanticCategory::FileMedia,
            semantic: SemanticType::FileFont,
            tier: RenderTier::T1Native,
            badge: "Font File",
        },
        FilePreviewCategory::Database => ResolvedClipType {
            category: SemanticCategory::FileMedia,
            semantic: SemanticType::FileDatabase,
            tier: RenderTier::T1Native,
            badge: "SQLite DB",
        },
        FilePreviewCategory::Executable => ResolvedClipType {
            category: SemanticCategory::FileMedia,
            semantic: SemanticType::FileExecutable,
            tier: RenderTier::T3MetadataSafety,
            badge: "Executable",
        },
        FilePreviewCategory::SensitiveBlocked => ResolvedClipType {
            category: SemanticCategory::SpecialDefensive,
            semantic: SemanticType::Special(SpecialState::SensitiveSecret),
            tier: RenderTier::T3MetadataSafety,
            badge: "Sensitive File",
        },
        _ => ResolvedClipType {
            category: SemanticCategory::FileMedia,
            semantic: SemanticType::FileUnknown,
            tier: RenderTier::T3MetadataSafety,
            badge: "File",
        },
    }
}

/// Result of SVG security & structure validation before preview rendering.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SvgSafetyReport {
    pub safe_to_render: bool,
    pub malformed: bool,
    pub blocked_reasons: Vec<&'static str>,
}

/// Validates an SVG string against active scripts, event handlers, foreignObject, and external network hrefs.
pub fn sanitize_svg_for_preview(raw: &str) -> SvgSafetyReport {
    let trimmed = raw.trim();
    if !is_valid_svg(trimmed) || !trimmed.to_ascii_lowercase().contains("</svg>") {
        return SvgSafetyReport {
            safe_to_render: false,
            malformed: true,
            blocked_reasons: vec!["Malformed SVG"],
        };
    }
    let lower = trimmed.to_ascii_lowercase();
    let mut blocked = Vec::new();
    if lower.contains("<script") {
        blocked.push("<script> blocked");
    }
    if lower.contains("javascript:") {
        blocked.push("javascript: URI blocked");
    }
    if lower.contains("<foreignobject") {
        blocked.push("<foreignObject> blocked");
    }
    if lower.contains("onload=") || lower.contains("onerror=") || lower.contains("onclick=") {
        blocked.push("inline event handler blocked");
    }
    if lower.contains("href=\"http://")
        || lower.contains("href=\"https://")
        || lower.contains("href='http://")
        || lower.contains("href='https://")
    {
        blocked.push("external network href blocked");
    }
    SvgSafetyReport {
        safe_to_render: blocked.is_empty(),
        malformed: false,
        blocked_reasons: blocked,
    }
}

/// Parsed `data:image/*;base64,...` or `data:image/svg+xml,...` payload.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImageDataUriInfo {
    pub mime: String,
    pub is_base64: bool,
    pub est_decoded_bytes: usize,
    pub payload: String,
}

pub fn parse_image_data_uri(raw: &str) -> Option<ImageDataUriInfo> {
    let trimmed = raw.trim();
    let rest = trimmed.strip_prefix("data:image/")?;
    let (meta, payload) = rest.split_once(',')?;
    if payload.is_empty() {
        return None;
    }
    let is_base64 = meta.to_ascii_lowercase().ends_with(";base64");
    let subtype = meta.split(';').next()?.trim().to_ascii_lowercase();
    if subtype.is_empty() {
        return None;
    }
    let est_decoded_bytes = if is_base64 {
        (payload.trim().len() * 3) / 4
    } else {
        payload.len()
    };
    Some(ImageDataUriInfo {
        mime: format!("image/{subtype}"),
        is_base64,
        est_decoded_bytes,
        payload: payload.to_owned(),
    })
}

/// Parsed `WIFI:S:<ssid>;T:<sec>;P:<pass>;;` QR payload.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WifiPayloadInfo {
    pub ssid: String,
    pub security: String,
    pub password: String,
}

pub fn parse_wifi_payload(raw: &str) -> Option<WifiPayloadInfo> {
    let rest = raw.trim().strip_prefix("WIFI:")?;
    let mut ssid = String::new();
    let mut security = "Open".to_owned();
    let mut password = String::new();
    for part in rest.split(';') {
        if let Some(v) = part.strip_prefix("S:") {
            ssid = v.to_owned();
        } else if let Some(v) = part.strip_prefix("T:")
            && !v.is_empty()
        {
            security = v.to_owned();
        } else if let Some(v) = part.strip_prefix("P:") {
            password = v.to_owned();
        }
    }
    if ssid.is_empty() {
        return None;
    }
    Some(WifiPayloadInfo {
        ssid,
        security,
        password,
    })
}

/// Parsed PEM certificate or private key block.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PemBlockInfo {
    pub label: String,
    pub is_private_key: bool,
    pub body_len: usize,
}

pub fn parse_pem_block(raw: &str) -> Option<PemBlockInfo> {
    let trimmed = raw.trim();
    let first = trimmed.lines().next()?.trim();
    let label = first
        .strip_prefix("-----BEGIN ")?
        .strip_suffix("-----")?
        .trim();
    if label.is_empty() || !trimmed.contains("-----END ") {
        return None;
    }
    let upper = label.to_ascii_uppercase();
    let is_private_key = upper.contains("PRIVATE KEY") || upper.contains("OPENSSH PRIVATE");
    Some(PemBlockInfo {
        label: label.to_owned(),
        is_private_key,
        body_len: trimmed.len(),
    })
}

/// Extracts top `file:line` frame from Rust, JS/TS, Python, or Java stack traces.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StackTraceInfo {
    pub top_frame: String,
    pub frame_count: usize,
}

pub fn parse_stack_trace_top_frame(raw: &str) -> Option<StackTraceInfo> {
    if raw.lines().count() < 2 {
        return None;
    }
    let mut frames = Vec::new();
    for line in raw.lines() {
        let t = line.trim();
        // Rust: `at src/popup.rs:412:17` or `--> src/main.rs:10:5`
        if let Some(rest) = t.strip_prefix("at ").or_else(|| t.strip_prefix("--> "))
            && let Some(frame) = extract_file_line_token(rest)
        {
            frames.push(frame);
            continue;
        }
        // Python: `File "/app/main.py", line 42, in run`
        if let Some(after_file) = t.strip_prefix("File \"")
            && let Some((file, tail)) = after_file.split_once("\", line ")
        {
            let line_num: String = tail.chars().take_while(|c| c.is_ascii_digit()).collect();
            if !line_num.is_empty() {
                frames.push(format!("{file}:{line_num}"));
            }
        }
    }
    if frames.is_empty() {
        return None;
    }
    Some(StackTraceInfo {
        top_frame: frames[0].clone(),
        frame_count: frames.len(),
    })
}

fn extract_file_line_token(s: &str) -> Option<String> {
    // Handle `fnName (path/file.ts:42:9)` or `path/file.rs:42:9`
    let inner = if let Some((_, inside)) = s.rsplit_once('(') {
        inside.trim_end_matches(')')
    } else {
        s
    };
    let mut parts = inner.rsplitn(3, ':');
    let last = parts.next()?;
    let mid = parts.next()?;
    if !last.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    if mid.chars().all(|c| c.is_ascii_digit()) {
        let file = parts.next()?;
        if file.contains('.') {
            return Some(format!("{file}:{mid}"));
        }
    } else if mid.contains('.') {
        return Some(format!("{mid}:{last}"));
    }
    None
}

/// Unicode / Emoji single-character codepoint breakdown.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnicodeGlyphInfo {
    pub ch: char,
    pub codepoint: String,
    pub utf8_hex: String,
    pub html_entity: String,
    pub css_escape: String,
}

pub fn inspect_unicode_glyph(raw: &str) -> Option<UnicodeGlyphInfo> {
    let trimmed = raw.trim();
    let mut chars = trimmed.chars();
    let ch = chars.next()?;
    if chars.next().is_some() {
        return None;
    }
    // Only trigger for non-ASCII characters (emoji, symbols, invisible chars, accented glyphs).
    if ch.is_ascii_alphanumeric() || ch.is_ascii_punctuation() || ch == ' ' {
        return None;
    }
    let cp = ch as u32;
    let mut buf = [0u8; 4];
    let encoded = ch.encode_utf8(&mut buf);
    let utf8_hex = encoded
        .as_bytes()
        .iter()
        .map(|b| format!("{b:02X}"))
        .collect::<Vec<_>>()
        .join(" ");
    Some(UnicodeGlyphInfo {
        ch,
        codepoint: format!("U+{cp:04X}"),
        utf8_hex,
        html_entity: format!("&#x{cp:X};"),
        css_escape: format!("\\{cp:X}"),
    })
}

/// Parsed vCard or iCal snippet.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VCardOrIcalInfo {
    pub kind: &'static str,
    pub title: String,
    pub phone: Option<String>,
    pub email: Option<String>,
    pub date: Option<String>,
}

pub fn parse_vcard_or_ical(raw: &str) -> Option<VCardOrIcalInfo> {
    let upper = raw.to_ascii_uppercase();
    let kind = if upper.contains("BEGIN:VCARD") {
        "vCard"
    } else if upper.contains("BEGIN:VEVENT") || upper.contains("BEGIN:VCALENDAR") {
        "iCal"
    } else {
        return None;
    };
    let mut title = String::new();
    let mut phone = None;
    let mut email = None;
    let mut date = None;
    for line in raw.lines() {
        let t = line.trim();
        let Some((k, v)) = t.split_once(':') else {
            continue;
        };
        let ku = k.to_ascii_uppercase();
        if (ku == "FN" || ku == "SUMMARY") && title.is_empty() {
            title = v.trim().to_owned();
        } else if ku.starts_with("TEL") && phone.is_none() {
            phone = Some(v.trim().to_owned());
        } else if ku.starts_with("EMAIL") && email.is_none() {
            email = Some(v.trim().to_owned());
        } else if ku.starts_with("DTSTART") && date.is_none() {
            date = Some(v.trim().to_owned());
        }
    }
    if title.is_empty() {
        title = kind.to_owned();
    }
    Some(VCardOrIcalInfo {
        kind,
        title,
        phone,
        email,
        date,
    })
}

/// Strips `.srt` / `.vtt` subtitle cue numbers & timestamps into a clean transcript.
pub fn strip_subtitle_timestamps(raw: &str) -> Option<(usize, String)> {
    let mut cues = 0usize;
    let mut out = Vec::new();
    for line in raw.lines() {
        let t = line.trim();
        if t.is_empty() || t.eq_ignore_ascii_case("WEBVTT") {
            continue;
        }
        if t.contains("-->") && t.contains(':') {
            cues += 1;
            continue;
        }
        if t.bytes().all(|b| b.is_ascii_digit()) {
            continue;
        }
        out.push(t);
    }
    if cues == 0 || out.is_empty() {
        return None;
    }
    Some((cues, out.join(" ")))
}

pub(crate) fn looks_like_mermaid(raw: &str) -> bool {
    let first = raw.lines().next().unwrap_or("").trim();
    if let Some(rest) = first.strip_prefix("graph ") {
        let dir = rest.split_whitespace().next().unwrap_or("");
        return matches!(dir, "TD" | "TB" | "BT" | "RL" | "LR")
            && (raw.contains("-->") || raw.contains("---") || raw.contains("==>"));
    }
    first.starts_with("flowchart ")
        || first.starts_with("sequenceDiagram")
        || first.starts_with("classDiagram")
        || first.starts_with("erDiagram")
        || first.starts_with("stateDiagram")
}

/// Parsed IPv4 CIDR subnet breakdown (Single Source of Truth for Preview Panel & `/ip` mini-tool).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CidrInfo {
    pub network: String,
    pub broadcast: String,
    pub netmask: String,
    pub first_host: String,
    pub last_host: String,
    pub usable_hosts: u64,
}

pub(crate) fn is_valid_ipv4(s: &str) -> bool {
    s.parse::<std::net::Ipv4Addr>().is_ok()
}

pub fn parse_ipv4_cidr(raw: &str) -> Option<CidrInfo> {
    let (ip_str, prefix_str) = raw.trim().split_once('/')?;
    let prefix: u32 = prefix_str.parse().ok()?;
    if prefix > 32 {
        return None;
    }
    let ip = u32::from(ip_str.parse::<std::net::Ipv4Addr>().ok()?);
    let mask = if prefix == 0 {
        0u32
    } else {
        u32::MAX << (32 - prefix)
    };
    let net = ip & mask;
    let bcast = net | !mask;
    let (first, last, usable) = if prefix >= 31 {
        (net, bcast, if prefix == 32 { 1 } else { 2 })
    } else {
        (
            net.saturating_add(1),
            bcast.saturating_sub(1),
            (1u64 << (32 - prefix)).saturating_sub(2),
        )
    };
    let fmt = |v: u32| {
        let [a, b, c, d] = v.to_be_bytes();
        format!("{a}.{b}.{c}.{d}")
    };
    Some(CidrInfo {
        network: format!("{}/{prefix}", fmt(net)),
        broadcast: fmt(bcast),
        netmask: fmt(mask),
        first_host: fmt(first),
        last_host: fmt(last),
        usable_hosts: usable,
    })
}

/// Compact HTTP status code reference (Single Source of Truth for Preview Panel & `/http` mini-tool).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HttpStatusInfo {
    pub code: u16,
    pub category: &'static str,
    pub name: &'static str,
    pub hint: &'static str,
}

pub fn lookup_http_status(raw: &str) -> Option<HttpStatusInfo> {
    let trimmed = raw.trim();
    let code_str = trimmed
        .strip_prefix("HTTP ")
        .or_else(|| trimmed.strip_prefix("http "))
        .unwrap_or(trimmed);
    if code_str.len() != 3 || !code_str.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let code: u16 = code_str.parse().ok()?;
    let (cat, name, hint) = match code {
        200 => ("2xx", "OK", "Request succeeded"),
        201 => ("2xx", "Created", "Resource created"),
        204 => ("2xx", "No Content", "Success with empty body"),
        301 => ("3xx", "Moved Permanently", "Permanent URL redirect"),
        302 => ("3xx", "Found", "Temporary redirect"),
        304 => ("3xx", "Not Modified", "Use cached copy"),
        400 => ("4xx", "Bad Request", "Malformed syntax/payload"),
        401 => ("4xx", "Unauthorized", "Missing or invalid authentication"),
        403 => ("4xx", "Forbidden", "Authenticated but no permission"),
        404 => ("4xx", "Not Found", "Resource does not exist"),
        405 => ("4xx", "Method Not Allowed", "Wrong HTTP method"),
        409 => ("4xx", "Conflict", "State/version conflict"),
        422 => ("4xx", "Unprocessable Entity", "Validation failed"),
        429 => ("4xx", "Too Many Requests", "Rate limit exceeded"),
        500 => ("5xx", "Internal Server Error", "Unhandled server error"),
        502 => ("5xx", "Bad Gateway", "Invalid upstream response"),
        503 => ("5xx", "Service Unavailable", "Overloaded or maintenance"),
        504 => ("5xx", "Gateway Timeout", "Upstream timed out"),
        _ => return None,
    };
    Some(HttpStatusInfo {
        code,
        category: cat,
        name,
        hint,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn precedence_resolves_ambiguous_payloads_deterministically() {
        // 1. Inline SVG beats XML.
        let svg = analyze_clip(&ClassifyInput {
            container: Some(RawContainer::Text),
            text: r#"<svg viewBox="0 0 24 24"><path d="M0 0h24v24H0z"/></svg>"#,
            ..Default::default()
        });
        assert_eq!(svg.clip_type.semantic, SemanticType::InlineSvg);

        // 2. Image Data URI beats Base64.
        let data_uri = analyze_clip(&ClassifyInput {
            container: Some(RawContainer::Text),
            text: "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAAB",
            ..Default::default()
        });
        assert_eq!(data_uri.clip_type.semantic, SemanticType::ImageDataUri);

        // 3. JWT beats Base64.
        let jwt = analyze_clip(&ClassifyInput {
            container: Some(RawContainer::Text),
            text: "eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9.eyJzdWIiOiIxMjM0NTY3ODkwIn0.dozjgNryP4J3jVmNHl0w5N_XgL0n3I9PlFUP0THsR8U",
            ..Default::default()
        });
        assert_eq!(jwt.clip_type.semantic, SemanticType::JwtToken);

        // 4. Private Key PEM & otpauth:// trigger SensitiveSecret guard.
        let priv_key = analyze_clip(&ClassifyInput {
            container: Some(RawContainer::Text),
            text: "-----BEGIN RSA PRIVATE KEY-----\nMIIEpAIBAAKCAQEA\n-----END RSA PRIVATE KEY-----",
            ..Default::default()
        });
        assert_eq!(
            priv_key.clip_type.semantic,
            SemanticType::Special(SpecialState::SensitiveSecret)
        );
        let otp = analyze_clip(&ClassifyInput {
            container: Some(RawContainer::Text),
            text: "otpauth://totp/Clipvaz:user@example.com?secret=JBSWY3DPEHPK3PXP",
            ..Default::default()
        });
        assert_eq!(
            otp.clip_type.semantic,
            SemanticType::Special(SpecialState::SensitiveSecret)
        );

        // 5. .json file beats plain file.
        let json_file = analyze_clip(&ClassifyInput {
            container: Some(RawContainer::FileDrop),
            file_path: Some(r"C:\proj\package.json"),
            ..Default::default()
        });
        assert_eq!(json_file.clip_type.semantic, SemanticType::JsonData);
        assert_eq!(json_file.clip_type.tier, RenderTier::T1Native);
    }

    #[test]
    fn svg_sanitizer_blocks_script_event_external_href_and_malformed() {
        let ok = sanitize_svg_for_preview(r#"<svg viewBox="0 0 16 16"><circle r="5"/></svg>"#);
        assert!(ok.safe_to_render && !ok.malformed);

        let xss = sanitize_svg_for_preview(
            r#"<svg><script>alert(1)</script><image href="https://evil.test/x.png"/></svg>"#,
        );
        assert!(!xss.safe_to_render && !xss.malformed);
        assert!(xss.blocked_reasons.len() >= 2);

        let bad = sanitize_svg_for_preview("<svg><path d=\"M0 0\">");
        assert!(bad.malformed && !bad.safe_to_render);
    }

    #[test]
    fn special_states_magic_bytes_and_utf8_truncation() {
        let cloud = analyze_clip(&ClassifyInput {
            container: Some(RawContainer::FileDrop),
            file_path: Some(r"C:\OneDrive\big.mp4"),
            file_cloud_only: true,
            ..Default::default()
        });
        assert_eq!(
            cloud.clip_type.semantic,
            SemanticType::Special(SpecialState::CloudOnly)
        );
        assert_eq!(cloud.clip_type.tier, RenderTier::T3MetadataSafety);

        let oversized = analyze_clip(&ClassifyInput {
            container: Some(RawContainer::Text),
            text: "hello",
            byte_len: MAX_AUTO_SNIFF_BYTES + 1,
            ..Default::default()
        });
        assert_eq!(
            oversized.clip_type.semantic,
            SemanticType::Special(SpecialState::Oversized)
        );

        assert_eq!(
            sniff_magic_bytes(b"\x89PNG\r\n\x1a\n0000"),
            Some(SemanticType::FileRasterImage)
        );
        assert_eq!(sniff_magic_bytes(b"%PDF-1.7"), Some(SemanticType::FilePdf));
        assert_eq!(
            sniff_magic_bytes(b"SQLite format 3\0"),
            Some(SemanticType::FileDatabase)
        );

        // Emoji ZWJ & CJK safe truncation never panics.
        let emoji = "👨‍👩‍👧‍👦🚀日本語テスト";
        let cut = crate::truncate_ellipsis_after(emoji, 4);
        assert!(cut.ends_with('…'));
    }

    #[test]
    fn semantic_micro_parsers_wifi_stacktrace_unicode_vcard_subtitle() {
        let wifi = parse_wifi_payload("WIFI:S:OfficeNet;T:WPA;P:secret123;;").expect("wifi");
        assert_eq!(wifi.ssid, "OfficeNet");
        assert_eq!(wifi.security, "WPA");

        let trace = "thread 'main' panicked\n  at src/popup.rs:412:17\n  at src/main.rs:20:5";
        let st = parse_stack_trace_top_frame(trace).expect("stack trace");
        assert_eq!(st.top_frame, "src/popup.rs:412");

        let uni = inspect_unicode_glyph("🚀").expect("emoji");
        assert_eq!(uni.codepoint, "U+1F680");
        assert_eq!(uni.html_entity, "&#x1F680;");

        let vc = parse_vcard_or_ical("BEGIN:VCARD\nFN:Budi Santoso\nTEL:08123456789\nEND:VCARD")
            .expect("vcard");
        assert_eq!(vc.title, "Budi Santoso");
        assert_eq!(vc.phone.as_deref(), Some("08123456789"));

        let srt = "1\n00:00:01,000 --> 00:00:03,000\nHello world\n\n2\n00:00:04,000 --> 00:00:06,000\nSecond line";
        let (cues, clean) = strip_subtitle_timestamps(srt).expect("srt");
        assert_eq!(cues, 2);
        assert_eq!(clean, "Hello world Second line");
    }

    #[test]
    fn analyze_clip_is_single_source_for_badge_and_flags() {
        let cases = [
            ("#3b82f6", true, false, false, false),
            ("rgb(59, 130, 246)", true, false, false, false),
            ("hsl(217, 91%, 60%)", true, false, false, false),
            ("oklch(0.62 0.19 259)", true, false, false, false),
            ("a,b,c\n1,2,3\n4,5,6", false, true, false, false),
            ("col1\tcol2\n1\t2", false, true, false, false),
            ("Rp 1.500.000", false, false, true, false),
            ("145000 * 1.11", false, false, true, false),
            ("0812-3456-7890", false, false, false, true),
            ("+1 (415) 555-0199", false, false, false, true),
            ("dev@clipvaz.app", false, false, false, true),
        ];
        for (txt, is_color, is_table, is_num, is_contact) in cases {
            let a = analyze_clip(&ClassifyInput {
                container: Some(RawContainer::Text),
                text: txt,
                byte_len: txt.len() as u64,
                ..Default::default()
            });
            assert_eq!(a.is_color, is_color, "color mismatch for {txt}");
            assert_eq!(a.is_table, is_table, "table mismatch for {txt}");
            assert_eq!(a.is_number_or_finance, is_num, "number mismatch for {txt}");
            assert_eq!(a.is_contact, is_contact, "contact mismatch for {txt}");
        }

        // Timestamps, negative ints, subtraction math, commented code, and prose must not be hijacked.
        let classify = |txt: &str| {
            analyze_clip(&ClassifyInput {
                container: Some(RawContainer::Text),
                text: txt,
                byte_len: txt.len() as u64,
                ..Default::default()
            })
            .clip_type
            .semantic
        };
        assert_eq!(classify("1735689600"), SemanticType::TimestampValue);
        assert_eq!(classify("1735689600000"), SemanticType::TimestampValue);
        assert_eq!(classify("100000 - 50000"), SemanticType::FinanceOrMath);
        assert_ne!(classify("-1234567890"), SemanticType::PhoneNumber);
        assert_eq!(classify("use <p> tags"), SemanticType::PlainText);
        assert_eq!(classify("graph of signups"), SemanticType::PlainText);
        assert_eq!(classify("graph TD\nA --> B"), SemanticType::DiagramMermaid);
        assert_ne!(
            classify("# setup\necho ok\nexport FOO=1"),
            SemanticType::Markdown
        );
        assert_eq!(classify("# Title\n- item"), SemanticType::Markdown);
        assert_eq!(classify("<div><h1>Hi</h1></div>"), SemanticType::HtmlMarkup);
        assert_eq!(
            classify("<?xml version=\"1.0\"?><root><a/></root>"),
            SemanticType::XmlData
        );
    }

    #[test]
    fn cross_module_parity_between_analysis_preview_and_menu() {
        use crate::context_menu::{
            MenuActionId, MenuClipContext, MenuEntryKind, MenuSettingsContext, MenuTargetContext,
            resolve_context_menu,
        };
        use crate::rich_preview::{RichPreviewKind, build_rich_preview};

        let samples: &[(&str, bool, Option<RichPreviewKind>, Option<MenuActionId>)] = &[
            (
                "#3b82f6",
                false,
                Some(RichPreviewKind::Color),
                Some(MenuActionId::HexToRgb),
            ),
            (
                r#"{"a":1}"#,
                false,
                Some(RichPreviewKind::Json),
                Some(MenuActionId::FormatJsonPretty),
            ),
            (
                "https://clipvaz.app/docs?utm_source=x",
                false,
                Some(RichPreviewKind::Url),
                Some(MenuActionId::StripUrlTracking),
            ),
            ("1735689600", false, Some(RichPreviewKind::Timestamp), None),
            ("100000 - 50000", false, Some(RichPreviewKind::Math), None),
            (
                "-----BEGIN PRIVATE KEY-----\nMIIE\n-----END PRIVATE KEY-----",
                true,
                None,
                None,
            ),
        ];

        for &(text, must_be_sensitive, expect_preview, expect_menu_action) in samples {
            let analysis = analyze_clip(&ClassifyInput {
                container: Some(RawContainer::Text),
                text,
                byte_len: text.len() as u64,
                is_sensitive: false,
                ..Default::default()
            });
            if must_be_sensitive {
                assert_eq!(
                    analysis.clip_type.semantic,
                    SemanticType::Special(SpecialState::SensitiveSecret),
                    "sensitive guard failed for {text}"
                );
                continue;
            }
            if let Some(kind) = expect_preview {
                let doc = build_rich_preview(text, None, false)
                    .unwrap_or_else(|| panic!("expected rich preview for {text}"));
                assert_eq!(doc.kind, kind, "rich preview mismatch for {text}");
            }
            if let Some(want) = expect_menu_action {
                let sections = resolve_context_menu(
                    &MenuClipContext {
                        kind: crate::ClipKind::Text,
                        text,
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
                    },
                    MenuTargetContext::default(),
                    MenuSettingsContext::default(),
                );
                let found = sections
                    .iter()
                    .flat_map(|s| s.entries.iter())
                    .any(|e| match &e.kind {
                        MenuEntryKind::Action(id) => *id == want,
                        MenuEntryKind::Submenu(ch) => ch
                            .iter()
                            .any(|c| matches!(c.kind, MenuEntryKind::Action(id) if id == want)),
                    });
                assert!(found, "expected menu action {want:?} for {text}");
            }
        }
    }

    #[test]
    fn semantic_hint_round_trips_truncated_json_svg_code_and_oversized() {
        let items = vec!["\"abcdefghij\""; 20].join(",");
        let long_json = format!("{{\"items\":[{items}],\"ok\":true}}");
        assert!(long_json.len() > 200);
        let hint =
            encode_semantic_hint(&long_json, crate::ClipKind::Text, false).expect("json hint");
        let decoded = decode_semantic_hint(&hint).expect("decode json hint");
        assert_eq!(decoded.badge, "JSON");
        assert!(!decoded.is_table && decoded.code_lang.is_none());

        let long_svg = format!(
            "<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 100 100\">{}</svg>",
            "<rect x=\"1\" y=\"1\" width=\"2\" height=\"2\" fill=\"#fff\"/>".repeat(6)
        );
        let svg_hint =
            encode_semantic_hint(&long_svg, crate::ClipKind::Text, false).expect("svg hint");
        let svg_dec = decode_semantic_hint(&svg_hint).expect("decode svg hint");
        assert_eq!(svg_dec.badge, "SVG Vector");

        let rust_code = "pub fn add(a: i32, b: i32) -> i32 { a + b }";
        let rs_hint =
            encode_semantic_hint(rust_code, crate::ClipKind::Text, false).expect("rust hint");
        let rs_dec = decode_semantic_hint(&rs_hint).expect("decode rust hint");
        assert_eq!(rs_dec.badge, "Rust");
        assert_eq!(rs_dec.code_lang, Some(CodeLang::Rust));

        let big = "a".repeat((MAX_AUTO_SNIFF_BYTES as usize) + 16);
        let big_hint =
            encode_semantic_hint(&big, crate::ClipKind::Text, false).expect("oversized hint");
        let big_dec = decode_semantic_hint(&big_hint).expect("decode oversized hint");
        assert_eq!(big_dec.badge, "Oversized");
        assert!(big_dec.is_oversized);

        assert_eq!(
            encode_semantic_hint(&long_json, crate::ClipKind::Text, true),
            None
        );
        assert_eq!(
            encode_semantic_hint(
                "-----BEGIN RSA PRIVATE KEY-----\nabc\n-----END RSA PRIVATE KEY-----",
                crate::ClipKind::Text,
                false
            ),
            None
        );
        assert_eq!(
            encode_semantic_hint("file.png", crate::ClipKind::Image, false),
            None
        );
        assert_eq!(decode_semantic_hint("bad"), None);
        assert_eq!(decode_semantic_hint("z|JSON"), None);
        assert_eq!(decode_semantic_hint("|NotABadge"), None);
        assert_eq!(decode_semantic_hint(&format!("|{}", "x".repeat(48))), None);
    }
}

/// Compact daemon-computed semantic hint stored on non-sensitive text rows so list
/// badges and category filters remain accurate even when `preview` is truncated to 160 chars.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SemanticHint {
    pub badge: &'static str,
    pub smart_kind: Option<SmartKind>,
    pub code_lang: Option<CodeLang>,
    pub is_table: bool,
    pub is_color: bool,
    pub is_number_or_finance: bool,
    pub is_contact: bool,
    pub is_oversized: bool,
}

const MAX_SEMANTIC_HINT_BYTES: usize = 40;

fn static_badge_from_hint(
    raw: &str,
    has_code_flag: bool,
) -> Option<(&'static str, Option<CodeLang>)> {
    let code = |lang: CodeLang| has_code_flag.then_some(lang);
    let out = match raw {
        "Batch" => ("Batch", None),
        "Sensitive" => ("Sensitive", None),
        "Missing File" => ("Missing File", None),
        "Cloud-Only" => ("Cloud-Only", None),
        "Network File" => ("Network File", None),
        "Encrypted" => ("Encrypted", None),
        "Oversized" => ("Oversized", None),
        "Image" => ("Image", None),
        "Image Data URI" => ("Image Data URI", None),
        "SVG Vector" => ("SVG Vector", None),
        "Color" => ("Color", None),
        "CSS Visual" => ("CSS Visual", None),
        "JWT" => ("JWT", None),
        "X.509 PEM" => ("X.509 PEM", None),
        "Wi-Fi QR" => ("Wi-Fi QR", None),
        "Contact/Event" => ("Contact/Event", None),
        "cURL" => ("cURL", None),
        "URL" => ("URL", None),
        "TSV Table" => ("TSV Table", None),
        "CSV Table" => ("CSV Table", None),
        "Table" => ("Table", None),
        "CSV" => ("CSV", None),
        "JSON" => ("JSON", code(CodeLang::Json)),
        ".env Config" => (".env Config", None),
        "XML" => ("XML", None),
        "Cron" => ("Cron", None),
        "Stack Trace" => ("Stack Trace", None),
        "Git Diff" => ("Git Diff", None),
        "Diff" => ("Diff", None),
        "Subtitle" => ("Subtitle", None),
        "Aspect Ratio" => ("Aspect Ratio", None),
        "Timestamp" => ("Timestamp", None),
        "Finance/Math" => ("Finance/Math", None),
        "Math" => ("Math", None),
        "Numbers" => ("Numbers", None),
        "Phone" => ("Phone", None),
        "UUID/ULID" => ("UUID/ULID", None),
        "Email" => ("Email", None),
        "Base64" => ("Base64", None),
        "File Path" => ("File Path", None),
        "Unicode" => ("Unicode", None),
        "Mermaid" => ("Mermaid", None),
        "HTML Text" => ("HTML Text", None),
        "Markdown Text" => ("Markdown Text", None),
        "Rich Text" => ("Rich Text", None),
        "Plain Text" => ("Plain Text", None),
        "TypeScript" => ("TypeScript", Some(CodeLang::TypeScript)),
        "JavaScript" => ("JavaScript", Some(CodeLang::JavaScript)),
        "Rust" => ("Rust", Some(CodeLang::Rust)),
        "Python" => ("Python", Some(CodeLang::Python)),
        "SQL" => ("SQL", Some(CodeLang::Sql)),
        "HTML" => ("HTML", Some(CodeLang::Html)),
        "CSS" => ("CSS", Some(CodeLang::Css)),
        "Go" => ("Go", Some(CodeLang::Go)),
        "Shell" => ("Shell", Some(CodeLang::Shell)),
        "C#" => ("C#", Some(CodeLang::CSharp)),
        "C++" => ("C++", Some(CodeLang::Cpp)),
        "Number" => ("Number", None),
        "Temperature" => ("Temperature", None),
        "Mass" => ("Mass", None),
        "Length" => ("Length", None),
        "Area" => ("Area", None),
        "Volume" => ("Volume", None),
        "2D Size" => ("2D Size", None),
        "3D Size" => ("3D Size", None),
        "CSS / Print" => ("CSS / Print", None),
        "Storage" => ("Storage", None),
        "Bandwidth" => ("Bandwidth", None),
        "Duration" => ("Duration", None),
        "Frame Rate" => ("Frame Rate", None),
        "Speed" => ("Speed", None),
        "Angle" => ("Angle", None),
        "Energy" => ("Energy", None),
        "Power" => ("Power", None),
        "Pressure" => ("Pressure", None),
        "GPS" => ("GPS", None),
        _ => return None,
    };
    Some(out)
}

/// Encodes a zero-payload `<flags>|<badge>` semantic hint from the full clip body.
/// Returns `None` for sensitive items, non-text kinds, or empty text.
pub fn encode_semantic_hint(
    text: &str,
    kind: crate::ClipKind,
    is_sensitive: bool,
) -> Option<String> {
    if is_sensitive
        || !matches!(
            kind,
            crate::ClipKind::Text | crate::ClipKind::RichText | crate::ClipKind::Table
        )
        || text.trim().is_empty()
    {
        return None;
    }
    let container = match kind {
        crate::ClipKind::RichText => RawContainer::RichHtml,
        _ => RawContainer::Text,
    };
    let analysis = analyze_clip(&ClassifyInput {
        container: Some(container),
        text,
        byte_len: text.len() as u64,
        is_sensitive: false,
        ..Default::default()
    });
    if analysis.clip_type.semantic == SemanticType::Special(SpecialState::SensitiveSecret) {
        return None;
    }
    let badge = if kind == crate::ClipKind::Table {
        "Table"
    } else {
        crate::rich_preview::badge_from_analysis(text, &analysis)
    };
    let is_oversized =
        analysis.clip_type.semantic == SemanticType::Special(SpecialState::Oversized);
    let mut flags = String::with_capacity(7);
    if analysis.code_lang.is_some() {
        flags.push('c');
    }
    if analysis.is_color {
        flags.push('k');
    }
    if analysis.is_number_or_finance {
        flags.push('n');
    }
    if is_oversized {
        flags.push('o');
    }
    if analysis.is_contact {
        flags.push('p');
    }
    if analysis.is_table || kind == crate::ClipKind::Table {
        flags.push('t');
    }
    if analysis.smart_kind == Some(SmartKind::Url) {
        flags.push('u');
    }
    let encoded = format!("{flags}|{badge}");
    if encoded.len() > MAX_SEMANTIC_HINT_BYTES {
        return None;
    }
    static_badge_from_hint(badge, analysis.code_lang.is_some())?;
    Some(encoded)
}

/// Strictly decodes an allowlisted `<flags>|<badge>` hint. Rejects unknown/oversized values.
pub fn decode_semantic_hint(raw: &str) -> Option<SemanticHint> {
    if raw.is_empty() || raw.len() > MAX_SEMANTIC_HINT_BYTES {
        return None;
    }
    let (flags, badge_raw) = raw.split_once('|')?;
    let mut has_code = false;
    let mut is_color = false;
    let mut is_number_or_finance = false;
    let mut is_oversized = false;
    let mut is_contact = false;
    let mut is_table = false;
    let mut is_url = false;
    for b in flags.bytes() {
        match b {
            b'c' => has_code = true,
            b'k' => is_color = true,
            b'n' => is_number_or_finance = true,
            b'o' => is_oversized = true,
            b'p' => is_contact = true,
            b't' => is_table = true,
            b'u' => is_url = true,
            _ => return None,
        }
    }
    let (badge, code_lang) = static_badge_from_hint(badge_raw, has_code)?;
    Some(SemanticHint {
        badge,
        smart_kind: is_url.then_some(SmartKind::Url),
        code_lang: if has_code { code_lang } else { None },
        is_table,
        is_color,
        is_number_or_finance,
        is_contact,
        is_oversized,
    })
}

/// Overlays a validated daemon `SemanticHint` onto a preview-derived `ResolvedClipAnalysis`.
pub fn apply_semantic_hint(analysis: &mut ResolvedClipAnalysis, hint: &SemanticHint) {
    analysis.clip_type.badge = hint.badge;
    if hint.is_oversized {
        analysis.clip_type.category = SemanticCategory::SpecialDefensive;
        analysis.clip_type.semantic = SemanticType::Special(SpecialState::Oversized);
        analysis.clip_type.tier = RenderTier::T3MetadataSafety;
    }
    analysis.smart_kind = hint.smart_kind;
    analysis.code_lang = hint.code_lang;
    analysis.is_table = hint.is_table;
    analysis.is_color = hint.is_color;
    analysis.is_number_or_finance = hint.is_number_or_finance;
    analysis.is_contact = hint.is_contact;
}
