//! The status posts of turns (`#activity`, `#deliverFinal`), approvals (`#approval`, `#postApproval`,
//! `#approvalResolved`) and the buttons (`#action`) of messaging-service.ts.
use super::receive::Agents;
use super::{
    APPROVAL_TEXT_LIMIT, FINAL_POST_ATTEMPTS, Live, MessagingService, PROGRESS_TEXT_LIMIT,
    PendingApproval, RESOLVED_APPROVALS, ServiceError, ServiceResult, link_target, message_target,
    token, warn_failed,
};
use crate::js::{prefix_utf16, utf16_len};
use crate::service::outcome::{
    FinalContext, FinalReaction, PendingFinal, TurnEnd, TurnStatus, final_post,
};
use crate::service::ports::{Activity, Approval, TurnStatusWire};
use crate::service::status_posts::{StatusPost, StopButton};
use crate::service::texts;
use crate::slack::render::slack_pinged_users;
use crate::store::PingInput;
use crate::types::{
    AdapterError, ButtonAction, ButtonStyle, Decision, InboundAction, MessageBody, MessageButton,
    MessageTarget, Platform, StatusReaction,
};
use serde_json::Value;
use std::sync::{Arc, Mutex};

/// `MENTION_MARKERS`: the private marks around mentions in agent texts.
pub(crate) fn without_markers(text: &str) -> String {
    text.chars()
        .filter(|c| !matches!(c, '\u{E000}' | '\u{E001}'))
        .collect()
}

fn stop_button(stop_token: &str) -> MessageButton {
    MessageButton {
        action: ButtonAction::Stop,
        label: texts::STOP.into(),
        token: stop_token.to_string(),
        style: None,
    }
}

fn status_reaction(reaction: FinalReaction) -> StatusReaction {
    match reaction {
        FinalReaction::Done => StatusReaction::Done,
        FinalReaction::Stopped => StatusReaction::Stopped,
        FinalReaction::Failed => StatusReaction::Failed,
    }
}

fn lock(pending: &Mutex<PendingApproval>) -> std::sync::MutexGuard<'_, PendingApproval> {
    pending
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

impl MessagingService {
    /// An activity of the agent threads (`threads.onActivity`): handled in the order of its conversation.
    /// The conversation's chain takes the activity now (`#dispatch(#serial(...))` starts at once), so activities
    /// keep the order they came in.
    pub fn activity(&self, activity: Activity) {
        if !self.started() {
            return;
        }
        let link_id = activity.link().link_id.clone();
        let me = self.clone();
        self.serial(&link_id, async move { me.handle_activity(activity).await });
    }

    /// The quiet-end and no-status-post settings of a connection's platform (no live connection needed).
    async fn hooks_of(
        &self,
        connection_id: &str,
    ) -> Arc<dyn crate::service::ports::ConnectionHooks> {
        if let Some(live) = self.live(connection_id) {
            return Arc::clone(&live.hooks);
        }
        match self.0.store.connection(connection_id).await {
            Ok(Some(record)) => self.0.drivers.hooks(record.platform),
            _ => Arc::new(crate::service::ports::NoConnectionHooks),
        }
    }

