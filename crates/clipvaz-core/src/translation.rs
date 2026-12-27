//! Pure domain rules for the Offline Text Translation Add-on (`FR-34`).
//! Contains no Win32, UI, SQLite, filesystem, networking, or ML runtime dependencies.

/// Maximum UTF-8 byte length accepted for a single offline translation request (`AC-34.4`).
/// Kept safely below Clipvaz's 1 MiB IPC frame limit even with 2× target-language expansion;
/// inputs larger than one model context window are automatically chunked by `split_translation_chunks`.
pub const MAX_TRANSLATE_INPUT_BYTES: usize = 262_144;

/// Target maximum UTF-8 byte length per NMT chunk (fits comfortably inside 512-token NMT windows).
pub const MAX_TRANSLATE_CHUNK_BYTES: usize = 1_500;

/// Default execution timeout (ms) enforced by `clipvaz-daemon` for background chunked translation.
pub const TRANSLATE_TIMEOUT_MS: u64 = 120_000;

/// User-facing translation engine preset (`AC-34.2`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TranslationPreset {
    /// Mozilla Bergamot / Opus-MT ONNX INT8 (~100 MB per pair, ~60–150 ms CPU, 100% offline).
    #[default]
    Fast,
    /// `facebook/nllb-200-distilled-600M` ONNX INT8 (~900 MB, 200 languages, 100% offline).
    HighQuality,
    /// Configured OpenAI-compatible AI Connector (cloud or local Ollama/LM Studio, 0 MB download).
    AiConnector,
}

impl TranslationPreset {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Fast => "fast",
            Self::HighQuality => "high_quality",
            Self::AiConnector => "ai",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "fast" => Some(Self::Fast),
            "high_quality" | "high-quality" | "quality" => Some(Self::HighQuality),
            "ai" | "ai_connector" | "ai-connector" => Some(Self::AiConnector),
            _ => None,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Fast => "Offline Fast (Opus-MT INT8)",
            Self::HighQuality => "Offline High Quality (NLLB-200 INT8)",
            Self::AiConnector => "AI Connector (LLM)",
        }
    }

    pub fn estimated_download_mb(self) -> u32 {
        match self {
            Self::Fast => 100,
            Self::HighQuality => 900,
            Self::AiConnector => 0,
        }
    }

    pub fn subdir_name(self) -> &'static str {
        match self {
            Self::Fast => "fast",
            Self::HighQuality => "high_quality",
            Self::AiConnector => "ai",
        }
    }
}

/// Supported translation target/source language metadata.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LanguageInfo {
    pub code: &'static str,
    pub display_name: &'static str,
    pub nllb_code: &'static str,
}

/// Curated primary language catalog exposed in Settings and the inline target dropdown.
pub const SUPPORTED_LANGUAGES: &[LanguageInfo] = &[
    LanguageInfo {
        code: "id",
        display_name: "Indonesian",
        nllb_code: "ind_Latn",
    },
    LanguageInfo {
        code: "en",
        display_name: "English",
        nllb_code: "eng_Latn",
    },
    LanguageInfo {
        code: "ja",
        display_name: "Japanese",
        nllb_code: "jpn_Jpan",
    },
    LanguageInfo {
        code: "zh",
        display_name: "Chinese (Simplified)",
        nllb_code: "zho_Hans",
    },
    LanguageInfo {
        code: "ko",
        display_name: "Korean",
        nllb_code: "kor_Hang",
    },
    LanguageInfo {
        code: "es",
        display_name: "Spanish",
        nllb_code: "spa_Latn",
    },
    LanguageInfo {
        code: "fr",
        display_name: "French",
        nllb_code: "fra_Latn",
    },
    LanguageInfo {
        code: "de",
        display_name: "German",
        nllb_code: "deu_Latn",
    },
    LanguageInfo {
        code: "ar",
        display_name: "Arabic",
        nllb_code: "arb_Arab",
    },
    LanguageInfo {
        code: "jv",
        display_name: "Javanese",
        nllb_code: "jav_Latn",
    },
    LanguageInfo {
        code: "su",
        display_name: "Sundanese",
        nllb_code: "sun_Latn",
    },
];

/// Default target language when the user has not explicitly configured one yet.
pub const DEFAULT_TARGET_LANG: &str = "id";

/// Looks up a validated language entry by its ISO 639-1 code (case-insensitive).
pub fn find_language(code: &str) -> Option<&'static LanguageInfo> {
    let norm = code.trim();
    SUPPORTED_LANGUAGES
        .iter()
        .find(|lang| lang.code.eq_ignore_ascii_case(norm))
}

/// Validates and normalizes a language code into its canonical lowercase form.
pub fn normalize_language_code(code: &str) -> Option<&'static str> {
    find_language(code).map(|l| l.code)
}

/// Validates translation input text against `FR-34` / `AC-34.4` bounds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TranslationInputError {
    Empty,
    TooLarge,
}

pub fn validate_translation_input(text: &str) -> Result<&str, TranslationInputError> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Err(TranslationInputError::Empty);
    }
    if trimmed.len() > MAX_TRANSLATE_INPUT_BYTES {
        return Err(TranslationInputError::TooLarge);
    }
    Ok(trimmed)
}

