//! The transfer files of other computers (`src/main/instance-transfer-chunks.ts` and the uploads of
//! `src/main/instance-transfer-service.ts`): an owner or an admin sends one as a whole or in parts, or takes one from
//! here. A file belongs to one person. It goes away when its transfer ends, and when nobody uses it for 30 minutes.
use std::collections::BTreeSet;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use codebot_app_catalog::agent_text::text;
use codebot_app_catalog::error::{ChannelError, Outcome};
use codebot_app_catalog::import::archive::Limits;
use codebot_app_catalog::import::service::{bounded, free_bytes};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::time::Instant;

use crate::remote::{REMOTE_BYTES, private_directory, write_private};
use crate::remote_chunks::{ARCHIVE_BYTES, CHUNK_BYTES, blocking, hash_file, read_at, sha256_hex};
use crate::service::{InstanceTransfer, archive_limits};
use crate::ttl::IDLE_TTL_MS;

/// `FREE_SPACE_MARGIN_BYTES`: what stays free on the disk next to an upload.
const SPARE_BYTES: u64 = 256 * 1024 * 1024;

fn refused(key: &str) -> ChannelError {
    ChannelError::plain(text(key))
}

fn closed() -> ChannelError {
    refused("error.import.transferPartsClosed")
}

fn invalid_part() -> ChannelError {
    refused("error.import.transferPartInvalid")
}

/// `REMOTE_ARCHIVE`: the limits of a file that comes or goes as a whole.
fn whole_limits() -> Limits {
    let too_large = text("error.import.transferRemoteTooLarge");
    Limits { bytes: Some((REMOTE_BYTES, too_large.clone())), expanded_too_large: too_large, ..archive_limits() }
}

fn part_count(size: u64) -> u64 {
    size.div_ceil(CHUNK_BYTES)
}

fn part_length(size: u64, index: u64) -> u64 {
    CHUNK_BYTES.min(size - index * CHUNK_BYTES)
}

fn end_of_use() -> Instant {
    Instant::now() + Duration::from_millis(IDLE_TTL_MS)
}

/// `hashParts(path, size)`: the size of the file, its digest and the digest of each part.
fn hash_parts(path: &Path) -> std::io::Result<(u64, String, Vec<String>)> {
    let file = std::fs::File::open(path)?;
    let (mut size, mut whole, mut parts) = (0, Sha256::new(), Vec::new());
    loop {
        let mut part = Vec::new();
        (&file).take(CHUNK_BYTES).read_to_end(&mut part)?;
        if part.is_empty() {
            return Ok((size, whole.finalize().iter().map(|byte| format!("{byte:02x}")).collect(), parts));
        }
        size += part.len() as u64;
        whole.update(&part);
        parts.push(sha256_hex(&part));
    }
}

/// A file in the folder of the uploads. It goes away with this value.
struct OwnFile {
    path: PathBuf,
    left: bool,
}

impl OwnFile {
    fn new(folder: &Path) -> Self {
        Self { path: folder.join(format!("{}.zip", uuid::Uuid::new_v4())), left: false }
    }

    /// The staged transfer removes the file from now on.
    fn leave(mut self) {
        self.left = true;
    }
}

