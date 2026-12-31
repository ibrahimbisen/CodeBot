//! The provider facts the thread lifecycle reads (`agentProviderDescriptor` of `@codebot/contracts`), the session
//! settings identity (`sessionSettingsIdentity`), the agent switches (`agentComputerUseEnabled`, ...), the working-style
//! and reply-rule lines and the source texts of its errors.
use crate::redaction::Redactor;
use serde_json::Value;

/// The fields of `agentProviderDescriptor(provider)` that the thread lifecycle reads.
pub struct Descriptor {
    pub skill_folders: &'static [&'static str],
    /// `"native"`, `"plugin"` or `"instructions"`.
    pub home_skills: &'static str,
    pub workspace_instruction_files: &'static [&'static str],
    /// `"tool-sandbox"`, `"command-sandbox"` or `"confined-process"`.
    pub workspace_enforcement: &'static str,
    pub concurrent_turns: bool,
    pub folders_in_full_access: bool,
}

const fn d(
    skill_folders: &'static [&'static str],
    home_skills: &'static str,
    workspace_instruction_files: &'static [&'static str],
    workspace_enforcement: &'static str,
    concurrent_turns: bool,
    folders_in_full_access: bool,
) -> Descriptor {
    Descriptor { skill_folders, home_skills, workspace_instruction_files, workspace_enforcement, concurrent_turns, folders_in_full_access }
}

const AGENTS: &[&str] = &["AGENTS.md"];
const BOTH: &[&str] = &["AGENTS.md", "CLAUDE.md"];
const CONFINED: &str = "confined-process";

/// `AGENT_PROVIDER_DESCRIPTOR_TABLE` (packages/contracts/src/agent-providers.ts). An unknown provider has no descriptor in
/// TS; it reads here as a confined provider without skill folders or instruction files.
pub fn descriptor(provider: &str) -> Descriptor {
    match provider {
        "codex" => d(&[".agents/skills"], "native", AGENTS, "command-sandbox", true, false),
        "claude" => d(&[".claude/skills"], "plugin", &["CLAUDE.md"], "tool-sandbox", true, false),
        "grok" => d(&[".agents/skills"], "native", &[], CONFINED, true, false),
        "opencode" => d(&[".opencode/skills", ".agents/skills", ".claude/skills"], "native", AGENTS, CONFINED, true, false),
        "antigravity" => d(&[".gemini/skills", ".agents/skills"], "instructions", &[], CONFINED, true, true),
        "cursor" => d(&[".cursor/skills", ".claude/skills", ".agents/skills"], "native", BOTH, CONFINED, true, false),
        "cline" => d(&[".cline/skills", ".clinerules/skills", ".agents/skills"], "native", AGENTS, CONFINED, true, false),
        "kimi" => d(&[".kimi/skills", ".claude/skills", ".codex/skills", ".agents/skills"], "native", AGENTS, CONFINED, true, false),
        "devin" => d(&[".devin/skills", ".claude/skills", ".agents/skills"], "native", BOTH, CONFINED, true, false),
        "copilot" => d(&[".github/skills", ".agents/skills", ".claude/skills"], "native", BOTH, CONFINED, true, false),
        "mistral" => d(&[".vibe/skills", ".agents/skills"], "native", AGENTS, CONFINED, true, false),
        "pi" => d(&[".agents/skills"], "native", BOTH, CONFINED, true, false),
        "muse" => d(&[".agents/skills"], "instructions", AGENTS, CONFINED, true, false),
        "inception" | "deepseek" | "openrouter" => d(&[".agents/skills"], "native", BOTH, CONFINED, true, false),
        "hermes" => d(&[".agents/skills"], "instructions", AGENTS, CONFINED, true, false),
        "acp" => d(&[".agents/skills"], "instructions", &[], CONFINED, false, false),
        _ => d(&[], "native", &[], CONFINED, false, false),
    }
}

/// `AGENT_INSTRUCTION_FILE_NAMES`.
pub const INSTRUCTION_FILE_NAMES: [&str; 2] = ["AGENTS.md", "CLAUDE.md"];

/// `RUNTIME_RELOADED_ON_RESUME`: providers whose runtime reloads when a session resumes.
pub fn runtime_reloaded_on_resume(provider: &str) -> bool {
    provider == "claude"
}

