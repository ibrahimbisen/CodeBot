//! Linux: which key store Electron's OSCrypt uses, and the v11 password in it.
//!
//! - Backend choice: `os_crypt::SelectBackend` and `base::nix::GetDesktopEnvironment` (key_storage_util_linux.cc,
//!   base/nix/xdg_util.cc), as Electron calls them in `ElectronBrowserMainParts::PostCreateMainMessageLoop`, and the
//!   app's own rule (`src/main/linux-password-store.ts`: libsecret where Chromium would use plain text).
//! - libsecret (`KeyStorageLibsecret`): schema `chrome_libsecret_os_crypt_password_v2` without name matching, the one
//!   attribute `application` = app name, label "Chromium Safe Storage", default collection, text secret: base64 of 16
//!   random bytes.
//! - KWallet (`KeyStorageKWallet`, `KWalletDBus`): kwalletd / kwalletd5 / kwalletd6 over D-Bus, the network wallet,
//!   folder "Chromium Keys", password entry "Chromium Safe Storage", app id = app name.
//!
//! With `create` false (hosted mode) nothing is written: no new password, folder or entry; a missing one is an error.
use std::path::Path;

/// `kFolderName` / `kKey` of a non-Chrome-branded build (Electron).
pub const KWALLET_FOLDER: &str = "Chromium Keys";
pub const KEY_NAME: &str = "Chromium Safe Storage";
pub const LIBSECRET_SCHEMA: &str = "chrome_libsecret_os_crypt_password_v2";
/// `kBackendPreferenceFileName`, read with `--enable-encryption-selection`.
pub const BACKEND_PREFERENCE_FILE: &str = "Disable Local Encryption";
pub const NO_ANSWER: &str = "The system password store did not answer.";

/// `os_crypt::SelectedLinuxBackend`, with the names of `safeStorage.getSelectedStorageBackend()`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LinuxBackend {
    BasicText,
    GnomeLibsecret,
    Kwallet,
    Kwallet5,
    Kwallet6,
}

impl LinuxBackend {
    pub fn name(self) -> &'static str {
        match self {
            Self::BasicText => "basic_text",
            Self::GnomeLibsecret => "gnome_libsecret",
            Self::Kwallet => "kwallet",
            Self::Kwallet5 => "kwallet5",
            Self::Kwallet6 => "kwallet6",
        }
    }
    pub fn parse(name: &str) -> Option<Self> {
        [Self::BasicText, Self::GnomeLibsecret, Self::Kwallet, Self::Kwallet5, Self::Kwallet6].into_iter().find(|b| b.name() == name)
    }
}

/// `base::nix::DesktopEnvironment`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DesktopEnvironment {
    Other,
    Cinnamon,
    Cosmic,
    Deepin,
    Gnome,
    Kde3,
    Kde4,
    Kde5,
    Kde6,
    Lxqt,
    Pantheon,
    Ukui,
    Unity,
    Xfce,
}

/// `base::nix::GetDesktopEnvironment` over an environment lookup.
pub fn desktop_environment(var: impl Fn(&str) -> Option<String>) -> DesktopEnvironment {
    use DesktopEnvironment as D;
    if let Some(current) = var("XDG_CURRENT_DESKTOP") {
        // Colon separated, in priority order; whitespace trimmed, empty parts skipped.
        for value in current.split(':').map(|v| v.trim_matches(|c: char| c.is_ascii_whitespace())).filter(|v| !v.is_empty()) {
            match value {
                "Unity" => {
                    let session = var("DESKTOP_SESSION").unwrap_or_default();
                    return if session.contains("gnome-fallback") { D::Gnome } else { D::Unity };
                }
                "Deepin" => return D::Deepin,
                "GNOME" => return D::Gnome,
                "X-Cinnamon" => return D::Cinnamon,
                "KDE" => {
                    return match var("KDE_SESSION_VERSION").as_deref() {
                        Some("5") => D::Kde5,
                        Some("6") => D::Kde6,
                        _ => D::Kde4,
                    };
                }
                "Pantheon" => return D::Pantheon,
                "XFCE" => return D::Xfce,
                "UKUI" => return D::Ukui,
                "LXQt" => return D::Lxqt,
                "COSMIC" => return D::Cosmic,
                _ => {}
            }
        }
    }
    let session = var("DESKTOP_SESSION").unwrap_or_default();
    match session.as_str() {
        "deepin" => return D::Deepin,
        "gnome" | "mate" => return D::Gnome,
        "kde4" | "kde-plasma" => return D::Kde4,
        "kde" => return if var("KDE_SESSION_VERSION").is_some() { D::Kde4 } else { D::Kde3 },
        "xubuntu" => return D::Xfce,
        "ukui" => return D::Ukui,
        s if s.contains("xfce") => return D::Xfce,
        _ => {}
    }
    if var("GNOME_DESKTOP_SESSION_ID").is_some() {
        return D::Gnome;
    }
    if var("KDE_FULL_SESSION").is_some() {
        return if var("KDE_SESSION_VERSION").is_some() { D::Kde4 } else { D::Kde3 };
    }
    D::Other
}

