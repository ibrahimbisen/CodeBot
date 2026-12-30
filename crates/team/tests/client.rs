//! Replays `tests/fixtures/client.json` (`tests/ts/record-client.ts`, recorded from `@codebot/team-client`) against
//! `codebot_team::client`. Every difference is collected, then the test fails with the list.

use std::sync::{Arc, Mutex};

use codebot_team::client::host_key_handover::{
    HostKeyHandover, follow_host_key_handovers, host_key_changed_at, host_key_handover_statement,
    remote_host_fingerprint, verify_host_key_signature,
};
use codebot_team::client::ice_diagnostics::{
    IceCandidateStats, ice_candidate_route, ice_server_error_detail, is_other_adapter_error,
    known_ice_candidate_route,
};
use codebot_team::client::remote_recovery::{
    DeadlineCheck, RequestDeadline, is_safe_connection_error, remote_workspace_read_timeout,
};
use codebot_team::client::retry_operation_id::RetryOperationIds;
use codebot_team::client::sync_profile::{
    RemoteRequestRecord, RemoteSyncProfileSink, RequestEnd, SyncProfiler, Transport, route_template,
    start_remote_request,
};
use serde_json::{Value, json};

fn fixture() -> Value {
    serde_json::from_str(include_str!("fixtures/client.json")).expect("client.json")
}

fn text<'a>(value: &'a Value, key: &str) -> &'a str {
    value[key].as_str().unwrap_or_else(|| panic!("{key} is text in {value}"))
}

fn number(value: &Value, key: &str) -> f64 {
    value[key].as_f64().unwrap_or_else(|| panic!("{key} is a number in {value}"))
}

/// Numbers compared as JavaScript sees them: `50` and `50.0` are the same.
fn norm(value: &Value) -> Value {
    match value {
        Value::Number(number) => match number.as_f64() {
            Some(float) if float.fract() == 0.0 && float.abs() < 9e15 => json!(float as i64),
            _ => value.clone(),
        },
        Value::Array(items) => Value::Array(items.iter().map(norm).collect()),
        Value::Object(map) => Value::Object(map.iter().map(|(key, item)| (key.clone(), norm(item))).collect()),
        other => other.clone(),
    }
}

struct Report(Vec<String>);

impl Report {
    fn check(&mut self, area: &str, case: &Value, expected: &Value, actual: &Value) {
        if norm(expected) != norm(actual) {
            self.0.push(format!("{area}: {case}\n  TS:   {expected}\n  Rust: {actual}"));
        }
    }

    fn done(self, count: usize) {
        assert!(count > 0, "no cases");
        assert!(self.0.is_empty(), "{} of {count} cases differ:\n{}", self.0.len(), self.0.join("\n"));
    }
}

#[test]
fn retry_operation_ids_match_typescript() {
    let fixture = fixture();
    let mut report = Report(Vec::new());
    let mut count = 0;
    for scenario in fixture["retry"].as_array().expect("retry") {
        let mut made = 0;
        let mut ids = RetryOperationIds::new(|| {
            made += 1;
            format!("id-{made}")
        });
        let mut clock = 1_000_000.0;
        for step in scenario.as_array().expect("steps") {
            count += 1;
            let operation = ids.next(&step["request"], clock);
            if step["fail"] == json!(true) {
                ids.failed(&operation, clock);
            }
            clock += number(step, "advance");
            report.check("retry", step, &step["id"], &json!(operation.id));
        }
    }
    report.done(count);
}

#[test]
fn a_relay_that_one_network_adapter_cannot_use_is_no_fault() {
    assert!(is_other_adapter_error("Address not associated with the desired network interface."));
    assert!(!is_other_adapter_error("TURN allocate request timed out."));
}

