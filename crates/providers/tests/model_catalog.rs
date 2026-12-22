//! Conformance of `models.rs` with the TS ModelCatalog (fixture recorded by tests/ts/record-model-catalog.ts).
use codebot_providers::models::*;
use serde_json::Value;

#[tokio::test]
async fn matches_ts_catalog() {
    let fixture: Value = serde_json::from_str(include_str!("fixtures/model-catalog.cases.json")).unwrap();
    let fallback: Vec<ModelOption> = serde_json::from_value(fixture["fallbackModels"].clone()).unwrap();
    assert_eq!(fallback_models(), fallback);
    for case in fixture["cases"].as_array().unwrap() {
        let name = case["name"].as_str().unwrap();
        let provider = case["provider"].as_str().unwrap();
        let pages = case["pages"].as_array().unwrap().clone();
        let mut next = 0;
        let result = read_models(provider, |_| {
            let page = pages.get(next).cloned().unwrap_or_else(|| serde_json::json!({ "data": [] }));
            next += 1;
            async move {
                match page.get("fail").and_then(Value::as_str) {
                    Some(message) => Err(ReadError::new(message)),
                    None => Ok(page),
                }
            }
        })
        .await;
        let no_client = case["noClient"].as_bool().unwrap();
        match (&case["read"]["error"], &result) {
            (Value::Null, Ok(ok)) => {
                let expected: Vec<ModelOption> = serde_json::from_value(case["read"]["models"].clone()).unwrap();
                assert_eq!(ok.models, expected, "{name}");
                assert_eq!(ok.listed as u64, case["read"]["listed"].as_u64().unwrap(), "{name}");
            }
            (Value::String(message), Err(error)) => assert_eq!(&error.message, message, "{name}"),
            other => panic!("{name}: read mismatch {other:?}"),
        }
        let previous: Vec<ModelOption> = fallback.iter().filter(|m| m.provider == provider).cloned().collect();
        let outcome = refresh_outcome(provider, previous, case["signedOut"].as_bool().unwrap(), (!no_client).then_some(result));
        let expected: Vec<ModelOption> = serde_json::from_value(case["refresh"].clone()).unwrap();
        assert_eq!(outcome.models, expected, "{name}: refresh");
        assert_eq!(outcome.fresh, case["fresh"].as_bool().unwrap(), "{name}");
        assert_eq!(outcome.failed, case["failed"].as_bool().unwrap(), "{name}");
    }
}

#[test]
fn claude_names_and_versions() {
    assert_eq!(claude_model_name("claude-opus-5-5[1m]").as_deref(), Some("Claude Opus 5.5 (1M context)"));
    assert_eq!(claude_model_name("claude-haiku-4-5-20251001").as_deref(), Some("Claude Haiku 4.5"));
    assert_eq!(claude_model_name("gpt-5"), None);
    assert!(!is_agent_model("bad id"));
}

#[test]
fn newest_opus_leads() {
    use codebot_providers::models::{newest_opus_index, opus_version};
    assert_eq!(opus_version("claude-opus-5-6"), Some((5, 6, true)));
    assert_eq!(opus_version("claude-opus-5-5[1m]"), Some((5, 5, false)));
    assert_eq!(opus_version("claude-opus-4-20250514"), Some((4, 0, true)));
    assert_eq!(opus_version("claude-sonnet-5"), None);
    let ids = ["claude-haiku-5-5", "claude-opus-5-5", "claude-opus-5-6[1m]", "claude-opus-5-6", "claude-opus-5", "claude-opus-4-20250514"];
    assert_eq!(newest_opus_index(ids), Some(3));
    assert_eq!(newest_opus_index(["claude-opus-5-5[1m]", "claude-opus-6"]), Some(1));
    assert_eq!(newest_opus_index(["claude-sonnet-5"]), None);
}
