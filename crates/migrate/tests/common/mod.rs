//! Helpers shared by the integration tests: the recorded Electron profile, app data made the way the Electron app
//! writes it, a tree hash, and a stand-in for a running Electron app.
#![allow(dead_code)]
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use codebot_migrate::engine::{KeySource, Options, Outcome};
use codebot_migrate::fsutil::sha256_file;
use codebot_os::safe_storage::{OsCryptKeys, Platform, crypto, test_keys};
use rusqlite::Connection;
use serde_json::Value;

pub const ORIGIN: &str = "codebot-app://app";

pub fn fixture() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/electron-profile")
}

pub fn expected() -> Value {
    serde_json::from_slice(&std::fs::read(fixture().join("expected.json")).unwrap()).unwrap()
}

pub fn keys() -> OsCryptKeys {
    test_keys(Platform::Mac, "mock_password")
}

/// Real Electron `safeStorage.encryptString` output (base64) and the plain text.
pub fn electron_sealed() -> Vec<(String, String)> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../os/tests/fixtures/safe_storage/electron-macos.json");
    let fixture: Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
    fixture["encrypt"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| !e["value"].as_str().unwrap_or("").is_empty())
        .map(|e| (e["plain"].as_str().unwrap().to_owned(), e["value"].as_str().unwrap().to_owned()))
        .collect()
}

pub fn copy_tree(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for entry in std::fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let target = to.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            copy_tree(&entry.path(), &target);
        } else {
            std::fs::copy(entry.path(), target).unwrap();
        }
    }
}

/// Size and SHA-256 of every file below `root` (links: their target), outside the migration folder.
pub fn tree(root: &Path) -> BTreeMap<String, (u64, String)> {
    let mut out = BTreeMap::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(&dir).unwrap() {
            let entry = entry.unwrap();
            let path = entry.path();
            let rel = path.strip_prefix(root).unwrap().to_string_lossy().replace(std::path::MAIN_SEPARATOR, "/");
            if rel == "migration" {
                continue;
            }
            let kind = entry.file_type().unwrap();
            if kind.is_symlink() {
                out.insert(rel, (0, std::fs::read_link(&path).unwrap().to_string_lossy().into_owned()));
            } else if kind.is_dir() {
                stack.push(path);
            } else {
                out.insert(rel, sha256_file(&path).unwrap());
            }
        }
    }
    out
}

