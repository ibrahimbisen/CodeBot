//! QA (QA-WT): `TeamHost` and `TeamStore` against `team-api-server.ts` and `team-store.ts` on text where JavaScript and
//! Rust disagree about white space. JS `String.prototype.trim` removes U+FEFF and keeps U+0085 (NEXT LINE); Rust
//! `str::trim` keeps U+FEFF and removes U+0085. The expected values are what the TypeScript code does (run on Node 24:
//! `stringField`, `#checkRate`, `firstHeaderValue`, `Number`, `isEmptyStoredFile`, `parseStoredJson`).
//! QA bugs #6, #7 and #8 were fixed during the QA run; these are regression tests now. See
//! 69bec9a41:docs/rust-migration/status/qa-workflows-team-services.md.
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};

use codebot_team::host::{HostConfig, HostRequest, Outcome, TeamHost};
use codebot_team::store::{MemoryIo, SharedTeamStore, TeamStore};
use serde_json::{Value, json};

const START: i64 = 1_800_000_000_000;
const PASSWORD: &str = "a long enough password";

fn host_with(config: HostConfig) -> TeamHost {
    let now = Arc::new(AtomicI64::new(START));
    let clock = Arc::clone(&now);
    let mut store = TeamStore::new(MemoryIo::new(), move || clock.load(Ordering::SeqCst));
    store.initialize().unwrap();
    store.configure("Acme Team Server", "owner.one", PASSWORD).unwrap();
    TeamHost::with_clock(SharedTeamStore::new(store), config, move || now.load(Ordering::SeqCst))
}

fn json_of(outcome: &Outcome) -> (u16, Value) {
    match outcome {
        Outcome::Json { status, value, .. } => (*status, value.clone()),
        other => panic!("expected JSON, got {other:?}"),
    }
}

fn login(host: &TeamHost, address: &str, username: &str, password: &str) -> (u16, Value) {
    let request = HostRequest {
        method: "POST".into(),
        target: "/v1/auth/login".into(),
        remote_address: address.into(),
        body: Some(serde_json::to_vec(&json!({ "username": username, "password": password })).unwrap()),
        ..HostRequest::default()
    };
    json_of(&host.handle(&request))
}

fn error_of(reply: &(u16, Value)) -> (u16, String) {
    (reply.0, reply.1["error"].as_str().unwrap_or_default().to_string())
}

/// Matching control: the limit counts "Owner.One " and "owner.one" as one name (JS and Rust trim ASCII space alike).
#[test]
fn the_sign_in_limit_counts_one_name_after_trim_and_lower_case() {
    let host = host_with(HostConfig::default());
    for _ in 0..5 {
        assert_eq!(login(&host, "1.1.1.1", "Owner.One ", "wrong password!!").0, 400);
    }
    assert_eq!(login(&host, "1.1.1.1", "owner.one", PASSWORD).0, 429);
}

/// TS: the rate key is `username.trim().toLowerCase()` (JS trim removes U+FEFF), so "owner.one\u{feff}" is the same key
/// as "owner.one" and gets 429 after five failures. Rust (`auth.rs` `RateLimiter::check`) keys on Rust `trim`, which
/// keeps U+FEFF, while `TeamStore::login` strips it with `js_trim`: every extra U+FEFF is a fresh key for the same
/// account, so the five-attempt limit can be passed by as many guesses as one likes.
#[test]
fn a_byte_order_mark_after_the_user_name_does_not_reset_the_sign_in_limit() {
    let host = host_with(HostConfig::default());
    for _ in 0..5 {
        assert_eq!(login(&host, "1.1.1.1", "owner.one", "wrong password!!").0, 400);
    }
    assert_eq!(login(&host, "1.1.1.1", "owner.one", "wrong password!!").0, 429);
    for marks in 1..=3 {
        let name = format!("owner.one{}", "\u{feff}".repeat(marks));
        assert_eq!(error_of(&login(&host, "1.1.1.1", &name, "wrong password!!")).0, 429, "{marks} U+FEFF");
    }
    // With the right password, after eight failures in the window, TS still answers 429.
    assert_eq!(login(&host, "1.1.1.1", "owner.one\u{feff}\u{feff}\u{feff}\u{feff}", PASSWORD).0, 429);
}

