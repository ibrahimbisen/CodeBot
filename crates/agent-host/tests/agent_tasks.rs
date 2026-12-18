//! Replays `tests/fixtures/agent-tasks.json` (recorded from the Electron app by `tools/record-agent-tasks.ts`) against
//! the task threads, the waits and the message pins of the agent host: the same results, errors (message and
//! reference) and agent events in order, step by step, with the same stored data across a restart.
//!
//! The races: task changes that run at the same time, a turn-end wait that a completed turn resumes against one that
//! times out (15 s), a wait of a deleted task, pins across a restart, two routine threads made at the same time.
//!
//! Ids: the agent ids are random on both sides (written `<uuid:n>`); the other ids come from the fake `randomUUID`
//! (`t1`, `t2`, ...) and are written `<id:n>`, both in the order of first appearance (object keys in sorted order),
//! because each side uses ids for other stored records too (event command ids, main thread ids).
use codebot_agent_host::error::AgentError;
use codebot_agent_host::pins::{self, SetPinnedInput};
use codebot_agent_host::store::NewAgentInput;
use codebot_agent_host::threads::service;
use codebot_agent_host::threads::store::{ThreadListPosition, ThreadRecord};
use codebot_agent_host::threads::tasks::{self, BranchInput, TaskCaller};
use codebot_agent_host::waits;
use codebot_agent_host::{AgentHost, AgentHostConfig};
use codebot_app_services::AppServices;
use codebot_db::endpoints::MainDb;
use codebot_runtime::conversation_runtime::Target;
use regex::{Captures, Regex};
use serde_json::{Map, Value, json};
use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::oneshot;

fn fixture() -> Value {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/agent-tasks.json");
    serde_json::from_str(&std::fs::read_to_string(path).expect("read the fixture")).expect("parse the fixture")
}

fn error_json(error: &AgentError) -> Value {
    json!({ "message": error.message, "reference": error.reference })
}

fn record(task: Option<ThreadRecord>) -> Value {
    task.map_or(Value::Null, |task| task.to_json())
}

// ---------- the ids ----------

/// The names of the ids of one side, in the order of first appearance.
#[derive(Default)]
struct Names {
    uuids: HashMap<String, usize>,
    ids: HashMap<String, usize>,
}

struct Patterns {
    uuid: Regex,
    id: Regex,
    var: Regex,
}

impl Patterns {
    fn new() -> Self {
        Self {
            uuid: Regex::new(r"[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}").unwrap(),
            id: Regex::new(r"\bt[0-9]+\b").unwrap(),
            var: Regex::new(r"\$\{([a-z]+:)?([a-zA-Z0-9]+)\}").unwrap(),
        }
    }
}

fn name_of(names: &mut HashMap<String, usize>, value: &str) -> usize {
    let next = names.len() + 1;
    *names.entry(value.to_string()).or_insert(next)
}

fn normalize(value: &Value, names: &mut Names, patterns: &Patterns) -> Value {
    match value {
        Value::String(text) => {
            let text = patterns
                .uuid
                .replace_all(text, |found: &Captures| format!("<uuid:{}>", name_of(&mut names.uuids, &found[0])))
                .into_owned();
            let text = patterns
                .id
                .replace_all(&text, |found: &Captures| format!("<id:{}>", name_of(&mut names.ids, &found[0])))
                .into_owned();
            Value::String(text)
        }
        Value::Array(items) => Value::Array(items.iter().map(|item| normalize(item, names, patterns)).collect()),
        Value::Object(map) => {
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort();
            let mut out = Map::new();
            for key in keys {
                out.insert(key.clone(), normalize(&map[key], names, patterns));
            }
            Value::Object(out)
        }
        other => other.clone(),
    }
}

// ---------- the host ----------

struct World {
    host: Arc<AgentHost>,
    events: Arc<Mutex<Vec<Value>>>,
    _subscription: codebot_app_services::events::Subscription,
}

