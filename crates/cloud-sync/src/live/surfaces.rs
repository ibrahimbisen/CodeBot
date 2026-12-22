use super::host::LivePageHost;
use super::service::{LivePagesOptions, LivePagesService};
use super::types::LiveDav;
use super::view::ViewSlot;
use crate::effects::EffectSlot;
use crate::live_keys::LocalKeys;
use crate::service::CloudSync;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};

pub const MAIN_WINDOW: &str = "main";
pub const PAGE_WINDOW_PREFIX: &str = "page-window-";

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Surface {
    Panel(String),
    Window(String),
}

impl Surface {
    pub fn of(window: &str, panel: bool) -> Option<Self> {
        if window.starts_with(PAGE_WINDOW_PREFIX) {
            Some(Self::Window(window.to_owned()))
        } else {
            panel.then(|| Self::Panel(window.to_owned()))
        }
    }

    pub fn window(&self) -> &str {
        match self {
            Self::Panel(window) | Self::Window(window) => window,
        }
    }

    pub fn name(&self) -> &'static str {
        match self {
            Self::Panel(_) => "panel",
            Self::Window(_) => "window",
        }
    }
}

pub struct SurfaceParts {
    pub dav: Arc<dyn LiveDav>,
    pub views: ViewSlot,
    pub editor: PathBuf,
    pub keys: Arc<LocalKeys>,
    pub effects: EffectSlot,
    pub cloud_sync: Arc<CloudSync>,
}

#[derive(Default)]
struct Open {
    services: HashMap<Surface, Arc<LivePagesService>>,
    disposed: bool,
}

pub struct Surfaces {
    parts: SurfaceParts,
    open: Mutex<Open>,
}

impl Surfaces {
    pub fn new(parts: SurfaceParts) -> Arc<Self> {
        let surfaces = Arc::new(Self { parts, open: Mutex::default() });
        let watcher: Weak<Self> = Arc::downgrade(&surfaces);
        surfaces.parts.cloud_sync.on_before_sign_out(Arc::new(move || {
            let surfaces = watcher.clone();
            Box::pin(async move {
                if let Some(surfaces) = surfaces.upgrade() {
                    surfaces.close_page_windows().await;
                }
            })
        }));
        surfaces
    }

    fn lock(&self) -> MutexGuard<'_, Open> {
        self.open.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn existing(&self, surface: &Surface) -> Option<Arc<LivePagesService>> {
        self.lock().services.get(surface).cloned()
    }

    pub fn service(&self, surface: &Surface, made: impl FnOnce(&LivePagesService)) -> Option<Arc<LivePagesService>> {
        let mut open = self.lock();
        if open.disposed {
            return None;
        }
        if let Some(service) = open.services.get(surface) {
            return Some(Arc::clone(service));
        }
        let parts = &self.parts;
        let slot = ViewSlot::default();
        if let Some(views) = parts.views.get().for_window(surface.window()) {
            slot.install(views);
        }
        let host = LivePageHost::new(slot, parts.editor.clone(), Arc::clone(&parts.keys), parts.effects.clone());
        let service = LivePagesService::new(LivePagesOptions {
            dav: Arc::clone(&parts.dav),
            host,
            keys: Arc::clone(&parts.keys),
            cloud_sync: Arc::clone(&parts.cloud_sync),
            poll: None,
        });
        made(&service);
        open.services.insert(surface.clone(), Arc::clone(&service));
        Some(service)
    }

    pub async fn release(&self, window: &str, closed: bool) {
        let services: Vec<Arc<LivePagesService>> = {
            let mut open = self.lock();
            let found: Vec<Surface> = open.services.keys().filter(|surface| surface.window() == window).cloned().collect();
            found
                .iter()
                .filter_map(|surface| {
                    if closed { open.services.remove(surface) } else { open.services.get(surface).cloned() }
                })
                .collect()
        };
        for service in services {
            if closed {
                service.dispose().await;
            } else {
                service.close().await;
            }
        }
    }

    async fn close_page_windows(&self) {
        let windows: Vec<String> = self
            .lock()
            .services
            .keys()
            .filter_map(|surface| match surface {
                Surface::Window(window) => Some(window.clone()),
                Surface::Panel(_) => None,
            })
            .collect();
        for window in windows {
            self.release(&window, true).await;
            self.parts.views.get().close_window(&window);
        }
    }

    pub async fn dispose(&self) {
        let services: Vec<Arc<LivePagesService>> = {
            let mut open = self.lock();
            open.disposed = true;
            open.services.drain().map(|(_, service)| service).collect()
        };
        futures_util::future::join_all(services.iter().map(|service| service.dispose())).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_window_and_panel_has_its_own_surface_and_the_main_section_has_none() {
        assert_eq!(Surface::of("main", false), None);
        assert_eq!(Surface::of("main", true), Some(Surface::Panel("main".into())));
        assert_eq!(Surface::of("page-window-a1", false), Some(Surface::Window("page-window-a1".into())));
        assert_eq!(Surface::of("page-window-a1", true), Some(Surface::Window("page-window-a1".into())));
        assert_eq!(Surface::of("page-window-a1", false).unwrap().name(), "window");
    }
}
