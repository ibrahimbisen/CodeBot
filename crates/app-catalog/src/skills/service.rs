//! `SkillMarketplaceService` (`src/main/skill-marketplace-service.ts`) with its local skill library
//! (`src/main/local-skill-library.ts`) and its GitHub source (`src/main/github-skill-source.ts`).
//!
//! The lock and skill folder work is the Rust port of the services stream (`codebot_services::skill_lock`,
//! `skill_install`, `skill_state`, `skill_source`), the same code that the TS service calls with
//! `CODEBOT_RUST_SERVICES`. This module adds what the TS service does around it: the account requests, the drafts,
//! the per-agent write gate, the catalog version cache, the receipt and the runtime refresh.
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use codebot_app_services::{AppServices, AuthRequest, FormField, ServiceError};
use codebot_catalog::collate::locale_compare;
use codebot_catalog::skills::{FolderProvider, inspect_archive, inspect_skill_markdown, list_folder_skills};
use codebot_services::skill_install::{self, LockEntry};
use codebot_services::skill_lock::{self, InstallOptions, ResolvedSkill};
use codebot_services::skill_state::{LocalSkillLibrary, MANAGED_SKILL_SLUGS};
use serde_json::{Map, Value, json};

use super::contract::{self, Enablement, Installation, Removal, Submission};
use super::github::{GithubOptions, GithubSource};
use crate::agent_text::{source_text, text};
use crate::error::{ChannelError, Outcome};
use crate::marketplace::encode_uri_component;

/// `DRAFT_LIFETIME_MS`.
const DRAFT_LIFETIME: Duration = Duration::from_secs(30 * 60);
/// `CATALOG_VERSION_LIFETIME`.
const CATALOG_VERSION_LIFETIME: Duration = Duration::from_secs(60);
/// The capacity of the catalog version cache.
const CATALOG_VERSIONS: usize = 1_000;
/// The submit request's time limit.
const SUBMIT_TIMEOUT_MS: u64 = 30_000;
/// `INPUT_LIMITS.agentSkills`.
pub const AGENT_SKILLS_LIMIT: usize = skill_lock::AGENT_SKILLS_LIMIT;
/// `AGENT_TEMPLATE_LIMITS.skillMarkdown`.
const TEMPLATE_SKILL_MARKDOWN: usize = 65_536;
/// `MANAGED_SKILL_FOLDERS`.
pub const MANAGED_SKILL_FOLDERS: [&str; 2] = [".agents/skills", ".claude/skills"];
const LOCAL_PREFIX: &str = "local-skill-";

/// What the service is built from (the arguments of `new SkillMarketplaceService(...)` in application-services.ts).
pub struct SkillsOptions {
    pub services: AppServices,
    /// `<userData>/local-skills` (`new LocalSkillLibrary(...)`); `None`: no library (`requireLocalLibrary` fails).
    pub library_root: Option<PathBuf>,
    /// The GitHub hosts (`githubSkillSource(fetch)`); `None`: no GitHub source (`requireGithub` fails).
    pub github: Option<GithubOptions>,
}

impl SkillsOptions {
    /// The app's service: the library in `<userData>/local-skills` and GitHub itself.
    pub fn app(user_data: &Path, services: AppServices) -> Self {
        Self { services, library_root: Some(user_data.join("local-skills")), github: Some(GithubOptions::default()) }
    }
}

struct Draft {
    bytes: Vec<u8>,
    preview: Value,
    created_at: Instant,
}

struct Inner {
    services: AppServices,
    library: Option<Arc<LocalSkillLibrary>>,
    /// `LocalSkillLibrary.#writes`: one library write at a time.
    library_writes: Arc<Mutex<()>>,
    github: Option<Arc<GithubSource>>,
    drafts: Mutex<HashMap<String, Draft>>,
    /// `#writes`: one write at a time per agent.
    writes: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
    /// `#catalogVersions`: skill id to (version, time of the lookup), successes only.
    versions: Mutex<Vec<(String, f64, Instant)>>,
}

/// The skill service of the app (cheap to clone).
#[derive(Clone)]
pub struct Skills(Arc<Inner>);

/// A failure of the services crate: `new Error(message)`.
fn services_error(error: codebot_services::ServiceError) -> ChannelError {
    ChannelError::plain(error.message)
}

fn app_error(error: ServiceError) -> ChannelError {
    ChannelError { message: error.message, reference: error.reference }
}

fn failure(key: &str) -> ChannelError {
    ChannelError::plain(text(key))
}

/// Runs blocking file or network work off the async threads.
async fn blocking<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static) -> Outcome<T> {
    tokio::task::spawn_blocking(work).await.map_err(|error| ChannelError::plain(error.to_string()))
}

/// The agent fields the service reads (`AgentSummary`).
#[derive(Debug, Clone)]
pub struct Agent {
    pub id: String,
    pub workspace: PathBuf,
    pub provider: String,
}

/// `skillFolderProvider(agent.provider)`.
fn folder_provider(provider: &str) -> Outcome<FolderProvider> {
    FolderProvider::for_provider(provider)
        .ok_or_else(|| ChannelError::plain(format!("Unknown agent provider: {provider}")))
}

fn version_of(detail: &Value) -> f64 {
    detail.get("version").and_then(Value::as_f64).unwrap_or(0.0)
}

fn sort_by_name(list: &mut [Value]) {
    let name = |value: &Value| value["name"].as_str().unwrap_or_default().to_owned();
    list.sort_by(|a, b| locale_compare(&name(a), &name(b)));
}

/// `targetDirectories(workspace, slug)[0]`.
fn primary_directory(workspace: &Path, slug: &str) -> PathBuf {
    workspace.join(MANAGED_SKILL_FOLDERS[0]).join(slug)
}

/// The raw lock entries (`versionId` is not in [`LockEntry`]).
fn raw_lock_entries(workspace: &Path) -> Map<String, Value> {
    let path = skill_install::lock_path(workspace);
    std::fs::read_to_string(path)
        .ok()
        .and_then(|content| serde_json::from_str::<Value>(&content).ok())
        .and_then(|lock| lock.get("skills").and_then(Value::as_object).cloned())
        .unwrap_or_default()
}

