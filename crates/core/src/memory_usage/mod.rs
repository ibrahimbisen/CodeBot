pub mod history;
pub mod leak;
pub mod parts;
mod report;

use crate::channels::Context;
use codebot_agent_host::AgentHost;
use codebot_agent_host::agent_processes;
use codebot_os::memory::{MEASURE, app_processes};
use history::{History, KEPT_SECONDS};
use leak::{Activity, LeakWatch, SAMPLE_SECONDS, Sizes, USER_AWAY_SECONDS};
use parts::{Amount, Facts, Part, PartUsage, Places, Usage, WebProcesses};
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap};
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const HOUR: i64 = 3_600;
const SHOWN_PROGRAMS: usize = 5;
const RETURN_SECONDS: i64 = 600;
const LOGGED_RETURN_MB: u64 = 100;

pub type WebSource = Arc<dyn Fn() -> Pin<Box<dyn Future<Output = Option<WebProcesses>> + Send>> + Send + Sync>;

#[derive(Default)]
struct State {
    history: Option<History>,
    leaks: LeakWatch,
    places: Places,
    returned_at: i64,
}

pub struct MemoryUsage {
    host: Arc<AgentHost>,
    file: std::path::PathBuf,
    app_version: Option<String>,
    started_at: i64,
    web: OnceLock<WebSource>,
    state: Arc<Mutex<State>>,
}

struct Reading {
    at: i64,
    usage: Usage,
    providers: BTreeMap<String, String>,
}

fn now() -> i64 {
    let elapsed = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default();
    i64::try_from(elapsed.as_secs()).unwrap_or(i64::MAX)
}

fn kib(bytes: u64) -> u32 {
    u32::try_from(bytes / 1_024).unwrap_or(u32::MAX)
}

fn bytes(kib: u32) -> u64 {
    u64::from(kib) * 1_024
}

fn computer_bytes() -> u64 {
    static TOTAL: OnceLock<u64> = OnceLock::new();
    *TOTAL.get_or_init(|| codebot_os::resource::system_memory().total_bytes)
}

pub fn shared(context: &Context) -> Arc<MemoryUsage> {
    context.shared(|context| MemoryUsage {
        host: crate::channels::agent::host(context),
        file: context.user_data.join(history::FILE),
        app_version: context.app_version.clone(),
        started_at: now(),
        web: OnceLock::new(),
        state: Arc::default(),
    })
}

pub fn start(context: &Context, runtime: &tokio::runtime::Handle, web: WebSource) {
    let tracker = shared(context);
    if tracker.web.set(web).is_err() {
        return;
    }
    let task = runtime.spawn(async move {
        let period = Duration::from_secs(SAMPLE_SECONDS.unsigned_abs());
        loop {
            tokio::time::sleep(period).await;
            tracker.sample().await;
        }
    });
    context.on_shutdown(0.0, "the memory tracker", move || async move { task.abort() });
}

impl MemoryUsage {
    pub(crate) fn places(&self) -> Places {
        self.state.lock().unwrap_or_else(PoisonError::into_inner).places.clone()
    }

    pub(crate) async fn facts(&self) -> Facts {
        let web = match self.web.get() {
            Some(web) => web().await,
            None => None,
        };
        Facts {
            root: std::process::id(),
            web,
            agents: agent_processes::agent_processes(&self.host),
            dev_servers: agent_processes::dev_server_processes(),
        }
    }

