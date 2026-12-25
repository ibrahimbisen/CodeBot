//! App channels that the shell answers by composing internal core methods, the part of Electron's main process that
//! sits between an app channel and the Rust services. The renderer never names an internal method (`os:*`, `db:*`, ...):
//! it names the app channel, and this table decides which internal methods run.
//!
//! | Channel | Electron handler | Rust |
//! | --- | --- | --- |
//! | `notifications:get-preference`, `:set-preference` | notification-handlers.ts + NotificationPreferenceStore | `prefs.rs` (same file), the macOS first-use welcome notification through `os:notify.*` |
//! | `notifications:test` | `Notification` with the test text | `os:notify.isSupported`, `os:notify.show` |
//! | `notifications:open-settings` | `notificationSettingsUrl` + `shell.openExternal` | `os:notify.settingsUrl` + the opener |
//! | `storage:get-machine-metrics`, `:get-machine-load` | storage-handlers.ts + MachineMetricsSampler | `os:machine.metrics`, `os:machine.load` |
//!
//! Another server: the core reads its `machine-load-v1` route (`storage:machine.remoteLoad`) over the team connection.
//! The metrics of another server are that reading with the disk of its `storage:get-disk`. An older server without
//! that route gives its metrics through `machine-resources-v1` (`storage:machine.remoteResources`); a server with
//! neither answers `null`.
use std::future::Future;
use std::path::PathBuf;

use serde_json::{Value, json};
use tokio::sync::Mutex;

use crate::prefs::{NOTIFICATION_PREFERENCE_FILE, NotificationPreference, NotificationPreferenceStore};

pub const CHANNELS: &[&str] = &[
    "notifications:get-preference",
    "notifications:set-preference",
    "notifications:test",
    "notifications:open-settings",
    "storage:get-machine-metrics",
    "storage:get-machine-load",
];

/// `LOCAL_SERVER_ID` (packages/contracts/src/ipc-team-host.ts).
pub const LOCAL_SERVER_ID: &str = "local";
/// `INPUT_LIMITS.identifier`.
const MAX_IDENTIFIER: usize = 128;
/// The product name in notification titles (`new Notification({ title: "CodeBot", ... })`).
const NOTIFICATION_TITLE: &str = "CodeBot";

/// English texts of the i18n catalog (packages/i18n/src/messages/en); the only catalog there is. A test compares them.
pub mod text {
    pub const NOTIFICATION_TEST: &str = "Notifications are working.";
    pub const NOTIFICATION_WELCOME: &str = "CodeBot will tell you here when an agent needs you.";
    pub const NOTIFICATIONS_UNSUPPORTED: &str = "This system does not support desktop notifications.";
    pub const NOTIFICATIONS_BLOCKED: &str = "macOS blocks the notifications of CodeBot.";
    pub const NOTIFICATION_SETTINGS_MISSING: &str = "This system has no notification settings page.";
    pub const EXPLORER_CLIENT_UNSUPPORTED: &str = "This CodeBot version cannot show the files of a server.";
    pub const REMOTE_SERVER_NOT_FOUND: &str = "Remote server not found.";
    pub const CHOOSE_UPLOAD_FOLDER: &str = "Choose a folder. The page gets all files in it.";
}

const REMOTE_MACHINE_LOAD: &str = "storage:machine.remoteLoad";
const REMOTE_MACHINE_RESOURCES: &str = "storage:machine.remoteResources";

const REMOTE_DISK: &str = "storage:get-disk";

