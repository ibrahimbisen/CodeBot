//! `send_feedback` and `withdraw_feedback` (`#sendFeedback`, `#withdrawFeedback`) on the Rust host.
//!
//! The decisions, texts and redaction are the runtime's [`FeedbackTools`]; this module gives it the host's parts
//! ([`FeedbackHost`]): the account service client (`host.lifecycle().feedback()`, which the core sets), the app facts
//! of a report ([`set_feedback_facts`]), the owner's approval card (and the phone card of a phone report), the
//! conversation and the router's remembered tool failures. The report text, the details, the phone facts and the
//! recent errors are redacted before they leave the computer; the phone network and log also lose their identifiers
//! ([`mask_identifiers`]).
use super::env::{Res, ToolEnv};
use super::host_env::HostEnv;
use super::request::ToolRequest;
use crate::host::AgentHost;
use codebot_runtime::tools::net::feedback::{
    AgentFeedback, FeedbackFacts, FeedbackHost, FeedbackPhone, FeedbackTools, PhoneAnswer, ReportAgent, ToolFailures,
};
use codebot_runtime::tools::net::{Approval, ApprovalOptions, BoxFuture, Decision, NetCtx, NetHandler};
use codebot_runtime::tools::{ToolCall, ToolError};
use fancy_regex::{Captures, Regex};
use serde_json::Value;
use std::sync::{Arc, OnceLock};
use tokio_util::sync::CancellationToken;

/// Sets the app facts of a report (`feedbackFacts(host)` of `src/main/feedback.ts`). The first set wins; without
/// them a report is a GitHub form with only the platform of this computer.
pub fn set_feedback_facts(host: &AgentHost, facts: FeedbackFacts) {
    let _ = host.tools().feedback_facts.set(facts);
}

/// The host's parts for one tool request.
struct HostFeedback {
    env: HostEnv,
    request: Value,
    signal: CancellationToken,
}

impl HostFeedback {
    fn host(&self) -> &Arc<AgentHost> {
        &self.env.host
    }
}

/// `String(value)` of a JS value that is a string, `null` or missing.
fn js_string(value: Option<&Value>) -> String {
    match value {
        None => "undefined".to_string(),
        Some(Value::String(text)) => text.clone(),
        Some(Value::Null) => "null".to_string(),
        Some(other) => other.to_string(),
    }
}

impl FeedbackHost for HostFeedback {
    fn feedback(&self) -> Option<Arc<dyn AgentFeedback>> {
        self.host().lifecycle().feedback()
    }

    fn has_withdrawal(&self) -> bool {
        true
    }

    fn feedback_facts(&self) -> Option<FeedbackFacts> {
        self.host().tools().feedback_facts.get().cloned()
    }

    fn require_agent(&self, agent_id: &str) -> Result<ReportAgent, String> {
        let agents = self.env.list_agents().map_err(|error| error.message())?;
        let Some(agent) = agents.iter().find(|agent| agent.get("id").and_then(Value::as_str) == Some(agent_id)) else {
            return Err(super::agents::unknown_agent_message(agent_id, &agents));
        };
        Ok(ReportAgent {
            provider: js_string(agent.get("provider")),
            model: js_string(agent.get("model")),
            effort: js_string(agent.get("reasoningEffort")),
        })
    }

    fn provider_version(&self, provider: &str) -> Option<String> {
        let status = crate::status::get_status(self.host());
        status
            .get("providers")?
            .as_array()?
            .iter()
            .find(|row| row.get("id").and_then(Value::as_str) == Some(provider))?
            .get("version")?
            .as_str()
            .map(str::to_string)
    }

    fn snapshot_messages(&self, agent_id: &str, turn_id: &str) -> Vec<Value> {
        let snapshot = match self.env.snapshot_with_turn(agent_id, turn_id) {
            Ok(Some(snapshot)) => Some(snapshot),
            _ => self.env.snapshot(agent_id).ok().flatten(),
        };
        snapshot.and_then(|snapshot| snapshot.get("messages").and_then(Value::as_array).cloned()).unwrap_or_default()
    }

    fn tool_failures(&self) -> &ToolFailures {
        &self.host().tools().state.failures
    }

    fn now_ms(&self) -> f64 {
        self.env.now_ms()
    }

    fn public_thread_id(&self, agent_id: &str, thread_id: &str) -> String {
        self.env.public_thread_id(agent_id, thread_id).unwrap_or_else(|_| thread_id.to_string())
    }

    fn requested_by_person(&self, agent_id: &str, turn_id: &str, thread_id: &str) -> bool {
        super::turn::requested_by_person_in(&self.env, agent_id, turn_id, thread_id).unwrap_or(false)
    }

