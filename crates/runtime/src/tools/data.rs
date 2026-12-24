//! The shared-data tools (`list_tables`, `query_data`, `execute_data`, `delete_table`) of `agent/data-tools.ts`, and the
//! statement scanner and parameter check of `agent-data/agent-database-rules.ts` that they use.
//!
//! The tables live behind [`AgentTables`] (the TypeScript `AgentTables` class over the agent database host).

use super::router::{Ctx, Handler};
use super::zod::S;
use super::{HandlerResult, ToolCall, ToolError, tool_failure, tool_result};
use serde_json::{Map, Value};

pub const DATA_TOOLS: [&str; 4] = ["list_tables", "query_data", "execute_data", "delete_table"];

pub const MAX_SQL_LENGTH: usize = 20_000;
pub const MAX_PARAMETERS: usize = 100;
pub const MAX_PARAMETER_BYTES: usize = 1_000_000;
pub const MAX_ROWS: usize = 500;

/// `AgentDatabaseCheck<T>`.
#[derive(Debug, Clone, PartialEq)]
pub enum Check<T> {
    Ok(T),
    Fail(String),
}

/// The shared tables. An `Err` is a failed operation (`AgentTablesError`): the text is what `String(error)` gives.
pub trait AgentTables {
    /// The rows of `list()`: `[{ name, ownerAgentId, rowCount, sql }]`.
    fn list(&mut self) -> Result<Check<Value>, String>;
    /// `{ columns, rows, truncated }`.
    fn query(&mut self, sql: &str, params: &[Value]) -> Result<Check<Value>, String>;
    /// `{ changes, lastInsertRowid }`.
    fn execute(
        &mut self,
        agent_id: &str,
        sql: &str,
        params: &[Value],
    ) -> Result<Check<Value>, String>;
    /// The name of the removed table.
    fn remove(&mut self, agent_id: &str, name: &str) -> Result<Check<Value>, String>;
}

// ---- statement scanner (`scanStatement`) ----

struct Scanned {
    words: Vec<String>,
    has_trailing_statement: bool,
    unterminated: bool,
    placeholders: Option<usize>,
}

const SEMI: usize = 0;
const OTHER: usize = 2;
const EXPLAIN: usize = 3;
const CREATE: usize = 4;
const TEMP: usize = 5;
const TRIGGER: usize = 6;
const END: usize = 7;
const START: usize = 1;
const TRANSITIONS: [[usize; 8]; 8] = [
    [1, 0, 2, 3, 4, 2, 2, 2], // nothing yet
    [1, 1, 2, 3, 4, 2, 2, 2], // START
    [1, 2, 2, 2, 2, 2, 2, 2], // a statement that the next `;` ends
    [1, 3, 3, 2, 4, 2, 2, 2], // after EXPLAIN
    [1, 4, 2, 2, 2, 4, 5, 2], // after CREATE [TEMP]
    [6, 5, 5, 5, 5, 5, 5, 5], // in a trigger
    [6, 6, 5, 5, 5, 5, 5, 7], // a `;` in a trigger
    [1, 7, 5, 5, 5, 5, 5, 5], // `; END` in a trigger
];

fn keyword_token(word: &str) -> usize {
    match word {
        "explain" => EXPLAIN,
        "create" => CREATE,
        "temp" | "temporary" => TEMP,
        "trigger" => TRIGGER,
        "end" => END,
        _ => OTHER,
    }
}

fn unit_is_space(unit: u16) -> bool {
    char::from_u32(unit as u32).is_some_and(crate::js_text::is_js_space)
}

fn find_unit(units: &[u16], target: u16, from: usize) -> Option<usize> {
    (from..units.len()).find(|&i| units[i] == target)
}

fn find_pair(units: &[u16], a: u16, b: u16, from: usize) -> Option<usize> {
    (from..units.len().saturating_sub(1)).find(|&i| units[i] == a && units[i + 1] == b)
}

