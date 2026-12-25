//! The system clipboard of the shell: text (Electron `clipboard.writeText`: the context menu's Copy Link) and images
//! (`webContents.copyImageAt`: the context menu's Copy Image, as a PNG plus the native image type of the platform).
//!
//! - macOS: the general `NSPasteboard` (text; image as PNG and TIFF).
//! - Windows: the Win32 clipboard (`CF_UNICODETEXT`; image as `CF_DIB` and the registered `PNG` format, which
//!   Chromium and Office read first).
//! - Linux: the GTK `CLIPBOARD` selection (text; image as a pixbuf, which GTK serves in each image type).
//!
//! Every call must run on the main thread (AppKit and GTK need it; Windows does not care).
use tauri::image::Image;

#[derive(Debug, PartialEq, Eq)]
pub enum ClipboardError {
    /// The image is not a PNG image.
    Image(String),
    /// The clipboard refused the data (GTK's clipboard takes all data).
    #[cfg_attr(target_os = "linux", allow(dead_code))]
    System(String),
}

impl std::fmt::Display for ClipboardError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Image(error) => write!(formatter, "the image is not a PNG image: {error}"),
            Self::System(error) => write!(formatter, "the clipboard refused the data: {error}"),
        }
    }
}

/// `clipboard.writeText(text)`.
pub fn write_text(text: &str) -> Result<(), ClipboardError> {
    if crate::shell::test_mode() && !cfg!(target_os = "macos") {
        return Ok(());
    }
    platform::write_text(text)
}

/// The files on the clipboard, or the picture on it saved as a PNG file in the temporary folder, for a paste into
/// a terminal. A picture counts only without text (a copied table has both). On the main thread.
pub fn file_paths() -> Vec<String> {
    if crate::shell::test_mode() && !cfg!(target_os = "macos") {
        return Vec::new();
    }
    #[cfg(target_os = "macos")]
    {
        platform::file_paths_of(&objc2_app_kit::NSPasteboard::generalPasteboard(), &std::env::temp_dir())
    }
    #[cfg(any(windows, target_os = "linux"))]
    {
        platform::file_paths()
    }
    #[cfg(not(any(target_os = "macos", windows, target_os = "linux")))]
    Vec::new()
}

/// A new PNG file of the pasted picture that only this user can read (Linux shares its temporary folder).
#[cfg_attr(target_os = "macos", allow(dead_code))]
fn save_picture(temp: &std::path::Path, png: &[u8]) -> Vec<String> {
    use std::io::Write;

    let file = temp.join(format!("codebot-paste-{}.png", uuid::Uuid::new_v4().simple()));
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    match options.open(&file).and_then(|mut out| out.write_all(png)) {
        Ok(()) => vec![file.to_string_lossy().into_owned()],
        Err(error) => {
            tracing::warn!(%error, "the pasted picture could not be saved");
            Vec::new()
        }
    }
}

/// The path of a `file:` URI of this computer; `None` for other URIs and for names that are not UTF-8.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn path_of_uri(uri: &str) -> Option<String> {
    let rest = uri.strip_prefix("file://")?;
    let path = rest.strip_prefix("localhost").unwrap_or(rest);
    if !path.starts_with('/') {
        return None;
    }
    let mut bytes = Vec::with_capacity(path.len());
    let mut left = path.as_bytes();
    while let Some((&byte, tail)) = left.split_first() {
        let escaped = (byte == b'%')
            .then(|| tail.get(..2))
            .flatten()
            .and_then(|hex| std::str::from_utf8(hex).ok())
            .and_then(|hex| u8::from_str_radix(hex, 16).ok());
        bytes.push(escaped.unwrap_or(byte));
        left = if escaped.is_some() { &tail[2..] } else { tail };
    }
    String::from_utf8(bytes).ok()
}

