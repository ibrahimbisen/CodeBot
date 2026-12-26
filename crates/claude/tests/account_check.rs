#![cfg(unix)]

mod support;

use serde_json::{Value, json};
use std::time::{SystemTime, UNIX_EPOCH};
use support::World;

fn credentials(world: &World) -> std::path::PathBuf {
    world.config_directory().join(".credentials.json")
}

fn sign_in(world: &World) {
    let now = SystemTime::now().duration_since(UNIX_EPOCH).expect("time").as_millis() as i64;
    let oauth = json!({"refreshToken": "refresh", "refreshTokenExpiresAt": now + 86_400_000, "subscriptionType": "max"});
    std::fs::write(credentials(world), json!({"claudeAiOauth": oauth}).to_string()).expect("credentials");
}

async fn account(world: &World) -> Result<Value, String> {
    let answer = world.request("account/read", json!({})).await;
    answer.map(|answer| answer["account"].clone()).map_err(|failure| format!("{failure:?}"))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_check_that_fails_is_not_a_sign_out() {
    let world = World::new();
    for answer in ["!killed", "!fail:", "!fail:{\"loggedIn\":", "!fail:Out of memory", "!hang"] {
        world.auth_status(answer);
        let checked = account(&world).await;
        assert!(checked.is_err(), "{answer}: {checked:?}");
    }
    std::fs::remove_file(world.folder().join("claude")).expect("launcher");
    let checked = account(&world).await;
    assert!(checked.is_err(), "Claude does not start: {checked:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_empty_or_broken_answer_of_a_finished_check_is_not_a_sign_out() {
    let world = World::new();
    for answer in ["", "{\"loggedIn\":", "{}"] {
        world.auth_status(answer);
        let checked = account(&world).await.expect("account/read");
        assert_eq!(checked["type"], "claude", "{answer:?}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_credentials_file_that_is_being_written_is_not_a_sign_out() {
    let world = World::new();
    sign_in(&world);
    assert_eq!(account(&world).await.expect("signed in")["type"], "claude");
    for half in ["", "{\"claudeAiOauth\":{\"refreshTo"] {
        std::fs::write(credentials(&world), half).expect("half a file");
        let checked = account(&world).await;
        assert!(checked.is_err(), "{half:?}: {checked:?}");
    }
    sign_in(&world);
    assert_eq!(account(&world).await.expect("signed in again")["type"], "claude");
    std::fs::remove_file(credentials(&world)).expect("sign-out");
    assert_eq!(account(&world).await.expect("signed out"), Value::Null);
}
