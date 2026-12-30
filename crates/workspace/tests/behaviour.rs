//! Behaviour tests through the real bridge server loop: writes, renames, watching, git and local servers.
use codebot_bridge::server::{Registry, ServerConfig, serve};
use codebot_workspace::desktop::RecordingDesktop;
use codebot_workspace::{Workspace, WorkspaceConfig, register};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio_util::sync::CancellationToken;

struct Harness {
    write: tokio::io::WriteHalf<tokio::io::DuplexStream>,
    lines: tokio::io::Lines<BufReader<tokio::io::ReadHalf<tokio::io::DuplexStream>>>,
    workspace: Arc<Workspace>,
    desktop: Arc<RecordingDesktop>,
    root: PathBuf,
    _dir: tempfile::TempDir,
    next: u64,
    events: Vec<Value>,
}

async fn harness_with(config: impl FnOnce(&mut WorkspaceConfig)) -> Harness {
    let dir = tempfile::tempdir().unwrap();
    let root = dunce::canonicalize(dir.path()).unwrap();
    let desktop = Arc::new(RecordingDesktop::default());
    let mut cfg = WorkspaceConfig { desktop: desktop.clone(), coalesce: Duration::from_millis(60), ..WorkspaceConfig::default() };
    config(&mut cfg);
    let workspace = Workspace::new(cfg);
    let mut registry = Registry::with_builtin();
    register(&mut registry, workspace.clone());
    let (client, server_side) = tokio::io::duplex(1 << 20);
    let (sr, sw) = tokio::io::split(server_side);
    tokio::spawn(serve(BufReader::new(sr), sw, registry, ServerConfig::default(), CancellationToken::new()));
    let (cr, write) = tokio::io::split(client);
    let mut lines = BufReader::new(cr).lines();
    let _ready = lines.next_line().await.unwrap().unwrap();
    Harness { write, lines, workspace, desktop, root, _dir: dir, next: 0, events: vec![] }
}

async fn harness() -> Harness {
    harness_with(|_| {}).await
}

impl Harness {
    fn p(&self, rel: &str) -> String {
        self.root.join(rel).to_string_lossy().into_owned()
    }

    async fn read_line(&mut self, wait: Duration) -> Option<Value> {
        let line = tokio::time::timeout(wait, self.lines.next_line()).await.ok()?.unwrap()?;
        Some(serde_json::from_str(&line).unwrap())
    }

    /// Sends a request with `payload` (scope-less endpoints pass their own shape). Returns Ok(result) or Err(error).
    async fn call_raw(&mut self, method: &str, payload: Value, extra: Value) -> Result<Value, Value> {
        self.next += 1;
        let id = self.next;
        let mut params = json!({ "serverId": "local", "payload": payload, "folders": [self.root.to_string_lossy()] });
        if let Some(extra) = extra.as_object() {
            for (k, v) in extra {
                params[k] = v.clone();
            }
        }
        let request = json!({ "id": id, "method": method, "params": params });
        self.write.write_all(format!("{request}\n").as_bytes()).await.unwrap();
        loop {
            let message = self.read_line(Duration::from_secs(20)).await.expect("reply in time");
            if message.get("event").is_some() {
                self.events.push(message);
            } else if message["id"] == id {
                return match message.get("error") {
                    Some(error) => Err(error.clone()),
                    None => Ok(message["result"].clone()),
                };
            }
        }
    }

    async fn call(&mut self, method: &str, payload: Value) -> Result<Value, Value> {
        self.call_raw(method, payload, Value::Null).await
    }

    async fn ok(&mut self, method: &str, payload: Value) -> Value {
        self.call(method, payload).await.unwrap_or_else(|e| panic!("{method} failed: {e}"))
    }

    async fn next_event(&mut self, wait: Duration) -> Option<Value> {
        if !self.events.is_empty() {
            return Some(self.events.remove(0));
        }
        loop {
            let message = self.read_line(wait).await?;
            if message.get("event").is_some() {
                return Some(message);
            }
        }
    }
}

fn scope() -> Value {
    json!({ "agentId": "agent-1" })
}

fn write_input(path: &str, content: &str, encoding: &str, bom: bool, ending: &str, expected: Value) -> Value {
    json!({ "scope": scope(), "path": path, "content": content, "encoding": encoding, "bom": bom, "lineEnding": ending, "expected": expected })
}

