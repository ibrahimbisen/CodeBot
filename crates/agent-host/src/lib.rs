//! The agent service of an app with no TypeScript main process (the Tauri app).
//!
//! It answers the `agent` IPC group (`IPC_ENDPOINTS.agent` in `packages/contracts/src/ipc-endpoints.ts`, 91 requests
//! and the event `agent:event`) and `background-processes:*` with the results, errors, events, order and stored data of
//! `AgentService` (`src/backend/agent-service.ts`) behind `src/main/ipc/agent-handlers.ts`. The runtime engines of
//! `codebot_runtime` run unchanged; [`ports`] answers their port calls in process.
//!
//! Each channel module exports `METHODS` (the channels it registers) and `register`. The Tauri shell passes a renderer
//! call to the core only when [`renderer_may_call`] names it, so a channel is listed only once its handler exists.
//!
//! Other channel groups reach the host through the shared `AgentService` trait ([`service`]).
//!
//! Owners (the split is in `69bec9a41:docs/rust-migration/status/agent-host.md`): RT-WIRE3 (lead: [`host`], [`error`],
//! [`request`], [`texts`], [`service`], [`conversation`], [`delivery`], [`attention`], [`background_processes`],
//! [`ports`]); AGENT-STORE (the agent store, [`lifecycle`], [`profile`]); AGENT-PROV (the provider runtime,
//! [`status`]); REV-THREADS, with AGENT-STORE while it is away ([`threads`], [`channels`], [`reads`], [`admin`],
//! [`identity`], [`files`], `ports::threads`).
pub mod access_end;
pub mod external_tools;
pub mod admin;
pub mod analytics; // RT-WIRE3-B
pub mod skill_learning; // GAPS2
pub mod skill_suggestion; // GAPS2
pub mod slash_commands;
pub mod slash_sessions;
pub mod codex_commands;
pub mod session_settings;
pub mod agent_thread;
pub mod attachment_previews;
pub mod attention;
pub mod background_processes;
pub mod captured_steps;
pub mod checkers;
pub mod channels;
pub mod channel_compact;
pub mod queue_steer;
pub mod notification_text;
pub mod reply_notifications;
pub mod client_ports;
pub mod client_reader;
pub mod compaction;
pub mod compaction_expiry;
pub mod contracts;
pub mod conversation;
pub mod custom_endpoints;
pub mod cut_turns;
pub mod deltas;
pub mod delivery;
pub mod delivery_ports;
pub mod claude_settings;
pub mod dev_servers;
pub mod plan_mode;
pub mod engine_routes;
pub mod engines;
pub mod error;
pub mod file_history;
pub mod files;
pub mod home_skills;
pub mod goals;
pub mod host;
pub mod identity;
pub mod held_sessions;
pub mod idle_sessions;
pub mod images;
pub mod instructions;
pub mod lifecycle;
#[cfg(any(target_os = "linux", test))]
pub mod listeners;
// VOICE-B: `#liveVoiceRelayed` and its port `hooks.liveVoiceRelayed`.
pub mod live_voice;
pub mod local_scripts;
pub mod agent_processes;
pub mod member_files;
pub mod member_rules;
pub mod memories;
pub mod memory_review;
pub mod messaging_threads;
pub mod peers;
pub mod people;
pub mod pins;
// STORAGE-3: the channel and workflow file sources of the storage scan.
pub mod storage_files;
pub mod transfer_parts;
pub mod mailbox;
pub mod ports;
pub mod profile;
pub mod live_activity;
pub mod push_notifications;
pub mod project_scripts;
pub mod providers;
pub mod reads;
pub mod channel_routines;
pub mod restart_resume;
pub mod rewind;
pub mod routine_crud;
pub mod routine_flows;
pub mod routines;
pub mod request;
pub mod service;
pub mod service_hooks;
pub mod service_parts;
pub mod startup;
pub mod status;
pub mod step_details;
pub mod store;
#[cfg(all(test, unix))]
#[path = "../../bridge/tests/support/executable.rs"]
mod test_executable;
pub mod texts;
pub mod threads;
pub mod tools;
pub mod turns;
pub mod turn_origins;
pub mod usage_handoff;
pub mod subagent_control;
pub mod usage_limits;
pub mod usage_collect;
pub mod waits;
pub mod workspace_files;

pub use host::{AgentHost, AgentHostConfig};

use codebot_bridge::server::Registry;
use std::sync::Arc;

/// The app events that the host sends to the renderer.
pub const RENDERER_EVENTS: &[&str] = &[host::AGENT_EVENT];

/// The modules of the `agent` group (`IPC_ENDPOINTS.agent`).
const AGENT_MODULES: &[&[&str]] = &[
    status::METHODS,
    lifecycle::METHODS,
    conversation::METHODS,
    delivery::METHODS,
    attention::METHODS,
    profile::METHODS,
    threads::METHODS,
    channels::METHODS,
    waits::METHODS,
    pins::METHODS,
    reads::METHODS,
    admin::METHODS,
    mailbox::channels::METHODS,
    analytics::METHODS, // RT-WIRE3-B
    skill_suggestion::METHODS, // GAPS2
    session_settings::METHODS,
    channel_compact::METHODS,
    queue_steer::METHODS,
    goals::METHODS,
    checkers::METHODS,
    subagent_control::METHODS,
    peers::METHODS,
];

