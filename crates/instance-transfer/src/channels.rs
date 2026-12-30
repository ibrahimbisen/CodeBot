//! The channels of the transfer (`prepareExport`'s channel loop and `#importChannel` of
//! `instance-transfer-service.ts`): the channel with its members, its memories and routines, its webhook routines
//! and, when asked for, its messages. The channel store is the app's (`AgentService` and `ChannelStorePort`).
use codebot_agent_host::channels::contract::{is_channel_browser, is_channel_draft, is_channel_icon};
use codebot_app_catalog::agent_text::{source_text, text};
use codebot_app_catalog::error::{ChannelError, Outcome};
use codebot_app_catalog::import::archive::{Archive, AVATAR_SOURCE_BYTES, avatar_image, error_text, read_entries};
use codebot_app_services::AgentService;
use serde_json::{Map, Value, json};

use crate::history::{
    ChannelMessagesImport, decode_channel_files, export_channel_messages, import_channel_messages,
};
use crate::manifest::{TRANSFER_CHANNELS, channel_prefix};
use crate::parts::TransferParts;
use crate::runs::{decode_runs, transfer_runs};
use crate::webhooks::{import_webhook_routines, read_webhook_routines};
use crate::zip::ZipEntry;

/// `INPUT_LIMITS.agentDescription`.
const DESCRIPTION_LIMIT: usize = 2_000;
const ROUTINE_RUNS_PAGE: usize = 100;

fn plain(message: impl Into<String>) -> ChannelError {
    ChannelError::plain(message)
}

fn units(text: &str, end: usize) -> String {
    let all: Vec<u16> = text.encode_utf16().take(end).collect();
    String::from_utf16_lossy(&all)
}

fn extension(mime: &str) -> &'static str {
    match mime {
        "image/png" => "png",
        "image/jpeg" => "jpg",
        _ => "webp",
    }
}

fn truthy(value: &Value) -> bool {
    !(value.is_null() || value.as_bool() == Some(false) || value.as_str() == Some("") || value.as_f64() == Some(0.0))
}

/// `transferRoutine(routine)` of a routine or a channel routine: the schedule is in its trigger.
pub fn transfer_routine(routine: &Value) -> Value {
    let mut out = Map::new();
    out.insert("key".into(), routine["id"].clone());
    for key in ["name", "instruction", "active", "timezone"] {
        out.insert(key.into(), routine[key].clone());
    }
    out.insert("schedule".into(), routine["trigger"]["schedule"].clone());
    for key in ["limitPolicy", "missedPolicy", "runIn"] {
        if truthy(&routine[key]) {
            out.insert(key.into(), routine[key].clone());
        }
    }
    Value::Object(out)
}

/// `runsOf(read)`: the runs of a routine, or none when the read failed or found nothing.
pub fn runs_of<E>(read: Result<Vec<Value>, E>) -> Option<Value> {
    let runs = transfer_runs(&read.ok()?);
    (!runs.is_empty()).then(|| json!(runs))
}

/// `transferBrowser(browser, map)`: a browser that is one member follows the member, or is none.
fn transfer_browser(browser: &Value, map: &dyn Fn(&str) -> Option<String>) -> Value {
    if browser["kind"] != "member" {
        return browser.clone();
    }
    match browser["agentId"].as_str().and_then(map) {
        Some(agent_id) => json!({ "kind": "member", "agentId": agent_id }),
        None => json!({ "kind": "none" }),
    }
}

/// What the export of the channels is given.
pub struct ChannelExport<'a> {
    pub agents: &'a dyn AgentService,
    pub parts: &'a TransferParts,
    /// The agent ids to keys of the export.
    pub keys: &'a [(String, String)],
    /// `input.includeChannelMessages ?? input.includeHistory`.
    pub with_messages: bool,
}

/// The channels of an export and the keys they got (`channels`, `channelKeys`), with the bytes of their files.
pub struct ChannelsExported {
    pub channels: Vec<Value>,
    pub keys: Vec<(String, String)>,
    pub bytes: u64,
}