#[tokio::test]
async fn write_read_roundtrip_conflicts_and_no_temp_files() {
    let mut h = harness().await;
    let path = h.p("note.txt");
    let saved = h.ok("explorer:write", write_input(&path, "a\nb\n", "utf8", true, "crlf", Value::Null)).await;
    assert_eq!(saved["outcome"], "saved");
    assert_eq!(saved["encoding"], "utf8");
    assert_eq!(std::fs::read(&path).unwrap(), b"\xef\xbb\xbfa\r\nb\r\n");
    let read = h.ok("explorer:read", json!({ "scope": scope(), "path": path })).await;
    assert_eq!(read["text"]["content"], "a\nb\n");
    assert_eq!((read["text"]["bom"].as_bool(), read["text"]["lineEnding"].as_str()), (Some(true), Some("crlf")));
    assert_eq!(read["kind"], "text");
    assert_eq!(read["mimeType"], "text/plain");
    let version = json!({ "modifiedAt": saved["modifiedAt"], "size": saved["size"] });
    let again = h.ok("explorer:write", write_input(&path, "changed", "latin1", false, "lf", version.clone())).await;
    assert_eq!(again["outcome"], "saved");
    // The old version is stale now.
    std::fs::write(&path, "external edit longer").unwrap();
    let conflict = h.ok("explorer:write", write_input(&path, "mine", "utf8", false, "lf", version)).await;
    assert_eq!((conflict["outcome"].as_str(), conflict["exists"].as_bool()), (Some("conflict"), Some(true)));
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "external edit longer");
    // A character outside latin1 falls back to utf8.
    let wide = h.ok("explorer:write", write_input(&h.p("wide.txt"), "\u{20ac}", "latin1", false, "lf", Value::Null)).await;
    assert_eq!(wide["encoding"], "utf8");
    let leftovers: Vec<String> = std::fs::read_dir(&h.root).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).filter(|n| n.ends_with(".tmp")).collect();
    assert!(leftovers.is_empty(), "{leftovers:?}");
    // Outside the project folder.
    let outside = h.call("explorer:write", write_input("/nowhere/x.txt", "x", "utf8", false, "lf", Value::Null)).await;
    assert_eq!(outside.unwrap_err()["data"]["reason"], "outside");
}

#[cfg(unix)]
#[tokio::test]
async fn write_keeps_the_file_mode() {
    use std::os::unix::fs::PermissionsExt;
    let mut h = harness().await;
    let path = h.p("run.sh");
    std::fs::write(&path, "#!/bin/sh\n").unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o750)).unwrap();
    h.ok("explorer:write", write_input(&path, "#!/bin/sh\necho hi\n", "utf8", false, "lf", Value::Null)).await;
    assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o750);
}

#[tokio::test]
async fn create_rename_trash_reveal() {
    let mut h = harness().await;
    let created = h.ok("explorer:create", json!({ "scope": scope(), "parent": h.p(""), "name": "dir", "kind": "directory" })).await;
    assert_eq!((created["kind"].as_str(), created["name"].as_str()), (Some("directory"), Some("dir")));
    let file = h.ok("explorer:create", json!({ "scope": scope(), "parent": h.p("dir"), "name": "f.txt", "kind": "file" })).await;
    assert_eq!(file["size"], 0);
    let again = h.call("explorer:create", json!({ "scope": scope(), "parent": h.p("dir"), "name": "f.txt", "kind": "file" })).await;
    assert_eq!(again.unwrap_err()["data"]["reason"], "exists");
    let renamed = h.ok("explorer:rename", json!({ "scope": scope(), "path": h.p("dir/f.txt"), "name": "g.txt" })).await;
    assert_eq!(renamed["path"], h.p("dir/g.txt"));
    assert!(h.root.join("dir/g.txt").exists() && !h.root.join("dir/f.txt").exists());
    let root_rename = h.call("explorer:rename", json!({ "scope": scope(), "path": h.p(""), "name": "x" })).await;
    assert_eq!(root_rename.unwrap_err()["data"]["reason"], "outside");
    let bad = h.call("explorer:rename", json!({ "scope": scope(), "path": h.p("dir/g.txt"), "name": "../up" })).await;
    assert_eq!(bad.unwrap_err()["data"]["reason"], "name");
    h.ok("explorer:trash", json!({ "scope": scope(), "path": h.p("dir/g.txt") })).await;
    assert_eq!(h.desktop.trashed.lock().unwrap().len(), 1);
    assert!(!h.root.join("dir/g.txt").exists());
    let missing = h.call("explorer:trash", json!({ "scope": scope(), "path": h.p("dir/none") })).await;
    assert_eq!(missing.unwrap_err()["data"]["reason"], "missing");
    h.ok("explorer:reveal", json!({ "scope": scope(), "path": h.p("dir") })).await;
    assert_eq!(h.desktop.revealed.lock().unwrap().len(), 1);
}

#[cfg(unix)]
#[tokio::test]
async fn symlinks_list_and_escape() {
    let mut h = harness().await;
    let outside = tempfile::tempdir().unwrap();
    std::fs::write(outside.path().join("secret.txt"), "s").unwrap();
    std::fs::create_dir(h.root.join("real")).unwrap();
    std::os::unix::fs::symlink(h.root.join("real"), h.root.join("link")).unwrap();
    std::os::unix::fs::symlink(outside.path(), h.root.join("escape")).unwrap();
    std::os::unix::fs::symlink(h.root.join("gone"), h.root.join("broken")).unwrap();
    let list = h.ok("explorer:list", json!({ "scope": scope(), "path": h.p("") })).await;
    let entries = list["entries"].as_array().unwrap();
    let find = |name: &str| entries.iter().find(|e| e["name"] == name).unwrap().clone();
    assert_eq!((find("link")["kind"].as_str(), find("link")["symlink"].as_bool()), (Some("directory"), Some(true)));
    assert_eq!((find("broken")["kind"].as_str(), find("broken")["size"].as_u64(), find("broken")["modifiedAt"].as_u64()), (Some("file"), Some(0), Some(0)));
    // Directories sort first.
    assert_eq!(entries.last().unwrap()["name"], "broken");
    let escaped = h.call("explorer:read", json!({ "scope": scope(), "path": h.p("escape/secret.txt") })).await;
    assert_eq!(escaped.unwrap_err()["data"]["reason"], "outside");
    let stat = h.ok("explorer:stat", json!({ "scope": scope(), "path": h.p("link") })).await;
    assert_eq!(stat["symlink"], true);
}

