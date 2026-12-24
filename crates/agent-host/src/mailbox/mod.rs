//! The mailbox of the agents (`src/backend/mailbox-store.ts`, `mailbox-delivery-gate.ts`): messages, deliveries,
//! queues, attachment drafts, generated files and reactions, kept in the main database.
//!
//! [`Mailbox`] is the host's handle: the store under a lock and the attachment folders. All state changes run on the
//! agent thread, as TypeScript runs them on the event loop: a synchronous change runs in one [`Mailbox::with`], a
//! change that waits for files ([`ops`]) lets go of the lock while the files are copied ([`Io::Spawn`]), as TypeScript
//! awaits, and checks again after.
pub mod channels;
pub mod collate;
pub mod files;
pub mod gate;
pub mod names;
pub mod ops;
pub mod peers;
pub mod ports;
pub mod queries;
pub mod queue_controls;
pub mod service;
pub mod state;
pub mod store;
pub mod sync;

pub use files::AttachmentFiles;
pub use gate::{MailboxDeliveryGate, PreparedDelivery};
pub use ops::{ChannelAttachmentsInput, CommittedChannelAttachments, EnqueueInput, FailedRequestNote, KeptDraft};
pub use store::MailboxStore;

use crate::store::StoreDb;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, RwLock};

/// Connects the mailbox to the host (in `install_parts`): its texts (`redactText` of the delivery errors) go through the
/// app's redactor, with the secrets that the app registered.
pub fn install(host: &Arc<crate::host::AgentHost>) {
    let weak = Arc::downgrade(host);
    let redact: store::Redact = Arc::new(move |text: &str| match weak.upgrade() {
        Some(host) => host.parts().redactor().redact_text(text),
        None => codebot_runtime::redaction::redact_text(text),
    });
    host.mailbox().with(|store| store.use_redactor(redact));
}

/// A check of one text (`hooks.taskOpen(taskId)`).
pub type TextProbe = Arc<dyn Fn(&str) -> bool + Send + Sync>;

/// The mailbox of the host: [`MailboxStore`] under a lock, and its attachment folders.
pub struct Mailbox {
    store: Mutex<MailboxStore>,
    pub(crate) files: AttachmentFiles,
    task_open: RwLock<Option<TextProbe>>,
    sync: sync::SyncState,
    queue: queue_controls::QueueState,
}

impl Mailbox {
    /// The mailbox of `user_data` (drafts in `<userData>/attachment-drafts`, the state file
    /// `<userData>/mailbox.json` for the legacy import), with the transfers of `shared_root` (`<shared>/Transfers`).
    pub fn new(user_data: &Path, shared_root: &Path, db: StoreDb) -> Self {
        Self::with_files(user_data, AttachmentFiles::new(user_data, shared_root), db)
    }

    /// The same with these attachment folders.
    pub fn with_files(user_data: &Path, files: AttachmentFiles, db: StoreDb) -> Self {
        Self { store: Mutex::new(MailboxStore::new(files.clone(), user_data, db)), files, task_open: RwLock::new(None), sync: sync::SyncState::default(),
            queue: queue_controls::QueueState::default(),
        }
    }

    fn lock(&self) -> MutexGuard<'_, MailboxStore> {
        self.store.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Sets `hooks.taskOpen` (AGENT-TASKS), which `mailbox.answerFailedRequest` asks outside the mailbox lock.
    pub fn set_task_open(&self, probe: TextProbe) {
        *self.task_open.write().unwrap_or_else(PoisonError::into_inner) = Some(probe);
    }

    /// The state of `MailboxSync` and the hooks that other parts set for it ([`sync::SyncState`]).
    pub fn sync_state(&self) -> &sync::SyncState {
        &self.sync
    }

    /// The queue controls and the hooks that other parts set for them ([`queue_controls::QueueState`]).
    pub fn queue_state(&self) -> &queue_controls::QueueState {
        &self.queue
    }

    /// `hooks.taskOpen(taskId)` (false while nobody set it).
    pub fn task_open(&self, task_id: &str) -> bool {
        let probe = self.task_open.read().unwrap_or_else(PoisonError::into_inner).clone();
        probe.is_some_and(|probe| probe(task_id))
    }

    /// Runs `work` with the store. Do not call the mailbox again inside, and do not hold the store across an await.
    pub fn with<T>(&self, work: impl FnOnce(&mut MailboxStore) -> T) -> T {
        work(&mut self.lock())
    }

    /// The attachment folders.
    pub fn files(&self) -> &AttachmentFiles {
        &self.files
    }
}

/// Where the file work of an [`ops`] change runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Io {
    /// At once, on the calling thread: the change runs to its end without a wait (tests, [`block_on_inline`]).
    Inline,
    /// On tokio's blocking pool: the agent thread runs other jobs meanwhile, as the TypeScript event loop runs other
    /// handlers while a file call is awaited.
    Spawn,
}

impl Io {
    pub async fn run<T: Send + 'static>(self, work: impl FnOnce() -> T + Send + 'static) -> T {
        match self {
            Io::Inline => work(),
            Io::Spawn => match tokio::task::spawn_blocking(work).await {
                Ok(value) => value,
                Err(error) => std::panic::resume_unwind(error.into_panic()),
            },
        }
    }
}

/// Runs a future of an [`Io::Inline`] change to its end (it never waits).
pub fn block_on_inline<F: std::future::Future>(future: F) -> F::Output {
    let mut future = std::pin::pin!(future);
    let mut context = std::task::Context::from_waker(std::task::Waker::noop());
    match future.as_mut().poll(&mut context) {
        std::task::Poll::Ready(value) => value,
        std::task::Poll::Pending => panic!("an inline mailbox change waited"),
    }
}

static RESTART_ACTIVITY: AtomicU64 = AtomicU64::new(0);

/// `recordRestartActivity()` (`src/backend/restart-activity.ts`).
pub fn record_restart_activity() {
    RESTART_ACTIVITY.fetch_add(1, Ordering::SeqCst);
}

/// `restartActivityGeneration()`.
pub fn restart_activity_generation() -> u64 {
    RESTART_ACTIVITY.load(Ordering::SeqCst)
}

/// `recordAgentRestartActivity(event)`: the events that mean the agents are busy.
pub fn record_agent_restart_activity(event_type: &str) {
    if matches!(
        event_type,
        "turn-started" | "turn-completed" | "queue-changed" | "queue-invalidated" | "channels-changed" | "browser-control-changed"
    ) {
        record_restart_activity();
    }
}
