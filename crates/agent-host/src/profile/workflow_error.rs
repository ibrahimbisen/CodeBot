//! `workflowGenerationError` and `workflowMediaError` of `src/backend/agent/workflow-generation-error.ts`: why the model
//! step of a workflow did not answer, for the person who reads the run.
use super::generation::GenerationFailure;
use crate::engine_routes::user_errors::is_fixed_source_text;
use crate::providers::diagnostics::{is_balance_diagnostic, is_plan_limit_diagnostic};
use crate::providers::drivers::provider_name;
use crate::texts::{Param, text, text_with};
use codebot_runtime::provider_errors::classify_failure_text;
use fancy_regex::Regex;
use std::sync::LazyLock;

/// `PROVIDER_REASON_LIMIT`.
const REASON_LIMIT: usize = 300;

/// `text.replace(/^(?:[A-Za-z]*Error:\s*)+/u, "")`.
static ERROR_NAMES: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^(?:[A-Za-z]*Error:\s*)+").expect("the pattern is valid"));

/// `workflowGenerationError(cause, provider, redact)`.
pub fn generation_error(failure: &GenerationFailure, provider: &str, redact: &dyn Fn(&str) -> String) -> String {
    let message = failure.message();
    if [text("error.workflow.modelImageUnsupported"), text("error.workflow.modelImageType")].iter().any(|own| own == message) {
        return message.to_string();
    }
    if let Some(known) = provider_error(failure, provider, "error.workflow.modelTimedOut") {
        return known;
    }
    if message == text("error.agent.profileToolUse") {
        return text("error.workflow.modelToolUse");
    }
    let refused = message == text("error.agent.profileFailed");
    let own = is_fixed_source_text(message);
    let said = failure.said().or_else(|| (!own).then_some(message));
    let reason = said.filter(|_| refused || !own).and_then(|said| provider_reason(said, redact));
    if let Some(refusal) = said.and_then(|said| provider_refusal(said, reason.as_deref())) {
        return refusal;
    }
    match reason {
        Some(reason) => text_with("error.workflow.providerRefused", &[("reason", Param::Text(&reason))]),
        None => text("error.workflow.modelFailed"),
    }
}

/// `workflowMediaError(cause, provider)`.
pub fn media_error(failure: &GenerationFailure, provider: &str) -> String {
    if failure.message() == text("error.agent.profileTimedOut") {
        return text("error.workflow.mediaFailed");
    }
    provider_error(failure, provider, "error.workflow.mediaFailed").unwrap_or_else(|| text("error.workflow.mediaFailed"))
}

/// `workflowProviderError(failure, provider, timedOut)`.
fn provider_error(failure: &GenerationFailure, provider: &str, timed_out: &str) -> Option<String> {
    let cause = failure.said().map(classify_failure_text).filter(|cause| *cause != "unknown");
    Some(match cause.unwrap_or_else(|| classify_failure_text(failure.message())) {
        "authentication" => text_with("error.provider.signInExpired", &[("provider", Param::Text(provider_name(provider)))]),
        "model_not_found" => text("error.workflow.modelUnavailable"),
        "rate_limit" | "provider_unavailable" => text("error.workflow.providerBusy"),
        "network" => text("error.workflow.providerOffline"),
        "timeout" => text(timed_out),
        _ => return None,
    })
}

/// `providerRefusal(failure, reason)`.
fn provider_refusal(said: &str, reason: Option<&str>) -> Option<String> {
    let with_reason = |key: &str, plain: &str| match reason {
        Some(reason) => text_with(key, &[("reason", Param::Text(reason))]),
        None => text(plain),
    };
    Some(match classify_failure_text(said) {
        "billing" => text("error.workflow.providerBilling"),
        "usage_limit" if is_balance_diagnostic(said) && !is_plan_limit_diagnostic(said) => text("error.workflow.providerBilling"),
        "usage_limit" => text("error.provider.usageLimitReached"),
        "permission" => with_reason("error.workflow.modelRefusedReason", "error.workflow.modelRefused"),
        "content_blocked" => text("error.workflow.contentBlocked"),
        "context_too_long" => text("error.workflow.inputTooLong"),
        "invalid_request" => with_reason("error.workflow.requestRefusedReason", "error.workflow.requestRefused"),
        _ => return None,
    })
}