/// Every app channel that the host answers.
pub fn renderer_methods() -> impl Iterator<Item = &'static str> {
    agent_methods().chain(background_process_methods())
}

/// The channels of the `agent` group that the host answers (the core's `channels::agent` lists them).
pub fn agent_methods() -> impl Iterator<Item = &'static str> {
    AGENT_MODULES.iter().flat_map(|methods| methods.iter().copied())
}

/// The channels of the `backgroundProcesses` group that the host answers (the core's `channels::background_processes`).
pub fn background_process_methods() -> impl Iterator<Item = &'static str> {
    background_processes::METHODS.iter().copied()
}

/// True when the host answers the app channel `method` (the Tauri shell's allow-list).
pub fn renderer_may_call(method: &str) -> bool {
    renderer_methods().any(|name| name == method)
}

/// True when `event` is an app event of the host.
pub fn renderer_may_receive(event: &str) -> bool {
    RENDERER_EVENTS.contains(&event)
}

/// The setup of a new host, in the order of the `AgentService` constructor: each part connects to the others (the agent
/// store gives its thread identity to the conversation runtime, ...), registers its answers to the engines' ports
/// (`host.ports().answer(..)`), and adds its stages of `#emit` in the TypeScript order (`#emit` of agent-service.ts:
/// before: restart activity, usage pools, live voice, the steer after a turn start, the browser's running turns;
/// intercept: channels, messaging, tasks; after: provider status, slash commands). A part adds its line here.
pub(crate) fn install_parts(host: &Arc<AgentHost>) {
    host.conversation().set_identity(Arc::clone(host.unstarted_store()) as Arc<dyn conversation::ThreadIdentity>);
    let ports = host.ports();
    ports.set_serial("turns");
    // The engines that send snapshot copies: the turn loop (as in Electron) and, with no TypeScript side, the drain
    // scheduler, boot recovery and the thread lifecycle, whose TypeScript code changed the live snapshots itself.
    for scope in ["turns", "drain", "boot", "threads"] {
        ports.set_live_snapshots(scope, Arc::new(conversation::HostLiveSnapshots::new(host)));
        ports.take_copies(scope, &["conversation.emitConversation"]);
    }
    // The engines' `conversation.*` ports (the turn loop here; AGENT-ENGINES adds drain, boot and threads).
    conversation::ports::register_ports(host, turns::SCOPE);
    file_history::register_ports(host, turns::SCOPE);
    // The `store.database.*` reads of the turn loop (`readActiveTurnId`, ...), as for the other scopes.
    ports::database::register_ports(host, turns::SCOPE);
    // The `providers.*` ports and the account hooks of the turn loop (`mayFailOver`, `backupReadyAt`, ...).
    providers::register_ports(host, turns::SCOPE);
    service_hooks::register_ports(host, turns::SCOPE);
    instructions::register_ports(host, turns::SCOPE);
    host.usage_limits().start(host);
    usage_limits::register_ports(host, turns::SCOPE);
    host.compaction().start(host);
    compaction::register_ports(host, turns::SCOPE);
    client_ports::register_ports(host, turns::SCOPE);
    deltas::register_ports(host, turns::SCOPE);
    images::register_ports(host, turns::SCOPE);
    usage_collect::register_ports(host, turns::SCOPE);
    // `AgentMemories.#stateChanged`: a memory change unloads the agent's provider threads (REV-BD).
    memories::install(host);
    memories::register_ports(host, turns::SCOPE);
    // `hooks.bindClient`: each new provider client gets its reader.
    host.providers().set_bind_client(Box::new(client_reader::bind));
    // `#slashCommands`: the reports of the provider sessions, `threadBound` and the Claude probe on a new CLI version.
    slash_commands::install(host);
    // The provider requests of the readers (`CodeBotToolRouter.handle`) and the ports of the Rust tools engine.
    tools::install(host);
    // The attention ports of the turn engine (`attention.clearForTurn`, `hasAttentionFor`, `hasAttentionForTurn`,
    // `browser.endControl`).
    attention::register_ports(host, "turns");
    // The stages of `#emit` (`channels.event`, `messaging.event`, `tasks.event`), the task hook of the turn route and
    // the task, channel, lane and wait ports of the turn engine (AGENT-TASKS).
    channels::events::install(host);
    messaging_threads::install(host);
    threads::install(host);
    threads::register_ports(host, "turns");
    // The agent store's ports (`store.*`) and `hooks.listAgents` of the turn engine (AGENT-STORE).
    lifecycle::register_ports(host, turns::SCOPE);
    // `hooks.liveVoiceRelayed` of the drain scheduler (VOICE-B): the requests that live voice relayed.
    live_voice::install(host);
    live_voice::seams::install(host);
    // RT-WIRE3's answers of the delivery start (`personAccounts`, `sessionSettings`, `deliveryContent`, ...).
    delivery_ports::register_ports(host, "drain");
    // The `homeSkills.*` ports of the thread lifecycle (RT-WIRE3).
    home_skills::register_ports(host, "threads");
    // `skillLoads.skillLoadTokens` and `hooks.attachAnswerFiles` of the turn engine.
    home_skills::register_skill_load_ports(host, turns::SCOPE);
    tools::attachments::register_ports(host, turns::SCOPE);
    // The drain, boot and thread routes (their scopes and their `turns` ports).
    engine_routes::install(host);
    // MCP (AGENT-ATTN): the thread lifecycle's MCP options, its `mcpShapes.*`, `toolRuntimes.catalogCommand` and
    // `hooks.reportMcpDrops` ports (after `engine_routes`, whose log-only `reportMcpDrops` it replaces), the redactor.
    service_parts::mcp::install(host);
    memory_review::install(host);
    admin::install(host);
    // The mailbox (AGENT-MAILBOX): the app's redactor for its texts, and its `mailbox.*` and `mailboxSync.*` ports.
    mailbox::install(host);
    mailbox::ports::register_ports(host, turns::SCOPE);
    mailbox::sync::register_ports(host, turns::SCOPE);
    goals::install(host);
    checkers::install(host);
    routine_flows::install(host);
    // Last: the turn engine starts after every part has set its hooks and its `turns` ports.
    turns::install(host);
    peers::start(host);
}

