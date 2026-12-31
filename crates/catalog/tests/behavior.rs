//! Behavior tests: skill folders on disk, memory search on an in-memory SQLite, and the CLI wrappers
//! against fake CLI scripts. No real vault, no real `op` or `pass-cli` is ever started.
#[cfg(unix)]
#[path = "../../bridge/tests/support/executable.rs"]
mod executable;
use codebot_catalog::{memory, password, plugins, skills};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::time::Duration;
use tokio_util::sync::CancellationToken;

fn write(path: &Path, text: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

fn skill(name: &str, description: &str) -> String {
    format!("---\nname: {name}\ndescription: {description}\n---\nbody\n")
}

#[test]
fn home_skills_list_only_valid_unmarked_skills() {
    let home = tempfile::tempdir().unwrap();
    let base = home.path().join(".agents/skills");
    write(&base.join("good/SKILL.md"), &skill("good", "Good one"));
    write(&base.join("wrong-name/SKILL.md"), &skill("other", "x"));
    write(&base.join(".hidden/SKILL.md"), &skill(".hidden", "x"));
    write(&base.join("no-file/readme.md"), "x");
    write(&base.join("managed/SKILL.md"), &skill("managed", "x"));
    write(&base.join("managed/.codebot-managed.json"), "{}");
    let listed = skills::list_home_skills(home.path());
    assert_eq!(listed.iter().map(|s| s.slug.as_str()).collect::<Vec<_>>(), ["good", "managed"]);
    assert_eq!(skills::user_skill_folder_names(&base), ["good", "wrong-name"]);
    let installed = skills::list_home_folder_skills(home.path(), &BTreeSet::from(["managed".to_owned()]));
    assert_eq!(installed.len(), 1);
    assert_eq!(installed[0].skill_id, "home:good");
    assert_eq!(installed[0].location, "~/.agents/skills/good");
}

#[test]
fn workspace_folder_skills_report_problems() {
    let ws = tempfile::tempdir().unwrap();
    write(&ws.path().join(".claude/skills/ok/SKILL.md"), &skill("ok", "Fine"));
    write(&ws.path().join(".claude/skills/bad/SKILL.md"), "no frontmatter");
    write(&ws.path().join(".agents/skills/only-agents/SKILL.md"), &skill("only-agents", "Fine"));
    write(&ws.path().join(".claude/skills/big/SKILL.md"), &"x".repeat(300 * 1024));
    let provider = skills::FolderProvider {
        reads: vec![".claude/skills".into()],
        cli_name: "claude".into(),
        all_folders: vec![".agents/skills".into(), ".claude/skills".into()],
    };
    let found = skills::list_folder_skills(ws.path(), &provider, &BTreeSet::new());
    let by_name: BTreeMap<_, _> = found.iter().map(|s| (s.name.as_str(), s)).collect();
    assert_eq!(by_name["ok"].problem, None);
    assert_eq!(by_name["ok"].location, ".claude/skills/ok");
    assert_eq!(by_name["bad"].problem.as_deref(), Some("SKILL.md must begin with YAML frontmatter."));
    assert_eq!(by_name["big"].problem.as_deref(), Some("SKILL.md is larger than 256 KB."));
    assert!(by_name["only-agents"].problem.as_deref().unwrap().contains("claude does not read .agents/skills"));
    assert_eq!(found.iter().map(|s| s.name.as_str()).collect::<Vec<_>>(), ["bad", "big", "ok", "only-agents"]);
}

#[test]
fn plugin_catalog_validates_and_loads() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../resources/plugin-catalog");
    let problems = plugins::validate_catalog(&root);
    assert!(problems.is_empty(), "{problems:?}");
    let servers = plugins::load_catalog_plugin_servers(&root);
    assert!(servers.len() > 200, "{}", servers.len());
    assert!(servers.iter().any(|s| s.transport == "http" && !s.url.is_empty()));
    assert!(servers.iter().any(|s| s.transport == "stdio" && !s.command.is_empty()));
}