/// The metrics of another computer: its `machine-load-v1` reading with the disk of its data folder (`storage:get-disk`,
/// `{ freeBytes, totalBytes }`; the disk numbers are `null` when that reading failed or the server has no disk route).
fn remote_metrics(load: Value, disk: Value) -> Value {
    let Value::Object(mut metrics) = load else { return Value::Null };
    let count = |field: &str| disk.get(field).and_then(Value::as_u64);
    let (free, total) = (count("freeBytes"), count("totalBytes"));
    let used = free.zip(total).map(|(free, total)| total.saturating_sub(free));
    metrics.insert("diskUsedBytes".to_owned(), json!(used));
    metrics.insert("diskFreeBytes".to_owned(), json!(free));
    metrics.insert("diskTotalBytes".to_owned(), json!(total));
    metrics.insert("checkedAt".to_owned(), json!(codebot_os::machine::iso_time(std::time::SystemTime::now())));
    Value::Object(metrics)
}

pub fn handles(channel: &str) -> bool {
    CHANNELS.contains(&channel)
}

/// What a route may do outside itself: ask the in-process core (internal methods included) and open a link.
pub trait Effects: Sync {
    fn core(&self, method: &str, params: Value) -> impl Future<Output = Result<Value, String>> + Send;
    fn open_url(&self, url: &str) -> Result<(), String>;
}

pub struct Routes {
    user_data: PathBuf,
    platform: &'static str,
    notifications: Mutex<NotificationPreferenceStore>,
}

impl Routes {
    /// `user_data` is the app data folder (created when missing). `platform` is `std::env::consts::OS` outside tests.
    pub fn new(user_data: PathBuf, platform: &'static str) -> Self {
        if let Err(error) = std::fs::create_dir_all(&user_data) {
            tracing::warn!(?user_data, %error, "the app data folder could not be made");
        }
        let (store, error) = NotificationPreferenceStore::load(user_data.join(NOTIFICATION_PREFERENCE_FILE));
        if let Some(error) = error {
            tracing::warn!(%error, "the notification preference could not be read; the defaults apply");
        }
        Self { user_data, platform, notifications: Mutex::new(store) }
    }

    /// Runs one channel of [`CHANNELS`]. `args` are the renderer's invoke arguments (the payload is the first).
    pub async fn call<E: Effects>(&self, effects: &E, channel: &str, args: &[Value]) -> Result<Value, String> {
        let payload = args.first().unwrap_or(&Value::Null);
        match channel {
            "notifications:get-preference" => {
                let mut preference = self.notifications.lock().await.get().to_json();
                if let Some(permission) = self.system_permission(effects).await {
                    preference["systemPermission"] = json!(permission);
                }
                Ok(preference)
            }
            "notifications:set-preference" => {
                let preference = NotificationPreference::parse(payload)?;
                let mut store = self.notifications.lock().await;
                let saved = store
                    .set(preference)
                    .map_err(|e| format!("The notification preference could not be saved: {e}"))?;
                // The preference is saved: a failed welcome notification must not make the switch show an error.
                if let Err(error) = self.request_permission(effects, &mut store).await {
                    tracing::warn!(%error, "the welcome notification was not shown");
                }
                Ok(saved.to_json())
            }
            "notifications:test" => {
                if !supported(effects).await? {
                    return Err(text::NOTIFICATIONS_UNSUPPORTED.into());
                }
                if self.system_permission(effects).await.as_deref() == Some("denied") {
                    return Err(text::NOTIFICATIONS_BLOCKED.into());
                }
                show(effects, text::NOTIFICATION_TEST).await?;
                Ok(Value::Null)
            }
            "notifications:open-settings" => {
                let answer = effects.core("os:notify.settingsUrl", json!({ "platform": self.platform })).await?;
                let url = answer.get("url").and_then(Value::as_str).ok_or(text::NOTIFICATION_SETTINGS_MISSING)?;
                effects.open_url(url)?;
                Ok(Value::Null)
            }
            "storage:get-machine-metrics" | "storage:get-machine-load" => {
                let server_id = agent_scope(payload)?;
                if server_id != LOCAL_SERVER_ID {
                    let scope = json!({ "serverId": server_id });
                    if channel == "storage:get-machine-load" {
                        return effects.core(REMOTE_MACHINE_LOAD, scope).await;
                    }
                    let (load, disk) =
                        tokio::join!(effects.core(REMOTE_MACHINE_LOAD, scope.clone()), effects.core(REMOTE_DISK, scope.clone()));
                    let load = load?;
                    if load.is_null() {
                        return effects.core(REMOTE_MACHINE_RESOURCES, scope).await;
                    }
                    return Ok(remote_metrics(load, disk.unwrap_or(Value::Null)));
                }
                let method =
                    if channel == "storage:get-machine-metrics" { "os:machine.metrics" } else { "os:machine.load" };
                effects.core(method, json!({ "dataPath": self.user_data })).await
            }
            other => Err(format!("channel not implemented in the Rust shell: {other}")),
        }
    }

