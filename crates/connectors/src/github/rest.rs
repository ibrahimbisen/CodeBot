//! The GitHub REST client of the workflows (`src/main/github-rest.ts`): the changes of a GitHub output, the labels and
//! people of a repository, and the newest events for "run on the last event". A change is made only with the GitHub
//! App's token of its repository, so it shows as the app and not as the signed-in user.
use super::encode_component;
use super::http::{HttpRequest, SharedHttp, mcp_client};
use crate::effects::Pending;
use crate::redact::redact_text;
use base64::Engine as _;
use serde_json::{Map, Value, json};
use std::sync::Arc;
use std::time::Duration;
use tokio_util::sync::CancellationToken;

pub const API: &str = "https://api.github.com";
const PAGE_SIZE: usize = 100;
/// `WORKFLOW_GITHUB_OPTION_LIMIT`.
const OPTION_LIMIT: usize = 200;
const RECENT_LIMIT: usize = 30;
const RECENT_DETAIL_LIMIT: usize = 10;
const DETAIL_LIMIT: usize = 300;
const FILES_BRANCH: &str = "codebot-attachments";
const FILE_BYTES_LIMIT: u64 = 25 * 1024 * 1024;
const FILES_BYTES_LIMIT: u64 = 50 * 1024 * 1024;
const FILE_TRANSFER_TIMEOUT: Duration = Duration::from_secs(2 * 60);
/// `GITHUB_BODY_LIMIT` (UTF-16 units, as GitHub counts).
const BODY_LIMIT: usize = 65_536;
const FILES_SECTION_LIMIT: usize = BODY_LIMIT / 2;
const FILE_NAME_LIMIT: usize = 100;
const FILES_COMMIT_MESSAGE: &str = "Add files for an CodeBot workflow output [skip ci]";
const CDN_HOSTS: [&str; 2] = ["cdn.discordapp.com", "media.discordapp.net"];

/// Why a call failed (`WorkflowGitHubApiFailure.code`); `detail` is GitHub's own message of an `invalid` answer.
#[derive(Debug, Clone, PartialEq)]
pub struct RestFailure {
    pub code: &'static str,
    pub detail: String,
}

fn failure(code: &'static str) -> RestFailure {
    RestFailure { code, detail: String::new() }
}

/// `(user token, app token of the repository)`; `None`: GitHub is not connected.
pub type RepositoryTokens = Arc<dyn Fn(String) -> Pending<Option<(String, Option<String>)>> + Send + Sync>;
/// Reads a file of at most `max` bytes; `None`: it is not read.
pub type Download = Arc<dyn Fn(String, u64) -> Pending<Option<Vec<u8>>> + Send + Sync>;

pub struct GitHubRest {
    api: String,
    http: SharedHttp,
    tokens: RepositoryTokens,
    download: Download,
}

/// `owner/name` in GitHub's characters only, so that a repository can not name another path of the API.
fn repo_path(repository: &str) -> Result<String, RestFailure> {
    let part = |part: &str| {
        !part.is_empty()
            && part != "."
            && part != ".."
            && part.bytes().all(|byte| byte.is_ascii_alphanumeric() || b"-_.".contains(&byte))
    };
    match repository.split_once('/') {
        Some((owner, name)) if part(owner) && part(name) => Ok(format!("/repos/{owner}/{name}")),
        _ => Err(failure("noAccess")),
    }
}

fn http_failure(status: u16, body: &Value) -> RestFailure {
    let raw = body["message"].as_str();
    let message = raw.map_or_else(|| format!("HTTP {status}"), |message| redact_text(message).chars().take(DETAIL_LIMIT).collect());
    let lower = message.to_lowercase();
    // The answer's headers are not kept; GitHub says "rate limit" in the message of a limited request.
    let limited = status == 429 || (status == 403 && lower.contains("rate limit"));
    let code = match status {
        401 => "notConnected",
        403 if !limited => {
            if lower.split(|c: char| !c.is_ascii_alphabetic()).any(|word| word == "locked") { "locked" } else { "noWrite" }
        }
        404 | 410 => "noAccess",
        500.. => "unreachable",
        _ => "invalid",
    };
    RestFailure { code, detail: message }
}

fn units(text: &str) -> usize {
    text.encode_utf16().count()
}

fn take_units(text: &str, limit: usize) -> &str {
    let mut used = 0;
    for (index, character) in text.char_indices() {
        used += character.len_utf16();
        if used > limit {
            return &text[..index];
        }
    }
    text
}

