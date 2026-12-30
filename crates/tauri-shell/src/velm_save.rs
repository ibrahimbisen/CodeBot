//! `velm:save-file` in the shell: Velm's exports (PNG, SVG, PDF, CSV and board backups) saved by the app, because
//! WKWebView (wry 0.58) cancels the page's own `<a download>` (QA-2 in `velm/docs/embed/qa-velm.md`).
//!
//! The Velm tab says `files: "host"` in `velm:init`. Velm then posts `velm:save-file {id, name, mime, bytes}`, the
//! renderer calls `window.codebot.velm.saveFile({name, mime, bytes})` (`IPC_ENDPOINTS.velm.saveFile`), and the shim
//! (`web/src/electron-shim.ts`) sends the bytes as the raw body of the command `velm_save_file` (`main.rs`), with the
//! name (percent-encoded) and the MIME type in the headers [`NAME_HEADER`] and [`MIME_HEADER`]. The answer is
//! `{saved}`; a failed write is an error in Node's words, as in the Electron app ([`node_error`]).
//!
//! Where the bytes go: only to the path the user picks in the save panel. The page's name is only the panel's
//! suggestion (in the Downloads folder) and can hold no folder; a cancel writes nothing (`{saved: false}`). The file
//! is written whole ([`write_whole`]). Like every `velm:*` call only the main window may save
//! ([`crate::velm::check_caller`]), and only while Velm is on ([`require_velm`]). The Electron app has the same rules
//! (`src/main/velm-save-file.ts`, and `isVelmSaveFileInput` in `packages/contracts/src/ipc-velm.ts`).
use std::borrow::Cow;
use std::future::Future;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use codebot_velm_host::{Problem, Snapshot};
use serde_json::Value;
use tauri::http::HeaderMap;
use tauri::ipc::InvokeBody;

use crate::dialogs::{FileRequest, Filter};

/// The app channel (`IPC_ENDPOINTS.velm.saveFile`); the main-window rule of `velm:*` applies to it.
pub const CHANNEL: &str = "velm:save-file";
/// The file name, percent-encoded (`encodeURIComponent`).
pub const NAME_HEADER: &str = "x-velm-name";
/// The MIME type, `type/subtype` without parameters.
pub const MIME_HEADER: &str = "x-velm-mime";
/// `VELM_LIMITS.saveFileName`, in UTF-16 units like JavaScript's `length`.
pub const MAX_NAME: usize = 200;
/// `VELM_LIMITS.saveFileMime`.
pub const MAX_MIME: usize = 127;
/// `VELM_LIMITS.saveFileBytes`: Velm's own limit (`MAX_SAVE_BYTES` in its `web/embed.js`).
pub const MAX_BYTES: usize = 512 * 1024 * 1024;
/// The answer to a request that breaks a rule (the same words as `parseVelmSaveFile` in `src/main/ipc/velm-inputs.ts`).
pub const INVALID: &str = "Velm file to save is invalid.";

/// English texts of the i18n catalog (`packages/i18n/src/messages/en/dialog.ts`), the only catalog there is. A test
/// compares them.
pub mod text {
    pub const TITLE: &str = "Save the Velm export";
    pub const PNG: &str = "PNG image";
    pub const PDF: &str = "PDF document";
    pub const SVG: &str = "SVG image";
    pub const CSV: &str = "CSV files";
    pub const VELM: &str = "Velm board backup";
}

/// A checked request: the name the panel suggests and the bytes, those of the request itself when they came as a raw
/// body (no copy). The MIME type is checked and then not needed: the name's extension picks the panel's filter, as in
/// the Electron app.
#[derive(Debug, PartialEq, Eq)]
pub struct SaveFile<'a> {
    pub name: String,
    pub bytes: Cow<'a, [u8]>,
}

/// Saves only while Velm is on and supported on this system; otherwise the host's own words.
pub fn require_velm(snapshot: &Snapshot) -> Result<(), String> {
    match (snapshot.enabled, snapshot.supported) {
        (true, true) => Ok(()),
        (false, _) => Err(Problem::disabled().message),
        (true, false) => Err(Problem::unsupported(&snapshot.os).message),
    }
}

/// The characters JavaScript's `trim` removes (Unicode white space and the byte order mark).
fn js_space(c: char) -> bool {
    c.is_whitespace() || c == '\u{feff}'
}

/// `CON`, `nul.txt`, `COM1.png`: a file Windows cannot make (`/^(?:con|prn|aux|nul|com[1-9]|lpt[1-9])(?:\.|$)/i`).
fn windows_device_name(name: &str) -> bool {
    let stem = name.split('.').next().unwrap_or(name).to_ascii_lowercase();
    match stem.as_bytes() {
        b"con" | b"prn" | b"aux" | b"nul" => true,
        [b'c', b'o', b'm', digit] | [b'l', b'p', b't', digit] => (b'1'..=b'9').contains(digit),
        _ => false,
    }
}

