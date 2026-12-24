//! Skills from a GitHub link (`src/main/github-skill-source.ts`): `read(link)` lists the skills of a repository folder
//! at one commit, `download(address)` packs one skill as a skill package (the last 8 downloads are kept).
//!
//! The requests go to the GitHub API and to the raw file host (both can be set for tests), 8 at a time, each with
//! a 30-second limit. Every failure is an `Error` with the source text of `error.skill.github*`.
use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use codebot_catalog::collate::locale_compare;
use codebot_catalog::skills::{MAX_BYTES, inspect_skill_markdown, is_unsafe_archive_path};
use codebot_services::skill_lock::GithubAddress;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::agent_text::{source_text, text};
use crate::error::{ChannelError, Outcome};
use crate::js::{js_len, js_trim};
use crate::marketplace::encode_uri_component;

const API: &str = "https://api.github.com";
const RAW: &str = "https://raw.githubusercontent.com";
const MAX_FILES: usize = 200;
const CONCURRENCY: usize = 8;
const REF_TRIES: usize = 4;
const MAX_PATH_LENGTH: usize = 1024;
const DOWNLOADS_KEPT: usize = 8;
/// `GITHUB_REQUEST_TIMEOUT_MS`.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
/// `GITHUB_SKILL_ID_PREFIX`.
const ID_PREFIX: &str = "github:";
/// `GITHUB_SKILL_ID_MAX_LENGTH`.
const ID_MAX_LENGTH: usize = 256;
/// `GITHUB_SKILLS_PER_LINK`.
const SKILLS_PER_LINK: usize = 100;
/// `GITHUB_SKILL_INSTRUCTIONS_MAX_LENGTH`.
const INSTRUCTIONS_MAX_LENGTH: f64 = 128.0 * 1024.0;
/// `new Date(0).toISOString()`.
const EPOCH: &str = "1970-01-01T00:00:00.000Z";

/// Where the requests go: the GitHub API and the raw file host.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GithubOptions {
    pub api: String,
    pub raw: String,
}

impl Default for GithubOptions {
    fn default() -> Self {
        Self { api: API.to_owned(), raw: RAW.to_owned() }
    }
}

/// A packed skill: its `MarketplaceSkillDetail` and the zip.
#[derive(Debug, Clone)]
pub struct Download {
    pub detail: Value,
    pub bundle: Vec<u8>,
}

/// `githubSkillSource(fetch)`.
pub struct GithubSource {
    options: GithubOptions,
    agent: ureq::Agent,
    /// In insertion order, like the TS `Map`.
    downloads: Mutex<Vec<(String, Download)>>,
}

fn failure(message: String) -> ChannelError {
    ChannelError::plain(message)
}

fn unavailable() -> ChannelError {
    failure(text("error.skill.githubUnavailable"))
}

/// `isGithubOwner(name)`: `/^[A-Za-z0-9](?:[A-Za-z0-9-]{0,38})$/u`.
fn is_owner(name: &str) -> bool {
    let bytes = name.as_bytes();
    (1..=39).contains(&bytes.len())
        && bytes[0].is_ascii_alphanumeric()
        && bytes[1..].iter().all(|b| b.is_ascii_alphanumeric() || *b == b'-')
}

/// `isGithubRepo(name)`: `/^[A-Za-z0-9._-]{1,100}$/u`.
fn is_repo(name: &str) -> bool {
    (1..=100).contains(&name.len()) && name.bytes().all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
}

