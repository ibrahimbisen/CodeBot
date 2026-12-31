//! The host channels against a host in a temporary data folder and a fake account (the fake of
//! `tools/record-host.ts`): the Electron recording `tests/fixtures/host.json` replayed, plus the events and the start.
use std::path::Path;
use std::sync::{Arc, Mutex, OnceLock};

use async_trait::async_trait;
use codebot_app_services::{AppServices, CentralAuth, ServiceError};
use codebot_host::app::open_team_store;
use codebot_host::ports::{WebRtcGateway, 
    BoxFuture, HostResult, IdleRemoteScreen, LocalTeamApi, LockedScreenAccess, MemberStores, NoBrowser, NoRuntimeLockedAccess, TeamApi,
};
use codebot_host::rpc;
use codebot_host::service::{HostConfig, HostOptions, HostPorts, HostService, StatusListener, central_user};
use codebot_team::auth::TeamRole;
use codebot_team::store::{MemberSummary, SharedTeamStore};
use serde_json::{Map, Value, json};

const SELF_HOSTED_API_URL: &str = "https://api.example.test/";
const OFFICIAL_API_URL: &str = "https://api.codebot.example/";
const INVITE_TOKEN: &str = "tok_abcdefghijklmnopqrstuvwxyz012345";

fn user() -> Value {
    json!({ "id": "u1", "email": "owner@example.test", "name": "Owner", "avatarUrl": null })
}

#[derive(Default)]
struct Account {
    signed_in: Mutex<bool>,
    fail_register: Mutex<bool>,
    calls: Mutex<Vec<String>>,
    store: OnceLock<SharedTeamStore>,
    api_url: &'static str,
    bob: Mutex<Option<Value>>,
}

impl Account {
    fn call(&self, text: String) {
        self.calls.lock().unwrap().push(text);
    }
    fn owner_id(&self) -> String {
        let store = self.store.get().expect("the store").lock();
        store
            .list_members()
            .ok()
            .and_then(|members| members.into_iter().find(|member| member.role == TeamRole::Owner))
            .map_or_else(|| "none".to_string(), |owner| owner.id)
    }
}

