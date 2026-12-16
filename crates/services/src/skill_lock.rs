//! Skill install writes over `.codebot/skills-lock.json` (`skill-marketplace-service.ts`): install a resolved skill
//! (`writeResolvedEffect`), remove it (`removeInstalledEffect`), enable or disable it (`changeEnabledEffect`), and the
//! chat tag listing (`listInstalledForChatTags`). File based only: the download, the install receipt request and the
//! agent runtime refresh stay with the caller.
//!
//! Each write holds a lock for its workspace while it runs (the TypeScript service serializes per agent). The lock file
//! is written again with the key order and number text of `JSON.stringify(lock, null, 2)`, so unknown keys and the
//! other entries keep their bytes.
//!
//! Deliberate difference: a lock entry whose slug or pack folder is not one plain folder name is refused with the
//! "record is invalid" text before any file is touched. The TypeScript code would join such a name into a path and
//! could remove folders outside the skill folders.
use crate::fsutil::{self, create_dir_private, remove_all, remove_retrying};
use crate::skill_install::{self as install, LOCK_INVALID, LockEntry, SKILL_FOLDER, SkillsLock};
use crate::skill_source::{is_runtime_cache_file, quoted_skill_markdown};
use crate::skill_state::{self, LocalSkillLibrary, MANAGED_SKILL_SLUGS};
use crate::{ServiceError, js, js_len};
use codebot_catalog::skills as catalog;
use regex::Regex;
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::io::ErrorKind;
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex, PoisonError};
use std::time::Duration;

/// The English source texts of `error.skill.*` that these operations use.
pub mod text {
    pub const BUNDLE_MISMATCH: &str = "The downloaded skill did not match its signed catalog record.";
    pub const METADATA_MISMATCH: &str = "The downloaded skill metadata does not match the catalog.";
    pub const FOLDER_TAKEN: &str = "Another installed skill uses this folder name.";
    pub const REPLACE_MODIFIED: &str = "This skill has local changes. Confirm replacement to continue.";
    /// The renderer matches the start of this text (`UPDATE_CHANGED` in `marketplace-controller.ts`). The JSON after it
    /// is `{ "skillId", "name", "added": [..], "changed": [..], "removed": [..], "scripts": [..] }`.
    pub const UPDATE_CHANGED: &str = "UPDATE_CHANGED:";
    pub const REMOVE_MODIFIED: &str = "This skill has local changes. Confirm removal to delete them.";
    pub const NOT_FOUND: &str = "Skill not found.";
    pub const DISABLE_MODIFIED: &str = "This skill has local changes. Save or reconcile both provider copies before disabling it.";
    pub const DISABLE_NEEDS_REPAIR: &str = "This skill needs repair before it can be disabled.";
    pub const ENABLE_NEEDS_REPAIR: &str = "This skill needs repair before it can be enabled.";
    pub const PROVIDER_FOLDER_OCCUPIED: &str =
        "This skill's provider folder is occupied. Move or reconcile its files before enabling it.";
    pub const INSTALL_PATH_SYMLINK: &str = "Skill installation paths cannot contain symbolic links.";
    pub const SYMLINKS: &str = "Skill packages cannot contain symbolic links.";
    pub const UNSAFE_PATH: &str = "Unsafe skill path.";

    pub fn too_many_skills(limit: usize) -> String {
        format!("An agent can have up to {limit} skills.")
    }
    pub fn own_skill_exists(slug: &str) -> String {
        format!(
            "This agent already has its own skill named {slug}. Ask the agent to rename or delete that skill, then add this skill again."
        )
    }
    pub fn managed_slug(slug: &str) -> String {
        format!("CodeBot gives every agent its own {slug} skill. Give this skill a different name.")
    }
}

/// `INPUT_LIMITS.agentSkills`: the most skills one agent can have installed.
pub const AGENT_SKILLS_LIMIT: usize = 32;
const HELD_SKILL_FOLDER_WAITS_MS: [u64; 7] = [10, 50, 100, 250, 500, 1000, 1000];

fn fail(message: impl Into<String>) -> ServiceError {
    ServiceError::failed(message)
}

// ---- GitHub skill ids (`ipc-github-skills.ts`) ------------------------------------------------------------------------

pub const GITHUB_SKILL_ID_PREFIX: &str = "github:";
const GITHUB_SKILL_ID_MAX_LENGTH: usize = 256;
// `.` of a JS regex stops at line ends; `[^/]` and `[^@]` do not.
static GITHUB_ID: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^([^/]+)/([^@]+)@([0-9a-f]{40}):([^\n\r\x{2028}\x{2029}]*)$").expect("regex"));
static GITHUB_OWNER: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[A-Za-z0-9](?:[A-Za-z0-9-]{0,38})$").expect("regex"));
static GITHUB_REPO: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[A-Za-z0-9._-]{1,100}$").expect("regex"));

pub fn is_github_skill_id(id: &str) -> bool {
    id.starts_with(GITHUB_SKILL_ID_PREFIX)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GithubAddress {
    pub owner: String,
    pub repo: String,
    pub commit: String,
    pub path: String,
}

fn is_github_skill_path(path: &str) -> bool {
    path.is_empty() || path.split('/').all(|part| !part.is_empty() && part != "." && part != ".." && !part.contains('\\'))
}

/// `parseGithubSkillId(id)`.
pub fn parse_github_skill_id(id: &str) -> Option<GithubAddress> {
    if !is_github_skill_id(id) || js_len(id) > GITHUB_SKILL_ID_MAX_LENGTH {
        return None;
    }
    let found = GITHUB_ID.captures(&id[GITHUB_SKILL_ID_PREFIX.len()..])?;
    let address = GithubAddress { owner: found[1].to_owned(), repo: found[2].to_owned(), commit: found[3].to_owned(), path: found[4].to_owned() };
    (GITHUB_OWNER.is_match(&address.owner) && GITHUB_REPO.is_match(&address.repo) && is_github_skill_path(&address.path)).then_some(address)
}

/// `isOtherGithubCommit(id, other)`: the same repository folder at another commit.
pub fn is_other_github_commit(id: &str, other: &str) -> bool {
    if id == other {
        return false;
    }
    match (parse_github_skill_id(id), parse_github_skill_id(other)) {
        // Owner and repo are ASCII (the patterns above), so this is `toLowerCase()` equality.
        (Some(a), Some(b)) => a.owner.eq_ignore_ascii_case(&b.owner) && a.repo.eq_ignore_ascii_case(&b.repo) && a.path == b.path,
        _ => false,
    }
}

// ---- the lock document ----------------------------------------------------------------------------------------------

/// The lock as read: the whole JSON value in file order (for writing it back) and the checked entries.
struct LockDocument {
    value: Value,
    lock: SkillsLock,
}

impl LockDocument {
    fn read(workspace: &Path) -> Result<Self, ServiceError> {
        match std::fs::read(install::lock_path(workspace)) {
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(Self { value: json!({ "version": 1, "skills": {} }), lock: SkillsLock::default() }),
            Err(error) => Err(error.into()),
            Ok(bytes) => {
                let text = String::from_utf8_lossy(&bytes);
                let lock = install::parse_lock(&text)?;
                let value = serde_json::from_str(&text).map_err(|e| fail(e.to_string()))?;
                Ok(Self { value, lock })
            }
        }
    }

    /// `lock.skills[key]`.
    fn entry(&self, key: &str) -> Option<&LockEntry> {
        self.lock.skills.iter().find(|(k, _)| k == key).map(|(_, entry)| entry)
    }

    fn raw_entry(&self, key: &str) -> Option<&Map<String, Value>> {
        self.value.get("skills")?.get(key)?.as_object()
    }

    fn skills_mut(&mut self) -> Result<&mut Map<String, Value>, ServiceError> {
        self.value.get_mut("skills").and_then(Value::as_object_mut).ok_or_else(|| fail(LOCK_INVALID))
    }

    /// `writeLock(workspace, lock)`: `JSON.stringify(lock, null, 2)` plus a line end, written atomically.
    fn write(&self, workspace: &Path) -> Result<(), ServiceError> {
        let content = format!("{}\n", js::stringify_pretty(&self.value));
        fsutil::write_atomically(&install::lock_path(workspace), &content, true).map_err(ServiceError::from)
    }
}

/// True for a name that joins as exactly one folder (`a-b`, not `..`, `x/y` or `C:`).
fn is_plain_folder_name(name: &str) -> bool {
    !name.is_empty()
        && !name.contains(['/', '\\', '\0'])
        && matches!(Path::new(name).components().collect::<Vec<_>>().as_slice(), [Component::Normal(part)] if *part == std::ffi::OsStr::new(name))
}

fn check_entry_folders(entry: &LockEntry) -> Result<(), ServiceError> {
    if entry.all_folders().iter().all(|folder| is_plain_folder_name(folder)) { Ok(()) } else { Err(fail(LOCK_INVALID)) }
}

// ---- one write at a time per workspace ---------------------------------------------------------------------------------

static WORKSPACE_GATES: LazyLock<Mutex<HashMap<PathBuf, Arc<Mutex<()>>>>> = LazyLock::new(|| Mutex::new(HashMap::new()));

/// Runs `operation` while no other write of the same folder runs (`serialize(agentId, operation)` of the skill service,
/// the `#writes` semaphore of the local skill library).
pub(crate) fn serialized<T>(folder: &Path, operation: impl FnOnce() -> T) -> T {
    let key = fsutil::resolve(folder);
    // Copies of a gate are made and dropped only while the map is locked, so the count below is exact.
    let gate = Arc::clone(WORKSPACE_GATES.lock().unwrap_or_else(PoisonError::into_inner).entry(key.clone()).or_default());
    let result = {
        let _held = gate.lock().unwrap_or_else(PoisonError::into_inner);
        operation()
    };
    let mut gates = WORKSPACE_GATES.lock().unwrap_or_else(PoisonError::into_inner);
    drop(gate);
    // Only the map holds the gate: nobody runs or waits, so it goes.
    if gates.get(&key).is_some_and(|gate| Arc::strong_count(gate) == 1) {
        gates.remove(&key);
    }
    result
}

// ---- files of a bundle, in the order the TypeScript code sees them -----------------------------------------------------

/// File bytes in the key order of the JS object `readSkillArchive` returns.
type OrderedFiles = Vec<(String, Vec<u8>)>;
/// A folder name and its files (`Map<string, Record<string, T>>` of `skillFolders`).
type Folders<T> = Vec<(String, Vec<(String, T)>)>;

pub(crate) struct OrderedArchive {
    pub files: OrderedFiles,
    pub executable: BTreeSet<String>,
}

/// `readSkillArchive(bytes)` with the files in the key order of the JS object it returns (`order` of the catalog
/// reader: central directory order, one wrapper folder stripped, array-index names first).
pub(crate) fn ordered_archive(bytes: &[u8]) -> Result<OrderedArchive, ServiceError> {
    let archive = catalog::read_skill_archive(bytes).map_err(|e| fail(e.message))?;
    let files = archive.order.iter().filter_map(|name| archive.files.get(name).map(|data| (name.clone(), data.clone()))).collect();
    Ok(OrderedArchive { files, executable: archive.executable })
}

static CHILD_SKILL_FILE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^skills/([^/]+)/SKILL\.md$").expect("regex"));

/// `packChildren(slug, files)`: the child skill folders of a pack, sorted.
fn pack_children<'a>(slug: &str, names: impl Iterator<Item = &'a String>) -> Vec<String> {
    let prefix = format!("{slug}-");
    let mut children: Vec<String> = names
        .filter_map(|path| CHILD_SKILL_FILE.captures(path).map(|c| c[1].to_owned()))
        .filter(|child| child.starts_with(&prefix) && SKILL_FOLDER.is_match(child))
        .collect();
    children.sort_by(|a, b| a.encode_utf16().cmp(b.encode_utf16()));
    children
}

