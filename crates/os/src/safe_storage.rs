//! Electron `safeStorage` (the sync API that `secret-storage-cipher.ts` uses) in Rust, byte for byte, plus the app's
//! key file layer on top of it ([`secret_storage`]). Reads and writes what the Electron app wrote.
//!
//! Source of truth: Electron 45.3.0 (`shell/browser/api/electron_api_safe_storage.cc`) on the sync OSCrypt that
//! Electron restores with `patches/chromium/revert_oscrypt_remove_sync_backend.patch` (Chromium 156), and
//! `feat_ensure_mas_builds_of_the_same_application_can_use_safestorage.patch` for the macOS Keychain account name.
//!
//! | OS      | key                                                                  | blob                                          |
//! |---------|----------------------------------------------------------------------|-----------------------------------------------|
//! | macOS   | Keychain "<app> Safe Storage" / "<app> Key" password, PBKDF2 1003     | "v10" + AES-128-CBC (IV 16 spaces, PKCS#7)     |
//! | Linux   | v10: fixed key ("peanuts"); v11: libsecret / KWallet password, PBKDF2 1 | "v10"/"v11" + AES-128-CBC; empty-key retry   |
//! | Windows | `Local State` `os_crypt.encrypted_key` (DPAPI), 32 bytes             | "v10" + nonce(12) + AES-256-GCM + tag(16)     |
//!
//! Proof: `tests/fixtures/safe_storage/electron-macos.json` was recorded with real Electron on macOS (mock
//! Keychain, throwaway app name; `record-electron-macos.mjs`), and `tests/safe_storage_electron.rs` checks this
//! module against it both ways. Windows and Linux follow the same Chromium sources; their unit tests pin the
//! algorithms (fixed keys, layouts, backend choice) without a real Windows or Linux key store.
//!
//! Two modes. **Owner** (no Electron runs): the key is made when it is missing, like Electron does. **Hosted**
//! (the Electron app runs and owns the key): nothing is written to the Keychain, `Local State` or the keyring, and
//! the host passes what Electron's `safeStorage.isEncryptionAvailable()` said; when Rust cannot get the same key,
//! the call fails with [`SafeStorageError::KeyUnavailable`] so that the host can run its own code.
pub mod crypto;
pub mod keychain;
pub mod keyring;
pub mod local_state;
pub mod secret_storage;

use std::sync::{Arc, Mutex};

/// The texts Electron's `safeStorage` throws.
pub mod texts {
    pub const NOT_READY: &str = "safeStorage cannot be used before app is ready";
    pub const ENCRYPT_UNAVAILABLE: &str =
        "Error while encrypting the text provided to safeStorage.encryptString. Encryption is not available.";
    pub const ENCRYPT_FAILED: &str = "Error while encrypting the text provided to safeStorage.encryptString.";
    pub const DECRYPT_UNAVAILABLE: &str =
        "Error while decrypting the ciphertext provided to safeStorage.decryptString. Decryption is not available.";
    pub const NOT_ENCRYPTED: &str = "Error while decrypting the ciphertext provided to safeStorage.decryptString. \
                                     Ciphertext does not appear to be encrypted.";
    pub const DECRYPT_FAILED: &str = "Error while decrypting the ciphertext provided to safeStorage.decryptString.";
}

/// The three platforms, with Node's `process.platform` names.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Platform {
    Mac,
    Windows,
    Linux,
}

impl Platform {
    /// The platform of this build (other Unix systems count as Linux, like Electron's POSIX OSCrypt).
    pub fn current() -> Self {
        if cfg!(target_os = "macos") {
            Self::Mac
        } else if cfg!(windows) {
            Self::Windows
        } else {
            Self::Linux
        }
    }
    pub fn parse(name: &str) -> Option<Self> {
        match name {
            "darwin" => Some(Self::Mac),
            "win32" => Some(Self::Windows),
            "linux" => Some(Self::Linux),
            _ => None,
        }
    }
    pub fn node_name(self) -> &'static str {
        match self {
            Self::Mac => "darwin",
            Self::Windows => "win32",
            Self::Linux => "linux",
        }
    }
}

