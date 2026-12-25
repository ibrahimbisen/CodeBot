use codebot_connectors::cipher::SecretCipher;
use codebot_connectors::effects::Pending;
use codebot_connectors::error::ConnError;
use codebot_connectors::events::Events;
use codebot_connectors::password_managers::proton::{CliResult, CliRun, Installer, ProtonRunner};
use codebot_connectors::password_managers::{PasswordManagerParts, PasswordManagers, decode_connect_input};
use codebot_connectors::vault::store::lenient_base64;
use codebot_services::ServiceError;
use regex::Regex;
use serde_json::{Value, json};
use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::oneshot;
use tokio_util::sync::CancellationToken;

struct ReverseCipher;

impl SecretCipher for ReverseCipher {
    fn can_persist(&self) -> bool {
        true
    }
    fn encrypt(&self, plain: &str) -> Result<Vec<u8>, ServiceError> {
        let mut bytes = plain.as_bytes().to_vec();
        bytes.reverse();
        Ok([b"enc:".to_vec(), bytes].concat())
    }
    fn decrypt(&self, sealed: &[u8]) -> Result<String, ServiceError> {
        let rest = sealed.strip_prefix(b"enc:").ok_or_else(|| ServiceError::failed("Cannot decrypt."))?;
        let mut bytes = rest.to_vec();
        bytes.reverse();
        Ok(String::from_utf8_lossy(&bytes).into_owned())
    }
}

#[derive(Default)]
struct Script {
    answers: Mutex<HashMap<String, VecDeque<Value>>>,
    held: Mutex<HashMap<String, oneshot::Sender<()>>>,
    calls: Mutex<Vec<Value>>,
    activity: Mutex<Option<Instant>>,
    inflight: AtomicUsize,
}

impl Script {
    fn touch(&self) {
        *self.activity.lock().unwrap() = Some(Instant::now());
    }

    fn quiet_for(&self) -> Duration {
        self.activity.lock().unwrap().map_or(Duration::MAX, |at| at.elapsed())
    }
}

fn command_key(args: &[String]) -> String {
    args.iter().map(|arg| if arg.starts_with("CodeBot ") { "$agent" } else { arg.as_str() }).collect::<Vec<_>>().join(" ")
}

struct Runner(Arc<Script>);

impl ProtonRunner for Runner {
    fn run(&self, run: CliRun) -> Pending<Result<CliResult, ConnError>> {
        let script = Arc::clone(&self.0);
        script.touch();
        script.inflight.fetch_add(1, Ordering::SeqCst);
        let counted = Arc::new(std::sync::atomic::AtomicBool::new(true));
        let uncount = {
            let (script, counted) = (Arc::clone(&script), Arc::clone(&counted));
            move || {
                script.touch();
                if counted.swap(false, Ordering::SeqCst) {
                    script.inflight.fetch_sub(1, Ordering::SeqCst);
                }
            }
        };
        let key = command_key(&run.args);
        script.calls.lock().unwrap().push(json!({
            "executable": run.executable.to_string_lossy(),
            "args": run.args,
            "env": run.env,
            "timeoutMs": run.timeout.as_millis() as u64,
        }));
        let answer = script.answers.lock().unwrap().get_mut(&key).and_then(VecDeque::pop_front).unwrap_or_else(|| json!({ "code": 1, "stderr": "unscripted" }));
        Box::pin(async move {
            let failed = || ConnError::text("error.connector.protonPassFailed");
            if run.cancel.is_cancelled() {
                uncount();
                return Err(failed());
            }
            tokio::task::yield_now().await;
            let result = CliResult {
                code: answer["code"].as_i64().map(|code| code as i32),
                stdout: answer["stdout"].as_str().unwrap_or_default().to_owned(),
                stderr: answer["stderr"].as_str().unwrap_or_default().to_owned(),
            };
            tokio::select! {
                () = run.cancel.cancelled() => {
                    script.held.lock().unwrap().remove(&key);
                    uncount();
                    return Err(failed());
                }
                () = tokio::task::yield_now() => {}
            }
            for chunk in answer["chunks"].as_array().cloned().unwrap_or_default() {
                if let Some(output) = &run.output {
                    let _ = output.send(chunk.as_str().unwrap().to_owned());
                }
            }
            if answer["hold"].as_bool() == Some(true) {
                let (release, released) = oneshot::channel();
                script.held.lock().unwrap().insert(key.clone(), release);
                uncount();
                tokio::select! {
                    () = run.cancel.cancelled() => {
                        script.held.lock().unwrap().remove(&key);
                        script.touch();
                        return Err(failed());
                    }
                    _ = released => {}
                }
            }
            uncount();
            Ok(result)
        })
    }
}