#[async_trait]
impl CentralAuth for Account {
    async fn get_state(&self) -> Result<Value, ServiceError> {
        Ok(if *self.signed_in.lock().unwrap() {
            json!({ "status": "signed_in", "user": user() })
        } else {
            json!({ "status": "signed_out" })
        })
    }
    async fn get_signed_in_user(&self) -> Result<Value, ServiceError> {
        if *self.signed_in.lock().unwrap() { Ok(user()) } else { Err(ServiceError::sign_in_first()) }
    }
    async fn resolve_api_url(&self, path: &str) -> Result<String, ServiceError> {
        codebot_app_services::account::resolve_url(self.api_url, path)
    }
    async fn issue_remote_host_ticket(&self, _host_id: &str, _home: Option<Value>) -> Result<Value, ServiceError> {
        Ok(json!({ "signalUrl": "wss://signal.example.test", "ticket": "ticket" }))
    }
    async fn register_remote_host(&self, input: Value) -> Result<Value, ServiceError> {
        if *self.fail_register.lock().unwrap() {
            return Err(ServiceError::with_reference("The account service is down.", "http/503/unavailable"));
        }
        let automatic = input.get("automatic").and_then(Value::as_bool).unwrap_or(false);
        self.call(format!("register {} {automatic}", input["name"].as_str().unwrap_or_default()));
        Ok(Value::Null)
    }
    async fn hand_over_remote_host_key(&self, _host_id: &str, _handover: Value) -> Result<String, ServiceError> {
        Ok("accepted".into())
    }
    async fn list_remote_members(&self, _host_id: &str) -> Result<Vec<Value>, ServiceError> {
        self.call("list members".into());
        let owner = json!({
            "membershipId": self.owner_id(), "email": "owner@example.test", "name": "Owner", "avatarUrl": null,
            "role": "owner", "status": "active", "createdAt": 1_700_000_000_000_i64,
        });
        let mut bob = json!({
            "membershipId": "m2", "email": "bob@example.test", "name": "Bob", "avatarUrl": null, "chatColor": "blue",
            "role": "member", "status": "active", "createdAt": 1_700_000_100_000_i64,
        });
        match self.bob.lock().unwrap().clone() {
            Some(Value::Null) => return Ok(vec![owner]),
            Some(change) => bob.as_object_mut().unwrap().extend(change.as_object().cloned().unwrap_or_default()),
            None => {}
        }
        Ok(vec![owner, bob])
    }
    async fn update_remote_member(
        &self,
        _host_id: &str,
        membership_id: &str,
        role: &str,
        reactivate: bool,
    ) -> Result<(), ServiceError> {
        self.call(format!("update member {membership_id} {role} {reactivate}"));
        Ok(())
    }
    async fn remove_remote_member(&self, _host_id: &str, membership_id: &str) -> Result<(), ServiceError> {
        self.call(format!("remove member {membership_id}"));
        Ok(())
    }
    async fn list_remote_invites(&self, _host_id: &str) -> Result<Vec<Value>, ServiceError> {
        Ok(vec![
            json!({ "inviteId": "i1", "role": "member", "email": null, "expiresAt": 1_800_000_000_000_i64, "usedAt": null, "revokedAt": null, "permanent": false, "useCount": 0 }),
            json!({ "inviteId": "i2", "role": "admin", "email": "x@example.test", "expiresAt": 1_800_000_000_000_i64, "usedAt": 1_700_000_000_000_i64, "revokedAt": null, "permanent": true, "useCount": 3 }),
            json!({ "inviteId": "i3", "role": "member", "email": null, "expiresAt": 1_800_000_000_000_i64, "usedAt": null, "revokedAt": 1_700_000_000_000_i64, "permanent": false, "useCount": 0 }),
        ])
    }
    async fn create_remote_invite(&self, _host_id: &str, input: Value) -> Result<Value, ServiceError> {
        self.call(format!("create invite {}", input["role"].as_str().unwrap_or_default()));
        Ok(json!({ "inviteId": "i9", "token": INVITE_TOKEN, "expiresAt": 1_800_000_000_000_i64, "permanent": false, "useCount": 0 }))
    }
    async fn revoke_remote_invite(&self, invite_id: &str) -> Result<(), ServiceError> {
        self.call(format!("revoke invite {invite_id}"));
        Ok(())
    }
    async fn send_team_invite_email(&self, input: Value) -> Result<(), ServiceError> {
        self.call(format!("email {} {}", input["email"].as_str().unwrap_or_default(), input["role"].as_str().unwrap_or_default()));
        Ok(())
    }
    /// `record-host.ts` passes no `endRemoteSession`: ending the account's session is a no-op.
    async fn end_remote_session(&self, _session_id: &str) -> Result<(), ServiceError> {
        Ok(())
    }

    async fn update_remote_host_appearance(&self, _host_id: &str, _appearance: Value) -> Result<(), ServiceError> {
        self.call("appearance".into());
        Ok(())
    }
    async fn update_remote_host_logo(
        &self,
        _host_id: &str,
        _image: Option<(String, Vec<u8>)>,
        _version: Option<String>,
    ) -> Result<Option<String>, ServiceError> {
        self.call("logo".into());
        Ok(None)
    }
}

#[derive(Default)]
struct People(std::sync::atomic::AtomicUsize, Mutex<Vec<String>>, Mutex<Vec<String>>);

impl People {
    fn take_forgotten(&self) -> Vec<String> {
        std::mem::take(&mut *self.1.lock().unwrap())
    }
    fn take_ended_guests(&self) -> Vec<String> {
        std::mem::take(&mut *self.2.lock().unwrap())
    }
}

impl MemberStores for People {
    fn people_changed(&self) {
        self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    }
    fn forget_member_roles(&self, _host_id: &str, member_id: &str) -> codebot_host::ports::HostResult<()> {
        self.1.lock().unwrap().push(member_id.to_string());
        Ok(())
    }
    fn end_guest_access(&self, email: String) -> codebot_host::ports::BoxFuture<'_, ()> {
        self.2.lock().unwrap().push(email);
        Box::pin(std::future::ready(()))
    }
}

/// The Team API without a server. It counts how often the people of the host hear about each other.
#[derive(Default)]
struct Api(LocalTeamApi, std::sync::atomic::AtomicUsize, std::sync::atomic::AtomicUsize);

