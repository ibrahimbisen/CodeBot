//! The key input and the context menu of the main and chat windows: port of `attachAppInput`
//! (`src/main/main-window.ts`) with `chatContextMenuItems` and the shortcut tests of `src/backend/browser-shortcuts.ts`
//! and `interfaceSizeShortcut` (`src/main/interface-size-service.ts`).
//!
//! Electron reads the key input before the page (`before-input-event`) and gets the context menu from Chromium
//! (`context-menu`). The Tauri shell puts [`script`] in the top frame of each app window (`app_input.js`): a key
//! listener that runs before the page's own listeners (capture phase, added before the page loads) and a context
//! menu listener that leaves the menu to the page when the page cancels the event, as Chromium does.
//!
//! - Developer tools: F12, ⌘⌥I / Ctrl+Shift+I (and the other ⌘/Ctrl with ⌥ or ⇧ but not both) open or close them.
//! - Interface size: ⌘= / ⌘+ / ⌘- / ⌘0 (Ctrl off macOS) step the size (`interfaceSize.step`).
//! - Select all: ⌘A / Ctrl+A selects the focused field, the focused editable element or nothing (never the page);
//!   a canvas gets the key again (the terminal).
//! - Context menu: Copy Link, Copy Image, the spelling guesses of a misspelled word, the edit items, as Electron.
//!   macOS: a native menu whose edit items go to the web view (`undo:`, `cut:`, `pasteAsPlainText:`, ...), so AppKit
//!   enables them from the editor state; the spelling guesses come from `NSSpellChecker` (up to 5, as Chromium).
//!   Windows: the edit items send their keys (Ctrl+Z, Ctrl+Y, Ctrl+X, Ctrl+C, Ctrl+V, Delete, Ctrl+A), as muda does.
//!   Linux: the edit items run the WebKitGTK editing commands.
//! - With ⇧ held, the web view's own menu opens (its Inspect Element item inspects the point; Electron calls
//!   `inspectElement(x, y)`).
//!
//! Gaps: ⌘W / Ctrl+W closes the browser tab in Electron (`isCloseBrowserTabShortcut`); the Tauri shell has no
//! browser service yet. Off macOS the context menu has no spelling guesses (Electron: Hunspell or the Windows spell
//! checker).
use std::sync::Mutex;

use serde::Deserialize;
use serde_json::Value;
use tauri::{AppHandle, Manager, Webview};

use super::app_menu::{self, SizeStep};
use super::keys::PageFocus;
use super::{clipboard, text};

/// The channel of the script (shell only: it is not in the contract, and only app windows may call it).
pub const CHANNEL: &str = "shell:app-input";
const SCRIPT: &str = include_str!("app_input.js");
const WRITE_WAIT: std::time::Duration = std::time::Duration::from_secs(3);
/// The menu item ids of the context menu off macOS (`context-item-<index>`).
const ITEM_PREFIX: &str = "context-item-";
/// `kMaxSuggestions` of Chromium's spell checker.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
const MAX_SUGGESTIONS: usize = 5;

/// The script of the app windows (top frame only).
pub fn script() -> String {
    let flag = |on| if on { "true" } else { "false" };
    SCRIPT
        .replace("__CODEBOT_MAC__", flag(cfg!(target_os = "macos")))
        .replace("__CODEBOT_REPORTS_INPUT__", flag(cfg!(target_os = "linux")))
}

/// `params.editFlags`.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", default)]
pub struct EditFlags {
    pub can_undo: bool,
    pub can_redo: bool,
    pub can_cut: bool,
    pub can_copy: bool,
    pub can_paste: bool,
    pub can_delete: bool,
    pub can_select_all: bool,
}

/// The `context-menu` params the menu reads.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", default)]
pub struct Params {
    pub selection_text: String,
    pub is_editable: bool,
    /// The click was in a terminal, which has its own selection and menu.
    pub terminal: bool,
    /// The element checks its spelling (`spellcheck`); Chromium has no misspelled word otherwise.
    pub spellcheck: bool,
    #[serde(rename = "linkURL")]
    pub link_url: String,
    pub page_items: Vec<String>,
    #[serde(rename = "imageURL")]
    pub image_url: String,
    pub media_type: String,
    pub has_image_contents: bool,
    pub edit_flags: EditFlags,
}

/// `ChatEditAction`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EditAction {
    Undo,
    Redo,
    Cut,
    Copy,
    Paste,
    PasteAndMatchStyle,
    Delete,
    SelectAll,
}

