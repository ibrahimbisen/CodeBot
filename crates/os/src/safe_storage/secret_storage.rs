//! `createSecretStorage` of `src/main/secret-storage-cipher.ts`: Electron `safeStorage`, with the app's own key file
//! (`secret-storage.key`, format `obk1`) where the system keyring does not keep secrets.
//!
//! - macOS: `safeStorage` while it is available; the key file only when it is not (and the app is ready).
//! - Linux: the key file first once it exists; it is made when `safeStorage` is not available, or when
//!   `safeStorage` could not decrypt a value (the keyring changed).
//! - Windows: `safeStorage` only (`obk1` blobs are not read there either).
//!
//! The key file: base64 of 32 random bytes and a newline, mode 0600, made through a temporary file and a hard
//! link so that two writers keep the first key. Values: "obk1" | IV(12) | tag(16) | AES-256-GCM ciphertext.
use super::crypto::{self, OBK1};
use super::{HostState, Platform, SafeStorage, SafeStorageError};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

pub const SECRET_STORAGE_KEY_FILE: &str = "secret-storage.key";
const KEY_BYTES: usize = 32;

pub mod texts {
    pub const KEY_FILE_INVALID: &str = "The secret storage key file is not valid.";
    pub const KEY_FILE_NOT_MADE: &str = "The secret storage key file was not made.";
    pub const KEY_FILE_MISSING: &str = "The secret storage key file is missing.";
}

/// Why the key file was made (the `reason` of the TypeScript warning).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyFileReason {
    Unavailable,
    Decrypt,
}

impl KeyFileReason {
    pub fn name(self) -> &'static str {
        match self {
            Self::Unavailable => "unavailable",
            Self::Decrypt => "decrypt",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SecretStorageError {
    /// The TypeScript code throws `new Error(text)` with this text.
    Failed(String),
    /// Hosted mode: Rust could not get the key Electron uses. Nothing changed; the host runs its own code.
    NotRun(String),
}

impl From<SafeStorageError> for SecretStorageError {
    fn from(error: SafeStorageError) -> Self {
        match error {
            SafeStorageError::Thrown(text) => Self::Failed(text),
            SafeStorageError::KeyUnavailable(reason) => Self::NotRun(reason),
        }
    }
}

pub struct SecretStorage {
    key_path: PathBuf,
    platform: Platform,
    safe: Arc<SafeStorage>,
    made_key_file: Mutex<Option<KeyFileReason>>,
}

impl SecretStorage {
    pub fn new(key_path: impl Into<PathBuf>, platform: Platform, safe: Arc<SafeStorage>) -> Self {
        Self { key_path: key_path.into(), platform, safe, made_key_file: Mutex::new(None) }
    }

    pub fn key_path(&self) -> &Path {
        &self.key_path
    }

    fn linux(&self) -> bool {
        self.platform == Platform::Linux
    }
    fn key_file_fallback(&self) -> bool {
        self.platform != Platform::Windows
    }

    /// The key file was made since the last call (and why); the TypeScript code logs a warning then.
    pub fn take_made_key_file(&self) -> Option<KeyFileReason> {
        self.made_key_file.lock().unwrap_or_else(|e| e.into_inner()).take()
    }

    /// `readKey()`: None when the file does not exist; an error for any other read error or a key that is not 32
    /// bytes. Node reads the text as UTF-8 and `Buffer.from(text.trim(), "base64")` skips every character outside the
    /// alphabet (so the trim changes nothing) and stops at the first "=".
    fn read_key(&self) -> Result<Option<[u8; KEY_BYTES]>, String> {
        let bytes = match std::fs::read(&self.key_path) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error.to_string()),
        };
        let value = crypto::node_base64_decode(&String::from_utf8_lossy(&bytes));
        <[u8; KEY_BYTES]>::try_from(value.as_slice()).map(Some).map_err(|_| texts::KEY_FILE_INVALID.to_owned())
    }

    /// `createKey(reason)`.
    fn create_key(&self, reason: KeyFileReason) -> Result<[u8; KEY_BYTES], String> {
        if let Some(existing) = self.read_key()? {
            return Ok(existing);
        }
        let folder = self.key_path.parent().unwrap_or_else(|| Path::new("."));
        std::fs::create_dir_all(folder).map_err(|e| e.to_string())?;
        let mut name = self.key_path.as_os_str().to_owned();
        name.push(format!(".{}.tmp", random_hex()));
        let temporary = PathBuf::from(name);
        let linked = write_and_link(&temporary, &self.key_path);
        let _ = std::fs::remove_file(&temporary);
        linked.map_err(|e| e.to_string())?;
        sync_folder(folder).map_err(|e| e.to_string())?;
        let created = self.read_key()?.ok_or_else(|| texts::KEY_FILE_NOT_MADE.to_owned())?;
        *self.made_key_file.lock().unwrap_or_else(|e| e.into_inner()) = Some(reason);
        Ok(created)
    }

