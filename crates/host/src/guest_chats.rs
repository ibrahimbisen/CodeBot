use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock, PoisonError, Weak};
use std::time::Duration;

use codebot_app_services::AppServices;
use codebot_team::auth::TeamRole;
use codebot_team::store::{CentralUser, MemberSummary, SharedTeamStore, TEAM_STORE_FILE, TeamStore, validate_server_name};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::api_routes::agents::TeamAgentApi;
use crate::api_server::LoopbackTeamApi;
use crate::error::HostError;
use crate::guest_door::{ChatPerson, GuestChatPort, GuestGate, guest_name};
use crate::ports::{BoxFuture, HostResult, IdleRemoteScreen, NoBrowser, NoMemberStores, TeamApi, WebRtcGateway, app_platform};
use crate::service::{HostConfig, HostOptions, HostPorts, HostService, from_service};
use crate::status::HostPhase;
use crate::texts::{Param, text_with};

const FILE: &str = "codebot-chat-guests-v1.json";
const FOLDER: &str = "guest-chats";
pub const NAME_PREFIX: &str = "Chat: ";
const NAME_FALLBACK: &str = "Chat: Group chat";
const NAME_LIMIT: usize = 32;
const CHECK: Duration = Duration::from_secs(60);
const LEAVE_PAUSE: Duration = Duration::from_millis(500);
pub const GUESTS_EVENT: &str = "chat-guests";

pub type GatewayAttach = Box<dyn FnOnce(&Arc<HostService>) + Send>;
pub type GuestLevel = Arc<dyn Fn(&str) -> Option<String> + Send + Sync>;
pub type GuestUse = Arc<dyn Fn(&str, &str) -> Option<u64> + Send + Sync>;

pub struct GuestDoorPush {
    pub channel_id: String,
    pub store: SharedTeamStore,
    pub level: GuestLevel,
    pub last_use: GuestUse,
}

pub type GuestPushFactory = Arc<dyn Fn(GuestDoorPush) -> Arc<dyn crate::api_routes::push::TeamPush> + Send + Sync>;
pub type GatewayFactory = Arc<dyn Fn(&Path, &SharedTeamStore) -> Option<(Arc<dyn WebRtcGateway>, GatewayAttach)> + Send + Sync>;

pub struct GuestChatsConfig {
    pub user_data: PathBuf,
    pub services: AppServices,
    pub app_version: Option<String>,
    pub main_store: SharedTeamStore,
    pub gateway: Option<GatewayFactory>,
    pub signal_home: Option<crate::webrtc::SignalHomeChoice>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct Record {
    account_id: String,
    channel_id: String,
    folder: Option<String>,
    server_id: Option<String>,
    may_ask_agents: bool,
    hidden: bool,
    closing: bool,
    levels: BTreeMap<String, String>,
    ending: Vec<String>,
}

struct Door {
    store: SharedTeamStore,
    service: Arc<HostService>,
    api: Arc<LoopbackTeamApi>,
    gate: Arc<GuestGate>,
}

#[derive(Default)]
struct State {
    loaded: bool,
    records: Vec<Record>,
    doors: HashMap<String, Arc<Door>>,
    user: Option<CentralUser>,
    leaving: HashSet<String>,
}

pub struct GuestChats {
    config: GuestChatsConfig,
    chats: OnceLock<Arc<dyn TeamAgentApi>>,
    push: OnceLock<GuestPushFactory>,
    state: Mutex<State>,
    turn: tokio::sync::Mutex<()>,
    watching: std::sync::atomic::AtomicBool,
    me: Weak<GuestChats>,
}

fn door_name(chat_name: &str) -> String {
    let plain: String = chat_name.chars().map(|c| if c.is_control() { ' ' } else { c }).collect();
    let mut name = NAME_PREFIX.to_string();
    for c in plain.split_whitespace().collect::<Vec<_>>().join(" ").chars() {
        if name.encode_utf16().count() + c.len_utf16() > NAME_LIMIT {
            break;
        }
        name.push(c);
    }
    let name = name.trim().to_string();
    if validate_server_name(&name).is_ok() { name } else { NAME_FALLBACK.to_string() }
}

fn unavailable() -> HostError {
    HostError::text("error.chat.guestUnavailable")
}

fn is_guest(member: &MemberSummary) -> bool {
    member.role == TeamRole::Member && !member.disabled
}

impl GuestChats {
    pub fn new(config: GuestChatsConfig) -> Arc<Self> {
        Arc::new_cyclic(|me| Self {
            config,
            chats: OnceLock::new(),
            push: OnceLock::new(),
            state: Mutex::default(),
            turn: tokio::sync::Mutex::new(()),
            watching: std::sync::atomic::AtomicBool::new(false),
            me: me.clone(),
        })
    }

