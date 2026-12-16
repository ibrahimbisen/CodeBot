//! The saved browsing steps of the user (`UserBrowsingLog` of src/backend/user-browsing-log.ts,
//! `<userData>/codebot-browsing-steps-v1.json`): the browser records the steps of the person on an agent's tab
//! ([`UserBrowsingLog::record`]), the memory review reads and clears them ([`UserBrowsingLog::pending`],
//! [`UserBrowsingLog::reviewed`], [`UserBrowsingLog::forget_agent`]), and turning the setting off clears them
//! ([`UserBrowsingLog::clear`]). One log per file in the process ([`shared`]).
//!
//! The file is read with the rules of `readVersionedJsonFile`: a damaged file is set aside as `<path>.corrupt-<ms>`; a
//! file of a newer version, or one that cannot be read, sends the writes to `<path>.v1`.
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex, PoisonError};

use serde_json::{Value, json};

use crate::files::{Text, read_text, write_json_atomically};
use crate::ports::UserBrowsing;

/// `USER_BROWSING_FILE` of application-services.ts.
pub const USER_BROWSING_FILE: &str = "codebot-browsing-steps-v1.json";
/// `USER_BROWSING_FORMAT.current`.
const CURRENT_VERSION: u64 = 1;
/// `PATH_CHARACTERS`: the longest host, path, title, role or name of a step.
const PATH_CHARACTERS: usize = 120;
/// `USER_BROWSING_RETENTION_MS`.
const RETENTION_MS: i64 = 30 * 24 * 60 * 60 * 1000;
/// `STEPS_PER_AGENT`.
const STEPS_PER_AGENT: usize = 80;
/// `BROWSING_MEMORY_FILE` (`{ version: 1, enabled }`; off when missing or unreadable).
const PREFERENCE_FILE: &str = "codebot-browsing-memory-v1.json";

/// `readOneFile` of src/backend/versioned-json-store.ts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FileState {
    Missing,
    Unreadable,
    Kept,
    Loaded,
    Damaged,
}

/// The steps of each agent, in the order of the file.
type Steps = Vec<(String, Vec<Value>)>;

/// `Text` of user-browsing-log.ts: a string of at most 120 UTF-16 units.
fn is_text(value: &Value) -> bool {
    value.as_str().is_some_and(|text| text.encode_utf16().count() <= PATH_CHARACTERS)
}

/// `StoredStep`: `at`, `kind` (`page` or `click`), `host` and `path`, and optional `title`, `role` and `name`. Other
/// keys are ignored.
fn is_step(step: &Value) -> bool {
    let Some(step) = step.as_object() else { return false };
    step.get("at").is_some_and(Value::is_number)
        && step.get("kind").and_then(Value::as_str).is_some_and(|kind| kind == "page" || kind == "click")
        && step.get("host").is_some_and(is_text)
        && step.get("path").is_some_and(is_text)
        && ["title", "role", "name"].iter().all(|key| step.get(*key).is_none_or(is_text))
}

/// `StoredLog` (version 1): `agents` is a list of `{ agentId, steps }`.
fn is_log(file: &serde_json::Map<String, Value>) -> bool {
    file.get("agents").and_then(Value::as_array).is_some_and(|agents| {
        agents.iter().all(|agent| {
            agent.get("agentId").is_some_and(Value::is_string)
                && agent.get("steps").and_then(Value::as_array).is_some_and(|steps| steps.iter().all(is_step))
        })
    })
}

/// `setAsideDamagedFile(path)`: renamed to `<path>.corrupt-<ms>`; a failure is ignored.
fn set_aside(path: &Path) {
    let mut aside = path.as_os_str().to_owned();
    aside.push(format!(".corrupt-{}", crate::access::now_ms()));
    let _ = std::fs::rename(path, aside);
}