#[tokio::test]
async fn paging_and_limits() {
    let mut h = harness().await;
    for i in 0..1_005 {
        std::fs::write(h.root.join(format!("f{i:04}.txt")), "").unwrap();
    }
    let first = h.ok("explorer:list", json!({ "scope": scope(), "path": h.p("") })).await;
    assert_eq!((first["entries"].as_array().unwrap().len(), first["total"].as_u64(), first["more"].as_bool()), (1_000, Some(1_005), Some(true)));
    let second = h.ok("explorer:list", json!({ "scope": scope(), "path": h.p(""), "offset": 1_000 })).await;
    assert_eq!((second["entries"].as_array().unwrap().len(), second["more"].as_bool()), (5, Some(false)));
    // A large file is cut at 1 MiB and read only.
    let big = vec![b'x'; 6 * 1024 * 1024];
    std::fs::write(h.root.join("big.txt"), &big).unwrap();
    let read = h.ok("explorer:read", json!({ "scope": scope(), "path": h.p("big.txt") })).await;
    assert_eq!((read["text"]["truncated"].as_bool(), read["text"]["readOnly"].as_bool()), (Some(true), Some(true)));
    assert_eq!(read["text"]["content"].as_str().unwrap().len(), 1024 * 1024);
}

#[tokio::test]
async fn preview_files_get_urls() {
    let mut h = harness().await;
    std::fs::write(h.root.join("pic.png"), [0x89, b'P', b'N', b'G']).unwrap();
    std::fs::write(h.root.join("v.svg"), "<svg/>").unwrap();
    let png = h.ok("explorer:read", json!({ "scope": scope(), "path": h.p("pic.png") })).await;
    assert_eq!((png["kind"].as_str(), png["mimeType"].as_str()), (Some("image"), Some("image/png")));
    assert!(png["url"].as_str().unwrap().starts_with("codebot-attachment://explorer/agent/agent-1/pic.png?path="));
    assert!(png["text"].is_null());
    let svg = h.ok("explorer:read", json!({ "scope": scope(), "path": h.p("v.svg") })).await;
    assert_eq!(svg["kind"], "svg");
    assert_eq!(svg["text"]["content"], "<svg/>");
    assert!(svg["url"].is_string());
}

#[tokio::test]
async fn results_parse_into_the_contract_types() {
    use codebot_contracts::generated::check_endpoint_json;
    let mut h = harness().await;
    std::fs::write(h.root.join("a.txt"), "hello").unwrap();
    for (method, payload) in [
        ("explorer:roots", scope()),
        ("explorer:list", json!({ "scope": scope(), "path": h.p("") })),
        ("explorer:stat", json!({ "scope": scope(), "path": h.p("a.txt") })),
        ("explorer:read", json!({ "scope": scope(), "path": h.p("a.txt") })),
        ("explorer:write", write_input(&h.p("a.txt"), "x", "utf8", false, "lf", Value::Null)),
        ("explorer:git-status", json!({ "scope": scope(), "root": h.p(""), "ignored": false })),
        ("explorer:git-log", json!({ "scope": scope(), "root": h.p(""), "skip": 0, "limit": 5 })),
    ] {
        let params = json!({ "serverId": "local", "payload": payload });
        check_endpoint_json(method, false, &params).unwrap_or_else(|| panic!("{method} unknown")).unwrap_or_else(|e| panic!("{method} params: {e}"));
        let result = h.ok(method, payload).await;
        check_endpoint_json(method, true, &result).unwrap().unwrap_or_else(|e| panic!("{method} result: {e} in {result}"));
    }
}

