//! `duplicateAgent`, `committedAgentDuplication` and `commitAgentDuplication` of the agent store.
//!
//! A copy is made in `<workspace>.codebot-stage` (and `<avatars>/<id>.codebot-stage`) with the marker
//! `agent-duplications/<id>.pending`, checked against the source (profile, workspace metadata, picture), its
//! internal symbolic links pointed into the copy, then renamed into place and added to the roster. The marker stays
//! until the duplication is committed with its sidebar layout (`agent-duplication:<operation>`); at start, a copy
//! without a committed receipt is removed (`recoverPendingDuplications`).
use super::agent::{self, Agent, id as agent_id_of, set, text};
use super::paths::{self, is_path_inside};
use super::{AgentStore, blocking, fsx, host_limit, lock, staged, unknown_agent};
use crate::contracts as c;
use crate::error::{AgentError, AgentResult};
use crate::files::js_lower;
use codebot_db::store::{DispatchOutcome, EventInput};
use codebot_runtime::js_text::{is_js_space, utf16_len};
use serde_json::{Value, json};
use std::collections::HashSet;
use std::hash::{DefaultHasher, Hasher};
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// `HELD_COPIED_FOLDER_WAITS_MS`.
const HELD_COPIED_FOLDER_WAITS_MS: [u64; 10] = [10, 50, 100, 250, 500, 1000, 1000, 2000, 2000, 3000];

/// `duplicationCommandId(operationId)`.
pub(super) fn duplication_command_id(operation_id: &str) -> String {
    format!("agent-duplication:{operation_id}")
}

/// `duplicateAgentName(sourceName, agents)`: `<base> copy`, then `<base> copy 2`, ... that no agent has (case
/// ignored); the base is the name without its own ` copy` or ` copy <n>` end.
pub fn duplicate_agent_name(source_name: &str, agents: &[Agent]) -> AgentResult<String> {
    let base = copy_base(source_name).map(|base| js_trim(base).to_string()).filter(|base| !base.is_empty());
    let base = base.unwrap_or_else(|| js_trim(source_name).to_string());
    let existing: HashSet<String> = agents.iter().map(|agent| js_lower(text(agent, "name").unwrap_or_default())).collect();
    for index in 1..=c::AGENTS_LIMIT + 1 {
        let suffix = if index == 1 { " copy".to_string() } else { format!(" copy {index}") };
        let keep = 1.max(c::AGENT_NAME_LIMIT.saturating_sub(utf16_len(&suffix)));
        let head = utf16_slice(&base, keep);
        let candidate = format!("{}{suffix}", head.trim_end_matches(is_js_space));
        if !existing.contains(&js_lower(&candidate)) {
            return Ok(candidate);
        }
    }
    Err(AgentError::text("error.agent.copyNameFailed"))
}

fn js_trim(text: &str) -> &str {
    codebot_runtime::js_text::js_trim(text)
}

/// `text.slice(0, n)` in UTF-16 units.
fn utf16_slice(text: &str, limit: usize) -> String {
    let units: Vec<u16> = text.encode_utf16().take(limit).collect();
    String::from_utf16_lossy(&units)
}

/// The first group of `/^(.*?)(?: copy(?: (\d+))?)$/iu`: the name before a final ` copy` or ` copy <digits>`, when
/// it has no line end (`.` does not match one).
fn copy_base(name: &str) -> Option<&str> {
    let lower = name.to_ascii_lowercase();
    let digits = lower.trim_end_matches(|c: char| c.is_ascii_digit());
    let base_end = if digits.len() < lower.len() && digits.ends_with(" copy ") {
        digits.len() - " copy ".len()
    } else if lower.ends_with(" copy") {
        lower.len() - " copy".len()
    } else {
        return None;
    };
    let base = &name[..base_end];
    (!base.contains(['\n', '\r', '\u{2028}', '\u{2029}'])).then_some(base)
}

