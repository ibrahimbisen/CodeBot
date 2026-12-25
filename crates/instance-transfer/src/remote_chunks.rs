//! The transfer of a file to and from a joined server in parts (`src/main/remote-instance-transfer-chunks.ts`):
//! the server needs the `instance-transfer-chunks-v1` capability. Each part has its SHA-256 and is sent again up
//! to 3 times (1, 2 and 4 seconds apart) unless the server refused it; the whole file has its SHA-256 as well.
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use codebot_app_catalog::agent_text::text;
use codebot_app_catalog::error::{ChannelError, Outcome};
use codebot_app_services::servers::{RemoteRequestInit, RemoteServers};
use codebot_app_services::ServiceError;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

pub const CHUNKS_CAPABILITY: &str = "instance-transfer-chunks-v1";
/// `INSTANCE_TRANSFER_CHUNK_BYTES`.
pub const CHUNK_BYTES: u64 = 8 * 1024 * 1024;
/// `INSTANCE_TRANSFER_REMOTE_BYTES`: the most that one part may be.
const PART_MAX: u64 = 100 * 1024 * 1024;
/// `INSTANCE_TRANSFER_LIMITS.archiveBytes`.
pub(crate) const ARCHIVE_BYTES: u64 = 2 * 1024 * 1024 * 1024 - 1;
const PART_RETRIES: u32 = 3;
const TIMEOUT_MS: u64 = 10 * 60_000 + 30_000;
const PARTS: usize = 256;

pub mod routes {
    pub const UPLOAD_BEGIN: &str = "/v1/instance-transfer-chunks/upload/begin";
    pub const UPLOAD_FINISH: &str = "/v1/instance-transfer-chunks/upload/finish";
    pub const EXPORT_BEGIN: &str = "/v1/instance-transfer-chunks/export/begin";
    pub const EXPORT_DONE: &str = "/v1/instance-transfer-chunks/export/done";
    pub const FULL_COPY_EXPORT_BEGIN: &str = "/v1/instance-transfer-full-copy/export/begin";
}

fn plain(message: impl Into<String>) -> ChannelError {
    ChannelError::plain(message)
}

fn service(error: ServiceError) -> ChannelError {
    ChannelError { message: error.message, reference: error.reference }
}

fn invalid_part() -> ChannelError {
    plain(text("error.import.transferPartInvalid"))
}

fn protocol_error() -> String {
    "Invalid instance transfer parts.".to_owned()
}

fn is_count(value: &Value) -> bool {
    value.as_u64().is_some_and(|number| number <= (1 << 53) - 1)
}

fn is_digest(value: &Value) -> bool {
    value.as_str().is_some_and(|text| text.len() == 64 && text.bytes().all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f')))
}

fn is_part_size(value: &Value) -> bool {
    value.as_u64().is_some_and(|number| number > 0 && number <= PART_MAX)
}

fn decode_upload_state(value: &Value) -> Result<Value, String> {
    let ok = value["uploadId"].is_string() && is_part_size(&value["chunkBytes"]) && value["received"].as_array().is_some_and(|list| list.iter().all(is_count));
    if ok { Ok(value.clone()) } else { Err(protocol_error()) }
}

fn decode_export_state(value: &Value) -> Result<Value, String> {
    let ok = value["exportId"].is_string()
        && is_count(&value["size"])
        && is_digest(&value["sha256"])
        && is_part_size(&value["chunkBytes"])
        && value["chunks"].as_array().is_some_and(|list| list.len() <= PARTS && list.iter().all(is_digest))
        && value["warnings"].as_array().is_some_and(|list| list.iter().all(Value::is_string));
    if ok { Ok(value.clone()) } else { Err(protocol_error()) }
}

pub(crate) fn decode_preview(value: &Value) -> Result<Value, String> {
    let ok = value["token"].is_string() && value["agents"].is_array();
    if ok { Ok(crate::remote::without_pictures(value.clone())) } else { Err("Invalid transfer preview.".to_owned()) }
}

pub fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes).iter().map(|byte| format!("{byte:02x}")).collect()
}

