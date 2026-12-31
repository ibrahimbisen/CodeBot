//! The `drain` ports of the delivery start (`DrainScheduler` and `startDelivery`) whose TypeScript answer is
//! AgentService code or a module of its own (RT-WIRE3):
//! - `hooks.servesModel` (`#endpoints.servesClient`), `hooks.fromChrome` (`#fromChrome`), `hooks.tagReferences`
//!   (`#tagReferences`);
//! - `sessionSettings.sessionSettingsOverrides` (`session-settings.ts`);
//! - `deliveryContent.deliveryPromptInput` (`delivery-content.ts`): the pieces that need the app (display references,
//!   tags, redaction, history) are made here, the text is [`codebot_runtime::delivery::delivery_prompt_input`];
//! - the module sources that other parts set in TypeScript: `projectContext.chatRuntimeOverride` and
//!   `projectProviderUse.block` (`providers::project_use`, set by the projects). The owner of such a source answers the port itself with
//!   `host.ports().answer("drain", name, ..)`: a later answer replaces this one.
use crate::host::AgentHost;
use crate::threads::tasks;
use codebot_runtime::display_references::{
    DisplayOptions, TabInfo, TagSource, ThreadInfo, chat_tag_references, display_message_references,
};
use codebot_runtime::redaction::Redactor;
use codebot_runtime::thread_lifecycle::handoff_history::render_handoff_message;
use serde_json::{Map, Value, json};
use std::collections::HashMap;
use std::sync::{Arc, Weak};

const STOPPED: &str = "The agent service has stopped.";

/// Registers the answers of this module for `scope` (the drain scheduler: "drain").
pub fn register_ports(host: &Arc<AgentHost>, scope: &'static str) {
    let ports = host.ports();
    ports.answer(scope, "personAccounts.mayStart", |request| {
        Ok(json!(crate::providers::person_accounts::may_start(request.str_arg(0)?)))
    });
    ports.answer(scope, "personAccounts.accountBlock", |request| {
        let agent_id = request.str_arg(0)?;
        let provider = request.arg(1).as_str().unwrap_or_default();
        let account = request.arg(2).as_str();
        Ok(crate::providers::person_accounts::account_block(agent_id, provider, account).map_or(Value::Null, Value::String))
    });
    // The projects' source (`setChatRuntimeSource`, `setProjectProviderUseSource`); without it, no chat runtime
    // override and no project provider rule.
    ports.answer(scope, "projectContext.chatRuntimeOverride", |request| {
        Ok(crate::providers::project_use::chat_runtime(request.str_arg(0)?, request.arg(1).as_str().unwrap_or_default()))
    });
    let weak = Arc::downgrade(host);
    ports.answer(scope, "projectProviderUse.block", move |request| {
        let agent_id = request.str_arg(0)?;
        let provider = request.arg(1).as_str().unwrap_or_default();
        let account = request.arg(2).as_str();
        let globally_on = || weak.upgrade().is_some_and(|host| host.providers().provider_setting_on(provider));
        let block = crate::providers::project_use::block(agent_id, provider, account, globally_on);
        let block = block.or_else(|| weak.upgrade().and_then(|host| crate::external_tools::start_block(&host, agent_id)));
        Ok(block.map_or(Value::Null, Value::String))
    });
    ports.answer(scope, "sessionSettings.sessionSettingsOverrides", |request| {
        Ok(session_settings_overrides(request.arg(0)))
    });
    let weak = Arc::downgrade(host);
    ports.answer(scope, "hooks.servesModel", move |request| {
        let host = weak.upgrade().ok_or(STOPPED)?;
        let model = request.arg(0).as_str().unwrap_or_default();
        let provider = request.arg(1).as_str().unwrap_or_default();
        Ok(json!(host.endpoints().serves_client(&host, model, provider, request.arg(2).as_u64())))
    });
    let weak = Arc::downgrade(host);
    ports.answer(scope, "hooks.fromChrome", move |request| {
        let host = weak.upgrade().ok_or(STOPPED)?;
        Ok(json!(host.delivery().from_chrome(request.str_arg(0)?)))
    });
    // The source is resolved by `deliveryPromptInput`, which gets it back in its options (`tags`).
    ports.answer(scope, "hooks.tagReferences", |request| {
        Ok(json!({ "agentId": request.arg(0), "threadId": request.arg(1) }))
    });
    let weak = Arc::downgrade(host);
    ports.answer(scope, "deliveryContent.deliveryPromptInput", move |request| {
        let host = weak.upgrade().ok_or(STOPPED)?;
        Ok(delivery_prompt_input(&host, request.arg(0), request.arg(1)))
    });
}

