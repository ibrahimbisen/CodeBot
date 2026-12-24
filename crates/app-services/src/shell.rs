//! The shell's effects that the core's channel groups need: what Electron's main process does with `shell`,
//! `clipboard` and `dialog` for a handler (`application-services.ts` passes them to the services as `openLink`,
//! `openExternal`, `clipboard.writeText`, `dialog.showOpenDialog(mainWindow, ...)`). The Tauri shell installs the real
//! effects right after the core starts (`crates/tauri-shell/src/effects.rs`, owner CORE3); until then, and in a core
//! without a shell, every call fails with `error.app.notReady` and changes nothing.
//!
//! In the shell's test mode (`CODEBOT_SHELL_TEST=1`) the shell's effects never open a browser, a dialog or the user's
//! clipboard: see `crates/tauri-shell/src/effects.rs`.
use std::path::{Path, PathBuf};

use async_trait::async_trait;
use serde_json::Value;

use crate::ServiceError;

/// The event of `AppServices::shell_events()` for the main window's focus, with `[focused]`: Electron's
/// `mainWindow.on("focus")` and `on("blur")`, and once at the start when the main window has the focus (the shell sends
/// a value only when it changes; `crates/tauri-shell/src/windows.rs`).
pub const MAIN_WINDOW_FOCUS: &str = "mainWindowFocus";

/// The event of `AppServices::shell_events()` for the focus of the app, with `[focused]`: whether the main window, a chat
/// window or a remote desktop window has it (`BrowserWindow.getFocusedWindow() !== null`).
pub const APP_FOCUS: &str = "appFocus";

/// The event of `AppServices::shell_events()` when a chat window opens or closes, with `[[{ serverId, agentId }]]`: the
/// open chat windows (`announceChatWindows`).
pub const CHAT_WINDOWS: &str = "chatWindows";

/// The shell's effects. Every method has the not-ready default.
#[async_trait]
pub trait ShellEffects: Send + Sync {
    /// `openLink(url)` (`ExternalLinkOpener.open` of `external-link-opener.ts`): an `http:` or `https:` page opens in
    /// the browser of the user's link preference (`app:set-external-link-preference`), else in the system's default
    /// handler; when the chosen browser does not start, the default one opens the page and the app windows get
    /// `app:external-link-fallback`. The link opener of most services (GitHub, 1Password, cloud sync, messaging, ...).
    async fn open_link(&self, url: &str) -> Result<(), ServiceError> {
        let _ = url;
        Err(ServiceError::not_ready())
    }

    /// `updateFeed.fileUrl(fileName)` (`UpdateFeedService` of `src/main/app-update/update-feed-service.ts`): the
    /// address of a file next to the app's update feed (the Settings URL, `CODEBOT_UPDATE_URL` or the build's URL), or
    /// `None` when there is no feed. The provider runtimes read their blocklist there. Not ready: no feed.
    fn update_feed_file_url(&self, file_name: &str) -> Option<String> {
        let _ = file_name;
        None
    }

    /// `shell.openExternal(url)`: the system's default handler, without the link preference (the company sign-in
    /// page, the HTML browser copies).
    async fn open_external(&self, url: &str) -> Result<(), ServiceError> {
        let _ = url;
        Err(ServiceError::not_ready())
    }

    /// `clipboard.writeText(text)`.
    async fn write_clipboard_text(&self, text: &str) -> Result<(), ServiceError> {
        let _ = text;
        Err(ServiceError::not_ready())
    }

    /// `dialog.showOpenDialog(mainWindow, options)` (the main window is the parent, as the Electron handlers pass
    /// it): `options` with Electron's names (`title`, `defaultPath`, `buttonLabel`, `filters`, `properties`); the
    /// answer is Electron's `{ canceled, filePaths }`. Texts are the caller's (from the i18n catalog).
    async fn show_open_dialog(&self, options: Value) -> Result<Value, ServiceError> {
        let _ = options;
        Err(ServiceError::not_ready())
    }

    /// `dialog.showSaveDialog(mainWindow, options)`: Electron's options (`title`, `defaultPath`, `buttonLabel`,
    /// `filters`, `properties`); the answer is Electron's `{ canceled, filePath }` (no `filePath` when canceled).
    async fn show_save_dialog(&self, options: Value) -> Result<Value, ServiceError> {
        let _ = options;
        Err(ServiceError::not_ready())
    }

