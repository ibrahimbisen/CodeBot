//! Live boards: a local copy of each board kept in step with velmd through `/sync`, so an agent's edit merges into the
//! same document an open Velm tab is editing (the tab polls `/sync` every second and shows it), conflicts are settled
//! by the CRDT, and every change stays in the board's history.
//!
//! # The sync law (Velm `crates/vellum-web/src/push.rs`, `crates/vellum-app/src/sync.rs`)
//!
//! A request sends this client's own version vector and a delta. The version vector decides what comes back (the
//! server answers with everything this client lacks); the delta is everything this client has that the server did not
//! have at its last answer. An empty delta is a free poll: no save, no restore point.
//!
//! # One copy per board
//!
//! A board is loaded once from `/snapshot` and then only pulled (empty delta) before each call, so a call reads the
//! current board and an edit is based on it. Calls on one board run one at a time (the board's lock); different boards
//! run in parallel. At most [`MAX_BOARDS`] copies are kept; an idle one is dropped after [`IDLE`]. Copies are kept per
//! start of velmd ([`Velmd::start_key`]): after a restart every board is loaded afresh. A call that stopped half way
//! (a failure, or a panic that poisoned the board's lock) drops its copy, so its half-made change is never sent.
//!
//! # A push is checked
//!
//! After a push the reply's version vector must cover every operation this copy holds. It does not when velmd dropped
//! part of the delta as pending: an operation of ours depends on one the server no longer has. That happened on
//! schema-1 boards, whose load-time schema stamp velmd did not save (fixed in Velm's `vellum-store`, coordination.md
//! 17:24; kept as a safety net for older velmd builds). The push then sends the whole history once, which carries the
//! missing operation. A push that still does not land is reported to the agent, and the copy is dropped so the next
//! call starts from the server's board. Every push starts with the delta again, so a large board costs a whole resend
//! only when one is needed.

use std::collections::HashMap;
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant};

use loro::VersionVector;
use vellum_doc::{Board, DocError, Version};

use crate::answer::{Failure, Outcome};
use crate::velmd::{CallError, MAX_SYNC_BODY, Refused, Velmd};

/// Boards kept in memory at once.
pub const MAX_BOARDS: usize = 8;
/// A copy unused for this long is loaded again rather than pulled.
pub const IDLE: Duration = Duration::from_secs(15 * 60);

/// A board in step with velmd.
pub struct Session {
    board: Board,
    /// The server's version vector at its last answer.
    server: VersionVector,
    used: Instant,
}

impl Session {
    pub fn board(&self) -> &Board {
        &self.board
    }
}

type Slot = Arc<Mutex<Option<Session>>>;

/// The copies of this process, by velmd start ([`Velmd::start_key`]) and board id.
#[derive(Default)]
pub struct Boards {
    slots: Mutex<HashMap<(String, String), Slot>>,
}

/// The copies the tools share.
pub static BOARDS: LazyLock<Boards> = LazyLock::new(Boards::default);

/// What a push did.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Pushed {
    /// Something was sent (the call changed the board).
    pub sent: bool,
    /// The delta did not land whole and the whole history was sent.
    pub resent_whole: bool,
}

impl Boards {
    fn slot(&self, start: &str, id: &str) -> Slot {
        let mut slots = self.slots.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(slot) = slots.get(&(start.to_owned(), id.to_owned())) {
            return Arc::clone(slot);
        }
        // Make room: drop the least recently used copies nobody is using right now.
        while slots.len() >= MAX_BOARDS {
            let victim = slots
                .iter()
                .filter(|(_, slot)| Arc::strong_count(slot) == 1)
                .filter_map(|(key, slot)| {
                    let used = slot.try_lock().ok()?.as_ref().map_or(Instant::now() - IDLE, |s| s.used);
                    Some((key.clone(), used))
                })
                .min_by_key(|(_, used)| *used)
                .map(|(key, _)| key);
            match victim {
                Some(key) => {
                    slots.remove(&key);
                }
                // Every copy is in use: go over the cap rather than wait.
                None => break,
            }
        }
        let slot: Slot = Arc::default();
        slots.insert((start.to_owned(), id.to_owned()), Arc::clone(&slot));
        slot
    }

