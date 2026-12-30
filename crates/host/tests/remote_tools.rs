#![cfg(unix)]

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use codebot_host::remote_tools::{Limits, OpenTerminal, RemoteTools, TerminalRecord, ToolsError, parse_policy};
use codebot_team::auth::TeamRole;
use codebot_team::store::{MemberSummary, SharedTeamStore, TeamStore};
use serde_json::{Value, json};

const PASSWORD: &str = "correct horse battery";
const SESSION: &str = "session-laptop";

struct Setup {
    tools: Arc<RemoteTools>,
    store: SharedTeamStore,
    owner: MemberSummary,
    admin: MemberSummary,
    member: MemberSummary,
    records: Arc<Mutex<Vec<TerminalRecord>>>,
    folder: tempfile::TempDir,
}

async fn setup(limits: Limits) -> Setup {
    let folder = tempfile::tempdir().expect("a folder");
    let file = folder.path().join("codebot-team-server-v2.json");
    let (store, owner, admin, member) = tokio::task::spawn_blocking(move || {
        let mut store = TeamStore::open(file);
        store.initialize().expect("initialize");
        store.configure("Studio", "owner", PASSWORD).expect("configure");
        let owner = store.member(&store.owner_member_id().expect("the owner")).expect("the owner");
        let mut join = |role, name: &str| {
            let invite = store.create_invite(role, None, false).expect("an invite");
            store.accept_invite(&invite.token, name, PASSWORD).expect("a member").member
        };
        let admin = join(TeamRole::Admin, "ada");
        let member = join(TeamRole::Member, "ben");
        (store, owner, admin, member)
    })
    .await
    .expect("the team");
    let store = SharedTeamStore::new(store);
    let tools = RemoteTools::with_limits(folder.path(), limits);
    tools.set_members(store.clone());
    let records = Arc::new(Mutex::new(Vec::new()));
    let kept = Arc::clone(&records);
    tools.set_recorder(Box::new(move |record| kept.lock().unwrap().push(record)));
    Setup { tools, store, owner, admin, member, records, folder }
}

impl Setup {
    fn input(&self, key: &str) -> OpenTerminal {
        OpenTerminal { key: key.into(), cwd: Some(self.folder.path().display().to_string()), cols: 80, rows: 24 }
    }

    fn open(&self, member: &MemberSummary, key: &str) -> Result<String, ToolsError> {
        let info = self.tools.open(member, SESSION, &self.input(key))?;
        Ok(info["id"].as_str().expect("an id").to_string())
    }

    async fn read(&self, id: &str, after: u64) -> Result<Value, ToolsError> {
        self.tools.read(&self.owner, SESSION, id, after, Duration::from_millis(500)).await
    }

    async fn read_until(&self, id: &str, mut after: u64, wanted: &str) -> (String, u64) {
        let started = Instant::now();
        let mut text = String::new();
        while !text.contains(wanted) {
            assert!(started.elapsed() < Duration::from_secs(30), "no {wanted:?} in {text:?}");
            let answer = self.read(id, after).await.expect("the output");
            assert_eq!(answer["from"], after, "no text is missing");
            text.push_str(answer["data"].as_str().expect("the text"));
            after = answer["next"].as_u64().expect("the next position");
        }
        (text, after)
    }

    fn allow(&self, access: &str) {
        self.tools.set_policy(parse_policy(&json!({ "access": access })).expect("a policy")).expect("saved");
    }
}