/// `isVelmSaveFileName`: a name a save panel may offer. No folder (`/`, `\`), none of `:*?"<>|`, no control
/// character, no space at either end, not a dot file and no dot at the end, not a Windows device name, 1 to
/// [`MAX_NAME`] UTF-16 units.
pub fn valid_name(name: &str) -> bool {
    let units = name.encode_utf16().count();
    (1..=MAX_NAME).contains(&units)
        && name.trim_matches(js_space) == name
        && !name.starts_with('.')
        && !name.ends_with('.')
        && !name.chars().any(|c| c < ' ' || ('\u{7f}'..='\u{9f}').contains(&c))
        && !name.contains(['/', '\\', ':', '*', '?', '"', '<', '>', '|'])
        && !windows_device_name(name)
}

/// The MIME rule of `isVelmSaveFileInput`: `type/subtype` in lower case, without parameters, at most [`MAX_MIME`] long
/// (`/^[a-z0-9][a-z0-9!#$&^_.+-]{0,62}\/[a-z0-9][a-z0-9!#$&^_.+-]{0,62}$/`).
pub fn valid_mime(mime: &str) -> bool {
    fn part(text: &str) -> bool {
        let lead = |b: &u8| b.is_ascii_lowercase() || b.is_ascii_digit();
        match text.as_bytes() {
            [first, rest @ ..] => {
                lead(first) && rest.len() <= 62 && rest.iter().all(|b| lead(b) || b"!#$&^_.+-".contains(b))
            }
            [] => false,
        }
    }
    mime.len() <= MAX_MIME && mime.split_once('/').is_some_and(|(kind, sub)| part(kind) && part(sub))
}

/// Reads and checks a `velm_save_file` request: the name and MIME type from the headers, the bytes from the raw body.
pub fn parse<'a>(headers: &HeaderMap, body: &'a InvokeBody) -> Result<SaveFile<'a>, String> {
    parse_with_limit(headers, body, MAX_BYTES)
}

fn parse_with_limit<'a>(headers: &HeaderMap, body: &'a InvokeBody, max_bytes: usize) -> Result<SaveFile<'a>, String> {
    let header = |name: &str| headers.get(name).and_then(|value| value.to_str().ok());
    let name = header(NAME_HEADER)
        .and_then(|encoded| percent_encoding::percent_decode_str(encoded).decode_utf8().ok())
        .filter(|name| valid_name(name))
        .ok_or(INVALID)?
        .into_owned();
    header(MIME_HEADER).filter(|mime| valid_mime(mime)).ok_or(INVALID)?;
    let bytes = match body {
        InvokeBody::Raw(bytes) if bytes.len() <= max_bytes => Cow::Borrowed(bytes.as_slice()),
        // Tauri's fallback IPC (`postMessage`, when the page cannot use the `ipc:` protocol) sends the bytes as a JSON
        // array of numbers.
        InvokeBody::Json(Value::Array(items)) if items.len() <= max_bytes => Cow::Owned(
            items
                .iter()
                .map(|item| item.as_u64().and_then(|n| u8::try_from(n).ok()))
                .collect::<Option<Vec<u8>>>()
                .ok_or(INVALID)?,
        ),
        _ => return Err(INVALID.into()),
    };
    Ok(SaveFile { name, bytes })
}

/// The save panel's filter for a file's extension (`FILTERS` in `src/main/velm-save-file.ts`).
fn filter_name(extension: &str) -> Option<&'static str> {
    match extension {
        "png" => Some(text::PNG),
        "pdf" => Some(text::PDF),
        "svg" => Some(text::SVG),
        "csv" => Some(text::CSV),
        "velm" => Some(text::VELM),
        _ => None,
    }
}

/// The save panel: it starts in `downloads` with the page's name, offers the filter of the name's type, and may make
/// folders. The macOS and Windows panels ask before they replace a file.
pub fn dialog_request(name: &str, downloads: Option<PathBuf>) -> FileRequest {
    let extension = Path::new(name).extension().and_then(|extension| extension.to_str()).map(str::to_ascii_lowercase);
    let filters = extension
        .and_then(|extension| {
            filter_name(&extension).map(|filter| Filter { name: filter.to_owned(), extensions: vec![extension] })
        })
        .into_iter()
        .collect();
    FileRequest {
        title: Some(text::TITLE.to_owned()),
        directory: downloads,
        file_name: Some(name.to_owned()),
        filters,
        create_directories: true,
        ..FileRequest::default()
    }
}

