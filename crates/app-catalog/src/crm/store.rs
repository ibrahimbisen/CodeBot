//! The CRM tables (src/backend/crm/crm-store.ts): `CrmStore` reads them and `CrmWrite` changes them, one change at a
//! time, with an activity row for each change a person can see.
use std::collections::HashSet;
use std::sync::Arc;

use base64::Engine;
use rusqlite::Connection;
use rusqlite::types::Value as SqlValue;
use serde_json::{Map, Value, json};

use super::contract::{
    ACTOR_KINDS, BUILTIN_STATUS_IDS, EVERY, LIMIT_CUSTOMER_PLANS, LIMIT_PAGE, LIMIT_PENDING_PROPOSALS,
    LIMIT_STATUSES, LIMIT_TAGS, METHODS, PRIVATE_FIELDS, SOURCE_ERRORS, SOURCE_KINDS, SOURCE_STATES, TEXT_FIELDS,
    TONES, is_crm_change, is_crm_proposed_change,
};
use crate::error::ChannelError;
use crate::js::{date_parse, iso_string, local_date, number_value, stringify};
use crate::sql::{
    self, Fail, Row, checked, int, js_parse, num, opt_text, optional_string, required_number, required_string, text,
    with_transaction,
};
use crate::text::crm as texts;

/// `CrmError` (crm-handle.ts): `missing` or `refused`, with the English text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CrmError {
    pub code: &'static str,
    pub message: String,
}

impl CrmError {
    pub fn missing(message: &str) -> Self {
        Self { code: "missing", message: message.to_owned() }
    }
    pub fn refused(message: &str) -> Self {
        Self { code: "refused", message: message.to_owned() }
    }
    /// The error as Electron main sends it: `errorReference` gives `code/<code>`.
    pub fn channel(&self) -> ChannelError {
        ChannelError::tagged("CrmError", self.code, self.message.clone())
    }
}

pub type CrmFail = Fail<CrmError>;
pub type CrmResult<T> = Result<T, CrmFail>;

pub fn missing<T>(message: &str) -> CrmResult<T> {
    Err(Fail::Expected(CrmError::missing(message)))
}

pub fn refused<T>(message: &str) -> CrmResult<T> {
    Err(Fail::Expected(CrmError::refused(message)))
}

/// The error of a failed call, as `Effect.runPromise` rejects it.
pub fn channel_error(fail: CrmFail) -> ChannelError {
    match fail {
        Fail::Expected(error) => error.channel(),
        Fail::Defect(error) => error,
    }
}

/// The time source: `Date.now()` in the app; fixed in tests.
pub type Clock = Arc<dyn Fn() -> i64 + Send + Sync>;

pub fn system_clock() -> Clock {
    Arc::new(crate::js::now_ms)
}

/// The id source: `newCrmId()` in the app; a counter in the parity tests.
pub type Ids = Arc<dyn Fn() -> String + Send + Sync>;

pub fn random_ids() -> Ids {
    Arc::new(new_crm_id)
}

