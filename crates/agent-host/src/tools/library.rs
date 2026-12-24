//! The Library folders of an agent (`library-folder-tools.ts`): the folder of `attach_files_to_response`,
//! `list_library_folders` and `organize_library`. The arguments are checked here; the folders and the rules are the
//! app's ([`AgentLibrary`], set by the core).
use super::env::Res;
use super::host_env::HostEnv;
use super::schema::{Z, one_of, text, text_max};
use crate::host::AgentHost;
use crate::providers::BoxFuture;
use codebot_runtime::tools::{tool_failure, tool_result};
use serde_json::{Value, json};
use std::sync::{Arc, PoisonError};

const NOT_AVAILABLE: &str = "Library folders are not available on this CodeBot.";
/// `LIBRARY_FOLDER_LIMITS`: levels, name, files.
const LEVELS: usize = 5;
const NAME: usize = 80;
const FILES: usize = 2_000;
const FOLDER_PATH_CHARACTERS: usize = LEVELS * (NAME + 1) - 1;
/// `INPUT_LIMITS.identifier`.
const IDENTIFIER: usize = 128;

/// `AgentLibraryFolders`: the Library of the app for the tools of one agent. `stored` is `mailbox.listStoredFiles()`.
pub trait AgentLibrary: Send + Sync {
    /// `placeInLibraryFolder(store, agentId, folder, fileIds)`: `{ path, created }` or `{ placed: false, reason }`.
    fn place(&self, agent_id: &str, folder: &str, file_ids: &[String]) -> BoxFuture<Value>;
    /// `listLibraryFolders(...)`: the folders of the agent, its files in no folder and the files of workflows.
    fn list(&self, agent_id: &str, folder: Option<&str>, stored: Vec<Value>) -> BoxFuture<Result<Value, String>>;
    /// `organizeLibrary(...)`: one change of the folders of the agent.
    fn organize(&self, agent_id: &str, arguments: Value, stored: Vec<Value>) -> BoxFuture<Result<Value, String>>;
}

/// Sets (or clears) the Library of the tools.
pub fn set_library(host: &AgentHost, library: Option<Arc<dyn AgentLibrary>>) {
    *host.tools().library.write().unwrap_or_else(PoisonError::into_inner) = library;
}

fn library(env: &HostEnv) -> Option<Arc<dyn AgentLibrary>> {
    env.host().tools().library.read().unwrap_or_else(PoisonError::into_inner).clone()
}

fn stored_files(env: &HostEnv) -> Vec<Value> {
    env.host().mailbox().with(|mailbox| mailbox.list_stored_files())
}

fn folder_path() -> Z {
    text_max(FOLDER_PATH_CHARACTERS).opt()
}

fn parse(schema: &Z, arguments: Option<&Value>) -> Res<Value> {
    let empty = json!({});
    let arguments = arguments.filter(|arguments| !arguments.is_null()).unwrap_or(&empty);
    schema.safe_parse_reporting(Some(arguments)).map_err(|issues| super::errors::invalid(issues, true))
}

fn answer(result: Result<Value, String>) -> Value {
    result.map_or_else(|error| tool_failure(&error), |value| tool_result(&value))
}

/// `placeInLibraryFolder(libraryFolders, agentId, folder, fileIds)`.
pub async fn place_in_folder(env: &HostEnv, agent_id: &str, folder: &str, file_ids: &[String]) -> Value {
    match library(env) {
        Some(library) => library.place(agent_id, folder, file_ids).await,
        None => json!({ "placed": false, "reason": NOT_AVAILABLE }),
    }
}

/// `list_library_folders`.
pub async fn list(env: &HostEnv, agent_id: &str, arguments: Option<&Value>) -> Res<Value> {
    let args = parse(&Z::strict(vec![("folder", folder_path())]), arguments)?;
    let Some(library) = library(env) else { return Ok(tool_failure(NOT_AVAILABLE)) };
    let folder = args.get("folder").and_then(Value::as_str);
    Ok(answer(library.list(agent_id, folder, stored_files(env)).await))
}

/// `organize_library`: create, rename, move or delete one of the agent's folders, or place files.
pub async fn organize(env: &HostEnv, agent_id: &str, arguments: Option<&Value>) -> Res<Value> {
    let schema = Z::strict(vec![
        ("action", one_of(&["create", "rename", "move", "delete", "place"])),
        ("folder", folder_path()),
        ("name", text_max(NAME).opt()),
        ("to", folder_path()),
        ("files", Z::array(text(1, IDENTIFIER), None, Some(FILES)).opt()),
    ]);
    let args = parse(&schema, arguments)?;
    let Some(library) = library(env) else { return Ok(tool_failure(NOT_AVAILABLE)) };
    Ok(answer(library.organize(agent_id, args, stored_files(env)).await))
}
