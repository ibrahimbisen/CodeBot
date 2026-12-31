//! The cipher of the stored session (`safeStorageCipher("error.app.macSecureStorageUnavailable")` and
//! `keyringChanged: () => secretStorage().madeKeyFile()` in `account-service-access.ts`).
use std::path::Path;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

use codebot_os::safe_storage::{HostState, Platform};
use codebot_services::Cipher;
use codebot_services::secret_cipher::{AppCipher, StorageParams};

use crate::errors::AuthError;
use crate::texts;

pub const SECRET_STORAGE_KEY_FILE: &str = "secret-storage.key";
pub const APP_NAME: &str = "OpenBot Code";

/// What the account needs of the app's secret storage. Calls may block (the system key store).
pub trait SessionCipher: Send + Sync {
    fn can_persist(&self) -> bool;
    fn encrypt(&self, plain: &str) -> Result<Vec<u8>, AuthError>;
    fn decrypt(&self, sealed: &[u8]) -> Result<String, AuthError>;
    /// `secretStorage().madeKeyFile()`: this process made a new key file.
    fn keyring_changed(&self) -> bool;
    fn store_silent(&self) -> bool {
        false
    }
    fn read_again(&self) {}
}

/// The app's cipher: Electron's `safeStorage` key and `<userData>/secret-storage.key`, the same bytes as Electron.
pub struct AppSessionCipher {
    cipher: AppCipher,
    made_key_file: AtomicBool,
    calls: Mutex<()>,
}

impl AppSessionCipher {
    pub fn new(user_data: &Path) -> Self {
        let params = StorageParams {
            platform: Platform::current(),
            app_name: APP_NAME.to_owned(),
            user_data: user_data.to_path_buf(),
            key_path: user_data.join(SECRET_STORAGE_KEY_FILE),
            linux_backend: None,
            host: HostState { ready: true, available: None },
            unavailable_message: texts::MAC_SECURE_STORAGE_UNAVAILABLE.to_owned(),
        };
        Self::from_cipher(AppCipher::open(&params))
    }

    /// The app's cipher as the core makes it (`channels::Context::cipher(MAC_SECURE_STORAGE_UNAVAILABLE)`).
    pub fn from_cipher(cipher: AppCipher) -> Self {
        Self { cipher, made_key_file: AtomicBool::new(false), calls: Mutex::new(()) }
    }

    /// Electron's flag stays set for the life of the process; the Rust storage gives it once.
    fn note_key_file(&self) {
        if !self.cipher.key_file_made().is_null() {
            self.made_key_file.store(true, Ordering::SeqCst);
        }
    }
}

impl SessionCipher for AppSessionCipher {
    fn can_persist(&self) -> bool {
        self.cipher.can_persist()
    }

    fn encrypt(&self, plain: &str) -> Result<Vec<u8>, AuthError> {
        let _call = self.calls.lock().unwrap_or_else(|e| e.into_inner());
        let result = self.cipher.encrypt(plain).map_err(|error| AuthError::Message(error.message));
        self.note_key_file();
        result
    }

    fn decrypt(&self, sealed: &[u8]) -> Result<String, AuthError> {
        let _call = self.calls.lock().unwrap_or_else(|e| e.into_inner());
        let result = self.cipher.decrypt(sealed).map_err(|error| AuthError::Message(error.message));
        self.note_key_file();
        result
    }

    fn store_silent(&self) -> bool {
        self.cipher.store_silent()
    }

    fn read_again(&self) {
        self.cipher.read_again();
    }

    fn keyring_changed(&self) -> bool {
        self.note_key_file();
        self.made_key_file.load(Ordering::SeqCst)
    }
}