impl EditAction {
    /// `t(CHAT_EDIT_ACTIONS[action].label)`.
    pub fn label(self) -> &'static str {
        match self {
            Self::Undo => text::UNDO,
            Self::Redo => text::REDO,
            Self::Cut => text::CUT,
            Self::Copy => text::COPY,
            Self::Paste => text::PASTE,
            Self::PasteAndMatchStyle => text::PASTE_AND_MATCH_STYLE,
            Self::Delete => text::DELETE,
            Self::SelectAll => text::SELECT_ALL,
        }
    }

    /// `CHAT_EDIT_ACTIONS[action].accelerator` (shown only: `registerAccelerator: false`). macOS shows the same keys
    /// through `mac::edit_item`.
    #[cfg_attr(target_os = "macos", allow(dead_code))]
    pub fn accelerator(self, windows: bool) -> Option<&'static str> {
        match self {
            Self::Undo => Some("CommandOrControl+Z"),
            Self::Redo if windows => Some("Control+Y"),
            Self::Redo => Some("Shift+CommandOrControl+Z"),
            Self::Cut => Some("CommandOrControl+X"),
            Self::Copy => Some("CommandOrControl+C"),
            Self::Paste => Some("CommandOrControl+V"),
            Self::PasteAndMatchStyle => Some("Command+Option+Shift+V"),
            Self::Delete => None,
            Self::SelectAll => Some("CommandOrControl+A"),
        }
    }
}

/// `ChatContextMenuItem`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Item {
    CopyLink,
    CopyImage,
    CopyImageAddress,
    Separator,
    Spelling(String),
    Edit(EditAction, bool),
    /// Select All and Clear of a terminal: the page does them (the keys would go to the program).
    Terminal(TerminalCommand),
    PageSelectAll,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TerminalCommand {
    SelectAll,
    Clear,
}

impl TerminalCommand {
    pub fn label(self) -> &'static str {
        match self {
            Self::SelectAll => text::SELECT_ALL,
            Self::Clear => text::CLEAR,
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::SelectAll => "selectAll",
            Self::Clear => "clear",
        }
    }
}

/// `chatContextMenuItems`; `suggestions` are the `dictionarySuggestions` of a misspelled word (empty otherwise).
pub fn context_menu_items(params: &Params, suggestions: &[String], paste_and_match_style: bool) -> Vec<Item> {
    if params.terminal {
        return vec![
            Item::Edit(EditAction::Copy, params.edit_flags.can_copy),
            Item::Edit(EditAction::Paste, true),
            Item::Terminal(TerminalCommand::SelectAll),
            Item::Separator,
            Item::Terminal(TerminalCommand::Clear),
        ];
    }
    let mut items = Vec::new();
    let separate = |items: &mut Vec<Item>| {
        if !items.is_empty() {
            items.push(Item::Separator);
        }
    };
    if !params.page_items.is_empty() {
        let has = |name: &str| params.page_items.iter().any(|item| item == name);
        let shown = |all: Vec<(&str, Item)>| all.into_iter().filter(|(name, _)| has(name)).map(|(_, item)| item).collect::<Vec<_>>();
        items.extend(shown(vec![("copy-link", Item::CopyLink), ("copy-image-address", Item::CopyImageAddress)]));
        let edit = shown(vec![
            ("cut", Item::Edit(EditAction::Cut, true)),
            ("copy", Item::Edit(EditAction::Copy, true)),
            ("paste", Item::Edit(EditAction::Paste, true)),
            ("select-all", Item::PageSelectAll),
        ]);
        if !edit.is_empty() {
            separate(&mut items);
            items.extend(edit);
        }
        return items;
    }
    if !params.link_url.is_empty() {
        items.push(Item::CopyLink);
    }
    if params.media_type == "image" && params.has_image_contents {
        items.push(Item::CopyImage);
    }
    let flags = &params.edit_flags;
    if params.is_editable {
        if !suggestions.is_empty() {
            separate(&mut items);
            items.extend(suggestions.iter().cloned().map(Item::Spelling));
        }
        separate(&mut items);
        items.push(Item::Edit(EditAction::Undo, flags.can_undo));
        items.push(Item::Edit(EditAction::Redo, flags.can_redo));
        separate(&mut items);
        items.push(Item::Edit(EditAction::Cut, flags.can_cut));
        items.push(Item::Edit(EditAction::Copy, flags.can_copy));
        items.push(Item::Edit(EditAction::Paste, flags.can_paste));
        if paste_and_match_style {
            items.push(Item::Edit(EditAction::PasteAndMatchStyle, flags.can_paste));
        }
        items.push(Item::Edit(EditAction::Delete, flags.can_delete));
        separate(&mut items);
        items.push(Item::Edit(EditAction::SelectAll, flags.can_select_all));
        return items;
    }
    if params.selection_text.trim().is_empty() {
        return items;
    }
    separate(&mut items);
    items.push(Item::Edit(EditAction::Copy, true));
    items.push(Item::Edit(EditAction::SelectAll, true));
    items
}

