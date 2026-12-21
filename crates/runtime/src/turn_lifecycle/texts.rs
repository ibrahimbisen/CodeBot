//! Fixed texts and provider facts that the turn loop needs: the English `sourceText` templates of the keys it uses,
//! the provider descriptor fields it reads (`displayName`, `reportsUsage`), `providerResetDelayMs`, the empty case of
//! `userErrorMessage(message, "")` and `noResultNote`. The whole-turn recorder writes the TS values of all of them
//! into the fixture (`texts`, `providers`, `resetDelays`, `userTexts`), and `tests/turn_lifecycle.rs` compares.
use super::util::{ga, gs, parse_any_iso};
use crate::js_text::{js_regex, js_trim, utf16_head};
use fancy_regex::Regex;
use serde_json::Value;
use std::sync::OnceLock;

/// The English templates of every `sourceText` key the turn loop shows.
pub const SOURCE_TEXTS: &[(&str, &str)] = &[
    ("error.agent.answerCutOff", "The agent stopped before it finished its answer, so the answer is not complete. Send the message again."),
    ("error.provider.acpNoAnswer", "{provider} ended the turn with no answer. Send the message again, or start a new chat."),
    ("error.provider.channelNoAnswer", "{provider} ended the turn with no answer. In the channel, click Try again to run the task again, or Reassign to give it to another member."),
    ("error.provider.commandNoAnswer", "{provider} ran {command} and showed no result. CodeBot cannot show the output of this command. Run it in a terminal, or send a normal message."),
    ("error.provider.teammateResultsNoAnswer", "{provider} received the results from its teammates, then ended the turn with no answer. Ask the agent to continue."),
    ("error.provider.noAnswerAfterSteps", "{provider} did some steps, then ended the turn with no answer. Ask the agent what it did before you send the same request again."),
    ("error.agent.compactionConnectionLost", "The connection stopped while the agent compacted its context, so the task stopped. Check your internet connection, then send a message to continue."),
    (
        "error.agent.compactionConnectionLostAddress",
        "The connection stopped while the agent compacted its context, so the task stopped. Check your internet connection. Also make sure that {variable} under Variables in the {provider} settings is the API address of your model service, which often ends in /v1. Then send a message.",
    ),
    (
        "error.agent.compactionLoopStopped",
        "{provider} compacted the context again and again, and each time it stayed too full to continue, so CodeBot stopped this turn. Turn off the MCP servers or computer use that this agent does not need, then send a message. If you or the agent changed when {provider} compacts, undo that change.",
    ),
    ("error.backend.providerModelAtCapacity", "The model is at capacity. The provider tries again in a few minutes. To continue now, stop the turn and choose a different model."),
    ("error.backend.providerRetrying", "The provider failed this request {attempts} times and tries again. If the agent does not continue, stop the turn."),
    (
        "error.backend.providerRetryingLargeContext",
        "The provider failed this request {attempts} times and tries again. This chat uses {percent}% of the model's context window. If the agent does not continue, stop the turn: CodeBot then compacts the chat before the next message.",
    ),
    (
        "error.provider.codexAccountSettingsUnreadable",
        "Codex could not load the settings of your ChatGPT account, so the agent stopped. Try again. If it stops again, select Reconnect for ChatGPT in Server settings \u{2192} Providers.",
    ),
    (
        "error.agent.backupModelsOnlyHaiku",
        "The automatic backup does not use Haiku, and no other backup model can take over now. The work waits for the reset. To continue now, choose another model, or add a backup model from another provider or another account.",
    ),
    (
        "error.agent.backupModelsAtLimit",
        "No backup model can take over now: each one reached its usage limit or failed a short time ago. Models of one account can share one limit. To continue now, add a backup model from another provider or another account, or wait for the reset.",
    ),
    (
        "error.backend.mcpAppAutoReview",
        "This ChatGPT app does not run when the agent has Ask first or Full access. The app needs the automatic approval review of Codex, which CodeBot does not support yet. You can try Workspace only for Access in the agent settings, then ask the agent again.",
    ),
    ("error.provider.signInExpired", "Your {provider} sign-in expired. Sign in again to continue."),
    (
        "error.provider.codexSafetyBlocked",
        "{provider} blocked this message because of its safety rules: {reason} The agent does not see this message now, so it does not stop your next messages. Send your request again with different words.",
    ),
    ("error.provider.codexSafetyBlockedKept", "{provider} blocked this message because of its safety rules: {reason} If {provider} also blocks your next messages, start a new chat."),
    ("status.agent.compactionContinues", "The connection stopped while the agent compacted its context. The agent continues."),
    ("status.agent.providerExitContinues", "The agent stopped before it finished its answer. The agent continues."),
    ("status.agent.planContinues", "The plan has open steps. The agent continues ({current} of {limit})."),
    ("status.agent.nextStepContinues", "The agent stopped before its next step. It continues ({current} of {limit})."),
    ("status.agent.planStopped", "The agent stopped with open steps in its plan. Send a message to continue."),
    ("status.agent.continuationLimitReached", "The agent stopped before the request was done. It cannot continue by itself again. Send a message to continue."),
    ("status.agent.toolResultReviewing", "Reviewing the latest tool result\u{2026}"),
    ("status.agent.instructionsChanged", "Updated its instructions"),
    ("error.backend.videoGenerationNoVideo", "Video generation did not return a video."),
    ("error.backend.videoGenerationInterrupted", "Video generation was interrupted."),
    // the delivery start of the drain scheduler
    ("error.agent.endpointRemoved", "The endpoint this agent used was removed. Choose another model for it."),
    ("error.backend.turnNotStarted", "The provider did not start this turn."),
    (
        "error.backend.turnStartUnconfirmed",
        "{provider} did not confirm in time that it started this message. CodeBot does not send it again, so the work does not run twice. CodeBot waits up to 5 minutes for the agent to start.",
    ),
    ("error.backend.turnStartAbandoned", "The agent did not start this message in 5 minutes. Send the message again."),
    ("error.backend.threadArchived", "This thread is archived. Restore it to send a message."),
    ("error.provider.stoppedBeforeStart", "{provider} stopped before this message started. Send the message again."),
    (
        "error.provider.sessionStartTimedOut",
        "{provider} did not open a new chat in time, so this message did not start. On the computer that runs CodeBot, open Providers, select {provider} and click Restart. Then try again.",
    ),
    (
        "error.provider.sessionResumeTimedOut",
        "{provider} did not open this chat in time, so this message did not start. On the computer that runs CodeBot, open Providers, select {provider} and click Restart. Then try again.",
    ),
    (
        "error.provider.codexThreadInUse",
        "Another Codex app has this chat open, such as the Codex desktop app, the Codex CLI or an IDE extension. Only one app at a time can write to a Codex chat. Close the chat in that app, then send your message again.",
    ),
];

