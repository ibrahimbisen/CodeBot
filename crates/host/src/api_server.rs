//! The Team API server of the host on a loopback socket (`src/main/team-api-server.ts`, owner SRV2 since 2026-12-10):
//! [`LoopbackTeamApi`] is the [`TeamApi`] of the Tauri app. `start` binds `127.0.0.1` (`listenLoopback`), so
//! `startLoopbackOnly` gives `apiUrl` `http://localhost:<port>` (the local server child reaches READY) and the WebRTC
//! gateway gets a local port.
//!
//! What it answers, in the order of `#handle`:
//! 1. Upgrades (`server.on("upgrade")`): the same refusals as TS (426, 401, 404). An accepted `/v1/events` socket is
//!    not served yet (no WebSocket crate in the lock): it ends with 503 (documented gap in `srv2.md`).
//! 2. The front of `codebot_team::host::TeamHost` on the app's one team store: compatibility, protocol check, identity,
//!    invitation preview, join, sign in, bearer authentication (401), and `route-team.ts` (me, presence, members,
//!    invitations, sessions, leave, sign out, password). Its effects run here, in the order of `applyRustEffects`.
//! 3. What the front leaves to the host (TS passes `createInvite`, `updateMember`, `removeMember`): those member and
//!    invitation routes go to [`HostService`] with the member as the audit actor (`memberAuditName`), and the logo file.
//!    The account routes (`/v1/join/account`, `/v1/auth/account`) answer as a TS host without `redeemCentralTicket`
//!    (401 `error.team.signInRequired`) until AUTH ports `redeemTeamAuthTicket`.
//! 4. `routeDirect` (direct messages, with the chat store; then `direct-messages` is advertised).
//! 5. The route groups of [`crate::api_routes`] whose services the app installed ([`LoopbackTeamApi::install_routes`]:
//!    vault, ...), with their capabilities.
//! 6. Every other route: 404 `error.team.routeNotFound`. The route groups after `#routeTeamFront` that are not served
//!    by the Rust host yet advertise no capability ([`served_capabilities`]): a client hides those features, as with
//!    an older host.
//!
//! Answers go through the same codecs as `#json` (the side route codec, else `teamHttpCodec(protocol)`), with a
//! trailing newline and the headers of `#handle`.
use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError, Weak};
use std::time::Duration;

use codebot_team::auth::{MSG_AUTHENTICATION_REQUIRED, TeamRole, bearer_token};
use codebot_team::error::HttpError;
use codebot_team::host::{
    Effect, HostConfig as FrontConfig, HostRequest, IDENTIFIER_LIMIT, EMAIL_LIMIT, JSON_LIMIT, Outcome, TeamHost,
    first_header_value, header_lookup, nullable_string, path_identifier, require_admin, split_target, string_field,
};
use codebot_team::server::{self, Handler, HandlerFuture, HttpRequest, HttpResponse, LoopbackServer};
use codebot_team::side::{SideOptions, team_side_route_codec};
use codebot_team::store::{CentralUser, MemberSummary, SharedTeamStore};
use codebot_team::support;
use codebot_team::v4_adapter::ResponseOptions;
use codebot_team::webrtc_adapter::{HttpCodecOptions, team_http_codec};
use serde_json::{Map, Value, json};

use crate::api_routes::{RouteAnswer, RouteServices, service_error};
use crate::error::HostError;
use crate::guest_door::GuestGate;

#[path = "api_events.rs"]
mod api_events;
use api_events::{EventClients, encode_for};
use crate::chat::TeamChatStore;
use crate::api_routes::browser::TabHolder;
use crate::ports::{
    BoxFuture, BrowserControl, ControlHolder, HostResult, RemoteScreen, TeamApi, direct_messages_unavailable,
    presence_snapshot,
};
use crate::service::HostService;
use crate::texts::text;

/// Called with every presence snapshot (`onPresence`: the host sends it as `presence` on `host_events()`).
pub type PresenceListener = Arc<dyn Fn(&Value) + Send + Sync>;
/// `redeemCentralTicket(ticket, serverId)`: the account of a ticket a client got from the control plane, or `None`.
pub type RedeemTicket =
    Arc<dyn Fn(String, String) -> BoxFuture<'static, HostResult<Option<CentralUser>>> + Send + Sync>;
/// Called with the direct message events that concern the owner: `("directMessage" | "directTyping", event)`.
pub type DirectListener = Arc<dyn Fn(&str, &Value) + Send + Sync>;

/// `TEAM_PROTOCOL_V1_WEBSOCKET`.
const WEBSOCKET_PROTOCOL: &str = "codebot-team-v1";
/// `TEST_LEGACY_SNAPSHOT_PROTOCOL`, `TEST_LEGACY_EVENT_PROTOCOL` (accepted only without an app version).
const TEST_LEGACY_PROTOCOLS: [&str; 2] = ["codebot-events-snapshot", "codebot-events"];
const EVENTS_ROUTE: &str = "/v1/events";
const REMOTE_DESKTOP_UPGRADE_ROUTE: &str = "/v1/remote-desktop";
/// The longest reason of a failure that goes to an owner or an admin.
const REASON_LENGTH: usize = 600;
/// The route groups that answer when the agent service does not, with the restart that ends its silence.
const ROUTES_WITHOUT_AGENTS: [&str; 5] =
    ["/v1/admin/host/", "/v1/host/", "/v1/client/", "/v1/live-activity/", "/v1/push-notifications/"];

/// `DIRECT_MESSAGES_CAPABILITY` (served when the host has the chat store).
pub const DIRECT_MESSAGES_CAPABILITY: &str = "direct-messages";
/// `TEAM_MEMBER_LEAVE_CAPABILITY` (served when the host service is attached: it removes the member).
pub const MEMBER_LEAVE_CAPABILITY: &str = "member-leave-v1";

/// The capabilities the Rust host serves (`#servedCapabilities` of a host built with the ports the Rust app has). The
/// base protocol (team, members, invitations, sessions, presence) needs none. A capability is listed only when its
/// routes answer here (support window rules of `AGENTS.md`): `direct-messages` with the chat store, `member-leave-v1`
/// with the host service, and the capabilities of the installed route groups ([`RouteServices::served_capabilities`]).
pub fn served_capabilities(chat: bool, host: bool, routes: &RouteServices) -> HashSet<String> {
    let mut served = routes.served_capabilities();
    if chat {
        served.insert(DIRECT_MESSAGES_CAPABILITY.to_string());
    }
    if host {
        served.insert(MEMBER_LEAVE_CAPABILITY.to_string());
    }
    served
}

/// The configuration of the front for the options the server has.
fn front_config(app_version: Option<String>, chat: bool, host: bool, routes: &RouteServices) -> FrontConfig {
    FrontConfig {
        app_version,
        served_capabilities: Some(served_capabilities(chat, host, routes)),
        external_create_invite: true,
        local_create_invite: false,
        external_update_member: true,
        external_remove_member: true,
    }
}

fn guest_front_config(app_version: Option<String>) -> FrontConfig {
    let served = crate::guest_door::CAPABILITIES.iter().map(|name| (*name).to_string()).collect();
    FrontConfig { served_capabilities: Some(served), ..front_config(app_version, false, false, &RouteServices::default()) }
}

/// Whether a server answers a request with this method and path.
pub type RouteGate = fn(&str, &str) -> bool;

/// The Team API server of the host.
pub struct LoopbackTeamApi {
    inner: Arc<Inner>,
    server: tokio::sync::Mutex<Option<LoopbackServer>>,
    port: Mutex<Option<u16>>,
    /// `#heartbeat`.
    heartbeat: Mutex<Option<tokio::task::JoinHandle<()>>>,
}

struct Inner {
    store: SharedTeamStore,
    front: TeamHost,
    screen: Arc<dyn RemoteScreen>,
    browser: Arc<dyn BrowserControl>,
    host: OnceLock<Weak<HostService>>,
    on_presence: Option<PresenceListener>,
    app_version: Option<String>,
    live: Mutex<Live>,
    /// `options.chat` (`TeamChatStore`).
    chat: OnceLock<Arc<TeamChatStore>>,
    /// `onDirectMessage` / `onDirectTyping`: `(name, event)` with `directMessage` or `directTyping`.
    on_direct: OnceLock<DirectListener>,
    /// `options.redeemCentralTicket`.
    redeem: OnceLock<RedeemTicket>,
    /// `#eventClients`: the open `/v1/events` sockets.
    events: EventClients,
    /// The last browser state events sent (`browser-control-changed`, `browser-user-control-changed`, ...).
    browser_events: Mutex<std::collections::HashMap<&'static str, Value>>,
    /// The owner agent of each tab, from the last display state.
    browser_owners: Mutex<std::collections::HashMap<String, String>>,
    browser_private: Mutex<HashSet<String>>,
    /// The last display state, for a change of the access between two changes of the browser.
    browser_display: Mutex<Option<Value>>,
    /// The last `host-restart` event (`#hostRestart`): a client that declares the update capabilities later gets it.
    host_restart: Mutex<Option<Value>>,
    /// The services of the route groups (`options.vault`, ...).
    routes: RouteServices,
    guests: Option<Arc<GuestGate>>,
    /// The agent service gives no answer ([`LoopbackTeamApi::set_agents_silent`]).
    agents_silent: AtomicBool,
    /// The only requests that this server answers ([`LoopbackTeamApi::restrict`]); all of them when not set.
    allowed: OnceLock<RouteGate>,
}

