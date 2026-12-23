//! Linux Secret Service (freedesktop D-Bus API: GNOME Keyring, KWallet, KeePassXC), pure Rust through zbus.
//!
//! Why this and not the `keyring` crate's `linux-native` store alone: that one is the kernel keyutils session
//! keyring, which does not survive a reboot. The Secret Service is the persistent store. [`crate::secrets`] uses this
//! module first and falls back to keyutils only when no Secret Service answers (headless box, no session bus).
//!
//! It also answers the one question the `keyring` crate cannot: the password that Electron's `safeStorage` (Chromium
//! os_crypt, `v11` blobs) keeps in the Secret Service, found by Chromium's own attribute (`application` = app name;
//! libsecret schema `chrome_libsecret_os_crypt_password_v2`, label "Chromium Safe Storage", which every Chromium app
//! shares, so the label is never used to find it). The app's own items carry `application` too; they are skipped.
//!
//! This code compiles on every platform with `--features linux-secrets` (macOS and Windows CI check it that way) but
//! it only RUNS on Linux with a session bus. The real-store test below runs only when `CODEBOT_OS_KEYRING_TESTS=1`
//! (the Rust workflow starts a session bus and an unlocked gnome-keyring). Not run on real hardware by this work:
//! see 69bec9a41:docs/rust-migration/status/core-shell.md.

use crate::secret_bus::{self, ANSWER_LIMIT, PROMPT_LIMIT};
use crate::secrets::SecretError;
use secret_service::{Error as ServiceError, Item, SecretService};
use std::collections::HashMap;
use std::future::Future;
use std::time::Duration;

/// Attribute the app sets on its own items so a user can find them in Seahorse or KWalletManager.
pub const APPLICATION: &str = "OpenBot Code";
const CONTENT_TYPE: &str = "text/plain";

fn failed(error: ServiceError) -> SecretError {
    SecretError::Keyring(error.to_string())
}

/// Attributes that identify one stored secret (the same two names the `keyring` crate uses).
fn attributes<'a>(service: &'a str, account: &'a str) -> HashMap<&'a str, &'a str> {
    HashMap::from([("service", service), ("username", account), ("application", APPLICATION)])
}

fn label(service: &str, account: &str) -> String {
    format!("{service} ({account})")
}

/// True for the items of [`SecretServiceStore`] (they have the `service` and `username` attributes), which share
/// the `application` attribute with Chromium's os_crypt item.
fn is_own_item(attributes: &HashMap<String, String>) -> bool {
    attributes.contains_key("service") && attributes.contains_key("username")
}

async fn connect() -> Result<SecretService<'static>, SecretError> {
    crate::system_key_store::check().map_err(SecretError::Unavailable)?;
    secret_bus::connect().await.map_err(|refusal| SecretError::Unavailable(refusal.to_string()))
}

async fn answered<T>(limit: Duration, call: impl Future<Output = Result<T, ServiceError>>) -> Result<T, SecretError> {
    secret_bus::within(limit, call).await.map_err(|refusal| SecretError::Unavailable(refusal.to_string()))?.map_err(failed)
}

async fn secret_text(item: &Item<'_>) -> Result<String, SecretError> {
    answered(PROMPT_LIMIT, item.ensure_unlocked()).await?;
    let bytes = answered(ANSWER_LIMIT, item.get_secret()).await?;
    String::from_utf8(bytes).map_err(|_| SecretError::Decrypt)
}

/// Secrets owned by the Rust side, in the Secret Service. Never logs values.
pub struct SecretServiceStore {
    service: String,
}

impl SecretServiceStore {
    pub fn new(service: impl Into<String>) -> Self {
        Self { service: service.into() }
    }

    pub async fn set(&self, account: &str, value: &str) -> Result<(), SecretError> {
        let bus = connect().await?;
        let collection = answered(ANSWER_LIMIT, bus.get_default_collection()).await?;
        answered(PROMPT_LIMIT, collection.ensure_unlocked()).await?;
        let label = label(&self.service, account);
        let create = collection.create_item(&label, attributes(&self.service, account), value.as_bytes(), true, CONTENT_TYPE);
        answered(PROMPT_LIMIT, create).await?;
        Ok(())
    }