/// `os_crypt::SelectBackend(type, use_backend, desktop_env)`; `store` is the `--password-store` value.
pub fn select_backend(store: &str, use_backend: bool, desktop: DesktopEnvironment) -> LinuxBackend {
    use DesktopEnvironment as D;
    match store {
        "kwallet" => return LinuxBackend::Kwallet,
        "kwallet5" => return LinuxBackend::Kwallet5,
        "kwallet6" => return LinuxBackend::Kwallet6,
        "gnome-libsecret" => return LinuxBackend::GnomeLibsecret,
        "basic" => return LinuxBackend::BasicText,
        _ => {}
    }
    if !use_backend {
        return LinuxBackend::BasicText;
    }
    match desktop {
        D::Kde4 => LinuxBackend::Kwallet,
        D::Kde5 => LinuxBackend::Kwallet5,
        D::Kde6 => LinuxBackend::Kwallet6,
        D::Cinnamon | D::Deepin | D::Gnome | D::Pantheon | D::Ukui | D::Unity | D::Xfce | D::Cosmic => LinuxBackend::GnomeLibsecret,
        D::Kde3 | D::Lxqt | D::Other => LinuxBackend::BasicText,
    }
}

/// Electron's choice: `--password-store`, and with `--enable-encryption-selection` the preference file in the
/// session data folder (`GetBackendUse`: a backend is used unless the file exists).
pub fn electron_backend(store: &str, encryption_selection: bool, session_data: Option<&Path>, desktop: DesktopEnvironment) -> LinuxBackend {
    let use_backend = !encryption_selection || session_data.is_none_or(|folder| !folder.join(BACKEND_PREFERENCE_FILE).exists());
    select_backend(store, use_backend, desktop)
}

/// The backend of the app as `src/main/index.ts` starts Electron: no `--password-store` switch, except that
/// `configureLinuxPasswordStore` asks for libsecret where Chromium would choose plain text.
pub fn app_backend(var: impl Fn(&str) -> Option<String>) -> LinuxBackend {
    match select_backend("", true, desktop_environment(var)) {
        LinuxBackend::BasicText => LinuxBackend::GnomeLibsecret,
        chosen => chosen,
    }
}

// ---- libsecret --------------------------------------------------------------------------------------------------

/// The two libsecret calls of `KeyStorageLibsecret`.
pub trait SecretServiceCalls {
    /// `secret_service_search_sync` with `SECRET_SEARCH_UNLOCK | SECRET_SEARCH_LOAD_SECRETS` (one result): the secret
    /// of the first matching item, unlocked when it was locked.
    fn find_first(&self, attributes: &[(&str, &str)]) -> Result<Option<Vec<u8>>, String>;
    /// `secret_password_store_sync` into the default collection (replacing an item with the same attributes).
    fn store(&self, label: &str, attributes: &[(&str, &str)], secret: &str) -> Result<(), String>;
}

