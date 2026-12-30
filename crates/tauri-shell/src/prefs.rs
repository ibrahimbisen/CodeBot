//! Preference files of the app data folder, written the way `writeJsonFileAtomically` (src/backend/atomic-json-file.ts)
//! writes them, and the notification preference (`NotificationPreferenceStore`, src/main/notification-preference-store.ts).
//!
//! The files are shared with the Electron app (same names, same `version` field), so a profile moves between the two
//! shells without a conversion.
use serde_json::{Value, json};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

/// `NOTIFICATION_PREFERENCE_FILE` in src/main/application-services.ts.
pub const NOTIFICATION_PREFERENCE_FILE: &str = "codebot-notification-preference-v1.json";

/// `HELD_TARGET_WAITS_MS`: Windows can refuse a rename while another program (a virus scanner, a backup tool) holds
/// the target. Wait and try again, then write in place.
const HELD_TARGET_WAITS: [Duration; 5] = [
    Duration::from_millis(10),
    Duration::from_millis(50),
    Duration::from_millis(100),
    Duration::from_millis(250),
    Duration::from_millis(500),
];

static TEMPORARY: AtomicU64 = AtomicU64::new(0);

/// `writeJsonFileAtomically`: the JSON text plus a line end, written to a temporary file next to the target (mode 0600),
/// flushed to disk and renamed over the target. The folder must exist (the TypeScript default).
pub fn write_json_atomically(path: &Path, value: &Value) -> std::io::Result<()> {
    let mut text = serde_json::to_vec(value).map_err(std::io::Error::other)?;
    text.push(b'\n');
    write_atomically(path, &text)
}

pub fn write_atomically(path: &Path, content: &[u8]) -> std::io::Result<()> {
    let unique = format!(
        "{}.{}.{}",
        std::process::id(),
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_nanos(),
        TEMPORARY.fetch_add(1, Ordering::Relaxed)
    );
    let mut temporary = path.as_os_str().to_owned();
    temporary.push(format!(".{unique}.tmp"));
    let temporary = PathBuf::from(temporary);
    let outcome = write_then_rename(&temporary, path, content);
    if outcome.is_err() {
        let _ = std::fs::remove_file(&temporary);
    }
    outcome
}

fn write_then_rename(temporary: &Path, path: &Path, content: &[u8]) -> std::io::Result<()> {
    write_and_flush(temporary, content)?;
    let mut waits = HELD_TARGET_WAITS.iter();
    loop {
        match std::fs::rename(temporary, path) {
            Ok(()) => return Ok(()),
            Err(error) if codebot_bridge::files::held_by_another_program(&error) => match waits.next() {
                Some(wait) => std::thread::sleep(*wait),
                None => {
                    let _ = std::fs::remove_file(temporary);
                    return write_and_flush(path, content);
                }
            },
            Err(error) => return Err(error),
        }
    }
}

fn write_and_flush(path: &Path, content: &[u8]) -> std::io::Result<()> {
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(path)?;
    file.write_all(content)?;
    file.sync_all()
}

/// `NotificationPreference` of the IPC contract plus the stored `permissionRequested` flag.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NotificationPreference {
    pub desktop_notifications: bool,
    pub message_preview: bool,
}

impl NotificationPreference {
    pub fn to_json(self) -> Value {
        json!({ "desktopNotifications": self.desktop_notifications, "messagePreview": self.message_preview })
    }

    /// `parseNotificationPreference` (src/main/ipc/app-inputs.ts).
    pub fn parse(input: &Value) -> Result<Self, String> {
        match (
            input.get("desktopNotifications").and_then(Value::as_bool),
            input.get("messagePreview").and_then(Value::as_bool),
        ) {
            (Some(desktop_notifications), Some(message_preview)) if input.is_object() => {
                Ok(Self { desktop_notifications, message_preview })
            }
            _ => Err("Notification preference is required.".into()),
        }
    }
}

/// `DEFAULT_PREFERENCE`.
const DEFAULT_NOTIFICATIONS: NotificationPreference =
    NotificationPreference { desktop_notifications: true, message_preview: true };

/// Port of `NotificationPreferenceStore`. Not shared between threads by itself: the shell keeps it behind a mutex,
/// which plays the part of the TypeScript write semaphore.
pub struct NotificationPreferenceStore {
    path: PathBuf,
    preference: NotificationPreference,
    permission_requested: bool,
}