    pub fn set_chats(&self, chats: Arc<dyn TeamAgentApi>) {
        if self.chats.set(chats).is_err() {
            return;
        }
        let me = self.me.clone();
        if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            runtime.spawn(async move {
                let Some(this) = me.upgrade() else { return };
                let user = this.state().user.clone();
                if user.is_some() {
                    this.apply_account(user).await;
                }
            });
        }
    }

    pub fn set_push(&self, factory: GuestPushFactory) {
        let _ = self.push.set(factory);
    }

    pub fn available(&self) -> bool {
        self.config.gateway.is_some() && self.chats.get().is_some()
    }

    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn file(&self) -> PathBuf {
        self.config.user_data.join(FILE)
    }

    fn load(&self) -> HostResult<()> {
        if self.state().loaded {
            return Ok(());
        }
        let records = match std::fs::read(self.file()) {
            Ok(bytes) => serde_json::from_slice(&bytes).map_err(|error| HostError::plain(format!("The chats with guests did not load: {error}")))?,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Vec::new(),
            Err(error) => return Err(HostError::plain(format!("The chats with guests did not load: {error}"))),
        };
        let mut state = self.state();
        if !state.loaded {
            state.records = records;
            state.loaded = true;
        }
        Ok(())
    }

    fn change<T>(&self, change: impl FnOnce(&mut Vec<Record>) -> T) -> HostResult<T> {
        self.load()?;
        let mut state = self.state();
        let mut next = state.records.clone();
        let answer = change(&mut next);
        if next != state.records {
            let path = self.file();
            let temporary = path.with_extension("json.tmp");
            let mut options = std::fs::OpenOptions::new();
            options.write(true).create(true).truncate(true);
            #[cfg(unix)]
            std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
            serde_json::to_vec_pretty(&next)
                .map_err(std::io::Error::other)
                .and_then(|bytes| std::io::Write::write_all(&mut options.open(&temporary)?, &bytes))
                .and_then(|()| std::fs::rename(&temporary, &path))
                .map_err(|error| HostError::plain(format!("The chats with guests were not saved: {error}")))?;
            state.records = next;
        }
        Ok(answer)
    }

    fn account_id(&self) -> Option<String> {
        self.state().user.as_ref().map(|user| user.id.clone())
    }

    fn mine(&self) -> Vec<Record> {
        if self.load().is_err() {
            return Vec::new();
        }
        let Some(account) = self.account_id() else { return Vec::new() };
        self.state().records.iter().filter(|record| record.account_id == account).cloned().collect()
    }

    fn record(&self, channel_id: &str) -> Option<Record> {
        self.mine().into_iter().find(|record| record.channel_id == channel_id)
    }

    fn edit(&self, channel_id: &str, edit: impl FnOnce(&mut Record)) -> HostResult<()> {
        let account = self.account_id().ok_or_else(unavailable)?;
        self.change(|records| {
            let index = records.iter().position(|record| record.account_id == account && record.channel_id == channel_id).unwrap_or_else(|| {
                records.push(Record { account_id: account.clone(), channel_id: channel_id.to_string(), ..Record::default() });
                records.len() - 1
            });
            edit(&mut records[index]);
        })
    }

    fn door(&self, channel_id: &str) -> Option<Arc<Door>> {
        let folder = self.record(channel_id)?.folder?;
        self.state().doors.get(&folder).cloned()
    }