/// `KeyStorageLibsecret::GetKeyImpl`.
pub fn libsecret_key(calls: &dyn SecretServiceCalls, app_name: &str, create: bool) -> Result<Vec<u8>, String> {
    if let Some(secret) = calls.find_first(&[("application", app_name)])? {
        return Ok(secret);
    }
    if !create {
        return Err(format!("The keyring has no \"{KEY_NAME}\" item for {app_name}."));
    }
    let password = super::crypto::random_password();
    // libsecret adds the schema name to the stored attributes; the search above leaves it out (DONT_MATCH_NAME).
    calls.store(KEY_NAME, &[("application", app_name), ("xdg:schema", LIBSECRET_SCHEMA)], &password)?;
    Ok(password.into_bytes())
}

// ---- KWallet ----------------------------------------------------------------------------------------------------

/// `KWalletDBus::Error`: the call got no answer, or an answer of the wrong shape.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KWalletError {
    CannotContact,
    CannotRead,
}

/// The KWallet D-Bus calls of `KWalletDBus` (`org.kde.KWallet`). Handles are `i32`.
pub trait KWalletCalls {
    fn start_kwalletd(&self) -> bool;
    fn is_enabled(&self) -> Result<bool, KWalletError>;
    fn network_wallet(&self) -> Result<String, KWalletError>;
    fn open(&self, wallet: &str, app_id: &str) -> Result<i32, KWalletError>;
    fn has_folder(&self, handle: i32, folder: &str, app_id: &str) -> Result<bool, KWalletError>;
    fn create_folder(&self, handle: i32, folder: &str, app_id: &str) -> Result<bool, KWalletError>;
    fn has_entry(&self, handle: i32, folder: &str, key: &str, app_id: &str) -> Result<bool, KWalletError>;
    /// `entryType`: 1 is a password (`KWalletDBus::Type::kPassword`).
    fn entry_type(&self, handle: i32, folder: &str, key: &str, app_id: &str) -> Result<i32, KWalletError>;
    fn remove_entry(&self, handle: i32, folder: &str, key: &str, app_id: &str) -> Result<i32, KWalletError>;
    fn read_password(&self, handle: i32, folder: &str, key: &str, app_id: &str) -> Result<String, KWalletError>;
    /// `writePassword`: the KWallet return code (0 is success).
    fn write_password(&self, handle: i32, folder: &str, key: &str, password: &str, app_id: &str) -> Result<i32, KWalletError>;
    fn close(&self, handle: i32, force: bool, app_id: &str) -> Result<i32, KWalletError>;
}

const KWALLET_TYPE_PASSWORD: i32 = 1;

/// `KeyStorageKWallet::InitWallet` (+ the one retry after starting kwalletd) and `GetKeyImpl`.
pub fn kwallet_key(calls: &dyn KWalletCalls, app_name: &str, create: bool) -> Result<Vec<u8>, String> {
    let wallet = match init_wallet(calls) {
        Err(KWalletError::CannotContact) if calls.start_kwalletd() => init_wallet(calls),
        other => other,
    }
    .map_err(|_| "KWallet is not available.".to_owned())?;
    let failed = |step: &str| format!("KWallet {step} failed.");
    let handle = calls.open(&wallet, app_name).map_err(|_| failed("open"))?;
    // `kInvalidHandle`.
    if handle == -1 {
        return Err(failed("open"));
    }
    let result = kwallet_key_in(calls, handle, app_name, create);
    // The destructor closes the (shared) handle without force.
    let _ = calls.close(handle, false, app_name);
    result
}

fn init_wallet(calls: &dyn KWalletCalls) -> Result<String, KWalletError> {
    if !calls.is_enabled()? {
        return Err(KWalletError::CannotRead);
    }
    calls.network_wallet()
}

