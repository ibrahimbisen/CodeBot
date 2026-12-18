//! T-CASES: the rule table against the shared case file (`scripts/fixtures/project-sharing-cases.json`, the same file
//! that the TypeScript tests read), and the share store (`src/main/project-share-store.test.ts`).
use std::collections::{HashMap, HashSet};

use codebot_host_admin::project_shares::{
    Chats, EffectiveInput, Entry, Level, ProjectIndex, ProjectShareStore, Record, Rows, Scope, ServerState, SetInput, ShareFailure,
    StartedRecord, View, World, WorldProject, deciding_entry, effective_access,
};
use serde_json::Value;

const CASES: &str = include_str!("../../../scripts/fixtures/project-sharing-cases.json");
const PLAN_CASES: &str = include_str!("../../../plans/019-project-sharing/fixtures/project-sharing-cases.json");

fn level_of(value: &str) -> &'static str {
    match value {
        "view" => "view",
        "chat" => "chat",
        "manage" => "manage",
        _ => "none",
    }
}

fn own_entry(name: &str) -> Option<Entry> {
    Some(match name {
        "none" => return None,
        "view-picked-0" => Entry { level: Level::View, chats: Chats::picked(&[], &[]) },
        "chat-picked" => Entry { level: Level::Chat, chats: Chats::picked(&["g1"], &["t1"]) },
        "view-all" => Entry { level: Level::View, chats: Chats::all() },
        "chat-all" => Entry { level: Level::Chat, chats: Chats::all() },
        "manage-all" => Entry { level: Level::Manage, chats: Chats::all() },
        other => panic!("own entry {other}"),
    })
}

fn everyone_entry(name: &str) -> Option<Entry> {
    Some(match name {
        "none" => return None,
        "view-picked" => Entry { level: Level::View, chats: Chats::picked(&[], &["t2"]) },
        "chat-picked" => Entry { level: Level::Chat, chats: Chats::picked(&[], &["t2"]) },
        "view-all" => Entry { level: Level::View, chats: Chats::all() },
        other => panic!("everyone entry {other}"),
    })
}

#[test]
fn the_plan_copy_and_the_test_copy_of_the_case_file_hold_the_same_cases() {
    let (test, plan): (Value, Value) = (serde_json::from_str(CASES).expect("json"), serde_json::from_str(PLAN_CASES).expect("json"));
    for key in ["inputs", "answers", "codes", "count"] {
        assert_eq!(test[key], plan[key], "{key}");
    }
}

#[test]
fn the_rule_table_answers_all_rows_of_the_shared_case_file() {
    let cases: Value = serde_json::from_str(CASES).expect("the case file");
    assert_eq!(cases["count"], 25920);
    let codes: Vec<char> = cases["codes"].as_str().expect("codes").chars().collect();
    assert_eq!(codes.len(), 25920);
    let inputs: Vec<(String, Vec<Value>)> = cases["inputs"]
        .as_array()
        .expect("inputs")
        .iter()
        .map(|input| (input[0].as_str().expect("name").to_owned(), input[1].as_array().expect("values").clone()))
        .collect();
    let mut failures = Vec::new();
    for (n, code) in codes.iter().enumerate() {
        let mut row: HashMap<&str, &Value> = HashMap::new();
        let mut rest = n;
        for (name, values) in inputs.iter().rev() {
            row.insert(name.as_str(), &values[rest % values.len()]);
            rest /= values.len();
        }
        let text = |name: &str| row[name].as_str().unwrap_or_default().to_owned();
        let who = text("who");
        let id = if who == "powner" { "pown" } else { "b" };
        let role = match who.as_str() {
            "own" => "owner",
            "adm" => "admin",
            _ => "member",
        };
        let mut record = Record { everyone: everyone_entry(&text("everyoneEntry")), ..Record::default() };
        if let Some(entry) = own_entry(&text("ownEntry")) {
            record.members.insert(id, entry);
        }
        let started = text("started");
        if started != "none" {
            let hidden = if started == "hidden" { vec!["t4".to_owned()] } else { Vec::new() };
            record.started.insert(id, StartedRecord { tasks: vec!["t4".to_owned()], hidden });
        }
        let file = text("file");
        let place = text("place");
        let shares = if file == "damaged" {
            View::Damaged
        } else {
            let mut projects = Rows::default();
            projects.insert("p1", record);
            View::State(std::sync::Arc::new(ServerState { revision: 7, projects }))
        };
        let index = (file != "noindex").then(|| {
            if place == "outside" {
                ProjectIndex::new([("p1".to_owned(), Some("pown".to_owned()), false, Vec::new())])
            } else {
                ProjectIndex::new([("p1".to_owned(), Some("pown".to_owned()), place == "archived", vec!["g1".to_owned()])])
            }
        });
        let access = level_of(&text("agentAccess"));
        let get = move || access;
        let got = effective_access(&EffectiveInput {
            member: (who != "gone").then_some((id, role)),
            agent_id: "g1",
            index: index.as_ref(),
            shares: &shares,
            agent_access: &get,
            capability: row["capability"].as_bool() == Some(true),
        });
        let answer = &cases["answers"][code.to_string()];
        let (level, scope, main, tasks, rule) = (
            answer[0].as_str().expect("level"),
            answer[1].as_str().expect("scope"),
            answer[2].as_bool().expect("main"),
            answer[3].as_array().expect("tasks").iter().filter_map(|id| id.as_str().map(str::to_owned)).collect::<HashSet<_>>(),
            answer[4].as_u64().expect("rule"),
        );
        let scope_ok = match (&got.scope, scope) {
            (Scope::None, "none") | (Scope::Full, "full") => true,
            (Scope::Scoped { main: got_main, tasks: got_tasks }, "scoped") => *got_main == main && *got_tasks == tasks,
            _ => false,
        };
        if got.level != level || !scope_ok || u64::from(got.rule) != rule {
            failures.push(format!("{n} {who}/{place}/{file} got {}/{:?}/{}", got.level, got.scope, got.rule));
        }
    }
    assert!(failures.is_empty(), "{} rows differ, first: {:?}", failures.len(), &failures[..failures.len().min(5)]);
}