impl TeamApi for Api {
    fn start(&self) -> BoxFuture<'_, HostResult<Option<u16>>> {
        self.0.start()
    }
    fn stop(&self) -> BoxFuture<'_, HostResult<()>> {
        self.0.stop()
    }
    fn port(&self) -> Option<u16> {
        self.0.port()
    }
    fn presence(&self, server_id: Option<&str>, members: &[MemberSummary], now_iso: String) -> Value {
        self.0.presence(server_id, members, now_iso)
    }
    fn set_local_typing(&self, agent_id: Option<String>, typing: bool) -> bool {
        self.0.set_local_typing(agent_id, typing)
    }
    fn refresh_presence(&self) {
        self.1.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    }
    fn end_all_tools(&self) {
        self.2.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    }
}

struct Fixture {
    _dir: tempfile::TempDir,
    account: Arc<Account>,
    service: Arc<HostService>,
    statuses: Arc<Mutex<Vec<Value>>>,
    people: Arc<People>,
    api: Arc<Api>,
}

/// The host of `HostApp::new` on macOS (the platform of the recording), with the fake account.
async fn fixture(signed_in: bool) -> Fixture {
    fixture_at(signed_in, SELF_HOSTED_API_URL).await
}

async fn fixture_at(signed_in: bool, api_url: &'static str) -> Fixture {
    fixture_with(signed_in, api_url, None).await
}

struct Link;

impl WebRtcGateway for Link {
    fn prepare(&self) -> BoxFuture<'_, HostResult<()>> {
        Box::pin(std::future::ready(Ok(())))
    }
    fn start(&self, _host_id: String, _signal_url: String, _ticket: String, _local_api_port: Option<u16>) -> BoxFuture<'_, HostResult<()>> {
        Box::pin(std::future::ready(Ok(())))
    }
    fn stop(&self) -> BoxFuture<'_, HostResult<()>> {
        Box::pin(std::future::ready(Ok(())))
    }
    fn revoke_session(&self, _session_id: String) -> BoxFuture<'_, HostResult<()>> {
        Box::pin(std::future::ready(Ok(())))
    }
}

#[tokio::test(start_paused = true)]
async fn a_start_that_fails_while_the_account_service_is_away_is_tried_again() {
    let f = fixture_with(true, SELF_HOSTED_API_URL, Some(Arc::new(Link))).await;
    rpc::handle(&f.service, "host:configure", &json!({ "serverName": "Studio" })).await.expect("configured");
    *f.account.fail_register.lock().unwrap() = true;
    let started = rpc::handle(&f.service, "host:start", &Value::Null).await.expect("a status");
    assert_eq!(started["phase"], "error");
    tokio::time::sleep(std::time::Duration::from_secs(200)).await;
    *f.account.fail_register.lock().unwrap() = false;
    tokio::time::sleep(std::time::Duration::from_secs(61)).await;
    assert_eq!(f.service.get_status().to_value()["phase"], "online");
}

#[tokio::test]
async fn the_terminals_of_other_devices_end_when_the_host_stops_or_leaves_the_account() {
    let f = fixture_with(true, SELF_HOSTED_API_URL, Some(Arc::new(Link))).await;
    rpc::handle(&f.service, "host:configure", &json!({ "serverName": "Studio" })).await.expect("configured");
    let started = rpc::handle(&f.service, "host:start", &Value::Null).await.expect("a status");
    assert_eq!(started["phase"], "online");
    let ended = || f.api.2.load(std::sync::atomic::Ordering::SeqCst);
    let before = ended();
    f.service.unpublish_local_server().await.expect("not published");
    let after_unpublish = ended();
    assert!(after_unpublish > before);
    rpc::handle(&f.service, "host:stop", &Value::Null).await.expect("stopped");
    assert!(ended() > after_unpublish);
}

async fn fixture_with(signed_in: bool, api_url: &'static str, webrtc: Option<Arc<dyn WebRtcGateway>>) -> Fixture {
    let dir = tempfile::tempdir().expect("a temporary folder");
    let services = AppServices::not_ready();
    let account = Arc::new(Account { api_url, ..Account::default() });
    *account.signed_in.lock().unwrap() = signed_in;
    services.install_account(account.clone());
    let store = open_team_store(dir.path());
    account.store.set(store.clone()).ok();
    let locked: Arc<dyn LockedScreenAccess> = Arc::new(NoRuntimeLockedAccess { platform: "darwin".into() });
    let statuses = Arc::new(Mutex::new(Vec::new()));
    let seen = Arc::clone(&statuses);
    let on_status: StatusListener = Arc::new(move |status| seen.lock().unwrap().push(status.clone()));
    let people = Arc::new(People::default());
    let api = Arc::new(Api::default());
    let service = HostService::new(HostConfig {
        store,
        services,
        policy: Some(codebot_host::remote_control::policy_store(dir.path())),
        ports: HostPorts {
            screen: Arc::new(IdleRemoteScreen::new("darwin", false, false, Some(Arc::clone(&locked)))),
            api: api.clone(),
            webrtc,
            browser: Arc::new(NoBrowser),
            locked: Some(locked),
            members: people.clone(),
        },
        options: HostOptions::default(),
        on_status: Some(on_status),
    });
    if signed_in {
        service.apply_signed_in_account(central_user(&user())).await.expect("the account applies");
    }
    Fixture { _dir: dir, account, service, statuses, people, api }
}