/// `readOneFile(path, USER_BROWSING_FORMAT)`: the state of the file and, when it is [`FileState::Loaded`], its steps.
fn read_one(path: &Path) -> (FileState, Steps) {
    let text = match read_text(path) {
        Text::Missing => return (FileState::Missing, Vec::new()),
        Text::Failed(_) => return (FileState::Unreadable, Vec::new()),
        Text::Read(text) => text,
    };
    let text = text.strip_prefix('\u{feff}').unwrap_or(&text);
    let file = serde_json::from_str::<Value>(text).ok().and_then(|parsed| parsed.as_object().cloned());
    let version = file.as_ref().and_then(|file| file.get("version")).and_then(Value::as_f64);
    if version.is_some_and(|version| version > CURRENT_VERSION as f64) {
        return (FileState::Kept, Vec::new());
    }
    if let Some(file) = &file
        && version == Some(CURRENT_VERSION as f64)
        && is_log(file)
    {
        let steps = file["agents"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|agent| {
                let id = agent["agentId"].as_str().unwrap_or_default().to_string();
                (id, agent["steps"].as_array().cloned().unwrap_or_default())
            })
            .collect();
        return (FileState::Loaded, steps);
    }
    set_aside(path);
    (FileState::Damaged, Vec::new())
}

/// `versionedJsonFallbackPath(path, 1)`.
fn fallback_path(path: &Path) -> PathBuf {
    let mut fallback = path.as_os_str().to_owned();
    fallback.push(format!(".v{CURRENT_VERSION}"));
    PathBuf::from(fallback)
}

/// `rm(path, { force: true })`.
fn remove(path: &Path) -> std::io::Result<()> {
    match std::fs::remove_file(path) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        other => other,
    }
}

fn now() -> i64 {
    crate::access::now_ms()
}

struct Inner {
    loaded: bool,
    write_path: PathBuf,
    steps: Steps,
}

/// `UserBrowsingLog`: the steps of the user in the agents' browser, saved in one file.
pub struct UserBrowsingLog {
    path: PathBuf,
    inner: Mutex<Inner>,
}

static LOGS: LazyLock<Mutex<HashMap<PathBuf, Arc<UserBrowsingLog>>>> = LazyLock::new(Mutex::default);

/// The one log of the browsing steps file in `user_data` (the browser, the memory review and the setting share it).
pub fn shared(user_data: &Path) -> Arc<UserBrowsingLog> {
    let path = user_data.join(USER_BROWSING_FILE);
    let mut logs = LOGS.lock().unwrap_or_else(PoisonError::into_inner);
    Arc::clone(logs.entry(path.clone()).or_insert_with(|| Arc::new(UserBrowsingLog::new(path))))
}

/// `browsingMemory.get().enabled` of the file in `user_data`: off when the file is missing or damaged.
pub fn enabled(user_data: &Path) -> bool {
    let Text::Read(text) = read_text(&user_data.join(PREFERENCE_FILE)) else { return false };
    let text = text.strip_prefix('\u{feff}').unwrap_or(&text);
    serde_json::from_str::<Value>(text)
        .ok()
        .is_some_and(|file| file.get("version").and_then(Value::as_f64) == Some(1.0) && file.get("enabled") == Some(&Value::Bool(true)))
}

