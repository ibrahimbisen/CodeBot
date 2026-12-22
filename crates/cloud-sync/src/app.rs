use crate::dav::Dav;
use crate::effects::EffectSlot;
use crate::http::{Fetch, NetFetch};
use crate::live::host::{LivePageHost, PageHost};
use crate::live::preview_cache::PreviewCache;
use crate::live::previews::Previews;
use crate::live::service::{LivePagesOptions, LivePagesService};
use crate::live::surfaces::{MAIN_WINDOW, SurfaceParts, Surfaces};
use crate::live::types::LiveDav;
use crate::live::view::{self, ViewSlot};
use crate::live_keys::LocalKeys;
use crate::service::CloudSync;
use crate::shares::Shares;
use crate::store::{SharedCipher, Store};
use std::path::PathBuf;
use std::sync::Arc;

pub const CLOUD_SYNC_FILE: &str = "codebot-cloud-sync-v1.json";
pub const LIVE_PAGE_KEYS_FILE: &str = "codebot-live-page-keys-v1.json";
pub const LIVE_PAGE_PREVIEWS_DIRECTORY: &str = "live-page-previews";

pub struct AppConfig {
    pub user_data: PathBuf,
    pub cipher: SharedCipher,
    pub fetch: Option<Arc<dyn Fetch>>,
    pub effects: EffectSlot,
    /// The folder of `live-editor.html`, `.js` and `.css` (Electron's `editorPath`).
    pub editor: PathBuf,
    /// The native web views; `None`: the app-wide slot that the shell fills ([`view::install`]).
    pub views: Option<ViewSlot>,
    /// A page host other than the native one (tests).
    pub host: Option<Arc<dyn PageHost>>,
    /// A store of the live pages other than the WebDAV one (tests).
    pub dav: Option<Arc<dyn LiveDav>>,
}

impl AppConfig {
    pub fn new(user_data: PathBuf, cipher: SharedCipher) -> Self {
        let editor = user_data.join("live-editor");
        Self { user_data, cipher, fetch: None, effects: EffectSlot::default(), editor, views: None, host: None, dav: None }
    }
}

/// Electron's `application-services.ts` Cloud Sync part: the account, the live pages with their keys, previews and
/// shares.
pub struct App {
    pub user_data: PathBuf,
    pub cipher: SharedCipher,
    pub effects: EffectSlot,
    pub cloud_sync: Arc<CloudSync>,
    pub shares: Arc<Shares>,
    pub keys: Arc<LocalKeys>,
    pub dav: Arc<dyn LiveDav>,
    pub live_pages: Arc<LivePagesService>,
    pub previews: Arc<Previews>,
    pub surfaces: Arc<Surfaces>,
    ready: tokio::sync::OnceCell<()>,
}

impl App {
    pub fn new(config: AppConfig) -> Arc<Self> {
        let cipher = config.cipher;
        let fetch = config.fetch.unwrap_or_else(|| Arc::new(NetFetch));
        let store = Store::new(config.user_data.join(CLOUD_SYNC_FILE), Arc::clone(&cipher));
        let cloud_sync = CloudSync::new(store, fetch, config.effects.clone());
        let shares = Arc::new(Shares::new(Arc::clone(&cloud_sync)));
        let keys = LocalKeys::new(config.user_data.join(LIVE_PAGE_KEYS_FILE));
        let dav: Arc<dyn LiveDav> = config.dav.unwrap_or_else(|| Arc::new(Dav::new(Arc::clone(&cloud_sync))));
        let views = config.views.unwrap_or_else(view::views);
        let editor = config.editor;
        let page_editor = editor.clone();
        let host: Arc<dyn PageHost> = config.host.unwrap_or_else(|| {
            LivePageHost::new(views.clone(), page_editor, Arc::clone(&keys), config.effects.clone())
        });
        let surfaces = Surfaces::new(SurfaceParts {
            dav: Arc::clone(&dav),
            views: views.clone(),
            editor,
            keys: Arc::clone(&keys),
            effects: config.effects.clone(),
            cloud_sync: Arc::clone(&cloud_sync),
        });
        let live_pages = LivePagesService::new(LivePagesOptions {
            dav: Arc::clone(&dav),
            host,
            keys: Arc::clone(&keys),
            cloud_sync: Arc::clone(&cloud_sync),
            poll: None,
        });
        let cache = PreviewCache::new(config.user_data.join(LIVE_PAGE_PREVIEWS_DIRECTORY), Arc::clone(&cipher));
        let previews = Previews::new(Arc::clone(&dav), views, cache, Arc::clone(&cloud_sync));
        Arc::new(Self {
            user_data: config.user_data,
            cipher,
            effects: config.effects,
            cloud_sync,
            shares,
            keys,
            dav,
            live_pages,
            previews,
            surfaces,
            ready: tokio::sync::OnceCell::new(),
        })
    }

    /// Electron's start: `cloudSync.load()`, then `livePageKeys.load()`, then the previews' signed-out check.
    pub async fn ready(&self) {
        self.ready
            .get_or_init(|| async {
                self.cloud_sync.load().await;
                self.keys.load().await;
                self.previews.loaded();
            })
            .await;
    }

    /// The live pages and their previews (`TEARDOWN_ORDER.livePages`).
    pub async fn stop_live_pages(&self) {
        self.surfaces.dispose().await;
        self.live_pages.dispose().await;
        self.previews.dispose();
    }

    pub async fn release_window(&self, window: &str, closed: bool) {
        if !closed && window == MAIN_WINDOW {
            self.live_pages.close().await;
        }
        self.surfaces.release(window, closed).await;
    }

    /// Cloud Sync (`TEARDOWN_ORDER.cloudSync`).
    pub fn stop(&self) {
        self.cloud_sync.dispose();
    }
}
