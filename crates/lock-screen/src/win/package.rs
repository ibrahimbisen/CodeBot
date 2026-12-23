use std::fs::{File, OpenOptions};
use std::io::Read;
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
use std::os::windows::io::AsRawHandle;
use std::path::Path;

use windows::Win32::Foundation::HANDLE;
use windows::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_OPEN_REPARSE_POINT, FILE_NAME_NORMALIZED, FILE_SHARE_READ, GETFINALPATHNAMEBYHANDLE_FLAGS, GetFinalPathNameByHandleW,
    VOLUME_NAME_DOS, VOLUME_NAME_NT,
};

use super::text_of;
use crate::release::{LARGEST_RELEASE_FILE, RELEASE_FILE, RELEASE_KEY, SIGNATURE_FILE, listed_hash, verified};
use crate::rules::{APP_PROGRAM, Package, plain_path};

const LARGEST_PROGRAM: u64 = 512 * 1024 * 1024;
const MOST_LIBRARIES: usize = 64;

fn final_path(file: &File, volume: GETFINALPATHNAMEBYHANDLE_FLAGS) -> Option<String> {
    let mut name = vec![0u16; 32_768];
    let flags = GETFINALPATHNAMEBYHANDLE_FLAGS(FILE_NAME_NORMALIZED.0 | volume.0);
    let length = unsafe { GetFinalPathNameByHandleW(HANDLE(file.as_raw_handle()), &mut name, flags) } as usize;
    (length > 0 && length < name.len()).then(|| text_of(&name[..length]))
}

pub(crate) fn open_plain(path: &Path) -> Option<File> {
    let file = OpenOptions::new().read(true).share_mode(FILE_SHARE_READ.0).custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0).open(path).ok()?;
    let about = file.metadata().ok()?;
    if !about.is_file() || about.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0 {
        return None;
    }
    let found = plain_path(&final_path(&file, VOLUME_NAME_DOS)?);
    (found.to_lowercase() == plain_path(path.to_str()?).to_lowercase()).then_some(file)
}

pub(crate) fn device_path(file: &File) -> Option<String> {
    final_path(file, VOLUME_NAME_NT)
}

pub(crate) fn bytes_of(file: &File, largest: u64) -> Option<Vec<u8>> {
    let mut bytes = Vec::new();
    file.take(largest + 1).read_to_end(&mut bytes).ok()?;
    (bytes.len() as u64 <= largest).then_some(bytes)
}

pub(crate) fn read_program(path: &Path) -> Option<Vec<u8>> {
    bytes_of(&open_plain(path)?, LARGEST_PROGRAM)
}

pub(crate) fn program_hash(file: &File) -> Option<String> {
    bytes_of(file, LARGEST_PROGRAM).map(listed_hash)
}

fn loaded_from_the_folder(name: &str) -> bool {
    let app = APP_PROGRAM.to_lowercase();
    name.ends_with(".dll") || name == format!("{app}.local") || name == format!("{app}.manifest")
}

pub(crate) struct Folder {
    pub package: Option<Package>,
    pub has_libraries: bool,
}

fn libraries_of(folder: &Path) -> Option<Vec<(String, String)>> {
    let mut libraries = Vec::new();
    for entry in std::fs::read_dir(folder).ok()? {
        let entry = entry.ok()?;
        let name = entry.file_name().to_string_lossy().trim_end_matches(['.', ' ']).to_lowercase();
        if !loaded_from_the_folder(&name) {
            continue;
        }
        if libraries.len() >= MOST_LIBRARIES {
            return None;
        }
        let hash = open_plain(&entry.path()).and_then(|file| program_hash(&file)).unwrap_or_default();
        libraries.push((name, hash));
    }
    Some(libraries)
}

fn signed_text(path: &Path) -> Option<Vec<u8>> {
    bytes_of(&open_plain(path)?, LARGEST_RELEASE_FILE)
}

pub(crate) fn folder_of_the_app(folder: &Path) -> Folder {
    let Some(libraries) = libraries_of(folder) else { return Folder { package: None, has_libraries: true } };
    let has_libraries = !libraries.is_empty();
    let release = signed_text(&folder.join(RELEASE_FILE))
        .zip(signed_text(&folder.join(SIGNATURE_FILE)).and_then(|signature| String::from_utf8(signature).ok()))
        .and_then(|(list, signature)| verified(&list, &signature, RELEASE_KEY));
    Folder { package: release.map(|release| Package { release, libraries }), has_libraries }
}