    /// `dialog.showMessageBox(mainWindow, options)`: Electron's options (`type`, `title`, `message`, `detail`,
    /// `buttons`, `cancelId`); the answer is Electron's `{ response, checkboxChecked }`. The user answers it in a
    /// native dialog, so the renderer cannot answer for the user.
    async fn show_message_box(&self, options: Value) -> Result<Value, ServiceError> {
        let _ = options;
        Err(ServiceError::not_ready())
    }

    /// `shell.openPath(path): Promise<string>`: opens a file or folder with the system's default app (Linux:
    /// `xdg-open`). The answer is Electron's: `""` when it opened, else the system's error text.
    async fn open_path(&self, path: &Path) -> Result<String, ServiceError> {
        let _ = path;
        Err(ServiceError::not_ready())
    }

    /// `shell.showItemInFolder(path)`: shows the file selected in the system's file manager.
    async fn show_item_in_folder(&self, path: &Path) -> Result<(), ServiceError> {
        let _ = path;
        Err(ServiceError::not_ready())
    }

    /// `app.getPath("downloads")`: the user's Downloads folder. Not ready: `None`.
    fn downloads_folder(&self) -> Option<PathBuf> {
        None
    }

    // CORE3-B `app`, `maintenance` (`app-handlers.ts`, `maintenance-service.ts`).

    /// `app.getPath("documents")`: the folder the export dialogs open in. Not ready: `None` (the dialog gets the bare
    /// file name).
    fn documents_folder(&self) -> Option<PathBuf> {
        None
    }

    /// `downloadUrl()` of `src/main/download-url.ts`: the installer address of the update feed, `None` without a feed
    /// (`app:open-external` of `download`). Not ready: `None`.
    async fn installer_download_url(&self) -> Option<String> {
        None
    }

    /// `openHtmlInBrowser(html)`: `htmlBrowserCopies.open(html)`, a private copy of the page opened in the browser.
    async fn open_html_in_browser(&self, html: &str) -> Result<(), ServiceError> {
        let _ = html;
        Err(ServiceError::not_ready())
    }

    /// `updater.getStatus(): AppUpdateStatus` (the diagnostics export).
    async fn update_status(&self) -> Result<Value, ServiceError> {
        Err(ServiceError::not_ready())
    }

    /// `updater.getDiagnostics()` (the update history of the diagnostics export).
    async fn update_diagnostics(&self) -> Result<Value, ServiceError> {
        Err(ServiceError::not_ready())
    }

    /// `resources.diagnostics()` of `ResourceMonitor` (the diagnostics export).
    async fn resource_diagnostics(&self) -> Result<Value, ServiceError> {
        Err(ServiceError::not_ready())
    }

    /// `browser.listTabs()` (only the count goes in the diagnostics export).
    async fn list_browser_tabs(&self) -> Result<Vec<Value>, ServiceError> {
        Err(ServiceError::not_ready())
    }

    /// `browser.getControlState()`: `{ sessions, ... }` (only the session count goes in the diagnostics export).
    async fn browser_control_state(&self) -> Result<Value, ServiceError> {
        Err(ServiceError::not_ready())
    }

    /// The screen capture of the agents' `capture_screen` and `list_capture_sources` (`options.screenCapture`);
    /// `None` when this computer has none (the default).
    fn screen_capture(&self) -> Option<std::sync::Arc<dyn crate::native_tools::ScreenCapture>> {
        None
    }

    /// The page preview of the agents' `html_preview` (`options.visualPreview`); `None` when the shell cannot draw a
    /// page off the screen (the default).
    fn page_preview(&self) -> Option<std::sync::Arc<dyn crate::native_tools::PagePreview>> {
        None
    }
}

/// The effects of a core without a shell (and before the shell installs its own): not ready.
pub struct NoShell;

impl ShellEffects for NoShell {}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[tokio::test]
    async fn without_a_shell_every_effect_is_not_ready() {
        assert_eq!(NoShell.open_link("https://example.com").await, Err(ServiceError::not_ready()));
        assert_eq!(NoShell.open_external("https://example.com").await, Err(ServiceError::not_ready()));
        assert_eq!(NoShell.write_clipboard_text("x").await, Err(ServiceError::not_ready()));
        assert_eq!(NoShell.show_open_dialog(json!({})).await, Err(ServiceError::not_ready()));
        assert_eq!(NoShell.show_save_dialog(json!({})).await, Err(ServiceError::not_ready()));
        assert_eq!(NoShell.open_path(Path::new("/tmp/a.txt")).await, Err(ServiceError::not_ready()));
        assert_eq!(NoShell.show_item_in_folder(Path::new("/tmp/a.txt")).await, Err(ServiceError::not_ready()));
        assert_eq!(NoShell.downloads_folder(), None);
    }
}