/// Shows the save panel through `choose` and writes the bytes with `write` to the path the user picked there, and
/// nowhere else. `Ok(false)` when the user cancels: then nothing is written.
pub async fn save<C, F>(
    file: &SaveFile<'_>,
    downloads: Option<PathBuf>,
    choose: C,
    write: impl FnOnce(&Path, &[u8]) -> io::Result<()>,
) -> Result<bool, String>
where
    C: FnOnce(FileRequest) -> F,
    F: Future<Output = Result<Option<PathBuf>, String>>,
{
    let Some(path) = choose(dialog_request(&file.name, downloads)).await? else {
        return Ok(false);
    };
    if !path.is_absolute() {
        return Err(format!("The save panel gave no full path: {}", path.display()));
    }
    write(&path, &file.bytes).map_err(|error| error.to_string())?;
    Ok(true)
}

/// Node's name and text of a system error (libuv's `uv_err_name` and `uv_strerror`): from the error number where it
/// means the same on every Unix, else from the error's kind. None for an error that did not come from the system.
fn errno(error: &io::Error) -> Option<(&'static str, &'static str)> {
    let number = error.raw_os_error()?;
    unix_errno(number).or_else(|| kind_errno(error.kind()))
}

/// The error numbers 1 to 34 are the same on Linux and macOS (except 11). EPERM and EACCES are both
/// `PermissionDenied`, so the number tells them apart (macOS gives EPERM for a folder that its privacy rules protect).
#[cfg(unix)]
fn unix_errno(number: i32) -> Option<(&'static str, &'static str)> {
    Some(match number {
        1 => ("EPERM", "operation not permitted"),
        2 => ("ENOENT", "no such file or directory"),
        4 => ("EINTR", "interrupted system call"),
        5 => ("EIO", "i/o error"),
        12 => ("ENOMEM", "not enough memory"),
        13 => ("EACCES", "permission denied"),
        16 => ("EBUSY", "resource busy or locked"),
        17 => ("EEXIST", "file already exists"),
        18 => ("EXDEV", "cross-device link not permitted"),
        20 => ("ENOTDIR", "not a directory"),
        21 => ("EISDIR", "illegal operation on a directory"),
        22 => ("EINVAL", "invalid argument"),
        23 => ("ENFILE", "file table overflow"),
        24 => ("EMFILE", "too many open files"),
        26 => ("ETXTBSY", "text file is busy"),
        27 => ("EFBIG", "file too large"),
        28 => ("ENOSPC", "no space left on device"),
        30 => ("EROFS", "read-only file system"),
        31 => ("EMLINK", "too many links"),
        _ => return None,
    })
}

#[cfg(not(unix))]
fn unix_errno(number: i32) -> Option<(&'static str, &'static str)> {
    codebot_bridge::files::windows_errno(number)
}

/// The kinds that the file calls of a save can give (Windows errors, and Unix numbers that differ between systems).
fn kind_errno(kind: io::ErrorKind) -> Option<(&'static str, &'static str)> {
    use io::ErrorKind as Kind;
    Some(match kind {
        Kind::PermissionDenied => ("EACCES", "permission denied"),
        Kind::NotFound => ("ENOENT", "no such file or directory"),
        Kind::AlreadyExists => ("EEXIST", "file already exists"),
        Kind::StorageFull => ("ENOSPC", "no space left on device"),
        Kind::ReadOnlyFilesystem => ("EROFS", "read-only file system"),
        Kind::IsADirectory => ("EISDIR", "illegal operation on a directory"),
        Kind::NotADirectory => ("ENOTDIR", "not a directory"),
        Kind::DirectoryNotEmpty => ("ENOTEMPTY", "directory not empty"),
        Kind::ResourceBusy => ("EBUSY", "resource busy or locked"),
        Kind::QuotaExceeded => ("EDQUOT", "disk quota exceeded"),
        Kind::FileTooLarge => ("EFBIG", "file too large"),
        Kind::InvalidFilename => ("ENAMETOOLONG", "name too long"),
        Kind::CrossesDevices => ("EXDEV", "cross-device link not permitted"),
        Kind::ExecutableFileBusy => ("ETXTBSY", "text file is busy"),
        Kind::TooManyLinks => ("EMLINK", "too many links"),
        Kind::Interrupted => ("EINTR", "interrupted system call"),
        Kind::OutOfMemory => ("ENOMEM", "not enough memory"),
        _ => return None,
    })
}

/// A failed file call in Node's words (`uvException`, what `writeFile` and `rename` of the Electron app reject with):
/// the errno name and its text, the call, then the path and the target, for example `EACCES: permission denied, open
/// '/Users/a/Downloads/.velm-export-1-0.part'`. The renderer reads the name (`errnoCode` of `@codebot/user-errors`)
/// and shows the app's own sentence for it. An error that did not come from the system keeps its text. The kind stays.
pub fn node_error(error: io::Error, call: &str, path: Option<&Path>, target: Option<&Path>) -> io::Error {
    let Some((name, text)) = errno(&error) else { return error };
    let mut message = format!("{name}: {text}, {call}");
    if let Some(path) = path {
        message.push_str(&format!(" '{}'", path.display()));
    }
    if let Some(target) = target {
        message.push_str(&format!(" -> '{}'", target.display()));
    }
    io::Error::new(error.kind(), message)
}

