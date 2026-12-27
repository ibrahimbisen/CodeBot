//! The `remote` branches of the scoped `agent` and `backgroundProcesses` channels (RP-013 (c)): a call for another
//! server goes to that server's Team API with the capability checks, fallbacks, refusal texts, request bodies and
//! answer decoders of `src/main/ipc/agent-handlers.ts` and `background-process-handlers.ts`.
//!
//! The local branches stay in `codebot_agent_host` (RT-WIRE3 and the part owners). This module only answers other
//! servers: [`answer`] gives `None` for the local server, so the owner of the group hooks it in before its local
//! dispatch and lists [`AGENT_ROUTED`] / [`BACKGROUND_PROCESSES`] as the groups' `remote`. The payload decoders are the
//! host's own (`codebot_agent_host::admin::inputs`, ...), so a refused payload has the same text on both branches.
use codebot_agent_host::contracts::{AGENTS_LIMIT, is_hidden_at, is_identifier, is_sidebar_layout_snapshot};
use codebot_agent_host::error::AgentError;
use codebot_app_services::AppServices;
use codebot_bridge::protocol::RpcError;
use serde_json::{Map, Value, json};
use std::sync::Arc;

use super::agents::wait;
use super::fail::{Failure, Outcome};
use super::inputs;
use super::remote::Remote;

/// The channels whose handlers in the agent host ask the other server themselves.
const ASKED_BY_THE_HOST: &[&str] =
    &["agent:channels:visiting", "agent:get-peer-messages", "agent:list-peer-agents", "agent:set-peer-messages"];

/// The `agent` channels with a remote branch, most of them answered here.
pub const AGENT_ROUTED: &[&str] = &[
    "agent:get-sidebar-layout",
    "agent:mutate-sidebar-layout",
    "agent:sidebar-pins:get",
    "agent:sidebar-pins:set",
    "agent:sidebar-pins:seed",
    "agent:sidebar-placements:get",
    "agent:sidebar-placements:set",
    "agent:sidebar-archive:get",
    "agent:sidebar-archive:set",
    "agent:hidden:list",
    "agent:hidden:set",
    "agent:notification-levels:list",
    "agent:notification-levels:set",
    "agent:get-runtime-snapshot",
    "agent:list-waits",
    "agent:cancel-wait",
    "agent:tasks:stop",
    "agent:tasks:close",
    "agent:tasks:reopen",
    "agent:tasks:rename",
    "agent:tasks:delete",
    "agent:tasks:reads",
    "agent:tasks:mark-read",
    "agent:tasks:compact-context",
    "agent:respond-to-prompt",
    "agent:respond-to-approval",
    "agent:respond-to-browser-secret",
    "agent:respond-to-browser-takeover",
    "agent:cancel-queued-message",
    "agent:update-queued-message",
    "agent:reorder-queue",
    "agent:compact-context",
    "agent:clear-context",
    "agent:delete-history",
    "agent:delete-conversation-message",
    "agent:read-chat-rewind",
    "agent:stop-subagents",
    "agent:rewind-chat",
    "agent:undo-chat-rewind",
    "agent:acknowledge-failed-turn",
    "agent:delete",
    "agent:list-pinned-messages",
    "agent:set-message-pinned",
    "agent:read-pending-approval",
    "agent:list-pending-prompts",
    "agent:mark-conversation-unread",
    "agent:read-conversation-page",
    "agent:get-status",
    "agent:list-models",
    "agent:list",
    "agent:update",
    "agent:set-avatar",
    "agent:read-conversation",
    "agent:search-conversation-messages",
    "agent:open-message-link",
    "agent:paste-message-link",
    "agent:cancel-message-link",
    "agent:search-conversation-files",
    "agent:list-conversation-reads",
    "agent:mark-conversation-read",
    "agent:list-queue",
    "agent:list-active-queues",
    "agent:edit-queued-message",
    "agent:steer-queued-message",
    "agent:send-message",
    "agent:interrupt",
    "agent:set-message-reaction",
    "agent:withdraw-feedback",
    "agent:tasks:list",
    "agent:tasks:list-archived",
    "agent:tasks:read",
    "agent:tasks:read-page",
    "agent:tasks:read-around",
    "agent:tasks:start",
    "agent:tasks:run-queued-message",
    "agent:tasks:branch",
    "agent:list-installed-skills",
    "agent:duplicate",
    "agent:create",
    "agent:save-profile",
    "agent:generate-profile",
    "agent:ask-side-question",
    "agent:draft-git-text",
    "agent:save-skill-suggestion",
    "agent:get-usage",
    "agent:get-analytics",
    "host:get-analytics",
    "agent:session-settings:read",
    "agent:session-settings:set",
    "agent:session-settings:reset",
    "agent:goal:get",
    "agent:goal:set",
    "agent:goal:update",
    "agent:goal:stop",
    "agent:goal:clear",
    "agent:checker:list",
    "agent:checker:start",
    "agent:checker:control",
    "agent:channels:list",
    "agent:channels:read",
    "agent:channels:command",
    "agent:channels:delete",
    "agent:channels:delete-message",
    "agent:channels:set-image",
    "agent:channels:clear-context",
    "agent:channels:compact-context",
    "agent:channels:compact-availability",
    "agent:channels:delete-history",
    "agent:channels:set-people",
    "agent:channels:typing",
    "agent:channels:invites",
    "agent:channels:guests",
    "agent:channels:invitations",
    "agent:channels:server-guests",
    "agent:channels:guest-view",
    "agent:channels:visiting",
    "agent:get-peer-messages",
    "agent:list-peer-agents",
    "agent:set-peer-messages",
];

/// The `backgroundProcesses` channels with a remote branch answered here.
pub const BACKGROUND_PROCESSES: &[&str] = &["background-processes:list", "background-processes:stop"];

/// The capabilities (`packages/contracts/src/team-protocol/*`).
pub mod capability {
    pub const SIDEBAR_FOLDERS: &str = "sidebar-folders-v1";
    pub const SIDEBAR_PINS: &str = "sidebar-pins-v1";
    pub const SIDEBAR_PLACEMENTS: &str = "sidebar-placements-v1";
    pub const SIDEBAR_ARCHIVE: &str = "sidebar-archive-v1";
    pub const AGENT_HIDDEN: &str = "agent-hidden-v1";
    pub const AGENT_WAITS: &str = "agent-waits-v1";
    pub const AGENT_TASKS: &str = "agent-tasks-v1";
    pub const AGENT_THREADS: &str = "agent-threads-v1";
    pub const AGENT_THREAD_READS: &str = "agent-thread-reads-v1";
    pub const AGENT_THREAD_QUEUE: &str = "agent-thread-queue-v1";
    pub const CONTEXT_COMPACT: &str = "context-compact-v1";
    pub const CONTEXT_RESET: &str = "context-reset-v1";
    pub const CHAT_HISTORY: &str = "chat-history-v1";
    pub const MESSAGE_DELETE: &str = "message-delete-v1";
    pub const BROWSER_SECRET_VAULT: &str = "browser-secret-vault-v1";
    pub const MESSAGE_PINS: &str = "message-pins-v1";
    pub const PENDING_APPROVAL: &str = "pending-approval-v1";
    pub const PENDING_PROMPTS: &str = "pending-prompts-v1";
    pub const CONVERSATION_UNREAD_FROM: &str = "conversation-unread-from-v1";
    pub const BACKGROUND_PROCESSES: &str = "background-processes-v1";
}