/// Registers every channel of [`renderer_methods`].
pub fn register(registry: &mut Registry, host: &Arc<AgentHost>) {
    register_agent(registry, host);
    register_background_processes(registry, host);
}

/// Registers the channels of [`agent_methods`] (the core's `agent` group).
pub fn register_agent(registry: &mut Registry, host: &Arc<AgentHost>) {
    status::register(registry, host);
    lifecycle::register(registry, host);
    conversation::register(registry, host);
    delivery::register(registry, host);
    attention::register(registry, host);
    profile::register(registry, host);
    threads::register(registry, host);
    channels::register(registry, host);
    waits::register(registry, host);
    pins::register(registry, host);
    reads::register(registry, host);
    admin::register(registry, host);
    mailbox::channels::register(registry, host);
    peers::register(registry, host);
    analytics::register(registry, host); // RT-WIRE3-B
    skill_suggestion::register(registry, host); // GAPS2
    session_settings::register(registry, host);
    channel_compact::register(registry, host);
    queue_steer::register(registry, host);
    goals::register(registry, host);
    checkers::register(registry, host);
    subagent_control::register(registry, host);
}

/// Registers the channels of [`background_process_methods`] (the core's `backgroundProcesses` group).
pub fn register_background_processes(registry: &mut Registry, host: &Arc<AgentHost>) {
    background_processes::register(registry, host);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;
    use std::path::PathBuf;

    fn contract() -> String {
        let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../packages/contracts/src/ipc-endpoints.ts");
        std::fs::read_to_string(path).expect("read ipc-endpoints.ts")
    }

    /// The quoted channel names of one group block (`  <group>: {` up to the next `  },`).
    fn group_channels(contract: &str, group: &str) -> BTreeSet<String> {
        let start = contract.find(&format!("\n  {group}: {{\n")).unwrap_or_else(|| panic!("group {group}"));
        let body = &contract[start..];
        let end = body.find("\n  },\n").expect("group end");
        let mut found = BTreeSet::new();
        for piece in body[..end].split('"').skip(1).step_by(2) {
            if piece.contains(':') && !piece.contains(' ') {
                found.insert(piece.to_string());
            }
        }
        found
    }

    fn scope() -> BTreeSet<String> {
        let contract = contract();
        let mut all = group_channels(&contract, "agent");
        all.extend(group_channels(&contract, "backgroundProcesses"));
        all
    }

    #[test]
    fn the_contract_scope_is_the_agent_group_and_background_processes() {
        let scope = scope();
        assert_eq!(scope.len(), 123, "{scope:?}");
        for name in ["agent:create", "agent:event", "host:get-analytics", "agent:tasks:mark-read", "background-processes:stop"] {
            assert!(scope.contains(name), "{name}");
        }
    }

    #[test]
    fn every_listed_method_is_a_channel_of_the_scope_and_registered_once() {
        let scope = scope();
        let mut seen = BTreeSet::new();
        for method in renderer_methods() {
            assert!(scope.contains(method), "{method} is not an agent or background-processes channel");
            assert!(method != host::AGENT_EVENT, "{method} is an event");
            assert!(seen.insert(method), "{method} is listed twice");
        }
        assert!(renderer_may_receive("agent:event"));
        assert!(!renderer_may_receive("runtime:host.call"));
    }
}