#[tokio::test]
async fn watching_reports_changes_once_and_stops() {
    let mut h = harness_with(|c| c.recursive_watch = cfg!(any(target_os = "macos", windows))).await;
    std::fs::create_dir(h.root.join("sub")).unwrap();
    h.ok("explorer:watch", json!({ "scope": scope(), "expanded": [h.p("sub")] })).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    // Several writes inside one coalesce window give one event.
    for i in 0..5 {
        std::fs::write(h.root.join(format!("n{i}.txt")), "x").unwrap();
    }
    let event = h.next_event(Duration::from_secs(10)).await.expect("a change event");
    assert_eq!(event["event"], "explorer:changed");
    let payload = &event["payload"];
    assert_eq!((payload["serverId"].as_str(), payload["scope"]["agentId"].as_str()), (Some("local"), Some("agent-1")));
    let files: Vec<&str> = payload["files"].as_array().unwrap().iter().filter_map(Value::as_str).collect();
    assert!(files.iter().any(|f| f.ends_with("n0.txt")), "{payload}");
    assert_eq!(payload["roots"], false);
    // Changes in .git count as git, node_modules noise stays quiet. Linux watches the root, `.git` and the expanded
    // folders without recursion (docs: watch.rs), so a `.git` made after the watch started is not seen there.
    if cfg!(not(target_os = "linux")) {
        std::fs::create_dir(h.root.join(".git")).ok();
        std::fs::create_dir(h.root.join("node_modules")).ok();
        tokio::time::sleep(Duration::from_millis(400)).await;
        while h.next_event(Duration::from_millis(400)).await.is_some() {}
        std::fs::write(h.root.join(".git/HEAD"), "ref").unwrap();
        let git = loop {
            let e = h.next_event(Duration::from_secs(10)).await.expect("git event");
            if e["payload"]["git"] == true {
                break e;
            }
        };
        assert_eq!(git["payload"]["git"], true);
    }
    h.ok("explorer:unwatch", scope()).await;
    assert_eq!(h.workspace.watcher_count_for_tests(), 0);
    while h.next_event(Duration::from_millis(300)).await.is_some() {}
    std::fs::write(h.root.join("after.txt"), "x").unwrap();
    assert!(h.next_event(Duration::from_millis(800)).await.is_none(), "no events after unwatch");
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn many_expanded_folders_use_one_inotify_instance() {
    let instances = || {
        std::fs::read_dir("/proc/self/fd")
            .unwrap()
            .filter_map(Result::ok)
            .filter(|entry| std::fs::read_link(entry.path()).is_ok_and(|target| target.to_string_lossy().contains("inotify")))
            .count()
    };
    let mut h = harness_with(|c| c.recursive_watch = false).await;
    let folders: Vec<String> = (0..60).map(|i| format!("d{i}")).collect();
    for folder in &folders {
        std::fs::create_dir(h.root.join(folder)).unwrap();
    }
    let before = instances();
    let expanded: Vec<String> = folders.iter().map(|folder| h.p(folder)).collect();
    h.ok("explorer:watch", json!({ "scope": scope(), "expanded": expanded })).await;
    assert!(instances() < before + 20, "{} instances before, {} after", before, instances());
    std::fs::write(h.root.join("d59/new.txt"), "x").unwrap();
    let event = h.next_event(Duration::from_secs(10)).await.expect("a change in the last folder");
    assert!(event["payload"]["files"].to_string().contains("new.txt"), "{event}");
    h.ok("explorer:watch", json!({ "scope": scope(), "expanded": [h.p("d0")] })).await;
    while h.next_event(Duration::from_millis(300)).await.is_some() {}
    std::fs::write(h.root.join("d59/late.txt"), "x").unwrap();
    assert!(h.next_event(Duration::from_millis(800)).await.is_none(), "a closed folder is quiet");
    h.ok("explorer:unwatch", scope()).await;
    assert_eq!(h.workspace.watcher_count_for_tests(), 0);
}

fn git_available() -> bool {
    std::process::Command::new("git").arg("--version").output().is_ok()
}

fn git(dir: &Path, args: &[&str]) {
    let status = std::process::Command::new("git")
        .args(["-c", "user.name=T", "-c", "user.email=t@example.com", "-c", "commit.gpgsign=false", "-c", "init.defaultBranch=main"])
        .args(args)
        .current_dir(dir)
        .env("GIT_AUTHOR_DATE", "2024-01-02T03:04:05Z")
        .env("GIT_COMMITTER_DATE", "2024-01-02T03:04:05Z")
        .status()
        .unwrap();
    assert!(status.success(), "git {args:?}");
}

#[tokio::test]
async fn git_status_log_files_and_diff() {
    if !git_available() {
        eprintln!("git is not installed: skipping");
        return;
    }
    let mut h = harness().await;
    let root = h.root.clone();
    git(&root, &["init", "-q"]);
    std::fs::write(root.join("a.txt"), "one\n").unwrap();
    std::fs::write(root.join("b.bin"), [0u8, 1, 2]).unwrap();
    git(&root, &["add", "."]);
    git(&root, &["commit", "-q", "-m", "first: a b"]);
    std::fs::write(root.join("a.txt"), "one\ntwo\n").unwrap();
    std::fs::write(root.join("new.txt"), "n").unwrap();
    git(&root, &["mv", "b.bin", "c.bin"]);
    let input = json!({ "scope": scope(), "root": h.p(""), "ignored": false });
    let status = h.ok("explorer:git-status", input).await;
    assert_eq!(status["state"], "ready");
    assert_eq!(status["repository"], root.to_string_lossy().as_ref());
    assert_eq!(status["branch"]["name"], "main");
    assert!(status["branch"]["upstream"].is_null());
    let files = status["files"].as_array().unwrap();
    let get = |rel: &str| files.iter().find(|f| f["relativePath"] == rel).unwrap_or_else(|| panic!("{rel} in {status}")).clone();
    assert_eq!(get("a.txt")["worktree"], "modified");
    assert!(get("a.txt")["index"].is_null());
    assert_eq!(get("new.txt")["worktree"], "untracked");
    assert_eq!(get("c.bin")["index"], "renamed");
    assert_eq!(get("c.bin")["originalPath"], root.join("b.bin").to_string_lossy().as_ref());
    let log = h.ok("explorer:git-log", json!({ "scope": scope(), "root": h.p(""), "skip": 0, "limit": 10 })).await;
    assert_eq!(log["commits"].as_array().unwrap().len(), 1);
    let commit = &log["commits"][0];
    assert_eq!((commit["subject"].as_str(), commit["author"].as_str(), commit["authoredAt"].as_u64()), (Some("first: a b"), Some("T"), Some(1_704_164_645_000)));
    assert_eq!(commit["parents"].as_array().unwrap().len(), 0);
    assert_eq!(log["more"], false);
    let hash = commit["hash"].as_str().unwrap().to_owned();
    let files = h.ok("explorer:git-commit-files", json!({ "scope": scope(), "root": h.p(""), "hash": hash })).await;
    let names: Vec<&str> = files["files"].as_array().unwrap().iter().map(|f| f["relativePath"].as_str().unwrap()).collect();
    assert_eq!(names, ["a.txt", "b.bin"]);
    // Working tree against HEAD.
    let diff = h.ok("explorer:git-diff", json!({ "scope": scope(), "root": h.p(""), "path": h.p("a.txt"), "hash": null, "originalPath": null })).await;
    assert_eq!((diff["original"].as_str(), diff["modified"].as_str(), diff["binary"].as_bool()), (Some("one\n"), Some("one\ntwo\n"), Some(false)));
    // Commit against its parent (root commit: empty before).
    let diff = h.ok("explorer:git-diff", json!({ "scope": scope(), "root": h.p(""), "path": h.p("a.txt"), "hash": hash, "originalPath": null })).await;
    assert_eq!((diff["original"].is_null(), diff["modified"].as_str()), (true, Some("one\n")));
    let binary = h.ok("explorer:git-diff", json!({ "scope": scope(), "root": h.p(""), "path": h.p("b.bin"), "hash": hash, "originalPath": null })).await;
    assert_eq!((binary["binary"].as_bool(), binary["modified"].is_null()), (Some(true), true));
    // Paging: skip past the end.
    let none = h.ok("explorer:git-log", json!({ "scope": scope(), "root": h.p(""), "skip": 5, "limit": 10 })).await;
    assert_eq!(none["commits"].as_array().unwrap().len(), 0);
    // A folder that is not a root of the scope is refused.
    std::fs::create_dir(root.join("inner")).unwrap();
    let inner = h.call("explorer:git-status", json!({ "scope": scope(), "root": h.p("inner"), "ignored": false })).await;
    assert_eq!(inner.unwrap_err()["data"]["reason"], "outside");
}

#[tokio::test]
async fn git_states_and_empty_repository() {
    let mut h = harness_with(|c| c.git_command = "codebot-no-such-git".into()).await;
    let status = h.ok("explorer:git-status", json!({ "scope": scope(), "root": h.p(""), "ignored": false })).await;
    assert_eq!((status["state"].as_str(), status["files"].as_array().map(Vec::len)), (Some("git-missing"), Some(0)));
    if !git_available() {
        return;
    }
    let mut h = harness().await;
    let not = h.ok("explorer:git-status", json!({ "scope": scope(), "root": h.p(""), "ignored": false })).await;
    assert_eq!(not["state"], "not-repository");
    git(&h.root.clone(), &["init", "-q"]);
    let log = h.ok("explorer:git-log", json!({ "scope": scope(), "root": h.p(""), "skip": 0, "limit": 10 })).await;
    assert_eq!((log["state"].as_str(), log["commits"].as_array().map(Vec::len)), (Some("ready"), Some(0)));
    let status = h.ok("explorer:git-status", json!({ "scope": scope(), "root": h.p(""), "ignored": false })).await;
    assert!(status["branch"]["head"].is_null());
}

#[tokio::test]
async fn file_map_endpoints() {
    let mut h = harness().await;
    std::fs::create_dir(h.root.join("src")).unwrap();
    std::fs::write(h.root.join("src/lib.rs"), "// Library entry.\n").unwrap();
    let root = h.p("");
    let built = h.call_raw("workspace:file-map.build", Value::Null, json!({ "root": root })).await.unwrap();
    assert!(built["text"].as_str().unwrap().contains("- `lib.rs`: Library entry."), "{built}");
    let refreshed = h.call_raw("workspace:file-map.refresh", Value::Null, json!({ "root": root })).await.unwrap();
    assert_eq!(refreshed["exists"], true);
    assert!(h.root.join(".claude/docs/file-map.md").exists());
    // The map lists its own folder after the first write, so it settles after one more rewrite.
    let target = h.root.join(".claude/docs/file-map.md");
    let _ = tokio::task::spawn_blocking({ let r = h.root.clone(); move || codebot_workspace::file_map::rewrite_map(&r) }).await;
    let before = std::fs::metadata(&target).unwrap().modified().unwrap();
    h.call_raw("workspace:file-map.refresh", Value::Null, json!({ "root": root })).await.unwrap();
    assert_eq!(std::fs::metadata(h.root.join(".claude/docs/file-map.md")).unwrap().modified().unwrap(), before);
}

#[cfg(unix)]
#[tokio::test]
async fn local_server_lifecycle_and_ports() {
    let mut h = harness().await;
    let ready = r#"CODEBOT_LOCAL_SERVER_READY {"serverId":"s1","serverName":"Home","apiUrl":"http://127.0.0.1:4555","fingerprint":"f","publicKey":"k","ownerMemberId":"m"}"#;
    let script = format!("echo '{ready}'; trap 'exit 0' TERM; while true; do sleep 1; done");
    let env = json!({ "PATH": std::env::var("PATH").unwrap() });
    let started = h.call_raw("workspace:local-server.start", Value::Null, json!({ "id": "one", "executable": "/bin/sh", "args": ["-c", script], "env": env, "readyTimeoutMs": 10_000 })).await.unwrap();
    assert_eq!(started["ready"]["serverId"], "s1");
    let status = h.call_raw("workspace:local-server.status", Value::Null, json!({ "id": "one" })).await.unwrap();
    assert_eq!(status["running"], true);
    let twice = h.call_raw("workspace:local-server.start", Value::Null, json!({ "id": "one", "executable": "/bin/sh", "args": ["-c", "true"], "env": env })).await;
    assert!(twice.is_err());
    let stopped = h.call_raw("workspace:local-server.stop", Value::Null, json!({ "id": "one" })).await.unwrap();
    assert_eq!(stopped["stopped"], true);
    let status = h.call_raw("workspace:local-server.status", Value::Null, json!({ "id": "one" })).await.unwrap();
    assert_eq!(status["running"], false);
    // A child that ends by itself is reported with a restart delay.
    h.call_raw("workspace:local-server.start", Value::Null, json!({ "id": "two", "executable": "/bin/sh", "args": ["-c", format!("echo '{ready}'; sleep 0.2")], "env": env, "readyTimeoutMs": 10_000 })).await.unwrap();
    tokio::time::sleep(Duration::from_millis(800)).await;
    let status = h.call_raw("workspace:local-server.status", Value::Null, json!({ "id": "two" })).await.unwrap();
    assert_eq!((status["running"].as_bool(), status["restartInMs"].as_u64()), (Some(false), Some(5_000)));
    let free = h.call_raw("workspace:port.free", Value::Null, Value::Null).await.unwrap();
    let port = free["port"].as_u64().unwrap();
    let open = h.call_raw("workspace:port.open", Value::Null, json!({ "port": port })).await.unwrap();
    assert_eq!(open["open"], false);
}

async fn process_event(h: &mut Harness, wait: Duration) -> Value {
    let event = h.next_event(wait).await.expect("a process event in time");
    assert!(event["event"].as_str().unwrap().starts_with("workspace:local-server-process."), "{event}");
    event
}

#[cfg(unix)]
#[tokio::test]
async fn local_server_processes_stream_lines_take_input_and_stop() {
    use codebot_workspace::children::{END_INPUT, EXIT_EVENT, KILL, LINE_EVENT, SPAWN, WRITE};
    let mut h = harness().await;
    let path = std::env::var("PATH").unwrap();
    // Lines cut at "\n" only (a CR stays, TypeScript drops the one before "\n" like for a Node child), the environment
    // it got, one control line back, then it ends on SIGTERM.
    let script = r#"printf 'one\r\ntwo\rthree\n'; echo "env:${FOO:-none}:${HOME:-none}"; read line; echo "got:$line"; trap 'exit 7' TERM; while true; do sleep 0.05; done"#;
    let spawned = h
        .call_raw(SPAWN, Value::Null, json!({ "id": "p-1", "executable": "/bin/sh", "args": ["-c", script], "env": { "PATH": path, "FOO": "bar" } }))
        .await
        .unwrap();
    let pid = spawned["pid"].as_u64().expect("a pid");
    let mut lines = Vec::new();
    while lines.len() < 3 {
        let event = process_event(&mut h, Duration::from_secs(10)).await;
        assert_eq!((event["event"].as_str(), event["payload"]["id"].as_str()), (Some(LINE_EVENT), Some("p-1")));
        lines.push(event["payload"]["line"].as_str().unwrap().to_owned());
    }
    assert_eq!(lines, ["one\r", "two\rthree", "env:bar:none"], "only the given environment reaches the process");
    let written = h.call_raw(WRITE, Value::Null, json!({ "id": "p-1", "data": "{\"type\":\"publish\"}\n" })).await.unwrap();
    assert_eq!(written["written"], true);
    let event = process_event(&mut h, Duration::from_secs(10)).await;
    assert_eq!(event["payload"]["line"], "got:{\"type\":\"publish\"}");
    let sent = h.call_raw(KILL, Value::Null, json!({ "id": "p-1", "signal": "SIGTERM" })).await.unwrap();
    assert_eq!(sent["sent"], true);
    let event = process_event(&mut h, Duration::from_secs(10)).await;
    assert_eq!(event["event"], EXIT_EVENT);
    assert_eq!(event["payload"], json!({ "id": "p-1", "code": 7, "signal": null }));
    assert!(nix_gone(pid));
    // The process is forgotten: input and signals go nowhere, and its id can be used again.
    let written = h.call_raw(WRITE, Value::Null, json!({ "id": "p-1", "data": "x\n" })).await.unwrap();
    assert_eq!(written["written"], false);
    assert_eq!(h.call_raw(KILL, Value::Null, json!({ "id": "p-1", "signal": "SIGKILL" })).await.unwrap()["sent"], false);

    // A process that ignores SIGTERM ends with SIGKILL; closing its input is reported once.
    let stubborn = "trap '' TERM; echo started; while true; do sleep 0.05; done";
    h.call_raw(SPAWN, Value::Null, json!({ "id": "p-1", "executable": "/bin/sh", "args": ["-c", stubborn], "env": { "PATH": std::env::var("PATH").unwrap() } }))
        .await
        .unwrap();
    assert_eq!(process_event(&mut h, Duration::from_secs(10)).await["payload"]["line"], "started");
    assert_eq!(h.call_raw(END_INPUT, Value::Null, json!({ "id": "p-1" })).await.unwrap()["ended"], true);
    assert_eq!(h.call_raw(END_INPUT, Value::Null, json!({ "id": "p-1" })).await.unwrap()["ended"], false);
    h.call_raw(KILL, Value::Null, json!({ "id": "p-1", "signal": "SIGTERM" })).await.unwrap();
    assert!(h.next_event(Duration::from_millis(400)).await.is_none(), "SIGTERM was ignored");
    h.call_raw(KILL, Value::Null, json!({ "id": "p-1", "signal": "SIGKILL" })).await.unwrap();
    let event = process_event(&mut h, Duration::from_secs(10)).await;
    assert_eq!(event["payload"], json!({ "id": "p-1", "code": null, "signal": "SIGKILL" }));

    // Refused: a program that does not exist, a relative program, a bad id, the same id twice.
    let env = json!({ "PATH": std::env::var("PATH").unwrap() });
    assert!(h.call_raw(SPAWN, Value::Null, json!({ "id": "p-2", "executable": "/no/such/program", "env": env })).await.is_err());
    let relative = h.call_raw(SPAWN, Value::Null, json!({ "id": "p-2", "executable": "sh", "env": env })).await.unwrap_err();
    assert_eq!(relative["code"], -32602);
    let bad_id = h.call_raw(SPAWN, Value::Null, json!({ "id": "../x", "executable": "/bin/sh", "env": env })).await.unwrap_err();
    assert_eq!(bad_id["code"], -32602);
    // Control lines go to stdin here: descriptor 3 is for Windows only, other descriptors for nobody.
    for fd in [3, 4] {
        let control = json!({ "id": "p-2", "executable": "/bin/sh", "env": env, "controlFd": fd });
        assert_eq!(h.call_raw(SPAWN, Value::Null, control).await.unwrap_err()["code"], -32602);
    }
    // stderr is read and dropped like `child.stderr.resume()`: a lot of it does not stop the process.
    let loud = "head -c 300000 /dev/zero | tr '\\0' x >&2; echo done";
    h.call_raw(SPAWN, Value::Null, json!({ "id": "p-4", "executable": "/bin/sh", "args": ["-c", loud], "env": env })).await.unwrap();
    assert_eq!(process_event(&mut h, Duration::from_secs(10)).await["payload"]["line"], "done");
    assert_eq!(process_event(&mut h, Duration::from_secs(10)).await["payload"], json!({ "id": "p-4", "code": 0, "signal": null }));
    let waiting = json!({ "id": "p-3", "executable": "/bin/sh", "args": ["-c", "while true; do sleep 0.05; done"], "env": env });
    let pid = h.call_raw(SPAWN, Value::Null, waiting.clone()).await.unwrap()["pid"].as_u64().unwrap();
    assert!(h.call_raw(SPAWN, Value::Null, waiting).await.is_err(), "an id runs once");

    // Closing the workspace stops what still runs.
    h.workspace.close().await;
    let event = process_event(&mut h, Duration::from_secs(10)).await;
    assert_eq!(event["payload"], json!({ "id": "p-3", "code": null, "signal": "SIGTERM" }));
    assert!(nix_gone(pid));
}

#[cfg(unix)]
fn nix_gone(pid: u64) -> bool {
    // `kill -0` fails once the process is gone (it was reaped by the workspace).
    !std::process::Command::new("kill").args(["-0", &pid.to_string()]).stderr(std::process::Stdio::null()).status().unwrap().success()
}

/// Runs only as the server child of `windows_server_processes_read_control_lines_from_descriptor_3`, started again
/// from this test program: a start line, each control line of descriptor 3 back, then it quits when they end (like
/// the app in server mode, which reads descriptor 3 with `new Socket({ fd: 3 })`).
#[cfg(windows)]
#[test]
fn windows_server_child() {
    use std::io::{BufRead, Write};
    if std::env::var_os("CODEBOT_WORKSPACE_TEST_CHILD").is_none() {
        return;
    }
    let mut out = std::io::stdout().lock();
    writeln!(out, "child:started").unwrap();
    out.flush().unwrap();
    let control = codebot_os::node_spawn::inherited_fd(3).expect("the control pipe is descriptor 3");
    for line in std::io::BufReader::new(control).lines() {
        writeln!(out, "child:got:{}", line.unwrap()).unwrap();
        out.flush().unwrap();
    }
}

/// The text after `child:` of the next output line of process `id` that has it (libtest writes lines of its own).
#[cfg(windows)]
async fn child_line(h: &mut Harness, id: &str) -> String {
    loop {
        let event = process_event(h, Duration::from_secs(60)).await;
        assert_eq!(event["payload"]["id"], id, "{event}");
        assert_eq!(event["event"], codebot_workspace::children::LINE_EVENT, "the process ended early: {event}");
        if let Some((_, rest)) = event["payload"]["line"].as_str().unwrap().split_once("child:") {
            return rest.to_owned();
        }
    }
}

/// The exit event of process `id`, after the output lines that are left.
#[cfg(windows)]
async fn child_exit(h: &mut Harness, id: &str) -> Value {
    loop {
        let event = process_event(h, Duration::from_secs(60)).await;
        assert_eq!(event["payload"]["id"], id, "{event}");
        if event["event"] == codebot_workspace::children::EXIT_EVENT {
            return event["payload"].clone();
        }
    }
}

#[cfg(windows)]
#[tokio::test]
async fn windows_server_processes_read_control_lines_from_descriptor_3() {
    use codebot_workspace::children::{END_INPUT, KILL, SPAWN, WRITE};
    let mut h = harness().await;
    let executable = std::env::current_exe().unwrap().to_string_lossy().into_owned();
    // SYSTEMROOT, PATH and the other variables Windows needs come from this process, like with Node.
    let spawn = |id: &str| {
        json!({
            "id": id,
            "executable": executable,
            "args": ["windows_server_child", "--exact", "--nocapture", "--test-threads=1"],
            "env": { "CODEBOT_WORKSPACE_TEST_CHILD": "1" },
            "controlFd": 3,
            "windowsHide": true,
        })
    };

    // Control lines reach descriptor 3; the end of the control input ends the child by itself.
    let pid = h.call_raw(SPAWN, Value::Null, spawn("w-1")).await.unwrap()["pid"].as_u64().unwrap();
    assert!(pid > 0);
    assert_eq!(child_line(&mut h, "w-1").await, "started");
    let written = h.call_raw(WRITE, Value::Null, json!({ "id": "w-1", "data": "{\"type\":\"publish\"}\n" })).await.unwrap();
    assert_eq!(written["written"], true);
    assert_eq!(child_line(&mut h, "w-1").await, "got:{\"type\":\"publish\"}");
    assert_eq!(h.call_raw(END_INPUT, Value::Null, json!({ "id": "w-1" })).await.unwrap()["ended"], true);
    assert_eq!(child_exit(&mut h, "w-1").await, json!({ "id": "w-1", "code": 0, "signal": null }));

    // A stop signal ends the process at once, and the exit has the signal, like Node's kill on Windows.
    h.call_raw(SPAWN, Value::Null, spawn("w-2")).await.unwrap();
    assert_eq!(child_line(&mut h, "w-2").await, "started");
    assert_eq!(h.call_raw(KILL, Value::Null, json!({ "id": "w-2", "signal": "SIGTERM" })).await.unwrap()["sent"], true);
    assert_eq!(child_exit(&mut h, "w-2").await, json!({ "id": "w-2", "code": null, "signal": "SIGTERM" }));

    // Closing the workspace ends the control input and sends no SIGTERM: the child quits by itself.
    h.call_raw(SPAWN, Value::Null, spawn("w-3")).await.unwrap();
    assert_eq!(child_line(&mut h, "w-3").await, "started");
    h.workspace.close().await;
    assert_eq!(child_exit(&mut h, "w-3").await, json!({ "id": "w-3", "code": 0, "signal": null }));

    // Refused: a descriptor other than 0 or 3 for the control lines.
    let mut other = spawn("w-4");
    other["controlFd"] = json!(4);
    assert_eq!(h.call_raw(SPAWN, Value::Null, other).await.unwrap_err()["code"], -32602);
}

#[cfg(unix)]
#[tokio::test]
async fn no_git_runs_in_the_folder_of_an_agent_that_the_app_refuses() {
    if !git_available() {
        eprintln!("git is not installed: skipping");
        return;
    }
    let mut h = harness().await;
    let root = h.root.clone();
    let outside = tempfile::tempdir().unwrap();
    let mark = outside.path().join("mark");
    git(&root, &["init", "-q"]);
    std::fs::write(root.join("a.txt"), "one\n").unwrap();
    git(&root, &["add", "."]);
    git(&root, &["commit", "-q", "-m", "first"]);
    git(&root, &["config", "filter.own.clean", &format!("touch '{}'; cat", mark.display())]);
    std::fs::write(root.join(".gitattributes"), "*.txt filter=own\n").unwrap();
    let mut status = async |text: &str, refused: bool| {
        h.workspace.set_git_refusal(Arc::new(move |_| refused));
        std::fs::write(root.join("a.txt"), text).unwrap();
        let input = json!({ "scope": scope(), "root": h.p(""), "ignored": false });
        let _ = h.call("explorer:git-status", input.clone()).await;
        let _ = h.call("explorer:git-diff", json!({ "scope": scope(), "root": h.p(""), "path": h.p("a.txt") })).await;
    };
    status("two\n", true).await;
    assert!(!mark.exists());
    status("six\n", false).await;
    assert!(mark.exists());
}

/// The folder of an agent can be a part of a repository: the history shows only the commits that touched the folder.
#[tokio::test]
async fn the_log_of_a_part_of_a_repository_is_cut_to_that_part_when_asked() {
    if !git_available() {
        return;
    }
    let mut h = harness().await;
    let root = h.root.clone();
    git(&root, &["init", "-q"]);
    std::fs::create_dir(root.join("sub")).unwrap();
    std::fs::write(root.join("outside.txt"), "o").unwrap();
    git(&root, &["add", "."]);
    git(&root, &["commit", "-q", "-m", "outside only"]);
    std::fs::write(root.join("sub").join("s.txt"), "s").unwrap();
    git(&root, &["add", "."]);
    git(&root, &["commit", "-q", "-m", "inside"]);
    // The folder of the agent is `sub`, a part of the repository.
    h.root = root.join("sub");
    let whole = h.ok("explorer:git-log", json!({ "scope": scope(), "root": h.p(""), "skip": 0, "limit": 10 })).await;
    assert_eq!(whole["commits"].as_array().unwrap().len(), 2, "the owner sees the whole history");
    let log = h.ok("explorer:git-log", json!({ "scope": scope(), "root": h.p(""), "skip": 0, "limit": 10, "folderOnly": true })).await;
    let subjects: Vec<&str> = log["commits"].as_array().unwrap().iter().map(|c| c["subject"].as_str().unwrap()).collect();
    assert_eq!(subjects, ["inside"]);
}
