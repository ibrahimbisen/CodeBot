//! Native dialogs for the Tauri shell: the Electron `dialog.showOpenDialog`, `showSaveDialog` and `showMessageBox`
//! calls of the main process (`src/main/ipc/*-handlers.ts`, `folder-dialog.ts`, `main-window.ts` and others), with the
//! same option names and result shapes, on top of `tauri-plugin-dialog`.
//!
//! The channels are `shell:dialog.open`, `shell:dialog.save` and `shell:dialog.message` (see `native.rs`). Rust handlers
//! that replace a TypeScript handler call [`open`], [`save`] and [`message`] directly. Option parsing and result shaping are
//! plain functions (tested without a window); only the three `async fn`s talk to the OS.
//!
//! Differences from Electron: a message box has at most three buttons (the Tauri plugin has no more); `detail` is
//! appended to the message text; `checkboxLabel`, `icon`, `noLink` and `showHiddenFiles` are ignored; `openFile` together
//! with `openDirectory` picks a folder (the plugin cannot pick either).
use std::path::{Path, PathBuf};

use serde_json::{Value, json};
use tauri::{AppHandle, Manager};
use tauri_plugin_dialog::{
    DialogExt, MessageDialogButtons, MessageDialogKind, MessageDialogResult,
};
use tokio::sync::oneshot;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Filter {
    pub name: String,
    pub extensions: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct FileRequest {
    pub title: Option<String>,
    /// Folder the dialog starts in.
    pub directory: Option<PathBuf>,
    /// Suggested file name (save dialogs).
    pub file_name: Option<String>,
    pub filters: Vec<Filter>,
    pub folders: bool,
    pub multiple: bool,
    pub create_directories: bool,
}

fn text(options: &Value, key: &str) -> Option<String> {
    options
        .get(key)
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
}

fn properties(options: &Value) -> Vec<&str> {
    options
        .get("properties")
        .and_then(Value::as_array)
        .map(|list| list.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default()
}

/// Electron filters: `[{ name, extensions: ["png", "jpg"] }]`; an extension of `*` means every file (the plugin then needs no filter).
fn parse_filters(options: &Value) -> Vec<Filter> {
    options
        .get("filters")
        .and_then(Value::as_array)
        .map(|list| {
            list.iter()
                .filter_map(|filter| {
                    let extensions: Vec<String> = filter
                        .get("extensions")
                        .and_then(Value::as_array)?
                        .iter()
                        .filter_map(Value::as_str)
                        .map(|extension| extension.trim_start_matches('.').to_owned())
                        .filter(|extension| !extension.is_empty())
                        .collect();
                    if extensions.is_empty() || extensions.iter().any(|extension| extension == "*")
                    {
                        return None;
                    }
                    Some(Filter {
                        name: text(filter, "name").unwrap_or_default(),
                        extensions,
                    })
                })
                .collect()
        })
        .unwrap_or_default()
}

/// `defaultPath` names a folder or a file. For a file the dialog starts in its folder and, when saving, suggests its name.
/// `is_dir` tells what the path is now: `Some(true)` folder, `Some(false)` file, `None` does not exist (then a name with an
/// extension counts as a file to create).
fn split_default_path(
    options: &Value,
    as_file: bool,
    is_dir: impl Fn(&Path) -> Option<bool>,
) -> (Option<PathBuf>, Option<String>) {
    let Some(raw) = text(options, "defaultPath") else {
        return (None, None);
    };
    let path = PathBuf::from(raw);
    let looks_like_file = as_file
        && match is_dir(&path) {
            Some(folder) => !folder,
            None => path.extension().is_some(),
        };
    if looks_like_file {
        let name = path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned());
        (
            path.parent()
                .filter(|parent| !parent.as_os_str().is_empty())
                .map(Path::to_path_buf),
            name,
        )
    } else {
        (Some(path), None)
    }
}

fn disk_kind(path: &Path) -> Option<bool> {
    std::fs::metadata(path).ok().map(|meta| meta.is_dir())
}

pub fn parse_open(options: &Value) -> FileRequest {
    let props = properties(options);
    let (directory, _) = split_default_path(options, false, disk_kind);
    FileRequest {
        title: text(options, "title"),
        directory,
        file_name: None,
        filters: parse_filters(options),
        folders: props.contains(&"openDirectory"),
        multiple: props.contains(&"multiSelections"),
        create_directories: props.contains(&"createDirectory"),
    }
}

pub fn parse_save(options: &Value) -> FileRequest {
    let (directory, file_name) = split_default_path(options, true, disk_kind);
    FileRequest {
        title: text(options, "title"),
        directory,
        file_name,
        filters: parse_filters(options),
        folders: false,
        multiple: false,
        create_directories: true,
    }
}

/// `showOpenDialog` result: `{ canceled, filePaths }`.
pub fn open_result(paths: Vec<String>) -> Value {
    json!({ "canceled": paths.is_empty(), "filePaths": paths })
}

/// `showSaveDialog` result: `{ canceled, filePath }` (the key is missing, not null, when canceled; same as Electron).
pub fn save_result(path: Option<String>) -> Value {
    match path {
        Some(path) => json!({ "canceled": false, "filePath": path }),
        None => json!({ "canceled": true }),
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MessageRequest {
    pub kind: MessageDialogKind,
    pub title: Option<String>,
    pub text: String,
    pub buttons: Vec<String>,
    /// Button returned when the dialog is closed without a choice (Electron `cancelId`).
    pub cancel_index: usize,
}

pub fn parse_message(options: &Value) -> Result<MessageRequest, String> {
    let buttons: Vec<String> = options
        .get("buttons")
        .and_then(Value::as_array)
        .map(|list| {
            list.iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default();
    if buttons.len() > 3 {
        return Err("A message dialog has at most three buttons.".into());
    }
    let kind = match options.get("type").and_then(Value::as_str) {
        Some("error") => MessageDialogKind::Error,
        Some("warning") => MessageDialogKind::Warning,
        _ => MessageDialogKind::Info,
    };
    let message = text(options, "message").unwrap_or_default();
    let text = match text(options, "detail") {
        Some(detail) if message.is_empty() => detail,
        Some(detail) => format!("{message}\n\n{detail}"),
        None => message,
    };
    // Electron: `cancelId` if given, else the button labelled "Cancel" or "No", else the first.
    let cancel_index = options
        .get("cancelId")
        .and_then(Value::as_u64)
        .and_then(|index| usize::try_from(index).ok())
        .filter(|index| *index < buttons.len().max(1))
        .or_else(|| {
            buttons
                .iter()
                .position(|label| matches!(label.to_lowercase().as_str(), "cancel" | "no"))
        })
        .unwrap_or(0);
    Ok(MessageRequest {
        kind,
        title: self::text(options, "title"),
        text,
        buttons,
        cancel_index,
    })
}

fn plugin_buttons(buttons: &[String]) -> MessageDialogButtons {
    match buttons {
        [] => MessageDialogButtons::Ok,
        [only] => MessageDialogButtons::OkCustom(only.clone()),
        [first, second] => MessageDialogButtons::OkCancelCustom(first.clone(), second.clone()),
        [first, second, third, ..] => {
            MessageDialogButtons::YesNoCancelCustom(first.clone(), second.clone(), third.clone())
        }
    }
}

/// Index of the clicked button. A custom label gives its own index; Ok/Yes are the first button, No the second.
pub fn response_index(request: &MessageRequest, result: &MessageDialogResult) -> usize {
    let last = request.buttons.len().saturating_sub(1);
    match result {
        MessageDialogResult::Ok | MessageDialogResult::Yes => 0,
        MessageDialogResult::No => 1.min(last),
        MessageDialogResult::Cancel => request.cancel_index,
        MessageDialogResult::Custom(label) => request
            .buttons
            .iter()
            .position(|button| button == label)
            .unwrap_or(request.cancel_index),
    }
}

/// `showMessageBox` result.
pub fn message_result(response: usize) -> Value {
    json!({ "response": response, "checkboxChecked": false })
}

fn paths_of(files: Vec<tauri_plugin_dialog::FilePath>) -> Vec<String> {
    files
        .into_iter()
        .filter_map(|file| file.into_path().ok())
        .map(|path| path.to_string_lossy().into_owned())
        .collect()
}

fn builder(
    app: &AppHandle,
    request: &FileRequest,
) -> tauri_plugin_dialog::FileDialogBuilder<tauri::Wry> {
    let mut dialog = app.dialog().file();
    if let Some(title) = &request.title {
        dialog = dialog.set_title(title);
    }
    if let Some(directory) = &request.directory {
        dialog = dialog.set_directory(directory);
    }
    if let Some(name) = &request.file_name {
        dialog = dialog.set_file_name(name);
    }
    for filter in &request.filters {
        let extensions: Vec<&str> = filter.extensions.iter().map(String::as_str).collect();
        dialog = dialog.add_filter(&filter.name, &extensions);
    }
    dialog = dialog.set_can_create_directories(request.create_directories);
    if let Some(window) = front_window(app) {
        dialog = dialog.set_parent(&window);
    }
    dialog
}

struct Candidate {
    label: String,
    shown: bool,
    focused: bool,
}

fn parent_of(windows: &[Candidate]) -> Option<&str> {
    let mut shown = windows.iter().filter(|window| window.shown && crate::shell::is_app_window(&window.label));
    let main = shown.clone().find(|window| window.label == crate::shell::MAIN_LABEL);
    shown.find(|window| window.focused).or(main).map(|window| window.label.as_str())
}

fn is_shown(window: &tauri::WebviewWindow) -> bool {
    window.is_visible().unwrap_or(false) && !window.is_minimized().unwrap_or(false)
}

fn front_window(app: &AppHandle) -> Option<tauri::WebviewWindow> {
    let mut windows = app.webview_windows();
    let candidates: Vec<Candidate> = windows
        .iter()
        .map(|(label, window)| Candidate {
            label: label.clone(),
            shown: is_shown(window),
            focused: window.is_focused().unwrap_or(false),
        })
        .collect();
    windows.remove(parent_of(&candidates)?)
}

/// Open dialog. Returns the chosen paths; empty when canceled.
pub async fn open(app: &AppHandle, request: &FileRequest) -> Result<Vec<String>, String> {
    let dialog = builder(app, request);
    let (tx, rx) = oneshot::channel();
    match (request.folders, request.multiple) {
        (true, true) => {
            dialog.pick_folders(move |files| drop(tx.send(files.map(paths_of).unwrap_or_default())))
        }
        (true, false) => dialog.pick_folder(move |file| {
            drop(tx.send(file.map(|file| paths_of(vec![file])).unwrap_or_default()))
        }),
        (false, true) => {
            dialog.pick_files(move |files| drop(tx.send(files.map(paths_of).unwrap_or_default())))
        }
        (false, false) => dialog.pick_file(move |file| {
            drop(tx.send(file.map(|file| paths_of(vec![file])).unwrap_or_default()))
        }),
    }
    rx.await
        .map_err(|_| "The dialog closed without an answer.".to_owned())
}

/// Save dialog. Returns the chosen path, or `None` when canceled.
pub async fn save(app: &AppHandle, request: &FileRequest) -> Result<Option<String>, String> {
    let (tx, rx) = oneshot::channel();
    builder(app, request).save_file(move |file| {
        drop(tx.send(file.and_then(|file| paths_of(vec![file]).into_iter().next())))
    });
    rx.await
        .map_err(|_| "The dialog closed without an answer.".to_owned())
}

/// Message box. Returns the index of the clicked button.
pub async fn message(app: &AppHandle, request: &MessageRequest) -> Result<usize, String> {
    message_over(app, front_window(app), request).await
}

pub async fn message_in(app: &AppHandle, window: &str, request: &MessageRequest) -> Result<usize, String> {
    message_over(app, app.get_webview_window(window).filter(is_shown), request).await
}

async fn message_over(
    app: &AppHandle,
    parent: Option<tauri::WebviewWindow>,
    request: &MessageRequest,
) -> Result<usize, String> {
    let mut dialog = app
        .dialog()
        .message(request.text.clone())
        .kind(request.kind)
        .buttons(plugin_buttons(&request.buttons));
    if let Some(title) = &request.title {
        dialog = dialog.title(title);
    }
    if let Some(window) = parent {
        dialog = dialog.parent(&window);
    }
    let (tx, rx) = oneshot::channel();
    dialog.show_with_result(move |result| drop(tx.send(result)));
    let result = rx
        .await
        .map_err(|_| "The dialog closed without an answer.".to_owned())?;
    Ok(response_index(request, &result))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_dialog_belongs_to_the_window_in_front_and_never_to_a_hidden_one() {
        let window = |label: &str, shown: bool, focused: bool| Candidate { label: label.to_owned(), shown, focused };
        let main = crate::shell::MAIN_LABEL;
        let chat = format!("{}1", crate::shell::CHAT_PREFIX);
        assert_eq!(parent_of(&[window(main, true, false), window(&chat, true, true)]), Some(chat.as_str()));
        assert_eq!(parent_of(&[window(main, true, false), window(&chat, true, false)]), Some(main));
        assert_eq!(parent_of(&[window(main, false, false), window(&chat, true, true)]), Some(chat.as_str()));
        assert_eq!(parent_of(&[window(main, false, false), window(&chat, true, false)]), None);
        assert_eq!(parent_of(&[window(main, true, false), window("dock-1", true, true)]), Some(main));
    }

    /// The plugin's button type has no `PartialEq`; its `Debug` text is enough to compare.
    fn shown(buttons: MessageDialogButtons) -> String {
        format!("{buttons:?}")
    }

    #[test]
    fn open_options_follow_the_electron_names() {
        let request = parse_open(&json!({
            "title": "Choose a folder",
            "defaultPath": "/Applications",
            "properties": ["openDirectory", "multiSelections", "createDirectory"],
            "filters": [{ "name": "Apps", "extensions": [".app", "pkg"] }, { "name": "All", "extensions": ["*"] }, { "name": "None", "extensions": [] }]
        }));
        assert_eq!(request.title.as_deref(), Some("Choose a folder"));
        assert_eq!(request.directory, Some(PathBuf::from("/Applications")));
        assert!(request.folders && request.multiple && request.create_directories);
        assert_eq!(
            request.filters,
            vec![Filter {
                name: "Apps".into(),
                extensions: vec!["app".into(), "pkg".into()]
            }]
        );
        assert_eq!(parse_open(&json!({})), FileRequest::default());
        assert!(!parse_open(&json!({ "properties": ["openFile"] })).folders);
    }

    #[test]
    fn save_default_path_splits_into_folder_and_name() {
        let missing = |_: &Path| None;
        let options = json!({ "defaultPath": "/Users/a/exports/report.json" });
        assert_eq!(
            split_default_path(&options, true, missing),
            (
                Some(PathBuf::from("/Users/a/exports")),
                Some("report.json".into())
            )
        );
        // A name without a folder starts nowhere in particular.
        assert_eq!(
            split_default_path(&json!({ "defaultPath": "report.json" }), true, missing),
            (None, Some("report.json".into()))
        );
        // A path without an extension that does not exist is a folder.
        assert_eq!(
            split_default_path(&json!({ "defaultPath": "/Users/a/exports" }), true, missing),
            (Some(PathBuf::from("/Users/a/exports")), None)
        );
        // An existing folder stays a folder even when its name has a dot; an existing file is split.
        assert_eq!(
            split_default_path(&json!({ "defaultPath": "/x/y.d" }), true, |_| Some(true)),
            (Some(PathBuf::from("/x/y.d")), None)
        );
        assert_eq!(
            split_default_path(&json!({ "defaultPath": "/x/y" }), true, |_| Some(false)),
            (Some(PathBuf::from("/x")), Some("y".into()))
        );
        // Open dialogs never split.
        assert_eq!(
            split_default_path(&json!({ "defaultPath": "/x/y.txt" }), false, missing),
            (Some(PathBuf::from("/x/y.txt")), None)
        );
        assert_eq!(split_default_path(&json!({}), true, missing), (None, None));
        assert!(parse_save(&json!({ "defaultPath": "/tmp/a.txt" })).create_directories);
    }

    #[test]
    fn results_have_the_electron_shape() {
        assert_eq!(
            open_result(vec![]),
            json!({ "canceled": true, "filePaths": [] })
        );
        assert_eq!(
            open_result(vec!["/a".into()]),
            json!({ "canceled": false, "filePaths": ["/a"] })
        );
        assert_eq!(save_result(None), json!({ "canceled": true }));
        assert_eq!(
            save_result(Some("/a.txt".into())),
            json!({ "canceled": false, "filePath": "/a.txt" })
        );
        assert_eq!(
            message_result(2),
            json!({ "response": 2, "checkboxChecked": false })
        );
    }

    #[test]
    fn message_boxes_map_type_buttons_and_cancel() {
        let request = parse_message(&json!({ "type": "warning", "title": "T", "message": "Quit?", "detail": "Work is lost.", "buttons": ["Quit", "Cancel"], "defaultId": 0 })).unwrap();
        assert_eq!(
            (
                request.kind,
                request.title.as_deref(),
                request.text.as_str()
            ),
            (
                MessageDialogKind::Warning,
                Some("T"),
                "Quit?\n\nWork is lost."
            )
        );
        assert_eq!(
            request.cancel_index, 1,
            "the Cancel label is the default cancel button"
        );
        assert_eq!(
            shown(plugin_buttons(&request.buttons)),
            shown(MessageDialogButtons::OkCancelCustom(
                "Quit".into(),
                "Cancel".into()
            ))
        );
        assert_eq!(
            response_index(&request, &MessageDialogResult::Custom("Quit".into())),
            0
        );
        assert_eq!(
            response_index(&request, &MessageDialogResult::Custom("Cancel".into())),
            1
        );
        assert_eq!(response_index(&request, &MessageDialogResult::Cancel), 1);

        let explicit =
            parse_message(&json!({ "message": "m", "buttons": ["A", "B", "C"], "cancelId": 2 }))
                .unwrap();
        assert_eq!(explicit.cancel_index, 2);
        assert_eq!(
            shown(plugin_buttons(&explicit.buttons)),
            shown(MessageDialogButtons::YesNoCancelCustom(
                "A".into(),
                "B".into(),
                "C".into()
            ))
        );
        assert_eq!(response_index(&explicit, &MessageDialogResult::Cancel), 2);

        let plain = parse_message(&json!({ "message": "Done" })).unwrap();
        assert_eq!(
            (plain.kind, shown(plugin_buttons(&plain.buttons))),
            (MessageDialogKind::Info, shown(MessageDialogButtons::Ok))
        );
        assert_eq!(response_index(&plain, &MessageDialogResult::Ok), 0);
        assert_eq!(
            shown(plugin_buttons(&["Got it".to_owned()])),
            shown(MessageDialogButtons::OkCustom("Got it".into()))
        );
        assert!(parse_message(&json!({ "buttons": ["1", "2", "3", "4"] })).is_err());
        assert_eq!(
            parse_message(&json!({ "type": "error", "detail": "only detail" }))
                .unwrap()
                .text,
            "only detail"
        );
    }
}
