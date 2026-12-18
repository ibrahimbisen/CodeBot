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

const COMPUTER_AGENTS: usize = 5;
const COMPUTER_SERVERS: usize = 3;
const AGENT_NAME_LIMIT: usize = 24;
const TASK_LIMIT: usize = 60;
const SERVER_NAME_LIMIT: usize = 24;
/// A failed dev server stays in the list for this long after its start.
const FAILED_SERVER_MS: u64 = 30 * 60 * 1000;

/// A working agent of the host: its ID, name and running subagents. The rest is for the computer list.
#[derive(Default)]
pub struct SummaryAgent {
    pub id: String,
    pub name: String,
    pub subagents: i64,
    pub avatar: String,
    pub task: String,
    /// Seconds since 1970. 0: unknown.
    pub started_at: u64,
}

/// A dev server of the host that the activity lists: `status` is `starting`, `running` or `failed`.
pub struct SummaryServer {
    pub name: String,
    pub status: String,
    pub port: u64,
    /// ms since 1970; for the order only.
    pub started: u64,
}

impl SummaryServer {
    fn rank(&self) -> u8 {
        match self.status.as_str() {
            "failed" => 0,
            "starting" => 1,
            _ => 2,
        }
    }
}

/// The dev servers that the activity shows (`dev_servers().list(None)`): starting and running ones, and a failed one
/// for 30 minutes. A server of a hidden agent is left out. Running servers come first.
pub fn servers_of(list: &[Value], hidden: &HashSet<String>, now_ms: u64) -> Vec<SummaryServer> {
    let mut servers: Vec<SummaryServer> = list
        .iter()
        .filter(|server| !server["agentId"].as_str().is_some_and(|id| hidden.contains(id)))
        .filter_map(|server| {
            let status = server["status"].as_str()?;
            let started = server["startedAt"].as_u64().unwrap_or(0);
            let shown = matches!(status, "starting" | "running") || (status == "failed" && now_ms.saturating_sub(started) < FAILED_SERVER_MS);
            shown.then(|| SummaryServer {
                name: limit(server["name"].as_str().unwrap_or_default(), SERVER_NAME_LIMIT),
                status: status.to_string(),
                port: server["ports"].get(0).and_then(Value::as_u64).unwrap_or(0),
                started,
            })
        })
        .collect();
    // Failed first, then starting, then running; the oldest first inside each state.
    servers.sort_by_key(|server| (server.rank(), server.started));
    servers
}

/// `LiveActivityComputer` of `packages/contracts/src/team-protocol/live-activity-push-v1.ts`: this host with its
/// working agents and dev servers, the lists capped and the counts complete. `Null` when there is nothing to show.
pub fn computer_of(id: &str, name: &str, agents: &[SummaryAgent], servers: &[SummaryServer]) -> Value {
    if agents.is_empty() && servers.is_empty() {
        return Value::Null;
    }
    json!({
        "id": id,
        "name": limit(name, SERVER_LIMIT),
        "agents": agents.iter().take(COMPUTER_AGENTS).map(|agent| json!({
            "id": agent.id,
            "name": limit(&agent.name, AGENT_NAME_LIMIT),
            "avatar": agent.avatar,
            "task": limit(&agent.task, TASK_LIMIT),
            "startedAt": agent.started_at,
            "subagents": agent.subagents,
        })).collect::<Vec<_>>(),
        "agentCount": agents.len(),
        "subagentCount": agents.iter().map(|agent| agent.subagents).sum::<i64>(),
        "servers": servers.iter().take(COMPUTER_SERVERS).map(|server| json!({
            "name": server.name,
            "status": server.status,
            "port": server.port,
        })).collect::<Vec<_>>(),
        "serverCount": servers.len(),
    })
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
            works.then(|| SummaryAgent { name: agent["name"].as_str().unwrap_or_default().to_string(), id, subagents: count, ..Default::default() })
        })
        .collect()
}

/// `liveActivitySummaryProps([{ name, agents }], { scope: "server", idle: "idle", computers, partial })`.
/// `computer` is [`computer_of`]; `None` is an older request without the computer list. `partial`: the phone shows
/// more computers than this host knows.
pub fn props_of(server_name: &str, agents: &[SummaryAgent], computer: Option<&Value>, partial: bool) -> Value {
    let t = PhoneText;
    let label = limit(server_name, SERVER_LIMIT);
    let base = |label: String, symbol: &str, tint: &str, title: String, detail: String, compact: String, compact_tint: &str, rows: Vec<Value>| {
        let mut props = json!({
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
        });
        if let Some(computer) = computer {
            props["computers"] = if computer.is_null() { json!([]) } else { json!([computer]) };
            if partial {
                props["computersPartial"] = json!(true);
            }
        }
        props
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
        let props = props_of("Studio", &agents, None, false);
        assert_eq!(props["title"], "2 agents working");
        assert_eq!(props["detail"], "4 subagents");
        assert_eq!(props["compact"], "2");
        assert_eq!(props["rows"][0], json!({ "name": "Ada", "text": "Studio · 3 subagents" }));
    }

    #[test]
    fn computer_lists_are_capped_and_counted() {
        let agents: Vec<SummaryAgent> =
            (0..6).map(|n| SummaryAgent { id: format!("a{n}"), name: format!("Agent {n}"), started_at: 100, ..Default::default() }).collect();
        let list: Vec<Value> = (0..7)
            .map(|n| json!({ "name": format!("web {n}"), "status": if n == 0 { "failed" } else { "running" }, "ports": [3000 + n], "startedAt": 1_000, "agentId": null }))
            .chain([json!({ "name": "old", "status": "stopped", "ports": [], "startedAt": 1_000 })])
            .collect();
        let servers = servers_of(&list, &HashSet::new(), 2_000);
        assert_eq!(servers.len(), 7);
        assert_eq!(servers.first().map(|server| server.status.as_str()), Some("failed"));
        let computer = computer_of("host", "MacBook Pro", &agents, &servers);
        assert_eq!(computer["agents"].as_array().map(Vec::len), Some(5));
        assert_eq!(computer["agentCount"], 6);
        assert_eq!(computer["subagentCount"], 0);
        assert_eq!(computer["servers"].as_array().map(Vec::len), Some(3));
        assert_eq!(computer["serverCount"], 7);
        assert_eq!(computer_of("host", "MacBook Pro", &[], &[]), Value::Null);
        let props = props_of("MacBook Pro", &agents, Some(&computer), true);
        assert_eq!(props["computers"][0]["name"], "MacBook Pro");
        assert_eq!(props["computersPartial"], true);
    }

    #[test]
    fn one_agent_names_its_server_and_nothing_shows_all_idle() {
        let one = [SummaryAgent { id: "a".into(), name: "Ada".into(), ..Default::default() }];
        assert_eq!(props_of("Studio", &one, None, false)["detail"], "Ada · Studio");
        let idle = props_of("Studio", &[], None, false);
        assert_eq!(idle["title"], "All idle");
        assert_eq!(idle["label"], "Studio");
        assert_eq!(idle["compact"], "0");
    }
}
