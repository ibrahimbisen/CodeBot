//! The router: which handler answers, the feature gate, the unknown sender, and how a failure is worded or escapes.
//! (The handlers themselves are compared with the TypeScript in `tools.rs` and `agent_memories.rs`.)

use codebot_runtime::tool_catalog::Gate;
use codebot_runtime::tools::data::{AgentTables, Check, DataTools};
use codebot_runtime::tools::router::{Ctx, Handler, Outcome, Router, RouterHost};
use codebot_runtime::tools::sidebar::{AgentSidebar, SidebarTools};
use codebot_runtime::tools::skills::{LocalSkillTools, SkillEvent, SkillTools};
use codebot_runtime::tools::{HandlerResult, ToolCall, ToolError, tool_failure, tool_result};
use serde_json::{Value, json};
use std::cell::RefCell;
use std::collections::{BTreeSet, HashMap};
use std::rc::Rc;

#[derive(Default)]
struct Host {
    threads: HashMap<String, String>,
    routines_on: bool,
    remembered: Rc<RefCell<Vec<(String, String)>>>,
}

fn scrub(text: &str) -> String {
    text.replace("secret-1", "[hidden]")
}

impl RouterHost for Host {
    fn agent_for_thread(&mut self, thread_id: &str) -> Option<String> {
        self.threads.get(thread_id).cloned()
    }
    fn gate(&self) -> Gate {
        Gate {
            features: HashMap::from([("routines".to_string(), self.routines_on)]),
            browser: false,
            ..Gate::default()
        }
    }
    fn redact_mcp(&self, text: &str) -> String {
        scrub(text)
    }
    fn redact_mcp_for_agent(&self, text: &str) -> String {
        scrub(text)
    }
    fn redact_text(&self, text: &str) -> String {
        scrub(text)
    }
    fn remember_tool_failure(&mut self, thread_id: &str, tool: &str, _answer: &Value) {
        self.remembered
            .borrow_mut()
            .push((thread_id.to_string(), tool.to_string()));
    }
}

fn host() -> Host {
    Host {
        threads: HashMap::from([("thread-1".to_string(), "agent-1".to_string())]),
        ..Host::default()
    }
}

fn call(tool: &str, args: Value) -> ToolCall {
    ToolCall::new("thread-1", "turn-1", "call-1", tool, args)
}

