//! `workflows:engine.plan` (src/plan.rs): the plan of one run, replayed by an in-memory "host" that applies the ops.
use codebot_workflows::plan::{Op, plan};
use codebot_workflows::runstore::{MemoryRunStore, RunStore};
use serde_json::{Value, json};

const NOW: i64 = 1_800_000_000_000;

fn graph(extra: Value) -> Value {
    let mut nodes = vec![
        json!({ "id": "t", "kind": "trigger", "fields": {} }),
        json!({ "id": "p", "kind": "prompt", "fields": { "text": "Say hello" } }),
        json!({ "id": "a", "kind": "agent", "fields": { "agentId": "agent-1", "task": "Write it." } }),
        json!({ "id": "o", "kind": "output", "fields": { "target": "notify", "title": "Done" } }),
    ];
    if let Some(extra) = extra.as_array() {
        nodes.extend(extra.iter().cloned());
    }
    json!({
        "nodes": nodes,
        "edges": [
            { "id": "e1", "from": "t", "to": "p", "type": "text" },
            { "id": "e2", "from": "p", "to": "a", "type": "text" },
            { "id": "e3", "from": "a", "to": "o", "type": "text" },
        ],
    })
}

/// A run in a real-store-like form (what `runs.run(id)` gives the host).
fn run_json(graph: &Value) -> Value {
    run_in_store(graph).1
}

fn run_in_store(graph: &Value) -> (MemoryRunStore, Value) {
    let mut store = MemoryRunStore::new();
    store.create_workflow("w");
    let started = store
        .start_run(
            &json!({ "workflowId": "w", "idempotencyKey": "k", "source": "manual", "triggerNodeId": "t", "graph": graph, "payload": "hello payload" }),
            NOW,
        )
        .unwrap();
    let run = started["run"].clone();
    (store, run)
}

