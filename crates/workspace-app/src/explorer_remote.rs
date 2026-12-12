//! The explorer channels for another server: the `remote` branches of `explorer-handlers.ts`. The payload is checked
//! and normalized by the parsers of `ipc-explorer.ts` (same order of checks, same texts), then:
//! - `explorer:reveal` fails with `error.explorer.clientUnsupported`;
//! - `explorer:watch` and `explorer:unwatch` answer nothing (`null`);
//! - every other channel needs the server's `explorer-v1` capability (else `error.explorer.serverUnsupported`) and
//!   goes to its team API as `POST <route>` with `{ input }`; the answer must pass the route's check
//!   (`guardedDecoder(isExplorer...)`; `read` also sets `url` to `null`).
//!
//! `codebot_workspace` calls [`call`] for a scoped explorer call whose `serverId` is not `local` (the core's local
//! explorer answers the rest). Parity test: `tests/explorer_remote.rs`, recorded from the Electron handlers by
//! `tools/record-explorer-remote.test.ts`.
use crate::inputs::{IDENTIFIER_LIMIT, PATH_LIMIT, agent_request, is_js_space, js_length};
use crate::remote;
use codebot_app_services::{AppServices, Decoder, ServiceError};
use serde_json::{Map, Value, json};

/// `EXPLORER_CAPABILITY` (`team-protocol/explorer-v1.ts`).
pub const CAPABILITY: &str = "explorer-v1";
/// `error.explorer.serverUnsupported`.
pub const SERVER_UNSUPPORTED: &str = "This server cannot show files. Update the server.";
/// `error.explorer.clientUnsupported`.
pub const CLIENT_UNSUPPORTED: &str = "This OpenBot Code version cannot show the files of a server.";

/// The scoped explorer channels: each has a branch for another server.
pub const CHANNELS: [&str; 15] = [
    "explorer:roots",
    "explorer:list",
    "explorer:stat",
    "explorer:read",
    "explorer:write",
    "explorer:create",
    "explorer:rename",
    "explorer:trash",
    "explorer:reveal",
    "explorer:watch",
    "explorer:unwatch",
    "explorer:git-status",
    "explorer:git-log",
    "explorer:git-commit-files",
    "explorer:git-diff",
];

/// `EXPLORER_LIMITS` of `ipc-explorer.ts`.
mod limits {
    pub const ROOTS: usize = 64;
    pub const NAME: usize = 255;
    pub const DIRECTORY_PAGE: usize = 1_000;
    pub const EDITABLE_BYTES: usize = 5 * 1_024 * 1_024;
    pub const WRITE_CHARACTERS: usize = 16 * 1_024 * 1_024;
    pub const EXPANDED_DIRECTORIES: usize = 1_000;
    pub const GIT_FILES: usize = 5_000;
    pub const GIT_LOG_PAGE: usize = 200;
    pub const GIT_COMMIT_FILES: usize = 2_000;
    pub const GIT_DIFF_BYTES: usize = 2 * 1_024 * 1_024;
    pub const GIT_TEXT: usize = 2_000;
    pub const GIT_REFS: usize = 64;
    pub const GIT_PARENTS: usize = 16;
    pub const GIT_REPOSITORIES: usize = 20;
    /// `INPUT_LIMITS.mimeType`.
    pub const MIME_TYPE: usize = 255;
}

/// `Number.MAX_SAFE_INTEGER`.
const MAX_SAFE_INTEGER: f64 = 9_007_199_254_740_991.0;

const ENTRY_KINDS: [&str; 2] = ["file", "directory"];
const SEPARATORS: [&str; 2] = ["/", "\\"];
const ENCODINGS: [&str; 4] = ["utf8", "utf16le", "utf16be", "latin1"];
const LINE_ENDINGS: [&str; 2] = ["lf", "crlf"];
const FILE_KINDS: [&str; 7] = ["text", "image", "svg", "pdf", "audio", "video", "binary"];
const GIT_STATES: [&str; 3] = ["ready", "not-repository", "git-missing"];
const GIT_CHANGES: [&str; 7] = ["added", "modified", "deleted", "renamed", "untracked", "conflicted", "ignored"];

