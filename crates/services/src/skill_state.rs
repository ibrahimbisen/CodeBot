//! File-based skill install state: skill learning preference, managed skill sync/listing (`managed-skill-service.ts`),
//! and the local skill library revisions (`local-skill-library.ts`). No network.
use crate::fsutil::{create_dir_private, is_path_inside, write_atomically};
use crate::{ServiceError, js_len};
use codebot_catalog::skills as catalog;
use regex::Regex;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

pub const MANAGED_SKILL_FOLDERS: [&str; 2] = [".agents/skills", ".claude/skills"];
pub const MANAGED_SKILL_SLUG: &str = "codebot-site-hosting";
pub const SKILL_CREATOR_SKILL_SLUG: &str = "codebot-skill-creator";
pub const DATA_SKILL_SLUG: &str = "codebot-data";
pub const MANAGED_SKILL_SLUGS: [&str; 3] = [MANAGED_SKILL_SLUG, SKILL_CREATOR_SKILL_SLUG, DATA_SKILL_SLUG];
pub const OWNERSHIP_MARKER: &str = catalog::SKILL_OWNERSHIP_MARKER;

pub const SKILL_LEARNING_MODES: [&str; 3] = ["automatic", "ask", "off"];
pub const DEFAULT_SKILL_LEARNING_MODE: &str = "automatic";

// ---- skill learning preference -------------------------------------------------------------------------

/// `SkillLearningPreferenceStore.load`: a missing, unparsable or invalid file keeps the default; other read errors fail.
pub fn load_learning_mode(path: &Path) -> Result<String, ServiceError> {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(DEFAULT_SKILL_LEARNING_MODE.to_owned()),
        Err(error) => return Err(error.into()),
    };
    let Ok(parsed) = serde_json::from_str::<Value>(&text) else { return Ok(DEFAULT_SKILL_LEARNING_MODE.to_owned()) };
    match (parsed.get("version"), parsed.get("mode").and_then(Value::as_str)) {
        (Some(Value::Number(v)), Some(mode)) if v.as_i64() == Some(1) && SKILL_LEARNING_MODES.contains(&mode) => Ok(mode.to_owned()),
        _ => Ok(DEFAULT_SKILL_LEARNING_MODE.to_owned()),
    }
}

/// `SkillLearningPreferenceStore.set`: writes `{"version":1,"mode":...}`. The folder must exist (TS does not create it).
pub fn set_learning_mode(path: &Path, mode: &str) -> Result<String, ServiceError> {
    if !SKILL_LEARNING_MODES.contains(&mode) {
        return Err(ServiceError::invalid("Invalid skill learning mode."));
    }
    write_atomically(path, &format!("{{\"version\":1,\"mode\":\"{mode}\"}}\n"), false)?;
    Ok(mode.to_owned())
}

// ---- managed skills --------------------------------------------------------------------------------------

#[derive(Debug, Default, PartialEq)]
pub struct SyncOutcome {
    pub collisions: Vec<String>,
    pub failures: Vec<(String, String)>,
}

#[derive(Debug, PartialEq)]
enum Synced {
    Synced,
    Collision,
}

/// `ManagedSkillService.content()`: the source file must start with the managed front matter for the slug.
pub fn read_managed_content(source: &Path, slug: &str) -> Result<String, ServiceError> {
    let content = std::fs::read_to_string(source)?;
    if !content.starts_with(&format!("---\nname: {slug}\n")) {
        return Err(ServiceError::failed("The managed site hosting skill is invalid."));
    }
    Ok(content)
}

fn ownership_content(slug: &str) -> String {
    // JSON.stringify keeps this key order.
    format!("{{\"managedBy\":\"codebot\",\"slug\":{},\"version\":1}}\n", Value::String(slug.to_owned()))
}

fn escapes(candidate: &Path) -> ServiceError {
    ServiceError::failed(format!("Managed skill target escapes its workspace: {}", candidate.display()))
}

fn contained_relative(root: &Path, candidate: &Path) -> Result<PathBuf, ServiceError> {
    if !is_path_inside(root, candidate) {
        return Err(escapes(candidate));
    }
    Ok(candidate.strip_prefix(root).unwrap_or(Path::new("")).to_path_buf())
}

