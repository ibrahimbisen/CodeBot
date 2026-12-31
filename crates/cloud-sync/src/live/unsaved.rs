use super::file::{LIVE_STORAGE_MAX_BYTES, Storage, live_storage_size, merge_live_storage, same_but_for_order};
use crate::js;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

pub const UNSAVED_FOLDER: &str = "live-page-unsaved";
pub const SET_ASIDE_SUFFIX: &str = ".kept";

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

#[derive(Debug, Clone, PartialEq)]
pub struct Kept {
    pub path: PathBuf,
    pub document: String,
    pub unsaved: Unsaved,
}

pub fn merge_kept(server: &Storage, kept: &[(Storage, Storage)]) -> (Storage, Vec<bool>) {
    let mut now = server.clone();
    let mut lost = Vec::new();
    for (base, page) in kept {
        let merged = merge_live_storage(base, &now, page);
        lost.push(!same_but_for_order(&merge_live_storage(base, page, &now), &merged));
        now = merged;
    }
    if live_storage_size(&now) > LIVE_STORAGE_MAX_BYTES {
        return (server.clone(), vec![true; kept.len()]);
    }
    (now, lost)
}

pub fn set_aside(path: &Path) -> std::io::Result<()> {
    let mut target = path.as_os_str().to_owned();
    target.push(SET_ASIDE_SUFFIX);
    std::fs::rename(path, target)
}

fn pairs(storage: &Storage) -> Value {
    Value::Array(storage.iter().map(|(name, item)| json!([name, item])).collect())
}

fn storage(value: &Value) -> Option<Storage> {
    let pair = |pair: &Value| Some((pair.get(0)?.as_str()?.to_owned(), pair.get(1)?.as_str()?.to_owned()));
    value.as_array()?.iter().map(pair).collect()
}

impl Unsaved {
    fn json(&self, document: &str) -> Value {
        let saved_at = js::now_ms();
        match self {
            Self::Doc(text) => json!({ "version": 1, "savedAt": saved_at, "document": document, "kind": "doc", "text": text }),
            Self::App { base, page } => {
                json!({ "version": 1, "savedAt": saved_at, "document": document, "kind": "app", "base": pairs(base), "page": pairs(page) })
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

pub fn write(folder: &Path, key: &str, document: &str, unsaved: &Unsaved) -> std::io::Result<PathBuf> {
    let path = folder.join(format!("{key}-{}.json", uuid::Uuid::new_v4()));
    codebot_services::fsutil::write_atomically(&path, &unsaved.json(document).to_string(), true)?;
    Ok(path)
}

pub fn read(folder: &Path, key: &str) -> Vec<Kept> {
    let Ok(entries) = std::fs::read_dir(folder) else { return Vec::new() };
    let start = format!("{key}-");
    let mut found: Vec<(i64, Kept)> = entries
        .flatten()
        .filter(|entry| entry.file_name().to_str().is_some_and(|name| name.starts_with(&start) && name.ends_with(".json")))
        .filter_map(|entry| {
            let path = entry.path();
            let value: Value = serde_json::from_slice(&std::fs::read(&path).ok()?).ok()?;
            let (saved_at, unsaved) = Unsaved::decode(&value)?;
            Some((saved_at, Kept { path, document: value["document"].as_str().unwrap_or_default().to_owned(), unsaved }))
        })
        .collect();
    found.sort_by_key(|(saved_at, _)| *saved_at);
    found.into_iter().map(|(_, kept)| kept).collect()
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
        let path = write(&place, "a", "7", &app).unwrap();
        write(&place, "b", "8", &Unsaved::Doc("text".into())).unwrap();
        std::fs::write(place.join("a-half.json"), "{").unwrap();
        assert_eq!(read(&place, "a"), [Kept { path: path.clone(), document: "7".into(), unsaved: app }]);
        assert_eq!(read(&place, "b").len(), 1);
        set_aside(&path).unwrap();
        assert!(read(&place, "a").is_empty());
        assert!(place.join(format!("{}{SET_ASIDE_SUFFIX}", path.file_name().unwrap().to_str().unwrap())).is_file());
    }

    fn one(name: &str, value: &str) -> Storage {
        [(name.to_owned(), value.to_owned())].into_iter().collect()
    }

    #[test]
    fn the_newer_text_on_the_server_wins_and_the_edit_counts_as_lost() {
        let edit = (one("note", "old"), one("note", "mine"));
        assert_eq!(merge_kept(&one("note", "theirs"), std::slice::from_ref(&edit)), (one("note", "theirs"), vec![true]));
        assert_eq!(merge_kept(&one("note", "old"), std::slice::from_ref(&edit)), (one("note", "mine"), vec![false]));
        assert_eq!(merge_kept(&one("note", "mine"), std::slice::from_ref(&edit)), (one("note", "mine"), vec![false]));
        let field = (one("form", r#"{"a":"1","b":"1"}"#), one("form", r#"{"a":"2","b":"1"}"#));
        let (page, lost) = merge_kept(&one("form", r#"{"a":"1","b":"3"}"#), std::slice::from_ref(&field));
        assert_eq!((serde_json::from_str::<Value>(&page["form"]).unwrap(), lost), (json!({ "a": "2", "b": "3" }), vec![false]));
        let (page, lost) = merge_kept(&one("form", r#"{"a":"9","b":"3"}"#), &[field]);
        assert_eq!((serde_json::from_str::<Value>(&page["form"]).unwrap(), lost), (json!({ "a": "9", "b": "3" }), vec![true]));
        let list = (one("list", "[1]"), one("list", "[1,2]"));
        let (page, lost) = merge_kept(&one("list", "[1,3]"), &[list]);
        let mut items = serde_json::from_str::<Vec<i64>>(&page["list"]).unwrap();
        items.sort_unstable();
        assert_eq!((items, lost), (vec![1, 2, 3], vec![false]));
    }

    #[test]
    fn an_edit_that_makes_the_page_too_large_is_lost() {
        let server = one("note", "old");
        let edit = (server.clone(), one("note", &"x".repeat(LIVE_STORAGE_MAX_BYTES + 1)));
        assert_eq!(merge_kept(&server, &[edit]), (server, vec![true]));
    }
}
