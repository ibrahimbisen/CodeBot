use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::{Arc, Mutex, PoisonError, Weak};
use std::time::Duration;

use codebot_host::error::HostError;
use codebot_host::ports::{BoxFuture, HostResult, LockedScreenAccess};
use codebot_host::remote_screen::{CapturedFrame, FrameSink, StreamGuard};
use codebot_host::texts::text_with;
use codebot_screen_windows as screen;
use serde_json::{Value, json};
use tokio::task::spawn_blocking;

use super::{Failure, Link, SetupError, State, change, state, wake};
use crate::protocol::Answer;
use crate::rules::{Refusal, display_number};

const MAX_WIDTH: u16 = 1_920;
const SETTLE: Duration = Duration::from_millis(60);

#[derive(Default)]
pub struct Setup {
    known: AtomicU8,
    busy: AtomicBool,
}

impl Setup {
    fn keep(&self, state: State) -> State {
        let number = match state {
            State::Unsupported => 0,
            State::Off => 1,
            State::On => 2,
            State::Update => 3,
        };
        self.known.store(number, Ordering::SeqCst);
        state
    }

    pub fn refresh(&self) -> State {
        if !wake() {
            tracing::warn!("remote screen: the lock screen part did not accept this version of the app");
            return self.keep(State::Update);
        }
        self.keep(state())
    }

    pub fn now(&self) -> State {
        match self.known.load(Ordering::SeqCst) {
            1 => State::Off,
            2 => State::On,
            3 => State::Update,
            _ => State::Unsupported,
        }
    }
}

fn status_of(state: State) -> Value {
    let name = match state {
        State::Unsupported => "unsupported",
        State::Off => "off",
        State::On => "on",
        State::Update => "update",
    };
    json!({ "state": name, "platform": "win32" })
}

pub struct Access(pub Arc<Setup>);

impl LockedScreenAccess for Access {
    fn active(&self) -> bool {
        self.0.now() == State::On
    }

    fn status(&self) -> BoxFuture<'_, HostResult<Value>> {
        let setup = Arc::clone(&self.0);
        Box::pin(async move {
            let now = spawn_blocking(move || setup.refresh()).await.unwrap_or(State::Unsupported);
            Ok(status_of(now))
        })
    }

    fn set(&self, enabled: bool) -> BoxFuture<'_, HostResult<Value>> {
        let setup = Arc::clone(&self.0);
        Box::pin(async move {
            if setup.busy.swap(true, Ordering::SeqCst) {
                return Err(HostError::text("error.remote.lockedAccessBusy"));
            }
            let changing = Arc::clone(&setup);
            let changed = spawn_blocking(move || change(enabled).map(|state| changing.keep(state))).await;
            setup.busy.store(false, Ordering::SeqCst);
            match changed {
                Ok(Ok(state)) => Ok(status_of(state)),
                Ok(Err(reason)) => {
                    match reason {
                        SetupError::Declined => tracing::info!("remote screen: the admin prompt for the lock screen part was declined"),
                        SetupError::Failed(reason) => tracing::warn!("remote screen: the lock screen part was not changed: {reason}"),
                    }
                    Err(HostError::text("error.remote.lockedAccessChangeFailed"))
                }
                Err(_) => Err(HostError::text("error.remote.lockedAccessChangeFailed")),
            }
        })
    }
}

struct Live {
    link: Arc<Link>,
    sinks: Arc<Mutex<Vec<FrameSink>>>,
    last: Arc<Mutex<Option<Arc<CapturedFrame>>>>,
    ended: Arc<AtomicBool>,
    display: Mutex<u16>,
}

impl Drop for Live {
    fn drop(&mut self) {
        self.link.close();
    }
}

fn said(failure: &Failure) -> String {
    let key = match failure {
        Failure::NotInstalled => "status.remote.windowsLockScreenOff",
        Failure::Refused(Refusal::Changed | Refusal::Older | Refusal::OtherVersion | Refusal::OtherProgram | Refusal::NotAllowed) => "status.remote.windowsLockScreenUpdate",
        Failure::Refused(Refusal::OtherUser) => "status.remote.windowsLockScreenOtherUser",
        Failure::FalseService | Failure::Refused(Refusal::Failed | Refusal::Restarting) | Failure::Broken(_) => "status.remote.windowsLockScreenFailed",
    };
    tracing::warn!("remote screen: the lock screen part gave no connection: {failure:?}");
    text_with(key, &[("name", screen::computer_name().as_str().into())])
}

