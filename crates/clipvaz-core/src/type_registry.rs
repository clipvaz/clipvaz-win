//! Unified Data Type Registry, 7-Stage Strict Precedence Resolver, 16-Byte Magic-Byte Sniffer,
//! SVG Sanitizer, and Semantic Micro-Parsers (`Single Source of Truth`).
//!
//! Pure Rust with zero Win32, UI, SQLite, or network dependencies.

use crate::code_highlight::{CodeLang, detect_code_language};
use crate::context_tools::{
    detect_aspect_ratio, detect_css_box_shadow, is_curl_command, is_text_file_path,
    iso_to_unix_secs, parse_css_gradient_stops, ulid_to_iso_utc,
};
use crate::file_list::{FilePreviewCategory, classify_file_path, is_unc_network_path};
use crate::finance_tools::{is_financial_number, quick_sum_dirty_text};
use crate::mini_tools::looks_like_env_file;
use crate::rich_preview::{csv_dimensions, evaluate_math_preview};
use crate::rich_table::{detect_tsv_table, is_valid_svg};
use crate::role_tools::{extract_and_normalize_phones_wa, parse_any_color_rgb};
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

/// Executes the strict 7-stage precedence chain to classify any clip deterministically.
pub fn classify_clip(input: &ClassifyInput<'_>) -> ResolvedClipType {
    let trimmed = input.text.trim();

    if input.container == Some(RawContainer::MultiSelect) {
        return ResolvedClipType {
            category: SemanticCategory::SpecialDefensive,
            semantic: SemanticType::MultiSelectBatch,
            tier: RenderTier::T1Native,
            badge: "Batch",
        };
    }

    // Stage 1: Sensitive / Secret Guard (highest priority — beats Hex, URL, Base64, PEM, etc.).
    let is_private_pem = parse_pem_block(trimmed).is_some_and(|p| p.is_private_key);
    let is_otpauth = trimmed.to_ascii_lowercase().starts_with("otpauth://");
    let non_jwt_secret =
        detect_sensitive(trimmed).is_some_and(|k| k != crate::sensitive::SensitiveKind::JwtToken);
    if input.is_sensitive || is_private_pem || is_otpauth || non_jwt_secret {
        return ResolvedClipType {
            category: SemanticCategory::SpecialDefensive,
            semantic: SemanticType::Special(SpecialState::SensitiveSecret),
            tier: RenderTier::T3MetadataSafety,
            badge: "Sensitive",
        };
    }

    // Stage 2: Special File States (Missing > CloudOnly > UNC > Encrypted > Oversized).
    if input.file_missing {
        return ResolvedClipType {
            category: SemanticCategory::SpecialDefensive,
            semantic: SemanticType::Special(SpecialState::MissingFile),
            tier: RenderTier::T3MetadataSafety,
            badge: "Missing File",
        };
    }
    if input.file_cloud_only {
        return ResolvedClipType {
            category: SemanticCategory::SpecialDefensive,
            semantic: SemanticType::Special(SpecialState::CloudOnly),
            tier: RenderTier::T3MetadataSafety,
            badge: "Cloud-Only",
        };
    }
    if let Some(fp) = input.file_path
        && is_unc_network_path(fp)
    {
        return ResolvedClipType {
            category: SemanticCategory::SpecialDefensive,
            semantic: SemanticType::Special(SpecialState::UncNetwork),
            tier: RenderTier::T3MetadataSafety,
            badge: "Network File",
        };
    }
    if input.file_encrypted {
        return ResolvedClipType {
            category: SemanticCategory::SpecialDefensive,
            semantic: SemanticType::Special(SpecialState::Encrypted),
            tier: RenderTier::T3MetadataSafety,
            badge: "Encrypted",
        };
    }
    if input.byte_len > MAX_AUTO_SNIFF_BYTES
        && matches!(
            input.container,
            Some(RawContainer::Text | RawContainer::RichHtml)
        )
    {
        return ResolvedClipType {
            category: SemanticCategory::SpecialDefensive,
            semantic: SemanticType::Special(SpecialState::Oversized),
            tier: RenderTier::T3MetadataSafety,
            badge: "Oversized",
        };
    }

    // Stage 3: FileDrop (Magic Bytes + Extension) or BitmapImage.
    if input.container == Some(RawContainer::BitmapImage) {
        return ResolvedClipType {
            category: SemanticCategory::FileMedia,
            semantic: SemanticType::FileRasterImage,
            tier: RenderTier::T1Native,
            badge: "Image",
        };
    }
    if input.container == Some(RawContainer::FileDrop) || input.file_path.is_some() {
        return classify_file_drop(input.file_path.unwrap_or(trimmed), input.magic_header);
    }

    // Stage 4: Exact Visual / Structured Payload.
    if parse_image_data_uri(trimmed).is_some() {
        return ResolvedClipType {
            category: SemanticCategory::VisualColorVector,
            semantic: SemanticType::ImageDataUri,
            tier: RenderTier::T1Native,
            badge: "Image Data URI",
        };
    }
    if is_valid_svg(trimmed) {
        return ResolvedClipType {
            category: SemanticCategory::VisualColorVector,
            semantic: SemanticType::InlineSvg,
            tier: RenderTier::T1Native,
            badge: "SVG Vector",
        };
    }
    if parse_any_color_rgb(trimmed).is_some() {
        return ResolvedClipType {
            category: SemanticCategory::VisualColorVector,
            semantic: SemanticType::ColorValue,
            tier: RenderTier::T1Native,
            badge: "Color",
        };
    }
    if parse_css_gradient_stops(trimmed).is_some() || detect_css_box_shadow(trimmed).is_some() {
        return ResolvedClipType {
            category: SemanticCategory::VisualColorVector,
            semantic: SemanticType::CssVisual,
            tier: RenderTier::T1Native,
            badge: "CSS Visual",
        };
    }
    if detect_smart_kind(trimmed) == Some(SmartKind::Jwt) {
        return ResolvedClipType {
            category: SemanticCategory::SemanticMicro,
            semantic: SemanticType::JwtToken,
            tier: RenderTier::T1Native,
            badge: "JWT",
        };
    }
    if parse_pem_block(trimmed).is_some() {
        return ResolvedClipType {
            category: SemanticCategory::SemanticMicro,
            semantic: SemanticType::PemCertificate,
            tier: RenderTier::T1Native,
            badge: "X.509 PEM",
        };
    }
    if parse_wifi_payload(trimmed).is_some() {
        return ResolvedClipType {
            category: SemanticCategory::SemanticMicro,
            semantic: SemanticType::WifiPayload,
            tier: RenderTier::T1Native,
            badge: "Wi-Fi QR",
        };
    }
    if parse_vcard_or_ical(trimmed).is_some() {
        return ResolvedClipType {
            category: SemanticCategory::SemanticMicro,
            semantic: SemanticType::VCardOrIcal,
            tier: RenderTier::T1Native,
            badge: "Contact/Event",
        };
    }
    if is_curl_command(trimmed) {
        return ResolvedClipType {
            category: SemanticCategory::SemanticMicro,
            semantic: SemanticType::CurlCommand,
            tier: RenderTier::T1Native,
            badge: "cURL",
        };
    }
    if detect_smart_kind(trimmed) == Some(SmartKind::Url) {
        return ResolvedClipType {
            category: SemanticCategory::SemanticMicro,
            semantic: SemanticType::UrlLink,
            tier: RenderTier::T1Native,
            badge: "URL",
        };
    }
    if detect_tsv_table(trimmed).is_some() {
        return ResolvedClipType {
            category: SemanticCategory::TabularStructured,
            semantic: SemanticType::TsvTable,
            tier: RenderTier::T1Native,
            badge: "TSV Table",
        };
    }
    if csv_dimensions(trimmed).is_some() {
        return ResolvedClipType {
            category: SemanticCategory::TabularStructured,
            semantic: SemanticType::CsvTable,
            tier: RenderTier::T1Native,
            badge: "CSV Table",
        };
    }
    if detect_smart_kind(trimmed) == Some(SmartKind::Json) {
        return ResolvedClipType {
            category: SemanticCategory::TabularStructured,
            semantic: SemanticType::JsonData,
            tier: RenderTier::T1Native,
            badge: "JSON",
        };
    }
    if looks_like_env_file(trimmed) {
        return ResolvedClipType {
            category: SemanticCategory::TabularStructured,
            semantic: SemanticType::EnvConfig,
            tier: RenderTier::T1Native,
            badge: ".env Config",
        };
    }
    if trimmed.starts_with("<?xml")
        || (trimmed.starts_with('<')
            && trimmed.ends_with('>')
            && trimmed.contains("</")
            && !trimmed.to_ascii_lowercase().contains("<html"))
    {
        return ResolvedClipType {
            category: SemanticCategory::TabularStructured,
            semantic: SemanticType::XmlData,
            tier: RenderTier::T1Native,
            badge: "XML",
        };
    }

    // Stage 5: Semantic Micro-Parsers.
    if parse_stack_trace_top_frame(trimmed).is_some() {
        return ResolvedClipType {
            category: SemanticCategory::SemanticMicro,
            semantic: SemanticType::StackTrace,
            tier: RenderTier::T1Native,
            badge: "Stack Trace",
        };
    }
    if trimmed
        .lines()
        .any(|l| l.starts_with("@@ ") && l.contains(" @@"))
    {
        return ResolvedClipType {
            category: SemanticCategory::TextMarkup,
            semantic: SemanticType::GitDiff,
            tier: RenderTier::T1Native,
            badge: "Git Diff",
        };
    }
    if strip_subtitle_timestamps(trimmed).is_some() {
        return ResolvedClipType {
            category: SemanticCategory::SemanticMicro,
            semantic: SemanticType::SubtitleText,
            tier: RenderTier::T1Native,
            badge: "Subtitle",
        };
    }
    if detect_aspect_ratio(trimmed).is_some() {
        return ResolvedClipType {
            category: SemanticCategory::SemanticMicro,
            semantic: SemanticType::AspectRatio,
            tier: RenderTier::T1Native,
            badge: "Aspect Ratio",
        };
    }
    if !trimmed.contains('\n')
        && trimmed.len() <= 24
        && extract_and_normalize_phones_wa(trimmed).is_ok()
    {
        return ResolvedClipType {
            category: SemanticCategory::SemanticMicro,
            semantic: SemanticType::PhoneNumber,
            tier: RenderTier::T1Native,
            badge: "Phone",
        };
    }
    if evaluate_math_preview(trimmed).is_some()
        || is_financial_number(trimmed)
        || quick_sum_dirty_text(trimmed).is_some()
    {
        return ResolvedClipType {
            category: SemanticCategory::SemanticMicro,
            semantic: SemanticType::FinanceOrMath,
            tier: RenderTier::T1Native,
            badge: "Finance/Math",
        };
    }
    if let Some(unit_b) = crate::unit_engine::resolve_standalone_conversion(
        trimmed,
        crate::unit_engine::UnitContext::default(),
    ) {
        return ResolvedClipType {
            category: SemanticCategory::SemanticMicro,
            semantic: SemanticType::FinanceOrMath,
            tier: RenderTier::T1Native,
            badge: unit_b.badge,
        };
    }
    if iso_to_unix_secs(trimmed).is_some() {
        return ResolvedClipType {
            category: SemanticCategory::SemanticMicro,
            semantic: SemanticType::TimestampValue,
            tier: RenderTier::T1Native,
            badge: "Timestamp",
        };
    }
    if ulid_to_iso_utc(trimmed).is_some() || detect_smart_kind(trimmed) == Some(SmartKind::Uuid) {
        return ResolvedClipType {
            category: SemanticCategory::SemanticMicro,
            semantic: SemanticType::UuidOrUlid,
            tier: RenderTier::T1Native,
            badge: "UUID/ULID",
        };
    }
    if detect_smart_kind(trimmed) == Some(SmartKind::Email) {
        return ResolvedClipType {
            category: SemanticCategory::SemanticMicro,
            semantic: SemanticType::EmailAddress,
            tier: RenderTier::T1Native,
            badge: "Email",
        };
    }
    if !trimmed.contains('\n')
        && trimmed.len() <= 24
        && extract_and_normalize_phones_wa(trimmed).is_ok()
    {
        return ResolvedClipType {
            category: SemanticCategory::SemanticMicro,
            semantic: SemanticType::PhoneNumber,
            tier: RenderTier::T1Native,
            badge: "Phone",
        };
    }
    if detect_smart_kind(trimmed) == Some(SmartKind::Base64) {
        return ResolvedClipType {
            category: SemanticCategory::SemanticMicro,
            semantic: SemanticType::Base64Encoded,
            tier: RenderTier::T1Native,
            badge: "Base64",
        };
    }
    if is_text_file_path(trimmed) {
        return ResolvedClipType {
            category: SemanticCategory::SemanticMicro,
            semantic: SemanticType::FilePathText,
            tier: RenderTier::T1Native,
            badge: "File Path",
        };
    }
    if inspect_unicode_glyph(trimmed).is_some() {
        return ResolvedClipType {
            category: SemanticCategory::SemanticMicro,
            semantic: SemanticType::UnicodeGlyph,
            tier: RenderTier::T1Native,
            badge: "Unicode",
        };
    }

    // Stage 6: Code / Markdown / Diagram / Markup.
    if looks_like_mermaid(trimmed) {
        return ResolvedClipType {
            category: SemanticCategory::TextMarkup,
            semantic: SemanticType::DiagramMermaid,
            tier: RenderTier::T1Native,
            badge: "Mermaid",
        };
    }
    if let Some(lang) = detect_code_language(trimmed, None) {
        return ResolvedClipType {
            category: SemanticCategory::CodeDevConfig,
            semantic: SemanticType::CodeSnippet(lang),
            tier: RenderTier::T1Native,
            badge: lang.display_name(),
        };
    }
    if trimmed.contains("```") || trimmed.starts_with("# ") || trimmed.starts_with("## ") {
        return ResolvedClipType {
            category: SemanticCategory::TextMarkup,
            semantic: SemanticType::Markdown,
            tier: RenderTier::T1Native,
            badge: "Markdown",
        };
    }

    // Stage 7: Plain Text fallback.
    ResolvedClipType {
        category: SemanticCategory::TextMarkup,
        semantic: SemanticType::PlainText,
        tier: RenderTier::T1Native,
        badge: "Plain Text",
    }
}

