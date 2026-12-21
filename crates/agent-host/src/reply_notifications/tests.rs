use super::*;
use async_trait::async_trait;
use codebot_app_services::{AgentService, RemoteServers, ServiceError};
use serde_json::json;
use std::sync::Mutex;
use super::content::{self, Channel};
use super::retained::Retained;
use crate::notification_text::Translator;

mod people;
mod people_more;

/// `plainPreview` of the TypeScript on the same texts (recorded with `bun`, `packages/team-client`).
#[test]
fn the_plain_preview_is_the_one_of_the_typescript() {
    let cases: [(String, Option<&str>); 9] = [
        ("Done. I fixed the bug in `src/app.ts` and ran the tests. Everything passes.".into(), Some("Done. I fixed the bug in src/app.ts and ran the tests. Everything passes.")),
        ("# Report\n\nThe build is green. See e.g. the log. Then deploy.\n\n- first item\n- second item\n\nMore text here that goes on and on and on and on and on and on and on and on and on.".into(), Some("The build is green. See e.g. the log. Then deploy. first item second item")),
        ("I ran `functions.read_file` and mcp__fs__list_dir_entries for you. The key is [redacted-token] ok.".into(), Some("I ran read file and list dir entries for you. The key is ••• ok.")),
        ("```\nnpm test\n```".into(), Some("npm test")),
        ("Fait. 日本語のテスト。次の文です。".into(), Some("Fait. 日本語のテスト。次の文です。")),
        ("Title\n=====\n\nBody **bold** and _it_ [link](http://a.b) text.".into(), Some("Body bold and it link text.")),
        ("   ".into(), None),
        ("Dr. Smith said hello. Then left.".into(), Some("Dr. Smith said hello. Then left.")),
        ("x".repeat(300), None),
    ];
    for (input, expected) in &cases[..8] {
        assert_eq!(plain_preview(input).as_deref(), *expected, "{input:?}");
    }
    let long = plain_preview(&cases[8].0).unwrap();
    assert_eq!(long, format!("{}…", "x".repeat(199)));
}

fn turn(status: &str) -> Value {
    json!({ "type": "turn-completed", "agentId": "a1", "threadId": "t1", "turnId": "u1", "status": status })
}

fn server(level: &str, muted: bool) -> Value {
    json!({ "id": "local", "notificationLevel": level, "notificationsMuted": muted })
}

#[test]
fn the_level_follows_the_server_the_agent_the_hidden_list_and_the_kind() {
    let level = |event: &Value, server: Value, enabled: bool, own: Option<&str>, hidden: bool| {
        let levels: Levels = own.map(|own| Levels::from([("a1".to_owned(), own.to_owned())])).unwrap_or_default();
        let hide = HashSet::from(["a1".to_owned()]);
        content::event_level(event, &server, enabled, Some(&levels), hidden.then_some(&hide))
    };
    let done = turn("completed");
    let prompt = json!({ "type": "prompt", "agentId": "a1", "threadId": "t1", "requestId": 4, "questions": [] });
    assert_eq!(level(&done, server("all", false), true, None, false), Some("all"));
    assert_eq!(level(&done, server("all", false), false, None, false), None, "desktop notifications off");
    assert_eq!(level(&done, server("all", true), true, None, false), None, "muted");
    assert_eq!(level(&done, server("nothing", false), true, None, false), None);
    assert_eq!(level(&done, server("needs-me", false), true, None, false), None, "a reply needs nobody");
    assert_eq!(level(&prompt, server("needs-me", false), true, None, false), Some("needs-me"));
    assert_eq!(level(&prompt, server("all", false), true, None, false), Some("all"));
    assert_eq!(level(&done, server("needs-me", false), true, Some("all"), false), Some("all"));
    assert_eq!(level(&done, server("all", false), true, Some("needs-me"), false), None);
    // The own level `nothing` of an agent is its mute: no reply, but a question and an approval come through.
    let approval = json!({ "type": "approval", "approval": { "agentId": "a1", "threadId": "t1", "kind": "command" } });
    assert_eq!(level(&done, server("all", false), true, Some("nothing"), false), None, "muted: no reply");
    assert_eq!(level(&prompt, server("all", false), true, Some("nothing"), false), Some("needs-me"), "muted: a question");
    assert_eq!(level(&approval, server("all", false), true, Some("nothing"), false), Some("needs-me"), "muted: an approval");
    assert_eq!(level(&prompt, server("nothing", false), true, Some("nothing"), false), None, "the server level wins");
    assert_eq!(level(&prompt, server("all", true), true, Some("nothing"), false), None, "the server is muted");
    // A hidden agent under `all` counts `needs-me`, unless it has a level of its own.
    assert_eq!(level(&done, server("all", false), true, None, true), None);
    assert_eq!(level(&prompt, server("all", false), true, None, true), Some("needs-me"));
    assert_eq!(level(&done, server("all", false), true, Some("all"), true), Some("all"));
    // A usage limit takes the server's level and no agent's; a sub-agent failure is like a reply.
    let usage = json!({ "type": "usage-limit-reached", "agentId": "a1", "provider": "codex", "agentCount": 2, "resetsAt": null });
    assert_eq!(level(&usage, server("needs-me", false), true, Some("nothing"), false), Some("needs-me"));
    assert_eq!(level(&usage, server("nothing", false), true, None, false), None);
    let failed = json!({ "type": "subagent-failed", "agentId": "a1", "threadId": "t1", "title": "x" });
    assert_eq!(level(&failed, server("all", false), true, None, false), Some("all"));
    assert_eq!(level(&json!({ "type": "status" }), server("all", false), true, None, false), None);
}