/// The open context menu: its window, link and items.
struct Open {
    window: String,
    link: String,
    image: String,
    items: Vec<Item>,
}

static OPEN: Mutex<Option<Open>> = Mutex::new(None);

/// A call of the script.
pub fn handle(app: &AppHandle, label: &str, value: &Value) -> Result<Value, String> {
    let kind = value.get("kind").and_then(Value::as_str).unwrap_or_default();
    match kind {
        "devtools" => {
            let page = app.get_webview(label).ok_or("no window")?;
            if page.is_devtools_open() {
                page.close_devtools();
            } else {
                page.open_devtools();
            }
        }
        "interface-size" => {
            let step = match value.get("step").and_then(Value::as_str) {
                Some("larger") => SizeStep::Larger,
                Some("smaller") => SizeStep::Smaller,
                Some("default") => SizeStep::Default,
                _ => return Err("unknown interface size step".into()),
            };
            super::interface_size_step(app, step);
        }
        "context-menu" => {
            let params: Params = serde_json::from_value(value.get("params").cloned().unwrap_or_default()).map_err(|error| error.to_string())?;
            let handle = app.clone();
            let label = label.to_owned();
            app.run_on_main_thread(move || show(&handle, &label, &params)).map_err(|error| error.to_string())?;
        }
        "focus" => {
            let focus = match value.get("focus").and_then(Value::as_str) {
                Some("remote") => PageFocus::Remote,
                Some("frame") => PageFocus::Frame,
                _ => PageFocus::Page,
            };
            super::keys::set_page_focus(label, focus);
        }
        "menu" => {
            let id = match value.get("id").and_then(Value::as_str) {
                Some(app_menu::CLOSE_ID) => app_menu::CLOSE_ID,
                Some(app_menu::CLOSE_TAB_ID) => app_menu::CLOSE_TAB_ID,
                Some(app_menu::RELOAD_ID) => app_menu::RELOAD_ID,
                _ => return Err("unknown menu item".into()),
            };
            let handle = app.clone();
            let label = label.to_owned();
            app.run_on_main_thread(move || {
                app_menu::handle(&handle, id, Some(&label));
            })
            .map_err(|error| error.to_string())?;
        }
        "write-text" => {
            let text = value.get("text").and_then(Value::as_str).ok_or("no text")?.to_owned();
            let (sender, written) = std::sync::mpsc::channel();
            app.run_on_main_thread(move || {
                let _ = sender.send(clipboard::write_text(&text));
            })
            .map_err(|error| error.to_string())?;
            let result = written.recv_timeout(WRITE_WAIT).map_err(|error| error.to_string())?;
            return result.map(|()| Value::Bool(true)).map_err(|error| error.to_string());
        }
        "clipboard-files" => {
            let (sender, read) = std::sync::mpsc::channel();
            app.run_on_main_thread(move || {
                let _ = sender.send(clipboard::file_paths());
            })
            .map_err(|error| error.to_string())?;
            let paths = read.recv_timeout(WRITE_WAIT).map_err(|error| error.to_string())?;
            return Ok(Value::from(paths));
        }
        "input" => codebot_os::idle::note_window_input(),
        "terminal-paste" => {
            let window = app.get_webview(label).ok_or("no window")?;
            app.run_on_main_thread(move || edit(&window, EditAction::Paste)).map_err(|error| error.to_string())?;
        }
        "context-image" => {
            let Some(png) = value.get("data").and_then(Value::as_str).and_then(clipboard::png_of_data_url) else {
                tracing::warn!("Copy Image: the page could not give the image (an image of another site)");
                copy_failed(app, label);
                return Ok(Value::Null);
            };
            let handle = app.clone();
            let label = label.to_owned();
            app.run_on_main_thread(move || {
                if let Err(error) = clipboard::write_png(&png) {
                    tracing::warn!(%error, "Copy Image failed");
                    copy_failed(&handle, &label);
                }
            })
            .map_err(|error| error.to_string())?;
        }
        _ => return Err(format!("unknown app input: {kind}")),
    }
    Ok(Value::Null)
}