#[test]
fn ice_diagnostics_match_typescript() {
    let fixture = fixture();
    let mut report = Report(Vec::new());
    let mut count = 0;
    for case in fixture["ice"].as_array().expect("ice") {
        count += 1;
        let detail = ice_server_error_detail(text(case, "url"), number(case, "code"), text(case, "text"));
        report.check("iceServerErrorDetail", case, &case["detail"], &json!(detail));
    }
    let stats = |value: &Value| -> Option<IceCandidateStats> {
        (!value.is_null()).then(|| serde_json::from_value(value.clone()).expect("candidate stats"))
    };
    for case in fixture["routes"].as_array().expect("routes") {
        count += 1;
        let route = ice_candidate_route(stats(&case["local"]).as_ref(), stats(&case["remote"]).as_ref());
        report.check("iceCandidateRoute", case, &case["route"], &json!(route));
    }
    for case in fixture["knownRoutes"].as_array().expect("known routes") {
        count += 1;
        let known = known_ice_candidate_route(case["route"].as_str());
        report.check("knownIceCandidateRoute", case, &case["known"], &json!(known));
    }
    report.done(count);
}

#[derive(Default)]
struct Collect {
    started: Mutex<usize>,
    records: Mutex<Vec<RemoteRequestRecord>>,
}

impl RemoteSyncProfileSink for Collect {
    fn started(&self) {
        *self.started.lock().expect("started") += 1;
    }

    fn push(&self, record: RemoteRequestRecord) {
        self.records.lock().expect("records").push(record);
    }
}

#[test]
fn sync_profile_matches_typescript() {
    let fixture = fixture();
    let mut report = Report(Vec::new());
    let mut count = 0;
    for case in fixture["templates"].as_array().expect("templates") {
        count += 1;
        report.check("routeTemplate", case, &case["template"], &json!(route_template(text(case, "path"))));
    }

    let profile = &fixture["profile"];
    let clock = Arc::new(Mutex::new(50.0_f64));
    let sink = Arc::new(Collect::default());
    let reader = clock.clone();
    let profiler = SyncProfiler::with_clock(sink.clone(), Arc::new(move || *reader.lock().expect("clock")));
    let mut open = std::collections::HashMap::new();
    for step in profile["steps"].as_array().expect("steps") {
        let name = step["name"].as_str().unwrap_or("");
        match text(step, "op") {
            "advance" => *clock.lock().expect("clock") += number(step, "by"),
            "start" => {
                let transport = serde_json::from_value::<Transport>(step["transport"].clone()).expect("transport");
                let frame = text(step, "frame");
                open.insert(name.to_string(), profiler.start(text(step, "method"), text(step, "path"), frame.len(), transport));
            }
            "responded" => {
                let bytes = match &step["response"] {
                    Value::String(response) => response.len(),
                    other => other.as_u64().expect("byte count") as usize,
                };
                open.get_mut(name).expect("open request").responded(bytes);
            }
            _ => {
                let end = match text(step, "exit") {
                    "success" => RequestEnd::Success,
                    "interrupt" => RequestEnd::Interrupted,
                    "referenced" => RequestEnd::Failure(Some("transport/timeout".into())),
                    _ => RequestEnd::Failure(None),
                };
                open.get_mut(name).expect("open request").end(end);
            }
        }
    }
    count += 1;
    let records = serde_json::to_value(&*sink.records.lock().expect("records")).expect("records");
    report.check("sync profile records", &json!("scenario"), &profile["records"], &records);
    report.check("sync profile started", &json!("scenario"), &profile["started"], &json!(*sink.started.lock().expect("started")));
    report.check("no sink", &json!("scenario"), &profile["noSink"], &json!(start_remote_request("GET", "/v1/agents", 0, Transport::Webrtc).is_none()));
    report.done(count);
}

