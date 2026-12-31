//! `ProviderRuntime.usage` (`providers/runtime/usage.rs`): `normalizeAccountUsage` against
//! `tests/fixtures/usage-normalize.json` (recorded from the TS by `tools/record-usage-normalize.ts`), then the unscoped
//! and scoped reads on fake CLIs and fake direct reads (no network, no real provider), the read pacing and the
//! `agent:get-usage` answer of the service.
use async_trait::async_trait;
use codebot_agent_host::providers::account_store::{AccountPool, AccountStore};
use codebot_agent_host::providers::cli::{CliError, CliInfo, CliSource, InstalledFirstChoice};
use codebot_agent_host::providers::client::{ClientFailure, RuntimeClient, RuntimeEvent};
use codebot_agent_host::providers::failover::CLAUDE_API_KEY_ACCOUNT_ID;
use codebot_agent_host::providers::person_accounts::{PersonAccountsSource, PersonPoolRule, account_block, set_person_accounts_source};
use codebot_agent_host::providers::runtime::{
    CliLookup, OwnUsageReads, OwnUsageRequest, UsageScope, normalize_account_usage,
};
use codebot_agent_host::providers::{BoxFuture, ClientFactory, ProviderContext};
use codebot_agent_host::{AgentHost, AgentHostConfig};
use codebot_app_services::AppServices;
use codebot_db::endpoints::MainDb;
use codebot_runtime::agent_client::Capabilities;
use serde_json::{Value, json};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;
use tokio::sync::mpsc;

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

#[test]
fn normalize_account_usage_matches_the_recorded_typescript() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/usage-normalize.json");
    let cases: Value = serde_json::from_str(&std::fs::read_to_string(path).expect("fixture")).expect("json");
    for case in cases.as_array().expect("cases") {
        let model = case["model"].as_str();
        assert_eq!(normalize_account_usage(&case["input"], model), case["output"], "{}", case["name"]);
    }
}

struct FakeLookup;

impl CliLookup for FakeLookup {
    fn choose(
        &self,
        cli_provider: &str,
        _bundled: Option<String>,
        _prefer_installed: bool,
        _installed_chosen: bool,
    ) -> BoxFuture<Result<InstalledFirstChoice, CliError>> {
        let cli = CliInfo {
            executable: format!("/fake/bin/{cli_provider}"),
            version: "9.9.9".into(),
            source: CliSource::System,
            launch_path: None,
            incomplete: false,
        };
        Box::pin(async move { Ok(InstalledFirstChoice { cli, passed_over: None }) })
    }
}

/// A fake CLI whose `account/rateLimits/read` answers what the test sets, and counts the reads.
struct FakeClient {
    provider: String,
    receiver: Mutex<Option<mpsc::UnboundedReceiver<RuntimeEvent>>>,
    running: AtomicBool,
    reads: Arc<AtomicUsize>,
    answer: Arc<Mutex<Result<Value, ClientFailure>>>,
    account: Arc<Mutex<Value>>,
}

#[async_trait]
impl RuntimeClient for FakeClient {
    fn provider(&self) -> &str {
        &self.provider
    }
    fn capabilities(&self) -> Capabilities {
        Capabilities { provider: self.provider.clone(), ..Capabilities::default() }
    }
    fn running(&self) -> bool {
        self.running.load(Ordering::SeqCst)
    }
    fn start(&self) -> Result<(), String> {
        self.running.store(true, Ordering::SeqCst);
        Ok(())
    }
    async fn request(&self, method: &str, _params: Value, _timeout: Option<Duration>) -> Result<Value, ClientFailure> {
        match method {
            "account/read" => Ok(json!({ "account": lock(&self.account).clone() })),
            "model/list" => Err(ClientFailure::Other("The fake CLI lists no models.".into())),
            "account/rateLimits/read" => {
                self.reads.fetch_add(1, Ordering::SeqCst);
                lock(&self.answer).clone()
            }
            _ => Ok(json!({})),
        }
    }
    fn notify(&self, _method: &str, _params: Option<Value>) {}
    fn respond(&self, _id: &Value, _result: Value) {}
    fn respond_error(&self, _id: &Value, _code: i64, _message: &str, _data: Option<Value>) {}
    async fn stop(&self) {
        self.running.store(false, Ordering::SeqCst);
    }
    fn take_events(&self) -> Option<mpsc::UnboundedReceiver<RuntimeEvent>> {
        lock(&self.receiver).take()
    }
}