#[test]
fn a_started_chat_of_one_person_never_opens_for_another() {
    let mut projects = Rows::default();
    let mut record = Record::default();
    record.members.insert("b", Entry { level: Level::Chat, chats: Chats::picked(&[], &["t1"]) });
    record.members.insert("c", Entry { level: Level::Chat, chats: Chats::picked(&[], &[]) });
    record.started.insert("b", StartedRecord { tasks: vec!["t4".to_owned()], hidden: Vec::new() });
    projects.insert("p1", record);
    let shares = View::State(std::sync::Arc::new(ServerState { revision: 1, projects }));
    let index = ProjectIndex::new([("p1".to_owned(), Some("pown".to_owned()), false, vec!["g1".to_owned()])]);
    let access = || "none";
    let scope_of = |member: &str| {
        effective_access(&EffectiveInput {
            member: Some((member, "member")),
            agent_id: "g1",
            index: Some(&index),
            shares: &shares,
            agent_access: &access,
            capability: true,
        })
        .scope
    };
    let Scope::Scoped { tasks, .. } = scope_of("b") else { panic!("b is scoped") };
    assert_eq!(tasks, HashSet::from(["t1".to_owned(), "t4".to_owned()]));
    let Scope::Scoped { tasks, .. } = scope_of("c") else { panic!("c is scoped") };
    assert!(tasks.is_empty());
}

// ------------------------------------------------------------------------------------------------------- the store

const SERVER: &str = "srv";

fn world() -> World {
    World {
        member_ids: HashSet::from(["b".to_owned(), "c".to_owned()]),
        projects: HashMap::from([
            (
                "p1".to_owned(),
                WorldProject {
                    agent_ids: HashSet::from(["g1".to_owned()]),
                    task_ids: ["t1", "t2", "t4", "t5"].iter().map(|id| (*id).to_owned()).collect(),
                },
            ),
            ("p2".to_owned(), WorldProject { agent_ids: HashSet::from(["g2".to_owned()]), task_ids: HashSet::new() }),
        ]),
    }
}

fn picked(level: Level, tasks: &[&str], main: &[&str]) -> Entry {
    Entry { level, chats: Chats::picked(main, tasks) }
}

fn input(revision: u64, members: Vec<(&str, Entry)>) -> SetInput {
    SetInput {
        project_id: "p1".to_owned(),
        revision,
        everyone: None,
        members: members.into_iter().map(|(id, entry)| (id.to_owned(), entry)).collect(),
        hidden_started: None,
        trust_full_access: None,
    }
}

