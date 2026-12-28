//! The app behaviour settings: port of `src/main/app-behavior-service.ts` (launch at login, keep running in the
//! background, keep the computer awake, the quit guard) and `parseAppBehaviorPreferenceChange`
//! (`src/main/ipc/app-inputs.ts`). Channels `app:get-behavior-preference` and `app:set-behavior-preference`.
//!
//! The file is the Electron app's own (`codebot-app-behavior-preference-v1.json`). On macOS "keep running in the
//! background" is the menu bar switch: it is on by default and stored as `menuBar`. The keep-awake switches do not
//! exist on Linux, the quit guard only on macOS; a switch that does not exist reads `null` and a change to it is
//! ignored.
use serde_json::{Value, json};
use std::path::PathBuf;
use std::sync::Mutex;

use super::background::Background;
use super::lid::LidSwitch;
use super::login_item::LoginItem;

/// `APP_BEHAVIOR_PREFERENCE_FILE` in `src/main/application-services.ts`.
pub const APP_BEHAVIOR_PREFERENCE_FILE: &str = "codebot-app-behavior-preference-v1.json";
pub const GET_CHANNEL: &str = "app:get-behavior-preference";
pub const SET_CHANNEL: &str = "app:set-behavior-preference";
/// `parseAppBehaviorPreferenceChange`'s message.
pub const CHANGE_REQUIRED: &str = "The app behavior setting is required.";

/// `QUIT_GUARDS` and `DEFAULT_QUIT_GUARD` (`packages/contracts/src/ipc-app-behavior.ts`): the "Warn before quitting
/// (⌘Q)" switch. On (`always`) by default; the released `working` value reads as on.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum QuitGuard {
    #[default]
    Always,
    Never,
}

impl QuitGuard {
    pub fn parse(value: &Value) -> Option<Self> {
        match value.as_str()? {
            "working" | "always" => Some(Self::Always),
            "never" => Some(Self::Never),
            _ => None,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Always => "always",
            Self::Never => "never",
        }
    }

    /// `isQuitGuarded`.
    pub fn guards(self) -> bool {
        self == Self::Always
    }
}

/// What this platform offers (`offersBackground`, `menuBar`, `offersKeepAwake`, `offersQuitGuard`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Offers {
    pub background: bool,
    pub menu_bar: bool,
    pub keep_awake: bool,
    pub quit_guard: bool,
    pub restart: bool,
}

impl Offers {
    /// The desktop app (not a server, not the local server child): `platform` is `std::env::consts::OS`.
    pub fn desktop(platform: &str) -> Self {
        let macos = platform == "macos";
        Self { background: true, menu_bar: macos, keep_awake: platform != "linux", quit_guard: macos, restart: macos }
    }
}

/// `AppBehaviorPreferenceChange`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Change {
    pub launch_at_login: Option<bool>,
    pub keep_running_in_background: Option<bool>,
    pub keep_awake: Option<bool>,
    pub keep_awake_on_battery: Option<bool>,
    pub keep_awake_lid_closed: Option<bool>,
    pub quit_guard: Option<QuitGuard>,
    pub restart_after_crash: Option<bool>,
    pub background_engine: Option<bool>,
}

