//! Pure, deterministic Smart Context-Aware Menu resolver (`clipvaz-core`).
//! Enforces:
//! - Zero irrelevant items (never disable/gray out — omit completely).
//! - Compact top-level budget (≤ 6–8 rows; secondary transforms grouped into submenus).
//! - No double or trailing dividers (empty sections are stripped automatically).
//! - Full separation of concerns: `clipvaz-ui` is a pure renderer of `Vec<MenuSection>`.

use crate::code_highlight::detect_code_language;
use crate::dev_tools::detect_base64_image_ext;
use crate::mini_tools::looks_like_env_file;
use crate::smart_content::{SmartKind, detect_smart_kind};

use crate::ClipKind;

/// Complete immutable context for resolving a clip's context menu.
#[derive(Debug, Clone)]
pub struct MenuClipContext<'a> {
    pub kind: ClipKind,
    pub text: &'a str,
    pub is_sensitive: bool,
    pub is_pinned: bool,
    pub in_queue: bool,
    pub in_session_view: bool,
    pub is_global: bool,
    pub is_image_file: bool,
    pub is_pdf_file: bool,
    pub file_exists: bool,
    pub has_source_ref: bool,
    pub source_app: Option<&'a str>,
    pub shift_insert_enabled: bool,
    pub ocr_available: bool,
    pub qr_available: bool,
}

/// Foreground target window context.
#[derive(Debug, Clone, Copy, Default)]
pub struct MenuTargetContext {
    pub is_terminal: bool,
}

/// Relevant user settings for menu visibility.
#[derive(Debug, Clone, Copy)]
pub struct MenuSettingsContext {
    pub translate_enabled: bool,
    pub ai_enabled: bool,
    pub default_resize_max_dim: u32,
    pub finance_region: crate::finance_tools::FinanceRegion,
    pub workspace_count: usize,
}

impl Default for MenuSettingsContext {
    fn default() -> Self {
        Self {
            translate_enabled: true,
            ai_enabled: false,
            default_resize_max_dim: crate::image_dib::DEFAULT_IMAGE_RESIZE_MAX_DIM,
            finance_region: crate::finance_tools::FinanceRegion::default(),
            workspace_count: 1,
        }
    }
}

/// Semantic action ID mapped by `clipvaz-ui` to Win32 menu command IDs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MenuActionId {
    Paste,
    SafePasteOneLine,
    PastePlainText,
    PastePathsAsText,
    ToggleQueue,
    PasteAsFile,
    TranslateDefault,
    TranslateToSubmenu,
    ScanQr,
    ShowQr,
    ExtractOcr,
    ResizeImage50,
    ResizeImageMaxDim(u32),
    CompressImageWebp,
    ImageToBase64,
    Base64ToImageFile,
    VerifyFileHashes,
    CompressPdf,
    HtmlToMarkdown,
    TableToMarkdown,
    TableToCsv,
    TableToCsvSemicolon,
    TableToJson,
    TableToSqlIn,
    FormatJsonPretty,
    MinifyJson,
    JsonToQuery,
    DecodeJwt,
    DecodeBase64,
    EncodeBase64,
    HexToRgb,
    HexToHsl,
    HexToOklch,
    StripUrlTracking,
    QueryToJson,
    OptimizeSvg,
    SvgToCssDataUri,
    BeautifyCode,
    MinifyCode,
    StripEnvValues,
    ConfigToJson,
    ConfigToYaml,
    ConfigToToml,
    CamelCase,
    SnakeCase,
    KebabCase,
    PascalCase,
    Slugify,
    Uppercase,
    Lowercase,
    TitleCase,
    SentenceCase,
    UrlEncode,
    UrlDecode,
    HtmlEntityEncode,
    HtmlEntityDecode,
    JsonStringEscape,
    JsonStringUnescape,
    HashSha256,
    HashSha512,
    HashMd5,
    HashBlake3,
    TrimLines,
    CollapseSpaces,
    RemoveBlankLines,
    OneSentencePerLine,
    AddLineNumbers,
    SortLinesAsc,
    RemoveDuplicateLinesKeepOrder,
    ReverseText,
    SortUniqueLines,
    JoinLines,
    UnwrapPdfParagraphs,
    ExtractEmails,
    ExtractPhonesWa,
    MaskPii,
    CurlExtractUrl,
    CurlStripHeaders,
    CurlToFetch,
    CurlToPythonRequests,
    IsoToUnix,
    UlidToIso,
    SwapPathSlashes,
    OpenPathInExplorer,
    CopyPath,
    AspectRatioCopy,
    AspectRatioScale50,
    AspectRatioScale200,
    NormalizeChatLog,
    FinanceAddTax,
    FinanceSplitTax,
    FinanceTerbilang,
    FinanceSwapUsId,
    FinanceRawNumber,
    FinanceCopyDirtySum,
    UnitConvertCopy(usize),
    UnitConvertRaw,
    TogglePin,
    SaveAsTemplate,
    TearOffSticker,
    OpenSourceLink,
    ToggleShiftInsert,
    ExcludeApp,
    MoveToWorkspaceSubmenu,
    ToggleGlobal,
    Delete,
    AiRewrite,
    AiSummary,
}

