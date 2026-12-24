//! `RemotePictureCache` (`src/main/remote-picture-cache.ts`): the agent and channel pictures of the joined servers,
//! saved under `<userData>/remote-pictures/<sha256(account)>/<sha256(serverId)>/` (each hash: 32 hex characters), one
//! account folder at a time, at most 400 pictures per server (the oldest go first). A file is
//! `<sha256(JSON.stringify([kind, id]))>.<sha256(version)>.<png|jpg|webp>`.
//!
//! A write is dropped when the server was forgotten (or the cache cleared) after its download started (`token`).
use serde_json::json;
use sha2::Digest;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};

/// `REMOTE_PICTURES_PER_SERVER`.
const REMOTE_PICTURES_PER_SERVER: usize = 400;
/// `AVATAR_MIME_TYPES`.
const AVATAR_MIME_TYPES: [&str; 3] = ["image/png", "image/jpeg", "image/webp"];

/// `RemotePicture`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Picture {
    pub bytes: Vec<u8>,
    pub mime_type: String,
}

/// `RemotePictureKey`: `kind` is `agent`, `channel` or `server`.
#[derive(Debug, Clone)]
pub struct PictureKey {
    pub account: String,
    pub server_id: String,
    pub kind: &'static str,
    pub id: String,
    pub version: String,
}

#[derive(Default)]
struct State {
    generations: HashMap<String, u64>,
    epoch: u64,
    account: Option<String>,
}

/// `RemotePictureCache`.
pub struct PictureCache {
    root: PathBuf,
    state: Mutex<State>,
    /// `#changes`: one write, forget or clear at a time.
    changes: tokio::sync::Mutex<()>,
}

/// `hash(value)`: the first 32 hex characters of the SHA-256.
pub fn hash(value: &str) -> String {
    let digest = sha2::Sha256::digest(value.as_bytes());
    digest.iter().map(|byte| format!("{byte:02x}")).collect::<String>()[..32].to_string()
}

/// `isAvatarMimeType(value)`.
pub fn is_avatar_mime_type(value: &str) -> bool {
    AVATAR_MIME_TYPES.contains(&value)
}

/// `avatarFileExtension(mimeType)`.
fn extension(mime_type: &str) -> &'static str {
    match mime_type {
        "image/png" => "png",
        "image/jpeg" => "jpg",
        _ => "webp",
    }
}

/// `pictureHash(key)`.
fn picture_hash(key: &PictureKey) -> String {
    hash(&codebot_team::js::stringify(&json!([key.kind, key.id])))
}

/// `fileName(key, mimeType)`.
fn file_name(key: &PictureKey, mime_type: &str) -> String {
    format!("{}.{}.{}", picture_hash(key), hash(&key.version), extension(mime_type))
}

impl PictureCache {
    pub fn new(root: PathBuf) -> Self {
        Self { root, state: Mutex::new(State::default()), changes: tokio::sync::Mutex::new(()) }
    }

    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// `token(serverId)`.
    pub fn token(&self, server_id: &str) -> String {
        let state = self.state();
        format!("{}:{}", state.epoch, state.generations.get(server_id).copied().unwrap_or(0))
    }

    /// `#serverDirectory(account, serverId)` (`account` already hashed).
    fn server_directory(&self, account: &str, server_id: &str) -> PathBuf {
        self.root.join(account).join(hash(server_id))
    }