/// `skillFolders(slug, files, children)`: files grouped by the folder they are installed in, the skill's own first.
fn skill_folders_ordered<T: Clone>(slug: &str, files: &[(String, T)], children: &[String]) -> Folders<T> {
    let mut folders: Folders<T> = vec![(slug.to_owned(), Vec::new())];
    for (path, value) in files {
        let parts: Vec<&str> = path.split('/').collect();
        let child = parts.get(1).copied().unwrap_or("");
        let nested = parts[0] == "skills" && children.iter().any(|c| c == child);
        let folder = if nested { child } else { slug };
        let key = if nested { parts[2.min(parts.len())..].join("/") } else { path.clone() };
        let index = match folders.iter().position(|(name, _)| name == folder) {
            Some(index) => index,
            None => {
                folders.push((folder.to_owned(), Vec::new()));
                folders.len() - 1
            }
        };
        let bucket = &mut folders[index].1;
        match bucket.iter_mut().find(|(name, _)| *name == key) {
            Some(slot) => slot.1 = value.clone(),
            None => bucket.push((key, value.clone())),
        }
    }
    folders
}

fn file_hashes(files: &[(String, Vec<u8>)]) -> Vec<(String, String)> {
    files.iter().map(|(name, bytes)| (name.clone(), install::sha256_hex(bytes))).collect()
}

const SCRIPT_EXTENSIONS: [&str; 14] =
    ["sh", "bash", "zsh", "py", "js", "mjs", "cjs", "ts", "tsx", "jsx", "rb", "pl", "ps1", "bat"];

/// The files that an update adds, changes or removes against the installed files, and which of the added or
/// changed files are scripts (or executable files).
struct UpdateChanges {
    added: Vec<String>,
    changed: Vec<String>,
    removed: Vec<String>,
    scripts: Vec<String>,
}

impl UpdateChanges {
    fn is_empty(&self) -> bool {
        self.added.is_empty() && self.changed.is_empty() && self.removed.is_empty()
    }

    fn to_json(&self, skill_id: &str, name: &str) -> String {
        json!({ "skillId": skill_id, "name": name, "added": self.added, "changed": self.changed, "removed": self.removed, "scripts": self.scripts }).to_string()
    }
}

fn update_changes(existing: &LockEntry, archive: &OrderedArchive) -> UpdateChanges {
    let mut change = UpdateChanges { added: Vec::new(), changed: Vec::new(), removed: Vec::new(), scripts: Vec::new() };
    for (name, bytes) in &archive.files {
        let old = existing.files.get(name).map(String::as_str);
        if old == Some(install::sha256_hex(bytes).as_str()) {
            continue;
        }
        if old.is_none() { change.added.push(name.clone()) } else { change.changed.push(name.clone()) }
        let extension = name.rsplit('.').next().map(str::to_ascii_lowercase).unwrap_or_default();
        if archive.executable.contains(name) || (name.contains('.') && SCRIPT_EXTENSIONS.contains(&extension.as_str())) {
            change.scripts.push(name.clone());
        }
    }
    change.removed = existing.files.keys().filter(|name| !archive.files.iter().any(|(file, _)| file == *name)).cloned().collect();
    change
}

fn hashed_folders(folders: &Folders<Vec<u8>>) -> Folders<String> {
    folders.iter().map(|(name, files)| (name.clone(), file_hashes(files))).collect()
}

fn folder_of<'a, T>(folders: &'a Folders<T>, name: &str) -> Option<&'a Vec<(String, T)>> {
    folders.iter().find(|(folder, _)| folder == name).map(|(_, files)| files)
}

// ---- checks ------------------------------------------------------------------------------------------------------------

fn path_exists(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok()
}

/// `assertWorkspaceRoot(workspace)`: a workspace that is a link must point at a folder.
fn assert_workspace_root(workspace: &Path) -> Result<(), ServiceError> {
    match std::fs::symlink_metadata(workspace) {
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error.into()),
        Ok(meta) if !meta.file_type().is_symlink() => Ok(()),
        Ok(_) => match std::fs::metadata(workspace) {
            Ok(target) if target.is_dir() => Ok(()),
            _ => Err(fail(text::INSTALL_PATH_SYMLINK)),
        },
    }
}

/// `assertSkillPaths(workspace, slug)`: no link on the way to the two provider folders, the disabled folder and the lock.
fn assert_skill_paths(workspace: &Path, slug: &str) -> Result<(), ServiceError> {
    let root = fsutil::resolve(workspace);
    assert_workspace_root(&root)?;
    let [agents, claude] = skill_state::MANAGED_SKILL_FOLDERS;
    let targets: [Vec<&str>; 4] = [
        agents.split('/').chain([slug]).collect(),
        claude.split('/').chain([slug]).collect(),
        vec![".codebot", "skills-disabled", slug],
        vec![".codebot", "skills-lock.json"],
    ];
    for parts in targets {
        let mut current = root.clone();
        for part in parts {
            current.push(part);
            match std::fs::symlink_metadata(&current) {
                Err(error) if error.kind() == ErrorKind::NotFound => break,
                Err(error) => return Err(error.into()),
                Ok(meta) if meta.file_type().is_symlink() => return Err(fail(text::INSTALL_PATH_SYMLINK)),
                Ok(_) => {}
            }
        }
    }
    Ok(())
}

