//! The files that a person on another computer sends for a page: a file input of the page, or files dropped on it. They
//! wait in a private folder until their tab closes, the browser ends or the app starts again, because a page reads a file
//! only when it sends its form. The other computer names a file by the word that it got for it, never by a path, so a page
//! gets no other file of this computer.
use super::lock;
use super::text::random_uuid;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

const FOLDER: &str = "browser-sent-files";
/// All files together. The oldest ones go first: their page had the most time to read them.
const KEPT_BYTES: usize = 1024 * 1024 * 1024;
/// A path has at most 260 signs on Windows, a name 255 bytes elsewhere.
const NAME_SIGNS: usize = 120;
const NAME_BYTES: usize = 200;

struct SentFile {
    id: String,
    tab_id: String,
    path: PathBuf,
    bytes: usize,
}

pub(super) struct SentFiles {
    root: PathBuf,
    files: Mutex<Vec<SentFile>>,
}

impl SentFiles {
    pub(super) fn new(user_data: &Path) -> Self {
        Self { root: user_data.join(FOLDER), files: Mutex::default() }
    }

    pub(super) fn clear(&self) {
        lock(&self.files).clear();
        let _ = std::fs::remove_dir_all(&self.root);
    }

    /// Keeps a file for the pages of a tab and gives the word for it.
    pub(super) fn keep(&self, tab_id: &str, name: &str, bytes: &[u8]) -> std::io::Result<String> {
        self.keep_within(tab_id, name, bytes, KEPT_BYTES)
    }

    fn keep_within(&self, tab_id: &str, name: &str, bytes: &[u8], limit: usize) -> std::io::Result<String> {
        let id = random_uuid();
        let folder = self.root.join(&id);
        let path = folder.join(file_name(name, cfg!(windows)));
        private_folder(&folder)?;
        if let Err(error) = write_private(&path, bytes) {
            let _ = std::fs::remove_dir_all(&folder);
            return Err(error);
        }
        let mut files = lock(&self.files);
        files.push(SentFile { id: id.clone(), tab_id: tab_id.to_string(), path, bytes: bytes.len() });
        let mut kept: usize = files.iter().map(|file| file.bytes).sum();
        while kept > limit && files.len() > 1 {
            let oldest = files.remove(0);
            kept -= oldest.bytes;
            remove(&oldest);
        }
        Ok(id)
    }

    /// The paths of the files; `None` when the tab does not have one of them.
    pub(super) fn paths(&self, tab_id: &str, ids: &[String]) -> Option<Vec<String>> {
        let files = lock(&self.files);
        let path = |id: &String| files.iter().find(|file| file.id == *id && file.tab_id == tab_id).map(|file| file.path.to_string_lossy().into_owned());
        ids.iter().map(path).collect()
    }

    /// The tab closed: no page reads its files any more.
    pub(super) fn forget(&self, tab_id: &str) {
        lock(&self.files).retain(|file| {
            let kept = file.tab_id != tab_id;
            if !kept {
                remove(file);
            }
            kept
        });
    }
}

fn remove(file: &SentFile) {
    if let Some(folder) = file.path.parent() {
        let _ = std::fs::remove_dir_all(folder);
    }
}

fn private_folder(folder: &Path) -> std::io::Result<()> {
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(folder)
}

fn write_private(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options.open(path)?.write_all(bytes)
}

/// The name that the page shows: the last part of `name`, changed only where the system cannot have such a name.
fn file_name(name: &str, windows: bool) -> String {
    let last = name.rsplit(['/', '\\']).next().unwrap_or_default();
    let refused = |sign: char| sign.is_control() || (windows && "<>:\"|?*".contains(sign));
    let mut shown: String = last.chars().map(|sign| if refused(sign) { '-' } else { sign }).collect();
    if windows {
        shown.truncate(shown.trim_end_matches(['.', ' ']).len());
        if is_device(&shown) {
            shown.insert(0, '_');
        }
    }
    let end = shown.rfind('.').filter(|dot| *dot > 0 && shown.len() - dot <= 20).unwrap_or(shown.len());
    let ending = shown.split_off(end);
    while shown.len() + ending.len() > NAME_BYTES || shown.encode_utf16().count() + ending.len() > NAME_SIGNS {
        shown.pop();
    }
    shown.push_str(&ending);
    if shown.trim().is_empty() || shown.chars().all(|sign| sign == '.') { "file".to_string() } else { shown }
}