/// `scanStatement(sql)` over UTF-16 units, like the TypeScript indexes.
fn scan_statement(sql: &str) -> Scanned {
    let units: Vec<u16> = sql.encode_utf16().collect();
    let at = |i: usize| units.get(i).copied();
    let mut words: Vec<String> = Vec::new();
    let (mut depth, mut index, mut state) = (0usize, 0usize, 0usize);
    let (mut ended, mut has_trailing) = (false, false);
    let mut placeholders: Option<usize> = Some(0);
    macro_rules! see {
        ($token:expr) => {{
            let token: usize = $token;
            if ended && token != SEMI {
                has_trailing = true;
            }
            state = TRANSITIONS[state][token];
            if state == START {
                ended = true;
            }
        }};
    }
    let unterminated = |words: Vec<String>, has_trailing: bool| Scanned {
        words,
        has_trailing_statement: has_trailing,
        unterminated: true,
        placeholders: None,
    };
    while index < units.len() {
        let c = units[index];
        if c == b'?' as u16 {
            if placeholders.is_some() {
                placeholders = match at(index + 1) {
                    Some(n) if (b'0' as u16..=b'9' as u16).contains(&n) => None,
                    _ => placeholders.map(|p| p + 1),
                };
            }
            see!(OTHER);
            index += 1;
            continue;
        }
        if c == b':' as u16 || c == b'@' as u16 || c == b'$' as u16 {
            placeholders = None;
        }
        if c == b'-' as u16 && at(index + 1) == Some(b'-' as u16) {
            index = find_unit(&units, b'\n' as u16, index).map_or(units.len(), |n| n + 1);
            continue;
        }
        if c == b'/' as u16 && at(index + 1) == Some(b'*' as u16) {
            let Some(end) = find_pair(&units, b'*' as u16, b'/' as u16, index + 2) else {
                return unterminated(words, has_trailing);
            };
            index = end + 2;
            continue;
        }
        if (c == b'x' as u16 || c == b'X' as u16) && at(index + 1) == Some(b'\'' as u16) {
            let Some(end) = find_unit(&units, b'\'' as u16, index + 2) else {
                return unterminated(words, has_trailing);
            };
            see!(OTHER);
            index = end + 1;
            continue;
        }
        if c == b'\'' as u16 || c == b'"' as u16 || c == b'`' as u16 {
            index += 1;
            loop {
                let Some(end) = find_unit(&units, c, index) else {
                    return unterminated(words, has_trailing);
                };
                if at(end + 1) == Some(c) {
                    index = end + 2;
                    continue;
                }
                index = end + 1;
                break;
            }
            see!(OTHER);
            continue;
        }
        if c == b'[' as u16 {
            let Some(end) = find_unit(&units, b']' as u16, index + 1) else {
                return unterminated(words, has_trailing);
            };
            see!(OTHER);
            index = end + 1;
            continue;
        }
        if c == b'(' as u16 {
            see!(OTHER);
            depth += 1;
            index += 1;
            continue;
        }
        if c == b')' as u16 {
            see!(OTHER);
            depth = depth.saturating_sub(1);
            index += 1;
            continue;
        }
        if c == b';' as u16 {
            see!(SEMI);
            index += 1;
            continue;
        }
        let word_start =
            (c < 0x80 && (c as u8).is_ascii_alphabetic()) || c == b'_' as u16 || c >= 0x80;
        if word_start {
            let mut end = index;
            while end < units.len() {
                let u = units[end];
                let ok = (u < 0x80
                    && ((u as u8).is_ascii_alphanumeric() || u == b'_' as u16 || u == b'$' as u16))
                    || u >= 0x80;
                if !ok {
                    break;
                }
                end += 1;
            }
            let word = String::from_utf16_lossy(&units[index..end]).to_lowercase();
            see!(keyword_token(&word));
            if depth == 0 {
                words.push(word);
            }
            index = end;
            continue;
        }
        if !unit_is_space(c) {
            see!(OTHER);
        }
        index += 1;
    }
    Scanned {
        words,
        has_trailing_statement: has_trailing,
        unterminated: false,
        placeholders,
    }
}

fn refusal(word: &str) -> Option<&'static str> {
    Some(match word {
        "attach" => "ATTACH is not available. Every table is already in the one shared database.",
        "detach" => "DETACH is not available.",
        "vacuum" => "VACUUM is not available.",
        "pragma" => "PRAGMA is not available. Use list_tables to read the schema of a table.",
        "analyze" => "ANALYZE is not available.",
        "reindex" => "REINDEX is not available.",
        "begin" | "commit" | "end" | "rollback" | "savepoint" | "release" => {
            "Each call runs one statement in its own transaction."
        }
        _ => return None,
    })
}

const READ_KEYWORDS: [&str; 3] = ["select", "values", "explain"];
const WRITE_KEYWORDS: [&str; 7] = [
    "insert", "replace", "update", "delete", "create", "alter", "drop",
];
const WITH_TARGETS: [&str; 6] = ["select", "values", "insert", "replace", "update", "delete"];

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Mode {
    Read,
    Write,
}

