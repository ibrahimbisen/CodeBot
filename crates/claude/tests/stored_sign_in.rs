//! `account/read` with the stored sign-in of Claude, as `scripts/claude-stored-sign-in-e2e.ts`: a start of
//! `claude auth status` can use up the sign-in, so only a computer without one starts it.
#![cfg(unix)]

mod support;

use serde_json::{Value, json};
use std::time::{SystemTime, UNIX_EPOCH};
use support::World;

const DAY: i64 = 86_400_000;

/// A sign-in whose access token is over, as at the first start of a day.
fn sign_in(world: &World, refresh_token: &str, refresh_ends_in: i64) {
    let now = SystemTime::now().duration_since(UNIX_EPOCH).expect("time").as_millis() as i64;
    let oauth = json!({
        "accessToken": "access", "refreshToken": refresh_token, "expiresAt": now - 60_000,
        "refreshTokenExpiresAt": now + refresh_ends_in, "scopes": ["user:inference"], "subscriptionType": "max",
    });
    let account = json!({"emailAddress": "owner@example.invalid", "organizationUuid": "org-owner", "organizationName": "Owner"});
    let folder = world.config_directory();
    std::fs::write(folder.join(".credentials.json"), json!({"claudeAiOauth": oauth}).to_string()).expect("credentials");
    std::fs::write(folder.join(".claude.json"), json!({"oauthAccount": account}).to_string()).expect("account");
}

fn sign_out(world: &World) {
    std::fs::remove_file(world.config_directory().join(".credentials.json")).expect("credentials");
}

/// The account, and how often the CLI was asked for it.
async fn read(world: &World) -> (Value, usize) {
    let checks = || world.launches().iter().filter(|launch| launch["args"][0] == "auth").count();
    let before = checks();
    let answer = world.request("account/read", json!({})).await.expect("account/read");
    (answer["account"].clone(), checks() - before)
}

fn owner() -> Value {
    json!({"type": "claude", "email": "owner@example.invalid", "planType": "max", "organization": "org-owner"})
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_stored_sign_in_is_read_without_a_start_of_claude() {
    let world = World::new();
    sign_in(&world, "refresh", DAY);
    assert_eq!(read(&world).await, (owner(), 0));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn claude_is_asked_when_no_usable_sign_in_is_stored() {
    let world = World::new();
    assert_eq!(read(&world).await, (Value::Null, 1), "no sign-in");
    sign_in(&world, "", DAY);
    assert_eq!(read(&world).await, (Value::Null, 1), "a cleared sign-in");
    sign_in(&world, "refresh", -1_000);
    assert_eq!(read(&world).await, (Value::Null, 1), "a sign-in that is over");
    sign_in(&world, "refresh", DAY);
    world.host.environment.lock().unwrap().push(("CLAUDE_CODE_OAUTH_TOKEN".into(), "token".into()));
    assert_eq!(read(&world).await, (Value::Null, 1), "a token of the environment comes first");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_unreadable_status_keeps_the_known_account() {
    let world = World::new();
    sign_in(&world, "refresh", DAY);
    assert_eq!(read(&world).await.0, owner());
    sign_out(&world);
    world.auth_status("Signed in.");
    assert_eq!(read(&world).await, (owner(), 1));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_chat_that_starts_first_goes_by_the_last_known_sign_in() {
    let mut world = World::new();
    *world.host.api_key.lock().unwrap() = Some("saved-key".into());
    let key_of_the_last_start = |world: &World| world.launches().last().expect("launch")["env"]["ANTHROPIC_API_KEY"].clone();
    assert_eq!(read(&world).await.0["type"], "claude-api-key");
    world.restart();
    world.start(json!({})).await;
    assert_eq!(key_of_the_last_start(&world), "saved-key", "signed out: the chat uses the saved key");

    sign_in(&world, "refresh", DAY);
    assert_eq!(read(&world).await.0, owner());
    world.restart();
    world.start(json!({})).await;
    assert_eq!(key_of_the_last_start(&world), Value::Null, "signed in: the key stays unused");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_empty_balance_of_an_account_is_told() {
    let mut world = World::new();
    sign_in(&world, "refresh", DAY);
    read(&world).await;
    let thread = world.start(json!({})).await;
    world.play(&thread, json!([{"end": {"is_error": true, "result": "Credit balance is too low"}}])).await;
    let told = world.notified("error").await["message"].to_string();
    assert!(told.contains("Claude account"), "{told}");
}