/// `isGithubCommit(sha)`: `/^[0-9a-f]{40}$/u`.
fn is_commit(sha: &str) -> bool {
    sha.len() == 40 && sha.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// `isGithubSkillPath(path)`.
fn is_skill_path(path: &str) -> bool {
    path.is_empty() || path.split('/').all(|part| !part.is_empty() && part != "." && part != ".." && !part.contains('\\'))
}

/// `githubSkillId(address)`.
pub fn skill_id(address: &GithubAddress) -> String {
    format!("{ID_PREFIX}{}/{}@{}:{}", address.owner, address.repo, address.commit, address.path)
}

/// `decodeURIComponent(text)`, or `None` where it throws (a bad escape, bytes that are not UTF-8).
fn decode_uri_component(text: &str) -> Option<String> {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' {
            let digit = |at: usize| bytes.get(at).and_then(|b| char::from(*b).to_digit(16));
            let (high, low) = (digit(index + 1)?, digit(index + 2)?);
            out.push(u8::try_from(high * 16 + low).ok()?);
            index += 3;
        } else {
            out.push(bytes[index]);
            index += 1;
        }
    }
    String::from_utf8(out).ok()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LinkKind {
    Repository,
    Tree,
    Blob,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Link {
    owner: String,
    repo: String,
    kind: LinkKind,
    rest: Vec<String>,
}

/// `parseGithubLink(text)`.
fn parse_link(text: &str) -> Option<Link> {
    let trimmed = js_trim(text);
    let lower = trimmed.get(..8).unwrap_or(trimmed).to_ascii_lowercase();
    let address =
        if lower.starts_with("https://") || lower.starts_with("http://") { trimmed.to_owned() } else { format!("https://{trimmed}") };
    let url = url::Url::parse(&address).ok()?;
    let host = url.host_str()?;
    if host != "github.com" && host != "www.github.com" {
        return None;
    }
    let parts: Vec<String> =
        url.path().split('/').filter(|part| !part.is_empty()).map(decode_uri_component).collect::<Option<_>>()?;
    let owner = parts.first().cloned().unwrap_or_default();
    let raw_repo = parts.get(1).cloned().unwrap_or_default();
    let repo = raw_repo.strip_suffix(".git").unwrap_or(&raw_repo).to_owned();
    if !is_owner(&owner) || !is_repo(&repo) {
        return None;
    }
    let rest: Vec<String> = parts.iter().skip(3).cloned().collect();
    match parts.get(2).map(String::as_str) {
        None => Some(Link { owner, repo, kind: LinkKind::Repository, rest: Vec::new() }),
        Some("tree") if !rest.is_empty() => Some(Link { owner, repo, kind: LinkKind::Tree, rest }),
        Some("blob") if !rest.is_empty() => Some(Link { owner, repo, kind: LinkKind::Blob, rest }),
        Some(_) => None,
    }
}

#[derive(Debug, Clone)]
struct TreeEntry {
    path: String,
    size: f64,
    link: bool,
    executable: bool,
}

struct Tree {
    files: Vec<TreeEntry>,
    truncated: bool,
}

struct Resolved {
    sha: String,
    committed_at: String,
    path: String,
}

/// `filesIn(files, folder)`: the files under the folder, with paths relative to it.
fn files_in(files: &[TreeEntry], folder: &str) -> Vec<TreeEntry> {
    if folder.is_empty() {
        return files.to_vec();
    }
    let prefix = format!("{folder}/");
    files
        .iter()
        .filter_map(|file| file.path.strip_prefix(&prefix).map(|path| TreeEntry { path: path.to_owned(), ..file.clone() }))
        .collect()
}

/// `packageFiles(files, folder)`.
fn package_files(files: &[TreeEntry], folder: &str) -> Vec<TreeEntry> {
    files_in(files, folder).into_iter().filter(|file| !is_unsafe_archive_path(&file.path)).collect()
}

/// `packageProblem(own)`.
fn package_problem(own: &[TreeEntry]) -> Option<String> {
    if own.iter().any(|file| file.link) {
        return Some(text("error.skill.symlinks"));
    }
    if own.len() > MAX_FILES {
        return Some(source_text("error.skill.tooManyFiles", &[("limit", &MAX_FILES.to_string())]));
    }
    if own.iter().map(|file| file.size).sum::<f64>() > MAX_BYTES as f64 {
        return Some(text("error.skill.expandedTooLarge"));
    }
    None
}

/// The JavaScript default sort of strings (UTF-16 code units).
fn sort_js(list: &mut [String]) {
    list.sort_by(|a, b| a.encode_utf16().cmp(b.encode_utf16()));
}

/// `SKILL_FRONTMATTER` of skill-package.ts.
fn frontmatter_length(text: &str) -> usize {
    static FRONTMATTER: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(&format!(r"(?s)^---[{}]*\r?\n(.*?)\r?\n---(?:\r?\n|$)", codebot_catalog::JS_SPACE_CLASS))
            .expect("regex")
    });
    FRONTMATTER.find(text).map_or(0, |found| found.end())
}