#[test]
fn the_click_payload_is_the_opened_event() {
    let reply = Reply {
        title: "A".into(),
        body: "b".into(),
        server_id: "s2".into(),
        agent_id: "a1".into(),
        thread_id: Some("t1".into()),
        channel_id: None,
        direct_member_id: None,
        opens: true,
    };
    assert_eq!(reply.opened_payload(), json!({ "serverId": "s2", "agentId": "a1", "threadId": "t1" }));
    let channel = Reply { channel_id: Some("c1".into()), thread_id: None, ..reply };
    assert_eq!(channel.opened_payload(), json!({ "serverId": "s2", "agentId": "a1", "threadId": null, "channelId": "c1" }));
}

#[test]
fn the_limits_are_the_typescript_ones() {
    let source = include_str!("../../../../packages/team-client/src/agent-notifications.ts");
    assert!(source.contains(&format!("const PREVIEW_LIMIT = {PREVIEW_LIMIT};")));
    assert!(source.contains(&format!("const SUMMARY_LIMIT = {SUMMARY_LIMIT};")));
    assert!(source.contains("const REPLY_READ_LIMIT = 2_000;"));
    assert!(source.contains(&format!("const START_FAILED_CODE = \"{}\";", "delivery_start_failed")));
    let forwarders = include_str!("../../../../src/main/renderer-forwarders.ts");
    assert!(forwarders.contains(&format!("const ANSWER_LOOKUP_LIMIT = {ANSWER_LOOKUP_LIMIT};")));
    assert!(forwarders.contains(&format!("const CHANNEL_READ_GAP_MS = {CHANNEL_READ_GAP_MS};")));
    let desktop = include_str!("../../../../src/main/desktop-notifications.ts");
    assert!(desktop.contains(&format!("RETAINED_NOTIFICATION_LIMIT = {}", retained::RETAINED_NOTIFICATION_LIMIT)));
    let routes = include_str!("../../../../packages/contracts/src/team-protocol/channel-attention-v1.ts");
    assert!(routes.contains(CHANNEL_ATTENTION));
    assert!(include_str!("../../../../packages/contracts/src/team-protocol/current.ts").contains(HIDDEN_WORK));
}

// ---- the texts of each kind ----

fn agent(notifications: bool) -> Vec<Value> {
    vec![json!({ "id": "a1", "name": "Ada", "threadId": "t0", "notifications": notifications })]
}

fn text_of(event: Value, level: &str, preview: Option<&str>, channel: Option<&Channel>) -> Option<Content> {
    let preview = preview.map(|reply| Preview { reply: Some(reply.to_owned()) });
    content::for_agent_event(&event, &agent(true), &Translator::for_locale("en"), level, preview.as_ref(), channel)
}

#[test]
fn a_prompt_says_its_question_or_that_it_needs_input() {
    let prompt = json!({ "type": "prompt", "agentId": "a1", "threadId": "t1", "requestId": 1, "questions": [{ "question": "Which **folder**?" }] });
    let on = text_of(prompt.clone(), "needs-me", Some(""), None).unwrap();
    assert_eq!((on.title.as_str(), on.body.as_str(), on.thread_id.as_deref()), ("Ada", "Which folder?", Some("t1")));
    assert_eq!(text_of(prompt, "needs-me", None, None).unwrap().body, "Needs your input.");
    let none = json!({ "type": "prompt", "agentId": "a1", "threadId": null, "requestId": 1, "questions": [] });
    let body = text_of(none, "all", Some(""), None).unwrap();
    assert_eq!(body.body, "Needs your input.");
    assert_eq!(body.thread_id.as_deref(), Some("t0"), "the agent's own thread when the event has none");
}

#[test]
fn an_approval_says_the_command_or_the_reason() {
    let approval = |kind: &str, command: Value, reason: Value| {
        json!({ "type": "approval", "approval": { "agentId": "a1", "threadId": "t1", "requestId": "r", "kind": kind, "command": command, "reason": reason } })
    };
    let said = |event: Value, preview: bool| text_of(event, "needs-me", preview.then_some(""), None).unwrap().body;
    assert_eq!(said(approval("command", json!("rm -rf  build"), json!("clean")), true), "Needs your approval: rm -rf build");
    assert_eq!(said(approval("command", json!(""), json!("Needs the network.")), true), "Needs your approval: Needs the network.");
    assert_eq!(said(approval("file", json!("ls"), json!("Write a file.")), true), "Needs your approval: Write a file.");
    assert_eq!(said(approval("command", json!("ls"), json!(null)), false), "Needs your approval.");
    assert_eq!(said(approval("file", json!(null), json!(null)), true), "Needs your approval.");
    let secret = said(approval("command", json!("curl -H 'x: sk-ant-api03-abcdefghijklmnopqrstuvwxyz0123456789'"), json!(null)), true);
    assert!(!secret.contains("abcdefghijklmnop"), "{secret}");
}

#[test]
fn a_browser_step_a_failure_and_a_reply_follow_their_level() {
    let step = json!({ "type": "browser-takeover-requested", "request": { "agentId": "a1", "threadId": "t1", "requestId": "b" } });
    assert_eq!(text_of(step, "needs-me", None, None).unwrap().body, "Needs you to finish a step in the browser.");
    let sub = json!({ "type": "subagent-failed", "agentId": "a1", "threadId": "t1", "title": "Check the logs" });
    assert_eq!(text_of(sub.clone(), "all", Some(""), None).unwrap().body, "A subagent stopped with an error: Check the logs");
    assert_eq!(text_of(sub.clone(), "all", None, None).unwrap().body, "A subagent stopped with an error.");
    assert_eq!(text_of(sub, "needs-me", Some(""), None), None);
    let start = json!({ "type": "error", "code": "delivery_start_failed", "agentId": "a1" });
    let failed = text_of(start, "all", None, None).unwrap();
    assert_eq!((failed.body.as_str(), failed.thread_id.as_deref()), ("Stopped with an error.", Some("t0")));
    assert!(!content::can_notify(&json!({ "type": "error", "code": "other", "agentId": "a1" })));
    assert!(!content::can_notify(&json!({ "type": "error", "code": "delivery_start_failed" })));
    for flag in ["quiet", "continues"] {
        let mut event = turn("completed");
        event[flag] = json!(true);
        assert_eq!(text_of(event, "all", None, None), None, "{flag}");
    }
    assert_eq!(text_of(turn("interrupted"), "all", None, None), None);
    assert_eq!(text_of(turn("completed"), "needs-me", None, None), None);
    // The agent must exist and have notifications on.
    let silent = content::for_agent_event(&turn("failed"), &agent(false), &Translator::for_locale("en"), "all", None, None);
    assert_eq!(silent, None);
}