#[test]
fn the_plan_finishes_local_steps_and_dispatches_the_agent_step() {
    let (mut host, run) = run_in_store(&graph(json!([])));
    let first = plan(&run, &[], "Morning post", "UTC", NOW + 1);
    assert_eq!(first.declined, None);
    assert_eq!(first.status.as_deref(), Some("running"));
    let kinds: Vec<&str> = first
        .ops
        .iter()
        .map(|op| match op {
            Op::AddStep { .. } => "add",
            Op::SettleStep { .. } => "settle",
            Op::AwaitApproval { .. } => "approve",
        })
        .collect();
    assert_eq!(kinds, vec!["add", "settle", "add", "settle", "add"], "trigger, prompt, then the agent step stays open");
    let Op::SettleStep { request_id, end } = &first.ops[1] else { panic!() };
    assert_eq!(request_id, &format!("{}:t:1", run["id"].as_str().unwrap()));
    assert_eq!(end, &json!({ "status": "done", "output": "hello payload", "branch": null }));
    assert_eq!(first.dispatches.len(), 1);
    let dispatch = &first.dispatches[0];
    assert_eq!(
        (dispatch.node_id.as_str(), dispatch.kind.as_str(), dispatch.agent_id.as_deref()),
        ("a", "agent", Some("agent-1"))
    );
    assert!(
        dispatch.input.starts_with("The workflow \"Morning post\" gives you one step.\n\nWrite it."),
        "{}",
        dispatch.input
    );
    assert!(dispatch.input.ends_with("Say hello"));
    assert_eq!(dispatch.request_id, format!("{}:a:1", run["id"].as_str().unwrap()));
    assert!(first.ended.is_none() && first.notices.is_empty());

    // The host applies the ops, the agent answers, and the next plan finishes the run with a notice.
    for op in &first.ops {
        match op {
            Op::AddStep { input, .. } => {
                host.add_step(input, NOW).unwrap();
            }
            Op::SettleStep { request_id, end } => {
                let id = host
                    .steps(run["id"].as_str().unwrap())
                    .iter()
                    .find(|s| s["nodeId"] == request_id.split(':').nth(1).unwrap())
                    .unwrap()["id"]
                    .as_str()
                    .unwrap()
                    .to_string();
                host.settle_step(&id, end, NOW);
            }
            Op::AwaitApproval { .. } => panic!("no approval step"),
        }
    }
    let rows = host.steps(run["id"].as_str().unwrap());
    let agent = rows.iter().find(|s| s["nodeId"] == "a").unwrap();
    assert_eq!(agent["status"], "running");
    assert!(host.settle_step(
        agent["id"].as_str().unwrap(),
        &json!({ "status": "done", "output": "Hello there" }),
        NOW + 2
    ));
    let rows = host.steps(run["id"].as_str().unwrap());
    let second = plan(&host.run(run["id"].as_str().unwrap()), &rows, "Morning post", "UTC", NOW + 3);
    assert_eq!(second.status.as_deref(), Some("done"));
    assert_eq!(second.ended.as_ref().unwrap().step_kinds, vec!["trigger", "prompt", "agent", "output"]);
    assert_eq!(
        second.notices,
        vec![json!({ "kind": "output", "workflowId": "w", "workflowTitle": "Done", "text": "Hello there" })]
    );
    assert!(second.dispatches.is_empty());
    // The host applies the second plan too; planning again then changes nothing.
    for op in &second.ops {
        match op {
            Op::AddStep { input, .. } => {
                host.add_step(input, NOW).unwrap();
            }
            Op::SettleStep { request_id, end } => {
                let node = request_id.split(':').nth(1).unwrap();
                let rows = host.steps(run["id"].as_str().unwrap());
                let id = rows.iter().find(|s| s["nodeId"] == node).unwrap()["id"].as_str().unwrap().to_string();
                host.settle_step(&id, end, NOW);
            }
            Op::AwaitApproval { .. } => panic!("no approval step"),
        }
    }
    host.set_run_status(run["id"].as_str().unwrap(), "done", None, NOW + 3);
    let rows = host.steps(run["id"].as_str().unwrap());
    let idle = plan(&host.run(run["id"].as_str().unwrap()), &rows, "x", "UTC", NOW + 4);
    assert!(idle.ops.is_empty() && idle.ended.is_none() && idle.dispatches.is_empty() && idle.notices.is_empty());
}

#[test]
fn an_approval_step_asks_the_person() {
    let mut value = graph(json!([]));
    value["nodes"]
        .as_array_mut()
        .unwrap()
        .push(json!({ "id": "q", "kind": "approval", "fields": { "question": "Send it?" } }));
    value["edges"].as_array_mut().unwrap().push(json!({ "id": "e4", "from": "p", "to": "q", "type": "text" }));
    let run = run_json(&value);
    let planned = plan(&run, &[], "Review", "UTC", NOW);
    assert!(
        planned.ops.iter().any(|op| matches!(op, Op::AwaitApproval { request_id } if request_id.ends_with(":q:1")))
    );
    assert!(
        planned
            .notices
            .contains(&json!({ "kind": "approval", "workflowId": "w", "workflowTitle": "Review", "text": "Send it?" }))
    );
}

/// Apply the ops of a plan to the in-memory "host" store, like the TS call site does.
fn apply(host: &mut MemoryRunStore, run_id: &str, ops: &[Op]) {
    let step_of = |host: &MemoryRunStore, request_id: &str| {
        host.steps(run_id)
            .iter()
            .find(|s| format!("{}:{}:{}", run_id, s["nodeId"].as_str().unwrap(), s["attempt"]) == request_id)
            .map(|s| s["id"].as_str().unwrap().to_owned())
            .unwrap()
    };
    for op in ops {
        match op {
            Op::AddStep { input, .. } => {
                host.add_step(input, NOW).unwrap();
            }
            Op::SettleStep { request_id, end } => {
                let id = step_of(host, request_id);
                host.settle_step(&id, end, NOW);
            }
            Op::AwaitApproval { request_id } => {
                let id = step_of(host, request_id);
                host.await_approval(&id, NOW);
            }
        }
    }
}

