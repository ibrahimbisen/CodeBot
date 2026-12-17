//! The summary Live Activity (`packages/team-client/src/live-activity-summary.ts`): the modes "Everything working" and
//! "One server" of the phone. The host sends its working agents, their running subagents and its server name.
use super::props::PhoneText;
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};

const LIST_URL: &str = "codebot://live-activity?list=1";
const SUMMARY_ROWS: usize = 3;
const NAME_LIMIT: usize = 40;
const SERVER_LIMIT: usize = 30;
const WORKING_TINT: &str = "#0A84FF";
const IDLE_TINT: &str = "#8E8E93";

/// A working agent of the host: its ID, name and running subagents.
pub struct SummaryAgent {
    pub id: String,
    pub name: String,
    pub subagents: i64,
}

/// `liveActivitySummaryAgents(snapshot)`: an agent with an active turn or running work that waits for no answer,
/// approval or browser step, or with running subagents (a subagent turn without a count is 1).
pub fn agents_of(snapshot: &Value) -> Vec<SummaryAgent> {
    let list = |key: &str| snapshot.get(key).and_then(Value::as_array).cloned().unwrap_or_default();
    let agent_id = |item: &Value| item["agentId"].as_str().map(str::to_string);
    let waiting: HashSet<String> =
        ["pendingApprovals", "pendingBrowserTakeovers", "pendingPrompts"].iter().flat_map(|key| list(key)).filter_map(|item| agent_id(&item)).collect();
    let subagents: HashMap<String, i64> =
        list("subagentTurns").iter().filter_map(|turn| Some((agent_id(turn)?, turn["running"].as_i64().unwrap_or(1)))).collect();
    let turns: HashSet<String> = list("activeTurns")
        .iter()
        .filter_map(agent_id)
        .chain(list("work").iter().filter(|work| work["status"] != "failed").filter_map(agent_id))
        .collect();
    list("agents")
        .iter()
        .filter_map(|agent| {
            let id = agent["id"].as_str()?.to_string();
            let count = subagents.get(&id).copied().unwrap_or(0);
            let works = (turns.contains(&id) && !waiting.contains(&id)) || count > 0;
            works.then(|| SummaryAgent { name: agent["name"].as_str().unwrap_or_default().to_string(), id, subagents: count })
        })
        .collect()
}

/// `liveActivitySummaryProps([{ name, agents }], { scope: "server", idle: "idle" })`.
pub fn props_of(server_name: &str, agents: &[SummaryAgent]) -> Value {
    let t = PhoneText;
    let label = limit(server_name, SERVER_LIMIT);
    let base = |label: String, symbol: &str, tint: &str, title: String, detail: String, compact: String, compact_tint: &str, rows: Vec<Value>| {
        json!({
            "mode": "working",
            "label": label,
            "symbol": symbol,
            "tint": tint,
            "title": title,
            "detail": detail,
            "compact": compact,
            "compactTint": compact_tint,
            "footer": "",
            "detailLines": 2,
            "detailMarkdown": false,
            "rows": rows,
            "avatar": "",
            "tapUrl": LIST_URL,
            "buttons": [],
            "agents": [],
            "agentCount": 0,
            "listUrl": LIST_URL,
            "moreLabel": "",
            "appName": t.t("mobile.liveActivity.appName", &[]),
            "staleLabel": t.t("mobile.liveActivity.stale.label", &[]),
            "staleDetail": t.t("mobile.liveActivity.stale.detail", &[]),
        })
    };
    if agents.is_empty() {
        let label = if label.is_empty() { t.t("mobile.liveActivity.summary.label", &[]) } else { label };
        return base(
            label,
            "checkmark.circle.fill",
            IDLE_TINT,
            t.t("mobile.liveActivity.summary.idle", &[]),
            t.t("mobile.liveActivity.summary.idleDetail", &[]),
            "0".into(),
            IDLE_TINT,
            Vec::new(),
        );
    }
    let count = agents.len();
    let subagent_count: i64 = agents.iter().map(|agent| agent.subagents).sum();
    let subagents = |count: i64| t.t("mobile.liveActivity.summary.subagents", &[("count", count.to_string())]);
    let mut details = Vec::new();
    if let [only] = agents {
        details.push(format!("{} · {}", limit(&only.name, NAME_LIMIT), limit(server_name, SERVER_LIMIT)));
    }
    if subagent_count > 0 {
        details.push(subagents(subagent_count));
    }
    let rows: Vec<Value> = agents
        .iter()
        .take(SUMMARY_ROWS)
        .map(|agent| {
            let parts: Vec<String> = [limit(server_name, SERVER_LIMIT), if agent.subagents > 0 { subagents(agent.subagents) } else { String::new() }]
                .into_iter()
                .filter(|part| !part.is_empty())
                .collect();
            json!({ "name": limit(&agent.name, NAME_LIMIT), "text": parts.join(" · ") })
        })
        .collect();
    base(
        label,
        "sparkles",
        WORKING_TINT,
        t.t("mobile.liveActivity.summary.agents", &[("count", count.to_string())]),
        details.join(" · "),
        count.to_string(),
        "#FFFFFF",
        rows,
    )
}

fn limit(value: &str, length: usize) -> String {
    let text = value.split_whitespace().collect::<Vec<_>>().join(" ");
    let characters: Vec<char> = text.chars().collect();
    if characters.len() > length { format!("{}…", characters[..length - 1].iter().collect::<String>()) } else { text }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_working_agents_and_subagents() {
        let snapshot = json!({
            "agents": [{ "id": "a", "name": "Ada" }, { "id": "b", "name": "Bo" }, { "id": "c", "name": "Cy" }],
            "activeTurns": [{ "agentId": "a" }, { "agentId": "b" }],
            "work": [],
            "pendingApprovals": [{ "agentId": "b" }],
            "pendingBrowserTakeovers": [],
            "pendingPrompts": [],
            "subagentTurns": [{ "agentId": "a", "running": 3 }, { "agentId": "c" }],
        });
        let agents = agents_of(&snapshot);
        let names: Vec<_> = agents.iter().map(|agent| (agent.name.as_str(), agent.subagents)).collect();
        assert_eq!(names, vec![("Ada", 3), ("Cy", 1)]);
        let props = props_of("Studio", &agents);
        assert_eq!(props["title"], "2 agents working");
        assert_eq!(props["detail"], "4 subagents");
        assert_eq!(props["compact"], "2");
        assert_eq!(props["rows"][0], json!({ "name": "Ada", "text": "Studio · 3 subagents" }));
    }

    #[test]
    fn one_agent_names_its_server_and_nothing_shows_all_idle() {
        let one = [SummaryAgent { id: "a".into(), name: "Ada".into(), subagents: 0 }];
        assert_eq!(props_of("Studio", &one)["detail"], "Ada · Studio");
        let idle = props_of("Studio", &[]);
        assert_eq!(idle["title"], "All idle");
        assert_eq!(idle["label"], "Studio");
        assert_eq!(idle["compact"], "0");
    }
}
