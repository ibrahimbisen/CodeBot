//! The `services:*` request methods. Each takes the JSON params and returns the JSON result or a `ServiceError`.
//! `codebot-core` and `services-probe` serve them, and `tests/conformance/fixtures/svc-*.json` / `svcw-*.json` replay
//! through `call`.
//!
//! "Scenario" methods (`*.scenario`, `*.store`, ...) build a scratch folder from `files` (relative path to text or
//! `{"b64": ...}`; `links` makes symlinks on unix), run a list of `ops`, and report each op's result plus the tree
//! left on disk. This is how file based behaviour is compared with the recorded TypeScript output.
//!
//! "Real-path" methods ([`REAL_PATH_METHODS`]) are what the app calls: they take the real workspace and library
//! folders (absolute paths) and run the same functions the scenarios run. Bundles travel as base64 text.
use crate::bitwarden::{self, BitwardenService, BwCli, BwRunner, RunError};
use crate::connectors::{BitwardenRecord, ConnectorKind, ConnectorStore, GitHubRecord, OnePasswordRecord};
use crate::custom_agents::{self as agents, CustomAgentStore, EnvInput, SaveInput};
use crate::model_servers as models;
use crate::skill_install;
use crate::skill_lock::{self, InstallOptions, ResolvedSkill};
use crate::skill_state as skills;
use crate::secret_cipher::AppCipher;
use crate::Cipher;
use crate::{FakeCipher, METHOD_NOT_FOUND, ServiceError};
use base64::Engine;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;

pub const METHODS: &[&str] = &[
    "services:skills.learning",
    "services:skills.managedSync",
    "services:skills.managedList",
    "services:skills.localLibrary",
    "services:skills.installState",
    "services:agents.parseSave",
    "services:agents.parseDelete",
    "services:agents.parseCheck",
    "services:agents.commandForm",
    "services:agents.assertArgs",
    "services:agents.assertWindowsScript",
    "services:agents.store",
    "services:bw.scenario",
    "services:bw.serverAddress",
    "services:bw.itemMatches",
    "services:models.prometheus",
    "services:models.gpu",
    "services:models.parseModelList",
    "services:models.parsers",
    "services:models.measure",
    "services:models.hostScan",
    "services:models.measureServer",
    "services:connectors.githubConfig",
    "services:connectors.store",
    "services:skills.listInstalled",
    "services:skills.listForChatTags",
    "services:skills.lockedIds",
    "services:skills.versionIds",
    "services:skills.installedRevision",
    "services:skills.packFolders",
    "services:skills.install",
    "services:skills.uninstall",
    "services:skills.setEnabled",
    "services:skills.library.list",
    "services:skills.library.get",
    "services:skills.library.revisions",
    "services:skills.library.bundle",
    "services:skills.library.createFromBundle",
    "services:skills.library.reviseFromBundle",
    "services:skills.library.createFromSource",
    "services:skills.library.reviseFromSource",
    "services:skills.library.withdraw",
    "services:secretStorage.prepare",
    "services:secretStorage.canPersist",
    "services:secretStorage.encrypt",
    "services:secretStorage.decrypt",
    "services:agents.load",
    "services:agents.save",
    "services:agents.remove",
    "services:connectors.load",
    "services:connectors.write",
    "services:connectors.clear",
];

/// The methods of [`METHODS`] that read and write the app's secrets with the real cipher (`secret_cipher`: Electron
/// `safeStorage` and the key file) on real paths: the secret cipher itself, `custom-agents.json` and the three
/// connector files. Each takes `storage` (see `secret_cipher::StorageParams`); results carry `keyFileMade`. They can
/// fail with `NOT_RUN` (nothing changed) when Rust has no key; the app then runs its TypeScript code.
/// `src/main/rust-bridge/services-secrets.test.ts` compares them with the TypeScript stores.
pub const SECRET_STORE_METHODS: &[&str] = &[
    "services:secretStorage.prepare",
    "services:secretStorage.canPersist",
    "services:secretStorage.encrypt",
    "services:secretStorage.decrypt",
    "services:agents.load",
    "services:agents.save",
    "services:agents.remove",
    "services:connectors.load",
    "services:connectors.write",
    "services:connectors.clear",
];

/// The methods of [`METHODS`] that work on the real folders named in their params (absolute paths). They have no
/// fixtures of their own: each runs the functions a scenario op runs (`installState` ops `list`, `install`, ...,
/// `localLibrary` ops), and `tests/real_paths.rs` plus `src/main/rust-bridge/services-skills.test.ts` check them.
pub const REAL_PATH_METHODS: &[&str] = &[
    "services:skills.listInstalled",
    "services:skills.listForChatTags",
    "services:skills.lockedIds",
    "services:skills.versionIds",
    "services:skills.installedRevision",
    "services:skills.packFolders",
    "services:skills.install",
    "services:skills.uninstall",
    "services:skills.setEnabled",
    "services:skills.library.list",
    "services:skills.library.get",
    "services:skills.library.revisions",
    "services:skills.library.bundle",
    "services:skills.library.createFromBundle",
    "services:skills.library.reviseFromBundle",
    "services:skills.library.createFromSource",
    "services:skills.library.reviseFromSource",
    "services:skills.library.withdraw",
];

/// The methods of [`METHODS`] that read other hosts for the app: `services:models.measureServer` reads a local model
/// server over HTTP (`model_server_http`). No fixtures: `tests/model_server_http.rs` serves real HTTP answers, and
/// `src/main/rust-bridge/services-models.test.ts` compares the readings with the TypeScript reader.
pub const HOST_METHODS: &[&str] = &["services:models.measureServer"];

fn invalid(text: impl Into<String>) -> ServiceError {
    ServiceError::invalid(text)
}

fn field<'a>(params: &'a Value, name: &str) -> Result<&'a Value, ServiceError> {
    params.get(name).ok_or_else(|| invalid(format!("Missing parameter {name}.")))
}

fn str_field<'a>(params: &'a Value, name: &str) -> Result<&'a str, ServiceError> {
    field(params, name)?.as_str().ok_or_else(|| invalid(format!("Parameter {name} must be text.")))
}

fn opt_str<'a>(params: &'a Value, name: &str) -> Option<&'a str> {
    params.get(name).and_then(Value::as_str)
}

fn string_list(value: Option<&Value>) -> Vec<String> {
    value.and_then(Value::as_array).map(|l| l.iter().filter_map(|v| v.as_str().map(str::to_owned)).collect()).unwrap_or_default()
}

// ---- scratch folders --------------------------------------------------------------------------------------

struct Scratch {
    root: PathBuf,
}