impl Drop for OwnFile {
    fn drop(&mut self) {
        if !self.left {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

struct Upload {
    id: String,
    owner: String,
    file: OwnFile,
    size: u64,
    sha256: String,
    received: BTreeSet<u64>,
    /// Held by the one call that works on the file.
    turn: Arc<tokio::sync::Mutex<()>>,
    until: Instant,
}

/// An upload whose content the person sees: a computer that missed the answer gets it again.
struct Finished {
    id: String,
    owner: String,
    size: u64,
    sha256: String,
    preview: Value,
    until: Instant,
}

struct Export {
    id: String,
    owner: String,
    file: OwnFile,
    size: u64,
    until: Instant,
}

#[derive(Default)]
struct Lists {
    uploads: Vec<Upload>,
    finished: Vec<Finished>,
    exports: Vec<Export>,
}

impl Lists {
    fn upload(&mut self, id: &str, owner: &str) -> Outcome<&mut Upload> {
        self.uploads.iter_mut().find(|upload| upload.id == id && upload.owner == owner).ok_or_else(closed)
    }

    /// When the file `id` goes away; `None` when it is gone.
    fn until(&self, id: &str) -> Option<Instant> {
        let uploads = self.uploads.iter().map(|upload| (&upload.id, upload.until));
        let finished = self.finished.iter().map(|upload| (&upload.id, upload.until));
        let exports = self.exports.iter().map(|export| (&export.id, export.until));
        uploads.chain(finished).chain(exports).find(|(known, _)| *known == id).map(|(_, until)| until)
    }

    fn drop_old(&mut self, now: Instant) {
        self.uploads.retain(|upload| upload.until > now);
        self.finished.retain(|upload| upload.until > now);
        self.exports.retain(|export| export.until > now);
    }
}

/// The transfer files of all other computers.
#[derive(Default)]
pub(crate) struct Uploads {
    lists: Arc<Mutex<Lists>>,
    folder: tokio::sync::OnceCell<PathBuf>,
}

impl Uploads {
    fn lists(&self) -> MutexGuard<'_, Lists> {
        self.lists.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Waits until no other call works on the file of the upload.
    async fn turn(&self, id: &str, owner: &str) -> Option<tokio::sync::OwnedMutexGuard<()>> {
        let turn = self.lists().upload(id, owner).ok().map(|upload| Arc::clone(&upload.turn))?;
        Some(turn.lock_owned().await)
    }

    /// Lets the file `id` go when nobody has used it for 30 minutes.
    fn watch(&self, id: String) {
        let lists = Arc::downgrade(&self.lists);
        tokio::spawn(async move {
            loop {
                let Some(lists) = lists.upgrade() else { return };
                let until = {
                    let mut lists = lists.lock().unwrap_or_else(PoisonError::into_inner);
                    lists.drop_old(Instant::now());
                    lists.until(&id)
                };
                drop(lists);
                let Some(until) = until else { return };
                tokio::time::sleep_until(until).await;
            }
        });
    }
}

fn upload_state(id: &str, received: impl Iterator<Item = u64>) -> Value {
    json!({ "uploadId": id, "chunkBytes": CHUNK_BYTES, "received": received.collect::<Vec<_>>() })
}

impl InstanceTransfer {
    /// `#prepareUploadDirectory(directory)`: the folder, empty for the first file of this run of the app.
    pub(crate) async fn upload_folder(&self) -> Outcome<&Path> {
        let made = self.uploads.folder.get_or_try_init(|| async {
            let folder = self.upload_directory().map(Path::to_owned);
            let folder = folder.ok_or_else(|| ChannelError::plain("Instance transfer uploads are not available."))?;
            blocking(move || {
                match std::fs::remove_dir_all(&folder) {
                    Err(error) if error.kind() != std::io::ErrorKind::NotFound => return Err(error),
                    _ => private_directory(&folder)?,
                }
                Ok(folder)
            })
            .await
        });
        made.await.map(PathBuf::as_path)
    }

    /// `stageUpload(read, owner)`: the preview of a file that another computer sends as a whole.
    pub async fn stage_whole(&self, zip: Vec<u8>, owner: &str) -> Outcome<Value> {
        let file = OwnFile::new(self.upload_folder().await?);
        let path = file.path.clone();
        blocking(move || write_private(&path, &zip)).await?;
        let preview = self.stage(&file.path, owner, true, whole_limits()).await?;
        file.leave();
        Ok(preview)
    }

    /// `exportForMember(input, memberId)`: a file for another computer as a whole.
    pub async fn export_whole(&self, input: &Value, owner: &str) -> Outcome<Vec<u8>> {
        let (file, _) = self.export_file(input, owner, &whole_limits()).await?;
        let path = file.path.clone();
        blocking(move || std::fs::read(path)).await
    }

    /// The file of an export and its warnings.
    async fn export_file(&self, input: &Value, owner: &str, limits: &Limits) -> Outcome<(OwnFile, Vec<String>)> {
        let file = OwnFile::new(self.upload_folder().await?);
        let written = self.prepare_export_for(input, limits, Some(owner)).await?.write(&file.path).await?;
        let warnings = written["warnings"].as_array().into_iter().flatten().filter_map(Value::as_str);
        Ok((file, warnings.map(str::to_owned).collect()))
    }

    /// `beginUpload({ size, sha256 }, owner)`: the parts that are here. The same file goes on where it stopped.
    pub async fn begin_upload(&self, size: u64, sha256: &str, owner: &str) -> Outcome<Value> {
        if size == 0 {
            return Err(refused("error.import.transferNotFile"));
        }
        if size > ARCHIVE_BYTES {
            return Err(refused("error.import.transferTooLarge"));
        }
        if let Some(state) = self.known_upload(size, sha256, owner) {
            return Ok(state);
        }
        let folder = self.upload_folder().await?.to_owned();
        let file = OwnFile::new(&folder);
        let path = file.path.clone();
        let room = blocking(move || {
            let room = free_bytes(&folder).is_none_or(|free| free >= size + SPARE_BYTES);
            if room { write_private(&path, b"").map(|()| true) } else { Ok(false) }
        });
        if !room.await? {
            return Err(refused("error.import.transferNoSpace"));
        }
        let (id, sha256, owner) = (uuid::Uuid::new_v4().to_string(), sha256.to_owned(), owner.to_owned());
        let state = upload_state(&id, std::iter::empty());
        {
            let mut lists = self.uploads.lists();
            lists.uploads.retain(|upload| upload.owner != owner);
            let (received, turn) = (BTreeSet::new(), Arc::default());
            lists.uploads.push(Upload { id: id.clone(), owner, file, size, sha256, received, turn, until: end_of_use() });
        }
        self.uploads.watch(id);
        Ok(state)
    }

    /// The upload of the same file; any other upload of the person goes away.
    fn known_upload(&self, size: u64, sha256: &str, owner: &str) -> Option<Value> {
        let mut lists = self.uploads.lists();
        let finished = self.finished(&mut lists, owner).filter(|known| known.size == size && known.sha256 == sha256);
        if let Some(known) = finished {
            return Some(upload_state(&known.id, 0..part_count(size)));
        }
        lists.uploads.retain(|upload| upload.owner != owner || (upload.size == size && upload.sha256 == sha256));
        let upload = lists.uploads.iter_mut().find(|upload| upload.owner == owner)?;
        upload.until = end_of_use();
        Some(upload_state(&upload.id, upload.received.iter().copied()))
    }

    /// The finished upload of the person, while its content waits for the choice.
    fn finished<'a>(&self, lists: &'a mut Lists, owner: &str) -> Option<&'a Finished> {
        lists.finished.retain(|upload| self.is_staged(upload.preview["token"].as_str().unwrap_or_default()));
        lists.finished.iter().find(|upload| upload.owner == owner)
    }

    /// `writePart({ uploadId, index, sha256 }, read, owner)`: the bytes that are here after this part.
    pub async fn write_part(&self, id: &str, index: u64, sha256: &str, part: Vec<u8>, owner: &str) -> Outcome<u64> {
        let _turn = self.uploads.turn(id, owner).await;
        let path = {
            let mut lists = self.uploads.lists();
            if let Some(finished) = self.finished(&mut lists, owner).filter(|finished| finished.id == id) {
                return Ok(finished.size);
            }
            let upload = lists.upload(id, owner)?;
            if index >= part_count(upload.size) || part.len() as u64 != part_length(upload.size, index) {
                return Err(invalid_part());
            }
            upload.until = end_of_use();
            upload.file.path.clone()
        };
        let expected = sha256.to_owned();
        let written = blocking(move || {
            let whole = sha256_hex(&part) == expected;
            if whole {
                let mut file = std::fs::OpenOptions::new().write(true).open(&path)?;
                file.seek(SeekFrom::Start(index * CHUNK_BYTES))?;
                file.write_all(&part)?;
            }
            Ok(whole)
        });
        if !written.await? {
            return Err(invalid_part());
        }
        let mut lists = self.uploads.lists();
        let upload = lists.upload(id, owner)?;
        upload.received.insert(index);
        upload.until = end_of_use();
        Ok(upload.received.iter().map(|index| part_length(upload.size, *index)).sum())
    }

    /// `finishUpload(uploadId, owner)`: the preview of a file that is here with all its parts.
    pub async fn finish_upload(&self, id: &str, owner: &str) -> Outcome<Value> {
        let _turn = self.uploads.turn(id, owner).await;
        let (path, size, sha256) = {
            let mut lists = self.uploads.lists();
            if let Some(finished) = self.finished(&mut lists, owner).filter(|finished| finished.id == id) {
                return Ok(finished.preview.clone());
            }
            let upload = lists.upload(id, owner)?;
            if upload.received.len() as u64 != part_count(upload.size) {
                return Err(invalid_part());
            }
            upload.until = end_of_use();
            (upload.file.path.clone(), upload.size, upload.sha256.clone())
        };
        let hashed = path.clone();
        let preview = match blocking(move || hash_file(&hashed)).await {
            Ok(digest) if digest == sha256 => self.stage(&path, owner, true, archive_limits()).await,
            Ok(_) => Err(invalid_part()),
            Err(error) => Err(error),
        };
        let mut lists = self.uploads.lists();
        let upload = lists.uploads.iter().position(|upload| upload.id == id).map(|at| lists.uploads.remove(at));
        let preview = preview?;
        let Some(upload) = upload else {
            drop(lists);
            self.discard(preview["token"].as_str().unwrap_or_default(), owner);
            return Err(closed());
        };
        upload.file.leave();
        lists.finished.retain(|upload| upload.owner != owner);
        let (id, owner) = (id.to_owned(), owner.to_owned());
        lists.finished.push(Finished { id, owner, size, sha256, preview: preview.clone(), until: end_of_use() });
        Ok(preview)
    }

    /// `abortUpload(uploadId, owner)`.
    pub async fn abort_upload(&self, id: &str, owner: &str) {
        let _turn = self.uploads.turn(id, owner).await;
        self.uploads.lists().uploads.retain(|upload| upload.id != id || upload.owner != owner);
    }

    /// `beginExport(input, owner)`: a new file for the person, and the digests of its parts.
    pub async fn begin_export(&self, input: &Value, owner: &str) -> Outcome<Value> {
        self.uploads.lists().exports.retain(|export| export.owner != owner);
        let (file, warnings) = self.export_file(input, owner, &archive_limits()).await?;
        let path = file.path.clone();
        let (size, sha256, chunks) = blocking(move || hash_parts(&path)).await?;
        let id = uuid::Uuid::new_v4().to_string();
        {
            let mut lists = self.uploads.lists();
            lists.exports.retain(|export| export.owner != owner);
            lists.exports.push(Export { id: id.clone(), owner: owner.to_owned(), file, size, until: end_of_use() });
        }
        self.uploads.watch(id.clone());
        Ok(json!({
            "exportId": id, "size": size, "sha256": sha256, "chunkBytes": CHUNK_BYTES, "chunks": chunks,
            "warnings": bounded(&warnings),
        }))
    }

    /// `exportPart(exportId, index, owner)`: the bytes of one part.
    pub async fn read_part(&self, id: &str, index: u64, owner: &str) -> Outcome<Vec<u8>> {
        let (path, length) = {
            let mut lists = self.uploads.lists();
            let mut exports = lists.exports.iter_mut();
            let export = exports.find(|export| export.id == id && export.owner == owner).ok_or_else(closed)?;
            if index >= part_count(export.size) {
                return Err(invalid_part());
            }
            export.until = end_of_use();
            (export.file.path.clone(), part_length(export.size, index))
        };
        blocking(move || read_at(&path, index * CHUNK_BYTES, length)).await
    }

    /// `finishExport(exportId, owner)`.
    pub fn finish_export(&self, id: &str, owner: &str) {
        self.uploads.lists().exports.retain(|export| export.id != id || export.owner != owner);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(start_paused = true)]
    async fn a_file_goes_away_when_nobody_uses_it_for_half_an_hour() {
        let folder = tempfile::tempdir().unwrap();
        let (uploads, file) = (Uploads::default(), OwnFile::new(folder.path()));
        let path = file.path.clone();
        std::fs::write(&path, "zip").unwrap();
        uploads.lists().exports.push(Export { id: "e1".into(), owner: "ann".into(), file, size: 3, until: end_of_use() });
        uploads.watch("e1".into());
        let half = Duration::from_millis(IDLE_TTL_MS / 2);
        tokio::time::sleep(half).await;
        uploads.lists().exports[0].until = end_of_use();
        tokio::time::sleep(half + half / 2).await;
        assert!(path.exists(), "a file in use stays");
        tokio::time::sleep(half).await;
        assert!(!path.exists());
        assert!(uploads.lists().until("e1").is_none());
    }
}