#[test]
fn a_channel_thread_takes_the_channel_title_and_id() {
    let channel = Channel { id: "c1".into(), name: "dev".into() };
    let shown = text_of(turn("failed"), "all", None, Some(&channel)).unwrap();
    assert_eq!((shown.title.as_str(), shown.channel_id.as_deref(), shown.thread_id.as_deref()), ("Ada in dev", Some("c1"), Some("t1")));
}

#[test]
fn a_usage_limit_counts_the_agents_and_says_when_it_resets() {
    let t = Translator::for_locale("en");
    let now = jiff::civil::date(2026, 12, 10).at(9, 0, 0, 0);
    let event = |count: i64, resets: Value| json!({ "type": "usage-limit-reached", "agentId": "a1", "provider": "codex", "agentCount": count, "resetsAt": resets });
    let one = content::for_usage_limit(&event(1, json!(null)), &agent(false), &t, &now, "needs-me").unwrap();
    assert_eq!(
        (one.title.as_str(), one.body.as_str(), one.thread_id.as_deref()),
        ("ChatGPT account reached its limit", "1 agent waits. CodeBot will try again later.", Some("t0")),
        "no agent check: the agent has notifications off"
    );
    let many = content::for_usage_limit(&event(3, json!(null)), &[], &t, &now, "all").unwrap();
    assert_eq!((many.body.as_str(), many.thread_id), ("3 agents wait. CodeBot will try again later.", None));
    let reset_at = |hour: i8, day: i8| {
        let local = jiff::civil::date(2026, 12, day).at(hour, 5, 0, 0);
        let zone = jiff::tz::TimeZone::system();
        zone.to_ambiguous_timestamp(local).compatible().unwrap().as_second()
    };
    let today = content::for_usage_limit(&event(2, json!(reset_at(15, 10))), &[], &t, &now, "all").unwrap();
    assert_eq!(today.body, "2 agents wait. Resets 3:05 PM.");
    let later = content::for_usage_limit(&event(2, json!(reset_at(0, 12))), &[], &t, &now, "all").unwrap();
    assert_eq!(later.body, "2 agents wait. Resets Sat 12:05 AM.");
    assert_eq!(content::for_usage_limit(&event(2, json!(null)), &[], &t, &now, "nothing"), None);
}

#[test]
fn a_leftover_reminder_says_what_is_left_and_when_it_resets() {
    let t = Translator::for_locale("en");
    let now = jiff::civil::date(2026, 12, 10).at(9, 0, 0, 0);
    let at = |day: i8| {
        let zone = jiff::tz::TimeZone::system();
        zone.to_ambiguous_timestamp(jiff::civil::date(2026, 12, day).at(13, 0, 0, 0)).compatible().unwrap().as_second()
    };
    let reminder = |kind: &str, resets: Value| json!({ "type": "leftover-reminder", "kind": kind, "provider": "claude", "leftPercent": 41.6, "resetsAt": resets, "job": "Nightly" });
    let say = |event: Value| content::for_leftover(&event, &t, &now);
    assert_eq!(say(reminder("reminder", json!(at(10)))), ("Claude: use it or lose it".into(), "You have 42% left on your own account. It resets today at 1:00 PM.".into()));
    assert_eq!(say(reminder("reminder", json!(at(11)))).1, "You have 42% left on your own account. It resets tomorrow at 1:00 PM.");
    assert_eq!(say(reminder("reminder", json!(at(13)))).1, "You have 42% left on your own account. It resets on Sunday 1:00 PM.");
    assert_eq!(say(reminder("reminder", json!(null))).1, "You have 42% left on your own account.");
    assert_eq!(say(reminder("job-ask", json!(null))).1, "\u{201c}Nightly\u{201d} can run now on your own account. Open Usage to start it.");
    assert_eq!(say(reminder("job-started", json!(null))).1, "Started \u{201c}Nightly\u{201d} on your own account. 42% is left.");
}

// ---- the request keys and the retained set ----

#[test]
fn the_request_key_names_the_server_agent_kind_and_request() {
    let prompt = json!({ "type": "prompt", "agentId": "a1", "requestId": 7 });
    let approval = json!({ "type": "approval", "approval": { "agentId": "a1", "requestId": "r2" } });
    let browser = json!({ "type": "browser-takeover-requested", "request": { "agentId": "a1", "requestId": "b3" } });
    assert_eq!(content::request_key("s", &prompt).as_deref(), Some("s:a1:prompt:7"));
    assert_eq!(content::request_key("s", &approval).as_deref(), Some("s:a1:approval:r2"));
    assert_eq!(content::request_key("s", &browser).as_deref(), Some("s:a1:browser:b3"));
    let resolved = json!({ "type": "agent-input-resolved", "agentId": "a1", "kind": "prompt", "requestId": 7 });
    assert_eq!(content::request_key("s", &resolved), content::request_key("s", &prompt));
    let gone = json!({ "type": "browser-takeover-resolved", "agentId": "a1", "requestId": "b3" });
    assert_eq!(content::request_key("s", &gone), content::request_key("s", &browser));
    assert_eq!(content::request_key("s", &turn("completed")), None);
}

