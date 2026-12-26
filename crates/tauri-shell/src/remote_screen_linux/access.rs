//! "Allow access before sign-in" of a Linux computer: the user service that starts the app on its virtual desktop.
use std::path::PathBuf;

use codebot_host::error::HostError;
use codebot_host::ports::{BoxFuture, HostResult, LockedScreenAccess};
use codebot_host::texts::text_with;
use codebot_screen_x11::service;
use codebot_screen_x11::virtual_desktop::missing;
use serde_json::{Value, json};
use std::sync::atomic::{AtomicBool, Ordering};

#[derive(Default)]
pub(super) struct DesktopAccess {
    on: AtomicBool,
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

impl DesktopAccess {
    async fn read(&self) -> HostResult<Value> {
        let on = tauri::async_runtime::spawn_blocking(service::enabled).await.unwrap_or(false);
        self.on.store(on, Ordering::SeqCst);
        Ok(json!({ "state": if on { "on" } else { "off" }, "platform": "linux" }))
    }
}

impl LockedScreenAccess for DesktopAccess {
    fn active(&self) -> bool {
        self.on.load(Ordering::SeqCst)
    }

    fn status(&self) -> BoxFuture<'_, HostResult<Value>> {
        Box::pin(self.read())
    }

    fn set(&self, enabled: bool) -> BoxFuture<'_, HostResult<Value>> {
        Box::pin(async move {
            if self.busy.swap(true, Ordering::SeqCst) {
                return Err(HostError::text("error.remote.lockedAccessBusy"));
            }
            let changed = tauri::async_runtime::spawn_blocking(move || change(enabled)).await;
            self.busy.store(false, Ordering::SeqCst);
            changed.map_err(|_| HostError::text("error.remote.linuxDesktopFailed"))??;
            self.read().await
        })
    }
}
