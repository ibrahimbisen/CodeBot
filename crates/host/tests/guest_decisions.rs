use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use codebot_host::guest_door::{guest_event_kind, open_route};
use serde_json::Value;

const METHODS: [&str; 5] = ["GET", "POST", "PUT", "PATCH", "DELETE"];
const HELP: &str = "Decide it in crates/host/tests/fixtures/guest-decisions.json: closed, or open with a check in guest_door.rs";

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn sources(folder: &Path, extension: &str, found: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(folder).unwrap() {
        let path = entry.unwrap().path();
        let name = path.file_name().unwrap().to_string_lossy().to_string();
        if path.is_dir() {
            if name != "node_modules" && name != "fixtures" {
                sources(&path, extension, found);
            }
        } else if name.ends_with(extension) && !name.ends_with(".test.ts") {
            found.push(path);
        }
    }
}

fn code(path: &Path) -> String {
    let source = std::fs::read_to_string(path).unwrap();
    source.split("#[cfg(test)]\nmod ").next().unwrap_or_default().to_string()
}

fn shape(raw: &str) -> Option<String> {
    let bare = raw.split('?').next()?.replace("${", "{");
    if !bare.starts_with("/v1/") || bare.ends_with('/') {
        return None;
    }
    let parts: Vec<&str> = bare.split('/').map(|part| if part.starts_with(':') || part.starts_with('{') { ":p" } else { part }).collect();
    let joined = parts.join("/");
    (!joined.contains("..") && joined.chars().all(|c| c.is_ascii_alphanumeric() || "/_:.-".contains(c))).then_some(joined)
}

fn routes() -> BTreeSet<String> {
    let mut files = Vec::new();
    for folder in ["crates/host/src", "crates/team/src"] {
        sources(&root().join(folder), ".rs", &mut files);
    }
    sources(&root().join("packages/contracts/src"), ".ts", &mut files);
    let mut found = BTreeSet::new();
    for file in files {
        let source = code(&file);
        for (start, _) in source.match_indices("/v1/") {
            let Some(quote) = source[..start].chars().next_back().filter(|c| "\"'`".contains(*c)) else { continue };
            let rest = &source[start..];
            let end = rest.find([quote, '\n']).unwrap_or(rest.len());
            found.extend(shape(&rest[..end]));
        }
    }
    found
}

fn events() -> BTreeSet<String> {
    let agent = code(&root().join("crates/team/src/agent_events.rs"));
    let start = agent.find("pub fn is_agent_event").expect("the agent events");
    let body = &agent[start..start + agent[start..].find("\n}\n").unwrap()];
    let mut found = BTreeSet::new();
    for line in body.lines().map(str::trim).filter(|line| line.starts_with('"') && (line.contains("=>") || line.ends_with('|'))) {
        let names = line.split("=>").next().unwrap();
        found.extend(names.split('"').skip(1).step_by(2).map(str::to_string));
    }
    for (file, marker) in [("crates/host/src/api_events.rs", "\"type\": \""), ("crates/team/src/events.rs", "with_type(\"")] {
        let source = code(&root().join(file));
        for (at, _) in source.match_indices(marker) {
            found.extend(source[at + marker.len()..].split('"').next().map(str::to_string));
        }
    }
    found
}

fn decisions(table: &str) -> BTreeMap<String, String> {
    let file = std::fs::read_to_string(root().join("crates/host/tests/fixtures/guest-decisions.json")).unwrap();
    let value: Value = serde_json::from_str(&file).unwrap();
    value[table].as_object().unwrap().iter().map(|(key, word)| (key.clone(), word.as_str().unwrap().to_string())).collect()
}

fn same(found: &BTreeSet<String>, decided: &BTreeMap<String, String>) {
    let missing: Vec<_> = found.iter().filter(|name| !decided.contains_key(*name)).collect();
    assert!(missing.is_empty(), "no decision for guests of a chat: {missing:#?}\n{HELP}");
    let stale: Vec<_> = decided.keys().filter(|name| !found.contains(*name)).collect();
    assert!(stale.is_empty(), "a decision without code: {stale:#?}");
    assert!(decided.values().all(|word| word == "open" || word == "closed"));
}

#[test]
fn each_route_has_a_decision_for_the_guests_of_a_chat() {
    let (found, decided) = (routes(), decisions("routes"));
    if std::env::var_os("PRINT_GUEST_INVENTORY").is_some() {
        let word = |open: bool| if open { "open" } else { "closed" };
        let routes: BTreeMap<_, _> = found.iter().map(|path| (path, word(METHODS.iter().any(|method| open_route(method, &path.replace(":p", "x")))))).collect();
        let events: BTreeMap<_, _> = events().into_iter().map(|kind| (kind.clone(), word(guest_event_kind(&kind)))).collect();
        println!("INVENTORY {}", serde_json::json!({ "routes": routes, "events": events }));
    }
    assert!(found.len() > 500, "{} routes", found.len());
    same(&found, &decided);
    for (path, word) in &decided {
        let open: Vec<_> = METHODS.iter().filter(|method| open_route(method, &path.replace(":p", "x"))).collect();
        assert_eq!(word == "open", !open.is_empty(), "{path} is decided {word}, the door opens {open:?}");
    }
    assert_eq!(decided.values().filter(|word| *word == "open").count(), 21, "a route for guests was opened or closed");
}

#[test]
fn each_event_has_a_decision_for_the_guests_of_a_chat() {
    let (found, decided) = (events(), decisions("events"));
    assert!(found.len() > 30, "{found:?}");
    same(&found, &decided);
    for (kind, word) in &decided {
        let own = ["presence", "team-identity"].contains(&kind.as_str());
        assert_eq!(word == "open", guest_event_kind(kind) || own, "{kind}");
    }
}
