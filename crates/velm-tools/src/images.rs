//! Pictures for image items: from a web address, a file, base64 bytes, or a picture Velm already holds. Named by the
//! BLAKE3 of the bytes, as Velm names every picture (velmd checks the name on upload), and sized like a pasted one
//! (`vellum_project::picture::fitted`: natural size, long edge capped at 1200).

use std::io::{Cursor, Read};
use std::path::Path;
use std::time::{Duration, Instant};

use base64::Engine;

use crate::answer::{Failure, Outcome};
use crate::args::Obj;
use crate::velmd::{MAX_BLOB, Velmd};

/// The fields that name a picture; a spec gives exactly one.
pub const SOURCE_FIELDS: &[&str] = &["url", "path", "data", "asset_id"];
/// `vellum_project::picture::MAX_PLACED_PICTURE`.
const MAX_PLACED: f64 = 1200.0;
/// `vellum_project::picture::FALLBACK_SIZE`.
const FALLBACK: (f64, f64) = (480.0, 360.0);
const FORMATS: &str = "PNG, JPEG, GIF, WebP or BMP";

/// The most pictures one call can bring.
pub const MAX_PICTURES: usize = 20;
/// The most picture bytes one call can hold, all pictures together.
pub const MAX_CALL_BYTES: usize = 256 << 20;
/// The time all downloads of one call share.
pub const DOWNLOAD_TIME: Duration = Duration::from_secs(120);
/// The longest one download may take, within [`DOWNLOAD_TIME`].
const ONE_DOWNLOAD: Duration = Duration::from_secs(90);

/// What the pictures of one call may still use: how many, how many bytes, and how much download time. Keeps one call
/// from holding the agent's turn for long or filling the memory.
#[derive(Debug)]
pub struct Budget {
    deadline: Instant,
    bytes: usize,
}

impl Budget {
    /// Refuses a call with more than [`MAX_PICTURES`] pictures, before anything is downloaded.
    pub fn new(pictures: usize, field: &str) -> Outcome<Self> {
        if pictures > MAX_PICTURES {
            return Err(Failure::new(format!(
                "{field}: {pictures} pictures is more than one call can bring ({MAX_PICTURES}). Add the rest in another call."
            )));
        }
        Ok(Self { deadline: Instant::now() + DOWNLOAD_TIME, bytes: 0 })
    }