// The checks of `runtime-values.ts` and `ipc-bounded-values.ts`. A missing key is `None` (JavaScript's `undefined`).

fn record(value: &Value) -> Option<&Map<String, Value>> {
    value.as_object()
}

fn bounded(value: Option<&Value>, maximum: usize) -> bool {
    value.and_then(Value::as_str).is_some_and(|text| js_length(text) <= maximum)
}

fn is_boolean(value: Option<&Value>) -> bool {
    value.is_some_and(Value::is_boolean)
}

/// `isFiniteNumber`: JSON numbers are finite.
fn is_number(value: Option<&Value>) -> bool {
    value.is_some_and(Value::is_number)
}

fn one_of(value: Option<&Value>, names: &[&str]) -> bool {
    value.and_then(Value::as_str).is_some_and(|name| names.contains(&name))
}

fn is_null(value: Option<&Value>) -> bool {
    value.is_some_and(Value::is_null)
}

fn identifier(value: Option<&Value>) -> bool {
    bounded(value, IDENTIFIER_LIMIT) && value.and_then(Value::as_str).is_some_and(|text| !text.is_empty())
}

/// `isPath`: 1 to 4096 units, no NUL.
fn is_path(value: Option<&Value>) -> bool {
    bounded(value, PATH_LIMIT) && value.and_then(Value::as_str).is_some_and(|text| !text.is_empty() && !text.contains('\0'))
}

/// `integerInRange(value, minimum, maximum)`.
fn integer_in_range(value: Option<&Value>, minimum: f64, maximum: f64) -> bool {
    value.and_then(Value::as_f64).is_some_and(|number| number.fract() == 0.0 && number >= minimum && number <= maximum)
}

fn list_of(value: Option<&Value>, limit: usize, each: impl Fn(&Value) -> bool) -> bool {
    value.and_then(Value::as_array).is_some_and(|items| items.len() <= limit && items.iter().all(each))
}

/// `isExplorerGitHash`: 4 to 64 lower-case hex digits.
fn is_git_hash(value: Option<&Value>) -> bool {
    value.and_then(Value::as_str).is_some_and(|hash| {
        (4..=64).contains(&hash.len()) && hash.bytes().all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    })
}

fn is_git_text(value: Option<&Value>) -> bool {
    bounded(value, limits::GIT_TEXT)
}

fn nullable(value: Option<&Value>, check: impl Fn(Option<&Value>) -> bool) -> bool {
    is_null(value) || check(value)
}

// The answer checks of the routes.

fn is_root(value: &Value) -> bool {
    record(value).is_some_and(|root| is_path(root.get("path")) && bounded(root.get("name"), PATH_LIMIT))
}

/// `isExplorerRoots`.
pub fn is_roots(value: &Value) -> bool {
    record(value).is_some_and(|roots| {
        list_of(roots.get("roots"), limits::ROOTS, is_root) && one_of(roots.get("separator"), &SEPARATORS)
    })
}

/// `isExplorerEntry`.
pub fn is_entry(value: &Value) -> bool {
    record(value).is_some_and(|entry| {
        bounded(entry.get("name"), PATH_LIMIT)
            && is_path(entry.get("path"))
            && one_of(entry.get("kind"), &ENTRY_KINDS)
            && is_number(entry.get("size"))
            && is_number(entry.get("modifiedAt"))
            && is_boolean(entry.get("symlink"))
    })
}

/// `isExplorerEntryOrNull`.
pub fn is_entry_or_null(value: &Value) -> bool {
    value.is_null() || is_entry(value)
}

/// `isExplorerDirectory`.
pub fn is_directory(value: &Value) -> bool {
    record(value).is_some_and(|directory| {
        is_path(directory.get("path"))
            && list_of(directory.get("entries"), limits::DIRECTORY_PAGE, is_entry)
            && is_number(directory.get("offset"))
            && is_number(directory.get("total"))
            && is_boolean(directory.get("more"))
    })
}

