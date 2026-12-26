//! The screen and the input of this Linux computer for the remote screen of the Team API peers
//! (`codebot_host::remote_screen`): the X11 display that the app runs on. That is the session of a signed-in person, or
//! the app's own virtual desktop (docs/codebot/linux-remote-desktop.md). A Wayland session is not shown.
mod access;

use std::sync::{Arc, Mutex, PoisonError};

use codebot_host::ports::{BoxFuture, is_x11_session};
use codebot_host::remote_screen::{CapturedFrame, FrameSink, InputAbilities, ScreenPort, StreamGuard};
use codebot_host::texts::text;
use codebot_screen_x11::virtual_desktop::{VirtualDisplay, graphical_session, missing};
use codebot_screen_x11::{Clipboard, Screen, Share, event_of, service, start_stream};
use serde_json::{Value, json};
use tauri::{AppHandle, Manager};

const DISPLAY_ID: &str = "X11";

/// The virtual display of this process; it lives as long as the app.
static VIRTUAL: Mutex<Option<VirtualDisplay>> = Mutex::new(None);

/// For the service that starts the app without a screen (`--virtual-desktop`): makes the virtual desktop and points
/// this process at it. Call it before GTK starts, while the process has one thread. `Err`: the process ends with this
/// code.
#[allow(unsafe_code)]
pub fn enter_virtual_desktop(folder: Option<std::path::PathBuf>) -> Result<(), i32> {
    if !std::env::args().any(|word| word == service::WORD) {
        return Ok(());
    }
    if graphical_session() {
        eprintln!("CodeBot: a person is signed in at the screen, so no virtual desktop starts.");
        return Err(0);
    }
    let lacking = missing();
    if !lacking.is_empty() {
        eprintln!("CodeBot: the virtual desktop needs these programs: {}.", lacking.join(", "));
        return Err(1);
    }
    let started = folder.ok_or_else(|| "The data folder was not found.".to_string()).and_then(|folder| {
        let mut display = VirtualDisplay::start(&folder)?;
        display.start_desktop()?;
        Ok(display)
    });
    let display = started.map_err(|error| {
        eprintln!("CodeBot: {error}");
        1
    })?;
    // SAFETY: the process has one thread here.
    unsafe {
        std::env::set_var("DISPLAY", &display.display);
        std::env::set_var("XAUTHORITY", &display.authority);
        std::env::set_var("XDG_SESSION_TYPE", "x11");
        std::env::set_var("GDK_BACKEND", "x11");
        std::env::remove_var("WAYLAND_DISPLAY");
    }
    *VIRTUAL.lock().unwrap_or_else(PoisonError::into_inner) = Some(display);
    Ok(())
}

pub fn start(app: &AppHandle) {
    if crate::shell::test_mode() {
        return;
    }
    let Some(core) = app.try_state::<Arc<crate::core::Core>>() else { return };
    let Some(context) = core.context() else { return };
    let own_desktop = VIRTUAL.lock().unwrap_or_else(PoisonError::into_inner).is_some();
    let share = Arc::new(Share::read(&context.user_data, own_desktop));
    // Also without X11: access before sign-in must stay visible, so that it can be turned off.
    let access = Arc::new(access::DesktopAccess::new(Arc::clone(&share)));
    codebot_core::channels::host::install_locked_access(context, access);
    if !is_x11_session(|name| std::env::var(name).ok()) {
        tracing::info!("remote screen: this is not an X11 session, so the screen is not shown");
        return;
    }
    let screen = match Screen::open(None) {
        Ok(screen) => Arc::new(screen),
        Err(error) => return tracing::warn!("remote screen: {error}"),
    };
    let clipboard = match Clipboard::open() {
        Ok(clipboard) => Some(Arc::new(clipboard)),
        Err(error) => {
            tracing::warn!("remote screen: {error}");
            None
        }
    };
    codebot_core::channels::host::install_team_screen(context, Arc::new(LinuxScreen { app: app.clone(), screen, clipboard, share }));
}

struct LinuxScreen {
    app: AppHandle,
    screen: Arc<Screen>,
    clipboard: Option<Arc<Clipboard>>,
    share: Arc<Share>,
}

/// Every way to the screen, the input and the clipboard asks the switch, also in a session that is open.
impl LinuxScreen {
    fn allowed(&self) -> Result<(), String> {
        if self.share.allowed() { Ok(()) } else { Err(text("error.remote.linuxNotShared")) }
    }