    fn publish_doors(&self) {
        let ids: Vec<String> = match self.load() {
            Ok(()) => self.state().records.iter().filter_map(|record| record.server_id.clone()).collect(),
            Err(_) => Vec::new(),
        };
        self.config.services.servers().hide_servers(ids);
    }

    pub fn agent_event(&self, event: &Value) {
        let doors: Vec<Arc<Door>> = self.state().doors.values().cloned().collect();
        let roster = event.get("agents").and_then(Value::as_array).filter(|_| event["type"] == "agents-changed");
        for door in doors {
            door.api.agent_event(event, None);
            if roster.is_some_and(|agents| door.gate.looks_changed(agents)) {
                door.api.agent_event(&json!({ "type": "channel-people-changed", "channelId": door.gate.channel_id() }), None);
            }
        }
    }

    async fn build(&self, record: &Record, folder: &str, user: &CentralUser) -> HostResult<Arc<Door>> {
        if let Some(door) = self.state().doors.get(folder).cloned() {
            return Ok(door);
        }
        let chats = self.chats.get().cloned().ok_or_else(unavailable)?;
        let factory = self.config.gateway.clone().ok_or_else(unavailable)?;
        let root = self.config.user_data.join(FOLDER).join(folder);
        std::fs::create_dir_all(&root).map_err(|error| HostError::plain(format!("The chat for guests was not saved: {error}")))?;
        #[cfg(unix)]
        let _ = std::fs::set_permissions(&root, std::os::unix::fs::PermissionsExt::from_mode(0o700));
        let mut store = TeamStore::open_app(root.join(TEAM_STORE_FILE), None);
        store.initialize()?;
        let store = SharedTeamStore::new(store);
        let port = Arc::new(DoorPort { chats: self.me.clone(), channel_id: record.channel_id.clone(), store: store.clone() });
        let gate = GuestGate::new(&record.channel_id, chats, port);
        let events = self.config.services.clone();
        let channel_id = record.channel_id.clone();
        let api = Arc::new(LoopbackTeamApi::for_guests(
            store.clone(),
            self.config.app_version.clone(),
            Some(Arc::new(move |_| events.host_events().publish(GUESTS_EVENT, &json!([channel_id])))),
            Arc::clone(&gate),
        ));
        let (gateway, attach) = factory(&root, &store).ok_or_else(unavailable)?;
        let service = HostService::new(HostConfig {
            store: store.clone(),
            services: self.config.services.clone(),
            policy: None,
            ports: HostPorts {
                screen: Arc::new(IdleRemoteScreen::new(app_platform(), false, false, None)),
                api: Arc::clone(&api) as Arc<dyn TeamApi>,
                webrtc: Some(gateway),
                browser: Arc::new(NoBrowser),
                locked: None,
                members: Arc::new(NoMemberStores),
            },
            options: HostOptions { quiet: true, ..HostOptions::default() },
            on_status: None,
        });
        api.attach(&service);
        if let Some(factory) = self.push.get() {
            let chats = self.me.clone();
            let level_channel = record.channel_id.clone();
            let uses = Arc::clone(api.routes().session_use());
            let push = factory(GuestDoorPush {
                channel_id: record.channel_id.clone(),
                store: store.clone(),
                level: Arc::new(move |member_id| chats.upgrade()?.record(&level_channel)?.levels.get(member_id).cloned()),
                last_use: Arc::new(move |member_id, session_id| uses.last_elsewhere(member_id, session_id)),
            });
            api.routes().set_push(push);
        }
        if let Some(choice) = self.config.signal_home.clone() {
            service.set_signal_home_choice(choice);
        }
        attach(&service);
        service.apply_signed_in_account(Some(user.clone())).await?;
        let door = Arc::new(Door { store, service, api, gate });
        self.state().doors.insert(folder.to_string(), Arc::clone(&door));
        Ok(door)
    }

