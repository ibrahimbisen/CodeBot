//! Replays `tests/fixtures/tool-catalog.json`: gating, visible tool sets (large outputs by sha256), discovery and the
//! deferred-call repair must equal the real TypeScript under many gate settings and providers.
use codebot_runtime::service::RuntimeService;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

fn call(name: &str, params: Value) -> Value {
    RuntimeService::new().call(&format!("runtime:toolCatalog.{name}"), &params).unwrap_or_else(|e| panic!("{name}: {e:?}"))
}

fn digest(v: &Value) -> Value {
    let text = serde_json::to_string(v).unwrap();
    let sha: String = Sha256::digest(text.as_bytes()).iter().map(|b| format!("{b:02x}")).collect();
    json!({ "len": text.encode_utf16().count(), "sha": sha })
}

const VELM_CHILD: &str = "TOOL_CATALOG_VELM_CHILD";

fn velm_is_on_or_run_again(test: &str) -> bool {
    if codebot_velm_tools::enabled() {
        return true;
    }
    assert!(std::env::var_os(VELM_CHILD).is_none(), "{test}: Velm is off also with CODEBOT_VELM=1");
    let status = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", test])
        .env("CODEBOT_VELM", "1")
        .env(VELM_CHILD, "1")
        .status()
        .unwrap();
    assert!(status.success(), "{test} with CODEBOT_VELM=1");
    false
}

fn fixture() -> Value {
    let path = format!("{}/tests/fixtures/tool-catalog.json", env!("CARGO_MANIFEST_DIR"));
    serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
}

#[cfg_attr(target_os = "linux", ignore = "Velm does not run on Linux and the recording has its tools")]
#[test]
fn gates_and_visible_sets_match_ts() {
    if !velm_is_on_or_run_again("gates_and_visible_sets_match_ts") {
        return;
    }
    let all = fixture();
    let namespaces = [json!([]), json!([{ "name": "codebot", "tools": [{ "type": "function", "name": "remember", "description": "d", "inputSchema": { "type": "object" } }, { "type": "function", "name": "tool_search", "description": "d", "inputSchema": {} }, { "type": "function", "name": "custom_tool", "description": "c", "inputSchema": {} }] }]),
        json!([{ "name": "codebot_browser", "description": "b", "tools": [{ "type": "function", "name": "open", "description": "d", "inputSchema": {} }] }, { "name": "other", "tools": [{ "type": "function", "name": "x", "description": "d", "inputSchema": {} }] }]),
        json!([{ "name": "codebot", "tools": [] }, { "name": "codebot_browser", "tools": [] }])];
    for (n, c) in all["gateCases"].as_array().unwrap().iter().enumerate() {
        let gate = &c["gate"];
        let names = ["list_routines", "channel_history", "nonexistent", "", "suggest_marketplace_app", "messaging_post"];
        for name in names {
            let hidden = c["hidden"].as_array().unwrap().iter().any(|h| h == name);
            assert_eq!(call("toolHidden", json!({ "gate": gate, "name": name })), json!(hidden), "gate {n} {name}");
        }
        for (provider, expected) in c["providers"].as_object().unwrap() {
            let at = format!("gate {n} {provider}");
            assert_eq!(call("toolCatalogNames", json!({ "gate": gate, "provider": provider })), expected["names"], "{at} names");
            let defs = call("visibleToolDefinitions", json!({ "gate": gate, "provider": provider }));
            assert_eq!(defs.as_array().unwrap().iter().map(|d| d["name"].clone()).collect::<Vec<_>>(), *expected["definitionNames"].as_array().unwrap(), "{at} definition names");
            assert_eq!(digest(&defs), expected["definitions"], "{at} definitions");
            assert_eq!(digest(&call("visibleDynamicTools", json!({ "gate": gate, "provider": provider }))), expected["dynamic"], "{at} dynamic");
            for (i, ns) in namespaces.iter().enumerate() {
                assert_eq!(digest(&call("withCatalogTools", json!({ "gate": gate, "provider": provider, "namespaces": ns }))), expected["withCatalog"][i], "{at} withCatalog {i}");
            }
        }
        for (i, ns) in namespaces.iter().enumerate() {
            assert_eq!(digest(&call("withChannelTools", json!({ "gate": gate, "namespaces": ns }))), c["withChannel"][i], "gate {n} withChannel {i}");
        }
    }
    let gate0 = &all["gateCases"][0]["gate"];
    for provider in ["claude", "kimi", "antigravity"] {
        assert_eq!(call("visibleDynamicTools", json!({ "gate": gate0, "provider": provider })), all["fullOutputs"][provider], "{provider} full");
    }
    for c in all["claudeBridged"].as_array().unwrap() {
        assert_eq!(call("claudeBridgedToolName", json!({ "name": c["name"], "input": c["input"] })), c["result"], "{c}");
    }
    assert_eq!(call("browserToolsPrimer", json!({})), all["primer"]);
    for c in all["mayName"].as_array().unwrap() {
        assert_eq!(call("mayNameMcpTool", json!({ "names": c["names"] })), c["result"], "{c}");
    }
}

