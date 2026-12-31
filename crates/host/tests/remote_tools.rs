#![cfg(unix)]

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use codebot_host::remote_tools::{Limits, OpenTerminal, RemoteTools, ToolAction, ToolRecord, ToolsError, parse_policy};
use codebot_team::auth::TeamRole;
use codebot_team::store::{MemberSummary, RemoteSessionInput, SharedTeamStore, TeamStore};
use nix::errno::Errno;
use nix::sys::signal::{Signal, kill};
use nix::unistd::Pid;
use serde_json::{Value, json};

const PASSWORD: &str = "correct horse battery";
const SESSION: &str = "session-laptop";
const PHONE: &str = "session-phone";

struct Setup {
    tools: Arc<RemoteTools>,
    store: SharedTeamStore,
    owner: MemberSummary,
    admin: MemberSummary,
    member: MemberSummary,
    records: Arc<Mutex<Vec<ToolRecord>>>,
    folder: tempfile::TempDir,
}

fn connect(store: &mut TeamStore, person: &MemberSummary, session: &str, expires_at: Option<i64>) {
    store
        .open_remote_session(RemoteSessionInput {
            session_id: session.into(),
            membership_id: person.id.clone(),
            user_id: person.username.clone(),
            role: person.role,
            expires_at,
        })
        .expect("a session");
}

fn now_ms() -> i64 {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).expect("the time");
    i64::try_from(now.as_millis()).expect("the time")
}

fn number_in(text: &str) -> Option<i32> {
    text.split("<pid:").skip(1).find_map(|rest| rest.split_once('>')?.0.parse().ok())
}

fn runs(pid: i32) -> bool {
    kill(Pid::from_raw(pid), None) != Err(Errno::ESRCH)
}

