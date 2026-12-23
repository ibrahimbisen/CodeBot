//! Port of `src/backend/workspace-paths.ts`: the files of the agent workspaces and of the shared folder that the
//! attachment channels open, preview and list. The AgentService methods (`src/backend/agent-service.ts`):
//! `resolveSharedFile`, `resolveLocalWorkspaceFile` and `listLocalWorkspaceDirectory`, with `#agentForFile` and
//! `localWorkspaceAccess`. Owner: AGENT-ATTN.
//!
//! The functions block (`realpath`, `stat`, `readdir`); the service methods run them on a blocking thread. A failure is
//! the error that `runCauseEffect` throws in Electron: the cause (a Node file error with its `code`, or an `Error` with a
//! catalog text), so the dependent shows the same message and reference.
//!
//! Stand-ins (the parts of the TS app that the Rust host does not have yet, each with the TS answer of an app without
//! it): the project of an agent (`agentProjectContext`: none, as before the projects set their source; so the working
//! folder is the agent workspace and the lock follows `access`), and the file history of the turns
//! (`fileHistory.paths` / `folders`: none, as for a thread with no shell steps yet). The channel folders of an agent
//! (`ChannelStore.memberFolders`) come from the app database (`codebot_workspace::channel_folders`).
pub mod node_path;

use crate::error::{AgentError, AgentResult};
use crate::host::AgentHost;
use crate::texts::{Param, text, text_with};
use codebot_db::endpoints::MainDb;
use codebot_runtime::js_text::js_trim;
use icu_collator::options::CollatorOptions;
use icu_collator::{Collator, CollatorBorrowed};
use node_path::{SEP, basename, dirname, encode_uri_component, is_absolute, join, normalize, relative, resolve};
use regex::Regex;
use serde_json::{Map, Value, json};
use std::cmp::Ordering;
use std::fs::Metadata;
use std::io;
use std::sync::{Arc, LazyLock};
use std::time::UNIX_EPOCH;

/// `WORKSPACE_DIRECTORY_LIMIT` of `packages/contracts/src/ipc-attachments.ts`.
pub const WORKSPACE_DIRECTORY_LIMIT: usize = 500;
/// `INPUT_LIMITS.path`.
const PATH_LIMIT: usize = 4_096;
/// `WORK_FOLDER_LIMIT`.
const WORK_FOLDER_LIMIT: usize = 50;

/// `LOCATION_SUFFIX`: `/(?::\d+(?::\d+)?|#L\d+(?:C\d+)?(?:-L?\d+(?:C\d+)?)?)$/u` (`\d` is ASCII with the `u` flag).
static LOCATION_SUFFIX: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?::[0-9]+(?::[0-9]+)?|#L[0-9]+(?:C[0-9]+)?(?:-L?[0-9]+(?:C[0-9]+)?)?)$").expect("valid pattern")
});

/// `String.prototype.localeCompare` with no locale and no options: the ICU root collation.
static ROOT_ORDER: LazyLock<Option<CollatorBorrowed<'static>>> =
    LazyLock::new(|| Collator::try_new(Default::default(), CollatorOptions::default()).ok());

fn locale_compare(left: &str, right: &str) -> Ordering {
    match ROOT_ORDER.as_ref() {
        Some(collator) => collator.compare(left, right),
        None => left.encode_utf16().cmp(right.encode_utf16()),
    }
}

fn without_location(path: &str) -> String {
    LOCATION_SUFFIX.replace(path, "").into_owned()
}

// ---------- failures ----------

/// A failure of the file functions: a Node file error (`code` set: `ENOENT: no such file or directory, realpath '/x'`)
/// or a refusal (`WorkspacePathRefused`, or an `Error` with a catalog text).
#[derive(Debug, Clone, PartialEq)]
pub struct FileFailure {
    pub message: String,
    pub code: Option<&'static str>,
}

impl FileFailure {
    fn refused(message: String) -> Self {
        Self { message, code: None }
    }

    /// `isMissing`: `ENOENT` or `ENOTDIR`.
    fn missing(&self) -> bool {
        matches!(self.code, Some("ENOENT" | "ENOTDIR"))
    }
}

impl From<FileFailure> for AgentError {
    /// The error that the handler throws: the message, and the reference of the error's `code` (`errno/ENOENT`).
    fn from(failure: FileFailure) -> Self {
        let error = AgentError::new(failure.message);
        match failure.code {
            Some(code) if error.reference.is_none() => error.with_reference(&format!("errno/{code}")),
            _ => error,
        }
    }
}

