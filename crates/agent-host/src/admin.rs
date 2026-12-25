//! Sidebar layout and pins, hidden agents, notification levels, session settings.
//!
//! Owner: AGENT-STORE (REV-THREADS' part while it is away). Each channel is added to [`METHODS`] when its handler is
//! registered here (the Tauri shell passes only these names to the core).
//!
//! The sidebar layout (`SidebarLayoutStore`) and the pins (`SidebarPinStore`) are opened at their first use, as the
//! TypeScript app opens them at its start; the layout is then reconciled with the chats (`reconcileAgents` of
//! `application-services.ts`). Their changes go to the renderer with `forwardAgentEvent("local", ...)` (index.ts), not
//! through the service's `#emit`.
pub mod inputs;
pub mod js_object;
pub mod sidebar_archive;
pub mod sidebar_layout;
pub mod sidebar_pins;
pub mod sidebar_placements;

use crate::error::AgentResult;
use crate::host::AgentHost;
use crate::request::scoped_payload;
use codebot_bridge::server::Registry;
use serde_json::{Value, json};
use sidebar_archive::{OWNER_KEY as OWNER_ARCHIVE_KEY, SidebarArchiveStore};
use sidebar_layout::SidebarLayoutStore;
use sidebar_pins::{OWNER_PIN_KEY, SidebarPinStore};
use sidebar_placements::{OWNER_KEY as OWNER_PLACEMENT_KEY, SidebarPlacementStore};
use std::collections::HashSet;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

const GET_SIDEBAR_LAYOUT: &str = "agent:get-sidebar-layout";
const MUTATE_SIDEBAR_LAYOUT: &str = "agent:mutate-sidebar-layout";
const GET_SIDEBAR_PINS: &str = "agent:sidebar-pins:get";
const SET_SIDEBAR_PINS: &str = "agent:sidebar-pins:set";
const SEED_SIDEBAR_PINS: &str = "agent:sidebar-pins:seed";
const GET_SIDEBAR_PLACEMENTS: &str = "agent:sidebar-placements:get";
const SET_SIDEBAR_PLACEMENTS: &str = "agent:sidebar-placements:set";
const GET_SIDEBAR_ARCHIVE: &str = "agent:sidebar-archive:get";
const SET_SIDEBAR_ARCHIVE: &str = "agent:sidebar-archive:set";
const LIST_HIDDEN: &str = "agent:hidden:list";
const SET_HIDDEN: &str = "agent:hidden:set";
const LIST_NOTIFICATION_LEVELS: &str = "agent:notification-levels:list";
const SET_NOTIFICATION_LEVEL: &str = "agent:notification-levels:set";
/// `LOCAL_SERVER_ID`.
const LOCAL_SERVER_ID: &str = "local";

pub const METHODS: &[&str] = &[
    GET_SIDEBAR_LAYOUT,
    MUTATE_SIDEBAR_LAYOUT,
    GET_SIDEBAR_PINS,
    SET_SIDEBAR_PINS,
    SEED_SIDEBAR_PINS,
    GET_SIDEBAR_PLACEMENTS,
    SET_SIDEBAR_PLACEMENTS,
    GET_SIDEBAR_ARCHIVE,
    SET_SIDEBAR_ARCHIVE,
    LIST_HIDDEN,
    SET_HIDDEN,
    LIST_NOTIFICATION_LEVELS,
    SET_NOTIFICATION_LEVEL,
];

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The admin stores of the host, opened at their first use.
#[derive(Default)]
pub struct Admin {
    layout: Mutex<Option<SidebarLayoutStore>>,
    pins: Mutex<Option<SidebarPinStore>>,
    placements: Mutex<Option<SidebarPlacementStore>>,
    archive: Mutex<Option<SidebarArchiveStore>>,
}

