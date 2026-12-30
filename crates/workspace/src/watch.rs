//! Port of src/main/explorer/explorer-watch.ts on top of the `notify` crate.
//!
//! One session per scope key. Changes are coalesced for 150 ms (the timer starts at the first change and
//! is not extended), noise folders (`.git`, `node_modules`) are filtered, and a failed watcher marks the
//! change set as overflowed. macOS and Windows watch each root recursively; Linux watches the root, `.git`
//! and every expanded folder without recursion.
use crate::limits;
use crate::paths::is_inside;
use notify::{Event, EventKind, RecommendedWatcher, RecursiveMode, Watcher};
use serde::Serialize;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::mpsc;
use tokio::task::JoinHandle;

pub const COALESCE_MS: u64 = 150;
const GIT_FOLDER: &str = ".git";
const NOISE_FOLDERS: [&str; 2] = [".git", "node_modules"];
const GIT_QUIET_PARTS: [&str; 2] = ["objects", "logs"];

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct WatchChange {
    pub directories: Vec<String>,
    pub files: Vec<String>,
    pub roots: bool,
    pub git: bool,
    pub overflow: bool,
}

/// One notification for one subscriber.
#[derive(Debug, Clone)]
pub struct Notification {
    pub subscriber: String,
    pub key: String,
    pub change: WatchChange,
}

#[derive(Default)]
struct OrderedSet {
    order: Vec<String>,
    seen: HashSet<String>,
}

impl OrderedSet {
    fn add(&mut self, value: String) {
        if self.seen.insert(value.clone()) {
            self.order.push(value);
        }
    }
    fn take(&mut self) -> Vec<String> {
        self.seen.clear();
        std::mem::take(&mut self.order)
    }
}

struct Handle {
    id: u64,
    watcher: RecommendedWatcher,
}

struct WatchedRoot {
    path: String,
    recursive: Option<Handle>,
    shared: Option<Handle>,
    folders: HashSet<String>,
}

struct Session {
    subscribers: HashMap<String, HashSet<String>>,
    expanded: HashSet<String>,
    roots: HashMap<String, WatchedRoot>,
    timer: Option<JoinHandle<()>>,
    directories: OrderedSet,
    files: OrderedSet,
    roots_changed: bool,
    git: bool,
    overflow: bool,
}

#[derive(Default)]
struct State {
    sessions: HashMap<String, Session>,
    next_id: u64,
    watchers: usize,
    /// Watchers to drop outside the lock (dropping may wait for a callback that waits for the lock).
    graveyard: Vec<Handle>,
}

#[derive(Clone)]
pub struct Watchers {
    state: Arc<Mutex<State>>,
    runtime: tokio::runtime::Handle,
    out: mpsc::Sender<Notification>,
    recursive: bool,
    coalesce: Duration,
}

fn is_directory(path: &str) -> bool {
    std::fs::metadata(path).map(|m| m.is_dir()).unwrap_or(false)
}

fn parent_of(path: &str) -> String {
    Path::new(path).parent().map(|p| p.to_string_lossy().into_owned()).unwrap_or_else(|| path.to_owned())
}

impl Watchers {
    pub fn new(runtime: tokio::runtime::Handle, out: mpsc::Sender<Notification>) -> Self {
        Self::with_options(runtime, out, cfg!(any(target_os = "macos", windows)), Duration::from_millis(COALESCE_MS))
    }

    pub fn with_options(runtime: tokio::runtime::Handle, out: mpsc::Sender<Notification>, recursive: bool, coalesce: Duration) -> Self {
        Self { state: Arc::new(Mutex::new(State::default())), runtime, out, recursive, coalesce }
    }

    fn bury(&self) {
        let graveyard = std::mem::take(&mut self.state.lock().unwrap().graveyard);
        drop(graveyard);
    }

    pub fn watcher_count(&self) -> usize {
        self.state.lock().unwrap().watchers
    }
    pub fn session_count(&self) -> usize {
        self.state.lock().unwrap().sessions.len()
    }