impl MenuActionId {
    /// Maps pure text/format transform actions directly to `TransformOp` (single dispatch source).
    pub const fn as_transform_op(self) -> Option<crate::smart_content::TransformOp> {
        use crate::smart_content::TransformOp;
        match self {
            Self::FormatJsonPretty => Some(TransformOp::FormatJsonPretty),
            Self::MinifyJson => Some(TransformOp::MinifyJson),
            Self::JsonToQuery => Some(TransformOp::JsonToQuery),
            Self::DecodeJwt => Some(TransformOp::DecodeJwt),
            Self::DecodeBase64 => Some(TransformOp::DecodeBase64),
            Self::EncodeBase64 => Some(TransformOp::EncodeBase64),
            Self::HexToRgb => Some(TransformOp::HexToRgb),
            Self::HexToHsl => Some(TransformOp::HexToHsl),
            Self::HexToOklch => Some(TransformOp::HexToOklch),
            Self::StripUrlTracking => Some(TransformOp::StripUrlTracking),
            Self::QueryToJson => Some(TransformOp::QueryToJson),
            Self::OptimizeSvg => Some(TransformOp::OptimizeSvg),
            Self::SvgToCssDataUri => Some(TransformOp::SvgToCssDataUri),
            Self::BeautifyCode => Some(TransformOp::BeautifyCode),
            Self::MinifyCode => Some(TransformOp::MinifyCode),
            Self::StripEnvValues => Some(TransformOp::StripEnvValues),
            Self::ConfigToJson => Some(TransformOp::ConfigToJson),
            Self::ConfigToYaml => Some(TransformOp::ConfigToYaml),
            Self::ConfigToToml => Some(TransformOp::ConfigToToml),
            Self::CamelCase => Some(TransformOp::CamelCase),
            Self::SnakeCase => Some(TransformOp::SnakeCase),
            Self::KebabCase => Some(TransformOp::KebabCase),
            Self::PascalCase => Some(TransformOp::PascalCase),
            Self::Slugify => Some(TransformOp::SlugifySafeFilename),
            Self::Uppercase => Some(TransformOp::Uppercase),
            Self::Lowercase => Some(TransformOp::Lowercase),
            Self::TitleCase => Some(TransformOp::TitleCase),
            Self::SentenceCase => Some(TransformOp::SentenceCase),
            Self::UrlEncode => Some(TransformOp::UrlEncode),
            Self::UrlDecode => Some(TransformOp::UrlDecode),
            Self::HtmlEntityEncode => Some(TransformOp::HtmlEntityEncode),
            Self::HtmlEntityDecode => Some(TransformOp::HtmlEntityDecode),
            Self::JsonStringEscape => Some(TransformOp::JsonStringEscape),
            Self::JsonStringUnescape => Some(TransformOp::JsonStringUnescape),
            Self::HashSha256 => Some(TransformOp::HashSha256),
            Self::HashSha512 => Some(TransformOp::HashSha512),
            Self::HashMd5 => Some(TransformOp::HashMd5),
            Self::HashBlake3 => Some(TransformOp::HashBlake3),
            Self::TrimLines => Some(TransformOp::TrimLines),
            Self::CollapseSpaces => Some(TransformOp::CollapseSpaces),
            Self::RemoveBlankLines => Some(TransformOp::RemoveBlankLines),
            Self::OneSentencePerLine => Some(TransformOp::OneSentencePerLine),
            Self::AddLineNumbers => Some(TransformOp::AddLineNumbers),
            Self::SortLinesAsc => Some(TransformOp::SortLinesAsc),
            Self::RemoveDuplicateLinesKeepOrder => Some(TransformOp::RemoveDuplicateLinesKeepOrder),
            Self::ReverseText => Some(TransformOp::ReverseText),
            Self::SortUniqueLines => Some(TransformOp::SortUniqueLines),
            Self::JoinLines => Some(TransformOp::JoinLines),
            Self::UnwrapPdfParagraphs => Some(TransformOp::UnwrapPdfParagraphs),
            Self::ExtractEmails => Some(TransformOp::ExtractEmails),
            Self::ExtractPhonesWa => Some(TransformOp::ExtractPhonesWa),
            Self::MaskPii => Some(TransformOp::MaskPii),
            Self::CurlExtractUrl => Some(TransformOp::CurlExtractUrl),
            Self::CurlStripHeaders => Some(TransformOp::CurlStripHeaders),
            Self::CurlToFetch => Some(TransformOp::CurlToFetch),
            Self::CurlToPythonRequests => Some(TransformOp::CurlToPythonRequests),
            Self::IsoToUnix => Some(TransformOp::IsoToUnix),
            Self::UlidToIso => Some(TransformOp::UlidToIso),
            Self::SwapPathSlashes => Some(TransformOp::SwapPathSlashes),
            Self::AspectRatioCopy => Some(TransformOp::AspectRatioCopy),
            Self::AspectRatioScale50 => Some(TransformOp::AspectRatioScale50),
            Self::AspectRatioScale200 => Some(TransformOp::AspectRatioScale200),
            Self::NormalizeChatLog => Some(TransformOp::NormalizeChatLog),
            Self::FinanceSwapUsId => Some(TransformOp::FinanceSwapUsId),
            Self::FinanceRawNumber => Some(TransformOp::FinanceRawNumber),
            Self::Paste
            | Self::SafePasteOneLine
            | Self::PastePlainText
            | Self::PastePathsAsText
            | Self::ToggleQueue
            | Self::PasteAsFile
            | Self::TranslateDefault
            | Self::TranslateToSubmenu
            | Self::ScanQr
            | Self::ShowQr
            | Self::ExtractOcr
            | Self::ResizeImage50
            | Self::ResizeImageMaxDim(_)
            | Self::CompressImageWebp
            | Self::ImageToBase64
            | Self::Base64ToImageFile
            | Self::VerifyFileHashes
            | Self::CompressPdf
            | Self::HtmlToMarkdown
            | Self::TableToMarkdown
            | Self::TableToCsv
            | Self::TableToCsvSemicolon
            | Self::TableToJson
            | Self::TableToSqlIn
            | Self::OpenPathInExplorer
            | Self::CopyPath
            | Self::FinanceAddTax
            | Self::FinanceSplitTax
            | Self::FinanceTerbilang
            | Self::FinanceCopyDirtySum
            | Self::UnitConvertCopy(_)
            | Self::UnitConvertRaw
            | Self::TogglePin
            | Self::SaveAsTemplate
            | Self::TearOffSticker
            | Self::OpenSourceLink
            | Self::ToggleShiftInsert
            | Self::ExcludeApp
            | Self::MoveToWorkspaceSubmenu
            | Self::ToggleGlobal
            | Self::Delete
            | Self::AiRewrite
            | Self::AiSummary => None,
        }
    }
}

/// Either a leaf action or a nested submenu.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MenuEntryKind {
    Action(MenuActionId),
    Submenu(Vec<MenuEntry>),
}

/// Single resolved context menu row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MenuEntry {
    pub label: String,
    pub icon: Option<&'static str>,
    pub shortcut: Option<&'static str>,
    pub checked: bool,
    pub destructive: bool,
    pub kind: MenuEntryKind,
}

impl MenuEntry {
    fn action(id: MenuActionId, label: impl Into<String>) -> Self {
        Self {
            label: label.into(),
            icon: None,
            shortcut: None,
            checked: false,
            destructive: false,
            kind: MenuEntryKind::Action(id),
        }
    }

    fn submenu(label: impl Into<String>, icon: Option<&'static str>, children: Vec<Self>) -> Self {
        Self {
            label: label.into(),
            icon,
            shortcut: None,
            checked: false,
            destructive: false,
            kind: MenuEntryKind::Submenu(children),
        }
    }

    fn with_icon(mut self, icon: &'static str) -> Self {
        self.icon = Some(icon);
        self
    }

    fn with_shortcut(mut self, shortcut: &'static str) -> Self {
        self.shortcut = Some(shortcut);
        self
    }

    fn checked(mut self, checked: bool) -> Self {
        self.checked = checked;
        self
    }

    fn destructive(mut self) -> Self {
        self.destructive = true;
        self
    }
}

/// Non-empty logical section; `clipvaz-ui` draws a single divider strictly BETWEEN sections.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MenuSection {
    pub entries: Vec<MenuEntry>,
}

/// Returns true if a URL actually contains known tracking parameters (`utm_*`, `fbclid`, `gclid`, etc.).
pub fn url_has_tracking_params(url: &str) -> bool {
    let Some((_, query)) = url.trim().split_once('?') else {
        return false;
    };
    let q = query.split('#').next().unwrap_or(query);
    q.split('&').any(|pair| {
        crate::smart_content::is_url_tracking_param(pair.split('=').next().unwrap_or(""))
    })
}

/// Returns true if text contains maskable PII (email, phone/NIK/card, or API token prefix).
pub fn text_has_maskable_pii(text: &str) -> bool {
    let masked = crate::role_tools::mask_pii_text(text);
    masked != text
}

