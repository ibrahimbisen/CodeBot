//! Connection state of the messaging service (`messaging-store.ts`): connections, allowed roles and senders,
//! pings and the links from a platform conversation to an agent thread.
//!
//! The real store belongs to `codebot-db` (tables `projection_messaging_*`). Until it lands, the code
//! works against the [`MessagingStore`] trait. [`MemoryMessagingStore`] is the reference implementation
//! the tests use. It keeps the same ordering and upsert rules as the SQL.
use crate::js::now_iso;
use crate::types::Platform;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::sync::Mutex;

const LINK_LIST_LIMIT: usize = 200;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConnectionRecord {
    pub connection_id: String,
    pub platform: Platform,
    pub workspace_id: String,
    pub workspace_name: String,
    pub enabled: bool,
    pub bot_user_id: Option<String>,
    pub app_id: Option<String>,
    pub orchestrator_agent_id: Option<String>,
    pub last_error_code: Option<String>,
}

/// The fields `updateConnection` can change. `None` leaves the field as it is; `Some(None)` clears a nullable field.
#[derive(Debug, Clone, Default)]
pub struct ConnectionChanges {
    pub enabled: Option<bool>,
    pub workspace_name: Option<String>,
    pub bot_user_id: Option<Option<String>>,
    pub app_id: Option<Option<String>>,
    pub orchestrator_agent_id: Option<Option<String>>,
    pub last_error_code: Option<Option<String>>,
}