fn open() -> (tempfile::TempDir, ProjectShareStore) {
    let folder = tempfile::tempdir().expect("a folder");
    let store = ProjectShareStore::new(folder.path());
    (folder, store)
}

fn refused(result: Result<ServerState, ShareFailure>) -> &'static str {
    match result {
        Err(ShareFailure::Refused(key)) => key,
        Err(ShareFailure::Stale) => "stale",
        Err(other) => panic!("{other:?}"),
        Ok(_) => "ok",
    }
}

#[test]
fn it_saves_a_list_bumps_the_revision_and_reloads_it() {
    let (folder, store) = open();
    let saved = store.set(SERVER, &input(0, vec![("b", picked(Level::Chat, &["t1"], &["g1"]))]), &world(), false).expect("saved");
    assert_eq!(saved.revision, 1);
    let reloaded = ProjectShareStore::new(folder.path());
    let state = reloaded.get(SERVER);
    assert_eq!(state.revision, 1);
    let record = state.projects.get("p1").expect("the project");
    assert_eq!(record.members.get("b"), Some(&picked(Level::Chat, &["t1"], &["g1"])));
    let file: Value = serde_json::from_str(&std::fs::read_to_string(folder.path().join("codebot-project-shares-v1.json")).expect("file")).expect("json");
    assert_eq!(file["version"], 1);
    assert_eq!(file["servers"][SERVER]["projects"]["p1"]["members"]["b"]["chats"]["tasks"][0], "t1");
    assert_eq!(file["servers"][SERVER]["projects"]["p1"]["trustedFullAccess"], false);
}

#[test]
fn it_refuses_a_stale_revision_and_keeps_the_state() {
    let (_folder, store) = open();
    store.set(SERVER, &input(0, vec![("b", picked(Level::View, &[], &[]))]), &world(), false).expect("first");
    assert_eq!(refused(store.set(SERVER, &input(0, vec![]), &world(), false)), "stale");
    assert_eq!(store.get(SERVER).revision, 1);
}

#[test]
fn it_refuses_manage_with_a_pick_an_unknown_member_an_unknown_chat_and_too_many_people() {
    let (_folder, store) = open();
    let all = Entry { level: Level::View, chats: Chats::all() };
    assert_eq!(refused(store.set(SERVER, &input(0, vec![("b", picked(Level::Manage, &[], &[]))]), &world(), false)), "error.project.sharingManageNeedsAllChats");
    assert_eq!(refused(store.set(SERVER, &input(0, vec![("zz", all.clone())]), &world(), false)), "error.project.sharingUnknownMember");
    assert_eq!(refused(store.set(SERVER, &input(0, vec![("b", picked(Level::View, &["t9"], &[]))]), &world(), false)), "error.project.sharingUnknownChat");
    assert_eq!(refused(store.set(SERVER, &input(0, vec![("b", picked(Level::View, &[], &["g2"]))]), &world(), false)), "error.project.sharingUnknownChat");
    let many: Vec<(&str, Entry)> = (0..201).map(|_| ("b", all.clone())).collect();
    assert_eq!(refused(store.set(SERVER, &input(0, many), &world(), false)), "error.project.sharingLimit");
    let mut unknown = input(0, vec![]);
    unknown.project_id = "nope".to_owned();
    assert_eq!(refused(store.set(SERVER, &unknown, &world(), false)), "error.project.notFound");
    assert_eq!(store.get(SERVER).revision, 0);
}

#[test]
fn it_refuses_a_save_over_the_chat_limits() {
    let (_folder, store) = open();
    let ids: Vec<String> = (0..2001).map(|n| format!("t{n}")).collect();
    let many = Entry { level: Level::View, chats: Chats { all: false, main: Vec::new(), tasks: ids } };
    assert_eq!(refused(store.set(SERVER, &input(0, vec![("b", many)]), &world(), false)), "error.project.sharingEntryChatLimit");
    let ids: Vec<String> = (0..1500).map(|n| format!("t{n}")).collect();
    let part = Entry { level: Level::View, chats: Chats { all: false, main: Vec::new(), tasks: ids } };
    let mut over = input(0, vec![("b", part.clone()), ("c", part.clone())]);
    over.everyone = Some(part.clone());
    over.members.push(("d".to_owned(), part.clone()));
    over.members.push(("e".to_owned(), part));
    assert_eq!(refused(store.set(SERVER, &over, &world(), false)), "error.project.sharingProjectChatLimit");
}

