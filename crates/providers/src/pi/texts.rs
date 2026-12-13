//! The English texts of the `sourceText(...)` keys of the Pi client (`packages/i18n/src/messages/en`), as
//! `acp_opencode.rs` keeps its own.

pub const KEY_PROVIDER_REFUSED: &str =
    "{provider} refused the saved API key. Replace or remove the key in Settings, then try again.";
pub const KEY_PROVIDER_NO_BALANCE: &str =
    "The {provider} account of the saved API key has no balance. Add credit to the account, then try again.";
pub const KEY_PROVIDER_LOW_CREDIT: &str = "The {provider} account of the saved API key does not have enough credit for a reply from this model. Add credit to the account, or select a different model, then try again.";
pub const MODEL_SERVICE_REFUSED: &str =
    "The model service refused the request. Select a different model, or check your access to this model at the service.";
pub const MODEL_SERVICE_REFUSED_REASON: &str = "The model service refused the request: {reason}. Select a different model, or check your access to this model at the service.";
pub const CONTEXT_TOO_SMALL: &str = "This chat does not fit in the model's context window. In Ollama or LM Studio, load the model with a larger context length, and enter the same window in its CodeBot provider settings. Or choose a larger model.";
pub const PI_STOPPED: &str = "Pi is not running. Connect Pi and try again.";
pub const PI_SESSION_MISSING: &str = "The Pi session file is not available on this computer.";
pub const PI_RESUME_CANCELLED: &str = "Pi cancelled the session resume. Try again.";
pub const PI_SESSION_BUSY: &str = "Wait for the current Pi turn to finish.";
pub const PI_SESSION_IDENTITY: &str = "Pi returned a different session. The saved session was not replaced.";
pub const PI_EXTENSION_FAILED: &str =
    "Pi stopped because it could not load an extension. Remove or update this extension, then try again. {detail}";
pub const PI_THREAD_STOPPED: &str = "Pi stopped unexpectedly before it finished this turn. Send a message to continue.";
pub const PI_MODEL_INVALID: &str = "Select a Pi model that includes its provider.";
pub const PI_TOOL_INVALID: &str = "The tool returned an invalid result.";
pub const MODEL_IMAGE_UNSUPPORTED: &str =
    "The model of this step cannot read pictures. Choose a model that can, or remove the picture connection.";
pub const STEER_TURN_CHANGED: &str = "The active turn changed before this message could be steered.";
pub const TURN_STALLED: &str =
    "{provider} stopped responding, so CodeBot ended this turn. Send the message again, or choose another model.";
pub const CONFIRM_CONTINUE: &str = "Continue";
pub const CONFIRM_CANCEL: &str = "Cancel";

/// `sourceText(key, params)`: each `{name}` of the template takes its value, in one pass.
pub fn with(template: &str, params: &[(&str, &str)]) -> String {
    let mut text = String::with_capacity(template.len());
    let mut rest = template;
    while let Some(open) = rest.find('{') {
        text.push_str(&rest[..open]);
        let after = &rest[open + 1..];
        let value = after
            .find('}')
            .and_then(|close| params.iter().find(|(name, _)| *name == &after[..close]).map(|(_, value)| (close, *value)));
        match value {
            Some((close, value)) => {
                text.push_str(value);
                rest = &after[close + 1..];
            }
            None => {
                text.push('{');
                rest = after;
            }
        }
    }
    text.push_str(rest);
    text
}

/// `agentProviderName(provider)` of the Pi providers.
pub fn provider_name(provider: &str) -> &'static str {
    match provider {
        "inception" => "Inception",
        "deepseek" => "DeepSeek",
        "openrouter" => "OpenRouter",
        _ => "Pi",
    }
}