fn is_iso(text: &str) -> bool {
    let bytes = text.as_bytes();
    text.len() == 24
        && text.ends_with('Z')
        && bytes[4] == b'-'
        && bytes[10] == b'T'
        && bytes[19] == b'.'
        && text.chars().filter(char::is_ascii_digit).count() == 17
}

fn normalize(value: Value, secrets: &[(String, &str)]) -> Value {
    match value {
        Value::String(text) => {
            if is_iso(&text) && !text.starts_with("2023-11-14") && !text.starts_with("2027-01-15") {
                return json!("<now>");
            }
            let mut text = text;
            for (secret, name) in secrets {
                if !secret.is_empty() {
                    text = text.replace(secret.as_str(), name);
                }
            }
            Value::String(text)
        }
        Value::Array(items) => Value::Array(items.into_iter().map(|item| normalize(item, secrets)).collect()),
        Value::Object(map) => {
            Value::Object(map.into_iter().map(|(key, item)| (key, normalize(item, secrets))).collect::<Map<_, _>>())
        }
        other => other,
    }
}

fn secrets(service: &HostService) -> Vec<(String, &'static str)> {
    let store = service.store().lock();
    let Some(identity) = store.identity() else { return Vec::new() };
    let owner = store
        .list_members()
        .ok()
        .and_then(|members| members.into_iter().find(|member| member.role == TeamRole::Owner))
        .map(|owner| owner.id)
        .unwrap_or_default();
    vec![
        (identity.server_id, "<server>"),
        (identity.fingerprint, "<fingerprint>"),
        (identity.public_key, "<key>"),
        (owner, "<owner>"),
    ]
}

async fn record(got: &mut Map<String, Value>, f: &Fixture, name: &str, channel: &str, payload: Value) {
    let before = secrets(&f.service);
    let answer = match rpc::handle(&f.service, channel, &payload).await {
        Ok(value) => {
            let mut all = before;
            all.extend(secrets(&f.service));
            json!({ "ok": normalize(value, &all) })
        }
        Err(error) => json!({ "error": error.ipc_text() }),
    };
    got.insert(name.into(), answer);
    let calls = std::mem::take(&mut *f.account.calls.lock().unwrap());
    got.insert(format!("{name} calls"), json!(calls));
}

