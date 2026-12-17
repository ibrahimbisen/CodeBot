//! Port of `src/main/attachment-previews.ts` without its folder of copies: the small copy of a picture that an app on
//! another computer shows in a chat. The app keeps the copies it got.
use std::io::Cursor;
use std::path::Path;

use image::codecs::jpeg::JpegEncoder;
use image::metadata::Orientation;
use image::{DynamicImage, ImageDecoder, ImageFormat, ImageReader};

/// `ATTACHMENT_PREVIEW_EDGE`.
const EDGE: u32 = 768;
/// `PREVIEW_SOURCE_BYTES`, `PREVIEW_SOURCE_PIXELS`.
const SOURCE_BYTES: u64 = 40 * 1024 * 1024;
const SOURCE_PIXELS: u64 = 40_000_000;
/// `SMALL_FILE_BYTES`: a picture of this size is its own preview.
const SMALL_FILE_BYTES: u64 = 256 * 1024;
const JPEG_QUALITY: u8 = 82;

/// `previewImage(bytes, edge)`: the small copy of a PNG or JPEG, when there is one that is smaller than the file.
fn small_copy(file: &[u8]) -> Option<(Vec<u8>, &'static str)> {
    let format = image::guess_format(file).ok().filter(|format| matches!(format, ImageFormat::Jpeg | ImageFormat::Png))?;
    let (width, height) = ImageReader::with_format(Cursor::new(file), format).into_dimensions().ok()?;
    let pixels = u64::from(width) * u64::from(height);
    if pixels == 0 || pixels > SOURCE_PIXELS {
        return None;
    }
    let mut decoder = ImageReader::with_format(Cursor::new(file), format).into_decoder().ok()?;
    let orientation = if format == ImageFormat::Jpeg { decoder.orientation().ok() } else { None };
    let source = DynamicImage::from_decoder(decoder).ok()?;
    let mut copy = if width.max(height) > EDGE { source.thumbnail(EDGE, EDGE) } else { source };
    copy.apply_orientation(orientation.unwrap_or(Orientation::NoTransforms));
    let clear = format == ImageFormat::Png && copy.color().has_alpha() && copy.to_rgba8().pixels().any(|pixel| pixel[3] < 255);
    let mut out = Cursor::new(Vec::new());
    let mime_type = if clear {
        copy.write_to(&mut out, ImageFormat::Png).ok()?;
        "image/png"
    } else {
        let encoder = JpegEncoder::new_with_quality(&mut out, JPEG_QUALITY);
        DynamicImage::ImageRgb8(copy.to_rgb8()).write_with_encoder(encoder).ok()?;
        "image/jpeg"
    };
    Some((out.into_inner(), mime_type)).filter(|(bytes, _)| bytes.len() < file.len())
}

/// The bytes and the type of the preview of a stored picture; `None` when a large file has no small copy. Blocks.
pub fn preview(path: &Path, mime_type: &str) -> Option<(Vec<u8>, String)> {
    let metadata = std::fs::metadata(path).ok().filter(|metadata| metadata.is_file() && metadata.len() <= SOURCE_BYTES)?;
    let file = std::fs::read(path).ok()?;
    let small = metadata.len() <= SMALL_FILE_BYTES;
    if small {
        return Some((file, mime_type.to_owned()));
    }
    small_copy(&file).map(|(bytes, mime_type)| (bytes, mime_type.to_owned()))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A PNG that does not get small: every pixel has another colour.
    fn noise(width: u32, height: u32, alpha: u8) -> Vec<u8> {
        let mut seed = 7_u32;
        let picture = image::RgbaImage::from_fn(width, height, |_, _| {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            let [a, b, c, _] = seed.to_be_bytes();
            image::Rgba([a, b, c, alpha])
        });
        let mut out = Cursor::new(Vec::new());
        picture.write_to(&mut out, ImageFormat::Png).expect("a PNG");
        out.into_inner()
    }

    #[test]
    fn a_large_picture_gets_a_small_copy_and_a_small_one_stays() {
        let folder = tempfile::tempdir().expect("a folder");
        let path = folder.path().join("picture.png");
        for (alpha, mime_type) in [(255, "image/jpeg"), (90, "image/png")] {
            let file = noise(1_200, 600, alpha);
            std::fs::write(&path, &file).expect("a file");
            let (bytes, kind) = preview(&path, "image/png").expect("a preview");
            let copy = image::load_from_memory(&bytes).expect("a picture");
            assert_eq!((kind.as_str(), copy.width(), copy.height()), (mime_type, 768, 384));
            assert!(bytes.len() < file.len());
        }
        let file = noise(20, 20, 255);
        std::fs::write(&path, &file).expect("a file");
        assert_eq!(preview(&path, "image/png"), Some((file, "image/png".to_owned())));
        std::fs::write(&path, vec![b'x'; 300 * 1024]).expect("a file");
        assert_eq!(preview(&path, "image/png"), None, "not a picture");
    }
}