/// `newCrmId()`: 16 random bytes in hex.
pub fn new_crm_id() -> String {
    let mut bytes = [0u8; 16];
    if getrandom::fill(&mut bytes).is_err() {
        bytes = *uuid::Uuid::new_v4().as_bytes();
    }
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// `normalizeCrmSearch`: NFKD, no marks (`\p{M}`), lower case.
pub fn normalize_search(value: &str) -> String {
    use unicode_normalization::UnicodeNormalization;
    static MARKS: std::sync::LazyLock<regex::Regex> =
        std::sync::LazyLock::new(|| regex::Regex::new(r"\p{M}").unwrap_or_else(|error| panic!("{error}")));
    let decomposed: String = value.nfkd().collect();
    MARKS.replace_all(&decomposed, "").to_lowercase()
}

/// `searchText(text)`: `JSON.stringify` of the normalized text fields.
fn search_text(texts: &[String; 10]) -> String {
    let mut object = Map::new();
    for ((field, _), value) in TEXT_FIELDS.iter().zip(texts.iter()) {
        object.insert((*field).to_owned(), Value::String(normalize_search(value)));
    }
    stringify(&Value::Object(object))
}

/// `addCrmMonths(date, months)`.
fn add_months(date: &str, months: i64) -> Option<String> {
    let number = |range: std::ops::Range<usize>| date.get(range).and_then(|part| part.parse::<i64>().ok()).unwrap_or(0);
    let total = number(0..4) * 12 + number(5..7) - 1 + months;
    let year = total.div_euclid(12);
    let month = total.rem_euclid(12) + 1;
    if year > 9999 {
        return None;
    }
    // `Date.UTC(year, month, 0)`: a year from 0 to 99 is 1900 + year there.
    let calendar_year = if (0..=99).contains(&year) { year + 1900 } else { year };
    let last = days_in_month(calendar_year, month);
    let day = number(8..10).min(last);
    Some(format!("{year:04}-{month:02}-{day:02}"))
}

fn days_in_month(year: i64, month: i64) -> i64 {
    use codebot_workflows::schedule::days_from_civil;
    let (next_year, next_month) = if month == 12 { (year + 1, 1) } else { (year, month + 1) };
    days_from_civil(next_year, next_month, 1) - days_from_civil(year, month, 1)
}

/// `encodeCrmCursor([key, value])`.
pub fn encode_cursor(key: &str, value: Value) -> String {
    let text = stringify(&json!([key, value]));
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(text.as_bytes())
}

/// `Buffer.from(text, "base64url")`: both alphabets, white space skipped, the end at `=` or another character.
fn decode_base64url(text: &str) -> Vec<u8> {
    let mut bits: u32 = 0;
    let mut count = 0;
    let mut out = Vec::new();
    for byte in text.bytes() {
        let value = match byte {
            b'A'..=b'Z' => byte - b'A',
            b'a'..=b'z' => byte - b'a' + 26,
            b'0'..=b'9' => byte - b'0' + 52,
            b'+' | b'-' => 62,
            b'/' | b'_' => 63,
            b' ' | b'\t' | b'\n' | b'\r' | 0x0B | 0x0C => continue,
            _ => break,
        };
        bits = (bits << 6) | u32::from(value);
        count += 6;
        if count >= 8 {
            count -= 8;
            out.push((bits >> count) as u8);
            bits &= (1 << count) - 1;
        }
    }
    out
}

fn cursor_key(cursor: &str) -> CrmResult<(String, Value)> {
    let bytes = decode_base64url(cursor);
    let Some(Value::Array(items)) = js_parse(&String::from_utf8_lossy(&bytes)) else {
        return refused(texts::BAD_CURSOR);
    };
    match items.as_slice() {
        [Value::String(key), value] => Ok((key.clone(), value.clone())),
        _ => refused(texts::BAD_CURSOR),
    }
}

/// `decodeCrmNumberCursor`.
pub fn decode_number_cursor(cursor: &str) -> CrmResult<(String, i64)> {
    let (key, value) = cursor_key(cursor)?;
    match value.as_f64() {
        Some(number) if number.fract() == 0.0 && number.abs() <= crate::js::MAX_SAFE_INTEGER => {
            Ok((key, number as i64))
        }
        _ => refused(texts::BAD_CURSOR),
    }
}

fn decode_text_cursor(cursor: &str) -> CrmResult<(String, String)> {
    let (key, value) = cursor_key(cursor)?;
    match value {
        Value::String(text) => Ok((key, text)),
        _ => refused(texts::BAD_CURSOR),
    }
}

fn nullable_method(row: &Row) -> CrmResult<Option<String>> {
    if row.get("method") == Some(&Value::Null) { Ok(None) } else { checked(row, "method", &METHODS).map(Some) }
}

fn source_kind(row: &Row) -> CrmResult<Option<String>> {
    match row.get("source_kind") {
        None | Some(Value::Null) => Ok(None),
        Some(_) => checked(row, "source_kind", &SOURCE_KINDS).map(Some),
    }
}

fn source_kind_column(alias: &str) -> String {
    format!("(SELECT s.kind FROM crm_sources AS s WHERE s.source_id = {alias}.source_id)")
}

fn opt(value: &Option<String>) -> Value {
    value.as_ref().map_or(Value::Null, |text| Value::String(text.clone()))
}

/// `CrmCustomerRecord`.
#[derive(Debug, Clone)]
pub struct CustomerRecord {
    pub texts: [String; 10],
    pub id: String,
    pub number: f64,
    pub status_id: String,
    pub owner_agent_id: Option<String>,
    pub method: Option<String>,
    pub currency: String,
    pub created_at: String,
    pub updated_at: String,
    pub revision: f64,
    pub source_id: Option<String>,
    pub source_ref: Option<String>,
}

impl CustomerRecord {
    pub fn text(&self, field: &str) -> &str {
        TEXT_FIELDS.iter().position(|(name, _)| *name == field).map_or("", |index| self.texts[index].as_str())
    }

    fn json(&self) -> Map<String, Value> {
        let mut object = Map::new();
        for ((field, _), value) in TEXT_FIELDS.iter().zip(self.texts.iter()) {
            object.insert((*field).to_owned(), Value::String(value.clone()));
        }
        object.insert("id".into(), Value::String(self.id.clone()));
        object.insert("number".into(), number_value(self.number));
        object.insert("statusId".into(), Value::String(self.status_id.clone()));
        object.insert("ownerAgentId".into(), opt(&self.owner_agent_id));
        object.insert("method".into(), opt(&self.method));
        object.insert("currency".into(), Value::String(self.currency.clone()));
        object.insert("createdAt".into(), Value::String(self.created_at.clone()));
        object.insert("updatedAt".into(), Value::String(self.updated_at.clone()));
        object.insert("revision".into(), number_value(self.revision));
        object.insert("sourceId".into(), opt(&self.source_id));
        object.insert("sourceRef".into(), opt(&self.source_ref));
        object
    }
}

fn customer_texts(row: &Row) -> CrmResult<[String; 10]> {
    let mut texts: [String; 10] = Default::default();
    for (index, (_, column)) in TEXT_FIELDS.iter().enumerate() {
        texts[index] = required_string(row, column)?;
    }
    Ok(texts)
}

fn decode_customer_record(row: &Row) -> CrmResult<CustomerRecord> {
    Ok(CustomerRecord {
        texts: customer_texts(row)?,
        id: required_string(row, "customer_id")?,
        number: required_number(row, "number")?,
        status_id: required_string(row, "status_id")?,
        owner_agent_id: optional_string(row, "owner_agent_id")?,
        method: nullable_method(row)?,
        currency: required_string(row, "currency")?,
        created_at: required_string(row, "created_at")?,
        updated_at: required_string(row, "updated_at")?,
        revision: required_number(row, "revision")?,
        source_id: optional_string(row, "source_id")?,
        source_ref: optional_string(row, "source_ref")?,
    })
}

/// `CrmPlan`.
#[derive(Debug, Clone)]
pub struct Plan {
    pub id: String,
    pub customer_id: String,
    pub name: String,
    pub amount_minor: f64,
    pub every: String,
    pub starts_on: String,
    pub ends_on: Option<String>,
    pub source: Option<String>,
}

impl Plan {
    fn json(&self) -> Value {
        json!({
            "id": self.id,
            "customerId": self.customer_id,
            "name": self.name,
            "amountMinor": number_value(self.amount_minor),
            "every": self.every,
            "startsOn": self.starts_on,
            "endsOn": opt(&self.ends_on),
            "source": opt(&self.source),
        })
    }
}

fn decode_plan(row: &Row) -> CrmResult<Plan> {
    Ok(Plan {
        id: required_string(row, "plan_id")?,
        customer_id: required_string(row, "customer_id")?,
        name: required_string(row, "name")?,
        amount_minor: required_number(row, "amount_minor")?,
        every: checked(row, "every", &EVERY)?,
        starts_on: required_string(row, "starts_on")?,
        ends_on: optional_string(row, "ends_on")?,
        source: source_kind(row)?,
    })
}

/// `CrmPaymentRecord`.
#[derive(Debug, Clone)]
pub struct Payment {
    pub id: String,
    pub number: f64,
    pub customer_id: String,
    pub plan_id: Option<String>,
    pub label: String,
    pub amount_minor: f64,
    pub currency: String,
    pub due_on: String,
    pub paid_at: Option<String>,
    pub method: Option<String>,
    pub source: Option<String>,
    pub customer_number: f64,
    pub customer_name: String,
}

impl Payment {
    /// `publicPayment`.
    fn json(&self) -> Value {
        json!({
            "id": self.id,
            "number": number_value(self.number),
            "customerId": self.customer_id,
            "planId": opt(&self.plan_id),
            "label": self.label,
            "amountMinor": number_value(self.amount_minor),
            "currency": self.currency,
            "dueOn": self.due_on,
            "paidAt": opt(&self.paid_at),
            "method": opt(&self.method),
            "source": opt(&self.source),
        })
    }
}

pub(super) fn decode_payment(row: &Row) -> CrmResult<Payment> {
    Ok(Payment {
        id: required_string(row, "payment_id")?,
        number: required_number(row, "number")?,
        customer_id: required_string(row, "customer_id")?,
        plan_id: optional_string(row, "plan_id")?,
        label: required_string(row, "label")?,
        amount_minor: required_number(row, "amount_minor")?,
        currency: required_string(row, "currency")?,
        due_on: required_string(row, "due_on")?,
        paid_at: optional_string(row, "paid_at")?,
        method: nullable_method(row)?,
        source: source_kind(row)?,
        customer_number: required_number(row, "customer_number")?,
        customer_name: required_string(row, "customer_name")?,
    })
}

/// `CrmDetails`: an activity's details in the order they were set.
pub type Details = Vec<(&'static str, Value)>;

fn details_text(details: &Details) -> String {
    let object: Map<String, Value> = details.iter().map(|(key, value)| ((*key).to_owned(), value.clone())).collect();
    stringify(&Value::Object(object))
}

/// `decodeDetails`.
fn decode_details(text_value: &str) -> CrmResult<Map<String, Value>> {
    let Some(value) = js_parse(text_value) else {
        return Err(Fail::Defect(ChannelError::plain(format!("Unexpected token in JSON: {text_value}"))));
    };
    let Value::Object(object) = value else { return Ok(Map::new()) };
    Ok(object.into_iter().filter(|(_, item)| item.is_null() || item.is_string() || item.is_number()).collect())
}

pub(super) fn decode_activity(row: &Row) -> CrmResult<Value> {
    let id = required_string(row, "activity_id")?;
    let customer_id = required_string(row, "customer_id")?;
    let actor_kind = checked(row, "actor_kind", &ACTOR_KINDS)?;
    let actor_id = optional_string(row, "actor_id")?;
    let actor_name = optional_string(row, "actor_name")?;
    let kind = required_string(row, "kind")?;
    let details = decode_details(&required_string(row, "details_json")?)?;
    Ok(json!({
        "id": id,
        "customerId": customer_id,
        "actor": { "kind": actor_kind, "id": opt(&actor_id), "name": opt(&actor_name) },
        "kind": kind,
        "details": details,
        "proposedBy": opt(&optional_string(row, "proposed_by")?),
        "createdAt": required_string(row, "created_at")?,
    }))
}

fn skip_count(skipped: &Map<String, Value>, key: &str) -> Value {
    match skipped.get(key).and_then(Value::as_f64) {
        Some(value) if value.fract() == 0.0 && (0.0..=crate::js::MAX_SAFE_INTEGER).contains(&value) => {
            number_value(value)
        }
        _ => json!(0),
    }
}

/// `CrmSource`.
#[derive(Debug, Clone)]
pub struct Source {
    pub id: String,
    pub kind: String,
    pub json: Value,
}

fn decode_source(row: &Row) -> CrmResult<Source> {
    let skipped = decode_details(&required_string(row, "skipped_json")?)?;
    let id = required_string(row, "source_id")?;
    let kind = checked(row, "kind", &SOURCE_KINDS)?;
    let test_mode = required_number(row, "test_mode")? == 1.0;
    let account_label = required_string(row, "account_label")?;
    let key_hint = required_string(row, "key_hint")?;
    let state = checked(row, "state", &SOURCE_STATES)?;
    let error_code =
        if row.get("error_code") == Some(&Value::Null) { None } else { Some(checked(row, "error_code", &SOURCE_ERRORS)?) };
    let json = json!({
        "id": id,
        "kind": kind,
        "testMode": test_mode,
        "accountLabel": account_label,
        "keyHint": key_hint,
        "state": state,
        "errorCode": opt(&error_code),
        "syncedAt": opt(&optional_string(row, "synced_at")?),
        "connectedAt": required_string(row, "connected_at")?,
        "skipped": {
            "currency": skip_count(&skipped, "currency"),
            "interval": skip_count(&skipped, "interval"),
            "limit": skip_count(&skipped, "limit"),
        },
    });
    Ok(Source { id, kind, json })
}

fn editable(source: &Option<String>) -> CrmResult<()> {
    if source.is_some() { refused(texts::SOURCE_OWNED) } else { Ok(()) }
}

/// `CrmStatusRecord`.
#[derive(Debug, Clone)]
pub struct Status {
    pub id: String,
    pub label: Option<String>,
    pub tone: String,
}

fn decode_status(row: &Row) -> CrmResult<Status> {
    let status = Status {
        id: required_string(row, "status_id")?,
        label: optional_string(row, "label")?,
        tone: checked(row, "tone", &TONES)?,
    };
    required_number(row, "position")?;
    Ok(status)
}

fn decode_tag(row: &Row) -> CrmResult<(String, String)> {
    Ok((required_string(row, "tag_id")?, required_string(row, "label")?))
}

fn json_array(row: &Row, key: &str) -> CrmResult<Vec<Value>> {
    let text_value = required_string(row, key)?;
    match js_parse(&text_value) {
        Some(Value::Array(items)) => Ok(items),
        Some(_) => Err(Fail::Defect(ChannelError::plain(format!("Invalid SQLite column {key}.")))),
        None => Err(Fail::Defect(ChannelError::plain(format!("Unexpected token in JSON: {text_value}")))),
    }
}

/// `CRM_CUSTOMER_COLUMNS`.
pub fn customer_columns() -> String {
    format!(
        "c.*,
  (SELECT json_group_array(tag_id) FROM (SELECT ct.tag_id FROM crm_customer_tags AS ct
    JOIN crm_tags AS t ON t.tag_id = ct.tag_id WHERE ct.customer_id = c.customer_id ORDER BY t.label, t.tag_id)) AS tag_ids,
  (SELECT json_group_array(json_object('plan_id', plan_id, 'customer_id', customer_id, 'name', name,
    'amount_minor', amount_minor, 'every', every, 'starts_on', starts_on, 'ends_on', ends_on, 'source_kind', source_kind))
    FROM (SELECT p.*, {} AS source_kind FROM crm_plans AS p WHERE p.customer_id = c.customer_id
      ORDER BY p.starts_on, p.created_at, p.plan_id)) AS plans,
  {} AS source_kind,
  (SELECT coalesce(sum(amount_minor), 0) FROM crm_payments
    WHERE customer_id = c.customer_id AND paid_at IS NOT NULL) AS paid_minor,
  (SELECT coalesce(sum(amount_minor), 0) FROM crm_payments
    WHERE customer_id = c.customer_id AND paid_at IS NULL) AS open_minor,
  (SELECT coalesce(sum(amount_minor), 0) FROM crm_payments
    WHERE customer_id = c.customer_id AND paid_at IS NULL AND due_on < ?1) AS late_minor,
  (SELECT min(due_on) FROM crm_payments WHERE customer_id = c.customer_id AND paid_at IS NULL) AS next_due_on,
  (SELECT max(paid_at) FROM crm_payments WHERE customer_id = c.customer_id AND paid_at IS NOT NULL) AS last_paid_at",
        source_kind_column("p"),
        source_kind_column("c"),
    )
}

/// `decodeCrmCustomer`.
pub fn decode_customer(row: &Row) -> CrmResult<Value> {
    let tag_ids: Vec<Value> = json_array(row, "tag_ids")?.into_iter().filter(Value::is_string).collect();
    let mut plans = Vec::new();
    for plan in json_array(row, "plans")? {
        let Value::Object(object) = plan else {
            return Err(Fail::Defect(ChannelError::plain("Invalid SQLite column plans.")));
        };
        plans.push(decode_plan(&object.into_iter().collect())?.json());
    }
    let mut object = decode_customer_record(row)?.json();
    object.insert("tagIds".into(), Value::Array(tag_ids));
    object.insert("plans".into(), Value::Array(plans));
    object.insert("paidMinor".into(), number_value(required_number(row, "paid_minor")?));
    object.insert("openMinor".into(), number_value(required_number(row, "open_minor")?));
    object.insert("lateMinor".into(), number_value(required_number(row, "late_minor")?));
    object.insert("nextDueOn".into(), opt(&optional_string(row, "next_due_on")?));
    object.insert("lastPaidAt".into(), opt(&optional_string(row, "last_paid_at")?));
    object.insert("source".into(), opt(&source_kind(row)?));
    Ok(Value::Object(object))
}

/// `CRM_PAYMENT_SELECT`.
pub fn payment_select() -> String {
    format!(
        "SELECT p.*, c.currency, c.number AS customer_number, c.name AS customer_name,
  {} AS source_kind FROM crm_payments AS p JOIN crm_customers AS c ON c.customer_id = p.customer_id",
        source_kind_column("p")
    )
}

const ACTIVITY_PAGE_SIZE: usize = 100;
/// `AGENT_PENDING_PROPOSALS`.
pub const AGENT_PENDING_PROPOSALS: i64 = 50;

/// `CrmStore` on one connection.
pub struct Store<'a> {
    pub db: &'a Connection,
    pub clock: &'a Clock,
    pub ids: &'a Ids,
}

impl<'a> Store<'a> {
    pub fn new(db: &'a Connection, clock: &'a Clock, ids: &'a Ids) -> Self {
        Self { db, clock, ids }
    }

    /// `newCrmId()`.
    pub fn new_id(&self) -> String {
        (self.ids)()
    }

    /// `localCrmDate(now())`.
    pub fn today(&self) -> String {
        local_date((self.clock)())
    }

    /// `now().toISOString()`.
    pub fn timestamp(&self) -> String {
        iso_string((self.clock)()).unwrap_or_default()
    }

    pub fn transaction<T>(&self, work: impl FnOnce() -> CrmResult<T>) -> CrmResult<T> {
        with_transaction(self.db, work)
    }

    pub fn customer_record(&self, customer_id: &str) -> CrmResult<CustomerRecord> {
        match sql::get(self.db, "SELECT * FROM crm_customers WHERE customer_id = ?", &[text(customer_id)])? {
            Some(row) => decode_customer_record(&row),
            None => missing(texts::CUSTOMER_MISSING),
        }
    }

    pub fn customer(&self, customer_id: &str) -> CrmResult<Value> {
        let query = format!("SELECT {} FROM crm_customers AS c WHERE c.customer_id = ?2", customer_columns());
        match sql::get(self.db, &query, &[text(self.today()), text(customer_id)])? {
            Some(row) => decode_customer(&row),
            None => missing(texts::CUSTOMER_MISSING),
        }
    }

    pub fn plan(&self, plan_id: &str) -> CrmResult<Plan> {
        let query =
            format!("SELECT p.*, {} AS source_kind FROM crm_plans AS p WHERE p.plan_id = ?", source_kind_column("p"));
        match sql::get(self.db, &query, &[text(plan_id)])? {
            Some(row) => decode_plan(&row),
            None => missing(texts::PLAN_MISSING),
        }
    }

    pub fn payment(&self, payment_id: &str) -> CrmResult<Payment> {
        let query = format!("{} WHERE p.payment_id = ?", payment_select());
        match sql::get(self.db, &query, &[text(payment_id)])? {
            Some(row) => decode_payment(&row),
            None => missing(texts::PAYMENT_MISSING),
        }
    }

    pub fn status(&self, status_id: &str) -> CrmResult<Status> {
        match sql::get(self.db, "SELECT * FROM crm_statuses WHERE status_id = ?", &[text(status_id)])? {
            Some(row) => decode_status(&row),
            None => missing(texts::STATUS_MISSING),
        }
    }

    pub fn tag(&self, tag_id: &str) -> CrmResult<(String, String)> {
        match sql::get(self.db, "SELECT * FROM crm_tags WHERE tag_id = ?", &[text(tag_id)])? {
            Some(row) => decode_tag(&row),
            None => missing(texts::TAG_MISSING),
        }
    }

    pub fn statuses(&self) -> CrmResult<Vec<Status>> {
        sql::all(self.db, "SELECT * FROM crm_statuses ORDER BY position, status_id", &[])?
            .iter()
            .map(decode_status)
            .collect()
    }

    pub fn tags(&self) -> CrmResult<Vec<(String, String)>> {
        sql::all(self.db, "SELECT * FROM crm_tags ORDER BY label, tag_id", &[])?.iter().map(decode_tag).collect()
    }

    pub fn private_fields(&self) -> CrmResult<Vec<String>> {
        let mut fields = sql::all(self.db, "SELECT field FROM crm_private_fields", &[])?
            .iter()
            .map(|row| checked(row, "field", &PRIVATE_FIELDS))
            .collect::<CrmResult<Vec<String>>>()?;
        fields.sort_by_key(|field| PRIVATE_FIELDS.iter().position(|known| known == field));
        Ok(fields)
    }

    pub fn sources(&self) -> CrmResult<Vec<Source>> {
        sql::all(self.db, "SELECT * FROM crm_sources ORDER BY kind", &[])?.iter().map(decode_source).collect()
    }

    pub fn source(&self, source_id: &str) -> CrmResult<Source> {
        match sql::get(self.db, "SELECT * FROM crm_sources WHERE source_id = ?", &[text(source_id)])? {
            Some(row) => decode_source(&row),
            None => missing(texts::SOURCE_MISSING),
        }
    }

    /// `sourceOwns(change)`.
    pub fn source_owns(&self, change: &Value) -> CrmResult<bool> {
        let field = |name: &str| change.get(name).and_then(Value::as_str).unwrap_or_default().to_owned();
        match change.get("kind").and_then(Value::as_str) {
            Some("plan-update" | "plan-end") => Ok(self.plan(&field("planId"))?.source.is_some()),
            Some("payment-update" | "payment-split") => Ok(self.payment(&field("paymentId"))?.source.is_some()),
            Some("payment-paid") => {
                for payment_id in change.get("paymentIds").and_then(Value::as_array).into_iter().flatten() {
                    if self.payment(payment_id.as_str().unwrap_or_default())?.source.is_some() {
                        return Ok(true);
                    }
                }
                Ok(false)
            }
            Some("customer-update") => {
                let customer = self.customer_record(&field("customerId"))?;
                Ok(linked_id_change(&customer, change.get("patch").unwrap_or(&Value::Null)))
            }
            _ => Ok(false),
        }
    }

    pub fn tag_ids_of(&self, customer_id: &str) -> CrmResult<Vec<String>> {
        sql::all(self.db, "SELECT tag_id FROM crm_customer_tags WHERE customer_id = ?", &[text(customer_id)])?
            .iter()
            .map(|row| required_string(row, "tag_id"))
            .collect()
    }

    /// `overview()`.
    pub fn overview(&self) -> CrmResult<Value> {
        let query = format!(
            "SELECT * FROM crm_proposals WHERE state = 'pending'
           ORDER BY created_at DESC, proposal_id DESC LIMIT {LIMIT_PENDING_PROPOSALS}"
        );
        let mut proposals = Vec::new();
        for row in sql::all(self.db, &query, &[])? {
            let change_text = required_string(&row, "change_json")?;
            let Some(change) = js_parse(&change_text) else {
                return Err(Fail::Defect(ChannelError::plain(format!("Unexpected token in JSON: {change_text}"))));
            };
            if !is_crm_proposed_change(&change) {
                continue;
            }
            proposals.push(json!({
                "id": required_string(&row, "proposal_id")?,
                "agentId": required_string(&row, "agent_id")?,
                "customerId": opt(&optional_string(&row, "customer_id")?),
                "threadId": opt(&optional_string(&row, "thread_id")?),
                "reason": required_string(&row, "reason")?,
                "change": change,
                "createdAt": required_string(&row, "created_at")?,
            }));
        }
        let statuses: Vec<Value> = self
            .statuses()?
            .into_iter()
            .map(|status| json!({ "id": status.id, "label": opt(&status.label), "tone": status.tone }))
            .collect();
        let tags: Vec<Value> = self.tags()?.into_iter().map(|(id, label)| json!({ "id": id, "label": label })).collect();
        let private_fields = self.private_fields()?;
        let agent_ids = sql::all(self.db, "SELECT agent_id FROM crm_agent_access ORDER BY granted_at, agent_id", &[])?
            .iter()
            .map(|row| required_string(row, "agent_id"))
            .collect::<CrmResult<Vec<String>>>()?;
        let sources: Vec<Value> = self.sources()?.into_iter().map(|source| source.json).collect();
        Ok(json!({
            "statuses": statuses,
            "tags": tags,
            "privateFields": private_fields,
            "agentIds": agent_ids,
            "proposals": proposals,
            "sources": sources,
        }))
    }

    /// `customers(input)`.
    pub fn customers(&self, after: i64) -> CrmResult<Value> {
        let query = format!(
            "SELECT {} FROM crm_customers AS c WHERE c.number > ?2 ORDER BY c.number LIMIT ?3",
            customer_columns()
        );
        let rows = sql::all(self.db, &query, &[text(self.today()), int(after), int(LIMIT_PAGE as i64 + 1)])?;
        let customers = rows.iter().take(LIMIT_PAGE).map(decode_customer).collect::<CrmResult<Vec<Value>>>()?;
        let next = if rows.len() > LIMIT_PAGE {
            customers.last().and_then(|customer| customer.get("number").cloned()).unwrap_or(Value::Null)
        } else {
            Value::Null
        };
        Ok(json!({ "customers": customers, "next": next }))
    }

    /// `payments(input)`.
    pub fn payments(&self, state: &str, customer_id: Option<&str>, after: Option<&str>) -> CrmResult<Value> {
        let open = state == "open";
        let mut conditions = vec![if open { "p.paid_at IS NULL" } else { "p.paid_at IS NOT NULL" }];
        let mut values: Vec<SqlValue> = Vec::new();
        if let Some(customer_id) = customer_id {
            conditions.push("p.customer_id = ?");
            values.push(text(customer_id));
        }
        if let Some(after) = after {
            let (key, number) = decode_number_cursor(after)?;
            conditions.push(if open { "(p.due_on, p.number) > (?, ?)" } else { "(p.paid_at, p.number) < (?, ?)" });
            values.push(text(key));
            values.push(int(number));
        }
        let order = if open { "p.due_on, p.number" } else { "p.paid_at DESC, p.number DESC" };
        let query = format!("{} WHERE {} ORDER BY {order} LIMIT ?", payment_select(), conditions.join(" AND "));
        values.push(int(LIMIT_PAGE as i64 + 1));
        let rows = sql::all(self.db, &query, &values)?.iter().map(decode_payment).collect::<CrmResult<Vec<Payment>>>()?;
        let payments = &rows[..rows.len().min(LIMIT_PAGE)];
        let next = match payments.last() {
            Some(last) if rows.len() > LIMIT_PAGE => {
                let key = if open { last.due_on.clone() } else { last.paid_at.clone().unwrap_or_default() };
                Value::String(encode_cursor(&key, number_value(last.number)))
            }
            _ => Value::Null,
        };
        Ok(json!({ "payments": payments.iter().map(Payment::json).collect::<Vec<Value>>(), "next": next }))
    }

    /// `activity(input)`.
    pub fn activity(&self, customer_id: &str, after: Option<&str>) -> CrmResult<Value> {
        self.customer_record(customer_id)?;
        let mut values = vec![text(customer_id)];
        let mut condition = "";
        if let Some(after) = after {
            let (created_at, activity_id) = decode_text_cursor(after)?;
            condition = "AND (created_at, activity_id) < (?, ?)";
            values.push(text(created_at));
            values.push(text(activity_id));
        }
        let query = format!(
            "SELECT * FROM crm_activity WHERE customer_id = ? {condition}
           ORDER BY created_at DESC, activity_id DESC LIMIT ?"
        );
        values.push(int(ACTIVITY_PAGE_SIZE as i64 + 1));
        let rows = sql::all(self.db, &query, &values)?;
        let total = rows.len();
        let activity =
            rows.iter().take(ACTIVITY_PAGE_SIZE).map(decode_activity).collect::<CrmResult<Vec<Value>>>()?;
        let next = match activity.last() {
            Some(last) if total > ACTIVITY_PAGE_SIZE => {
                let created_at = last.get("createdAt").and_then(Value::as_str).unwrap_or_default();
                let id = last.get("id").cloned().unwrap_or(Value::Null);
                Value::String(encode_cursor(created_at, id))
            }
            _ => Value::Null,
        };
        Ok(json!({ "activity": activity, "next": next }))
    }

    /// `apply(change, actor)` with a person as the actor.
    pub fn apply(&self, change: &Value, actor: &Actor) -> CrmResult<Value> {
        if !is_crm_change(change) || actor.kind != "person" {
            return refused(texts::INVALID_CHANGE);
        }
        let (result, error) = self.transaction(|| {
            if change.get("kind").and_then(Value::as_str) == Some("proposal-decide") {
                let proposal_id = change.get("proposalId").and_then(Value::as_str).unwrap_or_default();
                let approve = change.get("approve").and_then(Value::as_bool).unwrap_or(false);
                self.decide(proposal_id, approve, actor)
            } else {
                Ok((Write::new(self, actor.clone(), None).apply(change)?, None))
            }
        })?;
        match error {
            Some(error) => Err(Fail::Expected(error)),
            None => Ok(result),
        }
    }

    /// `#decide(proposalId, approve, actor)`: the result, and the error to throw after the commit.
    fn decide(&self, proposal_id: &str, approve: bool, actor: &Actor) -> CrmResult<(Value, Option<CrmError>)> {
        let Some(row) = sql::get(
            self.db,
            "SELECT * FROM crm_proposals WHERE proposal_id = ? AND state = 'pending'",
            &[text(proposal_id)],
        )?
        else {
            return missing(texts::PROPOSAL_MISSING);
        };
        let agent_id = required_string(&row, "agent_id")?;
        let customer_id = optional_string(&row, "customer_id")?;
        let change_text = required_string(&row, "change_json")?;
        let Some(change) = js_parse(&change_text) else {
            return Err(Fail::Defect(ChannelError::plain(format!("Unexpected token in JSON: {change_text}"))));
        };
        let decide = |state: &str| -> CrmResult<usize> {
            sql::run(
                self.db,
                "UPDATE crm_proposals SET state = ?, decided_at = ?, decided_by_id = ?, decided_by_name = ?
           WHERE proposal_id = ?",
                &[text(state), text(self.timestamp()), opt_text(actor.id.clone()), opt_text(actor.name.clone()), text(proposal_id)],
            )
        };
        let reject = || -> CrmResult<()> {
            decide("rejected")?;
            let Some(customer_id) = &customer_id else { return Ok(()) };
            let kind = change.get("kind").and_then(Value::as_str).map(str::to_owned);
            Write::new(self, actor.clone(), Some(agent_id.clone())).log(
                customer_id,
                "proposal-rejected",
                &vec![("change", opt(&kind)), ("reason", Value::String(required_string(&row, "reason")?))],
            )
        };
        let done = json!({ "ok": true, "id": Value::Null });
        if !approve || !is_crm_proposed_change(&change) {
            reject()?;
            return Ok((done, approve.then(|| CrmError::missing(texts::PROPOSAL_MISSING))));
        }
        if self.source_owns_or_gone(&change)? {
            reject()?;
            return Ok((done, Some(CrmError::refused(texts::SOURCE_OWNED))));
        }
        let applied = with_transaction(self.db, || Write::new(self, actor.clone(), Some(agent_id.clone())).apply(&change));
        match applied {
            Ok(result) => {
                decide("approved")?;
                Ok((result, None))
            }
            Err(Fail::Expected(error)) if !self.db.is_autocommit() && error.code != "refused" => {
                reject()?;
                Ok((done, Some(error)))
            }
            Err(error) => Err(error),
        }
    }

    fn source_owns_or_gone(&self, change: &Value) -> CrmResult<bool> {
        match self.source_owns(change) {
            Err(Fail::Expected(_)) => Ok(false),
            other => other,
        }
    }
}

/// `linkedIdChange(customer, patch)`.
fn linked_id_change(customer: &CustomerRecord, patch: &Value) -> bool {
    customer.source_id.is_some()
        && patch
            .get("stripeCustomerId")
            .is_some_and(|value| value.as_str() != Some(customer.text("stripeCustomerId")))
}

/// `CrmActor`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Actor {
    pub kind: &'static str,
    pub id: Option<String>,
    pub name: Option<String>,
}