impl Skills {
    pub fn new(options: SkillsOptions) -> Self {
        Self(Arc::new(Inner {
            services: options.services,
            library: options.library_root.map(|root| Arc::new(LocalSkillLibrary::new(root))),
            library_writes: Arc::new(Mutex::new(())),
            github: options.github.map(|github| Arc::new(GithubSource::new(github))),
            drafts: Mutex::new(HashMap::new()),
            writes: Mutex::new(HashMap::new()),
            versions: Mutex::new(Vec::new()),
        }))
    }

    pub fn services(&self) -> &AppServices {
        &self.0.services
    }

    // ---- requirements ------------------------------------------------------------------------------------------

    /// `requireAgent(agentId)`.
    pub async fn require_agent(&self, agent_id: &str) -> Outcome<Agent> {
        self.find_agent(agent_id).await?.ok_or_else(|| failure("error.skill.chooseLocalAgent"))
    }

    async fn find_agent(&self, agent_id: &str) -> Outcome<Option<Agent>> {
        let agents = self.0.services.agents().list_agents().await.map_err(app_error)?;
        Ok(agents.into_iter().find(|agent| agent["id"] == agent_id).map(|agent| Agent {
            id: agent_id.to_owned(),
            workspace: PathBuf::from(agent["workspacePath"].as_str().unwrap_or_default()),
            provider: agent["provider"].as_str().unwrap_or_default().to_owned(),
        }))
    }

    fn require_github(&self) -> Outcome<Arc<GithubSource>> {
        self.0.github.clone().ok_or_else(|| failure("error.skill.githubUnavailable"))
    }

    /// `requireLocalLibrary()`.
    pub fn require_library(&self) -> Outcome<Arc<LocalSkillLibrary>> {
        self.0.library.clone().ok_or_else(|| failure("error.skill.localLibraryUnavailable"))
    }

    /// The library root (`library.root`).
    pub fn library_root(&self) -> Option<PathBuf> {
        self.0.library.as_ref().map(|library| library.root.clone())
    }

