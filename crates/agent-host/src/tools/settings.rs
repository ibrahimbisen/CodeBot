//! `codebot.show_setting` (`setting-links.ts` and the router step): a search over the settings, the server places and
//! the chat places, or the card of one setting in the chat. The tables are generated from the TS file
//! (`tools/gen-setting-links.ts` writes `data/setting-links.json`).
use super::env::ToolEnv;
use super::host_env::HostEnv;
use codebot_runtime::tools::{ToolError, tool_result};
use serde_json::{Value, json};
use std::sync::OnceLock;

fn data() -> &'static Value {
    static DATA: OnceLock<Value> = OnceLock::new();
    DATA.get_or_init(|| serde_json::from_str(include_str!("data/setting-links.json")).unwrap_or(Value::Null))
}

fn text<'a>(value: &'a Value, key: &str) -> &'a str {
    value.get(key).and_then(Value::as_str).unwrap_or_default()
}

fn strings(key: &str) -> Vec<String> {
    data()[key].as_array().map(|list| list.iter().filter_map(Value::as_str).map(str::to_string).collect()).unwrap_or_default()
}

/// `terms(text)`: lower-case words of letters and digits, longer than one character.
fn terms(input: &str) -> Vec<String> {
    input
        .to_lowercase()
        .split(|c: char| !c.is_alphanumeric())
        .filter(|term| term.chars().count() > 1)
        .map(str::to_string)
        .collect()
}

/// `hits(term, words)`.
fn hits(term: &str, words: &[String]) -> bool {
    let length = term.chars().count();
    words.iter().any(|word| {
        word == term || (length > 3 && word.starts_with(term)) || (word.chars().count() > 3 && term.starts_with(word.as_str()))
    })
}

/// `score(queryTerms, entry, sentences)`.
fn score(query: &[String], entry: &Value, sentences: bool) -> usize {
    let title = terms(text(entry, "title"));
    let words = terms(text(entry, "words"));
    let rest = if sentences { terms(&format!("{} {}", text(entry, "about"), text(entry, "place"))) } else { Vec::new() };
    query
        .iter()
        .map(|term| {
            if hits(term, &title) {
                3
            } else if hits(term, &words) {
                2
            } else if term.chars().count() > 2 && hits(term, &rest) {
                1
            } else {
                0
            }
        })
        .sum()
}

/// `rank(items, entry, queryTerms, limit, sentences)`: a stable sort by score, best first.
fn rank<'a>(items: Vec<(&'a str, &'a Value)>, query: &[String], limit: usize, sentences: bool) -> Vec<(&'a str, &'a Value)> {
    if query.is_empty() {
        return Vec::new();
    }
    let mut scored: Vec<(usize, (&str, &Value))> =
        items.into_iter().map(|item| (score(query, item.1, sentences), item)).filter(|(score, _)| *score > 0).collect();
    scored.sort_by(|a, b| b.0.cmp(&a.0));
    scored.into_iter().take(limit).map(|(_, item)| item).collect()
}

fn is_setting_id(id: &str) -> bool {
    data()["scopes"].get(id).is_some()
}

/// `settingLinkSummary(id)`.
fn summary(id: &str) -> Value {
    let entry = &data()["links"][id];
    json!({ "id": id, "title": entry["title"], "place": entry["place"], "about": entry["about"] })
}

/// `agentAccessSummary(summary, levels)`: the access setting names the choices of the agent that asks.
fn with_access_choices(mut shown: Value, levels: &[&str]) -> Value {
    if shown["id"] != "agent.access" || levels.len() == 3 {
        return shown;
    }
    let names = levels.iter().map(|level| match *level {
        "workspace" => "Workspace only",
        "ask" => "Ask first",
        _ => "Full access",
    });
    let choices = names.collect::<Vec<_>>().join(", ");
    shown["about"] = json!(format!(
        "What the agent can do without approval. Your choices are: {choices}. For another agent, read_agent gives its choices in permissionLevels."
    ));
    shown
}

