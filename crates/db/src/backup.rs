use crate::schema::{DbError, OldCopy, Result, needs_migration, newest_versions, quick_check};
use rusqlite::{Connection, OpenFlags, OptionalExtension};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

const COPY_PREFIX: &str = "codebot.db.before-update-";
const EARLIER_COPY_PREFIX: &str = "codebot.db.pre-rust-";
const UNFINISHED_SUFFIX: &str = ".part";
const KEPT_COPIES: usize = 2;
const SMALLEST_SPARE_BYTES: u64 = 64 * 1024 * 1024;
const RENAME_TRIES: u32 = 10;
const RENAME_PAUSE: Duration = Duration::from_millis(200);

pub fn sanitize_label(label: &str) -> String {
    label.chars().map(|c| if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') { c } else { '_' }).collect()
}

pub fn backup_before_upgrade(user_data_path: &Path, label: &str) -> Result<Option<PathBuf>> {
    backup_with_free_space(user_data_path, label, free_bytes_for_full_copy)
}

pub fn backup_with_free_space(
    user_data_path: &Path,
    label: &str,
    free_bytes: impl FnOnce(&Path) -> Option<u64>,
) -> Result<Option<PathBuf>> {
    let db = user_data_path.join("codebot.db");
    if !db.is_file() || std::fs::metadata(&db)?.len() == 0 {
        return Ok(None);
    }
    remove_unfinished_copies(user_data_path);
    let pending = open_read_only(&db).and_then(|conn| needs_migration(&conn).ok()).unwrap_or(true);
    if !pending {
        return Ok(None);
    }
    let Some(target) = next_copy_path(user_data_path, label, &db) else { return Ok(None) };
    let needed = bytes_needed(&db)?;
    if free_bytes(user_data_path).is_some_and(|free| free < needed) {
        return Err(no_room(user_data_path, needed));
    }
    let unfinished = with_suffix(&target, UNFINISHED_SUFFIX);
    let made = make_checked_copy(&db, &unfinished).and_then(|()| rename_when_free(&unfinished, &target).map_err(DbError::from));
    if let Err(error) = made {
        remove_with_side_files(&unfinished);
        return Err(if is_disk_full(&error) { no_room(user_data_path, needed) } else { error });
    }
    #[cfg(unix)]
    let _ = std::fs::File::open(user_data_path).and_then(|folder| folder.sync_all());
    remove_older_copies(user_data_path, &target);
    Ok(Some(target))
}

fn no_room(user_data_path: &Path, needed: u64) -> DbError {
    let Ok(entries) = std::fs::read_dir(user_data_path) else { return DbError::NoRoomForCopy { needed, copies: Vec::new() } };
    let mut copies: Vec<OldCopy> = entries
        .flatten()
        .filter_map(|entry| Some(OldCopy { name: entry.file_name().into_string().ok()?, bytes: entry.metadata().ok().filter(std::fs::Metadata::is_file)?.len() }))
        .filter(|copy| (copy.name.starts_with(COPY_PREFIX) && !is_unfinished(&copy.name)) || copy.name.starts_with(EARLIER_COPY_PREFIX))
        .collect();
    copies.sort_by(|a, b| b.bytes.cmp(&a.bytes).then_with(|| a.name.cmp(&b.name)));
    DbError::NoRoomForCopy { needed, copies }
}

fn remove_older_copies(user_data_path: &Path, newest: &Path) {
    let mut older: Vec<(SystemTime, PathBuf)> = finished_copies(user_data_path)
        .into_iter()
        .filter(|path| path != newest)
        .filter_map(|path| Some((std::fs::metadata(&path).ok()?.modified().ok()?, path)))
        .collect();
    older.sort_by_key(|(modified, _)| std::cmp::Reverse(*modified));
    for (_, path) in older.into_iter().skip(KEPT_COPIES - 1) {
        match std::fs::remove_file(&path) {
            Ok(()) => tracing::info!(copy = %path.display(), "removed an old copy of the database from before an update"),
            Err(error) => tracing::warn!(copy = %path.display(), %error, "an old copy of the database was not removed"),
        }
    }
}

fn with_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(suffix);
    PathBuf::from(name)
}

fn open_read_only(path: &Path) -> Option<Connection> {
    Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY).ok()
}

fn next_copy_path(user_data_path: &Path, label: &str, db: &Path) -> Option<PathBuf> {
    let state = state_of(db);
    if state.is_some() && finished_copies(user_data_path).iter().any(|copy| state_of(copy) == state) {
        return None;
    }
    let base = user_data_path.join(format!("{COPY_PREFIX}{}", sanitize_label(label)));
    let mut path = base.clone();
    let mut number = 1;
    while path.exists() {
        number += 1;
        path = with_suffix(&base, &format!("_{number}"));
    }
    Some(path)
}

#[derive(Debug, PartialEq, Eq)]
struct CopyState {
    last_event: i64,
    versions: (Option<i64>, Option<i64>),
}

fn state_of(path: &Path) -> Option<CopyState> {
    let conn = open_read_only(path)?;
    let last_event: Option<i64> = conn
        .query_row("SELECT seq FROM sqlite_sequence WHERE name = 'orchestration_events'", [], |row| row.get(0))
        .optional()
        .ok()?;
    Some(CopyState { last_event: last_event.unwrap_or(0), versions: newest_versions(&conn).ok()? })
}

