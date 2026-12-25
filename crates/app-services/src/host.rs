//! The Team host of this computer (`HostService` of `src/main/host-service.ts`) as the other channel groups use it.
//!
//! Owner: SRV2 (`host`, `events`; `crates/host`). The `host:*` channels are the owner's own. The methods here are
//! those that other groups call: AUTH (`account-handlers.ts`: configure, status, start, mobile connect, registration),
//! HOSTADMIN (`host-admin-handlers.ts`: identity, key rotation), the server mode and the local server child.
//!
//! Not ready (the defaults, [`NotReadyHost`]): no mobile connect host, and every other call fails with
//! [`ServiceError::not_ready`]. The status is not made up: `initialHostStatus` needs the team identity, which only the
//! owner's `TeamStore` reads.
use crate::ServiceError;
use async_trait::async_trait;
use serde_json::Value;

/// One chat of an agent, for the audience rule of project sharing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SharedChat<'a> {
    Main,
    Task(&'a str),
}

fn not_ready<T>() -> Result<T, ServiceError> {
    Err(ServiceError::not_ready())
}

#[async_trait]
#[allow(unused_variables)]
pub trait HostService: Send + Sync {
    /// `getStatus(): HostStatus`.
    async fn get_status(&self) -> Result<Value, ServiceError> {
        not_ready()
    }

    /// `describeRestartBlockers(): string[]`: the host work that a restart would stop (remote desktop, file
    /// transfers, ...; the restart readiness of the updater). Not ready: none.
    async fn describe_restart_blockers(&self) -> Vec<String> {
        Vec::new()
    }

    /// The team store's `resolveLogo(): { path, mimeType, version } | null`: the logo of this computer's server (the
    /// `codebot-server-logo` scheme of the shell). Not ready: none.
    async fn resolve_logo(&self) -> Option<Value> {
        None
    }

    /// `configure(input: ConfigureHostInput, background?): HostStatus`.
    async fn configure(&self, input: Value, background: bool) -> Result<Value, ServiceError> {
        not_ready()
    }

    /// `start(automatic?): HostStatus`.
    async fn start(&self, automatic: bool) -> Result<Value, ServiceError> {
        not_ready()
    }

    /// `startLoopbackOnly(): HostStatus` (the local server child).
    async fn start_loopback_only(&self) -> Result<Value, ServiceError> {
        not_ready()
    }

    /// `getMobileConnectHost(): { hostId, fingerprint } | null`. Not ready: none.
    async fn get_mobile_connect_host(&self) -> Option<Value> {
        None
    }

    /// `agentVisibleToMembers(agentId): boolean` (the agent service's `crmAgentVisibleToMembers`, the Velm and CRM
    /// guards). Not ready: true, the answer that refuses (fail closed). SRV2 flips this with the team store.
    async fn peer_account_host_id(&self) -> Option<String> {
        None
    }

    fn agent_visible_to_members(&self, agent_id: &str) -> bool {
        true
    }

    /// `channelPersonIsRemote(personId): boolean` (the channels' `remotePerson` hook, the tool router's remote-member
    /// checks). Not ready: true for every person, even the signed-out `local` (fail closed: a remote person's message
    /// is refused the CRM, Velm, workflow and channel changes). SRV2 flips this.
    fn channel_person_is_remote(&self, person_id: &str) -> bool {
        true
    }

    /// `channelPersonAgentLevel(personId, agentId)`: `manage` for a person at this app, else the member's level (`none`
    /// for an unknown or disabled member). Not ready: `none` (fail closed).
    fn channel_person_agent_level(&self, person_id: &str, agent_id: &str) -> String {
        "none".to_owned()
    }

    /// `readersOf(agentId, chat)`: the plain members whose scope on the agent is `scoped` and holds the chat. Without a
    /// share store: none.
    fn sharing_readers_of(&self, agent_id: &str, chat: SharedChat<'_>) -> Vec<String> {
        Vec::new()
    }

    /// `canRead(memberId, agentId, chat)`: a plain member reads the chat when the scope on the agent is `full`, or
    /// `scoped` with the chat in it. Any other person (owner, admin, the person at this app, an unknown id) is not
    /// limited by a share, so the answer is true. Without a share store: true.
    fn sharing_can_read(&self, member_id: &str, agent_id: &str, chat: SharedChat<'_>) -> bool {
        true
    }

    /// Whether the member may still write in the chat: the person is an enabled member, the level on the agent is `chat`
    /// or higher, and the chat is readable. The access end asks this. Without a share store: true (nothing ends).
    fn sharing_can_write(&self, member_id: &str, agent_id: &str, chat: SharedChat<'_>) -> bool {
        true
    }