/// `#settingForCaller(summary, callerId)`.
fn setting_for(env: &HostEnv, shown: Value, sender: &str) -> Value {
    if shown["id"] != "agent.access" {
        return shown;
    }
    let agents = env.list_agents().unwrap_or_default();
    match agents.iter().find(|agent| text(agent, "id") == sender) {
        Some(agent) => with_access_choices(shown, &super::profile::permission_levels(env, agent).1),
        None => shown,
    }
}

fn place(entry: &Value) -> Value {
    json!({ "title": entry["title"], "place": entry["place"], "about": entry["about"] })
}

/// `searchSettingLinks(query)`.
fn search_setting_links(query: &str) -> Vec<Value> {
    let ids = strings("ids");
    let items: Vec<(&str, &Value)> = ids
        .iter()
        .filter(|id| id.as_str() != "appearance.language")
        .filter_map(|id| data()["links"].get(id.as_str()).map(|entry| (id.as_str(), entry)))
        .collect();
    rank(items, &terms(query), 5, true).into_iter().map(|(id, _)| summary(id)).collect()
}

/// `searchChatPlaces(query)`.
fn search_chat_places(query: &str) -> Vec<Value> {
    let items: Vec<(&str, &Value)> =
        data()["chatPlaces"].as_array().map(|list| list.iter().map(|entry| ("", entry)).collect()).unwrap_or_default();
    rank(items, &terms(query), 1, false).into_iter().map(|(_, entry)| place(entry)).collect()
}

/// `searchServerPlaces(query)`.
fn search_server_places(query: &str) -> Vec<Value> {
    let query = terms(query);
    let server_terms = strings("serverTerms");
    let provider_words = strings("providerWords");
    let account_words = strings("accountWords");
    let asks_provider_account =
        query.iter().any(|term| hits(term, &account_words)) && query.iter().any(|term| term == "switch" || provider_words.contains(term));
    let all: Vec<&Value> = data()["serverPlaces"].as_array().map(|list| list.iter().collect()).unwrap_or_default();
    let places: Vec<&Value> = if query.iter().any(|term| hits(term, &server_terms)) {
        all
    } else {
        all.into_iter()
            .filter(|entry| {
                let without: Vec<String> = entry
                    .get("foundWithoutServerWord")
                    .and_then(Value::as_array)
                    .map(|list| list.iter().filter_map(Value::as_str).map(str::to_string).collect())
                    .unwrap_or_default();
                (!without.is_empty() && query.iter().any(|term| hits(term, &without)))
                    || (entry.get("answersProviderAccountQuestion") == Some(&Value::Bool(true)) && asks_provider_account)
            })
            .collect()
    };
    if places.is_empty() {
        return Vec::new();
    }
    let scored: Vec<String> = query.into_iter().filter(|term| !hits(term, &server_terms)).collect();
    rank(places.into_iter().map(|entry| ("", entry)).collect(), &scored, 2, false).into_iter().map(|(_, entry)| place(entry)).collect()
}