/// The libuv names of the error numbers that differ between macOS and Linux and that a path call can give.
fn other_errno(error: &io::Error) -> Option<(&'static str, &'static str)> {
    let number = error.raw_os_error()?;
    let (eloop, enametoolong) = if cfg!(target_os = "linux") { (40, 36) } else { (62, 63) };
    if number == eloop {
        Some(("ELOOP", "too many symbolic links encountered"))
    } else if number == enametoolong {
        Some(("ENAMETOOLONG", "name too long"))
    } else {
        None
    }
}

/// A failed file call in Node's words: `<CODE>: <text>, <call> '<path>'`.
fn fs_failure(error: io::Error, call: &str, path: &str) -> FileFailure {
    match crate::files::errno(&error).or_else(|| other_errno(&error)) {
        Some((code, text)) => FileFailure { message: format!("{code}: {text}, {call} '{path}'"), code: Some(code) },
        None => FileFailure { message: error.to_string(), code: None },
    }
}

/// `realpath(path)` of `node:fs/promises`.
fn realpath(path: &str) -> Result<String, FileFailure> {
    codebot_bridge::paths::real_path(path)
        .map(|found| found.to_string_lossy().into_owned())
        .map_err(|error| fs_failure(error, "realpath", path))
}

/// `stat(path)`.
fn stat(path: &str) -> Result<Metadata, FileFailure> {
    std::fs::metadata(path).map_err(|error| fs_failure(error, "stat", path))
}

// ---------- paths from input ----------

/// `isWithin(root, candidate)`.
pub fn is_within(root: &str, candidate: &str) -> bool {
    let relative_path = relative(root, candidate);
    !relative_path.is_empty()
        && relative_path != ".."
        && !relative_path.starts_with(&format!("..{SEP}"))
        && !is_absolute(&relative_path)
}

/// `decodePath(value)`: `decodeURIComponent`, or the value itself where that throws.
fn decode_path(value: &str) -> String {
    node_path::decode_uri_component(value).unwrap_or_else(|| value.to_owned())
}

/// `sharedPathFromInput(sharedRoot, written)`.
pub fn shared_path_from_input(shared_root: &str, written: &str) -> String {
    let normalized = written.replace('\\', "/");
    for prefix in ["~/CodeBot/Shared/", "CodeBot/Shared/", "Shared/"] {
        if let Some(rest) = normalized.strip_prefix(prefix) {
            return join(&[shared_root, rest]);
        }
    }
    if is_absolute(written) { written.to_owned() } else { join(&[shared_root, &normalized]) }
}

/// `workspacePathFromInput(workspaceRoot, agentId, inputPath, baseFolder)`; `home` is `os.homedir()`.
pub fn workspace_path_from_input(
    workspace_root: &str,
    agent_id: &str,
    input_path: &str,
    base_folder: &str,
    home: &str,
) -> String {
    let decoded = decode_path(js_trim(input_path));
    let normalized = decoded.replace('\\', "/");
    let legacy = crate::contracts::legacy_agent_id(agent_id);
    for prefix in [
        format!("~/CodeBot/Agents/{agent_id}/"),
        format!("CodeBot/Agents/{agent_id}/"),
        format!("~/CodeBot/Bots/{legacy}/"),
        format!("CodeBot/Bots/{legacy}/"),
    ] {
        if let Some(rest) = normalized.strip_prefix(prefix.as_str()) {
            return join(&[workspace_root, rest]);
        }
    }
    if let Some(rest) = normalized.strip_prefix("~/") {
        return join(&[home, rest]);
    }
    if is_absolute(&decoded) { decoded } else { join(&[base_folder, &normalized]) }
}

/// `rebaseLegacyWorkspacePath(workspacePath, agentId, candidate)`.
pub fn rebase_legacy_workspace_path(workspace_path: &str, agent_id: &str, candidate: &str) -> Option<String> {
    let counterpart = counterpart_workspace_root(workspace_path, agent_id)?;
    if counterpart == workspace_path || !is_within(&counterpart, candidate) {
        return None;
    }
    Some(join(&[workspace_path, &relative(&counterpart, candidate)]))
}

/// `counterpartWorkspaceRoot(workspacePath, agentId)`: `.../Agents/<id>` and `.../Bots/<legacy id>`.
fn counterpart_workspace_root(workspace_path: &str, agent_id: &str) -> Option<String> {
    let parent = dirname(workspace_path);
    let legacy = crate::contracts::legacy_agent_id(agent_id);
    let name = basename(workspace_path);
    if name == agent_id && basename(&parent) == "Agents" {
        return Some(join(&[&dirname(&parent), "Bots", &legacy]));
    }
    if name == legacy && basename(&parent) == "Bots" {
        return Some(join(&[&dirname(&parent), "Agents", agent_id]));
    }
    None
}