#[derive(Default)]
struct Live {
    running: bool,
    typing_agent_id: Option<String>,
}

impl LoopbackTeamApi {
    /// The server of `store`. `app_version` turns on the protocol header check (as `options.appVersion`).
    pub fn new(
        store: SharedTeamStore,
        screen: Arc<dyn RemoteScreen>,
        browser: Arc<dyn BrowserControl>,
        app_version: Option<String>,
        on_presence: Option<PresenceListener>,
    ) -> Self {
        Self::serving(store, screen, browser, app_version, on_presence, None)
    }

    pub fn for_guests(store: SharedTeamStore, app_version: Option<String>, on_presence: Option<PresenceListener>, guests: Arc<GuestGate>) -> Self {
        let screen: Arc<dyn RemoteScreen> = Arc::new(crate::ports::IdleRemoteScreen::new(crate::ports::app_platform(), false, false, None));
        Self::serving(store, screen, Arc::new(crate::ports::NoBrowser), app_version, on_presence, Some(guests))
    }

    fn serving(
        store: SharedTeamStore,
        screen: Arc<dyn RemoteScreen>,
        browser: Arc<dyn BrowserControl>,
        app_version: Option<String>,
        on_presence: Option<PresenceListener>,
        guests: Option<Arc<GuestGate>>,
    ) -> Self {
        let config = match &guests {
            Some(_) => guest_front_config(app_version.clone()),
            None => front_config(app_version.clone(), false, false, &RouteServices::default()),
        };
        let front = TeamHost::new(store.clone(), config);
        Self {
            inner: Arc::new(Inner {
                store,
                front,
                screen,
                browser,
                host: OnceLock::new(),
                on_presence,
                app_version,
                live: Mutex::new(Live::default()),
                chat: OnceLock::new(),
                on_direct: OnceLock::new(),
                redeem: OnceLock::new(),
                events: EventClients::default(),
                browser_events: Mutex::default(),
                browser_owners: Mutex::default(),
                browser_private: Mutex::default(),
                browser_display: Mutex::default(),
                host_restart: Mutex::default(),
                routes: RouteServices::default(),
                guests,
                agents_silent: AtomicBool::new(false),
                allowed: OnceLock::new(),
            }),
            server: tokio::sync::Mutex::new(None),
            port: Mutex::new(None),
            heartbeat: Mutex::new(None),
        }
    }

    /// From now on every request that `gate` (method, path) does not allow gets "not found", also a socket.
    pub fn restrict(&self, gate: RouteGate) {
        let _ = self.inner.allowed.set(gate);
    }

    /// The host service whose `createInvite`, `updateMember` and `removeMember` the member routes call.
    /// An event of the agent service (`agents.on("event", (event, memberId) => ...)`): to the event sockets.
    pub fn agent_event(&self, event: &Value, member_id: Option<&str>) {
        self.inner.broadcast_agent_event(event, member_id);
    }

    /// `liveVoice.subscribe((event, memberId) => ...)`: an event of a voice call, to the member who started it.
    pub fn live_voice_event(&self, event: &Value, member_id: Option<&str>) {
        self.inner.send_live_voice(event, member_id);
    }

    pub fn attach(&self, host: &Arc<HostService>) {
        let _ = self.inner.host.set(Arc::downgrade(host));
        self.inner.refresh_front_config();
    }

    /// `options.redeemCentralTicket`: the account routes (`/v1/join/account`, `/v1/auth/account`) answer with it.
    pub fn set_redeem_central_ticket(&self, redeem: RedeemTicket) {
        let _ = self.inner.redeem.set(redeem);
    }

    /// `options.chat`: the direct messages of the team (`TeamChatStore`), and where the owner's events go.
    pub fn set_chat(&self, chat: Arc<TeamChatStore>, on_direct: Option<DirectListener>) {
        let _ = self.inner.chat.set(chat);
        if let Some(listener) = on_direct {
            let _ = self.inner.on_direct.set(listener);
        }
        self.inner.refresh_front_config();
    }

    /// The installed services of the route groups.
    pub fn routes(&self) -> &RouteServices {
        &self.inner.routes
    }

    /// Installs the services of the route groups (`options.vault`, ...): their routes answer and their capabilities
    /// are advertised.
    /// `announceHostRestart(state, version)`: the clients with `host-update-v1` or `host-member-update-v1` hear that
    /// this app waits to restart, restarts, or no longer does (`none`).
    pub fn announce_host_restart(&self, state: &str, version: Option<&str>) {
        self.inner.announce_host_restart(state, version);
    }

    /// Whether the agent service of this computer stands still. Then the routes that need it refuse at once, because a
    /// request that never ends shows as endless loading on the other computers.
    pub fn set_agents_silent(&self, silent: bool) {
        self.inner.agents_silent.store(silent, Ordering::SeqCst);
    }

    /// A break of a link shows after this time (tests).
    #[doc(hidden)]
    pub fn show_breaks_after(&self, time: Duration) {
        self.inner.events.show_breaks_after(time);
    }

    pub fn install_routes(&self, install: impl FnOnce(&RouteServices)) {
        let inner = Arc::downgrade(&self.inner);
        self.inner.routes.set_events(Arc::new(move |target, event| {
            if let Some(inner) = inner.upgrade() {
                inner.send_route_event(&target, event);
            }
        }));
        let inner = Arc::downgrade(&self.inner);
        self.inner.routes.client_browser().set_deliver(move |member_id, session_id, event| {
            inner.upgrade().is_some_and(|inner| {
                inner.events.send_to_session(member_id, session_id, crate::api_routes::client_browser::CAPABILITY, &codebot_team::js::stringify(event))
            })
        });
        let inner = Arc::downgrade(&self.inner);
        self.inner.routes.live_voice().set_connected(move |member_id, session_id| {
            let capability = crate::api_routes::live_voice::CAPABILITY;
            inner.upgrade().is_some_and(|inner| inner.events.has_session(member_id, session_id, capability))
        });
        install(&self.inner.routes);
        self.inner.refresh_front_config();
    }

    /// `browser.on("changed")`: the display state (`{ tabs, activeTabId }`) goes to each event socket as
    /// `browser-changed`, without the tabs of agents hidden from its member (`#peerView`).
    pub fn browser_changed(&self, display: &Value) {
        *self.inner.browser_display.lock().unwrap_or_else(PoisonError::into_inner) = Some(display.clone());
        self.inner.publish_browser_changed(display);
        if let (Some(gateway), Ok(runtime)) = (self.inner.routes.browser_view(), tokio::runtime::Handle::try_current()) {
            let port = Arc::clone(gateway.port());
            let inner = Arc::downgrade(&self.inner);
            runtime.spawn(async move {
                let state = port.control_state().await;
                if let Some(inner) = inner.upgrade() {
                    inner.publish_browser_control(&state);
                }
            });
        }
    }

    /// The team store of the server.
    pub fn store(&self) -> SharedTeamStore {
        self.inner.store.clone()
    }

    /// `#servedCapabilities`: what the server advertises now (the chat store and the installed route groups).
    pub fn served_capabilities(&self) -> HashSet<String> {
        if self.inner.guests.is_some() {
            return crate::guest_door::CAPABILITIES.iter().map(|name| (*name).to_string()).collect();
        }
        served_capabilities(self.inner.chat.get().is_some(), self.inner.host.get().is_some(), &self.inner.routes)
    }
}

impl Inner {
    /// The front's configuration for the options installed so far (the chat store, the route groups).
    fn refresh_front_config(&self) {
        if self.guests.is_some() {
            return;
        }
        let (chat, host) = (self.chat.get().is_some(), self.host.get().is_some());
        self.front.set_config(front_config(self.app_version.clone(), chat, host, &self.routes));
    }

    /// `#requireChat()`.
    fn chat(&self) -> HostResult<&Arc<TeamChatStore>> {
        self.chat.get().ok_or_else(direct_messages_unavailable)
    }

    /// `#requireDirectRecipient(senderMemberId, recipientMemberId)`.
    fn require_direct_recipient(&self, sender: &str, recipient: &str) -> HostResult<MemberSummary> {
        let with_status = |status: u16, key: &str| HostError { status: Some(status), ..HostError::text(key) };
        if sender == recipient {
            return Err(with_status(400, "error.team.directMessageSelf"));
        }
        let store = self.store.lock();
        let sender = store.member(sender);
        let recipient = store.member(recipient);
        drop(store);
        if sender.is_none_or(|member| member.disabled) {
            return Err(with_status(403, "error.host.teamAccessUnavailable"));
        }
        match recipient {
            Some(member) if !member.disabled => Ok(member),
            _ => Err(with_status(404, "error.team.directRecipientUnavailable")),
        }
    }

    /// The owner is one of `member_ids` (the owner's app gets the event).
    fn owner_among(&self, member_ids: &[&str]) -> bool {
        self.store.lock().owner_member_id().is_some_and(|owner| member_ids.contains(&owner.as_str()))
    }

    /// `#publishDirectMessage(message)`.
    fn publish_direct_message(&self, message: &Value) {
        let sender = message.get("senderMemberId").and_then(Value::as_str).unwrap_or_default();
        let recipient = message.get("recipientMemberId").and_then(Value::as_str).unwrap_or_default();
        let event = json!({ "type": "team-direct-message", "message": message, "memberIds": [sender, recipient] });
        self.send_to_members(&[sender, recipient], &event);
        // The push service of this host takes each direct message (`directMessagePush`), not only the owner's.
        if let Some(listener) = self.on_direct.get() {
            listener("directMessagePush", &event);
        }
        if self.owner_among(&[sender, recipient])
            && let Some(listener) = self.on_direct.get()
        {
            listener("directMessage", &event);
        }
    }