fn is_text(value: &Value) -> bool {
    record(value).is_some_and(|text| {
        bounded(text.get("content"), limits::EDITABLE_BYTES)
            && one_of(text.get("encoding"), &ENCODINGS)
            && is_boolean(text.get("bom"))
            && one_of(text.get("lineEnding"), &LINE_ENDINGS)
            && is_boolean(text.get("mixedLineEndings"))
            && is_boolean(text.get("readOnly"))
            && is_boolean(text.get("truncated"))
    })
}

/// `isExplorerFileUrl`: `/^codebot-attachment:\/\/explorer\/[^\s]+$/u`, at most 16384 units.
pub fn is_file_url(value: Option<&Value>) -> bool {
    bounded(value, PATH_LIMIT * 4)
        && value.and_then(Value::as_str).is_some_and(|url| {
            url.strip_prefix("codebot-attachment://explorer/")
                .is_some_and(|rest| !rest.is_empty() && !rest.chars().any(is_js_space))
        })
}

/// `isExplorerFile`.
pub fn is_file(value: &Value) -> bool {
    record(value).is_some_and(|file| {
        is_path(file.get("path"))
            && bounded(file.get("name"), PATH_LIMIT)
            && bounded(file.get("mimeType"), limits::MIME_TYPE)
            && one_of(file.get("kind"), &FILE_KINDS)
            && is_number(file.get("size"))
            && is_number(file.get("modifiedAt"))
            && nullable(file.get("text"), |text| text.is_some_and(is_text))
            && nullable(file.get("url"), is_file_url)
    })
}

/// `isExplorerWriteResult`.
pub fn is_write_result(value: &Value) -> bool {
    let Some(result) = record(value) else { return false };
    if !is_number(result.get("modifiedAt")) || !is_number(result.get("size")) {
        return false;
    }
    match result.get("outcome").and_then(Value::as_str) {
        Some("saved") => one_of(result.get("encoding"), &ENCODINGS),
        Some("conflict") => is_boolean(result.get("exists")),
        _ => false,
    }
}

fn is_git_change_or_null(value: Option<&Value>) -> bool {
    nullable(value, |change| one_of(change, &GIT_CHANGES))
}

fn is_git_file(value: &Value) -> bool {
    record(value).is_some_and(|file| {
        is_path(file.get("path"))
            && bounded(file.get("relativePath"), PATH_LIMIT)
            && is_git_change_or_null(file.get("index"))
            && is_git_change_or_null(file.get("worktree"))
            && nullable(file.get("originalPath"), is_path)
            && is_boolean(file.get("directory"))
    })
}

fn is_git_branch(value: &Value) -> bool {
    record(value).is_some_and(|branch| {
        nullable(branch.get("name"), is_git_text)
            && nullable(branch.get("head"), is_git_text)
            && nullable(branch.get("upstream"), is_git_text)
            && is_number(branch.get("ahead"))
            && is_number(branch.get("behind"))
    })
}

/// `isExplorerGitStatus`.
pub fn is_git_status(value: &Value) -> bool {
    record(value).is_some_and(|status| {
        one_of(status.get("state"), &GIT_STATES)
            && is_path(status.get("root"))
            && nullable(status.get("repository"), is_path)
            && nullable(status.get("branch"), |branch| branch.is_some_and(is_git_branch))
            && list_of(status.get("files"), limits::GIT_FILES, is_git_file)
            && is_boolean(status.get("truncated"))
            && status
                .get("repositories")
                .is_none_or(|list| list_of(Some(list), limits::GIT_REPOSITORIES, |path| is_path(Some(path))))
    })
}

fn is_git_commit(value: &Value) -> bool {
    record(value).is_some_and(|commit| {
        is_git_hash(commit.get("hash"))
            && is_git_hash(commit.get("shortHash"))
            && is_git_text(commit.get("subject"))
            && is_git_text(commit.get("author"))
            && is_number(commit.get("authoredAt"))
            && list_of(commit.get("refs"), limits::GIT_REFS, |text| is_git_text(Some(text)))
            && list_of(commit.get("parents"), limits::GIT_PARENTS, |hash| is_git_hash(Some(hash)))
    })
}