fn answer_graph(check: &str) -> Value {
    json!({
        "nodes": [
            { "id": "t", "kind": "trigger", "fields": { "trigger": "webhook", "answer": "title: text; count: integer; tags?: list" } },
            { "id": "a", "kind": "agent", "fields": { "agentId": "agent-1", "task": "Handle {{title}} x{{count}}", "answer": "summary: text; level: high|low" } },
            { "id": "c", "kind": "condition", "fields": { "check": check } },
            { "id": "yes", "kind": "output", "fields": { "target": "app", "title": "Level {{ level }}", "message": "Count {{count}} for {{title}}: {{summary}}" } },
            { "id": "no", "kind": "output", "fields": { "target": "app" } },
            { "id": "q", "kind": "approval", "fields": { "question": "Send {{title}} with {{tags}}?" } },
        ],
        "edges": [
            { "id": "e1", "from": "t", "to": "a", "type": "text" },
            { "id": "e2", "from": "a", "to": "c", "type": "text" },
            { "id": "e3", "from": "t", "to": "c", "type": "text" },
            { "id": "e4", "from": "c", "to": "yes", "type": "text", "branch": "yes" },
            { "id": "e5", "from": "c", "to": "no", "type": "text", "branch": "no" },
            { "id": "e6", "from": "t", "to": "q", "type": "text" },
        ],
    })
}

fn answer_run(check: &str) -> (MemoryRunStore, Value) {
    let mut store = MemoryRunStore::new();
    store.create_workflow("w");
    let payload = r#"{"data": {"title": " Hi ", "count": "3", "tags": ["a", "b"], "extra": 1}}"#;
    let started = store
        .start_run(
            &json!({ "workflowId": "w", "idempotencyKey": "k", "source": "webhook", "triggerNodeId": "t", "graph": answer_graph(check), "payload": payload }),
            NOW,
        )
        .unwrap();
    let run = started["run"].clone();
    (store, run)
}

#[test]
fn answer_fields_fill_the_agent_task_the_check_and_the_texts() {
    let (mut host, run) = answer_run("count > 2 and level = high");
    let run_id = run["id"].as_str().unwrap().to_owned();
    let first = plan(&run, &[], "Triage", "UTC", NOW);
    assert_eq!(first.declined, None);
    assert_eq!(first.dispatches.len(), 1, "{:?}", first.dispatches);
    let agent = &first.dispatches[0];
    assert!(
        agent.input.starts_with("The workflow \"Triage\" gives you one step.\n\nHandle \"Hi\" x3\n\nGive your answer with the codebot.workflow_answer tool"),
        "{}",
        agent.input
    );
    assert!(agent.input.contains("- summary: text\n- level: one of \"high\", \"low\""), "{}", agent.input);
    // The approval question reads the values the way a person does (a list joined by commas, text without quotes).
    assert!(
        first.notices.contains(&json!({ "kind": "approval", "workflowId": "w", "workflowTitle": "Triage", "text": "Send Hi with a, b?" })),
        "{:?}",
        first.notices
    );
    apply(&mut host, &run_id, &first.ops);
    let agent_row = host.steps(&run_id).into_iter().find(|s| s["nodeId"] == "a").unwrap();
    host.settle_step(
        agent_row["id"].as_str().unwrap(),
        &json!({ "status": "done", "output": "{\"summary\":\"Looks fine\",\"level\":\"high\"}" }),
        NOW + 1,
    );
    let second = plan(&host.run(&run_id), &host.steps(&run_id), "Triage", "UTC", NOW + 2);
    // The check passes: the yes branch runs with the filled message and title, the no branch is skipped.
    let settled: Vec<(&str, &Value)> = second
        .ops
        .iter()
        .filter_map(|op| match op {
            Op::SettleStep { request_id, end } => Some((request_id.as_str(), end)),
            _ => None,
        })
        .collect();
    let condition = settled.iter().find(|(id, _)| id.ends_with(":c:1")).unwrap().1;
    assert_eq!(condition["branch"], "yes");
    assert!(second.notices.contains(&json!({
        "kind": "output", "workflowId": "w", "workflowTitle": "Level high", "text": "Count 3 for Hi: Looks fine",
    })), "{:?}", second.notices);
    let skipped = second.ops.iter().any(|op| matches!(op, Op::AddStep { input, .. } if input["nodeId"] == "no" && input["status"] == "skipped"));
    assert!(skipped, "{:?}", second.ops);
    assert_eq!(second.status.as_deref(), Some("approval"));
}