    /// Loads one picture of the call (see [`load`]).
    pub fn load(&mut self, source: &Source, velmd: &Velmd, field: &str) -> Outcome<Picture> {
        let left = self.deadline.saturating_duration_since(Instant::now());
        if left < Duration::from_secs(1) {
            return Err(Failure::new(format!(
                "{field} was not loaded: the pictures of one call must arrive within {} seconds in all. Add fewer pictures in each call.",
                DOWNLOAD_TIME.as_secs()
            )));
        }
        let (picture, size) = load_within(source, velmd, field, left.min(ONE_DOWNLOAD))?;
        self.bytes += size;
        if self.bytes > MAX_CALL_BYTES {
            return Err(Failure::new(format!(
                "{field}: the pictures of this call are larger than {} MB together. Add fewer or smaller pictures in each call.",
                MAX_CALL_BYTES >> 20
            )));
        }
        Ok(picture)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Source {
    Url(String),
    Path(String),
    Data(Vec<u8>),
    Asset(String),
}

/// A picture ready to be placed: its Velm name, its bytes when the server may not have them yet, and its size.
#[derive(Debug, Clone)]
pub struct Picture {
    pub asset_id: String,
    pub bytes: Option<Vec<u8>>,
    /// The size it is placed at when the spec gives none.
    pub fitted: (f64, f64),
    /// Its own pixel size.
    pub pixels: (u32, u32),
}

/// The one source a spec names, or `None` when it names none.
pub fn source(spec: &Obj<'_>) -> Outcome<Option<Source>> {
    let given: Vec<&str> = SOURCE_FIELDS.iter().copied().filter(|key| spec.has(key)).collect();
    if given.len() > 1 {
        return Err(Failure::new(format!(
            "{}: give one of url, path, data or asset_id, not {}.",
            spec.path(),
            given.join(" and ")
        )));
    }
    let Some(key) = given.first() else { return Ok(None) };
    let text = spec.req_str(key)?.trim();
    let field = spec.path_of(key);
    Ok(Some(match *key {
        "url" => {
            let lower = text.to_ascii_lowercase();
            if !(lower.starts_with("https://") || lower.starts_with("http://")) || text.len() > 8192 {
                return Err(Failure::new(format!("{field} must be an http or https address.")));
            }
            Source::Url(text.to_owned())
        }
        "path" => {
            if !Path::new(text).is_absolute() {
                return Err(Failure::new(format!("{field} must be an absolute path.")));
            }
            Source::Path(text.to_owned())
        }
        "data" => Source::Data(decode_base64(text).ok_or_else(|| {
            Failure::new(format!("{field} must be the picture's bytes in base64, or a data: URL."))
        })?),
        _ => {
            let hash = text.to_ascii_lowercase();
            if hash.len() != 64 || !hash.bytes().all(|b| b.is_ascii_hexdigit()) {
                return Err(Failure::new(format!(
                    "{field} must be a picture's 64-character name, as velm_read_board reports it."
                )));
            }
            Source::Asset(hash)
        }
    }))
}

fn decode_base64(text: &str) -> Option<Vec<u8>> {
    let payload = match text.strip_prefix("data:") {
        Some(rest) => {
            let (meta, data) = rest.split_once(',')?;
            if !meta.ends_with(";base64") {
                return None;
            }
            data
        }
        None => text,
    };
    let compact: String = payload.chars().filter(|c| !c.is_ascii_whitespace()).collect();
    if compact.is_empty() || compact.len() > MAX_BLOB / 3 * 4 + 4 {
        return None;
    }
    use base64::engine::general_purpose::{STANDARD, STANDARD_NO_PAD, URL_SAFE, URL_SAFE_NO_PAD};
    [STANDARD, STANDARD_NO_PAD, URL_SAFE, URL_SAFE_NO_PAD].iter().find_map(|engine| engine.decode(&compact).ok())
}

/// The pixel size of a picture both Velm front ends can draw.
pub fn measure(bytes: &[u8], what: &str) -> Outcome<(u32, u32)> {
    let reader = image::ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .map_err(|_| Failure::new(format!("{what} is not a picture Velm can show ({FORMATS}).")))?;
    match reader.format() {
        Some(
            image::ImageFormat::Png
            | image::ImageFormat::Jpeg
            | image::ImageFormat::Gif
            | image::ImageFormat::WebP
            | image::ImageFormat::Bmp,
        ) => {}
        _ => return Err(Failure::new(format!("{what} is not a picture Velm can show ({FORMATS})."))),
    }
    reader
        .into_dimensions()
        .map_err(|e| Failure::new(format!("{what} could not be read as a picture: {e}.")))
}

/// `vellum_project::picture::fitted`.
pub fn fitted(width: f64, height: f64) -> (f64, f64) {
    let (width, height) =
        if width.is_finite() && height.is_finite() && width >= 1.0 && height >= 1.0 { (width, height) } else { FALLBACK };
    let scale = (MAX_PLACED / width.max(height)).min(1.0);
    ((width * scale).max(1.0), (height * scale).max(1.0))
}

fn fetch_url(url: &str, field: &str, time: Duration) -> Outcome<Vec<u8>> {
    let config = ureq::Agent::config_builder()
        .http_status_as_error(false)
        .tls_config(codebot_tls::for_ureq())
        .max_redirects(5)
        .timeout_connect(Some(time.min(Duration::from_secs(15))))
        .timeout_global(Some(time))
        .user_agent("CodeBot")
        .build();
    let agent = ureq::Agent::new_with_config(config);
    let mut response = agent
        .get(url)
        .call()
        .map_err(|e| Failure::new(format!("{field} could not be downloaded: {e}.")))?;
    let status = response.status().as_u16();
    if !(200..300).contains(&status) {
        return Err(Failure::new(format!("{field} could not be downloaded: the site answered HTTP {status}.")));
    }
    let mut bytes = Vec::new();
    response
        .body_mut()
        .as_reader()
        .take(MAX_BLOB as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| Failure::new(format!("{field} could not be downloaded: {e}.")))?;
    if bytes.len() > MAX_BLOB {
        return Err(Failure::new(format!("{field} is larger than {} MB, which is Velm's limit for one picture.", MAX_BLOB >> 20)));
    }
    Ok(bytes)
}

fn read_file(path: &str, field: &str) -> Outcome<Vec<u8>> {
    let meta = std::fs::metadata(path).map_err(|e| Failure::new(format!("{field}: {path} cannot be read ({e}).")))?;
    if !meta.is_file() {
        return Err(Failure::new(format!("{field}: {path} is not a file.")));
    }
    if meta.len() > MAX_BLOB as u64 {
        return Err(Failure::new(format!("{field}: {path} is larger than {} MB, which is Velm's limit for one picture.", MAX_BLOB >> 20)));
    }
    std::fs::read(path).map_err(|e| Failure::new(format!("{field}: {path} cannot be read ({e}).")))
}

/// The picture a source names, and its size in bytes. Downloads or reads it; for a picture Velm already holds, asks
/// velmd for it. A download may take `time` at most.
fn load_within(source: &Source, velmd: &Velmd, field: &str, time: Duration) -> Outcome<(Picture, usize)> {
    let (bytes, keep) = match source {
        Source::Url(url) => (fetch_url(url, field, time)?, true),
        Source::Path(path) => (read_file(path, field)?, true),
        Source::Data(bytes) => (bytes.clone(), true),
        Source::Asset(hash) => {
            let bytes = velmd.blob(hash).map_err(|error| match error.status() {
                Some(404) => Failure::new(format!("{field}: Velm holds no picture named {hash}.")),
                _ => error.into_failure(),
            })?;
            (bytes, false)
        }
    };
    if bytes.is_empty() {
        return Err(Failure::new(format!("{field} is empty.")));
    }
    if bytes.len() > MAX_BLOB {
        return Err(Failure::new(format!("{field} is larger than {} MB, which is Velm's limit for one picture.", MAX_BLOB >> 20)));
    }
    let pixels = measure(&bytes, field)?;
    let asset_id = blake3::hash(&bytes).to_hex().to_string();
    let size = bytes.len();
    let fitted = fitted(f64::from(pixels.0), f64::from(pixels.1));
    Ok((Picture { asset_id, fitted, pixels, bytes: keep.then_some(bytes) }, size))
}

/// Sends every picture velmd does not hold yet. Idempotent on the server, so a retried call costs nothing.
pub fn upload(velmd: &Velmd, pictures: &[&Picture]) -> Outcome<()> {
    let names: Vec<String> = pictures.iter().filter(|p| p.bytes.is_some()).map(|p| p.asset_id.clone()).collect();
    if names.is_empty() {
        return Ok(());
    }
    let missing = velmd.missing_blobs(&names).map_err(|e| e.into_failure())?;
    for picture in pictures {
        let Some(bytes) = &picture.bytes else { continue };
        if missing.contains(&picture.asset_id) {
            velmd.put_blob(&picture.asset_id, bytes).map_err(|error| match error.status() {
                Some(400) => Failure::new(format!("Velm refused a picture: {}.", error_reason(&error))),
                Some(413) => Failure::new(format!("Velm refused a picture larger than {} MB.", MAX_BLOB >> 20)),
                _ => error.into_failure(),
            })?;
        }
    }
    Ok(())
}

fn error_reason(error: &crate::velmd::CallError) -> String {
    match error {
        crate::velmd::CallError::Refused(refused) => refused.reason.clone(),
        crate::velmd::CallError::Unreachable(reason) => reason.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// A 3 × 2 PNG.
    fn png() -> Vec<u8> {
        let mut bytes = Vec::new();
        image::RgbaImage::new(3, 2).write_to(&mut Cursor::new(&mut bytes), image::ImageFormat::Png).unwrap();
        bytes
    }

    #[test]
    fn one_call_brings_twenty_pictures_at_most() {
        assert!(Budget::new(MAX_PICTURES, "items").is_ok());
        let error = Budget::new(MAX_PICTURES + 1, "items").unwrap_err();
        assert!(error.message.contains("21 pictures is more than one call can bring (20)"), "{}", error.message);
    }

    #[test]
    fn a_spec_names_one_source() {
        let both = json!({ "url": "https://x.test/a.png", "path": "/a.png" });
        assert!(source(&Obj::at(&both, "items[0]").unwrap()).unwrap_err().message.contains("not url and path"));
        let relative = json!({ "path": "a.png" });
        assert!(source(&Obj::at(&relative, "items[0]").unwrap()).is_err());
        let ftp = json!({ "url": "ftp://x.test/a.png" });
        assert!(source(&Obj::at(&ftp, "items[0]").unwrap()).is_err());
        let none = json!({});
        assert_eq!(source(&Obj::at(&none, "items[0]").unwrap()).unwrap(), None);
    }

    #[test]
    fn base64_and_data_urls_decode_and_measure() {
        let bytes = png();
        let plain = base64::engine::general_purpose::STANDARD.encode(&bytes);
        for text in [plain.clone(), format!("data:image/png;base64,{plain}")] {
            let spec = json!({ "data": text });
            let Some(Source::Data(decoded)) = source(&Obj::at(&spec, "items[0]").unwrap()).unwrap() else {
                panic!("no data");
            };
            assert_eq!(decoded, bytes);
            assert_eq!(measure(&decoded, "items[0].data").unwrap(), (3, 2));
        }
        assert!(measure(b"<svg/>", "items[0].data").unwrap_err().message.contains("not a picture Velm can show"));
    }

    #[test]
    fn a_big_picture_is_fitted_like_a_pasted_one() {
        assert_eq!(fitted(800.0, 600.0), (800.0, 600.0));
        let (w, h) = fitted(5120.0, 2880.0);
        assert!((w - 1200.0).abs() < 1e-9 && (w / h - 5120.0 / 2880.0).abs() < 1e-9);
        assert_eq!(fitted(0.0, 0.0), FALLBACK);
    }

    #[test]
    fn a_file_is_read_and_named_by_its_hash() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("p.png");
        std::fs::write(&path, png()).unwrap();
        let velmd = Velmd::new(&crate::endpoint::Endpoint::new("http://127.0.0.1:9", None));
        let mut budget = Budget::new(1, "items").unwrap();
        let picture = budget.load(&Source::Path(path.display().to_string()), &velmd, "items[0].path").unwrap();
        assert_eq!(picture.asset_id, blake3::hash(&png()).to_hex().to_string());
        assert_eq!(picture.pixels, (3, 2));
        assert!(picture.bytes.is_some());
    }
}
