//! Conformance of the per-route body decoders: every route recorded by `tests/ts/record-wire.ts` is run through
//! the Rust interpreter and compared with what the real TypeScript decoder answered (value and key order).
mod common;

use codebot_team::js::stringify;
use codebot_team::wire::{route_codec, route_paths};
use common::fixture;
use serde_json::Value;

/// The Rust result, written as JavaScript writes it (`stringify`), must equal the exact text the TypeScript
/// encoder produced, byte for byte (key order, number format, escapes); errors compare the message.
fn same(label: &str, recorded: &Value, actual: Result<Value, codebot_team::error::ProtocolError>) {
    if let Some(expected) = recorded.get("text").and_then(Value::as_str) {
        let value = actual.unwrap_or_else(|e| panic!("{label}: expected ok {expected}, got error {e}"));
        assert_eq!(stringify(&value).as_bytes(), expected.as_bytes(), "{label}");
    } else {
        let message = recorded["err"].as_str().unwrap_or_default();
        match actual {
            Ok(value) => panic!("{label}: expected error {message:?}, got {value}"),
            Err(error) => assert_eq!(error.0, message, "{label}"),
        }
    }
}

fn check_group(file: &str) -> usize {
    let data = fixture(file);
    let mut cases = 0;
    for (path, entry) in data.as_object().unwrap() {
        let codec = route_codec(path).unwrap_or_else(|| panic!("{path}: no ported codec"));
        for case in entry["request"].as_array().unwrap() {
            same(&format!("{path} request {}", case["input"]), &case["result"], codec.decode_request(&case["input"]));
            cases += 1;
        }
        for case in entry["response"].as_array().unwrap() {
            let status = case["status"].as_u64().unwrap() as u16;
            same(&format!("{path} {status} {}", case["input"]), &case["result"], codec.decode_response(status, &case["input"]));
            cases += 1;
        }
    }
    cases
}

/// One fixture file per route group, in port order (team-plan.md section 5).
const GROUPS: &[&str] = &[
    "wire-host-info.json",
    "wire-members-access.json",
    "wire-agent-settings.json",
    "wire-conversation.json",
    "wire-providers-models.json",
    "wire-channels-connectors-vault-browser.json",
    "wire-workflows-routines-projects-crm.json",
    "wire-host-admin-misc.json",
];

#[test]
fn every_group_matches_typescript() {
    for file in GROUPS {
        assert!(check_group(file) > 100, "{file}");
    }
}

#[test]
fn every_ported_route_has_a_fixture() {
    let recorded: usize = GROUPS.iter().map(|file| fixture(file).as_object().unwrap().len()).sum();
    assert_eq!(route_paths().len(), recorded);
}

#[test]
fn error_envelope_text_limit() {
    let codec = route_codec("/v1/admin/host/timezone").unwrap();
    let long = |n: usize| serde_json::json!({ "error": "e".repeat(n) });
    assert!(codec.decode_response(400, &long(100_000)).is_ok());
    assert_eq!(codec.decode_response(400, &long(100_001)).unwrap_err().0, "Invalid admin text.");
}

/// The request bodies the phone sends for Live Pages (1.4.16) and the sidebar places must pass the wire decoder.
/// Before the table had these routes, the host refused them as "Invalid Team protocol v1 HTTP request.".
#[test]
fn phone_live_pages_and_sidebar_places_requests_decode() {
    use serde_json::json;
    for (path, body) in [
        ("/v1/live-pages/list", json!({})),
        ("/v1/live-pages/folders", json!({})),
        ("/v1/live-pages/preview", json!({ "path": "a/b.html", "fileId": "f1", "version": "3" })),
        ("/v1/live-pages/page", json!({ "path": "a/b.html" })),
        ("/v1/sidebar-placements", json!({})),
        ("/v1/sidebar-placements/set", json!({ "placements": { "p1": { "parentId": null, "beforeSectionId": "p2" } } })),
    ] {
        let codec = route_codec(path).unwrap_or_else(|| panic!("{path}: no ported codec"));
        assert_eq!(codec.decode_request(&body).unwrap_or_else(|e| panic!("{path}: {e}")), body, "{path}");
    }
    let list = route_codec("/v1/live-pages/list").unwrap();
    assert!(list.decode_response(200, &json!({ "pages": [], "complete": true })).is_ok());
}

