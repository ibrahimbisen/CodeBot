//! The sharing file of this computer (`codebot-host-borrow-v1.json`, `HostBorrowFile` of `host-borrow-service.ts`) and
//! its `PreferenceStore` (`src/main/preference-file.ts`): read once at the start, written whole and atomically
//! (`{"version":1,...}` and a new line), one write at a time.
use super::contract::{self, Settings};
use crate::error::{Failure, Outcome};
use crate::js;
use serde_json::{Map, Value, json};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, PoisonError};

/// `HOST_BORROW_PREFERENCE_FILE`.
pub const HOST_BORROW_PREFERENCE_FILE: &str = "codebot-host-borrow-v1.json";

/// `HostBorrowFile`. The maps keep the key order of the JavaScript objects ([`js::set_key`]).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct HostBorrowFile {
    pub settings: Settings,
    pub rule_chosen: bool,
    /// Account id to member id.
    pub owners: Map<String, Value>,
    /// Member id to provider to `{ enabled, rule }`.
    pub pools: Map<String, Value>,
    /// Provider to rule.
    pub host_rules: Map<String, Value>,
}

impl HostBorrowFile {
    /// The file's JSON: `{ version: 1, ...value }`.
    pub fn to_value(&self) -> Value {
        json!({
            "version": 1,
            "settings": self.settings.to_value(),
            "ruleChosen": self.rule_chosen,
            "owners": self.owners,
            "pools": self.pools,
            "hostRules": self.host_rules,
        })
    }

    /// `writeJsonFileAtomically`'s text: `JSON.stringify(value)` and a new line.
    pub fn text(&self) -> String {
        format!("{}\n", js::stringify(&self.to_value()))
    }

    /// The pool setting of a member for a provider (`pools[memberId]?.[provider]`).
    pub fn pool(&self, member_id: &str, provider: &str) -> Option<&Map<String, Value>> {
        self.pools.get(member_id)?.as_object()?.get(provider)?.as_object()
    }
}

/// A key that an assignment to a JavaScript object cannot add as its own property (it sets the prototype).
fn assignable(key: &str) -> bool {
    key != "__proto__"
}

/// `decodeOwners`.
fn decode_owners(value: Option<&Value>) -> Map<String, Value> {
    let mut owners = Map::new();
    if let Some(record) = value.and_then(Value::as_object) {
        for (account_id, member_id) in record {
            if contract::is_claimed_account_id(account_id)
                && let Some(member_id) = member_id.as_str().filter(|id| !id.is_empty())
            {
                js::set_key(&mut owners, account_id, Value::String(member_id.to_string()));
            }
        }
    }
    owners
}

/// `decodeRule`: an invalid rule is `null`.
fn decode_rule(value: Option<&Value>) -> Value {
    contract::decode_rule(value).unwrap_or(Value::Null)
}

/// `decodePools`.
fn decode_pools(value: Option<&Value>) -> Map<String, Value> {
    let mut pools = Map::new();
    let Some(record) = value.and_then(Value::as_object) else { return pools };
    for (member_id, providers) in record {
        let Some(providers) = providers.as_object() else { continue };
        let mut own = Map::new();
        for (provider, setting) in providers {
            if let Some(enabled) = setting.as_object().and_then(|setting| setting.get("enabled")).and_then(Value::as_bool)
                && assignable(provider)
            {
                let rule = decode_rule(setting.get("rule"));
                js::set_key(&mut own, provider, json!({ "enabled": enabled, "rule": rule }));
            }
        }
        if assignable(member_id) {
            js::set_key(&mut pools, member_id, Value::Object(own));
        }
    }
    pools
}

/// `decodeHostRules`.
fn decode_host_rules(value: Option<&Value>) -> Map<String, Value> {
    let mut rules = Map::new();
    if let Some(record) = value.and_then(Value::as_object) {
        for (provider, rule) in record {
            let decoded = decode_rule(Some(rule));
            if !decoded.is_null() && assignable(provider) {
                js::set_key(&mut rules, provider, decoded);
            }
        }
    }
    rules
}

/// `decodeHostBorrowFile(parsed)`: `None` for a file of another version.
pub fn decode_file(parsed: &Value) -> Option<HostBorrowFile> {
    let record = parsed.as_object()?;
    if record.get("version").and_then(Value::as_f64) != Some(1.0) {
        return None;
    }
    Some(HostBorrowFile {
        settings: record.get("settings").and_then(|value| contract::decode_settings(value).ok()).unwrap_or_default(),
        rule_chosen: record.get("ruleChosen") == Some(&Value::Bool(true)),
        owners: decode_owners(record.get("owners")),
        pools: decode_pools(record.get("pools")),
        host_rules: decode_host_rules(record.get("hostRules")),
    })
}