/// `new TextDecoder("utf-8").decode(bytes)`: invalid bytes become U+FFFD and a leading byte order mark goes.
fn decode_utf8(bytes: &[u8]) -> String {
    let text = String::from_utf8_lossy(bytes);
    text.strip_prefix('\u{FEFF}').unwrap_or(&text).to_owned()
}

/// Runs `work` on each item, `CONCURRENCY` at a time; the results keep the order of the items. The first failure (in
/// item order) is the answer, as every failure here has the same text.
fn each<T: Sync, R: Send>(items: &[T], work: impl Fn(&T) -> Outcome<R> + Sync) -> Outcome<Vec<R>> {
    let next = AtomicUsize::new(0);
    let results: Vec<Mutex<Option<Outcome<R>>>> = items.iter().map(|_| Mutex::new(None)).collect();
    std::thread::scope(|scope| {
        for _ in 0..CONCURRENCY.min(items.len()) {
            scope.spawn(|| {
                loop {
                    let index = next.fetch_add(1, Ordering::SeqCst);
                    let Some(item) = items.get(index) else { break };
                    let result = work(item);
                    let failed = result.is_err();
                    *results[index].lock().unwrap_or_else(PoisonError::into_inner) = Some(result);
                    if failed {
                        // `Effect.forEach` stops at the first failure: the items not yet started do not run.
                        next.store(items.len(), Ordering::SeqCst);
                        break;
                    }
                }
            });
        }
    });
    let mut out = Vec::with_capacity(items.len());
    for slot in results {
        match slot.into_inner().unwrap_or_else(PoisonError::into_inner) {
            Some(Ok(value)) => out.push(value),
            Some(Err(error)) => return Err(error),
            None => {}
        }
    }
    Ok(out)
}

/// An answer of GitHub: the status, the `x-ratelimit-remaining` header, and the body (`Err` when it could not be read).
type Answer = (u16, Option<String>, Result<Vec<u8>, ()>);

impl GithubSource {
    pub fn new(options: GithubOptions) -> Self {
        let agent: ureq::Agent = ureq::Agent::config_builder()
            .http_status_as_error(false)
            .tls_config(codebot_tls::for_ureq())
            .timeout_global(Some(REQUEST_TIMEOUT))
            .build()
            .into();
        Self { options, agent, downloads: Mutex::new(Vec::new()) }
    }

    /// `request(url)`: the status, the `x-ratelimit-remaining` header and the body. A network failure is
    /// `error.skill.githubUnavailable`.
    fn request(&self, url: &str) -> Outcome<Answer> {
        let mut response = self
            .agent
            .get(url)
            .header("Accept", "application/vnd.github+json")
            .header("User-Agent", "CodeBot")
            .call()
            .map_err(|_| unavailable())?;
        let status = response.status().as_u16();
        let remaining =
            response.headers().get("x-ratelimit-remaining").and_then(|value| value.to_str().ok()).map(str::to_owned);
        let body = response.body_mut().with_config().limit(u64::MAX).read_to_vec().map_err(|_| ());
        Ok((status, remaining, body))
    }

    /// `api(path)`: the JSON body, `None` for 404 and 422.
    fn api(&self, path: &str) -> Outcome<Option<Value>> {
        let (status, remaining, body) = self.request(&format!("{}{path}", self.options.api))?;
        if status == 404 || status == 422 {
            return Ok(None);
        }
        if (status == 403 || status == 429) && remaining.as_deref() == Some("0") {
            return Err(failure(text("error.skill.githubRateLimited")));
        }
        if !(200..300).contains(&status) {
            return Err(unavailable());
        }
        let body = body.map_err(|()| unavailable())?;
        serde_json::from_slice(&body).map(Some).map_err(|_| unavailable())
    }

    /// `raw(address, file)`: the bytes of a file at the commit.
    fn raw(&self, address: &GithubAddress, file: &str) -> Outcome<Vec<u8>> {
        let parts = [address.owner.as_str(), address.repo.as_str(), address.commit.as_str()]
            .into_iter()
            .chain(file.split('/'))
            .map(encode_uri_component)
            .collect::<Vec<_>>()
            .join("/");
        let (status, _, body) = self.request(&format!("{}/{parts}", self.options.raw))?;
        if !(200..300).contains(&status) {
            return Err(unavailable());
        }
        body.map_err(|()| unavailable())
    }

