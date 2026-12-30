//! Channels that the shell answers itself, before `ipc_invoke` asks the core: the parts of Electron's main process that
//! are about the window system and the OS shell, not about app data.
//!
//! | Channel | What |
//! | --- | --- |
//! | `app:open-url` | Opens an http(s) link with the app's link opener (`openHttpLink` + `openLink`, `links.rs`). |
//! | `app:list-external-link-browsers`, `app:choose-external-link-app` | The browsers for the link preference (`links.rs`). |
//! | `update:*` | The updater (`update.rs`): status, check, download, install, preference. Event `update:event`. |
//! | `shell:dialog.open`, `.save`, `.message` | Native dialogs with Electron's option names (`dialogs.rs`). |
//!
//! Every name is a real channel of `packages/contracts/src/ipc-endpoints.ts` (a test reads that file) or a `shell:` name.
//! The channels of `IPC_ENDPOINTS` that are not here and not in the core stay unanswered ("channel not implemented"),
//! never guessed.
use std::sync::Arc;

use serde_json::{Value, json};
use tauri::{AppHandle, Manager};

use crate::dialogs;
use crate::update::{self, ShellBackend, Updates};

pub const APP_CHANNELS: &[&str] = &[
    "app:open-url",
    "app:list-external-link-browsers",
    "app:choose-external-link-app",
];

pub const UPDATE_CHANNELS: &[&str] = &[
    "update:get-status",
    "update:check",
    "update:download",
    "update:install",
    "update:get-preference",
    "update:set-preference",
    "update:restart-now",
    "update:cancel-scheduled-restart",
    "update:restart-when-idle",
    "update:cancel-idle-restart",
];

pub const DIALOG_CHANNELS: &[&str] = &[
    "shell:dialog.open",
    "shell:dialog.save",
    "shell:dialog.message",
];

/// `INPUT_LIMITS.browserUrl` in packages/contracts/src/input-limits.ts.
const MAX_URL_CHARS: usize = 8_192;

pub fn handles(channel: &str) -> bool {
    APP_CHANNELS
        .iter()
        .chain(UPDATE_CHANNELS)
        .chain(DIALOG_CHANNELS)
        .any(|name| *name == channel)
}

/// The URL argument of `app:open-url`: `stringPayload("URL", INPUT_LIMITS.browserUrl)` (`requireString` of
/// `src/main/ipc/validation.ts`): text that is not blank, at most 8,192 UTF-16 units.
pub fn url_payload(value: Option<&Value>) -> Result<&str, String> {
    let text = value.and_then(Value::as_str).filter(|text| !js_blank(text)).ok_or("URL is required.")?;
    if text.encode_utf16().count() > MAX_URL_CHARS {
        return Err("URL is too long.".into());
    }
    Ok(text)
}

/// `!value.trim()` of JavaScript: only white space and line ends. JavaScript's set is Rust's `White_Space` without
/// U+0085 and with U+FEFF.
fn js_blank(text: &str) -> bool {
    text.chars().all(|c| (c.is_whitespace() && c != '\u{85}') || c == '\u{feff}')
}

/// Port of `openHttpLink` (`src/main/message-link-relay.ts`): `new URL(url)` (a `TypeError` when it fails, which the
/// renderer reads as `TypeError: Invalid URL`), only http and https (`error.app.externalLinkProtocol`), and the link
/// is opened in its normalized form.
pub fn http_link(text: &str) -> Result<String, String> {
    let parsed = url::Url::parse(text).map_err(|_| "TypeError: Invalid URL".to_owned())?;
    match parsed.scheme() {
        "http" | "https" => Ok(parsed.to_string()),
        _ => Err("Only HTTP(S) links can open in the external browser.".into()),
    }
}

pub struct Native {
    updates: Updates<ShellBackend>,
}

impl Native {
    pub fn new(app: &AppHandle) -> Arc<Self> {
        // The Electron files in the data folder (`UPDATE_PREFERENCE_FILE`, `logs/update`), so the setting carries over.
        let options = update::shell_options(app, &crate::user_data_dir(app));
        let preference = update::read_preference(&options.preference_file);
        let host = Arc::new(update::ShellHost { app: app.clone() });
        let updates = Updates::new(update::shell_backend(app), host, preference, options);
        update::remove_old_installers_later(app);
        Arc::new(Self { updates })
    }

    /// The updater (`features::start` starts it with the feed, `features::update_feed` changes the feed).
    pub fn updates(&self) -> &Updates<ShellBackend> {
        &self.updates
    }
}

fn object_arg(args: &[Value]) -> Value {
    args.first()
        .filter(|value| value.is_object())
        .cloned()
        .unwrap_or_else(|| json!({}))
}

/// The app's link opener (`links.rs`), kept in the app state at the start.
fn links(app: &AppHandle) -> Result<Arc<crate::links::Links>, String> {
    app.try_state::<Arc<crate::links::Links>>()
        .map(|links| Arc::clone(&links))
        .ok_or_else(|| "The link opener is not ready.".to_owned())
}