    pub fn subscribe(&self, key: &str, subscriber: &str, roots: &[String], expanded: &[String]) {
        let mut state = self.state.lock().unwrap();
        let session = state.sessions.entry(key.to_owned()).or_insert_with(|| Session {
            subscribers: HashMap::new(),
            expanded: HashSet::new(),
            roots: HashMap::new(),
            timer: None,
            directories: OrderedSet::default(),
            files: OrderedSet::default(),
            roots_changed: false,
            git: false,
            overflow: false,
        });
        session.subscribers.insert(subscriber.to_owned(), expanded.iter().cloned().collect());
        session.expanded = session.subscribers.values().flatten().cloned().collect();
        // Take the session out so `sync_roots` can use the whole state (watcher counter).
        let mut session = state.sessions.remove(key).expect("just inserted");
        self.sync_roots(&mut state, key, &mut session, roots);
        state.sessions.insert(key.to_owned(), session);
        drop(state);
        self.bury();
    }

    pub fn unsubscribe(&self, key: &str, subscriber: &str) {
        self.unsubscribe_locked(key, subscriber);
        self.bury();
    }

    fn unsubscribe_locked(&self, key: &str, subscriber: &str) {
        let mut state = self.state.lock().unwrap();
        let Some(session) = state.sessions.get_mut(key) else { return };
        if session.subscribers.remove(subscriber).is_none() {
            return;
        }
        if session.subscribers.is_empty() {
            Self::close_session(&mut state, key);
            return;
        }
        session.expanded = session.subscribers.values().flatten().cloned().collect();
        let mut session = state.sessions.remove(key).expect("present");
        let paths: Vec<String> = session.roots.keys().cloned().collect();
        for path in paths {
            if let Some(mut root) = session.roots.remove(&path) {
                self.sync_folders(&mut state, key, &session.expanded, &mut root);
                session.roots.insert(path, root);
            }
        }
        state.sessions.insert(key.to_owned(), session);
    }

    pub fn unsubscribe_all(&self, subscriber: &str) {
        let keys: Vec<String> = self.state.lock().unwrap().sessions.keys().cloned().collect();
        for key in keys {
            self.unsubscribe(&key, subscriber);
        }
    }

    pub fn close(&self) {
        let mut state = self.state.lock().unwrap();
        let keys: Vec<String> = state.sessions.keys().cloned().collect();
        for key in keys {
            Self::close_session(&mut state, &key);
        }
        drop(state);
        self.bury();
    }

    fn close_session(state: &mut State, key: &str) {
        if let Some(mut session) = state.sessions.remove(key) {
            if let Some(timer) = session.timer.take() {
                timer.abort();
            }
            for (_, root) in session.roots.drain() {
                Self::close_root(state, root);
            }
        }
    }

    fn close_root(state: &mut State, mut root: WatchedRoot) {
        if let Some(handle) = root.recursive.take() {
            state.watchers = state.watchers.saturating_sub(1);
            state.graveyard.push(handle);
        }
        state.watchers = state.watchers.saturating_sub(root.folders.len());
        state.graveyard.extend(root.shared.take());
    }

    fn sync_roots(&self, state: &mut State, key: &str, session: &mut Session, roots: &[String]) {
        let stale: Vec<String> = session.roots.keys().filter(|p| !roots.contains(p)).cloned().collect();
        for path in stale {
            if let Some(root) = session.roots.remove(&path) {
                Self::close_root(state, root);
            }
        }
        for path in roots {
            if !session.roots.contains_key(path) {
                let recursive = if self.recursive { self.start_recursive(state, key, path) } else { None };
                session.roots.insert(path.clone(), WatchedRoot { path: path.clone(), recursive, shared: None, folders: HashSet::new() });
            }
            let mut root = session.roots.remove(path).expect("present");
            self.sync_folders(state, key, &session.expanded, &mut root);
            session.roots.insert(path.clone(), root);
        }
    }

