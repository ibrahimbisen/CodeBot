//! `RemoteAttachmentCache` (`src/main/remote-attachment-cache.ts`): the attachments of the joined servers that were
//! downloaded or uploaded lately, kept in memory.
//!
//! - One download per `[serverId, attachmentId]` runs at a time: later callers wait for it.
//! - A queued download (a preview) waits for one of the server's preview permits. A direct preview call of an entry
//!   that still waits takes its place and runs at once.
//! - Entries expire after the time limit; the oldest are dropped when the bytes go over the limit. An entry over
//!   16 MiB is not kept, except a playable media preview (audio or video) up to the cache limit.
//! - `forget(serverId)` and `clear()` start a new generation: a download that ends later is not kept.
use crate::error::{Failure, Outcome};
use crate::js;
use std::collections::HashMap;
use std::future::Future;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use tokio::sync::{Semaphore, watch};

const CACHE_BYTES: u64 = 64 * 1024 * 1024;
const CACHE_ENTRY_BYTES: u64 = 16 * 1024 * 1024;
const CACHE_MEDIA_BYTES: u64 = CACHE_BYTES;

/// `RemoteAttachmentCacheLimits`.
#[derive(Debug, Clone, Copy)]
pub struct Limits {
    pub bytes: u64,
    pub ttl_ms: f64,
    pub previews_per_server: usize,
}

/// `FILE_LIMITS`.
pub const FILE_LIMITS: Limits = Limits { bytes: CACHE_BYTES, ttl_ms: 10.0 * 60_000.0, previews_per_server: 2 };

/// `REMOTE_ATTACHMENT_PREVIEW_LIMITS`.
pub const PREVIEW_LIMITS: Limits =
    Limits { bytes: 48 * 1024 * 1024, ttl_ms: 60.0 * 60_000.0, previews_per_server: 6 };

/// `RemoteAttachment`: the bytes, the file name and the MIME type.
#[derive(Debug, Clone, PartialEq)]
pub struct Attachment {
    pub bytes: Arc<Vec<u8>>,
    pub name: String,
    pub mime_type: String,
}

/// `playableMediaKind(mimeType) !== null`.
fn playable(mime_type: &str) -> bool {
    mime_type.starts_with("audio/") || mime_type.starts_with("video/")
}

/// `canAnswerRemoteRanges(attachment)`.
pub fn can_answer_ranges(attachment: &Attachment) -> bool {
    playable(&attachment.mime_type) && attachment.bytes.len() as u64 <= CACHE_MEDIA_BYTES
}

/// `JSON.stringify([serverId, attachmentId])`.
pub fn key(server_id: &str, attachment_id: &str) -> String {
    codebot_team::js::stringify(&serde_json::json!([server_id, attachment_id]))
}

type Request = watch::Sender<Option<Outcome<Attachment>>>;

struct Pending {
    server_id: String,
    request: Arc<Request>,
    waiting: Arc<AtomicBool>,
}

struct Entry {
    server_id: String,
    attachment: Attachment,
    stored_at: f64,
    order: u64,
}

#[derive(Default)]
struct State {
    entries: HashMap<String, Entry>,
    next_order: u64,
    pending: HashMap<String, Pending>,
    permits: HashMap<String, Arc<Semaphore>>,
    generations: HashMap<String, u64>,
    epoch: u64,
    bytes: u64,
}

/// A generation of a server's cache (`${epoch}:${generation}`).
pub type Generation = (u64, u64);

impl State {
    fn generation(&self, server_id: &str) -> Generation {
        (self.epoch, self.generations.get(server_id).copied().unwrap_or(0))
    }

    fn delete(&mut self, key: &str) {
        if let Some(entry) = self.entries.remove(key) {
            self.bytes -= entry.attachment.bytes.len() as u64;
        }
    }

    fn remove_expired(&mut self, now: f64, ttl_ms: f64) {
        let expired: Vec<String> =
            self.entries.iter().filter(|(_, entry)| now - entry.stored_at >= ttl_ms).map(|(key, _)| key.clone()).collect();
        for key in expired {
            self.delete(&key);
        }
    }

    fn oldest_first(&self) -> Vec<String> {
        let mut keys: Vec<(&String, u64)> = self.entries.iter().map(|(key, entry)| (key, entry.order)).collect();
        keys.sort_by_key(|(_, order)| *order);
        keys.into_iter().map(|(key, _)| key.clone()).collect()
    }
}