/// `homeRelative(path)`.
fn home_relative(path: &str, home: &str) -> String {
    match path.strip_prefix(home) {
        Some(rest) if rest.is_empty() || rest.starts_with(SEP) => format!("~{rest}"),
        _ => path.to_owned(),
    }
}

// ---------- shared files ----------

/// `ResolvedSharedFile` (and `ResolvedWorkspaceFile` with `insideWorkspace`).
#[derive(Debug, Clone, PartialEq)]
pub struct ResolvedFile {
    pub path: String,
    pub name: String,
    pub size: u64,
    pub inside_workspace: Option<bool>,
}

impl ResolvedFile {
    pub fn to_value(&self) -> Value {
        let mut value = json!({ "path": self.path, "name": self.name, "size": self.size });
        if let (Some(inside), Some(object)) = (self.inside_workspace, value.as_object_mut()) {
            object.insert("insideWorkspace".into(), Value::Bool(inside));
        }
        value
    }
}

/// `resolveSharedFile(sharedRootPath, inputPath, { allowDirectory, followLinks })`.
pub fn resolve_shared_file(
    shared_root_path: &str,
    input_path: &str,
    allow_directory: bool,
    follow_links: bool,
) -> Result<ResolvedFile, FileFailure> {
    let shared_root = realpath(shared_root_path)?;
    let candidate_path = resolve(&shared_path_from_input(shared_root_path, input_path));
    let resolved_path = match realpath(&candidate_path) {
        Ok(found) => found,
        Err(error) => {
            let stripped = without_location(&candidate_path);
            if !error.missing() || stripped == candidate_path {
                return Err(error);
            }
            realpath(&stripped)?
        }
    };
    let written_inside =
        follow_links && [shared_root_path, shared_root.as_str()].iter().any(|root| is_within(&resolve(root), &candidate_path));
    if !written_inside && !is_within(&shared_root, &resolved_path) {
        return Err(FileFailure::refused(text("error.backend.sharedFileOutside")));
    }
    let metadata = stat(&resolved_path)?;
    if metadata.is_dir() && !allow_directory {
        return Err(FileFailure::refused(text("error.backend.sharedPathIsFolder")));
    }
    if !metadata.is_file() && !metadata.is_dir() {
        return Err(FileFailure::refused(text("error.backend.sharedPathNotFile")));
    }
    Ok(ResolvedFile { name: basename(&resolved_path), path: resolved_path, size: metadata.len(), inside_workspace: None })
}

// ---------- workspace paths ----------

/// The agent of a workspace call (`Pick<AgentSummary, "id" | "workspacePath">`), with `agentWorkingDirectory(agent)`.
#[derive(Debug, Clone, PartialEq)]
pub struct WorkspaceAgent {
    pub id: String,
    pub workspace_path: String,
    /// `agentWorkingDirectory(agent)`: the workspace of the agent's project, else `workspace_path`.
    pub working_directory: String,
}

/// `WorkspacePathAccess & { exactPath? } & ToolHistory` (`allowRoot` is set by the directory listing).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct PathOptions {
    pub allow_outside: bool,
    pub allowed_roots: Vec<String>,
    pub exact_path: bool,
    pub file_history: Vec<String>,
    pub work_folders: Vec<String>,
}

/// `Effect.cached(realRoots(roots))`: the real path of each root that has one, in order, read once when first asked.
struct Roots<'a> {
    roots: Vec<&'a str>,
    read: Option<Vec<String>>,
}

impl<'a> Roots<'a> {
    fn new(roots: Vec<&'a str>) -> Self {
        Self { roots, read: None }
    }

    fn get(&mut self) -> &[String] {
        let roots = &self.roots;
        self.read.get_or_insert_with(|| roots.iter().filter_map(|root| realpath(root).ok()).collect())
    }
}

/// `accessCheck(workspaceRoot, allowedRoots, options)`.
struct Access<'a> {
    workspace_root: &'a str,
    allowed_roots: &'a [String],
    allow_outside: bool,
}

impl Access<'_> {
    fn may_access(&self, path: &str) -> bool {
        self.allow_outside
            || is_within(self.workspace_root, path)
            || self.allowed_roots.iter().any(|root| root == path || is_within(root, path))
    }
}

/// The result of `resolveWorkspacePath`.
struct ResolvedPath {
    base_folder: String,
    workspace_root: String,
    /// The roots of `mayAccess` (none when the path is inside the workspace or any path may be read).
    access_roots: Vec<String>,
    allow_outside: bool,
    resolved_path: String,
    inside_workspace: bool,
    metadata: Metadata,
}