fn kwallet_key_in(calls: &dyn KWalletCalls, handle: i32, app_name: &str, create: bool) -> Result<Vec<u8>, String> {
    let failed = |step: &str| format!("KWallet {step} failed.");
    let missing = || format!("KWallet has no \"{KEY_NAME}\" entry for {app_name}.");
    if !calls.has_folder(handle, KWALLET_FOLDER, app_name).map_err(|_| failed("hasFolder"))? {
        if !create {
            return Err(missing());
        }
        if !calls.create_folder(handle, KWALLET_FOLDER, app_name).map_err(|_| failed("createFolder"))? {
            return Err(failed("createFolder"));
        }
    }
    let generate = || -> Result<Vec<u8>, String> {
        if !create {
            return Err(missing());
        }
        let password = super::crypto::random_password();
        match calls.write_password(handle, KWALLET_FOLDER, KEY_NAME, &password, app_name) {
            Ok(0) => Ok(password.into_bytes()),
            _ => Err(failed("writePassword")),
        }
    };
    if !calls.has_entry(handle, KWALLET_FOLDER, KEY_NAME, app_name).map_err(|_| failed("hasEntry"))? {
        return generate();
    }
    let kind = calls.entry_type(handle, KWALLET_FOLDER, KEY_NAME, app_name).map_err(|_| failed("entryType"))?;
    if kind != KWALLET_TYPE_PASSWORD {
        if !create {
            return Err(missing());
        }
        let _ = calls.remove_entry(handle, KWALLET_FOLDER, KEY_NAME, app_name);
        return generate();
    }
    let password = calls.read_password(handle, KWALLET_FOLDER, KEY_NAME, app_name).map_err(|_| failed("readPassword"))?;
    if password.is_empty() {
        return generate();
    }
    Ok(password.into_bytes())
}

// ---- the system calls -------------------------------------------------------------------------------------------

/// The v11 password of `backend` for `app_name` (`KeyStorageLinux::GetKey`). `Ok(None)` for `basic_text`.
pub fn system_password(backend: LinuxBackend, app_name: &str, create: bool) -> Result<Option<Vec<u8>>, String> {
    if backend == LinuxBackend::BasicText {
        return Ok(None);
    }
    crate::system_key_store::check()?;
    dbus::password(backend, app_name, create).map(Some)
}

#[cfg(any(target_os = "linux", feature = "linux-secrets"))]
mod dbus {
    //! The D-Bus side, on a thread of its own with a one-thread tokio runtime (the callers are plain threads, a tokio
    //! blocking thread or the probe's main thread). Chromium waits 25 s for a KWallet answer (the D-Bus default).
    use super::{KWalletCalls, KWalletError, LinuxBackend, NO_ANSWER, SecretServiceCalls};
    use crate::secret_bus::{self, ANSWER_LIMIT, PROMPT_LIMIT};
    use std::cell::Cell;
    use std::collections::HashMap;
    use std::future::Future;
    use std::time::Duration;

    const TIMEOUT: Duration = Duration::from_secs(25);

    pub fn password(backend: LinuxBackend, app_name: &str, create: bool) -> Result<Vec<u8>, String> {
        let app_name = app_name.to_owned();
        std::thread::spawn(move || {
            let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().map_err(|e| e.to_string())?;
            match backend {
                LinuxBackend::GnomeLibsecret => {
                    let service = runtime.block_on(secret_bus::connect()).map_err(|refusal| match refusal {
                        secret_bus::Refusal::Silent => NO_ANSWER.to_owned(),
                        secret_bus::Refusal::Failed(e) => format!("The Secret Service is not available: {e}"),
                    })?;
                    super::libsecret_key(&Libsecret { runtime: &runtime, service }, &app_name, create)
                }
                _ => {
                    let (service, path) = match backend {
                        LinuxBackend::Kwallet6 => ("org.kde.kwalletd6", "/modules/kwalletd6"),
                        LinuxBackend::Kwallet5 => ("org.kde.kwalletd5", "/modules/kwalletd5"),
                        _ => ("org.kde.kwalletd", "/modules/kwalletd"),
                    };
                    let daemon = &service["org.kde.".len()..];
                    let connection = runtime
                        .block_on(async { zbus::connection::Builder::session()?.method_timeout(TIMEOUT).build().await })
                        .map_err(|e| format!("The D-Bus session bus is not available: {e}"))?;
                    let wallet = KWallet { runtime: &runtime, connection, service, path, daemon, silent: Cell::new(false) };
                    let key = super::kwallet_key(&wallet, &app_name, create);
                    if wallet.silent.get() { Err(NO_ANSWER.to_owned()) } else { key }
                }
            }
        })
        .join()
        .map_err(|_| "The keyring thread stopped.".to_owned())?
    }