/// Runs `work` with the sidebar layout (opened and reconciled at the first call). Do not call the layout again inside.
pub fn with_layout<T>(host: &AgentHost, work: impl FnOnce(&mut SidebarLayoutStore) -> AgentResult<T>) -> AgentResult<T> {
    let mut slot = lock(&host.lifecycle().admin().layout);
    if slot.is_none() {
        // `initialize()` and `reconcileAgents(sidebarChatIds())` run before index.ts adds its `changed` listener, so
        // this first change does not go to the renderer.
        let mut store = SidebarLayoutStore::open(host.user_data())?;
        let chats = crate::lifecycle::sidebar_chat_ids(host)?;
        store.reconcile_agents(&chats)?;
        *slot = Some(store);
    }
    work(slot.as_mut().expect("the sidebar layout is open"))
}

/// Runs `work` with the pins (loaded at the first call).
pub fn with_pins<T>(host: &AgentHost, work: impl FnOnce(&mut SidebarPinStore) -> AgentResult<T>) -> AgentResult<T> {
    let mut slot = lock(&host.lifecycle().admin().pins);
    if slot.is_none() {
        *slot = Some(SidebarPinStore::load(host.user_data())?);
    }
    work(slot.as_mut().expect("the pins are loaded"))
}

/// Runs `work` with the project and folder places (loaded at the first call).
pub fn with_placements<T>(host: &AgentHost, work: impl FnOnce(&mut SidebarPlacementStore) -> AgentResult<T>) -> AgentResult<T> {
    let mut slot = lock(&host.lifecycle().admin().placements);
    if slot.is_none() {
        *slot = Some(SidebarPlacementStore::load(host.user_data())?);
    }
    work(slot.as_mut().expect("the places are loaded"))
}

/// Runs `work` with the archived agents and channels (loaded at the first call).
pub fn with_archive<T>(host: &AgentHost, work: impl FnOnce(&mut SidebarArchiveStore) -> AgentResult<T>) -> AgentResult<T> {
    let mut slot = lock(&host.lifecycle().admin().archive);
    if slot.is_none() {
        *slot = Some(SidebarArchiveStore::load(host.user_data())?);
    }
    work(slot.as_mut().expect("the archive is loaded"))
}

/// The event that tells the devices of one person that the archive changed.
pub fn archive_event(saved: &Value) -> Value {
    let mut event = json!({ "type": "sidebar-archive-changed" });
    if let (Some(event), Some(saved)) = (event.as_object_mut(), saved.as_object()) {
        event.extend(saved.clone());
    }
    event
}

/// `sidebarLayout.on("changed", layout => forwardAgentEvent("local", { type: "sidebar-layout-changed", layout }))`.
fn layout_changed(host: &AgentHost, layout: &Value) {
    host.forward_agent_event(json!({ "type": "sidebar-layout-changed", "layout": layout }));
}

/// `sidebarLayout.mutate(action, service.sidebarChatIds())`.
pub fn mutate_sidebar_layout(host: &Arc<AgentHost>, action: &sidebar_layout::Action) -> AgentResult<Value> {
    let chats = crate::lifecycle::sidebar_chat_ids(host)?;
    let (layout, changed) = with_layout(host, |store| store.mutate(action, &chats))?;
    if changed {
        layout_changed(host, &layout);
    }
    Ok(layout)
}

/// `sidebarLayout.removeAgent(agentId)`.
pub fn remove_agent_from_layout(host: &Arc<AgentHost>, agent_id: &str) -> AgentResult<Value> {
    let (layout, changed) = with_layout(host, |store| store.remove_agent(agent_id))?;
    if changed {
        layout_changed(host, &layout);
    }
    Ok(layout)
}

/// `sidebarLayout.placeDuplicateAfter(sourceAgentId, duplicateAgentId, orderedAgentIds)`.
pub fn place_duplicate_after(
    host: &Arc<AgentHost>,
    source_agent_id: &str,
    duplicate_agent_id: &str,
    ordered_agent_ids: &[String],
) -> AgentResult<Value> {
    let (layout, changed) =
        with_layout(host, |store| store.place_duplicate_after(source_agent_id, duplicate_agent_id, ordered_agent_ids))?;
    if changed {
        layout_changed(host, &layout);
    }
    Ok(layout)
}

