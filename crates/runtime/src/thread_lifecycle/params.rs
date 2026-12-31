//! The parameters of a provider session: `#startParams`, `threadParams`, the developer instructions (`#instructions`),
//! the instruction file, the skills, the Codex configuration (`codexConfigEffect`, `codexOwnServersEffect`) and the
//! fingerprints of the tools a session started with (`toolFingerprint`, `#mcpSetFingerprint`).
//!
//! The order of the port calls is the TS evaluation order (object literals and argument lists left to right).
use super::ThreadLifecycle;
use super::ctx::{Client, Res, arr, effect, error_of, failure, gs, is_defect, is_provider_timeout, join_text, js_json, js_order, js_sort, sha256_hex, spread_into, sync, text_of, truthy};
use super::mcp::{self, COMPUTER_USE_ID, GITHUB_ID};
use super::provider::{self, descriptor};
use crate::prompts::turn_context::{memory_context, memory_context_update};
use crate::redaction::Redactor;
use crate::turn_lifecycle::TurnPorts;
use fancy_regex::Regex;
use serde_json::{Map, Value, json};
use std::collections::HashSet;
use std::sync::LazyLock;

/// `CODEX_MCP_ADAPTER_VERSION`.
const CODEX_MCP_ADAPTER_VERSION: u64 = 10;
/// `AGENT_INSTRUCTIONS_FILE_BYTES` (`INPUT_LIMITS.agentInstructionsFile * 4`).
const AGENT_INSTRUCTIONS_FILE_BYTES: u64 = 128_000;
/// `CODEX_MCP_STARTUP_GRACE_MS`.
const CODEX_MCP_STARTUP_GRACE_MS: u64 = 10_000;
const SESSION_NAME_PREFIX: &str = "CodeBot · ";

static INSTRUCTION_TAGS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)<(/?(?:codebot_)?agent_instructions)").expect("instruction tag pattern"));

/// What `#startParams` gives `#startProviderThread`.
pub(super) struct StartParams {
    pub agent: Value,
    pub mcp_servers: Vec<Value>,
    pub tool_runtimes: Value,
    pub own: Value,
    pub environment: Value,
    pub proxy: Value,
    pub instructions_file: Value,
    pub params: Map<String, Value>,
}

/// `{ ...agent, computerUse: false }`.
fn without_computer_use(agent: &Value) -> Value {
    let mut out = agent.clone();
    if let Some(o) = out.as_object_mut() {
        o.insert("computerUse".into(), json!(false));
    }
    out
}

fn put(params: &mut Map<String, Value>, key: &str, value: Option<&Value>) {
    if let Some(value) = value {
        params.insert(key.into(), value.clone());
    }
}

pub(super) fn session_name(agent: &Value) -> String {
    format!("{SESSION_NAME_PREFIX}{}", text_of(agent.get("name")))
}

pub(super) fn session_name_prefix() -> &'static str {
    SESSION_NAME_PREFIX
}

/// `instructionsFileSection(file)` of `developer-instructions.ts`.
fn instructions_file_section(file: &Value, redactor: &Redactor) -> Vec<String> {
    let Some(text) = gs(file, "text").filter(|t| !t.is_empty()) else { return Vec::new() };
    let name = text_of(file.get("fileName"));
    let mut lines = vec![
        format!("Your instruction file, {name} at your workspace root:"),
        "<agent_instructions>".to_string(),
        INSTRUCTION_TAGS.replace_all(&redactor.redact_text(text), "&lt;$1").into_owned(),
        "</agent_instructions>".to_string(),
    ];
    if truthy(file.get("truncated")) {
        lines.push(format!("This is the start of the file only; read the rest in {name}."));
    }
    lines
}

impl ThreadLifecycle {
    /// `approvalPolicy(agent)`.
    pub fn approval_policy(&self, ports: &mut dyn TurnPorts, agent: &Value) -> Res<Value> {
        let asks_first = sync(ports, "options.asksFirst", &[agent["id"].clone()])?;
        sync(ports, "workspace.codexApprovalPolicy", &[agent.clone(), asks_first])
    }

    /// `#toolRuntimes()`: `{binDirectories, commandAliases, catalogCommand?: true}` (`catalogCommand` marks that the
    /// port `toolRuntimes.catalogCommand [config]` answers).
    pub(super) fn tool_runtimes(&self, ports: &mut dyn TurnPorts) -> Res<Value> {
        let runtimes = sync(ports, "options.mcpToolRuntimes", &[])?;
        Ok(if runtimes.is_object() { runtimes } else { json!({ "binDirectories": [], "commandAliases": {} }) })
    }

    /// `#agentMcpServers(agent)`.
    pub(super) fn agent_mcp_servers(&self, ports: &mut dyn TurnPorts, agent: &Value) -> Res<Vec<Value>> {
        let configs = sync(ports, "options.mcpServers", &[agent["id"].clone()])?;
        Ok(mcp::agent_mcp_servers(arr(&configs).to_vec(), provider::computer_use_enabled(agent)))
    }

    /// `#computerUseInOwnChat(agent, publicThreadId)`.
    pub(super) fn computer_use_in_own_chat(&self, ports: &mut dyn TurnPorts, agent: &Value, public: &str) -> Res<bool> {
        if !truthy(Some(&sync(ports, "conversation.isTaskThread", &[json!(public)])?)) {
            return Ok(false);
        }
        if truthy(Some(&sync(ports, "options.routineThread", &[json!(public)])?)) {
            return Ok(false);
        }
        Ok(provider::computer_use_enabled(agent))
    }