/// `sessionSettingsIdentity(agent)`.
fn session_settings_identity(agent: &Value) -> String {
    let provider = agent.get("provider").and_then(Value::as_str).unwrap_or_default();
    if provider != "acp" {
        return provider.to_string();
    }
    let model = agent.get("model").and_then(Value::as_str).unwrap_or_default();
    format!("acp:{}", crate::providers::model_choice::custom_agent_id_of_model(model).unwrap_or_default())
}

/// `sessionSettingsOverrides(agent)`: the saved session settings of the agent's provider, else `{}`.
pub fn session_settings_overrides(agent: &Value) -> Value {
    agent
        .get("sessionSettingOverrides")
        .and_then(|overrides| overrides.get(session_settings_identity(agent)))
        .filter(|settings| !settings.is_null())
        .cloned()
        .unwrap_or_else(|| json!({}))
}

/// `#tagReferences(agentId, threadId)`: what a chat tag of a message names now.
struct HostTags {
    host: Weak<AgentHost>,
    agent_id: String,
    thread_id: Option<String>,
}

impl TagSource for HostTags {
    fn tab(&self, tab_id: &str) -> Option<TabInfo> {
        let host = self.host.upgrade()?;
        let (title, url) = host.services().browser().tagged_tab(tab_id, &self.agent_id, self.thread_id.as_deref())?;
        Some(TabInfo { title, url })
    }

    fn thread(&self, task_id: &str) -> Option<ThreadInfo> {
        let host = self.host.upgrade()?;
        if !tasks::has(&host, &self.agent_id, task_id).ok()? {
            return None;
        }
        let record = tasks::require(&host, &self.agent_id, task_id).ok()?;
        let task = tasks::public_task(&host, &record).ok()?;
        let text = |key: &str| task.get(key).and_then(Value::as_str);
        let redact = |value: Option<&str>| value.filter(|value| !value.is_empty()).map(|value| host.redact_mcp(value));
        let info = |state: &str, detail: Option<String>| {
            Some(ThreadInfo { title: text("title").unwrap_or_default().to_string(), state: Some(state.into()), detail })
        };
        match (text("state"), task.get("outcome").and_then(Value::as_str)) {
            (Some("running"), _) => info("working", redact(text("progress"))),
            (Some("queued"), _) => info("queued", None),
            (_, Some("failed")) => info("failed", redact(text("error"))),
            (_, None) => info("idle", None),
            (_, Some(outcome)) => {
                let thread_id = text("threadId").unwrap_or_default().to_string();
                let answer = host.store().ok().and_then(|store| {
                    store
                        .database()
                        .with(|db| {
                            codebot_db::thread_misc::read_agent_history(
                                db.connection(),
                                &self.agent_id,
                                &thread_id,
                                &json!({ "author": "assistant", "limit": 1 }),
                            )
                        })
                        .ok()
                });
                let answer = answer
                    .as_ref()
                    .and_then(|page| page.pointer("/messages/0/message/text"))
                    .and_then(Value::as_str);
                info(if outcome == "completed" { "done" } else { "stopped" }, redact(answer))
            }
        }
    }
}

/// The `[id, name]` pairs of a message's attachments.
fn attachments_of(message: &Value) -> Vec<(String, String)> {
    message
        .get("attachments")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .map(|item| {
                    let field = |key: &str| item.get(key).and_then(Value::as_str).unwrap_or_default().to_string();
                    (field("id"), field("name"))
                })
                .collect()
        })
        .unwrap_or_default()
}

/// `deliveryPromptInput(context, sources)`: the input items of one delivery of a turn.
pub fn delivery_prompt_input(host: &Arc<AgentHost>, context: &Value, sources: &Value) -> Value {
    let context = &crate::member_files::with_own_attachments(host, context);
    let redactor = host.parts().redactor();
    let sources = &with_peer_names(host, context, sources);
    let resolved = resolved_pieces(host, &redactor, context, sources);
    let mut input = codebot_runtime::delivery::delivery_prompt_input(&json!({
        "context": context,
        "sources": sources,
        "resolved": resolved,
    }));
    note_other_device(host, context, &mut input);
    input
}

