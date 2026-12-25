//! Auth and authorization helpers against what the TypeScript code recorded, plus rate limit and session rules.
mod common;

use codebot_team::audit::{decode_audit_request, decode_audit_response};
use codebot_team::auth::*;
use codebot_team::side::{SideOptions, team_side_route_codec};
use common::{expect_result, fixture};
use serde_json::{Value, json};

#[test]
fn bearer_tokens_and_hashes_match() {
    let data = fixture("auth.json");
    for case in data["bearer"].as_array().unwrap() {
        let header = case["header"].as_str();
        assert_eq!(bearer_token(header).as_deref(), case["token"].as_str(), "{case}");
    }
    for case in data["hash"].as_array().unwrap() {
        assert_eq!(hash_token(case["token"].as_str().unwrap()), case["hash"].as_str().unwrap());
    }
    assert!(safe_text_equal("abc", "abc"));
    assert!(!safe_text_equal("abc", "abd"));
    assert!(!safe_text_equal("abc", "abcd"));
}

fn role(value: &Value) -> Option<TeamRole> {
    serde_json::from_value(value.clone()).ok()
}

#[test]
fn access_levels_and_roles_match() {
    let data = fixture("auth.json");
    let cases = data["levels"].as_array().unwrap();
    assert!(cases.len() > 100);
    for case in cases {
        let state = if case["state"] == "closed" {
            AgentAccess::Closed
        } else {
            AgentAccess::Open(serde_json::from_value(case["state"].clone()).unwrap())
        };
        let member: AccessMember = serde_json::from_value(case["member"].clone()).unwrap();
        let level = agent_access_level(&state, &member, case["agentId"].as_str().unwrap());
        assert_eq!(serde_json::to_value(level).unwrap(), case["level"], "{case}");
    }
    for case in data["canAdminister"].as_array().unwrap() {
        let parsed = role(&case["role"]);
        assert_eq!(can_administer_server(parsed), case["value"].as_bool().unwrap(), "{case}");
    }
    for case in data["rank"].as_array().unwrap() {
        let level: AgentAccessLevel = serde_json::from_value(case["level"].clone()).unwrap();
        assert_eq!(level.rank() as u64, case["rank"].as_u64().unwrap());
    }
}

#[test]
fn role_checks_use_the_host_texts() {
    assert_eq!(require_admin(TeamRole::Owner), Ok(()));
    assert_eq!(require_admin(TeamRole::Admin), Ok(()));
    assert_eq!(require_admin(TeamRole::Member).unwrap_err().status, 403);
    assert_eq!(require_admin(TeamRole::Member).unwrap_err().message, "Administrator access is required.");
    assert_eq!(require_owner(TeamRole::Admin).unwrap_err().message, "Only the owner of this server can do this.");
    assert_eq!(require_owner(TeamRole::Owner), Ok(()));
    use AgentAccessLevel::*;
    assert_eq!(require_agent_level(Manage, Manage), Ok(()));
    assert_eq!(require_agent_level(Chat, View), Ok(()));
    // No access answers like a missing agent.
    let hidden = require_agent_level(None, View).unwrap_err();
    assert_eq!((hidden.status, hidden.message.as_str()), (404, "Agent not found."));
    let view_only = require_agent_level(View, Chat).unwrap_err();
    assert_eq!((view_only.status, view_only.message.as_str()), (403, "You can only view this agent."));
    let denied = require_agent_level(Chat, Manage).unwrap_err();
    assert_eq!((denied.status, denied.message.as_str()), (403, "You cannot change this agent."));
}

fn member(id: &str, role: TeamRole, disabled: bool) -> TeamMember {
    TeamMember { id: id.into(), username: id.into(), name: None, role, disabled }
}

#[test]
fn sessions_expire_and_disabled_members_are_refused() {
    use std::sync::atomic::{AtomicI64, Ordering};
    use std::sync::Arc;
    let clock = Arc::new(AtomicI64::new(1_700_000_000_000));
    let reader = clock.clone();
    let mut store = MemorySessionStore::new(move || reader.load(Ordering::SeqCst));
    store.members = vec![member("m1", TeamRole::Member, false), member("m2", TeamRole::Admin, true)];
    let good = "A".repeat(32);
    let off = "B".repeat(32);
    let id = store.add_session(&good, "m1", "2023-11-15T00:00:00.000Z");
    store.add_session(&off, "m2", "2030-01-01T00:00:00.000Z");
    let found = store.authenticate_session(&good).expect("session");
    assert_eq!((found.session_id, found.member.id), (id, "m1".to_string()));
    assert!(store.authenticate_session("").is_none());
    assert!(store.authenticate_session("C".repeat(32).as_str()).is_none());
    assert!(store.authenticate_session(&off).is_none(), "disabled member");
    // 2023-11-15T00:00:00Z is 1700006400000: it expires after that.
    clock.store(1_700_006_400_000, Ordering::SeqCst);
    assert!(store.authenticate_session(&good).is_none(), "expired");
    // A remote (WebRTC) session is found first.
    store.remote_sessions.insert(
        hash_token(&good),
        AuthenticatedSession { member: member("m9", TeamRole::Owner, false), session_id: "remote".into(), session_expires_at: "2030-01-01T00:00:00.000Z".into() },
    );
    assert_eq!(store.authenticate_session(&good).unwrap().session_id, "remote");
}