/// Splits long text into UTF-8-safe chunks of at most `max_chunk_bytes` while preserving
/// paragraph, newline, sentence, or whitespace boundaries so NMT models (512-token window)
/// can translate texts up to `MAX_TRANSLATE_INPUT_BYTES` (256 KiB) cleanly.
pub fn split_translation_chunks(text: &str, max_chunk_bytes: usize) -> Vec<&str> {
    if text.is_empty() {
        return Vec::new();
    }
    let limit = max_chunk_bytes.max(64);
    if text.len() <= limit {
        return vec![text];
    }

    let mut chunks = Vec::new();
    let mut rest = text;
    while rest.len() > limit {
        // Find largest valid UTF-8 char boundary <= limit.
        let mut cut = limit;
        while cut > 0 && !rest.is_char_boundary(cut) {
            cut -= 1;
        }
        let window = &rest[..cut];

        // Prefer natural boundaries in descending quality order.
        let split_at = window
            .rfind("\n\n")
            .map(|i| i + 2)
            .or_else(|| window.rfind('\n').map(|i| i + 1))
            .or_else(|| {
                window
                    .rfind(". ")
                    .or_else(|| window.rfind("! "))
                    .or_else(|| window.rfind("? "))
                    .map(|i| i + 2)
            })
            .or_else(|| {
                window
                    .char_indices()
                    .rfind(|(_, c)| c.is_whitespace())
                    .map(|(i, ch)| i + ch.len_utf8())
            })
            .filter(|&i| i > 0)
            .unwrap_or(cut);

        let (head, tail) = rest.split_at(split_at);
        if !head.is_empty() {
            chunks.push(head);
        }
        rest = tail;
    }
    if !rest.is_empty() {
        chunks.push(rest);
    }
    chunks
}

/// Resolved source and target language codes for a translation operation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TranslationDirection {
    pub source_lang: &'static str,
    pub target_lang: &'static str,
}

/// Lightweight, deterministic zero-dependency language heuristic (< 0.1 ms)
/// used for Smart Auto-Direction (`AC-34.3`).
pub fn detect_source_language(text: &str) -> &'static str {
    let mut hiragana_katakana = 0usize;
    let mut hangul = 0usize;
    let mut cjk = 0usize;
    let mut arabic = 0usize;

    for ch in text.chars().take(1024) {
        match ch as u32 {
            0x3040..=0x30FF => hiragana_katakana += 1,
            0xAC00..=0xD7AF | 0x1100..=0x11FF => hangul += 1,
            0x4E00..=0x9FFF => cjk += 1,
            0x0600..=0x06FF => arabic += 1,
            _ => {}
        }
    }

    if hiragana_katakana >= 2 {
        return "ja";
    }
    if hangul >= 2 {
        return "ko";
    }
    if cjk >= 2 {
        return "zh";
    }
    if arabic >= 2 {
        return "ar";
    }

    // Latin-script high-frequency stopword scoring (Indonesian vs English vs ES/FR/DE).
    let mut id_score = 0usize;
    let mut en_score = 0usize;
    let mut es_score = 0usize;
    let mut fr_score = 0usize;
    let mut de_score = 0usize;

    for raw in text.split(|c: char| !c.is_alphabetic()).take(128) {
        if raw.len() < 2 {
            continue;
        }
        let w = raw.to_ascii_lowercase();
        match w.as_str() {
            "yang" | "dan" | "untuk" | "dengan" | "tidak" | "ini" | "itu" | "dari" | "pada"
            | "adalah" | "saya" | "kamu" | "anda" | "bisa" | "akan" | "sudah" | "atau" | "juga"
            | "ada" | "ke" | "di" | "nya" | "karena" | "tapi" | "kalau" => id_score += 1,
            "the" | "and" | "for" | "with" | "not" | "this" | "that" | "from" | "are" | "was"
            | "were" | "have" | "has" | "will" | "can" | "you" | "your" | "about" | "into"
            | "please" | "would" | "should" => en_score += 1,
            "el" | "la" | "los" | "las" | "para" | "por" | "con" | "una" | "que" | "pero"
            | "como" => es_score += 1,
            "le" | "les" | "des" | "une" | "pour" | "avec" | "dans" | "est" | "pas" | "mais" => {
                fr_score += 1
            }
            "der" | "die" | "das" | "und" | "nicht" | "mit" | "ist" | "ein" | "eine" | "auf" => {
                de_score += 1
            }
            _ => {}
        }
    }

    let scores = [
        ("id", id_score),
        ("en", en_score),
        ("es", es_score),
        ("fr", fr_score),
        ("de", de_score),
    ];
    let best = scores
        .iter()
        .copied()
        .max_by_key(|(_, s)| *s)
        .unwrap_or(("en", 0));

    if best.1 > 0 { best.0 } else { "en" }
}