    /// One library write at a time (`LocalSkillLibrary.serialize`).
    async fn library_write<T: Send + 'static>(
        &self,
        work: impl FnOnce(&LocalSkillLibrary) -> Result<T, codebot_services::ServiceError> + Send + 'static,
    ) -> Outcome<T> {
        let library = self.require_library()?;
        let gate = Arc::clone(&self.0.library_writes);
        blocking(move || {
            let _write = gate.lock().unwrap_or_else(PoisonError::into_inner);
            work(&library)
        })
        .await?
        .map_err(services_error)
    }

    /// [`Self::library_write`] for work that reads the agent folder first (its file errors are Node's).
    async fn library_write_source<T: Send + 'static>(
        &self,
        work: impl FnOnce(&LocalSkillLibrary) -> Outcome<T> + Send + 'static,
    ) -> Outcome<T> {
        let library = self.require_library()?;
        let gate = Arc::clone(&self.0.library_writes);
        blocking(move || {
            let _write = gate.lock().unwrap_or_else(PoisonError::into_inner);
            work(&library)
        })
        .await?
    }

    async fn library_read<T: Send + 'static>(
        &self,
        work: impl FnOnce(&LocalSkillLibrary) -> Result<T, codebot_services::ServiceError> + Send + 'static,
    ) -> Outcome<T> {
        let library = self.require_library()?;
        blocking(move || work(&library)).await?.map_err(services_error)
    }

    // ---- the account requests ------------------------------------------------------------------------------------

    async fn authorized(
        &self,
        path: &str,
        init: AuthRequest,
        timeout_ms: Option<u64>,
        decode: fn(&Value) -> Result<Value, String>,
    ) -> Outcome<Value> {
        crate::marketplace::authorized(&self.0.services, path, init, timeout_ms, decode).await
    }

    /// `absoluteUrl(value)`: a set address on the account service's address, else null.
    async fn absolute_url(&self, value: Option<&Value>) -> Outcome<Value> {
        match value.and_then(Value::as_str).filter(|url| !url.is_empty()) {
            Some(url) => self
                .0
                .services
                .marketplace_account()
                .resolve_api_url(url)
                .await
                .map(Value::String)
                .map_err(app_error),
            None => Ok(Value::Null),
        }
    }

    /// `{ ...value, iconUrl: abs(iconUrl), creatorAvatarUrl: abs(creatorAvatarUrl ?? null) }`.
    async fn with_absolute_urls(&self, mut value: Value) -> Outcome<Value> {
        let icon = self.absolute_url(value.get("iconUrl")).await?;
        let avatar = self.absolute_url(value.get("creatorAvatarUrl")).await?;
        if let Some(fields) = value.as_object_mut() {
            fields.insert("iconUrl".to_owned(), icon);
            fields.insert("creatorAvatarUrl".to_owned(), avatar);
        }
        Ok(value)
    }

    // ---- reads ---------------------------------------------------------------------------------------------------

    /// `readGithub(link)`.
    pub async fn read_github(&self, link: &str) -> Outcome<Value> {
        let github = self.require_github()?;
        let link = link.to_owned();
        blocking(move || github.read(&link)).await?
    }

    /// `list(query)`.
    pub async fn list(&self, query: &Map<String, Value>) -> Outcome<Value> {
        let path = format!("/v1/skills/?{}", crate::marketplace::contract::query_params(query));
        let mut page = self.authorized(&path, AuthRequest::get(), None, contract::decode_page).await?;
        let mut skills = Vec::new();
        for skill in page["skills"].as_array().cloned().unwrap_or_default() {
            skills.push(self.with_absolute_urls(skill).await?);
        }
        page["skills"] = Value::Array(skills);
        Ok(page)
    }

    /// `get(skillId)`.
    pub async fn get(&self, skill_id: &str) -> Outcome<Value> {
        if skill_id.starts_with(LOCAL_PREFIX) {
            let id = skill_id.to_owned();
            return self.library_read(move |library| library.get(&id, None)).await;
        }
        if skill_lock::is_github_skill_id(skill_id) {
            return Err(failure("error.skill.notFound"));
        }
        let path = format!("/v1/skills/{}", encode_uri_component(skill_id));
        let detail = self.authorized(&path, AuthRequest::get(), None, contract::decode_detail).await?;
        self.with_absolute_urls(detail).await
    }

    /// `getBySlug(slug)`.
    pub async fn get_by_slug(&self, slug: &str) -> Outcome<Value> {
        let path = format!("/v1/skills/slug/{}", encode_uri_component(slug));
        let detail = self.authorized(&path, AuthRequest::get(), None, contract::decode_detail).await?;
        self.with_absolute_urls(detail).await
    }

    /// `listMine()`.
    pub async fn list_mine(&self) -> Outcome<Value> {
        let list = self.authorized("/v1/skills/mine", AuthRequest::get(), None, contract::decode_submissions).await?;
        let mut out = Vec::new();
        for mut item in list.as_array().cloned().unwrap_or_default() {
            let icon = self.absolute_url(item.get("iconUrl")).await?;
            item["iconUrl"] = icon;
            out.push(item);
        }
        Ok(Value::Array(out))
    }

    // ---- packages and submissions ----------------------------------------------------------------------------------

    fn expire_drafts(&self) {
        self.0.drafts.lock().unwrap_or_else(PoisonError::into_inner).retain(|_, draft| draft.created_at.elapsed() <= DRAFT_LIFETIME);
    }

    /// `stage(path)`: the package of a file or folder, kept as a draft for 30 minutes.
    pub async fn stage(&self, path: &str) -> Outcome<Value> {
        self.expire_drafts();
        let path = PathBuf::from(path);
        let (bytes, inspected) = blocking(move || -> Outcome<(Vec<u8>, Value)> {
            let stats = std::fs::symlink_metadata(&path)
                .map_err(|error| crate::node_file::io_error(&error, "lstat", Some(&path), None))?;
            let bytes = if stats.is_dir() {
                codebot_services::skill_source::archive_directory(&path).map_err(services_error)?
            } else {
                std::fs::read(&path).map_err(|error| {
                    if error.kind() == std::io::ErrorKind::IsADirectory {
                        crate::node_file::io_error(&error, "read", None, None)
                    } else {
                        crate::node_file::io_error(&error, "open", Some(&path), None)
                    }
                })?
            };
            let preview = inspect_archive(&bytes).map_err(|error| ChannelError::plain(error.message))?;
            let inspected = json!({
                "name": preview.name,
                "description": preview.description,
                "slug": preview.slug,
                "files": preview.files,
            });
            Ok((bytes, inspected))
        })
        .await??;
        let draft_id = uuid::Uuid::new_v4().to_string();
        let mut preview = Map::new();
        preview.insert("draftId".to_owned(), json!(draft_id));
        if let Value::Object(fields) = inspected {
            preview.extend(fields);
        }
        preview.insert("size".to_owned(), json!(bytes.len()));
        let preview = Value::Object(preview);
        let draft = Draft { bytes, preview: preview.clone(), created_at: Instant::now() };
        self.0.drafts.lock().unwrap_or_else(PoisonError::into_inner).insert(draft_id, draft);
        Ok(preview)
    }

    /// `submit(input)`.
    pub async fn submit(&self, input: &Submission) -> Outcome<Value> {
        let (bytes, slug) = {
            let drafts = self.0.drafts.lock().unwrap_or_else(PoisonError::into_inner);
            match drafts.get(&input.draft_id) {
                Some(draft) if draft.created_at.elapsed() <= DRAFT_LIFETIME => {
                    (draft.bytes.clone(), draft.preview["slug"].as_str().unwrap_or_default().to_owned())
                }
                _ => return Err(failure("error.skill.draftExpired")),
            }
        };
        let mut form = vec![FormField::text("category", input.category.clone())];
        if let Some(show) = input.show_creator_avatar {
            form.push(FormField::text("showCreatorAvatar", show.to_string()));
        }
        if let Some(skill_id) = input.skill_id.as_ref().filter(|id| !id.is_empty()) {
            form.push(FormField::text("skillId", skill_id.clone()));
        }
        form.push(FormField::file("bundle", bytes, "application/zip", &format!("{slug}.zip")));
        if let Some(icon) = &input.icon {
            form.push(FormField::file("icon", icon.bytes.clone(), &icon.mime_type, "icon"));
        }
        let request = AuthRequest::form("POST", form);
        let mut submission =
            self.authorized("/v1/skills/", request, Some(SUBMIT_TIMEOUT_MS), contract::decode_submission).await?;
        self.0.drafts.lock().unwrap_or_else(PoisonError::into_inner).remove(&input.draft_id);
        let icon = self.absolute_url(submission.get("iconUrl")).await?;
        submission["iconUrl"] = icon;
        Ok(submission)
    }

    /// `unpublish(skillId)`: removes the own listing from the account service. Only the owner can do it.
    pub async fn unpublish(&self, skill_id: &str) -> Outcome<()> {
        let path = format!("/v1/skills/{}", encode_uri_component(skill_id));
        let request = AuthRequest { method: "DELETE".to_owned(), ..AuthRequest::default() };
        self.authorized(&path, request, None, contract::decode_removed).await?;
        Ok(())
    }

    // ---- installed skills ------------------------------------------------------------------------------------------

    /// `#availableVersion(skillId)`: a local skill's newest revision, else the catalog version (cached 60 s).
    async fn available_version(&self, skill_id: &str) -> Outcome<f64> {
        if skill_id.starts_with(LOCAL_PREFIX) {
            return self.get(skill_id).await.map(|detail| version_of(&detail));
        }
        if let Some(version) = self.cached_version(skill_id) {
            return Ok(version);
        }
        let version = version_of(&self.get(skill_id).await?);
        self.set_cached_version(skill_id, version);
        Ok(version)
    }

    fn cached_version(&self, skill_id: &str) -> Option<f64> {
        let mut versions = self.0.versions.lock().unwrap_or_else(PoisonError::into_inner);
        versions.retain(|(_, _, at)| at.elapsed() < CATALOG_VERSION_LIFETIME);
        versions.iter().find(|(id, _, _)| id == skill_id).map(|(_, version, _)| *version)
    }

    /// `Cache.set(this.#catalogVersions, skillId, version)`.
    fn set_cached_version(&self, skill_id: &str, version: f64) {
        let mut versions = self.0.versions.lock().unwrap_or_else(PoisonError::into_inner);
        versions.retain(|(id, _, _)| id != skill_id);
        versions.push((skill_id.to_owned(), version, Instant::now()));
        if versions.len() > CATALOG_VERSIONS {
            versions.remove(0);
        }
    }

    /// `listInstalled(agentId)`: the locked skills with their newest versions, then the skills in the folders.
    pub async fn list_installed(&self, agent_id: &str) -> Outcome<Vec<Value>> {
        let agent = self.require_agent(agent_id).await?;
        let workspace = agent.workspace.clone();
        let ids = blocking(move || skill_lock::version_ids(&workspace)).await?.map_err(services_error)?;
        let mut available: HashMap<String, f64> = HashMap::new();
        for id in ids {
            if available.contains_key(&id) {
                continue;
            }
            if let Ok(version) = self.available_version(&id).await {
                available.insert(id, version);
            }
        }
        let provider = folder_provider(&agent.provider)?;
        blocking(move || skill_install::list_installed(&agent.workspace, &provider, &|id| available.get(id).copied()))
            .await?
            .map_err(services_error)
    }

    /// `listInstalledForChatTags(agentId, { problems })`.
    pub async fn list_installed_for_chat_tags(&self, agent_id: &str, problems: bool) -> Outcome<Vec<Value>> {
        let agent = self.require_agent(agent_id).await?;
        let provider = folder_provider(&agent.provider)?;
        let home = std::env::home_dir().unwrap_or_default();
        blocking(move || skill_lock::list_for_chat_tags(&agent.workspace, &provider, &home, problems))
            .await?
            .map_err(services_error)
    }

    /// `installedRevision(agentId, skillId)`: the installed version, `None` when the skill is not installed.
    pub async fn installed_revision(&self, agent_id: &str, skill_id: &str) -> Outcome<Option<Value>> {
        let agent = self.require_agent(agent_id).await?;
        let skill_id = skill_id.to_owned();
        let lock = blocking(move || skill_install::read_lock(&agent.workspace)).await?.map_err(services_error)?;
        Ok(lock.skills.into_iter().find(|(key, _)| *key == skill_id).map(|(_, entry)| Value::Number(entry.version)))
    }

    /// `install(input)`.
    pub async fn install(&self, input: &Installation) -> Outcome<Value> {
        if let Some(address) = skill_lock::parse_github_skill_id(&input.skill_id) {
            let agent = self.require_agent(&input.agent_id).await?;
            let github = self.require_github()?;
            let download = blocking(move || github.download(&address)).await??;
            return self.install_resolved(agent, download.detail, download.bundle, input.replace_modified, input.accept_update).await;
        }
        if skill_lock::is_github_skill_id(&input.skill_id) {
            return Err(failure("error.skill.notFound"));
        }
        if let Some(version_id) = &input.version_id {
            if input.skill_id.starts_with(LOCAL_PREFIX) {
                return Err(failure("error.skill.localHasNoVersion"));
            }
            return self.install_version(&input.agent_id, &input.skill_id, version_id, input.replace_modified, input.accept_update).await;
        }
        let agent = self.require_agent(&input.agent_id).await?;
        let detail = self.get(&input.skill_id).await?;
        let bundle = if input.skill_id.starts_with(LOCAL_PREFIX) {
            let (id, revision) = (input.skill_id.clone(), detail["version"].as_i64().unwrap_or(0));
            self.library_read(move |library| library.bundle(&id, revision)).await?
        } else {
            let path = format!("/v1/skills/{}/content", encode_uri_component(&input.skill_id));
            self.0.services.marketplace_account().download_authorized(&path, None).await.map_err(app_error)?
        };
        if !input.skill_id.starts_with(LOCAL_PREFIX) {
            self.set_cached_version(&input.skill_id, version_of(&detail));
        }
        self.install_resolved(agent, detail, bundle, input.replace_modified, input.accept_update).await
    }

    /// `installVersion({ agentId, skillId, versionId, replaceModified })`.
    pub async fn install_version(
        &self,
        agent_id: &str,
        skill_id: &str,
        version_id: &str,
        replace_modified: bool,
        accept_update: bool,
    ) -> Outcome<Value> {
        let agent = self.require_agent(agent_id).await?;
        let path =
            format!("/v1/skills/{}/versions/{}", encode_uri_component(skill_id), encode_uri_component(version_id));
        let detail = self.authorized(&path, AuthRequest::get(), None, contract::decode_detail).await?;
        let bundle = self
            .0
            .services
            .marketplace_account()
            .download_authorized(&format!("{path}/content"), None)
            .await
            .map_err(app_error)?;
        self.install_resolved(agent, detail, bundle, replace_modified, accept_update).await
    }

    /// `installLocal({ agentId, skillId, revision })`.
    pub async fn install_local(&self, agent_id: &str, skill_id: &str, revision: i64) -> Outcome<Value> {
        let id = skill_id.to_owned();
        let detail = self.library_read(move |library| library.get(&id, Some(revision))).await?;
        let id = skill_id.to_owned();
        let bundle = self.library_read(move |library| library.bundle(&id, revision)).await?;
        let agent = self.require_agent(agent_id).await?;
        self.install_resolved(agent, detail, bundle, false, false).await
    }

    /// `serialize(agentId, operation)`: one write at a time for an agent, and the write runs to its end even when the
    /// caller goes away (`Effect.uninterruptible`).
    async fn serialize<T: Send + 'static>(
        &self,
        agent_id: &str,
        operation: impl Future<Output = Outcome<T>> + Send + 'static,
    ) -> Outcome<T> {
        let gate = {
            let mut writes = self.0.writes.lock().unwrap_or_else(PoisonError::into_inner);
            Arc::clone(writes.entry(agent_id.to_owned()).or_default())
        };
        let this = self.clone();
        let agent_id = agent_id.to_owned();
        tokio::spawn(async move {
            let result = {
                let _permit = gate.lock().await;
                operation.await
            };
            let mut writes = this.0.writes.lock().unwrap_or_else(PoisonError::into_inner);
            if writes.get(&agent_id).is_some_and(|entry| Arc::strong_count(entry) <= 2) {
                writes.remove(&agent_id);
            }
            result
        })
        .await
        .map_err(|error| ChannelError::plain(error.to_string()))?
    }

    /// The `refreshAgentRuntime` of application-services.ts: the runtime refresh, and `notifySkillsChanged(agentId)`
    /// after it in any case.
    async fn refresh(&self, agent_id: &str) -> Outcome<()> {
        let agents = self.0.services.agents();
        let refreshed = agents.refresh_agent_runtime(agent_id).await;
        agents.emit_event(json!({ "type": "skills-changed", "agentId": agent_id }), None);
        refreshed.map_err(app_error)
    }

    /// `installResolved(agent, detail, bundle, replaceModified)`.
    async fn install_resolved(&self, agent: Agent, detail: Value, bundle: Vec<u8>, replace: bool, accept: bool) -> Outcome<Value> {
        let this = self.clone();
        let agent_id = agent.id.clone();
        self.serialize(&agent_id, async move { this.write_resolved(agent, detail, bundle, replace, accept).await }).await
    }

    /// `writeResolvedEffect`: the files and the lock, the install receipt of a catalog skill (its failures are
    /// ignored) and the runtime refresh.
    async fn write_resolved(&self, agent: Agent, detail: Value, bundle: Vec<u8>, replace: bool, accept: bool) -> Outcome<Value> {
        let resolved = ResolvedSkill::from_detail(&detail).map_err(services_error)?;
        let library = self.0.library.clone();
        let workspace = agent.workspace.clone();
        let installed = blocking(move || {
            let options =
                InstallOptions { replace_modified: replace, accept_update: accept, library: library.as_deref(), limit: AGENT_SKILLS_LIMIT };
            skill_lock::install(&workspace, &resolved, &bundle, &options)
        })
        .await?
        .map_err(services_error)?;
        let id = detail["id"].as_str().unwrap_or_default();
        if !id.starts_with(LOCAL_PREFIX) && !skill_lock::is_github_skill_id(id) {
            let path = format!("/v1/skills/{}/install", encode_uri_component(id));
            let request = AuthRequest::json("POST", &json!({ "receiptId": installed.receipt_id }));
            let _ = self.authorized(&path, request, None, contract::decode_install_receipt).await;
        }
        self.refresh(&agent.id).await?;
        Ok(installed.skill)
    }

    /// The lock and the skill folders that an install changes, relative to the workspace.
    const SNAPSHOT_PATHS: [&'static str; 4] = [".codebot/skills-lock.json", ".agents/skills", ".claude/skills", ".codebot/skills-disabled"];

    /// Copies the lock and the skill folders of an agent to a new folder in `<userData>/backups/skills` (macOS can clear
    /// the temporary folder); the answer is its path. Without a library root the copy goes to the temporary folder.
    pub async fn snapshot_skills(&self, agent_id: &str) -> Outcome<String> {
        let agent = self.require_agent(agent_id).await?;
        let backups = self.library_root().and_then(|root| root.parent().map(|data| data.join("backups").join("skills")));
        blocking(move || -> std::io::Result<String> {
            let base = backups.unwrap_or_else(std::env::temp_dir);
            let root = base.join(format!("codebot-skills-{}", uuid::Uuid::new_v4()));
            for (index, relative) in Self::SNAPSHOT_PATHS.iter().enumerate() {
                let from = agent.workspace.join(relative);
                if from.symlink_metadata().is_ok() {
                    copy_tree(&from, &root.join(index.to_string()))?;
                }
            }
            std::fs::create_dir_all(&root)?;
            Ok(root.to_string_lossy().into_owned())
        })
        .await?
        .map_err(|error| services_error(error.into()))
    }

    /// Puts a snapshot back (`snapshot_skills`), deletes it and refreshes the agent's runtime.
    pub async fn restore_skills(&self, agent_id: &str, token: &str) -> Outcome<()> {
        let agent = self.require_agent(agent_id).await?;
        let root = PathBuf::from(token);
        let this = self.clone();
        self.serialize(agent_id, async move {
            let workspace = agent.workspace.clone();
            let saved = root.clone();
            blocking(move || -> std::io::Result<()> {
                for (index, relative) in Self::SNAPSHOT_PATHS.iter().enumerate() {
                    let target = workspace.join(relative);
                    let source = saved.join(index.to_string());
                    // Copy to a temporary sibling first: a failed copy leaves the current folder as it was.
                    let staged = if source.symlink_metadata().is_ok() {
                        let name = target.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                        let staged = target.with_file_name(format!("{name}.restoring-{}", uuid::Uuid::new_v4()));
                        if let Err(error) = copy_tree(&source, &staged) {
                            let _ = std::fs::remove_dir_all(&staged);
                            let _ = std::fs::remove_file(&staged);
                            return Err(error);
                        }
                        Some(staged)
                    } else {
                        None
                    };
                    if let Ok(meta) = target.symlink_metadata() {
                        if meta.is_dir() { std::fs::remove_dir_all(&target)? } else { std::fs::remove_file(&target)? }
                    }
                    if let Some(staged) = staged {
                        std::fs::rename(&staged, &target)?;
                    }
                }
                let _ = std::fs::remove_dir_all(&saved);
                Ok(())
            })
            .await?
            .map_err(|error| services_error(error.into()))?;
            this.refresh(&agent.id).await
        })
        .await
    }

    /// `uninstall(input)`.
    pub async fn uninstall(&self, input: &Removal) -> Outcome<()> {
        let this = self.clone();
        let input = input.clone();
        self.serialize(&input.agent_id.clone(), async move {
            let agent = this.require_agent(&input.agent_id).await?;
            let (skill_id, remove_modified) = (input.skill_id.clone(), input.remove_modified);
            let removed = blocking(move || skill_lock::uninstall(&agent.workspace, &skill_id, remove_modified))
                .await?
                .map_err(services_error)?;
            if removed {
                this.refresh(&input.agent_id).await?;
            }
            Ok(())
        })
        .await
    }

    /// `setEnabled(input)`.
    pub async fn set_enabled(&self, input: &Enablement) -> Outcome<Value> {
        let this = self.clone();
        let input = input.clone();
        self.serialize(&input.agent_id.clone(), async move {
            let agent = this.require_agent(&input.agent_id).await?;
            let (skill_id, enabled) = (input.skill_id.clone(), input.enabled);
            let change = blocking(move || skill_lock::set_enabled(&agent.workspace, &skill_id, enabled))
                .await?
                .map_err(services_error)?;
            if change.changed {
                this.refresh(&input.agent_id).await?;
            }
            Ok(change.skill)
        })
        .await
    }

    // ---- publishing and templates ------------------------------------------------------------------------------

    async fn locked(&self, agent: &Agent) -> Outcome<(Vec<(String, LockEntry)>, Map<String, Value>)> {
        let workspace = agent.workspace.clone();
        blocking(move || {
            let lock = skill_install::read_lock(&workspace).map_err(services_error)?;
            Ok((lock.skills, raw_lock_entries(&workspace)))
        })
        .await?
    }

    /// `publishedReferenceEffect(agent, entry)`.
    async fn published_reference(&self, agent: &Agent, entry: &LockEntry, raw: &Map<String, Value>) -> Outcome<Value> {
        let (workspace, checked) = (agent.workspace.clone(), entry.clone());
        let state = blocking(move || skill_install::installed_state(&workspace, &checked)).await?;
        if state != "installed" {
            return Err(ChannelError::plain(source_text("error.skill.publishNeedsRepair", &[("name", &entry.name)])));
        }
        let stored = raw.get(&entry.skill_id).and_then(|raw| raw.get("versionId")).and_then(Value::as_str);
        let version_id = match stored.filter(|id| !id.is_empty()) {
            Some(version_id) => version_id.to_owned(),
            None => {
                let detail = self.get(&entry.skill_id).await?;
                if detail.get("version").and_then(Value::as_f64) != entry.version.as_f64() {
                    return Err(ChannelError::plain(source_text(
                        "error.skill.publishUntracked",
                        &[("name", &entry.name)],
                    )));
                }
                detail["versionId"].as_str().unwrap_or_default().to_owned()
            }
        };
        Ok(json!({
            "skillId": entry.skill_id,
            "versionId": version_id,
            "slug": entry.slug,
            "name": entry.name,
            "version": Value::Number(entry.version.clone()),
        }))
    }

    /// `listPublishable(agentId)`.
    pub async fn list_publishable(&self, agent_id: &str) -> Outcome<Vec<Value>> {
        let agent = self.require_agent(agent_id).await?;
        let (entries, raw) = self.locked(&agent).await?;
        let mut result = Vec::new();
        for (_, entry) in &entries {
            if entry.enabled == Some(false) {
                continue;
            }
            if entry.skill_id.starts_with(LOCAL_PREFIX) {
                return Err(failure("error.skill.publishLocalFirst"));
            }
            if skill_lock::is_github_skill_id(&entry.skill_id) {
                return Err(ChannelError::plain(source_text("error.skill.publishGithub", &[("name", &entry.name)])));
            }
            result.push(self.published_reference(&agent, entry, &raw).await?);
        }
        sort_by_name(&mut result);
        Ok(result)
    }

    /// `listTemplateSkills(agentId)`.
    pub async fn list_template_skills(&self, agent_id: &str) -> Outcome<Vec<Value>> {
        let agent = self.require_agent(agent_id).await?;
        let (entries, raw) = self.locked(&agent).await?;
        let mut result = Vec::new();
        for (_, entry) in &entries {
            if entry.enabled == Some(false) {
                continue;
            }
            if entry.skill_id.starts_with(LOCAL_PREFIX) || skill_lock::is_github_skill_id(&entry.skill_id) {
                let path = primary_directory(&agent.workspace, &entry.slug).join("SKILL.md");
                let name = entry.name.clone();
                result.push(blocking(move || embedded_skill(&path, &name)).await??);
            } else {
                let mut reference = self.published_reference(&agent, entry, &raw).await?;
                let mut with_kind = Map::new();
                with_kind.insert("kind".to_owned(), json!("marketplace"));
                if let Value::Object(fields) = reference.take() {
                    with_kind.extend(fields);
                }
                result.push(Value::Object(with_kind));
            }
        }
        let provider = folder_provider(&agent.provider)?;
        let workspace = agent.workspace.clone();
        let locked: std::collections::BTreeSet<String> =
            entries.iter().flat_map(|(_, entry)| entry.all_folders()).collect();
        let folder_skills = blocking(move || -> Outcome<Vec<Value>> {
            let mut out = Vec::new();
            for skill in list_folder_skills(&workspace, &provider, &locked) {
                if skill.problem.is_some()
                    || skill.location.is_empty()
                    || MANAGED_SKILL_SLUGS.contains(&skill.slug.as_str())
                {
                    continue;
                }
                out.push(embedded_skill(&workspace.join(&skill.location).join("SKILL.md"), &skill.name)?);
            }
            Ok(out)
        })
        .await??;
        result.extend(folder_skills);
        let mut slugs = std::collections::HashSet::new();
        for skill in &result {
            let slug = skill["slug"].as_str().unwrap_or_default();
            if !slugs.insert(slug.to_owned()) {
                return Err(ChannelError::plain(source_text("error.skill.duplicateSlug", &[("slug", slug)])));
            }
        }
        sort_by_name(&mut result);
        Ok(result)
    }

    // ---- the local library -------------------------------------------------------------------------------------

    /// `library.listWithUnreadable()`.
    pub async fn library_list(&self) -> Outcome<Value> {
        self.library_read(|library| library.list_with_unreadable()).await
    }

    /// `library.get(id, revision)`.
    pub async fn library_get(&self, id: &str, revision: Option<i64>) -> Outcome<Value> {
        let id = id.to_owned();
        self.library_read(move |library| library.get(&id, revision)).await
    }

    /// `library.create(agentId, sourcePath)`.
    pub async fn library_create(&self, agent_id: &str, source: &str) -> Outcome<Value> {
        self.require_library()?;
        let workspace = self.find_agent(agent_id).await?.map(|agent| agent.workspace);
        let source = source.to_owned();
        self.library_write_source(move |library| {
            if let Some(workspace) = &workspace {
                source_file_errors(workspace, &source)?;
            }
            library.create_from_source(workspace.as_deref(), &source, None).map_err(services_error)
        })
        .await
    }

    /// `library.revise(agentId, id, expectedRevision, sourcePath)`.
    pub async fn library_revise(&self, agent_id: &str, id: &str, expected: i64, source: &str) -> Outcome<Value> {
        self.require_library()?;
        let workspace = self.find_agent(agent_id).await?.map(|agent| agent.workspace);
        let (id, source) = (id.to_owned(), source.to_owned());
        self.library_write_source(move |library| {
            let current = library.get(&id, None).map_err(services_error)?;
            if let (Some(workspace), Some(true)) = (&workspace, current["version"].as_i64().map(|v| v == expected)) {
                source_file_errors(workspace, &source)?;
            }
            library.revise_from_source(workspace.as_deref(), &id, expected, &source).map_err(services_error)
        })
        .await
    }

    /// `library.bundle(id, revision)`.
    pub async fn library_bundle(&self, id: &str, revision: i64) -> Outcome<Vec<u8>> {
        let id = id.to_owned();
        self.library_read(move |library| library.bundle(&id, revision)).await
    }

    pub async fn library_add(&self, bytes: Vec<u8>) -> Outcome<Value> {
        self.library_write(move |library| library.create_from_bundle(&bytes, None)).await
    }

    pub async fn locked_skill_ids(&self, agent_id: &str) -> Outcome<Vec<String>> {
        let agent = self.require_agent(agent_id).await?;
        Ok(self.locked(&agent).await?.0.into_iter().map(|(id, _)| id).collect())
    }

    /// `library.withdraw(id, revision)`.
    pub async fn library_withdraw(&self, id: &str, revision: i64) -> Outcome<()> {
        let id = id.to_owned();
        self.library_write(move |library| library.withdraw(&id, revision)).await
    }

    /// `localSkillLearner(skills).read(skillId)` (`src/main/local-skill-learner.ts`): `{ description, instructions,
    /// revision }` of the latest revision.
    pub async fn learner_read(&self, skill_id: &str) -> Outcome<Value> {
        let detail = self.library_get(skill_id, None).await?;
        Ok(json!({
            "description": detail["description"],
            "instructions": detail["instructions"],
            "revision": detail["version"],
        }))
    }

    /// `localSkillLearner(skills).save(agentId, draft)`: the draft (`LearnedSkillDraft`) becomes revision 1 or the next
    /// revision of the skill, which is then installed for the agent (withdrawn again when the install fails). The
    /// answer is the `SkillConversationEvent`.
    pub async fn learner_save(&self, agent_id: &str, draft: &Value) -> Outcome<Value> {
        let text = |key: &str| draft[key].as_str().unwrap_or_default().to_owned();
        let (description, instructions) = (text("description"), text("instructions"));
        let creating = draft["action"] == "create";
        let saved = if creating {
            let bytes = learned_bundle(&[("name", text("name")), ("description", description)], &instructions, None)?;
            self.library_add(bytes).await?
        } else {
            let (id, expected) = (text("skillId"), draft["expectedRevision"].as_i64().unwrap_or(0));
            let old = self.library_bundle(&id, expected).await?;
            let bytes = learned_bundle(&[("description", description)], &instructions, Some(&old))?;
            self.library_write(move |library| library.revise_from_bundle(&id, expected, &bytes)).await?
        };
        let (id, revision) = (saved["id"].as_str().unwrap_or_default().to_owned(), saved["version"].as_i64().unwrap_or(0));
        if let Err(error) = Skills::install_local(self, agent_id, &id, revision).await {
            let _ = self.library_withdraw(&id, revision).await;
            return Err(error);
        }
        Ok(json!({
            "action": if creating { "created" } else { "revised" },
            "skillId": id,
            "revision": revision,
            "skillName": saved["name"],
        }))
    }
}

