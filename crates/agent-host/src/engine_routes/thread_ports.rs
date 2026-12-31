//! The answers of the `threads` port scope that are `AgentService` code or module functions of the TypeScript
//! `ThreadLifecycle` (`src/backend/agent/thread-lifecycle.ts`): the option callbacks of its constructor in
//! `agent-service.ts` (`options.*`), its hooks (`hooks.log*`, `hooks.reportMcpDrops`), the `held` callback of
//! `releaseIdleSession` (`caller.held`), the tool catalog (`toolCatalog.*`), the memory reads (`memories.*`) and the
//! app-state inputs of `developerInstructions` (`developer.context`). Also the `turns` ports that call the thread
//! lifecycle (`hooks.dropRefusedSession`, `hooks.closeRoutineSession`) and the idle release of `CodexIdleSessions`.
//!
//! The app values behind some options (the preference stores, the Vault, the provider credentials, MCP) are not in the
//! host: [`set_option_source`] gives them (the name is the `AgentServiceOptions` / `AgentService` member that
//! `agent-service.ts` reads). Until a source is set, the answer is the one of an Electron app with no such value.
//!
//! Owner: AGENT-ENGINES.
use super::{port_now, thread_calls, workspace};
use crate::error::AgentError;
use crate::host::AgentHost;
use crate::idle_sessions::IdleRelease;
use crate::ports::Answer;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::{Arc, PoisonError, RwLock};

/// An app value behind an option: called with the option's arguments.
pub type OptionSource = Arc<dyn Fn(&[Value]) -> Value + Send + Sync>;

/// The sources of the options (one per host, in [`super::EngineRoutes`]).
#[derive(Default)]
pub struct OptionSources {
    sources: RwLock<HashMap<&'static str, OptionSource>>,
}

/// The names that [`set_option_source`] takes, with what each source answers:
/// - `agentEnvironment` `()`: the environment of the agents' processes (`credentials.agentEnvironment`, AGENT-PROV);
/// - `computerUseInputRefused` `()`: a boolean (`options.computerUseInputRefused`);
/// - `passwordVaultConnected` `()`: a boolean (`options.passwordVault?.connected()`, CONN);
/// - `vaultItems` `(agentId)`: `{available, cards, contacts}` (`options.vaultItems`, CONN);
/// - `responseStyle` `()`: the response style (`options.responseStyle`, the host personality);
/// - `replyRule` `()`: the app's reply rule or null (`options.replyRule`, the reply-rule preference);
/// - `workingStyle` `()`: the working style or null (`options.workingStyle`, the working-style preference);
/// - `userInstructions` `(provider)`: the text of the user's `~/.claude` instructions for a provider other than
///   Claude, or null (the user setup is off, or there is no file);
/// - `skillLearning` `()`: the skill-learning mode (`options.skillLearning`);
/// - `memoryReview` `()`: a boolean (`#memoryReview.running()`, RT-WIRE3);
/// - `sectionTeammates` `(agentId)`: the section teammates or null (`AgentService.sectionTeammates`);
/// - `mcpServers` `(agentId)`, `mcpToolRuntimes` `()`, `mcpProxiedServerIds` `(configs)`, `mcpProxyFingerprint`
///   `(configs)`: the MCP part (AGENT-ATTN);
/// - `autoApproves` `(agentId)`: a boolean (`approvalAutomation.autoApproves(agentId)`, the approval preference);
/// - `turnLimit` `()`: the chosen turn limit, a number, `"unlimited"` or null (`hostTurnLimits?.turnLimit()`, for the
///   drain's `memory.turnLimit`).
pub const OPTION_SOURCES: &[&str] = &[
    "agentEnvironment",
    "computerUseInputRefused",
    "passwordVaultConnected",
    "vaultItems",
    "responseStyle",
    "replyRule",
    "workingStyle",
    "userInstructions",
    "skillLearning",
    "memoryReview",
    "sectionTeammates",
    "mcpServers",
    "mcpToolRuntimes",
    "mcpProxiedServerIds",
    "mcpProxyFingerprint",
    "turnLimit",
    "autoApproves",
];

/// Sets the app value behind an option (one of [`OPTION_SOURCES`]; a later source replaces an earlier one).
pub fn set_option_source(host: &AgentHost, name: &'static str, source: OptionSource) {
    if !OPTION_SOURCES.contains(&name) {
        tracing::warn!(name, "The thread lifecycle has no such option.");
        return;
    }
    host.engine_routes().options().sources.write().unwrap_or_else(PoisonError::into_inner).insert(name, source);
}