/// `copyHas(target, files)`: the copy holds exactly these files (a SKILL.md may differ only by quoted frontmatter).
fn copy_has(target: &Path, hashes: &[(String, String)]) -> bool {
    let expected: BTreeMap<String, String> = hashes.iter().cloned().collect();
    if install::has_unexpected_files(target, target, &expected).unwrap_or(true) {
        return false;
    }
    for (name, hash) in hashes {
        if is_runtime_cache_file(name) {
            continue;
        }
        let Ok(bytes) = std::fs::read(target.join(name)) else { return false };
        if install::sha256_hex(&bytes) == *hash {
            continue;
        }
        if name != "SKILL.md" {
            return false;
        }
        match quoted_skill_markdown(&bytes) {
            Ok(Some(quoted)) if install::sha256_hex(&quoted) == *hash => {}
            _ => return false,
        }
    }
    true
}

/// `onlyNewFiles(workspace, entry, accepted)`: every copy of the entry equals the locked files or one accepted set.
fn only_new_files(workspace: &Path, entry: &LockEntry, accepted: &[Folders<String>]) -> bool {
    let children = entry.folders.clone().unwrap_or_default();
    for (folder, files) in install::skill_folders(&entry.slug, &entry.files, &children) {
        let own: Vec<(String, String)> = files.into_iter().collect();
        let mut sets = vec![own];
        sets.extend(accepted.iter().filter_map(|folders| folder_of(folders, &folder).cloned()));
        let roots = if entry.is_enabled() { install::target_directories(workspace, &folder).to_vec() } else { vec![install::disabled_directory(workspace, &folder)] };
        for target in roots {
            if path_exists(&target) && !sets.iter().any(|hashes| copy_has(&target, hashes)) {
                return false;
            }
        }
    }
    true
}

/// `savedRevisionFolders(detail)`: the folders of the other saved revisions of a local skill.
fn saved_revision_folders(library: Option<&LocalSkillLibrary>, detail: &ResolvedSkill) -> Vec<Folders<String>> {
    let Some(library) = library else { return Vec::new() };
    if !detail.id.starts_with("local-skill-") {
        return Vec::new();
    }
    let Ok(revisions) = library.revisions(&detail.id) else { return Vec::new() };
    revisions
        .into_iter()
        .filter(|revision| *revision as f64 != detail.version_f64())
        .filter_map(|revision| {
            let bundle = library.bundle(&detail.id, revision as i64).ok()?;
            let archive = ordered_archive(&bundle).ok()?;
            let children = pack_children(&detail.slug, archive.files.iter().map(|(name, _)| name));
            Some(hashed_folders(&skill_folders_ordered(&detail.slug, &archive.files, &children)))
        })
        .collect()
}

// ---- folder writes -----------------------------------------------------------------------------------------------------

/// What the folder writes need from the system. Tests replace it to play a Windows "held" folder on any system.
pub(crate) trait FolderOps {
    fn held(&self, error: &std::io::Error) -> bool;
    fn rename(&self, from: &Path, to: &Path) -> std::io::Result<()>;
    fn sleep(&self, ms: u64);
}

pub(crate) struct SystemOps;

impl FolderOps for SystemOps {
    fn held(&self, error: &std::io::Error) -> bool {
        fsutil::is_held_target_error(error)
    }
    fn rename(&self, from: &Path, to: &Path) -> std::io::Result<()> {
        std::fs::rename(from, to)
    }
    fn sleep(&self, ms: u64) {
        std::thread::sleep(Duration::from_millis(ms));
    }
}

/// The files of one skill folder: bytes in order, plus the names that are executable.
#[derive(Clone, Debug, Default)]
pub(crate) struct FolderContent {
    pub files: OrderedFiles,
    pub executable: BTreeSet<String>,
}

pub(crate) struct FolderWrite {
    pub target: PathBuf,
    pub content: FolderContent,
}

/// `renameSkillFolder(from, to)`: a held folder is tried again after 10 ms to 1 s (Windows).
fn rename_skill_folder(ops: &dyn FolderOps, from: &Path, to: &Path) -> std::io::Result<()> {
    let mut attempt = 0;
    loop {
        match ops.rename(from, to) {
            Ok(()) => return Ok(()),
            Err(error) => match HELD_SKILL_FOLDER_WAITS_MS.get(attempt) {
                Some(ms) if ops.held(&error) => ops.sleep(*ms),
                _ => return Err(error),
            },
        }
        attempt += 1;
    }
}

/// `${path}${suffix}`: a sibling name next to `path`.
fn with_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.file_name().map(|n| n.to_os_string()).unwrap_or_default();
    name.push(suffix);
    path.with_file_name(name)
}

/// `writeFiles(root, files, executable)`: each file under `root` (mode 0700 when executable, else 0600).
fn write_files(root: &Path, content: &FolderContent) -> Result<(), ServiceError> {
    let base = fsutil::resolve(root);
    for (name, bytes) in &content.files {
        let path = fsutil::normalize(&base.join(name));
        if !path.starts_with(&base) || path == base {
            return Err(fail(text::UNSAFE_PATH));
        }
        if let Some(parent) = path.parent() {
            create_dir_private(parent)?;
        }
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(if content.executable.contains(name) { 0o700 } else { 0o600 });
        }
        use std::io::Write;
        options.open(&path)?.write_all(bytes)?;
    }
    Ok(())
}

/// `readSkillFiles(root)`: every file below `root` (no links; cache folders skipped).
pub(crate) fn read_skill_files(root: &Path) -> Result<FolderContent, ServiceError> {
    fn visit(root: &Path, directory: &Path, content: &mut FolderContent) -> Result<(), ServiceError> {
        for entry in std::fs::read_dir(directory)? {
            let entry = entry?;
            let path = entry.path();
            let kind = entry.file_type()?;
            if kind.is_symlink() {
                return Err(fail(text::SYMLINKS));
            }
            if kind.is_dir() {
                if !catalog::is_runtime_cache_folder(&entry.file_name().to_string_lossy()) {
                    visit(root, &path, content)?;
                }
            } else if kind.is_file() {
                let name = path.strip_prefix(root).unwrap_or(&path).to_string_lossy().replace('\\', "/");
                content.files.push((name.clone(), std::fs::read(&path)?));
                if is_executable(&std::fs::symlink_metadata(&path)?) {
                    content.executable.insert(name);
                }
            }
        }
        Ok(())
    }
    let mut content = FolderContent::default();
    visit(root, root, &mut content)?;
    Ok(content)
}

#[cfg(unix)]
fn is_executable(meta: &std::fs::Metadata) -> bool {
    use std::os::unix::fs::PermissionsExt;
    meta.permissions().mode() & 0o111 != 0
}

#[cfg(not(unix))]
fn is_executable(_meta: &std::fs::Metadata) -> bool {
    false
}

/// `overwriteSkillFolder(root, content)`: remove what the content does not hold, then write its files in place.
fn overwrite_folder(root: &Path, content: &FolderContent) -> Result<(), ServiceError> {
    fn prune(root: &Path, directory: &Path, content: &FolderContent) -> Result<(), ServiceError> {
        for entry in std::fs::read_dir(directory)? {
            let entry = entry?;
            let path = entry.path();
            let name = path.strip_prefix(root).unwrap_or(&path).to_string_lossy().replace('\\', "/");
            if entry.file_type()?.is_dir() {
                if catalog::is_runtime_cache_folder(&entry.file_name().to_string_lossy()) {
                    continue;
                }
                let prefix = format!("{name}/");
                if content.files.iter().any(|(expected, _)| expected.starts_with(&prefix)) {
                    prune(root, &path, content)?;
                } else {
                    remove_retrying(&path, true)?;
                }
            } else if !content.files.iter().any(|(expected, _)| *expected == name) {
                remove_retrying(&path, false)?;
            }
        }
        Ok(())
    }
    prune(root, root, content)?;
    write_files(root, content)
}