#[derive(Clone)]
struct FileLink {
    name: String,
    url: String,
    image: bool,
}

fn own_link(file: &Value) -> Option<FileLink> {
    let url = url::Url::parse(file["url"].as_str()?).ok().filter(|url| url.scheme() == "https")?;
    Some(FileLink {
        name: file["name"].as_str().unwrap_or_default().to_owned(),
        url: url.to_string(),
        image: file["contentType"].as_str().unwrap_or_default().starts_with("image/"),
    })
}

fn files_markdown(links: &[FileLink]) -> String {
    links
        .iter()
        .map(|link| {
            let mut name = String::new();
            for character in link.name.chars() {
                match character {
                    '\\' | '[' | ']' => {
                        name.push('\\');
                        name.push(character);
                    }
                    '\r' | '\n' => name.push(' '),
                    _ => name.push(character),
                }
            }
            format!("{}[{name}](<{}>)", if link.image { "!" } else { "" }, link.url)
        })
        .collect::<Vec<_>>()
        .join("\n\n")
}

fn with_files(body: &str, links: &[FileLink]) -> String {
    let mut kept = links.len();
    while kept > 0 && units(&files_markdown(&links[..kept])) > FILES_SECTION_LIMIT {
        kept -= 1;
    }
    let section = files_markdown(&links[..kept]);
    if section.is_empty() {
        return body.to_owned();
    }
    let room = BODY_LIMIT.saturating_sub(units(&section) + 2);
    let joined = [take_units(body, room).trim_end(), &section].into_iter().filter(|part| !part.is_empty()).collect::<Vec<_>>().join("\n\n");
    take_units(&joined, BODY_LIMIT).to_owned()
}

fn branch_file_name(name: &str, index: usize) -> String {
    let mut safe = String::new();
    let mut replaced = false;
    for character in name.chars() {
        if character.is_ascii_alphanumeric() || "._-".contains(character) {
            safe.push(character);
            replaced = false;
        } else if !replaced {
            safe.push('-');
            replaced = true;
        }
    }
    let safe = safe.trim_start_matches(['.', '-']);
    let safe = &safe[safe.len().saturating_sub(FILE_NAME_LIMIT)..];
    format!("{}-{}", index + 1, if safe.is_empty() { "file" } else { safe })
}

fn records(value: &Value) -> Vec<Value> {
    value.as_array().into_iter().flatten().filter(|item| item.is_object()).cloned().collect()
}

fn sha(value: &Value) -> Result<String, RestFailure> {
    value["sha"].as_str().filter(|sha| !sha.is_empty()).map(str::to_owned).ok_or_else(|| failure("unreachable"))
}

/// The download of a file a Discord trigger brought: only from Discord's file servers, also after a redirect.
pub fn discord_download() -> Download {
    Arc::new(|url: String, max: u64| {
        Box::pin(async move {
            let mut current = url::Url::parse(&url).ok()?;
            for _ in 0..4 {
                if current.scheme() != "https" || !current.host_str().is_some_and(|host| CDN_HOSTS.contains(&host)) {
                    return None;
                }
                // The MCP client stops at a redirect to another origin, which the host check then refuses.
                let mut answer = mcp_client().get(current.clone()).timeout(FILE_TRANSFER_TIMEOUT).send().await.ok()?;
                if answer.status().is_redirection() {
                    current = current.join(answer.headers().get("location")?.to_str().ok()?).ok()?;
                    continue;
                }
                if !answer.status().is_success() || answer.content_length().is_some_and(|size| size > max) {
                    return None;
                }
                let mut bytes = Vec::new();
                while let Some(chunk) = answer.chunk().await.ok()? {
                    if (bytes.len() + chunk.len()) as u64 > max {
                        return None;
                    }
                    bytes.extend_from_slice(&chunk);
                }
                return Some(bytes);
            }
            None
        })
    })
}

impl GitHubRest {
    pub fn new(api: impl Into<String>, http: SharedHttp, tokens: RepositoryTokens, download: Download) -> Self {
        Self { api: api.into(), http, tokens, download }
    }

    async fn tokens(&self, repository: &str) -> Result<(String, Option<String>), RestFailure> {
        (self.tokens)(repository.to_owned()).await.ok_or_else(|| failure("notConnected"))
    }