impl ConnectionChanges {
    /// The patch object of `updateConnection` (only the fields that change; `null` clears one).
    pub fn to_patch(&self) -> serde_json::Value {
        let mut patch = serde_json::Map::new();
        if let Some(enabled) = self.enabled {
            patch.insert("enabled".into(), enabled.into());
        }
        if let Some(name) = &self.workspace_name {
            patch.insert("workspaceName".into(), name.clone().into());
        }
        let mut nullable = |key: &str, value: &Option<Option<String>>| {
            if let Some(value) = value {
                patch.insert(key.into(), value.clone().into());
            }
        };
        nullable("botUserId", &self.bot_user_id);
        nullable("appId", &self.app_id);
        nullable("orchestratorAgentId", &self.orchestrator_agent_id);
        nullable("lastErrorCode", &self.last_error_code);
        serde_json::Value::Object(patch)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Link {
    pub link_id: String,
    pub connection_id: String,
    pub agent_id: String,
    pub platform_channel_id: String,
    pub thread_key: String,
    pub is_direct: bool,
    pub thread_id: String,
    pub title: String,
    pub history_cursor: Option<String>,
    pub updated_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AllowedRole {
    pub id: String,
    pub name: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SenderKind {
    Contact,
    Group,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AllowedSender {
    pub id: String,
    pub kind: SenderKind,
    pub name: String,
    pub read_only: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PingInput {
    pub connection_id: String,
    pub platform_channel_id: String,
    pub thread_key: String,
    pub user_ids: Vec<String>,
    pub agent_id: String,
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Ping {
    pub user_id: String,
    pub agent_id: String,
    pub text: String,
    pub created_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LinkInput {
    pub connection_id: String,
    pub agent_id: String,
    pub platform_channel_id: String,
    pub thread_key: String,
    pub is_direct: bool,
    pub title: String,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum StoreError {
    #[error("{0}")]
    Failed(String),
}

pub trait MessagingStore: Send + Sync {
    fn connections(&self) -> Vec<ConnectionRecord>;
    fn try_connections(&self) -> Result<Vec<ConnectionRecord>, StoreError> {
        Ok(self.connections())
    }
    fn try_connection_ids(&self) -> Result<HashSet<String>, StoreError> {
        Ok(self
            .try_connections()?
            .into_iter()
            .map(|record| record.connection_id)
            .collect())
    }
    fn try_connection_for_workspace(
        &self,
        platform: Platform,
        workspace_id: &str,
    ) -> Result<Option<ConnectionRecord>, StoreError> {
        Ok(self.connection_for_workspace(platform, workspace_id))
    }
    fn try_connection(&self, connection_id: &str) -> Result<Option<ConnectionRecord>, StoreError> {
        Ok(self.connection(connection_id))
    }
    fn try_allowed_roles(&self, connection_id: &str) -> Result<Vec<AllowedRole>, StoreError> {
        Ok(self.allowed_roles(connection_id))
    }
    fn try_pings(
        &self,
        connection_id: &str,
        platform_channel_id: &str,
        thread_key: &str,
    ) -> Result<Vec<Ping>, StoreError> {
        Ok(self.pings(connection_id, platform_channel_id, thread_key))
    }
    fn try_link_by_key(
        &self,
        connection_id: &str,
        platform_channel_id: &str,
        thread_key: &str,
    ) -> Result<Option<Link>, StoreError> {
        Ok(self.link_by_key(connection_id, platform_channel_id, thread_key))
    }
    fn connection_for_workspace(
        &self,
        platform: Platform,
        workspace_id: &str,
    ) -> Option<ConnectionRecord>;
    fn connection(&self, connection_id: &str) -> Option<ConnectionRecord>;
    fn ensure_connection(
        &self,
        platform: Platform,
        workspace_id: &str,
        workspace_name: &str,
    ) -> Result<ConnectionRecord, StoreError>;
    fn update_connection(&self, connection_id: &str, changes: ConnectionChanges);
    fn allowed_roles(&self, connection_id: &str) -> Vec<AllowedRole>;
    fn replace_allowed_roles(&self, connection_id: &str, roles: &[AllowedRole]);
    fn allowed_senders(&self, connection_id: &str) -> Vec<AllowedSender>;
    fn set_allowed_sender_read_only(
        &self,
        connection_id: &str,
        sender_id: &str,
        read_only: bool,
    ) -> bool;
    fn add_allowed_sender(&self, connection_id: &str, id: &str, kind: SenderKind, name: &str);
    fn remove_allowed_sender(&self, connection_id: &str, sender_id: &str);
    fn save_pings(&self, input: &PingInput);
    fn pings(&self, connection_id: &str, platform_channel_id: &str, thread_key: &str) -> Vec<Ping>;
    fn link(&self, link_id: &str) -> Option<Link>;
    fn link_by_key(
        &self,
        connection_id: &str,
        platform_channel_id: &str,
        thread_key: &str,
    ) -> Option<Link>;
    fn link_for_thread(&self, thread_id: &str) -> Option<Link>;
    fn links(&self, agent_id: &str) -> Vec<Link>;
    fn execution_threads(&self) -> Vec<(String, String)>;
    fn ensure_link(&self, input: &LinkInput) -> Result<Link, StoreError>;
    fn touch(&self, link_id: &str, history_cursor: Option<&str>);
    /// Removes the links, pings and thread rows of an agent. Returns the connections it orchestrated. An error
    /// (the TS `deleteForAgent` throws) stops the agent removal, which then gives the orchestrator role back.
    fn delete_for_agent(&self, agent_id: &str) -> Result<Vec<String>, StoreError>;
    fn restore_orchestrator(&self, agent_id: &str, connection_ids: &[String]);
    fn thread_ids_for_agent(&self, agent_id: &str) -> Vec<String>;
}

type PingRow = (String, String, String, Ping);

#[derive(Default)]
struct Rows {
    connections: Vec<ConnectionRecord>,
    roles: Vec<(String, AllowedRole, u64)>,
    senders: Vec<(String, AllowedSender, u64)>,
    pings: Vec<PingRow>,
    links: Vec<Link>,
    clock: u64,
}

/// In-memory store with the ordering rules of the SQL (`ORDER BY created_at, ...`).
#[derive(Default)]
pub struct MemoryMessagingStore {
    rows: Mutex<Rows>,
}

impl MemoryMessagingStore {
    pub fn new() -> Self {
        Self::default()
    }
}

impl MessagingStore for MemoryMessagingStore {
    fn connections(&self) -> Vec<ConnectionRecord> {
        self.rows.lock().unwrap().connections.clone()
    }

    fn connection_for_workspace(
        &self,
        platform: Platform,
        workspace_id: &str,
    ) -> Option<ConnectionRecord> {
        let rows = self.rows.lock().unwrap();
        rows.connections
            .iter()
            .find(|c| c.platform == platform && c.workspace_id == workspace_id)
            .cloned()
    }

    fn connection(&self, connection_id: &str) -> Option<ConnectionRecord> {
        self.rows
            .lock()
            .unwrap()
            .connections
            .iter()
            .find(|c| c.connection_id == connection_id)
            .cloned()
    }

    fn ensure_connection(
        &self,
        platform: Platform,
        workspace_id: &str,
        workspace_name: &str,
    ) -> Result<ConnectionRecord, StoreError> {
        if let Some(existing) = self.connection_for_workspace(platform, workspace_id) {
            return Ok(existing);
        }
        let record = ConnectionRecord {
            connection_id: format!("messaging-{}", uuid::Uuid::new_v4()),
            platform,
            workspace_id: workspace_id.to_string(),
            workspace_name: workspace_name.to_string(),
            enabled: false,
            bot_user_id: None,
            app_id: None,
            orchestrator_agent_id: None,
            last_error_code: None,
        };
        self.rows.lock().unwrap().connections.push(record.clone());
        Ok(record)
    }

    fn update_connection(&self, connection_id: &str, changes: ConnectionChanges) {
        let mut rows = self.rows.lock().unwrap();
        let Some(record) = rows
            .connections
            .iter_mut()
            .find(|c| c.connection_id == connection_id)
        else {
            return;
        };
        if let Some(value) = changes.enabled {
            record.enabled = value;
        }
        if let Some(value) = changes.workspace_name {
            record.workspace_name = value;
        }
        if let Some(value) = changes.bot_user_id {
            record.bot_user_id = value;
        }
        if let Some(value) = changes.app_id {
            record.app_id = value;
        }
        if let Some(value) = changes.orchestrator_agent_id {
            record.orchestrator_agent_id = value;
        }
        if let Some(value) = changes.last_error_code {
            record.last_error_code = value;
        }
    }

    fn allowed_roles(&self, connection_id: &str) -> Vec<AllowedRole> {
        let rows = self.rows.lock().unwrap();
        let mut found: Vec<_> = rows
            .roles
            .iter()
            .filter(|(c, _, _)| c == connection_id)
            .collect();
        found.sort_by(|a, b| (a.2, &a.1.name, &a.1.id).cmp(&(b.2, &b.1.name, &b.1.id)));
        found.into_iter().map(|(_, role, _)| role.clone()).collect()
    }

    fn replace_allowed_roles(&self, connection_id: &str, roles: &[AllowedRole]) {
        let mut rows = self.rows.lock().unwrap();
        rows.roles
            .retain(|(c, role, _)| c != connection_id || roles.iter().any(|r| r.id == role.id));
        // One timestamp for the whole call, like the SQL: ties then sort by name and id.
        rows.clock += 1;
        let at = rows.clock;
        for role in roles {
            if let Some(existing) = rows
                .roles
                .iter_mut()
                .find(|(c, r, _)| c == connection_id && r.id == role.id)
            {
                existing.1.name = role.name.clone();
            } else {
                rows.roles
                    .push((connection_id.to_string(), role.clone(), at));
            }
        }
    }

    fn allowed_senders(&self, connection_id: &str) -> Vec<AllowedSender> {
        let rows = self.rows.lock().unwrap();
        let mut found: Vec<_> = rows
            .senders
            .iter()
            .filter(|(c, _, _)| c == connection_id)
            .collect();
        found.sort_by(|a, b| (a.2, &a.1.name, &a.1.id).cmp(&(b.2, &b.1.name, &b.1.id)));
        found
            .into_iter()
            .map(|(_, sender, _)| sender.clone())
            .collect()
    }

    fn set_allowed_sender_read_only(
        &self,
        connection_id: &str,
        sender_id: &str,
        read_only: bool,
    ) -> bool {
        let mut rows = self.rows.lock().unwrap();
        match rows
            .senders
            .iter_mut()
            .find(|(c, s, _)| c == connection_id && s.id == sender_id)
        {
            Some(entry) => {
                entry.1.read_only = read_only;
                true
            }
            None => false,
        }
    }

    fn add_allowed_sender(&self, connection_id: &str, id: &str, kind: SenderKind, name: &str) {
        let mut rows = self.rows.lock().unwrap();
        if let Some(existing) = rows
            .senders
            .iter_mut()
            .find(|(c, s, _)| c == connection_id && s.id == id)
        {
            existing.1.name = name.to_string();
            return;
        }
        rows.clock += 1;
        let at = rows.clock;
        let sender = AllowedSender {
            id: id.to_string(),
            kind,
            name: name.to_string(),
            read_only: false,
        };
        rows.senders.push((connection_id.to_string(), sender, at));
    }

    fn remove_allowed_sender(&self, connection_id: &str, sender_id: &str) {
        self.rows
            .lock()
            .unwrap()
            .senders
            .retain(|(c, s, _)| !(c == connection_id && s.id == sender_id));
    }

    fn save_pings(&self, input: &PingInput) {
        let mut rows = self.rows.lock().unwrap();
        let now = now_iso();
        for user_id in &input.user_ids {
            let ping = Ping {
                user_id: user_id.clone(),
                agent_id: input.agent_id.clone(),
                text: input.text.clone(),
                created_at: now.clone(),
            };
            let same = |(c, ch, t, p): &PingRow| {
                *c == input.connection_id
                    && *ch == input.platform_channel_id
                    && *t == input.thread_key
                    && p.user_id == *user_id
            };
            if let Some(existing) = rows.pings.iter_mut().find(|row| same(row)) {
                existing.3 = ping;
            } else {
                rows.pings.push((
                    input.connection_id.clone(),
                    input.platform_channel_id.clone(),
                    input.thread_key.clone(),
                    ping,
                ));
            }
        }
    }

    fn pings(&self, connection_id: &str, platform_channel_id: &str, thread_key: &str) -> Vec<Ping> {
        let rows = self.rows.lock().unwrap();
        rows.pings
            .iter()
            .filter(|(c, ch, t, _)| {
                c == connection_id && ch == platform_channel_id && t == thread_key
            })
            .map(|(_, _, _, p)| p.clone())
            .collect()
    }

    fn link(&self, link_id: &str) -> Option<Link> {
        self.rows
            .lock()
            .unwrap()
            .links
            .iter()
            .find(|l| l.link_id == link_id)
            .cloned()
    }

    fn link_by_key(
        &self,
        connection_id: &str,
        platform_channel_id: &str,
        thread_key: &str,
    ) -> Option<Link> {
        let rows = self.rows.lock().unwrap();
        rows.links
            .iter()
            .find(|l| {
                l.connection_id == connection_id
                    && l.platform_channel_id == platform_channel_id
                    && l.thread_key == thread_key
            })
            .cloned()
    }

    fn link_for_thread(&self, thread_id: &str) -> Option<Link> {
        self.rows
            .lock()
            .unwrap()
            .links
            .iter()
            .find(|l| l.thread_id == thread_id)
            .cloned()
    }

    fn links(&self, agent_id: &str) -> Vec<Link> {
        let rows = self.rows.lock().unwrap();
        let mut found: Vec<Link> = rows
            .links
            .iter()
            .filter(|l| l.agent_id == agent_id)
            .cloned()
            .collect();
        // ORDER BY updated_at DESC, link_id
        found.sort_by(|a, b| {
            b.updated_at
                .cmp(&a.updated_at)
                .then_with(|| a.link_id.cmp(&b.link_id))
        });
        found.truncate(LINK_LIST_LIMIT);
        found
    }

    fn execution_threads(&self) -> Vec<(String, String)> {
        self.rows
            .lock()
            .unwrap()
            .links
            .iter()
            .map(|l| (l.agent_id.clone(), l.thread_id.clone()))
            .collect()
    }

    fn ensure_link(&self, input: &LinkInput) -> Result<Link, StoreError> {
        let mut rows = self.rows.lock().unwrap();
        if let Some(existing) = rows.links.iter().find(|l| {
            l.connection_id == input.connection_id
                && l.platform_channel_id == input.platform_channel_id
                && l.thread_key == input.thread_key
        }) {
            return Ok(existing.clone());
        }
        let link = Link {
            link_id: format!("messaging-link-{}", uuid::Uuid::new_v4()),
            connection_id: input.connection_id.clone(),
            agent_id: input.agent_id.clone(),
            platform_channel_id: input.platform_channel_id.clone(),
            thread_key: input.thread_key.clone(),
            is_direct: input.is_direct,
            thread_id: format!("codebot-thread-{}", uuid::Uuid::new_v4()),
            title: input.title.clone(),
            history_cursor: None,
            updated_at: now_iso(),
        };
        rows.links.push(link.clone());
        Ok(link)
    }

    fn touch(&self, link_id: &str, history_cursor: Option<&str>) {
        let mut rows = self.rows.lock().unwrap();
        if let Some(link) = rows.links.iter_mut().find(|l| l.link_id == link_id) {
            link.updated_at = now_iso();
            if let Some(cursor) = history_cursor {
                link.history_cursor = Some(cursor.to_string());
            }
        }
    }

    fn delete_for_agent(&self, agent_id: &str) -> Result<Vec<String>, StoreError> {
        let mut rows = self.rows.lock().unwrap();
        let orchestrated: Vec<String> = rows
            .connections
            .iter()
            .filter(|c| c.orchestrator_agent_id.as_deref() == Some(agent_id))
            .map(|c| c.connection_id.clone())
            .collect();
        let doomed: Vec<Link> = rows
            .links
            .iter()
            .filter(|l| l.agent_id == agent_id)
            .cloned()
            .collect();
        // Pings of the doomed conversations go, and so do pings of this agent with no conversation left.
        let kept_keys: Vec<(String, String, String)> = rows
            .links
            .iter()
            .filter(|l| l.agent_id != agent_id)
            .map(|l| {
                (
                    l.connection_id.clone(),
                    l.platform_channel_id.clone(),
                    l.thread_key.clone(),
                )
            })
            .collect();
        rows.pings.retain(|(c, ch, t, ping)| {
            let in_doomed = doomed.iter().any(|l| {
                l.connection_id == *c && l.platform_channel_id == *ch && l.thread_key == *t
            });
            if in_doomed {
                return false;
            }
            let has_link = kept_keys
                .iter()
                .any(|(kc, kch, kt)| kc == c && kch == ch && kt == t);
            !(ping.agent_id == agent_id && !has_link)
        });
        rows.links.retain(|l| l.agent_id != agent_id);
        for connection in &mut rows.connections {
            if connection.orchestrator_agent_id.as_deref() == Some(agent_id) {
                connection.orchestrator_agent_id = None;
            }
        }
        Ok(orchestrated)
    }

    fn restore_orchestrator(&self, agent_id: &str, connection_ids: &[String]) {
        let mut rows = self.rows.lock().unwrap();
        for connection in &mut rows.connections {
            if connection_ids.contains(&connection.connection_id)
                && connection.orchestrator_agent_id.is_none()
            {
                connection.orchestrator_agent_id = Some(agent_id.to_string());
            }
        }
    }

    fn thread_ids_for_agent(&self, agent_id: &str) -> Vec<String> {
        self.rows
            .lock()
            .unwrap()
            .links
            .iter()
            .filter(|l| l.agent_id == agent_id)
            .map(|l| l.thread_id.clone())
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn link_input(connection: &str, thread: &str, agent: &str) -> LinkInput {
        LinkInput {
            connection_id: connection.into(),
            agent_id: agent.into(),
            platform_channel_id: "C1".into(),
            thread_key: thread.into(),
            is_direct: false,
            title: "t".into(),
        }
    }

    #[test]
    fn ensure_connection_and_link_are_idempotent() {
        let store = MemoryMessagingStore::new();
        let a = store
            .ensure_connection(Platform::Slack, "T1", "Team")
            .unwrap();
        let b = store
            .ensure_connection(Platform::Slack, "T1", "Other")
            .unwrap();
        assert_eq!(a, b);
        assert!(!a.enabled);
        let l1 = store
            .ensure_link(&link_input(&a.connection_id, "1.0", "agent"))
            .unwrap();
        let l2 = store
            .ensure_link(&link_input(&a.connection_id, "1.0", "agent"))
            .unwrap();
        assert_eq!(l1, l2);
        assert_eq!(store.link_for_thread(&l1.thread_id), Some(l1));
    }

    #[test]
    fn deleting_an_agent_clears_links_pings_and_orchestrator() {
        let store = MemoryMessagingStore::new();
        let c = store
            .ensure_connection(Platform::Discord, "G1", "Guild")
            .unwrap();
        store.update_connection(
            &c.connection_id,
            ConnectionChanges {
                orchestrator_agent_id: Some(Some("a1".into())),
                ..Default::default()
            },
        );
        store
            .ensure_link(&link_input(&c.connection_id, "9", "a1"))
            .unwrap();
        store.save_pings(&PingInput {
            connection_id: c.connection_id.clone(),
            platform_channel_id: "C1".into(),
            thread_key: "9".into(),
            user_ids: vec!["u".into()],
            agent_id: "a1".into(),
            text: "x".into(),
        });
        assert_eq!(store.delete_for_agent("a1").unwrap(), vec![c.connection_id.clone()]);
        assert!(store.links("a1").is_empty());
        assert!(store.pings(&c.connection_id, "C1", "9").is_empty());
        assert_eq!(
            store
                .connection(&c.connection_id)
                .unwrap()
                .orchestrator_agent_id,
            None
        );
        store.restore_orchestrator("a1", std::slice::from_ref(&c.connection_id));
        assert_eq!(
            store
                .connection(&c.connection_id)
                .unwrap()
                .orchestrator_agent_id
                .as_deref(),
            Some("a1")
        );
    }

    #[test]
    fn allowed_roles_keep_creation_order_and_replace() {
        let store = MemoryMessagingStore::new();
        let role = |id: &str, name: &str| AllowedRole {
            id: id.into(),
            name: name.into(),
        };
        store.replace_allowed_roles("c", &[role("2", "b"), role("1", "a")]);
        store.replace_allowed_roles("c", &[role("1", "renamed"), role("3", "c")]);
        let ids: Vec<_> = store
            .allowed_roles("c")
            .into_iter()
            .map(|r| (r.id, r.name))
            .collect();
        assert_eq!(
            ids,
            vec![("1".into(), "renamed".into()), ("3".into(), "c".into())]
        );
    }
}
