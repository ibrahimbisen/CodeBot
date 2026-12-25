//! Replays `ws-*.json` fixtures (recorded from the TypeScript explorer by tests/conformance/record-workspace.ts)
//! against the Rust implementation, through the real bridge server loop.
//!
//! Per fixture: build the `setup` tree in a temp folder, replace `${ROOT}` with its real path, add
//! `folders: [root]` to the params (the TS adapter does this in production), and compare events and outcome.
//! `setup.git` repositories are made with the same fixed names, dates and messages as the recorder, so the
//! commit hashes in the recorded params and results are the same here.
use base64::Engine;
use codebot_bridge::conformance::{Fixture, replay_through_server};
use codebot_bridge::server::Registry;
use codebot_workspace::{Workspace, WorkspaceConfig, register};
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

const MTIME_MS: u64 = 1_760_000_000_000;

fn fixtures_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tests/conformance/fixtures")
}

fn set_mtime(path: &Path) {
    let time = SystemTime::UNIX_EPOCH + Duration::from_millis(MTIME_MS);
    let file = std::fs::File::open(path).expect("open for mtime");
    file.set_modified(time).expect("set mtime");
}

fn build(setup: &Value, root: &Path) {
    let mut dirs = Vec::new();
    for (path, content) in setup["files"].as_object().expect("setup.files") {
        let full = root.join(path.trim_end_matches('/'));
        if path.ends_with('/') {
            std::fs::create_dir_all(&full).unwrap();
            dirs.push(full);
            continue;
        }
        std::fs::create_dir_all(full.parent().unwrap()).unwrap();
        let bytes = match content {
            Value::String(text) => text.clone().into_bytes(),
            other => base64::engine::general_purpose::STANDARD.decode(other["base64"].as_str().unwrap()).unwrap(),
        };
        std::fs::write(&full, bytes).unwrap();
        set_mtime(&full);
    }
    for dir in dirs {
        set_mtime(&dir);
    }
}

const GIT_SETUP: [&str; 8] =
    ["-c", "init.defaultBranch=main", "-c", "commit.gpgsign=false", "-c", "tag.gpgsign=false", "-c", "core.autocrlf=false"];
const LOCAL_SETTINGS: [(&str, &str); 2] = [("core.autocrlf", "false"), ("core.abbrev", "7")];

/// `gitSetup` of the recorder: no system or user settings, a fixed author and a date that grows per commit.
fn git_setup(cwd: &Path, args: &[&str], config: &Path, commits: u64) {
    let date = format!("{} +0000", 1_760_000_000 + commits * 60);
    let output = std::process::Command::new("git")
        .args(GIT_SETUP)
        .args(args)
        .current_dir(cwd)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", config)
        .env("GIT_AUTHOR_NAME", "Ann Example")
        .env("GIT_AUTHOR_EMAIL", "ann@example.invalid")
        .env("GIT_COMMITTER_NAME", "Ann Example")
        .env("GIT_COMMITTER_EMAIL", "ann@example.invalid")
        .env("GIT_AUTHOR_DATE", &date)
        .env("GIT_COMMITTER_DATE", &date)
        .output()
        .expect("run git");
    assert!(output.status.success(), "git {args:?} failed: {}", String::from_utf8_lossy(&output.stderr));
}

fn strings(value: &Value) -> Vec<&str> {
    value.as_array().map(|items| items.iter().filter_map(Value::as_str).collect()).unwrap_or_default()
}

/// `buildRepositories` of the recorder.
fn build_repositories(root: &Path, repos: &Value) {
    let Some(repos) = repos.as_array() else { return };
    let parent = root.parent().expect("temp parent");
    let config = parent.join("empty.gitconfig");
    let ignore = parent.join("empty.gitignore");
    std::fs::write(&config, "").unwrap();
    std::fs::write(&ignore, "").unwrap();
    let ignore = ignore.to_string_lossy().into_owned();
    for repo in repos {
        let folder = root.join(repo["repo"].as_str().expect("repo"));
        std::fs::create_dir_all(&folder).unwrap();
        git_setup(&folder, &["init", "-q"], &config, 0);
        for (key, value) in LOCAL_SETTINGS.into_iter().chain([("core.excludesFile", ignore.as_str())]) {
            git_setup(&folder, &["config", key, value], &config, 0);
        }
        let mut commits = 0;
        for step in repo["steps"].as_array().expect("steps") {
            for (path, content) in step.get("write").and_then(Value::as_object).into_iter().flatten() {
                let full = folder.join(path);
                std::fs::create_dir_all(full.parent().unwrap()).unwrap();
                std::fs::write(&full, content.as_str().expect("text")).unwrap();
            }
            for path in strings(&step["delete"]) {
                let _ = std::fs::remove_file(folder.join(path));
            }
            let add = strings(&step["add"]);
            if !add.is_empty() {
                git_setup(&folder, &[&["add", "--"][..], &add].concat(), &config, commits);
            }
            if let [from, to] = strings(&step["rename"])[..] {
                std::fs::create_dir_all(folder.join(to).parent().unwrap()).unwrap();
                git_setup(&folder, &["mv", from, to], &config, commits);
            }
            if let Some(message) = step.get("commit").and_then(Value::as_str) {
                commits += 1;
                git_setup(&folder, &["add", "-A"], &config, commits);
                git_setup(&folder, &["commit", "-q", "-m", message], &config, commits);
            }
            for (field, command) in [("tag", &["tag"][..]), ("branch", &["branch"][..]), ("checkout", &["checkout", "-q"][..])] {
                if let Some(name) = step.get(field).and_then(Value::as_str) {
                    git_setup(&folder, &[command, &[name]].concat(), &config, commits);
                }
            }
        }
    }
}

#[cfg_attr(windows, ignore = "the recording has POSIX paths")]
#[tokio::test]
async fn recorded_workspace_fixtures_replay() {
    let mut paths: Vec<PathBuf> = std::fs::read_dir(fixtures_dir())
        .unwrap()
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| p.file_name().is_some_and(|n| n.to_string_lossy().starts_with("ws-")))
        .collect();
    paths.sort();
    assert!(paths.len() >= 40, "expected the recorded workspace fixtures, found {}", paths.len());
    let mut problems = Vec::new();
    for path in &paths {
        let raw: Value = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(dir.path()).unwrap().join("project");
        std::fs::create_dir(&root).unwrap();
        build(&raw["setup"], &root);
        build_repositories(&root, &raw["setup"]["git"]);
        let root_text = root.to_string_lossy().into_owned();
        let escaped = serde_json::to_string(&root_text).unwrap();
        let escaped = &escaped[1..escaped.len() - 1];
        let mut value: Value = serde_json::from_str(&serde_json::to_string(&raw).unwrap().replace("${ROOT}", escaped)).unwrap();
        value.as_object_mut().unwrap().remove("setup");
        value["params"]["folders"] = serde_json::json!([root_text]);
        let fixture: Fixture = serde_json::from_value(value).unwrap();
        let workspace = Workspace::new(WorkspaceConfig::default());
        let mut registry = Registry::with_builtin();
        register(&mut registry, workspace.clone());
        problems.extend(replay_through_server(registry, &[fixture]).await);
        workspace.close().await;
    }
    assert!(problems.is_empty(), "{problems:#?}");
}