fn normalizer(folder: &Path) -> impl FnMut(&Value) -> Value {
    static SIGN_IN: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"sign-in-[0-9a-f]{12}").unwrap());
    static AGENT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#"(CodeBot [^"]*) [0-9a-f]{6}""#).unwrap());
    static KEY: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[0-9a-f]{64}").unwrap());
    let folder = serde_json::to_string(&folder.to_string_lossy()).unwrap().trim_matches('"').to_owned();
    let mut keys: Vec<String> = Vec::new();
    move |value: &Value| {
        let text = serde_json::to_string(value).unwrap().replace(&folder, "$data");
        let text = SIGN_IN.replace_all(&text, "sign-in-$$hex").into_owned();
        let text = AGENT.replace_all(&text, "$1 $$hex\"").into_owned();
        let text = KEY
            .replace_all(&text, |found: &regex::Captures| {
                let key = found[0].to_owned();
                if !keys.contains(&key) {
                    keys.push(key.clone());
                }
                format!("$key{}", keys.iter().position(|known| *known == key).unwrap())
            })
            .into_owned();
        serde_json::from_str(&text).unwrap()
    }
}

fn answer(outcome: Result<Value, ConnError>) -> serde_json::Map<String, Value> {
    let mut map = serde_json::Map::new();
    match outcome {
        Ok(value) => {
            map.insert("result".into(), value);
        }
        Err(error) => {
            map.insert("error".into(), json!(error.message));
            map.insert("reference".into(), json!(error.reference));
        }
    }
    map
}

