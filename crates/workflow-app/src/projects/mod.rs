//! The `projects` channels (src/main/ipc/project-handlers.ts, local server) and the project service behind them.
//!
//! Each scoped channel gets `{ serverId, payload }`: the local server is answered here, another server through
//! [`remote`] (`routeToServer`). `projects:choose-folder` ([`CHOOSE_FOLDER`])
//! opens the system folder dialog of the shell (`codebot_app_services::ShellEffects`) between [`FOLDER_DIALOG`] and
//! [`CHECK_FOLDER`].
pub mod inputs;
pub mod instructions;
pub mod provider_use;
pub mod queries;
pub mod remote;
pub mod service;
pub mod store;

use crate::fail::{Failure, Outcome};
use crate::text::{text, text_with};
use serde_json::{Value, json};
use service::ProjectService;

/// The project requests the renderer may send to the core.
pub const METHODS: &[&str] = &[
    "projects:list",
    "projects:get",
    "projects:create",
    "projects:update",
    "projects:set-provider-use",
    "projects:archive",
    "projects:restore",
    "projects:delete",
    "projects:add-folder",
    "projects:remove-folder",
    "projects:create-agent",
    "projects:update-agent",
    "projects:add-agent",
    "projects:set-agent-workspace",
    "projects:remove-agent",
    "projects:list-chats",
    "projects:get-chat",
    "projects:search-chats",
    "projects:start-chat",
    "projects:set-chat-archived",
    "projects:set-chat-pinned",
    "projects:set-chat-runtime",
    "projects:list-activity",
];

/// The sharing requests of a project (`ProjectSharingOperations`). The other server answers them through [`remote`];
/// the local server through the app's [`LocalSharing`] port.
pub const SHARING_METHODS: &[&str] =
    &["projects:get-sharing", "projects:set-sharing", "projects:list-share-chats", "projects:leave"];

/// `projects:choose-folder` (a `payloadHandler`, not scoped).
pub const CHOOSE_FOLDER: &str = "projects:choose-folder";
/// The project requests that use the shell: [`CHOOSE_FOLDER`].
pub const SHELL_METHODS: &[&str] = &[CHOOSE_FOLDER];

/// The project events (`forwardProjectEvent`).
pub const EVENTS: &[&str] = &["projects:changed", "projects:chats-changed", "projects:activity-changed", "projects:sharing-changed"];

/// Internal: the dialog options of `projects:choose-folder` for a payload (`{ title, defaultPath }`, or the error of
/// the payload or of a missing project).
pub const FOLDER_DIALOG: &str = "workflows:app.projectFolderDialog";
/// Internal: `checkFolder(path)` of a picked folder (a `ProjectFolderChoice`).
pub const CHECK_FOLDER: &str = "workflows:app.projectCheckFolder";

/// `forwardRemoteProjectEvent(serverId, event)`: a projects event of another server (`projectsWireEvent`, as the
/// remote servers publish it) as the app event that the renderer gets for a local server.
pub fn remote_project_event(server_id: &str, event: &Value) -> Option<(&'static str, Value)> {
    let mut payload = serde_json::Map::new();
    payload.insert("serverId".to_owned(), json!(server_id));
    let channel = match event["type"].as_str()? {
        "projects-changed" => {
            if let Some(project_id) = event.get("projectId") {
                payload.insert("projectId".to_owned(), project_id.clone());
            }
            payload.insert("projects".to_owned(), event["projects"].clone());
            "projects:changed"
        }
        "project-chats-changed" => {
            payload.insert("projectId".to_owned(), event["projectId"].clone());
            payload.insert("chats".to_owned(), event["chats"].clone());
            payload.insert("removedTaskIds".to_owned(), event["removedTaskIds"].clone());
            "projects:chats-changed"
        }
        "project-activity-changed" => {
            payload.insert("activity".to_owned(), event["activity"].clone());
            "projects:activity-changed"
        }
        "project-sharing-changed" => {
            payload.insert("projectId".to_owned(), event["projectId"].clone());
            "projects:sharing-changed"
        }
        _ => return None,
    };
    Some((channel, Value::Object(payload)))
}