/// A PNG of a `CF_DIB` picture of 24 or 32 bits (what Windows makes of a screenshot); `None` for other forms.
#[cfg_attr(not(windows), allow(dead_code))]
fn png_of_dib(dib: &[u8]) -> Option<Vec<u8>> {
    let number = |at: usize| dib.get(at..at + 4).and_then(|b| b.try_into().ok()).map(u32::from_le_bytes);
    let header = number(0)? as usize;
    let width = number(4)? as i32;
    let height = number(8)? as i32;
    let bits = number(12)? >> 16;
    let compression = number(16)?;
    let masked = compression == 3 && bits == 32;
    if header < 40 || !(1..=30_000).contains(&width) || height == 0 || height.unsigned_abs() > 30_000 {
        return None;
    }
    if !(masked || (compression == 0 && (bits == 24 || bits == 32))) {
        return None;
    }
    if masked && (number(40)?, number(44)?, number(48)?) != (0x00ff_0000, 0x0000_ff00, 0x0000_00ff) {
        return None;
    }
    let masks = if masked && header == 40 { 12 } else { 0 };
    let start = header + masks + (number(32)? as usize).checked_mul(4)?;
    let (width, rows) = (width as usize, height.unsigned_abs() as usize);
    let pixel = bits as usize / 8;
    let stride = (width * pixel).div_ceil(4) * 4;
    let data = dib.get(start..start.checked_add(stride.checked_mul(rows)?)?)?;
    let mut rgba = Vec::with_capacity(width * rows * 4);
    for row in 0..rows {
        // A positive height: the rows go from the bottom to the top.
        let line = if height > 0 { rows - 1 - row } else { row };
        for source in data[line * stride..][..width * pixel].chunks_exact(pixel) {
            rgba.extend_from_slice(&[source[2], source[1], source[0], source.get(3).copied().unwrap_or(255)]);
        }
    }
    // Most programs leave the fourth byte empty.
    if rgba.chunks_exact(4).all(|pixel| pixel[3] == 0) {
        rgba.chunks_exact_mut(4).for_each(|pixel| pixel[3] = 255);
    }
    let mut png = Vec::new();
    let mut encoder = png::Encoder::new(&mut png, width as u32, rows as u32);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    let mut writer = encoder.write_header().ok()?;
    writer.write_image_data(&rgba).ok()?;
    writer.finish().ok()?;
    Some(png)
}

/// The image of a PNG file on the clipboard.
pub fn write_png(png: &[u8]) -> Result<(), ClipboardError> {
    let image = Image::from_bytes(png).map_err(|error| ClipboardError::Image(error.to_string()))?;
    if crate::shell::test_mode() && !cfg!(target_os = "macos") {
        return Ok(());
    }
    platform::write_image(png, image.rgba(), image.width(), image.height())
}

/// A `data:image/png;base64,` URL (from `canvas.toDataURL`) as PNG bytes.
pub fn png_of_data_url(url: &str) -> Option<Vec<u8>> {
    let data = url.strip_prefix("data:image/png;base64,")?;
    use base64::Engine;
    base64::engine::general_purpose::STANDARD.decode(data.trim()).ok()
}

/// The `CF_DIB` form of an RGBA image: a `BITMAPINFOHEADER` (32 bits, `BI_RGB`, bottom-up rows) and the pixels in
/// BGRA order.
#[cfg_attr(not(windows), allow(dead_code))]
pub fn dib(rgba: &[u8], width: u32, height: u32) -> Vec<u8> {
    let mut out = Vec::with_capacity(40 + rgba.len());
    out.extend_from_slice(&40u32.to_le_bytes());
    out.extend_from_slice(&(width as i32).to_le_bytes());
    out.extend_from_slice(&(height as i32).to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&32u16.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&(width * height * 4).to_le_bytes());
    out.extend_from_slice(&[0; 16]);
    let row = width as usize * 4;
    for line in rgba.chunks_exact(row.max(1)).rev() {
        for pixel in line.chunks_exact(4) {
            out.extend_from_slice(&[pixel[2], pixel[1], pixel[0], pixel[3]]);
        }
    }
    out
}

#[cfg(target_os = "macos")]
mod platform {
    use objc2::AnyThread;
    use std::path::Path;

