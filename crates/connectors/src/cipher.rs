use codebot_services::secret_cipher::{AppCipher, KeySource, StorageParams, set_key_source};
use codebot_services::{Cipher, ServiceError};
use std::path::Path;
use std::sync::Arc;

pub const APP_NAME: &str = "OpenBot Code";
pub const KEY_FILE: &str = "secret-storage.key";
pub const TEST_PASSWORD_ENV: &str = "CODEBOT_SAFE_STORAGE_TEST_PASSWORD";

pub trait SecretCipher: Send + Sync {
    fn can_persist(&self) -> bool;
    fn encrypt(&self, plain: &str) -> Result<Vec<u8>, ServiceError>;
    fn decrypt(&self, sealed: &[u8]) -> Result<String, ServiceError>;
}

impl<T: Cipher + Sync> SecretCipher for T {
    fn can_persist(&self) -> bool {
        Cipher::can_persist(self)
    }
    fn encrypt(&self, plain: &str) -> Result<Vec<u8>, ServiceError> {
        Cipher::encrypt(self, plain)
    }
    fn decrypt(&self, sealed: &[u8]) -> Result<String, ServiceError> {
        Cipher::decrypt(self, sealed)
    }
}

pub fn choose_test_keys_in_test_mode() {
    if codebot_os::test_mode::on() {
        let password = std::env::var(TEST_PASSWORD_ENV).ok().filter(|password| !password.is_empty()).unwrap_or_else(|| "codebot-shell-test".to_owned());
        set_key_source(KeySource::Test(Some(password)));
    }
}

pub fn storage_params(user_data: &Path) -> StorageParams {
    StorageParams {
        platform: codebot_os::safe_storage::Platform::current(),
        app_name: APP_NAME.to_owned(),
        user_data: user_data.to_path_buf(),
        key_path: user_data.join(KEY_FILE),
        linux_backend: None,
        host: codebot_os::safe_storage::HostState { ready: true, available: None },
        unavailable_message: crate::text::text("error.app.secretStorageUnavailable"),
    }
}

pub fn app_cipher(user_data: &Path) -> Arc<dyn SecretCipher> {
    choose_test_keys_in_test_mode();
    Arc::new(AppCipher::open(&storage_params(user_data)))
}
