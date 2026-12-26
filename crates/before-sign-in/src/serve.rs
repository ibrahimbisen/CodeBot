//! The connection of this host: the account ticket, Signal and WebRTC, the limited Team API and the remote screen.
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use codebot_host::api_server::LoopbackTeamApi;
use codebot_host::ports::{NoBrowser, RemoteScreen, TeamApi};
use codebot_host::remote_screen::{RemoteScreenGateway, ScreenPort};
use codebot_lock_screen::before_sign_in::Record;
use codebot_team::store::{MemoryIo, SharedTeamStore, TeamStore, system_clock};
use codebot_team_webrtc::bridge::Bridge;
use codebot_team_webrtc::host_gateway::{HostGateway, StartInput};
use codebot_team_webrtc::host_peer::HostPeerConfig;
use codebot_team_webrtc::messages::IcePolicy;
use codebot_team_webrtc_native::NativePageHost;

use crate::account::{Hooks, central_auth, ticket};

const RETRY: [u64; 4] = [2, 5, 15, 60];

/// The local Team API of this host, limited to the remote screen. Public for the tests.
pub fn api(record: &Record, screen: Arc<dyn ScreenPort>) -> Result<(SharedTeamStore, Arc<LoopbackTeamApi>, Arc<RemoteScreenGateway>), String> {
    // The team file stays in memory: this program writes nothing.
    let mut store = TeamStore::new(MemoryIo::with_text(&record.team.to_string()), system_clock);
    store.initialize().map_err(|error| error.to_string())?;
    if store.identity().is_none_or(|identity| identity.server_id != record.server_id) {
        return Err("The record has no server.".to_string());
    }
    let store = SharedTeamStore::new(store);
    let gateway = RemoteScreenGateway::new(codebot_host::ports::app_platform(), None);
    gateway.set_port(screen);
    let api = Arc::new(LoopbackTeamApi::new(
        store.clone(),
        Arc::clone(&gateway) as Arc<dyn RemoteScreen>,
        Arc::new(NoBrowser),
        Some(env!("CODEBOT_APP_VERSION").to_string()),
        None,
    ));
    api.limit(crate::allowed);
    let screen = Arc::clone(&gateway);
    api.install_routes(|routes| routes.set_remote_screen(screen));
    Ok((store, api, gateway))
}

/// Connects and serves until `stop` ends. `no_files`: a folder this account cannot write, so no upload is kept.
pub async fn serve(record: Record, screen: Arc<dyn ScreenPort>, no_files: PathBuf, stop: impl Future<Output = ()>) -> Result<(), String> {
    let (store, api, _screen) = api(&record, screen)?;
    let port = api.start().await.map_err(|error| error.message)?.ok_or("The local server has no port.")?;
    let auth = central_auth(&record);
    let hooks = Hooks { auth: auth.clone(), server_id: record.server_id.clone(), owner_user_id: record.owner_user_id.clone() };
    let gateway = HostGateway::new(HostPeerConfig {
        bridge: Bridge::new(Arc::new(NativePageHost), IcePolicy::All),
        store,
        app_version: env!("CODEBOT_APP_VERSION").to_string(),
        transfer_directory: no_files,
        hooks: Arc::new(hooks),
    });
    let connect = async {
        // After a restart the network can come late.
        for attempt in 0.. {
            let tried = async {
                let bootstrap = ticket(&auth, &record.server_id, None).await?;
                gateway.start(StartInput { host_id: record.server_id.clone(), signal_url: bootstrap.signal_url, ticket: bootstrap.ticket, local_api_port: port }).await
            };
            match tried.await {
                Ok(()) => break,
                Err(error) => tracing::warn!("The computer is not reachable yet: {}", error.message),
            }
            tokio::time::sleep(Duration::from_secs(RETRY[attempt.min(RETRY.len() - 1)])).await;
        }
        std::future::pending::<()>().await;
    };
    tokio::select! {
        () = stop => {}
        () = connect => {}
    }
    let _ = gateway.stop().await;
    let _ = api.stop().await;
    Ok(())
}