/// `embeddedSkill(path, label)`: the `SKILL.md` of a skill folder for a template.
fn embedded_skill(path: &Path, label: &str) -> Outcome<Value> {
    let too_large = || ChannelError::plain(source_text("error.skill.templateMarkdownTooLarge", &[("name", label)]));
    let stats = std::fs::metadata(path).map_err(|error| crate::node_file::io_error(&error, "stat", Some(path), None))?;
    if stats.len() > TEMPLATE_SKILL_MARKDOWN as u64 {
        return Err(too_large());
    }
    let bytes = std::fs::read(path).map_err(|error| crate::node_file::io_error(&error, "open", Some(path), None))?;
    let markdown = String::from_utf8_lossy(&bytes).into_owned();
    if crate::js::js_len(&markdown) > TEMPLATE_SKILL_MARKDOWN {
        return Err(too_large());
    }
    let info = inspect_skill_markdown(&markdown).map_err(|error| ChannelError::plain(format!("{label}: {}", error.message)))?;
    Ok(json!({ "kind": "embedded", "slug": info.slug, "name": info.name, "markdown": markdown }))
}

// ---- the shared service ----------------------------------------------------------------------------------------------

fn to_service_error(error: ChannelError) -> ServiceError {
    ServiceError { message: error.message, reference: error.reference }
}