#[derive(Clone)]
struct Fakes {
    reads: Arc<AtomicUsize>,
    answer: Arc<Mutex<Result<Value, ClientFailure>>>,
    account: Arc<Mutex<Value>>,
}

fn account(email: &str) -> Value {
    json!({ "type": "chatgpt", "email": email })
}

impl ClientFactory for Fakes {
    fn create(
        &self,
        provider: &str,
        _cli: &CliInfo,
        _request_timeout: Duration,
        _context: &dyn ProviderContext,
    ) -> Result<Arc<dyn RuntimeClient>, String> {
        let (_sender, receiver) = mpsc::unbounded_channel();
        Ok(Arc::new(FakeClient {
            provider: provider.to_string(),
            receiver: Mutex::new(Some(receiver)),
            running: AtomicBool::new(false),
            reads: Arc::clone(&self.reads),
            answer: Arc::clone(&self.answer),
            account: Arc::clone(&self.account),
        }))
    }
}

/// The direct reads: OpenCode answers a fixed `account/rateLimits/read`; Kimi fails; the others have no reader.
struct FakeOwn {
    requests: Mutex<Vec<String>>,
}

impl OwnUsageReads for FakeOwn {
    fn read(&self, request: OwnUsageRequest) -> Option<BoxFuture<Result<Value, String>>> {
        lock(&self.requests).push(format!("{}:{}", request.provider, request.home));
        match request.provider.as_str() {
            "opencode" => Some(Box::pin(async {
                Ok(json!({ "rateLimits": { "limitId": "opencode-go",
                    "primary": { "usedPercent": 33, "windowDurationMins": 300, "resetsAt": 4102444800.0 } } }))
            })),
            "kimi" => Some(Box::pin(async { Err("Kimi usage returned HTTP 500.".to_string()) })),
            _ => None,
        }
    }
}

fn rate_limits(used: u32) -> Value {
    json!({ "rateLimits": { "limitId": "x",
        "primary": { "usedPercent": used, "windowDurationMins": 300, "resetsAt": 4102444800.0 } } })
}

struct World {
    host: Arc<AgentHost>,
    fakes: Fakes,
    own: Arc<FakeOwn>,
    folder: std::path::PathBuf,
}

fn open() -> World {
    open_in(tempfile::tempdir().expect("folder").keep())
}

fn open_in(folder: std::path::PathBuf) -> World {
    let services = AppServices::not_ready();
    let host = AgentHost::new(AgentHostConfig {
        user_data: folder.join("userData"),
        home: folder.join("home"),
        app_version: "0.0.0".into(),
        db: Arc::new(MainDb::new(None)),
        services: services.clone(),
    });
    let fakes = Fakes {
        reads: Arc::default(),
        answer: Arc::new(Mutex::new(Ok(rate_limits(10)))),
        account: Arc::new(Mutex::new(account("tester@example.test"))),
    };
    let own = Arc::new(FakeOwn { requests: Mutex::new(Vec::new()) });
    host.providers().set_cli_lookup(Arc::new(FakeLookup));
    host.providers().set_client_factory(Arc::new(fakes.clone()));
    host.providers().set_own_usage_reads(own.clone());
    services.install_agents(host.clone());
    World { host, fakes, own, folder }
}

async fn usage(host: &Arc<AgentHost>, scope: Option<UsageScope>, only: Option<&'static str>) -> Value {
    host.run(move |host| async move { host.providers().usage(scope, only).await.expect("usage") })
        .await
        .expect("the agent thread runs")
}

async fn start(host: &Arc<AgentHost>, provider: &'static str) {
    host.run(move |host| async move { host.providers().ensure_provider(provider).await })
        .await
        .expect("the agent thread runs")
        .expect("the fake provider starts");
}