#[test]
fn a_snapshot_withdraws_the_requests_that_are_no_longer_pending() {
    let mut state = Retained::default();
    for (key, id) in [("s:a1:prompt:1", 1), ("s:a1:approval:2", 2), ("s:a1:browser:3", 3), ("t:a1:prompt:1", 4)] {
        state.begin_request(key);
        state.attach_request(key, id);
    }
    let snapshot = |complete: bool| json!({
        "attentionComplete": complete,
        "pendingPrompts": [{ "agentId": "a1", "requestId": 1 }],
        "pendingApprovals": [],
        "pendingBrowserTakeovers": [{ "agentId": "a1", "requestId": "3" }],
    });
    assert!(state.withdraw_settled("s", &snapshot(false)).is_empty(), "an incomplete snapshot withdraws nothing");
    assert_eq!(state.withdraw_settled("s", &snapshot(true)), vec![2], "only this server's key that is not pending");
    assert!(state.has_request("t:a1:prompt:1"));
}

#[test]
fn a_new_request_of_a_key_replaces_the_older_one_and_the_sets_are_bounded() {
    let mut state = Retained::default();
    state.begin_request("k");
    assert!(state.has_request("k"));
    assert_eq!(state.attach_request("k", 1), None);
    assert_eq!(state.attach_request("k", 2), Some(1), "the older notification is to be closed");
    assert_eq!(state.withdraw_request("k"), Some(2));
    assert_eq!(state.withdraw_request("k"), None);
    // A request that is still being made is withdrawn without a notification.
    state.begin_request("m");
    assert_eq!(state.withdraw_request("m"), None);
    assert!(!state.has_request("m"));
    state.begin_request("n");
    state.finish_request("n");
    assert!(!state.has_request("n"), "an unshown key is dropped at the end");
    for id in 0..60 {
        state.retain(id);
    }
    assert_eq!(state.retained_count(), retained::RETAINED_NOTIFICATION_LIMIT);
    for id in 0..60 {
        state.begin_request(&format!("r{id}"));
        state.attach_request(&format!("r{id}"), 100 + id);
    }
    assert!(!state.has_request("r0") && state.has_request("r59"));
}

#[test]
fn the_chat_notifications_close_when_the_app_comes_forward() {
    let mut state = Retained::default();
    let key = retained::chat_key("s", Some("a1"), None);
    assert_eq!(key, "s\nagent:a1");
    assert_eq!(retained::chat_key("s", None, Some("c1")), "s\nchannel:c1");
    state.track_chat(&key, 1);
    state.track_chat(&key, 2);
    assert!(state.close_chat(&key, false).is_empty(), "the app is not focused");
    assert_eq!(state.close_chat(&key, true), vec![1, 2]);
    assert!(state.close_chat(&key, true).is_empty());
    assert_eq!(state.replace_channel("c", 5), None);
    assert_eq!(state.replace_channel("c", 6), Some(5));
    state.track_chat(&key, 7);
    state.release(7);
    assert!(state.close_chat(&key, true).is_empty());
}

// ---- channel replies ----

fn channel(id: &str, agent: &str, at: i64, status: &str) -> Value {
    json!({ "id": id, "name": "dev", "unreadCount": 1, "openTasks": 0, "archived": false,
        "lastMessage": { "author": { "kind": "agent", "id": agent }, "status": status, "at": at, "text": "All done here." },
        "threads": [{ "agentId": agent, "threadId": "ct" }] })
}

#[test]
fn only_a_new_settled_agent_reply_of_an_unread_channel_notifies() {
    let before = vec![channel("c1", "a1", 1, "completed")];
    let new = |next: Vec<Value>| channel_replies::new_replies(Some(&before), &next).len();
    assert_eq!(new(vec![channel("c1", "a1", 1, "completed")]), 0, "the same reply");
    assert_eq!(new(vec![channel("c1", "a1", 2, "completed")]), 1);
    assert_eq!(new(vec![channel("c1", "a2", 1, "completed")]), 1, "another author");
    assert_eq!(new(vec![channel("c1", "a1", 2, "failed")]), 1);
    assert_eq!(new(vec![channel("c1", "a1", 2, "running")]), 0, "not settled");
    let mut busy = channel("c1", "a1", 2, "completed");
    busy["openTasks"] = json!(1);
    assert_eq!(new(vec![busy]), 0, "a task is open");
    let mut fallback = channel("c1", "a1", 2, "completed");
    fallback["openTasks"] = Value::Null;
    fallback["activeTasks"] = json!(2);
    assert_eq!(new(vec![fallback]), 0, "activeTasks when openTasks is missing");
    let mut read = channel("c1", "a1", 2, "completed");
    read["unreadCount"] = json!(0);
    assert_eq!(new(vec![read]), 0);
    let mut archived = channel("c1", "a1", 2, "completed");
    archived["archived"] = json!(true);
    assert_eq!(new(vec![archived]), 0);
    let mut user = channel("c1", "a1", 2, "completed");
    user["lastMessage"]["author"]["kind"] = json!("user");
    assert_eq!(new(vec![user]), 0);
    assert!(channel_replies::new_replies(None, &[channel("c1", "a1", 2, "completed")]).is_empty(), "the first read only remembers");
}