/// `isRefusal(error)`: the server answered that it will not take the part (a `RemoteProtocolError`, reference
/// `code/<protocol code>`, or a `RemoteRequestError` with a 4xx status other than 408 and 429, reference
/// `http/<status>[/<code>]`: `errorReference` in `packages/user-errors`), so another try would get the same answer.
fn is_refusal(error: &ServiceError) -> bool {
    let Some(reference) = error.reference.as_deref() else { return false };
    if let Some(code) = reference.strip_prefix("code/") {
        return matches!(code, "client_update_required" | "host_update_required" | "protocol_error" | "server_safe_mode");
    }
    reference
        .strip_prefix("http/")
        .and_then(|rest| rest.split('/').next())
        .and_then(|status| status.parse::<u16>().ok())
        .is_some_and(|status| (400..500).contains(&status) && status != 408 && status != 429)
}

/// `retryPart`: the call again after 1, 2 and 4 seconds, as long as the failure is not a refusal. `part` is called
/// for each try.
async fn retry_part<T, F, Fut>(mut part: F) -> Outcome<T>
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = Result<T, ChannelError>>,
{
    let mut delay = Duration::from_secs(1);
    for attempt in 0..=PART_RETRIES {
        match part().await {
            Ok(value) => return Ok(value),
            Err(error) if attempt == PART_RETRIES || is_refusal_text(&error) => return Err(error),
            Err(_) => {
                tokio::time::sleep(delay).await;
                delay *= 2;
            }
        }
    }
    unreachable!("the loop returns on its last try")
}

/// A refusal travels in the reference of the channel error.
fn is_refusal_text(error: &ChannelError) -> bool {
    is_refusal(&ServiceError { message: error.message.clone(), reference: error.reference.clone() })
}

pub(crate) async fn blocking<T: Send + 'static>(work: impl FnOnce() -> std::io::Result<T> + Send + 'static) -> Outcome<T> {
    tokio::task::spawn_blocking(work).await.map_err(|error| plain(error.to_string()))?.map_err(|error| plain(error.to_string()))
}

pub(crate) fn hash_file(path: &Path) -> std::io::Result<String> {
    let mut file = std::fs::File::open(path)?;
    let mut hash = Sha256::new();
    let mut buffer = vec![0u8; 1024 * 1024];
    loop {
        let read = file.read(&mut buffer)?;
        if read == 0 {
            return Ok(hash.finalize().iter().map(|byte| format!("{byte:02x}")).collect());
        }
        hash.update(&buffer[..read]);
    }
}

pub(crate) fn read_at(path: &Path, position: u64, length: u64) -> std::io::Result<Vec<u8>> {
    let mut file = std::fs::File::open(path)?;
    file.seek(SeekFrom::Start(position))?;
    let mut bytes = vec![0u8; length as usize];
    file.read_exact(&mut bytes)?;
    Ok(bytes)
}

/// `onProgress(sent, total)` of `uploadTransferInParts`.
pub type UploadProgress = Arc<dyn Fn(u64, u64) + Send + Sync>;

/// `PROGRESS_INTERVAL_MS`.
const PROGRESS_INTERVAL: Duration = Duration::from_millis(200);

struct ReporterState {
    reported: Option<u64>,
    reported_at: Option<Instant>,
}

/// `progressReporter(size, report)`: a count is reported when it is above the last one reported and 200 ms have
/// passed since that report (`force` skips the wait); the count is capped at the size.
#[derive(Clone)]
struct ProgressReporter {
    size: u64,
    report: Option<UploadProgress>,
    state: Arc<Mutex<ReporterState>>,
}

impl ProgressReporter {
    fn new(size: u64, report: Option<UploadProgress>) -> Self {
        Self { size, report, state: Arc::new(Mutex::new(ReporterState { reported: None, reported_at: None })) }
    }