    /// `commit(owner, repo, ref)`: the commit and its date, `None` when GitHub does not know the ref.
    fn commit(&self, owner: &str, repo: &str, reference: &str) -> Outcome<Option<(String, String)>> {
        let reference = reference.split('/').map(encode_uri_component).collect::<Vec<_>>().join("/");
        let Some(body) = self.api(&format!("/repos/{owner}/{repo}/commits/{reference}"))? else { return Ok(None) };
        let date = body.get("commit").and_then(|commit| commit.get("committer")).and_then(|committer| committer.get("date"));
        let sha = body.as_object().and_then(|body| body.get("sha")).and_then(Value::as_str).filter(|sha| is_commit(sha));
        let Some(sha) = sha else { return Err(unavailable()) };
        let committed_at = date.and_then(Value::as_str).unwrap_or(EPOCH).to_owned();
        Ok(Some((sha.to_owned(), committed_at)))
    }

    /// `tree(address)`: the blobs of the commit.
    fn tree(&self, owner: &str, repo: &str, commit: &str) -> Outcome<Tree> {
        let body = self.api(&format!("/repos/{owner}/{repo}/git/trees/{commit}?recursive=1"))?;
        let Some(entries) = body.as_ref().filter(|body| body.is_object()).and_then(|body| body.get("tree")).and_then(Value::as_array)
        else {
            return Err(unavailable());
        };
        let files = entries
            .iter()
            .filter(|entry| entry.is_object() && entry.get("type") == Some(&json!("blob")))
            .filter_map(|entry| {
                let path = entry.get("path")?.as_str()?;
                let size = entry.get("size")?.as_f64()?;
                let mode = entry.get("mode").and_then(Value::as_str);
                Some(TreeEntry { path: path.to_owned(), size, link: mode == Some("120000"), executable: mode == Some("100755") })
            })
            .collect();
        let truncated = body.as_ref().and_then(|body| body.get("truncated")) == Some(&Value::Bool(true));
        Ok(Tree { files, truncated })
    }

    /// `resolve(link)`: the commit of the link and the folder in it.
    fn resolve(&self, link: &Link) -> Outcome<Resolved> {
        let repository = format!("{}/{}", link.owner, link.repo);
        let not_found = || failure(source_text("error.skill.githubNotFound", &[("repository", &repository)]));
        if link.kind == LinkKind::Repository {
            let (sha, committed_at) = self.commit(&link.owner, &link.repo, "HEAD")?.ok_or_else(not_found)?;
            return Ok(Resolved { sha, committed_at, path: String::new() });
        }
        for split in 1..=link.rest.len().min(REF_TRIES) {
            let Some((sha, committed_at)) = self.commit(&link.owner, &link.repo, &link.rest[..split].join("/"))? else {
                continue;
            };
            let after = &link.rest[split..];
            let kept = if link.kind == LinkKind::Blob { &after[..after.len().saturating_sub(1)] } else { after };
            let path = kept.join("/");
            if !is_skill_path(&path) || js_len(&path) > MAX_PATH_LENGTH {
                return Err(failure(text("error.skill.githubLinkInvalid")));
            }
            return Ok(Resolved { sha, committed_at, path });
        }
        Err(not_found())
    }

    /// `readSkill(address, files)`: the skill of the folder, `None` when it has no usable `SKILL.md`.
    fn read_skill(&self, address: &GithubAddress, files: &[TreeEntry]) -> Outcome<Option<Value>> {
        let own = files_in(files, &address.path);
        let Some(markdown) = own.iter().find(|file| file.path == "SKILL.md") else { return Ok(None) };
        if markdown.size > INSTRUCTIONS_MAX_LENGTH {
            return Ok(None);
        }
        let id = skill_id(address);
        if js_len(&id) > ID_MAX_LENGTH {
            return Ok(None);
        }
        let file = if address.path.is_empty() { "SKILL.md".to_owned() } else { format!("{}/SKILL.md", address.path) };
        let text = decode_utf8(&self.raw(address, &file)?);
        let Ok(metadata) = inspect_skill_markdown(&text) else { return Ok(None) };
        let mut paths: Vec<String> = own.iter().map(|file| file.path.clone()).collect();
        sort_js(&mut paths);
        paths.truncate(MAX_FILES);
        Ok(Some(json!({
            "id": id,
            "path": address.path,
            "slug": metadata.slug,
            "name": metadata.name,
            "description": metadata.description,
            "instructions": js_trim(&text[frontmatter_length(&text)..]),
            "files": paths,
        })))
    }

