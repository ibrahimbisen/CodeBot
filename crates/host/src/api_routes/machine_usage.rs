use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::Arc;

use codebot_team::error::HttpError;
use serde_json::{Map, Value, json};

use super::agent_view::AgentView;
use super::{RouteAnswer, RouteRequest};
use crate::ports::BoxFuture;
use crate::texts::text;

pub const CAPABILITY: &str = "machine-usage-v1";
pub const ROUTE: &str = "/v1/host/machine/usage";
pub const WHOLE: u64 = 10_000;
const SHOWN_PROGRAMS: usize = 3;
const SMALLEST_PROGRAM: u64 = 100;
const NAME_LIMIT: usize = 256;
const LOOK_FIELDS: [&str; 3] = ["avatarSeed", "avatarHue", "avatarColor"];

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum UsedBy {
    Agent(String),
    Shared(BTreeSet<String>),
    App,
    Rest,
    Free,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Division {
    pub parts: BTreeMap<UsedBy, f64>,
    pub programs: BTreeMap<String, f64>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct ComputerUse {
    pub cpu: Option<Division>,
    pub memory: Option<Division>,
    pub memory_total_bytes: Option<u64>,
}

pub trait TeamMachineUsage: Send + Sync {
    fn usage(&self) -> BoxFuture<'_, Option<Arc<ComputerUse>>>;
}

pub struct Viewer<'a> {
    pub admin: bool,
    pub agents: Vec<&'a Value>,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
enum Shown {
    Agent(String),
    Shared(BTreeSet<String>),
    OtherAgents,
    App,
    Rest,
    Free,
}

impl Shown {
    fn kind(&self) -> &'static str {
        match self {
            Shown::Agent(_) => "agent",
            Shown::Shared(_) => "shared",
            Shown::OtherAgents => "other-agents",
            Shown::App => "app",
            Shown::Rest => "rest",
            Shown::Free => "free",
        }
    }
}

fn whole_shares<K: Ord>(parts: BTreeMap<K, f64>) -> Vec<(K, u64)> {
    let total: f64 = parts.values().filter(|share| share.is_finite()).sum();
    if total <= 0.0 {
        return Vec::new();
    }
    let mut shares: Vec<(K, u64, f64)> = parts
        .into_iter()
        .map(|(part, share)| {
            let exact = (if share.is_finite() { share.max(0.0) } else { 0.0 }) / total * WHOLE as f64;
            (part, exact.floor() as u64, exact.fract())
        })
        .collect();
    shares.sort_by(|a, b| b.2.total_cmp(&a.2));
    let missing = WHOLE.saturating_sub(shares.iter().map(|(_, share, _)| share).sum());
    for (_, share, _) in shares.iter_mut().take(usize::try_from(missing).unwrap_or(0)) {
        *share += 1;
    }
    shares.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    shares.into_iter().filter(|(_, share, _)| *share > 0).map(|(part, share, _)| (part, share)).collect()
}

fn short(name: &str) -> String {
    name.chars().take(NAME_LIMIT / 2).collect()
}

fn agent_json(id: &str, agent: &Value) -> Value {
    let mut shown = Map::from_iter([
        ("id".to_owned(), json!(id)),
        ("name".to_owned(), json!(short(agent["name"].as_str().unwrap_or_default()))),
    ]);
    for field in LOOK_FIELDS {
        if let Some(value) = agent.get(field).filter(|value| !value.is_null()) {
            shown.insert(field.to_owned(), value.clone());
        }
    }
    Value::Object(shown)
}

fn division_for(division: &Division, viewer: &Viewer<'_>, agents: &HashMap<&str, &Value>) -> Value {
    let mut parts: BTreeMap<Shown, f64> = BTreeMap::new();
    for (part, share) in &division.parts {
        let shown = match part {
            UsedBy::Agent(id) if agents.contains_key(id.as_str()) => Shown::Agent(id.clone()),
            UsedBy::Shared(ids) if !ids.is_empty() && ids.iter().all(|id| agents.contains_key(id.as_str())) => {
                Shown::Shared(ids.clone())
            }
            UsedBy::Agent(_) | UsedBy::Shared(_) => Shown::OtherAgents,
            UsedBy::App => Shown::App,
            UsedBy::Rest => Shown::Rest,
            UsedBy::Free => Shown::Free,
        };
        *parts.entry(shown).or_default() += share;
    }
    let parts: Vec<Value> = whole_shares(parts)
        .into_iter()
        .map(|(part, share)| {
            let ids: Vec<&String> = match &part {
                Shown::Agent(id) => vec![id],
                Shown::Shared(ids) => ids.iter().collect(),
                _ => Vec::new(),
            };
            let named: Vec<Value> =
                ids.into_iter().filter_map(|id| Some(agent_json(id, agents.get(id.as_str())?))).collect();
            json!({ "kind": part.kind(), "share": share, "agents": named })
        })
        .collect();
    let mut answer = json!({ "parts": parts });
    if viewer.admin {
        let mut programs: Vec<(&String, u64)> = division
            .programs
            .iter()
            .map(|(name, share)| (name, (share.clamp(0.0, 1.0) * WHOLE as f64).round() as u64))
            .filter(|(name, share)| *share >= SMALLEST_PROGRAM && !name.is_empty())
            .collect();
        programs.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(b.0)));
        let programs: Vec<Value> = programs
            .into_iter()
            .take(SHOWN_PROGRAMS)
            .map(|(name, share)| json!({ "name": short(name), "share": share }))
            .collect();
        answer["programs"] = Value::Array(programs);
    }
    answer
}