#[test]
fn a_channel_reply_says_its_text_or_a_catalog_text() {
    let t = Translator::for_locale("en");
    let before = vec![channel("c1", "a1", 1, "completed")];
    let next = vec![channel("c1", "a1", 2, "completed")];
    let levels = Levels::new();
    let redact = |text: &str| text.replace("done", "[x]");
    let say = |next: &[Value], level: &str, agents: &[Value], redact: Option<&dyn Fn(&str) -> String>, levels: &Levels| {
        channel_replies::notifications(Some(&before), next, agents, &t, level, levels, redact)
    };
    let shown = say(&next, "all", &agent(true), Some(&redact), &levels);
    assert_eq!(shown.len(), 1);
    assert_eq!((shown[0].title.as_str(), shown[0].body.as_str(), shown[0].channel_id.as_str()), ("Ada in dev", "All [x] here.", "c1"));
    assert_eq!(say(&next, "all", &agent(true), None, &levels)[0].body, "Sent a message.");
    assert_eq!(say(&[channel("c1", "a1", 2, "failed")], "all", &agent(true), Some(&redact), &levels)[0].body, "Stopped with an error.");
    assert!(say(&next, "needs-me", &agent(true), None, &levels).is_empty(), "only under `all`");
    assert!(say(&next, "all", &agent(false), None, &levels).is_empty(), "the agent has notifications off");
    let own = Levels::from([("a1".to_owned(), "needs-me".to_owned())]);
    assert!(say(&next, "all", &agent(true), None, &own).is_empty(), "the agent's own level");
    assert!(say(&next, "all", &[], None, &levels).is_empty(), "unknown agent");
    // The member muted the chat: no reply of its agents is shown. Another chat is not muted.
    let muted = Levels::from([("c1".to_owned(), "nothing".to_owned())]);
    assert!(say(&next, "all", &agent(true), None, &muted).is_empty(), "the muted chat");
    let elsewhere = Levels::from([("c2".to_owned(), "nothing".to_owned())]);
    assert_eq!(say(&next, "all", &agent(true), None, &elsewhere).len(), 1, "another chat is muted");
    let threads = [channel("c1", "a1", 2, "completed"), channel("c2", "a1", 2, "completed")];
    assert_eq!(channel_replies::channel_for_thread(&threads, "ct").map(|c| c.id), Some("c1"[..].to_owned()));
    assert_eq!(channel_replies::channel_for_thread(&threads, "zz"), None);
}

// ---- the whole pipeline, with fake services (no notification is shown) ----

#[derive(Clone)]
struct World {
    level: &'static str,
    muted: bool,
    notifications: bool,
    answer: &'static str,
    hidden: bool,
    server_id: &'static str,
    other_server: Option<bool>,
}

struct Agents(World);
struct Servers(World);

#[async_trait]
impl AgentService for Agents {
    async fn list_agents(&self) -> Result<Vec<Value>, ServiceError> {
        Ok(vec![json!({ "id": "a1", "name": "Ada", "threadId": "t0", "notifications": self.0.notifications })])
    }
    async fn list_hidden_agents(&self) -> Result<Value, ServiceError> {
        Ok(json!({ "agents": if self.0.hidden { json!([{ "agentId": "a1" }]) } else { json!([]) } }))
    }
}

#[async_trait]
impl RemoteServers for Servers {
    async fn list(&self) -> Vec<Value> {
        let own = json!({ "id": self.0.server_id, "name": "Studio", "notificationLevel": self.0.level, "notificationsMuted": self.0.muted });
        let other = self.0.other_server.map(|hidden| json!({ "id": "other", "name": "Home", "hidden": hidden }));
        std::iter::once(own).chain(other).collect()
    }
    async fn supports_capability(&self, _server_id: &str, _capability: &str) -> bool {
        true
    }
    async fn request(&self, _server_id: &str, path: &str, _init: codebot_app_services::RemoteRequestInit) -> Result<Value, ServiceError> {
        Ok(match path {
            "/v1/agents" => json!([{ "id": "a1", "name": "Ada", "threadId": "t0", "notifications": self.0.notifications }]),
            "/v1/hidden-agents" => json!({ "agents": [] }),
            _ => json!([]),
        })
    }
    async fn notification_levels(&self, _server_id: &str) -> Result<Value, ServiceError> {
        Ok(json!({ "server": null, "agents": [] }))
    }
    async fn read_agent_conversation_page(&self, _agent_id: &str, anchor: Value, limit: u32, server_id: &str) -> Result<Value, ServiceError> {
        assert_eq!((anchor, limit, server_id), (json!({ "type": "latest" }), 20, self.0.server_id));
        Ok(json!({ "messages": [
            { "turnId": "u1", "author": "assistant", "itemType": "commentary", "text": "thinking" },
            { "turnId": "u1", "author": "assistant", "text": self.0.answer },
            { "turnId": "u0", "author": "assistant", "text": "old" },
        ] }))
    }
}

fn services(world: &World) -> AppServices {
    let services = AppServices::not_ready();
    services.install_agents(Arc::new(Agents(world.clone())));
    services.install_servers(Arc::new(Servers(world.clone())));
    services
}

#[derive(Default)]
struct Shown {
    replies: Mutex<Vec<Reply>>,
    closed: Mutex<Vec<u64>>,
}

fn pipeline(desktop: bool, preview: bool, focused: bool) -> (Arc<Pipeline>, Arc<Shown>) {
    let shown = Arc::new(Shown::default());
    let (on_show, on_close) = (Arc::clone(&shown), Arc::clone(&shown));
    let ports = Ports {
        preference: Arc::new(move || Box::pin(async move { Preference { desktop_notifications: desktop, message_preview: preview } })),
        language: Arc::new(|| "system".to_owned()),
        app_focused: Arc::new(move || focused),
        show: Arc::new(move |reply| {
            let mut replies = on_show.replies.lock().unwrap();
            replies.push(reply);
            replies.len() as u64
        }),
        close: Arc::new(move |id| on_close.closed.lock().unwrap().push(id)),
    };
    (Pipeline::new(ports), shown)
}

const WORLD: World = World { level: "all", muted: false, notifications: true, answer: "All done. The report is ready.", hidden: false, server_id: "local", other_server: None };