fn copy_failed(app: &AppHandle, label: &str) {
    if let Some(page) = app.get_webview(label) {
        let _ = page.eval("window.dispatchEvent(new CustomEvent('codebot-copy-failed'))");
    }
}

/// `Menu.buildFromTemplate(items).popup({ window })` (main thread).
fn show(app: &AppHandle, label: &str, params: &Params) {
    let Some(window) = app.get_webview(label) else { return };
    let suggestions = spelling_suggestions(params);
    let items = context_menu_items(params, &suggestions, cfg!(target_os = "macos"));
    if items.is_empty() {
        return;
    }
    *OPEN.lock().unwrap_or_else(|e| e.into_inner()) = Some(Open { window: label.to_owned(), link: params.link_url.clone(), image: params.image_url.clone(), items: items.clone() });
    if crate::shell::test_mode() {
        tracing::info!(?items, "context menu");
        return;
    }
    if let Err(error) = popup(&window, &items) {
        tracing::warn!(%error, "the context menu could not be shown");
    }
}

/// The click of item `index` of the open menu (Copy Link, Copy Image, a spelling guess; off macOS also the edit items).
fn run_item(app: &AppHandle, index: usize) {
    let (label, link, image, item) = {
        let open = OPEN.lock().unwrap_or_else(|e| e.into_inner());
        let Some(open) = open.as_ref() else { return };
        let Some(item) = open.items.get(index) else { return };
        (open.window.clone(), open.link.clone(), open.image.clone(), item.clone())
    };
    let Some(window) = app.get_webview(&label) else { return };
    match item {
        Item::CopyLink | Item::CopyImageAddress => {
            let address = if item == Item::CopyLink { link } else { image };
            if let Err(error) = clipboard::write_text(&address) {
                tracing::warn!(%error, "an address was not copied");
                copy_failed(app, &label);
            }
        }
        Item::CopyImage => {
            let _ = window.eval("window.__codebotCopyContextImage && window.__codebotCopyContextImage()");
        }
        Item::Spelling(word) => {
            let word = serde_json::to_string(&word).unwrap_or_default();
            let _ = window.eval(format!("window.__codebotReplaceMisspelling && window.__codebotReplaceMisspelling({word})"));
        }
        Item::Edit(action, _) => edit(&window, action),
        Item::Terminal(command) => {
            let name = command.name();
            let _ = window.eval(format!("window.__codebotTerminalCommand && window.__codebotTerminalCommand('{name}')"));
        }
        Item::PageSelectAll => {
            let _ = window.eval("window.__codebotPageSelectAll && window.__codebotPageSelectAll()");
        }
        Item::Separator => {}
    }
}

/// The app's menu events (off macOS the context menu is a muda menu).
pub fn on_menu_event(app: &AppHandle, id: &str) {
    if let Some(index) = id.strip_prefix(ITEM_PREFIX).and_then(|index| index.parse().ok()) {
        run_item(app, index);
    }
}

#[cfg(target_os = "macos")]
fn spelling_suggestions(params: &Params) -> Vec<String> {
    if params.is_editable && params.spellcheck { mac::guesses(&params.selection_text) } else { Vec::new() }
}

#[cfg(not(target_os = "macos"))]
fn spelling_suggestions(_params: &Params) -> Vec<String> {
    Vec::new()
}

#[cfg(target_os = "macos")]
fn popup(window: &Webview, items: &[Item]) -> tauri::Result<()> {
    let items = items.to_vec();
    let app = window.app_handle().clone();
    window.with_webview(move |webview| mac::popup(&app, webview.inner(), &items))
}