/// `RemoteAttachmentCache`.
pub struct AttachmentCache {
    state: Mutex<State>,
    limits: Limits,
    now: fn() -> f64,
}

fn lock(state: &Mutex<State>) -> std::sync::MutexGuard<'_, State> {
    state.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// The awaited result of a pending download (`Deferred.await(request)`).
async fn wait(request: &Request) -> Outcome<Attachment> {
    let mut receiver = request.subscribe();
    match receiver.wait_for(Option::is_some).await {
        Ok(value) => value.clone().unwrap_or_else(|| Err(Failure::text("error.remote.connectionCancelled"))),
        Err(_) => Err(Failure::text("error.remote.connectionCancelled")),
    }
}

/// `Deferred.done(request, exit)`: only the first result counts.
fn done(request: &Request, result: Outcome<Attachment>) {
    request.send_if_modified(|value| {
        if value.is_some() {
            return false;
        }
        *value = Some(result);
        true
    });
}

/// The end of `#settle` when its fiber ends without a result (the caller dropped it): the waiting callers fail as
/// Electron's interrupted ones do, and the pending entry goes away.
struct Settling<'a> {
    cache: &'a AttachmentCache,
    key: &'a str,
    request: &'a Arc<Request>,
}

impl Drop for Settling<'_> {
    fn drop(&mut self) {
        done(self.request, Err(Failure::text("error.remote.connectionCancelled")));
        let mut state = lock(&self.cache.state);
        if state.pending.get(self.key).is_some_and(|pending| Arc::ptr_eq(&pending.request, self.request)) {
            state.pending.remove(self.key);
        }
    }
}

enum Plan {
    Hit(Attachment),
    Wait(Arc<Request>),
    Jump(Arc<Request>, Generation),
    New(Arc<Request>, Arc<AtomicBool>, Generation),
}

impl AttachmentCache {
    pub fn new(limits: Limits) -> Self {
        Self::with_clock(limits, js::now_ms)
    }

    pub fn with_clock(limits: Limits, now: fn() -> f64) -> Self {
        Self { state: Mutex::new(State::default()), limits, now }
    }

    /// `get(serverId, attachmentId, download, preview, queued)`.
    pub async fn get<F, Fut>(
        &self,
        server_id: &str,
        attachment_id: &str,
        download: F,
        preview: bool,
        queued: bool,
    ) -> Outcome<Attachment>
    where
        F: FnOnce() -> Fut,
        Fut: Future<Output = Outcome<Attachment>>,
    {
        let key = key(server_id, attachment_id);
        let plan = {
            let mut state = lock(&self.state);
            state.remove_expired((self.now)(), self.limits.ttl_ms);
            if state.entries.contains_key(&key) {
                state.next_order += 1;
                let order = state.next_order;
                let entry = state.entries.get_mut(&key).map(|entry| {
                    entry.order = order;
                    entry.attachment.clone()
                });
                Plan::Hit(entry.unwrap_or_else(|| unreachable!("the entry was checked")))
            } else {
                let generation = state.generation(server_id);
                match state.pending.get(&key) {
                    Some(pending) if queued || !preview || !pending.waiting.load(Ordering::SeqCst) => {
                        Plan::Wait(Arc::clone(&pending.request))
                    }
                    Some(pending) => {
                        pending.waiting.store(false, Ordering::SeqCst);
                        Plan::Jump(Arc::clone(&pending.request), generation)
                    }
                    None => {
                        let request = Arc::new(watch::channel(None).0);
                        let waiting = Arc::new(AtomicBool::new(queued));
                        state.pending.insert(key.clone(), Pending {
                            server_id: server_id.to_string(),
                            request: Arc::clone(&request),
                            waiting: Arc::clone(&waiting),
                        });
                        Plan::New(request, waiting, generation)
                    }
                }
            }
        };
        match plan {
            Plan::Hit(attachment) => Ok(attachment),
            Plan::Wait(request) => wait(&request).await,
            Plan::Jump(request, generation) => {
                self.settle(&key, server_id, generation, &request, download(), preview).await
            }
            Plan::New(request, waiting, generation) if queued => {
                let permits = self.permits(server_id);
                let guarded = async {
                    let _permit = permits.acquire_owned().await;
                    if !waiting.swap(false, Ordering::SeqCst) {
                        return std::future::pending().await;
                    }
                    download().await
                };
                let transfer = async {
                    tokio::select! {
                        result = guarded => result,
                        result = wait(&request) => result,
                    }
                };
                self.settle(&key, server_id, generation, &request, transfer, preview).await
            }
            Plan::New(request, _, generation) => {
                self.settle(&key, server_id, generation, &request, download(), preview).await
            }
        }
    }