impl ResolvedPath {
    fn access(&self) -> Access<'_> {
        Access { workspace_root: &self.workspace_root, allowed_roots: &self.access_roots, allow_outside: self.allow_outside }
    }
}

/// `workspaceBase(agent, readRoots, options)`: `(folder, root)`.
fn workspace_base(
    agent: &WorkspaceAgent,
    read_roots: &mut Roots<'_>,
    options: &PathOptions,
) -> Result<(String, String), FileFailure> {
    let private_root = realpath(&agent.workspace_path)?;
    let private_base = (agent.workspace_path.clone(), private_root);
    let working = &agent.working_directory;
    if *working == agent.workspace_path {
        return Ok(private_base);
    }
    let Ok(found) = realpath(working) else { return Ok(private_base) };
    let caller_may_read =
        options.allow_outside || read_roots.get().iter().any(|root| *root == found || is_within(root, &found));
    Ok(if caller_may_read { (working.clone(), found) } else { private_base })
}

/// `realpathWithLegacyRoot(agent, candidatePath)`.
fn realpath_with_legacy_root(agent: &WorkspaceAgent, candidate_path: &str) -> Result<String, FileFailure> {
    match realpath(candidate_path) {
        Ok(found) => Ok(found),
        Err(error) => {
            let rebased = (error.code == Some("ENOENT"))
                .then(|| rebase_legacy_workspace_path(&agent.workspace_path, &agent.id, candidate_path))
                .flatten();
            match rebased {
                None => Err(error),
                Some(rebased) => realpath(&rebased),
            }
        }
    }
}

/// `withLocationVariants(path)`.
fn with_location_variants(path: &str) -> Vec<String> {
    if path.is_empty() {
        return Vec::new();
    }
    let stripped = without_location(path);
    if stripped == path { vec![path.to_owned()] } else { vec![path.to_owned(), stripped] }
}

/// `withoutLeadingParents(path)`.
fn without_leading_parents(path: &str) -> String {
    let normalized = normalize(&path.replace('\\', "/"));
    let parts: Vec<&str> = normalized.split(SEP).collect();
    match parts.iter().position(|part| *part != ".." && *part != ".") {
        None => String::new(),
        Some(first) => parts[first..].join(SEP),
    }
}

/// `endsWithPath(path, ending)`.
fn ends_with_path(path: &str, ending: &str) -> bool {
    let normalized = normalize(path);
    normalized == ending || normalized.ends_with(&format!("{SEP}{ending}"))
}

/// `onlyMatch(folders, relativePaths, mayAccess)`: the one file that the paths name in the folders, if only one.
fn only_match(folders: &[String], relative_paths: &[String], access: &Access<'_>) -> Option<String> {
    if relative_paths.is_empty() {
        return None;
    }
    let mut files: Vec<String> = Vec::new();
    for folder in folders {
        let found = relative_paths
            .iter()
            .find_map(|path| realpath(&join(&[folder, path])).ok().filter(|found| access.may_access(found)));
        if let Some(found) = found
            && !files.contains(&found)
        {
            files.push(found);
        }
    }
    if files.len() == 1 { files.pop() } else { None }
}

/// `findOutsideWorkspace(...)`: a relative path that the agent wrote for a file in an added folder, a file that its
/// shell steps read, or a file in a folder that they worked in.
fn find_outside_workspace(
    base_folder: &str,
    workspace_root: &str,
    candidate_path: &str,
    requested_path: &str,
    read_allowed_roots: &mut Roots<'_>,
    options: &PathOptions,
) -> Result<Option<String>, FileFailure> {
    let allowed_roots = read_allowed_roots.get().to_vec();
    let access = Access { workspace_root, allowed_roots: &allowed_roots, allow_outside: options.allow_outside };
    let relative_path = is_within(base_folder, candidate_path).then(|| relative(base_folder, candidate_path));
    let relative_paths = relative_path.as_deref().map(with_location_variants).unwrap_or_default();
    if let Some(found) = only_match(&allowed_roots, &relative_paths, &access) {
        return Ok(Some(found));
    }
    let history_endings = match relative_path {
        None => with_location_variants(&without_leading_parents(requested_path)),
        Some(_) => relative_paths.clone(),
    };
    let mut history_paths: Vec<&String> = Vec::new();
    for ending in &history_endings {
        for path in options.file_history.iter().rev() {
            if ends_with_path(path, ending) && !history_paths.contains(&path) {
                history_paths.push(path);
            }
        }
    }
    for history_path in history_paths {
        match realpath(history_path) {
            Ok(found) if access.may_access(&found) => return Ok(Some(found)),
            Ok(_) => {}
            Err(error) if !error.missing() && options.allow_outside => return Err(error),
            Err(_) => {}
        }
    }
    let mut work_folders: Vec<String> = Vec::new();
    for folder in options.work_folders.iter().rev() {
        if !work_folders.contains(folder) {
            work_folders.push(folder.clone());
        }
    }
    work_folders.truncate(WORK_FOLDER_LIMIT);
    Ok(only_match(&work_folders, &relative_paths, &access))
}