impl Scratch {
    fn new(files: Option<&Value>, links: Option<&Value>) -> Result<Self, ServiceError> {
        let root = std::env::temp_dir().join(format!("codebot-services-{}", uuid::Uuid::new_v4()));
        let root = {
            std::fs::create_dir_all(&root)?;
            std::fs::canonicalize(&root)?
        };
        let scratch = Self { root };
        if let Some(Value::Object(map)) = files {
            for (name, content) in map {
                let path = scratch.root.join(name);
                if let Some(parent) = path.parent() {
                    std::fs::create_dir_all(parent)?;
                }
                match content {
                    Value::String(text) => std::fs::write(&path, text)?,
                    Value::Object(o) if o.get("dir") == Some(&Value::Bool(true)) => std::fs::create_dir_all(&path)?,
                    Value::Object(o) => {
                        let b64 = o.get("b64").and_then(Value::as_str).ok_or_else(|| invalid("Bad file entry."))?;
                        std::fs::write(&path, base64::engine::general_purpose::STANDARD.decode(b64).map_err(|_| invalid("Bad base64."))?)?;
                        #[cfg(unix)]
                        if o.get("exec") == Some(&Value::Bool(true)) {
                            use std::os::unix::fs::PermissionsExt;
                            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755))?;
                        }
                    }
                    _ => return Err(invalid("Bad file entry.")),
                }
            }
        }
        #[cfg(unix)]
        if let Some(Value::Object(map)) = links {
            for (name, target) in map {
                let path = scratch.root.join(name);
                if let Some(parent) = path.parent() {
                    std::fs::create_dir_all(parent)?;
                }
                let target = target.as_str().unwrap_or_default().replace("${ROOT}", &scratch.root.to_string_lossy());
                std::os::unix::fs::symlink(target, path)?;
            }
        }
        let _ = links;
        Ok(scratch)
    }

    fn path(&self, relative: &str) -> PathBuf {
        self.root.join(relative)
    }

    /// Replaces the scratch path in text with `${ROOT}` so results do not hold the random folder.
    fn scrub(&self, text: &str) -> String {
        text.replace(&*self.root.to_string_lossy(), "${ROOT}")
    }

    fn relative(&self, path: &str) -> String {
        path.strip_prefix(&*self.root.to_string_lossy()).map(|p| p.trim_start_matches(['/', '\\']).to_owned()).unwrap_or_else(|| path.to_owned())
    }

    /// Every file and folder under the root: folders end with `/` and map to "", text files to their text,
    /// zip and binary files to `sha256:<hex>`.
    fn tree(&self) -> Value {
        self.tree_with(false)
    }

    /// With `zip_contents`, a zip maps to a hash of its unpacked files (names, content hashes, executable bits)
    /// instead of its bytes, because two zip writers never produce the same bytes.
    fn tree_with(&self, zip_contents: bool) -> Value {
        let mut out = Map::new();
        fn zip_digest(bytes: &[u8]) -> Option<String> {
            let archive = codebot_catalog::skills::read_skill_archive(bytes).ok()?;
            let listing: Vec<String> = archive
                .files
                .iter()
                .map(|(name, data)| format!("{name}|{:x}|{}", Sha256::digest(data), u8::from(archive.executable.contains(name))))
                .collect();
            Some(format!("zip:{:x}", Sha256::digest(listing.join("\n").as_bytes())))
        }
        fn walk(dir: &Path, root: &Path, zip_contents: bool, out: &mut Map<String, Value>) {
            let mut entries: Vec<_> = std::fs::read_dir(dir).map(|r| r.filter_map(Result::ok).collect()).unwrap_or_default();
            entries.sort_by_key(|e| e.file_name());
            for entry in entries {
                let path = entry.path();
                let name = path.strip_prefix(root).unwrap_or(&path).to_string_lossy().replace('\\', "/");
                let Ok(meta) = std::fs::symlink_metadata(&path) else { continue };
                if meta.file_type().is_symlink() {
                    out.insert(name, Value::String("<link>".into()));
                } else if meta.is_dir() {
                    out.insert(format!("{name}/"), Value::String(String::new()));
                    walk(&path, root, zip_contents, out);
                } else if let Ok(bytes) = std::fs::read(&path) {
                    let text = String::from_utf8(bytes.clone()).ok().filter(|_| !name.ends_with(".zip"));
                    let zipped = if zip_contents && name.ends_with(".zip") { zip_digest(&bytes) } else { None };
                    out.insert(
                        name,
                        Value::String(
                            zipped.or(text).unwrap_or_else(|| format!("sha256:{}", Sha256::digest(&bytes).iter().map(|b| format!("{b:02x}")).collect::<String>())),
                        ),
                    );
                }
            }
        }
        walk(&self.root, &self.root, zip_contents, &mut out);
        Value::Object(out)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

/// `{"error": "..."}` for a failed op, `{"ok": value}` otherwise: the comparable shape of one op.
fn op_result(result: Result<Value, ServiceError>, scratch: &Scratch) -> Value {
    match result {
        Ok(value) => json!({ "ok": value }),
        Err(error) => json!({ "error": scratch.scrub(&error.message) }),
    }
}

fn ops_of(params: &Value) -> Vec<Value> {
    params.get("ops").and_then(Value::as_array).cloned().unwrap_or_default()
}

// ---- skills -----------------------------------------------------------------------------------------------

fn skills_learning(params: &Value) -> Result<Value, ServiceError> {
    let scratch = Scratch::new(params.get("files"), params.get("links"))?;
    let path = scratch.path("pref.json");
    let results: Vec<Value> = ops_of(params)
        .iter()
        .map(|op| {
            let result = match op["op"].as_str() {
                Some("load") => skills::load_learning_mode(&path).map(Value::String),
                Some("set") => skills::set_learning_mode(&path, op["mode"].as_str().unwrap_or_default()).map(Value::String),
                _ => Err(invalid("Unknown op.")),
            };
            op_result(result, &scratch)
        })
        .collect();
    Ok(json!({ "results": results, "tree": scratch.tree() }))
}

fn skills_managed_sync(params: &Value) -> Result<Value, ServiceError> {
    let scratch = Scratch::new(params.get("files"), params.get("links"))?;
    let slug = str_field(params, "slug")?;
    let content = skills::read_managed_content(&scratch.path("source.md"), slug).map_err(|e| ServiceError::failed(scratch.scrub(&e.message)));
    let content = match content {
        Ok(c) => c,
        Err(_) => {
            let runs = params.get("runs").and_then(Value::as_u64).unwrap_or(1);
            let outcomes: Vec<Value> = (0..runs).map(|_| json!({ "workspaceFailure": true })).collect();
            return Ok(json!({ "outcomes": outcomes, "tree": scratch.tree() }));
        }
    };
    let workspace = scratch.path(opt_str(params, "workspace").unwrap_or("ws"));
    // Each op syncs again, like the app does on every agent start.
    let runs = params.get("runs").and_then(Value::as_u64).unwrap_or(1);
    let mut outcomes = Vec::new();
    for _ in 0..runs {
        outcomes.push(match skills::sync_targets(&workspace, &content, slug) {
            Ok(o) => json!({
                "collisions": o.collisions.iter().map(|c| scratch.relative(c)).collect::<Vec<_>>(),
                "failures": o.failures.iter().map(|(t, _)| scratch.relative(t)).collect::<Vec<_>>(),
            }),
            Err(_) => json!({ "workspaceFailure": true }),
        });
    }
    Ok(json!({ "outcomes": outcomes, "tree": scratch.tree() }))
}

fn skills_managed_list(params: &Value) -> Result<Value, ServiceError> {
    let scratch = Scratch::new(params.get("files"), params.get("links"))?;
    let workspace = scratch.path(opt_str(params, "workspace").unwrap_or("ws"));
    let reads = string_list(params.get("reads"));
    Ok(match skills::list_managed_for_chat(&workspace, &reads) {
        Ok(list) => json!({ "skills": list }),
        Err(_) => json!({ "workspaceFailure": true }),
    })
}

/// The comparable form of a skill detail: the file time is replaced.
fn normalize_detail(value: &mut Value, bundle_hash: bool) {
    match value {
        Value::Object(map) => {
            if map.contains_key("updatedAt") {
                map.insert("updatedAt".into(), Value::String("<time>".into()));
            }
            if bundle_hash && map.contains_key("bundleSha256") {
                map.insert("bundleSha256".into(), Value::String("<sha>".into()));
            }
            map.values_mut().for_each(|v| normalize_detail(v, bundle_hash));
        }
        Value::Array(list) => list.iter_mut().for_each(|v| normalize_detail(v, bundle_hash)),
        _ => {}
    }
}

fn skills_local_library(params: &Value) -> Result<Value, ServiceError> {
    let scratch = Scratch::new(params.get("files"), params.get("links"))?;
    let library = skills::LocalSkillLibrary::new(scratch.path("library"));
    let zip_contents = params.get("zipContents").and_then(Value::as_bool).unwrap_or(false);
    let workspace = scratch.path(opt_str(params, "workspace").unwrap_or("ws"));
    // The one agent of this scenario; an op naming another agent finds none.
    let workspace_of = |op: &Value| (op["agent"].as_str().unwrap_or("agent-1") == "agent-1").then(|| workspace.clone());
    let bytes = |op: &Value| {
        base64::engine::general_purpose::STANDARD.decode(op["b64"].as_str().unwrap_or_default()).map_err(|_| invalid("Bad base64."))
    };
    let results: Vec<Value> = ops_of(params)
        .iter()
        .map(|op| {
            let id = op["id"].as_str().unwrap_or_default();
            let result = match op["op"].as_str() {
                Some("list") => library.list_with_unreadable(),
                Some("get") => library.get(id, op["revision"].as_i64()),
                Some("revisions") => library.revisions(id).map(|r| json!(r)),
                Some("create") => bytes(op).and_then(|b| library.create_from_bundle(&b, op["newId"].as_str().map(str::to_owned))),
                Some("revise") => bytes(op).and_then(|b| library.revise_from_bundle(id, op["expected"].as_i64().unwrap_or(0), &b)),
                Some("createSource") => {
                    library.create_from_source(workspace_of(op).as_deref(), op["source"].as_str().unwrap_or_default(), op["newId"].as_str().map(str::to_owned))
                }
                Some("reviseSource") => {
                    library.revise_from_source(workspace_of(op).as_deref(), id, op["expected"].as_i64().unwrap_or(0), op["source"].as_str().unwrap_or_default())
                }
                Some("withdraw") => library.withdraw(id, op["revision"].as_i64().unwrap_or(0)).map(|()| Value::Null),
                Some("bundleSha") => library
                    .bundle(id, op["revision"].as_i64().unwrap_or(0))
                    .map(|b| Value::String(Sha256::digest(&b).iter().map(|x| format!("{x:02x}")).collect())),
                _ => Err(invalid("Unknown op.")),
            };
            let mut shown = op_result(result, &scratch);
            normalize_detail(&mut shown, zip_contents);
            shown
        })
        .collect();
    Ok(json!({ "results": results, "tree": scratch.tree_with(zip_contents) }))
}

/// `SkillMarketplaceService` over a lock file: install tracking (`list` = listInstalled, `lockedIds`, `revision`,
/// `packFolders`), lock writes (`install` = installResolved with a given detail and bundle, `installLocal`, `uninstall`,
/// `setEnabled`) and `chatTags` (listInstalledForChatTags; home skills come from `home/` of the scratch folder).
fn skills_install_state(params: &Value) -> Result<Value, ServiceError> {
    let scratch = Scratch::new(params.get("files"), params.get("links"))?;
    let workspace = scratch.path(opt_str(params, "workspace").unwrap_or("ws"));
    let provider = folder_provider(params);
    let known = params.get("available").and_then(Value::as_object).cloned().unwrap_or_default();
    // Local skills ask the local library for their newest revision; GitHub skills are never asked (TypeScript:
    // no GitHub reader here); the others ask the catalog, which `available` stands in for.
    let library = skills::LocalSkillLibrary::new(scratch.path("library"));
    let available = |id: &str| {
        if id.starts_with("local-skill-") {
            return library.get(id, None).ok().and_then(|d| d["version"].as_f64());
        }
        if id.starts_with("github:") {
            return None;
        }
        known.get(id).and_then(Value::as_f64)
    };
    let install = |detail: &Value, bytes: &[u8], replace_modified: bool, accept_update: bool| -> Result<Value, ServiceError> {
        let options = InstallOptions { replace_modified, accept_update, library: Some(&library), limit: skill_lock::AGENT_SKILLS_LIMIT };
        skill_lock::install(&workspace, &ResolvedSkill::from_detail(detail)?, bytes, &options).map(|installed| installed.skill)
    };
    let results: Vec<Value> = ops_of(params)
        .iter()
        .map(|op| {
            let result = match op["op"].as_str() {
                Some("list") => skill_install::list_installed(&workspace, &provider, &available).map(Value::Array),
                Some("lockedIds") => skill_install::read_lock(&workspace).map(|l| json!(l.skills.iter().map(|(k, _)| k.clone()).collect::<Vec<_>>())),
                Some("revision") => skill_install::read_lock(&workspace).map(|l| {
                    let id = op["skillId"].as_str().unwrap_or_default();
                    l.skills.iter().find(|(k, _)| k == id).map_or(Value::Null, |(_, e)| Value::Number(e.version.clone()))
                }),
                Some("packFolders") => skill_install::read_pack_folders(&workspace).map(|m| json!(m)),
                Some("install") => base64::engine::general_purpose::STANDARD
                    .decode(op["b64"].as_str().unwrap_or_default())
                    .map_err(|_| invalid("Bad base64."))
                    .and_then(|bytes| install(&op["detail"], &bytes, op["replaceModified"].as_bool().unwrap_or(false), op["acceptUpdate"].as_bool().unwrap_or(false))),
                Some("installLocal") => {
                    let id = op["skillId"].as_str().unwrap_or_default();
                    let revision = op["revision"].as_i64().unwrap_or(0);
                    library.get(id, Some(revision)).and_then(|detail| library.bundle(id, revision).and_then(|bytes| install(&detail, &bytes, false, false)))
                }
                Some("uninstall") => skill_lock::uninstall(&workspace, op["skillId"].as_str().unwrap_or_default(), op["removeModified"].as_bool().unwrap_or(false))
                    .map(|_| Value::Null),
                Some("setEnabled") => skill_lock::set_enabled(&workspace, op["skillId"].as_str().unwrap_or_default(), op["enabled"].as_bool().unwrap_or(false))
                    .map(|change| change.skill),
                Some("chatTags") => skill_lock::list_for_chat_tags(&workspace, &provider, &scratch.path("home"), op["problems"].as_bool().unwrap_or(false))
                    .map(Value::Array),
                _ => Err(invalid("Unknown op.")),
            };
            op_result(result, &scratch)
        })
        .collect();
    Ok(json!({ "results": results, "tree": scrub_receipts(scratch.tree()) }))
}

static NEW_RECEIPT: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
    regex::Regex::new(r#""receiptId": "[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}""#).expect("regex")
});