    /// An event of a route group or of an app service (`#sendSidebarPins`, `#sendProjectEvent`, ...): the JSON as is
    /// to the open sockets of the target whose client has the capability.
    fn send_route_event(&self, target: &crate::api_routes::app_calls::EventTarget<'_>, event: &Value) {
        use crate::api_routes::app_calls::EventTarget;
        let payload = codebot_team::js::stringify(event);
        match target {
            EventTarget::Member { member_id, capability } => self.events.send_each(|capabilities, member| {
                (member == *member_id && capabilities.contains(*capability)).then(|| payload.clone())
            }),
            EventTarget::Admins { capability } => {
                let admins = self.admin_ids();
                self.events.send_each(|capabilities, member| {
                    (admins.contains(member) && capabilities.contains(*capability)).then(|| payload.clone())
                });
            }
            EventTarget::Members { capability, event_for } => {
                let admins = self.admin_ids();
                self.events.send_each(|capabilities, member| {
                    if !capabilities.contains(*capability) {
                        return None;
                    }
                    event_for(member, admins.contains(member), capabilities).map(|event| codebot_team::js::stringify(&event))
                });
            }
        }
    }

    /// The owners and admins that are not disabled.
    fn admin_ids(&self) -> HashSet<String> {
        let store = self.store.lock();
        store
            .list_members()
            .unwrap_or_default()
            .into_iter()
            .filter(|member| !member.disabled && codebot_team::auth::can_administer_server(Some(member.role)))
            .map(|member| member.id)
            .collect()
    }

    /// `browser-changed` to every event socket, as its member sees the tabs; the live views of tabs that a member no
    /// longer sees end (`#endClosedAgentTabs`).
    fn publish_browser_changed(&self, display: &Value) {
        let owners: std::collections::HashMap<String, String> = display
            .get("tabs")
            .and_then(Value::as_array)
            .map(|tabs| {
                tabs.iter()
                    .filter_map(|tab| {
                        let owner = tab.get("ownerAgentId").and_then(Value::as_str).unwrap_or_default();
                        Some((tab.get("id")?.as_str()?.to_string(), owner.to_string()))
                    })
                    .collect()
            })
            .unwrap_or_default();
        let private: HashSet<String> = display
            .get("privateTabIds")
            .and_then(Value::as_array)
            .map(|ids| ids.iter().filter_map(Value::as_str).map(str::to_string).collect())
            .unwrap_or_default();
        let members: std::collections::HashMap<String, MemberSummary> = {
            let store = self.store.lock();
            store.list_members().unwrap_or_default().into_iter().map(|member| (member.id.clone(), member)).collect()
        };
        let hidden_for = self.hidden_tabs_for(&owners, &private);
        if let Some(gateway) = self.routes.browser_view() {
            gateway.close_refused(|member_id, tab_id| {
                members.get(member_id).is_none_or(|member| member.disabled) || hidden_for(member_id).contains(tab_id)
            });
        }
        let views: std::cell::RefCell<std::collections::HashMap<String, Value>> = std::cell::RefCell::default();
        self.events.send_each(|capabilities, member_id| {
            let event = views
                .borrow_mut()
                .entry(member_id.to_string())
                .or_insert_with(|| {
                    let hidden = hidden_for(member_id);
                    let visible = crate::api_routes::browser::visible_display(display, &|id| hidden.contains(id));
                    json!({ "type": "browser-changed", "tabs": visible["tabs"], "activeTabId": visible["activeTabId"] })
                })
                .clone();
            encode_for(&event, capabilities)
        });
        *self.browser_owners.lock().unwrap_or_else(PoisonError::into_inner) = owners.clone();
        *self.browser_private.lock().unwrap_or_else(PoisonError::into_inner) = private.clone();
        self.publish_browser_tab_states(display, &owners, &private);
    }

    /// `#endClosedAgentTabs` after a change of the access: each member gets the tabs that they see now, and loses the
    /// live view and the control of the other tabs.
    async fn refresh_browser_access(&self) {
        let Some(display) = self.browser_display.lock().unwrap_or_else(PoisonError::into_inner).clone() else { return };
        self.browser_events.lock().unwrap_or_else(PoisonError::into_inner).clear();
        self.publish_browser_changed(&display);
        let Some(gateway) = self.routes.browser_view() else { return };
        let hidden: std::collections::HashMap<String, HashSet<String>> = {
            let owners = self.browser_owners.lock().unwrap_or_else(PoisonError::into_inner).clone();
            let private = self.browser_private.lock().unwrap_or_else(PoisonError::into_inner).clone();
            let hidden_for = self.hidden_tabs_for(&owners, &private);
            let members = self.store.lock().list_members().unwrap_or_default();
            members.into_iter().filter(|member| !member.disabled).map(|member| (member.id.clone(), hidden_for(&member.id))).collect()
        };
        let refused = move |tab: &str, holder: &TabHolder| hidden.get(&holder.member_id).is_none_or(|hidden| hidden.contains(tab));
        gateway.port().release_member_control(Box::new(refused)).await;
    }

    /// The tabs that each member does not see (`hiddenTabTest`): the tabs of the agents hidden from the member, and the
    /// private tabs for a member who is not an owner or admin.
    fn hidden_tabs_for(
        &self,
        owners: &std::collections::HashMap<String, String>,
        private: &HashSet<String>,
    ) -> impl Fn(&str) -> HashSet<String> + '_ {
        let members: std::collections::HashMap<String, MemberSummary> = {
            let store = self.store.lock();
            store.list_members().unwrap_or_default().into_iter().map(|member| (member.id.clone(), member)).collect()
        };
        let owners = owners.clone();
        let private = private.clone();
        move |member_id: &str| -> HashSet<String> {
            let Some(member) = members.get(member_id) else {
                return owners.keys().chain(private.iter()).cloned().collect();
            };
            if codebot_team::auth::can_administer_server(Some(member.role)) {
                return HashSet::new();
            }
            let mut hidden = private.clone();
            if let Some(refused) = self.routes.tab_owner_refused_for(member) {
                hidden.extend(owners.iter().filter(|(_, owner)| refused(owner)).map(|(tab, _)| tab.clone()));
            }
            hidden
        }
    }

    /// Sends a browser state event when it changed: to each socket whose client has `capability`, as its member sees
    /// the tabs (`#eventFor`).
    fn publish_browser_state(
        &self,
        kind: &'static str,
        capability: &str,
        state: Value,
        owners: &std::collections::HashMap<String, String>,
        private: &HashSet<String>,
        visible: &dyn Fn(&Value, &dyn Fn(&str) -> bool) -> Value,
    ) {
        {
            let mut last = self.browser_events.lock().unwrap_or_else(PoisonError::into_inner);
            if last.get(kind) == Some(&state) {
                return;
            }
            last.insert(kind, state.clone());
        }
        let hidden_for = self.hidden_tabs_for(owners, private);
        self.events.send_each(|capabilities, member_id| {
            if !capability.is_empty() && !capabilities.contains(capability) {
                return None;
            }
            let hidden = hidden_for(member_id);
            let shown = visible(&state, &|id| hidden.contains(id));
            encode_for(&shown, capabilities)
        });
    }

    /// The state events of the browser's tabs: user control, page state, permissions, HTTP sign-in.
    fn publish_browser_tab_states(
        &self,
        display: &Value,
        owners: &std::collections::HashMap<String, String>,
        private: &HashSet<String>,
    ) {
        use crate::api_routes::browser as routes;
        let tabs = display.get("tabs").cloned().unwrap_or(Value::Array(Vec::new()));
        let all = |_: &str| false;
        let events: [(&'static str, &str, &str, fn(&Value, &dyn Fn(&str) -> bool) -> Vec<Value>); 4] = [
            ("browser-user-control-changed", routes::USER_CONTROL, "tabIds", routes::user_control_ids),
            ("browser-page-state-changed", routes::PAGE_STATE, "tabs", routes::page_states),
            ("browser-permissions-changed", routes::PERMISSIONS, "requests", routes::permission_requests),
            ("browser-http-sign-in-changed", routes::HTTP_SIGN_IN, "tabs", routes::http_sign_in_prompts),
        ];
        for (kind, capability, field, list) in events {
            let mut state = json!({ "type": kind });
            state[field] = Value::Array(list(&tabs, &all));
            let tabs = tabs.clone();
            self.publish_browser_state(kind, capability, state, owners, private, &move |_, hidden| {
                let mut shown = json!({ "type": kind });
                shown[field] = Value::Array(list(&tabs, hidden));
                shown
            });
        }
    }

    /// `browser-control-changed`: the agents' browser sessions, without the hidden tabs (`visibleControlState`).
    fn publish_browser_control(&self, state: &Value) {
        let owners = self.browser_owners.lock().unwrap_or_else(PoisonError::into_inner).clone();
        let private = self.browser_private.lock().unwrap_or_else(PoisonError::into_inner).clone();
        let event = json!({ "type": "browser-control-changed", "state": state });
        self.publish_browser_state("browser-control-changed", "browser-control", event, &owners, &private, &|event, hidden| {
            let sessions: Vec<Value> = event["state"]["sessions"]
                .as_array()
                .map(|sessions| {
                    sessions
                        .iter()
                        .filter(|session| !session.get("tabId").and_then(Value::as_str).is_some_and(hidden))
                        .cloned()
                        .collect()
                })
                .unwrap_or_default();
            let mut state = event["state"].clone();
            if state.is_object() {
                state["sessions"] = Value::Array(sessions);
            }
            json!({ "type": "browser-control-changed", "state": state })
        });
    }

    /// `#publishDirectTyping(sender, recipient, typing)`.
    pub(crate) fn publish_direct_typing(&self, sender: &str, recipient: &str, typing: bool) {
        let event = json!({
            "type": "team-direct-typing",
            "senderMemberId": sender,
            "recipientMemberId": recipient,
            "typing": typing,
        });
        self.send_to_members(&[sender, recipient], &event);
        if self.owner_among(&[sender, recipient])
            && let Some(listener) = self.on_direct.get()
        {
            listener("directTyping", &event);
        }
    }
}

