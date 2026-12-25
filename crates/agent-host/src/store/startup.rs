//! `AgentStore.initialize` and its recovery steps: the roster from the database (with field repairs and the
//! profiles that only the event log still has), the one-time import of the legacy `bots.json`, the one-time
//! fast-mode reset of Claude agents, the move of legacy folders (`Bots/<bot-id>` to `Agents/<agent-id>`, a workspace
//! path from another computer), the unfinished duplications and profile creations, and the threads that no agent
//! claims.
use super::agent::{self, Agent, StoredRead, id as agent_id_of, set, text};
use super::paths::{self, is_path_inside, split_parts};
use super::{AgentStore, StorePaths, bind_session_with, fsx, hard_delete_with, persist_with, staged, unclaimed_legacy_id};
use crate::contracts as c;
use crate::error::{AgentError, AgentResult};
use codebot_db::roster::{AgentRoster, StoredAgentRow};
use codebot_db::schema::now_iso;
use codebot_db::store::EventInput;
use codebot_db::thread_misc::ProviderSessions;
use serde_json::{Value, json};
use std::collections::HashSet;
use std::path::Path;

const LEGACY_AGENTS_STATE_KEY: &str = "bots";
const LEGACY_AGENTS_IMPORT_COMMAND_ID: &str = "legacy-import:bots:v1";
const CLAUDE_FAST_MODE_RESET_COMMAND_ID: &str = "agent-fast-mode:claude-reset:v1";

/// `ProfileCreationRecovery.begin(agentId, operationId)`: the marker `<agent>.<operation>.pending`.
pub(super) fn begin_profile_creation(paths: &StorePaths, agent_id: &str, operation_id: &str) -> AgentResult<()> {
    if !c::is_generated_agent_id(agent_id) || !c::is_uuid_v4(operation_id) {
        return Err(AgentError::new("Invalid profile creation identity."));
    }
    fsx::mkdir(&paths.profile_creations_root)?;
    fsx::write_new(&paths.profile_creations_root.join(format!("{agent_id}.{operation_id}.pending")), b"")
}

/// `JSON.parse` of a stored profile, in JavaScript's key order. Text that is no JSON reads as null.
fn parse_stored(text: &str) -> Value {
    crate::files::js_json_parse(text).map(agent::js_value).unwrap_or_default()
}

/// `isApplicationWorkspacePath(workspacePath, agentId)`: `.../Agents/<id>`, or `.../Bots/<id or bot-id>`.
fn is_application_workspace_path(workspace_path: &str, agent_id: &str) -> bool {
    let parts = split_parts(workspace_path);
    let name = parts.last().copied();
    let folder = parts.len().checked_sub(2).map(|index| parts[index]);
    if folder == Some("Agents") {
        return name == Some(agent_id);
    }
    folder == Some("Bots") && (name == Some(agent_id) || name == Some(c::legacy_agent_id(agent_id).as_str()))
}

/// `rebasedFolder(folder, from, to)`.
fn rebased_folder(folder: &str, from: &str, to: &Path) -> String {
    if is_path_inside(Path::new(from), Path::new(folder)) {
        return paths::join_relative(to, Path::new(from), Path::new(folder));
    }
    let from_parts = split_parts(from);
    let parts = split_parts(folder);
    let inside = parts.len() > from_parts.len() && from_parts.iter().zip(&parts).all(|(a, b)| a == b);
    if inside { paths::join(to, &parts[from_parts.len()..]) } else { folder.to_string() }
}