/// `PreferenceStore<HostBorrowFile>`.
pub struct Store {
    path: PathBuf,
    value: Mutex<HostBorrowFile>,
    writes: tokio::sync::Mutex<()>,
    unreadable: AtomicBool,
}

impl Store {
    pub fn new(path: PathBuf) -> Self {
        Self { path, value: Mutex::new(HostBorrowFile::default()), writes: tokio::sync::Mutex::new(()), unreadable: AtomicBool::new(false) }
    }

    pub fn path(&self) -> &PathBuf {
        &self.path
    }

    pub fn readable(&self) -> bool {
        !self.unreadable.load(Ordering::SeqCst)
    }

    pub fn load(&self) -> Outcome<()> {
        self.unreadable.store(false, Ordering::SeqCst);
        let bytes = match std::fs::read(&self.path) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(error) => {
                self.unreadable.store(true, Ordering::SeqCst);
                return Err(crate::store::io_failure(&error));
            }
        };
        // `readFile(path, "utf8")` puts U+FFFD for bytes that are not UTF-8.
        let text = String::from_utf8_lossy(&bytes);
        match js::parse(&text).and_then(|parsed| decode_file(&parsed)) {
            Some(file) => *self.value.lock().unwrap_or_else(PoisonError::into_inner) = file,
            None => {
                self.unreadable.store(true, Ordering::SeqCst);
                tracing::error!("The sharing file of this computer is damaged. It stays as it is.");
            }
        }
        Ok(())
    }

    /// `get()`.
    pub fn get(&self) -> HostBorrowFile {
        self.value.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    /// `update(change)`: one write at a time; `change` sees the value of the last finished write; the value changes
    /// only when the file was written. Gives the new value.
    pub async fn update(&self, change: impl FnOnce(HostBorrowFile) -> HostBorrowFile) -> Outcome<HostBorrowFile> {
        let _permit = self.writes.lock().await;
        if !self.readable() {
            return Err(Failure::plain(crate::texts::text("error.host.borrowOwnersUnknown")));
        }
        let next = change(self.get());
        let path = self.path.clone();
        let text = next.text();
        tokio::task::spawn_blocking(move || codebot_services::fsutil::write_atomically(&path, &text, false))
            .await
            .map_err(|error| Failure::plain(error.to_string()))?
            .map_err(|error| crate::store::io_failure(&error))?;
        *self.value.lock().unwrap_or_else(PoisonError::into_inner) = next.clone();
        Ok(next)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_file_that_cannot_be_read_stays_as_it_is() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join(HOST_BORROW_PREFERENCE_FILE);
        for damaged in ["{\"version\":1,\"owners\":{", "{\"version\":2}", ""] {
            std::fs::write(&path, damaged).unwrap();
            let store = Store::new(path.clone());
            store.load().unwrap();
            assert!(!store.readable());
            assert!(store.update(|file| file).await.is_err());
            assert_eq!(std::fs::read_to_string(&path).unwrap(), damaged);
        }
        std::fs::remove_file(&path).unwrap();
        let store = Store::new(path.clone());
        store.load().unwrap();
        assert!(store.readable() && store.update(|file| file).await.is_ok());
    }

    #[test]
    fn a_file_keeps_only_valid_entries_in_javascript_key_order() {
        let parsed = js::parse(
            r#"{"version":1,"settings":{"mode":"always","idleMinutes":3,"hours":null,"fallback":["m1"]},"ruleChosen":true,
            "owners":{"a0123456789abcdef":"m1","bad":"m2","a1111111111111111":""},
            "pools":{"m2":{"codex":{"enabled":true,"rule":{"minLeftPercent":0,"resetWithinHours":3}},"x":{"enabled":"no"}},"1":{}},
            "hostRules":{"claude":{"minLeftPercent":10,"resetWithinHours":3},"codex":null}}"#,
        )
        .unwrap();
        let file = decode_file(&parsed).unwrap();
        assert_eq!(
            file.text(),
            "{\"version\":1,\"settings\":{\"mode\":\"always\",\"idleMinutes\":3,\"hours\":null,\"fallback\":[\"m1\"]},\
             \"ruleChosen\":true,\"owners\":{\"a0123456789abcdef\":\"m1\"},\"pools\":{\"1\":{},\"m2\":{\"codex\":\
             {\"enabled\":true,\"rule\":null}}},\"hostRules\":{\"claude\":{\"minLeftPercent\":10,\"resetWithinHours\":3}}}\n"
        );
        assert!(decode_file(&json!({"version": 2})).is_none());
        let defaults = decode_file(&json!({"version": 1, "settings": {"mode": "x"}})).unwrap();
        assert_eq!(defaults, HostBorrowFile::default());
    }
}