fn require_real_directory(path: &Path) -> Result<(), ServiceError> {
    let meta = std::fs::symlink_metadata(path)?;
    if meta.file_type().is_symlink() || !meta.is_dir() {
        return Err(ServiceError::failed(format!("Managed skill path must be a real directory: {}", path.display())));
    }
    Ok(())
}

fn reject_symlink(path: &Path) -> Result<(), ServiceError> {
    match std::fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_symlink() => {
            Err(ServiceError::failed(format!("Managed skill path cannot be a symlink: {}", path.display())))
        }
        Ok(_) => Ok(()),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error.into()),
    }
}

fn file_exists(path: &Path) -> Result<bool, ServiceError> {
    match std::fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error.into()),
    }
}

fn optional_text(path: &Path) -> Result<Option<String>, ServiceError> {
    match std::fs::read_to_string(path) {
        Ok(text) => Ok(Some(text)),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.into()),
    }
}

fn verify_safe_directory(root: &Path, directory: &Path) -> Result<(), ServiceError> {
    let relative = contained_relative(root, directory)?;
    require_real_directory(root)?;
    let mut current = root.to_path_buf();
    for segment in relative.components() {
        current.push(segment);
        require_real_directory(&current)?;
    }
    let resolved = std::fs::canonicalize(directory)?;
    if !is_path_inside(root, &resolved) {
        return Err(escapes(directory));
    }
    Ok(())
}

fn ensure_safe_directory(root: &Path, directory: &Path) -> Result<(), ServiceError> {
    let relative = contained_relative(root, directory)?;
    let mut current = root.to_path_buf();
    for segment in relative.components() {
        current.push(segment);
        match mkdir_private(&current) {
            Ok(()) => {}
            Err(error) if error.kind() == ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error.into()),
        }
        require_real_directory(&current)?;
    }
    verify_safe_directory(root, directory)
}

fn mkdir_private(path: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        std::fs::DirBuilder::new().mode(0o700).create(path)
    }
    #[cfg(not(unix))]
    {
        std::fs::create_dir(path)
    }
}

fn atomic_write(root: &Path, target: &Path, content: &str) -> Result<(), ServiceError> {
    let parent = target.parent().unwrap_or(Path::new(""));
    verify_safe_directory(root, parent)?;
    let mut name = target.file_name().map(|n| n.to_os_string()).unwrap_or_default();
    name.push(format!(".{}.{}.tmp", std::process::id(), uuid::Uuid::new_v4()));
    let temporary = target.with_file_name(name);
    let result = (|| -> Result<(), ServiceError> {
        write_private(&temporary, content, false)?;
        verify_safe_directory(root, parent)?;
        std::fs::rename(&temporary, target)?;
        Ok(())
    })();
    let _ = std::fs::remove_file(&temporary);
    result
}