async fn gone(pid: i32) -> bool {
    for _ in 0..100 {
        if !runs(pid) {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    false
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
        for person in [&owner, &admin, &member] {
            connect(&mut store, person, SESSION, None);
        }
        connect(&mut store, &owner, PHONE, None);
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

    fn type_text(&self, id: &str, sequence: u64, data: &str) {
        assert_eq!(self.tools.write(&self.owner, SESSION, id, sequence, data), Ok(json!({ "sequence": sequence })));
    }

    async fn ready(&self, id: &str) -> u64 {
        self.type_text(id, 1, "printf '<%s>\\n' ready\r");
        self.read_until(id, 0, "<ready>").await.1
    }

    async fn program(&self, id: &str, script: &str) -> i32 {
        let mut after = self.ready(id).await;
        self.type_text(id, 2, &format!("sh -c '{script}'\r"));
        let started = Instant::now();
        let mut text = String::new();
        loop {
            assert!(started.elapsed() < Duration::from_secs(30), "no number in {text:?}");
            let answer = self.read(id, after).await.expect("the output");
            text.push_str(answer["data"].as_str().expect("the text"));
            after = answer["next"].as_u64().expect("the next position");
            if let Some(pid) = number_in(&text) {
                return pid;
            }
        }
    }

    fn closed(&self) -> usize {
        self.records.lock().unwrap().iter().filter(|record| record.action == ToolAction::TerminalClosed).count()
    }

    fn count(&self, person: &MemberSummary, session: &str) -> usize {
        self.tools.list(person, session).expect("the list")["terminals"].as_array().expect("terminals").len()
    }

    async fn commands_end(&self) -> bool {
        for _ in 0..100 {
            if !self.tools.command_running() {
                return true;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        false
    }

    async fn ends_by_itself(&self, id: &str) -> bool {
        for _ in 0..100 {
            self.tools.sweep();
            let list = self.tools.list(&self.owner, SESSION).expect("the list");
            if !list["terminals"].as_array().expect("terminals").iter().any(|terminal| terminal["id"] == id) {
                return true;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        false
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
    assert_eq!(setup.tools.policy().unwrap(), json!({ "access": "owner" }));
    assert_eq!(setup.tools.require(&setup.admin), Err(ToolsError::Forbidden));
    setup.allow("admins");
    let disabled = MemberSummary { disabled: true, ..setup.admin.clone() };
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
        assert!(text.len() <= 2_500);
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
    setup.allow("admins");
    let id = setup.open(&setup.owner, "one").unwrap();
    assert_eq!(setup.tools.write(&setup.admin, SESSION, &id, 1, "x"), Err(ToolsError::Closed));
    assert_eq!(setup.tools.write(&setup.owner, PHONE, &id, 1, "x"), Err(ToolsError::Closed));
    assert_eq!(setup.tools.resize(&setup.admin, SESSION, &id, 90, 30), Err(ToolsError::Closed));
    setup.tools.close(&setup.admin, SESSION, &id).unwrap();
    assert_eq!(setup.tools.list(&setup.owner, PHONE).unwrap(), json!({ "terminals": [] }));
    assert_eq!(setup.tools.resize(&setup.owner, SESSION, &id, 90, 30), Ok(()));
    setup.tools.end_session(PHONE);
    assert!(setup.read(&id, 0).await.is_ok());
    setup.tools.end_session(SESSION);
    assert_eq!(setup.read(&id, 0).await, Err(ToolsError::Closed));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_person_who_loses_the_right_loses_the_terminal() {
    let setup = setup(quick()).await;
    setup.allow("admins");
    setup.open(&setup.admin, "one").unwrap();
    setup.store.lock().update_member(&setup.admin.id, Some(TeamRole::Member), None).unwrap();
    assert_eq!(setup.tools.list(&setup.admin, SESSION), Err(ToolsError::Forbidden), "the role changed");
    assert_eq!(setup.open(&setup.admin, "again"), Err(ToolsError::Forbidden), "the session still says admin");
    assert_eq!(setup.closed(), 1);

    setup.store.lock().update_member(&setup.admin.id, Some(TeamRole::Admin), None).unwrap();
    connect(&mut setup.store.lock(), &setup.admin, SESSION, None);
    setup.open(&setup.admin, "two").unwrap();
    setup.allow("owner");
    setup.allow("admins");
    assert_eq!(setup.count(&setup.admin, SESSION), 0, "the owner took the right back");

    setup.open(&setup.admin, "three").unwrap();
    setup.store.lock().remove_member(&setup.admin.id).unwrap();
    assert_eq!(setup.tools.list(&setup.admin, SESSION), Err(ToolsError::Forbidden), "the person was removed");
    assert_eq!(setup.open(&setup.admin, "again"), Err(ToolsError::Forbidden));
    let records = setup.records.lock().unwrap().clone();
    assert_eq!(records.iter().filter(|record| record.action == ToolAction::TerminalOpened).count(), 3);
    assert_eq!(records.iter().filter(|record| record.action == ToolAction::TerminalClosed).count(), 3);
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
async fn a_terminal_that_nobody_reads_ends_at_its_prompt() {
    let setup = setup(Limits { idle: Duration::from_millis(300), ..quick() }).await;
    let id = setup.open(&setup.owner, "one").unwrap();
    setup.ready(&id).await;
    assert!(setup.ends_by_itself(&id).await);
    assert_eq!(setup.read(&id, 0).await, Err(ToolsError::Closed));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_program_that_runs_keeps_the_terminal_for_a_longer_time() {
    let setup = setup(Limits { idle: Duration::from_millis(300), working: Duration::from_secs(4), ..quick() }).await;
    let id = setup.open(&setup.owner, "one").unwrap();
    let pid = setup.program(&id, "echo \"<pid:$$>\"; exec sleep 300").await;
    for _ in 0..10 {
        tokio::time::sleep(Duration::from_millis(100)).await;
        setup.tools.sweep();
    }
    assert_eq!(setup.count(&setup.owner, SESSION), 1);
    assert!(runs(pid));
    assert!(setup.ends_by_itself(&id).await);
    assert!(gone(pid).await);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_restart_can_see_a_command_in_a_terminal_of_another_device() {
    let setup = setup(quick()).await;
    assert!(!setup.tools.command_running());
    let quiet = setup.open(&setup.owner, "one").unwrap();
    setup.ready(&quiet).await;
    assert!(setup.commands_end().await, "a shell at its prompt is no command");
    let busy = setup.open(&setup.owner, "two").unwrap();
    let pid = setup.program(&busy, "echo \"<pid:$$>\"; exec sleep 300").await;
    assert!(setup.tools.command_running());
    kill(Pid::from_raw(pid), Signal::SIGTERM).unwrap();
    assert!(setup.commands_end().await);
    assert_eq!(setup.count(&setup.owner, SESSION), 2);
    setup.tools.end_all();
    assert!(setup.commands_end().await);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_person_without_a_stored_member_has_no_tools() {
    let setup = setup(quick()).await;
    setup.allow("admins");
    for role in [TeamRole::Admin, TeamRole::Member] {
        let guest = MemberSummary { id: "guest-1".into(), role, ..setup.admin.clone() };
        connect(&mut setup.store.lock(), &guest, "session-guest", None);
        assert_eq!(setup.tools.require(&guest), Err(ToolsError::Forbidden));
        assert_eq!(setup.tools.open(&guest, "session-guest", &setup.input("one")), Err(ToolsError::Forbidden));
    }
    let raised = MemberSummary { role: TeamRole::Admin, ..setup.member.clone() };
    assert_eq!(setup.tools.require(&raised), Err(ToolsError::Forbidden), "the stored role has no right");
    let lowered = MemberSummary { role: TeamRole::Member, ..setup.admin.clone() };
    assert_eq!(setup.tools.require(&lowered), Err(ToolsError::Forbidden), "the session role has no right");
    let owner = MemberSummary { id: "owner-of-the-account".into(), ..setup.owner.clone() };
    assert_eq!(setup.tools.require(&owner), Ok(()));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_session_that_expires_or_closes_without_a_request_ends_its_terminals() {
    let setup = setup(quick()).await;
    connect(&mut setup.store.lock(), &setup.owner, "session-short", Some(now_ms() + 1_500));
    setup.tools.open(&setup.owner, "session-short", &setup.input("one")).unwrap();
    setup.open(&setup.owner, "two").unwrap();
    setup.tools.sweep();
    assert_eq!(setup.closed(), 0, "a break of the connection ends nothing");
    tokio::time::sleep(Duration::from_millis(1_700)).await;
    setup.tools.sweep();
    assert_eq!(setup.closed(), 1);
    assert_eq!(setup.count(&setup.owner, SESSION), 1);
    assert!(setup.tools.open(&setup.owner, "session-short", &setup.input("three")).is_err());
    assert!(setup.tools.open(&setup.owner, "session-unknown", &setup.input("four")).is_err());
    setup.tools.end_all();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_person_who_is_removed_while_the_terminal_opens_gets_none() {
    let setup = setup(quick()).await;
    setup.allow("admins");
    let tools = RemoteTools::with_limits(setup.folder.path(), quick());
    tools.set_members(setup.store.clone());
    let (store, admin) = (setup.store.clone(), setup.admin.id.clone());
    let ended = Arc::new(Mutex::new(0));
    let count = Arc::clone(&ended);
    tools.set_recorder(Box::new(move |record| match record.action {
        ToolAction::TerminalOpened => store.lock().remove_member(&admin).expect("removed"),
        _ => *count.lock().unwrap() += 1,
    }));
    assert!(tools.open(&setup.admin, SESSION, &setup.input("one")).is_err());
    assert_eq!(*ended.lock().unwrap(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_end_of_a_terminal_ends_a_program_that_ignores_the_first_signals() {
    let setup = setup(quick()).await;
    let id = setup.open(&setup.owner, "one").unwrap();
    let pid = setup.program(&id, "trap \"\" HUP INT TERM; echo \"<pid:$$>\"; while :; do sleep 1; done").await;
    setup.type_text(&id, 3, &"echo later\r".repeat(2_000));
    let started = Instant::now();
    setup.tools.close(&setup.owner, SESSION, &id).unwrap();
    assert!(started.elapsed() < Duration::from_secs(1), "the answer does not wait");
    assert!(gone(pid).await);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_end_of_a_terminal_ends_its_background_jobs() {
    let setup = setup(quick()).await;
    let id = setup.open(&setup.owner, "one").unwrap();
    let pid = setup.program(&id, "sleep 300 & echo \"<pid:$!>\"").await;
    assert!(runs(pid));
    let ending = setup.tools.end_all();
    tokio::task::spawn_blocking(move || ending.wait()).await.unwrap();
    assert!(gone(pid).await);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_background_job_does_not_hide_the_end_of_the_shell() {
    let setup = setup(quick()).await;
    let id = setup.open(&setup.owner, "one").unwrap();
    let pid = setup.program(&id, "sleep 300 & echo \"<pid:$!>\"").await;
    setup.type_text(&id, 3, "exit 4\r");
    let started = Instant::now();
    let mut after = 0;
    loop {
        assert!(started.elapsed() < Duration::from_secs(20), "the end of the shell does not show");
        let answer = setup.read(&id, after).await.unwrap();
        after = answer["next"].as_u64().unwrap();
        if answer["running"] == false {
            assert_eq!(answer["exitCode"], 4);
            break;
        }
    }
    setup.tools.close(&setup.owner, SESSION, &id).unwrap();
    assert_eq!(setup.count(&setup.owner, SESSION), 0);
    let _ = kill(Pid::from_raw(pid), Signal::SIGKILL);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_folder_that_does_not_exist_is_refused() {
    let setup = setup(quick()).await;
    for cwd in ["/no/such/folder", "relative"] {
        let input = OpenTerminal { cwd: Some(cwd.into()), ..setup.input("one") };
        assert_eq!(setup.tools.open(&setup.owner, SESSION, &input), Err(ToolsError::NoFolder));
    }
    assert_eq!(setup.count(&setup.owner, SESSION), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn text_that_is_not_utf_8_keeps_the_positions() {
    let setup = setup(quick()).await;
    let id = setup.open(&setup.owner, "one").unwrap();
    let after = setup.ready(&id).await;
    setup.type_text(&id, 2, "printf 'a\\377b\\303(c\\360\\237\\230\\200<%s>\\n' end\r");
    let (text, _) = setup.read_until(&id, after, "<end>").await;
    assert!(text.contains("a\u{fffd}b\u{fffd}(c😀<end>"), "{text:?}");
    setup.tools.end_all();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fast_output_comes_whole_to_a_reader() {
    let setup = setup(quick()).await;
    let id = setup.open(&setup.owner, "one").unwrap();
    let after = setup.ready(&id).await;
    setup.type_text(&id, 2, "yes abcdefg | head -n 400000; printf '<%s>\\n' end\r");
    let (text, _) = setup.read_until(&id, after, "<end>").await;
    let lines = text.replace('\r', "").matches("abcdefg\n").count();
    assert_eq!(lines, 400_000);
    setup.tools.end_all();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_list_stays_short_after_many_ended_terminals() {
    let setup = setup(quick()).await;
    let mut opened = 0;
    while opened < 72 {
        let ids: Vec<String> = (opened..opened + 8).map(|key| setup.open(&setup.owner, &key.to_string()).unwrap()).collect();
        opened += ids.len();
        for id in &ids {
            setup.type_text(id, 1, "exit\r");
        }
        let started = Instant::now();
        loop {
            assert!(started.elapsed() < Duration::from_secs(60), "the shells do not end");
            let list = setup.tools.list(&setup.owner, SESSION).unwrap();
            if list["terminals"].as_array().unwrap().iter().all(|terminal| terminal["running"] == false) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(setup.count(&setup.owner, SESSION) <= 8);
    assert_eq!(setup.closed(), 72);
}