#[test]
fn it_records_a_started_chat_for_the_starter_only_and_keeps_the_revision() {
    let (_folder, store) = open();
    store.set(SERVER, &input(0, vec![("b", picked(Level::Chat, &["t1"], &[])), ("c", picked(Level::Chat, &[], &[]))]), &world(), false).expect("saved");
    store.add_started(SERVER, "p1", &["b".to_owned()], "t4").expect("started");
    let state = store.get(SERVER);
    assert_eq!(state.revision, 1);
    let record = state.projects.get("p1").expect("project");
    assert_eq!(record.started.get("b"), Some(&StartedRecord { tasks: vec!["t4".to_owned()], hidden: Vec::new() }));
    assert!(record.started.get("c").is_none());
    assert_eq!(record.members.get("b"), Some(&picked(Level::Chat, &["t1"], &[])));
}

#[test]
fn it_records_nothing_for_a_person_with_an_all_chats_entry_or_with_no_entry() {
    let (_folder, store) = open();
    store.set(SERVER, &input(0, vec![("b", Entry { level: Level::Chat, chats: Chats::all() })]), &world(), false).expect("saved");
    store.add_started(SERVER, "p1", &["b".to_owned(), "c".to_owned()], "t4").expect("started");
    let state = store.get(SERVER);
    assert!(state.projects.get("p1").expect("project").started.is_empty());
}

#[test]
fn it_refuses_the_2001st_started_chat_of_one_person() {
    let (_folder, store) = open();
    store.set(SERVER, &input(0, vec![("b", picked(Level::Chat, &[], &[]))]), &world(), false).expect("saved");
    for n in 0..2000 {
        store.add_started(SERVER, "p1", &["b".to_owned()], &format!("s{n}")).expect("started");
    }
    assert_eq!(store.add_started(SERVER, "p1", &["b".to_owned()], "s2000"), Err(ShareFailure::Refused("error.project.sharingChatLimit")));
    assert_eq!(store.add_started(SERVER, "p1", &["b".to_owned()], "s5"), Ok(()));
}

#[test]
fn it_sets_hidden_marks_for_the_named_person_only() {
    let (_folder, store) = open();
    let world = {
        let mut world = world();
        world.projects.get_mut("p1").expect("p1").task_ids.extend(["t6".to_owned()]);
        world
    };
    store.set(SERVER, &input(0, vec![("b", picked(Level::Chat, &[], &[])), ("c", picked(Level::Chat, &[], &[]))]), &world, false).expect("saved");
    for (member, task) in [("b", "t4"), ("b", "t5"), ("c", "t6")] {
        store.add_started(SERVER, "p1", &[member.to_owned()], task).expect("started");
    }
    let mut save = input(1, vec![("b", picked(Level::Chat, &[], &[])), ("c", picked(Level::Chat, &[], &[]))]);
    save.hidden_started = Some(vec![("b".to_owned(), vec!["t4".to_owned(), "t6".to_owned()])]);
    store.set(SERVER, &save, &world, false).expect("saved");
    let state = store.get(SERVER);
    let record = state.projects.get("p1").expect("project");
    assert_eq!(record.started.get("b").expect("b").hidden, vec!["t4".to_owned()]);
    assert!(record.started.get("c").expect("c").hidden.is_empty());
}

#[test]
fn it_drops_the_started_record_when_the_last_deciding_entry_goes() {
    let (_folder, store) = open();
    store.set(SERVER, &input(0, vec![("b", picked(Level::Chat, &[], &[]))]), &world(), false).expect("saved");
    store.add_started(SERVER, "p1", &["b".to_owned()], "t4").expect("started");
    store.set(SERVER, &input(1, vec![]), &world(), false).expect("saved");
    assert!(store.get(SERVER).projects.get("p1").is_none_or(|record| record.started.is_empty()));
}

#[test]
fn leave_removes_only_the_own_entry() {
    let (_folder, store) = open();
    let mut save = input(0, vec![("b", picked(Level::View, &[], &[])), ("c", picked(Level::View, &[], &[]))]);
    save.everyone = Some(Entry { level: Level::View, chats: Chats::all() });
    store.set(SERVER, &save, &world(), false).expect("saved");
    let state = store.leave(SERVER, "p1", "b", &world()).expect("left");
    assert_eq!(state.revision, 2);
    let record = state.projects.get("p1").expect("project");
    assert!(!record.members.contains("b"));
    assert!(record.members.contains("c"));
    assert!(record.everyone.is_some());
    assert_eq!(refused(store.leave(SERVER, "p1", "b", &world())), "error.project.sharingNotShared");
    assert_eq!(refused(store.leave(SERVER, "p1", "zz", &world())), "error.project.sharingNotShared");
}

