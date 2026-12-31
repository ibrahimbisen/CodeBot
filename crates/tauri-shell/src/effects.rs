//! The shell's effects for the core's channel groups (`codebot_app_services::ShellEffects`): links, the clipboard, the
//! open and save dialogs, files (open, show in folder) and the Downloads folder, as Electron's main process gives them
//! to its services. [`install`] puts them into the core's shared services right after the core starts; the groups read
//! them at each call (`context.services.shell()`).
//!
//! In the shell's test mode (`CODEBOT_SHELL_TEST=1`) no browser, dialog or user clipboard is touched:
//! - links: one `[shell-effect]` line on stderr with the kind of link (never the address; `links.rs`);
//! - clipboard: the text is kept in the app ([`TestClipboard`]) and one `[shell-effect] {"effect":"clipboard"}` line
//!   is written;
//! - open dialog: the answer is `CODEBOT_SHELL_TEST_OPEN_PATHS` (absolute paths, split as the system's `PATH`), else
//!   canceled;
//! - save dialog: the answer of `test_input::save_answer` (`CODEBOT_SHELL_TEST_SAVE_DIR/<name>`), else canceled;
//! - open a file, show it in its folder: one `[shell-effect]` line (`open-path`, `show-item-in-folder`; never the
//!   path), nothing opens;
//! - message box: one `[shell-effect]` line (`message-box`), the answer is the button with the number of
//!   `CODEBOT_SHELL_TEST_MESSAGE_ANSWER`, else the cancel button;
//! - the Downloads and the Documents folder are `CODEBOT_SHELL_TEST_SAVE_DIR` (none without it), never the user's.
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

use async_trait::async_trait;
use codebot_app_services::{ServiceError, ShellEffects};
use serde_json::{Value, json};
use tauri::{AppHandle, Manager};
use tauri_plugin_opener::OpenerExt;

use crate::links::Links;
use crate::{dialogs, features, shell, test_input};

/// The answer of the open dialog in the test mode.
pub const TEST_OPEN_PATHS_ENV: &str = "CODEBOT_SHELL_TEST_OPEN_PATHS";
const TEST_MESSAGE_ANSWER_ENV: &str = "CODEBOT_SHELL_TEST_MESSAGE_ANSWER";

/// The clipboard of the test mode: the last text, never the user's clipboard.
#[derive(Default)]
pub struct TestClipboard(Mutex<Option<String>>);

impl TestClipboard {
    #[cfg(test)]
    pub fn text(&self) -> Option<String> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }
}

pub fn test_open_paths(value: Option<std::ffi::OsString>) -> Vec<String> {
    value
        .map(|value| std::env::split_paths(&value).filter(|path| path.is_absolute()).collect::<Vec<PathBuf>>())
        .unwrap_or_default()
        .into_iter()
        .map(|path| path.to_string_lossy().into_owned())
        .collect()
}

/// The answer of the open dialog in the test mode: the absolute paths of `value` (`std::env::split_paths`) that this
/// dialog can choose (`folders`: it chooses folders, else files), canceled when there is none.
pub fn test_open_answer(value: Option<std::ffi::OsString>, folders: bool) -> Value {
    let mut paths = test_open_paths(value);
    paths.retain(|path| if folders { !Path::new(path).is_file() } else { !Path::new(path).is_dir() });
    dialogs::open_result(paths)
}

/// `HTML_BROWSER_COPY_FOLDER`.
const HTML_BROWSER_COPY_FOLDER: &str = "html-previews";
/// `HTML_BROWSER_COPY_MAX_AGE_MS`: one day.
const HTML_BROWSER_COPY_MAX_AGE: std::time::Duration = std::time::Duration::from_secs(24 * 60 * 60);

/// `CHAT_HTML_PREVIEW_POLICY` of `@codebot/contracts/chat-preview`.
const CHAT_HTML_PREVIEW_POLICY: &str = "default-src 'none'; style-src 'unsafe-inline'; img-src data:; font-src data:; \
media-src data:; form-action 'none'; base-uri 'none'";

