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
        Gate { features: FEATURES.iter().map(|feature| ((*feature).to_string(), true)).collect(), browser: true }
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
    let second = tool_request(2, "read_agent", json!({}), CancellationToken::new());
    let third = tool_request(3, "web_search", json!({ "query": "q" }), CancellationToken::new());
    let fourth = tool_request(4, "read_agent", json!({}), CancellationToken::new());
    runtime.block_on(async {
        let driver = async {
            settle().await;
            // All four wait in their tools, and nothing is answered yet.
            assert_eq!(env.steps.borrow().len(), 4, "{:?}", env.steps.borrow());
            assert!(client.responses.borrow().is_empty());
            env.release("web_search");
            settle().await;
            assert_eq!(answered_ids(&client), vec![json!(3)]);
            env.release("read_agent");
            settle().await;
            env.release("suggest_marketplace_app");
            settle().await;
            env.release("read_agent");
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
    assert_eq!(responses[1]["result"], family_answer("read_agent"));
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
            // end (the TypeScript does not race it) and answers.
            assert!(client.responses.borrow().is_empty());
            env.release("suggest_marketplace_app");
            settle().await;
            assert_eq!(answered_ids(&client), vec![json!(2)]);
            env.release("web_search");
        };
        tokio::join!(dispatch::handle(&cx, &search), dispatch::handle(&cx, &other), dispatch::handle(&cx, &kept), driver);
    });
    // The cancelled search never ended its work; the search that was not cancelled answered.
    assert_eq!(answered_ids(&client), vec![json!(2), json!(3)]);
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
    let tool = tool_request(2, "read_agent", json!({}), signal);
    runtime.block_on(async {
        dispatch::handle(&cx, &time).await;
        dispatch::handle(&cx, &tool).await;
    });
    assert!(client.responses.borrow().is_empty());
    assert!(env.steps.borrow().is_empty());
}
