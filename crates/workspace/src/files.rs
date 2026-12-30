//! Port of src/main/explorer/explorer-files.ts: roots, list, stat, read, write, create, rename, trash, reveal.
use crate::desktop::Desktop;
use crate::error::{Error, Reason, Result, is_missing_io};
use crate::kinds::{PreviewKind, preview_type_for_name, text_mime_type_for_name};
use crate::limits;
use crate::paths::{self, Root, resolve_entry, resolve_inside, resolve_target, s};
use crate::text::{Encoding, LineEnding, decode_text, encode_text};
use serde::{Deserialize, Serialize};
use std::cmp::Ordering;
use std::fs::Metadata;
use std::io::Read;
use std::path::Path;
use std::sync::Arc;

const RENAME_ATTEMPTS: u32 = 4;
const RENAME_RETRY_MS: u64 = 40;

// ---- Input shapes (match packages/contracts/src/ipc-explorer.ts) ----

#[derive(Debug, Clone, Deserialize)]
pub struct Scope {
    #[serde(rename = "agentId")]
    pub agent_id: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct ListInput {
    pub path: String,
    #[serde(default)]
    pub offset: Option<f64>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct PathInput {
    pub path: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Version {
    #[serde(rename = "modifiedAt")]
    pub modified_at: f64,
    pub size: f64,
}

#[derive(Debug, Clone, Deserialize)]
pub struct WriteInput {
    pub path: String,
    pub content: String,
    pub encoding: Encoding,
    pub bom: bool,
    #[serde(rename = "lineEnding")]
    pub line_ending: LineEnding,
    #[serde(default)]
    pub expected: Option<Version>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct CreateInput {
    pub parent: String,
    pub name: String,
    pub kind: EntryKind,
}

#[derive(Debug, Clone, Deserialize)]
pub struct RenameInput {
    pub path: String,
    pub name: String,
}

// ---- Output shapes ----

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum EntryKind {
    #[serde(rename = "file")]
    File,
    #[serde(rename = "directory")]
    Directory,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Entry {
    pub name: String,
    pub path: String,
    pub kind: EntryKind,
    pub size: u64,
    #[serde(rename = "modifiedAt")]
    pub modified_at: u64,
    pub symlink: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct RootsResult {
    pub roots: Vec<Root>,
    pub separator: &'static str,
}

#[derive(Debug, Clone, Serialize)]
pub struct Directory {
    pub path: String,
    pub entries: Vec<Entry>,
    pub offset: usize,
    pub total: usize,
    pub more: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct TextBody {
    pub content: String,
    pub encoding: Encoding,
    pub bom: bool,
    #[serde(rename = "lineEnding")]
    pub line_ending: LineEnding,
    #[serde(rename = "mixedLineEndings")]
    pub mixed_line_endings: bool,
    #[serde(rename = "readOnly")]
    pub read_only: bool,
    pub truncated: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct FileResult {
    pub path: String,
    pub name: String,
    #[serde(rename = "modifiedAt")]
    pub modified_at: u64,
    pub size: u64,
    #[serde(rename = "mimeType")]
    pub mime_type: String,
    pub kind: &'static str,
    pub text: Option<TextBody>,
    pub url: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(tag = "outcome")]
pub enum WriteResult {
    #[serde(rename = "saved")]
    Saved {
        encoding: Encoding,
        #[serde(rename = "modifiedAt")]
        modified_at: u64,
        size: u64,
    },
    #[serde(rename = "conflict")]
    Conflict {
        exists: bool,
        #[serde(rename = "modifiedAt")]
        modified_at: u64,
        size: u64,
    },
}

// ---- helpers ----

fn modified_at(meta: &Metadata) -> u64 {
    meta.modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn entry_of(path: String, name: String, meta: Option<&Metadata>, symlink: bool) -> Entry {
    let directory = meta.is_some_and(Metadata::is_dir);
    Entry {
        name,
        path,
        kind: if directory { EntryKind::Directory } else { EntryKind::File },
        size: meta.filter(|_| !directory).map_or(0, Metadata::len),
        modified_at: meta.map_or(0, modified_at),
        symlink,
    }
}

fn base_name(path: &Path) -> String {
    path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
}

fn entry_at(path: &Path) -> Result<Entry> {
    let link = std::fs::symlink_metadata(path)?;
    let target = if link.is_symlink() { std::fs::metadata(path).ok() } else { Some(link.clone()) };
    Ok(entry_of(s(path), base_name(path), target.as_ref(), link.is_symlink()))
}

/// Approximation of `Intl.Collator(undefined, { numeric: true, sensitivity: "base" })` for names:
/// punctuation < digits < letters, letters ignore case and accents of Latin-1, digit runs compare by value.
fn rank(c: char) -> (u8, u32) {
    const PUNCT: &str = "_-,;:!?.'\"()[]{}@*/\\&#%`^+<=>|~$";
    if c.is_whitespace() {
        (0, c as u32)
    } else if let Some(i) = PUNCT.find(c) {
        (1, i as u32)
    } else if c.is_ascii_digit() {
        (2, c as u32)
    } else {
        let folded = fold_letter(c);
        (3, folded as u32)
    }
}

fn fold_letter(c: char) -> char {
    let lower = c.to_lowercase().next().unwrap_or(c);
    match lower {
        'à'..='å' => 'a',
        'ç' => 'c',
        'è'..='ë' => 'e',
        'ì'..='ï' => 'i',
        'ñ' => 'n',
        'ò'..='ö' | 'ø' => 'o',
        'ù'..='ü' => 'u',
        'ý' | 'ÿ' => 'y',
        other => other,
    }
}

fn natural_compare(a: &str, b: &str, numeric: bool) -> Ordering {
    let (mut x, mut y) = (a.chars().peekable(), b.chars().peekable());
    loop {
        match (x.peek().copied(), y.peek().copied()) {
            (None, None) => return Ordering::Equal,
            (None, Some(_)) => return Ordering::Less,
            (Some(_), None) => return Ordering::Greater,
            (Some(p), Some(q)) => {
                if numeric && p.is_ascii_digit() && q.is_ascii_digit() {
                    let mut left = String::new();
                    while let Some(&d) = x.peek().filter(|d| d.is_ascii_digit()) {
                        left.push(d);
                        x.next();
                    }
                    let mut right = String::new();
                    while let Some(&d) = y.peek().filter(|d| d.is_ascii_digit()) {
                        right.push(d);
                        y.next();
                    }
                    let (l, r) = (left.trim_start_matches('0'), right.trim_start_matches('0'));
                    let order = l.len().cmp(&r.len()).then_with(|| l.cmp(r));
                    if order != Ordering::Equal {
                        return order;
                    }
                } else {
                    let order = rank(p).cmp(&rank(q));
                    if order != Ordering::Equal {
                        return order;
                    }
                    x.next();
                    y.next();
                }
            }
        }
    }
}

pub fn compare_names(a: &str, b: &str) -> Ordering {
    natural_compare(a, b, true).then_with(|| {
        // JS compares UTF-16 code units.
        a.encode_utf16().cmp(b.encode_utf16())
    })
}

/// `String.prototype.localeCompare` (default locale, no numeric option): like `compare_names` without
/// digit runs, and lowercase sorts before uppercase when the letters are otherwise equal.
pub fn locale_compare(a: &str, b: &str) -> Ordering {
    natural_compare(a, b, false).then_with(|| {
        for (x, y) in a.chars().zip(b.chars()) {
            if x != y {
                return if x.is_lowercase() && y.is_uppercase() { Ordering::Less } else if x.is_uppercase() && y.is_lowercase() { Ordering::Greater } else { x.cmp(&y) };
            }
        }
        a.len().cmp(&b.len())
    })
}

fn read_start(path: &Path, length: u64) -> std::io::Result<Vec<u8>> {
    let file = std::fs::File::open(path)?;
    let mut bytes = Vec::new();
    file.take(length).read_to_end(&mut bytes)?;
    Ok(bytes)
}

fn read_text(path: &Path, size: u64) -> Result<Option<TextBody>> {
    let large = size > limits::EDITABLE_BYTES;
    let bytes = read_start(path, if large { limits::TRUNCATED_BYTES } else { size })?;
    let truncated = large || (bytes.len() as u64) < size;
    Ok(decode_text(&bytes, truncated).map(|d| TextBody {
        content: d.content,
        encoding: d.encoding,
        bom: d.bom,
        line_ending: d.line_ending,
        mixed_line_endings: d.mixed_line_endings,
        read_only: truncated,
        truncated,
    }))
}

fn random_hex() -> String {
    use std::hash::{BuildHasher, Hasher};
    static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let mut hasher = std::collections::hash_map::RandomState::new().build_hasher();
    hasher.write_u64(COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed));
    hasher.write_u32(std::process::id());
    format!("{:012x}", hasher.finish() & 0xffff_ffff_ffff)
}

fn replace_file(temporary: &Path, target: &Path) -> std::io::Result<()> {
    let mut attempt = 1u32;
    loop {
        match std::fs::rename(temporary, target) {
            Ok(()) => return Ok(()),
            Err(error) => {
                let retry = matches!(error.kind(), std::io::ErrorKind::PermissionDenied) || cfg!(windows) && error.raw_os_error() == Some(32);
                if attempt >= RENAME_ATTEMPTS || !retry {
                    return Err(error);
                }
                std::thread::sleep(std::time::Duration::from_millis(RENAME_RETRY_MS * u64::from(attempt)));
                attempt += 1;
            }
        }
    }
}

pub fn write_atomic(target: &Path, bytes: &[u8], mode: Option<u32>) -> std::io::Result<()> {
    use std::io::Write;
    let dir = target.parent().unwrap_or(Path::new("."));
    let temporary = dir.join(format!(".{}.{}.tmp", base_name(target), random_hex()));
    let attempt = (|| {
        let mut file = std::fs::OpenOptions::new().write(true).create_new(true).open(&temporary)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        #[cfg(unix)]
        if let Some(mode) = mode {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&temporary, std::fs::Permissions::from_mode(mode & 0o777));
        }
        #[cfg(not(unix))]
        let _ = mode;
        replace_file(&temporary, target)
    })();
    if attempt.is_err() {
        let _ = std::fs::remove_file(&temporary);
    }
    attempt
}

#[cfg(unix)]
fn mode_of(meta: &Metadata) -> Option<u32> {
    use std::os::unix::fs::PermissionsExt;
    Some(meta.permissions().mode())
}
#[cfg(not(unix))]
fn mode_of(_: &Metadata) -> Option<u32> {
    None
}

fn same_file(a: &Metadata, b: &Metadata, a_path: &Path, b_path: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let _ = (a_path, b_path);
        a.ino() == b.ino() && a.dev() == b.dev() && a.ino() != 0
    }
    #[cfg(not(unix))]
    {
        let _ = (a, b);
        a_path.to_string_lossy().to_lowercase() == b_path.to_string_lossy().to_lowercase()
    }
}

/// The file service. Blocking disk work runs in `spawn_blocking`.
#[derive(Clone)]
pub struct Files {
    pub desktop: Arc<dyn Desktop>,
}

impl Files {
    pub fn roots(&self, roots: Vec<Root>) -> RootsResult {
        RootsResult { roots, separator: if std::path::MAIN_SEPARATOR == '\\' { "\\" } else { "/" } }
    }

    pub fn list(&self, roots: &[Root], input: &ListInput) -> Result<Directory> {
        let Resolved2 { path, real } = inside(roots, &input.path)?;
        let read = match std::fs::read_dir(&real) {
            Ok(read) => read,
            Err(error) if is_not_dir(&error) => return Err(Error::not_directory()),
            Err(error) => return Err(error.into()),
        };
        struct Item {
            name: String,
            symlink: bool,
            directory: bool,
        }
        let mut names: Vec<Item> = Vec::new();
        for dirent in read {
            let dirent = dirent?;
            let kind = dirent.file_type()?;
            let name = dirent.file_name().to_string_lossy().into_owned();
            let symlink = kind.is_symlink();
            let directory = kind.is_dir() || (symlink && std::fs::metadata(real.join(&name)).map(|m| m.is_dir()).unwrap_or(false));
            names.push(Item { name, symlink, directory });
        }
        names.sort_by(|a, b| {
            if a.directory == b.directory {
                compare_names(&a.name, &b.name)
            } else if a.directory {
                Ordering::Less
            } else {
                Ordering::Greater
            }
        });
        let offset = (input.offset.unwrap_or(0.0).max(0.0) as usize).min(names.len());
        let page = &names[offset..(offset + limits::DIRECTORY_PAGE).min(names.len())];
        let entries: Vec<Entry> = page
            .iter()
            .map(|item| {
                let meta = std::fs::metadata(real.join(&item.name)).ok();
                entry_of(s(&path.join(&item.name)), item.name.clone(), meta.as_ref(), item.symlink)
            })
            .collect();
        Ok(Directory { path: s(&path), more: offset + entries.len() < names.len(), offset, total: names.len(), entries })
    }

    pub fn stat(&self, roots: &[Root], input: &PathInput) -> Result<Option<Entry>> {
        let attempt: Result<Entry> = (|| {
            let Resolved2 { path, real } = inside(roots, &input.path)?;
            let link = std::fs::symlink_metadata(&path).ok();
            let meta = std::fs::metadata(&real)?;
            Ok(entry_of(s(&path), base_name(&path), Some(&meta), link.is_some_and(|l| l.is_symlink())))
        })();
        match attempt {
            Ok(entry) => Ok(Some(entry)),
            Err(error) if error.is_refused(Reason::Missing) || error.is_missing() => Ok(None),
            Err(error) => Err(error),
        }
    }

    pub fn read(&self, roots: &[Root], input: &PathInput, scope: &Scope) -> Result<FileResult> {
        let Resolved2 { path, real } = inside(roots, &input.path)?;
        let meta = std::fs::metadata(&real)?;
        if !meta.is_file() {
            return Err(Error::not_file());
        }
        let name = base_name(&path);
        let (modified, size) = (modified_at(&meta), meta.len());
        let preview = preview_type_for_name(&name);
        let url = preview
            .filter(|p| matches!(p.kind, PreviewKind::Audio | PreviewKind::Video) || size <= limits::PREVIEW_BYTES)
            .map(|_| file_url(scope, &s(&path), &name, modified, size));
        if let Some(p) = preview.filter(|p| p.kind != PreviewKind::Svg) {
            return Ok(FileResult {
                path: s(&path),
                name,
                modified_at: modified,
                size,
                mime_type: p.mime.to_owned(),
                kind: if url.is_some() { p.kind.as_str() } else { "binary" },
                text: None,
                url,
            });
        }
        let text = read_text(&real, size)?;
        if let Some(p) = preview {
            return Ok(FileResult {
                path: s(&path),
                name,
                modified_at: modified,
                size,
                mime_type: p.mime.to_owned(),
                kind: if text.is_some() { "svg" } else { "binary" },
                text,
                url,
            });
        }
        Ok(FileResult {
            path: s(&path),
            mime_type: if text.is_some() { text_mime_type_for_name(&name).to_owned() } else { "application/octet-stream".to_owned() },
            kind: if text.is_some() { "text" } else { "binary" },
            name,
            modified_at: modified,
            size,
            text,
            url: None,
        })
    }

    pub fn write(&self, roots: &[Root], input: &WriteInput) -> Result<WriteResult> {
        let target = resolve_target(roots, &input.path)?;
        let current = if target.exists { Some(std::fs::metadata(&target.real)?) } else { None };
        if current.as_ref().is_some_and(|c| !c.is_file()) {
            return Err(Error::not_file());
        }
        if let Some(expected) = &input.expected {
            let Some(current) = &current else {
                return Ok(WriteResult::Conflict { exists: false, modified_at: 0, size: 0 });
            };
            if modified_at(current) as f64 != expected.modified_at || current.len() as f64 != expected.size {
                return Ok(WriteResult::Conflict { exists: true, modified_at: modified_at(current), size: current.len() });
            }
        }
        let (bytes, encoding) = encode_text(&input.content, input.encoding, input.bom, input.line_ending);
        write_atomic(&target.real, &bytes, current.as_ref().and_then(mode_of))?;
        let saved = std::fs::metadata(&target.real)?;
        Ok(WriteResult::Saved { encoding, modified_at: modified_at(&saved), size: saved.len() })
    }

    pub fn create(&self, roots: &[Root], input: &CreateInput) -> Result<Entry> {
        let name = paths::require_entry_name(&input.name)?;
        let parent = resolve_inside(roots, &input.parent)?;
        if !std::fs::metadata(&parent.real)?.is_dir() {
            return Err(Error::not_directory());
        }
        let made = match input.kind {
            EntryKind::Directory => std::fs::create_dir(parent.real.join(name)),
            EntryKind::File => std::fs::OpenOptions::new().write(true).create_new(true).open(parent.real.join(name)).map(|_| ()),
        };
        match made {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => return Err(already_exists(name)),
            Err(error) => return Err(error.into()),
        }
        entry_at(&parent.path.join(name))
    }

    pub fn rename(&self, roots: &[Root], input: &RenameInput) -> Result<Entry> {
        let name = paths::require_entry_name(&input.name)?;
        let source = resolve_entry(roots, &input.path)?;
        let from = std::fs::symlink_metadata(&source.real).map_err(|error| {
            if is_missing_io(&error) { Error::missing() } else { error.into() }
        })?;
        let target = source.real.parent().unwrap_or(Path::new("/")).join(name);
        if let Ok(taken) = std::fs::symlink_metadata(&target)
            && !same_file(&taken, &from, &target, &source.real)
        {
            return Err(already_exists(name));
        }
        std::fs::rename(&source.real, &target)?;
        entry_at(&source.path.parent().unwrap_or(Path::new("/")).join(name))
    }

    pub fn trash(&self, roots: &[Root], input: &PathInput) -> Result<()> {
        let entry = resolve_entry(roots, &input.path)?;
        std::fs::symlink_metadata(&entry.real).map_err(|error| if is_missing_io(&error) { Error::missing() } else { error.into() })?;
        self.desktop.trash(&entry.real).map_err(Error::Other)
    }

    pub fn reveal(&self, roots: &[Root], input: &PathInput) -> Result<()> {
        let resolved = resolve_inside(roots, &input.path)?;
        self.desktop.reveal(&resolved.path).map_err(Error::Other)
    }
}

use paths::Resolved as Resolved2;

fn inside(roots: &[Root], input: &str) -> Result<Resolved2> {
    resolve_inside(roots, input)
}

fn is_not_dir(error: &std::io::Error) -> bool {
    #[cfg(unix)]
    {
        error.raw_os_error() == Some(20)
    }
    #[cfg(not(unix))]
    {
        error.kind() == std::io::ErrorKind::NotADirectory
    }
}

fn already_exists(name: &str) -> Error {
    Error::refused(Reason::Exists, format!("A file or folder with the name {name} is in this folder already."))
}

/// `explorerFileUrl` from explorer-protocol.ts (codebot-attachment URL served by the Electron main process).
pub fn file_url(scope: &Scope, path: &str, name: &str, modified_at: u64, size: u64) -> String {
    let query = format!("path={}&v={}-{}", form_encode(path), modified_at, size);
    format!("codebot-attachment://explorer/agent/{}/{}?{}", uri_component(&scope.agent_id), uri_component(name), query)
}

/// `encodeURIComponent`.
fn uri_component(text: &str) -> String {
    let mut out = String::new();
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || b"-_.!~*'()".contains(&byte) {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

/// `URLSearchParams` value encoding (application/x-www-form-urlencoded).
fn form_encode(text: &str) -> String {
    let mut out = String::new();
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || b"*-._".contains(&byte) {
            out.push(byte as char);
        } else if byte == b' ' {
            out.push('+');
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn natural_order() {
        let mut names = vec!["file10", "File2", "file1", "_x", "a b", "B", "a"];
        names.sort_by(|a, b| compare_names(a, b));
        assert_eq!(names, vec!["_x", "a", "a b", "B", "file1", "File2", "file10"]);
    }

    #[test]
    fn url_shape() {
        let url = file_url(&Scope { agent_id: "a 1".into() }, "/w/x y.png", "x y.png", 5, 6);
        assert_eq!(url, "codebot-attachment://explorer/agent/a%201/x%20y.png?path=%2Fw%2Fx+y.png&v=5-6");
    }
}