/// App data as the Electron app leaves it, next to the recorded Chromium profile.
pub fn make_app_data(root: &Path, big_db_rows: usize) {
    let keys = keys();
    let sealed = electron_sealed();
    let db = Connection::open(root.join("codebot.db")).unwrap();
    db.execute_batch(
        "PRAGMA journal_mode=WAL; PRAGMA wal_autocheckpoint=0; PRAGMA user_version=62;
         CREATE TABLE threads(id TEXT PRIMARY KEY, title TEXT);
         CREATE TABLE messages(id INTEGER PRIMARY KEY, thread TEXT, body BLOB);
         CREATE TABLE browser_proxies(proxy_id TEXT PRIMARY KEY, username TEXT, password BLOB);",
    )
    .unwrap();
    db.execute("INSERT INTO threads VALUES ('t1', 'Thread ünï 😀')", []).unwrap();
    db.execute("INSERT INTO browser_proxies VALUES ('p1', 'user', ?1)", [keys.encrypt(b"proxy-pass").unwrap()]).unwrap();
    db.execute("INSERT INTO browser_proxies VALUES ('p2', NULL, NULL)", []).unwrap();
    let tx = db.unchecked_transaction().unwrap();
    for i in 0..big_db_rows {
        tx.execute("INSERT INTO messages(thread, body) VALUES ('t1', randomblob(1000 + ?1 % 3000))", [i64::try_from(i).unwrap()]).unwrap();
    }
    tx.commit().unwrap();
    // Keep the connection open: the WAL stays as the app leaves it while it runs (rows only in the WAL).
    std::mem::forget(db);
    let store = serde_json::json!({
        "version": 1,
        "agents": sealed.iter().enumerate().map(|(i, (_, v))| serde_json::json!({"id": format!("a{i}"), "sealed": v})).collect::<Vec<_>>(),
    });
    std::fs::write(root.join("custom-agents.json"), serde_json::to_vec_pretty(&store).unwrap()).unwrap();
    std::fs::write(root.join("codebot-central-auth-v1.bin"), &sealed[1].1).unwrap();
    let file_key = [9u8; 32];
    use base64::Engine;
    let b64 = |b: &[u8]| base64::engine::general_purpose::STANDARD.encode(b);
    std::fs::write(root.join("secret-storage.key"), b64(&file_key)).unwrap();
    let obk1 = crypto::obk1_seal(&file_key, b"vault record", None);
    std::fs::write(root.join("codebot-vault-v1.json"), serde_json::json!({"record": b64(&obk1)}).to_string()).unwrap();
    std::fs::write(root.join("codebot-settings-v1.json"), r#"{"theme":"dark","fontSize":14}"#).unwrap();
    std::fs::write(root.join("remote-desktop-login-window.json"), r#"{"password":"plain-text-login"}"#).unwrap();
    for (path, bytes) in [
        ("avatars/agents/ünï 😀.png", vec![0x89, b'P', b'N', b'G', 0, 1, 2]),
        ("whatsapp/store-1.db", Vec::new()),
        ("logs/main/main.log", b"log line\n".to_vec()),
        ("runtimes/whisper/model.bin", vec![5; 4096]),
        ("Code Cache/js/index", vec![1; 100]),
        ("remote-attachments/cached.bin", vec![2; 100]),
        ("provider-state/opencode/codebot-agent-defaults.json", b"{}".to_vec()),
        ("provider-state/bitwarden-cli/bw", vec![7; 100]),
    ] {
        let path = root.join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        if !bytes.is_empty() || !path.exists() {
            std::fs::write(path, bytes).unwrap();
        }
    }
    let wa = Connection::open(root.join("whatsapp/store-1.db")).unwrap();
    wa.execute_batch("CREATE TABLE kv(k TEXT, v TEXT); INSERT INTO kv VALUES ('a', 'b');").unwrap();
    drop(wa);
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        let name = std::ffi::OsStr::from_bytes(b"draft-\xff\xfe.txt");
        std::fs::create_dir_all(root.join("attachment-drafts")).unwrap();
        // APFS refuses names that are not UTF-8 (EILSEQ); ext4 and most Linux file systems take them.
        if let Err(error) = std::fs::write(root.join("attachment-drafts").join(name), b"not utf-8 name") {
            assert_eq!(error.raw_os_error(), Some(nix::libc::EILSEQ), "{error}");
        }
        std::os::unix::fs::symlink("custom-agents.json", root.join("agents-link")).unwrap();
    }
}

pub fn profile(parent: &Path) -> PathBuf {
    let root = parent.join("Ünïcødé 用户 😀").join("CodeBot");
    copy_tree(&fixture(), &root);
    std::fs::remove_file(root.join("expected.json")).unwrap();
    root
}

pub fn options(source: &Path) -> Options {
    let mut options = Options::in_place(source.to_path_buf());
    options.keys = KeySource::Given(keys());
    options.free_space_margin = 0;
    options
}

pub fn migrated(outcome: Outcome) -> Box<codebot_migrate::report::Report> {
    match outcome {
        Outcome::Migrated(report) => report,
        other => panic!("not migrated: {other:?}"),
    }
}

pub fn units(value: &Value) -> Vec<u16> {
    value.as_array().unwrap().iter().map(|u| u16::try_from(u.as_u64().unwrap()).unwrap()).collect()
}

/// A process named like the packaged Electron app ("OpenBot Code"), with Chromium's `SingletonLock` in a data folder
/// naming it, as a running Electron app leaves it. The program is a copy of this test program, started to run
/// [`fake_app_process`] only.
#[cfg(unix)]
pub struct FakeApp {
    child: std::process::Child,
    lock: PathBuf,
    _program: tempfile::TempDir,
}

#[cfg(unix)]
impl FakeApp {
    pub fn start(folder: &Path) -> Self {
        let program = tempfile::tempdir().unwrap();
        let exe = program.path().join("OpenBot Code");
        std::fs::copy(std::env::current_exe().unwrap(), &exe).unwrap();
        let child = std::process::Command::new(&exe)
            .args(["common::fake_app_process", "--exact", "--ignored", "--test-threads=1", "--quiet"])
            .env("CODEBOT_MIGRATE_FAKE_APP", "1")
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let host = nix::unistd::gethostname().unwrap().to_string_lossy().into_owned();
        std::fs::create_dir_all(folder).unwrap();
        let lock = folder.join("SingletonLock");
        std::os::unix::fs::symlink(format!("{host}-{}", child.id()), &lock).unwrap();
        Self { child, lock, _program: program }
    }

    /// Quits as Chromium does: the process ends and its lock is removed.
    pub fn quit(mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = std::fs::remove_file(&self.lock);
    }
}

#[cfg(unix)]
impl Drop for FakeApp {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[test]
#[ignore = "a stand-in for the Electron app, started by other tests"]
fn fake_app_process() {
    if std::env::var_os("CODEBOT_MIGRATE_FAKE_APP").is_some() {
        std::thread::sleep(std::time::Duration::from_secs(120));
    }
}

/// The run's journal as JSON.
pub fn journal(root: &Path) -> Value {
    serde_json::from_slice(&std::fs::read(root.join("migration/state.json")).unwrap()).unwrap()
}

pub fn blocked(outcome: Outcome) -> String {
    match outcome {
        Outcome::Blocked(why) => why,
        other => panic!("not blocked: {other:?}"),
    }
}