struct NoChannel(Option<Channel>);

#[async_trait(?Send)]
impl Local for NoChannel {
    fn channel_for_thread(&self, _thread_id: &str) -> Option<Channel> {
        self.0.clone()
    }
    async fn list_channels(&self) -> Option<Vec<Value>> {
        None
    }
}

async fn run(world: &World, event: &Value, desktop: bool, preview: bool, focused: bool) -> Vec<Reply> {
    let (pipeline, shown) = pipeline(desktop, preview, focused);
    pipeline.handle(&services(world), Some(&NoChannel(None)), world.server_id, event).await;
    shown.replies.lock().unwrap().clone()
}

#[tokio::test]
async fn a_reply_notifies_with_the_agent_name_and_the_preview_of_the_answer() {
    let shown = run(&WORLD, &turn("completed"), true, true, false).await;
    assert_eq!(
        shown,
        vec![Reply {
            title: "Ada".into(),
            body: "All done. The report is ready.".into(),
            server_id: "local".into(),
            agent_id: "a1".into(),
            thread_id: Some("t1".into()),
            channel_id: None,
            direct_member_id: None,
            opens: true,
        }]
    );
    // The click goes to the turn's thread, not the agent's own thread.
    assert_eq!(shown[0].opened_payload()["threadId"], "t1");
}

struct LocalAnswer;

#[async_trait(?Send)]
impl Local for LocalAnswer {
    fn channel_for_thread(&self, _thread_id: &str) -> Option<Channel> {
        None
    }
    async fn list_channels(&self) -> Option<Vec<Value>> {
        None
    }
    async fn latest_messages(&self, _agent_id: &str) -> Option<Vec<Value>> {
        Some(vec![json!({ "turnId": "u1", "author": "assistant", "text": "The local answer." })])
    }
}

#[tokio::test]
async fn a_local_reply_reads_the_answer_from_the_local_host() {
    let (pipeline, shown) = pipeline(true, true, false);
    let lost = World { answer: "", ..WORLD };
    pipeline.handle(&services(&lost), Some(&LocalAnswer), "local", &turn("completed")).await;
    let shown = shown.replies.lock().unwrap().clone();
    assert_eq!(shown.len(), 1);
    assert_eq!(shown[0].body, "The local answer.");
}

#[tokio::test]
async fn without_a_preview_or_an_answer_the_catalog_text_says_it() {
    let body = |shown: Vec<Reply>| shown[0].body.clone();
    assert_eq!(body(run(&WORLD, &turn("completed"), true, false, false).await), "Finished working.");
    assert_eq!(body(run(&WORLD, &turn("failed"), true, true, false).await), "Stopped with an error.");
    let silent = World { answer: "[[no-update]]", ..WORLD };
    assert_eq!(body(run(&silent, &turn("completed"), true, true, false).await), "Finished working.");
}

#[tokio::test]
async fn the_answer_is_redacted_before_it_is_shown() {
    let secret = World { answer: "The token is sk-ant-api03-abcdefghijklmnopqrstuvwxyz0123456789 ok", ..WORLD };
    let shown = run(&secret, &turn("completed"), true, true, false).await;
    assert!(!shown[0].body.contains("abcdefghijklmnop"), "{}", shown[0].body);
}

#[tokio::test]
async fn nothing_is_shown_while_the_app_is_focused_or_the_settings_say_no() {
    let event = turn("completed");
    assert!(run(&WORLD, &event, true, true, true).await.is_empty(), "the app has the focus");
    assert!(run(&WORLD, &event, false, true, false).await.is_empty(), "desktop notifications off");
    assert!(run(&World { muted: true, ..WORLD }, &event, true, true, false).await.is_empty());
    assert!(run(&World { level: "needs-me", ..WORLD }, &event, true, true, false).await.is_empty());
    assert!(run(&World { notifications: false, ..WORLD }, &event, true, true, false).await.is_empty());
    let teammate = json!({ "type": "turn-completed", "agentId": "a1", "threadId": "t1", "turnId": "u1", "status": "completed", "origin": "agent" });
    assert!(run(&WORLD, &teammate, true, true, false).await.is_empty());
}

#[tokio::test]
async fn a_routine_turn_notifies_and_a_plain_wrapper_does_not() {
    let wrapped = |routine: bool| json!({ "type": "thread-turn-completed", "taskId": "k", "routine": routine, "turn": turn("completed") });
    let shown = run(&WORLD, &wrapped(true), true, true, false).await;
    assert_eq!(shown.len(), 1);
    assert!(run(&WORLD, &wrapped(false), true, true, false).await.is_empty());
}

#[tokio::test]
async fn a_request_a_finished_and_a_failed_turn_name_their_server_when_there_is_another_one() {
    let prompt = json!({ "type": "prompt", "agentId": "a1", "threadId": "t1", "requestId": 1, "questions": [{ "question": "Which one?" }] });
    let approval = json!({ "type": "approval", "approval": { "agentId": "a1", "threadId": "t1", "requestId": 2, "kind": "command", "command": "ls", "reason": null } });
    let subagent = json!({ "type": "subagent-failed", "agentId": "a1", "threadId": "t1", "title": "Check the logs" });
    let routine = json!({ "type": "thread-turn-completed", "taskId": "k1", "routine": true, "turn": turn("completed") });
    let start = json!({ "type": "error", "code": "delivery_start_failed", "agentId": "a1" });
    let events = [prompt, approval, turn("completed"), turn("failed"), subagent, routine, start];
    let usage = json!({ "type": "usage-limit-reached", "agentId": "a1", "provider": "claude", "agentCount": 2, "resetsAt": null });
    let title = async |world: World, event: &Value| run(&world, event, true, true, false).await[0].title.clone();
    for server_id in ["local", "s2"] {
        let two = World { server_id, other_server: Some(false), ..WORLD };
        for event in &events {
            assert_eq!(title(two.clone(), event).await, "Studio: Ada", "{event}");
        }
        assert_eq!(title(two, &usage).await, "Claude account reached its limit");
    }
    for event in &events {
        assert_eq!(title(WORLD, event).await, "Ada", "{event}");
        assert_eq!(title(World { other_server: Some(true), ..WORLD }, event).await, "Ada", "{event}");
    }
}