/// What OSCrypt holds after its key derivation.
#[derive(Clone)]
pub enum OsCryptKeys {
    /// macOS: the AES-128 key from the Keychain password.
    Mac([u8; 16]),
    /// Linux: the v11 key from the keyring password; `None` when no keyring backend gave one (then only `v10`,
    /// the fixed key, works, and OSCrypt reports encryption as not available).
    Linux(Option<[u8; 16]>),
    /// Windows: the `Local State` master key, and DPAPI for blobs without the `v10` prefix.
    Windows([u8; 32], Arc<dyn local_state::Dpapi>),
}

impl std::fmt::Debug for OsCryptKeys {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Never print key bytes.
        f.write_str(match self {
            Self::Mac(_) => "OsCryptKeys::Mac(..)",
            Self::Linux(Some(_)) => "OsCryptKeys::Linux(v11)",
            Self::Linux(None) => "OsCryptKeys::Linux(v10 only)",
            Self::Windows(..) => "OsCryptKeys::Windows(..)",
        })
    }
}

impl OsCryptKeys {
    /// macOS `OSCryptImpl::DeriveKey` from the Keychain password.
    pub fn mac_from_password(password: &[u8]) -> Self {
        Self::Mac(crypto::derive_key(password, crypto::MAC_ITERATIONS))
    }
    /// Linux `OSCryptImpl::DeriveV11Key` from the keyring password (None: no keyring password).
    pub fn linux_from_password(password: Option<&[u8]>) -> Self {
        Self::Linux(password.map(|p| crypto::derive_key(p, crypto::LINUX_ITERATIONS)))
    }

    /// `OSCrypt::IsEncryptionAvailable()` once the key derivation ran.
    pub fn available(&self) -> bool {
        !matches!(self, Self::Linux(None))
    }

    /// `OSCrypt::EncryptString`. None when sealing fails (never for these ciphers).
    pub fn encrypt(&self, plain: &[u8]) -> Option<Vec<u8>> {
        match self {
            // macOS and Linux keep the empty text empty.
            Self::Mac(_) | Self::Linux(_) if plain.is_empty() => Some(Vec::new()),
            Self::Mac(key) => Some(prefixed(crypto::V10, crypto::cbc_encrypt(key, plain))),
            Self::Linux(Some(key)) => Some(prefixed(crypto::V11, crypto::cbc_encrypt(key, plain))),
            Self::Linux(None) => Some(prefixed(crypto::V10, crypto::cbc_encrypt(&crypto::LINUX_V10_KEY, plain))),
            Self::Windows(key, _) => Some(crypto::gcm_seal(key, plain, None)),
        }
    }

    /// `OSCrypt::DecryptString`. None when OSCrypt returns false.
    pub fn decrypt(&self, blob: &[u8]) -> Option<Vec<u8>> {
        if blob.is_empty() && !matches!(self, Self::Windows(..)) {
            return Some(Vec::new());
        }
        match self {
            Self::Mac(key) => blob.strip_prefix(crypto::V10).and_then(|body| crypto::cbc_decrypt(key, body)),
            Self::Linux(v11) => {
                let (key, body) = match (blob.strip_prefix(crypto::V10), blob.strip_prefix(crypto::V11)) {
                    (Some(body), _) => (crypto::LINUX_V10_KEY, body),
                    (None, Some(body)) => ((*v11)?, body),
                    (None, None) => return None,
                };
                crypto::cbc_decrypt(&key, body).or_else(|| crypto::cbc_decrypt(&crypto::LINUX_EMPTY_KEY, body))
            }
            Self::Windows(key, dpapi) => match blob.strip_prefix(crypto::V10) {
                Some(body) => crypto::gcm_open(key, body),
                None => dpapi.unprotect(blob).ok(),
            },
        }
    }
}

fn prefixed(prefix: &[u8; 3], body: Vec<u8>) -> Vec<u8> {
    let mut out = Vec::with_capacity(prefix.len() + body.len());
    out.extend_from_slice(prefix);
    out.extend(body);
    out
}

/// Gets the OSCrypt keys: reads (owner mode: and makes) the Keychain item, `Local State` key or keyring password.
/// `Err` means OSCrypt has no key: macOS and Windows then report encryption as not available.
pub type KeyLoader = Box<dyn Fn() -> Result<OsCryptKeys, String> + Send + Sync>;

/// A failure of [`SafeStorage`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SafeStorageError {
    /// What Electron's `safeStorage` throws ([`texts`]).
    Thrown(String),
    /// Hosted mode: Electron has a key but Rust could not get the same one (for example the Keychain prompt was
    /// denied). Nothing was done; the host should run its own code.
    KeyUnavailable(String),
}