/// `resolveWorkspacePath(agent, inputPath, options)`.
fn resolve_workspace_path(
    agent: &WorkspaceAgent,
    input_path: &str,
    options: &PathOptions,
    allow_root: bool,
    home: &str,
) -> Result<ResolvedPath, FileFailure> {
    let mut read_roots = Roots::new(options.allowed_roots.iter().map(String::as_str).collect());
    let (base_folder, workspace_root) = workspace_base(agent, &mut read_roots, options)?;
    let candidate_path = workspace_path_from_input(&agent.workspace_path, &agent.id, input_path, &base_folder, home);
    let mut allowed_and_private: Vec<&str> = options.allowed_roots.iter().map(String::as_str).collect();
    if base_folder != agent.workspace_path {
        allowed_and_private.push(&agent.workspace_path);
    }
    let mut read_allowed_roots = Roots::new(allowed_and_private);
    let mut result = realpath_with_legacy_root(agent, &candidate_path);
    if let Err(error) = &result {
        let stripped = without_location(&candidate_path);
        if error.missing() && stripped != candidate_path {
            result = realpath_with_legacy_root(agent, &stripped);
        }
    }
    if let Err(error) = &result
        && error.missing()
        && !options.exact_path
    {
        let requested_path = decode_path(js_trim(input_path));
        if !is_absolute(&requested_path) && !requested_path.replace('\\', "/").starts_with("~/") {
            match find_outside_workspace(
                &base_folder,
                &workspace_root,
                &candidate_path,
                &requested_path,
                &mut read_allowed_roots,
                options,
            ) {
                Ok(Some(found)) => result = Ok(found),
                Ok(None) => {}
                Err(failure) => result = Err(failure),
            }
        }
    }
    let resolved_path = match result {
        Ok(found) => found,
        Err(error) if error.missing() => {
            return Err(FileFailure::refused(text_with(
                "error.backend.workspacePathMissing",
                &[
                    ("path", Param::Text(&home_relative(input_path, home))),
                    ("root", Param::Text(&home_relative(&base_folder, home))),
                ],
            )));
        }
        Err(error) => return Err(error),
    };
    let inside_workspace =
        is_within(&workspace_root, &resolved_path) || (allow_root && resolved_path == workspace_root);
    let access_roots =
        if inside_workspace || options.allow_outside { Vec::new() } else { read_allowed_roots.get().to_vec() };
    let access = Access { workspace_root: &workspace_root, allowed_roots: &access_roots, allow_outside: options.allow_outside };
    if !inside_workspace && !access.may_access(&resolved_path) {
        return Err(FileFailure::refused(text("error.backend.workspaceFileOutside")));
    }
    let metadata = stat(&resolved_path)?;
    Ok(ResolvedPath {
        base_folder,
        workspace_root,
        access_roots,
        allow_outside: options.allow_outside,
        resolved_path,
        inside_workspace,
        metadata,
    })
}

/// `resolveWorkspaceFile(agent, inputPath, options)`.
pub fn resolve_workspace_file(
    agent: &WorkspaceAgent,
    input_path: &str,
    options: &PathOptions,
    home: &str,
) -> Result<ResolvedFile, FileFailure> {
    let resolved = resolve_workspace_path(agent, input_path, options, false, home)?;
    if !resolved.metadata.is_file() {
        return Err(FileFailure::refused(text("error.backend.workspacePathNotFile")));
    }
    Ok(ResolvedFile {
        name: basename(&resolved.resolved_path),
        size: resolved.metadata.len(),
        inside_workspace: Some(resolved.inside_workspace),
        path: resolved.resolved_path,
    })
}

/// `Math.max(0, Math.floor(metadata.mtimeMs))`.
fn modified_at(metadata: &Metadata) -> u64 {
    metadata
        .modified()
        .ok()
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |since| u64::try_from(since.as_millis()).unwrap_or(u64::MAX))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Directory,
    File,
}

struct Candidate {
    name: String,
    target: String,
    kind: Kind,
}