#[cfg_attr(windows, ignore = "the test runs a shell script")]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_password_managers_match_the_typescript_recording() {
    let fixture: Value = serde_json::from_str(include_str!("fixtures/proton.cases.json")).unwrap();
    let now = fixture["now"].as_f64().unwrap();
    let mut failures = Vec::new();
    for case in fixture["cases"].as_array().unwrap() {
        let name = case["name"].as_str().unwrap();
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join(codebot_connectors::PROTONPASS_CONNECTOR_FILE);
        match &case["file"] {
            Value::Null => {}
            Value::String(text) => std::fs::write(&path, text).unwrap(),
            record => {
                let sealed = ReverseCipher.encrypt(&serde_json::to_string(record).unwrap()).unwrap();
                use base64::Engine;
                let encoded = base64::engine::general_purpose::STANDARD.encode(sealed);
                std::fs::write(&path, format!("{}\n", json!({ "version": 1, "record": encoded }))).unwrap();
            }
        }
        let script = Arc::new(Script::default());
        for (key, list) in case["script"].as_object().unwrap() {
            script.answers.lock().unwrap().insert(key.clone(), list.as_array().unwrap().iter().cloned().collect());
        }
        let installs = Arc::new(AtomicUsize::new(0));
        let counted = Arc::clone(&installs);
        let installer: Option<Installer> = case["installer"].as_bool().unwrap().then(|| {
            let installer: Installer = Arc::new(move |_cancel: CancellationToken| {
                counted.fetch_add(1, Ordering::SeqCst);
                Box::pin(async { Ok(PathBuf::from("/fake/pass-cli")) })
            });
            installer
        });
        let events = Arc::new(Events::default());
        let seen = Arc::new(Mutex::new(Vec::new()));
        let (seen_by_emitter, touched) = (Arc::clone(&seen), Arc::clone(&script));
        events.set_emitter(Arc::new(move |event: &str, payload: Value| {
            assert_eq!(event, "password-managers:changed");
            touched.touch();
            seen_by_emitter.lock().unwrap().push(payload);
        }));
        let parts = PasswordManagerParts { runner: Arc::new(Runner(Arc::clone(&script))), installer, host_name: "test-host".into(), now: Arc::new(move || now) };
        let managers = PasswordManagers::new(folder.path(), Arc::new(ReverseCipher), parts, &events);
        let data = folder.path().join("provider-state").join("protonpass-host");
        let mut normalize = normalizer(folder.path());
        for (index, (step, expected)) in case["steps"].as_array().unwrap().iter().zip(case["expected"].as_array().unwrap()).enumerate() {
            seen.lock().unwrap().clear();
            script.calls.lock().unwrap().clear();
            installs.store(0, Ordering::SeqCst);
            let manager = step["manager"].as_str().unwrap_or_default().to_owned();
            let mut result = match step["op"].as_str().unwrap() {
                "load" => {
                    managers.load().await;
                    answer(Ok(Value::Null))
                }
                "list" => answer(Ok(managers.list())),
                "connect" => answer(match decode_connect_input(&step["input"]) {
                    Ok(input) => managers.connect(input).await,
                    Err(error) => Err(error),
                }),
                "cancel" => answer(managers.cancel(&manager).await),
                "disconnect" => answer(managers.disconnect(&manager).await),
                "signInPage" => answer(Ok(json!(managers.sign_in_page(&manager)))),
                "release" => {
                    let release = script.held.lock().unwrap().remove(step["key"].as_str().unwrap());
                    let found = release.map(|release| release.send(())).is_some();
                    answer(Ok(json!(found)))
                }
                "file" => answer(Ok(match std::fs::read_to_string(&path) {
                    Err(_) => Value::Null,
                    Ok(text) => {
                        let envelope: Value = serde_json::from_str(&text).unwrap();
                        let keys: Vec<&String> = envelope.as_object().unwrap().keys().collect();
                        let record = ReverseCipher.decrypt(&lenient_base64(envelope["record"].as_str().unwrap())).unwrap();
                        json!({ "keys": keys, "endsWithNewline": text.ends_with("}\n"), "record": serde_json::from_str::<Value>(&record).unwrap() })
                    }
                })),
                "dataExists" => answer(Ok(json!(data.exists()))),
                other => panic!("unknown step {other}"),
            };
            script.touch();
            let started = Instant::now();
            let busy = || {
                script.inflight.load(Ordering::SeqCst) > 0
                    || (managers.list()[0]["state"] == "signing-in" && script.held.lock().unwrap().is_empty())
            };
            while (busy() || script.quiet_for() < Duration::from_millis(300)) && started.elapsed() < Duration::from_secs(10) {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            result.insert("events".into(), Value::Array(seen.lock().unwrap().clone()));
            result.insert("calls".into(), Value::Array(script.calls.lock().unwrap().clone()));
            result.insert("installs".into(), json!(installs.load(Ordering::SeqCst)));
            let actual = normalize(&Value::Object(result));
            if &actual != expected {
                failures.push(format!(
                    "{name} step {index} ({}):\n  expected {}\n  actual   {}",
                    step["op"],
                    serde_json::to_string(expected).unwrap(),
                    serde_json::to_string(&actual).unwrap()
                ));
            }
        }
        managers.dispose().await;
    }
    assert!(failures.is_empty(), "{} differences:\n{}", failures.len(), failures.join("\n"));
}