/// The Team API routes.
pub mod route {
    /// `TEAM_API_ROUTES.sidebarLayout`.
    pub const SIDEBAR_LAYOUT: &str = "/v1/sidebar-layout";
    pub const SIDEBAR_LAYOUT_ACTIONS: &str = "/v1/sidebar-layout/actions";
    /// `SIDEBAR_FOLDERS_ROUTES`.
    pub const SIDEBAR_FOLDERS: &str = "/v1/sidebar-folders";
    pub const SIDEBAR_FOLDERS_ACTIONS: &str = "/v1/sidebar-folders/actions";
    /// `SIDEBAR_PINS_ROUTES`.
    pub const SIDEBAR_PINS: &str = "/v1/sidebar-pins";
    pub const SIDEBAR_PINS_SET: &str = "/v1/sidebar-pins/set";
    pub const SIDEBAR_PINS_SEED: &str = "/v1/sidebar-pins/seed";
    pub const SIDEBAR_PLACEMENTS: &str = "/v1/sidebar-placements";
    pub const SIDEBAR_PLACEMENTS_SET: &str = "/v1/sidebar-placements/set";
    pub const SIDEBAR_ARCHIVE: &str = "/v1/sidebar-archive";
    pub const SIDEBAR_ARCHIVE_SET: &str = "/v1/sidebar-archive/set";
    /// `AGENT_HIDDEN_ROUTES`.
    pub const HIDDEN_AGENTS: &str = "/v1/hidden-agents";
    pub const HIDDEN_AGENTS_SET: &str = "/v1/hidden-agents/set";
    /// `AGENT_WAITS_ROUTES`.
    pub const WAITS: &str = "/v1/agent-waits/list";
    pub const WAITS_CANCEL: &str = "/v1/agent-waits/cancel";
    /// `AGENT_TASKS_ROUTES`.
    pub const TASKS_STOP: &str = "/v1/agent-tasks/stop";
    pub const TASKS_CLOSE: &str = "/v1/agent-tasks/close";
    pub const TASKS_REOPEN: &str = "/v1/agent-tasks/reopen";
    /// `AGENT_THREADS_ROUTES`.
    pub const THREADS_RENAME: &str = "/v1/agent-threads/rename";
    pub const THREADS_DELETE: &str = "/v1/agent-threads/delete";
    /// `AGENT_THREAD_READS_ROUTES`.
    pub const THREAD_READS: &str = "/v1/agent-threads/reads";
    pub const THREAD_READ: &str = "/v1/agent-threads/read";
    /// `AGENT_THREAD_QUEUE_ROUTES.reorder`.
    pub const THREAD_QUEUE_REORDER: &str = "/v1/agent-thread-queue/reorder";
    /// `CONTEXT_COMPACT_ROUTES`, `CONTEXT_RESET_ROUTES.clear`, `CHAT_HISTORY_ROUTES.agentDelete`.
    pub const COMPACT: &str = "/v1/agent-context/compact";
    pub const COMPACT_TASK: &str = "/v1/agent-context/compact-task";
    pub const CONTEXT_CLEAR: &str = "/v1/agent-context/clear";
    pub const HISTORY_DELETE: &str = "/v1/agent-history/delete";
    /// `MESSAGE_DELETE_ROUTES`.
    pub const MESSAGE_DELETE: &str = "/v1/messages/delete";
    pub const MESSAGE_DELETE_TASK: &str = "/v1/messages/delete-task";
    /// `TEAM_API_ROUTES.respond`, `BROWSER_SECRET_RESPONSE_PATH`, `BROWSER_SECRET_VAULT_ROUTES.respond`.
    pub const RESPOND_PROMPT: &str = "/v1/prompts/respond";
    pub const RESPOND_APPROVAL: &str = "/v1/approvals/respond";
    pub const RESPOND_TAKEOVER: &str = "/v1/browser-takeovers/respond";
    pub const RESPOND_SECRET: &str = "/v1/browser-secrets/respond";
    pub const RESPOND_SECRET_AND_SAVE: &str = "/v1/browser-secrets/respond-and-save";
    /// `MESSAGE_PINS_ROUTES`, `PENDING_APPROVAL_ROUTES.read`, `PENDING_PROMPTS_ROUTES.list`,
    /// `CONVERSATION_UNREAD_FROM_ROUTE`.
    pub const MESSAGE_PINS: &str = "/v1/message-pins/list";
    pub const MESSAGE_PINS_SET: &str = "/v1/message-pins/set";
    pub const PENDING_APPROVAL: &str = "/v1/agent-approvals/read";
    pub const PENDING_PROMPTS: &str = "/v1/agent-prompts/list";
    pub const UNREAD_FROM: &str = "/v1/conversations/unread-from";
    /// `BACKGROUND_PROCESSES_ROUTES`.
    pub const BACKGROUND_PROCESSES: &str = "/v1/admin/background-processes/list";
    pub const BACKGROUND_PROCESSES_STOP: &str = "/v1/admin/background-processes/stop";

    /// `TEAM_API_ROUTES.agent.*(agentId)`: `/v1/agents/<encodeURIComponent(agentId)><rest>`.
    pub fn agent(agent_id: &str, rest: &str) -> String {
        format!("/v1/agents/{}{rest}", super::encode_uri_component(agent_id))
    }
}

/// The catalog texts of the refusals.
pub mod texts {
    /// `error.team.sidebarFoldersUnsupported`.
    pub const SIDEBAR_FOLDERS_UNSUPPORTED: &str = "Folders in folders are not supported by this connection.";
    /// `error.team.sidebarPinsUnsupported`.
    pub const SIDEBAR_PINS_UNSUPPORTED: &str =
        "This server cannot keep your pinned chats for all of your devices. Update CodeBot on the computer that runs it.";
    /// `error.team.sidebarPlacementsUnsupported`.
    pub const SIDEBAR_PLACEMENTS_UNSUPPORTED: &str =
        "This server cannot keep where you put projects and folders. Update CodeBot on the computer that runs it.";
    /// `error.team.sidebarArchiveUnsupported`.
    pub const SIDEBAR_ARCHIVE_UNSUPPORTED: &str =
        "This server cannot keep your archived agents and channels. Update CodeBot on the computer that runs it.";
    /// `error.team.agentHideUnsupported`.
    pub const AGENT_HIDE_UNSUPPORTED: &str = "Hiding agents is not supported by this connection.";
    /// `error.team.agentWaitsUnsupported`.
    pub const AGENT_WAITS_UNSUPPORTED: &str = "Open waits are not supported by this connection.";
    /// `error.backend.threadRemoteUnsupported` (`taskRemoteUnsupported()`).
    pub const THREAD_REMOTE_UNSUPPORTED: &str = "Threads are only available for agents on this computer.";
    /// `error.team.threadQueueUnsupported`.
    pub const THREAD_QUEUE_UNSUPPORTED: &str = "This connection cannot show the queue of a side thread.";
    /// `error.team.contextResetUnsupported`.
    pub const CONTEXT_RESET_UNSUPPORTED: &str = "Starting a new chat is not supported by this connection.";
    /// `error.team.contextCompactUnsupported`.
    pub const CONTEXT_COMPACT_UNSUPPORTED: &str = "Compacting the context is not supported by this connection.";
    /// `error.team.historyDeleteUnsupported`.
    pub const HISTORY_DELETE_UNSUPPORTED: &str = "Deleting the history is not supported by this connection.";
    /// `error.backend.messageDeleteUnsupported`.
    pub const MESSAGE_DELETE_UNSUPPORTED: &str = "Deleting messages is not supported by this server.";
    /// `error.team.messagePinsUnsupported`.
    pub const MESSAGE_PINS_UNSUPPORTED: &str = "Pinned messages are not supported by this connection.";
    /// `error.backend.markUnreadRemoteUnsupported`.
    pub const MARK_UNREAD_UNSUPPORTED: &str = "Marking a message unread is only available for agents on this computer.";
    /// `error.team.backgroundProcessesUnsupported`.
    pub const BACKGROUND_PROCESSES_UNSUPPORTED: &str = "Background processes are not supported by this connection.";
    /// `error.team.vaultUnsupported`.
    pub const VAULT_UNSUPPORTED: &str = "This server cannot open its Vault from here. Update CodeBot on the host.";
}

fn failure(error: AgentError) -> Failure {
    Failure { message: error.message, reference: error.reference, invalid: error.invalid_params }
}

/// The payload decoder of the host, its error as the local branch gives it.
fn decoded<T>(decode: impl FnOnce(&Value) -> Result<T, AgentError>, payload: &Value) -> Outcome<T> {
    decode(payload).map_err(failure)
}