/// `sidebarLayout.withProfileAssignment(sectionId, ...)`, first step: the section check; gives the layout of before.
/// The steps do not hold the layout between them (TS queues the other layout writes meanwhile; the profile saves wait
/// for each other in [`crate::lifecycle::profile_save`]).
pub fn begin_profile_assignment(host: &AgentHost, section_id: Option<&str>) -> AgentResult<sidebar_layout::Layout> {
    with_layout(host, |store| store.begin_profile_assignment(section_id))
}

/// The `assign(agentId)` step of `withProfileAssignment`.
pub fn assign_profile(host: &AgentHost, agent_id: &str, section_id: Option<&str>) -> AgentResult<Value> {
    let (layout, changed) = with_layout(host, |store| store.assign_profile(agent_id, section_id))?;
    if changed {
        layout_changed(host, &layout);
    }
    Ok(layout)
}

/// The rollback of `withProfileAssignment` after its operation failed.
pub fn undo_profile_assignment(host: &AgentHost, previous: sidebar_layout::Layout) -> AgentResult<()> {
    if let Some(layout) = with_layout(host, |store| store.undo_profile_assignment(previous))? {
        layout_changed(host, &layout);
    }
    Ok(())
}

pub fn install(host: &Arc<AgentHost>) {
    let weak = Arc::downgrade(host);
    crate::engine_routes::thread_ports::set_option_source(
        host,
        "sectionTeammates",
        Arc::new(move |args: &[Value]| {
            let Some(host) = weak.upgrade() else { return Value::Null };
            let agent_id = args.first().and_then(Value::as_str).unwrap_or_default();
            section_teammates(&host, agent_id).unwrap_or_else(|error| {
                tracing::warn!(error = %error.message, "The sidebar section of an agent was not read.");
                Value::Null
            })
        }),
    );
}

fn section_teammates(host: &Arc<AgentHost>, agent_id: &str) -> AgentResult<Value> {
    let agents = crate::lifecycle::list_agents_value(host)?;
    let agents = agents.as_array().map(Vec::as_slice).unwrap_or_default();
    with_layout(host, |store| Ok(store.layout().section_teammates(agent_id, agents)))
}

/// `sidebarLayout.getSnapshot()`.
pub fn sidebar_layout_snapshot(host: &AgentHost) -> AgentResult<Value> {
    with_layout(host, |store| Ok(store.snapshot()))
}

/// The pins listener: `forwardAgentEvent("local", { type: "sidebar-pins-changed", ...snapshot("owner") })` when the
/// owner's pins changed.
fn pins_changed(host: &AgentHost, key: &str) -> AgentResult<()> {
    if key != OWNER_PIN_KEY {
        return Ok(());
    }
    let snapshot = with_pins(host, |pins| Ok(pins.snapshot(OWNER_PIN_KEY, &HashSet::new())))?;
    let mut event = serde_json::Map::new();
    event.insert("type".into(), json!("sidebar-pins-changed"));
    if let Value::Object(fields) = snapshot {
        event.extend(fields);
    }
    host.forward_agent_event(Value::Object(event));
    Ok(())
}

/// `sidebarPins.set(OWNER_PIN_KEY, items)` (`seed` when `seed`): the owner's pins.
pub fn save_owner_pins(host: &AgentHost, items: &[sidebar_pins::Pin], seed: bool) -> AgentResult<Value> {
    let none = HashSet::new();
    let changed = with_pins(host, |pins| if seed { pins.seed(OWNER_PIN_KEY, items, &none) } else { pins.set(OWNER_PIN_KEY, items, &none) })?;
    if changed {
        pins_changed(host, OWNER_PIN_KEY)?;
    }
    with_pins(host, |pins| Ok(pins.snapshot(OWNER_PIN_KEY, &none)))
}