/// `workspaceMetadataFingerprint(root)`: every entry's path, mode, size, times and link target, in name order.
fn workspace_fingerprint(root: &Path) -> AgentResult<u64> {
    fn visit(hash: &mut DefaultHasher, directory: &Path, prefix: &str) -> AgentResult<()> {
        let mut entries = fsx::read_dir(directory)?;
        entries.sort_by(|left, right| left.name.cmp(&right.name));
        for entry in entries {
            let path = directory.join(&entry.name);
            let relative = if prefix.is_empty() { entry.name.clone() } else { format!("{prefix}/{}", entry.name) };
            let metadata = std::fs::symlink_metadata(&path).map_err(|error| fsx::failure(error, "lstat", &path))?;
            hash.write(relative.as_bytes());
            hash.write_u8(0);
            write_metadata(hash, &metadata);
            if metadata.file_type().is_symlink() {
                hash.write(b"link\0");
                hash.write(fsx::read_link(&path)?.as_os_str().as_encoded_bytes());
                hash.write_u8(0);
            } else if metadata.is_dir() {
                hash.write(b"directory\0");
                visit(hash, &path, &relative)?;
            } else if metadata.is_file() {
                hash.write(b"file\0");
            } else {
                hash.write(b"other\0");
            }
        }
        Ok(())
    }
    let mut hash = DefaultHasher::new();
    visit(&mut hash, root, "")?;
    Ok(hash.finish())
}

fn write_metadata(hash: &mut DefaultHasher, metadata: &std::fs::Metadata) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        hash.write_u32(metadata.mode());
        hash.write_u64(metadata.size());
        hash.write_i64(metadata.mtime());
        hash.write_i64(metadata.mtime_nsec());
        hash.write_i64(metadata.ctime());
        hash.write_i64(metadata.ctime_nsec());
    }
    #[cfg(not(unix))]
    {
        hash.write_u64(metadata.len());
        hash.write_u8(u8::from(metadata.permissions().readonly()));
        let time = |time: std::io::Result<std::time::SystemTime>| {
            time.ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map_or(0, |d| d.as_nanos())
        };
        hash.write_u128(time(metadata.modified()));
        hash.write_u128(time(metadata.created()));
    }
}

/// `fileFingerprint(path)`: the mode and the bytes.
fn file_fingerprint(path: &Path) -> AgentResult<u64> {
    let metadata = std::fs::symlink_metadata(path).map_err(|error| fsx::failure(error, "lstat", path))?;
    let bytes = std::fs::read(path).map_err(|error| fsx::failure(error, "open", path))?;
    let mut hash = DefaultHasher::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        hash.write_u32(metadata.mode());
    }
    #[cfg(not(unix))]
    hash.write_u8(u8::from(metadata.permissions().readonly()));
    hash.write(&bytes);
    Ok(hash.finish())
}

/// `copiedInternalLinkTarget`: where a link of the source that points inside the source points in the copy.
fn copied_internal_link_target(
    canonical_source_root: &Path,
    source_root: &Path,
    final_root: &Path,
    source_path: &Path,
    target: &Path,
) -> Option<PathBuf> {
    let resolved_source_target = paths::absolute(&source_path.parent().unwrap_or(source_path).join(target));
    match std::fs::canonicalize(&resolved_source_target) {
        Ok(resolved) => is_path_inside(canonical_source_root, &resolved)
            .then(|| PathBuf::from(paths::join_relative(final_root, canonical_source_root, &resolved))),
        Err(_) => is_path_inside(source_root, &resolved_source_target)
            .then(|| PathBuf::from(paths::join_relative(final_root, source_root, &resolved_source_target))),
    }
}

/// The target a copied link gets: the internal target (relative when the link was relative), or the link's own.
fn copied_link_target(final_path: &Path, target: &Path, internal: Option<PathBuf>) -> PathBuf {
    match internal {
        None => target.to_path_buf(),
        Some(internal) if target.is_absolute() => internal,
        Some(internal) => {
            let from_parent = paths::relative(final_path.parent().unwrap_or(final_path), &internal);
            if from_parent.as_os_str().is_empty() { PathBuf::from(".") } else { from_parent }
        }
    }
}

/// `rewriteInternalWorkspaceSymlinks(sourceRoot, stagedRoot, finalRoot)`.
fn rewrite_internal_links(source_root: &Path, staged_root: &Path, final_root: &Path) -> AgentResult<()> {
    let canonical = fsx::real_path(source_root)?;
    fn visit(canonical: &Path, source_root: &Path, final_root: &Path, staged: &Path, source: &Path, last: &Path) -> AgentResult<()> {
        for entry in fsx::read_dir(staged)? {
            let staged_path = staged.join(&entry.name);
            let source_path = source.join(&entry.name);
            let final_path = last.join(&entry.name);
            if entry.file_type.is_symlink() {
                let target = fsx::read_link(&staged_path)?;
                let Some(internal) = copied_internal_link_target(canonical, source_root, final_root, &source_path, &target) else {
                    continue;
                };
                let rewritten = copied_link_target(&final_path, &target, Some(internal));
                fsx::rm(&staged_path, false, 0, 0)?;
                fsx::symlink(&rewritten, &staged_path)?;
            } else if entry.file_type.is_dir() {
                visit(canonical, source_root, final_root, &staged_path, &source_path, &final_path)?;
            }
        }
        Ok(())
    }
    visit(&canonical, source_root, final_root, staged_root, source_root, final_root)
}