/// The remote branch of `method` for a call to another server: `None` for the local server, for an envelope that the
/// local path refuses the same way, or for a channel without a remote branch here.
pub fn answer(services: &AppServices, method: &str, params: &Value) -> Option<Outcome<Value>> {
    use codebot_agent_host::admin::inputs::{
        parse_set_agent_hidden, parse_set_agent_notification_level, parse_sidebar_folder_action,
    };
    use codebot_agent_host::admin::sidebar_pins::parse_set_sidebar_pins_input;
    use codebot_agent_host::admin::sidebar_archive::parse_set_sidebar_archive_input;
    use codebot_agent_host::admin::sidebar_placements::parse_set_sidebar_placements_input;
    use codebot_agent_host::mailbox::channels as queue_channels;
    use codebot_agent_host::reads::message_deletion;
    use codebot_agent_host::threads::inputs as threads;
    use codebot_agent_host::{attention, delivery, reads};
    use codebot_app_services::RemoteRequestInit;
    let routed = AGENT_ROUTED.contains(&method) || BACKGROUND_PROCESSES.contains(&method);
    if ASKED_BY_THE_HOST.contains(&method) || !routed {
        return None;
    }
    let Ok((server, payload)) = inputs::envelope(params) else { return None };
    if server == inputs::LOCAL_SERVER_ID {
        return None;
    }
    let servers = services.servers();
    let remote = Remote { servers: servers.as_ref(), server: &server };
    Some(match method {
        "agent:get-sidebar-layout" => {
            if remote.supports(capability::SIDEBAR_FOLDERS) {
                remote.post(route::SIDEBAR_FOLDERS, json!({}), decode_sidebar_layout)
            } else {
                remote.get(route::SIDEBAR_LAYOUT, decode_sidebar_layout)
            }
        }
        "agent:mutate-sidebar-layout" => decoded(parse_sidebar_folder_action, &payload).and_then(|_| {
            let action = folder_action(&payload);
            if remote.supports(capability::SIDEBAR_FOLDERS) {
                return remote.post(route::SIDEBAR_FOLDERS_ACTIONS, action, decode_sidebar_layout);
            }
            if action["type"] == "nest" || (action["type"] == "create" && action.get("parentId").is_some()) {
                return Err(Failure::text(texts::SIDEBAR_FOLDERS_UNSUPPORTED));
            }
            remote.post(route::SIDEBAR_LAYOUT_ACTIONS, action, decode_sidebar_layout)
        }),
        "agent:sidebar-pins:get" => remote.checked(
            capability::SIDEBAR_PINS,
            texts::SIDEBAR_PINS_UNSUPPORTED,
            route::SIDEBAR_PINS,
            json!({}),
            decode_sidebar_pins,
        ),
        "agent:sidebar-pins:set" | "agent:sidebar-pins:seed" => {
            decoded(parse_set_sidebar_pins_input, &payload).and_then(|_| {
                let path = if method.ends_with(":set") { route::SIDEBAR_PINS_SET } else { route::SIDEBAR_PINS_SEED };
                // `{ items: value.items.map((pin) => ({ kind: pin.kind, id: pin.id })) }`.
                let items: Vec<Value> = payload["items"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(|pin| json!({ "kind": pin["kind"], "id": pin["id"] }))
                    .collect();
                let body = json!({ "items": items });
                remote.checked(capability::SIDEBAR_PINS, texts::SIDEBAR_PINS_UNSUPPORTED, path, body, decode_sidebar_pins)
            })
        }
        "agent:sidebar-placements:get" => remote.checked(
            capability::SIDEBAR_PLACEMENTS,
            texts::SIDEBAR_PLACEMENTS_UNSUPPORTED,
            route::SIDEBAR_PLACEMENTS,
            json!({}),
            decode_sidebar_placements,
        ),
        "agent:sidebar-placements:set" => decoded(parse_set_sidebar_placements_input, &payload).and_then(|_| {
            let body = json!({ "placements": payload["placements"] });
            remote.checked(
                capability::SIDEBAR_PLACEMENTS,
                texts::SIDEBAR_PLACEMENTS_UNSUPPORTED,
                route::SIDEBAR_PLACEMENTS_SET,
                body,
                decode_sidebar_placements,
            )
        }),
        "agent:sidebar-archive:get" => remote.checked(
            capability::SIDEBAR_ARCHIVE,
            texts::SIDEBAR_ARCHIVE_UNSUPPORTED,
            route::SIDEBAR_ARCHIVE,
            json!({}),
            decode_sidebar_archive,
        ),
        "agent:sidebar-archive:set" => decoded(parse_set_sidebar_archive_input, &payload).and_then(|_| {
            let body = json!({ "changes": payload["changes"] });
            remote.checked(
                capability::SIDEBAR_ARCHIVE,
                texts::SIDEBAR_ARCHIVE_UNSUPPORTED,
                route::SIDEBAR_ARCHIVE_SET,
                body,
                decode_sidebar_archive,
            )
        }),
        "agent:hidden:list" => {
            if !remote.supports(capability::AGENT_HIDDEN) {
                Ok(json!({ "agents": [] }))
            } else {
                remote.post(route::HIDDEN_AGENTS, json!({}), decode_hidden_agents)
            }
        }
        "agent:hidden:set" => decoded(parse_set_agent_hidden, &payload).and_then(|_| {
            let body = json!({ "agentId": payload["agentId"], "hidden": payload["hidden"] });
            let (refusal, path) = (texts::AGENT_HIDE_UNSUPPORTED, route::HIDDEN_AGENTS_SET);
            remote.checked(capability::AGENT_HIDDEN, refusal, path, body, decode_hidden_agents)
        }),
        // `remoteServers.notificationLevels(serverId)` and `.setAgentNotificationLevel(serverId, input)`: the server
        // client keeps the levels (capability, cache and fallback are its own).
        "agent:notification-levels:list" => wait(remote.servers.notification_levels(&server)).map_err(Failure::from),
        "agent:notification-levels:set" => decoded(parse_set_agent_notification_level, &payload).and_then(|input| {
            let level = input.level.as_deref();
            match input.until {
                Some(until) => wait(remote.servers.mute_agent_until(&server, &input.agent_id, until)),
                None => wait(remote.servers.set_agent_notification_level(&server, &input.agent_id, level)),
            }
            .map_err(Failure::from)
        }),
        "agent:get-runtime-snapshot" => {
            wait(remote.servers.refresh_runtime_snapshots());
            Ok(Value::Null)
        }
        "agent:list-waits" => decoded(host_agent_id, &payload).and_then(|agent_id| {
            if !remote.supports(capability::AGENT_WAITS) {
                return Ok(json!({ "agentId": agent_id, "waits": [] }));
            }
            remote.post(route::WAITS, json!({ "agentId": agent_id }), decode_agent_waits)
        }),
        "agent:cancel-wait" => parse_cancel_wait(&payload).and_then(|(agent_id, wait_id)| {
            let body = json!({ "agentId": agent_id, "waitId": wait_id });
            let refusal = texts::AGENT_WAITS_UNSUPPORTED;
            remote.checked(capability::AGENT_WAITS, refusal, route::WAITS_CANCEL, body, accept_empty)
        }),
        "agent:tasks:stop" | "agent:tasks:close" | "agent:tasks:reopen" => {
            decoded(threads::agent_task, &payload).and_then(|task| {
                let path = match method {
                    "agent:tasks:stop" => route::TASKS_STOP,
                    "agent:tasks:close" => route::TASKS_CLOSE,
                    _ => route::TASKS_REOPEN,
                };
                let body = json!({ "agentId": task.agent_id, "taskId": task.task_id });
                remote.checked(capability::AGENT_TASKS, texts::THREAD_REMOTE_UNSUPPORTED, path, body, accept_empty)
            })
        }
        "agent:tasks:rename" => decoded(threads::rename, &payload).and_then(|(task, title)| {
            let body = json!({ "agentId": task.agent_id, "taskId": task.task_id, "title": title });
            let path = route::THREADS_RENAME;
            remote.checked(capability::AGENT_THREADS, texts::THREAD_REMOTE_UNSUPPORTED, path, body, accept_empty)
        }),
        "agent:tasks:delete" => decoded(threads::agent_task, &payload).and_then(|task| {
            let body = json!({ "agentId": task.agent_id, "taskId": task.task_id });
            let path = route::THREADS_DELETE;
            remote.checked(capability::AGENT_THREADS, texts::THREAD_REMOTE_UNSUPPORTED, path, body, accept_empty)
        }),
        "agent:tasks:reads" => decoded(host_agent_id, &payload).and_then(|agent_id| {
            if !remote.supports(capability::AGENT_THREAD_READS) {
                return Ok(json!([]));
            }
            remote.post(route::THREAD_READS, json!({ "agentId": agent_id }), decode_task_read_states)
        }),
        "agent:tasks:mark-read" => decoded(threads::mark_read, &payload).and_then(|(task, through)| {
            let body = json!({ "agentId": task.agent_id, "taskId": task.task_id, "throughMessageId": through });
            let (refusal, path) = (texts::THREAD_REMOTE_UNSUPPORTED, route::THREAD_READ);
            remote.checked(capability::AGENT_THREAD_READS, refusal, path, body, decode_task_read_state)
        }),
        "agent:tasks:compact-context" => decoded(threads::agent_task, &payload).and_then(|task| {
            let body = json!({ "agentId": task.agent_id, "taskId": task.task_id });
            let refusal = texts::CONTEXT_COMPACT_UNSUPPORTED;
            remote.checked(capability::CONTEXT_COMPACT, refusal, route::COMPACT_TASK, body, accept_empty)
        }),
        "agent:compact-context" => decoded(host_agent_id, &payload).and_then(|agent_id| {
            let body = json!({ "agentId": agent_id });
            let refusal = texts::CONTEXT_COMPACT_UNSUPPORTED;
            remote.checked(capability::CONTEXT_COMPACT, refusal, route::COMPACT, body, accept_empty)
        }),
        "agent:clear-context" => decoded(host_agent_id, &payload).and_then(|agent_id| {
            let body = json!({ "agentId": agent_id });
            let refusal = texts::CONTEXT_RESET_UNSUPPORTED;
            remote.checked(capability::CONTEXT_RESET, refusal, route::CONTEXT_CLEAR, body, accept_empty)
        }),
        "agent:delete-history" => decoded(host_agent_id, &payload).and_then(|agent_id| {
            let body = json!({ "agentId": agent_id });
            let refusal = texts::HISTORY_DELETE_UNSUPPORTED;
            remote.checked(capability::CHAT_HISTORY, refusal, route::HISTORY_DELETE, body, accept_empty)
        }),
        "agent:delete-conversation-message" => decoded(message_deletion::parse, &payload).and_then(|input| {
            let (path, body) = match input.task_id {
                None => (route::MESSAGE_DELETE, json!({ "agentId": input.agent_id, "messageId": input.message_id })),
                Some(task_id) => (
                    route::MESSAGE_DELETE_TASK,
                    json!({ "agentId": input.agent_id, "taskId": task_id, "messageId": input.message_id }),
                ),
            };
            let refusal = texts::MESSAGE_DELETE_UNSUPPORTED;
            remote.checked(capability::MESSAGE_DELETE, refusal, path, body, accept_empty)
        }),
        "agent:respond-to-prompt" => decoded(attention::parse_prompt_response, &payload).and_then(|parsed| {
            let body = json!({ "requestId": parsed.request_id, "answers": parsed.answers });
            remote.post(route::RESPOND_PROMPT, body, decode_void)
        }),
        "agent:respond-to-approval" => decoded(attention::parse_approval_response, &payload).and_then(|parsed| {
            let body = json!({ "requestId": parsed.request_id, "decision": parsed.decision });
            remote.post(route::RESPOND_APPROVAL, body, decode_void)
        }),
        "agent:respond-to-browser-takeover" => {
            decoded(attention::parse_browser_takeover_response, &payload).and_then(|parsed| {
                let body = json!({ "requestId": parsed.request_id, "decision": parsed.decision });
                remote.post(route::RESPOND_TAKEOVER, body, decode_void)
            })
        }
        "agent:respond-to-browser-secret" => {
            decoded(attention::parse_local_browser_secret_response, &payload).and_then(|parsed| {
                // `remoteBrowserSecretResponse(parsed)`.
                let mut body = json!({ "requestId": parsed.request_id, "agentId": parsed.agent_id, "decision": parsed.decision });
                if parsed.decision == "submit" {
                    body["secret"] = json!(parsed.secret);
                }
                if parsed.decision != "submit" || !parsed.save_to_vault {
                    return remote.post(route::RESPOND_SECRET, body, decode_void);
                }
                let (refusal, path) = (texts::VAULT_UNSUPPORTED, route::RESPOND_SECRET_AND_SAVE);
                remote.checked(capability::BROWSER_SECRET_VAULT, refusal, path, body, accept_empty)
            })
        }
        "agent:cancel-queued-message" | "agent:update-queued-message" | "agent:reorder-queue" => {
            decoded(|payload| queue_channels::decode(method, payload), &payload).and_then(|parsed| {
                let agent_id = parsed["agentId"].as_str().unwrap_or_default();
                let pick = |names: &[&str]| -> Value {
                    names.iter().filter_map(|name| Some(((*name).to_owned(), parsed.get(*name)?.clone()))).collect()
                };
                match method {
                    "agent:cancel-queued-message" => {
                        remote.post(&route::agent(agent_id, "/queue/cancel"), pick(&["deliveryId"]), decode_void)
                    }
                    "agent:update-queued-message" => {
                        let body = pick(&["deliveryId", "text", "keepAttachmentIds", "attachmentDraftIds"]);
                        remote.post(&route::agent(agent_id, "/queue/update"), body, decode_void)
                    }
                    _ if parsed.get("taskId").is_some() => {
                        let body = pick(&["agentId", "taskId", "deliveryIds"]);
                        let (refusal, path) = (texts::THREAD_QUEUE_UNSUPPORTED, route::THREAD_QUEUE_REORDER);
                        remote.checked(capability::AGENT_THREAD_QUEUE, refusal, path, body, accept_empty)
                    }
                    _ => remote.post(&route::agent(agent_id, "/queue/reorder"), pick(&["deliveryIds"]), decode_void),
                }
            })
        }
        "agent:acknowledge-failed-turn" => {
            decoded(delivery::parse_acknowledge_failed_turn, &payload).and_then(|(agent_id, turn_id)| {
                let path = route::agent(&agent_id, "/failures/acknowledge");
                remote.post(&path, json!({ "turnId": turn_id }), decode_void)
            })
        }
        "agent:delete" => decoded(host_agent_id, &payload).and_then(|agent_id| {
            let init = RemoteRequestInit { method: Some("DELETE".into()), body: None, timeout_ms: None };
            let path = route::agent(&agent_id, "");
            Ok(wait(remote.servers.request_decoded(&server, &path, init, decode_void))?)
        }),
        "agent:list-pinned-messages" => decoded(host_agent_id, &payload).and_then(|agent_id| {
            if !remote.supports(capability::MESSAGE_PINS) {
                return Ok(json!({ "agentId": agent_id, "pins": [] }));
            }
            remote.post(route::MESSAGE_PINS, json!({ "agentId": agent_id }), decode_message_pins)
        }),
        "agent:set-message-pinned" => parse_set_message_pinned(&payload).and_then(|body| {
            let (refusal, path) = (texts::MESSAGE_PINS_UNSUPPORTED, route::MESSAGE_PINS_SET);
            remote.checked(capability::MESSAGE_PINS, refusal, path, body, decode_message_pins)
        }),
        "agent:read-pending-approval" => decoded(attention::parse_read_pending_approval, &payload).and_then(|parsed| {
            if !remote.supports(capability::PENDING_APPROVAL) {
                return Ok(Value::Null);
            }
            let body = json!({ "agentId": parsed.agent_id, "requestId": parsed.request_id });
            remote.post(route::PENDING_APPROVAL, body, decode_pending_approval)
        }),
        "agent:list-pending-prompts" => {
            if !remote.supports(capability::PENDING_PROMPTS) {
                Ok(json!([]))
            } else {
                remote.post(route::PENDING_PROMPTS, json!({}), decode_pending_prompts)
            }
        }
        "agent:mark-conversation-unread" => {
            decoded(reads::parse_mark_conversation_unread, &payload).and_then(|(agent_id, from)| {
                let body = json!({ "agentId": agent_id, "fromMessageId": from });
                let (refusal, path) = (texts::MARK_UNREAD_UNSUPPORTED, route::UNREAD_FROM);
                remote.checked(capability::CONVERSATION_UNREAD_FROM, refusal, path, body, decode_conversation_read_state)
            })
        }
        "agent:read-conversation-page" => decoded(reads::parse_read_conversation_page, &payload).and_then(|parsed| {
            let limit = u32::try_from(parsed.limit).unwrap_or(u32::MAX);
            let page = remote.servers.read_agent_conversation_page(&parsed.agent_id, parsed.anchor, limit, &server);
            Ok(wait(page)?)
        }),
        "background-processes:list" => {
            let (refusal, path) = (texts::BACKGROUND_PROCESSES_UNSUPPORTED, route::BACKGROUND_PROCESSES);
            remote.checked(capability::BACKGROUND_PROCESSES, refusal, path, json!({}), decode_background_processes)
        }
        "background-processes:stop" => {
            use codebot_agent_host::contracts::IDENTIFIER_LIMIT;
            codebot_agent_host::request::require_string(Some(&payload), "id", IDENTIFIER_LIMIT).map_err(failure).and_then(|id| {
                let (refusal, path) = (texts::BACKGROUND_PROCESSES_UNSUPPORTED, route::BACKGROUND_PROCESSES_STOP);
                remote.checked(capability::BACKGROUND_PROCESSES, refusal, path, json!({ "id": id }), accept_empty)
            })
        }
        _ => return super::agent_remote_chat::answer(&remote, method, &payload),
    })
}

/// `parseSetMessagePinned` (the host's is private: `codebot_agent_host::pins`), as the request body:
/// `{ agentId, taskId: input.taskId ?? null, messageId, pinned }`.
fn parse_set_message_pinned(payload: &Value) -> Outcome<Value> {
    use codebot_agent_host::contracts::IDENTIFIER_LIMIT;
    use codebot_agent_host::request::require_string;
    let object = payload
        .as_object()
        .filter(|object| object.get("pinned").is_some_and(Value::is_boolean))
        .ok_or_else(|| Failure::invalid("Invalid pinned."))?;
    let field = |name: &str| require_string(object.get(name), name, IDENTIFIER_LIMIT).map_err(failure);
    let agent_id = field("agentId")?;
    let task_id = match object.get("taskId") {
        None => Value::Null,
        Some(_) => json!(field("taskId")?),
    };
    let message_id = field("messageId")?;
    Ok(json!({ "agentId": agent_id, "taskId": task_id, "messageId": message_id, "pinned": object["pinned"] }))
}

/// `parseAgentId` (the payload is the agent id).
fn host_agent_id(payload: &Value) -> Result<String, AgentError> {
    codebot_agent_host::request::agent_id(payload)
}

/// `parseCancelAgentWait` (the host's is private: `codebot_agent_host::waits`).
fn parse_cancel_wait(payload: &Value) -> Outcome<(String, String)> {
    use codebot_agent_host::contracts::IDENTIFIER_LIMIT;
    use codebot_agent_host::request::require_string;
    let refused = || Failure::invalid("Invalid wait cancellation request.");
    let object = payload.as_object().ok_or_else(refused)?;
    let field = |name: &str| require_string(object.get(name), name, IDENTIFIER_LIMIT).map_err(failure);
    Ok((field("agentId")?, field("waitId")?))
}

/// `encodeURIComponent`.
fn encode_uri_component(text: &str) -> String {
    let mut encoded = String::with_capacity(text.len());
    for byte in text.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'!' | b'~' | b'*' | b'\'' | b'(' | b')' => {
                encoded.push(byte as char)
            }
            _ => encoded.push_str(&format!("%{byte:02X}")),
        }
    }
    encoded
}