/// `listWorkspaceDirectory(agent, inputPath, options)`: a `WorkspaceDirectory`.
pub fn list_workspace_directory(
    agent: &WorkspaceAgent,
    input_path: &str,
    options: &PathOptions,
    home: &str,
) -> Result<Value, FileFailure> {
    let access_options = PathOptions {
        allow_outside: options.allow_outside,
        allowed_roots: options.allowed_roots.clone(),
        ..PathOptions::default()
    };
    let resolved = resolve_workspace_path(agent, input_path, &access_options, true, home)?;
    if !resolved.metadata.is_dir() {
        return Err(FileFailure::refused(text("error.backend.workspacePathNotDirectory")));
    }
    let access = resolved.access();
    let encode = |path: &str| path.split(SEP).map(encode_uri_component).collect::<Vec<_>>().join("/");
    let path_for = |path: &str| {
        if !resolved.inside_workspace {
            return encode(path);
        }
        let inside = relative(&resolved.workspace_root, path);
        if inside.is_empty() { ".".to_owned() } else { format!("./{}", encode(&inside)) }
    };
    let folder = &resolved.resolved_path;
    // `readdir` of libuv sorts the names (`scandir` with `strcmp`).
    let mut dirents: Vec<std::fs::DirEntry> = std::fs::read_dir(folder)
        .map_err(|error| fs_failure(error, "scandir", folder))?
        .collect::<Result<_, _>>()
        .map_err(|error| fs_failure(error, "scandir", folder))?;
    dirents.sort_by_key(std::fs::DirEntry::file_name);
    let mut candidates: Vec<Candidate> = Vec::new();
    for dirent in dirents {
        let name = dirent.file_name().to_string_lossy().into_owned();
        if name.contains('\\') {
            continue;
        }
        let entry_path = join(&[folder, &name]);
        let Ok(file_type) = dirent.file_type() else { continue };
        if file_type.is_dir() || file_type.is_file() {
            let kind = if file_type.is_dir() { Kind::Directory } else { Kind::File };
            candidates.push(Candidate { name, target: entry_path, kind });
            continue;
        }
        if !file_type.is_symlink() {
            continue;
        }
        let Ok(target) = realpath(&entry_path) else { continue };
        if !access.may_access(&target) {
            continue;
        }
        let Ok(linked) = stat(&target) else { continue };
        if linked.is_dir() || linked.is_file() {
            let kind = if linked.is_dir() { Kind::Directory } else { Kind::File };
            candidates.push(Candidate { name, target, kind });
        }
    }
    candidates.sort_by(|left, right| match (left.kind, right.kind) {
        (a, b) if a == b => locale_compare(&left.name, &right.name),
        (Kind::Directory, _) => Ordering::Less,
        _ => Ordering::Greater,
    });
    let entries: Vec<Value> = candidates
        .iter()
        .take(WORKSPACE_DIRECTORY_LIMIT)
        .filter_map(|candidate| {
            let metadata = stat(&candidate.target).ok()?;
            let path = path_for(&join(&[folder, &candidate.name]));
            if path.encode_utf16().count() > PATH_LIMIT {
                return None;
            }
            let (kind, size) = match candidate.kind {
                Kind::Directory => ("directory", 0),
                Kind::File => ("file", metadata.len()),
            };
            Some(json!({
                "name": candidate.name,
                "path": path,
                "kind": kind,
                "size": size,
                "modifiedAt": modified_at(&metadata),
            }))
        })
        .collect();
    let parent = dirname(folder);
    let at_root = *folder == resolved.workspace_root;
    let parent_path = if at_root || parent == *folder || (!resolved.inside_workspace && !access.may_access(&parent)) {
        Value::Null
    } else {
        Value::String(path_for(&parent))
    };
    let mut directory = Map::new();
    directory.insert("name".into(), json!(if at_root { basename(&resolved.base_folder) } else { basename(folder) }));
    directory.insert("path".into(), json!(path_for(folder)));
    directory.insert("root".into(), json!(resolved.base_folder));
    directory.insert("parentPath".into(), parent_path);
    directory.insert("entries".into(), Value::Array(entries));
    directory.insert("truncated".into(), json!(candidates.len() > WORKSPACE_DIRECTORY_LIMIT));
    Ok(Value::Object(directory))
}

// ---------- the AgentService methods ----------

async fn blocking<T: Send + 'static>(work: impl FnOnce() -> AgentResult<T> + Send + 'static) -> AgentResult<T> {
    tokio::task::spawn_blocking(work).await.map_err(|error| AgentError::new(error.to_string()))?
}