    /// `read(link)`: the `GithubSkillSource` of a link.
    pub fn read(&self, link_text: &str) -> Outcome<Value> {
        let link = parse_link(link_text).ok_or_else(|| failure(text("error.skill.githubLinkInvalid")))?;
        let resolved = self.resolve(&link)?;
        let base = |path: String| GithubAddress {
            owner: link.owner.clone(),
            repo: link.repo.clone(),
            commit: resolved.sha.clone(),
            path,
        };
        let files = self.tree(&link.owner, &link.repo, &resolved.sha)?.files;
        let mut folders: Vec<String> = files_in(&files, &resolved.path)
            .into_iter()
            .filter(|file| file.path == "SKILL.md" || file.path.ends_with("/SKILL.md"))
            .map(|file| {
                let folder = &file.path[..file.path.len() - "SKILL.md".len()];
                folder.strip_suffix('/').unwrap_or(folder).to_owned()
            })
            .collect();
        folders.sort_by(|a, b| a.split('/').count().cmp(&b.split('/').count()).then_with(|| locale_compare(a, b)));
        let mut tops: Vec<String> = Vec::new();
        for folder in folders {
            if !tops.iter().any(|top| top.is_empty() || folder.starts_with(&format!("{top}/"))) {
                tops.push(folder);
            }
        }
        let addresses: Vec<GithubAddress> = tops
            .into_iter()
            .map(|folder| [resolved.path.as_str(), folder.as_str()].into_iter().filter(|part| !part.is_empty()).collect::<Vec<_>>().join("/"))
            .filter(|path| is_skill_path(path))
            .take(SKILLS_PER_LINK)
            .map(base)
            .collect();
        let found: Vec<Value> = each(&addresses, |address| self.read_skill(address, &files))?.into_iter().flatten().collect();
        if found.is_empty() {
            let folder = [format!("{}/{}", link.owner, link.repo), resolved.path.clone()]
                .into_iter()
                .filter(|part| !part.is_empty())
                .collect::<Vec<_>>()
                .join("/");
            return Err(failure(source_text("error.skill.githubNoSkills", &[("folder", &folder)])));
        }
        let problems: Vec<Option<String>> = found
            .iter()
            .map(|skill| package_problem(&package_files(&files, skill["path"].as_str().unwrap_or_default())))
            .collect();
        if problems.iter().all(Option::is_some)
            && let Some(Some(problem)) = problems.into_iter().next()
        {
            return Err(failure(problem));
        }
        let mut skills = found;
        skills.sort_by(|a, b| locale_compare(a["name"].as_str().unwrap_or_default(), b["name"].as_str().unwrap_or_default()));
        Ok(json!({
            "owner": link.owner,
            "repo": link.repo,
            "commit": resolved.sha,
            "committedAt": resolved.committed_at,
            "path": resolved.path,
            "skills": skills,
        }))
    }

