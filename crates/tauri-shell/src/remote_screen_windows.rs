use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use codebot_host::ports::BoxFuture;
use codebot_host::remote_screen::{
    CapturedFrame, FrameSink, InputAbilities, PointerShape, PointerState, ScreenPort, StreamGuard, VideoControl, VideoFrame, VideoOptions, VideoSink, VideoStream,
};
use codebot_host::texts::text_with;
use codebot_lock_screen::State;
use codebot_lock_screen::host::{Access, SecureScreen, Setup};
use codebot_screen_windows as screen;
use screen::event::event_of;
use screen::{Desktop, Input, Monitor, StreamHandle};
use serde_json::{Value, json};
use tauri::{AppHandle, Manager};

const CONFIRM_TIMEOUT: Duration = Duration::from_secs(60);
const MONITOR_AGE: Duration = Duration::from_secs(2);
const PROBE_PAUSE: Duration = Duration::from_secs(30);
const PROBE_WIDTH: u32 = 320;
const SOFTWARE_SETTING: &str = "CODEBOT_REMOTE_SOFTWARE_ENCODER";

pub fn start(app: &AppHandle) {
    if crate::shell::test_mode() {
        return;
    }
    let Some(core) = app.try_state::<Arc<crate::core::Core>>() else { return };
    if core.context().is_none() {
        return;
    }
    let core = Arc::clone(core.inner());
    let app = app.clone();
    let spawned = std::thread::Builder::new().name("remote-screen-start".into()).spawn(move || {
        screen::make_dpi_aware();
        describe();
        loop {
            match probe() {
                Ok(note) => {
                    tracing::info!("remote screen: ready ({note})");
                    break;
                }
                Err(error) => tracing::warn!("remote screen: not ready, the next check is in 30 seconds: {error}"),
            }
            std::thread::sleep(PROBE_PAUSE);
        }
        let setup = Arc::new(Setup::default());
        tracing::info!("remote screen: the lock screen part is {:?}", setup.refresh());
        let stopping = app.clone();
        let secure = Arc::new(SecureScreen::new(Arc::new(move || crate::features::stop_remote_control(&stopping))));
        let port = Arc::new(WindowsScreen { app, setup: Arc::clone(&setup), secure, input: Arc::new(Input::new()), monitors: Mutex::default(), shape: Mutex::default() });
        if let Some(context) = core.context() {
            codebot_core::channels::host::install_locked_access(context, Arc::new(Access(setup)));
            codebot_core::channels::host::install_team_screen(context, port);
        }
    });
    if let Err(error) = spawned {
        tracing::warn!("remote screen: the start thread did not start: {error}");
    }
}

fn describe() {
    for adapter in screen::adapters() {
        tracing::info!("remote screen: graphics card \"{}\" ({}){}", adapter.name, adapter.vendor_name(), if adapter.software { ", software" } else { "" });
    }
    for monitor in screen::monitors() {
        tracing::info!(
            "remote screen: monitor {} \"{}\" {}x{} on \"{}\"{}",
            monitor.id,
            monitor.label,
            monitor.rect.width,
            monitor.rect.height,
            monitor.adapter.name,
            if monitor.primary { ", primary" } else { "" }
        );
    }
    tracing::info!("remote screen: hardware H.264 encoders {:?}, software H.264 encoder {}", screen::hardware_encoders(), if screen::software_encoder_present() { "present" } else { "missing" });
    if screen::remote_session() {
        tracing::info!("remote screen: this app runs in a Remote Desktop session");
    }
}

fn probe() -> Result<String, String> {
    let state = screen::desktop_state();
    if state != Desktop::Normal {
        return Ok(format!("the desktop is {state:?}; the viewer gets a message until it is normal"));
    }
    let monitors = screen::monitors();
    let Some(monitor) = monitors.iter().find(|monitor| monitor.primary).or_else(|| monitors.first()) else {
        return Ok("no monitor; the viewer gets a message that says what to do".into());
    };
    let frame = screen::capture_jpeg(&monitor.id, PROBE_WIDTH)?;
    let method = if screen::second_capture_used() { "Windows.Graphics.Capture, because Desktop Duplication gave no picture: the monitor can be off or not connected" } else { "Desktop Duplication" };
    Ok(format!("a test picture of {} has {}x{} pixels, from {method}", monitor.id, frame.width, frame.height))
}

