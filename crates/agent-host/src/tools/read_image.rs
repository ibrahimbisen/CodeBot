//! `read_image` (`#readImage`, `fitImageForAgent` of agent-image-fit.ts): a PNG or JPEG from any readable path, fitted
//! to 2048 pixels on its long edge and turned upright, given to the model as an image.
use super::env::Res;
use super::host_env::HostEnv;
use base64::Engine;
use codebot_runtime::tools::{ToolError, tool_failure};
use image::{DynamicImage, ImageDecoder, ImageFormat, ImageReader, metadata::Orientation};
use serde_json::{Value, json};
use std::io::Cursor;

const READ_IMAGE_MAX_FILE_BYTES: u64 = 100 * 1024 * 1024;
const MAX_EDGE: u32 = 2048;
const MAX_KEPT_BYTES: usize = 3 * 1024 * 1024;
const MAX_PIXELS: u64 = 120_000_000;
const PATH_LIMIT: usize = 4_096;
const PNG_SIGNATURE: [u8; 8] = [0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a];

enum Fit {
    Unsupported,
    TooLarge,
    Fitted { data_url: String, width: u32, height: u32, source_width: u32, source_height: u32 },
}

fn data_url(mime: &str, bytes: &[u8]) -> String {
    format!("data:image/{mime};base64,{}", base64::engine::general_purpose::STANDARD.encode(bytes))
}

fn fit(file: &[u8]) -> Fit {
    let jpeg = file.len() >= 2 && file[0] == 0xff && file[1] == 0xd8;
    let png = file.len() >= 24 && file[..8] == PNG_SIGNATURE;
    if !jpeg && !png {
        return Fit::Unsupported;
    }
    let format = if jpeg { ImageFormat::Jpeg } else { ImageFormat::Png };
    let Ok((width, height)) = ImageReader::with_format(Cursor::new(file), format).into_dimensions() else {
        return Fit::Unsupported;
    };
    let pixels = u64::from(width) * u64::from(height);
    if pixels > MAX_PIXELS {
        return Fit::TooLarge;
    }
    if pixels == 0 {
        return Fit::Unsupported;
    }
    let Ok(mut decoder) = ImageReader::with_format(Cursor::new(file), format).into_decoder() else {
        return Fit::Unsupported;
    };
    let orientation = if jpeg { decoder.orientation().unwrap_or(Orientation::NoTransforms) } else { Orientation::NoTransforms };
    let turned = matches!(
        orientation,
        Orientation::Rotate90 | Orientation::Rotate270 | Orientation::Rotate90FlipH | Orientation::Rotate270FlipH
    );
    let (source_width, source_height) = if turned { (height, width) } else { (width, height) };
    if width.max(height) <= MAX_EDGE && file.len() <= MAX_KEPT_BYTES && orientation == Orientation::NoTransforms {
        let mime = if jpeg { "jpeg" } else { "png" };
        return Fit::Fitted { data_url: data_url(mime, file), width, height, source_width, source_height };
    }
    let Ok(source) = DynamicImage::from_decoder(decoder) else {
        return Fit::Unsupported;
    };
    let scale = (f64::from(MAX_EDGE) / f64::from(width.max(height))).min(1.0);
    let mut fitted = if scale < 1.0 {
        let w = ((f64::from(width) * scale).round() as u32).max(1);
        let h = ((f64::from(height) * scale).round() as u32).max(1);
        source.resize_exact(w, h, image::imageops::FilterType::Triangle)
    } else {
        source
    };
    fitted.apply_orientation(orientation);
    let encode = |format: ImageFormat, image: &DynamicImage| -> Option<Vec<u8>> {
        let mut out = Cursor::new(Vec::new());
        image.write_to(&mut out, format).ok().map(|()| out.into_inner())
    };
    let png_bytes = if png { encode(ImageFormat::Png, &fitted).filter(|bytes| bytes.len() <= MAX_KEPT_BYTES) } else { None };
    let (mime, bytes) = match png_bytes {
        Some(bytes) => ("png", bytes),
        None => {
            let rgb = DynamicImage::ImageRgb8(fitted.to_rgb8());
            let mut out = Cursor::new(Vec::new());
            let encoder = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, 85);
            if rgb.write_with_encoder(encoder).is_err() {
                return Fit::Unsupported;
            }
            ("jpeg", out.into_inner())
        }
    };
    Fit::Fitted { data_url: data_url(mime, &bytes), width: fitted.width(), height: fitted.height(), source_width, source_height }
}