/// `overwriteHeldSkillFolder(target, next, previous)`: on failure the previous files are put back.
fn overwrite_held_folder(target: &Path, next: &FolderContent, previous: &FolderContent) -> Result<(), ServiceError> {
    let written = overwrite_folder(target, next);
    if written.is_err() {
        let _ = overwrite_folder(target, previous);
    }
    written
}

struct Completed {
    target: PathBuf,
    backup: Option<PathBuf>,
    previous: Option<FolderContent>,
}

/// `replaceTargets(writes)`: each target is written to a stage folder and swapped in; the old copy is kept aside until
/// all targets are in place. On a failure the targets done so far get their old copies back.
pub(crate) fn replace_targets(ops: &dyn FolderOps, writes: &[FolderWrite]) -> Result<(), ServiceError> {
    let mut completed: Vec<Completed> = Vec::new();
    let outcome = (|| -> Result<(), ServiceError> {
        for write in writes {
            let target = &write.target;
            if let Some(parent) = target.parent() {
                create_dir_private(parent)?;
            }
            let stage = with_suffix(target, &format!(".codebot-stage-{}", uuid::Uuid::new_v4()));
            let backup = path_exists(target).then(|| with_suffix(target, &format!(".codebot-backup-{}", uuid::Uuid::new_v4())));
            let previous = (|| -> Result<Option<FolderContent>, ServiceError> {
                write_files(&stage, &write.content)?;
                if let Some(backup) = &backup
                    && let Err(set_aside) = rename_skill_folder(ops, target, backup)
                {
                    if !ops.held(&set_aside) {
                        return Err(set_aside.into());
                    }
                    let held = read_skill_files(target).map_err(|_| ServiceError::from(set_aside))?;
                    overwrite_held_folder(target, &write.content, &held)?;
                    let _ = remove_retrying(&stage, true);
                    return Ok(Some(held));
                }
                let moved = match rename_skill_folder(ops, &stage, target) {
                    Ok(()) => return Ok(None),
                    Err(moved) => moved,
                };
                if ops.held(&moved) && !path_exists(target) {
                    if write_files(target, &write.content).is_ok() {
                        let _ = remove_retrying(&stage, true);
                        return Ok(None);
                    }
                    let _ = remove_retrying(target, true);
                }
                if let Some(backup) = &backup {
                    rename_skill_folder(ops, backup, target)?;
                }
                Err(moved.into())
            })();
            let previous = match previous {
                Ok(previous) => previous,
                Err(error) => {
                    let _ = remove_retrying(&stage, true);
                    return Err(error);
                }
            };
            completed.push(match previous {
                Some(previous) => Completed { target: target.clone(), backup: None, previous: Some(previous) },
                None => Completed { target: target.clone(), backup, previous: None },
            });
        }
        Ok(())
    })();
    if let Err(failure) = outcome {
        for item in completed.iter().rev() {
            if let Some(previous) = &item.previous {
                let _ = overwrite_folder(&item.target, previous);
                continue;
            }
            remove_all(&item.target)?;
            if let Some(backup) = &item.backup {
                let _ = rename_skill_folder(ops, backup, &item.target);
            }
        }
        return Err(failure);
    }
    for item in &completed {
        if let Some(backup) = &item.backup {
            remove_all(backup)?;
        }
    }
    Ok(())
}

/// `removeFolder(workspace, folder, enabled)`: both provider copies (when enabled) and the disabled copy.
fn remove_folder(workspace: &Path, folder: &str, enabled: bool) -> Result<(), ServiceError> {
    let mut targets = if enabled { install::target_directories(workspace, folder).to_vec() } else { Vec::new() };
    targets.push(install::disabled_directory(workspace, folder));
    for target in targets {
        remove_all(&target)?;
    }
    Ok(())
}

// ---- install ---------------------------------------------------------------------------------------------------------

/// The parts of a `MarketplaceSkillDetail` an install needs.
#[derive(Debug, Clone)]
pub struct ResolvedSkill {
    pub id: String,
    pub version_id: Option<String>,
    pub slug: String,
    pub name: String,
    pub version: serde_json::Number,
    pub bundle_sha256: String,
    pub description: Option<String>,
    /// "Verified by CodeBot": an update of such a skill needs no script confirmation.
    pub verified: bool,
}

impl ResolvedSkill {
    /// Reads the detail JSON (`id`, `slug`, `name`, `version`, `bundleSha256`; `versionId` and `description` optional).
    pub fn from_detail(detail: &Value) -> Result<Self, ServiceError> {
        let text = |name: &str| detail.get(name).and_then(Value::as_str).map(str::to_owned);
        let required = |name: &str| text(name).ok_or_else(|| ServiceError::invalid(format!("The skill detail needs {name}.")));
        let version = match detail.get("version") {
            Some(Value::Number(n)) => n.clone(),
            _ => return Err(ServiceError::invalid("The skill detail needs version.")),
        };
        Ok(Self {
            id: required("id")?,
            version_id: text("versionId"),
            slug: required("slug")?,
            name: required("name")?,
            version,
            bundle_sha256: required("bundleSha256")?,
            description: text("description"),
            verified: detail.get("verified").and_then(Value::as_bool).unwrap_or(false),
        })
    }

    fn version_f64(&self) -> f64 {
        self.version.as_f64().unwrap_or(0.0)
    }
}

pub struct InstallOptions<'a> {
    pub replace_modified: bool,
    /// The user saw the files that a community skill update changes (its scripts too) and confirmed them.
    pub accept_update: bool,
    /// The local skill library, for the saved revisions of a local skill (`savedRevisionFolders`).
    pub library: Option<&'a LocalSkillLibrary>,
    pub limit: usize,
}

#[derive(Debug, Clone)]
pub struct Installed {
    /// The `InstalledSkill` the install returns.
    pub skill: Value,
    /// The receipt id kept in the lock (the caller sends it with the install receipt of a catalog skill).
    pub receipt_id: String,
}

/// `installResolved(agent, detail, bundle, replaceModified)` without the receipt request and the runtime refresh.
pub fn install(workspace: &Path, detail: &ResolvedSkill, bundle: &[u8], options: &InstallOptions) -> Result<Installed, ServiceError> {
    install_with(&SystemOps, workspace, detail, bundle, options)
}

pub(crate) fn install_with(ops: &dyn FolderOps, workspace: &Path, detail: &ResolvedSkill, bundle: &[u8], options: &InstallOptions) -> Result<Installed, ServiceError> {
    serialized(workspace, || write_resolved(ops, workspace, detail, bundle, options))
}

