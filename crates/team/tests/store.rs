//! `TeamStore` (src/store.rs): crypto against node:crypto output, the flows of team-store.ts, the file format.
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};

use codebot_team::auth::{SessionStore, TeamRole, hash_token};
use codebot_team::store::{
    MemberSummary, MemoryIo, RemoteSessionInput, RemoteSessionSeed, SharedTeamStore, StoreIo, TeamStore, fingerprint,
    hash_password, iso_from_ms,
    sign_message, slugify_server_name, validate_server_name, verify_password,
};
use serde_json::{Value, json};

const START: i64 = 1_800_000_000_000;

fn fixture() -> Value {
    serde_json::from_str(include_str!("fixtures/team-store-crypto.json")).unwrap()
}

/// A store with a clock that the test moves.
fn store_with_clock() -> (TeamStore, MemoryIo, Arc<AtomicI64>) {
    let io = MemoryIo::new();
    let now = Arc::new(AtomicI64::new(START));
    let clock = Arc::clone(&now);
    let store = TeamStore::new(io.clone(), move || clock.load(Ordering::SeqCst));
    (store, io, now)
}

const PASSWORD: &str = "a long enough password";

fn configured() -> (TeamStore, MemoryIo, Arc<AtomicI64>) {
    let (mut store, io, now) = store_with_clock();
    store.initialize().unwrap();
    store.configure("Acme Team Server", "Owner.One", PASSWORD).unwrap();
    (store, io, now)
}

#[test]
fn keys_signatures_and_fingerprints_match_node_crypto() {
    let fixture = fixture();
    for case in fixture["keys"].as_array().unwrap() {
        let public = case["publicKey"].as_str().unwrap();
        assert_eq!(fingerprint(public), case["fingerprint"].as_str().unwrap());
        let signature = sign_message(case["privateKey"].as_str().unwrap(), case["message"].as_str().unwrap()).unwrap();
        assert_eq!(signature, case["signature"].as_str().unwrap(), "Ed25519 is deterministic");
    }
}

#[test]
fn password_hashes_match_node_scrypt() {
    for case in fixture()["passwords"].as_array().unwrap() {
        let password = case["password"].as_str().unwrap();
        let salt = case["salt"].as_str().unwrap();
        let hash = case["hash"].as_str().unwrap();
        assert!(verify_password(password, Some(salt), Some(hash)), "{password:?}");
        assert!(!verify_password("not the password", Some(salt), Some(hash)));
    }
    assert!(!verify_password("x", None, Some("abc")));
    let (salt, hash) = hash_password("another long password").unwrap();
    assert_eq!(salt.len(), 22);
    assert!(verify_password("another long password", Some(&salt), Some(&hash)));
}

#[test]
fn token_hashes_match_node_crypto() {
    for case in fixture()["tokens"].as_array().unwrap() {
        assert_eq!(hash_token(case["token"].as_str().unwrap()), case["hash"].as_str().unwrap());
    }
}

#[test]
fn generated_keys_have_the_node_pem_shape_and_sign() {
    let (public, private) = codebot_team::store::generate_key_pair().unwrap();
    assert!(public.starts_with("-----BEGIN PUBLIC KEY-----\nMCowBQYDK2VwAyEA"));
    assert!(public.ends_with("-----END PUBLIC KEY-----\n"));
    assert!(private.starts_with("-----BEGIN PRIVATE KEY-----\nMC4CAQAwBQYDK2VwBCIEI"));
    assert!(private.ends_with("-----END PRIVATE KEY-----\n"));
    assert_eq!(public.len(), 113);
    assert_eq!(private.len(), 119);
    assert_eq!(sign_message(&private, "hello").unwrap().len(), 86);
}

#[test]
fn iso_text_matches_to_iso_string() {
    assert_eq!(iso_from_ms(0), "1970-01-01T00:00:00.000Z");
    assert_eq!(iso_from_ms(START), "2027-01-15T08:00:00.000Z");
    assert_eq!(iso_from_ms(8_640_000_000_000_000), "+275760-09-13T00:00:00.000Z");
    assert_eq!(iso_from_ms(-1), "1969-12-31T23:59:59.999Z");
    assert_eq!(iso_from_ms(253_402_300_800_000), "+010000-01-01T00:00:00.000Z");
}