/// [`answer`] as the bridge answers a call: `None` for the local server (the group's own handler answers it).
pub async fn call(services: AppServices, method: String, params: Value) -> Option<Result<Value, RpcError>> {
    let outcome = tokio::task::spawn_blocking(move || answer(&services, &method, &params)).await;
    match outcome {
        Ok(answer) => answer.map(|outcome| outcome.map_err(Failure::into_rpc)),
        Err(error) => Some(Err(RpcError::internal(format!("The remote agent task failed: {error}")))),
    }
}

/// The handler of a scoped `agent` channel with its remote branch: a call for another server is answered here
/// ([`call`]), every other call goes to `local`, the agent host's own handler (`Registry::handler`).
pub fn wrapped(
    services: AppServices,
    local: codebot_bridge::server::Handler,
) -> impl Fn(codebot_bridge::server::Call) -> BoxedCall + Send + Sync + 'static {
    move |call| {
        let (services, local) = (services.clone(), Arc::clone(&local));
        Box::pin(async move {
            match self::call(services, call.method.clone(), call.params.clone()).await {
                Some(answer) => answer,
                None => local(call).await,
            }
        })
    }
}

type BoxedCall = std::pin::Pin<Box<dyn std::future::Future<Output = codebot_bridge::server::CallResult> + Send>>;

