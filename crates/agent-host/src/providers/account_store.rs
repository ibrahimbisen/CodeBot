use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, PoisonError};

pub const MAX_PROVIDER_ACCOUNTS: usize = 20;
pub const PROVIDER_ACCOUNT_LABEL_MAX_LENGTH: usize = 60;
pub const DEFAULT_ACCOUNT: &str = "default";
pub const STORE_FILE: &str = "codebot-provider-accounts-v1.json";
pub const HOMES_FOLDER: &str = "provider-accounts";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoredAccount {
    pub id: String,
    pub provider: String,
    pub label: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccountPool {
    #[serde(rename = "leftOut")]
    pub left_out: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct AccountsFile {
    version: u8,
    accounts: Vec<StoredAccount>,
    #[serde(rename = "defaultLabels")]
    default_labels: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pools: Option<BTreeMap<String, AccountPool>>,
    #[serde(rename = "liveVoiceAccount", default, skip_serializing_if = "Option::is_none")]
    live_voice_account: Option<String>,
}

impl Default for AccountsFile {
    fn default() -> Self {
        Self { version: 1, accounts: Vec::new(), default_labels: BTreeMap::new(), pools: None, live_voice_account: None }
    }
}

pub fn is_added_account_id(value: &str) -> bool {
    value.len() == 17
        && value.starts_with('a')
        && value[1..].bytes().all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

pub fn is_pool_account_id(value: &str) -> bool {
    value == DEFAULT_ACCOUNT || is_added_account_id(value)
}

fn label_fits(label: &str) -> bool {
    label.chars().count() <= PROVIDER_ACCOUNT_LABEL_MAX_LENGTH
}

fn valid(file: &AccountsFile) -> bool {
    file.version == 1
        && file.accounts.iter().all(|account| {
            is_added_account_id(&account.id)
                && account.provider != "acp"
                && super::drivers::is_agent_provider(&account.provider)
                && account.label.as_deref().is_none_or(label_fits)
        })
        && file.default_labels.values().all(|label| label_fits(label))
        && file.pools.as_ref().is_none_or(|pools| {
            pools.values().all(|pool| {
                pool.left_out.len() <= MAX_PROVIDER_ACCOUNTS && pool.left_out.iter().all(|id| is_pool_account_id(id))
            })
        })
        && file.live_voice_account.as_deref().is_none_or(is_pool_account_id)
}

pub struct AccountStore {
    path: PathBuf,
    root: PathBuf,
    file: Mutex<AccountsFile>,
    read_only: bool,
}

fn new_account_id() -> String {
    let bytes = uuid::Uuid::new_v4();
    let hex: String = bytes.as_bytes()[..8].iter().map(|byte| format!("{byte:02x}")).collect();
    format!("a{hex}")
}

impl AccountStore {
    pub fn load(user_data: &Path) -> Self {
        let path = user_data.join(STORE_FILE);
        let root = user_data.join(HOMES_FOLDER);
        let (file, read_only) = match std::fs::read_to_string(&path) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => (AccountsFile::default(), false),
            Err(_) => (AccountsFile::default(), true),
            Ok(text) => match serde_json::from_str::<AccountsFile>(&text) {
                Ok(file) if valid(&file) => (file, false),
                _ => (AccountsFile::default(), true),
            },
        };
        Self { path, root, file: Mutex::new(file), read_only }
    }

    fn file(&self) -> MutexGuard<'_, AccountsFile> {
        self.file.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn list(&self, provider: Option<&str>) -> Vec<StoredAccount> {
        self.file().accounts.iter().filter(|account| provider.is_none_or(|provider| account.provider == provider)).cloned().collect()
    }

    pub fn get(&self, provider: &str, account_id: &str) -> Option<StoredAccount> {
        self.file().accounts.iter().find(|account| account.id == account_id && account.provider == provider).cloned()
    }

    pub fn default_label(&self, provider: &str) -> Option<String> {
        self.file().default_labels.get(provider).cloned()
    }

    pub fn pool(&self, provider: &str) -> Option<AccountPool> {
        self.file().pools.as_ref().and_then(|pools| pools.get(provider)).cloned()
    }

    pub fn live_voice_account(&self) -> Option<String> {
        self.file().live_voice_account.clone()
    }

    pub fn home(&self, account: &StoredAccount) -> Result<PathBuf, String> {
        if !is_added_account_id(&account.id) {
            return Err("Invalid provider account.".into());
        }
        Ok(self.root.join(&account.id))
    }

    fn change<T>(&self, update: impl FnOnce(&mut AccountsFile) -> Result<T, String>) -> Result<T, String> {
        if self.read_only {
            return Err(crate::texts::text("error.provider.accountsReadOnly"));
        }
        let mut file = self.file();
        let mut next = file.clone();
        let result = update(&mut next)?;
        write_atomically(&self.path, &next)?;
        *file = next;
        Ok(result)
    }

    pub fn set_pool(&self, provider: &str, pool: Option<AccountPool>) -> Result<(), String> {
        self.change(|file| {
            let mut pools = file.pools.take().unwrap_or_default();
            pools.remove(provider);
            if let Some(pool) = pool {
                let mut left_out: Vec<String> = Vec::new();
                for id in pool.left_out {
                    if !left_out.contains(&id) {
                        left_out.push(id);
                    }
                }
                pools.insert(provider.to_string(), AccountPool { left_out });
            }
            file.pools = Some(pools);
            Ok(())
        })
    }

    pub fn set_live_voice_account(&self, account_id: Option<&str>) -> Result<(), String> {
        self.change(|file| {
            file.live_voice_account = account_id.map(str::to_string);
            Ok(())
        })
    }

    pub fn create(&self, provider: &str) -> Result<Option<StoredAccount>, String> {
        if provider == "acp" {
            return Err("Custom agents do not have provider accounts.".into());
        }
        self.add(provider, &new_account_id(), true)
    }

    /// `ensure(provider, accountId)`: the account with this id (the Claude API key account), added when missing.
    pub fn ensure(&self, provider: &str, account_id: &str) -> Result<Option<StoredAccount>, String> {
        match self.get(provider, account_id) {
            Some(account) => Ok(Some(account)),
            None => self.add(provider, account_id, false),
        }
    }

    /// `#add(provider, accountId, claim)`: a new account of a person (the pending owner) counts only against the
    /// person's own accounts.
    fn add(&self, provider: &str, account_id: &str, claim: bool) -> Result<Option<StoredAccount>, String> {
        let root = self.root.clone();
        let owner = if claim { super::person_accounts::pending_owner(provider) } else { None };
        let added = self.change(|file| {
            if let Some(existing) = file.accounts.iter().find(|account| account.id == account_id && account.provider == provider) {
                return Ok(Some(existing.clone()));
            }
            let held = file
                .accounts
                .iter()
                .filter(|account| account.provider == provider && super::person_accounts::owner_of(&account.id) == owner)
                .count();
            if (if owner.is_none() { held + 1 } else { held }) >= MAX_PROVIDER_ACCOUNTS {
                return Ok(None);
            }
            let account = StoredAccount { id: account_id.to_string(), provider: provider.to_string(), label: None };
            create_private_folder(&root, true)?;
            create_private_folder(&root.join(&account.id), false)?;
            file.accounts.push(account.clone());
            Ok(Some(account))
        })?;
        if let (Some(owner), Some(account)) = (&owner, &added) {
            super::person_accounts::claim_new(provider, &account.id, owner);
        }
        Ok(added)
    }

    pub fn rename(&self, provider: &str, account_id: &str, label: Option<&str>) -> Result<(), String> {
        self.change(|file| {
            if account_id == DEFAULT_ACCOUNT {
                file.default_labels.remove(provider);
                if let Some(label) = label {
                    file.default_labels.insert(provider.to_string(), label.to_string());
                }
                return Ok(());
            }
            for account in file.accounts.iter_mut().filter(|account| account.id == account_id && account.provider == provider) {
                account.label = label.map(str::to_string);
            }
            Ok(())
        })
    }

    pub fn remove(&self, account: &StoredAccount) -> Result<(), String> {
        let home = self.home(account)?;
        self.change(|file| {
            file.accounts.retain(|candidate| candidate.id != account.id);
            if let Some(pools) = file.pools.as_mut() {
                for pool in pools.values_mut() {
                    pool.left_out.retain(|id| *id != account.id);
                }
            }
            if file.live_voice_account.as_deref() == Some(account.id.as_str()) {
                file.live_voice_account = None;
            }
            Ok(())
        })?;
        match std::fs::remove_dir_all(&home) {
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(error.to_string()),
            _ => Ok(()),
        }
    }
}

fn create_private_folder(path: &Path, recursive: bool) -> Result<(), String> {
    let made = if recursive { std::fs::create_dir_all(path) } else { std::fs::create_dir(path) };
    made.map_err(|error| error.to_string())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700)).map_err(|error| error.to_string())?;
    }
    Ok(())
}