    fn await_tool_approval(&self, approval: Approval, options: ApprovalOptions) -> BoxFuture<'_, Result<Decision, ToolError>> {
        super::mcp_servers::await_approval(
            Arc::clone(self.host()),
            self.env.client.clone(),
            self.request.clone(),
            self.signal.clone(),
            &approval,
            options,
        )
    }

    fn await_phone_feedback_approval(&self, approval: Approval) -> BoxFuture<'_, Result<PhoneAnswer, ToolError>> {
        let host = Arc::clone(self.host());
        let client = self.env.client.clone();
        let request = self.request.clone();
        let signal = self.signal.clone();
        let mut card = approval.to_json();
        card["requestId"] = request.get("id").cloned().unwrap_or(Value::Null);
        Box::pin(async move {
            let client = client.ok_or_else(|| ToolError::Failed("No client for the tool request.".to_string()))?;
            let answer =
                crate::attention::await_phone_feedback_approval(&host, &client, &request, signal.is_cancelled(), &card)
                    .await
                    .map_err(|error| ToolError::Failed(error.message))?;
            let decision = Decision::parse(&answer.decision).unwrap_or(Decision::Decline);
            let phone = answer.phone.as_ref().and_then(FeedbackPhone::parse);
            Ok(PhoneAnswer { decision, phone })
        })
    }

    fn post_feedback_card(
        &self,
        agent_id: &str,
        thread_id: &str,
        turn_id: &str,
        item_type: &str,
        text: &str,
    ) -> Result<(), ToolError> {
        let posted = super::cards::post_system_card(
            &self.env,
            agent_id,
            thread_id,
            turn_id,
            item_type,
            text,
            "feedback.sent",
            Value::Object(serde_json::Map::new()),
        );
        if let Err(error) = &posted {
            tracing::warn!(error = %self.redact_text(&error.message()), "The feedback card could not be added.");
        }
        posted
    }

    fn mark_feedback_withdrawn(&self, agent_id: &str, thread_id: &str, number: i64) {
        if let Err(error) = crate::lifecycle::feedback::mark_withdrawn(self.host(), agent_id, thread_id, number, None) {
            tracing::warn!(error = %self.redact_text(&error.message), "The card of a removed report was not updated.");
        }
    }

    fn redact_mcp(&self, text: &str) -> String {
        self.host().redact_mcp(text)
    }

    fn redact_text(&self, text: &str) -> String {
        self.host().parts().redact_text(text)
    }

    fn mask_identifiers(&self, text: &str) -> String {
        mask_identifiers(text)
    }
}

/// `send_feedback` or `withdraw_feedback`.
pub(super) async fn handle(env: &HostEnv, request: &ToolRequest, params: &Value, sender: &str) -> Res<Value> {
    let text = |key: &str| params.get(key).and_then(Value::as_str).unwrap_or_default().to_string();
    let call = ToolCall {
        thread_id: text("threadId"),
        turn_id: text("turnId"),
        call_id: text("callId"),
        owner_agent_id: params.get("ownerAgentId").and_then(Value::as_str).map(str::to_string),
        namespace: params.get("namespace").and_then(Value::as_str).map(str::to_string),
        tool: text("tool"),
        arguments: params.get("arguments").cloned(),
    };
    let host = HostFeedback {
        env: HostEnv { host: Arc::clone(&env.host), client: env.client.clone() },
        request: request.to_json(),
        signal: request.signal.clone(),
    };
    let searched = env.host.tools().state.feedback_searched_keys();
    let tools = FeedbackTools::with_searched(Arc::new(host), searched);
    let ctx = NetCtx { call: &call, sender: Some(sender), cancel: &request.signal };
    let answer = tools.handle(ctx).await?;
    answer.ok_or_else(|| ToolError::failed("The feedback tool is unknown."))
}

// ---------------------------------------------------------------- maskIdentifiers (`@codebot/logging`)

fn regex(cell: &'static OnceLock<Option<Regex>>, pattern: &str) -> Result<&'static Regex, ()> {
    cell.get_or_init(|| {
        Regex::new(pattern)
            .inspect_err(|error| tracing::warn!(error = %error, "An identifier pattern is not valid."))
            .ok()
    })
    .as_ref()
    .ok_or(())
}

/// All matches replaced. A pattern that fails (the backtrack limit) hides the whole text: an identifier never leaves
/// unmasked.
fn replace(pattern: &Regex, text: &str, rep: impl fancy_regex::Replacer) -> Result<String, ()> {
    pattern.try_replacen(text, 0, rep).map(std::borrow::Cow::into_owned).map_err(|error| {
        tracing::warn!(error = %error, "An identifier pattern failed, so the text is hidden.");
    })
}

/// `serviceHost(host)`.
fn service_host(host: &str) -> bool {
    let name = host.to_lowercase();
    name == "localhost" || name == "codebot.example" || name.ends_with(".codebot.example")
}

/// `addressKind(first, second)`.
fn address_kind(first: u32, second: u32) -> &'static str {
    if first == 10 || (first == 172 && (16..=31).contains(&second)) || (first == 192 && second == 168) {
        "[private-ip]"
    } else if first == 100 && (64..=127).contains(&second) {
        "[shared-ip]"
    } else if first == 127 {
        "[loopback-ip]"
    } else if first == 169 && second == 254 {
        "[link-local-ip]"
    } else {
        "[public-ip]"
    }
}