    /// False while the project list of the app is not known: no member may be judged yet, so the access end does nothing.
    fn sharing_ready(&self) -> bool {
        true
    }

    /// `limitedMembers(agentId)`: the plain members whose scope on the agent is `scoped`. Without a share store: none.
    fn sharing_limited_members(&self, agent_id: &str) -> Vec<String> {
        Vec::new()
    }

    fn sharing_limited_person(&self, person_id: &str, agent_id: &str) -> bool {
        false
    }

    /// `addStarted(agentId, memberIds, taskId)`: records a chat that these members started. It changes no entry.
    fn sharing_add_started(&self, agent_id: &str, member_ids: &[String], task_id: &str) {}

    /// `personCanAdminister(personId): boolean`. Not ready: false for every person (fail closed). SRV2 flips this.
    fn person_can_administer(&self, person_id: &str) -> bool {
        false
    }

    /// `conversationSender(): ConversationMessageSender | undefined`: the person at this app as the sender of a
    /// message (`undefined` when nobody is signed in). Not ready: none.
    async fn conversation_sender(&self) -> Option<Value> {
        None
    }

    /// `refreshRegistration()`.
    async fn refresh_registration(&self) -> Result<(), ServiceError> {
        not_ready()
    }

    /// `updateIdentity(input: UpdateHostIdentityInput): HostStatus`.
    async fn update_identity(&self, input: Value) -> Result<Value, ServiceError> {
        not_ready()
    }

    /// `rotateIdentityKey(): HostStatus`.
    async fn rotate_identity_key(&self) -> Result<Value, ServiceError> {
        not_ready()
    }

    /// `applyAccountDirectory(members: RemoteDirectoryMember[])`.
    async fn apply_account_directory(&self, members: Vec<Value>) -> Result<(), ServiceError> {
        not_ready()
    }

    // The team of the host (HOSTADMIN `hostAdmin`; the `TeamStore` of `src/main/team-store.ts` that the host owns).

    /// `teamStore.getIdentity()?.serverId`: the team's server id. Not ready: none.
    async fn team_server_id(&self) -> Option<String> {
        None
    }

    /// `teamStore.configured ? teamStore.listMembers() : []` (`TeamMemberSummary[]`). Not ready: none.
    async fn team_members(&self) -> Vec<Value> {
        Vec::new()
    }

    /// Reads the members from the account when it answers soon: a person who took an invitation and never connected is
    /// not in [`Self::team_members`] before. Not ready: nothing.
    async fn refresh_members(&self) {}

    async fn list_invites(&self) -> Result<Value, ServiceError> {
        not_ready()
    }

    fn chat_guests_available(&self) -> bool {
        false
    }

    async fn chat_guest_invite(&self, channel_id: &str, chat_name: &str, email: &str) -> Result<Value, ServiceError> {
        not_ready()
    }

    async fn chat_guest_invitation(&self, channel_id: &str, chat_name: &str, person: Value) -> Result<Value, ServiceError> {
        not_ready()
    }

    async fn chat_guest_invites(&self, channel_id: &str) -> Result<Value, ServiceError> {
        not_ready()
    }

    async fn chat_guest_revoke_invite(&self, channel_id: &str, invite_id: &str) -> Result<(), ServiceError> {
        not_ready()
    }

    async fn chat_guests(&self, channel_id: Option<&str>, refresh: bool) -> Vec<Value> {
        Vec::new()
    }

    async fn chat_guests_end(&self, channel_id: &str, member_ids: Vec<String>) -> Result<(), ServiceError> {
        not_ready()
    }

    async fn chat_guests_close(&self, channel_id: &str, only_empty: bool) -> Result<(), ServiceError> {
        not_ready()
    }

    fn chat_guests_may_ask_agents(&self, channel_id: &str) -> bool {
        false
    }

    fn set_chat_guests_may_ask_agents(&self, channel_id: &str, may_ask: bool) -> Result<(), ServiceError> {
        not_ready()
    }

    async fn create_invite(&self, role: &str, email: Option<&str>) -> Result<Value, ServiceError> {
        not_ready()
    }

    async fn revoke_invite(&self, invite_id: &str) -> Result<(), ServiceError> {
        not_ready()
    }

    /// `getStatus().apiOnline`. Not ready: false.
    async fn api_online(&self) -> bool {
        false
    }

    /// `signalHome(): string | null`: the signal home the host uses now. Not ready: none.
    async fn signal_home(&self) -> Option<String> {
        None
    }

    /// `followSignalHome()`: the host moves to the chosen signal home. Not ready: nothing runs.
    async fn follow_signal_home(&self) {}