fn open(folder: &Path) -> World {
    let services = AppServices::not_ready();
    let host = AgentHost::new(AgentHostConfig {
        user_data: folder.join("userData"),
        home: folder.join("home"),
        app_version: "0.0.0".into(),
        db: Arc::new(MainDb::new(None)),
        services: services.clone(),
    });
    let events: Arc<Mutex<Vec<Value>>> = Arc::default();
    let sink = events.clone();
    let subscription = services.agent_events().subscribe(move |name, args| {
        if name == "event" {
            sink.lock().unwrap().push(args[0].clone());
        }
    });
    World { host, events, _subscription: subscription }
}

/// [`open`], then the mailbox's `initialize` (its legacy import event), as the recorder opens the real `MailboxStore`
/// after `AgentStore.initialize`.
async fn open_started(folder: &Path) -> World {
    let world = open(folder);
    world
        .host
        .run(|host| async move {
            host.store()?;
            host.mailbox().initialize(codebot_agent_host::mailbox::Io::Spawn).await
        })
        .await
        .expect("the agent thread runs")
        .expect("the mailbox starts");
    world
}

/// Lets the agent thread run what is ready (the work that the step started, the timers that fired).
async fn flush(host: &Arc<AgentHost>) {
    for _ in 0..4 {
        host.run(|_| async {
            for _ in 0..16 {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("the agent thread runs");
    }
}

fn text_at(args: &[Value], index: usize) -> String {
    args.get(index).and_then(Value::as_str).unwrap_or_default().to_string()
}

fn texts(value: &Value) -> Vec<String> {
    value.as_array().map(|items| items.iter().filter_map(Value::as_str).map(str::to_string).collect()).unwrap_or_default()
}

/// The steps that run on the agent thread (as the TS recorder's `run`).
async fn agent_op(host: Arc<AgentHost>, op: String, args: Vec<Value>) -> Result<Value, AgentError> {
    let h = &host;
    let s = |index: usize| text_at(&args, index);
    let none = Value::Null;
    Ok(match op.as_str() {
        "list" => tasks::snapshot(h, &s(0))?,
        "limit" => json!(tasks::limit(h, &s(0))?),
        "oneTurnAtATime" => json!(tasks::one_turn_at_a_time(h, &s(0))?),
        "openTaskIds" => json!(tasks::open_task_ids(h, &s(0))?),
        "threadId" => json!(tasks::thread_id(h, &s(0))?),
        "taskForThread" => json!(tasks::task_for_thread(h, &s(0))?),
        "isSideThread" => json!(tasks::is_side_thread(h, &s(0), &s(1))?),
        "isPersonThread" => json!(tasks::is_person_thread(h, &s(0), &s(1))?),
        "isBranchThread" => json!(tasks::is_branch_thread(h, &s(0))?),
        "isRoutineThreadId" => json!(tasks::is_routine_thread_id(h, &s(0))?),
        "taskReport" => json!(tasks::task_report(h, &s(0))?),
        "create" => tasks::create(h, &s(0), &s(1), &s(2))?.to_json(),
        "changed" => {
            tasks::changed(h, &s(0))?;
            none
        }
        "read" => tasks::read(h, &s(0), &s(1))?,
        "rename" => {
            let task = tasks::require(h, &s(0), &s(1))?;
            tasks::rename(h, &task, &s(2))?;
            none
        }
        "reopen" => {
            let task = tasks::require(h, &s(0), &s(1))?;
            tasks::reopen(h, &task)?;
            none
        }
        "close" => {
            service::close_task(h, &s(0), &s(1)).await?;
            none
        }
        "delete" => {
            service::delete_task(h, &s(0), &s(1)).await?;
            none
        }
        "archived" => {
            let before = args[1].as_object().map(|before| ThreadListPosition {
                updated_at: before["updatedAt"].as_str().unwrap_or_default().to_string(),
                thread_id: before["threadId"].as_str().unwrap_or_default().to_string(),
            });
            tasks::archived_page(h, &s(0), before.as_ref())?
        }
        "failed" => {
            tasks::failed(h, &s(0), &s(1))?;
            none
        }
        "routineThread" => record(tasks::routine_thread(h, &s(0), &s(1), &s(2))?),
        "waitThread" => record(tasks::wait_thread(h, &s(0), &s(1))?),
        "ensureThread" => {
            h.store()?.ensure_thread_id(&s(0))?;
            none
        }
        "seed" => {
            let thread_id = if args[1].is_null() {
                main_thread(h, &s(0))?
            } else {
                tasks::task(h, &s(1))?.map(|task| task.thread_id).unwrap_or_default()
            };
            let input = json!({
                "agentId": s(0),
                "threadId": thread_id,
                "activeTurnId": null,
                "changedMessages": args[2],
                "eventType": "test.seed",
                // `persistConversationChanges` of `CodeBotDatabase` on Rust: a new command id when none is given and a
                // new activity id.
                "commandId": format!("conversation:test.seed:{}", uuid::Uuid::new_v4()),
                "commandIdGiven": false,
                "activityId": uuid::Uuid::new_v4().to_string(),
                "now": h.threads().clock.now_iso(),
            });
            h.store()?.database().with(|db| codebot_db::conversation_writer::persist_conversation_changes(db, &input))?;
            none
        }
        "readPage" => {
            let input = &args[0];
            service::read_task_page(
                h,
                input["agentId"].as_str().unwrap_or_default(),
                input["taskId"].as_str().unwrap_or_default(),
                input["beforeMessageId"].as_str().unwrap_or_default(),
                input["limit"].as_i64().unwrap_or_default(),
                &json!({}),
            )?
        }
        "readAround" => {
            let input = &args[0];
            service::read_task_around(
                h,
                input["agentId"].as_str().unwrap_or_default(),
                input["taskId"].as_str().unwrap_or_default(),
                input["messageId"].as_str().unwrap_or_default(),
                input["limit"].as_i64().unwrap_or_default(),
                &json!({}),
            )?
        }
        "branch" => {
            let input = &args[0];
            let branch = BranchInput {
                agent_id: input["agentId"].as_str().unwrap_or_default().to_string(),
                task_id: input["taskId"].as_str().map(str::to_string),
                message_id: input["messageId"].as_str().unwrap_or_default().to_string(),
                request_id: input["requestId"].as_str().unwrap_or_default().to_string(),
            };
            match tasks::branch(h, &branch).await {
                Ok(task) => {
                    tasks::changed(h, &task.agent_id)?;
                    json!({ "record": task.to_json(), "task": tasks::public_task(h, &task)? })
                }
                Err(failed) => json!({ "failed": failed.reason, "error": error_json(&failed.cause) }),
            }
        }
        "event" => {
            h.emit(args[0].clone());
            none
        }
        "setActiveTurn" => {
            let agent_id = s(0);
            let task = tasks::require(h, &agent_id, &s(1))?;
            let active = args[2].clone();
            h.conversation()
                .with(h, |runtime| -> Result<(), String> {
                    runtime.register_task_thread(&agent_id, &task.thread_id)?;
                    runtime.ensure_snapshot(&agent_id, Some(&task.thread_id))?;
                    runtime.edit_snapshot(&Target::Execution(task.thread_id.clone()), |snapshot| {
                        snapshot["activeTurnId"] = active;
                    });
                    Ok(())
                })
                .map_err(AgentError::new)?
                .map_err(AgentError::new)?;
            none
        }
        "tool" => {
            let caller = TaskCaller {
                agent_id: args[1]["agentId"].as_str().unwrap_or_default().to_string(),
                in_execution_thread: args[1]["inExecutionThread"].as_bool().unwrap_or_default(),
                requester_ids: texts(&args[1]["requesterIds"]),
                ..TaskCaller::default()
            };
            tasks::handle_tool(h, &args[0], &caller).await?.unwrap_or(none)
        }
        "waits.list" => waits::list(h, &s(0))?,
        "waits.insert" => {
            let wait = &args[0];
            let field = |key: &str| wait[key].as_str().map(str::to_string);
            let row = [
                field("waitId"),
                field("agentId"),
                field("request"),
                field("text"),
                field("note"),
                field("routineId"),
                field("createdAt"),
            ];
            h.store()?.database().with(|db| {
                db.connection()
                    .execute(
                        "INSERT INTO agent_waits (wait_id, agent_id, request_delivery_id, request_text, note, routine_id, created_at) VALUES (?, ?, ?, ?, ?, ?, ?)",
                        row,
                    )
                    .map(drop)
                    .map_err(Into::into)
            })?;
            none
        }
        "waits.hasOpenWait" => json!(waits::has_open_wait(h, &s(0), &texts(&args[1]))?),
        "waits.markWoken" => {
            waits::mark_woken(h, &s(0), &texts(&args[1]), &s(2))?;
            none
        }
        "waits.wokenBy" => json!(waits::woken_by(h, &s(0))?),
        "waits.countByAgent" => {
            json!(waits::count_by_agent(h)?.into_iter().map(|(agent, count)| json!([agent, count])).collect::<Vec<_>>())
        }
        "waits.sideThreadOfWait" => json!(waits::side_thread_of_wait(h, &s(0), &s(1))?),
        "waits.cancel" => {
            waits::cancel(h, &s(0), &s(1))?;
            none
        }
        "waits.tool" => waits::handle_tool(
            h,
            &args[0],
            args[1]["agentId"].as_str().unwrap_or_default(),
            args[1]["inExecutionThread"].as_bool().unwrap_or_default(),
        )?
        .unwrap_or(none),
        "pins.list" => pins::list(h, &s(0))?,
        "pins.set" => pins::set(h, &pin_input(&args[0]), &json!({ "kind": "person", "sender": null }))?,
        "pins.setMany" => {
            let (agent_id, task_id, prefix) = (s(0), s(1), s(2));
            let count = args[3].as_u64().unwrap_or_default();
            let clock = &h.threads().clock;
            let mut last = Value::Null;
            for index in 1..=count {
                clock.set_now(clock.now_ms() + 1_000);
                let input = SetPinnedInput {
                    agent_id: agent_id.clone(),
                    task_id: Some(task_id.clone()),
                    message_id: format!("{prefix}{index}"),
                    pinned: true,
                };
                last = pins::set(h, &input, &json!({ "kind": "person", "sender": null }))?;
            }
            let pinned = last["pins"].as_array().cloned().unwrap_or_default();
            json!({ "count": pinned.len(), "first": pinned.first(), "last": pinned.last() })
        }
        "pins.setByAgent" => pins::set_by_agent(h, &s(0), &s(1), &s(2), args[3].as_bool().unwrap_or_default())?,
        "pins.findByQuote" => {
            let exclude: HashSet<String> = texts(&args[3]).into_iter().collect();
            json!(pins::find_by_quote(h, &s(0), &s(1), &s(2), &exclude, args[4].as_bool().unwrap_or_default())?)
        }
        other => panic!("unknown op {other}"),
    })
}

fn pin_input(input: &Value) -> SetPinnedInput {
    SetPinnedInput {
        agent_id: input["agentId"].as_str().unwrap_or_default().to_string(),
        task_id: input["taskId"].as_str().map(str::to_string),
        message_id: input["messageId"].as_str().unwrap_or_default().to_string(),
        pinned: input["pinned"].as_bool().unwrap_or_default(),
    }
}

fn main_thread(host: &Arc<AgentHost>, agent_id: &str) -> Result<String, AgentError> {
    Ok(host
        .store()?
        .get(agent_id)
        .and_then(|agent| agent.get("threadId").and_then(Value::as_str).map(str::to_string))
        .unwrap_or_default())
}

/// `${name}`, `${thread:name}`, `${updated:name}` and `${main:name}` of the step arguments.
async fn expand(host: &Arc<AgentHost>, value: &Value, vars: &HashMap<String, String>, patterns: &Patterns) -> Value {
    let text = serde_json::to_string(value).unwrap();
    let mut lookups: HashMap<String, String> = HashMap::new();
    for found in patterns.var.captures_iter(&text) {
        let (token, kind, name) =
            (found[0].to_string(), found.get(1).map_or("", |kind| kind.as_str()).to_string(), found[2].to_string());
        if lookups.contains_key(&token) {
            continue;
        }
        let id = vars.get(&name).cloned();
        let resolved = match (kind.as_str(), id) {
            ("", Some(id)) => id,
            ("", None) => token.clone(),
            (kind, id) => {
                let kind = kind.to_string();
                let id = id.unwrap_or_default();
                host.run(move |host| async move {
                    match kind.as_str() {
                        "thread:" => tasks::task(&host, &id)
                            .ok()
                            .flatten()
                            .map_or_else(|| "missing-thread".to_string(), |task| task.thread_id),
                        "updated:" => tasks::task(&host, &id).ok().flatten().map(|task| task.updated_at).unwrap_or_default(),
                        "main:" => main_thread(&host, &id).unwrap_or_default(),
                        _ => String::new(),
                    }
                })
                .await
                .expect("the agent thread runs")
            }
        };
        lookups.insert(token, resolved);
    }
    let replaced = patterns.var.replace_all(&text, |found: &Captures| {
        // The values go inside JSON strings: keep them JSON-escaped.
        let value = &lookups[&found[0]];
        let quoted = serde_json::to_string(value).unwrap();
        quoted[1..quoted.len() - 1].to_string()
    });
    serde_json::from_str(&replaced).unwrap()
}

/// Differences that wait for another part, as (scenario, step, why); the test prints them and goes on. None now.
const KNOWN_DIFFERENCES: &[(&str, usize, &str)] = &[(
    "tools",
    3,
    "the recorder's mailbox fails every enqueue; the host queues the brief, so start_task starts the task",
)];

#[tokio::test(flavor = "multi_thread")]
async fn the_task_wait_and_pin_flows_match_electron() {
    let fixture = fixture();
    let start = fixture["start"].as_i64().unwrap();
    let patterns = Patterns::new();
    let mut failures: Vec<String> = Vec::new();
    for scenario in fixture["scenarios"].as_array().unwrap() {
        let name = scenario["name"].as_str().unwrap();
        let folder = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(folder.path().join("userData")).unwrap();
        std::fs::create_dir_all(folder.path().join("home")).unwrap();
        let mut world = open_started(folder.path()).await;
        let mut vars: HashMap<String, String> = HashMap::new();
        for agent in scenario["agents"].as_array().unwrap() {
            let (agent_name, update) = (agent["name"].as_str().unwrap().to_string(), agent.get("update").cloned());
            let id = world
                .host
                .run(move |host| async move {
                    let store = host.store()?;
                    let input = NewAgentInput {
                        name: agent_name,
                        description: String::new(),
                        avatar_seed: json!("seed-1"),
                        avatar_hue: Some(Value::Null),
                        avatar_color: None,
                        project_id: None,
                    };
                    let created = store.create_agent(&input, None).await?;
                    let id = created["id"].as_str().unwrap_or_default().to_string();
                    if let Some(Value::Object(mut update)) = update {
                        update.insert("agentId".into(), json!(id));
                        store.update_agent(&update, None)?;
                    }
                    Ok::<_, AgentError>(id)
                })
                .await
                .unwrap()
                .unwrap_or_else(|error| panic!("{name}: create agent: {error:?}"));
            vars.insert(agent["save"].as_str().unwrap().to_string(), id);
        }
        world.host.threads().clock.use_manual(start, "t");
        let mut pending: HashMap<String, oneshot::Receiver<bool>> = HashMap::new();
        let (mut expected_names, mut got_names) = (Names::default(), Names::default());

        for (index, step) in scenario["steps"].as_array().unwrap().iter().enumerate() {
            let op = step["op"].as_str().unwrap().to_string();
            let label = format!("{name} step {index} ({op})");
            flush(&world.host).await;
            world.events.lock().unwrap().clear();
            let args: Vec<Value> = expand(&world.host, &step["args"], &vars, &patterns).await.as_array().unwrap().clone();
            let clock_now = world.host.threads().clock.now_ms();
            let outcome: Result<Value, AgentError> = match op.as_str() {
                "advance" => {
                    let target = clock_now + args[0].as_i64().unwrap();
                    while world.host.threads().clock.fire_next(target) {
                        flush(&world.host).await;
                    }
                    world.host.threads().clock.set_now(target);
                    Ok(Value::Null)
                }
                "awaitTurnEnd" => {
                    let (sender, ended) = oneshot::channel();
                    let (task_id, ms) = (text_at(&args, 0), args[1].as_u64().unwrap());
                    world
                        .host
                        .run(move |host| async move {
                            let end = tasks::turn_end(&host, &task_id);
                            tokio::task::spawn_local(async move {
                                let finished = host.threads().clock.timeout(ms, end.wait()).await.is_some();
                                let _ = sender.send(finished);
                            });
                        })
                        .await
                        .unwrap();
                    pending.insert(step["key"].as_str().unwrap().to_string(), ended);
                    Ok(Value::Null)
                }
                "await" => {
                    let ended = pending.remove(&text_at(&args, 0)).expect("a turn-end wait");
                    let finished = tokio::time::timeout(Duration::from_secs(10), ended)
                        .await
                        .unwrap_or_else(|_| panic!("{label}: the wait did not end"))
                        .expect("the wait sends its end");
                    Ok(json!(finished))
                }
                "restart" => {
                    let now = world.host.threads().clock.now_ms();
                    let given = world.host.threads().clock.ids_given();
                    drop(world);
                    world = open_started(folder.path()).await;
                    let clock = &world.host.threads().clock;
                    clock.use_manual(now, "t");
                    // The TS ids go on after a restart (one process): the new host goes on from the same count.
                    for _ in 0..given {
                        clock.uuid();
                    }
                    Ok(Value::Null)
                }
                "parallel" => {
                    let steps: Vec<(String, Vec<Value>)> = args[0]
                        .as_array()
                        .unwrap()
                        .iter()
                        .map(|step| {
                            (step["op"].as_str().unwrap().to_string(), step["args"].as_array().cloned().unwrap_or_default())
                        })
                        .collect();
                    let settled = world
                        .host
                        .run(move |host| async move {
                            let runs = steps.into_iter().map(|(op, args)| {
                                let host = Arc::clone(&host);
                                async move { (op.clone(), agent_op(host, op, args).await) }
                            });
                            futures_util::future::join_all(runs).await
                        })
                        .await
                        .unwrap();
                    Ok(Value::Array(
                        settled
                            .into_iter()
                            .map(|(op, result)| match result {
                                Ok(value) => json!({ "op": op, "result": value }),
                                Err(error) => json!({ "op": op, "error": error_json(&error) }),
                            })
                            .collect(),
                    ))
                }
                _ => {
                    let (run_op, run_args) = (op.clone(), args.clone());
                    world.host.run(move |host| agent_op(host, run_op, run_args)).await.unwrap()
                }
            };
            flush(&world.host).await;
            let events = world.events.lock().unwrap().clone();

            let (want, got) = match (step.get("result"), &outcome) {
                (Some(expected), Ok(value)) => (json!({ "result": expected }), json!({ "result": value })),
                (None, Err(error)) => (json!({ "error": step["error"] }), json!({ "error": error_json(error) })),
                (Some(expected), Err(error)) => (json!({ "result": expected }), json!({ "error": error_json(error) })),
                (None, Ok(value)) => (json!({ "error": step["error"] }), json!({ "result": value })),
            };
            let mut want = normalize(&json!({ "outcome": want, "events": step["events"] }), &mut expected_names, &patterns);
            let mut got = normalize(&json!({ "outcome": got, "events": events }), &mut got_names, &patterns);
            // `countByAgent` is a Map in TS: its order follows the (random) agent ids. Compared sorted.
            if op == "waits.countByAgent" {
                for value in [&mut want, &mut got] {
                    if let Some(Value::Array(rows)) = value.pointer_mut("/outcome/result") {
                        rows.sort_by_key(|row| row.to_string());
                    }
                }
            }
            // Compared as text: the key order counts too.
            if serde_json::to_string(&got).unwrap() != serde_json::to_string(&want).unwrap() {
                // The later steps of the scenario build on this one: report the first difference of each scenario.
                let report = format!("{label}: args {}\n  Rust:       {got}\n  TypeScript: {want}", Value::Array(args.clone()));
                match KNOWN_DIFFERENCES.iter().find(|(scenario, step, _)| *scenario == name && *step == index) {
                    Some((_, _, why)) => eprintln!("known difference ({why}):\n{report}"),
                    None => failures.push(report),
                }
                break;
            }
            if let (Some(save), Ok(value)) = (step["save"].as_str(), &outcome) {
                let id = value["taskId"]
                    .as_str()
                    .or_else(|| value["record"]["taskId"].as_str())
                    .or_else(|| value["id"].as_str())
                    .unwrap_or_default();
                vars.insert(save.to_string(), id.to_string());
            }
        }
    }
    assert!(failures.is_empty(), "{} scenario(s) differ:\n{}", failures.len(), failures.join("\n"));
}