#[test]
fn server_names_follow_the_ts_rules() {
    assert!(validate_server_name("Acme Team Server").is_ok());
    assert_eq!(validate_server_name("short").unwrap_err().0, "Server name must contain 6 to 32 characters.");
    assert_eq!(validate_server_name(&"x".repeat(33)).unwrap_err().0, "Server name must contain 6 to 32 characters.");
    assert_eq!(validate_server_name("!!!!!!!!!!").unwrap_err().0, "Server name must produce a valid public hostname.");
    assert_eq!(slugify_server_name("Café  Münster -- Ünï"), "cafe-munster-uni");
    assert_eq!(slugify_server_name("---a---"), "a");
    assert_eq!(slugify_server_name(&"ab-".repeat(30)).len(), 44);
    assert_eq!(slugify_server_name(&format!("{} b", "a".repeat(43))).len(), 43, "a cut that ends on a dash drops it");
}

#[test]
fn configure_writes_the_file_and_the_identity_matches_the_key() {
    let (store, io, _) = configured();
    assert!(store.configured());
    let identity = store.identity().unwrap();
    assert_eq!(identity.server_name, "Acme Team Server");
    assert_eq!(identity.fingerprint, fingerprint(&identity.public_key));
    assert!(!identity.enabled_on_launch);
    assert_eq!(identity.appearance, None);
    let text = io.text().unwrap();
    assert!(text.ends_with("}\n"));
    let file: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(file["version"], 2);
    assert_eq!(file["activeAccountId"], Value::Null);
    let host = &file["hosts"][0];
    assert_eq!(host["version"], 1);
    assert_eq!(host["members"][0]["username"], "owner.one");
    assert_eq!(host["members"][0]["role"], "owner");
    assert_eq!(host["members"][0]["email"], Value::Null);
    assert!(host["members"][0]["passwordHash"].as_str().unwrap().len() > 80);
    // The proof signs the challenge with the host key.
    let challenge = "abcdefghijklmnopqrstuvwxyz";
    let proof = store.identity_proof(challenge).unwrap();
    assert_eq!(proof.signature.len(), 86);
    assert!(store.identity_proof("short").is_none());
    assert!(store.identity_proof("has space in it!!!!!").is_none());
    let value = serde_json::to_value(&proof).unwrap();
    assert_eq!(value["serverId"], Value::String(identity.server_id.clone()));
    assert_eq!(value["challenge"], challenge);
}

#[test]
fn configure_twice_and_bad_input_are_refused() {
    let (mut store, _, _) = store_with_clock();
    assert!(store.configure("Acme Team Server", "ab", PASSWORD).unwrap_err().0.starts_with("Username"));
    assert_eq!(
        store.configure("Acme Team Server", "owner.one", "too short").unwrap_err().0,
        "Password must contain 12 to 256 characters."
    );
    store.configure("Acme Team Server", "owner.one", PASSWORD).unwrap();
    assert_eq!(
        store.configure("Acme Team Server", "owner.two", PASSWORD).unwrap_err().0,
        "The team server is already configured."
    );
}

#[test]
fn the_owner_logs_in_and_the_session_authenticates() {
    let (mut store, io, now) = configured();
    assert_eq!(
        store.login("OWNER.ONE ", "wrong password here").unwrap_err().0,
        "The username or password is incorrect."
    );
    assert_eq!(store.login("nobody", PASSWORD).unwrap_err().0, "The username or password is incorrect.");
    let signed_in = store.login(" Owner.One ", PASSWORD).unwrap();
    assert_eq!(signed_in.member.role, TeamRole::Owner);
    assert_eq!(signed_in.session_expires_at, iso_from_ms(START + 30 * 24 * 3_600_000));
    let found = store.authenticate_session(&signed_in.session_token).unwrap();
    assert_eq!(found.member.username, "owner.one");
    assert!(store.authenticate("not a token").is_none());
    assert!(store.authenticate("").is_none());
    // The stored session holds only the hash of the token.
    assert!(!io.text().unwrap().contains(&signed_in.session_token));
    assert!(io.text().unwrap().contains(&hash_token(&signed_in.session_token)));
    assert!(store.is_stored_owner_session(&found.session_id));
    // Expiry.
    now.store(START + 30 * 24 * 3_600_000 + 1, Ordering::SeqCst);
    assert!(store.authenticate(&signed_in.session_token).is_none());
}