/// What the host says about the app, for one call.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HostState {
    /// `app.isReady()`.
    pub ready: bool,
    /// Hosted mode: what Electron's `safeStorage.isEncryptionAvailable()` returned. `None`: owner mode, Rust's own
    /// key decides.
    pub available: Option<bool>,
}

impl HostState {
    pub const OWNER_READY: Self = Self { ready: true, available: None };
}

pub struct SafeStorage {
    loader: KeyLoader,
    keys: Mutex<Option<Result<OsCryptKeys, String>>>,
    /// Linux `safeStorage.setUsePlainTextEncryption(true)` with the `basic_text` backend: `v10` counts as available.
    linux_plain_text: bool,
}

impl SafeStorage {
    pub fn new(loader: KeyLoader) -> Self {
        Self { loader, keys: Mutex::new(None), linux_plain_text: false }
    }
    /// Linux only: `setUsePlainTextEncryption(true)` while `getSelectedStorageBackend()` is `basic_text`.
    pub fn with_linux_plain_text(mut self, on: bool) -> Self {
        self.linux_plain_text = on;
        self
    }

    /// Runs the key derivation once and gives its result.
    pub fn keys(&self) -> Result<OsCryptKeys, String> {
        let mut slot = self.keys.lock().unwrap_or_else(|e| e.into_inner());
        slot.get_or_insert_with(|| (self.loader)()).clone()
    }

    pub fn read_again(&self) {
        let mut slot = self.keys.lock().unwrap_or_else(|e| e.into_inner());
        if slot.as_ref().is_some_and(|result| !result.as_ref().is_ok_and(OsCryptKeys::available)) {
            *slot = None;
        }
    }

    pub fn store_silent(&self) -> bool {
        matches!(self.keys(), Err(reason) if reason == keyring::NO_ANSWER)
    }

    fn own_available(&self) -> bool {
        self.linux_plain_text || self.keys().is_ok_and(|k| k.available())
    }

    /// `safeStorage.isEncryptionAvailable()`.
    pub fn is_encryption_available(&self, host: HostState) -> bool {
        host.ready && host.available.unwrap_or_else(|| self.own_available())
    }

    /// The keys for a call that Electron would run: in hosted mode they must give what Electron has.
    fn keys_for_call(&self) -> Result<OsCryptKeys, SafeStorageError> {
        match self.keys() {
            Ok(keys) if keys.available() || self.linux_plain_text => Ok(keys),
            Ok(_) => Err(SafeStorageError::KeyUnavailable("The system keyring gave no key.".to_owned())),
            Err(reason) => Err(SafeStorageError::KeyUnavailable(reason)),
        }
    }

    /// Hosted mode: gets the key now when Electron has one (the macOS Keychain prompt for the Rust binary shows here,
    /// before any change). `Err` with the reason when Rust cannot get the same key.
    pub fn prepare(&self, host: HostState) -> Result<(), String> {
        if !self.is_encryption_available(host) {
            return Ok(());
        }
        self.keys_for_call().map(|_| ()).map_err(|error| match error {
            SafeStorageError::KeyUnavailable(reason) | SafeStorageError::Thrown(reason) => reason,
        })
    }

    fn unavailable(host: HostState, text: &str) -> SafeStorageError {
        SafeStorageError::Thrown(if host.ready { text } else { texts::NOT_READY }.to_owned())
    }

    /// `safeStorage.encryptString(plaintext)`.
    pub fn encrypt_string(&self, plain: &str, host: HostState) -> Result<Vec<u8>, SafeStorageError> {
        if !self.is_encryption_available(host) {
            return Err(Self::unavailable(host, texts::ENCRYPT_UNAVAILABLE));
        }
        let keys = self.keys_for_call()?;
        keys.encrypt(plain.as_bytes()).ok_or_else(|| SafeStorageError::Thrown(texts::ENCRYPT_FAILED.to_owned()))
    }