    async fn call(&self, token: &str, method: &'static str, path: &str, body: Option<Value>, allowed: &[u16], timeout: Option<Duration>) -> Result<Value, RestFailure> {
        let mut request = super::api_headers(HttpRequest::new(method, format!("{}{path}", self.api)), token);
        if let Some(body) = body {
            request = request.header("Content-Type", "application/json").body(body.to_string());
        }
        if let Some(timeout) = timeout {
            request = request.timeout(timeout);
        }
        let response = self.http.send(request, CancellationToken::new()).await.map_err(|_| failure("unreachable"))?;
        let json = response.json().unwrap_or(Value::Null);
        if response.ok() || allowed.contains(&response.status) {
            return Ok(json);
        }
        Err(http_failure(response.status, &json))
    }

    async fn get(&self, token: &str, path: &str) -> Result<Value, RestFailure> {
        self.call(token, "GET", path, None, &[], None).await
    }

    async fn post(&self, token: &str, path: &str, body: Value) -> Result<Value, RestFailure> {
        self.call(token, "POST", path, Some(body), &[], None).await
    }

    async fn copy_files(&self, token: &str, repository: &str, folder: &str, files: &[Value]) -> Result<Vec<FileLink>, RestFailure> {
        let repo = repo_path(repository)?;
        let own: Vec<Option<FileLink>> = files.iter().map(own_link).collect();
        let kept = || own.iter().flatten().cloned().collect::<Vec<_>>();
        let mut copied: Vec<Option<String>> = vec![None; files.len()];
        let mut entries = Vec::new();
        let mut total = 0u64;
        for (index, file) in files.iter().enumerate() {
            let room = FILE_BYTES_LIMIT.min(FILES_BYTES_LIMIT - total);
            if file["size"].as_f64().unwrap_or(0.0) > room as f64 || own[index].is_none() {
                continue;
            }
            let url = file["url"].as_str().unwrap_or_default().to_owned();
            let Some(bytes) = (self.download)(url, room).await else { continue };
            if bytes.is_empty() || bytes.len() as u64 > room {
                continue;
            }
            let content = base64::engine::general_purpose::STANDARD.encode(&bytes);
            let blob = json!({ "content": content, "encoding": "base64" });
            let answer = self.call(token, "POST", &format!("{repo}/git/blobs"), Some(blob), &[], Some(FILE_TRANSFER_TIMEOUT)).await;
            let Ok(blob) = answer.and_then(|answer| sha(&answer)) else { continue };
            total += bytes.len() as u64;
            let path = format!("{folder}/{}", branch_file_name(file["name"].as_str().unwrap_or_default(), index));
            entries.push(json!({ "path": path, "mode": "100644", "type": "blob", "sha": blob }));
            copied[index] = Some(path);
        }
        if entries.is_empty() {
            return Ok(kept());
        }
        let mut commit = None;
        for _ in 0..2 {
            let head = self.call(token, "GET", &format!("{repo}/git/ref/heads/{FILES_BRANCH}"), None, &[404], None).await?;
            let parent = head["object"]["sha"].as_str().filter(|sha| !sha.is_empty()).map(str::to_owned);
            let base = match &parent {
                Some(parent) => Some(sha(&self.get(token, &format!("{repo}/git/commits/{parent}")).await?["tree"])?),
                None => None,
            };
            let mut tree = json!({ "tree": entries });
            if let Some(base) = base {
                tree["base_tree"] = json!(base);
            }
            let tree = sha(&self.post(token, &format!("{repo}/git/trees"), tree).await?)?;
            let parents: Vec<&String> = parent.iter().collect();
            let made = sha(&self.post(token, &format!("{repo}/git/commits"), json!({ "message": FILES_COMMIT_MESSAGE, "tree": tree, "parents": parents })).await?)?;
            let moved = match &parent {
                Some(_) => {
                    let path = format!("{repo}/git/refs/heads/{FILES_BRANCH}");
                    self.call(token, "PATCH", &path, Some(json!({ "sha": made, "force": false })), &[422], None).await?
                }
                None => {
                    let body = json!({ "ref": format!("refs/heads/{FILES_BRANCH}"), "sha": made });
                    self.call(token, "POST", &format!("{repo}/git/refs"), Some(body), &[422], None).await?
                }
            };
            if moved["object"]["sha"].as_str().is_some_and(|sha| !sha.is_empty()) {
                commit = Some(made);
                break;
            }
        }
        let Some(commit) = commit else { return Ok(kept()) };
        Ok(own
            .iter()
            .zip(&copied)
            .filter_map(|(link, path)| {
                let mut link = link.clone()?;
                if let Some(path) = path {
                    let encoded = path.split('/').map(encode_component).collect::<Vec<_>>().join("/");
                    link.url = format!("https://github.com/{repository}/blob/{commit}/{encoded}?raw=true");
                }
                Some(link)
            })
            .collect())
    }