/// `chatHtmlPreviewDocument(html)`.
pub fn chat_html_preview_document(html: &str) -> String {
    [
        "<!doctype html>",
        "<html><head><meta charset=\"utf-8\">",
        &format!("<meta http-equiv=\"Content-Security-Policy\" content=\"{CHAT_HTML_PREVIEW_POLICY}\">"),
        "<meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">",
        "<base target=\"_blank\">",
        "<style>html{color-scheme:light;background:Canvas;color:CanvasText}body{margin:0;padding:12px;font-family:system-ui,sans-serif}</style>",
        "</head><body>",
        html,
        "</body></html>",
    ]
    .concat()
}

/// `HTML_BROWSER_COPY_NAME`: `html-preview-<uuid>.html`.
fn html_browser_copy_name(name: &str) -> bool {
    name.strip_prefix("html-preview-")
        .and_then(|rest| rest.strip_suffix(".html"))
        .is_some_and(|id| id.len() == 36 && id.chars().all(|c| c.is_ascii_digit() || ('a'..='f').contains(&c) || c == '-'))
}

/// `removeOld()` and the write of `open(html)`: the path of the new copy (mode 600 in a folder of mode 700).
fn write_html_browser_copy(folder: &Path, document: &str) -> Result<PathBuf, String> {
    use std::io::Write;
    #[cfg(unix)]
    use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
    if let Ok(entries) = std::fs::read_dir(folder) {
        let now = std::time::SystemTime::now();
        for entry in entries.filter_map(Result::ok) {
            let name = entry.file_name();
            if !name.to_str().is_some_and(html_browser_copy_name) {
                continue;
            }
            let old = entry
                .metadata()
                .and_then(|metadata| metadata.modified())
                .is_ok_and(|modified| now.duration_since(modified).is_ok_and(|age| age > HTML_BROWSER_COPY_MAX_AGE));
            if old && let Err(error) = std::fs::remove_file(entry.path()) {
                tracing::warn!(error = %error.kind(), "An old HTML browser copy was not removed.");
            }
        }
    }
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    builder.mode(0o700);
    builder.create(folder).map_err(|error| error.to_string())?;
    let file = folder.join(format!("html-preview-{}.html", uuid::Uuid::new_v4()));
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    options.mode(0o600);
    let mut out = options.open(&file).map_err(|error| error.to_string())?;
    out.write_all(document.as_bytes()).map_err(|error| error.to_string())?;
    Ok(file)
}

pub struct Effects {
    app: AppHandle,
    links: Arc<Links>,
    clipboard: TestClipboard,
}

impl Effects {
    pub fn new(app: &AppHandle, links: Arc<Links>) -> Arc<Self> {
        Arc::new(Self { app: app.clone(), links, clipboard: TestClipboard::default() })
    }
}

fn failed(error: impl std::fmt::Display) -> ServiceError {
    ServiceError::new(error.to_string())
}

/// Runs blocking shell work (it may start a program and wait for it) off the async threads.
async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> Result<T, String> + Send + 'static,
) -> Result<T, ServiceError> {
    tauri::async_runtime::spawn_blocking(work).await.map_err(failed)?.map_err(failed)
}

pub async fn choose_save_file(app: &AppHandle, options: &Value) -> Result<Option<String>, String> {
    let request = dialogs::parse_save(options);
    match test_input::save_answer(request.file_name.as_deref()) {
        Some(answer) => Ok(answer.map(|path| path.to_string_lossy().into_owned())),
        None => dialogs::save(app, &request).await,
    }
}

pub async fn show_message(
    app: &AppHandle,
    window: Option<&str>,
    request: &dialogs::MessageRequest,
) -> Result<usize, String> {
    if shell::test_mode() {
        eprintln!("[shell-effect] {}", json!({ "effect": "message-box" }));
        let answer = std::env::var(TEST_MESSAGE_ANSWER_ENV).ok().and_then(|text| text.parse().ok());
        return Ok(answer.filter(|answer| *answer < request.buttons.len()).unwrap_or(request.cancel_index));
    }
    match window {
        Some(window) => dialogs::message_in(app, window, request).await,
        None => dialogs::message(app, request).await,
    }
}