    async fn online(&self, channel_id: &str, door: &Door, automatic: bool) -> HostResult<()> {
        let status = door.service.get_status();
        if status.phase != HostPhase::Online {
            door.service.start(automatic).await?;
        }
        let status = door.service.get_status();
        if status.phase != HostPhase::Online {
            let reason = status.message.unwrap_or_default();
            return Err(HostError::plain(text_with("error.chat.guestOffline", &[("reason", Param::Text(reason))])));
        }
        let Some(record) = self.record(channel_id) else { return Ok(()) };
        if let Some(server_id) = record.server_id.filter(|_| !record.hidden) {
            match self.config.services.account().set_remote_host_hidden(&server_id, true).await {
                Ok(()) => self.edit(channel_id, |record| record.hidden = true)?,
                Err(error) => tracing::warn!(error = %error.message, "A chat for guests still shows in the list of the account"),
            }
        }
        Ok(())
    }

    async fn opened(&self, channel_id: &str, chat_name: &str) -> HostResult<Arc<Door>> {
        if !self.available() {
            return Err(unavailable());
        }
        let value = self.config.services.account().get_signed_in_user().await.map_err(from_service)?;
        let user = crate::service::central_user(&value).ok_or_else(unavailable)?;
        self.state().user = Some(user.clone());
        self.load()?;
        if self.record(channel_id).is_some_and(|record| record.closing) {
            self.finish_closing(channel_id).await?;
        }
        let folder = match self.record(channel_id).and_then(|record| record.folder) {
            Some(folder) => folder,
            None => {
                let folder = uuid::Uuid::new_v4().to_string();
                self.edit(channel_id, |record| record.folder = Some(folder.clone()))?;
                folder
            }
        };
        let record = self.record(channel_id).ok_or_else(unavailable)?;
        let door = self.build(&record, &folder, &user).await?;
        let known = door.store.lock().identity();
        let identity = match known {
            Some(identity) => identity,
            None => door.store.lock().configure_with_account(&door_name(chat_name), &user, None)?,
        };
        if record.server_id.as_deref() != Some(identity.server_id.as_str()) {
            self.edit(channel_id, |record| record.server_id = Some(identity.server_id.clone()))?;
        }
        self.publish_doors();
        self.online(channel_id, &door, false).await?;
        self.watch();
        Ok(door)
    }

    pub async fn invite(&self, channel_id: &str, chat_name: &str, email: &str) -> HostResult<Value> {
        let _turn = self.turn.lock().await;
        let door = self.opened(channel_id, chat_name).await?;
        self.finish_ending(channel_id).await?;
        door.service.create_invite(TeamRole::Member, Some(email.to_string()), None).await
    }

    pub async fn invitation(&self, channel_id: &str, chat_name: &str, person: &Value) -> HostResult<Value> {
        let _turn = self.turn.lock().await;
        let door = self.opened(channel_id, chat_name).await?;
        self.finish_ending(channel_id).await?;
        let account = self.account_id().ok_or_else(unavailable)?;
        let chat_key = codebot_app_services::chat_invitations::chat_key(&account, channel_id);
        door.service.create_chat_invite(&chat_key, chat_name, person).await
    }

    pub async fn invites(&self, channel_id: &str) -> HostResult<Value> {
        match self.door(channel_id) {
            Some(door) => door.service.list_invites().await,
            None if self.record(channel_id).is_some_and(|record| record.server_id.is_some()) => Err(unavailable()),
            None => Ok(json!([])),
        }
    }

    pub async fn revoke_invite(&self, channel_id: &str, invite_id: &str) -> HostResult<()> {
        match self.door(channel_id) {
            Some(door) => door.service.revoke_invite(invite_id).await,
            None => self.config.services.account().revoke_remote_invite(invite_id).await.map_err(from_service),
        }
    }