// ---- request bodies ------------------------------------------------------------------------------------------------

/// The object that `parseSidebarFolderAction` gives (the payload is already accepted): the action's own fields only,
/// in the same form.
fn folder_action(payload: &Value) -> Value {
    let field = |name: &str| payload.get(name).cloned().unwrap_or(Value::Null);
    let mut action = Map::new();
    let kind = payload["type"].as_str().unwrap_or_default();
    action.insert("type".to_owned(), json!(kind));
    let mut copy = |name: &str| {
        action.insert(name.to_owned(), field(name));
    };
    match kind {
        "nest" => ["sectionId", "parentId", "beforeSectionId"].into_iter().for_each(&mut copy),
        "create" => {
            copy("name");
            for optional in ["agentId", "parentId"] {
                if payload.get(optional).is_some() {
                    copy(optional);
                }
            }
        }
        "rename" => ["sectionId", "name"].into_iter().for_each(&mut copy),
        "delete" => copy("sectionId"),
        "move" => {
            ["sectionId", "direction"].into_iter().for_each(&mut copy);
            if payload.get("steps").is_some() {
                copy("steps");
            }
        }
        "assign" => ["agentId", "sectionId"].into_iter().for_each(&mut copy),
        "move-agent" => ["agentId", "sectionId", "beforeAgentId"].into_iter().for_each(&mut copy),
        _ => {}
    }
    Value::Object(action)
}

// ---- answer decoders -----------------------------------------------------------------------------------------------

type Decoded = Result<Value, String>;

/// `guardedDecoder(guard, label)` and the plain `if (!isX(value)) throw` decoders: the answer itself when accepted.
fn guarded(value: &Value, accepted: bool, message: &str) -> Decoded {
    if accepted { Ok(value.clone()) } else { Err(message.to_owned()) }
}

/// `decodeSidebarLayoutSnapshot`.
fn decode_sidebar_layout(value: &Value) -> Decoded {
    guarded(value, is_sidebar_layout_snapshot(Some(value)), "Invalid sidebar layout response.")
}

/// `isSidebarPin`: only `kind` and `id`; `kind` is `agent` or `channel`; `id` an identifier.
fn is_sidebar_pin(value: &Value) -> bool {
    value.as_object().is_some_and(|pin| {
        pin.keys().all(|key| key == "kind" || key == "id")
            && matches!(pin.get("kind").and_then(Value::as_str), Some("agent" | "channel"))
            && is_identifier(pin.get("id"))
    })
}

/// `SIDEBAR_PIN_LIMIT`.
const SIDEBAR_PIN_LIMIT: usize = 1000;

/// `isSidebarPinsSnapshot`: at most 1000 different pins and `updatedAt` (null, or a date of 1 to 64 units).
fn is_sidebar_pins_snapshot(value: &Value) -> bool {
    let Some(snapshot) = value.as_object() else { return false };
    let pins_ok = snapshot.get("items").and_then(Value::as_array).is_some_and(|items| {
        let keys: std::collections::HashSet<String> =
            items.iter().map(|pin| format!("{}:{}", pin["kind"].as_str().unwrap_or(""), pin["id"])).collect();
        items.len() <= SIDEBAR_PIN_LIMIT && items.iter().all(is_sidebar_pin) && keys.len() == items.len()
    });
    let updated = snapshot.get("updatedAt");
    pins_ok && (updated == Some(&Value::Null) || is_hidden_at(updated))
}

/// `decodeSidebarPinsFromHost`.
fn decode_sidebar_pins(value: &Value) -> Decoded {
    guarded(value, is_sidebar_pins_snapshot(value), "Invalid pinned chats response.")
}

/// A snapshot of the places of projects and folders: `{ placements, updatedAt }`.
fn decode_sidebar_placements(value: &Value) -> Decoded {
    let ok = value.as_object().is_some_and(|snapshot| {
        snapshot.len() == 2
            && snapshot.get("placements").is_some_and(|places| {
                codebot_agent_host::admin::sidebar_placements::parse_set_sidebar_placements_input(&json!({ "placements": places }))
                    .is_ok()
            })
            && (snapshot.get("updatedAt") == Some(&Value::Null) || is_hidden_at(snapshot.get("updatedAt")))
    });
    guarded(value, ok, "Invalid sidebar places response.")
}

/// A snapshot of the archived agents and channels: `{ agents, channels, updatedAt }`.
fn decode_sidebar_archive(value: &Value) -> Decoded {
    guarded(value, codebot_agent_host::admin::sidebar_archive::is_snapshot(value), "Invalid sidebar archive response.")
}

/// `isHiddenAgentsSnapshot`: at most `INPUT_LIMITS.agents` agents, each `{ agentId, hiddenAt }` once.
fn is_hidden_agents_snapshot(value: &Value) -> bool {
    value.get("agents").and_then(Value::as_array).is_some_and(|agents| {
        let ids: std::collections::HashSet<String> = agents.iter().map(|agent| agent["agentId"].to_string()).collect();
        value.is_object()
            && agents.len() <= AGENTS_LIMIT
            && agents.iter().all(|agent| {
                agent.as_object().is_some_and(|hidden| {
                    hidden.keys().all(|key| key == "agentId" || key == "hiddenAt")
                        && is_identifier(hidden.get("agentId"))
                        && is_hidden_at(hidden.get("hiddenAt"))
                })
            })
            && ids.len() == agents.len()
    })
}

/// `decodeHiddenAgentsFromHost`.
fn decode_hidden_agents(value: &Value) -> Decoded {
    guarded(value, is_hidden_agents_snapshot(value), "Invalid hidden agents response.")
}

/// `decodeVoid` (`emptyDecoder`): no answer, or `null`.
fn decode_void(value: &Value) -> Decoded {
    if value.is_null() { Ok(Value::Null) } else { Err("The remote server returned data.".to_owned()) }
}

/// `acceptEmpty` (and `() => undefined`): any answer, given as nothing.
fn accept_empty(_: &Value) -> Decoded {
    Ok(Value::Null)
}