/// `providerReason(failure, redact)`.
fn provider_reason(said: &str, redact: &dyn Fn(&str) -> String) -> Option<String> {
    let line = redact(said).split_whitespace().collect::<Vec<_>>().join(" ");
    let line = ERROR_NAMES.replace(&line, "").into_owned();
    if line.is_empty() || is_fixed_source_text(&line) {
        return None;
    }
    Some(shortened(&line, REASON_LIMIT))
}

/// At most `limit` characters; a longer text ends with `…`.
pub fn shortened(value: &str, limit: usize) -> String {
    if value.chars().count() <= limit {
        return value.to_string();
    }
    value.chars().take(limit - 1).chain(['…']).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn failed(said: &str) -> GenerationFailure {
        GenerationFailure::Refused { message: text("error.agent.profileFailed"), said: said.into() }
    }

    fn shown(failure: &GenerationFailure) -> String {
        generation_error(failure, "claude", &|said| said.replace("hunter2", "[secret]"))
    }

    fn with_reason(key: &str, reason: &str) -> String {
        text_with(key, &[("reason", Param::Text(reason))])
    }

    #[test]
    fn a_failed_model_step_says_why() {
        assert_eq!(shown(&failed("The fake model failed.")), with_reason("error.workflow.providerRefused", "The fake model failed."));
        assert_eq!(shown(&failed("Payment required: your credits balance is too low.")), text("error.workflow.providerBilling"));
        assert_eq!(shown(&failed("401 Unauthorized")), text_with("error.provider.signInExpired", &[("provider", Param::Text("Claude"))]));
        assert_eq!(shown(&failed("model not found: x")), text("error.workflow.modelUnavailable"));
        assert_eq!(shown(&failed("503 Service Unavailable")), text("error.workflow.providerBusy"));
        assert_eq!(shown(&failed("fetch failed")), text("error.workflow.providerOffline"));
        assert_eq!(shown(&failed("Prompt is too long")), text("error.workflow.inputTooLong"));
        assert_eq!(shown(&failed("Error: Error: bad  key hunter2")), with_reason("error.workflow.providerRefused", "bad key [secret]"));
        assert_eq!(shown(&failed("HTTP 400: no tools")), with_reason("error.workflow.requestRefusedReason", "HTTP 400: no tools"));
        let long = shown(&failed(&"x".repeat(400)));
        assert_eq!(long, with_reason("error.workflow.providerRefused", &format!("{}…", "x".repeat(299))));
    }

    #[test]
    fn the_texts_of_the_profile_generation_do_not_reach_a_workflow() {
        let plain = |key: &str| shown(&GenerationFailure::failed(key));
        assert_eq!(plain("error.agent.profileFailed"), text("error.workflow.modelFailed"));
        assert_eq!(plain("error.agent.profileTimedOut"), text("error.workflow.modelTimedOut"));
        assert_eq!(plain("error.agent.profileToolUse"), text("error.workflow.modelToolUse"));
        assert_eq!(plain("error.agent.profileDisconnected"), text("error.workflow.modelFailed"));
        assert_eq!(plain("error.workflow.modelImageUnsupported"), text("error.workflow.modelImageUnsupported"));
        let refused = GenerationFailure::Failed("Unsupported parameter: effort".into());
        assert_eq!(shown(&refused), with_reason("error.workflow.providerRefused", "Unsupported parameter: effort"));
    }

    #[test]
    fn a_failed_picture_step_says_what_the_provider_said_about_the_account() {
        assert_eq!(media_error(&GenerationFailure::failed("error.agent.profileTimedOut"), "codex"), text("error.workflow.mediaFailed"));
        assert_eq!(media_error(&failed("fetch failed"), "codex"), text("error.workflow.providerOffline"));
        assert_eq!(media_error(&failed("Something else."), "codex"), text("error.workflow.mediaFailed"));
    }
}