/// The `show_setting` step of `#handleCodeBotTool`.
pub fn show_setting(env: &HostEnv, params: &Value, sender: &str, execution: &str) -> super::env::Res<Value> {
    let Some(setting) = params.pointer("/arguments/setting").and_then(Value::as_str) else {
        return Err(ToolError::failed("setting must be a setting id or words."));
    };
    let setting = super::schema::js_trim(setting);
    if !is_setting_id(setting) || setting == "appearance.language" {
        let matches: Vec<Value> = search_setting_links(setting).into_iter().map(|shown| setting_for(env, shown, sender)).collect();
        let server_places = search_server_places(setting);
        let chat_places = search_chat_places(setting);
        let found = !matches.is_empty() || !server_places.is_empty() || !chat_places.is_empty();
        let apps = "An app in Marketplace, such as Telegram, Slack or Notion, is not a setting: for one, call suggest_marketplace_app with its id.";
        let next = if found {
            [
                if matches.is_empty() {
                    ""
                } else {
                    "No card shows yet. Choose the one setting that does what the user wants and call show_setting again with its id."
                },
                if server_places.is_empty() {
                    ""
                } else {
                    "A server place has no id and no card: when it fits, give the user its steps in words, and say who can do it."
                },
                if chat_places.is_empty() {
                    ""
                } else {
                    "A chat place is a feature of the chat itself, with no id and no card: when it fits, tell the user in words where it is and what it does."
                },
                apps,
                "When none fits, try other English words once, then say that you found no setting for it.",
            ]
            .into_iter()
            .filter(|part| !part.is_empty())
            .collect::<Vec<_>>()
            .join(" ")
        } else {
            format!(
                "No setting matches. {apps} For a setting, try other English words once, such as the name of the feature. Otherwise say that you found no setting for it, and offer codebot.send_feedback with an idea."
            )
        };
        let mut out = serde_json::Map::new();
        out.insert("status".into(), json!(if found { "matches" } else { "not_found" }));
        out.insert("matches".into(), Value::Array(matches));
        if !server_places.is_empty() {
            out.insert("serverPlaces".into(), Value::Array(server_places));
        }
        if !chat_places.is_empty() {
            out.insert("chatPlaces".into(), Value::Array(chat_places));
        }
        out.insert("next".into(), json!(next));
        return Ok(tool_result(&Value::Object(out)));
    }
    let shown = setting_for(env, summary(setting), sender);
    let title = text(&shown, "title");
    super::cards::post_system_card(
        env,
        sender,
        execution,
        params.get("turnId").and_then(Value::as_str).unwrap_or_default(),
        &format!("{}{setting}", text(data(), "itemTypePrefix")),
        &crate::texts::text_with("status.agent.settingShown", &[("setting", crate::texts::Param::Text(title))]),
        "setting.shown",
        json!({ "settingId": setting }),
    )?;
    let agent_scope = data()["scopes"][setting].as_str() == Some("agent");
    let next = if !agent_scope {
        "The card is in the chat. On the CodeBot desktop app, its Open button shows the row in CodeBot Settings of the computer that shows the chat; the web client shows only where it is. In one or two sentences, tell the user what the setting does and what to choose there. Do not describe the card."
    } else if crate::channels::store::store(env.host()).channel_for_thread(execution).ok().flatten().is_some() {
        "The card is in the channel. In a channel it has no Open button: the user opens the row in your agent settings from their own chat with you. In one or two sentences, tell the user what the setting does and what to choose there. Do not describe the card."
    } else {
        "The card is in the chat. Its Open button shows the row in your agent settings in the side panel. In one or two sentences, tell the user what the setting does and what to choose there. Do not describe the card."
    };
    Ok(tool_result(&json!({ "status": "shown", "setting": shown, "next": next })))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_agent_finds_the_working_style_and_the_choice_for_threads() {
        for (query, id) in [
            ("working style", "general.working-style"),
            ("agents may open threads", "general.agent-threads"),
            ("stop agents from opening threads", "general.agent-threads"),
        ] {
            let first = search_setting_links(query).into_iter().next().unwrap_or_default();
            assert_eq!(first["id"], id, "{query}: {first}");
        }
    }

    #[test]
    fn a_question_about_switching_accounts_finds_the_button() {
        for query in ["switch account", "switch claude account", "change codex account"] {
            let first = search_server_places(query).into_iter().next().unwrap_or_default();
            let about = first["about"].as_str().unwrap_or_default();
            assert!(about.contains("Use this account"), "{query}: {first}");
        }
    }

    #[test]
    fn the_access_setting_names_the_choices_of_the_agent() {
        let about = |id: &str, levels: &[&str]| with_access_choices(summary(id), levels)["about"].as_str().unwrap().to_string();
        assert!(about("agent.access", &["workspace", "full"]).contains("Your choices are: Workspace only, Full access."));
        assert_eq!(about("agent.access", &["workspace", "ask", "full"]), summary("agent.access")["about"]);
        assert_eq!(about("agent.model", &["workspace", "full"]), summary("agent.model")["about"]);
    }
}