impl AgentStore {
    /// `initialize()`: the folders, the database, the roster (or the legacy import), then the recovery steps.
    pub(super) fn initialize(&self) -> AgentResult<()> {
        for folder in [
            &self.paths.agents_root,
            &self.paths.shared_root,
            &self.paths.downloads_root,
            &self.paths.avatars_root,
            &self.paths.duplications_root,
        ] {
            fsx::mkdir(folder)?;
        }
        if let Some(parent) = self.paths.state_path.parent() {
            fsx::mkdir(parent)?;
        }
        let (persisted, has_events) = self.db.with(|db| {
            let roster = AgentRoster::new(db);
            Ok((roster.agent_rows()?, db.has_aggregate_events("agents", "agents")?))
        })?;
        let mut agents: Vec<Agent> = Vec::new();
        if !persisted.is_empty() || has_events {
            let mut repairs: Vec<String> = Vec::new();
            let now = now_iso();
            for row in &persisted {
                let Some((read, repaired)) = self.read_agent_row(row, &now)? else { continue };
                if !repaired.is_empty() {
                    repairs.push(format!("{}: {}", agent_id_of(&read), repaired.join(", ")));
                }
                agents.push(agent::normalize_stored_agent(read));
            }
            self.restore_roster_from_events(&mut agents)?;
            if !repairs.is_empty() {
                tracing::warn!(repairs = ?repairs, "Stored agent profile fields could not be read and were reset.");
                self.persist(&agents, "agents.repaired", None)?;
            }
        } else {
            agents = self.read_legacy_state()?;
            self.backup_legacy_file()?;
            let mut sessions: Vec<(String, String, Value, Value, String)> = Vec::new();
            for agent in &mut agents {
                let Some(thread) = text(agent, "threadId").filter(|thread| !thread.is_empty()).map(str::to_string) else {
                    continue;
                };
                let id = agent_id_of(agent).to_string();
                let provider = text(agent, "provider").unwrap_or_default().to_string();
                let model = agent.get("model").cloned().unwrap_or(Value::Null);
                let effort = agent.get("reasoningEffort").cloned().unwrap_or(Value::Null);
                sessions.push((id.clone(), provider, model, effort, thread));
                set(agent, "threadId", json!(super::stable_thread_id(&id)));
            }
            self.db.with(|db| {
                let texts: Vec<String> = agents.iter().map(|agent| Value::Object(agent.clone()).to_string()).collect();
                let payload = format!("{{\"agents\":[{}]}}", texts.join(","));
                AgentRoster::new(db).replace_agents(LEGACY_AGENTS_IMPORT_COMMAND_ID, &texts, "agents.legacy-imported", &payload)?;
                for (id, provider, model, effort, external) in &sessions {
                    let thread = super::stable_thread_id(id);
                    bind_session_with(db, &thread, provider, external, model, effort)?;
                    let command = format!("provider-session:deactivate:{thread}:{}", uuid::Uuid::new_v4());
                    ProviderSessions::new(db).deactivate(&thread, &command, &now_iso())?;
                }
                Ok(())
            })?;
        }
        self.reset_claude_fast_mode_once(&mut agents)?;
        self.reconcile_legacy_directories(&mut agents)?;
        self.recover_pending_duplications(&mut agents)?;
        self.recover_profile_creations(&mut agents)?;
        self.reconcile_unclaimed_threads(&mut agents)?;
        *super::lock(&self.agents) = agents;
        Ok(())
    }

