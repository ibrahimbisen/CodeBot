use crate::agent::texts::source_text;
use async_trait::async_trait;
use codebot_runtime::folder_access;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex, PoisonError};
use std::time::Duration;
use tokio::sync::{Semaphore, oneshot, watch};
use tokio::task::JoinSet;
use tokio::time::Instant;

const MAX_ENTRIES_PER_FOLDER: usize = 3000;
const MAX_DEPTH: usize = 6;
const MAX_IMPORT_DEPTH: usize = 3;
const DOWNLOADS_AT_ONCE: usize = 64;
const FETCH_ATTEMPTS: u32 = 5;
const SCAN_LIMIT: Duration = Duration::from_secs(10);
const NAMES_SHOWN: usize = 3;
const INSTRUCTION_FILES: [&str; 3] = ["CLAUDE.md", "CLAUDE.local.md", ".claude/CLAUDE.md"];
const EXTRA_FOLDERS: [&str; 2] = ["agents", "commands"];
const SETTINGS_FILES: [&str; 2] = ["settings.json", "settings.local.json"];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Need {
    Required,
    Optional,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SetupFile {
    pub path: PathBuf,
    pub need: Need,
}

#[derive(Clone, Debug, Default)]
pub struct StartFolders {
    pub cwd: Option<PathBuf>,
    pub added: Vec<PathBuf>,
    pub config_directory: Option<PathBuf>,
    pub excluded: Vec<PathBuf>,
    pub project: bool,
    pub user: bool,
    pub all_required: bool,
}

#[derive(Clone, Copy, Debug)]
pub struct Limits {
    pub required: Duration,
    pub optional: Duration,
    pub notice_after: Duration,
    pub poll: Duration,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            required: Duration::from_secs(90),
            optional: Duration::from_secs(15),
            notice_after: Duration::from_millis(700),
            poll: Duration::from_millis(200),
        }
    }
}

#[async_trait]
pub trait CloudFiles: Send + Sync + 'static {
    async fn missing(&self, folders: &StartFolders) -> Vec<SetupFile>;
    async fn still_missing(&self, files: Vec<SetupFile>) -> Vec<SetupFile>;
    async fn fetch(&self, path: PathBuf) -> Result<(), String>;
}

struct Scan<'a> {
    online_only: &'a dyn Fn(&Path) -> bool,
    home: Option<PathBuf>,
    excluded: &'a [PathBuf],
    seen: HashSet<PathBuf>,
    found: Vec<SetupFile>,
}