impl Inner {
    fn live(&self) -> std::sync::MutexGuard<'_, Live> {
        self.live.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn host(&self) -> Option<Arc<HostService>> {
        self.host.get().and_then(Weak::upgrade)
    }

    /// `getPresence()`: a member is online with an open event socket whose link works (the owner also while the server
    /// runs).
    fn presence(&self) -> Value {
        let store = self.store.lock();
        let identity = store.identity();
        let members = if store.configured() { store.list_members().unwrap_or_default() } else { Vec::new() };
        drop(store);
        let live = self.live();
        let mut snapshot = presence_snapshot(
            identity.as_ref().map(|identity| identity.server_id.as_str()),
            &members,
            live.running,
            live.typing_agent_id.clone(),
            now_iso(),
        );
        drop(live);
        self.mark_connections(&mut snapshot);
        snapshot
    }

    /// The connected members are online; their typing agent shows when the owner's is not set.
    fn mark_connections(&self, snapshot: &mut Value) {
        let online = self.events.present_members();
        if let Some(list) = snapshot.get_mut("members").and_then(Value::as_array_mut) {
            for entry in list {
                let id = entry.get("id").and_then(Value::as_str).map(str::to_string);
                if let (Some(id), Some(entry)) = (id, entry.as_object_mut()) {
                    if online.contains(&id) {
                        entry.insert("online".into(), Value::Bool(true));
                    }
                    if entry.get("typingAgentId").is_none_or(Value::is_null)
                        && let Some(agent) = self.events.typing_agent(&id)
                    {
                        entry.insert("typingAgentId".into(), Value::String(agent));
                    }
                }
            }
        }
    }

    /// The presence for one member: typing to an agent that the member cannot see shows as no typing.
    fn presence_for(&self, snapshot: &Value, member_id: &str) -> Value {
        if let Some(guests) = &self.guests {
            return guests.presence_for(snapshot.clone(), member_id);
        }
        let mut snapshot = snapshot.clone();
        let plain_member = self.store.lock().member(member_id).is_none_or(|member| !codebot_team::auth::can_administer_server(Some(member.role)));
        for entry in snapshot.get_mut("members").and_then(Value::as_array_mut).into_iter().flatten() {
            if entry.get("typingAgentId").and_then(Value::as_str).is_some_and(|agent| !self.member_sees_agent(member_id, agent)) {
                entry["typingAgentId"] = Value::Null;
            }
            if plain_member && entry.get("id").and_then(Value::as_str) != Some(member_id) {
                hide_contact(entry);
            }
        }
        snapshot
    }

    /// `#publishPresence()`.
    pub(crate) fn publish_presence(&self) {
        self.broadcast_chat_colors();
        let snapshot = self.presence();
        if let Some(listener) = &self.on_presence {
            listener(&snapshot);
        }
        // Each member gets the presence without the agents that they cannot see.
        let views: std::collections::HashMap<String, Value> = self
            .events
            .online_members()
            .into_iter()
            .map(|member| {
                let event = json!({ "type": "team-presence", "snapshot": self.presence_for(&snapshot, &member) });
                (member, event)
            })
            .collect();
        self.events.send_each(|capabilities, member| encode_for(views.get(member)?, capabilities));
    }
}

fn hide_contact(entry: &mut Value) {
    let Some(fields) = entry.as_object_mut() else { return };
    let named = fields.get("name").and_then(Value::as_str).map(str::trim).filter(|name| !name.is_empty()).map(str::to_string);
    if fields.get("email").is_some_and(|email| !email.is_null()) {
        fields.insert("email".into(), Value::Null);
    }
    if fields.get("username").and_then(Value::as_str).is_some_and(|username| username.contains('@')) {
        fields.insert("username".into(), Value::String(named.unwrap_or_else(|| "member".to_string())));
    }
}

fn now_iso() -> String {
    codebot_team::store::iso_from_ms(codebot_team::store::system_clock())
}

impl TeamApi for LoopbackTeamApi {
    fn agent_level(&self, member: &MemberSummary, agent_id: &str) -> String {
        self.inner.routes.agent_level(member, agent_id)
    }

    fn project_sharing(&self) -> Option<Arc<crate::api_routes::project_sharing::ProjectSharing>> {
        self.inner.routes.project_sharing().cloned()
    }

    fn start(&self) -> BoxFuture<'_, HostResult<Option<u16>>> {
        Box::pin(async move {
            let mut slot = self.server.lock().await;
            if let Some(running) = slot.as_ref() {
                return Ok(Some(running.port()));
            }
            let routes: Arc<dyn Handler> = Arc::new(Routes(Arc::clone(&self.inner)));
            let listening = server::listen_loopback(routes, None).await.map_err(|error| match error.kind() {
                std::io::ErrorKind::AddrNotAvailable => HostError::text("error.team.bindFailed"),
                _ => HostError::plain(error.to_string()),
            })?;
            let port = listening.port();
            *slot = Some(listening);
            *self.port.lock().unwrap_or_else(PoisonError::into_inner) = Some(port);
            self.inner.live().running = true;
            let inner = Arc::downgrade(&self.inner);
            let heartbeat = tokio::spawn(async move {
                let mut ticks = tokio::time::interval(api_events::HEARTBEAT);
                ticks.tick().await;
                loop {
                    ticks.tick().await;
                    let Some(inner) = inner.upgrade() else { return };
                    inner.close_revoked(true);
                }
            });
            if let Some(old) = self.heartbeat.lock().unwrap_or_else(PoisonError::into_inner).replace(heartbeat) {
                old.abort();
            }
            drop(slot);
            self.inner.publish_presence();
            Ok(Some(port))
        })
    }

    fn stop(&self) -> BoxFuture<'_, HostResult<()>> {
        Box::pin(async move {
            let running = self.server.lock().await.take();
            {
                let mut live = self.inner.live();
                live.typing_agent_id = None;
            }
            if let Some(heartbeat) = self.heartbeat.lock().unwrap_or_else(PoisonError::into_inner).take() {
                heartbeat.abort();
            }
            self.inner.events.close_all();
            if let Some(gateway) = self.inner.routes.browser_view() {
                gateway.stop();
            }
            if let Some(running) = running {
                running.stop().await;
            }
            *self.port.lock().unwrap_or_else(PoisonError::into_inner) = None;
            self.inner.live().running = false;
            self.inner.publish_presence();
            Ok(())
        })
    }

    fn port(&self) -> Option<u16> {
        *self.port.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn presence(&self, server_id: Option<&str>, members: &[MemberSummary], now_iso: String) -> Value {
        let live = self.inner.live();
        let mut snapshot = presence_snapshot(server_id, members, live.running, live.typing_agent_id.clone(), now_iso);
        drop(live);
        self.inner.mark_connections(&mut snapshot);
        snapshot
    }

    fn refresh_presence(&self) {
        self.inner.check_tools();
        self.inner.refresh_presence();
    }

    fn refresh_identity(&self) {
        self.inner.refresh_identity();
    }

    fn refresh_appearance(&self) {
        self.inner.refresh_appearance();
    }

    fn agent_access_changed(&self) {
        self.inner.routes.access_changed();
    }

    fn session_path_changed(&self, session_id: &str, lost: bool) {
        self.inner.session_path_changed(session_id, lost);
    }

    fn session_closed(&self, session_id: &str) {
        self.inner.forget_phone(session_id);
    }

    fn end_member_tools(&self, member_id: &str) {
        self.inner.end_member_tools(member_id);
    }

    fn end_session_tools(&self, session_id: &str) {
        self.inner.end_session_tools(session_id);
    }

    fn end_all_tools(&self) {
        if let Some(tools) = self.inner.routes.remote_tools() {
            tools.end_all();
        }
    }

    fn set_local_typing(&self, agent_id: Option<String>, typing: bool) -> bool {
        let mut live = self.inner.live();
        let next = if typing && live.running { agent_id } else { None };
        if next == live.typing_agent_id {
            return false;
        }
        live.typing_agent_id = next;
        true
    }

    fn list_direct_threads(&self, member_id: &str) -> HostResult<Value> {
        self.inner.chat()?.list_threads(member_id)
    }

    fn read_direct_conversation(&self, member_id: &str, other_member_id: &str) -> HostResult<Value> {
        self.inner.require_direct_recipient(member_id, other_member_id)?;
        self.inner.chat()?.read_conversation(member_id, other_member_id)
    }

    fn read_direct_conversation_page(
        &self,
        member_id: &str,
        other_member_id: &str,
        anchor: &Value,
        limit: f64,
    ) -> HostResult<Value> {
        self.inner.require_direct_recipient(member_id, other_member_id)?;
        self.inner.chat()?.read_conversation_page(member_id, other_member_id, anchor, limit)
    }

    fn send_direct_message(&self, sender_member_id: &str, input: &Value) -> HostResult<Value> {
        let field = |name: &str| input.get(name).and_then(Value::as_str).unwrap_or_default().to_string();
        let recipient = field("memberId");
        self.inner.require_direct_recipient(sender_member_id, &recipient)?;
        let message =
            self.inner.chat()?.send_message(&field("clientMessageId"), sender_member_id, &recipient, &field("text"), now_iso())?;
        self.inner.publish_direct_message(&message);
        Ok(message)
    }

    fn mark_direct_read(&self, member_id: &str, other_member_id: &str, through_sequence: f64) -> HostResult<Value> {
        self.inner.require_direct_recipient(member_id, other_member_id)?;
        self.inner.chat()?.mark_read(member_id, other_member_id, through_sequence, now_iso())
    }

    fn set_local_direct_typing(&self, sender: &str, recipient: &str, typing: bool) -> HostResult<()> {
        self.inner.require_direct_recipient(sender, recipient)?;
        self.inner.publish_direct_typing(sender, recipient, typing);
        Ok(())
    }
}

