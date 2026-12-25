//! The failures of the Antigravity CLI (Gemini), from `src/backend/acp-flavor-antigravity.ts`. The CLI sends most of
//! them as a normal answer (`sdkHarness`), some as request errors (`turnFailure`), and writes the cause of others only
//! in its log. The new try without an MCP server that stops the turn is in `acp_facade/left_out.rs`.

use crate::acp_config::js_trim;
use crate::acp_flavor::{FlavorError, text};
use crate::antigravity_usage::AntigravityAccount;
use codebot_runtime::js_text::{is_match, js_regex};
use fancy_regex::Regex;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::{Duration, SystemTime};

/// `FAILURE_DETAIL_LIMIT`.
const DETAIL_LIMIT: usize = 200;
/// `GEMINI_LOG_RECENT_MS`.
const LOG_RECENT: Duration = Duration::from_secs(10 * 60);
/// `GEMINI_LOG_TAIL_BYTES`.
const LOG_TAIL_BYTES: u64 = 256 * 1024;
const PROMPT_LOG: &str = "Sending user message to conversation ";
/// `GEMINI_TEXT_TOOL_CALL.starts`.
const TEXT_TOOL_CALLS: [&str; 3] = ["```tool_code", "call:default_api:", "print(default_api."];

const VERIFICATION_PROMPT: &str = r"Verification required\. Please complete verification in your browser\b|Please verify your account in your browser to continue\b|Verify your account to continue\.";
const VERIFICATION_TITLE: &str = r"^\s*(?:⚠\x{FE0F}?\s*)?Verification Required\b";
const EXECUTION_ERROR: &str = r"^\s*Agent execution error: ";
const CONNECTION_LOST: &str = r"^\s*Agent connection was lost and could not be re-established: ";
const WARNING: &str = r"^\n⚠ ";
const VERIFICATION_PAGE: &str =
    r"(?:^|\n)[^\n]*:\s+(https://accounts\.google\.com/(?:v\d+/)?signin/[^\s]*auth_success_gemini[^\s]*)\s*$";
const EXECUTOR_ERROR: &str = r"\bagent executor error: [^\n]+";

macro_rules! patterns {
    ($($name:ident($fold:literal) = $pattern:expr;)*) => {
        $(fn $name() -> &'static Regex {
            static CELL: OnceLock<Regex> = OnceLock::new();
            CELL.get_or_init(|| js_regex($pattern, true, $fold))
        })*
    };
}

pub(crate) mod approved_edits;
mod refused_tools;

