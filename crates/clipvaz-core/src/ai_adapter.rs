//! Optional OpenAI-compatible AI Adapter protocol & safety guardrails (`clipvaz-core`).
//! Zero network I/O here — strictly pure prompt/JSON building, response parsing, and
//! defense-in-depth blocking of sensitive or oversized items.

pub const MAX_AI_INPUT_BYTES: usize = 16 * 1024;

/// Built-in OpenAI-compatible provider presets.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AiProviderPreset {
    OpenAi,
    Gemini,
    Groq,
    OpenRouter,
    OllamaLocal,
    Custom,
}

impl AiProviderPreset {
    pub fn default_base_url(self) -> &'static str {
        match self {
            Self::OpenAi => "https://api.openai.com/v1/chat/completions",
            Self::Gemini => {
                "https://generativelanguage.googleapis.com/v1beta/openai/chat/completions"
            }
            Self::Groq => "https://api.groq.com/openai/v1/chat/completions",
            Self::OpenRouter => "https://openrouter.ai/api/v1/chat/completions",
            Self::OllamaLocal => "http://127.0.0.1:11434/v1/chat/completions",
            Self::Custom => "",
        }
    }

    pub fn default_model(self) -> &'static str {
        match self {
            Self::OpenAi => "gpt-4o-mini",
            Self::Gemini => "gemini-2.5-flash",
            Self::Groq => "llama-3.3-70b-versatile",
            Self::OpenRouter => "openai/gpt-4o-mini",
            Self::OllamaLocal => "llama3.2",
            Self::Custom => "gpt-4o-mini",
        }
    }

    pub fn requires_api_key(self) -> bool {
        !matches!(self, Self::OllamaLocal)
    }
}

/// Supported on-demand AI text transformations.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AiAction {
    Rewrite,
    Summary,
    MakeShort,
    MakeLong,
    ToneProfessional,
    ToneCasual,
    TranslateEnglish,
    TranslateIndonesian,
}

impl AiAction {
    pub fn system_prompt(self) -> &'static str {
        match self {
            Self::Rewrite => {
                "Rewrite the user's text clearly while preserving its exact meaning and language. Output ONLY the rewritten text."
            }
            Self::Summary => {
                "Summarize the user's text concisely in the same language. Output ONLY the summary."
            }
            Self::MakeShort => {
                "Shorten the user's text to its essential point in the same language. Output ONLY the shortened text."
            }
            Self::MakeLong => {
                "Expand the user's text slightly with clearer detail in the same language. Output ONLY the expanded text."
            }
            Self::ToneProfessional => {
                "Rewrite the user's text in a polite, professional tone in the same language. Output ONLY the rewritten text."
            }
            Self::ToneCasual => {
                "Rewrite the user's text in a friendly, casual tone in the same language. Output ONLY the rewritten text."
            }
            Self::TranslateEnglish => {
                "Translate the user's text into natural English. Output ONLY the translation."
            }
            Self::TranslateIndonesian => {
                "Translate the user's text into natural Indonesian. Output ONLY the translation."
            }
        }
    }
}

/// Errors returned before or after calling an AI endpoint.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AiError {
    Disabled,
    SensitiveBlocked,
    EmptyInput,
    InputTooLarge,
    MissingApiKey,
    InvalidEndpoint,
    HttpError(u16),
    InvalidResponse,
}

/// Connection & auth configuration for building an OpenAI-compatible request.
#[derive(Debug, Clone, Copy)]
pub struct AiRequestConfig<'a> {
    pub enabled: bool,
    pub provider: AiProviderPreset,
    pub endpoint_url: &'a str,
    pub api_key: &'a str,
    pub model: &'a str,
}

/// Validates input safety and builds the JSON request body for `/v1/chat/completions`.
pub fn build_chat_completion_body(
    cfg: &AiRequestConfig<'_>,
    action: AiAction,
    text: &str,
    is_sensitive: bool,
) -> Result<String, AiError> {
    build_chat_completion_with_prompt(cfg, action.system_prompt(), text, is_sensitive)
}

/// Validates input safety and builds a translation request body for any target language name.
pub fn build_translate_completion_body(
    cfg: &AiRequestConfig<'_>,
    target_lang_name: &str,
    text: &str,
    is_sensitive: bool,
) -> Result<String, AiError> {
    let prompt = format!(
        "Translate the user's text into natural {target_lang_name}. Output ONLY the translation."
    );
    build_chat_completion_with_prompt(cfg, &prompt, text, is_sensitive)
}

