//! MCP server rows (`mcp-server-store.ts`, table `projection_mcp_servers`), behind `CODEBOT_RUST_DB_MCP`.
//!
//! Row level: TypeScript keeps decoding (`readServer`, the limits of `isMcpServerConfig`, secret registration, logging)
//! and validation (`normalizeMcpConfig`, `mcpConfigErrors`, reserved names); Rust does the SQL and the transaction:
//! `rows`, `row`, `save` (limit, name taken, position, upsert; one transaction), `remove`, `setEnabled`,
//! `migrateCatalog` (the pin and bridge tables are passed in by TS so the constants live in one place).

use crate::line_json::parse_stored;
use crate::schema::{DbError, Result};
use crate::store::CodeBotDb;
use rusqlite::{OptionalExtension, params, types::ValueRef};
use serde_json::{Map, Value, json};

fn s<'a>(value: &'a Value, key: &str) -> &'a str {
    value.get(key).and_then(Value::as_str).unwrap_or("")
}

pub fn row_json(row: &rusqlite::Row) -> rusqlite::Result<Value> {
    let mut map = Map::new();
    for (index, name) in row.as_ref().column_names().enumerate() {
        let value = match row.get_ref(index)? {
            ValueRef::Null => Value::Null,
            ValueRef::Integer(i) => json!(i),
            ValueRef::Real(f) => json!(f),
            ValueRef::Text(t) => json!(String::from_utf8_lossy(t)),
            ValueRef::Blob(_) => Value::Null,
        };
        map.insert(name.to_string(), value);
    }
    Ok(Value::Object(map))
}

pub fn rows(db: &CodeBotDb) -> Result<Vec<Value>> {
    let mut statement = db.connection().prepare("SELECT * FROM projection_mcp_servers ORDER BY position, mcp_server_id")?;
    let rows = statement.query_map([], row_json)?.collect::<std::result::Result<Vec<_>, _>>()?;
    Ok(rows)
}

pub fn row(db: &CodeBotDb, id: &str) -> Result<Option<Value>> {
    Ok(db.connection().query_row("SELECT * FROM projection_mcp_servers WHERE mcp_server_id = ?", [id], row_json).optional()?)
}

/// `save`: `existing` is true when TS read a readable row for the id. Returns `{status: "ok" | "limit" | "nameTaken"}`.
pub fn save(db: &CodeBotDb, input: &Value) -> Result<Value> {
    let conn = db.connection();
    let existing = input.get("existing").and_then(Value::as_bool).unwrap_or(false);
    let id = s(input, "id");
    let name = s(input, "name");
    let limit = input.get("limit").and_then(Value::as_i64).unwrap_or(i64::MAX);
    let now = s(input, "now");
    crate::schema::with_transaction(conn, || {
        if !existing {
            let count: i64 = conn.query_row("SELECT COUNT(*) FROM projection_mcp_servers", [], |r| r.get(0))?;
            if count >= limit {
                return Ok(json!({ "status": "limit" }));
            }
        }
        if input.get("reserved").and_then(Value::as_bool).unwrap_or(false) {
            return Ok(json!({ "status": "nameTaken" }));
        }
        let except = if existing { Some(id) } else { None };
        let taken: Option<i64> = conn
            .query_row("SELECT 1 FROM projection_mcp_servers WHERE name = ? AND mcp_server_id IS NOT ?", params![name, except], |r| r.get(0))
            .optional()?;
        if taken.is_some() {
            return Ok(json!({ "status": "nameTaken" }));
        }
        let position: i64 = if existing {
            match conn.query_row("SELECT position FROM projection_mcp_servers WHERE mcp_server_id = ?", [id], |r| r.get(0)).optional()? {
                Some(p) => p,
                None => next_position(conn)?,
            }
        } else {
            next_position(conn)?
        };
        conn.execute(
            "INSERT INTO projection_mcp_servers (
               mcp_server_id, name, transport, enabled, command, args_json, env_json, env_passthrough_json,
               working_directory, url, headers_json, position, created_at, updated_at
             ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
             ON CONFLICT(mcp_server_id) DO UPDATE SET
               name = excluded.name, transport = excluded.transport, enabled = excluded.enabled, command = excluded.command,
               args_json = excluded.args_json, env_json = excluded.env_json, env_passthrough_json = excluded.env_passthrough_json,
               working_directory = excluded.working_directory, url = excluded.url, headers_json = excluded.headers_json,
               updated_at = excluded.updated_at",
            params![
                id,
                name,
                s(input, "transport"),
                if input.get("enabled").and_then(Value::as_bool).unwrap_or(false) { 1 } else { 0 },
                s(input, "command"),
                s(input, "argsJson"),
                s(input, "envJson"),
                s(input, "envPassthroughJson"),
                s(input, "workingDirectory"),
                s(input, "url"),
                s(input, "headersJson"),
                position,
                now,
                now,
            ],
        )?;
        Ok(json!({ "status": "ok" }))
    })
}