#[test]
fn a_check_that_fails_takes_the_no_branch() {
    let (mut host, run) = answer_run("count > 5 or level = low");
    let run_id = run["id"].as_str().unwrap().to_owned();
    let first = plan(&run, &[], "x", "UTC", NOW);
    apply(&mut host, &run_id, &first.ops);
    let agent_row = host.steps(&run_id).into_iter().find(|s| s["nodeId"] == "a").unwrap();
    host.settle_step(agent_row["id"].as_str().unwrap(), &json!({ "status": "done", "output": "{\"summary\":\"s\",\"level\":\"HIGH\"}" }), NOW);
    let second = plan(&host.run(&run_id), &host.steps(&run_id), "x", "UTC", NOW + 1);
    let branch = second.ops.iter().find_map(|op| match op {
        Op::SettleStep { request_id, end } if request_id.ends_with(":c:1") => Some(end["branch"].clone()),
        _ => None,
    });
    assert_eq!(branch, Some(json!("no")));
    // The no branch gets the text of the condition (both of its inputs), not an answer of one step.
    let no_input = second.ops.iter().find_map(|op| match op {
        Op::AddStep { input, .. } if input["nodeId"] == "no" => input["input"].as_str().map(str::to_owned),
        _ => None,
    });
    assert!(no_input.unwrap().starts_with("Input 1:\n\n{\"summary\":\"s\""));
}

#[test]
fn a_plain_output_reads_a_json_answer_as_lines() {
    let graph = json!({
        "nodes": [
            { "id": "t", "kind": "trigger", "fields": {} },
            { "id": "a", "kind": "agent", "fields": { "agentId": "x", "answer": "summary: text; done: yes/no; tags: list" } },
            { "id": "o", "kind": "output", "fields": { "target": "app" } },
        ],
        "edges": [
            { "id": "e1", "from": "t", "to": "a", "type": "text" },
            { "id": "e2", "from": "a", "to": "o", "type": "text" },
        ],
    });
    let (mut host, run) = run_in_store(&graph);
    let run_id = run["id"].as_str().unwrap().to_owned();
    apply(&mut host, &run_id, &plan(&run, &[], "x", "UTC", NOW).ops);
    let agent_row = host.steps(&run_id).into_iter().find(|s| s["nodeId"] == "a").unwrap();
    let answer = "{\"summary\":\"ok\",\"done\":true,\"tags\":[\"a\",\"b\"]}";
    host.settle_step(agent_row["id"].as_str().unwrap(), &json!({ "status": "done", "output": answer }), NOW);
    let second = plan(&host.run(&run_id), &host.steps(&run_id), "x", "UTC", NOW + 1);
    assert_eq!(
        second.notices,
        vec![json!({ "kind": "output", "workflowId": "w", "workflowTitle": "x", "text": "summary: ok\ndone: yes\ntags: a, b" })]
    );
    assert_eq!(second.status.as_deref(), Some("done"));
}

