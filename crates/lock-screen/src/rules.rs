use serde_json::{Value, json};

use crate::release::{Release, Version};

pub const APP_PROGRAM: &str = "codebot-tauri-shell.exe";
pub const SERVICE_PROGRAM: &str = "codebot-lock-screen-service.exe";
pub const SERVICE_NAME: &str = "CodeBotLockScreen";
pub const FOLDER_NAME: &str = "CodeBot Lock Screen";
pub const PIPE_NAME: &str = r"\\.\pipe\codebot-lock-screen";
pub const ALLOWED_FILE: &str = "allowed.json";
pub const SECURE_DESKTOP: &str = "Winlogon";
pub const SYSTEM_SID: &str = "S-1-5-18";

const PIPE_RIGHTS: &str = "0x12008b";
const SERVICE_RIGHTS: &str = "CCLCRPRC";
const ADMIN_SERVICE_RIGHTS: &str = "CCDCLCSWRPWPDTLOCRSDRCWDWO";

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Proof {
    Hash(String),
    Publisher(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Allowed {
    pub user: String,
    pub app: String,
    pub proof: Proof,
    pub floor: Option<Version>,
    pub earlier_policy: Option<u32>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Package {
    pub release: Release,
    pub libraries: Vec<(String, String)>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Caller {
    pub user: String,
    pub program: String,
    pub hash: String,
    pub listed: String,
    pub publisher: Option<String>,
    pub session: u32,
    pub session_disconnected: bool,
    pub older_than_connection: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ConsoleUser {
    Nobody,
    User(String),
    Unknown,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Console {
    pub session: Option<u32>,
    pub user: ConsoleUser,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refusal {
    NotAllowed,
    OtherProgram,
    Changed,
    OtherUser,
    OtherVersion,
    Failed,
    Restarting,
    Older,
}

impl Refusal {
    pub fn number(self) -> u8 {
        match self {
            Self::NotAllowed => 1,
            Self::OtherProgram => 2,
            Self::Changed => 3,
            Self::OtherUser => 4,
            Self::OtherVersion => 5,
            Self::Failed => 6,
            Self::Restarting => 7,
            Self::Older => 8,
        }
    }

    pub fn of(number: u8) -> Self {
        match number {
            1 => Self::NotAllowed,
            2 => Self::OtherProgram,
            3 => Self::Changed,
            4 => Self::OtherUser,
            5 => Self::OtherVersion,
            7 => Self::Restarting,
            8 => Self::Older,
            _ => Self::Failed,
        }
    }
}

pub fn valid_sid(sid: &str) -> bool {
    sid.len() <= 184
        && sid.strip_prefix("S-1-").is_some_and(|rest| rest.split('-').count() >= 2 && rest.split('-').all(|part| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit())))
}

fn valid_hash(hash: &str) -> bool {
    hash.len() == 64 && hash.bytes().all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

pub fn plain_path(path: &str) -> String {
    path.strip_prefix(r"\\?\").filter(|rest| !rest.starts_with("UNC")).unwrap_or(path).to_string()
}

fn same_path(left: &str, right: &str) -> bool {
    plain_path(left).to_lowercase() == plain_path(right).to_lowercase()
}

impl Allowed {
    pub fn to_json(&self) -> Value {
        let mut value = json!({ "version": 1, "user": self.user, "app": self.app, "earlierPolicy": self.earlier_policy });
        if let Some(floor) = self.floor {
            value["release"] = floor.text().into();
        }
        match &self.proof {
            Proof::Hash(hash) => value["sha256"] = hash.as_str().into(),
            Proof::Publisher(name) => value["publisher"] = name.as_str().into(),
        }
        value
    }

    pub fn from_json(value: &Value) -> Option<Self> {
        let text = |name: &str| value.get(name).and_then(Value::as_str).filter(|text| !text.is_empty()).map(str::to_string);
        if value.get("version").and_then(Value::as_u64) != Some(1) {
            return None;
        }
        let proof = match (text("sha256"), text("publisher")) {
            (Some(hash), None) if valid_hash(&hash) => Proof::Hash(hash),
            (None, Some(name)) => Proof::Publisher(name),
            _ => return None,
        };
        Some(Self {
            user: text("user").filter(|sid| valid_sid(sid))?,
            app: text("app")?,
            proof,
            floor: match value.get("release") {
                None => None,
                Some(floor) => Some(Version::of(floor.as_str()?)?),
            },
            earlier_policy: value.get("earlierPolicy").and_then(Value::as_u64).and_then(|policy| u32::try_from(policy).ok()),
        })
    }

    pub fn proves(&self, program: &str, hash: &str, publisher: Option<&str>) -> Result<(), Refusal> {
        if !same_path(&self.app, program) {
            return Err(Refusal::OtherProgram);
        }
        let proven = match &self.proof {
            Proof::Hash(known) => known == hash,
            Proof::Publisher(known) => publisher == Some(known.as_str()),
        };
        if proven { Ok(()) } else { Err(Refusal::Changed) }
    }
}

fn libraries_listed(package: Option<&Package>, libraries_without_a_list: bool) -> bool {
    match package {
        Some(package) => package.libraries.iter().all(|(name, hash)| package.release.hash_of(name) == Some(hash.as_str())),
        None => !libraries_without_a_list,
    }
}

pub fn admit<'a>(allowed: &Allowed, caller: &Caller, package: Option<&'a Package>, libraries_without_a_list: bool) -> Result<Option<&'a Release>, Refusal> {
    if caller.user != allowed.user {
        return Err(Refusal::NotAllowed);
    }
    if !caller.older_than_connection || !same_path(&allowed.app, &caller.program) {
        return Err(Refusal::OtherProgram);
    }
    if !libraries_listed(package, libraries_without_a_list) {
        return Err(Refusal::Changed);
    }
    let recorded = allowed.proves(&caller.program, &caller.hash, caller.publisher.as_deref());
    let listed = package
        .filter(|package| package.release.hash_of(APP_PROGRAM) == Some(caller.listed.as_str()) && package.release.hash_of(SERVICE_PROGRAM).is_some())
        .map(|package| &package.release);
    match (listed, allowed.floor) {
        (Some(release), Some(floor)) if release.version >= floor => Ok(Some(release)),
        (Some(_), Some(_)) => recorded.map(|()| None).map_err(|_| Refusal::Older),
        _ => recorded.map(|()| None),
    }
}

pub fn may_see_console(allowed: &Allowed, session: u32, session_disconnected: bool, console: &Console) -> Result<(), Refusal> {
    let Some(shown) = console.session else { return Err(Refusal::OtherUser) };
    let mine = match &console.user {
        ConsoleUser::User(sid) => shown == session && *sid == allowed.user,
        ConsoleUser::Nobody => shown == session || session_disconnected,
        ConsoleUser::Unknown => false,
    };
    if mine { Ok(()) } else { Err(Refusal::OtherUser) }
}

/// `reach` is the account of the program for access before sign-in, when that part is on.
pub fn pipe_access(user: &str, reach: Option<&str>) -> Option<String> {
    if !valid_sid(user) || reach.is_some_and(|reach| !valid_sid(reach)) {
        return None;
    }
    let reach = reach.map(|reach| format!("(A;;{PIPE_RIGHTS};;;{reach})")).unwrap_or_default();
    Some(format!("O:SYG:SYD:P(D;;GA;;;NU)(A;;GA;;;SY)(A;;{PIPE_RIGHTS};;;{user}){reach}"))
}

pub fn service_access(user: &str, reach: Option<&str>) -> Option<String> {
    if !valid_sid(user) || reach.is_some_and(|reach| !valid_sid(reach)) {
        return None;
    }
    let reach = reach.map(|reach| format!("(A;;{SERVICE_RIGHTS};;;{reach})")).unwrap_or_default();
    Some(format!("D:P(A;;{ADMIN_SERVICE_RIGHTS};;;SY)(A;;{ADMIN_SERVICE_RIGHTS};;;BA)(A;;{SERVICE_RIGHTS};;;{user}){reach}"))
}

pub fn policy_with_services(earlier: Option<u32>) -> u32 {
    match earlier {
        Some(2 | 3) => 3,
        _ => 1,
    }
}

pub fn policy_after_removal(now: Option<u32>, earlier: Option<u32>) -> Option<u32> {
    if now == Some(policy_with_services(earlier)) { earlier } else { now }
}

pub fn display_number(id: &str) -> u16 {
    id.strip_prefix("DISPLAY").and_then(|number| number.parse().ok()).filter(|number| *number <= 64).unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::release::tests::{public, signed};
    use crate::release::{RELEASE_PRODUCT, verified};

    const ME: &str = "S-1-5-21-1-2-3-1001";
    const OTHER: &str = "S-1-5-21-1-2-3-1002";

    fn allowed() -> Allowed {
        Allowed { user: ME.into(), app: r"C:\Users\me\AppData\Local\CodeBot\codebot-tauri-shell.exe".into(), proof: Proof::Hash("a".repeat(64)), floor: None, earlier_policy: None }
    }

    fn caller() -> Caller {
        Caller {
            user: ME.into(),
            program: r"c:\users\me\appdata\local\codebot\CODEBOT-tauri-shell.exe".into(),
            hash: "a".repeat(64),
            listed: "a".repeat(64),
            publisher: None,
            session: 1,
            session_disconnected: false,
            older_than_connection: true,
        }
    }

    fn may_connect(allowed: &Allowed, caller: &Caller) -> Result<(), Refusal> {
        admit(allowed, caller, None, false).map(|_| ())
    }

    fn package(version: &str, app: &str, libraries: &[(&str, &str)]) -> Package {
        let keys = minisign::KeyPair::generate_unencrypted_keypair().unwrap();
        let text = json!({ "product": RELEASE_PRODUCT, "version": version, "files": { APP_PROGRAM: app, SERVICE_PROGRAM: "s", "listed.dll": "l" } }).to_string();
        let release = verified(text.as_bytes(), &signed(&text, &keys), &public(&keys)).unwrap();
        Package { release, libraries: libraries.iter().map(|(name, hash)| (name.to_string(), hash.to_string())).collect() }
    }

    fn updated() -> Caller {
        Caller { hash: "b".repeat(64), listed: "b".repeat(64), ..caller() }
    }

    fn since(version: &str) -> Allowed {
        Allowed { floor: Version::of(version), ..allowed() }
    }

    #[test]
    fn an_update_with_a_signed_list_is_accepted() {
        let next = package("1.0.1", &"b".repeat(64), &[("Listed.dll", "l")]);
        assert_eq!(admit(&since("1.0.0"), &updated(), Some(&next), true), Ok(Some(&next.release)));
        assert_eq!(admit(&since("1.0.1"), &updated(), Some(&next), true), Ok(Some(&next.release)));
    }

    #[test]
    fn an_update_is_refused_without_a_list_for_exactly_this_app() {
        let allowed = since("1.0.0");
        let next = package("1.0.1", &"b".repeat(64), &[]);
        assert_eq!(admit(&allowed, &updated(), None, false), Err(Refusal::Changed));
        assert_eq!(admit(&allowed, &Caller { listed: "c".repeat(64), ..updated() }, Some(&next), false), Err(Refusal::Changed));
        assert_eq!(admit(&allowed, &Caller { user: OTHER.into(), ..updated() }, Some(&next), false), Err(Refusal::NotAllowed));
        assert_eq!(admit(&allowed, &Caller { program: r"C:\Temp\codebot-tauri-shell.exe".into(), ..updated() }, Some(&next), false), Err(Refusal::OtherProgram));
        assert_eq!(admit(&allowed, &Caller { older_than_connection: false, ..updated() }, Some(&next), false), Err(Refusal::OtherProgram));
        assert_eq!(admit(&Allowed { floor: None, ..allowed }, &updated(), Some(&next), false), Err(Refusal::Changed));
    }

    #[test]
    fn an_older_version_is_refused_but_not_the_installed_one() {
        let old = package("1.0.1", &"b".repeat(64), &[]);
        assert_eq!(admit(&since("1.0.2"), &updated(), Some(&old), false), Err(Refusal::Older));
        let installed = package("1.0.1", &"a".repeat(64), &[]);
        assert_eq!(admit(&since("1.0.2"), &caller(), Some(&installed), false), Ok(None));
    }

    #[test]
    fn a_library_that_the_list_does_not_name_stops_the_app() {
        for libraries in [&[("version.dll", "x")][..], &[("listed.dll", "changed")][..]] {
            let next = package("1.0.1", &"b".repeat(64), libraries);
            assert_eq!(admit(&since("1.0.0"), &updated(), Some(&next), true), Err(Refusal::Changed));
            assert_eq!(admit(&since("1.0.0"), &caller(), Some(&next), true), Err(Refusal::Changed));
        }
        assert_eq!(admit(&since("1.0.0"), &caller(), None, true), Err(Refusal::Changed));
    }

    #[test]
    fn the_recorded_app_of_the_recorded_user_may_connect() {
        assert_eq!(may_connect(&allowed(), &caller()), Ok(()));
        let long = Caller { program: format!(r"\\?\{}", allowed().app), ..caller() };
        assert_eq!(may_connect(&allowed(), &long), Ok(()));
    }

    #[test]
    fn other_programs_and_users_are_refused() {
        assert_eq!(may_connect(&allowed(), &Caller { user: OTHER.into(), ..caller() }), Err(Refusal::NotAllowed));
        assert_eq!(may_connect(&allowed(), &Caller { program: r"C:\Windows\System32\cmd.exe".into(), ..caller() }), Err(Refusal::OtherProgram));
        assert_eq!(may_connect(&allowed(), &Caller { program: r"C:\Temp\codebot-tauri-shell.exe".into(), ..caller() }), Err(Refusal::OtherProgram));
        assert_eq!(may_connect(&allowed(), &Caller { hash: "b".repeat(64), ..caller() }), Err(Refusal::Changed));
        assert_eq!(may_connect(&allowed(), &Caller { older_than_connection: false, ..caller() }), Err(Refusal::OtherProgram));
    }

    #[test]
    fn a_signed_app_needs_the_recorded_publisher() {
        let signed = Allowed { proof: Proof::Publisher("CodeBot Publisher".into()), ..allowed() };
        assert_eq!(may_connect(&signed, &caller()), Err(Refusal::Changed));
        assert_eq!(may_connect(&signed, &Caller { publisher: Some("Someone".into()), ..caller() }), Err(Refusal::Changed));
        assert_eq!(may_connect(&signed, &Caller { publisher: Some("CodeBot Publisher".into()), hash: "c".repeat(64), ..caller() }), Ok(()));
    }

    #[test]
    fn the_screen_of_another_user_is_never_shown() {
        let console = |session: Option<u32>, user: ConsoleUser| Console { session, user };
        let me = || ConsoleUser::User(ME.into());
        assert_eq!(may_see_console(&allowed(), 1, false, &console(Some(1), me())), Ok(()));
        assert_eq!(may_see_console(&allowed(), 1, false, &console(Some(1), ConsoleUser::User(OTHER.into()))), Err(Refusal::OtherUser));
        assert_eq!(may_see_console(&allowed(), 1, true, &console(Some(2), ConsoleUser::User(OTHER.into()))), Err(Refusal::OtherUser));
        assert_eq!(may_see_console(&allowed(), 1, true, &console(Some(2), ConsoleUser::Nobody)), Ok(()));
        assert_eq!(may_see_console(&allowed(), 1, false, &console(Some(2), ConsoleUser::Nobody)), Err(Refusal::OtherUser));
        assert_eq!(may_see_console(&allowed(), 1, false, &console(Some(1), ConsoleUser::Unknown)), Err(Refusal::OtherUser));
        assert_eq!(may_see_console(&allowed(), 1, false, &console(None, ConsoleUser::Nobody)), Err(Refusal::OtherUser));
    }

    #[test]
    fn the_access_lists_name_only_the_system_administrators_and_the_user() {
        let pipe = pipe_access(ME, None).unwrap();
        assert!(pipe.starts_with("O:SY"));
        assert!(pipe.contains("(D;;GA;;;NU)"));
        assert!(pipe.ends_with(&format!("(A;;0x12008b;;;{ME})")));
        assert_eq!(pipe.matches("(A;").count(), 2);
        let with_program = pipe_access(ME, Some("S-1-5-80-1-2-3-4-5")).unwrap();
        assert_eq!(with_program.matches("(A;").count(), 3, "the program for access before sign-in");
        let service = service_access(ME, None).unwrap();
        let mine = service.rsplit('(').next().unwrap();
        for change in ["DC", "WP", "WD", "WO", "SD"] {
            let rights: Vec<&str> = mine.split(';').nth(2).unwrap().as_bytes().chunks(2).map(|pair| std::str::from_utf8(pair).unwrap()).collect();
            assert!(!rights.contains(&change), "{change}");
        }
        for wrong in ["", "WD", "S-1-5", "S-1-1-0)(A;;GA;;;WD", "S-1-", "S-1-5-", "S-1-5-x"] {
            assert!(pipe_access(wrong, None).is_none() && pipe_access(ME, Some(wrong)).is_none(), "{wrong}");
            assert!(service_access(wrong, None).is_none() && service_access(ME, Some(wrong)).is_none(), "{wrong}");
        }
    }

    #[test]
    fn the_record_keeps_its_content_and_a_broken_one_is_refused() {
        for proof in [Proof::Hash("0f".repeat(32)), Proof::Publisher("A, B".into())] {
            let record = Allowed { proof, floor: Version::of("0.81.30"), earlier_policy: Some(2), ..allowed() };
            assert_eq!(Allowed::from_json(&record.to_json()), Some(record));
        }
        let mut both = allowed().to_json();
        both["publisher"] = "x".into();
        assert_eq!(Allowed::from_json(&both), None);
        let mut short = allowed().to_json();
        short["sha256"] = "a".into();
        assert_eq!(Allowed::from_json(&short), None);
        let mut everyone = allowed().to_json();
        everyone["user"] = "WD".into();
        assert_eq!(Allowed::from_json(&everyone), None);
        let mut floor = allowed().to_json();
        floor["release"] = "new".into();
        assert_eq!(Allowed::from_json(&floor), None);
        assert_eq!(Allowed::from_json(&json!({})), None);
    }

    #[test]
    fn the_policy_comes_back_after_the_removal() {
        for earlier in [None, Some(0), Some(1), Some(2), Some(3)] {
            assert_eq!(policy_after_removal(Some(policy_with_services(earlier)), earlier), earlier);
        }
        assert_eq!(policy_after_removal(Some(0), Some(2)), Some(0));
        assert_eq!(policy_after_removal(None, Some(1)), None);
    }

    #[test]
    fn a_display_is_only_a_number() {
        assert_eq!(display_number("DISPLAY2"), 2);
        assert_eq!(display_number("DISPLAY900"), 0);
        assert_eq!(display_number(r"..\x"), 0);
    }

    #[test]
    fn refusals_keep_their_numbers() {
        for number in 1..=8 {
            assert_eq!(Refusal::of(number).number(), number);
        }
        assert_eq!(Refusal::of(200), Refusal::Failed);
    }
}