pub fn usage_for(usage: &ComputerUse, viewer: &Viewer<'_>) -> Value {
    let agents: HashMap<&str, &Value> =
        viewer.agents.iter().filter_map(|agent| Some((agent["id"].as_str()?, *agent))).collect();
    let division = |division: &Option<Division>| match division {
        Some(division) => division_for(division, viewer, &agents),
        None => Value::Null,
    };
    json!({
        "cpu": division(&usage.cpu),
        "memory": division(&usage.memory),
        "memoryTotalBytes": usage.memory_total_bytes,
    })
}

pub async fn route_machine_usage(
    request: &RouteRequest<'_>,
    port: Option<&Arc<dyn TeamMachineUsage>>,
    view: &AgentView,
) -> Result<Option<RouteAnswer>, HttpError> {
    if request.method != "POST" || request.path != ROUTE {
        return Ok(None);
    }
    let unsupported = || HttpError::new(400, text("error.team.machineResourcesUnsupported"));
    let port = port.filter(|_| request.has(CAPABILITY)).ok_or_else(unsupported)?;
    let shown = |agent: &&Value| {
        let id = agent["id"].as_str().unwrap_or_default();
        !view.hidden.contains(id) && (view.admin || view.level(id) != "none")
    };
    let viewer = Viewer { admin: view.admin, agents: view.agents.iter().filter(shown).collect() };
    let usage = port.usage().await.ok_or_else(unsupported)?;
    Ok(Some(RouteAnswer::Json(200, usage_for(&usage, &viewer))))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn agents() -> Vec<Value> {
        ["a", "b", "c"]
            .iter()
            .map(|id| json!({ "id": id, "name": format!("Agent {id}"), "avatarSeed": "s:1", "avatarHue": 30, "avatarColor": null, "preview": "secret" }))
            .collect()
    }

    fn shared(ids: &[&str]) -> UsedBy {
        UsedBy::Shared(ids.iter().map(ToString::to_string).collect())
    }

    fn usage() -> ComputerUse {
        let parts = BTreeMap::from([
            (UsedBy::Agent("a".into()), 0.5),
            (UsedBy::Agent("b".into()), 0.05),
            (UsedBy::Agent("gone".into()), 0.01),
            (shared(&["a", "c"]), 0.04),
            (UsedBy::App, 0.1),
            (UsedBy::Rest, 0.2),
            (UsedBy::Free, 0.1),
        ]);
        let programs = BTreeMap::from([
            ("Xcode".to_string(), 0.1),
            ("Safari".to_string(), 0.05),
            ("Mail".to_string(), 0.02),
            ("Notes".to_string(), 0.015),
            ("tiny".to_string(), 0.001),
        ]);
        ComputerUse { cpu: Some(Division { parts, programs }), memory: None, memory_total_bytes: Some(16) }
    }

    fn rows(answer: &Value) -> Vec<(String, u64, Vec<String>)> {
        let ids = |part: &Value| {
            part["agents"].as_array().unwrap().iter().map(|agent| agent["id"].as_str().unwrap().to_string()).collect()
        };
        answer["cpu"]["parts"]
            .as_array()
            .unwrap()
            .iter()
            .map(|part| (part["kind"].as_str().unwrap().to_string(), part["share"].as_u64().unwrap(), ids(part)))
            .collect()
    }

    fn row(kind: &str, share: u64, agents: &[&str]) -> (String, u64, Vec<String>) {
        (kind.into(), share, agents.iter().map(ToString::to_string).collect())
    }

    #[test]
    fn an_admin_sees_each_agent_and_the_largest_programs() {
        let all = agents();
        let answer = usage_for(&usage(), &Viewer { admin: true, agents: all.iter().collect() });
        assert_eq!(
            rows(&answer),
            [
                row("agent", 5_000, &["a"]),
                row("rest", 2_000, &[]),
                row("app", 1_000, &[]),
                row("free", 1_000, &[]),
                row("agent", 500, &["b"]),
                row("shared", 400, &["a", "c"]),
                row("other-agents", 100, &[]),
            ]
        );
        assert_eq!(
            answer["cpu"]["programs"],
            json!([{ "name": "Xcode", "share": 1_000 }, { "name": "Safari", "share": 500 }, { "name": "Mail", "share": 200 }])
        );
        assert_eq!(
            answer["cpu"]["parts"][0]["agents"][0],
            json!({ "id": "a", "name": "Agent a", "avatarSeed": "s:1", "avatarHue": 30 })
        );
        assert_eq!((&answer["memory"], &answer["memoryTotalBytes"]), (&Value::Null, &json!(16)));
    }

    #[test]
    fn a_member_sees_only_open_agents_and_no_program() {
        let all = agents();
        let answer = usage_for(&usage(), &Viewer { admin: false, agents: vec![&all[0]] });
        assert_eq!(
            rows(&answer),
            [
                row("agent", 5_000, &["a"]),
                row("rest", 2_000, &[]),
                row("other-agents", 1_000, &[]),
                row("app", 1_000, &[]),
                row("free", 1_000, &[]),
            ]
        );
        let text = answer.to_string();
        for hidden in ["programs", "Xcode", "Agent b", "Agent c", "gone", "secret"] {
            assert!(!text.contains(hidden), "{hidden}");
        }
    }

    #[test]
    fn rounded_shares_always_make_the_whole() {
        for count in [1_u32, 3, 7, 30, 333] {
            let parts: BTreeMap<u32, f64> = (0..count).map(|part| (part, 1.0 / f64::from(count))).collect();
            assert_eq!(whole_shares(parts).iter().map(|(_, share)| share).sum::<u64>(), WHOLE, "{count}");
        }
        let odd = BTreeMap::from([(1, f64::NAN), (2, 0.4), (3, 0.6)]);
        assert_eq!(whole_shares(odd), [(3, 6_000), (2, 4_000)]);
        assert!(whole_shares(BTreeMap::<u32, f64>::new()).is_empty());
    }
}