impl NotificationPreferenceStore {
    /// `new NotificationPreferenceStore(path)` then `load()`. A missing or unreadable JSON file keeps the defaults, like
    /// the TypeScript store; any other read error is returned with the defaults in place.
    pub fn load(path: PathBuf) -> (Self, Option<std::io::Error>) {
        let mut store = Self { path, preference: DEFAULT_NOTIFICATIONS, permission_requested: false };
        let error = match std::fs::read_to_string(&store.path) {
            Ok(text) => {
                if let Ok(parsed) = serde_json::from_str::<Value>(&text) {
                    store.apply(&parsed);
                }
                None
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
            Err(error) => Some(error),
        };
        (store, error)
    }

    fn apply(&mut self, parsed: &Value) {
        let Some(desktop_notifications) = parsed.get("desktopNotifications").and_then(Value::as_bool) else { return };
        if !parsed.is_object() || parsed.get("version") != Some(&json!(1)) {
            return;
        }
        self.preference = NotificationPreference {
            desktop_notifications,
            message_preview: parsed.get("messagePreview") != Some(&Value::Bool(false)),
        };
        self.permission_requested = parsed.get("permissionRequested") == Some(&Value::Bool(true));
    }

    pub fn get(&self) -> NotificationPreference {
        self.preference
    }

    pub fn permission_requested(&self) -> bool {
        self.permission_requested
    }

    /// `set`: writes the file, then keeps the new values (only when the write worked).
    pub fn set(&mut self, preference: NotificationPreference) -> std::io::Result<NotificationPreference> {
        self.write(preference, self.permission_requested)?;
        Ok(self.get())
    }

    pub fn mark_permission_requested(&mut self) -> std::io::Result<()> {
        self.write(self.preference, true)
    }

    fn write(&mut self, preference: NotificationPreference, permission_requested: bool) -> std::io::Result<()> {
        write_json_atomically(
            &self.path,
            &json!({
                "version": 1,
                "desktopNotifications": preference.desktop_notifications,
                "messagePreview": preference.message_preview,
                "permissionRequested": permission_requested,
            }),
        )?;
        self.preference = preference;
        self.permission_requested = permission_requested;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn atomic_write_replaces_the_file_and_leaves_no_temporary_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.json");
        write_json_atomically(&path, &json!({"version": 1, "b": 2})).unwrap();
        write_json_atomically(&path, &json!({"version": 1, "b": 3})).unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "{\"version\":1,\"b\":3}\n");
        let names: Vec<_> = std::fs::read_dir(dir.path()).unwrap().map(|e| e.unwrap().file_name()).collect();
        assert_eq!(names.len(), 1, "{names:?}");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
        }
        // The folder must exist, like the TypeScript default.
        assert!(write_json_atomically(&dir.path().join("missing/a.json"), &json!({"version": 1})).is_err());
    }

    #[test]
    fn notification_preference_file_round_trip_and_old_files() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(NOTIFICATION_PREFERENCE_FILE);
        let (mut store, error) = NotificationPreferenceStore::load(path.clone());
        assert!(error.is_none());
        assert_eq!(store.get(), DEFAULT_NOTIFICATIONS);
        assert!(!store.permission_requested());
        let saved = store.set(NotificationPreference { desktop_notifications: false, message_preview: true }).unwrap();
        assert_eq!(saved.to_json(), json!({"desktopNotifications": false, "messagePreview": true}));
        store.mark_permission_requested().unwrap();
        // Byte for byte what the TypeScript store writes (`{ version: 1, ...stored }`).
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "{\"version\":1,\"desktopNotifications\":false,\"messagePreview\":true,\"permissionRequested\":true}\n"
        );
        let (again, _) = NotificationPreferenceStore::load(path.clone());
        assert_eq!(again.get(), saved);
        assert!(again.permission_requested());

        // A file without messagePreview (older app) means previews on; a wrong version or a broken file keeps defaults.
        std::fs::write(&path, r#"{"version":1,"desktopNotifications":false}"#).unwrap();
        let (old, _) = NotificationPreferenceStore::load(path.clone());
        assert_eq!(old.get(), NotificationPreference { desktop_notifications: false, message_preview: true });
        for text in
            [r#"{"version":2,"desktopNotifications":false}"#, "{broken", r#"{"version":1,"desktopNotifications":"no"}"#]
        {
            std::fs::write(&path, text).unwrap();
            let (store, error) = NotificationPreferenceStore::load(path.clone());
            assert!(error.is_none(), "{text}");
            assert_eq!(store.get(), DEFAULT_NOTIFICATIONS, "{text}");
        }
    }

    #[test]
    fn notification_preference_input_is_checked() {
        let ok =
            NotificationPreference::parse(&json!({"desktopNotifications": true, "messagePreview": false})).unwrap();
        assert_eq!(ok, NotificationPreference { desktop_notifications: true, message_preview: false });
        for bad in [
            json!(null),
            json!({"desktopNotifications": true}),
            json!({"desktopNotifications": 1, "messagePreview": true}),
        ] {
            assert_eq!(NotificationPreference::parse(&bad).unwrap_err(), "Notification preference is required.");
        }
    }
}