#[test]
fn logout_and_revoke_end_sessions() {
    let (mut store, _, _) = configured();
    let first = store.login("owner.one", PASSWORD).unwrap();
    let second = store.login("owner.one", PASSWORD).unwrap();
    assert_eq!(store.list_sessions().unwrap().len(), 2);
    store.logout(&first.session_token).unwrap();
    assert!(store.authenticate(&first.session_token).is_none());
    let id = store.authenticate_session(&second.session_token).unwrap().session_id;
    store.revoke_session(&id).unwrap();
    assert!(store.authenticate(&second.session_token).is_none());
    assert!(store.list_sessions().unwrap().is_empty());
}

#[test]
fn a_member_keeps_at_most_ten_sessions() {
    let (mut store, _, now) = configured();
    let mut tokens = Vec::new();
    for step in 0..12 {
        now.store(START + step * 1_000, Ordering::SeqCst);
        tokens.push(store.login("owner.one", PASSWORD).unwrap().session_token);
    }
    assert_eq!(store.list_sessions().unwrap().len(), 10);
    assert!(store.authenticate(&tokens[0]).is_none());
    assert!(store.authenticate(&tokens[1]).is_none());
    assert!(store.authenticate(&tokens[2]).is_some());
    assert!(store.authenticate(&tokens[11]).is_some());
}

#[test]
fn invitations_join_and_expire() {
    let (mut store, _, now) = configured();
    let invite = store.create_invite(TeamRole::Member, None, false).unwrap();
    assert_eq!(invite.expires_at, iso_from_ms(START + 24 * 3_600_000));
    assert_eq!(invite.token.len(), 43);
    let preview = store.preview_invite(&invite.token).unwrap();
    assert_eq!((preview.role, preview.email_bound, preview.permanent), (TeamRole::Member, false, false));
    assert_eq!(store.preview_invite("nope").unwrap_err().0, "The invitation is invalid or expired.");
    // A taken user name is refused before the invitation is used.
    assert_eq!(
        store.accept_invite(&invite.token, "OWNER.ONE", "another long password").unwrap_err().0,
        "This username is already in use."
    );
    let joined = store.accept_invite(&invite.token, "Friend.One", "another long password").unwrap();
    assert_eq!(joined.member.role, TeamRole::Member);
    assert_eq!(joined.member.username, "friend.one");
    assert_eq!(store.authenticate(&joined.session_token).unwrap().id, joined.member.id);
    // A single use invitation is spent.
    assert_eq!(
        store.accept_invite(&invite.token, "Friend.Two", "another long password").unwrap_err().0,
        "The invitation is invalid or expired."
    );
    let summaries = store.list_invites().unwrap();
    assert_eq!(summaries.len(), 1);
    assert_eq!(summaries[0].used_at, Some(iso_from_ms(START)));
    // An invitation that expired cannot be used.
    let late = store.create_invite(TeamRole::Admin, None, false).unwrap();
    now.store(START + 24 * 3_600_000 + 1, Ordering::SeqCst);
    assert!(store.preview_invite(&late.token).is_err());
}

#[test]
fn permanent_invitations_count_uses_and_have_a_limit() {
    let (mut store, _, _) = configured();
    let link = store.create_invite(TeamRole::Member, None, true).unwrap();
    assert_eq!(link.expires_at, "+275760-09-13T00:00:00.000Z");
    assert!(store.preview_invite(&link.token).unwrap().permanent);
    store.accept_invite(&link.token, "friend.one", "another long password").unwrap();
    store.accept_invite(&link.token, "friend.two", "another long password").unwrap();
    assert_eq!(store.list_invites().unwrap()[0].use_count, 2);
    // Three enabled members is the default limit.
    assert_eq!(
        store.accept_invite(&link.token, "friend.three", "another long password").unwrap_err().0,
        "A host can have up to 3 members."
    );
    assert_eq!(
        store.create_invite(TeamRole::Member, Some("a@example.com"), true).unwrap_err().0,
        "A permanent invitation link cannot have an email address."
    );
    for _ in 0..4 {
        store.create_invite(TeamRole::Member, None, true).unwrap();
    }
    assert_eq!(
        store.create_invite(TeamRole::Member, None, true).unwrap_err().0,
        "A host can have up to 5 permanent invitation links."
    );
}