/// A new install gets a random receipt id; in the lock text it becomes `<new>` so trees compare.
fn scrub_receipts(mut tree: Value) -> Value {
    if let Some(map) = tree.as_object_mut() {
        for (name, content) in map.iter_mut() {
            if name.ends_with("skills-lock.json")
                && let Value::String(text) = content
            {
                *text = NEW_RECEIPT.replace_all(text, r#""receiptId": "<new>""#).into_owned();
            }
        }
    }
    tree
}

/// The folder scan facts of the agent's provider: `reads`, `cliName`, `allFolders`.
fn folder_provider(params: &Value) -> codebot_catalog::skills::FolderProvider {
    codebot_catalog::skills::FolderProvider {
        reads: string_list(params.get("reads")),
        cli_name: opt_str(params, "cliName").unwrap_or_default().to_owned(),
        all_folders: string_list(params.get("allFolders")),
    }
}

// ---- real paths (the app) --------------------------------------------------------------------------------------------

/// An absolute folder path from the params.
fn path_field(params: &Value, name: &str) -> Result<PathBuf, ServiceError> {
    let path = PathBuf::from(str_field(params, name)?);
    if !path.is_absolute() {
        return Err(invalid(format!("Parameter {name} must be an absolute path.")));
    }
    Ok(path)
}

fn optional_path_field(params: &Value, name: &str) -> Result<Option<PathBuf>, ServiceError> {
    match params.get(name) {
        None | Some(Value::Null) => Ok(None),
        Some(_) => path_field(params, name).map(Some),
    }
}

fn bytes_field(params: &Value, name: &str) -> Result<Vec<u8>, ServiceError> {
    base64::engine::general_purpose::STANDARD.decode(str_field(params, name)?).map_err(|_| invalid(format!("Parameter {name} must be base64.")))
}

fn bool_field(params: &Value, name: &str) -> bool {
    params.get(name).and_then(Value::as_bool).unwrap_or(false)
}

/// A safe integer (`Number.isSafeInteger`) from a JSON number.
fn safe_integer(value: &Value) -> Option<i64> {
    const MAX_SAFE: f64 = 9_007_199_254_740_991.0;
    let number = value.as_number()?;
    number.as_i64().filter(|n| n.unsigned_abs() <= MAX_SAFE as u64).or_else(|| number.as_f64().filter(|f| f.fract() == 0.0 && f.abs() <= MAX_SAFE).map(|f| f as i64))
}

/// A revision for the library. Missing or null is `None` (the latest, where a method allows it). Anything that is not
/// a safe integer becomes 0, so the library refuses it with "Invalid skill revision." at the point the TypeScript code
/// does (after the id check in `bundle` and `withdraw`, before it in `get`).
fn revision_field(params: &Value, name: &str) -> Option<i64> {
    match params.get(name) {
        None | Some(Value::Null) => None,
        Some(value) => Some(safe_integer(value).unwrap_or(0)),
    }
}

fn required_revision(params: &Value, name: &str) -> i64 {
    revision_field(params, name).unwrap_or(0)
}

/// The revision a revise expects. A value that is not a safe integer never equals a revision, like `!==` in TS.
fn expected_revision(params: &Value) -> i64 {
    params.get("expected").and_then(safe_integer).unwrap_or(i64::MIN)
}

fn skills_real(method: &str, params: &Value) -> Result<Value, ServiceError> {
    match method {
        "services:skills.listInstalled" => {
            let workspace = path_field(params, "workspace")?;
            let known = params.get("available").and_then(Value::as_object).cloned().unwrap_or_default();
            let available = |id: &str| known.get(id).and_then(Value::as_f64);
            skill_install::list_installed(&workspace, &folder_provider(params), &available).map(Value::Array)
        }
        "services:skills.listForChatTags" => {
            let workspace = path_field(params, "workspace")?;
            let home = path_field(params, "home")?;
            skill_lock::list_for_chat_tags(&workspace, &folder_provider(params), &home, bool_field(params, "problems")).map(Value::Array)
        }
        "services:skills.lockedIds" => {
            skill_install::read_lock(&path_field(params, "workspace")?).map(|l| json!(l.skills.into_iter().map(|(k, _)| k).collect::<Vec<_>>()))
        }
        "services:skills.versionIds" => skill_lock::version_ids(&path_field(params, "workspace")?).map(|ids| json!(ids)),
        "services:skills.installedRevision" => {
            let id = str_field(params, "skillId")?;
            skill_install::read_lock(&path_field(params, "workspace")?)
                .map(|l| l.skills.into_iter().find(|(k, _)| k == id).map_or(Value::Null, |(_, e)| Value::Number(e.version)))
        }
        "services:skills.packFolders" => skill_install::read_pack_folders(&path_field(params, "workspace")?).map(|m| json!(m)),
        "services:skills.install" => {
            let workspace = path_field(params, "workspace")?;
            let detail = ResolvedSkill::from_detail(field(params, "detail")?)?;
            let bundle = bytes_field(params, "bundle")?;
            let library = match params.get("libraryRoot").and_then(Value::as_str) {
                Some(_) => Some(skills::LocalSkillLibrary::new(path_field(params, "libraryRoot")?)),
                None => None,
            };
            let limit = params.get("limit").and_then(Value::as_u64).map_or(skill_lock::AGENT_SKILLS_LIMIT, |n| n as usize);
            let options = InstallOptions { replace_modified: bool_field(params, "replaceModified"), accept_update: bool_field(params, "acceptUpdate"), library: library.as_ref(), limit };
            skill_lock::install(&workspace, &detail, &bundle, &options).map(|installed| json!({ "skill": installed.skill, "receiptId": installed.receipt_id }))
        }
        "services:skills.uninstall" => {
            skill_lock::uninstall(&path_field(params, "workspace")?, str_field(params, "skillId")?, bool_field(params, "removeModified")).map(Value::Bool)
        }
        "services:skills.setEnabled" => {
            let enabled = field(params, "enabled")?.as_bool().ok_or_else(|| invalid("Parameter enabled must be true or false."))?;
            skill_lock::set_enabled(&path_field(params, "workspace")?, str_field(params, "skillId")?, enabled)
                .map(|change| json!({ "skill": change.skill, "changed": change.changed }))
        }
        library_method => {
            let root = path_field(params, "root")?;
            let library = skills::LocalSkillLibrary::new(root.clone());
            match library_method {
                "services:skills.library.list" => library.list_with_unreadable(),
                "services:skills.library.get" => library.get(str_field(params, "id")?, revision_field(params, "revision")),
                "services:skills.library.revisions" => library.revisions(str_field(params, "id")?).map(|r| json!(r)),
                "services:skills.library.bundle" => library
                    .bundle(str_field(params, "id")?, required_revision(params, "revision"))
                    .map(|bytes| Value::String(base64::engine::general_purpose::STANDARD.encode(bytes))),
                // Writes to one library run one at a time, like its `#writes` semaphore.
                "services:skills.library.createFromBundle" => {
                    let bundle = bytes_field(params, "bundle")?;
                    skill_lock::serialized(&root, || library.create_from_bundle(&bundle, None))
                }
                "services:skills.library.reviseFromBundle" => {
                    let (id, bundle) = (str_field(params, "id")?, bytes_field(params, "bundle")?);
                    let expected = expected_revision(params);
                    skill_lock::serialized(&root, || library.revise_from_bundle(id, expected, &bundle))
                }
                // `workspace` is null when the agent was not found ("Choose a local agent first.", in the TypeScript order).
                "services:skills.library.createFromSource" => {
                    let (workspace, source) = (optional_path_field(params, "workspace")?, str_field(params, "source")?);
                    skill_lock::serialized(&root, || library.create_from_source(workspace.as_deref(), source, None))
                }
                "services:skills.library.reviseFromSource" => {
                    let (workspace, source, id) = (optional_path_field(params, "workspace")?, str_field(params, "source")?, str_field(params, "id")?);
                    let expected = expected_revision(params);
                    skill_lock::serialized(&root, || library.revise_from_source(workspace.as_deref(), id, expected, source))
                }
                "services:skills.library.withdraw" => {
                    let (id, revision) = (str_field(params, "id")?, required_revision(params, "revision"));
                    skill_lock::serialized(&root, || library.withdraw(id, revision)).map(|()| Value::Null)
                }
                other => Err(ServiceError::new(METHOD_NOT_FOUND, format!("Unknown method {other}."))),
            }
        }
    }
}

// ---- custom agents ------------------------------------------------------------------------------------------

fn unit(result: Result<Value, ServiceError>) -> Result<Value, ServiceError> {
    // Errors are part of the comparable outcome of the parse methods: pass them through as errors.
    result
}

fn save_input_json(input: &SaveInput) -> Value {
    serde_json::to_value(input).expect("serializable")
}

fn input_of(value: &Value) -> Result<SaveInput, ServiceError> {
    agents::parse_save(value, "darwin")
}

fn agents_store(params: &Value) -> Result<Value, ServiceError> {
    let scratch = Scratch::new(params.get("files"), params.get("links"))?;
    let can_persist = params.get("canPersist").and_then(Value::as_bool).unwrap_or(true);
    let known = params.get("known").and_then(Value::as_object).cloned().unwrap_or_default();
    let mut store = CustomAgentStore::new(scratch.path("custom-agents.json"), Box::new(FakeCipher { persist: can_persist }), agents::map_resolver(known));
    let results: Vec<Value> = ops_of(params)
        .iter()
        .map(|op| {
            let result = (|| -> Result<Value, ServiceError> {
                match op["op"].as_str() {
                    Some("load") => store.load().map(|()| Value::Null),
                    Some("list") => Ok(Value::Array(store.list())),
                    Some("configs") => Ok(Value::Array(store.configs())),
                    Some("save") => store.save(&input_of(&op["input"])?).map(|()| Value::Null),
                    Some("remove") => store.remove(op["id"].as_str().unwrap_or_default()).map(|()| Value::Null),
                    Some("checkEnv") => {
                        let env: Vec<EnvInput> = serde_json::from_value(op["env"].clone()).map_err(|e| invalid(e.to_string()))?;
                        store.check_env(&env, op["saved"].as_str()).map(|m| Value::Object(m.into_iter().map(|(k, v)| (k, Value::String(v))).collect()))
                    }
                    Some("changesSave") => agents::changes_save(&mut store, &input_of(&op["input"])?).map(Value::Array),
                    Some("changesSaveIfUnchanged") => {
                        agents::changes_save_if_unchanged(&mut store, &input_of(&op["input"])?, op.get("expected").filter(|v| !v.is_null())).map(Value::Array)
                    }
                    Some("changesRemove") => agents::changes_remove(&mut store, op["id"].as_str().unwrap_or_default()).map(Value::Array),
                    _ => Err(invalid("Unknown op.")),
                }
            })();
            op_result(result, &scratch)
        })
        .collect();
    let _ = save_input_json;
    Ok(json!({ "results": results, "tree": scratch.tree() }))
}

// ---- the app's secret stores (real paths, real cipher) -------------------------------------------------------

/// Adds `keyFileMade` (the key file was made during the call; the app logs its warning) to an object result.
fn with_key_file(mut value: Value, cipher: &AppCipher) -> Value {
    if let Value::Object(map) = &mut value {
        map.insert("keyFileMade".to_owned(), cipher.key_file_made());
    }
    value
}

fn secret_storage(method: &str, params: &Value) -> Result<Value, ServiceError> {
    let cipher = AppCipher::from_value(params.get("storage"))?;
    let outcome = match method {
        // The first call of the app: the Keychain prompt (if any) shows now; `false` keeps the app on TypeScript.
        "services:secretStorage.prepare" => {
            return Ok(match cipher.prepare() {
                Ok(()) => json!({ "value": true, "reason": null }),
                Err(reason) => json!({ "value": false, "reason": reason }),
            });
        }
        "services:secretStorage.canPersist" => Ok(json!(cipher.can_persist())),
        "services:secretStorage.encrypt" => cipher.encrypt(str_field(params, "value")?).map(|sealed| json!(base64::engine::general_purpose::STANDARD.encode(sealed))),
        _ => {
            let blob = base64::engine::general_purpose::STANDARD.decode(str_field(params, "value")?).map_err(|_| invalid("Parameter value must be base64."))?;
            cipher.decrypt(&blob).map(Value::String)
        }
    };
    // A cipher failure is a value, so that it can carry `keyFileMade` (Linux makes the key file when a value does not
    // open). `NOT_RUN` stays an error: nothing changed.
    match outcome {
        Ok(value) => Ok(with_key_file(json!({ "value": value }), &cipher)),
        Err(error) if error.code == crate::NOT_RUN => Err(error),
        Err(error) => Ok(with_key_file(json!({ "error": error.message }), &cipher)),
    }
}

/// `CustomAgentStore` on the real file: each call reads the file (the source of truth), runs the change and returns
/// what the TypeScript store keeps in memory (`snapshot`).
fn agents_real(method: &str, params: &Value) -> Result<Value, ServiceError> {
    let cipher = AppCipher::from_value(params.get("storage"))?;
    let path = path_field(params, "path")?;
    let resolve: agents::Resolver = Box::new(|_| None);
    let mut missing = false;
    let store = if method == "services:agents.load" {
        // `load()` keeps the store as it is when there is no file; the app needs to know.
        missing = matches!(std::fs::symlink_metadata(&path), Err(e) if e.kind() == std::io::ErrorKind::NotFound);
        let mut store = CustomAgentStore::new(path, Box::new(cipher.clone()), resolve);
        store.load()?;
        store
    } else {
        // A change works on the state the app holds (`state`: the snapshot of the last call), not on the file.
        let mut store = CustomAgentStore::from_state(path, Box::new(cipher.clone()), resolve, field(params, "state")?)?;
        if method == "services:agents.save" {
            let input: SaveInput = serde_json::from_value(field(params, "input")?.clone()).map_err(|e| invalid(e.to_string()))?;
            store.save(&input)?;
        } else {
            store.remove(str_field(params, "id")?)?;
        }
        store
    };
    let mut snapshot = store.snapshot();
    snapshot["missing"] = json!(missing);
    Ok(with_key_file(snapshot, &cipher))
}

fn connectors_real(method: &str, params: &Value) -> Result<Value, ServiceError> {
    let kind = ConnectorKind::parse(str_field(params, "kind")?).ok_or_else(|| invalid("Unknown connector."))?;
    let path = path_field(params, "path")?;
    if method == "services:connectors.clear" {
        // `rm(path, { force: true })`.
        return match std::fs::remove_file(&path) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.into()),
            _ => Ok(Value::Null),
        };
    }
    let cipher = AppCipher::from_value(params.get("storage"))?;
    fn load<R: crate::connectors::ConnectorRecord>(path: PathBuf, cipher: &AppCipher) -> Result<Value, ServiceError> {
        let mut store = ConnectorStore::<R>::new(path, Box::new(cipher.clone()));
        let error = store.load_checked()?;
        let record = store.read_record().map_or(Value::Null, |r| crate::js::js_numbers(serde_json::to_value(r).expect("serializable")));
        Ok(json!({ "record": record, "error": error }))
    }
    let value = if method == "services:connectors.load" {
        match kind {
            ConnectorKind::GitHub => load::<GitHubRecord>(path, &cipher)?,
            ConnectorKind::OnePassword => load::<OnePasswordRecord>(path, &cipher)?,
            ConnectorKind::Bitwarden => load::<BitwardenRecord>(path, &cipher)?,
        }
    } else {
        // `write(record)`: `JSON.stringify(record)`, sealed, in the `{"version":1,"record":...}` envelope.
        ConnectorStore::<GitHubRecord>::new(path, Box::new(cipher.clone())).write_plain(&crate::js::stringify(field(params, "record")?))?;
        json!({})
    };
    Ok(with_key_file(value, &cipher))
}

