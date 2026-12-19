//! Channels area (`db:channels.*`, switch `CODEBOT_RUST_DB_CHANNELS`): stores around channels and conversations that
//! run SQL through TypeScript today. Same row-level split as the workflow stores: TypeScript keeps the logic and
//! validation, Rust runs the SQL. Single statements are a named catalogue behind `db:channels.q` (`{op, args}`);
//! multi-step writes are their own endpoints.
//!
//! First store: `conversation-read-store.ts` (`projection_thread_reads` cursors over `projection_thread_messages`).
//! Channel deletion is the existing `db:routines.deleteChannel`.

use crate::mcp::row_json;
use crate::schema::{DbError, Result};
use crate::store::{CodeBotDb, EventInput};
use rusqlite::{params_from_iter, types::Value as Sql};
use serde_json::{Value, json};

const ORDERED: &str = "WITH ordered AS (
  SELECT created_at, ordinal, message_id, author, item_type, group_start, group_first, group_id, turn_rank
  FROM projection_thread_messages WHERE thread_id = ?
)";
const SHOWN: &str = "(instr(message_json, '\"deleted\"') = 0 OR json_extract(message_json, '$.deleted') IS NOT 1)";
const SHOWN_TO_PERSON: &str = "((json_extract(m.message_json, '$.author.kind') = 'member' AND json_extract(m.message_json, '$.author.id') NOT LIKE 'agent:%')
      OR (m.message_id NOT IN (SELECT value FROM json_each(?)) AND COALESCE(json_extract(m.message_json, '$.taskId'), '') NOT IN (SELECT value FROM json_each(?))))";
const KEY: &str = "group_start, group_first, group_id, turn_rank, created_at, ordinal, message_id";
const KEY_DESC: &str = "group_start DESC, group_first DESC, group_id DESC, turn_rank DESC, created_at DESC, ordinal DESC, message_id DESC";

#[derive(Clone, Copy)]
enum Mode {
    All,
    Get,
}