/// `cp(...)` with `skipFolderLinksOnWindows`: on Windows a link to a folder is not copied; it is listed for
/// [`copy_folder_links`].
fn copy_workspace(source_root: &Path, staged_root: &Path) -> AgentResult<Vec<PathBuf>> {
    let mut skipped = Vec::new();
    if !cfg!(windows) {
        fsx::copy_tree(source_root, staged_root)?;
        return Ok(skipped);
    }
    fsx::copy_tree_with(source_root, staged_root, &mut |path| {
        let is_link = std::fs::symlink_metadata(path).map_err(|error| fsx::failure(error, "lstat", path))?.file_type().is_symlink();
        if path == source_root || !is_link {
            return Ok(true);
        }
        let is_folder = std::fs::metadata(path).is_ok_and(|metadata| metadata.is_dir());
        if is_folder {
            skipped.push(path.to_path_buf());
        }
        Ok(!is_folder)
    })?;
    Ok(skipped)
}

/// `copyFolderLinks(sourceLinks, sourceRoot, stagedRoot, finalRoot)`: the folder links that Windows `cp` skipped, as
/// folder links (or junctions when the user may not make links).
fn copy_folder_links(links: &[PathBuf], source_root: &Path, staged_root: &Path, final_root: &Path) -> AgentResult<()> {
    if links.is_empty() {
        return Ok(());
    }
    let canonical = fsx::real_path(source_root)?;
    for source_path in links {
        let link_path = paths::relative(source_root, source_path);
        let staged_path = staged_root.join(&link_path);
        let target = fsx::read_link(source_path)?;
        let internal = copied_internal_link_target(&canonical, source_root, final_root, source_path, &target);
        let link_target = copied_link_target(&final_root.join(&link_path), &target, internal.clone());
        if let Err(error) = fsx::symlink_dir(&link_target, &staged_path) {
            let failure = crate::files::io_failure(crate::files::node_error(error, "symlink", Some(&link_target), Some(&staged_path)));
            if fsx::code(&failure) != Some("EPERM") {
                return Err(failure);
            }
        } else {
            continue;
        }
        let junction_target =
            internal.unwrap_or_else(|| paths::absolute(&source_path.parent().unwrap_or(source_path).join(&target)));
        fsx::junction(&junction_target, &staged_path)?;
    }
    Ok(())
}

/// `renameCopiedFolder(from, to)`: on Windows a held target is tried again for up to 10 s.
fn rename_copied_folder(from: &Path, to: &Path) -> AgentResult<()> {
    let mut waits = HELD_COPIED_FOLDER_WAITS_MS.iter();
    loop {
        let Err(error) = std::fs::rename(from, to) else { return Ok(()) };
        let held = codebot_bridge::files::held_by_another_program(&error);
        match waits.next() {
            Some(wait) if held => std::thread::sleep(std::time::Duration::from_millis(*wait)),
            _ => return Err(crate::files::io_failure(crate::files::node_error(error, "rename", Some(from), Some(to)))),
        }
    }
}

/// What the copy step needs (taken on the agent thread).
struct Plan {
    source_id: String,
    source: Agent,
    record: Agent,
    /// The first `duplicateAgentName` (its error comes after the source checks, as in TypeScript).
    name: AgentResult<String>,
    workspace: PathBuf,
    source_workspace: PathBuf,
    avatar: Option<super::ResolvedAvatar>,
    operation_id: String,
}

impl Plan {
    fn avatar_directory(&self, store: &AgentStore) -> PathBuf {
        store.paths.avatars_root.join(agent_id_of(&self.record))
    }
}

impl AgentStore {
    /// `duplicateAgent(sourceId, operationId)`: a copy of the agent (profile, workspace, picture) under a new id and
    /// a free `copy` name, added to the roster (`agent.duplicated`); its marker stays until
    /// [`AgentStore::commit_agent_duplication`]. The copies run on a blocking thread; other calls run meanwhile, as
    /// in TypeScript. Duplications and creations run one at a time.
    pub async fn duplicate_agent(self: &Arc<Self>, source_id: &str, operation_id: &str) -> AgentResult<Agent> {
        let _creation = self.creation.lock().await;
        let plan = Arc::new(self.duplication_plan(source_id, operation_id)?);
        let outcome = self.run_duplication(&plan).await;
        let Err(error) = outcome else { return outcome };
        let store = Arc::clone(self);
        let cleanup = Arc::clone(&plan);
        blocking(move || store.remove_duplication_files(&cleanup)).await?;
        Err(error)
    }