#[cfg(not(target_os = "macos"))]
fn popup(window: &Webview, items: &[Item]) -> tauri::Result<()> {
    use tauri::menu::{IsMenuItem, Menu, MenuItem, PredefinedMenuItem};
    let app = window.app_handle();
    let windows = cfg!(windows);
    let mut entries: Vec<Box<dyn IsMenuItem<tauri::Wry>>> = Vec::new();
    for (index, item) in items.iter().enumerate() {
        let id = format!("{ITEM_PREFIX}{index}");
        let entry: Box<dyn IsMenuItem<tauri::Wry>> = match item {
            Item::Separator => Box::new(PredefinedMenuItem::separator(app)?),
            Item::CopyLink => Box::new(MenuItem::with_id(app, id, text::COPY_LINK, true, None::<&str>)?),
            Item::CopyImage => Box::new(MenuItem::with_id(app, id, text::COPY_IMAGE, true, None::<&str>)?),
            Item::CopyImageAddress => Box::new(MenuItem::with_id(app, id, text::COPY_IMAGE_ADDRESS, true, None::<&str>)?),
            Item::PageSelectAll => Box::new(MenuItem::with_id(app, id, text::SELECT_ALL, true, None::<&str>)?),
            Item::Spelling(word) => Box::new(MenuItem::with_id(app, id, word, true, None::<&str>)?),
            Item::Edit(action, enabled) => Box::new(MenuItem::with_id(app, id, action.label(), *enabled, action.accelerator(windows))?),
            Item::Terminal(command) => Box::new(MenuItem::with_id(app, id, command.label(), true, None::<&str>)?),
        };
        entries.push(entry);
    }
    let refs: Vec<&dyn IsMenuItem<tauri::Wry>> = entries.iter().map(|entry| entry.as_ref()).collect();
    let menu = Menu::with_items(app, &refs)?;
    window.window().popup_menu(&menu)
}

/// macOS: the edit items go straight to the web view (see `mac::popup`).
#[cfg(target_os = "macos")]
fn edit(_window: &Webview, _action: EditAction) {}

/// Windows: the keys of the action (muda's `EditCommand`), to the web view that has the focus again.
#[cfg(windows)]
#[allow(unsafe_code)]
fn edit(_window: &Webview, action: EditAction) {
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        INPUT, INPUT_0, INPUT_KEYBOARD, KEYBD_EVENT_FLAGS, KEYBDINPUT, KEYEVENTF_KEYUP, SendInput, VIRTUAL_KEY, VK_A, VK_C, VK_CONTROL,
        VK_DELETE, VK_V, VK_X, VK_Y, VK_Z,
    };
    let (control, key) = match action {
        EditAction::Undo => (true, VK_Z),
        EditAction::Redo => (true, VK_Y),
        EditAction::Cut => (true, VK_X),
        EditAction::Copy => (true, VK_C),
        EditAction::Paste | EditAction::PasteAndMatchStyle => (true, VK_V),
        EditAction::Delete => (false, VK_DELETE),
        EditAction::SelectAll => (true, VK_A),
    };
    let input = |key: VIRTUAL_KEY, flags: KEYBD_EVENT_FLAGS| INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 { ki: KEYBDINPUT { wVk: key, wScan: 0, dwFlags: flags, time: 0, dwExtraInfo: 0 } },
    };
    let mut inputs = Vec::new();
    if control {
        inputs.push(input(VK_CONTROL, KEYBD_EVENT_FLAGS(0)));
    }
    inputs.push(input(key, KEYBD_EVENT_FLAGS(0)));
    inputs.push(input(key, KEYEVENTF_KEYUP));
    if control {
        inputs.push(input(VK_CONTROL, KEYEVENTF_KEYUP));
    }
    unsafe {
        SendInput(&inputs, std::mem::size_of::<INPUT>() as i32);
    }
}

/// Linux: the WebKitGTK editing command of the action.
#[cfg(target_os = "linux")]
fn edit(window: &Webview, action: EditAction) {
    use webkit2gtk::WebViewExt;
    let command = match action {
        EditAction::Undo => "Undo",
        EditAction::Redo => "Redo",
        EditAction::Cut => "Cut",
        EditAction::Copy => "Copy",
        EditAction::Paste => "Paste",
        EditAction::PasteAndMatchStyle => "PasteAsPlainText",
        EditAction::Delete => "Delete",
        EditAction::SelectAll => "SelectAll",
    };
    let _ = window.with_webview(move |webview| webview.inner().execute_editing_command(command));
}

#[cfg(not(any(target_os = "macos", windows, target_os = "linux")))]
fn edit(_window: &Webview, _action: EditAction) {}

#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
mod mac {
    use std::cell::RefCell;
    use std::ffi::c_void;

    use objc2::rc::Retained;
    use objc2::runtime::{AnyObject, NSObject, Sel};
    use objc2::{MainThreadMarker, MainThreadOnly, define_class, msg_send, sel};
    use objc2_app_kit::{NSEvent, NSEventModifierFlags, NSMenu, NSMenuItem, NSSpellChecker};
    use objc2_foundation::{NSNotFound, NSString};
    use tauri::AppHandle;

    use super::{EditAction, Item, MAX_SUGGESTIONS};
    use crate::features::text;