/// `isExplorerGitLog`.
pub fn is_git_log(value: &Value) -> bool {
    record(value).is_some_and(|log| {
        one_of(log.get("state"), &GIT_STATES)
            && list_of(log.get("commits"), limits::GIT_LOG_PAGE, is_git_commit)
            && is_boolean(log.get("more"))
            && log.get("allBranches").is_none_or(Value::is_boolean)
            && log.get("fetchError").is_none_or(|text| is_git_text(Some(text)))
    })
}

fn is_git_commit_file(value: &Value) -> bool {
    record(value).is_some_and(|file| {
        is_path(file.get("path"))
            && bounded(file.get("relativePath"), PATH_LIMIT)
            && one_of(file.get("change"), &GIT_CHANGES)
            && nullable(file.get("originalPath"), is_path)
    })
}

/// `isExplorerGitCommitFiles`.
pub fn is_git_commit_files(value: &Value) -> bool {
    record(value).is_some_and(|files| {
        one_of(files.get("state"), &GIT_STATES)
            && list_of(files.get("files"), limits::GIT_COMMIT_FILES, is_git_commit_file)
            && is_boolean(files.get("truncated"))
    })
}

/// `isExplorerGitDiff`.
pub fn is_git_diff(value: &Value) -> bool {
    let diff_text = |value: Option<&Value>| nullable(value, |text| bounded(text, limits::GIT_DIFF_BYTES));
    record(value).is_some_and(|diff| {
        one_of(diff.get("state"), &GIT_STATES)
            && is_path(diff.get("path"))
            && diff_text(diff.get("original"))
            && diff_text(diff.get("modified"))
            && is_boolean(diff.get("binary"))
            && is_boolean(diff.get("tooLarge"))
    })
}

/// `guardedDecoder(guard, label)`.
fn guarded(value: &Value, guard: fn(&Value) -> bool, label: &str) -> Result<Value, String> {
    if guard(value) { Ok(value.clone()) } else { Err(format!("Invalid {label}.")) }
}

fn decode_roots(value: &Value) -> Result<Value, String> {
    guarded(value, is_roots, "explorer roots response")
}
fn decode_directory(value: &Value) -> Result<Value, String> {
    guarded(value, is_directory, "explorer directory response")
}
fn decode_entry_or_null(value: &Value) -> Result<Value, String> {
    guarded(value, is_entry_or_null, "explorer entry response")
}
fn decode_entry(value: &Value) -> Result<Value, String> {
    guarded(value, is_entry, "explorer entry response")
}
fn decode_write(value: &Value) -> Result<Value, String> {
    guarded(value, is_write_result, "explorer write response")
}
fn decode_git_status(value: &Value) -> Result<Value, String> {
    guarded(value, is_git_status, "explorer git status response")
}
fn decode_git_log(value: &Value) -> Result<Value, String> {
    guarded(value, is_git_log, "explorer git log response")
}
fn decode_git_commit_files(value: &Value) -> Result<Value, String> {
    guarded(value, is_git_commit_files, "explorer git commit response")
}
fn decode_git_diff(value: &Value) -> Result<Value, String> {
    guarded(value, is_git_diff, "explorer git diff response")
}
/// `decodeNothing`: any answer, the result is `undefined` (`null`).
fn decode_nothing(_value: &Value) -> Result<Value, String> {
    Ok(Value::Null)
}
/// `decodeFile`: the file without its address on the server (`url: null`).
pub fn decode_file(value: &Value) -> Result<Value, String> {
    let mut file = guarded(value, is_file, "explorer file response")?;
    if let Some(file) = file.as_object_mut() {
        file.insert("url".to_owned(), Value::Null);
    }
    Ok(file)
}

