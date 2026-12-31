//! The appearance preference and the theme palette files of the data folder: port of `src/main/appearance-service.ts`
//! and `src/main/theme-palette-files.ts`, for the app without a TypeScript main process (the Tauri shell).
//!
//! - The preference file `codebot-appearance-preference-v1.json`. A missing file gives the defaults with no chosen
//!   theme: then the first palette is shown. Every other read error, a file that is not JSON, another `version` and an
//!   unknown appearance give the defaults with a chosen theme. A field with a value that is not valid falls back alone.
//! - The folder `themes`. At the start each built-in palette is written once (`.seeded.json` lists them); a built-in
//!   file that nobody changed is brought up to date when its built-in text changes (`.built-in.json` keeps the text that
//!   was written). Up to 32 palette files (`<id>.json`, sorted by id, at most 64 KiB each) are read; a file that is not
//!   valid is skipped with a warning. The folder is followed: a change reads the palettes again and, when they differ,
//!   sends the event.
//! - A change (`app:set-appearance-preference`) writes the whole preference with `version` 1, one write at a time, and
//!   sends the event `app:appearance-preference` with the preference that the renderer gets.
//!
//! The tests replay `tests/fixtures/appearance.json`: the real TypeScript service on real folders, recorded by
//! `tools/record-appearance.ts`. One known difference: a JSON text with a lone surrogate escape (`"\ud800"`) does not
//! parse in Rust (`serde_json`), so such a palette file is skipped, where `JSON.parse` reads it.
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use codebot_bridge::server::EventSink;
use serde_json::{Map, Value, json};
use tokio::sync::OnceCell;

use crate::app_prefs::{self, Read};

pub const APPEARANCE_FILE: &str = "codebot-appearance-preference-v1.json";
/// `THEME_PALETTE_DIRECTORY`: the palette folder in the data folder.
pub const THEME_PALETTE_DIRECTORY: &str = "themes";
pub const GET_METHOD: &str = "app:get-appearance-preference";
pub const SET_METHOD: &str = "app:set-appearance-preference";
/// `IPC_ENDPOINTS.app.appAppearancePreference`.
pub const APPEARANCE_EVENT: &str = "app:appearance-preference";

/// `APP_APPEARANCES` (`packages/contracts/src/app-appearance.ts`).
pub const APP_APPEARANCES: [&str; 3] = ["system", "light", "dark"];
/// `AGENT_ROW_SIZES`.
pub const AGENT_ROW_SIZES: [&str; 3] = ["large", "medium", "small"];
/// `APP_THEME_PALETTE_COLORS`, in the order of the palette's `colors`.
pub const PALETTE_COLORS: [&str; 12] = [
    "canvas",
    "frame",
    "sidebar",
    "surface",
    "text",
    "textMuted",
    "border",
    "accent",
    "accentForeground",
    "success",
    "warning",
    "danger",
];
const DEFAULT_APPEARANCE: &str = "dark";
const DEFAULT_AGENT_ROW_SIZE: &str = "medium";
const MAX_PALETTE_FILE_BYTES: u64 = 64 * 1024;
const MAX_PALETTE_FILES: usize = 32;
const SEEDED_MARKER_FILE: &str = ".seeded.json";
const WRITTEN_MARKER_FILE: &str = ".built-in.json";

