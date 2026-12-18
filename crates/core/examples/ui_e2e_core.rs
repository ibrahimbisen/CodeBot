//! A core for the UI end-to-end tests (`scripts/project-sharing-ui-e2e.ts`): the real channel groups of the app on a
//! data folder, the bridge protocol (one JSON object per line) on stdin and stdout, the app events as event lines.
//! It is the in-process core of the Tauri shell without the shell. It adds three test methods that prepare a server:
//! `e2e:host-up` (a team on this data folder with an owner, and its Team API on a local port), `e2e:host-member` (a
//! member with a session) and `e2e:seed-server` (a joined server in the list of this data folder).
//!
//! Run: `cargo run --example ui_e2e_core -- <data folder>`. Close stdin to stop it.
use std::path::PathBuf;
use std::sync::Arc;

use base64::Engine;
use codebot_bridge::protocol::RpcError;
use codebot_bridge::server::{Call, ServerConfig, serve};
use codebot_core::channels::{Context, host::app_host};
use codebot_host::ports::TeamApi;
use codebot_core::{Services, ServicesConfig};
use codebot_servers::REMOTE_SERVERS_FILE;
use codebot_servers::ports::AppTokenCipher;
use codebot_servers::store::TokenCipher;
use codebot_team::auth::TeamRole;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

fn text<'a>(params: &'a Value, key: &str) -> Result<&'a str, RpcError> {
    params.get(key).and_then(Value::as_str).ok_or_else(|| RpcError::invalid_params(format!("{key} is missing")))
}

fn failed(error: impl std::fmt::Display) -> RpcError {
    RpcError::internal(error.to_string())
}

async fn host_up(context: Context, params: Value) -> Result<Value, RpcError> {
    let host = app_host(&context);
    let store = host.team_api().store();
    let (owner, password) = (text(&params, "ownerName")?, text(&params, "password")?);
    let identity = {
        let mut team = store.lock();
        if !team.configured() {
            team.configure(text(&params, "serverName")?, owner, password).map_err(failed)?;
        }
        team.identity().ok_or_else(|| failed("the team has no identity"))?
    };
    let port = host.team_api().start().await.map_err(failed)?.ok_or_else(|| failed("the Team API has no port"))?;
    let session = store.lock().login(owner, password).map_err(failed)?;
    Ok(json!({
        "apiUrl": format!("http://localhost:{port}"),
        "serverId": identity.server_id,
        "serverName": identity.server_name,
        "fingerprint": identity.fingerprint,
        "publicKey": identity.public_key,
        "owner": { "id": session.member.id, "token": session.session_token },
    }))
}

async fn host_member(context: Context, params: Value) -> Result<Value, RpcError> {
    let host = app_host(&context);
    let store = host.team_api().store();
    let mut team = store.lock();
    let invite = team.create_invite(TeamRole::Member, None, false).map_err(failed)?;
    let joined = team.accept_invite(&invite.token, text(&params, "username")?, text(&params, "password")?).map_err(failed)?;
    Ok(json!({ "id": joined.member.id, "token": joined.session_token }))
}

async fn host_members(context: Context) -> Result<Value, RpcError> {
    let store = app_host(&context).team_api().store();
    let members = store.lock().list_members().map_err(failed)?;
    serde_json::to_value(members).map_err(failed)
}

fn seed_server(context: &Context, user_data: &std::path::Path, params: &Value) -> Result<Value, RpcError> {
    let cipher = AppTokenCipher::new(context.cipher("The test key store is not available."));
    let sealed = base64::engine::general_purpose::STANDARD
        .encode(cipher.encrypt(text(params, "token")?).map_err(|error| failed(error.message()))?);
    let server = json!({
        "id": text(params, "serverId")?,
        "name": text(params, "serverName")?,
        "apiUrl": text(params, "apiUrl")?,
        "fingerprint": text(params, "fingerprint")?,
        "publicKey": text(params, "publicKey")?,
        "username": text(params, "username")?,
        "encryptedToken": sealed,
        "remoteDesktopAvailable": false,
        "logoVersion": null,
        "role": text(params, "role")?,
    });
    let file = json!({ "version": 3, "activeServerId": text(params, "serverId")?, "servers": [server] });
    std::fs::write(user_data.join(REMOTE_SERVERS_FILE), format!("{file}\n")).map_err(failed)?;
    Ok(Value::Null)
}

#[tokio::main(flavor = "multi_thread", worker_threads = 2)]
async fn main() {
    let user_data = PathBuf::from(std::env::args().nth(1).expect("the data folder"));
    std::fs::create_dir_all(&user_data).expect("the data folder");
    codebot_core::channels::use_test_keys(None);
    let (lines_tx, mut lines_rx) = mpsc::unbounded_channel::<String>();
    let events = lines_tx.clone();
    let config = ServicesConfig::with_shared_folders(Vec::new())
        .with_user_data(user_data.clone())
        .with_app_version("0.80.326")
        .with_app_events(Arc::new(move |channel, payload| {
            let _ = events.send(json!({ "event": channel, "payload": payload }).to_string());
        }));
    let mut services = Services::register_with(config);
    let context = services.context.clone().expect("the data folder makes a context");
    let up = context.clone();
    services.registry.register("e2e:host-up", move |call: Call| host_up(up.clone(), call.params));
    let member = context.clone();
    services.registry.register("e2e:host-member", move |call: Call| host_member(member.clone(), call.params));
    let listing = context.clone();
    services.registry.register("e2e:host-members", move |_call: Call| host_members(listing.clone()));
    let (seed, folder) = (context.clone(), user_data.clone());
    services.registry.register("e2e:seed-server", move |call: Call| {
        let result = seed_server(&seed, &folder, &call.params);
        async move { result }
    });
    let (client, server_side) = tokio::io::duplex(1 << 20);
    let (server_read, server_write) = tokio::io::split(server_side);
    let stop = CancellationToken::new();
    let token = stop.clone();
    let background = services.background.clone();
    let serving = tokio::spawn(async move {
        serve(BufReader::new(server_read), server_write, services.registry, ServerConfig::default(), token).await
    });
    let (client_read, mut client_write) = tokio::io::split(client);
    let answers = lines_tx.clone();
    tokio::spawn(async move {
        let mut lines = BufReader::new(client_read).lines();
        while let Ok(Some(line)) = lines.next_line().await {
            let _ = answers.send(line);
        }
    });
    tokio::spawn(async move {
        let mut stdout = tokio::io::stdout();
        while let Some(line) = lines_rx.recv().await {
            if stdout.write_all(line.as_bytes()).await.is_err() || stdout.write_all(b"\n").await.is_err() {
                break;
            }
            let _ = stdout.flush().await;
        }
    });
    let mut stdin = BufReader::new(tokio::io::stdin()).lines();
    while let Ok(Some(line)) = stdin.next_line().await {
        if client_write.write_all(line.as_bytes()).await.is_err() || client_write.write_all(b"\n").await.is_err() {
            break;
        }
        let _ = client_write.flush().await;
    }
    stop.cancel();
    let _ = tokio::time::timeout(std::time::Duration::from_secs(4), background.shutdown()).await;
    let _ = serving.await;
    std::process::exit(0);
}