    async fn run_duplication(self: &Arc<Self>, plan: &Arc<Plan>) -> AgentResult<Agent> {
        let (store, copy) = (Arc::clone(self), Arc::clone(plan));
        let record = blocking(move || store.copy_for_duplication(&copy)).await?;
        let name = {
            let agents = lock(&self.agents);
            if agents.len() >= c::AGENTS_LIMIT {
                return Err(host_limit());
            }
            duplicate_agent_name(text(&plan.source, "name").unwrap_or_default(), &agents)?
        };
        let (store, moved) = (Arc::clone(self), Arc::clone(plan));
        blocking(move || {
            rename_copied_folder(&staged(&moved.workspace), &moved.workspace)?;
            if moved.avatar.is_some() {
                let directory = moved.avatar_directory(&store);
                rename_copied_folder(&staged(&directory), &directory)?;
            }
            Ok(())
        })
        .await?;
        let mut record = record;
        set(&mut record, "name", json!(name));
        let id = agent_id_of(&record).to_string();
        let mut agents = lock(&self.agents);
        agents.insert(0, record.clone());
        if let Err(error) = self.persist(&agents, "agent.duplicated", None) {
            agents.retain(|candidate| agent_id_of(candidate) != id);
            return Err(error);
        }
        Ok(record)
    }

    fn duplication_plan(&self, source_id: &str, operation_id: &str) -> AgentResult<Plan> {
        if !c::is_uuid_v4(operation_id) {
            return Err(AgentError::new("Invalid agent duplication operation id."));
        }
        let command = duplication_command_id(operation_id);
        if self.db.with(|db| db.command_result(&command))?.is_some() {
            return Err(AgentError::new("This agent duplication operation is already committed."));
        }
        let agents = lock(&self.agents);
        if agents.len() >= c::AGENTS_LIMIT {
            return Err(host_limit());
        }
        let source = agents.iter().find(|agent| agent_id_of(agent) == source_id).cloned().ok_or_else(|| unknown_agent(source_id))?;
        let avatar = self.resolve_avatar_of(&source);
        let id = format!("agent-{}", uuid::Uuid::new_v4());
        let name = duplicate_agent_name(text(&source, "name").unwrap_or_default(), &agents);
        let mut record = self.create_record(
            &id,
            name.as_deref().unwrap_or_default(),
            text(&source, "title").unwrap_or_default(),
            text(&source, "description").unwrap_or_default(),
        )?;
        let workspace = PathBuf::from(text(&record, "workspacePath").unwrap_or_default());
        let source_workspace = PathBuf::from(text(&source, "workspacePath").unwrap_or_default());
        let copy = |record: &mut Agent, key: &str| set(record, key, source.get(key).cloned().unwrap_or(Value::Null));
        for key in ["notifications", "provider", "model", "reasoningEffort"] {
            copy(&mut record, key);
        }
        if let Some(overrides) = source.get("sessionSettingOverrides").filter(|value| super::truthy(Some(value))) {
            set(&mut record, "sessionSettingOverrides", overrides.clone());
        }
        copy(&mut record, "access");
        if let Some(folders) = source.get("additionalFolders").filter(|value| super::truthy(Some(value))) {
            set(&mut record, "additionalFolders", folders.clone());
        }
        if let Some(Value::Array(folders)) = source.get("excludedFolders") {
            let moved: Vec<Value> = folders
                .iter()
                .map(|folder| {
                    let path = Path::new(folder.as_str().unwrap_or_default());
                    if is_path_inside(&source_workspace, path) {
                        json!(paths::join_relative(&workspace, &source_workspace, path))
                    } else {
                        folder.clone()
                    }
                })
                .collect();
            set(&mut record, "excludedFolders", Value::Array(moved));
        }
        copy(&mut record, "computerUse");
        if source.get("memory") == Some(&Value::Bool(false)) {
            set(&mut record, "memory", json!(false));
        }
        if let Some(mode) = source.get("busyMessageMode").filter(|value| super::truthy(Some(value))) {
            set(&mut record, "busyMessageMode", mode.clone());
        }
        if let Some(limit) = source.get("taskLimit") {
            set(&mut record, "taskLimit", limit.clone());
        }
        if let Some(models) = source.get("backupModels").filter(|value| super::truthy(Some(value))) {
            set(&mut record, "backupModels", models.clone());
        }
        if let Some(profile) = source.get("browserProfileId") {
            set(&mut record, "browserProfileId", profile.clone());
            set(&mut record, "ownBrowserSession", json!(true));
        }
        copy(&mut record, "avatarSeed");
        copy(&mut record, "avatarHue");
        for key in ["avatarColor", "chatColor"] {
            if let Some(color) = source.get(key).filter(|value| super::truthy(Some(value))) {
                set(&mut record, key, color.clone());
            }
        }
        Ok(Plan {
            source_id: source_id.to_string(),
            source,
            record,
            name,
            workspace,
            source_workspace,
            avatar,
            operation_id: operation_id.to_string(),
        })
    }