fn quick() -> Limits {
    Limits { longest_wait: Duration::from_millis(500), ..Limits::default() }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn only_the_owner_has_the_tools_until_the_policy_allows_more() {
    let setup = setup(quick()).await;
    assert_eq!(setup.tools.policy().unwrap(), json!({ "access": "owner" }));
    assert_eq!(setup.tools.require(&setup.owner), Ok(()));
    for person in [&setup.admin, &setup.member] {
        assert_eq!(setup.tools.require(person), Err(ToolsError::Forbidden));
        assert_eq!(setup.open(person, "one"), Err(ToolsError::Forbidden));
        assert_eq!(setup.tools.list(person, SESSION), Err(ToolsError::Forbidden));
    }
    setup.allow("admins");
    assert_eq!(setup.tools.require(&setup.admin), Ok(()));
    assert_eq!(setup.tools.require(&setup.member), Err(ToolsError::Forbidden));
    setup.allow("members");
    assert_eq!(setup.tools.require(&setup.member), Ok(()));
    let disabled = MemberSummary { disabled: true, ..setup.member.clone() };
    assert_eq!(setup.tools.require(&disabled), Err(ToolsError::Forbidden));
    assert!(parse_policy(&json!({ "access": "everyone" })).is_none());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_damaged_policy_file_allows_the_owner_only() {
    let folder = tempfile::tempdir().expect("a folder");
    std::fs::write(folder.path().join(codebot_host::remote_tools::REMOTE_TOOLS_POLICY_FILE), "{\"version\":1,\"access\":\"all\"}").unwrap();
    let setup = setup(quick()).await;
    let tools = RemoteTools::new(folder.path());
    assert_eq!(tools.require(&setup.owner), Ok(()));
    assert_eq!(tools.require(&setup.admin), Err(ToolsError::Forbidden));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn input_that_comes_twice_is_written_once() {
    let setup = setup(quick()).await;
    let id = setup.open(&setup.owner, "one").unwrap();
    let line = "printf '<%s>\\n' once\r";
    assert_eq!(setup.tools.write(&setup.owner, SESSION, &id, 1, line), Ok(json!({ "sequence": 1 })));
    assert_eq!(setup.tools.write(&setup.owner, SESSION, &id, 1, line), Ok(json!({ "sequence": 1 })));
    assert_eq!(setup.tools.write(&setup.owner, SESSION, &id, 3, line), Err(ToolsError::InputOrder));
    setup.tools.write(&setup.owner, SESSION, &id, 2, "printf '<%s>\\n' done\r").unwrap();
    let (text, _) = setup.read_until(&id, 0, "<done>").await;
    assert_eq!(text.matches("<once>").count(), 1, "{text:?}");
    let answer = setup.read(&id, 0).await.unwrap();
    assert_eq!(answer["inputSequence"], 2);
    let long = "x".repeat(200_000);
    assert_eq!(setup.tools.write(&setup.owner, SESSION, &id, 3, &long), Err(ToolsError::InputTooLong));
    setup.tools.end_all();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn output_that_nobody_read_comes_after_the_break() {
    let setup = setup(quick()).await;
    let id = setup.open(&setup.owner, "one").unwrap();
    setup.tools.write(&setup.owner, SESSION, &id, 1, "printf '<%s>\\n' first\r").unwrap();
    let (_, after) = setup.read_until(&id, 0, "<first>").await;
    setup.tools.write(&setup.owner, SESSION, &id, 2, "printf '<%s>\\n' second\r").unwrap();
    tokio::time::sleep(Duration::from_millis(1_500)).await;
    let (text, _) = setup.read_until(&id, after, "<second>").await;
    assert!(!text.contains("<first>"), "{text:?}");
    let list = setup.tools.list(&setup.owner, SESSION).unwrap();
    assert_eq!(list["terminals"][0]["id"], id.as_str());
    setup.tools.end_all();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn old_output_is_dropped_and_the_answer_says_where_it_starts() {
    let limits = Limits { kept_output: 2_000, unread_output: 1_000, follows: Duration::ZERO, ..quick() };
    let setup = setup(limits).await;
    let id = setup.open(&setup.owner, "one").unwrap();
    setup.tools.write(&setup.owner, SESSION, &id, 1, "i=0; while [ $i -lt 2000 ]; do echo line-$i; i=$((i+1)); done; printf '<%s>\\n' end\r").unwrap();
    let started = Instant::now();
    loop {
        assert!(started.elapsed() < Duration::from_secs(30));
        tokio::time::sleep(Duration::from_millis(200)).await;
        let answer = setup.read(&id, 0).await.unwrap();
        let text = answer["data"].as_str().unwrap();
        assert!(text.len() <= 2_000);
        if text.contains("<end>") {
            assert!(answer["from"].as_u64().unwrap() > 0);
            break;
        }
    }
    setup.tools.end_all();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_number_of_terminals_has_a_limit_and_a_repeated_open_gives_the_same_one() {
    let setup = setup(Limits { per_member: 2, total: 3, ..quick() }).await;
    setup.allow("admins");
    let first = setup.open(&setup.owner, "one").unwrap();
    assert_eq!(setup.open(&setup.owner, "one").unwrap(), first);
    setup.open(&setup.owner, "two").unwrap();
    assert_eq!(setup.open(&setup.owner, "three"), Err(ToolsError::TooMany));
    setup.open(&setup.admin, "one").unwrap();
    assert_eq!(setup.open(&setup.admin, "two"), Err(ToolsError::TooMany), "the total");
    setup.tools.close(&setup.owner, SESSION, &first).unwrap();
    setup.open(&setup.owner, "three").unwrap();
    setup.tools.end_all();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_terminal_belongs_to_one_person_and_one_device() {
    let setup = setup(quick()).await;
    setup.allow("members");
    let id = setup.open(&setup.owner, "one").unwrap();
    assert_eq!(setup.tools.write(&setup.member, SESSION, &id, 1, "x"), Err(ToolsError::Closed));
    assert_eq!(setup.tools.write(&setup.owner, "session-phone", &id, 1, "x"), Err(ToolsError::Closed));
    assert_eq!(setup.tools.resize(&setup.member, SESSION, &id, 90, 30), Err(ToolsError::Closed));
    setup.tools.close(&setup.member, SESSION, &id).unwrap();
    assert_eq!(setup.tools.list(&setup.owner, "session-phone").unwrap(), json!({ "terminals": [] }));
    assert_eq!(setup.tools.resize(&setup.owner, SESSION, &id, 90, 30), Ok(()));
    setup.tools.end_session("session-phone");
    assert!(setup.read(&id, 0).await.is_ok());
    setup.tools.end_session(SESSION);
    assert_eq!(setup.read(&id, 0).await, Err(ToolsError::Closed));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_person_who_loses_the_right_loses_the_terminal() {
    let setup = setup(quick()).await;
    setup.allow("admins");
    let count = |person: &MemberSummary| setup.tools.list(person, SESSION).map(|list| list["terminals"].as_array().unwrap().len());
    setup.open(&setup.admin, "one").unwrap();
    setup.store.lock().update_member(&setup.admin.id, Some(TeamRole::Member), None).unwrap();
    setup.tools.sweep();
    assert_eq!(count(&setup.admin), Ok(0), "the role changed");

    setup.store.lock().update_member(&setup.admin.id, Some(TeamRole::Admin), None).unwrap();
    setup.open(&setup.admin, "two").unwrap();
    setup.allow("owner");
    setup.allow("admins");
    assert_eq!(count(&setup.admin), Ok(0), "the owner took the right back");

    setup.open(&setup.admin, "three").unwrap();
    setup.store.lock().remove_member(&setup.admin.id).unwrap();
    setup.tools.sweep();
    assert_eq!(count(&setup.admin), Ok(0), "the person was removed");
    let records = setup.records.lock().unwrap().clone();
    assert_eq!(records.iter().filter(|record| record.opened).count(), 3);
    assert_eq!(records.iter().filter(|record| !record.opened).count(), 3);
    assert!(records.iter().all(|record| record.member_name == "ada"), "{records:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_waiting_read_ends_at_once_with_the_terminal() {
    let setup = setup(Limits::default()).await;
    let id = setup.open(&setup.owner, "one").unwrap();
    let mut after = 0;
    loop {
        let answer = setup.read(&id, after).await.unwrap();
        after = answer["next"].as_u64().unwrap();
        if answer["data"] == "" {
            break;
        }
    }
    let (tools, owner, waited) = (Arc::clone(&setup.tools), setup.owner.clone(), id.clone());
    let started = Instant::now();
    let reading = tokio::spawn(async move { tools.read(&owner, SESSION, &waited, after, Duration::from_secs(10)).await });
    tokio::time::sleep(Duration::from_millis(200)).await;
    setup.tools.end_member(&setup.owner.id);
    assert_eq!(reading.await.unwrap(), Err(ToolsError::Closed));
    assert!(started.elapsed() < Duration::from_secs(5));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_shell_that_ended_says_so_and_goes_away() {
    let setup = setup(Limits { ended: Duration::from_secs(2), ..quick() }).await;
    let id = setup.open(&setup.owner, "one").unwrap();
    setup.tools.write(&setup.owner, SESSION, &id, 1, "exit 3\r").unwrap();
    let started = Instant::now();
    let mut after = 0;
    loop {
        assert!(started.elapsed() < Duration::from_secs(30));
        let answer = setup.read(&id, after).await.unwrap();
        after = answer["next"].as_u64().unwrap();
        if answer["running"] == false {
            assert_eq!(answer["exitCode"], 3);
            break;
        }
    }
    tokio::time::sleep(Duration::from_millis(2_100)).await;
    setup.tools.sweep();
    assert_eq!(setup.read(&id, after).await, Err(ToolsError::Closed));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_terminal_that_nobody_reads_ends() {
    let setup = setup(Limits { idle: Duration::from_millis(300), ..quick() }).await;
    let id = setup.open(&setup.owner, "one").unwrap();
    tokio::time::sleep(Duration::from_millis(400)).await;
    setup.tools.sweep();
    assert_eq!(setup.read(&id, 0).await, Err(ToolsError::Closed));
}