    struct Libsecret<'a> {
        runtime: &'a tokio::runtime::Runtime,
        service: secret_service::SecretService<'a>,
    }

    impl Libsecret<'_> {
        fn answered<T, E: std::fmt::Display>(&self, limit: Duration, call: impl Future<Output = Result<T, E>>) -> Result<T, String> {
            self.runtime
                .block_on(secret_bus::within(limit, call))
                .map_err(|_| NO_ANSWER.to_owned())?
                .map_err(|error| error.to_string())
        }
    }

    impl SecretServiceCalls for Libsecret<'_> {
        fn find_first(&self, attributes: &[(&str, &str)]) -> Result<Option<Vec<u8>>, String> {
            let attributes: HashMap<&str, &str> = attributes.iter().copied().collect();
            let found = self.answered(ANSWER_LIMIT, self.service.search_items(attributes))?;
            let Some(item) = found.unlocked.first().or(found.locked.first()) else { return Ok(None) };
            self.answered(PROMPT_LIMIT, item.ensure_unlocked())?;
            self.answered(ANSWER_LIMIT, item.get_secret()).map(Some)
        }
        fn store(&self, label: &str, attributes: &[(&str, &str)], secret: &str) -> Result<(), String> {
            let collection = self.answered(ANSWER_LIMIT, self.service.get_default_collection())?;
            self.answered(PROMPT_LIMIT, collection.ensure_unlocked())?;
            let attributes: HashMap<&str, &str> = attributes.iter().copied().collect();
            self.answered(PROMPT_LIMIT, collection.create_item(label, attributes, secret.as_bytes(), true, "text/plain")).map(|_| ())
        }
    }

    struct KWallet<'a> {
        runtime: &'a tokio::runtime::Runtime,
        connection: zbus::Connection,
        service: &'static str,
        path: &'static str,
        daemon: &'static str,
        silent: Cell<bool>,
    }

    impl KWallet<'_> {
        fn call<B, R>(&self, method: &str, body: &B) -> Result<R, KWalletError>
        where
            B: serde::Serialize + zbus::zvariant::DynamicType,
            R: for<'d> zbus::zvariant::DynamicDeserialize<'d>,
        {
            let limit = if matches!(method, "isEnabled" | "networkWallet") { ANSWER_LIMIT } else { TIMEOUT };
            self.runtime.block_on(async {
                let call = self.connection.call_method(Some(self.service), self.path, Some("org.kde.KWallet"), method, body);
                let Ok(reply) = secret_bus::within(limit, call).await else {
                    self.silent.set(true);
                    return Err(KWalletError::CannotRead);
                };
                let reply = reply.map_err(|_| KWalletError::CannotContact)?;
                reply.body().deserialize::<R>().map_err(|_| KWalletError::CannotRead)
            })
        }
    }

    impl KWalletCalls for KWallet<'_> {
        fn start_kwalletd(&self) -> bool {
            self.runtime.block_on(async {
                let empty: Vec<String> = Vec::new();
                let Ok(reply) = self
                    .connection
                    .call_method(
                        Some("org.kde.klauncher"),
                        "/KLauncher",
                        Some("org.kde.KLauncher"),
                        "start_service_by_desktop_name",
                        &(self.daemon, &empty, &empty, "", false),
                    )
                    .await
                else {
                    return false;
                };
                matches!(reply.body().deserialize::<(i32, String, String, i32)>(), Ok((0, _, error, _)) if error.is_empty())
            })
        }
        fn is_enabled(&self) -> Result<bool, KWalletError> {
            self.call("isEnabled", &())
        }
        fn network_wallet(&self) -> Result<String, KWalletError> {
            self.call("networkWallet", &())
        }
        fn open(&self, wallet: &str, app_id: &str) -> Result<i32, KWalletError> {
            self.call("open", &(wallet, 0i64, app_id))
        }
        fn has_folder(&self, handle: i32, folder: &str, app_id: &str) -> Result<bool, KWalletError> {
            self.call("hasFolder", &(handle, folder, app_id))
        }
        fn create_folder(&self, handle: i32, folder: &str, app_id: &str) -> Result<bool, KWalletError> {
            self.call("createFolder", &(handle, folder, app_id))
        }
        fn has_entry(&self, handle: i32, folder: &str, key: &str, app_id: &str) -> Result<bool, KWalletError> {
            self.call("hasEntry", &(handle, folder, key, app_id))
        }
        fn entry_type(&self, handle: i32, folder: &str, key: &str, app_id: &str) -> Result<i32, KWalletError> {
            self.call("entryType", &(handle, folder, key, app_id))
        }
        fn remove_entry(&self, handle: i32, folder: &str, key: &str, app_id: &str) -> Result<i32, KWalletError> {
            self.call("removeEntry", &(handle, folder, key, app_id))
        }
        fn read_password(&self, handle: i32, folder: &str, key: &str, app_id: &str) -> Result<String, KWalletError> {
            self.call("readPassword", &(handle, folder, key, app_id))
        }
        fn write_password(&self, handle: i32, folder: &str, key: &str, password: &str, app_id: &str) -> Result<i32, KWalletError> {
            self.call("writePassword", &(handle, folder, key, password, app_id))
        }
        fn close(&self, handle: i32, force: bool, app_id: &str) -> Result<i32, KWalletError> {
            self.call("close", &(handle, force, app_id))
        }
    }
}