fn ids(usage: &Value) -> Vec<String> {
    usage["limits"].as_array().expect("limits").iter().map(|l| l["id"].as_str().expect("id").to_string()).collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_started_provider_and_the_direct_reads_give_their_limits() {
    let world = open();
    // Nothing started: the providers are not available, so no limit (what the stub answered).
    assert_eq!(usage(&world.host, None, None).await, json!({ "limits": [] }));
    start(&world.host, "claude").await;
    start(&world.host, "opencode").await;
    start(&world.host, "kimi").await;
    let all = usage(&world.host, None, None).await;
    // Picker order (claude, opencode, kimi); the failed Kimi read leaves the "read failed" marker.
    assert_eq!(ids(&all), ["claude", "opencode", "kimi"]);
    assert_eq!(all["limits"][2]["readFailed"], true);
    assert_eq!(all["limits"][0]["primary"]["usedPercent"], 10);
    assert_eq!(all["limits"][0]["id"], "claude");
    assert_eq!(all["limits"][1]["primary"]["usedPercent"], 33);
    assert_eq!(world.fakes.reads.load(Ordering::SeqCst), 1);
    // The direct reads use the host's home, not the real one.
    let requests = lock(&world.own.requests).clone();
    let home = world.folder.join("home").display().to_string();
    assert!(requests.iter().all(|request| request.ends_with(&format!(":{home}"))), "{requests:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn reads_are_paced_by_the_gate() {
    let world = open();
    start(&world.host, "claude").await;
    usage(&world.host, None, None).await;
    *lock(&world.fakes.answer) = Ok(rate_limits(55));
    // Inside the 4 minutes the kept reading answers: no new request.
    let again = usage(&world.host, None, Some("claude")).await;
    assert_eq!(again["limits"][0]["primary"]["usedPercent"], 10);
    assert_eq!(world.fakes.reads.load(Ordering::SeqCst), 1);
    // `read_pool_usage` is `usage(undefined, provider)` with the failure ignored.
    world.host.run(|host| async move { host.providers().read_pool_usage("claude").await }).await.expect("run");
    assert_eq!(world.fakes.reads.load(Ordering::SeqCst), 1);
}

/// Before, the limits of the account before stayed for up to 4 minutes, and agents counted with them.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn another_account_or_key_does_not_keep_the_old_limits() {
    let world = open();
    let host = &world.host;
    let used = async || usage(host, None, Some("claude")).await["limits"][0]["primary"]["usedPercent"].clone();
    let limits = |percent: u32| *lock(&world.fakes.answer) = Ok(rate_limits(percent));
    let starts_again = async || {
        host.run(|host| async move { host.providers().release_shared_process("claude").await }).await.expect("run");
        start(host, "claude").await;
    };
    let refresh = async || {
        let _ = host.run(|host| async move { host.providers().refresh_providers(false).await.map(drop) }).await.expect("run");
    };
    start(host, "claude").await;
    limits(100);
    assert_eq!(used().await, 100);
    limits(90);
    starts_again().await;
    assert_eq!(used().await, 100, "the same account keeps its reading");

    *lock(&world.fakes.account) = account("other@example.test");
    starts_again().await;
    assert_eq!(used().await, 90, "another account signed in outside of the app");

    limits(5);
    host.run(|host| async move { host.providers().provider_key_changed("claude").await }).await.expect("run");
    assert_eq!(used().await, 5, "another key");

    limits(1);
    *lock(&world.fakes.account) = Value::Null;
    refresh().await;
    assert_eq!(usage(host, None, Some("claude")).await, json!({ "limits": [] }));
    *lock(&world.fakes.account) = account("other@example.test");
    refresh().await;
    assert_eq!(used().await, 1, "a new sign-in after the sign-in ended");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_failed_read_keeps_the_marker_and_a_refused_read_does_not() {
    let world = open();
    start(&world.host, "claude").await;
    *lock(&world.fakes.answer) = Err(ClientFailure::Other("The usage server is down.".into()));
    let failed = usage(&world.host, None, None).await;
    assert_eq!(failed["limits"][0]["readFailed"], true);
    assert_eq!(failed["limits"][0]["id"], "claude");

    let refused = open();
    start(&refused.host, "claude").await;
    *lock(&refused.fakes.answer) =
        Err(ClientFailure::Rpc { code: -32000, message: "Not signed in.".into(), data: None });
    assert_eq!(usage(&refused.host, None, None).await, json!({ "limits": [] }));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_scoped_read_asks_the_agents_provider_and_covers_only_its_models() {
    let world = open();
    let scope = |provider: &str, model: &str| UsageScope {
        provider: provider.into(),
        model: model.into(),
        account_id: None,
    };
    // No client: nothing to read.
    assert_eq!(usage(&world.host, Some(scope("claude", "claude-haiku-5-5")), None).await, json!({ "limits": [] }));
    start(&world.host, "claude").await;
    let scoped = usage(&world.host, Some(scope("claude", "claude-haiku-5-5")), None).await;
    assert_eq!(scoped["limits"][0]["primary"]["usedPercent"], 10);
    // OpenCode accounts only cover the `opencode-go/` models.
    assert_eq!(usage(&world.host, Some(scope("opencode", "other/model")), None).await, json!({ "limits": [] }));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn get_usage_answers_the_providers_limits_and_refuses_an_unknown_agent() {
    use codebot_app_services::AppServices;
    let world = open();
    start(&world.host, "claude").await;
    let services: AppServices = world.host.services().clone();
    let agents = services.agents();
    let answer = agents.get_usage(None).await.expect("usage");
    assert_eq!(ids(&answer), ["claude"]);
    let error = agents.get_usage(Some("nobody")).await.unwrap_err();
    assert_eq!(error.message, "Agent not found.");
}

fn push(host: &Arc<AgentHost>, provider: &'static str, params: Value) {
    let client = host.providers().current_client(provider).expect("the provider has a client");
    host.providers().apply_pushed_usage(&client, &params);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_pushed_rate_limit_replaces_the_kept_window_and_keeps_the_other_one() {
    let world = open();
    *lock(&world.fakes.answer) = Ok(json!({ "rateLimits": { "limitId": "claude",
        "primary": { "usedPercent": 10, "windowDurationMins": 300, "resetsAt": 4102444800.0 },
        "secondary": { "usedPercent": 20, "windowDurationMins": 10080, "resetsAt": 4102444800.0 } } }));
    start(&world.host, "claude").await;
    usage(&world.host, None, None).await;
    // The CLI pushed the five-hour window after a turn.
    push(&world.host, "claude", json!({ "rateLimits": { "limitId": "claude",
        "primary": { "usedPercent": 70, "windowDurationMins": 300, "resetsAt": 4102444900.0 } } }));
    let after = usage(&world.host, None, Some("claude")).await;
    assert_eq!(after["limits"][0]["primary"]["usedPercent"], 70);
    assert_eq!(after["limits"][0]["secondary"]["usedPercent"], 20);
    // A push of another provider's limit, or without a window, changes nothing.
    push(&world.host, "claude", json!({ "rateLimits": { "limitId": "codex",
        "primary": { "usedPercent": 99, "windowDurationMins": 300, "resetsAt": 1.0 } } }));
    push(&world.host, "claude", json!({ "rateLimits": { "limitId": "claude" } }));
    push(&world.host, "claude", json!({ "nothing": true }));
    let same = usage(&world.host, None, Some("claude")).await;
    assert_eq!(same["limits"][0]["primary"]["usedPercent"], 70);
    assert_eq!(world.fakes.reads.load(Ordering::SeqCst), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_push_before_any_read_gives_the_provider_a_kept_reading() {
    let world = open();
    start(&world.host, "claude").await;
    *lock(&world.fakes.answer) = Err(ClientFailure::Other("The usage server is down.".into()));
    push(&world.host, "claude", json!({ "rateLimits": { "limitId": "claude",
        "secondary": { "usedPercent": 41, "windowDurationMins": 10080, "resetsAt": 4102444800.0 } } }));
    let answer = usage(&world.host, None, Some("claude")).await;
    assert_eq!(answer["limits"][0]["secondary"]["usedPercent"], 41);
    assert_eq!(answer["limits"][0]["primary"], Value::Null);
    assert!(answer["limits"][0].get("readFailed").is_none());
}

/// A Kimi read that fails because the saved sign-in is expired.
struct ExpiredKimi;

impl OwnUsageReads for ExpiredKimi {
    fn read(&self, request: OwnUsageRequest) -> Option<BoxFuture<Result<Value, String>>> {
        (request.provider == "kimi")
            .then(|| -> BoxFuture<Result<Value, String>> {
                Box::pin(async { Err(codebot_providers::kimi::EXPIRED.to_string()) })
            })
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_expired_kimi_sign_in_marks_the_read_as_needing_a_sign_in() {
    let world = open();
    world.host.providers().set_own_usage_reads(Arc::new(ExpiredKimi));
    start(&world.host, "kimi").await;
    let all = usage(&world.host, None, None).await;
    assert_eq!(all["limits"][0]["id"], "kimi");
    assert_eq!(all["limits"][0]["readFailed"], true);
    assert_eq!(all["limits"][0]["signInRequired"], true);
    // A plain failed read does not ask for a sign-in.
    let plain = open();
    start(&plain.host, "kimi").await;
    let failed = usage(&plain.host, None, None).await;
    assert_eq!(failed["limits"][0]["readFailed"], true);
    assert!(failed["limits"][0].get("signInRequired").is_none());
}

/// Before, an added account without a reading was left out, so the app showed only the own sign-in.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn each_added_account_has_a_row_also_when_its_read_fails() {
    let folder = tempfile::tempdir().expect("folder").keep();
    let store = AccountStore::load(&folder.join("userData"));
    let added: Vec<String> =
        (0..2).map(|_| store.create("claude").expect("saved").expect("an account").id).collect();
    let world = open_in(folder);
    world.host.providers().set_accounts_folder(&world.folder.join("userData"));
    *lock(&world.fakes.answer) = Err(ClientFailure::Other("HTTP 500".into()));
    start(&world.host, "claude").await;
    let read = async {
        loop {
            let all = usage(&world.host, None, Some("claude")).await;
            let rows: Vec<Value> =
                all["limits"].as_array().expect("limits").iter().filter(|row| row["accountId"].is_string()).cloned().collect();
            if rows.len() == added.len() {
                break rows;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    };
    let rows = tokio::time::timeout(Duration::from_secs(30), read).await.expect("each account has a row in 30 seconds");
    let listed: Vec<&str> = rows.iter().filter_map(|row| row["accountId"].as_str()).collect();
    assert_eq!(listed, added);
    for row in &rows {
        assert_eq!(row["readFailed"], true, "{row}");
        assert!(row["accountKey"].is_string(), "{row}");
    }
    let _ = std::fs::remove_dir_all(&world.folder);
}

fn claude_scope(model: &str, account_id: Option<&str>) -> Option<UsageScope> {
    Some(UsageScope { provider: "claude".into(), model: model.into(), account_id: account_id.map(str::to_string) })
}

/// Before, a limit of a provider without a running process was never read again.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_scoped_read_starts_a_process_for_a_provider_that_was_closed_while_idle() {
    let world = open();
    start(&world.host, "claude").await;
    world.host.run(|host| async move { host.providers().release_shared_process("claude").await }).await.expect("run");
    assert!(world.host.providers().current_client("claude").is_none());
    for _ in 0..2 {
        let read = usage(&world.host, claude_scope("claude-opus-5-6", None), None).await;
        assert_eq!(read["limits"][0]["primary"]["usedPercent"], 10, "{read}");
    }
    assert_eq!(world.fakes.reads.load(Ordering::SeqCst), 1);
    assert!(world.host.providers().current_client("claude").is_none());
}

/// Before, the pool also had the account of the saved API key, so agents could move to a key that costs money for each
/// use, and it did not count the own limit of a model.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_pool_has_only_plan_accounts_and_counts_the_limit_of_the_model() {
    let folder = tempfile::tempdir().expect("folder").keep();
    let store = AccountStore::load(&folder.join("userData"));
    let added = store.create("claude").expect("saved").expect("an account").id;
    store.ensure("claude", CLAUDE_API_KEY_ACCOUNT_ID).expect("saved").expect("the account of the key");
    let world = open_in(folder);
    let providers = world.host.providers();
    providers.set_accounts_folder(&world.folder.join("userData"));
    let window = |used: u32| json!({ "usedPercent": used, "windowDurationMins": 10080, "resetsAt": 4102444800.0 });
    *lock(&world.fakes.answer) = Ok(json!({
        "rateLimits": { "limitId": "claude", "secondary": window(20) },
        "groups": [
            { "name": "All models", "models": ["opus", "sonnet"], "primary": null, "secondary": window(20) },
            { "name": "Fable", "models": ["fable"], "primary": null, "secondary": window(99) },
        ],
    }));
    start(&world.host, "claude").await;
    providers.set_provider_account_pool("claude", true, &[], None).expect("a pool");
    let connected = || {
        let status = providers.status();
        let row = status["providers"].as_array().into_iter().flatten().find(|row| row["id"] == "claude").cloned().unwrap_or_default();
        row["accounts"].as_array().is_some_and(|rows| rows.len() == 3 && rows.iter().all(|row| row["state"] == "connected"))
    };
    tokio::time::timeout(Duration::from_secs(30), async {
        while !connected() || usage(&world.host, None, Some("claude")).await["limits"].as_array().map_or(0, Vec::len) < 2 {
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .expect("the accounts connect in 30 seconds");

    let used = |model: &str| -> Vec<(String, Value)> {
        let readings = providers.pool_readings("claude", Some(model), false);
        readings.into_iter().map(|(id, limit)| (id, limit.unwrap_or_default()["secondary"]["usedPercent"].clone())).collect()
    };
    let members = |percent: u32| vec![("default".to_string(), json!(percent)), (added.clone(), json!(percent))];
    assert_eq!(used("claude-opus-5-6"), members(20));
    assert_eq!(used("claude-fable-5-2"), members(99));
    let scoped = usage(&world.host, claude_scope("claude-fable-5-2", Some(&added)), None).await;
    assert_eq!(scoped["limits"][0]["secondary"]["usedPercent"], 99, "{scoped}");
    let _ = std::fs::remove_dir_all(&world.folder);
}

struct OneMember {
    account: String,
}

impl PersonAccountsSource for OneMember {
    fn owner_of(&self, account_id: &str) -> Option<String> {
        (account_id == self.account).then(|| "member-1".to_string())
    }
    fn pending_owner(&self, _provider: &str) -> Option<String> {
        None
    }
    fn claim_new(&self, _provider: &str, _account_id: &str, _owner: &str) {}
    fn person_of(&self, agent_id: &str) -> Option<String> {
        (agent_id == "agent-of-member").then(|| "member-1".to_string())
    }
    fn fallback(&self, _member_id: &str) -> bool {
        false
    }
    fn has_own_account(&self, _member_id: &str, _provider: &str) -> bool {
        false
    }
    fn pool_on(&self, _member_id: &str, _provider: &str) -> bool {
        false
    }
    fn rule(&self, _person: Option<&str>, _provider: &str) -> Option<PersonPoolRule> {
        None
    }
    fn may_start(&self, _agent_id: &str) -> bool {
        true
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_web_search_and_a_voice_call_use_only_an_account_that_the_agent_may_use() {
    let folder = tempfile::tempdir().expect("folder").keep();
    let store = AccountStore::load(&folder.join("userData"));
    let of_host = store.create("codex").expect("saved").expect("an account").id;
    let of_member = store.create("codex").expect("saved").expect("an account").id;
    set_person_accounts_source(Some(Arc::new(OneMember { account: of_member.clone() })));
    let world = open_in(folder);
    let providers = world.host.providers();
    providers.set_accounts_folder(&world.folder.join("userData"));
    start(&world.host, "codex").await;
    let used = |id: &str, account: &str| {
        let agent = json!({ "id": id, "provider": "codex", "providerAccountId": account });
        let account = providers.live_voice_account_id(Some(&agent));
        let refused = account_block(id, "codex", account.as_deref()).is_some();
        (account.unwrap_or_default(), refused)
    };
    providers.set_live_voice_account(Some(&of_host)).expect("saved");
    assert_eq!(used("agent-of-host", "default"), (of_host.clone(), false));
    assert_eq!(used("agent-of-member", &of_member), (of_member.clone(), false));
    let connected = || providers.person_rows().iter().any(|row| row["id"] == of_member.as_str() && row["state"] == "connected");
    tokio::time::timeout(Duration::from_secs(30), async {
        while !connected() {
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .expect("the account of the member connects in 30 seconds");
    let claude = json!({ "id": "agent-of-member", "provider": "claude" });
    assert_eq!(providers.live_voice_account_id(Some(&claude)), Some(of_member.clone()));
    assert!(account_block("agent-of-member", "codex", None).is_some());
    providers.set_live_voice_account(Some(&of_member)).expect("saved");
    assert_eq!(used("agent-of-host", "default"), ("default".to_string(), false));
    set_person_accounts_source(None);
    let _ = std::fs::remove_dir_all(&world.folder);
}

/// Before, a second Cursor account turned on a pool that can use only the first one: the agents left the account that
/// the person gave them.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_provider_whose_further_accounts_are_keys_has_no_pool() {
    let folder = tempfile::tempdir().expect("folder").keep();
    let store = AccountStore::load(&folder.join("userData"));
    for provider in ["codex", "cursor"] {
        store.create(provider).expect("saved").expect("an account");
        store.set_pool(provider, Some(AccountPool::default())).expect("saved");
    }
    let world = open_in(folder);
    let providers = world.host.providers();
    providers.set_accounts_folder(&world.folder.join("userData"));
    start(&world.host, "codex").await;
    start(&world.host, "cursor").await;
    assert!(providers.account_pool("codex").is_some());
    assert_eq!(providers.account_pool("cursor"), None);
    let _ = std::fs::remove_dir_all(&world.folder);
}