const OTHER_DEVICE_NOTE: &str = "[Sent from another device, not from this computer.]";

fn note_other_device(host: &Arc<AgentHost>, context: &Value, input: &mut Value) {
    let field = |key: &str| context.pointer(key).and_then(Value::as_str).unwrap_or_default();
    if field("/delivery/sender/kind") == "user"
        && host.delivery().from_other_device(field("/delivery/id"))
        && let Some(items) = input.as_array_mut()
    {
        items.push(json!({ "type": "text", "text": OTHER_DEVICE_NOTE }));
    }
}

fn with_peer_names(host: &Arc<AgentHost>, context: &Value, sources: &Value) -> Value {
    let mut sources = sources.clone();
    let mut peers = context.pointer("/delivery/peers").and_then(Value::as_array).cloned().unwrap_or_default();
    let tagged = owner_tagged_peers(host, context);
    if peers.is_empty() && tagged.is_empty() {
        return sources;
    }
    let Some(fields) = sources.as_object_mut() else { return sources };
    let names = fields.entry("agentNames").or_insert_with(|| json!({}));
    if let Some(names) = names.as_object_mut() {
        names.extend(tagged.into_iter().map(|(id, name)| (id, json!(name))));
        for peer in peers.drain(..) {
            let field = |key: &str| peer.get(key).and_then(Value::as_str).unwrap_or_default();
            if !field("id").is_empty() {
                names.insert(field("id").to_string(), json!(format!("{} on the server {}", field("name"), field("server"))));
            }
        }
    }
    sources
}

fn owner_tagged_peers(host: &Arc<AgentHost>, context: &Value) -> Vec<(String, String)> {
    let field = |key: &str| context.pointer(key).and_then(Value::as_str).unwrap_or_default();
    if field("/delivery/sender/kind") != "user" {
        return Vec::new();
    }
    let member = host.mailbox().with(|mailbox| mailbox.sender_member(field("/delivery/messageId")));
    let remote = member
        .and_then(|member| member.get("id").and_then(Value::as_str).map(str::to_string))
        .is_some_and(|id| host.services().host().channel_person_is_remote(&id));
    if remote {
        return Vec::new();
    }
    chat_tag_references(field("/delivery/text"))
        .into_iter()
        .filter(|tag| tag.kind == "agent")
        .filter_map(|tag| crate::peers::known_address_name(host, &tag.id).map(|name| (tag.id, name)))
        .collect()
}

