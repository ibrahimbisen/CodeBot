//! What is in an Electron `userData` folder, and what the migration does with each part. The app's own files are
//! many (about 175 names, `69bec9a41:docs/rust-migration/status/migration.md`) and change with each release, so the rule is the
//! other way round: the names Chromium and Electron make are listed, and everything else counts as app data. A new
//! file of a future release is then kept, never dropped.
use crate::fsutil::RelPath;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Category {
    /// The app's own data: databases, JSON stores, folders (agents' avatars, skills, WhatsApp stores, ...).
    AppState,
    /// Keys: `secret-storage.key` (macOS and Linux key file) and `Local State` (the Windows `safeStorage` key).
    Secret,
    /// Chromium's profile data of the renderer and the browser partitions (localStorage, IndexedDB, cookies,
    /// preferences). Only Electron reads it; the migration reads what the app needs from it.
    ChromiumProfile,
    /// Caches that are made again on demand (Chromium caches, copies of remote files, previews).
    Cache,
    /// Log files.
    Log,
    /// Downloaded programs and models (voice models, provider runtimes, managed password manager CLIs).
    Runtime,
    /// Folders that only the Rust parts use (the Rust browser's Chrome profile, Velm).
    RustOwned,
    /// Lock and socket files of a running instance. Never copied.
    Lock,
    /// The migration's own folder.
    Migration,
}

/// The migration's folder inside the data folder.
pub const MIGRATION_DIR: &str = "migration";

const CHROMIUM_PROFILE: &[&str] = &[
    "Local Storage",
    "Session Storage",
    "IndexedDB",
    "WebStorage",
    "databases",
    "File System",
    "Service Worker",
    "Partitions",
    "Network",
    "Cookies",
    "Cookies-journal",
    "Preferences",
    "Network Persistent State",
    "TransportSecurity",
    "Trust Tokens",
    "Trust Tokens-journal",
    "DIPS",
    "DIPS-journal",
    "DIPS-wal",
    "SharedStorage",
    "SharedStorage-wal",
    "Shared Dictionary",
    "Visited Links",
    "QuotaManager",
    "QuotaManager-journal",
    "Platform Notifications",
    "first_party_sets.db",
    "first_party_sets.db-journal",
    "heavy_ad_intervention_opt_out.db",
    "heavy_ad_intervention_opt_out.db-journal",
    "MediaDeviceSalts",
    "MediaDeviceSalts-journal",
    "PrivateAggregation",
    "PrivateAggregation-journal",
    "AutofillStrikeDatabase",
    "Feature Engagement Tracker",
    "Site Characteristics Database",
    "VideoDecodeStats",
    "Download Service",
    "ClientCertificates",
    "PersistentOriginTrials",
    "commerce_subscription_db",
    "shared_proto_db",
    "segmentation_platform",
    "Dictionaries",
    "WidevineCdm",
    "component_crx_cache",
    "extensions_crx_cache",
    "Extension State",
    "Extension Rules",
    "Extension Scripts",
    "Local Extension Settings",
    "Sync Data",
    "GCM Store",
    "BudgetDatabase",
    "Origin Bound Certs",
    "Reporting and NEL",
    "Reporting and NEL-journal",
    "declarative_performance_observer.db",
    "declarative_performance_observer.db-journal",
    "Extension Cookies",
    "Extension Cookies-journal",
    "Login Data",
    "Login Data-journal",
    "Web Data",
    "Web Data-journal",
    "History",
    "History-journal",
    "Favicons",
    "Favicons-journal",
    "Top Sites",
    "Top Sites-journal",
    "Network Action Predictor",
    "Network Action Predictor-journal",
    "Shortcuts",
    "Shortcuts-journal",
    "Affiliation Database",
    "Affiliation Database-journal",
];

