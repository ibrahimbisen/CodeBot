use super::file::Storage;
use crate::js;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

pub const UNSAVED_FOLDER: &str = "live-page-unsaved";

#[derive(Debug, Clone, PartialEq)]
pub enum Unsaved {
    Doc(String),
    App { base: Storage, page: Storage },
}

#[derive(Debug, Clone, PartialEq)]
pub enum Rest {
    Saved,
    Unsaved(Unsaved),
    Unknown,
}

fn pairs(storage: &Storage) -> Value {
    Value::Array(storage.iter().map(|(name, item)| json!([name, item])).collect())
}

fn storage(value: &Value) -> Option<Storage> {
    let pair = |pair: &Value| Some((pair.get(0)?.as_str()?.to_owned(), pair.get(1)?.as_str()?.to_owned()));
    value.as_array()?.iter().map(pair).collect()
}

impl Unsaved {
    fn json(&self) -> Value {
        let saved_at = js::now_ms();
        match self {
            Self::Doc(text) => json!({ "version": 1, "savedAt": saved_at, "kind": "doc", "text": text }),
            Self::App { base, page } => {
                json!({ "version": 1, "savedAt": saved_at, "kind": "app", "base": pairs(base), "page": pairs(page) })
            }
        }
    }

    fn decode(value: &Value) -> Option<(i64, Self)> {
        if value["version"].as_i64() != Some(1) {
            return None;
        }
        let unsaved = match value["kind"].as_str()? {
            "doc" => Self::Doc(value["text"].as_str()?.to_owned()),
            "app" => Self::App { base: storage(&value["base"])?, page: storage(&value["page"])? },
            _ => return None,
        };
        Some((value["savedAt"].as_i64()?, unsaved))
    }
}

pub fn write(folder: &Path, key: &str, unsaved: &Unsaved) -> std::io::Result<PathBuf> {
    let path = folder.join(format!("{key}-{}.json", uuid::Uuid::new_v4()));
    codebot_services::fsutil::write_atomically(&path, &unsaved.json().to_string(), true)?;
    Ok(path)
}

pub fn read(folder: &Path, key: &str) -> Vec<(PathBuf, Unsaved)> {
    let Ok(entries) = std::fs::read_dir(folder) else { return Vec::new() };
    let start = format!("{key}-");
    let mut found: Vec<(i64, PathBuf, Unsaved)> = entries
        .flatten()
        .filter(|entry| entry.file_name().to_str().is_some_and(|name| name.starts_with(&start) && name.ends_with(".json")))
        .filter_map(|entry| {
            let path = entry.path();
            let value: Value = serde_json::from_slice(&std::fs::read(&path).ok()?).ok()?;
            let (saved_at, unsaved) = Unsaved::decode(&value)?;
            Some((saved_at, path, unsaved))
        })
        .collect();
    found.sort_by_key(|(saved_at, _, _)| *saved_at);
    found.into_iter().map(|(_, path, unsaved)| (path, unsaved)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unsaved_changes_are_read_back_for_their_page_only() {
        let folder = tempfile::tempdir().unwrap();
        let place = folder.path().join(UNSAVED_FOLDER);
        assert!(read(&place, "a").is_empty());
        let one: Storage = [("k".to_owned(), "1".to_owned())].into_iter().collect();
        let app = Unsaved::App { base: Storage::new(), page: one };
        let path = write(&place, "a", &app).unwrap();
        write(&place, "b", &Unsaved::Doc("text".into())).unwrap();
        std::fs::write(place.join("a-half.json"), "{").unwrap();
        assert_eq!(read(&place, "a"), [(path, app)]);
        assert_eq!(read(&place, "b").len(), 1);
    }
}