    use objc2_app_kit::{NSImage, NSPasteboard, NSPasteboardTypeFileURL, NSPasteboardTypePNG, NSPasteboardTypeString, NSPasteboardTypeTIFF};
    use objc2_foundation::{NSData, NSString, NSURL};

    use super::ClipboardError;

    pub fn write_text(text: &str) -> Result<(), ClipboardError> {
        write_text_to(&NSPasteboard::generalPasteboard(), text)
    }

    pub fn write_image(png: &[u8], _rgba: &[u8], _width: u32, _height: u32) -> Result<(), ClipboardError> {
        write_image_to(&NSPasteboard::generalPasteboard(), png)
    }

    #[allow(unsafe_code)]
    pub fn file_paths_of(board: &NSPasteboard, temp: &Path) -> Vec<String> {
        let file_url = unsafe { NSPasteboardTypeFileURL };
        let files: Vec<String> = board
            .pasteboardItems()
            .map(|items| {
                items
                    .iter()
                    .filter_map(|item| NSURL::URLWithString(&*item.stringForType(file_url)?)?.path())
                    .map(|path| path.to_string())
                    .collect()
            })
            .unwrap_or_default();
        if !files.is_empty() {
            return files;
        }
        let Some(png) = board.dataForType(unsafe { NSPasteboardTypePNG }) else { return Vec::new() };
        let file = temp.join(format!("codebot-paste-{}.png", uuid::Uuid::new_v4().simple()));
        match std::fs::write(&file, png.to_vec()) {
            Ok(()) => vec![file.to_string_lossy().into_owned()],
            Err(_) => Vec::new(),
        }
    }

    #[allow(unsafe_code)]
    pub fn write_text_to(board: &NSPasteboard, text: &str) -> Result<(), ClipboardError> {
        board.clearContents();
        let written = board.setString_forType(&NSString::from_str(text), unsafe { NSPasteboardTypeString });
        written.then_some(()).ok_or_else(|| ClipboardError::System("NSPasteboard setString".into()))
    }

    #[allow(unsafe_code)]
    pub fn write_image_to(board: &NSPasteboard, png: &[u8]) -> Result<(), ClipboardError> {
        let data = NSData::with_bytes(png);
        let tiff = NSImage::initWithData(NSImage::alloc(), &data).and_then(|image| image.TIFFRepresentation());
        board.clearContents();
        let mut written = board.setData_forType(Some(&data), unsafe { NSPasteboardTypePNG });
        if let Some(tiff) = tiff {
            written &= board.setData_forType(Some(&tiff), unsafe { NSPasteboardTypeTIFF });
        }
        written.then_some(()).ok_or_else(|| ClipboardError::System("NSPasteboard setData".into()))
    }
}

