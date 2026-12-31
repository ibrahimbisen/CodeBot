//! `#receive` and `#download` of messaging-service.ts: an inbound message goes to the agent of its conversation.
use super::{
    Live, MessagingService, RECEIVE_CONTEXT_DEADLINE, RECEIVE_NAME_DEADLINE, ServiceError,
    ServiceResult, warn,
};
use crate::js::{now_iso, prefix_utf16};
use crate::mentions::{mention_names, with_mention_names};
use crate::service::inbox;
use crate::service::outcome::adapter_too_large;
use crate::service::ports::{
    AgentInfo, DiscordMention, Mention, MentionResult, Origin, ReceiveInput, ReceiveResult,
    ReplyTo, SlackMention, TelegramMention,
};
use crate::service::status_posts::StatusPost;
use crate::service::texts;
use crate::store::ConnectionRecord;
use crate::types::{
    ConnectionIdentity, InboundFile, InboundMessage, MessageBody, MessagingAdapter, Platform,
    StatusReaction,
};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::oneshot;

/// `INPUT_LIMITS.attachments` and `ATTACHMENT_LIMITS` of the contracts.
const ATTACHMENTS: usize = 10;
const FILE_BYTES: u64 = 100 * 1024 * 1024;
const TOTAL_BYTES: u64 = 250 * 1024 * 1024;
static RECEIVE_RETRIES: [Duration; 4] = [
    Duration::from_millis(500),
    Duration::from_secs(2),
    Duration::from_secs(10),
    Duration::from_secs(30),
];
const ANSWERED_RETRIES: usize = 2;

#[derive(Default)]
pub(crate) struct Intake {
    answer: Option<oneshot::Sender<bool>>,
    kept: Option<PathBuf>,
    held: bool,
    duplicate: bool,
}

impl Intake {
    pub(crate) fn answering(answer: oneshot::Sender<bool>) -> Self {
        Self {
            answer: Some(answer),
            ..Self::default()
        }
    }

    fn kept(path: PathBuf) -> Self {
        Self {
            kept: Some(path),
            ..Self::default()
        }
    }

    fn answer(&mut self, taken: bool) {
        if let Some(answer) = self.answer.take() {
            let _ = answer.send(taken);
        }
    }

    async fn discard(&mut self) {
        if let Some(path) = self.kept.take() {
            inbox::remove(path).await;
        }
    }
}

fn sight_key(live: &Live, message: &InboundMessage) -> String {
    format!("{}:{}", live.connection_id, message.dedup_key)
}

/// `CANCEL_TEXT` (`/^(cancel|stop)$/i`, ASCII case only, like a JavaScript regex without the `u` flag).
fn is_cancel(text: &str) -> bool {
    text.eq_ignore_ascii_case("cancel") || text.eq_ignore_ascii_case("stop")
}

/// The agent list, read once per message and only when needed.
pub(crate) struct Agents<'a> {
    service: &'a MessagingService,
    list: Option<Vec<AgentInfo>>,
}

impl<'a> Agents<'a> {
    pub(crate) fn new(service: &'a MessagingService) -> Self {
        Self {
            service,
            list: None,
        }
    }

    pub(crate) async fn get(&mut self) -> ServiceResult<&[AgentInfo]> {
        if self.list.is_none() {
            self.list = Some(self.service.0.ports.agents().await?);
        }
        Ok(self.list.as_deref().unwrap_or_default())
    }

    async fn has(&mut self, agent_id: &str) -> ServiceResult<bool> {
        Ok(self.get().await?.iter().any(|agent| agent.id == agent_id))
    }
}

impl MessagingService {
    /// `#authorAllowed`: a Discord connection with allowed roles takes messages only from people with one.
    async fn author_allowed(
        &self,
        connection_id: &str,
        message: &InboundMessage,
    ) -> ServiceResult<bool> {
        let allowed = self.0.store.allowed_roles(connection_id).await?;
        if allowed.is_empty() {
            return Ok(true);
        }
        let roles = message.author_role_ids.as_deref().unwrap_or_default();
        Ok(allowed.iter().any(|role| roles.contains(&role.id)))
    }