fn software_only() -> bool {
    std::env::var(SOFTWARE_SETTING).is_ok_and(|value| matches!(value.trim(), "1" | "true" | "yes"))
}

struct WindowsScreen {
    app: AppHandle,
    setup: Arc<Setup>,
    secure: Arc<SecureScreen>,
    input: Arc<Input>,
    monitors: Mutex<Option<(Instant, Arc<Vec<Monitor>>)>>,
    shape: Mutex<Option<(ShapeKey, Arc<PointerShape>)>>,
}

#[derive(Clone, PartialEq, Eq)]
enum ShapeKey {
    Named(&'static str),
    Picture(String, u64, u32),
}

const FIRST_PICTURE_NUMBER: u64 = 1_000;
const LARGEST_SHAPE_SIDE: u32 = 256;

impl WindowsScreen {
    async fn monitors(&self) -> Arc<Vec<Monitor>> {
        if let Some((read, monitors)) = self.monitors.lock().unwrap_or_else(PoisonError::into_inner).as_ref()
            && read.elapsed() < MONITOR_AGE
        {
            return Arc::clone(monitors);
        }
        let monitors = Arc::new(tauri::async_runtime::spawn_blocking(screen::monitors).await.unwrap_or_default());
        *self.monitors.lock().unwrap_or_else(PoisonError::into_inner) = Some((Instant::now(), Arc::clone(&monitors)));
        monitors
    }

    async fn monitor(&self, id: &str) -> Result<Monitor, String> {
        self.monitors().await.iter().find(|monitor| monitor.id == id).cloned().ok_or_else(|| "That display is not connected now.".to_string())
    }

    fn monitors_now(&self) -> Arc<Vec<Monitor>> {
        if let Some((read, monitors)) = self.monitors.lock().unwrap_or_else(PoisonError::into_inner).as_ref()
            && read.elapsed() < MONITOR_AGE
        {
            return Arc::clone(monitors);
        }
        let monitors = Arc::new(screen::monitors());
        *self.monitors.lock().unwrap_or_else(PoisonError::into_inner) = Some((Instant::now(), Arc::clone(&monitors)));
        monitors
    }
}

const NAMES: [&str; 13] = ["default", "text", "pointer", "ew-resize", "ns-resize", "nwse-resize", "nesw-resize", "move", "crosshair", "not-allowed", "wait", "progress", "help"];

fn name_number(name: &str) -> u64 {
    NAMES.iter().position(|known| *known == name).map_or(0, |index| index as u64 + 1)
}

impl WindowsScreen {
    fn shape_of(&self, key: &ShapeKey, monitor: &Monitor) -> Option<Arc<PointerShape>> {
        let mut kept = self.shape.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some((known, shape)) = kept.as_ref()
            && known == key
        {
            return Some(Arc::clone(shape));
        }
        let display_width = monitor.rect.width.max(1) as u32;
        let made = match key {
            ShapeKey::Named(name) => PointerShape { width: 0, height: 0, hot_x: 0, hot_y: 0, display_width, rgba: Vec::new(), name: Some((*name).to_string()) },
            ShapeKey::Picture(..) => {
                let (_, shape) = screen::pointer_shape(&monitor.id)?;
                if shape.width > LARGEST_SHAPE_SIDE || shape.height > LARGEST_SHAPE_SIDE {
                    PointerShape { width: 0, height: 0, hot_x: 0, hot_y: 0, display_width, rgba: Vec::new(), name: Some("default".into()) }
                } else {
                    PointerShape { width: shape.width, height: shape.height, hot_x: shape.hot_x, hot_y: shape.hot_y, display_width, rgba: shape.rgba(), name: None }
                }
            }
        };
        let made = Arc::new(made);
        *kept = Some((key.clone(), Arc::clone(&made)));
        Some(made)
    }
}

struct Control {
    handle: StreamHandle,
}

impl VideoControl for Control {
    fn hold(&self, held: bool) -> bool {
        self.handle.hold(held);
        true
    }

    fn request_key_frame(&self) {
        self.handle.request_key_frame();
    }

    fn set_bitrate(&self, kbps: u32) {
        self.handle.set_bitrate(kbps);
    }

