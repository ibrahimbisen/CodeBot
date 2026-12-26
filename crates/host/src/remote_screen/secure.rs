use std::sync::Arc;
use std::time::Duration;

use codebot_team::server::SocketSender;
use serde_json::{Value, json};

use super::{FrameOut, RemoteScreenGateway, ScreenPort};
use crate::texts::{text, text_with};

const POLL: Duration = Duration::from_millis(150);
const DISPLAY_AGE: Duration = Duration::from_secs(1);
const FIRST_PICTURE_PATIENCE: Duration = Duration::from_secs(10);
const RETRY_PAUSE: Duration = Duration::from_secs(3);

pub(super) struct Player<'a> {
    pub port: &'a Arc<dyn ScreenPort>,
    pub owner: bool,
    pub display: Option<String>,
}

impl Player<'_> {
    pub async fn play(&self, input: Value) -> Result<(), String> {
        let refused = || Err("Only the owner can control the lock screen.".to_string());
        if input.get("action").and_then(Value::as_str) == Some("secureAttention") {
            return if self.owner { self.port.secure_attention().await } else { refused() };
        }
        if self.port.secure_screen() {
            return if self.owner { self.port.secure_input(input).await } else { refused() };
        }
        match &self.display {
            Some(display) => self.port.input(display.clone(), input).await,
            None => Err("This computer has no display.".to_string()),
        }
    }
}

#[derive(Default)]
pub(super) struct LockedNotice(Option<String>);

impl LockedNotice {
    fn tell(&mut self, port: &Arc<dyn ScreenPort>, out: &FrameOut, failure: Option<&str>) {
        let detail = match failure {
            Some(reason) => Some(reason.to_string()),
            None => port.locked_message_for(out.owner),
        };
        let message = detail.clone().unwrap_or_else(|| text_with("status.remote.screenLocked", &[("name", port.names().0.as_str().into())]));
        let allow = out.owner && port.secure_offer();
        let key = format!("{allow}{message}");
        if self.0.as_ref() == Some(&key) {
            return;
        }
        let mut told = json!({ "type": "locked", "locked": true, "message": message, "allow": allow });
        if let Some(detail) = detail {
            told["detail"] = detail.into();
        }
        out.sender.send_text(told.to_string());
        self.0 = Some(key);
    }

    pub fn clear(&mut self, out: &FrameOut) {
        if self.0.take().is_some() {
            out.sender.send_text(json!({ "type": "locked", "locked": false }).to_string());
        }
    }
}

const LOCK_PART_PAUSE: Duration = Duration::from_secs(2);

pub(super) async fn tell_lock_part(port: Arc<dyn ScreenPort>, sender: SocketSender) {
    let mut told = None;
    while sender.is_open() {
        let message = port.lock_part_notice();
        if message != told {
            sender.send_text(json!({ "type": "lockPart", "message": message }).to_string());
            told = message;
        }
        tokio::time::sleep(LOCK_PART_PAUSE).await;
    }
}

fn picture_missing(port: &Arc<dyn ScreenPort>) -> String {
    port.secure_picture_missing().unwrap_or_else(|| text("status.remote.windowsLockScreenNoPicture"))
}

struct Seen(Option<(String, tokio::time::Instant)>);

impl Seen {
    fn start(&mut self, gateway: &RemoteScreenGateway, id: &str) {
        if self.0.is_some() {
            return;
        }
        let who = gateway.sessions().get(id).map(|session| session.member_name.clone()).unwrap_or_default();
        tracing::info!("remote screen: the lock screen is open for the owner {who}, session {id}");
        self.0 = Some((id.to_string(), tokio::time::Instant::now()));
    }
}

impl Drop for Seen {
    fn drop(&mut self) {
        if let Some((id, since)) = &self.0 {
            tracing::info!("remote screen: the lock screen session {id} ended after {} seconds", since.elapsed().as_secs());
        }
    }
}

enum SecureEnd {
    Closed,
    Changed,
    Failed(String),
}

pub(super) async fn locked_loop(gateway: &Arc<RemoteScreenGateway>, port: &Arc<dyn ScreenPort>, out: &mut FrameOut, notice: &mut LockedNotice) -> bool {
    // Since when the lock screen part gives no picture. It ends a try without a reason when Windows says "locked"
    // but does not show the secure desktop, and the viewer must not wait without a text.
    let mut blank_since = None;
    // Each time the owner sees a lock screen goes to the log, from the first try to its end.
    let mut seen = Seen(None);
    while port.screen_locked() {
        if !out.sender.is_open() {
            return false;
        }
        if !(out.owner && port.secure_screen()) {
            notice.tell(port, out, None);
            tokio::time::sleep(POLL).await;
            continue;
        }
        seen.start(gateway, &out.id);
        match secure_loop(gateway, port, out, notice, &mut blank_since).await {
            SecureEnd::Closed => return false,
            SecureEnd::Changed => {
                let since = *blank_since.get_or_insert_with(tokio::time::Instant::now);
                if port.screen_locked() && since.elapsed() >= FIRST_PICTURE_PATIENCE {
                    notice.tell(port, out, Some(&picture_missing(port)));
                }
                tokio::time::sleep(POLL).await;
            }
            SecureEnd::Failed(reason) => {
                if port.screen_locked() {
                    notice.tell(port, out, Some(&reason));
                }
                let until = tokio::time::Instant::now() + RETRY_PAUSE;
                while port.screen_locked() && out.sender.is_open() && tokio::time::Instant::now() < until {
                    tokio::time::sleep(POLL).await;
                }
            }
        }
    }
    out.sender.is_open()
}

async fn secure_loop(
    gateway: &Arc<RemoteScreenGateway>,
    port: &Arc<dyn ScreenPort>,
    out: &mut FrameOut,
    notice: &mut LockedNotice,
    blank_since: &mut Option<tokio::time::Instant>,
) -> SecureEnd {
    let display = gateway.display_id().await;
    let (sink, mut frames) = tokio::sync::watch::channel(None);
    let guard = match port.secure_frames(display.clone(), sink).await {
        Ok(guard) => guard,
        Err(reason) => return SecureEnd::Failed(reason),
    };
    out.pointer.send_replace(false);
    out.sender.send_text(json!({ "type": "stream", "codec": "jpeg" }).to_string());
    let deadline = tokio::time::Instant::now() + FIRST_PICTURE_PATIENCE;
    let mut display_read = tokio::time::Instant::now();
    let mut got = false;
    let mut check = tokio::time::interval(POLL);
    check.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let end = loop {
        tokio::select! {
            changed = frames.changed() => {
                if changed.is_err() {
                    break SecureEnd::Changed;
                }
                let frame = frames.borrow_and_update().clone();
                if let Some(frame) = frame {
                    got = true;
                    *blank_since = None;
                    notice.clear(out);
                    if !out.send(&frame).await {
                        break SecureEnd::Closed;
                    }
                }
            }
            _ = check.tick() => {
                if !out.sender.is_open() {
                    break SecureEnd::Closed;
                }
                if !port.screen_locked() || !port.secure_screen() {
                    break SecureEnd::Changed;
                }
                if !got && tokio::time::Instant::now() >= deadline {
                    break SecureEnd::Failed(picture_missing(port));
                }
                if display_read.elapsed() >= DISPLAY_AGE {
                    display_read = tokio::time::Instant::now();
                    if gateway.display_id().await != display {
                        break SecureEnd::Changed;
                    }
                }
            }
        }
    };
    drop(guard);
    end
}

#[cfg(test)]
#[path = "secure_tests.rs"]
mod tests;