impl Scan<'_> {
    fn is_local(&mut self, path: &Path, need: Need) -> bool {
        if self.excluded.iter().any(|excluded| path.starts_with(excluded)) {
            return false;
        }
        if !(self.online_only)(path) {
            return true;
        }
        if self.seen.insert(path.to_path_buf()) {
            self.found.push(SetupFile { path: path.to_path_buf(), need });
        }
        false
    }

    fn markdown(&mut self, dir: &Path, need: Need, depth: usize, budget: &mut usize) {
        if !self.is_local(dir, need) {
            return;
        }
        let Ok(entries) = std::fs::read_dir(dir) else { return };
        for entry in entries.flatten() {
            if *budget == 0 {
                return;
            }
            *budget -= 1;
            let path = entry.path();
            let Ok(kind) = entry.file_type() else { continue };
            if kind.is_dir() {
                if depth < MAX_DEPTH {
                    self.markdown(&path, need, depth + 1, budget);
                }
            } else if path.extension().is_some_and(|ext| ext == "md") {
                self.is_local(&path, need);
            }
        }
    }

    fn skills(&mut self, dir: &Path) {
        if !self.is_local(dir, Need::Optional) {
            return;
        }
        let Ok(entries) = std::fs::read_dir(dir) else { return };
        for skill in entries.flatten().take(MAX_ENTRIES_PER_FOLDER) {
            if self.is_local(&skill.path(), Need::Optional) {
                self.is_local(&skill.path().join("SKILL.md"), Need::Optional);
            }
        }
    }

    fn instructions(&mut self, file: &Path, need: Need, depth: usize, visited: &mut HashSet<PathBuf>) {
        if !visited.insert(file.to_path_buf()) || !self.is_local(file, need) || depth >= MAX_IMPORT_DEPTH || !file.is_file() {
            return;
        }
        for import in imports_of(file, self.home.as_deref()) {
            self.instructions(&import, need, depth + 1, visited);
        }
    }

    fn instruction_set(&mut self, files: &[PathBuf], rules: &Path, need: Need) {
        let mut visited = HashSet::new();
        for file in files {
            self.instructions(file, need, 0, &mut visited);
        }
        self.markdown(rules, need, 0, &mut { MAX_ENTRIES_PER_FOLDER });
    }

    fn extras(&mut self, claude: &Path) {
        for name in EXTRA_FOLDERS {
            self.markdown(&claude.join(name), Need::Optional, 0, &mut { MAX_ENTRIES_PER_FOLDER });
        }
        self.skills(&claude.join("skills"));
    }

    fn folder(&mut self, dir: &Path, settings: Need, instructions: Need) {
        let claude = dir.join(".claude");
        let claude_is_local = self.is_local(&claude, if settings == Need::Required { settings } else { instructions });
        if claude_is_local {
            for name in SETTINGS_FILES {
                self.is_local(&claude.join(name), settings);
            }
        }
        let files: Vec<PathBuf> =
            INSTRUCTION_FILES.iter().filter(|name| claude_is_local || !name.starts_with(".claude")).map(|name| dir.join(name)).collect();
        if claude_is_local {
            self.instruction_set(&files, &claude.join("rules"), instructions);
            self.extras(&claude);
        } else {
            let mut visited = HashSet::new();
            for file in &files {
                self.instructions(file, instructions, 0, &mut visited);
            }
        }
        self.is_local(&dir.join(".mcp.json"), Need::Optional);
    }
}

fn imports_of(file: &Path, home: Option<&Path>) -> Vec<PathBuf> {
    let Ok(text) = std::fs::read_to_string(file) else { return Vec::new() };
    let base = file.parent().unwrap_or(Path::new("."));
    text.split_whitespace()
        .filter_map(|word| word.strip_prefix('@'))
        .map(|rest| rest.trim_end_matches([',', '.', ';', ')']))
        .filter(|rest| !rest.is_empty())
        .filter_map(|rest| match rest.strip_prefix("~/") {
            Some(under_home) => home.map(|home| home.join(under_home)),
            None if rest.starts_with('/') => Some(PathBuf::from(rest)),
            None => Some(base.join(rest)),
        })
        .collect()
}

pub fn online_only_files(folders: &StartFolders, online_only: &dyn Fn(&Path) -> bool) -> Vec<SetupFile> {
    let mut scan =
        Scan { online_only, home: folder_access::home_dir(), excluded: &folders.excluded, seen: HashSet::new(), found: Vec::new() };
    if let Some(config) = &folders.config_directory {
        scan.is_local(&config.join("settings.json"), Need::Required);
        if folders.user {
            scan.instruction_set(&[config.join("CLAUDE.md")], &config.join("rules"), Need::Required);
            scan.extras(config);
        }
    }
    if folders.project {
        for dir in folders.cwd.iter().flat_map(|cwd| cwd.ancestors()).filter(|dir| !dir.as_os_str().is_empty()) {
            let settings = if folders.cwd.as_deref() == Some(dir) { Need::Required } else { Need::Optional };
            scan.folder(dir, settings, Need::Required);
        }
    }
    for dir in &folders.added {
        scan.folder(dir, Need::Optional, Need::Optional);
    }
    let mut found = scan.found;
    if folders.all_required {
        for file in &mut found {
            file.need = Need::Required;
        }
    }
    found
}

fn files_text(count: usize) -> String {
    if count == 1 { "1 setup file".to_string() } else { format!("{count} setup files") }
}