patterns! {
    quota_chunk(false) = r"^\s*(?:⚠ )?Usage Limit Reached\n\n([\s\S]*)$";
    failed_session_line(false) = r"\bAntigravity SDK error processing prompt for session (\S+)";
    connection_lost(false) = CONNECTION_LOST;
    warning(false) = WARNING;
    retry_notice(false) = r"^\n?⚠ API error \(attempt (\d+)\): ";
    failure_answer(false) = &format!(
        r"{EXECUTION_ERROR}|{CONNECTION_LOST}|{VERIFICATION_PAGE}|{WARNING}|^\s*(?:⚠\x{{FE0F}}?\s*)?(?:{VERIFICATION_PROMPT})"
    );
    verification(false) = &format!(r"{VERIFICATION_TITLE}|{VERIFICATION_PROMPT}|\bVALIDATION_REQUIRED\b");
    account_page(false) = r#"https://accounts\.google\.com/(?:v\d+/)?signin/[^\s<>"'`)\]]*auth_success_gemini[^\s<>"'`)\]]*"#;
    verification_page(false) = r#"https://accounts\.google\.com/(?:v\d+/)?signin/continue\?[^\s<>"'`)\]}\\]*"#;
    logged_page(false) = r#"https://accounts\.google\.com/(?:v\d+/)?signin/(?:continue\?|[^\s<>"'`)\]}\\]*auth_success_gemini)[^\s<>"'`)\]}\\]*"#;
    empty_output(true) = r"\bmodel output must contain either output text or tool calls, these cannot both be empty\b|\bModel produced invalid output\b";
    text_tool_call(false) = r"^\s*(?:```tool_code\s*)?(?:call:default_api:[\w-]+\s*\{[\s\S]*\}|print\(default_api\.[\w-]+\([\s\S]*\)\))\s*(?:```\s*)?$";
    server_not_initialized(false) = r"^\s*(?:⚠ )?The MCP server '([A-Za-z0-9_-]+)' failed to initialize(?:: ([\s\S]*?))?\.? Fix the MCP server\b";
    server_not_loaded(false) = r"\bMCP load failed for ([A-Za-z0-9_-]+): ([\s\S]*)$";
    server_advice(false) = r"\s*Fix the MCP server\b[\s\S]*$";
    spaces(false) = r"\s+";
    escaped_and(false) = r"\\+u0026";
    escaped_equals(false) = r"\\+u003d";
    escaped_slash(false) = r"\\+/";
    escaped_quote(false) = r#"\\+""#;
    executor_error(false) = EXECUTOR_ERROR;
    terminated(false) = r"^\s*(?:⚠ )?Agent execution terminated due to error\.?\s*$";
    api_message(false) = r"\bError \d{3}, Message: (.+?), Status: ";
    silent_failure(false) = r"\bagent executor error: [^\n]+|\bError \d{3}, Message: [^\n]+";
    not_found(false) = r"\bError 404, Message: .+?, Status: (?:NOT_FOUND|404\b)|\bNOT_FOUND \(code 404\)";
    key_refused(false) = r"\bAPI key not valid\b|\bAPI_KEY_INVALID\b";
    zero_limit(false) = r"\blimit:\s*0(?!\d|\.\d)";
    internal_prefix(false) = r"^(?:RequestError:\s*)?Internal error:\s*";
    unreadable_history(false) = r"\bcontains invalid UTF-8\b|\bdoes not match to a display_name\b";
    reset_field(false) = r"\bquotaResetDelay:(?:\d+(?:\.\d+)?[hms])+(?![\w.])|\bretryDelay:(?:\d+(?:\.\d+)?[hms])+(?![\w.])|\bquotaResetTimeStamp:\d{4}-\d\d-\d\dT[^\s\]]+";
    stream_interrupted_note(false) = r"^\s*(?:⚠\x{FE0F}?\s*)?(?:Error: )?The stream was interrupted\. Please continue the task you were working on\.\s*$";
    location(true) = r"\bUser location is not supported\b";
    capacity(false) = r"\bMODEL_CAPACITY_EX(?:HAUSTED|CEEDED)\b|\b[Nn]o capacity available for model\b";
    quota_reached(true) = r"\bquota\b.{0,40}\breached\b";
    exhausted(false) = r"\bRESOURCE_EXHAUSTED\b";
    rate_limited(true) = r"\b(?:status|code|HTTP(?:/[\d.]+)?)\W{0,4}429\b|\bresource has been exhausted\b|\brate[ _-]?limit|\btoo many requests\b|\bquota\b.{0,40}\b(?:exceeded|exhausted)\b";
    model_unavailable(true) = r"\bmodel\b.{0,60}\b(?:not found|not supported|does not exist|is unavailable|retired|is no longer (?:available|supported))\b|\bunknown model\b|\bmodels/\S+ is not found\b|\b(?:status|code|HTTP(?:/[\d.]+)?)\W{0,4}410\b";
    service_status(false) = r"\b(?:UNAVAILABLE|DEADLINE_EXCEEDED)\b";
    service_failure(true) = r"\b(?:status|code|HTTP(?:/[\d.]+)?)\W{0,4}50[0-4]\b|\bservice unavailable\b|\boverloaded\b|\bdeadline exceeded\b|\binternal server error\b";
    invalid_credentials(true) = r"\bRequest had invalid authentication credentials\b";
    invalid_argument(true) = r"\bRequest contains an invalid argument\b";
    network(false) = r"\bconnection reset by peer\b|\bunexpected EOF\b|\bforcibly closed by the remote host\b";
}

/// The first group `group` of `pattern` in `text`.
fn found<'a>(pattern: &Regex, text: &'a str, group: usize) -> Option<&'a str> {
    pattern.captures(text).ok().flatten()?.get(group).map(|found| found.as_str())
}

/// The last whole match of `pattern` in `text`.
fn last_match<'a>(pattern: &Regex, text: &'a str) -> Option<&'a str> {
    pattern.find_iter(text).filter_map(Result::ok).last().map(|found| found.as_str())
}

fn without(pattern: &Regex, text: &str) -> String {
    pattern.replace(text, "").into_owned()
}