fn write_private(path: &Path, content: &str, exclusive: bool) -> std::io::Result<()> {
    use std::io::Write;
    let mut options = std::fs::OpenOptions::new();
    options.write(true);
    if exclusive {
        options.create_new(true);
    } else {
        options.create(true).truncate(true);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options.open(path)?.write_all(content.as_bytes())
}

fn sync_target(root: &Path, target: &Path, content: &str, slug: &str) -> Result<Synced, ServiceError> {
    let ownership = ownership_content(slug);
    let parent = target.parent().unwrap_or(Path::new(""));
    ensure_safe_directory(root, parent)?;
    let marker = parent.join(OWNERSHIP_MARKER);
    reject_symlink(target)?;
    reject_symlink(&marker)?;
    if file_exists(target)? {
        if optional_text(&marker)?.as_deref() != Some(ownership.as_str()) {
            return Ok(Synced::Collision);
        }
        if optional_text(target)?.as_deref() == Some(content) {
            return Ok(Synced::Synced);
        }
        atomic_write(root, target, content)?;
        return Ok(Synced::Synced);
    }
    verify_safe_directory(root, parent)?;
    match write_private(target, content, true) {
        Ok(()) => {}
        Err(error) if error.kind() == ErrorKind::AlreadyExists => return Ok(Synced::Collision),
        Err(error) => return Err(error.into()),
    }
    if let Err(error) = atomic_write(root, &marker, &ownership) {
        if verify_safe_directory(root, parent).is_ok() {
            let _ = std::fs::remove_file(target);
        }
        return Err(error);
    }
    Ok(Synced::Synced)
}

/// `syncTargets(workspacePath, content, slug)` for both managed folders.
pub fn sync_targets(workspace: &Path, content: &str, slug: &str) -> Result<SyncOutcome, ServiceError> {
    let root = std::fs::canonicalize(workspace)?;
    let mut outcome = SyncOutcome::default();
    for folder in MANAGED_SKILL_FOLDERS {
        let shown = workspace.join(folder).join(slug).join("SKILL.md");
        let resolved = root.join(folder).join(slug).join("SKILL.md");
        match sync_target(&root, &resolved, content, slug) {
            Ok(Synced::Synced) => {}
            Ok(Synced::Collision) => outcome.collisions.push(shown.to_string_lossy().into_owned()),
            Err(error) => outcome.failures.push((shown.to_string_lossy().into_owned(), error.message)),
        }
    }
    Ok(outcome)
}

static FRONT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^---\r?\n([\s\S]*?)\r?\n---(?:\r?\n|$)").expect("regex"));

/// `listManagedSkillsForChat(agent)`: `reads` is the provider's skill folder list. Entries are sorted by name here
/// (the directory order of the OS is not stable).
pub fn list_managed_for_chat(workspace: &Path, reads: &[String]) -> Result<Vec<Value>, ServiceError> {
    let root = std::fs::canonicalize(workspace)?;
    let folder = MANAGED_SKILL_FOLDERS
        .iter()
        .find(|folder| reads.iter().any(|r| r == *folder))
        .map(|f| (*f).to_owned())
        .or_else(|| reads.first().cloned())
        .unwrap_or_default();
    let directory = root.join(folder);
    let mut skills = Vec::new();
    let _ = (|| -> Result<(), ServiceError> {
        verify_safe_directory(&root, &directory)?;
        let mut entries: Vec<_> = std::fs::read_dir(&directory)?.filter_map(Result::ok).collect();
        entries.sort_by_key(|e| e.file_name());
        for entry in entries {
            if !entry.file_type().is_ok_and(|t| t.is_dir()) {
                continue;
            }
            let name = entry.file_name().to_string_lossy().into_owned();
            let _ = (|| -> Result<(), ServiceError> {
                let folder = directory.join(&name);
                verify_safe_directory(&root, &folder)?;
                let marker = folder.join(OWNERSHIP_MARKER);
                let file = folder.join("SKILL.md");
                reject_symlink(&marker)?;
                reject_symlink(&file)?;
                if optional_text(&marker)?.as_deref() != Some(ownership_content(&name).as_str()) {
                    return Ok(());
                }
                let content = std::fs::read_to_string(&file)?;
                let Some(front) = FRONT.captures(&content).and_then(|c| c.get(1)) else { return Ok(()) };
                let metadata: serde_yaml_ng::Value =
                    serde_yaml_ng::from_str(front.as_str()).map_err(|e| ServiceError::failed(e.to_string()))?;
                let Some(map) = metadata.as_mapping() else { return Ok(()) };
                let get = |key: &str| map.get(serde_yaml_ng::Value::String(key.to_owned())).and_then(|v| v.as_str().map(str::to_owned));
                if get("name").as_deref() != Some(name.as_str()) {
                    return Ok(());
                }
                let Some(description) = get("description") else { return Ok(()) };
                skills.push(json!({
                    "skillId": name, "slug": name, "name": name, "description": description,
                    "installedVersion": 1, "availableVersion": 1, "enabled": true, "state": "installed", "origin": "managed",
                }));
                Ok(())
            })();
        }
        Ok(())
    })();
    Ok(skills)
}

// ---- local skill library -----------------------------------------------------------------------------------

static LOCAL_ID: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^local-skill-[0-9a-f-]{36}$").expect("regex"));
static REVISION_NAME: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[1-9][0-9]*$").expect("regex"));

pub struct LocalSkillLibrary {
    pub root: PathBuf,
}

fn fail(text: impl Into<String>) -> ServiceError {
    ServiceError::failed(text)
}

pub(crate) fn reject_links(root: &Path, path: &Path) -> Result<(), ServiceError> {
    let mut current = root.to_path_buf();
    let relative = path.strip_prefix(root).unwrap_or(Path::new(""));
    for part in relative.components() {
        current.push(part);
        if std::fs::symlink_metadata(&current)?.file_type().is_symlink() {
            return Err(fail("Skill paths cannot contain symbolic links."));
        }
    }
    Ok(())
}

impl LocalSkillLibrary {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    fn directory(&self, id: &str) -> Result<PathBuf, ServiceError> {
        if !LOCAL_ID.is_match(id) {
            return Err(fail("Invalid local skill ID."));
        }
        Ok(self.root.join(id))
    }

    pub fn revisions(&self, id: &str) -> Result<Vec<u64>, ServiceError> {
        let directory = self.directory(id)?;
        let listed = match std::fs::read_dir(&directory) {
            Ok(listed) => listed,
            Err(error) if error.kind() == ErrorKind::NotFound => {
                return Err(fail("This local skill does not exist. Check its ID in the list of local skills."));
            }
            Err(error) => return Err(error.into()),
        };
        let mut out = Vec::new();
        for entry in listed.filter_map(Result::ok) {
            let name = entry.file_name().to_string_lossy().into_owned();
            if entry.file_type().is_ok_and(|t| t.is_dir()) && REVISION_NAME.is_match(&name) && let Ok(n) = name.parse::<u64>() {
                out.push(n);
            }
        }
        out.sort_unstable();
        Ok(out)
    }

    fn revision(&self, id: &str, requested: Option<i64>) -> Result<u64, ServiceError> {
        if let Some(r) = requested && r < 1 {
            return Err(fail("Invalid skill revision."));
        }
        let revisions = self.revisions(id)?;
        let Some(latest) = revisions.iter().max().copied() else {
            return Err(fail("Local skill has no published revisions."));
        };
        match requested {
            None => Ok(latest),
            Some(r) if revisions.contains(&(r as u64)) => Ok(r as u64),
            Some(r) => Err(fail(format!("This local skill has no revision {r}. Its latest revision is {latest}."))),
        }
    }

    pub fn bundle(&self, id: &str, revision: i64) -> Result<Vec<u8>, ServiceError> {
        let directory = self.directory(id)?;
        let path = directory.join(self.revision(id, Some(revision))?.to_string()).join("bundle.zip");
        reject_links(&self.root, &path)?;
        Ok(std::fs::read(path)?)
    }

    /// `get(id, requested)`: the detail of one revision. `updatedAt` is the folder mtime as an ISO string.
    pub fn get(&self, id: &str, requested: Option<i64>) -> Result<Value, ServiceError> {
        let revision = self.revision(id, requested)?;
        let bytes = self.bundle(id, revision as i64)?;
        let info = catalog::inspect_archive(&bytes).map_err(|e| fail(e.message))?;
        let archive = catalog::read_skill_archive(&bytes).map_err(|e| fail(e.message))?;
        let skill_file = archive.files.get("SKILL.md").cloned().unwrap_or_default();
        let text = String::from_utf8(skill_file).map_err(|_| fail("The skill package could not be read."))?;
        static SKILL_FRONTMATTER: LazyLock<Regex> =
            LazyLock::new(|| Regex::new(r"^---\s*\r?\n([\s\S]*?)\r?\n---(?:\r?\n|$)").expect("regex"));
        let matched = SKILL_FRONTMATTER.captures(&text);
        let metadata: serde_yaml_ng::Value = serde_yaml_ng::from_str(matched.as_ref().and_then(|c| c.get(1)).map_or("", |m| m.as_str()))
            .map_err(|e| fail(e.to_string()))?;
        let example = metadata
            .as_mapping()
            .and_then(|m| m.get(serde_yaml_ng::Value::String("example-prompt".into())))
            .and_then(|v| v.as_str())
            .map(|s| catalog::js_trim(s).to_owned())
            .unwrap_or_default();
        let icon_url = archive.files.get("assets/icon.png").filter(|icon| icon.len() <= 512 * 1024 && icon.starts_with(&[0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a])).map(|icon| {
            use base64::Engine;
            format!("data:image/png;base64,{}", base64::engine::general_purpose::STANDARD.encode(icon))
        });
        let mtime = std::fs::metadata(self.directory(id)?.join(revision.to_string()))?.modified()?;
        let digest: String = Sha256::digest(&bytes).iter().map(|b| format!("{b:02x}")).collect();
        let head_len = matched.map_or(0, |c| c.get(0).map_or(0, |m| m.end()));
        let mut detail = json!({
            "name": info.name, "description": info.description, "slug": info.slug, "files": info.files,
            "id": id, "version": revision, "versionId": revision.to_string(), "category": "other",
            "creatorName": "Local", "installs": 0, "featured": false, "iconUrl": icon_url,
            "updatedAt": iso_time(mtime), "bundleSha256": digest,
            "instructions": catalog::js_trim(&text[head_len..]),
        });
        if !example.is_empty() && js_len(&example) <= 1000 {
            detail["examplePrompt"] = Value::String(example);
        }
        Ok(detail)
    }

    /// `listWithUnreadable()`: `{skills, unreadable}`; managed slugs are hidden; skills sort by name like the other
    /// skill lists (`skill_install::sort_by_name`).
    pub fn list_with_unreadable(&self) -> Result<Value, ServiceError> {
        create_dir_private(&self.root)?;
        let mut published = Vec::new();
        for entry in std::fs::read_dir(&self.root)?.filter_map(Result::ok) {
            let name = entry.file_name().to_string_lossy().into_owned();
            if !entry.file_type().is_ok_and(|t| t.is_dir()) || !LOCAL_ID.is_match(&name) {
                continue;
            }
            let any = std::fs::read_dir(self.root.join(&name))?.filter_map(Result::ok).any(|e| REVISION_NAME.is_match(&e.file_name().to_string_lossy()));
            if any {
                published.push(name);
            }
        }
        published.sort();
        let mut skills = Vec::new();
        let mut unreadable = Vec::new();
        for id in published {
            match self.get(&id, None) {
                Ok(skill) => skills.push(skill),
                Err(error) => unreadable.push(json!({ "skillId": id, "error": error.message })),
            }
        }
        skills.retain(|s| !MANAGED_SKILL_SLUGS.contains(&s["slug"].as_str().unwrap_or_default()));
        crate::skill_install::sort_by_name(&mut skills);
        Ok(json!({ "skills": skills, "unreadable": unreadable }))
    }

    fn publish(&self, id: &str, revision: u64, bytes: &[u8]) -> Result<(), ServiceError> {
        create_dir_private(&self.root)?;
        let directory = self.directory(id)?;
        create_dir_private(&directory)?;
        reject_links(&self.root, &directory)?;
        let stage = directory.join(format!(".stage-{}", uuid::Uuid::new_v4()));
        mkdir_private(&stage)?;
        let result = (|| -> Result<(), ServiceError> {
            use std::io::Write;
            let mut options = std::fs::OpenOptions::new();
            options.write(true).create_new(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                options.mode(0o600);
            }
            options.open(stage.join("bundle.zip"))?.write_all(bytes)?;
            std::fs::rename(&stage, directory.join(revision.to_string()))?;
            Ok(())
        })();
        let _ = std::fs::remove_dir_all(&stage);
        result
    }

    fn name_clash(&self, info: &catalog::SkillPreview) -> Result<(), ServiceError> {
        if MANAGED_SKILL_SLUGS.contains(&info.slug.as_str()) {
            return Err(fail(format!("CodeBot gives every agent its own {} skill. Give this skill a different name.", info.slug)));
        }
        let listing = self.list_with_unreadable()?;
        if let Some(taken) = listing["skills"].as_array().and_then(|l| l.iter().find(|s| s["slug"] == info.slug.as_str())) {
            return Err(fail(if taken["name"] == info.name.as_str() {
                "A local skill with this name already exists. Revise it instead.".to_owned()
            } else {
                format!(
                    "This name and the local skill \"{}\" both become \"{}\". To change that skill, revise it. To add a new skill, change the Latin letters or digits in this name.",
                    taken["name"].as_str().unwrap_or_default(),
                    info.slug
                )
            }));
        }
        Ok(())
    }

    /// `createFromBundle(bytes)`: returns the detail of revision 1. `id` makes the folder name predictable for tests.
    pub fn create_from_bundle(&self, bytes: &[u8], id: Option<String>) -> Result<Value, ServiceError> {
        let info = catalog::inspect_archive(bytes).map_err(|e| fail(e.message))?;
        self.name_clash(&info)?;
        let id = id.unwrap_or_else(|| format!("local-skill-{}", uuid::Uuid::new_v4()));
        self.publish(&id, 1, bytes)?;
        self.get(&id, Some(1))
    }

    /// `reviseFromBundle(id, expectedRevision, bytes)`.
    pub fn revise_from_bundle(&self, id: &str, expected: i64, bytes: &[u8]) -> Result<Value, ServiceError> {
        let current = self.current_at(id, expected)?;
        self.publish_next(&current, bytes)
    }

    /// `create(agentId, sourcePath)`: the bundle comes from a folder in the agent workspace (`None`: no such agent).
    pub fn create_from_source(&self, workspace: Option<&Path>, source: &str, id: Option<String>) -> Result<Value, ServiceError> {
        let bytes = source_bytes(workspace, source)?;
        self.create_from_bundle(&bytes, id)
    }

    /// `revise(agentId, id, expectedRevision, sourcePath)`.
    pub fn revise_from_source(&self, workspace: Option<&Path>, id: &str, expected: i64, source: &str) -> Result<Value, ServiceError> {
        let current = self.current_at(id, expected)?;
        let bytes = source_bytes(workspace, source)?;
        self.publish_next(&current, &bytes)
    }

    fn current_at(&self, id: &str, expected: i64) -> Result<Value, ServiceError> {
        let current = self.get(id, None)?;
        if current["version"].as_i64() != Some(expected) {
            return Err(fail("The skill changed. Read its latest revision before revising it."));
        }
        Ok(current)
    }

    fn publish_next(&self, current: &Value, bytes: &[u8]) -> Result<Value, ServiceError> {
        let info = catalog::inspect_archive(bytes).map_err(|e| fail(e.message))?;
        if current["slug"] != info.slug.as_str() {
            return Err(fail("Keep the skill name unchanged when revising it."));
        }
        let id = current["id"].as_str().unwrap_or_default();
        let next = current["version"].as_u64().unwrap_or(0) + 1;
        self.publish(id, next, bytes)?;
        self.get(id, Some(next as i64))
    }

    /// `withdraw(id, revision)`. Like `rm(path, { recursive: true, force: true })`, only a missing path is not an error.
    pub fn withdraw(&self, id: &str, revision: i64) -> Result<(), ServiceError> {
        let directory = self.directory(id)?;
        let path = directory.join(self.revision(id, Some(revision))?.to_string());
        reject_links(&self.root, &path)?;
        crate::fsutil::remove_all(&path)?;
        let left = std::fs::read_dir(&directory)?.filter_map(Result::ok).any(|e| REVISION_NAME.is_match(&e.file_name().to_string_lossy()));
        if !left {
            crate::fsutil::remove_all(&directory)?;
        }
        Ok(())
    }
}

fn source_bytes(workspace: Option<&Path>, source: &str) -> Result<Vec<u8>, ServiceError> {
    let workspace = workspace.ok_or_else(|| fail("Choose a local agent first."))?;
    crate::skill_source::source_bundle(workspace, source)
}

/// An ISO 8601 UTC string with milliseconds like `Date.prototype.toISOString`.
pub fn iso_time(time: std::time::SystemTime) -> String {
    let millis = time.duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as i64);
    let (secs, ms) = (millis.div_euclid(1000), millis.rem_euclid(1000));
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    // civil from days (Howard Hinnant)
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    format!("{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}.{ms:03}Z", rem / 3600, rem % 3600 / 60, rem % 60)
}
