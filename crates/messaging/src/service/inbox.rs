use super::status_posts::write_atomically;
use crate::js::now_ms;
use crate::types::{InboundMessage, Platform};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

pub const INBOX_FOLDER: &str = "messaging-inbox";
const KEEP_MS: i64 = 24 * 60 * 60 * 1000;
const KEEP_WHATSAPP_MS: i64 = 30 * 60 * 1000;

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Entry {
    connection_id: String,
    received_at: i64,
    message: InboundMessage,
}

pub(crate) struct Kept {
    pub(crate) path: PathBuf,
    pub(crate) message: InboundMessage,
}

pub(crate) async fn keep(
    folder: &Path,
    connection_id: &str,
    message: &InboundMessage,
) -> Option<PathBuf> {
    let received_at = now_ms();
    let path = folder.join(format!("{received_at:015}-{}.json", uuid::Uuid::new_v4()));
    let entry = Entry {
        connection_id: connection_id.to_string(),
        received_at,
        message: message.clone(),
    };
    let target = path.clone();
    let written = tokio::task::spawn_blocking(move || {
        let text = serde_json::to_vec(&entry).map_err(|_| "encode")?;
        write_atomically(&target, &text).map_err(|(operation, _)| operation)
    })
    .await
    .unwrap_or(Err("task"));
    match written {
        Ok(()) => Some(path),
        Err(operation) => {
            tracing::warn!(operation, "A chat message could not be kept for a restart.");
            None
        }
    }
}

pub(crate) async fn waiting(folder: &Path, connection_id: &str, platform: Platform) -> Vec<Kept> {
    let own_keep = if platform == Platform::Whatsapp {
        KEEP_WHATSAPP_MS
    } else {
        KEEP_MS
    };
    let folder = folder.to_path_buf();
    let connection_id = connection_id.to_string();
    tokio::task::spawn_blocking(move || read_waiting(&folder, &connection_id, own_keep, now_ms()))
        .await
        .unwrap_or_default()
}

fn read_waiting(folder: &Path, connection_id: &str, own_keep: i64, now: i64) -> Vec<Kept> {
    let Ok(files) = std::fs::read_dir(folder) else {
        return Vec::new();
    };
    let mut paths: Vec<PathBuf> = files
        .flatten()
        .map(|file| file.path())
        .filter(|path| path.extension().is_some_and(|extension| extension == "json"))
        .collect();
    paths.sort();
    let mut kept = Vec::new();
    for path in paths {
        let Some(entry) = std::fs::read(&path)
            .ok()
            .and_then(|bytes| serde_json::from_slice::<Entry>(&bytes).ok())
        else {
            continue;
        };
        let own = entry.connection_id == connection_id;
        let keep = if own { own_keep } else { KEEP_MS };
        if now - entry.received_at > keep {
            tracing::warn!("A chat message waited too long and is dropped.");
            let _ = std::fs::remove_file(&path);
        } else if own {
            kept.push(Kept {
                path,
                message: entry.message,
            });
        }
    }
    kept
}

pub(crate) async fn remove(path: PathBuf) {
    if let Err(error) = tokio::fs::remove_file(&path).await
        && error.kind() != std::io::ErrorKind::NotFound
    {
        tracing::warn!("A kept chat message could not be removed.");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::MessageTarget;

    fn message(text: &str) -> InboundMessage {
        InboundMessage {
            dedup_key: text.into(),
            platform_channel_id: "C1".into(),
            thread_key: "T1".into(),
            target: MessageTarget {
                platform_channel_id: "C1".into(),
                reply_thread_id: None,
            },
            platform_message_id: text.into(),
            is_direct: true,
            requires_link: false,
            author_id: "U1".into(),
            text: text.into(),
            mentioned_user_ids: Vec::new(),
            files: Vec::new(),
            author_role_ids: None,
            reply_to: None,
        }
    }

    #[tokio::test]
    async fn a_kept_message_waits_for_its_own_connection() {
        let root = tempfile::tempdir().unwrap();
        let folder = root.path().join(INBOX_FOLDER);
        assert!(waiting(&folder, "c1", Platform::Slack).await.is_empty());
        let path = keep(&folder, "c1", &message("one")).await.unwrap();
        keep(&folder, "c2", &message("two")).await.unwrap();
        let kept = waiting(&folder, "c1", Platform::Slack).await;
        assert_eq!(kept.len(), 1);
        assert_eq!(kept[0].message, message("one"));
        assert_eq!(kept[0].path, path);
        remove(path).await;
        assert!(waiting(&folder, "c1", Platform::Slack).await.is_empty());
        assert_eq!(waiting(&folder, "c2", Platform::Slack).await.len(), 1);
    }

    #[tokio::test]
    async fn a_message_older_than_a_day_is_dropped() {
        let root = tempfile::tempdir().unwrap();
        keep(root.path(), "c1", &message("old")).await.unwrap();
        assert_eq!(read_waiting(root.path(), "c1", KEEP_MS, now_ms()).len(), 1);
        assert!(read_waiting(root.path(), "c1", KEEP_MS, now_ms() + KEEP_MS + 60_000).is_empty());
        assert!(read_waiting(root.path(), "c1", KEEP_MS, now_ms()).is_empty());
    }
}