    /// `#sessionAgent(agent, publicThreadId)`.
    pub(super) fn session_agent(&self, ports: &mut dyn TurnPorts, agent: &Value, public: &str) -> Res<Value> {
        Ok(if self.computer_use_in_own_chat(ports, agent, public)? { without_computer_use(agent) } else { agent.clone() })
    }

    /// `#runsBesideOwnChat(agent, publicThreadId)`.
    fn runs_beside_own_chat(&self, ports: &mut dyn TurnPorts, agent: &Value, public: &str) -> Res<bool> {
        if truthy(Some(&sync(ports, "conversation.isTaskThread", &[json!(public)])?)) {
            return Ok(true);
        }
        let channel = sync(ports, "conversation.channelForThread", &[json!(public)])?;
        Ok(!channel.is_null() && descriptor(gs(agent, "provider").unwrap_or("")).concurrent_turns)
    }

    /// `#workspaceOnlyParam(agent, client)`.
    fn workspace_only_param(&self, ports: &mut dyn TurnPorts, agent: &Value, client: &Client, params: &mut Map<String, Value>) -> Res<()> {
        if descriptor(&client.provider).workspace_enforcement != "tool-sandbox" || !truthy(Some(&sync(ports, "lockLevel.lockEnforced", std::slice::from_ref(agent))?)) {
            return Ok(());
        }
        let excluded = sync(ports, "workspace.workspaceExcludedFolders", std::slice::from_ref(agent))?;
        params.insert("workspaceOnly".into(), json!(true));
        if !arr(&excluded).is_empty() {
            params.insert("excludedFolders".into(), excluded);
        }
        let lock = sync(ports, "folderLock.folderLockParam", &[agent.clone(), json!(self.config.shared_root)])?;
        spread_into(params, &lock);
        Ok(())
    }

    /// `#computerUseParam`, `#mcpAgentParam`, `#channelToolsParam`, `#excludedInstructionFilesParam`.
    fn session_switches(&self, ports: &mut dyn TurnPorts, agent: &Value, client: &Client, public: &str, instructions_file: &Value, params: &mut Map<String, Value>) -> Res<()> {
        if client.provider != "codex" && !provider::computer_use_enabled(agent) {
            params.insert("computerUse".into(), json!(false));
        }
        if client.provider != "codex" {
            params.insert("codebotAgentId".into(), agent.get("id").cloned().unwrap_or(Value::Null));
        }
        if (client.provider == "claude" || client.provider == "grok") && !sync(ports, "conversation.channelForThread", &[json!(public)])?.is_null() {
            params.insert("channelTools".into(), json!(true));
        }
        let hidden = &instructions_file["hiddenFromCli"];
        if !arr(hidden).is_empty() {
            params.insert("excludedInstructionFiles".into(), hidden.clone());
        }
        Ok(())
    }

    fn instructions_file_in_turns(client: &Client) -> bool {
        client.provider == "claude" && client.turn_context
    }

    /// `#instructionsFile(agent, client)`: `{fileName, found, file, hiddenFromCli}`.
    pub(super) fn instructions_file(&self, ports: &mut dyn TurnPorts, agent: &Value, client: &Client) -> Res<Value> {
        let enforced = truthy(Some(&sync(ports, "lockLevel.lockEnforced", std::slice::from_ref(agent))?));
        // Rust only: an agent in a project runs in the project folder, so the CLI does not read its own folder's
        // instruction file; the prompt carries it.
        let in_own_folder = truthy(Some(&sync(ports, "workspace.cliReadsWorkspace", std::slice::from_ref(agent))?));
        let read: Vec<&str> = if (client.provider == "claude" && enforced) || !in_own_folder { Vec::new() } else { descriptor(&client.provider).workspace_instruction_files.to_vec() };
        let workspace = agent.get("workspacePath").cloned().unwrap_or(Value::Null);
        let file = effect(ports, "workspaceInstructions.promptInstructionsFile", &[workspace.clone(), json!(read)])?;
        let sent = if !file.is_null() && !truthy(file.get("readByCli")) { file.clone() } else { Value::Null };
        let cli_reads_project_files = client.provider == "claude" && !enforced && in_own_folder;
        let missing = if cli_reads_project_files { effect(ports, "workspaceInstructions.missingInstructionFileNames", &[workspace])? } else { json!([]) };
        let hidden: Vec<&str> = if cli_reads_project_files {
            provider::INSTRUCTION_FILE_NAMES
                .into_iter()
                .filter(|name| !read.contains(name) && (gs(&sent, "fileName") == Some(*name) || arr(&missing).iter().any(|m| m.as_str() == Some(*name))))
                .collect()
        } else {
            Vec::new()
        };
        let file_name = file.get("fileName").filter(|v| !v.is_null()).cloned().unwrap_or_else(|| json!("AGENTS.md"));
        Ok(json!({ "fileName": file_name, "found": file, "file": sent, "hiddenFromCli": hidden }))
    }

    /// The user's `~/.claude` instructions for a provider other than Claude (Claude loads them itself with the user
    /// setup on). The app answers `options.userInstructions` with the text, empty when the setup is off. A port that is
    /// not answered counts as no instructions.
    fn user_instruction_lines(&self, ports: &mut dyn TurnPorts, client: &Client, redactor: &Redactor) -> Vec<String> {
        if client.provider == "claude" {
            return Vec::new();
        }
        let text = ports.call("options.userInstructions", &[json!(client.provider)]).ok();
        provider::user_instruction_lines(text.as_ref().and_then(Value::as_str).unwrap_or(""), redactor)
    }