    /// `#settle(key, serverId, generation, request, transfer, preview)`.
    async fn settle(
        &self,
        key: &str,
        server_id: &str,
        generation: Generation,
        request: &Arc<Request>,
        transfer: impl Future<Output = Outcome<Attachment>>,
        preview: bool,
    ) -> Outcome<Attachment> {
        let guard = Settling { cache: self, key, request };
        let result = transfer.await;
        if let Ok(attachment) = &result {
            let mut state = lock(&self.state);
            if state.generation(server_id) == generation {
                self.store(&mut state, key, server_id, attachment.clone(), preview);
            }
        }
        done(request, result.clone());
        drop(guard);
        result
    }

    fn permits(&self, server_id: &str) -> Arc<Semaphore> {
        let mut state = lock(&self.state);
        Arc::clone(
            state
                .permits
                .entry(server_id.to_string())
                .or_insert_with(|| Arc::new(Semaphore::new(self.limits.previews_per_server))),
        )
    }

    /// The generation `holdUpload(serverId)` remembers.
    pub fn hold_upload(&self, server_id: &str) -> Generation {
        lock(&self.state).generation(server_id)
    }

    /// The keep function of `holdUpload`: the uploaded attachment is kept if the server's cache was not forgotten
    /// since.
    pub fn keep_upload(&self, server_id: &str, generation: Generation, attachment_id: &str, attachment: Attachment) {
        let mut state = lock(&self.state);
        if state.generation(server_id) == generation {
            self.store(&mut state, &key(server_id, attachment_id), server_id, attachment, false);
        }
    }

    /// `forget(serverId)`.
    pub fn forget(&self, server_id: &str) {
        let mut state = lock(&self.state);
        *state.generations.entry(server_id.to_string()).or_insert(0) += 1;
        let keys: Vec<String> = state
            .entries
            .iter()
            .filter(|(_, entry)| entry.server_id == server_id)
            .map(|(key, _)| key.clone())
            .collect();
        for key in keys {
            state.delete(&key);
        }
        state.pending.retain(|_, pending| pending.server_id != server_id);
    }

    /// `clear()`.
    pub fn clear(&self) {
        let mut state = lock(&self.state);
        state.epoch += 1;
        state.entries.clear();
        state.pending.clear();
        state.bytes = 0;
    }

    /// `#store(key, serverId, attachment, preview)`.
    fn store(&self, state: &mut State, key: &str, server_id: &str, attachment: Attachment, preview: bool) {
        let size = attachment.bytes.len() as u64;
        if size > CACHE_ENTRY_BYTES && !(preview && can_answer_ranges(&attachment)) {
            return;
        }
        let now = (self.now)();
        state.remove_expired(now, self.limits.ttl_ms);
        state.delete(key);
        for oldest in state.oldest_first() {
            if state.bytes + size <= self.limits.bytes {
                break;
            }
            state.delete(&oldest);
        }
        state.next_order += 1;
        let order = state.next_order;
        state.entries.insert(key.to_string(), Entry { server_id: server_id.to_string(), attachment, stored_at: now, order });
        state.bytes += size;
    }

