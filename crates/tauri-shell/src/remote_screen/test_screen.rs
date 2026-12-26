use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use codebot_host::ports::BoxFuture;
use codebot_host::remote_screen::{CapturedFrame, FrameSink, ScreenPort, StreamGuard, VideoControl, VideoOptions, VideoSink, VideoStream};
use serde_json::{Value, json};
use tauri::AppHandle;

use super::{MacScreen, stream};

const SCREEN_ENV: &str = "CODEBOT_SHELL_TEST_SCREEN";
const FOLDER_ENV: &str = "CODEBOT_SHELL_TEST_SCREEN_DIR";
const PICTURE_SIZE: (u32, u32) = (1280, 720);

pub(super) fn start(app: &AppHandle) {
    let Some(folder) = std::env::var_os(FOLDER_ENV).map(PathBuf::from) else { return };
    let real = match std::env::var(SCREEN_ENV).as_deref() {
        Ok("real") => true,
        Ok("picture") => false,
        _ => return,
    };
    super::install(app, Arc::new(TestScreen { screen: real.then(|| MacScreen::new(app, Arc::new(super::lock::Setting::load(folder.join(super::lock::FILE))))), folder }));
}

struct TestScreen {
    screen: Option<MacScreen>,
    folder: PathBuf,
}

fn note(folder: &Path, kind: &str, value: &Value) {
    let file = std::fs::OpenOptions::new().create(true).append(true).open(folder.join("screen.jsonl"));
    if let Ok(mut file) = file {
        let _ = writeln!(file, "{}", json!({ "kind": kind, "value": value }));
    }
}

impl TestScreen {
    fn note(&self, kind: &str, value: Value) {
        note(&self.folder, kind, &value);
    }
}

struct NotedControl {
    control: Arc<dyn VideoControl>,
    folder: PathBuf,
}

impl VideoControl for NotedControl {
    fn hold(&self, held: bool) -> bool {
        self.control.hold(held)
    }

    fn request_key_frame(&self) {
        self.control.request_key_frame();
    }

    fn set_bitrate(&self, kbps: u32) {
        note(&self.folder, "bitrate", &json!(kbps));
        self.control.set_bitrate(kbps);
    }
}

impl ScreenPort for TestScreen {
    fn displays(&self) -> BoxFuture<'_, Vec<Value>> {
        Box::pin(async move {
            match &self.screen {
                Some(screen) => screen.displays().await,
                None => vec![json!({ "id": "1", "label": "Test", "width": PICTURE_SIZE.0, "height": PICTURE_SIZE.1, "primary": true })],
            }
        })
    }

    fn screen_allowed(&self) -> bool {
        self.screen.as_ref().is_none_or(ScreenPort::screen_allowed)
    }

    fn input_allowed(&self) -> bool {
        true
    }

    fn ask_permissions(&self) {
        self.note("ask-permissions", Value::Null);
    }

    fn capture(&self, _display_id: String, _max_width: u32) -> BoxFuture<'_, Result<CapturedFrame, String>> {
        Box::pin(async { Err("The test screen has no single pictures.".to_string()) })
    }

    fn stream(&self, _display_id: String, _max_width: u32, _fps: u32, _sink: FrameSink) -> BoxFuture<'_, Result<StreamGuard, String>> {
        Box::pin(async { Err("The test screen has no picture stream.".to_string()) })
    }

    fn video(&self, display_id: String, options: VideoOptions, sink: VideoSink) -> BoxFuture<'_, Result<VideoStream, String>> {
        Box::pin(async move {
            self.note("video", json!({ "real": self.screen.is_some(), "width": options.max_width, "fps": options.fps }));
            let VideoStream { guard, control } = match &self.screen {
                Some(screen) => screen.video(display_id, options, sink).await?,
                None => stream::test_picture::start(PICTURE_SIZE, &options, sink)?,
            };
            Ok(VideoStream { guard, control: Arc::new(NotedControl { control, folder: self.folder.clone() }) })
        })
    }

    fn clipboard_count(&self) -> BoxFuture<'_, i64> {
        Box::pin(async { 0 })
    }

    fn clipboard_text(&self) -> BoxFuture<'_, Option<String>> {
        Box::pin(async { None })
    }

    fn set_clipboard(&self, _text: String) -> BoxFuture<'_, Option<i64>> {
        Box::pin(async { None })
    }

    fn names(&self) -> (String, String) {
        ("Test computer".into(), "test".into())
    }

    fn input(&self, _display_id: String, input: Value) -> BoxFuture<'_, Result<(), String>> {
        self.note("input", input);
        Box::pin(async { Ok(()) })
    }

    fn release_input(&self) {
        self.note("release", Value::Null);
    }

    fn confirm(&self, who: String) -> BoxFuture<'_, bool> {
        self.note("confirm", json!(who));
        let allowed = std::fs::read_to_string(self.folder.join("confirm-answer")).is_ok_and(|answer| answer.trim() == "allow");
        Box::pin(async move { allowed })
    }
}
