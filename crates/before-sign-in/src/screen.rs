//! The screen of this host: always the secure desktop, through the lock screen part. There is no other picture, no
//! other input and no clipboard.
use std::future::ready;
use std::sync::Arc;

use codebot_host::ports::BoxFuture;
use codebot_host::remote_screen::{CapturedFrame, FrameSink, InputAbilities, ScreenPort, StreamGuard};
use serde_json::{Value, json};

/// The calls of `codebot_lock_screen::host::SecureScreen`. They block.
pub trait SecureDesktop: Send + Sync + 'static {
    fn frames(&self, display_id: Option<&str>, sink: FrameSink) -> Result<StreamGuard, String>;
    fn input(&self, input: &Value) -> Result<(), String>;
    fn release(&self);
    fn attention(&self) -> Result<(), String>;
}

pub struct SignInScreen<S> {
    pub secure: Arc<S>,
    pub computer: String,
}

const UNAVAILABLE: &str = "This computer is at its sign-in screen.";

async fn blocking<T: Send + 'static>(work: impl FnOnce() -> Result<T, String> + Send + 'static) -> Result<T, String> {
    tokio::task::spawn_blocking(work).await.map_err(|error| error.to_string())?
}

impl<S: SecureDesktop> ScreenPort for SignInScreen<S> {
    fn displays(&self) -> BoxFuture<'_, Vec<Value>> {
        // No program without a signed-in user can list the monitors. The lock screen part shows the main one.
        Box::pin(ready(vec![json!({ "id": "DISPLAY1", "label": "Sign-in screen", "width": 1_920, "height": 1_080, "primary": true })]))
    }
    fn screen_allowed(&self) -> bool {
        true
    }
    fn input_allowed(&self) -> bool {
        true
    }
    fn ask_permissions(&self) {}
    fn capture(&self, _display_id: String, _max_width: u32) -> BoxFuture<'_, Result<CapturedFrame, String>> {
        Box::pin(ready(Err(UNAVAILABLE.to_string())))
    }
    fn stream(&self, _display_id: String, _max_width: u32, _fps: u32, _sink: FrameSink) -> BoxFuture<'_, Result<StreamGuard, String>> {
        Box::pin(ready(Err(UNAVAILABLE.to_string())))
    }
    fn clipboard_count(&self) -> BoxFuture<'_, i64> {
        Box::pin(ready(0))
    }
    fn clipboard_text(&self) -> BoxFuture<'_, Option<String>> {
        Box::pin(ready(None))
    }
    fn set_clipboard(&self, _text: String) -> BoxFuture<'_, Option<i64>> {
        Box::pin(ready(None))
    }
    fn names(&self) -> (String, String) {
        (self.computer.clone(), String::new())
    }
    fn input(&self, _display_id: String, _input: Value) -> BoxFuture<'_, Result<(), String>> {
        Box::pin(ready(Err(UNAVAILABLE.to_string())))
    }
    fn confirm(&self, _who: String) -> BoxFuture<'_, bool> {
        Box::pin(ready(false))
    }
    fn screen_locked(&self) -> bool {
        true
    }
    fn secure_screen(&self) -> bool {
        true
    }
    fn secure_frames(&self, display_id: Option<String>, sink: FrameSink) -> BoxFuture<'_, Result<StreamGuard, String>> {
        let secure = Arc::clone(&self.secure);
        Box::pin(blocking(move || secure.frames(display_id.as_deref(), sink)))
    }
    fn secure_input(&self, input: Value) -> BoxFuture<'_, Result<(), String>> {
        let secure = Arc::clone(&self.secure);
        Box::pin(blocking(move || secure.input(&input)))
    }
    fn secure_attention(&self) -> BoxFuture<'_, Result<(), String>> {
        let secure = Arc::clone(&self.secure);
        Box::pin(blocking(move || secure.attention()))
    }
    fn release_input(&self) {
        self.secure.release();
    }
    fn input_abilities(&self) -> InputAbilities {
        InputAbilities { pointer: false, move_by: true, extra_buttons: true, wheel_steps: true, pinch: false, secure_attention: true }
    }
}

#[cfg(windows)]
impl SecureDesktop for codebot_lock_screen::host::SecureScreen {
    fn frames(&self, display_id: Option<&str>, sink: FrameSink) -> Result<StreamGuard, String> {
        Self::frames(self, display_id, sink)
    }
    fn input(&self, input: &Value) -> Result<(), String> {
        Self::input(self, input)
    }
    fn release(&self) {
        Self::release(self);
    }
    fn attention(&self) -> Result<(), String> {
        Self::attention(self)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use super::*;

    #[derive(Default)]
    struct Desktop(Mutex<Vec<Value>>);

    impl SecureDesktop for Desktop {
        fn frames(&self, _display_id: Option<&str>, sink: FrameSink) -> Result<StreamGuard, String> {
            Ok(Box::new(sink))
        }
        fn input(&self, input: &Value) -> Result<(), String> {
            self.0.lock().unwrap().push(input.clone());
            Ok(())
        }
        fn release(&self) {}
        fn attention(&self) -> Result<(), String> {
            Ok(())
        }
    }

    #[tokio::test]
    async fn only_the_secure_desktop_is_there() {
        let desktop = Arc::new(Desktop::default());
        let screen = SignInScreen { secure: Arc::clone(&desktop), computer: "PC".into() };
        assert!(screen.screen_locked() && screen.secure_screen());
        screen.secure_input(json!({ "type": "text" })).await.unwrap();
        assert!(screen.input("DISPLAY1".into(), json!({ "type": "text" })).await.is_err());
        assert!(screen.capture("DISPLAY1".into(), 100).await.is_err());
        assert_eq!(screen.clipboard_text().await, None);
        assert_eq!(screen.set_clipboard("text".into()).await, None);
        assert_eq!(desktop.0.lock().unwrap().len(), 1);
    }
}