    /// `#homeSkills(agent, client)`.
    fn home_skills(&self, ports: &mut dyn TurnPorts, agent: &Value, client: &Client) -> Res<Vec<Value>> {
        let d = descriptor(&client.provider);
        if d.home_skills != "instructions" {
            return Ok(Vec::new());
        }
        let workspace = text_of(agent.get("workspacePath"));
        let mut read: HashSet<String> = HashSet::new();
        for folder in d.skill_folders {
            let names = effect(ports, "homeSkills.skillFolderNames", &[json!(self.path(&[&workspace, folder]))])?;
            read.extend(arr(&names).iter().filter_map(Value::as_str).map(str::to_string));
        }
        let skills = effect(ports, "homeSkills.listHomeSkills", &[])?;
        Ok(arr(&skills).iter().filter(|s| !gs(s, "slug").is_some_and(|slug| read.contains(slug))).cloned().collect())
    }

    /// `#workspaceSkills(agent, client)`.
    fn workspace_skills(&self, ports: &mut dyn TurnPorts, agent: &Value, client: &Client) -> Res<Value> {
        if client.provider != "codex" {
            return Ok(json!([]));
        }
        let folder = self.path(&[&text_of(agent.get("workspacePath")), ".agents", "skills"]);
        effect(ports, "homeSkills.userSkillFolderNames", &[json!(folder)])
    }

    /// `#turnContextKey(agent, client)`: what a session got in its turn context (section, saved logins, instruction
    /// file, folder lock).
    pub(super) fn turn_context_key(&self, ports: &mut dyn TurnPorts, agent: &Value, client: &Client) -> Res<String> {
        let file = if Self::instructions_file_in_turns(client) { self.instructions_file(ports, agent, client)?["file"].clone() } else { Value::Null };
        let section = sync(ports, "options.sectionTeammates", &[agent["id"].clone()])?;
        let vault = sync(ports, "options.passwordVaultConnected", &[])?;
        let file = if file.is_null() {
            Value::Null
        } else {
            json!([file.get("fileName").cloned().unwrap_or(Value::Null), file.get("text").cloned().unwrap_or(Value::Null), file.get("truncated").cloned().unwrap_or(Value::Null)])
        };
        let lock = sync(ports, "folderLock.agentFolderLock", &[agent.clone(), json!(self.config.shared_root)])?;
        Ok(js_json(&json!([section, vault, file, lock])))
    }

    /// `#rulesKey(agent, client, publicThreadId)`.
    pub(super) fn rules_key(&self, ports: &mut dyn TurnPorts, redactor: &Redactor, agent: &Value, client: &Client, public: &str) -> Res<String> {
        let rule = sync(ports, "options.replyRule", &[agent["id"].clone()])?;
        let style = self.working_style_lines(ports, redactor, agent, client, public, false)?;
        Ok(js_json(&json!([rule, style, threads_on_request(ports)])))
    }

    /// `#workingStyleLines(agent, client, publicThreadId, routineSession)`.
    pub(super) fn working_style_lines(&self, ports: &mut dyn TurnPorts, redactor: &Redactor, agent: &Value, client: &Client, public: &str, routine: bool) -> Res<Vec<String>> {
        if routine {
            return Ok(Vec::new());
        }
        let stored = sync(ports, "store.get", &[agent["id"].clone()])?;
        let own_chat = gs(&stored, "threadId") == Some(public);
        if !own_chat && !truthy(Some(&sync(ports, "options.personThread", &[agent["id"].clone(), json!(public)])?)) {
            return Ok(Vec::new());
        }
        let style = sync(ports, "options.workingStyle", &[])?;
        Ok(provider::working_style_instruction(style.as_str().unwrap_or(""), &client.provider, !own_chat, threads_on_request(ports), redactor))
    }

    /// `codexOwnServersEffect(client, configs, toolRuntimes)`: `{disabled, transports, read}` of the user's Codex
    /// configuration after the registration.
    pub(super) fn codex_own_servers(&self, ports: &mut dyn TurnPorts, client: &Client, configs: &[Value], runtimes: &Value) -> Res<Value> {
        if client.provider != "codex" {
            return Ok(mcp::no_codex_own_servers());
        }
        let usable = effect(ports, "mcpShapes.usableMcpServers", &[json!(configs), runtimes.clone(), json!(false), Value::Null])?;
        let usable = arr(&usable).to_vec();
        match mcp::read_codex_mcp_config(ports, client, &usable) {
            Ok(config) => Ok(mcp::codex_disabled_servers(&config)),
            Err(e) if is_defect(&e) => Err(e),
            Err(e) => {
                if mcp::codex_mcp_servers(&usable, &Map::new()).0.is_empty() {
                    return Ok(mcp::no_codex_own_servers());
                }
                let cause = error_of(&e);
                if is_provider_timeout(&cause) || !truthy(Some(&sync(ports, "client.running", &[client.arg()])?)) {
                    let message = provider::cli_timed_out(provider::provider_label(&client.provider));
                    return Err(failure("ProviderStoppedError", &message, &[("providerName", json!("Codex"))]));
                }
                let only_computer_use = configs.iter().all(|c| gs(c, "id") == Some(COMPUTER_USE_ID));
                Err(failure("Error", if only_computer_use { provider::COMPUTER_USE_CONFIG } else { provider::MCP_CONFIG }, &[]))
            }
        }
    }

    /// Whether the agent is shared with a limited person. An error gives the last answer for this agent, and "shared" when
    /// there is none: the apps stay off, they never stay on by mistake.
    pub(super) fn shared_with_limited(&self, ports: &mut dyn TurnPorts, agent_id: &Value) -> bool {
        let key = text_of(Some(agent_id));
        let answer = sync(ports, "options.sharedWithLimited", std::slice::from_ref(agent_id)).ok().and_then(|value| value.as_bool());
        let known = &mut self.state().shared_answers;
        match answer {
            Some(answer) => {
                known.insert(key, answer);
                answer
            }
            None => known.get(&key).copied().unwrap_or(true),
        }
    }