/// `isAgentWait`.
fn is_agent_wait(value: &Value) -> bool {
    use codebot_agent_host::contracts::is_bounded_string;
    let nullable_id = |field: &str| value.get(field) == Some(&Value::Null) || is_identifier(value.get(field));
    value.is_object()
        && is_identifier(value.get("id"))
        && is_identifier(value.get("agentId"))
        && is_bounded_string(value.get("note"), 500)
        && is_identifier(value.get("requestMessageId"))
        && is_bounded_string(value.get("requestText"), 100_000)
        && nullable_id("routineId")
        && is_bounded_string(value.get("createdAt"), 160)
        && (value.get("wokenAt") == Some(&Value::Null) || is_bounded_string(value.get("wokenAt"), 160))
        && nullable_id("wakeDeliveryId")
}

/// `decodeAgentWaitsResponse` (`isAgentWaitsSnapshot`, at most `INPUT_LIMITS.agentWaits` 20).
fn decode_agent_waits(value: &Value) -> Decoded {
    let accepted = value.is_object()
        && is_identifier(value.get("agentId"))
        && value.get("waits").and_then(Value::as_array).is_some_and(|waits| waits.len() <= 20 && waits.iter().all(is_agent_wait));
    if accepted { Ok(value.clone()) } else { Err("Invalid agent waits.".to_owned()) }
}

/// `isConversationReadState` and the task id of `isAgentTaskReadState`.
fn is_task_read_state(value: &Value) -> bool {
    let nullable_id = |field: &str| value.get(field) == Some(&Value::Null) || is_identifier(value.get(field));
    value.is_object()
        && is_identifier(value.get("taskId"))
        && value.get("unreadCount").and_then(Value::as_f64).is_some_and(|count| count.fract() == 0.0 && count >= 0.0)
        && nullable_id("firstUnreadMessageId")
        && nullable_id("throughMessageId")
}

/// `decodeRemoteTaskReadState`.
fn decode_task_read_state(value: &Value) -> Decoded {
    guarded(value, is_task_read_state(value), "Invalid remote thread read state.")
}

/// `decodeRemoteTaskReadStates`: the `reads` list of the answer.
fn decode_task_read_states(value: &Value) -> Decoded {
    let Some(record) = value.as_object() else { return Err("Invalid remote thread reads.".to_owned()) };
    match record.get("reads").and_then(Value::as_array) {
        Some(reads) if reads.iter().all(is_task_read_state) => Ok(Value::Array(reads.clone())),
        _ => Err("Invalid remote thread read states.".to_owned()),
    }
}

/// `isConversationMessageSender`.
fn is_sender(value: &Value) -> bool {
    codebot_agent_host::mailbox::state::is_conversation_message_sender(value)
}

/// `isMessagePinner`.
fn is_message_pinner(value: &Value) -> bool {
    match value.get("kind").and_then(Value::as_str) {
        _ if !value.is_object() => false,
        Some("agent") => is_identifier(value.get("agentId")),
        Some("person") => value.get("sender").is_some_and(|sender| sender.is_null() || is_sender(sender)),
        _ => false,
    }
}

/// `isPinnedMessage`.
fn is_pinned_message(value: &Value) -> bool {
    use codebot_agent_host::contracts::is_bounded_string;
    let nullable_id = |field: &str| value.get(field) == Some(&Value::Null) || is_identifier(value.get(field));
    value.is_object()
        && is_identifier(value.get("messageId"))
        && nullable_id("taskId")
        && (value.get("threadTitle") == Some(&Value::Null) || is_bounded_string(value.get("threadTitle"), 120))
        && is_bounded_string(value.get("pinnedAt"), 160)
        && value.get("pinnedBy").is_some_and(is_message_pinner)
        && matches!(value.get("author").and_then(Value::as_str), Some("user" | "agent"))
        && value.get("sender").is_some_and(|sender| sender.is_null() || is_sender(sender))
        && nullable_id("senderAgentId")
        && is_bounded_string(value.get("createdAt"), 160)
        && is_bounded_string(value.get("text"), 1_000)
}

/// `decodeMessagePinsResponse` (`isPinnedMessagesSnapshot`, at most `MESSAGE_PINS_LIST_LIMIT` 200 pins).
fn decode_message_pins(value: &Value) -> Decoded {
    let accepted = value.is_object()
        && is_identifier(value.get("agentId"))
        && value.get("pins").and_then(Value::as_array).is_some_and(|pins| pins.len() <= 200 && pins.iter().all(is_pinned_message));
    if accepted { Ok(value.clone()) } else { Err("Invalid pinned messages.".to_owned()) }
}

/// `isRequestId`: any number, or an identifier.
fn is_request_id(value: Option<&Value>) -> bool {
    value.is_some_and(Value::is_number) || is_identifier(value)
}

/// `isAgentApproval` (with `isAgentApprovalPermissions`).
fn is_agent_approval(value: &Value) -> bool {
    use codebot_agent_host::contracts::is_bounded_string;
    let nullable = |field: &str, limit: usize| {
        value.get(field) == Some(&Value::Null) || is_bounded_string(value.get(field), limit)
    };
    let paths = |list: Option<&Value>| {
        list.and_then(Value::as_array)
            .is_some_and(|paths| paths.len() <= AGENTS_LIMIT && paths.iter().all(|path| is_bounded_string(Some(path), 4_096)))
    };
    let permissions = value.get("permissions").is_some_and(|permissions| {
        permissions.is_null()
            || (permissions.is_object()
                && permissions.get("fileSystem").is_some_and(|files| {
                    files.is_object() && paths(files.get("read")) && paths(files.get("write"))
                })
                && permissions.get("network").is_some_and(Value::is_boolean))
    });
    value.is_object()
        && is_request_id(value.get("requestId"))
        && is_identifier(value.get("agentId"))
        && is_identifier(value.get("threadId"))
        && is_identifier(value.get("turnId"))
        && matches!(value.get("kind").and_then(Value::as_str), Some("command" | "file-change" | "permissions"))
        && nullable("command", 100_000)
        && nullable("cwd", 4_096)
        && nullable("reason", 100_000)
        && nullable("grantRoot", 4_096)
        && permissions
}

/// `decodePendingApprovalResponse`: the `approval` of the answer.
fn decode_pending_approval(value: &Value) -> Decoded {
    match value.get("approval") {
        Some(approval) if value.is_object() && is_agent_approval(approval) => Ok(approval.clone()),
        _ => Err("Invalid pending approval.".to_owned()),
    }
}

/// `isRuntimePromptQuestion`.
fn is_runtime_prompt_question(value: &Value) -> bool {
    use codebot_agent_host::contracts::is_bounded_string;
    let optional = |field: &str, check: &dyn Fn(Option<&Value>) -> bool| value.get(field).is_none() || check(value.get(field));
    let options = value.get("options").is_some_and(|options| {
        options.is_null()
            || options.as_array().is_some_and(|options| {
                options.len() <= 5
                    && options.iter().all(|option| {
                        option.is_object()
                            && is_bounded_string(option.get("label"), 120)
                            && is_bounded_string(option.get("description"), 120)
                    })
            })
    });
    value.is_object()
        && is_identifier(value.get("id"))
        && is_bounded_string(value.get("header"), 80)
        && is_bounded_string(value.get("question"), 240)
        && optional("detail", &|detail| is_bounded_string(detail, 240))
        && value.get("isSecret").is_some_and(Value::is_boolean)
        && optional("multiSelect", &|multi| multi.is_some_and(Value::is_boolean))
        && options
}

/// `isRuntimePrompt`.
fn is_runtime_prompt(value: &Value) -> bool {
    value.is_object()
        && is_request_id(value.get("requestId"))
        && is_identifier(value.get("agentId"))
        && is_identifier(value.get("threadId"))
        && is_identifier(value.get("turnId"))
        && value.get("questions").and_then(Value::as_array).is_some_and(|questions| {
            questions.len() <= 32 && questions.iter().all(is_runtime_prompt_question)
        })
        && value.get("detached").is_none_or(|detached| detached == &Value::Bool(true))
}

/// `decodePendingPromptsResponse`: the prompts of the answer that pass `isRuntimePrompt` (the others are dropped).
fn decode_pending_prompts(value: &Value) -> Decoded {
    match value.get("prompts").and_then(Value::as_array) {
        Some(prompts) if value.is_object() => Ok(prompts.iter().filter(|prompt| is_runtime_prompt(prompt)).cloned().collect()),
        _ => Err("Invalid pending prompts.".to_owned()),
    }
}