const CHROMIUM_CACHES: &[&str] = &[
    "Cache",
    "Code Cache",
    "GPUCache",
    "DawnCache",
    "DawnGraphiteCache",
    "DawnWebGPUCache",
    "GrShaderCache",
    "GraphiteDawnCache",
    "GPUPersistentCache",
    "ShaderCache",
    "blob_storage",
    "Crashpad",
    "BrowserMetrics",
    "BrowserMetrics-spare.pma",
    "CrashpadMetrics-active.pma",
];

const APP_CACHES: &[&str] = &[
    "remote-attachments",
    "remote-shared-files",
    "remote-workspace-files",
    "attachment-previews",
    "html-previews",
];

const LOCKS: &[&str] = &["SingletonLock", "SingletonSocket", "SingletonCookie", "lockfile", "RunningChromeVersion"];

const RUNTIMES: &[&str] = &["runtimes", "provider-runtimes"];
const MANAGED_CLIS: &[&str] = &["bitwarden-cli", "1password-cli", "protonpass-cli"];
const RUST_OWNED: &[&str] = &["codebot-rust-browser", "velm"];

/// The folder of the data folders of the servers that run on this computer (`src/main/local-servers/`): each
/// `local-servers/<id>/` is the Electron data folder of one server process (its own `codebot.db`, key file,
/// `Local State` and Chromium folders), so its entries follow the same rules as the main folder.
pub const LOCAL_SERVERS_DIR: &str = "local-servers";

/// The category of an entry, from its path below the data folder.
pub fn classify(rel: &RelPath) -> Category {
    let text = rel.as_str();
    if let Some(rest) = text.strip_prefix(LOCAL_SERVERS_DIR).and_then(|r| r.strip_prefix('/'))
        && let Some((_id, inner)) = rest.split_once('/')
    {
        return match classify_parts(inner) {
            Category::Migration => Category::AppState,
            category => category,
        };
    }
    classify_parts(text)
}

/// The data folder an entry belongs to: "" for the main folder, `local-servers/<id>` for a server's folder.
pub fn data_root(rel: &RelPath) -> String {
    let text = rel.as_str();
    match text.strip_prefix(LOCAL_SERVERS_DIR).and_then(|r| r.strip_prefix('/')).and_then(|r| r.split_once('/')) {
        Some((id, _)) => format!("{LOCAL_SERVERS_DIR}/{id}"),
        None => String::new(),
    }
}

fn classify_parts(path: &str) -> Category {
    let mut parts = path.split('/');
    let first = parts.next().unwrap_or("");
    let second = parts.next();
    match first {
        MIGRATION_DIR => Category::Migration,
        "secret-storage.key" | "Local State" => Category::Secret,
        "logs" => Category::Log,
        "provider-state" if second.is_some_and(|s| MANAGED_CLIS.contains(&s)) => Category::Runtime,
        name if LOCKS.contains(&name) => Category::Lock,
        name if CHROMIUM_PROFILE.contains(&name) => Category::ChromiumProfile,
        name if CHROMIUM_CACHES.contains(&name) || APP_CACHES.contains(&name) => Category::Cache,
        name if RUNTIMES.contains(&name) => Category::Runtime,
        name if RUST_OWNED.contains(&name) => Category::RustOwned,
        name if name.ends_with(".tmp") || name.contains(".tmp.") => Category::Cache,
        _ => Category::AppState,
    }
}

/// What a migration mode does with a category.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Policy {
    /// In-place mode: the rollback snapshot holds a verified copy.
    pub snapshot: bool,
    /// Copy mode: the new data folder gets a verified copy.
    pub copy: bool,
}

pub fn policy(category: Category) -> Policy {
    match category {
        Category::AppState | Category::Secret => Policy { snapshot: true, copy: true },
        Category::Log | Category::Runtime | Category::RustOwned => Policy { snapshot: false, copy: true },
        Category::ChromiumProfile | Category::Cache | Category::Lock | Category::Migration => {
            Policy { snapshot: false, copy: false }
        }
    }
}

