use codebot_app_catalog::agent_text::source_text;
use codebot_app_catalog::import::manifest::is_import_key;
use codebot_app_catalog::js::js_len;
use serde_json::{Map, Value, json};

use crate::parts::{MemberPreferences, MemberPreferencesPort, TransferPin};

const ACCOUNT_ID: usize = 128;
const PINS: usize = 1000;
const LEVELS: [&str; 3] = ["all", "needs-me", "nothing"];
const PIN_KINDS: [&str; 2] = ["agent", "channel"];

type Keys<'a> = &'a [(String, String)];

fn key_of(keys: Keys<'_>, id: &str) -> Option<String> {
    keys.iter().find(|(known, _)| known == id).map(|(_, key)| key.clone())
}

pub fn export_member_preferences(port: &dyn MemberPreferencesPort, agent_keys: Keys<'_>, channel_keys: Keys<'_>) -> Vec<Value> {
    port.read()
        .iter()
        .map(|member| {
            let agents: Vec<Value> = member
                .agents
                .iter()
                .filter_map(|(id, level)| Some(json!({ "agentId": key_of(agent_keys, id)?, "level": level })))
                .collect();
            let pins: Vec<Value> = member
                .pins
                .iter()
                .filter_map(|pin| {
                    let keys = if pin.kind == "agent" { agent_keys } else { channel_keys };
                    Some(json!({ "kind": pin.kind, "id": key_of(keys, &pin.id)? }))
                })
                .collect();
            json!({ "accountId": member.account_id, "server": member.server, "agents": agents, "pins": pins })
        })
        .collect()
}

fn level(value: &Value) -> Option<String> {
    value.as_str().filter(|level| LEVELS.contains(level)).map(str::to_owned)
}

fn decode(value: &Value) -> Option<MemberPreferences> {
    let account_id = value.get("accountId")?.as_str().filter(|id| js_len(id) <= ACCOUNT_ID)?.to_owned();
    let list = |name: &str| value[name].as_array().cloned().unwrap_or_default();
    let agents = list("agents")
        .iter()
        .filter(|entry| is_import_key(entry.get("agentId")))
        .filter_map(|entry| Some((entry["agentId"].as_str()?.to_owned(), level(&entry["level"])?)))
        .collect();
    let pins = list("pins")
        .iter()
        .take(PINS)
        .filter(|entry| is_import_key(entry.get("id")))
        .filter_map(|entry| {
            let kind = entry["kind"].as_str().filter(|kind| PIN_KINDS.contains(kind))?;
            Some(TransferPin { kind: kind.to_owned(), id: entry["id"].as_str()?.to_owned() })
        })
        .collect();
    Some(MemberPreferences { account_id, server: level(&value["server"]), agents, pins })
}

fn mapped(member: MemberPreferences, agent_ids: &Map<String, Value>, channel_ids: &Map<String, Value>) -> MemberPreferences {
    let id_of = |ids: &Map<String, Value>, key: &str| ids.get(key).and_then(Value::as_str).map(str::to_owned);
    MemberPreferences {
        agents: member.agents.into_iter().filter_map(|(key, level)| Some((id_of(agent_ids, &key)?, level))).collect(),
        pins: member
            .pins
            .into_iter()
            .filter_map(|pin| {
                let ids = if pin.kind == "agent" { agent_ids } else { channel_ids };
                Some(TransferPin { id: id_of(ids, &pin.id)?, kind: pin.kind })
            })
            .collect(),
        account_id: member.account_id,
        server: member.server,
    }
}

pub async fn import_member_preferences(
    port: &dyn MemberPreferencesPort,
    values: &[Value],
    agent_ids: &Map<String, Value>,
    channel_ids: &Map<String, Value>,
    owner: bool,
    warnings: &mut Vec<String>,
) {
    let mut failed = 0usize;
    for member in values.iter().filter_map(decode) {
        if port.apply(mapped(member, agent_ids, channel_ids), owner).await.is_err() {
            failed += 1;
        }
    }
    if failed > 0 {
        warnings.push(source_text("error.import.transferMemberPreferencesSkipped", &[("count", &failed.to_string())]));
    }
}