/// `checkAgentSql(sql, mode)`.
pub fn check_agent_sql(sql: &str, mode: Mode) -> Check<String> {
    use crate::js_text::{js_trim, utf16_len};
    if js_trim(sql).is_empty() {
        return Check::Fail("Send a SQL statement.".into());
    }
    if utf16_len(sql) > MAX_SQL_LENGTH {
        return Check::Fail(format!(
            "A statement may be at most {MAX_SQL_LENGTH} characters."
        ));
    }
    let scanned = scan_statement(sql);
    if scanned.unterminated {
        return Check::Fail(
            "This statement has an unterminated string, identifier, or comment.".into(),
        );
    }
    if scanned.has_trailing_statement {
        return Check::Fail("Send one SQL statement per call. Everything after the first statement would be ignored.".into());
    }
    let Some(first) = scanned.words.first() else {
        return Check::Fail("Send a SQL statement.".into());
    };
    if let Some(message) = refusal(first) {
        return Check::Fail(message.into());
    }
    let effective: Option<&str> = if first == "with" {
        scanned
            .words
            .iter()
            .skip(1)
            .map(String::as_str)
            .find(|w| WITH_TARGETS.contains(w))
    } else {
        Some(first)
    };
    let Some(effective) = effective else {
        return Check::Fail("A WITH clause must end in SELECT, INSERT, UPDATE, or DELETE.".into());
    };
    match mode {
        Mode::Read => {
            if READ_KEYWORDS.contains(&effective) {
                return Check::Ok(sql.to_string());
            }
            if WRITE_KEYWORDS.contains(&effective) {
                return Check::Fail(format!(
                    "Use execute_data for {}. query_data only reads.",
                    effective.to_uppercase()
                ));
            }
            Check::Fail(format!(
                "{} is not available. query_data runs SELECT.",
                effective.to_uppercase()
            ))
        }
        Mode::Write => {
            if WRITE_KEYWORDS.contains(&effective) {
                return Check::Ok(sql.to_string());
            }
            if READ_KEYWORDS.contains(&effective) {
                return Check::Fail(
                    "Use query_data to read rows. execute_data changes data.".into(),
                );
            }
            Check::Fail(format!("{} is not available.", effective.to_uppercase()))
        }
    }
}

/// `schemaChange(sql)`: `create`, `drop`, `alter` or `None`.
pub fn schema_change(sql: &str) -> Option<&'static str> {
    match scan_statement(sql).words.first().map(String::as_str) {
        Some("create") => Some("create"),
        Some("drop") => Some("drop"),
        Some("alter") => Some("alter"),
        _ => None,
    }
}

fn match_placeholders(sql: &str, parameters: Vec<Value>) -> Check<Vec<Value>> {
    let scanned = scan_statement(sql);
    let expected = if scanned.unterminated || scanned.has_trailing_statement {
        None
    } else {
        scanned.placeholders
    };
    let Some(expected) = expected else {
        return Check::Ok(parameters);
    };
    if expected == parameters.len() {
        return Check::Ok(parameters);
    }
    let placeholders = if expected == 1 {
        "1 ? placeholder".to_string()
    } else {
        format!("{expected} ? placeholders")
    };
    let values = if parameters.len() == 1 {
        "1 value".to_string()
    } else {
        format!("{} values", parameters.len())
    };
    Check::Fail(format!(
        "This statement has {placeholders}, but params has {values}. Give one value for each ? in order."
    ))
}

/// `checkAgentParameters(value, sql)`: the parameters as the database takes them (a boolean becomes 0 or 1).
pub fn check_agent_parameters(value: Option<&Value>, sql: &str) -> Check<Vec<Value>> {
    let value = match value {
        None | Some(Value::Null) => return match_placeholders(sql, Vec::new()),
        Some(v) => v,
    };
    let Some(items) = value.as_array() else {
        return Check::Fail(
            "params must be an array of values, one for each ? placeholder in order.".into(),
        );
    };
    if items.len() > MAX_PARAMETERS {
        return Check::Fail(format!(
            "A statement may take at most {MAX_PARAMETERS} parameters."
        ));
    }
    let mut parameters = Vec::new();
    let mut bytes = 0usize;
    for entry in items {
        match entry {
            Value::Null => parameters.push(Value::Null),
            Value::Bool(b) => parameters.push(Value::from(u8::from(*b))),
            Value::Number(n) => {
                if !n.as_f64().is_some_and(f64::is_finite) {
                    return Check::Fail("A number parameter must be finite.".into());
                }
                parameters.push(entry.clone());
            }
            Value::String(s) => {
                bytes += crate::js_text::utf16_len(s);
                parameters.push(entry.clone());
            }
            _ => return Check::Fail("Parameters must be text, numbers, booleans, or null.".into()),
        }
    }
    if bytes > MAX_PARAMETER_BYTES {
        return Check::Fail(
            "The parameters together are too large. Write fewer rows per call.".into(),
        );
    }
    match_placeholders(sql, parameters)
}