    /// `#orchestrator`: the connection's orchestrator, when that agent still exists.
    pub(crate) async fn orchestrator(
        &self,
        connection_id: &str,
        agents: &mut Agents<'_>,
    ) -> ServiceResult<Option<String>> {
        let Some(id) = self
            .0
            .store
            .connection(connection_id)
            .await?
            .and_then(|record| record.orchestrator_agent_id)
        else {
            return Ok(None);
        };
        Ok(agents.has(&id).await?.then_some(id))
    }

    /// `#pingAuthor`: who wrote the post a person answers.
    async fn ping_author(
        &self,
        record: &ConnectionRecord,
        agent_id: &str,
        agents: &mut Agents<'_>,
    ) -> ServiceResult<String> {
        let orchestrator = self.orchestrator(&record.connection_id, agents).await?;
        if orchestrator.as_deref().unwrap_or(agent_id) == agent_id {
            return Ok("CodeBot, a post of yours".into());
        }
        let name = agents
            .get()
            .await?
            .iter()
            .find(|agent| agent.id == agent_id)
            .map(|agent| agent.name.clone());
        Ok(match name {
            Some(name) if !name.is_empty() => format!("CodeBot, a post by your teammate {name}"),
            _ => "CodeBot".into(),
        })
    }

    pub(crate) async fn take_waiting(&self, live: &Arc<Live>) {
        let Some(folder) = &self.0.inbox else { return };
        for kept in inbox::waiting(folder, &live.connection_id, live.platform).await {
            let me = self.clone();
            let live = Arc::clone(live);
            self.dispatch(async move {
                me.take_in(&live, &kept.message, Intake::kept(kept.path))
                    .await;
                Ok(())
            });
        }
    }

    pub(crate) async fn take_in(
        &self,
        live: &Arc<Live>,
        message: &InboundMessage,
        mut intake: Intake,
    ) {
        let key = sight_key(live, message);
        let conversation = format!(
            "{}:{}:{}",
            live.connection_id, message.platform_channel_id, message.thread_key
        );
        let cancel = self.cancel_token();
        for attempt in 0.. {
            let Err(error) = self.receive(live, message, &mut intake).await else {
                if intake.held {
                    self.state().untaken.remove(&conversation);
                }
                if !intake.duplicate {
                    intake.discard().await;
                }
                intake.answer(true);
                return;
            };
            warn(&error, "A chat message was not handed to its agent.");
            let waits = if intake.answer.is_some() {
                &RECEIVE_RETRIES[..ANSWERED_RETRIES]
            } else {
                &RECEIVE_RETRIES[..]
            };
            let Some(wait) = waits.get(attempt) else {
                break;
            };
            tokio::select! {
                () = cancel.cancelled() => {
                    self.release(&key, &intake);
                    return;
                }
                () = tokio::time::sleep(*wait) => {}
            }
        }
        self.release(&key, &intake);
        if intake.answer.is_some() {
            intake.answer(false);
            return;
        }
        let accepted = intake.held || intake.kept.is_some();
        intake.discard().await;
        if accepted {
            self.tell_not_taken(live, message, conversation).await;
        }
    }

    fn release(&self, key: &str, intake: &Intake) {
        if intake.held {
            self.forget_sight(key);
        }
    }

    async fn tell_not_taken(
        &self,
        live: &Arc<Live>,
        message: &InboundMessage,
        conversation: String,
    ) {
        self.react(
            live,
            &message.target,
            &message.platform_message_id,
            StatusReaction::Failed,
            true,
        )
        .await;
        let silent = live.hooks.without_status_post(&live.connection_id)
            || live
                .hooks
                .quiet_end(&live.connection_id, &message.target.platform_channel_id)
            || (live.platform == Platform::Whatsapp
                && live
                    .identity()
                    .is_none_or(|identity| identity.bot_user_id != message.author_id));
        if silent || !self.state().untaken.insert(conversation) {
            return;
        }
        self.post_note(live, message, texts::NOT_TAKEN).await;
    }

    async fn post_note(&self, live: &Arc<Live>, message: &InboundMessage, text: &str) {
        if let Err(error) = live
            .adapter
            .post(&message.target, &MessageBody::text(text))
            .await
        {
            warn(
                &ServiceError::Adapter(error),
                "A note about a chat message was not posted.",
            );
        }
    }