    #[cfg(test)]
    pub(crate) fn cached(&self) -> Vec<String> {
        lock(&self.state).oldest_first()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    fn attachment(size: usize, mime_type: &str) -> Attachment {
        Attachment { bytes: Arc::new(vec![1; size]), name: "a".into(), mime_type: mime_type.into() }
    }

    #[tokio::test]
    async fn one_download_runs_and_later_callers_share_it() {
        let cache = Arc::new(AttachmentCache::new(FILE_LIMITS));
        let runs = Arc::new(AtomicUsize::new(0));
        let (release, released) = tokio::sync::oneshot::channel::<()>();
        let first = {
            let (cache, runs) = (Arc::clone(&cache), Arc::clone(&runs));
            tokio::spawn(async move {
                cache
                    .get(
                        "s",
                        "a",
                        || async move {
                            runs.fetch_add(1, Ordering::SeqCst);
                            let _ = released.await;
                            Ok(attachment(3, "text/plain"))
                        },
                        false,
                        false,
                    )
                    .await
            })
        };
        tokio::task::yield_now().await;
        let second = {
            let (cache, runs) = (Arc::clone(&cache), Arc::clone(&runs));
            tokio::spawn(async move {
                cache
                    .get(
                        "s",
                        "a",
                        || async move {
                            runs.fetch_add(1, Ordering::SeqCst);
                            Ok(attachment(9, "text/plain"))
                        },
                        false,
                        false,
                    )
                    .await
            })
        };
        tokio::task::yield_now().await;
        release.send(()).unwrap();
        assert_eq!(first.await.unwrap().unwrap().bytes.len(), 3);
        assert_eq!(second.await.unwrap().unwrap().bytes.len(), 3);
        assert_eq!(runs.load(Ordering::SeqCst), 1);
        let cached = cache.get("s", "a", || async { Err(Failure::plain("not called")) }, false, false).await.unwrap();
        assert_eq!(cached.bytes.len(), 3);
    }

    #[tokio::test]
    async fn large_entries_and_old_entries_are_dropped() {
        let cache = AttachmentCache::new(FILE_LIMITS);
        let big = 17 * 1024 * 1024;
        cache.get("s", "big", || async move { Ok(attachment(big, "text/plain")) }, false, false).await.unwrap();
        assert!(cache.cached().is_empty());
        cache.get("s", "video", || async move { Ok(attachment(big, "video/mp4")) }, true, false).await.unwrap();
        assert_eq!(cache.cached(), vec![key("s", "video")]);
        let part = 15 * 1024 * 1024;
        for id in ["a", "b", "c"] {
            cache.get("s", id, || async move { Ok(attachment(part, "text/plain")) }, false, false).await.unwrap();
        }
        assert_eq!(cache.cached(), vec![key("s", "video"), key("s", "a"), key("s", "b"), key("s", "c")]);
        cache.get("s", "a", || async { Err(Failure::plain("cached")) }, false, false).await.unwrap();
        cache.get("s", "d", || async move { Ok(attachment(part, "text/plain")) }, false, false).await.unwrap();
        cache.get("s", "e", || async move { Ok(attachment(part, "text/plain")) }, false, false).await.unwrap();
        assert_eq!(cache.cached(), vec![key("s", "c"), key("s", "a"), key("s", "d"), key("s", "e")]);
    }

    #[tokio::test]
    async fn a_forgotten_server_keeps_nothing_and_failures_reach_every_caller() {
        let cache = AttachmentCache::new(FILE_LIMITS);
        let generation = cache.hold_upload("s");
        cache.forget("s");
        cache.keep_upload("s", generation, "u", attachment(1, "image/png"));
        assert!(cache.cached().is_empty());
        let generation = cache.hold_upload("s");
        cache.keep_upload("s", generation, "u", attachment(1, "image/png"));
        assert_eq!(cache.cached(), vec![key("s", "u")]);
        let failed = cache.get("s", "x", || async { Err(Failure::plain("broken")) }, false, false).await;
        assert_eq!(failed, Err(Failure::plain("broken")));
        assert_eq!(cache.cached(), vec![key("s", "u")]);
    }

    #[tokio::test]
    async fn previews_wait_for_a_permit() {
        let limits = Limits { previews_per_server: 1, ..PREVIEW_LIMITS };
        let cache = Arc::new(AttachmentCache::new(limits));
        let (release, released) = tokio::sync::oneshot::channel::<()>();
        let first = {
            let cache = Arc::clone(&cache);
            tokio::spawn(async move {
                cache
                    .get(
                        "s",
                        "a",
                        || async move {
                            let _ = released.await;
                            Ok(attachment(1, "image/png"))
                        },
                        true,
                        true,
                    )
                    .await
            })
        };
        tokio::task::yield_now().await;
        let started = Arc::new(AtomicBool::new(false));
        let second = {
            let (cache, started) = (Arc::clone(&cache), Arc::clone(&started));
            tokio::spawn(async move {
                cache
                    .get(
                        "s",
                        "b",
                        || async move {
                            started.store(true, Ordering::SeqCst);
                            Ok(attachment(2, "image/png"))
                        },
                        true,
                        true,
                    )
                    .await
            })
        };
        tokio::task::yield_now().await;
        assert!(!started.load(Ordering::SeqCst));
        let jumped = cache.get("s", "b", || async { Ok(attachment(5, "image/png")) }, true, false).await.unwrap();
        assert_eq!(jumped.bytes.len(), 5);
        assert_eq!(second.await.unwrap().unwrap().bytes.len(), 5);
        release.send(()).unwrap();
        assert_eq!(first.await.unwrap().unwrap().bytes.len(), 1);
        assert!(!started.load(Ordering::SeqCst));
    }
}
