//! Replays `tests/fixtures/mcp-gateway.json` (`crates/mcp/tools/record-gateway.ts`: the TypeScript `McpGateway`
//! without sign-ins, on a real database and the stdio mock of `crates/mcp/tools/mock-mcp-server.mjs`) against
//! `codebot_mcp::gateway::McpGateway` on the app's `MainDb`: each step's result or error and the hook calls (runtime
//! refreshes, emitted errors, warnings). Needs `node` on the PATH for the mock server.
use codebot_db::endpoints::MainDb;
use codebot_mcp::BoxFuture;
use codebot_mcp::Failure;
use codebot_mcp::gateway::{GatewayHooks, GatewayOptions, McpGateway, McpServerDrop, RefreshTiming, TestOptions};
use codebot_mcp::probe::{CallOutcome, ProbeEnv};
use codebot_mcp::shapes::{McpToolRuntimes, Platform};
use codebot_mcp::store::{McpRows, McpServerStore, WarnSink};
use codebot_runtime::tools::net::mcp::McpServerConfig;
use serde_json::{Value, json};
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

struct Rows(Arc<MainDb>);

impl McpRows for Rows {
    fn call(&self, method: &str, input: &Value) -> Result<Value, Failure> {
        self.0.call(method, input).map_err(|error| Failure::error(error.message))
    }
}

#[derive(Default)]
struct Hooks(Mutex<Vec<Value>>);

impl Hooks {
    fn push(&self, event: Value) {
        self.0.lock().expect("events").push(event);
    }

    fn take(&self) -> Vec<Value> {
        std::mem::take(&mut *self.0.lock().expect("events"))
    }
}

impl GatewayHooks for Hooks {
    fn emit_error(&self, code: &str, text: &str) {
        self.push(json!({ "emitError": code, "text": text }));
    }

    fn refresh_all_agent_runtimes(&self, timing: RefreshTiming) -> BoxFuture<'_, Result<(), Failure>> {
        self.push(json!({ "refresh": timing.as_str() }));
        Box::pin(async { Ok(()) })
    }

    fn warn(&self, message: &str, data: Value) {
        self.push(json!({ "warn": message, "data": data }));
    }
}

fn find_node() -> bool {
    let Some(path) = std::env::var_os("PATH") else { return false };
    std::env::split_paths(&path).any(|folder| folder.join(if cfg!(windows) { "node.exe" } else { "node" }).is_file())
}

fn result_of(result: Result<Value, Failure>) -> Value {
    match result {
        Ok(value) => json!({ "result": value }),
        Err(failure) => json!({ "error": { "name": failure.name, "message": failure.message } }),
    }
}