    /// `codexConfigEffect(...)`: `{config: {...}}` for Codex, nothing for the other providers.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn codex_config(&self, ports: &mut dyn TurnPorts, agent: &Value, client: &Client, configs: &[Value], own: &Value, runtimes: &Value, environment: &Value) -> Res<Option<Value>> {
        if client.provider != "codex" {
            return Ok(None);
        }
        let usable = effect(ports, "mcpShapes.usableMcpServers", &[json!(configs), runtimes.clone(), json!(true), agent["id"].clone()])?;
        let transports = own["transports"].as_object().cloned().unwrap_or_default();
        let (servers, dropped) = mcp::codex_mcp_servers(arr(&usable), &transports);
        sync(ports, "hooks.reportMcpDrops", &[json!(client.provider), json!(dropped)])?;
        let disabled = own["disabled"].as_object().cloned().unwrap_or_default();
        let mcp_servers = mcp::codex_thread_mcp_servers(&disabled, &servers);
        let mut config = Map::new();
        if !mcp_servers.is_empty() {
            config.insert("mcp_servers".into(), Value::Object(mcp_servers));
        }
        config.insert("tools".into(), json!({ "update_plan": { "enabled": true }, "experimental_request_user_input": { "enabled": false } }));
        put(&mut config, "model_reasoning_effort", agent.get("reasoningEffort"));
        // Codex apps (the connectors of the ChatGPT account) are tools of the owner that the host cannot hold back one call at
        // a time. An agent that is shared with a limited person starts its threads with them off.
        if self.shared_with_limited(ports, &agent["id"]) {
            config.insert("features.apps".into(), json!(false));
        }
        config.insert("features.goals".into(), json!(false));
        config.insert("features.request_permissions_tool".into(), json!(false));
        config.insert("features.multi_agent_v2_dynamic_tools".into(), json!(true));
        for (key, value) in mcp::codex_prompt_settings(own.get("read"), self.config.windows_paths) {
            config.insert(key, value);
        }
        for key in ["plugins.browser@openai-bundled.enabled", "plugins.chrome@openai-bundled.enabled", "plugins.chrome-dev@openai-bundled.enabled", "plugins.chrome-internal@openai-bundled.enabled"] {
            config.insert(key.into(), json!(false));
        }
        if !provider::computer_use_enabled(agent) {
            config.insert("plugins.computer-use@openai-bundled.enabled".into(), json!(false));
            config.insert("plugins.unified-computer-use@openai-bundled.enabled".into(), json!(false));
        }
        config.insert("project_doc_max_bytes".into(), json!(AGENT_INSTRUCTIONS_FILE_BYTES));
        config.insert("mcp_optional_startup_grace_ms".into(), json!(CODEX_MCP_STARTUP_GRACE_MS));
        let mut direct: Vec<String> = self.config.codex_direct_only_namespaces.clone();
        direct.extend(mcp::codex_direct_mcp_namespaces(&servers));
        config.insert("features.code_mode.direct_only_tool_namespaces".into(), json!(direct));
        let sandbox = sync(ports, "workspace.codexSandboxConfig", &[agent.clone(), json!(self.config.shared_root)])?;
        spread_into(&mut config, &sandbox);
        if let Some(entries) = environment.as_object() {
            for (name, value) in entries {
                config.insert(format!("shell_environment_policy.set.{name}"), value.clone());
            }
        }
        Ok(Some(json!({ "config": Value::Object(js_order(config)) })))
    }

    /// `#proxyFingerprint(configs)`.
    pub(super) fn proxy_fingerprint(&self, ports: &mut dyn TurnPorts, configs: &[Value]) -> Res<Value> {
        effect(ports, "options.mcpProxyFingerprint", &[json!(configs)])
    }

    /// `#toolApprovals(configs, own)`: `[[serverKey, tools]]`.
    pub(super) fn tool_approvals(configs: &[Value], own: &Value) -> Value {
        let transports = own["transports"].as_object().cloned().unwrap_or_default();
        Value::Array(
            configs
                .iter()
                .map(|config| {
                    let key = mcp::codex_mcp_server_key(config, &transports);
                    let tools = own["disabled"].get(&key).and_then(|d| d.get("tools")).filter(|t| !t.is_null()).cloned().unwrap_or_else(|| json!({}));
                    json!([key, tools])
                })
                .collect(),
        )
    }

    /// `toolFingerprint(...)`: what a Codex session got at its start, as a SHA-256 hex digest.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn tool_fingerprint(&self, ports: &mut dyn TurnPorts, agent: &Value, configs: &[Value], own: &Value, approvals: &Value, runtimes: &Value, environment: &Value, proxy: &Value, instructions_file: &Value, legacy_section: Option<&Value>) -> Res<String> {
        let folders = sync(ports, "workspace.existingAgentFolders", std::slice::from_ref(agent))?;
        let excluded = sync(ports, "workspace.workspaceExcludedFolders", std::slice::from_ref(agent))?;
        let mut catalog_commands: Vec<Value> = Vec::new();
        if truthy(runtimes.get("catalogCommand")) {
            for config in configs {
                let command = sync(ports, "toolRuntimes.catalogCommand", std::slice::from_ref(config))?;
                if !command.is_null() {
                    catalog_commands.push(json!([config.get("name").cloned().unwrap_or(Value::Null), command]));
                }
            }
        }
        let tools = sync(ports, "toolCatalog.visibleDynamicTools", &[agent.get("provider").cloned().unwrap_or(Value::Null)])?;
        let mut disabled_keys: Vec<String> = own["disabled"].as_object().map(|o| o.keys().cloned().collect()).unwrap_or_default();
        js_sort(&mut disabled_keys);
        let field = |key: &str| agent.get(key).cloned().unwrap_or(Value::Null);
        let mut identity = vec![field("name"), field("title"), field("description")];
        if truthy(Some(&sync(ports, "lockLevel.lockEnforced", std::slice::from_ref(agent))?)) {
            let level = sync(ports, "lockLevel.agentLockLevel", std::slice::from_ref(agent))?;
            identity.push(json!(format!("lock-{}", text_of(Some(&level)))));
        }
        // A Codex thread that started with the apps of the owner on is not the thread of an agent that is shared with a limited
        // person: the fingerprint changes, so the next start makes a new thread (a running turn is not cut).
        if agent.get("provider").and_then(Value::as_str) == Some("codex") && self.shared_with_limited(ports, &agent["id"]) {
            identity.push(json!("apps-off"));
        }
        if !arr(&folders).is_empty() {
            let mut entry = vec![json!("folders")];
            entry.extend(arr(&folders).iter().cloned());
            identity.push(Value::Array(entry));
        }
        if !arr(&excluded).is_empty() {
            let mut entry = vec![json!("excluded")];
            entry.extend(arr(&excluded).iter().cloned());
            identity.push(Value::Array(entry));
        }
        let defaults = sync(ports, "store.agentDefaults", &[])?;
        if provider::agent_or_default(agent, &defaults, "allowAutomation") {
            identity.push(json!("automation"));
        }
        let defaults = sync(ports, "store.agentDefaults", &[])?;
        if provider::agent_or_default(agent, &defaults, "quickAcknowledgement") {
            identity.push(json!("quick-acknowledgement"));
        }
        let defaults = sync(ports, "store.agentDefaults", &[])?;
        if !truthy(defaults.get("commitCoAuthor")) {
            identity.push(json!("no-commit-co-author"));
        }
        let mut list = vec![
            tools,
            json!(mcp::mcp_fingerprint_values(configs)),
            json!(disabled_keys),
            approvals.clone(),
            json!([runtimes.get("binDirectories").cloned().unwrap_or(Value::Null), runtimes.get("commandAliases").cloned().unwrap_or(Value::Null)]),
            json!(CODEX_MCP_ADAPTER_VERSION),
            Value::Array(identity),
        ];
        if let Some(entries) = environment.as_object().filter(|o| !o.is_empty()) {
            // `Object.entries(environment).sort()`: the pairs compare as `String([name, value])`.
            let mut pairs: Vec<(String, Value)> = entries.iter().map(|(k, v)| (format!("{k},{}", join_text(Some(v))), json!([k, v]))).collect();
            pairs.sort_by(|a, b| a.0.encode_utf16().cmp(b.0.encode_utf16()));
            list.push(Value::Array(pairs.into_iter().map(|(_, pair)| pair).collect()));
        }
        if let Some(section) = legacy_section {
            let mut ids: Vec<String> = section.get("members").and_then(Value::as_array).map(|m| m.iter().map(|one| one.get("id").and_then(Value::as_str).unwrap_or("").to_string()).collect()).unwrap_or_default();
            js_sort(&mut ids);
            list.push(json!(ids));
        }
        if truthy(Some(proxy)) {
            list.push(proxy.clone());
        }
        if instructions_file.get("fileName") != Some(&json!("AGENTS.md")) {
            list.push(json!(["instructions-file", instructions_file.get("fileName").cloned().unwrap_or(Value::Null)]));
        }
        if let Some(text) = instructions_file.get("found").and_then(|f| f.get("text")).filter(|t| truthy(Some(*t))) {
            list.push(json!(["instructions", text]));
        }
        if !catalog_commands.is_empty() {
            let mut entry = vec![json!("catalog-commands")];
            entry.extend(catalog_commands);
            list.push(Value::Array(entry));
        }
        if !provider::computer_use_enabled(agent) {
            list.push(json!("codex-computer-use-off"));
        }
        if !provider::memory_enabled(agent) {
            list.push(json!("memory-off"));
        }
        Ok(sha256_hex(&js_json(&Value::Array(list))))
    }

    /// `#mcpSetFingerprint(configs, toolRuntimes)`: the MCP servers of a session whose tools are fixed at its start.
    pub(super) fn mcp_set_fingerprint(&self, ports: &mut dyn TurnPorts, configs: &[Value], runtimes: &Value) -> Res<String> {
        let rows: Vec<Value> = configs.iter().filter(|c| gs(c, "id") != Some(COMPUTER_USE_ID) && gs(c, "id") != Some(GITHUB_ID)).cloned().collect();
        let proxied = sync(ports, "options.mcpProxiedServerIds", &[json!(rows)])?;
        let list = json!([
            mcp::mcp_fingerprint_values(&rows),
            proxied,
            [runtimes.get("binDirectories").cloned().unwrap_or(Value::Null), runtimes.get("commandAliases").cloned().unwrap_or(Value::Null)]
        ]);
        Ok(sha256_hex(&js_json(&list)))
    }

    /// `#instructions(...)`: the developer instructions and, for a client with a turn context, what its turns carry.
    #[allow(clippy::too_many_arguments)]
    fn instructions(&self, ports: &mut dyn TurnPorts, redactor: &Redactor, agent: &Value, client: &Client, section: &Value, computer_use_in_own_chat: bool, home_skills: &[Value], side_thread: bool, mcp_servers: &[Value], instructions_file: &Value, workspace_skills: &Value, working_style: &[String], params: &mut Map<String, Value>) -> Res<Vec<Value>> {
        let agent_id = agent.get("id").cloned().unwrap_or(Value::Null);
        let memory_on = provider::memory_enabled(agent);
        let memories = if memory_on { sync(ports, "memories.essentialFor", std::slice::from_ref(&agent_id))? } else { json!([]) };
        let computer_use = provider::computer_use_enabled(agent);
        let mut options = Map::new();
        options.insert("computerUseInOwnChat".into(), json!(computer_use_in_own_chat));
        options.insert("computerUseNotReady".into(), json!(computer_use && !mcp_servers.iter().any(|c| gs(c, "id") == Some(COMPUTER_USE_ID))));
        options.insert("sideThread".into(), json!(side_thread));
        options.insert("passwordVault".into(), sync(ports, "options.passwordVaultConnected", &[])?);
        options.insert("vaultItems".into(), sync(ports, "options.vaultItems", std::slice::from_ref(&agent_id))?);
        options.insert("serverHost".into(), json!(self.config.server_host));
        options.insert("agentCursorDrawn".into(), json!(self.config.agent_cursor_drawn));
        options.insert("computerUseOnWayland".into(), json!(self.config.computer_use_on_wayland));
        options.insert("computerUseInputRefused".into(), sync(ports, "options.computerUseInputRefused", &[])?);
        options.insert("computerUseForegroundInput".into(), json!(self.config.computer_use_foreground_input));
        options.insert("responseStyle".into(), sync(ports, "options.responseStyle", &[])?);
        options.insert("replyRule".into(), sync(ports, "options.replyRule", std::slice::from_ref(&agent_id))?);
        options.insert("workingStyle".into(), json!(working_style));
        options.insert("threadsOnRequest".into(), json!(threads_on_request(ports)));
        options.insert("memoryReview".into(), sync(ports, "options.memoryReview", &[])?);
        options.insert("skillRevision".into(), sync(ports, "options.skillRevision", &[])?);
        options.insert("memoryLimit".into(), sync(ports, "memories.limit", &[])?);
        let stored = sync(ports, "memories.listFor", std::slice::from_ref(&agent_id))?;
        options.insert("storedMemoryCount".into(), json!(arr(&stored).len()));
        let memories_in_turns = memory_on && client.turn_context;
        options.insert("memoriesInTurns".into(), json!(memories_in_turns));
        options.insert("teammatesInTurns".into(), json!(client.turn_context));
        options.insert("savedLoginsInTurns".into(), json!(client.turn_context));
        let file_in_turns = Self::instructions_file_in_turns(client);
        options.insert("instructionsFileInTurns".into(), json!(file_in_turns));
        options.insert("sectionTeammates".into(), section.clone());
        options.insert("homeSkills".into(), json!(home_skills));
        options.insert("workspaceSkills".into(), workspace_skills.clone());
        options.insert("httpMcpServers".into(), json!(mcp_servers.iter().any(|c| gs(c, "transport") == Some("http"))));
        options.insert("mcpApps".into(), json!(mcp_servers.iter().any(|c| gs(c, "id") != Some(COMPUTER_USE_ID))));
        let name_of = |c: &Value| c.get("name").cloned().unwrap_or(Value::Null);
        let deferred: Vec<Value> = match client.provider.as_str() {
            "codex" => mcp::codex_deferred_mcp_servers(mcp_servers).into_iter().map(name_of).collect(),
            "opencode" => mcp::open_code_mcp_servers(mcp_servers).into_iter().map(name_of).collect(),
            "antigravity" => {
                let mut names = Vec::new();
                for config in mcp_servers.iter().filter(|c| mcp::mcp_fallback_runs_server(c, agent)) {
                    let own_name = if client.has("sessionMcpServerName") {
                        sync(ports, "client.sessionMcpServerName", &[client.arg(), config.clone(), agent.get("workspacePath").cloned().unwrap_or(Value::Null)])?
                    } else {
                        Value::Null
                    };
                    names.push(if own_name.is_null() { json!(mcp::provider_mcp_server_name(gs(config, "name").unwrap_or(""))) } else { own_name });
                }
                names
            }
            _ => Vec::new(),
        };
        options.insert("deferredMcpServers".into(), json!(deferred));
        let catalog_as_mcp_tools = client.has("catalogAsMcpTools") && sync(ports, "client.catalogAsMcpTools", &[client.arg(), agent.get("model").cloned().unwrap_or(Value::Null)])? == json!(true);
        options.insert("catalogAsMcpTools".into(), json!(catalog_as_mcp_tools));
        if client.provider == "antigravity" {
            options.insert("toolCatalog".into(), sync(ports, "toolCatalog.toolCatalogNames", &[json!(client.provider)])?);
        }
        options.insert("instructionsFileName".into(), instructions_file.get("fileName").cloned().unwrap_or(Value::Null));
        options.insert("instructionsFile".into(), instructions_file.get("file").cloned().unwrap_or(Value::Null));

        let defaults = sync(ports, "store.agentDefaults", &[])?;
        let context = sync(ports, "developer.context", std::slice::from_ref(agent))?;
        let context_of = |key: &str| context.get(key).cloned().unwrap_or(Value::Null);
        let own_setup_only = context_of("ownSetupOnly") == json!(true);
        let memory = memory_context(arr(&memories), options["storedMemoryCount"].as_f64(), options["memoryLimit"].as_f64(), redactor);
        let memory_lines: Vec<String> = if memory_on && !memories_in_turns {
            let full = memory_context_update(None, &memory).unwrap_or_default();
            let inner = full.strip_prefix("<codebot_saved_memories>\n").and_then(|t| t.strip_suffix("\n</codebot_saved_memories>")).unwrap_or(&full);
            vec![inner.to_string()]
        } else {
            Vec::new()
        };
        let skills: Vec<Value> = home_skills
            .iter()
            .map(|skill| {
                let mut skill = skill.clone();
                if let Some(text) = skill.get("description").and_then(Value::as_str).map(|d| redactor.redact_text(d)) {
                    skill["description"] = json!(text);
                }
                skill
            })
            .collect();
        let env = json!({
            "platform": context_of("platform"),
            "browserAllowed": context_of("browserAllowed"),
            "missingTools": context_of("missingTools"),
            "project": context_of("project"),
            "folders": context_of("folders"),
            "excluded": context_of("excluded"),
            "lockLines": context_of("lockLines"),
            "automationCommand": context_of("automationCommand"),
            "workspaceSkillPath": context_of("workspaceSkillPath"),
            "userInstructionLines": if own_setup_only { Vec::new() } else { self.user_instruction_lines(ports, client, redactor) },
            "replyRuleLines": provider::reply_rule_lines(options["replyRule"].as_str(), redactor),
            "instructionsFileLines": if file_in_turns { Vec::new() } else { instructions_file_section(&options["instructionsFile"], redactor) },
            "foldersInFullAccess": descriptor(gs(agent, "provider").unwrap_or("")).folders_in_full_access,
            "homeSkills": if own_setup_only { json!([]) } else { json!(skills) },
            "memoryLines": memory_lines,
        });
        let text = crate::developer::developer_instructions(&json!({
            "agent": agent,
            // Rust only: the project's main folder for an agent in a project, else the app's shared folder.
            "sharedRoot": context.get("sharedRoot").filter(|root| root.as_str().is_some_and(|r| !r.is_empty())).cloned().unwrap_or_else(|| json!(self.config.shared_root)),
            "agentDefaults": defaults,
            "options": Value::Object(options.clone()),
            "env": env,
        }));
        params.insert("developerInstructions".into(), json!(text));
        if client.turn_context {
            if memories_in_turns {
                params.insert("memoryContext".into(), memory);
            }
            params.insert("sectionTeammates".into(), section.clone());
            params.insert("savedLogins".into(), options["passwordVault"].clone());
            if file_in_turns {
                params.insert("instructionsFile".into(), options["instructionsFile"].clone());
            }
            if options["responseStyle"] == json!("natural") && client.provider == "claude" {
                params.insert("turnStyleReminder".into(), json!(true));
            }
        }
        let mut tools_of = vec![json!(client.provider)];
        if !arr(&context_of("missingTools")).is_empty() {
            tools_of.push(agent["id"].clone());
        }
        Ok(tools_of)
    }

    /// The fields that `#startParams` and `threadParams` share after `model`: `cwd` to the switches.
    fn session_fields(&self, ports: &mut dyn TurnPorts, agent: &Value, client: &Client, public: &str, instructions_file: &Value, params: &mut Map<String, Value>) -> Res<()> {
        put(params, "model", agent.get("model"));
        put(params, "effort", agent.get("reasoningEffort"));
        params.insert("cwd".into(), sync(ports, "workspace.agentWorkingDirectory", std::slice::from_ref(agent))?);
        params.insert("runtimeWorkspaceRoots".into(), sync(ports, "workspace.workspaceWritableRoots", &[agent.clone(), json!(self.config.shared_root)])?);
        params.insert("approvalPolicy".into(), self.approval_policy(ports, agent)?);
        params.insert("approvalsReviewer".into(), json!("user"));
        params.insert("sandbox".into(), sync(ports, "workspace.codexSandboxMode", std::slice::from_ref(agent))?);
        self.workspace_only_param(ports, agent, client, params)?;
        self.session_switches(ports, agent, client, public, instructions_file, params)?;
        // `#workingFolderParams`: the project template and file map; `{ fileMapNote?, configIsolatedRoots? }`.
        // `agentWorkingDirectory(agent)` of `#workingFolderParams` is a port call in the recorded sequence.
        sync(ports, "workspace.agentWorkingDirectory", std::slice::from_ref(agent))?;
        // `client.provider === "claude" && !lockEnforced(agent)`: the lock is asked for Claude only.
        let lock_enforced = if client.provider == "claude" { sync(ports, "lockLevel.lockEnforced", std::slice::from_ref(agent))?.as_bool() } else { None };
        let folder = sync(
            ports,
            "scaffold.workingFolderParams",
            &[agent.clone(), json!({ "provider": client.provider, "turnContext": client.turn_context, "lockEnforced": lock_enforced })],
        )?;
        spread_into(params, &folder);
        Ok(())
    }

    /// `#startParams(owner, client, publicThreadId, routineSession)`.
    pub(super) fn start_params(&self, ports: &mut dyn TurnPorts, redactor: &Redactor, owner: &Value, client: &Client, public: &str, routine: bool) -> Res<StartParams> {
        let agent = self.session_agent(ports, owner, public)?;
        effect(ports, "workspace.checkAgentFolders", std::slice::from_ref(&agent))?;
        let mcp_servers = self.agent_mcp_servers(ports, &agent)?;
        let tool_runtimes = self.tool_runtimes(ports)?;
        let own = self.codex_own_servers(ports, client, &mcp_servers, &tool_runtimes)?;
        let environment = sync(ports, "options.agentEnvironment", &[])?;
        let section = sync(ports, "options.sectionTeammates", &[agent["id"].clone()])?;
        let proxy = if client.provider == "codex" { self.proxy_fingerprint(ports, &mcp_servers)? } else { Value::Null };
        let instructions_file = self.instructions_file(ports, &agent, client)?;
        let config = self.codex_config(ports, &agent, client, &mcp_servers, &own, &tool_runtimes, &environment)?;
        let mut params = Map::new();
        if let Some(config) = &config {
            spread_into(&mut params, config);
        }
        self.session_fields(ports, &agent, client, public, &instructions_file, &mut params)?;
        let in_own_chat = self.computer_use_in_own_chat(ports, owner, public)?;
        let home_skills = self.home_skills(ports, &agent, client)?;
        let beside = self.runs_beside_own_chat(ports, owner, public)?;
        let workspace_skills = self.workspace_skills(ports, &agent, client)?;
        let style = self.working_style_lines(ports, redactor, owner, client, public, routine)?;
        let tools_of = self.instructions(ports, redactor, &agent, client, &section, in_own_chat, &home_skills, beside, &mcp_servers, &instructions_file, &workspace_skills, &style, &mut params)?;
        params.insert("serviceName".into(), json!("codebot"));
        params.insert("dynamicTools".into(), sync(ports, "toolCatalog.visibleDynamicTools", &tools_of)?);
        Ok(StartParams { agent, mcp_servers, tool_runtimes, own, environment, proxy, instructions_file, params: js_order(params) })
    }

    /// `threadParams(owner, client, externalThreadId)`: the parameters of `thread/resume` (and of boot recovery).
    pub fn thread_params(&self, ports: &mut dyn TurnPorts, redactor: &Redactor, owner: &Value, client: &Client, external_thread_id: &str) -> Res<Value> {
        let public = sync(ports, "conversation.publicThreadId", &[owner["id"].clone(), json!(external_thread_id)])?;
        let public = public.as_str().unwrap_or("").to_string();
        let in_own_chat = self.computer_use_in_own_chat(ports, owner, &public)?;
        let agent = self.session_agent(ports, owner, &public)?;
        effect(ports, "workspace.checkAgentFolders", std::slice::from_ref(&agent))?;
        let configs = self.agent_mcp_servers(ports, &agent)?;
        let tool_runtimes = self.tool_runtimes(ports)?;
        let instructions_file = self.instructions_file(ports, &agent, client)?;
        let mut params = Map::new();
        params.insert("threadId".into(), json!(external_thread_id));
        self.session_fields(ports, &agent, client, &public, &instructions_file, &mut params)?;
        let section = sync(ports, "options.sectionTeammates", &[agent["id"].clone()])?;
        let home_skills = self.home_skills(ports, &agent, client)?;
        let beside = self.runs_beside_own_chat(ports, &agent, &public)?;
        let workspace_skills = self.workspace_skills(ports, &agent, client)?;
        let routine = truthy(Some(&sync(ports, "conversation.isRoutineSession", &[json!(external_thread_id)])?));
        let style = self.working_style_lines(ports, redactor, owner, client, &public, routine)?;
        let tools_of = self.instructions(ports, redactor, &agent, client, &section, in_own_chat, &home_skills, beside, &configs, &instructions_file, &workspace_skills, &style, &mut params)?;
        if client.provider != "codex" {
            params.insert("dynamicTools".into(), sync(ports, "toolCatalog.visibleDynamicTools", &tools_of)?);
        }
        let own = self.codex_own_servers(ports, client, &configs, &tool_runtimes)?;
        let environment = sync(ports, "options.agentEnvironment", &[])?;
        if let Some(config) = self.codex_config(ports, &agent, client, &configs, &own, &tool_runtimes, &environment)? {
            spread_into(&mut params, &config);
        }
        Ok(Value::Object(js_order(params)))
    }
}