pub type StopAll = Arc<dyn Fn() + Send + Sync>;

pub struct SecureScreen {
    stop_all: StopAll,
    live: Mutex<Weak<Live>>,
}

impl SecureScreen {
    pub fn new(stop_all: StopAll) -> Self {
        Self { stop_all, live: Mutex::default() }
    }

    fn live(&self) -> Option<Arc<Live>> {
        self.live.lock().unwrap_or_else(PoisonError::into_inner).upgrade().filter(|live| !live.ended.load(Ordering::SeqCst))
    }

    fn open(&self) -> Result<Arc<Live>, Failure> {
        let mut known = self.live.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(live) = known.upgrade().filter(|live| !live.ended.load(Ordering::SeqCst)) {
            return Ok(live);
        }
        let live = Arc::new(Live { link: Arc::new(Link::open()?), sinks: Arc::default(), last: Arc::default(), ended: Arc::default(), display: Mutex::new(u16::MAX) });
        let (link, sinks, last, ended, stop_all) = (Arc::clone(&live.link), Arc::clone(&live.sinks), Arc::clone(&live.last), Arc::clone(&live.ended), Arc::clone(&self.stop_all));
        std::thread::Builder::new()
            .name("remote-lock-screen".into())
            .spawn(move || {
                read_pictures(&link, &sinks, &last, &stop_all);
                ended.store(true, Ordering::SeqCst);
                sinks.lock().unwrap_or_else(PoisonError::into_inner).clear();
                link.close();
                std::thread::sleep(SETTLE);
                if screen::desktop_state() == screen::Desktop::Normal {
                    screen::lift_held_keys();
                }
            })
            .map_err(|error| Failure::Broken(error.to_string()))?;
        *known = Arc::downgrade(&live);
        Ok(live)
    }

    pub fn frames(&self, display_id: Option<&str>, sink: FrameSink) -> Result<StreamGuard, String> {
        let live = self.open().map_err(|failure| said(&failure))?;
        let display = display_id.map_or(0, display_number);
        if let Some(frame) = live.last.lock().unwrap_or_else(PoisonError::into_inner).clone() {
            let _ = sink.send(Some(frame));
        }
        live.sinks.lock().unwrap_or_else(PoisonError::into_inner).push(sink);
        let mut shown = live.display.lock().unwrap_or_else(PoisonError::into_inner);
        if *shown != display {
            live.link.watch(display, MAX_WIDTH).map_err(|failure| said(&failure))?;
            *shown = display;
        }
        drop(shown);
        Ok(Box::new(live))
    }

    pub fn input(&self, input: &Value) -> Result<(), String> {
        let live = self.live().ok_or_else(|| "The lock screen is not connected now.".to_string())?;
        live.link.input(input).map_err(|_| "The lock screen did not take the input.".to_string())
    }

    pub fn release(&self) {
        if let Some(live) = self.live() {
            let _ = live.link.release();
        }
    }

    pub fn attention(&self) -> Result<(), String> {
        if let Some(live) = self.live() {
            return live.link.secure_attention().map_err(|failure| said(&failure));
        }
        let link = Link::open().map_err(|failure| said(&failure))?;
        link.secure_attention().map_err(|failure| said(&failure))
    }
}

fn read_pictures(link: &Link, sinks: &Mutex<Vec<FrameSink>>, last: &Mutex<Option<Arc<CapturedFrame>>>, stop_all: &StopAll) {
    while let Ok(answer) = link.next() {
        match answer {
            Answer::Picture { width, height, jpeg } => {
                let frame = Arc::new(CapturedFrame { width: u32::from(width), height: u32::from(height), jpeg });
                *last.lock().unwrap_or_else(PoisonError::into_inner) = Some(Arc::clone(&frame));
                sinks.lock().unwrap_or_else(PoisonError::into_inner).retain(|sink| sink.send(Some(Arc::clone(&frame))).is_ok());
                if link.seen().is_err() {
                    return;
                }
            }
            Answer::Stop => {
                tracing::info!("remote screen: a person at this computer stopped the remote control on the lock screen");
                stop_all();
            }
            Answer::Refused(reason) => {
                tracing::warn!("remote screen: the lock screen part ended the connection: {reason:?}");
                return;
            }
            Answer::Gone => return,
            Answer::Ready(_) => {}
        }
    }
}