    /// The profile of a roster row, with the names of its repaired fields. A profile that cannot be used comes from the
    /// newest roster event, else from the columns of its row and each field that can be read: no agent stops the start.
    fn read_agent_row(&self, row: &StoredAgentRow, now: &str) -> AgentResult<Option<(Agent, Vec<String>)>> {
        let value = parse_stored(&row.json);
        let field = match agent::read_stored_agent(&value, now) {
            StoredRead::Read { agent, repaired } => return Ok(Some((agent, repaired))),
            StoredRead::Unreadable { field, .. } => field,
        };
        for text in self.db.with(|db| AgentRoster::new(db).latest_roster_agents())? {
            if let StoredRead::Read { agent, .. } = agent::read_stored_agent(&parse_stored(&text), now)
                && agent_id_of(&agent) == row.agent_id
            {
                return Ok(Some((agent, vec![field.to_string()])));
            }
        }
        let mut stored = value.as_object().cloned().unwrap_or_default();
        stored.insert("id".into(), json!(row.agent_id));
        stored.insert("threadId".into(), json!(row.thread_id));
        let folder = self.paths.agents_root.join(&row.agent_id).display().to_string();
        for (key, column) in [("workspacePath", &Some(folder)), ("model", &Some(row.model.clone())), ("name", &row.name), ("updatedAt", &row.updated_at)] {
            if !c::is_string(stored.get(key)) && column.is_some() {
                stored.insert(key.into(), json!(column));
            }
        }
        // Nobody knows the access that the agent had, so it gets the smallest one.
        if !c::is_agent_access(stored.get("access")) {
            stored.insert("access".into(), json!("workspace"));
        }
        match agent::read_stored_agent(&Value::Object(stored), now) {
            StoredRead::Read { agent, mut repaired } => {
                repaired.push(field.to_string());
                Ok(Some((agent, repaired)))
            }
            StoredRead::Unreadable { .. } => {
                tracing::error!(agent_id = row.agent_id, field, "A stored agent profile cannot be read. The agent is not in the list.");
                Ok(None)
            }
        }
    }

    /// `#readStateEffect`: the legacy `bots.json` (version 1 or 2); no file is an empty roster.
    fn read_legacy_state(&self) -> AgentResult<Vec<Agent>> {
        let path = &self.paths.state_path;
        let contents = match fsx::read_text(path) {
            Ok(contents) => contents,
            Err(error) if fsx::code(&error) == Some("ENOENT") => return Ok(Vec::new()),
            Err(error) => return Err(error),
        };
        if crate::files::is_empty_stored_file(&contents) {
            return Ok(Vec::new());
        }
        let parsed = crate::files::parse_stored_json(path, &contents, |value| Ok(agent::js_value(value)))?;
        let corrupt = || AgentError::text("error.agent.stateCorrupt");
        let Some(state) = parsed.as_object() else { return Err(corrupt()) };
        let Some(stored) = state.get(LEGACY_AGENTS_STATE_KEY).and_then(Value::as_array) else { return Err(corrupt()) };
        if !c::is_boolean(state.get("examplesInitialized")) {
            return Err(corrupt());
        }
        if stored.iter().any(|agent| agent.as_object().is_some_and(|agent| agent.contains_key("role"))) {
            return Err(AgentError::text("error.agent.oldRoleField"));
        }
        let version = c::number(state.get("version"));
        let agents: Vec<Agent> = if version == Some(1.0) && stored.iter().all(agent::is_legacy_stored_agent) {
            stored.iter().filter_map(Value::as_object).map(agent::migrate_legacy_agent).collect()
        } else if version == Some(2.0) && stored.iter().all(agent::is_stored_agent) {
            stored.iter().filter_map(Value::as_object).map(|agent| agent::normalize_stored_agent(agent.clone())).collect()
        } else {
            return Err(corrupt());
        };
        let ids: HashSet<&str> = agents.iter().map(agent_id_of).collect();
        if ids.len() != agents.len() {
            return Err(AgentError::text("error.agent.duplicateIds"));
        }
        Ok(agents)
    }

