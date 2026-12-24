//! Big files that the page holds as bytes (`agent:import-attachments` and `agent:import-attachment-data` over
//! [`THRESHOLD_BYTES`]: pasted files, and files of the composer's file picker) in the shell.
//!
//! Every app call goes to the in-process core as one JSON frame of at most `codebot_bridge::protocol::MAX_FRAME_BYTES`
//! (16 MiB), and the bytes of a file travel in it as base64 (a third larger). So a file of about 12 MiB or more failed
//! with "The frame is ... bytes, over the 16777216 byte limit." The shim (`web/src/electron-shim.ts`) sends such an
//! import to the command `attachment_import_data` (`main.rs`) instead: the files' bytes, one after the other, as the raw
//! body of the request, and the list of the files (name, MIME type, size) with the server and the request id (for the
//! progress of an upload) in the header [`FILES_HEADER`] (percent-encoded JSON). The shell writes each file into a new
//! private folder of its own ([`stage`]), asks the core for `agent:import-attachments` with those paths (the core copies
//! each file into its draft folder, or uploads it to the server), and removes the folder again.
//!
//! The renderer gives nothing here that it could not give before: bytes, a name and a MIME type, as in
//! `agent:import-attachment-data`, under the same limits. It never names a path: the paths are the shell's own, made
//! here, and only the shell passes them to the core (the renderer's own `agent:import-attachments` still takes only
//! the file ids of its drops, W-17).
use std::borrow::Cow;
use std::path::{Path, PathBuf};

use serde_json::Value;
use tauri::http::HeaderMap;
use tauri::ipc::InvokeBody;

/// An app channel whose big imports come this way; its checks (server scope) are the ones of this command.
pub const CHANNEL: &str = "agent:import-attachment-data";
/// The core method that imports files by path.
pub const IMPORT_METHOD: &str = "agent:import-attachments";
/// The files and the server, percent-encoded JSON: `{"serverId", "files": [{"name", "mimeType", "size"}], "requestId"}`
/// (`requestId` only when the import has one).
pub const FILES_HEADER: &str = "x-codebot-import";
/// The shim uses this command when the files hold more than this many bytes together (well below the frame limit with
/// base64 and JSON around it); smaller imports stay one app call as before.
pub const THRESHOLD_BYTES: usize = 8 * 1024 * 1024;
/// `INPUT_LIMITS.attachments`.
pub const MAX_FILES: usize = 10;
/// `ATTACHMENT_LIMITS.fileBytes` and `.totalBytes`.
pub const MAX_FILE_BYTES: usize = 100 * 1024 * 1024;
pub const MAX_TOTAL_BYTES: usize = 250 * 1024 * 1024;
/// The name and MIME type limits of `parseAttachmentData` (UTF-16 units).
const MAX_NAME: usize = 255;
const MAX_MIME: usize = 255;
/// `INPUT_LIMITS.identifier`.
const MAX_REQUEST_ID: usize = 128;
/// The longest staged file name in bytes (file systems allow 255); the extension is kept.
const MAX_NAME_BYTES: usize = 200;
/// The answer to a request that breaks a rule (the words of `parseAttachmentData`).
pub const INVALID: &str = "Invalid attachment data.";

/// One file of a checked request.
#[derive(Debug, PartialEq, Eq)]
pub struct File<'a> {
    pub name: String,
    pub bytes: Cow<'a, [u8]>,
}

/// A checked request: the server and the files with their bytes (those of the request itself, no copy).
#[derive(Debug, PartialEq, Eq)]
pub struct Import<'a> {
    pub server_id: String,
    pub request_id: Option<String>,
    pub files: Vec<File<'a>>,
}

fn utf16_len(text: &str) -> usize {
    text.encode_utf16().count()
}