fn names_text(files: &[PathBuf], cwd: Option<&Path>) -> String {
    let home = folder_access::home_dir();
    let mut names: Vec<String> = files
        .iter()
        .take(NAMES_SHOWN)
        .map(|file| match cwd.and_then(|cwd| file.strip_prefix(cwd).ok()) {
            Some(inside) => inside.to_string_lossy().into_owned(),
            None => folder_access::display_path(&file.to_string_lossy(), home.as_deref()),
        })
        .collect();
    if files.len() > NAMES_SHOWN {
        names.push(format!("{} more", files.len() - NAMES_SHOWN));
    }
    names.join(", ")
}

fn text_for(key: &str, files: &[PathBuf], cwd: Option<&Path>) -> String {
    source_text(key, &[("files", files_text(files.len())), ("names", names_text(files, cwd))])
}

pub fn skipped_text(files: &[PathBuf], cwd: Option<&Path>) -> String {
    text_for("status.provider.claudeCloudFilesSkipped", files, cwd)
}

struct Downloads {
    running: JoinSet<(PathBuf, Result<(), String>)>,
    attempts: HashMap<PathBuf, u32>,
    active: HashSet<PathBuf>,
    slots: Arc<Semaphore>,
}

impl Downloads {
    fn new() -> Self {
        Self { running: JoinSet::new(), attempts: HashMap::new(), active: HashSet::new(), slots: Arc::new(Semaphore::new(DOWNLOADS_AT_ONCE)) }
    }

    fn start(&mut self, cloud: &Arc<dyn CloudFiles>, files: &[SetupFile]) {
        for file in files {
            let attempts = self.attempts.get(&file.path).copied().unwrap_or(0);
            if attempts >= FETCH_ATTEMPTS || !self.active.insert(file.path.clone()) {
                continue;
            }
            self.attempts.insert(file.path.clone(), attempts + 1);
            let (cloud, slots, path) = (cloud.clone(), self.slots.clone(), file.path.clone());
            let pause = if attempts == 0 { Duration::ZERO } else { Duration::from_secs(1 << (attempts - 1)) };
            self.running.spawn(async move {
                tokio::time::sleep(pause).await;
                let _slot = slots.acquire_owned().await;
                let result = cloud.fetch(path.clone()).await;
                (path, result)
            });
        }
    }

    fn collect_ended(&mut self) {
        while let Some(ended) = self.running.try_join_next() {
            let Ok((path, result)) = ended else { continue };
            if let Err(error) = result {
                tracing::warn!(path = %path.display(), error, "A setup file did not download from the cloud.");
            }
            self.active.remove(&path);
        }
    }

    fn gave_up(&self, file: &SetupFile) -> bool {
        !self.active.contains(&file.path) && self.attempts.get(&file.path).is_some_and(|attempts| *attempts >= FETCH_ATTEMPTS)
    }
}

pub async fn prepare(
    folders: &StartFolders,
    cloud: Arc<dyn CloudFiles>,
    limits: Limits,
    on_wait: &(dyn Fn(String) + Send + Sync),
) -> Result<Vec<PathBuf>, String> {
    let mut missing = cloud.missing(folders).await;
    if missing.is_empty() {
        return Ok(Vec::new());
    }
    let started = Instant::now();
    let mut downloads = Downloads::new();
    let mut told = false;
    loop {
        downloads.start(&cloud, &missing);
        tokio::time::sleep(limits.poll).await;
        downloads.collect_ended();
        let waiting = missing.len();
        missing = cloud.still_missing(missing).await;
        if missing.len() < waiting && missing.iter().all(|file| file.need == Need::Optional) {
            for file in cloud.missing(folders).await {
                if !missing.iter().any(|known| known.path == file.path) {
                    missing.push(file);
                }
            }
        }
        if missing.is_empty() {
            return Ok(Vec::new());
        }
        let waited = started.elapsed();
        let required = missing.iter().any(|file| file.need == Need::Required);
        let hopeless = missing.iter().filter(|file| !required || file.need == Need::Required).all(|file| downloads.gave_up(file));
        if hopeless || waited >= if required { limits.required } else { limits.optional } {
            let left = |need: Need| missing.iter().filter(|file| file.need == need).map(|file| file.path.clone()).collect::<Vec<_>>();
            return if required {
                Err(text_for("error.provider.claudeCloudFiles", &left(Need::Required), folders.cwd.as_deref()))
            } else {
                Ok(left(Need::Optional))
            };
        }
        if !told && waited >= limits.notice_after {
            told = true;
            on_wait(source_text("status.provider.claudeCloudFilesDownloading", &[("files", files_text(missing.len()))]));
        }
    }
}

