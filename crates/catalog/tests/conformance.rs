use codebot_catalog::dispatch;
use serde_json::Value;
use std::path::PathBuf;

const JSON_ENGINE_MESSAGE_METHODS: [&str; 4] = [
    "catalog:password.protonVaultNames",
    "catalog:password.protonShareIds",
    "catalog:password.protonLoginDetails",
    "catalog:password.protonLoginPassword",
];

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("..").join("..")
}

fn comparable(value: &Value) -> Value {
    match value {
        Value::String(text) if cfg!(windows) => Value::String(text.replace('\\', "/")),
        Value::Array(items) => Value::Array(items.iter().map(comparable).collect()),
        Value::Object(map) => Value::Object(map.iter().map(|(key, item)| (key.clone(), comparable(item))).collect()),
        other => other.clone(),
    }
}

#[cfg_attr(windows, ignore = "the recording has POSIX paths")]
#[test]
fn replays_catalog_fixtures() {
    let root = repo_root();
    std::env::set_current_dir(&root).expect("cd repo root"); // fixture params use repo-relative folders
    let dir = root.join("tests/conformance/fixtures");
    let mut paths: Vec<_> = std::fs::read_dir(&dir)
        .expect("fixtures dir")
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| p.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.starts_with("catalog-") && n.ends_with(".json")))
        .collect();
    paths.sort();
    assert!(paths.len() >= 100, "expected the catalog fixtures, found {}", paths.len());
    let mut problems = Vec::new();
    for path in &paths {
        let fixture: Value = serde_json::from_str(&std::fs::read_to_string(path).expect("read")).expect("json");
        let name = fixture["name"].as_str().unwrap_or("?");
        let method = fixture["method"].as_str().expect("method");
        let got = dispatch::call(method, &fixture["params"]);
        match (&fixture["outcome"], got) {
            (outcome, Ok(value)) if outcome.get("result").is_some() => {
                if comparable(&outcome["result"]) != comparable(&value) {
                    problems.push(format!("{name}: expected {} got {value}", outcome["result"]));
                }
            }
            (outcome, Err(error)) if outcome.get("error").is_some() => {
                if outcome["error"]["code"].as_i64() != Some(error.code) {
                    problems.push(format!("{name}: expected error code {} got {}", outcome["error"]["code"], error.code));
                } else if !JSON_ENGINE_MESSAGE_METHODS.contains(&method) && outcome["error"]["message"].as_str() != Some(error.message.as_str()) {
                    problems.push(format!("{name}: expected error message {} got {:?}", outcome["error"]["message"], error.message));
                }
            }
            (outcome, got) => problems.push(format!("{name}: outcome differs: expected {outcome}, got {got:?}")),
        }
    }
    assert!(problems.is_empty(), "{} mismatches:\n{}", problems.len(), problems.join("\n"));
}

#[test]
fn every_method_has_a_fixture() {
    let root = repo_root();
    let dir = root.join("tests/conformance/fixtures");
    let mut seen = std::collections::BTreeSet::new();
    for entry in std::fs::read_dir(dir).expect("dir").filter_map(Result::ok) {
        if entry.file_name().to_string_lossy().starts_with("catalog-") {
            let v: Value = serde_json::from_str(&std::fs::read_to_string(entry.path()).expect("read")).expect("json");
            seen.insert(v["method"].as_str().unwrap_or_default().to_owned());
        }
    }
    let missing: Vec<_> = dispatch::METHODS.iter().filter(|m| !seen.contains(**m)).collect();
    assert!(missing.is_empty(), "no fixture for {missing:?}");
}