    /// The notification preference now (`notificationPreference.get()`), for the shell's own desktop notifications
    /// (`features::workflow_notices`).
    pub async fn notification_preference(&self) -> NotificationPreference {
        self.notifications.lock().await.get()
    }

    async fn system_permission<E: Effects>(&self, effects: &E) -> Option<String> {
        if self.platform != "macos" {
            return None;
        }
        let answer = effects.core("os:notify.permission", Value::Null).await.ok()?;
        if let Some(failure) = answer.get("failure").and_then(Value::as_str) {
            tracing::warn!(%failure, "macOS did not show a notification");
        }
        answer.get("permission").and_then(Value::as_str).filter(|permission| *permission != "unknown").map(str::to_owned)
    }

    /// `requestNotificationPermission`: on macOS the first time notifications are on, mark it and show the welcome
    /// notification (that is what makes macOS ask for permission).
    async fn request_permission<E: Effects>(
        &self,
        effects: &E,
        store: &mut NotificationPreferenceStore,
    ) -> Result<(), String> {
        if self.platform != "macos" || store.permission_requested() || !store.get().desktop_notifications {
            return Ok(());
        }
        store
            .mark_permission_requested()
            .map_err(|e| format!("The notification preference could not be saved: {e}"))?;
        if supported(effects).await? {
            show(effects, text::NOTIFICATION_WELCOME).await?;
        }
        Ok(())
    }
}

async fn supported<E: Effects>(effects: &E) -> Result<bool, String> {
    let answer = effects.core("os:notify.isSupported", Value::Null).await?;
    Ok(answer.get("supported").and_then(Value::as_bool).unwrap_or(false))
}

async fn show<E: Effects>(effects: &E, body: &str) -> Result<(), String> {
    effects.core("os:notify.show", json!({ "title": NOTIFICATION_TITLE, "body": body })).await.map(|_| ())
}