#[test]
fn remote_recovery_matches_typescript() {
    let fixture = fixture();
    let mut report = Report(Vec::new());
    let mut count = 0;
    for case in fixture["safe"].as_array().expect("safe") {
        count += 1;
        report.check("isSafeConnectionError", case, &case["safe"], &json!(is_safe_connection_error(text(case, "message"))));
    }
    for case in fixture["readTimeouts"].as_array().expect("read timeouts") {
        count += 1;
        let timeout = remote_workspace_read_timeout(text(case, "method"), text(case, "path"));
        report.check("remoteWorkspaceReadTimeout", case, &case["timeout"], &json!(timeout));
    }
    for scenario in fixture["deadlines"].as_array().expect("deadlines") {
        count += 1;
        let answers: Vec<f64> = scenario["answers"].as_array().expect("answers").iter().filter_map(Value::as_f64).collect();
        let deadline = RequestDeadline::start(0.0, number(scenario, "timeout"));
        let mut events = vec![json!({ "timer": deadline.first_check_after() })];
        let mut at = deadline.first_check_after();
        for _ in 0..100 {
            let last_answer = answers.iter().copied().filter(|answer| *answer <= at).fold(0.0, f64::max);
            events.push(json!({ "fire": at, "lastAnswer": last_answer }));
            match deadline.check(at, last_answer) {
                DeadlineCheck::Expire => {
                    events.push(json!({ "expire": at }));
                    break;
                }
                DeadlineCheck::Rearm(after) => {
                    events.push(json!({ "timer": after }));
                    at += after;
                }
            }
        }
        report.check("startRemoteRequestDeadline", scenario, &scenario["events"], &Value::Array(events));
    }
    report.done(count);
}

fn handovers(value: &Value) -> Vec<HostKeyHandover> {
    serde_json::from_value(value.clone()).expect("handovers")
}

#[test]
fn host_key_handovers_match_typescript() {
    let fixture = fixture();
    let handover = &fixture["handover"];
    let mut report = Report(Vec::new());
    let mut count = 0;
    for case in handover["fingerprints"].as_array().expect("fingerprints") {
        count += 1;
        report.check("remoteHostFingerprint", case, &case["fingerprint"], &json!(remote_host_fingerprint(text(case, "pem"))));
    }
    for case in handover["statements"].as_array().expect("statements") {
        count += 1;
        let entry: HostKeyHandover = serde_json::from_value(case["handover"].clone()).expect("handover");
        report.check("hostKeyHandoverStatement", case, &case["statement"], &json!(host_key_handover_statement(&entry)));
    }
    for case in handover["verify"].as_array().expect("verify") {
        count += 1;
        let valid = verify_host_key_signature(text(case, "signature"), text(case, "message").as_bytes(), text(case, "key"));
        report.check("verifyHostKeySignature", case, &case["valid"], &json!(valid));
    }
    for case in handover["follow"].as_array().expect("follow") {
        count += 1;
        let followed = follow_host_key_handovers(
            text(case, "hostId"),
            text(case, "trustedFingerprint"),
            text(case, "advertisedPublicKey"),
            &handovers(&case["handovers"]),
            verify_host_key_signature,
        );
        report.check("followHostKeyHandovers", &case["hostId"], &case["followed"], &json!(followed));
    }
    for case in handover["changed"].as_array().expect("changed") {
        count += 1;
        let changed = host_key_changed_at(
            text(case, "hostId"),
            text(case, "publicKey"),
            &handovers(&case["handovers"]),
            verify_host_key_signature,
        );
        let changed = changed.map(|at| json!(at as i64));
        report.check("hostKeyChangedAt", &case["hostId"], &case["changedAt"], &json!(changed));
    }
    report.done(count);
}

#[test]
fn instance_transfer_helpers_match_typescript() {
    use codebot_team::client::instance_transfer::{decode_instance_transfer_export_state, full_copy_export_body};
    let fixture = fixture();
    let mut report = Report(Vec::new());
    let mut count = 0;
    for case in fixture["exportDecodes"].as_array().expect("export decodes") {
        count += 1;
        let actual = match decode_instance_transfer_export_state(&case["value"]) {
            Ok(state) => json!({ "ok": state }),
            Err(message) => json!({ "error": message }),
        };
        let expected = match case.get("ok") {
            Some(state) => json!({ "ok": state }),
            None => json!({ "error": case["error"] }),
        };
        report.check("decodeInstanceTransferExportState", &case["value"], &expected, &actual);
    }
    for case in fixture["exportBodies"].as_array().expect("export bodies") {
        count += 1;
        let body = full_copy_export_body(case["input"].as_object().expect("input"));
        report.check("fullCopyExportBody", &case["input"], &case["body"], &body);
    }
    report.done(count);
}