#[test]
fn it_prunes_a_person_who_left_and_a_deleted_thread_without_a_new_revision() {
    let (_folder, store) = open();
    store.set(SERVER, &input(0, vec![("b", picked(Level::Chat, &["t1", "t2"], &["g1"])), ("c", picked(Level::View, &[], &[]))]), &world(), false).expect("saved");
    let mut smaller = world();
    smaller.member_ids.remove("c");
    smaller.projects.get_mut("p1").expect("p1").task_ids.remove("t2");
    store.prune(SERVER, &smaller).expect("pruned");
    let state = store.get(SERVER);
    assert_eq!(state.revision, 1);
    let record = state.projects.get("p1").expect("project");
    assert!(!record.members.contains("c"));
    assert_eq!(record.members.get("b"), Some(&picked(Level::Chat, &["t1"], &["g1"])));
}

#[test]
fn it_drops_a_project_that_does_not_exist_and_removes_a_member_and_a_project() {
    let (_folder, store) = open();
    store.set(SERVER, &input(0, vec![("b", picked(Level::View, &[], &[])), ("c", picked(Level::View, &[], &[]))]), &world(), false).expect("saved");
    store.remove_member(SERVER, "b").expect("removed");
    assert!(!store.get(SERVER).projects.get("p1").expect("project").members.contains("b"));
    let mut gone = world();
    gone.projects.remove("p1");
    store.prune(SERVER, &gone).expect("pruned");
    assert!(store.get(SERVER).projects.is_empty());
    store.set(SERVER, &input(1, vec![("b", picked(Level::View, &[], &[]))]), &world(), false).expect("saved");
    store.remove_project(SERVER, "p1").expect("removed");
    assert!(store.get(SERVER).projects.is_empty());
}

#[test]
fn it_treats_a_damaged_file_as_closed_and_does_not_write_it_on_a_chat_start() {
    let folder = tempfile::tempdir().expect("folder");
    let path = folder.path().join("codebot-project-shares-v1.json");
    std::fs::write(&path, "{not json").expect("write");
    let store = ProjectShareStore::new(folder.path());
    assert!(store.damaged());
    assert!(matches!(store.view(SERVER), View::Damaged));
    assert_eq!(store.add_started(SERVER, "p1", &["b".to_owned()], "t5"), Err(ShareFailure::Damaged));
    assert_eq!(std::fs::read_to_string(&path).expect("read"), "{not json");
    store.set(SERVER, &input(0, vec![]), &world(), false).expect("saved");
    assert!(!store.damaged());
    let copy = folder.path().join("codebot-project-shares-v1.json.damaged-0");
    assert_eq!(std::fs::read_to_string(copy).expect("the copy"), "{not json");
}

#[test]
fn it_closes_a_file_with_a_wrong_shape_and_starts_empty_when_the_file_is_missing() {
    let folder = tempfile::tempdir().expect("folder");
    std::fs::write(
        folder.path().join("codebot-project-shares-v1.json"),
        r#"{"version":1,"servers":{"srv":{"revision":1,"projects":{"p1":{"members":{"b":{"level":"root"}}}}}}}"#,
    )
    .expect("write");
    assert!(ProjectShareStore::new(folder.path()).damaged());
    let (_folder, empty) = open();
    assert!(!empty.damaged());
    assert_eq!(empty.get(SERVER), ServerState::default());
}

#[test]
fn the_deciding_entry_is_the_own_entry_else_the_everyone_entry() {
    let mut record = Record { everyone: Some(Entry { level: Level::View, chats: Chats::all() }), ..Record::default() };
    record.members.insert("b", picked(Level::Chat, &["t1"], &[]));
    assert_eq!(deciding_entry(Some(&record), "b").map(|entry| entry.level), Some(Level::Chat));
    assert_eq!(deciding_entry(Some(&record), "c").map(|entry| entry.level), Some(Level::View));
    assert!(deciding_entry(None, "b").is_none());
}