    pub async fn guests(&self, channel_id: Option<&str>, refresh: bool) -> Vec<Value> {
        let mut shown = Vec::new();
        for record in self.mine() {
            if channel_id.is_some_and(|wanted| wanted != record.channel_id) || record.closing {
                continue;
            }
            let Some(door) = self.door(&record.channel_id) else { continue };
            if refresh && let Err(error) = door.service.list_members().await {
                tracing::warn!(error = %error.message, "The guests of a chat were not read");
            }
            let members = door.store.lock().list_stored_members();
            for member in members.iter().filter(|member| is_guest(member) && !record.ending.contains(&member.id)) {
                shown.push(json!({
                    "memberId": member.id,
                    "name": guest_name(member),
                    "email": member.email.clone().unwrap_or_else(|| member.username.clone()),
                    "avatarUrl": member.avatar_url,
                    "channelId": record.channel_id,
                }));
            }
        }
        shown
    }

    pub fn has_guest(&self, member_id: &str) -> bool {
        self.mine().iter().filter_map(|record| self.door(&record.channel_id)).any(|door| door.store.lock().member(member_id).is_some_and(|member| is_guest(&member)))
    }

    pub async fn end(&self, channel_id: &str, member_ids: &[String]) -> HostResult<()> {
        let Some(door) = self.door(channel_id) else {
            if self.record(channel_id).is_some_and(|record| record.server_id.is_some()) {
                self.edit(channel_id, |record| add_ending(record, member_ids))?;
            }
            return Ok(());
        };
        let known: Vec<String> = {
            let members = door.store.lock().list_stored_members();
            members.iter().filter(|member| is_guest(member) && member_ids.contains(&member.id)).map(|member| member.id.clone()).collect()
        };
        if known.is_empty() {
            return Ok(());
        }
        self.edit(channel_id, |record| {
            add_ending(record, &known);
            for id in &known {
                record.levels.remove(id);
            }
        })?;
        if known.iter().any(|id| self.state().leaving.contains(id)) {
            tokio::time::sleep(LEAVE_PAUSE).await;
            self.state().leaving.retain(|id| !known.contains(id));
        }
        for id in &known {
            if let Err(error) = door.service.end_member_sessions(id).await {
                tracing::warn!(error = %error.message, "A session of a removed guest did not close");
            }
        }
        let _turn = self.turn.lock().await;
        self.finish_ending(channel_id).await
    }

    async fn finish_ending(&self, channel_id: &str) -> HostResult<()> {
        let Some(door) = self.door(channel_id) else { return Ok(()) };
        let ending = self.record(channel_id).map(|record| record.ending).unwrap_or_default();
        let mut failed = None;
        for id in ending {
            let member = door.store.lock().member(&id);
            let outcome = match member {
                Some(member) if is_guest(&member) => door.service.remove_member(&id, None).await,
                _ => Ok(()),
            };
            match outcome {
                Ok(()) => self.edit(channel_id, |record| record.ending.retain(|kept| *kept != id))?,
                Err(error) => failed = Some(error),
            }
        }
        failed.map_or(Ok(()), Err)
    }

    pub async fn close(&self, channel_id: &str) -> HostResult<()> {
        let _turn = self.turn.lock().await;
        if self.record(channel_id).is_none() {
            return Ok(());
        }
        self.edit(channel_id, |record| record.closing = true)?;
        self.finish_closing(channel_id).await
    }

    pub async fn close_empty(&self, channel_id: &str) -> HostResult<()> {
        let _turn = self.turn.lock().await;
        let Some(door) = self.door(channel_id) else { return Ok(()) };
        self.finish_ending(channel_id).await?;
        let invites = door.service.list_invites().await?;
        door.service.list_members().await?;
        let guests = door.store.lock().list_stored_members().iter().any(is_guest);
        let now = codebot_team::store::iso_from_ms(codebot_team::store::system_clock());
        let open = invites
            .as_array()
            .into_iter()
            .flatten()
            .any(|invite| invite["usedAt"].is_null() && invite["expiresAt"].as_str().is_some_and(|at| at > now.as_str()));
        if guests || open {
            return Ok(());
        }
        self.edit(channel_id, |record| record.closing = true)?;
        self.finish_closing(channel_id).await
    }