    /// `attachFiles(change)`: the change with the links of its files in the body. Never fails: a file that can not be
    /// copied into the repository keeps its own address.
    pub async fn attach_files(&self, mut change: Value) -> Value {
        if change["files"].is_null() {
            return change;
        }
        let files = records(&change["files"]["files"]);
        let folder = change["files"]["folder"].as_str().unwrap_or_default().to_owned();
        let repository = change["repository"].as_str().unwrap_or_default().to_owned();
        let links = if files.is_empty() {
            Vec::new()
        } else {
            let copied = match self.tokens(&repository).await {
                Ok((_, Some(bot))) => self.copy_files(&bot, &repository, &folder, &files).await.ok(),
                _ => None,
            };
            copied.unwrap_or_else(|| files.iter().filter_map(own_link).collect())
        };
        let body = with_files(change["body"].as_str().unwrap_or_default(), &links);
        change["body"] = json!(body);
        change["files"] = Value::Null;
        change
    }

    /// `change(change)`: `WorkflowGitHubChangeResult`.
    pub async fn change(&self, change: &Value) -> Result<Value, RestFailure> {
        let repository = change["repository"].as_str().unwrap_or_default();
        let repo = repo_path(repository)?;
        let (_, bot) = self.tokens(repository).await?;
        let Some(token) = bot else { return Err(failure("noWrite")) };
        let token = token.as_str();
        let number = change["number"].as_u64().unwrap_or(0);
        let item = format!("{repo}/issues/{number}");
        let item_url = format!("https://github.com/{repository}/issues/{number}");
        let done = || json!({ "created": null, "url": item_url });
        let url_of = |answer: &Value| answer["html_url"].as_str().map(str::to_owned);
        let body = change["body"].as_str().unwrap_or_default();
        let list = |key: &str| change[key].as_array().cloned().unwrap_or_default();
        let action = change["action"].as_str().unwrap_or_default();
        Ok(match action {
            "comment" => {
                let answer = self.post(token, &format!("{item}/comments"), json!({ "body": body })).await?;
                let id = answer["id"].as_u64().ok_or_else(|| failure("unreachable"))?;
                json!({ "created": { "kind": "comment", "id": id }, "url": url_of(&answer).unwrap_or(item_url.clone()) })
            }
            "label.add" => {
                self.post(token, &format!("{item}/labels"), json!({ "labels": list("labels") })).await?;
                done()
            }
            "label.remove" => {
                for label in list("labels").iter().filter_map(Value::as_str) {
                    let path = format!("{item}/labels/{}", encode_component(label));
                    self.call(token, "DELETE", &path, None, &[404], None).await?;
                }
                done()
            }
            "assign" => {
                self.post(token, &format!("{item}/assignees"), json!({ "assignees": list("people") })).await?;
                done()
            }
            "review.request" => {
                self.post(token, &format!("{repo}/pulls/{number}/requested_reviewers"), json!({ "reviewers": list("people") })).await?;
                done()
            }
            "review.approve" | "review.changes" => {
                let mut review = json!({ "event": if action == "review.approve" { "APPROVE" } else { "REQUEST_CHANGES" } });
                if !body.is_empty() {
                    review["body"] = json!(body);
                }
                let answer = self.post(token, &format!("{repo}/pulls/{number}/reviews"), review).await?;
                let id = answer["id"].as_u64().ok_or_else(|| failure("unreachable"))?;
                json!({ "created": { "kind": "review", "id": id }, "url": url_of(&answer).unwrap_or(item_url.clone()) })
            }
            "close" => {
                let reason = if change["reason"] == "notPlanned" { "not_planned" } else { "completed" };
                self.call(token, "PATCH", &item, Some(json!({ "state": "closed", "state_reason": reason })), &[], None).await?;
                done()
            }
            "reopen" => {
                self.call(token, "PATCH", &item, Some(json!({ "state": "open" })), &[], None).await?;
                done()
            }
            "issue.create" => {
                let mut issue = json!({ "title": change["title"], "body": body });
                if !list("labels").is_empty() {
                    issue["labels"] = json!(list("labels"));
                }
                let answer = self.post(token, &format!("{repo}/issues"), issue).await?;
                let created = answer["number"].as_u64().ok_or_else(|| failure("unreachable"))?;
                json!({ "created": { "kind": "issue", "number": created }, "url": url_of(&answer) })
            }
            _ => return Err(RestFailure { code: "invalid", detail: "Unknown action".into() }),
        })
    }