/// True for the SQLite files of the app (by their first 16 bytes).
pub fn is_sqlite_header(head: &[u8]) -> bool {
    head.starts_with(b"SQLite format 3\0")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rel(text: &str) -> RelPath {
        RelPath(text.to_owned())
    }

    #[test]
    fn app_files_and_unknown_names_are_app_state() {
        for name in [
            "codebot.db",
            "codebot.db-wal",
            "custom-agents.json",
            "codebot-vault-v1.json",
            "whatsapp/store-1.db",
            "avatars/agents/a.png",
            "provider-state/opencode/codebot-agent-defaults.json",
            "codebot-some-future-file-v9.json",
            "Themes and Other Things",
        ] {
            assert_eq!(classify(&rel(name)), Category::AppState, "{name}");
        }
    }

    #[test]
    fn chromium_caches_locks_and_keys_are_told_apart() {
        assert_eq!(classify(&rel("Local Storage/leveldb/000003.log")), Category::ChromiumProfile);
        assert_eq!(classify(&rel("Partitions/codebot-browser/Network/Cookies")), Category::ChromiumProfile);
        assert_eq!(classify(&rel("IndexedDB/codebot-app_app_0.indexeddb.leveldb/CURRENT")), Category::ChromiumProfile);
        assert_eq!(classify(&rel("Code Cache/js/index")), Category::Cache);
        assert_eq!(classify(&rel("remote-attachments/x")), Category::Cache);
        assert_eq!(classify(&rel("SingletonLock")), Category::Lock);
        assert_eq!(classify(&rel("Local State")), Category::Secret);
        assert_eq!(classify(&rel("secret-storage.key")), Category::Secret);
        assert_eq!(classify(&rel("logs/main/main.log")), Category::Log);
        assert_eq!(classify(&rel("provider-state/bitwarden-cli/bw")), Category::Runtime);
        assert_eq!(classify(&rel("runtimes/whisper-turbo-int8/model.onnx")), Category::Runtime);
        assert_eq!(classify(&rel("codebot-rust-browser/Default/Cookies")), Category::RustOwned);
        assert_eq!(classify(&rel("migration/state.json")), Category::Migration);
    }

    #[test]
    fn a_server_data_folder_follows_the_same_rules() {
        assert_eq!(classify(&rel("local-servers/s1/codebot.db")), Category::AppState);
        assert_eq!(classify(&rel("local-servers/s1/secret-storage.key")), Category::Secret);
        assert_eq!(classify(&rel("local-servers/s1/Local State")), Category::Secret);
        assert_eq!(classify(&rel("local-servers/s1/Code Cache/js/index")), Category::Cache);
        assert_eq!(classify(&rel("local-servers/s1/Local Storage/leveldb/000003.log")), Category::ChromiumProfile);
        assert_eq!(classify(&rel("local-servers/s1/SingletonLock")), Category::Lock);
        assert_eq!(classify(&rel("local-servers/s1/logs/main.log")), Category::Log);
        assert_eq!(classify(&rel("local-servers/s1/migration/x")), Category::AppState);
        assert_eq!(classify(&rel("local-servers/s1")), Category::AppState);
        assert_eq!(classify(&rel("local-servers.json")), Category::AppState);
        assert_eq!(data_root(&rel("local-servers/s1/codebot.db")), "local-servers/s1");
        assert_eq!(data_root(&rel("local-servers/s1")), "");
        assert_eq!(data_root(&rel("custom-agents.json")), "");
    }

    #[test]
    fn the_snapshot_keeps_state_and_keys_only() {
        assert!(policy(Category::AppState).snapshot);
        assert!(policy(Category::Secret).snapshot);
        assert!(!policy(Category::Runtime).snapshot);
        assert!(policy(Category::Runtime).copy);
        assert!(!policy(Category::ChromiumProfile).copy);
        assert!(!policy(Category::Lock).copy);
    }
}