#[tokio::test]
async fn a_prompt_notifies_under_needs_me_and_a_hidden_agent_still_gets_its_requests() {
    let prompt = json!({ "type": "prompt", "agentId": "a1", "threadId": "t1", "requestId": 1, "questions": [{ "question": "Which one?" }] });
    let shown = run(&World { level: "needs-me", ..WORLD }, &prompt, true, true, false).await;
    assert_eq!((shown[0].body.as_str(), shown[0].thread_id.as_deref()), ("Which one?", Some("t1")));
    // Hidden agents count `needs-me` under `all`: a prompt needs the user, a reply does not.
    let hidden = World { hidden: true, ..WORLD };
    assert_eq!(run(&hidden, &prompt, true, true, false).await.len(), 1);
    assert!(run(&hidden, &turn("completed"), true, true, false).await.is_empty());
}

#[tokio::test]
async fn a_second_prompt_with_the_same_key_closes_the_first_and_a_resolution_withdraws_it() {
    let (pipeline, shown) = pipeline(true, true, false);
    let services = services(&WORLD);
    let prompt = json!({ "type": "prompt", "agentId": "a1", "threadId": "t1", "requestId": 1, "questions": [] });
    pipeline.handle(&services, None, "local", &prompt).await;
    pipeline.handle(&services, None, "local", &prompt).await;
    assert_eq!(shown.replies.lock().unwrap().len(), 2);
    assert_eq!(*shown.closed.lock().unwrap(), vec![1], "the first notification of the key");
    let resolved = json!({ "type": "agent-input-resolved", "agentId": "a1", "kind": "prompt", "requestId": 1 });
    pipeline.handle(&services, None, "local", &resolved).await;
    assert_eq!(*shown.closed.lock().unwrap(), vec![1, 2]);
    // The chat's notifications close when the app comes forward to it (here: it has no focus yet).
    pipeline.close_chat("local", Some("a1"), None);
    assert_eq!(*shown.closed.lock().unwrap(), vec![1, 2]);
}

#[tokio::test]
async fn a_chat_notification_closes_only_when_the_app_is_focused() {
    let shown = Arc::new(Shown::default());
    let focus = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let (on_show, on_close, flag) = (Arc::clone(&shown), Arc::clone(&shown), Arc::clone(&focus));
    let mut ports = pipeline_ports(true, true, false);
    ports.app_focused = Arc::new(move || flag.load(std::sync::atomic::Ordering::SeqCst));
    ports.show = Arc::new(move |reply| {
        let mut replies = on_show.replies.lock().unwrap();
        replies.push(reply);
        replies.len() as u64
    });
    ports.close = Arc::new(move |id| on_close.closed.lock().unwrap().push(id));
    let pipeline = Pipeline::new(ports);
    // Only a turn of the agent's own thread (`t0`) is tracked as the chat's notification.
    let own = json!({ "type": "turn-completed", "agentId": "a1", "threadId": "t0", "turnId": "u1", "status": "completed" });
    pipeline.handle(&services(&WORLD), None, "local", &own).await;
    assert_eq!(shown.replies.lock().unwrap().len(), 1);
    pipeline.close_chat("local", Some("a1"), None);
    assert!(shown.closed.lock().unwrap().is_empty(), "not focused");
    focus.store(true, std::sync::atomic::Ordering::SeqCst);
    pipeline.close_chat("local", Some("a1"), None);
    assert_eq!(*shown.closed.lock().unwrap(), vec![1]);
}

fn pipeline_ports(desktop: bool, preview: bool, focused: bool) -> Ports {
    Ports {
        preference: Arc::new(move || Box::pin(async move { Preference { desktop_notifications: desktop, message_preview: preview } })),
        language: Arc::new(|| "en".to_owned()),
        app_focused: Arc::new(move || focused),
        show: Arc::new(|_| 0),
        close: Arc::new(|_| {}),
    }
}

#[tokio::test]
async fn a_subagent_failure_and_a_usage_limit_notify() {
    let failed = json!({ "type": "subagent-failed", "agentId": "a1", "threadId": "t1", "title": "Check the logs" });
    assert_eq!(run(&WORLD, &failed, true, true, false).await[0].body, "A subagent stopped with an error: Check the logs");
    assert!(run(&World { level: "needs-me", ..WORLD }, &failed, true, true, false).await.is_empty());
    let usage = json!({ "type": "usage-limit-reached", "agentId": "a1", "provider": "claude", "agentCount": 2, "resetsAt": null });
    let shown = run(&World { level: "needs-me", notifications: false, ..WORLD }, &usage, true, true, false).await;
    assert_eq!((shown[0].title.as_str(), shown[0].body.as_str()), ("Claude account reached its limit", "2 agents wait. CodeBot will try again later."));
    assert_eq!(shown[0].thread_id.as_deref(), Some("t0"));
    assert!(run(&WORLD, &usage, false, true, false).await.is_empty());
}

#[tokio::test]
async fn a_leftover_reminder_has_no_click_and_follows_the_server_level() {
    let reminder = json!({ "type": "leftover-reminder", "kind": "job-ask", "provider": "claude", "leftPercent": 50, "resetsAt": null, "job": "Nightly" });
    let shown = run(&World { level: "needs-me", ..WORLD }, &reminder, true, true, true).await;
    assert_eq!(shown.len(), 1, "no focus check");
    assert!(!shown[0].opens);
    assert!(run(&World { level: "nothing", ..WORLD }, &reminder, true, true, false).await.is_empty());
    assert!(run(&World { muted: true, ..WORLD }, &reminder, true, true, false).await.is_empty());
    assert!(run(&WORLD, &reminder, false, true, false).await.is_empty());
}