    /// `safeStorage.decryptString(buffer)`: the bytes as UTF-8, bad sequences as U+FFFD (V8's string rule).
    pub fn decrypt_string(&self, blob: &[u8], host: HostState) -> Result<String, SafeStorageError> {
        if !self.is_encryption_available(host) {
            return Err(Self::unavailable(host, texts::DECRYPT_UNAVAILABLE));
        }
        if blob.is_empty() {
            return Ok(String::new());
        }
        if !blob.starts_with(crypto::V10) && !blob.starts_with(crypto::V11) {
            return Err(SafeStorageError::Thrown(texts::NOT_ENCRYPTED.to_owned()));
        }
        let keys = self.keys_for_call()?;
        keys.decrypt(blob)
            .map(|plain| String::from_utf8_lossy(&plain).into_owned())
            .ok_or_else(|| SafeStorageError::Thrown(texts::DECRYPT_FAILED.to_owned()))
    }
}

/// Where the system keys of one app are (all fields are what the Electron app uses).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct SystemKeys {
    pub platform: Platform,
    /// `app.getName()` (Keychain service and account, libsecret `application`, KWallet app id).
    pub app_name: String,
    /// `app.getPath("userData")`: Windows reads `Local State` there.
    pub user_data: std::path::PathBuf,
    /// Linux: the backend Electron chose (`safeStorage.getSelectedStorageBackend()`), or None to choose it here
    /// the way Electron does (`keyring::electron_backend`).
    pub linux_backend: Option<keyring::LinuxBackend>,
    /// Owner mode: make the key when it is missing (and the Windows audit re-wrap). False in hosted mode.
    pub create: bool,
}

impl SystemKeys {
    /// The loader of the real key store of this OS. A `platform` that is not this build's OS has no key store.
    pub fn loader(self) -> KeyLoader {
        Box::new(move || self.load())
    }

    fn load(&self) -> Result<OsCryptKeys, String> {
        if self.platform != Platform::current() {
            return Err(format!("There is no {} key store on this system.", self.platform.node_name()));
        }
        match self.platform {
            Platform::Mac => self.load_mac(),
            Platform::Windows => self.load_windows(),
            Platform::Linux => self.load_linux(),
        }
    }

    #[cfg(target_os = "macos")]
    fn load_mac(&self) -> Result<OsCryptKeys, String> {
        let names = keychain::KeychainNames::for_app(&self.app_name);
        let password = keychain::safe_storage_password(&keychain::SystemKeychain, &names, self.create)?;
        if password.is_empty() {
            return Err("The Keychain password is empty.".to_owned());
        }
        Ok(OsCryptKeys::mac_from_password(&password))
    }
    #[cfg(not(target_os = "macos"))]
    fn load_mac(&self) -> Result<OsCryptKeys, String> {
        Err("There is no Keychain on this system.".to_owned())
    }

    #[cfg(windows)]
    fn load_windows(&self) -> Result<OsCryptKeys, String> {
        let dpapi: Arc<dyn local_state::Dpapi> = Arc::new(local_state::SystemDpapi);
        let path = self.user_data.join(local_state::LOCAL_STATE_FILE);
        let key = local_state::master_key(&path, dpapi.as_ref(), self.create)?;
        Ok(OsCryptKeys::Windows(key, dpapi))
    }
    #[cfg(not(windows))]
    fn load_windows(&self) -> Result<OsCryptKeys, String> {
        Err("There is no DPAPI on this system.".to_owned())
    }

    fn load_linux(&self) -> Result<OsCryptKeys, String> {
        let backend = self.linux_backend.unwrap_or_else(|| keyring::app_backend(|name| std::env::var(name).ok()));
        // A keyring failure leaves OSCrypt with v10 only (and "not available").
        match keyring::system_password(backend, &self.app_name, self.create) {
            Err(reason) if reason == keyring::NO_ANSWER => Err(reason),
            answer => Ok(OsCryptKeys::linux_from_password(answer.ok().flatten().as_deref())),
        }
    }
}