// ---- bitwarden ---------------------------------------------------------------------------------------------------

/// One scripted reply: the argument list it answers, the reply (text, or an error object), and whether it was used.
type Rule = (Vec<String>, Option<Value>, bool);

struct ScriptRunner {
    rules: RefCell<Vec<Rule>>,
    calls: Rc<RefCell<Vec<Value>>>,
}

impl BwRunner for ScriptRunner {
    fn run(&self, executable: &str, args: &[String], extra: &BTreeMap<String, String>) -> Result<String, RunError> {
        self.calls.borrow_mut().push(json!({ "executable": executable, "args": args, "env": extra }));
        let mut rules = self.rules.borrow_mut();
        let Some(index) = rules.iter().position(|(a, _, used)| !used && a == args) else { return Err(RunError::Failed) };
        rules[index].2 = true;
        match rules[index].1.clone() {
            Some(Value::String(output)) => Ok(output),
            Some(Value::Object(o)) if o.get("error").and_then(Value::as_str) == Some("backfill") => Err(RunError::KeyIdBackfill),
            _ => Err(RunError::Failed),
        }
    }
}

fn bw_scenario(params: &Value) -> Result<Value, ServiceError> {
    let scratch = Scratch::new(params.get("files"), params.get("links"))?;
    let calls = Rc::new(RefCell::new(Vec::new()));
    let rules = params["script"]
        .as_array()
        .map(|list| list.iter().map(|r| (string_list(r.get("args")), r.get("reply").cloned(), false)).collect())
        .unwrap_or_default();
    let runner = ScriptRunner { rules: RefCell::new(rules), calls: calls.clone() };
    let found = params.get("cliFound").and_then(Value::as_bool).unwrap_or(true);
    let install = params.get("installer").and_then(Value::as_str).map(str::to_owned);
    let find: bitwarden::Finder = Box::new(move |_login_shell| {
        if found {
            Ok(BwCli { executable: "/fake/bw".to_owned(), launch_path: None })
        } else {
            Err(ServiceError::failed(bitwarden::text::CLI_MISSING))
        }
    });
    let host = params.get("host").and_then(Value::as_bool).unwrap_or(false);
    let data_dir = scratch.path("bwdata");
    let host_options = host.then(|| bitwarden::HostOptions {
        store: ConnectorStore::<BitwardenRecord>::new(scratch.path("store.json"), Box::new(FakeCipher { persist: true })),
        data_directory: data_dir.clone(),
        install_cli: install.map(|path| -> bitwarden::Installer { Box::new(move || Ok(path.clone())) }),
    });
    let mut service = BitwardenService::new(Box::new(runner), find, host_options);
    let status_json = |s: &bitwarden::Status| serde_json::to_value(s).expect("serializable");
    let results: Vec<Value> = ops_of(params)
        .iter()
        .map(|op| {
            let result: Result<Value, bitwarden::BwError> = match op["op"].as_str() {
                Some("load") => Ok(json!(service.load())),
                Some("connect") => service.connect(op["key"].as_str().unwrap_or_default()).map(|s| status_json(&s)),
                Some("connectHost") => service
                    .connect_with_api_key(
                        op["serverUrl"].as_str().unwrap_or_default(),
                        op["clientId"].as_str().unwrap_or_default(),
                        op["clientSecret"].as_str().unwrap_or_default(),
                        op["masterPassword"].as_str().unwrap_or_default(),
                        0.0,
                    )
                    .map(|s| status_json(&s)),
                Some("disconnect") => service.disconnect().map(|s| status_json(&s)),
                Some("status") => Ok(status_json(&service.status())),
                Some("logins") => service.logins_for(op["origin"].as_str().unwrap_or_default()).map(|l| match l {
                    Some(list) => bitwarden::logins_json(&list),
                    None => Value::Null,
                }),
                Some("secret") => service
                    .secret_for(op["id"].as_str().unwrap_or_default(), op["origin"].as_str().unwrap_or_default(), op["kind"].as_str().unwrap_or("password"))
                    .map(|s| json!(s)),
                _ => Ok(Value::Null),
            };
            match result {
                Ok(v) => json!({ "ok": v }),
                Err(e) => json!({ "error": e.text() }),
            }
        })
        .collect();
    let mut tree = scratch.tree();
    // The stored record holds a timestamp; compare everything else.
    if let Some(Value::String(file)) = tree.get("store.json").cloned() {
        let sealed = serde_json::from_str::<Value>(&file).ok().and_then(|v| v["record"].as_str().map(str::to_owned));
        let plain = sealed.and_then(|s| base64::engine::general_purpose::STANDARD.decode(s).ok()).and_then(|b| crate::Cipher::decrypt(&FakeCipher { persist: true }, &b).ok());
        if let Some(mut record) = plain.and_then(|p| serde_json::from_str::<Value>(&p).ok()) {
            record["connectedAt"] = json!(0);
            tree["store.json"] = record;
        }
    }
    let calls: Value = serde_json::from_str(&scratch.scrub(&Value::Array(calls.borrow().clone()).to_string())).unwrap_or(Value::Null);
    Ok(json!({ "results": results, "calls": calls, "tree": tree }))
}