    /// Whether a live copy of board `id` is held for this start of velmd, so the id needs no lookup in the board list.
    pub fn knows(&self, velmd: &Velmd, id: &str) -> bool {
        let slots = self.slots.lock().unwrap_or_else(|e| e.into_inner());
        slots.get(&(velmd.start_key(), id.to_owned())).is_some_and(|slot| {
            slot.try_lock().ok().is_some_and(|session| session.as_ref().is_some_and(|s| s.used.elapsed() <= IDLE))
        })
    }

    /// Forgets every copy (tests; a velmd restart is handled by keying on the URL).
    pub fn clear(&self) {
        self.slots.lock().unwrap_or_else(|e| e.into_inner()).clear();
    }

    /// Runs `work` on the current board `id` and pushes what it changed.
    ///
    /// `work` returns its result or a failure. On a failure nothing is pushed and the copy is dropped, so a half-made
    /// change never reaches the board. Answers the result and what the push did.
    pub fn with_board<T>(
        &self,
        velmd: &Velmd,
        id: &str,
        work: impl FnOnce(&mut Board) -> Outcome<T>,
    ) -> Outcome<(T, Pushed)> {
        let slot = self.slot(&velmd.start_key(), id);
        let mut guard = match slot.lock() {
            Ok(guard) => guard,
            // A call panicked while it held this board: its copy may hold half a change. Drop it, so that change is
            // never sent, and load the board afresh.
            Err(poisoned) => {
                slot.clear_poison();
                let mut guard = poisoned.into_inner();
                *guard = None;
                guard
            }
        };
        let fresh = guard.as_ref().is_none_or(|session| session.used.elapsed() > IDLE);
        if fresh {
            *guard = None;
            *guard = Some(load(velmd, id)?);
        } else if let Some(session) = guard.as_mut()
            && let Err(failure) = pull(velmd, id, session)
        {
            *guard = None;
            return Err(failure);
        }
        let Some(session) = guard.as_mut() else {
            return Err(Failure::new("The board could not be opened. Try again."));
        };
        session.used = Instant::now();

        let before = session.board.version();
        let result = match work(&mut session.board) {
            Ok(result) => result,
            Err(failure) => {
                // Possibly half applied: never push it, and start from the server next time.
                *guard = None;
                return Err(failure);
            }
        };
        if session.board.version() == before {
            return Ok((result, Pushed::default()));
        }
        match push(velmd, id, session) {
            Ok(pushed) => Ok((result, pushed)),
            Err(failure) => {
                *guard = None;
                Err(failure)
            }
        }
    }
}

/// `GET …/snapshot` into a fresh copy.
fn load(velmd: &Velmd, id: &str) -> Outcome<Session> {
    let bytes = velmd.snapshot(id).map_err(|error| board_failure(id, error))?;
    let board = Board::from_bytes(&bytes).map_err(|error| unreadable(id, &error))?;
    // What the server holds is the snapshot, which is this copy's version minus anything `from_bytes` wrote itself:
    // a schema-1 board is stamped with a local commit as it loads, and that commit must go up with the first push.
    let doc = board.crdt();
    let mut server = doc.oplog_vv();
    server.remove(&doc.peer_id());
    Ok(Session { board, server, used: Instant::now() })
}

/// An empty-delta sync: take what others changed.
fn pull(velmd: &Velmd, id: &str, session: &mut Session) -> Outcome<()> {
    let (server, updates) =
        velmd.sync(id, &session.board.version().encode(), &[]).map_err(|error| board_failure(id, error))?;
    if !updates.is_empty() {
        session.board.apply(&updates).map_err(|error| unreadable(id, &error))?;
    }
    session.server = decode_vv(&server)?;
    Ok(())
}