/// The cases of `tools/record-host.ts`, answered by the Rust host and compared with the Electron recording.
#[tokio::test]
async fn the_answers_match_the_electron_recording() {
    let expected: Map<String, Value> =
        serde_json::from_str(include_str!("fixtures/host.json")).expect("tests/fixtures/host.json");
    let mut got = Map::new();
    let g = &mut got;
    {
        let f = fixture(false).await;
        let none = Value::Null;
        record(g, &f, "out status", "host:get-status", none.clone()).await;
        record(g, &f, "out presence", "host:get-presence", none.clone()).await;
        record(g, &f, "out sessions", "host:list-sessions", none.clone()).await;
        record(g, &f, "out members", "host:list-members", none.clone()).await;
        record(g, &f, "out invites", "host:list-invites", none.clone()).await;
        record(g, &f, "out policy", "host:get-remote-control-policy", none.clone()).await;
        record(g, &f, "out set policy", "host:set-remote-control-policy", json!({ "access": "admins", "askOnHost": false })).await;
        record(g, &f, "out policy after", "host:get-remote-control-policy", none.clone()).await;
        record(g, &f, "out bad policy", "host:set-remote-control-policy", json!({ "access": "all", "askOnHost": false })).await;
        record(g, &f, "out locked", "host:get-locked-screen-access", none.clone()).await;
        record(g, &f, "out set locked", "host:set-locked-screen-access", json!({ "enabled": true })).await;
        record(g, &f, "out bad locked", "host:set-locked-screen-access", json!({ "enabled": "yes" })).await;
        record(g, &f, "out stop control", "host:stop-remote-control", none.clone()).await;
        record(g, &f, "out recheck", "host:recheck-screen-recording", none.clone()).await;
        record(g, &f, "out configure", "host:configure", json!({ "serverName": "Studio" })).await;
        record(g, &f, "out configure bad", "host:configure", json!({ "serverName": "" })).await;
        record(g, &f, "out identity", "host:update-identity", json!({ "serverName": "Other" })).await;
        record(g, &f, "out rotate", "host:rotate-identity-key", none.clone()).await;
        record(g, &f, "out start", "host:start", none.clone()).await;
        record(g, &f, "out stop", "host:stop", none.clone()).await;
        record(g, &f, "out invite", "host:create-invite", json!({ "role": "member" })).await;
        record(g, &f, "out invite bad", "host:create-invite", json!({ "role": "owner" })).await;
        record(g, &f, "out revoke invite bad", "host:revoke-invite", json!({})).await;
        record(g, &f, "out remove bad", "host:remove-member", json!({ "memberId": 4 })).await;
        record(g, &f, "out revoke session", "host:revoke-session", json!("s1")).await;
        record(g, &f, "out revoke session bad", "host:revoke-session", json!({ "sessionId": "s1" })).await;
        record(g, &f, "out revoke invite", "host:revoke-invite", json!("i1")).await;
        record(g, &f, "out remove", "host:remove-member", json!("m1")).await;
        record(g, &f, "out update bad", "host:update-member", json!({ "memberId": "m1" })).await;
    }
    {
        let f = fixture(true).await;
        let none = Value::Null;
        record(g, &f, "in configure", "host:configure", json!({ "serverName": "Studio" })).await;
        record(g, &f, "in status", "host:get-status", none.clone()).await;
        record(g, &f, "in presence", "host:get-presence", none.clone()).await;
        record(g, &f, "in members", "host:list-members", none.clone()).await;
        record(g, &f, "in invites", "host:list-invites", none.clone()).await;
        record(g, &f, "in invite", "host:create-invite", json!({ "role": "member" })).await;
        record(g, &f, "in invite email", "host:create-invite", json!({ "role": "admin", "email": "new@example.test" })).await;
        record(g, &f, "in revoke invite", "host:revoke-invite", json!("i1")).await;
        let identity = json!({ "serverName": "Studio Two", "appearance": { "color": "green" } });
        record(g, &f, "in identity bad appearance", "host:update-identity", identity).await;
        record(g, &f, "in identity", "host:update-identity", json!({ "serverName": "Studio Two" })).await;
        let first = f.service.store().lock().list_members().unwrap()[0].id.clone();
        record(g, &f, "in update owner", "host:update-member", json!({ "memberId": first, "role": "member" })).await;
        record(g, &f, "in update bob", "host:update-member", json!({ "memberId": "m2", "role": "admin" })).await;
        record(g, &f, "in disable bob", "host:update-member", json!({ "memberId": "m2", "disabled": true })).await;
        record(g, &f, "in update nobody", "host:update-member", json!({ "memberId": "nobody", "role": "admin" })).await;
        record(g, &f, "in remove bob", "host:remove-member", json!("m2")).await;
        record(g, &f, "in remove nobody", "host:remove-member", json!("nobody")).await;
        record(g, &f, "in revoke session", "host:revoke-session", json!("s1")).await;
        record(g, &f, "in rotate", "host:rotate-identity-key", none.clone()).await;
        record(g, &f, "in sessions", "host:list-sessions", none.clone()).await;
        record(g, &f, "in stop", "host:stop", none.clone()).await;
        record(g, &f, "in status after stop", "host:get-status", none.clone()).await;
        *f.account.fail_register.lock().unwrap() = true;
        record(g, &f, "in identity fails", "host:update-identity", json!({ "serverName": "Studio Three" })).await;
        *f.account.signed_in.lock().unwrap() = false;
        record(g, &f, "in identity signed out", "host:update-identity", json!({ "serverName": "Studio Four" })).await;
    }
    {
        let f = fixture_at(true, OFFICIAL_API_URL).await;
        record(g, &f, "official configure", "host:configure", json!({ "serverName": "Studio" })).await;
        record(g, &f, "official invite", "host:create-invite", json!({ "role": "member" })).await;
        let email = json!({ "role": "admin", "email": "new@example.test" });
        record(g, &f, "official invite email", "host:create-invite", email).await;
        let permanent = json!({ "role": "member", "permanent": true });
        record(g, &f, "official invite permanent", "host:create-invite", permanent).await;
    }
    let mut differences = Vec::new();
    for (name, value) in &expected {
        if got.get(name) != Some(value) {
            differences.push(format!("{name}:\n  electron {value}\n  rust     {}", got.get(name).unwrap_or(&Value::Null)));
        }
    }
    assert!(differences.is_empty(), "{} differences:\n{}", differences.len(), differences.join("\n"));
    assert_eq!(got.len(), expected.len());
}

