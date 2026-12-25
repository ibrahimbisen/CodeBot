//! Files of this computer for a page that runs on a joined computer: the answer of a file window of the page, and files
//! dropped on its picture. Each file goes to the host first, which gives a word for it (`/v1/browser/view/files`); then a
//! message of the view says which files the page gets.
use super::{JoinedBrowser, View};
use crate::error::{Failure, Outcome};
use crate::manager::lock;
use crate::texts::format_text;
use serde_json::{Value, json};
use std::path::Path;
use std::sync::{Arc, Weak};
use std::time::Duration;

/// `ATTACHMENT_LIMITS.fileBytes`.
const MAX_FILE_BYTES: u64 = 100 * 1024 * 1024;
/// The host keeps so much for its pages, and the oldest files go first.
const MAX_BYTES: u64 = 1024 * 1024 * 1024;
const MAX_FILES: usize = 1_000;
/// A page opens its file window at most 5 seconds after an action of the person; the rest is the way there and back.
const CHOOSER_AFTER_ACTION: Duration = Duration::from_secs(10);
/// The person hears about files that take longer.
const SENDING_SHOWN_AFTER: Duration = Duration::from_secs(1);

/// Files that the person dropped on the picture of the page, at a part of its width and height.
pub struct DroppedFiles {
    pub paths: Vec<String>,
    pub x: f64,
    pub y: f64,
    /// The frame that the person saw.
    pub sequence: Option<u64>,
}

impl JoinedBrowser {
    /// Sends dropped files to the page of the open view. What becomes of them comes as the event `files`.
    pub fn drop_files(self: &Arc<Self>, dropped: DroppedFiles) -> Outcome<()> {
        let Some(view) = lock(&self.view).clone() else { return Ok(()) };
        if !view.files {
            return Err(Failure::text("error.backend.browserDropOtherComputer"));
        }
        let (this, view) = (Arc::clone(self), Arc::downgrade(&view));
        tokio::spawn(async move {
            let Some(words) = this.send_files(&view, &dropped.paths).await else { return };
            let mut message = json!({ "type": "drop", "x": dropped.x, "y": dropped.y, "files": words });
            if let Some(sequence) = dropped.sequence {
                message["sequence"] = sequence.into();
            }
            tell_page(&view, &message);
        });
        Ok(())
    }

    /// The page opened its file window: the person chooses files of this computer. The page gets an answer in every case,
    /// also when it is that there is no file.
    pub(super) fn choose_files(self: &Arc<Self>, view: &Arc<View>, chooser: String, multiple: bool, folder: bool) {
        let asked = {
            let action = *lock(&view.last_action);
            let known = std::mem::replace(&mut *lock(&view.chooser_action), action);
            action != known && action.is_some_and(|at| at.elapsed() <= CHOOSER_AFTER_ACTION)
        };
        let (this, view) = (Arc::clone(self), Arc::downgrade(view));
        tokio::spawn(async move {
            let words = if asked { this.chosen_files(&view, multiple, folder).await } else { None };
            tell_page(&view, &json!({ "type": "files", "id": chooser, "files": words.unwrap_or_default() }));
        });
    }

    async fn chosen_files(&self, view: &Weak<View>, multiple: bool, folder: bool) -> Option<Vec<String>> {
        let shown = view.upgrade()?;
        if folder {
            self.tell_failure(&shown, &Failure::text("error.backend.browserFolderOtherComputer"));
            return None;
        }
        let owner = shown.owner.clone();
        drop(shown);
        let paths = self.windows.pick_files(&owner, multiple).await?;
        self.send_files(view, &paths).await
    }

