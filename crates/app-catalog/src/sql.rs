//! `node:sqlite` as the TypeScript stores use it: rows as plain objects (`databaseRow`, `databaseRows`), the column
//! checks of `database-rows.ts`, `withTransaction` of `sqlite-transaction.ts`, and the errors these throw.
use std::collections::HashMap;

use rusqlite::types::{Value as SqlValue, ValueRef};
use rusqlite::{Connection, params_from_iter};
use serde_json::Value;

use crate::error::{ChannelError, Thrown};
use crate::js::number_value;

/// A failure of a store call: an error the store throws on purpose (`Expected`, such as `CrmError`), or any other
/// throw (`Effect.die` in the TypeScript code: a damaged row, a failed statement).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Fail<E> {
    Expected(E),
    Defect(ChannelError),
}

impl<E> From<rusqlite::Error> for Fail<E> {
    fn from(error: rusqlite::Error) -> Self {
        Fail::Defect(sqlite_error(&error))
    }
}

/// The error `node:sqlite` throws for a failed statement: its message is SQLite's text, its `code`
/// `ERR_SQLITE_ERROR`.
pub fn sqlite_error(error: &rusqlite::Error) -> ChannelError {
    let message = match error {
        rusqlite::Error::SqliteFailure(_, Some(text)) => text.clone(),
        rusqlite::Error::SqliteFailure(failure, None) => failure.to_string(),
        other => other.to_string(),
    };
    ChannelError::thrown(&Thrown { message: &message, code: Some("ERR_SQLITE_ERROR"), ..Thrown::default() })
}

/// One row: the column names and their values as `node:sqlite` gives them (INTEGER and REAL as numbers).
pub type Row = HashMap<String, Value>;

fn json_of(value: ValueRef<'_>) -> Value {
    match value {
        ValueRef::Null => Value::Null,
        ValueRef::Integer(number) => Value::from(number),
        ValueRef::Real(number) => number_value(number),
        ValueRef::Text(text) => Value::String(String::from_utf8_lossy(text).into_owned()),
        // A `Uint8Array`: neither a string nor a number for the column checks.
        ValueRef::Blob(bytes) => Value::Array(bytes.iter().map(|byte| Value::from(*byte)).collect()),
    }
}

pub fn all<E>(db: &Connection, sql: &str, params: &[SqlValue]) -> Result<Vec<Row>, Fail<E>> {
    let mut statement = db.prepare_cached(sql)?;
    let names: Vec<String> = statement.column_names().map(str::to_owned).collect();
    let mut rows = statement.query(params_from_iter(params.iter()))?;
    let mut out = Vec::new();
    while let Some(row) = rows.next()? {
        let mut record = Row::with_capacity(names.len());
        for (index, name) in names.iter().enumerate() {
            record.insert(name.clone(), json_of(row.get_ref(index)?));
        }
        out.push(record);
    }
    Ok(out)
}

pub fn get<E>(db: &Connection, sql: &str, params: &[SqlValue]) -> Result<Option<Row>, Fail<E>> {
    Ok(all(db, sql, params)?.into_iter().next())
}

/// `statement.run(...)`: the number of changed rows.
pub fn run<E>(db: &Connection, sql: &str, params: &[SqlValue]) -> Result<usize, Fail<E>> {
    Ok(db.prepare_cached(sql)?.execute(params_from_iter(params.iter()))?)
}

pub fn text(value: impl Into<String>) -> SqlValue {
    SqlValue::Text(value.into())
}

pub fn opt_text(value: Option<impl Into<String>>) -> SqlValue {
    value.map_or(SqlValue::Null, |value| SqlValue::Text(value.into()))
}

pub fn int(value: i64) -> SqlValue {
    SqlValue::Integer(value)
}

/// A JS number bound as `node:sqlite` binds it: a whole number as an integer, else a double.
pub fn num(value: f64) -> SqlValue {
    if value.fract() == 0.0 && value.abs() < 9.3e18 { SqlValue::Integer(value as i64) } else { SqlValue::Real(value) }
}

fn invalid_column<E>(key: &str) -> Fail<E> {
    Fail::Defect(ChannelError::plain(format!("Invalid SQLite column {key}.")))
}

/// `requiredStringColumn`.
pub fn required_string<E>(row: &Row, key: &str) -> Result<String, Fail<E>> {
    row.get(key).and_then(Value::as_str).map(str::to_owned).ok_or_else(|| invalid_column(key))
}

/// `requiredNumberColumn`.
pub fn required_number<E>(row: &Row, key: &str) -> Result<f64, Fail<E>> {
    row.get(key).and_then(Value::as_f64).ok_or_else(|| invalid_column(key))
}

/// `optionalStringColumn` (a missing column is `undefined`, which the check refuses).
pub fn optional_string<E>(row: &Row, key: &str) -> Result<Option<String>, Fail<E>> {
    match row.get(key) {
        Some(Value::Null) => Ok(None),
        Some(Value::String(text)) => Ok(Some(text.clone())),
        _ => Err(invalid_column(key)),
    }
}

/// `checkedColumn(row, key, values)`.
pub fn checked<E>(row: &Row, key: &str, values: &[&str]) -> Result<String, Fail<E>> {
    match row.get(key).and_then(Value::as_str) {
        Some(text) if values.contains(&text) => Ok(text.to_owned()),
        _ => Err(invalid_column(key)),
    }
}

pub fn with_transaction<T, E>(db: &Connection, work: impl FnOnce() -> Result<T, Fail<E>>) -> Result<T, Fail<E>> {
    let open = codebot_db::schema::OpenTransaction::begin(db)?;
    let value = work()?;
    open.commit()?;
    Ok(value)
}

/// `JSON.parse(text)` with the key order of a JS object and JS numbers.
pub fn js_parse(text: &str) -> Option<Value> {
    serde_json::from_str::<Value>(text).ok().map(js_order)
}

fn js_order(value: Value) -> Value {
    match value {
        Value::Object(map) => {
            let entries = map.into_iter().map(|(key, item)| (key, js_order(item))).collect();
            Value::Object(codebot_services::js::object_order(entries).into_iter().collect())
        }
        Value::Array(items) => Value::Array(items.into_iter().map(js_order).collect()),
        Value::Number(number) => number.as_f64().map_or(Value::Number(number), number_value),
        other => other,
    }
}