/// TS `stringField`: `!item.trim()` with JS trim. Values that JS trims to nothing are "required"; U+0085 is text.
#[test]
fn user_names_and_passwords_that_are_white_space_only_in_one_language() {
    let host = host_with(HostConfig::default());
    assert_eq!(error_of(&login(&host, "1.1.1.1", "\u{feff}", PASSWORD)), (400, "username is required.".into()));
    assert_eq!(error_of(&login(&host, "1.1.1.1", "owner.one", "\u{feff}")), (400, "password is required.".into()));
    assert_eq!(
        error_of(&login(&host, "1.1.1.1", "\u{85}", PASSWORD)),
        (400, "The username or password is incorrect.".into())
    );
}

/// TS `#protocolIssue`: `Number(firstHeaderValue(...))`; JS trim keeps U+0085 and `Number("8\u0085")` is NaN, so the
/// headers are invalid. Node passes a raw 0x85 byte of a header value on as U+0085 (latin1).
#[test]
fn a_protocol_header_that_ends_in_next_line_is_invalid() {
    let host = host_with(HostConfig { app_version: Some("1.2.3".into()), ..HostConfig::default() });
    let identity = |protocol: &str| {
        let request = HostRequest {
            method: "GET".into(),
            target: "/v1/identity".into(),
            remote_address: "1.1.1.1".into(),
            headers: vec![
                ("CodeBot-Protocol-Version".into(), protocol.into()),
                ("CodeBot-App-Version".into(), "1.0".into()),
            ],
            ..HostRequest::default()
        };
        json_of(&host.handle(&request))
    };
    assert_eq!(identity("8").0, 200);
    assert_eq!(identity("\u{feff}8").0, 200, "JS trim removes U+FEFF");
    let (status, value) = identity("8\u{85}");
    assert_eq!((status, value["code"].as_str()), (400, Some("protocol_error")));
}

/// TS `isEmptyStoredFile`: `contents.replaceAll("\0", "").trim() === ""` (JS trim). A file with only a byte order mark
/// is empty: it is set aside and the store starts unconfigured. A file with only U+0085 is not empty, and
/// `JSON.parse` refuses it: the file is damaged.
#[test]
fn a_file_of_only_a_byte_order_mark_is_empty_and_one_of_next_line_is_damaged() {
    for text in ["\u{feff}", "\u{feff}\r\n", "\0\u{feff}\0"] {
        let io = MemoryIo::with_text(text);
        let mut store = TeamStore::new(io.clone(), || START);
        assert!(store.initialize().is_ok(), "{text:?}: TS sets the empty file aside");
        assert!(!store.configured());
        assert_eq!(io.text(), None, "{text:?}: set aside");
    }
    let io = MemoryIo::with_text("\u{85}");
    let mut store = TeamStore::new(io.clone(), || START);
    assert!(store.initialize().is_err(), "TS: JSON.parse refuses U+0085, the file is damaged");
    assert_eq!(io.text().as_deref(), Some("\u{85}"), "a damaged file stays");
}

/// TS `parseStoredJson(this.#path, ...)`: "CodeBot cannot read {path}. The file is damaged." with the real path.
#[test]
fn the_damaged_file_message_names_the_file() {
    let dir = std::env::temp_dir().join(format!("qa-wt-team-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("team-server.json");
    std::fs::write(&path, "{ not json").unwrap();
    let error = TeamStore::open(&path).initialize().unwrap_err().to_string();
    let _ = std::fs::remove_dir_all(&dir);
    assert_eq!(error, format!("CodeBot cannot read {}. The file is damaged.", path.display()));
}
