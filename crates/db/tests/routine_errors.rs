//! Routine storage errors: bad input carries the fixed prefix (`INPUT_ERROR`, the one `crates/runtime` strips), and two
//! deletes of one routine at the same time leave exactly one winner and no partial rows.

use codebot_db::endpoints::MainDb;
use codebot_db::routines::INPUT_ERROR;
use serde_json::{Value, json};
use std::sync::{Arc, Barrier};

fn create_input() -> Value {
    json!({
        "kind": "agent", "ownerId": "a1", "routineId": "r1", "triggerId": "tr1", "now": "2026-10-01T08:00:00.000Z",
        "name": "Morning", "instruction": "Say hi", "active": true, "timezone": "UTC",
        "schedule": { "kind": "daily", "time": "09:00" }, "limitPolicy": "wait", "missedPolicy": "skip", "runIn": "thread",
        "payload": { "name": "Morning" }
    })
}

fn seed(dir: &std::path::Path) -> MainDb {
    let main = MainDb::new(Some(dir.to_path_buf()));
    main.call("db:init", &json!({})).unwrap();
    main.with_db(|db| {
        db.connection()
            .execute(
                "INSERT INTO projection_agents (agent_id, thread_id, model, updated_at, sort_order, last_event_sequence)
                 VALUES ('a1', NULL, 'm', NULL, 0, 0)",
                [],
            )
            .map(|_| ())
    })
    .unwrap()
    .ok();
    main
}

#[test]
fn bad_input_errors_carry_the_prefix() {
    let dir = tempfile::tempdir().unwrap();
    let main = seed(dir.path());
    let gone = main
        .call("db:routines.delete", &json!({ "kind": "agent", "ownerId": "a1", "routineId": "nope", "commandSuffix": "x", "now": "2026-10-01T08:00:00.000Z" }))
        .unwrap_err();
    assert_eq!(gone.message, format!("{INPUT_ERROR}This routine no longer exists."));
    let kind = main.call("db:routines.get", &json!({ "kind": "robot", "ownerId": "a1", "routineId": "r1" })).unwrap_err();
    assert!(kind.message.starts_with(INPUT_ERROR), "{}", kind.message);
    let mut bad = create_input();
    bad["schedule"] = json!({ "kind": "weekly" });
    let schedule = main.call("db:routines.create", &bad).unwrap_err();
    assert!(schedule.message.starts_with(INPUT_ERROR), "{}", schedule.message);
    // A method that does not exist is not a bad-input error.
    let unknown = main.call("db:routines.nothing", &json!({ "kind": "agent" })).unwrap_err();
    assert!(!unknown.message.contains(INPUT_ERROR), "{}", unknown.message);
}

#[test]
fn two_deletes_of_one_routine_have_one_winner() {
    for round in 0..5 {
        let dir = tempfile::tempdir().unwrap();
        let first = Arc::new(seed(dir.path()));
        first.call("db:routines.create", &create_input()).unwrap();
        first
            .with_db(|db| {
                db.connection().execute(
                    "INSERT INTO projection_webhook_receipts (receipt_id, owner_kind, routine_id, delivery_id, event_type, status, reason, run_id, received_at)
                     VALUES ('rc1', 'agent', 'r1', 'd1', 'push', 'started', NULL, NULL, '2026-10-01T08:00:00.000Z')",
                    [],
                )
            })
            .unwrap()
            .unwrap();
        first
            .with_db(|db| {
                db.connection().execute(
                    "INSERT INTO projection_routine_webhooks (routine_id, route_id, event_type, filters_json, secret_ciphertext, url, created_at, updated_at, last_event_sequence)
                     VALUES ('r1', 'route-1', NULL, '[]', 's', NULL, '2026-10-01T08:00:00.000Z', '2026-10-01T08:00:00.000Z', 0)",
                    [],
                )
            })
            .unwrap()
            .unwrap();
        // A second connection on the same file, as the TS process would hold.
        let second = Arc::new(MainDb::new(Some(dir.path().to_path_buf())));
        second.call("db:init", &json!({})).unwrap();
        let gate = Arc::new(Barrier::new(2));
        let delete = |main: Arc<MainDb>, gate: Arc<Barrier>, suffix: &'static str| {
            std::thread::spawn(move || {
                gate.wait();
                main.call(
                    "db:routines.delete",
                    &json!({ "kind": "agent", "ownerId": "a1", "routineId": "r1", "commandSuffix": suffix, "now": "2026-10-01T09:00:00.000Z" }),
                )
            })
        };
        let a = delete(first.clone(), gate.clone(), "a");
        let b = delete(second.clone(), gate, "b");
        let results = [a.join().unwrap(), b.join().unwrap()];
        let wins = results.iter().filter(|r| r.is_ok()).count();
        assert_eq!(wins, 1, "round {round}: {results:?}");
        let lost = results.iter().find_map(|r| r.as_ref().err()).unwrap();
        assert_eq!(lost.message, format!("{INPUT_ERROR}This routine no longer exists."), "round {round}");
        let count = |sql: &str| -> i64 { first.with_db(|db| db.connection().query_row(sql, [], |r| r.get(0)).unwrap()).unwrap() };
        assert_eq!(count("SELECT COUNT(*) FROM projection_agent_routines"), 0);
        assert_eq!(count("SELECT COUNT(*) FROM projection_routine_triggers"), 0);
        assert_eq!(count("SELECT COUNT(*) FROM projection_webhook_receipts WHERE routine_id = 'r1'"), 0);
        // The route is gone and revoked exactly once (one revocation row, written by the winner only).
        assert_eq!(count("SELECT COUNT(*) FROM projection_routine_webhooks"), 0);
        assert_eq!(count("SELECT COUNT(*) FROM projection_webhook_route_revocations WHERE route_id = 'route-1'"), 1, "round {round}");
        assert_eq!(count("SELECT COUNT(*) FROM orchestration_events WHERE event_type LIKE '%.deleted' AND aggregate_id = 'r1'"), 1, "round {round}");
    }
}

#[test]
fn a_damaged_routine_does_not_stop_the_others() {
    let dir = tempfile::tempdir().unwrap();
    let main = seed(dir.path());
    main.call("db:routines.create", &create_input()).unwrap();
    let mut other = create_input();
    (other["routineId"], other["triggerId"], other["name"]) = (json!("r2"), json!("tr2"), json!("Evening"));
    main.call("db:routines.create", &other).unwrap();
    let damage = "UPDATE projection_routine_triggers SET schedule_json = '{}', next_run_at = '2026-01-01T00:00:00.000Z' WHERE routine_id = 'r1'";
    main.with_db(|db| db.connection().execute(damage, []).unwrap()).unwrap();
    let ask = |op: &str, more: Value| {
        let mut input = json!({ "kind": "agent", "ownerId": "a1", "routineId": "r1", "now": "2026-10-02T10:00:00.000Z", "excluded": [] });
        input.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
        main.call(&format!("db:routines.{op}"), &input).unwrap()
    };
    for op in ["list", "listRecords"] {
        let names: Vec<Value> = ask(op, json!({})).as_array().unwrap().iter().map(|routine| routine["name"].clone()).collect();
        assert_eq!(names, [json!("Evening")]);
    }
    assert_eq!(ask("get", json!({})), Value::Null);
    let due = ask("due", json!({}));
    assert_eq!(due.as_array().unwrap().iter().map(|due| due["triggerId"].clone()).collect::<Vec<_>>(), [json!("tr2")], "{due}");
    assert_eq!(ask("nextDueAt", json!({})), due[0]["nextRunAt"]);
}
