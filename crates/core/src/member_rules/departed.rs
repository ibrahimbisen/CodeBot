use super::{AppMemberRules, People, member_rules};
use crate::channels::Context;
use crate::prefs::files::{self, Text};
use codebot_agent_host::member_rules::MemberRules;
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

const FILE: &str = "codebot-departed-members-v1.json";
const TRIES: u32 = 60;
const WAIT_BETWEEN_TRIES: Duration = Duration::from_secs(5);

#[derive(Default)]
struct Turn(tokio::sync::Mutex<()>);

#[derive(Debug, Default, Clone, PartialEq, Eq)]
struct Record {
    known: BTreeSet<String>,
    stopped: BTreeSet<String>,
}

fn path(context: &Context) -> PathBuf {
    context.user_data.join(FILE)
}

fn read(path: &Path) -> Option<Record> {
    let text = match files::read_text(path) {
        Text::Missing => return Some(Record::default()),
        Text::Failed(_) => return None,
        Text::Read(text) => text,
    };
    let Some(saved) = files::parse_json(&text) else {
        return files::keep_damaged_file(path).is_ok().then(Record::default);
    };
    let people = |key: &str| saved[key].as_array().into_iter().flatten().filter_map(Value::as_str).map(str::to_owned).collect();
    Some(Record { known: people("known"), stopped: people("stopped") })
}

fn write(context: &Context, record: &Record) {
    let value = json!({ "version": 1, "known": record.known, "stopped": record.stopped });
    if files::write_json_atomically(&path(context), &value).is_err() {
        tracing::warn!("The list of the people who left this server did not save.");
    }
}

fn gone(record: &Record, people: &People, rules: &AppMemberRules) -> Vec<String> {
    let candidates = record.known.union(&people.claimed).chain(&people.disabled).collect::<BTreeSet<_>>();
    candidates.into_iter().filter(|person| !people.active.contains(*person) && rules.is_member(person)).cloned().collect()
}

pub fn people_changed(context: &Context) {
    let Ok(runtime) = tokio::runtime::Handle::try_current() else { return };
    let context = context.clone();
    runtime.spawn(async move {
        for _ in 0..TRIES {
            if stop_departed(&context).await {
                return;
            }
            tokio::time::sleep(WAIT_BETWEEN_TRIES).await;
        }
    });
}

pub async fn stop_departed(context: &Context) -> bool {
    let turn = context.shared(|_| Turn::default());
    let _one = turn.0.lock().await;
    let rules = member_rules(context);
    let Some(people) = rules.people() else { return true };
    let Some(before) = read(&path(context)) else {
        tracing::warn!("The list of the people who left this server did not read.");
        return false;
    };
    let mut record = before.clone();
    record.known.extend(people.active.iter().cloned());
    record.stopped.retain(|person| !people.active.contains(person));
    let mut complete = true;
    for person in gone(&record, &people, &rules) {
        if record.stopped.contains(&person) {
            continue;
        }
        if stop_person(context, &rules, &person).await {
            record.stopped.insert(person);
        } else {
            complete = false;
        }
    }
    if record != before {
        write(context, &record);
    }
    complete
}

async fn stop_person(context: &Context, rules: &Arc<AppMemberRules>, person: &str) -> bool {
    let agents = context.services.agents();
    let mut complete = true;
    for mcp_server_id in rules.parts().mcp_owners.owned_by(person) {
        let known = agents.list_mcp_servers().await.unwrap_or_default();
        let enabled = known.iter().any(|server| server["id"] == json!(mcp_server_id) && server["enabled"] == json!(true));
        if !enabled {
            continue;
        }
        let off = json!({ "mcpServerId": mcp_server_id, "enabled": false });
        if let Err(error) = agents.set_mcp_server_enabled(off).await {
            tracing::warn!(error = %error.message, "An MCP server of a person who left was not switched off.");
            complete = false;
        }
    }
    let existing: Vec<String> = match agents.list_agents().await {
        Ok(list) => list.iter().filter_map(|agent| agent["id"].as_str().map(str::to_owned)).collect(),
        Err(_) => return false,
    };
    let own: Vec<String> = rules.agents_of(person).into_iter().filter(|agent| existing.contains(agent)).collect();
    if let Err(error) = agents.stop_person_work(person, own).await {
        tracing::warn!(error = %error.message, "The work of a person who left did not stop.");
        complete = false;
    }
    complete
}