/// Returns true when text looks like a flat/1-level YAML, TOML, or INI config snippet
/// (never source code like Rust/Python/JS/SQL) so Config converters are offered accurately.
pub fn looks_like_config_snippet(text: &str) -> bool {
    let trimmed = text.trim();
    if trimmed.is_empty() || !trimmed.contains('\n') {
        return false;
    }
    let mut kv_yaml = 0usize;
    let mut kv_toml = 0usize;
    let mut has_toml_section = false;
    for raw_line in trimmed.lines().take(40) {
        let t = raw_line.trim();
        if t.is_empty() || t.starts_with('#') {
            continue;
        }
        if t.ends_with(';') || t.ends_with('{') || t.ends_with('}') {
            return false;
        }
        if t.starts_with('[') && t.ends_with(']') && !t.contains(':') && t.len() >= 3 {
            has_toml_section = true;
            continue;
        }
        let first_word = t.split_whitespace().next().unwrap_or("");
        if matches!(
            first_word,
            "fn" | "pub"
                | "let"
                | "const"
                | "var"
                | "def"
                | "class"
                | "function"
                | "import"
                | "export"
                | "from"
                | "SELECT"
                | "INSERT"
                | "UPDATE"
                | "DELETE"
                | "CREATE"
                | "if"
                | "for"
                | "while"
                | "return"
        ) {
            return false;
        }
        if let Some((k, _)) = t.split_once(" = ") {
            let key = k.trim().trim_matches('"');
            if !key.is_empty()
                && key
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
            {
                kv_toml += 1;
            }
        } else if let Some((k, _)) = t.split_once(':') {
            let key = k.trim().trim_matches('"').trim_matches('\'');
            if !key.is_empty()
                && !key.contains("://")
                && key
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
            {
                kv_yaml += 1;
            }
        }
    }
    (has_toml_section && kv_toml >= 1) || kv_toml >= 2 || kv_yaml >= 2
}

fn build_image_tools_submenu(default_resize_max_dim: u32) -> MenuEntry {
    let def_dim = if crate::image_dib::is_valid_resize_preset(default_resize_max_dim) {
        default_resize_max_dim
    } else {
        crate::image_dib::DEFAULT_IMAGE_RESIZE_MAX_DIM
    };
    let preset_items: Vec<MenuEntry> = crate::image_dib::IMAGE_RESIZE_PRESETS
        .iter()
        .map(|&dim| {
            let label = if dim == def_dim {
                format!("Max {dim} px (Default)")
            } else {
                format!("Max {dim} px")
            };
            MenuEntry::action(MenuActionId::ResizeImageMaxDim(dim), label).checked(dim == def_dim)
        })
        .collect();
    MenuEntry::submenu(
        "Image Tools",
        Some("\u{EB9F}"),
        vec![
            MenuEntry::submenu("Resize", Some("\u{E740}"), preset_items),
            MenuEntry::action(MenuActionId::CompressImageWebp, "Convert to WebP")
                .with_icon("\u{E7B8}"),
            MenuEntry::action(MenuActionId::ImageToBase64, "Copy as Base64").with_icon("\u{E943}"),
        ],
    )
}

