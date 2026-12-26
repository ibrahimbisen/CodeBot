//! Access before sign-in (docs/codebot/windows-lock-screen.md#before-sign-in): the rules of the second service, the
//! program that keeps the PC reachable while nobody is signed in, and the record that it reads.
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::release::{Release, Version, listed_hash};
use crate::rules::{Console, ConsoleUser, valid_sid};

pub const PROGRAM: &str = "codebot-before-sign-in.exe";
pub const SERVICE_NAME: &str = "CodeBotBeforeSignIn";
/// The account of the service: Windows makes it with the service, and only this service runs as it.
pub const ACCOUNT: &str = r"NT SERVICE\CodeBotBeforeSignIn";
pub const FOLDER: &str = "before-sign-in";
pub const RECORD_FILE: &str = "record.json";
/// Beside the folder, readable by the user: [`Record::stamp`] of the installed record.
pub const STAMP_FILE: &str = "before-sign-in.stamp";
pub const RECORD_BYTES: usize = 64 * 1024;

/// Beside [`RECORD_FILE`], the only folder that the program can write.
pub const STATE_FOLDER: &str = "state";

fn text<'a>(record: &'a Value, pointer: &str) -> Option<&'a str> {
    record.pointer(pointer)?.as_str().filter(|text| !text.is_empty())
}

/// Of the record, for the request to an administrator: the elevated program takes the file only when it has this.
pub fn record_digest(record: &[u8]) -> String {
    Sha256::digest(record).iter().map(|byte| format!("{byte:02x}")).collect()
}

/// Whether `program` may become the program of the second service. `floor`: the newest release of the app that the
/// lock screen part accepted. Above 0.0.0 the app is a signed release, and only the program of its signed list is
/// taken; a test build has no list.
pub fn may_install(floor: Option<Version>, release: Option<&Release>, program: &[u8]) -> bool {
    if floor.is_none_or(|floor| floor == Version::default()) {
        return true;
    }
    release.is_some_and(|release| Some(release.version) >= floor && release.hash_of(PROGRAM) == Some(listed_hash(program.to_vec()).as_str()))
}

/// What the setting compares to see that the installed record is still the one of this server. The record is the
/// setup file of `codebot-preboot-host`, which checks it in full. `None`: it is not such a file.
///
/// The stamp holds no secret: the host credential has too much chance in it to be guessed from a hash.
pub fn stamp(record: &[u8]) -> Option<String> {
    if record.len() > RECORD_BYTES {
        return None;
    }
    let record: Value = serde_json::from_slice(record).ok()?;
    let parts = [
        text(&record, "/hostId")?,
        text(&record, "/machineToken")?,
        text(&record, "/team/activeAccountId")?,
        text(&record, "/team/hosts/0/publicKey")?,
    ];
    let private_network = record["privateNetwork"].as_bool().unwrap_or_default();
    Some(Sha256::digest(json!([parts, private_network]).to_string().as_bytes()).iter().map(|byte| format!("{byte:02x}")).collect())
}

/// The program runs only while nobody uses the screen and the owner has no Windows session: with one, the app of
/// that session is the server, also while the screen shows the sign-in page (Switch user).
pub fn may_run(console: &Console, owner_has_session: bool) -> bool {
    console.session.is_some() && console.user == ConsoleUser::Nobody && !owner_has_session
}

fn access(program: &str, rights: &str) -> Option<String> {
    valid_sid(program).then(|| format!("D:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)(A;OICI;{rights};;;{program})"))
}

/// The access list of the folder of the record: the system and administrators, and the program may read.
pub fn folder_access(program: &str) -> Option<String> {
    access(program, "0x1200a9")
}

/// The access list of [`STATE_FOLDER`]: the program may also write there.
pub fn state_access(program: &str) -> Option<String> {
    access(program, "0x1301bf")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_stamp_follows_the_server_and_its_credential() {
        let record = |token: &str| {
            json!({ "version": 1, "hostId": "h1", "machineToken": token, "team": { "activeAccountId": "u1", "hosts": [{ "publicKey": "P" }] } })
                .to_string()
        };
        assert_eq!(stamp(record("a").as_bytes()), stamp(record("a").as_bytes()));
        assert_ne!(stamp(record("a").as_bytes()), stamp(record("b").as_bytes()));
        let private = record("a").replacen('{', r#"{"privateNetwork":true,"#, 1);
        assert_ne!(stamp(record("a").as_bytes()), stamp(private.as_bytes()));
        assert!(stamp(record("").as_bytes()).is_none());
        assert!(stamp(b"[]").is_none());
        assert!(stamp(&vec![b' '; RECORD_BYTES + 1]).is_none());
    }

    #[test]
    fn it_runs_only_when_nobody_is_signed_in() {
        let console = |user| Console { session: Some(1), user };
        assert!(may_run(&console(ConsoleUser::Nobody), false));
        assert!(!may_run(&console(ConsoleUser::Nobody), true), "the owner switched users: the app serves");
        assert!(!may_run(&console(ConsoleUser::User("S-1-5-21-1".into())), false));
        assert!(!may_run(&console(ConsoleUser::Unknown), false));
        assert!(!may_run(&Console { session: None, user: ConsoleUser::Nobody }, false));
    }

    #[test]
    fn a_signed_release_installs_only_its_listed_program() {
        let keys = minisign::KeyPair::generate_unencrypted_keypair().unwrap();
        let program = b"the program".to_vec();
        let list = format!(
            r#"{{"product":"{}","version":"2.0.0","files":{{"{PROGRAM}":"{}"}}}}"#,
            crate::release::RELEASE_PRODUCT,
            listed_hash(program.clone())
        );
        let release = crate::release::verified(list.as_bytes(), &crate::release::tests::signed(&list, &keys), &crate::release::tests::public(&keys)).unwrap();
        let floor = Version::of("2.0.0");
        assert!(may_install(floor, Some(&release), &program));
        assert!(!may_install(floor, Some(&release), b"another program"));
        assert!(!may_install(floor, None, &program), "the list is gone");
        assert!(!may_install(Version::of("3.0.0"), Some(&release), &program), "an older release");
        assert!(may_install(Some(Version::default()), None, &program), "a test build");
        assert_ne!(record_digest(b"a"), record_digest(b"b"));
    }

    #[test]
    fn users_get_no_right_on_the_record() {
        let access = folder_access("S-1-5-80-1-2-3-4-5").unwrap();
        assert!(access.starts_with("D:P"), "nothing is inherited");
        assert!(!access.contains(";BU)") && !access.contains(";WD)") && !access.contains(";AU)"));
        assert!(folder_access("Everyone").is_none());
        assert!(state_access("Everyone").is_none());
    }
}