    /// `DatabaseCore.backupLegacyFile(path)`: a private copy in `legacy-backup-v1/` (kept when one is there).
    fn backup_legacy_file(&self) -> AgentResult<()> {
        let path = &self.paths.state_path;
        if let Err(error) = std::fs::read(path) {
            if error.kind() == std::io::ErrorKind::NotFound {
                return Ok(());
            }
            return Err(fsx::failure(error, "open", path));
        }
        fsx::mkdir(&self.paths.legacy_backup_root)?;
        let target = self.paths.legacy_backup_root.join(path.file_name().unwrap_or_default());
        if std::fs::symlink_metadata(&target).is_err() {
            fsx::copy_file(path, &target)?;
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o600))
                .map_err(|error| fsx::failure(error, "chmod", &target))?;
        }
        Ok(())
    }

    /// `#restoreRosterFromEvents`: the profiles of the newest roster event that the roster lost come back.
    fn restore_roster_from_events(&self, agents: &mut Vec<Agent>) -> AgentResult<()> {
        let replayed = self.db.with(|db| AgentRoster::new(db).latest_roster_agents())?;
        if replayed.is_empty() {
            return Ok(());
        }
        let now = now_iso();
        let readable: Vec<Agent> = replayed
            .iter()
            .filter_map(|text| crate::files::js_json_parse(text).ok().map(agent::js_value))
            .filter_map(|value| match agent::read_stored_agent(&value, &now) {
                StoredRead::Read { agent, .. } => Some(agent::normalize_stored_agent(agent)),
                StoredRead::Unreadable { .. } => None,
            })
            .collect();
        let present: HashSet<String> = agents.iter().map(|agent| agent_id_of(agent).to_string()).collect();
        let restored: Vec<Agent> = readable.iter().filter(|agent| !present.contains(agent_id_of(agent))).cloned().collect();
        if restored.is_empty() {
            return Ok(());
        }
        let dropped = replayed.len() - readable.len();
        if dropped > 0 {
            tracing::warn!(dropped, "Agent profiles in the roster event log cannot be read.");
        }
        let count = restored.len();
        agents.extend(restored);
        self.persist(agents, "agents.replaced", None)?;
        tracing::warn!(count, "Agents were restored to the roster from the event log.");
        Ok(())
    }

    /// `#resetClaudeFastModeOnce`: fast mode off for every Claude agent, once (`agent-fast-mode:claude-reset:v1`).
    fn reset_claude_fast_mode_once(&self, agents: &mut Vec<Agent>) -> AgentResult<()> {
        let done = self.db.with(|db| db.command_result(CLAUDE_FAST_MODE_RESET_COMMAND_ID))?;
        if done.is_some() {
            return Ok(());
        }
        let ids: Vec<String> = agents
            .iter()
            .filter(|agent| text(agent, "provider") == Some("claude") && super::truthy(agent.get("fastMode")))
            .map(|agent| agent_id_of(agent).to_string())
            .collect();
        let mut reset = agents.clone();
        for agent in &mut reset {
            if ids.iter().any(|id| id == agent_id_of(agent)) {
                set(agent, "fastMode", json!(false));
            }
        }
        self.db.with(|db| {
            let event = EventInput {
                aggregate_type: "agent-fast-mode".into(),
                aggregate_id: "claude-reset".into(),
                event_type: "agent-fast-mode.claude-reset".into(),
                payload_json: json!({ "agentIds": ids }).to_string(),
                occurred_at: None,
            };
            db.dispatch(CLAUDE_FAST_MODE_RESET_COMMAND_ID, &[event], |db, _| {
                if !ids.is_empty() {
                    persist_with(db, &reset, "agents.claude-fast-mode-reset", None)?;
                }
                Ok(Value::Null)
            })
            .map(|_| ())
        })?;
        if !ids.is_empty() {
            *agents = reset;
            tracing::info!(count = ids.len(), "Fast mode was turned off for Claude agents.");
        }
        Ok(())
    }

    /// `#reconcileLegacyDirectoriesEffect`.
    fn reconcile_legacy_directories(&self, agents: &mut [Agent]) -> AgentResult<()> {
        let mut relocated = false;
        for index in 0..agents.len() {
            relocated = self.reconcile_workspace_directory(agents, index) || relocated;
            relocated = self.rebase_foreign_workspace(&mut agents[index]) || relocated;
            self.reconcile_avatar_directory(agents, index);
        }
        if relocated {
            self.persist(agents, "agent.workspace-relocated", None)?;
        }
        self.remove_legacy_workspace_root();
        Ok(())
    }

    /// `#reconcileWorkspaceDirectoryEffect`: `Bots/<legacy id>` moves to `Agents/<id>`.
    fn reconcile_workspace_directory(&self, agents: &mut [Agent], index: usize) -> bool {
        let id = agent_id_of(&agents[index]).to_string();
        let Some(legacy) = unclaimed_legacy_id(agents, &id) else { return false };
        let target = self.paths.agents_root.join(&id);
        let legacy_path = self.paths.legacy_agents_root.join(&legacy);
        if legacy_path == target {
            return false;
        }
        let agent = &mut agents[index];
        let target_text = target.display().to_string();
        let current = fsx::probe_directory(&target);
        let legacy_found = fsx::probe_directory(&legacy_path);
        if current != Some(false) || legacy_found != Some(true) {
            if current == Some(true) && legacy_found == Some(false) && text(agent, "workspacePath") != Some(target_text.as_str()) {
                set(agent, "workspacePath", json!(target_text));
                return true;
            }
            return false;
        }
        match fsx::rename(&legacy_path, &target) {
            Ok(()) => {
                if text(agent, "workspacePath") == Some(target_text.as_str()) {
                    return false;
                }
                set(agent, "workspacePath", json!(target_text));
                true
            }
            Err(error) => {
                tracing::warn!(error = %error.message, "Could not move an agent workspace to its new directory.");
                let legacy_text = legacy_path.display().to_string();
                if text(agent, "workspacePath") == Some(legacy_text.as_str()) {
                    return false;
                }
                set(agent, "workspacePath", json!(legacy_text));
                true
            }
        }
    }

    /// `#rebaseForeignWorkspaceEffect`: a workspace path of another computer's CodeBot folder becomes this one's.
    fn rebase_foreign_workspace(&self, agent: &mut Agent) -> bool {
        let id = agent_id_of(agent).to_string();
        let stored = text(agent, "workspacePath").unwrap_or_default().to_string();
        let codebot_root = self.paths.agents_root.parent().unwrap_or(&self.paths.agents_root);
        if !is_application_workspace_path(&stored, &id) || is_path_inside(codebot_root, Path::new(&stored)) {
            return false;
        }
        match std::fs::symlink_metadata(&stored) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            _ => return false,
        }
        let target = self.paths.agents_root.join(&id);
        if let Err(error) = fsx::mkdir(&target) {
            tracing::warn!(error = %error.message, "Could not create the workspace of an agent from another computer.");
        }
        tracing::warn!("An agent workspace path from another computer was changed to this computer.");
        if let Some(excluded) = agent.get("excludedFolders").and_then(Value::as_array).cloned() {
            let rebased: Vec<Value> = excluded
                .iter()
                .map(|folder| json!(rebased_folder(folder.as_str().unwrap_or_default(), &stored, &target)))
                .collect();
            set(agent, "excludedFolders", Value::Array(rebased));
        }
        set(agent, "workspacePath", json!(target.display().to_string()));
        true
    }

    /// `#reconcileAvatarDirectoryEffect`: `avatars/agents/<bot-id>` moves to `<agent-id>`.
    fn reconcile_avatar_directory(&self, agents: &[Agent], index: usize) {
        let agent = &agents[index];
        let id = agent_id_of(agent);
        let Some(legacy) = unclaimed_legacy_id(agents, id) else { return };
        if legacy == id {
            return;
        }
        let current = self.paths.avatars_root.join(id);
        let legacy_path = self.paths.avatars_root.join(&legacy);
        if fsx::probe_directory(&legacy_path) != Some(true) {
            return;
        }
        match fsx::probe_directory(&current) {
            Some(true) => self.adopt_legacy_avatar_file(agent, &legacy_path, &current),
            Some(false) => {
                if let Err(error) = fsx::rename(&legacy_path, &current) {
                    tracing::warn!(error = %error.message, "Could not move an uploaded agent avatar to its new directory.");
                }
            }
            None => {}
        }
    }

    /// `#adoptLegacyAvatarFileEffect`: the profile's picture file moves into the new folder when it is not there.
    fn adopt_legacy_avatar_file(&self, agent: &Agent, legacy_path: &Path, current: &Path) {
        let Some(url) = text(agent, "avatarUrl").filter(|url| !url.is_empty()) else { return };
        let Some((version, mime_type)) = agent::parse_avatar_url(url, agent_id_of(agent)) else { return };
        let name = format!("{version}.{}", c::avatar_file_extension(&mime_type));
        let moved = fsx::file_exists(&current.join(&name))
            .and_then(|exists| if exists { Ok(()) } else { fsx::rename(&legacy_path.join(&name), &current.join(&name)) });
        if let Err(error) = moved {
            tracing::warn!(error = %error.message, "Could not move an uploaded agent avatar to its new directory.");
        }
    }

    /// `#removeLegacyWorkspaceRootEffect`: unfinished copies in `Bots/` go; an empty `Bots/` goes.
    fn remove_legacy_workspace_root(&self) {
        let root = &self.paths.legacy_agents_root;
        let entries = match fsx::read_dir(root) {
            Ok(entries) => entries,
            Err(error) => {
                if fsx::code(&error) != Some("ENOENT") {
                    tracing::warn!(error = %error.message, "Could not read the legacy workspace root.");
                }
                return;
            }
        };
        for entry in entries.iter().filter(|entry| entry.name.ends_with(".codebot-stage")) {
            if let Err(error) = fsx::rm_all(&root.join(&entry.name)) {
                tracing::warn!(error = %error.message, "Could not remove an unfinished copy under the legacy workspace root.");
            }
        }
        if !entries.iter().all(|entry| entry.name.ends_with(".codebot-stage")) {
            return;
        }
        if let Err(error) = std::fs::remove_dir(root) {
            tracing::warn!(error = %error, "Could not remove the legacy workspace root.");
        }
    }

    /// `#agentByEitherSpelling(id)`.
    fn agent_by_either_spelling(agents: &[Agent], id: &str) -> Option<usize> {
        agents
            .iter()
            .position(|agent| agent_id_of(agent) == id)
            .or_else(|| agents.iter().position(|agent| c::legacy_agent_id(agent_id_of(agent)) == id))
    }

    /// `#readDuplicationMarkerEffect(id)`: the operation and source of a `<id>.pending` marker; None when it cannot
    /// be read.
    pub(super) fn read_duplication_marker(&self, agents: &[Agent], id: &str) -> Option<(String, String)> {
        let contents = fsx::read_text(&self.duplication_marker_path(id)).ok()?;
        let value: Value = crate::files::js_json_parse(&contents).ok()?;
        let marker = value.as_object()?;
        let operation = marker.get("operationId").and_then(Value::as_str).filter(|operation| c::is_uuid_v4(operation))?;
        let source = match marker.get("sourceAgentId") {
            Some(Value::Null) | None => marker.get("sourceBotId"),
            other => other,
        };
        let source = source.and_then(Value::as_str).filter(|source| !source.is_empty())?;
        let source = Self::agent_by_either_spelling(agents, source).map_or(source.to_string(), |index| agent_id_of(&agents[index]).to_string());
        Some((operation.to_string(), source))
    }

    /// `#recoverPendingDuplicationsEffect`: a committed duplication keeps its copy; any other copy and its folders go.
    fn recover_pending_duplications(&self, agents: &mut Vec<Agent>) -> AgentResult<()> {
        for entry in fsx::read_dir(&self.paths.duplications_root)? {
            if !entry.file_type.is_file() {
                continue;
            }
            let Some(id) = entry.name.strip_suffix(".pending") else { continue };
            if !c::is_generated_agent_id(id) {
                continue;
            }
            // The marker stays, so the next start tries it again.
            if let Err(error) = self.recover_duplication(agents, id, &self.paths.duplications_root.join(&entry.name)) {
                tracing::error!(agent_id = id, error = %error.message, "An unfinished copy of an agent could not be settled.");
            }
        }
        Ok(())
    }

    fn recover_duplication(&self, agents: &mut Vec<Agent>, id: &str, marker_file: &Path) -> AgentResult<()> {
        let found = Self::agent_by_either_spelling(agents, id);
        let marker = self.read_duplication_marker(agents, id);
        let agent_id = found.map_or(id.to_string(), |index| agent_id_of(&agents[index]).to_string());
        if let (Some(_), Some((operation, source))) = (found, &marker) {
            let committed = self.committed_duplication_in(agents, operation, source)?;
            if committed.as_ref().and_then(|result| result.get("agent")).and_then(|agent| agent.get("id")).and_then(Value::as_str)
                == Some(agent_id.as_str())
            {
                return fsx::rm_file(marker_file);
            }
        }
        if let Some(index) = found {
            let thread = text(&agents[index], "threadId").filter(|thread| !thread.is_empty()).map(str::to_string);
            let kept: Vec<Agent> = agents.iter().filter(|agent| agent_id_of(agent) != agent_id).cloned().collect();
            let command = format!("agents:duplicate-recovery:{}", uuid::Uuid::new_v4());
            self.db.with(|db| hard_delete_with(db, &command, &agent_id, thread.as_deref(), &kept))?;
            *agents = kept;
        }
        let names = if agent_id == id { vec![id.to_string()] } else { vec![id.to_string(), agent_id.clone()] };
        for root in [&self.paths.agents_root, &self.paths.legacy_agents_root, &self.paths.avatars_root] {
            for name in &names {
                fsx::rm_all(&root.join(name))?;
                fsx::rm_all(&staged(&root.join(name)))?;
            }
        }
        fsx::rm_file(marker_file)
    }

    /// `ProfileCreationRecovery.recover`: an agent of an unfinished profile creation (no `agent-profile:<op>` receipt)
    /// is deleted with its workspace.
    fn recover_profile_creations(&self, agents: &mut Vec<Agent>) -> AgentResult<()> {
        let root = &self.paths.profile_creations_root;
        fsx::mkdir(root)?;
        for entry in fsx::read_dir(root)? {
            if !entry.file_type.is_file() {
                continue;
            }
            let parts: Vec<&str> = entry.name.split('.').collect();
            let [agent_id, operation_id, "pending"] = parts.as_slice() else { continue };
            if !c::is_generated_agent_id(agent_id) || !c::is_uuid_v4(operation_id) {
                continue;
            }
            // The marker stays, so the next start tries it again.
            if let Err(error) = self.recover_profile_creation(agents, agent_id, operation_id, &root.join(&entry.name)) {
                tracing::error!(agent_id, error = %error.message, "An unfinished new agent could not be settled.");
            }
        }
        Ok(())
    }

    fn recover_profile_creation(&self, agents: &mut Vec<Agent>, agent_id: &str, operation_id: &str, marker_file: &Path) -> AgentResult<()> {
        let (receipt, exists) = self.db.with(|db| {
            let receipt = db.command_result(&format!("agent-profile:{operation_id}"))?;
            Ok((receipt, AgentRoster::new(db).get_agent(agent_id)?.is_some()))
        })?;
        match receipt {
            Some(receipt) if exists => {
                let result = c::decode_save_agent_profile_result(Some(&receipt)).map_err(AgentError::new)?;
                if result.get("agent").and_then(|agent| agent.get("id")).and_then(Value::as_str) != Some(agent_id) {
                    return Err(AgentError::new("Profile creation receipt does not match its agent."));
                }
            }
            _ => {
                if exists {
                    self.delete_in(agents, agent_id)?;
                }
                fsx::rm_all(&self.paths.agents_root.join(agent_id))?;
            }
        }
        fsx::rm_file(marker_file)
    }

    /// `#reconcileUnclaimedThreads`: a thread of an agent that has no main thread becomes its main thread.
    fn reconcile_unclaimed_threads(&self, agents: &mut [Agent]) -> AgentResult<()> {
        let unclaimed = self.db.with(|db| AgentRoster::new(db).unclaimed_threads())?;
        if unclaimed.is_empty() {
            return Ok(());
        }
        let mut adopted = 0;
        for thread in &unclaimed {
            let Some(index) = Self::agent_by_either_spelling(agents, &thread.agent_id) else { continue };
            let agent = &mut agents[index];
            if text(agent, "threadId").is_some_and(|thread| !thread.is_empty()) {
                continue;
            }
            set(agent, "threadId", json!(thread.thread_id));
            adopted += 1;
        }
        if adopted > 0 {
            self.persist(agents, "thread.reclaimed", None)?;
        }
        let stranded = unclaimed.len() - adopted;
        if stranded > 0 {
            tracing::warn!(stranded, "Threads remain that no agent claims.");
        }
        Ok(())
    }

    /// `committedAgentDuplication(operationId, sourceAgentId)` on a roster: the stored `{ agent, layout }` of a
    /// committed duplication (with the current profile), None when the operation was not committed.
    pub(super) fn committed_duplication_in(&self, agents: &[Agent], operation_id: &str, source_agent_id: &str) -> AgentResult<Option<Value>> {
        if !c::is_uuid_v4(operation_id) {
            return Err(AgentError::new("Invalid agent duplication operation id."));
        }
        let command = super::duplicate::duplication_command_id(operation_id);
        let Some(value) = self.db.with(|db| db.command_result(&command))? else { return Ok(None) };
        let invalid = || AgentError::new("The agent duplication receipt is invalid.");
        let receipt = value.as_object().ok_or_else(invalid)?;
        let result = receipt.get("result").and_then(Value::as_object);
        let result_agent = result.and_then(|result| match result.get("agent") {
            Some(Value::Null) | None => result.get("bot"),
            other => other,
        });
        let receipt_source = match receipt.get("sourceAgentId") {
            Some(Value::Null) | None => receipt.get("sourceBotId"),
            other => other,
        };
        let layout = result.and_then(|result| result.get("layout"));
        if receipt_source.and_then(Value::as_str) != Some(source_agent_id)
            || result.is_none()
            || !result_agent.is_some_and(agent::is_stored_agent)
            || !c::is_sidebar_layout_snapshot(layout)
        {
            return Err(invalid());
        }
        let result_id = result_agent.and_then(|agent| agent.get("id")).and_then(Value::as_str).unwrap_or_default();
        let Some(current) = agents.iter().find(|agent| agent_id_of(agent) == result_id) else {
            return Err(AgentError::text("error.agent.duplicatedAgentGone"));
        };
        Ok(Some(json!({ "agent": Value::Object(current.clone()), "layout": agent::js_value(layout.cloned().unwrap_or_default()) })))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg_attr(windows, ignore = "the recording has POSIX paths")]
    #[test]
    fn workspace_paths() {
        assert!(is_application_workspace_path("/Users/x/CodeBot/Agents/a1", "a1"));
        assert!(is_application_workspace_path("C:\\Users\\x\\CodeBot\\Bots\\bot-0f8fad5b-d9cb-469f-a165-70867728950e", "agent-0f8fad5b-d9cb-469f-a165-70867728950e"));
        assert!(!is_application_workspace_path("/Users/x/work/a1", "a1"));
        assert!(!is_application_workspace_path("/Users/x/CodeBot/Agents/a1/", "a1"));
        assert_eq!(rebased_folder("/old/CodeBot/Agents/a1/x/y", "/old/CodeBot/Agents/a1", Path::new("/new/Agents/a1")), "/new/Agents/a1/x/y");
        assert_eq!(rebased_folder("/elsewhere", "/old/Agents/a1", Path::new("/new/Agents/a1")), "/elsewhere");
        assert_eq!(rebased_folder("/old/Agents/a1", "/old/Agents/a1", Path::new("/new/Agents/a1")), "/new/Agents/a1");
    }
}
