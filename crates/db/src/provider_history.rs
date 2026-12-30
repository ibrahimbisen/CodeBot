//! Thread tables, piece 8 (WIP): provider history staging. Port of `database/provider-history-store.ts`.
//! TypeScript supplies the time (`now`). SHA-256 is written by hand (no new dependency); it is checked against
//! the TypeScript `createHash("sha256")` output by the fixtures.

use crate::line_json::parse_stored;
use crate::schema::{DbError, Result, with_transaction};
use crate::store::CodeBotDb;
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Map, Value, json};

const COMPACTED_PREFIX: &str = "\"sha256:";
const COMPACTION_SCHEMA_VERSION: i64 = 64;
const COMPACTION_BATCH_ROWS: usize = 256;
const COMPACTION_BATCH_BYTES: usize = 4 * 1024 * 1024;
const COMPACTED_PROVIDERS_SQL: &str = "('codex', 'claude')";

fn err(text: impl Into<String>) -> DbError {
    DbError::Message(text.into())
}

fn compacted_sql(column: &str) -> String {
    format!("substr({column}, 1, {}) = '{COMPACTED_PREFIX}'", COMPACTED_PREFIX.len())
}

// ---- SHA-256

pub fn sha256_hex(data: &[u8]) -> String {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7,
        0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147,
        0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819,
        0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3, 0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208,
        0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
    ];
    let mut h: [u32; 8] = [0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19];
    let mut message = data.to_vec();
    message.push(0x80);
    while message.len() % 64 != 56 {
        message.push(0);
    }
    message.extend_from_slice(&((data.len() as u64) * 8).to_be_bytes());
    for block in message.chunks(64) {
        let mut w = [0u32; 64];
        for (i, word) in block.chunks(4).enumerate() {
            w[i] = u32::from_be_bytes([word[0], word[1], word[2], word[3]]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16].wrapping_add(s0).wrapping_add(w[i - 7]).wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = h;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ (!e & g);
            let t1 = hh.wrapping_add(s1).wrapping_add(ch).wrapping_add(K[i]).wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let t2 = s0.wrapping_add(maj);
            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(t1);
            d = c;
            c = b;
            b = a;
            a = t1.wrapping_add(t2);
        }
        for (slot, value) in h.iter_mut().zip([a, b, c, d, e, f, g, hh]) {
            *slot = slot.wrapping_add(value);
        }
    }
    h.iter().map(|word| format!("{word:08x}")).collect()
}

pub fn compacted_item_json(item_json: &str) -> String {
    serde_json::to_string(&format!("sha256:{}", sha256_hex(item_json.as_bytes()))).unwrap_or_default()
}

fn is_compacted(item_json: &str) -> bool {
    item_json.starts_with(COMPACTED_PREFIX)
}

// ---- thread items (`decodeThreadItem`)

fn optional_string(record: &Map<String, Value>, key: &str) -> Result<Option<Value>> {
    match record.get(key) {
        None => Ok(None),
        Some(v) if v.is_null() || v.is_string() => Ok(Some(v.clone())),
        Some(_) => Err(err(format!("Invalid {key}."))),
    }
}

fn reasoning_text(record: &Map<String, Value>) -> String {
    let strings = |key: &str| -> Vec<String> {
        record.get(key).and_then(Value::as_array).map(|a| a.iter().filter_map(|v| v.as_str().map(String::from)).collect()).unwrap_or_default()
    };
    let summary = strings("summary");
    if !summary.is_empty() { summary } else { strings("content") }.join("\n\n")
}