    /// `#activity`.
    pub(crate) async fn handle_activity(&self, activity: Activity) -> ServiceResult<()> {
        let Some(origin) = activity.origin().cloned() else {
            return Ok(());
        };
        let link = activity.link().clone();
        let live = self.live(&link.connection_id);
        let key = format!("{}:{}", link.link_id, origin.platform_message_id);
        let target = self
            .state()
            .targets
            .get(&key)
            .cloned()
            .unwrap_or_else(|| link_target(&link));
        let post = self.status_post(&key);
        match activity {
            Activity::Progress { text, .. } => {
                let Some(live) = live else { return Ok(()) };
                let Some(post) = post else { return Ok(()) };
                let (Some(message_id), Some(stop_token)) =
                    (post.message_id.clone(), post.stop_token.clone())
                else {
                    return Ok(());
                };
                if post.r#final.is_some() {
                    return Ok(());
                }
                let redacted = self.0.ports.redact_post_texts(&[text]).await?;
                let text =
                    without_markers(redacted.first().map(String::as_str).unwrap_or_default());
                let shown_text = if utf16_len(&text) > PROGRESS_TEXT_LIMIT {
                    format!("{}…", prefix_utf16(&text, PROGRESS_TEXT_LIMIT - 1))
                } else {
                    text
                };
                let body = MessageBody {
                    text: shown_text,
                    buttons: Some(vec![stop_button(&stop_token)]),
                    embeds: None,
                };
                let shown = match self
                    .replace_status(&live, &target, &message_id, &body)
                    .await
                {
                    Ok(shown) => shown,
                    Err(error) => {
                        warn_failed(&ServiceError::Adapter(error));
                        message_id.clone()
                    }
                };
                if shown != message_id && self.status_post(&key).as_ref() == Some(&post) {
                    let mut moved = post;
                    moved.message_id = Some(shown);
                    self.state().status.posts.insert(key.clone(), moved);
                    self.save().await;
                }
                Ok(())
            }
            Activity::Started {
                teammate_request, ..
            } => {
                let Some(live) = live else { return Ok(()) };
                let connection_id = live.connection_id.clone();
                let posted = post.as_ref().and_then(|post| post.message_id.clone());
                if posted.is_none()
                    && (teammate_request
                        || live.hooks.without_status_post(&connection_id)
                        || live
                            .hooks
                            .quiet_end(&connection_id, &target.platform_channel_id))
                {
                    self.set_status_post(
                        &key,
                        StatusPost {
                            connection_id,
                            target: super::post_target(&target),
                            message_id: None,
                            stop_token: None,
                            r#final: None,
                        },
                    );
                    self.save().await;
                    return Ok(());
                }
                let stop_token = token();
                self.add_stop(
                    &stop_token,
                    StopButton {
                        link_id: link.link_id.clone(),
                        author_id: origin.author_id.clone(),
                        connection_id: connection_id.clone(),
                    },
                );
                if let Some(old) = post.as_ref().and_then(|post| post.stop_token.clone()) {
                    self.state().status.stops.remove(&old);
                }
                let body = MessageBody {
                    text: texts::WORKING.into(),
                    buttons: Some(vec![stop_button(&stop_token)]),
                    embeds: None,
                };
                self.set_status_post(
                    &key,
                    StatusPost {
                        connection_id: connection_id.clone(),
                        target: super::post_target(&target),
                        message_id: posted.clone(),
                        stop_token: Some(stop_token.clone()),
                        r#final: None,
                    },
                );
                let message_id = match &posted {
                    Some(existing) => self.replace_status(&live, &target, existing, &body).await?,
                    None => live.adapter.post(&target, &body).await?,
                };
                self.state().status.posts.insert(
                    key.clone(),
                    StatusPost {
                        connection_id,
                        target: super::post_target(&target),
                        message_id: Some(message_id),
                        stop_token: Some(stop_token),
                        r#final: None,
                    },
                );
                self.save().await;
                Ok(())
            }
            Activity::Finished { .. } | Activity::Cancelled { .. } => {
                self.state().targets.remove(&key);
                let hooks = self.hooks_of(&link.connection_id).await;
                let awaits_teammate = self.0.ports.awaits_teammate(&link.link_id).await?;
                let quiet = hooks.quiet_end(&link.connection_id, &target.platform_channel_id);
                let answer_only = hooks.without_status_post(&link.connection_id);
                let (end, files) = match &activity {
                    Activity::Finished {
                        status,
                        follow_up,
                        teammate_request,
                        answer,
                        files,
                        reason,
                        ..
                    } => (
                        TurnEnd::Finished {
                            status: match status {
                                TurnStatusWire::Completed => TurnStatus::Completed,
                                TurnStatusWire::Failed => TurnStatus::Failed,
                                TurnStatusWire::Interrupted => TurnStatus::Interrupted,
                            },
                            follow_up: *follow_up,
                            teammate_request: *teammate_request,
                            answer: answer.clone(),
                            files: files.len(),
                            reason: reason.clone(),
                        },
                        (*status == TurnStatusWire::Completed).then(|| files.clone()),
                    ),
                    _ => (TurnEnd::Cancelled, None),
                };
                let redacted_answer = match &activity {
                    Activity::Finished {
                        answer: Some(answer),
                        ..
                    } if !answer.is_empty() => self
                        .0
                        .ports
                        .redact_post_texts(std::slice::from_ref(answer))
                        .await?
                        .into_iter()
                        .next()
                        .unwrap_or_default(),
                    _ => String::new(),
                };
                let final_ = final_post(
                    &end,
                    FinalContext {
                        awaits_teammate,
                        quiet,
                        answer_only,
                        sends_files: live.is_some(),
                    },
                    |_| redacted_answer.clone(),
                );
                if final_.answer
                    && let Some(live) = &live
                    && live.platform == Platform::Slack
                {
                    let bot = live.identity().map(|identity| identity.bot_user_id);
                    let user_ids: Vec<String> = slack_pinged_users(&final_.text)
                        .into_iter()
                        .filter(|user| Some(user) != bot.as_ref())
                        .collect();
                    if !user_ids.is_empty() {
                        self.record_pings(PingInput {
                            connection_id: link.connection_id.clone(),
                            platform_channel_id: link.platform_channel_id.clone(),
                            thread_key: link.thread_key.clone(),
                            user_ids,
                            agent_id: link.agent_id.clone(),
                            text: final_.text.clone(),
                        })
                        .await;
                    }
                }
                let ended = StatusPost {
                    connection_id: link.connection_id.clone(),
                    target: super::post_target(&target),
                    message_id: post.as_ref().and_then(|post| post.message_id.clone()),
                    stop_token: post.as_ref().and_then(|post| post.stop_token.clone()),
                    r#final: Some(final_),
                };
                self.set_status_post(&key, ended.clone());
                self.save().await;
                let Some(live) = live else { return Ok(()) };
                let delivered = self.deliver_final(&live, &key, ended).await;
                if let Some(files) = files.filter(|files| !files.is_empty()) {
                    let uploaded = match live.adapter.upload(&target, &files).await {
                        Ok(uploaded) => uploaded,
                        Err(error) => {
                            if let Err(earlier) = &delivered {
                                warn_failed(earlier);
                            }
                            return Err(error.into());
                        }
                    };
                    if !uploaded.skipped.is_empty() {
                        live.adapter
                            .post(
                                &target,
                                &MessageBody::text(texts::files_skipped(
                                    &uploaded.skipped.join(", "),
                                )),
                            )
                            .await?;
                    }
                }
                delivered
            }
        }
    }

    /// `#deliverFinal`: the final post of a turn (the answer, a status text, or the placeholder removed), with
    /// the final reaction. A failure tries again later, at most five times in all.
    pub(crate) async fn deliver_final(
        &self,
        live: &Arc<Live>,
        key: &str,
        post: StatusPost,
    ) -> ServiceResult<()> {
        let Some(final_) = post.r#final.clone() else {
            return Ok(());
        };
        if self.status_post(key).as_ref() != Some(&post) {
            return Ok(());
        }
        let failures = self.state().final_failures.get(key).copied().unwrap_or(0);
        let placeholder = if failures + 1 >= FINAL_POST_ATTEMPTS {
            None
        } else {
            post.message_id.clone()
        };
        let target = message_target(&post.target);
        let attempt: Result<(), AdapterError> = async {
            if let Some(reaction) = final_.reaction {
                let platform_message_id = &key[key.find(':').map_or(0, |at| at + 1)..];
                self.react(
                    live,
                    &target,
                    platform_message_id,
                    StatusReaction::Received,
                    false,
                )
                .await;
                self.react(
                    live,
                    &target,
                    platform_message_id,
                    status_reaction(reaction),
                    true,
                )
                .await;
            }
            if final_.answer {
                live.adapter
                    .post_answer(&target, &final_.text, placeholder.as_deref())
                    .await?;
            } else if !final_.text.is_empty() {
                self.say(live, &target, placeholder.as_deref(), &final_.text)
                    .await?;
            } else if let Some(placeholder) = &placeholder {
                if live.adapter.can_remove() {
                    live.adapter.remove(&target, placeholder).await?;
                } else {
                    self.say(live, &target, Some(placeholder), texts::NO_ANSWER)
                        .await?;
                }
            }
            Ok(())
        }
        .await;
        let Err(error) = attempt else {
            self.forget_post(key, &post).await;
            return Ok(());
        };
        let partly_sent = matches!(error, AdapterError::WhatsAppPartlySent(_));
        let inner = match &error {
            AdapterError::WhatsAppPartlySent(inner) => inner.as_ref(),
            other => other,
        };
        if matches!(inner, AdapterError::WhatsAppRefused { .. }) {
            if final_.answer || final_.replaces_answer == Some(true) {
                let text = if final_.answer && partly_sent {
                    texts::WHATSAPP_PARTLY_DELIVERED
                } else {
                    texts::WHATSAPP_NOT_DELIVERED
                };
                self.note_undelivered(key, text).await;
            }
            self.forget_post(key, &post).await;
            return Err(error.into());
        }
        if matches!(inner, AdapterError::Other(cause) if cause == "not_confirmed") {
            if final_.answer {
                self.note_undelivered(key, texts::WHATSAPP_NOT_CONFIRMED)
                    .await;
            }
            self.forget_post(key, &post).await;
            return Err(error.into());
        }
        let quiet = final_.answer
            && live
                .hooks
                .quiet_end(&live.connection_id, &target.platform_channel_id);
        if quiet && partly_sent {
            self.forget_post(key, &post).await;
            return Err(error.into());
        }
        let failures = {
            let mut state = self.state();
            let count = state.final_failures.entry(key.to_string()).or_insert(0);
            *count += 1;
            *count
        };
        let mut current = post;
        if final_.answer {
            current.r#final = Some(PendingFinal {
                answer: false,
                text: if quiet {
                    String::new()
                } else {
                    texts::FAILED.into()
                },
                reaction: None,
                replaces_answer: Some(true),
            });
            self.state()
                .status
                .posts
                .insert(key.to_string(), current.clone());
            self.save().await;
        }
        if failures < FINAL_POST_ATTEMPTS {
            self.settle_later(&live.connection_id);
            return Err(error.into());
        }
        self.forget_post(key, &current).await;
        Err(error.into())
    }

    /// `#noteUndelivered`.
    async fn note_undelivered(&self, key: &str, text: &str) {
        let link_id = &key[..key.find(':').unwrap_or(key.len())];
        if let Err(error) = self.0.ports.note_undelivered(link_id, text).await {
            super::warn(
                &ServiceError::Port(error),
                "Could not mark a WhatsApp answer as not delivered.",
            );
        }
    }

    /// `#forgetPost`.
    async fn forget_post(&self, key: &str, post: &StatusPost) {
        {
            let mut state = self.state();
            state.final_failures.remove(key);
            if state.status.posts.get(key) == Some(post) {
                state.status.posts.remove(key);
            }
            if let Some(stop_token) = &post.stop_token {
                state.status.stops.remove(stop_token);
            }
        }
        self.save().await;
    }

    /// `#say`: a text in place of the placeholder, or a new post.
    async fn say(
        &self,
        live: &Arc<Live>,
        target: &MessageTarget,
        placeholder: Option<&str>,
        text: &str,
    ) -> Result<(), AdapterError> {
        match placeholder {
            Some(placeholder) => {
                self.replace_status(live, target, placeholder, &MessageBody::text(text))
                    .await?;
            }
            None => {
                live.adapter.post(target, &MessageBody::text(text)).await?;
            }
        }
        Ok(())
    }

    /// `#replaceStatus`: edits the status post; when the platform made a new post instead, the old one goes.
    pub(crate) async fn replace_status(
        &self,
        live: &Arc<Live>,
        target: &MessageTarget,
        message_id: &str,
        body: &MessageBody,
    ) -> Result<String, AdapterError> {
        let shown = live.adapter.edit(target, message_id, body).await?;
        if shown != message_id
            && live.adapter.can_remove()
            && let Err(error) = live.adapter.remove(target, message_id).await
        {
            warn_failed(&ServiceError::Adapter(error));
        }
        Ok(shown)
    }

    /// An approval request of an agent (`agents.onEvent` with type `approval`). `execution_thread_id` is
    /// `approvalExecutionThreadId(requestId) ?? approval.threadId`.
    pub fn approval(&self, approval: Approval, execution_thread_id: String) {
        let me = self.clone();
        self.dispatch(async move { me.handle_approval(approval, &execution_thread_id).await });
    }

    /// `#approval`.
    pub(crate) async fn handle_approval(
        &self,
        approval: Approval,
        execution_thread_id: &str,
    ) -> ServiceResult<()> {
        let own = self.0.store.link_for_thread(execution_thread_id).await?;
        let request = match own {
            Some(_) => None,
            None => {
                self.0
                    .ports
                    .teammate_request(&approval.agent_id, &approval.turn_id)
                    .await?
            }
        };
        let Some(link) = own.or_else(|| request.as_ref().map(|request| request.link.clone()))
        else {
            return Ok(());
        };
        let origin = match &request {
            Some(request) => Some(request.origin.clone()),
            None => self.0.ports.running_origin(&link.link_id).await?,
        };
        let key = origin
            .as_ref()
            .map(|origin| format!("{}:{}", link.link_id, origin.platform_message_id));
        let target = key
            .as_ref()
            .and_then(|key| {
                let state = self.state();
                state.targets.get(key).cloned().or_else(|| {
                    state
                        .status
                        .posts
                        .get(key)
                        .map(|post| message_target(&post.target))
                })
            })
            .unwrap_or_else(|| link_target(&link));
        let teammate = if request.is_some() {
            Agents::new(self)
                .get()
                .await?
                .iter()
                .find(|agent| agent.id == approval.agent_id)
                .map(|agent| without_markers(&agent.name))
        } else {
            None
        };
        let kind = match approval.kind.as_str() {
            "command" => texts::APPROVAL_COMMAND,
            "file-change" => texts::APPROVAL_FILE_CHANGE,
            _ => texts::APPROVAL_PERMISSIONS,
        };
        let detail = [&approval.command, &approval.cwd, &approval.reason]
            .into_iter()
            .filter_map(|part| part.as_deref().filter(|part| !part.is_empty()))
            .collect::<Vec<_>>()
            .join("\n");
        let detail = if detail.is_empty() {
            detail
        } else {
            prefix_utf16(
                &without_markers(&self.0.ports.redact_text(&detail).await?),
                APPROVAL_TEXT_LIMIT,
            )
        };
        let title = match &teammate {
            Some(name) if !name.is_empty() => texts::approval_title_teammate(name),
            _ => texts::APPROVAL_TITLE.into(),
        };
        let mut lines = vec![title, format!("**{kind}**")];
        if !detail.is_empty() {
            lines.push(format!("```\n{detail}\n```"));
        }
        if approval.owner_only {
            lines.push(texts::APPROVE_IN_APP.into());
        }
        let accept = token();
        let decline = token();
        let pending = Arc::new(Mutex::new(PendingApproval {
            request_id: approval.request_id.clone(),
            connection_id: link.connection_id.clone(),
            target,
            message_id: None,
            allowed_user_id: origin.map(|origin| origin.author_id),
            text: lines.join("\n"),
            answered: false,
            accept: accept.clone(),
            decline: decline.clone(),
            posting: false,
            owner_only: approval.owner_only,
        }));
        {
            let mut state = self.state();
            if state.resolved.contains(&approval.request_id) {
                return Ok(());
            }
            state.approvals.push((accept, Arc::clone(&pending)));
            state.approvals.push((decline, Arc::clone(&pending)));
        }
        if let Some(live) = self.live(&link.connection_id) {
            self.post_approval(&live, &pending).await?;
        }
        Ok(())
    }

    /// `#postApproval`: the request with Approve and Deny buttons. A failure tries again when the connection
    /// settles.
    pub(crate) async fn post_approval(
        &self,
        live: &Arc<Live>,
        pending: &Arc<Mutex<PendingApproval>>,
    ) -> ServiceResult<()> {
        let (target, body, connection_id) = {
            let mut p = lock(pending);
            p.posting = true;
            (
                p.target.clone(),
                MessageBody {
                    text: p.text.clone(),
                    buttons: (!p.owner_only).then(|| vec![
                        MessageButton {
                            action: ButtonAction::Accept,
                            label: texts::APPROVE.into(),
                            token: p.accept.clone(),
                            style: Some(ButtonStyle::Primary),
                        },
                        MessageButton {
                            action: ButtonAction::Decline,
                            label: texts::DENY.into(),
                            token: p.decline.clone(),
                            style: Some(ButtonStyle::Danger),
                        },
                    ]),
                    embeds: None,
                },
                p.connection_id.clone(),
            )
        };
        let posted = live.adapter.post(&target, &body).await;
        match &posted {
            Ok(message_id) => lock(pending).message_id = Some(message_id.clone()),
            Err(_) => self.settle_later(&connection_id),
        }
        lock(pending).posting = false;
        let message_id = posted?;
        let open = self
            .state()
            .approvals
            .iter()
            .any(|(_, candidate)| Arc::ptr_eq(candidate, pending));
        if !open && !lock(pending).answered {
            self.show_answered_on_host(live, pending, &message_id)
                .await?;
        }
        Ok(())
    }

    async fn show_answered_on_host(
        &self,
        live: &Arc<Live>,
        pending: &Arc<Mutex<PendingApproval>>,
        message_id: &str,
    ) -> ServiceResult<()> {
        let (target, text) = {
            let p = lock(pending);
            (p.target.clone(), p.text.clone())
        };
        live.adapter
            .edit(
                &target,
                message_id,
                &MessageBody::text(format!("{text}\n{}", texts::ANSWERED_ON_HOST)),
            )
            .await?;
        Ok(())
    }

    /// An approval answered elsewhere (`agent-input-resolved` of kind `approval`).
    pub fn approval_resolved(&self, request_id: Value) {
        let me = self.clone();
        self.dispatch(async move { me.handle_approval_resolved(&request_id).await });
    }

    /// `#approvalResolved`.
    pub(crate) async fn handle_approval_resolved(&self, request_id: &Value) -> ServiceResult<()> {
        let pending = {
            let mut state = self.state();
            let first = state
                .approvals
                .iter()
                .find(|(_, pending)| lock(pending).request_id == *request_id)
                .map(|(_, pending)| Arc::clone(pending));
            state
                .approvals
                .retain(|(_, pending)| lock(pending).request_id != *request_id);
            state.resolved.push_back(request_id.clone());
            if state.resolved.len() > RESOLVED_APPROVALS {
                state.resolved.pop_front();
            }
            first
        };
        let Some(pending) = pending else {
            return Ok(());
        };
        let (answered, connection_id, message_id) = {
            let p = lock(&pending);
            (p.answered, p.connection_id.clone(), p.message_id.clone())
        };
        if answered {
            return Ok(());
        }
        let (Some(message_id), Some(live)) = (message_id, self.live(&connection_id)) else {
            return Ok(());
        };
        self.show_answered_on_host(&live, &pending, &message_id)
            .await
    }

    /// `#action`: a Stop, Approve or Deny button.
    pub(crate) async fn action(
        &self,
        live: &Arc<Live>,
        action: InboundAction,
    ) -> ServiceResult<()> {
        let adapter = Arc::clone(&live.adapter);
        match action {
            InboundAction::Stop { base } => {
                let stop = self.state().status.stops.get(&base.token).cloned();
                let Some(stop) = stop else { return Ok(()) };
                if stop.connection_id != live.connection_id {
                    return Ok(());
                }
                if base.actor_id != stop.author_id {
                    adapter
                        .post_private(
                            &base.target,
                            &base.actor_id,
                            &texts::only_requester(&adapter.mention(&stop.author_id)),
                            base.reply_handle.as_deref(),
                        )
                        .await?;
                    return Ok(());
                }
                self.0
                    .ports
                    .stop_link(&stop.link_id, &stop.author_id)
                    .await?;
                Ok(())
            }
            InboundAction::Approval { decision, base } => {
                let pending = self
                    .state()
                    .approval(&base.token)
                    .filter(|pending| lock(pending).connection_id == live.connection_id);
                let Some(pending) = pending else {
                    let _ = adapter
                        .edit(
                            &base.target,
                            &base.platform_message_id,
                            &MessageBody::text(texts::REQUEST_INACTIVE),
                        )
                        .await;
                    return Ok(());
                };
                let allowed = lock(&pending).allowed_user_id.clone();
                if allowed.as_deref() != Some(base.actor_id.as_str()) {
                    let text = match &allowed {
                        Some(user) => texts::only_requester(&adapter.mention(user)),
                        None => texts::HOST_ONLY.into(),
                    };
                    adapter
                        .post_private(
                            &base.target,
                            &base.actor_id,
                            &text,
                            base.reply_handle.as_deref(),
                        )
                        .await?;
                    return Ok(());
                }
                let request_id = {
                    let mut p = lock(&pending);
                    p.answered = true;
                    p.request_id.clone()
                };
                let answered = self
                    .0
                    .ports
                    .respond_to_approval(&request_id, decision)
                    .await;
                let outcome = match (answered, decision) {
                    (Err(_), _) => texts::REQUEST_INACTIVE.into(),
                    (Ok(()), Decision::Accept) => {
                        texts::approved_by(&adapter.mention(&base.actor_id))
                    }
                    (Ok(()), Decision::Decline) => {
                        texts::denied_by(&adapter.mention(&base.actor_id))
                    }
                };
                self.state()
                    .approvals
                    .retain(|(_, candidate)| !Arc::ptr_eq(candidate, &pending));
                let (target, message_id, text) = {
                    let p = lock(&pending);
                    (
                        p.target.clone(),
                        p.message_id
                            .clone()
                            .unwrap_or_else(|| base.platform_message_id.clone()),
                        p.text.clone(),
                    )
                };
                adapter
                    .edit(
                        &target,
                        &message_id,
                        &MessageBody::text(format!("{text}\n{outcome}")),
                    )
                    .await?;
                Ok(())
            }
        }
    }
}