fn bytes_needed(db: &Path) -> Result<u64> {
    let wal = std::fs::metadata(with_suffix(db, "-wal")).map_or(0, |info| info.len());
    let copied = std::fs::metadata(db)?.len() + wal;
    Ok(copied + (copied / 10).max(SMALLEST_SPARE_BYTES))
}

fn make_checked_copy(db: &Path, unfinished: &Path) -> Result<()> {
    copy_private(db, unfinished)?;
    let wal = with_suffix(db, "-wal");
    if wal.is_file() {
        copy_private(&wal, &with_suffix(unfinished, "-wal"))?;
    }
    let conn = Connection::open_with_flags(unfinished, OpenFlags::SQLITE_OPEN_READ_WRITE)?;
    conn.execute_batch("PRAGMA journal_mode = DELETE")?;
    quick_check(&conn)?;
    conn.close().map_err(|(_, error)| error)?;
    if with_suffix(unfinished, "-wal").exists() {
        return Err(DbError::Message("The copy of the database is not complete.".to_string()));
    }
    let _ = std::fs::remove_file(with_suffix(unfinished, "-shm"));
    let file = std::fs::OpenOptions::new().write(true).open(unfinished)?;
    file.set_modified(SystemTime::now())?;
    file.sync_all()?;
    Ok(())
}

fn is_disk_full(error: &DbError) -> bool {
    use std::io::ErrorKind;
    match error {
        DbError::Io(cause) => matches!(cause.kind(), ErrorKind::StorageFull | ErrorKind::QuotaExceeded),
        DbError::Sqlite(cause) => cause.sqlite_error_code() == Some(rusqlite::ErrorCode::DiskFull),
        _ => false,
    }
}

fn copy_private(from: &Path, to: &Path) -> std::io::Result<()> {
    let expected = std::fs::metadata(from)?.len();
    let copied = std::fs::copy(from, to)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(to, std::fs::Permissions::from_mode(0o600))?;
    }
    if copied != expected || std::fs::metadata(to)?.len() != expected {
        return Err(std::io::Error::other("The copy of the database is not complete."));
    }
    Ok(())
}

fn rename_when_free(from: &Path, to: &Path) -> std::io::Result<()> {
    let mut tries = 1;
    loop {
        match std::fs::rename(from, to) {
            Err(_) if cfg!(windows) && tries < RENAME_TRIES => {
                tries += 1;
                std::thread::sleep(RENAME_PAUSE);
            }
            result => return result,
        }
    }
}

fn copy_files(user_data_path: &Path) -> Vec<(String, PathBuf)> {
    let Ok(entries) = std::fs::read_dir(user_data_path) else { return Vec::new() };
    entries
        .flatten()
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_file()))
        .filter_map(|entry| Some((entry.file_name().to_str()?.strip_prefix(COPY_PREFIX)?.to_string(), entry.path())))
        .collect()
}

fn is_unfinished(name: &str) -> bool {
    ["", "-wal", "-shm", "-journal"].iter().any(|side| name.strip_suffix(side).is_some_and(|name| name.ends_with(UNFINISHED_SUFFIX)))
}

fn finished_copies(user_data_path: &Path) -> Vec<PathBuf> {
    copy_files(user_data_path)
        .into_iter()
        .filter(|(name, _)| !is_unfinished(name) && !["-wal", "-shm", "-journal"].iter().any(|side| name.ends_with(side)))
        .map(|(_, path)| path)
        .collect()
}

fn remove_unfinished_copies(user_data_path: &Path) {
    for (_, path) in copy_files(user_data_path).into_iter().filter(|(name, _)| is_unfinished(name)) {
        if let Err(error) = std::fs::remove_file(&path) {
            tracing::warn!(copy = %path.display(), %error, "an unfinished copy of the database was not removed");
        }
    }
}

fn remove_with_side_files(unfinished: &Path) {
    for side in ["", "-wal", "-shm", "-journal"] {
        let _ = std::fs::remove_file(with_suffix(unfinished, side));
    }
}

#[cfg(target_os = "macos")]
fn free_bytes_for_full_copy(_folder: &Path) -> Option<u64> {
    None
}

#[cfg(all(unix, not(target_os = "macos")))]
#[allow(clippy::unnecessary_cast)]
fn free_bytes_for_full_copy(folder: &Path) -> Option<u64> {
    let stat = nix::sys::statvfs::statvfs(folder).ok()?;
    (stat.blocks_available() as u64).checked_mul(stat.fragment_size() as u64)
}

#[cfg(windows)]
#[link(name = "kernel32")]
#[allow(unsafe_code)]
unsafe extern "system" {
    fn GetDiskFreeSpaceExW(directory: *const u16, available_to_caller: *mut u64, total: *mut u64, total_free: *mut u64) -> i32;
}

#[cfg(windows)]
#[allow(unsafe_code)]
fn free_bytes_for_full_copy(folder: &Path) -> Option<u64> {
    use std::os::windows::ffi::OsStrExt;
    let wide: Vec<u16> = folder.as_os_str().encode_wide().chain(std::iter::once(0)).collect();
    let (mut available, mut total, mut total_free) = (0u64, 0u64, 0u64);
    let read = unsafe { GetDiskFreeSpaceExW(wide.as_ptr(), &mut available, &mut total, &mut total_free) } != 0;
    read.then_some(available)
}

#[cfg(not(any(unix, windows)))]
fn free_bytes_for_full_copy(_folder: &Path) -> Option<u64> {
    None
}