#[test]
fn an_email_invitation_needs_an_account() {
    let (mut store, _, _) = configured();
    assert_eq!(
        store.create_invite(TeamRole::Member, Some("nope"), false).unwrap_err().0,
        "Enter a valid email address."
    );
    assert_eq!(store.create_invite(TeamRole::Owner, None, false).unwrap_err().0, "Invalid invite role.");
    let invite = store.create_invite(TeamRole::Member, Some("  Friend@Example.COM "), false).unwrap();
    assert_eq!(invite.email.as_deref(), Some("friend@example.com"));
    assert!(store.preview_invite(&invite.token).unwrap().email_bound);
    assert_eq!(
        store.accept_invite(&invite.token, "friend.one", "another long password").unwrap_err().0,
        "This invitation requires a verified CodeBot account."
    );
    let id = store.list_invites().unwrap()[0].id.clone();
    store.revoke_invite(&id).unwrap();
    assert!(store.list_invites().unwrap().is_empty());
}

#[test]
fn members_can_be_changed_disabled_and_removed() {
    let (mut store, _, _) = configured();
    let invite = store.create_invite(TeamRole::Member, None, false).unwrap();
    let joined = store.accept_invite(&invite.token, "friend.one", "another long password").unwrap();
    let id = joined.member.id.clone();
    let owner_id = store.owner_member_id().unwrap();
    assert_eq!(
        store.update_member(&owner_id, Some(TeamRole::Member), None).unwrap_err().0,
        "The owner account cannot be changed."
    );
    assert_eq!(store.remove_member(&owner_id).unwrap_err().0, "The owner account cannot be removed.");
    assert_eq!(store.remove_member("missing").unwrap_err().0, "Team member not found.");
    assert_eq!(store.update_member(&id, Some(TeamRole::Owner), None).unwrap_err().0, "Invalid role.");
    let changed = store.update_member(&id, Some(TeamRole::Admin), None).unwrap();
    assert_eq!(changed.role, TeamRole::Admin);
    // Disabling a member ends its sessions and blocks sign in.
    let disabled = store.update_member(&id, None, Some(true)).unwrap();
    assert!(disabled.disabled);
    assert!(store.authenticate(&joined.session_token).is_none());
    assert_eq!(
        store.login("friend.one", "another long password").unwrap_err().0,
        "The username or password is incorrect."
    );
    store.update_member(&id, None, Some(false)).unwrap();
    assert!(store.login("friend.one", "another long password").is_ok());
    store.remove_member(&id).unwrap();
    assert!(store.member(&id).is_none());
    assert_eq!(store.list_stored_members().len(), 1);
}

#[test]
fn changing_the_password_ends_the_sessions_of_the_member() {
    let (mut store, _, _) = configured();
    let owner_id = store.owner_member_id().unwrap();
    let session = store.login("owner.one", PASSWORD).unwrap();
    assert_eq!(
        store.change_password(&owner_id, "wrong password here", "a brand new password").unwrap_err().0,
        "The current password is incorrect."
    );
    assert_eq!(
        store.change_password(&owner_id, PASSWORD, "short").unwrap_err().0,
        "Password must contain 12 to 256 characters."
    );
    store.change_password(&owner_id, PASSWORD, "a brand new password").unwrap();
    assert!(store.authenticate(&session.session_token).is_none());
    assert!(store.login("owner.one", PASSWORD).is_err());
    assert!(store.login("owner.one", "a brand new password").is_ok());
}

