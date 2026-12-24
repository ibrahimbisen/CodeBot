use super::generation::{self, GenerationFailure, GENERATION_TIMEOUT};
use super::service::with_background_effort;
use crate::contracts::is_identifier;
use crate::error::{AgentError, AgentResult};
use crate::host::AgentHost;
use crate::skill_suggestion::background_model;
use serde_json::{Map, Value, json};
use std::sync::Arc;

const INVALID: &str = "Provide a valid git text request.";
const DIFF_LIMIT: usize = 32_000;
const BRANCH_LIMIT: usize = 200;
const MESSAGE_LIMIT: usize = 5_000;
const TITLE_LIMIT: usize = 200;
const BODY_LIMIT: usize = 10_000;

#[derive(Debug, Clone, PartialEq)]
pub struct GitTextInput {
    pub agent_id: String,
    pub diff: String,
    pub current_branch: Option<String>,
    pub branch: bool,
    pub pull_request: bool,
}

fn bounded(value: Option<&Value>, max: usize) -> bool {
    value.and_then(Value::as_str).is_some_and(|text| text.encode_utf16().count() <= max)
}

pub fn parse(value: &Value) -> AgentResult<GitTextInput> {
    let invalid = || AgentError::new(INVALID);
    let input = value.as_object().ok_or_else(invalid)?;
    let current = input.get("currentBranch");
    if !is_identifier(input.get("agentId"))
        || !bounded(input.get("diff"), DIFF_LIMIT)
        || !(current.is_none() || current == Some(&Value::Null) || bounded(current, BRANCH_LIMIT))
        || !input.get("branch").is_some_and(Value::is_boolean)
        || !input.get("pullRequest").is_some_and(Value::is_boolean)
    {
        return Err(invalid());
    }
    Ok(GitTextInput {
        agent_id: input["agentId"].as_str().unwrap_or_default().to_owned(),
        diff: input["diff"].as_str().unwrap_or_default().to_owned(),
        current_branch: current.and_then(Value::as_str).map(str::to_owned),
        branch: input["branch"].as_bool().unwrap_or(false),
        pull_request: input["pullRequest"].as_bool().unwrap_or(false),
    })
}

pub fn prompt(input: &GitTextInput) -> String {
    let mut fields = vec![
        "\"message\": a git commit message. First line: an imperative summary of at most 72 characters. Then, if useful, one empty line and a short body that says why.".to_owned(),
    ];
    if input.branch {
        fields.push("\"branch\": a short new git branch name in kebab-case, with a type prefix such as feat/, fix/ or chore/. Only a-z, 0-9, - and /.".to_owned());
    }
    if input.pull_request {
        fields.push("\"title\": a pull request title of at most 72 characters.".to_owned());
        fields.push("\"body\": a pull request description in Markdown: a short summary and a list of the main changes.".to_owned());
    }
    let branch = input.current_branch.as_deref().unwrap_or("(detached)");
    format!(
        "You write git texts for the changes below. Describe only what the diff shows. Do not invent facts.\n\
         Answer with one JSON object and nothing else. Its fields:\n- {}\n\nCurrent branch: {branch}\n\nChanges (git status, then the diff):\n{}\n",
        fields.join("\n- "),
        input.diff
    )
}

fn field(map: &Map<String, Value>, key: &str, max: usize) -> Option<String> {
    let text = map.get(key)?.as_str()?.trim();
    if text.is_empty() {
        return None;
    }
    Some(text.chars().take(max).collect())
}

fn branch_name(text: &str) -> Option<String> {
    let mut name = String::new();
    for c in text.trim().to_lowercase().chars() {
        match c {
            'a'..='z' | '0'..='9' | '/' => name.push(c),
            _ if !name.ends_with('-') && !name.is_empty() => name.push('-'),
            _ => {}
        }
    }
    let name: String = name.trim_matches(|c| c == '-' || c == '/').chars().take(60).collect();
    let name = name.trim_matches(|c| c == '-' || c == '/').to_owned();
    (!name.is_empty()).then_some(name)
}

pub fn decode(answer: &str, input: &GitTextInput) -> AgentResult<Value> {
    let failed = || AgentError::text("error.agent.gitTextFailed");
    let map = codebot_runtime::memory::review::extract_json_object(answer).map_err(|_| failed())?;
    let message = field(&map, "message", MESSAGE_LIMIT).ok_or_else(failed)?;
    let branch = if input.branch { field(&map, "branch", BRANCH_LIMIT).and_then(|b| branch_name(&b)) } else { None };
    let (title, body) = if input.pull_request {
        (field(&map, "title", TITLE_LIMIT), field(&map, "body", BODY_LIMIT))
    } else {
        (None, None)
    };
    Ok(json!({ "message": message, "branch": branch, "title": title, "body": body }))
}

pub async fn draft(host: &Arc<AgentHost>, input: &GitTextInput) -> AgentResult<Value> {
    let agent = Value::Object(host.store()?.get(&input.agent_id).ok_or_else(|| AgentError::text("error.agent.gone"))?);
    if host.is_stopping() {
        return Err(AgentError::text("error.backend.shuttingDown"));
    }
    if host.providers().profile_clients().busy() {
        return Err(AgentError::text("error.agent.gitTextBusy"));
    }
    let providers = host.providers();
    let provider = agent.get("provider").and_then(Value::as_str).unwrap_or_default().to_owned();
    providers.ensure_provider(&provider).await.map_err(|error| AgentError::new(error.message()))?;
    let models = crate::status::list_models(host);
    let model = background_model(&agent, &models).ok_or_else(|| AgentError::text("error.provider.noModel"))?;
    let account = agent.get("providerAccountId").and_then(Value::as_str);
    let client = providers.create_profile_client(&provider, account).map_err(|error| AgentError::new(error.message()))?;
    let run = providers.profile_clients().begin(&provider);
    let answer = generation::generate_text_without_tools(&client, &with_background_effort(&model), &prompt(input), &|| run.cancelled(), GENERATION_TIMEOUT)
        .await
        .map_err(|error| match error {
            GenerationFailure::UsageLimit { .. } => AgentError::text("error.provider.usageLimitReached"),
            GenerationFailure::Failed(_) | GenerationFailure::Refused { .. } => AgentError::text("error.agent.gitTextFailed"),
        })?;
    decode(&answer, input)
}
