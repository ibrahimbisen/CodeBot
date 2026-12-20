use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use codebot_host::ports::BoxFuture;
use codebot_host::remote_screen::{CapturedFrame, FrameSink, ScreenPort, StreamGuard, VideoControl, VideoFrame, VideoOptions, VideoSink, VideoStream};
use codebot_host::texts::text_with;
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
        let port = Arc::new(WindowsScreen { app, input: Arc::new(Input::new()), monitors: Mutex::default() });
        if let Some(context) = core.context() {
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
    Ok(format!("a test picture of {} has {}x{} pixels", monitor.id, frame.width, frame.height))
}

fn software_only() -> bool {
    std::env::var(SOFTWARE_SETTING).is_ok_and(|value| matches!(value.trim(), "1" | "true" | "yes"))
}

struct WindowsScreen {
    app: AppHandle,
    input: Arc<Input>,
    monitors: Mutex<Option<(Instant, Arc<Vec<Monitor>>)>>,
}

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

struct Control {
    handle: StreamHandle,
}

impl VideoControl for Control {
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

    fn locked_message(&self) -> Option<String> {
        let name = screen::computer_name();
        let key = match screen::desktop_state() {
            Desktop::Locked => return None,
            Desktop::Secure => "status.remote.windowsSecureScreen",
            Desktop::Disconnected => "status.remote.windowsSessionDisconnected",
            Desktop::Normal if self.monitors_now().is_empty() => "status.remote.windowsNoMonitor",
            Desktop::Normal => return None,
        };
        Some(text_with(key, &[("name", name.as_str().into())]))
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
            let settings = screen::VideoOptions { monitor_id: monitor.id, max_width: options.max_width, fps: options.fps, bitrate_kbps: options.bitrate_kbps, draw_pointer: true, software_only: software_only() };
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