    fn call(&self, sent: u64, force: bool) {
        let Some(report) = &self.report else { return };
        {
            let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            if state.reported.is_some_and(|last| sent <= last) {
                return;
            }
            let now = Instant::now();
            if !force && state.reported_at.is_some_and(|at| now.duration_since(at) < PROGRESS_INTERVAL) {
                return;
            }
            state.reported = Some(sent);
            state.reported_at = Some(now);
        }
        report(sent.min(self.size), self.size);
    }
}

/// `uploadTransferInParts(remote, serverId, path)`: the preview of the staged file.
pub async fn upload_in_parts(servers: &dyn RemoteServers, server_id: &str, path: &Path) -> Outcome<Value> {
    upload_in_parts_with_progress(servers, server_id, path, None).await
}

/// `uploadTransferInParts(remote, serverId, path, onProgress)`.
pub async fn upload_in_parts_with_progress(
    servers: &dyn RemoteServers,
    server_id: &str,
    path: &Path,
    on_progress: Option<UploadProgress>,
) -> Outcome<Value> {
    let info = std::fs::metadata(path).map_err(|error| plain(error.to_string()))?;
    if !info.is_file() || info.len() == 0 {
        return Err(plain(text("error.import.chooseZip")));
    }
    if info.len() > ARCHIVE_BYTES {
        return Err(plain(text("error.import.transferTooLarge")));
    }
    let size = info.len();
    let target: PathBuf = path.to_owned();
    let sha256 = blocking({
        let target = target.clone();
        move || hash_file(&target)
    })
    .await?;
    let begin = RemoteRequestInit { timeout_ms: Some(TIMEOUT_MS), ..RemoteRequestInit::post(json!({ "size": size, "sha256": sha256 })) };
    let upload = servers.request_decoded(server_id, routes::UPLOAD_BEGIN, begin, decode_upload_state).await.map_err(service)?;
    let upload_id = upload["uploadId"].as_str().unwrap_or_default().to_owned();
    let chunk = upload["chunkBytes"].as_u64().unwrap_or(CHUNK_BYTES);
    let received: Vec<u64> = upload["received"].as_array().into_iter().flatten().filter_map(Value::as_u64).collect();
    let report = ProgressReporter::new(size, on_progress);
    let part_length = |index: u64| chunk.min(size - index * chunk);
    let mut done: u64 = received.iter().filter(|index| **index * chunk < size).map(|index| part_length(*index)).sum();
    report.call(done, true);
    let mut index = 0u64;
    while index * chunk < size {
        if !received.contains(&index) {
            let (position, length) = (index * chunk, chunk.min(size - index * chunk));
            let bytes = blocking({
                let target = target.clone();
                move || read_at(&target, position, length)
            })
            .await?;
            let part = json!({ "uploadId": upload_id, "index": index, "sha256": sha256_hex(&bytes) });
            let before = done;
            let length = bytes.len() as u64;
            retry_part(|| async {
                let part_report = report.clone();
                let on_part: Box<dyn Fn(u64) + Send + Sync> = Box::new(move |sent| part_report.call(before + sent.min(length), false));
                servers.send_instance_transfer_part(server_id, part.clone(), bytes.clone(), Some(on_part)).await.map_err(service)
            })
            .await?;
            done += length;
            report.call(done, true);
        }
        index += 1;
    }
    let finish = RemoteRequestInit { timeout_ms: Some(TIMEOUT_MS), ..RemoteRequestInit::post(json!({ "uploadId": upload_id })) };
    servers.request_decoded(server_id, routes::UPLOAD_FINISH, finish, decode_preview).await.map_err(service)
}

/// `fullCopyExportBody(input)`.
pub fn full_copy_export_body(input: &Value) -> Value {
    let history = input["includeHistory"] == Value::Bool(true);
    let messages = input.get("includeChannelMessages").and_then(Value::as_bool).unwrap_or(history);
    json!({
        "agentIds": input["agentIds"], "includeFiles": input["includeFiles"], "includeSettings": input["includeSettings"],
        "includeHistory": history, "includeChannelMessages": messages,
        "includeServerPreferences": input["includeServerPreferences"] == Value::Bool(true),
    })
}