/// The decoder of a check by its name in the fixture (`roots`, `directory`, ...), for the tests.
pub fn guard_named(name: &str) -> Option<fn(&Value) -> bool> {
    Some(match name {
        "roots" => is_roots,
        "directory" => is_directory,
        "entry" => is_entry,
        "entryOrNull" => is_entry_or_null,
        "file" => is_file,
        "write" => is_write_result,
        "gitStatus" => is_git_status,
        "gitLog" => is_git_log,
        "gitCommitFiles" => is_git_commit_files,
        "gitDiff" => is_git_diff,
        _ => return None,
    })
}

// The payload parsers (`parseExplorer...Input`), in the order of their checks. Each gives the normalized input that
// the remote branch sends.

fn invalid(text: &str) -> ServiceError {
    ServiceError::new(text)
}

fn object(pairs: Vec<(&str, Value)>) -> Value {
    Value::Object(pairs.into_iter().map(|(key, value)| (key.to_owned(), value)).collect())
}

fn text(value: Option<&Value>) -> Value {
    value.cloned().unwrap_or(Value::Null)
}

/// `scopeOf`.
fn scope_of(value: &Value) -> Result<Value, ServiceError> {
    let scope = record(value).and_then(|value| value.get("scope"));
    match scope.and_then(record) {
        Some(scope) if identifier(scope.get("agentId")) => Ok(object(vec![("agentId", text(scope.get("agentId")))])),
        _ => Err(invalid("Invalid explorer scope.")),
    }
}

/// `pathOf(value, field)`.
fn path_of(value: &Value, field: &str) -> Result<Value, ServiceError> {
    let path = record(value).and_then(|value| value.get(field));
    if is_path(path) { Ok(text(path)) } else { Err(invalid(&format!("Invalid explorer {field}."))) }
}

/// `parseExplorerScopeInput`.
fn scope_input(value: &Value) -> Result<Value, ServiceError> {
    match record(value) {
        Some(scope) if identifier(scope.get("agentId")) => Ok(object(vec![("agentId", text(scope.get("agentId")))])),
        _ => Err(invalid("Invalid explorer scope.")),
    }
}

/// `parseExplorerPathInput`.
fn path_input(value: &Value) -> Result<Map<String, Value>, ServiceError> {
    let scope = scope_of(value)?;
    let path = path_of(value, "path")?;
    let mut input = Map::new();
    input.insert("scope".to_owned(), scope);
    input.insert("path".to_owned(), path);
    Ok(input)
}

fn field<'a>(value: &'a Value, key: &str) -> Option<&'a Value> {
    record(value).and_then(|value| value.get(key))
}

/// `parseExplorerListInput`.
fn list_input(value: &Value) -> Result<Value, ServiceError> {
    let mut input = path_input(value)?;
    let Some(offset) = field(value, "offset") else { return Ok(Value::Object(input)) };
    if !integer_in_range(Some(offset), 0.0, MAX_SAFE_INTEGER) {
        return Err(invalid("Invalid explorer offset."));
    }
    input.insert("offset".to_owned(), offset.clone());
    Ok(Value::Object(input))
}

/// `isExplorerFileVersion`.
fn file_version(value: &Value) -> Option<Value> {
    let version = record(value)?;
    (is_number(version.get("modifiedAt")) && is_number(version.get("size")))
        .then(|| object(vec![("modifiedAt", text(version.get("modifiedAt"))), ("size", text(version.get("size")))]))
}

/// `parseExplorerWriteInput`.
fn write_input(value: &Value) -> Result<Value, ServiceError> {
    let mut input = path_input(value)?;
    let expected = match field(value, "expected") {
        Some(Value::Null) => Some(Value::Null),
        Some(version) => file_version(version),
        None => None,
    };
    let valid = bounded(field(value, "content"), limits::WRITE_CHARACTERS)
        && one_of(field(value, "encoding"), &ENCODINGS)
        && is_boolean(field(value, "bom"))
        && one_of(field(value, "lineEnding"), &LINE_ENDINGS);
    let (true, Some(expected)) = (valid, expected) else { return Err(invalid("Invalid explorer write input.")) };
    for key in ["content", "encoding", "bom", "lineEnding"] {
        input.insert(key.to_owned(), text(field(value, key)));
    }
    input.insert("expected".to_owned(), expected);
    Ok(Value::Object(input))
}