    fn clipboard(&self) -> Option<Arc<Clipboard>> {
        self.share.allowed().then(|| self.clipboard.clone()).flatten()
    }
}

async fn blocking<T: Send + 'static>(work: impl FnOnce() -> Result<T, String> + Send + 'static) -> Result<T, String> {
    tauri::async_runtime::spawn_blocking(work).await.map_err(|error| error.to_string())?
}

fn captured(frame: codebot_screen_x11::Frame) -> CapturedFrame {
    CapturedFrame { width: frame.width, height: frame.height, jpeg: frame.jpeg }
}

impl ScreenPort for LinuxScreen {
    fn displays(&self) -> BoxFuture<'_, Vec<Value>> {
        let screen = Arc::clone(&self.screen);
        Box::pin(async move {
            blocking(move || screen.size())
                .await
                .map(|(width, height)| vec![json!({ "id": DISPLAY_ID, "label": "Screen", "width": width, "height": height, "primary": true })])
                .unwrap_or_default()
        })
    }

    fn screen_allowed(&self) -> bool {
        true
    }

    fn input_allowed(&self) -> bool {
        true
    }

    fn ask_permissions(&self) {}

    /// Off reads like a locked screen: the viewer gets the text, and no picture and no input.
    fn screen_locked(&self) -> bool {
        !self.share.allowed()
    }

    fn locked_message(&self) -> Option<String> {
        (!self.share.allowed()).then(|| text("error.remote.linuxNotShared"))
    }

    fn capture(&self, _display_id: String, max_width: u32) -> BoxFuture<'_, Result<CapturedFrame, String>> {
        let screen = Arc::clone(&self.screen);
        let allowed = self.allowed();
        Box::pin(async move {
            allowed?;
            blocking(move || screen.capture_jpeg(max_width)).await.map(captured)
        })
    }

    fn stream(&self, _display_id: String, max_width: u32, fps: u32, sink: FrameSink) -> BoxFuture<'_, Result<StreamGuard, String>> {
        let screen = Arc::clone(&self.screen);
        let allowed = self.allowed();
        let share = Arc::clone(&self.share);
        Box::pin(async move {
            allowed?;
            let send = move |frame| share.allowed() && sink.send(Some(Arc::new(captured(frame)))).is_ok();
            let handle = blocking(move || start_stream(screen, max_width, fps, send)).await?;
            Ok(Box::new(handle) as StreamGuard)
        })
    }

    fn clipboard_count(&self) -> BoxFuture<'_, i64> {
        let clipboard = self.clipboard();
        Box::pin(async move { blocking(move || Ok(clipboard.map_or(0, |clipboard| clipboard.count()))).await.unwrap_or(0) })
    }

    fn clipboard_text(&self) -> BoxFuture<'_, Option<String>> {
        let clipboard = self.clipboard();
        Box::pin(async move { blocking(move || Ok(clipboard.and_then(|clipboard| clipboard.text()))).await.ok().flatten() })
    }

    fn set_clipboard(&self, text: String) -> BoxFuture<'_, Option<i64>> {
        let clipboard = self.clipboard();
        Box::pin(async move { blocking(move || Ok(clipboard.and_then(|clipboard| clipboard.set(&text)))).await.ok().flatten() })
    }

    fn names(&self) -> (String, String) {
        let computer = std::fs::read_to_string("/etc/hostname").unwrap_or_default().trim().to_string();
        (computer, std::env::var("USER").unwrap_or_default())
    }

    fn input(&self, _display_id: String, value: Value) -> BoxFuture<'_, Result<(), String>> {
        let screen = Arc::clone(&self.screen);
        let allowed = self.allowed();
        Box::pin(async move {
            allowed?;
            let Some(event) = event_of(&value) else { return Ok(()) };
            blocking(move || screen.play(&event)).await
        })
    }

    fn release_input(&self) {
        self.screen.release_all();
    }

    fn input_abilities(&self) -> InputAbilities {
        InputAbilities { pointer: false, move_by: true, extra_buttons: true, wheel_steps: true, pinch: false, secure_attention: false }
    }

    fn confirm(&self, who: String) -> BoxFuture<'_, bool> {
        Box::pin(async move { crate::features::remote_control::ask(&self.app, &who).await })
    }
}