/// `shownFailureDetail(text)`.
fn shown_detail(text: &str) -> String {
    if text.chars().count() <= DETAIL_LIMIT {
        return text.to_string();
    }
    let head: String = text.chars().take(DETAIL_LIMIT - 1).collect();
    format!("{head}…")
}

/// The known failures of Google's service (`GEMINI_REQUEST_FAILURES`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Refusal {
    Location,
    Capacity,
    Quota,
    RateLimited,
    ModelUnavailable,
    Service,
    SignIn,
    Rejected,
    Network,
}

impl Refusal {
    fn of(text: &str) -> Option<Self> {
        let table: [(&Regex, Self); 11] = [
            (location(), Self::Location),
            (capacity(), Self::Capacity),
            (quota_reached(), Self::Quota),
            (exhausted(), Self::RateLimited),
            (rate_limited(), Self::RateLimited),
            (model_unavailable(), Self::ModelUnavailable),
            (service_status(), Self::Service),
            (service_failure(), Self::Service),
            (invalid_credentials(), Self::SignIn),
            (invalid_argument(), Self::Rejected),
            (network(), Self::Network),
        ];
        table.into_iter().find(|(pattern, _)| is_match(pattern, text)).map(|(_, refusal)| refusal)
    }

    /// `geminiRequestFailureText(key, text, fullText)`: the failure, with a short detail and the reset times.
    fn message(self, detail: &str, full: &str) -> String {
        let template = match self {
            Self::Network => {
                let cause = network().find(detail).ok().flatten().map_or("", |cause| cause.as_str());
                return text::ANTIGRAVITY_NETWORK.replace("{cause}", cause);
            }
            Self::Location => text::ANTIGRAVITY_LOCATION,
            Self::Capacity => text::ANTIGRAVITY_CAPACITY,
            Self::Quota => text::ANTIGRAVITY_QUOTA,
            Self::RateLimited => text::ANTIGRAVITY_RATE_LIMITED,
            Self::ModelUnavailable => text::ANTIGRAVITY_MODEL_UNAVAILABLE,
            Self::Service => text::ANTIGRAVITY_SERVICE_FAILURE,
            Self::SignIn => text::ANTIGRAVITY_SIGN_IN_REFUSED,
            Self::Rejected => text::ANTIGRAVITY_REQUEST_REJECTED,
        };
        let mut shown = shown_detail(detail);
        let resets: Vec<&str> =
            reset_field().find_iter(full).filter_map(Result::ok).map(|field| field.as_str()).filter(|field| !shown.contains(field)).collect();
        if !resets.is_empty() {
            shown = format!("{shown}\n{}", resets.join(" "));
        }
        template.replace("{detail}", &shown)
    }

    /// `GEMINI_FAILURE_CAUSES`.
    fn cause(self) -> Option<&'static str> {
        match self {
            Self::Quota => Some("usage_limit"),
            Self::RateLimited => Some("rate_limit"),
            Self::ModelUnavailable => Some("model_not_found"),
            Self::Network => Some("network"),
            _ => None,
        }
    }
}

/// `geminiRequestFailure(error, detail)`: the text of a failed request.
pub fn request_failure(error: &FlavorError, detail: &str) -> String {
    if !matches!(error, FlavorError::Request(_)) {
        return detail.into();
    }
    let reason = without(internal_prefix(), detail);
    if is_match(verification(), &reason) {
        return text::ANTIGRAVITY_VERIFICATION.into();
    }
    if is_match(unreadable_history(), &reason) {
        return detail.into();
    }
    Refusal::of(&reason).map_or_else(|| detail.into(), |refusal| refusal.message(&reason, &reason))
}

/// `geminiSavedKeyLimitFailure(text)`: the text of a limit that the saved API key reached.
pub fn saved_key_limit_failure(answer: &str) -> Option<String> {
    let reason = without(internal_prefix(), &without(warning(), answer));
    if account_link_in(&reason).is_some() || is_match(connection_lost(), &reason) || is_match(unreadable_history(), &reason) {
        return None;
    }
    if Refusal::of(&reason) != Some(Refusal::RateLimited) {
        return None;
    }
    let template = if is_match(zero_limit(), &reason) { text::GEMINI_KEY_QUOTA_ZERO } else { text::GEMINI_KEY_RATE_LIMITED };
    Some(template.replace("{detail}", &shown_detail(&reason)))
}