fn next_position(conn: &rusqlite::Connection) -> Result<i64> {
    Ok(conn.query_row("SELECT COALESCE(MAX(position) + 1, 0) FROM projection_mcp_servers", [], |r| r.get(0))?)
}

fn string_list(text: Option<&str>, expected: &[String]) -> bool {
    let Some(text) = text else { return false };
    match parse_stored(text) {
        Ok(Value::Array(items)) => items.len() == expected.len() && items.iter().zip(expected).all(|(a, b)| a.as_str() == Some(b.as_str())),
        _ => false,
    }
}

fn strings(value: &Value) -> Vec<String> {
    value.as_array().map(|a| a.iter().filter_map(|v| v.as_str().map(String::from)).collect()).unwrap_or_default()
}

/// `migrateCatalogRows`: input `pins: [{name, earlier: [[..]], current: [..]}]`, `bridges: [{name, remoteUrl, url}]`.
pub fn migrate_catalog(db: &CodeBotDb, input: &Value) -> Result<i64> {
    let conn = db.connection();
    let now = s(input, "now");
    let pins = input.get("pins").and_then(Value::as_array).cloned().unwrap_or_default();
    let bridges = input.get("bridges").and_then(Value::as_array).cloned().unwrap_or_default();
    crate::schema::with_transaction(conn, || {
        let mut converted = 0;
        let mut statement = conn.prepare("SELECT mcp_server_id, name, transport, command, args_json FROM projection_mcp_servers")?;
        let table: Vec<(String, String, String, String, Option<String>)> = statement
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)))?
            .collect::<std::result::Result<_, _>>()?;
        for (id, name, transport, command, args) in table {
            let npx = |expected_name: &str, expected_args: &[String]| {
                name == expected_name && transport == "stdio" && command == "npx" && string_list(args.as_deref(), expected_args)
            };
            if let Some(pin) = pins.iter().find(|pin| {
                pin.get("earlier").and_then(Value::as_array).is_some_and(|all| all.iter().any(|a| npx(s(pin, "name"), &strings(a))))
            }) {
                conn.execute(
                    "UPDATE projection_mcp_servers SET args_json = ?, updated_at = ? WHERE mcp_server_id = ?",
                    params![serde_json::to_string(&pin["current"]).map_err(|e| DbError::Message(e.to_string()))?, now, id],
                )?;
                converted += 1;
                continue;
            }
            let Some(bridge) = bridges.iter().find(|b| {
                npx(s(b, "name"), &["-y".to_string(), "mcp-remote@latest".to_string(), s(b, "remoteUrl").to_string()])
            }) else {
                continue;
            };
            conn.execute(
                "UPDATE projection_mcp_servers SET transport = 'http', command = '', args_json = '[]', url = ?, updated_at = ? WHERE mcp_server_id = ?",
                params![s(bridge, "url"), now, id],
            )?;
            converted += 1;
        }
        Ok(converted)
    })
}

pub fn call(db: &CodeBotDb, op: &str, input: &Value) -> Result<Value> {
    match op {
        "rows" => Ok(Value::Array(rows(db)?)),
        "row" => Ok(json!(row(db, s(input, "id"))?)),
        "save" => save(db, input),
        "remove" => {
            db.connection().execute("DELETE FROM projection_mcp_servers WHERE mcp_server_id = ?", [s(input, "id")])?;
            Ok(Value::Null)
        }
        "setEnabled" => {
            db.connection().execute(
                "UPDATE projection_mcp_servers SET enabled = ?, updated_at = ? WHERE mcp_server_id = ?",
                params![if input.get("enabled").and_then(Value::as_bool).unwrap_or(false) { 1 } else { 0 }, s(input, "now"), s(input, "id")],
            )?;
            Ok(Value::Null)
        }
        "migrateCatalog" => Ok(json!(migrate_catalog(db, input)?)),
        other => Err(DbError::Message(format!("Unknown method db:mcp.{other}"))),
    }
}

pub const METHODS: &[&str] = &["rows", "row", "save", "remove", "setEnabled", "migrateCatalog"];