/// The pieces of `deliveryPromptInput` that need the app (the `resolved` input of the Rust text).
fn resolved_pieces(host: &Arc<AgentHost>, redactor: &Redactor, context: &Value, sources: &Value) -> Value {
    let null = Value::Null;
    let delivery = context.get("delivery").unwrap_or(&null);
    let sender = delivery.get("sender").unwrap_or(&null);
    let text = |value: &Value, key: &str| value.get(key).and_then(Value::as_str).map(str::to_string);
    let sender_kind = text(sender, "kind").unwrap_or_default();
    let recipient = text(delivery, "recipientAgentId").unwrap_or_default();
    let from_teammate = sender_kind == "agent" && text(sender, "agentId").as_deref() != Some(recipient.as_str());
    let names: HashMap<String, String> = sources
        .get("agentNames")
        .and_then(Value::as_object)
        .map(|names| names.iter().map(|(id, name)| (id.clone(), name.as_str().unwrap_or_default().to_string())).collect())
        .unwrap_or_default();
    let tagged = |key: &str| sources.get("tags").and_then(|tags| tags.get(key)).and_then(Value::as_str).map(str::to_string);
    let tags = tagged("agentId").map(|agent_id| HostTags { host: Arc::downgrade(host), agent_id, thread_id: tagged("threadId") });
    let with_tags = DisplayOptions { file_headings: true, tags: tags.as_ref().map(|tags| tags as &dyn TagSource), home_skills: None };
    let without_tags = DisplayOptions::default();
    let message_text = text(delivery, "text").unwrap_or_default();
    let display_text = display_message_references(
        redactor,
        &message_text,
        &attachments_of(delivery),
        &names,
        if from_teammate { &without_tags } else { &with_tags },
    );
    let mut resolved = Map::new();
    resolved.insert("displayText".into(), json!(display_text));
    let gate = host.tools().gate_for(host, &recipient);
    resolved.insert("missingTools".into(), json!(codebot_runtime::tool_catalog::missing_tools(&gate)));
    let reply_to = text(delivery, "replyToMessageId").filter(|id| !id.is_empty());
    if sender_kind == "user"
        && let Some(reply_to) = &reply_to
    {
        let messages = sources.pointer("/snapshot/messages").and_then(Value::as_array);
        let referenced = messages.and_then(|messages| messages.iter().find(|message| text(message, "id").as_deref() == Some(reply_to)));
        let shown = referenced.map(|message| {
            display_message_references(
                redactor,
                &text(message, "text").unwrap_or_default(),
                &attachments_of(message),
                &names,
                &with_tags,
            )
        });
        resolved.insert("referencedText".into(), shown.map_or(Value::Null, Value::String));
    }
    if let Some(task) = sources.get("answeredRoutine").and_then(|routine| routine.get("task")).and_then(Value::as_str) {
        let shown = display_message_references(redactor, task, &[], &names, &without_tags);
        resolved.insert("routineTaskText".into(), json!(shown));
    }
    let woken: Vec<Value> = sources.get("wokenWaits").and_then(Value::as_array).cloned().unwrap_or_default();
    resolved.insert("wokenWaitsText".into(), json!(codebot_runtime::waits::woken_waits_prompt_text(&woken)));
    if sender_kind == "routine"
        && let Some(scheduled_for) = text(sender, "scheduledFor")
    {
        let timezone = sources.get("routineTimezone").and_then(Value::as_str);
        let lines = codebot_runtime::delivery::local_time::routine_local_time(&scheduled_for, timezone);
        resolved.insert("routineLocalTime".into(), json!(lines));
    }
    let skill_suggestion = sources
        .pointer("/snapshot/messages")
        .and_then(Value::as_array)
        .and_then(|messages| {
            let agent_name = names.get(&recipient).map_or("Agent", String::as_str);
            crate::skill_suggestion::pending_note(&text(delivery, "id").unwrap_or_default(), &sender_kind, messages, agent_name)
        });
    resolved.insert("skillSuggestion".into(), skill_suggestion.map_or(Value::Null, Value::String));
    let tagged: Vec<String> =
        chat_tag_references(&message_text).into_iter().filter(|tag| tag.kind == "agent").map(|tag| tag.id).collect();
    resolved.insert("taggedAgentIds".into(), json!(tagged));
    if let Some(resume) = context.get("resumeAfterUsageLimit").filter(|resume| resume.is_object()) {
        let previous: Vec<&str> = resume
            .get("previousTurnIds")
            .and_then(Value::as_array)
            .map(|ids| ids.iter().filter_map(Value::as_str).collect())
            .unwrap_or_default();
        let messages = sources.pointer("/snapshot/messages").and_then(Value::as_array).cloned().unwrap_or_default();
        let progress = messages
            .iter()
            .filter(|message| {
                text(message, "turnId").is_some_and(|turn| previous.contains(&turn.as_str()))
                    && text(message, "author").as_deref() == Some("assistant")
                    && text(message, "itemType").as_deref() != Some("commentary")
            })
            .map(|message| render_handoff_message(redactor, message, &names))
            .collect::<Vec<_>>()
            .join("\n\n");
        resolved.insert("progress".into(), json!(redactor.redact_secrets(&progress)));
        let steps = text(resume, "workSteps").unwrap_or_default();
        resolved.insert("workSteps".into(), json!(redactor.redact_text(&steps)));
    }
    Value::Object(resolved)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_session_settings_of_the_agents_provider() {
        let agent = json!({
            "provider": "codex",
            "model": "gpt-5",
            "sessionSettingOverrides": { "codex": { "effort": "high" }, "claude": { "effort": "low" } },
        });
        assert_eq!(session_settings_overrides(&agent), json!({ "effort": "high" }));
        assert_eq!(session_settings_overrides(&json!({ "provider": "claude" })), json!({}));
        let acp = json!({ "provider": "acp", "model": "x/y", "sessionSettingOverrides": { "acp:": { "a": 1 } } });
        let identity = session_settings_identity(&acp);
        assert!(identity.starts_with("acp:"), "{identity}");
    }
}