    async fn finish_closing(&self, channel_id: &str) -> HostResult<()> {
        let Some(record) = self.record(channel_id) else { return Ok(()) };
        let door = record.folder.as_ref().and_then(|folder| self.state().doors.remove(folder));
        if let Some(door) = door {
            door.service.stop(false).await?;
        }
        if let Some(server_id) = &record.server_id
            && let Err(error) = self.config.services.account().remove_owned_remote_host(server_id).await
            && !error.reference.as_deref().is_some_and(|reference| reference.starts_with("http/404"))
        {
            return Err(from_service(error));
        }
        if let Some(folder) = &record.folder {
            let _ = std::fs::remove_dir_all(self.config.user_data.join(FOLDER).join(folder));
        }
        self.edit(channel_id, |kept| *kept = Record { account_id: kept.account_id.clone(), channel_id: kept.channel_id.clone(), may_ask_agents: kept.may_ask_agents, ..Record::default() })?;
        self.change(|records| records.retain(|record| record.folder.is_some() || record.may_ask_agents))?;
        self.publish_doors();
        Ok(())
    }

    pub fn may_ask_agents(&self, channel_id: &str) -> bool {
        self.record(channel_id).is_some_and(|record| record.may_ask_agents)
    }

    pub fn set_may_ask_agents(&self, channel_id: &str, may_ask: bool) -> HostResult<()> {
        self.edit(channel_id, |record| record.may_ask_agents = may_ask)
    }

    pub fn forget(&self, channel_id: &str) -> HostResult<()> {
        let account = self.account_id();
        self.change(|records| {
            records.retain(|record| record.channel_id != channel_id || Some(&record.account_id) != account.as_ref() || record.folder.is_some());
        })
    }

    pub async fn apply_account(&self, user: Option<CentralUser>) {
        let _turn = self.turn.lock().await;
        let next = user.as_ref().map(|user| user.id.clone());
        let before = self.account_id();
        if before.is_some() && before != next {
            self.stop_all().await;
        }
        self.state().user = user.clone();
        self.publish_doors();
        if user.is_some() {
            self.check().await;
            if self.mine().iter().any(|record| record.folder.is_some()) {
                self.watch();
            }
        }
    }

    async fn check(&self) {
        let Some(user) = self.state().user.clone() else { return };
        if !self.available() {
            return;
        }
        for record in self.mine() {
            let Some(folder) = record.folder.clone() else { continue };
            let channel_id = record.channel_id.as_str();
            if record.closing {
                if let Err(error) = self.finish_closing(channel_id).await {
                    tracing::warn!(error = %error.message, "A chat for guests did not close yet");
                }
                continue;
            }
            if record.server_id.is_none() {
                continue;
            }
            let outcome = async {
                let door = self.build(&record, &folder, &user).await?;
                door.service.apply_signed_in_account(Some(user.clone())).await?;
                self.online(channel_id, &door, true).await?;
                self.finish_ending(channel_id).await
            }
            .await;
            if let Err(error) = outcome {
                tracing::warn!(error = %error.message, "A chat for guests is not online");
            }
        }
    }

    fn watch(&self) {
        if self.watching.swap(true, std::sync::atomic::Ordering::SeqCst) {
            return;
        }
        let me = self.me.clone();
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(CHECK).await;
                let Some(this) = me.upgrade() else { return };
                let _turn = this.turn.lock().await;
                this.check().await;
            }
        });
    }

    async fn stop_all(&self) {
        let doors: Vec<Arc<Door>> = self.state().doors.drain().map(|(_, door)| door).collect();
        for door in doors {
            if let Err(error) = door.service.shutdown().await {
                tracing::warn!(error = %error.message, "A chat for guests did not stop cleanly");
            }
        }
    }

    pub async fn shutdown(&self) {
        self.state().user = None;
        self.stop_all().await;
    }

    pub async fn apply_network_route(&self) {
        let doors: Vec<Arc<Door>> = self.state().doors.values().cloned().collect();
        for door in doors {
            if let Err(error) = door.service.apply_network_route().await {
                tracing::warn!(error = %error.message, "A chat for guests did not change its network route");
            }
        }
    }

    pub fn local_port(&self, channel_id: &str) -> Option<u16> {
        self.door(channel_id).and_then(|door| door.api.port())
    }

    pub fn door_store(&self, channel_id: &str) -> Option<SharedTeamStore> {
        self.door(channel_id).map(|door| door.store.clone())
    }
}

