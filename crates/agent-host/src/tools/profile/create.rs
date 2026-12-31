//! `codebot.create_agent` (`#createAgent` of `codebot-tool-router.ts`, `creationModelRequest` of
//! `model-change-approval.ts`): an agent makes a new agent after the user accepts the card. The new agent gets the
//! sidebar section, the model and the limits of the agent that makes it.
use super::super::env::{Res, ToolEnv};
use super::super::host_env::HostEnv;
use super::super::request::ToolRequest;
use super::{
    Fail, Hooks, ModelRequest, computer_use_enabled, create_agent_schema, creation_model_note, err, is_below_opus, is_provider, label, listed_opus, model_list,
    parse, require_reasoning_effort, requested_tool_model, s, sv, truthy_text, workspace_access,
};
use crate::engine_routes::thread_ports::auto_approves;
use crate::error::{AgentError, AgentResult};
use crate::host::AgentHost;
use crate::lifecycle::create::{Configure, configure_step, for_member};
use crate::providers::model_choice::{provider_can_run, provider_not_ready_text};
use crate::store::Agent;
use crate::texts::{Param, text_with};
use codebot_runtime::tools::tool_result;
use serde_json::{Map, Value, json};
use std::sync::Arc;

/// The answer of `creationModelRequest`.
pub(super) struct CreationModel {
    pub(super) requested: Option<Value>,
    pub(super) inherited: bool,
    keeps_account: bool,
}

/// `creationModelRequest(request, caller, hooks)`.
pub(super) fn creation_model_request(hooks: &Hooks<'_>, request: &ModelRequest, caller: &Value) -> Fail<CreationModel> {
    let listed = hooks.list_models();
    if let Some(named) = requested_tool_model(request, &listed)? {
        let provider = sv(&named, "provider");
        let statuses = hooks.statuses();
        if !provider_can_run(&provider, &statuses) {
            let row = statuses.iter().find(|row| s(row, "id") == Some(provider.as_str()));
            return Err(provider_not_ready_text(&sv(&named, "id"), label(&provider), row));
        }
        return Ok(CreationModel { requested: Some(named), inherited: false, keeps_account: false });
    }
    let provider = sv(caller, "provider");
    let model = sv(caller, "model");
    let opus = if is_below_opus(&provider, &model) { listed_opus(hooks) } else { None };
    let own = listed.iter().find(|m| is_provider(m, &provider) && s(m, "id") == Some(model.as_str()));
    let inherited = opus.is_none() && own.is_some();
    if opus.is_none() && own.is_none() && (provider == "acp" || !listed.iter().any(|m| is_provider(m, &provider))) {
        return Err(text_with("error.agent.creatorModelNotListed", &[("model", Param::Text(&model))]));
    }
    let keeps_account = match &opus {
        Some(opus) => {
            let models = hooks.agent_models("claude", s(caller, "providerAccountId"));
            models.iter().any(|m| is_provider(m, "claude") && s(m, "id") == s(opus, "id"))
        }
        None => inherited,
    };
    let requested = opus.or_else(|| own.cloned());
    if let (Some(requested), Some(effort)) = (&requested, request.effort.as_deref()) {
        require_reasoning_effort(requested, effort)?;
    }
    Ok(CreationModel { requested, inherited, keeps_account })
}

/// What the `configure` step sets on the new agent.
struct NewAgentSetup {
    maker_id: String,
    member: Option<String>,
    section_id: Option<String>,
    title: Option<String>,
    late_effort: Option<String>,
    workspace_only: bool,
    no_computer_use: bool,
}

/// `create_agent`, after [`super::refused_model_choice`].
pub(in crate::tools) async fn create_agent(env: &HostEnv, request: &ToolRequest, params: &Value, sender: &str) -> Res<Value> {
    let args = parse(&create_agent_schema(), params, true)?;
    let hooks = Hooks { env };
    let host = env.host();
    let Some(caller) = hooks.list_agents()?.into_iter().find(|agent| s(agent, "id") == Some(sender)) else {
        return Err(err("The calling agent no longer exists.".into()));
    };
    let asked = ModelRequest::of(&args);
    let model = creation_model_request(&hooks, &asked, &caller).map_err(err)?;
    let setup = NewAgentSetup {
        maker_id: sender.to_string(),
        member: host.member_of_agent(sender),
        section_id: section_of(host, sender).map_err(|error| err(error.message))?,
        title: s(&args, "title").map(str::to_string),
        late_effort: asked.effort.clone().filter(|_| model.requested.is_none()),
        workspace_only: workspace_access(&caller),
        no_computer_use: !computer_use_enabled(&caller),
    };
    let input = creation_input(env, &args, &asked, &caller, &model)?;
    if let Some(refused) = refused_by_owner(env, request, params, sender, &caller, &args).await? {
        return Ok(refused);
    }
    let created = make(host, &input, setup).await.map_err(|error| err(error.message))?;
    Ok(tool_result(&Value::Object(created)))
}

fn section_of(host: &AgentHost, agent_id: &str) -> AgentResult<Option<String>> {
    let layout = crate::admin::sidebar_layout_snapshot(host)?;
    Ok(layout["agentAssignments"][agent_id].as_str().map(str::to_string))
}