#[async_trait]
impl ShellEffects for Effects {
    async fn open_link(&self, url: &str) -> Result<(), ServiceError> {
        let links = Arc::clone(&self.links);
        let url = url.to_owned();
        blocking(move || links.open(&url)).await
    }

    async fn open_external(&self, url: &str) -> Result<(), ServiceError> {
        let links = Arc::clone(&self.links);
        let url = url.to_owned();
        blocking(move || links.open_external(&url)).await
    }

    async fn write_clipboard_text(&self, text: &str) -> Result<(), ServiceError> {
        if shell::test_mode() {
            *self.clipboard.0.lock().unwrap_or_else(PoisonError::into_inner) = Some(text.to_owned());
            eprintln!("[shell-effect] {}", json!({ "effect": "clipboard" }));
            return Ok(());
        }
        // On the main thread: GTK panics on another one, and then nothing is copied on Linux.
        let text = text.to_owned();
        let (done, result) = tokio::sync::oneshot::channel();
        self.app
            .run_on_main_thread(move || {
                let _ = done.send(features::clipboard::write_text(&text).map_err(|error| error.to_string()));
            })
            .map_err(failed)?;
        result.await.map_err(failed)?.map_err(failed)
    }

    async fn show_open_dialog(&self, options: Value) -> Result<Value, ServiceError> {
        if shell::test_mode() {
            let folders = dialogs::parse_open(&options).folders;
            return Ok(test_open_answer(std::env::var_os(TEST_OPEN_PATHS_ENV), folders));
        }
        let request = dialogs::parse_open(&options);
        let paths = dialogs::open(&self.app, &request).await.map_err(failed)?;
        Ok(dialogs::open_result(paths))
    }

    async fn show_save_dialog(&self, options: Value) -> Result<Value, ServiceError> {
        Ok(dialogs::save_result(choose_save_file(&self.app, &options).await.map_err(failed)?))
    }

    async fn show_message_box(&self, options: Value) -> Result<Value, ServiceError> {
        let request = dialogs::parse_message(&options).map_err(failed)?;
        let choice = show_message(&self.app, None, &request).await.map_err(failed)?;
        Ok(dialogs::message_result(choice))
    }

    async fn open_path(&self, path: &Path) -> Result<String, ServiceError> {
        if shell::test_mode() {
            eprintln!("[shell-effect] {}", json!({ "effect": "open-path" }));
            return Ok(String::new());
        }
        // Electron's `shell.openPath` answers the error text instead of failing.
        let app = self.app.clone();
        let path = path.to_string_lossy().into_owned();
        blocking(move || {
            Ok(match app.opener().open_path(path, None::<&str>) {
                Ok(()) => String::new(),
                Err(error) => error.to_string(),
            })
        })
        .await
    }

    async fn show_item_in_folder(&self, path: &Path) -> Result<(), ServiceError> {
        if shell::test_mode() {
            eprintln!("[shell-effect] {}", json!({ "effect": "show-item-in-folder" }));
            return Ok(());
        }
        let app = self.app.clone();
        let path = path.to_path_buf();
        blocking(move || app.opener().reveal_item_in_dir(path).map_err(|error| error.to_string())).await
    }

    /// `htmlBrowserCopies.open(html)`: removes the copies older than one day, writes the page into a new private file
    /// of `<userData>/html-previews` (with the preview's content policy) and opens it in the system's browser.
    async fn open_html_in_browser(&self, html: &str) -> Result<(), ServiceError> {
        let folder = crate::user_data_dir(&self.app).join(HTML_BROWSER_COPY_FOLDER);
        let document = chat_html_preview_document(html);
        let file = blocking(move || write_html_browser_copy(&folder, &document)).await?;
        let url = url::Url::from_file_path(&file).map_err(|()| failed("The page copy has no file address."))?;
        let links = Arc::clone(&self.links);
        blocking(move || links.open_external(url.as_str())).await
    }

    /// `updater.getStatus()` for the diagnostics file.
    async fn update_status(&self) -> Result<Value, ServiceError> {
        let native = self.app.try_state::<Arc<crate::native::Native>>().ok_or_else(ServiceError::not_ready)?;
        serde_json::to_value(native.updates().status()).map_err(failed)
    }