    async fn read_with<T: Send + 'static>(
        &self,
        work: impl FnOnce(&mut State, Reading) -> T + Send + 'static,
    ) -> Result<T, String> {
        let facts = self.facts().await;
        let (state, file) = (Arc::clone(&self.state), self.file.clone());
        tokio::task::spawn_blocking(move || {
            let processes = app_processes(facts.root, &facts.web.as_ref().map(WebProcesses::all).unwrap_or_default());
            let mut state = state.lock().unwrap_or_else(PoisonError::into_inner);
            let at = now();
            state.history.get_or_insert_with(|| History::open(file, at));
            let (usage, places) = parts::split(&processes, &facts, &state.places);
            state.places = places;
            let providers = facts.agents.into_iter().flat_map(|process| {
                let provider = process.provider;
                process.agents.into_iter().map(move |agent| (agent, provider.clone()))
            });
            let providers = providers.collect();
            work(&mut state, Reading { at, usage, providers })
        })
        .await
        .map_err(|error| error.to_string())
    }

    pub async fn sample(&self) {
        let working = agent_processes::busy_agent_ids(&self.host);
        let user_away = codebot_os::idle::idle_seconds().is_ok_and(|seconds| seconds >= USER_AWAY_SECONDS);
        let sampled = self.read_with(move |state, reading| {
            if working.is_empty() && reading.at - state.returned_at >= RETURN_SECONDS {
                state.returned_at = reading.at;
                return_unused_memory();
            }
            let sizes: Vec<(String, u32)> =
                reading.usage.iter().map(|(part, usage)| (part.id(), kib(usage.total.bytes))).collect();
            let watched: Vec<(Part, Sizes)> = reading
                .usage
                .iter()
                .map(|(part, usage)| {
                    let sizes = Sizes { kib: kib(usage.own_bytes()), largest_process_kib: kib(usage.largest) };
                    (part.clone(), sizes)
                })
                .collect();
            let before: Vec<bool> = watched.iter().map(|(part, _)| state.leaks.leak(part).is_some()).collect();
            state.leaks.observe(reading.at, &watched, Activity { working_agents: &working, user_away });
            for ((part, _), known) in watched.iter().zip(before) {
                if let Some(leak) = state.leaks.leak(part).filter(|_| !known) {
                    let usage = reading.usage.get(part);
                    let role = usage.and_then(|usage| usage.largest_role).map(|role| role.kind());
                    let provider = match part {
                        Part::Agent(agent) => report::reported_provider(&reading, agent),
                        _ => None,
                    };
                    let (part, growth_mb) = (part.kind(), leak.growth_kib / 1_024);
                    let (minutes, while_idle) = (leak.minutes, leak.while_idle);
                    tracing::warn!(
                        part,
                        provider,
                        role,
                        growth_mb,
                        minutes,
                        while_idle,
                        "A part of the app keeps growing."
                    );
                }
            }
            if let Some(history) = &mut state.history {
                history.add(reading.at, &sizes);
            }
        });
        if let Err(error) = sampled.await {
            tracing::debug!(error, "A memory sample failed.");
        }
    }

    pub async fn read(&self, hours: i64) -> Result<Value, String> {
        let names: HashMap<String, String> = agent_processes::agent_names(&self.host).into_iter().collect();
        let started_at = self.started_at;
        self.read_with(move |state, reading| {
            let (Some(history), leaks) = (&state.history, &state.leaks) else { return Value::Null };
            let total: u64 = reading.usage.values().map(|usage| usage.total.bytes).sum();
            let processes: u32 = reading.usage.values().map(|usage| usage.total.processes).sum();
            let mut parts: Vec<(&Part, &PartUsage)> = reading.usage.iter().collect();
            parts.sort_by(|a, b| b.1.total.bytes.cmp(&a.1.total.bytes).then_with(|| a.0.cmp(b.0)));
            let parts: Vec<Value> = parts
                .into_iter()
                .map(|(part, usage)| {
                    let hour_ago = reading.at - HOUR;
                    let before = (hour_ago >= started_at)
                        .then(|| history.size_at(&part.id(), hour_ago, 5 * SAMPLE_SECONDS))
                        .flatten();
                    let growth = before.map(|before| usage.total.bytes.cast_signed() - bytes(before).cast_signed());
                    json!({
                        "id": part.id(),
                        "kind": part.kind(),
                        "agents": usage.agents.iter().map(|id| json!({ "id": id, "name": names.get(id) })).collect::<Vec<_>>(),
                        "bytes": usage.total.bytes,
                        "processCount": usage.total.processes,
                        "roles": usage.roles.iter().map(|(role, amount)| amount_of("kind", role.kind(), amount)).collect::<Vec<_>>(),
                        "programs": programs(usage),
                        "hourChangeBytes": growth,
                        "possibleLeak": leaks.leak(part).map(|leak| json!({ "growthBytes": bytes(leak.growth_kib), "minutes": leak.minutes, "whileIdle": leak.while_idle })),
                    })
                })
                .collect();
            let chart = history.chart((reading.at - hours * HOUR).max(reading.at - KEPT_SECONDS));
            let series: Vec<Value> = chart
                .parts
                .iter()
                .map(|(id, sizes)| json!({ "id": id, "bytes": sizes.iter().map(|size| size.map(bytes)).collect::<Vec<_>>() }))
                .collect();
            json!({
                "at": reading.at * 1_000,
                "measure": MEASURE,
                "computerBytes": computer_bytes(),
                "bytes": total,
                "processCount": processes,
                "parts": parts,
                "history": { "at": chart.at.iter().map(|at| at * 1_000).collect::<Vec<_>>(), "parts": series },
            })
        })
        .await
    }

    pub async fn report(&self) -> Result<String, String> {
        let app = report::App { version: self.app_version.clone(), started_at: self.started_at };
        self.read_with(move |state, reading| report::write(&app, &reading, state.history.as_ref(), &state.leaks)).await
    }
}

fn return_unused_memory() {
    let Some(returned) = codebot_os::heap::return_unused_memory() else { return };
    let (before_mb, after_mb) = (returned.before_kib / 1_024, returned.after_kib / 1_024);
    if before_mb.saturating_sub(after_mb) >= LOGGED_RETURN_MB {
        tracing::info!(before_mb, after_mb, "The app gave unused memory back to the system.");
    }
}

fn amount_of(key: &str, name: &str, amount: &Amount) -> Value {
    json!({ key: name, "bytes": amount.bytes, "processCount": amount.processes })
}

fn programs(usage: &PartUsage) -> Vec<Value> {
    let mut programs: Vec<(&String, &Amount)> = usage.programs.iter().collect();
    programs.sort_by(|a, b| b.1.bytes.cmp(&a.1.bytes).then_with(|| a.0.cmp(b.0)));
    programs.into_iter().take(SHOWN_PROGRAMS).map(|(name, amount)| amount_of("name", name, amount)).collect()
}