/// `accountVerification`: Google wants the user to verify the account.
pub fn needs_verification(text: &str) -> bool {
    is_match(verification(), text)
}

/// `answerIsFailure`.
pub fn answer_is_failure(answer: &str) -> bool {
    is_match(failure_answer(), answer)
}

/// `retryNotice(text)`: the number of the new try that the CLI announces.
pub fn retry_attempt(chunk: &str) -> Option<i64> {
    found(retry_notice(), chunk, 1)?.parse().ok()
}

/// `quota(text)`: the text of a used-up plan.
pub fn quota_failure(chunk: &str) -> Option<String> {
    let detail = found(quota_chunk(), chunk, 1)?;
    Some(text::ANTIGRAVITY_QUOTA.replace("{detail}", &shown_detail(js_trim(detail))))
}

/// `resumesAnswerAfterThought.report`: the CLI asks its own model to go on.
pub fn stream_interrupted(chunk: &str) -> bool {
    is_match(stream_interrupted_note(), chunk)
}

/// `failedSession(stderrLine)`: the session whose prompt failed in the CLI.
pub fn failed_session(line: &str) -> Option<&str> {
    found(failed_session_line(), line, 1)
}

/// `mcpLoadFailure(text)`: the MCP server that did not start, and the reason.
pub fn mcp_load_failure(answer: &str) -> Option<(String, String)> {
    let captures = [server_not_initialized(), server_not_loaded()].into_iter().find_map(|pattern| pattern.captures(answer).ok().flatten())?;
    let name = captures.get(1)?.as_str().to_string();
    let given = captures.get(2).map(|reason| reason.as_str()).filter(|reason| !reason.is_empty());
    let reason = given.map_or_else(|| without(server_advice(), captures.get(0).map_or("", |all| all.as_str())), str::to_string);
    Some((name, js_trim(&spaces().replace_all(&reason, " ")).to_string()))
}

/// `antigravityOwnMcpServerNames(cwd, argv)`: the MCP servers of the Gemini home and of the workspace, which the CLI loads
/// itself.
pub fn own_mcp_server_names(home: Option<&Path>, cwd: &str) -> Vec<String> {
    let in_home = home.map(|home| home.join("config").join("mcp_config.json"));
    let files = in_home.into_iter().chain([Path::new(cwd).join(".agents").join("mcp_config.json")]);
    files
        .filter_map(|file| serde_json::from_slice::<serde_json::Value>(&std::fs::read(file).ok()?).ok())
        .filter_map(|settings| Some(settings.get("mcpServers")?.as_object()?.keys().cloned().collect::<Vec<_>>()))
        .flatten()
        .collect()
}

/// `textToolCall.starts`: `message` starts like a tool call that the model writes as text, or can still become one.
pub fn starts_text_tool_call(message: &str) -> bool {
    TEXT_TOOL_CALLS.iter().any(|start| message.starts_with(start))
}

pub fn can_become_text_tool_call(message: &str) -> bool {
    TEXT_TOOL_CALLS.iter().any(|start| message.starts_with(start) || start.starts_with(message))
}

/// `textToolCall.whole`.
pub fn is_text_tool_call(message: &str) -> bool {
    is_match(text_tool_call(), message)
}

/// `emptyOutputFailure`: Google refused an empty model output. After a normal answer that is no failure of the turn.
pub fn is_empty_output(detail: &str) -> bool {
    is_match(empty_output(), detail)
}

/// The Google page that `text` names.
fn account_link_in(text: &str) -> Option<String> {
    account_page().find(text).ok().flatten().map(|link| trimmed_link(link.as_str()))
}

fn trimmed_link(link: &str) -> String {
    link.trim_end_matches(['.', ',', ';', ':']).to_string()
}

/// How a turn of Gemini failed.
#[derive(Debug, Clone, PartialEq)]
pub struct Failure {
    pub message: String,
    pub cause: &'static str,
    /// Google wants the user to verify the account, on this page when the answer or the log names it.
    pub verification: bool,
    pub link: Option<String>,
    /// The CLI lost the session: the next message needs a new one.
    pub session_lost: bool,
    /// The cause from the log, for the diagnostics.
    pub logged: Option<String>,
    /// The MCP server that did not start.
    pub server: Option<(String, String)>,
}