    /// Sends the files to the host and tells the window how it goes. The words for them, `None` when the page gets none.
    async fn send_files(&self, view: &Weak<View>, paths: &[String]) -> Option<Vec<String>> {
        let shown = view.upgrade()?;
        let (server_id, session_id) = (shown.server_id.clone(), shown.session_id.clone());
        let (tab_id, owner) = (shown.tab_id.clone(), shown.owner.clone());
        drop(shown);
        let sending = async {
            let checked = paths.to_vec();
            blocking(move || check(&checked)).await?;
            let mut words = Vec::with_capacity(paths.len());
            for path in paths {
                if view.strong_count() == 0 {
                    return Err(Failure::text("error.backend.browserViewEnded"));
                }
                let read = path.clone();
                let bytes = blocking(move || std::fs::read(&read).map_err(|_| about("error.attachment.emptyFile", &read))).await?;
                words.push(self.servers.upload_view_file(&server_id, &session_id, &file_name(path), bytes).await?);
            }
            Ok(words)
        };
        tokio::pin!(sending);
        let state = |state: &str| self.windows.event(&owner, json!({ "type": "files", "tabId": tab_id, "state": state }));
        let sent = match tokio::time::timeout(SENDING_SHOWN_AFTER, &mut sending).await {
            Ok(sent) => sent,
            Err(_) => {
                state("sending");
                sending.await.inspect(|_| state("sent"))
            }
        };
        sent.inspect_err(|failure| self.windows.event(&owner, failed(&tab_id, failure))).ok()
    }

    fn tell_failure(&self, view: &View, failure: &Failure) {
        self.windows.event(&view.owner, failed(&view.tab_id, failure));
    }
}

fn failed(tab_id: &str, failure: &Failure) -> Value {
    let mut event = json!({ "type": "files", "tabId": tab_id, "state": "failed", "message": failure.message() });
    if let Some(reference) = failure.reference() {
        event["reference"] = reference.into();
    }
    event
}

fn tell_page(view: &Weak<View>, message: &Value) {
    if let Some(view) = view.upgrade() {
        let _ = view.input.send(message.to_string());
    }
}

async fn blocking<T: Send + 'static>(work: impl FnOnce() -> Outcome<T> + Send + 'static) -> Outcome<T> {
    tokio::task::spawn_blocking(work).await.unwrap_or_else(|_| Err(Failure::text("error.backend.browserViewFailed")))
}

fn file_name(path: &str) -> String {
    Path::new(path).file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_else(|| "file".to_string())
}

fn about(key: &str, path: &str) -> Failure {
    Failure::plain(format_text(key, &[("name", &file_name(path))]))
}

/// All files are checked before the first one goes.
fn check(paths: &[String]) -> Outcome<()> {
    if paths.len() > MAX_FILES {
        return Err(Failure::plain(format_text("error.attachment.tooMany", &[("limit", &MAX_FILES.to_string())])));
    }
    let mut all = 0;
    for path in paths {
        let unreadable = || about("error.attachment.emptyFile", path);
        let found = std::fs::metadata(path).map_err(|_| unreadable())?;
        if found.is_dir() {
            return Err(Failure::text("error.backend.browserFolderOtherComputer"));
        }
        if !found.is_file() {
            return Err(unreadable());
        }
        if found.len() > MAX_FILE_BYTES {
            return Err(about("error.attachment.namedFileTooLarge", path));
        }
        all += found.len();
    }
    if all > MAX_BYTES { Err(Failure::text("error.backend.browserFilesTooLarge")) } else { Ok(()) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn files_are_checked_before_the_first_one_goes() {
        let folder = tempfile::tempdir().unwrap();
        let file = |name: &str, bytes: u64| {
            let path = folder.path().join(name);
            std::fs::File::create(&path).unwrap().set_len(bytes).unwrap();
            path.to_string_lossy().into_owned()
        };
        let refused = |paths: &[String]| check(paths).unwrap_err().message();
        let small = file("small.txt", 3);
        assert_eq!(check(&[small.clone(), file("empty.txt", 0), file("large.bin", MAX_FILE_BYTES)]), Ok(()));
        assert_eq!(refused(&[small.clone(), file("video.mov", MAX_FILE_BYTES + 1)]), "video.mov is larger than the 100 MB limit.");
        let gone = folder.path().join("gone.txt").to_string_lossy().into_owned();
        assert!(refused(&[small.clone(), gone]).starts_with("gone.txt is empty or CodeBot cannot read it."));
        assert!(refused(&[folder.path().to_string_lossy().into_owned()]).starts_with("A folder cannot go to a page on another computer."));
        assert_eq!(refused(&vec![small; MAX_FILES + 1]), "Choose at most 1000 files.");
        let many: Vec<String> = (0..11).map(|number| file(&format!("{number}.bin"), MAX_FILE_BYTES)).collect();
        assert_eq!(check(&many[..10]), Ok(()));
        assert!(refused(&many).starts_with("These files are larger than 1 GB together."));
    }
}