/// Pure deterministic Smart Context-Aware Menu resolver.
pub fn resolve_context_menu(
    clip: &MenuClipContext<'_>,
    target: MenuTargetContext,
    settings: MenuSettingsContext,
) -> Vec<MenuSection> {
    let mut sections: Vec<MenuSection> = Vec::new();
    let trimmed = clip.text.trim();
    let is_multiline = clip.text.contains('\n');
    let is_text_like = matches!(
        clip.kind,
        ClipKind::Text | ClipKind::RichText | ClipKind::Table
    );
    let smart_kind = is_text_like.then(|| detect_smart_kind(trimmed)).flatten();

    // Special case: Missing local file -> ONLY Copy Path + Delete (zero broken actions).
    if clip.kind == ClipKind::FileList && !clip.file_exists {
        sections.push(MenuSection {
            entries: vec![
                MenuEntry::action(MenuActionId::PastePathsAsText, "Copy Path")
                    .with_icon("\u{E8C8}"),
            ],
        });
        sections.push(MenuSection {
            entries: vec![
                MenuEntry::action(MenuActionId::Delete, "Delete")
                    .with_icon("\u{E74D}")
                    .with_shortcut("Del")
                    .destructive(),
            ],
        });
        return sections;
    }

    // ── Group 1: Primary & Smart Actions ────────────────────────────────────
    let mut g1: Vec<MenuEntry> = Vec::new();
    if target.is_terminal && is_text_like && is_multiline {
        g1.push(
            MenuEntry::action(MenuActionId::SafePasteOneLine, "Paste as Single Line")
                .with_icon("\u{E756}")
                .with_shortcut("Shift+↵"),
        );
    }
    g1.push(
        MenuEntry::action(MenuActionId::Paste, "Paste")
            .with_icon("\u{E77F}")
            .with_shortcut("Enter"),
    );

    if !clip.is_sensitive {
        match clip.kind {
            ClipKind::Image => {
                if clip.ocr_available {
                    g1.push(
                        MenuEntry::action(MenuActionId::ExtractOcr, "Copy Text from Image")
                            .with_icon("\u{E8C1}"),
                    );
                }
                if clip.qr_available {
                    g1.push(
                        MenuEntry::action(MenuActionId::ScanQr, "Scan QR Code")
                            .with_icon("\u{ED14}"),
                    );
                }
                g1.push(build_image_tools_submenu(settings.default_resize_max_dim));
            }
            ClipKind::FileList => {
                if clip.is_image_file {
                    if clip.ocr_available {
                        g1.push(
                            MenuEntry::action(MenuActionId::ExtractOcr, "Copy Text from Image")
                                .with_icon("\u{E8C1}"),
                        );
                    }
                    if clip.qr_available {
                        g1.push(
                            MenuEntry::action(MenuActionId::ScanQr, "Scan QR Code")
                                .with_icon("\u{ED14}"),
                        );
                    }
                    g1.push(build_image_tools_submenu(settings.default_resize_max_dim));
                }
                if clip.is_pdf_file {
                    g1.push(
                        MenuEntry::action(MenuActionId::CompressPdf, "Compress PDF...")
                            .with_icon("\u{E8B7}"),
                    );
                }
                g1.push(
                    MenuEntry::action(MenuActionId::VerifyFileHashes, "Check File Hash")
                        .with_icon("\u{E83D}"),
                );
                g1.push(
                    MenuEntry::action(MenuActionId::CopyPath, "Copy as Path").with_icon("\u{E8C8}"),
                );
            }
            ClipKind::Table => {
                g1.push(MenuEntry::submenu(
                    "Convert Table",
                    Some("\u{E80A}"),
                    vec![
                        MenuEntry::action(MenuActionId::TableToMarkdown, "Markdown Table"),
                        MenuEntry::action(MenuActionId::TableToCsv, "CSV (,)"),
                        MenuEntry::action(MenuActionId::TableToCsvSemicolon, "CSV (Excel ;)"),
                        MenuEntry::action(MenuActionId::TableToJson, "JSON Array"),
                        MenuEntry::action(MenuActionId::TableToSqlIn, "SQL List (IN ...)"),
                    ],
                ));
            }
            ClipKind::Text | ClipKind::RichText => {
                let smart = smart_kind;
                if clip.kind == ClipKind::RichText {
                    g1.push(
                        MenuEntry::action(MenuActionId::HtmlToMarkdown, "Paste as Markdown")
                            .with_icon("\u{E943}"),
                    );
                }
                match smart {
                    Some(SmartKind::Url) => {
                        if url_has_tracking_params(trimmed) {
                            g1.push(
                                MenuEntry::action(
                                    MenuActionId::StripUrlTracking,
                                    "Remove Tracking Links",
                                )
                                .with_icon("\u{E71B}"),
                            );
                        }
                        if trimmed.contains('?') && trimmed.contains('=') {
                            g1.push(
                                MenuEntry::action(MenuActionId::QueryToJson, "Query String → JSON")
                                    .with_icon("\u{E943}"),
                            );
                        }
                    }
                    Some(SmartKind::HexColor(_)) => {
                        g1.push(MenuEntry::submenu(
                            "Copy Color as",
                            Some("\u{E790}"),
                            vec![
                                MenuEntry::action(MenuActionId::HexToRgb, "RGB — rgb(r, g, b)"),
                                MenuEntry::action(MenuActionId::HexToHsl, "HSL — hsl(h, s%, l%)"),
                                MenuEntry::action(MenuActionId::HexToOklch, "OKLCH — oklch(...)"),
                            ],
                        ));
                    }
                    Some(SmartKind::Json) => {
                        let is_object = trimmed.starts_with('{');
                        let mut json_items = vec![
                            MenuEntry::action(MenuActionId::FormatJsonPretty, "Format JSON"),
                            MenuEntry::action(MenuActionId::MinifyJson, "Minify JSON"),
                        ];
                        if is_object {
                            json_items.push(MenuEntry::action(
                                MenuActionId::JsonToQuery,
                                "JSON → Query String",
                            ));
                            json_items.push(MenuEntry::action(
                                MenuActionId::ConfigToYaml,
                                "Convert → YAML",
                            ));
                            json_items.push(MenuEntry::action(
                                MenuActionId::ConfigToToml,
                                "Convert → TOML",
                            ));
                        }
                        json_items.push(MenuEntry::action(
                            MenuActionId::JsonStringEscape,
                            "Escape as JSON String",
                        ));
                        g1.push(MenuEntry::submenu(
                            "JSON & Config",
                            Some("\u{E943}"),
                            json_items,
                        ));
                    }
                    Some(SmartKind::Jwt) => {
                        g1.push(
                            MenuEntry::action(MenuActionId::DecodeJwt, "Inspect Token (JWT)")
                                .with_icon("\u{E8D7}"),
                        );
                    }
                    Some(SmartKind::Base64) => {
                        g1.push(
                            MenuEntry::action(MenuActionId::DecodeBase64, "Decode Base64")
                                .with_icon("\u{E943}"),
                        );
                    }
                    _ => {
                        if detect_base64_image_ext(trimmed).is_some() {
                            g1.push(
                                MenuEntry::action(
                                    MenuActionId::Base64ToImageFile,
                                    "Decode Base64 → Image File",
                                )
                                .with_icon("\u{EB9F}"),
                            );
                        } else if trimmed.to_ascii_lowercase().contains("<svg") {
                            g1.push(MenuEntry::submenu(
                                "SVG Tools",
                                Some("\u{E943}"),
                                vec![
                                    MenuEntry::action(MenuActionId::OptimizeSvg, "Optimize SVG"),
                                    MenuEntry::action(
                                        MenuActionId::SvgToCssDataUri,
                                        "SVG → CSS Data URI",
                                    ),
                                ],
                            ));
                        } else if looks_like_env_file(trimmed) {
                            g1.push(
                                MenuEntry::action(
                                    MenuActionId::StripEnvValues,
                                    "Clear Secret Values (.env)",
                                )
                                .with_icon("\u{E72E}"),
                            );
                        } else if let Some(lang) = detect_code_language(trimmed, None) {
                            let name = lang.display_name();
                            let mut code_items = vec![
                                MenuEntry::action(
                                    MenuActionId::BeautifyCode,
                                    format!("Beautify {name}"),
                                ),
                                MenuEntry::action(
                                    MenuActionId::MinifyCode,
                                    format!("Minify / Compress {name}"),
                                ),
                            ];
                            if looks_like_config_snippet(trimmed) {
                                code_items.push(MenuEntry::action(
                                    MenuActionId::ConfigToJson,
                                    "Config → JSON",
                                ));
                                code_items.push(MenuEntry::action(
                                    MenuActionId::ConfigToYaml,
                                    "Config → YAML",
                                ));
                                code_items.push(MenuEntry::action(
                                    MenuActionId::ConfigToToml,
                                    "Config → TOML",
                                ));
                            }
                            g1.push(MenuEntry::submenu(
                                format!("{name} Tools"),
                                Some("\u{E943}"),
                                code_items,
                            ));
                        } else if looks_like_config_snippet(trimmed) {
                            g1.push(MenuEntry::submenu(
                                "Config Tools",
                                Some("\u{E943}"),
                                vec![
                                    MenuEntry::action(MenuActionId::ConfigToJson, "Config → JSON"),
                                    MenuEntry::action(MenuActionId::ConfigToYaml, "Config → YAML"),
                                    MenuEntry::action(MenuActionId::ConfigToToml, "Config → TOML"),
                                ],
                            ));
                        } else if trimmed.contains('=') && trimmed.contains('&') && !is_multiline {
                            g1.push(
                                MenuEntry::action(MenuActionId::QueryToJson, "Query String → JSON")
                                    .with_icon("\u{E943}"),
                            );
                        }
                    }
                }

                // Strictly contextual Programmer / Designer / Chat-Log actions
                if crate::context_tools::is_curl_command(trimmed) {
                    g1.push(MenuEntry::submenu(
                        "cURL Tools",
                        Some("\u{E756}"),
                        vec![
                            MenuEntry::action(MenuActionId::CurlToFetch, "Convert → JS fetch()"),
                            MenuEntry::action(
                                MenuActionId::CurlToPythonRequests,
                                "Convert → Python requests",
                            ),
                            MenuEntry::action(MenuActionId::CurlExtractUrl, "Extract URL"),
                            MenuEntry::action(MenuActionId::CurlStripHeaders, "Strip Headers"),
                        ],
                    ));
                }
                if crate::context_tools::iso_to_unix_secs(trimmed).is_some() {
                    g1.push(
                        MenuEntry::action(MenuActionId::IsoToUnix, "ISO → Unix Timestamp")
                            .with_icon("\u{E823}"),
                    );
                } else if crate::context_tools::ulid_to_iso_utc(trimmed).is_some() {
                    g1.push(
                        MenuEntry::action(MenuActionId::UlidToIso, "ULID → UTC Timestamp")
                            .with_icon("\u{E823}"),
                    );
                }
                if crate::context_tools::is_text_file_path(trimmed) {
                    let mut path_sub = vec![MenuEntry::action(
                        MenuActionId::SwapPathSlashes,
                        "Swap Slash (\\ ↔ /)",
                    )];
                    if trimmed.len() >= 3 && trimmed.as_bytes()[1] == b':' && clip.file_exists {
                        path_sub.push(MenuEntry::action(
                            MenuActionId::OpenPathInExplorer,
                            "Open in Explorer",
                        ));
                    }
                    path_sub.push(MenuEntry::action(MenuActionId::CopyPath, "Copy as Path"));
                    g1.push(MenuEntry::submenu("File Path", Some("\u{E8B7}"), path_sub));
                }
                if let Some(ar) = crate::context_tools::detect_aspect_ratio(trimmed) {
                    g1.push(MenuEntry::submenu(
                        format!("Aspect Ratio ({})", ar.ratio_label()),
                        Some("\u{E799}"),
                        vec![
                            MenuEntry::action(
                                MenuActionId::AspectRatioCopy,
                                format!("Copy Ratio ({})", ar.ratio_label()),
                            ),
                            MenuEntry::action(
                                MenuActionId::AspectRatioScale50,
                                format!("Scale 50% ({})", ar.scaled(1, 2)),
                            ),
                            MenuEntry::action(
                                MenuActionId::AspectRatioScale200,
                                format!("Scale 200% ({})", ar.scaled(2, 1)),
                            ),
                        ],
                    ));
                }
                if crate::context_tools::is_chat_log(clip.text) {
                    g1.push(
                        MenuEntry::action(MenuActionId::NormalizeChatLog, "Clean Chat Timestamps")
                            .with_icon("\u{E8BD}"),
                    );
                }
                if crate::finance_tools::is_financial_number(trimmed) {
                    let reg = settings.finance_region;
                    let tax_lbl = reg.tax_name();
                    let rate = reg.effective_tax_rate_pct();
                    g1.push(MenuEntry::submenu(
                        format!("Finance ({tax_lbl})"),
                        Some("\u{E8C7}"),
                        vec![
                            MenuEntry::action(
                                MenuActionId::FinanceAddTax,
                                format!("Add {tax_lbl} (+{rate:.0}%)"),
                            ),
                            MenuEntry::action(
                                MenuActionId::FinanceSplitTax,
                                format!("Split DPP & {tax_lbl} (÷{:.2})", 1.0 + rate / 100.0),
                            ),
                            MenuEntry::action(
                                MenuActionId::FinanceTerbilang,
                                "Copy Terbilang / Words",
                            ),
                            MenuEntry::action(
                                MenuActionId::FinanceSwapUsId,
                                "Swap Format (US ↔ ID)",
                            ),
                            MenuEntry::action(
                                MenuActionId::FinanceRawNumber,
                                "Copy Raw Number (Excel)",
                            ),
                        ],
                    ));
                } else if let Some(ds) = crate::finance_tools::quick_sum_dirty_text(clip.text) {
                    let tot = if ds.has_rp {
                        format!(
                            "Rp {}",
                            crate::finance_tools::format_grouped_number(ds.total, true)
                        )
                    } else {
                        settings.finance_region.format_money(ds.total)
                    };
                    g1.push(
                        MenuEntry::action(
                            MenuActionId::FinanceCopyDirtySum,
                            format!("Copy Total ({tot})"),
                        )
                        .with_icon("\u{E8EF}"),
                    );
                }

                // Compact single `Text Tools ▸` submenu for non-color/non-url/non-jwt/non-b64img text
                if !matches!(smart, Some(SmartKind::HexColor(_) | SmartKind::Jwt))
                    && detect_base64_image_ext(trimmed).is_none()
                {
                    let mut text_tools = vec![
                        MenuEntry::submenu(
                            "Case & Slugify",
                            Some("\u{E8C1}"),
                            vec![
                                MenuEntry::action(MenuActionId::CamelCase, "camelCase"),
                                MenuEntry::action(MenuActionId::SnakeCase, "snake_case"),
                                MenuEntry::action(MenuActionId::KebabCase, "kebab-case"),
                                MenuEntry::action(MenuActionId::PascalCase, "PascalCase"),
                                MenuEntry::action(MenuActionId::Slugify, "slugify-safe-filename"),
                                MenuEntry::action(MenuActionId::TitleCase, "Title Case"),
                                MenuEntry::action(MenuActionId::SentenceCase, "Sentence case"),
                                MenuEntry::action(MenuActionId::Uppercase, "UPPERCASE"),
                                MenuEntry::action(MenuActionId::Lowercase, "lowercase"),
                            ],
                        ),
                        MenuEntry::submenu(
                            "Encode & Hash",
                            Some("\u{E8D2}"),
                            vec![
                                MenuEntry::action(MenuActionId::UrlEncode, "URL Encode"),
                                MenuEntry::action(MenuActionId::UrlDecode, "URL Decode"),
                                MenuEntry::action(
                                    MenuActionId::HtmlEntityEncode,
                                    "HTML Entity Encode",
                                ),
                                MenuEntry::action(
                                    MenuActionId::HtmlEntityDecode,
                                    "HTML Entity Decode",
                                ),
                                MenuEntry::action(
                                    MenuActionId::JsonStringEscape,
                                    "JSON String Escape",
                                ),
                                MenuEntry::action(
                                    MenuActionId::JsonStringUnescape,
                                    "JSON String Unescape",
                                ),
                                MenuEntry::action(MenuActionId::EncodeBase64, "Base64 Encode"),
                                MenuEntry::action(MenuActionId::DecodeBase64, "Base64 Decode"),
                                MenuEntry::action(MenuActionId::HashSha256, "Hash SHA-256"),
                                MenuEntry::action(MenuActionId::HashSha512, "Hash SHA-512"),
                                MenuEntry::action(MenuActionId::HashMd5, "Hash MD5"),
                                MenuEntry::action(MenuActionId::HashBlake3, "Hash BLAKE3"),
                            ],
                        ),
                    ];
                    let mut cleanup_entries = vec![
                        MenuEntry::action(MenuActionId::CollapseSpaces, "Remove Extra Spaces"),
                        MenuEntry::action(
                            MenuActionId::OneSentencePerLine,
                            "One Sentence Per Line",
                        ),
                        MenuEntry::action(MenuActionId::ReverseText, "Reverse Text"),
                    ];
                    if is_multiline {
                        cleanup_entries.extend([
                            MenuEntry::action(MenuActionId::TrimLines, "Trim Lines"),
                            MenuEntry::action(MenuActionId::RemoveBlankLines, "Remove Blank Lines"),
                            MenuEntry::action(MenuActionId::AddLineNumbers, "Add Line Numbers"),
                            MenuEntry::action(
                                MenuActionId::SortLinesAsc,
                                "Sort Lines Alphabetically",
                            ),
                            MenuEntry::action(
                                MenuActionId::RemoveDuplicateLinesKeepOrder,
                                "Remove Duplicate Lines",
                            ),
                            MenuEntry::action(MenuActionId::SortUniqueLines, "Sort & Unique Lines"),
                            MenuEntry::action(MenuActionId::JoinLines, "Join Lines"),
                            MenuEntry::action(
                                MenuActionId::UnwrapPdfParagraphs,
                                "Fix Broken Line Breaks",
                            ),
                        ]);
                    }
                    text_tools.push(MenuEntry::submenu(
                        "Line Cleanup",
                        Some("\u{E8FD}"),
                        cleanup_entries,
                    ));
                    if crate::role_tools::extract_emails(trimmed).is_ok() {
                        text_tools.push(
                            MenuEntry::action(MenuActionId::ExtractEmails, "Extract Emails")
                                .with_icon("\u{E715}"),
                        );
                    }
                    if crate::role_tools::extract_and_normalize_phones_wa(trimmed).is_ok() {
                        text_tools.push(
                            MenuEntry::action(
                                MenuActionId::ExtractPhonesWa,
                                "Extract Phones → WA Link",
                            )
                            .with_icon("\u{E717}"),
                        );
                    }
                    g1.push(MenuEntry::submenu(
                        "Text Tools",
                        Some("\u{E8D2}"),
                        text_tools,
                    ));
                }
            }
        }
    }
    if !clip.is_sensitive
        && is_text_like
        && !is_multiline
        && trimmed.len() <= crate::unit_engine::MAX_STANDALONE_LEN
        && !trimmed.bytes().all(|b| b.is_ascii_digit())
        && !matches!(
            smart_kind,
            Some(
                SmartKind::HexColor(_)
                    | SmartKind::Url
                    | SmartKind::Email
                    | SmartKind::Json
                    | SmartKind::Jwt
            )
        )
        && let Some(bundle) = crate::unit_engine::resolve_standalone_conversion(
            trimmed,
            crate::unit_engine::UnitContext::default(),
        )
        && !bundle.targets.is_empty()
    {
        let mut conv_items: Vec<MenuEntry> = bundle
            .targets
            .iter()
            .take(4)
            .enumerate()
            .map(|(i, t)| {
                MenuEntry::action(
                    MenuActionId::UnitConvertCopy(i),
                    format!("{} ({})", t.display, t.label),
                )
                .with_icon("\u{E8EF}")
            })
            .collect();
        conv_items.push(
            MenuEntry::action(
                MenuActionId::UnitConvertRaw,
                format!("Raw Number ({})", bundle.targets[0].raw_number),
            )
            .with_icon("\u{E8C8}"),
        );
        g1.push(MenuEntry::submenu("Convert", Some("\u{E8EF}"), conv_items));
    }

    if !g1.is_empty() {
        sections.push(MenuSection { entries: g1 });
    }

    // ── Group 2: Output, Queue & Translate (Contextual, max 2 top-level rows) ─
    let mut g2: Vec<MenuEntry> = Vec::new();
    let mut paste_as_sub: Vec<MenuEntry> = Vec::new();
    let dirty_ws = clip.text != trimmed || clip.text.contains('\t');
    if clip.kind == ClipKind::FileList {
        paste_as_sub.push(
            MenuEntry::action(MenuActionId::PastePathsAsText, "Paste Paths as Text")
                .with_icon("\u{E8C8}")
                .with_shortcut("Shift+↵"),
        );
    } else if clip.kind == ClipKind::RichText || dirty_ws || is_multiline {
        paste_as_sub.push(
            MenuEntry::action(MenuActionId::PastePlainText, "Paste as Plain Text")
                .with_icon("\u{E8C8}")
                .with_shortcut("Shift+↵"),
        );
    }
    paste_as_sub.push(
        MenuEntry::action(
            MenuActionId::ToggleQueue,
            if clip.in_queue {
                "Remove from Paste Queue"
            } else {
                "Add to Paste Queue"
            },
        )
        .with_icon("\u{E8FD}")
        .with_shortcut("Q"),
    );
    if !clip.is_sensitive
        && clip.kind != ClipKind::FileList
        && (clip.kind != ClipKind::Text || trimmed.len() >= 64 || is_multiline)
    {
        paste_as_sub.push(
            MenuEntry::action(MenuActionId::PasteAsFile, "Paste as File").with_icon("\u{E8A5}"),
        );
    }
    if clip.has_source_ref {
        paste_as_sub.push(
            MenuEntry::action(MenuActionId::OpenSourceLink, "Open Source Link")
                .with_icon("\u{E8A7}"),
        );
    }
    if !clip.is_sensitive
        && is_text_like
        && !trimmed.is_empty()
        && trimmed.len() <= crate::qr_encode::MAX_QR_INPUT_BYTES
    {
        paste_as_sub
            .push(MenuEntry::action(MenuActionId::ShowQr, "Show QR Code").with_icon("\u{ED14}"));
    }
    if paste_as_sub.len() == 1 {
        g2.extend(paste_as_sub);
    } else if !paste_as_sub.is_empty() {
        g2.push(MenuEntry::submenu(
            "Paste as",
            Some("\u{E8C8}"),
            paste_as_sub,
        ));
    }

    if settings.translate_enabled
        && !clip.is_sensitive
        && matches!(clip.kind, ClipKind::Text | ClipKind::RichText)
    {
        g2.push(
            MenuEntry::action(MenuActionId::TranslateDefault, "Translate")
                .with_icon("\u{E8C1}")
                .with_shortcut("T"),
        );
    }
    if !g2.is_empty() {
        sections.push(MenuSection { entries: g2 });
    }

    // ── Group 3: AI Actions (Strictly hidden unless enabled & non-sensitive) ─
    if settings.ai_enabled && !clip.is_sensitive && is_text_like {
        sections.push(MenuSection {
            entries: vec![MenuEntry::submenu(
                "AI",
                Some("\u{E945}"),
                vec![
                    MenuEntry::action(MenuActionId::AiRewrite, "Rewrite"),
                    MenuEntry::action(MenuActionId::AiSummary, "Summarize"),
                ],
            )],
        });
    }

    // ── Group 4: Item Management (Minimalist) ────────────────────────────────
    let mut g4: Vec<MenuEntry> = Vec::new();
    if !clip.in_session_view {
        g4.push(
            MenuEntry::action(
                MenuActionId::TogglePin,
                if clip.is_pinned {
                    "Remove Favorite"
                } else {
                    "Favorite"
                },
            )
            .with_icon(if clip.is_pinned {
                "\u{E735}"
            } else {
                "\u{E734}"
            })
            .with_shortcut("P"),
        );
    }
    if is_text_like && (clip.is_sensitive || text_has_maskable_pii(trimmed)) {
        g4.push(MenuEntry::action(MenuActionId::MaskPii, "Copy Masked").with_icon("\u{E72E}"));
    }
    if !clip.is_sensitive && is_text_like {
        g4.push(
            MenuEntry::action(MenuActionId::TearOffSticker, "Pin as Floating Note")
                .with_icon("\u{E8A7}")
                .with_shortcut("Shift+T"),
        );
        g4.push(
            MenuEntry::action(MenuActionId::SaveAsTemplate, "Save as Template...")
                .with_icon("\u{E74E}"),
        );
    }
    let mut more_sub: Vec<MenuEntry> = Vec::new();
    if let Some(app) = clip.source_app {
        more_sub.push(
            MenuEntry::action(
                MenuActionId::ToggleShiftInsert,
                format!("Shift+Insert for {app}"),
            )
            .checked(clip.shift_insert_enabled),
        );
        more_sub.push(
            MenuEntry::action(MenuActionId::ExcludeApp, format!("Exclude {app}"))
                .with_icon("\u{E72E}"),
        );
    }
    if settings.workspace_count > 1 {
        if clip.is_pinned {
            g4.push(
                MenuEntry::action(MenuActionId::ToggleGlobal, "Show in all workspaces")
                    .with_icon("\u{E774}")
                    .checked(clip.is_global),
            );
        }
        g4.push(
            MenuEntry::action(MenuActionId::MoveToWorkspaceSubmenu, "Move to Workspace")
                .with_icon("\u{E821}"),
        );
    }
    if !more_sub.is_empty() {
        g4.push(MenuEntry::submenu("More", Some("\u{E712}"), more_sub));
    }
    g4.push(
        MenuEntry::action(MenuActionId::Delete, "Delete")
            .with_icon("\u{E74D}")
            .with_shortcut("Del")
            .destructive(),
    );
    sections.push(MenuSection { entries: g4 });

    sections
}