    fn sync_folders(&self, state: &mut State, key: &str, expanded: &HashSet<String>, root: &mut WatchedRoot) {
        if root.recursive.is_some() {
            return;
        }
        let git = PathBuf::from(&root.path).join(GIT_FOLDER).to_string_lossy().into_owned();
        let mut wanted: Vec<String> = Vec::new();
        for folder in [root.path.clone(), git].into_iter().chain(expanded.iter().cloned()) {
            if is_inside(Path::new(&root.path), Path::new(&folder)) && !wanted.contains(&folder) {
                wanted.push(folder);
            }
        }
        wanted.truncate(limits::EXPANDED_DIRECTORIES + 2);
        if root.shared.is_none() {
            root.shared = self.start_shared(state, key, &root.path);
        }
        let Some(shared) = root.shared.as_mut() else { return };
        let stale: Vec<String> = root.folders.iter().filter(|f| !wanted.contains(f)).cloned().collect();
        for folder in stale {
            let _ = shared.watcher.unwatch(Path::new(&folder));
            root.folders.remove(&folder);
            state.watchers = state.watchers.saturating_sub(1);
        }
        for folder in wanted {
            if root.folders.contains(&folder) {
                continue;
            }
            if shared.watcher.watch(Path::new(&folder), RecursiveMode::NonRecursive).is_ok() {
                root.folders.insert(folder);
                state.watchers += 1;
            }
        }
    }

    fn start_recursive(&self, state: &mut State, key: &str, root: &str) -> Option<Handle> {
        state.next_id += 1;
        let id = state.next_id;
        let this = self.clone();
        let (key, root_path) = (key.to_owned(), root.to_owned());
        let callback = move |result: notify::Result<Event>| match result {
            Ok(event) => this.record_event(&key, &root_path, &event),
            Err(_) => this.failed(&key, &root_path, id),
        };
        let mut watcher = notify::recommended_watcher(callback).ok()?;
        watcher.watch(Path::new(root), RecursiveMode::Recursive).ok()?;
        state.watchers += 1;
        Some(Handle { id, watcher })
    }

    fn start_shared(&self, state: &mut State, key: &str, root: &str) -> Option<Handle> {
        state.next_id += 1;
        let id = state.next_id;
        let (sender, mut results) = mpsc::unbounded_channel::<notify::Result<Event>>();
        let watcher = notify::recommended_watcher(move |result: notify::Result<Event>| {
            let _ = sender.send(result);
        })
        .ok()?;
        let this = self.clone();
        let (key, root_path) = (key.to_owned(), root.to_owned());
        self.runtime.spawn(async move {
            while let Some(result) = results.recv().await {
                match result {
                    Ok(event) => this.record_event(&key, &root_path, &event),
                    Err(_) => this.failed(&key, &root_path, id),
                }
            }
        });
        Some(Handle { id, watcher })
    }

    fn failed(&self, key: &str, root_path: &str, id: u64) {
        let mut state = self.state.lock().unwrap();
        let State { sessions, watchers, graveyard, .. } = &mut *state;
        let Some(session) = sessions.get_mut(key) else { return };
        let Some(root) = session.roots.get_mut(root_path) else { return };
        let failed = if root.recursive.as_ref().is_some_and(|h| h.id == id) {
            *watchers = watchers.saturating_sub(1);
            root.recursive.take()
        } else if root.shared.as_ref().is_some_and(|h| h.id == id) {
            *watchers = watchers.saturating_sub(root.folders.len());
            root.folders.clear();
            root.shared.take()
        } else {
            return;
        };
        graveyard.extend(failed);
        if !is_directory(root_path) {
            let root = session.roots.remove(root_path).expect("present");
            *watchers = watchers.saturating_sub(root.folders.len());
            graveyard.extend(root.shared);
            session.roots_changed = true;
        }
        session.overflow = true;
        self.schedule(key, session);
        let graveyard = std::mem::take(&mut state.graveyard);
        drop(state);
        drop(self.runtime.spawn_blocking(move || drop(graveyard)));
    }