    /// The blocking part: the source checks, the marker, the copies, the change check and the links.
    fn copy_for_duplication(&self, plan: &Plan) -> AgentResult<Agent> {
        let source_signature = agent::duplication_profile_signature(&plan.source);
        let manifest = workspace_fingerprint(&plan.source_workspace)?;
        let avatar_signature = match &plan.avatar {
            Some(avatar) => Some(file_fingerprint(&avatar.path)?),
            None => None,
        };
        plan.name.clone()?;
        let mut record = plan.record.clone();
        let id = agent_id_of(&record).to_string();
        let marker = format!("{}\n", json!({ "operationId": plan.operation_id, "sourceAgentId": plan.source_id }));
        fsx::write_new(&self.duplication_marker_path(&id), marker.as_bytes())?;
        let folder_links = copy_workspace(&plan.source_workspace, &staged(&plan.workspace))?;
        let mut staged_avatar = None;
        if let Some(avatar) = &plan.avatar {
            let directory = staged(&plan.avatar_directory(self));
            fsx::mkdir(&directory)?;
            let copy = directory.join(format!("{}.{}", avatar.version, c::avatar_file_extension(&avatar.mime_type)));
            staged_avatar = Some(copy.clone());
            fsx::copy_file(&avatar.path, &copy)?;
            set(&mut record, "avatarUrl", json!(agent::avatar_url(&id, &avatar.version, &avatar.mime_type)));
        }
        let current = self.get(&plan.source_id).unwrap_or_else(|| plan.source.clone());
        let changed = agent::duplication_profile_signature(&current) != source_signature
            || workspace_fingerprint(&plan.source_workspace)? != manifest
            || match &staged_avatar {
                Some(path) => Some(file_fingerprint(path)?),
                None => None,
            } != avatar_signature
            || match &plan.avatar {
                Some(avatar) => Some(file_fingerprint(&avatar.path)?),
                None => None,
            } != avatar_signature;
        if changed {
            return Err(AgentError::text("error.agent.changedWhileDuplicating"));
        }
        rewrite_internal_links(&plan.source_workspace, &staged(&plan.workspace), &plan.workspace)?;
        copy_folder_links(&folder_links, &plan.source_workspace, &staged(&plan.workspace), &plan.workspace)?;
        Ok(record)
    }

    /// The clean-up after a failed duplication; the first failure of a removal replaces the duplication's error.
    fn remove_duplication_files(&self, plan: &Plan) -> AgentResult<()> {
        let avatar = plan.avatar_directory(self);
        let mut first = None;
        for path in [staged(&plan.workspace), plan.workspace.clone(), staged(&avatar), avatar] {
            if let Err(error) = fsx::rm_all(&path) {
                first.get_or_insert(error);
            }
        }
        if let Err(error) = fsx::rm_file(&self.duplication_marker_path(agent_id_of(&plan.record))) {
            first.get_or_insert(error);
        }
        first.map_or(Ok(()), Err)
    }

    /// `committedAgentDuplication(operationId, sourceAgentId)`: `{ agent, layout }` of a committed duplication.
    pub fn committed_agent_duplication(&self, operation_id: &str, source_agent_id: &str) -> AgentResult<Option<Value>> {
        let agents = lock(&self.agents).clone();
        self.committed_duplication_in(&agents, operation_id, source_agent_id)
    }