    // The team presence and direct messages of the host (the `local` branches of `team-handlers.ts`; added by SRV1).
    // The host events `presence` ([snapshot]), `directMessage` ([event]) and `directTyping` ([event]) go on
    // `AppServices::host_events`, as `changed` ([status]) does.

    /// `getPresence(): TeamPresenceSnapshot`.
    async fn get_presence(&self) -> Result<Value, ServiceError> {
        not_ready()
    }

    /// `setTyping(input: SetTeamTypingInput)`.
    async fn set_typing(&self, input: Value) -> Result<(), ServiceError> {
        not_ready()
    }

    /// `listDirectThreads(): DirectThreadSummary[]`.
    async fn list_direct_threads(&self) -> Result<Value, ServiceError> {
        not_ready()
    }

    /// `readDirectConversation(memberId): DirectConversationSnapshot`.
    async fn read_direct_conversation(&self, member_id: &str) -> Result<Value, ServiceError> {
        not_ready()
    }

    /// `readDirectConversationPage(memberId, anchor: DirectConversationPageAnchor, limit): DirectConversationPage`.
    async fn read_direct_conversation_page(
        &self,
        member_id: &str,
        anchor: Value,
        limit: u32,
    ) -> Result<Value, ServiceError> {
        not_ready()
    }

    /// `sendDirectMessage(input: SendDirectMessageInput): DirectMessage`.
    async fn send_direct_message(&self, input: Value) -> Result<Value, ServiceError> {
        not_ready()
    }

    /// `markDirectRead(input: MarkDirectReadInput): DirectConversationReadState`.
    async fn mark_direct_read(&self, input: Value) -> Result<Value, ServiceError> {
        not_ready()
    }

    /// `setDirectTyping(input: DirectTypingInput)`.
    async fn set_direct_typing(&self, input: Value) -> Result<(), ServiceError> {
        not_ready()
    }

    // The remote desktop of this computer (the `local` branches of the `remoteDesktop` handlers of
    // `team-handlers.ts` and of `RemoteDesktopManager`; added by SRV1-B). They go to the host's remote screen gateway.

    /// `checkRemoteDesktopSetup(): RemoteDesktopSetupStatus`.
    async fn check_remote_desktop_setup(&self) -> Result<Value, ServiceError> {
        not_ready()
    }

    /// `openRemoteDesktopSetup(action: RemoteDesktopSetupAction)` (`"screen-recording" | "accessibility" |
    /// "reveal"`).
    async fn open_remote_desktop_setup(&self, action: &str) -> Result<(), ServiceError> {
        not_ready()
    }

    /// `testLocalRemoteDesktop(sessionId, action: "start" | "status" | "stop"): RemoteDesktopTestStatus`.
    async fn test_local_remote_desktop(&self, session_id: &str, action: &str) -> Result<Value, ServiceError> {
        not_ready()
    }

    /// `createLocalRemoteDesktopTestSession(): RemoteDesktopSession`.
    async fn create_local_remote_desktop_test_session(&self) -> Result<Value, ServiceError> {
        not_ready()
    }

    /// `closeLocalRemoteDesktopTestSession(sessionId)`.
    async fn close_local_remote_desktop_test_session(&self, session_id: &str) -> Result<(), ServiceError> {
        not_ready()
    }

    // The agent access of the host's team (SRV1-B `hostBorrow`; the `AgentAccessStore` of
    // `src/main/agent-access-store.ts`, HOSTADMIN `codebot_host_admin`).

    /// `agentAccess.levels(serverId): AgentAccessState | "closed"`: the JSON of the state, or the string `"closed"`.
    /// Not ready: the empty state `{ revision: 0, everyone: {}, roles: [] }` (no agent has an owner), as the store
    /// has before it loads.
    async fn agent_access_levels(&self, server_id: &str) -> Value {
        serde_json::json!({ "revision": 0, "everyone": {}, "roles": [] })
    }

    // The catalog (CATALOG-B `agentImport`, `leftover`: `AgentImportService`, `HermesImportService`,
    // `createLeftoverHost` of application-services.ts).

    /// `channelActor(): { id, name }`: the person at this app as a channel member (`{ id:
    /// SIGNED_OUT_CHANNEL_MEMBER_ID, name: "You" }` when nobody is signed in).
    async fn channel_actor(&self) -> Result<Value, ServiceError> {
        not_ready()
    }

    /// `memberAgentLevel(memberId, agentId): AgentAccessLevel`. Not ready: `"none"` (the leftover host's `host()?.
    /// memberAgentLevel(...) ?? "none"` while there is no host).
    async fn member_agent_level(&self, member_id: &str, agent_id: &str) -> String {
        "none".to_owned()
    }