// ---- model servers -----------------------------------------------------------------------------------------------

fn samples_json(samples: &[models::Sample]) -> Value {
    Value::Array(
        samples
            .iter()
            .map(|s| {
                let labels: Map<String, Value> = s.labels.iter().map(|(k, v)| (k.clone(), Value::String(v.clone()))).collect();
                json!({ "name": s.name, "labels": labels, "value": s.value })
            })
            .collect(),
    )
}

struct MockReader {
    routes: Map<String, Value>,
    requests: std::sync::Mutex<Vec<Value>>,
}

impl models::ServerReader for MockReader {
    fn read(&self, request: &models::ReadRequest) -> Result<models::Answer, models::ReadFailure> {
        let headers = models::request_headers(request.url, request.credentials, request.accept);
        let authorization = headers.iter().any(|(n, _)| n.eq_ignore_ascii_case("authorization"));
        let mut extra: Vec<String> = headers.iter().filter(|(n, _)| !n.eq_ignore_ascii_case("accept") && !n.eq_ignore_ascii_case("authorization")).map(|(n, _)| n.to_lowercase()).collect();
        extra.sort();
        self.requests.lock().unwrap_or_else(std::sync::PoisonError::into_inner).push(json!({ "url": request.url.as_str(), "authorization": authorization, "extraHeaders": extra, "accept": request.accept }));
        let Some(route) = self.routes.get(request.url.as_str()) else { return Err(models::ReadFailure::Refused) };
        if let Some(kind) = route.get("failure").and_then(Value::as_str) {
            return Err(models::ReadFailure::parse(kind, None));
        }
        let status = route.get("status").and_then(Value::as_u64).unwrap_or(200) as u16;
        match status {
            300..=399 => return Err(models::ReadFailure::Redirect),
            401 | 403 => return Err(models::ReadFailure::Unauthorized(status)),
            s if !(200..300).contains(&s) => return Err(models::ReadFailure::Http(status)),
            _ => {}
        }
        let body = match route.get("body") {
            Some(Value::String(s)) => s.clone(),
            Some(other) => other.to_string(),
            None => String::new(),
        };
        if body.len() > request.body_limit {
            return Err(models::ReadFailure::TooLarge);
        }
        Ok(models::Answer { body, content_type: None, ms: 0 })
    }
}

