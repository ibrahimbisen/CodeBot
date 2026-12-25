//! The tools of the Rust tools engine (`runtime:tools.*`, [`codebot_runtime::host_ports::tools`]): the Velm, sidebar
//! and data tools. `#rustTool(route, client, toolRequest)` and `RustToolRoute` of the TS, and the ports of scope
//! `tools` that the engine calls back.
use super::dispatch::Cx;
use super::env::{Res, ToolEnv};
use super::host_env::HostEnv;
use super::request::ToolRequest;
use crate::host::AgentHost;
use codebot_runtime::tools::ToolError;
use serde_json::{Value, json};
use std::sync::Arc;

/// The scope of the engine's ports.
pub const SCOPE: &str = "tools";

/// A reply of `runtime:tools.call`.
#[derive(Debug, Clone, PartialEq)]
pub enum RustOutcome {
    /// `typescript`: the engine does not answer the tool.
    NotHandled,
    /// The provider stopped waiting: no answer.
    Cancelled,
    /// A failure that escapes: the JSON-RPC error text (`String(error)`).
    Error(String),
    /// The answer, after the tool failures to remember (`{ threadId, tool, answer }`).
    Answer { answer: Value, remembered: Vec<Value> },
}

impl RustOutcome {
    /// The reply of `runtime:tools.call`.
    pub fn from_reply(reply: &Value) -> RustOutcome {
        match reply.get("outcome").and_then(Value::as_str) {
            Some("answer") => RustOutcome::Answer {
                answer: reply.get("answer").cloned().unwrap_or(Value::Null),
                remembered: reply.get("remembered").and_then(Value::as_array).cloned().unwrap_or_default(),
            },
            Some("cancelled") => RustOutcome::Cancelled,
            Some("error") => {
                RustOutcome::Error(reply.get("message").and_then(Value::as_str).unwrap_or_default().to_string())
            }
            _ => RustOutcome::NotHandled,
        }
    }
}

/// `rustTools?.owns(tool) && (yield* this.#rustTool(rustTools, client, toolRequest))`.
pub async fn rust_tool(cx: &Cx<'_>, request: &ToolRequest, tool: &str) -> Res<bool> {
    if !cx.env.rust_tool_owns(tool).await? {
        return Ok(false);
    }
    match cx.env.rust_tool_call(&request.params, &request.signal).await? {
        RustOutcome::NotHandled => Ok(false),
        RustOutcome::Cancelled => Ok(true),
        // `Effect.die(new RustToolError(message))`: its `String(error)` is the message.
        RustOutcome::Error(message) => Err(ToolError::Other(message)),
        RustOutcome::Answer { answer, remembered } => {
            for failure in &remembered {
                let text = |key: &str| failure.get(key).and_then(Value::as_str).unwrap_or_default();
                let answer = failure.get("answer").unwrap_or(&Value::Null);
                cx.state.failures.remember(text("threadId"), text("tool"), answer, cx.env.now_ms());
            }
            cx.client.respond(&request.id, answer);
            Ok(true)
        }
    }
}

/// Registers the ports of scope `tools`. The Velm guard, the sidebar layout and the channel ids answer from the host.
/// The host has no MCP gateway: redaction for agents masks no MCP value.
pub fn register_ports(host: &Arc<AgentHost>) {
    let ports = host.ports();
    let weak = Arc::downgrade(host);
    let with_host = move || weak.upgrade().ok_or_else(|| crate::texts::text("error.app.notReady"));
    {
        let with_host = with_host.clone();
        ports.answer(SCOPE, "conversation.agentForThread", move |request| {
            let host = with_host()?;
            let thread = request.str_arg(0)?.to_string();
            let agent = host.conversation().with(&host, |runtime| runtime.registry.agent_for_thread(&thread).map(str::to_string))?;
            Ok(agent.map_or(Value::Null, Value::String))
        });
    }
    {
        let with_host = with_host.clone();
        ports.answer(SCOPE, "hooks.redactMcp", move |request| Ok(json!(with_host()?.redact_mcp(request.str_arg(0)?))));
    }
    {
        let with_host = with_host.clone();
        ports.answer(SCOPE, "logging.redactText", move |request| {
            Ok(json!(with_host()?.parts().redact_text(request.str_arg(0)?)))
        });
    }
    {
        let with_host = with_host.clone();
        ports.answer(SCOPE, "ids.agents", move |_| {
            let host = with_host()?;
            let store = host.store().map_err(|error| error.message)?;
            let ids: Vec<Value> = store.list().into_iter().filter_map(|agent| agent.get("id").cloned()).collect();
            Ok(Value::Array(ids))
        });
    }
    {
        let with_host = with_host.clone();
        ports.answer(SCOPE, "hooks.redactMcpForAgent", move |request| {
            let env = HostEnv::detached(&with_host()?);
            env.redact_mcp_for_agent(request.str_arg(0)?).map(Value::String).map_err(|error| error.message())
        });
    }
    {
        let with_host = with_host.clone();
        ports.answer(SCOPE, "velm.fromRemoteMember", move |request| {
            let env = HostEnv::detached(&with_host()?);
            let remote = super::turn::from_remote_member_in(&env, request.str_arg(0)?, request.str_arg(1)?);
            remote.map(Value::Bool).map_err(|error| error.message())
        });
    }
    {
        let with_host = with_host.clone();
        ports.answer(SCOPE, "velm.visibleToMembers", move |request| {
            let env = HostEnv::detached(&with_host()?);
            env.crm_agent_visible_to_members(request.str_arg(0)?).map(Value::Bool).map_err(|error| error.message())
        });
    }
    {
        let with_host = with_host.clone();
        ports.answer(SCOPE, "velm.externalOrChannel", move |request| {
            let env = HostEnv::detached(&with_host()?);
            let execution = env.public_thread_id(request.str_arg(0)?, request.str_arg(1)?).map_err(|error| error.message())?;
            let external = env.link_for_thread(&execution).map_err(|error| error.message())?.is_some()
                || env.channel_for_thread(&execution).map_err(|error| error.message())?.is_some();
            Ok(Value::Bool(external))
        });
    }
    {
        let with_host = with_host.clone();
        ports.answer(SCOPE, "sidebar.getSnapshot", move |_| {
            let host = with_host()?;
            crate::admin::with_layout(&host, |store| Ok(store.snapshot())).map_err(|error| error.message)
        });
    }
    {
        let with_host = with_host.clone();
        ports.answer(SCOPE, "sidebar.mutate", move |request| {
            let host = with_host()?;
            let action = crate::admin::inputs::parse_sidebar_layout_action(request.arg(0)).map_err(|error| error.message)?;
            // `sidebarLayout.mutate(action, new Set(knownIds))`, then the store's `changed` event (index.ts: to the
            // window only, `forwardAgentEvent`).
            let known: Vec<String> = request
                .arg(1)
                .as_array()
                .map(|ids| ids.iter().filter_map(Value::as_str).map(str::to_string).collect())
                .unwrap_or_default();
            let (layout, changed) =
                crate::admin::with_layout(&host, |store| store.mutate(&action, &known)).map_err(|error| error.message)?;
            if changed {
                host.forward_agent_event(json!({ "type": "sidebar-layout-changed", "layout": layout }));
            }
            Ok(layout)
        });
    }
    {
        let with_host = with_host.clone();
        // `channels.store.ids()`.
        ports.answer(SCOPE, "ids.channels", move |_| {
            let host = with_host()?;
            let ids = crate::channels::store::store(&host).ids().map_err(|error| error.message)?;
            Ok(json!(ids))
        });
    }
    super::tables::register(host);
}