#[test]
fn plugin_catalog_validation_finds_problems() {
    let dir = tempfile::tempdir().unwrap();
    write(&dir.path().join("catalog.json"), r#"{"schemaVersion":1,"plugins":[{"slug":"a","version":"1.0.0","detailSha256":"00"},{"slug":"../x","version":"1"},{"slug":"b","version":"1.0.0"}]}"#);
    write(&dir.path().join("a/1.0.0.json"), r#"{"slug":"zzz","version":"1.0.0","apps":[]}"#);
    let problems = plugins::validate_catalog(dir.path());
    assert!(problems.iter().any(|p| p.contains("a: detailSha256")));
    assert!(problems.iter().any(|p| p.contains("a: detail slug differs")));
    assert!(problems.iter().any(|p| p.contains("bad slug")));
    assert!(problems.iter().any(|p| p.contains("b: detail file")));
}

const SCHEMA: &str = "
CREATE TABLE projection_agent_memories (
  memory_id TEXT PRIMARY KEY, agent_id TEXT NOT NULL, text TEXT NOT NULL, normalized_text TEXT NOT NULL,
  origin TEXT NOT NULL, source_turn_id TEXT, created_at TEXT NOT NULL, updated_at TEXT NOT NULL,
  last_event_sequence INTEGER NOT NULL, site TEXT, UNIQUE(agent_id, normalized_text));
CREATE TABLE agent_memory_selections (
  memory_id TEXT PRIMARY KEY REFERENCES projection_agent_memories(memory_id) ON DELETE CASCADE,
  inclusion TEXT NOT NULL DEFAULT 'searchable', user_controlled INTEGER NOT NULL DEFAULT 0, revision INTEGER NOT NULL DEFAULT 0);
CREATE VIRTUAL TABLE agent_memory_search USING fts5(text, content='projection_agent_memories', content_rowid='rowid', tokenize='unicode61');
CREATE TRIGGER agent_memory_insert AFTER INSERT ON projection_agent_memories BEGIN
  INSERT INTO agent_memory_selections(memory_id) VALUES (new.memory_id);
  INSERT INTO agent_memory_search(rowid, text) VALUES (new.rowid, new.text);
END;";

fn memory_db() -> rusqlite::Connection {
    let conn = rusqlite::Connection::open_in_memory().unwrap();
    conn.execute_batch(SCHEMA).unwrap();
    for (id, text, site, updated) in [
        ("m1", "The user prefers dark mode in editors", None, "2026-01-01T00:00:00.000Z"),
        ("m2", "Deploys happen on Fridays", Some("example.com"), "2026-01-02T00:00:00.000Z"),
        ("m3", "ユーザーは日本語で話す", None, "2026-01-03T00:00:00.000Z"),
        ("m4", "Prefers preferences listed briefly", None, "2026-01-04T00:00:00.000Z"),
    ] {
        conn.execute(
            "INSERT INTO projection_agent_memories (memory_id, agent_id, text, normalized_text, origin, source_turn_id, created_at, updated_at, last_event_sequence, site) VALUES (?, 'a1', ?, ?, 'manual', NULL, ?, ?, 1, ?)",
            rusqlite::params![id, text, text, updated, updated, site],
        )
        .unwrap();
    }
    conn
}

#[test]
fn memory_reads_and_search() {
    // The read side is `codebot_db::memory::AgentMemoryStore` on a real migrated database.
    let dir = tempfile::tempdir().unwrap();
    let db = codebot_db::store::CodeBotDb::open(dir.path()).unwrap();
    for (id, text, site, updated) in [
        ("m1", "The user prefers dark mode in editors", None, "2026-01-01T00:00:00.000Z"),
        ("m2", "Deploys happen on Fridays", Some("example.com"), "2026-01-02T00:00:00.000Z"),
        ("m3", "ユーザーは日本語で話す", None, "2026-01-03T00:00:00.000Z"),
        ("m4", "Prefers preferences listed briefly", None, "2026-01-04T00:00:00.000Z"),
    ] {
        db.connection()
            .execute(
                "INSERT INTO projection_agent_memories (memory_id, agent_id, text, normalized_text, origin, source_turn_id, created_at, updated_at, last_event_sequence, site) VALUES (?, 'a1', ?, ?, 'manual', NULL, ?, ?, 1, ?)",
                rusqlite::params![id, text, text, updated, updated, site],
            )
            .unwrap();
    }
    let store = codebot_db::memory::AgentMemoryStore::new(&db);
    assert_eq!(store.count("a1").unwrap(), 4);
    let list = store.list("a1").unwrap();
    assert_eq!(list[0].id, "m4");
    assert_eq!(store.get("a1", "m2").unwrap().unwrap().site.as_deref(), Some("example.com"));
    assert!(store.get("other", "m2").unwrap().is_none());
    let hits = store.search("a1", "dark mode", 5).unwrap();
    assert_eq!(hits.memories[0].memory.id, "m1");
    assert_eq!(hits.memories[0].inclusion, "searchable");
    assert!(!hits.has_more);
    // prefix expansion for long words: "preference" finds "Prefers preferences"
    let prefix = store.search("a1", "preferences", 5).unwrap();
    assert!(prefix.memories.iter().any(|m| m.memory.id == "m4"));
    // unindexed script: the term sits inside unspaced text
    let cjk = store.search("a1", "日本語", 5).unwrap();
    assert_eq!(cjk.memories[0].memory.id, "m3");
    for (query, limit) in [("!!!", 5), ("x", 11)] {
        let error = store.search("a1", query, limit).unwrap_err();
        assert!(matches!(error, codebot_db::schema::DbError::Memory { code: "query", .. }), "{error:?}");
    }
    let sites = memory::memory_sites_for_host("www.example.com");
    assert_eq!(store.list_for_sites("a1", &sites, 5).unwrap().len(), 1);
    let page = store.list_page("a1", None).unwrap();
    assert_eq!(page.memories.len(), 4);
    assert!(!page.has_more);
}

#[test]
fn memory_save_plan_dedupes_limits_and_bumps_time() {
    let conn = memory_db();
    let now = "2026-02-01T00:00:00.000Z";
    let dup = memory::plan_save(&conn, "a1", None, "  Deploys happen on Fridays ", false, 10, now, "new").unwrap();
    assert_eq!(dup.existing.as_deref(), Some("m2"));
    let fresh = memory::plan_save(&conn, "a1", None, "A new fact", false, 10, now, "new-id").unwrap();
    assert_eq!((fresh.id.as_deref(), fresh.created_at.as_deref()), (Some("new-id"), Some(now)));
    assert!(memory::plan_save(&conn, "a1", None, "Another", false, 4, now, "x").unwrap_err().message.contains("up to 4"));
    assert!(memory::plan_save(&conn, "a1", None, "Another", true, 4, now, "x").is_ok());
    let older = memory::plan_save(&conn, "a1", Some("m4"), "Edited", false, 10, "2026-01-01T00:00:00.000Z", "x").unwrap();
    assert_eq!(older.updated_at.as_deref(), Some("2026-01-04T00:00:00.001Z"));
    assert!(memory::plan_save(&conn, "a1", Some("gone"), "x", false, 10, now, "x").is_err());
    assert!(memory::plan_save(&conn, "a1", None, "   ", false, 10, now, "x").is_err());
    assert!(memory::plan_save(&conn, "a1", None, &"y".repeat(501), false, 10, now, "x").is_err());
}

#[cfg(unix)]
mod cli {
    use super::*;

    fn script(dir: &Path, name: &str, body: &str) -> std::path::PathBuf {
        let path = dir.join(name);
        crate::executable::write(&path, format!("#!/bin/sh\n{body}\n"));
        path
    }

    fn env_with(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
        let mut env = password::process_env();
        env.extend(pairs.iter().map(|(k, v)| ((*k).to_owned(), (*v).to_owned())));
        env
    }

    #[tokio::test]
    async fn op_runner_returns_stdout_and_drops_identity_variables() {
        let dir = tempfile::tempdir().unwrap();
        let fake = script(dir.path(), "op", r#"echo "args=$* token=${OP_SERVICE_ACCOUNT_TOKEN:-none} host=${OP_CONNECT_HOST:-none} keep=${KEEP_ME:-none}""#);
        let parent = env_with(&[("OP_SERVICE_ACCOUNT_TOKEN", "ops_x"), ("OP_CONNECT_HOST", "h"), ("KEEP_ME", "yes")]);
        let out = password::run_op_cli(&fake, &password::op_args::account_list(), &parent, Duration::from_secs(10), &CancellationToken::new(), &password::redact_basic).await.unwrap();
        assert_eq!(out, "args=account list --format json token=none host=none keep=yes\n");
    }

    #[tokio::test]
    async fn op_runner_classifies_failures() {
        let dir = tempfile::tempdir().unwrap();
        let cancel = CancellationToken::new();
        let parent = password::process_env();
        let forbidden = script(dir.path(), "forbidden", r#"echo "first line" >&2; echo "[ERROR] (403) Forbidden ops_abcdefghijklmnopqrstuvwxyz0123" >&2; exit 1"#);
        match password::run_op_cli(&forbidden, &[], &parent, Duration::from_secs(10), &cancel, &password::redact_basic).await {
            Err(password::OpFailure::Cli { detail, forbidden }) => {
                assert!(forbidden);
                assert_eq!(detail, "[ERROR] (403) Forbidden [redacted]");
            }
            other => panic!("{other:?}"),
        }
        let down = script(dir.path(), "down", r#"echo "Cannot connect to 1Password app" >&2; exit 1"#);
        assert_eq!(
            password::run_op_cli(&down, &[], &parent, Duration::from_secs(10), &cancel, &password::redact_basic).await.unwrap_err(),
            password::OpFailure::AppUnreachable { stderr: "Cannot connect to 1Password app\n".into() }
        );
        let missing = dir.path().join("nope");
        assert_eq!(
            password::run_op_cli(&missing, &[], &parent, Duration::from_secs(1), &cancel, &password::redact_basic).await.unwrap_err(),
            password::OpFailure::Cli { detail: format!("spawn {} ENOENT", missing.display()), forbidden: false }
        );
    }

    #[tokio::test]
    async fn op_runner_uses_the_node_error_text_when_stderr_is_blank() {
        let dir = tempfile::tempdir().unwrap();
        let parent = password::process_env();
        let cancel = CancellationToken::new();
        let blank = script(dir.path(), "blank", r#"printf '  \n' >&2; exit 2"#);
        let args = vec!["item".to_owned(), "get".to_owned()];
        assert_eq!(
            password::run_op_cli(&blank, &args, &parent, Duration::from_secs(10), &cancel, &password::redact_basic).await.unwrap_err(),
            password::OpFailure::Cli { detail: format!("Command failed: {} item get\n  \n", blank.display()), forbidden: false }
        );
        let flood = script(dir.path(), "flood", r#"head -c 5000000 /dev/zero | tr '\000' a; echo late >&2"#);
        assert_eq!(
            password::run_op_cli(&flood, &[], &parent, Duration::from_secs(20), &cancel, &password::redact_basic).await.unwrap_err(),
            password::OpFailure::Cli { detail: "stdout maxBuffer length exceeded".into(), forbidden: false }
        );
    }

    #[tokio::test]
    async fn op_runner_retries_when_the_app_is_unreachable() {
        let dir = tempfile::tempdir().unwrap();
        let counter = dir.path().join("count");
        let body = format!(
            r#"n=$(cat "{c}" 2>/dev/null || echo 0); n=$((n+1)); echo $n > "{c}"; if [ $n -lt 3 ]; then echo "cannot connect to 1Password app" >&2; exit 1; fi; echo ok"#,
            c = counter.display()
        );
        let fake = script(dir.path(), "op", &body);
        let out = password::run_op_cli_with_retry(&fake, &[], &password::process_env(), Duration::from_secs(10), &CancellationToken::new(), &password::redact_basic).await.unwrap();
        assert_eq!(out.trim(), "ok");
        assert_eq!(std::fs::read_to_string(counter).unwrap().trim(), "3");
    }

    #[tokio::test]
    async fn runner_stops_on_cancel_and_timeout() {
        let dir = tempfile::tempdir().unwrap();
        let parent = password::process_env();
        let slow = script(dir.path(), "slow", "echo before >&2; sleep 30");
        let cancel = CancellationToken::new();
        let stopper = cancel.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(100)).await;
            stopper.cancel();
        });
        let started = std::time::Instant::now();
        assert_eq!(password::run_op_cli(&slow, &[], &parent, Duration::from_secs(20), &cancel, &password::redact_basic).await.unwrap_err(), password::OpFailure::Cancelled);
        assert!(started.elapsed() < Duration::from_secs(5));
        let started = std::time::Instant::now();
        let result = password::run_op_cli(&slow, &[], &parent, Duration::from_millis(300), &CancellationToken::new(), &password::redact_basic).await;
        assert_eq!(result.unwrap_err(), password::OpFailure::Cli { detail: "before".into(), forbidden: false });
        assert!(started.elapsed() < Duration::from_secs(5));
    }

    #[tokio::test]
    async fn per_stream_cap_keeps_the_prefix_and_stops_reading() {
        let dir = tempfile::tempdir().unwrap();
        let noisy = script(dir.path(), "noisy", r#"printf 'abcdefgh'; sleep 0.3; printf 'more' >&2; sleep 5"#);
        let started = std::time::Instant::now();
        let output = password::run_cli(&noisy, &[], &BTreeMap::new(), Duration::from_secs(20), 4, &CancellationToken::new()).await.unwrap();
        assert_eq!((output.stdout.as_str(), output.stderr.as_str()), ("abcd", ""));
        assert_eq!(output.overflow, Some(password::StreamKind::Stdout));
        assert!(output.killed && output.code.is_none());
        assert!(started.elapsed() < Duration::from_secs(4));
    }

    #[tokio::test]
    async fn proton_runner_uses_a_clean_environment() {
        let dir = tempfile::tempdir().unwrap();
        let fake = script(dir.path(), "pass-cli", r#"echo "$* update=$PROTON_PASS_NO_UPDATE_CHECK provider=$PROTON_PASS_KEY_PROVIDER secret=${SOME_SECRET:-none} home=$HOME"; echo oops >&2; exit 3"#);
        let parent = env_with(&[("SOME_SECRET", "hidden"), ("HOME", "/home/test")]);
        let extra = BTreeMap::from([("PROTON_PASS_KEY_PROVIDER".to_owned(), "env".to_owned())]);
        let out = password::run_proton_pass_cli(&fake, &password::proton_args::vault_list(), &parent, &extra, Duration::from_secs(10), &CancellationToken::new()).await.unwrap();
        assert_eq!(out.code, Some(3));
        assert_eq!(out.stdout, "vault list --output json update=1 provider=env secret=none home=/home/test\n");
        assert_eq!(out.stderr, "oops\n");
        assert_eq!(password::proton_args::item_totp("S", "I").last().unwrap(), "pass://S/I/totp?totp=code");
    }

    #[tokio::test]
    async fn proton_runner_streams_output_and_caps_the_total() {
        let dir = tempfile::tempdir().unwrap();
        let fake = script(dir.path(), "pass-cli", r#"printf 'Open https://account.proton.me/x\n'; sleep 0.3; printf 'éé' >&2; sleep 0.3; printf '0123456789abcdef'; sleep 5"#);
        let (sender, mut receiver) = tokio::sync::mpsc::unbounded_channel();
        let output = password::run_cli_streaming(&fake, &[], &BTreeMap::new(), Duration::from_secs(20), password::OutputCap::CombinedUnits(40), &CancellationToken::new(), Some(sender)).await.unwrap();
        let mut seen = Vec::new();
        while let Ok(item) = receiver.try_recv() {
            seen.push(item);
        }
        assert_eq!(seen, vec![(password::StreamKind::Stdout, "Open https://account.proton.me/x\n".to_owned()), (password::StreamKind::Stderr, "éé".to_owned())]);
        assert_eq!(output.stdout, "Open https://account.proton.me/x\n");
        assert_eq!(output.stderr, "éé");
        assert!(output.killed && output.code.is_none());
        let timed = script(dir.path(), "timed", "printf start; sleep 0.4; printf ' late'; sleep 30");
        let output = password::run_cli_streaming(&timed, &[], &BTreeMap::new(), Duration::from_millis(200), password::OutputCap::CombinedUnits(100), &CancellationToken::new(), None).await.unwrap();
        assert_eq!((output.stdout.as_str(), output.code, output.killed), ("start", None, true));
    }

    #[tokio::test]
    async fn proton_spawn_failure_is_reported() {
        let missing = std::path::PathBuf::from("/nonexistent/pass-cli");
        let result = password::run_proton_pass_cli(&missing, &[], &BTreeMap::new(), &BTreeMap::new(), Duration::from_secs(1), &CancellationToken::new()).await;
        assert_eq!(result.unwrap_err(), password::CliRunError::Spawn("spawn /nonexistent/pass-cli ENOENT".into()));
    }

    #[test]
    fn finds_op_in_path_and_appends_the_managed_copy() {
        let dir = tempfile::tempdir().unwrap();
        let op = script(dir.path(), "op", "true");
        let managed = dir.path().join("managed-op");
        let found = password::find_op_executables(&std::env::join_paths([dir.path(), dir.path()]).unwrap().to_string_lossy(), Some(managed.clone()));
        assert_eq!(found, vec![op, managed]);
    }
}

#[test]
fn op_json_parsing() {
    let accounts = password::parse_op_accounts(r#"[{"account_uuid":"U1","email":"a@b.c","url":"x.1password.com","extra":1}]"#).unwrap();
    assert_eq!(accounts.len(), 1);
    assert!(password::parse_op_accounts(r#"[{"account_uuid":""}]"#).is_err());
    assert!(password::parse_op_vaults(r#"[{"id":"v","name":"Shared with CodeBot"}]"#).is_ok());
    assert!(password::parse_op_vaults("nope").is_err());
}
