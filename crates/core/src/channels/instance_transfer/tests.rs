use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use codebot_agent_host::admin::{save_owner_pins, sidebar_pins, with_pins};
use codebot_agent_host::transfer_parts::{channel_messages, import_channel_messages};
use codebot_instance_transfer::service::{LOCAL_OWNER, archive_limits};
use codebot_team::auth::TeamRole;
use codebot_team::store::CentralUser;
use serde_json::{Value, json};

use super::transfer;
use crate::channels::{Context, agent, events, host, host_admin, servers, skills, workflows};
use crate::prefs::Prefs;
use crate::{Services, ServicesConfig};

struct Computer {
    services: Services,
    context: Context,
    folder: tempfile::TempDir,
}

fn account(id: &str) -> CentralUser {
    CentralUser { id: id.to_owned(), email: format!("{id}@example.com"), name: None, avatar_url: None, chat_color: None }
}

fn pin(kind: &str, id: &str) -> sidebar_pins::Pin {
    sidebar_pins::Pin { kind: kind.to_owned(), id: id.to_owned() }
}

fn text(value: &Value) -> String {
    value.as_str().unwrap_or_else(|| panic!("no text: {value}")).to_owned()
}

impl Computer {
    fn new(server: &str) -> Self {
        crate::channels::use_test_keys(None);
        let folder = tempfile::tempdir().unwrap();
        let config = ServicesConfig::with_shared_folders(Vec::new())
            .with_user_data(folder.path().to_path_buf())
            .with_app_events(Arc::new(|_, _| {}));
        let services = Services::register_with(config);
        let context = services.context.clone().expect("a context");
        let app = host::app_host(&context);
        let mut team = app.service.store().lock();
        team.initialize().unwrap();
        team.configure(server, "owner", "correct horse battery").unwrap();
        drop(team);
        Self { services, context, folder }
    }

    fn add_member(&self, account_id: &str) -> String {
        let app = host::app_host(&self.context);
        let mut team = app.service.store().lock();
        let invite = team.create_invite(TeamRole::Member, None, false).unwrap();
        team.accept_invite_with_account(&invite.token, &account(account_id)).unwrap();
        let members = team.member_accounts().unwrap();
        members.into_iter().find(|member| member.account_id == account_id).unwrap().member_id
    }

    async fn agent(&self, name: &str) -> String {
        let profile = json!({ "name": name, "description": "", "avatarSeed": "seed-1", "avatarHue": null });
        text(&self.context.services.agents().create_agent_profile(profile).await.unwrap()["id"])
    }

    async fn update_agent(&self, id: &str, name: &str, value: Value) {
        let mut update = json!({ "agentId": id });
        update[name] = value;
        self.context.services.agents().update_agent(update, None, false).await.unwrap();
    }

    async fn agents(&self) -> Vec<Value> {
        self.context.services.agents().list_agents().await.unwrap()
    }

    async fn group_chat(&self, name: &str, agent_id: &str) -> String {
        let id = uuid::Uuid::new_v4().to_string();
        let draft = json!({ "name": name, "title": "", "instructions": "", "leadAgentId": agent_id, "members": [{ "agentId": agent_id }] });
        let command = json!({ "type": "save", "operationId": uuid::Uuid::new_v4().to_string(), "channelId": id, "draft": draft });
        let actor = json!({ "id": "owner-1", "name": "Olive" });
        self.context.services.agents().channel_command(command, actor).await.unwrap();
        id
    }

    async fn messages(&self, channel_id: &str) -> Vec<Value> {
        let id = channel_id.to_owned();
        agent::host(&self.context).run(move |host| async move { channel_messages(&host, &id, None) }).await.unwrap().unwrap()
    }

    async fn write_messages(&self, channel_id: &str, messages: Vec<Value>) {
        let (host, id) = (agent::host(&self.context), channel_id.to_owned());
        host.run(move |host| async move { import_channel_messages(&host, &id, &[], messages) }).await.unwrap().unwrap();
    }

