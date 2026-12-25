//! The exports that other computers send to this one (`stageUpload`, `openUpload`, `writeUpload` and `stageParts` of
//! `src/main/agent-import-service.ts`): one file for each person, as a whole or in parts. The file goes away when its
//! import ends, when the person sends another one, and when nobody uses it any more.
use std::io::{Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use super::archive::Limits;
use super::service::{Staged, blocking, free_bytes, gigabytes};
use crate::agent_text::{source_text, text};
use crate::error::{ChannelError, Outcome};
use crate::node_file::io_error;

/// The folder in the data of the app.
const FOLDER: &str = "agent-import-uploads";
/// `UPLOAD_SLOTS`: the files that this computer keeps at a time, for everybody together.
const PLACES: usize = 4;
/// `UPLOAD_TTL_MS`: how long a file waits for the choice of the person.
pub(super) const CHOICE_WITHIN: Duration = Duration::from_secs(30 * 60);
/// `PART_UPLOAD_IDLE_MS`: how long a file waits for its next part.
const NEXT_PART_WITHIN: Duration = Duration::from_secs(10 * 60);
const REMOTE_IMPORT_FILES: usize = 5_000;
const REMOTE_IMPORT_BYTES: u64 = 500 * 1024 * 1024;

/// `REMOTE_IMPORT_ARCHIVE`: the limits of an export that comes as a whole.
pub(super) fn whole_limits() -> Limits {
    Limits {
        files: REMOTE_IMPORT_FILES,
        bytes: Some((REMOTE_IMPORT_BYTES, text("error.import.remoteZipTooLarge"))),
        expanded_too_large: source_text(
            "error.import.remoteExpandedTooLarge",
            &[("limit", &REMOTE_IMPORT_FILES.to_string())],
        ),
        invalid: text("error.import.zipInvalid"),
    }
}

pub(super) fn closed() -> ChannelError {
    ChannelError::plain(text("error.import.exportClosed"))
}

/// A file that another computer sent, and its place. The file goes away with this value.
pub(super) struct Sent {
    pub path: PathBuf,
    _place: Arc<()>,
}

impl Sent {
    pub fn new(folder: &Path, place: Arc<()>) -> Self {
        Self { path: folder.join(format!("{}.zip", uuid::Uuid::new_v4())), _place: place }
    }
}

impl Drop for Sent {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

/// An export that comes in parts.
struct Upload {
    id: String,
    owner: String,
    file: Sent,
    size: u64,
    received: u64,
    /// Held while a part is written.
    writing: Arc<tokio::sync::Mutex<()>>,
    until: Instant,
}

/// An export whose content the person sees.
pub(super) struct Slot {
    pub token: String,
    pub owner: String,
    pub staged: Staged,
    /// When the file of another computer goes away. An export of this computer stays.
    pub until: Option<Instant>,
}

#[derive(Default)]
struct Lists {
    staged: Vec<Slot>,
    uploads: Vec<Upload>,
}

impl Lists {
    fn release(&mut self, owner: &str) {
        self.staged.retain(|slot| slot.owner != owner);
        self.uploads.retain(|upload| upload.owner != owner);
    }

    fn upload(&mut self, id: &str, owner: &str) -> Outcome<&mut Upload> {
        self.uploads.iter_mut().find(|upload| upload.id == id && upload.owner == owner).ok_or_else(closed)
    }

    /// When the file `id` goes away; `None` when it is gone or stays.
    fn until(&self, id: &str) -> Option<Instant> {
        let upload = self.uploads.iter().find(|upload| upload.id == id).map(|upload| upload.until);
        upload.or_else(|| self.staged.iter().find(|slot| slot.token == id).and_then(|slot| slot.until))
    }

    fn drop_old(&mut self, now: Instant) {
        self.staged.retain(|slot| slot.until.is_none_or(|until| until > now));
        self.uploads.retain(|upload| upload.until > now);
    }
}

/// The open exports of everybody.
#[derive(Default)]
pub(super) struct Slots {
    lists: Arc<Mutex<Lists>>,
    /// Each file holds one count.
    places: Arc<()>,
    ready: tokio::sync::OnceCell<PathBuf>,
}

fn lock(lists: &Mutex<Lists>) -> MutexGuard<'_, Lists> {
    lists.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Slots {
    pub fn release(&self, owner: &str) {
        lock(&self.lists).release(owner);
    }

    pub fn discard(&self, token: &str, owner: &str) {
        lock(&self.lists).staged.retain(|slot| !(slot.token == token && slot.owner == owner));
    }

    pub fn take(&self, token: &str, owner: &str) -> Outcome<Staged> {
        let mut lists = lock(&self.lists);
        let at = lists.staged.iter().position(|slot| slot.token == token && slot.owner == owner).ok_or_else(closed)?;
        Ok(lists.staged.remove(at).staged)
    }

    /// Keeps a staged export in the place of the earlier one of the person.
    pub fn keep(&self, slot: Slot) {
        let (token, watched) = (slot.token.clone(), slot.until.is_some());
        {
            let mut lists = lock(&self.lists);
            lists.release(&slot.owner);
            lists.staged.push(slot);
        }
        if watched {
            self.watch(token);
        }
    }

    /// Lets the file `id` go at its time.
    fn watch(&self, id: String) {
        let lists = Arc::downgrade(&self.lists);
        tokio::spawn(async move {
            loop {
                let Some(until) = lists.upgrade().and_then(|lists| lock(&lists).until(&id)) else { return };
                let now = Instant::now();
                if until > now {
                    tokio::time::sleep(until - now).await;
                } else if let Some(lists) = lists.upgrade() {
                    lock(&lists).drop_old(now);
                }
            }
        });
    }

    /// `#prepareUploadDirectory(directory)`: the folder, empty for the first file of this run of the app.
    async fn folder(&self, user_data: &Path) -> Outcome<&Path> {
        let folder = user_data.join(FOLDER);
        let made = self.ready.get_or_try_init(|| async {
            blocking(move || {
                match std::fs::remove_dir_all(&folder) {
                    Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
                        return Err(io_error(&error, "rm", Some(&folder), None));
                    }
                    _ => {}
                }
                private_folder(&folder).map_err(|error| io_error(&error, "mkdir", Some(&folder), None))?;
                Ok(folder)
            })
            .await
        });
        made.await.map(PathBuf::as_path)
    }

    /// A new empty file for the person, when one of the places is free.
    pub async fn file(&self, user_data: &Path, owner: &str) -> Outcome<Sent> {
        let place = {
            let mut lists = lock(&self.lists);
            lists.release(owner);
            // One count is that of the list.
            if Arc::strong_count(&self.places) > PLACES {
                return Err(ChannelError::plain(text("error.import.hostBusy")));
            }
            Arc::clone(&self.places)
        };
        let sent = Sent::new(self.folder(user_data).await?, place);
        let path = sent.path.clone();
        blocking(move || {
            private_file(&path).map(drop).map_err(|error| io_error(&error, "open", Some(&path), None))
        })
        .await?;
        Ok(sent)
    }

    /// `openUpload(size, owner)`: the id of an export that comes in parts.
    pub async fn open(&self, user_data: &Path, size: u64, owner: &str) -> Outcome<String> {
        if size == 0 {
            return Err(ChannelError::plain(text("error.import.chooseZip")));
        }
        let file = self.file(user_data, owner).await?;
        let folder = self.folder(user_data).await?.to_owned();
        let free = blocking(move || Ok(free_bytes(&folder))).await?;
        let id = uuid::Uuid::new_v4().to_string();
        {
            let mut lists = lock(&self.lists);
            lists.release(owner);
            let others: u64 = lists.uploads.iter().map(|upload| upload.size - upload.received).sum();
            if let Some(free) = free.map(|free| free.saturating_sub(others)).filter(|free| size > *free) {
                return Err(ChannelError::plain(source_text(
                    "error.import.uploadDiskSpace",
                    &[("size", &gigabytes(size, f64::ceil)), ("free", &gigabytes(free, f64::floor))],
                )));
            }
            lists.uploads.push(Upload {
                id: id.clone(),
                owner: owner.to_owned(),
                file,
                size,
                received: 0,
                writing: Arc::default(),
                until: Instant::now() + NEXT_PART_WITHIN,
            });
        }
        self.watch(id.clone());
        Ok(id)
    }

    /// `writeUpload(uploadId, offset, read, owner)`: the bytes that are here after this part.
    pub async fn write(&self, id: &str, offset: u64, part: Vec<u8>, owner: &str) -> Outcome<u64> {
        let length = part.len() as u64;
        let (path, writing) = {
            let mut lists = lock(&self.lists);
            let upload = lists.upload(id, owner)?;
            let turn = Arc::clone(&upload.writing).try_lock_owned().ok().filter(|_| offset == upload.received);
            let Some(turn) = turn else {
                return Err(ChannelError::plain("The part does not start where the upload ends."));
            };
            if length == 0 || length > upload.size - upload.received {
                return Err(ChannelError::plain("The part does not fit the size of the upload."));
            }
            upload.until = Instant::now() + NEXT_PART_WITHIN;
            (upload.file.path.clone(), turn)
        };
        let written = blocking(move || {
            let written = write_at(&path, offset, &part).map_err(|error| io_error(&error, "write", Some(&path), None));
            drop(writing);
            written
        })
        .await;
        let mut lists = lock(&self.lists);
        let upload = lists.upload(id, owner)?;
        written?;
        upload.received = offset + length;
        upload.until = Instant::now() + NEXT_PART_WITHIN;
        Ok(upload.received)
    }

    /// The file of an export that is here with all its parts.
    pub fn complete(&self, id: &str, owner: &str) -> Outcome<Sent> {
        let mut lists = lock(&self.lists);
        let upload = lists.upload(id, owner)?;
        if upload.received != upload.size || upload.writing.try_lock().is_err() {
            return Err(ChannelError::plain("The upload is not complete."));
        }
        let at = lists.uploads.iter().position(|upload| upload.id == id).ok_or_else(closed)?;
        Ok(lists.uploads.remove(at).file)
    }
}

fn write_at(path: &Path, offset: u64, part: &[u8]) -> std::io::Result<()> {
    let mut file = std::fs::OpenOptions::new().write(true).open(path)?;
    file.seek(SeekFrom::Start(offset))?;
    file.write_all(part)
}

fn private_file(path: &Path) -> std::io::Result<std::fs::File> {
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    options.open(path)
}

fn private_folder(path: &Path) -> std::io::Result<()> {
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder.create(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn files(folder: &Path) -> usize {
        std::fs::read_dir(folder.join(FOLDER)).map_or(0, |entries| entries.count())
    }

    fn refusal<T>(outcome: Outcome<T>) -> String {
        outcome.err().map(|error| error.message).unwrap_or_default()
    }

    #[tokio::test]
    async fn an_export_in_parts_has_one_file_until_nobody_needs_it() {
        let data = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(data.path().join(FOLDER)).unwrap();
        std::fs::write(data.path().join(FOLDER).join("of-an-earlier-run.zip"), "old").unwrap();
        let slots = Slots::default();
        assert_eq!(refusal(slots.open(data.path(), 0, "ann").await), text("error.import.chooseZip"));

        let id = slots.open(data.path(), 5, "ann").await.unwrap();
        assert_eq!(files(data.path()), 1, "the file of an earlier run of the app is gone");
        assert_eq!(refusal(slots.write(&id, 0, b"ab".to_vec(), "ben").await), text("error.import.exportClosed"));
        assert_eq!(refusal(slots.write(&id, 1, b"ab".to_vec(), "ann").await), "The part does not start where the upload ends.");
        assert_eq!(refusal(slots.write(&id, 0, Vec::new(), "ann").await), "The part does not fit the size of the upload.");
        assert_eq!(refusal(slots.write(&id, 0, b"abcdef".to_vec(), "ann").await), "The part does not fit the size of the upload.");
        assert_eq!(slots.write(&id, 0, b"ab".to_vec(), "ann").await.unwrap(), 2);
        assert_eq!(refusal(slots.complete(&id, "ann").map(drop)), "The upload is not complete.");
        assert_eq!(slots.write(&id, 2, b"cde".to_vec(), "ann").await.unwrap(), 5);
        assert_eq!(refusal(slots.complete(&id, "ben").map(drop)), text("error.import.exportClosed"));
        let sent = slots.complete(&id, "ann").unwrap();
        assert_eq!(std::fs::read(&sent.path).unwrap(), b"abcde");
        drop(sent);
        assert_eq!(files(data.path()), 0, "the file goes away with its import");
        assert_eq!(refusal(slots.complete(&id, "ann").map(drop)), text("error.import.exportClosed"));
    }

    #[tokio::test]
    async fn the_exports_of_other_computers_have_four_places_and_a_time() {
        let data = tempfile::tempdir().unwrap();
        let slots = Slots::default();
        for owner in ["ann", "ben", "cem", "dan"] {
            slots.open(data.path(), 5, owner).await.unwrap();
        }
        assert_eq!(refusal(slots.open(data.path(), 5, "eva").await), text("error.import.hostBusy"));
        slots.open(data.path(), 6, "dan").await.expect("a new export takes the place of the earlier one of the person");
        assert_eq!(files(data.path()), 4);
        let whole = u64::MAX / 8;
        assert!(refusal(slots.open(data.path(), whole, "dan").await).contains("free disk space"));
        slots.release("ben");
        assert_eq!(files(data.path()), 2);
        lock(&slots.lists).drop_old(Instant::now());
        assert_eq!(files(data.path()), 2, "a file that waits for its next part stays");
        lock(&slots.lists).drop_old(Instant::now() + NEXT_PART_WITHIN);
        assert_eq!(files(data.path()), 0);
        for owner in ["ann", "ben", "cem", "dan"] {
            slots.open(data.path(), 5, owner).await.unwrap();
        }
    }
}