// ------------------------------------------------------------------------------------------------------- routes

struct Routes(Arc<Inner>);

impl Handler for Routes {
    fn handle(&self, request: HttpRequest) -> HandlerFuture {
        let inner = Arc::clone(&self.0);
        Box::pin(async move { inner.answer(request).await })
    }
}

/// `#responseRoutes` entry: what `#json` reads to encode the answer.
struct RouteInfo {
    method: String,
    path: String,
    protocol: i64,
    capabilities: HashSet<String>,
}

impl RouteInfo {
    fn of(request: &HttpRequest) -> Self {
        let lookup = header_lookup(&request.headers);
        let protocol = support::request_protocol(&lookup);
        let capabilities = support::request_capabilities(&lookup).into_iter().collect();
        let path = split_target(&request.target).map_or_else(|| "/".to_string(), |(path, _)| path);
        Self { method: request.method.clone(), path, protocol, capabilities }
    }

    fn has(&self, capability: &str) -> bool {
        self.capabilities.contains(capability)
    }
}

enum Answer {
    Json(u16, Value),
    Empty(u16),
    Raw(HttpResponse),
}

impl From<RouteAnswer> for Answer {
    fn from(answer: RouteAnswer) -> Self {
        match answer {
            RouteAnswer::Json(status, value) => Self::Json(status, value),
            RouteAnswer::Empty(status) => Self::Empty(status),
            RouteAnswer::Raw(response) => Self::Raw(response),
        }
    }
}

/// The headers `#handle` sets before any route.
fn base_headers() -> Vec<(String, String)> {
    vec![("cache-control".into(), "no-store".into()), ("x-content-type-options".into(), "nosniff".into())]
}

impl Inner {
    async fn answer(self: Arc<Self>, request: HttpRequest) -> HttpResponse {
        if let Some(allowed) = self.allowed.get()
            && !split_target(&request.target).is_some_and(|(path, _)| allowed(&request.method, &path))
        {
            return if request.upgrade {
                HttpResponse::refused_upgrade(404)
            } else {
                HttpResponse { status: 404, headers: base_headers(), body: Vec::new(), accept: None }
            };
        }
        if request.upgrade {
            return self.upgrade(&request);
        }
        if let Some(guests) = &self.guests {
            let route = RouteInfo::of(&request);
            return match self.guest_answer(guests, &request, &route.path).await {
                Ok(Answer::Json(status, value)) => encode(&route, status, &value),
                Ok(Answer::Empty(status)) => HttpResponse { status, headers: base_headers(), body: Vec::new(), accept: None },
                Ok(Answer::Raw(response)) => response,
                Err(error) => encode(&route, error.status, &json!({ "error": error.message })),
            };
        }
        // `remoteScreen.handlesHttp(url)`: the viewer page and its grant, without a bearer token.
        if let Some(path) = split_target(&request.target).map(|(path, _)| path)
            && crate::remote_screen::handles_http(&path)
        {
            return match self.routes.remote_screen().filter(|screen| screen.served()) {
                Some(screen) => screen.http(&request, &path),
                None => HttpResponse { status: 404, headers: base_headers(), body: Vec::new(), accept: None },
            };
        }
        let route = RouteInfo::of(&request);
        match self.route(&request).await {
            Ok(Answer::Json(status, value)) => encode(&route, status, &value),
            Ok(Answer::Empty(status)) => HttpResponse { status, headers: base_headers(), body: Vec::new(), accept: None },
            Ok(Answer::Raw(response)) => response,
            Err(error) => encode(&route, error.status, &json!({ "error": self.failure_text(&request, error) })),
        }
    }

    /// `server.on("upgrade")`.
    fn upgrade(self: &Arc<Self>, request: &HttpRequest) -> HttpResponse {
        let path = split_target(&request.target).map_or_else(|| "/".to_string(), |(path, _)| path);
        let protocols: Vec<String> = request
            .header("sec-websocket-protocol")
            .unwrap_or_default()
            .split(',')
            .map(|value| codebot_team::js::js_trim(value).to_string())
            .collect();
        let offers = |name: &str| protocols.iter().any(|offered| offered == name);
        if self.app_version.is_some() && path == EVENTS_ROUTE && !offers(WEBSOCKET_PROTOCOL) {
            return HttpResponse::refused_upgrade(426);
        }
        if self.guests.is_some() && (path != EVENTS_ROUTE || !offers(WEBSOCKET_PROTOCOL)) {
            return HttpResponse::refused_upgrade(404);
        }
        // `browserView.handlesUpgrade(url)`: the live view stream authenticates with its session.
        if let Some(session_id) = crate::browser_view::stream_session_id(&path) {
            let Some(gateway) = self.routes.browser_view() else { return HttpResponse::refused_upgrade(401) };
            let query = split_target(&request.target).map(|(_, query)| query).unwrap_or_default();
            let store = self.store.clone();
            return gateway.upgrade(session_id, &query, &request.headers, |token| {
                store.lock().authenticate(token).map(|member| member.id)
            });
        }
        // `remoteScreen.handlesUpgrade(url)`: the screen stream authenticates with its session or its viewer cookie.
        if let Some(session_id) = crate::remote_screen::stream_session_id(&path) {
            let Some(screen) = self.routes.remote_screen() else { return HttpResponse::refused_upgrade(401) };
            return screen.upgrade(session_id, &request.headers);
        }
        let token = protocols.iter().find_map(|value| value.strip_prefix("codebot-token.")).unwrap_or_default();
        let member = if token.len() <= 512 { self.store.lock().authenticate(token) } else { None };
        if member.as_ref().is_none_or(|member| self.guests.is_some() && member.role != TeamRole::Member) {
            return HttpResponse::refused_upgrade(401);
        }
        let legacy = self.app_version.is_none() && TEST_LEGACY_PROTOCOLS.iter().any(|name| offers(name));
        if path == EVENTS_ROUTE && (offers(WEBSOCKET_PROTOCOL) || legacy) {
            // `handleProtocols`: the current protocol first, then the test protocols.
            let protocol = [WEBSOCKET_PROTOCOL, TEST_LEGACY_PROTOCOLS[0], TEST_LEGACY_PROTOCOLS[1]]
                .into_iter()
                .find(|name| offers(name))
                .map(str::to_string);
            let inner = Arc::clone(self);
            let token = token.to_string();
            let member_id = member.map(|member| member.id).unwrap_or_default();
            let chosen = protocol.clone();
            return HttpResponse::accept_socket(
                protocol,
                Arc::new(move |socket| {
                    inner.connect_events(socket, token.clone(), member_id.clone(), chosen.clone());
                }),
            );
        }
        if path == REMOTE_DESKTOP_UPGRADE_ROUTE {
            return HttpResponse::refused_upgrade(426);
        }
        HttpResponse::refused_upgrade(404)
    }

    async fn guest_answer(&self, guests: &Arc<GuestGate>, request: &HttpRequest, path: &str) -> Result<Answer, HttpError> {
        if crate::guest_door::front_route(&request.method, path) {
            return self.route(request).await;
        }
        let token = bearer_token(first_header_value(&request.headers, "authorization").as_deref());
        let session = token.as_deref().and_then(|token| self.store.lock().authenticate_session(token));
        let Some(session) = session else { return Err(HttpError::new(401, MSG_AUTHENTICATION_REQUIRED)) };
        let (path, query) = split_target(&request.target).unwrap_or_else(|| ("/".to_string(), Vec::new()));
        let host_request = HostRequest {
            method: request.method.clone(),
            target: request.target.clone(),
            headers: request.headers.clone(),
            body: Some(body_of(request)),
            too_large: request.body.is_none(),
            remote_address: request.remote_address.clone(),
            presence: None,
            session: None,
            public_only: false,
            rate_limit_source: None,
        };
        let request = crate::api_routes::RouteRequest::new(&self.front, &host_request, &path, &query, &session.member)
            .with_session(Some(session.session_id.as_str()));
        if GuestGate::is_guest(&session.member) {
            if crate::client_use::is_client_use(request.method, &path) {
                self.routes.session_use().record(&session.session_id, &session.member.id);
            }
            if crate::guest_door::notification_route(request.method, &path)
                && let Some(answer) = crate::api_routes::push::route_push(&request, self.routes.push()).await?
            {
                return Ok(answer.into());
            }
        }
        guests.answer(&request, &|_| self.presence()).await.map(Into::into)
    }