fn build_chat_completion_with_prompt(
    cfg: &AiRequestConfig<'_>,
    system_prompt: &str,
    text: &str,
    is_sensitive: bool,
) -> Result<String, AiError> {
    if !cfg.enabled {
        return Err(AiError::Disabled);
    }
    if is_sensitive {
        return Err(AiError::SensitiveBlocked);
    }
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Err(AiError::EmptyInput);
    }
    if trimmed.len() > MAX_AI_INPUT_BYTES {
        return Err(AiError::InputTooLarge);
    }
    let url = cfg.endpoint_url.trim();
    let Some((secure, host, _, _)) = crate::link_preview::parse_http_url(url) else {
        return Err(AiError::InvalidEndpoint);
    };
    let is_local_http = !secure && matches!(host.as_str(), "127.0.0.1" | "localhost");
    if !secure && !is_local_http {
        return Err(AiError::InvalidEndpoint);
    }
    if cfg.provider.requires_api_key() && cfg.api_key.trim().is_empty() {
        return Err(AiError::MissingApiKey);
    }
    let mdl = if cfg.model.trim().is_empty() {
        cfg.provider.default_model()
    } else {
        cfg.model.trim()
    };
    Ok(format!(
        r#"{{"model":{},"temperature":0.3,"messages":[{{"role":"system","content":{}}},{{"role":"user","content":{}}}]}}"#,
        json_escape(mdl),
        json_escape(system_prompt),
        json_escape(trimmed),
    ))
}

/// Extracts `choices[0].message.content` from a standard OpenAI-compatible JSON response.
pub fn parse_chat_completion_response(raw_json: &str) -> Result<String, AiError> {
    let choices_val = crate::json_mini::find_object_field_value(raw_json, "choices")
        .ok_or(AiError::InvalidResponse)?;
    let arr_open = choices_val.find('[').ok_or(AiError::InvalidResponse)?;
    let obj_rel = choices_val[arr_open + 1..]
        .find('{')
        .ok_or(AiError::InvalidResponse)?;
    let obj_start = arr_open + 1 + obj_rel;
    let obj_end = crate::json_mini::find_matching_delim(choices_val, obj_start, b'{', b'}')
        .ok_or(AiError::InvalidResponse)?;
    let msg_val =
        crate::json_mini::find_object_field_value(&choices_val[obj_start..=obj_end], "message")
            .ok_or(AiError::InvalidResponse)?;
    let content_val = crate::json_mini::find_object_field_value(msg_val, "content")
        .ok_or(AiError::InvalidResponse)?;
    let (out, _) =
        crate::json_mini::parse_json_string_at(content_val, 0).ok_or(AiError::InvalidResponse)?;
    let res = out.trim().to_owned();
    if res.is_empty() {
        Err(AiError::InvalidResponse)
    } else {
        Ok(res)
    }
}

fn json_escape(s: &str) -> String {
    crate::dev_tools::json_string_escape(s)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blocks_disabled_sensitive_empty_oversized_and_insecure_http() {
        let url = AiProviderPreset::OpenAi.default_base_url();
        let disabled_cfg = AiRequestConfig {
            enabled: false,
            provider: AiProviderPreset::OpenAi,
            endpoint_url: url,
            api_key: "k",
            model: "",
        };
        assert_eq!(
            build_chat_completion_body(&disabled_cfg, AiAction::Rewrite, "hi", false),
            Err(AiError::Disabled)
        );
        let enabled_cfg = AiRequestConfig {
            enabled: true,
            ..disabled_cfg
        };
        assert_eq!(
            build_chat_completion_body(&enabled_cfg, AiAction::Rewrite, "sk-secret", true),
            Err(AiError::SensitiveBlocked)
        );
        let evil_cfg = AiRequestConfig {
            enabled: true,
            provider: AiProviderPreset::Custom,
            endpoint_url: "http://evil.example.com/v1",
            api_key: "k",
            model: "",
        };
        assert_eq!(
            build_chat_completion_body(&evil_cfg, AiAction::Rewrite, "hi", false),
            Err(AiError::InvalidEndpoint)
        );
        // Local Ollama allowed without API key
        let ollama_cfg = AiRequestConfig {
            enabled: true,
            provider: AiProviderPreset::OllamaLocal,
            endpoint_url: AiProviderPreset::OllamaLocal.default_base_url(),
            api_key: "",
            model: "",
        };
        let ok =
            build_chat_completion_body(&ollama_cfg, AiAction::Summary, "Long meeting notes", false)
                .expect("ollama ok");
        assert!(ok.contains("\"model\":\"llama3.2\""));
    }

    #[test]
    fn parses_openai_chat_completion_content() {
        let resp = r#"{"id":"1","choices":[{"message":{"role":"assistant","content":"Halo dunia!\nBaris \"kedua\""}}]}"#;
        let parsed = parse_chat_completion_response(resp).expect("parsed");
        assert_eq!(parsed, "Halo dunia!\nBaris \"kedua\"");
    }

    #[test]
    fn ignores_earlier_content_field_and_decodes_utf16_surrogates() {
        let resp = r#"{"meta":{"content":"wrong"},"choices":[{"message":{"role":"assistant","content":"Hi \uD83D\uDE00!"}}]}"#;
        let parsed = parse_chat_completion_response(resp).expect("parsed");
        assert_eq!(parsed, "Hi 😀!");
    }
}