/// The source of an option and its answer, `None` when no source is set.
fn source(host: &AgentHost, name: &str, args: &[Value]) -> Option<Value> {
    let source = host.engine_routes().options().sources.read().unwrap_or_else(PoisonError::into_inner).get(name).cloned();
    source.map(|source| source(args))
}

/// `approvalAutomation.autoApproves(agentId)`: the saved setting; false while the app gives no source.
pub fn auto_approves(host: &AgentHost, agent_id: &str) -> bool {
    source(host, "autoApproves", &[json!(agent_id)]).and_then(|value| value.as_bool()).unwrap_or(false)
}

/// The answer of the source of an option, `None` when no source is set.
pub(crate) fn option(host: &AgentHost, name: &str, args: &[Value]) -> Option<Value> {
    source(host, name, args)
}

/// `DEFAULT_RESPONSE_STYLE` of the contracts.
const DEFAULT_RESPONSE_STYLE: &str = "classic";

/// `DEFAULT_WORKING_STYLE` of `ipc-working-style.ts`.
pub const DEFAULT_WORKING_STYLE: &str = "I am the CEO and you are the manager. I want to be able to talk to you at any time, and I cannot reach you while you work through a long task yourself. So when I give you a task, please hand it to a background subagent, with a separate one for each independent part so that they run side by side. Brief each one fully, because it does not see our chat. Tell me in one line what you handed out, then end your turn so that the chat is free. When the work comes back, check it and report it to me. Answer questions and quick status requests directly. Approvals still come to me through you, so bring me a decision or a risky step instead of letting a subagent decide it. If you are the subagent, do the work yourself and do not pass it on.";

/// `HISTORY_IMPORTED_EVENT` of `agent-history-transfer.ts`.
const HISTORY_IMPORTED_EVENT: &str = "thread.history-imported";

/// `value ?? fallback` of a string value (`null` and `undefined` take the fallback).
fn text_or<'a>(value: Option<&'a Value>, fallback: &'a str) -> std::borrow::Cow<'a, str> {
    match value {
        None | Some(Value::Null) => fallback.into(),
        Some(Value::String(text)) => text.as_str().into(),
        Some(other) => other.to_string().into(),
    }
}

/// `text.trim()` of JavaScript (the white space of `String.prototype.trim`).
fn js_trim(text: &str) -> &str {
    text.trim_matches(|c: char| c.is_whitespace() || c == '\u{feff}')
}

/// `agentReplyRule(agentId, globalRule)`: `effectiveReplyRule(project?.replyRule, globalRule)`.
pub fn reply_rule(host: &AgentHost, agent_id: &str) -> String {
    let project = workspace::project_context(host, agent_id).and_then(|project| project.get("replyRule").cloned());
    let global = source(host, "replyRule", &[]);
    let rule = match project.filter(|rule| !rule.is_null()) {
        Some(rule) => Some(rule),
        None => global.filter(|rule| !rule.is_null()),
    };
    js_trim(&text_or(rule.as_ref(), codebot_runtime::thread_lifecycle::provider::DEFAULT_REPLY_RULE)).to_string()
}

/// `effectiveWorkingStyle(options.workingStyle?.())`.
pub fn working_style(host: &AgentHost) -> String {
    let style = source(host, "workingStyle", &[]);
    js_trim(&text_or(style.as_ref(), DEFAULT_WORKING_STYLE)).to_string()
}

/// `store.database.threadHasEvent(threadId, eventType)`.
fn thread_has_event(host: &AgentHost, thread_id: &str, event_type: &str) -> Result<bool, String> {
    host.with_db(|db| {
        db.connection()
            .prepare(
                "SELECT 1 FROM orchestration_events
           WHERE aggregate_type = 'thread' AND aggregate_id = ? AND event_type = ? LIMIT 1",
            )
            .and_then(|mut statement| statement.exists([thread_id, event_type]))
            .map_err(|error| error.to_string())
    })
    .map_err(|error| error.message)?
}

/// The `held` callback of `releaseIdleSession` (`agent-service.ts`): the service stops, the agent runs a turn, or it
/// waits for the user.
fn held(host: &Arc<AgentHost>, agent_id: &str) -> Result<bool, String> {
    if host.is_stopping() || crate::conversation::runs_turn(host, agent_id).map_err(|error| error.message)? {
        return Ok(true);
    }
    let agent = agent_id.to_string();
    crate::attention::step(host, move |registry, _| registry.has_attention_for(&agent)).map_err(|error| error.message)
}