/// `(mode, sql)`; `{filter}` is the unread filter TypeScript sends (a fixed expression built from constants).
fn statement(op: &str, filter: &str, argc: usize) -> Option<(Mode, String)> {
    Some(match op {
        "readStored" => (Mode::Get, "SELECT through_message_id FROM projection_thread_reads WHERE thread_id = ? AND member_id = ?".into()),
        "readOfMember" => (Mode::All, "SELECT thread_id, through_message_id FROM projection_thread_reads WHERE member_id = ?".into()),
        "readBaseline" => (Mode::Get, "SELECT through_message_id FROM projection_thread_read_baselines WHERE thread_id = ?".into()),
        "messageExists" => (Mode::Get, "SELECT 1 AS found FROM projection_thread_messages WHERE thread_id = ? AND message_id = ? LIMIT 1".into()),
        "orderKey" => (Mode::Get, format!("{ORDERED} SELECT {KEY} FROM ordered WHERE message_id = ?")),
        "isAfter" => (Mode::Get, format!("{ORDERED} SELECT 1 AS found FROM ordered WHERE message_id = ? AND ({KEY}) > (?, ?, ?, ?, ?, ?, ?)")),
        "messageBefore" => (Mode::Get, format!("{ORDERED} SELECT message_id FROM ordered WHERE ({KEY}) < (?, ?, ?, ?, ?, ?, ?) ORDER BY {KEY_DESC} LIMIT 1")),
        "latestMessage" => (Mode::Get, format!("{ORDERED} SELECT message_id FROM ordered ORDER BY {KEY_DESC} LIMIT 1")),
        "unreadFirst" => (Mode::Get, format!("{ORDERED} SELECT message_id, COUNT(*) OVER () AS unread_count FROM ordered WHERE 1 = 1  AND {filter} ORDER BY {KEY} LIMIT 1")),
        "unreadFirstAfter" => (Mode::Get, format!("{ORDERED} SELECT message_id, COUNT(*) OVER () AS unread_count FROM ordered WHERE 1 = 1 AND ({KEY}) > (?, ?, ?, ?, ?, ?, ?) AND {filter} ORDER BY {KEY} LIMIT 1")),
        "dmThreads" => (Mode::All, "SELECT
             thread.thread_id,
             thread.member_a_id,
             thread.member_b_id,
             thread.updated_at,
             message.message_json,
             (
               SELECT COUNT(*)
               FROM projection_direct_messages unread
               WHERE unread.thread_id = thread.thread_id
                 AND unread.sender_member_id != ?
                 AND unread.last_event_sequence > COALESCE(read_state.last_read_sequence, 0)
             ) AS unread_count
           FROM projection_direct_threads thread
           JOIN projection_direct_messages message
             ON message.message_id = thread.last_message_id
           LEFT JOIN projection_direct_reads read_state
             ON read_state.thread_id = thread.thread_id AND read_state.member_id = ?
           WHERE thread.member_a_id = ? OR thread.member_b_id = ?
           ORDER BY thread.updated_at DESC, thread.last_event_sequence DESC".into()),
        "dmThread" => (Mode::Get, "SELECT last_event_sequence FROM projection_direct_threads WHERE thread_id = ? AND (member_a_id = ? OR member_b_id = ?)".into()),
        "dmMessages" => (Mode::All, "SELECT message_json FROM projection_direct_messages WHERE thread_id = ? ORDER BY last_event_sequence, message_id".into()),
        "dmPageLatest" => (Mode::All, "SELECT message_json, last_event_sequence FROM projection_direct_messages WHERE thread_id = ? ORDER BY last_event_sequence DESC, message_id DESC LIMIT ?".into()),
        "dmPageBefore" => (Mode::All, "SELECT message_json, last_event_sequence FROM projection_direct_messages WHERE thread_id = ? AND last_event_sequence < ? ORDER BY last_event_sequence DESC, message_id DESC LIMIT ?".into()),
        "dmAnchor" => (Mode::Get, "SELECT last_event_sequence FROM projection_direct_messages WHERE thread_id = ? AND message_id = ?".into()),
        "dmPageOlder" => (Mode::All, "SELECT message_json, last_event_sequence FROM projection_direct_messages WHERE thread_id = ? AND last_event_sequence <= ? ORDER BY last_event_sequence DESC, message_id DESC LIMIT ?".into()),
        "dmPageNewer" => (Mode::All, "SELECT message_json, last_event_sequence FROM projection_direct_messages WHERE thread_id = ? AND last_event_sequence > ? ORDER BY last_event_sequence, message_id LIMIT ?".into()),
        "dmOlder" => (Mode::Get, "SELECT COUNT(*) AS older_count,
                   (SELECT created_at FROM projection_direct_messages WHERE thread_id = ?
                    ORDER BY last_event_sequence LIMIT 1) AS oldest_at
                 FROM projection_direct_messages WHERE thread_id = ? AND last_event_sequence < ?".into()),
        "dmReadSeq" => (Mode::Get, "SELECT last_read_sequence FROM projection_direct_reads WHERE thread_id = ? AND member_id = ?".into()),
        "dmUnreadCount" => (Mode::Get, "SELECT COUNT(*) AS unread_count FROM projection_direct_messages WHERE thread_id = ? AND sender_member_id != ? AND last_event_sequence > ?".into()),
        "dmFirstUnread" => (Mode::Get, "SELECT message_id FROM projection_direct_messages WHERE thread_id = ? AND sender_member_id != ? AND last_event_sequence > ? ORDER BY last_event_sequence, message_id LIMIT 1".into()),
        "dmReadState" => (Mode::Get, "SELECT thread.last_event_sequence, read_state.last_read_sequence
           FROM projection_direct_threads thread
           LEFT JOIN projection_direct_reads read_state
             ON read_state.thread_id = thread.thread_id AND read_state.member_id = ?
           WHERE thread.thread_id = ? AND (thread.member_a_id = ? OR thread.member_b_id = ?)".into()),
        "chGet" => (Mode::Get, "SELECT channel_json FROM projection_channels WHERE channel_id = ?".into()),
        "chIds" => (Mode::All, "SELECT channel_id FROM projection_channels ORDER BY rowid".into()),
        "chExists" => (Mode::Get, "SELECT 1 AS found FROM projection_channels WHERE channel_id = ?".into()),
        "chMessages" => (Mode::All, format!("SELECT message_json FROM projection_channel_messages WHERE channel_id = ? AND sequence < ? AND {SHOWN} ORDER BY sequence DESC, message_id DESC LIMIT ?")),
        "chMessage" => (Mode::Get, format!("SELECT message_json FROM projection_channel_messages WHERE channel_id = ? AND message_id = ? AND {SHOWN}")),
        "chTask" => (Mode::Get, "SELECT task_json FROM projection_channel_tasks WHERE channel_id = ? AND task_id = ?".into()),
        "chTasks" => (Mode::All, "SELECT task_json FROM projection_channel_tasks WHERE channel_id = ? ORDER BY rowid".into()),
        "chAssignments" => (Mode::All, "SELECT assignment_json FROM projection_channel_assignments WHERE channel_id = ? ORDER BY rowid".into()),
        "chAgentAssignments" => (Mode::All, "SELECT assignment_json FROM projection_channel_assignments
            WHERE channel_id = ? AND json_extract(assignment_json, '$.agentId') = ? ORDER BY rowid".into()),
        "chAssignment" => (Mode::Get, "SELECT assignment_json FROM projection_channel_assignments WHERE channel_id = ? AND assignment_id = ?".into()),
        "chAssignmentForDelivery" => (Mode::Get, "SELECT assignment_json FROM projection_channel_assignments WHERE delivery_id = ?".into()),
        "chArchivedIds" => (Mode::All, "SELECT channel_id FROM projection_channels WHERE json_extract(channel_json, '$.archived') = 1".into()),
        "chSummaryRows" => (Mode::All, format!(
            "SELECT c.channel_json AS channel_json,
  (SELECT m.message_json FROM projection_channel_messages AS m
    WHERE m.channel_id = c.channel_id
      AND {}
      AND COALESCE(json_extract(m.message_json, '$.message.itemType'), '') != 'plan'
      AND COALESCE(json_extract(m.message_json, '$.message.itemType'), '') != 'subagents'
      AND COALESCE(json_extract(m.message_json, '$.message.itemType'), '') != 'commentary'
    ORDER BY m.sequence DESC, m.message_id DESC LIMIT 1) AS latest_json
  FROM projection_channels AS c ORDER BY c.rowid",
            SHOWN.replace("message_json", "m.message_json")
        )),
        "chThreads" => (Mode::All, "SELECT channel_id, agent_id, thread_id FROM projection_channel_contexts ORDER BY channel_id, agent_id".into()),
        "chTaskCounts" => (Mode::Get, "SELECT
    COALESCE(SUM(json_extract(task_json, '$.state') = 'running'), 0) AS running,
    COALESCE(SUM(json_extract(task_json, '$.state') IN ('queued', 'waiting', 'running')), 0) AS open
  FROM projection_channel_tasks WHERE channel_id = ?".into()),
        "chUnreadCount" => (Mode::Get, format!(
            "SELECT COUNT(*) AS unread FROM projection_channel_messages AS m
  WHERE m.channel_id = ?
    AND m.sequence > COALESCE(
      (SELECT r.through_sequence FROM projection_channel_reads AS r
        WHERE r.channel_id = ? AND r.member_id = ?), 0)
    AND {}
    AND json_extract(m.message_json, '$.author.id') IS NOT ?
    AND json_extract(m.message_json, '$.author.id') IS NOT ?
    AND COALESCE(json_extract(m.message_json, '$.message.itemType'), '') != 'plan'
    AND COALESCE(json_extract(m.message_json, '$.message.itemType'), '') != 'subagents'
    AND COALESCE(json_extract(m.message_json, '$.message.itemType'), '') != 'channel-change'
    AND COALESCE(json_extract(m.message_json, '$.message.itemType'), '') != 'context-reset'
    AND COALESCE(json_extract(m.message_json, '$.message.itemType'), '') != 'commentary'
    AND COALESCE(json_extract(m.message_json, '$.message.itemType'), '') NOT LIKE ?
    AND COALESCE(json_extract(m.message_json, '$.message.itemType'), '') NOT LIKE ?
    AND COALESCE(json_extract(m.message_json, '$.message.itemType'), '') NOT LIKE ?",
            SHOWN.replace("message_json", "m.message_json")
        )),
        // Group chats: the same reads with a start point (`since`: the first sequence a person may read).
        "chMessagesFrom" => (Mode::All, format!("SELECT m.message_json AS message_json FROM projection_channel_messages AS m WHERE m.channel_id = ? AND m.sequence >= ? AND m.sequence < ? AND {} AND {SHOWN_TO_PERSON} ORDER BY m.sequence DESC, m.message_id DESC LIMIT ?", SHOWN.replace("message_json", "m.message_json"))),
        "chLatestFrom" => (Mode::Get, format!(
            "SELECT m.message_json AS latest_json FROM projection_channel_messages AS m
    WHERE m.channel_id = ? AND m.sequence >= ?
      AND {}
      AND {SHOWN_TO_PERSON}
      AND COALESCE(json_extract(m.message_json, '$.message.itemType'), '') != 'plan'
      AND COALESCE(json_extract(m.message_json, '$.message.itemType'), '') != 'subagents'
      AND COALESCE(json_extract(m.message_json, '$.message.itemType'), '') != 'commentary'
    ORDER BY m.sequence DESC, m.message_id DESC LIMIT 1",
            SHOWN.replace("message_json", "m.message_json")
        )),
        "chUnreadCountFrom" => (Mode::Get, format!(
            "SELECT COUNT(*) AS unread FROM projection_channel_messages AS m
  WHERE m.channel_id = ?
    AND m.sequence > COALESCE(
      (SELECT r.through_sequence FROM projection_channel_reads AS r
        WHERE r.channel_id = ? AND r.member_id = ?), 0)
    AND {}
    AND json_extract(m.message_json, '$.author.id') IS NOT ?
    AND json_extract(m.message_json, '$.author.id') IS NOT ?
    AND COALESCE(json_extract(m.message_json, '$.message.itemType'), '') != 'plan'
    AND COALESCE(json_extract(m.message_json, '$.message.itemType'), '') != 'subagents'
    AND COALESCE(json_extract(m.message_json, '$.message.itemType'), '') != 'channel-change'
    AND COALESCE(json_extract(m.message_json, '$.message.itemType'), '') != 'context-reset'
    AND COALESCE(json_extract(m.message_json, '$.message.itemType'), '') != 'commentary'
    AND COALESCE(json_extract(m.message_json, '$.message.itemType'), '') NOT LIKE ?
    AND COALESCE(json_extract(m.message_json, '$.message.itemType'), '') NOT LIKE ?
    AND COALESCE(json_extract(m.message_json, '$.message.itemType'), '') NOT LIKE ?
    AND m.sequence >= ?
    AND {SHOWN_TO_PERSON}",
            SHOWN.replace("message_json", "m.message_json")
        )),
        "chOlderExtentFrom" => (Mode::Get, format!(
            "SELECT COUNT(*) AS older_count,
             (SELECT json_extract(m.message_json, '$.message.createdAt') FROM projection_channel_messages AS m
              WHERE m.channel_id = ? AND m.sequence >= ? AND {shown} AND {SHOWN_TO_PERSON} ORDER BY m.sequence LIMIT 1) AS oldest_at
           FROM projection_channel_messages AS m WHERE m.channel_id = ? AND m.sequence >= ? AND m.sequence < ? AND {shown} AND {SHOWN_TO_PERSON}",
            shown = SHOWN.replace("message_json", "m.message_json")
        )),
        "chMessagesBefore" => (Mode::All, "SELECT message_id FROM projection_channel_messages WHERE channel_id = ? AND sequence < ? AND message_id IN (SELECT value FROM json_each(?))".into()),
        "chAgentReplies" => (Mode::All, "SELECT m.message_id AS message_id, q.message_id AS reply_id, q.sequence AS reply_sequence
           FROM projection_channel_messages AS m
           JOIN projection_channel_messages AS q ON q.channel_id = m.channel_id AND q.message_id = json_extract(m.message_json, '$.message.replyToMessageId')
           WHERE m.channel_id = ? AND m.sequence >= ? AND json_extract(m.message_json, '$.author.kind') = 'agent' AND json_extract(m.message_json, '$.taskId') IS NULL
           ORDER BY m.sequence".into()),
        "chStoredSequence" => (Mode::Get, "SELECT MAX(sequence) AS sequence FROM projection_channel_messages WHERE channel_id = ?".into()),
        "chOlderExtent" => (Mode::Get, format!(
            "SELECT COUNT(*) AS older_count,
             (SELECT json_extract(message_json, '$.message.createdAt') FROM projection_channel_messages
              WHERE channel_id = ? AND {SHOWN} ORDER BY sequence LIMIT 1) AS oldest_at
           FROM projection_channel_messages WHERE channel_id = ? AND sequence < ? AND {SHOWN}"
        )),
        "chAssignmentsInStates" => (Mode::All, format!(
            "SELECT assignment_json FROM projection_channel_assignments
            WHERE channel_id = ? AND json_extract(assignment_json, '$.state') IN ({})
            ORDER BY rowid",
            marks(argc.saturating_sub(1))
        )),
        "chHasAssignmentInState" => (Mode::Get, format!(
            "SELECT 1 AS found FROM projection_channel_assignments WHERE json_extract(assignment_json, '$.state') IN ({}) LIMIT 1",
            marks(argc)
        )),
        "chHasAgentAssignmentInState" => (Mode::Get, format!(
            "SELECT 1 AS found FROM projection_channel_assignments
            WHERE json_extract(assignment_json, '$.agentId') = ?
              AND json_extract(assignment_json, '$.state') IN ({}) LIMIT 1",
            marks(argc.saturating_sub(1))
        )),
        // args: agentId, ...states, ...states (the second copy ranks the states).
        "chAgentWork" => {
            let states = argc.saturating_sub(1) / 2;
            let ranking = (0..states).map(|index| format!("WHEN ? THEN {index}")).collect::<Vec<_>>().join(" ");
            (Mode::All, format!(
                "SELECT assignments.assignment_json AS assignment_json, channels.channel_json AS channel_json
             FROM projection_channel_assignments AS assignments
             JOIN projection_channels AS channels ON channels.channel_id = assignments.channel_id
            WHERE json_extract(assignments.assignment_json, '$.agentId') = ?
              AND json_extract(assignments.assignment_json, '$.state') IN ({})
              AND COALESCE(json_extract(channels.channel_json, '$.archived'), 0) = 0
            ORDER BY CASE json_extract(assignments.assignment_json, '$.state') {ranking} END,
                     assignments.rowid",
                marks(states)
            ))
        }
        "chContext" => (Mode::Get, "SELECT * FROM projection_channel_contexts WHERE channel_id = ? AND agent_id = ?".into()),
        "chContextAccepted" => (Mode::Get, "SELECT session_id, through_sequence, summary_version FROM projection_channel_contexts WHERE channel_id = ? AND agent_id = ?".into()),
        "chThreadMemory" => (Mode::Get, "SELECT session_id, through_sequence FROM projection_channel_contexts WHERE thread_id = ?".into()),
        "chExecutionThreads" => (Mode::All, "SELECT channel_id, agent_id, thread_id FROM projection_channel_contexts".into()),
        "chContextThreads" => (Mode::All, "SELECT thread_id FROM projection_channel_contexts WHERE channel_id = ? ORDER BY agent_id".into()),
        "chContexts" => (Mode::All, "SELECT agent_id, thread_id FROM projection_channel_contexts WHERE channel_id = ? ORDER BY agent_id".into()),
        "chContextResetSequence" => (Mode::Get, format!(
            "SELECT MAX(sequence) AS sequence FROM projection_channel_messages
             WHERE channel_id = ? AND message_id >= 'context-reset-' AND message_id < 'context-reset.' AND {SHOWN}
             AND json_extract(message_json, '$.message.itemType') = ?
             AND json_extract(message_json, '$.message.author') = 'system'
             AND json_extract(message_json, '$.message.source') = 'system'"
        )),
        "chContextThreadsForAgent" => (Mode::All, "SELECT thread_id FROM projection_channel_contexts WHERE agent_id = ? ORDER BY channel_id".into()),
        "chAllContextThreads" => (Mode::All, "SELECT thread_id FROM projection_channel_contexts".into()),
        "chChannelForThread" => (Mode::Get, "SELECT channel_id FROM projection_channel_contexts WHERE thread_id = ?".into()),
        "chSummary" => (Mode::Get, "SELECT * FROM projection_channel_summaries WHERE channel_id = ?".into()),
        "chMemberFolders" => (Mode::All, "SELECT json_extract(channel_json, '$.folders') AS folders, json_extract(channel_json, '$.members') AS members, json_extract(channel_json, '$.archived') AS archived FROM projection_channels WHERE json_array_length(channel_json, '$.folders') > 0 ORDER BY rowid".into()),
        "chResetSessionRows" => (Mode::All, "SELECT channel_id, agent_id FROM projection_channel_contexts WHERE session_id = ? AND through_sequence > 0".into()),
        "chReadsOfMember" => (Mode::All, "SELECT channel_id, through_sequence FROM projection_channel_reads WHERE member_id = ?".into()),
        "chReadCursor" => (Mode::Get, "SELECT 1 AS found FROM projection_channel_reads WHERE channel_id = ? AND member_id = ?".into()),
        "chDeletedMessage" => (Mode::Get, "SELECT 1 AS found FROM projection_channel_messages WHERE channel_id = ? AND message_id = ? AND json_extract(message_json, '$.deleted') = 1".into()),
        "chExistingMessage" => (Mode::Get, "SELECT sequence, message_json, json_extract(message_json, '$.message.status') AS status, json_extract(message_json, '$.deleted') AS deleted FROM projection_channel_messages WHERE channel_id = ? AND message_id = ?".into()),
        "chMemberFoldersOf" => (Mode::Get, "SELECT json_extract(channel_json, '$.folders') AS folders, json_extract(channel_json, '$.members') AS members, json_extract(channel_json, '$.archived') AS archived FROM projection_channels WHERE channel_id = ?".into()),
        _ => return None,
    })
}

fn marks(count: usize) -> String {
    vec!["?"; count].join(", ")
}

fn arg(value: &Value) -> Sql {
    match value {
        Value::Null => Sql::Null,
        Value::String(t) => Sql::Text(t.clone()),
        Value::Bool(b) => Sql::Integer(i64::from(*b)),
        Value::Number(n) if n.is_i64() => Sql::Integer(n.as_i64().unwrap_or(0)),
        Value::Number(n) => n.as_f64().map_or(Sql::Null, Sql::Real),
        other => Sql::Text(other.to_string()),
    }
}

fn str_of<'a>(input: &'a Value, key: &str) -> &'a str {
    input.get(key).and_then(Value::as_str).unwrap_or("")
}

pub fn call(db: &CodeBotDb, op: &str, input: &Value) -> Result<Value> {
    match op {
        "q" => {
            let name = str_of(input, "op");
            let args: Vec<Sql> = input.get("args").and_then(Value::as_array).map(|a| a.iter().map(arg).collect()).unwrap_or_default();
            let (mode, sql) = statement(name, str_of(input, "filter"), args.len()).ok_or_else(|| DbError::Message(format!("Unknown statement {name}")))?;
            let mut prepared = db.connection().prepare(&sql)?;
            let rows = prepared.query_map(params_from_iter(args), row_json)?.collect::<std::result::Result<Vec<_>, _>>()?;
            Ok(match mode {
                Mode::All => Value::Array(rows),
                Mode::Get => rows.into_iter().next().unwrap_or(Value::Null),
            })
        }
        // ConversationReadStore.#saveCursor: the event and the cursor upsert in one dispatch.
        "saveThreadRead" => {
            let thread = str_of(input, "threadId");
            let member = str_of(input, "memberId");
            let at = str_of(input, "updatedAt");
            let events = [EventInput {
                aggregate_type: "thread-read".into(),
                aggregate_id: format!("{thread}:{member}"),
                event_type: format!("thread-read.{}", str_of(input, "event")),
                payload_json: str_of(input, "payloadJson").into(),
                occurred_at: Some(at.into()),
            }];
            db.dispatch(str_of(input, "commandId"), &events, |db, _| {
                db.connection().execute(
                    "INSERT INTO projection_thread_reads (thread_id, member_id, through_message_id, updated_at) VALUES (?, ?, ?, ?)
                     ON CONFLICT(thread_id, member_id) DO UPDATE SET through_message_id = excluded.through_message_id, updated_at = excluded.updated_at",
                    rusqlite::params![thread, member, input.get("throughMessageId").and_then(Value::as_str), at],
                )?;
                Ok(Value::Null)
            })?;
            Ok(json!(null))
        }
        // TeamChatStore.sendMessage: the event, the thread upsert and the message row in one dispatch.
        "sendDirectMessage" => {
            let message = input.get("message").cloned().unwrap_or(Value::Null);
            let thread = str_of(&message, "threadId").to_string();
            let created = str_of(&message, "createdAt").to_string();
            let members = [str_of(input, "memberA").to_string(), str_of(input, "memberB").to_string()];
            let events = [EventInput {
                aggregate_type: "direct-thread".into(),
                aggregate_id: thread.clone(),
                event_type: "direct-message.sent".into(),
                payload_json: message.to_string(),
                occurred_at: Some(created.clone()),
            }];
            let outcome = db.dispatch(str_of(input, "commandId"), &events, |db, sequences| {
                let sequence = sequences.first().copied().unwrap_or(0);
                let mut stored = message.clone();
                stored["sequence"] = json!(sequence);
                let conn = db.connection();
                conn.execute(
                    "INSERT INTO projection_direct_threads (thread_id, member_a_id, member_b_id, created_at, updated_at, last_message_id, last_event_sequence)
                     VALUES (?, ?, ?, ?, ?, ?, ?)
                     ON CONFLICT(thread_id) DO UPDATE SET updated_at = excluded.updated_at, last_message_id = excluded.last_message_id, last_event_sequence = excluded.last_event_sequence",
                    rusqlite::params![thread, members[0], members[1], created, created, str_of(&message, "id"), sequence],
                )?;
                conn.execute(
                    "INSERT INTO projection_direct_messages (message_id, thread_id, sender_member_id, recipient_member_id, text, created_at, message_json, last_event_sequence)
                     VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
                    rusqlite::params![
                        str_of(&stored, "id"), thread, str_of(&stored, "senderMemberId"), str_of(&stored, "recipientMemberId"),
                        str_of(&stored, "text"), created, stored.to_string(), sequence
                    ],
                )?;
                Ok(stored)
            })?;
            Ok(match outcome {
                crate::store::DispatchOutcome::Done(value) | crate::store::DispatchOutcome::Replayed(value) => value,
            })
        }
        // TeamChatStore.markRead write.
        "markDirectRead" => {
            let thread = str_of(input, "threadId");
            let member = str_of(input, "memberId");
            let at = str_of(input, "updatedAt");
            let sequence = input.get("sequence").and_then(Value::as_i64).unwrap_or(0);
            let events = [EventInput {
                aggregate_type: "direct-thread".into(),
                aggregate_id: thread.into(),
                event_type: "direct-thread.read".into(),
                payload_json: str_of(input, "payloadJson").into(),
                occurred_at: Some(at.into()),
            }];
            db.dispatch(str_of(input, "commandId"), &events, |db, _| {
                db.connection().execute(
                    "INSERT INTO projection_direct_reads (thread_id, member_id, last_read_sequence, updated_at) VALUES (?, ?, ?, ?)
                     ON CONFLICT(thread_id, member_id) DO UPDATE SET last_read_sequence = MAX(last_read_sequence, excluded.last_read_sequence), updated_at = excluded.updated_at",
                    rusqlite::params![thread, member, sequence, at],
                )?;
                Ok(Value::Null)
            })?;
            Ok(Value::Null)
        }
        other => crate::channel_writes::call(db, other, input).unwrap_or_else(|| Err(DbError::Message(format!("Unknown method db:channels.{other}")))),
    }
}

pub const METHODS: &[&str] = &["q", "saveThreadRead", "sendDirectMessage", "markDirectRead"];