/// `newBundle` / `revisedBundle` of `local-skill-learner.ts`: a `SKILL.md` of `---\n<yaml of the fields>---\n\n<text>\n`.
/// With the bundle of the revision before, its other files stay and its frontmatter keeps its other fields.
fn learned_bundle(fields: &[(&str, String)], instructions: &str, old: Option<&[u8]>) -> Outcome<Vec<u8>> {
    use serde_yaml_ng::{Mapping, Value as Yaml};
    let plain = |error: String| ChannelError::plain(error);
    let (mut files, executable, mut metadata) = match old {
        None => (std::collections::BTreeMap::new(), std::collections::BTreeSet::new(), Mapping::new()),
        Some(bytes) => {
            let archive = codebot_catalog::skills::read_skill_archive(bytes).map_err(|e| plain(e.message))?;
            let text = String::from_utf8(archive.files.get("SKILL.md").cloned().unwrap_or_default())
                .map_err(|_| plain("The encoded data was not valid for encoding utf-8".into()))?;
            let frontmatter = regex::Regex::new(r"^---\s*\r?\n([\s\S]*?)\r?\n---(?:\r?\n|$)")
                .map_err(|e| plain(e.to_string()))?
                .captures(&text)
                .map_or(String::new(), |found| found[1].to_owned());
            let metadata: Yaml = serde_yaml_ng::from_str(&frontmatter).map_err(|e| plain(e.to_string()))?;
            let Yaml::Mapping(metadata) = metadata else {
                return Err(plain("The skill has no frontmatter to keep.".into()));
            };
            (archive.files, archive.executable, metadata)
        }
    };
    for (key, value) in fields {
        metadata.insert(Yaml::String((*key).to_owned()), Yaml::String(value.clone()));
    }
    let yaml = serde_yaml_ng::to_string(&metadata).map_err(|e| plain(e.to_string()))?;
    let markdown = format!("---\n{yaml}---\n\n{}\n", codebot_catalog::skills::js_trim(instructions));
    files.insert("SKILL.md".into(), markdown.into_bytes());
    codebot_services::skill_source::zip_files(&files, &executable).map_err(services_error)
}