pub fn folders_of_plan(plan: &crate::spawn_plan::SpawnPlan) -> StartFolders {
    let sources = plan.args.iter().find_map(|arg| arg.strip_prefix("--setting-sources="));
    let has = |name: &str| sources.is_none_or(|sources| sources.split(',').any(|source| source == name));
    let variable = |name: &str| plan.env.iter().find(|(key, value)| key == name && !value.is_empty()).map(|(_, value)| PathBuf::from(value));
    StartFolders {
        cwd: plan.cwd.as_ref().map(PathBuf::from),
        added: plan.args.iter().filter_map(|arg| arg.strip_prefix("--add-dir=")).map(PathBuf::from).collect(),
        config_directory: variable("CLAUDE_CONFIG_DIR").or_else(|| variable("HOME").map(|home| home.join(".claude"))),
        excluded: Vec::new(),
        project: has("project") || has("local"),
        user: has("user"),
        all_required: false,
    }
}

pub async fn prepare_plan(plan: &crate::spawn_plan::SpawnPlan, launch: &crate::launch::Launch) -> Result<Vec<PathBuf>, String> {
    let mut folders = folders_of_plan(plan);
    folders.all_required = *launch != crate::launch::Launch::Direct;
    prepare(&folders, Arc::new(SystemCloud), Limits::default(), &|_| {}).await
}

pub struct SystemCloud;

type FetchResult = Option<Result<(), String>>;

static FETCHES: LazyLock<Mutex<HashMap<PathBuf, watch::Receiver<FetchResult>>>> = LazyLock::new(Mutex::default);

fn fetches() -> std::sync::MutexGuard<'static, HashMap<PathBuf, watch::Receiver<FetchResult>>> {
    FETCHES.lock().unwrap_or_else(PoisonError::into_inner)
}

async fn without_downloads<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static) -> Option<T> {
    let (send, answer) = oneshot::channel();
    std::thread::Builder::new()
        .name("codebot-cloud-scan".into())
        .spawn(move || {
            platform::set_thread_downloads(false);
            let _ = send.send(work());
        })
        .ok()?;
    tokio::time::timeout(SCAN_LIMIT, answer).await.ok()?.ok()
}

#[async_trait]
impl CloudFiles for SystemCloud {
    async fn missing(&self, folders: &StartFolders) -> Vec<SetupFile> {
        if !cfg!(target_os = "macos") {
            return Vec::new();
        }
        let folders = folders.clone();
        without_downloads(move || online_only_files(&folders, &platform::is_online_only)).await.unwrap_or_default()
    }

    async fn still_missing(&self, files: Vec<SetupFile>) -> Vec<SetupFile> {
        let known = files.clone();
        without_downloads(move || files.into_iter().filter(|file| platform::is_online_only(&file.path)).collect()).await.unwrap_or(known)
    }

    async fn fetch(&self, path: PathBuf) -> Result<(), String> {
        let mut result = {
            let mut fetches = fetches();
            match fetches.get(&path) {
                Some(running) => running.clone(),
                None => {
                    let (send, result) = watch::channel(None);
                    let file = path.clone();
                    std::thread::Builder::new()
                        .name("codebot-cloud-download".into())
                        .spawn(move || {
                            platform::set_thread_downloads(true);
                            let outcome = platform::download(&file);
                            crate::cloud_config::fetches().remove(&file);
                            let _ = send.send(Some(outcome));
                        })
                        .map_err(|error| error.to_string())?;
                    fetches.insert(path, result.clone());
                    result
                }
            }
        };
        let outcome = result.wait_for(Option::is_some).await.map_err(|_| "The download stopped.".to_string())?;
        outcome.clone().unwrap_or(Ok(()))
    }
}