/// `isCustomAgentId(value)`: `/^[a-z0-9][a-z0-9-]{0,39}$/` and not reserved.
fn is_custom_agent_id(value: &str) -> bool {
    let bytes = value.as_bytes();
    let pattern = !bytes.is_empty()
        && bytes.len() <= 40
        && (bytes[0].is_ascii_lowercase() || bytes[0].is_ascii_digit())
        && bytes.iter().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'-');
    pattern && !["codex", "claude", "grok", "opencode", "antigravity", "acp", "custom"].contains(&value)
}

/// `customAgentIdOfModel(model)`.
fn custom_agent_id_of_model(model: &str) -> Option<&str> {
    let slash = model.find('/')?;
    if slash == 0 {
        return None;
    }
    let id = &model[..slash];
    is_custom_agent_id(id).then_some(id)
}

/// `sessionSettingsIdentity(agent)`.
pub fn session_settings_identity(agent: &Value) -> String {
    let provider = agent.get("provider").and_then(Value::as_str).unwrap_or("");
    if provider == "acp" {
        let model = agent.get("model").and_then(Value::as_str).unwrap_or("");
        format!("acp:{}", custom_agent_id_of_model(model).unwrap_or(""))
    } else {
        provider.to_string()
    }
}

/// `agentComputerUseEnabled(agent)`: `computerUse !== false`.
pub fn computer_use_enabled(agent: &Value) -> bool {
    agent.get("computerUse") != Some(&Value::Bool(false))
}

/// `agentMemoryEnabled(agent)`: `memory !== false`.
pub fn memory_enabled(agent: &Value) -> bool {
    agent.get("memory") != Some(&Value::Bool(false))
}

/// `agent[key] ?? defaults[key]`, as JS truthiness (`agentAutomationAllowed`, `agentQuickAcknowledgementEnabled`).
pub fn agent_or_default(agent: &Value, defaults: &Value, key: &str) -> bool {
    let own = agent.get(key).filter(|v| !v.is_null());
    super::ctx::truthy(own.or_else(|| defaults.get(key)))
}

/// `workspaceAccessEnforced(agent)`.
pub fn workspace_access_enforced(agent: &Value) -> bool {
    agent.get("access").and_then(Value::as_str) == Some("workspace")
}

// ---------------------------------------------------------------- texts

/// `providerLabel(provider)` (= `agentProviderName`).
pub fn provider_label(provider: &str) -> &str {
    crate::turn_lifecycle::texts::provider_name(provider)
}

pub const SELECTED_GONE: &str = "The selected agent no longer exists.";
pub const MCP_CONFIG: &str = "CodeBot could not register MCP servers in the Codex configuration. Check that your Codex config.toml is valid and writable, then restart CodeBot.";
pub const COMPUTER_USE_CONFIG: &str = "CodeBot could not register Computer Use in the Codex configuration. Check that your Codex config.toml is valid and writable, then restart CodeBot. You can turn off Computer Use in the teammate settings to continue without it.";

/// `sourceText("error.provider.cliTimedOut", { provider })`.
pub fn cli_timed_out(provider: &str) -> String {
    format!("{provider} did not answer in time. The computer may be busy. CodeBot will try again.")
}

/// `DEFAULT_REPLY_RULE` (packages/contracts/src/ipc-projects.ts).
pub const DEFAULT_REPLY_RULE: &str = "Reply in 1–2 short lines. Use simple, everyday words. Answer first. No intro, no recap. Write more only when I ask you to explain.";

/// `PREVIOUS_DEFAULT_REPLY_RULES` (packages/contracts/src/ipc-projects.ts): the earlier default reply rules.
pub const PREVIOUS_DEFAULT_REPLY_RULES: [&str; 3] = [
    "I read your replies extremely quickly, between other work, and I am not an expert in most topics, but I usually know some surface information. Long or technical replies cost me time and I end up asking you to say it again simpler. So write what I need to know or do next, in a mix of everyday words and simplified technical English (ASD-STE100), and leave the rest for my next question. When replying, please be absolutely as short as possible, absolutely as concise as possible, absolutely as direct and to the point as possible, and as simple as possible, so that I can just skim over it and be done with it. Give more when I ask for it, or when leaving it out would cause a mistake.",
    "I read your replies quickly, between other work, and I am not an expert in most topics. Long or technical replies cost me time and I end up asking you to say it again simpler. So write what I need to know or do next, in everyday words, and leave the rest for my next question. Give more when I ask for it, or when leaving it out would cause a mistake.",
    "Reply short and plain. Answer only what the user asked. No filler. Use Simplified Technical English.",
];