/// `isEntryName`: 1 to 255 units.
fn is_entry_name(value: Option<&Value>) -> bool {
    bounded(value, limits::NAME) && value.and_then(Value::as_str).is_some_and(|name| !name.is_empty())
}

/// `parseExplorerCreateInput`.
fn create_input(value: &Value) -> Result<Value, ServiceError> {
    if !is_entry_name(field(value, "name")) || !one_of(field(value, "kind"), &ENTRY_KINDS) {
        return Err(invalid("Invalid explorer create input."));
    }
    let scope = scope_of(value)?;
    let parent = path_of(value, "parent")?;
    Ok(object(vec![
        ("scope", scope),
        ("parent", parent),
        ("name", text(field(value, "name"))),
        ("kind", text(field(value, "kind"))),
    ]))
}

/// `parseExplorerRenameInput`.
fn rename_input(value: &Value) -> Result<Value, ServiceError> {
    let mut input = path_input(value)?;
    if !is_entry_name(field(value, "name")) {
        return Err(invalid("Invalid explorer rename input."));
    }
    input.insert("name".to_owned(), text(field(value, "name")));
    Ok(Value::Object(input))
}

/// `parseExplorerWatchInput`.
fn watch_input(value: &Value) -> Result<Value, ServiceError> {
    let expanded = field(value, "expanded");
    if !list_of(expanded, limits::EXPANDED_DIRECTORIES, |path| is_path(Some(path))) {
        return Err(invalid("Invalid explorer watch input."));
    }
    let scope = scope_of(value)?;
    Ok(object(vec![("scope", scope), ("expanded", text(expanded))]))
}

/// `gitInputOf`.
fn git_input(value: &Value) -> Result<Map<String, Value>, ServiceError> {
    let repository = field(value, "repository");
    if repository.is_some_and(|repository| !repository.is_null() && !is_path(Some(repository))) {
        return Err(invalid("Invalid explorer repository."));
    }
    let mut input = Map::new();
    input.insert("scope".to_owned(), scope_of(value)?);
    input.insert("root".to_owned(), path_of(value, "root")?);
    if let Some(repository) = repository.filter(|repository| repository.is_string()) {
        input.insert("repository".to_owned(), repository.clone());
    }
    Ok(input)
}

/// `parseExplorerGitStatusInput`.
fn git_status_input(value: &Value) -> Result<Value, ServiceError> {
    if !is_boolean(field(value, "ignored")) {
        return Err(invalid("Invalid explorer git input."));
    }
    let mut input = git_input(value)?;
    input.insert("ignored".to_owned(), text(field(value, "ignored")));
    Ok(Value::Object(input))
}

/// `parseExplorerGitLogInput`.
fn git_log_input(value: &Value) -> Result<Value, ServiceError> {
    let all_branches = field(value, "allBranches");
    let fetch = field(value, "fetch");
    if record(value).is_none()
        || !integer_in_range(field(value, "skip"), 0.0, MAX_SAFE_INTEGER)
        || !integer_in_range(field(value, "limit"), 1.0, limits::GIT_LOG_PAGE as f64)
        || !all_branches.is_none_or(Value::is_boolean)
        || !fetch.is_none_or(Value::is_boolean)
    {
        return Err(invalid("Invalid explorer git log input."));
    }
    let mut input = git_input(value)?;
    input.insert("skip".to_owned(), text(field(value, "skip")));
    input.insert("limit".to_owned(), text(field(value, "limit")));
    if all_branches == Some(&Value::Bool(true)) {
        input.insert("allBranches".to_owned(), Value::Bool(true));
    }
    if fetch == Some(&Value::Bool(true)) {
        input.insert("fetch".to_owned(), Value::Bool(true));
    }
    Ok(Value::Object(input))
}

