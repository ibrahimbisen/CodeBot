use crate::js;
use crate::live::unsaved::UNSAVED_FOLDER;
use indexmap::IndexMap;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

const MAX_PAGE_BYTES: usize = 1_000_000;
const MAX_TOTAL_BYTES: usize = 20_000_000;
const MAX_FILE_CHARS: usize = 130_000_000;
const SAVE_DELAY: Duration = Duration::from_millis(500);

pub type Storage = IndexMap<String, String>;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Account {
    pub server_url: String,
    pub user_id: String,
}

#[derive(Clone)]
struct SavedPage {
    saved_at: f64,
    values: Storage,
    bytes: usize,
}

#[derive(Default)]
struct State {
    pages: IndexMap<String, SavedPage>,
    dirty: bool,
    scheduled: bool,
}

pub struct LocalKeys {
    path: PathBuf,
    state: Mutex<State>,
    unread: AtomicBool,
    writing: tokio::sync::Mutex<()>,
}

fn page_key(account: &Account, path: &str) -> String {
    let text = Value::from(vec![account.server_url.clone(), account.user_id.clone(), path.to_owned()]).to_string();
    hex::encode(Sha256::digest(text.as_bytes()))
}

pub fn storage_bytes(values: &Storage) -> usize {
    values.iter().map(|(key, value)| key.len() + value.len()).sum()
}

fn decode(value: &Value) -> Option<Vec<(String, f64, Storage)>> {
    if value.get("version").and_then(Value::as_f64) != Some(1.0) {
        return None;
    }
    let mut pages = Vec::new();
    for page in value.get("pages")?.as_array()? {
        let key = page.get("key")?.as_str().filter(|key| !key.is_empty())?;
        let saved_at = page.get("savedAt")?.as_f64()?;
        let mut values = Storage::new();
        for pair in page.get("values")?.as_array()? {
            let [name, item] = pair.as_array()?.as_slice() else { return None };
            values.insert(name.as_str()?.to_owned(), item.as_str()?.to_owned());
        }
        pages.push((key.to_owned(), saved_at, values));
    }
    Some(pages)
}

fn number(value: f64) -> Value {
    if value.fract() == 0.0 && value.abs() < 9_007_199_254_740_992.0 {
        Value::from(value as i64)
    } else {
        json!(value)
    }
}

impl LocalKeys {
    pub fn new(path: PathBuf) -> Arc<Self> {
        Arc::new(Self { path, state: Mutex::new(State::default()), unread: AtomicBool::new(false), writing: tokio::sync::Mutex::new(()) })
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(crate) fn unsaved_place(&self, account: &Account, path: &str) -> (PathBuf, String) {
        (self.path.with_file_name(UNSAVED_FOLDER), page_key(account, path))
    }

    pub async fn load(&self) {
        self.unread.store(true, Ordering::SeqCst);
        let source = match tokio::fs::read(&self.path).await {
            Ok(bytes) => String::from_utf8_lossy(&bytes).into_owned(),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                self.unread.store(false, Ordering::SeqCst);
                return;
            }
            Err(error) => {
                tracing::warn!(cause = %error, "The live page file could not be read.");
                return;
            }
        };
        if js::length(&source) > MAX_FILE_CHARS {
            tracing::warn!("The live page file could not be read.");
            return;
        }
        let Some(pages) = serde_json::from_str::<Value>(&source).ok().as_ref().and_then(decode) else {
            tracing::warn!("The live page file could not be read.");
            return;
        };
        let mut state = self.lock();
        for (key, saved_at, values) in pages {
            let bytes = storage_bytes(&values);
            state.pages.entry(key).or_insert(SavedPage { saved_at, values, bytes });
        }
        drop_oldest(&mut state.pages);
        self.unread.store(false, Ordering::SeqCst);
    }

    async fn keep_what_did_not_read(&self) -> bool {
        if !self.unread.load(Ordering::SeqCst) {
            return true;
        }
        self.load().await;
        if self.unread.load(Ordering::SeqCst) {
            let mut kept = self.path.as_os_str().to_owned();
            kept.push(format!(".corrupt-{}", js::now_ms() as u64));
            if let Err(error) = tokio::fs::copy(&self.path, &kept).await {
                tracing::warn!(cause = %error, "The live page file could not be kept.");
                return false;
            }
            self.unread.store(false, Ordering::SeqCst);
        }
        true
    }

    pub fn read(&self, account: &Account, path: &str) -> Storage {
        self.lock().pages.get(&page_key(account, path)).map(|page| page.values.clone()).unwrap_or_default()
    }