fn credentials_of(value: Option<&Value>, base_url: &str) -> Option<models::Credentials> {
    let v = value?.as_object()?;
    let headers: Vec<(String, String)> =
        v.get("headers").and_then(Value::as_array).map(|l| l.iter().filter_map(|h| Some((h["name"].as_str()?.to_owned(), h["value"].as_str()?.to_owned()))).collect()).unwrap_or_default();
    models::server_credentials(base_url, v.get("apiKey").and_then(Value::as_str), &headers)
}

fn models_measure(params: &Value) -> Result<Value, ServiceError> {
    let target = field(params, "target")?;
    let base_url = str_field(target, "baseUrl")?.to_owned();
    let gpu_url = target.get("gpuStatusUrl").and_then(Value::as_str).map(str::to_owned);
    let measure_target = models::MeasureTarget {
        credentials: credentials_of(target.get("credentials"), &base_url),
        gpu_credentials: credentials_of(target.get("gpuCredentials"), gpu_url.as_deref().unwrap_or(&base_url)),
        gpu_status_url: gpu_url,
        base_url,
    };
    let opts = field(params, "options")?;
    let options = models::MeasureOptions {
        timeout_ms: opts.get("timeoutMs").and_then(Value::as_u64).unwrap_or(2000),
        known_kind: opts.get("knownKind").and_then(Value::as_str).map(str::to_owned),
        known_version: opts.get("knownVersion").and_then(Value::as_str).map(str::to_owned),
    };
    let reader = MockReader { routes: params.get("routes").and_then(Value::as_object).cloned().unwrap_or_default(), requests: std::sync::Mutex::new(Vec::new()) };
    let reading = models::measure_server(&measure_target, &options, &reader);
    let mut requests = reader.requests.into_inner().unwrap_or_else(std::sync::PoisonError::into_inner);
    requests.sort_by_key(|r| r["url"].as_str().unwrap_or_default().to_owned());
    Ok(json!({ "reading": reading, "requests": requests }))
}