#[test]
fn remote_sessions_live_in_memory_only() {
    let (mut store, io, now) = configured();
    let owner_id = store.owner_member_id().unwrap();
    let before = io.text().unwrap();
    let opened = store
        .open_remote_session(RemoteSessionInput {
            session_id: "remote-1".into(),
            membership_id: owner_id.clone(),
            user_id: "user-1".into(),
            role: TeamRole::Admin,
            expires_at: Some(START + 60_000),
        })
        .unwrap();
    // The stored member answers with the role of the control plane.
    assert_eq!(opened.member.role, TeamRole::Admin);
    assert_eq!(opened.member.username, "owner.one");
    let unknown = store
        .open_remote_session(RemoteSessionInput {
            session_id: "remote-2".into(),
            membership_id: "membership-9".into(),
            user_id: "user-9".into(),
            role: TeamRole::Member,
            expires_at: None,
        })
        .unwrap();
    assert_eq!(unknown.member.username, "user-9");
    assert_eq!(io.text().unwrap(), before, "no file write");
    assert_eq!(store.authenticate_session(&opened.session_token).unwrap().session_id, "remote-1");
    let members = store.list_members().unwrap();
    assert_eq!(members.len(), 2);
    assert!(store.list_sessions().unwrap().iter().any(|session| session.id == "remote-2"));
    assert!(!store.is_stored_owner_session("remote-1"));
    store.close_remote_session("remote-1");
    assert!(store.authenticate(&opened.session_token).is_none());
    now.store(START + 61_000, Ordering::SeqCst);
    assert!(store.authenticate(&opened.session_token).is_none());
    store.revoke_session("remote-2").unwrap();
    assert!(store.authenticate(&unknown.session_token).is_none());
}

#[test]
fn a_change_of_the_access_of_a_person_ends_the_live_sessions_of_that_person() {
    let (mut store, _io, _now) = configured();
    let owner_id = store.owner_member_id().unwrap();
    let invite = store.create_invite(TeamRole::Admin, None, false).unwrap();
    let person = store.accept_invite(&invite.token, "ada", "correct horse battery").unwrap().member;
    let connect = |store: &mut TeamStore, session: &str, member: &str| {
        let input = RemoteSessionInput {
            session_id: session.into(),
            membership_id: member.into(),
            user_id: "user-1".into(),
            role: TeamRole::Admin,
            expires_at: Some(START + 60_000),
        };
        store.open_remote_session(input).unwrap().session_token
    };
    let of_owner = connect(&mut store, "session-owner", &owner_id);
    let first = connect(&mut store, "session-1", &person.id);
    assert_eq!(store.remote_sessions_of(&person.id), ["session-1"]);
    let life = store.session_life("session-1").unwrap();
    assert_eq!((life.expires_at, life.stored), (START + 60_000, false));
    store.update_member(&person.id, Some(TeamRole::Admin), None).unwrap();
    assert!(store.authenticate(&first).is_some(), "nothing changed");
    store.update_member(&person.id, Some(TeamRole::Member), None).unwrap();
    assert!(store.authenticate(&first).is_none());
    assert!(store.session_life("session-1").is_none());
    let second = connect(&mut store, "session-2", &person.id);
    store.update_member(&person.id, None, Some(true)).unwrap();
    assert!(store.authenticate(&second).is_none());
    let third = connect(&mut store, "session-3", &person.id);
    store.remove_member(&person.id).unwrap();
    assert!(store.authenticate(&third).is_none());
    assert!(store.authenticate(&of_owner).is_some());
}

/// A copy of a TS remote session (`team:host.handle`) is listed and revoked like one, never authenticates, and the
/// lists keep the order the sessions were opened in (a JS `Map`), not the order of their times.
#[test]
fn seeded_remote_sessions_list_in_open_order_and_are_no_way_in() {
    let (mut store, io, _) = configured();
    let before = io.text().unwrap();
    let far = "2999-01-01T00:00:00.000Z".to_string();
    let member = |id: &str| MemberSummary {
        id: id.into(),
        username: format!("{id}.name"),
        email: None,
        name: None,
        avatar_url: None,
        chat_color: None,
        role: TeamRole::Member,
        created_at: "2026-01-01T00:00:00.000Z".into(),
        disabled: false,
    };
    for (id, created) in [("b", "2026-01-02T00:00:00.000Z"), ("a", "2026-01-01T00:00:00.000Z"), ("c", "2026-01-02T00:00:00.000Z")] {
        store.seed_remote_session(RemoteSessionSeed {
            session_id: format!("r-{id}"),
            member: member(id),
            created_at: created.into(),
            session_expires_at: far.clone(),
        });
    }
    let ids: Vec<String> = store.list_sessions().unwrap().into_iter().map(|session| session.id).collect();
    assert_eq!(ids, ["r-b", "r-a", "r-c"]);
    let names: Vec<String> = store.list_members().unwrap().into_iter().map(|member| member.username).collect();
    assert_eq!(names, ["owner.one", "b.name", "a.name", "c.name"]);
    for guess in ["r-a", "seed:0", "seed:1", "seed:2", "seed:3", ""] {
        assert!(store.authenticate_session(guess).is_none(), "{guess}");
    }
    store.revoke_session("r-a").unwrap();
    assert!(!store.list_sessions().unwrap().iter().any(|session| session.id == "r-a"));
    assert_eq!(serde_json::from_str::<Value>(&io.text().unwrap()).unwrap(), serde_json::from_str::<Value>(&before).unwrap());
}