/// `sourceText(key, params)`: the template with each `{name}` replaced. A key without a template comes back as is.
pub fn source_text(key: &str, params: &[(&str, &str)]) -> String {
    let Some(template) = SOURCE_TEXTS.iter().find(|(k, _)| *k == key).map(|(_, t)| *t) else { return key.to_string() };
    interpolate(template, params)
}

fn interpolate(template: &str, params: &[(&str, &str)]) -> String {
    let mut out = String::with_capacity(template.len());
    let mut rest = template;
    while let Some(open) = rest.find('{') {
        out.push_str(&rest[..open]);
        let after = &rest[open + 1..];
        match after.find('}') {
            Some(close) if params.iter().any(|(name, _)| *name == &after[..close]) => {
                let name = &after[..close];
                out.push_str(params.iter().find(|(n, _)| *n == name).map(|(_, v)| *v).unwrap_or(""));
                rest = &after[close + 1..];
            }
            _ => {
                out.push('{');
                rest = after;
            }
        }
    }
    out.push_str(rest);
    out
}

/// `agentProviderDescriptor(provider)`: `(displayName, reportsUsage)`. Unknown providers have no descriptor in TS; the
/// loop then reads `undefined` fields, which this mirrors with the id itself and `false`.
pub fn provider_descriptor(provider: &str) -> (&str, bool) {
    match provider {
        "codex" => ("ChatGPT", true),
        "claude" => ("Claude", true),
        "grok" => ("Grok", true),
        "opencode" => ("OpenCode", true),
        "antigravity" => ("Gemini", true),
        "cursor" => ("Cursor", true),
        "cline" => ("Cline", false),
        "kimi" => ("Kimi", true),
        "devin" => ("Devin", false),
        "copilot" => ("GitHub Copilot", false),
        "mistral" => ("Mistral", false),
        "pi" => ("Pi", false),
        "muse" => ("Muse", true),
        "inception" => ("Inception", false),
        "deepseek" => ("DeepSeek", false),
        "openrouter" => ("OpenRouter", false),
        "hermes" => ("Hermes", false),
        "acp" => ("Custom agent", false),
        other => (other, false),
    }
}

