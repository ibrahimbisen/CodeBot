//! Replays `tests/fixtures/tools-router.json` (recorded from the TypeScript `CodeBotToolRouter.handle` by
//! `tools/record-tools.ts`) against the Rust router: the same fakes, built from each scenario's state, must give the
//! same responses and the same side effects.
use codebot_agent_host::tools::client::ToolClient;
use codebot_agent_host::tools::dispatch::{self, Cx};
use codebot_agent_host::tools::env::{Fut, Res, ToolEnv, ready};
use codebot_agent_host::tools::request::{ToolRequest, id_json};
use codebot_agent_host::tools::state::RouterState;
use codebot_runtime::agent_client::{RequestId, ServerRequest};
use codebot_runtime::tool_catalog::Gate;
use codebot_runtime::tools::ToolError;
use serde_json::{Value, json};
use std::cell::{Cell, RefCell};
use tokio_util::sync::CancellationToken;

const NOW_MS: f64 = 1_780_315_200_250.0;
const FEATURES: [&str; 6] = ["routines", "channels", "marketplace", "chatApps", "computerUse", "remoteDesktop"];
const ROUTINE_TOOLS: [&str; 7] = [
    "list_routines",
    "create_routine",
    "create_webhook_routine",
    "update_webhook_routine",
    "update_routine",
    "delete_routine",
    "test_routine",
];
const MEMORY_TOOLS: [&str; 5] = ["search_memories", "list_memories", "set_memory_inclusion", "remember", "forget_memory"];
const WAIT_TOOLS: [&str; 3] = ["await_event", "close_wait", "list_waits"];
const TASK_TOOLS: [&str; 3] = ["start_task", "message_task", "close_task"];

/// The answer of a tool family that the chain hands a call to.
fn family_answer(tool: &str) -> Value {
    json!({ "success": true, "contentItems": [{ "type": "inputText", "text": format!("family:{tool}") }] })
}

struct FakeEnv {
    state: Value,
    uuid: String,
    effects: RefCell<Vec<Value>>,
    routines_changed: Cell<bool>,
}

impl FakeEnv {
    fn log(&self, entry: Value) {
        self.effects.borrow_mut().push(entry);
    }

    fn map_get(&self, key: &str, name: &str) -> Option<&Value> {
        self.state.get(key).and_then(|map| map.get(name)).filter(|value| !value.is_null())
    }

    fn surface(&self, name: &str, args: Vec<Value>) -> Res<()> {
        if let Some(message) = self.state.get("surfaceThrows").and_then(Value::as_str) {
            return Err(ToolError::failed(message));
        }
        let mut entry = vec![json!(name)];
        entry.extend(args);
        self.log(Value::Array(entry));
        Ok(())
    }

    fn agents(&self) -> Vec<Value> {
        self.state.get("agents").and_then(Value::as_array).cloned().unwrap_or_default()
    }

    fn mcp(&self) -> Option<Vec<Value>> {
        self.state.get("mcpServers").and_then(Value::as_array).cloned()
    }

    fn list(&self, key: &str) -> Vec<Value> {
        self.state.get(key).and_then(Value::as_array).cloned().unwrap_or_default()
    }

    fn listed(&self, key: &str, item: &str) -> bool {
        self.list(key).contains(&json!(item))
    }

    fn family(&self, tool: &str) -> Value {
        self.log(json!(["family", tool]));
        family_answer(tool)
    }
}