#[test]
fn the_file_survives_a_restart_and_unknown_keys_stay() {
    let (mut store, io, now) = configured();
    let session = store.login("owner.one", PASSWORD).unwrap();
    // A key that this build does not know (a newer TS build wrote it) is kept when Rust saves.
    let mut file: Value = serde_json::from_str(&io.text().unwrap()).unwrap();
    file["hosts"][0]["futureSetting"] = json!({ "on": true });
    file["hosts"][0]["members"][0]["badge"] = json!("gold");
    file["replacedHosts"] = json!([]);
    io.write(&format!("{}\n", serde_json::to_string(&file).unwrap())).unwrap();
    let clock = Arc::clone(&now);
    let mut again = TeamStore::new(io.clone(), move || clock.load(Ordering::SeqCst));
    again.initialize().unwrap();
    assert_eq!(again.identity(), store.identity());
    assert_eq!(again.authenticate(&session.session_token).unwrap().username, "owner.one");
    again.set_enabled_on_launch(&again.identity().unwrap().server_id, true).unwrap();
    let saved: Value = serde_json::from_str(&io.text().unwrap()).unwrap();
    assert_eq!(saved["hosts"][0]["futureSetting"], json!({ "on": true }));
    assert_eq!(saved["hosts"][0]["members"][0]["badge"], "gold");
    assert_eq!(saved["hosts"][0]["enabledOnLaunch"], true);
    assert_eq!(saved["replacedHosts"], json!([]));
    assert_eq!(
        again.set_enabled_on_launch("other", true).unwrap_err().0,
        "This server is no longer the active one for the signed-in account."
    );
}

#[test]
fn a_publish_choice_of_an_older_release_is_kept_once() {
    let (mut store, io, now) = configured();
    store.keep_earlier_publish_choice().unwrap();
    assert!(!store.publish_turned_off(), "a host of this release is published by default");
    for (enabled, off) in [(false, true), (true, false)] {
        let mut file: Value = serde_json::from_str(&io.text().unwrap()).unwrap();
        let host = file["hosts"][0].as_object_mut().unwrap();
        host.remove("publishChoiceKept");
        host.remove("publishTurnedOff");
        host.insert("enabledOnLaunch".into(), json!(enabled));
        io.write(&format!("{}\n", serde_json::to_string(&file).unwrap())).unwrap();
        let clock = Arc::clone(&now);
        let mut older = TeamStore::new(io.clone(), move || clock.load(Ordering::SeqCst));
        older.initialize().unwrap();
        older.keep_earlier_publish_choice().unwrap();
        assert_eq!(older.publish_turned_off(), off, "enabledOnLaunch {enabled}");
        let server_id = older.identity().unwrap().server_id;
        older.set_enabled_on_launch(&server_id, true).unwrap();
        older.keep_earlier_publish_choice().unwrap();
        assert!(!older.publish_turned_off(), "the check runs once");
    }
}

#[test]
fn a_version_one_host_file_is_migrated_and_expired_entries_are_pruned() {
    let (mut store, io, _) = configured();
    let owner = store.owner_member_id().unwrap();
    let _ = store.login("owner.one", PASSWORD).unwrap();
    let mut host: Value = serde_json::from_str(&io.text().unwrap()).unwrap();
    let mut single = host["hosts"][0].take();
    single["sessions"].as_array_mut().unwrap().push(json!({
        "id": "old", "memberId": owner, "tokenHash": "x", "expiresAt": "2020-01-01T00:00:00.000Z", "createdAt": "2019-12-01T00:00:00.000Z"
    }));
    single["invites"] = json!([
        { "id": "gone", "tokenHash": "a", "role": "member", "expiresAt": "2020-01-01T00:00:00.000Z", "usedAt": null },
        { "id": "spent", "tokenHash": "b", "role": "member", "expiresAt": "2020-01-01T00:00:00.000Z", "usedAt": "2019-12-31T00:00:00.000Z" }
    ]);
    let legacy = MemoryIo::with_text(&format!("{}\n", serde_json::to_string(&single).unwrap()));
    let mut migrated = TeamStore::new(legacy.clone(), || START);
    migrated.initialize().unwrap();
    assert!(migrated.configured());
    let saved: Value = serde_json::from_str(&legacy.text().unwrap()).unwrap();
    assert_eq!(saved["version"], 2);
    assert_eq!(saved["hosts"].as_array().unwrap().len(), 1);
    assert_eq!(saved["hosts"][0]["sessions"].as_array().unwrap().len(), 1, "the expired session is dropped");
    let invites = saved["hosts"][0]["invites"].as_array().unwrap();
    assert_eq!(invites.len(), 1, "an unused expired invite is dropped, a spent one stays");
    assert_eq!(invites[0]["id"], "spent");
}