#[test]
fn rate_limit_allows_five_attempts_per_window() {
    let mut limiter = RateLimiter::new(RATE_LIMIT_CAPACITY);
    let start = 1_000_000;
    for _ in 0..5 {
        assert!(limiter.check("1.2.3.4", " Ann ", start).is_ok());
    }
    let refused = limiter.check("1.2.3.4", "ann", start + 1).unwrap_err();
    assert_eq!((refused.status, refused.message.as_str()), (429, "Too many sign-in attempts. Try again later."));
    // Another user name or source has its own count.
    assert!(limiter.check("1.2.3.4", "bob", start).is_ok());
    assert!(limiter.check("5.6.7.8", "ann", start).is_ok());
    // The window ends after 15 minutes.
    assert!(limiter.check("1.2.3.4", "ann", start + RATE_LIMIT_WINDOW_MS).is_ok());
    // A full table refuses new keys but keeps counting known ones.
    let mut small = RateLimiter::new(2);
    assert!(small.check("a", "1", 0).is_ok());
    assert!(small.check("a", "2", 0).is_ok());
    assert_eq!(small.check("a", "3", 1).unwrap_err().status, 429);
    assert!(small.check("a", "1", 1).is_ok());
    // Old keys are swept after their window.
    assert!(small.check("a", "3", RATE_LIMIT_WINDOW_MS + 1).is_ok());
    assert!(small.len() <= 2);
}

#[test]
fn rate_limit_source_trusts_only_the_authenticated_session() {
    assert_eq!(rate_limit_source("1.2.3.4", Some("s1"), Some("s1")), "webrtc:s1");
    assert_eq!(rate_limit_source("1.2.3.4", Some("s1"), Some("s2")), "1.2.3.4");
    assert_eq!(rate_limit_source("1.2.3.4", Some("s1"), None), "1.2.3.4");
    assert_eq!(rate_limit_source("1.2.3.4", None, Some("s1")), "1.2.3.4");
}

#[test]
fn audit_log_keeps_the_newest_500_entries_newest_first() {
    let mut log = AuditLog::default();
    let entry = |n: usize, at: &str| AuditEntry { id: format!("e{n}"), at: at.into(), actor: None, change: json!({"kind": "x"}) };
    log.record("s", vec![entry(1, "2026-01-01T00:00:00.000Z"), entry(2, "2026-01-02T00:00:00.000Z")]);
    let ids: Vec<String> = log.read("s").into_iter().map(|e| e.id).collect();
    assert_eq!(ids, ["e2", "e1"]);
    log.record("s", (0..600).map(|n| entry(100 + n, "2026-02-01T00:00:00.000Z")).collect());
    assert_eq!(log.read("s").len(), SERVER_AUDIT_ENTRY_LIMIT);
    assert!(log.read("other").is_empty());
}

#[test]
fn a_joined_computer_can_ask_a_server_for_its_audit_log() {
    let path = "/v1/admin/host/audit";
    let codec = team_side_route_codec(path).expect("the audit log has a codec");
    let options = SideOptions::default();
    let log = json!({ "entries": [{ "id": "e1", "at": "2026-01-01T00:00:00.000Z", "actor": null, "change": { "kind": "x" } }] });
    assert_eq!(codec.request(path, &json!({}), &options).unwrap(), json!({}));
    assert_eq!(codec.response(path, 200, &log, &options).unwrap(), log);
    assert_eq!(codec.response(path, 403, &json!({ "error": "No" }), &options).unwrap(), json!({ "error": "No" }));
    assert!(codec.response(path, 200, &json!({}), &options).is_err());
}

#[test]
fn audit_codec_matches() {
    let data = fixture("audit-codec.json");
    for case in data["request"].as_array().unwrap() {
        let actual = decode_audit_request(&case["input"]).map_err(|e| e.to_string());
        expect_result(&case["input"].to_string(), &case["result"], actual, true);
    }
    let responses = data["response"].as_array().unwrap();
    assert!(responses.len() > 20);
    for case in responses {
        let status = case["status"].as_u64().unwrap() as u16;
        let actual = decode_audit_response(status, &case["input"]).map_err(|e| e.to_string());
        expect_result(&case["input"].to_string().chars().take(100).collect::<String>(), &case["result"], actual, true);
    }
}