fn add_ending(record: &mut Record, ids: &[String]) {
    for id in ids {
        if !record.ending.contains(id) {
            record.ending.push(id.clone());
        }
    }
}

struct DoorPort {
    chats: Weak<GuestChats>,
    channel_id: String,
    store: SharedTeamStore,
}

impl DoorPort {
    fn main_members(&self) -> Vec<MemberSummary> {
        self.chats.upgrade().map(|chats| chats.config.main_store.lock().list_stored_members()).unwrap_or_default()
    }
}

impl GuestChatPort for DoorPort {
    fn may_ask_agents(&self) -> bool {
        self.chats.upgrade().is_some_and(|chats| chats.may_ask_agents(&self.channel_id))
    }

    fn host_name(&self) -> String {
        let members = self.store.lock().list_stored_members();
        members.iter().find(|member| member.role == TeamRole::Owner).map(guest_name).unwrap_or_default()
    }

    fn people(&self, ids: &[String]) -> Vec<ChatPerson> {
        let main = self.main_members();
        let guests = self.store.lock().list_stored_members();
        ids.iter()
            .map(|id| {
                let known = main.iter().chain(guests.iter().filter(|member| member.role == TeamRole::Member)).find(|member| member.id == *id);
                ChatPerson {
                    id: id.clone(),
                    name: known.map(guest_name).unwrap_or_else(|| {
                        if id == "local" || id.starts_with("local-user:") { self.host_name() } else { "Team member".to_string() }
                    }),
                    avatar_url: known.and_then(|member| member.avatar_url.clone()),
                }
            })
            .collect()
    }

    fn level(&self, member_id: &str) -> Option<String> {
        self.chats.upgrade()?.record(&self.channel_id)?.levels.get(member_id).cloned()
    }

    fn set_level(&self, member_id: &str, level: Option<&str>) -> HostResult<()> {
        let chats = self.chats.upgrade().ok_or_else(unavailable)?;
        chats.edit(&self.channel_id, |record| {
            match level {
                Some(level) => record.levels.insert(member_id.to_string(), level.to_string()),
                None => record.levels.remove(member_id),
            };
        })
    }

    fn leave(&self, member_id: String) -> BoxFuture<'_, HostResult<()>> {
        Box::pin(async move {
            let chats = self.chats.upgrade().ok_or_else(unavailable)?;
            let api = chats.chats.get().cloned().ok_or_else(unavailable)?;
            chats.state().leaving.insert(member_id.clone());
            let member = self.store.lock().member(&member_id).ok_or_else(unavailable)?;
            let caller = crate::api_routes::agents::Caller { name: Some(guest_name(&member)), ..crate::api_routes::agents::Caller::of(&member) };
            if let Err(failure) = api.channels("leave", json!(self.channel_id), &caller).await {
                let failure = failure.into_http();
                chats.state().leaving.remove(&member_id);
                return Err(HostError { status: Some(failure.status), ..HostError::plain(failure.message) });
            }
            let channel_id = self.channel_id.clone();
            tokio::spawn(async move {
                if let Err(error) = chats.end(&channel_id, &[member_id]).await {
                    tracing::warn!(error = %error.message, "The account of a guest who left did not end yet");
                }
            });
            Ok(())
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_door_has_a_valid_name() {
        assert_eq!(door_name("Trip to  Rome"), "Chat: Trip to Rome");
        assert_eq!(door_name("旅行"), NAME_FALLBACK);
        assert_eq!(door_name(""), NAME_FALLBACK);
        let long = door_name("A very long name of a chat that does not fit in a name");
        assert!(long.encode_utf16().count() <= NAME_LIMIT && validate_server_name(&long).is_ok(), "{long}");
        assert!(validate_server_name(NAME_FALLBACK).is_ok());
    }
}