/// `parseAppBehaviorPreferenceChange`.
pub fn parse_change(input: &Value) -> Result<Change, String> {
    let fail = || CHANGE_REQUIRED.to_owned();
    let record = input.as_object().ok_or_else(fail)?;
    let switch = |key: &str| -> Result<Option<bool>, String> {
        match record.get(key) {
            None => Ok(None),
            Some(Value::Bool(value)) => Ok(Some(*value)),
            Some(_) => Err(fail()),
        }
    };
    let mut change = Change {
        launch_at_login: switch("launchAtLogin")?,
        keep_running_in_background: switch("keepRunningInBackground")?,
        keep_awake: switch("keepAwake")?,
        keep_awake_on_battery: switch("keepAwakeOnBattery")?,
        keep_awake_lid_closed: switch("keepAwakeLidClosed")?,
        quit_guard: None,
        restart_after_crash: switch(codebot_restart_guard::SETTING_KEY)?,
        background_engine: switch(codebot_restart_guard::BACKGROUND_SETTING_KEY)?,
    };
    if let Some(value) = record.get("quitGuard") {
        change.quit_guard = Some(QuitGuard::parse(value).ok_or_else(fail)?);
    }
    if change == Change::default() {
        return Err(fail());
    }
    Ok(change)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Values {
    keep_running_in_background: bool,
    keep_awake: bool,
    keep_awake_on_battery: bool,
    keep_awake_lid_closed: bool,
    quit_guard: QuitGuard,
    restart_after_crash: bool,
    background_engine: bool,
}

/// The read rules of `load`: version 1; on macOS `menuBar` (on unless `false`), else `keepRunningInBackground === true`.
fn decode(text: &str, menu_bar: bool) -> Option<Values> {
    let parsed: Value = serde_json::from_str(text).ok()?;
    if parsed.get("version") != Some(&json!(1)) {
        return None;
    }
    let flag = |key: &str| parsed.get(key) == Some(&Value::Bool(true));
    Some(Values {
        keep_running_in_background: if menu_bar { parsed.get("menuBar") != Some(&Value::Bool(false)) } else { flag("keepRunningInBackground") },
        keep_awake: flag("keepAwake"),
        keep_awake_on_battery: flag("keepAwakeOnBattery"),
        keep_awake_lid_closed: flag("keepAwakeLidClosed"),
        quit_guard: parsed.get("quitGuard").and_then(QuitGuard::parse).unwrap_or_default(),
        restart_after_crash: parsed.get(codebot_restart_guard::SETTING_KEY) != Some(&Value::Bool(false)),
        background_engine: flag(codebot_restart_guard::BACKGROUND_SETTING_KEY),
    })
}

type Listener = Box<dyn Fn() + Send + Sync>;

/// `AppBehaviorService`.
pub struct AppBehavior {
    path: PathBuf,
    login_item: Option<Box<dyn LoginItem>>,
    lid: Option<Box<dyn LidSwitch>>,
    background: Option<Background>,
    offers: Offers,
    values: Mutex<Values>,
    writes: Mutex<()>,
    listeners: Mutex<Vec<Listener>>,
}

impl AppBehavior {
    /// The service with its file read (`load`). A missing file or bad JSON keeps the defaults.
    pub fn load(path: PathBuf, login_item: Option<Box<dyn LoginItem>>, offers: Offers) -> Self {
        let mut values = Values {
            keep_running_in_background: offers.menu_bar,
            keep_awake: false,
            keep_awake_on_battery: false,
            keep_awake_lid_closed: false,
            quit_guard: QuitGuard::default(),
            restart_after_crash: true,
            background_engine: false,
        };
        match std::fs::read_to_string(&path) {
            Ok(text) => {
                if let Some(loaded) = decode(&text, offers.menu_bar) {
                    values = loaded;
                } else if serde_json::from_str::<Value>(&text).is_ok() {
                    tracing::debug!("the app behavior file has another version; the defaults stay");
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => tracing::error!(%error, "The app behavior settings could not be read."),
        }
        Self { path, login_item, lid: None, background: None, offers, values: Mutex::new(values), writes: Mutex::new(()), listeners: Mutex::new(Vec::new()) }
    }

    pub fn with_lid(self, lid: Option<Box<dyn LidSwitch>>) -> Self {
        Self { lid, ..self }
    }

    pub fn with_background(self, background: Option<Background>) -> Self {
        Self { background, ..self }
    }

    pub fn background_engine(&self) -> bool {
        self.values().background_engine && self.background.as_ref().is_some_and(Background::allowed)
    }

    pub fn start_background_engine(&self) {
        let _one_at_a_time = self.writes.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(background) = &self.background {
            background.at_start(self.values().background_engine);
        }
    }

    pub fn stay_stopped(&self) {
        if let Some(background) = self.background.as_ref().filter(|_| self.background_engine()) {
            background.stay_stopped();
        }
    }

    pub fn background_at_exit(&self) -> Option<i32> {
        self.background.as_ref().and_then(|background| background.at_exit(self.values().background_engine))
    }

    fn values(&self) -> Values {
        *self.values.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn keep_running_in_background(&self) -> bool {
        self.offers.background && self.values().keep_running_in_background
    }

    pub fn keep_awake(&self) -> bool {
        self.offers.keep_awake && self.values().keep_awake
    }

    pub fn keep_awake_on_battery(&self) -> bool {
        self.offers.keep_awake && self.values().keep_awake_on_battery
    }

    pub fn keep_awake_lid_closed(&self) -> bool {
        self.lid.as_ref().is_some_and(|lid| self.values().keep_awake_lid_closed && lid.installed())
    }

    pub fn quit_guard(&self) -> QuitGuard {
        if self.offers.quit_guard { self.values().quit_guard } else { QuitGuard::default() }
    }

    /// `get`: the `AppBehaviorPreference` the renderer reads.
    pub fn get(&self) -> Value {
        let values = self.values();
        let launch_at_login = self.login_item.as_ref().and_then(|item| {
            item.read().map_err(|error| tracing::warn!(%error, "The login item could not be read.")).ok()
        });
        json!({
            "launchAtLogin": launch_at_login,
            "keepRunningInBackground": self.offers.background.then_some(values.keep_running_in_background),
            "keepAwake": self.offers.keep_awake.then_some(values.keep_awake),
            "keepAwakeOnBattery": self.offers.keep_awake.then_some(values.keep_awake_on_battery),
            "keepAwakeLidClosed": self.lid.as_ref().map(|_| self.keep_awake_lid_closed()),
            "quitGuard": (self.offers.quit_guard && !self.background_engine()).then_some(values.quit_guard.name()),
            "restartAfterCrash": self.offers.restart.then_some(values.restart_after_crash),
            "backgroundEngine": self
                .background
                .as_ref()
                .filter(|background| background.available())
                .map(|background| values.background_engine && background.allowed()),
        })
    }

    fn save(&self, next: Values) -> Result<(), String> {
        let running_key = if self.offers.menu_bar { "menuBar" } else { "keepRunningInBackground" };
        let mut file = json!({
            "version": 1,
            running_key: next.keep_running_in_background,
            "keepAwake": next.keep_awake,
            "keepAwakeOnBattery": next.keep_awake_on_battery,
            "keepAwakeLidClosed": next.keep_awake_lid_closed,
            "quitGuard": next.quit_guard.name(),
        });
        if self.offers.restart {
            file[codebot_restart_guard::SETTING_KEY] = json!(next.restart_after_crash);
        }
        if next.background_engine {
            file[codebot_restart_guard::BACKGROUND_SETTING_KEY] = json!(true);
        }
        crate::prefs::write_json_atomically(&self.path, &file).map_err(|error| error.to_string())?;
        *self.values.lock().unwrap_or_else(|e| e.into_inner()) = next;
        Ok(())
    }

    /// `set`: the login item first, then the file, then the listeners; answers `get()`.
    pub fn set(&self, change: &Change) -> Result<Value, String> {
        let _one_at_a_time = self.writes.lock().unwrap_or_else(|e| e.into_inner());
        if let (Some(enabled), Some(item)) = (change.launch_at_login, &self.login_item) {
            item.write(enabled)?;
        }
        let lid_closed = change.keep_awake_lid_closed.filter(|_| self.lid.is_some());
        if let (Some(true), Some(lid)) = (lid_closed, &self.lid) {
            lid.turn_on()?;
        }
        let keep_running = change.keep_running_in_background.filter(|_| self.offers.background);
        let keep_awake = change.keep_awake.filter(|_| self.offers.keep_awake);
        let on_battery = change.keep_awake_on_battery.filter(|_| self.offers.keep_awake);
        let quit_guard = change.quit_guard.filter(|_| self.offers.quit_guard);
        let restart = change.restart_after_crash.filter(|_| self.offers.restart);
        let engine = change.background_engine.filter(|_| self.background.is_some());
        let saves = keep_running.is_some() || keep_awake.is_some() || on_battery.is_some() || lid_closed.is_some();
        if saves || quit_guard.is_some() || restart.is_some() || engine.is_some() {
            let current = self.values();
            let next = Values {
                keep_running_in_background: keep_running.unwrap_or(current.keep_running_in_background),
                keep_awake: keep_awake.unwrap_or(current.keep_awake),
                keep_awake_on_battery: on_battery.unwrap_or(current.keep_awake_on_battery),
                keep_awake_lid_closed: lid_closed.unwrap_or(current.keep_awake_lid_closed),
                quit_guard: quit_guard.unwrap_or(current.quit_guard),
                restart_after_crash: restart.unwrap_or(current.restart_after_crash),
                background_engine: engine.unwrap_or(current.background_engine),
            };
            self.save(next)?;
            if let (Some(on), Some(background)) = (engine, &self.background) {
                if on {
                    background.forget_takeovers();
                    if let Err(error) = background.turn_on() {
                        background.turn_off();
                        self.save(current)?;
                        return Err(error);
                    }
                } else {
                    background.turn_off();
                }
            }
            for listener in self.listeners.lock().unwrap_or_else(|e| e.into_inner()).iter() {
                listener();
            }
        }
        if restart == Some(true) {
            codebot_restart_guard::app::setting_changed();
        }
        if let (Some(false), Some(lid)) = (lid_closed, &self.lid) {
            lid.turn_off();
        }
        Ok(self.get())
    }

    /// `refreshLoginItem`: once at the start (the Linux autostart file follows a moved program).
    pub fn refresh_login_item(&self) {
        if let Some(item) = &self.login_item {
            let _one_at_a_time = self.writes.lock().unwrap_or_else(|e| e.into_inner());
            if let Err(error) = item.refresh() {
                tracing::warn!(%error, "The login item could not be refreshed.");
            }
        }
    }

    /// `subscribe`: called after each saved change of the file values.
    pub fn subscribe(&self, listener: impl Fn() + Send + Sync + 'static) {
        self.listeners.lock().unwrap_or_else(|e| e.into_inner()).push(Box::new(listener));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    struct FakeLogin(Arc<AtomicBool>, bool);

    impl LoginItem for FakeLogin {
        fn read(&self) -> Result<bool, String> {
            if self.1 { Err("broken".into()) } else { Ok(self.0.load(Ordering::SeqCst)) }
        }
        fn write(&self, enabled: bool) -> Result<(), String> {
            if self.1 {
                return Err("The login item could not be written.".into());
            }
            self.0.store(enabled, Ordering::SeqCst);
            Ok(())
        }
        fn refresh(&self) -> Result<(), String> {
            Ok(())
        }
    }

    #[test]
    fn changes_are_parsed_like_the_ipc_input() {
        assert_eq!(parse_change(&json!({"keepAwake": true})).unwrap(), Change { keep_awake: Some(true), ..Change::default() });
        assert_eq!(
            parse_change(&json!({"quitGuard": "always", "launchAtLogin": false})).unwrap(),
            Change { quit_guard: Some(QuitGuard::Always), launch_at_login: Some(false), ..Change::default() }
        );
        for refused in [json!(null), json!([]), json!({}), json!({"keepAwake": 1}), json!({"quitGuard": "sometimes"}), json!({"other": true})] {
            assert_eq!(parse_change(&refused), Err(CHANGE_REQUIRED.to_owned()), "{refused}");
        }
    }

    #[test]
    fn macos_keeps_the_menu_bar_switch() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(APP_BEHAVIOR_PREFERENCE_FILE);
        let login = Arc::new(AtomicBool::new(false));
        let behavior = AppBehavior::load(path.clone(), Some(Box::new(FakeLogin(login.clone(), false))), Offers::desktop("macos"));
        assert_eq!(
            behavior.get(),
            json!({"launchAtLogin": false, "keepRunningInBackground": true, "keepAwake": false, "keepAwakeOnBattery": false, "keepAwakeLidClosed": null, "quitGuard": "always", "restartAfterCrash": true, "backgroundEngine": null})
        );
        let calls = Arc::new(AtomicUsize::new(0));
        let counter = calls.clone();
        behavior.subscribe(move || {
            counter.fetch_add(1, Ordering::SeqCst);
        });
        behavior.set(&Change { launch_at_login: Some(true), ..Change::default() }).unwrap();
        assert!(login.load(Ordering::SeqCst));
        assert_eq!(calls.load(Ordering::SeqCst), 0, "the login item alone does not touch the file");
        assert!(!path.exists());
        let saved = behavior.set(&Change { keep_running_in_background: Some(false), quit_guard: Some(QuitGuard::Never), ..Change::default() }).unwrap();
        assert_eq!(saved["keepRunningInBackground"], json!(false));
        assert_eq!(saved["quitGuard"], json!("never"));
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        let file: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(file, json!({"version": 1, "menuBar": false, "keepAwake": false, "keepAwakeOnBattery": false, "keepAwakeLidClosed": false, "quitGuard": "never", "restartAfterCrash": true}));
        let again = AppBehavior::load(path, None, Offers::desktop("macos"));
        assert!(!again.keep_running_in_background());
        assert_eq!(again.quit_guard(), QuitGuard::Never);
        assert_eq!(again.get()["launchAtLogin"], Value::Null, "no login item in a development run");
    }

    #[test]
    fn the_restart_after_a_crash_is_on_until_the_person_turns_it_off() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(APP_BEHAVIOR_PREFERENCE_FILE);
        let behavior = AppBehavior::load(path.clone(), None, Offers::desktop("macos"));
        assert!(codebot_restart_guard::enabled(dir.path()), "on with no file");
        let change = parse_change(&json!({"restartAfterCrash": false})).unwrap();
        assert_eq!(behavior.set(&change).unwrap()["restartAfterCrash"], json!(false));
        assert!(!codebot_restart_guard::enabled(dir.path()), "the watcher reads the same file");
        assert_eq!(AppBehavior::load(path, None, Offers::desktop("macos")).get()["restartAfterCrash"], json!(false));
    }

    #[test]
    fn linux_has_no_keep_awake_and_no_quit_guard() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(APP_BEHAVIOR_PREFERENCE_FILE);
        std::fs::write(&path, r#"{"version":1,"keepRunningInBackground":true,"keepAwake":true,"quitGuard":"always","menuBar":false}"#).unwrap();
        let behavior = AppBehavior::load(path.clone(), None, Offers::desktop("linux"));
        assert!(behavior.keep_running_in_background());
        assert!(!behavior.keep_awake(), "no keep-awake switch on Linux");
        assert_eq!(behavior.quit_guard(), QuitGuard::Always);
        assert_eq!(
            behavior.get(),
            json!({"launchAtLogin": null, "keepRunningInBackground": true, "keepAwake": null, "keepAwakeOnBattery": null, "keepAwakeLidClosed": null, "quitGuard": null, "restartAfterCrash": null, "backgroundEngine": null})
        );
        let unchanged = behavior.set(&Change { keep_awake: Some(true), quit_guard: Some(QuitGuard::Never), ..Change::default() }).unwrap();
        assert_eq!(unchanged["keepAwake"], Value::Null);
        let file: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(file["menuBar"], json!(false), "an ignored change does not write");
        behavior.set(&Change { keep_running_in_background: Some(false), ..Change::default() }).unwrap();
        let file: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(file, json!({"version": 1, "keepRunningInBackground": false, "keepAwake": true, "keepAwakeOnBattery": false, "keepAwakeLidClosed": false, "quitGuard": "always"}));
    }

    #[test]
    fn windows_defaults_and_a_failing_login_item() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(APP_BEHAVIOR_PREFERENCE_FILE);
        std::fs::write(&path, "{broken").unwrap();
        let behavior = AppBehavior::load(path, Some(Box::new(FakeLogin(Arc::new(AtomicBool::new(false)), true))), Offers::desktop("windows"));
        assert!(!behavior.keep_running_in_background(), "off by default outside macOS");
        assert_eq!(behavior.get()["launchAtLogin"], Value::Null, "a read failure is null");
        assert_eq!(behavior.get()["keepAwake"], json!(false));
        let failed = behavior.set(&Change { launch_at_login: Some(true), keep_awake: Some(true), ..Change::default() });
        assert_eq!(failed, Err("The login item could not be written.".to_owned()));
        assert!(!behavior.keep_awake(), "nothing else changes when the login item fails");
    }

    struct FakeLid {
        installed: Arc<AtomicBool>,
        approved: bool,
    }

    impl LidSwitch for FakeLid {
        fn installed(&self) -> bool {
            self.installed.load(Ordering::SeqCst)
        }
        fn turn_on(&self) -> Result<(), String> {
            if !self.approved {
                return Err("no approval".into());
            }
            self.installed.store(true, Ordering::SeqCst);
            Ok(())
        }
        fn turn_off(&self) {
            self.installed.store(false, Ordering::SeqCst);
        }
    }

    fn with_fake_lid(path: &std::path::Path, installed: &Arc<AtomicBool>, approved: bool) -> AppBehavior {
        let lid = FakeLid { installed: installed.clone(), approved };
        AppBehavior::load(path.to_owned(), None, Offers::desktop("macos")).with_lid(Some(Box::new(lid)))
    }

    #[test]
    fn the_lid_switch_is_off_until_macos_gets_the_approval() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(APP_BEHAVIOR_PREFERENCE_FILE);
        let installed = Arc::new(AtomicBool::new(false));
        let on = Change { keep_awake_lid_closed: Some(true), ..Change::default() };
        let refused = with_fake_lid(&path, &installed, false);
        assert_eq!(refused.get()["keepAwakeLidClosed"], json!(false), "off by default");
        assert_eq!(refused.set(&on), Err("no approval".to_owned()));
        assert!(!path.exists(), "a refusal saves nothing");
        let behavior = with_fake_lid(&path, &installed, true);
        assert_eq!(behavior.set(&on).unwrap()["keepAwakeLidClosed"], json!(true));
        assert!(with_fake_lid(&path, &installed, false).keep_awake_lid_closed(), "the next start needs no approval");
        behavior.set(&Change { keep_awake_lid_closed: Some(false), ..Change::default() }).unwrap();
        assert!(!installed.load(Ordering::SeqCst), "off removes the helper");
        behavior.set(&on).unwrap();
        installed.store(false, Ordering::SeqCst);
        assert!(!behavior.keep_awake_lid_closed(), "off when the helper is gone");
    }

    #[test]
    fn the_quit_guard_rule() {
        assert!(QuitGuard::Always.guards());
        assert!(!QuitGuard::Never.guards());
        assert_eq!(QuitGuard::parse(&json!("working")), Some(QuitGuard::Always));
    }

    #[test]
    fn the_names_are_the_electron_ones() {
        let services = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/../../src/main/application-services.ts")).unwrap();
        assert!(services.contains(&format!("const APP_BEHAVIOR_PREFERENCE_FILE = \"{APP_BEHAVIOR_PREFERENCE_FILE}\";")));
        let inputs = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/../../src/main/ipc/app-inputs.ts")).unwrap();
        assert!(inputs.contains(&format!("const message = \"{CHANGE_REQUIRED}\";")));
        let contract = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/../../packages/contracts/src/ipc-endpoints.ts")).unwrap();
        let requests = codebot_core::domain_endpoints::contract_request_channels(&contract);
        assert!(requests.contains(GET_CHANNEL) && requests.contains(SET_CHANNEL));
    }
}