impl ToolEnv for FakeEnv {
    fn now_ms(&self) -> f64 {
        NOW_MS
    }
    fn random_uuid(&self) -> String {
        self.uuid.clone()
    }
    fn gate(&self) -> Gate {
        let off: Vec<&str> = self
            .state
            .get("featuresOff")
            .and_then(Value::as_array)
            .map(|off| off.iter().filter_map(Value::as_str).collect())
            .unwrap_or_default();
        Gate {
            features: FEATURES.iter().map(|feature| ((*feature).to_string(), !off.contains(feature))).collect(),
            browser: self.state.get("browser") != Some(&json!(false)),
            ..Gate::default()
        }
    }
    fn emit_error(&self, code: &str, error: &ToolError, _agent_id: Option<&str>) {
        self.log(json!(["emitError", code, error.message()]));
    }
    fn redact_text(&self, text: &str) -> String {
        text.to_string()
    }
    fn redact_mcp(&self, text: &str) -> String {
        regex::Regex::new(r"mcp-secret-\d+").expect("pattern").replace_all(text, "[mcp]").into_owned()
    }
    fn agent_for_thread(&self, thread_id: &str) -> Res<Option<String>> {
        Ok(self.map_get("threads", thread_id).and_then(Value::as_str).map(str::to_string))
    }
    fn public_thread_id(&self, _agent_id: &str, thread_id: &str) -> Res<String> {
        Ok(self.map_get("public", thread_id).and_then(Value::as_str).unwrap_or(thread_id).to_string())
    }
    fn history_scope(&self, thread_id: &str, _client: &dyn ToolClient) -> Res<Option<(String, String)>> {
        Ok(self.map_get("scopes", thread_id).map(|scope| {
            (scope[0].as_str().unwrap_or_default().to_string(), scope[1].as_str().unwrap_or_default().to_string())
        }))
    }
    fn codex_subagent_parent(&self, child_thread_id: &str) -> Res<Option<Value>> {
        Ok(self.map_get("subagentParents", child_thread_id).cloned())
    }
    fn store_list(&self) -> Res<Vec<Value>> {
        Ok(self.agents())
    }
    fn agent_defaults(&self) -> Res<Value> {
        Ok(self.state.get("defaults").cloned().unwrap_or(json!({ "quickAcknowledgement": false, "planStartAfterMs": null })))
    }
    fn list_agents(&self) -> Res<Vec<Value>> {
        Ok(self.agents())
    }
    fn channel_for_thread(&self, thread_id: &str) -> Res<Option<String>> {
        Ok(self.map_get("channels", thread_id).and_then(Value::as_str).map(str::to_string))
    }
    fn link_for_thread(&self, thread_id: &str) -> Res<Option<Value>> {
        Ok(self.listed("links", thread_id).then(|| {
            let mut link = json!({ "linkId": "link-1", "threadId": thread_id });
            if let Some(agent) = self.state.get("linkAgent") {
                link["agentId"] = agent.clone();
            }
            link
        }))
    }
    fn is_execution_thread(&self, thread_id: &str) -> Res<bool> {
        Ok(self.listed("executionThreads", thread_id))
    }
    fn find_deliveries_by_turn(&self, _agent_id: &str, _turn_id: &str) -> Res<Vec<Value>> {
        Ok(self.list("deliveries"))
    }
    fn sender_member(&self, message_id: &str) -> Res<Option<Value>> {
        Ok(self.map_get("members", message_id).cloned())
    }
    fn requester_ids(&self, message_id: &str) -> Res<Vec<String>> {
        Ok(self
            .map_get("requesterIds", message_id)
            .and_then(Value::as_array)
            .map(|ids| ids.iter().filter_map(Value::as_str).map(str::to_string).collect())
            .unwrap_or_default())
    }
    fn open_teammate_request_ids(&self, _agent_id: &str, _turn_id: &str) -> Res<Vec<String>> {
        Ok(self.list("openTeammateRequests").iter().filter_map(Value::as_str).map(str::to_string).collect())
    }
    fn turn_serves_external_chat(&self, _agent_id: &str, _turn_id: &str) -> Res<bool> {
        Ok(self.state.get("servesExternalChat") == Some(&json!(true)))
    }
    fn answers_messaging_request(&self, _agent_id: &str, _turn_id: &str) -> Res<bool> {
        Ok(self.state.get("answersMessaging") == Some(&json!(true)))
    }
    fn remote_person(&self, person_id: &str) -> Res<bool> {
        Ok(self.listed("remotePeople", person_id))
    }
    fn channel_exists(&self, channel_id: &str) -> Res<bool> {
        Ok(self.state.get("channelRecords").and_then(|records| records.get(channel_id)).is_some())
    }
    fn channel_get(&self, channel_id: &str) -> Res<Value> {
        Ok(self.state.get("channelRecords").and_then(|records| records.get(channel_id)).cloned().unwrap_or(Value::Null))
    }
    fn channel_tool<'a>(
        &'a self,
        channel_id: &'a str,
        _agent_id: &'a str,
        _turn_id: &'a str,
        _call_id: &'a str,
        tool: &'a str,
        arguments: &'a Value,
    ) -> Fut<'a, Value> {
        self.log(json!(["channelTool", channel_id, tool, arguments]));
        ready(Ok(self.state.get("channelToolResult").cloned().unwrap_or(json!({ "accepted": true }))))
    }
    fn handoff_targets(&self, archived: bool) -> Res<Vec<Value>> {
        self.log(json!(["handoffTargets", archived]));
        Ok(self.list("handoffTargets"))
    }
    fn requested_by_local_person<'a>(&'a self, _: &'a str, _: &'a str, _: &'a str) -> Fut<'a, bool> {
        ready(Ok(self.state.get("localPerson") == Some(&json!(true))))
    }
    fn channel_handoff<'a>(&'a self, input: &'a Value) -> Fut<'a, Value> {
        self.log(json!(["handoff", input]));
        ready(Ok(json!({ "id": input["channelId"], "name": "Channel", "extra": 1 })))
    }
    fn routine_run_part<'a>(&'a self, _: &'a str, _: &'a str, _: &'a str) -> Fut<'a, Option<Value>> {
        ready(match self.state.get("runPart") {
            Some(Value::String(fail)) if fail == "fail" => Err(ToolError::failed("no run")),
            Some(Value::Null) | None => Ok(None),
            Some(part) => Ok(Some(part.clone())),
        })
    }
    fn is_person_thread(&self, _agent_id: &str, thread_id: &str) -> Res<bool> {
        Ok(self.listed("personThreads", thread_id))
    }
    fn is_side_thread(&self, _agent_id: &str, task_id: &str) -> Res<bool> {
        Ok(self.listed("sideTasks", task_id))
    }
    fn is_routine_thread(&self, task_id: &str) -> Res<bool> {
        Ok(self.listed("routineTasks", task_id))
    }
    fn tasks_handle_tool<'a>(&'a self, params: &'a Value, caller: &'a Value) -> Fut<'a, Option<Value>> {
        let tool = params["tool"].as_str().unwrap_or_default();
        if !TASK_TOOLS.contains(&tool) {
            return ready(Ok(None));
        }
        self.log(json!(["tasks", caller]));
        ready(Ok(Some(self.state.get("taskResult").cloned().unwrap_or_else(|| family_answer(tool)))))
    }
    fn waits_handle_tool(&self, params: &Value, caller: &Value) -> Res<Option<Value>> {
        let tool = params["tool"].as_str().unwrap_or_default();
        if !WAIT_TOOLS.contains(&tool) {
            return Ok(None);
        }
        self.log(json!(["waits", caller]));
        Ok(Some(family_answer(tool)))
    }
    fn routines_list_for(&self, _agent_id: &str) -> Res<Vec<Value>> {
        if self.routines_changed.get() && self.state.get("routinesAfter").is_some() {
            return Ok(self.list("routinesAfter"));
        }
        Ok(self.list("routines"))
    }
    fn routines_handle_tool<'a>(
        &'a self,
        params: &'a Value,
        _agent_id: &'a str,
        requested_by_person: &'a dyn Fn() -> Res<bool>,
    ) -> Fut<'a, Option<Value>> {
        let tool = params["tool"].as_str().unwrap_or_default();
        if !ROUTINE_TOOLS.contains(&tool) {
            return ready(Ok(None));
        }
        self.routines_changed.set(true);
        let requested = match requested_by_person() {
            Ok(requested) => requested,
            Err(error) => return ready(Err(error)),
        };
        self.log(json!(["routines.handleTool", tool, requested]));
        ready(Ok(Some(self.state.get("routineResult").cloned().unwrap_or_else(|| family_answer(tool)))))
    }
    fn resume_after_run_pause(&self, pause: &Value, _params: &Value) -> Res<String> {
        self.log(json!(["resumeAfterRunPause", pause]));
        Ok(self.state.get("resumeResult").and_then(Value::as_str).unwrap_or("resumed").to_string())
    }
    fn note_paused_by_run(&self, agent_id: &str, routine_id: &str, scheduled_for: &str) -> Res<()> {
        self.log(json!(["notePausedByRun", agent_id, routine_id, scheduled_for]));
        Ok(())
    }
    fn memories_handle_tool(&self, params: &Value, _agent_id: &str, _turn_unfinished: bool) -> Res<Option<Value>> {
        let tool = params["tool"].as_str().unwrap_or_default();
        Ok(MEMORY_TOOLS.contains(&tool).then(|| self.family(tool)))
    }
    fn search_web<'a>(&'a self, _agent_id: &'a str, query: &'a str) -> Fut<'a, String> {
        ready(Ok(format!("answer:{query}")))
    }
    fn request_new_chat(&self, agent_id: &str) -> Res<()> {
        self.log(json!(["requestNewChat", agent_id]));
        Ok(())
    }
    fn request_no_update<'a>(&'a self, agent_id: &'a str, thread_id: &'a str, turn_id: &'a str, channel_run: bool) -> Fut<'a, Option<String>> {
        self.log(json!(["requestNoUpdate", agent_id, thread_id, turn_id, channel_run]));
        ready(Ok(self.state.get("noUpdate").and_then(Value::as_str).map(str::to_string)))
    }
    fn report_routine_failure<'a>(&'a self, agent_id: &'a str, turn_id: &'a str, reason: &'a str, channel_run: bool) -> Fut<'a, bool> {
        self.log(json!(["reportRoutineFailure", agent_id, turn_id, reason, channel_run]));
        ready(Ok(self.state.get("reportFailure") == Some(&json!(true))))
    }
    fn turn_unfinished(&self, _turn_id: &str) -> Res<bool> {
        Ok(false)
    }
    fn started_task(&self, turn_id: &str) -> Res<()> {
        self.log(json!(["startedTask", turn_id]));
        Ok(())
    }
    fn crm_agent_visible_to_members(&self, _agent_id: &str) -> Res<bool> {
        Ok(self.state.get("crmVisible") != Some(&json!(false)))
    }
    fn codebot_tool<'a>(&'a self, _: &'a dyn ToolClient, _: &'a ToolRequest, params: &'a Value, _: &'a str) -> Fut<'a, Value> {
        ready(Ok(self.family(params["tool"].as_str().unwrap_or_default())))
    }
    fn unresolved_deliveries(&self) -> Res<Vec<Value>> {
        Ok(self.list("unresolved"))
    }
    fn list_queue(&self, agent_id: &str) -> Res<Value> {
        Ok(json!({ "deliveries": self.map_get("queues", agent_id).cloned().unwrap_or(json!([])) }))
    }
    fn waits_count_by_agent(&self) -> Res<Vec<(String, i64)>> {
        Ok(self
            .state
            .get("openWaits")
            .and_then(Value::as_object)
            .map(|counts| counts.iter().map(|(agent, count)| (agent.clone(), count.as_i64().unwrap_or_default())).collect())
            .unwrap_or_default())
    }
    fn runs_turn(&self, agent_id: &str) -> Res<bool> {
        Ok(self.listed("runsTurn", agent_id))
    }
    fn working_snapshot(&self, agent_id: &str) -> Res<Option<Value>> {
        Ok(self.map_get("working", agent_id).cloned())
    }
    fn working_channel_snapshots(&self, agent_id: &str) -> Res<Vec<Value>> {
        Ok(self.map_get("channelWorking", agent_id).and_then(Value::as_array).cloned().unwrap_or_default())
    }
    fn turn_activity(&self, agent_id: &str, turn_id: Option<&str>) -> Res<(Option<f64>, Option<f64>)> {
        self.log(json!(["turnActivity", agent_id, turn_id]));
        let activity = self.map_get("activity", agent_id).cloned().unwrap_or(Value::Null);
        Ok((activity["startedAt"].as_f64(), activity["lastEventAt"].as_f64()))
    }
    fn waits_for(&self, agent_id: &str) -> Res<Vec<Value>> {
        Ok(self.map_get("waitsFor", agent_id).and_then(Value::as_array).cloned().unwrap_or_default())
    }
    fn set_reaction<'a>(&'a self, agent_id: &'a str, delivery_id: &'a str, actor: &'a Value, emoji: &'a str) -> Fut<'a, ()> {
        self.log(json!(["setReaction", agent_id, delivery_id, actor, emoji]));
        ready(if self.state.get("reactionFails") == Some(&json!(true)) {
            Err(ToolError::failed("reaction failed"))
        } else {
            Ok(())
        })
    }
    fn ensure_snapshot(&self, agent_id: &str, thread_id: &str) -> Res<Value> {
        self.log(json!(["ensureSnapshot", agent_id, thread_id]));
        Ok(json!({ "agentId": agent_id, "threadId": thread_id, "messages": [] }))
    }
    fn sync_mailbox_messages(&self, snapshot: &Value) -> Res<Value> {
        self.log(json!(["syncMailboxMessages", snapshot["threadId"]]));
        let mut synced = snapshot.clone();
        synced["synced"] = json!(true);
        Ok(synced)
    }
    fn emit_conversation(&self, snapshot: &Value) -> Res<()> {
        self.log(json!(["emitConversation", snapshot]));
        Ok(())
    }
    fn pins_find_by_quote(&self, _agent_id: &str, thread_id: &str, quote: &str, exclude: &[String], pinned: bool) -> Res<Option<Value>> {
        self.log(json!(["findByQuote", thread_id, quote, exclude, pinned]));
        Ok(self.state.get("quoteMatch").cloned())
    }
    fn pins_set_by_agent<'a>(&'a self, input: &'a Value) -> Fut<'a, Value> {
        self.log(json!(["setByAgent", input]));
        ready(Ok(self.state.get("pinResult").cloned().unwrap_or(json!({ "snapshot": { "pins": [] } }))))
    }
    fn person_agent_level(&self, person_id: &str, agent_id: &str) -> Res<String> {
        Ok(self
            .map_get("levels", person_id)
            .and_then(|levels| levels.get(agent_id))
            .and_then(Value::as_str)
            .unwrap_or("none")
            .to_string())
    }
    fn task_for_thread(&self, thread_id: &str) -> Res<Option<String>> {
        Ok(self.map_get("tasks", thread_id).and_then(Value::as_str).map(str::to_string))
    }
    fn task_has(&self, agent_id: &str, task_id: &str) -> Res<bool> {
        Ok(self.map_get("agentTasks", agent_id).and_then(Value::as_array).is_some_and(|tasks| tasks.contains(&json!(task_id))))
    }
    fn task_require(&self, _agent_id: &str, task_id: &str) -> Res<Value> {
        Ok(json!({ "id": task_id, "threadId": format!("task-thread-{task_id}") }))
    }
    fn mcp_servers_list(&self) -> Res<Option<Vec<Value>>> {
        Ok(self.mcp())
    }
    fn mcp_servers_for_agent(&self, agent_id: &str) -> Res<Option<Vec<Value>>> {
        Ok(self.mcp().map(|configs| {
            configs
                .into_iter()
                .filter(|config| match config.get("agents").and_then(Value::as_array) {
                    Some(agents) => agents.contains(&json!(agent_id)),
                    None => true,
                })
                .collect()
        }))
    }
    fn search_sign_ins<'a>(&'a self, _agent_id: &'a str, _params: &'a Value) -> Fut<'a, Vec<Value>> {
        ready(Ok(Vec::new()))
    }
    fn user_mcp_tool<'a>(&'a self, _: &'a dyn ToolClient, _: &'a ToolRequest, _: &'a Value) -> Fut<'a, Option<Value>> {
        ready(Ok(None))
    }
    fn surface_approval(&self, _client: &dyn ToolClient, request: &ToolRequest, kind: &str) -> Res<()> {
        self.surface("surfaceApproval", vec![json!(kind), request.to_json()])
    }
    fn surface_legacy_approval(&self, _client: &dyn ToolClient, request: &ToolRequest) -> Res<()> {
        self.surface("surfaceLegacyApproval", vec![request.to_json()])
    }
    fn surface_prompt(&self, _client: &dyn ToolClient, request: &ToolRequest) -> Res<()> {
        self.surface("surfacePrompt", vec![request.to_json()])
    }
    fn surface_mcp_elicitation(&self, _client: &dyn ToolClient, request: &ToolRequest) -> Res<()> {
        self.surface("surfaceMcpElicitation", vec![request.to_json()])
    }
    fn surface_dynamic_prompt(&self, _client: &dyn ToolClient, request: &ToolRequest) -> Res<()> {
        self.surface("surfaceDynamicPrompt", vec![request.to_json()])
    }
    fn surface_ui_block(&self, _: &dyn ToolClient, request: &ToolRequest, block: &Value, auto: Option<&Value>) -> Res<()> {
        self.surface("surfaceUiBlock", vec![request.to_json(), block.clone(), auto.cloned().unwrap_or(Value::Null)])
    }
}

