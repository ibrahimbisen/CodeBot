//! W-17: the paths that the main side itself handed out or approved, so that a path sent by the renderer is never
//! trusted on its own (`69bec9a41:docs/rust-migration/status/w17.md`).
//!
//! - Approvals: the shell turns a file id of a window (from a native drop) into its path and approves that path
//!   ([`approve`]); the core takes the approval once ([`take_approval`]) when it grants a folder. A raw path from the
//!   renderer has no approval.
//! - Chosen apps: the paths that `app:choose-external-link-app` and `app:list-external-link-browsers` returned
//!   ([`note_chosen_app`]); the link preference takes an app path only from this set ([`is_chosen_app`]).
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

/// The start of every file id that the main side mints.
pub const FILE_ID_PREFIX: &str = "obc-file:";

const APPROVAL_LIFETIME: Duration = Duration::from_secs(30);

static APPROVALS: Mutex<Vec<(PathBuf, Instant)>> = Mutex::new(Vec::new());
static CHOSEN_FOLDERS: Mutex<Vec<String>> = Mutex::new(Vec::new());
static CHOSEN_APPS: Mutex<Option<HashMap<String, ()>>> = Mutex::new(None);

pub fn is_file_id(value: &str) -> bool {
    value.starts_with(FILE_ID_PREFIX)
}

/// The main side approves a path (for 30 seconds, once).
pub fn approve(path: &Path) {
    let mut approvals = APPROVALS.lock().unwrap_or_else(PoisonError::into_inner);
    approvals.retain(|(_, at)| at.elapsed() < APPROVAL_LIFETIME);
    approvals.push((path.to_path_buf(), Instant::now()));
}

/// True once for each [`approve`] of this path.
pub fn take_approval(path: &Path) -> bool {
    let mut approvals = APPROVALS.lock().unwrap_or_else(PoisonError::into_inner);
    approvals.retain(|(_, at)| at.elapsed() < APPROVAL_LIFETIME);
    match approvals.iter().position(|(approved, _)| approved == path) {
        Some(index) => {
            approvals.remove(index);
            true
        }
        None => false,
    }
}

/// An app path that the main side returned to the renderer itself.
pub fn note_chosen_app(path: &str) {
    CHOSEN_APPS.lock().unwrap_or_else(PoisonError::into_inner).get_or_insert_with(HashMap::new).insert(path.to_owned(), ());
}

/// A folder that a main-side dialog returned to the renderer (the project folder dialog): the renderer may send it back.
pub fn note_chosen_folder(path: &str) {
    let mut folders = CHOSEN_FOLDERS.lock().unwrap_or_else(PoisonError::into_inner);
    if folders.len() >= 256 {
        folders.remove(0);
    }
    folders.push(path.to_owned());
}

/// True for a path that a dialog returned, or that the shell approved (once) from a file id of a window.
pub fn is_granted_folder(path: &str) -> bool {
    CHOSEN_FOLDERS.lock().unwrap_or_else(PoisonError::into_inner).iter().any(|chosen| chosen == path)
        || take_approval(Path::new(path))
}

pub fn is_chosen_app(path: &str) -> bool {
    CHOSEN_APPS.lock().unwrap_or_else(PoisonError::into_inner).as_ref().is_some_and(|apps| apps.contains_key(path))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_approval_works_once() {
        let path = Path::new("/tmp/w17-approval");
        assert!(!take_approval(path));
        approve(path);
        assert!(take_approval(path));
        assert!(!take_approval(path));
    }

    #[test]
    fn a_folder_is_granted_by_a_dialog_or_an_approval() {
        assert!(!is_granted_folder("/tmp/w17-raw"));
        note_chosen_folder("/tmp/w17-dialog");
        assert!(is_granted_folder("/tmp/w17-dialog"));
        assert!(is_granted_folder("/tmp/w17-dialog"));
        approve(Path::new("/tmp/w17-drop"));
        assert!(is_granted_folder("/tmp/w17-drop"));
        assert!(!is_granted_folder("/tmp/w17-drop"));
    }

    #[test]
    fn only_returned_apps_count() {
        assert!(!is_chosen_app("/Applications/W17Evil.app"));
        note_chosen_app("/Applications/W17Good.app");
        assert!(is_chosen_app("/Applications/W17Good.app"));
        assert!(!is_chosen_app("/Applications/W17Evil.app"));
    }
}
