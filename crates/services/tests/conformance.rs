//! Replays `tests/conformance/fixtures/svc-*.json` (recorded by `src/main/rust-bridge/services.test.ts`) and
//! `svcw-*.json` (the skill lock writes, recorded by `services-skills.test.ts`) through
//! `codebot_services::dispatch::call`. Errors compare by code only at the top level. Both the fixture and the Rust
//! result go through the same canonical form as the TypeScript tests: numbers by value, nested operating system error
//! texts replaced by `<os>`, random local skill ids replaced by `local-skill-<new>`.
use codebot_services::dispatch;
use regex::Regex;
use serde_json::{Map, Number, Value};
use std::path::PathBuf;
use std::sync::LazyLock;

const PREFIXES: [&str; 2] = ["svc-", "svcw-"];

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("..").join("..")
}

fn is_fixture(name: &str) -> bool {
    PREFIXES.iter().any(|prefix| name.starts_with(prefix)) && name.ends_with(".json")
}

static OS_TEXT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^E[A-Z]{3,}: |\(os error \d+\)$").expect("regex"));

fn canon(value: &Value, os: &Regex, id: &Regex) -> Value {
    let os_text = &*OS_TEXT;
    let fix = |text: &str| {
        id.replace_all(text, |caps: &regex::Captures| {
            if caps[1].starts_with("00000000-") { caps[0].to_owned() } else { "local-skill-<new>".to_owned() }
        })
        .into_owned()
    };
    match value {
        Value::Number(n) => Number::from_f64(n.as_f64().unwrap_or(0.0)).map_or(Value::Null, Value::Number),
        Value::String(s) if os_text.is_match(s) => Value::String("<os>".into()),
        Value::String(s) => Value::String(fix(s)),
        Value::Array(list) => Value::Array(list.iter().map(|v| canon(v, os, id)).collect()),
        Value::Object(map) => Value::Object(
            map.iter()
                .map(|(k, v)| {
                    let shown = match (k.as_str(), v) {
                        ("error", Value::String(s)) if os.is_match(s) => Value::String("<os>".into()),
                        _ => canon(v, os, id),
                    };
                    (fix(k), shown)
                })
                .collect::<Map<_, _>>(),
        ),
        other => other.clone(),
    }
}

#[cfg_attr(windows, ignore = "the recording has POSIX paths")]
#[test]
fn replays_services_fixtures() {
    let os = Regex::new(r"(?i)ENOENT|EISDIR|EEXIST|ENOTDIR|EACCES|EPERM|ELOOP|ENOTEMPTY|os error|no such file|Is a directory|Not a directory").expect("regex");
    let id = Regex::new(r"local-skill-([0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12})").expect("regex");
    let dir = repo_root().join("tests/conformance/fixtures");
    let mut paths: Vec<_> = std::fs::read_dir(&dir)
        .expect("fixtures dir")
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| p.file_name().and_then(|n| n.to_str()).is_some_and(is_fixture))
        .collect();
    paths.sort();
    assert!(paths.len() >= 400, "expected the services fixtures, found {}", paths.len());
    let mut problems = Vec::new();
    for path in &paths {
        let fixture: Value = serde_json::from_str(&std::fs::read_to_string(path).expect("read")).expect("json");
        let name = fixture["name"].as_str().unwrap_or("?");
        let got = dispatch::call(fixture["method"].as_str().expect("method"), &fixture["params"]);
        match (&fixture["outcome"], got) {
            (outcome, Ok(value)) if outcome.get("result").is_some() => {
                let (want, have) = (canon(&outcome["result"], &os, &id), canon(&value, &os, &id));
                if want != have {
                    problems.push(format!("{name}:\n  expected {want}\n  got      {have}"));
                }
            }
            (outcome, Err(error)) if outcome.get("error").is_some() => {
                if outcome["error"]["code"].as_i64() != Some(error.code) {
                    problems.push(format!("{name}: expected error code {} got {}", outcome["error"]["code"], error.code));
                }
            }
            (outcome, got) => problems.push(format!("{name}: outcome differs: expected {outcome}, got {got:?}")),
        }
    }
    assert!(problems.is_empty(), "{} mismatches:\n{}", problems.len(), problems.join("\n"));
}

/// Every scenario and pure method has a fixture. The real-path methods work on the folders named in their params, so
/// they have none: `tests/real_paths.rs` and `services-skills.test.ts` (through the TypeScript call sites) check them,
/// and `tests/secret_stores.rs` and `services-secrets.test.ts` check the secret store methods.
#[test]
fn every_method_has_a_fixture() {
    let dir = repo_root().join("tests/conformance/fixtures");
    let mut seen = std::collections::BTreeSet::new();
    let mut lock_writes = 0;
    for entry in std::fs::read_dir(dir).expect("dir").filter_map(Result::ok) {
        let name = entry.file_name().to_string_lossy().into_owned();
        if is_fixture(&name) {
            let v: Value = serde_json::from_str(&std::fs::read_to_string(entry.path()).expect("read")).expect("json");
            seen.insert(v["method"].as_str().unwrap_or_default().to_owned());
            lock_writes += usize::from(name.starts_with("svcw-"));
        }
    }
    let missing: Vec<_> =
        dispatch::METHODS
        .iter()
        .filter(|m| {
            !dispatch::REAL_PATH_METHODS.contains(m) && !dispatch::HOST_METHODS.contains(m) && !dispatch::SECRET_STORE_METHODS.contains(m) && !seen.contains(**m)
        })
        .collect();
    assert!(missing.is_empty(), "no fixture for {missing:?}");
    assert!(lock_writes >= 60, "expected the skill lock write fixtures (svcw-*), found {lock_writes}");
    let unknown: Vec<_> =
        dispatch::REAL_PATH_METHODS.iter().chain(dispatch::HOST_METHODS).chain(dispatch::SECRET_STORE_METHODS).filter(|m| !dispatch::METHODS.contains(m)).collect();
    assert!(unknown.is_empty(), "app methods missing from METHODS: {unknown:?}");
}