// ---- the tools ----

fn table_name_schema() -> S {
    S::strict(vec![("name", S::bounded(1, 256))])
}

fn statement_schema() -> S {
    S::strict(vec![
        ("sql", S::bounded(1, MAX_SQL_LENGTH)),
        (
            "params",
            S::array(S::Union(vec![
                S::string(),
                S::Num {
                    int: false,
                    gt: None,
                    gte: None,
                    max: None,
                },
                S::Bool,
                S::Null,
            ]))
            .opt(),
        ),
    ])
}

fn parse(schema: &S, args: &Value) -> Result<Value, ToolError> {
    schema.safe_parse(Some(args)).map_err(ToolError::Invalid)
}

fn read_result(result: Value) -> Value {
    if result.get("truncated").and_then(Value::as_bool) != Some(true) {
        return result;
    }
    let mut map: Map<String, Value> = result.as_object().cloned().unwrap_or_default();
    map.insert(
        "note".into(),
        Value::String(format!(
            "This answer stops at the first {MAX_ROWS} rows. Count with SELECT count(*), or narrow the query with WHERE, LIMIT, and OFFSET."
        )),
    );
    Value::Object(map)
}

/// `handleDataTool(tool, args, agentId, tables)`: `Ok(None)` for another tool.
pub fn handle_data_tool(
    tool: &str,
    args: Option<&Value>,
    agent_id: &str,
    tables: Option<&mut dyn AgentTables>,
) -> HandlerResult {
    if !DATA_TOOLS.contains(&tool) {
        return Ok(None);
    }
    let Some(tables) = tables else {
        return Ok(Some(tool_failure("Shared data is unavailable.")));
    };
    let args = args.unwrap_or(&Value::Null);
    let fail = |message: String| ToolError::Other(message);
    match tool {
        "list_tables" => Ok(Some(match tables.list().map_err(fail)? {
            Check::Ok(list) => tool_result(&serde_json::json!({ "tables": list })),
            Check::Fail(message) => tool_failure(&message),
        })),
        "delete_table" => {
            let input = parse(&table_name_schema(), args)?;
            let name = input["name"].as_str().unwrap_or_default();
            Ok(Some(match tables.remove(agent_id, name).map_err(fail)? {
                Check::Ok(deleted) => tool_result(&serde_json::json!({ "deleted": deleted })),
                Check::Fail(message) => tool_failure(&message),
            }))
        }
        _ => {
            let statement = parse(&statement_schema(), args)?;
            let sql = statement["sql"].as_str().unwrap_or_default();
            let parameters = match check_agent_parameters(statement.get("params"), sql) {
                Check::Ok(p) => p,
                Check::Fail(message) => return Ok(Some(tool_failure(&message))),
            };
            if tool == "execute_data" {
                return Ok(Some(
                    match tables.execute(agent_id, sql, &parameters).map_err(fail)? {
                        Check::Ok(written) => tool_result(&written),
                        Check::Fail(message) => tool_failure(&message),
                    },
                ));
            }
            Ok(Some(
                match tables.query(sql, &parameters).map_err(fail)? {
                    Check::Ok(rows) => tool_result(&read_result(rows)),
                    Check::Fail(message) => tool_failure(&message),
                },
            ))
        }
    }
}

/// The router handler of the data tools. `tables` is `None` when the app has no shared data.
pub struct DataTools<T: AgentTables> {
    pub tables: Option<T>,
}

impl<T: AgentTables> Handler for DataTools<T> {
    fn tools(&self) -> Vec<String> {
        DATA_TOOLS.iter().map(|t| t.to_string()).collect()
    }

    fn handle(&mut self, call: &ToolCall, ctx: &Ctx<'_>) -> HandlerResult {
        let tables = self.tables.as_mut().map(|t| t as &mut dyn AgentTables);
        handle_data_tool(
            &call.tool,
            call.arguments.as_ref(),
            ctx.sender_agent_id,
            tables,
        )
    }
}
