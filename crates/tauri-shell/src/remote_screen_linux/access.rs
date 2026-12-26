//! The two switches of a Linux computer, shaped like the ones of Windows: "Allow remote desktop on this computer"
//! (the screen of the signed-in session) and in it "Allow access before sign-in" (the user service that starts the app
//! on its virtual desktop). Both are off until a person turns them on.
use std::path::PathBuf;
use std::sync::Arc;

use codebot_host::error::HostError;
use codebot_host::ports::{BoxFuture, HostResult, LockedScreenAccess};
use codebot_host::texts::text_with;
use codebot_screen_x11::virtual_desktop::missing;
use codebot_screen_x11::{Share, service};
use serde_json::{Value, json};
use std::sync::atomic::{AtomicBool, Ordering};

pub(super) struct DesktopAccess {
    share: Arc<Share>,
    busy: AtomicBool,
}

/// The program that the service starts: an AppImage is the file that the user has, not the mounted copy of it.
fn program() -> Option<PathBuf> {
    std::env::var_os("APPIMAGE").filter(|value| !value.is_empty()).map(PathBuf::from).or_else(|| std::env::current_exe().ok())
}

fn change(enabled: bool) -> HostResult<()> {
    let failed = |reason: String| {
        tracing::warn!("remote screen: access before sign-in was not changed: {reason}");
        HostError::text("error.remote.linuxDesktopFailed")
    };
    if !enabled {
        return service::disable().map_err(failed);
    }
    let lacking = missing();
    if !lacking.is_empty() {
        return Err(HostError::plain(text_with("error.remote.linuxDesktopMissing", &[("programs", lacking.join(", ").as_str().into())])));
    }
    service::enable(&program().ok_or_else(|| failed("the program was not found".into()))?).map_err(failed)
}

fn state(on: bool) -> &'static str {
    if on { "on" } else { "off" }
}

fn save(share: &Share, on: bool) -> HostResult<()> {
    share.set(on).map_err(|error| {
        tracing::warn!("remote screen: the switch was not saved: {error}");
        HostError::text("error.remote.lockedAccessChangeFailed")
    })
}

impl DesktopAccess {
    pub(super) fn new(share: Arc<Share>) -> Self {
        Self { share, busy: AtomicBool::new(false) }
    }

    async fn read(&self) -> HostResult<Value> {
        // `None`: no systemd for this user, so there is no access before sign-in.
        let before = tauri::async_runtime::spawn_blocking(|| service::supported().then(service::enabled))
            .await
            .unwrap_or(None);
        self.share.set_before_sign_in(before == Some(true));
        let mut status = json!({ "state": state(self.share.on()), "platform": "linux" });
        if let (Some(before), Some(status)) = (before, status.as_object_mut()) {
            status.insert("beforeSignIn".into(), json!({ "state": state(before), "openAtLogin": false }));
        }
        Ok(status)
    }

    /// One change at a time.
    async fn apply(&self, work: impl FnOnce(&Share) -> HostResult<()> + Send + 'static) -> HostResult<Value> {
        if self.busy.swap(true, Ordering::SeqCst) {
            return Err(HostError::text("error.remote.lockedAccessBusy"));
        }
        let share = Arc::clone(&self.share);
        let changed = tauri::async_runtime::spawn_blocking(move || work(&share)).await;
        self.busy.store(false, Ordering::SeqCst);
        changed.map_err(|_| HostError::text("error.remote.lockedAccessChangeFailed"))??;
        self.read().await
    }
}

impl LockedScreenAccess for DesktopAccess {
    /// Somebody can be reached here without a person at the computer.
    fn active(&self) -> bool {
        self.share.on() && self.share.before_sign_in()
    }

    fn status(&self) -> BoxFuture<'_, HostResult<Value>> {
        Box::pin(self.read())
    }

    fn set(&self, enabled: bool) -> BoxFuture<'_, HostResult<Value>> {
        Box::pin(self.apply(move |share| {
            save(share, enabled)?;
            // Off takes access before sign-in with it.
            if !enabled && service::supported() {
                change(false)?;
            }
            Ok(())
        }))
    }

    fn set_before_sign_in(&self, enabled: bool) -> BoxFuture<'_, HostResult<Value>> {
        Box::pin(self.apply(move |share| {
            if enabled && !share.on() {
                return Err(HostError::text("error.remote.lockedAccessChangeFailed"));
            }
            change(enabled)
        }))
    }
}
