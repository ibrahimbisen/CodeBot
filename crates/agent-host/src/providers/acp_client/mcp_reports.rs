use super::super::{McpServerSource, diagnostics};
use super::lock;
use crate::texts::{Param, text_with};
use codebot_providers::acp_mcp::is_reserved_name;
use codebot_runtime::redaction::redact_text;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// A session that was closed this short time ago cannot start its servers any more: that is no failure.
const CLOSED_LATELY: Duration = Duration::from_secs(60);

/// `#reportMcpServerFailure`: what the user hears about MCP servers of the settings that the agent could not start.
pub(super) struct McpReports {
    provider: String,
    label: String,
    source: Option<Arc<dyn McpServerSource>>,
    /// The name that the agent got for a server, with its name in the settings (`#savedMcpServerName`).
    names: Mutex<HashMap<String, String>>,
    closed: Mutex<HashMap<String, Instant>>,
}

impl McpReports {
    pub(super) fn new(provider: &str, label: &str, source: Option<Arc<dyn McpServerSource>>) -> Arc<Self> {
        Arc::new(Self { provider: provider.into(), label: label.into(), source, names: Mutex::default(), closed: Mutex::default() })
    }

    pub(super) fn handed_over(&self, names: Vec<(String, String)>) {
        lock(&self.names).extend(names);
    }

    pub(super) fn opened(&self, thread: &str) {
        lock(&self.closed).remove(thread);
    }

    pub(super) fn closed(&self, thread: &str) {
        let mut closed = lock(&self.closed);
        closed.retain(|_, at| at.elapsed() < CLOSED_LATELY);
        closed.insert(thread.into(), Instant::now());
    }

    /// The agent says that it could not start a server (`{threadId, name, reason}`), or that it cannot read one of its
    /// tools (`{threadId, name, tool}`). A server of the agent's own settings is not reported; the answer is the
    /// diagnostic about one of CodeBot's own servers.
    pub(super) fn failed(&self, failure: &Value) -> Option<String> {
        let text = |key: &str| failure.get(key).and_then(Value::as_str).unwrap_or_default();
        let (name, reason) = (text("name"), redact_text(text("reason")));
        let closed = lock(&self.closed).get(text("threadId")).is_some_and(|at| at.elapsed() < CLOSED_LATELY);
        if closed || diagnostics::is_mcp_session_closing_diagnostic(&reason) {
            tracing::warn!(provider = %self.provider, server = name, %reason, "An ACP agent did not start an MCP server of a closing session.");
            return None;
        }
        if is_reserved_name(name) {
            return Some(format!("{} could not start CodeBot's MCP server {name}: {reason}", self.label));
        }
        let Some(saved) = lock(&self.names).get(name).cloned() else { return None };
        if let Some(tool) = failure.get("tool").and_then(Value::as_str) {
            tracing::warn!(provider = %self.provider, server = %saved, %tool, "An ACP agent does not take a tool of an MCP server.");
            self.not_started(&saved, &text_with("error.backend.mcpToolSchemaRefused", &[("tool", Param::Text(tool))]));
            return None;
        }
        tracing::warn!(provider = %self.provider, server = %saved, %reason, "An ACP agent could not start an MCP server.");
        let kind = diagnostics::mcp_provider_failure_kind(&reason);
        if matches!(kind, "sign_in" | "timeout") {
            let detail = text_with(
                diagnostics::mcp_provider_failure_text(kind),
                &[("provider", Param::Text(&self.label)), ("name", Param::Text(&saved))],
            );
            self.report(json!({ "name": saved, "reason": "failed_in_provider", "detail": detail, "signIn": kind == "sign_in" }));
        } else {
            self.not_started(&saved, &text_with("error.backend.mcpServerFailedToStart", &[("reason", Param::Text(&reason))]));
        }
        None
    }

    /// `onStartAbandoned` of a relayed server: the agent stopped waiting for its start.
    pub(super) fn start_abandoned(&self, name: &str) {
        let saved = lock(&self.names).get(name).cloned().unwrap_or_else(|| name.into());
        self.not_started(&saved, &text_with("error.backend.mcpServerStartAbandoned", &[("provider", Param::Text(&self.label))]));
    }

    fn not_started(&self, name: &str, detail: &str) {
        self.report(json!({ "name": name, "reason": "failed_to_start", "detail": detail }));
    }

    fn report(&self, drop: Value) {
        if let Some(source) = &self.source {
            source.report_drops(&self.provider, &json!([drop]));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Default)]
    struct Settings(Mutex<Vec<Value>>);

    impl McpServerSource for Settings {
        fn usable(&self, _: Option<String>, _: bool) -> super::super::super::BoxFuture<Result<Vec<Value>, String>> {
            Box::pin(async { Ok(Vec::new()) })
        }

        fn report_drops(&self, provider: &str, drops: &Value) {
            lock(&self.0).push(json!([provider, drops[0]["name"], drops[0]["reason"], drops[0]["signIn"], drops[0]["detail"]]));
        }

        fn secret_values(&self) -> Vec<String> {
            Vec::new()
        }
    }

    #[test]
    fn a_server_that_the_agent_could_not_start_is_reported_under_its_name_in_the_settings() {
        let settings = Arc::new(Settings::default());
        let reports = McpReports::new("grok", "Grok", Some(settings.clone()));
        reports.handed_over(vec![("My_notes".into(), "My notes".into())]);
        let failure = |thread: &str, name: &str, reason: &str| json!({ "threadId": thread, "name": name, "reason": reason });

        assert_eq!(reports.failed(&failure("t", "My_notes", "spawn ENOENT")), None);
        assert_eq!(reports.failed(&failure("t", "My_notes", "HTTP 401 Unauthorized")), None);
        assert_eq!(reports.failed(&failure("t", "own-of-grok", "spawn ENOENT")), None);
        reports.closed("old");
        assert_eq!(reports.failed(&failure("old", "My_notes", "handshake_failed")), None);
        reports.start_abandoned("My_notes");
        assert_eq!(reports.failed(&json!({ "threadId": "t", "name": "My_notes", "tool": "find" })), None);
        let own = reports.failed(&failure("t", "codebot", "refused"));
        assert_eq!(own.as_deref(), Some("Grok could not start CodeBot's MCP server codebot: refused"));

        let told = lock(&settings.0).clone();
        assert_eq!(told.len(), 4, "{told:?}");
        assert_eq!(told[0], json!(["grok", "My notes", "failed_to_start", null, "The server did not start: spawn ENOENT"]));
        assert_eq!((&told[1][1], &told[1][2], &told[1][3]), (&json!("My notes"), &json!("failed_in_provider"), &json!(true)));
        assert!(told[2][4].as_str().unwrap().starts_with("Grok stopped waiting before the server started"), "{told:?}");
        assert!(told[3][4].as_str().unwrap().starts_with("Its tool find has an input format that this provider cannot read."), "{told:?}");
    }
}
