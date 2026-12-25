//! One preference file, kept as a `PreferenceStore` of src/main/preference-file.ts keeps it (the classes of the host
//! settings that do not use `PreferenceStore` follow the same rules): the file is read at the first use and then kept;
//! a missing file and a file that is not JSON keep the default, content that the decoder refuses keeps the default, and
//! every other read error is the error of the call (the Electron app stops its start then; here the next call reads
//! again). A change writes `{version: 1, ...value}` and a line end atomically, one write at a time, and the kept value
//! changes only after the write. The calls block: run them on a blocking thread.
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

use serde_json::{Map, Value};

use crate::fail::Outcome;
use crate::files::{self, Text};

/// One kind of preference file.
pub struct Kind {
    pub file: &'static str,
    pub default: fn() -> Value,
    /// The kept value of a parsed file, or `None` for the default.
    pub decode: fn(&Value) -> Option<Value>,
}

pub type ChangeListener = Arc<dyn Fn(&Value, &Value) + Send + Sync>;

pub struct Store {
    kind: &'static Kind,
    path: PathBuf,
    kept: Mutex<Option<Value>>,
    writes: Mutex<()>,
    listeners: Mutex<Vec<ChangeListener>>,
}

/// `{ version: 1, ...value }` and a line end.
pub fn file_text(value: &Value) -> String {
    let mut file = Map::new();
    file.insert("version".into(), Value::from(1));
    if let Some(fields) = value.as_object() {
        for (key, field) in fields {
            file.insert(key.clone(), field.clone());
        }
    }
    format!("{}\n", codebot_services::js::stringify(&Value::Object(file)))
}

/// `JSON.parse` of the text of a file: `None` for a `SyntaxError` (a lone surrogate escape is read as JS reads it).
pub fn parse(text: &str) -> Option<Value> {
    codebot_bridge::line_json::parse_value(text.as_bytes()).ok().map(crate::values::js_order)
}

impl Store {
    pub fn new(kind: &'static Kind, folder: &Path) -> Self {
        Self {
            kind,
            path: folder.join(kind.file),
            kept: Mutex::new(None),
            writes: Mutex::new(()),
            listeners: Mutex::default(),
        }
    }

    pub fn on_change(&self, listener: ChangeListener) {
        self.listeners.lock().unwrap_or_else(PoisonError::into_inner).push(listener);
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn kind(&self) -> &'static Kind {
        self.kind
    }

    /// `get()`: the kept value (the first call reads the file).
    pub fn get(&self) -> Outcome<Value> {
        let mut slot = self.kept.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(value) = slot.as_ref() {
            return Ok(value.clone());
        }
        let default = (self.kind.default)();
        let value = match files::read_text(&self.path) {
            Text::Missing => default,
            Text::Failed(failure) => return Err(failure),
            Text::Read(text) => match parse(&text) {
                Some(parsed) => (self.kind.decode)(&parsed).unwrap_or(default),
                None => default,
            },
        };
        *slot = Some(value.clone());
        Ok(value)
    }

    /// `update(change)`: the change of the kept value is written, then kept; gives the kept value. `change` sees the
    /// kept value after every earlier write.
    pub fn update(&self, change: impl FnOnce(Value) -> Value) -> Outcome<Value> {
        self.write(change).map(|(_, value)| value)
    }

    /// `set(value)`.
    pub fn set(&self, value: Value) -> Outcome<Value> {
        self.update(|_| value)
    }

    /// `set(value)` with the kept value before the write (for the `changed` callbacks).
    pub fn replace(&self, value: Value) -> Outcome<(Value, Value)> {
        self.write(|_| value)
    }

    fn write(&self, change: impl FnOnce(Value) -> Value) -> Outcome<(Value, Value)> {
        let (before, value) = {
            let _one_at_a_time = self.writes.lock().unwrap_or_else(PoisonError::into_inner);
            let before = self.get()?;
            let value = change(before.clone());
            files::write_atomically(&self.path, file_text(&value).as_bytes())?;
            *self.kept.lock().unwrap_or_else(PoisonError::into_inner) = Some(value.clone());
            (before, value)
        };
        let listeners = self.listeners.lock().unwrap_or_else(PoisonError::into_inner).clone();
        for listener in listeners {
            listener(&before, &value);
        }
        Ok((before, value))
    }
}