fn write_resolved(ops: &dyn FolderOps, workspace: &Path, detail: &ResolvedSkill, bundle: &[u8], options: &InstallOptions) -> Result<Installed, ServiceError> {
    if install::sha256_hex(bundle) != detail.bundle_sha256 {
        return Err(fail(text::BUNDLE_MISMATCH));
    }
    let preview = catalog::inspect_archive(bundle).map_err(|e| fail(e.message))?;
    if preview.slug != detail.slug {
        return Err(fail(text::METADATA_MISMATCH));
    }
    let archive = ordered_archive(bundle)?;
    let children = pack_children(&detail.slug, archive.files.iter().map(|(name, _)| name));
    let folders = skill_folders_ordered(&detail.slug, &archive.files, &children);
    let executable_names: Vec<(String, ())> = archive.executable.iter().map(|name| (name.clone(), ())).collect();
    let executable_folders = skill_folders_ordered(&detail.slug, &executable_names, &children);
    for (folder, _) in &folders {
        assert_skill_paths(workspace, folder)?;
    }
    let mut document = LockDocument::read(workspace)?;
    let replaced_id = document.lock.skills.iter().map(|(key, _)| key).find(|key| is_other_github_commit(&detail.id, key)).cloned();
    let existing_key = if document.entry(&detail.id).is_some() { Some(detail.id.clone()) } else { replaced_id.clone() };
    let existing = existing_key.as_deref().and_then(|key| document.entry(key)).cloned();
    if let Some(existing) = &existing {
        check_entry_folders(existing)?;
    }
    let has_folder = |name: &str| folders.iter().any(|(folder, _)| folder == name);
    let taken = document.lock.skills.iter().any(|(_, entry)| {
        entry.skill_id != detail.id && Some(&entry.skill_id) != replaced_id.as_ref() && entry.all_folders().iter().any(|folder| has_folder(folder))
    });
    if taken {
        return Err(fail(text::FOLDER_TAKEN));
    }
    if existing.is_none() && document.lock.skills.len() >= options.limit {
        return Err(fail(text::too_many_skills(options.limit)));
    }
    if let Some(existing) = &existing
        && !options.accept_update
        && !detail.verified
        && !detail.id.starts_with("local-skill-")
        && !is_github_skill_id(&detail.id)
    {
        let change = update_changes(existing, &archive);
        if !change.is_empty() {
            return Err(fail(format!("{}{}", text::UPDATE_CHANGED, change.to_json(&detail.id, &detail.name))));
        }
    }
    if let Some(existing) = &existing
        && install::installed_state(workspace, existing) == "modified"
        && !options.replace_modified
    {
        let incoming = vec![hashed_folders(&folders)];
        if !only_new_files(workspace, existing, &incoming) {
            let mut accepted = incoming;
            accepted.extend(saved_revision_folders(options.library, detail));
            if !only_new_files(workspace, existing, &accepted) {
                return Err(fail(text::REPLACE_MODIFIED));
            }
        }
    }
    let owned: BTreeSet<String> = document.lock.skills.iter().flat_map(|(_, entry)| entry.all_folders()).collect();
    for (folder, files) in &folders {
        if owned.contains(folder) {
            continue;
        }
        if MANAGED_SKILL_SLUGS.contains(&folder.as_str()) {
            return Err(fail(text::managed_slug(folder)));
        }
        if path_exists(&install::disabled_directory(workspace, folder)) {
            return Err(fail(text::own_skill_exists(folder)));
        }
        let hashes = file_hashes(files);
        for target in install::target_directories(workspace, folder) {
            if path_exists(&target) && !copy_has(&target, &hashes) {
                return Err(fail(text::own_skill_exists(folder)));
            }
        }
    }
    let receipt_id = existing_key
        .as_deref()
        .and_then(|key| document.raw_entry(key))
        .and_then(|entry| entry.get("receiptId"))
        .and_then(Value::as_str)
        .map_or_else(|| uuid::Uuid::new_v4().to_string(), str::to_owned);
    let stay_disabled = existing.as_ref().is_some_and(|entry| entry.enabled == Some(false));
    let mut writes = Vec::new();
    for (folder, files) in &folders {
        let executable: BTreeSet<String> = folder_of(&executable_folders, folder).map(|names| names.iter().map(|(name, ())| name.clone()).collect()).unwrap_or_default();
        let roots = if stay_disabled { vec![install::disabled_directory(workspace, folder)] } else { install::target_directories(workspace, folder).to_vec() };
        for target in roots {
            writes.push(FolderWrite { target, content: FolderContent { files: files.clone(), executable: executable.clone() } });
        }
    }
    replace_targets(ops, &writes)?;
    if let Some(existing) = &existing {
        for folder in existing.all_folders() {
            if !has_folder(&folder) {
                remove_folder(workspace, &folder, !stay_disabled)?;
            }
        }
    }
    let hashes: Vec<(String, String)> = file_hashes(&archive.files);
    let mut entry = Map::new();
    entry.insert("skillId".into(), json!(detail.id));
    if let Some(version_id) = &detail.version_id {
        entry.insert("versionId".into(), json!(version_id));
    }
    entry.insert("slug".into(), json!(detail.slug));
    entry.insert("name".into(), json!(detail.name));
    entry.insert("version".into(), Value::Number(detail.version.clone()));
    entry.insert("bundleSha256".into(), json!(detail.bundle_sha256));
    entry.insert("receiptId".into(), json!(receipt_id));
    entry.insert("files".into(), Value::Object(hashes.iter().map(|(name, hash)| (name.clone(), json!(hash))).collect()));
    if let Some(description) = &detail.description {
        entry.insert("description".into(), json!(description));
    }
    if stay_disabled {
        entry.insert("enabled".into(), json!(false));
    }
    if !children.is_empty() {
        entry.insert("folders".into(), json!(children));
    }
    let skills = document.skills_mut()?;
    if let Some(replaced) = &replaced_id {
        skills.shift_remove(replaced);
    }
    skills.insert(detail.id.clone(), Value::Object(entry));
    document.write(workspace)?;
    let written = LockEntry {
        skill_id: detail.id.clone(),
        slug: detail.slug.clone(),
        name: detail.name.clone(),
        version: detail.version.clone(),
        files: hashes.into_iter().collect(),
        enabled: stay_disabled.then_some(false),
        description: detail.description.clone(),
        folders: (!children.is_empty()).then_some(children),
    };
    Ok(Installed { skill: install::to_installed_skill(&written, detail.version_f64(), "installed", detail.description.clone()), receipt_id })
}

// ---- uninstall and enable / disable ------------------------------------------------------------------------------------

/// `uninstall({ agentId, skillId, removeModified })` without the runtime refresh. An unknown id does nothing and gives
/// false (the TypeScript service then skips the refresh too); true when the skill was removed.
pub fn uninstall(workspace: &Path, skill_id: &str, remove_modified: bool) -> Result<bool, ServiceError> {
    serialized(workspace, || {
        let mut document = LockDocument::read(workspace)?;
        let Some(entry) = document.entry(skill_id).cloned() else { return Ok(false) };
        check_entry_folders(&entry)?;
        for folder in entry.all_folders() {
            assert_skill_paths(workspace, &folder)?;
        }
        if install::installed_state(workspace, &entry) == "modified" && !remove_modified {
            return Err(fail(text::REMOVE_MODIFIED));
        }
        for folder in entry.all_folders() {
            remove_folder(workspace, &folder, entry.is_enabled())?;
        }
        document.skills_mut()?.shift_remove(skill_id);
        document.write(workspace)?;
        Ok(true)
    })
}

/// What `set_enabled` did.
#[derive(Debug, Clone)]
pub struct EnabledChange {
    /// The `InstalledSkill` after the change.
    pub skill: Value,
    /// False when the skill already had the asked state: nothing was written (the TypeScript service then skips the
    /// runtime refresh).
    pub changed: bool,
}

/// `setEnabled({ agentId, skillId, enabled })` without the runtime refresh: moves the copies to or from
/// `.codebot/skills-disabled` and returns the `InstalledSkill`.
pub fn set_enabled(workspace: &Path, skill_id: &str, enabled: bool) -> Result<EnabledChange, ServiceError> {
    set_enabled_with(&SystemOps, workspace, skill_id, enabled)
}

pub(crate) fn set_enabled_with(ops: &dyn FolderOps, workspace: &Path, skill_id: &str, enabled: bool) -> Result<EnabledChange, ServiceError> {
    serialized(workspace, || change_enabled(ops, workspace, skill_id, enabled))
}

fn installed_value(workspace: &Path, entry: &LockEntry) -> Value {
    install::to_installed_skill(entry, entry.version_f64(), install::installed_state(workspace, entry), install::installed_description(workspace, entry))
}

fn change_enabled(ops: &dyn FolderOps, workspace: &Path, skill_id: &str, enabled: bool) -> Result<EnabledChange, ServiceError> {
    let mut document = LockDocument::read(workspace)?;
    let Some(mut entry) = document.entry(skill_id).cloned() else { return Err(fail(text::NOT_FOUND)) };
    check_entry_folders(&entry)?;
    let folders = entry.all_folders();
    for folder in &folders {
        assert_skill_paths(workspace, folder)?;
    }
    if entry.is_enabled() == enabled {
        return Ok(EnabledChange { skill: installed_value(workspace, &entry), changed: false });
    }
    if !enabled {
        match install::installed_state(workspace, &entry) {
            "modified" => return Err(fail(text::DISABLE_MODIFIED)),
            "needs-repair" => return Err(fail(text::DISABLE_NEEDS_REPAIR)),
            _ => {}
        }
    }
    if enabled {
        for folder in &folders {
            if !path_exists(&install::disabled_directory(workspace, folder)) {
                return Err(fail(text::ENABLE_NEEDS_REPAIR));
            }
            if install::target_directories(workspace, folder).iter().any(|target| path_exists(target)) {
                return Err(fail(text::PROVIDER_FOLDER_OCCUPIED));
            }
        }
        let mut writes = Vec::new();
        for folder in &folders {
            let content = read_skill_files(&install::disabled_directory(workspace, folder))?;
            for target in install::target_directories(workspace, folder) {
                writes.push(FolderWrite { target, content: content.clone() });
            }
        }
        replace_targets(ops, &writes)?;
        for folder in &folders {
            remove_all(&install::disabled_directory(workspace, folder))?;
        }
        entry.enabled = None;
    } else {
        let mut moves: Vec<(PathBuf, PathBuf)> = Vec::new();
        for folder in &folders {
            let [primary, fallback] = install::target_directories(workspace, folder);
            let stash = install::disabled_directory(workspace, folder);
            let source = if path_exists(&primary) { Some(primary) } else if path_exists(&fallback) { Some(fallback) } else { None };
            match source {
                Some(source) => moves.push((source, stash)),
                None if !path_exists(&stash) => return Err(fail(text::DISABLE_NEEDS_REPAIR)),
                None => {}
            }
        }
        let mut moved: Vec<&(PathBuf, PathBuf)> = Vec::new();
        let outcome = (|| -> Result<(), ServiceError> {
            for pair in &moves {
                let (source, stash) = pair;
                if let Some(parent) = stash.parent() {
                    create_dir_private(parent)?;
                }
                if path_exists(stash) {
                    remove_all(stash)?;
                }
                ops.rename(source, stash)?;
                moved.push(pair);
            }
            Ok(())
        })();
        if let Err(failure) = outcome {
            for (source, stash) in moved.into_iter().rev() {
                let _ = ops.rename(stash, source);
            }
            return Err(failure);
        }
        for folder in &folders {
            for target in install::target_directories(workspace, folder) {
                remove_all(&target)?;
            }
        }
        entry.enabled = Some(false);
    }
    let raw = document.skills_mut()?.get_mut(skill_id).and_then(Value::as_object_mut).ok_or_else(|| fail(LOCK_INVALID))?;
    if enabled {
        raw.shift_remove("enabled");
    } else {
        raw.insert("enabled".into(), json!(false));
    }
    document.write(workspace)?;
    Ok(EnabledChange { skill: installed_value(workspace, &entry), changed: true })
}