/// Reads and checks an `attachment_import_data` request.
pub fn parse<'a>(headers: &HeaderMap, body: &'a InvokeBody) -> Result<Import<'a>, String> {
    let header = headers
        .get(FILES_HEADER)
        .and_then(|value| value.to_str().ok())
        .and_then(|encoded| percent_encoding::percent_decode_str(encoded).decode_utf8().ok())
        .ok_or(INVALID)?;
    let list: Value = serde_json::from_str(&header).map_err(|_| INVALID)?;
    let server_id = list.get("serverId").and_then(Value::as_str).filter(|id| !id.is_empty()).ok_or(INVALID)?;
    let request_id = match list.get("requestId") {
        None => None,
        Some(id) => Some(id.as_str().filter(|id| !id.is_empty() && utf16_len(id) <= MAX_REQUEST_ID).ok_or(INVALID)?.to_owned()),
    };
    let files = list.get("files").and_then(Value::as_array).filter(|files| (1..=MAX_FILES).contains(&files.len()));
    let files = files.ok_or(INVALID)?;
    let bytes: Cow<'a, [u8]> = match body {
        InvokeBody::Raw(bytes) if bytes.len() <= MAX_TOTAL_BYTES => Cow::Borrowed(bytes.as_slice()),
        // Tauri's fallback IPC (`postMessage`, when the page cannot use the `ipc:` protocol) sends the bytes as a JSON
        // array of numbers (as for `velm_save_file`).
        InvokeBody::Json(Value::Array(items)) if items.len() <= MAX_TOTAL_BYTES => Cow::Owned(
            items
                .iter()
                .map(|item| item.as_u64().and_then(|n| u8::try_from(n).ok()))
                .collect::<Option<Vec<u8>>>()
                .ok_or(INVALID)?,
        ),
        _ => return Err(INVALID.into()),
    };
    let mut parsed = Vec::with_capacity(files.len());
    let mut offset = 0usize;
    for file in files {
        let name = file.get("name").and_then(Value::as_str).filter(|name| utf16_len(name) <= MAX_NAME).ok_or(INVALID)?;
        file.get("mimeType").and_then(Value::as_str).filter(|mime| utf16_len(mime) <= MAX_MIME).ok_or(INVALID)?;
        let size = file
            .get("size")
            .and_then(Value::as_u64)
            .and_then(|size| usize::try_from(size).ok())
            .filter(|size| *size <= MAX_FILE_BYTES)
            .ok_or(INVALID)?;
        let end = offset.checked_add(size).filter(|end| *end <= bytes.len()).ok_or(INVALID)?;
        let slice = match &bytes {
            Cow::Borrowed(all) => Cow::Borrowed(&all[offset..end]),
            Cow::Owned(all) => Cow::Owned(all[offset..end].to_vec()),
        };
        parsed.push(File { name: name.to_owned(), bytes: slice });
        offset = end;
    }
    if offset != bytes.len() {
        return Err(INVALID.into());
    }
    Ok(Import { server_id: server_id.to_owned(), request_id, files: parsed })
}

/// The name a staged file gets: the page's name as one plain file name (no folder, no control character, not `.` or
/// `..`), at most [`MAX_NAME_BYTES`] bytes with its extension kept; an empty name is `pasted-image.png` as in the core.
pub fn staged_name(name: &str) -> String {
    let cleaned: String = name
        .chars()
        .map(|c| if c == '/' || c == '\\' || c == ':' || c.is_control() { '_' } else { c })
        .collect();
    let cleaned = cleaned.trim();
    let cleaned = match cleaned {
        "" => "pasted-image.png",
        "." | ".." => "attachment",
        other => other,
    };
    if cleaned.len() <= MAX_NAME_BYTES {
        return cleaned.to_owned();
    }
    let extension = Path::new(cleaned)
        .extension()
        .and_then(|extension| extension.to_str())
        .filter(|extension| extension.len() < 20)
        .map(|extension| format!(".{extension}"))
        .unwrap_or_default();
    let mut stem = String::new();
    for c in cleaned[..cleaned.len() - extension.len()].chars() {
        if stem.len() + c.len_utf8() + extension.len() > MAX_NAME_BYTES {
            break;
        }
        stem.push(c);
    }
    format!("{stem}{extension}")
}

/// The staged files of one import, removed when dropped.
pub struct Staged {
    folder: PathBuf,
    pub paths: Vec<String>,
}