    fn description(&self) -> Option<String> {
        Some(self.handle.description()).filter(|text| !text.is_empty())
    }
}

impl ScreenPort for WindowsScreen {
    fn displays(&self) -> BoxFuture<'_, Vec<Value>> {
        Box::pin(async move {
            self.monitors()
                .await
                .iter()
                .map(|monitor| json!({ "id": monitor.id, "label": monitor.label, "width": monitor.rect.width, "height": monitor.rect.height, "primary": monitor.primary }))
                .collect()
        })
    }

    fn screen_allowed(&self) -> bool {
        true
    }

    fn input_allowed(&self) -> bool {
        true
    }

    fn ask_permissions(&self) {}

    fn screen_locked(&self) -> bool {
        screen::desktop_state() != Desktop::Normal || self.monitors_now().is_empty()
    }

    fn locked_message_for(&self, owner: bool) -> Option<String> {
        let name = screen::computer_name();
        let desktop = screen::desktop_state();
        let key = match desktop {
            Desktop::Normal if self.monitors_now().is_empty() => "status.remote.windowsNoMonitor",
            Desktop::Normal => return None,
            Desktop::Disconnected => "status.remote.windowsSessionDisconnected",
            Desktop::Locked | Desktop::Secure => match self.setup.now() {
                State::Unsupported => return None,
                _ if !owner => "status.remote.windowsLockScreenOwnerOnly",
                State::Update if desktop == Desktop::Secure => "status.remote.windowsAdminPromptUpdate",
                State::Off if desktop == Desktop::Secure => "status.remote.windowsAdminPromptOff",
                State::Update => "status.remote.windowsLockScreenUpdate",
                State::Off | State::On => "status.remote.windowsLockScreenOff",
            },
        };
        Some(text_with(key, &[("name", name.as_str().into())]))
    }

    fn lock_part_notice(&self) -> Option<String> {
        (self.setup.now() == State::Update).then(|| text_with("status.remote.windowsLockScreenPartOff", &[("name", screen::computer_name().as_str().into())]))
    }

    fn secure_screen(&self) -> bool {
        self.setup.now() == State::On && screen::desktop_state() != Desktop::Normal
    }