impl UserBrowsingLog {
    fn new(path: PathBuf) -> Self {
        Self { inner: Mutex::new(Inner { loaded: false, write_path: path.clone(), steps: Vec::new() }), path }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// `#read()` and the prune of `load()`: the file is read once; the warnings of `#read`.
    fn load(&self, inner: &mut Inner) {
        if inner.loaded {
            return;
        }
        inner.loaded = true;
        let (main, mut steps) = read_one(&self.path);
        if matches!(main, FileState::Kept | FileState::Unreadable) {
            let fallback = fallback_path(&self.path);
            let (state, kept) = read_one(&fallback);
            if state == FileState::Loaded {
                steps = kept;
            }
            inner.write_path = fallback;
        }
        match main {
            FileState::Damaged => tracing::warn!(target: "user-browsing", "The browsing steps are damaged. They start empty."),
            FileState::Unreadable => tracing::warn!(target: "user-browsing", "Could not read the browsing steps."),
            FileState::Kept => {
                tracing::warn!(target: "user-browsing", "A newer version wrote the browsing steps file. It stays unchanged.");
            }
            FileState::Missing | FileState::Loaded => {}
        }
        inner.steps = steps;
        if Self::prune(inner) {
            Self::write(inner);
        }
    }

    /// `#prune()`: steps older than 30 days go.
    fn prune(inner: &mut Inner) -> bool {
        let since = now() - RETENTION_MS;
        let mut changed = false;
        for (_, steps) in &mut inner.steps {
            let before = steps.len();
            steps.retain(|step| step["at"].as_f64().is_some_and(|at| at > since as f64));
            changed |= steps.len() != before;
        }
        let before = inner.steps.len();
        inner.steps.retain(|(_, steps)| !steps.is_empty());
        changed || inner.steps.len() != before
    }

    /// `#write()`: a failure is logged.
    fn write(inner: &Inner) {
        let agents: Vec<Value> = inner.steps.iter().map(|(id, steps)| json!({ "agentId": id, "steps": steps })).collect();
        let stored = json!({ "version": CURRENT_VERSION, "agents": agents });
        if let Some(folder) = inner.write_path.parent() {
            let _ = std::fs::create_dir_all(folder);
        }
        if let Err(failure) = write_json_atomically(&inner.write_path, &stored) {
            tracing::warn!(target: "user-browsing", error = %failure.message, "Could not save the browsing steps.");
        }
    }

    /// `#change(change)`: load, change, prune, save when something changed.
    fn change(&self, change: impl FnOnce(&mut Steps) -> bool) {
        let mut inner = self.lock();
        self.load(&mut inner);
        let changed = change(&mut inner.steps);
        let pruned = Self::prune(&mut inner);
        if changed || pruned {
            Self::write(&inner);
        }
    }

    /// `record(agentId, step)`: `step` has `kind`, `host` and `path`, and may have `title`, `role` and `name`. A page
    /// step of the place before only changes its title.
    pub fn record(&self, agent_id: &str, step: &Value) {
        let mut step = step.clone();
        let Some(fields) = step.as_object_mut() else { return };
        fields.insert("at".into(), json!(now()));
        if !is_step(&step) {
            return;
        }
        self.change(|all| {
            let index = match all.iter().position(|(id, _)| id == agent_id) {
                Some(index) => index,
                None => {
                    all.push((agent_id.to_string(), Vec::new()));
                    all.len() - 1
                }
            };
            let steps = &mut all[index].1;
            let same_place = steps.last().is_some_and(|last| {
                step["kind"] == "page" && last["kind"] == "page" && last["host"] == step["host"] && last["path"] == step["path"]
            });
            if same_place {
                let Some(title) = step.get("title").cloned() else { return false };
                let Some(last) = steps.last_mut() else { return false };
                if last.get("title") == Some(&title) {
                    return false;
                }
                last["title"] = title;
                last["at"] = step["at"].clone();
            } else {
                steps.push(step);
            }
            if steps.len() > STEPS_PER_AGENT {
                steps.drain(..steps.len() - STEPS_PER_AGENT);
            }
            true
        });
    }

    /// `pending(agentId)`: the steps of the last 30 days that no review has read.
    pub fn pending(&self, agent_id: &str) -> Vec<Value> {
        let mut inner = self.lock();
        self.load(&mut inner);
        let since = (now() - RETENTION_MS) as f64;
        inner
            .steps
            .iter()
            .find(|(id, _)| id == agent_id)
            .map(|(_, steps)| steps.iter().filter(|step| step["at"].as_f64().is_some_and(|at| at > since)).cloned().collect())
            .unwrap_or_default()
    }

    /// `reviewed(agentId, through)`: the steps up to `through` (a time) are read.
    pub fn reviewed(&self, agent_id: &str, through: f64) {
        self.change(|all| {
            let Some(index) = all.iter().position(|(id, _)| id == agent_id) else { return false };
            let before = all[index].1.len();
            all[index].1.retain(|step| step["at"].as_f64().is_some_and(|at| at > through));
            if all[index].1.is_empty() {
                all.remove(index);
                return true;
            }
            all[index].1.len() != before
        });
    }

    /// `forgetAgent(agentId)`.
    pub fn forget_agent(&self, agent_id: &str) {
        self.change(|all| {
            let before = all.len();
            all.retain(|(id, _)| id != agent_id);
            all.len() != before
        });
    }

    /// `clear()`: load (the warnings, the write path), then the steps, the file and the write path are removed. A
    /// failure is logged.
    pub fn clear(&self) {
        let mut inner = self.lock();
        self.load(&mut inner);
        inner.steps.clear();
        let (main, written) = (remove(&self.path), remove(&inner.write_path));
        if let Err(error) = main.and(written) {
            tracing::warn!(target: "user-browsing", error = %error, "Could not delete the browsing steps.");
        }
    }
}

/// The [`UserBrowsing`] of [`crate::HostAdmin`] for one data folder: its `clear` clears the [`shared`] log.
pub struct BrowsingStepsFile {
    log: Arc<UserBrowsingLog>,
}

impl BrowsingStepsFile {
    pub fn new(user_data: &Path) -> Self {
        Self { log: shared(user_data) }
    }