#[cfg(windows)]
#[allow(unsafe_code)]
mod platform {
    use windows::Win32::Foundation::{GlobalFree, HANDLE, HGLOBAL};
    use windows::Win32::System::DataExchange::{
        CloseClipboard, EmptyClipboard, GetClipboardData, IsClipboardFormatAvailable, OpenClipboard, RegisterClipboardFormatW,
        SetClipboardData,
    };
    use windows::Win32::System::Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock};
    use windows::Win32::UI::Shell::{DragQueryFileW, HDROP};
    use windows::core::w;

    use super::ClipboardError;

    const CF_DIB: u32 = 8;
    const CF_UNICODETEXT: u32 = 13;
    const CF_HDROP: u32 = 15;

    fn system(error: windows::core::Error) -> ClipboardError {
        ClipboardError::System(error.to_string())
    }

    /// The clipboard, open and empty, for the time of `work`.
    fn with_clipboard(work: impl FnOnce() -> Result<(), ClipboardError>) -> Result<(), ClipboardError> {
        open()?;
        let result = unsafe { EmptyClipboard() }.map_err(system).and_then(|()| work());
        let _ = unsafe { CloseClipboard() };
        result
    }

    /// Opens the clipboard; `CloseClipboard` after it.
    fn open() -> Result<(), ClipboardError> {
        let mut tries = 0;
        while unsafe { OpenClipboard(None) }.is_err() {
            tries += 1;
            if tries == 10 {
                return Err(ClipboardError::System("another app holds the clipboard".into()));
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        Ok(())
    }

    /// The bytes in a movable global block; the clipboard owns the block after `SetClipboardData`.
    fn put(format: u32, bytes: &[u8]) -> Result<(), ClipboardError> {
        let block: HGLOBAL = unsafe { GlobalAlloc(GMEM_MOVEABLE, bytes.len().max(1)) }.map_err(system)?;
        let target = unsafe { GlobalLock(block) };
        if target.is_null() {
            let _ = unsafe { GlobalFree(Some(block)) };
            return Err(ClipboardError::System("GlobalLock".into()));
        }
        unsafe {
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), target.cast::<u8>(), bytes.len());
            let _ = GlobalUnlock(block);
        }
        if let Err(error) = unsafe { SetClipboardData(format, Some(HANDLE(block.0))) } {
            let _ = unsafe { GlobalFree(Some(block)) };
            return Err(system(error));
        }
        Ok(())
    }

    pub fn write_text(text: &str) -> Result<(), ClipboardError> {
        let wide: Vec<u8> = text.encode_utf16().chain(std::iter::once(0)).flat_map(u16::to_le_bytes).collect();
        with_clipboard(|| put(CF_UNICODETEXT, &wide))
    }

    /// The bytes of a clipboard format, while the clipboard is open.
    fn get(format: u32) -> Option<Vec<u8>> {
        let block = HGLOBAL(unsafe { GetClipboardData(format) }.ok()?.0);
        let source = unsafe { GlobalLock(block) };
        if source.is_null() {
            return None;
        }
        let bytes = unsafe { std::slice::from_raw_parts(source.cast::<u8>(), GlobalSize(block)) }.to_vec();
        let _ = unsafe { GlobalUnlock(block) };
        Some(bytes)
    }

    /// The names of the files of a `CF_HDROP` block, while the clipboard is open.
    fn dropped_files() -> Vec<String> {
        let Ok(handle) = (unsafe { GetClipboardData(CF_HDROP) }) else { return Vec::new() };
        let drop = HDROP(handle.0);
        (0..unsafe { DragQueryFileW(drop, u32::MAX, None) })
            .map(|index| {
                let mut name = vec![0u16; unsafe { DragQueryFileW(drop, index, None) } as usize + 1];
                let length = unsafe { DragQueryFileW(drop, index, Some(&mut name)) } as usize;
                String::from_utf16_lossy(&name[..length.min(name.len())])
            })
            .filter(|name| !name.is_empty())
            .collect()
    }

    pub fn file_paths() -> Vec<String> {
        if open().is_err() {
            return Vec::new();
        }
        let png_format = unsafe { RegisterClipboardFormatW(w!("PNG")) };
        let has = |format| unsafe { IsClipboardFormatAvailable(format) }.is_ok();
        let mut files = Vec::new();
        let mut picture = None;
        if has(CF_HDROP) {
            files = dropped_files();
        } else if !has(CF_UNICODETEXT) {
            picture = (png_format != 0 && has(png_format))
                .then(|| get(png_format))
                .flatten()
                .or_else(|| get(CF_DIB).and_then(|dib| super::png_of_dib(&dib)));
        }
        let _ = unsafe { CloseClipboard() };
        picture.map_or(files, |png| super::save_picture(&std::env::temp_dir(), &png))
    }

    pub fn write_image(png: &[u8], rgba: &[u8], width: u32, height: u32) -> Result<(), ClipboardError> {
        let png_format = unsafe { RegisterClipboardFormatW(w!("PNG")) };
        let dib = super::dib(rgba, width, height);
        with_clipboard(|| {
            put(CF_DIB, &dib)?;
            if png_format != 0 {
                put(png_format, png)?;
            }
            Ok(())
        })
    }
}