#[cfg(target_os = "macos")]
pub(crate) mod platform {
    use objc2::rc::{Retained, autoreleasepool};
    use objc2_foundation::{NSError, NSFileCoordinator, NSFileCoordinatorReadingOptions, NSFileManager, NSString, NSURL};
    use std::cell::RefCell;
    use std::ffi::c_int;
    use std::path::Path;
    use std::ptr::NonNull;

    const SF_DATALESS: u32 = 0x4000_0000;
    const EDEADLK: i32 = 11;
    const MATERIALIZE_DATALESS_FILES: c_int = 3;
    const SCOPE_PROCESS: c_int = 0;
    const SCOPE_THREAD: c_int = 1;
    const MATERIALIZE_OFF: c_int = 1;
    const MATERIALIZE_ON: c_int = 2;

    #[allow(unsafe_code)]
    unsafe extern "C" {
        fn setiopolicy_np(iotype: c_int, scope: c_int, policy: c_int) -> c_int;
    }

    #[allow(unsafe_code)]
    fn set_downloads(scope: c_int, on: bool) -> c_int {
        unsafe { setiopolicy_np(MATERIALIZE_DATALESS_FILES, scope, if on { MATERIALIZE_ON } else { MATERIALIZE_OFF }) }
    }

    pub fn set_thread_downloads(on: bool) {
        if set_downloads(SCOPE_THREAD, on) != 0 {
            tracing::warn!("The system did not take the cloud download policy of a thread.");
        }
    }

    pub fn refuse_process_downloads() -> std::io::Result<()> {
        if set_downloads(SCOPE_PROCESS, false) == 0 { Ok(()) } else { Err(std::io::Error::last_os_error()) }
    }

    pub fn is_online_only(path: &Path) -> bool {
        use std::os::macos::fs::MetadataExt;
        let blocked = |read: std::io::Result<std::fs::Metadata>| match read {
            Ok(meta) => meta.st_flags() & SF_DATALESS != 0,
            Err(error) => error.raw_os_error() == Some(EDEADLK),
        };
        blocked(std::fs::symlink_metadata(path)) || blocked(std::fs::metadata(path))
    }

    fn read(path: &Path) -> Result<(), String> {
        let read = if path.is_dir() {
            std::fs::read_dir(path).map(|entries| entries.for_each(drop))
        } else {
            std::fs::File::open(path).and_then(|mut file| std::io::copy(&mut file, &mut std::io::sink())).map(drop)
        };
        read.map_err(|error| error.to_string())
    }

    fn coordinated_read(url: &NSURL, path: &Path) -> Result<(), String> {
        let outcome = RefCell::new(None);
        let reader = |_: NonNull<NSURL>| {
            outcome.replace(Some(read(path)));
        };
        let block = block2::StackBlock::new(reader);
        let mut refused: Option<Retained<NSError>> = None;
        NSFileCoordinator::new().coordinateReadingItemAtURL_options_error_byAccessor(
            url,
            NSFileCoordinatorReadingOptions::empty(),
            Some(&mut refused),
            &block,
        );
        if let Some(error) = refused {
            return Err(error.localizedDescription().to_string());
        }
        outcome.take().unwrap_or_else(|| Err("The system did not open the file.".to_string()))
    }

    pub fn download(path: &Path) -> Result<(), String> {
        let path = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
        if path.is_dir() {
            return read(&path);
        }
        autoreleasepool(|_| {
            let url = NSURL::fileURLWithPath(&NSString::from_str(&path.to_string_lossy()));
            let manager = NSFileManager::defaultManager();
            if manager.isUbiquitousItemAtURL(&url)
                && let Err(error) = manager.startDownloadingUbiquitousItemAtURL_error(&url)
            {
                tracing::warn!(path = %path.display(), error = %error.localizedDescription(), "iCloud did not start a download.");
            }
            coordinated_read(&url, &path)
        })
    }
}

#[cfg(not(target_os = "macos"))]
pub(crate) mod platform {
    use std::path::Path;

    pub fn set_thread_downloads(_on: bool) {}

    pub fn is_online_only(_path: &Path) -> bool {
        false
    }

    pub fn download(_path: &Path) -> Result<(), String> {
        Ok(())
    }
}

#[cfg(test)]
#[path = "cloud_config_tests.rs"]
mod tests;