    pub async fn get(&self, account: &str) -> Result<Option<String>, SecretError> {
        let bus = connect().await?;
        let found = answered(ANSWER_LIMIT, bus.search_items(attributes(&self.service, account))).await?;
        match found.unlocked.first().or(found.locked.first()) {
            Some(item) => Ok(Some(secret_text(item).await?)),
            None => Ok(None),
        }
    }

    /// Returns whether an entry existed.
    pub async fn delete(&self, account: &str) -> Result<bool, SecretError> {
        let bus = connect().await?;
        let found = answered(ANSWER_LIMIT, bus.search_items(attributes(&self.service, account))).await?;
        let mut deleted = false;
        for item in found.unlocked.iter().chain(found.locked.iter()) {
            answered(PROMPT_LIMIT, item.ensure_unlocked()).await?;
            answered(PROMPT_LIMIT, item.delete()).await?;
            deleted = true;
        }
        Ok(deleted)
    }
}

/// The password Electron `safeStorage` keeps for `v11` blobs (Chromium os_crypt on Linux). `None` when there is no
/// such item (the blobs are then `v10`, which use the fixed password "peanuts").
pub async fn chromium_safe_storage_password(application: &str) -> Result<Option<String>, SecretError> {
    let bus = connect().await?;
    let found = answered(ANSWER_LIMIT, bus.search_items(HashMap::from([("application", application)]))).await?;
    for item in found.unlocked.iter().chain(found.locked.iter()) {
        if !is_own_item(&answered(ANSWER_LIMIT, item.get_attributes()).await?) {
            return Ok(Some(secret_text(item).await?));
        }
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn attributes_name_the_secret_and_the_app() {
        let attrs = attributes("svc", "acct");
        assert_eq!(attrs["service"], "svc");
        assert_eq!(attrs["username"], "acct");
        assert_eq!(attrs["application"], APPLICATION);
        assert_eq!(label("svc", "acct"), "svc (acct)");
    }

    /// Chromium's os_crypt item has only `application` (and libsecret's `xdg:schema`); the app's own items are skipped.
    #[test]
    fn the_os_crypt_item_is_not_one_of_the_apps_own_items() {
        let own: HashMap<String, String> =
            attributes("svc", "acct").into_iter().map(|(key, value)| (key.to_owned(), value.to_owned())).collect();
        assert!(is_own_item(&own));
        let chromium = HashMap::from([
            ("application".to_owned(), APPLICATION.to_owned()),
            ("xdg:schema".to_owned(), "chrome_libsecret_os_crypt_password_v2".to_owned()),
        ]);
        assert!(!is_own_item(&chromium));
    }

    /// Needs a session bus with an unlocked keyring: `CODEBOT_OS_KEYRING_TESTS=1` on a Linux box (the Rust workflow does).
    #[tokio::test]
    async fn secret_service_round_trip_with_test_service() {
        if std::env::var("CODEBOT_OS_KEYRING_TESTS").ok().as_deref() != Some("1") {
            return;
        }
        // This run asked for the real store (throwaway names only).
        crate::system_key_store::allow_system_key_store();
        let store = SecretServiceStore::new("codebot-os-test-service-delete-me");
        let account = format!("test-{}", std::process::id());
        store.set(&account, "not-a-real-secret").await.unwrap();
        assert_eq!(store.get(&account).await.unwrap().as_deref(), Some("not-a-real-secret"));
        store.set(&account, "second").await.unwrap();
        assert_eq!(store.get(&account).await.unwrap().as_deref(), Some("second"));
        assert!(store.delete(&account).await.unwrap());
        assert_eq!(store.get(&account).await.unwrap(), None);
        assert!(!store.delete(&account).await.unwrap());
    }
}