fn threads_on_request(ports: &mut dyn TurnPorts) -> bool {
    ports.call("options.threadsOnRequest", &[]).is_ok_and(|answer| answer == json!(true))
}

#[cfg(test)]
mod shared_answer_tests {
    use super::*;
    use crate::turn_lifecycle::{PortError, PortResult};

    /// Answers `options.sharedWithLimited` from a list, one answer for each call; `None` is an error.
    struct Answers(Vec<Option<bool>>);
    impl TurnPorts for Answers {
        fn call(&mut self, _name: &str, _args: &[Value]) -> PortResult {
            match self.0.remove(0) {
                Some(answer) => Ok(json!(answer)),
                None => Err(PortError("{\"kind\":\"Error\",\"message\":\"host gone\"}".into())),
            }
        }
        fn put_snapshot(&mut self, _agent_id: &str, _thread_id: &str, _snapshot: &Value) {}
    }

    /// An error gives the last answer; with no answer yet, it gives "shared"; each agent has its own answer.
    #[test]
    fn an_error_keeps_the_last_answer_and_without_one_counts_as_shared() {
        let lifecycle = ThreadLifecycle::default();
        let (a, b) = (json!("a1"), json!("a2"));
        let mut ports = Answers(vec![None, Some(false), None, None, Some(true), None, None]);
        assert!(lifecycle.shared_with_limited(&mut ports, &a), "no answer yet: shared");
        assert!(!lifecycle.shared_with_limited(&mut ports, &a));
        assert!(!lifecycle.shared_with_limited(&mut ports, &a), "an error keeps false");
        assert!(lifecycle.shared_with_limited(&mut ports, &b), "another agent has no answer yet");
        assert!(lifecycle.shared_with_limited(&mut ports, &a));
        assert!(lifecycle.shared_with_limited(&mut ports, &a), "an error keeps true");
        assert!(lifecycle.shared_with_limited(&mut ports, &b));
    }
}