    fn secure_frames(&self, display_id: Option<String>, sink: FrameSink) -> BoxFuture<'_, Result<StreamGuard, String>> {
        let secure = Arc::clone(&self.secure);
        Box::pin(async move { tauri::async_runtime::spawn_blocking(move || secure.frames(display_id.as_deref(), sink)).await.map_err(|error| error.to_string())? })
    }

    fn secure_input(&self, input: Value) -> BoxFuture<'_, Result<(), String>> {
        let secure = Arc::clone(&self.secure);
        Box::pin(async move { tauri::async_runtime::spawn_blocking(move || secure.input(&input)).await.map_err(|error| error.to_string())? })
    }

    fn secure_attention(&self) -> BoxFuture<'_, Result<(), String>> {
        let secure = Arc::clone(&self.secure);
        Box::pin(async move { tauri::async_runtime::spawn_blocking(move || secure.attention()).await.map_err(|error| error.to_string())? })
    }

    fn capture(&self, display_id: String, max_width: u32) -> BoxFuture<'_, Result<CapturedFrame, String>> {
        Box::pin(async move {
            let monitor = self.monitor(&display_id).await?;
            let frame = tauri::async_runtime::spawn_blocking(move || screen::capture_jpeg(&monitor.id, max_width)).await.map_err(|error| error.to_string())??;
            Ok(CapturedFrame { width: frame.width, height: frame.height, jpeg: frame.jpeg })
        })
    }

    fn stream(&self, display_id: String, max_width: u32, fps: u32, sink: FrameSink) -> BoxFuture<'_, Result<StreamGuard, String>> {
        Box::pin(async move {
            let monitor = self.monitor(&display_id).await?;
            let handle = tauri::async_runtime::spawn_blocking(move || {
                screen::start_jpeg(monitor.id, max_width, fps, move |frame| sink.send(Some(Arc::new(CapturedFrame { width: frame.width, height: frame.height, jpeg: frame.jpeg }))).is_ok())
            })
            .await
            .map_err(|error| error.to_string())??;
            Ok(Box::new(handle) as StreamGuard)
        })
    }

    fn video(&self, display_id: String, options: VideoOptions, sink: VideoSink) -> BoxFuture<'_, Result<VideoStream, String>> {
        Box::pin(async move {
            let monitor = self.monitor(&display_id).await?;
            let card = monitor.adapter.name.clone();
            let id = monitor.id.clone();
            let settings = screen::VideoOptions { monitor_id: monitor.id, max_width: options.max_width, fps: options.fps, bitrate_kbps: options.bitrate_kbps, draw_pointer: options.show_pointer, software_only: software_only() };
            let handle = tauri::async_runtime::spawn_blocking(move || {
                screen::start_video(settings, move |frame| sink.send(VideoFrame { width: frame.width, height: frame.height, key: frame.key, description: frame.description, data: frame.data }).is_ok())
            })
            .await
            .map_err(|error| error.to_string())??;
            tracing::info!("remote screen: video of {id} on \"{card}\": {}", handle.description());
            let control = Arc::new(Control { handle });
            Ok(VideoStream { guard: Box::new(Arc::clone(&control)), control })
        })
    }

    fn clipboard_count(&self) -> BoxFuture<'_, i64> {
        Box::pin(async move { tauri::async_runtime::spawn_blocking(screen::clipboard_count).await.unwrap_or(0) })
    }

    fn clipboard_text(&self) -> BoxFuture<'_, Option<String>> {
        Box::pin(async move { tauri::async_runtime::spawn_blocking(screen::clipboard_text).await.ok().flatten() })
    }

    fn set_clipboard(&self, text: String) -> BoxFuture<'_, Option<i64>> {
        Box::pin(async move { tauri::async_runtime::spawn_blocking(move || screen::set_clipboard_text(&text)).await.ok().flatten() })
    }

    fn names(&self) -> (String, String) {
        (screen::computer_name(), screen::user_name())
    }

    fn input(&self, display_id: String, value: Value) -> BoxFuture<'_, Result<(), String>> {
        Box::pin(async move {
            let monitor = self.monitor(&display_id).await?;
            let Some(event) = event_of(&value) else { return Ok(()) };
            let input = Arc::clone(&self.input);
            let played = tauri::async_runtime::spawn_blocking(move || input.play(monitor.rect, &event)).await.map_err(|error| error.to_string())?;
            if played { Ok(()) } else { Err("Windows did not take the input. A window with administrator rights or a security prompt can block it.".into()) }
        })
    }

    fn release_input(&self) {
        self.input.release_all();
        self.secure.release();
    }

    fn input_abilities(&self) -> InputAbilities {
        InputAbilities { pointer: true, move_by: true, extra_buttons: true, wheel_steps: true, pinch: false, secure_attention: self.setup.now() == State::On }
    }

    fn pointer(&self, display_id: String) -> BoxFuture<'_, Option<PointerState>> {
        Box::pin(async move {
            let monitor = self.monitor(&display_id).await.ok()?;
            let cursor = screen::cursor_now()?;
            let rect = monitor.rect;
            let along = |at: i32, start: i32, length: i32| f64::from(at - start) / f64::from((length - 1).max(1));
            let (key, number) = match cursor.name {
                Some(name) => (ShapeKey::Named(name), name_number(name)),
                None => match screen::pointer_shape(&monitor.id) {
                    Some((number, _)) => (ShapeKey::Picture(monitor.id.clone(), number, rect.width.max(1) as u32), FIRST_PICTURE_NUMBER + number),
                    None => (ShapeKey::Named("default"), name_number("default")),
                },
            };
            let shape = self.shape_of(&key, &monitor);
            Some(PointerState { visible: cursor.showing, x: along(cursor.x, rect.x, rect.width), y: along(cursor.y, rect.y, rect.height), shape_number: number, shape })
        })
    }

    fn confirm(&self, who: String) -> BoxFuture<'_, bool> {
        Box::pin(async move {
            let request = crate::dialogs::MessageRequest {
                kind: tauri_plugin_dialog::MessageDialogKind::Warning,
                title: Some("Remote control".into()),
                text: format!("{who} wants to see and control this computer. Allow it?"),
                buttons: vec!["Allow".into(), "Do not allow".into()],
                cancel_index: 1,
            };
            matches!(tokio::time::timeout(CONFIRM_TIMEOUT, crate::dialogs::message(&self.app, &request)).await, Ok(Ok(0)))
        })
    }
}