/// Resolves source and target language using Smart Auto-Direction (`AC-34.3`):
/// - If `explicit_target` is provided and valid, always honor it.
/// - Otherwise target `default_target_lang`; if detected source already equals
///   `default_target_lang`, automatically flip target to `"en"` (or `"id"` when
///   `default_target_lang == "en"`).
pub fn resolve_translation_direction(
    text: &str,
    default_target_lang: &str,
    explicit_target: Option<&str>,
) -> Option<TranslationDirection> {
    let source = detect_source_language(text);
    if let Some(raw_target) = explicit_target {
        let target = normalize_language_code(raw_target)?;
        return Some(TranslationDirection {
            source_lang: source,
            target_lang: target,
        });
    }

    let default_target =
        normalize_language_code(default_target_lang).unwrap_or(DEFAULT_TARGET_LANG);
    let target = if source == default_target {
        if default_target == "en" { "id" } else { "en" }
    } else {
        default_target
    };

    Some(TranslationDirection {
        source_lang: source,
        target_lang: target,
    })
}

/// Expected model subdirectory name for a preset and direction (`Fast` uses per-pair folders,
/// `HighQuality` uses one shared `nllb-200-distilled-600M` folder).
pub fn model_pack_key(preset: TranslationPreset, source_lang: &str, target_lang: &str) -> String {
    match preset {
        TranslationPreset::Fast => format!("opus-mt-{source_lang}-{target_lang}"),
        TranslationPreset::HighQuality => "nllb-200-distilled-600M".to_owned(),
        TranslationPreset::AiConnector => "ai-connector".to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preset_parsing_and_metadata() {
        assert_eq!(
            TranslationPreset::parse("fast"),
            Some(TranslationPreset::Fast)
        );
        assert_eq!(
            TranslationPreset::parse("HIGH_QUALITY"),
            Some(TranslationPreset::HighQuality)
        );
        assert_eq!(
            TranslationPreset::parse("ai"),
            Some(TranslationPreset::AiConnector)
        );
        assert_eq!(TranslationPreset::parse("invalid"), None);
        assert!(TranslationPreset::Fast.estimated_download_mb() <= 100);
        assert!(TranslationPreset::HighQuality.estimated_download_mb() >= 500);
        assert_eq!(TranslationPreset::AiConnector.estimated_download_mb(), 0);
    }

    #[test]
    fn input_bounds_reject_empty_and_oversized() {
        assert_eq!(
            validate_translation_input("   \n\t "),
            Err(TranslationInputError::Empty)
        );
        let ok = "a".repeat(MAX_TRANSLATE_INPUT_BYTES);
        assert!(validate_translation_input(&ok).is_ok());
        let too_big = "a".repeat(MAX_TRANSLATE_INPUT_BYTES + 1);
        assert_eq!(
            validate_translation_input(&too_big),
            Err(TranslationInputError::TooLarge)
        );
    }

    #[test]
    fn chunks_long_utf8_text_losslessly_above_4kb() {
        let para = "Hello world, this is a realistic paragraph with emoji 🚀 and UTF-8 café.\n\n";
        let big = para.repeat(120); // ~9 KB (> 4 KB, < 64 KB)
        assert!(big.len() > 4_096 && big.len() < MAX_TRANSLATE_INPUT_BYTES);
        assert!(validate_translation_input(&big).is_ok());

        let chunks = split_translation_chunks(&big, MAX_TRANSLATE_CHUNK_BYTES);
        assert!(chunks.len() > 1);
        for chunk in &chunks {
            assert!(chunk.len() <= MAX_TRANSLATE_CHUNK_BYTES);
        }
        assert_eq!(chunks.concat(), big);
    }

    #[test]
    fn smart_direction_flips_when_source_matches_default_target() {
        let dir_en_to_id = resolve_translation_direction(
            "Please review this pull request before merging.",
            "id",
            None,
        )
        .expect("direction");
        assert_eq!(dir_en_to_id.source_lang, "en");
        assert_eq!(dir_en_to_id.target_lang, "id");

        let dir_id_to_en = resolve_translation_direction(
            "Tolong periksa kode ini sebelum kita rilis untuk pengguna.",
            "id",
            None,
        )
        .expect("direction");
        assert_eq!(dir_id_to_en.source_lang, "id");
        assert_eq!(dir_id_to_en.target_lang, "en");

        let dir_ja_to_id = resolve_translation_direction("こんにちは世界、元気ですか", "id", None)
            .expect("direction");
        assert_eq!(dir_ja_to_id.source_lang, "ja");
        assert_eq!(dir_ja_to_id.target_lang, "id");
    }

    #[test]
    fn explicit_target_override_and_validation() {
        let dir = resolve_translation_direction("Hello world", "id", Some("ja")).expect("ja");
        assert_eq!(dir.target_lang, "ja");
        assert_eq!(
            resolve_translation_direction("Hello world", "id", Some("xx-invalid")),
            None
        );
    }

    #[test]
    fn chunking_handles_multibyte_whitespace_without_panicking() {
        let s = format!("{}harga\u{00A0}Rp\u{00A0}100.000", "a".repeat(250));
        let chunks = split_translation_chunks(&s, 260);
        assert_eq!(chunks.concat(), s);
    }
}
