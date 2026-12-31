//! Replays `tests/fixtures/delivery.json` (recorded by `tools/record-delivery.ts` from the real `deliveryPromptInput`).
use codebot_runtime::service::RuntimeService;
use serde_json::Value;

fn fixture(name: &str) -> Value {
    let path = format!("{}/tests/fixtures/{name}", env!("CARGO_MANIFEST_DIR"));
    serde_json::from_str(&std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{path}: {e}")))
        .expect("json")
}

#[test]
fn delivery_prompt_input_matches_ts() {
    let all = fixture("delivery.json");
    let list = all["delivery"].as_array().expect("cases");
    assert!(list.len() >= 250);
    let service = RuntimeService::new();
    let mut kinds = std::collections::BTreeSet::new();
    for case in list {
        let got = service
            .call("runtime:text.deliveryPromptInput", &case["args"])
            .expect("call");
        let want = &case["result"];
        // Items are `{type, text|path|name}` objects; compare as JSON values (key order does not matter).
        assert_eq!(&got, want, "args: {}", case["args"]);
        kinds.insert(
            case["args"]["context"]["delivery"]["sender"]["kind"]
                .as_str()
                .unwrap()
                .to_string(),
        );
    }
    assert_eq!(kinds.len(), 3, "{kinds:?}");
}

#[test]
fn a_message_names_the_plugin_tool_only_when_the_agent_has_it() {
    let all = fixture("delivery.json");
    let service = RuntimeService::new();
    let named = |value: &Value| value.to_string().contains("suggest_marketplace_app");
    let mut checked = 0;
    for case in all["delivery"].as_array().unwrap().iter().filter(|case| named(&case["result"])) {
        let mut args = case["args"].clone();
        args["resolved"]["missingTools"] = serde_json::json!(["suggest_marketplace_app"]);
        assert!(!named(&service.call("runtime:text.deliveryPromptInput", &args).expect("call")), "args: {args}");
        checked += 1;
    }
    assert!(checked > 0);
}

#[test]
fn live_voice_matches_ts() {
    let all = fixture("delivery.json");
    let list = all["liveVoice"].as_array().expect("cases");
    assert!(list.len() >= 4);
    let service = RuntimeService::new();
    for case in list {
        let got = service
            .call("runtime:text.liveVoicePrompt", &case["args"])
            .expect("call");
        assert_eq!(got, case["result"], "args: {}", case["args"]);
    }
}