    /// `keyForWrite()`.
    fn key_for_write(&self, host: HostState) -> Result<Option<[u8; KEY_BYTES]>, String> {
        if !self.key_file_fallback() {
            return Ok(None);
        }
        if !self.linux() && self.safe.is_encryption_available(host) {
            return Ok(None);
        }
        if let Some(existing) = self.read_key()? {
            return Ok(Some(existing));
        }
        if !host.ready || self.safe.is_encryption_available(host) || self.store_silent() {
            return Ok(None);
        }
        self.create_key(KeyFileReason::Unavailable).map(Some)
    }

    pub fn store_silent(&self) -> bool {
        self.linux() && self.safe.store_silent()
    }

    pub fn read_again(&self) {
        self.safe.read_again();
    }

    /// Hosted mode: gets Electron's key now when Electron has one (see `SafeStorage::prepare`).
    pub fn prepare(&self, host: HostState) -> Result<(), String> {
        self.safe.prepare(host)
    }

    /// `canPersist()`: false when a secret could not be kept.
    pub fn can_persist(&self, host: HostState) -> bool {
        match self.key_for_write(host) {
            Ok(Some(_)) => true,
            Ok(None) => self.safe.is_encryption_available(host),
            Err(_) => false,
        }
    }

    /// `encrypt(value)`: `unavailable_message` is the app text the TypeScript code throws when nothing can keep it.
    pub fn encrypt(&self, value: &str, host: HostState, unavailable_message: &str) -> Result<Vec<u8>, SecretStorageError> {
        let unavailable = || SecretStorageError::Failed(unavailable_message.to_owned());
        match self.key_for_write(host).map_err(|_| unavailable())? {
            Some(key) => Ok(crypto::obk1_seal(&key, value.as_bytes(), None)),
            None if !self.safe.is_encryption_available(host) => Err(unavailable()),
            None => Ok(self.safe.encrypt_string(value, host)?),
        }
    }

    /// `decrypt(value)`.
    pub fn decrypt(&self, blob: &[u8], host: HostState) -> Result<String, SecretStorageError> {
        if self.key_file_fallback() && blob.starts_with(OBK1) {
            let key = self.read_key().map_err(SecretStorageError::Failed)?.ok_or_else(|| SecretStorageError::Failed(texts::KEY_FILE_MISSING.to_owned()))?;
            return crypto::obk1_open(&key, blob).map(|plain| String::from_utf8_lossy(&plain).into_owned()).map_err(SecretStorageError::Failed);
        }
        match self.safe.decrypt_string(blob, host) {
            Ok(text) => Ok(text),
            Err(SafeStorageError::Thrown(text)) => {
                // Linux: the keyring changed; new secrets go to the key file from now on.
                if self.linux() && host.ready && !self.store_silent() {
                    let _ = self.create_key(KeyFileReason::Decrypt);
                }
                Err(SecretStorageError::Failed(text))
            }
            Err(SafeStorageError::KeyUnavailable(reason)) => Err(SecretStorageError::NotRun(reason)),
        }
    }
}

