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
//! - message box: one `[shell-effect]` line (`message-box`), the answer is the cancel button;
//! - the Downloads folder is `CODEBOT_SHELL_TEST_SAVE_DIR` (none without it), never the user's.
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

use async_trait::async_trait;
use codebot_app_services::{ServiceError, ShellEffects};
use serde_json::{Value, json};
use tauri::{AppHandle, Manager};
use tauri_plugin_opener::OpenerExt;

use crate::links::Links;
use crate::{dialogs, shell, test_input};

/// The answer of the open dialog in the test mode.
pub const TEST_OPEN_PATHS_ENV: &str = "CODEBOT_SHELL_TEST_OPEN_PATHS";

/// The clipboard of the test mode: the last text, never the user's clipboard.
#[derive(Default)]
pub struct TestClipboard(Mutex<Option<String>>);

impl TestClipboard {
    #[cfg(test)]
    pub fn text(&self) -> Option<String> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }
}

/// The answer of the open dialog in the test mode: the absolute paths of `value` (`std::env::split_paths`), canceled
/// when there is none.
pub fn test_open_answer(value: Option<std::ffi::OsString>) -> Value {
    let paths: Vec<String> = value
        .map(|value| std::env::split_paths(&value).filter(|path| path.is_absolute()).collect::<Vec<PathBuf>>())
        .unwrap_or_default()
        .into_iter()
        .map(|path| path.to_string_lossy().into_owned())
        .collect();
    dialogs::open_result(paths)
}

pub struct Effects {
    app: AppHandle,
    links: Arc<Links>,
    test_mode: bool,
    clipboard: TestClipboard,
}

impl Effects {
    pub fn new(app: &AppHandle, links: Arc<Links>) -> Arc<Self> {
        Arc::new(Self { app: app.clone(), links, test_mode: shell::test_mode(), clipboard: TestClipboard::default() })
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
        if self.test_mode {
            *self.clipboard.0.lock().unwrap_or_else(PoisonError::into_inner) = Some(text.to_owned());
            eprintln!("[shell-effect] {}", json!({ "effect": "clipboard" }));
            return Ok(());
        }
        let text = text.to_owned();
        blocking(move || crate::features::clipboard::write_text(&text).map_err(|error| error.to_string())).await
    }

    async fn show_open_dialog(&self, options: Value) -> Result<Value, ServiceError> {
        if self.test_mode {
            return Ok(test_open_answer(std::env::var_os(TEST_OPEN_PATHS_ENV)));
        }
        let request = dialogs::parse_open(&options);
        let paths = dialogs::open(&self.app, &request).await.map_err(failed)?;
        Ok(dialogs::open_result(paths))
    }

    async fn show_save_dialog(&self, options: Value) -> Result<Value, ServiceError> {
        let request = dialogs::parse_save(&options);
        if let Some(answer) = test_input::save_answer(request.file_name.as_deref()) {
            return Ok(dialogs::save_result(answer.map(|path| path.to_string_lossy().into_owned())));
        }
        let path = dialogs::save(&self.app, &request).await.map_err(failed)?;
        Ok(dialogs::save_result(path))
    }

    async fn show_message_box(&self, options: Value) -> Result<Value, ServiceError> {
        let request = dialogs::parse_message(&options).map_err(failed)?;
        if self.test_mode {
            eprintln!("[shell-effect] {}", json!({ "effect": "message-box" }));
            return Ok(dialogs::message_result(request.cancel_index));
        }
        Ok(dialogs::message_result(dialogs::message(&self.app, &request).await.map_err(failed)?))
    }

    async fn open_path(&self, path: &Path) -> Result<String, ServiceError> {
        if self.test_mode {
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
        if self.test_mode {
            eprintln!("[shell-effect] {}", json!({ "effect": "show-item-in-folder" }));
            return Ok(());
        }
        let app = self.app.clone();
        let path = path.to_path_buf();
        blocking(move || app.opener().reveal_item_in_dir(path).map_err(|error| error.to_string())).await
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
        if self.test_mode {
            return std::env::var_os(test_input::SAVE_DIR_ENV).filter(|dir| !dir.is_empty()).map(PathBuf::from);
        }
        self.app.path().download_dir().ok()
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
            test_open_answer(Some(joined)),
            json!({
                "canceled": false,
                "filePaths": [root.join("a.csv").to_string_lossy(), root.join("b c.csv").to_string_lossy()],
            })
        );
        assert_eq!(test_open_answer(None), json!({ "canceled": true, "filePaths": [] }));
        assert_eq!(test_open_answer(Some("relative".into())), json!({ "canceled": true, "filePaths": [] }));
    }

    #[test]
    fn the_test_clipboard_keeps_the_last_text() {
        let clipboard = TestClipboard::default();
        assert_eq!(clipboard.text(), None);
        *clipboard.0.lock().unwrap() = Some("a".to_owned());
        assert_eq!(clipboard.text().as_deref(), Some("a"));
    }
}