pub fn decode_thread_item(value: &Value) -> Result<Value> {
    let record = value.as_object().ok_or_else(|| err("Invalid thread item."))?;
    let item_type = record.get("type").and_then(Value::as_str).ok_or_else(|| err("Invalid type."))?;
    let mut item = Map::new();
    item.insert("type".into(), json!(item_type));
    let id = optional_string(record, "id")?;
    let client_id = optional_string(record, "clientId")?;
    let text = optional_string(record, "text")?;
    let status = optional_string(record, "status")?;
    let name = optional_string(record, "name")?;
    let tool_kind = optional_string(record, "toolKind")?;
    for (key, field) in [("id", &id), ("clientId", &client_id), ("text", &text), ("status", &status), ("name", &name), ("toolKind", &tool_kind)] {
        if let Some(field) = field
            && (key == "clientId" || !field.is_null())
        {
            item.insert(key.into(), field.clone());
        }
    }
    // Insert order of the TS code: id, clientId, text, status, name, toolKind, arguments, result, phase, content.
    if let Some(v) = record.get("arguments") {
        item.insert("arguments".into(), v.clone());
    }
    if let Some(v) = record.get("result") {
        item.insert("result".into(), v.clone());
    }
    if let Some(phase) = optional_string(record, "phase")?
        && !phase.is_null()
    {
        item.insert("phase".into(), phase);
    }
    if let Some(content) = record.get("content")
        && item_type != "reasoning"
    {
        let list = content.as_array().ok_or_else(|| err("Invalid thread item content."))?;
        let mut decoded = Vec::new();
        for entry in list {
            let entry = entry.as_object().ok_or_else(|| err("Invalid thread item content."))?;
            let kind = entry.get("type").and_then(Value::as_str).ok_or_else(|| err("Invalid type."))?;
            let mut out = Map::new();
            out.insert("type".into(), json!(kind));
            if let Some(text) = optional_string(entry, "text")?
                && !text.is_null()
            {
                out.insert("text".into(), text);
            }
            decoded.push(Value::Object(out));
        }
        item.insert("content".into(), Value::Array(decoded));
    }
    if item_type == "reasoning" {
        item.insert("type".into(), json!("agentMessage"));
        item.insert("phase".into(), json!("commentary"));
        item.insert("text".into(), json!(reasoning_text(record)));
    }
    Ok(Value::Object(item))
}

fn decode_stored_thread_item(value: &Value) -> Result<Value> {
    let decoded = decode_thread_item(value)?;
    let mut result = Map::new();
    result.insert("type".into(), decoded["type"].clone());
    if let Value::Object(map) = value {
        for (key, field) in map {
            result.insert(key.clone(), field.clone());
        }
    }
    if let Value::Object(map) = &decoded {
        for (key, field) in map {
            result.insert(key.clone(), field.clone());
        }
    }
    Ok(Value::Object(result))
}

fn merge_history_item(previous_json: &str, next: &Value) -> Value {
    let previous = parse_stored(previous_json).ok().and_then(|v| decode_stored_thread_item(&v).ok());
    let Some(previous) = previous else { return next.clone() };
    let mut result = Map::new();
    for source in [&previous, next] {
        if let Value::Object(map) = source {
            for (key, field) in map {
                result.insert(key.clone(), field.clone());
            }
        }
    }
    let (Some(old), Some(new)) = (previous.get("text").and_then(Value::as_str), next.get("text").and_then(Value::as_str)) else {
        return Value::Object(result);
    };
    let text = if new.starts_with(old) {
        new.to_string()
    } else if old.starts_with(new) || old.ends_with(new) {
        old.to_string()
    } else {
        format!("{old}{new}")
    };
    result.insert("text".into(), json!(text));
    Value::Object(result)
}

// ---- rows

fn number_param(value: Option<&Value>) -> rusqlite::types::Value {
    use rusqlite::types::Value as Sql;
    match value.and_then(Value::as_f64) {
        None => Sql::Null,
        Some(n) if n.fract() == 0.0 && n.abs() < 9.0e15 => Sql::Integer(n as i64),
        Some(n) => Sql::Real(n),
    }
}