/// Writes `bytes` to `path` as a whole: first into a new hidden file in the same folder, then renamed over `path`. So
/// `path` never holds half a file: after a failure it is as before, and the hidden file is gone. The hidden file has a
/// short name of its own, whatever the length of the chosen one. Errors are in Node's words ([`node_error`]).
pub fn write_whole(path: &Path, bytes: &[u8]) -> io::Result<()> {
    write_whole_with(path, |file| file.write_all(bytes))
}

/// [`write_whole`] with the writing of the hidden file given by the caller (tests stop it half way).
fn write_whole_with(path: &Path, fill: impl FnOnce(&mut std::fs::File) -> io::Result<()>) -> io::Result<()> {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let folder = path
        .parent()
        .filter(|folder| !folder.as_os_str().is_empty())
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "the path has no folder"))?;
    let mut created = None;
    for _ in 0..64 {
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let partial = folder.join(format!(".velm-export-{}-{n}.part", std::process::id()));
        match std::fs::OpenOptions::new().write(true).create_new(true).open(&partial) {
            Ok(file) => {
                created = Some((partial, file));
                break;
            }
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(node_error(error, "open", Some(&partial), None)),
        }
    }
    let (partial, mut file) =
        created.ok_or_else(|| io::Error::new(io::ErrorKind::AlreadyExists, "no free name for the partial file"))?;
    let written = fill(&mut file)
        .map_err(|error| node_error(error, "write", None, None))
        .and_then(|()| file.sync_all().map_err(|error| node_error(error, "fsync", None, None)));
    drop(file);
    let result = written.and_then(|()| {
        std::fs::rename(&partial, path).map_err(|error| node_error(error, "rename", Some(&partial), Some(path)))
    });
    if result.is_err() {
        let _ = std::fs::remove_file(&partial);
    }
    result
}

