//! `sessionFiles`: the Antigravity CLI cannot delete a session. The files of the sessions that no chat uses (the list of
//! models, a usage text, a profile text) go after the end of its process.
use super::*;
use std::path::{Path, PathBuf};

/// `antigravitySessionFiles`.
fn files_of(app_data: &Path, session: &str) -> Vec<PathBuf> {
    if session.len() != 36 || uuid::Uuid::parse_str(session).is_err() {
        return Vec::new();
    }
    let conversations = app_data.join("conversations");
    let mut files: Vec<PathBuf> =
        [".db", ".db-shm", ".db-wal", ".meta"].iter().map(|end| conversations.join(format!("{session}{end}"))).collect();
    files.push(app_data.join("brain").join(session));
    files.push(app_data.join("annotations").join(format!("{session}.pbtxt")));
    files
}

impl AcpFacade {
    pub(super) fn deletes_sessions(&self) -> bool {
        self.capability(&["agentCapabilities", "sessionCapabilities", "delete"]).is_some()
    }

    /// `#discardedSessions.add`: a session that CodeBot opened for itself. Never the session of a chat.
    pub(super) fn note_helper_session(&self, session: &str) {
        if self.inner.options.gemini.is_some() && !self.deletes_sessions() {
            self.inner.helper_sessions.lock().unwrap().insert(session.to_string());
        }
    }

    /// `#leftoverSessionFiles`, after the end of the process.
    pub(super) async fn remove_helper_sessions(&self) {
        let sessions = std::mem::take(&mut *self.inner.helper_sessions.lock().unwrap());
        let Some(gemini) = self.inner.options.gemini.as_ref().filter(|_| !sessions.is_empty()) else { return };
        let app_data = gemini.app_data.clone();
        let removed = tokio::task::spawn_blocking(move || {
            for file in sessions.iter().flat_map(|session| files_of(&app_data, session)) {
                let _ = if file.is_dir() { std::fs::remove_dir_all(&file) } else { std::fs::remove_file(&file) };
            }
        });
        let _ = removed.await;
    }
}
