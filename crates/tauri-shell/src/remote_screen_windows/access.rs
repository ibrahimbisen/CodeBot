//! The locked-screen setting of this PC, with access before sign-in
//! (docs/codebot/windows-lock-screen.md#before-sign-in).
use std::io::Write;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use codebot_core::channels::Context;
use codebot_host::error::HostError;
use codebot_host::ports::{BoxFuture, HostResult, LockedScreenAccess};
use codebot_lock_screen::host::{Access, Setup};
use codebot_lock_screen::{State, before_sign_in};
use serde_json::{Value, json};

use crate::features::{app_variant, login_item, packaged};

const SETUP_FILE: &str = "before-sign-in.setup";

pub(super) struct LockAccess {
    context: Context,
    lock: Access,
    busy: AtomicBool,
}

impl LockAccess {
    pub(super) fn new(context: Context, setup: Arc<Setup>) -> Self {
        Self { context, lock: Access(setup), busy: AtomicBool::new(false) }
    }

    async fn before_sign_in(&self) -> Value {
        let stamp = codebot_core::channels::host::preboot_setup(&self.context).await.and_then(|setup| before_sign_in::stamp(&setup));
        let read = tokio::task::spawn_blocking(move || {
            let open_at_login = login_item::create(packaged(), &app_variant()).is_some_and(|item| item.read().unwrap_or(false));
            (codebot_lock_screen::before_sign_in_state(stamp.as_deref()), open_at_login)
        });
        let (state, open_at_login) = read.await.unwrap_or((State::Unsupported, false));
        json!({ "state": name(state), "openAtLogin": open_at_login })
    }

    async fn change_before_sign_in(&self, enabled: bool) -> HostResult<()> {
        let setup = match enabled {
            true => Some(
                codebot_core::channels::host::preboot_setup(&self.context)
                    .await
                    .ok_or_else(|| HostError::text("error.remote.beforeSignInNotReady"))?,
            ),
            false => None,
        };
        // The setup file holds the key of the server. It is in the data folder of the app, and only for this change.
        let file = self.context.user_data.join(SETUP_FILE);
        let changed = tokio::task::spawn_blocking(move || {
            let changed = match setup {
                Some(setup) => {
                    let _ = std::fs::remove_file(&file);
                    std::fs::File::create_new(&file)
                        .and_then(|mut created| created.write_all(&setup))
                        .map_err(|error| format!("the setup file was not written: {error}"))
                        .and_then(|()| codebot_lock_screen::change_before_sign_in(Some((&file, &setup))).map_err(|error| format!("{error:?}")))
                        .and_then(|()| {
                            // So that CodeBot takes over after the sign-in.
                            match login_item::create(packaged(), &app_variant()) {
                                Some(item) => item.write(true),
                                None => Ok(()),
                            }
                        })
                }
                None => codebot_lock_screen::change_before_sign_in(None).map_err(|error| format!("{error:?}")),
            };
            let _ = std::fs::remove_file(&file);
            changed
        })
        .await;
        match changed {
            Ok(Ok(())) => {
                if !enabled {
                    codebot_core::channels::host::renew_host_credential(&self.context).await;
                }
                Ok(())
            }
            Ok(Err(reason)) => {
                tracing::warn!("remote screen: access before sign-in was not changed: {reason}");
                Err(HostError::text("error.remote.lockedAccessChangeFailed"))
            }
            Err(_) => Err(HostError::text("error.remote.lockedAccessChangeFailed")),
        }
    }

    async fn with_before_sign_in(&self, mut status: Value) -> Value {
        // Without access while the computer is locked there is nothing to read, and the status stays as it was.
        let locked_access = matches!(status.get("state").and_then(Value::as_str), Some("on" | "update"));
        if locked_access && let Some(status) = status.as_object_mut() {
            status.insert("beforeSignIn".into(), self.before_sign_in().await);
        }
        status
    }
}

fn name(state: State) -> &'static str {
    match state {
        State::Unsupported => "unsupported",
        State::Off => "off",
        State::On => "on",
        State::Update => "update",
    }
}

impl LockedScreenAccess for LockAccess {
    fn active(&self) -> bool {
        self.lock.active()
    }

    fn status(&self) -> BoxFuture<'_, HostResult<Value>> {
        Box::pin(async move {
            let status = self.lock.status().await?;
            Ok(self.with_before_sign_in(status).await)
        })
    }

    fn set(&self, enabled: bool) -> BoxFuture<'_, HostResult<Value>> {
        Box::pin(async move {
            let status = self.lock.set(enabled).await?;
            Ok(self.with_before_sign_in(status).await)
        })
    }

    fn set_before_sign_in(&self, enabled: bool) -> BoxFuture<'_, HostResult<Value>> {
        Box::pin(async move {
            if self.busy.swap(true, Ordering::SeqCst) {
                return Err(HostError::text("error.remote.lockedAccessBusy"));
            }
            let changed = self.change_before_sign_in(enabled).await;
            self.busy.store(false, Ordering::SeqCst);
            changed?;
            self.status().await
        })
    }
}