/// `encodeURIComponent(text)`.
fn encode_uri_component(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for byte in text.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'!' | b'~' | b'*' | b'\'' | b'(' | b')' => {
                out.push(byte as char)
            }
            other => out.push_str(&format!("%{other:02X}")),
        }
    }
    out
}

/// `shellQuote(value)` of `automation-command.ts`.
fn shell_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

/// `powerShellQuote(value)`.
fn power_shell_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "''"))
}

/// `join(root, name)` of `node:path` on this computer.
fn join(root: &str, name: &str) -> String {
    std::path::Path::new(root).join(name).display().to_string()
}

/// `automationRunCommand({root, agentId, routineId, payload, waitId, platform})` of `automation-command.ts`.
pub fn automation_run_command(
    root: &str,
    agent_id: &str,
    routine_id: &str,
    payload: &str,
    wait_id: Option<&str>,
    platform: &str,
) -> String {
    let path = format!("/v1/agents/{}/routines/{}/run", encode_uri_component(agent_id), encode_uri_component(routine_id));
    let url = join(root, "url");
    let body = match wait_id.filter(|wait| !wait.is_empty()) {
        Some(wait) => json!({ "payload": payload, "waitId": wait }),
        None => json!({ "payload": payload }),
    }
    .to_string();
    if platform == "win32" {
        return [
            "Invoke-RestMethod -Method Post".to_string(),
            format!("-Uri ((Get-Content -Raw {}).Trim() + {})", power_shell_quote(&url), power_shell_quote(&path)),
            format!(
                "-Headers @{{ Authorization = 'Bearer ' + (Get-Content -Raw {}).Trim() }}",
                power_shell_quote(&join(root, "token"))
            ),
            format!("-ContentType 'application/json' -Body {}", power_shell_quote(&body)),
        ]
        .join(" ");
    }
    [
        format!("curl -sS -X POST \"$(cat {}){path}\"", shell_quote(&url)),
        format!("-H @{}", shell_quote(&join(root, "headers"))),
        format!("-H 'Content-Type: application/json' -d {}", shell_quote(&body)),
    ]
    .join(" ")
}

/// `developer.context [agent]`: the app-state inputs of `developerInstructions` (the `developerContext` of the
/// recorder `record-thread-start.ts`).
pub fn developer_context(host: &AgentHost, agent: &Value) -> Result<Value, String> {
    let agent_id = agent.get("id").and_then(Value::as_str).unwrap_or_default();
    let project = workspace::project_context(host, agent_id);
    let main_folder = project.as_ref().and_then(|project| project.get("mainFolder")).cloned();
    let folders: Vec<Value> = workspace::existing_agent_folders(host, agent)
        .into_iter()
        .filter(|folder| main_folder.as_ref() != Some(folder))
        .collect();
    let platform = super::platform();
    let store = host.store().map_err(|error| error.message)?;
    let root = store.automation_root().display().to_string();
    let workspace_path = agent.get("workspacePath").and_then(Value::as_str).unwrap_or_default();
    let skill_path = std::path::Path::new(workspace_path).join(".agents").join("skills").join("<name>").join("SKILL.md");
    let gate = host.tools().gate_for(host, agent_id);
    let mut context = json!({
        "platform": platform,
        "browserAllowed": gate.browser,
        "missingTools": codebot_runtime::tool_catalog::missing_tools(&gate),
        // The agent's project: its working directory text and the project's rules (`projectWorkingDirectoryText`,
        // `projectInstructionLines`).
        "project": project.as_ref().map_or(Value::Null, |project| project_prompt(project, workspace_path)),
        // Rust only: an agent in a project uses the project's main folder as its shared folder.
        "sharedRoot": workspace::agent_shared_root(host, agent),
        "folders": folders,
        "excluded": workspace::workspace_excluded_folders(host, agent),
        "lockLines": workspace::lock_instructions(host, agent, &folders),
        "automationCommand": automation_run_command(&root, agent_id, "<routineId>", "<what happened>", Some("<waitId>"), platform),
        "workspaceSkillPath": skill_path.display().to_string(),
    });
    if host.member_of_agent(agent.get("id").and_then(Value::as_str).unwrap_or_default()).is_some() {
        context["ownSetupOnly"] = json!(true);
    }
    Ok(context)
}