/// Copies a file, a link or a folder with its content.
fn copy_tree(from: &Path, to: &Path) -> std::io::Result<()> {
    let meta = from.symlink_metadata()?;
    if let Some(parent) = to.parent() {
        std::fs::create_dir_all(parent)?;
    }
    if meta.is_dir() {
        std::fs::create_dir_all(to)?;
        for entry in std::fs::read_dir(from)? {
            let entry = entry?;
            copy_tree(&entry.path(), &to.join(entry.file_name()))?;
        }
    } else if meta.file_type().is_symlink() {
        #[cfg(unix)]
        std::os::unix::fs::symlink(std::fs::read_link(from)?, to)?;
    } else {
        std::fs::copy(from, to)?;
    }
    Ok(())
}

fn revision_number(revision: u64) -> i64 {
    i64::try_from(revision).unwrap_or(i64::MAX)
}

#[async_trait::async_trait]
impl codebot_app_services::SkillService for Skills {
    async fn list_installed(&self, agent_id: &str) -> Result<Vec<Value>, ServiceError> {
        Skills::list_installed(self, agent_id).await.map_err(to_service_error)
    }

    async fn list_publishable(&self, agent_id: &str) -> Result<Vec<Value>, ServiceError> {
        Skills::list_publishable(self, agent_id).await.map_err(to_service_error)
    }