#[tokio::test]
async fn a_channel_thread_event_names_the_channel() {
    let (pipeline, shown) = pipeline(true, true, false);
    let channel = NoChannel(Some(Channel { id: "c1".into(), name: "dev".into() }));
    let prompt = json!({ "type": "prompt", "agentId": "a1", "threadId": "ct", "requestId": 9, "questions": [] });
    pipeline.handle(&services(&WORLD), Some(&channel), "local", &prompt).await;
    let reply = shown.replies.lock().unwrap()[0].clone();
    assert_eq!((reply.title.as_str(), reply.channel_id.as_deref()), ("Ada in dev", Some("c1")));
    assert_eq!(reply.opened_payload()["channelId"], "c1");
}

#[tokio::test]
async fn a_remote_server_notifies_with_its_own_lists_and_its_id_in_the_click() {
    let remote = World { server_id: "s2", ..WORLD };
    let shown = run(&remote, &turn("completed"), true, true, false).await;
    assert_eq!(shown.len(), 1);
    assert_eq!((shown[0].title.as_str(), shown[0].body.as_str()), ("Ada", "All done. The report is ready."));
    assert_eq!(shown[0].opened_payload()["serverId"], "s2");
    // A server that is not in the list shows nothing.
    let unknown = World { server_id: "s2", ..WORLD };
    let (pipeline, shown) = pipeline(true, true, false);
    pipeline.handle(&services(&unknown), None, "s3", &turn("completed")).await;
    assert!(shown.replies.lock().unwrap().is_empty());
}

#[tokio::test]
async fn the_channel_list_notifies_a_new_reply_after_the_first_read() {
    struct Channels(Mutex<Vec<Vec<Value>>>);
    #[async_trait(?Send)]
    impl Local for Channels {
        fn channel_for_thread(&self, _thread_id: &str) -> Option<Channel> {
            None
        }
        async fn list_channels(&self) -> Option<Vec<Value>> {
            let mut reads = self.0.lock().unwrap();
            if reads.len() > 1 { Some(reads.remove(0)) } else { reads.first().cloned() }
        }
    }
    let local = Channels(Mutex::new(vec![vec![channel("c1", "a1", 1, "completed")], vec![channel("c1", "a1", 2, "completed")]]));
    let (pipeline, shown) = pipeline(true, true, false);
    let services = services(&WORLD);
    pipeline.refresh_channels(&services, Some(&local), "local").await;
    assert!(shown.replies.lock().unwrap().is_empty(), "the first read only remembers");
    pipeline.refresh_channels(&services, Some(&local), "local").await;
    let replies = shown.replies.lock().unwrap().clone();
    assert_eq!(replies.len(), 1);
    assert_eq!((replies[0].title.as_str(), replies[0].body.as_str(), replies[0].thread_id.clone()), ("Ada in dev", "All done here.", None));
    assert_eq!(replies[0].opened_payload(), json!({ "serverId": "local", "agentId": "a1", "threadId": null, "channelId": "c1" }));
    // The same reply again: nothing; a newer one replaces the older notification of the channel.
    pipeline.refresh_channels(&services, Some(&local), "local").await;
    assert_eq!(shown.replies.lock().unwrap().len(), 1);
    // While the app is focused (or the level is not `all`), the list is not remembered.
    let (focused, shown_focused) = pipeline_for_focus();
    focused.refresh_channels(&services, Some(&local), "local").await;
    assert!(shown_focused.replies.lock().unwrap().is_empty());
}

fn pipeline_for_focus() -> (Arc<Pipeline>, Arc<Shown>) {
    pipeline(true, true, true)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_hosts_close_chat_notifications_reaches_the_installed_pipeline() {
    let folder = tempfile::tempdir().unwrap();
    let host = crate::AgentHost::new(crate::AgentHostConfig {
        user_data: folder.path().join("userData"),
        home: folder.path().join("home"),
        app_version: "0.0.0".into(),
        db: Arc::new(codebot_db::endpoints::MainDb::new(None)),
        services: AppServices::not_ready(),
    });
    let shown = Arc::new(Shown::default());
    let (on_show, on_close) = (Arc::clone(&shown), Arc::clone(&shown));
    let focus = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let flag = Arc::clone(&focus);
    let mut ports = pipeline_ports(true, true, false);
    ports.app_focused = Arc::new(move || flag.load(std::sync::atomic::Ordering::SeqCst));
    ports.show = Arc::new(move |reply| {
        let mut replies = on_show.replies.lock().unwrap();
        replies.push(reply);
        replies.len() as u64
    });
    ports.close = Arc::new(move |id| on_close.closed.lock().unwrap().push(id));
    let pipeline = install(&host, ports);
    let own = json!({ "type": "turn-completed", "agentId": "a1", "threadId": "t0", "turnId": "u1", "status": "completed" });
    pipeline.handle(&services(&WORLD), None, "local", &own).await;
    assert_eq!(shown.replies.lock().unwrap().len(), 1);
    focus.store(true, std::sync::atomic::Ordering::SeqCst);
    // Another chat (the `read` of a channel) leaves it; the agent's own read closes it.
    host.close_chat_notifications("local", &crate::host::NotificationChat::Channel("c1".into()));
    assert!(shown.closed.lock().unwrap().is_empty());
    host.close_chat_notifications("local", &crate::host::NotificationChat::Agent("a1".into()));
    assert_eq!(*shown.closed.lock().unwrap(), vec![1]);
}
