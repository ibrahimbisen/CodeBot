//! QA (QA-WT): Team protocol input that the Rust port read differently from the TypeScript code, found by the random
//! differential of the codecs (`src/main/rust-bridge/qa-team-codec-fuzz.test.ts`) and the HTTP differential with
//! CODEBOT_RUST_TEAM off and on (`src/main/rust-bridge/qa-team-http.test.ts`). The expected values are what the
//! TypeScript code does on Node 24. See 69bec9a41:docs/rust-migration/status/qa-workflows-team-services.md (#13, #14).
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, RwLock};

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use codebot_team::api::{TeamApiState, router};
use codebot_team::auth::{AuditLog, MemorySessionStore, TeamMember, TeamRole};
use codebot_team::framing::{FileChunk, decode_file_chunk, encode_file_chunk};
use codebot_team::host::{HostConfig, HostRequest, Outcome, TeamHost};
use codebot_team::store::{MemoryIo, SharedTeamStore, TeamStore};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tower::ServiceExt;

const START: i64 = 1_800_000_000_000;
const PASSWORD: &str = "a long enough password";

/// A chunk frame with `id` (raw bytes) as its transfer id, offset 7 and one payload byte.
fn frame(id: &[u8]) -> Vec<u8> {
    let mut out = vec![2, u8::try_from(id.len()).unwrap()];
    out.extend_from_slice(id);
    out.extend_from_slice(&7u64.to_be_bytes());
    out.push(0xAB);
    out
}

/// QA bug #13. `decodeTeamProtocolV2FileChunk` reads the transfer id with `new TextDecoder("utf-8", { fatal: true })`,
/// which drops one leading byte order mark (its `ignoreBOM` is false), so a peer's `EF BB BF` + "abc" is transfer "abc".
/// Rust read it with `str::from_utf8`, kept U+FEFF and refused the chunk as invalid.
#[test]
fn a_byte_order_mark_before_the_transfer_id_is_dropped_like_text_decoder() {
    let chunk = decode_file_chunk(&frame(b"\xEF\xBB\xBFabc")).expect("TypeScript reads transfer abc");
    assert_eq!((chunk.transfer_id.as_str(), chunk.offset, chunk.bytes.as_slice()), ("abc", 7, &[0xAB][..]));
    // Only the first mark goes (a second one is text, and not a valid id character).
    assert_eq!(decode_file_chunk(&frame(b"\xEF\xBB\xBF\xEF\xBB\xBFabc")).unwrap_err().0, "Invalid Team protocol v2 file chunk.");
    // A mark alone leaves an empty id.
    assert_eq!(decode_file_chunk(&frame(b"\xEF\xBB\xBF")).unwrap_err().0, "Invalid Team protocol v2 file chunk.");
    // 128 characters after the mark are still an id of 128 (the frame's length byte counts the mark).
    let long = [b"\xEF\xBB\xBF".as_slice(), &[b'a'; 128]].concat();
    assert_eq!(decode_file_chunk(&frame(&long)).unwrap().transfer_id.len(), 128);
    // Elsewhere a U+FEFF is not dropped.
    assert_eq!(decode_file_chunk(&frame(b"ab\xEF\xBB\xBFc")).unwrap_err().0, "Invalid Team protocol v2 file chunk.");
    // The encoder is unchanged: what it writes still reads back.
    let encoded = encode_file_chunk(&FileChunk { transfer_id: "t-1".into(), offset: 9, bytes: vec![1, 2] }, None).unwrap();
    assert_eq!(decode_file_chunk(&encoded).unwrap().transfer_id, "t-1");
}

fn host() -> TeamHost {
    let now = Arc::new(AtomicI64::new(START));
    let clock = Arc::clone(&now);
    let mut store = TeamStore::new(MemoryIo::new(), move || clock.load(Ordering::SeqCst));
    store.initialize().unwrap();
    store.configure("Acme Team Server", "owner.one", PASSWORD).unwrap();
    TeamHost::with_clock(SharedTeamStore::new(store), HostConfig::default(), move || now.load(Ordering::SeqCst))
}

