//! The real network process, started as the user of the test (no root): it takes the setup file from its pipe, tries
//! to connect when it may, reports that it cannot, and ends with its pipe.
#![cfg(target_os = "macos")]

use std::io::{Read, Write};
use std::process::{Command, Stdio};

use serde_json::{Value, json};

fn send(pipe: &mut impl Write, header: &Value, body: &[u8]) {
    let header = header.to_string();
    pipe.write_all(&(header.len() as u32).to_be_bytes()).unwrap();
    pipe.write_all(&(body.len() as u32).to_be_bytes()).unwrap();
    pipe.write_all(header.as_bytes()).unwrap();
    pipe.write_all(body).unwrap();
    pipe.flush().unwrap();
}

fn receive(pipe: &mut impl Read) -> Value {
    let mut lengths = [0; 8];
    pipe.read_exact(&mut lengths).unwrap();
    let length = |at: usize| u32::from_be_bytes(lengths[at..at + 4].try_into().unwrap()) as usize;
    let mut header = vec![0; length(0) + length(4)];
    pipe.read_exact(&mut header).unwrap();
    serde_json::from_slice(&header[..length(0)]).unwrap()
}

#[test]
fn the_network_process_runs_without_rights_and_ends_with_its_pipe() {
    let folder = tempfile::tempdir().unwrap();
    let setup = json!({
        "version": 1, "accountUrl": "http://127.0.0.1:9", "hostId": "host-1", "machineToken": "m".repeat(40),
        "team": { "version": 2, "activeAccountId": "user-1", "hosts": [{
            "version": 1, "serverId": "host-1", "serverName": "Mac", "enabledOnLaunch": true,
            "publicKey": "public", "privateKey": "private",
            "members": [{ "id": "member-1", "username": "owner", "role": "owner", "disabled": false,
                "createdAt": "2026-01-01T00:00:00.000Z", "accountId": "user-1" }],
            "invites": [], "sessions": [] }] }
    });
    let mut child = Command::new(env!("CARGO_BIN_EXE_codebot-login-window"))
        .arg("net")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    let mut output = child.stdout.take().unwrap();
    let start = json!({ "Start": { "folder": folder.path(), "version": "0.0.0", "name": "mac", "user": "",
        "abilities": [false, true, true, true, true, false], "screen": true, "input": true } });
    send(&mut input, &start, setup.to_string().as_bytes());
    send(&mut input, &json!({ "Connect": { "on": true } }), b"");
    assert_eq!(receive(&mut output), json!({ "Link": { "link": "lost" } }));
    drop(input);
    assert!(child.wait().unwrap().success());
}
