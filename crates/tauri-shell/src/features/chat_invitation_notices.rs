use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde_json::Value;
use tauri::{AppHandle, Manager};

use crate::prefs::NotificationPreference;

const FILE: &str = "codebot-chat-invitation-notices-v1.json";
const REMEMBERED: usize = 200;
const AT_ONCE: usize = 3;

mod text {
    pub const TITLE: &str = "{name}";
    pub const BODY: &str = "invites you to the chat {chat}";
    pub const HIDDEN_TITLE: &str = "CodeBot";
    pub const HIDDEN_BODY: &str = "You have an invitation to a chat";
    pub const SERVER_BODY: &str = "invites you to the whole server {chat}";
    pub const SERVER_HIDDEN_BODY: &str = "You have an invitation to a server";
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Shown {
    title: String,
    body: String,
}

fn notification(invitation: &Value, preference: NotificationPreference) -> Option<Shown> {
    if !preference.desktop_notifications {
        return None;
    }
    let name = invitation.pointer("/from/name").and_then(Value::as_str).filter(|name| !name.is_empty());
    let chat = invitation.get("chatName").and_then(Value::as_str).filter(|chat| !chat.is_empty());
    // An invitation to a whole server says so in the notice, with the name of the server.
    let server = invitation.get("kind").and_then(Value::as_str) == Some("server");
    let (body, hidden) = if server { (text::SERVER_BODY, text::SERVER_HIDDEN_BODY) } else { (text::BODY, text::HIDDEN_BODY) };
    Some(match (preference.message_preview, name, chat) {
        (true, Some(name), Some(chat)) => Shown { title: text::TITLE.replace("{name}", name), body: body.replace("{chat}", chat) },
        _ => Shown { title: text::HIDDEN_TITLE.into(), body: hidden.into() },
    })
}

fn read(path: &Path) -> Vec<String> {
    std::fs::read(path).ok().and_then(|bytes| serde_json::from_slice(&bytes).ok()).unwrap_or_default()
}

fn write(path: &Path, ids: &[String]) -> std::io::Result<()> {
    let temporary = path.with_extension("json.tmp");
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    std::io::Write::write_all(&mut options.open(&temporary)?, &serde_json::to_vec(ids)?)?;
    std::fs::rename(&temporary, path)
}

fn take_new(path: &Path, list: &[Value]) -> std::io::Result<Vec<Value>> {
    let mut known = read(path);
    let new: Vec<Value> = list.iter().filter(|invitation| invitation["inviteId"].as_str().is_some_and(|id| !known.iter().any(|old| old == id))).cloned().collect();
    if new.is_empty() {
        return Ok(new);
    }
    known.extend(new.iter().rev().filter_map(|invitation| invitation["inviteId"].as_str().map(str::to_owned)));
    known.drain(..known.len().saturating_sub(REMEMBERED));
    write(path, &known)?;
    Ok(new)
}

pub fn start(app: &AppHandle) {
    let Some(core) = app.try_state::<Arc<crate::core::Core>>() else { return };
    let Some(context) = core.context() else { return };
    let path = context.user_data.join(FILE);
    let turn = Arc::new(tokio::sync::Mutex::new(()));
    let handle = app.clone();
    codebot_core::channels::chat_invitations::inbox(context)
        .events()
        .subscribe(move |name, args| {
            if name != codebot_core::channels::chat_invitations::LIST_EVENT {
                return;
            }
            let Some(list) = args.get(0).and_then(Value::as_array).filter(|list| !list.is_empty()).cloned() else { return };
            let (handle, path, turn) = (handle.clone(), path.clone(), Arc::clone(&turn));
            tauri::async_runtime::spawn(async move {
                let _turn = turn.lock().await;
                announce(&handle, path, list).await;
            });
        })
        .keep();
}

async fn announce(app: &AppHandle, path: PathBuf, list: Vec<Value>) {
    let new = match tauri::async_runtime::spawn_blocking(move || take_new(&path, &list)).await {
        Ok(Ok(new)) => new,
        Ok(Err(error)) => {
            tracing::warn!(%error, "the shown chat invitations could not be saved");
            return;
        }
        Err(_) => return,
    };
    let active = app.get_webview_window(crate::shell::MAIN_LABEL).is_some_and(|window| window.is_focused().unwrap_or(false));
    if new.is_empty() || active {
        return;
    }
    let Some(routes) = app.try_state::<Arc<crate::routes::Routes>>() else { return };
    let preference = routes.notification_preference().await;
    let shown: Vec<Shown> = new.iter().take(AT_ONCE).filter_map(|invitation| notification(invitation, preference)).collect();
    if crate::shell::test_mode() {
        tracing::info!(count = shown.len(), "chat invitation notifications in the test mode");
        return;
    }
    for shown in shown {
        let handle = app.clone();
        tauri::async_runtime::spawn_blocking(move || {
            let request = codebot_os::notify::NotificationRequest { title: shown.title, body: shown.body, silent: false };
            let result = codebot_os::notify::show_with_click(&request, move || {
                if let Some(window) = handle.get_webview_window(crate::shell::MAIN_LABEL) {
                    super::lifecycle::show_main_window(&handle, &window);
                }
            });
            if let Err(error) = result {
                tracing::warn!(%error, "a chat invitation notification could not be shown");
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    const ON: NotificationPreference = NotificationPreference { desktop_notifications: true, message_preview: true };

    fn invitation(id: &str, name: Value) -> Value {
        json!({ "inviteId": id, "chatName": "Trip", "from": { "name": name } })
    }

    #[test]
    fn the_texts_are_the_catalog_texts() {
        let catalog = include_str!("../../../../packages/i18n/src/messages/en/chat-invitations.ts");
        for (key, value) in [
            ("chat-invitations.notice.title", text::TITLE),
            ("chat-invitations.notice.body", text::BODY),
            ("chat-invitations.notice.hiddenTitle", text::HIDDEN_TITLE),
            ("chat-invitations.notice.hiddenBody", text::HIDDEN_BODY),
            ("chat-invitations.notice.serverBody", text::SERVER_BODY),
            ("chat-invitations.notice.serverHiddenBody", text::SERVER_HIDDEN_BODY),
        ] {
            assert!(catalog.contains(&format!("\"{key}\": \"{value}\"")), "{key}");
        }
    }

    #[test]
    fn the_notification_follows_the_two_switches() {
        let shown = notification(&invitation("a", json!("Bob")), ON).unwrap();
        assert_eq!((shown.title.as_str(), shown.body.as_str()), ("Bob", "invites you to the chat Trip"));
        let hidden = notification(&invitation("a", json!("Bob")), NotificationPreference { message_preview: false, ..ON }).unwrap();
        assert!(!format!("{hidden:?}").contains("Bob") && !format!("{hidden:?}").contains("Trip"));
        assert_eq!(notification(&invitation("a", Value::Null), ON), Some(hidden));
        assert_eq!(notification(&invitation("a", json!("Bob")), NotificationPreference { desktop_notifications: false, ..ON }), None);
    }

    #[test]
    fn an_invitation_to_a_server_says_that_it_is_the_whole_server() {
        let mut card = invitation("a", json!("Bob"));
        card["kind"] = json!("server");
        let shown = notification(&card, ON).unwrap();
        assert_eq!((shown.title.as_str(), shown.body.as_str()), ("Bob", "invites you to the whole server Trip"));
        let hidden = notification(&card, NotificationPreference { message_preview: false, ..ON }).unwrap();
        assert_eq!(hidden.body, "You have an invitation to a server");
        assert!(!format!("{hidden:?}").contains("Bob") && !format!("{hidden:?}").contains("Trip"));
    }

    #[test]
    fn each_invitation_is_new_once_also_after_a_restart() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join(FILE);
        let (one, two) = (invitation("one", json!("Bob")), invitation("two", json!("Bob")));
        assert_eq!(take_new(&path, &[one.clone()]).unwrap(), [one.clone()]);
        assert_eq!(take_new(&path, &[two.clone(), one.clone()]).unwrap(), [two.clone()]);
        assert!(take_new(&path, &[two, one]).unwrap().is_empty());
        let stored = std::fs::read_to_string(&path).unwrap();
        assert_eq!(stored, r#"["one","two"]"#, "only the ids are kept");
        let many: Vec<Value> = (0..300).map(|index| invitation(&format!("n{index}"), Value::Null)).collect();
        take_new(&path, &many).unwrap();
        assert_eq!(read(&path).len(), REMEMBERED);
    }
}
