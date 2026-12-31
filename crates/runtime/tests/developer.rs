//! Replays `tests/fixtures/developer.json` (recorded by `tools/record-developer.ts` from the real `developerInstructions`
//! and `toolCatalogNames`). Most cases keep only the sha256 and length of the text; the first 16 keep the whole text.
use codebot_runtime::service::RuntimeService;
use serde_json::Value;
use sha2::{Digest, Sha256};

fn fixture(name: &str) -> Value {
    let path = format!("{}/tests/fixtures/{name}", env!("CARGO_MANIFEST_DIR"));
    serde_json::from_str(&std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{path}: {e}")))
        .expect("json")
}

#[test]
fn developer_instructions_match_ts() {
    let all = fixture("developer.json");
    let list = all["developer"].as_array().expect("cases");
    assert!(list.len() >= 300);
    let service = RuntimeService::new();
    let mut full = 0;
    for case in list {
        let got = service
            .call("runtime:text.developerInstructions", &case["args"])
            .expect("call");
        let text = got.as_str().expect("string");
        if let Some(want) = case["result"]["text"].as_str() {
            full += 1;
            assert_eq!(text, want, "args: {}", case["args"]);
        } else {
            let digest: String = Sha256::digest(text.as_bytes())
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect();
            assert_eq!(
                digest,
                case["result"]["sha256"].as_str().unwrap(),
                "length {} want {}\nargs: {}\n{text}",
                text.encode_utf16().count(),
                case["result"]["length"],
                case["args"]
            );
        }
    }
    assert!(full >= 10);
}

#[test]
fn tool_catalog_names_match_ts() {
    let all = fixture("developer.json");
    let list = all["toolCatalog"].as_array().expect("cases");
    assert!(list.len() >= 36);
    assert!(all["hiddenCount"].as_u64().unwrap() > 0);
    let service = RuntimeService::new();
    for case in list {
        let got = service
            .call("runtime:text.toolCatalogNames", &case["args"])
            .expect("call");
        assert_eq!(got, case["result"], "args: {}", case["args"]["provider"]);
    }
}

#[test]
fn user_instruction_lines_come_before_the_working_style_and_only_when_given() {
    let all = fixture("developer.json");
    let mut args = all["developer"][0]["args"].clone();
    let service = RuntimeService::new();
    let plain = service.call("runtime:text.developerInstructions", &args).expect("call");
    assert!(!plain.as_str().unwrap().contains("<user_instructions>"));
    args["env"]["userInstructionLines"] = serde_json::json!([
        "The user's personal instructions:",
        "<user_instructions>",
        "Reply like a friend texting me.",
        "</user_instructions>"
    ]);
    let text = service.call("runtime:text.developerInstructions", &args).expect("call");
    let text = text.as_str().unwrap();
    assert!(text.contains("<user_instructions>\nReply like a friend texting me.\n</user_instructions>"), "{text}");
}

fn named_tools(text: &str) -> Vec<&str> {
    text.split(|c: char| !(c.is_ascii_lowercase() || c == '_'))
        .map(|word| word.rsplit("__").next().unwrap_or(word))
        .filter(|word| word.contains('_'))
        .collect()
}

#[test]
fn the_instructions_name_only_the_tools_of_the_agent() {
    use codebot_runtime::tool_catalog::{Gate, builtin_tools, missing_tools};
    let all = fixture("developer.json");
    let service = RuntimeService::new();
    let mut gates = vec![Gate::default()];
    for on in ["routines", "channels", "marketplace", "chatApps"] {
        gates.push(Gate { features: [(on.to_string(), true)].into(), browser: true, ..Gate::default() });
    }
    let refused = ["send_feedback", "save_api_key", "organize_library", "set_backdrop", "list_tables", "dev_server_start", "dev_server_list",
        "dev_server_logs", "project_scripts", "create_webhook_routine", "set_commit_co_author", "revise_skill", "send_to_channel"];
    let on = ["routines", "channels", "marketplace", "chatApps"].map(|feature| (feature.to_string(), true));
    gates.push(Gate { features: on.into(), browser: true, hidden: refused.map(str::to_string).into(), ..Gate::default() });
    for mut gate in gates {
        if gate.features.get("routines") != Some(&true) {
            gate.hidden.insert("await_event".into());
        }
        let missing = missing_tools(&gate);
        assert!(!missing.is_empty() && missing.len() < builtin_tools().count());
        for case in all["developer"].as_array().unwrap() {
            let mut args = case["args"].clone();
            let before = service.call("runtime:text.developerInstructions", &args).expect("call");
            args["env"]["missingTools"] = serde_json::json!(missing);
            let text = service.call("runtime:text.developerInstructions", &args).expect("call");
            let text = text.as_str().unwrap();
            for tool in named_tools(text) {
                assert!(!missing.contains(&tool), "{tool} is not a tool of this agent\n{text}");
            }
            assert!(text.len() <= before.as_str().unwrap().len());
            assert_eq!(service.call("runtime:text.developerInstructions", &args).expect("call"), text);
        }
    }
}

#[test]
fn the_instructions_tell_an_agent_when_it_may_open_a_thread() {
    let all = fixture("developer.json");
    let mut args = all["developer"][0]["args"].clone();
    let service = RuntimeService::new();
    let mut instructions = |on_request: bool, working_style: Value| {
        args["options"]["threadsOnRequest"] = serde_json::json!(on_request);
        args["options"]["workingStyle"] = working_style;
        let text = service.call("runtime:text.developerInstructions", &args).expect("call");
        text.as_str().unwrap().to_string()
    };
    let rule = "Threads are for the user to open. Call codebot.start_task only when the user clearly asks";
    for style in [serde_json::json!([]), serde_json::json!(["<working_style>", "Hand work out.", "</working_style>"])] {
        assert_eq!(instructions(true, style.clone()).matches(rule).count(), 1);
        assert!(!instructions(false, style).contains(rule));
    }
    let style = serde_json::json!(["<working_style>"]);
    assert!(instructions(true, style.clone()).contains("In a background subagent when you have one, check"));
    assert!(instructions(false, style).contains("In a background subagent or task, check"));
}

#[test]
fn an_app_with_routines_off_does_not_send_its_agents_to_missing_tools() {
    let all = fixture("developer.json");
    let mut args = all["developer"][0]["args"].clone();
    args["agent"]["allowAutomation"] = serde_json::json!(true);
    let service = RuntimeService::new();
    let with = service.call("runtime:text.developerInstructions", &args).expect("call");
    assert!(with.as_str().unwrap().contains("create a routine with codebot.create_routine"));
    let mut gate = codebot_runtime::tool_catalog::Gate { browser: true, ..Default::default() };
    gate.hidden.insert("await_event".into());
    args["env"]["missingTools"] = serde_json::json!(codebot_runtime::tool_catalog::missing_tools(&gate));
    let without = service.call("runtime:text.developerInstructions", &args).expect("call");
    let without = without.as_str().unwrap();
    assert!(without.contains("turn on Routines in Settings > Advanced features"));
    assert!(without.contains("never with provider scheduling"));
    for tool in ["codebot.create_routine", "codebot.await_event", "create_webhook_routine", "update_routine"] {
        assert!(!without.contains(tool), "{tool}");
    }
}