    /// `download(address)`: the skill of the address as a package (kept for the next call).
    pub fn download(&self, address: &GithubAddress) -> Outcome<Download> {
        let id = skill_id(address);
        if let Some((_, kept)) = self.downloads.lock().unwrap_or_else(PoisonError::into_inner).iter().find(|(key, _)| *key == id)
        {
            return Ok(kept.clone());
        }
        let tree = self.tree(&address.owner, &address.repo, &address.commit)?;
        if tree.truncated {
            let repository = format!("{}/{}", address.owner, address.repo);
            return Err(failure(source_text("error.skill.githubTooLarge", &[("repository", &repository)])));
        }
        let Some(skill) = self.read_skill(address, &tree.files)? else {
            let folder = [format!("{}/{}", address.owner, address.repo), address.path.clone()]
                .into_iter()
                .filter(|part| !part.is_empty())
                .collect::<Vec<_>>()
                .join("/");
            return Err(failure(source_text("error.skill.githubNoSkills", &[("folder", &folder)])));
        };
        let own = package_files(&tree.files, &address.path);
        if let Some(problem) = package_problem(&own) {
            return Err(failure(problem));
        }
        let contents = each(&own, |file| {
            let path = if address.path.is_empty() { file.path.clone() } else { format!("{}/{}", address.path, file.path) };
            self.raw(address, &path).map(|bytes| (file.path.clone(), bytes))
        })?;
        let executable: BTreeSet<String> = own.iter().filter(|file| file.executable).map(|file| file.path.clone()).collect();
        let files: BTreeMap<String, Vec<u8>> = contents.into_iter().collect();
        let bundle =
            codebot_services::skill_source::zip_files(&files, &executable).map_err(|error| ChannelError::plain(error.message))?;
        let mut paths: Vec<String> = own.iter().map(|file| file.path.clone()).collect();
        sort_js(&mut paths);
        // `githubSkillDetail({ ...address, committedAt: epoch, skills: [skill] }, { ...skill, files })` with the
        // bundle's hash.
        let detail = json!({
            "id": skill["id"],
            "slug": skill["slug"],
            "name": skill["name"],
            "description": skill["description"],
            "category": "other",
            "creatorName": address.owner,
            "creatorAvatarUrl": null,
            "version": 1,
            "installs": 0,
            "featured": false,
            "verified": false,
            "iconUrl": null,
            "updatedAt": EPOCH,
            "versionId": address.commit,
            "bundleSha256": hex(&Sha256::digest(&bundle)),
            "files": paths,
            "instructions": skill["instructions"],
        });
        let download = Download { detail, bundle };
        let mut downloads = self.downloads.lock().unwrap_or_else(PoisonError::into_inner);
        match downloads.iter_mut().find(|(key, _)| *key == id) {
            Some(entry) => entry.1 = download.clone(),
            None => downloads.push((id, download.clone())),
        }
        if downloads.len() > DOWNLOADS_KEPT {
            downloads.remove(0);
        }
        Ok(download)
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links_follow_parse_github_link() {
        let link = parse_link(" github.com/Owner/repo.git ").unwrap();
        assert_eq!((link.owner.as_str(), link.repo.as_str(), link.kind), ("Owner", "repo", LinkKind::Repository));
        let link = parse_link("HTTPS://www.github.com/o/r/tree/main/skills/a%20b").unwrap();
        assert_eq!(link.rest, ["main", "skills", "a b"]);
        assert_eq!(parse_link("https://github.com/o/r/tree").map(|link| link.kind), None);
        assert_eq!(parse_link("https://github.com/o/r/issues/1"), None);
        assert_eq!(parse_link("https://gitlab.com/o/r"), None);
        assert_eq!(parse_link("https://github.com/o/r/tree/%E0%A4%A"), None);
        assert_eq!(parse_link("https://github.com/-o/r"), None);
    }

    #[test]
    fn package_problems_come_in_order() {
        let entry = |path: &str, size: f64, link: bool| TreeEntry { path: path.to_owned(), size, link, executable: false };
        assert_eq!(package_problem(&[entry("a", 1.0, true)]), Some(text("error.skill.symlinks")));
        assert_eq!(package_problem(&[entry("a", 11.0 * 1024.0 * 1024.0, false)]), Some(text("error.skill.expandedTooLarge")));
        assert_eq!(package_problem(&[entry("a", 1.0, false)]), None);
        let files = vec![entry("x/SKILL.md", 1.0, false), entry("x/../a", 1.0, false), entry("y/b", 1.0, false)];
        assert_eq!(files_in(&files, "x").len(), 2);
        assert_eq!(package_files(&files, "x").len(), 1);
    }

    #[test]
    fn instructions_start_after_the_frontmatter() {
        let text = "---  \nname: A\n---\n\nBody";
        assert_eq!(js_trim(&text[frontmatter_length(text)..]), "Body");
        assert_eq!(frontmatter_length("Body"), 0);
        assert_eq!(decode_utf8(b"\xEF\xBB\xBFok"), "ok");
    }
}