impl Failure {
    pub fn plain(message: String, cause: &'static str) -> Self {
        Self { message, cause, verification: false, link: None, session_lost: false, logged: None, server: None }
    }
}

/// The options of the built-in Gemini provider (`antigravityKeyOptions`, `readRateLimits`, `readVerificationLink`).
#[derive(Debug, Clone)]
pub struct GeminiOptions {
    /// `--gemini-dir` with `--app-data-dir`: the folder of the CLI's settings and logs.
    pub app_data: PathBuf,
    /// The saved API key is used in place of the Google plan.
    pub uses_key: bool,
    /// The Google account of the usage limits and of the account check. None with a saved key.
    pub account: Option<AntigravityAccount>,
    /// The text for a settings file that cannot be read.
    pub settings_unreadable: String,
}

impl GeminiOptions {
    /// `authBlockedMessage()`: the CLI says that the user is signed out, because it cannot read its settings.
    pub fn sign_in_blocked(&self) -> Option<String> {
        let read = std::fs::read(self.app_data.join("settings.json"));
        read.is_err_and(|error| error.kind() != std::io::ErrorKind::NotFound).then(|| self.settings_unreadable.clone())
    }
}

/// What the end of a turn needs to know about the CLI.
#[derive(Debug, Clone, Default)]
pub struct TurnFacts {
    /// `--gemini-dir` with `--app-data-dir`: the folder of the CLI's logs.
    pub app_data: Option<PathBuf>,
    /// The saved API key is used in place of the Google plan.
    pub uses_key: bool,
    /// The MCP servers that the app gave to the session.
    pub servers: Vec<String>,
    /// CodeBot's own MCP servers.
    pub bridge: Vec<String>,
}

impl TurnFacts {
    fn log_folder(&self) -> Option<PathBuf> {
        self.app_data.as_ref().map(|folder| folder.join("log"))
    }

    /// The failure that `answer` reports. `reached_model`: the turn showed work before it.
    pub fn answer_failure(&self, answer: &str, session: &str, reached_model: bool, label: &str) -> Failure {
        let logged = is_match(terminated(), answer)
            .then(|| last_prompt_log(&self.log_folder()?, session, SystemTime::now().checked_sub(LOG_RECENT)?))
            .flatten()
            .and_then(|log| last_match(executor_error(), &log).map(|cause| js_trim(cause).to_string()));
        let detail = logged.clone().unwrap_or_else(|| answer.to_string());
        let mut failure = self.failure_of(&detail, reached_model, label);
        failure.logged = logged;
        failure
    }

    /// `silentFailure`: the cause of a turn that ended without a word, from the log.
    pub fn silent_failure(&self, session: &str, since: SystemTime, reached_model: bool, label: &str) -> Option<Failure> {
        let log = last_prompt_log(&self.log_folder()?, session, since)?;
        let logged = js_trim(last_match(silent_failure(), &log)?).to_string();
        let mut failure = self.failure_of(&logged, reached_model, label);
        failure.logged = Some(logged);
        Some(failure)
    }

    fn failure_of(&self, detail: &str, reached_model: bool, label: &str) -> Failure {
        let link = self.account_link(detail);
        let verification = link.is_some() || needs_verification(detail);
        let (message, refusal) = answer_text(detail);
        let server = mcp_load_failure(&without(warning(), detail));
        let cause = match crate::acp_failure::classify_failure(detail) {
            _ if verification => "authentication",
            "unknown" if server.is_some() => "unknown",
            "unknown" => match refusal {
                Some(refusal) => refusal.cause().unwrap_or("unknown"),
                None if reached_model && is_match(not_found(), detail) => "provider_unavailable",
                None => "unknown",
            },
            cause => cause,
        };
        let shown_server = server.as_ref().filter(|(name, _)| !self.bridge.contains(name)).map(|(name, _)| {
            let own = !self.servers.contains(name);
            let template = if own { text::ACP_OWN_MCP_SERVER_FAILED } else { text::MCP_SERVER_FAILED_FOR_PROVIDER };
            text::with_provider(template, label).replace("{name}", name)
        });
        let key_limit = || self.uses_key.then(|| saved_key_limit_failure(detail)).flatten();
        Failure {
            message: shown_server.or_else(key_limit).unwrap_or(message),
            cause,
            verification,
            link,
            session_lost: is_match(connection_lost(), detail),
            logged: None,
            server,
        }
    }