/// The agent of a local workspace call (`#agentForFile(agentId)`) and what `localWorkspaceAccess(agent)` needs.
struct LocalAgent {
    agent: WorkspaceAgent,
    additional_folders: Vec<String>,
    db: Arc<MainDb>,
    home: String,
}

impl LocalAgent {
    /// `#agentForFile(agentId)`: `Unknown agent: <id>` when the store does not have it.
    fn find(host: &AgentHost, agent_id: &str) -> AgentResult<Self> {
        let store = host.store()?;
        let Some(agent) = store.get(agent_id) else {
            return Err(AgentError::new(text_with("error.agent.unknown", &[("id", Param::Text(agent_id))])));
        };
        let string = |key: &str| agent.get(key).and_then(Value::as_str).unwrap_or_default().to_owned();
        let workspace_path = string("workspacePath");
        let additional_folders = agent
            .get("additionalFolders")
            .and_then(Value::as_array)
            .map(|folders| folders.iter().filter_map(Value::as_str).map(str::to_owned).collect())
            .unwrap_or_default();
        Ok(Self {
            // `agentWorkingDirectory(agent)` without a project: the workspace.
            agent: WorkspaceAgent { id: string("id"), working_directory: workspace_path.clone(), workspace_path },
            additional_folders,
            db: Arc::clone(host.main_db()),
            home: host.home().to_string_lossy().into_owned(),
        })
    }

    /// `localWorkspaceAccess(agent)`: `{ allowOutside: !lockEnforced(agent), allowedRoots: effectiveAgentFolders(agent) }`,
    /// where the folders are the project folders (none), the extra folders and the channel folders. Blocks.
    fn access(&self) -> PathOptions {
        let mut folders: Vec<String> = Vec::new();
        let channel = channel_folders_of(&self.db, &self.agent.id);
        for folder in self.additional_folders.iter().cloned().chain(channel) {
            if !folders.contains(&folder) {
                folders.push(folder);
            }
        }
        renderer_options(folders)
    }
}

/// W-17: what the renderer's preview, open and list calls may reach: the workspace and the agent's folders, never a
/// path outside them, also for an agent without a folder lock (TS `localWorkspaceAccess` has `allowOutside:
/// !lockEnforced`; the agent's own file tools keep that). An agent's file that lies elsewhere is not shown by path.
fn renderer_options(allowed_roots: Vec<String>) -> PathOptions {
    PathOptions { allow_outside: false, allowed_roots, ..PathOptions::default() }
}

/// `ChannelStore.memberFolders(agentId)`, read from the app database (the agent store opened it at its start). A
/// database that is not open gives none, as a channel store with no channels.
fn channel_folders_of(db: &MainDb, agent_id: &str) -> Vec<String> {
    match db.with_db(|db| codebot_workspace::channel_folders::channel_member_folders(db.connection())) {
        Some(Ok(mut folders)) => folders.remove(agent_id).unwrap_or_default(),
        Some(Err(error)) => {
            tracing::warn!(%error, "Could not read the channel folders of an agent.");
            Vec::new()
        }
        None => Vec::new(),
    }
}

/// `AgentService.resolveSharedFile(inputPath, { allowDirectory, followLinks })`.
pub async fn shared_file(
    host: &AgentHost,
    input_path: &str,
    allow_directory: bool,
    follow_links: bool,
) -> AgentResult<Value> {
    let shared_root = host.store()?.shared_root().to_string_lossy().into_owned();
    let input_path = input_path.to_owned();
    blocking(move || {
        resolve_shared_file(&shared_root, &input_path, allow_directory, follow_links)
            .map(|file| file.to_value())
            .map_err(AgentError::from)
    })
    .await
}

/// `AgentService.resolveLocalWorkspaceFile(agentId, inputPath, { exactPath })`.
pub async fn local_workspace_file(
    host: &AgentHost,
    agent_id: &str,
    input_path: &str,
    exact_path: bool,
) -> AgentResult<Value> {
    let local = LocalAgent::find(host, agent_id)?;
    let input_path = input_path.to_owned();
    blocking(move || {
        // Not exact: also the files and folders of the thread's shell steps (`fileHistory`: none yet, see the module
        // docs).
        let options = PathOptions { exact_path, ..local.access() };
        resolve_workspace_file(&local.agent, &input_path, &options, &local.home)
            .map(|file| file.to_value())
            .map_err(AgentError::from)
    })
    .await
}