/// `decodeConversationReadState`: the three fields of `isConversationReadState`.
fn decode_conversation_read_state(value: &Value) -> Decoded {
    let nullable_id = |field: &str| value.get(field) == Some(&Value::Null) || is_identifier(value.get(field));
    let accepted = value.is_object()
        && value.get("unreadCount").and_then(Value::as_f64).is_some_and(|count| count.fract() == 0.0 && count >= 0.0)
        && nullable_id("firstUnreadMessageId")
        && nullable_id("throughMessageId");
    if !accepted {
        return Err("Invalid conversation read state.".to_owned());
    }
    Ok(json!({
        "unreadCount": value["unreadCount"],
        "firstUnreadMessageId": value["firstUnreadMessageId"],
        "throughMessageId": value["throughMessageId"],
    }))
}

/// `integerInRange(value, minimum, maximum)`.
fn integer_in_range(value: Option<&Value>, minimum: f64, maximum: f64) -> bool {
    value.and_then(Value::as_f64).is_some_and(|number| number.fract() == 0.0 && (minimum..=maximum).contains(&number))
}

/// `isBackgroundProcess`.
fn is_background_process(value: &Value) -> bool {
    value.is_object()
        && is_identifier(value.get("id"))
        && integer_in_range(value.get("pid"), 1.0, 9_007_199_254_740_991.0)
        && value.get("command").is_some_and(Value::is_string)
        && value.get("startedAt").is_some_and(Value::is_number)
        && value.get("ports").and_then(Value::as_array).is_some_and(|ports| {
            ports.iter().all(|port| integer_in_range(Some(port), 1.0, 65_535.0))
        })
        && value.get("agentId").is_some_and(|agent| agent.is_null() || is_identifier(Some(agent)))
}