impl Actor {
    /// `LOCAL_PERSON` of crm-handlers.ts.
    pub fn local_person() -> Self {
        Self { kind: "person", id: None, name: None }
    }
}

/// The input of `insertPayment`.
pub struct NewPayment<'p> {
    pub customer_id: &'p str,
    pub plan_id: Option<String>,
    pub label: &'p str,
    pub amount_minor: f64,
    pub due_on: &'p str,
    pub paid_at: Option<String>,
    pub method: Option<String>,
    pub source: Option<(&'p str, &'p str)>,
}

/// The input of `createCustomer`.
#[derive(Default)]
pub struct NewCustomer {
    pub name: String,
    pub texts: Vec<(&'static str, String)>,
    pub status_id: Option<String>,
    pub owner_agent_id: Option<String>,
    pub method: Option<String>,
    pub currency: String,
    pub tag_ids: Vec<String>,
}

impl NewCustomer {
    fn from_value(input: &Value) -> Self {
        let string = |name: &str| input.get(name).and_then(Value::as_str).map(str::to_owned);
        Self {
            name: string("name").unwrap_or_default(),
            texts: TEXT_FIELDS
                .iter()
                .skip(1)
                .filter_map(|(field, _)| string(field).map(|value| (*field, value)))
                .collect(),
            status_id: string("statusId"),
            owner_agent_id: string("ownerAgentId"),
            method: string("method"),
            currency: string("currency").unwrap_or_default(),
            tag_ids: input
                .get("tagIds")
                .and_then(Value::as_array)
                .map(|ids| ids.iter().filter_map(Value::as_str).map(str::to_owned).collect())
                .unwrap_or_default(),
        }
    }
}

/// `CrmWrite`: one change by one actor at one time.
pub struct Write<'s, 'a> {
    store: &'s Store<'a>,
    actor: Actor,
    proposed_by: Option<String>,
    at: String,
    touched: Vec<String>,
}

fn s(value: &str) -> Value {
    Value::String(value.to_owned())
}

impl<'s, 'a> Write<'s, 'a> {
    pub fn new(store: &'s Store<'a>, actor: Actor, proposed_by: Option<String>) -> Self {
        let at = store.timestamp();
        Self { store, actor, proposed_by, at, touched: Vec::new() }
    }

