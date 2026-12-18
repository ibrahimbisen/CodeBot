//! `livePageShares` (`IPC_ENDPOINTS.livePageShares`), owner AUTH-B. Electron: `src/main/ipc/live-page-shares-handlers.ts`.
//!
//! How to add a channel: `crates/tauri-shell/tools/tauri-ipc.md`, "How to add a channel".
use super::cloud_sync::{app, failure};
use super::{Context, Group};
use codebot_bridge::protocol::RpcError;
use codebot_bridge::server::Registry;
use codebot_cloud_sync::inputs;
use codebot_cloud_sync::shares::{self, Reason};
use std::sync::Arc;

pub const GROUP: Group = Group {
    name: "livePageShares",
    requests: &[
        "live-page-shares:list",
        "live-page-shares:people",
        "live-page-shares:add",
        "live-page-shares:change",
        "live-page-shares:remove",
    ],
    remote: &[],
    events: &[],
    register,
};


fn refused(reason: Reason) -> RpcError {
    failure(reason.text())
}

fn register(registry: &mut Registry, context: &Context) {
    let app = app(context);
    let list = Arc::clone(&app);
    registry.register("live-page-shares:list", move |call| {
        let app = Arc::clone(&list);
        async move {
            let path = inputs::shares_input(&call.params).map_err(failure)?;
            app.ready().await;
            app.shares.list(&path).await.map(|found| shares::shares_json(&found)).map_err(refused)
        }
    });
    let people = Arc::clone(&app);
    registry.register("live-page-shares:people", move |call| {
        let app = Arc::clone(&people);
        async move {
            let (path, query) = inputs::people_input(&call.params).map_err(failure)?;
            app.ready().await;
            app.shares.people(&path, &query).await.map(|found| shares::people_json(&found)).map_err(refused)
        }
    });
    let add = Arc::clone(&app);
    registry.register("live-page-shares:add", move |call| {
        let app = Arc::clone(&add);
        async move {
            let input = inputs::share_add_input(&call.params).map_err(failure)?;
            app.ready().await;
            let added = app.shares.add(&input.path, input.target, &input.id, input.can_edit).await;
            added.map(|found| shares::shares_json(&found)).map_err(refused)
        }
    });
    let change = Arc::clone(&app);
    registry.register("live-page-shares:change", move |call| {
        let app = Arc::clone(&change);
        async move {
            let (path, share_id, can_edit) = inputs::share_change_input(&call.params).map_err(failure)?;
            app.ready().await;
            app.shares.change(&path, &share_id, can_edit).await.map(|found| shares::shares_json(&found)).map_err(refused)
        }
    });
    registry.register("live-page-shares:remove", move |call| {
        let app = Arc::clone(&app);
        async move {
            let (path, share_id) = inputs::share_remove_input(&call.params).map_err(failure)?;
            app.ready().await;
            app.shares.remove(&path, &share_id).await.map(|found| shares::shares_json(&found)).map_err(refused)
        }
    });
}