fn random_hex() -> String {
    use rand::RngCore;
    let mut bytes = [0u8; 16];
    rand::rng().fill_bytes(&mut bytes);
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Writes a new key to `temporary` (created new, mode 0600, synced) and links it to `target`; a target that exists
/// already wins (the other writer's key is kept).
fn write_and_link(temporary: &Path, target: &Path) -> std::io::Result<()> {
    use base64::Engine;
    let text = format!("{}\n", base64::engine::general_purpose::STANDARD.encode(crypto::random_key32()));
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let mut file = options.open(temporary)?;
    file.write_all(text.as_bytes())?;
    file.sync_all()?;
    drop(file);
    #[cfg(unix)]
    std::fs::set_permissions(temporary, std::os::unix::fs::PermissionsExt::from_mode(0o600))?;
    match std::fs::hard_link(temporary, target) {
        Err(error) if error.kind() != std::io::ErrorKind::AlreadyExists => Err(error),
        _ => Ok(()),
    }
}

/// `fsyncSync` of the folder, so the new name survives a crash (POSIX; the key file is not used on Windows).
fn sync_folder(folder: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    std::fs::File::open(folder)?.sync_all()?;
    #[cfg(not(unix))]
    let _ = folder;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::safe_storage::{OsCryptKeys, test_keys, texts as electron};

    const MESSAGE: &str = "Secret storage is unavailable.";
    const READY: HostState = HostState { ready: true, available: None };

    fn make(platform: Platform, keys: Result<OsCryptKeys, String>) -> (tempfile::TempDir, SecretStorage) {
        let folder = tempfile::tempdir().unwrap();
        let safe = Arc::new(SafeStorage::new(Box::new(move || keys.clone())));
        let storage = SecretStorage::new(folder.path().join("data").join(SECRET_STORAGE_KEY_FILE), platform, safe);
        (folder, storage)
    }

    fn failed(text: &str) -> SecretStorageError {
        SecretStorageError::Failed(text.to_owned())
    }

    #[test]
    fn a_silent_password_store_makes_no_key_file_and_keeps_no_secret() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join(SECRET_STORAGE_KEY_FILE);
        let safe = SafeStorage::new(Box::new(|| Err(crate::safe_storage::keyring::NO_ANSWER.to_owned())));
        let storage = SecretStorage::new(&path, Platform::Linux, Arc::new(safe));
        assert!(storage.store_silent());
        assert!(!storage.can_persist(HostState::OWNER_READY));
        assert!(storage.encrypt("secret", HostState::OWNER_READY, "no").is_err());
        assert!(storage.decrypt(b"v11 sealed", HostState::OWNER_READY).is_err());
        assert!(!path.exists());
    }

    #[test]
    fn mac_reads_the_stored_secrets_and_the_new_ones_after_a_second_read() {
        let folder = tempfile::tempdir().unwrap();
        let sealed = test_keys(Platform::Mac, "mock_password").encrypt(b"stored before").unwrap();
        let first = std::sync::atomic::AtomicBool::new(true);
        let safe = SafeStorage::new(Box::new(move || {
            if first.swap(false, std::sync::atomic::Ordering::SeqCst) {
                Err("locked".to_owned())
            } else {
                Ok(test_keys(Platform::Mac, "mock_password"))
            }
        }));
        let storage = SecretStorage::new(folder.path().join(SECRET_STORAGE_KEY_FILE), Platform::Mac, Arc::new(safe));
        assert!(storage.decrypt(&sealed, READY).is_err());
        let between = storage.encrypt("stored between", READY, MESSAGE).unwrap();
        storage.read_again();
        assert_eq!(storage.decrypt(&sealed, READY).unwrap(), "stored before");
        assert_eq!(storage.decrypt(&between, READY).unwrap(), "stored between");
        assert_eq!(&storage.encrypt("new", READY, MESSAGE).unwrap()[..3], b"v10");
    }

    #[test]
    fn mac_uses_safe_storage_while_it_is_available() {
        let (_folder, storage) = make(Platform::Mac, Ok(test_keys(Platform::Mac, "mock_password")));
        assert!(storage.can_persist(READY));
        let blob = storage.encrypt("secret", READY, MESSAGE).unwrap();
        assert_eq!(&blob[..3], b"v10");
        assert_eq!(storage.decrypt(&blob, READY).unwrap(), "secret");
        assert!(!storage.key_path().exists());
        assert_eq!(storage.take_made_key_file(), None);
    }

    #[test]
    fn mac_makes_the_key_file_when_safe_storage_is_unavailable() {
        let (_folder, storage) = make(Platform::Mac, Err("denied".into()));
        let not_ready = HostState { ready: false, available: None };
        assert!(!storage.can_persist(not_ready));
        assert_eq!(storage.encrypt("x", not_ready, MESSAGE), Err(failed(MESSAGE)));
        assert!(!storage.key_path().exists());
        assert!(storage.can_persist(READY));
        assert_eq!(storage.take_made_key_file(), Some(KeyFileReason::Unavailable));
        let text = std::fs::read_to_string(storage.key_path()).unwrap();
        assert_eq!(text.len(), 45);
        assert!(text.ends_with('\n'));
        #[cfg(unix)]
        assert_eq!(std::os::unix::fs::PermissionsExt::mode(&std::fs::metadata(storage.key_path()).unwrap().permissions()) & 0o777, 0o600);
        let blob = storage.encrypt("ünï ✓", READY, MESSAGE).unwrap();
        assert_eq!(&blob[..4], b"obk1");
        assert_eq!(blob.len(), 4 + 12 + 16 + "ünï ✓".len());
        assert_eq!(storage.decrypt(&blob, READY).unwrap(), "ünï ✓");
        // safeStorage blobs still go to safeStorage, which throws its own text.
        assert_eq!(storage.decrypt(b"v10abc", READY), Err(failed(electron::DECRYPT_UNAVAILABLE)));
        let parent = storage.key_path().parent().unwrap();
        assert_eq!(std::fs::read_dir(parent).unwrap().count(), 1, "the temporary file is gone");
    }

    #[test]
    fn linux_prefers_an_existing_key_file_and_makes_one_after_a_failed_decrypt() {
        let (_folder, storage) = make(Platform::Linux, Ok(test_keys(Platform::Linux, "keyring")));
        let blob = storage.encrypt("a", READY, MESSAGE).unwrap();
        assert_eq!(&blob[..3], b"v11");
        assert_eq!(storage.decrypt(b"v11 not a real blob....", READY), Err(failed(electron::DECRYPT_FAILED)));
        assert_eq!(storage.take_made_key_file(), Some(KeyFileReason::Decrypt));
        let next = storage.encrypt("b", READY, MESSAGE).unwrap();
        assert_eq!(&next[..4], b"obk1");
        assert_eq!(storage.decrypt(&next, READY).unwrap(), "b");
        assert_eq!(storage.decrypt(&blob, READY).unwrap(), "a");
    }

    #[test]
    fn windows_never_uses_the_key_file() {
        let (_folder, storage) = make(Platform::Windows, Ok(test_keys(Platform::Windows, "pw")));
        let blob = storage.encrypt("w", READY, MESSAGE).unwrap();
        assert_eq!(&blob[..3], b"v10");
        assert_eq!(storage.decrypt(b"obk1abcdefghijklmnopqrstuvwxyz0123", READY), Err(failed(electron::NOT_ENCRYPTED)));
        let (_folder, unavailable) = make(Platform::Windows, Err("no key".into()));
        assert!(!unavailable.can_persist(READY));
        assert_eq!(unavailable.encrypt("w", READY, MESSAGE), Err(failed(MESSAGE)));
        assert!(!unavailable.key_path().exists());
    }

    #[test]
    fn key_file_problems() {
        let (_folder, storage) = make(Platform::Mac, Err("denied".into()));
        assert_eq!(storage.decrypt(b"obk1abc", READY), Err(failed(texts::KEY_FILE_MISSING)));
        std::fs::create_dir_all(storage.key_path().parent().unwrap()).unwrap();
        std::fs::write(storage.key_path(), "c2hvcnQ=\n").unwrap();
        assert_eq!(storage.decrypt(b"obk1abc", READY), Err(failed(texts::KEY_FILE_INVALID)));
        assert!(!storage.can_persist(READY));
        assert_eq!(storage.encrypt("x", READY, MESSAGE), Err(failed(MESSAGE)));
        // A key with spaces, a BOM and no newline still reads (Node skips those characters).
        let key = [9u8; 32];
        use base64::Engine;
        let encoded = base64::engine::general_purpose::STANDARD.encode(key);
        std::fs::write(storage.key_path(), format!("\u{feff}  {}  {}", &encoded[..20], &encoded[20..])).unwrap();
        let blob = crypto::obk1_seal(&key, b"spaced", None);
        assert_eq!(storage.decrypt(&blob, READY).unwrap(), "spaced");
        assert_eq!(storage.decrypt(&blob[..10], READY), Err(failed("Invalid authentication tag length: 0")));
    }

    #[test]
    fn hosted_mode_follows_electron_and_reports_a_missing_key() {
        let (_folder, storage) = make(Platform::Mac, Err("The Keychain prompt was denied.".into()));
        let hosted = HostState { ready: true, available: Some(true) };
        assert!(storage.can_persist(hosted));
        assert_eq!(storage.encrypt("x", hosted, MESSAGE), Err(SecretStorageError::NotRun("The Keychain prompt was denied.".into())));
        assert_eq!(storage.decrypt(b"v10abc", hosted), Err(SecretStorageError::NotRun("The Keychain prompt was denied.".into())));
        assert!(!storage.key_path().exists());
        // Electron unavailable: the key file is made and used without any key store.
        let off = HostState { ready: true, available: Some(false) };
        let blob = storage.encrypt("y", off, MESSAGE).unwrap();
        assert_eq!(storage.decrypt(&blob, off).unwrap(), "y");
    }

    #[test]
    fn two_writers_keep_one_key() {
        let (_folder, storage) = make(Platform::Mac, Err("denied".into()));
        let first = storage.create_key(KeyFileReason::Unavailable).unwrap();
        let second = storage.create_key(KeyFileReason::Unavailable).unwrap();
        assert_eq!(first, second);
        // Another process linked its key after our read: our link fails with "exists" and its key stays.
        let before = std::fs::read(storage.key_path()).unwrap();
        let temporary = storage.key_path().with_extension("race.tmp");
        write_and_link(&temporary, storage.key_path()).unwrap();
        assert_eq!(std::fs::read(storage.key_path()).unwrap(), before);
        assert_ne!(std::fs::read(&temporary).unwrap(), before);
    }
}
