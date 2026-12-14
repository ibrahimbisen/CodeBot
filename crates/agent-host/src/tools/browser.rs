//! The `codebot_browser` namespace of `handle`: the runtime's browser router
//! ([`codebot_runtime::tools::net::browser::router::BrowserRouter`]) over the host's browser parts.
use super::dispatch::Cx;
use super::env::Res;
use super::request::ToolRequest;
use codebot_runtime::tools::ToolError;
use codebot_runtime::tools::net::NetOutcome;

/// The error of an escaped failure from its JSON-RPC text: `Error: message` is a thrown `Error`.
pub fn escaped(text: String) -> ToolError {
    match text.strip_prefix("Error: ") {
        Some(message) => ToolError::Failed(message.to_string()),
        None => ToolError::Other(text),
    }
}

/// The `codebot_browser` branch (`request` is the TS `toolRequest`).
pub async fn handle(cx: &Cx<'_>, request: &ToolRequest) -> Res<()> {
    if let Some(url) =
        request.params.get("arguments").and_then(|arguments| arguments.get("url")).and_then(|url| url.as_str())
    {
        crate::dev_servers::dev_servers().note_opened_url(url);
    }
    match cx.env.browser_call(cx.client, request, &cx.state.primer).await? {
        NetOutcome::Answer(answer) => {
            if cx.client.running() {
                cx.client.respond(&request.id, answer);
            }
            Ok(())
        }
        NetOutcome::Cancelled => Ok(()),
        NetOutcome::Error(text) => Err(escaped(text)),
        NetOutcome::NotHandled => Err(ToolError::failed(format!(
            "Unsupported dynamic tool namespace: {}",
            super::names::CODEBOT_BROWSER_NAMESPACE
        ))),
    }
}
