use super::drawing::{Picture, PreviewPage};
use async_trait::async_trait;
use futures_util::future::BoxFuture;
use serde_json::Value;
use std::path::PathBuf;
use std::sync::{Arc, PoisonError, RwLock};

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WindowFacts {
    pub zoom: f64,
    pub content_width: f64,
    pub content_height: f64,
    pub visible: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rect {
    pub x: i64,
    pub y: i64,
    pub width: i64,
    pub height: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WindowEvent {
    Navigated,
    RendererGone,
    Closing,
    Closed,
    Hidden,
    Shown,
    Resized,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PageKind {
    App,
    Doc,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SchemeAnswer {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Navigation {
    Allow,
    Deny,
}

pub type WindowListener = Arc<dyn Fn(WindowEvent) + Send + Sync>;

#[async_trait]
pub trait NativeView: Send + Sync {
    fn navigate(&self, url: &str);
    async fn run(&self, code: &str) -> Result<Value, String>;
    fn frame_url(&self) -> String;
    fn set_bounds(&self, bounds: Option<Rect>);
    fn is_visible(&self) -> bool;
    fn is_focused(&self) -> bool;
    fn close(&self);
}

pub trait ViewEvents: Send + Sync {
    fn respond(&self, method: &str, url: &str) -> BoxFuture<'static, Option<SchemeAnswer>>;
    fn allows_request(&self, url: &str, main_frame: bool) -> BoxFuture<'static, bool>;
    fn seed(&self, frame_url: &str) -> Value;
    fn link(&self, frame_url: &str, address: &Value);
    fn message(&self, frame_url: &str, value: &Value);
    fn input(&self, kind: &str);
    fn will_navigate(&self, url: &str, main_frame: bool, same_document: bool) -> Navigation;
    fn new_window(&self, url: &str);
    fn gone(&self, clean_exit: bool);
    fn download(&self, url: &str, file_name: &str, total_bytes: u64) -> Option<PathBuf>;
    fn download_done(&self);
}

#[async_trait]
pub trait NativeViews: Send + Sync {
    fn main_window(&self) -> Option<WindowFacts>;
    fn create_view(&self, origin: &str, kind: PageKind, events: Arc<dyn ViewEvents>) -> Option<Arc<dyn NativeView>>;
    fn focus_main(&self);
    fn watch_main_window(&self, listener: WindowListener);
    /// Draws a preview (Electron's `LivePagePreviewRenderer`): a hidden 1024x640 white view in its own ephemeral
    /// session, no proxy, permissions and downloads refused, audio muted. It loads [`PreviewPage::url`], answering
    /// the `codebot-live` scheme with [`PreviewPage::respond`] and filtering requests with
    /// [`PreviewPage::allows_request`] and navigations with [`PreviewPage::allows_navigation`]; then it runs
    /// [`SETTLE_SCRIPT`](super::previews::SETTLE_SCRIPT) and captures the page. `Ok(None)`: an empty capture. `Err`:
    /// the view did not open, stopped, used more than
    /// [`MEMORY_LIMIT_KB`](super::previews::MEMORY_LIMIT_KB) or was not drawn. The caller stops it after 8 s with
    /// [`cancel_preview`](Self::cancel_preview).
    async fn draw_preview(&self, page: Arc<PreviewPage>) -> Result<Option<Picture>, String>;
    /// Electron's `NativeImage.toJPEG(quality)`.
    fn encode_jpeg(&self, picture: &Picture, quality: u8) -> Option<Vec<u8>>;
    fn cancel_preview(&self);
    fn downloads_folder(&self) -> Option<PathBuf>;
    fn for_window(&self, _label: &str) -> Option<Arc<dyn NativeViews>> {
        None
    }
    fn close_window(&self, _label: &str) {}
}

pub struct NoViews;

#[async_trait]
impl NativeViews for NoViews {
    fn main_window(&self) -> Option<WindowFacts> {
        None
    }

    fn create_view(&self, _origin: &str, _kind: PageKind, _events: Arc<dyn ViewEvents>) -> Option<Arc<dyn NativeView>> {
        None
    }

    fn focus_main(&self) {}

    fn watch_main_window(&self, _listener: WindowListener) {}

    async fn draw_preview(&self, _page: Arc<PreviewPage>) -> Result<Option<Picture>, String> {
        Err("The preview window did not open.".into())
    }

    fn encode_jpeg(&self, _picture: &Picture, _quality: u8) -> Option<Vec<u8>> {
        None
    }

    fn cancel_preview(&self) {}

    fn downloads_folder(&self) -> Option<PathBuf> {
        None
    }
}

#[derive(Clone)]
pub struct ViewSlot(Arc<RwLock<Arc<dyn NativeViews>>>, Arc<RwLock<Vec<WindowListener>>>);

impl Default for ViewSlot {
    fn default() -> Self {
        Self(Arc::new(RwLock::new(Arc::new(NoViews))), Arc::default())
    }
}

impl ViewSlot {
    pub fn get(&self) -> Arc<dyn NativeViews> {
        Arc::clone(&self.0.read().unwrap_or_else(PoisonError::into_inner))
    }

    pub fn install(&self, views: Arc<dyn NativeViews>) {
        let listeners = self.1.read().unwrap_or_else(PoisonError::into_inner).clone();
        for listener in listeners {
            views.watch_main_window(listener);
        }
        *self.0.write().unwrap_or_else(PoisonError::into_inner) = views;
    }

    pub fn watch(&self, listener: WindowListener) {
        self.1.write().unwrap_or_else(PoisonError::into_inner).push(Arc::clone(&listener));
        self.get().watch_main_window(listener);
    }
}

static INSTALLED: std::sync::LazyLock<ViewSlot> = std::sync::LazyLock::new(ViewSlot::default);

pub fn views() -> ViewSlot {
    INSTALLED.clone()
}

pub fn install(views: Arc<dyn NativeViews>) {
    INSTALLED.install(views);
}