/// A palette of `BUILT_IN_THEME_PALETTES` (`packages/contracts/src/app-theme-defaults.ts`), its colors in the order of
/// [`PALETTE_COLORS`].
pub struct BuiltInPalette {
    pub id: &'static str,
    pub name: &'static str,
    pub scheme: &'static str,
    pub colors: [&'static str; 12],
}

/// `BUILT_IN_THEME_PALETTES`, in its order (the replayed fixture compares the written files byte for byte).
pub const BUILT_IN_THEME_PALETTES: [BuiltInPalette; 7] = [
    BuiltInPalette {
        id: "codebot-dark",
        name: "CodeBot Dark",
        scheme: "dark",
        colors: [
            "#1a1a1a", "#0d0d0d", "#1a1a1a", "#212121", "#ffffff", "#979797", "#3a3a3a", "#007cf7", "#ffffff",
            "#31cf76", "#ff9412", "#fd2f3b",
        ],
    },
    BuiltInPalette {
        id: "codebot-light",
        name: "CodeBot Light",
        scheme: "light",
        colors: [
            "#f5f5f6", "#e8e8eb", "#f5f5f6", "#ffffff", "#141414", "#6b6b70", "#c4c4ca", "#007cf7", "#ffffff",
            "#1fa85a", "#f08a00", "#e8222d",
        ],
    },
    BuiltInPalette {
        id: "codebot-dark-modern",
        name: "CodeBot Dark Modern",
        scheme: "dark",
        colors: [
            "#1e1f24", "#16171b", "#191a1f", "#25272d", "#e6e7ea", "#a3a6ae", "#3d4048", "#5aa9ff", "#07192e",
            "#4cc38a", "#e0a64a", "#ff7b7b",
        ],
    },
    BuiltInPalette {
        id: "codebot-light-modern",
        name: "CodeBot Light Modern",
        scheme: "light",
        colors: [
            "#fafafb", "#ececf0", "#f1f1f4", "#ffffff", "#1b1c20", "#4d5059", "#a9adb8", "#1d5fc4", "#ffffff",
            "#17743f", "#8f5600", "#c4262e",
        ],
    },
    BuiltInPalette {
        id: "codebot-high-contrast",
        name: "CodeBot High Contrast",
        scheme: "dark",
        colors: [
            "#000000", "#000000", "#000000", "#0a0a0a", "#ffffff", "#e8e8e8", "#c0c0c0", "#ffd60a", "#000000",
            "#5dff9a", "#ffb347", "#ff8080",
        ],
    },
    BuiltInPalette {
        id: "codebot-dark-warm",
        name: "CodeBot Warm Dark",
        scheme: "dark",
        colors: [
            "#231f1b", "#191613", "#1d1a16", "#2c2722", "#efe6da", "#b3a595", "#4a4137", "#e8a05a", "#2a1807",
            "#8cc86a", "#f0c060", "#f0806f",
        ],
    },
    BuiltInPalette {
        id: "codebot-dark-blue",
        name: "CodeBot Blue Dark",
        scheme: "dark",
        colors: [
            "#10192a", "#0a111e", "#0d1524", "#17233a", "#e3ebf7", "#93a6c4", "#2b3d5c", "#4cc2ff", "#04202e",
            "#4fd6a0", "#f2c35a", "#ff7a90",
        ],
    },
];

/// `isAppThemePaletteId`: `^[a-z0-9][a-z0-9-]{0,63}$`.
pub fn is_palette_id(id: &str) -> bool {
    let bytes = id.as_bytes();
    matches!(bytes.first(), Some(b'a'..=b'z' | b'0'..=b'9'))
        && bytes.len() <= 64
        && bytes[1..].iter().all(|byte| matches!(byte, b'a'..=b'z' | b'0'..=b'9' | b'-'))
}

/// `APP_THEME_PALETTE_COLOR_PATTERN`: `^#[0-9a-fA-F]{6}(?:[0-9a-fA-F]{2})?$`.
fn is_palette_color(color: &str) -> bool {
    (color.len() == 7 || color.len() == 9)
        && color.starts_with('#')
        && color[1..].bytes().all(|byte| byte.is_ascii_hexdigit())
}

/// `isChatBackgroundColor` (`isAvatarColor`): `^#[0-9a-f]{6}$`.
fn is_chat_background(color: &str) -> bool {
    color.len() == 7
        && color.starts_with('#')
        && color[1..].bytes().all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn js_trimmed(text: &str) -> bool {
    text.trim_matches(app_prefs::js_space) == text
}

/// `isAppFontFamily`: trimmed and `^[^\p{Cc}"\;{}<>]{1,128}$` (code points).
fn is_font_family(font: &str) -> bool {
    let count = font.chars().count();
    js_trimmed(font)
        && (1..=128).contains(&count)
        && font.chars().all(|c| !c.is_control() && !matches!(c, '"' | '\\' | ';' | '{' | '}' | '<' | '>'))
}

/// The `name` of a palette file: trimmed, 1 to 64 UTF-16 units, `^[^\p{Cc}]+$`.
fn is_palette_name(name: &str) -> bool {
    js_trimmed(name) && (1..=64).contains(&app_prefs::js_length(name)) && name.chars().all(|c| !c.is_control())
}

fn text(value: Option<&Value>) -> Option<&str> {
    value.and_then(Value::as_str)
}

/// A palette as the renderer gets it (`AppThemePalette`).
#[derive(Clone, Debug, PartialEq)]
pub struct Palette {
    pub id: String,
    pub name: String,
    pub scheme: String,
    /// In the order of [`PALETTE_COLORS`].
    pub colors: Vec<String>,
}

impl Palette {
    pub fn to_value(&self) -> Value {
        let colors: Map<String, Value> =
            PALETTE_COLORS.iter().zip(&self.colors).map(|(key, color)| ((*key).to_owned(), json!(color))).collect();
        json!({ "id": self.id, "name": self.name, "scheme": self.scheme, "colors": colors })
    }
}

/// `decodeThemePaletteFile`: `{name, appearance, colors}` with the twelve colors (other keys are ignored).
fn decode_palette_file(id: &str, text_of_file: &str) -> Option<Palette> {
    let file: Value = serde_json::from_str(text_of_file).ok()?;
    let file = file.as_object()?;
    let name = text(file.get("name")).filter(|name| is_palette_name(name))?;
    let scheme = text(file.get("appearance")).filter(|scheme| matches!(*scheme, "light" | "dark"))?;
    let colors = file.get("colors")?.as_object()?;
    let colors = PALETTE_COLORS
        .iter()
        .map(|key| text(colors.get(*key)).filter(|color| is_palette_color(color)).map(str::to_owned))
        .collect::<Option<Vec<_>>>()?;
    Some(Palette { id: id.to_owned(), name: name.to_owned(), scheme: scheme.to_owned(), colors })
}

/// `paletteId`: the id of a `<id>.json` file name.
fn palette_id(file_name: &str) -> Option<&str> {
    file_name.strip_suffix(".json").filter(|id| is_palette_id(id))
}

/// `readThemePalette`: a missing, too large or unreadable file is skipped without a word; content that is not valid
/// with a warning.
fn read_palette(folder: &Path, id: &str) -> Option<Palette> {
    let path = folder.join(format!("{id}.json"));
    let info = std::fs::metadata(&path).ok()?;
    if !info.is_file() || info.len() > MAX_PALETTE_FILE_BYTES {
        return None;
    }
    let bytes = std::fs::read(&path).ok()?;
    let palette = decode_palette_file(id, &String::from_utf8_lossy(&bytes));
    if palette.is_none() {
        tracing::warn!(id, "Skipped a theme palette file that is not valid.");
    }
    palette
}

/// `readThemePalettes`: the first 32 ids by name (ids are ASCII, so the byte order is JavaScript's order), then the
/// valid ones of them. A folder that cannot be read has no palettes.
pub fn read_palettes(folder: &Path) -> Vec<Palette> {
    let Ok(entries) = std::fs::read_dir(folder) else { return Vec::new() };
    let mut ids: Vec<String> = entries
        .filter_map(Result::ok)
        .filter_map(|entry| entry.file_name().into_string().ok())
        .filter_map(|name| palette_id(&name).map(str::to_owned))
        .collect();
    ids.sort();
    ids.truncate(MAX_PALETTE_FILES);
    ids.iter().filter_map(|id| read_palette(folder, id)).collect()
}

/// `builtInFileText`: `JSON.stringify({name, appearance, colors}, null, 2)` and a line end.
pub fn built_in_file_text(palette: &BuiltInPalette) -> String {
    let colors: Map<String, Value> =
        PALETTE_COLORS.iter().zip(palette.colors).map(|(key, color)| ((*key).to_owned(), json!(color))).collect();
    let file = json!({ "name": palette.name, "appearance": palette.scheme, "colors": colors });
    format!("{}\n", serde_json::to_string_pretty(&file).unwrap_or_default())
}

/// The keys of a JavaScript object in JavaScript's order: the array indexes (`"0"` to `"4294967294"`, no leading zero)
/// first, from the smallest, then the other keys in the order they came.
fn js_key_order(map: Map<String, Value>) -> Map<String, Value> {
    let index = |key: &str| {
        (key == "0" || !key.starts_with('0') && !key.is_empty() && key.bytes().all(|byte| byte.is_ascii_digit()))
            .then(|| key.parse::<u64>().ok())
            .flatten()
            .filter(|number| *number < u64::from(u32::MAX))
    };
    let (mut indexes, others): (Vec<_>, Vec<_>) = map.into_iter().partition(|(key, _)| index(key).is_some());
    indexes.sort_by_key(|(key, _)| index(key));
    indexes.into_iter().chain(others).collect()
}

/// `readMarker` of `.seeded.json`: an array of texts, else none.
fn read_seeded(path: &Path) -> Vec<String> {
    let parsed =
        std::fs::read(path).ok().and_then(|bytes| serde_json::from_str::<Value>(&String::from_utf8_lossy(&bytes)).ok());
    parsed
        .as_ref()
        .and_then(Value::as_array)
        .and_then(|items| items.iter().map(|item| item.as_str().map(str::to_owned)).collect::<Option<Vec<_>>>())
        .unwrap_or_default()
}

/// `readMarker` of `.built-in.json`: an object of texts (not an array), else an empty one.
fn read_written(path: &Path) -> Map<String, Value> {
    let parsed =
        std::fs::read(path).ok().and_then(|bytes| serde_json::from_str::<Value>(&String::from_utf8_lossy(&bytes)).ok());
    match parsed {
        Some(Value::Object(files)) if files.values().all(Value::is_string) => js_key_order(files),
        _ => Map::new(),
    }
}

/// `seedThemePalettes`. A failure stops the seeding with a warning; the palettes are read in any case.
pub fn seed_palettes(folder: &Path) {
    if let Err(error) = seed(folder) {
        tracing::warn!(%error, "Could not write the built-in theme palette files.");
    }
}

fn seed(folder: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(folder)?;
    let seeded_path = folder.join(SEEDED_MARKER_FILE);
    let written_path = folder.join(WRITTEN_MARKER_FILE);
    let mut seeded = read_seeded(&seeded_path);
    let mut written = read_written(&written_path);
    let mut changed = false;
    for palette in &BUILT_IN_THEME_PALETTES {
        let file_text = built_in_file_text(palette);
        let path = folder.join(format!("{}.json", palette.id));
        if !seeded.iter().any(|id| id == palette.id) {
            match std::fs::OpenOptions::new().write(true).create_new(true).open(&path) {
                Ok(mut file) => {
                    file.write_all(file_text.as_bytes())?;
                    written.insert(palette.id.to_owned(), Value::String(file_text));
                }
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(error) => return Err(error),
            }
            seeded.push(palette.id.to_owned());
            changed = true;
            continue;
        }
        let Some(previous) = text(written.get(palette.id)) else { continue };
        if previous == file_text {
            continue;
        }
        let current = std::fs::read(&path).ok().map(|bytes| String::from_utf8_lossy(&bytes).into_owned());
        if current.as_deref() != Some(previous) {
            continue;
        }
        std::fs::write(&path, &file_text)?;
        written.insert(palette.id.to_owned(), Value::String(file_text));
        changed = true;
    }
    if !changed {
        return Ok(());
    }
    std::fs::write(
        &written_path,
        format!("{}\n", serde_json::to_string_pretty(&Value::Object(js_key_order(written)))?),
    )?;
    // `[...seeded].sort()`: a set, in the order of UTF-16 units.
    seeded.sort_by(|a, b| a.encode_utf16().cmp(b.encode_utf16()));
    seeded.dedup();
    std::fs::write(&seeded_path, format!("{}\n", serde_json::to_string(&seeded)?))?;
    Ok(())
}

/// `StoredAppearancePreference`.
#[derive(Clone, Debug, PartialEq)]
struct Stored {
    appearance: String,
    transparent_window: bool,
    palette: Option<String>,
    chat_background_light: Option<String>,
    chat_background_dark: Option<String>,
    interface_font: Option<String>,
    code_font: Option<String>,
    agent_row_size: String,
    theme_chosen: bool,
}

impl Stored {
    /// `DEFAULT_PREFERENCE`, with or without a chosen theme.
    fn default(theme_chosen: bool) -> Self {
        Self {
            appearance: DEFAULT_APPEARANCE.to_owned(),
            transparent_window: false,
            palette: None,
            chat_background_light: None,
            chat_background_dark: None,
            interface_font: None,
            code_font: None,
            agent_row_size: DEFAULT_AGENT_ROW_SIZE.to_owned(),
            theme_chosen,
        }
    }

    /// The fields in the order of the TypeScript object (the file has them so).
    fn fields(&self) -> Value {
        json!({
            "appearance": self.appearance,
            "transparentWindow": self.transparent_window,
            "palette": self.palette,
            "chatBackgroundLight": self.chat_background_light,
            "chatBackgroundDark": self.chat_background_dark,
            "interfaceFont": self.interface_font,
            "codeFont": self.code_font,
            "agentRowSize": self.agent_row_size,
            "themeChosen": self.theme_chosen,
        })
    }

    /// `{ ...stored, ...change }` for a change that [`parse_change`] accepted.
    fn changed(&self, change: &Map<String, Value>) -> Self {
        let owned = |value: &Value| value.as_str().map(str::to_owned);
        let mut next = self.clone();
        for (key, value) in change {
            match key.as_str() {
                "appearance" => next.appearance = owned(value).unwrap_or(next.appearance),
                "transparentWindow" => next.transparent_window = value.as_bool().unwrap_or(next.transparent_window),
                "palette" => next.palette = owned(value),
                "chatBackgroundLight" => next.chat_background_light = owned(value),
                "chatBackgroundDark" => next.chat_background_dark = owned(value),
                "interfaceFont" => next.interface_font = owned(value),
                "codeFont" => next.code_font = owned(value),
                "agentRowSize" => next.agent_row_size = owned(value).unwrap_or(next.agent_row_size),
                _ => {}
            }
        }
        next
    }
}

/// `readAppearancePreference`'s decoder.
fn decode_stored(parsed: &Value) -> Stored {
    let Some(fields) = app_prefs::versioned(parsed, 1.0) else { return Stored::default(true) };
    let Some(appearance) = app_prefs::one_of(&APP_APPEARANCES, fields.get("appearance")) else {
        return Stored::default(true);
    };
    let owned = |value: Option<&str>| value.map(str::to_owned);
    Stored {
        appearance: appearance.to_owned(),
        transparent_window: fields.get("transparentWindow") == Some(&Value::Bool(true)),
        palette: owned(text(fields.get("palette")).filter(|id| is_palette_id(id))),
        chat_background_light: owned(text(fields.get("chatBackgroundLight")).filter(|color| is_chat_background(color))),
        chat_background_dark: owned(text(fields.get("chatBackgroundDark")).filter(|color| is_chat_background(color))),
        interface_font: owned(text(fields.get("interfaceFont")).filter(|font| is_font_family(font))),
        code_font: owned(text(fields.get("codeFont")).filter(|font| is_font_family(font))),
        agent_row_size: app_prefs::one_of(&AGENT_ROW_SIZES, fields.get("agentRowSize"))
            .unwrap_or(DEFAULT_AGENT_ROW_SIZE)
            .to_owned(),
        theme_chosen: fields.get("themeChosen") != Some(&Value::Bool(false)),
    }
}

fn is_preference(parsed: &Value) -> bool {
    app_prefs::versioned(parsed, 1.0).is_some_and(|fields| app_prefs::one_of(&APP_APPEARANCES, fields.get("appearance")).is_some())
}

fn read_stored(path: &Path) -> (Stored, bool) {
    match app_prefs::read(path) {
        Read::Missing => (Stored::default(false), true),
        Read::Parsed(parsed) => (decode_stored(&parsed), is_preference(&parsed)),
        Read::NotJson | Read::Failed(_) => (Stored::default(true), false),
    }
}

/// `parseAppAppearancePreference` (`src/main/ipc/app-inputs.ts`), with its messages and in its order of checks.
pub fn parse_change(input: &Value) -> Result<Map<String, Value>, String> {
    let Some(input) = input.as_object() else { return Err("Appearance is required.".into()) };
    let field = |key: &str| input.get(key);
    if field("appearance").is_some_and(|value| app_prefs::one_of(&APP_APPEARANCES, Some(value)).is_none()) {
        return Err("Appearance is invalid.".into());
    }
    if field("transparentWindow").is_some_and(|value| !value.is_boolean()) {
        return Err("Transparent window must be true or false.".into());
    }
    if field("palette").is_some_and(|value| !value.is_null() && !text(Some(value)).is_some_and(is_palette_id)) {
        return Err("Theme palette is invalid.".into());
    }
    if field("agentRowSize").is_some_and(|value| app_prefs::one_of(&AGENT_ROW_SIZES, Some(value)).is_none()) {
        return Err("Agent row size is invalid.".into());
    }
    const KEYS: [&str; 8] = [
        "appearance",
        "transparentWindow",
        "palette",
        "chatBackgroundLight",
        "chatBackgroundDark",
        "interfaceFont",
        "codeFont",
        "agentRowSize",
    ];
    if KEYS.iter().all(|key| field(key).is_none()) {
        return Err("Appearance is required.".into());
    }
    let mut change = Map::new();
    for key in KEYS {
        let Some(value) = field(key) else { continue };
        let valid = match key {
            "chatBackgroundLight" | "chatBackgroundDark" => {
                value.is_null() || text(Some(value)).is_some_and(is_chat_background)
            }
            "interfaceFont" | "codeFont" => value.is_null() || text(Some(value)).is_some_and(is_font_family),
            _ => true,
        };
        if !valid {
            return Err(if key.ends_with("Font") { "Font is invalid." } else { "Chat background is invalid." }.into());
        }
        change.insert(key.to_owned(), value.clone());
    }
    Ok(change)
}

struct State {
    stored: Stored,
    unread: bool,
    palettes: Vec<Palette>,
}

impl State {
    /// `#showFirstPalette`.
    fn show_first_palette(&mut self) {
        if self.stored.theme_chosen {
            return;
        }
        let shown = self.stored.palette.as_deref();
        if self.palettes.iter().any(|palette| Some(palette.id.as_str()) == shown) {
            return;
        }
        self.stored.palette = self.palettes.first().map(|palette| palette.id.clone());
    }
}

fn changes_a_palette(event: &notify::Result<notify::Event>) -> bool {
    !matches!(event, Ok(event) if event.kind.is_access())
}

/// The appearance service of one data folder (`AppearanceService`).
pub struct Appearance {
    path: PathBuf,
    palette_folder: PathBuf,
    supports_transparent_window: bool,
    state: Mutex<State>,
    loaded: OnceCell<()>,
    /// One write at a time (`#writes`), held on a blocking thread.
    writes: Mutex<()>,
    /// One palette read at a time (`#paletteReads`).
    palette_reads: Mutex<()>,
    /// `#paletteReadQueued`: a folder change while a read waits asks for no other read.
    read_queued: AtomicBool,
    watch: Mutex<Option<notify::RecommendedWatcher>>,
}

impl Appearance {
    /// `supports_transparent_window` is true on macOS only (`process.platform === "darwin"`).
    pub fn new(folder: &Path, supports_transparent_window: bool) -> Self {
        Self {
            path: folder.join(APPEARANCE_FILE),
            palette_folder: folder.join(THEME_PALETTE_DIRECTORY),
            supports_transparent_window,
            state: Mutex::new(State { stored: Stored::default(false), unread: false, palettes: Vec::new() }),
            loaded: OnceCell::new(),
            writes: Mutex::new(()),
            palette_reads: Mutex::new(()),
            read_queued: AtomicBool::new(false),
            watch: Mutex::new(None),
        }
    }

    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// `load`: the preference file, the seeding of the built-in palettes, the palettes. Blocking.
    fn load_blocking(&self) -> Value {
        let (stored, read) = read_stored(&self.path);
        seed_palettes(&self.palette_folder);
        let palettes = read_palettes(&self.palette_folder);
        let mut state = self.state();
        *state = State { stored, unread: !read, palettes };
        state.show_first_palette();
        self.preference_of(&state)
    }

    /// Runs [`Self::load_blocking`] once; later calls wait for that load.
    pub async fn ensure_loaded(self: &Arc<Self>) {
        let this = Arc::clone(self);
        self.loaded
            .get_or_init(|| async move {
                if let Err(error) = tokio::task::spawn_blocking(move || this.load_blocking()).await {
                    tracing::warn!(%error, "the appearance preference did not load");
                }
            })
            .await;
    }

    /// The getter `preference`: the palette only when it exists, the glass only where the system has it.
    fn preference_of(&self, state: &State) -> Value {
        let stored = &state.stored;
        let palette = stored.palette.as_ref().filter(|id| state.palettes.iter().any(|palette| &palette.id == *id));
        json!({
            "appearance": stored.appearance,
            "transparentWindow": self.supports_transparent_window && stored.transparent_window,
            "palette": palette,
            "palettes": state.palettes.iter().map(Palette::to_value).collect::<Vec<_>>(),
            "chatBackgroundLight": stored.chat_background_light,
            "chatBackgroundDark": stored.chat_background_dark,
            "interfaceFont": stored.interface_font,
            "codeFont": stored.code_font,
            "agentRowSize": stored.agent_row_size,
        })
    }

    pub async fn preference(self: &Arc<Self>) -> Value {
        self.ensure_loaded().await;
        self.preference_of(&self.state())
    }

    fn stored_before_a_write(&self) -> Result<Stored, String> {
        let mut state = self.state();
        if state.unread {
            match app_prefs::read(&self.path) {
                Read::Missing => {}
                Read::Failed(error) => return Err(app_prefs::read_failure(&self.path, &error)),
                Read::Parsed(parsed) if is_preference(&parsed) => state.stored = decode_stored(&parsed),
                Read::Parsed(_) | Read::NotJson => {
                    crate::prefs::files::keep_damaged_file(&self.path).map_err(|failure| failure.message)?;
                }
            }
            state.unread = false;
        }
        Ok(state.stored.clone())
    }

    /// `#write` (blocking): the whole preference with the theme marked as chosen when the change has an appearance or
    /// a palette. The kept preference changes only after the write.
    fn set_blocking(&self, change: &Map<String, Value>) -> Result<Value, String> {
        let _one_at_a_time = self.writes.lock().unwrap_or_else(PoisonError::into_inner);
        let current = self.stored_before_a_write()?;
        let mut next = current.changed(change);
        next.theme_chosen = current.theme_chosen || change.contains_key("appearance") || change.contains_key("palette");
        codebot_services::fsutil::write_atomically(&self.path, &app_prefs::file_text(1, &next.fields()), false)
            .map_err(|error| error.to_string())?;
        let mut state = self.state();
        state.stored = next;
        Ok(self.preference_of(&state))
    }

    /// `set`: a change checked by [`parse_change`]. The write ends also when the caller stops waiting.
    pub async fn set(self: &Arc<Self>, change: Map<String, Value>) -> Result<Value, String> {
        self.ensure_loaded().await;
        let this = Arc::clone(self);
        tokio::task::spawn_blocking(move || this.set_blocking(&change))
            .await
            .map_err(|error| format!("The preference write failed: {error}"))?
    }

    /// `refreshPalettes` (blocking): the new preference when the palettes changed.
    fn refresh_blocking(&self) -> Option<Value> {
        let _one_at_a_time = self.palette_reads.lock().unwrap_or_else(PoisonError::into_inner);
        self.read_queued.store(false, Ordering::SeqCst);
        let palettes = read_palettes(&self.palette_folder);
        let mut state = self.state();
        if palettes == state.palettes {
            return None;
        }
        state.palettes = palettes;
        state.show_first_palette();
        Some(self.preference_of(&state))
    }

    async fn refresh(self: &Arc<Self>, sink: &Arc<Mutex<Option<EventSink>>>) {
        let this = Arc::clone(self);
        let Ok(Some(preference)) = tokio::task::spawn_blocking(move || this.refresh_blocking()).await else { return };
        let target = sink.lock().unwrap_or_else(PoisonError::into_inner).clone();
        if let Some(target) = target {
            target.emit(APPEARANCE_EVENT, preference).await;
        }
    }

    /// `followPalettes`: follows the palette folder (a change reads the palettes again; the event goes to the newest
    /// caller of an app channel, `sink`), then reads the palettes once. Without a watch (the folder cannot be made or
    /// followed) the palettes stay as they are.
    pub async fn follow(self: &Arc<Self>, sink: Arc<Mutex<Option<EventSink>>>) {
        self.ensure_loaded().await;
        let (changes, mut changed) = tokio::sync::mpsc::unbounded_channel::<notify::Result<notify::Event>>();
        let folder = self.palette_folder.clone();
        let watch = tokio::task::spawn_blocking(move || -> notify::Result<notify::RecommendedWatcher> {
            std::fs::create_dir_all(&folder).map_err(notify::Error::io)?;
            let mut watcher = notify::recommended_watcher(move |event| {
                if changes_a_palette(&event) {
                    let _ = changes.send(event);
                }
            })?;
            notify::Watcher::watch(&mut watcher, &folder, notify::RecursiveMode::NonRecursive)?;
            Ok(watcher)
        })
        .await;
        match watch {
            Ok(Ok(watcher)) => {
                *self.watch.lock().unwrap_or_else(PoisonError::into_inner) = Some(watcher);
                let this = Arc::clone(self);
                let sink_of_changes = Arc::clone(&sink);
                // Ends when the watcher (the only sender) is dropped: at [`Self::stop`] or after a watch error.
                tokio::spawn(async move {
                    while let Some(event) = changed.recv().await {
                        if let Err(error) = event {
                            tracing::warn!(%error, "Stopped following theme palette files.");
                            this.stop();
                            break;
                        }
                        if this.read_queued.swap(true, Ordering::SeqCst) {
                            continue;
                        }
                        let this = Arc::clone(&this);
                        let sink = Arc::clone(&sink_of_changes);
                        tokio::spawn(async move { this.refresh(&sink).await });
                    }
                });
            }
            Ok(Err(error)) => tracing::warn!(%error, "the theme palette folder is not followed"),
            Err(error) => tracing::warn!(%error, "the theme palette folder is not followed"),
        }
        self.refresh(&sink).await;
    }

    /// Stops following the palette folder (the teardown of the theme palette watch).
    pub fn stop(&self) {
        self.watch.lock().unwrap_or_else(PoisonError::into_inner).take();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_read_of_a_palette_file_is_not_a_change() {
        use notify::event::{AccessKind, AccessMode, CreateKind, DataChange, ModifyKind};
        let event = |kind| Ok(notify::Event::new(kind));
        for read in [AccessKind::Open(AccessMode::Any), AccessKind::Close(AccessMode::Read), AccessKind::Read] {
            assert!(!changes_a_palette(&event(notify::EventKind::Access(read))), "{read:?}");
        }
        assert!(changes_a_palette(&event(notify::EventKind::Create(CreateKind::File))));
        assert!(changes_a_palette(&event(notify::EventKind::Modify(ModifyKind::Data(DataChange::Any)))));
        assert!(changes_a_palette(&Err(notify::Error::generic("gone"))));
    }

    #[test]
    fn look_settings_that_did_not_read_at_the_start_are_not_lost_at_the_next_change() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join(APPEARANCE_FILE);
        std::fs::create_dir(&path).unwrap();
        let service = Appearance::new(folder.path(), true);
        service.load_blocking();
        let change = parse_change(&json!({ "agentRowSize": "small" })).unwrap();
        assert!(service.set_blocking(&change).is_err());
        std::fs::remove_dir(&path).unwrap();
        std::fs::write(&path, r#"{"version":1,"appearance":"light","codeFont":"Menlo"}"#).unwrap();
        let saved = service.set_blocking(&change).unwrap();
        assert_eq!((&saved["appearance"], &saved["codeFont"], &saved["agentRowSize"]), (&json!("light"), &json!("Menlo"), &json!("small")));
    }

    fn fixture() -> Value {
        let path = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/appearance.json");
        serde_json::from_str(&std::fs::read_to_string(path).expect("the recorded fixture")).expect("JSON")
    }

    /// The files of a folder: name to text (`null` for a folder), as the recorder lists them.
    fn folder_files(folder: &Path) -> Value {
        let Ok(entries) = std::fs::read_dir(folder) else { return json!({}) };
        let mut names: Vec<String> = entries.map(|entry| entry.unwrap().file_name().into_string().unwrap()).collect();
        names.sort();
        let files: Map<String, Value> = names
            .into_iter()
            .map(|name| {
                let path = folder.join(&name);
                let text = path.is_file().then(|| std::fs::read_to_string(&path).unwrap());
                (name, json!(text))
            })
            .collect();
        Value::Object(files)
    }

    fn same(left: &Value, right: &Value) -> bool {
        // Key order counts: the strings of both are compared.
        left.to_string() == right.to_string()
    }

    #[test]
    fn the_recorded_typescript_cases_give_the_same_preferences_events_and_files() {
        let fixture = fixture();
        let cases = fixture.as_array().expect("cases");
        assert_eq!(cases.len(), 21);
        for case in cases {
            let name = case["name"].as_str().unwrap();
            let folder = tempfile::tempdir().unwrap();
            let themes = folder.path().join(THEME_PALETTE_DIRECTORY);
            if let Some(file) = case["appearanceFile"].as_str() {
                std::fs::write(folder.path().join(APPEARANCE_FILE), file).unwrap();
            }
            let files = case["themes"].as_object().unwrap();
            let folders = case.get("folders").and_then(Value::as_array);
            if !files.is_empty() || folders.is_some() {
                std::fs::create_dir_all(&themes).unwrap();
                for (file, text) in files {
                    std::fs::write(themes.join(file), text.as_str().unwrap()).unwrap();
                }
                for inner in folders.into_iter().flatten() {
                    std::fs::create_dir(themes.join(inner.as_str().unwrap())).unwrap();
                }
            }
            let supports = case["supports"].as_bool().unwrap();
            let mut service = Appearance::new(folder.path(), supports);
            for (index, recorded) in case["steps"].as_array().unwrap().iter().enumerate() {
                let step = &recorded["step"];
                let mut events = Vec::new();
                match step["op"].as_str().unwrap() {
                    "load" => {
                        if index > 0 {
                            service = Appearance::new(folder.path(), supports);
                        }
                        service.load_blocking();
                    }
                    "set" => {
                        let change = step["change"].as_object().unwrap().clone();
                        events.push(service.set_blocking(&change).unwrap());
                    }
                    "refresh" => events.extend(service.refresh_blocking()),
                    "write" => {
                        std::fs::write(themes.join(step["file"].as_str().unwrap()), step["text"].as_str().unwrap())
                            .unwrap()
                    }
                    "remove" => std::fs::remove_file(themes.join(step["file"].as_str().unwrap())).unwrap(),
                    other => panic!("unknown step {other}"),
                }
                let preference = service.preference_of(&service.state());
                assert!(same(&preference, &recorded["preference"]), "{name}, step {index}: {preference}");
                assert!(same(&json!(events), &recorded["events"]), "{name}, step {index}: events {events:?}");
                let file = std::fs::read_to_string(folder.path().join(APPEARANCE_FILE)).ok();
                assert_eq!(json!(file), recorded["appearanceFile"], "{name}, step {index}: the preference file");
                assert!(same(&folder_files(&themes), &recorded["themes"]), "{name}, step {index}: the palette files");
            }
        }
    }

    #[test]
    fn changes_are_checked_with_the_electron_messages_in_their_order() {
        let error = |input: Value| parse_change(&input).unwrap_err();
        assert_eq!(error(json!(null)), "Appearance is required.");
        assert_eq!(error(json!([])), "Appearance is required.");
        assert_eq!(error(json!({})), "Appearance is required.");
        assert_eq!(error(json!({ "other": 1 })), "Appearance is required.");
        assert_eq!(error(json!({ "appearance": "blue" })), "Appearance is invalid.");
        assert_eq!(error(json!({ "appearance": null })), "Appearance is invalid.");
        assert_eq!(error(json!({ "transparentWindow": "yes" })), "Transparent window must be true or false.");
        assert_eq!(error(json!({ "palette": "Bad" })), "Theme palette is invalid.");
        assert_eq!(error(json!({ "palette": 3 })), "Theme palette is invalid.");
        assert_eq!(error(json!({ "agentRowSize": "huge" })), "Agent row size is invalid.");
        assert_eq!(error(json!({ "chatBackgroundLight": "#ABCDEF" })), "Chat background is invalid.");
        assert_eq!(error(json!({ "chatBackgroundDark": "red" })), "Chat background is invalid.");
        assert_eq!(error(json!({ "interfaceFont": " Inter" })), "Font is invalid.");
        assert_eq!(error(json!({ "codeFont": "a;b" })), "Font is invalid.");
        // The first failed check gives the message: the appearance before the row size, the backgrounds after them.
        assert_eq!(error(json!({ "agentRowSize": "huge", "appearance": "blue" })), "Appearance is invalid.");
        assert_eq!(error(json!({ "codeFont": 1, "chatBackgroundLight": 1 })), "Chat background is invalid.");
        assert_eq!(error(json!({ "codeFont": 1, "agentRowSize": "x" })), "Agent row size is invalid.");
        let change = parse_change(&json!({
            "agentRowSize": "small",
            "palette": null,
            "codeFont": null,
            "appearance": "light",
            "chatBackgroundDark": "#0a0b0c",
            "transparentWindow": true,
            "unknown": 1,
        }))
        .unwrap();
        assert_eq!(
            Value::Object(change).to_string(),
            json!({
                "appearance": "light",
                "transparentWindow": true,
                "palette": null,
                "chatBackgroundDark": "#0a0b0c",
                "codeFont": null,
                "agentRowSize": "small",
            })
            .to_string()
        );
    }

    #[test]
    fn the_checks_follow_the_contract_patterns() {
        assert!(is_palette_id("a") && is_palette_id("0-x") && is_palette_id(&"a".repeat(64)));
        assert!(!is_palette_id("") && !is_palette_id("-a") && !is_palette_id("A") && !is_palette_id(&"a".repeat(65)));
        assert!(!is_palette_id("a_b") && !is_palette_id("é"));
        assert!(is_palette_color("#aBcDeF") && is_palette_color("#11223344"));
        assert!(!is_palette_color("#123") && !is_palette_color("#1234567") && !is_palette_color("123456a"));
        assert!(!is_palette_color("#12345g") && !is_palette_color("#é2345"));
        assert!(is_chat_background("#0a0b0c") && !is_chat_background("#0A0B0C") && !is_chat_background("#0a0b0c0d"));
        assert!(is_font_family("Inter") && is_font_family(&"x".repeat(128)) && is_font_family(&"é".repeat(128)));
        assert!(!is_font_family("") && !is_font_family(&"x".repeat(129)) && !is_font_family("Inter "));
        for bad in ["a\"b", "a\\b", "a;b", "a{b", "a}b", "a<b", "a>b", "a\u{7}b", "a\u{85}b"] {
            assert!(!is_font_family(bad), "{bad:?}");
        }
        // `\u{2028}` is JavaScript white space: no font may start or end with it.
        assert!(!is_font_family("\u{2028}Inter") && is_font_family("In\u{2028}ter"));
        let source = std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../packages/contracts/src/app-appearance.ts"
        ))
        .unwrap();
        for line in [
            "export const APP_APPEARANCES = [\"system\", \"light\", \"dark\"] as const;",
            "export const DEFAULT_APP_APPEARANCE: AppAppearance = \"dark\";",
            "export const DEFAULT_TRANSPARENT_WINDOW = false;",
            "export const AGENT_ROW_SIZES = [\"large\", \"medium\", \"small\"] as const;",
            "export const DEFAULT_AGENT_ROW_SIZE: AgentRowSize = \"medium\";",
            r#"export const APP_FONT_FAMILY_PATTERN = /^[^\p{Cc}"\\;{}<>]{1,128}$/u;"#,
            "export const APP_THEME_PALETTE_ID_PATTERN = /^[a-z0-9][a-z0-9-]{0,63}$/u;",
            "export const APP_THEME_PALETTE_COLOR_PATTERN = /^#[0-9a-fA-F]{6}(?:[0-9a-fA-F]{2})?$/u;",
        ] {
            assert!(source.contains(line), "{line}");
        }
        let colors =
            source.split("export const APP_THEME_PALETTE_COLORS = [").nth(1).unwrap().split(']').next().unwrap();
        let colors: Vec<&str> =
            colors.split(',').map(|item| item.trim().trim_matches('"')).filter(|item| !item.is_empty()).collect();
        assert_eq!(colors, PALETTE_COLORS);
    }

    #[test]
    fn object_keys_keep_the_javascript_order() {
        let map: Map<String, Value> =
            serde_json::from_str(r#"{"b":1,"10":2,"a":3,"2":4,"01":5,"4294967295":6,"0":7}"#).unwrap();
        let keys: Vec<String> = js_key_order(map).keys().cloned().collect();
        assert_eq!(keys, ["0", "2", "10", "b", "a", "01", "4294967295"]);
    }

    #[test]
    fn markers_of_the_wrong_shape_are_read_as_empty() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("marker.json");
        for (text, seeded, written) in [
            ("[\"a\",\"a\"]", vec!["a", "a"], json!({})),
            ("[1]", vec![], json!({})),
            ("{\"a\":\"x\"}", vec![], json!({ "a": "x" })),
            ("{\"a\":1}", vec![], json!({})),
            ("[\"x\"]", vec!["x"], json!({})),
            ("{", vec![], json!({})),
        ] {
            std::fs::write(&path, text).unwrap();
            assert_eq!(read_seeded(&path), seeded, "{text}");
            assert_eq!(Value::Object(read_written(&path)), written, "{text}");
        }
        assert!(read_seeded(&folder.path().join("missing")).is_empty());
    }

    #[tokio::test]
    async fn a_change_of_the_palette_folder_is_read_again() {
        let folder = tempfile::tempdir().unwrap();
        let service = Arc::new(Appearance::new(folder.path(), true));
        service.follow(Arc::default()).await;
        assert_eq!(service.preference().await["palettes"].as_array().unwrap().len(), 7);
        let file = json!({ "name": "Mine", "appearance": "light", "colors": {
            "canvas": "#101010", "frame": "#202020", "sidebar": "#303030", "surface": "#404040", "text": "#fafafa",
            "textMuted": "#a0a0a0", "border": "#505050", "accent": "#3366ff", "accentForeground": "#ffffff",
            "success": "#00aa00", "warning": "#ffaa00", "danger": "#ff0000" } });
        std::fs::write(folder.path().join(THEME_PALETTE_DIRECTORY).join("mine.json"), file.to_string()).unwrap();
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(10);
        loop {
            let palettes = service.preference().await["palettes"].as_array().unwrap().len();
            if palettes == 8 {
                break;
            }
            assert!(tokio::time::Instant::now() < deadline, "the new palette file was not read");
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        service.stop();
        assert!(service.watch.lock().unwrap().is_none());
    }
}