/// Sends what this copy has that the server lacks, and checks that it landed.
fn push(velmd: &Velmd, id: &str, session: &mut Session) -> Outcome<Pushed> {
    let mut pushed = Pushed { sent: true, resent_whole: false };
    let mut whole = false;
    loop {
        let since = if whole { Version::empty() } else { to_version(&session.server) };
        let delta = session.board.export_since(&since).map_err(|error| unreadable(id, &error))?;
        let mine = session.board.crdt().oplog_vv();
        let version = session.board.version().encode();
        if 4 + version.len() + delta.len() > MAX_SYNC_BODY {
            return Err(Failure::new(if whole {
                "Velm did not take all of this change, and the board's history is too large (over 8 MiB) to send again \
                 in one piece. Read the board before you try again: part of the change may be on it."
            } else {
                "This change is too large to send to Velm in one piece (over 8 MiB). Make it in smaller parts."
            }));
        }
        let (server, updates) = velmd.sync(id, &version, &delta).map_err(|error| match error {
            CallError::Refused(Refused { status: 400, reason }) => Failure::new(format!(
                "Velm refused this change ({reason}), so the board is unchanged. Read the board and try again."
            )),
            CallError::Refused(Refused { status: 404, .. }) => no_such_board(id),
            CallError::Refused(Refused { status: 413, .. }) => Failure::new(
                "This change is too large to send to Velm in one piece. Make it in smaller parts.",
            ),
            other => {
                let general = other.into_failure();
                Failure::new(format!(
                    "{} The change may or may not be on the board: read the board before you try again.",
                    general.message
                ))
            }
        })?;
        let server = decode_vv(&server)?;
        if !updates.is_empty() {
            session.board.apply(&updates).map_err(|error| unreadable(id, &error))?;
        }
        session.server = server;
        if session.server.includes_vv(&mine) {
            return Ok(pushed);
        }
        if whole {
            return Err(Failure::new(
                "Velm did not take all of this change: the board server is missing part of the board's history. Some of the change may be on the board; read the board before you try again.",
            ));
        }
        // Not all of it landed: send the whole history once, which carries whatever the server was missing.
        whole = true;
        pushed.resent_whole = true;
    }
}

fn to_version(vv: &VersionVector) -> Version {
    Version::decode(&vv.encode()).unwrap_or_else(|_| Version::empty())
}

fn decode_vv(bytes: &[u8]) -> Outcome<VersionVector> {
    if bytes.is_empty() {
        return Ok(VersionVector::default());
    }
    VersionVector::decode(bytes)
        .map_err(|_| Failure::new("Velm answered with a board version this client cannot read. Try again."))
}

pub(crate) fn no_such_board(id: &str) -> Failure {
    Failure::new(format!("There is no board with the id \"{id}\". Call velm_list_boards to see the boards."))
}

fn board_failure(id: &str, error: CallError) -> Failure {
    match error {
        CallError::Refused(Refused { status: 404, reason }) if reason.contains("holds no snapshot") => Failure::new(
            "That board has never been saved, so it cannot be read yet. Open it in Velm once, then try again.",
        ),
        CallError::Refused(Refused { status: 404, .. }) => no_such_board(id),
        other => other.into_failure(),
    }
}

fn unreadable(id: &str, error: &DocError) -> Failure {
    match error {
        DocError::UnsupportedSchema { .. } => Failure::new(format!(
            "The board \"{id}\" was saved by a newer Velm than these tools understand, so they cannot change it. Update CodeBot."
        )),
        other => Failure::new(format!("The board \"{id}\" could not be read ({other}).")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The board cache is shared across threads (`spawn_blocking` workers).
    #[test]
    fn a_board_can_move_between_threads() {
        fn send<T: Send>() {}
        send::<Board>();
        send::<Session>();
    }

    #[test]
    fn a_loaded_schema_two_board_starts_level_with_the_server() {
        let mut original = Board::new();
        original.set_title("t").unwrap();
        let bytes = original.to_bytes().unwrap();
        let board = Board::from_bytes(&bytes).unwrap();
        let mut server = board.crdt().oplog_vv();
        server.remove(&board.crdt().peer_id());
        assert_eq!(server, original.crdt().oplog_vv());
        assert!(board.export_since(&to_version(&server)).unwrap().len() < 64, "nothing of ours to send");
    }
}