pub const PROVIDER_IDS: [&str; 18] =
    ["codex", "claude", "grok", "opencode", "antigravity", "cursor", "cline", "kimi", "devin", "copilot", "mistral", "pi", "muse", "inception", "deepseek", "openrouter", "hermes", "acp"];

/// `agentProviderName(provider)`.
pub fn provider_name(provider: &str) -> &str {
    provider_descriptor(provider).0
}

/// `NO_ANSWER_CHECKED_PROVIDERS`: codex, claude, pi and the key-only providers.
pub fn no_answer_checked(provider: &str) -> bool {
    matches!(provider, "codex" | "claude" | "pi" | "inception" | "deepseek" | "openrouter")
}

/// `safetyBlockText(reason, dropped)`.
pub fn safety_block_text(reason: &str, dropped: bool) -> String {
    let provider = provider_name("codex");
    source_text(if dropped { "error.provider.codexSafetyBlocked" } else { "error.provider.codexSafetyBlockedKept" }, &[("provider", provider), ("reason", reason)])
}

fn cached(cell: &'static OnceLock<Regex>, pattern: &str) -> &'static Regex {
    cell.get_or_init(|| js_regex(pattern, true, false))
}

fn cached_fold(cell: &'static OnceLock<Regex>, pattern: &str) -> &'static Regex {
    cell.get_or_init(|| js_regex(pattern, true, true))
}

/// `GEMINI_INVALID_CREDENTIALS.test(message)`.
pub fn is_refused_gemini_token(provider: &str, message: &str) -> bool {
    static RE: OnceLock<Regex> = OnceLock::new();
    provider == "antigravity" && cached_fold(&RE, r"\bRequest had invalid authentication credentials\b").is_match(message).unwrap_or(false)
}

/// `MODEL_AT_CAPACITY` with `codexErrorInfo === "serverOverloaded"`.
pub fn model_at_capacity(error: Option<&Value>, details: Option<&str>) -> bool {
    static RE: OnceLock<Regex> = OnceLock::new();
    error.and_then(|e| gs(e, "codexErrorInfo")) == Some("serverOverloaded") || details.is_some_and(|d| cached_fold(&RE, r"\bmodel is at capacity\b").is_match(d).unwrap_or(false))
}

const RESET_DELAY_UNIT: &str = r"(?:days?|d|hours?|hrs?|h|minutes?|mins?|m|seconds?|secs?|s)(?![a-z])";

fn duration_ms(text: &str) -> f64 {
    static PART: OnceLock<Regex> = OnceLock::new();
    let part = PART.get_or_init(|| js_regex(&format!(r"(\d+(?:\.\d+)?)\s*({RESET_DELAY_UNIT})"), true, true));
    let mut delay = 0.0;
    for found in part.captures_iter(text).flatten() {
        let amount: f64 = found.get(1).map_or("0", |m| m.as_str()).parse().unwrap_or(0.0);
        let unit = found.get(2).map_or("", |m| m.as_str()).chars().next().map(|c| c.to_ascii_lowercase());
        let factor = match unit {
            Some('d') => 86_400_000.0,
            Some('h') => 3_600_000.0,
            Some('m') => 60_000.0,
            Some('s') => 1_000.0,
            _ => 0.0,
        };
        delay += amount * factor;
    }
    delay
}

/// `providerResetDelayMs(message)`; `now` is `Date.now()` for the Google reset time stamp.
pub fn provider_reset_delay_ms(message: &str, now: i64) -> Option<f64> {
    static NAMED: OnceLock<Regex> = OnceLock::new();
    static QUOTA: OnceLock<Regex> = OnceLock::new();
    static RETRY: OnceLock<Regex> = OnceLock::new();
    static STAMP: OnceLock<Regex> = OnceLock::new();
    let named = cached_fold(&NAMED, &format!(r"\bresets? (?:in|after) ((?:\d+(?:\.\d+)?\s*{RESET_DELAY_UNIT}(?:,?\s*(?:and\s+)?))+)"));
    let google = r"((?:\d+(?:\.\d+)?[hms])+)(?![\w.])";
    let first = |re: &Regex| re.captures(message).ok().flatten().and_then(|c| c.get(1).map(|m| m.as_str().to_string()));
    let delay = match first(named) {
        Some(text) if !text.is_empty() => duration_ms(&text),
        _ => {
            if let Some(quota) = first(cached(&QUOTA, &format!(r"\bquotaResetDelay:{google}"))).filter(|q| !q.is_empty()) {
                duration_ms(&quota)
            } else if let Some(stamp) = first(cached(&STAMP, r"\bquotaResetTimeStamp:(\d{4}-\d\d-\d\dT[^\s\]]+)")).and_then(|s| parse_any_iso(&s)) {
                (stamp - now) as f64
            } else {
                first(cached(&RETRY, &format!(r"\bretryDelay:{google}"))).filter(|r| !r.is_empty()).map_or(0.0, |r| duration_ms(&r))
            }
        }
    };
    (delay > 0.0).then_some(delay)
}

/// Whether `userErrorMessage(message, "")` is the empty fallback for a string error.
pub fn user_error_text_is_empty(message: &str) -> bool {
    static PREFIX: OnceLock<Regex> = OnceLock::new();
    static NETWORK: OnceLock<Regex> = OnceLock::new();
    static ERRNO: OnceLock<Regex> = OnceLock::new();
    static CARRIER: OnceLock<Regex> = OnceLock::new();
    static AUTH: OnceLock<Regex> = OnceLock::new();
    static RATE: OnceLock<Regex> = OnceLock::new();
    static CLOCK: OnceLock<Regex> = OnceLock::new();
    static INTERRUPTED: OnceLock<Regex> = OnceLock::new();
    static FILTER: OnceLock<Regex> = OnceLock::new();
    static HTTP: OnceLock<Regex> = OnceLock::new();
    let prefix = cached(&PREFIX, r"^(?:(?:Error invoking remote method '[^']+':|(?!(?:Type|Syntax|Reference|Range)Error:)(?:[A-Z]\w*)?Error(?:\[ref:[^\]\s]*\])?:)\s*)+");
    let trimmed = js_trim(message);
    let normalized = prefix.replace(trimmed, "").to_string();
    let test = |re: &Regex, text: &str| re.is_match(text).unwrap_or(false);
    let network = cached_fold(&NETWORK, r"^(?:TypeError: )?(?:Failed to fetch|fetch failed|Network request failed|Load failed|NetworkError when attempting to fetch resource\.)$");
    let code = cached(&ERRNO, r"^(?:[a-z]+\s+)?(E[A-Z_]+)(?=[:\s]|$)").captures(&normalized).ok().flatten().and_then(|c| c.get(1).map(|m| m.as_str().to_string()));
    let carried = cached(&CARRIER, r"(?:^|\s)(?:[A-Z]\w*)?Error\[ref:([^\]\s]{1,64})\]:").captures(message).ok().flatten().and_then(|c| c.get(1).map(|m| m.as_str().to_string()));
    let code = code.as_deref().unwrap_or("");
    let known = test(network, &normalized)
        || ["ECONNREFUSED", "ECONNRESET", "ENOTFOUND", "EAI_AGAIN", "ERR_NETWORK", "ERR_INTERNET_DISCONNECTED"].contains(&code)
        || code == "ETIMEDOUT"
        || code == "ERR_CONNECTION_TIMED_OUT"
        || carried.as_deref() == Some("error/TimeoutError")
        || ["ENOSPC", "EACCES", "EPERM", "ENOENT", "EROFS", "EEXIST"].contains(&code)
        || test(cached(&HTTP, r"^(?:HTTP )?(?:401|403|429|5\d\d)(?:\b|:)"), &normalized)
        || test(cached_fold(&RATE, r#"\b429\s+too many requests\b|\blast status:\s*429\b|"status"\s*:\s*429\b"#), &normalized)
        || test(cached_fold(&CLOCK, r"\bCERT_NOT_YET_VALID\b|\bcertificate is not yet valid\b"), &normalized)
        || test(
            cached_fold(
                &AUTH,
                r#"\b401\s+unauthorized\b|\bunauthorized\s*\(\s*401\s*\)|\bhttp\s*401\b|"status"\s*:\s*401\b|\bunauthorized_unknown\b|could not parse your authentication token|please try signing in again|please log out and sign in again|\binvalid_api_key\b|\bnot authenticated\b"#,
            ),
            &normalized,
        )
        || (test(cached_fold(&INTERRUPTED, r"\bstream disconnected before completion\b"), &normalized) && !test(cached(&FILTER, r"\bcontent_filter\b"), &normalized));
    if known {
        return false;
    }
    super::causes::may_have_no_user_text(&normalized)
}

const NO_RESULT_STEP_LIMIT: usize = 6;
const NO_RESULT_FILE_LIMIT: usize = 8;
const NO_RESULT_TEXT_LIMIT: usize = 160;

fn collapse_space(text: &str) -> String {
    static SPACE: OnceLock<Regex> = OnceLock::new();
    cached(&SPACE, r"\s+").replace_all(text, " ").to_string()
}

/// `noResultNote(messages, turnId, trace, subagents, redact)`.
pub fn no_result_note(messages: &[Value], turn_id: &str, trace: Option<&Value>, subagents: Option<&[Value]>, redact: &dyn Fn(&str) -> String) -> String {
    let line = |text: &str| utf16_head(js_trim(&collapse_space(&redact(text))), NO_RESULT_TEXT_LIMIT);
    let steps: Vec<&Value> = trace.map(|t| ga(t, "steps").iter().filter(|s| gs(s, "kind") == Some("tool")).collect()).unwrap_or_default();
    let files: Vec<String> = messages
        .iter()
        .filter(|m| gs(m, "author") == Some("assistant") && gs(m, "turnId") == Some(turn_id))
        .flat_map(|m| ga(m, "attachments").iter())
        .map(|file| line(gs(file, "name").unwrap_or("")))
        .collect();
    let running: Vec<&Value> = subagents.unwrap_or(&[]).iter().filter(|s| gs(s, "status") == Some("running")).collect();
    let mut evidence: Vec<String> = Vec::new();
    if !steps.is_empty() {
        let failed = steps.iter().filter(|s| s.get("failed") == Some(&Value::Bool(true))).count();
        let shown: Vec<String> = steps[steps.len().saturating_sub(NO_RESULT_STEP_LIMIT)..]
            .iter()
            .map(|step| {
                let text = line(gs(step, "command").or_else(|| gs(step, "text")).unwrap_or(""));
                let state = if step.get("endedAt").is_none_or(Value::is_null) {
                    "not finished"
                } else if step.get("failed") == Some(&Value::Bool(true)) {
                    "failed"
                } else {
                    "completed"
                };
                format!("{} ({state})", if text.is_empty() { "tool".to_string() } else { text })
            })
            .collect();
        evidence.push(format!("Tool steps in the turn: {}, failed: {failed}. Last steps: {}.", steps.len(), shown.join("; ")));
    }
    if !files.is_empty() {
        evidence.push(format!("Files that the turn made ({}): {}.", files.len(), files[files.len().saturating_sub(NO_RESULT_FILE_LIMIT)..].join(", ")));
    }
    if !running.is_empty() {
        let titles: Vec<String> = running
            .iter()
            .take(NO_RESULT_STEP_LIMIT)
            .map(|s| {
                let title = line(gs(s, "title").unwrap_or(""));
                if title.is_empty() { "subagent".to_string() } else { title }
            })
            .collect();
        evidence.push(format!("Background work of the turn still runs ({}): {}.", running.len(), titles.join("; ")));
    }
    let unblock = if !running.is_empty() {
        "Do not send the same request again while the background work runs. Wait for it, or ask the teammate for its state."
    } else if !evidence.is_empty() {
        "Do not send the same request again. Check the steps and files above first, then finish the rest yourself or ask the teammate only for the part that is missing."
    } else {
        "Check what is done, then finish the rest yourself or send the teammate a narrower request."
    };
    [
        "Status: blocked".to_string(),
        "Result: CodeBot note, not written by this teammate: the teammate's turn ended with no written result and no error. The requested work can be unfinished.".to_string(),
        format!("Evidence: {}", if evidence.is_empty() { "none".to_string() } else { evidence.join(" ") }),
        format!("Unblock: {unblock}"),
    ]
    .join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn templates_fill_named_values() {
        assert_eq!(source_text("error.provider.signInExpired", &[("provider", "Claude")]), "Your Claude sign-in expired. Sign in again to continue.");
        assert_eq!(source_text("no.such.key", &[]), "no.such.key");
    }

    #[test]
    fn reset_delays_add_up() {
        assert_eq!(provider_reset_delay_ms("Your limit resets in 2h 30m.", 0), Some(9_000_000.0));
        assert_eq!(provider_reset_delay_ms("nothing here", 0), None);
    }
}