/// The Velm routes of the phone (`velm-v1`) must pass the wire decoder, or the host refuses them as invalid requests.
#[test]
fn phone_velm_requests_decode() {
    use serde_json::json;
    for (path, body) in [
        ("/v1/velm/status", json!({})),
        ("/v1/velm/boards", json!({})),
        ("/v1/velm/board", json!({ "id": "My board" })),
    ] {
        let codec = route_codec(path).unwrap_or_else(|| panic!("{path}: no ported codec"));
        assert_eq!(codec.decode_request(&body).unwrap_or_else(|e| panic!("{path}: {e}")), body, "{path}");
    }
    let boards = route_codec("/v1/velm/boards").unwrap();
    assert!(boards.decode_response(200, &json!({ "state": "running", "boards": [], "spaces": [] })).is_ok());
}

#[test]
fn the_use_of_a_computer_decodes_without_unknown_fields() {
    use serde_json::json;
    let codec = route_codec("/v1/host/machine/usage").expect("a codec");
    let part = json!({ "kind": "agent", "share": 10_000, "agents": [{ "id": "a", "name": "Ada", "avatarSeed": "s:1" }] });
    let member = json!({ "cpu": { "parts": [part] }, "memory": null, "memoryTotalBytes": 16 });
    let mut sent = member.clone();
    sent["cpu"]["commands"] = json!(["secret"]);
    assert_eq!(codec.decode_response(200, &sent).expect("an answer"), member);
    sent["cpu"]["parts"][0]["kind"] = json!("robot");
    assert!(codec.decode_response(200, &sent).is_err());
}

#[test]
fn voice_server_requests_decode_without_an_address() {
    use serde_json::json;
    let speak = route_codec("/v1/voice-server/speak").expect("a codec");
    let sent = json!({ "text": "Hello", "address": "http://192.168.1.1/" });
    assert_eq!(speak.decode_request(&sent).expect("a request"), json!({ "text": "Hello" }));
    let status = route_codec("/v1/voice-server/status").expect("a codec");
    let routes = json!({ "dictation": true, "speech": false, "transcriptionModel": "whisper", "speechModel": null, "voice": null });
    assert_eq!(status.decode_response(200, &routes).expect("an answer"), routes);
    let transcribe = route_codec("/v1/voice-server/transcribe").expect("a codec");
    assert_eq!(transcribe.decode_response(200, &json!({ "text": "Hi" })).expect("an answer"), json!({ "text": "Hi" }));
}

/// The sidebar archive routes (the phone reads them) must pass the wire decoder; before the table had them, the host
/// refused them as "Invalid Team protocol v1 HTTP request.".
#[test]
fn sidebar_archive_requests_and_events_decode() {
    use serde_json::json;
    for (path, body) in [
        ("/v1/sidebar-archive", json!({})),
        (
            "/v1/sidebar-archive/set",
            json!({ "changes": [{ "kind": "agent", "id": "a1", "archived": true }, { "kind": "channel", "id": "c1", "archived": false }] }),
        ),
    ] {
        let codec = route_codec(path).unwrap_or_else(|| panic!("{path}: no ported codec"));
        assert_eq!(codec.decode_request(&body).unwrap_or_else(|e| panic!("{path}: {e}")), body, "{path}");
    }
    let set = route_codec("/v1/sidebar-archive/set").unwrap();
    assert!(set.decode_request(&json!({ "changes": [{ "kind": "team", "id": "a1", "archived": true }] })).is_err());
    assert!(set.decode_request(&json!({ "changes": [], "extra": 1 })).is_err());
    let read = route_codec("/v1/sidebar-archive").unwrap();
    let snapshot = json!({ "agents": ["a1"], "channels": [], "updatedAt": "2026-12-16T10:00:00.000Z" });
    assert_eq!(read.decode_response(200, &snapshot).unwrap(), snapshot);
    assert!(read.decode_response(200, &json!({ "agents": [1], "channels": [], "updatedAt": null })).is_err());

    // The change event reaches a peer, and so does a project event.
    let event = json!({ "type": "sidebar-archive-changed", "agents": ["a1"], "channels": [], "updatedAt": null });
    assert_eq!(codebot_team::events::optional_team_event(&event, false).unwrap(), Some(event));
    let projects = json!({ "type": "projects-changed", "projectId": null, "projects": [] });
    assert_eq!(codebot_team::events::projects_event(&projects).unwrap(), Some(projects.clone()));
    assert_eq!(codebot_team::events::optional_team_event(&projects, false).unwrap(), None);
    assert!(codebot_team::events::projects_event(&json!({ "type": "projects-changed", "projects": "x" })).is_err());
}