/// The channel loop of `prepareExport`.
pub async fn export_channels(
    input: &ChannelExport<'_>,
    entries: &mut Vec<ZipEntry>,
    warnings: &mut Vec<String>,
) -> Outcome<ChannelsExported> {
    let agents = input.agents;
    let service = |error: codebot_app_services::ServiceError| plain(error.message);
    let ids = match agents.channel_ids().await {
        Ok(ids) => ids,
        // The app has not wired the channels yet: there are none to take.
        Err(error) if error.is_not_ready() => Vec::new(),
        Err(error) => return Err(service(error)),
    };
    let key_of = |id: &str| input.keys.iter().find(|(known, _)| known == id).map(|(_, key)| key.clone());
    let mut out = ChannelsExported { channels: Vec::new(), keys: Vec::new(), bytes: 0 };
    for channel_id in ids {
        let channel = agents.get_channel(&channel_id).await.map_err(service)?;
        if codebot_agent_host::channels::people::is_people_chat(&channel) {
            warnings.push(source_text("error.import.transferGroupChatStays", &[("name", channel["name"].as_str().unwrap_or_default())]));
            continue;
        }
        let members: Vec<String> = channel["members"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|member| member["agentId"].as_str().and_then(key_of))
            .collect();
        if members.is_empty() {
            continue;
        }
        if out.channels.len() == TRANSFER_CHANNELS {
            warnings.push(source_text("error.import.transferChannelLimit", &[("limit", &TRANSFER_CHANNELS.to_string())]));
            break;
        }
        let name = channel["name"].as_str().unwrap_or_default();
        let instructions = channel["instructions"].as_str().unwrap_or_default();
        if instructions.encode_utf16().count() > DESCRIPTION_LIMIT {
            warnings.push(source_text(
                "error.import.transferChannelInstructionsCut",
                &[("name", name), ("limit", &DESCRIPTION_LIMIT.to_string())],
            ));
        }
        let id_value = channel.get("id");
        let key = if codebot_app_catalog::import::manifest::is_import_key(id_value) {
            channel_id.clone()
        } else {
            format!("channel-{}", out.channels.len() + 1)
        };
        out.keys.push((channel_id.clone(), key.clone()));
        let prefix = channel_prefix(&key);
        let mut image = Value::Null;
        if let Some(resolved) = agents.resolve_channel_image(&channel_id).await {
            let file = format!("{prefix}image.{}", extension(resolved["mimeType"].as_str().unwrap_or_default()));
            let path = resolved["path"].as_str().unwrap_or_default().to_owned();
            entries.push(ZipEntry { name: file.clone(), read: Box::new(move || std::fs::read(path)), executable: None });
            image = json!(file);
        }
        let mut item = Map::new();
        item.insert("key".into(), json!(key));
        item.insert("name".into(), channel["name"].clone());
        item.insert("title".into(), channel["title"].clone());
        item.insert("instructions".into(), json!(units(instructions, DESCRIPTION_LIMIT)));
        item.insert("members".into(), json!(members));
        let lead = channel["leadAgentId"].as_str().filter(|lead| !lead.is_empty());
        item.insert("lead".into(), lead.and_then(key_of).map_or(Value::Null, Value::String));
        if !channel["isolated"].is_null() {
            item.insert("isolated".into(), channel["isolated"].clone());
        }
        if truthy(&channel["browser"]) {
            item.insert("browser".into(), transfer_browser(&channel["browser"], &|id| key_of(id)));
        }
        if truthy(&channel["icon"]) {
            item.insert("icon".into(), channel["icon"].clone());
        }
        item.insert("image".into(), image);
        item.insert("archived".into(), channel["archived"].clone());
        let memories = agents.list_channel_memories(&channel_id).await.map_err(service)?;
        item.insert("memories".into(), json!(memories.iter().map(|memory| memory["text"].clone()).collect::<Vec<_>>()));
        let mut routines = Vec::new();
        for routine in agents.list_channel_routines(&channel_id).await.map_err(service)? {
            let mut one = transfer_routine(&routine);
            if input.with_messages {
                let page = json!({ "channelId": channel_id, "routineId": routine["id"], "limit": ROUTINE_RUNS_PAGE });
                if let Some(runs) = runs_of(agents.list_channel_routine_runs(page, true).await) {
                    one["runs"] = runs;
                }
            }
            routines.push(one);
        }
        item.insert("routines".into(), json!(routines));
        let hooks = read_webhook_routines(
            input.parts.webhooks.as_deref(),
            json!({ "kind": "channel", "id": channel_id }),
        )
        .await;
        if !hooks.is_empty() {
            item.insert("webhookRoutines".into(), json!(hooks));
        }
        if input.with_messages {
            if let Some(store) = input.parts.channel_store.as_deref() {
                let (parts, files, bytes) =
                    export_channel_messages(agents, store, (&channel_id, channel["name"].as_str().unwrap_or_default()), &prefix, input.keys, entries, warnings).await?;
                out.bytes += bytes;
                if !parts.is_empty() {
                    item.insert("messages".into(), json!(parts));
                }
                if !files.is_empty() {
                    item.insert("files".into(), json!(files));
                }
            }
        }
        out.channels.push(Value::Object(item));
    }
    Ok(out)
}