#[cfg(test)]
mod tests {
    use super::*;

    fn base_clip<'a>(kind: ClipKind, text: &'a str) -> MenuClipContext<'a> {
        MenuClipContext {
            kind,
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
            source_app: Some("Code.exe"),
            shift_insert_enabled: false,
            ocr_available: true,
            qr_available: true,
        }
    }

    fn all_action_ids(sections: &[MenuSection]) -> Vec<MenuActionId> {
        fn walk(entries: &[MenuEntry], out: &mut Vec<MenuActionId>) {
            for e in entries {
                match &e.kind {
                    MenuEntryKind::Action(id) => out.push(*id),
                    MenuEntryKind::Submenu(sub) => walk(sub, out),
                }
            }
        }
        let mut ids = Vec::new();
        for s in sections {
            walk(&s.entries, &mut ids);
        }
        ids
    }

    fn top_level_count(sections: &[MenuSection]) -> usize {
        sections.iter().map(|s| s.entries.len()).sum()
    }

    #[test]
    fn image_menu_never_leaks_text_json_or_url_actions() {
        let clip = base_clip(ClipKind::Image, "Image 1920x1080");
        let sections = resolve_context_menu(
            &clip,
            MenuTargetContext::default(),
            MenuSettingsContext {
                translate_enabled: true,
                ai_enabled: true,
                ..MenuSettingsContext::default()
            },
        );
        let ids = all_action_ids(&sections);
        assert!(ids.contains(&MenuActionId::ExtractOcr));
        assert!(ids.contains(&MenuActionId::ScanQr));
        assert!(ids.contains(&MenuActionId::ResizeImageMaxDim(1024)));
        assert!(ids.contains(&MenuActionId::CompressImageWebp));
        assert!(!ids.contains(&MenuActionId::FormatJsonPretty));
        assert!(!ids.contains(&MenuActionId::StripUrlTracking));
        assert!(!ids.contains(&MenuActionId::CamelCase));
        assert!(!ids.contains(&MenuActionId::TranslateDefault));
        assert!(!ids.contains(&MenuActionId::AiRewrite));

        // Without OCR/QR available, those entries are completely omitted.
        let mut no_ocr = clip;
        no_ocr.ocr_available = false;
        no_ocr.qr_available = false;
        let ids2 = all_action_ids(&resolve_context_menu(
            &no_ocr,
            MenuTargetContext::default(),
            MenuSettingsContext::default(),
        ));
        assert!(!ids2.contains(&MenuActionId::ExtractOcr));
        assert!(!ids2.contains(&MenuActionId::ScanQr));
    }

    #[test]
    fn url_shows_clean_tracking_only_when_trackers_exist() {
        let tracked = base_clip(
            ClipKind::Text,
            "https://example.com/item?id=42&utm_source=ig&fbclid=abc",
        );
        let tracked_ids = all_action_ids(&resolve_context_menu(
            &tracked,
            MenuTargetContext::default(),
            MenuSettingsContext::default(),
        ));
        assert!(tracked_ids.contains(&MenuActionId::StripUrlTracking));

        let clean = base_clip(ClipKind::Text, "https://example.com/item?id=42&sort=asc");
        let clean_ids = all_action_ids(&resolve_context_menu(
            &clean,
            MenuTargetContext::default(),
            MenuSettingsContext::default(),
        ));
        assert!(!clean_ids.contains(&MenuActionId::StripUrlTracking));
    }

    #[test]
    fn multiline_text_promotes_safe_paste_to_position_1_only_in_terminal() {
        let multi = base_clip(ClipKind::Text, "echo hello\necho world");
        let term_sections = resolve_context_menu(
            &multi,
            MenuTargetContext { is_terminal: true },
            MenuSettingsContext::default(),
        );
        assert_eq!(
            term_sections[0].entries[0].kind,
            MenuEntryKind::Action(MenuActionId::SafePasteOneLine)
        );

        let notepad_sections = resolve_context_menu(
            &multi,
            MenuTargetContext { is_terminal: false },
            MenuSettingsContext::default(),
        );
        assert_eq!(
            notepad_sections[0].entries[0].kind,
            MenuEntryKind::Action(MenuActionId::Paste)
        );
        assert!(!all_action_ids(&notepad_sections).contains(&MenuActionId::SafePasteOneLine));
    }

    #[test]
    fn sensitive_item_hides_ai_and_shows_copy_masked() {
        let mut sens = base_clip(ClipKind::Text, "sk-1234567890abcdef");
        sens.is_sensitive = true;
        let sections = resolve_context_menu(
            &sens,
            MenuTargetContext::default(),
            MenuSettingsContext {
                translate_enabled: true,
                ai_enabled: true,
                ..MenuSettingsContext::default()
            },
        );
        let ids = all_action_ids(&sections);
        assert!(!ids.contains(&MenuActionId::AiRewrite));
        assert!(!ids.contains(&MenuActionId::TranslateDefault));
        assert!(ids.contains(&MenuActionId::MaskPii));
    }

    #[test]
    fn plain_short_text_stays_compact_with_no_empty_sections() {
        let short = base_clip(ClipKind::Text, "Hello Clipvaz");
        let sections = resolve_context_menu(
            &short,
            MenuTargetContext::default(),
            MenuSettingsContext::default(),
        );
        assert!(sections.iter().all(|s| !s.entries.is_empty()));
        assert!(
            top_level_count(&sections) <= 9,
            "expected <= 9 top-level items, got {}",
            top_level_count(&sections)
        );
        let top_ids: Vec<MenuActionId> = sections
            .iter()
            .flat_map(|s| s.entries.iter())
            .filter_map(|e| match e.kind {
                MenuEntryKind::Action(id) => Some(id),
                MenuEntryKind::Submenu(_) => None,
            })
            .collect();
        assert!(top_ids.contains(&MenuActionId::TearOffSticker));
        assert!(top_ids.contains(&MenuActionId::SaveAsTemplate));
    }

    #[test]
    fn unit_convert_submenu_appears_for_units_and_hides_for_sensitive() {
        let unit = base_clip(ClipKind::Text, "36.5c");
        let sections = resolve_context_menu(
            &unit,
            MenuTargetContext::default(),
            MenuSettingsContext::default(),
        );
        let ids = all_action_ids(&sections);
        assert!(ids.contains(&MenuActionId::UnitConvertCopy(0)));
        assert!(ids.contains(&MenuActionId::UnitConvertRaw));

        let mut sens = base_clip(ClipKind::Text, "36.5c");
        sens.is_sensitive = true;
        let sens_sections = resolve_context_menu(
            &sens,
            MenuTargetContext::default(),
            MenuSettingsContext::default(),
        );
        let sens_ids = all_action_ids(&sens_sections);
        assert!(!sens_ids.contains(&MenuActionId::UnitConvertRaw));
    }

    #[test]
    fn every_clip_category_exposes_relevant_actions_without_broken_config_items() {
        let settings = MenuSettingsContext {
            workspace_count: 2,
            ..MenuSettingsContext::default()
        };

        // JSON object gets YAML/TOML/Query; JSON array must NOT.
        let json_obj = base_clip(ClipKind::Text, r#"{"host":"localhost","port":8080}"#);
        let obj_ids = all_action_ids(&resolve_context_menu(
            &json_obj,
            MenuTargetContext::default(),
            settings,
        ));
        assert!(obj_ids.contains(&MenuActionId::FormatJsonPretty));
        assert!(obj_ids.contains(&MenuActionId::ConfigToYaml));
        assert!(obj_ids.contains(&MenuActionId::ConfigToToml));
        assert!(obj_ids.contains(&MenuActionId::JsonToQuery));

        let json_arr = base_clip(ClipKind::Text, r#"[1, 2, 3]"#);
        let arr_ids = all_action_ids(&resolve_context_menu(
            &json_arr,
            MenuTargetContext::default(),
            settings,
        ));
        assert!(arr_ids.contains(&MenuActionId::FormatJsonPretty));
        assert!(!arr_ids.contains(&MenuActionId::ConfigToYaml));
        assert!(!arr_ids.contains(&MenuActionId::ConfigToToml));
        assert!(!arr_ids.contains(&MenuActionId::JsonToQuery));

        // Rust code must NOT show bogus Config -> YAML/TOML/JSON actions.
        let rust_code = base_clip(
            ClipKind::Text,
            "fn main() {\n    let x = 42;\n    println!(\"{x}\");\n}",
        );
        let rust_ids = all_action_ids(&resolve_context_menu(
            &rust_code,
            MenuTargetContext::default(),
            settings,
        ));
        assert!(rust_ids.contains(&MenuActionId::BeautifyCode));
        assert!(rust_ids.contains(&MenuActionId::MinifyCode));
        assert!(!rust_ids.contains(&MenuActionId::ConfigToJson));
        assert!(!rust_ids.contains(&MenuActionId::ConfigToYaml));
        assert!(!rust_ids.contains(&MenuActionId::ConfigToToml));

        // Actual YAML & TOML configs DO expose Config -> JSON/YAML/TOML.
        let yaml = base_clip(ClipKind::Text, "host: localhost\nport: 8080\ndebug: true");
        let yaml_ids = all_action_ids(&resolve_context_menu(
            &yaml,
            MenuTargetContext::default(),
            settings,
        ));
        assert!(yaml_ids.contains(&MenuActionId::ConfigToJson));
        assert!(yaml_ids.contains(&MenuActionId::ConfigToToml));

        let toml = base_clip(
            ClipKind::Text,
            "[server]\nhost = \"localhost\"\nport = 8080",
        );
        let toml_ids = all_action_ids(&resolve_context_menu(
            &toml,
            MenuTargetContext::default(),
            settings,
        ));
        assert!(toml_ids.contains(&MenuActionId::ConfigToJson));
        assert!(toml_ids.contains(&MenuActionId::ConfigToYaml));

        // RichText, Table, HexColor, SVG, .env, Finance, PDF File, Missing File.
        let rich = base_clip(ClipKind::RichText, "Hello formatted world");
        assert!(
            all_action_ids(&resolve_context_menu(
                &rich,
                MenuTargetContext::default(),
                settings
            ))
            .contains(&MenuActionId::HtmlToMarkdown)
        );

        let tbl = base_clip(ClipKind::Table, "name\tage\nAlice\t30");
        let tbl_ids = all_action_ids(&resolve_context_menu(
            &tbl,
            MenuTargetContext::default(),
            settings,
        ));
        assert!(tbl_ids.contains(&MenuActionId::TableToMarkdown));
        assert!(tbl_ids.contains(&MenuActionId::TableToCsv));
        assert!(tbl_ids.contains(&MenuActionId::TableToCsvSemicolon));
        assert!(tbl_ids.contains(&MenuActionId::TableToJson));
        assert!(tbl_ids.contains(&MenuActionId::TableToSqlIn));

        let color = base_clip(ClipKind::Text, "#3b82f6");
        let color_ids = all_action_ids(&resolve_context_menu(
            &color,
            MenuTargetContext::default(),
            settings,
        ));
        assert!(color_ids.contains(&MenuActionId::HexToRgb));
        assert!(color_ids.contains(&MenuActionId::HexToHsl));
        assert!(color_ids.contains(&MenuActionId::HexToOklch));

        let env = base_clip(ClipKind::Text, "API_KEY=secret\nDB_URL=postgres://x");
        assert!(
            all_action_ids(&resolve_context_menu(
                &env,
                MenuTargetContext::default(),
                settings
            ))
            .contains(&MenuActionId::StripEnvValues)
        );

        let fin = base_clip(ClipKind::Text, "Rp 1.500.000");
        let fin_ids = all_action_ids(&resolve_context_menu(
            &fin,
            MenuTargetContext::default(),
            settings,
        ));
        assert!(fin_ids.contains(&MenuActionId::FinanceAddTax));
        assert!(fin_ids.contains(&MenuActionId::FinanceSplitTax));
        assert!(fin_ids.contains(&MenuActionId::FinanceTerbilang));
        assert!(fin_ids.contains(&MenuActionId::FinanceRawNumber));

        let mut pdf = base_clip(ClipKind::FileList, r"C:\docs\spec.pdf");
        pdf.is_pdf_file = true;
        let pdf_ids = all_action_ids(&resolve_context_menu(
            &pdf,
            MenuTargetContext::default(),
            settings,
        ));
        assert!(pdf_ids.contains(&MenuActionId::CompressPdf));
        assert!(pdf_ids.contains(&MenuActionId::VerifyFileHashes));

        let mut missing = base_clip(ClipKind::FileList, r"C:\gone\missing.pdf");
        missing.file_exists = false;
        let missing_ids = all_action_ids(&resolve_context_menu(
            &missing,
            MenuTargetContext::default(),
            settings,
        ));
        assert_eq!(
            missing_ids,
            vec![MenuActionId::PastePathsAsText, MenuActionId::Delete]
        );
    }
}