struct FakeClient {
    state: Value,
    responses: RefCell<Vec<Value>>,
}

impl ToolClient for FakeClient {
    fn provider(&self) -> String {
        self.state.get("provider").and_then(Value::as_str).unwrap_or("codex").to_string()
    }
    fn running(&self) -> bool {
        self.state.get("running") != Some(&json!(false))
    }
    fn respond(&self, id: &RequestId, result: Value) {
        self.responses.borrow_mut().push(json!({ "id": id_json(id), "result": result }));
    }
    fn respond_error(&self, id: &RequestId, code: i64, message: &str) -> Result<(), String> {
        self.responses.borrow_mut().push(json!({ "id": id_json(id), "error": { "code": code, "message": message } }));
        Ok(())
    }
    fn deferred_mcp_tools(&self, _thread_id: &str) -> bool {
        self.state.get("deferredMcpTools") == Some(&json!(true))
    }
}

fn request_id(value: &Value, index: usize) -> RequestId {
    match value {
        Value::String(text) => RequestId::Str(text.clone()),
        Value::Number(number) => RequestId::Num(number.as_i64().unwrap_or_default()),
        _ => RequestId::Num(index as i64 + 1),
    }
}

/// The recordings have no Velm tools. A program that the CodeBot app starts has `CODEBOT_VELM=1`, and the tool catalog
/// reads it once per process: the test then runs again in a process without it (true: it ran there).
fn ran_without_velm(test: &str) -> bool {
    if std::env::var_os("CODEBOT_VELM").is_none() {
        return false;
    }
    let program = std::env::current_exe().expect("the test program");
    let status = std::process::Command::new(program).args(["--exact", test]).env_remove("CODEBOT_VELM").status();
    assert!(status.expect("the test starts").success(), "{test} failed without CODEBOT_VELM");
    true
}

#[test]
fn the_router_answers_as_the_typescript_router() {
    if ran_without_velm("the_router_answers_as_the_typescript_router") {
        return;
    }
    let fixture: Value = serde_json::from_str(include_str!("fixtures/tools-router.json")).expect("fixture");
    let uuid = fixture["uuid"].as_str().expect("uuid").to_string();
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("runtime");
    let mut failures = Vec::new();
    let scenarios = fixture["scenarios"].as_array().expect("scenarios");
    for scenario in scenarios {
        let state = scenario["state"].clone();
        let env = FakeEnv {
            state: state.clone(),
            uuid: uuid.clone(),
            effects: RefCell::default(),
            routines_changed: Cell::new(false),
        };
        let client = FakeClient { state: state.clone(), responses: RefCell::default() };
        let router = RouterState::default();
        let cx = Cx { env: &env, state: &router, client: &client };
        for (index, next) in scenario["requests"].as_array().expect("requests").iter().enumerate() {
            let signal = CancellationToken::new();
            if state.get("aborted") == Some(&json!(true)) {
                signal.cancel();
            }
            let request = ToolRequest::new(
                ServerRequest {
                    method: next["method"].as_str().unwrap_or_default().to_string(),
                    id: request_id(next.get("id").unwrap_or(&Value::Null), index),
                    params: next.get("params").cloned().unwrap_or(Value::Null),
                    detach_after_ms: None,
                    subagent: false,
                    answer_before_ms: None,
                },
                signal,
            );
            runtime.block_on(dispatch::handle(&cx, &request));
        }
        let responses = Value::Array(client.responses.take());
        let effects = Value::Array(env.effects.take());
        if responses != scenario["responses"] || effects != scenario["effects"] {
            failures.push(format!(
                "{}\n  responses: {responses}\n  expected:  {}\n  effects:   {effects}\n  expected:  {}",
                scenario["name"], scenario["responses"], scenario["effects"]
            ));
        }
    }
    assert!(failures.is_empty(), "{} of {} scenarios differ:\n{}", failures.len(), scenarios.len(), failures.join("\n"));
}

/// An environment whose tool families wait until the test lets them end (`release`), for calls that run at the same
/// time and for cancellations in the middle of a tool.
#[derive(Default)]
struct GatedEnv {
    latches: RefCell<std::collections::HashMap<String, std::rc::Rc<tokio::sync::Notify>>>,
    /// `started:<tool>` and `ended:<tool>` in the order they happened.
    steps: RefCell<Vec<String>>,
    errors: RefCell<Vec<Value>>,
}

impl GatedEnv {
    fn latch(&self, key: &str) -> std::rc::Rc<tokio::sync::Notify> {
        std::rc::Rc::clone(self.latches.borrow_mut().entry(key.to_string()).or_default())
    }

    fn release(&self, key: &str) {
        self.latch(key).notify_one();
    }

    async fn wait(&self, key: &str) {
        self.steps.borrow_mut().push(format!("started:{key}"));
        self.latch(key).notified().await;
        self.steps.borrow_mut().push(format!("ended:{key}"));
    }
}

impl ToolEnv for GatedEnv {
    fn now_ms(&self) -> f64 {
        NOW_MS
    }
    fn random_uuid(&self) -> String {
        "00000000-0000-4000-8000-000000000000".to_string()
    }
    fn gate(&self) -> Gate {
        Gate { features: FEATURES.iter().map(|feature| ((*feature).to_string(), true)).collect(), browser: true, ..Gate::default() }
    }
    fn emit_error(&self, code: &str, error: &ToolError, _agent_id: Option<&str>) {
        self.errors.borrow_mut().push(json!([code, error.message()]));
    }
    fn redact_text(&self, text: &str) -> String {
        text.to_string()
    }
    fn redact_mcp(&self, text: &str) -> String {
        text.to_string()
    }
    fn agent_for_thread(&self, _thread_id: &str) -> Res<Option<String>> {
        Ok(Some("agent-alice".to_string()))
    }
    fn public_thread_id(&self, _agent_id: &str, thread_id: &str) -> Res<String> {
        Ok(thread_id.to_string())
    }
    fn link_for_thread(&self, _thread_id: &str) -> Res<Option<Value>> {
        Ok(None)
    }
    fn channel_for_thread(&self, _thread_id: &str) -> Res<Option<String>> {
        Ok(None)
    }
    fn search_web<'a>(&'a self, _agent_id: &'a str, query: &'a str) -> Fut<'a, String> {
        Box::pin(async move {
            self.wait("web_search").await;
            Ok(format!("answer:{query}"))
        })
    }
    fn codebot_tool<'a>(&'a self, _: &'a dyn ToolClient, _: &'a ToolRequest, params: &'a Value, _: &'a str) -> Fut<'a, Value> {
        Box::pin(async move {
            let tool = params["tool"].as_str().unwrap_or_default();
            self.wait(tool).await;
            Ok(family_answer(tool))
        })
    }
}

fn tool_request(id: i64, tool: &str, arguments: Value, signal: CancellationToken) -> ToolRequest {
    ToolRequest::new(
        ServerRequest {
            method: "item/tool/call".to_string(),
            id: RequestId::Num(id),
            params: json!({
                "threadId": "thread-1",
                "turnId": "turn-1",
                "callId": format!("call-{id}"),
                "namespace": "codebot",
                "tool": tool,
                "arguments": arguments,
            }),
            detach_after_ms: None,
            subagent: false,
            answer_before_ms: None,
        },
        signal,
    )
}

fn answered_ids(client: &FakeClient) -> Vec<Value> {
    client.responses.borrow().iter().map(|response| response["id"].clone()).collect()
}

/// Lets every waiting call run up to its next wait.
async fn settle() {
    for _ in 0..8 {
        tokio::task::yield_now().await;
    }
}

#[test]
fn calls_at_the_same_time_answer_in_the_order_they_end() {
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("runtime");
    let env = GatedEnv::default();
    let client = FakeClient { state: json!({}), responses: RefCell::default() };
    let router = RouterState::default();
    let cx = Cx { env: &env, state: &router, client: &client };
    let first = tool_request(1, "suggest_marketplace_app", json!({}), CancellationToken::new());
    let second = tool_request(2, "list_models", json!({}), CancellationToken::new());
    let third = tool_request(3, "web_search", json!({ "query": "q" }), CancellationToken::new());
    let fourth = tool_request(4, "list_models", json!({}), CancellationToken::new());
    runtime.block_on(async {
        let driver = async {
            settle().await;
            // All four wait in their tools, and nothing is answered yet.
            assert_eq!(env.steps.borrow().len(), 4, "{:?}", env.steps.borrow());
            assert!(client.responses.borrow().is_empty());
            env.release("web_search");
            settle().await;
            assert_eq!(answered_ids(&client), vec![json!(3)]);
            env.release("list_models");
            settle().await;
            env.release("suggest_marketplace_app");
            settle().await;
            env.release("list_models");
        };
        tokio::join!(
            dispatch::handle(&cx, &first),
            dispatch::handle(&cx, &second),
            dispatch::handle(&cx, &third),
            dispatch::handle(&cx, &fourth),
            driver
        );
    });
    assert_eq!(answered_ids(&client), vec![json!(3), json!(2), json!(1), json!(4)]);
    let responses = client.responses.borrow();
    assert_eq!(responses[0]["result"]["contentItems"][0]["text"], json!("answer:q"));
    assert_eq!(responses[1]["result"], family_answer("list_models"));
    assert_eq!(responses[2]["result"], family_answer("suggest_marketplace_app"));
    assert!(env.errors.borrow().is_empty());
}