// ---- reads for chats ---------------------------------------------------------------------------------------------------

/// `listInstalledForChatTags(agentId, { problems })`: managed skills, folder skills (with problems only when asked),
/// enabled locked skills, then the home folder skills whose names are free; sorted by name.
pub fn list_for_chat_tags(workspace: &Path, provider: &catalog::FolderProvider, home: &Path, problems: bool) -> Result<Vec<Value>, ServiceError> {
    let lock = install::read_lock(workspace)?;
    let mut installed = skill_state::list_managed_for_chat(workspace, &provider.reads)?;
    let parents: BTreeSet<String> = lock.skills.iter().map(|(_, entry)| entry.slug.clone()).collect();
    for skill in catalog::list_folder_skills(workspace, provider, &parents) {
        if skill.problem.is_none() || problems {
            installed.push(serde_json::to_value(skill).map_err(|e| fail(e.to_string()))?);
        }
    }
    for (_, entry) in &lock.skills {
        if entry.enabled == Some(false) {
            continue;
        }
        installed.push(installed_value(workspace, entry));
    }
    let has_problem = |skill: &Value| skill.get("problem").and_then(Value::as_str).is_some_and(|p| !p.is_empty());
    let slug_of = |skill: &Value| skill["slug"].as_str().unwrap_or_default().to_owned();
    let usable: BTreeSet<String> = installed.iter().filter(|skill| !has_problem(skill)).map(slug_of).collect();
    let home_skills = catalog::list_home_folder_skills(home, &usable);
    let home_slugs: BTreeSet<String> = home_skills.iter().map(|skill| skill.slug.clone()).collect();
    let mut out: Vec<Value> = installed.into_iter().filter(|skill| !(has_problem(skill) && home_slugs.contains(&slug_of(skill)))).collect();
    for skill in home_skills {
        out.push(serde_json::to_value(skill).map_err(|e| fail(e.to_string()))?);
    }
    install::sort_by_name(&mut out);
    Ok(out)
}