fn read_import(conn: &Connection, session_id: &str) -> Result<Option<Value>> {
    let row = conn
        .query_row(
            "SELECT session_id, thread_id, provider, external_session_id, cursor_json, state, created_at, updated_at
           FROM provider_history_imports WHERE session_id = ?",
            [session_id],
            |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?, r.get::<_, String>(3)?, r.get::<_, Option<String>>(4)?, r.get::<_, String>(5)?, r.get::<_, String>(6)?, r.get::<_, String>(7)?)),
        )
        .optional()?;
    let Some((session, thread, provider, external, cursor, state, created, updated)) = row else { return Ok(None) };
    if !matches!(state.as_str(), "pending" | "active" | "complete" | "failed") {
        return Err(err(format!("Invalid provider history import state: {state}")));
    }
    let cursor = match cursor {
        None => Value::Null,
        Some(text) => parse_stored(&text)?,
    };
    Ok(Some(json!({
        "sessionId": session, "threadId": thread, "provider": provider, "externalSessionId": external,
        "cursor": cursor, "state": state, "createdAt": created, "updatedAt": updated,
    })))
}

fn require_import(conn: &Connection, session_id: &str) -> Result<Value> {
    read_import(conn, session_id)?.ok_or_else(|| err(format!("Unknown provider history session: {session_id}")))
}

fn text<'a>(input: &'a Value, key: &str) -> &'a str {
    input.get(key).and_then(Value::as_str).unwrap_or("")
}

pub fn ensure_import(db: &CodeBotDb, input: &Value) -> Result<Value> {
    let conn = db.connection();
    let now = text(input, "now");
    with_transaction(conn, || {
        conn.execute(
            "INSERT INTO provider_history_imports
           (session_id, thread_id, provider, external_session_id, cursor_json, state, created_at, updated_at)
         VALUES (?, ?, ?, ?, NULL, 'pending', ?, ?)
         ON CONFLICT(session_id) DO UPDATE SET
           thread_id = excluded.thread_id,
           provider = excluded.provider,
           external_session_id = excluded.external_session_id,
           updated_at = excluded.updated_at
         WHERE provider_history_imports.thread_id IS NOT excluded.thread_id
            OR provider_history_imports.provider IS NOT excluded.provider
            OR provider_history_imports.external_session_id IS NOT excluded.external_session_id",
            params![text(input, "sessionId"), text(input, "threadId"), text(input, "provider"), text(input, "externalSessionId"), now, now],
        )?;
        require_import(conn, text(input, "sessionId"))
    })
}

fn has_compacted_items(conn: &Connection, session_id: &str, turn_id: &str) -> Result<bool> {
    Ok(conn
        .query_row(
            &format!(
                "SELECT 1 AS found FROM provider_history_staging
             WHERE session_id = ? AND turn_id = ? AND {} LIMIT 1",
                compacted_sql("item_json")
            ),
            params![session_id, turn_id],
            |_| Ok(()),
        )
        .optional()?
        .is_some())
}

fn cursor_text(cursor: &Value) -> Result<Option<String>> {
    if cursor.is_null() {
        return Ok(None);
    }
    serde_json::to_string(cursor).map(Some).map_err(|e| err(e.to_string()))
}

const WRITE_ITEM: &str = "INSERT INTO provider_history_staging
           (session_id, turn_id, item_key, item_index, item_json, updated_at)
         VALUES (?, ?, ?, ?, ?, ?)
         ON CONFLICT(session_id, turn_id, item_key) DO UPDATE SET
           item_index = excluded.item_index,
           imported = CASE WHEN provider_history_staging.item_json = excluded.item_json
                           THEN provider_history_staging.imported ELSE 0 END,
           item_json = excluded.item_json,
           updated_at = excluded.updated_at";