    /// The host, when an owner or an admin asks: only they change who is a member.
    fn host_for_admin(&self, request: &HttpRequest) -> Option<Arc<HostService>> {
        self.host().filter(|_| self.from_admin(request))
    }

    fn from_admin(&self, request: &HttpRequest) -> bool {
        let token = bearer_token(first_header_value(&request.headers, "authorization").as_deref());
        let member = token.and_then(|token| self.store.lock().authenticate(&token));
        member.is_some_and(|member| codebot_team::auth::can_administer_server(Some(member.role)))
    }

    /// The text of a failure for the person who asked: an owner or an admin of the host also reads the reason.
    fn failure_text(&self, request: &HttpRequest, error: HttpError) -> String {
        match error.reason {
            Some(reason) if self.from_admin(request) => reason.chars().take(REASON_LENGTH).collect(),
            _ => error.message,
        }
    }

    /// The front, then the routes the front leaves to the host.
    async fn route(&self, request: &HttpRequest) -> Result<Answer, HttpError> {
        let mut front_request = HostRequest {
            method: request.method.clone(),
            target: request.target.clone(),
            headers: request.headers.clone(),
            body: None,
            too_large: request.body.is_none(),
            remote_address: request.remote_address.clone(),
            presence: None,
            session: None,
            public_only: false,
            rate_limit_source: None,
        };
        if request.method == "GET" && split_target(&request.target).is_some_and(|(path, _)| path == "/v1/team/presence")
        {
            let token = bearer_token(first_header_value(&request.headers, "authorization").as_deref());
            let member = token.as_deref().and_then(|token| self.store.lock().authenticate(token));
            let snapshot = self.presence();
            // Without a member the front answers 401 and does not use the snapshot.
            front_request.presence = match member {
                Some(member) => Some(self.presence_for(&snapshot, &member.id)),
                None => Some(snapshot),
            };
        }
        let path = split_target(&request.target).map(|(path, _)| path);
        match (request.method.as_str(), path.as_deref()) {
            ("GET", Some("/v1/team/members")) => {
                if let Some(host) = self.host_for_admin(request)
                    && let Err(error) = host.list_members().await
                {
                    tracing::warn!(error = %error.message, "The members were not read from the account.");
                }
            }
            ("POST", Some("/v1/team/people")) => {
                if let Some(host) = self.host_for_admin(request) {
                    host.refresh_members().await;
                }
            }
            _ => {}
        }
        let mut outcome = self.front.handle(&front_request);
        if outcome == Outcome::NeedBody {
            front_request.body = Some(body_of(request));
            outcome = self.front.handle(&front_request);
        }
        match outcome {
            Outcome::Json { status, value, effects } => {
                self.apply(effects).await;
                Ok(Answer::Json(status, value))
            }
            Outcome::Empty { status, effects } => {
                self.apply(effects).await;
                Ok(Answer::Empty(status))
            }
            Outcome::NeedBody | Outcome::NeedState => Err(HttpError::new(500, text("error.team.requestFailed"))),
            Outcome::Unmatched => {
                front_request.body = Some(body_of(request));
                self.host_routes(&front_request).await
            }
        }
    }

    /// The phone of a session whose link broke gets its notifications as pushes, until the link works again, and the
    /// person shows as offline a little later. The Signal service keeps the place of a device for 10 minutes, so the end
    /// of its event socket comes too late for that.
    fn session_path_changed(self: &Arc<Self>, session_id: &str, lost: bool) {
        self.link_changed(session_id, lost);
        if let Some(live) = self.routes.live_activity() {
            if lost { live.disconnected(session_id) } else { live.reconnected(session_id) }
        }
        if let Some(push) = self.routes.push() {
            if lost { push.disconnected(session_id) } else { push.reconnected(session_id) }
        }
    }

    fn check_tools(&self) {
        if let Some(tools) = self.routes.remote_tools() {
            tools.sweep();
        }
    }

    fn end_member_tools(&self, member_id: &str) {
        if let Some(tools) = self.routes.remote_tools() {
            tools.end_member(member_id);
        }
    }

    fn end_session_tools(&self, session_id: &str) {
        if let Some(tools) = self.routes.remote_tools() {
            tools.end_session(session_id);
        }
    }

    fn forget_phone(&self, session_id: &str) {
        if let Some(live) = self.routes.live_activity() {
            live.remove(session_id);
        }
        if let Some(push) = self.routes.push() {
            push.remove(session_id);
        }
    }

    /// `applyRustEffects`.
    async fn apply(&self, effects: Vec<Effect>) {
        for effect in effects {
            let done = match effect {
                Effect::RefreshPresence => {
                    self.check_tools();
                    self.refresh_presence();
                    Ok(())
                }
                Effect::RevokeRemoteScreenMember { member_id } => {
                    self.end_member_tools(&member_id);
                    self.screen.revoke_member(member_id).await
                }
                Effect::RevokeRemoteScreenSession { session_id } => {
                    self.end_session_tools(&session_id);
                    self.forget_phone(&session_id);
                    self.screen.revoke_team_session(session_id).await
                }
                Effect::ReleaseBrowserControlMember { member_id } => {
                    self.browser.release_user_control_held_by(ControlHolder::Member(member_id));
                    Ok(())
                }
                Effect::ReleaseBrowserControlSession { session_id } => {
                    self.browser.release_user_control_held_by(ControlHolder::Session(session_id));
                    Ok(())
                }
                Effect::RevokeBrowserViewSession { session_id } => {
                    if let Some(gateway) = self.routes.browser_view() {
                        gateway.revoke_team_session(&session_id);
                    }
                    self.browser.revoke_view_session(session_id).await
                }
                Effect::SessionRevoked { session_id } => match self.host() {
                    Some(host) => host.revoke_web_rtc_session(&session_id).await,
                    None => Ok(()),
                },
                Effect::CloseRemoteSession { session_id } => {
                    self.store.lock().close_remote_session(&session_id);
                    Ok(())
                }
            };
            if let Err(error) = done {
                tracing::warn!(error = %error.message, "A Team API request effect failed");
            }
        }
    }

    /// The routes of `routeTeam` that TS runs with the host's callbacks, the logo file, the account routes, and the
    /// final 404.
    async fn host_routes(&self, request: &HostRequest) -> Result<Answer, HttpError> {
        let (path, query) = split_target(&request.target).unwrap_or_else(|| ("/".to_string(), Vec::new()));
        let method = request.method.as_str();
        let protocol = support::request_protocol(header_lookup(&request.headers));
        if method == "POST" && (path == "/v1/join/account" || path == "/v1/auth/account") {
            return self.account_route(request, &path, protocol).await;
        }
        let token = bearer_token(first_header_value(&request.headers, "authorization").as_deref());
        let session = token.as_deref().and_then(|token| self.store.lock().authenticate_session(token));
        let Some(session) = session else { return Err(HttpError::new(401, MSG_AUTHENTICATION_REQUIRED)) };
        let member = &session.member;
        if crate::client_use::is_client_use(method, &path) {
            self.routes.session_use().record(&session.session_id, &member.id);
        }
        let actor = || Some(crate::service::audit_name(member));
        if method == "POST" && path == "/v1/team/leave" {
            let host = self.required_host()?;
            host.remove_member_with(&member.id, actor(), true).await.map_err(http_error)?;
            return Ok(Answer::Empty(204));
        }
        if let Some(raw) = path.strip_prefix("/v1/team/members/").filter(|rest| !rest.is_empty() && !rest.contains('/')) {
            if method == "PATCH" {
                require_admin(member)?;
                let body = self.body(request, &path, protocol)?;
                let role = match body.get("role") {
                    None => None,
                    Some(Value::String(role)) if role == "admin" => Some(TeamRole::Admin),
                    Some(Value::String(role)) if role == "member" => Some(TeamRole::Member),
                    Some(_) => return Err(HttpError::new(400, "Invalid role.")),
                };
                let disabled = match body.get("disabled") {
                    None => None,
                    Some(Value::Bool(flag)) => Some(*flag),
                    Some(_) => return Err(HttpError::new(400, "disabled must be a boolean.")),
                };
                let member_id = path_identifier(raw, "memberId")?;
                let host = self.required_host()?;
                let updated = host.update_member(&member_id, role, disabled, actor()).await.map_err(http_error)?;
                return Ok(Answer::Json(200, updated));
            }
            if method == "DELETE" {
                require_admin(member)?;
                let member_id = path_identifier(raw, "memberId")?;
                let host = self.required_host()?;
                host.remove_member(&member_id, actor()).await.map_err(http_error)?;
                return Ok(Answer::Empty(204));
            }
        }
        if method == "POST" && path == "/v1/team/invites" {
            require_admin(member)?;
            let body = self.body(request, &path, protocol)?;
            let role = string_field(&body, "role", false, IDENTIFIER_LIMIT)?;
            let role = match role.as_str() {
                "admin" => TeamRole::Admin,
                "member" => TeamRole::Member,
                _ => return Err(HttpError::new(400, "Invalid role.")),
            };
            let email = nullable_string(&body, "email", EMAIL_LIMIT)?;
            let permanent = match body.get("permanent") {
                None => None,
                Some(Value::Bool(flag)) => Some(*flag),
                Some(_) => return Err(HttpError::new(400, "Invalid invitation.")),
            };
            let host = self.required_host()?;
            // `...(permanent ? { permanent } : {})`: only `true` is passed on.
            let created =
                host.create_invite(role, email, permanent.filter(|flag| *flag)).await.map_err(http_error)?;
            return Ok(Answer::Json(201, created));
        }
        if method == "GET" && path == "/v1/team/logo" {
            return self.logo(&query).await;
        }
        if let Some(answer) = self.direct_routes(request, &path, &query, protocol, &member.id)? {
            return Ok(answer);
        }
        if path.starts_with("/v1/remote-screen/")
            && let Some(answer) = self.remote_screen_routes(request, &path, protocol, member, &session.session_id).await?
        {
            return Ok(answer);
        }
        if self.agents_silent.load(Ordering::SeqCst) && !ROUTES_WITHOUT_AGENTS.iter().any(|group| path.starts_with(group)) {
            return Err(HttpError::new(503, text("error.host.agentsSilent")));
        }
        if let Some(answer) = self.routes.route(&self.front, request, &path, &query, member, Some(session.session_id.as_str())).await? {
            return Ok(answer.into());
        }
        Err(HttpError::new(404, text("error.team.routeNotFound")))
    }