/// A word that Windows keeps for a device, with any ending: `con`, `NUL.txt`, `com1.tar.gz`.
fn is_device(name: &str) -> bool {
    let stem = name.split('.').next().unwrap_or_default().trim_end().to_ascii_uppercase();
    let port = |word: &str| stem.strip_prefix(word).is_some_and(|number| matches!(number, "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"));
    matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL") || port("COM") || port("LPT")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kept() -> (PathBuf, SentFiles) {
        let folder = std::env::temp_dir().join(format!("sent-files-{}", random_uuid()));
        let files = SentFiles::new(&folder);
        (folder, files)
    }

    #[test]
    fn a_tab_gets_only_its_own_files_and_they_go_with_it() {
        let (folder, files) = kept();
        let one = files.keep("t1", "../../one.txt", b"first").unwrap();
        let two = files.keep("t2", "two.txt", b"second").unwrap();
        let paths = files.paths("t1", std::slice::from_ref(&one)).unwrap();
        assert!(paths[0].starts_with(folder.join(FOLDER).to_str().unwrap()) && paths[0].ends_with("one.txt"), "{paths:?}");
        assert_eq!(std::fs::read(&paths[0]).unwrap(), b"first");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = |path: &Path| std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
            assert_eq!((mode(Path::new(&paths[0])), mode(&folder.join(FOLDER))), (0o600, 0o700), "nobody else reads them");
        }
        assert_eq!(files.paths("t1", &[one.clone(), two.clone()]), None, "a file of another tab");
        assert_eq!(files.paths("t1", &["../one.txt".to_string()]), None, "a path is no word for a file");
        assert_eq!(files.paths("t1", &[]), Some(vec![]));
        files.forget("t1");
        assert!(files.paths("t1", &[one]).is_none() && !Path::new(&paths[0]).exists());
        assert!(files.paths("t2", &[two]).is_some());
        files.clear();
        assert!(!folder.join(FOLDER).exists());
        let _ = std::fs::remove_dir_all(folder);
    }

    #[test]
    fn the_oldest_files_go_when_there_are_too_many() {
        let (folder, files) = kept();
        let mut keep = |bytes: usize| files.keep_within("t1", "a.bin", &vec![0; bytes], 10).unwrap();
        let (one, two, three) = (keep(4), keep(4), keep(4));
        assert!(files.paths("t1", &[one]).is_none());
        let paths = files.paths("t1", &[two, three]).unwrap();
        assert!(paths.iter().all(|path| Path::new(path).exists()));
        let large = keep(20);
        assert!(files.paths("t1", &[large]).is_some(), "the newest file stays");
        assert!(paths.iter().all(|path| !Path::new(path).exists()));
        let _ = std::fs::remove_dir_all(folder);
    }

    #[test]
    fn a_name_stays_as_it_is_where_the_system_can_have_it() {
        for (name, elsewhere, windows) in [
            ("photo 1.JPG", "photo 1.JPG", "photo 1.JPG"),
            ("C:\\Users\\ada\\note.txt", "note.txt", "note.txt"),
            ("what? now.txt", "what? now.txt", "what- now.txt"),
            ("a\nb.txt", "a-b.txt", "a-b.txt"),
            ("con.tar.gz", "con.tar.gz", "_con.tar.gz"),
            ("com1", "com1", "_com1"),
            ("ends. .", "ends. .", "ends"),
            ("..", "file", "file"),
            ("folder/", "file", "file"),
            (".env", ".env", ".env"),
        ] {
            assert_eq!((file_name(name, false).as_str(), file_name(name, true).as_str()), (elsewhere, windows), "{name}");
        }
        let long = file_name(&format!("{}.pdf", "写".repeat(300)), false);
        assert!(long.len() <= NAME_BYTES && long.ends_with("写.pdf"), "{long}");
        let long = file_name(&format!("{}.pdf", "a".repeat(300)), false);
        assert_eq!((long.len(), long.ends_with("a.pdf")), (NAME_SIGNS, true));
    }
}