    /// `clear()` on this thread.
    pub fn clear_now(&self) {
        self.log.clear();
    }
}

impl UserBrowsing for BrowsingStepsFile {
    /// `Effect.runFork(userBrowsing.clear())`: the work runs on a blocking thread; the caller does not wait.
    fn clear(&self) {
        let log = Arc::clone(&self.log);
        let work = move || log.clear();
        match tokio::runtime::Handle::try_current() {
            Ok(runtime) => drop(runtime.spawn_blocking(work)),
            Err(_) => drop(std::thread::spawn(work)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const STEP: &str = r#"{"at":1,"kind":"page","host":"example.com","path":"/a","title":"A"}"#;

    fn names(folder: &Path) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(folder)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    #[test]
    fn a_saved_log_is_removed() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join(USER_BROWSING_FILE);
        std::fs::write(&path, format!(r#"{{"version":1,"agents":[{{"agentId":"a","steps":[{STEP}]}}]}}"#)).unwrap();
        BrowsingStepsFile::new(folder.path()).clear_now();
        assert!(names(folder.path()).is_empty());
    }

    #[test]
    fn a_damaged_log_is_set_aside_first() {
        for text in [
            "{",
            "[]",
            r#"{"version":1}"#,
            r#"{"version":0,"agents":[]}"#,
            r#"{"version":1,"agents":[{"agentId":"a","steps":[{"at":1,"kind":"scroll","host":"h","path":"/"}]}]}"#,
            r#"{"version":1,"agents":[{"agentId":"a","steps":[{"at":1,"kind":"page","host":"h","path":"/","title":null}]}]}"#,
        ] {
            let folder = tempfile::tempdir().unwrap();
            std::fs::write(folder.path().join(USER_BROWSING_FILE), text).unwrap();
            BrowsingStepsFile::new(folder.path()).clear_now();
            let names = names(folder.path());
            assert_eq!(names.len(), 1, "{text}: {names:?}");
            assert!(names[0].starts_with("codebot-browsing-steps-v1.json.corrupt-"), "{text}: {names:?}");
        }
    }

    #[test]
    fn a_long_text_is_damage() {
        let long = "x".repeat(121);
        let step = format!(r#"{{"at":1,"kind":"click","host":"h","path":"/","name":"{long}"}}"#);
        let file = serde_json::from_str::<Value>(&format!(r#"{{"version":1,"agents":[{{"agentId":"a","steps":[{step}]}}]}}"#))
            .unwrap();
        assert!(!is_log(file.as_object().unwrap()));
        let short = step.replace(&long, &"é".repeat(120));
        let file = serde_json::from_str::<Value>(&format!(r#"{{"version":1,"agents":[{{"agentId":"a","steps":[{short}]}}]}}"#))
            .unwrap();
        assert!(is_log(file.as_object().unwrap()));
    }

    #[test]
    fn a_newer_file_and_its_fallback_are_both_removed() {
        let folder = tempfile::tempdir().unwrap();
        std::fs::write(folder.path().join(USER_BROWSING_FILE), r#"{"version":2,"agents":[]}"#).unwrap();
        std::fs::write(folder.path().join("codebot-browsing-steps-v1.json.v1"), r#"{"version":1,"agents":[]}"#).unwrap();
        BrowsingStepsFile::new(folder.path()).clear_now();
        assert!(names(folder.path()).is_empty());
    }

    #[test]
    fn steps_are_recorded_read_reviewed_and_forgotten() {
        let folder = tempfile::tempdir().unwrap();
        let log = UserBrowsingLog::new(folder.path().join(USER_BROWSING_FILE));
        let page = |title: &str| json!({ "kind": "page", "host": "example.com", "path": "/a", "title": title });
        log.record("a1", &page("A"));
        log.record("a1", &page("A"));
        log.record("a1", &page("B"));
        std::thread::sleep(std::time::Duration::from_millis(3));
        log.record("a1", &json!({ "kind": "click", "host": "example.com", "path": "/a", "role": "button", "name": "Go" }));
        log.record("a2", &page("C"));
        log.record("a1", &json!({ "kind": "scroll", "host": "h", "path": "/" }));
        let pending = log.pending("a1");
        assert_eq!(pending.len(), 2, "{pending:?}");
        assert_eq!(pending[0]["title"], "B");
        // A new log on the same file reads what was saved.
        let again = UserBrowsingLog::new(folder.path().join(USER_BROWSING_FILE));
        assert_eq!(again.pending("a1").len(), 2);
        let through = pending[0]["at"].as_f64().unwrap();
        log.reviewed("a1", through);
        assert_eq!(log.pending("a1").len(), 1);
        log.forget_agent("a2");
        assert!(UserBrowsingLog::new(folder.path().join(USER_BROWSING_FILE)).pending("a2").is_empty());
        log.clear();
        assert!(names(folder.path()).is_empty());
        assert!(log.pending("a1").is_empty());
    }

    #[test]
    fn the_log_keeps_the_last_80_steps() {
        let folder = tempfile::tempdir().unwrap();
        let log = UserBrowsingLog::new(folder.path().join(USER_BROWSING_FILE));
        for number in 0..90 {
            log.record("a", &json!({ "kind": "page", "host": "h.com", "path": format!("/{number}") }));
        }
        let pending = log.pending("a");
        assert_eq!(pending.len(), 80);
        assert_eq!(pending[0]["path"], "/10");
    }

    #[test]
    fn the_switch_is_off_without_a_file() {
        let folder = tempfile::tempdir().unwrap();
        assert!(!enabled(folder.path()));
        std::fs::write(folder.path().join(PREFERENCE_FILE), r#"{"version":1,"enabled":true}"#).unwrap();
        assert!(enabled(folder.path()));
        std::fs::write(folder.path().join(PREFERENCE_FILE), r#"{"version":1,"enabled":false}"#).unwrap();
        assert!(!enabled(folder.path()));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn clear_does_not_wait() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join(USER_BROWSING_FILE);
        std::fs::write(&path, r#"{"version":1,"agents":[]}"#).unwrap();
        BrowsingStepsFile::new(folder.path()).clear();
        for _ in 0..50 {
            if !path.exists() {
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        panic!("the browsing steps stay on disk");
    }
}