/// `AgentService.listLocalWorkspaceDirectory(agentId, inputPath)`.
pub async fn local_workspace_directory(host: &AgentHost, agent_id: &str, input_path: &str) -> AgentResult<Value> {
    let local = LocalAgent::find(host, agent_id)?;
    let input_path = input_path.to_owned();
    blocking(move || {
        list_workspace_directory(&local.agent, &input_path, &local.access(), &local.home).map_err(AgentError::from)
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_from_input() {
        let id = "agent-1b4e28ba-2fa1-41d2-883f-0e9e6d8c8f11";
        let legacy = "bot-1b4e28ba-2fa1-41d2-883f-0e9e6d8c8f11";
        let root = format!("/u/CodeBot/Agents/{id}");
        assert_eq!(workspace_path_from_input(&root, id, " a%20b.txt ", &root, "/u"), format!("{root}/a b.txt"));
        assert_eq!(workspace_path_from_input(&root, id, &format!("~/CodeBot/Bots/{legacy}/x"), "/p", "/u"), format!("{root}/x"));
        assert_eq!(workspace_path_from_input(&root, id, "~/notes.md", &root, "/u"), "/u/notes.md");
        assert_eq!(workspace_path_from_input(&root, id, "100%.txt", "/p", "/u"), "/p/100%.txt");
        assert_eq!(workspace_path_from_input(&root, id, "/abs/../x", "/p", "/u"), "/abs/../x");
        assert_eq!(shared_path_from_input("/s", "~/CodeBot/Shared/a\\b"), "/s/a/b");
        assert_eq!(shared_path_from_input("/s", "/abs"), "/abs");
        assert_eq!(
            rebase_legacy_workspace_path(&root, id, &format!("/u/CodeBot/Bots/{legacy}/f.txt")),
            Some(format!("{root}/f.txt"))
        );
        assert_eq!(rebase_legacy_workspace_path("/u/w", id, "/u/w/f"), None);
        assert_eq!(home_relative("/u/a", "/u"), "~/a");
        assert_eq!(home_relative("/ua", "/u"), "/ua");
        assert_eq!(home_relative("/u", "/u"), "~");
    }

    #[test]
    fn the_renderer_cannot_reach_a_file_outside_the_agent_folders() {
        let workspace = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let granted = tempfile::tempdir().unwrap();
        for dir in [&workspace, &outside, &granted] {
            std::fs::write(dir.path().join("a.txt"), "x").unwrap();
        }
        let text = |dir: &tempfile::TempDir| dir.path().canonicalize().unwrap().to_string_lossy().into_owned();
        let agent = WorkspaceAgent {
            id: "agent-1b4e28ba-2fa1-41d2-883f-0e9e6d8c8f11".into(),
            workspace_path: text(&workspace),
            working_directory: text(&workspace),
        };
        let options = renderer_options(vec![text(&granted)]);
        let resolve = |dir: &tempfile::TempDir| {
            resolve_workspace_file(&agent, &format!("{}/a.txt", text(dir)), &options, "/nowhere")
        };
        assert!(resolve(&workspace).is_ok());
        assert!(resolve(&granted).is_ok());
        assert!(resolve(&outside).is_err(), "a path outside the folders is refused");
        let unlocked = PathOptions { allow_outside: true, ..PathOptions::default() };
        let old = resolve_workspace_file(&agent, &format!("{}/a.txt", text(&outside)), &unlocked, "/nowhere");
        assert!(old.is_ok(), "the agent's own tools keep the unlocked behavior");
    }

    #[test]
    fn location_suffixes() {
        assert_eq!(without_location("/a/b.rs:12:3"), "/a/b.rs");
        assert_eq!(without_location("/a/b.rs#L3C2-L9"), "/a/b.rs");
        assert_eq!(without_location("/a/b.rs:x"), "/a/b.rs:x");
        assert_eq!(without_location("/a/b.rs:\u{0663}"), "/a/b.rs:\u{0663}");
        assert_eq!(with_location_variants("a.rs:4"), ["a.rs:4", "a.rs"]);
        assert!(with_location_variants("").is_empty());
        assert_eq!(without_leading_parents("../../a/./b"), "a/b");
        assert_eq!(without_leading_parents("../.."), "");
        assert!(ends_with_path("/x/y/a/b", "a/b") && !ends_with_path("/x/ya/b", "a/b"));
    }

    #[test]
    fn a_failure_keeps_the_node_text_and_code() {
        let failure = fs_failure(io::Error::from_raw_os_error(2), "realpath", "/nope");
        assert_eq!(failure.message, "ENOENT: no such file or directory, realpath '/nope'");
        assert!(failure.missing());
        let error = AgentError::from(failure);
        assert_eq!(error.reference.as_deref(), Some("errno/ENOENT"));
    }
}