fn configs(list: Vec<McpServerConfig>) -> Value {
    Value::Array(list.iter().map(McpServerConfig::to_json).collect())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_gateway_matches_electron() {
    if !find_node() {
        eprintln!("mcp_gateway: no `node` on the PATH, the mock server cannot run; skipped");
        return;
    }
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let mock = codebot_bridge::paths::real_path(root.join("../mcp/tools/mock-mcp-server.mjs")).expect("mock");
    let mock = mock.to_string_lossy().into_owned();
    let fixture: Value =
        serde_json::from_str(&std::fs::read_to_string(root.join("tests/fixtures/mcp-gateway.json")).expect("fixture"))
            .expect("json");
    let live = |value: &Value| -> Value {
        let text = value.to_string().replace("\"MOCK\"", &serde_json::to_string(&mock).expect("json"));
        serde_json::from_str(&text).expect("json")
    };
    let recorded =
        |value: &Value| -> Value { serde_json::from_str(&value.to_string().replace(&mock, "MOCK")).expect("json") };

    let folder = tempfile::tempdir().expect("temp");
    let db = Arc::new(MainDb::new(Some(folder.path().to_path_buf())));
    db.call("db:init", &json!({})).expect("init");
    let hooks = Arc::new(Hooks::default());
    let sink = Arc::clone(&hooks);
    let warn: WarnSink = Arc::new(move |message, mcp_server_id, reason| {
        sink.push(json!({ "storeWarn": message, "data": { "mcpServerId": mcp_server_id, "reason": reason } }));
    });
    let counter = Arc::new(AtomicUsize::new(0));
    let servers = McpServerStore::with_warn(Arc::new(Rows(Arc::clone(&db))), warn).with_ids(Arc::new(move || {
        format!("mcp-00000000-0000-4000-8000-{:012}", counter.fetch_add(1, Ordering::SeqCst) + 1)
    }));
    let home = std::env::var("HOME").unwrap_or_else(|_| "/".to_owned());
    let gateway = McpGateway::new(GatewayOptions {
        servers,
        tool_runtimes: Arc::new(McpToolRuntimes::none),
        computer_use_mcp_server: Arc::new(|| None),
        github_connector: None,
        hooks: Arc::clone(&hooks) as Arc<dyn GatewayHooks>,
        probe: ProbeEnv {
            fetch: codebot_mcp::fetch::global(),
            platform: Platform::fixed(&home, std::env::var("PATH").ok()),
        },
        now: Arc::new(|| "2026-12-10T10:00:00.000Z".to_owned()),
        oauth: None,
        proxy_settings: None,
        app_version: None,
        agents: None,
        public_only: None,
    });

    let mut mismatches = Vec::new();
    let steps = fixture["steps"].as_array().expect("steps");
    for (index, step) in steps.iter().enumerate() {
        hooks.take();
        let args: Vec<Value> = step["args"].as_array().expect("args").iter().map(&live).collect();
        let text = |at: usize| args[at].as_str().unwrap_or_default().to_owned();
        let config = |at: usize| McpServerConfig::from_json(&args[at]).expect("config");
        let drops = |at: usize| -> Vec<McpServerDrop> {
            args[at]
                .as_array()
                .expect("drops")
                .iter()
                .map(|drop| McpServerDrop {
                    name: drop["name"].as_str().unwrap_or_default().to_owned(),
                    reason: drop["reason"].as_str().unwrap_or_default().to_owned(),
                    detail: drop["detail"].as_str().unwrap_or_default().to_owned(),
                    sign_in: drop["signIn"].as_bool().unwrap_or(false),
                })
                .collect()
        };
        let pair = |(tool_count, error): (u64, Option<String>)| json!({ "toolCount": tool_count, "error": error });
        let op = step["op"].as_str().expect("op");
        let result = match op {
            "list" => gateway.list().map(configs),
            "save" => gateway.save(&config(0)).await.map(configs),
            "setEnabled" => gateway.set_enabled(&text(0), args[1].as_bool().unwrap_or(false)).await.map(configs),
            "signIns" => gateway.sign_ins().map(Value::from),
            "signInApp" => Ok(gateway.sign_in_app(&text(0))),
            "saveSignInApp" | "removeSignInApp" => gateway.sign_in_app_target(&text(0)).map(|_| Value::Null),
            "signOut" => gateway.sign_out(&text(0)).map(Value::from),
            "receiveSignInAddress" => {
                Ok(Value::from(gateway.receive_sign_in_address("https://mcp.example.com/x", "x")))
            }
            "signInLink" => Ok(gateway.sign_in_link("https://mcp.example.com/x").map_or(Value::Null, Value::from)),
            "signInFailure" => {
                Ok(gateway.sign_in_failure("https://mcp.example.com/x").map_or(Value::Null, Value::from))
            }
            "signInOffer" => Ok(Value::from(gateway.sign_in_offer(&config(0)).await)),
            "enabled" => gateway.enabled().map(configs),
            "builtIn" => gateway.built_in().map(configs),
            "handoffNames" => Ok(Value::from(gateway.handoff_names())),
            "test" => gateway.test(&config(0), TestOptions::default()).await.map(pair),
            "recordFailedStart" => {
                gateway.record_failed_start(&config(0));
                Ok(Value::Null)
            }
            "inspect" => gateway.inspect(&config(0), args[1].as_bool().unwrap_or(false)).await.map(|o| o.to_json()),
            "callTool" => gateway.call_tool(&config(0), &text(1), &args[2]).await.map(|outcome| match outcome {
                CallOutcome::Result(result) => json!({ "result": result }),
                CallOutcome::Error { error, refused_scope: None } => json!({ "error": error }),
                CallOutcome::Error { error, refused_scope: Some(scope) } => {
                    json!({ "error": error, "refusedScope": scope })
                }
            }),
            "reportDrops" => {
                gateway.report_drops(&text(0), &drops(1));
                Ok(Value::Null)
            }
            "changed" => {
                let timing = if text(0) == "now" { RefreshTiming::Now } else { RefreshTiming::AfterBackgroundWork };
                let names: Vec<Option<String>> =
                    args[1].as_array().expect("names").iter().map(|name| name.as_str().map(str::to_owned)).collect();
                gateway.changed(timing, &names).await.map(configs)
            }
            "redact" => Ok(Value::from(gateway.redact(&text(0)))),
            "redactForAgent" => Ok(Value::from(gateway.redact_for_agent(&text(0)))),
            "remove" => gateway.remove(&text(0)).await.map(configs),
            other => panic!("unknown op {other}"),
        };
        let mut got = result_of(result);
        got["events"] = Value::Array(hooks.take());
        let got = recorded(&got);
        let mut want = json!({});
        for key in ["result", "error", "events"] {
            if let Some(value) = step.get(key) {
                want[key] = value.clone();
            }
        }
        if got != want {
            mismatches.push(format!("step {index} {op}:\n  want {want}\n  got  {got}"));
        }
    }
    assert!(mismatches.is_empty(), "{} of {} steps differ:\n{}", mismatches.len(), steps.len(), mismatches.join("\n"));
}
