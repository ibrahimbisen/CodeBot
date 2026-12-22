//! `livePages` (`IPC_ENDPOINTS.livePages`), owner AUTH-B. Electron: `src/main/ipc/live-pages-handlers.ts`.
//!
//! The service, the previews and the page host are `codebot_cloud_sync::live`; the web views are the shell's
//! (`codebot_cloud_sync::live::view::install`). Without them a page opens as Electron without a main window (phase
//! `failed`) and an app preview is `unavailable`/`failed`. The shell refuses calls from other windows
//! (`contract::require_main_window`, Electron's `requireMainRenderer`).
//!
//! How to add a channel: `crates/tauri-shell/tools/tauri-ipc.md`, "How to add a channel".
use super::cloud_sync::{app, failure};
use super::{Context, Group};
use codebot_bridge::server::Registry;
use codebot_cloud_sync::app::App;
use codebot_cloud_sync::inputs;
use codebot_cloud_sync::live::service::{LivePagesService, PageState};
use codebot_cloud_sync::live::surfaces::{MAIN_WINDOW, Surface};
use serde_json::{Value, json};
use std::sync::Arc;

/// The live page types for the shell's web views (`crates/tauri-shell/src/live_pages/`), which has no direct
/// dependency on `codebot-cloud-sync`.
pub use codebot_cloud_sync::live as api;

pub const GROUP: Group = Group {
    name: "livePages",
    requests: &[
        "live-pages:list",
        "live-pages:preview",
        "live-pages:open",
        "live-pages:close",
        "live-pages:reload",
        "live-pages:place",
        "live-pages:folders",
        "live-pages:save-folders",
    ],
    remote: &[],
    events: &["live-pages:changed"],
    register,
};

pub const RELEASE: &str = "live-pages:window.release";
pub const STOP: &str = "live-pages:stop";
const CHANGED: &str = "live-pages:changed";

fn surface_of(params: &Value) -> Option<Surface> {
    let window = params.get("window").and_then(Value::as_str).unwrap_or(MAIN_WINDOW);
    Surface::of(window, params.get("surface").and_then(Value::as_str) == Some("panel"))
}

fn surface_event(state: &PageState, surface: &Surface) -> Value {
    let mut value = state.json();
    if let Some(map) = value.as_object_mut() {
        map.insert("surface".to_owned(), surface.name().into());
        map.insert("subscriber".to_owned(), surface.window().into());
    }
    value
}

fn existing(app: &App, params: &Value) -> Option<Arc<LivePagesService>> {
    match surface_of(params) {
        Some(surface) => app.surfaces.existing(&surface),
        None => Some(Arc::clone(&app.live_pages)),
    }
}

fn opening(app: &App, params: &Value, context: &Context) -> Option<Arc<LivePagesService>> {
    let Some(surface) = surface_of(params) else { return Some(Arc::clone(&app.live_pages)) };
    let events = context.clone();
    let target = surface.clone();
    app.surfaces.service(&surface, move |service| {
        service.on_changed(Arc::new(move |state: &PageState| events.emit(CHANGED, surface_event(state, &target))));
    })
}

fn register(registry: &mut Registry, context: &Context) {
    let app = app(context);
    let list = Arc::clone(&app);
    registry.register("live-pages:list", move |_call| {
        let app = Arc::clone(&list);
        async move {
            app.ready().await;
            let found = app.live_pages.list().await.map_err(|error| failure(error.message))?;
            app.previews.listed(&found);
            Ok(found.json())
        }
    });
    let preview = Arc::clone(&app);
    registry.register("live-pages:preview", move |call| {
        let app = Arc::clone(&preview);
        async move {
            let input = inputs::live_page_preview_input(&call.params).map_err(failure)?;
            app.ready().await;
            Ok(app.previews.preview(&input).await.json())
        }
    });
    let open = Arc::clone(&app);
    let events = context.clone();
    registry.register("live-pages:open", move |call| {
        let app = Arc::clone(&open);
        let events = events.clone();
        async move {
            let path = inputs::live_page_open_input(&call.params).map_err(failure)?;
            app.ready().await;
            let pages = opening(&app, &call.params, &events).ok_or_else(|| failure("The live page cannot be opened."))?;
            Ok(pages.open(&path).await.json())
        }
    });
    let stop = Arc::clone(&app);
    registry.register(STOP, move |_call| {
        let app = Arc::clone(&stop);
        async move {
            app.stop_live_pages().await;
            Ok(Value::Null)
        }
    });
    let release = Arc::clone(&app);
    registry.register(RELEASE, move |call| {
        let app = Arc::clone(&release);
        async move {
            let window = call.params.get("window").and_then(Value::as_str).unwrap_or_default();
            app.release_window(window, call.params.get("closed") == Some(&Value::Bool(true))).await;
            Ok(Value::Null)
        }
    });
    let close = Arc::clone(&app);
    registry.register("live-pages:close", move |call| {
        let app = Arc::clone(&close);
        async move {
            app.ready().await;
            if let Some(pages) = existing(&app, &call.params) {
                pages.close().await;
            }
            Ok(Value::Null)
        }
    });
    let reload = Arc::clone(&app);
    registry.register("live-pages:reload", move |call| {
        let app = Arc::clone(&reload);
        async move {
            app.ready().await;
            if let Some(pages) = existing(&app, &call.params) {
                pages.reload().await;
            }
            Ok(Value::Null)
        }
    });
    let folders = Arc::clone(&app);
    registry.register("live-pages:folders", move |_call| {
        let app = Arc::clone(&folders);
        async move {
            app.ready().await;
            let file = app.dav.read_folders().await.map_err(|error| failure(error.message))?;
            Ok(match file {
                Some(file) => json!({ "text": String::from_utf8_lossy(&file.bytes), "etag": file.etag }),
                None => json!({ "text": null, "etag": null }),
            })
        }
    });
    let save_folders = Arc::clone(&app);
    registry.register("live-pages:save-folders", move |call| {
        let app = Arc::clone(&save_folders);
        async move {
            let (text, etag) = inputs::live_page_folders_save(&call.params).map_err(failure)?;
            app.ready().await;
            let written = app.dav.write_folders(&text, etag.as_deref()).await.map_err(|error| failure(error.message))?;
            Ok(json!({ "text": text, "etag": written }))
        }
    });
    registry.register("live-pages:place", move |call| {
        let app = Arc::clone(&app);
        async move {
            let bounds = inputs::live_page_placement(&call.params).map_err(failure)?;
            if let Some(pages) = existing(&app, &call.params) {
                pages.place(bounds);
            }
            Ok(Value::Null)
        }
    });
}
