//! The native parts of the agents' tools that only the shell has: the screen capture (`ScreenCaptureHost` of
//! `src/backend/agent/screen-capture.ts`, Electron's `ScreenCapturer` of `src/main/screen-capture.ts`) and the page
//! preview of `html_preview` (`ChatVisualPreviewHost`, Electron's `ChatVisualPreviewer`).
//!
//! The shell gives them through [`crate::ShellEffects::screen_capture`] and [`crate::ShellEffects::page_preview`]. A
//! shell without one gives `None`, and the tool answers as the TypeScript does without the host
//! (`error.agent.screenCaptureUnavailable`, "This CodeBot cannot draw a page.").
//!
//! The failures are the `reason` texts of `ScreenCaptureFailed` and `ChatVisualPreviewFailed`: the tool gives them to
//! the model as they are.
use async_trait::async_trait;
use serde_json::Value;

/// `ScreenCaptureImage`: the PNG file as the system made it. The agent host makes it smaller when it has more than
/// the pixel limit (`bounded` of the TypeScript).
#[derive(Debug, Clone, PartialEq)]
pub struct ScreenCaptureImage {
    pub png: Vec<u8>,
    pub source_name: String,
}

/// `ScreenCaptureHost`. The request and the values are the JSON of the TypeScript types: `ScreenCaptureRequest`
/// (`{ target: "screen", displayId? }`, `{ target: "window", windowId }`, `{ target: "region", region }`),
/// `ScreenCaptureSources` (`{ displays, windows }`) and the displays (`{ id, name, bounds, scaleFactor, primary }`).
#[async_trait]
pub trait ScreenCapture: Send + Sync {
    /// `listSources()`.
    async fn list_sources(&self) -> Result<Value, String>;
    /// `listDisplays()`.
    async fn list_displays(&self) -> Vec<Value>;
    /// `promptsForPermission()`.
    async fn prompts_for_permission(&self) -> bool;
    /// `capture(request)`.
    async fn capture(&self, request: &Value) -> Result<ScreenCaptureImage, String>;
}

/// `ChatVisualPreviewResult`.
#[derive(Debug, Clone, PartialEq)]
pub struct PagePreviewImage {
    /// A `data:image/png;base64,` URL.
    pub image_url: String,
    pub content_height: u32,
    pub console: Vec<String>,
}

/// `ChatVisualPreviewHost`. The agent host makes the whole page (`chatVisualDocument` with the app theme, as the
/// `codebot-visual` page of Electron's previewer); the shell draws it off the screen at `width` CSS pixels, makes the
/// window as high as the page (80 to 2000 pixels), and gives the image, the page height and the first 40 console
/// lines (`[log]`, `[warn]` or `[error]`, then the redacted text, at most 500 characters).
#[async_trait]
pub trait PagePreview: Send + Sync {
    /// `capture({ html, width, appearance })` with the page already made.
    async fn capture(&self, document: &str, width: u32) -> Result<PagePreviewImage, String>;
}