    /// `routeRemoteScreen`: the routes of the remote screen (`None`: not one of them).
    async fn remote_screen_routes(
        &self,
        request: &HostRequest,
        path: &str,
        protocol: i64,
        member: &MemberSummary,
        session_id: &str,
    ) -> Result<Option<Answer>, HttpError> {
        use crate::remote_screen::ScreenError;
        let method = request.method.as_str();
        let fail = |error: ScreenError| Ok(Some(Answer::Json(error.status, error.body())));
        let unavailable = |key: &str| ScreenError { status: 503, code: Some("host_unavailable"), message: text(key) };
        let screen = self.routes.remote_screen().filter(|screen| screen.served());
        if method == "POST" && (path == "/v1/remote-screen/setup" || path == "/v1/remote-screen/test") {
            if protocol < 4 {
                return fail(ScreenError {
                    status: 426,
                    code: Some("protocol_mismatch"),
                    message: text("error.remote.desktopSetupClientUpdate"),
                });
            }
            if let Some(screen) = screen
                && let Err(error) = screen.require_control_role(member)
            {
                return fail(error);
            }
            let setup = path.ends_with("setup");
            let Some(screen) = screen else {
                let key = if setup { "error.remote.desktopSetupUnavailable" } else { "error.remote.desktopTestUnavailable" };
                return fail(unavailable(key));
            };
            let body = self.body(request, path, protocol)?;
            let answer = if setup {
                if !body.is_empty() {
                    return fail(ScreenError {
                        status: 400,
                        code: Some("protocol_mismatch"),
                        message: "Invalid remote desktop setup request.".to_string(),
                    });
                }
                screen.check_setup().await
            } else {
                let action = body.get("action").and_then(Value::as_str).unwrap_or_default();
                if !matches!(action, "start" | "status" | "stop") {
                    return Err(HttpError::new(400, "Invalid remote desktop test action."));
                }
                let test_session = string_field(&body, "sessionId", false, IDENTIFIER_LIMIT)?;
                screen.test(&test_session, &member.id, action).await
            };
            return match answer {
                Ok(value) => Ok(Some(Answer::Json(200, value))),
                Err(error) => fail(error),
            };
        }
        // "Allow access when this computer is locked", for the owner at another computer.
        if method == "POST" && (path == "/v1/remote-screen/locked-access" || path == "/v1/remote-screen/locked-access/status") {
            if member.role != TeamRole::Owner {
                return fail(ScreenError { status: 403, code: None, message: text("error.remote.lockedAccessOwnerOnly") });
            }
            let Some(screen) = screen else { return fail(unavailable("error.remote.controlUnavailable")) };
            let body = self.body(request, path, protocol)?;
            let answer = if path.ends_with("status") {
                screen.locked_access_value().await
            } else {
                let Some(enabled) = body.get("enabled").and_then(Value::as_bool) else {
                    return Err(HttpError::new(400, "A valid JSON object is required."));
                };
                screen.set_locked_access(enabled).await
            };
            return match answer {
                Ok(value) => Ok(Some(Answer::Json(200, value))),
                Err(error) => fail(error),
            };
        }
        if method == "GET" && path == "/v1/remote-screen/capabilities" {
            let Some(screen) = screen else { return fail(unavailable("error.remote.controlUnavailable")) };
            return match screen.capabilities_value().await {
                Ok(value) => Ok(Some(Answer::Json(200, value))),
                Err(error) => fail(error),
            };
        }
        if method == "POST" && path == "/v1/remote-screen/sessions" {
            let Some(screen) = screen else { return fail(unavailable("error.remote.controlUnavailable")) };
            if let Err(error) = screen.require_control_role(member) {
                return fail(error);
            }
            let base = public_http_base_url(&request.headers)?;
            let server_id = self.store.lock().identity().map(|identity| identity.server_id);
            return match screen.create_session(member, session_id, server_id, &base).await {
                Ok(value) => Ok(Some(Answer::Json(201, value))),
                Err(error) => fail(error),
            };
        }
        if method == "PUT" && path == "/v1/remote-screen/display" {
            let Some(screen) = screen else { return fail(unavailable("error.remote.controlUnavailable")) };
            if let Err(error) = screen.require_control_role(member) {
                return fail(error);
            }
            let body = self.body(request, path, protocol)?;
            let display_id = string_field(&body, "displayId", false, IDENTIFIER_LIMIT)?;
            return match screen.select_display(member, &display_id).await {
                Ok(()) => Ok(Some(Answer::Empty(204))),
                Err(error) => fail(error),
            };
        }
        if method == "DELETE"
            && let Some(raw) = path.strip_prefix("/v1/remote-screen/sessions/").filter(|rest| !rest.is_empty() && !rest.contains('/'))
        {
            let Some(screen) = screen else { return fail(unavailable("error.remote.controlUnavailable")) };
            let closed = path_identifier(raw, "sessionId")?;
            if !screen.close_member_session(&closed, &member.id) {
                return fail(ScreenError {
                    status: 404,
                    code: Some("session_expired"),
                    message: text("error.remote.controlSessionNotFound"),
                });
            }
            return Ok(Some(Answer::Empty(204)));
        }
        Ok(None)
    }

    /// `POST /v1/join/account` and `POST /v1/auth/account` of `#handle`: the account of the ticket joins with an
    /// invitation, or signs in.
    async fn account_route(&self, request: &HostRequest, path: &str, protocol: i64) -> Result<Answer, HttpError> {
        let body = self.body(request, path, protocol)?;
        let identity = self.store.lock().identity();
        let user = match (identity, self.redeem.get()) {
            (Some(identity), Some(redeem)) => {
                let ticket = string_field(&body, "accountTicket", false, IDENTIFIER_LIMIT)?;
                redeem(ticket, identity.server_id).await.map_err(http_error)?
            }
            // No identity: `null`; no `redeemCentralTicket`: `undefined`.
            _ => None,
        };
        let Some(user) = user else { return Err(HttpError::new(401, text("error.team.signInRequired"))) };
        self.front.check_rate(request, &user.email)?;
        let store_error = |error: codebot_team::store::StoreError| HttpError::new(400, error.0);
        if path == "/v1/join/account" {
            let token = string_field(&body, "inviteToken", false, IDENTIFIER_LIMIT)?;
            let joined = self.store.lock().accept_invite_with_account(&token, &user).map_err(store_error)?;
            return Ok(Answer::Json(201, json!(joined)));
        }
        let signed_in = self.store.lock().login_with_account(&user).map_err(store_error)?;
        Ok(Answer::Json(200, json!(signed_in)))
    }