#[tokio::test]
async fn a_configured_host_sends_its_status_and_a_signed_in_start_needs_webrtc() {
    let f = fixture(true).await;
    rpc::handle(&f.service, "host:configure", &json!({ "serverName": "Studio" })).await.expect("configured");
    let statuses = f.statuses.lock().unwrap().clone();
    assert!(statuses.len() >= 2, "{statuses:?}");
    assert_eq!(statuses.last().unwrap()["message"], codebot_host::texts::text("status.host.registered"));
    assert_eq!(statuses.last().unwrap()["configured"], true);
    // `#startRuntimeOperation` catches the failed attempt and answers the status with phase `error`.
    let started = rpc::handle(&f.service, "host:start", &Value::Null).await.expect("a status");
    assert_eq!(started["phase"], "error");
    assert_eq!(started["message"], codebot_host::texts::text("error.host.webRtcNotConfigured"));
    let stopped = rpc::handle(&f.service, "host:stop", &Value::Null).await.expect("stopped");
    assert_eq!(stopped["phase"], "idle");
    assert_eq!(stopped["enabledOnLaunch"], false);
}

#[tokio::test]
async fn the_team_file_and_the_policy_are_kept_in_the_data_folder() {
    let f = fixture(true).await;
    rpc::handle(&f.service, "host:configure", &json!({ "serverName": "Studio" })).await.expect("configured");
    rpc::handle(&f.service, "host:set-remote-control-policy", &json!({ "access": "members", "askOnHost": true }))
        .await
        .expect("saved");
    let dir: &Path = f._dir.path();
    let policy: Value =
        serde_json::from_str(&std::fs::read_to_string(dir.join("codebot-remote-control-policy-v1.json")).unwrap()).unwrap();
    assert_eq!(policy, json!({ "version": 1, "access": "members", "askOnHost": true }));
    let reopened = open_team_store(dir);
    let identity = reopened.lock().identity().expect("the identity is kept");
    assert_eq!(identity.server_name, "Studio");
}

/// `channelPersonIsRemote`, `personCanAdminister` and `agentVisibleToMembers` (`host-service.ts` 2107-2130), read by
/// the channels and the tool router: the person at this app is never remote; a remote person administers only as an
/// enabled owner or admin; no agent is visible to members of an unconfigured team.
#[tokio::test]
async fn the_person_at_this_app_is_not_remote_and_remote_people_administer_by_role() {
    let signed_out = fixture(false).await;
    let service = &signed_out.service;
    assert!(!service.channel_person_is_remote("local"));
    assert!(service.channel_person_is_remote("local-user:u1"));
    assert!(service.person_can_administer("local"));
    assert!(!service.person_can_administer("someone"));
    assert!(!service.agent_visible_to_members("agent-1"));

    let signed_in = fixture(true).await;
    let service = &signed_in.service;
    assert!(!service.channel_person_is_remote("local-user:u1"));
    assert!(service.channel_person_is_remote("local-user:u2"));
    let owner = {
        let mut store = service.store().lock();
        store.configure("Test Server", "boss", "correct horse battery").expect("configure");
        store.owner_member_id().expect("an owner")
    };
    // The owner `boss` is not the signed-in account's member (`owner@example.test`), so it is remote, but it
    // administers.
    assert!(service.channel_person_is_remote(&owner));
    assert!(service.person_can_administer(&owner));
    assert!(!service.person_can_administer("member-gone"));
    // Only owners and admins: no member sees the agent (`LocalTeamApi` gives every member `manage`).
    assert!(!service.agent_visible_to_members("agent-1"));
}