    /// `read(key)`: the saved picture of the version, in the order of `AVATAR_MIME_TYPES`, if it is a valid image.
    pub async fn read(&self, key: &PictureKey) -> Option<Picture> {
        let directory = self.server_directory(&hash(&key.account), &key.server_id);
        let names: Vec<(&'static str, PathBuf)> =
            AVATAR_MIME_TYPES.iter().map(|mime| (*mime, directory.join(file_name(key, mime)))).collect();
        tokio::task::spawn_blocking(move || {
            names.into_iter().find_map(|(mime_type, path)| {
                let bytes = std::fs::read(path).ok()?;
                codebot_account::inputs::is_valid_avatar_image(mime_type, &bytes)
                    .then(|| Picture { bytes, mime_type: mime_type.to_string() })
            })
        })
        .await
        .ok()
        .flatten()
    }

    /// `write(key, picture, token)`: saves a valid picture unless the token is old. Failures are ignored.
    pub async fn write(&self, key: &PictureKey, picture: &Picture, token: &str) {
        if !is_avatar_mime_type(&picture.mime_type)
            || !codebot_account::inputs::is_valid_avatar_image(&picture.mime_type, &picture.bytes)
        {
            return;
        }
        let _change = self.changes.lock().await;
        if self.token(&key.server_id) != token {
            return;
        }
        let account = hash(&key.account);
        let keep_only = self.state().account.as_deref() != Some(account.as_str());
        let root = self.root.clone();
        let directory = self.server_directory(&account, &key.server_id);
        let name = file_name(key, &picture.mime_type);
        let prefix = format!("{}.", picture_hash(key));
        let bytes = picture.bytes.clone();
        let kept_account = account.clone();
        let written = tokio::task::spawn_blocking(move || -> std::io::Result<()> {
            if keep_only {
                for entry in std::fs::read_dir(&root).into_iter().flatten().flatten() {
                    if entry.file_name().to_string_lossy() != kept_account {
                        remove_entry(&entry.path());
                    }
                }
            }
            std::fs::create_dir_all(&directory)?;
            let temporary = directory.join(format!("{}.tmp", uuid::Uuid::new_v4()));
            let saved = std::fs::write(&temporary, &bytes).and_then(|()| std::fs::rename(&temporary, directory.join(&name)));
            let _ = std::fs::remove_file(&temporary);
            saved?;
            let names: Vec<String> = std::fs::read_dir(&directory)?
                .flatten()
                .map(|entry| entry.file_name().to_string_lossy().into_owned())
                .filter(|entry| *entry != name)
                .collect();
            let (older, others): (Vec<String>, Vec<String>) = names.into_iter().partition(|entry| entry.starts_with(&prefix));
            let extra = (others.len() + 1).saturating_sub(REMOTE_PICTURES_PER_SERVER);
            let oldest = if extra > 0 { by_age(&directory, others).into_iter().take(extra).collect() } else { Vec::new() };
            for entry in older.into_iter().chain(oldest) {
                let _ = std::fs::remove_file(directory.join(entry));
            }
            Ok(())
        })
        .await;
        // `#keepOnly` remembers the account once its folders are gone, before the write itself can fail.
        if keep_only && written.is_ok() {
            self.state().account = Some(account);
        }
    }

    /// `forget(serverId)`: the server's folder in every account folder; running downloads of it are not saved.
    pub async fn forget(&self, server_id: &str) {
        self.forget_downloads(server_id);
        self.remove_server(server_id).await;
    }

    /// The synchronous part of `forget`: the downloads of the server that run now are not saved.
    pub fn forget_downloads(&self, server_id: &str) {
        *self.state().generations.entry(server_id.to_string()).or_insert(0) += 1;
    }

    /// The files part of `forget`, after [`Self::forget_downloads`].
    pub async fn remove_server(&self, server_id: &str) {
        let _change = self.changes.lock().await;
        let root = self.root.clone();
        let folder = hash(server_id);
        let _ = tokio::task::spawn_blocking(move || {
            for account in std::fs::read_dir(&root).into_iter().flatten().flatten() {
                remove_entry(&account.path().join(&folder));
            }
        })
        .await;
    }

    /// `clear()`: every saved picture; running downloads are not saved.
    pub async fn clear(&self) {
        {
            let mut state = self.state();
            state.epoch += 1;
            state.account = None;
        }
        let _change = self.changes.lock().await;
        let root = self.root.clone();
        let _ = tokio::task::spawn_blocking(move || remove_entry(&root)).await;
    }
}

/// `rm(path, { recursive: true, force: true })`.
fn remove_entry(path: &Path) {
    match std::fs::symlink_metadata(path) {
        Ok(metadata) if metadata.is_dir() => {
            let _ = std::fs::remove_dir_all(path);
        }
        Ok(_) => {
            let _ = std::fs::remove_file(path);
        }
        Err(_) => {}
    }
}

/// `byAge(directory, names)`: oldest first (a file that cannot be read counts as the oldest).
fn by_age(directory: &Path, names: Vec<String>) -> Vec<String> {
    let mut aged: Vec<(f64, String)> = names
        .into_iter()
        .map(|name| {
            let time = std::fs::metadata(directory.join(&name))
                .and_then(|metadata| metadata.modified())
                .ok()
                .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
                .map_or(0.0, |time| time.as_secs_f64() * 1000.0);
            (time, name)
        })
        .collect();
    aged.sort_by(|left, right| left.0.total_cmp(&right.0));
    aged.into_iter().map(|(_, name)| name).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const PNG: [u8; 9] = [0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0x00];

    fn key(account: &str, server: &str, id: &str, version: &str) -> PictureKey {
        PictureKey {
            account: account.into(),
            server_id: server.into(),
            kind: "agent",
            id: id.into(),
            version: version.into(),
        }
    }

    fn png() -> Picture {
        Picture { bytes: PNG.to_vec(), mime_type: "image/png".into() }
    }

    #[test]
    fn the_names_are_those_of_the_typescript_cache() {
        // `createHash("sha256").update("abc").digest("hex").slice(0, 32)`.
        assert_eq!(hash("abc"), "ba7816bf8f01cfea414140de5dae2223");
        let name = file_name(&key("a", "s", "x", "1"), "image/jpeg");
        assert_eq!(name, format!("{}.{}.jpg", hash("[\"agent\",\"x\"]"), hash("1")));
    }

    #[tokio::test]
    async fn a_saved_picture_is_read_until_its_server_is_forgotten() {
        let folder = tempfile::tempdir().unwrap();
        let cache = PictureCache::new(folder.path().join("remote-pictures"));
        let first = key("olive@example.com", "s1", "a-1", "v1");
        assert_eq!(cache.read(&first).await, None);
        cache.write(&first, &png(), &cache.token("s1")).await;
        assert_eq!(cache.read(&first).await, Some(png()));
        assert_eq!(cache.read(&key("olive@example.com", "s1", "a-1", "v2")).await, None);
        // A newer version replaces the older file of the same picture.
        let second = key("olive@example.com", "s1", "a-1", "v2");
        cache.write(&second, &png(), &cache.token("s1")).await;
        assert_eq!(cache.read(&first).await, None);
        assert_eq!(cache.read(&second).await, Some(png()));
        // A token from before `forget` does not save.
        let token = cache.token("s1");
        cache.forget("s1").await;
        assert_eq!(cache.read(&second).await, None);
        cache.write(&second, &png(), &token).await;
        assert_eq!(cache.read(&second).await, None);
        // Not an image: not saved.
        cache.write(&second, &Picture { bytes: b"text".to_vec(), mime_type: "image/png".into() }, &cache.token("s1")).await;
        assert_eq!(cache.read(&second).await, None);
    }

    #[tokio::test]
    async fn another_account_replaces_the_saved_pictures_and_clear_removes_all() {
        let folder = tempfile::tempdir().unwrap();
        let root = folder.path().join("remote-pictures");
        let cache = PictureCache::new(root.clone());
        let olive = key("olive@example.com", "s1", "a-1", "v1");
        let max = key("max@example.com", "s1", "a-1", "v1");
        cache.write(&olive, &png(), &cache.token("s1")).await;
        cache.write(&max, &png(), &cache.token("s1")).await;
        assert_eq!(cache.read(&olive).await, None);
        assert_eq!(cache.read(&max).await, Some(png()));
        let token = cache.token("s1");
        cache.clear().await;
        assert!(!root.exists());
        cache.write(&max, &png(), &token).await;
        assert!(!root.exists());
    }
}