#[test]
fn a_cancellation_in_the_middle_of_a_tool_ends_only_the_raced_tools() {
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("runtime");
    let env = GatedEnv::default();
    let client = FakeClient { state: json!({}), responses: RefCell::default() };
    let router = RouterState::default();
    let cx = Cx { env: &env, state: &router, client: &client };
    let search_signal = CancellationToken::new();
    let other_signal = CancellationToken::new();
    let search = tool_request(1, "web_search", json!({ "query": "q" }), search_signal.clone());
    let other = tool_request(2, "suggest_marketplace_app", json!({}), other_signal.clone());
    let kept = tool_request(3, "web_search", json!({ "query": "kept" }), CancellationToken::new());
    runtime.block_on(async {
        let driver = async {
            settle().await;
            // The provider stops waiting for the search and for the other tool while both run.
            search_signal.cancel();
            other_signal.cancel();
            settle().await;
            // `web_search` races the abort: it ends at once, with no answer and no error. The other tool runs to its
            // end (the TypeScript does not race it), and nobody waits for its answer.
            assert!(client.responses.borrow().is_empty());
            env.release("suggest_marketplace_app");
            settle().await;
            assert!(env.steps.borrow().iter().any(|step| step == "ended:suggest_marketplace_app"));
            assert!(client.responses.borrow().is_empty());
            env.release("web_search");
        };
        tokio::join!(dispatch::handle(&cx, &search), dispatch::handle(&cx, &other), dispatch::handle(&cx, &kept), driver);
    });
    // The cancelled search never ended its work; the search that was not cancelled answered.
    assert_eq!(answered_ids(&client), vec![json!(3)]);
    let steps = env.steps.borrow().clone();
    assert_eq!(steps.iter().filter(|step| *step == "ended:web_search").count(), 1, "{steps:?}");
    assert!(env.errors.borrow().is_empty());
}

#[test]
fn a_request_that_comes_aborted_is_not_handled() {
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("runtime");
    let env = GatedEnv::default();
    let client = FakeClient { state: json!({}), responses: RefCell::default() };
    let router = RouterState::default();
    let cx = Cx { env: &env, state: &router, client: &client };
    let signal = CancellationToken::new();
    signal.cancel();
    let time = ToolRequest::new(
        ServerRequest {
            method: "currentTime/read".to_string(),
            id: RequestId::Num(1),
            params: Value::Null,
            detach_after_ms: None,
            subagent: false,
            answer_before_ms: None,
        },
        signal.clone(),
    );
    let tool = tool_request(2, "list_models", json!({}), signal);
    runtime.block_on(async {
        dispatch::handle(&cx, &time).await;
        dispatch::handle(&cx, &tool).await;
    });
    assert!(client.responses.borrow().is_empty());
    assert!(env.steps.borrow().is_empty());
}

mod sharing {
    //! T-TOOLS (`plans/019-project-sharing/06-bug-list.md`): the audience rule of the agent's own tools, and the
    //! decision for every tool. The tool families are fakes; the router, the audience and the filters are the real code.
    use super::*;
    use codebot_agent_host::tools::share::{self, Decision, LEFT_OUT_LINE};
    use codebot_app_services::host::SharedChat;
    use std::collections::{HashMap, HashSet};

    const BEN: &str = "ben";
    const CAT: &str = "cat";
    const ANN: &str = "ann";
    const OWNER: &str = "local";
    const ADMIN: &str = "root";
    const CHANNEL_THREAD: &str = "chan-1";

    #[derive(Clone, Debug)]
    enum Scope {
        Full,
        Scoped { main: bool, tasks: Vec<&'static str> },
    }

    fn chat_key(chat: SharedChat<'_>) -> String {
        match chat {
            SharedChat::Main => "main".to_string(),
            SharedChat::Task(task) => task.to_string(),
        }
    }

    struct ShareEnv {
        scopes: RefCell<HashMap<(String, String), Scope>>,
        deliveries: RefCell<HashMap<String, Vec<Value>>>,
        senders: RefCell<HashMap<String, Value>>,
        carried: RefCell<HashMap<String, Vec<String>>>,
        enqueued: RefCell<Vec<Value>>,
        families: RefCell<Vec<String>>,
        no_store: bool,
        member_agents: Vec<(&'static str, &'static str)>,
        hidden: Vec<(&'static str, &'static str)>,
    }

    const THREADS: [(&str, &str, &str, &str); 5] = [
        ("g1-main", "g1", "main", "WORD-g1-main"),
        ("g1-t1", "g1", "t1", "WORD-g1-t1"),
        ("g1-t2", "g1", "t2", "WORD-g1-t2"),
        ("g2-main", "g2", "main", "WORD-g2-main"),
        ("g2-t3", "g2", "t3", "WORD-g2-t3"),
    ];

    impl ShareEnv {
        fn new() -> Self {
            let env = Self {
                scopes: RefCell::default(),
                deliveries: RefCell::default(),
                senders: RefCell::default(),
                carried: RefCell::default(),
                enqueued: RefCell::default(),
                families: RefCell::default(),
                no_store: false,
                member_agents: Vec::new(),
                hidden: Vec::new(),
            };
            env.set(BEN, "g1", Scope::Scoped { main: false, tasks: vec!["t1"] });
            env.set(BEN, "g2", Scope::Scoped { main: false, tasks: vec![] });
            env.set(CAT, "g1", Scope::Scoped { main: false, tasks: vec![] });
            env.set(CAT, "g2", Scope::Scoped { main: false, tasks: vec![] });
            env.set(ANN, "g1", Scope::Full);
            env.set(ANN, "g2", Scope::Full);
            env
        }

        fn set(&self, member: &str, agent: &str, scope: Scope) {
            self.scopes.borrow_mut().insert((member.to_string(), agent.to_string()), scope);
        }

        fn plain(&self, member: &str) -> bool {
            [BEN, CAT, ANN].contains(&member)
        }

        fn scope(&self, member: &str, agent: &str) -> Option<Scope> {
            self.scopes.borrow().get(&(member.to_string(), agent.to_string())).cloned()
        }

        fn user_turn(&self, turn: &str, message: &str, member: &str) {
            let delivery = json!({ "delivery": { "id": format!("d-{message}"), "messageId": message, "sender": { "kind": "user" } } });
            self.deliveries.borrow_mut().entry(turn.to_string()).or_default().push(delivery);
            self.senders.borrow_mut().insert(message.to_string(), json!({ "id": member }));
        }

        fn agent_turn(&self, turn: &str, message: &str, from: &str) {
            let delivery = json!({ "delivery": { "id": format!("d-{message}"), "messageId": message, "sender": { "kind": "agent", "agentId": from } } });
            self.deliveries.borrow_mut().entry(turn.to_string()).or_default().push(delivery);
        }

        fn routine_turn(&self, turn: &str, message: &str) {
            let delivery = json!({ "delivery": { "id": format!("d-{message}"), "messageId": message, "sender": { "kind": "routine", "routineId": "r1" } } });
            self.deliveries.borrow_mut().entry(turn.to_string()).or_default().push(delivery);
        }

        fn thread(&self, thread: &str) -> Option<(&'static str, &'static str, &'static str, &'static str)> {
            THREADS.iter().find(|row| row.0 == thread).copied()
        }

        fn chat_readable(&self, member: &str, agent: &str, chat: &str) -> bool {
            if !self.plain(member) {
                return true;
            }
            match self.scope(member, agent) {
                Some(Scope::Full) | None => true,
                Some(Scope::Scoped { main, tasks }) => {
                    if chat == "main" {
                        main
                    } else {
                        tasks.contains(&chat)
                    }
                }
            }
        }

        fn rows_of(&self, agent: &str, allow: Option<&dyn Fn(&str) -> bool>, current: &str) -> (Vec<Value>, bool) {
            let mut rows = Vec::new();
            let mut left_out = false;
            for (thread, owner, task, word) in THREADS {
                if owner != agent {
                    continue;
                }
                if thread == current || allow.is_none_or(|allow| allow(thread)) {
                    rows.push(json!({ "taskId": task, "title": word, "lastReply": word }));
                } else {
                    left_out = true;
                }
            }
            (rows, left_out)
        }
    }