    /// `#receive`.
    async fn receive(
        &self,
        live: &Arc<Live>,
        message: &InboundMessage,
        intake: &mut Intake,
    ) -> ServiceResult<()> {
        let Some(identity) = live.identity() else {
            return Ok(());
        };
        let record = live.record();
        let connection_id = live.connection_id.clone();
        let platform = record.platform;
        if !self.author_allowed(&connection_id, message).await? {
            return Ok(());
        }
        let store = Arc::clone(&self.0.store);
        let existing = store
            .link_by_key(
                &connection_id,
                &message.platform_channel_id,
                &message.thread_key,
            )
            .await?;
        let wants_pings = (platform == Platform::Slack
            && !message.is_direct
            && (message.requires_link || existing.is_none()))
            || (platform == Platform::Whatsapp
                && message.is_direct
                && existing.is_none()
                && message.author_id != identity.bot_user_id);
        let pings = if wants_pings {
            store
                .pings(
                    &connection_id,
                    &message.platform_channel_id,
                    &message.thread_key,
                )
                .await?
        } else {
            Vec::new()
        };
        let ping = pings
            .iter()
            .find(|candidate| candidate.user_id == message.author_id)
            .cloned();
        let mut agents = Agents::new(self);
        let poster = match &ping {
            Some(ping) if platform == Platform::Whatsapp && agents.has(&ping.agent_id).await? => {
                Some(ping.agent_id.clone())
            }
            _ => None,
        };
        if message.requires_link
            && (if pings.is_empty() {
                existing.is_none()
            } else {
                ping.is_none()
            })
        {
            return Ok(());
        }
        if !intake.held {
            if !self.first_sight(sight_key(live, message)) {
                intake.duplicate = true;
                return Ok(());
            }
            intake.held = true;
            if intake.kept.is_none()
                && let Some(folder) = &self.0.inbox
            {
                intake.kept = inbox::keep(folder, &connection_id, message).await;
            }
            if intake.kept.is_some() {
                intake.answer(true);
            }
        }
        if let Some(link) = &existing
            && is_cancel(&message.text)
            && message.files.is_empty()
            && self
                .0
                .ports
                .stop_link(&link.link_id, &message.author_id)
                .await?
        {
            self.react(
                live,
                &message.target,
                &message.platform_message_id,
                StatusReaction::Stopped,
                true,
            )
            .await;
            return Ok(());
        }
        let adapter = Arc::clone(&live.adapter);
        let author = async {
            match tokio::time::timeout(
                RECEIVE_NAME_DEADLINE,
                adapter.author_name(&message.author_id),
            )
            .await
            {
                Ok(result) => result,
                Err(_) => Ok(message.author_id.clone()),
            }
        };
        let mention_ids: Vec<String> = message
            .mentioned_user_ids
            .iter()
            .chain(
                message
                    .reply_to
                    .as_ref()
                    .map(|quote| quote.mentioned_user_ids.as_slice())
                    .unwrap_or_default(),
            )
            .cloned()
            .collect();
        let mentioned = mention_names(mention_ids, |id| {
            let adapter = Arc::clone(&adapter);
            async move { adapter.author_name(&id).await }
        });
        let place = async {
            if message.is_direct {
                return Ok(None);
            }
            match tokio::time::timeout(
                RECEIVE_NAME_DEADLINE,
                adapter.place_name(&message.platform_channel_id),
            )
            .await
            {
                Ok(result) => result.map(Some),
                Err(_) => Ok(Some(message.platform_channel_id.clone())),
            }
        };
        let earlier = async {
            let reads_history =
                matches!(adapter.platform(), Platform::Discord | Platform::Telegram)
                    && !message.is_direct;
            if !reads_history {
                return Vec::new();
            }
            let cursor = existing
                .as_ref()
                .and_then(|link| link.history_cursor.as_deref());
            match tokio::time::timeout(
                RECEIVE_CONTEXT_DEADLINE,
                adapter.history(
                    &message.platform_channel_id,
                    &message.thread_key,
                    cursor,
                    &message.platform_message_id,
                ),
            )
            .await
            {
                Ok(Ok(entries)) => entries,
                _ => Vec::new(),
            }
        };
        let (author, mentioned, place, earlier) = tokio::join!(author, mentioned, place, earlier);
        let author_name = author?;
        let place = place?;
        let named = with_mention_names(&message.text, &mentioned);
        let quote = message.reply_to.clone();
        let reply_to = match (&quote, &ping) {
            (Some(quote), _) => Some(ReplyTo {
                author_name: quote.author_name.clone(),
                text: with_mention_names(&quote.text, &mentioned),
                sent_at: quote.sent_at.clone(),
            }),
            (None, Some(ping)) if existing.is_none() => Some(ReplyTo {
                author_name: self
                    .ping_author(&record, &ping.agent_id, &mut agents)
                    .await?,
                text: ping.text.clone(),
                sent_at: ping.created_at.clone(),
            }),
            _ => None,
        };
        let channel_name = || {
            place
                .clone()
                .unwrap_or_else(|| message.platform_channel_id.clone())
        };
        let mention = if existing.is_some() || message.is_direct {
            None
        } else {
            match platform {
                Platform::Discord => Some(Mention::Discord(DiscordMention {
                    connection_id: connection_id.clone(),
                    server_name: record.workspace_name.clone(),
                    channel_id: message.platform_channel_id.clone(),
                    channel_name: channel_name(),
                    message_id: message.platform_message_id.clone(),
                    author_id: message.author_id.clone(),
                    author_name: author_name.clone(),
                    author_role_ids: message.author_role_ids.clone().unwrap_or_default(),
                    text: named.clone(),
                    files: message.files.clone(),
                    received_at: now_iso(),
                })),
                Platform::Telegram => Some(Mention::Telegram(TelegramMention {
                    connection_id: connection_id.clone(),
                    chat_name: record.workspace_name.clone(),
                    chat_id: message.platform_channel_id.clone(),
                    thread_key: message.thread_key.clone(),
                    message_id: message.platform_message_id.clone(),
                    author_id: message.author_id.clone(),
                    author_name: author_name.clone(),
                    text: named.clone(),
                    received_at: now_iso(),
                })),
                Platform::Slack if ping.is_none() => Some(Mention::Slack(SlackMention {
                    connection_id: connection_id.clone(),
                    workspace_name: record.workspace_name.clone(),
                    channel_id: message.platform_channel_id.clone(),
                    channel_name: channel_name(),
                    message_id: message.platform_message_id.clone(),
                    thread_id: message.thread_key.clone(),
                    author_id: message.author_id.clone(),
                    author_name: author_name.clone(),
                    text: named.clone(),
                    files: message.files.clone(),
                    received_at: now_iso(),
                })),
                _ => None,
            }
        };
        if let Some(mention) = mention {
            let taken = self.0.ports.mention(&mention).await?;
            if taken == MentionResult::Skipped {
                let _ = adapter
                    .react(
                        &message.target,
                        &message.platform_message_id,
                        StatusReaction::Failed,
                        true,
                    )
                    .await;
            }
            if taken != MentionResult::None {
                return Ok(());
            }
        }
        let agent_id = match existing.as_ref().map(|link| link.agent_id.clone()) {
            Some(agent_id) => Some(agent_id),
            None => match self.orchestrator(&connection_id, &mut agents).await? {
                Some(agent_id) => Some(agent_id),
                None => poster,
            },
        };
        let Some(agent_id) = agent_id else {
            if platform == Platform::Whatsapp && message.author_id != identity.bot_user_id {
                return Ok(());
            }
            let text = match platform {
                Platform::Discord => texts::DISCORD_NO_AGENT,
                Platform::Telegram => texts::TELEGRAM_NO_AGENT,
                Platform::Whatsapp => texts::WHATSAPP_NO_AGENT,
                Platform::Slack => texts::NO_AGENT,
            };
            self.post_note(live, message, text).await;
            return Ok(());
        };
        let staging = self.0.downloads_root.join(uuid::Uuid::new_v4().to_string());
        let handed = self
            .hand_over(
                live,
                &identity,
                message,
                Handover {
                    existing: existing.is_some(),
                    agent_id,
                    author_name,
                    named,
                    place,
                    quote,
                    reply_to,
                    earlier,
                },
                &staging,
            )
            .await;
        let _ = tokio::fs::remove_dir_all(&staging).await;
        handed
    }