/// `measureServer(target, options)` for the app, read with [`crate::model_server_http::HttpServerReader`]. The target is
/// the TypeScript `MeasureTarget`: the credentials come as `serverCredentials` made them (`origin`, `apiKey`, `headers`).
fn models_measure_server(params: &Value) -> Result<Value, ServiceError> {
    let target = field(params, "target")?;
    let options = field(params, "options")?;
    let text = |value: &Value, name: &str| -> Result<Option<String>, ServiceError> {
        match value.get(name) {
            None | Some(Value::Null) => Ok(None),
            Some(Value::String(text)) => Ok(Some(text.clone())),
            Some(_) => Err(invalid(format!("Parameter {name} must be a string or null."))),
        }
    };
    let measure_target = models::MeasureTarget {
        base_url: str_field(target, "baseUrl")?.to_owned(),
        credentials: given_credentials(target, "credentials")?,
        gpu_status_url: text(target, "gpuStatusUrl")?,
        gpu_credentials: given_credentials(target, "gpuCredentials")?,
    };
    let measure_options = models::MeasureOptions {
        timeout_ms: options.get("timeoutMs").and_then(Value::as_u64).ok_or_else(|| invalid("Parameter timeoutMs must be a whole number of milliseconds."))?,
        known_kind: text(options, "knownKind")?,
        known_version: text(options, "knownVersion")?,
    };
    Ok(models::measure_server(&measure_target, &measure_options, &crate::model_server_http::HttpServerReader))
}

/// `ServerCredentials | null` as given: an empty key sends no `Authorization` header, like the TypeScript code.
fn given_credentials(target: &Value, name: &str) -> Result<Option<models::Credentials>, ServiceError> {
    let credentials = match target.get(name) {
        None | Some(Value::Null) => return Ok(None),
        Some(Value::Object(credentials)) => credentials,
        Some(_) => return Err(invalid(format!("Parameter {name} must be an object or null."))),
    };
    let shape = || invalid(format!("Parameter {name} must have origin, apiKey and headers."));
    let origin = credentials.get("origin").and_then(Value::as_str).ok_or_else(shape)?.to_owned();
    let api_key = match credentials.get("apiKey") {
        None | Some(Value::Null) => None,
        Some(Value::String(key)) => Some(key.clone()).filter(|key| !key.is_empty()),
        Some(_) => return Err(shape()),
    };
    let headers = match credentials.get("headers") {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::Array(list)) => list
            .iter()
            .map(|header| Some((header.get("name")?.as_str()?.to_owned(), header.get("value")?.as_str()?.to_owned())))
            .collect::<Option<Vec<_>>>()
            .ok_or_else(shape)?,
        Some(_) => return Err(shape()),
    };
    Ok(Some(models::Credentials { origin, api_key, headers }))
}