/// `stageProviderHistoryFragment`; `input` = `{sessionId, fragment, cursorGiven, cursor, now}`.
pub fn stage_fragment(db: &CodeBotDb, input: &Value) -> Result<Value> {
    let conn = db.connection();
    let session_id = text(input, "sessionId");
    let now = text(input, "now");
    let fragment = input.get("fragment").cloned().unwrap_or(Value::Null);
    let turn_id = text(&fragment, "turnId").to_string();
    let cursor_given = input.get("cursorGiven").and_then(Value::as_bool).unwrap_or(false);
    let cursor = input.get("cursor").cloned().unwrap_or(Value::Null);
    with_transaction(conn, || {
        let existing = read_import(conn, session_id)?.ok_or_else(|| err(format!("Unknown provider history session: {session_id}")))?;
        let existing_turn: Option<(i64, i64, Option<String>)> = conn
            .query_row(
                "SELECT complete, imported, turn_status FROM provider_history_turns
             WHERE session_id = ? AND turn_id = ?",
                params![session_id, turn_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?;
        let max_item: Option<i64> = conn.query_row(
            "SELECT MAX(item_index) AS max_item_index FROM provider_history_staging
             WHERE session_id = ? AND turn_id = ?",
            params![session_id, turn_id],
            |r| r.get(0),
        )?;
        let offset_given = fragment.get("itemOffset").filter(|v| !v.is_null()).and_then(Value::as_i64);
        let item_offset = offset_given.unwrap_or(max_item.map_or(0, |m| m + 1));
        let turn_was_imported = existing_turn.as_ref().is_some_and(|t| t.1 == 1);
        let compacted_before = existing_turn.is_some() && has_compacted_items(conn, session_id, &turn_id)?;
        let fragment_complete = fragment.get("complete").and_then(Value::as_bool).unwrap_or(false);
        let status = fragment.get("status").filter(|v| !v.is_null()).and_then(Value::as_str).map(String::from);
        let mut changed = match &existing_turn {
            None => true,
            Some((complete, _, old_status)) => {
                *complete != i64::from(fragment_complete || *complete == 1) || *old_status != status.clone().or_else(|| old_status.clone())
            }
        };
        conn.execute(
            "INSERT INTO provider_history_turns
           (session_id, turn_id, turn_status, turn_started_at, complete, imported, updated_at)
         VALUES (?, ?, ?, ?, ?, 0, ?)
         ON CONFLICT(session_id, turn_id) DO UPDATE SET
           turn_status = COALESCE(excluded.turn_status, provider_history_turns.turn_status),
           turn_started_at = COALESCE(excluded.turn_started_at, provider_history_turns.turn_started_at),
           complete = MAX(provider_history_turns.complete, excluded.complete),
           imported = provider_history_turns.imported,
           updated_at = excluded.updated_at
         WHERE provider_history_turns.turn_status IS NOT COALESCE(excluded.turn_status, provider_history_turns.turn_status)
            OR provider_history_turns.turn_started_at
                 IS NOT COALESCE(excluded.turn_started_at, provider_history_turns.turn_started_at)
            OR provider_history_turns.complete < excluded.complete",
            params![session_id, turn_id, status, number_param(fragment.get("startedAt")), i64::from(fragment_complete), now],
        )?;
        let mut expand = compacted_before && (changed || !turn_was_imported);
        type Pending = (String, i64, String);
        let mut unchanged_compacted: Vec<Pending> = Vec::new();
        let items: Vec<Value> = fragment.get("items").and_then(Value::as_array).cloned().unwrap_or_default();
        for (index, item) in items.iter().enumerate() {
            let provisional_index = item_offset + index as i64;
            let item_type = item.get("type").and_then(Value::as_str).unwrap_or("undefined");
            let item_id = item.get("id").filter(|v| !v.is_null());
            let id_text = item_id.map(|v| v.as_str().map_or_else(|| v.to_string(), String::from));
            let provisional_key = id_text.clone().unwrap_or_else(|| format!("{item_type}:{provisional_index}"));
            let previous: Option<(i64, String)> = conn
                .query_row(
                    "SELECT item_index, item_json FROM provider_history_staging
         WHERE session_id = ? AND turn_id = ? AND item_key = ?",
                    params![session_id, turn_id, provisional_key],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?;
            let previous_compacted = previous.as_ref().is_some_and(|p| is_compacted(&p.1));
            let truthy_id = id_text.as_deref().is_some_and(|s| !s.is_empty() && s != "0" || item_id.is_some_and(|v| v.is_number() && v.as_f64() != Some(0.0)));
            let reuse = previous.is_some() && truthy_id && offset_given.is_none();
            let absolute_index = if reuse { previous.as_ref().map_or(provisional_index, |p| p.0) } else { provisional_index };
            let item_key = id_text.clone().unwrap_or_else(|| format!("{item_type}:{absolute_index}"));
            let stored = if previous.is_some() && !previous_compacted && truthy_id && offset_given.is_none() {
                merge_history_item(&previous.as_ref().map(|p| p.1.clone()).unwrap_or_default(), item)
            } else {
                item.clone()
            };
            let item_json = serde_json::to_string(&stored).map_err(|e| err(e.to_string()))?;
            let write = (item_key.clone(), absolute_index, item_json.clone());
            let unchanged = previous
                .as_ref()
                .is_some_and(|p| p.0 == absolute_index && p.1 == if previous_compacted { compacted_item_json(&item_json) } else { item_json.clone() });
            if unchanged && !(previous_compacted && expand) {
                if previous_compacted {
                    unchanged_compacted.push(write);
                }
                continue;
            }
            changed = true;
            if compacted_before && !expand {
                expand = true;
                for (key, at, json) in unchanged_compacted.drain(..) {
                    conn.prepare_cached(WRITE_ITEM)?.execute(params![session_id, turn_id, key, at, json, now])?;
                }
            }
            conn.prepare_cached(WRITE_ITEM)?.execute(params![session_id, turn_id, write.0, write.1, write.2, now])?;
        }
        if changed {
            conn.execute("UPDATE provider_history_turns SET imported = 0, updated_at = ? WHERE session_id = ? AND turn_id = ?", params![now, session_id, turn_id])?;
        }
        let existing_state = text(&existing, "state").to_string();
        if changed || existing_state != "complete" || cursor_given {
            let stored_cursor = if cursor_given { cursor_text(&cursor)? } else { cursor_text(&existing["cursor"])? };
            conn.execute(
                "UPDATE provider_history_imports
           SET cursor_json = ?, state = ?, updated_at = ?
           WHERE session_id = ?",
                params![stored_cursor, if changed || existing_state != "complete" { "active" } else { "complete" }, now, session_id],
            )?;
        }
        let mut result = require_import(conn, session_id)?;
        if let Value::Object(map) = &mut result {
            map.insert("turnImported".into(), json!(!changed && turn_was_imported));
            map.insert("rewroteItems".into(), json!(compacted_before && expand));
            map.insert("compactedItems".into(), json!(compacted_before && has_compacted_items(conn, session_id, &turn_id)?));
        }
        Ok(result)
    })
}

pub fn mark_import_state(db: &CodeBotDb, input: &Value) -> Result<()> {
    let conn = db.connection();
    let session_id = text(input, "sessionId");
    with_transaction(conn, || {
        let current = read_import(conn, session_id)?.ok_or_else(|| err(format!("Unknown provider history session: {session_id}")))?;
        let cursor_given = input.get("cursorGiven").and_then(Value::as_bool).unwrap_or(false);
        let stored = if cursor_given { cursor_text(input.get("cursor").unwrap_or(&Value::Null))? } else { cursor_text(&current["cursor"])? };
        conn.execute(
            "UPDATE provider_history_imports
         SET cursor_json = ?, state = ?, updated_at = ? WHERE session_id = ?",
            params![stored, text(input, "state"), text(input, "now"), session_id],
        )?;
        Ok(())
    })
}

pub fn read_import_value(conn: &Connection, session_id: &str) -> Result<Value> {
    Ok(read_import(conn, session_id)?.unwrap_or(Value::Null))
}

fn bounded_limit(value: Option<f64>) -> i64 {
    match value {
        Some(v) if v.is_finite() => (v.floor() as i64).clamp(1, 500),
        Some(_) => 50,
        None => 50,
    }
}

pub fn read_staged_turn_page(conn: &Connection, input: &Value) -> Result<Value> {
    use rusqlite::types::Value as Sql;
    let session_id = text(input, "sessionId");
    let mut predicates = vec!["session_id = ?"];
    let mut args: Vec<Sql> = vec![Sql::Text(session_id.into())];
    if let Some(after) = input.get("after").filter(|v| !v.is_null()) {
        let turn = Sql::Text(text(after, "turnId").into());
        match after.get("startedAt").filter(|v| !v.is_null()) {
            None => {
                predicates.push("turn_started_at IS NULL AND turn_id < ?");
                args.push(turn);
            }
            Some(started) => {
                predicates.push("(turn_started_at IS NULL OR turn_started_at < ? OR (turn_started_at = ? AND turn_id < ?))");
                args.push(number_param(Some(started)));
                args.push(number_param(Some(started)));
                args.push(turn);
            }
        }
    }
    let limit = bounded_limit(input.get("limit").and_then(Value::as_f64).or(Some(50.0)));
    args.push(Sql::Integer(limit));
    let mut statement = conn.prepare(&format!(
        "SELECT session_id, turn_id, turn_status, turn_started_at, complete, imported, updated_at
           FROM provider_history_turns
           WHERE {}
           ORDER BY CASE WHEN turn_started_at IS NULL THEN 1 ELSE 0 END,
                    turn_started_at DESC,
                    turn_id DESC
           LIMIT ?",
        predicates.join(" AND ")
    ))?;
    let turns: Vec<Value> = statement
        .query_map(rusqlite::params_from_iter(args), |r| {
            let started: Option<rusqlite::types::Value> = r.get(3)?;
            let started = match started {
                Some(rusqlite::types::Value::Integer(i)) => json!(i),
                Some(rusqlite::types::Value::Real(f)) => json!(f),
                _ => Value::Null,
            };
            Ok(json!({
                "sessionId": r.get::<_, String>(0)?, "turnId": r.get::<_, String>(1)?, "status": r.get::<_, Option<String>>(2)?,
                "startedAt": started, "complete": r.get::<_, i64>(4)? == 1, "imported": r.get::<_, i64>(5)? == 1, "updatedAt": r.get::<_, String>(6)?,
            }))
        })?
        .collect::<std::result::Result<_, _>>()?;
    let next = match turns.last() {
        Some(last) if turns.len() as i64 == limit => json!({ "startedAt": last["startedAt"], "turnId": last["turnId"] }),
        _ => Value::Null,
    };
    Ok(json!({ "turns": turns, "nextCursor": next }))
}

pub fn read_staged_items(conn: &Connection, input: &Value) -> Result<Value> {
    let after = input.get("afterIndex").and_then(Value::as_i64).unwrap_or(-1);
    let limit = bounded_limit(input.get("limit").and_then(Value::as_f64).or(Some(50.0)));
    let pending = if input.get("pendingOnly").and_then(Value::as_bool).unwrap_or(false) { " AND imported = 0" } else { "" };
    let mut statement = conn.prepare(&format!(
        "SELECT session_id, turn_id, item_key, item_index, item_json, imported, updated_at
           FROM provider_history_staging WHERE session_id = ? AND turn_id = ? AND item_index > ?{pending}
           ORDER BY turn_id, item_index, item_key LIMIT ?"
    ))?;
    let rows: Vec<(String, String, String, i64, String, i64, String)> = statement
        .query_map(params![text(input, "sessionId"), text(input, "turnId"), after, limit], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?)))?
        .collect::<std::result::Result<_, _>>()?;
    let mut out = Vec::new();
    for (session, turn, key, index, item_json, imported, updated) in rows {
        if is_compacted(&item_json) {
            return Err(err("A compacted provider history item has no content."));
        }
        let parsed = parse_stored(&item_json)?;
        out.push(json!({
            "sessionId": session, "turnId": turn, "itemKey": key, "itemIndex": index,
            "item": decode_stored_thread_item(&parsed)?, "imported": imported == 1, "updatedAt": updated,
        }));
    }
    Ok(Value::Array(out))
}

pub fn mark_items_imported_through(db: &CodeBotDb, input: &Value) -> Result<()> {
    let through = input.get("throughItemIndex").and_then(Value::as_f64);
    let Some(through) = through.filter(|t| t.fract() == 0.0 && *t >= 0.0 && *t <= 9_007_199_254_740_991.0) else {
        return Err(err("Invalid provider history item progress."));
    };
    let conn = db.connection();
    with_transaction(conn, || {
        conn.execute(
            "UPDATE provider_history_staging
         SET imported = 1
         WHERE session_id = ? AND turn_id = ? AND item_index <= ?",
            params![text(input, "sessionId"), text(input, "turnId"), through as i64],
        )?;
        Ok(())
    })
}

pub fn mark_turn_imported(db: &CodeBotDb, input: &Value) -> Result<()> {
    let conn = db.connection();
    with_transaction(conn, || {
        conn.execute(
            "UPDATE provider_history_turns SET imported = 1, updated_at = ? WHERE session_id = ? AND turn_id = ?",
            params![text(input, "now"), text(input, "sessionId"), text(input, "turnId")],
        )?;
        conn.execute("UPDATE provider_history_staging SET imported = 1 WHERE session_id = ? AND turn_id = ?", params![text(input, "sessionId"), text(input, "turnId")])?;
        Ok(())
    })
}

fn has_compaction_schema(conn: &Connection) -> Result<bool> {
    Ok(conn.query_row("SELECT 1 AS found FROM schema_migrations WHERE version = ?", [COMPACTION_SCHEMA_VERSION], |_| Ok(())).optional()?.is_some())
}

fn compact_rows(conn: &Connection, rows: &[(i64, String)]) -> Result<i64> {
    let mut bytes = 0;
    for (row_id, item_json) in rows {
        let kept: Option<(String, String, String, i64, i64, String)> = conn
            .query_row(
                "SELECT session_id, turn_id, item_key, item_index, imported, updated_at
     FROM provider_history_staging WHERE rowid = ?",
                [row_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?)),
            )
            .optional()?;
        let Some(kept) = kept else { continue };
        conn.execute("DELETE FROM provider_history_staging WHERE rowid = ?", [row_id])?;
        conn.execute(
            "INSERT INTO provider_history_staging
       (rowid, session_id, turn_id, item_key, item_index, item_json, imported, updated_at)
     VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
            params![row_id, kept.0, kept.1, kept.2, kept.3, compacted_item_json(item_json), kept.4, kept.5],
        )?;
        bytes += item_json.len() as i64;
    }
    Ok(bytes)
}