#[tokio::test]
async fn the_app_learns_that_a_person_was_switched_off_or_removed() {
    let fixture = fixture(true).await;
    rpc::handle(&fixture.service, "host:configure", &json!({ "serverName": "Studio" })).await.expect("configured");
    let count = || fixture.people.0.load(std::sync::atomic::Ordering::SeqCst);
    let started = count();
    fixture.service.update_member("m2", None, Some(true), None).await.expect("switched off");
    let switched = count();
    assert!(switched > started);
    fixture.service.remove_member("m2", None).await.expect("removed");
    assert!(count() > switched);
}

#[tokio::test]
async fn a_person_who_took_an_invitation_and_never_connected_is_in_the_next_list_of_people() {
    let fixture = fixture(true).await;
    rpc::handle(&fixture.service, "host:configure", &json!({ "serverName": "Studio" })).await.expect("configured");
    let bob = || fixture.service.team_members().iter().any(|member| member["name"] == "Bob");
    let told = || fixture.api.1.load(std::sync::atomic::Ordering::SeqCst);
    let before = told();
    assert!(!bob());
    fixture.service.refresh_members().await;
    assert!(bob());
    assert_eq!(told(), before + 1, "the others do not hear that a person joined");
    fixture.service.refresh_members().await;
    assert_eq!(told(), before + 1);
}

async fn fixture_with_bob() -> Fixture {
    let fixture = fixture(true).await;
    rpc::handle(&fixture.service, "host:configure", &json!({ "serverName": "Studio" })).await.expect("configured");
    fixture.service.list_members().await.expect("the members");
    assert!(fixture.people.take_forgotten().is_empty());
    fixture
}

#[tokio::test]
async fn a_removal_made_on_another_computer_cleans_up_at_the_next_sync() {
    let fixture = fixture_with_bob().await;
    *fixture.account.bob.lock().unwrap() = Some(json!({ "status": "revoked" }));
    fixture.service.list_members().await.expect("the members");
    assert_eq!(fixture.people.take_forgotten(), ["m2"]);
    assert_eq!(fixture.people.take_ended_guests(), ["bob@example.test"]);
    fixture.service.list_members().await.expect("the members");
    assert!(fixture.people.take_ended_guests().is_empty());
}

#[tokio::test]
async fn the_removal_of_a_member_ends_the_chat_guest_access_of_the_same_person() {
    let fixture = fixture_with_bob().await;
    *fixture.account.bob.lock().unwrap() = Some(json!({ "status": "revoked" }));
    fixture.service.remove_member("m2", None).await.expect("removed");
    assert_eq!(fixture.people.take_ended_guests(), ["bob@example.test"]);
}

#[tokio::test]
async fn the_owner_can_keep_the_chat_guest_access_of_a_removed_member() {
    let fixture = fixture_with_bob().await;
    *fixture.account.bob.lock().unwrap() = Some(json!({ "status": "revoked" }));
    rpc::handle(&fixture.service, "host:remove-member", &json!({ "memberId": "m2", "keepChats": true })).await.expect("removed");
    assert!(fixture.people.take_ended_guests().is_empty());
    assert!(fixture.account.calls.lock().unwrap().iter().any(|call| call == "remove member m2"));
    fixture.service.list_members().await.expect("the members");
    assert!(fixture.people.take_ended_guests().is_empty());
}

#[tokio::test]
async fn a_person_who_left_the_account_list_is_cleaned_up_at_the_next_sync() {
    let fixture = fixture_with_bob().await;
    *fixture.account.bob.lock().unwrap() = Some(Value::Null);
    fixture.service.list_members().await.expect("the members");
    assert_eq!(fixture.people.take_forgotten(), ["m2"]);
}

#[tokio::test]
async fn a_person_who_came_back_while_the_host_did_not_look_is_cleaned_up_before_the_session_starts() {
    let fixture = fixture_with_bob().await;
    let lists = || fixture.account.calls.lock().unwrap().iter().filter(|call| *call == "list members").count();
    fixture.service.sync_members_after_access_change(4.0).await;
    assert!(fixture.people.take_forgotten().is_empty());
    let before = lists();
    fixture.service.sync_members_after_access_change(4.0).await;
    assert_eq!(lists(), before);
    *fixture.account.bob.lock().unwrap() = Some(json!({ "rejoinedAt": 1_700_000_200_000_i64 }));
    fixture.service.sync_members_after_access_change(5.0).await;
    assert_eq!(fixture.people.take_forgotten(), ["m2"]);
    fixture.service.sync_members_after_access_change(6.0).await;
    assert!(fixture.people.take_forgotten().is_empty());
}
