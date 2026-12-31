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
    /// The accounts whose requests cost money one by one (an API key) and that the person added to the pool: another
    /// one of this kind is not in it. `None`: saved by a version that did not ask ([`settle_old_pools`]).
    #[serde(rename = "paidIn", default, skip_serializing_if = "Option::is_none")]
    pub paid_in: Option<Vec<String>>,
}

/// The order in which the pool uses the accounts of one provider. It is kept apart from [`AccountPool`], so turning
/// the pool off and on again (also from an app that does not know the order) does not lose it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PoolOrder {
    /// The account ids, first to last. Empty: no order was set.
    #[serde(default)]
    pub order: Vec<String>,
    /// The person was not yet asked which account to use first.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub ask: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccountUse {
    pub account: String,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub waiting: BTreeMap<String, String>,
    #[serde(default)]
    pub moved: u32,
    #[serde(default)]
    pub fixed: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct AccountsFile {
    version: u8,
    accounts: Vec<StoredAccount>,
    #[serde(rename = "defaultLabels")]
    default_labels: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pools: Option<BTreeMap<String, AccountPool>>,
    #[serde(rename = "poolOrders", default, skip_serializing_if = "BTreeMap::is_empty")]
    pool_orders: BTreeMap<String, PoolOrder>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    uses: BTreeMap<String, AccountUse>,
    #[serde(rename = "liveVoiceAccount", default, skip_serializing_if = "Option::is_none")]
    live_voice_account: Option<String>,
}