/// `agentScope` (src/main/ipc/agent-inputs.ts): the `serverId` of `{ serverId, payload }`.
pub fn agent_scope(value: &Value) -> Result<&str, String> {
    if !value.is_object() {
        return Err("Invalid agent request.".into());
    }
    match value.get("serverId").and_then(Value::as_str) {
        Some(id) if !id.trim().is_empty() => {
            if id.encode_utf16().count() > MAX_IDENTIFIER {
                Err("serverId is too long.".into())
            } else {
                Ok(id)
            }
        }
        _ => Err("serverId is required.".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::Core;
    use codebot_core::ServicesConfig;
    use std::sync::{Arc, Mutex as StdMutex};

    /// The real in-process core for every internal method, except that notifications are recorded, not shown.
    struct Recording {
        core: Arc<Core>,
        shown: StdMutex<Vec<Value>>,
        opened: StdMutex<Vec<String>>,
        supported: bool,
        permission: StdMutex<&'static str>,
    }

    impl Effects for Recording {
        async fn core(&self, method: &str, params: Value) -> Result<Value, String> {
            match method {
                "os:notify.show" => {
                    self.shown.lock().unwrap().push(params);
                    Ok(Value::Null)
                }
                "os:notify.isSupported" => Ok(json!({ "supported": self.supported })),
                "os:notify.permission" => Ok(json!({ "permission": *self.permission.lock().unwrap(), "failure": null })),
                REMOTE_MACHINE_LOAD => Ok(match params["serverId"].as_str() {
                    Some("srv-2") => json!({
                        "cpuPercent": 7, "cpuMillicores": 1, "memoryAvailableBytes": 2, "memoryTotalBytes": 4, "gpuPercent": null
                    }),
                    _ => Value::Null,
                }),
                REMOTE_DISK if params["serverId"] == "srv-2" => Ok(json!({ "freeBytes": 30, "totalBytes": 100 })),
                REMOTE_MACHINE_RESOURCES => Ok(match params["serverId"].as_str() {
                    Some("srv-3") => json!({ "cpuPercent": 9, "diskTotalBytes": 10 }),
                    _ => Value::Null,
                }),
                _ => self.core.request(method, params).await.map_err(|e| e.message),
            }
        }
        fn open_url(&self, url: &str) -> Result<(), String> {
            self.opened.lock().unwrap().push(url.to_owned());
            Ok(())
        }
    }

    fn effects(supported: bool) -> Recording {
        Recording {
            core: Core::start(ServicesConfig::with_shared_folders(vec![]), Arc::new(|_, _| {})),
            shown: StdMutex::default(),
            opened: StdMutex::default(),
            supported,
            permission: StdMutex::new("unknown"),
        }
    }

    fn run<T>(future: impl Future<Output = T>) -> T {
        tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap().block_on(future)
    }

    #[test]
    fn every_channel_is_an_app_request_channel_and_not_a_core_name() {
        let contract = std::fs::read_to_string(codebot_core::domain_endpoints::contract_file()).unwrap();
        let channels = codebot_core::domain_endpoints::contract_request_channels(&contract);
        for name in CHANNELS {
            assert!(channels.contains(*name), "{name} is not an app request channel");
            assert!(!codebot_core::domain_endpoints::renderer_may_call(name), "{name} is also a core name");
        }
    }

    #[test]
    fn texts_match_the_english_catalog() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../packages/i18n/src/messages/en");
        let catalog = |file: &str| std::fs::read_to_string(root.join(file)).unwrap();
        let notification = catalog("notification.ts");
        let errors = catalog("error/app.ts");
        let explorer = catalog("error/explorer.ts");
        let remote = catalog("error/remote.ts");
        let dialog = catalog("dialog.ts");
        for (source, key, value) in [
            (&notification, "notification.test", text::NOTIFICATION_TEST),
            (&notification, "notification.welcome", text::NOTIFICATION_WELCOME),
            (&errors, "error.app.notificationsUnsupported", text::NOTIFICATIONS_UNSUPPORTED),
            (&notification, "notification.blocked", text::NOTIFICATIONS_BLOCKED),
            (&errors, "error.app.notificationSettingsMissing", text::NOTIFICATION_SETTINGS_MISSING),
            (&explorer, "error.explorer.clientUnsupported", text::EXPLORER_CLIENT_UNSUPPORTED),
            (&remote, "error.remote.serverNotFound", text::REMOTE_SERVER_NOT_FOUND),
            (&dialog, "dialog.chooseUploadFolder", text::CHOOSE_UPLOAD_FOLDER),
        ] {
            assert!(source.contains(&format!("\"{key}\": {}", serde_json::to_string(value).unwrap())), "{key} changed");
        }
    }

    #[test]
    fn notification_preference_and_the_macos_welcome() {
        let dir = tempfile::tempdir().unwrap();
        let effects = effects(true);
        let routes = Routes::new(dir.path().to_path_buf(), "macos");
        run(async {
            let start = routes.call(&effects, "notifications:get-preference", &[]).await.unwrap();
            assert_eq!(start, json!({"desktopNotifications": true, "messagePreview": true}));
            let bad =
                routes.call(&effects, "notifications:set-preference", &[json!({"desktopNotifications": true})]).await;
            assert_eq!(bad.unwrap_err(), "Notification preference is required.");
            let saved = routes
                .call(
                    &effects,
                    "notifications:set-preference",
                    &[json!({"desktopNotifications": true, "messagePreview": false})],
                )
                .await
                .unwrap();
            assert_eq!(saved, json!({"desktopNotifications": true, "messagePreview": false}));
            // The first save on macOS shows the welcome notification once.
            routes
                .call(
                    &effects,
                    "notifications:set-preference",
                    &[json!({"desktopNotifications": true, "messagePreview": true})],
                )
                .await
                .unwrap();
        });
        let shown = effects.shown.lock().unwrap().clone();
        assert_eq!(shown, vec![json!({"title": "CodeBot", "body": text::NOTIFICATION_WELCOME})]);
        let file = std::fs::read_to_string(dir.path().join(NOTIFICATION_PREFERENCE_FILE)).unwrap();
        assert_eq!(
            file,
            "{\"version\":1,\"desktopNotifications\":true,\"messagePreview\":true,\"permissionRequested\":true}\n"
        );
        // A new shell reads the same file.
        let again = Routes::new(dir.path().to_path_buf(), "macos");
        assert_eq!(run(again.call(&effects, "notifications:get-preference", &[])).unwrap()["messagePreview"], true);
    }

    #[test]
    fn no_welcome_off_macos_or_when_notifications_are_off() {
        let dir = tempfile::tempdir().unwrap();
        let effects = effects(true);
        let linux = Routes::new(dir.path().join("linux"), "linux");
        run(linux.call(
            &effects,
            "notifications:set-preference",
            &[json!({"desktopNotifications": true, "messagePreview": true})],
        ))
        .unwrap();
        let mac = Routes::new(dir.path().join("mac"), "macos");
        run(mac.call(
            &effects,
            "notifications:set-preference",
            &[json!({"desktopNotifications": false, "messagePreview": true})],
        ))
        .unwrap();
        assert!(effects.shown.lock().unwrap().is_empty());
    }

    #[test]
    fn test_notification_and_settings_page() {
        let dir = tempfile::tempdir().unwrap();
        let effects = effects(true);
        let mac = Routes::new(dir.path().to_path_buf(), "macos");
        run(mac.call(&effects, "notifications:test", &[])).unwrap();
        assert_eq!(effects.shown.lock().unwrap()[0], json!({"title": "CodeBot", "body": text::NOTIFICATION_TEST}));
        run(mac.call(&effects, "notifications:open-settings", &[])).unwrap();
        assert_eq!(
            effects.opened.lock().unwrap()[0],
            "x-apple.systempreferences:com.apple.Notifications-Settings.extension"
        );
        let windows = Routes::new(dir.path().to_path_buf(), "windows");
        run(windows.call(&effects, "notifications:open-settings", &[])).unwrap();
        assert_eq!(effects.opened.lock().unwrap()[1], "ms-settings:notifications");
        let linux = Routes::new(dir.path().to_path_buf(), "linux");
        assert_eq!(
            run(linux.call(&effects, "notifications:open-settings", &[])).unwrap_err(),
            text::NOTIFICATION_SETTINGS_MISSING
        );

        let unsupported = self::effects(false);
        assert_eq!(
            run(mac.call(&unsupported, "notifications:test", &[])).unwrap_err(),
            text::NOTIFICATIONS_UNSUPPORTED
        );
        assert!(unsupported.shown.lock().unwrap().is_empty());
    }

    #[test]
    fn the_preference_says_when_macos_blocks_the_notifications() {
        let dir = tempfile::tempdir().unwrap();
        let effects = self::effects(true);
        let mac = Routes::new(dir.path().to_path_buf(), "macos");
        let read = |routes: &Routes| run(routes.call(&effects, "notifications:get-preference", &[])).unwrap();
        assert_eq!(read(&mac).get("systemPermission"), None, "outside an app bundle the state is not known");
        *effects.permission.lock().unwrap() = "granted";
        assert_eq!(read(&mac)["systemPermission"], "granted");
        run(mac.call(&effects, "notifications:test", &[])).unwrap();
        assert_eq!(effects.shown.lock().unwrap().len(), 1);
        *effects.permission.lock().unwrap() = "denied";
        assert_eq!(read(&mac)["systemPermission"], "denied");
        assert_eq!(run(mac.call(&effects, "notifications:test", &[])).unwrap_err(), text::NOTIFICATIONS_BLOCKED);
        assert_eq!(effects.shown.lock().unwrap().len(), 1, "a blocked test shows nothing and says so");
        let windows = Routes::new(dir.path().to_path_buf(), "windows");
        assert_eq!(read(&windows).get("systemPermission"), None);
    }

    #[test]
    fn machine_metrics_and_load_of_the_local_machine() {
        let dir = tempfile::tempdir().unwrap();
        let effects = effects(true);
        let routes = Routes::new(dir.path().to_path_buf(), std::env::consts::OS);
        let local = [json!({"serverId": "local"})];
        let metrics = run(routes.call(&effects, "storage:get-machine-metrics", &local)).unwrap();
        assert!(metrics["diskTotalBytes"].as_u64().unwrap() > 0, "{metrics}");
        assert!(metrics["memoryTotalBytes"].as_u64().unwrap() > 0, "{metrics}");
        assert!(metrics["checkedAt"].as_str().unwrap().ends_with('Z'));
        let load = run(routes.call(&effects, "storage:get-machine-load", &local)).unwrap();
        let mut keys: Vec<_> = load.as_object().unwrap().keys().cloned().collect();
        keys.sort();
        keys.retain(|key| key != "disks" && key != "gpus");
        assert_eq!(keys, ["cpuMillicores", "cpuPercent", "gpuPercent", "memoryAvailableBytes", "memoryTotalBytes"]);
        // Another server: the core reads its machine-load-v1 route; a server without it answers null.
        assert_eq!(
            run(routes.call(&effects, "storage:get-machine-load", &[json!({"serverId": "srv-1"})])).unwrap(),
            Value::Null
        );
        assert_eq!(
            run(routes.call(&effects, "storage:get-machine-metrics", &[json!({"serverId": "srv-1"})])).unwrap(),
            Value::Null
        );
        // An older server: its machine-resources-v1 metrics as they are.
        assert_eq!(
            run(routes.call(&effects, "storage:get-machine-metrics", &[json!({"serverId": "srv-3"})])).unwrap(),
            json!({ "cpuPercent": 9, "diskTotalBytes": 10 })
        );
        let other = [json!({"serverId": "srv-2"})];
        let remote = run(routes.call(&effects, "storage:get-machine-metrics", &other)).unwrap();
        assert_eq!((&remote["diskUsedBytes"], &remote["diskFreeBytes"], &remote["diskTotalBytes"]), (&json!(70), &json!(30), &json!(100)));
        assert_eq!(remote["cpuPercent"], 7);
        assert_eq!(remote["memoryTotalBytes"], 4);
        assert!(remote["checkedAt"].as_str().unwrap().ends_with('Z'));
        assert_eq!(run(routes.call(&effects, "storage:get-machine-load", &other)).unwrap()["memoryAvailableBytes"], 2);
        // The scope is checked like `agentScope`.
        assert_eq!(run(routes.call(&effects, "storage:get-machine-load", &[])).unwrap_err(), "Invalid agent request.");
        assert_eq!(
            run(routes.call(&effects, "storage:get-machine-load", &[json!({"serverId": " "})])).unwrap_err(),
            "serverId is required."
        );
        let long = "x".repeat(129);
        assert_eq!(
            run(routes.call(&effects, "storage:get-machine-load", &[json!({ "serverId": long })])).unwrap_err(),
            "serverId is too long."
        );
    }
}