    /// The part of `#receive` that downloads the files and hands the message to the thread.
    async fn hand_over(
        &self,
        live: &Arc<Live>,
        _identity: &ConnectionIdentity,
        message: &InboundMessage,
        input: Handover,
        staging: &Path,
    ) -> ServiceResult<()> {
        let connection_id = live.connection_id.clone();
        let ports = Arc::clone(&self.0.ports);
        let delivered_key = |message_id: &str| {
            format!(
                "messaging:{connection_id}:{}:{message_id}",
                message.platform_channel_id
            )
        };
        let mut quoted: Vec<(InboundFile, String)> = Vec::new();
        if let Some(quote) = &input.quote
            && let Some(quote_id) = &quote.message_id
        {
            let gave = input.existing && ports.received(&delivered_key(quote_id)).await?;
            if !gave {
                quoted = quote
                    .files
                    .clone()
                    .unwrap_or_default()
                    .into_iter()
                    .map(|file| {
                        let label = format!("{}: {}", quote.author_name, file.name);
                        (file, label)
                    })
                    .collect();
            }
        }
        let has_own_files = !message.files.is_empty() || !quoted.is_empty();
        let mut earlier_files = quoted;
        if !has_own_files {
            let mut kept = Vec::new();
            for entry in &input.earlier {
                if !ports.received(&delivered_key(&entry.id)).await? {
                    kept.push(entry);
                }
            }
            for entry in kept.into_iter().rev() {
                for file in entry.files.clone().unwrap_or_default() {
                    let label = format!("{}: {}", entry.author_name, file.name);
                    earlier_files.push((file, label));
                }
            }
        }
        let all: Vec<InboundFile> = message
            .files
            .iter()
            .cloned()
            .chain(earlier_files.iter().map(|(file, _)| file.clone()))
            .collect();
        let (paths, skipped) = self.download(&live.adapter, &all, staging).await;
        let own = message.files.len();
        let given: Vec<&str> = earlier_files
            .iter()
            .enumerate()
            .filter(|(index, _)| !skipped.contains_key(&(own + index)))
            .map(|(_, (_, label))| label.as_str())
            .collect();
        let not_given: Vec<&str> = earlier_files
            .iter()
            .enumerate()
            .filter(|(index, _)| skipped.contains_key(&(own + index)))
            .map(|(_, (_, label))| label.as_str())
            .collect();
        let missing: Vec<String> = message
            .files
            .iter()
            .enumerate()
            .filter_map(|(index, file)| {
                skipped
                    .get(&index)
                    .map(|reason| format!("{} ({reason})", file.name))
            })
            .collect();
        let mut notes = Vec::new();
        if !given.is_empty() {
            notes.push(format!(
                "(Files of earlier messages, given with this one: {})",
                given.join(", ")
            ));
        }
        if !not_given.is_empty() {
            notes.push(format!(
                "(Files of earlier messages that were not given: {})",
                not_given.join(", ")
            ));
        }
        if !missing.is_empty() {
            notes.push(format!(
                "(Files that did not arrive: {})",
                missing.join(", ")
            ));
        }
        let text = if notes.is_empty() {
            input.named.clone()
        } else {
            format!("{}\n\n{}", input.named, notes.join("\n"))
        };
        let title = if message.is_direct {
            input.author_name.clone()
        } else {
            let head = prefix_utf16(&input.named, 80);
            let head = if head.is_empty() {
                input.author_name.clone()
            } else {
                head
            };
            format!("{} · {head}", input.place.clone().unwrap_or_default())
        };
        let result = ports
            .receive(&ReceiveInput {
                connection_id: connection_id.clone(),
                agent_id: input.agent_id,
                platform_channel_id: message.platform_channel_id.clone(),
                thread_key: message.thread_key.clone(),
                is_direct: message.is_direct,
                title,
                text,
                source_paths: paths,
                origin: Origin {
                    link_id: None,
                    author_id: message.author_id.clone(),
                    author_name: input.author_name,
                    platform_message_id: message.platform_message_id.clone(),
                    reply_to: input.reply_to,
                },
                idempotency_key: format!("messaging:{connection_id}:{}", message.dedup_key),
            })
            .await?;
        let quiet = live
            .hooks
            .quiet_end(&connection_id, &message.target.platform_channel_id);
        let without_status_post = live.hooks.without_status_post(&connection_id);
        match result {
            ReceiveResult::Duplicate => Ok(()),
            ReceiveResult::Busy { .. } => {
                if !quiet && !without_status_post {
                    self.post_note(live, message, texts::BUSY).await;
                }
                self.react(
                    live,
                    &message.target,
                    &message.platform_message_id,
                    StatusReaction::Failed,
                    true,
                )
                .await;
                Ok(())
            }
            ReceiveResult::Queued { link, waiting, .. } => {
                let key = format!("{}:{}", link.link_id, message.platform_message_id);
                self.state()
                    .targets
                    .insert(key.clone(), message.target.clone());
                self.react(
                    live,
                    &message.target,
                    &message.platform_message_id,
                    StatusReaction::Received,
                    true,
                )
                .await;
                if waiting {
                    let me = self.clone();
                    let live = Arc::clone(live);
                    let target = message.target.clone();
                    self.serial(&link.link_id, async move {
                        let skip = {
                            let state = me.state();
                            state.status.posts.contains_key(&key)
                                || !state.targets.contains_key(&key)
                        };
                        if skip
                            || live.hooks.without_status_post(&live.connection_id)
                            || live
                                .hooks
                                .quiet_end(&live.connection_id, &target.platform_channel_id)
                        {
                            return Ok(());
                        }
                        let message_id = live
                            .adapter
                            .post(&target, &MessageBody::text(texts::QUEUED))
                            .await?;
                        me.set_status_post(
                            &key,
                            StatusPost {
                                connection_id: live.connection_id.clone(),
                                target: super::post_target(&target),
                                message_id: Some(message_id),
                                stop_token: None,
                                r#final: None,
                            },
                        );
                        me.save().await;
                        Ok(())
                    });
                }
                Ok(())
            }
        }
    }