#[test]
fn a_damaged_file_is_never_overwritten() {
    let io = MemoryIo::with_text("{ not json");
    let mut store = TeamStore::new(io.clone(), || START);
    assert!(store.initialize().unwrap_err().0.contains("The file is damaged."));
    assert!(store.configure("Acme Team Server", "owner.one", PASSWORD).is_err());
    assert_eq!(io.text().unwrap(), "{ not json");
    // Valid JSON of another shape: the store starts but refuses to write.
    let io = MemoryIo::with_text("{\"version\": 7}");
    let mut store = TeamStore::new(io.clone(), || START);
    store.initialize().unwrap();
    assert_eq!(
        store.configure("Acme Team Server", "owner.one", PASSWORD).unwrap_err().0,
        "This computer's team server file could not be read. Move it aside before configuring a server, so it is not overwritten."
    );
    assert_eq!(io.text().unwrap(), "{\"version\": 7}");
    assert!(!store.configured());
    // An empty file is set aside and the store starts fresh.
    let io = MemoryIo::with_text("  \0\n");
    let mut store = TeamStore::new(io.clone(), || START);
    store.initialize().unwrap();
    assert!(store.configure("Acme Team Server", "owner.one", PASSWORD).is_ok());
}

#[test]
fn a_failed_write_leaves_the_memory_as_it_was() {
    let (mut store, io, _) = configured();
    io.fail_writes(true);
    assert_eq!(store.create_invite(TeamRole::Member, None, false).unwrap_err().0, "ENOSPC: no space left on device");
    assert!(store.list_invites().unwrap().is_empty());
    assert!(store.login("owner.one", PASSWORD).is_err());
    assert!(store.list_sessions().unwrap().is_empty());
    io.fail_writes(false);
    assert!(store.create_invite(TeamRole::Member, None, false).is_ok());
}

#[test]
fn the_shared_store_answers_the_auth_layer() {
    let (mut store, _, _) = configured();
    let session = store.login("owner.one", PASSWORD).unwrap();
    let shared = SharedTeamStore::new(store);
    let answer = shared.authenticate_session(&session.session_token).unwrap();
    assert_eq!(answer.member.username, "owner.one");
    assert_eq!(answer.member.role, TeamRole::Owner);
    assert!(shared.authenticate_session("nope").is_none());
}

#[test]
fn a_second_lock_on_one_thread_fails_and_the_store_goes_on() {
    let (store, _, _) = configured();
    let shared = SharedTeamStore::new(store);
    let held = shared.lock();
    let again = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| shared.lock().configured()));
    assert!(again.is_err(), "it does not wait for itself");
    let other = shared.clone();
    let waits = std::thread::spawn(move || other.lock().configured());
    drop(held);
    assert!(waits.join().unwrap(), "another thread waits and then has the lock");
    assert!(shared.lock().configured());
}

#[test]
fn the_store_reads_and_writes_a_real_file() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("nested").join("codebot-team-server-v2.json");
    let mut store = TeamStore::open(&path);
    store.initialize().unwrap();
    store.configure("Acme Team Server", "owner.one", PASSWORD).unwrap();
    assert!(path.exists());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
    }
    let leftovers: Vec<_> = std::fs::read_dir(path.parent().unwrap()).unwrap().collect();
    assert_eq!(leftovers.len(), 1, "no temporary file stays");
    let mut again = TeamStore::open(&path);
    again.initialize().unwrap();
    assert_eq!(again.identity(), store.identity());
}