    async fn pages(&self, token: &str, path: &str) -> Result<Vec<Value>, RestFailure> {
        let mut all = Vec::new();
        let mut page = 1;
        while all.len() < OPTION_LIMIT {
            let answer = self.get(token, &format!("{path}?per_page={PAGE_SIZE}&page={page}")).await?;
            let Some(list) = answer.as_array() else { return Err(failure("unreachable")) };
            all.extend(list.iter().cloned());
            if list.len() < PAGE_SIZE {
                break;
            }
            page += 1;
        }
        all.truncate(OPTION_LIMIT);
        Ok(all)
    }

    /// `options(repository)`: `WorkflowGitHubRepositoryOptions`.
    pub async fn options(&self, repository: &str) -> Result<Value, RestFailure> {
        let repo = repo_path(repository)?;
        let (user, bot) = self.tokens(repository).await?;
        let token = bot.unwrap_or(user);
        let labels: Vec<Value> = self
            .pages(&token, &format!("{repo}/labels"))
            .await?
            .iter()
            .filter_map(|label| Some(json!({ "name": label["name"].as_str().filter(|name| !name.is_empty())?, "color": label["color"].as_str()? })))
            .collect();
        let people: Vec<Value> = self
            .pages(&token, &format!("{repo}/assignees"))
            .await?
            .iter()
            .filter_map(|person| person["login"].as_str().filter(|login| !login.is_empty()).map(|login| json!(login)))
            .collect();
        Ok(json!({ "labels": labels, "people": people }))
    }

