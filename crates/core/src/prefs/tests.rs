//! Replays `tests/fixtures/prefs.json`: the results, errors, agent service calls, events, revealed paths and files of
//! the TypeScript handlers (recorded by `src/main/rust-bridge/prefs-parity.test.ts`), step by step, on the Rust side.
use std::path::Path;
use std::sync::{Arc, Mutex};

use codebot_app_services::{AppServices, ServiceError};
use codebot_workspace::desktop::RecordingDesktop;
use serde_json::{Map, Value, json};

use super::Prefs;
use super::agents::memory::{MemoryAgents, MemoryServers, MemorySkills};
use crate::app_prefs::AppPreferences;

const FIXTURE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/prefs.json");

fn snapshot(root: &Path) -> Value {
    fn walk(folder: &Path, prefix: &str, files: &mut Map<String, Value>) {
        let mut names: Vec<String> = std::fs::read_dir(folder)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        for name in names.into_iter().filter(|name| !name.starts_with("codebot.db")) {
            let path = folder.join(&name);
            let relative = if prefix.is_empty() { name.clone() } else { format!("{prefix}/{name}") };
            let metadata = std::fs::metadata(&path).unwrap();
            if metadata.is_dir() {
                walk(&path, &relative, files);
            } else {
                let text = String::from_utf8_lossy(&std::fs::read(&path).unwrap()).into_owned();
                files.insert(relative, json!({ "text": text, "mode": mode(&metadata) }));
            }
        }
    }
    let mut files = Map::new();
    walk(root, "", &mut files);
    Value::Object(files)
}

#[cfg(unix)]
fn mode(metadata: &std::fs::Metadata) -> u32 {
    use std::os::unix::fs::PermissionsExt;
    metadata.permissions().mode() & 0o777
}

#[cfg(not(unix))]
fn mode(_metadata: &std::fs::Metadata) -> u32 {
    0
}

#[cfg(unix)]
fn set_mode(path: &Path, mode: u32) {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
}

#[cfg(not(unix))]
fn set_mode(_path: &Path, _mode: u32) {}