    /// `pushLeftover(memberId, event)`: the leftover reminder as a push notification of the member's phones. Not ready:
    /// no host, so nothing is sent.
    async fn push_leftover(&self, member_id: &str, event: Value) {}

    /// `teamStore.configured`. Not ready: false.
    async fn team_configured(&self) -> bool {
        false
    }

    /// `teamStore.getOwnerMemberId(): string | null`. Not ready: none.
    async fn team_owner_member_id(&self) -> Option<String> {
        None
    }

    // The local server child (HEADLESS `codebot_local_server`; `startLocalServerChild` and its publisher in
    // `local-server-child.ts` and `application-services.ts`).

    /// `teamStore.getIdentity(): TeamIdentity | null` (`{ serverId, serverName, fingerprint, publicKey,
    /// enabledOnLaunch, logoVersion, appearance }`). Not ready: none.
    async fn team_identity(&self) -> Option<Value> {
        None
    }

    /// `teamStore.configure(serverName, username, password): TeamIdentity` (a new team with its owner; refused when the
    /// store has a team). Not ready: fails.
    async fn configure_team(&self, server_name: &str, username: &str, password: &str) -> Result<Value, ServiceError> {
        not_ready()
    }

    /// `publishLocalServer()`: the WebRTC host of the local server child, after the desktop app published it. Not ready:
    /// fails.
    async fn publish_local_server(&self) -> Result<(), ServiceError> {
        not_ready()
    }

    /// `unpublishLocalServer()`. Not ready: fails.
    async fn unpublish_local_server(&self) -> Result<(), ServiceError> {
        not_ready()
    }

    /// The host events after the host credential of the child changed: `eventsRuntime.setAccountPrincipal(
    /// webhookPrincipal())`, then, when `sync_all`, `eventsRuntime.syncRoutes({ all: true })`. Not ready: nothing.
    async fn refresh_webhook_principal(&self, sync_all: bool) {}

    /// `signalIngress.reconnect()`: the signal ingress socket opens again (with the host credential that changed). Not
    /// ready: nothing.
    async fn reconnect_signal_ingress(&self) {}

    /// The host events' `rotateWorkflowSecret({ workflowId, nodeId })` (`host-events-service.ts`, WF-B `workflows`):
    /// a new secret for the workflow's webhook trigger, the routes synced and `workflows.changed(workflowId)`; the
    /// answer is `{ secret }`. Not ready: fails.
    async fn rotate_workflow_secret(&self, workflow_id: &str, node_id: &str) -> Result<Value, ServiceError> {
        not_ready()
    }

    /// `host.applyNetworkRoute()` (`app:set-remote-network-route`, CORE3-B): the host listens on the route the
    /// preference names. Not ready: fails (the caller puts the previous route back).
    async fn apply_network_route(&self) -> Result<(), ServiceError> {
        not_ready()
    }
}

/// The host before its owner installs it.
pub struct NotReadyHost;

impl HostService for NotReadyHost {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_methods_are_methods_of_the_typescript_host_service() {
        let source =
            std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/../../src/main/host-service.ts")).unwrap();
        for name in [
            "getStatus",
            "configure",
            "start",
            "startLoopbackOnly",
            "getMobileConnectHost",
            "conversationSender",
            "refreshRegistration",
            "updateIdentity",
            "rotateIdentityKey",
            "applyAccountDirectory",
        ] {
            let defined = [format!("  {name}("), format!("  readonly {name} =")];
            assert!(defined.iter().any(|needle| source.contains(needle.as_str())), "{name}");
        }
    }

    #[test]
    fn the_not_ready_host_says_every_agent_is_visible_to_members() {
        // The CRM and Velm guards refuse an agent that members can see.
        assert!(NotReadyHost.agent_visible_to_members("a1"));
    }

    #[test]
    fn the_not_ready_host_says_every_person_is_remote() {
        // A remote person's message is refused the CRM, Velm, workflow and channel changes.
        for person in ["local", "local-user:u1", "member-1", ""] {
            assert!(NotReadyHost.channel_person_is_remote(person), "{person}");
        }
    }

    #[test]
    fn the_not_ready_host_lets_nobody_administer() {
        for person in ["local", "local-user:u1", "member-1", ""] {
            assert!(!NotReadyHost.person_can_administer(person), "{person}");
        }
    }

    #[tokio::test]
    async fn the_not_ready_host_refuses_and_has_no_mobile_connect_host() {
        assert_eq!(NotReadyHost.rotate_identity_key().await, Err(ServiceError::not_ready()));
        assert_eq!(NotReadyHost.get_mobile_connect_host().await, None);
        assert_eq!(NotReadyHost.conversation_sender().await, None);
    }
}