    async fn pin(&self, key: &str, pins: Vec<sidebar_pins::Pin>) {
        let (host, key) = (agent::host(&self.context), key.to_owned());
        let saved = host.run(move |host| async move {
            if key == sidebar_pins::OWNER_PIN_KEY {
                save_owner_pins(&host, &pins, false).map(drop)
            } else {
                with_pins(&host, |stored| stored.set(&key, &pins, &HashSet::new())).map(drop)
            }
        });
        saved.await.unwrap().unwrap();
    }

    fn pins(&self, key: &str) -> Value {
        with_pins(&agent::host(&self.context), |pins| Ok(pins.snapshot(key, &HashSet::new()))).unwrap()["items"].clone()
    }

    fn notification_levels(&self, key: &str) -> Value {
        servers::notification_levels(&self.context).snapshot(key, &[])
    }

    async fn export(&self, agent_ids: &[&str]) -> (PathBuf, Value) {
        let input = json!({
            "agentIds": agent_ids, "includeFiles": true, "includeSettings": true, "includeHistory": true,
            "includeServerPreferences": true,
        });
        let path = self.folder.path().join("transfer.zip");
        let prepared = transfer(&self.context).prepare_export_for(&input, &archive_limits(), None).await.unwrap();
        let result = prepared.write(&path).await.unwrap();
        (path, result)
    }

    async fn stop(self) {
        tokio::time::timeout(Duration::from_secs(20), self.services.background.shutdown()).await.unwrap();
    }
}

fn message(channel: &str, author: Value, words: &str) -> Value {
    let id = uuid::Uuid::new_v4().to_string();
    let from = if author["kind"] == "agent" { "assistant" } else { "user" };
    json!({
        "id": id, "channelId": channel, "sequence": 0, "author": author, "taskId": null, "superseded": false,
        "message": { "id": id, "text": words, "createdAt": "2026-01-01T00:00:00.000Z", "author": from, "status": "completed" },
    })
}