/// `{ workingDirectoryText, instructionLines }` of an agent's project context.
fn project_prompt(project: &Value, own_folder: &str) -> Value {
    let field = |key: &str| project.get(key).and_then(Value::as_str).unwrap_or_default();
    let folders: Vec<String> =
        project.get("folders").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str).map(str::to_string).collect();
    let context = codebot_workflows::project::AgentProjectContext {
        project_name: field("projectName"),
        main_folder: field("mainFolder"),
        workspace: project.get("workspace").and_then(Value::as_str).filter(|w| !w.is_empty()).unwrap_or(field("mainFolder")),
        folders: &folders,
        reply_rule: project.get("replyRule").and_then(Value::as_str),
        instructions: field("instructions"),
    };
    json!({
        "workingDirectoryText": codebot_workflows::project::working_directory_text(&context, own_folder),
        "instructionLines": codebot_workflows::project::instruction_lines(&context),
    })
}

/// A log line of the thread lifecycle's hooks: the error of a hook argument as the TS logger shows it.
fn error_text(value: &Value) -> String {
    crate::ports::error_text(value).map_or_else(|| super::drain::reported_error(value).message, str::to_string)
}

/// Registers the answers of this module.
pub(super) fn register_ports(host: &Arc<AgentHost>) {
    let ports = host.ports();
    let weak = Arc::downgrade(host);
    let scope = "threads";
    let arg_text = |request: &crate::ports::PortRequest<'_>, index: usize| request.arg(index).as_str().unwrap_or_default().to_string();

    // ---- options.* (the `ThreadLifecycle` options of `agent-service.ts`) ----
    ports.answer(scope, "options.agentEnvironment", port_now(&weak, |host, _| {
        Ok(source(host, "agentEnvironment", &[]).unwrap_or_else(|| json!({})))
    }));
    ports.answer(scope, "options.asksFirst", port_now(&weak, move |host, request| {
        // `!approvalAutomation.autoApproves(agentId)` (the app always has its approval automation).
        Ok(json!(!auto_approves(host, &arg_text(request, 0))))
    }));
    ports.answer(scope, "options.computerUseInputRefused", port_now(&weak, |host, _| {
        Ok(json!(source(host, "computerUseInputRefused", &[]).is_some_and(|value| workspace::truthy(&value))))
    }));
    ports.answer(scope, "options.passwordVaultConnected", port_now(&weak, |host, _| {
        Ok(json!(source(host, "passwordVaultConnected", &[]).is_some_and(|value| workspace::truthy(&value))))
    }));
    ports.answer(scope, "options.vaultItems", port_now(&weak, |host, request| {
        let items = source(host, "vaultItems", request.args).unwrap_or(Value::Null);
        let flag = |key: &str| items.get(key).is_some_and(workspace::truthy);
        Ok(json!({ "available": flag("available"), "cards": flag("cards"), "contacts": flag("contacts") }))
    }));
    ports.answer(scope, "options.responseStyle", port_now(&weak, |host, _| {
        Ok(source(host, "responseStyle", &[]).filter(|style| !style.is_null()).unwrap_or_else(|| json!(DEFAULT_RESPONSE_STYLE)))
    }));
    ports.answer(scope, "options.replyRule", port_now(&weak, move |host, request| Ok(json!(reply_rule(host, &arg_text(request, 0))))));
    ports.answer(scope, "options.userInstructions", port_now(&weak, |host, request| {
        Ok(source(host, "userInstructions", request.args).unwrap_or(Value::Null))
    }));
    ports.answer(scope, "options.workingStyle", port_now(&weak, |host, _| Ok(json!(working_style(host)))));
    ports.answer(scope, "options.threadsOnRequest", port_now(&weak, |host, _| Ok(json!(host.tools().gate().threads_on_request))));
    ports.answer(scope, "options.skillRevision", port_now(&weak, |host, _| {
        Ok(json!(source(host, "skillLearning", &[]).is_some_and(|mode| mode == "automatic")))
    }));
    ports.answer(scope, "options.memoryReview", port_now(&weak, |host, _| {
        Ok(json!(source(host, "memoryReview", &[]).is_some_and(|value| workspace::truthy(&value))))
    }));
    ports.answer(scope, "options.sharedWithLimited", port_now(&weak, move |host, request| {
        let agent_id = arg_text(request, 0);
        Ok(json!(!host.services().host().sharing_limited_members(&agent_id).is_empty()))
    }));
    ports.answer(scope, "options.sectionTeammates", port_now(&weak, |host, request| {
        Ok(source(host, "sectionTeammates", request.args).unwrap_or(Value::Null))
    }));
    ports.answer(scope, "options.importedHistory", port_now(&weak, move |host, request| {
        thread_has_event(host, &arg_text(request, 0), HISTORY_IMPORTED_EVENT).map(Value::Bool)
    }));
    ports.answer(scope, "options.mcpServers", port_now(&weak, |host, request| {
        Ok(source(host, "mcpServers", request.args).unwrap_or_else(|| json!([])))
    }));
    ports.answer(scope, "options.mcpToolRuntimes", port_now(&weak, |host, _| {
        Ok(source(host, "mcpToolRuntimes", &[]).unwrap_or(Value::Null))
    }));
    ports.answer(scope, "options.mcpProxiedServerIds", port_now(&weak, |host, request| {
        Ok(source(host, "mcpProxiedServerIds", request.args).unwrap_or_else(|| json!([])))
    }));
    ports.answer(scope, "options.mcpProxyFingerprint", port_now(&weak, |host, request| {
        Ok(source(host, "mcpProxyFingerprint", request.args).unwrap_or(Value::Null))
    }));

    // ---- hooks (`ThreadLifecycleHooks` of `agent-service.ts`) ----
    ports.answer(scope, "hooks.logRecovery", |request| {
        let text = |index: usize| request.arg(index).as_str().unwrap_or_default().to_string();
        tracing::warn!(agent_id = text(0), provider = text(1), outcome = text(2), "Recovered an unavailable provider session.");
        Ok(Value::Null)
    });
    ports.answer(scope, "hooks.logReleaseFailure", |request| {
        let provider = request.arg(0).as_str().unwrap_or_default().to_string();
        tracing::warn!(provider, error = error_text(request.arg(1)), "Could not close a replaced provider session.");
        Ok(Value::Null)
    });
    ports.answer(scope, "hooks.logHandoffReadFailure", |request| {
        let provider = request.arg(0).as_str().unwrap_or_default().to_string();
        tracing::warn!(provider, error = error_text(request.arg(1)), "Could not read the work steps of an earlier provider session.");
        Ok(Value::Null)
    });
    ports.answer(scope, "hooks.reportMcpDrops", |request| {
        // `#mcp.reportDrops(provider, drops)` (AGENT-ATTN): until the MCP part is in, the drops are logged.
        let provider = request.arg(0).as_str().unwrap_or_default().to_string();
        let drops = request.arg(1).as_array().map_or(0, Vec::len);
        tracing::warn!(provider, drops, "MCP servers were left out of a provider session.");
        Ok(Value::Null)
    });
    ports.answer(scope, "caller.held", port_now(&weak, move |host, request| held(host, &arg_text(request, 0)).map(Value::Bool)));

    // ---- module functions ----
    ports.answer(scope, "toolCatalog.visibleDynamicTools", port_now(&weak, move |host, request| {
        Ok(json!(codebot_runtime::tool_catalog::visible_dynamic_tools(&arg_text(request, 0), &host.tools().gate_for(host, &arg_text(request, 1)))))
    }));
    ports.answer(scope, "toolCatalog.toolCatalogNames", port_now(&weak, move |host, request| {
        Ok(json!(codebot_runtime::tool_catalog::tool_catalog_names(&arg_text(request, 0), &host.tools().gate_for(host, &arg_text(request, 1)))))
    }));
    ports.answer(scope, "developer.context", port_now(&weak, |host, request| developer_context(host, request.arg(0))));
    // `workspace-instructions.ts` (RT-WIRE3's `instructions` functions), off the agent thread.
    ports.answer_async(scope, "workspaceInstructions.promptInstructionsFile", move |request| {
        let workspace = arg_text(request, 0);
        let cli_reads: Vec<String> =
            request.arg(1).as_array().into_iter().flatten().filter_map(Value::as_str).map(str::to_string).collect();
        Answer::Later(Box::pin(async move {
            tokio::task::spawn_blocking(move || crate::instructions::prompt_instructions_file(&workspace, &cli_reads))
                .await
                .map_err(|error| error.to_string())
        }))
    });
    ports.answer_async(scope, "workspaceInstructions.missingInstructionFileNames", move |request| {
        let workspace = arg_text(request, 0);
        Answer::Later(Box::pin(async move {
            tokio::task::spawn_blocking(move || json!(crate::instructions::missing_instruction_file_names(&workspace)))
                .await
                .map_err(|error| error.to_string())
        }))
    });
    // `AgentMemories` of the service (REV-BD's `host.memories()`).
    ports.answer(scope, "memories.limit", port_now(&weak, |host, _| Ok(json!(host.memories().with(host, |memories| memories.limit())))));
    ports.answer(scope, "memories.listFor", port_now(&weak, move |host, request| {
        let agent_id = arg_text(request, 0);
        let list = host.memories().with(host, |memories| memories.list_for(&agent_id)).map_err(|error| error.to_string())?;
        serde_json::to_value(list).map_err(|error| error.to_string())
    }));
    ports.answer(scope, "memories.essentialFor", port_now(&weak, move |host, request| {
        let agent_id = arg_text(request, 0);
        let list = host.memories().with(host, |memories| memories.essential_for(&agent_id)).map_err(|error| error.to_string())?;
        serde_json::to_value(list).map_err(|error| error.to_string())
    }));

    // ---- the `turns` ports that call the thread lifecycle ----
    let drop_host = weak.clone();
    ports.answer_async("turns", "hooks.dropRefusedSession", move |request| {
        let Some(host) = drop_host.upgrade() else { return Answer::Now(Err(AgentError::text("error.app.notReady").message)) };
        let (agent_id, thread_id) = (arg_text(request, 0), arg_text(request, 1));
        Answer::Later(Box::pin(async move {
            thread_calls::drop_refused_provider_session(&host, &agent_id, &thread_id).await.map_err(|error| error.message)?;
            Ok(Value::Null)
        }))
    });
    let close_host = weak.clone();
    ports.answer_async("turns", "hooks.closeRoutineSession", move |request| {
        let Some(host) = close_host.upgrade() else { return Answer::Now(Err(AgentError::text("error.app.notReady").message)) };
        let thread_id = arg_text(request, 0);
        let archive = request.arg(1).as_bool().unwrap_or(false);
        match thread_calls::close_routine_thread(&host, &thread_id, archive) {
            Ok(Some(closing)) => Answer::Later(Box::pin(async move { closing.await.map_err(|error| error.message) })),
            Ok(None) => Answer::Now(Ok(Value::Null)),
            Err(error) => Answer::Now(Err(error.message)),
        }
    });

    // ---- `CodexIdleSessions.release`: `#threads.releaseIdleSession(threadId, client, held)` ----
    host.idle_sessions().set_release(Arc::new(|host, thread_id, client| {
        Box::pin(async move {
            match thread_calls::release_idle_session(&host, &thread_id, &client).await {
                Ok(release) => release,
                Err(error) => {
                    tracing::warn!(thread_id, error = %error.message, "An idle provider session was not released.");
                    IdleRelease::Held
                }
            }
        })
    }));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encode_uri_component_as_javascript() {
        assert_eq!(encode_uri_component("<routineId>"), "%3CroutineId%3E");
        assert_eq!(encode_uri_component("a b/c?d=é!*'()~"), "a%20b%2Fc%3Fd%3D%C3%A9!*'()~");
    }

    #[cfg_attr(windows, ignore = "the recording has POSIX paths")]
    #[test]
    fn the_automation_command_of_a_routine_run() {
        let command = automation_run_command("/data/automation", "agent 1", "<routineId>", "<what happened>", Some("<waitId>"), "darwin");
        assert_eq!(
            command,
            "curl -sS -X POST \"$(cat '/data/automation/url')/v1/agents/agent%201/routines/%3CroutineId%3E/run\" -H @'/data/automation/headers' -H 'Content-Type: application/json' -d '{\"payload\":\"<what happened>\",\"waitId\":\"<waitId>\"}'"
        );
        let command = automation_run_command("/it's", "a", "r", "p", None, "win32");
        assert!(command.starts_with("Invoke-RestMethod -Method Post -Uri ((Get-Content -Raw '/it''s"), "{command}");
        assert!(command.ends_with("-ContentType 'application/json' -Body '{\"payload\":\"p\"}'"), "{command}");
    }

    #[test]
    fn js_trim_removes_the_bom_too() {
        assert_eq!(js_trim("\u{feff} rule \n"), "rule");
    }
}