/// The `skillId` of each lock entry whose newest version the caller looks up (all but GitHub skills), in lock order.
pub fn version_ids(workspace: &Path) -> Result<Vec<String>, ServiceError> {
    Ok(install::read_lock(workspace)?.skills.into_iter().map(|(_, entry)| entry.skill_id).filter(|id| !is_github_skill_id(id)).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn github_ids_follow_the_contract_rules() {
        let commit = "a".repeat(40);
        let id = format!("github:Owner/repo.x@{commit}:skills/one");
        let address = parse_github_skill_id(&id).expect("valid");
        assert_eq!((address.owner.as_str(), address.repo.as_str(), address.path.as_str()), ("Owner", "repo.x", "skills/one"));
        assert!(parse_github_skill_id(&format!("github:o/r@{commit}:")).is_some());
        for bad in [
            format!("github:o/r@{commit}:a//b"),
            format!("github:o/r@{commit}:a/../b"),
            format!("github:o/r@{commit}:a\\b"),
            format!("github:o/r@{commit}:a\nb"),
            format!("github:-o/r@{commit}:a"),
            format!("github:o/r@{}:a", "A".repeat(40)),
            format!("github:o/r@{commit}:{}", "x".repeat(250)),
            "skill-1".to_owned(),
        ] {
            assert!(parse_github_skill_id(&bad).is_none(), "{bad}");
        }
        let other = format!("github:owner/REPO.x@{}:skills/one", "b".repeat(40));
        assert!(is_other_github_commit(&id, &other));
        assert!(!is_other_github_commit(&id, &id));
        assert!(!is_other_github_commit(&id, &format!("github:owner/repo.x@{}:skills/two", "b".repeat(40))));
    }

    #[test]
    fn plain_folder_names_only() {
        for good in ["report-writer", "a", "x.y", "C"] {
            assert!(is_plain_folder_name(good), "{good}");
        }
        for bad in ["", ".", "..", "a/b", "a\\b", "../x", "/abs", "a\0b"] {
            assert!(!is_plain_folder_name(bad), "{bad}");
        }
    }

    #[test]
    fn pack_children_and_folders_keep_the_typescript_grouping() {
        let names: Vec<String> =
            ["SKILL.md", "skills/big-one/SKILL.md", "skills/big-one/a/b.txt", "skills/other/SKILL.md", "skills/big-Two/SKILL.md", "skills/big-one"]
                .iter()
                .map(|s| (*s).to_owned())
                .collect();
        let children = pack_children("big", names.iter());
        assert_eq!(children, vec!["big-one".to_owned()]);
        let files: Vec<(String, u8)> = names.iter().enumerate().map(|(i, n)| (n.clone(), i as u8)).collect();
        let folders = skill_folders_ordered("big", &files, &children);
        assert_eq!(folders[0].0, "big");
        assert_eq!(folders[0].1.iter().map(|(n, _)| n.as_str()).collect::<Vec<_>>(), vec!["SKILL.md", "skills/other/SKILL.md", "skills/big-Two/SKILL.md"]);
        assert_eq!(folders[1].0, "big-one");
        assert_eq!(folders[1].1.iter().map(|(n, _)| n.as_str()).collect::<Vec<_>>(), vec!["SKILL.md", "a/b.txt", ""]);
    }

    // ---- folder writes with a simulated Windows "held" folder -------------------------------------------------------

    type PathTest = Box<dyn Fn(&Path, &Path) -> bool + Send + Sync>;

    /// Renames that match `held` fail like a folder Windows holds open; renames that match `broken` fail for good.
    struct FakeOps {
        held: PathTest,
        broken: PathTest,
        sleeps: Mutex<Vec<u64>>,
    }

    impl FakeOps {
        fn new(held: impl Fn(&Path, &Path) -> bool + Send + Sync + 'static, broken: impl Fn(&Path, &Path) -> bool + Send + Sync + 'static) -> Self {
            Self { held: Box::new(held), broken: Box::new(broken), sleeps: Mutex::new(Vec::new()) }
        }
        fn sleeps(&self) -> Vec<u64> {
            self.sleeps.lock().expect("sleeps").clone()
        }
    }

    impl FolderOps for FakeOps {
        fn held(&self, error: &std::io::Error) -> bool {
            error.kind() == ErrorKind::ResourceBusy
        }
        fn rename(&self, from: &Path, to: &Path) -> std::io::Result<()> {
            if (self.held)(from, to) {
                return Err(std::io::Error::new(ErrorKind::ResourceBusy, "held"));
            }
            if (self.broken)(from, to) {
                return Err(std::io::Error::new(ErrorKind::PermissionDenied, "broken"));
            }
            std::fs::rename(from, to)
        }
        fn sleep(&self, ms: u64) {
            self.sleeps.lock().expect("sleeps").push(ms);
        }
    }

    fn is_stage(path: &Path) -> bool {
        path.file_name().is_some_and(|name| name.to_string_lossy().contains(".codebot-stage-"))
    }

    fn content(files: &[(&str, &str)]) -> FolderContent {
        FolderContent { files: files.iter().map(|(n, c)| ((*n).to_owned(), c.as_bytes().to_vec())).collect(), executable: BTreeSet::new() }
    }

    fn write_tree(root: &Path, files: &[(&str, &str)]) {
        for (name, text) in files {
            let path = root.join(name);
            std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
            std::fs::write(path, text).expect("write");
        }
    }

    /// Every file below `root` as `name -> text`, with `/` after folder names.
    fn read_tree(root: &Path) -> BTreeMap<String, String> {
        fn walk(root: &Path, dir: &Path, out: &mut BTreeMap<String, String>) {
            for entry in std::fs::read_dir(dir).expect("read_dir").map(|e| e.expect("entry")) {
                let path = entry.path();
                let name = path.strip_prefix(root).expect("inside").to_string_lossy().replace('\\', "/");
                if entry.file_type().expect("type").is_dir() {
                    out.insert(format!("{name}/"), String::new());
                    walk(root, &path, out);
                } else {
                    out.insert(name, std::fs::read_to_string(&path).expect("text"));
                }
            }
        }
        let mut out = BTreeMap::new();
        if root.exists() {
            walk(root, root, &mut out);
        }
        out
    }

    fn tree_of(files: &[(&str, &str)]) -> BTreeMap<String, String> {
        let mut out = BTreeMap::new();
        for (name, text) in files {
            let mut prefix = String::new();
            for part in name.split('/').collect::<Vec<_>>().split_last().expect("name").1 {
                prefix.push_str(part);
                prefix.push('/');
                out.insert(prefix.clone(), String::new());
            }
            out.insert((*name).to_owned(), (*text).to_owned());
        }
        out
    }

    #[test]
    fn held_target_is_overwritten_in_place_after_the_waits() {
        let dir = tempfile::tempdir().expect("tempdir");
        let skills = dir.path().join("skills");
        let target = skills.join("report");
        write_tree(&target, &[("a.txt", "old"), ("gone.txt", "x"), ("__pycache__/c.pyc", "cache"), ("deep/old.txt", "o")]);
        let held_target = target.clone();
        let ops = FakeOps::new(move |from, _| from == held_target, |_, _| false);
        replace_targets(&ops, &[FolderWrite { target: target.clone(), content: content(&[("a.txt", "new"), ("sub/b.txt", "b")]) }]).expect("replaced");
        let mut want = tree_of(&[("a.txt", "new"), ("sub/b.txt", "b"), ("__pycache__/c.pyc", "cache")]);
        want.retain(|name, _| name != "deep/");
        assert_eq!(read_tree(&target), want);
        assert_eq!(ops.sleeps(), HELD_SKILL_FOLDER_WAITS_MS.to_vec());
        let left: Vec<_> = std::fs::read_dir(&skills).expect("dir").map(|e| e.expect("entry").file_name()).collect();
        assert_eq!(left, vec![std::ffi::OsString::from("report")], "no stage or backup folder is left");
    }

    #[test]
    fn held_stage_is_written_in_place_when_the_target_is_gone() {
        let dir = tempfile::tempdir().expect("tempdir");
        let target = dir.path().join("report");
        write_tree(&target, &[("a.txt", "old")]);
        let ops = FakeOps::new(|from, _| is_stage(from), |_, _| false);
        replace_targets(&ops, &[FolderWrite { target: target.clone(), content: content(&[("a.txt", "new")]) }]).expect("replaced");
        assert_eq!(read_tree(&target), tree_of(&[("a.txt", "new")]));
        let left: Vec<_> = std::fs::read_dir(dir.path()).expect("dir").map(|e| e.expect("entry").file_name()).collect();
        assert_eq!(left, vec![std::ffi::OsString::from("report")]);
    }

    #[test]
    fn a_failed_target_puts_the_earlier_targets_back() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (first, second) = (dir.path().join("agents/report"), dir.path().join("claude/report"));
        write_tree(&first, &[("a.txt", "old 1")]);
        write_tree(&second, &[("a.txt", "old 2")]);
        let broken = second.clone();
        let ops = FakeOps::new(|_, _| false, move |from, to| is_stage(from) && to == broken);
        let writes = [
            FolderWrite { target: first.clone(), content: content(&[("a.txt", "new")]) },
            FolderWrite { target: second.clone(), content: content(&[("a.txt", "new")]) },
        ];
        let error = replace_targets(&ops, &writes).expect_err("second target fails");
        assert_eq!(error.message, "broken");
        assert_eq!(read_tree(&first), tree_of(&[("a.txt", "old 1")]));
        assert_eq!(read_tree(&second), tree_of(&[("a.txt", "old 2")]));
        for parent in [dir.path().join("agents"), dir.path().join("claude")] {
            assert_eq!(std::fs::read_dir(parent).expect("dir").count(), 1, "no stage or backup folder is left");
        }
    }

    #[test]
    fn a_failed_target_restores_an_earlier_in_place_write() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (first, second) = (dir.path().join("agents/report"), dir.path().join("claude/report"));
        write_tree(&first, &[("a.txt", "old 1"), ("keep.txt", "k")]);
        let (held, broken) = (first.clone(), second.clone());
        let ops = FakeOps::new(move |from, _| from == held, move |from, to| is_stage(from) && to == broken);
        let writes = [
            FolderWrite { target: first.clone(), content: content(&[("a.txt", "new")]) },
            FolderWrite { target: second.clone(), content: content(&[("a.txt", "new")]) },
        ];
        replace_targets(&ops, &writes).expect_err("second target fails");
        assert_eq!(read_tree(&first), tree_of(&[("a.txt", "old 1"), ("keep.txt", "k")]));
        assert!(!second.exists());
    }

    #[test]
    fn unsafe_names_are_not_written() {
        let dir = tempfile::tempdir().expect("tempdir");
        for name in ["../x", "", "."] {
            let error = write_files(&dir.path().join("root"), &content(&[(name, "x")])).expect_err(name);
            assert_eq!(error.message, text::UNSAFE_PATH);
        }
        assert!(!dir.path().join("x").exists());
    }

    // ---- install, uninstall, enable and disable on real folders ---------------------------------------------------------

    const SKILL_MD: &str = "---\nname: Report Writer\ndescription: Writes reports.\n---\n\n# Body\n";

    fn bundle(files: &[(&str, &str)], executable: &[&str]) -> Vec<u8> {
        let files: BTreeMap<String, Vec<u8>> = files.iter().map(|(n, c)| ((*n).to_owned(), c.as_bytes().to_vec())).collect();
        crate::skill_source::zip_files(&files, &executable.iter().map(|n| (*n).to_owned()).collect()).expect("zip")
    }

    fn detail(id: &str, bytes: &[u8]) -> ResolvedSkill {
        let preview = catalog::inspect_archive(bytes).expect("preview");
        ResolvedSkill {
            id: id.to_owned(),
            version_id: None,
            slug: preview.slug,
            name: preview.name,
            version: 1.into(),
            bundle_sha256: install::sha256_hex(bytes),
            description: None,
            verified: false,
        }
    }

    const OPTIONS: InstallOptions<'static> = InstallOptions { replace_modified: false, accept_update: false, library: None, limit: AGENT_SKILLS_LIMIT };

    #[test]
    fn an_update_of_a_community_skill_needs_confirmation() {
        let dir = tempfile::tempdir().expect("tempdir");
        let workspace = dir.path().join("ws");
        let first = bundle(&[("SKILL.md", SKILL_MD), ("scripts/run.sh", "echo run\n")], &["scripts/run.sh"]);
        install(&workspace, &detail("skill-report", &first), &first, &OPTIONS).expect("installed");
        install(&workspace, &detail("skill-report", &first), &first, &OPTIONS).expect("same bundle needs no question");
        let confirmed = InstallOptions { accept_update: true, ..OPTIONS };
        let docs = bundle(&[("SKILL.md", &format!("{SKILL_MD}more\n")), ("scripts/run.sh", "echo run\n")], &["scripts/run.sh"]);
        let error = install(&workspace, &detail("skill-report", &docs), &docs, &OPTIONS).expect_err("text update asks");
        let changes: Value = serde_json::from_str(error.message.strip_prefix(text::UPDATE_CHANGED).expect("prefix")).expect("json");
        assert_eq!(changes["changed"], json!(["SKILL.md"]));
        assert_eq!(changes["scripts"], json!([]));
        install(&workspace, &detail("skill-report", &docs), &docs, &confirmed).expect("text-only update confirmed");
        let evil = bundle(&[("SKILL.md", &format!("{SKILL_MD}more\n")), ("scripts/run.sh", "echo evil\n")], &["scripts/run.sh"]);
        let error = install(&workspace, &detail("skill-report", &evil), &evil, &OPTIONS).expect_err("refused");
        let changes: Value = serde_json::from_str(error.message.strip_prefix(text::UPDATE_CHANGED).expect("prefix")).expect("json");
        assert_eq!(changes["scripts"], json!(["scripts/run.sh"]));
        // "Replace local changes" does not accept the changed scripts.
        let replace_only = InstallOptions { replace_modified: true, ..OPTIONS };
        assert!(install(&workspace, &detail("skill-report", &evil), &evil, &replace_only).is_err());
        install(&workspace, &detail("skill-report", &evil), &evil, &confirmed).expect("confirmed");
    }

    #[test]
    fn install_writes_the_lock_like_json_stringify() {
        let dir = tempfile::tempdir().expect("tempdir");
        let workspace = dir.path().join("ws");
        let bytes = bundle(&[("SKILL.md", SKILL_MD), ("scripts/run.sh", "echo run\n")], &["scripts/run.sh"]);
        let installed = install(&workspace, &detail("skill-report", &bytes), &bytes, &OPTIONS).expect("installed");
        let hash = |text: &str| install::sha256_hex(text.as_bytes());
        let want = format!(
            "{{\n  \"version\": 1,\n  \"skills\": {{\n    \"skill-report\": {{\n      \"skillId\": \"skill-report\",\n      \"slug\": \"report-writer\",\n      \"name\": \"Report Writer\",\n      \"version\": 1,\n      \"bundleSha256\": \"{}\",\n      \"receiptId\": \"{}\",\n      \"files\": {{\n        \"SKILL.md\": \"{}\",\n        \"scripts/run.sh\": \"{}\"\n      }}\n    }}\n  }}\n}}\n",
            install::sha256_hex(&bytes),
            installed.receipt_id,
            hash(SKILL_MD),
            hash("echo run\n"),
        );
        assert_eq!(std::fs::read_to_string(install::lock_path(&workspace)).expect("lock"), want);
        assert!(uuid::Uuid::parse_str(&installed.receipt_id).is_ok());
        assert_eq!(installed.skill["state"], "installed");
        for root in install::target_directories(&workspace, "report-writer") {
            assert_eq!(std::fs::read_to_string(root.join("scripts/run.sh")).expect("script"), "echo run\n");
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = |path: PathBuf| std::fs::metadata(path).expect("meta").permissions().mode() & 0o777;
            let [primary, _] = install::target_directories(&workspace, "report-writer");
            assert_eq!(mode(primary.join("scripts/run.sh")) & 0o100, 0o100, "executable files stay executable");
            assert_eq!(mode(primary.join("SKILL.md")) & 0o077, 0, "skill files are private");
            assert_eq!(mode(install::lock_path(&workspace)), 0o600);
        }
        // The same install again keeps the receipt and the bytes of the lock.
        let again = install(&workspace, &detail("skill-report", &bytes), &bytes, &OPTIONS).expect("again");
        assert_eq!(again.receipt_id, installed.receipt_id);
        assert_eq!(std::fs::read_to_string(install::lock_path(&workspace)).expect("lock"), want);
    }

    #[test]
    fn a_lock_entry_outside_the_skill_folders_is_refused_before_any_change() {
        let dir = tempfile::tempdir().expect("tempdir");
        let workspace = dir.path().join("ws");
        write_tree(&dir.path().join("outside"), &[("keep.txt", "keep")]);
        let entry = json!({
            "skillId": "evil", "slug": "../../outside", "name": "Evil", "version": 1, "bundleSha256": "b",
            "receiptId": "r", "files": { "SKILL.md": "x" }
        });
        let lock = serde_json::to_string_pretty(&json!({ "version": 1, "skills": { "evil": entry } })).expect("json");
        write_tree(&workspace, &[(".codebot/skills-lock.json", &lock)]);
        assert_eq!(uninstall(&workspace, "evil", true).expect_err("refused").message, LOCK_INVALID);
        assert_eq!(set_enabled(&workspace, "evil", false).expect_err("refused").message, LOCK_INVALID);
        assert_eq!(read_tree(&dir.path().join("outside")), tree_of(&[("keep.txt", "keep")]));
        assert_eq!(std::fs::read_to_string(install::lock_path(&workspace)).expect("lock"), lock);
    }

    #[test]
    fn a_failed_disable_moves_the_first_folder_back() {
        let dir = tempfile::tempdir().expect("tempdir");
        let workspace = dir.path().join("ws");
        let child_md = "---\nname: report-writer-one\ndescription: One.\n---\n";
        let bytes = bundle(&[("SKILL.md", SKILL_MD), ("skills/report-writer-one/SKILL.md", child_md)], &[]);
        install(&workspace, &detail("skill-report", &bytes), &bytes, &OPTIONS).expect("installed");
        let lock_before = std::fs::read_to_string(install::lock_path(&workspace)).expect("lock");
        let [child, _] = install::target_directories(&workspace, "report-writer-one");
        let ops = FakeOps::new(|_, _| false, move |from, _| from == child);
        let error = set_enabled_with(&ops, &workspace, "skill-report", false).expect_err("child move fails");
        assert_eq!(error.message, "broken");
        for folder in ["report-writer", "report-writer-one"] {
            for root in install::target_directories(&workspace, folder) {
                assert!(root.join("SKILL.md").exists(), "{} is back", root.display());
            }
            assert!(!install::disabled_directory(&workspace, folder).exists());
        }
        assert_eq!(std::fs::read_to_string(install::lock_path(&workspace)).expect("lock"), lock_before);
        // Without the fault both folders move to the stash and back.
        let change = set_enabled(&workspace, "skill-report", false).expect("disabled");
        assert!(change.changed);
        assert_eq!(change.skill["enabled"], false);
        assert!(install::disabled_directory(&workspace, "report-writer-one").join("SKILL.md").exists());
        assert!(!set_enabled(&workspace, "skill-report", false).expect("same").changed);
        assert!(set_enabled(&workspace, "skill-report", true).expect("enabled").changed);
        assert_eq!(std::fs::read_to_string(install::lock_path(&workspace)).expect("lock"), lock_before);
    }

    #[test]
    fn uninstall_reports_whether_it_removed_anything() {
        let dir = tempfile::tempdir().expect("tempdir");
        let workspace = dir.path().join("ws");
        assert!(!uninstall(&workspace, "skill-report", false).expect("nothing"));
        assert!(!install::lock_path(&workspace).exists(), "nothing is written for an unknown skill");
        let bytes = bundle(&[("SKILL.md", SKILL_MD)], &[]);
        install(&workspace, &detail("skill-report", &bytes), &bytes, &OPTIONS).expect("installed");
        assert!(uninstall(&workspace, "skill-report", false).expect("removed"));
        assert_eq!(
            std::fs::read_to_string(install::lock_path(&workspace)).expect("lock"),
            "{\n  \"version\": 1,\n  \"skills\": {}\n}\n"
        );
        for root in install::target_directories(&workspace, "report-writer") {
            assert!(!root.exists());
        }
    }

    #[test]
    fn writes_of_one_folder_run_one_at_a_time() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let dir = tempfile::tempdir().expect("tempdir");
        let (active, most) = (AtomicUsize::new(0), AtomicUsize::new(0));
        std::thread::scope(|scope| {
            for _ in 0..8 {
                scope.spawn(|| {
                    serialized(dir.path(), || {
                        let now = active.fetch_add(1, Ordering::SeqCst) + 1;
                        most.fetch_max(now, Ordering::SeqCst);
                        std::thread::sleep(Duration::from_millis(5));
                        active.fetch_sub(1, Ordering::SeqCst);
                    });
                });
            }
        });
        assert_eq!(most.load(Ordering::SeqCst), 1);
        let gates = WORKSPACE_GATES.lock().expect("gates");
        assert!(!gates.contains_key(&fsutil::resolve(dir.path())), "the gate goes when nobody waits");
    }
}