    fn db(&self) -> &'a Connection {
        self.store.db
    }

    pub fn at(&self) -> &str {
        &self.at
    }

    /// `apply(change)`.
    pub fn apply(mut self, change: &Value) -> CrmResult<Value> {
        if change.get("kind").and_then(Value::as_str) == Some("customer-update")
            && let Some(base) = change.get("baseRevision")
        {
            let customer_id = change.get("customerId").and_then(Value::as_str).unwrap_or_default();
            if Some(self.store.customer_record(customer_id)?.revision) != base.as_f64() {
                return Ok(json!({ "ok": false, "conflict": "revision" }));
            }
        }
        let id = self.apply_change(change)?;
        self.finish()?;
        Ok(json!({ "ok": true, "id": id.map_or(Value::Null, Value::String) }))
    }

    /// `finish()`.
    pub fn finish(&mut self) -> CrmResult<()> {
        for customer_id in std::mem::take(&mut self.touched) {
            sql::run(
                self.db(),
                "UPDATE crm_customers SET revision = revision + 1, updated_at = ? WHERE customer_id = ?",
                &[text(&self.at), text(customer_id)],
            )?;
        }
        Ok(())
    }

    /// `log(customerId, kind, details)`.
    pub fn log(&self, customer_id: &str, kind: &str, details: &Details) -> CrmResult<()> {
        sql::run(
            self.db(),
            "INSERT INTO crm_activity (activity_id, customer_id, actor_kind, actor_id, actor_name, kind, details_json,
           proposed_by, created_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)",
            &[
                text(self.store.new_id()),
                text(customer_id),
                text(self.actor.kind),
                opt_text(self.actor.id.clone()),
                opt_text(self.actor.name.clone()),
                text(kind),
                text(details_text(details)),
                opt_text(self.proposed_by.clone()),
                text(&self.at),
            ],
        )?;
        Ok(())
    }

    /// `record(customerId, kind, details)`.
    pub fn record(&mut self, customer_id: &str, kind: &str, details: Details) -> CrmResult<()> {
        self.log(customer_id, kind, &details)?;
        if !self.touched.iter().any(|known| known == customer_id) {
            self.touched.push(customer_id.to_owned());
        }
        Ok(())
    }

    /// `nextNumber(name)`.
    pub fn next_number(&self, name: &str) -> CrmResult<f64> {
        let row = sql::get(
            self.db(),
            "INSERT INTO crm_counters (name, value) VALUES (?, 1)
           ON CONFLICT(name) DO UPDATE SET value = value + 1 RETURNING value",
            &[text(name)],
        )?;
        required_number(&row.unwrap_or_default(), "value")
    }

    fn count(&self, query: &str, values: &[SqlValue]) -> CrmResult<f64> {
        required_number(&sql::get(self.db(), query, values)?.unwrap_or_default(), "count")
    }

    fn apply_change(&mut self, change: &Value) -> CrmResult<Option<String>> {
        let field = |name: &str| change.get(name).and_then(Value::as_str).unwrap_or_default().to_owned();
        let kind = field("kind");
        match kind.as_str() {
            "customer-create" => {
                let input = NewCustomer::from_value(change.get("customer").unwrap_or(&Value::Null));
                Ok(Some(self.create_customer(&input)?))
            }
            "customer-update" => {
                let customer = self.store.customer_record(&field("customerId"))?;
                self.update_customer(&customer, change.get("patch").unwrap_or(&Value::Null))?;
                Ok(None)
            }
            "customer-tags" => {
                let tag_ids = string_list(change.get("tagIds"));
                self.set_tags(&field("customerId"), &tag_ids)?;
                Ok(None)
            }
            "customer-delete" => {
                let customer = self.store.customer_record(&field("customerId"))?;
                if let Some(source_ref) = &customer.source_ref {
                    sql::run(self.db(), "INSERT OR IGNORE INTO crm_source_ignored (source_ref) VALUES (?)", &[text(source_ref)])?;
                }
                sql::run(self.db(), "DELETE FROM crm_customers WHERE customer_id = ?", &[text(&customer.id)])?;
                Ok(None)
            }
            "plan-create" => Ok(Some(self.create_plan(change.get("plan").unwrap_or(&Value::Null))?)),
            "plan-update" => {
                self.update_plan(&field("planId"), change.get("patch").unwrap_or(&Value::Null))?;
                Ok(None)
            }
            "plan-end" => {
                self.end_plan(&field("planId"), &field("endsOn"))?;
                Ok(None)
            }
            "plan-delete" => {
                self.delete_plan(&field("planId"))?;
                Ok(None)
            }
            "payment-create" => Ok(Some(self.create_payment(change.get("payment").unwrap_or(&Value::Null))?)),
            "payment-update" => {
                self.update_payment(&field("paymentId"), change.get("patch").unwrap_or(&Value::Null))?;
                Ok(None)
            }
            "payment-paid" => {
                let paid_at = change.get("paidAt").and_then(Value::as_str).map(str::to_owned);
                for payment_id in string_list(change.get("paymentIds")) {
                    self.mark_paid(&payment_id, paid_at.as_deref())?;
                }
                Ok(None)
            }
            "payment-split" => {
                let parts: Vec<(f64, String)> = change
                    .get("parts")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                    .map(|part| {
                        (
                            part.get("amountMinor").and_then(Value::as_f64).unwrap_or(0.0),
                            part.get("dueOn").and_then(Value::as_str).unwrap_or_default().to_owned(),
                        )
                    })
                    .collect();
                self.split(&field("paymentId"), &parts)?;
                Ok(None)
            }
            "payment-delete" => {
                let payment = self.store.payment(&field("paymentId"))?;
                editable(&payment.source)?;
                sql::run(self.db(), "DELETE FROM crm_payments WHERE payment_id = ?", &[text(&payment.id)])?;
                self.record(
                    &payment.customer_id,
                    "payment-deleted",
                    vec![
                        ("number", number_value(payment.number)),
                        ("label", s(&payment.label)),
                        ("amountMinor", number_value(payment.amount_minor)),
                        ("currency", s(&payment.currency)),
                        ("paidAt", opt(&payment.paid_at)),
                    ],
                )?;
                Ok(None)
            }
            "tag-create" => Ok(Some(self.create_tag(&field("label"))?)),
            "tag-delete" => {
                self.delete_tag(&field("tagId"))?;
                Ok(None)
            }
            "status-create" => Ok(Some(self.create_status(&field("label"))?)),
            "status-rename" => {
                self.rename_status(&field("statusId"), &field("label"))?;
                Ok(None)
            }
            "status-delete" => {
                self.delete_status(&field("statusId"), &field("replaceWith"))?;
                Ok(None)
            }
            "private-fields" => {
                self.db().execute_batch("DELETE FROM crm_private_fields")?;
                for private in string_list(change.get("fields")) {
                    sql::run(self.db(), "INSERT INTO crm_private_fields (field) VALUES (?)", &[text(private)])?;
                }
                Ok(None)
            }
            "agent-access" => {
                let agent_ids = change.get("agentIds").cloned().unwrap_or(Value::Array(Vec::new()));
                sql::run(
                    self.db(),
                    "DELETE FROM crm_agent_access WHERE agent_id NOT IN (SELECT value FROM json_each(?))",
                    &[text(stringify(&agent_ids))],
                )?;
                for agent_id in string_list(Some(&agent_ids)) {
                    sql::run(
                        self.db(),
                        "INSERT OR IGNORE INTO crm_agent_access (agent_id, granted_at) VALUES (?, ?)",
                        &[text(agent_id), text(&self.at)],
                    )?;
                }
                Ok(None)
            }
            _ => refused(texts::INVALID_CHANGE),
        }
    }

    /// `createCustomer(input)`.
    pub fn create_customer(&mut self, input: &NewCustomer) -> CrmResult<String> {
        let status_id = input.status_id.clone().unwrap_or_else(|| "lead".to_owned());
        self.store.status(&status_id)?;
        for tag_id in &input.tag_ids {
            self.store.tag(tag_id)?;
        }
        let mut texts_of: [String; 10] = Default::default();
        texts_of[0] = input.name.clone();
        for (index, (field, _)) in TEXT_FIELDS.iter().enumerate().skip(1) {
            texts_of[index] =
                input.texts.iter().find(|(name, _)| name == field).map(|(_, value)| value.clone()).unwrap_or_default();
        }
        let customer_id = self.store.new_id();
        let number = self.next_number("customer")?;
        let mut values = vec![
            text(&customer_id),
            num(number),
            text(&texts_of[0]),
            text(&status_id),
            opt_text(input.owner_agent_id.clone()),
            opt_text(input.method.clone()),
            text(&input.currency),
        ];
        values.extend(texts_of.iter().skip(1).map(text));
        values.extend([text(search_text(&texts_of)), text(&self.at), text(&self.at)]);
        sql::run(
            self.db(),
            "INSERT INTO crm_customers (customer_id, number, name, status_id, owner_agent_id, method, currency,
           contact_name, contact_email, phone, billing_email, domain, tax_id, address, stripe_customer_id, notes,
           search_text, created_at, updated_at, revision)
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, 1)",
            &values,
        )?;
        for tag_id in &input.tag_ids {
            sql::run(
                self.db(),
                "INSERT INTO crm_customer_tags (customer_id, tag_id) VALUES (?, ?)",
                &[text(&customer_id), text(tag_id)],
            )?;
        }
        self.log(&customer_id, "customer-created", &vec![("number", number_value(number))])?;
        Ok(customer_id)
    }

    fn update_customer(&mut self, customer: &CustomerRecord, patch: &Value) -> CrmResult<()> {
        if linked_id_change(customer, patch) {
            return refused(texts::SOURCE_OWNED);
        }
        let mut sets: Vec<String> = Vec::new();
        let mut values: Vec<SqlValue> = Vec::new();
        let mut texts_of = customer.texts.clone();
        let mut text_changed = false;
        for (index, (field, column)) in TEXT_FIELDS.iter().enumerate() {
            let Some(value) = patch.get(*field).and_then(Value::as_str) else { continue };
            if value == customer.texts[index] {
                continue;
            }
            sets.push(format!("{column} = ?"));
            values.push(text(value));
            texts_of[index] = value.to_owned();
            text_changed = true;
            self.record(
                &customer.id,
                "field-changed",
                vec![("field", s(field)), ("from", s(&customer.texts[index])), ("to", s(value))],
            )?;
        }
        if text_changed {
            sets.push("search_text = ?".into());
            values.push(text(search_text(&texts_of)));
        }
        if let Some(status_id) = patch.get("statusId").and_then(Value::as_str)
            && status_id != customer.status_id
        {
            let from = self.store.status(&customer.status_id)?;
            let to = self.store.status(status_id)?;
            sets.push("status_id = ?".into());
            values.push(text(&to.id));
            self.status_changed(&customer.id, &from, &to)?;
        }
        if let Some(owner) = patch.get("ownerAgentId") {
            let owner = owner.as_str().map(str::to_owned);
            if owner != customer.owner_agent_id {
                sets.push("owner_agent_id = ?".into());
                values.push(opt_text(owner.clone()));
                self.record(
                    &customer.id,
                    "field-changed",
                    vec![("field", s("ownerAgentId")), ("from", opt(&customer.owner_agent_id)), ("to", opt(&owner))],
                )?;
            }
        }
        if let Some(method) = patch.get("method") {
            let method = method.as_str().map(str::to_owned);
            if method != customer.method {
                sets.push("method = ?".into());
                values.push(opt_text(method.clone()));
                self.record(
                    &customer.id,
                    "field-changed",
                    vec![("field", s("method")), ("from", opt(&customer.method)), ("to", opt(&method))],
                )?;
            }
        }
        if let Some(currency) = patch.get("currency").and_then(Value::as_str)
            && currency != customer.currency
        {
            let used = self.count("SELECT count(*) AS count FROM crm_plans WHERE customer_id = ?", &[text(&customer.id)])?
                + self.count("SELECT count(*) AS count FROM crm_payments WHERE customer_id = ?", &[text(&customer.id)])?;
            if used > 0.0 {
                return refused(texts::CURRENCY_IN_USE);
            }
            sets.push("currency = ?".into());
            values.push(text(currency));
            self.record(
                &customer.id,
                "field-changed",
                vec![("field", s("currency")), ("from", s(&customer.currency)), ("to", s(currency))],
            )?;
        }
        if sets.is_empty() {
            return Ok(());
        }
        values.push(text(&customer.id));
        sql::run(self.db(), &format!("UPDATE crm_customers SET {} WHERE customer_id = ?", sets.join(", ")), &values)?;
        Ok(())
    }

    fn status_changed(&mut self, customer_id: &str, from: &Status, to: &Status) -> CrmResult<()> {
        self.record(
            customer_id,
            "status-changed",
            vec![("from", s(&from.id)), ("to", s(&to.id)), ("fromLabel", opt(&from.label)), ("toLabel", opt(&to.label))],
        )
    }

    fn labels(&self, tag_ids: &[String]) -> CrmResult<Value> {
        if tag_ids.is_empty() {
            return Ok(Value::Null);
        }
        let labels = tag_ids.iter().map(|tag_id| Ok(self.store.tag(tag_id)?.1)).collect::<CrmResult<Vec<String>>>()?;
        Ok(Value::String(labels.join(", ")))
    }

    fn set_tags(&mut self, customer_id: &str, tag_ids: &[String]) -> CrmResult<()> {
        self.store.customer_record(customer_id)?;
        for tag_id in tag_ids {
            self.store.tag(tag_id)?;
        }
        let mut current: Vec<String> = Vec::new();
        for tag_id in self.store.tag_ids_of(customer_id)? {
            if !current.contains(&tag_id) {
                current.push(tag_id);
            }
        }
        let wanted: HashSet<&String> = tag_ids.iter().collect();
        let added: Vec<String> = tag_ids.iter().filter(|tag_id| !current.contains(tag_id)).cloned().collect();
        let removed: Vec<String> = current.iter().filter(|tag_id| !wanted.contains(tag_id)).cloned().collect();
        if added.is_empty() && removed.is_empty() {
            return Ok(());
        }
        let details = vec![("added", self.labels(&added)?), ("removed", self.labels(&removed)?)];
        for tag_id in &removed {
            sql::run(
                self.db(),
                "DELETE FROM crm_customer_tags WHERE customer_id = ? AND tag_id = ?",
                &[text(customer_id), text(tag_id)],
            )?;
        }
        for tag_id in &added {
            sql::run(
                self.db(),
                "INSERT INTO crm_customer_tags (customer_id, tag_id) VALUES (?, ?)",
                &[text(customer_id), text(tag_id)],
            )?;
        }
        self.record(customer_id, "tags-changed", details)
    }

    /// `insertPayment(input)`: the id and number of the new payment.
    pub fn insert_payment(&self, input: NewPayment<'_>) -> CrmResult<(String, f64)> {
        let id = self.store.new_id();
        let number = self.next_number("payment")?;
        sql::run(
            self.db(),
            "INSERT INTO crm_payments (payment_id, number, customer_id, plan_id, label, amount_minor, due_on, paid_at,
           method, source_id, source_ref, created_at, updated_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
            &[
                text(&id),
                num(number),
                text(input.customer_id),
                opt_text(input.plan_id),
                text(input.label),
                num(input.amount_minor),
                text(input.due_on),
                opt_text(input.paid_at),
                opt_text(input.method),
                opt_text(input.source.map(|(id, _)| id)),
                opt_text(input.source.map(|(_, reference)| reference)),
                text(&self.at),
                text(&self.at),
            ],
        )?;
        Ok((id, number))
    }

    fn create_plan(&mut self, input: &Value) -> CrmResult<String> {
        let field = |name: &str| input.get(name).and_then(Value::as_str).unwrap_or_default().to_owned();
        let amount = input.get("amountMinor").and_then(Value::as_f64).unwrap_or(0.0);
        let customer = self.store.customer_record(&field("customerId"))?;
        if self.count("SELECT count(*) AS count FROM crm_plans WHERE customer_id = ?", &[text(&customer.id)])?
            >= LIMIT_CUSTOMER_PLANS as f64
        {
            return refused(texts::TOO_MANY_PLANS);
        }
        let plan_id = self.store.new_id();
        let (name, every, starts_on) = (field("name"), field("every"), field("startsOn"));
        sql::run(
            self.db(),
            "INSERT INTO crm_plans (plan_id, customer_id, name, amount_minor, every, starts_on, ends_on, created_at, updated_at)
         VALUES (?, ?, ?, ?, ?, ?, NULL, ?, ?)",
            &[
                text(&plan_id),
                text(&customer.id),
                text(&name),
                num(amount),
                text(&every),
                text(&starts_on),
                text(&self.at),
                text(&self.at),
            ],
        )?;
        let (_, payment_number) = self.insert_payment(NewPayment {
            customer_id: &customer.id,
            plan_id: Some(plan_id.clone()),
            label: &name,
            amount_minor: amount,
            due_on: &starts_on,
            paid_at: None,
            method: customer.method.clone(),
            source: None,
        })?;
        self.record(
            &customer.id,
            "plan-created",
            vec![
                ("plan", s(&name)),
                ("amountMinor", number_value(amount)),
                ("currency", s(&customer.currency)),
                ("every", s(&every)),
                ("startsOn", s(&starts_on)),
                ("payment", number_value(payment_number)),
            ],
        )?;
        Ok(plan_id)
    }

    fn update_plan(&mut self, plan_id: &str, patch: &Value) -> CrmResult<()> {
        let plan = self.store.plan(plan_id)?;
        editable(&plan.source)?;
        let customer = self.store.customer_record(&plan.customer_id)?;
        let changed = |write: &mut Self, field: &str, from: Value, to: Value| {
            write.record(
                &plan.customer_id,
                "plan-changed",
                vec![("plan", s(&plan.name)), ("field", s(field)), ("from", from), ("to", to), ("currency", s(&customer.currency))],
            )
        };
        if let Some(name) = patch.get("name").and_then(Value::as_str)
            && name != plan.name
        {
            sql::run(
                self.db(),
                "UPDATE crm_plans SET name = ?, updated_at = ? WHERE plan_id = ?",
                &[text(name), text(&self.at), text(plan_id)],
            )?;
            changed(self, "name", s(&plan.name), s(name))?;
        }
        if let Some(amount) = patch.get("amountMinor").and_then(Value::as_f64)
            && amount != plan.amount_minor
        {
            sql::run(
                self.db(),
                "UPDATE crm_plans SET amount_minor = ?, updated_at = ? WHERE plan_id = ?",
                &[num(amount), text(&self.at), text(plan_id)],
            )?;
            sql::run(
                self.db(),
                "UPDATE crm_payments SET amount_minor = ?, updated_at = ?
           WHERE plan_id = ? AND paid_at IS NULL AND amount_minor = ?",
                &[num(amount), text(&self.at), text(plan_id), num(plan.amount_minor)],
            )?;
            changed(self, "amountMinor", number_value(plan.amount_minor), number_value(amount))?;
        }
        if let Some(every) = patch.get("every").and_then(Value::as_str)
            && every != plan.every
        {
            sql::run(
                self.db(),
                "UPDATE crm_plans SET every = ?, updated_at = ? WHERE plan_id = ?",
                &[text(every), text(&self.at), text(plan_id)],
            )?;
            changed(self, "every", s(&plan.every), s(every))?;
        }
        Ok(())
    }

    fn remove_open_payments(&self, plan_id: &str, after: Option<&str>) -> CrmResult<usize> {
        match after {
            None => sql::run(self.db(), "DELETE FROM crm_payments WHERE plan_id = ? AND paid_at IS NULL ", &[text(plan_id)]),
            Some(after) => sql::run(
                self.db(),
                "DELETE FROM crm_payments WHERE plan_id = ? AND paid_at IS NULL AND due_on > ?",
                &[text(plan_id), text(after)],
            ),
        }
    }

    fn end_plan(&mut self, plan_id: &str, ends_on: &str) -> CrmResult<()> {
        let plan = self.store.plan(plan_id)?;
        editable(&plan.source)?;
        if ends_on < plan.starts_on.as_str() {
            return refused(texts::PLAN_ENDS_BEFORE_START);
        }
        if Some(ends_on) == plan.ends_on.as_deref() {
            return Ok(());
        }
        sql::run(
            self.db(),
            "UPDATE crm_plans SET ends_on = ?, updated_at = ? WHERE plan_id = ?",
            &[text(ends_on), text(&self.at), text(plan_id)],
        )?;
        let removed = self.remove_open_payments(plan_id, Some(ends_on))?;
        self.record(
            &plan.customer_id,
            "plan-ended",
            vec![("plan", s(&plan.name)), ("endsOn", s(ends_on)), ("removedPayments", json!(removed))],
        )
    }

    fn delete_plan(&mut self, plan_id: &str) -> CrmResult<()> {
        let plan = self.store.plan(plan_id)?;
        editable(&plan.source)?;
        let removed = self.remove_open_payments(plan_id, None)?;
        sql::run(self.db(), "DELETE FROM crm_plans WHERE plan_id = ?", &[text(plan_id)])?;
        self.record(&plan.customer_id, "plan-deleted", vec![("plan", s(&plan.name)), ("removedPayments", json!(removed))])
    }

    fn create_payment(&mut self, input: &Value) -> CrmResult<String> {
        let field = |name: &str| input.get(name).and_then(Value::as_str).unwrap_or_default().to_owned();
        let amount = input.get("amountMinor").and_then(Value::as_f64).unwrap_or(0.0);
        let customer = self.store.customer_record(&field("customerId"))?;
        let paid_at = match input.get("paidAt").and_then(Value::as_str).filter(|text| !text.is_empty()) {
            Some(value) => Some(iso_of(value)?),
            None => None,
        };
        let method = match input.get("method") {
            None => customer.method.clone(),
            Some(method) => method.as_str().map(str::to_owned),
        };
        let (label, due_on) = (field("label"), field("dueOn"));
        let (id, number) = self.insert_payment(NewPayment {
            customer_id: &customer.id,
            plan_id: None,
            label: &label,
            amount_minor: amount,
            due_on: &due_on,
            paid_at: paid_at.clone(),
            method,
            source: None,
        })?;
        self.record(
            &customer.id,
            "payment-created",
            vec![
                ("number", number_value(number)),
                ("label", s(&label)),
                ("amountMinor", number_value(amount)),
                ("currency", s(&customer.currency)),
                ("dueOn", s(&due_on)),
                ("paidAt", opt(&paid_at)),
            ],
        )?;
        Ok(id)
    }

    fn update_payment(&mut self, payment_id: &str, patch: &Value) -> CrmResult<()> {
        let payment = self.store.payment(payment_id)?;
        editable(&payment.source)?;
        let fields: [(&'static str, &str, Value); 4] = [
            ("label", "label", s(&payment.label)),
            ("amountMinor", "amount_minor", number_value(payment.amount_minor)),
            ("dueOn", "due_on", s(&payment.due_on)),
            ("method", "method", opt(&payment.method)),
        ];
        for (field, column, from) in fields {
            let Some(to) = patch.get(field) else { continue };
            let to = if to.is_number() { number_value(to.as_f64().unwrap_or(0.0)) } else { to.clone() };
            if same(&to, &from) {
                continue;
            }
            let bound = match &to {
                Value::String(value) => text(value),
                Value::Number(value) => num(value.as_f64().unwrap_or(0.0)),
                _ => SqlValue::Null,
            };
            sql::run(
                self.db(),
                &format!("UPDATE crm_payments SET {column} = ?, updated_at = ? WHERE payment_id = ?"),
                &[bound, text(&self.at), text(payment_id)],
            )?;
            self.record(
                &payment.customer_id,
                "payment-changed",
                vec![
                    ("number", number_value(payment.number)),
                    ("field", s(field)),
                    ("from", from),
                    ("to", to),
                    ("currency", s(&payment.currency)),
                ],
            )?;
        }
        Ok(())
    }

    fn mark_paid(&mut self, payment_id: &str, paid_at: Option<&str>) -> CrmResult<()> {
        let payment = self.store.payment(payment_id)?;
        editable(&payment.source)?;
        const UPDATE: &str = "UPDATE crm_payments SET paid_at = ?, updated_at = ? WHERE payment_id = ?";
        let Some(paid_at) = paid_at else {
            if payment.paid_at.is_none() {
                return Ok(());
            }
            sql::run(self.db(), UPDATE, &[SqlValue::Null, text(&self.at), text(payment_id)])?;
            return self.record(
                &payment.customer_id,
                "payment-unpaid",
                vec![("number", number_value(payment.number)), ("label", s(&payment.label))],
            );
        };
        let at = iso_of(paid_at)?;
        if let Some(before) = &payment.paid_at {
            if *before == at {
                return Ok(());
            }
            sql::run(self.db(), UPDATE, &[text(&at), text(&self.at), text(payment_id)])?;
            return self.record(
                &payment.customer_id,
                "payment-changed",
                vec![
                    ("number", number_value(payment.number)),
                    ("field", s("paidAt")),
                    ("from", s(before)),
                    ("to", s(&at)),
                ],
            );
        }
        sql::run(self.db(), UPDATE, &[text(&at), text(&self.at), text(payment_id)])?;
        self.record(
            &payment.customer_id,
            "payment-paid",
            vec![
                ("number", number_value(payment.number)),
                ("label", s(&payment.label)),
                ("amountMinor", number_value(payment.amount_minor)),
                ("currency", s(&payment.currency)),
                ("paidAt", s(&at)),
            ],
        )?;
        if let Some(plan_id) = &payment.plan_id {
            self.next_plan_payment(plan_id, payment.method.clone())?;
        }
        Ok(())
    }

    fn next_plan_payment(&mut self, plan_id: &str, paid_method: Option<String>) -> CrmResult<()> {
        let plan = self.store.plan(plan_id)?;
        let months = match plan.every.as_str() {
            "month" => 1,
            "quarter" => 3,
            "year" => 12,
            _ => return Ok(()),
        };
        if self.count("SELECT count(*) AS count FROM crm_payments WHERE plan_id = ? AND paid_at IS NULL", &[text(plan_id)])?
            > 0.0
        {
            return Ok(());
        }
        let last_row = sql::get(self.db(), "SELECT max(due_on) AS due_on FROM crm_payments WHERE plan_id = ?", &[text(plan_id)])?;
        let last = match last_row {
            Some(row) => optional_string(&row, "due_on")?,
            None => None,
        };
        let mut due_on: Option<String>;
        let mut step = 1;
        loop {
            due_on = add_months(&plan.starts_on, step * months);
            match (&due_on, &last) {
                (None, _) | (_, None) => break,
                (Some(due), Some(last)) if due > last => break,
                _ => step += 1,
            }
        }
        let Some(due_on) = due_on else { return Ok(()) };
        if plan.ends_on.as_ref().is_some_and(|ends_on| due_on.as_str() > ends_on.as_str()) {
            return Ok(());
        }
        let customer = self.store.customer_record(&plan.customer_id)?;
        let (_, number) = self.insert_payment(NewPayment {
            customer_id: &plan.customer_id,
            plan_id: Some(plan_id.to_owned()),
            label: &plan.name,
            amount_minor: plan.amount_minor,
            due_on: &due_on,
            paid_at: None,
            method: paid_method.or_else(|| customer.method.clone()),
            source: None,
        })?;
        self.record(
            &plan.customer_id,
            "payment-created",
            vec![
                ("number", number_value(number)),
                ("label", s(&plan.name)),
                ("amountMinor", number_value(plan.amount_minor)),
                ("currency", s(&customer.currency)),
                ("dueOn", s(&due_on)),
                ("paidAt", Value::Null),
                ("plan", s(&plan.name)),
            ],
        )
    }

    fn split(&mut self, payment_id: &str, parts: &[(f64, String)]) -> CrmResult<()> {
        let payment = self.store.payment(payment_id)?;
        editable(&payment.source)?;
        if payment.paid_at.is_some() {
            return refused(texts::PAYMENT_PAID);
        }
        if parts.iter().map(|(amount, _)| *amount).sum::<f64>() != payment.amount_minor {
            return refused(texts::SPLIT_TOTAL);
        }
        let Some(((first_amount, first_due), rest)) = parts.split_first() else {
            return refused(texts::INVALID_CHANGE);
        };
        sql::run(
            self.db(),
            "UPDATE crm_payments SET amount_minor = ?, due_on = ?, updated_at = ? WHERE payment_id = ?",
            &[num(*first_amount), text(first_due), text(&self.at), text(payment_id)],
        )?;
        let mut numbers = vec![payment.number];
        for (amount, due_on) in rest {
            let (_, number) = self.insert_payment(NewPayment {
                customer_id: &payment.customer_id,
                plan_id: payment.plan_id.clone(),
                label: &payment.label,
                amount_minor: *amount,
                due_on,
                paid_at: None,
                method: payment.method.clone(),
                source: None,
            })?;
            numbers.push(number);
        }
        let numbers_text =
            numbers.iter().map(|number| codebot_services::js::number_text(*number)).collect::<Vec<String>>().join(", ");
        self.record(
            &payment.customer_id,
            "payment-split",
            vec![
                ("number", number_value(payment.number)),
                ("parts", json!(parts.len())),
                ("numbers", s(&numbers_text)),
                ("amountMinor", number_value(payment.amount_minor)),
                ("currency", s(&payment.currency)),
            ],
        )
    }

    fn create_tag(&self, label: &str) -> CrmResult<String> {
        if self.count("SELECT count(*) AS count FROM crm_tags", &[])? >= LIMIT_TAGS as f64 {
            return refused(texts::TOO_MANY_TAGS);
        }
        if sql::get(self.db(), "SELECT 1 AS found FROM crm_tags WHERE label = ?", &[text(label)])?.is_some() {
            return refused(texts::TAG_EXISTS);
        }
        let tag_id = self.store.new_id();
        sql::run(
            self.db(),
            "INSERT INTO crm_tags (tag_id, label, created_at) VALUES (?, ?, ?)",
            &[text(&tag_id), text(label), text(&self.at)],
        )?;
        Ok(tag_id)
    }

    fn delete_tag(&mut self, tag_id: &str) -> CrmResult<()> {
        let (_, label) = self.store.tag(tag_id)?;
        let customers = sql::all(self.db(), "SELECT customer_id FROM crm_customer_tags WHERE tag_id = ?", &[text(tag_id)])?
            .iter()
            .map(|row| required_string(row, "customer_id"))
            .collect::<CrmResult<Vec<String>>>()?;
        for customer_id in customers {
            self.record(&customer_id, "tags-changed", vec![("added", Value::Null), ("removed", s(&label))])?;
        }
        sql::run(self.db(), "DELETE FROM crm_tags WHERE tag_id = ?", &[text(tag_id)])?;
        Ok(())
    }

    fn label_taken(&self, label: &str, except_id: Option<&str>) -> CrmResult<bool> {
        Ok(sql::get(
            self.db(),
            "SELECT 1 AS found FROM crm_statuses WHERE label = ? AND status_id IS NOT ?",
            &[text(label), opt_text(except_id)],
        )?
        .is_some())
    }

    fn create_status(&self, label: &str) -> CrmResult<String> {
        let count = self.count("SELECT count(*) AS count FROM crm_statuses", &[])?;
        if count >= LIMIT_STATUSES as f64 {
            return refused(texts::TOO_MANY_STATUSES);
        }
        if self.label_taken(label, None)? {
            return refused(texts::STATUS_EXISTS);
        }
        let tone = TONES[(count as usize) % TONES.len()];
        let status_id = self.store.new_id();
        sql::run(
            self.db(),
            "INSERT INTO crm_statuses (status_id, label, tone, position, created_at)
         VALUES (?, ?, ?, (SELECT coalesce(max(position), -1) + 1 FROM crm_statuses), ?)",
            &[text(&status_id), text(label), text(tone), text(&self.at)],
        )?;
        Ok(status_id)
    }

    fn custom_status(&self, status_id: &str) -> CrmResult<Status> {
        if BUILTIN_STATUS_IDS.contains(&status_id) {
            return refused(texts::BUILTIN_STATUS);
        }
        self.store.status(status_id)
    }

    fn rename_status(&self, status_id: &str, label: &str) -> CrmResult<()> {
        self.custom_status(status_id)?;
        if self.label_taken(label, Some(status_id))? {
            return refused(texts::STATUS_EXISTS);
        }
        sql::run(self.db(), "UPDATE crm_statuses SET label = ? WHERE status_id = ?", &[text(label), text(status_id)])?;
        Ok(())
    }

    fn delete_status(&mut self, status_id: &str, replace_with: &str) -> CrmResult<()> {
        let from = self.custom_status(status_id)?;
        let to = self.store.status(replace_with)?;
        let customers = sql::all(self.db(), "SELECT customer_id FROM crm_customers WHERE status_id = ?", &[text(status_id)])?
            .iter()
            .map(|row| required_string(row, "customer_id"))
            .collect::<CrmResult<Vec<String>>>()?;
        sql::run(
            self.db(),
            "UPDATE crm_customers SET status_id = ? WHERE status_id = ?",
            &[text(&to.id), text(status_id)],
        )?;
        for customer_id in customers {
            self.status_changed(&customer_id, &from, &to)?;
        }
        sql::run(self.db(), "DELETE FROM crm_statuses WHERE status_id = ?", &[text(status_id)])?;
        Ok(())
    }
}

