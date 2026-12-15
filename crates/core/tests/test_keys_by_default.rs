//! Review W-11: no test, tool or recorder reaches the user's key store (the Keychain item "CodeBot Safe
//! Storage"). A core made without `ServicesConfig::with_system_key_store` chooses test keys for the app's secret
//! cipher by itself (an integration test does not get `cfg!(test)`, and the groups of a core with a data folder use
//! the cipher at once). A process that chooses nothing has no key at all, and the key store calls of `codebot_os`
//! refuse until an entry point of the app opens them. The last test lists those entry points.
use codebot_core::channels::{self, SECRET_STORAGE_UNAVAILABLE, TEST_KEYS_PASSWORD};
use codebot_core::{Services, ServicesConfig};
use codebot_services::secret_cipher::{KeySource, chosen_key_source};
use std::path::{Path, PathBuf};

#[tokio::test]
async fn a_core_without_the_system_key_store_uses_test_keys() {
    let data = tempfile::tempdir().unwrap();
    let services = Services::register_with(
        ServicesConfig::with_shared_folders(Vec::new()).with_user_data(data.path().to_path_buf()),
    );
    // The core chose the test keys when it made its groups' context, and the choice of a process never changes.
    assert!(
        matches!(chosen_key_source(), Some(KeySource::Test(Some(password))) if password == TEST_KEYS_PASSWORD),
        "{:?}",
        chosen_key_source()
    );
    assert!(!codebot_os::system_key_store::system_key_store_allowed(), "the key store calls stay refused");
    let sealed = {
        use codebot_services::Cipher;
        let cipher = channels::app_cipher(data.path(), SECRET_STORAGE_UNAVAILABLE);
        let sealed = cipher.encrypt("token").expect("test keys can always seal");
        assert_eq!(cipher.decrypt(&sealed).unwrap(), "token");
        sealed
    };
    // The keys are the test keys of `TEST_KEYS_PASSWORD`: Electron's safe storage format opens with them.
    if cfg!(target_os = "macos") {
        use codebot_os::safe_storage::{Platform, test_keys};
        let keys = test_keys(Platform::current(), TEST_KEYS_PASSWORD);
        assert_eq!(keys.decrypt(&sealed), Some(b"token".to_vec()));
    }
    // The other key store calls of the process refuse before they open a store.
    let refused = codebot_os::secrets::KeyringStore::new("codebot-w11-guard-delete-me").get("account");
    assert!(
        matches!(&refused, Err(codebot_os::secrets::SecretError::Unavailable(message))
            if message == codebot_os::system_key_store::NOT_ALLOWED),
        "{refused:?}"
    );
    drop(services);
}

fn repository() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn files(folder: &Path, extension: &str, found: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(folder) else { return };
    for entry in entries.flatten() {
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().into_owned();
        if path.is_dir() {
            if !["target", "node_modules", "fixtures", ".git"].contains(&name.as_str()) {
                files(&path, extension, found);
            }
        } else if name.ends_with(extension) && !name.ends_with(&format!(".test{extension}")) {
            found.push(path);
        }
    }
}

/// Every place that opens the system key store, in the Rust crates and the Electron app. A new one must be an entry
/// point of the app, never a test, a tool or a recorder: add it here only then.
#[test]
fn only_the_entry_points_of_the_app_open_the_system_key_store() {
    let root = repository();
    let needles = [
        "use_system_keys()",
        "allow_system_key_store()",
        "set_key_source(KeySource::System)",
        "with_system_key_store(true)",
        "systemKeyStore: true",
        "systemKeyStore: appUsesSystemKeyStore(",
    ];
    let mut paths = Vec::new();
    files(&root.join("crates"), ".rs", &mut paths);
    files(&root.join("src/main"), ".ts", &mut paths);
    let mut found: Vec<(String, &str)> = Vec::new();
    for path in paths {
        let relative = path.strip_prefix(&root).unwrap().to_string_lossy().replace('\\', "/");
        if relative == "crates/core/tests/test_keys_by_default.rs" {
            continue;
        }
        let Ok(text) = std::fs::read_to_string(&path) else { continue };
        for line in text.lines().map(str::trim_start) {
            if line.starts_with("//") || line.starts_with('*') || line.contains("fn ") {
                continue;
            }
            for needle in needles {
                if line.contains(needle) {
                    found.push((relative.clone(), needle));
                }
            }
        }
    }
    found.sort();
    let mut expected: Vec<(String, &str)> = [
        // The core's own choice: the system key store only when the config asks (the app), and the permission of
        // `codebot_os` with it.
        ("crates/core/src/channels/mod.rs", "allow_system_key_store()"),
        ("crates/core/src/channels/mod.rs", "set_key_source(KeySource::System)"),
        ("crates/core/src/channels/mod.rs", "use_system_keys()"),
        // The `codebot-core` sidecar, only with `--system-key-store` (the Electron app).
        ("crates/core/src/main.rs", "use_system_keys()"),
        // The migration tool, only when its user asks for `--keys system`.
        ("crates/migrate/src/bin/codebot-migrate.rs", "allow_system_key_store()"),
        // The real key store tests of the OS crate, only with `CODEBOT_OS_KEYRING_TESTS=1` (throwaway items).
        ("crates/os/src/linux.rs", "allow_system_key_store()"),
        // The OS host, only with `--system-key-store`.
        ("crates/os/src/main.rs", "allow_system_key_store()"),
        ("crates/os/src/secrets.rs", "allow_system_key_store()"),
        ("crates/os/tests/safe_storage_electron.rs", "allow_system_key_store()"),
        // The Tauri shell's `main`, outside its test mode.
        ("crates/tauri-shell/src/main.rs", "use_system_keys()"),
        // The Electron app's two starts of the sidecar, only as a packaged app (or with CODEBOT_DEV_SYSTEM_KEYCHAIN=1).
        ("src/main/application-services.ts", "systemKeyStore: appUsesSystemKeyStore("),
        ("src/main/index.ts", "systemKeyStore: appUsesSystemKeyStore("),
    ]
    .into_iter()
    .map(|(path, needle)| (path.to_owned(), needle))
    .collect();
    expected.sort();
    assert_eq!(found, expected);

    // The argument the Electron app gives the sidecar is the one the sidecar reads.
    let bridge = std::fs::read_to_string(root.join("src/main/rust-bridge/index.ts")).unwrap();
    let argument = codebot_os::system_key_store::ARGUMENT;
    assert!(bridge.contains(&format!("export const SYSTEM_KEY_STORE_ARGUMENT = \"{argument}\";")));
    assert!(
        bridge.contains("new RustBridgeClient({ command, args: sidecarArguments(options), logger: options.logger })")
    );
    // The shell chooses before anything else can read a key: right after the voice host, before the data folder.
    let shell = std::fs::read_to_string(root.join("crates/tauri-shell/src/main.rs")).unwrap();
    let main = &shell[shell.find("\nfn main() {").expect("the shell's main")..];
    let choice = main.find("codebot_core::channels::use_system_keys();").unwrap();
    // The test mode and a development build take the test keys (`shell::uses_test_keys`).
    assert!(main[..choice].contains("if shell::uses_test_keys() {"), "the test mode takes the test keys");
    assert!(choice < main.find("migration::choose_user_data()").unwrap());
    assert!(choice < main.find("tauri::Builder::default()").unwrap());
}