    fn record_event(&self, key: &str, root_path: &str, event: &Event) {
        let rename = matches!(event.kind, EventKind::Create(_) | EventKind::Remove(_) | EventKind::Modify(notify::event::ModifyKind::Name(_)) | EventKind::Any | EventKind::Other);
        if matches!(event.kind, EventKind::Access(_)) {
            return;
        }
        let mut state = self.state.lock().unwrap();
        let Some(session) = state.sessions.get_mut(key) else { return };
        if !session.roots.contains_key(root_path) {
            return;
        }
        if event.paths.is_empty() {
            session.overflow = true;
            self.schedule(key, session);
            return;
        }
        for path in &event.paths {
            self.record(key, session, root_path, path, rename);
        }
    }

    fn record(&self, key: &str, session: &mut Session, root_path: &str, path: &Path, rename: bool) {
        let Ok(relative) = path.strip_prefix(root_path) else { return };
        let parts: Vec<String> = relative.components().map(|c| c.as_os_str().to_string_lossy().into_owned()).collect();
        let parent = parent_of(&path.to_string_lossy());
        let noise_at = parts.iter().position(|p| NOISE_FOLDERS.contains(&p.as_str()));
        let inside_noise = noise_at.is_some_and(|at| at < parts.len() - 1);
        if let Some(at) = noise_at.filter(|at| parts[*at] == GIT_FOLDER) {
            let quiet = match parts.get(at + 1) {
                None => false,
                Some(next) => GIT_QUIET_PARTS.contains(&next.as_str()) || path.to_string_lossy().ends_with(".lock"),
            };
            if !quiet {
                session.git = true;
            }
        }
        if inside_noise && !session.expanded.contains(&parent) {
            if session.git {
                self.schedule(key, session);
            }
            return;
        }
        if rename {
            session.directories.add(parent);
        }
        session.files.add(path.to_string_lossy().into_owned());
        self.schedule(key, session);
    }

    fn schedule(&self, key: &str, session: &mut Session) {
        if session.timer.is_some() {
            return;
        }
        let this = self.clone();
        let key = key.to_owned();
        let wait = self.coalesce;
        session.timer = Some(self.runtime.spawn(async move {
            tokio::time::sleep(wait).await;
            this.flush(&key);
        }));
    }

    fn flush(&self, key: &str) {
        let mut notifications = Vec::new();
        {
            let mut state = self.state.lock().unwrap();
            let State { sessions, watchers, graveyard, .. } = &mut *state;
            let Some(session) = sessions.get_mut(key) else { return };
            session.timer = None;
            let gone: Vec<String> = session.roots.keys().filter(|p| !is_directory(p)).cloned().collect();
            for path in gone {
                if let Some(root) = session.roots.remove(&path) {
                    *watchers = watchers.saturating_sub(usize::from(root.recursive.is_some()) + root.folders.len());
                    graveyard.extend(root.recursive);
                    graveyard.extend(root.folders.into_values());
                }
                session.roots_changed = true;
            }
            let limit = limits::CHANGED_PATHS;
            let directories: Vec<String> =
                session.directories.take().into_iter().filter(|f| session.expanded.contains(f) || session.roots.contains_key(f)).collect();
            let files = session.files.take();
            let change = WatchChange {
                overflow: session.overflow || directories.len() > limit || files.len() > limit,
                directories: directories.into_iter().take(limit).collect(),
                files: files.into_iter().take(limit).collect(),
                roots: session.roots_changed,
                git: session.git,
            };
            session.roots_changed = false;
            session.git = false;
            session.overflow = false;
            for subscriber in session.subscribers.keys() {
                notifications.push(Notification { subscriber: subscriber.clone(), key: key.to_owned(), change: change.clone() });
            }
        }
        self.bury();
        for notification in notifications {
            // A full queue means the reader is slow: drop this one rather than block a notify thread.
            let _ = self.out.try_send(notification);
        }
    }
}