impl Drop for Staged {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.folder);
    }
}

/// Writes the files into a new private folder under `root` (one folder per file, so equal names stay apart). The
/// folder and the files are the user's only (0700, 0600) and new (`create_new`): nothing that was there is followed
/// or replaced.
pub fn stage(root: &Path, files: &[File<'_>]) -> std::io::Result<Staged> {
    create_private_dir(root, true)?;
    let folder = root.join(uuid::Uuid::new_v4().to_string());
    create_private_dir(&folder, false)?;
    let mut staged = Staged { folder: folder.clone(), paths: Vec::with_capacity(files.len()) };
    for (index, file) in files.iter().enumerate() {
        let directory = folder.join(index.to_string());
        create_private_dir(&directory, false)?;
        let path = directory.join(staged_name(&file.name));
        write_new(&path, &file.bytes)?;
        staged.paths.push(path.to_string_lossy().into_owned());
    }
    Ok(staged)
}

fn create_private_dir(path: &Path, existing: bool) -> std::io::Result<()> {
    let mut builder = std::fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    match builder.create(path) {
        Err(error) if existing && error.kind() == std::io::ErrorKind::AlreadyExists && path.is_dir() => Ok(()),
        other => other,
    }
}

fn write_new(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(path)?;
    file.write_all(bytes)?;
    file.flush()
}

/// The params of the core's `agent:import-attachments` for the staged files.
pub fn import_params(server_id: &str, request_id: Option<&str>, staged: &Staged) -> Value {
    let mut payload = serde_json::json!({ "paths": staged.paths, "data": [] });
    if let Some(id) = request_id {
        payload["requestId"] = id.into();
    }
    serde_json::json!({ "serverId": server_id, "payload": payload })
}

#[cfg(test)]
mod tests {
    use super::*;
    use tauri::http::HeaderValue;

    fn headers(list: &Value) -> HeaderMap {
        let encoded =
            percent_encoding::utf8_percent_encode(&list.to_string(), percent_encoding::NON_ALPHANUMERIC).to_string();
        let mut headers = HeaderMap::new();
        headers.insert(FILES_HEADER, HeaderValue::from_str(&encoded).unwrap());
        headers
    }

    #[test]
    fn the_body_is_split_into_the_listed_files() {
        let list = serde_json::json!({ "serverId": "local", "files": [
            { "name": "image.png", "mimeType": "image/png", "size": 3 },
            { "name": "b.png", "mimeType": "image/png", "size": 2 },
        ]});
        let body = InvokeBody::Raw(b"abcde".to_vec());
        let import = parse(&headers(&list), &body).unwrap();
        assert_eq!(import.server_id, "local");
        assert_eq!(import.request_id, None);
        assert_eq!(import.files.len(), 2);
        assert_eq!((import.files[0].name.as_str(), &*import.files[0].bytes), ("image.png", b"abc".as_slice()));
        assert_eq!(&*import.files[1].bytes, b"de".as_slice());
    }

    #[test]
    fn the_request_id_of_an_import_is_kept_for_its_progress() {
        let files = serde_json::json!([{ "name": "a.png", "mimeType": "image/png", "size": 3 }]);
        let body = InvokeBody::Raw(b"abc".to_vec());
        let id = |id: Value| parse(&headers(&serde_json::json!({ "serverId": "s1", "files": files, "requestId": id })), &body).map(|import| import.request_id);
        assert_eq!(id("import-1".into()), Ok(Some("import-1".into())));
        assert_eq!(id("".into()), Err(INVALID.into()));
        assert_eq!(id(7.into()), Err(INVALID.into()));
        assert_eq!(id("a".repeat(MAX_REQUEST_ID + 1).into()), Err(INVALID.into()));
    }

    #[test]
    fn a_request_that_breaks_a_rule_is_refused() {
        let file = |size: u64| serde_json::json!({ "name": "a.png", "mimeType": "image/png", "size": size });
        let body = InvokeBody::Raw(b"abc".to_vec());
        let refused = |list: Value, body: &InvokeBody| parse(&headers(&list), body).unwrap_err();
        // Sizes that do not add up to the body, either way.
        assert_eq!(refused(serde_json::json!({ "serverId": "local", "files": [file(2)] }), &body), INVALID);
        assert_eq!(refused(serde_json::json!({ "serverId": "local", "files": [file(4)] }), &body), INVALID);
        // No server, no files, too many files, a JSON body that is not bytes.
        assert_eq!(refused(serde_json::json!({ "files": [file(3)] }), &body), INVALID);
        assert_eq!(refused(serde_json::json!({ "serverId": "local", "files": [] }), &body), INVALID);
        let many: Vec<Value> = (0..=MAX_FILES).map(|_| file(0)).collect();
        assert_eq!(refused(serde_json::json!({ "serverId": "local", "files": many }), &InvokeBody::Raw(Vec::new())), INVALID);
        let json = InvokeBody::Json(serde_json::json!([97, 98, 300]));
        assert_eq!(refused(serde_json::json!({ "serverId": "local", "files": [file(3)] }), &json), INVALID);
        let fallback = InvokeBody::Json(serde_json::json!([97, 98, 99]));
        let list = serde_json::json!({ "serverId": "local", "files": [file(3)] });
        assert_eq!(&*parse(&headers(&list), &fallback).unwrap().files[0].bytes, b"abc".as_slice());
        // A file over the limit, a name over the limit, no header at all.
        let big = serde_json::json!({ "serverId": "local", "files": [file(MAX_FILE_BYTES as u64 + 1)] });
        assert_eq!(refused(big, &body), INVALID);
        let long = serde_json::json!({ "serverId": "local", "files": [
            { "name": "a".repeat(MAX_NAME + 1), "mimeType": "image/png", "size": 3 }] });
        assert_eq!(refused(long, &body), INVALID);
        assert_eq!(parse(&HeaderMap::new(), &body).unwrap_err(), INVALID);
    }

    #[test]
    fn staged_names_are_plain_file_names() {
        assert_eq!(staged_name("image.png"), "image.png");
        assert_eq!(staged_name(""), "pasted-image.png");
        assert_eq!(staged_name("../../etc/passwd"), ".._.._etc_passwd");
        assert_eq!(staged_name(".."), "attachment");
        assert_eq!(staged_name("a\u{0}b/c\\d:e.png"), "a_b_c_d_e.png");
        let long = format!("{}.png", "é".repeat(300));
        let staged = staged_name(&long);
        assert!(staged.len() <= MAX_NAME_BYTES && staged.ends_with(".png"), "{staged}");
    }

    #[test]
    fn files_are_staged_privately_and_removed_after_the_import() {
        let root = tempfile::tempdir().unwrap();
        let files =
            vec![File { name: "image.png".into(), bytes: Cow::Owned(vec![1, 2, 3]) }, File { name: "image.png".into(), bytes: Cow::Owned(vec![4]) }];
        let staged = stage(root.path(), &files).unwrap();
        assert_eq!(staged.paths.len(), 2);
        assert_ne!(staged.paths[0], staged.paths[1]);
        assert_eq!(std::fs::read(&staged.paths[0]).unwrap(), vec![1, 2, 3]);
        assert_eq!(std::fs::read(&staged.paths[1]).unwrap(), vec![4]);
        for path in &staged.paths {
            assert!(Path::new(path).starts_with(root.path()));
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                assert_eq!(std::fs::metadata(path).unwrap().permissions().mode() & 0o777, 0o600);
            }
        }
        let params = import_params("local", None, &staged);
        assert_eq!(params, serde_json::json!({ "serverId": "local", "payload": { "paths": staged.paths, "data": [] } }));
        assert_eq!(import_params("s1", Some("import-1"), &staged)["payload"]["requestId"], "import-1");
        let first = PathBuf::from(&staged.paths[0]);
        drop(staged);
        assert!(!first.exists());
        assert_eq!(std::fs::read_dir(root.path()).unwrap().count(), 0);
    }
}