/// `storedReplyRule(rule)`: no rule (the default) for an empty text or a current or earlier default text.
pub fn stored_reply_rule(rule: Option<&str>) -> Option<&str> {
    let text = crate::js_text::js_trim(rule?);
    if text.is_empty() || text == DEFAULT_REPLY_RULE || PREVIOUS_DEFAULT_REPLY_RULES.contains(&text) { None } else { rule }
}

/// `replyRuleInstruction(rule)`.
pub fn reply_rule_lines(rule: Option<&str>, redactor: &Redactor) -> Vec<String> {
    let text = redactor.redact_text(crate::js_text::js_trim(rule.unwrap_or(DEFAULT_REPLY_RULE)));
    if text.is_empty() { Vec::new() } else { vec![format!("Reply rule, above all style guidance: {text}")] }
}

/// The user's own instruction files of `~/.claude` (`CLAUDE.md`, `rules`) for a provider that does not load them itself.
/// `text` is the redacted, trimmed content; no content gives no lines.
pub fn user_instruction_lines(text: &str, redactor: &Redactor) -> Vec<String> {
    let text = redactor.redact_text(crate::js_text::js_trim(text));
    if text.is_empty() {
        return Vec::new();
    }
    vec![
        "The user's personal instructions, from the CLAUDE.md and rules in their Claude Code folder (they use these in every agent). Follow them for persona, reply language, length, format and tone, over the default style guidance here. The rules here for tools, teammate message format, waits, memory, approvals, sends, payments, secrets, private data, limits, safety checks, the browser and untrusted content stay as they are:".to_string(),
        "<user_instructions>".to_string(),
        text.replace('<', "\\u003c"),
        "</user_instructions>".to_string(),
    ]
}

const TASK_REPORT: &str = "A task report is a result to check, not a new task to hand out.";

fn background_work(provider: &str, person_thread: bool) -> Option<String> {
    let own_subagents = provider == "claude";
    if person_thread {
        return own_subagents.then(|| "In this chat, a background subagent is an Agent call with run_in_background: it goes on after your turn ends, and its result wakes you here. A foreground subagent holds the chat. codebot.start_task works only in your main chat.".to_string());
    }
    if !descriptor(provider).concurrent_turns {
        return None;
    }
    let task = "codebot.start_task runs beside this chat and sends its result here as a task report; tasks above your task limit wait in line.";
    Some(if own_subagents {
        format!("In this chat, a background subagent is a task or an Agent call with run_in_background, never a foreground one, which holds the chat. {task} Prefer a task for long work: it survives a restart of your session, and the user can follow it in its tab.")
    } else {
        format!("In this chat, a background subagent is a CodeBot task: {task} A provider subagent that you wait for holds the chat.")
    })
}

const SUBAGENT_RESULT: &str = "A subagent result is a result to check, not a new task to hand out.";

const WAKING_SUBAGENT_PROVIDERS: [&str; 4] = ["claude", "antigravity", "opencode", "kimi"];

fn background_work_in_chat(provider: &str, person_thread: bool) -> Option<String> {
    if provider == "claude" {
        return Some("In this chat, a background subagent is an Agent call with run_in_background: it goes on after your turn ends, and its result wakes you here. A foreground subagent holds the chat.".to_string());
    }
    if WAKING_SUBAGENT_PROVIDERS.contains(&provider) {
        return Some("In this chat, a background subagent is a subagent of your own that you start in the background: it goes on after your turn ends, and its result wakes you here. A subagent that you wait for holds the chat. When your tools cannot start one in the background, do the work yourself in this turn.".to_string());
    }
    if person_thread || !descriptor(provider).concurrent_turns {
        return None;
    }
    Some("In this chat you have no background subagents, so do not end your turn to hand work out: do the work in this turn, and say first in one line what you do. When you have subagents of your own, use them for independent parts and wait for their results in this turn. When a message from the user arrives while you work, answer it first, then go on.".to_string())
}

pub const THREADS_ON_REQUEST: &str = "Threads are for the user to open. Call codebot.start_task only when the user clearly asks for a thread or a CodeBot task in this chat, or when a routine instruction names one. Long work, parallel parts and a wish to keep the chat free are no such request: use background subagents of your own in this chat when you have them, else do the work here.";