    /// `antigravityAccountLink(text, argv)`: the page of the answer, else the newest one of the logs.
    fn account_link(&self, detail: &str) -> Option<String> {
        if let Some(link) = account_link_in(detail) {
            return Some(link);
        }
        if !needs_verification(detail) {
            return None;
        }
        if let Some(link) = verification_page().find(detail).ok().flatten() {
            return Some(trimmed_link(link.as_str()));
        }
        let logs = recent_logs(&self.log_folder()?, SystemTime::now().checked_sub(LOG_RECENT)?);
        logs.filter(|log| log.contains("VALIDATION_REQUIRED")).find_map(|log| {
            let plain = unescaped(&log);
            last_match(logged_page(), &plain).map(trimmed_link).filter(|link| !link.is_empty())
        })
    }
}

/// A JSON log line with its escaped `&`, `=`, `/` and `"` as plain text.
fn unescaped(log: &str) -> String {
    let signs = [(escaped_and(), "&"), (escaped_equals(), "="), (escaped_slash(), "/"), (escaped_quote(), "\"")];
    signs.into_iter().fold(log.to_string(), |plain, (pattern, sign)| pattern.replace_all(&plain, sign).into_owned())
}

/// `geminiAnswerFailure(answer)`.
fn answer_text(answer: &str) -> (String, Option<Refusal>) {
    let shown = without(warning(), answer);
    if account_link_in(&shown).is_some() || needs_verification(&shown) {
        return (text::ANTIGRAVITY_VERIFICATION.into(), None);
    }
    if is_match(key_refused(), &shown) {
        return (text::GEMINI_KEY_REFUSED.into(), None);
    }
    if is_match(connection_lost(), &shown) {
        return (text::ANTIGRAVITY_CONNECTION_LOST.into(), None);
    }
    let message = || found(api_message(), &shown, 1).unwrap_or(&shown).to_string();
    if is_match(unreadable_history(), &shown) {
        return (message(), None);
    }
    let logged = is_match(executor_error(), &shown);
    if let Some(refusal) = Refusal::of(&shown) {
        let detail = if logged && refusal != Refusal::Network { message() } else { shown.clone() };
        return (refusal.message(&detail, &shown), Some(refusal));
    }
    if logged || is_match(terminated(), &shown) {
        return (text::ANTIGRAVITY_TURN_STOPPED.into(), None);
    }
    (shown_detail(&shown), None)
}

/// `antigravityRecentLogs(argv, since)`: the ends of the logs, the newest first.
fn recent_logs(folder: &Path, since: SystemTime) -> impl Iterator<Item = String> + use<> {
    let mut logs: Vec<(PathBuf, SystemTime)> = std::fs::read_dir(folder)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|entry| entry.file_name().to_string_lossy().ends_with(".log"))
        .filter_map(|entry| {
            let status = std::fs::metadata(entry.path()).ok().filter(std::fs::Metadata::is_file)?;
            Some((entry.path(), status.modified().ok()?))
        })
        .filter(|(_, modified)| *modified >= since)
        .collect();
    logs.sort_by_key(|(_, modified)| std::cmp::Reverse(*modified));
    logs.into_iter().filter_map(|(path, _)| log_tail(&path).ok())
}

fn log_tail(path: &Path) -> std::io::Result<String> {
    let mut file = std::fs::File::open(path)?;
    let size = file.metadata()?.len();
    file.seek(SeekFrom::Start(size.saturating_sub(LOG_TAIL_BYTES)))?;
    let mut tail = Vec::new();
    file.take(LOG_TAIL_BYTES).read_to_end(&mut tail)?;
    Ok(String::from_utf8_lossy(&tail).into_owned())
}