    async fn list_template_skills(&self, agent_id: &str) -> Result<Vec<Value>, ServiceError> {
        Skills::list_template_skills(self, agent_id).await.map_err(to_service_error)
    }

    async fn install_version(&self, agent_id: &str, skill_id: &str, version_id: &str, accept_update: bool) -> Result<Value, ServiceError> {
        Skills::install_version(self, agent_id, skill_id, version_id, false, accept_update).await.map_err(to_service_error)
    }

    async fn snapshot_skills(&self, agent_id: &str) -> Result<String, ServiceError> {
        Skills::snapshot_skills(self, agent_id).await.map_err(to_service_error)
    }

    async fn restore_skills(&self, agent_id: &str, token: &str) -> Result<(), ServiceError> {
        Skills::restore_skills(self, agent_id, token).await.map_err(to_service_error)
    }

    async fn discard_skills_snapshot(&self, token: &str) {
        let _ = std::fs::remove_dir_all(token);
    }

    async fn uninstall(&self, agent_id: &str, skill_id: &str) -> Result<(), ServiceError> {
        let removal = Removal { agent_id: agent_id.to_owned(), skill_id: skill_id.to_owned(), remove_modified: false };
        Skills::uninstall(self, &removal).await.map_err(to_service_error)
    }

    async fn install_local(&self, agent_id: &str, skill_id: &str, revision: u64) -> Result<Value, ServiceError> {
        Skills::install_local(self, agent_id, skill_id, revision_number(revision)).await.map_err(to_service_error)
    }