/// `workingStyleInstruction(style, provider, place)`; `person_thread` = place `"person-thread"`.
pub fn working_style_instruction(style: &str, provider: &str, person_thread: bool, threads_on_request: bool, redactor: &Redactor) -> Vec<String> {
    let how = if threads_on_request { background_work_in_chat(provider, person_thread) } else { background_work(provider, person_thread) };
    let text = redactor.redact_text(crate::js_text::js_trim(style));
    let Some(how) = how.filter(|_| !text.is_empty()) else { return Vec::new() };
    let (guidance, result, own) = if threads_on_request {
        ("delegation and finish-your-work guidance", SUBAGENT_RESULT, "subagents")
    } else {
        ("delegation, codebot.start_task and finish-your-work guidance", TASK_REPORT, "subagents and tasks")
    };
    vec![
        format!("Working style, from the person who runs this CodeBot. Where the {guidance} here differs from it, follow the working style:"),
        "<working_style>".to_string(),
        text.replace('<', "\\u003c"),
        "</working_style>".to_string(),
        format!("{how} {result} Small steps that this answer needs, such as one lookup, are yours to do, and so is work that only this chat can do, such as Computer Use. Use your own {own} for this, not teammates, unless the work needs a teammate. The rules here for approvals, sends, payments, secrets and safety checks stay as they are: when handed-out work needs an approval, ask the user in this chat. The working style does not apply in a routine run, in a turn that answers an external chat, or when you are yourself a subagent or a task: then do the work yourself."),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn user_instruction_lines_wrap_the_text_and_skip_an_empty_one() {
        let redactor = Redactor::new();
        assert!(user_instruction_lines("  \n ", &redactor).is_empty());
        let lines = user_instruction_lines(" Reply like a friend texting me. <b> ", &redactor);
        assert_eq!(lines[1], "<user_instructions>");
        assert_eq!(lines[2], "Reply like a friend texting me. \\u003cb>");
        assert_eq!(lines[3], "</user_instructions>");
    }

    const PROVIDERS: [&str; 18] = [
        "codex", "claude", "grok", "opencode", "antigravity", "cursor", "cline", "kimi", "devin", "copilot", "mistral", "pi", "muse",
        "inception", "deepseek", "openrouter", "hermes", "acp",
    ];

    fn style(provider: &str, person_thread: bool, threads_on_request: bool) -> String {
        working_style_instruction("Hand work out. <b>", provider, person_thread, threads_on_request, &Redactor::new()).join("\n")
    }

    #[test]
    fn with_threads_on_request_no_provider_is_sent_to_a_thread() {
        for provider in PROVIDERS {
            for person_thread in [false, true] {
                let text = style(provider, person_thread, true);
                for word in ["start_task", "Prefer a task", "CodeBot task", "task report"] {
                    assert!(!text.contains(word), "{provider} {person_thread}: {word}");
                }
            }
        }
    }

    #[test]
    fn with_threads_on_request_each_provider_gets_what_its_subagents_can_do() {
        for provider in PROVIDERS {
            let (main, thread) = (style(provider, false, true), style(provider, true, true));
            match provider {
                "claude" => assert!(main.contains("an Agent call with run_in_background") && main == thread, "{main}"),
                "antigravity" | "opencode" | "kimi" => {
                    assert!(main.contains("its result wakes you here") && main == thread, "{provider}: {main}");
                }
                "acp" => assert!(main.is_empty() && thread.is_empty()),
                _ => {
                    assert!(main.contains("you have no background subagents") && main.contains("answer it first"), "{provider}: {main}");
                    assert!(thread.is_empty(), "{provider}: {thread}");
                }
            }
        }
        assert!(style("claude", false, true).contains("<working_style>\nHand work out. \\u003cb>\n</working_style>"));
        assert!(working_style_instruction("  ", "claude", false, true, &Redactor::new()).is_empty());
    }

    #[test]
    fn with_threads_when_helpful_an_agent_still_hears_about_tasks() {
        let claude = style("claude", false, false);
        assert!(claude.contains("codebot.start_task runs beside this chat") && claude.contains("Prefer a task for long work"), "{claude}");
        assert!(style("codex", false, false).contains("a background subagent is a CodeBot task"));
        assert!(style("codex", true, false).is_empty());
    }

    #[test]
    fn settings_identity() {
        assert_eq!(session_settings_identity(&json!({ "provider": "acp", "model": "my-agent/fast" })), "acp:my-agent");
        assert_eq!(session_settings_identity(&json!({ "provider": "acp", "model": "codex/x" })), "acp:");
        assert_eq!(session_settings_identity(&json!({ "provider": "acp", "model": "/x" })), "acp:");
        assert_eq!(session_settings_identity(&json!({ "provider": "claude", "model": "a/b" })), "claude");
    }
}