    /// `updater.getDiagnostics()`.
    async fn update_diagnostics(&self) -> Result<Value, ServiceError> {
        let native = self.app.try_state::<Arc<crate::native::Native>>().ok_or_else(ServiceError::not_ready)?;
        Ok(Value::Array(native.updates().diagnostics()))
    }

    /// `resources.diagnostics()`. The resource monitor is not ported: its sample fields are empty.
    async fn resource_diagnostics(&self) -> Result<Value, ServiceError> {
        Ok(json!({ "device": null, "sampleIntervalMs": 60_000, "lastSample": null, "lastStallProfile": null,
            "today": null, "previousDay": null }))
    }

    /// `browser.listTabs()` (the browser's own channel, as the main window asks it).
    async fn list_browser_tabs(&self) -> Result<Vec<Value>, ServiceError> {
        let answer = crate::browser::call(&self.app, shell::MAIN_LABEL, "browser:list-tabs", &[]).await.map_err(failed)?;
        Ok(answer.as_array().cloned().unwrap_or_default())
    }

    /// `browser.getControlState()`.
    async fn browser_control_state(&self) -> Result<Value, ServiceError> {
        crate::browser::call(&self.app, shell::MAIN_LABEL, "browser:get-control-state", &[]).await.map_err(failed)
    }

    fn screen_capture(&self) -> Option<Arc<dyn codebot_app_services::native_tools::ScreenCapture>> {
        crate::screen_capture::shared(&self.app)
    }

    fn page_preview(&self) -> Option<Arc<dyn codebot_app_services::native_tools::PagePreview>> {
        crate::page_preview::shared(&self.app)
    }

    fn downloads_folder(&self) -> Option<PathBuf> {
        // The test mode never writes into the user's Downloads: the save folder of the test run, else none.
        if shell::test_mode() {
            return std::env::var_os(test_input::SAVE_DIR_ENV).filter(|dir| !dir.is_empty()).map(PathBuf::from);
        }
        self.app.path().download_dir().ok()
    }

    fn documents_folder(&self) -> Option<PathBuf> {
        if shell::test_mode() {
            return self.downloads_folder();
        }
        self.app.path().document_dir().ok()
    }

    fn update_feed_file_url(&self, file_name: &str) -> Option<String> {
        let feed = features::update_feed::for_app(&crate::user_data_dir(&self.app), features::packaged()).current().url?;
        features::update_feed::file_url(&feed, file_name).map(String::from)
    }

    async fn installer_download_url(&self) -> Option<String> {
        features::start_recovery::download_url(&crate::user_data_dir(&self.app), None)
    }
}

/// Puts the shell's effects into the core's shared services (once, after the core starts).
pub fn install(core: &crate::core::Core, effects: Arc<Effects>) {
    core.app_services().install_shell(effects);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_test_open_answer_takes_absolute_paths_and_cancels_without_one() {
        let root = std::env::temp_dir();
        let joined =
            std::env::join_paths([root.join("a.csv"), PathBuf::from("relative.csv"), root.join("b c.csv")]).unwrap();
        assert_eq!(
            test_open_answer(Some(joined), false),
            json!({
                "canceled": false,
                "filePaths": [root.join("a.csv").to_string_lossy(), root.join("b c.csv").to_string_lossy()],
            })
        );
        assert_eq!(test_open_answer(None, false), json!({ "canceled": true, "filePaths": [] }));
        assert_eq!(test_open_answer(Some("relative".into()), false), json!({ "canceled": true, "filePaths": [] }));
        let folder = std::env::temp_dir();
        assert_eq!(test_open_answer(Some(folder.clone().into()), false)["canceled"], true, "a dialog for files");
        assert_eq!(test_open_answer(Some(folder.into()), true)["canceled"], false, "a dialog for folders");
    }

    #[test]
    fn the_test_clipboard_keeps_the_last_text() {
        let clipboard = TestClipboard::default();
        assert_eq!(clipboard.text(), None);
        *clipboard.0.lock().unwrap() = Some("a".to_owned());
        assert_eq!(clipboard.text().as_deref(), Some("a"));
    }
}