/// `AgentService.listHiddenAgents()`: the hidden agents by `hiddenAt`, then id (`localeCompare`).
pub fn list_hidden_agents(host: &AgentHost) -> AgentResult<Value> {
    let mut hidden: Vec<(String, String)> = crate::lifecycle::list_agents(host)?
        .iter()
        .filter_map(|agent| {
            let hidden_at = agent.get("hiddenAt")?.as_str()?;
            Some((crate::store::agent::id(agent).to_string(), hidden_at.to_string()))
        })
        .collect();
    hidden.sort_by(|(left_id, left_at), (right_id, right_at)| {
        crate::files::locale_compare(left_at, right_at).then_with(|| crate::files::locale_compare(left_id, right_id))
    });
    let agents: Vec<Value> = hidden.into_iter().map(|(agent_id, hidden_at)| json!({ "agentId": agent_id, "hiddenAt": hidden_at })).collect();
    Ok(json!({ "agents": agents }))
}

/// `AgentService.setAgentHidden(input)`: `hidden-agents-changed` and `agents-changed` when it changed.
pub fn set_agent_hidden(host: &Arc<AgentHost>, input: &inputs::SetAgentHidden) -> AgentResult<Value> {
    let store = host.store()?;
    let listed = crate::lifecycle::list_agents(host)?.iter().any(|agent| crate::store::agent::id(agent) == input.agent_id);
    if !listed {
        return Err(crate::error::AgentError::new(crate::texts::text_with(
            "error.agent.unknown",
            &[("id", crate::texts::Param::Text(&input.agent_id))],
        )));
    }
    let changed = store.is_hidden(&input.agent_id) != input.hidden;
    if changed {
        let hidden_at = input.hidden.then(codebot_db::schema::now_iso);
        store.set_hidden(&input.agent_id, hidden_at.as_deref())?;
    }
    let snapshot = list_hidden_agents(host)?;
    if !changed {
        return Ok(snapshot);
    }
    host.emit(json!({ "type": "hidden-agents-changed", "agents": snapshot["agents"] }));
    crate::lifecycle::emit_agents_changed(host)?;
    Ok(snapshot)
}

/// A failure of an app service (the remote server manager, the skill service), as the IPC error shows it.
pub(crate) fn service_failure(error: codebot_app_services::ServiceError) -> crate::error::AgentError {
    let failure = crate::error::AgentError::new(error.message);
    match error.reference {
        Some(reference) => failure.with_reference(&reference),
        None => failure,
    }
}

/// `remoteServers.cachedNotificationLevels(LOCAL_SERVER_ID)`: the owner's levels of the local level store (the manager
/// of SRV1 answers the local server from its cache, with no request).
pub async fn list_notification_levels(host: &AgentHost) -> AgentResult<Value> {
    host.services().servers().notification_levels(LOCAL_SERVER_ID).await.map_err(service_failure)
}

/// `remoteServers.setAgentNotificationLevel(LOCAL_SERVER_ID, input)`: the manager's level store sends
/// `agent-notification-levels-changed` itself.
pub async fn set_notification_level(host: &AgentHost, input: &inputs::SetAgentNotificationLevel) -> AgentResult<Value> {
    let servers = host.services().servers();
    match input.until {
        Some(until) => servers.mute_agent_until(LOCAL_SERVER_ID, &input.agent_id, until).await,
        None => servers.set_agent_notification_level(LOCAL_SERVER_ID, &input.agent_id, input.level.as_deref()).await,
    }
    .map_err(service_failure)
}

/// The work of a channel on the agent thread.
type ChannelWork<T> = fn(Arc<AgentHost>, T) -> std::pin::Pin<Box<dyn std::future::Future<Output = AgentResult<Value>>>>;

/// Registers one channel: the renderer connection is kept, the payload decoded, and the work runs on the agent thread.
fn channel<T: Send + 'static>(
    registry: &mut Registry,
    host: &Arc<AgentHost>,
    method: &'static str,
    decode: fn(&Value) -> AgentResult<T>,
    work: ChannelWork<T>,
) {
    let host = Arc::clone(host);
    registry.register(method, move |call| {
        let host = Arc::clone(&host);
        async move {
            host.remember(&call);
            let payload = scoped_payload(&call.params)?;
            let input = decode(&payload)?;
            Ok(host.run(move |host| work(host, input)).await??)
        }
    });
}

