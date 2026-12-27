//! On-demand OpenAI-compatible AI client delegating all HTTP egress to `clipvaz-daemon`
//! (`Request::EgressAiPost` → `egress.rs`). Zero WinHTTP or network dependencies in `clipvaz-ui`.

use clipvaz_core::ai_adapter::{
    AiAction, AiError, AiProviderPreset, AiRequestConfig, build_chat_completion_body,
    build_translate_completion_body, parse_chat_completion_response,
};

use crate::ipc_client::{ClientError, DaemonClient};

/// User-configured optional AI Adapter settings (strictly disabled by default).
#[derive(Debug, Clone)]
pub struct AiSettings {
    pub enabled: bool,
    pub provider: AiProviderPreset,
    pub endpoint_url: String,
    pub api_key: String,
    pub model: String,
}

impl Default for AiSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            provider: AiProviderPreset::OpenAi,
            endpoint_url: AiProviderPreset::OpenAi.default_base_url().to_owned(),
            api_key: String::new(),
            model: AiProviderPreset::OpenAi.default_model().to_owned(),
        }
    }
}

/// Executes a single on-demand AI transformation via daemon egress (always call on a worker thread).
pub fn execute_ai_action(
    instance_key: &str,
    settings: &AiSettings,
    action: AiAction,
    text: &str,
    is_sensitive: bool,
) -> Result<String, AiError> {
    let cfg = AiRequestConfig {
        enabled: settings.enabled,
        provider: settings.provider,
        endpoint_url: &settings.endpoint_url,
        api_key: &settings.api_key,
        model: &settings.model,
    };
    let body = build_chat_completion_body(&cfg, action, text, is_sensitive)?;
    send_daemon_completion(instance_key, settings, &body)
}

/// Executes an on-demand AI translation into any target language via daemon egress.
pub fn execute_ai_translate(
    instance_key: &str,
    settings: &AiSettings,
    target_lang_name: &str,
    text: &str,
    is_sensitive: bool,
) -> Result<String, AiError> {
    let cfg = AiRequestConfig {
        enabled: settings.enabled,
        provider: settings.provider,
        endpoint_url: &settings.endpoint_url,
        api_key: &settings.api_key,
        model: &settings.model,
    };
    let body = build_translate_completion_body(&cfg, target_lang_name, text, is_sensitive)?;
    send_daemon_completion(instance_key, settings, &body)
}

fn send_daemon_completion(
    instance_key: &str,
    settings: &AiSettings,
    body: &str,
) -> Result<String, AiError> {
    let trimmed_key = settings.api_key.trim();
    if trimmed_key.bytes().any(|b| b < 0x20 || b == 0x7f) {
        return Err(AiError::InvalidEndpoint);
    }
    let allow_private = settings.provider == AiProviderPreset::OllamaLocal;
    let mut client = DaemonClient::connect(instance_key).map_err(|_| AiError::HttpError(0))?;
    let (status_code, resp_bytes) = client
        .egress_ai_post(
            settings.endpoint_url.trim(),
            trimmed_key,
            body,
            allow_private,
        )
        .map_err(|err| match err {
            ClientError::Wire(_) => AiError::InvalidEndpoint,
            _ => AiError::HttpError(0),
        })?;
    if !(200..300).contains(&status_code) {
        return Err(AiError::HttpError(status_code));
    }
    let raw_json = String::from_utf8_lossy(&resp_bytes);
    parse_chat_completion_response(&raw_json)
}