/// Runs one native channel. Call only for names that [`handles`] accepts.
pub async fn call(
    app: &AppHandle,
    native: &Native,
    channel: &str,
    args: &[Value],
) -> Result<Value, String> {
    if UPDATE_CHANNELS.contains(&channel) {
        return native.updates.call(channel, args).await;
    }
    match channel {
        "app:open-url" => {
            let text = url_payload(args.first())?;
            let link = http_link(text)?;
            let links = links(app)?;
            tauri::async_runtime::spawn_blocking(move || links.open(&link))
                .await
                .map_err(|e| e.to_string())??;
            Ok(Value::Null)
        }
        "app:list-external-link-browsers" => {
            let links = links(app)?;
            tauri::async_runtime::spawn_blocking(move || links.list_browsers())
                .await
                .map_err(|e| e.to_string())
        }
        "app:choose-external-link-app" => links(app)?.choose_app().await,
        "shell:dialog.open" => Ok(dialogs::open_result(
            dialogs::open(app, &dialogs::parse_open(&object_arg(args))).await?,
        )),
        "shell:dialog.save" => Ok(dialogs::save_result(
            dialogs::save(app, &dialogs::parse_save(&object_arg(args))).await?,
        )),
        "shell:dialog.message" => {
            let request = dialogs::parse_message(&object_arg(args))?;
            Ok(dialogs::message_result(
                dialogs::message(app, &request).await?,
            ))
        }
        other => Err(format!("channel not handled by the shell: {other}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_http_links_open() {
        assert_eq!(
            http_link("https://example.com/a b?x=1#y").unwrap(),
            "https://example.com/a%20b?x=1#y"
        );
        assert_eq!(
            http_link("http://localhost:3000").unwrap(),
            "http://localhost:3000/"
        );
        for refused in [
            "file:///etc/passwd",
            "javascript:alert(1)",
            "mailto:a@b.c",
            "codebot://invite/x",
            "ftp://example.com/",
        ] {
            assert_eq!(
                http_link(refused).unwrap_err(),
                "Only HTTP(S) links can open in the external browser.",
                "{refused}"
            );
        }
        assert_eq!(http_link("not a url").unwrap_err(), "TypeError: Invalid URL");
    }

    #[test]
    fn the_url_argument_has_the_checks_and_texts_of_electron() {
        // `requireString("URL", 8192)`: text that is not blank; the length in UTF-16 units.
        for missing in [None, Some(json!(3)), Some(json!("")), Some(json!("  \n")), Some(json!("\u{feff}\u{3000}"))] {
            assert_eq!(url_payload(missing.as_ref()).unwrap_err(), "URL is required.", "{missing:?}");
        }
        // U+0085 is no JavaScript white space: the text goes on to `new URL`.
        assert_eq!(url_payload(Some(&json!("\u{85}"))), Ok("\u{85}"));
        let longest = format!("https://example.com/{}", "a".repeat(MAX_URL_CHARS - 20));
        assert_eq!(url_payload(Some(&json!(longest))), Ok(longest.as_str()));
        let too_long = format!("{longest}a");
        assert_eq!(url_payload(Some(&json!(too_long))).unwrap_err(), "URL is too long.");
        // An emoji is two UTF-16 units: 4,096 of them are the limit.
        let emoji = "😀".repeat(MAX_URL_CHARS / 2);
        assert!(url_payload(Some(&json!(emoji))).is_ok());
        assert_eq!(url_payload(Some(&json!(format!("{emoji}a")))).unwrap_err(), "URL is too long.");
        let read = |path: &str| {
            std::fs::read_to_string(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(path)).unwrap()
        };
        assert!(read("../../src/main/ipc/validation.ts").contains("throw new Error(`${field} is required.`);"));
        assert!(read("../../src/main/ipc/app-handlers.ts")
            .contains("openUrl: payloadHandler(stringPayload(\"URL\", INPUT_LIMITS.browserUrl)"));
        assert!(read("../../packages/contracts/src/input-limits.ts").contains("browserUrl: 8_192,")
            || read("../../packages/contracts/src/input-limits.ts").contains("browserUrl: 8192,"));
    }

    #[test]
    fn the_shell_claims_exactly_its_channels() {
        for name in APP_CHANNELS
            .iter()
            .chain(UPDATE_CHANNELS)
            .chain(DIALOG_CHANNELS)
        {
            assert!(handles(name), "{name}");
        }
        for other in [
            "explorer:list",
            "app:get-info",
            "update:unknown",
            "shell:take-pending-deep-links",
            "os:notify.show",
        ] {
            assert!(!handles(other), "{other}");
        }
    }

    #[test]
    fn app_and_update_names_are_real_channels_of_the_contracts() {
        let contracts = std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../packages/contracts/src/ipc-endpoints.ts"
        ))
        .expect("the contracts file is part of the repository");
        for name in APP_CHANNELS.iter().chain(UPDATE_CHANNELS) {
            assert!(
                contracts.contains(&format!("\"{name}\"")),
                "{name} is not an IPC channel"
            );
        }
    }

    #[test]
    fn the_object_argument_is_forgiving() {
        assert_eq!(object_arg(&[]), json!({}));
        assert_eq!(object_arg(&[json!("text")]), json!({}));
        assert_eq!(object_arg(&[json!({ "a": 1 })]), json!({ "a": 1 }));
    }
}