fn models_parsers(params: &Value) -> Result<Value, ServiceError> {
    let body = str_field(params, "body")?;
    Ok(match str_field(params, "which")? {
        "ollamaLoaded" => json!(models::ollama_loaded(body)),
        "lmStudio" => json!(models::lm_studio_models(body).map(|(a, l)| json!({ "available": a, "loaded": l }))),
        "vllm" => json!(models::vllm_metrics(body)),
        "version" => json!(models::version_of(body)),
        "hasVllmSeries" => json!(models::has_prometheus_series(body, "vllm:")),
        other => return Err(invalid(format!("Unknown parser {other}."))),
    })
}

// ---- connectors ------------------------------------------------------------------------------------------------------

fn connectors_store(params: &Value) -> Result<Value, ServiceError> {
    let kind = ConnectorKind::parse(str_field(params, "kind")?).ok_or_else(|| invalid("Unknown connector."))?;
    let scratch = Scratch::new(params.get("files"), params.get("links"))?;
    let path = scratch.path("connector.json");
    let cipher = || Box::new(FakeCipher { persist: true });
    fn run<R: crate::connectors::ConnectorRecord>(mut store: ConnectorStore<R>, ops: &[Value], scratch: &Scratch) -> Vec<Value> {
        ops.iter()
            .map(|op| {
                let result = (|| -> Result<Value, ServiceError> {
                    match op["op"].as_str() {
                        Some("load") => Ok(json!(store.load())),
                        Some("read") => Ok(store.read_record().map_or(Value::Null, |r| serde_json::to_value(r).expect("serializable"))),
                        Some("write") => {
                            let record: R = serde_json::from_value(op["record"].clone()).map_err(|e| invalid(e.to_string()))?;
                            let flips = op["currentAfter"].as_u64();
                            let calls = std::cell::Cell::new(0u64);
                            store.write(record, || {
                                calls.set(calls.get() + 1);
                                flips.is_none_or(|n| calls.get() <= n)
                            })
                            .map(|kept| json!(kept))
                        }
                        Some("clear") => store.clear().map(|()| Value::Null),
                        _ => Err(invalid("Unknown op.")),
                    }
                })();
                op_result(result, scratch)
            })
            .collect()
    }
    let ops = ops_of(params);
    let results = match kind {
        ConnectorKind::GitHub => run(ConnectorStore::<GitHubRecord>::new(path, cipher()), &ops, &scratch),
        ConnectorKind::OnePassword => run(ConnectorStore::<OnePasswordRecord>::new(path, cipher()), &ops, &scratch),
        ConnectorKind::Bitwarden => run(ConnectorStore::<BitwardenRecord>::new(path, cipher()), &ops, &scratch),
    };
    let mut tree = scratch.tree();
    // The sealed text depends on the key order of the written record; compare the decrypted record.
    if let Some(Value::String(file)) = tree.get("connector.json").cloned() {
        let sealed = serde_json::from_str::<Value>(&file).ok().and_then(|v| v["record"].as_str().map(str::to_owned));
        let plain = sealed.and_then(|s| base64::engine::general_purpose::STANDARD.decode(s).ok()).and_then(|b| crate::Cipher::decrypt(&FakeCipher { persist: true }, &b).ok());
        if let Some(record) = plain.and_then(|p| serde_json::from_str::<Value>(&p).ok()) {
            tree["connector.json"] = json!({ "version": 1, "record": record });
        }
    }
    Ok(json!({ "results": results, "tree": tree }))
}

// ---- dispatch ----------------------------------------------------------------------------------------------------------

pub fn call(method: &str, params: &Value) -> Result<Value, ServiceError> {
    match method {
        "services:skills.learning" => skills_learning(params),
        "services:skills.managedSync" => skills_managed_sync(params),
        "services:skills.managedList" => skills_managed_list(params),
        "services:skills.localLibrary" => skills_local_library(params),
        "services:skills.installState" => skills_install_state(params),
        "services:agents.parseSave" => unit(agents::parse_save(field(params, "input")?, opt_str(params, "platform").unwrap_or("darwin")).map(|i| save_input_json(&i))),
        "services:agents.parseDelete" => agents::parse_delete(field(params, "input")?).map(|id| json!({ "id": id })),
        "services:agents.parseCheck" => {
            agents::parse_check(field(params, "input")?, opt_str(params, "platform").unwrap_or("darwin")).map(|c| serde_json::to_value(c).expect("serializable"))
        }
        "services:agents.commandForm" => Ok(json!(agents::agent_command_form(str_field(params, "command")?, opt_str(params, "platform").unwrap_or("darwin")))),
        "services:agents.assertArgs" => agents::assert_agent_args(&string_list(params.get("args"))).map(|()| Value::Null),
        "services:agents.assertWindowsScript" => {
            agents::assert_windows_script_args(str_field(params, "executable")?, &string_list(params.get("args")), opt_str(params, "platform").unwrap_or("darwin")).map(|()| Value::Null)
        }
        "services:agents.store" => agents_store(params),
        "services:bw.scenario" => bw_scenario(params),
        "services:bw.serverAddress" => Ok(json!(bitwarden::server_address(str_field(params, "value")?))),
        "services:bw.itemMatches" => {
            let item = bitwarden::decode_item(field(params, "item")?);
            Ok(json!(item.is_some_and(|i| bitwarden::item_matches(&i, str_field(params, "folderId").unwrap_or_default(), str_field(params, "origin").unwrap_or_default()))))
        }
        "services:models.prometheus" => {
            let names = params.get("names").map(|_| string_list(params.get("names")));
            let wanted = move |n: &str| names.as_ref().is_none_or(|l| l.iter().any(|x| x == n));
            Ok(samples_json(&models::parse_prometheus_text(str_field(params, "text")?, &wanted)))
        }
        "services:models.gpu" => Ok(models::parse_gpu_status(str_field(params, "body")?).unwrap_or(Value::Null)),
        "services:models.parseModelList" => Ok(Value::Array(models::parse_model_list(field(params, "entries")?.as_array().map_or(&[][..], |v| v.as_slice())))),
        "services:models.parsers" => models_parsers(params),
        "services:models.measure" => models_measure(params),
        "services:models.measureServer" => models_measure_server(params),
        "services:models.hostScan" => Ok(json!(models::host_scan_targets(str_field(params, "input")?))),
        "services:connectors.githubConfig" => {
            let env: BTreeMap<String, String> = params
                .get("env")
                .and_then(Value::as_object)
                .map(|m| m.iter().filter_map(|(k, v)| v.as_str().map(|s| (k.clone(), s.to_owned()))).collect())
                .unwrap_or_default();
            Ok(json!(crate::connectors::github_app_config(&env)))
        }
        "services:connectors.store" => connectors_store(params),
        "services:secretStorage.prepare" | "services:secretStorage.canPersist" | "services:secretStorage.encrypt" | "services:secretStorage.decrypt" => {
            secret_storage(method, params)
        }
        "services:agents.load" | "services:agents.save" | "services:agents.remove" => agents_real(method, params),
        "services:connectors.load" | "services:connectors.write" | "services:connectors.clear" => connectors_real(method, params),
        real if REAL_PATH_METHODS.contains(&real) => skills_real(real, params),
        other => Err(ServiceError::new(METHOD_NOT_FOUND, format!("Unknown method {other}."))),
    }
}