    async fn install(&self, input: Value) -> Result<Value, ServiceError> {
        let input = contract::parse_installation(Some(&input)).map_err(to_service_error)?;
        Skills::install(self, &input).await.map_err(to_service_error)
    }

    async fn uninstall_input(&self, input: Value) -> Result<(), ServiceError> {
        let input = contract::parse_removal(Some(&input)).map_err(to_service_error)?;
        Skills::uninstall(self, &input).await.map_err(to_service_error)
    }

    async fn set_enabled(&self, input: Value) -> Result<Value, ServiceError> {
        let input = contract::parse_enablement(Some(&input)).map_err(to_service_error)?;
        Skills::set_enabled(self, &input).await.map_err(to_service_error)
    }

    async fn read_github(&self, link: &str) -> Result<Value, ServiceError> {
        Skills::read_github(self, link).await.map_err(to_service_error)
    }

    async fn list_installed_for_chat_tags(&self, agent_id: &str, problems: bool) -> Result<Vec<Value>, ServiceError> {
        Skills::list_installed_for_chat_tags(self, agent_id, problems).await.map_err(to_service_error)
    }

    async fn library_list(&self) -> Result<Vec<Value>, ServiceError> {
        let listing = Skills::library_list(self).await.map_err(to_service_error)?;
        Ok(listing["skills"].as_array().cloned().unwrap_or_default())
    }

    async fn library_listing(&self) -> Result<Value, ServiceError> {
        Skills::library_list(self).await.map_err(to_service_error)
    }

    async fn library_create(&self, agent_id: &str, source_path: &str) -> Result<Value, ServiceError> {
        Skills::library_create(self, agent_id, source_path).await.map_err(to_service_error)
    }

    async fn library_revise(
        &self,
        agent_id: &str,
        id: &str,
        expected_revision: u64,
        source_path: &str,
    ) -> Result<Value, ServiceError> {
        Skills::library_revise(self, agent_id, id, revision_number(expected_revision), source_path)
            .await
            .map_err(to_service_error)
    }

    async fn library_bundle(&self, id: &str, revision: u64) -> Result<Vec<u8>, ServiceError> {
        Skills::library_bundle(self, id, revision_number(revision)).await.map_err(to_service_error)
    }

    async fn learner_read(&self, skill_id: &str) -> Result<Value, ServiceError> {
        Skills::learner_read(self, skill_id).await.map_err(to_service_error)
    }

    async fn learner_save(&self, agent_id: &str, draft: Value) -> Result<Value, ServiceError> {
        Skills::learner_save(self, agent_id, &draft).await.map_err(to_service_error)
    }

    async fn library_withdraw(&self, id: &str, revision: u64) -> Result<(), ServiceError> {
        Skills::library_withdraw(self, id, revision_number(revision)).await.map_err(to_service_error)
    }
}

/// The file errors of `sourceEffect(agentId, sourcePath)` as Node writes them (`realpath`, `lstat`), in its order. Other
/// failures (a bad path, a link, not a folder) are left to `LocalSkillLibrary`, which gives their messages.
fn source_file_errors(workspace: &Path, source: &str) -> Outcome<()> {
    use crate::node_file::io_error;
    if source.is_empty()
        || source.starts_with('/')
        || source.contains('\\')
        || source.split('/').any(|part| part == ".." || part.is_empty())
    {
        return Ok(());
    }
    let root = std::fs::canonicalize(workspace).map_err(|error| io_error(&error, "realpath", Some(workspace), None))?;
    let mut current = root.clone();
    for part in source.split('/').filter(|part| *part != ".") {
        current.push(part);
        let meta =
            std::fs::symlink_metadata(&current).map_err(|error| io_error(&error, "lstat", Some(&current), None))?;
        if meta.file_type().is_symlink() {
            return Ok(());
        }
    }
    if current == root || !std::fs::symlink_metadata(&current).is_ok_and(|meta| meta.is_dir()) {
        return Ok(());
    }
    let file = current.join("SKILL.md");
    std::fs::symlink_metadata(&file).map_err(|error| io_error(&error, "lstat", Some(&file), None))?;
    Ok(())
}