pub fn compact_imported_turn(db: &CodeBotDb, input: &Value) -> Result<()> {
    let conn = db.connection();
    with_transaction(conn, || {
        if !has_compaction_schema(conn)? {
            return Ok(());
        }
        let mut statement = conn.prepare(&format!(
            "SELECT s.rowid AS row_id, s.item_json FROM provider_history_staging s
             JOIN provider_history_turns t ON t.session_id = s.session_id AND t.turn_id = s.turn_id
             JOIN provider_history_imports i ON i.session_id = s.session_id
             WHERE s.session_id = ? AND s.turn_id = ? AND s.imported = 1 AND NOT {}
               AND t.complete = 1 AND t.imported = 1 AND i.provider IN {COMPACTED_PROVIDERS_SQL}",
            compacted_sql("s.item_json")
        ))?;
        let rows: Vec<(i64, String)> = statement.query_map(params![text(input, "sessionId"), text(input, "turnId")], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<std::result::Result<_, _>>()?;
        drop(statement);
        compact_rows(conn, &rows)?;
        Ok(())
    })
}

pub fn compact_imported_items(db: &CodeBotDb, input: &Value) -> Result<Value> {
    let conn = db.connection();
    let after = input.get("afterRowId").and_then(Value::as_i64).unwrap_or(0);
    with_transaction(conn, || {
        if !has_compaction_schema(conn)? {
            return Ok(json!({ "lastRowId": null, "rows": 0, "bytes": 0 }));
        }
        let mut rows: Vec<(i64, String)> = Vec::new();
        let mut last = after;
        let mut bytes = 0usize;
        {
            let mut statement = conn.prepare(&format!(
                "SELECT s.rowid AS row_id, s.item_json FROM provider_history_staging s
         CROSS JOIN provider_history_turns t ON t.session_id = s.session_id AND t.turn_id = s.turn_id
         CROSS JOIN provider_history_imports i ON i.session_id = s.session_id
         WHERE s.rowid > ? AND s.imported = 1 AND NOT {}
           AND t.complete = 1 AND t.imported = 1 AND i.provider IN {COMPACTED_PROVIDERS_SQL}
         ORDER BY s.rowid",
                compacted_sql("s.item_json")
            ))?;
            let mut cursor = statement.query([after])?;
            while let Some(row) = cursor.next()? {
                let (id, json): (i64, String) = (row.get(0)?, row.get(1)?);
                last = id;
                bytes += json.len();
                rows.push((id, json));
                if rows.len() >= COMPACTION_BATCH_ROWS || bytes >= COMPACTION_BATCH_BYTES {
                    break;
                }
            }
        }
        let saved = compact_rows(conn, &rows)?;
        Ok(json!({ "lastRowId": if rows.is_empty() { Value::Null } else { json!(last) }, "rows": rows.len(), "bytes": saved }))
    })
}

pub struct CompactedRows {
    pub through: i64,
    pub rows: i64,
    pub bytes: i64,
}

pub fn compact_next_imported_rows(db: &CodeBotDb, after: i64) -> Result<Option<CompactedRows>> {
    let conn = db.connection();
    with_transaction(conn, || {
        if !has_compaction_schema(conn)? {
            return Ok(None);
        }
        let end: Option<i64> = conn.query_row(
            "SELECT MAX(row_id) FROM (SELECT rowid AS row_id FROM provider_history_staging WHERE rowid > ? ORDER BY rowid LIMIT ?)",
            params![after, COMPACTION_BATCH_ROWS as i64],
            |row| row.get(0),
        )?;
        let Some(end) = end else { return Ok(None) };
        let mut through = end;
        let mut rows: Vec<(i64, String)> = Vec::new();
        {
            let mut bytes = 0usize;
            let mut statement = conn.prepare_cached(&format!(
                "SELECT s.rowid AS row_id, s.item_json FROM provider_history_staging s
         CROSS JOIN provider_history_turns t ON t.session_id = s.session_id AND t.turn_id = s.turn_id
         CROSS JOIN provider_history_imports i ON i.session_id = s.session_id
         WHERE s.rowid > ? AND s.rowid <= ? AND s.imported = 1 AND NOT {}
           AND t.complete = 1 AND t.imported = 1 AND i.provider IN {COMPACTED_PROVIDERS_SQL}
         ORDER BY s.rowid",
                compacted_sql("s.item_json")
            ))?;
            let mut cursor = statement.query([after, end])?;
            while let Some(row) = cursor.next()? {
                let (id, json): (i64, String) = (row.get(0)?, row.get(1)?);
                bytes += json.len();
                rows.push((id, json));
                if bytes >= COMPACTION_BATCH_BYTES {
                    through = id;
                    break;
                }
            }
        }
        let bytes = compact_rows(conn, &rows)?;
        Ok(Some(CompactedRows { through, rows: rows.len() as i64, bytes }))
    })
}

pub fn drop_compacted_items(db: &CodeBotDb, input: &Value) -> Result<()> {
    let conn = db.connection();
    with_transaction(conn, || {
        conn.execute(
            &format!("DELETE FROM provider_history_staging WHERE session_id = ? AND turn_id = ? AND {}", compacted_sql("item_json")),
            params![text(input, "sessionId"), text(input, "turnId")],
        )?;
        Ok(())
    })
}

/// `importProviderHistoryMessages`: one transaction; `upserts` are the inputs of `upsertProviderHistoryMessage`.
pub fn import_messages(db: &CodeBotDb, input: &Value) -> Result<()> {
    let conn = db.connection();
    with_transaction(conn, || {
        for upsert in input.get("upserts").and_then(Value::as_array).into_iter().flatten() {
            crate::conversation_writer::upsert_provider_history_message(db, upsert)?;
        }
        if input.get("throughItemIndex").is_some_and(|v| !v.is_null()) {
            mark_items_imported_through(db, input)?;
        }
        if input.get("complete").and_then(Value::as_bool).unwrap_or(false) {
            mark_turn_imported(db, input)?;
            if input.get("compact").and_then(Value::as_bool).unwrap_or(false) {
                compact_imported_turn(db, input)?;
            }
        }
        Ok(())
    })
}