struct Fixed(&'static str, Value);

impl Handler for Fixed {
    fn tools(&self) -> Vec<String> {
        vec![self.0.to_string()]
    }
    fn handle(&mut self, _call: &ToolCall, _ctx: &Ctx<'_>) -> HandlerResult {
        Ok(Some(tool_result(&self.1)))
    }
}

struct NoTables;
impl AgentTables for NoTables {
    fn list(&mut self) -> Result<Check<Value>, String> {
        Err("the database host is down".into())
    }
    fn query(&mut self, _: &str, _: &[Value]) -> Result<Check<Value>, String> {
        Ok(Check::Ok(
            json!({ "columns": [], "rows": [], "truncated": false }),
        ))
    }
    fn execute(&mut self, _: &str, _: &str, _: &[Value]) -> Result<Check<Value>, String> {
        Ok(Check::Fail("no".into()))
    }
    fn remove(&mut self, _: &str, _: &str) -> Result<Check<Value>, String> {
        Ok(Check::Fail("no".into()))
    }
}

struct BrokenSidebar;
impl AgentSidebar for BrokenSidebar {
    fn snapshot(&mut self) -> Value {
        json!({ "sections": [{ "id": "s1" }] })
    }
    fn mutate(&mut self, _: &Value, _: &BTreeSet<String>) -> Result<Value, String> {
        Err("secret-1 could not be written".into())
    }
}

struct FailingSkills;
impl LocalSkillTools for FailingSkills {
    fn create(&mut self, _: &Value) -> Result<Value, String> {
        Err("secret-1 is not a skill folder".into())
    }
    fn revise(&mut self, _: &Value) -> Result<Value, String> {
        Err("no".into())
    }
    fn list(&mut self) -> Result<(Vec<Value>, Vec<Value>), String> {
        Ok((vec![], vec![]))
    }
    fn get(&mut self, _: &Value) -> Result<Value, String> {
        Err("no".into())
    }
    fn install(&mut self, _: &Value) -> Result<Value, String> {
        Err("no".into())
    }
    fn list_installed(&mut self, _: &str) -> Result<Vec<Value>, String> {
        Ok(vec![])
    }
    fn set_enabled(&mut self, _: &Value) -> Result<Value, String> {
        Err("no".into())
    }
    fn uninstall(&mut self, _: &str, _: &str) -> Result<(), String> {
        Ok(())
    }
    fn target_agent(&mut self, requested: Option<&str>, sender: &str) -> Result<String, String> {
        Ok(requested.unwrap_or(sender).to_string())
    }
    fn changed(&mut self, _: &str, _: &ToolCall, _: &SkillEvent) -> Result<(), String> {
        Ok(())
    }
}

fn router(host: Host) -> Router<Host> {
    let handlers: Vec<Box<dyn Handler>> = vec![
        Box::new(SkillTools {
            api: Some(FailingSkills),
        }),
        Box::new(SidebarTools {
            sidebar: Some(BrokenSidebar),
            agent_ids: Box::new(|| BTreeSet::from(["agent-1".to_string()])),
            channel_ids: Box::new(BTreeSet::new),
        }),
        Box::new(DataTools {
            tables: Some(NoTables),
        }),
        Box::new(Fixed("list_routines", json!({ "routines": [] }))),
    ];
    Router::new(host, handlers)
}

fn text_of(answer: &Value) -> String {
    answer["contentItems"][0]["text"]
        .as_str()
        .unwrap()
        .to_string()
}

#[test]
fn a_tool_that_no_handler_owns_is_left_to_the_caller() {
    let mut router = router(host());
    assert_eq!(
        router.call(&call("send_message", json!({}))),
        Outcome::NotHandled
    );
    assert!(router.owns("query_data") && !router.owns("send_message"));
}

#[test]
fn an_unknown_sender_is_an_error_that_escapes() {
    let mut router = router(Host::default());
    assert_eq!(
        router.call(&call("list_tables", json!({}))),
        Outcome::Error("Error: The sending CodeBot agent is unknown.".into())
    );
}

#[test]
fn an_unknown_sender_of_a_correctable_tool_gets_a_worded_failure() {
    // As in TypeScript (and `NetRouter`): the thrown error is worded for the model and remembered for feedback.
    let remembered = Rc::new(RefCell::new(Vec::new()));
    let mut router = router(Host {
        remembered: remembered.clone(),
        ..Host::default()
    });
    let Outcome::Answer(answer) = router.call(&call("list_sections", json!({}))) else {
        panic!("a worded failure")
    };
    assert_eq!(answer["success"], false, "{answer}");
    assert_eq!(answer, tool_failure("The sending CodeBot agent is unknown."));
    assert_eq!(remembered.borrow().len(), 1);
    assert_eq!(remembered.borrow()[0].1, "list_sections");
}

#[test]
fn a_tool_of_a_feature_that_is_off_is_refused_and_runs_when_it_is_on() {
    let mut off = router(host());
    let Outcome::Answer(answer) = off.call(&call("list_routines", json!({}))) else {
        panic!("answer")
    };
    assert_eq!(answer["success"], false);
    assert!(text_of(&answer).contains("the feature is off"), "{answer}");
    let mut on = router(Host {
        routines_on: true,
        ..host()
    });
    assert_eq!(
        on.call(&call("list_routines", json!({}))),
        Outcome::Answer(tool_result(&json!({ "routines": [] })))
    );
}

#[test]
fn a_sidebar_failure_is_worded_for_the_model_and_redacted() {
    let remembered = Rc::new(RefCell::new(Vec::new()));
    let mut router = router(Host {
        remembered: remembered.clone(),
        ..host()
    });
    // a wrong argument: zod's issue in plain words, then the retry line
    let Outcome::Answer(bad) = router.call(&call("create_section", json!({ "name": 5 }))) else {
        panic!("answer")
    };
    assert_eq!(
        bad,
        tool_failure(
            "name: Invalid input: expected string, received number Correct the arguments and retry."
        )
    );
    let Outcome::Answer(unknown_key) = router.call(&call(
        "delete_section",
        json!({ "sectionId": "s1", "extra": true }),
    )) else {
        panic!("answer")
    };
    assert_eq!(
        unknown_key,
        tool_failure("Unrecognized key: \"extra\". Remove it. Correct the arguments and retry.")
    );
    // the store fails: its message, redacted
    let Outcome::Answer(failed) = router.call(&call("create_section", json!({ "name": "Work" })))
    else {
        panic!("answer")
    };
    assert_eq!(failed, tool_failure("[hidden] could not be written"));
    assert_eq!(
        remembered.borrow().len(),
        3,
        "each failed answer is remembered for the thread"
    );
}

#[test]
fn a_data_failure_escapes_as_an_error() {
    let mut router = router(host());
    assert_eq!(
        router.call(&call("list_tables", json!({}))),
        Outcome::Error("the database host is down".into())
    );
    let Outcome::Error(message) = router.call(&call("query_data", json!({ "sql": 5 }))) else {
        panic!("error")
    };
    assert!(
        message.contains("Invalid input: expected string, received number"),
        "{message}"
    );
    // a statement that the tables refuse is an answer, not an error
    let Outcome::Answer(refused) =
        router.call(&call("execute_data", json!({ "sql": "drop table t" })))
    else {
        panic!("answer")
    };
    assert_eq!(refused["success"], false);
}

#[test]
fn a_skill_failure_is_always_an_answer_with_redacted_text() {
    let mut router = router(host());
    let Outcome::Answer(answer) = router.call(&call(
        "create_skill",
        json!({ "sourcePath": "skills/mine" }),
    )) else {
        panic!("answer")
    };
    assert_eq!(answer["success"], false);
    assert_eq!(text_of(&answer), "[hidden] is not a skill folder");
    // a wrong argument too: the zod message as it is
    let Outcome::Answer(invalid) = router.call(&call("create_skill", json!({}))) else {
        panic!("answer")
    };
    assert_eq!(invalid["success"], false);
    assert!(
        text_of(&invalid).contains("\"path\": [\n      \"sourcePath\"\n    ]"),
        "{}",
        text_of(&invalid)
    );
}

#[test]
fn tool_error_texts() {
    assert_eq!(ToolError::failed("boom").display_text(), "Error: boom");
    assert_eq!(ToolError::Other("plain".into()).display_text(), "plain");
    assert_eq!(ToolError::failed("boom").message(), "boom");
}