    /// `routeDirect` (`route-direct.ts`) with the methods of the server (`listDirectThreads`, ...).
    fn direct_routes(
        &self,
        request: &HostRequest,
        path: &str,
        query: &[(String, String)],
        protocol: i64,
        member_id: &str,
    ) -> Result<Option<Answer>, HttpError> {
        let method = request.method.as_str();
        if method == "GET" && path == "/v1/direct/threads" {
            let threads = self.chat().and_then(|chat| chat.list_threads(member_id)).map_err(http_error)?;
            return Ok(Some(Answer::Json(200, threads)));
        }
        if method == "POST" && path == "/v1/direct/messages" {
            let body = self.body(request, path, protocol)?;
            let recipient = string_field(&body, "memberId", false, IDENTIFIER_LIMIT)?;
            let message_text = string_field(&body, "text", false, DIRECT_MESSAGE_TEXT_LIMIT)?;
            let client_message_id = string_field(&body, "clientMessageId", false, IDENTIFIER_LIMIT)?;
            self.require_direct_recipient(member_id, &recipient).map_err(http_error)?;
            let message = self
                .chat()
                .and_then(|chat| chat.send_message(&client_message_id, member_id, &recipient, &message_text, now_iso()))
                .map_err(http_error)?;
            self.publish_direct_message(&message);
            return Ok(Some(Answer::Json(201, message)));
        }
        // `^/v1/direct/conversations/([^/]+)(?:/(read|page))?$`
        let Some(rest) = path.strip_prefix("/v1/direct/conversations/") else { return Ok(None) };
        let (raw, tail) = match rest.split_once('/') {
            Some((raw, tail)) if tail == "read" || tail == "page" => (raw, Some(tail)),
            Some(_) => return Ok(None),
            None => (rest, None),
        };
        if raw.is_empty() {
            return Ok(None);
        }
        match (method, tail) {
            ("GET", None) => {
                let other = path_identifier(raw, "memberId")?;
                self.require_direct_recipient(member_id, &other).map_err(http_error)?;
                let conversation =
                    self.chat().and_then(|chat| chat.read_conversation(member_id, &other)).map_err(http_error)?;
                Ok(Some(Answer::Json(200, conversation)))
            }
            ("POST", Some("read")) => {
                let body = self.body(request, path, protocol)?;
                let through = body
                    .get("throughSequence")
                    .and_then(Value::as_f64)
                    .filter(|value| codebot_team::js::is_safe_integer(*value))
                    .ok_or_else(|| HttpError::new(400, "Invalid direct-message read boundary."))?;
                let other = path_identifier(raw, "memberId")?;
                self.require_direct_recipient(member_id, &other).map_err(http_error)?;
                let state = self
                    .chat()
                    .and_then(|chat| chat.mark_read(member_id, &other, through, now_iso()))
                    .map_err(http_error)?;
                Ok(Some(Answer::Json(200, state)))
            }
            ("GET", Some("page")) => {
                let other = path_identifier(raw, "memberId")?;
                let anchor = page_anchor(query)?;
                let limit = page_limit(query)?;
                self.require_direct_recipient(member_id, &other).map_err(http_error)?;
                let page = self
                    .chat()
                    .and_then(|chat| chat.read_conversation_page(member_id, &other, &anchor, limit))
                    .map_err(http_error)?;
                Ok(Some(Answer::Json(200, page)))
            }
            _ => Ok(None),
        }
    }

    fn body(&self, request: &HostRequest, path: &str, protocol: i64) -> Result<Map<String, Value>, HttpError> {
        self.front.read_json(request, path, protocol)?.ok_or_else(|| HttpError::new(500, text("error.team.requestFailed")))
    }

    fn required_host(&self) -> Result<Arc<HostService>, HttpError> {
        self.host().ok_or_else(|| HttpError::new(503, text("error.team.inviteServiceUnavailable")))
    }

    /// `GET /v1/team/logo`.
    async fn logo(&self, query: &[(String, String)]) -> Result<Answer, HttpError> {
        let logo = self.store.lock().resolve_logo();
        let wanted = query.iter().find(|(key, _)| key == "v").map(|(_, value)| value.as_str()).filter(|v| !v.is_empty());
        let Some(logo) = logo.filter(|logo| wanted.is_none_or(|version| version == logo.version)) else {
            return Ok(Answer::Json(404, json!({ "error": text("error.team.logoNotFound") })));
        };
        let bytes = tokio::fs::read(&logo.path).await.map_err(|error| http_error(HostError::plain(error.to_string())))?;
        Ok(Answer::Raw(HttpResponse {
            status: 200,
            headers: vec![
                ("content-type".into(), logo.mime_type),
                ("cache-control".into(), "private, max-age=31536000, immutable".into()),
                ("x-content-type-options".into(), "nosniff".into()),
            ],
            body: bytes,
            accept: None,
        }))
    }
}

/// `INPUT_LIMITS.directMessageText`.
const DIRECT_MESSAGE_TEXT_LIMIT: usize = 20_000;

/// `url.searchParams.get(name)`: the first value.
/// `publicHttpBaseUrl(request)`: the forwarded host (or the host) with the forwarded protocol.
fn public_http_base_url(headers: &[(String, String)]) -> Result<String, HttpError> {
    let forwarded = first_header_value(headers, "x-forwarded-host").filter(|host| !host.is_empty());
    let host = forwarded.or_else(|| first_header_value(headers, "host")).unwrap_or_default();
    let valid = !host.is_empty() && host.bytes().all(|b| b.is_ascii_alphanumeric() || b".:[]-".contains(&b));
    if !valid {
        return Err(HttpError::new(400, "A valid public host is required."));
    }
    let protocol = if first_header_value(headers, "x-forwarded-proto").as_deref() == Some("https") { "https" } else { "http" };
    Ok(format!("{protocol}://{host}"))
}

fn query_value<'a>(query: &'a [(String, String)], name: &str) -> Option<&'a str> {
    query.iter().find(|(key, _)| key == name).map(|(_, value)| value.as_str())
}

/// `pageAnchor(url)`.
fn page_anchor(query: &[(String, String)]) -> Result<Value, HttpError> {
    let before = query_value(query, "before").filter(|value| !value.is_empty());
    let around = query_value(query, "around").filter(|value| !value.is_empty());
    match (before, around) {
        (Some(_), Some(_)) => Err(HttpError::new(400, "Choose one conversation page anchor.")),
        (Some(cursor), None) => Ok(json!({ "type": "before", "cursor": cursor })),
        (None, Some(message_id)) => Ok(json!({ "type": "around", "messageId": message_id })),
        (None, None) => Ok(json!({ "type": "latest" })),
    }
}

/// `pageLimit(url)`.
fn page_limit(query: &[(String, String)]) -> Result<f64, HttpError> {
    let Some(raw) = query_value(query, "limit") else { return Ok(50.0) };
    match codebot_team::js::number_from_text(raw) {
        Some(value) if value.fract() == 0.0 && (1.0..=100.0).contains(&value) => Ok(value),
        _ => Err(HttpError::new(400, "The conversation page limit must be between 1 and 100.")),
    }
}

/// The body for the front: `readBodyWithin(request, JSON_LIMIT)` gave `null` for a larger body, which the front
/// sees as one byte over the limit (413).
fn body_of(request: &HttpRequest) -> Vec<u8> {
    request.body.clone().unwrap_or_else(|| vec![b' '; JSON_LIMIT + 1])
}

/// The catch block of `#handle`: a `TeamStoreError` is 400, an error with an HTTP status keeps it, and any other
/// error is a [`service_error`].
fn http_error(error: HostError) -> HttpError {
    if error.tag.as_deref() == Some("TeamStoreError") {
        return HttpError::new(400, error.message);
    }
    // `HttpError` (named `Error`) and `RemoteScreenError` keep their status; an `AuthApiError` is not expected.
    if let Some(status) = error.status.filter(|_| error.name != "AuthApiError") {
        return HttpError::new(status, error.message);
    }
    service_error(500, error.message)
}

/// `#json(response, status, value)`: the route codec of the peer, a trailing newline, and the headers of `#handle`.
fn encode(route: &RouteInfo, status: u16, value: &Value) -> HttpResponse {
    let encoded = if let Some(side) = team_side_route_codec(&route.path) {
        let options = SideOptions {
            history_extent: route.has("history-extent-v1"),
            channel_attention: route.has("channel-attention-v1"),
            agent_task_ui_blocks: route.has("agent-task-ui-blocks-v1"),
            channel_isolation: route.has("channel-isolation-v1"),
            channel_picture: route.has("channel-picture-v1"),
            channel_browser: route.has("channel-browser-v1"),
            channel_seen_subtasks: route.has("channel-seen-subtasks-v1"),
            channel_task_waits: route.has("channel-task-waits-v1"),
            mcp_many_servers: route.has("mcp-many-servers-v1"),
            provider_many_accounts: route.has("provider-many-accounts-v1"),
            provider_account_usage_details: route.has("provider-account-usage-details-v1"),
            routine_results_whatsapp: route.has("routine-results-whatsapp-v1"),
            storage_workflow_files: route.has("storage-workflow-files-v1"),
            group_chat: route.has("group-chat-v1"),
        };
        side.response(&route.path, status, value, &options).map(|value| codebot_team::js::stringify(&value)).ok()
    } else {
        let options = HttpCodecOptions {
            agent_create_model: false,
            response: ResponseOptions {
                preserve_semantic_tags: route.has("installed-skills"),
                history_extent: route.has("history-extent-v1"),
                ui_blocks: route.has("ui-blocks-v1"),
                subagents: route.has("subagents-v1"),
                prompt_multi_select: route.has("prompt-multi-select-v1"),
                video_generation: route.has("video-generation-v1"),
                usage_tertiary: route.has("usage-tertiary-v1"),
                usage_groups: route.has("usage-groups-v1"),
                usage_read_failed: route.has("usage-read-failed-v1"),
                agent_pending_runtime: route.has("agent-pending-runtime-v1"),
                memory_changes: route.has("memory-changes-v1"),
                queue_hold: route.has("queue-hold-v1"),
                queue_hold_sign_in: route.has("queue-hold-sign-in-v1"),
            },
        };
        team_http_codec(Some(route.protocol)).encode_response(&route.method, &route.path, status, value, &options).ok()
    };
    // A value the codec refuses is a failed request (`#json` throws inside the catch of `#handle`).
    let (status, body) = match encoded {
        Some(body) => (status, body),
        None => {
            tracing::error!(method = %route.method, path = %route.path, "The answer of a Team API route has a wrong shape");
            (500, codebot_team::js::stringify(&json!({ "error": text("error.team.requestFailed") })))
        }
    };
    let mut headers = base_headers();
    headers.push(("content-type".into(), "application/json; charset=utf-8".into()));
    HttpResponse { status, headers, body: format!("{body}\n").into_bytes(), accept: None }
}