/// `fitImageForAgent` for a picture in a message: its type and its data in base64. None for another file.
pub(crate) fn fitted_picture(file: &[u8]) -> Option<(String, String)> {
    let Fit::Fitted { data_url, .. } = fit(file) else { return None };
    let (mime, data) = data_url.strip_prefix("data:")?.split_once(";base64,")?;
    Some((mime.to_string(), data.to_string()))
}

fn read_opened(mut file: std::fs::File) -> Result<Vec<u8>, String> {
    let size = file.metadata().map_err(|error| error.to_string())?.len();
    if size == 0 {
        return Err("The image file is empty. Ask the user to attach the image again.".into());
    }
    if size > READ_IMAGE_MAX_FILE_BYTES {
        return Err(format!("The image file is larger than {} MB.", READ_IMAGE_MAX_FILE_BYTES / 1024 / 1024));
    }
    let mut bytes = Vec::new();
    std::io::Read::read_to_end(&mut file, &mut bytes).map_err(|error| error.to_string())?;
    Ok(bytes)
}

fn read_file(env: &HostEnv, sender: &str, path: &str) -> Result<Vec<u8>, String> {
    if env.host().member_of_agent(sender).is_some() {
        let source = super::attachments::open_sources(env.host(), sender, &[path.to_string()])?.remove(0);
        return read_opened(source.file);
    }
    let agent = env.host().store().map_err(|error| error.message)?.get(sender).map(Value::Object).unwrap_or(Value::Null);
    let workspace = crate::engine_routes::workspace::agent_working_directory(env.host(), &agent);
    let candidate = match workspace.as_str() {
        Some(root) if !std::path::Path::new(path).is_absolute() => std::path::Path::new(root).join(path),
        _ => std::path::PathBuf::from(path),
    };
    let unreadable = |reason: &str| format!("Upload files must exist, be regular files, and be readable by CodeBot. Reason: {reason}.");
    let resolved = std::fs::canonicalize(&candidate).map_err(|_| unreadable("the file does not exist"))?;
    let metadata = std::fs::metadata(&resolved).map_err(|_| unreadable("the file is not readable"))?;
    if !metadata.is_file() {
        return Err(unreadable("the path is not a regular file"));
    }
    super::limits::readable(env.host(), sender, &resolved.display().to_string())?;
    if metadata.len() == 0 {
        return Err("The image file is empty. Ask the user to attach the image again.".into());
    }
    if metadata.len() > READ_IMAGE_MAX_FILE_BYTES {
        return Err(format!("The image file is larger than {} MB.", READ_IMAGE_MAX_FILE_BYTES / 1024 / 1024));
    }
    std::fs::read(&resolved).map_err(|_| unreadable("the file is not readable"))
}

pub async fn handle(env: &HostEnv, params: &Value, sender: &str) -> Res<Value> {
    let args = params.get("arguments").unwrap_or(&Value::Null);
    let path = match args.as_object() {
        Some(object) if object.keys().all(|key| key == "path") => match object.get("path").and_then(Value::as_str) {
            Some(path) if !path.is_empty() && path.encode_utf16().count() <= PATH_LIMIT => path.to_string(),
            _ => return Ok(tool_failure("path: an absolute path, or a path in your workspace, is required. Correct the arguments and retry.")),
        },
        _ => return Ok(tool_failure("read_image takes only: path. Correct the arguments and retry.")),
    };
    let bytes = match read_file(env, sender, &path) {
        Ok(bytes) => bytes,
        Err(message) => return Err(ToolError::Failed(message)),
    };
    let fitted = tokio::task::spawn_blocking(move || fit(&bytes)).await.map_err(|error| ToolError::Failed(error.to_string()))?;
    match fitted {
        Fit::Unsupported => Ok(tool_failure("CodeBot can open only PNG and JPEG images. Make a PNG or JPEG copy first.")),
        Fit::TooLarge => Ok(tool_failure("The image has too many pixels. Make a smaller copy first, such as 4000 pixels wide.")),
        Fit::Fitted { data_url, width, height, source_width, source_height } => {
            let size = json!({ "width": width, "height": height, "sourceWidth": source_width, "sourceHeight": source_height });
            Ok(json!({
                "success": true,
                "contentItems": [
                    { "type": "inputText", "text": size.to_string() },
                    { "type": "inputImage", "imageUrl": data_url },
                ],
            }))
        }
    }
}