#[test]
fn an_invalid_check_or_a_missing_field_fails_the_step() {
    let (mut host, run) = answer_run("count >");
    let run_id = run["id"].as_str().unwrap().to_owned();
    let first = plan(&run, &[], "x", "UTC", NOW);
    apply(&mut host, &run_id, &first.ops);
    let agent_row = host.steps(&run_id).into_iter().find(|s| s["nodeId"] == "a").unwrap();
    host.settle_step(agent_row["id"].as_str().unwrap(), &json!({ "status": "done", "output": "{}" }), NOW);
    let second = plan(&host.run(&run_id), &host.steps(&run_id), "x", "UTC", NOW + 1);
    let error = second.ops.iter().find_map(|op| match op {
        Op::SettleStep { request_id, end } if request_id.ends_with(":c:1") => Some(end["error"].clone()),
        _ => None,
    });
    assert_eq!(error, Some(json!("The check of this step is not valid. Correct it, then run the step again.")));

    // A template that no step before it gives fails the step with the setup text.
    let mut value = answer_graph("count > 1");
    value["nodes"][5]["fields"]["question"] = json!("Send {{nothing}}?");
    let mut store = MemoryRunStore::new();
    store.create_workflow("w");
    let run = store
        .start_run(&json!({ "workflowId": "w", "idempotencyKey": "k2", "source": "webhook", "triggerNodeId": "t", "graph": value, "payload": "{}" }), NOW)
        .unwrap()["run"]
        .clone();
    let planned = plan(&run, &[], "x", "UTC", NOW);
    let error = planned.ops.iter().find_map(|op| match op {
        Op::SettleStep { request_id, end } if request_id.ends_with(":q:1") => Some(end["error"].clone()),
        _ => None,
    });
    assert_eq!(
        error,
        Some(json!("The answer fields of this workflow have a problem here: nothing. Correct the workflow, then run the step again."))
    );
}

#[test]
fn a_field_of_a_failed_source_ends_the_join_step() {
    let graph = json!({
        "nodes": [
            { "id": "t", "kind": "trigger", "fields": {} },
            { "id": "a", "kind": "agent", "fields": { "agentId": "x", "answer": "verdict: text" } },
            { "id": "b", "kind": "prompt", "fields": { "text": "context" } },
            { "id": "m", "kind": "llm", "fields": { "prompt": "Judge {{verdict}}" } },
        ],
        "edges": [
            { "id": "e1", "from": "t", "to": "a", "type": "text" },
            { "id": "e2", "from": "t", "to": "b", "type": "text" },
            { "id": "e3", "from": "a", "to": "m", "type": "text" },
            { "id": "e4", "from": "b", "to": "m", "type": "text" },
        ],
    });
    let (mut host, run) = run_in_store(&graph);
    let run_id = run["id"].as_str().unwrap().to_owned();
    let first = plan(&run, &[], "x", "UTC", NOW);
    apply(&mut host, &run_id, &first.ops);
    let agent_row = host.steps(&run_id).into_iter().find(|s| s["nodeId"] == "a").unwrap();
    host.settle_step(agent_row["id"].as_str().unwrap(), &json!({ "status": "failed", "error": "boom" }), NOW);
    let second = plan(&host.run(&run_id), &host.steps(&run_id), "x", "UTC", NOW + 1);
    let error = second.ops.iter().find_map(|op| match op {
        Op::SettleStep { request_id, end } if request_id.ends_with(":m:1") => Some(end["error"].clone()),
        _ => None,
    });
    assert_eq!(
        error,
        Some(json!("These fields have no value, because the step that gives them did not finish: verdict. Run that step again first."))
    );
    assert!(second.dispatches.is_empty());
    assert_eq!(second.status.as_deref(), Some("failed"));
}