/// `===` of two JSON values that are strings, numbers or null.
fn same(left: &Value, right: &Value) -> bool {
    match (left, right) {
        (Value::Number(a), Value::Number(b)) => a.as_f64() == b.as_f64(),
        _ => left == right,
    }
}

/// `new Date(text).toISOString()` of a checked timestamp (a `RangeError` cannot happen for one).
fn iso_of(value: &str) -> CrmResult<String> {
    date_parse(value)
        .and_then(iso_string)
        .ok_or_else(|| Fail::Defect(ChannelError::plain("Invalid time value")))
}

fn string_list(value: Option<&Value>) -> Vec<String> {
    value.and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str).map(str::to_owned).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn months_and_cursors_follow_the_typescript_code() {
        assert_eq!(add_months("2026-01-31", 1).as_deref(), Some("2026-02-28"));
        assert_eq!(add_months("2024-01-31", 1).as_deref(), Some("2024-02-29"));
        assert_eq!(add_months("2026-11-15", 3).as_deref(), Some("2027-02-15"));
        assert_eq!(add_months("0050-01-31", 1).as_deref(), Some("0050-02-28"));
        assert_eq!(add_months("9999-12-01", 1), None);
        let cursor = encode_cursor("2026-01-01", json!(7));
        assert_eq!(cursor, "WyIyMDI2LTAxLTAxIiw3XQ");
        assert_eq!(decode_number_cursor(&cursor).unwrap(), ("2026-01-01".to_owned(), 7));
        assert!(matches!(decode_number_cursor("bm9wZQ"), Err(Fail::Expected(error)) if error.message == texts::BAD_CURSOR));
        assert_eq!(normalize_search("Ça Élan ﬁ"), "ca elan fi");
        assert_eq!(new_crm_id().len(), 32);
    }
}