#[test]
fn the_task_tools_follow_the_choice_for_opening_threads() {
    let texts = |on_request: bool| {
        let gate = json!({ "threadsOnRequest": on_request });
        let find = |tool: &str, arguments: Value| {
            let params = json!({ "namespace": "codebot", "tool": tool, "arguments": arguments });
            call("discoverTools", json!({ "gate": gate, "provider": "codex", "params": params }))["ok"].to_string()
        };
        [
            find("tool_describe", json!({ "names": ["codebot.start_task"] })),
            find("tool_describe", json!({ "names": ["codebot.message_task", "codebot.close_task"] })),
            find("tool_search", json!({ "query": "start_task" })),
            call("visibleDynamicTools", json!({ "gate": gate, "provider": "claude" })).to_string(),
        ]
    };
    let [describe, others, search, _] = texts(true);
    for text in [&describe, &others] {
        assert!(text.contains("Call codebot.start_task only when the user clearly asks"), "{text}");
        assert!(!text.contains("When a request has two or more independent parts"), "{text}");
    }
    assert!(describe.contains("Open a thread for the user, only when the user clearly asks"), "{describe}");
    assert!(search.contains("Open a thread for the user, only when the user clearly asks"), "{search}");
    for text in texts(true) {
        assert!(!text.contains("Start a task: a separate conversation of yours"), "{text}");
    }
    let [describe, others, ..] = texts(false);
    assert!(describe.contains("Start a task: a separate conversation of yours"), "{describe}");
    for text in [&describe, &others] {
        assert!(text.contains("When a request has two or more independent parts"), "{text}");
    }
}

#[cfg_attr(target_os = "linux", ignore = "Velm does not run on Linux and the recording has its tools")]
#[test]
fn discovery_matches_ts() {
    if !velm_is_on_or_run_again("discovery_matches_ts") {
        return;
    }
    let all = fixture();
    let mut ok = 0;
    for (n, d) in all["discover"].as_array().unwrap().iter().enumerate() {
        let at = format!("discover {n} {}", d["params"]);
        let got = call("discoverTools", json!({ "gate": d["gate"], "provider": d["provider"], "params": d["params"] }));
        match d["result"].get("error") {
            Some(e) => {
                assert_eq!(got["error"], *e, "{at}");
                assert_eq!(got["names"], d["result"]["names"], "{at} names");
            }
            None => {
                ok += 1;
                let value = &got["ok"];
                assert_eq!(digest(value)["sha"], d["result"]["ok"]["sha"], "{at}");
                if let Some(full) = d["result"]["ok"].get("value") {
                    assert_eq!(value, full, "{at}");
                }
                assert_eq!(call("givesBrowserSchemas", json!({ "result": value })), d["result"]["schemas"], "{at} schemas");
            }
        }
        assert_eq!(call("namesInSearch", json!({ "params": d["params"], "names": ["remember", "history read", "web", "snapshot", "workflow"] })), d["inSearch"], "{at} inSearch");
    }
    assert!(ok > 50, "{ok}");
}

#[test]
fn deferred_calls_match_ts() {
    let all = fixture();
    let (mut resolved, mut errors) = (0, 0);
    for (n, d) in all["deferred"].as_array().unwrap().iter().enumerate() {
        let at = format!("deferred {n} {}", d["params"]);
        let base = json!({ "gate": d["gate"], "provider": d["provider"], "params": d["params"] });
        let mut with_note = base.clone();
        with_note["note"] = d["note"].clone();
        assert_eq!(call("deferredCallArgumentsError", with_note), d["argumentsError"], "{at} argumentsError");
        let got = call("resolveDeferredTool", base.clone());
        assert_eq!(got, d["resolved"], "{at} resolved");
        if !got.is_null() {
            resolved += 1;
            let mut p = base.clone();
            p["resolved"] = got;
            assert_eq!(call("deferredNullValueError", p), d["nullError"], "{at} nullError");
        }
        errors += usize::from(!d["argumentsError"].is_null());
        assert_eq!(call("deferredCall", base), d["call"], "{at} deferredCall");
    }
    assert!(resolved > 50 && errors > 50);
}
