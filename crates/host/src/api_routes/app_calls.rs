//! The app's channels for the route groups that have no service port of their own (owner SRV3): the projects, the
//! explorer, the skills, the MCP servers, the storage and the agent threads run the same app channel as the local
//! window (`{ serverId: "local", payload }`), after the checks of the Team API route. The per member settings have a
//! port of their own ([`TeamMemberPrefs`]): the app channels keep only the owner's settings.
//!
//! [`TeamEvents`] sends the events of these routes to the event sockets of the members (`#sendSidebarPins`,
//! `#sendProjectEvent`, ...).
use std::collections::HashSet;

use codebot_team::store::MemberSummary;
use serde_json::Value;

use super::ServiceFailure;
use crate::ports::BoxFuture;

/// The app's channels, called in this process for the local server.
pub trait TeamAppCalls: Send + Sync {
    /// Runs the app channel `channel` with the IPC `payload` (`{ serverId: "local", payload }`); its events go to the
    /// app windows. A refused payload is [`ServiceFailure::Input`].
    fn call<'a>(&'a self, channel: &'a str, payload: Value) -> BoxFuture<'a, Result<Value, ServiceFailure>>;
    /// True when the app answers `channel`.
    fn has(&self, channel: &str) -> bool;
    /// Runs a channel for a member of the server (the leftover limits, the customer list): the answer is what this
    /// person sees, and the change has the name of the person.
    fn call_for<'a>(
        &'a self,
        _member: &'a MemberSummary,
        channel: &'a str,
        _payload: Value,
    ) -> BoxFuture<'a, Result<Value, ServiceFailure>> {
        Box::pin(async move { Err(ServiceFailure::Failed(format!("The app does not answer {channel} for a member."))) })
    }
    /// True when [`TeamAppCalls::call_for`] answers `channel`.
    fn has_for_member(&self, _channel: &str) -> bool {
        false
    }
    /// `agents.resolveLocalWorkspaceFile(agentId, path, { exactPath })` for an owner or admin: the real path of a file in the
    /// folders of the agent. [`ServiceFailure::Conflict`] is a folder or another thing that is not a file.
    fn workspace_file<'a>(
        &'a self,
        _agent_id: &'a str,
        _path: &'a str,
        _exact_path: bool,
    ) -> BoxFuture<'a, Result<std::path::PathBuf, ServiceFailure>> {
        Box::pin(async { Err(ServiceFailure::Failed("Workspace files are not served.".into())) })
    }
    fn shared_file<'a>(&'a self, _path: &'a str) -> BoxFuture<'a, Result<std::path::PathBuf, ServiceFailure>> {
        Box::pin(async { Err(ServiceFailure::Failed("Shared files are not served.".into())) })
    }
    /// `memberProjectsRoot`: `<shared root>/../Member projects` (`None` when the shared root is not known).
    fn member_projects_root(&self) -> BoxFuture<'_, Option<std::path::PathBuf>>;
    /// `options.projects` with the member: `projects.create(input, memberId)` and `projects.startChat(input, sender)`
    /// (the other project operations are [`TeamAppCalls::call`]).
    fn project_call<'a>(
        &'a self,
        channel: &'a str,
        payload: Value,
        owner_id: Option<String>,
        sender: Option<Value>,
    ) -> BoxFuture<'a, Result<Value, ServiceFailure>>;
}

/// The per member settings of the Team API (`options.agentNotificationLevels`, `options.sidebarPins`).
pub trait TeamMemberPrefs: Send + Sync {
    /// `levels.snapshot(memberId, hidden)`.
    fn levels(&self, member_id: &str, hidden: &HashSet<String>) -> Value;
    /// `levels.set(memberId, { agentId, level })`.
    fn set_level<'a>(
        &'a self,
        member_id: &'a str,
        agent_id: &'a str,
        level: Option<&'a str>,
    ) -> BoxFuture<'a, Result<(), ServiceFailure>>;
    /// `levels.setServer(memberId, level)`.
    fn set_server_level<'a>(&'a self, member_id: &'a str, level: Option<&'a str>)
    -> BoxFuture<'a, Result<(), ServiceFailure>>;
    /// `pins.snapshot(memberId, hidden)`.
    fn pins<'a>(&'a self, member_id: &'a str, hidden: &'a HashSet<String>) -> BoxFuture<'a, Result<Value, ServiceFailure>>;
    /// `pins.set(memberId, items, hidden)` or `pins.seed(...)`: the new snapshot (`items` is the checked list of
    /// `parseSetSidebarPinsInput`).
    fn set_pins<'a>(
        &'a self,
        member_id: &'a str,
        items: Value,
        hidden: &'a HashSet<String>,
        seed: bool,
    ) -> BoxFuture<'a, Result<Value, ServiceFailure>>;
    /// `{ placements, updatedAt }` of the places of projects and folders that this member keeps.
    fn placements<'a>(&'a self, member_id: &'a str) -> BoxFuture<'a, Result<Value, ServiceFailure>>;
    /// Replaces the places of this member (`body` is `{ placements }`, checked by the store): the new snapshot.
    fn set_placements<'a>(
        &'a self,
        member_id: &'a str,
        body: Value,
    ) -> BoxFuture<'a, Result<Value, ServiceFailure>>;
    /// `{ agents, channels, updatedAt }` of the agents and channels that this member archived.
    fn archive<'a>(&'a self, member_id: &'a str) -> BoxFuture<'a, Result<Value, ServiceFailure>>;
    /// Applies the changes of this member (`body` is `{ changes }`, checked by the store): the new snapshot. The host
    /// tells the other devices of the member.
    fn set_archive<'a>(&'a self, member_id: &'a str, body: Value) -> BoxFuture<'a, Result<Value, ServiceFailure>>;
}

/// Who gets an event of a route group.
pub enum EventTarget<'a> {
    /// The sockets of one member whose client has `capability`.
    Member { member_id: &'a str, capability: &'a str },
    /// The sockets of the owners and admins whose client has `capability`.
    Admins { capability: &'a str },
    /// The sockets of each member whose client has `capability`, with the event that `event_for(member id, admin)`
    /// gives that member (none: no event).
    Members { capability: &'a str, event_for: &'a (dyn Fn(&str, bool, &HashSet<String>) -> Option<Value> + Sync) },
}

/// Sends an event (JSON as is, `JSON.stringify(event)`) to the event sockets of the target.
pub type TeamEvents = std::sync::Arc<dyn Fn(EventTarget<'_>, &Value) + Send + Sync>;