fn login_body(host: &TeamHost, address: &str, body: &[u8]) -> (u16, Value) {
    let request = HostRequest {
        method: "POST".into(),
        target: "/v1/auth/login".into(),
        remote_address: address.into(),
        body: Some(body.to_vec()),
        ..HostRequest::default()
    };
    match host.handle(&request) {
        Outcome::Json { status, value, .. } => (status, value),
        other => panic!("expected JSON, got {other:?}"),
    }
}

/// QA bug #14. TS `readJson` is `JSON.parse(body.toString("utf8"))`: a lone surrogate escape (`"\ud800"`, which
/// `JSON.stringify` writes for a string cut inside an emoji) parses, and bytes that are not UTF-8 become U+FFFD.
/// `TeamHost::read_json` used `serde_json::from_slice`, which refuses both, so the request failed with "A valid JSON
/// object is required." where TypeScript went on (here: signed in, or "wrong user name or password").
#[test]
fn request_bodies_are_read_like_json_parse_of_the_utf8_text() {
    let host = host();
    let unknown = login_body(&host, "1.1.1.1", br#"{"username":"nobody.here","password":"x"}"#);
    assert_eq!(unknown.0, 400);
    assert_ne!(unknown.1["error"], json!("A valid JSON object is required."));

    // A lone surrogate in a field that is not read: TS signs in.
    let body = format!(r#"{{"username":"owner.one","password":"{PASSWORD}","note":"Plan \ud83c"}}"#);
    let (status, value) = login_body(&host, "2.2.2.2", body.as_bytes());
    assert_eq!(status, 200, "{value}");
    assert_eq!(value["member"]["username"], json!("owner.one"));

    // A lone surrogate in the user name, and a byte that is not UTF-8: TS answers like for any unknown name.
    assert_eq!(login_body(&host, "3.3.3.3", br#"{"username":"lone.\ud800","password":"x"}"#), unknown);
    assert_eq!(login_body(&host, "4.4.4.4", b"{\"username\":\"utf.\xFF\",\"password\":\"x\"}"), unknown);

    // Still refused as in TS: text that is not JSON, and JSON that is not an object.
    for bad in [&b"{"[..], b"not json", b"\xEF\xBB\xBF{}", b""] {
        assert_eq!(login_body(&host, "5.5.5.5", bad), (400, json!({ "error": "A valid JSON object is required." })));
    }
}

/// QA bug #14, second reader: the axum audit route (`api.rs`, `POST /v1/admin/host/audit`) read its body with
/// `serde_json::from_slice` as well. TS `routeServerAudit` calls the same `readJson`. (The app serves Team routes through
/// `TeamHost`; this router is not on its path yet.)
#[tokio::test]
async fn the_audit_route_reads_its_body_like_json_parse() {
    const TOKEN: &str = "owner-token-0123456789abcdef";
    let mut store = MemorySessionStore::new(|| START);
    store.members =
        vec![TeamMember { id: "o".into(), username: "o".into(), name: Some("o".into()), role: TeamRole::Owner, disabled: false }];
    store.add_session(TOKEN, "o", "2030-01-01T00:00:00.000Z");
    let app = router(TeamApiState {
        sessions: Arc::new(store),
        server_id: Some("server-1".into()),
        audit: Arc::new(RwLock::new(AuditLog::default())),
    });
    let call = |body: &'static [u8]| {
        let app = app.clone();
        async move {
            let request = Request::builder()
                .method("POST")
                .uri("/v1/admin/host/audit")
                .header(header::AUTHORIZATION, format!("Bearer {TOKEN}"))
                .header("CodeBot-Capabilities", "server-audit-v1")
                .header("CodeBot-Protocol-Version", "9")
                .body(Body::from(body))
                .unwrap();
            let response = app.oneshot(request).await.unwrap();
            let status = response.status();
            let bytes = response.into_body().collect().await.unwrap().to_bytes();
            (status, serde_json::from_slice::<Value>(&bytes).unwrap())
        }
    };
    assert_eq!(call(br#"{}"#).await, (StatusCode::OK, json!({ "entries": [] })));
    assert_eq!(call(br#"{"note":"Plan \ud83c"}"#).await, (StatusCode::OK, json!({ "entries": [] })));
    assert_eq!(call(b"{\"note\":\"\xFF\"}").await, (StatusCode::OK, json!({ "entries": [] })));
    assert_eq!(call(b"{").await, (StatusCode::BAD_REQUEST, json!({ "error": "A valid JSON object is required." })));
}