fn write(path: &Path, text: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

/// The random ids of the stores (32 hex digits) as `<id1>`, `<id2>`... in the order they first appear (as the
/// recorder does).
fn placeholders(value: Value, ids: &mut Vec<String>) -> Value {
    let text = serde_json::to_string(&value).unwrap();
    let pattern = regex::Regex::new(r"\b[0-9a-f]{32}\b").unwrap();
    let text = pattern.replace_all(&text, |found: &regex::Captures| {
        let id = found[0].to_owned();
        let index = ids.iter().position(|known| *known == id).unwrap_or_else(|| {
            ids.push(id);
            ids.len() - 1
        });
        format!("<id{}>", index + 1)
    });
    serde_json::from_str(&text).unwrap()
}

/// The params of a step with its `<idN>` placeholders as the ids they stand for.
fn with_ids(value: &Value, ids: &[String]) -> Value {
    let text = serde_json::to_string(value).unwrap();
    let pattern = regex::Regex::new(r"<id(\d+)>").unwrap();
    let text = pattern.replace_all(&text, |found: &regex::Captures| {
        let index: usize = found[1].parse().unwrap();
        ids.get(index - 1).cloned().unwrap_or_else(|| found[0].to_owned())
    });
    serde_json::from_str(&text).unwrap()
}

/// `value` with the case folder written as `<root>` (as the recorder does).
fn rooted(value: Value, root: &Path) -> Value {
    let root = serde_json::to_string(&root.to_string_lossy()).unwrap();
    let root = &root[1..root.len() - 1];
    serde_json::from_str(&serde_json::to_string(&value).unwrap().replace(root, "<root>")).unwrap()
}

fn replay(name: &str, case: &Value) -> Vec<String> {
    let folder = tempfile::tempdir().unwrap();
    let root = folder.path().canonicalize().unwrap();
    let data = root.join("data");
    std::fs::create_dir(&data).unwrap();
    for (file, text) in case["files"].as_object().unwrap() {
        write(&data.join(file), text.as_str().unwrap());
    }
    for (workspace, files) in case["workspaces"].as_object().unwrap() {
        std::fs::create_dir_all(root.join(workspace)).unwrap();
        for (file, text) in files.as_object().unwrap() {
            write(&root.join(workspace).join(file), text.as_str().unwrap());
        }
    }
    let agents: Vec<Value> = case["agents"]
        .as_array()
        .unwrap()
        .iter()
        .map(|agent| {
            let mut agent = agent.clone();
            if let Some(workspace) = agent["workspacePath"].as_str() {
                agent["workspacePath"] = json!(root.join(workspace).to_string_lossy());
            }
            agent
        })
        .collect();
    let service = MemoryAgents::with(agents);
    let services = AppServices::not_ready();
    services.install_agents(service.clone());
    services.install_skills(Arc::new(MemorySkills { calls: Arc::clone(&service.calls) }));
    if !case["remote"].is_null() {
        services.install_servers(Arc::new(MemoryServers { remote: case["remote"].clone(), calls: Arc::clone(&service.calls) }));
    }
    let desktop = Arc::new(RecordingDesktop::default());
    let prefs = Prefs::with_desktop(&data, Arc::new(AppPreferences::new(data.clone())), services, desktop.clone());
    let mut ids = Vec::new();
    let mut differences = Vec::new();
    for (index, step) in case["steps"].as_array().unwrap().iter().enumerate() {
        let channel = step["channel"].as_str().unwrap();
        let at = format!("{name}, step {index} ({channel} {})", step["params"]);
        for (file, text) in step.get("write").and_then(Value::as_object).into_iter().flatten() {
            let path = root.join(file);
            match text.as_str() {
                Some(text) => write(&path, text),
                None if path.is_dir() => std::fs::remove_dir_all(&path).unwrap(),
                None => drop(std::fs::remove_file(&path)),
            }
        }
        for (file, mode) in step.get("mode").and_then(Value::as_object).into_iter().flatten() {
            set_mode(&root.join(file), mode.as_u64().unwrap() as u32);
        }
        *service.refuse.lock().unwrap() = step
            .get("refuse")
            .map(|refuse| {
                let message = refuse["message"].as_str().unwrap();
                let error = match refuse["reference"].as_str() {
                    Some(reference) => ServiceError::with_reference(message, reference),
                    None => ServiceError::new(message),
                };
                vec![(refuse["agentId"].as_str().unwrap().to_owned(), error)]
            })
            .unwrap_or_default();
        service.calls.lock().unwrap().clear();
        desktop.revealed.lock().unwrap().clear();
        let events = Mutex::new(Vec::new());
        let emit = |event: &'static str, payload: Value| events.lock().unwrap().push(json!([event, payload]));
        let params = step.get("params").map_or(Value::Null, |params| with_ids(params, &ids));
        // `browser:source` is no channel: what the browser reads for an agent's tab session (`BrowserHost` options).
        let answer = if channel == "browser:source" {
            let (agent, profile) = (params["agentId"].as_str().unwrap(), params["profileId"].as_str().unwrap());
            (|| {
                Ok(json!({
                    "profile": prefs.agent_browser_profile_of(agent)?,
                    "exists": prefs.browser_profile_exists(profile)?,
                    "proxy": prefs.browser_profile_proxy(profile)?,
                }))
            })()
        } else {
            prefs.answer(channel, &params, &emit).unwrap_or_else(|| panic!("{at}: no answer"))
        };
        let outcome = match answer {
            Ok(value) => json!({ "ok": value }),
            Err(failure) => json!({ "error": failure.message, "reference": failure.reference }),
        };
        let revealed: Vec<Value> =
            desktop.revealed.lock().unwrap().iter().map(|path| json!(path.to_string_lossy())).collect();
        let seen = rooted(
            json!({
                "outcome": outcome,
                "calls": service.calls(),
                "events": events.into_inner().unwrap(),
                "revealed": revealed,
                "files": snapshot(&root),
            }),
            &root,
        );
        let seen = placeholders(seen, &mut ids);
        let expected_outcome = match step.get("error") {
            Some(error) => json!({ "error": error, "reference": step["reference"] }),
            None => json!({ "ok": step["ok"] }),
        };
        for (part, wanted) in [
            ("outcome", &expected_outcome),
            ("calls", &step["calls"]),
            ("events", &step["events"]),
            ("revealed", &step["revealed"]),
            ("files", &step["files"]),
        ] {
            if &seen[part] != wanted {
                differences.push(format!("{at}: {part}\n  rust:       {}\n  typescript: {wanted}", seen[part]));
            }
        }
    }
    differences
}

#[cfg_attr(windows, ignore = "the recording has POSIX paths")]
#[test]
fn the_channels_do_what_the_typescript_handlers_do() {
    let text = std::fs::read_to_string(FIXTURE).expect("the fixture (RECORD_PREFS=1 vitest prefs-parity.test.ts)");
    let fixture: Value = serde_json::from_str(&text).unwrap();
    let cases = fixture.as_object().unwrap();
    assert!(cases.len() >= 21, "the fixture has its cases");
    let differences: Vec<String> = cases.iter().flat_map(|(name, case)| replay(name, case)).collect();
    assert!(differences.is_empty(), "{} differences:\n{}", differences.len(), differences.join("\n"));
}

/// The Team API side of the remote branches: every request that the recorded TypeScript handlers send for a joined
/// server (and so the Rust side, which the replay checks against it) is one that the host's route codec
/// (`codebot_team::wire`) accepts, and every answer of a current host in the cases is one that the codec lets out.
#[test]
fn remote_requests_and_answers_pass_the_team_api_route_codecs() {
    let fixture: Value = serde_json::from_str(&std::fs::read_to_string(FIXTURE).unwrap()).unwrap();
    let mut paths = std::collections::BTreeSet::new();
    for (name, case) in fixture.as_object().unwrap() {
        for step in case["steps"].as_array().unwrap() {
            for call in step["calls"].as_array().unwrap() {
                let Some(request) = call.get("request") else { continue };
                let path = request[1].as_str().unwrap();
                // The store ids are `<idN>` in the fixture: any 32 hex digits stand for them here.
                let init = with_ids(&request[2], &(1..=9).map(|n| format!("{n:032x}")).collect::<Vec<_>>());
                assert_eq!(init["method"], "POST", "{name}: {path}");
                let codec = codebot_team::wire::route_codec(path).unwrap_or_else(|| panic!("{path} is a Team API route"));
                codec.decode_request(&init["body"]).unwrap_or_else(|error| panic!("{name}: {path} {init}: {error:?}"));
                paths.insert(path.to_owned());
            }
        }
    }
    assert_eq!(paths.len(), 49, "every route of the remote branches is called: {paths:?}");
    let refused: Vec<String> = fixture["joined servers"]["remote"]["answers"]
        .as_object()
        .unwrap()
        .iter()
        .filter_map(|(path, answer)| {
            let answer = with_ids(answer, &(1..=9).map(|n| format!("{n:032x}")).collect::<Vec<_>>());
            let error = codebot_team::wire::route_codec(path).unwrap().decode_response(200, &answer).err()?;
            Some(format!("{path} {answer}: {error:?}"))
        })
        .collect();
    assert!(refused.is_empty(), "answers that no host sends:\n{}", refused.join("\n"));
}

/// The shell lets a call for another server reach the core for exactly the channels with a remote branch.
#[test]
fn the_groups_route_other_servers_for_their_remote_branches() {
    use super::remote::{AGENT_ADMIN, AGENT_INSTRUCTIONS, REPLIES};
    use crate::channels::{agent_admin, agent_instructions, replies, routes_remote};
    for (group, remote) in
        [(agent_admin::GROUP, AGENT_ADMIN), (agent_instructions::GROUP, AGENT_INSTRUCTIONS), (replies::GROUP, REPLIES)]
    {
        assert_eq!(group.remote, remote, "{}", group.name);
        for channel in remote {
            assert!(group.requests.contains(channel), "{channel} is a request of {}", group.name);
            assert!(routes_remote(channel), "{channel}");
        }
    }
    assert_eq!(AGENT_ADMIN.len() + AGENT_INSTRUCTIONS.len() + REPLIES.len(), 50);
    // `reveal` opens a folder on this computer (`payloadHandler`): no remote branch.
    assert!(!routes_remote("agent:instructions:reveal"));
    let folder = tempfile::tempdir().unwrap();
    let services = AppServices::not_ready();
    let prefs = Prefs::with_desktop(
        folder.path(),
        Arc::new(AppPreferences::new(folder.path().to_path_buf())),
        services,
        Arc::new(RecordingDesktop::default()),
    );
    let call = |channel: &str, params: Value| prefs.answer(channel, &params, &|_, _| {}).unwrap();
    // No server client installed: no capability, the refusal texts.
    let refused = call("agent:admin:preview-template", json!({ "serverId": "team", "payload": "a1" })).unwrap_err();
    assert_eq!(refused.message, super::texts::AGENT_PUBLISH_UNSUPPORTED);
    let unsupported = call("agent:admin:get-plan-card", json!({ "serverId": "team", "payload": "a1" })).unwrap_err();
    assert_eq!(unsupported.message, super::texts::AGENT_SETTINGS_UNSUPPORTED);
}

#[test]
fn agents_open_threads_only_when_the_user_asks_until_the_user_changes_it() {
    let folder = tempfile::tempdir().unwrap();
    let open = || {
        Prefs::with_desktop(
            folder.path(),
            Arc::new(AppPreferences::new(folder.path().to_path_buf())),
            AppServices::not_ready(),
            Arc::new(RecordingDesktop::default()),
        )
    };
    let call = |prefs: &Prefs, channel: &str, params: Value| prefs.answer(channel, &params, &|_, _| {}).unwrap();
    let get = |prefs: &Prefs| call(prefs, "replies:get-thread-opening", json!({ "serverId": "local" })).unwrap();
    let set = |prefs: &Prefs, payload: Value| {
        call(prefs, "replies:set-thread-opening", json!({ "serverId": "local", "payload": payload }))
    };
    let prefs = open();
    assert_eq!(get(&prefs), json!({ "opening": "when-asked" }));
    assert!(prefs.threads_on_request());
    assert_eq!(set(&prefs, json!({ "opening": "when-helpful" })).unwrap(), json!({ "opening": "when-helpful" }));
    assert!(!prefs.threads_on_request());
    for wrong in [json!({ "opening": "always" }), json!({}), json!(null)] {
        assert_eq!(set(&prefs, wrong).unwrap_err().message, super::texts::THREAD_OPENING_INVALID);
    }
    let restarted = open();
    assert_eq!(get(&restarted), json!({ "opening": "when-helpful" }));
    assert!(!restarted.threads_on_request());
    write(&folder.path().join("codebot-agent-thread-opening-v1.json"), r#"{"version":1,"opening":"always"}"#);
    let damaged = open();
    assert_eq!(get(&damaged), json!({ "opening": "when-asked" }));
    assert!(damaged.threads_on_request());
}

#[test]
fn concurrent_writes_leave_one_whole_file() {
    let folder = tempfile::tempdir().unwrap();
    let data = folder.path().to_path_buf();
    let services = AppServices::not_ready();
    services.install_agents(MemoryAgents::with(vec![json!({ "id": "a1" })]));
    let prefs = Arc::new(Prefs::with_desktop(
        &data,
        Arc::new(AppPreferences::new(data.clone())),
        services,
        Arc::new(RecordingDesktop::default()),
    ));
    let threads: Vec<_> = (0..16)
        .map(|index| {
            let prefs = Arc::clone(&prefs);
            std::thread::spawn(move || {
                let scoped = |payload: Value| json!({ "serverId": "local", "payload": payload });
                let none = |_: &'static str, _: Value| {};
                let rule = format!("rule {index}");
                prefs.answer("replies:set-rule", &scoped(json!({ "rule": rule })), &none).unwrap().unwrap();
                let defaults = scoped(json!({ "allowNewChat": index % 2 == 0 }));
                prefs.answer("agent:admin:update-agent-defaults", &defaults, &none).unwrap().unwrap();
                let grant = scoped(json!({ "agentId": "a1", "autoApprove": index % 2 == 0 }));
                prefs.answer("agent:admin:update-settings", &grant, &none).unwrap().unwrap();
            })
        })
        .collect();
    for thread in threads {
        thread.join().unwrap();
    }
    let names: Vec<String> = std::fs::read_dir(&data)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert!(names.iter().all(|name| !name.ends_with(".tmp")), "no temporary file is left: {names:?}");
    let rule: Value = serde_json::from_str(&std::fs::read_to_string(prefs.reply_rule_path()).unwrap()).unwrap();
    let kept = prefs.answer("replies:get-rule", &json!({ "serverId": "local" }), &|_, _| {}).unwrap().unwrap();
    assert_eq!(rule["rule"], kept["rule"], "the file holds the rule the store keeps");
    let defaults: Value =
        serde_json::from_str(&std::fs::read_to_string(data.join(crate::app_prefs::AGENT_DEFAULTS_FILE)).unwrap())
            .unwrap();
    assert_eq!(defaults["version"], 1);
    let approvals: Value =
        serde_json::from_str(&std::fs::read_to_string(data.join(super::approval::FILE)).unwrap()).unwrap();
    assert_eq!(approvals["version"], 3);
}
