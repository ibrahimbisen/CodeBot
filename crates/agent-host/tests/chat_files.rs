//! Files and pages that a tool or a thread puts into a chat while other work changes the same chat.
#[path = "support/agent_world.rs"]
mod agent_world;

use agent_world::world;
use codebot_agent_host::mailbox::Io;
use codebot_agent_host::mailbox::files::GeneratedInput;
use codebot_agent_host::threads::tasks;
use codebot_agent_host::tools::attachments::attach_files;
use codebot_agent_host::tools::host_env::HostEnv;
use codebot_agent_host::AgentHost;
use codebot_runtime::conversation_runtime::Target;
use serde_json::{Value, json};
use std::future::{Future, poll_fn};
use std::path::Path;
use std::pin::pin;
use std::sync::Arc;
use std::task::Poll;
use std::time::Duration;

fn chat(host: &Arc<AgentHost>, agent: &str) -> Value {
    host.conversation().with(host, |runtime| runtime.ensure_snapshot(agent, None)).unwrap().unwrap()
}

fn edit(host: &Arc<AgentHost>, target: &Target, change: impl FnOnce(&mut Value)) {
    host.conversation().with(host, |runtime| runtime.edit_snapshot(target, change)).unwrap().unwrap();
}

fn has_message(chat: &Value, wanted: impl Fn(&Value) -> bool) -> bool {
    chat["messages"].as_array().is_some_and(|messages| messages.iter().any(wanted))
}

#[tokio::test(flavor = "multi_thread")]
async fn what_comes_while_files_are_attached_stays_in_the_chat() {
    let world = world().await;
    let agent = world.agent.clone();
    let after = world
        .host
        .run(move |host| async move {
            let thread = chat(&host, &agent)["threadId"].as_str().unwrap().to_string();
            let target = Target::Agent(agent.clone());
            edit(&host, &target, |live| live["activeTurnId"] = json!("turn-1"));
            let workspace = host.store().unwrap().existing(&agent).unwrap()["workspacePath"].as_str().unwrap().to_string();
            std::fs::create_dir_all(&workspace).unwrap();
            let file = Path::new(&workspace).join("report.txt").display().to_string();
            std::fs::write(&file, "report").unwrap();
            let env = HostEnv::detached(&host);
            let params = json!({ "threadId": thread, "turnId": "turn-1", "callId": "call-1" });
            let paths = [file];
            let mut attached = pin!(attach_files(&env, &agent, &params, &paths, None));
            assert!(poll_fn(|cx| Poll::Ready(attached.as_mut().poll(cx).is_pending())).await);
            edit(&host, &target, |live| {
                live["activeTurnId"] = Value::Null;
                live["messages"].as_array_mut().unwrap().push(json!({
                    "id": "later",
                    "turnId": "turn-1",
                    "author": "assistant",
                    "source": "assistant",
                    "text": "Done.",
                    "createdAt": codebot_db::schema::now_iso(),
                    "status": "completed",
                }));
            });
            attached.await.unwrap_or_else(|error| panic!("{}", error.message()));
            chat(&host, &agent)
        })
        .await
        .unwrap();
    assert!(has_message(&after, |message| message["itemType"] == "agent_attachment"), "{after}");
    assert!(has_message(&after, |message| message["id"] == "later"), "{after}");
    assert_eq!(after["activeTurnId"], Value::Null);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_page_that_a_thread_made_stays_in_the_main_chat() {
    let world = world().await;
    let agent = world.agent.clone();
    let after = world
        .host
        .run(move |host| async move {
            let main = chat(&host, &agent)["threadId"].as_str().unwrap().to_string();
            let task = tasks::create(&host, &agent, "Make a page", "agent").unwrap();
            let thread = task.thread_id.clone();
            let page = host
                .mailbox()
                .stage_generated_file(
                    GeneratedInput {
                        source_path: None,
                        bytes: Some(b"<p>Page</p>".to_vec()),
                        kind: None,
                        name: Some("page.html".into()),
                        mime_type: Some("text/html".into()),
                        owner_agent_id: Some(agent.clone()),
                        owner_thread_id: Some(Some(thread.clone())),
                    },
                    Io::Spawn,
                )
                .await
                .unwrap();
            let file = page["id"].as_str().unwrap().to_string();
            let mut run =
                host.conversation().with(&host, |runtime| runtime.ensure_snapshot(&agent, Some(&thread))).unwrap().unwrap();
            run["messages"] = json!([{
                "id": "page-1",
                "turnId": "turn-2",
                "author": "assistant",
                "source": "assistant",
                "text": "Page",
                "createdAt": codebot_db::schema::now_iso(),
                "status": "completed",
                "itemType": "visual-reply:300",
                "attachments": [page],
            }]);
            let saved = host.mailbox().with(|store| {
                store.persist_generated_attachments_with_conversation(&run, "response.visual-added", &json!({}), &[file])
            });
            edit(&host, &Target::Execution(thread.clone()), |live| *live = saved.unwrap());
            host.emit(json!({
                "type": "turn-completed",
                "agentId": agent,
                "threadId": thread,
                "turnId": "turn-2",
                "status": "completed",
            }));
            let shown = tasks::visual_reply_message_id(&main, &thread, "page-1");
            for _ in 0..200 {
                let ids = [shown.clone()];
                let stored = host.store().unwrap().database().with(|db| {
                    codebot_db::conversation_queries::read_conversation_messages(db.connection(), &agent, Some(&main), &ids)
                });
                if !stored.unwrap().is_empty() {
                    return (shown, chat(&host, &agent));
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            panic!("The page of the thread is not in the main chat.");
        })
        .await
        .unwrap();
    let (shown, after) = after;
    assert!(has_message(&after, |message| message["id"] == shown.as_str()), "{after}");
}