fn write_atomically(path: &Path, file: &AccountsFile) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|error| error.to_string())?;
    }
    let text = serde_json::to_string_pretty(file).map_err(|error| error.to_string())?;
    let temporary = path.with_extension(format!("json.{}.tmp", uuid::Uuid::new_v4().simple()));
    std::fs::write(&temporary, text).map_err(|error| error.to_string())?;
    std::fs::rename(&temporary, path).map_err(|error| {
        let _ = std::fs::remove_file(&temporary);
        error.to_string()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accounts_are_added_renamed_and_removed() {
        let folder = std::env::temp_dir().join(format!("codebot-accounts-{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(&folder).unwrap();
        let store = AccountStore::load(&folder);
        let account = store.create("codex").unwrap().unwrap();
        assert!(is_added_account_id(&account.id));
        assert!(store.home(&account).unwrap().is_dir());
        store.rename("codex", &account.id, Some("Work")).unwrap();
        store.set_pool("codex", Some(AccountPool { left_out: vec![account.id.clone()] })).unwrap();
        let again = AccountStore::load(&folder);
        assert_eq!(again.get("codex", &account.id).unwrap().label.as_deref(), Some("Work"));
        again.remove(&account).unwrap();
        assert!(again.pool("codex").unwrap().left_out.is_empty());
        assert!(again.list(None).is_empty());
        let _ = std::fs::remove_dir_all(&folder);
    }
}