    pub fn save(self: &Arc<Self>, account: &Account, path: &str, values: Storage) {
        let bytes = storage_bytes(&values);
        if bytes >= MAX_PAGE_BYTES {
            return;
        }
        {
            let mut state = self.lock();
            state.pages.insert(page_key(account, path), SavedPage { saved_at: js::now_ms() as f64, values, bytes });
            drop_oldest(&mut state.pages);
            state.dirty = true;
            if state.scheduled {
                return;
            }
            state.scheduled = true;
        }
        let keys = Arc::clone(self);
        if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            runtime.spawn(async move {
                tokio::time::sleep(SAVE_DELAY).await;
                keys.flush().await;
            });
        }
    }

    pub async fn flush(&self) {
        let keys = self.writing.lock().await;
        if !self.lock().dirty {
            self.lock().scheduled = false;
            return;
        }
        if !self.keep_what_did_not_read().await {
            self.lock().scheduled = false;
            return;
        }
        let pages: Vec<Value> = {
            let mut state = self.lock();
            state.scheduled = false;
            if !state.dirty {
                return;
            }
            state.dirty = false;
            state
                .pages
                .iter()
                .map(|(key, page)| {
                    let values: Vec<Value> = page.values.iter().map(|(name, item)| json!([name, item])).collect();
                    json!({ "key": key, "savedAt": number(page.saved_at), "values": values })
                })
                .collect()
        };
        let content = format!("{}\n", json!({ "version": 1, "pages": pages }));
        let path = self.path.clone();
        let written =
            tokio::task::spawn_blocking(move || codebot_services::fsutil::write_atomically(&path, &content, true)).await;
        if !matches!(written, Ok(Ok(()))) {
            tracing::warn!("The live page file could not be saved.");
        }
        drop(keys);
    }
}

fn drop_oldest(pages: &mut IndexMap<String, SavedPage>) {
    let mut total: usize = pages.values().map(|page| page.bytes).sum();
    if total <= MAX_TOTAL_BYTES {
        return;
    }
    let mut oldest: Vec<(String, f64, usize)> =
        pages.iter().map(|(key, page)| (key.clone(), page.saved_at, page.bytes)).collect();
    oldest.sort_by(|left, right| left.1.partial_cmp(&right.1).unwrap_or(std::cmp::Ordering::Equal));
    for (key, _, bytes) in oldest {
        if total <= MAX_TOTAL_BYTES {
            return;
        }
        pages.shift_remove(&key);
        total -= bytes;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn account() -> Account {
        Account { server_url: "https://cloud.example".into(), user_id: "ana".into() }
    }

    #[test]
    fn the_page_key_is_the_hash_of_the_json_triple() {
        let expected = hex::encode(Sha256::digest(br#"["https://cloud.example","ana","/a.live"]"#));
        assert_eq!(page_key(&account(), "/a.live"), expected);
    }

    #[tokio::test]
    async fn saved_values_are_written_and_read_back() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("keys.json");
        let keys = LocalKeys::new(path.clone());
        keys.load().await;
        let values: Storage = [("a".to_owned(), "1".to_owned())].into_iter().collect();
        keys.save(&account(), "/a.live", values.clone());
        keys.flush().await;
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.ends_with("]]}]}\n"), "{text}");
        assert!(text.starts_with(r#"{"version":1,"pages":[{"key":""#), "{text}");
        let again = LocalKeys::new(path);
        again.load().await;
        assert_eq!(again.read(&account(), "/a.live"), values);
        assert!(again.read(&account(), "/b.live").is_empty());
    }

    #[tokio::test]
    async fn a_file_that_did_not_read_is_kept_before_the_first_write() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("keys.json");
        std::fs::write(&path, "{half").unwrap();
        let keys = LocalKeys::new(path.clone());
        keys.load().await;
        let values: Storage = [("a".to_owned(), "1".to_owned())].into_iter().collect();
        keys.save(&account(), "/a.live", values.clone());
        keys.flush().await;
        let kept: Vec<PathBuf> = std::fs::read_dir(folder.path())
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .filter(|path| path.to_string_lossy().contains(".corrupt-"))
            .collect();
        assert_eq!(kept.len(), 1);
        assert_eq!(std::fs::read_to_string(&kept[0]).unwrap(), "{half");
        let again = LocalKeys::new(path);
        again.load().await;
        assert_eq!(again.read(&account(), "/a.live"), values);
    }

    #[tokio::test]
    async fn pages_that_can_be_read_later_are_not_lost() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("keys.json");
        std::fs::create_dir(&path).unwrap();
        let keys = LocalKeys::new(path.clone());
        keys.load().await;
        std::fs::remove_dir(&path).unwrap();
        let old = page_key(&account(), "/old.live");
        std::fs::write(&path, json!({ "version": 1, "pages": [{ "key": old, "savedAt": 1, "values": [["b", "2"]] }] }).to_string()).unwrap();
        keys.save(&account(), "/a.live", [("a".to_owned(), "1".to_owned())].into_iter().collect());
        keys.flush().await;
        let again = LocalKeys::new(path);
        again.load().await;
        assert_eq!(again.read(&account(), "/old.live").get("b").map(String::as_str), Some("2"));
        assert_eq!(again.read(&account(), "/a.live").get("a").map(String::as_str), Some("1"));
    }

    #[test]
    fn the_oldest_pages_go_first_past_the_limit() {
        let mut pages = IndexMap::new();
        for (key, saved_at) in [("b", 2.0), ("a", 1.0), ("c", 3.0)] {
            pages.insert(key.to_owned(), SavedPage { saved_at, values: Storage::new(), bytes: 8_000_000 });
        }
        drop_oldest(&mut pages);
        assert_eq!(pages.keys().cloned().collect::<Vec<_>>(), ["b", "c"]);
    }
}