/// [`write_whole`] from an async command. On a multi-thread runtime (Tauri's) it runs in `block_in_place`: the runtime
/// moves its other tasks off this thread meanwhile, and the bytes (up to 512 MiB) are written from the request itself,
/// not from a copy.
pub fn write_from_command(path: &Path, bytes: &[u8]) -> io::Result<()> {
    use tokio::runtime::{Handle, RuntimeFlavor};
    if Handle::try_current().is_ok_and(|handle| handle.runtime_flavor() == RuntimeFlavor::MultiThread) {
        tokio::task::block_in_place(|| write_whole(path, bytes))
    } else {
        write_whole(path, bytes)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use serde_json::json;
    use tauri::http::HeaderValue;

    use super::*;

    fn run<T>(future: impl Future<Output = T>) -> T {
        tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap().block_on(future)
    }

    fn headers(name: &str, mime: &str) -> HeaderMap {
        let mut headers = HeaderMap::new();
        headers.insert(NAME_HEADER, HeaderValue::from_str(name).unwrap());
        headers.insert(MIME_HEADER, HeaderValue::from_str(mime).unwrap());
        headers
    }

    fn snapshot(enabled: bool, supported: bool) -> Snapshot {
        Snapshot {
            state: codebot_velm_host::State::Stopped,
            enabled,
            supported,
            os: "linux".into(),
            connection: None,
            pid: None,
            restarts: 0,
            generation: 0,
            problem: None,
            binary: None,
            web: None,
            data_dir: None,
        }
    }

    fn file(name: &str, bytes: &'static [u8]) -> SaveFile<'static> {
        SaveFile { name: name.into(), bytes: Cow::Borrowed(bytes) }
    }

    fn entries(folder: &Path) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(folder)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    #[test]
    fn saves_need_velm_on_and_supported() {
        assert_eq!(require_velm(&snapshot(true, true)), Ok(()));
        assert_eq!(require_velm(&snapshot(false, true)).unwrap_err(), "Velm is off. Set CODEBOT_VELM=1 to turn it on.");
        assert_eq!(
            require_velm(&snapshot(false, false)).unwrap_err(),
            "Velm is off. Set CODEBOT_VELM=1 to turn it on."
        );
        assert_eq!(require_velm(&snapshot(true, false)).unwrap_err(), "Velm is not available on linux yet.");
    }

    #[test]
    fn names_follow_the_contract() {
        let longest = "x".repeat(MAX_NAME);
        let emoji = "😀".repeat(MAX_NAME / 2);
        for name in [
            "Plan.png",
            "Velm board.svg",
            "Plan – Q3 #2 (final).pdf",
            "Ångström 計画.velm",
            "CONSOLE.png",
            "com0.png",
            "com10.png",
            "lpt.txt",
            longest.as_str(),
            emoji.as_str(),
        ] {
            assert!(valid_name(name), "{name:?} must pass");
        }
        let too_long = format!("{longest}x");
        let emoji_too_long = format!("{emoji}x");
        for name in [
            "",
            " Plan.png",
            "Plan.png ",
            "\u{a0}Plan.png",
            "\u{feff}Plan.png",
            ".Plan.png",
            ".",
            "..",
            "Plan.",
            "a/b.png",
            "../b.png",
            "a\\b.png",
            "C:b.png",
            "a*b",
            "a?b",
            "a\"b",
            "a<b",
            "a>b",
            "a|b",
            "a\u{0}b",
            "a\nb",
            "a\u{1f}b",
            "a\u{7f}b",
            "a\u{85}b",
            "a\u{9f}b",
            "CON",
            "con.png",
            "Nul.txt",
            "aux",
            "prn.pdf",
            "COM1.svg",
            "lpt9",
            "con.png.png",
            too_long.as_str(),
            emoji_too_long.as_str(),
        ] {
            assert!(!valid_name(name), "{name:?} must be refused");
        }
    }

    #[test]
    fn mime_types_follow_the_contract() {
        let longest = format!("{}/{}", "a".repeat(63), "b".repeat(63));
        for mime in [
            "image/png",
            "image/svg+xml",
            "application/pdf",
            "text/csv",
            "application/vnd.velm-board+json",
            "application/octet-stream",
            longest.as_str(),
        ] {
            assert!(valid_mime(mime), "{mime:?} must pass");
        }
        let long_type = format!("{}/b", "a".repeat(64));
        let long_subtype = format!("a/{}", "b".repeat(64));
        for mime in [
            "",
            "image",
            "image/",
            "/png",
            "Image/PNG",
            "image/png; charset=utf-8",
            "image/png/x",
            "-image/png",
            "image/-png",
            "image/pngé",
            long_type.as_str(),
            long_subtype.as_str(),
        ] {
            assert!(!valid_mime(mime), "{mime:?} must be refused");
        }
    }

    #[test]
    fn a_request_is_read_from_the_raw_body_and_its_headers() {
        let raw = InvokeBody::Raw(vec![137, 80, 78, 71]);
        let file = parse(&headers("Plan%20%E2%80%93%20Q3%20%232.png", "image/png"), &raw).unwrap();
        assert_eq!(file.name, "Plan – Q3 #2.png");
        assert_eq!(&*file.bytes, [137, 80, 78, 71]);
        assert!(matches!(file.bytes, Cow::Borrowed(_)), "the raw body is not copied");

        // Tauri's fallback IPC sends the bytes as JSON numbers.
        let json_body = InvokeBody::Json(json!([0, 1, 255]));
        let file = parse(&headers("Plan.png", "image/png"), &json_body).unwrap();
        assert_eq!(&*file.bytes, [0, 1, 255]);
        assert!(parse(&headers("Plan.png", "image/png"), &InvokeBody::Raw(Vec::new())).is_ok(), "an empty file");

        for (name, mime) in [
            ("%2E%2E%2FPlan.png", "image/png"),
            ("folder%2FPlan.png", "image/png"),
            ("C%3A%5CPlan.png", "image/png"),
            ("%FF.png", "image/png"),
            ("%ED%A0%80.png", "image/png"),
            ("", "image/png"),
            ("CON", "image/png"),
            ("Plan.png", "image/png; x"),
            ("Plan.png", "IMAGE/PNG"),
        ] {
            assert_eq!(parse(&headers(name, mime), &raw).unwrap_err(), INVALID, "{name:?} {mime:?}");
        }
        let mut no_name = headers("Plan.png", "image/png");
        no_name.remove(NAME_HEADER);
        assert_eq!(parse(&no_name, &raw).unwrap_err(), INVALID);
        let mut no_mime = headers("Plan.png", "image/png");
        no_mime.remove(MIME_HEADER);
        assert_eq!(parse(&no_mime, &raw).unwrap_err(), INVALID);

        for body in
            [json!({}), json!(null), json!("iVBORw0KGgo="), json!([256]), json!([-1]), json!(["1"]), json!([1.5])]
        {
            let body = InvokeBody::Json(body);
            assert_eq!(parse(&headers("Plan.png", "image/png"), &body).unwrap_err(), INVALID, "{body:?}");
        }
        // The size limit, for both forms of the body.
        let ok = headers("Plan.png", "image/png");
        assert!(parse_with_limit(&ok, &InvokeBody::Raw(vec![0; 4]), 4).is_ok());
        assert_eq!(parse_with_limit(&ok, &InvokeBody::Raw(vec![0; 5]), 4).unwrap_err(), INVALID);
        assert_eq!(parse_with_limit(&ok, &InvokeBody::Json(json!([0, 0, 0, 0, 0])), 4).unwrap_err(), INVALID);
    }

    #[test]
    fn the_panel_suggests_the_name_in_downloads_with_the_filter_of_its_type() {
        let downloads = PathBuf::from("/Users/a/Downloads");
        let request = dialog_request("Plan.PNG", Some(downloads.clone()));
        assert_eq!(
            request,
            FileRequest {
                title: Some("Save the Velm export".into()),
                directory: Some(downloads.clone()),
                file_name: Some("Plan.PNG".into()),
                filters: vec![Filter { name: "PNG image".into(), extensions: vec!["png".into()] }],
                folders: false,
                multiple: false,
                create_directories: true,
            }
        );
        for (name, filter, extension) in [
            ("Plan.pdf", text::PDF, "pdf"),
            ("Plan.svg", text::SVG, "svg"),
            ("Cards.csv", text::CSV, "csv"),
            ("Plan.velm", text::VELM, "velm"),
        ] {
            let filters = dialog_request(name, None).filters;
            assert_eq!(filters, vec![Filter { name: filter.into(), extensions: vec![extension.into()] }], "{name}");
        }
        assert!(dialog_request("notes.txt", None).filters.is_empty());
        assert!(dialog_request("Velm export", None).filters.is_empty());
        assert_eq!(dialog_request("Plan.png", None).directory, None);
    }

    #[test]
    fn texts_match_the_english_catalog() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../packages/i18n/src/messages/en/dialog.ts");
        let catalog = std::fs::read_to_string(path).unwrap();
        for (key, value) in [
            ("dialog.saveVelmExport", text::TITLE),
            ("dialog.filter.pngImage", text::PNG),
            ("dialog.filter.pdfDocument", text::PDF),
            ("dialog.filter.svgImage", text::SVG),
            ("dialog.filter.csv", text::CSV),
            ("dialog.filter.velmBackup", text::VELM),
        ] {
            assert!(
                catalog.contains(&format!("\"{key}\": {}", serde_json::to_string(value).unwrap())),
                "{key} changed"
            );
        }
    }

    #[test]
    fn the_bytes_go_to_the_chosen_path_and_nowhere_else() {
        let downloads = tempfile::tempdir().unwrap();
        let chosen = tempfile::tempdir().unwrap();
        let target = chosen.path().join("My plan.png");
        let asked: Mutex<Option<FileRequest>> = Mutex::default();
        let saved = run(save(
            &file("Plan.png", b"\x89PNG"),
            Some(downloads.path().to_path_buf()),
            |request| {
                *asked.lock().unwrap() = Some(request);
                let target = target.clone();
                async move { Ok(Some(target)) }
            },
            write_whole,
        ));
        assert_eq!(saved, Ok(true));
        let asked = asked.lock().unwrap().take().unwrap();
        assert_eq!(asked.directory.as_deref(), Some(downloads.path()));
        assert_eq!(asked.file_name.as_deref(), Some("Plan.png"));
        assert_eq!(std::fs::read(&target).unwrap(), b"\x89PNG");
        assert_eq!(entries(chosen.path()), ["My plan.png"]);
        assert!(entries(downloads.path()).is_empty(), "the suggested folder stays untouched");
    }

    #[test]
    fn a_cancel_writes_nothing_and_errors_reach_the_caller() {
        let wrote = std::cell::Cell::new(false);
        let write = |_: &Path, _: &[u8]| {
            wrote.set(true);
            Ok(())
        };
        let cancelled = run(save(&file("Plan.png", b"x"), None, |_| async { Ok(None) }, write));
        assert_eq!(cancelled, Ok(false));
        assert!(!wrote.get());

        let relative =
            run(save(&file("Plan.png", b"x"), None, |_| async { Ok(Some(PathBuf::from("Plan.png"))) }, write));
        assert!(relative.unwrap_err().contains("no full path"));
        assert!(!wrote.get());

        let panel = run(save(
            &file("Plan.png", b"x"),
            None,
            |_| async { Err("The dialog closed without an answer.".to_owned()) },
            write,
        ));
        assert_eq!(panel, Err("The dialog closed without an answer.".to_owned()));
        assert!(!wrote.get());

        let folder = tempfile::tempdir().unwrap();
        let missing = folder.path().join("missing").join("Plan.png");
        let failed = run(save(&file("Plan.png", b"x"), None, |_| async move { Ok(Some(missing)) }, write_whole));
        assert!(failed.is_err());
        assert!(entries(folder.path()).is_empty());
    }

    #[test]
    fn a_file_is_replaced_whole_and_nothing_is_left_behind() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("Plan.svg");
        write_whole(&path, b"<svg>1</svg>").unwrap();
        write_whole(&path, b"<svg>2</svg>").unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"<svg>2</svg>");
        assert_eq!(entries(folder.path()), ["Plan.svg"]);

        // A folder in the way: the rename fails, the folder stays, and the partial file is removed.
        let taken = folder.path().join("Taken.svg");
        std::fs::create_dir(&taken).unwrap();
        std::fs::write(taken.join("inside.txt"), b"keep").unwrap();
        let in_the_way = write_whole(&taken, b"<svg/>").unwrap_err().to_string();
        #[cfg(unix)]
        {
            // POSIX `rename`: EISDIR when the target is a folder and the file is not.
            assert!(in_the_way.starts_with("EISDIR: illegal operation on a directory, rename '"), "{in_the_way}");
            assert!(in_the_way.ends_with(&format!("' -> '{}'", taken.display())), "{in_the_way}");
        }
        assert!(!in_the_way.is_empty());
        assert_eq!(std::fs::read(taken.join("inside.txt")).unwrap(), b"keep");
        assert_eq!(entries(folder.path()), ["Plan.svg", "Taken.svg"]);

        // A path without a folder is refused before anything is made.
        assert_eq!(write_whole(Path::new("Plan.svg"), b"x").unwrap_err().kind(), io::ErrorKind::InvalidInput);
        assert_eq!(write_whole(Path::new("/"), b"x").unwrap_err().kind(), io::ErrorKind::InvalidInput);
    }

    #[test]
    fn a_failed_write_keeps_the_old_file_and_leaves_no_half_file() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("Plan.png");
        std::fs::write(&path, b"old export").unwrap();
        // The disk fills up half way: Node's words, and the old file stays.
        #[cfg(unix)]
        const DISK_FULL: i32 = 28; // ENOSPC
        #[cfg(windows)]
        const DISK_FULL: i32 = 112; // ERROR_DISK_FULL
        let failed = write_whole_with(&path, |file| {
            file.write_all(b"half")?;
            Err(io::Error::from_raw_os_error(DISK_FULL))
        });
        let failed = failed.unwrap_err();
        assert_eq!(failed.to_string(), "ENOSPC: no space left on device, write");
        assert_eq!(failed.kind(), io::ErrorKind::StorageFull);
        assert_eq!(std::fs::read(&path).unwrap(), b"old export");
        assert_eq!(entries(folder.path()), ["Plan.png"]);
        // An error that did not come from the system keeps its text.
        let other = write_whole_with(&path, |_| Err(io::Error::other("The disk went away.")));
        assert_eq!(other.unwrap_err().to_string(), "The disk went away.");
        assert_eq!(entries(folder.path()), ["Plan.png"]);

        // The folder takes no new file: the save rejects with "EACCES: ..." (the renderer's file-permission sentence),
        // makes no file, and the old file stays.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(folder.path(), std::fs::Permissions::from_mode(0o555)).unwrap();
            let refused = run(save(&file("Plan.png", b"new"), None, |_| async { Ok(Some(path.clone())) }, write_whole));
            std::fs::set_permissions(folder.path(), std::fs::Permissions::from_mode(0o755)).unwrap();
            // Root may write anyway; everyone else gets the refusal.
            if let Err(error) = refused {
                let open = format!("EACCES: permission denied, open '{}/.velm-export-", folder.path().display());
                assert!(error.starts_with(&open), "{error}");
                assert!(error.ends_with(".part'"), "{error}");
                assert_eq!(std::fs::read(&path).unwrap(), b"old export");
            }
            assert_eq!(entries(folder.path()), ["Plan.png"]);
        }
    }

    #[test]
    fn system_errors_read_like_node() {
        let path = Path::new("/Users/a/Downloads/.velm-export-1-0.part");
        let target = Path::new("/Users/a/Downloads/Plan.png");
        let node = |error: io::Error, call: &str, target: Option<&Path>| node_error(error, call, Some(path), target);
        // Errors the renderer turns into its own sentences, and the rename form with its target.
        #[cfg(unix)]
        let (denied, missing, full) = (13, 2, 28);
        // ERROR_ACCESS_DENIED, ERROR_FILE_NOT_FOUND, ERROR_DISK_FULL.
        #[cfg(windows)]
        let (denied, missing, full) = (5, 2, 112);
        let denied = node(io::Error::from_raw_os_error(denied), "open", None);
        assert_eq!(denied.to_string(), format!("EACCES: permission denied, open '{}'", path.display()));
        assert_eq!(denied.kind(), io::ErrorKind::PermissionDenied);
        let missing = node(io::Error::from_raw_os_error(missing), "rename", Some(target));
        assert_eq!(
            missing.to_string(),
            format!("ENOENT: no such file or directory, rename '{}' -> '{}'", path.display(), target.display())
        );
        let full = node(io::Error::from_raw_os_error(full), "open", None).to_string();
        assert!(full.starts_with("ENOSPC: no space left on device, open '"), "{full}");
        #[cfg(unix)]
        {
            let read_only = node(io::Error::from_raw_os_error(30), "open", None).to_string();
            assert!(read_only.starts_with("EROFS: read-only file system, open '"), "{read_only}");
            // EPERM and EACCES are the same kind; the number tells them apart, as in Node.
            let not_permitted = node(io::Error::from_raw_os_error(1), "open", None).to_string();
            assert!(not_permitted.starts_with("EPERM: operation not permitted, open '"), "{not_permitted}");
        }
        // Errors that did not come from the system keep their text and kind.
        let own = node(io::Error::new(io::ErrorKind::InvalidInput, "the path has no folder"), "open", None);
        assert_eq!(own.to_string(), "the path has no folder");
        assert_eq!(own.kind(), io::ErrorKind::InvalidInput);
        // Every name starts the text the way the renderer's `errnoCode` reads it: `E` and capitals, then a colon.
        for number in 1..=34 {
            let text = node(io::Error::from_raw_os_error(number), "open", None).to_string();
            if let Some((name, _)) = text.split_once(": ")
                && name.len() > 1
                && name.starts_with('E')
                && name.bytes().all(|b| b.is_ascii_uppercase())
            {
                continue;
            }
            assert!(errno(&io::Error::from_raw_os_error(number)).is_none(), "{number}: {text}");
        }
    }

    #[test]
    fn the_five_export_formats_are_written_byte_for_byte() {
        let every_byte: Vec<u8> = (0..=255u8).cycle().take(3 * 256 + 7).collect();
        let png: Vec<u8> = [b"\x89PNG\r\n\x1a\n".as_slice(), every_byte.as_slice()].concat();
        let pdf: Vec<u8> =
            [b"%PDF-1.7\n%\xe2\xe3\xcf\xd3\n".as_slice(), every_byte.as_slice(), b"%%EOF\n".as_slice()].concat();
        let svg =
            "<svg xmlns=\"http://www.w3.org/2000/svg\"><text>Plan – Q3 計画 😀</text></svg>\n".as_bytes().to_vec();
        let csv = "id,title\r\n1,\"Plan, Q3\"\r\n2,Ångström\r\n".as_bytes().to_vec();
        let velm: Vec<u8> = [b"PK\x03\x04".as_slice(), every_byte.as_slice()].concat();
        let downloads = tempfile::tempdir().unwrap();
        let chosen = tempfile::tempdir().unwrap();
        for (name, mime, bytes, filter) in [
            ("Plan.png", "image/png", png, text::PNG),
            ("Plan.pdf", "application/pdf", pdf, text::PDF),
            ("Plan.svg", "image/svg+xml", svg, text::SVG),
            ("Cards.csv", "text/csv", csv, text::CSV),
            ("Plan.velm", "application/octet-stream", velm, text::VELM),
        ] {
            // The way the command gets them: headers and a raw body.
            let encoded: String =
                percent_encoding::utf8_percent_encode(name, percent_encoding::NON_ALPHANUMERIC).collect();
            let body = InvokeBody::Raw(bytes.clone());
            let file = parse(&headers(&encoded, mime), &body).unwrap();
            let target = chosen.path().join(name);
            let asked: Mutex<Option<FileRequest>> = Mutex::default();
            let saved = run(save(
                &file,
                Some(downloads.path().to_path_buf()),
                |request| {
                    *asked.lock().unwrap() = Some(request);
                    let target = target.clone();
                    async move { Ok(Some(target)) }
                },
                write_whole,
            ));
            assert_eq!(saved, Ok(true), "{name}");
            assert_eq!(std::fs::read(&target).unwrap(), bytes, "{name} is not the same byte for byte");
            let asked = asked.lock().unwrap().take().unwrap();
            assert_eq!(asked.filters.len(), 1, "{name}");
            assert_eq!(asked.filters[0].name, filter, "{name}");
        }
        assert_eq!(entries(chosen.path()), ["Cards.csv", "Plan.pdf", "Plan.png", "Plan.svg", "Plan.velm"]);
        assert!(entries(downloads.path()).is_empty());
    }

    #[test]
    fn the_command_writes_on_either_kind_of_runtime() {
        let folder = tempfile::tempdir().unwrap();
        let multi = folder.path().join("multi.csv");
        let runtime = tokio::runtime::Builder::new_multi_thread().worker_threads(1).enable_all().build().unwrap();
        let path = multi.clone();
        runtime.block_on(runtime.spawn(async move { write_from_command(&path, b"a,b") })).unwrap().unwrap();
        assert_eq!(std::fs::read(&multi).unwrap(), b"a,b");
        let single = folder.path().join("single.csv");
        run(async { write_from_command(&single, b"c,d") }).unwrap();
        assert_eq!(std::fs::read(&single).unwrap(), b"c,d");
        write_from_command(&folder.path().join("none.csv"), b"e,f").unwrap();
        assert_eq!(entries(folder.path()), ["multi.csv", "none.csv", "single.csv"]);
    }
}