pub fn register(registry: &mut Registry, host: &Arc<AgentHost>) {
    // `scopedQueryHandler`: the payload is not read.
    channel(registry, host, GET_SIDEBAR_LAYOUT, |_| Ok(()), |host, ()| {
        Box::pin(async move { with_layout(&host, |store| Ok(store.snapshot())) })
    });
    channel(registry, host, MUTATE_SIDEBAR_LAYOUT, inputs::parse_sidebar_folder_action, |host, action| {
        Box::pin(async move { mutate_sidebar_layout(&host, &action) })
    });
    channel(registry, host, GET_SIDEBAR_PINS, |_| Ok(()), |host, ()| {
        Box::pin(async move { with_pins(&host, |pins| Ok(pins.snapshot(OWNER_PIN_KEY, &HashSet::new()))) })
    });
    channel(registry, host, SET_SIDEBAR_PINS, sidebar_pins::parse_set_sidebar_pins_input, |host, items| {
        Box::pin(async move { save_owner_pins(&host, &items, false) })
    });
    channel(registry, host, SEED_SIDEBAR_PINS, sidebar_pins::parse_set_sidebar_pins_input, |host, items| {
        Box::pin(async move { save_owner_pins(&host, &items, true) })
    });
    channel(registry, host, GET_SIDEBAR_PLACEMENTS, |_| Ok(()), |host, ()| {
        Box::pin(async move { with_placements(&host, |places| Ok(places.snapshot(OWNER_PLACEMENT_KEY))) })
    });
    channel(registry, host, SET_SIDEBAR_PLACEMENTS, sidebar_placements::parse_set_sidebar_placements_input, |host, places| {
        Box::pin(async move {
            with_placements(&host, |store| {
                store.set(OWNER_PLACEMENT_KEY, places)?;
                Ok(store.snapshot(OWNER_PLACEMENT_KEY))
            })
            .inspect(|saved| {
                // The owner's phone listens under the owner's member id, not under the `owner` store key.
                if let Some(owner) = host.owner_member_id() {
                    let mut event = json!({ "type": "sidebar-placements-changed" });
                    if let (Some(event), Some(saved)) = (event.as_object_mut(), saved.as_object()) {
                        event.extend(saved.clone());
                    }
                    host.emit_event(event, Some(&owner));
                }
            })
        })
    });
    channel(registry, host, GET_SIDEBAR_ARCHIVE, |_| Ok(()), |host, ()| {
        Box::pin(async move { with_archive(&host, |archive| Ok(archive.snapshot(OWNER_ARCHIVE_KEY))) })
    });
    channel(registry, host, SET_SIDEBAR_ARCHIVE, sidebar_archive::parse_set_sidebar_archive_input, |host, changes| {
        Box::pin(async move {
            let (changed, saved) = with_archive(&host, |archive| {
                let changed = archive.apply(OWNER_ARCHIVE_KEY, &changes)?;
                Ok((changed, archive.snapshot(OWNER_ARCHIVE_KEY)))
            })?;
            // The owner's phone and other windows keep the same list (one `owner` key). Their sockets use the owner's member id.
            if changed {
                let owner = host.owner_member_id();
                host.emit_event(archive_event(&saved), Some(owner.as_deref().unwrap_or(OWNER_ARCHIVE_KEY)));
            }
            Ok(saved)
        })
    });
    channel(registry, host, LIST_HIDDEN, |_| Ok(()), |host, ()| Box::pin(async move { list_hidden_agents(&host) }));
    channel(registry, host, SET_HIDDEN, inputs::parse_set_agent_hidden, |host, input| {
        Box::pin(async move { set_agent_hidden(&host, &input) })
    });
    channel(registry, host, LIST_NOTIFICATION_LEVELS, |_| Ok(()), |host, ()| {
        Box::pin(async move { list_notification_levels(&host).await })
    });
    channel(registry, host, SET_NOTIFICATION_LEVEL, inputs::parse_set_agent_notification_level, |host, input| {
        Box::pin(async move { set_notification_level(&host, &input).await })
    });
}