    /// `recentEvents(repository, event)`: `[{ event, body }]`, the newest first, shaped as webhook bodies.
    pub async fn recent_events(&self, repository: &str, event: &str) -> Result<Vec<Value>, RestFailure> {
        let repo = repo_path(repository)?;
        let (user, bot) = self.tokens(repository).await?;
        let token = bot.unwrap_or(user);
        let token = token.as_str();
        let list = async |path: &str, query: &str| -> Result<Vec<Value>, RestFailure> {
            Ok(records(&self.get(token, &format!("{repo}/{path}?per_page={RECENT_LIMIT}&{query}")).await?))
        };
        let shape = |name: &str, action: &str, subject: &Value, extra: &[(&str, &Value)]| {
            let pull_request = name == "pull_request" || name == "pull_request_review";
            let mut body = Map::new();
            body.insert("action".into(), json!(action));
            body.insert("repository".into(), json!({ "full_name": repository }));
            body.insert("sender".into(), subject["user"].clone());
            body.insert(if pull_request { "pull_request" } else { "issue" }.into(), subject.clone());
            for (key, value) in extra {
                body.insert((*key).into(), (*value).clone());
            }
            json!({ "event": name, "body": body })
        };
        let is_issue = |item: &Value| !item["pull_request"].is_object();
        let kind_of = |item: &Value| if is_issue(item) { "issues" } else { "pull_request" };
        Ok(match event {
            "issue.opened" => list("issues", "state=all&sort=created&direction=desc")
                .await?
                .iter()
                .filter(|item| is_issue(item))
                .map(|issue| shape("issues", "opened", issue, &[]))
                .collect(),
            "issue.closed" => list("issues", "state=closed&sort=updated&direction=desc")
                .await?
                .iter()
                .filter(|item| is_issue(item))
                .map(|issue| shape("issues", "closed", issue, &[]))
                .collect(),
            "issue.labeled" => list("issues", "state=all&sort=updated&direction=desc")
                .await?
                .iter()
                .filter(|item| is_issue(item))
                .flat_map(|issue| records(&issue["labels"]).iter().map(|label| shape("issues", "labeled", issue, &[("label", label)])).collect::<Vec<_>>())
                .collect(),
            "assigned" => list("issues", "state=all&sort=updated&direction=desc&assignee=*")
                .await?
                .iter()
                .flat_map(|item| records(&item["assignees"]).iter().map(|assignee| shape(kind_of(item), "assigned", item, &[("assignee", assignee)])).collect::<Vec<_>>())
                .collect(),
            "pr.opened" => list("pulls", "state=all&sort=created&direction=desc")
                .await?
                .iter()
                .map(|pull| shape("pull_request", "opened", pull, &[]))
                .collect(),
            "pr.updated" => list("pulls", "state=open&sort=updated&direction=desc")
                .await?
                .iter()
                .map(|pull| shape("pull_request", "synchronize", pull, &[]))
                .collect(),
            "pr.reviewRequested" => list("pulls", "state=open&sort=updated&direction=desc")
                .await?
                .iter()
                .flat_map(|pull| {
                    records(&pull["requested_reviewers"])
                        .iter()
                        .map(|reviewer| shape("pull_request", "review_requested", pull, &[("requested_reviewer", reviewer)]))
                        .collect::<Vec<_>>()
                })
                .collect(),
            "pr.merged" => list("pulls", "state=closed&sort=updated&direction=desc")
                .await?
                .into_iter()
                .filter(|pull| pull["merged_at"].is_string())
                .map(|mut pull| {
                    pull["merged"] = json!(true);
                    shape("pull_request", "closed", &pull, &[])
                })
                .collect(),
            "pr.reviewSubmitted" => {
                let mut found = Vec::new();
                for pull in list("pulls", "state=all&sort=updated&direction=desc").await?.iter().take(RECENT_DETAIL_LIMIT) {
                    let number = pull["number"].as_u64().unwrap_or(0);
                    let reviews = records(&self.get(token, &format!("{repo}/pulls/{number}/reviews")).await?);
                    if let Some(review) = reviews.last() {
                        let mut event = shape("pull_request_review", "submitted", pull, &[("review", review)]);
                        event["body"]["sender"] = review["user"].clone();
                        found.push(event);
                    }
                }
                found
            }
            "pr.checksFailed" => {
                let mut found = Vec::new();
                for pull in list("pulls", "state=open&sort=updated&direction=desc").await?.iter().take(RECENT_DETAIL_LIMIT) {
                    let Some(head) = pull["head"]["sha"].as_str().filter(|sha| sha.bytes().all(|byte| byte.is_ascii_alphanumeric())) else {
                        continue;
                    };
                    let answer = self.get(token, &format!("{repo}/commits/{head}/check-suites")).await?;
                    let suites = records(&answer["check_suites"]);
                    let Some(mut suite) = suites.into_iter().find(|suite| suite["conclusion"] == "failure" || suite["conclusion"] == "timed_out") else {
                        continue;
                    };
                    suite["head_branch"] = pull["head"]["ref"].clone();
                    suite["pull_requests"] = json!([{ "number": pull["number"], "base": pull["base"] }]);
                    found.push(json!({ "event": "check_suite", "body": {
                        "action": "completed", "repository": { "full_name": repository },
                        "sender": pull["user"], "check_suite": suite,
                    } }));
                }
                found
            }
            "comment" | "mention" => {
                let comments = records(&self.get(token, &format!("{repo}/issues/comments?per_page={RECENT_LIMIT}&sort=created&direction=desc")).await?);
                let prefix = format!("{}{repo}/issues/", self.api);
                let mut issues: std::collections::HashMap<String, Value> = Default::default();
                let mut found = Vec::new();
                for comment in comments.iter().take(RECENT_DETAIL_LIMIT) {
                    // Only an issue address of this repository is asked for, with the token.
                    let Some(url) = comment["issue_url"].as_str() else { continue };
                    let Some(number) = url.strip_prefix(&prefix).and_then(|number| number.parse::<u64>().ok()) else { continue };
                    if !issues.contains_key(url) {
                        let answer = self.get(token, &format!("{repo}/issues/{number}")).await?;
                        issues.insert(url.to_owned(), answer);
                    }
                    let issue = &issues[url];
                    if !issue.is_object() {
                        continue;
                    }
                    found.push(json!({ "event": "issue_comment", "body": {
                        "action": "created", "repository": { "full_name": repository },
                        "sender": comment["user"], "issue": issue, "comment": comment,
                    } }));
                }
                if event == "mention" {
                    found.extend(
                        list("issues", "state=all&sort=created&direction=desc").await?.iter().map(|item| shape(kind_of(item), "opened", item, &[])),
                    );
                    let created = |event: &Value| {
                        let body = &event["body"];
                        let subject = [&body["comment"], &body["issue"], &body["pull_request"]].into_iter().find(|subject| !subject.is_null());
                        subject.and_then(|subject| subject["created_at"].as_str()).unwrap_or_default().to_owned()
                    };
                    found.sort_by_key(|event| std::cmp::Reverse(created(event)));
                }
                found
            }
            _ => Vec::new(),
        })
    }
}