    /// `commitAgentDuplication(id, operationId, sourceAgentId, layout)`: the `agent-duplication.committed` receipt
    /// (with the profile and the layout), then the marker goes. Gives `{ agent, layout }`.
    pub fn commit_agent_duplication(&self, id: &str, operation_id: &str, source_agent_id: &str, layout: &Value) -> AgentResult<Value> {
        let agents = lock(&self.agents).clone();
        let agent = agents.iter().find(|agent| agent_id_of(agent) == id).cloned().ok_or_else(|| unknown_agent(id))?;
        let marker = self.read_duplication_marker(&agents, id);
        if marker.as_ref().is_none_or(|(operation, source)| operation != operation_id || source != source_agent_id) {
            return Err(AgentError::new("This agent duplication marker is invalid."));
        }
        let result = json!({ "agent": Value::Object(agent), "layout": agent::js_value(layout.clone()) });
        let receipt = self.db.with(|db| {
            let event = EventInput {
                aggregate_type: "agent-duplications".into(),
                aggregate_id: id.into(),
                event_type: "agent-duplication.committed".into(),
                payload_json: json!({ "sourceAgentId": source_agent_id, "duplicateAgentId": id }).to_string(),
                occurred_at: None,
            };
            db.dispatch(&duplication_command_id(operation_id), &[event], |_, _| {
                Ok(json!({ "sourceAgentId": source_agent_id, "result": result }))
            })
        })?;
        let _ = fsx::rm_file(&self.duplication_marker_path(id));
        let receipt = match receipt {
            DispatchOutcome::Done(value) => value,
            DispatchOutcome::Replayed(value) => agent::js_value(value),
        };
        let result = receipt.get("result").and_then(Value::as_object);
        let stored = result.and_then(|result| result.get("agent"));
        let layout = result.and_then(|result| result.get("layout"));
        if result.is_none() || !stored.is_some_and(agent::is_stored_agent) || !c::is_sidebar_layout_snapshot(layout) {
            return Err(AgentError::new("The agent duplication receipt is invalid."));
        }
        let stored = stored.and_then(Value::as_object).cloned().unwrap_or_default();
        Ok(json!({ "agent": Value::Object(agent::normalize_stored_agent(stored)), "layout": layout.cloned().unwrap_or_default() }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn named(names: &[&str]) -> Vec<Agent> {
        names.iter().map(|name| json!({ "name": name }).as_object().cloned().unwrap_or_default()).collect()
    }

    #[test]
    fn copy_names() {
        assert_eq!(duplicate_agent_name("Ada", &named(&["Ada"])).unwrap(), "Ada copy");
        assert_eq!(duplicate_agent_name("Ada copy", &named(&["Ada", "ada COPY"])).unwrap(), "Ada copy 2");
        assert_eq!(duplicate_agent_name("Ada Copy 7", &named(&["Ada copy"])).unwrap(), "Ada copy 2");
        assert_eq!(duplicate_agent_name(" copy", &named(&[])).unwrap(), "copy copy");
        assert_eq!(duplicate_agent_name("a\nb copy", &named(&[])).unwrap(), "a\nb copy copy");
        let long = "x".repeat(80);
        assert_eq!(duplicate_agent_name(&long, &named(&[])).unwrap(), format!("{} copy", "x".repeat(75)));
    }

    #[cfg(unix)]
    #[test]
    fn internal_links_point_into_the_copy() {
        let folder = tempfile::tempdir().unwrap();
        // macOS puts the temp folder behind the /var -> /private/var link: start from the real path.
        let base = std::fs::canonicalize(folder.path()).unwrap();
        let source = base.join("src");
        std::fs::create_dir_all(source.join("d")).unwrap();
        std::fs::write(source.join("d").join("f"), "x").unwrap();
        std::os::unix::fs::symlink(source.join("d").join("f"), source.join("absolute")).unwrap();
        std::os::unix::fs::symlink("d/f", source.join("relative")).unwrap();
        std::os::unix::fs::symlink("/etc/hosts", source.join("outside")).unwrap();
        let staged_root = base.join("copy.codebot-stage");
        fsx::copy_tree(&source, &staged_root).unwrap();
        let final_root = base.join("copy");
        rewrite_internal_links(&source, &staged_root, &final_root).unwrap();
        let canonical_final = base.join("copy").join("d").join("f");
        assert_eq!(std::fs::read_link(staged_root.join("absolute")).unwrap(), canonical_final);
        assert_eq!(std::fs::read_link(staged_root.join("relative")).unwrap(), PathBuf::from("d/f"));
        assert_eq!(std::fs::read_link(staged_root.join("outside")).unwrap(), PathBuf::from("/etc/hosts"));
    }
}