fn workflow(agent_id: &str) -> Value {
    let at = json!({ "x": 0, "y": 0 });
    json!({
        "nodes": [
            { "id": "n1", "kind": "trigger", "at": at, "fields": { "trigger": "manual" } },
            { "id": "n2", "kind": "agent", "at": at, "fields": { "agentId": agent_id, "instruction": "Check the text." } },
        ],
        "edges": [{ "id": "e1", "from": "n1", "to": "n2", "type": "text" }],
        "strokes": [],
    })
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_transfer_takes_the_settings_the_group_chats_and_the_workflows_to_another_computer() {
    let old = Computer::new("Old server");
    let nova = old.agent("Nova").await;
    let ada = old.agent("Ada").await;
    old.update_agent(&nova, "access", json!("workspace")).await;
    old.update_agent(&nova, "computerUse", json!(false)).await;
    let levels = servers::notification_levels(&old.context);
    levels.set("owner", &nova, Some("nothing")).await.unwrap();
    levels.set_until("owner", &ada, u64::MAX / 2).await.unwrap();
    levels.set_server("owner", Some("needs-me")).await.unwrap();
    old.pin("owner", vec![pin("agent", &nova)]).await;

    let old_member = old.add_member("friend");
    levels.set(&old_member, &nova, Some("all")).await.unwrap();
    old.pin(&old_member, vec![pin("agent", &nova)]).await;

    let admin = host_admin::host_admin(&old.context);
    let stores = admin.stores();
    stores.server_timezone.set(json!({ "timezone": "Asia/Tokyo" })).unwrap();
    stores.host_turn_limits.set(json!({ "turnLimit": 3, "agentTaskLimit": null })).unwrap();
    stores.server_personality.set(json!({ "responseStyle": "natural" })).unwrap();
    stores.browsing_memory.set(json!({ "enabled": true })).unwrap();
    admin.models().replace_hidden(vec![("codex".to_owned(), vec!["model-b".to_owned()])], &old.context.services).await.unwrap();
    let prefs = Prefs::shared(&old.context);
    let defaults = json!({ "serverId": "local", "payload": { "allowNewChat": true, "busyMessageMode": "queue" } });
    prefs.answer("agent:admin:update-agent-defaults", &defaults, &|_, _| {}).unwrap().map_err(|failure| failure.message).unwrap();

    let chat = old.group_chat("News room", &nova).await;
    let member = json!({ "kind": "member", "id": "owner-1", "name": "Olive" });
    let answer = json!({ "kind": "agent", "id": nova, "name": "Nova" });
    old.write_messages(&chat, vec![message(&chat, member, "Hello"), message(&chat, answer, "Good morning")]).await;
    let flow = json!({ "title": "Check the text", "graph": workflow(&nova) });
    workflows::shared(&old.context).create(flow).await.map_err(|failure| failure.message).unwrap();
    let hook = json!({ "owner": { "kind": "agent", "id": nova }, "name": "On call", "instruction": "Read it.", "active": true,
        "timezone": "UTC", "trigger": { "kind": "webhook", "eventType": null, "filters": [] } });
    events::app_events(&old.context).service.save_routine(&hook).await.map_err(|error| error.message).unwrap();

    let (path, result) = old.export(&[&nova, &ada]).await;
    assert_eq!(result["warnings"], json!([]));

    let new = Computer::new("New server");
    let new_member = new.add_member("friend");
    let service = transfer(&new.context);
    let preview = service.stage(&path, LOCAL_OWNER, false, archive_limits()).await.unwrap();
    assert_eq!(preview["hasServerPreferences"], true);
    let input = json!({ "token": preview["token"], "keys": [nova, ada], "includeSettings": true, "includeServerPreferences": true });
    let done = service.apply(&input, LOCAL_OWNER, None).await.unwrap();

    let agents = new.agents().await;
    let named = |name: &str| agents.iter().find(|agent| agent["name"] == name).unwrap_or_else(|| panic!("no {name}: {done}"));
    let (new_nova, new_ada) = (text(&named("Nova")["id"]), text(&named("Ada")["id"]));
    assert_eq!(named("Nova")["access"], "workspace");
    assert_eq!(named("Nova")["computerUse"], false);
    let owner = new.notification_levels("owner");
    assert_eq!(owner["server"], "needs-me");
    assert_eq!(owner["agents"], json!([{ "agentId": new_nova, "level": "nothing" }]), "{new_ada}");
    assert_eq!(new.pins("owner"), json!([{ "kind": "agent", "id": new_nova }]));
    assert_eq!(new.notification_levels(&new_member)["agents"], json!([{ "agentId": new_nova, "level": "all" }]));
    assert_eq!(new.pins(&new_member), json!([{ "kind": "agent", "id": new_nova }]));

    let admin = host_admin::host_admin(&new.context);
    let stores = admin.stores();
    assert_eq!(stores.server_timezone.get().unwrap()["timezone"], "Asia/Tokyo");
    assert_eq!(stores.host_turn_limits.get().unwrap()["turnLimit"], 3);
    assert_eq!(stores.server_personality.get().unwrap()["responseStyle"], "natural");
    assert_eq!(stores.browsing_memory.get().unwrap()["enabled"], true);
    assert_eq!(json!(admin.models().hidden_models().unwrap()), json!([{ "provider": "codex", "hidden": ["model-b"] }]));
    let prefs = Prefs::shared(&new.context);
    assert_eq!(prefs.agent_defaults().unwrap()["allowNewChat"], true);
    assert_eq!(prefs.busy_message_mode().unwrap(), "queue");
    let warnings: Vec<&str> = done["warnings"].as_array().unwrap().iter().filter_map(Value::as_str).collect();
    let signed_out = format!("Old server is not imported. {}", codebot_app_services::error::TEXT_SIGN_IN_FIRST);
    assert!(warnings.contains(&signed_out.as_str()), "{warnings:?}");

    let chats = new.context.services.agents().channel_ids().await.unwrap();
    assert_eq!(chats.len(), 1, "{done}");
    let messages = new.messages(&chats[0]).await;
    let words: Vec<&str> = messages.iter().filter_map(|entry| entry["message"]["text"].as_str()).collect();
    assert!(words.ends_with(&["Hello", "Good morning"]), "{words:?}");
    let answer = messages.last().unwrap();
    assert_eq!((&answer["author"]["kind"], &answer["author"]["id"]), (&json!("agent"), &json!(new_nova)));

    let flows = workflows::shared(&new.context).list_with_graphs().await.map_err(|failure| failure.message).unwrap();
    assert_eq!(flows.len(), 1, "{done}");
    assert_eq!(flows[0]["summary"]["title"], "Check the text");
    assert_eq!(flows[0]["graph"]["nodes"][1]["fields"]["agentId"], json!(new_nova));
    let owner = json!({ "owner": { "kind": "agent", "id": new_nova } });
    let routines = events::app_events(&new.context).service.list_routines(&owner).await.map_err(|error| error.message).unwrap();
    assert_eq!(routines[0]["name"], "On call", "{done}");
    assert_eq!(routines[0]["trigger"]["kind"], "webhook");

    old.stop().await;
    new.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_shared_skills_of_the_agents_go_to_another_computer() {
    let old = Computer::new("Old server");
    let nova = old.agent("Nova").await;
    let workspace = PathBuf::from(text(&old.agents().await[0]["workspacePath"]));
    let draft = workspace.join("drafts/order-check");
    std::fs::create_dir_all(&draft).unwrap();
    std::fs::write(draft.join("SKILL.md"), "---\nname: order-check\ndescription: Checks an order.\n---\n\nCheck it.\n").unwrap();
    let service = skills::skill_service(&old.context);
    let made = service.library_create(&nova, "drafts/order-check").await.map_err(|error| error.message).unwrap();
    service.install_local(&nova, &text(&made["id"]), 1).await.map_err(|error| error.message).unwrap();

    let (path, result) = old.export(&[&nova]).await;
    assert_eq!(result["warnings"], json!([]));

    let new = Computer::new("New server");
    let service = transfer(&new.context);
    let preview = service.stage(&path, LOCAL_OWNER, false, archive_limits()).await.unwrap();
    let input = json!({ "token": preview["token"], "keys": [nova], "includeSettings": true, "includeServerPreferences": false });
    service.apply(&input, LOCAL_OWNER, None).await.unwrap();
    let library = skills::skill_service(&new.context).library_list().await.map_err(|error| error.message).unwrap();
    let names: Vec<&str> = library["skills"].as_array().unwrap().iter().filter_map(|skill| skill["slug"].as_str()).collect();
    assert_eq!(names, ["order-check"]);

    old.stop().await;
    new.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_removed_member_leaves_no_notification_levels_and_no_pins() {
    let computer = Computer::new("Server");
    let nova = computer.agent("Nova").await;
    let member = computer.add_member("friend");
    servers::notification_levels(&computer.context).set(&member, &nova, Some("all")).await.unwrap();
    computer.pin(&member, vec![pin("agent", &nova)]).await;

    let stores = host_admin::member_stores(&computer.context);
    stores.forget_notification_levels(&member).map_err(|error| error.message).unwrap();
    stores.forget_sidebar_pins(&member).map_err(|error| error.message).unwrap();
    assert_eq!(computer.pins(&member), json!([]));
    for _ in 0..200 {
        if computer.notification_levels(&member)["agents"] == json!([]) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert_eq!(computer.notification_levels(&member)["agents"], json!([]));
    computer.stop().await;
}