    /// `#download`: the files of a message into the staging folder, within the limits. Gives the paths and, by
    /// index in `files`, why a file was left out.
    async fn download(
        &self,
        adapter: &Arc<dyn MessagingAdapter>,
        files: &[InboundFile],
        staging: &Path,
    ) -> (Vec<String>, HashMap<usize, String>) {
        let mut paths = Vec::new();
        let mut skipped = HashMap::new();
        let mut total: u64 = 0;
        for (index, file) in files.iter().enumerate() {
            if paths.len() >= ATTACHMENTS {
                skipped.insert(index, format!("more than {ATTACHMENTS} files"));
                continue;
            }
            if file.size > FILE_BYTES || total.saturating_add(file.size) > TOTAL_BYTES {
                skipped.insert(index, "too large".to_string());
                continue;
            }
            let folder = staging.join(index.to_string());
            let name = Path::new(&file.name)
                .file_name()
                .map(|name| name.to_string_lossy().to_string())
                .filter(|name| !name.is_empty())
                .unwrap_or_else(|| "file".to_string());
            let destination = folder.join(name);
            let fetched = async {
                make_private_dir(&folder)
                    .await
                    .map_err(|error| crate::types::AdapterError::other(error.to_string()))?;
                adapter
                    .download(file, &destination, FILE_BYTES.min(TOTAL_BYTES - total))
                    .await
            }
            .await;
            match fetched {
                Ok(()) => {
                    total += file.size;
                    paths.push(destination.to_string_lossy().to_string());
                }
                Err(error) => {
                    let reason = if adapter_too_large(&error) {
                        "too large"
                    } else {
                        "the download failed; the sender can send it again"
                    };
                    skipped.insert(index, reason.to_string());
                    warn(
                        &ServiceError::Adapter(error),
                        "A messaging file did not download.",
                    );
                }
            }
        }
        (paths, skipped)
    }
}

/// What `#receive` learned before it hands the message over.
struct Handover {
    existing: bool,
    agent_id: String,
    author_name: String,
    named: String,
    place: Option<String>,
    quote: Option<crate::types::InboundQuote>,
    reply_to: Option<ReplyTo>,
    earlier: Vec<crate::types::ContextEntry>,
}

/// `mkdir(path, { recursive: true, mode: 0o700 })`.
async fn make_private_dir(path: &Path) -> std::io::Result<()> {
    let path = path.to_path_buf();
    tokio::task::spawn_blocking(move || {
        let mut builder = std::fs::DirBuilder::new();
        builder.recursive(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        builder.create(&path)
    })
    .await
    .map_err(std::io::Error::other)?
}