/// `maskIdentifiers(value)`: host names, IP addresses, ids and the user's folder name become placeholders (the
/// service's own hosts stay).
pub fn mask_identifiers(value: &str) -> String {
    mask(value).unwrap_or_else(|()| "[hidden]".to_string())
}

fn mask(value: &str) -> Result<String, ()> {
    static URL_HOST: OnceLock<Option<Regex>> = OnceLock::new();
    static BARE_HOST: OnceLock<Option<Regex>> = OnceLock::new();
    static IPV6: OnceLock<Option<Regex>> = OnceLock::new();
    static IPV4: OnceLock<Option<Regex>> = OnceLock::new();
    static UUID: OnceLock<Option<Regex>> = OnceLock::new();
    static LONG_ID: OnceLock<Option<Regex>> = OnceLock::new();
    static USER_FOLDER: OnceLock<Option<Regex>> = OnceLock::new();
    let url_host = regex(&URL_HOST, r#"(?i)\b([a-z][a-z0-9+.-]{0,31}://)([^\s/:?#\[\]"'<>]{1,255})"#)?;
    let bare_host = regex(
        &BARE_HOST,
        r"(?i)(?<![A-Za-z0-9@._-])(?:[a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?\.){1,8}(?:com|net|org|io|dev|app|ai|co|me|xyz|run|cloud|site|online|tech|info|biz|pro|eu|uk|de|pl|fr|es|it|nl|be|at|ch|se|no|dk|fi|cz|ru|ua|jp|cn|kr|in|br|mx|au|nz|ca|us|tv|gg|sh|cc|local|lan|internal|home|arpa)(?![A-Za-z0-9_-]|\.[A-Za-z0-9]|\()",
    )?;
    let ipv6 = regex(
        &IPV6,
        r"(?i)\b[0-9a-f]{1,4}(?::[0-9a-f]{1,4}){3,7}\b|\b(?:[0-9a-f]{1,4}:){1,6}:(?:[0-9a-f]{1,4}(?::[0-9a-f]{1,4}){0,5})?",
    )?;
    let ipv4 = regex(&IPV4, r"(?<![0-9.])([0-9]{1,3})\.([0-9]{1,3})\.([0-9]{1,3})\.([0-9]{1,3})(?![0-9]|\.[0-9])")?;
    let uuid = regex(
        &UUID,
        r"(?i)(?<![0-9a-f])[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}(?![0-9a-f])",
    )?;
    let long_id = regex(
        &LONG_ID,
        r"(?<![A-Za-z0-9])(?:(?=[A-Za-z0-9]{0,255}[0-9])(?=[A-Za-z0-9]{0,255}[A-Za-z])[A-Za-z0-9]{16,256}|[0-9]{16,256})(?![A-Za-z0-9])",
    )?;
    let user_folder = regex(&USER_FOLDER, r#"(/(?:Users|home)/)(?!\[user\])[^/\s"'`:,;)]{1,255}"#)?;

    let text = replace(url_host, value, |caps: &Captures| {
            let whole = &caps[0];
            let host = &caps[2];
            if service_host(host) || host.chars().all(|c| c.is_ascii_digit() || c == '.') {
                whole.to_string()
            } else {
                format!("{}[host]", &caps[1])
            }
        })?;
    let text = replace(bare_host, &text, |caps: &Captures| {
            let host = &caps[0];
            if service_host(host) { host.to_string() } else { "[host]".to_string() }
        })?;
    let text = replace(ipv6, &text, "[ipv6]")?;
    let text = replace(ipv4, &text, |caps: &Captures| {
            let parts: Vec<u32> = (1..=4).map(|index| caps[index].parse().unwrap_or(u32::MAX)).collect();
            if parts.iter().any(|part| *part > 255) { caps[0].to_string() } else { address_kind(parts[0], parts[1]).to_string() }
        })?;
    let text = replace(uuid, &text, "[id]")?;
    let text = replace(long_id, &text, "[id]")?;
    replace(user_folder, &text, "${1}[user]")
}

#[cfg(test)]
mod tests {
    use super::mask_identifiers;

    #[test]
    fn identifiers_become_placeholders() {
        assert_eq!(mask_identifiers("https://my.example.org/x"), "https://[host]/x");
        assert_eq!(mask_identifiers("https://api.codebot.example/v1"), "https://api.codebot.example/v1");
        assert_eq!(mask_identifiers("ping 192.168.1.4 and 8.8.8.8"), "ping [private-ip] and [public-ip]");
        assert_eq!(mask_identifiers("/Users/alice/Library"), "/Users/[user]/Library");
        assert_eq!(mask_identifiers("id 123e4567-e89b-12d3-a456-426614174000"), "id [id]");
        assert_eq!(mask_identifiers("host server.local up"), "host [host] up");
    }
}