#[test]
fn unsupported_nodes_fail_the_step_and_the_run() {
    let mut value = graph(json!([]));
    // An asset with no file cannot run.
    value["nodes"][3]["kind"] = json!("asset");
    value["nodes"][3]["fields"] = json!({});
    let (mut host, run) = run_in_store(&value);
    // Run the prompt and the agent by hand, so that only the empty asset is left.
    let first = plan(&run, &[], "x", "UTC", NOW);
    assert_eq!(first.dispatches.len(), 1);
    for op in &first.ops {
        match op {
            Op::AddStep { input, .. } => {
                host.add_step(input, NOW).unwrap();
            }
            Op::SettleStep { request_id, end } => {
                let node = request_id.split(':').nth(1).unwrap();
                let id = host.steps(run["id"].as_str().unwrap()).iter().find(|s| s["nodeId"] == node).unwrap()["id"]
                    .as_str()
                    .unwrap()
                    .to_string();
                host.settle_step(&id, end, NOW);
            }
            Op::AwaitApproval { .. } => {}
        }
    }
    let agent_id = host.steps(run["id"].as_str().unwrap()).iter().find(|s| s["nodeId"] == "a").unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();
    host.settle_step(&agent_id, &json!({ "status": "done", "output": "text" }), NOW);
    let second =
        plan(&host.run(run["id"].as_str().unwrap()), &host.steps(run["id"].as_str().unwrap()), "x", "UTC", NOW + 1);
    assert_eq!(second.status.as_deref(), Some("failed"));
    let Op::SettleStep { end, .. } = second.ops.last().unwrap() else { panic!() };
    assert_eq!(end["error"], "This version of CodeBot cannot run image, file and message steps yet.");
}

#[test]
fn channel_outputs_and_model_steps_are_dispatched() {
    let mut value = graph(json!([{ "id": "m", "kind": "llm", "fields": {} }]));
    value["nodes"][3]["fields"]["target"] = json!("slack");
    value["edges"].as_array_mut().unwrap().push(json!({ "id": "e5", "from": "p", "to": "m", "type": "text" }));
    let run = run_json(&value);
    let planned = plan(&run, &[], "x", "UTC", NOW);
    let kinds: Vec<&str> = planned.dispatches.iter().map(|d| d.kind.as_str()).collect();
    assert!(kinds.contains(&"llm") && kinds.contains(&"agent"), "{kinds:?}");
}

#[test]
fn a_schedule_trigger_writes_the_run_time_lines() {
    let mut value = graph(json!([]));
    value["nodes"][0]["fields"] = json!({ "trigger": "schedule", "timezone": "Europe/London" });
    let mut run = run_json(&value);
    run["payload"] = Value::Null;
    run["scheduledFor"] = json!("2027-01-15T09:00:00.000Z");
    let planned = plan(&run, &[], "x", "UTC", NOW);
    let Op::SettleStep { end, .. } = &planned.ops[1] else { panic!("{:?}", planned.ops) };
    let output = end["output"].as_str().unwrap();
    assert!(
        output.starts_with(
            "Run time: 2027-01-15T09:00:00.000Z\nLocal time of this run: Friday, 2027-01-15 09:00 in Europe/London"
        ),
        "{output}"
    );
}

#[test]
fn an_add_step_op_names_the_planned_id_that_later_sources_use() {
    let run = run_json(&graph(json!([])));
    let first = plan(&run, &[], "x", "UTC", NOW);
    let added: Vec<(&String, &Value)> = first
        .ops
        .iter()
        .filter_map(|op| match op {
            Op::AddStep { step_id, input } => Some((step_id, input)),
            _ => None,
        })
        .collect();
    let prompt = added.iter().find(|(_, input)| input["nodeId"] == "p").unwrap().0;
    let agent = added.iter().find(|(_, input)| input["nodeId"] == "a").unwrap().1;
    let sources = agent["sources"].as_array().unwrap();
    assert!(sources.iter().any(|source| source["stepId"] == json!(prompt)), "{sources:?}");
    let value = first.ops.iter().find(|op| matches!(op, Op::AddStep { .. })).unwrap().to_value();
    assert!(value["stepId"].as_str().is_some_and(|id| !id.is_empty()), "{value}");
}