#[cfg(target_os = "linux")]
mod platform {
    use gtk::gdk_pixbuf::{Colorspace, Pixbuf};
    use gtk::glib::Bytes;

    use super::ClipboardError;

    fn clipboard() -> gtk::Clipboard {
        gtk::Clipboard::get(&gtk::gdk::SELECTION_CLIPBOARD)
    }

    pub fn write_text(text: &str) -> Result<(), ClipboardError> {
        clipboard().set_text(text);
        Ok(())
    }

    pub fn file_paths() -> Vec<String> {
        let clipboard = clipboard();
        let files: Vec<String> = clipboard.wait_for_uris().iter().filter_map(|uri| super::path_of_uri(uri.as_str())).collect();
        if !files.is_empty() || clipboard.wait_is_text_available() {
            return files;
        }
        let Some(png) = clipboard.wait_for_image().and_then(|image| image.save_to_bufferv("png", &[]).ok()) else {
            return files;
        };
        super::save_picture(&std::env::temp_dir(), &png)
    }

    pub fn write_image(_png: &[u8], rgba: &[u8], width: u32, height: u32) -> Result<(), ClipboardError> {
        let (Ok(w), Ok(h)) = (i32::try_from(width), i32::try_from(height)) else {
            return Err(ClipboardError::Image("too large".into()));
        };
        let pixbuf = Pixbuf::from_bytes(&Bytes::from(rgba), Colorspace::Rgb, true, 8, w, h, w * 4);
        clipboard().set_image(&pixbuf);
        Ok(())
    }
}

#[cfg(not(any(target_os = "macos", windows, target_os = "linux")))]
mod platform {
    use super::ClipboardError;

    pub fn write_text(_text: &str) -> Result<(), ClipboardError> {
        Err(ClipboardError::System("no clipboard on this platform".into()))
    }