/// `antigravityLastPromptLog(argv, sessionId, since)`: the log from the last prompt of the session to the next prompt.
fn last_prompt_log(folder: &Path, session: &str, since: SystemTime) -> Option<String> {
    let prompt = format!("{PROMPT_LOG}{session}");
    recent_logs(folder, since).find_map(|log| {
        let own = &log[log.rfind(&prompt)?..];
        let end = own[prompt.len()..].find(PROMPT_LOG).map_or(own.len(), |next| prompt.len() + next);
        Some(own[..end].to_string())
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::acp_flavor::RequestError;

    const SESSION: &str = "11111111-2222-3333-4444-555555555555";
    const PAGE: &str = "https://accounts.google.com/signin/continue?x=1&auth_success_gemini";

    fn failure(answer: &str) -> Failure {
        TurnFacts::default().answer_failure(answer, SESSION, false, "Gemini")
    }

    fn with_log(lines: &str) -> (tempfile::TempDir, TurnFacts) {
        let folder = tempfile::tempdir().unwrap();
        std::fs::create_dir(folder.path().join("log")).unwrap();
        std::fs::write(folder.path().join("log/a.log"), lines).unwrap();
        let facts = TurnFacts { app_data: Some(folder.path().to_path_buf()), ..TurnFacts::default() };
        (folder, facts)
    }

    #[test]
    fn a_failure_that_comes_as_an_answer_is_known() {
        for answer in [
            "\n⚠ Error 503, Message: x, Status: UNAVAILABLE",
            "Agent execution error: boom",
            " Agent connection was lost and could not be re-established: EOF",
            "⚠️ Please verify your account in your browser to continue",
            &format!("Open this page: {PAGE}\n"),
        ] {
            assert!(answer_is_failure(answer), "{answer}");
        }
        assert!(!answer_is_failure("⚠ This command deletes files."));
        assert!(!answer_is_failure("The Agent execution error: text is in the log."));
        assert_eq!(retry_attempt("\n⚠ API error (attempt 3): 503"), Some(3));
        assert_eq!(retry_attempt("API error (attempt 3): 503"), None);
        assert_eq!(failed_session("x Antigravity SDK error processing prompt for session s-1 y"), Some("s-1"));
    }

    #[test]
    fn a_used_up_plan_names_the_limit() {
        let shown = quota_failure("⚠ Usage Limit Reached\n\nYour limit resets at 18:00.\n").unwrap();
        assert!(shown.starts_with("Google says a Gemini usage limit is reached.") && shown.ends_with("\nYour limit resets at 18:00."), "{shown}");
        assert_eq!(quota_failure("Usage Limit Reached is a text."), None);
        let refused = failure("\n⚠ Error 429, Message: Resource has been exhausted., Status: RESOURCE_EXHAUSTED");
        assert!(refused.message.starts_with("Gemini refused the request because a rate limit"), "{refused:?}");
        assert_eq!(refused.cause, "rate_limit");
    }

    #[test]
    fn a_long_detail_is_cut_and_keeps_the_reset_time() {
        let long = "x".repeat(300);
        let shown = failure(&format!("Agent execution error: quota is reached {long} quotaResetDelay:2h30m0s"));
        assert_eq!(shown.cause, "usage_limit");
        assert!(shown.message.ends_with("x…\nquotaResetDelay:2h30m0s"), "{shown:?}");
    }

    #[test]
    fn a_saved_key_gets_its_own_text() {
        let facts = TurnFacts { uses_key: true, ..TurnFacts::default() };
        let limited = "Agent execution error: Error 429, Message: You exceeded your current quota, limit: 0, Status: RESOURCE_EXHAUSTED";
        let shown = facts.answer_failure(limited, SESSION, false, "Gemini");
        assert!(shown.message.starts_with("Your saved Gemini API key has no quota for this model."), "{shown:?}");
        let some = saved_key_limit_failure(&limited.replace("limit: 0", "limit: 0.5")).unwrap();
        assert!(some.starts_with("Gemini refused the request because your saved Gemini API key"), "{some}");
        assert_eq!(saved_key_limit_failure("Internal error: Error 503, Status: UNAVAILABLE"), None);
        assert_eq!(failure("Agent execution error: API key not valid. Pass a valid key.").message, text::GEMINI_KEY_REFUSED);
    }

    #[test]
    fn a_check_of_the_account_has_its_page() {
        let answered = failure(&format!("To continue, open: {PAGE}."));
        assert_eq!((answered.verification, answered.link.as_deref()), (true, Some(PAGE)));
        assert_eq!((answered.message.as_str(), answered.cause), (text::ANTIGRAVITY_VERIFICATION, "authentication"));
        let line = r#"{"reason":"VALIDATION_REQUIRED","url":"https:\\/\\/accounts.google.com\/signin\/continue?a\\u003d1\u0026b\u003d2\"}"#;
        let (_folder, facts) = with_log(line);
        let logged = facts.answer_failure("Verification Required", SESSION, false, "Gemini");
        assert_eq!(logged.link.as_deref(), Some("https://accounts.google.com/signin/continue?a=1&b=2"));
        assert_eq!(failure("Verification Required").link, None);
    }

    #[test]
    fn the_log_gives_the_cause_that_the_answer_leaves_out() {
        let prompt = |session: &str| format!("I1224 {PROMPT_LOG}{session}\n");
        let error = "E1224 agent executor error: Error 503, Message: The service is overloaded., Status: UNAVAILABLE\n";
        let (_folder, facts) = with_log(&format!("{}{error}{}E1224 agent executor error: other\n", prompt(SESSION), prompt("s-2")));
        let shown = facts.answer_failure("Agent execution terminated due to error.", SESSION, true, "Gemini");
        assert_eq!(shown.message, format!("{}The service is overloaded.", text::ANTIGRAVITY_SERVICE_FAILURE.replace("{detail}", "")));
        assert_eq!(shown.cause, "provider_unavailable");
        assert!(shown.logged.unwrap().starts_with("agent executor error: Error 503"));
        assert_eq!(failure("Agent execution terminated due to error.").message, text::ANTIGRAVITY_TURN_STOPPED);
        let silent = facts.silent_failure(SESSION, SystemTime::UNIX_EPOCH, false, "Gemini").unwrap();
        assert_eq!(silent.cause, "provider_unavailable");
        assert!(facts.silent_failure("s-3", SystemTime::UNIX_EPOCH, false, "Gemini").is_none());
        assert!(facts.silent_failure(SESSION, SystemTime::now() + Duration::from_secs(60), false, "Gemini").is_none());
    }

    #[test]
    fn a_server_that_did_not_start_is_named() {
        let answer = "⚠ The MCP server 'mail' failed to initialize: spawn\n mail ENOENT. Fix the MCP server or remove it.";
        assert_eq!(mcp_load_failure(answer), Some(("mail".into(), "spawn mail ENOENT".into())));
        assert_eq!(
            mcp_load_failure("The MCP server 'mail' failed to initialize. Fix the MCP server."),
            Some(("mail".into(), "The MCP server 'mail' failed to initialize.".into()))
        );
        let facts = TurnFacts { servers: vec!["mail".into()], bridge: vec!["codebot".into()], ..TurnFacts::default() };
        let shown = |name: &str| facts.answer_failure(&format!("MCP load failed for {name}: gone"), SESSION, false, "Gemini").message;
        assert!(shown("mail").starts_with("Gemini could not start the MCP server mail. Open mail in Marketplace"), "{}", shown("mail"));
        assert!(shown("own").contains("your own Gemini settings"), "{}", shown("own"));
        assert_eq!(shown("codebot"), "MCP load failed for codebot: gone");
    }

    #[test]
    fn a_tool_call_as_text_is_known_from_its_start() {
        assert!(starts_text_tool_call("```tool_code\nprint(default_api.list_files())"));
        assert!(can_become_text_tool_call("```to") && !can_become_text_tool_call("```ts"));
        assert!(is_text_tool_call("```tool_code\nprint(default_api.read(path='a'))\n```\n"));
        assert!(is_text_tool_call("call:default_api:read_file{path:\"a\"}"));
        assert!(!is_text_tool_call("call:default_api:read_file{path:\"a\"} is the call."));
        assert!(is_empty_output("x: model output must contain either output text or tool calls, these cannot both be empty"));
        assert!(stream_interrupted("⚠️ The stream was interrupted. Please continue the task you were working on.\n"));
    }

    #[test]
    fn a_failed_request_keeps_an_unknown_text() {
        let error = RequestError::new(-32603, "Internal error", None);
        let shown = |detail: &str| request_failure(&FlavorError::Request(&error), detail);
        assert!(shown("Internal error: User location is not supported for the API use.").starts_with("Google does not let Gemini work"));
        assert_eq!(shown("Internal error: read tcp: connection reset by peer"), "Gemini lost its connection to Google. Send your message again. (connection reset by peer)");
        assert_eq!(shown("Internal error: other"), "Internal error: other");
        assert_eq!(shown("Internal error: Verify your account to continue."), text::ANTIGRAVITY_VERIFICATION);
        assert_eq!(request_failure(&FlavorError::Other("x"), "RESOURCE_EXHAUSTED"), "RESOURCE_EXHAUSTED");
    }
}