/// `decodeBackgroundProcessesResponse`: the `processes` of the answer (`null` when the host cannot list them).
fn decode_background_processes(value: &Value) -> Decoded {
    let refused = || "Invalid programs.".to_owned();
    if !value.is_object() {
        return Err(refused());
    }
    match value.get("processes") {
        Some(Value::Null) => Ok(Value::Null),
        Some(Value::Array(processes)) if processes.iter().all(is_background_process) => Ok(value["processes"].clone()),
        _ => Err(refused()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::prefs::agents::memory::MemoryServers;
    use std::sync::{Mutex, PoisonError};

    /// The app keeps one unanswered copy, so the tests that copy an agent run one after the other.
    static COPIES: Mutex<()> = Mutex::new(());

    /// Replays `crates/core/tests/fixtures/agent-remote.json` (recorded by `agent-remote-parity.test.ts` from the
    /// real `agentIpcHandlers`): each answer or error, and each call to the joined server, as TypeScript gave them.
    /// A step that [`answer`] leaves to the local path must be one that the envelope refuses there.
    #[test]
    fn the_remote_branches_do_what_the_typescript_handlers_do() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/agent-remote.json");
        let fixture: Value = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
        let mut differences = Vec::new();
        let mut steps = 0;
        for (name, case) in fixture.as_object().unwrap() {
            let calls = Arc::new(Mutex::new(Vec::new()));
            let services = AppServices::not_ready();
            services.install_servers(Arc::new(MemoryServers { remote: case["remote"].clone(), calls: Arc::clone(&calls) }));
            for (index, step) in case["steps"].as_array().unwrap().iter().enumerate() {
                steps += 1;
                let channel = step["channel"].as_str().unwrap();
                let at = format!("{name}, step {index} ({channel} {})", step["params"]);
                calls.lock().unwrap().clear();
                let params = step.get("params").cloned().unwrap_or(Value::Null);
                let answer = answer(&services, channel, &params).unwrap_or_else(|| {
                    inputs::envelope(&params).map(|_| panic!("{at}: not answered, but the envelope is accepted"))
                });
                let seen = match answer {
                    Ok(value) => json!({ "ok": value }),
                    Err(failure) => json!({ "error": failure.message, "reference": failure.reference }),
                };
                let wanted = match step.get("error") {
                    Some(error) => json!({ "error": error, "reference": step["reference"] }),
                    None => json!({ "ok": step["ok"] }),
                };
                if seen != wanted {
                    differences.push(format!("{at}: outcome\n  rust:       {seen}\n  typescript: {wanted}"));
                }
                let seen_calls = Value::Array(calls.lock().unwrap().clone());
                if seen_calls != step["calls"] {
                    differences.push(format!("{at}: calls\n  rust:       {seen_calls}\n  typescript: {}", step["calls"]));
                }
            }
        }
        assert!(steps > 40, "the fixture has {steps} steps");
        assert!(differences.is_empty(), "{} differences:\n{}", differences.len(), differences.join("\n"));
    }

    /// Every route of the module is a Team API route with a codec, and the bodies that the replay sent pass it.
    #[test]
    fn the_requests_pass_the_team_api_codecs() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/agent-remote.json");
        let fixture: Value = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
        // A feature route has its codec in `wire-schemas.json`; an old `TEAM_API_ROUTES` route (`/v1/agents/<id>/...`,
        // `/v1/prompts/respond`, `/v1/sidebar-layout`, ...) is checked by the v1 adapter of the team crate.
        let request_refused = |method: &str, path: &str, body: &Value| match codebot_team::wire::route_codec(path) {
            Some(codec) => codec.decode_request(body).err().map(|error| format!("{error}")),
            None => codebot_team::v4_adapter::V8
                .decode_request(method, path, body, &Default::default())
                .err()
                .map(|error| format!("{error:?}")),
        };
        let mut refused = Vec::new();
        let mut methods = std::collections::HashMap::new();
        for case in fixture.as_object().unwrap().values() {
            for step in case["steps"].as_array().unwrap() {
                for call in step["calls"].as_array().unwrap() {
                    let Some(request) = call.get("request") else { continue };
                    let path = request[1].as_str().unwrap();
                    let method = request[2]["method"].as_str().unwrap_or("GET");
                    methods.insert(path.to_owned(), method.to_owned());
                    // A request without a body (GET, DELETE) has nothing for a codec to check.
                    let Some(body) = request[2].get("body").cloned() else { continue };
                    if let Some(error) = request_refused(method, path, &body) {
                        refused.push(format!("{method} {path} {body}: {error}"));
                    }
                }
            }
        }
        // The answers that the replay accepts are answers that the codecs accept.
        let answers = fixture["joined servers"]["remote"]["answers"].as_object().unwrap();
        for (path, answer) in answers {
            let method = methods.get(path).map_or("POST", String::as_str);
            let error = match codebot_team::wire::route_codec(path) {
                Some(codec) => codec.decode_response(200, answer).err().map(|error| format!("{error:?}")),
                // A route that answers nothing has no body for a codec to check.
                None if answer.is_null() => None,
                None => codebot_team::v4_adapter::V8.decode_response(method, path, 200, answer).err().map(|e| format!("{e:?}")),
            };
            if let Some(error) = error {
                refused.push(format!("{path} answer: {error}"));
            }
        }
        assert!(refused.is_empty(), "{}", refused.join("\n"));
    }

    #[test]
    fn a_duplicate_request_without_an_answer_keeps_its_operation_id() {
        let _one_at_a_time = COPIES.lock().unwrap_or_else(PoisonError::into_inner);
        let calls = Arc::new(Mutex::new(Vec::new()));
        let operation = |failure: Value| {
            let failures = json!({ "/v1/agents/a1/duplicate": failure });
            let remote = json!({ "servers": [{ "id": "copies", "capabilities": [] }], "failures": failures });
            let services = AppServices::not_ready();
            services.install_servers(Arc::new(MemoryServers { remote, calls: Arc::clone(&calls) }));
            let params = json!({ "serverId": "copies", "payload": "a1" });
            answer(&services, "agent:duplicate", &params).expect("a joined server").expect_err("a failure");
            calls.lock().unwrap().last().unwrap()["request"][2]["body"]["operationId"].as_str().unwrap().to_owned()
        };
        let lost = operation(json!({ "message": "The connection ended." }));
        let refused = operation(json!({ "message": "The agent works.", "status": 409, "code": "conflict" }));
        let new = operation(json!({ "message": "The connection ended." }));
        assert_eq!(refused, lost);
        assert_ne!(new, refused);
    }

    #[test]
    fn the_picture_of_an_agent_and_of_a_group_chat_reaches_the_joined_computer() {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let services = AppServices::not_ready();
        let remote = json!({
            "servers": [{ "id": "team", "capabilities": ["channel-picture-v1"] }, { "id": "old", "capabilities": [] }],
            "answers": { "/v1/agents/a1/avatar": { "id": "a1" }, "/v1/channels/image": { "id": "c1" } },
        });
        services.install_servers(Arc::new(MemoryServers { remote, calls: Arc::clone(&calls) }));
        let ask = |channel: &str, server: &str, payload: Value| {
            answer(&services, channel, &json!({ "serverId": server, "payload": payload })).expect("a remote branch")
        };
        let png = json!({ "mimeType": "image/png", "bytes": [137, 80, 78, 71, 13, 10, 26, 10, 0, 0, 0, 0] });

        let agent = ask("agent:set-avatar", "team", json!({ "agentId": "a1", "image": png }));
        assert_eq!(agent.expect("an agent")["id"], "a1");
        ask("agent:channels:set-image", "team", json!({ "channelId": "c1", "image": null })).expect("removed");
        assert!(ask("agent:channels:set-image", "old", json!({ "channelId": "c1", "image": png })).is_err());
        assert_eq!(
            *calls.lock().unwrap(),
            vec![
                json!({ "setPicture": ["team", "/v1/agents/a1/avatar", [], "image/png"] }),
                json!({ "setPicture": ["team", "/v1/channels/image", [["channelId", "c1"]], null] }),
            ]
        );
    }

    #[test]
    fn an_agent_of_a_joined_computer_keeps_its_colors_after_a_new_picture_and_in_a_copy() {
        let _one_at_a_time = COPIES.lock().unwrap_or_else(PoisonError::into_inner);
        let services = AppServices::not_ready();
        let colors = |color: &str| json!({ "agents": [{ "agentId": "a1", "color": color }, { "agentId": "a2", "color": color }] });
        let remote = json!({
            "servers": [{ "id": "team", "capabilities": ["agent-colors-v1", "chat-colors-v1"] }],
            "answers": {
                "/v1/agents/a1/avatar": { "id": "a1" },
                "/v1/agents/a1/duplicate": { "agent": { "id": "a2" }, "layout": {} },
                "/v1/agent-colors": colors("#3366cc"),
                "/v1/chat-colors": colors("#cc6633"),
            },
        });
        services.install_servers(Arc::new(MemoryServers { remote, calls: Arc::default() }));
        let ask = |channel: &str, payload: Value| {
            let params = json!({ "serverId": "team", "payload": payload });
            answer(&services, channel, &params).expect("a remote branch").expect("an answer")
        };
        let pictured = ask("agent:set-avatar", json!({ "agentId": "a1", "image": null }));
        let copy = ask("agent:duplicate", json!("a1"));
        for agent in [&pictured, &copy["agent"]] {
            assert_eq!((&agent["avatarColor"], &agent["chatColor"]), (&json!("#3366cc"), &json!("#cc6633")), "{agent}");
        }
    }

    #[test]
    fn a_question_on_the_side_gives_the_text_of_the_answer() {
        let asked = |answered: Value| {
            let services = AppServices::not_ready();
            let remote = json!({
                "servers": [{ "id": "team", "capabilities": ["side-question-v1"] }],
                "answers": { "/v1/side-questions/ask": answered },
            });
            services.install_servers(Arc::new(MemoryServers { remote, calls: Arc::default() }));
            let payload = json!({ "agentId": "a1", "question": "Which color?", "earlier": [] });
            answer(&services, "agent:ask-side-question", &json!({ "serverId": "team", "payload": payload })).expect("a remote branch")
        };
        assert_eq!(asked(json!({ "answer": "blue" })).unwrap_or_else(|failure| panic!("{}", failure.message)), "blue");
        assert!(asked(json!({ "answer": 5 })).is_err());
    }

    #[test]
    fn the_checker_of_an_agent_reaches_the_joined_computer() {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let list = json!({ "checkers": [] });
        let paths = ["list", "start", "control"].map(|name| format!("/v1/agent-checkers/{name}"));
        let answers: Value = paths.iter().map(|path| (path.clone(), list.clone())).collect::<serde_json::Map<_, _>>().into();
        let remote = json!({
            "servers": [{ "id": "team", "capabilities": ["agent-checker-v1"] }, { "id": "old", "capabilities": [] }],
            "answers": answers,
        });
        let services = AppServices::not_ready();
        services.install_servers(Arc::new(MemoryServers { remote, calls: Arc::clone(&calls) }));
        let ask = |channel: &str, server: &str, payload: &Value| {
            answer(&services, channel, &json!({ "serverId": server, "payload": payload })).expect("a remote branch")
        };
        let asked = [
            ("agent:checker:list", json!({ "agentId": "a1" })),
            ("agent:checker:start", json!({ "agentId": "a1", "message": "Look again", "intervalMinutes": 5, "onDone": true })),
            ("agent:checker:control", json!({ "agentId": "a1", "checkerId": "c1", "action": "pause" })),
        ];
        for (channel, payload) in &asked {
            assert_eq!(ask(channel, "team", payload).unwrap_or_else(|failure| panic!("{channel}: {}", failure.message)), list);
            assert!(ask(channel, "old", payload).is_err(), "{channel}");
        }
        let sent: Vec<(Value, Value)> =
            calls.lock().unwrap().iter().map(|call| (call["request"][1].clone(), call["request"][2]["body"].clone())).collect();
        let expected: Vec<(Value, Value)> =
            asked.iter().zip(&paths).map(|((_, payload), path)| (json!(path), payload.clone())).collect();
        assert_eq!(sent, expected);
    }

    #[test]
    fn going_back_in_a_chat_reaches_the_joined_computer() {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let state = json!({ "offer": { "laterMessages": 2, "stoppingHelpers": 0, "working": false, "pausesWork": false }, "undo": null });
        let done = json!({ "rewindId": "r1", "messageCount": 3 });
        let remote = json!({
            "servers": [{ "id": "team", "capabilities": ["chat-rewind-v1"] }, { "id": "old", "capabilities": [] }],
            "answers": { "/v1/chat-rewind/read": state.clone(), "/v1/chat-rewind/run": done.clone(), "/v1/chat-rewind/undo": {} },
        });
        let services = AppServices::not_ready();
        services.install_servers(Arc::new(MemoryServers { remote, calls: Arc::clone(&calls) }));
        let ask = |channel: &str, server: &str, payload: &Value| {
            answer(&services, channel, &json!({ "serverId": server, "payload": payload })).expect("a remote branch")
        };
        let place = json!({ "agentId": "a1", "messageId": "m1" });
        let undo = json!({ "agentId": "a1", "rewindId": "r1" });
        let good = |channel: &str, payload: &Value| ask(channel, "team", payload).unwrap_or_else(|failure| panic!("{}", failure.message));
        assert_eq!(good("agent:read-chat-rewind", &place), state);
        assert_eq!(good("agent:rewind-chat", &place), done);
        assert_eq!(good("agent:undo-chat-rewind", &undo), Value::Null);
        let sent: Vec<Value> = calls.lock().unwrap().iter().map(|call| call["request"][2]["body"].clone()).collect();
        assert_eq!(sent, [place.clone(), place.clone(), undo.clone()]);
        let older = ask("agent:read-chat-rewind", "old", &place).unwrap_or_else(|failure| panic!("{}", failure.message));
        assert_eq!(older, json!({ "offer": null, "undo": null }));
        assert!(ask("agent:rewind-chat", "old", &place).is_err());
        assert!(ask("agent:undo-chat-rewind", "old", &undo).is_err());
        assert_eq!(calls.lock().unwrap().len(), 3);
    }

    #[test]
    fn the_folder_action_keeps_only_the_fields_of_its_type() {
        let action = folder_action(&json!({ "type": "create", "name": "N", "parentId": "p", "x": 1 }));
        assert_eq!(action, json!({ "type": "create", "name": "N", "parentId": "p" }));
        let action = folder_action(&json!({ "type": "move", "sectionId": "s", "direction": "up", "steps": 2 }));
        assert_eq!(action, json!({ "type": "move", "sectionId": "s", "direction": "up", "steps": 2 }));
        let action = folder_action(&json!({ "type": "assign", "agentId": "a", "sectionId": null, "name": "x" }));
        assert_eq!(action, json!({ "type": "assign", "agentId": "a", "sectionId": null }));
    }

    #[test]
    fn the_decoders_refuse_what_the_contract_guards_refuse() {
        let pins = json!({ "items": [{ "kind": "agent", "id": "a1" }], "updatedAt": null });
        assert!(decode_sidebar_pins(&pins).is_ok());
        let twice = json!({ "items": [{ "kind": "agent", "id": "a1" }, { "kind": "agent", "id": "a1" }], "updatedAt": null });
        assert!(decode_sidebar_pins(&twice).is_err());
        let extra = json!({ "items": [{ "kind": "agent", "id": "a1", "x": 1 }], "updatedAt": null });
        assert!(decode_sidebar_pins(&extra).is_err());
        assert!(decode_sidebar_pins(&json!({ "items": [], "updatedAt": "nope" })).is_err());
        let hidden = json!({ "agents": [{ "agentId": "a1", "hiddenAt": "2026-01-01T00:00:00Z" }] });
        assert!(decode_hidden_agents(&hidden).is_ok());
        assert!(decode_hidden_agents(&json!({ "agents": [{ "agentId": "a1" }] })).is_err());
    }
}