/// `importRuns(write, runs, runIds, warning, warnings)`.
pub fn map_run_ids(ids: &[String], runs: &[Value], run_ids: &mut Map<String, Value>) {
    for (index, run) in runs.iter().enumerate() {
        if let (Some(id), Some(old)) = (ids.get(index), run["id"].as_str()) {
            run_ids.insert(old.to_owned(), json!(id));
        }
    }
}

/// What `importChannel` is given besides the channel.
pub struct ChannelImport<'a> {
    pub agents: &'a dyn AgentService,
    pub parts: &'a TransferParts,
    pub archive: &'a Archive,
    pub agent_ids: &'a Map<String, Value>,
    pub exporter: Option<&'a str>,
    pub actor: &'a Value,
    pub fallback_timezone: &'a str,
    pub scratch: &'a std::path::Path,
}

/// `importChannel(...)`: the id of the new channel, or `None` when none of its members came. A failure deletes the
/// channel again.
pub async fn import_channel(
    input: &ChannelImport<'_>,
    source: &Value,
    routine_ids: &mut Map<String, Value>,
    run_ids: &mut Map<String, Value>,
    warnings: &mut Vec<String>,
) -> Outcome<Option<String>> {
    let agents = input.agents;
    let agent_of = |key: &str| input.agent_ids.get(key).and_then(Value::as_str).map(str::to_owned);
    let members: Vec<String> =
        source["members"].as_array().into_iter().flatten().filter_map(|key| key.as_str().and_then(agent_of)).collect();
    if members.is_empty() {
        return Ok(None);
    }
    let lead = source["lead"].as_str().and_then(agent_of);
    let mut draft = Map::new();
    for name in ["name", "title", "instructions"] {
        draft.insert(name.into(), source[name].clone());
    }
    draft.insert("members".into(), json!(members.iter().map(|id| json!({ "agentId": id })).collect::<Vec<_>>()));
    draft.insert("leadAgentId".into(), lead.clone().map_or(Value::Null, Value::String));
    if !source["isolated"].is_null() {
        draft.insert("isolated".into(), source["isolated"].clone());
    }
    if let Some(browser) = source.get("browser") {
        let value = if is_channel_browser(Some(browser)) {
            transfer_browser(browser, &|key| agent_of(key))
        } else {
            json!({ "kind": "none" })
        };
        draft.insert("browser".into(), value);
    }
    if is_channel_icon(source.get("icon")) {
        draft.insert("icon".into(), source["icon"].clone());
    }
    let draft = Value::Object(draft);
    if !is_channel_draft(&draft, DESCRIPTION_LIMIT) {
        return Err(plain(text("error.import.transferNotFile")));
    }
    let name = source["name"].as_str().unwrap_or_default();
    let image = match source["image"].as_str() {
        Some(path) => {
            let found = avatar_image(read_entries(input.archive, [path], AVATAR_SOURCE_BYTES)?.remove(path));
            if found.is_none() {
                warnings.push(source_text("error.import.avatarSkipped", &[("name", name)]));
            }
            found
        }
        None => None,
    };
    let command = json!({ "type": "save", "operationId": uuid::Uuid::new_v4().to_string(), "channelId": uuid::Uuid::new_v4().to_string(), "draft": draft });
    let channel = agents.channel_command(command, input.actor.clone()).await.map_err(|error| plain(error.message))?;
    let channel_id = channel["id"].as_str().unwrap_or_default().to_owned();
    let filled = fill_channel(input, source, &channel_id, name, image, &members, lead.as_deref(), routine_ids, run_ids, warnings).await;
    match filled {
        Ok(()) => Ok(Some(channel_id)),
        Err(error) => {
            let _ = agents.delete_channel(&channel_id).await;
            Err(error)
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn fill_channel(
    input: &ChannelImport<'_>,
    source: &Value,
    channel_id: &str,
    name: &str,
    image: Option<codebot_app_services::AvatarImage>,
    members: &[String],
    lead: Option<&str>,
    routine_ids: &mut Map<String, Value>,
    run_ids: &mut Map<String, Value>,
    warnings: &mut Vec<String>,
) -> Outcome<()> {
    let agents = input.agents;
    if image.is_some() {
        agents.set_channel_image(channel_id, image).await.map_err(|error| plain(error.message))?;
    }
    for memory in source["memories"].as_array().into_iter().flatten() {
        let _ = agents.create_channel_memory(json!({ "channelId": channel_id, "text": memory })).await;
    }
    for routine in source["routines"].as_array().into_iter().flatten() {
        let zone = routine["timezone"].as_str().unwrap_or_default();
        let mut request = json!({
            "channelId": channel_id, "name": routine["name"], "instruction": routine["instruction"],
            "active": routine["active"],
            "timezone": if codebot_catalog::agents::valid_timezone(zone) { zone } else { input.fallback_timezone },
            "schedule": routine["schedule"],
        });
        for key in ["limitPolicy", "missedPolicy"] {
            if truthy(&routine[key]) {
                request[key] = routine[key].clone();
            }
        }
        let routine_name = routine["name"].as_str().unwrap_or_default();
        match agents.create_channel_routine(request).await {
            Ok(created) => {
                let routine_id = created["id"].as_str().unwrap_or_default().to_owned();
                routine_ids.insert(routine["key"].as_str().unwrap_or_default().to_owned(), json!(routine_id));
                let runs = decode_runs(routine["runs"].as_array().map(Vec::as_slice), true);
                if !runs.is_empty() {
                    match agents.import_channel_routine_runs(channel_id, &routine_id, runs.clone()).await {
                        Ok(ids) => map_run_ids(&ids, &runs, run_ids),
                        Err(_) => warnings.push(source_text(
                            "error.import.transferRunsSkipped",
                            &[("name", name), ("routine", routine_name)],
                        )),
                    }
                }
            }
            Err(error) => warnings.push(source_text(
                "error.import.routineSkipped",
                &[("name", name), ("routine", routine_name), ("reason", &error_text(&plain(error.message)))],
            )),
        }
    }
    let hooks: Vec<Value> = source["webhookRoutines"].as_array().cloned().unwrap_or_default();
    import_webhook_routines(
        input.parts.webhooks.as_deref(),
        json!({ "kind": "channel", "id": channel_id }),
        &hooks,
        name,
        routine_ids,
        warnings,
        input.fallback_timezone,
        false,
    )
    .await;
    let messages: Vec<String> =
        source["messages"].as_array().into_iter().flatten().filter_map(Value::as_str).map(str::to_owned).collect();
    let (Some(store), false) = (input.parts.channel_store.as_deref(), messages.is_empty()) else { return archive_if(input, source, channel_id).await };
    let prefix = channel_prefix(source["key"].as_str().unwrap_or_default());
    import_channel_messages(
        input.archive,
        store,
        ChannelMessagesImport {
            channel_id,
            channel_name: name,
            parts: &messages,
            files: decode_channel_files(&source["files"], &prefix),
            prefix: &prefix,
            agent_ids: input.agent_ids,
            routine_ids,
            run_ids,
            exporter: input.exporter,
            actor: input.actor,
            file_owner: lead.or(members.first().map(String::as_str)),
            scratch: input.scratch,
        },
        warnings,
    )
    .await?;
    let last = store.messages(channel_id, Some(1)).await.map_err(|error| plain(error.message))?;
    if let Some(last) = last.last() {
        let read = json!({
            "type": "read", "operationId": uuid::Uuid::new_v4().to_string(), "channelId": channel_id,
            "throughSequence": last["sequence"],
        });
        agents.channel_command(read, input.actor.clone()).await.map_err(|error| plain(error.message))?;
    }
    archive_if(input, source, channel_id).await
}

async fn archive_if(input: &ChannelImport<'_>, source: &Value, channel_id: &str) -> Outcome<()> {
    if source["archived"] == Value::Bool(true) {
        let command = json!({ "type": "archive", "operationId": uuid::Uuid::new_v4().to_string(), "channelId": channel_id });
        input.agents.channel_command(command, input.actor.clone()).await.map_err(|error| plain(error.message))?;
    }
    Ok(())
}