fn write_part_at(file: &mut std::fs::File, position: u64, bytes: &[u8]) -> std::io::Result<()> {
    file.seek(SeekFrom::Start(position))?;
    file.write_all(bytes)
}

/// `downloadTransferInParts(remote, serverId, input, destination, fullCopy)`: the warnings of the export. The file
/// is built as `<destination>.part` (new, 0600 on unix) and renamed when every part and the whole file match.
pub async fn download_in_parts(
    servers: &dyn RemoteServers,
    server_id: &str,
    input: &Value,
    destination: &Path,
    full_copy: bool,
) -> Outcome<Vec<String>> {
    let (route, body) = if full_copy {
        (routes::FULL_COPY_EXPORT_BEGIN, full_copy_export_body(input))
    } else {
        (routes::EXPORT_BEGIN, input.clone())
    };
    let begin = RemoteRequestInit { timeout_ms: Some(TIMEOUT_MS), ..RemoteRequestInit::post(body) };
    let file = servers.request_decoded(server_id, route, begin, decode_export_state).await.map_err(service)?;
    let export_id = file["exportId"].as_str().unwrap_or_default().to_owned();
    let result = download_parts(servers, server_id, &file, destination).await;
    let done = RemoteRequestInit::post(json!({ "exportId": export_id }));
    let _ = servers.request_decoded(server_id, routes::EXPORT_DONE, done, |_| Ok(Value::Null)).await;
    result?;
    Ok(file["warnings"].as_array().into_iter().flatten().filter_map(Value::as_str).map(str::to_owned).collect())
}

async fn download_parts(servers: &dyn RemoteServers, server_id: &str, file: &Value, destination: &Path) -> Outcome<()> {
    let part_path = PathBuf::from(format!("{}.part", destination.display()));
    let result = write_parts(servers, server_id, file, &part_path).await;
    match result {
        Ok(()) => {
            let (from, to) = (part_path.clone(), destination.to_owned());
            let renamed = blocking(move || std::fs::rename(&from, &to)).await;
            if renamed.is_err() {
                let _ = std::fs::remove_file(&part_path);
            }
            renamed
        }
        Err(error) => {
            let _ = std::fs::remove_file(&part_path);
            Err(error)
        }
    }
}

async fn write_parts(servers: &dyn RemoteServers, server_id: &str, file: &Value, part_path: &Path) -> Outcome<()> {
    let (size, chunk) = (file["size"].as_u64().unwrap_or_default(), file["chunkBytes"].as_u64().unwrap_or(CHUNK_BYTES));
    let export_id = file["exportId"].as_str().unwrap_or_default();
    let created = part_path.to_owned();
    let mut output = blocking(move || {
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        options.open(created)
    })
    .await?;
    let mut whole = Sha256::new();
    for (index, expected) in file["chunks"].as_array().into_iter().flatten().enumerate() {
        let index = index as u64;
        let length = chunk.min(size.saturating_sub(index * chunk));
        let expected = expected.as_str().unwrap_or_default();
        let bytes = retry_part(|| async {
            let bytes = servers.read_instance_transfer_part(server_id, export_id, index as u32).await.map_err(service)?;
            if bytes.len() as u64 == length && sha256_hex(&bytes) == expected { Ok(bytes) } else { Err(invalid_part()) }
        })
        .await?;
        whole.update(&bytes);
        output = blocking(move || write_part_at(&mut output, index * chunk, &bytes).map(|()| output)).await?;
    }
    let digest: String = whole.finalize().iter().map(|byte| format!("{byte:02x}")).collect();
    if digest != file["sha256"].as_str().unwrap_or_default() {
        return Err(invalid_part());
    }
    Ok(())
}