/// Keys from a fixed password for tests and the Electron fixtures (never a real key store): macOS and Linux derive
/// their key from `password` as if the Keychain or keyring held it; Windows uses PBKDF2-HMAC-SHA1(password,
/// "saltysalt", 1, 32) as the `Local State` key and has no DPAPI.
pub fn test_keys(platform: Platform, password: &str) -> OsCryptKeys {
    match platform {
        Platform::Mac => OsCryptKeys::mac_from_password(password.as_bytes()),
        Platform::Linux => OsCryptKeys::linux_from_password((!password.is_empty()).then_some(password.as_bytes())),
        Platform::Windows => {
            let mut key = [0u8; 32];
            pbkdf2::pbkdf2_hmac::<sha1::Sha1>(password.as_bytes(), b"saltysalt", 1, &mut key);
            OsCryptKeys::Windows(key, Arc::new(local_state::NoDpapi))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    const READY: HostState = HostState::OWNER_READY;

    fn thrown<T>(text: &str) -> Result<T, SafeStorageError> {
        Err(SafeStorageError::Thrown(text.to_owned()))
    }

    fn counted(result: Result<OsCryptKeys, String>) -> (SafeStorage, Arc<AtomicUsize>) {
        let calls = Arc::new(AtomicUsize::new(0));
        let seen = calls.clone();
        let storage = SafeStorage::new(Box::new(move || {
            seen.fetch_add(1, Ordering::SeqCst);
            result.clone()
        }));
        (storage, calls)
    }

    #[test]
    fn mac_round_trip_layout_and_empty_text() {
        let (storage, calls) = counted(Ok(test_keys(Platform::Mac, "mock_password")));
        let blob = storage.encrypt_string("hello secret", READY).unwrap();
        assert_eq!(&blob[..3], b"v10");
        assert_eq!(blob.len(), 3 + 16);
        assert_eq!(storage.decrypt_string(&blob, READY).unwrap(), "hello secret");
        assert_eq!(storage.encrypt_string("", READY).unwrap(), b"");
        assert_eq!(storage.decrypt_string(b"", READY).unwrap(), "");
        assert_eq!(calls.load(Ordering::SeqCst), 1, "the key is derived once");
    }

    #[test]
    fn electron_error_texts() {
        let (storage, _) = counted(Ok(test_keys(Platform::Mac, "mock_password")));
        assert_eq!(storage.decrypt_string(b"plain text", READY), thrown(texts::NOT_ENCRYPTED));
        assert_eq!(storage.decrypt_string(b"obk1....", READY), thrown(texts::NOT_ENCRYPTED));
        assert_eq!(storage.decrypt_string(b"v10", READY), thrown(texts::DECRYPT_FAILED));
        // macOS OSCrypt has no v11: Electron lets it through, OSCrypt fails it.
        assert_eq!(storage.decrypt_string(b"v11abcdefghijklmnop", READY), thrown(texts::DECRYPT_FAILED));
        let not_ready = HostState { ready: false, available: None };
        assert_eq!(storage.encrypt_string("x", not_ready), thrown(texts::NOT_READY));
        assert_eq!(storage.decrypt_string(b"v10", not_ready), thrown(texts::NOT_READY));
        assert!(!storage.is_encryption_available(not_ready));
    }

    #[test]
    fn a_failed_derivation_is_kept() {
        let (storage, calls) = counted(Err("denied".to_owned()));
        assert!(!storage.is_encryption_available(READY));
        assert_eq!(storage.encrypt_string("x", READY), thrown(texts::ENCRYPT_UNAVAILABLE));
        assert_eq!(storage.decrypt_string(b"v10abc", READY), thrown(texts::DECRYPT_UNAVAILABLE));
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn a_failed_derivation_runs_again_only_when_asked() {
        let calls = Arc::new(AtomicUsize::new(0));
        let seen = calls.clone();
        let storage = SafeStorage::new(Box::new(move || match seen.fetch_add(1, Ordering::SeqCst) {
            0 => Err("locked".to_owned()),
            _ => Ok(test_keys(Platform::Mac, "mock_password")),
        }));
        assert!(!storage.is_encryption_available(READY));
        assert!(storage.keys().is_err());
        storage.read_again();
        assert!(storage.is_encryption_available(READY));
        storage.read_again();
        assert!(storage.keys().is_ok());
        assert_eq!(calls.load(Ordering::SeqCst), 2, "a key that was read is kept");
    }

    #[test]
    fn hosted_mode_follows_the_host_and_reports_a_missing_key() {
        let (storage, calls) = counted(Err("The Keychain prompt was denied.".to_owned()));
        let hosted = HostState { ready: true, available: Some(true) };
        assert!(storage.is_encryption_available(hosted));
        assert_eq!(storage.encrypt_string("x", hosted), Err(SafeStorageError::KeyUnavailable("The Keychain prompt was denied.".into())));
        // When Electron has no key either, Rust throws Electron's text and never asks the key store.
        let (storage, calls_off) = counted(Ok(test_keys(Platform::Mac, "pw")));
        let off = HostState { ready: true, available: Some(false) };
        assert_eq!(storage.encrypt_string("x", off), Err(SafeStorageError::Thrown(texts::ENCRYPT_UNAVAILABLE.into())));
        assert_eq!(calls_off.load(Ordering::SeqCst), 0);
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert_eq!(storage.prepare(off), Ok(()));
        let (denied, _) = counted(Err("denied".to_owned()));
        assert_eq!(denied.prepare(hosted), Err("denied".to_owned()));
        let (granted, _) = counted(Ok(test_keys(Platform::Mac, "pw")));
        assert_eq!(granted.prepare(hosted), Ok(()));
    }

    #[test]
    fn linux_v10_v11_and_empty_key_retry() {
        let v11 = test_keys(Platform::Linux, "keyring password");
        let blob = v11.encrypt(b"secret").unwrap();
        assert_eq!(&blob[..3], b"v11");
        assert_eq!(v11.decrypt(&blob).unwrap(), b"secret");
        let v10_only = test_keys(Platform::Linux, "");
        assert!(!v10_only.available());
        let blob10 = v10_only.encrypt(b"secret").unwrap();
        assert_eq!(&blob10[..3], b"v10");
        assert_eq!(crypto::cbc_decrypt(&crypto::LINUX_V10_KEY, &blob10[3..]).unwrap(), b"secret");
        // Both read v10; only the keyring key reads v11.
        assert_eq!(v11.decrypt(&blob10).unwrap(), b"secret");
        assert_eq!(v10_only.decrypt(&blob), None);
        // Data sealed with the empty key (crbug.com/40055416) still opens.
        let empty = prefixed(crypto::V11, crypto::cbc_encrypt(&crypto::LINUX_EMPTY_KEY, b"old"));
        assert_eq!(v11.decrypt(&empty).unwrap(), b"old");
        assert_eq!(v11.encrypt(b"").unwrap(), b"");
    }

    #[test]
    fn linux_plain_text_mode_makes_v10_available() {
        let storage = SafeStorage::new(Box::new(|| Ok(OsCryptKeys::Linux(None)))).with_linux_plain_text(true);
        assert!(storage.is_encryption_available(READY));
        let blob = storage.encrypt_string("x", READY).unwrap();
        assert_eq!(&blob[..3], b"v10");
        let plain = SafeStorage::new(Box::new(|| Ok(OsCryptKeys::Linux(None))));
        assert!(!plain.is_encryption_available(READY));
    }

    #[test]
    fn windows_gcm_and_dpapi_fallback() {
        let keys = test_keys(Platform::Windows, "pw");
        let blob = keys.encrypt(b"").unwrap();
        assert_eq!(blob.len(), 3 + 12 + 16, "Windows seals the empty text too");
        assert_eq!(keys.decrypt(&blob).unwrap(), b"");
        // No v10 prefix: DPAPI of the whole blob, which fails here.
        assert_eq!(keys.decrypt(b"v11whatever"), None);
        let (storage, _) = counted(Ok(test_keys(Platform::Windows, "pw")));
        assert_eq!(storage.decrypt_string(&storage.encrypt_string("wé", READY).unwrap(), READY).unwrap(), "wé");
    }

    #[test]
    fn decrypted_bytes_become_text_like_v8() {
        let keys = test_keys(Platform::Mac, "mock_password");
        let OsCryptKeys::Mac(key) = keys else { unreachable!() };
        let (storage, _) = counted(Ok(test_keys(Platform::Mac, "mock_password")));
        let blob = prefixed(crypto::V10, crypto::cbc_encrypt(&key, &[0x61, 0xff, 0xfe, 0x41, 0xc3]));
        assert_eq!(storage.decrypt_string(&blob, READY).unwrap(), "a\u{fffd}\u{fffd}A\u{fffd}");
    }

    #[test]
    fn a_foreign_platform_has_no_key_store() {
        let other = if Platform::current() == Platform::Mac { Platform::Windows } else { Platform::Mac };
        let keys = SystemKeys { platform: other, app_name: "x".into(), user_data: "/nonexistent".into(), linux_backend: None, create: false };
        assert!(keys.loader()().is_err());
    }

    #[test]
    fn platform_names() {
        for name in ["darwin", "win32", "linux"] {
            assert_eq!(Platform::parse(name).unwrap().node_name(), name);
        }
        assert_eq!(Platform::parse("freebsd"), None);
        assert_eq!(format!("{:?}", test_keys(Platform::Mac, "pw")), "OsCryptKeys::Mac(..)");
    }
}
