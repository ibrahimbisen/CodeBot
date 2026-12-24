use serde_json::Value;
use tauri::AppHandle;

#[cfg(target_os = "macos")]
macro_rules! picture {
    ($color:literal) => {
        include_bytes!(concat!("../../../../build/logo-colors/icon-", $color, "-macos-safe-area.png"))
    };
}

#[cfg(not(target_os = "macos"))]
macro_rules! picture {
    ($color:literal) => {
        include_bytes!(concat!("../../../../build/logo-colors/icon-", $color, ".png"))
    };
}

fn picture_of(color: &str) -> Option<&'static [u8]> {
    let picture: &'static [u8] = match color {
        "beige" => picture!("beige"),
        "gold" => picture!("gold"),
        "gray" => picture!("gray"),
        "green" => picture!("green"),
        "lavender" => picture!("lavender"),
        "pink" => picture!("pink"),
        "rose" => picture!("rose"),
        "terracotta" => picture!("terracotta"),
        "white" => picture!("white"),
        _ => return None,
    };
    Some(picture)
}

pub fn apply(app: &AppHandle, preference: &Value) {
    if super::app_variant() != "production" {
        return;
    }
    if let Some(color) = preference.get("color").and_then(Value::as_str) {
        show(app, picture_of(color));
    }
}

#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
fn show(app: &AppHandle, picture: Option<&'static [u8]>) {
    use objc2::{AllocAnyThread, MainThreadMarker};
    use objc2_app_kit::{NSApplication, NSImage};
    use objc2_foundation::NSData;
    let shown = app.run_on_main_thread(move || {
        let Some(main) = MainThreadMarker::new() else { return };
        let image = picture.and_then(|bytes| NSImage::initWithData(NSImage::alloc(), &NSData::with_bytes(bytes)));
        unsafe { NSApplication::sharedApplication(main).setApplicationIconImage(image.as_deref()) };
    });
    if let Err(error) = shown {
        tracing::warn!(%error, "The app icon could not change its color.");
    }
}

#[cfg(not(target_os = "macos"))]
static CHOSEN: std::sync::Mutex<Option<tauri::image::Image<'static>>> = std::sync::Mutex::new(None);

#[cfg(not(target_os = "macos"))]
pub fn chosen() -> Option<tauri::image::Image<'static>> {
    CHOSEN.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

#[cfg(not(target_os = "macos"))]
fn show(app: &AppHandle, picture: Option<&'static [u8]>) {
    use tauri::Manager;
    let image = match picture.map(tauri::image::Image::from_bytes).transpose() {
        Ok(image) => image,
        Err(error) => {
            tracing::warn!(%error, "The app icon could not change its color.");
            return;
        }
    };
    *CHOSEN.lock().unwrap_or_else(|e| e.into_inner()) = image.clone();
    if let Some(icon) = image.or_else(|| app.default_window_icon().cloned().map(tauri::image::Image::to_owned)) {
        for window in app.webview_windows().into_values() {
            let _ = window.set_icon(icon.clone());
        }
    }
    super::tray::icon_changed(app);
}

#[cfg(not(target_os = "macos"))]
pub fn window_loads(webview: &tauri::Webview) {
    if let Some(icon) = chosen() {
        let _ = webview.window().set_icon(icon);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_color_but_blue_has_a_picture() {
        let contract = concat!(env!("CARGO_MANIFEST_DIR"), "/../../packages/contracts/src/app-logo-color.ts");
        let contract = std::fs::read_to_string(contract).unwrap();
        let list = contract.split("APP_LOGO_COLORS = [").nth(1).unwrap().split(']').next().unwrap();
        let colors: Vec<&str> = list.split('"').skip(1).step_by(2).collect();
        assert_eq!(colors.len(), 10);
        for color in colors {
            match picture_of(color) {
                Some(picture) => assert!(tauri::image::Image::from_bytes(picture).is_ok(), "{color}"),
                None => assert_eq!(color, "blue"),
            }
        }
    }
}