impl Default for AccountsFile {
    fn default() -> Self {
        Self { version: 1, accounts: Vec::new(), default_labels: BTreeMap::new(), pools: None, pool_orders: BTreeMap::new(), uses: BTreeMap::new(), live_voice_account: None }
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

fn each_once(ids: Vec<String>) -> Vec<String> {
    let mut once: Vec<String> = Vec::new();
    for id in ids {
        if !once.contains(&id) {
            once.push(id);
        }
    }
    once
}

/// A version before took each account into the pool without a question, also one whose requests cost money. Such an
/// account stays in it only where the person made an order of their own. The order that is left when the question was
/// only closed has the accounts as they were added, with the own sign-in first.
fn settle_old_pools(file: &mut AccountsFile) {
    let AccountsFile { accounts, pools, pool_orders, .. } = file;
    for (provider, pool) in pools.iter_mut().flatten().filter(|(_, pool)| pool.paid_in.is_none()) {
        let added = |id: &String| accounts.iter().position(|account| account.id == *id).map_or(0, |index| index + 1);
        let own_order = pool_orders.get(provider).filter(|saved| !saved.ask && !saved.order.is_sorted_by_key(added));
        let placed = own_order.map(|saved| saved.order.clone()).unwrap_or_default();
        pool.paid_in = Some(placed.into_iter().filter(|id| !pool.left_out.contains(id)).collect());
    }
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
                pool.left_out.len() <= MAX_PROVIDER_ACCOUNTS
                    && pool.left_out.iter().chain(pool.paid_in.iter().flatten()).all(|id| is_pool_account_id(id))
            })
        })
        && file.live_voice_account.as_deref().is_none_or(is_pool_account_id)
        && file.uses.values().all(|used| is_pool_account_id(&used.account))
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
                Ok(mut file) if valid(&file) => {
                    settle_old_pools(&mut file);
                    (file, false)
                }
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

    pub fn pool_order(&self, provider: &str) -> PoolOrder {
        self.file().pool_orders.get(provider).cloned().unwrap_or_default()
    }

    pub fn account_use(&self, provider: &str) -> Option<AccountUse> {
        self.file().uses.get(provider).cloned()
    }

    pub fn account_uses(&self) -> Vec<(String, AccountUse)> {
        self.file().uses.iter().map(|(provider, used)| (provider.clone(), used.clone())).collect()
    }

    pub fn set_account_use(&self, provider: &str, value: Option<AccountUse>) -> Result<(), String> {
        if self.account_use(provider) == value {
            return Ok(());
        }
        self.change(|file| {
            match value {
                Some(value) => file.uses.insert(provider.to_string(), value),
                None => file.uses.remove(provider),
            };
            Ok(())
        })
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
                let paid_in = Some(each_once(pool.paid_in.unwrap_or_default()));
                pools.insert(provider.to_string(), AccountPool { left_out: each_once(pool.left_out), paid_in });
            }
            file.pools = Some(pools);
            Ok(())
        })
    }

    /// The requests of the account do not cost money one by one now. When they do again, the person adds it again.
    pub fn no_longer_paid(&self, provider: &str, account_id: &str) -> Result<(), String> {
        let Some(mut pool) = self.pool(provider) else { return Ok(()) };
        let paid_in = pool.paid_in.get_or_insert_default();
        let before = paid_in.len();
        paid_in.retain(|id| id != account_id);
        if paid_in.len() == before { Ok(()) } else { self.set_pool(provider, Some(pool)) }
    }

    /// Saves the order of the accounts (ids that are no account ids, and ids that are there twice, are dropped) and
    /// whether the person is still to be asked about it.
    pub fn set_pool_order(&self, provider: &str, value: PoolOrder) -> Result<(), String> {
        self.change(|file| {
            let mut order = each_once(value.order);
            order.retain(|id| is_pool_account_id(id));
            if order.is_empty() && !value.ask {
                file.pool_orders.remove(provider);
            } else {
                file.pool_orders.insert(provider.to_string(), PoolOrder { order, ask: value.ask });
            }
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
        if claim && !super::person_accounts::owners_known() {
            return Err(crate::texts::text("error.host.borrowOwnersUnknown"));
        }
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
            create_private_folder(&root.join(&account.id), !claim)?;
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
                    pool.paid_in.get_or_insert_default().retain(|id| *id != account.id);
                }
            }
            for saved in file.pool_orders.values_mut() {
                saved.order.retain(|id| *id != account.id);
            }
            file.uses.retain(|_, used| used.account != account.id);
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
        let paid_in = Some(vec![DEFAULT_ACCOUNT.to_string(), account.id.clone()]);
        store.set_pool("codex", Some(AccountPool { left_out: vec![account.id.clone()], paid_in })).unwrap();
        let again = AccountStore::load(&folder);
        assert_eq!(again.get("codex", &account.id).unwrap().label.as_deref(), Some("Work"));
        again.remove(&account).unwrap();
        assert!(again.pool("codex").unwrap().left_out.is_empty());
        assert_eq!(again.pool("codex").unwrap().paid_in, Some(vec![DEFAULT_ACCOUNT.to_string()]));
        again.no_longer_paid("codex", DEFAULT_ACCOUNT).unwrap();
        assert_eq!(AccountStore::load(&folder).pool("codex").unwrap().paid_in, Some(Vec::new()));
        assert!(again.list(None).is_empty());
        let _ = std::fs::remove_dir_all(&folder);
    }

    #[test]
    fn the_account_of_a_saved_key_takes_the_folder_that_stayed() {
        let folder = std::env::temp_dir().join(format!("codebot-kept-{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(folder.join(HOMES_FOLDER).join("a0000000000000001")).unwrap();
        let store = AccountStore::load(&folder);
        assert!(store.ensure("claude", "a0000000000000001").unwrap().is_some());
        assert_eq!(store.list(None).len(), 1);
        let _ = std::fs::remove_dir_all(&folder);
    }

    #[test]
    fn the_order_is_saved_and_a_removed_account_closes_the_gap() {
        let folder = std::env::temp_dir().join(format!("codebot-order-{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(&folder).unwrap();
        let store = AccountStore::load(&folder);
        let first = store.create("claude").unwrap().unwrap();
        let second = store.create("claude").unwrap().unwrap();
        let order = vec![first.id.clone(), DEFAULT_ACCOUNT.to_string(), second.id.clone()];
        store.set_pool_order("claude", PoolOrder { order: order.clone(), ask: true }).unwrap();
        // Turning the pool off and on keeps the order.
        store.set_pool("claude", None).unwrap();
        store.set_pool("claude", Some(AccountPool::default())).unwrap();
        let again = AccountStore::load(&folder);
        assert_eq!(again.pool_order("claude"), PoolOrder { order, ask: true });
        again.remove(&first).unwrap();
        assert_eq!(again.pool_order("claude").order, vec![DEFAULT_ACCOUNT.to_string(), second.id.clone()]);
        let _ = std::fs::remove_dir_all(&folder);
    }

    /// An older version reads the file without `poolOrders` in its struct, and a file of an older version has none.
    #[test]
    fn a_file_without_an_order_is_read_and_an_older_version_reads_a_file_with_one() {
        #[derive(Deserialize)]
        struct Older {
            version: u8,
            accounts: Vec<StoredAccount>,
            pools: Option<BTreeMap<String, AccountPool>>,
        }
        let folder = std::env::temp_dir().join(format!("codebot-order-{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(&folder).unwrap();
        let old = r#"{"version":1,"accounts":[],"defaultLabels":{},"pools":{"claude":{"leftOut":[]}}}"#;
        std::fs::write(folder.join(STORE_FILE), old).unwrap();
        let store = AccountStore::load(&folder);
        assert_eq!(store.pool_order("claude"), PoolOrder::default());
        assert!(store.pool("claude").is_some());
        store.set_pool_order("claude", PoolOrder { order: vec![DEFAULT_ACCOUNT.into()], ask: false }).unwrap();
        let older: Older = serde_json::from_str(&std::fs::read_to_string(folder.join(STORE_FILE)).unwrap()).unwrap();
        assert_eq!((older.version, older.accounts.len(), older.pools.unwrap().len()), (1, 0, 1));
        let _ = std::fs::remove_dir_all(&folder);
    }
}