/// `LOCAL_SERVER_ID`.
pub const LOCAL_SERVER_ID: &str = "local";
/// The text of a call for another server without a server connection (`error.remote.serverNotFound`).
pub const REMOTE_SERVER_NOT_FOUND: &str = "Remote server not found.";

/// Runs one project request of the local server on the service: [`check`], then [`run`].
pub fn call(service: &mut ProjectService, channel: &str, params: &Value) -> Outcome<Value> {
    let parsed = check(channel, params)?;
    run(service, channel, parsed)
}

/// [`route`] for the local server only: a request for another server fails with [`REMOTE_SERVER_NOT_FOUND`].
pub fn check(channel: &str, params: &Value) -> Outcome<Parsed> {
    match route(channel, params)? {
        (None, parsed) => Ok(parsed),
        (Some(_), _) => Err(Failure::text(REMOTE_SERVER_NOT_FOUND)),
    }
}

/// Checks a request before the service sees it. `params` is the renderer's argument (`{ serverId, payload }`): the
/// request is checked (`agentRequest`), then the payload, then the server is chosen (`routeToServer`): `None` for the
/// local server, else the server for [`remote::call`].
pub fn route(channel: &str, params: &Value) -> Outcome<(Option<String>, Parsed)> {
    if channel == FOLDER_DIALOG || channel == CHECK_FOLDER {
        return Ok((None, Parsed::Input(params.clone())));
    }
    if !params.is_object() {
        return Err(Failure::text("Invalid agent request."));
    }
    let server_id = inputs::require_string(params.get("serverId"), "serverId", crate::contracts::limits::IDENTIFIER)?;
    let payload = params.get("payload").unwrap_or(&Value::Null);
    let parsed = parse(channel, payload)?;
    Ok(((server_id != LOCAL_SERVER_ID).then_some(server_id), parsed))
}

/// A checked payload.
pub enum Parsed {
    Nothing,
    Id(String),
    Input(Value),
}

fn parse(channel: &str, payload: &Value) -> Outcome<Parsed> {
    use Parsed::{Id, Input, Nothing};
    Ok(match channel {
        "projects:list" | "projects:list-activity" => Nothing,
        "projects:get" | "projects:archive" | "projects:restore" | "projects:delete" => {
            Id(inputs::project_id(Some(payload))?)
        }
        "projects:create" => Input(inputs::create_project(payload)?),
        "projects:update" => Input(inputs::update_project(payload)?),
        "projects:set-provider-use" => Input(inputs::set_provider_use(payload)?),
        "projects:add-folder" | "projects:remove-folder" => Input(inputs::project_folder(payload)?),
        "projects:create-agent" => Input(inputs::create_project_agent(payload)?),
        "projects:update-agent" => Input(inputs::update_project_agent(payload)?),
        "projects:add-agent" | "projects:remove-agent" => Input(inputs::project_agent_ref(payload)?),
        "projects:set-agent-workspace" => Input(inputs::set_agent_workspace(payload)?),
        "projects:list-chats" => Input(inputs::list_chats(payload)?),
        "projects:get-chat" => Input(inputs::chat_ref(payload)?),
        "projects:search-chats" => Input(inputs::search_chats(payload)?),
        "projects:start-chat" => Input(inputs::start_chat(payload)?),
        "projects:set-chat-archived" => Input(inputs::set_chat_archived(payload)?),
        "projects:set-chat-pinned" => Input(inputs::set_chat_pinned(payload)?),
        "projects:set-chat-runtime" => Input(inputs::set_chat_runtime(payload)?),
        "projects:get-sharing" | "projects:leave" => Id(inputs::project_id(Some(payload))?),
        "projects:set-sharing" | "projects:list-share-chats" => {
            if !payload.is_object() {
                return Err(Failure::text("Invalid project request."));
            }
            Input(payload.clone())
        }
        other => return Err(Failure::text(format!("Unknown project channel {other}"))),
    })
}