    pub fn write_image(_png: &[u8], _rgba: &[u8], _width: u32, _height: u32) -> Result<(), ClipboardError> {
        Err(ClipboardError::System("no clipboard on this platform".into()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_data_url_gives_the_png_bytes() {
        assert_eq!(png_of_data_url("data:image/png;base64,iVBORw0KGgo="), Some(vec![0x89, b'P', b'N', b'G', 13, 10, 26, 10]));
        assert_eq!(png_of_data_url("data:image/jpeg;base64,AAAA"), None);
        assert_eq!(png_of_data_url("data:image/png;base64,***"), None);
    }

    #[test]
    fn the_dib_has_bottom_up_bgra_rows() {
        let rgba = [1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16];
        let dib = dib(&rgba, 2, 2);
        assert_eq!(dib.len(), 40 + 16);
        assert_eq!(&dib[0..4], &40u32.to_le_bytes());
        assert_eq!(&dib[4..8], &2i32.to_le_bytes());
        assert_eq!(&dib[14..16], &32u16.to_le_bytes());
        assert_eq!(&dib[40..], &[11, 10, 9, 12, 15, 14, 13, 16, 3, 2, 1, 4, 7, 6, 5, 8]);
    }

    #[test]
    fn a_broken_image_is_refused_before_the_clipboard() {
        assert!(matches!(write_png(b"not a png"), Err(ClipboardError::Image(_))));
    }

    #[test]
    fn a_file_uri_of_this_computer_becomes_its_path() {
        assert_eq!(path_of_uri("file:///tmp/my%20pic%20%C3%BC%.png").as_deref(), Some("/tmp/my pic ü%.png"));
        assert_eq!(path_of_uri("file://localhost/tmp/a").as_deref(), Some("/tmp/a"));
        assert_eq!(path_of_uri("file://other-computer/tmp/a"), None);
        assert_eq!(path_of_uri("https://example.com/a"), None);
    }

    #[test]
    fn a_dib_picture_becomes_a_png_file() {
        let rgba = [255, 0, 0, 255, 0, 255, 0, 255, 0, 0, 255, 255, 9, 9, 9, 255];
        let png = png_of_dib(&dib(&rgba, 2, 2)).unwrap();
        assert_eq!(tauri::image::Image::from_bytes(&png).unwrap().rgba(), rgba);
        // 24 bits, rows padded to 4 bytes, top row first.
        let mut plain = dib(&[], 1, 0);
        plain[8..12].copy_from_slice(&(-2i32).to_le_bytes());
        plain[14..16].copy_from_slice(&24u16.to_le_bytes());
        plain.extend_from_slice(&[0, 0, 255, 0, 255, 0, 0, 0]);
        let png = png_of_dib(&plain).unwrap();
        assert_eq!(tauri::image::Image::from_bytes(&png).unwrap().rgba(), [255, 0, 0, 255, 0, 0, 255, 255]);
        assert_eq!(png_of_dib(&plain[..44]), None);
        let temp = tempfile::tempdir().unwrap();
        let saved = save_picture(temp.path(), &png);
        assert!(saved.len() == 1 && std::fs::read(&saved[0]).unwrap() == png);
    }

    /// A private pasteboard of the test (the user's clipboard stays as it is).
    #[cfg(target_os = "macos")]
    #[test]
    #[allow(unsafe_code)]
    fn text_and_images_reach_a_pasteboard() {
        use objc2_app_kit::{NSPasteboard, NSPasteboardTypePNG, NSPasteboardTypeString, NSPasteboardTypeTIFF};
        let board = NSPasteboard::pasteboardWithUniqueName();
        platform::write_text_to(&board, "https://example.com/ä").unwrap();
        assert_eq!(board.stringForType(unsafe { NSPasteboardTypeString }).unwrap().to_string(), "https://example.com/ä");
        let image = tauri::image::Image::new_owned(vec![255, 0, 0, 255, 0, 0, 255, 128], 2, 1);
        let png = png_of(&image);
        platform::write_image_to(&board, &png).unwrap();
        assert_eq!(board.dataForType(unsafe { NSPasteboardTypePNG }).unwrap().to_vec(), png);
        assert!(board.dataForType(unsafe { NSPasteboardTypeTIFF }).is_some_and(|tiff| !tiff.is_empty()));
        assert!(board.stringForType(unsafe { NSPasteboardTypeString }).is_none(), "the image replaced the text");
        let _: () = unsafe { objc2::msg_send![&*board, releaseGlobally] };
    }

    #[cfg(target_os = "macos")]
    #[test]
    #[allow(unsafe_code)]
    fn files_and_pictures_become_paths_for_a_terminal() {
        use objc2_app_kit::NSPasteboard;
        let board = NSPasteboard::pasteboardWithUniqueName();
        let temp = tempfile::tempdir().unwrap();
        platform::write_text_to(&board, "text").unwrap();
        assert!(platform::file_paths_of(&board, temp.path()).is_empty());
        platform::write_image_to(&board, &png_of(&tauri::image::Image::new_owned(vec![255, 0, 0, 255], 1, 1))).unwrap();
        let saved = platform::file_paths_of(&board, temp.path());
        assert!(saved.len() == 1 && std::path::Path::new(&saved[0]).starts_with(temp.path()), "{saved:?}");
        board.clearContents();
        let url = objc2_foundation::NSString::from_str("file:///tmp/my%20pic%20%C3%BC.png");
        board.setString_forType(&url, unsafe { objc2_app_kit::NSPasteboardTypeFileURL });
        assert_eq!(platform::file_paths_of(&board, temp.path()), ["/tmp/my pic ü.png"]);
        let _: () = unsafe { objc2::msg_send![&*board, releaseGlobally] };
    }

    /// A PNG file of an RGBA image (8 bits, no compression level tricks).
    #[cfg(target_os = "macos")]
    fn png_of(image: &tauri::image::Image<'_>) -> Vec<u8> {
        let mut png = Vec::new();
        let mut encoder = png::Encoder::new(&mut png, image.width(), image.height());
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        encoder.write_header().unwrap().write_image_data(image.rgba()).unwrap();
        png
    }
}