/// `parseExplorerGitCommitInput`.
fn git_commit_input(value: &Value) -> Result<Value, ServiceError> {
    if !is_git_hash(field(value, "hash")) {
        return Err(invalid("Invalid explorer git commit input."));
    }
    let mut input = git_input(value)?;
    input.insert("hash".to_owned(), text(field(value, "hash")));
    Ok(Value::Object(input))
}

/// `parseExplorerGitDiffInput`.
fn git_diff_input(value: &Value) -> Result<Value, ServiceError> {
    if record(value).is_none()
        || !nullable(field(value, "hash"), is_git_hash)
        || !nullable(field(value, "originalPath"), is_path)
    {
        return Err(invalid("Invalid explorer git diff input."));
    }
    let mut input = git_input(value)?;
    input.insert("path".to_owned(), path_of(value, "path")?);
    input.insert("hash".to_owned(), text(field(value, "hash")));
    input.insert("originalPath".to_owned(), text(field(value, "originalPath")));
    Ok(Value::Object(input))
}

/// The route of a channel on the server (`EXPLORER_ROUTES`) and the check of its answer.
fn route(method: &str) -> Option<(&'static str, Decoder)> {
    Some(match method {
        "explorer:roots" => ("/v1/explorer/roots", decode_roots),
        "explorer:list" => ("/v1/explorer/list", decode_directory),
        "explorer:stat" => ("/v1/explorer/stat", decode_entry_or_null),
        "explorer:read" => ("/v1/explorer/read", decode_file),
        "explorer:write" => ("/v1/explorer/write", decode_write),
        "explorer:create" => ("/v1/explorer/create", decode_entry),
        "explorer:rename" => ("/v1/explorer/rename", decode_entry),
        "explorer:trash" => ("/v1/explorer/trash", decode_nothing),
        "explorer:git-status" => ("/v1/explorer/git/status", decode_git_status),
        "explorer:git-log" => ("/v1/explorer/git/log", decode_git_log),
        "explorer:git-commit-files" => ("/v1/explorer/git/commit-files", decode_git_commit_files),
        "explorer:git-diff" => ("/v1/explorer/git/diff", decode_git_diff),
        _ => return None,
    })
}

/// The payload parser of a channel.
pub fn parse_input(method: &str, payload: &Value) -> Result<Value, ServiceError> {
    match method {
        "explorer:roots" | "explorer:unwatch" => scope_input(payload),
        "explorer:list" => list_input(payload),
        "explorer:stat" | "explorer:read" | "explorer:trash" | "explorer:reveal" => {
            path_input(payload).map(Value::Object)
        }
        "explorer:write" => write_input(payload),
        "explorer:create" => create_input(payload),
        "explorer:rename" => rename_input(payload),
        "explorer:watch" => watch_input(payload),
        "explorer:git-status" => git_status_input(payload),
        "explorer:git-log" => git_log_input(payload),
        "explorer:git-commit-files" => git_commit_input(payload),
        "explorer:git-diff" => git_diff_input(payload),
        other => Err(invalid(&format!("Unknown explorer channel {other}."))),
    }
}

/// A scoped explorer call (`{ serverId, payload }`) for another server, as the Electron handler answers it.
pub async fn call(services: &AppServices, method: &str, params: &Value) -> Result<Value, ServiceError> {
    let (server_id, payload) = agent_request(params)?;
    let input = parse_input(method, payload.unwrap_or(&Value::Null))?;
    match method {
        "explorer:reveal" => Err(ServiceError::new(CLIENT_UNSUPPORTED)),
        "explorer:watch" | "explorer:unwatch" => Ok(Value::Null),
        _ => {
            let Some((path, decode)) = route(method) else { return Err(invalid("Unknown explorer channel.")) };
            remote::request(services, &server_id, CAPABILITY, SERVER_UNSUPPORTED, path, json!({ "input": input }), decode)
                .await
        }
    }
}