    define_class!(
        /// The target of the context menu's own items (Copy Link, Copy Image, spelling guesses): the item's tag is
        /// its index in the open menu.
        #[unsafe(super(NSObject))]
        #[thread_kind = MainThreadOnly]
        #[name = "CodebotContextMenuTarget"]
        struct Target;

        impl Target {
            #[unsafe(method(codebotContextItem:))]
            fn item(&self, sender: &NSMenuItem) {
                let index = usize::try_from(sender.tag()).ok();
                APP.with(|app| {
                    if let (Some(app), Some(index)) = (app.borrow().as_ref(), index) {
                        super::run_item(app, index);
                    }
                });
            }
        }
    );

    thread_local! {
        static APP: RefCell<Option<AppHandle>> = const { RefCell::new(None) };
        /// The target of the last menu (menu items hold their target weakly).
        static TARGET: RefCell<Option<Retained<Target>>> = const { RefCell::new(None) };
    }

    /// The selector and the shown key (key, modifiers) of an edit action; the selectors are those of the Edit menu.
    fn edit_item(action: EditAction) -> (Sel, &'static str, NSEventModifierFlags) {
        let command = NSEventModifierFlags::Command;
        match action {
            EditAction::Undo => (sel!(undo:), "z", command),
            EditAction::Redo => (sel!(redo:), "z", command | NSEventModifierFlags::Shift),
            EditAction::Cut => (sel!(cut:), "x", command),
            EditAction::Copy => (sel!(copy:), "c", command),
            EditAction::Paste => (sel!(paste:), "v", command),
            EditAction::PasteAndMatchStyle => {
                (sel!(pasteAsPlainText:), "v", command | NSEventModifierFlags::Option | NSEventModifierFlags::Shift)
            }
            EditAction::Delete => (sel!(delete:), "", NSEventModifierFlags::empty()),
            EditAction::SelectAll => (sel!(selectAll:), "a", command),
        }
    }

    /// The menu at the pointer. The edit items go to the web view when it answers their selector (`cut:`, `copy:`,
    /// `paste:`, `delete:`, `selectAll:`, `pasteAsPlainText:`), else along the responder chain (`undo:`, `redo:` end
    /// at the window's undo manager, which is the web view's); AppKit enables them from the editor state.
    pub fn popup(app: &AppHandle, webview: *mut c_void, items: &[Item]) {
        let Some(mtm) = MainThreadMarker::new() else { return };
        let Some(webview) = (unsafe { webview.cast::<AnyObject>().as_ref() }) else { return };
        APP.with(|slot| *slot.borrow_mut() = Some(app.clone()));
        let target: Retained<Target> = unsafe { msg_send![Target::alloc(mtm), init] };
        let menu = NSMenu::new(mtm);
        // The Copy of a terminal or a page of the browser follows its own selection; AppKit cannot see it.
        let own_selection = items.iter().any(|item| matches!(item, Item::Terminal(_) | Item::PageSelectAll));
        menu.setAutoenablesItems(!own_selection);
        for (index, item) in items.iter().enumerate() {
            let own = |title: &str| {
                let entry = unsafe {
                    NSMenuItem::initWithTitle_action_keyEquivalent(
                        NSMenuItem::alloc(mtm),
                        &NSString::from_str(title),
                        Some(sel!(codebotContextItem:)),
                        &NSString::from_str(""),
                    )
                };
                unsafe { entry.setTarget(Some(&target)) };
                entry.setTag(index as isize);
                entry
            };
            let entry = match item {
                Item::Separator => NSMenuItem::separatorItem(mtm),
                Item::CopyLink => own(text::COPY_LINK),
                Item::CopyImage => own(text::COPY_IMAGE),
                Item::CopyImageAddress => own(text::COPY_IMAGE_ADDRESS),
                Item::PageSelectAll => own(text::SELECT_ALL),
                Item::Spelling(word) => own(word),
                Item::Terminal(command) => own(command.label()),
                Item::Edit(action, enabled) => {
                    let (selector, key, modifiers) = edit_item(*action);
                    let entry = unsafe {
                        NSMenuItem::initWithTitle_action_keyEquivalent(
                            NSMenuItem::alloc(mtm),
                            &NSString::from_str(action.label()),
                            Some(selector),
                            &NSString::from_str(key),
                        )
                    };
                    entry.setKeyEquivalentModifierMask(modifiers);
                    let answers: bool = unsafe { msg_send![webview, respondsToSelector: selector] };
                    if answers {
                        unsafe { entry.setTarget(Some(webview)) };
                    }
                    if own_selection {
                        entry.setEnabled(*enabled);
                    }
                    entry
                }
            };
            menu.addItem(&entry);
        }
        TARGET.with(|slot| *slot.borrow_mut() = Some(target));
        let location = NSEvent::mouseLocation();
        menu.popUpMenuPositioningItem_atLocation_inView(None, location, None);
    }