#[cfg(not(any(target_os = "linux", feature = "linux-secrets")))]
mod dbus {
    pub fn password(_backend: super::LinuxBackend, _app_name: &str, _create: bool) -> Result<Vec<u8>, String> {
        Err("There is no Linux keyring on this system.".to_owned())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::collections::BTreeMap;

    fn env(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
        let map: BTreeMap<String, String> = pairs.iter().map(|(k, v)| ((*k).to_owned(), (*v).to_owned())).collect();
        move |name| map.get(name).cloned()
    }

    #[test]
    fn desktop_environment_follows_xdg_util() {
        use DesktopEnvironment as D;
        assert_eq!(desktop_environment(env(&[("XDG_CURRENT_DESKTOP", "ubuntu:GNOME")])), D::Gnome);
        assert_eq!(desktop_environment(env(&[("XDG_CURRENT_DESKTOP", "Unity"), ("DESKTOP_SESSION", "gnome-fallback")])), D::Gnome);
        assert_eq!(desktop_environment(env(&[("XDG_CURRENT_DESKTOP", "Unity")])), D::Unity);
        assert_eq!(desktop_environment(env(&[("XDG_CURRENT_DESKTOP", "KDE"), ("KDE_SESSION_VERSION", "6")])), D::Kde6);
        assert_eq!(desktop_environment(env(&[("XDG_CURRENT_DESKTOP", "KDE"), ("KDE_SESSION_VERSION", "5")])), D::Kde5);
        assert_eq!(desktop_environment(env(&[("XDG_CURRENT_DESKTOP", "KDE")])), D::Kde4);
        assert_eq!(desktop_environment(env(&[("XDG_CURRENT_DESKTOP", " :X-Cinnamon")])), D::Cinnamon);
        assert_eq!(desktop_environment(env(&[("XDG_CURRENT_DESKTOP", "LXQt")])), D::Lxqt);
        assert_eq!(desktop_environment(env(&[("XDG_CURRENT_DESKTOP", "sway"), ("DESKTOP_SESSION", "mate")])), D::Gnome);
        assert_eq!(desktop_environment(env(&[("DESKTOP_SESSION", "kde")])), D::Kde3);
        assert_eq!(desktop_environment(env(&[("DESKTOP_SESSION", "kde"), ("KDE_SESSION_VERSION", "4")])), D::Kde4);
        assert_eq!(desktop_environment(env(&[("DESKTOP_SESSION", "my-xfce")])), D::Xfce);
        assert_eq!(desktop_environment(env(&[("GNOME_DESKTOP_SESSION_ID", "x")])), D::Gnome);
        assert_eq!(desktop_environment(env(&[("KDE_FULL_SESSION", "true")])), D::Kde3);
        assert_eq!(desktop_environment(env(&[])), D::Other);
    }

    #[test]
    fn backend_choice_follows_select_backend_and_the_app() {
        use DesktopEnvironment as D;
        assert_eq!(select_backend("basic", true, D::Gnome), LinuxBackend::BasicText);
        assert_eq!(select_backend("gnome-libsecret", true, D::Other), LinuxBackend::GnomeLibsecret);
        assert_eq!(select_backend("kwallet6", true, D::Gnome), LinuxBackend::Kwallet6);
        assert_eq!(select_backend("", false, D::Gnome), LinuxBackend::BasicText);
        assert_eq!(select_backend("", true, D::Kde5), LinuxBackend::Kwallet5);
        assert_eq!(select_backend("", true, D::Cosmic), LinuxBackend::GnomeLibsecret);
        assert_eq!(select_backend("", true, D::Lxqt), LinuxBackend::BasicText);
        // The app turns Chromium's plain text choice into libsecret, and keeps the others.
        assert_eq!(app_backend(env(&[])), LinuxBackend::GnomeLibsecret);
        assert_eq!(app_backend(env(&[("XDG_CURRENT_DESKTOP", "KDE"), ("KDE_SESSION_VERSION", "6")])), LinuxBackend::Kwallet6);
        let folder = tempfile::tempdir().unwrap();
        assert_eq!(electron_backend("", true, Some(folder.path()), D::Gnome), LinuxBackend::GnomeLibsecret);
        std::fs::write(folder.path().join(BACKEND_PREFERENCE_FILE), "").unwrap();
        assert_eq!(electron_backend("", true, Some(folder.path()), D::Gnome), LinuxBackend::BasicText);
        assert_eq!(electron_backend("", false, Some(folder.path()), D::Gnome), LinuxBackend::GnomeLibsecret);
        for backend in [LinuxBackend::BasicText, LinuxBackend::GnomeLibsecret, LinuxBackend::Kwallet, LinuxBackend::Kwallet5, LinuxBackend::Kwallet6] {
            assert_eq!(LinuxBackend::parse(backend.name()), Some(backend));
        }
        assert_eq!(system_password(LinuxBackend::BasicText, "x", true), Ok(None));
    }

    /// Label, attributes, secret.
    type StoredItem = (String, Vec<(String, String)>, String);

    #[derive(Default)]
    struct FakeSecretService {
        items: RefCell<Vec<StoredItem>>,
    }

    impl SecretServiceCalls for FakeSecretService {
        fn find_first(&self, attributes: &[(&str, &str)]) -> Result<Option<Vec<u8>>, String> {
            Ok(self.items.borrow().iter().find(|(_, attrs, _)| attributes.iter().all(|(k, v)| attrs.iter().any(|(a, b)| a == k && b == v))).map(|(_, _, s)| s.clone().into_bytes()))
        }
        fn store(&self, label: &str, attributes: &[(&str, &str)], secret: &str) -> Result<(), String> {
            let attrs = attributes.iter().map(|(k, v)| ((*k).to_owned(), (*v).to_owned())).collect();
            self.items.borrow_mut().push((label.to_owned(), attrs, secret.to_owned()));
            Ok(())
        }
    }

    #[test]
    fn libsecret_reads_or_makes_the_chromium_item() {
        let service = FakeSecretService::default();
        assert!(libsecret_key(&service, "OpenBot Code", false).is_err());
        assert!(service.items.borrow().is_empty());
        let made = libsecret_key(&service, "OpenBot Code", true).unwrap();
        assert_eq!(made.len(), 24);
        let items = service.items.borrow().clone();
        assert_eq!(items[0].0, "Chromium Safe Storage");
        assert_eq!(items[0].1, vec![("application".to_owned(), "OpenBot Code".to_owned()), ("xdg:schema".to_owned(), LIBSECRET_SCHEMA.to_owned())]);
        assert_eq!(libsecret_key(&service, "OpenBot Code", false).unwrap(), made);
    }

    #[derive(Default)]
    struct FakeKWallet {
        contact: RefCell<bool>,
        started: RefCell<bool>,
        folder: RefCell<bool>,
        entry: RefCell<Option<(i32, String)>>,
        calls: RefCell<Vec<String>>,
    }

    impl KWalletCalls for FakeKWallet {
        fn start_kwalletd(&self) -> bool {
            *self.started.borrow_mut() = true;
            *self.contact.borrow_mut() = true;
            true
        }
        fn is_enabled(&self) -> Result<bool, KWalletError> {
            if *self.contact.borrow() { Ok(true) } else { Err(KWalletError::CannotContact) }
        }
        fn network_wallet(&self) -> Result<String, KWalletError> {
            Ok("kdewallet".to_owned())
        }
        fn open(&self, wallet: &str, app_id: &str) -> Result<i32, KWalletError> {
            self.calls.borrow_mut().push(format!("open {wallet} {app_id}"));
            Ok(7)
        }
        fn has_folder(&self, _h: i32, folder: &str, _a: &str) -> Result<bool, KWalletError> {
            assert_eq!(folder, KWALLET_FOLDER);
            Ok(*self.folder.borrow())
        }
        fn create_folder(&self, _h: i32, _f: &str, _a: &str) -> Result<bool, KWalletError> {
            self.calls.borrow_mut().push("createFolder".into());
            *self.folder.borrow_mut() = true;
            Ok(true)
        }
        fn has_entry(&self, _h: i32, _f: &str, key: &str, _a: &str) -> Result<bool, KWalletError> {
            assert_eq!(key, KEY_NAME);
            Ok(self.entry.borrow().is_some())
        }
        fn entry_type(&self, _h: i32, _f: &str, _k: &str, _a: &str) -> Result<i32, KWalletError> {
            Ok(self.entry.borrow().as_ref().map_or(0, |e| e.0))
        }
        fn remove_entry(&self, _h: i32, _f: &str, _k: &str, _a: &str) -> Result<i32, KWalletError> {
            self.calls.borrow_mut().push("removeEntry".into());
            *self.entry.borrow_mut() = None;
            Ok(0)
        }
        fn read_password(&self, _h: i32, _f: &str, _k: &str, _a: &str) -> Result<String, KWalletError> {
            Ok(self.entry.borrow().as_ref().map(|e| e.1.clone()).unwrap_or_default())
        }
        fn write_password(&self, _h: i32, _f: &str, _k: &str, password: &str, _a: &str) -> Result<i32, KWalletError> {
            self.calls.borrow_mut().push("writePassword".into());
            *self.entry.borrow_mut() = Some((1, password.to_owned()));
            Ok(0)
        }
        fn close(&self, handle: i32, force: bool, _a: &str) -> Result<i32, KWalletError> {
            self.calls.borrow_mut().push(format!("close {handle} {force}"));
            Ok(0)
        }
    }

    #[test]
    fn kwallet_starts_kwalletd_once_and_makes_the_entry_only_when_owning() {
        let wallet = FakeKWallet::default();
        assert!(kwallet_key(&wallet, "OpenBot Code", false).is_err());
        assert!(*wallet.started.borrow());
        assert_eq!(*wallet.calls.borrow(), vec!["open kdewallet OpenBot Code".to_owned(), "close 7 false".to_owned()]);
        let made = kwallet_key(&wallet, "OpenBot Code", true).unwrap();
        assert_eq!(made.len(), 24);
        assert!(wallet.calls.borrow().contains(&"createFolder".to_owned()));
        assert_eq!(kwallet_key(&wallet, "OpenBot Code", false).unwrap(), made);
    }

    #[test]
    fn kwallet_replaces_an_entry_of_another_type_or_an_empty_password() {
        let wallet = FakeKWallet { contact: RefCell::new(true), folder: RefCell::new(true), entry: RefCell::new(Some((3, "x".into()))), ..FakeKWallet::default() };
        assert!(kwallet_key(&wallet, "A", false).is_err());
        let made = kwallet_key(&wallet, "A", true).unwrap();
        assert!(wallet.calls.borrow().contains(&"removeEntry".to_owned()));
        assert_eq!(wallet.entry.borrow().as_ref().unwrap().1.as_bytes(), made.as_slice());
        *wallet.entry.borrow_mut() = Some((1, String::new()));
        assert!(kwallet_key(&wallet, "A", false).is_err());
        assert_eq!(kwallet_key(&wallet, "A", true).unwrap().len(), 24);
    }
}