fn creation_input(env: &HostEnv, args: &Value, asked: &ModelRequest, caller: &Value, model: &CreationModel) -> Res<Map<String, Value>> {
    let mut input = Map::new();
    for key in ["name", "description", "initialMessage"] {
        input.insert(key.into(), json!(sv(args, key)));
    }
    input.insert("avatarSeed".into(), args.get("avatarSeed").cloned().unwrap_or_else(|| json!(env.random_uuid())));
    input.insert("avatarHue".into(), args.get("avatarHue").cloned().unwrap_or(Value::Null));
    if let Some(requested) = &model.requested {
        input.insert("provider".into(), json!(sv(requested, "provider")));
        input.insert("model".into(), json!(sv(requested, "id")));
        let own_effort = if model.inherited { truthy_text(caller.get("reasoningEffort")) } else { None };
        if let Some(effort) = asked.effort.as_deref().or(own_effort) {
            input.insert("reasoningEffort".into(), json!(effort));
        }
        let caller_account = crate::providers::account_use::account_in_place_of(env.host(), &sv(caller, "id")).or_else(|| truthy_text(caller.get("providerAccountId")).map(str::to_string));
        if let Some(account) = caller_account.filter(|_| model.keeps_account) {
            input.insert("providerAccountId".into(), json!(account));
        }
    }
    crate::lifecycle::inputs::parse_create_agent(&Value::Object(input)).map_err(|error| err(error.message))
}

/// The user accepts or denies the new agent on a card before anything is made; `None` when the user accepted.
async fn refused_by_owner(
    env: &HostEnv,
    request: &ToolRequest,
    params: &Value,
    sender: &str,
    caller: &Value,
    args: &Value,
) -> Res<Option<Value>> {
    let mut reason = format!("{} wants to create a new agent \"{}\".", s(caller, "name").unwrap_or("An agent"), sv(args, "name"));
    let description = sv(args, "description");
    if !description.trim().is_empty() {
        reason.push_str(&format!(" Description: {}", description.trim()));
    }
    if let Some(note) = creation_model_note(&Hooks { env }, params, caller) {
        reason.push_str(&format!(" {note}"));
    }
    reason.push_str(&format!(" First task: {}", sv(args, "initialMessage")));
    let approval = json!({
        "requestId": request.id_json(),
        "agentId": sender,
        "threadId": env.public_thread_id(sender, s(params, "threadId").unwrap_or_default())?,
        "turnId": params.get("turnId").cloned().unwrap_or(Value::Null),
        "kind": "permissions",
        "command": null,
        "cwd": null,
        "reason": reason,
        "grantRoot": null,
        "permissions": null,
    });
    let decision = crate::attention::await_tool_approval(
        env.host(),
        env.shared_client()?,
        &request.to_json(),
        request.signal.is_cancelled(),
        &approval,
        true,
        true,
    )
    .await
    .map_err(|error| err(error.message))?;
    Ok(match decision.as_str() {
        "accept" | "acceptForSession" => None,
        "cancel" => Some(tool_result(&json!({ "status": "cancelled", "next": "Nobody answered the card, so no agent was made." }))),
        _ => Some(tool_result(&json!({
            "status": "declined",
            "next": "The user selected Deny, so no agent was made. Do not try again for this request."
        }))),
    })
}

/// `sidebar.withProfileAssignment(sectionId, create)`: a failure takes the agent and its place in the sidebar back.
async fn make(host: &Arc<AgentHost>, input: &Map<String, Value>, setup: NewAgentSetup) -> AgentResult<Agent> {
    let before = match setup.section_id.as_deref() {
        Some(section_id) => Some(crate::admin::begin_profile_assignment(host, Some(section_id))?),
        None => None,
    };
    let owner = Arc::clone(host);
    let configure: Configure<'_> = Box::new(move |agent| configure_step(async move { set_up(&owner, agent, setup).await }));
    let made = crate::lifecycle::create::create_agent(host, input, Some(configure), None, None, false).await;
    if made.is_err()
        && let Some(before) = before
    {
        crate::admin::undo_profile_assignment(host, before)?;
    }
    made
}

async fn set_up(host: &Arc<AgentHost>, agent: Agent, setup: NewAgentSetup) -> AgentResult<Agent> {
    let agent_id = crate::store::agent::id(&agent).to_string();
    let agent = match setup.member {
        Some(member) => for_member(Arc::clone(host), member)(agent).await?,
        None => agent,
    };
    if setup.section_id.is_some() {
        crate::admin::assign_profile(host, &agent_id, setup.section_id.as_deref())?;
    }
    if !auto_approves(host, &setup.maker_id) && auto_approves(host, &agent_id) {
        let asks = json!({ "agentId": agent_id, "autoApprove": false });
        super::super::app::call_local(host, "agent:admin:update-settings", asks).await.map_err(AgentError::new)?;
    }
    let mut change = Map::new();
    if let Some(effort) = setup.late_effort {
        let models = crate::status::list_models(host);
        let provider = crate::store::agent::text(&agent, "provider").unwrap_or_default();
        let model = crate::store::agent::text(&agent, "model").unwrap_or_default();
        let Some(listed) = models.iter().find(|m| is_provider(m, provider) && s(m, "id") == Some(model)) else {
            let names = model_list(&models, Some(provider));
            return Err(AgentError::new(text_with("error.agent.modelNotListed", &[("model", Param::Text(model)), ("models", Param::Text(&names))])));
        };
        require_reasoning_effort(listed, &effort).map_err(AgentError::new)?;
        change.insert("reasoningEffort".into(), json!(effort));
    }
    if let Some(title) = setup.title {
        change.insert("title".into(), json!(title));
    }
    if setup.workspace_only {
        change.insert("access".into(), json!("workspace"));
    }
    if setup.no_computer_use {
        change.insert("computerUse".into(), json!(false));
    }
    if change.is_empty() {
        return Ok(agent);
    }
    change.insert("agentId".into(), json!(agent_id));
    host.store()?.update_agent(&change, None)
}