fn classify_file_drop(path: &str, magic_header: Option<&[u8]>) -> ResolvedClipType {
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

fn looks_like_mermaid(raw: &str) -> bool {
    let first = raw.lines().next().unwrap_or("").trim();
    first.starts_with("flowchart ")
        || first.starts_with("graph ")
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

/// UTF-8 char-boundary safe truncation (never panics on emoji ZWJ, CJK, or RTL text).
pub fn truncate_utf8_safe(s: &str, max_chars: usize) -> String {
    let mut iter = s.char_indices();
    if let Some((byte_idx, _)) = iter.nth(max_chars) {
        let mut out = s[..byte_idx].to_owned();
        out.push('…');
        out
    } else {
        s.to_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn precedence_resolves_ambiguous_payloads_deterministically() {
        // 1. Inline SVG beats XML.
        let svg = classify_clip(&ClassifyInput {
            container: Some(RawContainer::Text),
            text: r#"<svg viewBox="0 0 24 24"><path d="M0 0h24v24H0z"/></svg>"#,
            ..Default::default()
        });
        assert_eq!(svg.semantic, SemanticType::InlineSvg);

        // 2. Image Data URI beats Base64.
        let data_uri = classify_clip(&ClassifyInput {
            container: Some(RawContainer::Text),
            text: "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAAB",
            ..Default::default()
        });
        assert_eq!(data_uri.semantic, SemanticType::ImageDataUri);

        // 3. JWT beats Base64.
        let jwt = classify_clip(&ClassifyInput {
            container: Some(RawContainer::Text),
            text: "eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9.eyJzdWIiOiIxMjM0NTY3ODkwIn0.dozjgNryP4J3jVmNHl0w5N_XgL0n3I9PlFUP0THsR8U",
            ..Default::default()
        });
        assert_eq!(jwt.semantic, SemanticType::JwtToken);

        // 4. Private Key PEM & otpauth:// trigger SensitiveSecret guard.
        let priv_key = classify_clip(&ClassifyInput {
            container: Some(RawContainer::Text),
            text: "-----BEGIN RSA PRIVATE KEY-----\nMIIEpAIBAAKCAQEA\n-----END RSA PRIVATE KEY-----",
            ..Default::default()
        });
        assert_eq!(
            priv_key.semantic,
            SemanticType::Special(SpecialState::SensitiveSecret)
        );
        let otp = classify_clip(&ClassifyInput {
            container: Some(RawContainer::Text),
            text: "otpauth://totp/Clipvaz:user@example.com?secret=JBSWY3DPEHPK3PXP",
            ..Default::default()
        });
        assert_eq!(
            otp.semantic,
            SemanticType::Special(SpecialState::SensitiveSecret)
        );

        // 5. .json file beats plain file.
        let json_file = classify_clip(&ClassifyInput {
            container: Some(RawContainer::FileDrop),
            file_path: Some(r"C:\proj\package.json"),
            ..Default::default()
        });
        assert_eq!(json_file.semantic, SemanticType::JsonData);
        assert_eq!(json_file.tier, RenderTier::T1Native);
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
        let cloud = classify_clip(&ClassifyInput {
            container: Some(RawContainer::FileDrop),
            file_path: Some(r"C:\OneDrive\big.mp4"),
            file_cloud_only: true,
            ..Default::default()
        });
        assert_eq!(
            cloud.semantic,
            SemanticType::Special(SpecialState::CloudOnly)
        );
        assert_eq!(cloud.tier, RenderTier::T3MetadataSafety);

        let oversized = classify_clip(&ClassifyInput {
            container: Some(RawContainer::Text),
            text: "hello",
            byte_len: MAX_AUTO_SNIFF_BYTES + 1,
            ..Default::default()
        });
        assert_eq!(
            oversized.semantic,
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
        let cut = truncate_utf8_safe(emoji, 4);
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
}