/// Runs a request that [`check`] gave.
pub fn run(service: &mut ProjectService, channel: &str, parsed: Parsed) -> Outcome<Value> {
    let (id, input) = match parsed {
        Parsed::Nothing => (String::new(), Value::Null),
        Parsed::Id(id) => (id, Value::Null),
        Parsed::Input(input) => (String::new(), input),
    };
    match channel {
        FOLDER_DIALOG | CHECK_FOLDER => internal(service, channel, &input),
        "projects:list" => Ok(json!(service.list())),
        "projects:list-activity" => Ok(json!(service.list_activity())),
        "projects:get" => service.get(&id),
        "projects:create" => {
            let owner = service.owner_id();
            service.create(&input, owner.as_deref())
        }
        "projects:update" => service.update(&input),
        "projects:set-provider-use" => service.set_provider_use(&input),
        "projects:archive" => service.set_archived(&id, true),
        "projects:restore" => service.set_archived(&id, false),
        "projects:delete" => service.delete(&id).map(|()| Value::Null),
        "projects:add-folder" => service.add_folder(&input),
        "projects:remove-folder" => service.remove_folder(&input),
        "projects:create-agent" => service.create_agent(&input, None),
        "projects:update-agent" => service.update_agent(&input),
        "projects:add-agent" => service.add_agent(&input),
        "projects:set-agent-workspace" => service.set_agent_workspace(&input),
        "projects:remove-agent" => service.remove_agent(&input),
        "projects:list-chats" => service.list_chats(&input),
        "projects:get-chat" => service.get_chat(&input),
        "projects:search-chats" => service.search_chats(&input),
        "projects:start-chat" => service.start_chat(&input),
        "projects:set-chat-archived" => service.set_chat_archived(&input),
        "projects:set-chat-pinned" => service.set_chat_pinned(&input),
        "projects:set-chat-runtime" => service.set_chat_runtime(&input),
        other => Err(Failure::text(format!("Unknown project channel {other}"))),
    }
}

/// [`run`] for a team member (the Team API): `projects.create(input, memberId)` and `projects.startChat(input,
/// sender)`; the other channels as [`run`].
pub fn run_as(
    service: &mut ProjectService,
    channel: &str,
    parsed: Parsed,
    owner_id: Option<&str>,
    sender: Option<Value>,
) -> Outcome<Value> {
    match (channel, parsed) {
        ("projects:create", Parsed::Input(input)) => service.create(&input, owner_id),
        ("projects:create-agent", Parsed::Input(input)) => service.create_agent(&input, owner_id),
        ("projects:start-chat", Parsed::Input(input)) => service.start_chat_as(&input, sender),
        (channel, parsed) => run(service, channel, parsed),
    }
}

fn internal(service: &mut ProjectService, channel: &str, params: &Value) -> Outcome<Value> {
    match channel {
        FOLDER_DIALOG => folder_dialog(service, params),
        CHECK_FOLDER => Ok(service.check_folder(params["path"].as_str().unwrap_or_default())),
        other => Err(Failure::text(format!("Unknown project channel {other}"))),
    }
}

/// The dialog of `projects:choose-folder`: `parseChooseProjectFolder`, then the project lookup and the title.
fn folder_dialog(service: &ProjectService, params: &Value) -> Outcome<Value> {
    let input = inputs::choose_folder(params)?;
    let Some(project_id) = input.get("projectId").and_then(Value::as_str) else {
        return Ok(json!({ "title": text("project.dialog.chooseMainFolder"), "defaultPath": null }));
    };
    let Some(project) = service.find(project_id) else { return Err(Failure::text(text("error.project.notFound"))) };
    Ok(json!({
        "title": text_with("project.dialog.addFolder", &[("project", project["name"].as_str().unwrap_or_default())]),
        "defaultPath": project["mainFolder"],
    }))
}
