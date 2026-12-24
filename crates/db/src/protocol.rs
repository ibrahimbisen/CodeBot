//! Line protocol: request parsing and response encoding.

use crate::host::{Failure, FailureKind, Host, Rows};
use serde::Deserialize;
use serde_json::{Map, Value, json};

pub const READY_LINE: &str = "{\"kind\":\"ready\"}";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    Read,
    Write,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Param {
    Null,
    Number(f64),
    Text(String),
}

impl<'de> Deserialize<'de> for Param {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        match Value::deserialize(d)? {
            Value::Null => Ok(Param::Null),
            Value::Number(n) => Ok(Param::Number(n.as_f64().unwrap_or(f64::NAN))),
            Value::String(s) => Ok(Param::Text(s)),
            other => Err(serde::de::Error::custom(format!(
                "unsupported parameter {other}"
            ))),
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Limits {
    pub max_rows: usize,
    pub max_result_bytes: usize,
    pub max_cell_chars: usize,
    pub max_page_count: u64,
    pub busy_timeout_ms: u64,
    #[serde(default)]
    pub deadline_ms: Option<u64>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Statement {
    pub id: i64,
    pub database_path: String,
    pub mode: Mode,
    pub provision: bool,
    pub protected_tables: Vec<String>,
    pub sql: String,
    pub parameters: Vec<Param>,
    pub limits: Limits,
}

#[derive(Debug, Clone)]
pub enum Request {
    Statement(Box<Statement>),
    Close { id: i64, database_path: String },
    IntegrityCheck { id: i64, database_path: String },
}

impl Request {
    pub fn id(&self) -> i64 {
        match self {
            Request::Statement(s) => s.id,
            Request::Close { id, .. } | Request::IntegrityCheck { id, .. } => *id,
        }
    }
}

/// Parse one line. `None` means "ignore silently" (blank, not JSON, or not an
/// object with `kind` and `id`), exactly like the TS host. `Some(Err((id, msg)))`
/// is a request with an id that cannot be understood.
pub fn parse_line(line: &str) -> Option<Result<Request, (Value, String)>> {
    if line.trim().is_empty() {
        return None;
    }
    // A lone surrogate escape (a JS string cut inside an emoji) is read as U+FFFD, like `node:sqlite` stores it; a line
    // that is still not JSON is answered when its id can be found.
    let value: Value = match crate::line_json::parse_request(line) {
        Ok(value) => value,
        Err((id, message)) => return (!id.is_null()).then_some(Err((id, message))),
    };
    let object = value.as_object()?;
    let kind = object.get("kind")?.as_str().map(str::to_owned);
    let id_value = object.get("id")?.clone();
    let bad = |msg: &str| Some(Err((id_value.clone(), msg.to_owned())));
    let Some(id) = id_value.as_i64() else {
        return bad("The request id was not a number.");
    };
    let path = || {
        object
            .get("databasePath")
            .and_then(Value::as_str)
            .map(str::to_owned)
    };
    match kind.as_deref() {
        Some("close") => match path() {
            Some(database_path) => Some(Ok(Request::Close { id, database_path })),
            None => bad("The request had no databasePath."),
        },
        Some("integrity-check") => match path() {
            Some(database_path) => Some(Ok(Request::IntegrityCheck { id, database_path })),
            None => bad("The request had no databasePath."),
        },
        Some("statement") => match serde_json::from_value::<Statement>(value.clone()) {
            Ok(s) => Some(Ok(Request::Statement(Box::new(s)))),
            Err(e) => Some(Err((
                id_value,
                format!("The request was not understood: {e}"),
            ))),
        },
        _ => bad("The request kind is not known."),
    }
}

fn failure_json(f: &Failure) -> Value {
    let mut m = Map::new();
    m.insert("kind".into(), Value::String(f.kind.as_str().into()));
    m.insert("message".into(), Value::String(f.message.clone()));
    if let Some(code) = f.sqlite_code {
        m.insert("sqliteCode".into(), json!(code));
    }
    Value::Object(m)
}

pub fn response_json(id: Value, outcome: Result<Rows, Failure>) -> String {
    let value = match outcome {
        Ok(rows) => json!({"id": id, "ok": true, "result": rows.to_json()}),
        Err(f) => json!({"id": id, "ok": false, "failure": failure_json(&f)}),
    };
    value.to_string()
}

/// Handle one input line; returns the response line, if any.
pub fn handle_line(host: &mut Host, line: &str) -> Option<String> {
    match parse_line(line)? {
        Ok(request) => {
            let id = json!(request.id());
            Some(response_json(id, host.execute(&request)))
        }
        Err((id, message)) => Some(response_json(
            id,
            Err(Failure {
                kind: FailureKind::Internal,
                message,
                sqlite_code: None,
            }),
        )),
    }
}