    impl ToolEnv for ShareEnv {
        fn now_ms(&self) -> f64 {
            NOW_MS
        }
        fn random_uuid(&self) -> String {
            "00000000-0000-4000-8000-000000000000".to_string()
        }
        fn codex_subagent_parent(&self, child_thread_id: &str) -> Res<Option<Value>> {
            Ok((child_thread_id == "sub-1").then(|| json!({ "threadId": "g1-t1", "agentId": "g1", "turnId": "turn" })))
        }
        fn gate(&self) -> Gate {
            Gate { features: FEATURES.iter().map(|feature| ((*feature).to_string(), true)).collect(), browser: true, ..Gate::default() }
        }
        fn emit_error(&self, _code: &str, _error: &ToolError, _agent_id: Option<&str>) {}
        fn redact_text(&self, text: &str) -> String {
            text.to_string()
        }
        fn redact_mcp(&self, text: &str) -> String {
            text.to_string()
        }
        fn agent_for_thread(&self, thread_id: &str) -> Res<Option<String>> {
            Ok(if thread_id == CHANNEL_THREAD { Some("g1".to_string()) } else { self.thread(thread_id).map(|row| row.1.to_string()) })
        }
        fn public_thread_id(&self, _agent_id: &str, thread_id: &str) -> Res<String> {
            Ok(thread_id.to_string())
        }
        fn history_scope(&self, thread_id: &str, _client: &dyn ToolClient) -> Res<Option<(String, String)>> {
            Ok(self.thread(thread_id).map(|row| (row.1.to_string(), row.0.to_string())))
        }
        fn store_list(&self) -> Res<Vec<Value>> {
            Ok(vec![json!({ "id": "g1", "name": "One", "threadId": "g1-main" }), json!({ "id": "g2", "name": "Two", "threadId": "g2-main" })])
        }
        fn list_agents(&self) -> Res<Vec<Value>> {
            self.store_list()
        }
        fn channel_for_thread(&self, thread_id: &str) -> Res<Option<String>> {
            Ok((thread_id == CHANNEL_THREAD).then(|| "channel-1".to_string()))
        }
        fn link_for_thread(&self, _thread_id: &str) -> Res<Option<Value>> {
            Ok(None)
        }
        fn is_execution_thread(&self, _thread_id: &str) -> Res<bool> {
            Ok(false)
        }
        fn task_for_thread(&self, thread_id: &str) -> Res<Option<String>> {
            Ok(self.thread(thread_id).filter(|row| row.2 != "main").map(|row| row.2.to_string()))
        }
        fn task_has(&self, agent_id: &str, task_id: &str) -> Res<bool> {
            Ok(THREADS.iter().any(|row| row.1 == agent_id && row.2 == task_id && task_id != "main"))
        }
        fn task_require(&self, agent_id: &str, task_id: &str) -> Res<Value> {
            let row = THREADS.iter().find(|row| row.1 == agent_id && row.2 == task_id).ok_or_else(|| ToolError::failed("no task"))?;
            Ok(json!({ "id": task_id, "threadId": row.0 }))
        }
        fn find_deliveries_by_turn(&self, _agent_id: &str, turn_id: &str) -> Res<Vec<Value>> {
            Ok(self.deliveries.borrow().get(turn_id).cloned().unwrap_or_default())
        }
        fn sender_member(&self, message_id: &str) -> Res<Option<Value>> {
            Ok(self.senders.borrow().get(message_id).cloned())
        }
        fn requester_ids(&self, _message_id: &str) -> Res<Vec<String>> {
            Ok(Vec::new())
        }
        fn remote_person(&self, person_id: &str) -> Res<bool> {
            Ok(self.plain(person_id))
        }
        fn person_agent_level(&self, person_id: &str, agent_id: &str) -> Res<String> {
            let hidden = self.hidden.contains(&(person_id, agent_id));
            Ok(if hidden { "none" } else { "chat" }.to_string())
        }
        fn answers_messaging_request(&self, _agent_id: &str, _turn_id: &str) -> Res<bool> {
            Ok(false)
        }
        fn agent_member(&self, agent_id: &str) -> Res<Option<String>> {
            Ok(self.member_agents.iter().find(|(agent, _)| *agent == agent_id).map(|(_, member)| (*member).to_string()))
        }
        fn peer_directory<'a>(&'a self) -> Fut<'a, Vec<Value>> {
            ready(Ok(vec![json!({ "server": "Second server", "agents": [{ "id": "g9@second", "name": "Nine" }] })]))
        }
        fn sharing_readers_of(&self, agent_id: &str, chat: SharedChat<'_>) -> Res<Vec<String>> {
            if self.no_store {
                return Ok(Vec::new());
            }
            let key = chat_key(chat);
            Ok([BEN, CAT]
                .iter()
                .filter(|member| matches!(self.scope(member, agent_id), Some(Scope::Scoped { .. })) && self.chat_readable(member, agent_id, &key))
                .map(|member| member.to_string())
                .collect())
        }
        fn sharing_can_read(&self, member_id: &str, agent_id: &str, chat: SharedChat<'_>) -> Res<bool> {
            Ok(self.no_store || self.chat_readable(member_id, agent_id, &chat_key(chat)))
        }
        fn sharing_limited_members(&self, agent_id: &str) -> Res<Vec<String>> {
            if self.no_store {
                return Ok(Vec::new());
            }
            Ok([BEN, CAT]
                .iter()
                .filter(|member| matches!(self.scope(member, agent_id), Some(Scope::Scoped { .. })))
                .map(|member| member.to_string())
                .collect())
        }
        fn audience_ids(&self, message_id: &str) -> Res<Option<Vec<String>>> {
            Ok(self.carried.borrow().get(message_id).cloned())
        }
        fn history_cursor_thread(&self, _cursor: Option<&Value>) -> Res<Option<String>> {
            Ok(None)
        }
        fn history_threads<'a>(
            &'a self,
            agent_id: &'a str,
            thread_id: &'a str,
            _args: &'a Value,
            readable: Option<&'a dyn Fn(&str) -> bool>,
        ) -> Fut<'a, Value> {
            let (rows, left_out) = self.rows_of(agent_id, readable, thread_id);
            let result = codebot_runtime::tools::tool_result(&json!({ "threads": rows }));
            ready(Ok(if left_out { share::with_left_out(result) } else { result }))
        }
        fn history_search_all<'a>(
            &'a self,
            agent_id: &'a str,
            thread_id: &'a str,
            _args: &'a Value,
            readable: Option<&'a dyn Fn(&str) -> bool>,
        ) -> Fut<'a, Value> {
            let (rows, left_out) = self.rows_of(agent_id, readable, thread_id);
            let result = codebot_runtime::tools::tool_result(&json!({ "messages": rows }));
            ready(Ok(if left_out { share::with_left_out(result) } else { result }))
        }
        fn history_call<'a>(&'a self, _agent_id: &'a str, thread_id: &'a str, _tool: &'a str, _args: &'a Value) -> Fut<'a, Value> {
            let word = self.thread(thread_id).map_or("", |row| row.3);
            ready(Ok(codebot_runtime::tools::tool_result(&json!({ "messages": [{ "text": word }] }))))
        }
        fn unresolved_deliveries(&self) -> Res<Vec<Value>> {
            Ok(Vec::new())
        }
        fn waits_count_by_agent(&self) -> Res<Vec<(String, i64)>> {
            Ok(Vec::new())
        }
        fn list_queue(&self, _agent_id: &str) -> Res<Value> {
            Ok(json!({ "deliveries": [] }))
        }
        fn runs_turn(&self, _agent_id: &str) -> Res<bool> {
            Ok(false)
        }
        fn working_snapshot(&self, _agent_id: &str) -> Res<Option<Value>> {
            Ok(None)
        }
        fn working_channel_snapshots(&self, _agent_id: &str) -> Res<Vec<Value>> {
            Ok(Vec::new())
        }
        fn turn_activity(&self, _agent_id: &str, _turn_id: Option<&str>) -> Res<(Option<f64>, Option<f64>)> {
            Ok((None, None))
        }
        fn messaging_origin(&self, _delivery_id: &str) -> Res<Option<Value>> {
            Ok(None)
        }
        fn task_id_for_delivery(&self, _delivery_id: &str) -> Res<Option<String>> {
            Ok(None)
        }
        fn expects_reply(&self, _message_id: &str) -> Res<bool> {
            Ok(false)
        }
        fn side_thread_waits_for(&self, _agent_id: &str, _message_id: &str) -> Res<bool> {
            Ok(false)
        }
        fn answer_return(&self, _answered: &[String], _recipients: &[String]) -> Res<Option<Value>> {
            Ok(None)
        }
        fn enqueue<'a>(&'a self, input: &'a Value) -> Fut<'a, Value> {
            self.enqueued.borrow_mut().push(input.clone());
            ready(Ok(json!({ "messageId": "m-sent", "deliveries": [{ "id": "d-sent", "recipientAgentId": input["recipientAgentIds"][0], "status": "queued" }] })))
        }
        fn steer_agent_message<'a>(&'a self, _recipient: &'a str, _delivery: &'a str) -> Fut<'a, Option<String>> {
            ready(Ok(None))
        }
        fn emit_queue(&self, _agent_id: &str) -> Res<()> {
            Ok(())
        }
        fn schedule_drain(&self, _agent_id: &str) -> Res<()> {
            Ok(())
        }
        fn ensure_snapshot(&self, _agent_id: &str, _thread_id: &str) -> Res<Value> {
            Ok(json!({}))
        }
        fn sync_mailbox_messages(&self, snapshot: &Value) -> Res<Value> {
            Ok(snapshot.clone())
        }
        fn emit_conversation(&self, _snapshot: &Value) -> Res<()> {
            Ok(())
        }
        fn memories_handle_tool(&self, params: &Value, _agent_id: &str, _turn_unfinished: bool) -> Res<Option<Value>> {
            let tool = params["tool"].as_str().unwrap_or_default();
            Ok(MEMORY_TOOLS.contains(&tool).then(|| family_answer(tool)))
        }
        fn turn_unfinished(&self, _turn_id: &str) -> Res<bool> {
            Ok(false)
        }
        fn routines_handle_tool<'a>(
            &'a self,
            params: &'a Value,
            _agent_id: &'a str,
            _requested_by_person: &'a dyn Fn() -> Res<bool>,
        ) -> Fut<'a, Option<Value>> {
            self.families.borrow_mut().push(params["tool"].as_str().unwrap_or_default().to_string());
            ready(Ok(Some(family_answer(params["tool"].as_str().unwrap_or_default()))))
        }
        fn codebot_tool<'a>(&'a self, _: &'a dyn ToolClient, _: &'a ToolRequest, params: &'a Value, _: &'a str) -> Fut<'a, Value> {
            let tool = params["tool"].as_str().unwrap_or_default().to_string();
            self.families.borrow_mut().push(tool.clone());
            ready(Ok(family_answer(&tool)))
        }
    }

    fn call(env: &ShareEnv, thread: &str, turn: &str, tool: &str, arguments: Value) -> Value {
        call_in("codebot", env, thread, turn, tool, arguments)
    }

    fn call_in(namespace: &str, env: &ShareEnv, thread: &str, turn: &str, tool: &str, arguments: Value) -> Value {
        let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("runtime");
        let client = FakeClient { state: json!({}), responses: RefCell::default() };
        let router = RouterState::default();
        let cx = Cx { env, state: &router, client: &client };
        let request = ToolRequest::new(
            ServerRequest {
                method: "item/tool/call".to_string(),
                id: RequestId::Num(1),
                params: json!({ "threadId": thread, "turnId": turn, "callId": "c1", "namespace": namespace, "tool": tool, "arguments": arguments }),
                detach_after_ms: None,
                subagent: false,
                answer_before_ms: None,
            },
            CancellationToken::new(),
        );
        runtime.block_on(dispatch::handle(&cx, &request));
        let responses = client.responses.take();
        assert_eq!(responses.len(), 1, "one answer: {responses:?}");
        responses[0].clone()
    }

    fn text_of(response: &Value) -> String {
        if let Some(error) = response.get("error") {
            return error["message"].as_str().unwrap_or_default().to_string();
        }
        response["result"]["contentItems"]
            .as_array()
            .map(|items| items.iter().filter_map(|item| item["text"].as_str()).collect::<Vec<_>>().join("\n"))
            .unwrap_or_default()
    }

    fn assert_no_word(text: &str, words: &[&str]) {
        for word in words {
            assert!(!text.contains(word), "{word} leaked: {text}");
        }
    }

    #[test]
    fn t_tools_1_history_in_a_picked_chat_never_returns_a_chat_that_is_not_picked() {
        for case in ["ben", "owner", "routine", "steered"] {
            let env = ShareEnv::new();
            match case {
                "ben" => env.user_turn("turn", "m1", BEN),
                "owner" => env.user_turn("turn", "m1", OWNER),
                "routine" => env.routine_turn("turn", "m1"),
                _ => {}
            }
            for (tool, arguments) in [
                ("history_search", json!({})),
                ("history_search", json!({ "query": "WORD" })),
                ("history_read", json!({ "taskId": "t2" })),
                ("history_read", json!({ "taskId": "main" })),
                ("history_search", json!({ "taskId": "t2" })),
            ] {
                let text = text_of(&call(&env, "g1-t1", "turn", tool, arguments.clone()));
                assert_no_word(&text, &["WORD-g1-main", "WORD-g1-t2", "WORD-g2"]);
                if arguments.get("taskId").is_none() {
                    assert!(text.contains("WORD-g1-t1"), "{case}: the picked chat stays: {text}");
                }
                assert!(text.contains(LEFT_OUT_LINE), "{case} {tool} {arguments}: the answer ends with the line: {text}");
            }
        }
    }

    #[test]
    fn t_tools_1_the_picked_chat_itself_and_a_picked_task_can_be_read() {
        let env = ShareEnv::new();
        env.set(BEN, "g1", Scope::Scoped { main: false, tasks: vec!["t1", "t2"] });
        env.user_turn("turn", "m1", BEN);
        let text = text_of(&call(&env, "g1-t1", "turn", "history_read", json!({ "taskId": "t2" })));
        assert!(text.contains("WORD-g1-t2"), "{text}");
        let text = text_of(&call(&env, "g1-t1", "turn", "history_search", json!({})));
        assert!(text.contains("WORD-g1-t2") && !text.contains("WORD-g1-main"), "{text}");
    }

    #[test]
    fn t_tools_2_in_a_chat_that_nobody_picked_the_owner_finds_everything_as_before() {
        let env = ShareEnv::new();
        env.user_turn("turn", "m1", OWNER);
        for arguments in [json!({}), json!({ "query": "WORD" })] {
            let text = text_of(&call(&env, "g1-t2", "turn", "history_search", arguments));
            for word in ["WORD-g1-main", "WORD-g1-t1", "WORD-g1-t2"] {
                assert!(text.contains(word), "{text}");
            }
            assert!(!text.contains(LEFT_OUT_LINE));
        }
        let text = text_of(&call(&env, "g1-t2", "turn", "history_read", json!({ "taskId": "t1" })));
        assert!(text.contains("WORD-g1-t1") && !text.contains(LEFT_OUT_LINE), "{text}");
    }

    #[test]
    fn t_tools_2_without_a_share_store_everything_is_as_before() {
        let mut env = ShareEnv::new();
        env.no_store = true;
        env.user_turn("turn", "m1", BEN);
        let text = text_of(&call(&env, "g1-t1", "turn", "history_search", json!({})));
        assert!(text.contains("WORD-g1-main") && text.contains("WORD-g1-t2") && !text.contains(LEFT_OUT_LINE), "{text}");
    }

    #[test]
    fn t_tools_3_two_agents_a_limited_chat_does_not_reach_an_agent_whose_main_chat_it_cannot_read() {
        for member in [BEN, OWNER] {
            let env = ShareEnv::new();
            env.user_turn("turn", "m1", member);
            let listed = text_of(&call(&env, "g1-t1", "turn", "list_agents", json!({})));
            assert!(listed.contains("\"g1\"") || listed.contains("One"), "{listed}");
            assert!(!listed.contains("Two") && !listed.contains("g2"), "{member}: {listed}");
            assert!(listed.contains(LEFT_OUT_LINE), "{listed}");
            let sent = text_of(&call(&env, "g1-t1", "turn", "send_message", json!({ "recipientAgentIds": ["g2"], "text": "hello" })));
            assert!(sent.contains(LEFT_OUT_LINE), "{member}: {sent}");
            assert!(env.enqueued.borrow().is_empty(), "nothing was sent");
        }
    }

    #[test]
    fn t_tools_3_a_chat_with_no_limited_member_reaches_every_agent_as_before() {
        let env = ShareEnv::new();
        env.user_turn("turn", "m1", ANN);
        let listed = text_of(&call(&env, "g1-t2", "turn", "list_agents", json!({})));
        assert!(listed.contains("Two") && !listed.contains(LEFT_OUT_LINE), "{listed}");
        let sent = text_of(&call(&env, "g1-t2", "turn", "send_message", json!({ "recipientAgentIds": ["g2"], "text": "hello" })));
        assert!(sent.contains("m-sent"), "{sent}");
    }

    fn agent_of_ann(hidden: bool) -> ShareEnv {
        let mut env = ShareEnv::new();
        env.member_agents = vec![("g1", ANN)];
        env.hidden = if hidden { vec![(ANN, "g2")] } else { Vec::new() };
        env
    }

    #[test]
    fn a_routine_of_a_member_agent_reaches_only_the_agents_that_the_member_may_chat_with() {
        let send = |env: &ShareEnv, recipient: &str| {
            text_of(&call(env, "g1-main", "turn", "send_message", json!({ "recipientAgentIds": [recipient], "text": "hello" })))
        };
        let env = agent_of_ann(true);
        env.routine_turn("turn", "m1");
        let listed = text_of(&call(&env, "g1-main", "turn", "list_agents", json!({})));
        assert!(listed.contains("One") && !listed.contains("Two") && !listed.contains("Second server"), "{listed}");
        assert!(!send(&env, "g2").contains("m-sent"));
        assert!(!send(&env, "g9@second").contains("m-sent"));
        assert!(env.enqueued.borrow().is_empty());

        let shared = agent_of_ann(false);
        shared.routine_turn("turn", "m1");
        assert!(send(&shared, "g2").contains("m-sent"));
        assert_eq!(shared.enqueued.borrow()[0]["requesterIds"], json!([ANN]));

        let owner = ShareEnv::new();
        owner.routine_turn("turn", "m1");
        let listed = text_of(&call(&owner, "g1-main", "turn", "list_agents", json!({})));
        assert!(listed.contains("Two") && listed.contains("Second server"), "{listed}");
        assert!(send(&owner, "g2").contains("m-sent"));
        assert_eq!(owner.enqueued.borrow()[0].get("requesterIds"), None);
    }

    #[test]
    fn a_member_agent_can_answer_an_agent_that_asked_it() {
        let env = agent_of_ann(true);
        env.agent_turn("turn", "m1", "g2");
        env.carried.borrow_mut().insert("m1".to_string(), Vec::new());
        let sent = text_of(&call(&env, "g1-main", "turn", "send_message", json!({ "recipientAgentIds": ["g2"], "text": "done", "expectsReply": false })));
        assert!(sent.contains("m-sent"), "{sent}");
        assert_eq!(env.enqueued.borrow()[0].get("requesterIds"), None);
    }

    #[test]
    fn t_tools_4_after_the_main_chat_is_picked_the_message_goes_and_carries_the_audience() {
        let env = ShareEnv::new();
        env.set(BEN, "g2", Scope::Scoped { main: true, tasks: vec![] });
        env.user_turn("turn", "m1", BEN);
        let sent = text_of(&call(&env, "g1-t1", "turn", "send_message", json!({ "recipientAgentIds": ["g2"], "text": "hello" })));
        assert!(sent.contains("m-sent"), "{sent}");
        let input = env.enqueued.borrow()[0].clone();
        assert!(input["audienceIds"].as_array().expect("audience").contains(&json!(BEN)), "{input}");
        env.agent_turn("turn-g2", "m-sent", "g1");
        env.carried.borrow_mut().insert("m-sent".to_string(), vec![BEN.to_string()]);
        let text = text_of(&call(&env, "g2-main", "turn-g2", "history_search", json!({ "query": "WORD" })));
        assert_no_word(&text, &["WORD-g2-t3"]);
        assert!(text.contains("WORD-g2-main") && text.contains(LEFT_OUT_LINE), "{text}");
    }

    #[test]
    fn t_tools_5_a_message_with_no_record_limits_the_turn_for_every_limited_member_of_the_agent() {
        let env = ShareEnv::new();
        env.set(BEN, "g2", Scope::Scoped { main: true, tasks: vec![] });
        env.agent_turn("turn-g2", "m-lost", "g1");
        let text = text_of(&call(&env, "g2-main", "turn-g2", "history_search", json!({ "query": "WORD" })));
        assert_no_word(&text, &["WORD-g2-t3"]);
        assert!(text.contains(LEFT_OUT_LINE), "{text}");
    }

    #[test]
    fn t_tools_5_a_record_of_an_empty_audience_does_not_limit_a_chat_that_nobody_limited_reads() {
        let env = ShareEnv::new();
        env.agent_turn("turn-g2", "m-owner", "g1");
        env.carried.borrow_mut().insert("m-owner".to_string(), Vec::new());
        let text = text_of(&call(&env, "g2-main", "turn-g2", "history_search", json!({ "query": "WORD" })));
        assert!(text.contains("WORD-g2-t3") && !text.contains(LEFT_OUT_LINE), "{text}");
        env.set(BEN, "g2", Scope::Scoped { main: true, tasks: vec![] });
        let text = text_of(&call(&env, "g2-main", "turn-g2", "history_search", json!({ "query": "WORD" })));
        assert!(!text.contains("WORD-g2-t3") && text.contains(LEFT_OUT_LINE), "a reader of the chat limits it: {text}");
    }

    #[test]
    fn two_people_in_one_turn_get_only_what_both_read() {
        let env = ShareEnv::new();
        env.set(BEN, "g1", Scope::Scoped { main: false, tasks: vec!["t1", "t2"] });
        env.set(CAT, "g1", Scope::Scoped { main: false, tasks: vec!["t1"] });
        env.user_turn("turn", "m1", BEN);
        env.user_turn("turn", "m2", CAT);
        let text = text_of(&call(&env, "g1-t1", "turn", "history_search", json!({})));
        assert!(text.contains("WORD-g1-t1"), "{text}");
        assert_no_word(&text, &["WORD-g1-t2", "WORD-g1-main"]);
        let owner_and_ben = ShareEnv::new();
        owner_and_ben.set(BEN, "g1", Scope::Scoped { main: false, tasks: vec!["t1", "t2"] });
        owner_and_ben.user_turn("turn", "m1", ANN);
        owner_and_ben.user_turn("turn", "m2", BEN);
        let text = text_of(&call(&owner_and_ben, "g1-t1", "turn", "history_search", json!({})));
        assert!(text.contains("WORD-g1-t2"), "a member with full access does not narrow it: {text}");
        assert_no_word(&text, &["WORD-g1-main"]);
    }

    #[test]
    fn a_queued_or_steered_message_of_a_reader_limits_the_turn_without_a_delivery() {
        let env = ShareEnv::new();
        let text = text_of(&call(&env, "g1-t1", "turn-without-delivery", "history_search", json!({})));
        assert_no_word(&text, &["WORD-g1-main", "WORD-g1-t2"]);
        assert!(text.contains(LEFT_OUT_LINE));
    }

    #[test]
    fn a_later_turn_after_the_access_was_reduced_is_limited_at_once() {
        let env = ShareEnv::new();
        env.set(BEN, "g1", Scope::Scoped { main: true, tasks: vec!["t1", "t2"] });
        env.user_turn("turn-1", "m1", BEN);
        let text = text_of(&call(&env, "g1-t1", "turn-1", "history_search", json!({})));
        assert!(text.contains("WORD-g1-t2") && text.contains("WORD-g1-main"), "{text}");
        env.set(BEN, "g1", Scope::Scoped { main: false, tasks: vec!["t1"] });
        env.user_turn("turn-2", "m2", BEN);
        let text = text_of(&call(&env, "g1-t1", "turn-2", "history_search", json!({})));
        assert_no_word(&text, &["WORD-g1-t2", "WORD-g1-main"]);
        assert!(text.contains(LEFT_OUT_LINE));
    }

    #[test]
    fn t_tools_9_a_subagent_call_gets_the_limits_of_the_parent_chat() {
        let env = ShareEnv::new();
        env.user_turn("turn", "m1", BEN);
        let text = text_of(&call(&env, "sub-1", "sub-turn", "history_search", json!({})));
        assert_no_word(&text, &["WORD-g1-main", "WORD-g1-t2"]);
        assert!(text.contains("WORD-g1-t1") && text.contains(LEFT_OUT_LINE), "{text}");
        let text = text_of(&call(&env, "sub-1", "sub-turn", "create_routine", json!({})));
        assert!(text.contains(share::CLOSED_TEXT), "{text}");
    }

    #[test]
    fn a_tool_that_is_closed_is_refused_in_a_limited_turn_and_works_in_another() {
        for tool in ["create_routine", "test_routine", "update_routine", "delete_routine", "connect_routine_agents", "channel_history", "messaging_history"] {
            let limited = ShareEnv::new();
            limited.user_turn("turn", "m1", BEN);
            let text = text_of(&call(&limited, "g1-t1", "turn", tool, json!({})));
            assert!(text.contains(share::CLOSED_TEXT), "{tool}: {text}");
            assert!(limited.families.borrow().is_empty(), "{tool} did not run");
            let own = ShareEnv::new();
            own.user_turn("turn", "m1", ANN);
            let text = text_of(&call(&own, "g1-t2", "turn", tool, json!({})));
            assert!(!text.contains(share::CLOSED_TEXT), "{tool}: {text}");
        }
    }

    #[test]
    fn the_saved_sign_in_tools_of_the_browser_are_refused_in_a_limited_turn() {
        for tool in share::BROWSER_SIGN_INS {
            let limited = ShareEnv::new();
            limited.user_turn("turn", "m1", BEN);
            let text = text_of(&call_in("codebot_browser", &limited, "g1-t1", "turn", tool, json!({})));
            assert!(text.contains(share::CLOSED_TEXT) || text.contains(share::OWNER_TOOLS_TEXT), "{tool}: {text}");
            let owner = ShareEnv::new();
            owner.user_turn("turn", "m1", OWNER);
            let text = text_of(&call_in("codebot_browser", &owner, "g1-t2", "turn", tool, json!({})));
            assert!(!text.contains(share::CLOSED_TEXT), "{tool}: {text}");
        }
        for tool in ["list_logins", "list_vault_items", "request_vault_item", "save_vault_item", "delete_vault_item", "fill_card", "submit_secret"] {
            assert!(share::BROWSER_SIGN_INS.contains(&tool), "{tool}");
        }
    }

    #[test]
    fn a_tool_that_nobody_decided_is_closed_in_a_limited_turn() {
        let limited = ShareEnv::new();
        limited.user_turn("turn", "m1", BEN);
        let text = text_of(&call(&limited, "g1-t1", "turn", "a_tool_added_later", json!({})));
        assert!(text.contains(share::CLOSED_TEXT), "{text}");
        let owner = ShareEnv::new();
        owner.user_turn("turn", "m1", OWNER);
        let text = text_of(&call(&owner, "g1-t2", "turn", "a_tool_added_later", json!({})));
        assert!(!text.contains(share::CLOSED_TEXT), "{text}");
    }

    #[test]
    fn a_limited_member_of_another_agent_closes_the_tools_of_a_carried_turn() {
        let env = ShareEnv::new();
        env.set(BEN, "g2", Scope::Full);
        env.agent_turn("turn-g2", "m-sent", "g1");
        env.carried.borrow_mut().insert("m-sent".to_string(), vec![BEN.to_string()]);
        let text = text_of(&call(&env, "g2-main", "turn-g2", "a_tool_added_later", json!({})));
        assert!(text.contains(share::CLOSED_TEXT), "{text}");
    }

    #[test]
    fn the_tools_that_the_plan_leaves_as_they_are_still_run_in_a_limited_turn() {
        let env = ShareEnv::new();
        env.user_turn("turn", "m1", BEN);
        for tool in ["search_memories", "remember"] {
            let text = text_of(&call(&env, "g1-t1", "turn", tool, json!({})));
            assert!(!text.contains(share::CLOSED_TEXT), "{tool}: {text}");
        }
    }

    fn catalog_names() -> (Vec<String>, Vec<String>) {
        let catalog: Value = serde_json::from_str(include_str!("../../runtime/src/data/tool-catalog.json")).expect("catalog");
        let dev: Value = serde_json::from_str(include_str!("../../runtime/src/data/dev-server-tools.json")).expect("dev tools");
        let mut codebot = Vec::new();
        let mut browser = Vec::new();
        let mut take = |entries: &Value| {
            for entry in entries.as_array().into_iter().flatten() {
                let tool = entry["tool"].as_str().expect("tool").to_string();
                match entry["namespace"].as_str() {
                    Some("codebot_browser") => browser.push(tool),
                    _ => codebot.push(tool),
                }
            }
        };
        take(&catalog["catalog"]);
        take(&catalog["velm"]["catalog"]);
        take(&dev["catalog"]);
        for direct in catalog["directTools"].as_array().into_iter().flatten() {
            if let Some(name) = direct["name"].as_str() {
                codebot.push(name.to_string());
            }
        }
        for name in ["tool_search", "tool_describe", "tool_call"] {
            codebot.push(name.to_string());
        }
        for tool in catalog["directBrowser"]["tools"].as_array().into_iter().flatten() {
            if let Some(name) = tool["name"].as_str() {
                browser.push(name.to_string());
            }
        }
        (codebot, browser)
    }

    #[test]
    fn every_tool_of_the_catalog_has_a_decision() {
        let (codebot, browser) = catalog_names();
        assert!(codebot.len() > 130 && browser.len() >= 33, "{} {}", codebot.len(), browser.len());
        let missing: Vec<String> = codebot
            .iter()
            .filter(|tool| share::decision("codebot", tool).is_none())
            .map(|tool| format!("codebot.{tool}"))
            .chain(browser.iter().filter(|tool| share::decision("codebot_browser", tool).is_none()).map(|tool| format!("codebot_browser.{tool}")))
            .collect();
        assert!(missing.is_empty(), "a tool has no decision for a limited chat (add it in tools/share.rs): {missing:?}");
    }

    #[test]
    fn every_tool_that_the_router_names_has_a_decision() {
        use codebot_agent_host::tools::names::*;
        let mut named: Vec<&str> = Vec::new();
        for group in [
            &API_KEY_TOOLS[..],
            &VAULT_ITEM_TOOLS[..],
            &AGENT_MEMORY_TOOLS[..],
            &PROFILE_TOOL_NAMES[..],
            &CHANNEL_AGENT_TOOL_NAMES[..],
            &SIDEBAR_TOOL_NAMES[..],
            &CRM_TOOL_NAMES[..],
            &WORKFLOW_TOOL_NAMES[..],
            &MCP_SERVER_TOOLS[..],
            &LOCAL_SKILL_TOOLS[..],
            &ROUTINE_TOOLS[..],
            &ROUTINE_FLOW_TOOLS[..],
            &WAIT_TOOLS[..],
            &TASK_TOOLS[..],
        ] {
            named.extend_from_slice(group);
        }
        named.extend([WORKFLOW_ANSWER_TOOL, ROUTINE_NO_UPDATE_TOOL, ROUTINE_REPORT_FAILURE_TOOL]);
        for tool in named {
            let known = share::decision("codebot", tool).or_else(|| share::decision("codebot_browser", tool));
            assert!(known.is_some(), "{tool} has no decision");
        }
    }

    #[test]
    fn no_decision_names_a_tool_that_does_not_exist() {
        let (codebot, browser) = catalog_names();
        let mut seen = HashSet::new();
        for group in share::TABLE {
            let known = if group.namespace == "codebot" { &codebot } else { &browser };
            for tool in group.tools {
                assert!(known.iter().any(|name| name == tool), "{}.{tool} is in no catalog", group.namespace);
                assert!(seen.insert((group.namespace, *tool)), "{}.{tool} has two decisions", group.namespace);
            }
        }
    }

    fn refused(env: &ShareEnv, thread: &str, namespace: &str, tool: &str) -> bool {
        text_of(&call_in(namespace, env, thread, "turn", tool, json!({}))).contains(share::CLOSED_TEXT)
            || text_of(&call_in(namespace, env, thread, "turn", tool, json!({}))).contains(share::OWNER_TOOLS_TEXT)
    }

    fn closed_group(namespace: &str, tools: &[&str]) {
        assert!(!tools.is_empty());
        for tool in tools {
            assert_eq!(share::decision(namespace, tool).map(|d| d != Decision::Today && d != Decision::Audience), Some(true), "{tool}");
            let limited = ShareEnv::new();
            limited.user_turn("turn", "m1", BEN);
            assert!(refused(&limited, "g1-t1", namespace, tool), "{tool} runs for a limited member");
            assert!(limited.families.borrow().is_empty(), "{tool} did not run");
            let carried = ShareEnv::new();
            carried.set(BEN, "g2", Scope::Scoped { main: false, tasks: vec![] });
            carried.agent_turn("turn", "m-sent", "g2");
            carried.carried.borrow_mut().insert("m-sent".to_string(), vec![BEN.to_string()]);
            assert!(refused(&carried, "g1-t2", namespace, tool), "{tool} runs for a carried limited member");
            for (who, scope) in [(OWNER, None), (ADMIN, None), (ANN, Some(Scope::Full))] {
                let open = ShareEnv::new();
                if let Some(scope) = scope {
                    open.set(who, "g1", scope);
                }
                open.user_turn("turn", "m1", who);
                assert!(!refused(&open, "g1-t2", namespace, tool), "{tool} is closed for {who}");
            }
        }
    }

    #[test]
    fn the_routine_tools_are_closed_in_a_limited_turn() {
        closed_group("codebot", share::CLOSED_ROUTINES);
    }

    #[test]
    fn the_api_key_tools_are_closed_in_a_limited_turn() {
        assert_eq!(share::CLOSED_API_KEYS, ["request_api_key", "list_api_keys", "save_api_key", "remove_api_key"]);
        closed_group("codebot", share::CLOSED_API_KEYS);
    }

    #[test]
    fn the_tools_that_make_change_or_delete_agents_and_projects_are_closed_in_a_limited_turn() {
        for tool in ["create_agent", "update_profile", "update_agents", "delete_agent", "create_project", "update_project", "add_agent_to_project", "remove_agent_from_project"] {
            assert!(share::CLOSED_AGENTS_AND_PROJECTS.contains(&tool), "{tool}");
        }
        closed_group("codebot", share::CLOSED_AGENTS_AND_PROJECTS);
    }

    #[test]
    fn the_tools_that_write_shared_data_are_closed_in_a_limited_turn() {
        for tool in ["execute_data", "delete_table", "crm_propose"] {
            assert!(share::CLOSED_SHARED_DATA.contains(&tool), "{tool}");
        }
        closed_group("codebot", share::CLOSED_SHARED_DATA);
    }

    #[test]
    fn the_tools_of_the_owners_server_are_closed_and_the_reference_reads_stay_open() {
        closed_group("codebot", share::CLOSED_OWNER_SERVER);
        for tool in ["crm_customer", "crm_payments", "list_tables", "read_workflow", "read_workflow_runs", "read_agent", "save_mcp_server", "velm_read_board", "dev_server_logs", "project_scripts", "create_section"] {
            assert!(share::CLOSED_OWNER_SERVER.contains(&tool), "{tool}");
        }
        for tool in share::CODEBOT_OPEN_REFERENCE {
            assert_eq!(share::decision("codebot", tool), Some(Decision::Today), "{tool}");
            let owner = ShareEnv::new();
            owner.user_turn("turn", "m1", OWNER);
            assert!(!refused(&owner, "g1-t2", "codebot", tool), "{tool}");
        }
    }

    #[test]
    fn the_reads_of_the_owners_data_outside_the_shared_chats_are_closed_in_a_limited_turn() {
        for tool in ["crm_find", "query_data", "list_workflows"] {
            assert_eq!(share::decision("codebot", tool), Some(Decision::Closed), "{tool}");
            assert!(!share::CODEBOT_OPEN_REFERENCE.contains(&tool), "{tool}");
            let limited = ShareEnv::new();
            limited.user_turn("turn", "m1", BEN);
            assert!(refused(&limited, "g1-t1", "codebot", tool), "{tool} runs for a limited member");
            let owner = ShareEnv::new();
            owner.user_turn("turn", "m1", OWNER);
            assert!(!refused(&owner, "g1-t2", "codebot", tool), "{tool} is closed for the owner");
        }
    }

    #[test]
    fn the_workflow_edit_tools_are_closed_in_a_limited_turn() {
        closed_group("codebot", share::CLOSED_WORKFLOWS);
    }

    #[test]
    fn the_settings_tools_are_closed_in_a_limited_turn() {
        for tool in ["set_browser_profile", "set_commit_co_author"] {
            assert!(share::CLOSED_SETTINGS.contains(&tool), "{tool}");
        }
        closed_group("codebot", share::CLOSED_SETTINGS);
    }

    #[test]
    fn the_dev_server_tools_are_closed_in_a_limited_turn() {
        closed_group("codebot", share::CLOSED_DEV_SERVERS);
    }

    #[test]
    fn the_screen_capture_tools_are_closed_in_a_limited_turn() {
        closed_group("codebot", share::CLOSED_SCREEN);
    }

    #[test]
    fn the_saved_sign_in_tools_are_closed_for_the_three_kinds_of_people_too() {
        closed_group("codebot_browser", share::BROWSER_SIGN_INS);
    }

    #[test]
    fn the_channel_write_tools_are_closed_in_a_limited_turn_that_is_not_channel_work() {
        closed_group("codebot", share::CLOSED_CHANNEL_WRITES);
    }

    #[test]
    fn the_routines_of_a_channel_and_the_chat_apps_are_closed_for_a_limited_person_in_channel_work_too() {
        for tool in ["send_to_channel", "create_channel", "update_channel", "messaging_post", "channel_create_routine", "channel_update_routine", "channel_delete_routine"] {
            assert!(share::CLOSED_CHANNEL_ROUTINES_AND_APPS.contains(&tool), "{tool}");
        }
        closed_group("codebot", share::CLOSED_CHANNEL_ROUTINES_AND_APPS);
        for tool in share::CLOSED_CHANNEL_ROUTINES_AND_APPS {
            for (who, closed) in [(BEN, true), (OWNER, false), (ADMIN, false)] {
                let env = ShareEnv::new();
                env.user_turn("turn", "m1", who);
                assert_eq!(refused(&env, CHANNEL_THREAD, "codebot", tool), closed, "{tool} in channel work for {who}");
            }
        }
    }

    #[test]
    fn the_channel_write_tools_run_as_before_in_channel_work() {
        for tool in share::CLOSED_CHANNEL_WRITES {
            for who in [BEN, OWNER, ADMIN, ANN] {
                let env = ShareEnv::new();
                env.user_turn("turn", "m1", who);
                assert!(!refused(&env, CHANNEL_THREAD, "codebot", tool), "{tool} is closed in channel work for {who}");
            }
        }
    }

    #[test]
    fn the_browser_page_tools_are_closed_in_a_limited_turn() {
        let env = ShareEnv::new();
        env.user_turn("turn", "m1", BEN);
        for tool in share::BROWSER_PAGES {
            assert!(refused(&env, "g1-t1", "codebot_browser", tool), "browser {tool}");
        }
        for tool in ["search_memories", "list_memories", "read_image", "list_projects", "list_library_folders", "attach_files_to_response"] {
            assert!(!refused(&env, "g1-t1", "codebot", tool), "{tool}");
        }
    }

    #[test]
    fn an_owner_an_admin_and_a_member_with_all_chats_keep_every_tool() {
        for group in share::TABLE {
            for tool in group.tools {
                for (who, scope) in [(OWNER, None), (ADMIN, None), (ANN, Some(Scope::Full))] {
                    let env = ShareEnv::new();
                    if let Some(scope) = scope {
                        env.set(who, "g1", scope);
                    }
                    env.user_turn("turn", "m1", who);
                    assert!(!refused(&env, "g1-t2", group.namespace, tool), "{}.{tool} is closed for {who}", group.namespace);
                    assert!(!refused(&env, "g1-main", group.namespace, tool), "{}.{tool} is closed for {who} in the main chat", group.namespace);
                }
            }
        }
    }

    #[test]
    fn the_decisions_hold_the_plan() {
        for tool in ["history_search", "history_read", "list_agents", "send_message", "start_task", "message_task", "close_task"] {
            assert_eq!(share::decision("codebot", tool), Some(Decision::Audience), "{tool}");
        }
        for tool in ["search_memories", "list_memories", "read_image", "list_library_folders", "list_projects", "attach_files_to_response"] {
            assert_eq!(share::decision("codebot", tool), Some(Decision::Today), "{tool}");
        }
    }

    #[test]
    fn the_withheld_text_is_the_one_of_the_share_page() {
        let page = include_str!("../../../packages/i18n/src/messages/en/project.ts");
        assert!(page.contains(&format!("\"project.sharing.report.withheld\": \"{}\"", share::REPORT_WITHHELD)));
    }
}