    /// Up to five guesses for `word` when the spell checker finds the whole of it misspelled (WebKit selects the word
    /// under the pointer before the context menu event).
    pub fn guesses(word: &str) -> Vec<String> {
        guesses_in(word, None)
    }

    /// [`guesses`] in one language (`None`: the language of the spell checker, which follows the user's settings).
    pub fn guesses_in(word: &str, language: Option<&str>) -> Vec<String> {
        let word = word.trim();
        if word.is_empty() || word.chars().any(char::is_whitespace) {
            return Vec::new();
        }
        let checker = NSSpellChecker::sharedSpellChecker();
        let string = NSString::from_str(word);
        let language = language.map(NSString::from_str);
        let range = unsafe {
            checker.checkSpellingOfString_startingAt_language_wrap_inSpellDocumentWithTag_wordCount(
                &string,
                0,
                language.as_deref(),
                false,
                0,
                std::ptr::null_mut(),
            )
        };
        if range.location == NSNotFound as usize || range.location != 0 || range.length != string.length() {
            return Vec::new();
        }
        let list = checker.guessesForWordRange_inString_language_inSpellDocumentWithTag(range, &string, language.as_deref(), 0);
        list.map(|list| list.iter().take(MAX_SUGGESTIONS).map(|guess| guess.to_string()).collect()).unwrap_or_default()
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn the_spell_checker_gives_guesses_for_a_misspelled_word_only() {
            let english = Some("en");
            let guesses = guesses_in("recieve", english);
            assert!(guesses.iter().any(|guess| guess == "receive"), "{guesses:?}");
            assert!(guesses.len() <= MAX_SUGGESTIONS);
            assert!(guesses_in("receive", english).is_empty());
            assert!(guesses_in("recieve this", english).is_empty(), "a selection of more than one word");
            assert!(guesses_in("  ", english).is_empty());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn params(editable: bool) -> Params {
        Params {
            is_editable: editable,
            spellcheck: editable,
            edit_flags: EditFlags { can_undo: true, can_paste: true, can_select_all: true, ..EditFlags::default() },
            ..Params::default()
        }
    }

    #[test]
    fn an_editable_field_gets_the_edit_items() {
        use EditAction::*;
        let items = context_menu_items(&params(true), &[], true);
        assert_eq!(
            items,
            vec![
                Item::Edit(Undo, true),
                Item::Edit(Redo, false),
                Item::Separator,
                Item::Edit(Cut, false),
                Item::Edit(Copy, false),
                Item::Edit(Paste, true),
                Item::Edit(PasteAndMatchStyle, true),
                Item::Edit(Delete, false),
                Item::Separator,
                Item::Edit(SelectAll, true),
            ]
        );
        let items = context_menu_items(&params(true), &["receive".into(), "relieve".into()], false);
        assert_eq!(&items[..3], &[Item::Spelling("receive".into()), Item::Spelling("relieve".into()), Item::Separator]);
        assert!(!items.contains(&Item::Edit(PasteAndMatchStyle, true)), "only macOS has Paste and Match Style");
    }

    #[test]
    fn a_terminal_gets_its_own_items() {
        let terminal = Params { terminal: true, is_editable: true, ..Params::default() };
        let items = context_menu_items(&terminal, &[], true);
        assert_eq!(
            items,
            vec![
                Item::Edit(EditAction::Copy, false),
                Item::Edit(EditAction::Paste, true),
                Item::Terminal(TerminalCommand::SelectAll),
                Item::Separator,
                Item::Terminal(TerminalCommand::Clear),
            ]
        );
        let selected = Params { edit_flags: EditFlags { can_copy: true, ..EditFlags::default() }, ..terminal };
        assert_eq!(context_menu_items(&selected, &[], true)[0], Item::Edit(EditAction::Copy, true));
    }

    #[test]
    fn a_page_of_the_browser_gets_its_own_items() {
        let page = |items: &[&str]| context_menu_items(&Params { page_items: items.iter().map(|item| (*item).to_owned()).collect(), ..Params::default() }, &[], true);
        assert_eq!(page(&["copy-link", "copy-image-address"]), vec![Item::CopyLink, Item::CopyImageAddress]);
        assert_eq!(page(&["copy", "select-all"]), vec![Item::Edit(EditAction::Copy, true), Item::PageSelectAll]);
        assert_eq!(
            page(&["copy-link", "cut", "copy", "paste", "select-all"]),
            vec![
                Item::CopyLink,
                Item::Separator,
                Item::Edit(EditAction::Cut, true),
                Item::Edit(EditAction::Copy, true),
                Item::Edit(EditAction::Paste, true),
                Item::PageSelectAll,
            ]
        );
    }

    #[test]
    fn links_images_and_selections() {
        let link = Params { link_url: "https://example.com/".into(), media_type: "image".into(), has_image_contents: true, ..Params::default() };
        assert_eq!(context_menu_items(&link, &[], true), vec![Item::CopyLink, Item::CopyImage]);
        let loading = Params { media_type: "image".into(), has_image_contents: false, ..Params::default() };
        assert!(context_menu_items(&loading, &[], true).is_empty(), "an image without contents: no menu");
        let selection = Params { link_url: "https://example.com/".into(), selection_text: "some text".into(), ..Params::default() };
        assert_eq!(
            context_menu_items(&selection, &[], true),
            vec![Item::CopyLink, Item::Separator, Item::Edit(EditAction::Copy, true), Item::Edit(EditAction::SelectAll, true)]
        );
        let blank = Params { selection_text: " \n ".into(), ..Params::default() };
        assert!(context_menu_items(&blank, &["x".into()], true).is_empty(), "no menu on the page itself");
    }

    #[test]
    fn the_params_of_the_script_parse() {
        let value = serde_json::json!({
            "selectionText": "a", "isEditable": true, "spellcheck": true, "linkURL": "https://x.test/",
            "mediaType": "none", "hasImageContents": false,
            "editFlags": { "canUndo": true, "canRedo": false, "canCut": true, "canCopy": true, "canPaste": true, "canDelete": true, "canSelectAll": true }
        });
        let params: Params = serde_json::from_value(value).unwrap();
        assert_eq!(params.link_url, "https://x.test/");
        assert!(params.edit_flags.can_cut && !params.edit_flags.can_redo);
    }

    #[test]
    fn the_electron_menu_is_the_ported_one() {
        let source = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/../../src/backend/browser-shortcuts.ts")).unwrap();
        for line in [
            "if (params.linkURL) items.push({ kind: \"copy-link\" });",
            "if (params.mediaType === \"image\" && params.hasImageContents) items.push({ kind: \"copy-image\" });",
            "if (params.misspelledWord && params.dictionarySuggestions.length > 0) {",
            "if (params.pasteAndMatchStyle) edit(\"pasteAndMatchStyle\", flags.canPaste);",
            "if (params.selectionText.trim().length === 0) return items;",
            "if (key === \"f12\") return !input.control && !input.meta && !input.alt && !input.shift;",
            "return key === \"i\" && (input.control || input.meta) && input.alt !== input.shift;",
        ] {
            assert!(source.contains(line), "{line}");
        }
        let window = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/../../src/main/main-window.ts")).unwrap();
        for line in [
            "accelerator: process.platform === \"win32\" ? \"Control+Y\" : \"Shift+CommandOrControl+Z\",",
            "accelerator: \"Command+Option+Shift+V\",",
            "delete: { label: \"menu.delete\", accelerator: undefined, run: (contents) => contents.delete() },",
            "pasteAndMatchStyle: process.platform === \"darwin\",",
            "if (!frameFocused && isSelectAllShortcut(input)) {",
        ] {
            assert!(window.contains(line), "{line}");
        }
        assert_eq!(EditAction::Redo.accelerator(true), Some("Control+Y"));
        assert_eq!(EditAction::Redo.accelerator(false), Some("Shift+CommandOrControl+Z"));
        assert_eq!(EditAction::Delete.accelerator(false), None);
        let size = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/../../src/main/interface-size-service.ts")).unwrap();
        assert!(size.contains("if (!(mac ? input.meta && !input.control : input.control && !input.meta)) return null;"));
        let script = script();
        assert!(script.contains("if (!(mac ? input.meta && !input.control : input.control && !input.meta)) return null;"));
        assert!(script.contains("return key === \"i\" && (input.control || input.meta) && input.alt !== input.shift;"));
        assert!(!script.contains("__CODEBOT_MAC__"));
    }
}
